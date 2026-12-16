import json
import logging
import os
import shutil
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from core.engines import picture_blocks
from core.utils import file_system

log = logging.getLogger(__name__)

MULTILINE_BLOCK_MARKERS = {
    "Message", "StringPicture", "ScrollText", "WOLFText", "WOLFLogic",
}
DEFAULT_RELEASE_WORKERS = min(4, max(1, os.cpu_count() or 1))
MAX_SCHEMA_ERRORS_TO_REPORT = 10


def _json_type_name(value):
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "布尔值"
    if isinstance(value, dict):
        return "对象"
    if isinstance(value, list):
        return "数组"
    if isinstance(value, str):
        return "字符串"
    if isinstance(value, (int, float)):
        return "数字"
    return type(value).__name__


def _short_repr(value, max_len=80):
    text = str(value).replace("\r", "\\r").replace("\n", "\\n")
    if len(text) > max_len:
        return text[:max_len] + "..."
    return text


def _find_json_key_line(json_text, key, start_pos=0):
    if not isinstance(key, str):
        return None, -1

    candidates = [
        json.dumps(key, ensure_ascii=False),
        json.dumps(key, ensure_ascii=True),
    ]
    for candidate in candidates:
        pos = json_text.find(candidate, start_pos)
        if pos != -1:
            return json_text.count("\n", 0, pos) + 1, pos
    return None, -1


def _validate_translation_json_schema(data, json_text):
    errors = []
    file_pos_by_name = {}

    def get_file_pos(source_file_name):
        if source_file_name not in file_pos_by_name:
            _, file_pos_by_name[source_file_name] = _find_json_key_line(json_text, source_file_name)
        return file_pos_by_name[source_file_name]

    def add_error(path, message, key=None, start_pos=0):
        if len(errors) < MAX_SCHEMA_ERRORS_TO_REPORT:
            line = None
            if key is not None:
                line, _ = _find_json_key_line(json_text, key, start_pos)
            errors.append({"path": path, "line": line, "message": message})

    if not isinstance(data, dict):
        add_error(
            "$",
            f"JSON 顶层必须是按文件名组织的对象，实际为{_json_type_name(data)}。",
        )
        return errors

    for source_file_name, translations_for_this_file in data.items():
        file_path_label = f"$[{source_file_name!r}]"

        if not isinstance(source_file_name, str) or not source_file_name:
            add_error(
                "$",
                f"文件名键必须是非空字符串，实际为{_json_type_name(source_file_name)}：{_short_repr(source_file_name)}",
            )
            if len(errors) >= MAX_SCHEMA_ERRORS_TO_REPORT:
                break
            continue

        normalized_file_name = os.path.normpath(
            source_file_name.replace("/", os.sep)
        )
        if (
            "\x00" in source_file_name
            or os.path.isabs(normalized_file_name)
            or os.path.splitdrive(normalized_file_name)[0]
            or normalized_file_name in (os.curdir, os.pardir)
            or normalized_file_name.startswith(os.pardir + os.sep)
            or normalized_file_name != source_file_name.replace("/", os.sep)
        ):
            add_error(
                file_path_label,
                f"文件名必须是规范的 StringScripts 内相对路径：{source_file_name!r}",
                key=source_file_name,
            )
            if len(errors) >= MAX_SCHEMA_ERRORS_TO_REPORT:
                break
            continue

        if not isinstance(translations_for_this_file, dict):
            add_error(
                file_path_label,
                f"文件 '{source_file_name}' 下必须是原文到翻译对象的映射，实际为{_json_type_name(translations_for_this_file)}。",
                key=source_file_name,
            )
            if len(errors) >= MAX_SCHEMA_ERRORS_TO_REPORT:
                break
            continue

        for original_text, translation_metadata_obj in translations_for_this_file.items():
            entry_label = f"{file_path_label}[{_short_repr(original_text)!r}]"

            if not isinstance(original_text, str):
                add_error(
                    file_path_label,
                    f"文件 '{source_file_name}' 下的原文键必须是字符串，实际为{_json_type_name(original_text)}。",
                    key=source_file_name,
                )
                if len(errors) >= MAX_SCHEMA_ERRORS_TO_REPORT:
                    break
                continue

            if not isinstance(translation_metadata_obj, dict):
                add_error(
                    entry_label,
                    "每个原文条目的值必须是对象，至少包含 text 字段；"
                    f"实际为{_json_type_name(translation_metadata_obj)}：{_short_repr(translation_metadata_obj)}",
                    key=original_text,
                    start_pos=max(get_file_pos(source_file_name), 0),
                )
                if len(errors) >= MAX_SCHEMA_ERRORS_TO_REPORT:
                    break
                continue

            if "text" not in translation_metadata_obj:
                add_error(
                    entry_label,
                    "翻译对象缺少 text 字段。",
                    key=original_text,
                    start_pos=max(get_file_pos(source_file_name), 0),
                )
                if len(errors) >= MAX_SCHEMA_ERRORS_TO_REPORT:
                    break
                continue

            translated_text = translation_metadata_obj["text"]
            if translated_text is not None and not isinstance(translated_text, str):
                add_error(
                    entry_label + "['text']",
                    f"text 字段必须是字符串或 null，实际为{_json_type_name(translated_text)}。",
                    key=original_text,
                    start_pos=max(get_file_pos(source_file_name), 0),
                )
                if len(errors) >= MAX_SCHEMA_ERRORS_TO_REPORT:
                    break

        if len(errors) >= MAX_SCHEMA_ERRORS_TO_REPORT:
            break

    return errors


