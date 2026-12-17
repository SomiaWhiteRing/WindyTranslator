"""Translation requests, bounded retries and immediate checkpoints."""
from collections import Counter, deque
import json
import hashlib
import logging
import re
import os
import threading
import time
import uuid

from core.api_clients.deepseek import CompletionResult
from core.error_reports import issue_signature, validation_kind
from core.tasks import translation_protocol as protocol
from core.utils import control_tokens, text_processing

log = logging.getLogger(__name__)


class TranslationPaused(RuntimeError):
    pass


class TranslationSession:
    def __init__(self, config, diagnostics_path=None, stop_event=None):
        self.config = config
        self.lock = threading.Lock()
        self.stop = stop_event if stop_event is not None else threading.Event()
        self._reason = ""
        self.pause_kind = ""
        self.stats = Counter()
        self.bad_streak = 0
        self.json_format = True
        self.stream_mode = config.get("stream_mode", "auto")
        if self.stream_mode not in ("auto", "enabled", "disabled"):
            raise ValueError("stream_mode 必须为 auto、enabled 或 disabled")
        self.stream = self.stream_mode == "enabled"
        self.diagnostics_path = diagnostics_path
        self.run_id = uuid.uuid4().hex[:12]
        self.pending_review = {}
        self.fragments = {}
        self.fragment_path = os.path.join(os.path.dirname(diagnostics_path), "translation_fragments.jsonl") if diagnostics_path else None
        if self.fragment_path and os.path.exists(self.fragment_path):
            # Decode one complete line at a time; a torn UTF-8 character in the
            # last line must not prevent loading earlier valid fragments.
            with open(self.fragment_path, "rb") as source:
                for line in source:
                    try:
                        row = json.loads(line)
                        if isinstance(row.get("text"), str):
                            self.fragments[row["key"]] = row["text"]
                    except (ValueError, KeyError, TypeError):
                        # A crash may leave only the final journal line incomplete.
                        continue

    @property
    def reason(self):
        return self._reason or ("用户已请求停止任务，成功译文已保存" if self.stop.is_set() else "")

    @reason.setter
    def reason(self, value):
        self._reason = value

    def save_fragment(self, key, text):
        with self.lock:
            if self.fragment_path:
                with open(self.fragment_path, "a+b") as output:
                    # A killed process may leave an unterminated JSON line. Keep
                    # it separate so it cannot swallow the next paid fragment.
                    output.seek(0, os.SEEK_END)
                    if output.tell():
                        output.seek(-1, os.SEEK_END)
                        if output.read(1) != b"\n":
                            output.write(b"\n")
                    output.write((json.dumps({"key": key, "text": text}, ensure_ascii=False) + "\n").encode("utf-8"))
                    output.flush()
                    os.fsync(output.fileno())
            self.fragments[key] = text

    def pause(self, reason, kind=""):
        with self.lock:
            if not self.stop.is_set():
                self.reason = reason
                self.pause_kind = kind
            self.stop.set()

    def remember_failure(self, file_name, key, reason, draft):
        with self.lock:
            self.pending_review.setdefault(file_name, {})[key] = {"reason": reason, "draft": draft}

    def enable_stream(self):
        with self.lock:
            if not self.stream:
                self.stream = True
                self.stats["stream_switches"] += 1

    def begin_request(self):
        # Count requests before dispatch, including those still in flight.
        with self.lock:
            if self.stop.is_set():
                raise TranslationPaused(self.reason)
            if self.stats["requests"] >= int(self.config.get("max_task_requests", 20000)):
                self.reason = "达到本轮请求次数上限，已保存成功译文，可调整上限后续跑"
                self.stop.set()
                raise TranslationPaused(self.reason)
            self.stats["requests"] += 1
            return self.stats["requests"]

    def record(self, response, request_number, file_name, count, recovered, issues, sources=None, stream=False):
        usage = response.usage or {}
        prompt = usage.get("prompt_tokens", 0) or 0
        completion = usage.get("completion_tokens", 0) or 0
        reasoning = (usage.get("completion_tokens_details") or {}).get("reasoning_tokens", 0) or 0
        total = usage.get("total_tokens", 0) or prompt + completion
        with self.lock:
            self.stats["input_tokens"] += prompt
            self.stats["output_tokens"] += completion
            self.stats["reasoning_tokens"] += reasoning
            self.stats["total_tokens"] += total
            self.stats["missing_usage"] += not bool(total)
            self.stats["recovered"] += recovered
            self.stats[response.error_kind or response.finish_reason or "unknown"] += 1
            if recovered:
                self.bad_streak = 0
            elif response.error_kind != "unsupported_format":
                self.bad_streak += 1
            if self.bad_streak >= int(self.config.get("max_consecutive_failures", 12)) and not self.stop.is_set():
                self.reason = "连续请求未取得有效译文，已暂停以避免继续消耗额度；检查接口或降低批量后续跑"
                self.stop.set()
            row = dict(run_id=self.run_id, request=request_number, request_id=response.request_id,
                       stream=stream,
                       response_model=response.response_model,
                       file=file_name, items=count, recovered=recovered, finish_reason=response.finish_reason,
                       error_kind=response.error_kind, error=response.error, usage=usage,
                       content_chars=len(response.content), issues=issues)
            if issues or response.error_kind or response.finish_reason == "length":
                row["response"] = response.content  # full failure evidence, no credentials
                if sources:
                    row["sources"] = [{"id": i + 1, "original": item["original_json_key"]} for i, item in enumerate(sources)]
            if self.diagnostics_path:
                try:
                    with open(self.diagnostics_path, "a", encoding="utf-8") as output:
                        output.write(json.dumps(row, ensure_ascii=False) + "\n")
                except OSError:
                    log.exception("请求诊断写入失败；继续保存已经取得的译文")
        log.info("翻译请求 #%s: %s 条，保留 %s 条，结束=%s，token=%s/%s，错误=%s",
                 request_number, count, recovered, response.finish_reason, prompt, completion, response.error_kind or "无")


