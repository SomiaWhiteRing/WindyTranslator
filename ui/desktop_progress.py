"""Project operations shared by the Slint progress and translation views."""

import json
import re
from tkinter import ttk

from core.config import target_language_code
from core.engines.picture_blocks import PICTURE_TYPES
from core.tasks.picture_session import PictureSession
from core.tasks.translation_progress import ProgressProject
from ui.translation_progress import TranslationProgress


class ProjectController(ttk.Frame):
    translate = TranslationProgress.translate
    resume = TranslationProgress.resume

    def __init__(self, backend):
        super().__init__(backend.host)
        self.host = backend
        self.app = backend.app
        self.send = backend.send
        self.project = self.last_request = self.picture_focus = self.picture_editor = None
        self.session = PictureSession()
        self.path = self.query = self.raw_query = self.group = self.fault = ""
        self.enabled = True
        self.drafts = {}
        self.pairs = []
        self.request = 0
        self.loading = False
        self.photos = None

    def refresh(self):
        path = self.app.get_game_path()
        self.request += 1
        request = self.request
        if self.path != path:
            self.path = path
            self.session = PictureSession()
            self.stop()
            self.group = self.query = self.raw_query = self.fault = ""
            self.drafts.clear()
            self.picture_focus = self.last_request = None
        self.project = None
        self.loading = bool(path and self.enabled)
        self.send("availability", visible=False, loading=self.loading)
        if not self.loading:
            return
        works = self.app.works_dir
        session = self.session
        language = self.app.config.get("translate_config", {}).get("source_language", "日语")

        def failed(error):
            if request == self.request:
                self.loading = False
                self.host.add_log(str(error), "error")
                self.send("availability", visible=False, loading=False)

        def ready(project):
            if request != self.request or not self.enabled:
                return
            self.loading = False
            self.project = project
            self.fault = "busy" if project.busy else "" if self.fault == "busy" else self.fault
            if getattr(project, "scan_error", ""):
                self.host.add_log(project.scan_error, "warning")
            self.recount()
            if self.group:
                self.list_pairs(self.group)

        def checked(probe):
            if request != self.request:
                return
            self.loading = probe.has_pictures or probe.readable
            self.send("availability", visible=self.loading, loading=self.loading)
            if self.loading:
                if probe.has_pictures:
                    # Load BMP and PNG codecs alongside the project scan. Loading
                    # them on first preview competes with script parsing.
                    from PIL import Image

                    self.host.pool.submit(Image.preinit)
                encoding = self.app.get_output_profile(path)["source_encoding"]
                self.host.background(
                    lambda: ProgressProject(
                        path, works, encoding, source_language=language, picture_session=session
                    ),
                    ready,
                    failed,
                )

        self.host.background(
            lambda: ProgressProject(
                path, works, None, files_only=True, source_language=language, picture_session=session
            ),
            checked,
            failed,
        )

    def activate(self):
        if not self.loading and self.enabled and not self.group and not self.photos:
            self.refresh()

    def show_fault(self, path, kind):
        if self.path == path:
            self.fault = kind
            self.send("fault", kind=kind)

    def search(self, query):
        self.raw_query = query.strip()
        self.query = self.raw_query.casefold()
        self.recount()

    def recount(self):
        p = self.project
        if not p:
            return
        groups = []
        if p.progress:
            hits = set(p.progress.search(self.query)) if self.query else None
            groups = [
                [n, p.labels[n], done, errors, total, available, pending]
                for n, done, errors, total, available, pending in p.progress.summary(set(self.drafts))
                if hits is None or n in hits
            ]
        else:
            for name, pairs in p.groups.items():
                if not pairs:
                    continue
                if (
                    self.query
                    and self.query
                    not in "\n".join(
                        [
                            name,
                            p.labels[name],
                            *(f"{f}\n{p.original((f, k))}\n{p.translation((f, k))}" for f, k in pairs),
                        ]
                    ).casefold()
                ):
                    continue
                states = [p.state(pair) for pair in pairs]
                available = any(
                    state == "new" and p.owner(pair) not in self.drafts for state, pair in zip(states, pairs)
                )
                groups.append(
                    [
                        name,
                        p.labels[name],
                        states.count("done"),
                        states.count("issue"),
                        len(pairs),
                        available,
                        "pending" in states and "new" not in states,
                    ]
                )
        self.send(
            "progress",
            groups=sorted(groups),
            pictures=p.has_pictures,
            missing=bool(p.missing),
            fault=self.fault,
            query=self.raw_query,
            visible=p.readable or p.has_pictures,
        )

    def _submit(self, names):
        p = self.project
        if p.progress:
            owners = p.progress.new_pairs(names)
        else:
            owners = (p.owner(pair) for name in names for pair in p.groups[name] if p.state(pair) == "new")
        self.translate((pair for pair in owners if pair not in self.drafts), owners=True)

    def row(self, i):
        p = self.project
        pair = self.pairs[i]
        name, key = pair
        owner = p.owner(pair)
        item = p.source[name][key]
        kind = PICTURE_TYPES.get(item.get("picture_type"), item.get("original_marker", ""))
        state = p.state(pair)
        value = self.drafts.get(owner, p.translation(pair))
        dirty = owner in self.drafts
        issue = state == "issue"
        problem = p.validate(pair, value) if dirty or issue else ""
        manual = p.results.get(owner[0], {}).get(owner[1], {}).get("manual")
        label = (
            "未保存"
            if dirty
            else {
                "new": "未译",
                "issue": "待修正",
                "pending": "待导入",
                "done": "手动已保存" if manual else "已译",
            }[state]
        )
        if (dirty or issue) and re.search(r"[ぁ-ゖァ-ヺ]", value):
            label += "　含日语假名，请核对后保存。"
        reason = p.reason(pair) if issue else ""
        return dict(
            index=i,
            title=f"{name}　{kind}",
            original=p.original(pair),
            value=value,
            status=problem or label,
            issue=issue,
            dirty=dirty,
            done=state == "done",
            reason=reason,
            retry=issue and not dirty and not self.fault and "拒绝" not in str(reason),
            save=bool((issue or dirty) and value.strip() and not problem and self.fault != "busy"),
        )

    def list_pairs(self, group):
        self.group = group
        self.pairs = self.project.groups.get(group, [])
        self.attempts = None
        self.linked = {}
        for i, pair in enumerate(self.pairs):
            self.linked.setdefault(self.project.owner(pair), []).append(i)
        self.send(
            "pairs",
            group=group,
            rows=[self.row(i) for i in range(len(self.pairs))],
            locked=self.fault == "busy",
        )

    def details(self, i):
        p = self.project
        name, key = self.pairs[i]
        if self.attempts is None:
            self.attempts = {}
            path = p.output.with_name("translation_requests.jsonl")
            if path.is_file():
                with path.open("rb") as file:
                    for line in file:
                        try:
                            row = json.loads(line)
                        except (UnicodeError, ValueError):
                            continue
                        for item in row.get("sources", ()):
                            reason = (row.get("issues") or {}).get(str(item["id"]))
                            if reason:
                                self.attempts.setdefault((row.get("file"), item["original"]), []).append(
                                    reason
                                )
        keys = list(p.source[name])
        pos = keys.index(key)
        text = []
        if pos:
            before = name, keys[pos - 1]
            text.extend((p.original(before), p.translation(before)))
        text.extend(self.attempts.get(p.owner((name, key)), [str(p.reason((name, key)))]))
        self.send("details", index=i, text="\n".join(filter(None, text)))

    def pair_action(self, msg):
        p, action = self.project, msg["action"]
        indices = msg["indices"]
        if not indices or not all(0 <= i < len(self.pairs) for i in indices):
            return
        i = indices[0]
        if action == "details":
            self.details(i)
            return
        owners = {p.owner(self.pairs[j]) for j in indices}
        if action == "retry":
            self.translate([self.pairs[j] for j in indices if self.row(j)["retry"]], retry=True)
            return
        if action in ("edit", "undo"):
            owner = p.owner(self.pairs[i])
            if action == "undo" or msg["value"] == p.translation(owner):
                self.drafts.pop(owner, None)
            else:
                self.drafts[owner] = msg["value"]
        elif action in ("save", "keep") and self.fault != "busy":
            edits = {
                pair: (p.original(pair) if action == "keep" else self.drafts.get(pair, p.translation(pair)))
                for pair in owners
            }
            p.save(edits, picture_output=self.picture_output())
            for pair in edits:
                self.drafts.pop(pair, None)
            self.recount()
        self.send(
            "pair_rows",
            finished=action != "edit",
            rows=[self.row(j) for owner in owners for j in self.linked[owner]],
        )

    def picture_output(self):
        return (
            self.app.get_output_profile(self.path)["target_encoding"],
            target_language_code(self.app.config.get("translate_config", {})),
        )

    def dispatch(self, msg):
        op = msg["op"]
        if op == "pair" and msg["action"] == "close":
            self.group = ""
            self.pairs = []
            self.linked = {}
            self.send("pairs_closed")
            self.recount()
            return
        if not self.project or not self.enabled:
            if op == "pictures":
                self.send("picture_closed")
            return
        if op == "submit":
            self._submit(msg["names"])
        elif op == "pairs":
            self.list_pairs(msg["name"])
        elif op == "pair" and self.group:
            self.pair_action(msg)
        elif op == "pictures":
            if not self.photos:
                from ui.desktop_pictures import PictureController

                self.photos = PictureController(self)
                self.photos.open(msg.get("result", False))
        elif op == "picture" and self.photos:
            self.photos.dispatch(msg)

    def can_close(self):
        return not self.host.root.grab_current() and (not self.photos or self.photos.confirm_close())

    def stop(self):
        if self.photos:
            self.photos.stop()
            self.photos = None
