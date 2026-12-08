# core/external/rpgrewriter.py
import os
import subprocess
import logging
import sys
import platform
from core.utils.file_system import get_modules_path
from core.error_reports import failed_tool

log = logging.getLogger(__name__)

# 定义 RPGRewriter.exe 的路径
RPGREWRITER_EXE_PATH = os.path.join(get_modules_path(), "RPGRewriter", "RPGRewriter.exe")

# --- RPGRewriter 核心交互函数 ---

def run_rpgrewriter_command(lmt_path, command_args, interact_input=None, *, force_resave=False):
    """
    执行 RPGRewriter 命令。

    Args:
        lmt_path (str): 游戏 RPG_RT.lmt 文件的完整路径。
        command_args (list): 传递给 RPGRewriter.exe 的参数列表 (不包括 exe 本身和 lmt_path)。
        interact_input (str, optional): 需要通过 stdin 输入的文本 (例如 "Y\n")。默认为 None。

    Returns:
        tuple: (return_code, stdout, stderr)
               return_code (int): 进程退出码。
               stdout (str): 标准输出内容。
               stderr (str): 标准错误内容。
    """
    if not os.path.exists(RPGREWRITER_EXE_PATH):
        log.error(f"RPGRewriter.exe 未找到: {RPGREWRITER_EXE_PATH}")
        raise FileNotFoundError(f"RPGRewriter.exe 未找到: {RPGREWRITER_EXE_PATH}")
    if not os.path.exists(lmt_path):
        log.error(f"游戏 LMT 文件未找到: {lmt_path}")
        raise FileNotFoundError(f"游戏 LMT 文件未找到: {lmt_path}")

    # 确定运行目录（通常是包含 .lmt 的目录）
    run_dir = os.path.dirname(lmt_path)
    # 如果需要，在工作目录中运行 RPGRewriter，因为它可能依赖工作目录生成文件
    # program_dir = os.path.dirname(RPGREWRITER_EXE_PATH)

    # 完整命令列表
    full_command = [RPGREWRITER_EXE_PATH, lmt_path] + command_args
    if force_resave:
        full_command.append("-forceresave")

    creation_flags = 0
    if platform.system() == "Windows":
        creation_flags = subprocess.CREATE_NO_WINDOW # 0x08000000

    log.info(f"执行 RPGRewriter 命令: {' '.join(full_command)} (工作目录: {run_dir})")

    try:
        # 使用 Popen 处理可能的交互
        process = subprocess.Popen(
            full_command,
            stdin=subprocess.PIPE if interact_input else None,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,          # 使用文本模式读写 stdout/stderr
            encoding=sys.getdefaultencoding(), # 尝试使用系统默认编码，减少乱码问题
            errors='replace',   # 替换无法解码的字符
            cwd=run_dir,         # 在 lmt 文件所在目录执行
            # cwd=program_dir     # 或者在程序所在目录执行？取决于 RPGRewriter 行为
            creationflags=creation_flags,
        )

        stdout, stderr = process.communicate(input=interact_input if interact_input else None)
        return_code = process.returncode
        failed_tool.set({"name": "RPGRewriter", "exitCode": return_code, "stdout": stdout[-48000:],
                         "stderr": stderr[-48000:], "truncated": len(stdout)>48000 or len(stderr)>48000,
                         "sizeBytes": os.path.getsize(RPGREWRITER_EXE_PATH)} if return_code else None)

        # 日志记录输出（截断长输出）
        stdout_log = stdout.strip() if stdout else ""
        stderr_log = stderr.strip() if stderr else ""
        log.debug(f"RPGRewriter 命令完成。退出码: {return_code}")
        if stdout_log:
            log.debug(f"RPGRewriter stdout (前500字符): {stdout_log[:500]}{'...' if len(stdout_log) > 500 else ''}")
        if stderr_log:
            log.warning(f"RPGRewriter stderr (前500字符): {stderr_log[:500]}{'...' if len(stderr_log) > 500 else ''}")

        return return_code, stdout_log, stderr_log

    except FileNotFoundError:
        log.exception(f"执行失败: RPGRewriter.exe 或其依赖项未找到 ({RPGREWRITER_EXE_PATH})")
        raise # 重新抛出异常，让上层处理
    except Exception as e:
        log.exception(f"执行 RPGRewriter 命令时发生意外错误: {e}")
        # 返回一个明确的错误状态，而不是抛出通用异常
        return -1, "", f"执行 RPGRewriter 时发生 Python 内部错误: {e}"


