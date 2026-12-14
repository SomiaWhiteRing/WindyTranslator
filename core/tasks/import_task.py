# core/tasks/import_task.py
from collections import defaultdict
from hashlib import blake2s
import os
import logging
import json
import shutil
import tempfile
from pathlib import Path
from core.error_reports import PictureDiagnostics
from core.external import easyrpg, rpgrewriter
from core.utils import rpg_rt_ini, text_processing
from core.utils.message_widths import query_font_slots, query_widths
from core.utils.engine_detection import detect_game_engine

log = logging.getLogger(__name__)

# --- 主任务函数 ---
def _read_title_file(path):
    lines = path.read_text(encoding="utf-8-sig").splitlines()
    if len(lines) != 2 or lines[0] != "#GameTitle#":
        raise ValueError("title.txt 格式无效")
    return lines[1]


def _commit_import_files(changes, staged):
    """Publish staged replacements and restore files already published on failure."""
    backups = {}
    rollback_dir = staged / "rollback"
    rollback_dir.mkdir()
    for index, (target, _) in enumerate(changes):
        backup = rollback_dir / str(index)
        if target.exists():
            shutil.copy2(target, backup)
            backups[target] = backup
        else:
            backups[target] = None
    applied = []
    try:
        for target, replacement in changes:
            if replacement is None:
                target.unlink()
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                os.replace(replacement, target)
            applied.append(target)
    except OSError as error:
        failed = []
        for target in reversed(applied):
            try:
                if backups[target] is None:
                    target.unlink(missing_ok=True)
                else:
                    os.replace(backups[target], target)
            except OSError as restore_error:
                failed.append(restore_error)
        if failed:
            raise ExceptionGroup("导入写回和回滚均失败", [error, *failed])
        raise


