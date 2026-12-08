# core/tasks/export.py
import os
import re
import shutil # <--- 新增导入
import logging
import subprocess
import tempfile
import time # 用于短暂等待
from pathlib import Path
from core.error_reports import PictureDiagnostics
from core.external import easyrpg, rpgrewriter
from core.utils import file_system
from core.utils import rpg_rt_ini
from core.utils.engine_detection import detect_game_engine

log = logging.getLogger(__name__)

# --- 导出文本任务 ---
def run_export(game_path, source_encoding, export_scope, message_queue, *, works_dir=None):
    """
    执行导出文本到 StringScripts 文件夹的流程。
    包含处理 RPGRewriter 导出失败时移动问题地图文件的逻辑。
    成功导出后，会备份 StringScripts 到 StringScripts_Origin。

    Args:
        game_path (str): 游戏根目录路径。
        source_encoding (str): 导出时使用的读取编码选择（如 "auto" 或 "932"）。
        message_queue (queue.Queue): 用于向主线程发送消息的队列。
    """
    picture_temp = None
    try:
        detected = detect_game_engine(game_path)
        if detected and detected.engine == "wolf":
            message_queue.put(("status", "正在导出文本 (WOLF)..."))
            message_queue.put(("log", ("normal", "步骤 1(WOLF): 导出文本到 StringScripts...")))
            try:
                from core.engines import wolf

                file_count, entry_count = wolf.export_to_string_scripts(game_path, message_queue)
                message_queue.put(("success", f"WOLF 文本导出完成：{file_count} 个文件，{entry_count} 条。"))
                message_queue.put(("status", "文本导出完成(WOLF)"))
            except Exception as e:
                log.exception("WOLF 导出失败。")
                message_queue.put(("error", f"WOLF 导出失败: {e}"))
                message_queue.put(("status", "导出文本失败"))
            finally:
                message_queue.put(("done", None))
            return
        if detected and detected.engine == "vxace":
            message_queue.put(("status", "正在导出文本 (VX Ace)..."))
            message_queue.put(("log", ("normal", "步骤 1(VX Ace): 导出文本到 StringScripts...")))
            try:
                from core.engines import vxace

                vxace.export_to_string_scripts(game_path, message_queue)
                message_queue.put(("success", "VX Ace 文本导出完成。"))
                message_queue.put(("status", "文本导出完成(VX Ace)"))
            except Exception as e:
                log.exception("VX Ace 导出失败。")
                message_queue.put(("error", f"VX Ace 导出失败: {e}"))
                message_queue.put(("status", "导出文本失败"))
            finally:
                message_queue.put(("done", None))
            return

        if detected and detected.engine == "mvmz":
            message_queue.put(("status", "正在导出文本 (MV/MZ)..."))
            message_queue.put(("log", ("normal", "步骤 1(MV/MZ): 导出文本到 StringScripts...")))
            try:
                from core.engines import mvmz

                mvmz.export_to_string_scripts(game_path, message_queue)
                message_queue.put(("success", "MV/MZ 文本导出完成。"))
                message_queue.put(("status", "文本导出完成(MV/MZ)"))
            except Exception as e:
                log.exception("MV/MZ 导出失败。")
                message_queue.put(("error", f"MV/MZ 导出失败: {e}"))
                message_queue.put(("status", "导出文本失败"))
            finally:
                message_queue.put(("done", None))
            return

        source_encoding = easyrpg.resolve_game_encoding(game_path, source_encoding)
        message_queue.put(("status", f"正在导出文本 (编码: {source_encoding})..."))
        message_queue.put(("log", ("normal", f"步骤 1: 开始导出文本 (读取编码: {source_encoding})...")))

        lmt_path = os.path.join(game_path, "RPG_RT.lmt")
        if not os.path.exists(lmt_path):
            message_queue.put(("error", f"未找到 RPG_RT.lmt 文件: {lmt_path}"))
            message_queue.put(("status", "导出文本失败"))
            message_queue.put(("done", None))
            return

        # 临时目录用于存放导出过程中出错的地图文件
        temp_problem_dir = os.path.join(game_path, "_temp_problem_files")
        # 先尝试清理可能残留的临时目录
        if os.path.exists(temp_problem_dir):
            log.warning(f"发现残留的临时问题文件目录，将尝试清理: {temp_problem_dir}")
            if not file_system.safe_remove(temp_problem_dir):
                 message_queue.put(("error", f"无法清理残留的临时目录: {temp_problem_dir}，导出可能受影响。"))
                 # 可以选择停止或继续
        # 创建新的临时目录
        if not file_system.ensure_dir_exists(temp_problem_dir):
             message_queue.put(("error", f"无法创建临时目录: {temp_problem_dir}"))
             message_queue.put(("status", "导出文本失败"))
             message_queue.put(("done", None))
             return

        from core.engines import rm_picture_text
        from core.utils.output_mode import record_picture_scan_locked
        picture_temp = tempfile.TemporaryDirectory(prefix=".windy-picture-", dir=game_path)
        picture_data = Path(picture_temp.name) / "PictureText"
        inventory_scripts = Path(picture_temp.name) / "FullScopeScripts" if works_dir else None
        picture_ready = False
        problem_files = [] # 记录移动到临时目录的文件名
        export_successful = False
        max_attempts = 50 # 最多尝试移动 50 个问题文件
        attempts = 0

        if works_dir:
            record_picture_scan_locked(game_path, works_dir, source_encoding, False)
        while not export_successful and attempts < max_attempts:
            attempts += 1
            message_queue.put(("log", ("normal", f"导出尝试 #{attempts}/{max_attempts}...")))

            if not picture_ready:
                try:
                    with PictureDiagnostics("scan", message_queue) as diagnostics:
                        rm_picture_text.prepare(
                            Path(game_path), picture_data, source_encoding,
                            inventory_scripts=inventory_scripts,
                            report_status=lambda text: message_queue.put(("status", text)),
                            on_issue=diagnostics.record,
                        )
                    picture_ready = True
                except rm_picture_text.PictureFrameIndexError as exc:
                    return_code, stdout, stderr = exc.result

            if picture_ready:
                message_queue.put(("status", f"正在导出文本 (编码: {source_encoding})..."))
                # --- 清理可能存在的旧 StringScripts ---
                # 在每次尝试导出前，清理旧的 StringScripts，确保导出是全新的
                string_scripts_path_cleanup = os.path.join(game_path, "StringScripts")
                if os.path.exists(string_scripts_path_cleanup):
                    log.info(f"尝试导出前清理旧的 StringScripts 目录: {string_scripts_path_cleanup}")
                    if not file_system.safe_remove(string_scripts_path_cleanup):
                        message_queue.put(("warning", f"清理旧的 StringScripts 目录失败，导出可能包含旧文件: {string_scripts_path_cleanup}"))
                        # 不中止，但发出警告
                    else:
                        log.info("旧的 StringScripts 目录已清理。")
                # -----------------------------------------

                clean_export = not os.path.exists(string_scripts_path_cleanup)
                index = picture_data / "blocks.json"
                return_code, stdout, stderr = rpgrewriter.export_text_command(
                    lmt_path, source_encoding, export_scope, picture_index=index if index.is_file() else None
                )

            if return_code == 0:
                if picture_data.is_dir():
                    if works_dir:
                        message_queue.put(("status", "正在备份扫描到的原图…"))
                        rm_picture_text.backup_picture_originals(Path(game_path), works_dir, picture_data / "original")
                    destination = Path(string_scripts_path_cleanup) / "PictureText"
                    destination.mkdir(parents=True, exist_ok=True)
                    for item in picture_data.iterdir():
                        target = destination / item.name
                        if item.is_dir() and target.is_dir():
                            shutil.copytree(item, target, dirs_exist_ok=True)
                        else:
                            item.replace(target)
                export_successful = True
                message_queue.put(("log", ("success", "RPGRewriter 导出命令成功完成！")))
                break # 成功则跳出循环

            else:
                # ... (处理导出失败和移动问题文件的逻辑保持不变) ...
                message_queue.put(("log", ("error", f"RPGRewriter 导出命令失败 (退出码: {return_code})。")))
                if stderr: message_queue.put(("log", ("error", f"错误信息: {stderr}")))

                # 检查是否是已知的可恢复错误 (如 IndexOutOfRange)
                if "IndexOutOfRange" in stderr or "OutOfRange" in stderr or "Index was outside the bounds" in stderr:
                    map_pattern = r"Extracting\s+(Map\d+\.lmu)"
                    maps_found = re.findall(map_pattern, stdout)

                    if maps_found:
                        problem_map_name = maps_found[-1]
                        problem_map_path = os.path.join(game_path, problem_map_name)
                        target_move_path = os.path.join(temp_problem_dir, problem_map_name)

                        if os.path.exists(problem_map_path):
                            log.warning(f"检测到潜在问题文件: {problem_map_name} (基于 RPGRewriter 输出和错误)。")
                            if file_system.safe_move(problem_map_path, target_move_path):
                                message_queue.put(("log", ("warning", f"已将问题文件 {problem_map_name} 暂时移至: {temp_problem_dir}，将重试导出。")))
                                if problem_map_name not in problem_files:
                                    problem_files.append(problem_map_name)
                                time.sleep(0.1)
                                continue
                            else:
                                message_queue.put(("error", f"移动问题文件 {problem_map_name} 失败，停止导出。"))
                                break
                        else:
                            log.error(f"RPGRewriter 报告了问题文件 {problem_map_name}，但在游戏目录中找不到它。")
                            message_queue.put(("error", f"无法定位问题文件 {problem_map_name}，停止导出。"))
                            break
                    else:
                        message_queue.put(("error", "导出失败，但无法从 RPGRewriter 输出确定具体问题文件，停止尝试。"))
                        break
                else:
                    message_queue.put(("error", "导出失败，遇到未知或无法恢复的 RPGRewriter 错误，停止尝试。"))
                    break

        # --- 导出循环结束 ---
        string_scripts_path = os.path.join(game_path, "StringScripts")
        backup_path = os.path.join(game_path, "StringScripts_Origin") # <--- 定义备份路径
        export_final_status = "失败"

        if export_successful:
            if os.path.exists(string_scripts_path):

                if export_scope.get("game_title", True):
                    ini_path = os.path.join(game_path, "RPG_RT.ini")
                    try:
                        ini_text, _ini_encoding = rpg_rt_ini.read_ini(
                            Path(ini_path), source_encoding
                        )
                        title = rpg_rt_ini.get_game_title(ini_text)
                        if title is None:
                            message_queue.put(("warning", "RPG_RT.ini 中未找到 GameTitle，跳过标题导出。"))
                        else:
                            with open(os.path.join(string_scripts_path, "title.txt"), "w", encoding="utf-8") as title_file:
                                title_file.write(f"#GameTitle#\n{title}\n")
                    except (OSError, UnicodeError, ValueError) as title_error:
                        message_queue.put(("warning", f"读取游戏标题失败，跳过标题导出: {title_error}"))

                # --- 新增：备份 StringScripts 到 StringScripts_Origin ---
                try:
                    message_queue.put(("status", "正在备份原始脚本…"))
                    message_queue.put(("log", ("normal", "正在备份原始 StringScripts 到 StringScripts_Origin...")))
                    if os.path.exists(backup_path):
                        log.info(f"发现已存在的备份目录，将先删除: {backup_path}")
                        if not file_system.safe_remove(backup_path):
                             message_queue.put(("warning", f"删除旧的 StringScripts_Origin 备份失败: {backup_path}，将尝试覆盖。"))
                             # 即使删除失败，copytree 可能会覆盖，所以继续尝试

                    robocopy = Path(os.environ.get("SystemRoot", "")) / "System32" / "robocopy.exe"
                    if os.name == "nt" and robocopy.is_file() and not os.path.exists(backup_path):
                        try:
                            copied = subprocess.run(
                                [str(robocopy), string_scripts_path, backup_path, "/E", "/MT:8",
                                 "/COPY:DAT", "/DCOPY:DAT", "/R:0", "/W:0",
                                 "/NFL", "/NDL", "/NJH", "/NJS", "/NP"],
                                stdout=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW,
                            ).returncode
                        except OSError:
                            copied = 8
                        if copied >= 8:
                            shutil.copytree(string_scripts_path, backup_path, dirs_exist_ok=True)
                    else:
                        shutil.copytree(string_scripts_path, backup_path)
                    message_queue.put(("log", ("success", "成功备份到 StringScripts_Origin。")))
                    # 备份成功不改变 export_final_status，因为它是关于导出本身的
                except Exception as backup_err:
                    log.exception(f"备份 StringScripts 到 StringScripts_Origin 失败。")
                    message_queue.put(("warning", f"警告：导出成功，但备份原始 StringScripts 到 StringScripts_Origin 失败: {backup_err}"))
                    # 备份失败只是一个警告，导出本身还是成功的
                else:
                    if works_dir and not problem_files:
                        record_picture_scan_locked(game_path, works_dir, source_encoding, True)
                # --- 备份结束 ---

                if works_dir and not problem_files and os.path.isdir(backup_path):
                    from .supplement import inventory
                    try:
                        collected = inventory_scripts if (inventory_scripts / "inventory.json").is_file() else None
                        inventory(game_path, works_dir, source_encoding, rebuild=True, scripts=collected,
                                  export_scope=export_scope if clean_export else None)
                    except (OSError, ValueError) as error:
                        log.warning("未能记录补充提取清单：%s", error)

                try:
                    # 统计文件数量
                    file_count = sum(len(files) for _, _, files in os.walk(string_scripts_path))
                    message_queue.put(("log", ("success", f"文本导出成功完成，生成 StringScripts 目录，共 {file_count} 个文件。")))
                    export_final_status = "成功"
                    if problem_files:
                         export_final_status = "部分成功"
                         message_queue.put(("log", ("warning", f"有 {len(problem_files)} 个地图文件在导出过程中被暂时移出: {', '.join(problem_files)}")))
                         message_queue.put(("success", f"文本导出部分完成。共 {file_count} 个文件。有 {len(problem_files)} 个地图文件未能导出。（原始文件已备份至 StringScripts_Origin）"))
                    else:
                        message_queue.put(("success", "文本导出成功完成。（原始文件已备份至 StringScripts_Origin）"))

                except Exception as count_err:
                    log.error(f"统计 StringScripts 文件数量时出错: {count_err}")
                    message_queue.put(("log", ("warning", "文本导出命令成功，但统计结果文件时出错。")))
                    export_final_status = "可能成功(统计失败)"
                    message_queue.put(("success", "文本导出过程已完成（结果文件统计失败）。（原始文件备份状态请见日志）"))
            else:
                 message_queue.put(("error", "RPGRewriter 命令返回成功，但未找到 StringScripts 目录。"))
                 export_final_status = "失败(目录未生成)"
        else:
             message_queue.put(("error", "文本导出未能成功完成。"))
             export_final_status = "失败"

        # --- 清理：移回问题文件 ---
        # ... (移回逻辑保持不变) ...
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

        # --- 清理：删除空的临时目录 ---
        # ... (清理逻辑保持不变) ...
        try:
             if os.path.exists(temp_problem_dir) and not os.listdir(temp_problem_dir):
                 file_system.safe_remove(temp_problem_dir)
                 message_queue.put(("log", ("normal", "已清理空的临时问题文件目录。")))
             elif os.path.exists(temp_problem_dir):
                 message_queue.put(("log", ("warning", f"临时问题文件目录非空，已保留: {temp_problem_dir}")))
        except Exception as rmdir_err:
             log.error(f"清理临时目录时出错: {temp_problem_dir} - {rmdir_err}")


        message_queue.put(("status", f"文本导出{export_final_status}"))
        message_queue.put(("done", None))

    except Exception as e:
        log.exception("导出文本任务执行期间发生意外错误。")
        message_queue.put(("error", f"导出文本过程中发生严重错误: {e}"))
        message_queue.put(("status", "导出文本失败"))
        message_queue.put(("done", None))
        # 尝试在异常情况下也清理临时文件
        try:
            temp_dir = os.path.join(game_path, "_temp_problem_files")
            if os.path.exists(temp_dir):
                log.info("尝试在异常处理中清理临时文件...")
                file_system.safe_remove(temp_dir)
        except Exception as final_cleanup_err:
            log.error(f"异常处理中清理临时目录失败: {final_cleanup_err}")

    finally:
        if picture_temp is not None:
            picture_temp.cleanup()