def validate_item(item, transport, raw, config, wolf_mappings=(), trace=None):
    # Import lazily: these helpers are also used by legacy line translation.
    from core.tasks.translate import _restore_wolf_transport_masks
    source = item["text_to_translate"]
    picture = item.get("original_marker") == "PictureText"
    if picture:
        # Clean the response while literal half/full spaces are still protected.
        literals = transport.protected.placeholder_map
        layout_tags = {tag for tag, group in transport.groups
                       if all(literals[placeholder].isspace() for placeholder in group)}
        raw = text_processing.clean_translation_echo(raw, source, layout_tags=layout_tags)
    ok, restored, reason = transport.restore(raw)
    if ok:
        ok, restored, reason = _restore_wolf_transport_masks(restored, wolf_mappings)
    if trace is not None and ok:
        trace["restored"] = restored
    if not ok:
        return None, reason
    if source.strip() and not restored.strip():
        return None, "译文为空"
    process_quotes = not config.get("_fragment_mode", False)
    repaired = text_processing.repair_translation_format(source, restored)
    if picture:
        processed = text_processing.repair_translation_quotes(repaired, source) if process_quotes else repaired
    else:
        processed = text_processing.post_process_translation(repaired, source, process_quotes=process_quotes)
    # Post-processing historically strips final empty lines. Restore only empty
    # suffix lines explicitly present in the source; never invent text.
    trailing = len(source) - len(source.rstrip("\n"))
    if trailing and processed.count("\n") < source.count("\n"):
        missing = source.count("\n") - processed.count("\n")
        if missing <= trailing:
            processed += "\n" * missing
    if not picture:
        processed = control_tokens.restore_structural_line_end_padding(source, processed)
    if trace is not None:
        trace.update(repaired=repaired, processed=processed)
    if source.count("\n") != processed.count("\n"):
        return None, f"译文行数与原文不一致：必须为 {source.count(chr(10)) + 1} 行（含空行），实际为 {processed.count(chr(10)) + 1} 行；请逐行对应，跨行的句子也不能合并"
    from core.tasks.translate import _protected_literals_for_text
    literals = _protected_literals_for_text(source, config.get("_protected_literals") or ())
    target = str(config.get("target_language", "简体中文")).lower()
    allow_kana = "日" in target or target.startswith("ja")
    ok, reason = text_processing.validate_translation(source, repaired, processed, allowed_source_literals=literals, allow_japanese=allow_kana)
    validator = config.get("_translation_validator")
    if ok and validator:
        ok, reason = validator(source, processed)
    if not ok:
        return None, reason
    term_issue = protocol.article_term_issue(source, processed, config.get("_article_terms", ()))
    if term_issue:
        return None, term_issue
    result = {"text": processed, "status": "success", "failure_context": None,
              "original_marker": item.get("original_marker"), "speaker_id": item.get("speaker_id")}
    for key in ("wolf_codes", "wolf_export_schema"):
        if key in item:
            result[key] = item[key]
    return result, ""


