import json
import logging
import os
import re
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from core.error_reports import PictureDiagnostics
from core.external import easyrpg, rpgrewriter
from core.utils import file_system, rpg_rt_ini
from core.utils.engine_detection import detect_game_engine

log = logging.getLogger(__name__)


def _export_other_engine(engine, game_path, message_queue):
    label = {"wolf": "WOLF", "vxace": "VX Ace", "mvmz": "MV/MZ"}[engine]
    message_queue.put(("status", f"正在导出文本 ({label})..."))
    message_queue.put(("log", ("normal", f"步骤 1({label}): 导出文本到 StringScripts...")))
    try:
        if engine == "wolf":
            from core.engines import wolf

            file_count, entry_count = wolf.export_to_string_scripts(game_path, message_queue)
            result = f"WOLF 文本导出完成：{file_count} 个文件，{entry_count} 条。"
        else:
            if engine == "vxace":
                from core.engines import vxace as exporter
            else:
                from core.engines import mvmz as exporter
            exporter.export_to_string_scripts(game_path, message_queue)
            result = f"{label} 文本导出完成。"
        message_queue.put(("success", result))
        message_queue.put(("status", f"文本导出完成({label})"))
    except Exception as e:
        log.exception("%s 导出失败。", label)
        message_queue.put(("error", f"{label} 导出失败: {e}"))
        message_queue.put(("status", "导出文本失败"))


def _move_failed_map(game_path, temporary, stdout, stderr, message_queue):
    if "OutOfRange" not in stderr and "Index was outside the bounds" not in stderr:
        message_queue.put(("error", "导出失败，遇到未知或无法恢复的 RPGRewriter 错误，停止尝试。"))
        return None
    maps_found = re.findall(r"Extracting\s+(Map\d+\.lmu)", stdout)
    if not maps_found:
        message_queue.put(("error", "导出失败，但无法从 RPGRewriter 输出确定具体问题文件，停止尝试。"))
        return None
    problem_map_name = maps_found[-1]
    source = os.path.join(game_path, problem_map_name)
    if not os.path.exists(source):
        log.error(f"RPGRewriter 报告了问题文件 {problem_map_name}，但在游戏目录中找不到它。")
        message_queue.put(("error", f"无法定位问题文件 {problem_map_name}，停止导出。"))
        return None
    if not file_system.safe_move(source, os.path.join(temporary, problem_map_name)):
        message_queue.put(("error", f"移动问题文件 {problem_map_name} 失败，停止导出。"))
        return None
    message_queue.put(("log", ("warning", f"已将问题文件 {problem_map_name} 暂时移至: {temporary}，将重试导出。")))
    return problem_map_name


def _restore_maps(game_path, temp_problem_dir, problem_files, message_queue):
    if problem_files:
        message_queue.put(("log", ("normal", "正在将导出的问题文件移回原位...")))
        moved_back_count = 0
        move_back_failed = []
        for filename in problem_files:
            source = os.path.join(temp_problem_dir, filename)
            destination = os.path.join(game_path, filename)
            if os.path.exists(source):
                if file_system.safe_move(source, destination):
                    moved_back_count += 1
                else:
                    move_back_failed.append(filename)
                    log.error(f"移回问题文件失败: {filename}")
            else:
                log.warning(f"尝试移回问题文件，但源文件不存在: {source}")

        message_queue.put(("log", ("normal", f"已尝试移回 {len(problem_files)} 个文件，成功 {moved_back_count} 个。")))
        if move_back_failed:
            message_queue.put(("error", f"以下文件移回失败: {', '.join(move_back_failed)}"))
    try:
        if os.path.exists(temp_problem_dir) and not os.listdir(temp_problem_dir):
            file_system.safe_remove(temp_problem_dir)
            message_queue.put(("log", ("normal", "已清理空的临时问题文件目录。")))
        elif os.path.exists(temp_problem_dir):
            message_queue.put(("log", ("warning", f"临时问题文件目录非空，已保留: {temp_problem_dir}")))
    except Exception as rmdir_err:
        log.error(f"清理临时目录时出错: {temp_problem_dir} - {rmdir_err}")


