"""Local task endpoint for the Rust desktop. Only explicit UI data crosses the pipes."""

import json
import logging
import os
import queue
import sys
import threading
import time
import tkinter as tk
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from functools import cached_property
from tkinter import ttk

from core.engines import wolf
from core.utils.engine_detection import detect_game_engine
from ui.main_window import MainWindow
from ui.desktop_dialogs import Options, Dictionary, ApiSettings
from ui.tools_panel import ToolsPanel
from ui.wolf_font_panel import SLOT_NAMES, WolfFontPanel
from ui.desktop_progress import ProjectController

log = logging.getLogger(__name__)


def connect():
    # Reserve stdout for framed UTF-8 JSON, including in the frozen console host.
    output = os.fdopen(os.dup(sys.stdout.fileno()), "wb")
    os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
    sys.stdout = sys.stderr
    return output


def messages():
    if os.name != "nt":
        yield from sys.stdin.buffer
        return
    import msvcrt
    import win32pipe
    import pywintypes

    fd = sys.stdin.fileno()
    handle = msvcrt.get_osfhandle(fd)
    pending = bytearray()
    while True:
        try:
            _, available, _ = win32pipe.PeekNamedPipe(handle, 0)
        except pywintypes.error:
            return
        if not available:
            time.sleep(0.008)
            continue
        pending.extend(os.read(fd, min(available, 65536)))
        while (end := pending.find(b"\n")) >= 0:
            yield pending[:end]
            del pending[: end + 1]


class ToolHost(ToolsPanel):
    """Share launch and stop handling without constructing a second tool list."""

    def __init__(self, parent, app, shortcut_changed):
        from pathlib import Path
        from core.tools import ToolManager

        ttk.Frame.__init__(self, parent)
        self.app = app
        self.shortcut_changed = shortcut_changed
        self.manager = ToolManager(Path(app.executable_dir) / "tools")
        self.output_queue = queue.Queue()
        self.refresh_tools()
        self.after(150, self._poll_process)

    def refresh_tools(self):
        self.tools, self.diagnostics = self.manager.discover()
        if self.diagnostics:
            self._write(
                "工具扫描诊断：" + "; ".join(f"{path.name}: {error}" for path, error in self.diagnostics)
            )
        self.refresh_shortcut_state()

    def _update_start_button(self):
        self.refresh_shortcut_state()

    def _save_shortcut(self, tool, option_id):
        previous = self._shortcut()
        self.app.config["tools"]["pro_shortcut"] = dict(previous, tool_id=tool.id, launch_option_id=option_id)
        if not self.app.save_config():
            self.app.config["tools"]["pro_shortcut"] = previous
        self.refresh_shortcut_state()

    def _write(self, message, *, to_main=False):
        self.app.main_window.send("tool_log", text=str(message))
        if to_main:
            self.app.log_message(message)


class FontHost(WolfFontPanel):
    def _set_loaded(self, loaded):
        super()._set_loaded(loaded)
        if not loaded and self.game_path:
            self.app.main_window.send(
                "font_status",
                status=self.status_var.get(),
                sample=self.sample_var.get(),
                size=self.size_var.get(),
            )

    def set_game_path(self, game_path, context=None):
        if game_path:
            self.status_var.set("正在读取字体配置和字体目录...")
        super().set_game_path(game_path, context)

    def _update_previews(self):
        super()._update_previews()
        if self.context:
            files = set()
            for i, original in enumerate(self.context["original_slots"]):
                for candidate in [
                    self._candidate_for_family(original),
                    self._selection(i, for_coverage=True),
                ]:
                    if candidate and candidate["source"] in ("module", "game", "current"):
                        files.update(str(f["path"]) for f in candidate["files"])
            self.app.main_window.send(
                "fonts",
                slots=SLOT_NAMES,
                paths=sorted(files),
                choices=[list(box.cget("values")) for box in self.combos],
                selected=[box.current() for box in self.combos],
                original=[x.get() for x in self.original_family_vars],
                coverage=[x.get() for x in self.coverage_vars],
                sample=self.sample_var.get(),
                size=self.size_var.get(),
                status=self.status_var.get(),
                enabled=not self.apply_button.instate(["disabled"]),
                families=[
                    self._selection(i).get("family", "") if self._selection(i) else "" for i in range(4)
                ],
            )


