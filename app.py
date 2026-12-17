# app.py
import subprocess
import sys
import sqlite3
from collections import deque
import os
import tkinter as tk
from tkinter import messagebox, filedialog
import queue
import threading
import traceback
import logging
import time
import platform
import copy
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

# 导入 UI 层 (这里先假设 UI 类已定义，后面再实现)
from ui import main_window #, config_dialogs, rtp_dialog, dict_editor # 等

# 导入 Core 层
from core import config as cfg # 重命名避免与 tkinter.config 冲突
from core.tasks import (
    initialize, rename, export, json_creation, supplement,
    dict_generation, translate, json_release, import_task,
    easy_mode_flow, apply_base_dictionary
)
from core.utils import (text_processing, dictionary_manager)
from ui.dict_editor import DictEditorWindow
from core.utils.file_system import get_executable_dir, ensure_dir_exists, write_json_atomic  # 导入路径辅助函数
from core.utils.engine_detection import detect_game_engine
from core.utils import windows_notifications
from core.utils import output_mode
from core.external import easyrpg
from core.utils.task_control import exclusive_work, WorkBusyError
from core.updates import load_build_info, UpdateError
from core.error_reports import ErrorReports, ReportedPictureError, failed_tool
from ui.update_dialog import UpdateController

log = logging.getLogger(__name__) # 获取 logger 实例

CONTINUOUS_TASK_NAMES = {
    'initialize',
    'export',
    'rename',
    'create_json',
    'generate_dictionary',
    'translate',
    'release_json',
    'import',
    'easy_flow',
}

FAILURE_STATUS_KEYWORDS = ("失败", "中止", "错误")


class TaskMessageProxy:
    """Forward task messages while tracking whether the task reported a problem."""

    def __init__(self, target_queue, stop_event=None, reports=None, task=""):
        self.target_queue = target_queue
        self.stop_event = stop_event if stop_event is not None else threading.Event()
        self.has_problem = False
        self.picture_warnings = []
        self.reports = reports
        self.task = task
        self.report_project = {}
        self.events = deque(maxlen=12)
        self._lock = threading.Lock()

    def put(self, message):
        with self._lock:
            self._track_message(message)
        self.target_queue.put(message)

    def _track_message(self, message):
        if not isinstance(message, tuple) or len(message) < 2:
            return

        msg_type, content = message[0], message[1]
        if msg_type == "picture_overflow":
            self.picture_warnings.append(content)
        elif msg_type == "error":
            if self.reports and self.reports.enabled and not self.has_problem and not self.stop_event.is_set():
                # Translation pauses have structured reports at their owning failure site.
                exc = sys.exc_info()[1]
                if not isinstance(exc, ReportedPictureError) and not str(content).startswith("翻译已暂停") and not any(
                    word in str(content).lower() for word in ("api key", "api 配置", "额度不足", "已取消")
                ):
                    self.reports.capture("task-error", self.task, dict(task=self.task, message=str(content),
                        stack="".join(traceback.format_exception(type(exc), exc, exc.__traceback__)) if exc else None,
                        project=self.report_project, events=list(self.events), tool=failed_tool.get()))
            self.has_problem = True
        elif msg_type == "status" and isinstance(content, str):
            self.events.append((time.time(),content))
            if any(keyword in content for keyword in FAILURE_STATUS_KEYWORDS):
                self.has_problem = True