def _import_game_data(game_path, source_encoding, target_encoding, message_queue, output_mode, font_language=None, *, failed_previews=None, ini_temp_path=None, works_dir=None, import_pictures=True, on_picture_issue=None):
    lmt_path = Path(game_path) / "RPG_RT.lmt"
    legacy = output_mode == "legacy"
    transcode = str(source_encoding) != str(target_encoding)
    from core.engines import rm_picture_text
    from core.tasks.json_creation import _extract_strings_from_file
    from core.tasks.json_release import _apply_translations_to_file

    scripts_path = Path(game_path) / "StringScripts"
    characters = {" ", "\\"}  # Half-space and escaped backslash.
    replacements = {}
    picture_texts = defaultdict(list)
    for path in scripts_path.rglob("*.txt"):
        changes = {}
        for original, row in _extract_strings_from_file(str(path)).items():
            if "picture_id" in row:
                picture_texts[row["picture_id"]].append(row["text_to_translate"])
                continue
            compatible = text_processing.apply_gbk_compatibility(original) if legacy else original
            characters.update(compatible)
            if compatible != original:
                changes[original] = {"text": compatible}
        if changes:
            replacements[path.relative_to(scripts_path)] = changes

    # 底层工具固定读取 LMT 同目录的 StringScripts；在副本中执行，
    # 不临时搬走用户的脚本目录，也不将兼容化文本写回原 TXT/JSON。
    with tempfile.TemporaryDirectory(prefix=".windy-import-", dir=game_path) as temporary_dir:
        staging_path = Path(temporary_dir)
        errors = {}
        def warn_overflow(error):
            errors[error.filename] = (error.picture_id, error.line, error.column, str(error))
            log.warning("跳过图片：%s", error)
            message_queue.put(("picture_overflow", (error.picture_id, str(error))))

        backup = None
        if works_dir:
            origins = Path(game_path) / "StringScripts_Origin" / "PictureText" / "original"
            backup = rm_picture_text.backup_picture_originals(Path(game_path), works_dir, origins)
        staged_sources = {}
        def remember_staged_source(filename, data):
            staged_sources[filename] = blake2s(data).digest()

        def warn_source_conflict(filename):
            on_picture_issue(filename, "redraw-source-modified")
            message_queue.put(("log", ("warning",
                f"跳过图片「{filename}」：暂存前发现图片已变更，未覆盖。请核对图片后重新扫描。")))

        pictures = rm_picture_text.stage_pictures(
            scripts_path, picture_texts, staging_path, target_encoding, font_language,
            on_overflow=warn_overflow, on_issue=on_picture_issue,
            import_pictures=import_pictures, backup=backup,
            on_staged_source=remember_staged_source,
            on_source_conflict=warn_source_conflict if on_picture_issue is not None else None,
        )
        if errors and failed_previews is not None:
            folder = scripts_path / "PictureText"
            layout = json.loads((folder / "layout.json").read_text("utf8"))["assets"]
            from core.engines.picture_blocks import editor_settings
            fitted = set(editor_settings(folder).get("fit_width", ()))
            placements = rm_picture_text.load_placements(folder)
            inputs = {name: {} for name in errors}
            for key, region in layout.items():
                name = region["file"]
                if name in inputs and key in picture_texts:
                    inputs[name][key] = next((s for s in picture_texts[key] if s != region["text"]), region["text"])
            for name, texts in inputs.items():
                failed_previews[name] = (texts, name in fitted,
                                         {k: placements[k] for k in texts if k in placements}, [errors[name]])
        originals = {
            path: path.read_bytes()
            for path in Path(game_path).iterdir()
            if path.is_file() and path.suffix.lower() in {".lmt", ".ldb", ".lmu"}
        }
        for path, content in originals.items():
            (staging_path / path.name).write_bytes(content)
        for filename in ("input.txt", "UserSettings.txt"):
            sidecar = Path(game_path) / filename
            if sidecar.is_file():
                shutil.copy2(sidecar, staging_path / sidecar.name)
        staged_scripts = staging_path / "StringScripts"
        shutil.copytree(scripts_path, staged_scripts,
                        ignore=lambda directory,names: ("PictureText",) if Path(directory) == scripts_path else ())
        for relative_path, changes in replacements.items():
            _apply_translations_to_file(str(staged_scripts / relative_path), changes)

        staged_lmt = str(staging_path / lmt_path.name)
        if transcode:
            message_queue.put(("log", ("normal", f"统一转换游戏数据编码：{source_encoding} → {target_encoding}（临时副本）。")))
            converted = rpgrewriter.transcode_game_data(staged_lmt, source_encoding, target_encoding)
            if converted[0] != 0:
                return converted
        read_encoding = target_encoding if transcode else source_encoding
        width_table = staging_path / "kai-message-widths.txt"
        width_table.write_text(
            query_widths(str(target_encoding), characters, game_path, font_language)
            + query_font_slots(str(target_encoding), game_path),
            encoding="ascii",
        )
        # Prepare the default-language manifest alongside the staged import.
        staged_meta = staging_path / "meta.ini"
        if font_language:
            meta_path = Path(game_path) / "language" / "default" / "meta.ini"
            original_meta = meta_path.read_bytes() if meta_path.is_file() else b""
            codec = "utf-8-sig" if original_meta.startswith(b"\xef\xbb\xbf") else "utf-8"
            content = original_meta.decode(codec, errors="surrogateescape")
            new_meta = rpg_rt_ini.set_ini_value(content, "Language", "Code", font_language).encode(codec, errors="surrogateescape")
            if new_meta != original_meta:
                staged_meta.write_bytes(new_meta)
        result = rpgrewriter.import_text_command(staged_lmt, read_encoding, target_encoding, width_table)
        if result[0] == 0:
            if any(path.read_bytes() != content for path, content in originals.items()):
                raise RuntimeError("导入期间游戏数据被其他程序修改，已停止写回临时导入结果。")
            changes = []
            if staged_meta.is_file():
                changes.append((meta_path, staged_meta))
            for filename, changed in pictures:
                staged_picture = rm_picture_text.graphic_path(staging_path, filename)
                target = rm_picture_text.graphic_path(Path(game_path), filename)
                # The external import may take time. A stage-checked source
                # must still match before publishing either the picture or its ledger.
                try:
                    current = target.read_bytes()
                except FileNotFoundError:
                    current = None
                if current is None or blake2s(current).digest() != staged_sources[filename]:
                    if on_picture_issue is not None:
                        on_picture_issue(filename, "commit-source-modified")
                    else:
                        log.warning("跳过图片：%s 在暂存后已被修改或移除", filename)
                    message_queue.put(("log", ("warning",
                        f"跳过图片「{filename}」：暂存后已变更或移除，未覆盖。请核对图片后重新扫描。")))
                    continue
                if current != staged_picture.read_bytes():
                    changes.append((target, staged_picture))
                baseline = Path(game_path) / "StringScripts_Origin" / "PictureText"
                if baseline.is_dir():
                    rendered = baseline / "rendered" / filename
                    if changed:
                        staged_rendered = staging_path / "rendered" / filename
                        staged_rendered.parent.mkdir(exist_ok=True, parents=True)
                        shutil.copyfile(staged_picture, staged_rendered)
                        changes.append((rendered, staged_rendered))
                    elif rendered.is_file():
                        changes.append((rendered, None))
            for path, original_content in originals.items():
                staged_file = staging_path / path.name
                if staged_file.read_bytes() != original_content:
                    changes.append((path, staged_file))
            if ini_temp_path is not None:
                changes.append((Path(game_path) / "RPG_RT.ini", ini_temp_path))
            _commit_import_files(changes, staging_path)
        return result