def _transport_literals(item, config):
    from core.tasks.translate import _protected_literals_for_text

    source = item["text_to_translate"]
    literals = _protected_literals_for_text(source, config.get("_protected_literals") or ())
    if item.get("original_marker") == "PictureText":
        # Preserve the original pixel slots through splitting and translation.
        literals.extend(re.findall(r"[ 　]+|⟦[1-9][0-9]*⟧", source))
    return literals


class _BatchTranslator:
    """One submitted batch, including its partial results and retry budget."""

    def __init__(self, context, characters, entities, client, config, file_name):
        self.context, self.characters, self.entities = context, characters, entities
        self.client, self.config, self.file_name = client, config, file_name
        self.session = config.get("_translation_session") or TranslationSession(config)
        self.checkpoint = config.get("_checkpoint_translation")
        self.completed = {}
        max_requests = max(1, int(config.get("max_requests_per_batch", 16)))
        self.request_budget = config.get("_batch_request_budget") or {"used": 0, "limit": max_requests}
        self.attempts = Counter()
        self.batch_attempts = Counter()
        self.retry_failed_only = config.get("retry_failed_items_only", False)
        self.reasoning_exhaustions = Counter()
        self.failures = {}
        self.line_retry_keys = set()
        self.width_retries = Counter()
        self.max_retries = max(0, int(config.get("max_retries", 1)))
        self.review_drafts = {}
        self.reports = config.get("_error_reports")
        self.history = deque(maxlen=8)
        self.failed_requests = 0
        self.transient_retries = 0

    def run(self, items):
        self.queue = deque([items])
        while self.queue:
            if self.session.stop.is_set():
                raise TranslationPaused(self.session.reason)
            pending = self.queue.popleft()
            if self._split_or_translate_long(pending):
                continue
            batch_key = tuple(item["original_json_key"] for item in pending)
            if self.request_budget["used"] >= self.request_budget["limit"]:
                self.session.pause("批次达到请求预算，成功译文已保存；剩余条目可续跑")
                self.report_failure([i for i in pending if i["original_json_key"] in self.failures])
                raise TranslationPaused(self.session.reason)
            messages, transports, mappings, source_lines = self._messages(pending, batch_key)
            response, request_number, started, kwargs = self._request(pending, messages)
            if self._handle_transport_error(response, pending, request_number, kwargs):
                continue
            self.batch_attempts[batch_key] += 1
            remainder, retry_width = self._accept_response(
                pending, messages, transports, mappings, source_lines, response, request_number, started, kwargs["stream"]
            )
            self._retry_unresolved(pending, batch_key, response, remainder, retry_width)
        return {item["original_json_key"]: self.completed[item["original_json_key"]] for item in items}

    def report_failure(self, remaining):
        config = self.config
        for item in remaining:
            key = item["original_json_key"]
            parent = config.get("_fragment_parent")
            self.session.remember_failure(self.file_name, parent or key, self.failures[key]["reason"],
                                     None if parent else self.review_drafts.get(key))
        if not self.reports or not self.reports.enabled or not self.history:
            return
        seen = set()
        for item in remaining:
            key = item["original_json_key"]
            reason = self.failures[key]["reason"]
            kind = validation_kind(reason)
            related = [attempt for attempt in self.history if any(e["original"] == key for e in attempt["entries"])]
            entry = next((e for a in reversed(related) for e in a["entries"] if e["original"] == key), {})
            stage = ("postprocess" if entry.get("processed") != entry.get("repaired") else
                     "repair" if entry.get("repaired") != entry.get("restored") else
                     "validate" if "restored" in entry else "transport")
            failure = dict(reason=reason, type=item.get("original_marker"), stage=stage)
            signature = issue_signature(kind, {"task": "translate", "failure": failure})
            if signature in seen:
                continue
            seen.add(signature)
            self.reports.capture(kind, self.session.run_id, dict(
                task="translate", file=self.file_name, run=self.session.run_id, failure=failure,
                settings={key: config.get(key) for key in ("model", "source_language", "target_language",
                          "batch_size", "context_lines", "max_retries", "reasoning_effort", "temperature")},
                engine=getattr(config.get("_control_code_profile"), "engine", None),
                project=config.get("_report_project"), attempts=related,
                omittedEarlierAttempts=self.failed_requests-len(self.history), pause=self.session.reason),
                sensitive_values=(config.get("api_key"), config.get("api_url")))

    def _split_or_translate_long(self, pending):
        config = self.config
        if not config.get("_fragment_mode"):
            limit = int(config.get("max_segment_chars", 1200))
            single_limit = int(config.get("max_single_item_chars") or max(2400, limit * 2))
            long_index = next((index for index, item in enumerate(pending)
                               if len(item["text_to_translate"]) > single_limit), None)
            if long_index is not None and len(pending) > 1:
                # Isolate long items before any request; a context-size rejection
                # stops the task before content retries can split this batch.
                groups = (pending[:long_index], pending[long_index:long_index + 1],
                          pending[long_index + 1:])
                self.queue.extendleft(group for group in reversed(groups) if group)
                return True
            if long_index is not None:
                item = pending[0]
                result = translate_long_item(item, self.context, self.characters, self.entities, self.client,
                                             {**config, "_translation_session": self.session}, self.file_name)
                self.completed[item["original_json_key"]] = result
                if self.checkpoint:
                    self.checkpoint(self.file_name, {item["original_json_key"]: result})
                return True
        split = list(protocol.pack_batches(pending, int(config.get("batch_size", 32))))
        if len(split) > 1:
            self.queue.extendleft(reversed(split))
            return True
        return False

    def _messages(self, pending, batch_key):
        from core.tasks.translate import _mask_wolf_transport

        config = self.config
        transports, mappings = [], []
        for item in pending:
            source = item["text_to_translate"]
            masked, mapping = _mask_wolf_transport(source, config.get("_optional_wolf_transport_tags", ())) if config.get("_mask_wolf_transport") else (source, ())
            transports.append(protocol.encode(masked, config.get("_control_code_profile"), _transport_literals(item, config)))
            mappings.append(mapping)
        feedback = [{"id": i + 1, **self.failures[key]} for i, key in enumerate(batch_key)
                    if key in self.failures and (self.retry_failed_only or self.width_retries[key])]
        source_lines = None
        if len(pending) == 1 and batch_key[0] in self.line_retry_keys:
            source_lines = transports[0].text.split("\n")
        messages = protocol.build_messages(pending, transports, self.context, self.characters, self.entities, config, feedback,
                                           source_lines=source_lines)
        return messages, transports, mappings, source_lines

    def _request(self, pending, messages):
        config = self.config
        request_number = self.session.begin_request()
        self.request_budget["used"] += 1
        kwargs = dict(temperature=config.get("temperature", 0.7), timeout=config.get("request_timeout", 120),
                      stream=self.session.stream, cancel_event=self.session.stop)
        if self.session.json_format:
            kwargs["response_format"] = {"type": "json_object"}
        if config.get("reasoning_effort"):
            kwargs["reasoning_effort"] = config["reasoning_effort"]
        kwargs["thinking_mode"] = config.get("thinking_mode", "auto")
        try:
            started = time.time()
            response = self.client.complete(config.get("model"), messages, **kwargs)
        except Exception:
            # Unknown client failures are not safe to silently retry (may already be billed).
            self.session.record(CompletionResult(error_kind="unknown", error="接口调用发生未分类异常"),
                           request_number, self.file_name, len(pending), 0, {}, pending, stream=kwargs["stream"])
            self.session.pause("接口调用发生未分类异常，已停止后续请求", "unknown")
            raise
        return response, request_number, started, kwargs

    def _handle_transport_error(self, response, pending, request_number, kwargs):
        config = self.config
        if config.get("_selected_translation") and response.error_kind == "empty" and response.finish_reason != "length":
            self.session.record(response, request_number, self.file_name, len(pending), 0, {}, stream=kwargs["stream"])
            self.session.pause("接口未返回有效译文", "empty")
            raise TranslationPaused(self.session.reason)
        if config.get("_selected_translation") and response.error_kind == "refusal":
            reason = "接口拒绝回答"
            for item in pending:
                key = config.get("_fragment_parent") or item["original_json_key"]
                self.session.remember_failure(self.file_name, key, reason, None)
            self.session.record(response, request_number, self.file_name, len(pending), 0,
                           {i: reason for i in range(1, len(pending) + 1)}, pending, stream=kwargs["stream"])
            self.session.pause(reason)
            raise TranslationPaused(self.session.reason)
        if response.error_kind in ("authentication", "quota", "configuration", "cancelled"):
            self.session.record(response, request_number, self.file_name, len(pending), 0, {}, stream=kwargs["stream"])
            self.session.pause(f"接口错误 ({response.error_kind}): {response.error}", response.error_kind)
            raise TranslationPaused(self.session.reason)
        if response.error_kind == "unsupported_format":
            self.session.record(response, request_number, self.file_name, len(pending), 0, {}, stream=kwargs["stream"])
            # Other in-flight requests may have already disabled the shared
            # option. Only this request's parameters prove it was a retry.
            if "response_format" not in kwargs:
                self.session.pause("接口在取消 response_format 后仍拒绝请求，请检查接口配置", "configuration")
                raise TranslationPaused(self.session.reason)
            with self.session.lock:
                self.session.json_format = False
            self.queue.appendleft(pending)
            return True
        if response.error_kind == "transient":
            self.session.record(response, request_number, self.file_name, len(pending), 0, {}, stream=kwargs["stream"])
            if response.retry_with_stream and not kwargs["stream"] and self.session.stream_mode == "auto":
                # One task-wide mode change, billed and bounded like every request.
                # Other already-running non-streaming requests may finish later.
                self.session.enable_stream()
                self.queue.appendleft(pending)
                return True
            self.transient_retries += 1
            if self.transient_retries > max(1, self.max_retries):
                self.session.pause("接口持续返回临时错误或不完整响应，已保存译文并暂停，可稍后续跑",
                              "rate" if response.status_code == 429 else "transient")
                raise TranslationPaused(self.session.reason)
            self.session.stop.wait(min(8, 2 ** self.transient_retries))
            self.queue.appendleft(pending)
            return True
        self.transient_retries = 0
        return False

    def _retry_picture_widths(self, pending, records, successes, issues):
        config = self.config
        bounds = config.get("_picture_bounds")
        retry_width = False
        if not bounds or config.get("_fragment_mode"):
            return False
        fields = [(number, item) for number, item in enumerate(pending, 1)
                  if "max_width_px" in item and item["original_json_key"] in successes]
        layout_issues = bounds.problems([
            (item["picture_id"], successes[item["original_json_key"]]["text"]) for _, item in fields
        ])
        for number, item in fields:
            key = item["original_json_key"]
            reason = layout_issues.get(item["picture_id"])
            # Keep the last valid draft for the importer when its retries are exhausted.
            if reason and self.width_retries[key] < self.max_retries:
                self.width_retries[key] += 1
                retry_width = True
                self.failures[key] = {"reason": reason, "previous_translation": records[number]}
                issues[number] = reason
                del successes[key]
                self.queue.append([item])
            elif reason:
                successes[key].update(status="layout", failure_context=reason,
                                      layout_placement=bounds.placements.get(item["picture_id"]))
        return retry_width

    def _accept_response(self, pending, messages, transports, mappings, source_lines, response,
                             request_number, started, stream):
        config = self.config
        records, record_errors, parse_error = protocol.parse_records(
            response.content, set(range(1, len(pending) + 1)), source_lines=source_lines)
        successes, remainder, issues = {}, [], {}
        traces = []
        for i, item in enumerate(pending):
            key = item["original_json_key"]
            self.attempts[key] += 1
            trace = {}
            raw = records.get(i + 1)
            if raw is None:
                result = None
                reason = record_errors.get(i + 1) or parse_error or response.error or "缺少该条译文"
            else:
                result, reason = validate_item(item, transports[i], raw, config, mappings[i], trace)
            if result is not None:
                successes[key] = result
            else:
                self.failures[key] = {"reason": reason}
                merged_lines = raw is not None and raw.count("\n") < transports[i].text.count("\n")
                if merged_lines or ("\n" in transports[i].text and validation_kind(reason) == "line-count"):
                    self.line_retry_keys.add(key)
                if raw is not None:
                    self.failures[key]["previous_translation"] = raw
                issues[i + 1] = reason
                self.review_drafts[key] = trace.get("restored")
                if self.reports and self.reports.enabled:
                    traces.append(dict(trace, id=i+1, original=key, type=item.get("original_marker"),
                                       speaker=item.get("speaker_id"), transport=transports[i].text,
                                       raw=raw, reason=reason))
                remainder.append(item)
        retry_width = self._retry_picture_widths(pending, records, successes, issues)
        if traces:
            self.failed_requests += 1
            self.history.append(dict(request=request_number, started=started, durationMs=round((time.time()-started)*1000),
                                messages=messages, entries=traces, response=response.content,
                                model=response.response_model, requestId=response.request_id, httpStatus=response.status_code,
                                finish=response.finish_reason, usage=response.usage, stream=stream))
        # Normal mode accepts a batch together; the experimental mode commits
        # its successful subset before sending only the failed items again.
        # On shutdown retain valid in-flight results even if their batch is incomplete.
        accepted = successes if self.retry_failed_only or retry_width or not remainder or self.session.stop.is_set() else {}
        self.session.record(response, request_number, self.file_name, len(pending), len(accepted), issues, pending, stream=stream)
        self.completed.update(accepted)
        if accepted and self.checkpoint:
            self.checkpoint(self.file_name, accepted)
        if self.session.stop.is_set() and self.session.bad_streak >= int(config.get("max_consecutive_failures", 12)):
            self.report_failure(remainder)
        return remainder, retry_width

    def _retry_unresolved(self, pending, batch_key, response, remainder, retry_width):
        usage = response.usage or {}
        output_tokens = usage.get("completion_tokens", 0) or 0
        reasoning_tokens = (usage.get("completion_tokens_details") or {}).get("reasoning_tokens", 0) or 0
        if response.finish_reason == "length" and not response.content.strip() and output_tokens and reasoning_tokens >= output_tokens:
            for item in remainder:
                self.reasoning_exhaustions[item["original_json_key"]] += 1
            exhausted = [item for item in remainder if self.reasoning_exhaustions[item["original_json_key"]] >= 2]
            if exhausted:
                self.session.pause("同一文本两次耗尽输出预算于模型思考，未返回译文；已暂停以节省额度，请降低思考强度或检查中转站参数支持")
                self.report_failure(exhausted)
                raise TranslationPaused(self.session.reason)
        if not remainder:
            return
        if self.retry_failed_only or retry_width:
            exhausted = [item for item in remainder if self.attempts[item["original_json_key"]] >= self.max_retries + 2]
            retry_items = remainder
        else:
            if self.batch_attempts[batch_key] <= self.max_retries:
                self.queue.appendleft(pending)
                return
            exhausted = remainder if len(pending) == 1 else []
            retry_items = pending
        if exhausted:
            self.session.pause(f"{len(exhausted)} 条文本多次校验未通过，已保存其余译文。详情见请求诊断日志，修正后可续跑")
            self.report_failure(exhausted)
            raise TranslationPaused(self.session.reason)
        # Retry selection is independent of transport compatibility and budgets.
        if len(retry_items) > 1:
            mid = (len(retry_items) + 1) // 2
            self.queue.appendleft(retry_items[mid:])
            self.queue.appendleft(retry_items[:mid])
            with self.session.lock:
                self.session.stats["splits"] += 1
        else:
            self.queue.appendleft(retry_items)


