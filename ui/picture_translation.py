"""Full-size picture proofreading, shared with the project asset browser."""

import tkinter as tk
from concurrent.futures import ThreadPoolExecutor
from tkinter import messagebox, ttk

from core.engines.picture_blocks import PICTURE_TYPES
from core.engines.rm_picture_text import (
    COLOR,
    default_placement,
    manual_placement_limits,
    picture_pixel_origin,
    placement_limits,
)
from core.tasks.picture_review import status
from core.tasks.picture_translation import PictureTranslations

from .picture_review import LABEL, PENDING, PictureBrowser, Review


class Proofreading(PictureBrowser):
    """Keep unsaved edits across pictures, but only build editors for the current one."""

    def __init__(self, dialog):
        super().__init__(dialog)
        self.page = "translate"
        self.save_btn.configure(text="保存")
        self.next_btn.configure(text="保存并下一张")
        self.key = self.timer = self.handle = None
        self.rows = {}
        self.choices = {}
        self.edits, self.widths = {}, {}
        self.placements = self.data.placements.copy()
        self.view.set("译图")
        self.files.configure(selectmode="browse")
        self.folder.configure(values=["全部图片", *PICTURE_TYPES.values()])
        self.folder.set(PICTURE_TYPES.get(dialog.subtype, "全部图片"))
        self.kind.configure(values=("全部状态", "待翻译", "已填译文", "未保存", "待确认", "无法导入"))
        self.kind.current(0)
        self.visible = []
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
        ttk.Label(header, text="原文").grid(row=0, column=0, sticky="w", padx=8)
        ttk.Label(header, text="译文").grid(row=0, column=1, sticky="w", padx=4)
        commands = ttk.Frame(header)
        commands.grid(row=0, column=1, sticky="e")
        self.fit = tk.BooleanVar(self)
        self.fit_check = ttk.Checkbutton(commands, text="随文字变宽", variable=self.fit, command=self.fit_changed)
        self.layout_button = ttk.Button(commands, text="排版", width=5, padding=(4, 1), command=self.toggle_layout)
        ttk.Button(commands, text="校正原文", width=9, padding=(4, 1),
                   command=lambda: self.dialog.show("all", self.name, self.key)).pack(side="right")
        self.table = tk.Canvas(editor, height=120, width=1, highlightthickness=0, background="#f1f3f5")
        self.table.grid(row=1, column=0, sticky="nsew")
        bar = ttk.Scrollbar(editor, command=self.table.yview)
        bar.grid(row=1, column=1, sticky="ns")
        self.table.configure(yscrollcommand=bar.set, yscrollincrement=5)
        self.grid_rows = ttk.Frame(self.table)
        self.grid_rows.columnconfigure((0, 1), weight=1, uniform="field")
        window = self.table.create_window(0, 0, anchor="nw", window=self.grid_rows)
        self.table.bind("<Configure>", lambda e: self.table.itemconfigure(window, width=e.width))
        self.grid_rows.bind("<Configure>", lambda _: self.table.configure(scrollregion=self.table.bbox("all")))
        self.layout_bar = ttk.Frame(editor)
        self.align = tk.StringVar(self)
        for text, value in (("左对齐", "left"), ("居中", "center"), ("右对齐", "right")):
            ttk.Radiobutton(self.layout_bar, text=text, value=value, variable=self.align,
                            command=self.set_alignment).pack(side="left")
        self.adjust = tk.BooleanVar(self)
        ttk.Checkbutton(self.layout_bar, text="调整范围", variable=self.adjust,
                        command=self.start_range).pack(side="left", padx=5)
        ttk.Button(self.layout_bar, text="恢复自动", width=9, command=lambda: self.place_text(None)).pack(side="left")
        self.apply = ttk.Button(self.layout_bar, text="应用到同类帧", command=self.apply_frames)

    def file_label(self, name):
        keys = self.data.grouped[name]
        if name in self.dialog.error_files:
            return "无法导入"
        if self.data.library.guard(name) == "partial" or self.data.unconfirmed.get(name) or any(
                self.needs_review(k) for k in keys):
            return "待确认"
        if any(k in self.edits for k in keys) or name in self.widths or any(
                self.placements.get(k) != self.data.placements.get(k) for k in keys):
            return "未保存"
        return "已填译文" if all(self.data.values[k] != self.data.assets[k]["text"] for k in keys) else "待翻译"

    def needs_review(self, key):
        return self.data.needs_review(key, self.value(key), self.placements)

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

    def filter(self, preferred=None):
        if self.filter_job:
            self.after_cancel(self.filter_job)
            self.filter_job = None
        mode, kind = self.folder.get(), self.kind.get()
        query = self.query.get().strip().casefold()
        rows = []
        candidates = []
        for name, keys in self.data.grouped.items():
            category = PICTURE_TYPES[self.data.assets[keys[0]]["picture_type"]]
            if mode not in ("全部图片", category):
                continue
            if query and query not in name.casefold() and query not in self.data.file_names.get(name, "").casefold():
                hit = next((k for k in keys if query in self.data.search_terms[k] or query in self.value(k).casefold()), None)
                if hit is not None:
                    self.choices[name] = hit
                elif not any(query in c["text"].casefold() for c in self.data.library.records[name].get("candidates", ())):
                    continue
            candidates.append(name)
            label = self.file_label(name)
            if kind not in ("全部状态", label):
                continue
            rows.append((name, label, label == "无法导入"))
        if self.pin.get():
            rows.sort(key=lambda row: not row[2])
        self.key = None
        self.display_files(rows, preferred or (None if self.pin.get() else self.name))
        self.candidates = set(candidates)
        if self.pin.get() or kind in ("无法导入", "待确认"):
            self.to_check = (n for n in candidates if n not in self.checked)
            if not self.validating:
                self.after_idle(self.check_next)
        else:
            self.to_check = iter(())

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
                    self.set_issues(name, [(next(iter(inputs[0])), 0, 0, str(exc))])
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
        self.layout_bar.grid_remove()
        self.adjust.set(False)
        self.info()
        self.head.configure(text=self.data.file_names.get(name, name))
        self.populate()
        self.preview(fit=True)

    def populate(self):
        for child in self.grid_rows.winfo_children():
            child.destroy()
        self.rows.clear()
        self.table.yview_moveto(0)
        self.editor.grid()
        assets = self.data.assets
        self.hints = self.review_fields()
        keys = sorted(self.data.grouped[self.name], key=lambda k: (assets[k]["y"], assets[k]["x"]))
        self.fields = {k: (self.bounds(k), assets[k]["text"]) for k in keys}
        for i, key in enumerate(keys):
            original, value = assets[key]["text"], self.value(key)
            cells = []
            for col, text in enumerate((original, value)):
                box = tk.Text(self.grid_rows, width=1, height=1, wrap="char", undo=bool(col),
                              relief="flat", padx=7, pady=6, highlightthickness=1, takefocus=bool(col))
                box.grid(row=i, column=col, sticky="nsew")
                box.insert("1.0", text)
                box.edit_reset()
                box.edit_modified(False)
                box.bind("<Configure>", lambda e: self.measure(e.widget))
                box.bind("<Button-1>", lambda _, k=key: self.select(k))
                box.bind("<MouseWheel>", self.scroll)
                if col:
                    box.tag_configure("invalid", background="#ffc8bd", foreground="#741c10")
                    box.bind("<<Modified>>", lambda _, k=key: self.typing(k))
                    box.bind("<FocusIn>", lambda _, k=key: self.select(k))
                    box.bind("<Tab>", lambda _: self.step(1))
                    box.bind("<Shift-Tab>", lambda _: self.step(-1))
                    box.bind("<Control-Return>", lambda _: self.save(advance=True))
                else:
                    box.configure(state="disabled")
                cells.append(box)
            self.rows[key] = cells
            self.style(key)
        key = self.choices.get(self.name)
        if key not in keys:
            key = next((k for k in keys if k in self.problems), keys[0])
        self.select(key)
        self.after_idle(self.see_row)

    def measure(self, cell):
        if cell.winfo_width() < 20:
            return
        lines = cell.count("1.0", "end", "displaylines")
        height = max(1, min(lines[0], 7)) if lines else 1
        if int(cell["height"]) != height:
            cell.configure(height=height)
            self.after_idle(self.see_row)

    def scroll(self, event):
        direction = 1 if event.delta < 0 else -1
        a, b = event.widget.yview()
        if (direction == 1 and b < 1) or (direction == -1 and a > 0):
            event.widget.yview_scroll(direction, "units")
        else:
            self.table.yview_scroll(7*direction, "units")
        return "break"

    def see_row(self):
        if self.key not in self.rows:
            return
        cell = self.rows[self.key][1]
        top, h = self.table.canvasy(0), self.table.winfo_height()
        y, bottom = cell.winfo_y(), cell.winfo_y() + cell.winfo_height()
        if y < top or bottom > top+h:
            self.table.yview_moveto(max(0, min(y, bottom-h+4)) / max(1, self.grid_rows.winfo_height()))

    def style(self, key):
        source, target = self.rows[key]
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
        if before in self.rows:
            self.style(before)
        self.style(key)
        self.fit_check.pack_forget()
        self.layout_button.pack_forget()
        if self.data.assets[key]["kind"] == "banner":
            self.fit_check.pack(side="left")
            self.layout_bar.grid_remove()
        else:
            self.layout_button.pack(side="left", padx=3)
        if before != key:
            self.adjust.set(False)
            if self.layout_bar.winfo_ismapped():
                self.refresh_frames()
        self.align.set(self.placement(key)["align"])
        self.buttons_state()
        self.update_detail()
        self.outline()
        if before != key:
            self.center()
            self.see_row()
        if focus:
            self.rows[key][1].focus_set()

    def selected(self):
        return [self.key] if self.key else []

    def step(self, direction):
        if self.key:
            keys = list(self.rows)
            self.select(keys[(keys.index(self.key)+direction) % len(keys)], focus=True)
        return "break"

    def translate(self):
        if self.key:
            self.select(self.key, focus=True)

    def typing(self, key):
        if key not in self.rows:
            return
        box = self.rows[key][1]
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
        self.view.set("译图")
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
        if self.view.get() != "译图":
            super().preview(fit)
            return
        name = self.name
        inputs = self.inputs(name)
        self.load_preview(lambda: self.data.preview(name, *inputs), name, fit)

    def preview_result(self, result):
        if self.view.get() != "译图":
            return result
        original, rendered, issues = result
        self.set_issues(self.name, issues)
        return rendered or original, ""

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
            for k in self.rows:
                self.style(k)
            self.update_detail()
        label = self.file_label(name)
        if not self.files.exists(name) and name in self.candidates and self.kind.get() == label:
            self.visible.append(name)
            self.files.insert("", "end", iid=name, text=name.rsplit("/", 1)[-1])
            self.count.configure(text=f"{len(self.visible)} 张图片")
            if not self.name:
                self.files.selection_set(name)
                self.files.focus(name)
        if self.files.exists(name):
            self.files.item(name, values=(label,), tags=("pending",) if bad else ())
            if self.pin.get() and bad and not was_bad:
                self.files.move(name, "", 0)
                self.visible.remove(name)
                self.visible.insert(0, name)
        if was_bad != bad:
            self.dialog.update_tabs()

    def update_detail(self):
        issues = self.problems.get(self.key)
        self.detail.configure(cursor="hand2" if self.name in self.dialog.error_files else "")
        if issues:
            self.detail.configure(text=issues[0][2], foreground="#9c291c")
        elif self.name in self.dialog.error_files:
            self.detail.configure(text="其他区域无法导入", foreground="#9c291c")
        elif self.hints:
            state = status(self.data, self.name, self.dialog.error_files)
            label = LABEL[state] if state in PENDING else LABEL["hint"]
            self.detail.configure(text=f"{len(self.rows)} 项    {label} {len(self.hints)}", foreground="#9c491c",
                                  cursor="hand2")
        else:
            region = self.data.assets[self.key]
            frame = f'帧 {region["frame"]}    ' if region.get("frame") else ""
            note = "拖动边框调整范围" if self.adjust.get() else "待确认" if self.needs_review(self.key) else ""
            self.detail.configure(text=f"{frame}{len(self.rows)} 项    {note}", foreground="")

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
        px, py = picture_pixel_origin(r)
        if (self.adjust.get() and key == self.key) or (self.view.get() == "译图" and
                (key in self.placements or self.value(key) != r["text"])):
            l, t, right, bottom = self.placement(key)["bounds"]
        else:
            l, t, right, bottom = x, y, x+r["width"], y+r["height"]
        if self.image and self.view.get() == "译图" and self.fit.get() and r["kind"] == "banner":
            right = self.image.width / s - x
        return [l*s+px, t*s+py, right*s+px, bottom*s+py]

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
        origin = picture_pixel_origin(region)
        point = self.point(event)
        for i in self.handle:
            lo, hi = (limits[i], bounds[i+2]-1) if i < 2 else (bounds[i-2]+1, limits[i])
            value = round((point[i%2]-origin[i%2])/region["scale"])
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
        if "text_space" in r and "center_layout" not in r:
            return {**value, "bounds": r["text_space"]}
        return value

    def toggle_layout(self):
        if self.layout_bar.winfo_ismapped():
            self.layout_bar.grid_remove()
            self.adjust.set(False)
            self.outline()
            self.update_detail()
        else:
            self.layout_bar.grid(row=2, column=0, sticky="w", pady=(4, 0))
            self.refresh_frames()

    def refresh_frames(self):
        self.apply.pack_forget()
        if self.image and self.data.assets[self.key].get("frame") and self.matching_frames():
            self.apply.pack(side="left", padx=4)

    def start_range(self):
        if self.adjust.get():
            self.hide.set(False)
            self.dialog.hidden_boxes.discard(self.name)
            if self.view.get() != "译图":
                self.view.set("译图")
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
        fw, fh = self.image.width // cols // r["scale"], self.image.height // rows // r["scale"]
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
        self.save_btn.state(["!disabled" if self.dirty() or self.key in self.data.conflicts else "disabled"])
        self.next_btn.state(["!disabled" if self.name and len(self.visible) > 1 else "disabled"])
        if self.name:
            self.files.item(self.name, values=(self.file_label(self.name),))

    def save(self, advance=False):
        if self.key in self.data.conflicts:
            self.edits[self.key] = self.value(self.key)
        if self.dirty():
            changed = {k for k in self.placements.keys() | self.data.placements.keys()
                       if self.placements.get(k) != self.data.placements.get(k)}
            names = {self.data.assets[k]["file"] for k in changed | self.edits.keys()} | self.widths.keys()
            try:
                self.data.save(self.edits, self.widths, self.placements)
            except (OSError, ValueError, RuntimeError, KeyError) as exc:
                self.info(str(exc), True)
                return False
            for k, text in self.edits.items():
                self.data.search_terms[k] = self.data.search_pair(self.data.assets[k]["text"], text)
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
                name = self.visible[pos+1]
                self.files.selection_set(name)
                self.files.focus(name)
                self.files.see(name)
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
    def __init__(self, panel, encoding, language, focus_file=None, *, subtype="picture", import_warnings=None, result=False):
        super().__init__(panel)
        self.panel, self.subtype = panel, subtype
        self.title("图片翻译")
        self.geometry("1140x720")
        self.minsize(820, 500)
        self.transient(panel.winfo_toplevel())
        self.grab_set()
        self.protocol("WM_DELETE_WINDOW", self.close)
        self.model = self.review = self.proof = self.current = None
        self.hidden_boxes = set()
        self.page = None
        self.columnconfigure(0, weight=1)
        self.rowconfigure(1, weight=1)
        self.mode = tk.StringVar(self)
        self.nav = {}
        bar = ttk.Frame(self, padding=(6, 4))
        bar.grid(row=0, column=0, sticky="ew")
        for value, label in (("translate", "译文校对"), ("pending", "待处理"), ("all", "全部素材"), ("check", "导入检查")):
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
        job = executor.submit(PictureTranslations, panel.project, encoding, language)
        executor.shutdown(wait=False)

        def ready():
            if not job.done():
                self.after(35, ready)
                return
            try:
                data = job.result()
            except (OSError, ValueError, KeyError, RuntimeError) as exc:
                loading.configure(text=str(exc))
                return
            loading.destroy()
            self.install(data, import_warnings)
            key = focus_file if focus_file in data.values else None
            name = data.assets[key]["file"] if key else focus_file
            page = "translate" if data.grouped and panel.project.readable else "all"
            if result:
                page = "pending" if panel.project.readable and data.library.pending() else "all"
            elif name in data.library.records and name in (import_warnings or {}):
                page = "pending"
            self.show(page, name, key)
        self.after(15, ready)

    def install(self, model, warnings=None):
        if self.proof:
            self.proof.stop()
            self.proof.destroy()
            self.proof = None
        if self.panel.project is not model.project:
            self.panel.project = model.project
            self.panel.recount()
        self.model = model
        self.problems = model.known_problems.copy()
        for key, message in {**(warnings or {}), **model.conflicts}.items():
            if key in model.values:
                self.problems.setdefault(key, [(0, 0, message)])
        self.error_files = {model.assets[k]["file"] for k in self.problems if k in model.assets}
        self.update_tabs()

    def update_tabs(self):
        names = self.model.library.records
        count = sum(status(self.model, name, self.error_files) in PENDING for name in names)
        self.nav["pending"].configure(text=f"待处理 {count}" if count else "待处理")
        self.nav["all"].configure(text=f"全部素材 {len(names)}")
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
        self.panel.refresh()
