"""Task settings and CSV persistence. Slint owns the dialogs and edits."""

import csv
import logging
import os
from pathlib import Path
from tkinter import messagebox

from core.api_clients.model_catalog import fetch_openai_models
from core.config import DEFAULT_TRANSLATE_CONFIG, DEFAULT_WORLD_DICT_CONFIG, TARGET_LANGUAGE_CODES
from core.tasks.supplement import TYPES
from core.utils import dictionary_manager as dictionaries
from core.utils.text_processing import sanitize_filename
from core.utils.output_mode import project_key, project_settings_path
from ui.config_dialogs import _test_api_connection
from ui.output_mode_panel import _legacy_mode_label

ENCODINGS = {
    "auto": "自动检测",
    "65001": "UTF-8",
    "932": "日语 (Shift-JIS)",
    "936": "中文简体 (GBK)",
    "950": "中文繁体 (Big5)",
    "949": "韩语 (EUC-KR)",
    "874": "泰语",
    "1252": "拉丁语系 (西欧)",
    "1250": "东欧",
    "1251": "西里尔字母",
}
RTP = {
    "2000": "RPG Maker 2000",
    "2000en": "RPG Maker 2000 (英文版)",
    "2003": "RPG Maker 2003",
    "2003steam": "RPG Maker 2003 (Steam版)",
    "2003zh_tw": "RPG Maker 2003 (繁體中文版)",
}
LANGUAGES = ["日语", "英语", "简体中文", "繁体中文", "韩语", "俄语", "法语", "德语", "西班牙语", "自动检测"]
GEMINI = ["gemini-2.5-pro-preview-05-06", "gemini-1.5-pro-latest", "gemini-1.5-flash-latest", "gemini-pro"]


def labels(codes):
    return [f"{ENCODINGS[k]} - {k}" for k in codes]


class Options:
    def __init__(self, host):
        self.host, self.app = host, host.app
        self.path, self.summary, self.profile = "", "", None
        self.waiting = False

    def ask(self, kind, title, prompt="", choices=(), selected=-1, checks=(), confirm="确定", **extra):
        if self.waiting:
            return None
        self.waiting = True
        self.host.send(
            "options",
            kind=kind,
            title=title,
            prompt=prompt,
            choices=choices,
            selected=selected,
            checks=checks,
            confirm=confirm,
            **extra,
        )
        try:
            # The pipe reader routes modal replies separately. No task dispatch
            # may overtake the choice (e.g. the encoding for a pending import).
            answer = self.host.answers.get()
            if answer and answer.get("accepted"):
                return answer
        finally:
            self.waiting = False

    def refresh(self, path, detected, *, show_intro=True):
        self.path, self.summary, self.profile = "", "", None
        if detected and detected.engine == "rm200x" and path:
            self.path = path
            self.profile = self.app.ensure_output_profile(path)
            if self.profile is None:
                self.summary = "当前路径的编码尚未确认"
                return
            self.summary = (
                "UTF-8"
                if self.profile["mode"] == "utf8"
                else _legacy_mode_label(self.profile["legacy_encoding"])
            )
            if show_intro and not self.app.config["output_settings"]["onboarding_seen"]:
                self.show_choice(initial=True)

    def choose_source_encoding(self, game_path, reason):
        codes = list(ENCODINGS)[1:]
        msg = self.ask(
            "list",
            "确认当前游戏的数据编码",
            f"已有工程尚未记录此路径，请选择这份游戏当前的数据编码。\n{game_path}\n\n{reason}",
            labels(codes),
            confirm="使用此编码",
        )
        if msg and project_key(game_path) == project_key(self.app.get_game_path()):
            return codes[msg["index"]]

    def show_choice(self, *, initial=False, recommend_utf8=False):
        if self.app.is_processing or not self.path:
            return False
        profile = self.app.get_output_profile(self.path)
        msg = self.ask(
            "output",
            "选择本作品的运行方式" if initial else "更改本作品的输出方式",
            choices=["UTF-8（推荐）", _legacy_mode_label(profile["legacy_encoding"])],
            selected=0 if recommend_utf8 or profile["mode"] == "utf8" else 1,
            checks=[["同时设为今后新作品的默认方式", initial and not profile["existing_work"]]],
            existing=profile["existing_work"],
            confirm="使用所选方式" if initial else "应用到当前作品",
        )
        return bool(
            msg
            and self.app.set_output_profile(
                self.path, ("utf8", "legacy")[msg["index"]], make_default=msg["checks"][0]
            )
        )

    def dismiss_notice(self):
        self.app.config["output_settings"]["upgrade_notice_pending"] = False
        self.app.save_config()

    def rtp(self):
        data = self.app.config["pro_mode_settings"]["rtp_options"]
        result = self.ask(
            "rtp", "选择RTP", "选择要安装的RTP文件:", checks=[[v, data.get(k, False)] for k, v in RTP.items()]
        )
        if result:
            data.update(zip(RTP, result["checks"]))
            self.app.save_config()

    def export(self):
        settings = self.app.config["pro_mode_settings"]
        source = (self.profile or settings).get("source_encoding") or settings.get(
            "export_source_encoding", "auto"
        )
        scope = settings.get("export_scope", {})
        types = {"game_text": "游戏正文", **TYPES}
        keys = list(ENCODINGS)
        msg = self.ask(
            "export",
            "导出设置",
            "文本编码",
            labels(keys),
            keys.index(source) if source in keys else 0,
            checks=[[v, scope.get(k, k in ("game_title", "game_text"))] for k, v in types.items()],
        )
        if msg:
            changes = {"export_scope": dict(zip(types, msg["checks"]), game_text=True)}
            if keys[msg["index"]] != source:
                changes["export_source_encoding"] = keys[msg["index"]]
            self.app.save_pro_mode_settings(changes)

    def supplement(self):
        panel = self.host.progress_panel
        if not panel.project:
            return
        missing = panel.project.missing
        keys = [k for k in TYPES if k in missing]
        checks = [[f"{TYPES[k]}（{sum(map(len, missing[k].values()))}）", False] for k in keys]
        msg = self.ask("supplement", "补充提取", "未提取的文本类型", checks=checks, confirm="补充提取")
        if msg:
            picked = [k for k, on in zip(keys, msg["checks"]) if on]
            if picked:
                panel.last_request = None
                self.app.start_task("supplement", game_path=panel.path, task_payload=picked)


