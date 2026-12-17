"""Picture workflow for the native editor. Project writes stay in PictureTranslations."""

import base64
import io
from threading import Event
from tkinter import messagebox

from PIL import Image

from core.engines import rm_picture_text as picture
from core.engines.picture.layout import default_placement, manual_placement_limits, placement_limits
from core.tasks.picture_review import SourceEdit, source_bytes, status
from core.tasks.picture_translation import PictureTranslations, preview_error
from core.utils.message_widths import GlyphStream
from ui.picture_review import LABEL, PENDING, PictureBrowser
from ui.desktop_review import ReviewSession

CATEGORIES = ("", "dialogue", "banner", "complex")
FILTERS = ("", "待翻译", "已填译文", "未保存", "待确认", "部分写入", "无法导入")
ALIGNS = ("left", "center", "right")


def encode(image):
    buf = io.BytesIO()
    image.save(buf, format="PNG", compress_level=1)
    return base64.b64encode(buf.getvalue()).decode("ascii")


class PictureController:
    issue_text = PictureBrowser.issue_text

    def __init__(self, panel):
        self.panel = panel
        self.host = panel.host
        self.send = panel.send
        self.data = self.name = self.key = self.image = None
        self.ids = []
        self.stop_event = Event()
        self.preview_id = 0
        self.preview_job = self.timer = None
        self.thumbnails = {}
        self.hidden = set()
        self.choices = {}
        self.drafts, self.widths = {}, {}
        self.saving = self.adjusting = False
        self.edges = []
        self.mode = 2
        self.query, self.category, self.kind, self.pin = "", "", "", False
        self.prefetch = None
        self.pending = 0
        self.review = ReviewSession(self)

    def open(self, result):
        focus = self.panel.picture_focus
        name = focus[1] if focus and focus[0] == self.panel.path else None
        self.panel.picture_focus = None
        project, encoding = self.panel.project, self.panel.picture_output()
        first = not result and project.readable and project.has_picture_entries

        def loaded(data):
            if self.stop_event.is_set():
                return
            self.install(data)
            if not first or not data.grouped:
                self.review.show(1 if result and project.readable and data.library.pending() else 2, name)
                return
            preferred = name
            if name in data.values:
                preferred = data.headers[name]["file"]
                self.choices[preferred] = name
            if not data.remaining:
                self.count_pending()
            self.filter(preferred)
            if data.remaining:
                self.host.background(data.load_remaining, self.merge, self.failed)

        self.host.background(
            lambda: PictureTranslations(
                project, *encoding, initial=(name, "picture") if first else None, initial_count=14
            ),
            loaded,
            self.failed,
        )

    def install(self, data):
        if self.data and self.data.stream:
            self.data.stream.close()
        if self.panel.project is not data.project:
            self.panel.project = data.project
            self.panel.recount()
        self.data = data
        data.stream = GlyphStream(data.encoding, data.game, data.language)
        self.places = data.placements.copy()
        self.checked = set()
        self.to_check = iter(())
        self.validating = False
        self.problems = data.known_problems.copy()
        self.problems.update({k: [(0, 0, v)] for k, v in data.conflicts.items()})
        self.errors = {data.headers[k]["file"] for k in self.problems}

    def proofread(self, name):
        self.review.page = 0
        self.name = None
        self.category = self.kind = self.query = ""
        self.mode = 2
        self.count_pending()
        self.filter(name)

    def failed(self, exc):
        if self.stop_event.is_set():
            return
        self.host.add_log(str(exc), "error")
        if self.data:
            self.send("failed", text=str(exc))
        else:
            self.close()

    def merge(self, other):
        if self.stop_event.is_set():
            return
        self.data.merge_remaining(other)
        self.problems.update(other.known_problems)
        self.problems.update({k: [(0, 0, v)] for k, v in other.conflicts.items()})
        self.errors = {self.data.headers[k]["file"] for k in self.problems}
        self.count_pending()
        self.filter(self.name)
        self.prefetch_next()

    def count_pending(self):
        self.pending = sum(status(self.data, n, self.errors) in PENDING for n in self.data.library.records)

    def label(self, name):
        m = self.data
        if m.library.guard(name) == "partial":
            return "待确认"
        if name in self.errors:
            return "部分写入" if m.library.records[name].get("result", [""])[0] == "mixed" else "无法导入"
        keys = m.grouped[name]
        if name in self.widths or any(
            k in self.drafts or self.places.get(k) != m.placements.get(k) for k in keys
        ):
            return "未保存"
        return "已填译文" if all(m.values[k] != m.headers[k]["text"] for k in keys) else "待翻译"

    def filter(self, preferred=None):
        m, q = self.data, self.query
        items = []
        candidates = []
        inspect = self.pin or self.kind in ("无法导入", "部分写入", "待确认")
        for name, keys in m.grouped.items():
            if self.category and m.headers[keys[0]]["picture_type"] != self.category:
                continue
            if q and q not in name.casefold() and q not in m.file_names.get(name, "").casefold():
                hit = next((k for k in keys if q in m.search_text(k) or q in self.value(k).casefold()), None)
                if hit:
                    self.choices[name] = hit
                elif not any(
                    q in r["text"].casefold() for r in m.library.records[name].get("candidates", ())
                ):
                    continue
            if inspect and name not in self.checked:
                candidates.append(name)
            label = self.label(name)
            if not self.kind or self.kind == label:
                items.append([name, name.rsplit("/", 1)[-1], label, name in self.errors])
        if self.pin:
            items.sort(key=lambda row: not row[3])
        self.visible = [i[0] for i in items]
        index = self.visible.index(preferred) if preferred in self.visible else 0 if items else -1
        self.send(
            "photo_list",
            items=items,
            current=index,
            complete=not m.remaining,
            page=0,
            readable=m.project.readable,
            all=len(m.library.records),
            pending=self.pending,
        )
        if index < 0:
            self.name = self.key = None
            self.ids = []
            self.preview_id += 1
        else:
            name = self.visible[index]
            if name != self.name or (q and self.choices.get(name) != self.key):
                self.choose(name)

        self.to_check = iter(candidates)
        self.check_next()

    def set_issues(self, name, issues):
        self.checked.add(name)
        old = name in self.errors
        for key in self.data.grouped[name]:
            self.problems.pop(key, None)
            if key in self.data.conflicts and key not in self.drafts:
                self.problems[key] = [(0, 0, self.data.conflicts[key])]
        for key, line, col, reason in issues:
            self.problems.setdefault(key, []).append((line, col, reason))
        bad = any(k in self.problems for k in self.data.grouped[name])
        if old != bad:
            if bad:
                self.errors.add(name)
            else:
                self.errors.discard(name)
            self.count_pending()
        return old != bad

    def check_next(self):
        # Leave the other workers available for the selected picture.
        if self.validating or self.review.page or self.saving or self.stop_event.is_set():
            return
        name = next((n for n in self.to_check if n != self.name and n not in self.checked), None)
        if not name:
            return
        data = self.data
        inputs = self.inputs(name)
        self.validating = True

        def done(result):
            if self.stop_event.is_set() or self.data is not data:
                return
            self.validating = False
            if self.review.page or self.saving:
                return
            if result and name != self.name and inputs == self.inputs(name):
                if self.set_issues(name, result[2]):
                    self.filter(self.name)
                    return
            self.check_next()

        def failed(exc):
            done((None, None, [(next(iter(inputs[0])), 0, 0, preview_error(exc))]))

        self.host.background(lambda: data.preview(name, *inputs, stop_event=self.stop_event), done, failed)

    def thumbnail(self, name):
        if name not in self.data.library.records or name in self.thumbnails:
            return

        def read():
            if self.stop_event.is_set():
                return None
            im = picture.load_image(source_bytes(self.data, name)).convert("RGBA")
            im.thumbnail((64, 38), Image.Resampling.NEAREST)
            return encode(im)

        def ready(png):
            self.thumbnails.pop(name, None)
            if png and not self.stop_event.is_set():
                self.send("photo_thumb", name=name, png=png)

        self.thumbnails[name] = self.host.background(read, ready, lambda _: ready(None))

    def value(self, key):
        return self.drafts.get(key, self.data.values[key])

    def dirty(self):
        return bool(self.drafts or self.widths or self.places != self.data.placements)

    def inputs(self, name):
        keys = self.data.grouped[name]
        return (
            {k: self.value(k) for k in keys},
            self.widths.get(name, self.data.fit[name]),
            {k: self.places[k] for k in keys if k in self.places},
        )

    def choose(self, name):
        if name not in self.data.grouped:
            return
        self.name = name
        self.image = None
        self.adjusting = False
        self.edges = []
        assets = self.data.assets
        self.ids = sorted(self.data.grouped[name], key=lambda k: (assets[k]["y"], assets[k]["x"]))
        key = self.choices.get(name)
        if key not in self.ids:
            key = next((k for k in self.ids if k in self.problems), self.ids[0])
        self.key = self.choices[name] = key
        self.frame_matches = self.matching_frames()
        self.rows()
        self.render(reset=True)

    def placement(self, key):
        if key in self.places:
            return self.places[key]
        region = self.data.assets[key]
        setting = default_placement(region)
        if self.image and (box := self.image.info.get("expanded_bounds", {}).get(key)):
            return {**setting, "bounds": box}
        if "text_space" in region and "center_layout" not in region:
            return {**setting, "bounds": region["text_space"]}
        return setting

    def detail(self, key):
        if key in self.problems:
            return self.issue_text(str(self.problems[key][0][-1]))
        if self.name in self.errors:
            return "其他区域无法导入"
        hints = self.data.library.records[self.name].get("candidates", ())
        if hints:
            state = status(self.data, self.name, self.errors)
            label = LABEL[state] if state in PENDING else LABEL["hint"]
            return f"{len(self.ids)}项，{label}{len(hints)}处"
        frame = self.data.assets[key].get("frame")
        prefix = f"第{frame}帧，" if frame else ""
        note = "，拖动边框调整范围" if self.adjusting else ""
        return f"{prefix}{len(self.ids)}项{note}"

    def rows(self):
        cells = []
        for k in self.ids:
            r = self.data.assets[k]
            value = self.value(k)
            cells.append(
                dict(
                    id=k,
                    original=r["text"],
                    value=value,
                    align=ALIGNS.index(self.placement(k)["align"]),
                    lines=min(7, 1 + max(value.count("\n"), r["text"].count("\n"))),
                    invalid=k in self.problems,
                    detail=self.detail(k),
                    banner=r["kind"] == "banner",
                )
            )
        self.send(
            "photo_rows",
            name=self.name,
            filename=self.data.file_names.get(self.name, self.name),
            rows=cells,
            active=self.ids.index(self.key),
            hidden=self.name in self.hidden,
            fit=self.widths.get(self.name, self.data.fit[self.name]),
            dirty=self.dirty() or self.key in self.data.conflicts,
        )

    def bounds(self, key):
        r = self.data.assets[key]
        scale = r["scale"]
        if (self.adjusting and self.key == key) or (
            self.mode == 2 and (key in self.places or self.value(key) != r["text"])
        ):
            box = self.placement(key)["bounds"]
        else:
            box = [r["x"], r["y"], r["x"] + r["width"], r["y"] + r["height"]]
        bounds = [v * scale for v in box]
        if (
            self.image
            and self.mode == 2
            and self.widths.get(self.name, self.data.fit[self.name])
            and r["kind"] == "banner"
        ):
            bounds[2] = self.image.width - r["x"] * scale
        return [*bounds, key in self.problems]

    def info(self, png=None, reset=False, notice=""):
        if not self.key:
            return
        self.send(
            "photo_preview" if png else "photo_info",
            name=self.name,
            png=png,
            reset=reset,
            boxes=[self.bounds(k) for k in self.ids],
            detail=self.detail(self.key),
            apply=bool(self.frame_matches),
            notice=notice,
            fit=self.widths.get(self.name, self.data.fit[self.name]),
            align=ALIGNS.index(self.placement(self.key)["align"]),
            dirty=self.dirty() or self.key in self.data.conflicts,
            pending=self.pending,
            label=self.label(self.name),
            warning=self.name in self.errors,
        )

    def preview(self, name, mode, inputs, nearby=()):
        if self.stop_event.is_set():
            return
        m = self.data
        if mode == 2 and inputs[0]:
            result = m.preview(name, *inputs, nearby=nearby, stop_event=self.stop_event)
            if not result:
                return
            original, rendered, issues = result
            img = rendered or original
        else:
            issues = []
            if mode == 1:
                img = (self.review.edit or SourceEdit(m, name)).cleared()
            else:
                raw = (
                    picture.graphic_path(m.game, m.file_names.get(name, name)).read_bytes()
                    if mode == 3
                    else source_bytes(m, name)
                )
                img = picture.load_image(raw).convert("RGBA")
        return img, encode(img), issues

    def prefetch_next(self):
        if self.review.page or not self.name or self.mode != 2 or self.name not in self.visible:
            return
        i = self.visible.index(self.name) + 1
        if i >= len(self.visible):
            return
        name = self.visible[i]
        inputs = self.inputs(name)
        key = name, inputs, self.data.signature(name)
        if self.prefetch and self.prefetch[0] == key:
            return
        if self.prefetch:
            self.prefetch[1].cancel()
        self.prefetch = key, self.host.pool.submit(self.preview, name, 2, inputs)

    def render(self, reset=False):
        if self.timer:
            self.host.root.after_cancel(self.timer)
            self.timer = None
        if not self.name:
            return
        self.preview_id += 1
        token = self.preview_id
        name, mode = self.name, self.mode
        inputs = self.inputs(name) if name in self.data.grouped else ({}, False, {})
        if self.review.page == 3:
            inputs = (
                {k: self.data.live.get(k, self.data.headers[k]["text"]) for k in inputs[0]},
                name in self.data.settings.get("fit_width", ()),
                inputs[2],
            )
        if self.preview_job:
            self.preview_job.cancel()

        def ready(result):
            if token != self.preview_id or not result or self.stop_event.is_set():
                return
            self.image, png, issues = result
            if self.review.page:
                self.send(
                    "photo_preview",
                    name=name,
                    png=png,
                    reset=reset,
                    notice=self.issue_text(str(issues[0][-1]))
                    if issues and self.review.page != 3
                    else self.review.summary,
                )
                return
            if mode == 2:
                self.set_issues(name, issues)
            self.info(png, reset)
            self.prefetch_next()

        def failed(exc):
            if token == self.preview_id and not self.stop_event.is_set():
                self.send("photo_info", name=name, notice=self.issue_text(preview_error(exc)))

        if (
            not self.review.page
            and mode == 2
            and self.prefetch
            and self.prefetch[0] == (name, inputs, self.data.signature(name))
        ):
            self.preview_job = self.prefetch[1]
            self.prefetch = None
            epoch = self.host.epoch
            self.preview_job.add_done_callback(lambda f: self.host.inbox.put((epoch, f, ready, failed)))
        else:
            self.preview_job = self.host.background(lambda: self.preview(name, mode, inputs), ready, failed)

    def changed(self):
        self.checked.discard(self.name)
        self.preview_id += 1
        self.mode = 2
        self.info()
        if self.timer:
            self.host.root.after_cancel(self.timer)
        self.timer = self.host.root.after(140, self.render)

    def resize(self, x, y):
        if not self.image or not self.edges:
            return
        r = self.data.assets[self.key]
        limits = manual_placement_limits(r, self.image.size)
        setting = self.placement(self.key)
        bounds = list(setting["bounds"])
        for i in self.edges:
            lo, hi = (limits[i], bounds[i + 2] - 1) if i < 2 else (bounds[i - 2] + 1, limits[i])
            bounds[i] = max(lo, min(hi, round((x, y)[i % 2] / r["scale"])))
        self.places[self.key] = {**setting, "bounds": bounds}
        self.changed()

    def matching_frames(self):
        r = self.data.assets[self.key]
        if not r.get("frame"):
            return []
        cols, rows = r["grid"]
        width, height = self.data.library.records[self.name]["size"]
        fw, fh = width // cols // r["scale"], height // rows // r["scale"]
        matches = []
        for k in self.ids:
            other = self.data.assets[k]
            if (
                other.get("frame") == r["frame"]
                or other.get("grid") != r["grid"]
                or other["text"] != r["text"]
                or other["ink"] != r["ink"]
            ):
                continue
            dx, dy = other["x"] - r["x"], other["y"] - r["y"]
            if dx % fw or dy % fh:
                continue
            if [v + (dx, dy)[i % 2] for i, v in enumerate(placement_limits(r))] == placement_limits(other):
                matches.append((k, dx, dy))
        return matches

    def apply_frames(self):
        setting = self.placement(self.key)
        for k, dx, dy in self.frame_matches:
            self.places[k] = {
                **setting,
                "bounds": [v + (dx, dy)[i % 2] for i, v in enumerate(setting["bounds"])],
            }
        self.changed()

    def save(self, advance=False, on_saved=None):
        if self.saving or self.data.remaining:
            return
        if self.key in self.data.conflicts:
            self.drafts[self.key] = self.value(self.key)
        self.saving = True

        def ready(_):
            self.saving = False
            self.drafts.clear()
            self.widths.clear()
            self.panel.recount()
            self.send("photo_saved")
            if on_saved:
                on_saved()
                return
            self.filter(self.name)
            if advance and self.name in self.visible:
                i = self.visible.index(self.name) + 1
                if i < len(self.visible):
                    self.choose(self.visible[i])
                    return
            self.info()

        def failed(error):
            self.saving = False
            self.check_next()
            self.failed(error)

        if self.dirty():
            self.host.background(
                lambda: self.data.save(self.drafts.copy(), self.widths.copy(), self.places.copy()),
                ready,
                failed,
            )
        else:
            ready(None)

    def confirm_close(self):
        if self.review.page:
            return self.review.leave()
        return not self.saving and (
            not self.dirty()
            or messagebox.askyesno(
                "关闭图片翻译",
                "有未保存的修改。确定放弃修改并关闭吗？",
                parent=self.host.root,
                default=messagebox.NO,
            )
        )

    def close(self):
        self.stop()
        self.panel.photos = None
        self.send("picture_closed")

    def switch_page(self, page):
        if self.dirty():
            if messagebox.askokcancel("图片翻译", "保存译文后切换？", parent=self.host.root):
                self.save(on_saved=lambda: self.switch_page(page))
            return
        self.review.show(page, self.name)

    def stop(self):
        self.stop_event.set()
        if self.review.operation:
            self.review.operation.set()
        if self.timer:
            self.host.root.after_cancel(self.timer)
        if self.data and self.data.stream:
            self.data.stream.close()

    def dispatch(self, msg):
        action = msg["action"]
        if action == "close":
            if self.confirm_close():
                self.close()
        elif self.saving or not self.data:
            return
        elif action == "thumbs":
            for name in msg["names"]:
                self.thumbnail(name)
        elif self.review.page and action != "hide":
            self.review.dispatch(msg)
        elif action == "filter":
            self.query = msg["query"].strip().casefold()
            self.category, self.kind = CATEGORIES[msg["category"]], FILTERS[msg["kind"]]
            self.pin = msg["pin"]
            self.filter(None if self.pin else self.name)
        elif action == "choose":
            self.choose(msg["name"])
        elif action == "review":
            self.switch_page(msg["page"])
        elif action == "save":
            self.save(msg["advance"])
        elif not self.name:
            return
        elif action == "select":
            if msg["key"] in self.ids:
                if msg["key"] != self.key:
                    self.adjusting = False
                    self.key = self.choices[self.name] = msg["key"]
                    self.frame_matches = self.matching_frames()
                self.info()
        elif action == "edit":
            k, value = msg["key"], msg["value"]
            if k not in self.ids:
                return
            if value == self.data.values[k] and k not in self.data.conflicts:
                self.drafts.pop(k, None)
            else:
                self.drafts[k] = value
            self.changed()
        elif action == "view":
            self.mode = msg["mode"]
            self.adjusting = False
            self.render(reset=True)
        elif action == "adjust":
            self.adjusting = msg["value"]
            self.mode = 2
            self.info()
            self.render()
        elif action == "hide":
            if msg["value"]:
                self.hidden.add(self.name)
                self.adjusting = False
                if not self.review.page:
                    self.info()
            else:
                self.hidden.discard(self.name)
        elif action == "drag":
            self.edges = msg["edges"]
        elif action == "resize":
            self.resize(msg["x"], msg["y"])
        elif action == "align":
            if msg["index"] < 0:
                self.places.pop(self.key, None)
                self.adjusting = False
            else:
                self.places[self.key] = {**self.placement(self.key), "align": ALIGNS[msg["index"]]}
            self.changed()
        elif action == "fit":
            if self.name in self.widths:
                del self.widths[self.name]
            else:
                self.widths[self.name] = not self.data.fit[self.name]
            self.changed()
        elif action == "apply":
            self.apply_frames()