def _export_rm_scripts(
    game_path,
    source_encoding,
    export_scope,
    message_queue,
    works_dir,
    source_language,
    temp_problem_dir,
    problem_files,
    picture_data,
    inventory_scripts,
):
    from core.engines import rm_picture_text
    from core.utils.output_mode import record_picture_scan_locked

    lmt_path = os.path.join(game_path, "RPG_RT.lmt")
    scripts = os.path.join(game_path, "StringScripts")
    storage = rm_picture_text.picture_storage(Path(game_path), works_dir)
    originals = storage / "original"
    file_names = rm_picture_text.load_picture_filenames(storage)
    picture_ready = False
    clean_export = False
    if works_dir:
        record_picture_scan_locked(game_path, works_dir, source_encoding, False, exporting=True)
    max_attempts = 50
    for attempts in range(1, max_attempts + 1):
        message_queue.put(("log", ("normal", f"导出尝试 #{attempts}/{max_attempts}...")))

        if not picture_ready:
            try:
                with PictureDiagnostics("scan", message_queue) as diagnostics:
                    rm_picture_text.prepare(
                        Path(game_path),
                        picture_data,
                        source_encoding,
                        originals=originals,
                        inventory_scripts=inventory_scripts,
                        inventory_path=picture_data.parent / "pictures.json",
                        file_names=file_names,
                        report_status=lambda text: message_queue.put(("status", text)),
                        on_issue=diagnostics.record,
                        source_language=source_language,
                    )
                picture_ready = True
            except rm_picture_text.PictureFrameIndexError as exc:
                return_code, stdout, stderr = exc.result

        if picture_ready:
            message_queue.put(("status", f"正在导出文本 (编码: {source_encoding})..."))
            if os.path.exists(scripts):
                log.info(f"尝试导出前清理旧的 StringScripts 目录: {scripts}")
                if not file_system.safe_remove(scripts):
                    message_queue.put(("warning", f"清理旧的 StringScripts 目录失败，导出可能包含旧文件: {scripts}"))
                    # 不中止，但发出警告
                else:
                    log.info("旧的 StringScripts 目录已清理。")
            clean_export = not os.path.exists(scripts)
            index = picture_data / "blocks.json"
            return_code, stdout, stderr = rpgrewriter.export_text_command(
                lmt_path, source_encoding, export_scope, picture_index=index if index.is_file() else None
            )
        if return_code == 0:
            if picture_data.is_dir():
                destination = Path(scripts) / "PictureText"
                destination.mkdir(parents=True, exist_ok=True)
                for item in picture_data.iterdir():
                    target = destination / item.name
                    if item.is_dir() and target.is_dir():
                        shutil.copytree(item, target, dirs_exist_ok=True)
                    else:
                        item.replace(target)
            message_queue.put(("log", ("success", "RPGRewriter 导出命令成功完成！")))
            return clean_export
        message_queue.put(("log", ("error", f"RPGRewriter 导出命令失败 (退出码: {return_code})。")))
        if stderr:
            message_queue.put(("log", ("error", f"错误信息: {stderr}")))
        failed_map = _move_failed_map(game_path, temp_problem_dir, stdout, stderr, message_queue)
        if failed_map is None:
            break
        problem_files.append(failed_map)
        time.sleep(0.1)
    return None


