from functools import lru_cache
import queue
import threading
import tkinter as tk
from collections import defaultdict
from tkinter import ttk

from .virtual_list import FrameUpdate, viewport
from core.tasks.supplement import TYPES
from core.tasks.translation_progress import ProgressProject
from core.tasks.picture_session import PictureSession


def search_box(parent, hint, changed):
    value = tk.StringVar(parent)
    placeholder = tk.StringVar(parent, value=hint)
    ttk.Style(parent).configure("SearchHint.TEntry", foreground="#777777")
    entry = ttk.Entry(parent, textvariable=placeholder, style="SearchHint.TEntry")

    def update(*_):
        show_hint = not value.get() and entry.focus_get() != entry
        display = placeholder if show_hint else value
        if str(entry.cget("textvariable")) != str(display):
            entry.configure(textvariable=display, style="SearchHint.TEntry" if show_hint else "TEntry")

    entry.bind("<FocusIn>", update)
    entry.bind("<FocusOut>", update)
    value.trace_add("write", lambda *_: (update(), changed()))
    return entry, value


def bind_tooltip(button, text):
    tooltip = None

    def show(_event):
        nonlocal tooltip
        if tooltip is None:
            tooltip = tk.Toplevel(button)
            tooltip.overrideredirect(True)
            ttk.Label(tooltip, text=text, padding=(5, 2), relief="solid", borderwidth=1).pack()
            tooltip.geometry(f"+{button.winfo_rootx()}+{button.winfo_rooty() + button.winfo_height() + 2}")

    def hide(_event):
        nonlocal tooltip
        if tooltip is not None:
            tooltip.destroy()
            tooltip = None

    button.bind("<Enter>", show)
    for event in ("<Leave>", "<ButtonPress>", "<Unmap>"):
        button.bind(event, hide)