class RPGTranslatorApp:
    """主应用程序类，负责协调 UI 和核心逻辑。"""

    def __init__(self, root, window_factory=None):
        """
        初始化应用程序。

        Args:
            root (tk.Tk): Tkinter 的根窗口。
        """
        self.root = root
        self.root.protocol("WM_DELETE_WINDOW", self._on_close) # 绑定关闭事件

        self.executable_dir = get_executable_dir()
        self.build_info = load_build_info()
        self.works_dir = os.path.join(self.executable_dir, "Works")
        self.config_file_path = os.path.join(self.executable_dir, "app_config.json") # 定义路径
        ensure_dir_exists(self.works_dir)
        self.config_manager = cfg.ConfigManager(self.config_file_path) # 实例化管理器
        self.config = self.config_manager.load_config() # 加载配置
        self.error_reports = None
        try:
            self.error_reports = ErrorReports(self.executable_dir, self.build_info, self.config)
        except (OSError, sqlite3.Error, ValueError, UpdateError):
            log.warning("错误报告队列不可用")
        if self.error_reports:
            previous_tk_hook = root.report_callback_exception
            previous_sys_hook = sys.excepthook
            previous_thread_hook = threading.excepthook
            def tk_error(cls, exc, tb):
                self.error_reports.exception("ui-exception", "Tk", exc)
                previous_tk_hook(cls, exc, tb)
            def process_error(cls, exc, tb):
                if isinstance(exc, Exception):
                    self.error_reports.exception("process-exception", "main", exc)
                previous_sys_hook(cls, exc, tb)
            def thread_error(args):
                if args.thread is not self.error_reports.thread and isinstance(args.exc_value, Exception):
                    self.error_reports.exception("process-exception", "thread", args.exc_value)
                previous_thread_hook(args)
            root.report_callback_exception = tk_error
            sys.excepthook = process_error
            threading.excepthook = thread_error
        dictionary_manager.ensure_base_dictionaries()
        if not os.path.exists(self.config_file_path):
            try:
                self.config_manager.save_config(self.config)
            except Exception as e:
                log.exception(f"创建默认配置文件失败: {e}")

        # --- 应用状态 ---
        self.game_path = tk.StringVar()
        self.is_processing = False # 标记是否有后台任务在运行
        self.current_task_thread = None # 引用当前运行的任务线程 (可选)
        self._task_stop = threading.Event()
        self._closing = False
        self._closed = False

        # --- 后台任务处理 ---
        self.message_queue = queue.Queue()
        self.thread_pool = ThreadPoolExecutor(max_workers=1) # 主任务通常只跑一个
        # 新增：用于存储任务ID和对应编辑器实例的映射
        self._editor_callbacks_registry = {}
        self.root.after(100, self._process_messages) # 启动消息循环

        # --- 初始化 UI ---
        # 将 self (App实例) 传递给 MainWindow，以便 UI 调用 App 的方法
        self.main_window = (window_factory or main_window.MainWindow)(self.root, self, self.config)
        self.update_controller = UpdateController(self)

        # 根据加载的配置设置初始模式和窗口大小
        initial_mode = self.config.get('selected_mode', 'easy')
        self.main_window.switch_to_mode(initial_mode)

        log.info("WindyTranslator 应用程序已初始化。")
        self.log_message("程序已启动，请选择游戏目录", "normal")

    # --- UI 调用接口 ---

    def show_updates(self):
        self.update_controller.show()

    def update_blocker(self, update_dialog):
        if self.is_processing or (self.current_task_thread and self.current_task_thread.is_alive()):
            return "请先等待当前任务完成，再更新 WindyTranslator。"
        manager = self.main_window.tools_panel.manager
        if any(tool.process.poll() is None for tool in manager.running.values()):
            return "请先关闭运行中的工具，再更新 WindyTranslator。"
        font = self.main_window.font_panel
        if font._loading or font._font_apply_active:
            return "请先等待字体操作完成，再更新 WindyTranslator。"
        def open_windows(widget):
            for child in widget.winfo_children():
                if isinstance(child, tk.Toplevel) and child is not update_dialog:
                    return True
                if child is not update_dialog and open_windows(child):
                    return True
            return False
        if open_windows(self.root) or getattr(self.main_window, "editor_active", False):
            return "请先保存并关闭其他编辑窗口，再更新 WindyTranslator。"
        return ""

    def exit_for_update(self):
        if not self.update_controller.updating:
            raise RuntimeError("没有正在准备的更新")
        self.main_window.font_panel.close()
        self.thread_pool.shutdown(wait=True)
        self.update_controller.close()
        if self.error_reports:
            self.error_reports.close()
        self._closing = self._closed = True
        self.root.destroy()

    def browse_game_path(self):
        """弹出目录选择对话框，更新游戏路径。"""
        path = filedialog.askdirectory(title="选择游戏目录", parent=self.root)
        if path:
            detected = detect_game_engine(path)
            if detected:
                self.game_path.set(path)
                self.main_window.refresh_game_context()
                self.log_message(f"已选择游戏目录: {path} ({detected.engine})")
                self.update_status("游戏目录已选择，可以开始操作。")
            else:
                messagebox.showerror(
                    "路径无效",
                    "选择的目录不是有效的受支持游戏目录（未找到可识别的游戏数据文件）。",
                    parent=self.root,
                )
                self.log_message("选择了无效的游戏目录。", "error")

    def get_game_path(self):
        """获取当前游戏路径。"""
        path = self.game_path.get().strip()
        return os.path.normpath(path) if path else ""

    def check_legacy_picture_scan(self, path, profile):
        from core.tasks import picture_scan_upgrade
        if self._closing or self.is_processing or self.current_task_thread or self.update_controller.updating:
            return False
        if getattr(self, "_picture_scan_open_path", None) == path:
            return False
        if not profile or not profile["recorded"]:
            return False
        self._picture_scan_open_path = path
        if not picture_scan_upgrade.needs_scan(path, self.works_dir):
            return False
        self._run_task_in_thread(
            picture_scan_upgrade.upgrade, [path, self.works_dir],
            dict(source_encoding=profile["source_encoding"],
                 export_scope=self.config.get("pro_mode_settings", {}).get("export_scope", {}),
                 source_language=self.config.get("translate_config", {}).get("source_language", "日语"),
                 message_queue=self.message_queue), task_name="旧工程图片文字补扫",
        )
        return True

    def get_output_profile(self, game_path=None):
        return output_mode.get_profile(self.config, game_path or self.get_game_path(), self.works_dir)

    def ensure_output_profile(self, game_path):
        if getattr(self, "_resolving_output_profile", False):
            return None
        self._resolving_output_profile = True
        try:
            return output_mode.ensure_project(
                self.config, game_path, self.works_dir, self._resolve_unrecorded_encoding,
            )
        except WorkBusyError as error:
            messagebox.showwarning("作品正在处理", str(error), parent=self.root)
        except (OSError, ValueError) as error:
            log.exception("读取或创建工程设置失败")
            messagebox.showerror("工程设置失败", str(error), parent=self.root)
        finally:
            self._resolving_output_profile = False
        return None

    def _resolve_unrecorded_encoding(self, game_path):
        try:
            return output_mode.detect_unrecorded_encoding(game_path)
        except (easyrpg.EncodingDetectionError, OSError, UnicodeError) as error:
            return self.main_window.output_mode_panel.choose_source_encoding(game_path, str(error))

    def set_output_profile(self, game_path, mode, make_default=False):
        previous = copy.deepcopy(self.config["output_settings"])
        try:
            with exclusive_work(game_path, self.works_dir):
                previous_project = output_mode.save_project_locked(
                    self.config, game_path, self.works_dir, mode=mode,
                    make_default=make_default,
                )
                self.config["output_settings"]["onboarding_seen"] = True
                self.config["output_settings"]["upgrade_notice_pending"] = False
                if not self.save_config():
                    self.config["output_settings"] = previous
                    write_json_atomic(output_mode.project_settings_path(game_path, self.works_dir), previous_project)
                    return False
        except WorkBusyError as error:
            messagebox.showwarning("作品正在处理", str(error), parent=self.root)
            return False
        except (OSError, ValueError) as error:
            self.config["output_settings"] = previous
            log.exception("保存工程输出设置失败")
            messagebox.showerror("保存失败", f"无法保存输出方式：{error}", parent=self.root)
            return False
        detected = detect_game_engine(self.get_game_path())
        self.main_window.output_mode_panel.refresh(self.get_game_path(), detected, show_intro=False)
        self.log_message("输出方式已保存，下一次导入将使用所选方式。")
        return True

    def start_task(self, task_name, mode='pro', game_path=None, task_id_for_callback=None, task_payload=None):
        """
        根据任务名称启动相应的后台任务。

        Args:
            task_name (str): 任务的唯一标识符 (例如 'initialize', 'translate', 'easy_flow')。
            mode (str): 当前的操作模式 ('easy' 或 'pro')，用于更新 UI 状态。
            game_path (str, optional): 从外部（如DictEditor）传递的游戏路径。
                                      如果为 None，则使用 self.get_game_path()。
            task_id_for_callback (str, optional): 用于回调的唯一任务 ID，通常用于编辑器实例。
            task_payload (object, optional): 独立工具任务需要的结构化参数。
        """
        if self._closing or self.update_controller.updating:
            return
        if self.is_processing or self.current_task_thread is not None:
            self.log_message("请等待当前操作完成。", "error")
            parent_window_for_msg = self.root
            # 如果此任务是由编辑器发起的，错误提示应相对于编辑器
            if task_id_for_callback and task_id_for_callback in self._editor_callbacks_registry:
                 editor = self._editor_callbacks_registry.get(task_id_for_callback)
                 if editor and editor.winfo_exists():
                     parent_window_for_msg = editor
            messagebox.showwarning("操作繁忙", "请等待当前操作完成后再试。", parent=parent_window_for_msg)
            # 如果是从编辑器调用的，并且操作被阻止，需要通知编辑器（可选，但更好）
            if task_id_for_callback and task_id_for_callback in self._editor_callbacks_registry:
                editor = self._editor_callbacks_registry.pop(task_id_for_callback) # 移除，因为任务未启动
                if editor and editor.winfo_exists():
                    editor.handle_apply_base_dict_result(False, "操作繁忙，任务未启动。")
            return
        current_game_path = game_path if game_path is not None else self.get_game_path()
        if not current_game_path and task_name not in ('configure_gemini', 'configure_deepseek', 'select_rtp'):
            if not self._check_game_path_set(current_game_path):
                return
        self._dispatch_task(task_name, mode, current_game_path, task_id_for_callback, task_payload)

    def _select_release_json(self, current_game_path):
        json_files = self._find_translated_json_files(current_game_path)
        if not json_files:
            messagebox.showerror("错误", f"在 Works/{self._get_work_subfolder(current_game_path)}/translated 目录下未找到翻译后的 JSON 文件。", parent=self.root)
            return
        if len(json_files) == 1:
            return json_files[0]
        selected_filename = self.main_window.show_file_selection_dialog(
            "选择翻译文件",
            "请选择要导入的翻译 JSON 文件:",
            [os.path.basename(p) for p in json_files]
        )
        if not selected_filename:
            self.log_message("取消选择翻译文件。", "warning")
            return None
        return os.path.join(self._get_translated_dir(current_game_path), selected_filename)

    def _import_pictures(self, current_game_path, detected, task_payload):
        if not detected or detected.engine != "rm200x" or task_payload == "auto_import":
            return True
        path = Path(current_game_path)
        if not any((path / scripts / "PictureText/layout.json").is_file()
                   for scripts in ("StringScripts", "StringScripts_Origin")):
            return True
        return messagebox.askyesnocancel(
            "导入图片译文",
            "是：导入图片译文，没译文的图片恢复原图。\n"
            "否：不导入图片译文，恢复原图。\n"
            "两种方式都会导入普通文本。",
            parent=self.root,
        )

    def _dispatch_task(self, task_name, mode, current_game_path, task_id_for_callback, task_payload):
        task_func = None
        task_args = []
        task_kwargs = {}

        # 从配置中获取所需参数
        pro_config = self.config.get('pro_mode_settings', {}) # 专业模式的独立配置
        source_encoding = pro_config.get('export_source_encoding', 'auto')
        target_encoding = self.config['output_settings']['legacy_encoding']
        project_output_mode = "legacy"
        detected = detect_game_engine(current_game_path) if current_game_path else None
        if task_name in ('initialize', 'easy_flow', 'select_rtp'):
            self.main_window.apply_pending_rtp(current_game_path, detected)
            rtp_options = pro_config['rtp_options']
        if detected and detected.engine == "rm200x":
            profile = self.ensure_output_profile(current_game_path)
            if profile is None:
                return
            if task_name in CONTINUOUS_TASK_NAMES and not self.config["output_settings"]["onboarding_seen"]:
                self.main_window.output_mode_panel.refresh(current_game_path, detected, show_intro=False)
                if not self.main_window.output_mode_panel.show_choice(initial=True):
                    return
                profile = self.get_output_profile(current_game_path)
            project_output_mode = profile["mode"]
            source_encoding = profile["source_encoding"]
            target_encoding = profile["target_encoding"]
        export_scope = pro_config.get('export_scope', {})
        world_dict_config = self.config.get('world_dict_config', {})
        translate_config = self.config.get('translate_config', {})

        # 根据 task_name 选择任务函数和参数
        if task_name == 'initialize':
            task_func = initialize.run_initialize
            task_args = [current_game_path, rtp_options]
            task_kwargs = dict(source_encoding=source_encoding, message_queue=self.message_queue,
                               output_mode=project_output_mode)
        elif task_name == 'rename':
            task_func = rename.run_rename
            task_args = [current_game_path, self.message_queue]
            task_kwargs = dict(source_encoding=source_encoding, output_mode=project_output_mode,
                               works_dir=self.works_dir)
        elif task_name == 'export':
            task_func = export.run_export
            task_args = [current_game_path]
            task_kwargs = dict(source_encoding=source_encoding, export_scope=export_scope,
                               message_queue=self.message_queue, works_dir=self.works_dir,
                               source_language=translate_config.get("source_language", "日语"))
        elif task_name == 'supplement':
            task_func = supplement.run_supplement
            task_args = [current_game_path, self.works_dir, task_payload, self.message_queue]
            task_kwargs = dict(source_encoding=source_encoding)
        elif task_name == 'create_json':
            task_func = json_creation.run_create_json
            task_args = [current_game_path, self.works_dir, self.message_queue]
        elif task_name == 'generate_dictionary':
            task_func = dict_generation.run_generate_dictionary
            task_args = [current_game_path, self.works_dir, world_dict_config, self.message_queue]
        elif task_name in ('translate', 'translate_selected'):
            task_func = translate.run_translate
            task_args = [current_game_path, self.works_dir, translate_config, world_dict_config, self.message_queue]
            if task_name == 'translate_selected':
                task_kwargs = task_payload
        elif task_name == 'release_json':
            selected_json_path = self._select_release_json(current_game_path)
            if not selected_json_path:
                return
            task_func = json_release.run_release_json
            task_args = [current_game_path, self.works_dir, selected_json_path, self.message_queue]
        elif task_name == 'import':
            import_pictures = self._import_pictures(current_game_path, detected, task_payload)
            if import_pictures is None:
                return
            task_func = import_task.run_import
            task_args = [current_game_path]
            task_kwargs = dict(source_encoding=source_encoding, target_encoding=target_encoding,
                               message_queue=self.message_queue, output_mode=project_output_mode,
                               font_language=cfg.target_language_code(translate_config),
                               works_dir=self.works_dir, import_pictures=import_pictures)
        elif task_name == 'apply_wolf_fonts':
            from core.engines import wolf

            task_func = wolf.apply_font_revision
            task_args = [current_game_path, task_payload, self.message_queue]
        elif task_name == 'easy_flow':
             # 轻松模式需要检查 API Key 是否配置
             if not world_dict_config.get("api_key") or not translate_config.get("api_key"):
                 messagebox.showerror("配置缺失", "请先在 字典API 和 翻译API 配置中填写 API Key。", parent=self.root)
                 return

             task_func = easy_mode_flow.run_easy_flow
             task_args = [current_game_path, self.works_dir, rtp_options]
             task_kwargs = dict(
                 source_encoding=source_encoding, target_encoding=target_encoding,
                 export_scope=export_scope, world_dict_config=world_dict_config,
                 translate_config=translate_config, message_queue=self.message_queue,
                 output_mode=project_output_mode,
             )
        elif task_name == 'apply_base_dictionary_manual':
            task_func = apply_base_dictionary.run_apply_base_dictionary
            # task_id_for_callback 将通过 kwargs 传递给任务函数
            if task_id_for_callback:
                task_kwargs['task_id_for_callback'] = task_id_for_callback
            task_args = [current_game_path, self.works_dir, world_dict_config.copy(), self.message_queue]
        elif task_name == 'start_game':
             self._start_game() # 直接调用内部方法，不需后台线程
             return
        elif task_name == 'edit_dictionary':
             self._open_dict_editor() # 直接调用内部方法
             return

        elif task_name == 'configure_gemini':
             self._open_gemini_config() # 直接调用内部方法
             return
        elif task_name == 'configure_deepseek':
             self._open_deepseek_config() # 直接调用内部方法
             return
        elif task_name == 'select_rtp':
             self._open_rtp_selection() # 直接调用内部方法
             return

        else:
            self.log_message(f"未知的任务名称: {task_name}", "error")
            messagebox.showerror("错误", f"无法识别的操作: {task_name}", parent=self.root)
            return

        if task_func:
            font_panel = None
            if task_name == 'apply_wolf_fonts' and hasattr(self.main_window, "font_panel"):
                font_panel = self.main_window.font_panel
                font_panel.begin_apply()
            try:
                project = {"engine": detected.engine if detected else None, "mode": mode}
                if detected and detected.engine == "rm200x":
                    project.update(sourceEncoding=source_encoding, targetEncoding=target_encoding)
                self._run_task_in_thread(task_func, task_args, task_kwargs, task_name, mode, project)
            except Exception:
                if font_panel:
                    font_panel.finish_apply()
                raise

    def save_pro_mode_settings(self, settings):
        """保存专业模式的设置到配置中。由 ProModePanel 调用。"""
        if 'pro_mode_settings' not in self.config:
            self.config['pro_mode_settings'] = {}
        path = self.get_game_path()
        detected = detect_game_engine(path) if path else None
        global_settings = {key: value for key, value in settings.items() if key in cfg.DEFAULT_PRO_MODE_SETTINGS}
        encoding = settings.get("legacy_encoding")
        if detected and detected.engine == "rm200x":
            global_settings.pop("export_source_encoding", None)
            previous_pro = copy.deepcopy(self.config['pro_mode_settings'])
            try:
                with exclusive_work(path, self.works_dir):
                    profile = self.get_output_profile(path)
                    if profile["mode"] != "legacy":
                        encoding = None
                    previous_project = output_mode.save_project_locked(
                        self.config, path, self.works_dir, legacy_encoding=encoding,
                        source_encoding=settings.get("export_source_encoding"),
                    )
                    self.config['pro_mode_settings'].update(global_settings)
                    if not self.save_config():
                        self.config['pro_mode_settings'] = previous_pro
                        write_json_atomic(output_mode.project_settings_path(path, self.works_dir), previous_project)
                        return False
            except WorkBusyError as error:
                messagebox.showwarning("作品正在处理", str(error), parent=self.root)
                return False
            except (OSError, ValueError) as error:
                log.exception("保存专业模式设置失败")
                messagebox.showerror("保存失败", str(error), parent=self.root)
                return False
        elif encoding in output_mode.SUPPORTED_ENCODINGS:
            self.config['output_settings']['legacy_encoding'] = encoding
        if not detected or detected.engine != "rm200x":
            self.config['pro_mode_settings'].update(global_settings)
            if not self.save_config():
                return False
        self.main_window.output_mode_panel.refresh(path, detected, show_intro=False)
        return True

    def save_config(self):
        """保存当前应用配置。"""
        try:
            # 更新当前选择的模式
            self.config['selected_mode'] = self.main_window.get_current_mode()
            if not self.config_manager.save_config(self.config):
                return False
            self.log_message("配置已保存。", "success")
            return True
        except Exception as e:
            log.exception("保存配置失败。")
            self.log_message(f"保存配置失败: {e}", "error")
            messagebox.showerror("保存失败", f"无法保存配置文件。\n错误: {e}", parent=self.root)
            return False

    def completion_notifications_enabled(self):
        """返回是否启用任务完成提醒。"""
        return bool(self.config.get('enable_completion_notification', False))

    def log_message(self, message, level="normal"):
        """将消息记录到 UI 日志区域。"""
        if hasattr(self, 'main_window') and self.main_window:
            self.main_window.add_log(message, level)
        else:
            print(f"[{level.upper()}] {message}") # UI 未就绪时的备用方案

    def update_status(self, message):
        """更新 UI 状态栏文本。"""
        if hasattr(self, 'main_window') and self.main_window:
            self.main_window.update_status(message)

    def update_easy_mode_status(self, message):
        """更新轻松模式状态标签。"""
        if hasattr(self, 'main_window') and self.main_window:
            self.main_window.update_easy_status(message)

    def update_easy_mode_progress(self, value):
        """更新轻松模式进度条。"""
        if hasattr(self, 'main_window') and self.main_window:
            self.main_window.update_easy_progress(value)

    def set_processing_state(self, processing):
        """设置应用的繁忙状态，并更新 UI 控件的可用性。"""
        self.is_processing = processing
        if hasattr(self, 'main_window') and self.main_window:
             # MainWindow 需要实现 disable_controls/enable_controls 方法
             self.main_window.set_controls_enabled(not processing)

    # --- 内部方法 ---

    def _get_work_subfolder(self, game_path_override=None):
        """获取当前游戏对应的 Works 子目录名。"""
        current_game_path = game_path_override if game_path_override is not None else self.get_game_path()
        if not current_game_path: return None
        game_folder_name = text_processing.sanitize_filename(os.path.basename(current_game_path))
        return game_folder_name or "UntitledGame"

    def _get_translated_dir(self, game_path_override=None):
        """获取当前游戏翻译文件存放目录的完整路径。"""
        subfolder = self._get_work_subfolder(game_path_override)
        if not subfolder: return None
        return os.path.join(self.works_dir, subfolder, "translated")

    def _get_fallback_csv_path(self, game_path_override=None):
        """获取当前游戏 fallback_corrections.csv 的完整路径。"""
        translated_dir = self._get_translated_dir(game_path_override)
        if not translated_dir: return None
        return os.path.join(translated_dir, "fallback_corrections.csv")

    def _get_translated_json_path(self, game_path_override=None):
        """获取当前游戏 translation_translated.json 的完整路径。"""
        translated_dir = self._get_translated_dir(game_path_override)
        if not translated_dir: return None
        return os.path.join(translated_dir, "translation_translated.json")

    def get_tools_context_path(self, relative_path):
        """Resolve a tool input beneath the current Work directory."""
        subfolder = self._get_work_subfolder()
        if not subfolder or not relative_path:
            return ""
        return os.path.join(self.works_dir, subfolder, *Path(relative_path).parts)

    def _find_translated_json_files(self, game_path_override=None):
        """查找当前游戏已翻译的 JSON 文件列表。"""
        translated_dir = self._get_translated_dir(game_path_override)
        if not translated_dir or not os.path.isdir(translated_dir):
            return []
        try:
            return [
                os.path.join(translated_dir, f)
                for f in os.listdir(translated_dir)
                if f.lower().endswith('.json')
            ]
        except OSError as e:
            log.error(f"无法读取翻译目录 {translated_dir}: {e}")
            return []

    def _check_game_path_set(self, path_to_check=None):
        """检查游戏路径是否已设置，如果未设置则显示错误。"""
        current_path = path_to_check if path_to_check is not None else self.get_game_path()
        if not current_path:
            self.log_message("请先选择有效的游戏目录。", "error")
            messagebox.showerror("错误", "请先选择一个有效的游戏目录。", parent=self.root)
            return False
        return True

    def _run_task_in_thread(self, task_func, args, kwargs, task_name="后台任务", mode='pro', project=None):
        """在后台线程中运行给定的任务函数。"""
        self.set_processing_state(True)
        self.update_status(f"正在执行: {task_name}...")
        self._task_stop = threading.Event()
        task_message_proxy = TaskMessageProxy(self.message_queue, self._task_stop, self.error_reports, task_name)
        task_message_proxy.report_project = dict(project or {})
        tracked_args = self._replace_message_queue_arg(args, task_message_proxy)
        kwargs = {key: task_message_proxy if value is self.message_queue else value
                  for key, value in kwargs.items()}

        # 从 kwargs 中提取 task_id_for_callback，以便在异常时使用
        # 实际的 task_id 会通过 kwargs 传递给 task_func
        task_id_from_kwargs_for_exception_handling = kwargs.get('task_id_for_callback')

        def wrapper():
            task_start_time = time.time()
            task_succeeded = False
            try:
                with exclusive_work(args[0], self.works_dir):
                    if not self._task_stop.is_set():
                        # 参数也在锁内读取，避免等待任务启动时另一实例已完成转码。
                        target_encoding = None
                        detected = detect_game_engine(args[0])
                        if "source_encoding" in kwargs and detected and detected.engine == "rm200x":
                            profile = self.get_output_profile(args[0])
                            if not profile["recorded"]:
                                raise ValueError("当前游戏路径尚未完成编码登记")
                            source_encoding = profile["source_encoding"]
                            if task_name in ("initialize", "easy_flow"):
                                # 同一路径可能已重新解压原版，步骤 0 以当前游戏数据为准。
                                source_encoding = easyrpg.detect_game_encoding(args[0])
                                if source_encoding != profile["source_encoding"]:
                                    output_mode.record_game_encoding_locked(args[0], self.works_dir, source_encoding)
                            kwargs["source_encoding"] = source_encoding
                            task_message_proxy.report_project.update(sourceEncoding=source_encoding,
                                                                     targetEncoding=profile["target_encoding"])
                            if "target_encoding" in kwargs:
                                target_encoding = kwargs["target_encoding"] = profile["target_encoding"]
                            if "output_mode" in kwargs:
                                kwargs["output_mode"] = profile["mode"]
                        task_result = task_func(*tracked_args, **kwargs)
                        if task_result and not task_message_proxy.has_problem and target_encoding is not None:
                            detected = detect_game_engine(args[0])
                            if detected and detected.engine == "rm200x":
                                output_mode.record_game_encoding_locked(args[0], self.works_dir, target_encoding)
                        task_succeeded = bool(task_result)
                # 注意：任务成功完成的消息由任务自身通过队列发送 ("success", ...)
            except WorkBusyError as e:
                task_message_proxy.has_problem = True
                if task_name in ("supplement", "translate_selected"):
                    self.message_queue.put(("progress_fault", (args[0], "busy")))
                self.message_queue.put(("error", str(e)))
                self.message_queue.put(("status", "作品任务未启动"))
                if task_id_from_kwargs_for_exception_handling:
                    self.message_queue.put(("done", (task_id_from_kwargs_for_exception_handling, (False, str(e)))))
            except Exception as e:
                task_message_proxy.has_problem = True
                if self.error_reports:
                    self.error_reports.exception("task-exception", task_name, e)
                # 捕获任务函数本身抛出的未处理异常（理论上不应发生）
                log.exception(f"任务 '{task_name}' 执行期间发生未捕获的严重错误。")
                # 发送错误消息到队列
                self.message_queue.put(("error", f"任务 '{task_name}' 失败: {traceback.format_exc()}")) # 发送完整 traceback
                self.message_queue.put(("status", f"{task_name} 执行失败"))
                # --- 如果任务因异常而终止，并且它有关联的回调ID，则尝试通知编辑器 ---
                if task_id_from_kwargs_for_exception_handling:
                    error_message_for_callback = f"任务 '{task_name}' 执行时发生意外错误: {e}"
                    self.message_queue.put(("done", (task_id_from_kwargs_for_exception_handling, (False, error_message_for_callback))))
            finally:
                elapsed = time.time() - task_start_time
                log.info(f"任务 '{task_name}' (ID: {task_id_from_kwargs_for_exception_handling if task_id_from_kwargs_for_exception_handling else 'N/A'}) 线程执行完毕，耗时: {elapsed:.2f} 秒。")
                # All Tk calls run on the main thread, after the work lock is released.
                self.message_queue.put(("task_finished", (
                    task_name, mode, task_succeeded, task_message_proxy.has_problem, args[0], task_message_proxy.picture_warnings,
                )))

        # 启动线程
        self.current_task_thread = threading.Thread(target=wrapper, daemon=True)
        self.current_task_thread.start()

    def _finish_task(self, task_name, mode, task_succeeded, has_problem, game_path, picture_warnings):
        # A queued completion can arrive just before the worker returns.
        if self.current_task_thread and self.current_task_thread.is_alive():
            self.root.after(10, lambda: self._finish_task(task_name, mode, task_succeeded, has_problem, game_path, picture_warnings))
            return
        self.current_task_thread = None
        if self._closing:
            return
        if task_name == 'apply_wolf_fonts' and hasattr(self.main_window, "font_panel"):
            self.main_window.font_panel.finish_apply()
        self.set_processing_state(False)
        if task_name in ("initialize", "easy_flow") or (task_name == "import" and task_succeeded):
            path = self.get_game_path()
            self.main_window.output_mode_panel.refresh(path, detect_game_engine(path) if path else None, show_intro=False)
        auto_import_pending = task_name == 'release_json' and task_succeeded and self._should_auto_import_after_release()
        if self._should_emit_completion_notification(task_name, mode, task_succeeded) and not auto_import_pending:
            self.root.after(50, lambda: self._maybe_send_completion_notification(has_problem))
        if auto_import_pending:
            self.root.after(100, lambda: self._auto_import_after_release(game_path, mode))
        if task_succeeded and task_name in ("initialize", "export", "import", "easy_flow"):
            self.main_window.progress_panel.picture_focus = (game_path, picture_warnings[0][0]) if picture_warnings else None
        if task_succeeded and picture_warnings:
            if not has_problem:
                self.update_status(f"导入完成，{len(picture_warnings)}处图片文字待修正")
            summary = f"本次导入有{len(picture_warnings)}处图片文字因排版或缺字未能写入。"
            self.log_message(f"{summary}请到「翻译进度 → 图片翻译」修改后重新导入。", "warning")

    def _replace_message_queue_arg(self, args, replacement_queue):
        """Replace the task's message queue argument with a tracking proxy."""
        return [
            replacement_queue if arg is self.message_queue else arg
            for arg in args
        ]

    def _is_continuous_task(self, task_name, mode):
        if task_name == 'easy_flow':
            return mode == 'easy'
        return mode == 'pro' and task_name in CONTINUOUS_TASK_NAMES

    def _should_emit_completion_notification(self, task_name, mode, task_succeeded):
        """判断某个任务结束后是否应考虑发送完成提醒。"""
        if not self._is_continuous_task(task_name, mode):
            return False
        if task_name == 'release_json' and task_succeeded and self._should_auto_import_after_release():
            return False
        return True

    def _app_window_is_active(self):
        try:
            if platform.system() == "Windows":
                return self._windows_app_window_is_foreground()
            return self.root.focus_displayof() is not None
        except Exception:
            log.debug("检查窗口活跃状态失败，按活跃处理。", exc_info=True)
            return True

    def _windows_app_window_is_foreground(self):
        import ctypes
        from ctypes import wintypes

        user32 = ctypes.windll.user32
        foreground_window = user32.GetForegroundWindow()
        if not foreground_window:
            return False

        user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
        user32.GetWindowThreadProcessId.restype = wintypes.DWORD
        foreground_pid = wintypes.DWORD()
        user32.GetWindowThreadProcessId(foreground_window, ctypes.byref(foreground_pid))
        if foreground_pid.value in (os.getpid(), getattr(self.main_window, "desktop_pid", None)):
            return True

        try:
            if self.root.focus_displayof() is not None:
                return True
            root_window = self.root.winfo_id()
        except tk.TclError:
            return True

        # Tk may expose a child HWND via winfo_id(); compare top-level ancestors too.
        ga_root = 2
        user32.GetAncestor.argtypes = [wintypes.HWND, wintypes.UINT]
        user32.GetAncestor.restype = wintypes.HWND
        user32.IsChild.argtypes = [wintypes.HWND, wintypes.HWND]
        user32.IsChild.restype = wintypes.BOOL
        root_top = user32.GetAncestor(root_window, ga_root) or root_window
        foreground_top = user32.GetAncestor(foreground_window, ga_root) or foreground_window

        if foreground_window in (root_window, root_top):
            return True
        if foreground_top == root_top:
            return True
        return bool(user32.IsChild(root_top, foreground_window))

    def _maybe_send_completion_notification(self, problem=False):
        """Notify only when enabled and the app window is not active."""
        if not self.completion_notifications_enabled():
            log.debug("完成提醒未发送：配置未启用。")
            return
        if self._app_window_is_active():
            log.info("完成提醒未发送：应用窗口当前处于活跃状态。")
            return

        sent = windows_notifications.send_task_notification(problem=problem)
        if sent:
            log.info("完成提醒已发送：%s。", "当前任务出现问题" if problem else "当前任务已完成")
        else:
            log.warning("完成提醒未发送：Windows 任务中心提醒调用失败，请检查 winsdk/pywin32、通知权限或专注助手设置。")

    def _should_auto_import_after_release(self):
        """检查第六步完成后是否应自动执行第七步。"""
        pro_config = self.config.get('pro_mode_settings', {})
        return bool(pro_config.get('auto_import_after_release', False))

    def _auto_import_after_release(self, game_path, mode='pro'):
        """第六步释放成功后自动启动第七步导入。"""
        if self.is_processing:
            self.root.after(100, lambda gp=game_path, m=mode: self._auto_import_after_release(gp, m))
            return

        self.log_message("释放 JSON 完成，已启用自动导入，开始执行第 7 步。", "normal")
        self.start_task('import', mode=mode, game_path=game_path, task_payload="auto_import")

    def _process_messages(self):
        """处理来自后台任务的消息队列。"""
        try:
            while True: # 处理队列中的所有当前消息
                message = self.message_queue.get_nowait()
                msg_type, content = message

                task_id_from_done_signal = None
                callback_success = False
                callback_message = ""

                if msg_type == "task_finished":
                    self._finish_task(*content)
                    self.message_queue.task_done()
                    continue
                if msg_type == "done":
                    # 检查 content 是否是 (task_id, (success_bool, message_str)) 的格式
                    if isinstance(content, tuple) and len(content) == 2 and isinstance(content[0], str):
                        potential_task_id = content[0]
                        if isinstance(content[1], tuple) and len(content[1]) == 2 and isinstance(content[1][0], bool):
                            task_id_from_done_signal = potential_task_id
                            callback_success, callback_message = content[1]
                            log.info(f"收到带回调ID '{task_id_from_done_signal}' 的 'done' 信号。成功: {callback_success}, 消息: '{callback_message[:100]}...'")
                        else:
                            log.debug(f"收到普通 'done' 信号（content[0]是字符串但内容格式不符回调）: {content}")
                    else:
                        log.debug(f"收到普通 'done' 信号，内容: {content}")

                # 现在 task_id_from_done_signal 要么是 None，要么是从 "done" 消息中赋的值
                if task_id_from_done_signal and task_id_from_done_signal in self._editor_callbacks_registry:
                    editor_to_notify = self._editor_callbacks_registry.pop(task_id_from_done_signal, None)
                    if editor_to_notify and editor_to_notify.winfo_exists():
                        log.info(f"为任务 {task_id_from_done_signal} 执行编辑器回调。")
                        self.root.after(0, lambda w=editor_to_notify, s=callback_success, m=callback_message: w.handle_apply_base_dict_result(s, m))
                    elif editor_to_notify:
                        log.info(f"任务 {task_id_from_done_signal} 的编辑器回调被跳过，因为窗口已关闭。")
                    # 注意：如果 "done" 信号是用于回调的，我们可能不希望它再触发下面的通用 "done" 处理逻辑
                    # 所以，这里在处理完回调后，可以考虑跳过后续的 msg_type == "done" 判断
                    # 或者，确保回调的 "done" 信号不会再被后续的通用 "done" 处理。
                    # 当前的结构，如果 task_id_from_done_signal 被赋值了，后续的 elif msg_type == "done" 不会执行。

                elif msg_type == "log":
                    level, text = content
                    self.log_message(text, level)
                elif msg_type == "status" and not self._closing:
                    self.update_status(content)
                elif msg_type == "success":
                    self.log_message(content, "success") # 在日志中也显示成功信息
                    # 可以在这里加一个短暂的成功状态显示，然后恢复默认
                    # self.update_status(content)
                    # self.root.after(3000, lambda: self.update_status("就绪"))
                elif msg_type == "picture_overflow":
                    self.log_message(f"图片文字未写入：{content[1]}", "warning")
                elif msg_type == "picture_result":
                    path, count, exported = content
                    if path == self.get_game_path():
                        self.main_window.picture_result(count, exported)
                elif msg_type == "error":
                    self.log_message(content, "error")
                    # 可以在状态栏显示错误提示
                    # self.update_status("操作出错，详情请查看日志")
                elif msg_type == "progress_fault":
                    self.main_window.progress_panel.show_fault(*content)
                elif msg_type == "progress": # 特别为轻松模式
                    self.update_easy_mode_progress(content)
                elif msg_type == "easy_status": # 特别为轻松模式
                    self.update_easy_mode_status(content)
                elif msg_type == "font_revision_applied":
                    if hasattr(self.main_window, "font_panel"):
                        self.main_window.font_panel.refresh()
                elif msg_type == "wolf_translation_imported":
                    if hasattr(self.main_window, "font_panel"):
                        panel = self.main_window.font_panel
                        if os.path.normcase(panel.game_path) == os.path.normcase(os.path.abspath(content)):
                            panel.refresh()
                elif msg_type == "wolf_initialized":
                    if hasattr(self.main_window, "refresh_game_context"):
                        self.main_window.refresh_game_context()
                elif msg_type == "done":
                    # 任务完成信号，由任务内部发送
                    # App 层主要用它来判断是否可以启动新任务
                    # self.set_processing_state(False) # 移到线程 wrapper 的 finally 中处理
                    self.log_message("后台任务处理完成。", "normal")
                    # 如果是轻松模式结束，可以显示最终状态
                    current_mode = self.main_window.get_current_mode()
                    if current_mode == 'easy' and not self.is_processing: # 确保是 easy 模式且真的结束了
                        # 检查最后的状态是否包含错误
                        last_status = self.main_window.get_status() # MainWindow 需要提供方法获取当前状态
                        if "失败" in last_status or "中止" in last_status or "错误" in last_status:
                             self.update_easy_mode_status("轻松模式执行完毕（有错误）。")
                        else:
                             self.update_easy_mode_status("轻松模式执行成功！")

                self.message_queue.task_done() # 标记消息处理完成

        except queue.Empty:
            # 队列为空，是正常情况
            pass
        except Exception as e:
            # 处理消息循环本身发生的错误
            log.exception(f"处理消息队列时出错: {e}")
        finally:
            # 无论如何，100ms 后再次检查队列
            if not self._closed:
                self.root.after(100, self._process_messages)

    def start_task_for_editor_callback(self, task_name, game_path, editor_instance):
        """
        启动一个后台任务，并在任务完成后通过回调通知指定的编辑器实例。
        """
        if self.is_processing:
            if editor_instance and editor_instance.winfo_exists():
                messagebox.showwarning("操作繁忙", "请等待当前操作完成后再试。", parent=editor_instance)
                # 直接调用编辑器的回调，告知操作未执行
                editor_instance.handle_apply_base_dict_result(False, "另一个任务正在运行，操作未执行。")
            else:
                messagebox.showwarning("操作繁忙", "请等待当前操作完成后再试。", parent=self.root)
            return

        # 为这个任务和编辑器实例的组合生成一个唯一的ID
        # 使用时间戳确保ID的唯一性，以防编辑器快速关闭再打开
        unique_task_id_for_callback = f"{task_name}_{id(editor_instance)}_{time.time_ns()}"

        # 注册回调：存储 task_id 和 editor_instance 的映射
        self._editor_callbacks_registry[unique_task_id_for_callback] = editor_instance
        log.info(f"已为任务 '{task_name}' (编辑器: {id(editor_instance)}) 注册回调, ID: {unique_task_id_for_callback}")

        # 调用通用的 start_task 方法，并传递这个 unique_id
        self.start_task(
            task_name=task_name,
            game_path=game_path, # 确保 game_path 被使用
            task_id_for_callback=unique_task_id_for_callback # 传递生成的唯一ID
        )

    def _start_game(self, game_path_to_start=None):
        """启动游戏。"""
        current_game_path = game_path_to_start if game_path_to_start is not None else self.get_game_path()
        if not self._check_game_path_set(current_game_path): return

        player_exe = os.path.join(current_game_path, "Player.exe") # EasyRPG Player
        rpg_rt_exe = os.path.join(current_game_path, "RPG_RT.exe") # 原版
        vxace_exe = os.path.join(current_game_path, "Game.exe") # VX Ace / MV / MZ

        exe_to_run = None
        detected = detect_game_engine(current_game_path)
        profile = self.get_output_profile(current_game_path) if detected and detected.engine == "rm200x" else None
        current_encoding = None
        if profile:
            try:
                current_encoding = easyrpg.resolve_game_encoding(current_game_path, profile["source_encoding"])
            except (easyrpg.EncodingDetectionError, OSError, UnicodeError) as error:
                log.exception("启动前读取游戏数据编码失败")
                messagebox.showerror("启动失败", f"无法确定当前游戏数据编码：\n{error}", parent=self.root)
                return
        requires_utf8_player = current_encoding == "65001"
        if requires_utf8_player:
            exe_to_run = player_exe if os.path.isfile(player_exe) else easyrpg.EASYRPG_PLAYER_PATH
            if not os.path.isfile(exe_to_run):
                messagebox.showerror("需要兼容播放器", "当前游戏数据为 UTF-8，需要 EasyRPG 或支持 UTF-8 的专用 RPG_RT。请先执行初始化，或自行用专用 RPG_RT 运行。", parent=self.root)
                return
        elif os.path.exists(player_exe):
            exe_to_run = player_exe
        elif os.path.exists(vxace_exe):
            exe_to_run = vxace_exe
        elif os.path.exists(rpg_rt_exe):
            exe_to_run = rpg_rt_exe
        else:
            messagebox.showerror("启动失败", "未在游戏目录中找到 Player.exe、Game.exe 或 RPG_RT.exe。", parent=self.root)
            self.log_message("无法启动游戏：未找到 Player.exe、Game.exe 或 RPG_RT.exe。", "error")
            return

        self.log_message(f"尝试启动游戏: {exe_to_run}")
        try:
            # 使用 subprocess.Popen 在后台启动，设置工作目录为游戏目录
            subprocess.Popen([exe_to_run], cwd=current_game_path)
            self.log_message("游戏已启动（在单独进程中）。", "success")
        except Exception as e:
            log.exception(f"启动游戏失败: {e}")
            messagebox.showerror("启动失败", f"启动游戏时发生错误：\n{e}", parent=self.root)
            self.log_message(f"启动游戏失败: {e}", "error")

    def _open_dict_editor(self, game_path_to_edit=None):
        """打开世界观字典编辑器。"""

        current_game_path = game_path_to_edit if game_path_to_edit is not None else self.get_game_path()
        if not self._check_game_path_set(current_game_path): return

        try:
            DictEditorWindow(
                parent=self.root,
                app_controller=self,
                works_dir=self.works_dir,
                game_path=current_game_path, # <--- 使用 current_game_path
                is_base_dict=False # 明确这是编辑游戏特定字典
            )
            self.log_message("世界观字典编辑器已打开。", "normal")
        except Exception as e:
            log.exception("打开字典编辑器时出错。")
            messagebox.showerror("错误", f"无法打开字典编辑器:\n{e}", parent=self.root)
            self.log_message(f"打开字典编辑器失败: {e}", "error")

    def open_base_dict_editor(self, parent_for_editor=None): # 添加可选参数
        """打开基础字典编辑器。"""
        try:
            # 如果没有显式传递父窗口，则使用主窗口
            actual_parent = parent_for_editor if parent_for_editor else self.root

            editor = DictEditorWindow(
                parent=actual_parent, # 使用实际的父窗口
                app_controller=self,
                works_dir=self.works_dir,
                game_path=None,
                is_base_dict=True
            )
            self.log_message("基础字典编辑器已打开。", "normal")
            return editor # 返回创建的窗口实例
        except Exception as e:
            log.exception("打开基础字典编辑器时出错。")
            messagebox.showerror("错误", f"无法打开基础字典编辑器:\n{e}", parent=actual_parent) # 使用 actual_parent
            self.log_message(f"打开基础字典编辑器失败: {e}", "error")
            return None # 打开失败返回 None

    def _open_gemini_config(self):
        """打开 Gemini 配置窗口。"""
        from ui.config_dialogs import WorldDictConfigWindow # 导入配置窗口类
        WorldDictConfigWindow(self.root, self, self.config['world_dict_config'])

    def _open_deepseek_config(self):
        """打开 DeepSeek 配置窗口。"""
        from ui.config_dialogs import TranslateConfigWindow # 导入配置窗口类
        TranslateConfigWindow(self.root, self, self.config['translate_config'])

    def _open_rtp_selection(self):
        """打开 RTP 选择窗口。"""
        from ui.rtp_dialog import RTPSelectionWindow # 导入 RTP 选择窗口类
        # RTP 配置现在存在 config['pro_mode_settings']['rtp_options'] 中
        pro_settings = self.config.setdefault('pro_mode_settings', {})
        rtp_options = pro_settings.setdefault('rtp_options', {'2000': True, '2000en': False, '2003': False, '2003steam': False, '2003zh_tw': False})
        # 传递配置给窗口，窗口修改后直接更新这个字典
        RTPSelectionWindow(self.root, self, rtp_options)
        # 更新专业模式面板上的按钮文本 (需要 MainWindow 提供方法)
        self.main_window.update_rtp_button_text()


    def _on_close(self):
        """应用程序关闭时的处理。"""
        if self._closing or self.update_controller.updating:
            return
        log.info("应用程序正在关闭...")
        if self.is_processing or self.current_task_thread is not None:
            if not messagebox.askyesno("确认退出", "有后台任务正在运行，确定停止任务并退出吗？", parent=self.root):
                return
            log.info("用户请求停止任务，等待在途请求和结果保存后退出。")
        else:
            self.save_config()
        self._closing = True
        self._task_stop.set()
        self.set_processing_state(True)
        self.update_status("正在停止并保存…")
        self._finish_close()

    def _finish_close(self):
        if self.current_task_thread and self.current_task_thread.is_alive():
            self.root.after(100, self._finish_close)
            return
        self.current_task_thread = None
        if hasattr(self.main_window, "font_panel"):
            self.main_window.font_panel.close()
        self.update_controller.close()
        if self.error_reports:
            self.error_reports.close()
        self.thread_pool.shutdown(wait=True)
        self._closed = True
        self.root.destroy()