def _backup_scripts(string_scripts_path, backup_path, message_queue):
    from core.engines import picture_blocks

    message_queue.put(("status", "正在备份原始脚本…"))
    message_queue.put(("log", ("normal", "正在备份原始 StringScripts 到 StringScripts_Origin...")))
    if os.path.exists(backup_path):
        log.info(f"发现已存在的备份目录，将先删除: {backup_path}")
        if not file_system.safe_remove(backup_path):
            message_queue.put(("warning", f"删除旧的 StringScripts_Origin 备份失败: {backup_path}，将尝试覆盖。"))
            # 即使删除失败，copytree 可能会覆盖，所以继续尝试

    robocopy = Path(os.environ.get("SystemRoot", "")) / "System32" / "robocopy.exe"
    picture_folder = Path(string_scripts_path) / "PictureText"
    metadata_only = not picture_folder.is_dir() or not picture_blocks.script_metadata_only(
        picture_folder, [p.name for p in picture_folder.iterdir()]
    )
    if os.name == "nt" and robocopy.is_file() and not os.path.exists(backup_path) and metadata_only:
        try:
            copied = subprocess.run(
                [
                    str(robocopy),
                    string_scripts_path,
                    backup_path,
                    "/E",
                    "/MT:8",
                    "/COPY:DAT",
                    "/DCOPY:DAT",
                    "/R:0",
                    "/W:0",
                    "/NFL",
                    "/NDL",
                    "/NJH",
                    "/NJS",
                    "/NP",
                ],
                stdout=subprocess.DEVNULL,
                creationflags=subprocess.CREATE_NO_WINDOW,
            ).returncode
        except OSError:
            copied = 8
        if copied < 8:
            return
    shutil.copytree(string_scripts_path, backup_path, dirs_exist_ok=True, ignore=picture_blocks.script_metadata_only)


def _finish_rm_export(
    game_path, source_encoding, export_scope, message_queue, works_dir, clean_export, inventory_scripts, problem_files
):
    from core.utils.output_mode import record_picture_scan_locked

    if clean_export is None:
        message_queue.put(("error", "文本导出未能成功完成。"))
        return "失败"
    string_scripts_path = os.path.join(game_path, "StringScripts")
    if not os.path.isdir(string_scripts_path):
        message_queue.put(("error", "RPGRewriter 命令返回成功，但未找到 StringScripts 目录。"))
        return "失败(目录未生成)"
    backup_path = os.path.join(game_path, "StringScripts_Origin")
    if export_scope.get("game_title", True):
        ini_path = os.path.join(game_path, "RPG_RT.ini")
        try:
            ini_text, _ini_encoding = rpg_rt_ini.read_ini(Path(ini_path), source_encoding)
            title = rpg_rt_ini.get_game_title(ini_text)
            if title is None:
                message_queue.put(("warning", "RPG_RT.ini 中未找到 GameTitle，跳过标题导出。"))
            else:
                with open(os.path.join(string_scripts_path, "title.txt"), "w", encoding="utf-8") as title_file:
                    title_file.write(f"#GameTitle#\n{title}\n")
        except (OSError, UnicodeError, ValueError) as title_error:
            message_queue.put(("warning", f"读取游戏标题失败，跳过标题导出: {title_error}"))
    try:
        _backup_scripts(string_scripts_path, backup_path, message_queue)
        message_queue.put(("log", ("success", "成功备份到 StringScripts_Origin。")))
    except Exception as backup_err:
        log.exception("备份 StringScripts 到 StringScripts_Origin 失败。")
        message_queue.put(
            ("warning", f"警告：导出成功，但备份原始 StringScripts 到 StringScripts_Origin 失败: {backup_err}")
        )
        # 备份失败只是一个警告，导出本身还是成功的
    else:
        if works_dir and not problem_files:
            from core.engines.rm_picture_text import picture_storage

            storage = picture_storage(Path(game_path), works_dir)
            records = json.loads((inventory_scripts.parent / "pictures.json").read_text(encoding="utf-8"))
            file_system.write_json_atomic(storage / "inventory.json", records, indent=None)
            record_picture_scan_locked(game_path, works_dir, source_encoding, True, exporting=True)
            if records:
                message_queue.put(("picture_result", (game_path, len(records), True)))
    if works_dir and not problem_files and os.path.isdir(backup_path):
        from .supplement import inventory

        try:
            collected = inventory_scripts if (inventory_scripts / "inventory.json").is_file() else None
            inventory(
                game_path,
                works_dir,
                source_encoding,
                rebuild=True,
                scripts=collected,
                export_scope=export_scope if clean_export else None,
            )
        except (OSError, ValueError) as error:
            log.warning("未能记录补充提取清单：%s", error)

    try:
        # 统计文件数量
        file_count = sum(len(files) for _, _, files in os.walk(string_scripts_path))
        message_queue.put(("log", ("success", f"文本导出成功完成，生成 StringScripts 目录，共 {file_count} 个文件。")))
        export_final_status = "成功"
        if problem_files:
            export_final_status = "部分成功"
            message_queue.put(
                (
                    "log",
                    (
                        "warning",
                        f"有 {len(problem_files)} 个地图文件在导出过程中被暂时移出: {', '.join(problem_files)}",
                    ),
                )
            )
            message_queue.put(
                (
                    "success",
                    f"文本导出部分完成。共 {file_count} 个文件。有 {len(problem_files)} 个地图文件未能导出。（原始文件已备份至 StringScripts_Origin）",
                )
            )
        else:
            message_queue.put(("success", "文本导出成功完成。（原始文件已备份至 StringScripts_Origin）"))

    except Exception as count_err:
        log.error(f"统计 StringScripts 文件数量时出错: {count_err}")
        message_queue.put(("log", ("warning", "文本导出命令成功，但统计结果文件时出错。")))
        export_final_status = "可能成功(统计失败)"
        message_queue.put(("success", "文本导出过程已完成（结果文件统计失败）。（原始文件备份状态请见日志）"))
    return export_final_status