def _format_schema_errors(selected_json_path, errors):
    lines = [
        f"翻译 JSON 结构不符合释放器要求：{selected_json_path}",
        "期望格式示例：",
        '{',
        '  "Map001.txt": {',
        '    "原文": { "text": "译文", "status": "success" }',
        '  }',
        '}',
        "发现的问题：",
    ]

    for error in errors:
        line_text = f"行 {error['line']}，" if error["line"] else ""
        lines.append(f"- {line_text}位置 {error['path']}：{error['message']}")

    if len(errors) >= MAX_SCHEMA_ERRORS_TO_REPORT:
        lines.append(f"- 仅显示前 {MAX_SCHEMA_ERRORS_TO_REPORT} 个结构问题，请先修正这些问题后重试。")

    return "\n".join(lines)


def _extract_marker_type(line):
    stripped = line.strip()
    if len(stripped) >= 3 and stripped.startswith("#"):
        end_index = stripped.find("#", 1)
        if end_index > 1:
            return stripped[1:end_index]
    return None


def _is_multiline_block_marker(marker):
    return marker in MULTILINE_BLOCK_MARKERS or marker.startswith("PluginCommand_")


def _format_translated_line(original_line_no_nl, translated_text):
    translated_core = translated_text.strip()
    leading_len = len(original_line_no_nl) - len(original_line_no_nl.lstrip())
    trailing_len = len(original_line_no_nl) - len(original_line_no_nl.rstrip())
    leading = original_line_no_nl[:leading_len]
    trailing = original_line_no_nl[len(original_line_no_nl) - trailing_len:] if trailing_len else ""
    return f"{leading}{translated_core}{trailing}\n"


def _restore_string_scripts_from_backup(backup_path, string_scripts_path):
    if os.path.exists(string_scripts_path):
        shutil.rmtree(string_scripts_path)
    from core.engines.picture_blocks import script_metadata_only
    shutil.copytree(backup_path, string_scripts_path, ignore=script_metadata_only)
    file_count = sum(len(filenames) for _root, _dirs, filenames in os.walk(string_scripts_path))
    return file_count, 1 if file_count else 0


def _picture_script_rows(scripts, assets):
    from core.tasks.json_creation import _extract_strings_from_file

    referenced = set()
    for script in scripts.rglob("*.txt"):
        if b"#PictureText# " not in script.read_bytes():
            continue
        name = str(script.relative_to(scripts))
        for key, row in _extract_strings_from_file(str(script)).items():
            if "picture_id" in row:
                referenced.add(row["picture_id"])
                yield name, key, row

    # Earlier backups dropped Resources.txt. Rebuild only the unreferenced
    # blocks in the staging tree, using the exporter's original order and text.
    resources = scripts / "PictureText" / "Resources.txt"
    index = resources.with_name("blocks.json")
    if resources.exists() or len(referenced) == len(assets) or not index.is_file():
        return
    blocks = json.loads(index.read_text(encoding="utf-8"))
    unused = []
    for block in dict.fromkeys(blocks.values()):
        header = picture_blocks.HEADER.fullmatch(block.partition("\n")[0].rstrip("\r"))
        if header and header[2] in assets and header[2] not in referenced:
            unused.append(block)
    if unused:
        resources.write_text("\n".join(unused), encoding="utf-8")
        name = str(resources.relative_to(scripts))
        for key, row in _extract_strings_from_file(str(resources)).items():
            yield name, key, row