class ApiSettings:
    def __init__(self, host):
        self.host = host
        self.app = host.app
        self.generation = 0
        self.active = False
        self.verified = None

    def open(self, world):
        self.active = True
        self.generation += 1
        self.world = world
        self.verified = None
        self.data = self.app.config["world_dict_config" if world else "translate_config"]
        self.defaults = DEFAULT_WORLD_DICT_CONFIG if world else DEFAULT_TRANSLATE_CONFIG
        self.prompts = (
            ("character_prompt_template", "entity_prompt_template")
            if world
            else ("system_prompt", "user_prompt_template")
        )
        settings = {**self.defaults, **self.data}
        names = (
            "api_url",
            "model",
            "provider",
            "openai_temperature",
            "openai_max_tokens",
            "enable_base_dictionary",
            "source_language",
            "target_language",
            "batch_size",
            "context_lines",
            "concurrency",
            "retry_failed_items_only",
        )
        has_key = bool(settings.get("api_key", "").strip())
        has_url = bool(settings.get("api_url", "").strip())
        if world:
            ready = has_key and (settings.get("provider") == "gemini" or has_url)
            note = "配置已加载" if ready else "请输入必要信息并测试连接"
        else:
            note = "配置已加载，请测试连接" if has_key and has_url else "请输入 API URL 和 Key 并测试连接"
        # Keep the existing credential inside the backend unless explicitly revealed.
        self.host.send(
            "api",
            world=world,
            data={key: settings.get(key) for key in names},
            has_key=has_key,
            note=note,
            langs=LANGUAGES,
            targets=list(TARGET_LANGUAGE_CODES),
            prompts=[settings[k] for k in self.prompts],
            defaults=[self.defaults[k] for k in self.prompts],
            models=GEMINI,
        )

    def signature(self, msg):
        provider = "gemini" if self.world and msg["gemini"] else "openai"
        key = msg["key"].strip() if msg["changed"] else self.data.get("api_key", "")
        url = msg["url"].strip() if provider == "openai" else ""
        return provider, url, key, msg["model"].strip()

    def dispatch(self, msg):
        if not self.active:
            return
        action = msg["action"]
        if action == "close":
            self.active = False
            self.generation += 1
            self.verified = None
            self.host.send("api_close")
            return
        if action == "base":
            self.host.dictionary.open(True)
            return
        if action == "show":
            self.host.send("api_show", key=self.data.get("api_key", ""))
            return
        signature = self.signature(msg)
        provider, url, key, model = signature
        if action in ("models", "test"):
            self.generation += 1
            generation = self.generation
            if action == "test":
                self.verified = None

            def done(result):
                if generation != self.generation:
                    return
                if action == "models":
                    note = f"已获取 {len(result)} 个模型" if result else "接口未返回可用模型。"
                    self.host.send("api_models", models=result, note=note, revision=msg["revision"])
                else:
                    ok, note = result
                    if ok:
                        self.verified = signature
                    self.host.send(
                        "api_test", ok=ok, note="连接成功!" if ok else "连接失败", revision=msg["revision"]
                    )
                    if not ok:
                        self.app.log_message(str(note).replace(key, "[REDACTED]"), "error")

            def failed(exc):
                if generation != self.generation:
                    return
                note = str(exc).replace(key, "[REDACTED]") if key else str(exc)
                if action == "models":
                    if not isinstance(exc, (ConnectionError, ValueError, str)):
                        note = "无法读取接口返回的模型列表。"
                    self.host.send("api_models", models=[], note=note, revision=msg["revision"])
                else:
                    self.host.send("api_test", ok=False, note=note, revision=msg["revision"])

            if action == "models" and (not key or provider == "openai" and not url):
                return failed("等待 API 地址和 Key")
            if not self.world and (not key or not url):
                return failed("请输入 API URL 和 API Key")
            if not key:
                name = "Google Gemini 原生" if provider == "gemini" else "OpenAI 兼容端点"
                return failed(f"请输入 {name} Key")
            if provider == "openai" and not url:
                return failed("请输入 OpenAI 兼容 API 的基础地址")
            if action == "test" and not model:
                return failed("请选择或输入模型名称" if self.world else "请输入模型名称")
            if action == "models":
                self.host.background(
                    lambda: fetch_openai_models(url, key) if provider == "openai" else GEMINI, done, failed
                )
            else:
                self.host.background(
                    lambda: _test_api_connection(
                        provider,
                        url,
                        key,
                        model,
                        self.app.error_reports,
                        "世界观字典连接测试" if self.world else "翻译 API 连接测试",
                    ),
                    done,
                    failed,
                )
        elif action == "save" and signature == self.verified:
            new = dict(self.data, api_key=key, api_url=msg["url"].strip(), model=model)
            if self.world:
                temp = msg["temp"].strip()
                maximum = msg["tokens"].strip()
                try:
                    temperature = float(temp) if temp else self.defaults["openai_temperature"]
                except ValueError:
                    self.host.send(
                        "api_test", ok=True, note="OpenAI 温度必须是数字。", revision=msg["revision"]
                    )
                    return
                try:
                    tokens = int(maximum) if maximum else None
                except ValueError:
                    self.host.send(
                        "api_test", ok=True, note="OpenAI 最大 tokens 必须是整数。", revision=msg["revision"]
                    )
                    return
                new.update(
                    provider=provider,
                    enable_base_dictionary=msg["base"],
                    openai_temperature=temperature,
                    openai_max_tokens=tokens,
                )
            else:
                for name, low, high, fallback in (
                    ("batch_size", 1, 100, 10),
                    ("context_lines", 0, 50, 10),
                    ("concurrency", 1, 256, 16),
                ):
                    try:
                        number = int(msg[name])
                    except ValueError:
                        number = fallback
                    new[name] = number if low <= number <= high else fallback
                for old in (
                    "prompt_template",
                    "max_context_chars",
                    "max_batch_chars",
                    "max_tokens",
                    "max_task_tokens",
                ):
                    new.pop(old, None)
                new.update(
                    source_language=msg["source"],
                    target_language=msg["target"],
                    retry_failed_items_only=msg["retry"],
                )
            new.update({k: v.strip() for k, v in zip(self.prompts, msg["prompts"])})
            previous = self.data.copy()
            self.data.clear()
            self.data.update(new)
            if self.app.save_config():
                logging.getLogger(__name__).info(
                    "世界观字典配置已更新。" if self.world else "翻译配置已更新。"
                )
                self.dispatch({"action": "close"})
            else:
                self.data.clear()
                self.data.update(previous)


