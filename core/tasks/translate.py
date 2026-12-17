# core/tasks/translate.py
import os
import json
import csv
import re
import time
import logging
import threading
from pathlib import Path
from concurrent.futures import ThreadPoolExecutor, wait, FIRST_COMPLETED, CancelledError
from core.api_clients import deepseek
from core.engines.picture_blocks import translation_owner
from core.utils import file_system, text_processing, default_database, control_tokens
from core.utils.engine_detection import detect_game_engine
from core.config import DEFAULT_WORLD_DICT_CONFIG
from collections import OrderedDict
from core.tasks.translation_runtime import TranslationSession, TranslationPaused, translate_batch
from core.tasks.translation_protocol import pack_batches

log = logging.getLogger(__name__)

WOLF_API_TAG_RE = re.compile(r"\{\{WINDY_WOLF_(\d+)_([0-9a-f]{8})\}\}", re.IGNORECASE)
WOLF_API_MASK_RE = re.compile(r"\[\[W\d+:[0-9a-f]{4}\]\]", re.IGNORECASE)
# A parenthesized face can use kana for its face or waving hands.
MONSTER_FACE_RE = re.compile(
    r"[ノヽヾ]*[(（](?:ツ|[・ωдД∀▽△≧≦゜゛´｀`'＊*^＾._;；><＞＜ノＴ￣° 　-]+)[)）][ノヽヾ]*"
)


def _mask_wolf_transport(text, optional_tags=()):
    if WOLF_API_MASK_RE.search(text):
        return text, ()
    optional = set(optional_tags)
    mappings = []

    def replace(match):
        if match.group(0) in optional:
            return ""
        mask = f"[[W{match.group(1)}:{match.group(2)[:4]}]]"
        mappings.append((mask, match.group(0)))
        return mask

    return WOLF_API_TAG_RE.sub(replace, text), tuple(mappings)


def _restore_wolf_transport_masks(text, mappings):
    if not mappings:
        return True, text, ""
    expected = [mask for mask, _tag in mappings]
    actual = WOLF_API_MASK_RE.findall(text)
    if actual != expected:
        return False, text, f"WOLF API 短标签序列不一致: {expected!r} != {actual!r}"
    restored = text
    for mask, tag in mappings:
        restored = restored.replace(mask, tag, 1)
    return True, restored, ""


def _protected_literals_for_text(text, protected_literals):
    quote_pairs = (("「", "」"), ("『", "』"), ('"', '"'), ("'", "'"))
    selected = []
    for literal in protected_literals:
        if any(f"{left}{literal}{right}" in text for left, right in quote_pairs):
            selected.append(literal)
    return selected

# --- 批量翻译工作单元 (与上一版几乎一致，增加了 current_processing_file_name 的使用) ---
def _translate_batch_with_retry(
    batch_metadata_items, context_metadata_items, character_dictionary,
    entity_dictionary, api_client, config, error_log_path, error_log_lock,
    current_processing_file_name=None, previous_failures=None,
):
    return translate_batch(
        batch_metadata_items, context_metadata_items, character_dictionary,
        entity_dictionary, api_client, config, current_processing_file_name,
    )


def _translation_worker(
    batch_metadata_items,
    context_metadata_items_for_batch,
    source_file_name_for_worker, # 新增：当前批次所属的文件名
    character_dictionary,
    entity_dictionary,
    api_client,
    config,
    error_log_path,
    error_log_lock
):
    """
    处理一个批次的翻译任务，并返回结果及其源文件名。
    """
    if not batch_metadata_items:
        log.warning(f"工作线程收到来自文件 '{source_file_name_for_worker or 'N/A'}' 的空批次，跳过。")
        return source_file_name_for_worker, {} # 返回空结果

    batch_processing_result = {} # 用于存储此worker处理的结果

    try:
        batch_processing_result = _translate_batch_with_retry(
            batch_metadata_items,
            context_metadata_items_for_batch,
            character_dictionary,
            entity_dictionary,
            api_client,
            config,
            error_log_path,
            error_log_lock,
            source_file_name_for_worker
        )
        log.debug(f"工作线程完成文件 '{source_file_name_for_worker or 'N/A'}' 的批次处理，大小: {len(batch_metadata_items)}。")
    except TranslationPaused:
        raise
    except Exception as error:
        session = config.get("_translation_session")
        reports = config.get("_error_reports")
        if reports:
            reports.exception("task-exception", "translate", error)
        if session:
            session.pause(f"翻译处理异常: {error}")
        log.exception("翻译工作线程异常，保留已经保存的结果")
        raise TranslationPaused(str(error)) from error

    return source_file_name_for_worker, batch_processing_result