def _apply_translations_worker(task):
    source_file_name, target_path, translations_for_this_file = task
    applied_count, skipped_count = _apply_translations_to_file(target_path, translations_for_this_file)
    return source_file_name, applied_count, skipped_count


def _apply_translations_to_file(file_path, translations_for_this_file):
    """Apply one catalog to a script, preserving formatting and counted picture blocks."""
    file_basename = os.path.basename(file_path)
    applied_count = skipped_count = 0

    def translation(key, *, choice=False):
        nonlocal applied_count, skipped_count
        if key in translations_for_this_file:
            entry = translations_for_this_file[key]
            label = f"选项 '{key}'" if choice else f" key '{key[:30]}...'"
            if not isinstance(entry, dict) or "text" not in entry:
                log.warning(f"在文件 {file_basename} 找到{label}，但翻译元数据格式不正确 ({type(entry)})，保留原文。")
            elif entry["text"] is None or not entry["text"].strip():
                log.warning(f"在文件 {file_basename} 找到{label} 的翻译，但译文为空，保留原文。")
            else:
                applied_count += 1
                return entry["text"]
        skipped_count += 1
        return None

    with open(file_path, "r", encoding="utf-8-sig") as file:
        lines = file.readlines()

    picture_counts = Counter()
    new_lines = []
    i = 0
    while i < len(lines):
        line = lines[i]
        if line.startswith("#PictureText# "):
            identifier, original, i = picture_blocks.read_block(lines, i)
            picture_counts[identifier] += 1
            key = picture_blocks.entry_key(identifier, picture_counts[identifier], original)
            value = translations_for_this_file.get(key, {}).get("text")
            new_lines.append(picture_blocks.format_block(identifier, original if value is None else value))
            applied_count += int(value is not None)
            continue

        marker = _extract_marker_type(line)
        new_lines.append(line)
        i += 1
        if marker is None:
            continue
        if _is_multiline_block_marker(marker):
            start = i
            while i < len(lines) and lines[i].strip() != "##":
                i += 1
            original = "".join(lines[start:i])
            key = original.rstrip("\n")
            value = translation(key)
            if value is None:
                new_lines.append(original)
            elif marker == "StringPicture":
                # Preserve the source's trailing blank lines on every release.
                new_lines.append(value.rstrip("\r\n") + original[len(key):])
            elif original.endswith("\n"):
                new_lines.append(value if value.endswith("\n") else value + "\n")
            else:
                new_lines.append(value.rstrip("\n"))
        else:
            choice = marker == "Choice"
            if not choice and i == len(lines):
                log.warning(f"在文件 {file_basename} 中，标记 #{marker}# 后面没有内容行。")
            while i < len(lines) and (not choice or lines[i].strip() != "##"):
                original = lines[i].rstrip("\r\n")
                value = translation(original.strip(), choice=choice)
                new_lines.append(lines[i] if value is None else _format_translated_line(original, value))
                i += 1
                if not choice:
                    break
            if not choice:
                continue
        if i < len(lines):
            new_lines.append(lines[i])
            i += 1

    temporary_path = f"{file_path}.tmp"
    try:
        with open(temporary_path, "w", encoding="utf-8") as file_out:
            file_out.writelines(new_lines)
            file_out.flush()
            os.fsync(file_out.fileno())
        _replace_script_path(temporary_path, file_path)
        return applied_count, skipped_count
    except Exception:
        if os.path.exists(temporary_path):
            os.remove(temporary_path)
        raise

