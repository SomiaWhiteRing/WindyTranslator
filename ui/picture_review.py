"""Optional, file-oriented tools within the existing picture translation window."""

import json
import re
import tkinter as tk
from collections import Counter, OrderedDict
from concurrent.futures import ThreadPoolExecutor
from copy import copy
from threading import Event
from tkinter import filedialog, messagebox, ttk

from PIL import Image, ImageTk

from core.engines import rm_picture_text as picture
from core.engines.picture.catalog import BLOCK_REASONS
from core.engines.picture.joining import UNKNOWN
from core.engines.picture.selection import bounds, reading
from core.tasks.picture_review import (
    SourceEdit,
    decide,
    preflight,
    source_bytes,
    status,
)
from core.tasks.picture_translation import PictureTranslations, preview_error
from core.tasks.translation_progress import ProgressProject

from .translation_progress import search_box
from .virtual_list import FrameUpdate

LABEL = {
    **BLOCK_REASONS, "mixed": "部分写入",
    "single-cell": "单个字符",
    "empty": "未识别到文字", "fields": "待翻译", "translated": "已填译文", "hint": "疑似文字", "reading": "核对原文",
    "decode": "读取失败", "invalid-grid": "分帧方式不一致", "grid-size": "图片无法等分",
    "runtime": "运行时字库", "external": "手动修图", "keep": "保留当前",
    "ignore": "非文字", "error": "导入问题",
}
PENDING = ("error", "mixed", "changed", "decode", "invalid-grid", "grid-size", "reading", "partial",
           "replaced", "external")
ACTIONS = {"write": "写入", "mixed": LABEL["mixed"], "restore": "恢复", "keep": "保留当前", "skip": "跳过", "none": "不改动"}
VIEWS = ("原图", "去字预览", "翻译预览", "游戏中的图片")