class TranslationProgress(ttk.Frame):
    row_height = 29

    def __init__(self, parent, app):
        super().__init__(parent, padding=6, takefocus=True)
        self.app = app
        self.enabled = True
        self.project = self.editor = None
        self.picture_focus = None
        self.picture_editor = None
        self.picture_requested = False
        self.path = ""
        self.session = PictureSession()
        self.generation = 0
        self.loading = None
        self.selected, self.drafts = set(), {}
        self.visible, self.stats, self.index = [], {}, {}
        self.focus_index = 0
        self.fault = ""
        self.last_request = None
        self.columnconfigure(0, weight=1)
        self.rowconfigure(2, weight=1)
        bar = ttk.Frame(self)
        bar.grid(row=0, column=0, sticky="ew", pady=(0, 5))
        bar.columnconfigure(0, weight=1)
        self.fault_bar = ttk.Frame(self)
        self.fault_label = ttk.Label(self.fault_bar)
        self.fault_label.pack(side="left")
        self.recover = ttk.Button(self.fault_bar, command=self.resume)
        self.recover.pack(side="right")
        self.configure_api = ttk.Button(self.fault_bar, text="接口设置",
                                        command=lambda: self.app.start_task("configure_deepseek"))
        entry, self.query = search_box(bar, "查找文件、地图名、原文或译文……", self.filter)
        entry.grid(row=0, column=0, sticky="nsew")
        self.extract = ttk.Button(bar, text="补充提取…", padding=(5, 0), command=self.choose_types)
        self.extract.grid(row=0, column=1, padx=5, sticky="ns")
        self.submit = ttk.Button(bar, text="提交翻译", padding=(5, 0), command=self.submit_files)
        self.submit.grid(row=0, column=2, sticky="ns")
        self.pictures = ttk.Button(bar, text="图片翻译", padding=(5,0), command=self.open_pictures)
        self.pictures.grid(row=0,column=3,padx=(5,0),sticky="ns")
        bind_tooltip(self.extract, "补充未导出的文本")
        bind_tooltip(self.submit, "将选中的条目提交翻译")
        bind_tooltip(self.pictures, "翻译由文本构成的图片")
        header = ttk.Frame(self, height=26)
        header.grid(row=1, column=0, sticky="ew")
        self.all_var = tk.IntVar(self)
        self.all = ttk.Checkbutton(header, variable=self.all_var, command=self.toggle_all)
        self.all.place(x=5, rely=.5, anchor="w")
        for fraction, pos, label in [(0, 32, "源文件"), (.31, 0, "内容"), (.58, 0, "状态"),
                                     (.72, 0, "翻译进度（已完成 / 总数）")]:
            ttk.Label(header, text=label).place(relx=fraction, x=pos, rely=.5, anchor="w")
        self.table = tk.Canvas(self, background="white", highlightthickness=1, highlightbackground="#aaa",
                               height=170, width=300, takefocus=True, yscrollincrement=self.row_height)
        self.table.grid(row=2, column=0, sticky="nsew")
        scroll = ttk.Scrollbar(self, command=self.table.yview)
        scroll.grid(row=2, column=1, sticky="ns")
        self.drawn = {}
        self.clip = lru_cache(maxsize=4096)(self.clip_text)
        self.redraw = FrameUpdate(self.table, self.draw)
        self.redraw.connect(scroll)
        self.table.bind("<FocusIn>", self.redraw.request)
        self.table.bind("<FocusOut>", self.redraw.request)
        self.table.bind("<<ThemeChanged>>", self.invalidate_font)
        self.table.bind("<MouseWheel>", lambda e: self.table.yview_scroll(-int(e.delta / 120), "units"))
        self.table.bind("<Button-1>", self.click)
        self.table.bind("<Double-Button-1>", self.double_click)
        self.table.bind("<space>", lambda _: self.toggle(self.focus_index))
        self.table.bind("<Return>", lambda _: self.open_file(self.focus_index))
        for event, step in [("<Up>", -1), ("<Down>", 1)]:
            self.table.bind(event, lambda _, d=step: self.move(d))
        foot = ttk.Frame(self)
        foot.grid(row=3, column=0, columnspan=2, sticky="ew", pady=(4, 0))
        self.count = ttk.Label(foot)
        self.count.pack(side="left")
        ttk.Label(foot, text="双击以手动编辑").pack(side="right")
        self.filter()

    def refresh(self):
        path = self.app.get_game_path()
        files_only = self.master.select() != str(self)
        request = (path, files_only)
        if path and self.enabled and self.loading == request:
            return
        self.generation += 1
        self.loading = None
        generation = self.generation
        if path != self.path:
            self.path = path
            self.session = PictureSession()
            self.last_request = None
            self.show_fault(path, "")
            self.selected.clear()
            self.drafts.clear()
            self.project = None
            self.recount()
        if not path or not self.enabled:
            return
        self.loading = request
        loaded = queue.SimpleQueue()
        session = self.session
        language = self.app.config.get("translate_config", {}).get("source_language", "日语")

        def worker():
            try:
                encoding = None if files_only else self.app.get_output_profile(path)["source_encoding"]
                project = ProgressProject(path, self.app.works_dir, encoding, files_only=files_only,
                                          source_language=language, picture_session=session)
            except Exception as error:
                loaded.put(error)
                return
            loaded.put(project)
            if files_only and project.has_pictures:
                # Import while the native index is loading, before the first click.
                from importlib import import_module

                import_module(".picture_translation", __package__)

        def ready():
            if generation != self.generation or self.app.get_game_path() != path:
                return
            if loaded.empty():
                self.after(20, ready)
                return
            self.loading = None
            result = loaded.get()
            readable = isinstance(result, ProgressProject) and (result.readable or result.has_pictures)
            self.app.main_window.set_progress_tab_visible(readable)
            if not readable:
                self.project = None
                if isinstance(result, Exception) and not files_only:
                    self.app.log_message(str(result), "error")
            elif files_only:
                return
            else:
                self.project = result
                if result.busy:
                    self.show_fault(path, "busy")
                elif self.fault == "busy":
                    self.show_fault(path, "")
                if getattr(result, "scan_error", ""):
                    self.app.log_message(result.scan_error, "warning")
            self.recount()
            if self.picture_requested and not files_only:
                self.picture_requested = False
                self.open_pictures(result=True)
            if self.editor and self.editor.winfo_exists():
                self.editor.refresh()

        threading.Thread(target=worker, daemon=True).start()
        self.after(10, ready)

    def recount(self):
        self.stats, self.index, self.pairs = {}, {}, {}
        self.pending_import = set()
        p = self.project
        if p and p.progress:
            self.pairs = p.groups
            for name, done, issues, total, available, pending in p.progress.summary(set(self.drafts)):
                self.stats[name] = done, issues, total, available
                if pending:
                    self.pending_import.add(name)
        elif p:
            self._count_python(p)
        self.selected.intersection_update(k for k, (d, _, n, _) in self.stats.items() if d < n)
        self.filter()

    def _count_python(self, p):
        for name, pairs in p.groups.items():
            if not pairs:
                continue
            self.pairs[name] = pairs
            states = [p.state(pair) for pair in pairs]
            if "pending" in states and "new" not in states:
                self.pending_import.add(name)
            self.stats[name] = (states.count("done"), states.count("issue"), len(pairs),
                                any(state == "new" and p.owner(pair) not in self.drafts for state, pair in zip(states, pairs)))

    def filter(self):
        query = self.query.get().strip().casefold()
        p = self.project
        if not query:
            self.visible = sorted(self.stats)
        elif p and p.progress:
            self.visible = sorted(p.progress.search(query))
        else:
            for name, pairs in self.pairs.items():
                if name not in self.index:
                    self.index[name] = "\n".join([name, p.labels[name], *(
                        f"{f}\n{p.original((f,k))}\n{p.translation((f,k))}" for f, k in pairs)]).casefold()
            self.visible = sorted(k for k in self.stats if query in self.index[k])
        self.focus_index = min(self.focus_index, max(0, len(self.visible) - 1))
        self.table.configure(scrollregion=(0, 0, 0, len(self.visible) * self.row_height))
        self.controls()

    def controls(self):
        eligible = {k for k in self.visible if self.stats[k][0] < self.stats[k][2]}
        chosen = eligible & self.selected
        count = f"已选 {len(chosen)} 个文件"
        self.count.configure(text=count)
        self.all_var.set(int(bool(eligible and eligible == chosen)))
        self.all.state(["alternate" if chosen and chosen != eligible else "!alternate",
                        "!disabled" if eligible and self.enabled else "disabled"])
        self.submit.state(["!disabled" if self.enabled and not self.fault and any(self.stats[k][3] for k in chosen)
                           else "disabled"])
        self.extract.state(["!disabled" if self.enabled and self.fault != "busy" and self.project
                            and self.project.missing else "disabled"])
        self.pictures.state(["!disabled" if self.enabled and self.project and self.project.has_pictures else "disabled"])
        self.recover.state(["!disabled" if self.enabled else "disabled"])
        self.draw()

    def invalidate_font(self, event):
        self.clip.cache_clear()
        for i, (_, items) in self.drawn.items():
            self.drawn[i] = None, items
        self.redraw.request()

    def clip_text(self, font, value, width):
        def fits(text):
            return self.tk.call("font", "measure", font, text) <= width

        if fits(value):
            return value
        if not fits("…"):
            return ""
        lo, hi = 0, len(value)
        while lo + 1 < hi:
            mid = (lo + hi) // 2
            if fits(value[:mid] + "…"):
                lo = mid
            else:
                hi = mid
        return value[:lo] + "…"

    def draw(self):
        c = self.table
        h, w = self.row_height, c.winfo_width()
        top, bottom = viewport(c)
        indices = range(int(top // h), min(len(self.visible), int(bottom // h) + 1))
        spare = []
        for i in list(self.drawn):
            if i not in indices:
                spare.append(self.drawn.pop(i)[1])
        font = str(self.tk.call("ttk::style", "lookup", "TLabel", "-font") or "TkDefaultFont")
        focused = c.focus_get() == c
        for i in indices:
            name = self.visible[i]
            done, issues, total, _ = self.stats[name]
            checked = name in self.selected
            border = checked or (i == self.focus_index and focused)
            status = ("需修正" if issues else "已完成" if done == total else
                      "待导入" if name in self.pending_import else "待翻译")
            label = self.project.labels[name]
            signature = (w, font, name, label, done, total, checked, border, status)
            previous, items = self.drawn.get(i, (None, None))
            if previous == signature:
                continue
            if items is None:
                if spare:
                    items = spare.pop()
                else:
                    items = [c.create_rectangle(0, 0, 0, 0, outline="") for _ in range(4)]
                    items.append(c.create_line(0, 0, 0, 0, width=2, fill="#365a77"))
                    items.extend(c.create_text(0, 0, anchor="w") for _ in range(4))
            self.drawn[i] = signature, items
            bg, bar, outline, check, mark, *texts = items
            y, mid = i * h + 1, (i + .5) * h
            c.coords(bg, 1, y, w, y+h-1)
            c.itemconfigure(bg, fill="#eff5fc" if checked else "white")
            c.coords(bar, 1, y, w*done/total, y+h-1)
            c.itemconfigure(bar, fill=("#d5ebdb" if checked else "#e2f1e5") if done else "")
            c.coords(outline, 1, y, w-1, y+h-1)
            c.itemconfigure(outline, outline="#8baec5" if border else "")
            c.coords(check, 7, mid-6, 19, mid+6)
            c.itemconfigure(check, fill="#eee" if done == total else "white",
                            outline="#ccc" if done == total else "#777")
            points = (9, mid, 17, mid) if done else (9, mid, 12, mid+3, 18, mid-4)
            c.coords(mark, *points)
            c.itemconfigure(mark, state="normal" if checked else "hidden")
            percent = 100 if done == total else min(99, round(100*done/total))
            columns = [(32, .31*w, name), (.31*w, .58*w, label), (.58*w, .72*w, status),
                       (.72*w, w, f"{done} / {total}   {percent}%")]
            for item, (x, end, value) in zip(texts, columns):
                c.coords(item, x, mid)
                c.itemconfigure(item, text=self.clip(font, value, int(end-x-4)), font=font)
        for items in spare:
            for item in items:
                c.delete(item)

    def toggle(self, index):
        if self.enabled and 0 <= index < len(self.visible):
            name = self.visible[index]
            if self.stats[name][0] != self.stats[name][2]:
                self.selected.symmetric_difference_update({name})
            self.controls()

    def click(self, event):
        self.table.focus_set()
        index = int(self.table.canvasy(event.y) // self.row_height)
        if 0 <= index < len(self.visible):
            self.focus_index = index
            self.before_click = self.selected.copy()
            self.toggle(index)

    def double_click(self, event):
        index = int(self.table.canvasy(event.y) // self.row_height)
        if 0 <= index < len(self.visible):
            self.selected = getattr(self, "before_click", self.selected)
            self.controls()
            self.open_file(index)
        return "break"

    def move(self, step):
        if self.visible:
            self.focus_index = max(0, min(self.focus_index+step, len(self.visible)-1))
            y = self.focus_index * self.row_height
            if not self.table.canvasy(0) <= y <= self.table.canvasy(self.table.winfo_height()-self.row_height):
                self.table.yview_scroll(step, "units")
            self.draw()
        return "break"

    def toggle_all(self):
        eligible = {k for k in self.visible if self.stats[k][0] < self.stats[k][2]}
        if eligible <= self.selected:
            self.selected.difference_update(eligible)
        else:
            self.selected.update(eligible)
        self.controls()

    def open_picture_result(self):
        self.picture_requested = True
        self.app.main_window.set_progress_tab_visible(True)
        self.master.select(self)
        self.refresh()

    def open_pictures(self, *, result=False):
        if not self.enabled or not self.project or not self.project.has_pictures:
            return
        if self.picture_editor and self.picture_editor.winfo_exists():
            self.picture_editor.lift()
            return
        from core.config import target_language_code
        from .picture_translation import PictureTranslationDialog
        focus = self.picture_focus[1] if self.picture_focus and self.picture_focus[0] == self.path else None
        self.picture_editor = PictureTranslationDialog(self, self.app.get_output_profile(self.path)["target_encoding"],
            target_language_code(self.app.config.get("translate_config", {})), focus, result=result)
        self.picture_focus = None

    def open_file(self, index):
        if self.editor and self.editor.winfo_exists():
            self.editor.lift()
            return
        if self.project and 0 <= index < len(self.visible):
            from .translation_pairs import TranslationPairs
            self.editor = TranslationPairs(self, self.visible[index])

    def submit_files(self):
        names = [k for k in self.visible if k in self.selected]
        if self.project.progress:
            pairs = (p for p in self.project.progress.new_pairs(names) if p not in self.drafts)
            self.translate(pairs, owners=True)
        else:
            pairs = (p for k in names for p in self.pairs[k]
                     if self.project.state(p) == "new" and self.project.owner(p) not in self.drafts)
            self.translate(pairs)

    def translate(self, pairs, retry=False, *, owners=False):
        selected = defaultdict(set)
        for pair in pairs:
            name, key = pair if owners else self.project.owner(pair)
            selected[name].add(key)
        if selected and self.enabled and not self.fault and self.path == self.app.get_game_path():
            self.last_request = (selected, retry)
            self.app.start_task("translate_selected", game_path=self.path,
                                task_payload=dict(selected_entries=dict(selected), retry=retry))

    def show_fault(self, path, kind):
        if path != self.path:
            return
        self.fault = kind
        if kind:
            label = {"authentication": "密钥或权限异常", "quota": "余额不足", "configuration": "接口配置异常",
                     "busy": "另一实例正在处理此作品", "transient": "连接失败或响应不完整",
                     "rate": "接口限流", "empty": "接口未返回有效译文"}.get(kind, "接口调用失败")
            self.fault_label.configure(text=f"任务暂停：{label}")
            self.recover.configure(text={"busy":"检查占用", "rate":"稍后续跑"}.get(kind, "检查并继续"))
            self.fault_bar.grid(row=4, column=0, columnspan=2, sticky="ew")
            if kind == "busy":
                self.configure_api.pack_forget()
            else:
                self.configure_api.pack(side="right")
        else:
            self.fault_bar.grid_remove()
        self.controls()

    def resume(self):
        self.show_fault(self.path, "")
        if self.last_request and self.project:
            selected, retry = self.last_request
            target = "issue" if retry else "new"
            self.translate(((name, key) for name, keys in selected.items() for key in keys
                            if key in self.project.source.get(name, {}) and (name, key) not in self.drafts
                            and self.project.state((name,key)) == target), retry)
        else:
            self.refresh()

    def choose_types(self):
        dialog = tk.Toplevel(self)
        dialog.title("补充提取")
        dialog.transient(self.winfo_toplevel())
        dialog.grab_set()
        box = ttk.LabelFrame(dialog, text="未提取的文本类型", padding=10)
        box.pack(fill="x", padx=10, pady=8)
        choices = {}
        for key, title in TYPES.items():
            if key in self.project.missing:
                count = sum(map(len, self.project.missing[key].values()))
                choices[key] = tk.BooleanVar(dialog)
                ttk.Checkbutton(box, text=f"{title}（{count}）", variable=choices[key],
                                command=lambda: confirm.state(["!disabled" if any(v.get() for v in choices.values())
                                                               else "disabled"])).pack(anchor="w")
        def apply():
            kinds = [k for k,v in choices.items() if v.get()]
            dialog.destroy()
            self.last_request = None
            self.app.start_task("supplement", game_path=self.path, task_payload=kinds)
        confirm = ttk.Button(dialog, text="补充提取", command=apply, state="disabled")
        confirm.pack(side="right", padx=8, pady=(0, 8))
        ttk.Button(dialog, text="取消", command=dialog.destroy).pack(side="right", pady=(0, 8))