class Dictionary:
    def __init__(self, host):
        self.host = host
        self.app = host.app
        self.active = False
        self.headers = [dictionaries.BASE_CHARACTER_HEADERS, dictionaries.BASE_ENTITY_HEADERS]

    def open(self, base=False):
        self.base = base
        if base:
            self.paths = [
                Path(dictionaries.BASE_CHARACTER_DICT_PATH),
                Path(dictionaries.BASE_ENTITY_DICT_PATH),
            ]
        else:
            game = self.app.get_game_path()
            if not self.app._check_game_path_set(game):
                return
            folder = project_settings_path(game, self.app.works_dir).parent
            cfg = self.app.config["world_dict_config"]
            self.paths = [folder / cfg[k] for k in ("character_dict_filename", "entity_dict_filename")]
        self.load()

    def load(self):
        tables = []
        for path, headers in zip(self.paths, self.headers):
            rows = []
            path.parent.mkdir(parents=True, exist_ok=True)
            if path.is_file():
                with path.open(encoding="utf-8-sig", newline="") as f:
                    reader = csv.reader(f)
                    next(reader, None)
                    for row in reader:
                        if row:
                            rows.append((row + [""] * len(headers))[: len(headers)])
            else:
                with path.open("w", encoding="utf-8-sig", newline="") as f:
                    csv.writer(f, quoting=csv.QUOTE_ALL).writerow(headers)
            tables.append(rows)
        self.active = True
        title = (
            "基础字典编辑器"
            if self.base
            else "游戏字典编辑器 - "
            + (sanitize_filename(os.path.basename(self.app.get_game_path())) or "未命名游戏")
        )
        self.host.send("dictionary", title=title, base=self.base, tables=tables, headers=self.headers)

    def dispatch(self, msg):
        if not self.active or self.app.is_processing:
            return
        action = msg["action"]
        if action == "close":
            self.active = False
            self.host.send("dictionary_close")
        elif action == "remove":
            table = ("人物词典", "事物词典")[msg["page"]]
            if messagebox.askyesno(
                "确认删除",
                f"确定要删除选中的 {msg['count']} 行吗？\n(在 '{table}' 表格中)",
                parent=self.host.root,
            ):
                self.host.send("dictionary_delete")
        elif action in ("save", "apply"):
            for path, headers, table in zip(self.paths, self.headers, msg["tables"], strict=True):
                tmp = path.with_suffix(".csv.tmp")
                with tmp.open("w", encoding="utf-8-sig", newline="") as f:
                    writer = csv.writer(f, quoting=csv.QUOTE_ALL)
                    writer.writerow(headers)
                    writer.writerows(table)
                os.replace(tmp, path)
            if not self.base:
                self.app.log_message("世界观字典已全部保存。", "success")
            if action == "save":
                self.app.log_message("字典数据已手动保存。", "success")
            if action == "apply" and not self.base:
                self.app.log_message("应用基础字典前，当前字典已自动保存。", "normal")
                self.app.start_task_for_editor_callback(
                    "apply_base_dictionary_manual", self.app.get_game_path(), self.host.host
                )

    def applied(self, success, message):
        if self.active:
            self.load()
            if success:
                messagebox.showinfo("操作完成", f"应用基础字典已完成。\n{message}", parent=self.host.root)
            else:
                messagebox.showerror(
                    "操作失败",
                    f"应用基础字典时发生错误。\n{message}\n请检查主窗口日志获取详细信息。",
                    parent=self.host.root,
                )