def translate_batch(items, context, characters, entities, client, config, file_name=None):
    return _BatchTranslator(context, characters, entities, client, config, file_name).run(items)


def translate_long_item(item, context, characters, entities, client, config, file_name):
    """Translate long articles in recoverable fragments, validate the reassembly."""
    from core.utils import control_tokens
    session = config["_translation_session"]
    context = item.get("_source_context", context)
    source = item["text_to_translate"]
    literals = _transport_literals(item, config)
    parts = protocol.split_long_text(source, int(config.get("max_segment_chars", 1200)), config.get("_control_code_profile"), literals)
    budget = {"used": 0, "limit": max(int(config.get("max_requests_per_batch", 16)), len(parts) * 3)}
    identity = json.dumps([file_name, item["original_json_key"], config.get("source_language"), config.get("target_language"), config.get("_control_code_profile").summary if config.get("_control_code_profile") else "generic"], ensure_ascii=False)
    pieces = []
    article_terms = {}
    context_count = max(0, int(config.get("context_lines", 4)))
    known_terms = {row.get("原文") for row in [*characters, *entities]}
    for index, (part, separator) in enumerate(parts):
        fragment_identity = identity + str(index) + part
        if any(part.count(left) != part.count(right) for left, right in (("「", "」"), ("『", "』"))):
            # Old checkpoints may contain a closing quote added at a split.
            # Invalidate those fragments without discarding unrelated paid work.
            fragment_identity += "\0quotes_after_reassembly_v1"
        key = hashlib.sha256(fragment_identity.encode("utf-8")).hexdigest()
        fragment = {**item, "original_json_key": part, "text_to_translate": part}
        # Subsequent fragments use the rolling context, not the whole item's fixed window.
        fragment.pop("_source_context", None)
        cached = session.fragments.get(key)
        if cached is not None:
            ok, reason = control_tokens.validate_restored_text(part, cached, profile=config.get("_control_code_profile"))
            if not ok or protocol.article_term_issue(part, cached, article_terms.values()):
                cached = None
        if cached is None:
            def save(_file, results, cache_key=key):
                session.save_fragment(cache_key, results[part]["text"])
            fragment_config = {**config, "_fragment_mode": True, "_fragment_parent": item["original_json_key"],
                               "_batch_request_budget": budget, "_checkpoint_translation": save,
                               "_article_terms": list(article_terms.values())}
            translated = translate_batch([fragment], context, [*article_terms.values(), *characters], entities, client, fragment_config, file_name)
            cached = translated[part]["text"]
        pieces.append(cached + separator)
        for entry in protocol.quoted_term_pairs(part, cached):
            if entry["原文"] not in known_terms and len(article_terms) < 64:
                article_terms.setdefault(entry["原文"], entry)
        context = [*context, fragment][-context_count:] if context_count else []
    joined = text_processing.repair_translation_quotes("".join(pieces), source)
    # Quotes can span fragments. Repair them once against the entire source,
    # without repeating the other cleanup that each fragment already received.
    ok, reason = control_tokens.validate_restored_text(source, joined, profile=config.get("_control_code_profile"))
    if ok and source.count("\n") != joined.count("\n"):
        ok, reason = False, "长文本拼接后的行数不一致"
    if ok and config.get("_translation_validator"):
        ok, reason = config["_translation_validator"](source, joined)
    if not ok:
        session.pause("长文本拼接校验失败: " + reason)
        session.remember_failure(file_name, item["original_json_key"], reason, joined)
        reports = config.get("_error_reports")
        if reports:
            reports.capture("long-text", session.run_id, dict(task="translate", file=file_name, original=source,
                            parts=pieces, processed=joined, reason=reason))
        raise TranslationPaused(session.reason)
    result = {"text": joined, "status": "success", "failure_context": None,
              "original_marker": item.get("original_marker"), "speaker_id": item.get("speaker_id")}
    for name in ("wolf_codes", "wolf_export_schema"):
        if name in item:
            result[name] = item[name]
    return result