# --- 特定命令的封装 (可选，但能简化 tasks 模块) ---

def generate_filelist(lmt_path, source_encoding):
    """
    调用 RPGRewriter 生成 filelist.txt。
    RPGRewriter 会在程序执行目录下生成 filelist.txt。

    Args:
        lmt_path (str): 游戏 LMT 文件路径。

    Returns:
        bool: True 如果成功生成 filelist.txt，False 否则。
        str: 生成的 filelist.txt 的完整路径 (如果成功)，或 None。
    """
    args = ["-F", "Y"] # 命令参数生成 filelist.txt
    args.extend(["-readcode", str(source_encoding), "-filereadcode", str(source_encoding), "-miscreadcode", str(source_encoding)])
    return_code, _, stderr = run_rpgrewriter_command(lmt_path, args)

    # RPGRewriter 会在 *RPGRewriter.exe 所在目录* 或 *工作目录* 生成 filelist.txt
    # 根据 run_rpgrewriter_command 的 cwd 设置，我们假设在 lmt_path 目录
    expected_filelist_path = os.path.join(os.path.dirname(lmt_path), "filelist.txt")
    # 或者在程序执行目录？这里需要确认 RPGRewriter 的实际行为
    # expected_filelist_path = os.path.join(PROGRAM_DIR, "filelist.txt") # 备选

    if return_code == 0 and os.path.exists(expected_filelist_path):
        log.info(f"成功生成 filelist.txt: {expected_filelist_path}")
        return True, expected_filelist_path
    else:
        log.error(f"生成 filelist.txt 失败。退出码: {return_code}, Stderr: {stderr}")
        if not os.path.exists(expected_filelist_path):
            log.error(f"未能找到生成的 filelist.txt 于: {expected_filelist_path}")
        return False, None

def validate_rename_input(lmt_path):
    """
    调用 RPGRewriter 使用 input.txt 验证文件名 (相当于原脚本的 -V)。
    RPGRewriter 需要 input.txt 文件存在于工作目录中。

    Args:
        lmt_path (str): 游戏 LMT 文件路径。

    Returns:
        tuple: (return_code, stdout, stderr)
    """
    args = ["-V"]
    # 确保 input.txt 在 lmt_path 所在目录
    input_txt_path = os.path.join(os.path.dirname(lmt_path), "input.txt")
    if not os.path.exists(input_txt_path):
         log.error(f"验证重命名前未找到 input.txt: {input_txt_path}")
         # 返回错误码，避免执行命令
         return -1, "", f"未找到 input.txt: {input_txt_path}"
         
    return run_rpgrewriter_command(lmt_path, args)