class PictureBrowser(ttk.Frame):
    """Shared thumbnail list, image viewer and actions for one selected file."""

    def __init__(self, dialog):
        super().__init__(dialog, padding=(7, 3, 7, 6))
        self.dialog = dialog
        self.data = dialog.model
        self.name = self.edit = self.photo = self.image = self.drag = self.box = None
        self.jobs = ThreadPoolExecutor(2)
        self.original = ""
        self.op = self.open_job = self.filter_job = self.thumb_job = None
        self.loaded = OrderedDict()
        self.plan = {}
        self.summary = ""
        self.zoom = 1
        self.origin = (0, 0)
        self.fields = {}
        self.rowconfigure(0, weight=1)
        self.columnconfigure(1, weight=1)
        self._browser()
        self._inspector()
        footer = ttk.Frame(self)
        footer.grid(row=1, column=0, columnspan=2, sticky="ew", pady=(6, 0))
        self.count = ttk.Label(footer)
        self.count.pack(side="left")
        self.notice = ttk.Label(footer, anchor="w", width=1)
        self.notice.pack(side="left", fill="x", expand=True, padx=7)
        ttk.Button(footer, text="关闭", width=7, command=dialog.close).pack(side="right")
        self.save_btn = ttk.Button(footer, text="保存校正", command=self.save)
        self.save_btn.pack(side="right", padx=5)
        self.next_btn = ttk.Button(footer, text="保存并下一张", command=lambda: self.save(advance=True))
        self.next_btn.pack(side="right")
        self.stop_event = Event()

    def _browser(self):
        left = ttk.Frame(self, width=315)
        left.grid(row=0, column=0, sticky="ns", padx=(0, 8))
        left.columnconfigure(0, weight=1)
        left.rowconfigure(2, weight=1)
        search, self.query = search_box(left, "搜索路径、原文或译文…", self.schedule_filter)
        search.grid(row=0, column=0, columnspan=2, sticky="ew")
        filters = ttk.Frame(left)
        filters.grid(row=1, column=0, columnspan=2, sticky="ew", pady=5)
        self.folder = ttk.Combobox(filters, state="readonly", width=14)
        self.folder.pack(side="left", fill="x", expand=True)
        self.kind = ttk.Combobox(filters, state="readonly", width=11)
        self.kind.pack(side="left", padx=(4, 0))
        for control in (self.folder, self.kind):
            control.bind("<<ComboboxSelected>>", lambda _: self.filter())
        ttk.Style(self).configure("Assets.Treeview", rowheight=43)
        self.files = tree = ttk.Treeview(left, style="Assets.Treeview", show="tree", selectmode="extended",
                                        columns=("state",), height=3)
        tree.column("#0", width=215, minwidth=100)
        tree.column("state", width=86, minwidth=60, anchor="e", stretch=False)
        tree.tag_configure("pending", foreground="#9c491c")
        scroll = self.file_bar = ttk.Scrollbar(left, command=tree.yview)
        self.thumb_update = FrameUpdate(tree, self.thumbnails)
        self.thumb_update.connect(scroll)
        tree.bind("<Map>", self.thumb_update.request)
        tree.grid(row=2, column=0, sticky="nsew")
        scroll.grid(row=2, column=1, sticky="ns")
        tree.bind("<<TreeviewSelect>>", self.browse)
        tree.bind("<Return>", lambda _: self.translate())
        tree.bind("<Double-1>", lambda _: self.translate())
        bottom = ttk.Frame(left)
        bottom.grid(row=3, column=0, columnspan=2, sticky="ew", pady=(5, 0))
        self.options(bottom)

    def _inspector(self):
        main = ttk.Frame(self)
        main.grid(row=0, column=1, sticky="nsew")
        main.columnconfigure(0, weight=1)
        main.rowconfigure(2, weight=1, minsize=96)
        self.head = ttk.Label(main, anchor="w", width=1)
        self.head.grid(row=0, column=0, sticky="ew", pady=(1, 5))
        self.view_bar = bar = ttk.Frame(main)
        bar.grid(row=1, column=0, sticky="ew", pady=(0, 4))
        self.view = tk.StringVar(self, VIEWS[0])
        for v in VIEWS:
            tab = ttk.Radiobutton(bar, text=v, style="Toolbutton", value=v, variable=self.view,
                                  command=self.preview)
            if v != VIEWS[2] or self.dialog.panel.project.readable:
                tab.pack(side="left")
        self.hide = tk.BooleanVar(self)
        self.hide_check = ttk.Checkbutton(bar, text="隐藏框", variable=self.hide, command=self.toggle_boxes)
        self.hide_check.pack(side="left", padx=7)
        self.scale_label = ttk.Button(bar, text="适合窗口", width=9, command=lambda: self.draw(fit=True, whole=True))
        self.scale_label.pack(side="right")
        canvas = self.canvas = tk.Canvas(main, height=130, width=180, background="#e4e7eb",
                                        borderwidth=0, highlightthickness=0, cursor="crosshair")
        canvas.grid(row=2, column=0, sticky="nsew")
        self.resize_preview = FrameUpdate(canvas, lambda: self.draw(fit=True))
        canvas.bind("<Configure>", lambda _: self.resize_preview.request() if self.image else None)
        canvas.bind("<MouseWheel>", self.wheel)
        canvas.bind("<Button-1>", self.start)
        canvas.bind("<B1-Motion>", self.move)
        canvas.bind("<ButtonRelease-1>", self.finish)
        canvas.bind("<Button-3>", lambda e: canvas.scan_mark(e.x, e.y))
        canvas.bind("<B3-Motion>", lambda e: canvas.scan_dragto(e.x, e.y, gain=1))
        self.detail = ttk.Label(main, width=1, anchor="w")
        self.detail.grid(row=3, column=0, pady=4, sticky="ew")
        self.build_editor(main)

    def issue_text(self, message):
        # The selected file is already visible. Keep its full name in logs and reports.
        for name in (self.name, self.data.file_names.get(self.name)):
            if name and message.startswith(name):
                message = message[len(name):].lstrip(" ：:")
                break
        # Saved import messages can still use the previous spacing.
        return re.sub(r"(?<=\d) +| +(?=[+-]?\d)|(?<=范围) +(?=\[)", "", message)

    def info(self, text="", error=False):
        self.notice.configure(text=text or self.summary, foreground="#9c291c" if error else "")

    def schedule_filter(self):
        if self.filter_job:
            self.after_cancel(self.filter_job)
        self.filter_job = self.after(140, self.filter)

    def clear_file(self):
        self.name = self.edit = self.image = self.box = None
        self.canvas.delete("all")
        self.head.configure(text="")
        self.detail.configure(text="")
        self.fields.clear()
        self.editor.grid_remove()
        self.info()

    def display_files(self, rows, preferred):
        tree = self.files
        tree.delete(*tree.get_children())
        self.clear_file()
        self.visible = [name for name, _, _ in rows]
        # Pass rows as list values, including filenames containing Tcl metacharacters.
        insert = ("tree rows", """
            foreach row $rows {
                lassign $row name title label image tags
                $tree insert {} end -id $name -text $title -values [list $label] -image $image -tags $tags
            }
        """)
        for start in range(0, len(rows), 256):
            batch = tuple((name, name.rsplit("/", 1)[-1], label, str(self.loaded.get(name, "")),
                           "pending" if warning else "") for name, label, warning in rows[start:start+256])
            tree.tk.call("apply", insert, str(tree), batch)
        self.thumb_update.request()
        self.count.configure(text=f"{len(self.visible)}张图片")
        if self.visible:
            name = preferred if preferred in self.visible else self.visible[0]
            tree.selection_set(name)
            tree.focus(name)
            tree.see(name)
        self.buttons_state()

    def thumbnails(self):
        if self.thumb_job or not self.winfo_ismapped() or not hasattr(self, "data"):
            return
        tree, data = self.files, self.data
        visible = dict.fromkeys(tree.identify_row(y) for y in range(1, tree.winfo_height(), 21))
        names = []
        for name in visible:
            if name in self.loaded:
                self.loaded.move_to_end(name)
            elif name and len(names) < 6:
                names.append(name)
        if not names:
            return
        self.thumb_limit = max(96, len(visible))

        def read():
            for name in names:
                try:
                    im = picture.load_image(source_bytes(data, name)).convert("RGBA")
                    im.thumbnail((64, 38), Image.Resampling.NEAREST)
                    yield name, im
                except (ValueError, OSError):
                    yield name, None

        self.thumb_job = self.jobs.submit(lambda: list(read()))
        self.after(30, self.finish_thumbnails)

    def finish_thumbnails(self):
        if not self.thumb_job.done():
            self.after(30, self.finish_thumbnails)
            return
        for name, image in self.thumb_job.result():
            photo = ImageTk.PhotoImage(image, master=self) if image else ""
            self.loaded[name] = photo
            if self.files.exists(name):
                self.files.item(name, image=photo)
        while len(self.loaded) > self.thumb_limit:
            name, _ = self.loaded.popitem(last=False)
            if self.files.exists(name):
                self.files.item(name, image="")
        self.thumb_job = None
        self.thumb_update.request()

    def preview(self, fit=False):
        if not self.name:
            return
        data, name, view, edit = self.data, self.name, self.view.get(), self.edit

        def read():
            if view == VIEWS[3]:
                path = picture.graphic_path(data.game, data.file_names.get(name, name))
                return picture.load_image(path.read_bytes()).convert("RGBA"), ""
            if view == VIEWS[1]:
                return (edit or SourceEdit(data, name)).cleared(), ""
            if view == VIEWS[2] and name in data.grouped:
                texts, fit, placements = data.inputs(name)
                if self.page == "check":
                    texts = {k: data.live.get(k, data.assets[k]["text"]) for k in texts}
                    fit = name in data.settings.get("fit_width", ())
                original, rendered, issues = data.preview(name, texts, fit, placements)
                return rendered or original, issues[0][-1] if issues and self.page != "check" else ""
            return picture.load_image(source_bytes(data, name)).convert("RGBA"), ""

        self.load_preview(read, name, fit)

    def load_preview(self, read, name, fit, *, prepared=None):
        if self.open_job and self.open_job is not prepared:
            self.open_job.cancel()
        future = self.open_job = prepared or self.jobs.submit(read)

        def ready():
            if future != self.open_job or self.name != name:
                return
            if not future.done():
                self.after(18, ready)
                return
            try:
                self.image, problem = self.preview_result(future.result())
            except (OSError, ValueError, RuntimeError) as exc:
                self.image = None
                problem = preview_error(exc)
            if problem:
                self.info(self.issue_text(problem), True)
            self.draw(fit)
        if future.done():
            ready()
        else:
            self.after(5, ready)

    def preview_result(self, result):
        return result

    def draw(self, fit=False, anchor=None, *, whole=False):
        c = self.canvas
        self.resize_preview.cancel()
        c.delete("all")
        if not self.image or c.winfo_width() <= 1 or c.winfo_height() <= 1:
            return
        w, h = self.image.size
        cw, ch = c.winfo_width(), c.winfo_height()
        if fit:
            scale = min((cw-20)/w, (ch-20)/h, 6)
            self.zoom = max(.05, int(scale) if scale >= 1 else scale)
            if not whole and self.zoom < 1 and self.fields:
                self.zoom = 1
        width, height = max(1, round(w*self.zoom)), max(1, round(h*self.zoom))
        self.origin = x, y = max(0, (cw-width)//2), max(0, (ch-height)//2)
        c.configure(scrollregion=(0, 0, max(width, cw), max(height, ch)))
        if anchor:
            px, py, dx, dy = anchor
            c.xview_moveto((px*self.zoom-dx)/width)
            c.yview_moveto((py*self.zoom-dy)/height)
        elif fit:
            c.xview_moveto(0)
            c.yview_moveto(0)
        self.scale_label.configure(text=f"{self.zoom:.0%}")
        self.photo = ImageTk.PhotoImage(self.image.resize((width, height), Image.Resampling.NEAREST), master=self)
        c.create_image(x, y, anchor="nw", image=self.photo)
        self.outline()
        if fit and not whole:
            self.center()

    def center(self):
        """Scroll a long strip to the selected field without shrinking the text away."""
        keys = self.selected()
        if not self.image or not keys:
            return
        x, y, r, b = self.fields[keys[0]][0]
        w, h = self.image.size
        canvas = self.canvas
        if w*self.zoom > canvas.winfo_width():
            canvas.xview_moveto(((x+r) - canvas.winfo_width()/self.zoom) / (2*w))
        if h*self.zoom > canvas.winfo_height():
            canvas.yview_moveto(((y+b) - canvas.winfo_height()/self.zoom) / (2*h))

    def wheel(self, event):
        if self.image:
            point = self.point(event)
            limit = min(12, max(1, (16_000_000 / (self.image.width*self.image.height)) ** .5))
            self.zoom = min(limit, max(.05, self.zoom * (1.25 if event.delta > 0 else .8)))
            self.draw(anchor=(*point, event.x, event.y))
        return "break"

    def point(self, event):
        x, y = self.origin
        return (min(self.image.width, max(0, round((self.canvas.canvasx(event.x)-x)/self.zoom))),
                min(self.image.height, max(0, round((self.canvas.canvasy(event.y)-y)/self.zoom))))

    def rect(self, box, **options):
        self.canvas.create_rectangle(*(self.origin[i % 2]+v*self.zoom for i, v in enumerate(box)),
                                     tags="overlay", **options)

    def review_fields(self):
        record = self.edit.record if self.edit else self.data.library.records[self.name]
        return {i: (hint["box"], hint["text"]) for i, hint in enumerate(record.get("candidates", ()))}

    def toggle_boxes(self):
        if self.hide.get():
            self.dialog.hidden_boxes.add(self.name)
        else:
            self.dialog.hidden_boxes.discard(self.name)
        self.outline()

    def stop(self):
        self.thumb_update.cancel()
        self.stop_event.set()
        self.jobs.shutdown(wait=False, cancel_futures=True)


class Review(PictureBrowser):
    def options(self, bottom):
        self.decision = ttk.Menubutton(bottom, text="处理图片")
        self.decision.pack(side="left")
        menu = tk.Menu(self.decision, tearoff=False)
        self.decision.configure(menu=menu)
        for value, label in (("keep", "保留当前图片"), ("ignore", "非文字"), ("external", "标为手动修图"), ("", "撤销标记")):
            menu.add_command(label=label, command=lambda v=value: self.mark(v))
        menu.add_separator()
        menu.add_command(label="未译部分用原文", command=lambda: self.mark("use-source"))
        menu.add_command(label="撤销校正", command=lambda: self.suggest(reset=True))
        self.menu = menu
        ttk.Button(bottom, text="导出清单…", command=self.report).pack(side="right")

    def build_editor(self, main):
        self.restore = tk.BooleanVar(self)
        self.check_mode = ttk.Checkbutton(self.view_bar, text="模拟关闭图片导入", variable=self.restore, command=self.check)
        self.rescan = ttk.Button(self.view_bar, text="重新识别", command=self.suggest)
        self.cancel_button = ttk.Button(self.view_bar, text="取消", command=self.cancel)
        self.editor = editor = ttk.Frame(main)
        editor.grid(row=4, column=0, sticky="nsew")
        editor.columnconfigure(0, weight=1, uniform="edit")
        editor.columnconfigure(2, weight=1, uniform="edit")
        self.items = items = tk.Listbox(editor, exportselection=False, height=5, width=1,
                                       selectmode="extended", relief="solid", bd=1, highlightthickness=0)
        items.grid(row=0, column=0, sticky="nsew")
        items.bind("<<ListboxSelect>>", lambda _: self.select())
        scroll = ttk.Scrollbar(editor, command=items.yview)
        scroll.grid(row=0, column=1, sticky="ns", padx=(0, 6))
        items.configure(yscrollcommand=scroll.set)
        self.entry = tk.Text(editor, width=1, height=4, undo=True, wrap="char", padx=5, pady=5,
                             highlightthickness=0, relief="solid", bd=1)
        self.entry.grid(row=0, column=2, sticky="nsew")
        self.entry.bind("<<Modified>>", self.typing)
        self.entry.tag_configure("blank", background="#ffde9e")
        actions = self.actions = ttk.Frame(main)
        actions.grid(row=5, column=0, sticky="ew", pady=(5, 0))
        self.buttons = {}
        for label, fn in (("识别选区", self.add), ("拆分", self.split), ("合并", self.merge),
                          ("移除", self.remove), ("保护", self.protect), ("撤销", self.undo),
                          ("校正", self.correct), ("译文校对", self.translate)):
            button = ttk.Button(actions, text=label, command=fn, width=-5, padding=(6, 2))
            button.pack(side="left", padx=(0, 3))
            self.buttons[label] = button

    def show(self, page, name=None, key=None):
        self.data = self.dialog.model
        self.page = page
        self.focus_key = key
        self.check_mode.pack_forget()
        self.rescan.pack_forget()
        self.restore.set(False)
        self.decision.state(["!disabled" if self.data.project.readable else "disabled"])
        if not self.data.project.readable:
            self.decision.pack_forget()
            self.save_btn.pack_forget()
            self.next_btn.pack_forget()
        if page == "check":
            self.check_mode.pack(side="right", padx=5)
        elif self.data.project.readable:
            self.rescan.pack(side="right", padx=5)
        self.kind.set("全部状态")
        self.folder.set("全部目录")
        self.plan = {}
        self.summary = ""
        self.field_errors = {key: issues[0][-1] for key, issues in self.dialog.problems.items() if issues}
        self.refresh(name or self.name)
        if page == "check":
            self.check()

    def refresh(self, preferred=None):
        self.states = {n: status(self.data, n, self.dialog.error_files) for n in self.data.library.records}
        directories = {n.rpartition("/")[0] or "Picture" for n in self.states}
        self.folder.configure(values=["全部目录", *sorted(directories)])
        labels = [*ACTIONS.values()] if self.page == "check" else [
            LABEL[s] for s in dict.fromkeys(self.states.values()) if self.page == "all" or s in PENDING]
        if self.page == "all" and LABEL["hint"] not in labels and any(
                r.get("candidates") for r in self.data.library.records.values()):
            labels.append(LABEL["hint"])
        self.kind.configure(values=["全部状态", *labels])
        if self.kind.get() not in labels:
            self.kind.current(0)
        self.filter(preferred)

    def filter(self, preferred=None):
        self.filter_job = None
        if not self.leave():
            return
        preferred = preferred or self.name
        query = self.query.get().casefold().strip()
        folder, kind = self.folder.get(), self.kind.get()
        self.items.delete(0, "end")
        self.text("")
        rows = []
        order = PENDING if self.page == "pending" else ()
        for name in sorted(self.states, key=lambda n: (order.index(self.states[n]) if self.states[n] in order else len(order), n)):
            state = self.states[name]
            if order and state not in order:
                continue
            if folder != "全部目录" and (name.rpartition("/")[0] or "Picture") != folder:
                continue
            record = self.data.library.records[name]
            label = (ACTIONS[self.plan.get(name, ("none", ""))[0]] if self.page == "check" else LABEL[state])
            if kind == LABEL["hint"] and record.get("candidates"):
                label = kind
            elif kind not in ("全部状态", label):
                continue
            if (query and query not in name.casefold() and query not in self.data.file_names.get(name, "").casefold()
                    and not any(query in self.data.search_text(k) for k in self.data.grouped.get(name, ()))
                    and not any(query in c["text"].casefold() for c in record.get("candidates", ()))):
                continue
            rows.append((name, label, state in PENDING))
        self.display_files(rows, preferred)

    def browse(self, _=None):
        chosen = self.files.selection()
        if not chosen:
            return
        if len(chosen) > 1:
            self.info(f"已选{len(chosen)}张")
            return
        name, = chosen
        if self.name == name:
            return
        if not self.leave():
            if self.name:
                self.files.selection_set(self.name)
            return
        self.name = name
        self.hide.set(name in self.dialog.hidden_boxes)
        self.menu.entryconfigure("撤销校正", state="normal" if self.data.library.decisions.get(name, {}).get("edited")
                                 else "disabled")
        self.menu.entryconfigure("未译部分用原文", state="normal" if self.states[name] == "replaced" else "disabled")
        action = self.plan.get(name, ("none", ""))[0]
        view = {"write": VIEWS[2], "mixed": VIEWS[2], "skip": VIEWS[3], "keep": VIEWS[3]}.get(action, VIEWS[0])
        self.view.set(view if self.page == "check" else VIEWS[0])
        self.zoom = 1
        self.edit = self.image = self.box = None
        self.canvas.delete("all")
        actual = self.data.file_names.get(name, name)
        self.head.configure(text=f"{actual}（{LABEL[self.states[name]]}）")

        self.info()
        self.populate()
        self.preview(fit=True)

    def outline(self):
        self.canvas.delete("overlay")
        if not self.image or self.view.get() != VIEWS[0] or self.hide.get():
            return
        selected = self.items.curselection()
        for i, (key, (box, _)) in enumerate(self.fields.items()):
            if i in selected and isinstance(key, str):
                r = self.edit.entries[key] if self.edit else self.data.assets[key]
                space = [v*r["scale"] for v in picture.placement_limits(r)]
                if space != box:
                    self.rect(space, outline="#457abe", dash=(3, 3))
            self.rect(box, outline="#ff9818" if i in selected else "#009b9e" if isinstance(key, str) else "#d46100",
                      width=3 if i in selected else 1, dash=() if isinstance(key, str) else (4, 3))
        for box in (self.edit.protected if self.edit else self.data.library.decisions.get(self.name, {}).get("protected", ())):
            self.rect(box, outline="#8c3546", fill="#b93a53", stipple="gray25")
        if self.box:
            self.rect(self.box, outline="#1184eb", width=2, dash=(5, 2))

    def start(self, event):
        if self.image and self.view.get() == VIEWS[0] and not self.op:
            self.drag = self.point(event)
            self.box = None

    def move(self, event):
        if self.drag:
            x, y = self.drag
            r, b = self.point(event)
            if self.hide.get() and abs(x-r) >= 3 and abs(y-b) >= 3:
                self.hide_check.invoke()
            self.box = [min(x, r), min(y, b), max(x, r), max(y, b)]
            self.outline()

    def finish(self, event):
        if not self.drag:
            return
        self.move(event)
        x, y = self.drag
        self.drag = None
        if self.box[2]-self.box[0] < 3 or self.box[3]-self.box[1] < 3:
            self.box = None
            for i, (key, (box, _)) in enumerate(self.fields.items()):
                if box[0] <= x < box[2] and box[1] <= y < box[3]:
                    if not event.state & 4:
                        self.items.selection_clear(0, "end")
                    self.items.selection_set(i)
                    self.items.see(i)
                    self.select()
                    if isinstance(key, str) and len(self.selected()) == 1:
                        r = self.edit.entries[key] if self.edit else self.data.assets[key]
                        line = min(len(r["advances"])-1, (y-box[1]) // r["scale"] // r.get("row_pitch", 16))
                        pos = (x-box[0]) / r["scale"]
                        widths = r["advances"][line]
                        col = min(range(len(widths)+1), key=lambda j: abs(sum(widths[:j])-pos))
                        self.entry.mark_set("insert", f"{line+1}.{col}")
                        self.entry.focus_set()
                    break
        elif self.data.project.readable:
            self.items.selection_clear(0, "end")
            self.text("")
            self.entry.configure(state="normal")
            self.editor.grid()
            self.detail.configure(text="框选漏掉的文字。等宽字有缺笔时可填入整行原文核对。")
        self.outline()
        self.buttons_state()

    def populate(self, key=None):
        self.items.delete(0, "end")
        data, name = self.data, self.name
        edit = self.edit
        entries = edit.entries if edit else {k: data.assets[k] for k in data.grouped.get(name, ())}
        fields = {k: (bounds(r), reading(r)) for k, r in entries.items()}
        fields.update(self.review_fields())
        self.fields = dict(sorted(fields.items(), key=lambda kv: (kv[1][0][1], kv[1][0][0])))
        for k, (box, value) in self.fields.items():
            prefix = "【待确认】" if isinstance(k, int) else ("【新增】" if edit and k in edit.added else f"（{box[0]},{box[1]}）")
            self.items.insert("end", f"{prefix}{value.replace(chr(10), ' ')}")
            if k in self.field_errors:
                self.items.itemconfigure("end", foreground="#9c291c")
        if self.fields:
            self.editor.grid()
            selected = key if key is not None else self.focus_key
            self.focus_key = None
            if selected not in self.fields:
                selected = next((k for k in self.fields if k in self.field_errors), next(iter(self.fields)))
                if self.page == "pending" and 0 in fields and self.data.library.guard(name) == "partial":
                    selected = 0
            pos = list(self.fields).index(selected)
            self.items.selection_set(pos)
            self.items.see(pos)
        else:
            self.editor.grid_remove()
        self.select()

    def selected(self):
        keys = list(self.fields)
        return [keys[i] for i in self.items.curselection()]

    def select(self):
        selected = self.selected()
        value = self.fields[selected[0]][1] if len(selected) == 1 else ""
        self.text(value)
        self.box = None
        record = self.data.library.records[self.name]
        keys = [k for k in selected if isinstance(k, str)]
        refs = sum(len(self.data.refs.get(k, ())) for k in keys)
        action, reason = self.plan.get(self.name, record.get("result", ("none", "")))
        if self.edit and self.edit.history:
            retired = self.edit.retired
            count = sum(len(self.data.refs[k]) for k in retired)
            self.detail.configure(text=f"新增{len(self.edit.added)}项，移除{len(retired)}项"
                                       + (f"，替换{count}处引用，旧译文留作参考" if retired else ""))
        elif self.page == "check" or reason:
            if len(keys) == 1 and action in ("mixed", "skip"):
                reason = self.field_errors.get(keys[0], "" if action == "mixed" else reason)
            detail = self.issue_text(LABEL.get(reason, reason))
            self.detail.configure(text=ACTIONS[action] + ("，" + detail if detail else ""))
        elif not self.data.project.readable:
            self.detail.configure(text="")
        elif not keys:
            self.detail.configure(text="核对高亮处的字" if UNKNOWN in value else "在原图上拖选文字" if not self.fields
                                  and self.data.project.readable and not record.get("issue") else "")
        else:
            drafts = self.data.library.decisions.get(self.name, {}).get("drafts", {})
            last = next(reversed(drafts.values()), None)
            self.detail.configure(text="，".join(filter(None, (
                f"{refs}处引用" if refs else "", f"旧稿「{last[1]}」" if last else ""))))
        self.outline()
        self.center()
        self.buttons_state()

    def text(self, value):
        self.entry.configure(state="normal")
        self.entry.delete("1.0", "end")
        self.entry.insert("1.0", value)
        for i, char in enumerate(value):
            if char == UNKNOWN:
                self.entry.tag_add("blank", f"1.0+{i}c")
        self.entry.edit_reset()
        self.entry.edit_modified(False)
        self.original = value
        if not self.data.project.readable or not (value or self.box):
            self.entry.configure(state="disabled")

    def typing(self, _):
        if self.entry.edit_modified():
            self.entry.edit_modified(False)
            self.buttons_state()

    def dirty(self):
        return (self.edit and self.edit.history) or (self.name and self.entry.get("1.0", "end-1c") != self.original)

    def buttons_state(self):
        keys = self.selected()
        known = [k for k in keys if isinstance(k, str)]
        hint = len(keys) == 1 and not known
        editable = self.name and self.data.project.readable and not self.op
        values = {"识别选区": self.box or hint, "拆分": len(known) == len(keys) == 1,
                  "合并": len(known) == len(keys) > 1, "移除": known, "保护": self.box or hint,
                  "撤销": self.dirty(), "校正": len(keys) == 1, "译文校对": self.name in self.data.grouped}
        for label, button in self.buttons.items():
            button.state(["!disabled" if editable and values[label] else "disabled"])
            button.pack_forget()
            if (self.data.project.readable and self.name and not self.data.library.records[self.name].get("issue")
                    and (values[label] or label == "识别选区")):
                button.pack(side="left", padx=(0, 4))
        self.rescan.state(["!disabled" if editable else "disabled"])
        self.save_btn.state(["!disabled" if editable and self.dirty() else "disabled"])
        self.next_btn.state(["!disabled" if editable and len(self.visible) > 1 else "disabled"])

    def run(self, work, then, label, *, cancel=False):
        if self.op:
            return
        self.info(label)
        self.stop_event = Event()
        if cancel:
            self.cancel_button.pack(side="right")
        self.op = self.jobs.submit(work)
        self.buttons_state()

        def done():
            if not self.op.done():
                self.after(40, done)
                return
            op, self.op = self.op, None
            self.cancel_button.pack_forget()
            self.info()
            try:
                result = op.result()
                if not self.stop_event.is_set():
                    then(result)
            except (ValueError, OSError, KeyError, RuntimeError) as exc:
                self.info(str(exc), True)
            self.buttons_state()

        self.after(10, done)

    def change(self, operation, *, rescan=False, after=None):
        name, data, old = self.name, self.data, self.edit

        def work():
            edit = copy(old) if old else SourceEdit(data, name)
            if old:
                edit.history = old.history.copy()
                edit.atlases = old.atlases.copy()
            previous = set(edit.entries)
            operation(edit)
            new = next((k for k in edit.entries if k not in previous), None)
            return edit, new

        def show(result):
            self.edit, key = result
            self.populate(key)
            self.view.set(VIEWS[0])
            self.outline()
            if after:
                after()

        self.run(work, show, "正在重新识别…" if rescan else "正在核对图片…", cancel=rescan)

    def add(self, after=None):
        box = self.box or self.fields[self.selected()[0]][0]
        value = self.entry.get("1.0", "end-1c") if self.box else None
        self.change(lambda edit: edit.select(box, value=value), after=after)

    def correct(self, after=None):
        key, = self.selected()
        value = self.entry.get("1.0", "end-1c")
        self.change(lambda edit: edit.correct(key, value), after=after)

    def split(self):
        keys = self.selected()
        row, column = map(int, self.entry.index("insert").split("."))
        cut = (row if column else row-1) if "\n" in self.original else column
        self.change(lambda edit: edit.regroup(keys, split=cut))

    def merge(self):
        keys = self.selected()
        self.change(lambda edit: edit.regroup(keys))

    def remove(self):
        keys = self.selected()
        self.change(lambda edit: edit.remove(keys))

    def protect(self):
        box = self.box or self.fields[self.selected()[0]][0]
        self.change(lambda edit: edit.protect(box))

    def suggest(self, reset=False):
        def scan(edit):
            edit.suggest()
            if reset:
                edit.protected = []
        self.change(scan, rescan=True)

    def undo(self):
        if self.entry.get("1.0", "end-1c") != self.original:
            self.text(self.original)
        elif self.edit:
            self.edit.undo()
            self.populate()
        self.buttons_state()

    def cancel(self):
        if self.op:
            if self.cancel_button.winfo_ismapped():
                self.stop_event.set()
                self.info("正在取消…")
        else:
            self.drag = self.box = None
            if self.name:
                self.populate()

    def save(self, advance=False):
        if self.op or not self.name or not self.data.project.readable:
            return
        if self.entry.get("1.0", "end-1c") != self.original:
            apply = self.add if self.box else self.correct
            apply(after=lambda: self.save(advance))
            return
        at = self.visible.index(self.name)
        next_name = self.visible[at+1] if advance and at+1 < len(self.visible) else self.name
        if not self.dirty():
            self.files.selection_set(next_name)
            self.files.see(next_name)
            return
        before, data, edit = self.data.project, self.data, self.edit

        def save():
            edit.save()
            project = ProgressProject(before.game, before.works_dir, before.encoding, source_language=before.source_language,
                                      picture_session=before.picture_session)
            return PictureTranslations(project, data.encoding, data.language)

        def reload(model):
            selected = self.selected()
            if next_name == self.name and len(selected) == 1:
                self.focus_key = selected[0]
            self.edit = None
            self.dialog.install(model)
            self.data = model
            self.refresh(next_name)
            if self.page == "check":
                self.check()

        self.run(save, reload, "保存校正…")

    def mark(self, choice):
        names = self.files.selection()
        if not names or not self.leave():
            return
        if len(names) > 1:
            if choice not in ("ignore", "keep", "") or any(
                    self.data.grouped.get(n) or self.data.library.records[n].get("candidates")
                    or self.states[n] not in (("ignore", "keep") if not choice else ("empty",)) for n in names):
                self.info("只能批量标记没有文字框和疑似文字的图片", True)
                return
            if not messagebox.askokcancel("处理图片", f"{names[0]}等{len(names)}张图片，"
                                          f"{LABEL[choice] if choice else '撤销标记'}？", parent=self):
                return

        def complete(_):
            self.dialog.update_tabs()
            self.refresh(names[0])
            if self.page == "check":
                self.check()
        self.run(lambda: decide(self.data, names, choice), complete, "保存标记…")

    def check(self):
        restore = self.restore.get()
        # Opening this tab schedules the row selection after the check has already begun.
        preferred = self.name or next(iter(self.files.selection()), None)
        failures = []

        def ready(plan):
            self.plan = plan
            self.field_errors = {e.picture_id: str(e) for e in failures}
            counts = Counter(v[0] for v in plan.values())
            self.summary = "，".join(f"{v}{counts[k]}" for k, v in ACTIONS.items() if k != "none")
            self.filter(preferred)
        self.run(lambda: preflight(self.data, restore, self.stop_event, on_overflow=failures.append),
                 ready, "按已释放脚本检查…", cancel=True)

    def translate(self):
        keys = self.selected()
        if self.data.project.readable and self.name in self.data.grouped and not self.op:
            self.dialog.show("translate", self.name, keys[0] if keys else None)

    def report(self):
        path = filedialog.asksaveasfilename(parent=self, defaultextension=".json", initialfile="图片处理清单.json",
                                            filetypes=[("JSON", "*.json")])
        if not path:
            return
        data = self.data
        rows = picture_report(data,self.visible,self.states,self.plan,self.field_errors,self.page == "check")
        try:
            with open(path, "w", encoding="utf-8") as stream:
                json.dump(rows, stream, ensure_ascii=False, indent=2)
        except OSError as exc:
            self.info(str(exc), True)

    def leave(self):
        if self.op:
            return False
        if self.dirty():
            if not messagebox.askyesno("图片翻译", "放弃尚未保存的校正？", parent=self, default=messagebox.NO):
                return False
            self.edit = None
            self.populate()
        return True


def picture_report(data, visible, states, plan, field_errors, check):
    values = data.live if check else data.values
    rows = []
    for name in visible:
        record = data.library.records[name]
        keys = data.grouped.get(name, ())
        action, reason = plan.get(name, record.get("result", ("none", "")))
        rows.append({"文件": data.file_names.get(name, name), "原路径": name, "状态": LABEL[states[name]],
                     "动作": ACTIONS[action], "原因": LABEL.get(reason, reason),
                     "原图": str(data.originals / name if (data.originals / name).exists() else
                               picture.graphic_path(data.game, data.file_names.get(name, name))),
                     "待确认": record.get("candidates", []),
                     "译项": [{"原文": reading(data.assets[k]), "译文": values.get(k, "") if values.get(k) != data.assets[k]["text"] else "",
                               "帧": data.assets[k].get("frame"), "位置": bounds(data.assets[k]),
                               "引用数": len(data.refs[k]), "问题": field_errors.get(k, "")} for k in keys]})
    return rows
