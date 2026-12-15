# core/tasks/json_creation.py
import os
import re
import json
import logging
from pathlib import Path
from collections import Counter
from core.engines import picture_blocks
from core.engines import wolf as wolf_engine
from core.utils import file_system, text_processing # 需要文件名清理
from core.utils.engine_detection import detect_game_engine

log = logging.getLogger(__name__)

# 定义表示无脸图/默认发言人的特殊标识符
DEFAULT_SPEAKER_ID = "NARRATION" # 用于旁白或Page开始时无明确脸图的情况
SYSTEM_TEXT_SPEAKER_ID = "SYSTEM"  # 用于系统词条、非对话文本
ERASE_COMMAND_ID = "_ERASE_FACE_" # 用于内部标记Erase指令
MULTILINE_BLOCK_MARKERS = {
    "Message", "StringPicture", "ScrollText", "WOLFText", "WOLFLogic",
}

# 正则表达式预编译
RE_MARKER_LINE = re.compile(r'#(.+)#')
# 新的思路：先检查是否是脸图指令行，再提取内容
RE_IS_FACE_GRAPHIC_LINE = re.compile(r"^\s*\{{2,}.*?Select Face Graphic:.*?\}{2,}\s*$", re.IGNORECASE)
RE_EXTRACT_FACE_GRAPHIC_CONTENT = re.compile(r"Select Face Graphic:(.*)", re.IGNORECASE) # 提取 "Select Face Graphic:" 之后的内容

RE_PAGE_SEPARATOR = re.compile(r"^(?:-{5,}Page\d+-{5,}|={5,}Page\d+={5,}|\*{5,}Entry\d+\*{5,})$", re.IGNORECASE)


def _is_multiline_block_marker(marker):
    return marker in MULTILINE_BLOCK_MARKERS or marker.startswith("PluginCommand_")


class _ScriptEntries(dict):
    def __init__(self):
        super().__init__()
        self.order = []


def _store_extracted_string(
    strings, original, translated, marker, speaker_id,
    wolf_code=None, wolf_export_schema=None,
):
    strings.order.append(original)
    metadata = strings.get(original)
    if metadata is None:
        metadata = {
            "text_to_translate": translated,
            "original_marker": marker,
            "speaker_id": speaker_id,
        }
        strings[original] = metadata
    if wolf_code:
        codes = metadata.setdefault("wolf_codes", [])
        if wolf_code not in codes:
            codes.append(wolf_code)
        if wolf_export_schema != wolf_engine.WOLF_EXPORT_SCHEMA:
            raise ValueError("WOLF 导出版本无效，请重新导出翻译文本")
        previous_schema = metadata.setdefault("wolf_export_schema", wolf_export_schema)
        if previous_schema != wolf_export_schema:
            raise ValueError("同一 WOLF 文本混入了不同版本的导出数据")


def _parse_face_graphic_command_details(command_details_str):
    """
    解析 "Select Face Graphic:" 指令的冒号之后的内容。
    Args:
        command_details_str (str): 例如 "u30b7u30e7u30a6A, 7, Left, Flip Horizontal" 或 "Erase"
    Returns:
        str or None: 解析后的 speaker_id (例如 "u30b7u30e7u30a6A_7", ERASE_COMMAND_ID)，
                     如果无法解析，则返回 None。
    """
    details_lower = command_details_str.strip().lower()

    if details_lower == "erase":
        log.debug(f"    _parse_face_graphic_command_details: 解析到 'erase' -> {ERASE_COMMAND_ID}")
        return ERASE_COMMAND_ID

    parts = [p.strip() for p in command_details_str.split(',')]
    face_name_raw = parts[0]

    if not face_name_raw: # 脸图名为空，例如 ", 0"
        log.debug(f"    _parse_face_graphic_command_details: 脸图名为空 ('{command_details_str}') -> {ERASE_COMMAND_ID}")
        return ERASE_COMMAND_ID

    face_name = face_name_raw.strip('\'"') # 移除可能的引号

    # 再次检查 face_name 是否为 "Erase" (不区分大小写)
    if face_name.lower() == "erase":
        log.debug(f"    _parse_face_graphic_command_details: 解析到脸图名为 'erase' -> {ERASE_COMMAND_ID}")
        return ERASE_COMMAND_ID

    face_index_str = None
    if len(parts) > 1:
        face_index_str = parts[1]

    if face_index_str and face_index_str.isdigit():
        final_id = f"{face_name}_{face_index_str}"
        log.debug(f"    _parse_face_graphic_command_details: 解析到 '{command_details_str}' -> '{final_id}'")
        return final_id
    elif face_name: # 只有文件名，没有有效索引
        log.debug(f"    _parse_face_graphic_command_details: 解析到 '{command_details_str}' (只有文件名) -> '{face_name}'")
        return face_name

    log.warning(f"    _parse_face_graphic_command_details: 未能从 '{command_details_str}' 中解析出有效ID。")
    return None