def run_import(game_path, source_encoding, target_encoding, message_queue, output_mode, font_language=None, *, works_dir=None, import_pictures=True):
    """
    执行将 StringScripts 文本导入回游戏文件的流程。

    Args:
        game_path (str): 游戏根目录路径。
        source_encoding (str): 原始游戏编码选择（如 "auto" 或 "932"）。
        target_encoding (str): 导入时使用的目标编码代号 (如 "936")。
        message_queue (queue.Queue): 用于向主线程发送消息的队列。
        output_mode (str): 输出方式，传统兼容模式在临时副本中替换不支持的符号。
    """
    ini_temp_path = None
    try:
        detected = detect_game_engine(game_path)
        if detected and detected.engine == "wolf":
            message_queue.put(("status", "正在导入文本 (WOLF)..."))
            message_queue.put(("log", ("normal", "步骤 7(WOLF): 从 StringScripts 写回解包后的 Data...")))
            try:
                from core.engines import wolf

                modified_entries = wolf.import_from_string_scripts(game_path, message_queue)
                message_queue.put(("success", f"WOLF 导入完成：实际更新 {modified_entries} 条并通过 Data 校验。"))
                message_queue.put(("status", "文本导入完成(WOLF)"))
            except Exception as e:
                log.exception("WOLF 导入失败。")
                message_queue.put(("error", f"WOLF 导入失败: {e}"))
                message_queue.put(("status", "导入文本失败"))
            finally:
                message_queue.put(("done", None))
            return
        if detected and detected.engine == "vxace":
            message_queue.put(("status", "正在导入文本 (VX Ace)..."))
            message_queue.put(("log", ("normal", "步骤 7(VX Ace): 从 StringScripts 写回 rvdata2...")))
            try:
                from core.engines import vxace

                modified_files = vxace.import_from_string_scripts(game_path, message_queue)
                message_queue.put(("success", f"VX Ace 导入完成：更新了 {modified_files} 个数据文件。"))
                message_queue.put(("status", "文本导入完成(VX Ace)"))
            except Exception as e:
                log.exception("VX Ace 导入失败。")
                message_queue.put(("error", f"VX Ace 导入失败: {e}"))
                message_queue.put(("status", "导入文本失败"))
            finally:
                message_queue.put(("done", None))
            return

        if detected and detected.engine == "mvmz":
            message_queue.put(("status", "正在导入文本 (MV/MZ)..."))
            message_queue.put(("log", ("normal", "步骤 7(MV/MZ): 从 StringScripts 写回 JSON...")))
            try:
                from core.engines import mvmz

                modified_files = mvmz.import_from_string_scripts(game_path, message_queue)
                message_queue.put(("success", f"MV/MZ 导入完成：更新了 {modified_files} 个文件。"))
                message_queue.put(("status", "文本导入完成(MV/MZ)"))
            except Exception as e:
                log.exception("MV/MZ 导入失败。")
                message_queue.put(("error", f"MV/MZ 导入失败: {e}"))
                message_queue.put(("status", "导入文本失败"))
            finally:
                message_queue.put(("done", None))
            return

        source_encoding = easyrpg.resolve_game_encoding(game_path, source_encoding)
        message_queue.put(("status", f"正在导入文本 (编码: {target_encoding})..."))
        message_queue.put(("log", ("normal", f"步骤 7: 开始导入文本 (写入编码: {target_encoding})...")))

        lmt_path = os.path.join(game_path, "RPG_RT.lmt")
        string_scripts_path = os.path.join(game_path, "StringScripts")
        ini_path = Path(game_path) / "RPG_RT.ini"
        title_path = Path(string_scripts_path) / "title.txt"
        # ponytail: 导入允许重复执行，当前 INI 可能已经包含上一次的译名。

        if not os.path.exists(lmt_path):
            message_queue.put(("error", f"未找到 RPG_RT.lmt 文件: {lmt_path}"))
            message_queue.put(("status", "导入文本失败"))
            message_queue.put(("done", None))
            return
        if not os.path.isdir(string_scripts_path):
            message_queue.put(("error", f"未找到 StringScripts 目录: {string_scripts_path}，无法导入。"))
            message_queue.put(("status", "导入文本失败"))
            message_queue.put(("done", None))
            return

        if ini_path.exists():
            translated_title = _read_title_file(title_path) if title_path.exists() else None
            ini_text, ini_encoding = rpg_rt_ini.read_ini(ini_path, source_encoding)
            log.info(
                "读取 RPG_RT.ini：文件编码=%s，游戏数据编码=%s，写入编码=%s",
                ini_encoding, source_encoding, target_encoding,
            )
            if translated_title is None:
                translated_title = rpg_rt_ini.get_game_title(ini_text)
            if translated_title is not None and output_mode == "legacy":
                translated_title = text_processing.apply_gbk_compatibility(translated_title)
            if translated_title is not None:
                ini_text = rpg_rt_ini.set_game_title(ini_text, translated_title)
            ini_text = rpg_rt_ini.set_full_package_flag(ini_text)
            ini_text = rpg_rt_ini.set_easy_rpg_encoding(ini_text, target_encoding)
            ini_bytes = rpg_rt_ini.encode_ini(ini_text, target_encoding)
            ini_temp_path = ini_path.with_name(f"{ini_path.name}.import.tmp")
            ini_temp_path.write_bytes(ini_bytes)

        # 执行导入命令
        failures = {}
        with PictureDiagnostics("import", message_queue) as diagnostics:
            return_code, stdout, stderr = _import_game_data(
                game_path, source_encoding, target_encoding, message_queue, output_mode, font_language,
                failed_previews=failures, ini_temp_path=ini_temp_path,
                works_dir=works_dir, import_pictures=import_pictures,
                on_picture_issue=diagnostics.record,
            )


        if return_code == 0:
            ini_temp_path = None
            from core.tasks.picture_preview_cache import record_import_issues
            record_import_issues(Path(game_path), target_encoding, font_language, failures)
            message_queue.put(("log", ("success", "RPGRewriter 导入命令成功完成。")))
            skipped_before_stage = diagnostics.counts["redraw-source-modified"]
            skipped = skipped_before_stage + diagnostics.counts["commit-source-modified"]
            if skipped:
                reason = "变更或移除的" if skipped_before_stage else "暂存后变更或移除的"
                message_queue.put(("success",
                    f"文本已从 StringScripts 文件夹导入到游戏中，跳过 {skipped} 张{reason}图片。"))
                message_queue.put(("status", f"文本导入完成（跳过 {skipped} 张图片）"))
            else:
                message_queue.put(("success", "文本已从 StringScripts 文件夹导入到游戏中。"))
                message_queue.put(("status", "文本导入完成"))
            message_queue.put(("done", None))
            return True
        else:
            if ini_temp_path is not None:
                ini_temp_path.unlink(missing_ok=True)
                ini_temp_path = None
            message_queue.put(("error", f"文本导入失败 (RPGRewriter 退出码: {return_code})。"))
            if stderr:
                 message_queue.put(("log", ("error", f"RPGRewriter 错误信息: {stderr}")))
            # 检查 stdout 是否包含有用的信息，如 "Failures:"
            if stdout and "Failures:" in stdout:
                 message_queue.put(("log", ("error", f"RPGRewriter 输出包含导入失败信息，请检查其日志或输出。")))
            message_queue.put(("status", "文本导入失败"))
            message_queue.put(("done", None))

    except Exception as e:
        if ini_temp_path is not None:
            ini_temp_path.unlink(missing_ok=True)
        log.exception("导入文本任务执行期间发生意外错误。")
        message_queue.put(("error", f"导入文本过程中发生严重错误: {e}"))
        message_queue.put(("status", "导入文本失败"))
        message_queue.put(("done", None))
