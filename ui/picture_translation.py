"""Full-size picture proofreading, shared with the project asset browser."""

import tkinter as tk
from concurrent.futures import ThreadPoolExecutor
from tkinter import messagebox, ttk

from core.engines.picture_blocks import PICTURE_TYPES
from core.engines.rm_picture_text import (
    COLOR,
    default_placement,
    manual_placement_limits,
    placement_limits,
)
from core.tasks.picture_review import status
from core.tasks.picture_translation import PictureTranslations, preview_error
from core.utils.message_widths import GlyphStream

from .virtual_list import FrameUpdate, RowHeights
from .picture_review import LABEL, PENDING, VIEWS, PictureBrowser, Review


class Proofreading(PictureBrowser):
    """Keep unsaved edits across pictures, but only build editors for the current one."""

    def __init__(self, dialog):
        super().__init__(dialog)
        self.page = "translate"
        self.save_btn.configure(text="保存")
        self.next_btn.configure(text="保存并下一张")
        self.key = self.timer = self.handle = None
        self.rows = []
        self.cells = {}
        self.pool = []
        self.first_row_only = bool(self.data.remaining)
        self.layout = RowHeights([])
        self.positions = {}
        self.choices = {}
        self.edits, self.widths = {}, {}
        self.placements = self.data.placements.copy()
        self.view.set(VIEWS[2])
        self.files.configure(selectmode="browse")
        self.folder.configure(values=["全部图片", *PICTURE_TYPES.values()])
        self.folder.set(PICTURE_TYPES.get(dialog.subtype, "全部图片"))
        self.kind.configure(values=("全部状态", "待翻译", "已填译文", "未保存", "待确认", "部分写入", "无法导入"))
        self.kind.current(0)
        self.visible = []
        self.file_start = 0
        self.file_members = set()
        self.file_bar.configure(command=self.scroll_files)
        self.files.configure(yscrollcommand=lambda *_: self.thumb_update.request())
        self.files.bind("<Home>", lambda _: self.choose_file(0))
        self.files.bind("<End>", lambda _: self.choose_file(len(self.visible)-1))
        self.prefetch_job = self.prefetch_key = None
        self.validating = False
        self.checked = set()
        self.to_check = iter(())
        self.problems = dialog.problems

    def options(self, bottom):
        self.pin = tk.BooleanVar(self)
        ttk.Checkbutton(bottom, text="待修改条目置顶", variable=self.pin, command=self.filter).pack(side="left")

    def build_editor(self, main):
        self.canvas.configure(cursor="hand2")
        self.canvas.bind("<Left>", lambda _: self.step(-1))
        self.canvas.bind("<Right>", lambda _: self.step(1))
        self.detail.bind("<Button-1>", self.locate_issue)
        self.editor = editor = ttk.Frame(main)
        editor.grid(row=4, column=0, sticky="nsew")
        editor.columnconfigure(0, weight=1)
        editor.rowconfigure(1, weight=1)
        main.rowconfigure(2, weight=3)
        main.rowconfigure(4, weight=1)
        header = ttk.Frame(editor)
        header.grid(row=0, column=0, sticky="ew", pady=(0, 3))
        header.columnconfigure((0, 1), weight=1, uniform="field")
        ttk.Label(header, text="原文").grid(row=1, column=0, sticky="w", padx=8)
        target = ttk.Label(header, text="译文")
        target.grid(row=1, column=1, sticky="w", padx=4)
        commands = ttk.Frame(header)
        commands.grid(row=1, column=0, columnspan=2, sticky="e")

        def position_commands(_):
            fits = header.winfo_width() // 2 >= target.winfo_reqwidth() + 8 + commands.winfo_reqwidth()
            commands.grid_configure(row=1 if fits else 0)

        header.bind("<Configure>", position_commands)
        commands.bind("<Configure>", position_commands)
        self.fit = tk.BooleanVar(self)
        self.fit_check = ttk.Checkbutton(commands, text="随文字变宽", variable=self.fit, command=self.fit_changed)
        self.layout_bar = ttk.Frame(commands)
        self.align = tk.StringVar(self)
        for text, value in (("左对齐", "left"), ("居中", "center"), ("右对齐", "right")):
            ttk.Radiobutton(self.layout_bar, text=text, value=value, variable=self.align,
                            command=self.set_alignment).pack(side="left")
        self.adjust = tk.BooleanVar(self)
        ttk.Checkbutton(self.layout_bar, text="调整范围", variable=self.adjust,
                        command=self.start_range).pack(side="left", padx=5)
        ttk.Button(self.layout_bar, text="恢复自动", width=-5, padding=(4, 1),
                   command=lambda: self.place_text(None)).pack(side="left")
        self.apply = ttk.Button(self.layout_bar, text="应用到同类帧", width=-6, padding=(4, 1), command=self.apply_frames)

        self.table = tk.Canvas(editor, height=120, width=1, highlightthickness=0, background="#f1f3f5")
        self.table.grid(row=1, column=0, sticky="nsew")
        bar = ttk.Scrollbar(editor, command=self.table.yview)
        bar.grid(row=1, column=1, sticky="ns")
        self.table.configure(yscrollincrement=5)
        self.redraw = FrameUpdate(self.table, self.draw_rows)
        self.redraw.connect(bar)

    def file_label(self, name):
        keys = self.data.grouped[name]
        if self.data.library.guard(name) == "partial":
            return "待确认"
        if name in self.dialog.error_files:
            if self.data.library.records[name].get("result", [""])[0] == "mixed":
                return "部分写入"
            return "无法导入"
        if any(k in self.edits for k in keys) or name in self.widths or any(
                self.placements.get(k) != self.data.placements.get(k) for k in keys):
            return "未保存"
        return "已填译文" if all(self.data.values[k] != self.data.headers[k]["text"] for k in keys) else "待翻译"

    def value(self, key):
        return self.edits.get(key, self.data.values[key])

    def show(self, name, key):
        if name in self.data.grouped:
            if name not in self.visible or self.query.get():
                self.folder.current(0)
                self.kind.current(0)
                self.query.set("")
            if key in self.data.grouped[name]:
                self.choices[name] = key
        self.filter(name)

    def filter(self, preferred=None, *, preserve=False):
        if self.filter_job:
            self.after_cancel(self.filter_job)
            self.filter_job = None
        mode, kind = self.folder.get(), self.kind.get()
        query = self.query.get().strip().casefold()
        names = []
        candidates = []
        for name, keys in self.data.grouped.items():
            if mode != "全部图片" and mode != PICTURE_TYPES[self.data.headers[keys[0]]["picture_type"]]:
                continue
            if query and query not in name.casefold() and query not in self.data.file_names.get(name, "").casefold():
                hit = next((k for k in keys if query in self.data.search_text(k) or query in self.value(k).casefold()), None)
                if hit is not None:
                    self.choices[name] = hit
                elif not any(query in c["text"].casefold() for c in self.data.library.records[name].get("candidates", ())):
                    continue
            candidates.append(name)
            if kind == "全部状态" or kind == self.file_label(name):
                names.append(name)
        if self.pin.get():
            names.sort(key=lambda name: name not in self.dialog.error_files)
        preferred = preferred or (None if self.pin.get() else self.name)
        if not (preserve and self.name in names):
            self.key = None
            self.clear_file()
        self.visible = names
        self.file_members = set(names)
        self.candidates = set(candidates)
        self.count.configure(text=f"{len(names)}张图片")
        self.files.delete(*self.files.get_children())
        if names:
            self.choose_file(names.index(preferred) if preferred in names else 0)
        else:
            self.file_bar.set(0, 1)
        self.buttons_state()
        if self.pin.get() or kind in ("无法导入", "部分写入", "待确认"):
            self.to_check = (n for n in candidates if n not in self.checked)
            if not self.validating:
                self.after_idle(self.check_next)
        else:
            self.to_check = iter(())

    def file_page(self):
        return max(1, (self.files.winfo_height() - 2) // 43)

    def choose_file(self, index):
        if self.visible:
            name = self.visible[index]
            if not self.files.exists(name):
                self.show_files(index)
            self.files.selection_set(name)
            self.files.focus(name)
            self.files.see(name)
        return "break"

    def scroll_files(self, action, amount, *unit):
        if action == "moveto":
            self.show_files(round(float(amount) * len(self.visible)))
        else:
            self.files.yview_scroll(int(amount), *unit)

    def show_files(self, top, page=None):
        # Keep a page on each side for native Treeview wheel and keyboard navigation.
        tree = self.files
        page = page or self.file_page()
        top = max(0, min(top, len(self.visible) - page))
        self.file_start = max(0, top-page)
        names = self.visible[self.file_start:top+2*page]
        wanted = set(names)
        stale = [n for n in tree.get_children() if n not in wanted]
        if stale:
            tree.delete(*stale)
        for i, name in enumerate(names):
            if tree.exists(name):
                tree.move(name, "", i)
            else:
                tree.insert("", i, iid=name, text=name.rsplit("/", 1)[-1], values=(self.file_label(name),),
                            image=self.loaded.get(name, ""), tags=("pending",) if name in self.dialog.error_files else ())
        if self.name in wanted and not tree.selection():
            tree.selection_set(self.name)
            tree.focus(self.name)
        if names:
            tree.yview_moveto((top-self.file_start) / len(names))
        self.thumb_update.request()

    def thumbnails(self):
        if not self.visible or not self.files.winfo_ismapped():
            return
        count = len(self.files.get_children())
        first, last = self.files.yview()
        top = self.file_start + round(first * count)
        end = self.file_start + round(last * count)
        page = max(self.file_page(), end - top)
        if ((self.file_start and top-self.file_start < page//2 + 1)
                or (self.file_start + count < len(self.visible) and self.file_start + count-end < page//2 + 1)):
            self.show_files(top, page)
        total = len(self.visible)
        self.file_bar.set(top / total, min(1, (top + page) / total))
        super().thumbnails()

    def check_next(self):
        """Check other files in the background only when error sorting is requested."""
        if self.validating or self.dialog.current is not self:
            return
        name = next((n for n in self.to_check if n != self.name), None)
        if not name:
            return
        self.validating = True
        inputs = self.inputs(name)
        job = self.jobs.submit(self.data.preview, name, *inputs, stop_event=self.stop_event)

        def done():
            if not job.done():
                self.after(80, done)
                return
            self.validating = False
            if self.inputs(name) == inputs:
                try:
                    result = job.result()
                    if result:
                        self.set_issues(name, result[2])
                except (OSError, ValueError, RuntimeError) as exc:
                    self.set_issues(name, [(next(iter(inputs[0])), 0, 0, preview_error(exc))])
            self.check_next()
        self.after(80, done)

    def browse(self, _=None):
        selected = self.files.selection()
        if not selected or selected[0] == self.name:
            return
        self.name = name = selected[0]
        self.image = self.handle = None
        self.canvas.delete("all")
        self.hide.set(name in self.dialog.hidden_boxes)
        self.fit.set(self.widths.get(name, self.data.fit[name]))
        self.adjust.set(False)
        self.info()
        self.head.configure(text=self.data.file_names.get(name, name))
        self.populate()
        self.preview(fit=True)

    def populate(self):
        self.table.yview_moveto(0)
        self.editor.grid()
        assets = self.data.assets
        self.hints = self.review_fields()
        keys = sorted(self.data.grouped[self.name], key=lambda k: (assets[k]["y"], assets[k]["x"]))
        self.fields = {k: (self.bounds(k), assets[k]["text"]) for k in keys}
        self.rows = keys
        self.positions = {key: i for i, key in enumerate(keys)}
        # Estimate unseen rows. Tk measures wrapped lines once the cells have a width.
        self.layout = RowHeights([36] * len(keys))
        self.table.configure(scrollregion=(0, 0, 1, self.layout.total))
        key = self.choices.get(self.name)
        if key not in keys:
            key = next((k for k in keys if k in self.problems), keys[0])
        self.select(key)
        self.after_idle(self.see_row)

    def make_row(self):
        frame = ttk.Frame(self.table)
        frame.columnconfigure((0, 1), weight=1, uniform="field")
        frame.window = self.table.create_window(0, 0, anchor="nw", window=frame, state="hidden")
        frame.cells = []
        for col in range(2):
            box = tk.Text(frame, width=1, height=1, wrap="char", undo=bool(col),
                          relief="flat", padx=7, pady=6, highlightthickness=1, takefocus=bool(col))
            box.grid(row=0, column=col, sticky="nsew")
            box.measured_width = 0
            box.bind("<Configure>", lambda e: self.measure(e.widget) if e.width != e.widget.measured_width else None)
            box.bind("<Button-1>", lambda _: self.select(frame.key))
            box.bind("<MouseWheel>", self.scroll)
            if col:
                box.tag_configure("invalid", background="#ffc8bd", foreground="#741c10")
                box.bind("<<Modified>>", lambda _: self.typing(frame.key))
                box.bind("<FocusIn>", lambda _: self.select(frame.key))
                box.bind("<Tab>", lambda _: self.step(1))
                box.bind("<Shift-Tab>", lambda _: self.step(-1))
                box.bind("<Control-Return>", lambda _: self.save(advance=True))
            frame.cells.append(box)
        return frame

    def detach_row(self, key):
        frame = self.cells.pop(key)
        if self.table.focus_get() in frame.cells:
            self.table.focus_set()
        frame.key = None
        return frame

    def draw_rows(self):
        if not self.name or not self.rows:
            return
        indices = self.layout.visible(self.table)
        wanted = {self.key: None} if self.key in self.positions else {}
        if not self.first_row_only:
            wanted.update(dict.fromkeys(self.rows[indices.start:indices.stop]))
        # Retarget mapped windows in place. Hiding every Text on a file change
        # makes Windows tear down and recreate the visible row layout.
        outgoing = [key for key in self.cells if key not in wanted]
        outgoing.reverse()
        width = self.table.winfo_width()
        created = False
        for key in wanted:
            if key in self.cells:
                frame = self.cells[key]
                if frame.width != width:
                    self.table.itemconfigure(frame.window, width=width)
                    frame.width = width
                continue
            if outgoing:
                frame = self.detach_row(outgoing.pop())
            else:
                # Native Text windows are expensive to map on Windows. Give
                # input and the current preview a turn between new rows.
                if self.pool:
                    frame = self.pool.pop()
                elif created:
                    self.redraw.request()
                    break
                else:
                    frame = self.make_row()
                    created = True
                self.table.itemconfigure(frame.window, state="normal")
            self.cells[key] = frame
            frame.key = key
            self.table.coords(frame.window, 0, self.layout.top(self.positions[key]))
            if getattr(frame, "width", None) != width:
                self.table.itemconfigure(frame.window, width=width)
                frame.width = width
            for col, box in enumerate(frame.cells):
                box.configure(state="normal")
                box.delete("1.0", "end")
                box.insert("1.0", self.value(key) if col else self.data.assets[key]["text"])
                box.edit_reset()
                box.edit_modified(False)
                box.yview_moveto(0)
                if not col:
                    box.configure(state="disabled")
                self.measure(box)
            self.style(key)
        for key in outgoing:
            frame = self.detach_row(key)
            self.table.itemconfigure(frame.window, state="hidden")
            self.pool.append(frame)
        # Keep the first visible line steady when buffered rows above it change height.
        y = self.table.canvasy(0)
        anchor = self.layout.row_at(y)
        old_top = self.layout.top(anchor)
        resized = False
        for key, frame in self.cells.items():
            i = self.positions[key]
            height = frame.winfo_reqheight()
            if height > 1 and height != self.layout.heights[i]:
                self.layout.resize(i, height)
                resized = True
        if resized:
            for key, frame in self.cells.items():
                self.table.coords(frame.window, 0, self.layout.top(self.positions[key]))
            self.table.configure(scrollregion=(0, 0, 1, self.layout.total))
            if self.layout.top(anchor) != old_top:
                self.table.yview_moveto((y + self.layout.top(anchor) - old_top) / self.layout.total)
            self.redraw.request()

    def measure(self, cell):
        if cell.winfo_width() < 20:
            return
        cell.measured_width = cell.winfo_width()
        lines = cell.count("1.0", "end", "displaylines")
        height = max(1, min(lines[0], 7)) if lines else 1
        if int(cell["height"]) != height:
            cell.configure(height=height)
            if cell.master.key == self.key:
                self.after_idle(self.see_row)
        self.redraw.request()

    def scroll(self, event):
        direction = 1 if event.delta < 0 else -1
        a, b = event.widget.yview()
        if (direction == 1 and b < 1) or (direction == -1 and a > 0):
            event.widget.yview_scroll(direction, "units")
        else:
            self.table.yview_scroll(7*direction, "units")
        return "break"

    def see_row(self):
        if not self.name or self.key not in self.positions:
            return
        i = self.positions[self.key]
        top, h = self.table.canvasy(0), self.table.winfo_height()
        y, bottom = self.layout.top(i), self.layout.top(i+1)
        if y < top or bottom > top+h:
            self.table.yview_moveto(max(0, min(y, bottom-h+4)) / self.layout.total)
        self.draw_rows()

    def style(self, key):
        if key not in self.cells:
            return
        source, target = self.cells[key].cells
        active = key == self.key
        issues = self.problems.get(key, ())
        edge = "#db831b" if active else "#d5dcdf"
        for box in (source, target):
            box.configure(highlightcolor=edge, highlightbackground=edge)
        source.configure(background="#fff0d6" if active else "#f3f5f6")
        target.configure(background="#fff0ee" if issues else "#fffaf0" if active else "white")
        target.tag_remove("invalid", "1.0", "end")
        for line, col, _ in issues:
            if line:
                text = target.get(f"{line}.0", f"{line}.end")
                offset = 0
                for _ in range(col):
                    while match := COLOR.match(text, offset):
                        offset = match.end()
                    offset += 2 if text.startswith("\\\\", offset) else 1
                target.tag_add("invalid", f"{line}.{offset}", f"{line}.end+1c")

    def select(self, key, *, focus=False):
        before = self.key
        self.key = self.choices[self.name] = key
        if before in self.positions:
            self.style(before)
        self.style(key)
        if before != key:
            self.adjust.set(False)
            self.apply.pack_forget()
            if self.data.assets[key]["kind"] == "banner":
                self.layout_bar.pack_forget()
                self.fit_check.pack(side="right")
            else:
                self.fit_check.pack_forget()
                self.layout_bar.pack(side="right")
                if self.data.assets[key].get("frame") and self.matching_frames():
                    self.apply.pack(side="left", padx=4)
        self.align.set(self.placement(key)["align"])
        self.buttons_state()
        self.update_detail()
        self.outline()
        if before != key:
            self.center()
        if before != key or focus or key not in self.cells:
            self.see_row()
        if focus:
            self.cells[key].cells[1].focus_set()

    def selected(self):
        return [self.key] if self.key else []

    def step(self, direction):
        if self.key:
            self.select(self.rows[(self.positions[self.key]+direction) % len(self.rows)], focus=True)
        return "break"

    def translate(self):
        if self.key:
            self.select(self.key, focus=True)

    def typing(self, key):
        if key not in self.cells:
            return
        box = self.cells[key].cells[1]
        if not box.edit_modified():
            return
        box.edit_modified(False)
        value = box.get("1.0", "end-1c")
        if value == self.data.values[key] and key not in self.data.conflicts:
            self.edits.pop(key, None)
        else:
            self.edits[key] = value
        self.schedule()
        self.measure(box)

    def inputs(self, name):
        texts = {k: self.value(k) for k in self.data.grouped[name]}
        return texts, self.widths.get(name, self.data.fit[name]), {k:self.placements[k] for k in texts if k in self.placements}

    def schedule(self):
        self.view.set(VIEWS[2])
        self.checked.discard(self.name)
        self.buttons_state()
        if self.timer:
            self.after_cancel(self.timer)
        self.timer = self.after(140, self.preview)

    def preview(self, fit=False):
        if self.timer:
            self.after_cancel(self.timer)
            self.timer = None
        if not self.name:
            return
        if self.view.get() != VIEWS[2]:
            super().preview(fit)
            return
        name = self.name
        inputs = self.inputs(name)
        prepared = None
        if self.prefetch_job and self.prefetch_key == (name, inputs, self.data.signature(name)):
            prepared = self.prefetch_job
            self.prefetch_job = self.prefetch_key = None
        nearby = ()
        if self.visible and name in self.file_members:
            pos = self.visible.index(name) + 1
            if pos < len(self.visible):
                nearby = (self.inputs(self.visible[pos])[0],)
        self.load_preview(lambda: self.data.preview(name, *inputs, nearby=nearby), name, fit, prepared=prepared)

    def preview_result(self, result):
        if self.view.get() != VIEWS[2]:
            return result
        original, rendered, issues = result
        self.set_issues(self.name, issues)
        if not self.data.remaining:
            self.after(250, self.prefetch_next, self.name)
        return rendered or original, ""

    def prefetch_next(self, current):
        # Only warm one neighbour once the current preview is on screen.
        if (current != self.name or current not in self.file_members
                or self.dialog.current is not self or self.view.get() != VIEWS[2]
                or self.validating or self.timer or not self.data.cache.enabled
                or (self.prefetch_job and not self.prefetch_job.done())):
            return
        pos = self.visible.index(current) + 1
        if pos < len(self.visible):
            name = self.visible[pos]
            inputs = self.inputs(name)
            key = name, inputs, self.data.signature(name)
            if self.prefetch_key != key:
                self.prefetch_key = key
                self.prefetch_job = self.jobs.submit(self.data.preview, name, *inputs, stop_event=self.stop_event)

    def set_issues(self, name, issues):
        self.checked.add(name)
        for key in self.data.grouped[name]:
            self.problems.pop(key, None)
            if key in self.data.conflicts and key not in self.edits:
                self.problems[key] = [(0, 0, self.data.conflicts[key])]
        for key, line, col, message in issues:
            self.problems.setdefault(key, []).append((line, col, message))
        errors = self.dialog.error_files
        was_bad = name in errors
        bad = any(k in self.problems for k in self.data.grouped[name])
        if bad:
            errors.add(name)
        else:
            errors.discard(name)
        if name == self.name:
            for k in self.cells:
                self.style(k)
            self.update_detail()
        label = self.file_label(name)
        if name not in self.file_members and name in self.candidates and self.kind.get() == label:
            self.file_members.add(name)
            self.visible.append(name)
            self.count.configure(text=f"{len(self.visible)}张图片")
            if not self.name:
                self.choose_file(0)
            self.thumb_update.request()
        if self.files.exists(name):
            self.files.item(name, values=(label,), tags=("pending",) if bad else ())
        if self.pin.get() and bad and not was_bad and name in self.file_members:
            self.visible.remove(name)
            self.visible.insert(0, name)
            self.show_files(0)
        if was_bad != bad:
            self.dialog.update_tabs()

    def update_detail(self):
        issues = self.problems.get(self.key)
        self.detail.configure(cursor="hand2" if self.name in self.dialog.error_files else "")
        if issues:
            self.detail.configure(text=self.issue_text(issues[0][2]), foreground="#9c291c")
        elif self.name in self.dialog.error_files:
            self.detail.configure(text="其他区域无法导入", foreground="#9c291c")
        elif self.hints:
            state = status(self.data, self.name, self.dialog.error_files)
            label = LABEL[state] if state in PENDING else LABEL["hint"]
            self.detail.configure(text=f"{len(self.rows)}项，{label}{len(self.hints)}处", foreground="#9c491c",
                                  cursor="hand2")
        else:
            region = self.data.assets[self.key]
            frame = f'第{region["frame"]}帧，' if region.get("frame") else ""
            note = "，拖动边框调整范围" if self.adjust.get() else ""
            self.detail.configure(text=f"{frame}{len(self.rows)}项{note}", foreground="")

    def locate_issue(self, _):
        keys = [k for k in self.rows if k in self.problems]
        if keys:
            index = (keys.index(self.key) + 1) % len(keys) if self.key in keys else 0
            self.select(keys[index], focus=True)
        elif self.key and self.hints:
            self.dialog.show("all", self.name, next(iter(self.hints)))

    def bounds(self, key):
        r = self.data.assets[key]
        x, y, s = r["x"], r["y"], r["scale"]
        if (self.adjust.get() and key == self.key) or (self.view.get() == VIEWS[2] and
                (key in self.placements or self.value(key) != r["text"])):
            l, t, right, bottom = self.placement(key)["bounds"]
        else:
            l, t, right, bottom = x, y, x+r["width"], y+r["height"]
        if self.image and self.view.get() == VIEWS[2] and self.fit.get() and r["kind"] == "banner":
            right = self.image.width / s - x
        return [l*s, t*s, right*s, bottom*s]

    def outline(self):
        c = self.canvas
        c.delete("overlay")
        if not self.image or not self.key:
            return
        for key in self.rows:
            self.fields[key] = (self.bounds(key), self.data.assets[key]["text"])
        if self.hide.get():
            return
        for box, _ in self.hints.values():
            self.rect(box, outline="#d46100", width=2 if self.zoom > 1 else 1, dash=(4, 3))
        for key in (*[k for k in self.rows if k != self.key], self.key):
            active = key == self.key
            color = "#ff9818" if active else "#e53333" if key in self.problems else "#009b9e"
            rect = self.fields[key][0]
            self.rect(rect, outline=color, width=2 if active and self.zoom > 1 else 1)
            if active and self.adjust.get():
                l, t, r, b = rect
                size = 3/self.zoom
                for x, y in ((l,t), (l,b), (r,t), (r,b)):
                    self.rect((x-size, y-size, x+size, y+size), outline=color, fill="white")

    def toggle_boxes(self):
        if self.hide.get():
            self.adjust.set(False)
            self.handle = None
        if self.key:
            self.update_detail()
        super().toggle_boxes()

    def start(self, event):
        if not self.image:
            return
        self.canvas.focus_set()
        self.drag = (event.x, event.y)
        self.canvas.scan_mark(event.x, event.y)
        self.handle = None
        if self.adjust.get():
            x, y = self.point(event)
            l, t, r, b = self.fields[self.key][0]
            tol = 4/self.zoom
            if l-tol <= x <= r+tol and t-tol <= y <= b+tol:
                self.handle = [i for i, d in enumerate((l-x, t-y, r-x, b-y)) if abs(d) <= tol]

    def move(self, event):
        if not self.drag:
            return
        if not self.handle:
            self.canvas.scan_dragto(event.x, event.y, gain=1)
            return
        region = self.data.assets[self.key]
        limits = manual_placement_limits(region, self.image.size)
        setting = self.placement(self.key)
        bounds = setting["bounds"].copy()
        point = self.point(event)
        for i in self.handle:
            lo, hi = (limits[i], bounds[i+2]-1) if i < 2 else (bounds[i-2]+1, limits[i])
            value = round(point[i%2]/region["scale"])
            bounds[i] = max(lo, min(hi, value))
        self.place_text({**setting, "bounds": bounds})

    def finish(self, event):
        press, self.drag = self.drag, None
        if self.handle:
            self.handle = None
            return
        if not press or max(abs(event.x-press[0]), abs(event.y-press[1])) > 3:
            return
        x, y = self.point(event)
        if not self.hide.get():
            for key, ((l, t, r, b), _) in self.hints.items():
                if l <= x < r and t <= y < b:
                    self.dialog.show("all", self.name, key)
                    return
        for key in (self.key, *self.rows):
            l, t, r, b = self.fields[key][0]
            if l <= x < r and t <= y < b:
                self.select(key, focus=True)
                return

    def placement(self, key):
        if key in self.placements:
            return self.placements[key]
        r = self.data.assets[key]
        value = default_placement(r)
        if self.image and (box := self.image.info.get("expanded_bounds", {}).get(key)):
            return {**value, "bounds": box}
        if "text_space" in r and "center_layout" not in r:
            return {**value, "bounds": r["text_space"]}
        return value

    def start_range(self):
        if self.adjust.get():
            self.hide.set(False)
            self.dialog.hidden_boxes.discard(self.name)
            if self.view.get() != VIEWS[2]:
                self.view.set(VIEWS[2])
                self.preview()
        self.outline()
        self.update_detail()

    def set_alignment(self):
        self.place_text({**self.placement(self.key), "align": self.align.get()})

    def place_text(self, setting):
        if setting is None:
            self.placements.pop(self.key, None)
            self.adjust.set(False)
        else:
            self.placements[self.key] = setting
        self.align.set(self.placement(self.key)["align"])
        self.outline()
        self.schedule()

    def fit_changed(self):
        if self.fit.get() == self.data.fit[self.name]:
            self.widths.pop(self.name, None)
        else:
            self.widths[self.name] = self.fit.get()
        self.schedule()

    def matching_frames(self):
        r = self.data.assets[self.key]
        cols, rows = r["grid"]
        width, height = self.data.library.records[self.name]["size"]
        fw, fh = width // cols // r["scale"], height // rows // r["scale"]
        matches = []
        for key in self.rows:
            other = self.data.assets[key]
            if (other.get("frame") == r["frame"] or other.get("grid") != r["grid"]
                    or other["text"] != r["text"] or other["ink"] != r["ink"]):
                continue
            dx, dy = other["x"] - r["x"], other["y"] - r["y"]
            if dx % fw or dy % fh:
                continue
            limits = placement_limits(r)
            if [v + (dx, dy)[i%2] for i, v in enumerate(limits)] == placement_limits(other):
                matches.append((key, dx, dy))
        return matches

    def apply_frames(self):
        setting = self.placement(self.key)
        for key, dx, dy in self.matching_frames():
            self.placements[key] = {**setting, "bounds": [
                v + (dx, dy)[i%2] for i, v in enumerate(setting["bounds"])]}
        self.outline()
        self.schedule()

    def dirty(self):
        return bool(self.edits or self.widths or self.placements != self.data.placements)

    def buttons_state(self):
        can_save = self.dirty() or self.key in self.data.conflicts
        self.save_btn.state(["!disabled" if can_save else "disabled"])
        self.next_btn.state(["!disabled" if self.name and len(self.visible) > 1 else "disabled"])
        if self.name and self.files.exists(self.name):
            self.files.item(self.name, values=(self.file_label(self.name),))

    def save(self, advance=False):
        if self.key in self.data.conflicts:
            self.edits[self.key] = self.value(self.key)
        if self.data.remaining:
            self.dialog.save_after_load = (self.name, advance)
            if self.dialog.load_failed:
                self.dialog.load_other_files()
            return "break" if advance else False
        return self.save_edits(advance)

    def save_edits(self, advance):
        if self.dirty():
            changed = {k for k in self.placements.keys() | self.data.placements.keys()
                       if self.placements.get(k) != self.data.placements.get(k)}
            names = {self.data.assets[k]["file"] for k in changed | self.edits.keys()} | self.widths.keys()
            try:
                self.data.save(self.edits, self.widths, self.placements)
            except (OSError, ValueError, RuntimeError, KeyError) as exc:
                self.info(str(exc), True)
                return False
            self.edits.clear()
            self.widths.clear()
            self.info()
            for name in names:
                if self.files.exists(name):
                    self.files.item(name, values=(self.file_label(name),))
            self.dialog.panel.recount()
            self.buttons_state()
        if advance and self.name:
            pos = self.visible.index(self.name)
            if pos + 1 < len(self.visible):
                self.choose_file(pos+1)
        return "break" if advance else True

    def cancel(self):
        self.adjust.set(False)
        self.handle = None
        self.outline()
        if self.key:
            self.update_detail()

    def leave(self):
        return not self.dirty() or (messagebox.askokcancel("图片翻译", "保存译文后切换？", parent=self) and self.save())


class PictureTranslationDialog(tk.Toplevel):
    def __init__(self, panel, encoding, language, focus_file=None, *, subtype="picture", result=False):
        super().__init__(panel)
        self.panel, self.subtype = panel, subtype
        self.title("图片翻译")
        self.geometry("1140x720")
        self.minsize(820, 500)
        self.transient(panel.winfo_toplevel())
        self.grab_set()
        self.protocol("WM_DELETE_WINDOW", self.close)
        self.bind("<Destroy>", self.close_stream, add="+")
        self.model = self.review = self.proof = self.current = None
        self.hidden_boxes = set()
        self.page = None
        self.columnconfigure(0, weight=1)
        self.rowconfigure(1, weight=1)
        self.mode = tk.StringVar(self)
        self.nav = {}
        bar = ttk.Frame(self, padding=(6, 4))
        bar.grid(row=0, column=0, sticky="ew")
        for value, label in (("translate", "译文校对"), ("pending", "待处理"), ("all", "全部图片"), ("check", "导入检查")):
            tab = ttk.Radiobutton(bar, style="Toolbutton", variable=self.mode, text=label, value=value,
                                  command=lambda v=value: self.show(v), padding=(11, 3))
            tab.pack(side="left", padx=(0, 2))
            self.nav[value] = tab
        self.bind("<Control-s>", lambda _: self.current and self.current.save())
        self.bind("<Control-Return>", lambda _: self.current and self.current.save(advance=True))
        self.bind("<Escape>", lambda _: self.current and self.current.cancel())
        loading = ttk.Label(self, text="读取图片文字…")
        loading.grid(row=1, column=0)
        executor = ThreadPoolExecutor(max_workers=1)
        self.save_after_load = None
        self.load_failed = False
        initial = None if result else (focus_file, subtype)
        job = executor.submit(PictureTranslations, panel.project, encoding, language, initial=initial)
        executor.shutdown(wait=False)

        def ready():
            if not job.done():
                self.after(12, ready)
                return
            try:
                data = job.result()
            except (OSError, ValueError, KeyError, RuntimeError) as exc:
                loading.configure(text=str(exc))
                return
            loading.destroy()
            self.install(data)
            key = focus_file if focus_file in data.values else None
            name = data.assets[key]["file"] if key else focus_file
            page = "translate" if data.grouped and panel.project.readable else "all"
            if result:
                page = "pending" if panel.project.readable and data.library.pending() else "all"
            self.show(page, name, key)
            if data.remaining:
                self.proof.browse()
                # A Tk idle callback can run before the first Text is mapped.
                self.after(15, self.after_first_row)
        self.after(5, ready)

    def after_first_row(self, retries=60):
        proof = self.proof
        row = proof.cells.get(proof.key)
        # A hidden or filtered-out editor must not hold up the rest of the list.
        if retries and row and not row.cells[1].winfo_ismapped():
            self.after(15, self.after_first_row, retries - 1)
            return
        proof.first_row_only = False
        proof.redraw.request()
        self.load_other_files()

    def load_other_files(self):
        self.load_failed = False
        proof = self.proof
        job = proof.jobs.submit(self.model.load_remaining)

        def ready():
            if not job.done():
                self.after(20, ready)
                return
            try:
                other = job.result()
            except (OSError, ValueError, KeyError, RuntimeError) as exc:
                self.load_failed = True
                self.save_after_load = None
                proof.info(str(exc), True)
                return
            self.model.merge_remaining(other)
            self.add_problems(other)
            proof.filter(proof.name, preserve=True)
            self.update_tabs()
            if proof.image and proof.name:
                proof.after(250, proof.prefetch_next, proof.name)
            if self.save_after_load:
                name, advance = self.save_after_load
                self.save_after_load = None
                proof.save_edits(advance and proof.name == name)

        self.after(20, ready)

    def close_stream(self, event):
        if event.widget is self and self.model:
            self.model.stream.close()

    def install(self, model):
        if self.model:
            self.model.stream.close()
        model.stream = GlyphStream(model.encoding, model.game, model.language)
        if self.proof:
            self.proof.stop()
            self.proof.destroy()
            self.proof = None
        if self.panel.project is not model.project:
            self.panel.project = model.project
            self.panel.session = model.project.picture_session
            self.panel.recount()
        self.model = model
        self.problems = {}
        self.error_files = set()
        self.add_problems(model)
        self.update_tabs()

    def add_problems(self, model):
        self.problems.update(model.known_problems)
        for key, message in model.conflicts.items():
            self.problems[key] = [(0, 0, message)]
        self.error_files.update(model.assets[k]["file"] for k in model.known_problems.keys() | model.conflicts.keys())

    def update_tabs(self):
        for page in ("all", "pending", "check"):
            self.nav[page].state(["disabled" if self.model.remaining else "!disabled"])
        if self.model.remaining:
            return
        names = self.model.library.records
        count = sum(status(self.model, name, self.error_files) in PENDING for name in names)
        self.nav["pending"].configure(text=f"待处理{count}" if count else "待处理")
        self.nav["all"].configure(text=f"全部图片{len(names)}")
        self.nav["translate"].state(["!disabled" if self.panel.project.readable and self.model.grouped else "disabled"])
        self.nav["check"].state(["!disabled" if self.panel.project.readable else "disabled"])

    def show(self, page, name=None, key=None):
        self.mode.set(self.page or "")
        if not self.model or self.page == page:
            return
        if self.current:
            if not self.current.leave():
                return
            self.current.grid_remove()
        if page == "translate":
            if not self.proof:
                self.proof = Proofreading(self)
            self.current = self.proof
        else:
            if not self.review:
                self.review = Review(self)
            self.current = self.review
        self.page = page
        self.mode.set(page)
        self.current.grid(row=1, column=0, sticky="nsew")
        if page == "translate":
            self.proof.show(name, key)
        else:
            if name and self.review.query.get():
                self.review.query.set("")
            self.review.show(page, name, key)

    def close(self):
        if self.current is self.review and self.review and not self.review.leave():
            return
        if self.proof and self.proof.dirty() and not messagebox.askyesno(
                "关闭图片翻译", "有未保存的修改。确定放弃修改并关闭吗？", parent=self, default=messagebox.NO):
            return
        for widget in (self.proof, self.review):
            if widget:
                widget.stop()
        self.destroy()
        self.panel.picture_editor = None
        self.panel.refresh()