def _script_values(lines, start, marker):
    """Read a complete block or one system field, preserving source line endings."""
    if marker == "Choice" or _is_multiline_block_marker(marker):
        end = start
        while end < len(lines) and lines[end].strip() != "##":
            end += 1
        content = lines[start:end]
        if marker == "Choice":
            values = [line.strip() for line in content]
        else:
            values = ["".join(content).rstrip("\n")]
        return values, min(end + 1, len(lines))
    if start < len(lines):
        return [lines[start].strip()], start + 1
    return [], start


def _extract_strings_from_file(file_path, require_wolf_metadata=False):
    """Extract script entries in source order, keeping individual picture references."""
    strings_with_metadata = _ScriptEntries()
    current_speaker_id = DEFAULT_SPEAKER_ID
    current_line_number_for_log = 0
    current_page_for_log = "Page_Unknown_Init"
    pending_wolf_code = None
    pending_wolf_export_schema = None
    pending_wolf_marker = None
    saw_wolf_metadata = False

    log.debug(f"开始解析文件: '{os.path.basename(file_path)}', 初始 Speaker ID: '{current_speaker_id}'")

    try:
        with open(file_path, 'r', encoding='utf-8-sig', errors='replace') as file: # 使用 'utf-8-sig' 处理BOM
            lines = file.readlines()

        picture_counts = Counter()
        i = 0
        while i < len(lines):
            current_line_number_for_log = i + 1
            line_content = lines[i]
            line_content_stripped = line_content.strip()

            if line_content.startswith("#PictureText# "):
                identifier, original, i = picture_blocks.read_block(lines, i)
                picture_counts[identifier] += 1
                key = picture_blocks.entry_key(identifier, picture_counts[identifier], original)
                strings_with_metadata.order.append(key)
                strings_with_metadata[key] = {
                    "text_to_translate": original, "original_marker": "PictureText",
                    "speaker_id": DEFAULT_SPEAKER_ID, "picture_id": identifier,
                }
                continue

            if line_content.startswith("@WOLF "):
                encoded = line_content[6:].strip()
                try:
                    metadata = wolf_engine._decode_metadata(encoded)
                    if metadata.get("wolf_export_schema") != wolf_engine.WOLF_EXPORT_SCHEMA:
                        raise ValueError("WOLF StringScripts 版本已过期，请重新导出翻译文本")
                    expected_code = wolf_engine._translation_code(metadata)
                    if metadata.get("wolf_code") != expected_code:
                        raise ValueError("WOLF StringScripts 结构 Code 无效，请重新导出翻译文本")
                    pending_wolf_code = expected_code
                    pending_wolf_export_schema = metadata["wolf_export_schema"]
                    pending_wolf_marker = metadata.get("marker", "Message")
                    saw_wolf_metadata = True
                except (ValueError, TypeError, json.JSONDecodeError) as error:
                    raise ValueError(f"无效的 WOLF 条目元数据: {error}") from error
                i += 1
                continue

            # 1. 检查是否是Page分隔符
            page_match = RE_PAGE_SEPARATOR.match(line_content_stripped)
            if page_match:
                current_page_for_log = page_match.group(0)
                previous_speaker_id = current_speaker_id
                current_speaker_id = DEFAULT_SPEAKER_ID
                log.debug(f"  [L{current_line_number_for_log}, {current_page_for_log}] Page分隔符. Speaker ID 从 '{previous_speaker_id}' 重置为 '{current_speaker_id}'.")
                i += 1
                continue

            # 2. 检查是否是脸图指令
            if RE_IS_FACE_GRAPHIC_LINE.match(line_content_stripped):
                extract_match = RE_EXTRACT_FACE_GRAPHIC_CONTENT.search(line_content_stripped)
                if extract_match:
                    command_details_dirty = extract_match.group(1)
                    command_details_cleaned = command_details_dirty.split('}', 1)[0].strip()
                    log.debug(f"  [L{current_line_number_for_log}, {current_page_for_log}] 识别到脸图指令. 待解析内容: '{command_details_cleaned}'")

                    parsed_id = _parse_face_graphic_command_details(command_details_cleaned)
                    previous_speaker_id = current_speaker_id
                    if parsed_id == ERASE_COMMAND_ID:
                        current_speaker_id = DEFAULT_SPEAKER_ID
                        log.debug(f"    脸图指令 Erase. Speaker ID 从 '{previous_speaker_id}' 重置为 '{current_speaker_id}'.")
                    elif parsed_id:
                        current_speaker_id = parsed_id
                        log.debug(f"    脸图指令. Speaker ID 从 '{previous_speaker_id}' 更新为 '{current_speaker_id}'.")
                    else:
                        log.warning(f"    未能有效解析脸图指令细节: '{command_details_cleaned}'. Speaker ID ('{current_speaker_id}') 保持不变.")
                else:
                    log.warning(f"  [L{current_line_number_for_log}, {current_page_for_log}] 行 '{line_content_stripped[:50]}...' 疑似脸图指令但无法提取内容 (RE_EXTRACT_FACE_GRAPHIC_CONTENT 未匹配).")
                i += 1
                continue

            # 3. 检查是否是文本标记行
            marker = RE_MARKER_LINE.match(line_content_stripped)
            i += 1
            if marker is None:
                continue
            original_marker = marker.group(1)
            if require_wolf_metadata and pending_wolf_code is None:
                raise ValueError(
                    "WOLF StringScripts 缺少当前版本元数据，请重新导出翻译文本"
                )
            if pending_wolf_code and original_marker != pending_wolf_marker:
                raise ValueError(
                    f"WOLF 文本标记与元数据不一致: "
                    f"{original_marker!r} != {pending_wolf_marker!r}"
                )
            values, i = _script_values(lines, i, original_marker)
            if not values and original_marker != "Choice":
                log.warning(f"    标记 #{original_marker}# (在 L{current_line_number_for_log}) 后没有内容行.")
            speaker = current_speaker_id if original_marker == "Message" else SYSTEM_TEXT_SPEAKER_ID
            for original in values:
                if original:
                    _store_extracted_string(
                        strings_with_metadata, original, text_processing.convert_half_to_full_katakana(original),
                        original_marker, speaker, pending_wolf_code, pending_wolf_export_schema,
                    )
            pending_wolf_code = pending_wolf_export_schema = pending_wolf_marker = None

        if pending_wolf_code is not None:
            raise ValueError("WOLF 条目元数据后缺少文本标记")
        if require_wolf_metadata and not saw_wolf_metadata:
            raise ValueError("WOLF StringScripts 不含当前版本元数据，请重新导出翻译文本")
        log.debug(f"完成文件解析: '{os.path.basename(file_path)}'. 共提取 {len(strings_with_metadata)} 条数据.")
        if picture_counts:
            for index, key in enumerate(strings_with_metadata.order):
                strings_with_metadata[key].setdefault("source_positions", []).append(index)
        return dict(strings_with_metadata)

    except FileNotFoundError:
        log.error(f"读取文件失败: {file_path} 未找到。")
        raise
    except Exception as e:
        log.exception(f"处理文件 '{os.path.basename(file_path)}' (行 ~{current_line_number_for_log}) 时发生严重错误: {e}")
        raise