class DesktopBackend:
    """Controller port for tasks, existing engine dialogs and project reads.

    The desktop owns all top-level navigation. The Tk interpreter is a dialog
    owner and runs the existing task controller's event queue on this thread.
    """

    def show_file_selection_dialog(self, title, prompt, file_list):
        result = self.output_mode_panel.ask("list", title, prompt, file_list, selected=0, confirm="选择")
        return file_list[result["index"]] if result else None

    apply_pending_rtp = MainWindow.apply_pending_rtp
    _on_completion_notification_change = MainWindow._on_completion_notification_change

    def __init__(self, root, app, config, output):
        self.root, self.app, self.config, self.output = root, app, config, output
        self.desktop_pid = int(os.environ.get("WINDY_DESKTOP_PID", os.getppid()))
        self.mode = config.get("selected_mode", "easy")
        self.status = "就绪"
        self._rtp_detection_pending = True
        self.completion_notification_var = tk.BooleanVar(
            root, value=config.get("enable_completion_notification")
        )
        self.answers = queue.SimpleQueue()
        self.inbox = queue.SimpleQueue()
        self.pool = ThreadPoolExecutor(3, thread_name_prefix="project")
        self.epoch = 0
        self.host = ttk.Frame(root)
        self.progress_panel = ProjectController(self)
        self.shortcut = ("问题审阅", False)
        self.last_state = None
        self.wolf = False
        self._last_running = None
        self.output_mode_panel = Options(self)
        self.dictionary = Dictionary(self)
        self.host.handle_apply_base_dict_result = self.dictionary.applied
        self.api = ApiSettings(self)
        self.update_rtp_button_text()

    @cached_property
    def tools_panel(self):
        return ToolHost(self.host, self.app, self.set_shortcut)

    @cached_property
    def font_panel(self):
        return FontHost(self.host, self.app)

    def send(self, event, **fields):
        line = json.dumps(
            dict(event=event, epoch=self.epoch, **fields), ensure_ascii=False, separators=(",", ":")
        )
        try:
            self.output.write(line.encode("utf-8", errors="replace") + b"\n")
            self.output.flush()
        except OSError:
            # A disconnected Windows pipe can also report EINVAL during startup.
            self.inbox.put({"op": "eof"})

    def start(self):
        # A mapped transparent owner keeps transient engine dialogs visible on Windows.
        self.root.overrideredirect(True)
        self.root.attributes("-alpha", 0)
        self.root.geometry("1x1+0+0")
        self.root.deiconify()
        self.send("ready", version=self.app.build_info.get("version", ""), mode=self.mode)
        threading.Thread(target=self._read, name="desktop-input", daemon=True).start()
        self.root.after(1, self._pump)

    def _read(self):
        try:
            for line in messages():
                message = json.loads(line)
                target = self.answers if message["op"] == "answer" else self.inbox
                target.put(message)
        finally:
            self.answers.put(None)
            self.inbox.put({"op": "eof"})

    def background(self, work, done, failed=None):
        epoch = self.epoch
        future = self.pool.submit(work)
        future.add_done_callback(lambda f: self.inbox.put((epoch, f, done, failed)))
        return future

    def _pump(self):
        try:
            until = time.monotonic() + 0.01
            while not self.inbox.empty() and time.monotonic() < until:
                item = self.inbox.get()
                if isinstance(item, tuple):
                    epoch, future, done, failed = item
                    if epoch != self.epoch or future.cancelled():
                        continue
                    if failed and future.exception():
                        failed(future.exception())
                    else:
                        done(future.result())
                else:
                    self.dispatch(item)
                if self.app._closing:
                    return
            self.sync()
        except (BrokenPipeError, EOFError):
            self.shutdown()
        except Exception as error:
            log.exception("Desktop task failed")
            self.add_log(str(error), "error")
            self.update_status(str(error))
            self.send("failed", text=str(error))
        finally:
            if not self.app._closing:
                self.root.after(12, self._pump)

    def shutdown(self):
        self.progress_panel.stop()
        self.pool.shutdown(wait=False, cancel_futures=True)
        self.app._closing = True
        self.app._task_stop.set()
        self.app._finish_close()

    def set_shortcut(self, name, enabled):
        self.shortcut = name, enabled

    def sync(self):
        profile = self.output_mode_panel.profile or {}
        running = tuple(self.tools_panel.manager.running)
        if self._last_running != running:
            self._last_running = running
            self.tools()
        config = self.config["pro_mode_settings"]
        state = dict(
            mode=self.mode,
            busy=self.app.is_processing,
            modal=self.root.grab_current() is not None or self.app.update_controller.updating,
            wolf=self.wolf,
            format=self.output_mode_panel.summary if self.output_mode_panel.path else "",
            utf8=profile.get("mode") == "utf8",
            notice=bool(profile and self.config["output_settings"]["upgrade_notice_pending"]),
            encoding=profile.get("legacy_encoding", self.config["output_settings"]["legacy_encoding"]),
            auto=config.get("auto_import_after_release", False),
            notify=self.completion_notification_var.get(),
            shortcut=self.shortcut,
            rtp=self.rtp,
        )
        if state != self.last_state:
            self.last_state = state
            self.send("state", **state)

    @property
    def editor_active(self):
        return bool(
            self.api.active
            or self.dictionary.active
            or self.progress_panel.group
            or self.progress_panel.photos
        )

    def render_update(self, controller):
        if controller is None:
            self.send("update_close")
            return
        info = controller.result
        newer = info is not None and info.comparison == "newer"
        site = info and info.status == "available" and info.comparison == "unknown"
        current = (info.installed_version if info else "") or controller.build_info.get("version", "未知版本")
        version = (
            f"{current} → {info.version} · {info.artifact.size / 1_000_000:.1f} MB"
            if newer
            else f"当前版本：{current}"
        )
        self.send(
            "update",
            status=controller.status,
            version=version,
            notes=(info.notes or "本次更新未填写说明。") if newer else "",
            auto=controller.check_on_startup,
            report=controller.report_error_logs,
            busy=bool(controller.busy),
            updating=controller.updating,
            progress=controller.progress,
            primary="立即更新" if newer else "前往网站" if site else "重新检查",
            later="稍后" if newer else "关闭",
        )

    def update_action(self, msg):
        controller = self.app.update_controller
        if not controller.native_visible or controller.updating:
            return
        action = msg["action"]
        if action == "close":
            controller.close_dialog()
        elif action == "preferences":
            controller.save_preferences(msg["auto"], msg["report"])
        else:
            info = controller.result
            if info and info.comparison == "newer":
                controller.install()
            elif info and info.status == "available" and info.comparison == "unknown":
                import webbrowser

                webbrowser.open(info.notes_url)
            else:
                controller.check()

    def switch_to_mode(self, mode):
        self.mode = mode

    def get_current_mode(self):
        return self.mode

    def update_rtp_button_text(self):
        selected = [k for k, v in self.config["pro_mode_settings"]["rtp_options"].items() if v]
        name = (
            "2003繁中"
            if selected == ["2003zh_tw"]
            else selected[0]
            if len(selected) == 1
            else f"{len(selected)}个"
            if selected
            else "无"
        )
        self.rtp = f"RTP选择: {name}"

    def add_log(self, text, level="normal"):
        self.send("log", text=f"[{datetime.now():%H:%M:%S}] {text}", level=level)

    def update_status(self, message):
        self.status = message
        self.send("status", text=message)

    def get_status(self):
        return self.status

    def update_easy_status(self, message):
        self.send("easy_status", text=message)

    def update_easy_progress(self, value):
        self.send("easy_progress", value=value)

    def set_controls_enabled(self, enabled):
        self.progress_panel.enabled = enabled
        self.tools_panel.refresh_shortcut_state()
        self.send("working", busy=not enabled)
        if enabled:
            self.root.after_idle(self.progress_panel.refresh)

    def picture_result(self, count, exported):
        self.send("picture_result", count=count if not exported else 0)

    def refresh_game_context(self):
        path = self.app.get_game_path()
        self._rtp_detection_pending = True
        self.app._picture_scan_open_path = None
        if self.wolf and self.font_panel.game_path != path:
            self.font_panel.set_visible(False)
            self.font_panel.set_game_path("")
        self.wolf = False
        self.send("path", path=path)
        self.picture_result(0, False)
        detected = detect_game_engine(path) if path else None
        self.apply_pending_rtp(path, detected)
        self.output_mode_panel.refresh(path, detected)
        if detected and detected.engine == "rm200x":
            if self.app.check_legacy_picture_scan(path, self.output_mode_panel.profile):
                return
        elif detected and detected.engine == "wolf":

            def mount(context):
                if context and self.app.get_game_path() == path:
                    self.wolf = True
                    self.font_panel.set_game_path(path, context)

            self.background(lambda: wolf.try_get_font_revision_context(path), mount)
        self.progress_panel.refresh()

    def tools(self):
        panel = self.tools_panel
        shortcut = panel._shortcut()
        self.send(
            "tools",
            shortcut=shortcut,
            items=[
                dict(
                    id=t.id,
                    name=t.name,
                    version=t.version,
                    author=t.author,
                    description=t.description,
                    options=[[o.id, o.name] for o in t.launch_options],
                    label=t.launch_options_label,
                    available=t.available,
                    shortcut=bool(t.pro_shortcut_name),
                    running=panel._is_running(t),
                )
                for t in panel.tools
            ],
        )

    def dispatch(self, msg):
        op = msg["op"]
        if op == "eof":
            self.shutdown()
            return
        if op == "close":
            if self.progress_panel.can_close():
                self.app._on_close()
                if self.app._closing:
                    self.progress_panel.stop()
                    self.pool.shutdown(wait=False, cancel_futures=True)
            return
        if op == "path":
            if self.app.is_processing or self.root.grab_current():
                self.send("path", path=self.app.get_game_path())
                return
            self.epoch = msg["epoch"]
            self.app.game_path.set(msg["path"])
            self.progress_panel.query = self.progress_panel.raw_query = ""
            self.refresh_game_context()
            return
        if msg.get("epoch", self.epoch) != self.epoch:
            return
        if op == "update":
            self.update_action(msg)
        elif op == "api":
            self.api.dispatch(msg)
        elif op == "dict":
            self.dictionary.dispatch(msg)
        elif op == "mode":
            self.mode = msg["mode"]
        elif op == "tab":
            self.font_panel.set_visible(msg["tab"] == 4)
            if msg["tab"] == 2:
                self.progress_panel.activate()
        elif op == "search":
            self.progress_panel.search(msg["query"])
        elif op == "action":
            self.action(msg["name"])
        elif op == "option":
            key = msg["name"]
            if key == "notify":
                self.completion_notification_var.set(msg["value"])
                self._on_completion_notification_change()
            elif key in ("auto_import_after_release", "legacy_encoding"):
                self.app.save_pro_mode_settings({key: msg["value"]})
        elif op == "tool":
            panel = self.tools_panel
            tool = next(t for t in panel.tools if t.id == msg["id"])
            option = msg["option"] or None
            if msg["shortcut"]:
                if tool.pro_shortcut_name and tool.available:
                    panel._save_shortcut(tool, option)
                    self.tools()
            else:
                panel.start_tool_by_id(tool.id, option)
        elif op == "font":
            font = self.font_panel
            if msg["name"] == "restore":
                font.restore_original()
            elif msg["name"] == "apply":
                font.apply_revision()
            elif msg["name"] == "sample":
                font.sample_var.set(msg["value"])
                font.size_var.set(msg["size"])
            else:
                box = font.combos[msg["slot"]]
                box.current(msg["index"])
                font._update_previews()
        else:
            self.progress_panel.dispatch(msg)

    def action(self, name):
        if name in ("configure_gemini", "configure_deepseek"):
            self.api.open(name == "configure_gemini")
        elif name == "edit_dictionary":
            self.dictionary.open()
        elif name == "select_rtp":
            self.output_mode_panel.rtp()
            self.update_rtp_button_text()
        elif name == "browse":
            self.app.browse_game_path()
        elif name == "output":
            self.output_mode_panel.show_choice()
        elif name == "dismiss":
            self.output_mode_panel.dismiss_notice()
        elif name == "export_settings":
            self.output_mode_panel.export()
        elif name == "update":
            self.app.show_updates()
        elif name == "tools_refresh":
            self.tools_panel.refresh_tools()
            self.tools()
        elif name == "tools_help":
            self.tools_panel._show_tools_help()
        elif name == "tools_folder":
            self.tools_panel._open_tools_dir()
        elif name == "shortcut":
            self.tools_panel.start_shortcut()
        elif name == "supplement":
            self.output_mode_panel.supplement()
        elif name == "resume":
            self.progress_panel.resume()
        else:
            self.app.start_task(name, mode="easy" if name == "easy_flow" else "pro")
