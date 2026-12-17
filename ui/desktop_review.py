"""Source correction and import preflight for the Slint picture inspector."""

import json
from collections import Counter
from copy import copy
from threading import Event
from tkinter import filedialog, messagebox

from core.engines.picture.joining import UNKNOWN
from core.engines.picture.selection import bounds, reading
from core.tasks.picture_review import SourceEdit, decide, preflight, status
from core.tasks.picture_translation import PictureTranslations
from core.tasks.translation_progress import ProgressProject
from ui.picture_review import ACTIONS, PENDING, picture_report
from ui.picture_review import LABEL as REPORT_LABELS

# UI wording follows the frozen desktop. Keep exported report values independent.
LABEL = {
    **REPORT_LABELS,
    "suggested": "重扫差异",
    "replaced": "待补译",
    "missing-reference": "缺少引用",
    "single-cell": "独立字格",
    "empty": "未检出",
    "hint": "有线索",
    "partial": "疑似缺项",
    "invalid-grid": "分帧冲突",
    "grid-size": "帧尺寸不符",
    "changed": "原件已变",
    "external": "待外修",
    "unscanned": "未扫描",
    "conflict": "引用冲突",
    "no-original": "缺少原件",
}


class ReviewSession:
    def __init__(self, editor):
        self.editor = editor
        self.send = editor.send
        self.page = 0
        self.edit = self.box = None
        self.fields = {}
        self.chosen = []
        self.multi = set()
        self.original = self.text = ""
        self.plan = {}
        self.summary = ""
        self.restore = False
        self.operation = None
        self.errors = {}
        self.filters = ["", 0, 0]

    @property
    def data(self):
        return self.editor.data

    def dirty(self):
        return bool(self.edit and self.edit.history) or self.original != self.text

    def leave(self):
        if self.operation:
            return False
        if self.dirty() and not messagebox.askyesno(
            "图片翻译", "放弃尚未保存的校正？", parent=self.editor.host.root, default=messagebox.NO
        ):
            return False
        self.edit = self.box = None
        self.text = self.original = ""
        return True

    def show(self, page, name):
        self.focus_key = self.editor.key if not self.page and page == 2 else None
        self.page = page
        self.summary = ""
        self.plan = {}
        self.restore = False
        self.multi.clear()
        self.filters = ["", 0, 0]
        self.errors = {k: items[0][-1] for k, items in self.editor.problems.items() if items}
        self.refresh(name)
        if page == 3:
            self.check()

    def refresh(self, preferred):
        self.states = {n: status(self.data, n, self.editor.errors) for n in self.data.library.records}
        self.directories = ["全部目录", *sorted({n.rpartition("/")[0] or "Picture" for n in self.states})]
        labels = [LABEL[s] for s in dict.fromkeys(self.states.values()) if self.page == 2 or s in PENDING]
        if (
            self.page == 2
            and LABEL["hint"] not in labels
            and any(r.get("candidates") for r in self.data.library.records.values())
        ):
            labels.append(LABEL["hint"])
        self.categories = ["全部状态", *(ACTIONS.values() if self.page == 3 else dict.fromkeys(labels))]
        self.editor.pending = sum(v in PENDING for v in self.states.values())
        self.filter(preferred)

    def filter(self, preferred):
        q, folder, kind = self.filters
        if folder >= len(self.directories):
            folder = 0
        if kind >= len(self.categories):
            kind = 0
        self.filters = [q, folder, kind]
        rows = []
        order = PENDING if self.page == 1 else ()
        m = self.data
        for name in sorted(
            self.states,
            key=lambda n: (order.index(self.states[n]) if self.states[n] in order else len(order), n),
        ):
            state = self.states[name]
            if order and state not in order:
                continue
            if folder and self.directories[folder] != (name.rpartition("/")[0] or "Picture"):
                continue
            record = m.library.records[name]
            label = ACTIONS[self.plan.get(name, ("none", ""))[0]] if self.page == 3 else LABEL[state]
            if kind and self.categories[kind] == LABEL["hint"] and record.get("candidates"):
                label = LABEL["hint"]
            elif kind and self.categories[kind] != label:
                continue
            if (
                q
                and q not in name.casefold()
                and q not in m.file_names.get(name, "").casefold()
                and not any(q in m.search_text(k) for k in m.grouped.get(name, ()))
                and not any(q in c["text"].casefold() for c in record.get("candidates", ()))
            ):
                continue
            rows.append([name, name.rsplit("/", 1)[-1], label, state in PENDING])
        self.editor.visible = [row[0] for row in rows]
        pos = self.editor.visible.index(preferred) if preferred in self.editor.visible else 0 if rows else -1
        self.send(
            "photo_list",
            items=rows,
            current=pos,
            complete=True,
            pending=self.editor.pending,
            all=len(self.states),
            page=self.page,
            folders=self.directories,
            categories=self.categories,
            folder=folder,
            kind=kind,
            query=q,
            readable=m.project.readable,
            translatable=bool(m.project.readable and m.grouped),
            notice=self.summary,
        )
        if pos >= 0:
            self.choose(self.editor.visible[pos])
        else:
            self.editor.name = None
            self.editor.preview_id += 1
            self.chosen = []
            self.fields.clear()

    def choose(self, name):
        e = self.editor
        e.name = name
        self.multi = {name}
        self.edit = self.box = None
        e.image = None
        action = self.plan.get(name, ("none", ""))[0]
        e.mode = {"write": 2, "mixed": 2, "skip": 3, "keep": 3}.get(action, 0) if self.page == 3 else 0
        self.populate(self.focus_key)
        self.focus_key = None
        e.render(reset=True)

    def populate(self, preferred=None):
        m, name = self.data, self.editor.name
        self.record = self.edit.record if self.edit else m.library.records[name]
        self.entries = self.edit.entries if self.edit else {k: m.assets[k] for k in m.grouped.get(name, ())}
        fields = {k: (bounds(r), reading(r)) for k, r in self.entries.items()}
        fields.update({i: (c["box"], c["text"]) for i, c in enumerate(self.record.get("candidates", ()))})
        self.fields = dict(sorted(fields.items(), key=lambda kv: (kv[1][0][1], kv[1][0][0])))
        if preferred not in self.fields:
            preferred = next((k for k in self.fields if k in self.errors), next(iter(self.fields), None))
            if self.page == 1 and 0 in self.fields and m.library.guard(name) == "partial":
                preferred = 0
        self.select([preferred] if preferred is not None else [])

    def select(self, keys):
        self.box = None
        self.chosen = keys
        self.text = self.original = self.fields[keys[0]][1] if len(keys) == 1 else ""
        self.publish()

    def publish(self):
        e, name, m = self.editor, self.editor.name, self.data
        if not name:
            return
        known = [k for k in self.chosen if isinstance(k, str)]
        refs = sum(len(m.refs.get(k, ())) for k in known)
        hint = len(self.chosen) == 1 and not known
        boxes, rows = [], []
        for k, (box, value) in self.fields.items():
            label = (
                "待核"
                if isinstance(k, int) or self.entries[k].get("cell_review")
                else "新增"
                if self.edit and k in self.edit.added
                else f"{box[0]}, {box[1]}"
            )
            rows.append([label + "   " + value.replace("\n", " "), k in self.chosen, k in self.errors])
            boxes.append([*box, k in self.errors, k in self.chosen, 1 if isinstance(k, int) else 0])
        if self.box:
            boxes.append([*self.box, False, False, 2])
        protected = (
            self.edit.protected if self.edit else m.library.decisions.get(name, {}).get("protected", ())
        )
        boxes.extend([*box, False, False, 3] for box in protected)
        if e.mode != 0:
            boxes = []
        action, reason = self.plan.get(name, self.record.get("result", ("none", "")))
        if self.box:
            detail = "补选文字    等宽字有缺笔时可填入整行原文核对"
        elif self.edit and self.edit.history:
            retired = self.edit.retired
            detail = f"新增 {len(self.edit.added)} 项    撤下 {len(retired)} 项"
            if retired:
                count = sum(len(m.refs.get(k, ())) for k in retired)
                detail += f"    替换 {count} 处引用    旧译文留作参考"
        elif self.page == 3 or reason:
            if len(known) == 1:
                reason = self.errors.get(known[0], reason)
            detail = f"{ACTIONS[action]}    {LABEL.get(reason, reason)}"
        elif not m.project.readable:
            detail = ""
        elif not known:
            detail = (
                "核对高亮处的字"
                if UNKNOWN in self.text
                else "在原图上拖选文字"
                if not self.fields and not self.record.get("issue")
                else ""
            )
        else:
            drafts = m.library.decisions.get(name, {}).get("drafts", {})
            last = next(reversed(drafts.values()), None)
            detail = (f"{refs} 处引用" if refs else "") + (f"    旧稿  {last[1]}" if last else "")
        actions = []
        if m.project.readable and not self.record.get("issue"):
            for key, label, ok in [
                ("add", "补选", bool(self.box) or hint),
                ("split", "拆分", len(known) == len(self.chosen) == 1),
                ("merge", "合并", len(known) == len(self.chosen) > 1),
                ("remove", "撤下", bool(known)),
                ("protect", "保护", bool(self.box) or hint),
                ("undo", "撤销", self.dirty()),
                ("correct", "校正", len(self.chosen) == 1),
                ("translate", "译文校对", name in m.grouped),
            ]:
                if ok or key == "add":
                    actions.append([key, label, ok])
        self.send(
            "photo_review",
            name=name,
            filename=f"{m.file_names.get(name, name)}    {LABEL[self.states[name]]}",
            unscanned=self.states[name] == "unscanned",
            rows=rows,
            boxes=boxes,
            text=self.text,
            actions=actions,
            mode=e.mode,
            editable=m.project.readable and (len(self.chosen) == 1 or bool(self.box)),
            detail=detail,
            hidden=name in e.hidden,
            dirty=self.dirty(),
            notice=self.summary,
        )

    def run(self, fn, done, label, cancellable=False):
        self.operation = Event()
        self.send("photo_operation", active=True, notice=label, cancel=cancellable)

        def finish(value=None, error=None):
            cancelled = self.operation.is_set()
            self.operation = None
            if self.editor.stop_event.is_set():
                return
            self.send(
                "photo_operation", active=False, notice=str(error) if error else self.summary, cancel=False
            )
            if not error and not cancelled:
                done(value)

        self.editor.host.background(fn, finish, lambda exc: finish(error=exc))

    def check(self):
        errors = []

        def ready(plan):
            self.plan = plan
            self.errors = {err.picture_id: str(err) for err in errors}
            counts = Counter(value[0] for value in plan.values())
            self.summary = "    ".join(f"{v} {counts[k]}" for k, v in ACTIONS.items() if k != "none")
            self.filter(self.editor.name)

        self.run(
            lambda: preflight(self.data, self.restore, self.operation, on_overflow=errors.append),
            ready,
            "按已释放脚本检查…",
            True,
        )

    def change(self, op, cursor=0, after=None):
        name, old = self.editor.name, self.edit
        keys = list(self.chosen)

        def work():
            edit = copy(old) if old else SourceEdit(self.data, name)
            if old:
                edit.history = old.history.copy()
                edit.atlases = old.atlases.copy()
            before = set(edit.entries)
            if op == "add":
                edit.select(self.box or self.fields[keys[0]][0], value=self.text if self.box else None)
            elif op == "correct":
                edit.correct(keys[0], self.text)
            elif op == "split":
                left = self.text.encode("utf8")[:cursor].decode("utf8")
                cut = (
                    left.count("\n") + int(not left.endswith("\n") and bool(left))
                    if "\n" in self.original
                    else len(left)
                )
                edit.regroup(keys, split=cut)
            elif op == "merge":
                edit.regroup(keys)
            elif op == "remove":
                edit.remove(keys)
            elif op == "protect":
                edit.protect(self.box or self.fields[keys[0]][0])
            elif op in ("rescan", "reset"):
                edit.suggest()
                if op == "reset":
                    edit.protected = []
            return edit, next((k for k in edit.entries if k not in before), None)

        def ready(output):
            self.edit, key = output
            self.editor.mode = 0
            self.populate(key)
            self.editor.render()
            if after:
                after()

        rescan = op in ("rescan", "reset")
        self.run(work, ready, "重扫中…" if rescan else "核对原帧…", rescan)

    def save(self, advance):
        if not self.data.project.readable or not self.editor.name:
            return
        if self.text != self.original:
            self.change("add" if self.box else "correct", after=lambda: self.save(advance))
            return
        e = self.editor
        i = e.visible.index(e.name)
        target = e.visible[i + 1] if advance and i + 1 < len(e.visible) else e.name
        if not self.dirty():
            self.choose(target)
            return

        def write():
            before = self.data.project
            self.edit.save()
            project = ProgressProject(
                before.game,
                before.works_dir,
                before.encoding,
                source_language=before.source_language,
                picture_session=before.picture_session,
            )
            return PictureTranslations(project, self.data.encoding, self.data.language)

        def ready(model):
            self.edit = None
            e.install(model)
            self.refresh(target)
            if self.page == 3:
                self.check()

        self.run(write, ready, "保存校正…")

    def mark(self, choice):
        names = sorted(self.multi)
        if not names or not self.leave():
            return
        if choice == "use-source" and self.states[names[0]] != "replaced":
            return
        if len(names) > 1:
            if choice not in ("ignore", "keep", "") or any(
                self.data.grouped.get(n)
                or self.data.library.records[n].get("candidates")
                or self.states[n] not in (("ignore", "keep") if not choice else ("empty",))
                for n in names
            ):
                self.send("photo_info", name=self.editor.name, notice="批量标记仅用于无候选的未检出素材")
                return
            if not messagebox.askokcancel(
                "处理素材",
                f"{names[0]} 等 {len(names)} 张图片，{LABEL[choice] if choice else '撤销标记'}？",
                parent=self.editor.host.root,
            ):
                return

        def ready(_):
            self.refresh(names[0])
            if self.page == 3:
                self.check()

        self.run(lambda: decide(self.data, names, choice), ready, "保存标记…")

    def dispatch(self, msg):
        op = msg["action"]
        e = self.editor
        if op == "cancel" and self.operation:
            self.operation.set()
            self.send("photo_operation", active=True, notice="正在取消…", cancel=False)
            return
        if self.operation:
            return
        if op == "filter":
            if self.leave():
                self.filters = [msg["query"].strip().casefold(), msg["category"], msg["kind"]]
                self.filter(e.name)
        elif op == "choose":
            if self.leave():
                self.choose(msg["name"])
            else:
                self.send("photo_reselect", index=e.visible.index(e.name))
        elif op == "multi":
            self.multi.symmetric_difference_update({msg["name"]})
            self.send("photo_multi", names=sorted(self.multi))
        elif op == "review":
            if self.leave():
                if msg["page"] == 0:
                    e.proofread(e.name)
                else:
                    self.show(msg["page"], e.name)
        elif op == "source_select":
            i = msg["index"]
            if 0 <= i < len(self.fields):
                k = list(self.fields)[i]
                self.select(list(dict.fromkeys([*self.chosen, k])) if msg["add"] else [k])
        elif op == "source_box" and e.image and self.data.project.readable:
            l, t, r, b = msg["box"]
            self.box = [
                max(0, round(l)),
                max(0, round(t)),
                min(e.image.width, round(r)),
                min(e.image.height, round(b)),
            ]
            if self.box[2] - self.box[0] < 3 or self.box[3] - self.box[1] < 3:
                self.box = None
                return
            self.text = self.original = ""
            self.chosen = []
            self.publish()
        elif op == "source_text":
            self.text = msg["value"]
        elif op == "view":
            e.mode = msg["mode"]
            self.publish()
            e.render(reset=True)
        elif op == "save":
            self.save(msg["advance"])
        elif op == "undo":
            if self.text != self.original:
                self.text = self.original
                self.publish()
            elif self.edit:
                self.edit.undo()
                self.populate()
        elif op == "translate" and self.leave():
            if self.chosen and isinstance(self.chosen[0], str):
                e.choices[e.name] = self.chosen[0]
            e.proofread(e.name)
        elif op == "mark":
            self.mark(msg["choice"])
        elif op == "restore":
            self.restore = msg["value"]
            self.check()
        elif op == "report":
            path = filedialog.asksaveasfilename(
                parent=e.host.root,
                defaultextension=".json",
                initialfile="图片处理清单.json",
                filetypes=[("JSON", "*.json")],
            )
            if path:
                rows = picture_report(
                    self.data, e.visible, self.states, self.plan, self.errors, self.page == 3
                )
                with open(path, "w", encoding="utf8") as stream:
                    json.dump(rows, stream, ensure_ascii=False, indent=2)
        elif op == "cancel":
            self.populate()
        elif op in ("correct", "rescan", "reset", "add", "merge", "remove", "split", "protect"):
            if op == "reset" and not self.data.library.decisions.get(e.name, {}).get("edited"):
                return
            self.change(op, msg.get("cursor", 0))