def rewrite_game_data(lmt_path, rewrite_all=True, log_filename=None, *, source_encoding):
    """
    调用 RPGRewriter 重写游戏数据 (-rewrite)。
    需要 input.txt 存在于工作目录。
    需要用户交互输入 "Y"。
    按当前源编码读取并写回，不在重写文件名时切换编码。

    Args:
        lmt_path (str): 游戏 LMT 文件路径。
        rewrite_all (bool): 是否使用 -all 参数。默认为 True。
        log_filename (str, optional): 指定日志文件名 (不含路径)。如果为 None 或空，则不记录日志。

    Returns:
        tuple: (return_code, stdout, stderr)
    """
    args = ["-rewrite"]
    for argument in ("-readcode", "-filereadcode", "-miscreadcode", "-writecode", "-filewritecode", "-miscwritecode"):
        args.extend([argument, str(source_encoding)])
    if rewrite_all:
        args.append("-all")
    if log_filename:
        args.extend(["-log", log_filename])
    else:
        # RPGRewriter 可能不允许没有 log 参数？或者需要指定 null？
        # 根据原脚本逻辑，指定 "null" 来避免生成文件
        args.extend(["-log", "null"])

    # 确保 input.txt 在 lmt_path 所在目录
    input_txt_path = os.path.join(os.path.dirname(lmt_path), "input.txt")
    if not os.path.exists(input_txt_path):
         log.error(f"重写数据前未找到 input.txt: {input_txt_path}")
         return -1, "", f"未找到 input.txt: {input_txt_path}"

    return run_rpgrewriter_command(lmt_path, args, interact_input="Y\n")

def export_scope_args(export_scope):
    args = []
    for config_key, argument in (
        ("map_names", "-mapnames"),
        ("map_event_names", "-mapeventnames"),
        ("switch_names", "-switchnames"),
        ("variable_names", "-variablenames"),
        ("common_event_names", "-commoneventnames"),
        ("troop_names", "-troopnames"),
    ):
        args.extend([argument, "Y" if export_scope.get(config_key, False) else "N"])
    return args

def export_text_command(lmt_path, source_encoding, export_scope, *, picture_index=None):
    """
    执行导出文本的命令。

    Args:
        lmt_path (str): 游戏 LMT 文件路径。
        source_encoding (str): 读取时使用的源编码代号 (如 "932")。

    Returns:
        tuple: (return_code, stdout, stderr)
    """
    args = ["-export", "-readcode", str(source_encoding), "-filereadcode", str(source_encoding), "-miscreadcode", str(source_encoding)]
    args.extend(export_scope_args(export_scope))
    if picture_index is not None:
        args.extend(["-pictureblocks", str(picture_index)])
    # 注意：这个命令不需要交互输入
    return run_rpgrewriter_command(lmt_path, args)

def import_text_command(lmt_path, source_encoding, target_encoding, width_table=None):
    """
    执行导入文本的命令。

    Args:
        lmt_path (str): 游戏 LMT 文件路径。
        source_encoding (str): 游戏数据当前使用的源编码代号 (如 "932")。
        target_encoding (str): 写入时使用的目标编码代号 (如 "936")。

    Returns:
        tuple: (return_code, stdout, stderr)
    """
    length_mode = "2" if str(target_encoding) == "65001" else "1"
    args = ["-import", "-readcode", str(source_encoding), "-filereadcode", str(source_encoding), "-miscreadcode", str(source_encoding), "-writecode", str(target_encoding), "-filewritecode", str(target_encoding), "-miscwritecode", str(target_encoding), "-nolimit", length_mode]
    # 注意：这个命令不需要交互输入
    if width_table is not None:
        args.extend(["-widthtable", str(width_table)])
    return run_rpgrewriter_command(lmt_path, args)


def transcode_game_data(lmt_path, source_encoding, target_encoding):
    """在调用方的临时目录中统一重存 LDB/LMT/LMU，包括文本未变化的文件。"""
    input_path = os.path.join(os.path.dirname(lmt_path), ".windy-encoding-input.txt")
    with open(input_path, "w", encoding="utf-8") as output:
        output.write("")
    args = ["-rewrite", "-all", "-input", ".windy-encoding-input", "-log", "null", "-nolimit", "2"]
    for argument in ("-readcode", "-filereadcode", "-miscreadcode"):
        args.extend([argument, str(source_encoding)])
    for argument in ("-writecode", "-filewritecode", "-miscwritecode"):
        args.extend([argument, str(target_encoding)])
    return run_rpgrewriter_command(lmt_path, args, interact_input="Y\n", force_resave=True)