def _load_release_catalog(game_path, selected_json_path, message_queue):
    if not selected_json_path or not os.path.exists(selected_json_path):
        message_queue.put(("error", f"指定的翻译 JSON 文件无效或不存在: {selected_json_path}"))
        message_queue.put(("status", "释放 JSON 失败 (JSON文件无效)"))
        message_queue.put(("done", None))
        return None

    message_queue.put(("status", "正在加载并校验翻译 JSON..."))
    message_queue.put(("log", ("normal", f"使用翻译文件: {selected_json_path}")))

    load_json_start_time = time.perf_counter()
    try:
        with open(selected_json_path, "r", encoding="utf-8") as f_json_in:
            translation_json_text = f_json_in.read()
        all_translations_per_file = json.loads(translation_json_text)
    except json.JSONDecodeError as load_json_err:
        log.exception("翻译 JSON 语法错误: %s", selected_json_path)
        message_queue.put((
            "error",
            (f"翻译 JSON 不是合法 JSON：{selected_json_path}\n"
             f"第 {load_json_err.lineno} 行，第 {load_json_err.colno} 列：{load_json_err.msg}")
        ))
        message_queue.put(("status", "释放 JSON 失败 (JSON语法错误)"))
        message_queue.put(("done", None))
        return None
    except Exception as load_json_err:
        log.exception("加载翻译 JSON 文件失败: %s", selected_json_path)
        message_queue.put(("error", f"加载翻译 JSON 文件失败: {load_json_err}"))
        message_queue.put(("status", "释放 JSON 失败 (加载JSON出错)"))
        message_queue.put(("done", None))
        return None

    schema_errors = _validate_translation_json_schema(all_translations_per_file, translation_json_text)
    if schema_errors:
        message_queue.put(("error", _format_schema_errors(selected_json_path, schema_errors)))
        message_queue.put(("status", "释放 JSON 失败 (JSON结构错误)"))
        message_queue.put(("done", None))
        return None

    from core.utils.engine_detection import detect_game_engine

    detected = detect_game_engine(game_path)
    if detected and detected.engine == "wolf":
        from core.engines import wolf

        wolf_errors, wolf_warnings, wolf_stats = wolf.validate_translation_release(
            game_path, all_translations_per_file
        )
        for warning in wolf_warnings[:10]:
            message_queue.put(("log", ("warning", f"WOLF 校验警告: {warning}")))
        if wolf_errors:
            details = "\n".join(f"- {error}" for error in wolf_errors[:10])
            remaining = len(wolf_errors) - 10
            if remaining > 0:
                details += f"\n- 另有 {remaining} 项错误未显示"
            message_queue.put((
                "error",
                f"WOLF 翻译完整性校验失败，共 {len(wolf_errors)} 项：\n{details}"
            ))
            message_queue.put(("status", "释放 JSON 失败 (WOLF完整性校验)"))
            message_queue.put(("done", None))
            return None
        message_queue.put((
            "log",
            ("success", f"WOLF 翻译完整性校验通过：{wolf_stats.get('locations', 0)} 个位置。"),
        ))

    load_json_elapsed = time.perf_counter() - load_json_start_time
    log.debug(f"加载按文件组织的翻译数据完成。共涉及 {len(all_translations_per_file)} 个源文件，耗时 {load_json_elapsed:.2f} 秒。")
    message_queue.put(("log", ("normal", f"已加载按文件组织的翻译数据，共涉及 {len(all_translations_per_file)} 个源文件。")))
    return all_translations_per_file


def _distribute_picture_text(game_path, works_dir, selected_json_path, scripts, staging, translations):
    # A single edited region can occur in several maps. Distribute its one
    # translation to each counted event block, including scripts absent from a partial JSON.
    picture_values = {}
    occurrences = []
    fit_files = set(picture_blocks.editor_settings(scripts / "PictureText").get("fit_width", ()))
    layout = json.loads((staging / "PictureText/layout.json").read_text(encoding="utf-8"))["assets"]
    for name, key, row in _picture_script_rows(staging, layout):
        identifier = row["picture_id"]
        occurrences.append((name, key, identifier))
        entry = translations.get(name, {}).get(key, {})
        if entry.get("picture_fit_width") is True:
            fit_files.add(layout[identifier]["file"])
        elif entry.get("picture_fit_width") is False:
            fit_files.discard(layout[identifier]["file"])
        value = entry.get("text")
        if value is not None and value != row["text_to_translate"]:
            if identifier in picture_values and picture_values[identifier] != value:
                raise ValueError(f"{name}: conflicting PictureText translations")
            picture_values[identifier] = value
    from core.utils.output_mode import project_settings_path
    translated = project_settings_path(game_path,works_dir).parent / "translated"
    selected = Path(selected_json_path).resolve()
    file_system.write_json_atomic(staging / "PictureText/editor.json", {
        "fit_width": sorted(fit_files), "released": True,
        "result_file": selected.name if selected.parent == translated.resolve() else None,
    })
    for name,key,identifier in occurrences:
        if identifier in picture_values:
            translations.setdefault(name, {})[key] = {"text": picture_values[identifier]}