def _load_existing_translated_data(translated_json_path, *, strict=False):
    """加载已有翻译结果，用于中断后续跑。"""
    if not os.path.exists(translated_json_path):
        return {}
    try:
        with open(translated_json_path, 'r', encoding='utf-8') as f_existing:
            existing_data = json.load(f_existing)
        if isinstance(existing_data, dict):
            return existing_data
        if strict:
            raise ValueError("已有翻译文件的顶层结构无效")
        log.warning(f"已有翻译文件不是预期的字典结构，将忽略: {translated_json_path}")
    except json.JSONDecodeError as decode_err:
        if strict:
            raise
        log.warning(f"已有翻译文件无法解析，将忽略并重新生成: {translated_json_path} - {decode_err}")
    except OSError as os_err:
        if strict:
            raise
        log.warning(f"读取已有翻译文件失败，将忽略并重新生成: {translated_json_path} - {os_err}")
    return {}


def _is_reusable_translation_result(result_obj, metadata_obj=None):
    """仅复用已成功的译文；fallback 会在本轮重新尝试。"""
    return (
        isinstance(result_obj, dict)
        and result_obj.get("status") == "success"
        and isinstance(result_obj.get("text"), str)
        and (result_obj["text"].strip() != "" or (
            result_obj.get("manual") and isinstance(metadata_obj, dict)
            and metadata_obj.get("original_marker") == "PictureText"
        ))
        and not (
            isinstance(metadata_obj, dict)
            and result_obj.get("original_marker") == "WOLFLogic"
            and metadata_obj.get("original_marker") != "WOLFLogic"
        )
        and not (
            isinstance(metadata_obj, dict)
            and metadata_obj.get("wolf_codes")
            and (
                metadata_obj.get("wolf_export_schema") is None
                or result_obj.get("wolf_export_schema")
                != metadata_obj.get("wolf_export_schema")
                or result_obj.get("wolf_codes") != metadata_obj.get("wolf_codes")
            )
        )
    )


def _reuse_translation_result(result_obj, metadata_obj):
    reused = dict(result_obj)
    reused["status"] = "success"
    reused["failure_context"] = None
    reused.pop("layout_placement", None)
    reused["original_marker"] = metadata_obj.get("original_marker", reused.get("original_marker", "UnknownMarker"))
    reused["speaker_id"] = metadata_obj.get("speaker_id", reused.get("speaker_id"))
    if "picture_type" in metadata_obj:
        reused["picture_type"] = metadata_obj["picture_type"]
    if metadata_obj.get("wolf_codes"):
        reused["wolf_codes"] = list(metadata_obj["wolf_codes"])
        reused["wolf_export_schema"] = metadata_obj["wolf_export_schema"]
    return reused


def _save_translation_results_atomic(translated_json_path, untranslated_data, translated_data, selected_entries=None):
    """按原始顺序原子写入翻译结果，避免中途退出留下半截 JSON。"""
    for file_name, source_entries in untranslated_data.items():
        if selected_entries is not None and file_name not in selected_entries:
            continue
        results = translated_data.get(file_name)
        if not isinstance(source_entries, dict) or not isinstance(results, dict):
            continue
        for source_text, source_metadata in source_entries.items():
            if selected_entries is not None and source_text not in selected_entries[file_name]:
                continue
            result = results.get(source_text)
            if isinstance(result, dict) and source_metadata.get("picture_id"):
                result["picture_id"] = source_metadata["picture_id"]
                if "picture_type" in source_metadata:
                    result["picture_type"] = source_metadata["picture_type"]
                result["original_text"] = source_metadata["text_to_translate"]
            if (
                isinstance(source_metadata, dict)
                and source_metadata.get("wolf_codes")
                and isinstance(result, dict)
            ):
                result["wolf_codes"] = list(source_metadata["wolf_codes"])
                result["wolf_export_schema"] = source_metadata["wolf_export_schema"]
    file_system.ensure_dir_exists(os.path.dirname(translated_json_path))
    reordered_results = _reorder_translation_results(untranslated_data, translated_data)
    if selected_entries is not None:
        for name, rows in translated_data.items():
            retained = reordered_results.setdefault(name, {})
            for original, result in rows.items():
                retained.setdefault(original, result)
    tmp_path = f"{translated_json_path}.tmp"
    with open(tmp_path, 'w', encoding='utf-8') as f_json_out:
        json.dump(reordered_results, f_json_out, ensure_ascii=False, indent=4)
        f_json_out.flush()
        os.fsync(f_json_out.fileno())
    os.replace(tmp_path, translated_json_path)
    return reordered_results


def _discard_stale_translation_outputs(paths):
    for path in paths:
        if os.path.exists(path) and not file_system.safe_remove(path):
            raise OSError(f"无法废弃旧版翻译中间态: {path}")