# --- 主任务函数 ---
def run_create_json(game_path, works_dir, message_queue):
    """
    遍历 StringScripts 目录，提取文本及其元数据，并按文件名组织创建未翻译的 JSON 文件。
    """
    try:
        message_queue.put(("status", "正在提取文本并创建 JSON (按文件组织)...")) # 状态消息更新
        message_queue.put(("log", ("normal", "步骤 3: 开始创建未翻译的 JSON 文件 (按文件组织)..."))) # 日志消息更新

        string_scripts_path = os.path.join(game_path, "StringScripts")
        if not os.path.isdir(string_scripts_path):
            message_queue.put(("error", f"未找到 StringScripts 目录: {string_scripts_path}，请先导出文本。"))
            message_queue.put(("status", "创建 JSON 失败"))
            message_queue.put(("done", None))
            return
        detected_game = detect_game_engine(game_path)
        is_wolf_game = bool(detected_game and detected_game.engine == "wolf")

        game_folder_name = text_processing.sanitize_filename(os.path.basename(game_path))
        if not game_folder_name: game_folder_name = "UntitledGame"
        work_game_dir = os.path.join(works_dir, game_folder_name)
        untranslated_dir = os.path.join(work_game_dir, "untranslated")

        if not file_system.ensure_dir_exists(work_game_dir):
            raise OSError(f"无法创建或访问游戏特定工作目录: {work_game_dir}")
        if not file_system.ensure_dir_exists(untranslated_dir):
            raise OSError(f"无法创建或访问 untranslated 目录: {untranslated_dir}")
        json_path = os.path.join(untranslated_dir, "translation.json")
        if os.path.exists(json_path) and not file_system.safe_remove(json_path):
            raise OSError(f"无法废弃旧版未翻译 JSON: {json_path}")

        message_queue.put(("log", ("normal", f"将在以下目录创建 JSON: {untranslated_dir}")))

        # *** 主要改动点：创建按文件名组织的顶层字典 ***
        file_organized_data = {}
        processed_file_count = 0
        total_extracted_entries_across_all_files = 0 # 用于统计总条目数

        log.info(f"开始扫描 StringScripts 目录并按文件组织数据: {string_scripts_path}")
        picture_owners = {}
        picture_types = {}
        layout_file = Path(string_scripts_path) / "PictureText" / "layout.json"
        if layout_file.is_file():
            from core.engines.rm_picture_text import picture_type_index
            picture_types = picture_type_index(json.loads(layout_file.read_text(encoding="utf-8")))
        for root_dir, dirs, files_in_dir in os.walk(string_scripts_path):
            dirs.sort()
            files_in_dir.sort()
            for file_name in files_in_dir:
                if file_name.lower().endswith('.txt'):
                    file_path = os.path.join(root_dir, file_name)
                    file_key_in_json = os.path.relpath(file_path, string_scripts_path)
                    relative_parts = os.path.normpath(file_key_in_json).split(os.sep)
                    if len(relative_parts) >= 2 and [part.casefold() for part in relative_parts[:2]] == ["wolf", "logic"]:
                        continue

                    message_queue.put(("log", ("debug", f"正在解析文件: {file_key_in_json}")))

                    # 调用 _extract_strings_from_file 获取该文件的所有文本和元数据
                    data_from_single_file = _extract_strings_from_file(
                        file_path,
                        require_wolf_metadata=(
                            is_wolf_game
                            or bool(relative_parts and relative_parts[0].casefold() == "wolf")
                        ),
                    )

                    if data_from_single_file: # 只有当文件中有数据时才添加
                        for key, row in data_from_single_file.items():
                            if "picture_id" in row:
                                if row["picture_id"] in picture_types:
                                    row["picture_type"] = picture_types[row["picture_id"]]
                                owner = picture_owners.setdefault(row["picture_id"], [file_key_in_json, key])
                                if owner != [file_key_in_json, key]:
                                    row["picture_ref"] = owner
                        file_organized_data[file_key_in_json] = data_from_single_file
                        total_extracted_entries_across_all_files += len(data_from_single_file)
                        log.debug(f"文件 '{file_key_in_json}' 解析完成，提取 {len(data_from_single_file)} 条。")
                    else:
                        log.debug(f"文件 '{file_key_in_json}' 未提取到任何可翻译条目。")
                    processed_file_count += 1

        message_queue.put(("log", ("normal", f"已处理 {processed_file_count} 个文件。总共提取到 {total_extracted_entries_across_all_files} 个原文条目。")))

        if not file_organized_data: # 如果没有任何文件包含可翻译内容
            message_queue.put(("log", ("warning", "未从任何文件中提取到文本条目。生成的 JSON 文件将为空对象。")))

        message_queue.put(("log", ("normal", f"正在将按文件组织的文本及元数据写入 JSON 文件: {json_path}")))

        temporary_json_path = f"{json_path}.tmp"
        try:
            with open(temporary_json_path, 'w', encoding='utf-8') as json_file:
                json.dump(file_organized_data, json_file, ensure_ascii=False, indent=4) # 写入新的组织结构
                json_file.flush()
                os.fsync(json_file.fileno())
            os.replace(temporary_json_path, json_path)
            if (Path(game_path) / "RPG_RT.lmt").is_file():
                from core.utils.output_mode import picture_catalog_ready
                picture_catalog_ready(game_path, works_dir)
            message_queue.put(("success", f"按文件组织的未翻译 JSON 文件创建成功: {json_path}"))
            message_queue.put(("status", "创建 JSON 文件完成"))
            message_queue.put(("done", None))
        except Exception as write_err:
            if os.path.exists(temporary_json_path):
                file_system.safe_remove(temporary_json_path)
            log.exception(f"写入 JSON 文件失败: {json_path} - {write_err}")
            message_queue.put(("error", f"写入 JSON 文件失败: {write_err}"))
            message_queue.put(("status", "创建 JSON 失败"))
            message_queue.put(("done", None))

    except OSError as os_err:
        log.exception(f"文件系统操作失败，无法继续创建JSON: {os_err}")
        message_queue.put(("error", f"文件系统错误: {os_err}"))
        message_queue.put(("status", "创建 JSON 失败 (文件系统问题)"))
        message_queue.put(("done", None))
    except Exception as e:
        log.exception("创建 JSON 文件任务执行期间发生意外错误。")
        message_queue.put(("error", f"创建 JSON 文件过程中发生严重错误: {e}"))
        message_queue.put(("status", "创建 JSON 失败"))
        message_queue.put(("done", None))