def _release_files(string_scripts_path, backup_path, staging_scripts_path, all_translations_per_file, message_queue, release_start_time):
    overall_applied_count = 0
    overall_skipped_count = 0
    processed_source_files_count = 0
    tasks_to_process = []
    for source_file_name, translations_for_this_file in all_translations_per_file.items():
        backup_source_path = os.path.join(backup_path, source_file_name)
        if (not os.path.exists(backup_source_path)
                and Path(source_file_name) != Path("PictureText/Resources.txt")):
            raise FileNotFoundError(
                f"翻译 JSON 中的源文件不在 StringScripts_Origin 中: {source_file_name}"
            )

        target_string_script_path = os.path.join(staging_scripts_path, source_file_name)
        if not os.path.exists(target_string_script_path):
            raise FileNotFoundError(
                f"恢复后的 StringScripts 缺少源文件: {source_file_name}"
            )

        tasks_to_process.append((source_file_name, target_string_script_path, translations_for_this_file))

    log.info(f"开始按文件遍历 StringScripts 目录并应用翻译: {string_scripts_path}")
    message_queue.put(("log", ("normal", "开始将翻译按文件写回 StringScripts...")))

    apply_start_time = time.perf_counter()
    if tasks_to_process:
        apply_workers = min(DEFAULT_RELEASE_WORKERS, len(tasks_to_process))
        if apply_workers == 1:
            results = map(_apply_translations_worker, tasks_to_process)
        else:
            executor = ThreadPoolExecutor(max_workers=apply_workers)
            results = executor.map(_apply_translations_worker, tasks_to_process)

        try:
            for source_file_name, applied_in_file, skipped_in_file in results:
                overall_applied_count += applied_in_file
                overall_skipped_count += skipped_in_file
                processed_source_files_count += 1

                if applied_in_file > 0 or skipped_in_file > 0:
                    log.info(f"文件 '{source_file_name}' 处理完成: 应用 {applied_in_file} 条, 跳过 {skipped_in_file} 条。")
        finally:
            if apply_workers > 1:
                executor.shutdown(wait=True)
    else:
        apply_workers = 0

    apply_elapsed = time.perf_counter() - apply_start_time
    total_elapsed = time.perf_counter() - release_start_time
    log.debug(f"释放 JSON 应用阶段完成。线程数 {apply_workers}，耗时 {apply_elapsed:.2f} 秒，总耗时 {total_elapsed:.2f} 秒。")
    return processed_source_files_count, overall_applied_count, overall_skipped_count


def _replace_script_path(source, destination):
    """Windows can briefly refuse a script or directory move just after a write."""
    for attempt in range(4):
        try:
            os.replace(source, destination)
            return
        except PermissionError as error:
            if getattr(error, "winerror", None) not in (5, 32) or attempt == 3:
                raise
            time.sleep(0.05 * 2**attempt)