def _discard_translation_cache_if_dictionaries_changed(translated_json_path, dictionary_paths, outputs):
    if not os.path.exists(translated_json_path):
        return False
    translated_mtime = os.path.getmtime(translated_json_path)
    if not any(os.path.exists(path) and os.path.getmtime(path) > translated_mtime for path in dictionary_paths):
        return False
    log.info("词典已更新：保留已有成功译文，新词典用于剩余条目。需要重译时请明确移除对应译文。")
    return False


# --- 主任务函数 ---
def _completed_futures(futures, stop_event):
    pending = set(futures)
    while pending:
        if stop_event.is_set():
            for future in pending:
                future.cancel()
        finished, _ = wait(pending, timeout=0.1, return_when=FIRST_COMPLETED)
        pending.difference_update(finished)
        yield from finished


_FALLBACK_CSV = "fallback_corrections.csv"


def _read_dictionary(path, label, message_queue):
    if not os.path.exists(path):
        return []
    try:
        with open(path, "r", newline="", encoding="utf-8-sig") as stream:
            rows = [row for row in csv.DictReader(stream) if row.get("原文")]
        message_queue.put(("log", ("success", f"加载{label}词典: {len(rows)} 条。")))
        return rows
    except Exception as error:
        message_queue.put(("log", ("error", f"加载{label}词典失败: {error}")))
        return []


def _unchanged_entry(item, text):
    return {
        "text": text,
        "status": "success",
        "failure_context": None,
        "original_marker": item.get("original_marker", "UnknownMarker"),
        "speaker_id": item.get("speaker_id"),
    }