def run_export(game_path, source_encoding, export_scope, message_queue, *, works_dir=None, source_language="日语"):
    """Export native scripts and picture fields together and keep their original backup."""
    try:
        detected = detect_game_engine(game_path)
        if detected and detected.engine in ("wolf", "vxace", "mvmz"):
            return _export_other_engine(detected.engine, game_path, message_queue)

        source_encoding = easyrpg.resolve_game_encoding(game_path, source_encoding)
        message_queue.put(("status", f"正在导出文本 (编码: {source_encoding})..."))
        message_queue.put(("log", ("normal", f"步骤 1: 开始导出文本 (读取编码: {source_encoding})...")))

        lmt_path = os.path.join(game_path, "RPG_RT.lmt")
        if not os.path.exists(lmt_path):
            message_queue.put(("error", f"未找到 RPG_RT.lmt 文件: {lmt_path}"))
            message_queue.put(("status", "导出文本失败"))
            return

        with tempfile.TemporaryDirectory(prefix=".windy-picture-", dir=game_path) as staging:
            inventory = Path(staging) / "FullScopeScripts" if works_dir else None
            problem_files = []
            temporary = tempfile.mkdtemp(prefix="_temp_problem_files-", dir=game_path)
            try:
                clean = _export_rm_scripts(
                    game_path,
                    source_encoding,
                    export_scope,
                    message_queue,
                    works_dir,
                    source_language,
                    temporary,
                    problem_files,
                    Path(staging) / "PictureText",
                    inventory,
                )
                status = _finish_rm_export(
                    game_path, source_encoding, export_scope, message_queue, works_dir, clean, inventory, problem_files
                )
            finally:
                _restore_maps(game_path, temporary, problem_files, message_queue)
        message_queue.put(("status", f"文本导出{status}"))
    except Exception as e:
        log.exception("导出文本任务执行期间发生意外错误。")
        message_queue.put(("error", f"导出文本过程中发生严重错误: {e}"))
        message_queue.put(("status", "导出文本失败"))
    finally:
        message_queue.put(("done", None))
