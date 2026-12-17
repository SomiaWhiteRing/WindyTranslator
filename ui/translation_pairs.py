import json
import re
import tkinter as tk
from tkinter import ttk

from .virtual_list import FrameUpdate, RowHeights
from .translation_progress import search_box
from core.engines.picture_blocks import PICTURE_TYPES


class TranslationPairs(tk.Toplevel):
    """Editable translation pairs. Reuse editors across a buffered viewport."""
    def __init__(self, panel, group):
        super().__init__(panel)
        self.panel, self.group = panel, group
        self.title(group)
        self.geometry("900x530")
        self.transient(panel.winfo_toplevel())
        self.grab_set()
        self.rows, self.layout = [], RowHeights([])
        self.widgets, self.boxes, self.marked = {}, {}, set()
        self.pool = {False: [], True: []}
        self.row_width = 0
        self.expanded = set()
        self.attempts = None
        self.spaces, self.only, self.all_marked = (tk.BooleanVar(self) for _ in range(3))
        bar = ttk.Frame(self, padding=6)
        bar.pack(fill="x")
        entry, self.query = search_box(bar, "查找原文、译文、文件或原因", self.refresh)
        entry.pack(side="left", expand=True, fill="x")
        for label, var in [("只看未译或待修正", self.only), ("显示原文空格", self.spaces)]:
            ttk.Checkbutton(bar, text=label, variable=var, command=self.refresh).pack(side="left", padx=4)
        header = ttk.Frame(self, height=23)
        header.pack(fill="x")
        self.mark_all = ttk.Checkbutton(header, variable=self.all_marked, command=self.toggle_all)
        self.mark_all.place(x=8, y=0)
        ttk.Label(header, text="原文").place(x=38, y=1)
        ttk.Label(header, text="译文").place(relx=.45, y=1)
        body = ttk.Frame(self)
        body.pack(fill="both", expand=True)
        self.sheet = tk.Canvas(body, highlightthickness=0, background="white")
        scroll = ttk.Scrollbar(body, command=self.sheet.yview)
        scroll.pack(side="right", fill="y")
        self.sheet.pack(fill="both", expand=True)
        self.redraw = FrameUpdate(self.sheet, self.draw)
        self.redraw.connect(scroll)
        self.bind("<MouseWheel>", lambda e: self.sheet.yview_scroll(-int(e.delta/120)*3, "units"))
        self.batch = ttk.Frame(self, padding=5)
        self.count = ttk.Label(self.batch)
        self.count.pack(side="left")
        self.retry = ttk.Button(self.batch, text="重试所选", command=lambda: self.retry_pairs(self.chosen()))
        self.retry.pack(side="right")
        self.keep = ttk.Button(self.batch, text="保留所选原文", command=lambda: self.save({p:self.project.original(p) for p in self.chosen()}))
        self.keep.pack(side="right", padx=4)
        self.refresh()

    @property
    def project(self):
        return self.panel.project

    def refresh(self):
        p = self.project
        if not p:
            self.destroy()
            return
        for i in list(self.widgets):
            self.release(i)
        only = self.only.get()
        self.eligible = set()
        self.rows, heights = [], []
        query = self.query.get().strip().casefold()
        for pair in self.panel.pairs.get(self.group, ()):
            name, key = pair
            owner = p.owner(pair)
            state = p.state(pair)
            if only and state == "done" and owner not in self.panel.drafts:
                continue
            value = self.panel.drafts.get(owner, p.translation(pair))
            original = p.original(pair)
            if query and query not in f"{name}\n{original}\n{value}\n{p.reason(pair)}".casefold():
                continue
            self.rows.append(pair)
            if state == "issue":
                self.eligible.add(pair)
            lines = max(original.count("\n"), value.count("\n")) + 1
            height = 93 + min(7, lines)*20 + (31 if state == "issue" else 0)
            heights.append(height + (100 if pair in self.expanded else 0))
        self.layout = RowHeights(heights)
        self.sheet.configure(scrollregion=(0, 0, 1, self.layout.total))
        self.batch_state()
        self.draw()

    def chosen(self):
        return self.marked.intersection(self.eligible)

    def batch_state(self):
        self.marked.intersection_update(self.eligible)
        chosen = self.chosen()
        self.all_marked.set(bool(chosen and chosen == self.eligible))
        self.mark_all.state(["alternate" if chosen and chosen != self.eligible else "!alternate",
                             "!disabled" if self.eligible and self.panel.enabled else "disabled"])
        if self.eligible:
            self.batch.pack(fill="x", before=self.sheet.master)
            self.count.configure(text=f"已选 {len(chosen)} 条待修正译文")
            self.retry.state(["!disabled" if self.panel.enabled and any(self.can_retry(p) for p in chosen) else "disabled"])
            self.keep.state(["!disabled" if chosen and self.panel.enabled else "disabled"])
        else:
            self.batch.pack_forget()

    def can_retry(self, pair):
        return not self.panel.fault and self.project.owner(pair) not in self.panel.drafts and "拒绝" not in str(self.project.reason(pair))

    def toggle_all(self):
        self.marked = set() if self.marked == self.eligible else self.eligible.copy()
        self.refresh()

    def retry_pairs(self, pairs):
        self.panel.translate([p for p in pairs if self.can_retry(p)], retry=True)

    def save(self, edits):
        if not self.panel.enabled or self.panel.fault == "busy":
            return
        try:
            from core.config import target_language_code

            app = self.panel.app
            self.project.save(edits, picture_output=(app.get_output_profile(self.project.game)["target_encoding"],
                              target_language_code(app.config.get("translate_config", {}))))
        except (OSError, ValueError, RuntimeError) as error:
            self.panel.app.log_message(str(error), "error")
            return
        for pair in edits:
            self.panel.drafts.pop(self.project.owner(pair), None)
        self.panel.recount()
        self.refresh()

    def release(self, index):
        frame = self.widgets.pop(index)
        if frame.box.edit_modified():
            self.changed(frame)
        self.boxes.pop(frame.pair)
        focus = self.sheet.focus_get()
        if focus and str(focus).startswith(str(frame) + "."):
            self.sheet.focus_set()
        if frame.details:
            frame.details.destroy()
            frame.details = None
        self.sheet.itemconfigure(frame.window, state="hidden")
        self.pool[frame.issue].append(frame)

    def draw(self):
        indices = self.layout.visible(self.sheet)
        width = self.sheet.winfo_width()
        for i in list(self.widgets):
            if i not in indices:
                self.release(i)
        for i in indices:
            if i in self.widgets:
                if width != self.row_width:
                    self.sheet.itemconfigure(self.widgets[i].window, width=width)
                continue
            pair = self.rows[i]
            issue = pair in self.eligible
            pool = self.pool[issue]
            frame = pool.pop() if pool else self.make_row(issue)
            frame.index = i
            self.widgets[i] = frame
            self.fill_row(frame, pair)
            self.sheet.coords(frame.window, 0, self.layout.top(i))
            self.sheet.itemconfigure(frame.window, height=self.layout.heights[i],
                                     width=width, state="normal")
        self.row_width = width

    def make_row(self, issue):
        frame = ttk.Frame(self.sheet, padding=(5, 4), relief="groove", borderwidth=1)
        frame.window = self.sheet.create_window(0, 0, window=frame, anchor="nw", state="hidden")
        frame.issue = issue
        frame.details = None
        frame.columnconfigure(1, weight=4, uniform="pair")
        frame.columnconfigure(2, weight=5, uniform="pair")
        frame.rowconfigure(1, weight=1)
        if issue:
            frame.marked = tk.BooleanVar(frame)

            def mark():
                if frame.marked.get():
                    self.marked.add(frame.pair)
                else:
                    self.marked.discard(frame.pair)
                self.batch_state()

            ttk.Checkbutton(frame, variable=frame.marked, command=mark).grid(row=0, column=0)
        else:
            frame.grid_columnconfigure(0, minsize=25)
        frame.heading = ttk.Label(frame)
        frame.heading.grid(row=0, column=1, sticky="w")
        frame.source = tk.Text(frame, wrap="word", width=1, height=1, borderwidth=0, takefocus=False)
        frame.source.grid(row=1, column=1, sticky="nsew", padx=(0, 6))
        box = frame.box = tk.Text(frame, wrap="word", height=1, width=1, undo=True)
        box.grid(row=1, column=2, sticky="nsew")
        actions = ttk.Frame(frame)
        actions.grid(row=3, column=1, columnspan=2, sticky="ew", pady=2)
        frame.status = ttk.Label(actions)
        frame.status.pack(side="left")

        def undo():
            self.panel.drafts.pop(frame.owner, None)
            self.panel.recount()
            self.refresh()

        frame.save = ttk.Button(actions, text="保存", width=6,
                                command=lambda: self.save({frame.pair: box.get("1.0", "end-1c")}))
        frame.undo = ttk.Button(actions, text="撤销修改", width=9, command=undo)
        frame.save.pack(side="right")
        frame.undo.pack(side="right")
        if issue:
            frame.reason = ttk.Label(frame, foreground="#83502c")
            frame.reason.grid(row=2, column=1, columnspan=2, sticky="ew")
            frame.details_button = ttk.Button(actions, text="上下文和尝试记录",
                                              command=lambda: self.show_details(frame.pair, frame))
            frame.keep = ttk.Button(actions, text="保留原文",
                                    command=lambda: self.save({frame.pair: self.project.original(frame.pair)}))
            frame.retry = ttk.Button(actions, text="重试本条", command=lambda: self.retry_pairs([frame.pair]))
            for button in (frame.details_button, frame.keep, frame.retry):
                button.pack(side="right", padx=2)
        box.bind("<<Modified>>", lambda _: self.changed(frame))
        box.bind("<Control-Return>", lambda _: (frame.save.invoke(), "break")[1])
        return frame

    def fill_row(self, frame, pair):
        p = self.project
        name, key = pair
        frame.pair = pair
        frame.owner = p.owner(pair)
        frame.base = p.translation(pair)
        frame.writable = self.panel.enabled and self.panel.fault != "busy"
        self.boxes[pair] = frame.box
        row = p.source[name][key]
        kind = PICTURE_TYPES.get(row.get("picture_type"), row.get("original_marker", ""))
        frame.heading.configure(text=f"{name}　{kind}")
        original = p.original(pair)
        if self.spaces.get():
            original = original.replace(" ", "·").replace("　", "□")
        value = self.panel.drafts.get(frame.owner, frame.base)
        for box, text in ((frame.source, original), (frame.box, value)):
            box.configure(state="normal")
            box.delete("1.0", "end")
            box.insert("1.0", text)
            box.mark_set("insert", "end-1c")
            box.yview_moveto(0)
            box.edit_reset()
            box.edit_modified(False)
            if box is frame.source or not frame.writable:
                box.configure(state="disabled")
        if frame.issue:
            frame.marked.set(pair in self.marked)
            frame.reason.configure(text=p.reason(pair))
            for button in (frame.keep, frame.details_button):
                button.state(["!disabled" if frame.writable else "disabled"])
        if pair in self.expanded:
            self.details_text(pair, frame)
        self.changed(frame, initial=True)

    def changed(self, frame, initial=False):
        box = frame.box
        if not initial and not box.edit_modified():
            return
        p, pair, owner = self.project, frame.pair, frame.owner
        state = p.state(pair)
        value = box.get("1.0", "end-1c")
        dirty = value != frame.base
        had_draft = owner in self.panel.drafts
        if not initial:
            if dirty:
                self.panel.drafts[owner] = value
            else:
                self.panel.drafts.pop(owner, None)
            box.edit_modified(False)
            if p.source[pair[0]][pair[1]].get("picture_id"):
                for other, peer in self.boxes.items():
                    if other != pair and p.owner(other) == owner and peer.get("1.0", "end-1c") != value:
                        peer.delete("1.0", "end")
                        peer.insert("1.0", value)
        problem = p.validate(pair, value) if dirty or frame.issue else ""
        manual = p.results.get(owner[0], {}).get(owner[1], {}).get("manual")
        label = "未保存" if dirty else {"new":"未译", "issue":"待修正", "pending":"待导入",
                                      "done":"手动已保存" if manual else "已译"}[state]
        if (dirty or frame.issue) and re.search(r"[ぁ-ゖァ-ヺ]", value):
            label += "　含日语假名，请核对后保存。"
        frame.status.configure(text=problem or label)
        frame.save.state(["!disabled" if frame.writable and (dirty or frame.issue) and value.strip()
                          and not problem else "disabled"])
        frame.undo.state(["!disabled" if dirty and frame.writable else "disabled"])
        if frame.issue:
            frame.retry.state(["!disabled" if frame.writable and self.can_retry(pair) else "disabled"])
            if not initial and dirty != had_draft:
                self.batch_state()

    def show_details(self, pair, frame):
        # Expand in the row instead of opening another dialog.
        text = getattr(frame, "details", None)
        index = frame.index
        delta = -100 if text else 100
        if text:
            text.destroy()
            frame.details = None
            self.expanded.discard(pair)
        else:
            self.expanded.add(pair)
            self.details_text(pair, frame)
        self.layout.resize(index, self.layout.heights[index] + delta)
        for i, widget in self.widgets.items():
            self.sheet.coords(widget.window, 0, self.layout.top(i))
            self.sheet.itemconfigure(widget.window, height=self.layout.heights[i])
        self.redraw.request()
        self.sheet.configure(scrollregion=(0,0,1,self.layout.total))

    def details_text(self, pair, frame):
        name, key = pair
        if self.attempts is None:
            self.attempts = {}
            journal = self.project.output.with_name("translation_requests.jsonl")
            if journal.exists():
                with journal.open("rb") as stream:
                    for line in stream:
                        try:
                            row = json.loads(line)
                        except (UnicodeError, ValueError):
                            continue
                        for item in row.get("sources", ()):
                            reason = (row.get("issues") or {}).get(str(item["id"]))
                            if reason:
                                self.attempts.setdefault((row.get("file"), item["original"]), []).append(reason)
        keys = list(self.project.source[name])
        j = keys.index(key)
        previous = keys[j-1] if j else ""
        content = "\n".join(filter(None, [self.project.original((name, previous)) if j else "", self.project.translation((name, previous)),
                              *self.attempts.get(self.project.owner(pair), [str(self.project.reason(pair))])]))
        text = frame.details = tk.Text(frame, height=4, wrap="word")
        text.grid(row=4, column=1, columnspan=2, sticky="ew")
        text.insert("1.0", content)
        text.configure(state="disabled")

    def destroy(self):
        self.panel.editor = None
        super().destroy()
        if self.panel.table.winfo_exists():
            self.panel.recount()