class _TranslationJob:
    """One translation run. The source catalog and selected owners stay in file order."""

    def __init__(self, game_path, works_dir, message_queue, selected_entries, retry):
        self.game, self.works, self.messages = game_path, works_dir, message_queue
        self.selected, self.retry = selected_entries, retry
        self.started = time.time()
        self.results = {}
        self.excluded_pictures = set()

    def load(self, world_dict_config):
        self.messages.put(("status", "正在准备翻译任务 (全局预切分)..."))
        self.messages.put(("log", ("normal", "步骤 5: 开始翻译 JSON 文件 (全局预切分, 按文件隔离上下文)...")))

        game_folder_name = text_processing.sanitize_filename(os.path.basename(self.game))
        if not game_folder_name: game_folder_name = "UntitledGame"
        work_game_dir = os.path.join(self.works, game_folder_name)
        untranslated_dir = os.path.join(work_game_dir, "untranslated")
        self.translated_dir = os.path.join(work_game_dir, "translated")
        untranslated_json_path = os.path.join(untranslated_dir, "translation.json")
        self.result_path = os.path.join(self.translated_dir, "translation_translated.json")
        self.error_log_path = os.path.join(self.translated_dir, "translation_errors.log")
        self.fallback_csv_path = os.path.join(self.translated_dir, _FALLBACK_CSV)
        char_dict_filename = world_dict_config.get("character_dict_filename", DEFAULT_WORLD_DICT_CONFIG["character_dict_filename"])
        entity_dict_filename = world_dict_config.get("entity_dict_filename", DEFAULT_WORLD_DICT_CONFIG["entity_dict_filename"])
        dictionary_paths = (
            os.path.join(work_game_dir, char_dict_filename),
            os.path.join(work_game_dir, entity_dict_filename),
        )
        from core.engines import wolf as wolf_engine
        self.detected = detect_game_engine(self.game)
        is_wolf_game = bool(self.detected and self.detected.engine == "wolf")
        stale_wolf_outputs = () if self.selected is not None else (
            self.result_path,
            f"{self.result_path}.tmp",
            self.fallback_csv_path,
        )

        if not file_system.ensure_dir_exists(self.translated_dir): raise OSError(f"无法创建目录: {self.translated_dir}")
        _discard_translation_cache_if_dictionaries_changed(
            self.result_path, dictionary_paths, stale_wolf_outputs
        )

        if not os.path.exists(untranslated_json_path):
            if is_wolf_game:
                _discard_stale_translation_outputs(stale_wolf_outputs)
            raise FileNotFoundError(f"未找到未翻译的 JSON 文件: {untranslated_json_path}")
        self.messages.put(("log", ("normal", "加载按文件组织的未翻译 JSON 文件...")))
        try:
            with open(untranslated_json_path, 'r', encoding='utf-8') as f_in:
                self.source = json.load(f_in)
        except (OSError, json.JSONDecodeError):
            if is_wolf_game:
                _discard_stale_translation_outputs(stale_wolf_outputs)
            raise
        if not isinstance(self.source, dict):
            if is_wolf_game:
                _discard_stale_translation_outputs(stale_wolf_outputs)
            raise ValueError("未翻译 JSON 顶层结构无效")
        if is_wolf_game and not self.source:
            _discard_stale_translation_outputs(stale_wolf_outputs)
        for file_name, source_entries in self.source.items():
            if not isinstance(source_entries, dict):
                if is_wolf_game:
                    _discard_stale_translation_outputs(stale_wolf_outputs)
                    raise ValueError(
                        f"WOLF 未翻译 JSON 版本已过期，请重新创建 JSON: {file_name}"
                    )
                continue
            for source_text, metadata in source_entries.items():
                if (
                    is_wolf_game
                    and (
                        not isinstance(metadata, dict)
                        or metadata.get("wolf_export_schema") != wolf_engine.WOLF_EXPORT_SCHEMA
                        or not isinstance(metadata.get("wolf_codes"), list)
                        or not metadata["wolf_codes"]
                        or not all(
                            isinstance(code, str) and code
                            for code in metadata["wolf_codes"]
                        )
                    )
                ):
                    _discard_stale_translation_outputs(stale_wolf_outputs)
                    raise ValueError(
                        f"WOLF 未翻译 JSON 版本已过期，请重新创建 JSON: "
                        f"{file_name}: {source_text[:80]!r}"
                    )
        if not self.source:
            self.messages.put(("warning", "未翻译的 JSON 文件为空或无效，无需翻译。"))
            self.messages.put(("status", "翻译跳过(无内容)"))
            self.messages.put(("done", None))
            return
        self._resume()
        self.characters = _read_dictionary(dictionary_paths[0], "人物", self.messages)
        self.entities = _read_dictionary(dictionary_paths[1], "事物", self.messages)
        return True

    def _resume(self):
        self.previous = _load_existing_translated_data(self.result_path, strict=self.selected is not None)
        self.previous_issues = {}
        if self.selected is not None:
            owners = {}
            for name, keys in self.selected.items():
                for key in keys:
                    file_name, owner_key = translation_owner(self.source, (name, key))
                    owners.setdefault(file_name, set()).add(owner_key)
            self.selected = owners
            from tools.translation_issue_review.paused_review import load_paused_entries
            self.previous_issues = load_paused_entries(Path(self.result_path), self.previous)
            self.results = {name: dict(rows) for name, rows in self.previous.items()}
        existing_success_count = 0
        if self.previous:
            for file_name, entries in self.source.items():
                existing_file_data = self.previous.get(file_name, {})
                if not isinstance(existing_file_data, dict) or not isinstance(entries, dict):
                    continue
                existing_success_count += sum(
                    1 for key, metadata in entries.items()
                    if not metadata.get("picture_ref") and _is_reusable_translation_result(
                        existing_file_data.get(key),
                        metadata,
                    )
                )
            if existing_success_count > 0:
                self.messages.put(("log", ("normal", f"检测到已有翻译结果，可续跑复用 {existing_success_count} 条成功译文。")))
            else:
                self.messages.put(("log", ("normal", "检测到已有翻译文件，但没有可复用的成功译文。")))

    def configure(self, translate_config):
        self.config = translate_config.copy()
        self.config["_selected_translation"] = self.selected is not None
        self.config["_error_reports"] = getattr(self.messages, "reports", None)
        self.config["_report_project"] = dict(getattr(self.messages, "report_project", {}),
                                                          resumed=bool(self.previous))
        picture_folder = Path(self.game) / "StringScripts" / "PictureText"
        if (picture_folder / "layout.json").is_file():
            from core.config import DEFAULT_CONFIG, target_language_code
            from core.engines import rm_picture_text as picture
            from core.engines.picture.catalog import Library
            from core.utils.output_mode import get_profile

            profile = get_profile(DEFAULT_CONFIG, self.game, self.works)
            self.picture_bounds = picture.TranslationBounds(
                picture_folder, picture.picture_storage(Path(self.game), self.works) / "original",
                profile["target_encoding"], target_language_code(translate_config)
            )
            self.config["_picture_bounds"] = self.picture_bounds
            excluded = Library(self.picture_bounds.originals.parent).excluded()
            self.excluded_pictures = {k for k, r in self.picture_bounds.assets.items() if r["file"] in excluded}
        control_profile = control_tokens.profile_from_game(self.game)
        self.config["_control_code_profile"] = control_profile
        if self.detected and self.detected.engine == "wolf":
            from core.engines import wolf

            wolf_logic_literals = wolf.get_protected_logic_literals(self.game)
            optional_wolf_tags = wolf.get_optional_transport_tags(self.game)
            self.config["_translation_validator"] = (
                lambda source, translated, optional=optional_wolf_tags:
                wolf.validate_translation_transport(source, translated, optional)
            )
            self.config["_translation_validator_instruction"] = wolf.TRANSLATION_TRANSPORT_INSTRUCTION
            self.config["_mask_wolf_transport"] = True
            self.config["_optional_wolf_transport_tags"] = optional_wolf_tags
            self.config["_protected_literals"] = tuple(sorted(
                set(wolf_logic_literals) | {
                    text_processing.convert_half_to_full_katakana(literal)
                    for literal in wolf_logic_literals
                },
                key=len,
                reverse=True,
            ))
        self.messages.put(("log", ("normal", f"控制码保护配置: {control_profile.summary}")))
        api_url = self.config.get("api_url", "").strip()
        api_key = self.config.get("api_key", "").strip()
        model_name = self.config.get("model", "").strip()
        self.batch_size = self.config.get("batch_size", 10)
        self.concurrency = self.config.get("concurrency", 16)
        self.context_lines = self.config.get("context_lines", 10) # 获取上下文行数配置
        source_language_cfg = self.config.get("source_language", "日语")
        self.japanese = text_processing.is_japanese_source(source_language_cfg)
        if not api_url or not api_key or not model_name:
             if self.selected is not None:
                 self.messages.put(("progress_fault", (self.game, "configuration")))
             raise ValueError("翻译API 配置不完整 (URL, Key, Model)。")

        try:
            self.client = deepseek.DeepSeekClient(api_url, api_key)
        except Exception as client_err:
            raise ConnectionError(f"初始化 API 客户端失败: {client_err}") from client_err
        self.messages.put(("log", ("normal", f"API客户端初始化成功。翻译配置: 模型={model_name}, 并发={self.concurrency}, 批大小={self.batch_size}, 上下文行数={self.context_lines}")))

        self.defaults, self.default_texts = default_database.load_default_db_mapping(self.game)

    def _pending_items(self, file_name, entries):
        out = self.results.setdefault(file_name, {})
        pending = []
        is_monster_table = file_name.replace('\\', '/').lower() in (
            'database/monsters.txt', 'database/enemies/enemies.txt', 'monsters.txt', 'enemies.txt',
        )
        prior = self.previous.get(file_name, {})
        if not isinstance(prior, dict):
            prior = {}
        for key, item in entries.items():
            item['original_json_key'] = key
            if item.get("picture_ref"):
                continue
            existing = prior.get(key)
            if item.get("picture_id") in self.excluded_pictures:
                if existing:
                    out[key] = existing
                continue
            if self.selected is not None:
                if key not in self.selected.get(file_name, ()):
                    continue
                if not self.retry and ((file_name, key) in self.previous_issues
                                  or (existing or {}).get("status") == "fallback"):
                    continue
            retry_picture = self.retry and self.selected is not None and item.get("picture_id")
            if not retry_picture and (existing or {}).get("status") == "layout":
                out[key] = existing
                self.resumed += 1
                continue
            reusable = not retry_picture and _is_reusable_translation_result(existing, item)
            if reusable and (
                self.selected is not None or existing.get("manual")
            ):
                out[key] = existing
                self.resumed += 1
                continue
            if self.detected and self.detected.engine == "wolf" and item.get("original_marker") == "WOLFLogic":
                out[key] = _unchanged_entry(item, key)
                self.unchanged += 1
                continue
            if default_database.should_exclude_text(key, self.default_texts):
                prefilled = default_database.get_prefill_for_text(
                    key, self.defaults, item.get("original_marker"), item.get("speaker_id")
                )
                out[key] = prefilled if prefilled is not None else _unchanged_entry(item, item.get("text_to_translate"))
                self.prefilled += 1
                continue
            if self.japanese:
                source_text = item['text_to_translate']
                is_monster_face = (
                    is_monster_table and item.get('original_marker') == 'Name'
                    and MONSTER_FACE_RE.fullmatch(source_text.strip()) is not None
                )
                orig_has_jp = text_processing.has_japanese_letters(key)
                text_has_jp = text_processing.has_japanese_letters(source_text)
                if is_monster_face or (not orig_has_jp and not text_has_jp):
                    out[key] = _unchanged_entry(item, key if is_monster_face else source_text)
                    self.unchanged += 1
                    continue

            if reusable:
                out[key] = _reuse_translation_result(existing, item)
                self.resumed += 1
                continue

            if item.get("picture_id") and "_picture_bounds" in self.config:
                width = self.picture_bounds.width(item["picture_id"])
                if width is not None:
                    item["max_width_px"] = width
                    region = self.picture_bounds.assets[item["picture_id"]]
                    if "font_size" in region:
                        item["font_size_px"] = region["font_size"]
            pending.append(item)
        return pending

    def plan(self):
        self.batches = []
        self.total = 0
        self.prefilled = 0
        self.unchanged = 0
        self.resumed = 0

        self.messages.put(("log", ("normal", "开始预切分所有翻译任务...")))
        for file_name, entries in self.source.items():
            if self.selected is not None and file_name not in self.selected:
                continue
            if not entries:
                log.info(f"文件 '{file_name}' 为空，跳过预切分。")
                self.results[file_name] = {} # 预先设置空结果
                continue

            context = list(entries.values())
            positions = {key: index for index, key in enumerate(entries)}
            if any(row.get("source_positions") for row in context):
                occurrences = sorted((index,key) for key,row in entries.items()
                                     for index in row.get("source_positions", ()))
                context = [entries[key] for _,key in occurrences]
                positions = {key:row["source_positions"][0] for key,row in entries.items()
                                    if row.get("source_positions")}
                for key,row in entries.items():
                    if key not in positions:
                        positions[key] = len(context)
                        context.append(row)
            pending = self._pending_items(file_name, entries)
            self.total += len(pending)
            for batch in pack_batches(pending, self.batch_size):
                if not batch:
                    continue

                batch_items = []
                for item in batch:
                    source_index = positions[item["original_json_key"]]
                    context_start_idx = max(0, source_index - self.context_lines)
                    batch_items.append({
                        **item,
                        "_source_context": context[context_start_idx:source_index],
                    })

                self.batches.append({
                    "batch_items": batch_items,
                    "context_items": batch_items[0]["_source_context"],
                    "source_file": file_name,
                })
        if self.batches:
            self.batch_count = len(self.batches)
            self.messages.put(("log", ("normal", f"任务预切分完成。共 {self.batch_count} 个批次（来自 {len(self.source)} 个文件），总计 {self.total} 个需翻译原文条目。")))
            if self.resumed > 0:
                self.messages.put(("log", ("normal", f"续跑已保留 {self.resumed} 条已有译文。")))
            if self.prefilled > 0:
                self.messages.put(("log", ("normal", f"按默认数据库规则自动填充 {self.prefilled} 条模板词条译文，避免重复请求 API。")))
            if self.unchanged > 0:
                self.messages.put(("log", ("normal", f"按源语言(日语)规则保留原文 {self.unchanged} 条，无需翻译。")))
            self.messages.put(("status", f"开始翻译，总批次数: {self.batch_count}，并发数: {self.concurrency}..."))
            return True
        return False

    def save_reused(self):
        try:
            self.results = _save_translation_results_atomic(
                self.result_path,
                self.source,
                self.results, self.selected
            )
        except Exception as checkpoint_err:
            log.exception(f"保存续跑结果失败: {checkpoint_err}")
            self.messages.put(("error", f"保存续跑结果失败: {checkpoint_err}"))
            self.messages.put(("status", "翻译失败(保存错误)"))
            self.messages.put(("done", None))
            return

        if self.selected is not None:
            self.messages.put(("status", "所选条目处理完成"))
            self.messages.put(("done", None))
            return
        if self.resumed > 0:
            self.messages.put(("success", f"已复用 {self.resumed} 条已有译文，续跑结束。"))
            self.messages.put(("status", "翻译续跑结束"))
            self.messages.put(("progress", 100.0))
            self.messages.put(("done", None))
            return

        self.messages.put(("warning", "所有文件均为空，或未提取到任何可翻译条目。无需翻译。"))
        self.messages.put(("status", "翻译跳过(无内容)"))
        self.messages.put(("progress", 100.0))
        self.messages.put(("done", None))
        return

    def execute(self):
        error_log_lock_obj = threading.Lock()
        self.completed = 0
        processed_items_count = 0   # 仅统计需要翻译的条目数（不含预填）

        self.session = TranslationSession(
            self.config, os.path.join(self.translated_dir, "translation_requests.jsonl"),
            stop_event=getattr(self.messages, "stop_event", None),
        )
        self.config["_translation_session"] = self.session
        for (name, key), (_, draft, reason) in self.previous_issues.items():
            self.session.pending_review.setdefault(name, {})[key] = {"draft": draft, "reason": reason}
        checkpoint_lock = threading.Lock()
        checkpoint_dirty = False

        def checkpoint(source_file, results):
            nonlocal checkpoint_dirty
            with checkpoint_lock:
                existing = self.results.setdefault(source_file, {})
                if any(key not in existing or existing[key] != result for key, result in results.items()):
                    existing.update(results)
                    checkpoint_dirty = True
                if not checkpoint_dirty:
                    return
                try:
                    self.results = _save_translation_results_atomic(
                        self.result_path, self.source, self.results, self.selected
                    )
                    checkpoint_dirty = False
                except Exception as error:
                    self.session.pause(f"保存失败，已停止后续请求: {error}")
                    raise TranslationPaused(self.session.reason) from error

        self.config["_checkpoint_translation"] = checkpoint
        with ThreadPoolExecutor(max_workers=self.concurrency) as executor:
            future_to_task_info = {
                executor.submit(
                    _translation_worker,
                    task_unit["batch_items"],
                    task_unit["context_items"],
                    task_unit["source_file"], # 传递源文件名
                    self.characters,
                    self.entities,
                    self.client,
                    self.config,
                    self.error_log_path,
                    error_log_lock_obj
                ): task_unit
                for task_unit in self.batches
            }

            last_status_update_time = time.time()
            status_update_interval_sec = 0.5

            for future in _completed_futures(future_to_task_info, self.session.stop):
                task_info_for_this_future = future_to_task_info[future]
                num_items_in_this_batch = len(task_info_for_this_future["batch_items"])

                try:
                    processed_file_name, batch_result_dict_from_worker = future.result()

                    checkpoint(processed_file_name, batch_result_dict_from_worker)
                except (TranslationPaused, CancelledError):
                    continue
                except Exception as exc:
                    self.session.pause(f"翻译任务异常: {exc}")
                    continue

                self.completed += 1
                processed_items_count += num_items_in_this_batch

                current_time = time.time()
                if current_time - last_status_update_time >= status_update_interval_sec or self.completed == self.batch_count:
                    progress_percentage = (processed_items_count / self.total) * 100 if self.total > 0 else 100.0
                    elapsed_processing_time = current_time - self.started
                    est_total_processing_time = (elapsed_processing_time / processed_items_count) * self.total if processed_items_count > 0 else 0
                    remaining_processing_time = max(0, est_total_processing_time - elapsed_processing_time)

                    status_update_msg = (f"已处理批次: {self.completed}/{self.batch_count} "
                                         f"| 需译原文: {processed_items_count}/{self.total} ({progress_percentage:.1f}%) "
                                         f"| 请求: {self.session.stats['requests']} | token: {self.session.stats['input_tokens'] + self.session.stats['output_tokens']} "
                                          f"- 预计剩余: {remaining_processing_time:.0f}s")
                    self.messages.put(("status", status_update_msg))
                    self.messages.put(("progress", progress_percentage))
                    last_status_update_time = current_time

    def summarize(self):
        summary_path = os.path.join(self.translated_dir, "translation_run_summary.jsonl")
        summary = {"run_id": self.session.run_id, "paused": self.session.stop.is_set(),
                   "pending_review": {name: {key: failure for key, failure in items.items()
                                             if not _is_reusable_translation_result(
                                                 self.results.get(name, {}).get(key),
                                                 self.source.get(name, {}).get(key))}
                                      for name, items in self.session.pending_review.items()},
                   "reason": self.session.reason, **self.session.stats,
                   "saved_success": sum(
                       result.get("status") == "success"
                       for name, entries in self.results.items() for key, result in entries.items()
                       if not self.source.get(name, {}).get(key, {}).get("picture_ref")
                   )}
        file_system.write_json_atomic(summary_path, summary, indent=None)
        self.messages.put(("log", ("normal", f"实际请求 {self.session.stats['requests']} 次；输入 {self.session.stats['input_tokens']} / 输出 {self.session.stats['output_tokens']} token；拆批 {self.session.stats['splits']} 次。")))
        if self.session.stop.is_set():
            if self.selected is not None and self.session.pause_kind and self.session.pause_kind != "cancelled":
                self.messages.put(("progress_fault", (self.game, self.session.pause_kind)))
            self.messages.put(("error", f"翻译已暂停，成功译文已保存，可续跑。{self.session.reason}"))
            self.messages.put(("status", "翻译暂停(已保存进度)"))
            self.messages.put(("done", None))
            return

        self.messages.put(("log", ("normal", f"所有 {self.batch_count} 个翻译批次已提交处理。等待完成...")))
        self.messages.put(("status", f"翻译处理完成: {self.completed}/{self.batch_count} 批次。"))
        self.messages.put(("progress", 100.0)) # 确保最终是100%
        self.messages.put(("log", ("normal", "所有翻译工作线程已完成。")))
        return True

    def save(self):
        fallback_rows = []

        for filename, records in self.results.items():
            if not isinstance(records, dict): # 防御性编程
                log.error(f"严重错误: 文件 '{filename}' 的翻译结果不是预期的字典格式，无法收集回退项。")
                continue
            for original_text, result_obj in records.items():
                if isinstance(result_obj, dict) and result_obj.get("status") == "fallback":
                    fallback_rows.append((
                        filename, # 源文件名
                        original_text, # 原文
                        result_obj.get("original_marker", "UnknownMarker"),
                        result_obj.get("failure_context", "[未知回退原因]")
                    ))

        fallback_count = len(fallback_rows)
        if fallback_count:
            self.messages.put(("log", ("warning", f"翻译总计完成，有 {fallback_count} 个条目使用了原文回退。")))

        self.messages.put(("log", ("normal", "检查并处理全局回退修正文件...")))
        try:
            if fallback_rows:
                log.info(f"检测到 {len(fallback_rows)} 个回退项，生成全局修正文件: {self.fallback_csv_path}")
                file_system.ensure_dir_exists(os.path.dirname(self.fallback_csv_path))
                csv_header = ["源文件名", "原文", "原始标记", "最终尝试结果/原因", "修正译文"]
                csv_rows = [csv_header] + \
                                           [[fname, key, marker, context, ""] for fname, key, marker, context in fallback_rows]
                if self.selected is not None and os.path.isfile(self.fallback_csv_path):
                    with open(self.fallback_csv_path, newline="", encoding="utf-8-sig") as prior_csv:
                        old_rows = {tuple(row[:2]): row for row in list(csv.reader(prior_csv))[1:]}
                    for i, row in enumerate(csv_rows[1:], 1):
                        if row[1] not in self.selected.get(row[0], ()):
                            csv_rows[i] = old_rows.get(tuple(row[:2]), row)
                with open(self.fallback_csv_path, 'w', newline='', encoding='utf-8-sig') as stream:
                    writer = csv.writer(stream, quoting=csv.QUOTE_ALL)
                    writer.writerows(csv_rows)
                self.messages.put(("log", ("success", f"全局回退修正文件已生成: {_FALLBACK_CSV}")))
            elif os.path.exists(self.fallback_csv_path):
                file_system.safe_remove(self.fallback_csv_path)
                self.messages.put(("log", ("normal", "无回退项，旧的全局修正文件已删除。")))
        except Exception as error:
            log.exception(f"处理全局回退 CSV 时出错: {error}")
            self.messages.put(("log", ("error", f"处理全局回退文件 ({_FALLBACK_CSV}) 时出错: {error}")))

        self.messages.put(("log", ("normal", f"正在保存按文件组织的翻译结果到: {self.result_path}")))
        try:
            self.messages.put(("log", ("normal", "正在重排序翻译结果以匹配原始文件顺序...")))
            self.results = _save_translation_results_atomic(
                self.result_path,
                self.source,
                self.results, self.selected
            )

            elapsed = time.time() - self.started
            self.messages.put(("log", ("success", f"所有文件的翻译及保存完成。总耗时: {elapsed:.2f} 秒。")))

            final_message = "所有文件翻译完成"
            final_status = "翻译全部完成"
            level = "success"
            if self.selected is not None:
                final_message = final_status = "所选条目翻译完成"
            if fallback_count > 0:
                 final_message += f" (共 {fallback_count} 个回退，详见 '{_FALLBACK_CSV}')"
                 final_status += " (有回退)"
                 level = "warning"
            self.messages.put((level, f"{final_message}"))
            self.messages.put(("status", final_status))
            self.messages.put(("done", None))

        except Exception as final_save_json_err:
            log.exception(f"保存最终翻译 JSON 文件失败: {final_save_json_err}")
            self.messages.put(("error", f"保存最终翻译结果失败: {final_save_json_err}"))
            self.messages.put(("status", "翻译失败(最终保存错误)"))
            self.messages.put(("done", None))