def run_release_json(game_path, works_dir, selected_json_path, message_queue):
    """
    将翻译后的、按文件组织的 JSON 文件内容写回到 StringScripts 目录。
    在应用翻译前，会先从 StringScripts_Origin 恢复 StringScripts。
    """
    release_start_time = time.perf_counter()
    staging_scripts_path = None

    try:
        message_queue.put(("status", "准备应用翻译 (按文件)..."))
        message_queue.put(("log", ("normal", "步骤 6: 开始释放 JSON 文件到 StringScripts (按文件)...")))

        string_scripts_path = os.path.join(game_path, "StringScripts")
        backup_path = os.path.join(game_path, "StringScripts_Origin")
        previous_scripts_path = f"{string_scripts_path}.release-previous"

        if os.path.exists(previous_scripts_path):
            if not os.path.exists(string_scripts_path):
                _replace_script_path(previous_scripts_path, string_scripts_path)
            elif not file_system.safe_remove(previous_scripts_path):
                raise OSError(f"无法清理上次发布的旧快照: {previous_scripts_path}")

        message_queue.put(("log", ("normal", "检查原始备份 StringScripts_Origin...")))
        if not os.path.isdir(backup_path):
            message_queue.put(("error", f"错误：未找到原始脚本备份目录 StringScripts_Origin: {backup_path}"))
            message_queue.put(("status", "释放 JSON 失败 (无备份)"))
            message_queue.put(("done", None))
            return False
        translations = _load_release_catalog(game_path, selected_json_path, message_queue)
        if translations is None:
            return False
        message_queue.put(("status", "正在恢复 StringScripts 并应用翻译..."))

        message_queue.put(("log", ("normal", "找到备份目录 StringScripts_Origin，准备恢复...")))
        restore_start_time = time.perf_counter()
        try:
            staging_scripts_path = f"{string_scripts_path}.release-staging"
            restored_files_count, restore_workers = _restore_string_scripts_from_backup(
                backup_path, staging_scripts_path
            )
            if restored_files_count == 0:
                raise ValueError("StringScripts_Origin 为空，拒绝替换当前脚本")
        except Exception as restore_err:
            if staging_scripts_path and os.path.exists(staging_scripts_path):
                shutil.rmtree(staging_scripts_path, ignore_errors=True)
                staging_scripts_path = None
            log.exception("从 StringScripts_Origin 恢复 StringScripts 失败。")
            message_queue.put(("error", f"错误：从 StringScripts_Origin 恢复时出错: {restore_err}"))
            message_queue.put(("status", "释放 JSON 失败 (恢复备份失败)"))
            message_queue.put(("done", None))
            return False

        restore_elapsed = time.perf_counter() - restore_start_time
        log.debug(
            f"从 StringScripts_Origin 恢复 StringScripts 完成。覆盖 {restored_files_count} 个文件，线程数 {restore_workers}，耗时 {restore_elapsed:.2f} 秒。"
        )
        message_queue.put(("log", ("success", "成功从 StringScripts_Origin 恢复 StringScripts 目录。")))

        if not os.path.isdir(staging_scripts_path):
            message_queue.put(("error", f"严重错误：恢复 StringScripts 后目录仍不存在: {staging_scripts_path}"))
            message_queue.put(("status", "释放 JSON 失败 (恢复后目录丢失)"))
            message_queue.put(("done", None))
            return False
        staging = Path(staging_scripts_path)
        if (staging / "PictureText/layout.json").is_file():
            _distribute_picture_text(game_path, works_dir, selected_json_path, Path(string_scripts_path),
                                     staging, translations)
        processed_source_files_count, overall_applied_count, overall_skipped_count = _release_files(
            string_scripts_path, backup_path, staging_scripts_path, translations, message_queue, release_start_time
        )
        had_previous = os.path.exists(string_scripts_path)
        if had_previous:
            _replace_script_path(string_scripts_path, previous_scripts_path)
        try:
            _replace_script_path(staging_scripts_path, string_scripts_path)
            staging_scripts_path = None
        except Exception:
            if had_previous and os.path.exists(previous_scripts_path):
                _replace_script_path(previous_scripts_path, string_scripts_path)
            raise
        if os.path.exists(previous_scripts_path):
            try:
                shutil.rmtree(previous_scripts_path)
            except OSError as cleanup_error:
                log.warning("新脚本已生效，但旧发布快照清理失败: %s", cleanup_error)
                message_queue.put((
                    "log",
                    ("warning", f"新脚本已生效，但旧发布快照清理失败: {cleanup_error}"),
                ))

        message_queue.put(("log", ("success", f"所有文件处理完毕。共处理 {processed_source_files_count} 个源文件，总计应用了 {overall_applied_count} 个翻译条目，跳过了 {overall_skipped_count} 个。")))
        message_queue.put(("success", f"JSON 文件释放完成。总应用 {overall_applied_count} 翻译，总跳过 {overall_skipped_count}。"))
        message_queue.put(("status", "释放 JSON 完成"))
        message_queue.put(("done", None))
        return True

    except Exception as main_release_err:
        if staging_scripts_path and os.path.exists(staging_scripts_path):
            shutil.rmtree(staging_scripts_path, ignore_errors=True)
        log.exception("释放 JSON 文件任务执行期间发生意外错误。")
        message_queue.put(("error", f"释放 JSON 文件过程中发生严重错误: {main_release_err}"))
        message_queue.put(("status", "释放 JSON 失败"))
        message_queue.put(("done", None))
        return False