def run_translate(game_path, works_dir, translate_config, world_dict_config, message_queue,
                  *, selected_entries=None, retry=False):
    try:
        job = _TranslationJob(game_path, works_dir, message_queue, selected_entries, retry)
        if not job.load(world_dict_config):
            return
        job.configure(translate_config)
        if not job.plan():
            return job.save_reused()
        job.execute()
        if job.summarize():
            job.save()
    except (ValueError, FileNotFoundError, OSError, ConnectionError) as task_prep_err:
        log.error(f"翻译任务准备或初始化失败: {task_prep_err}")
        message_queue.put(("error", f"翻译任务失败: {task_prep_err}"))
        message_queue.put(("status", "翻译失败"))
        message_queue.put(("done", None))
    except Exception as general_err:
        log.exception("翻译任务执行期间发生最顶层意外错误。")
        message_queue.put(("error", f"翻译过程中发生严重错误: {general_err}"))
        message_queue.put(("status", "翻译失败"))
        message_queue.put(("done", None))


def _reorder_translation_results(untranslated_data, translated_data):
    """
    重排序翻译结果，确保与原始数据顺序一致。

    Args:
        untranslated_data (dict): 原始未翻译数据字典，按文件组织
        translated_data (dict): 翻译后的数据字典，按文件组织

    Returns:
        OrderedDict: 重排序后的翻译结果字典
    """
    reordered_results = OrderedDict()
    for file_name, original_file_data in untranslated_data.items():
        if file_name not in translated_data:
            continue
        reordered_results[file_name] = OrderedDict()
        for original_key in original_file_data.keys():
            if original_key in translated_data[file_name]:
                reordered_results[file_name][original_key] = translated_data[file_name][original_key]
    return reordered_results
