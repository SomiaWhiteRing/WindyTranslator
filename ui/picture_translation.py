"""Inline PictureText review. Only visible list rows own Tk editors and bitmaps."""

import tkinter as tk
from collections import OrderedDict, deque
from concurrent.futures import ThreadPoolExecutor
from subprocess import SubprocessError
from math import ceil, floor
from queue import Empty, SimpleQueue
from time import monotonic
from threading import Event
from tkinter import messagebox, ttk

from PIL import Image, ImageDraw, ImageTk

from core.engines.picture_blocks import PICTURE_TYPES
from core.engines.rm_picture_text import (
    COLOR, default_placement, manual_placement_limits, picture_pixel_origin, placement_limits,
)
from core.tasks.picture_translation import PictureTranslations

from .translation_progress import picture_type_filter, search_box

VIEW_W, VIEW_H = 320, 80
ZOOM_LEVELS = (0.25, 0.5, 0.75, 1, 1.5, 2, 3, 4, 6, 8)
IMAGE_COLUMN = VIEW_W + 20
ROW_HEIGHT = 172
VISIBLE_RENDERERS = 2
PREVIEW_ERRORS = (OSError, ValueError, RuntimeError, KeyError, SubprocessError)


def columns(frame):
    frame.columnconfigure(0, minsize=IMAGE_COLUMN)
    for col in (1, 2):
        frame.columnconfigure(col, weight=1, uniform="text")


class PictureRow(ttk.Frame):
    def __init__(self, dialog, name):
        super().__init__(dialog.sheet, padding=(6, 3))
        self.dialog = dialog
        self.layout_bar = None
        self.align_var = tk.StringVar(self)
        columns(self)
        self.title_label = title = ttk.Label(self, width=1, anchor="w")
        title.grid(row=0, column=0, sticky="ew", padx=(3, 6))
        self.title_font = ttk.Style(title).lookup("TLabel", "font") or "TkDefaultFont"
        self.title_measure = None
        title.bind("<Configure>", lambda e: self.fit_title(e.width))
        for widget in (self, title):
            widget.bind("<ButtonPress-1>", dialog.drag_start)
            widget.bind("<B1-Motion>", dialog.drag_list)
        self.notebook = ttk.Notebook(self)
        self.notebook.grid(row=1, column=0, sticky="w", padx=2)
        self.canvases = []
        for tab in ("原图", "译图"):
            canvas = tk.Canvas(
                self.notebook,
                width=VIEW_W,
                height=VIEW_H,
                borderwidth=0,
                highlightthickness=0,
                background="#e7e9e7",
                cursor="hand2",
            )
            self.notebook.add(canvas, text=tab)
            canvas.bind("<ButtonPress-1>", self.pan_start)
            canvas.bind("<B1-Motion>", self.pan)
            canvas.bind("<ButtonRelease-1>", self.pan_end)
            canvas.bind("<MouseWheel>", self.wheel_picture)
            if canvas.tk.call("tk", "windowingsystem") == "x11":
                canvas.bind("<Button-4>", self.wheel_picture)
                canvas.bind("<Button-5>", self.wheel_picture)
            self.canvases.append(canvas)
        self.notebook.bind("<MouseWheel>", lambda _: "break")
        self.notebook.bind("<<NotebookTabChanged>>", self.switch_tab)

        self.region_select = ttk.Combobox(self, state="readonly", width=16, postcommand=self.region_choices)
        self.region_select.bind("<<ComboboxSelected>>", self.switch_region)
        ttk.Button(self, text="校正原文", padding=(5, 0), width=8,
                   command=lambda: dialog.show("all", self.name, self.key)).grid(row=0, column=1, sticky="e", padx=4)
        self.fit = tk.BooleanVar(self)
        self.check = ttk.Checkbutton(
            self,
            text="随文本宽度决定图片大小",
            variable=self.fit,
            command=self.fit_changed,
        )
        self.boxes = []
        for col in (1, 2):
            frame = ttk.Frame(self)
            frame.grid(row=1, column=col, sticky="nsew", padx=3, pady=2)
            box = tk.Text(
                frame,
                width=1,
                height=4,
                wrap="char",
                undo=col == 2,
                borderwidth=1,
                relief="solid",
                highlightthickness=0,
                padx=5,
                pady=3,
            )
            bar = ttk.Scrollbar(frame, command=box.yview)
            bar.pack(side="right", fill="y")
            box.configure(yscrollcommand=bar.set)
            box.pack(fill="both", expand=True)
            box.bind("<MouseWheel>", self.wheel_text)
            self.boxes.append(box)
        self.boxes[1].tag_configure(
            "invalid", background="#ffc8bd", foreground="#741c10"
        )
        self.boxes[1].bind("<<Modified>>", self.edited)
        self.boxes[1].bind("<FocusIn>", lambda _: self.dialog.focus_key(self.key))
        self.status = ttk.Label(self, foreground="#9c291c", anchor="w")
        self.status.bind("<Button-1>", self.locate_issue)
        self.status.grid(row=2, column=0, columnspan=3, sticky="ew", padx=3)
        ttk.Separator(self).grid(
            row=3, column=0, columnspan=3, sticky="sew", pady=(2, 0)
        )
        self.rowconfigure(3, weight=1)
        self.bind_image(name)

    def fit_title(self, width):
        if self.title_measure == (width, self.full_title):
            return
        self.title_measure = width, self.full_title
        def fits(text):
            return self.tk.call("font", "measure", self.title_font, "-displayof", self, text) <= width - 2

        title = self.full_title
        if not fits(title):
            lo, hi = 0, len(title)
            while lo < hi:
                mid = (lo + hi + 1) // 2
                if fits(title[:mid] + "…"):
                    lo = mid
                else:
                    hi = mid - 1
            title = title[:lo] + "…"
        self.title_label.configure(text=title)

    def bind_image(self, name):
        self.name = name
        self.region_keys = self.dialog.visible_keys[name]
        choice = self.dialog.region_choice.get(name)
        self.key = choice if choice in self.region_keys else self.region_keys[0]
        if self.dialog.issues_first.get() and self.dialog.problems.get(self.region_keys[0]) and not self.dialog.problems.get(self.key):
            self.key = self.region_keys[0]
        region = self.dialog.model.assets[self.key]
        self.full_title = f"{PICTURE_TYPES[region['picture_type']]}　{name}"
        self.fit_title(self.title_label.winfo_width())
        self.tab = self.dialog.tabs.get(name, 1)
        self.notebook.select(self.tab)
        self.zoom = self.dialog.zooms.get(name, 1)
        self.images = (None, None)
        self.thumbnail_photo = None
        self.selected = self.adjusting = False
        self.handle = None
        if self.layout_bar is not None:
            self.layout_bar.destroy()
            self.layout_bar = None
        self.status.grid(row=2, column=0, columnspan=3, sticky="ew", padx=3)
        self.fit.set(self.dialog.widths[name])
        if region["kind"] == "banner":
            self.check.grid(row=0, column=2, sticky="e", padx=4)
        else:
            self.check.grid_remove()
        if len(self.region_keys) > 1:
            self.region_select.grid(row=0, column=1, sticky="w", padx=4)
        else:
            self.region_select.grid_remove()
        self.draw()
        self.load_text()

    def destroy(self):
        # Virtual rows can become cyclic garbage while the renderer is running.
        # Release Tcl-owned image and variable handles on the Tk thread.
        super().destroy()
        self.photo = self.thumbnail_photo = self.fit = self.align_var = None
        self.images = (None, None)

    def load_text(self):
        for i, text in enumerate(
            (self.dialog.model.assets[self.key]["text"], self.dialog.texts[self.key])
        ):
            box = self.boxes[i]
            box.configure(state="normal")
            box.delete("1.0", "end")
            box.insert("1.0", text)
            box.edit_modified(False)
            if i == 0:
                box.configure(state="disabled")
            else:
                box.edit_reset()
        self.mark()

    def switch_region(self, _):
        self.select_region(self.region_keys[self.region_select.current()])
        self.dialog.focus_key(self.key)

    def select_region(self, key):
        self.edited()
        self.key = key
        self.close_layout()
        self.selected = True
        self.dialog.region_choice[self.name] = self.key
        self.load_text()
        self.draw(reset=True)

    def edited(self, _=None):
        box = self.boxes[1]
        if box.edit_modified():
            box.edit_modified(False)
            value = box.get("1.0", "end-1c")
            if value != self.dialog.texts[self.key]:
                self.dialog.texts[self.key] = value
                if self.tab == 0:
                    self.notebook.select(1)
                self.dialog.focus_key(self.key)
                self.dialog.changed(self.name, texts=(self.key,))

    def fit_changed(self):
        self.dialog.widths[self.name] = self.fit.get()
        self.dialog.changed(self.name, fit=True)

    def region_label(self, key):
        region = self.dialog.model.assets[key]
        frame = f"帧 {region['frame']} · " if region.get("frame") else ""
        label = COLOR.sub("", region["text"]).partition("\n")[0][:18]
        if self.dialog.problems.get(key):
            label += " · 无法导入"
        elif self.review(key):
            label += " · 待确认"
        return frame + label

    def region_choices(self):
        self.region_select.configure(values=[self.region_label(k) for k in self.region_keys])
        self.region_select.current(self.region_keys.index(self.key))

    def mark(self):
        issues = self.dialog.problems.get(self.key, ())
        if len(self.region_keys) > 1:
            self.region_select.set(self.region_label(self.key))
        box = self.boxes[1]
        box.tag_remove("invalid", "1.0", "end")
        lines = self.dialog.texts[self.key].split("\n")
        for n, col, _ in issues:
            if 1 <= n <= len(lines):
                cursor = 0
                for _ in range(col):
                    while match := COLOR.match(lines[n - 1], cursor):
                        cursor = match.end()
                    cursor += 2 if lines[n - 1].startswith("\\\\", cursor) else 1
                while match := COLOR.match(lines[n - 1], cursor):
                    cursor = match.end()
                box.tag_add("invalid", f"{n}.{cursor}", f"{n}.end+1c")
        other = any(
            self.dialog.problems.get(k) for k in self.region_keys if k != self.key
        )
        self.status.configure(
            text=issues[0][2]
            if issues
            else "其他区域无法导入"
            if other
            else "拖动边框调整范围"
            if self.adjusting
            else ""
        )
        box.configure(background="#fff3f0" if issues else "white")

    def switch_tab(self, _):
        tab = self.notebook.index("current")
        if tab != self.tab:
            self.tab = tab
            self.dialog.tabs[self.name] = tab
            self.draw()

    def draw(self, reset=False, anchor=None):
        self.photo = self.thumbnail_photo = None
        for canvas in self.canvases:
            canvas.delete("all")
        image = self.images[self.tab]
        if image is None and self.tab == 1 and self.name in self.dialog.error_files:
            image = self.images[0]
        if image is None:
            thumbnail = self.dialog.thumbnails.get(self.name)
            if thumbnail is not None and self.images[0] is None:
                self.dialog.thumbnails.move_to_end(self.name)
                c = self.canvases[self.tab]
                self.thumbnail_photo = ImageTk.PhotoImage(thumbnail, master=c)
                c.create_image(VIEW_W // 2, VIEW_H // 2, image=self.thumbnail_photo)
                if self.tab == 1:
                    # A subdued source thumbnail is not the final translation.
                    x, y = (VIEW_W - thumbnail.width) // 2, (VIEW_H - thumbnail.height) // 2
                    c.create_rectangle(x, y, x + thumbnail.width, y + thumbnail.height,
                                       fill="#e7e9e7", outline="", stipple="gray50")
            return
        region = self.dialog.model.assets[self.key]
        fx = fy = 0
        fw, fh = image.size
        if region.get("frame"):
            cols, rows = region["grid"]
            fw, fh = fw // cols, fh // rows
            f = region["frame"] - 1
            fx, fy = f % cols * fw, f // cols * fh

        width, height = max(1, round(fw * self.zoom)), max(1, round(fh * self.zoom))
        sx, sy = self.display_scale = (width / fw, height / fh)
        vw, vh = min(width, VIEW_W), min(height, VIEW_H)
        left, top = (VIEW_W - vw) // 2, (VIEW_H - vh) // 2
        if anchor is not None:
            px, py, source_x, source_y = anchor
            dx, dy = (source_x - fx) * sx + left - px, (source_y - fy) * sy + top - py
        elif reset or self.name not in self.dialog.positions:
            px, py = picture_pixel_origin(region)
            dx = (region["x"] * region["scale"] + px - fx) * sx - VIEW_W // 2
            dy = (region["y"] * region["scale"] + py - fy) * sy - 8
        else:
            dx, dy = self.dialog.positions[self.name]
        dx = min(max(0, round(dx)), width - vw)
        dy = min(max(0, round(dy)), height - vh)
        self.dialog.positions[self.name] = dx, dy
        self.image_origin = left - dx - fx * sx, top - dy - fy * sy
        self.can_pan = width > vw or height > vh

        # Sample only the visible part of the frame, even for a large zoomed sheet.
        box = (fx + dx / sx, fy + dy / sy,
               fx + min(fw, (dx + vw) / sx), fy + min(fh, (dy + vh) / sy))
        tile = image.resize((vw, vh), Image.Resampling.NEAREST, box=box).convert("RGBA")
        if self.name in self.dialog.error_files:
            overlay = Image.new("RGBA", tile.size)
            marker = ImageDraw.Draw(overlay)
            for key in self.dialog.model.grouped[self.name]:
                other = self.dialog.model.assets[key]
                if not self.dialog.problems.get(key) or other.get("frame") != region.get("frame"):
                    continue
                l, t, r, b = self.placement(key)["bounds"]
                scale = other["scale"]
                px, py = picture_pixel_origin(other)
                x0, y0 = floor((l*scale + px - fx)*sx) - dx, floor((t*scale + py - fy)*sy) - dy
                x1, y1 = ceil((r*scale + px - fx)*sx) - dx, ceil((b*scale + py - fy)*sy) - dy
                if x1 > 0 and y1 > 0 and x0 < vw and y0 < vh:
                    marker.rectangle((x0, y0, x1-1, y1-1), fill=(245, 50, 55, 60))
            tile.alpha_composite(overlay)
        c = self.canvases[self.tab]
        self.photo = ImageTk.PhotoImage(tile, master=c)
        c.create_image(left, top, image=self.photo, anchor="nw")
        if self.selected:
            self.outline()

    def review(self, key):
        return self.dialog.model.needs_review(
            key, self.dialog.texts[key], self.dialog.placements
        )

    def locate_issue(self, _):
        keys = [k for k in self.region_keys if self.dialog.problems.get(k)]
        if not keys:
            return
        k = (
            keys[(keys.index(self.key) + 1) % len(keys)]
            if self.key in keys and self.selected
            else keys[0]
        )
        if len(self.region_keys) > 1:
            self.region_choices()
            self.region_select.current(self.region_keys.index(k))
            self.switch_region(None)
        self.selected = True
        self.draw(reset=True)
        if self.review(k):
            self.show_layout()

    def placement(self, key):
        if key in self.dialog.placements:
            return self.dialog.placements[key]
        region = self.dialog.model.assets[key]
        automatic = default_placement(region)
        if "text_space" in region and "center_layout" not in region:
            return {**automatic, "bounds": region["text_space"]}
        return automatic

    def outline(self):
        c = self.canvases[self.tab]
        c.delete("layout")
        x, y = self.image_origin
        region = self.dialog.model.assets[self.key]
        scale = region["scale"]
        l, t, r, b = self.placement(self.key)["bounds"]
        sx, sy = self.display_scale
        px, py = picture_pixel_origin(region)
        l, t, r, b = (x + (l*scale + px)*sx, y + (t*scale + py)*sy,
                      x + (r*scale + px)*sx, y + (b*scale + py)*sy)
        c.create_rectangle(l, t, r, b, outline="#0086af", width=2, tags="layout")
        if self.adjusting:
            for px, py in ((l, t), (r, t), (l, b), (r, b)):
                c.create_rectangle(
                    px - 3,
                    py - 3,
                    px + 3,
                    py + 3,
                    fill="white",
                    outline="#0086af",
                    tags="layout",
                )

    def point(self, e):
        x, y = self.image_origin
        region = self.dialog.model.assets[self.key]
        scale = region["scale"]
        sx, sy = self.display_scale
        px, py = picture_pixel_origin(region)
        return round(((e.x - x)/sx - px)/scale), round(((e.y - y)/sy - py)/scale)

    def set_layout(self, value):
        self.edited()
        if value is None:
            self.dialog.placements.pop(self.key, None)
        else:
            self.dialog.placements[self.key] = value
        self.align_var.set(self.placement(self.key)["align"])
        if self.tab == 0 and not self.handle:
            self.notebook.select(1)
        self.dialog.changed(self.name, placements=(self.key,))
        self.outline()
        self.mark()

    def start_range(self):
        self.adjusting = True
        self.outline()
        self.mark()

    def layout_menu(self, e):
        x, y = self.point(e)
        current = self.dialog.model.assets[self.key]
        # Manual bounds can overlap. A click in the active field should keep
        # editing that field, even if another region also covers the point.
        for key in (self.key, *(k for k in self.region_keys if k != self.key)):
            region = self.dialog.model.assets[key]
            if (
                region.get("frame") != current.get("frame")
                or region["kind"] == "banner"
            ):
                continue
            l, t, r, b = self.placement(key)["bounds"]
            sx, sy = region["x"], region["y"]
            sl, _, sr, _ = region.get(
                "limits", (sx, sy, sx + region["width"], sy + region["height"])
            )
            if not (
                l <= x < r
                and t <= y < b
                or max(sl, sx) <= x < min(sr, sx + region["width"])
                and sy <= y < sy + region["height"]
            ):
                continue
            self.edited()
            switched = self.key != key
            if switched and self.layout_bar is not None:
                self.close_layout()
            self.key = key
            self.dialog.region_choice[self.name] = key
            self.dialog.focus_key(key)
            self.selected = True
            self.adjusting = False
            if switched:
                self.load_text()
            self.outline()
            self.show_layout()
            return
        if self.layout_bar is not None:
            self.close_layout()

    def close_layout(self):
        if self.layout_bar is not None:
            self.layout_bar.destroy()
            self.layout_bar = None
        self.selected = self.adjusting = False
        self.status.grid(row=2, column=0, columnspan=3, sticky="ew", padx=3)
        self.canvases[self.tab].delete("layout")
        self.mark()

    def show_layout(self):
        if self.layout_bar is not None:
            self.layout_bar.destroy()
        bar = self.layout_bar = ttk.Frame(self)
        bar.grid(row=2, column=0, columnspan=3, sticky="w")
        self.status.grid(row=3, column=0, columnspan=3, sticky="w", padx=3)
        self.align_var.set(self.placement(self.key)["align"])
        for label, align in (
            ("左对齐", "left"),
            ("居中", "center"),
            ("右对齐", "right"),
        ):
            ttk.Radiobutton(
                bar,
                text=label,
                variable=self.align_var,
                value=align,
                command=lambda a=align: self.set_layout(
                    {**self.placement(self.key), "align": a}
                ),
            ).pack(side="left")
        ttk.Button(bar, text="调整范围", command=self.start_range).pack(
            side="left", padx=3
        )
        ttk.Button(bar, text="恢复自动", command=lambda: self.set_layout(None)).pack(
            side="left"
        )
        others = self.matching_frames()
        if others:
            ttk.Button(
                bar,
                text=f"应用到其他 {len(others)} 个同类位置",
                command=lambda: self.apply_to_frames(others),
            ).pack(side="left", padx=3)

    def matching_frames(self):
        region = self.dialog.model.assets[self.key]
        if not region.get("frame"):
            return []
        image = self.images[self.tab]
        cols, rows = region["grid"]
        fw, fh = image.width // cols, image.height // rows
        matches = []
        for k in self.dialog.model.grouped[self.name]:
            other = self.dialog.model.assets[k]
            if (
                other.get("frame") == region["frame"]
                or other.get("grid") != region["grid"]
                or other["text"] != region["text"]
                or other["ink"] != region["ink"]
            ):
                continue
            dx, dy = other["x"] - region["x"], other["y"] - region["y"]
            if dx % fw or dy % fh:
                continue
            limits = placement_limits(region)
            if [v + (dx, dy)[i % 2] for i, v in enumerate(limits)] == placement_limits(other):
                matches.append((k, dx, dy))
        return matches

    def apply_to_frames(self, others):
        value = self.placement(self.key)
        for k, dx, dy in others:
            self.dialog.placements[k] = {
                **value,
                "bounds": [v + (dx, dy)[i % 2] for i, v in enumerate(value["bounds"])],
            }
        self.dialog.changed(self.name, placements=(k for k, _, _ in others))
        self.mark()

    def update_preview(self, original, translated):
        self.images = original, translated
        self.draw()
        self.mark()

    def pan_start(self, e):
        e.widget.focus_set()
        self.press = (e.x, e.y)
        self.pressed_at = monotonic()
        self.pan_origin = self.dialog.positions.get(self.name, (0, 0))
        self.dragged = False
        self.handle = None
        if self.adjusting and self.photo:
            x, y = self.point(e)
            l, t, r, b = self.placement(self.key)["bounds"]
            sx = min((0, 2), key=lambda i: abs(x - (l, r)[i // 2]))
            sy = min((1, 3), key=lambda i: abs(y - (t, b)[i // 2]))
            edges = []
            scale = self.dialog.model.assets[self.key]["scale"]
            tx, ty = (3 / (scale * z) for z in self.display_scale)
            if t - ty <= y <= b + ty and abs(x - (l, r)[sx // 2]) <= tx:
                edges.append(sx)
            if l - tx <= x <= r + tx and abs(y - (t, b)[sy // 2]) <= ty:
                edges.append(sy)
            if edges:
                self.handle = edges
                return
        return "break"

    def pan(self, e):
        if self.handle:
            x, y = self.point(e)
            region = self.dialog.model.assets[self.key]
            limits = manual_placement_limits(region, self.images[0].size)
            value = self.placement(self.key)
            bounds = value["bounds"].copy()
            for i in self.handle:
                lo, hi = (
                    (limits[i], bounds[i + 2] - 1)
                    if i < 2
                    else (bounds[i - 2] + 1, limits[i])
                )
                bounds[i] = max(lo, min(hi, (x, y)[i % 2]))
            self.set_layout({**value, "bounds": bounds})
            return "break"
        dx, dy = e.x - self.press[0], e.y - self.press[1]
        self.dragged |= max(abs(dx), abs(dy)) > 3
        if self.dragged and self.photo and self.can_pan and monotonic() - self.pressed_at >= 0.18:
            ox, oy = self.pan_origin
            self.dialog.positions[self.name] = ox - dx, oy - dy
            self.draw()
        return "break"

    def pan_end(self, e):
        if self.handle:
            self.handle = None
        elif (
            self.photo and not self.dragged
            and max(abs(e.x - self.press[0]), abs(e.y - self.press[1])) <= 3
        ):
            self.layout_menu(e)
        return "break"

    def wheel_picture(self, e):
        delta = 1 if e.num == 4 else -1 if e.num == 5 else e.delta
        if self.photo and delta and not self.handle:
            step = (1 if delta > 0 else -1) * max(1, abs(delta) // 120)
            index = min(len(ZOOM_LEVELS) - 1, max(0, ZOOM_LEVELS.index(self.zoom) + step))
            zoom = ZOOM_LEVELS[index]
            if zoom != self.zoom:
                x, y = self.image_origin
                sx, sy = self.display_scale
                self.zoom = self.dialog.zooms[self.name] = zoom
                self.draw(anchor=(e.x, e.y, (e.x - x) / sx, (e.y - y) / sy))
        return "break"

    def wheel_text(self, e):
        start, end = e.widget.yview()
        if (e.delta > 0 and start > 0) or (e.delta < 0 and end < 1):
            e.widget.yview_scroll(-1 if e.delta > 0 else 1, "units")
            return "break"
        return self.dialog.wheel(e)


class PictureTranslationDialog(tk.Toplevel):
    def __init__(
        self, panel, encoding, language, focus_file=None, *, subtype="picture", import_warnings=None, result=False
    ):
        super().__init__(panel)
        self.panel, self.focus_file = panel, focus_file
        self.result = result
        self.import_warnings = import_warnings or {}
        self.title("图片翻译")
        self.geometry("1140x670")
        self.minsize(780, 360)
        self.transient(panel.winfo_toplevel())
        self.grab_set()
        self.protocol("WM_DELETE_WINDOW", self.close)
        self.executor = ThreadPoolExecutor(max_workers=1)
        self.cache_reader = ThreadPoolExecutor(max_workers=1)
        self.renderers = ThreadPoolExecutor(max_workers=VISIBLE_RENDERERS)
        self.preview_jobs = {}
        self.job = None
        self.cache_job = self.cache_timer = None
        self.cache_results = SimpleQueue()
        self.cache_misses = {}
        self.cache_window = self.thumbnail_window = ()
        self.thumbnails = OrderedDict()
        self.thumbnail_misses = set()
        self.last_view = 0
        self.scroll_forward = True
        self.prefetch = deque()
        self.unverified = deque()
        self.future = self.executor.submit(
            PictureTranslations, panel.project, encoding, language
        )
        self.model = None
        self.names = []
        self.visible_keys = {}
        self.matches = {}
        self.match_filter = None
        self.search_timer = None
        self.list_dirty = False
        self.reorder_after = 0
        self.visible_errors = set()
        self.count_text = None
        self.subtype = subtype
        self.views = {}
        self.tabs, self.positions, self.region_choice = {}, {}, {}
        self.zooms = {}
        self.dirty_texts, self.dirty_widths, self.dirty_layout = set(), set(), set()
        self.problems, self.revision, self.ready_at = {}, {}, {}
        self.error_files = set()
        self.issue_selection = set()
        self.pending = deque()
        self.checked = set()
        self.validation = iter(())
        self.cache = OrderedDict()
        self.cache_pixels = 0
        self.active = None
        self.paint_timer = None
        self.rowconfigure(1, weight=1)
        self.columnconfigure(0, weight=1)
        self.review = None
        self.mode = tk.StringVar(self, "translate")
        self.page = "translate"
        self.nav = {}
        bar = ttk.Frame(self, padding=(6, 4))
        bar.grid(row=0, column=0, sticky="ew")
        for value, label in (("translate", "翻译"), ("pending", "待处理"), ("all", "全部素材"), ("check", "导入检查")):
            tab = ttk.Radiobutton(bar, style="Toolbutton", variable=self.mode, text=label, value=value,
                                  command=lambda v=value: self.show(v), padding=(11, 3))
            tab.pack(side="left", padx=(0, 2))
            self.nav[value] = tab
        self.body = body = ttk.Frame(self)
        body.grid(row=1, column=0, sticky="nsew")
        body.rowconfigure(2, weight=1)
        body.columnconfigure(0, weight=1)
        toolbar = ttk.Frame(body, padding=(6, 5))
        toolbar.grid(row=0, column=0, columnspan=2, sticky="ew")
        toolbar.columnconfigure(1, weight=1)
        self.type_box = picture_type_filter(toolbar, self.change_type, initial=subtype)
        self.type_box.grid(row=0, column=0, sticky="w")
        search, self.query = search_box(toolbar, "搜索文件名、原文或译文……", self.search_changed)
        search.grid(row=0, column=1, sticky="ew", padx=8)
        self.issues_first = tk.BooleanVar(self, value=False)
        ttk.Checkbutton(toolbar, text="待修改条目置顶", variable=self.issues_first,
                        command=self.filter_list).grid(row=0, column=2, sticky="w")
        header = ttk.Frame(body, padding=(6, 3))
        header.grid(row=1, column=0, sticky="ew")
        columns(header)
        for i, title in enumerate(("图片演示", "原文", "译文")):
            ttk.Label(header, text=title).grid(row=0, column=i, sticky="w", padx=4)
        self.sheet = tk.Canvas(body, highlightthickness=0, borderwidth=0, yscrollincrement=16)
        self.sheet.grid(row=2, column=0, sticky="nsew")
        scroll = ttk.Scrollbar(body, command=self.scroll_view)
        scroll.grid(row=2, column=1, sticky="ns")
        self.sheet.configure(
            yscrollcommand=lambda a, b: (scroll.set(a, b), self.schedule_paint())
        )
        self.sheet.bind("<Configure>", self.resize)
        self.sheet.bind("<ButtonPress-1>", self.drag_start)
        self.sheet.bind("<B1-Motion>", self.drag_list)
        self.bind("<MouseWheel>", self.wheel)
        footer = ttk.Frame(body, padding=(8, 5))
        footer.grid(row=3, column=0, columnspan=2, sticky="ew")
        self.count = ttk.Label(footer)
        self.count.pack(side="left")
        self.close_button = ttk.Button(footer, text="关闭", command=self.close)
        self.close_button.pack(side="right")
        self.save_button = ttk.Button(
            footer, text="保存", command=self.save, state="disabled"
        )
        self.save_button.pack(side="right", padx=6)
        self.status = ttk.Label(footer, text="读取图片文字…", anchor="w")
        self.status.pack(side="left", fill="x", expand=True, padx=6)
        self.bind("<Control-s>", lambda _: self.save() if self.page == "translate" else self.review.save())
        self.bind("<Control-Return>", lambda _: self.review.save(advance=True) if self.page != "translate" else self.save())
        self.bind("<Escape>", lambda _: self.review.cancel() if self.page != "translate" else None)
        self.bind("<ButtonPress-1>", self.leave_layout, add="+")
        self.bind("<FocusIn>", self.leave_layout, add="+")
        self.poll_timer = self.after(20, self.poll)

    def show(self, page, name=None, key=None):
        self.mode.set(self.page)
        if not self.model:
            return
        if self.page != "translate" and not self.review.leave():
            return
        if (self.page == "translate" and self.has_edits() and page != "translate" and
                (not messagebox.askokcancel("图片翻译", "保存译文后切换？", parent=self) or not self.save())):
            return
        self.page = page
        self.mode.set(page)
        if page == "translate":
            if self.review:
                self.review.grid_remove()
            self.body.grid()
            if name in self.model.grouped:
                if name not in self.names or key and key not in self.visible_keys[name]:
                    self.type_box.set("全部图片")
                    self.subtype = "picture"
                    self.query.set("")
                    if self.search_timer:
                        self.after_cancel(self.search_timer)
                    self.apply_search()
                if key in self.model.grouped[name]:
                    self.region_choice[name] = key
                    if name in self.views:
                        self.views[name].select_region(key)
                    self.focus_key(key)
                self.focus_file = name
                self.sheet.yview_moveto(self.names.index(name) / len(self.names))
            self.schedule_paint()
        else:
            self.body.grid_remove()
            if self.review is None:
                from .picture_review import Review
                self.review = Review(self)
            self.review.grid(row=1, column=0, sticky="nsew")
            self.review.show(page, name, key)

    def install(self, model):
        """Discard previews tied to an old layout without reopening the dialog."""
        for _, _, stop in self.preview_jobs.values():
            stop.set()
        for row in self.views.values():
            row.destroy()
        self.views.clear()
        self.sheet.delete("all")
        for collection in (self.pending, self.cache, self.preview_jobs, self.checked, self.unverified,
                           self.cache_misses, self.error_files, self.problems, self.revision, self.ready_at):
            collection.clear()
        self.cache_pixels = 0
        self.cache_window = self.thumbnail_window = ()
        self.active = self.match_filter = None
        self.validation = iter(())
        self.panel.project = model.project
        self.panel.recount()
        self.model = model
        self.texts = model.values.copy()
        self.placements = model.placements.copy()
        self.widths = model.fit.copy()
        self.problems.update(model.known_problems)
        self.error_files.update(model.assets[k]["file"] for k in self.problems)
        self.filter_list()
        self.update_tabs()

    def update_tabs(self):
        from core.tasks.picture_review import status

        from .picture_review import PENDING
        names = self.model.library.records
        count = sum(status(self.model, name, self.error_files) in PENDING for name in names)
        self.nav["pending"].configure(text=f"待处理 {count}" if count else "待处理")
        self.nav["all"].configure(text=f"全部素材 {len(names)}")
        self.nav["translate"].state(["!disabled" if self.panel.project.readable and self.model.grouped else "disabled"])
        self.nav["check"].state(["!disabled" if self.panel.project.readable else "disabled"])

    def drag_start(self, e):
        self.sheet.scan_mark(0, e.y_root)

    def drag_list(self, e):
        self.sheet.scan_dragto(0, e.y_root, gain=1)
        self.schedule_paint()
        return "break"

    def scroll_view(self, *args):
        self.sheet.yview(*args)
        self.schedule_paint()

    def wheel(self, e):
        if self.page != "translate":
            return
        self.sheet.yview_scroll(
            (-1 if e.delta > 0 else 1) * max(1, abs(e.delta) // 120), "units"
        )
        self.schedule_paint()
        return "break"

    def resize(self, _=None):
        self.sheet.configure(
            scrollregion=(0, 0, self.sheet.winfo_width(), len(self.names) * ROW_HEIGHT)
        )
        self.schedule_paint()

    def schedule_paint(self):
        if self.model is not None and self.paint_timer is None:
            self.paint_timer = self.after_idle(self.paint)

    def viewport(self):
        y = max(0, self.sheet.canvasy(0))
        capacity = (self.sheet.winfo_height() + ROW_HEIGHT - 1) // ROW_HEIGHT + 2
        return max(0, min(int(y // ROW_HEIGHT) - 1, len(self.names) - capacity)), capacity

    def paint(self):
        self.paint_timer = None
        if self.page != "translate":
            return
        start, capacity = self.viewport()
        visible = self.names[start:start + capacity]
        visible_set = set(visible)
        y = max(0, int(self.sheet.canvasy(0)))
        onscreen = set(self.names[y // ROW_HEIGHT:(y + self.sheet.winfo_height() + ROW_HEIGHT - 1) // ROW_HEIGHT])
        nearby = tuple(
            [name for name in visible if name in onscreen]
            + [name for name in visible if name not in onscreen]
            + self.names[start + capacity:start + capacity + 2] + self.names[max(0, start-2):start]
        )
        if start != self.last_view:
            self.scroll_forward = start > self.last_view
            self.last_view = start
        ahead = self.names[start + capacity:start + capacity + 10]
        behind = self.names[max(0, start - 10):start][::-1]
        lead, trail = (ahead, behind) if self.scroll_forward else (behind, ahead)
        self.thumbnail_window = (*nearby, *lead, *trail[:2])
        if nearby != self.cache_window:
            self.prefetch = deque(n for n in lead[:4] if n not in self.checked)
            self.cache_window = nearby
        width = self.sheet.winfo_width()
        focus = str(self.tk.call("focus"))
        spare = []
        for name in list(self.views):
            if name not in visible_set:
                row = self.views.pop(name)
                row.edited()
                if focus.startswith(str(row) + "."):
                    self.sheet.focus_set()
                spare.append(row)
        self.pending = deque(name for name in self.pending if name in visible_set)
        for name, (_, job, stop) in list(self.preview_jobs.items()):
            if name not in visible_set:
                stop.set()
                if job.cancel():
                    del self.preview_jobs[name]
        new = []
        for i, name in enumerate(visible, start):
            row = self.views.get(name)
            if row is None:
                if spare:
                    row = spare.pop()
                    row.bind_image(name)
                else:
                    row = PictureRow(self, name)
                    row.window = self.sheet.create_window(0, i * ROW_HEIGHT, anchor="nw", window=row, height=ROW_HEIGHT, width=width)
                    row.slot, row.window_width = i, width
                self.views[name] = row
                if name in self.cache:
                    _, images = self.cache[name]
                    self.cache.move_to_end(name)
                    row.update_preview(*images)
                else:
                    new.append(name)
            else:
                keys = self.visible_keys[name]
                choice = self.region_choice.get(name)
                if keys != row.region_keys:
                    row.region_keys = keys
                    if len(keys) > 1:
                        row.region_select.grid(row=0, column=1, sticky="w", padx=4)
                    else:
                        row.region_select.grid_remove()
                    row.mark()
                if choice not in keys:
                    choice = row.key if row.key in keys else keys[0]
                if choice != row.key:
                    row.select_region(choice)
            if row.slot != i:
                self.sheet.coords(row.window, 0, i * ROW_HEIGHT)
                row.slot = i
            if row.window_width != width:
                self.sheet.itemconfigure(row.window, width=width)
                row.window_width = width
        for row in spare:
            self.sheet.delete(row.window)
            row.destroy()
        for name in reversed(sorted(new, key=lambda n: n not in onscreen)):
            self.prioritize(name)
        if self.focus_file in visible_set:
            self.prioritize(self.focus_file)
            self.focus_file = None
        self.read_visible_cache()
        if new:
            # Dispatch this viewport now rather than waiting for the next poll.
            self.schedule_previews(visible_only=True)
            self.after_cancel(self.poll_timer)
            self.poll_timer = self.after(16, self.poll)

    def preview_inputs(self, name):
        keys = self.model.grouped[name]
        return ({k: self.texts[k] for k in keys}, self.widths[name],
                {k: self.placements[k] for k in keys if k in self.placements})

    def read_visible_cache(self):
        if self.cache_job is not None:
            return
        jobs = []
        speculative = 0
        for name in dict.fromkeys((*self.pending, *self.thumbnail_window)):
            if name in self.cache:
                continue
            version = self.revision.get(name, 0)
            exact = (name in self.cache_window and name in self.model.cache.index
                     and name not in self.preview_jobs and not self.background_preview(name)
                     and self.cache_misses.get(name) != version)
            thumbnail = name not in self.thumbnails and name not in self.thumbnail_misses
            if not exact and not thumbnail:
                continue
            if name not in self.cache_window:
                if speculative == 3:
                    continue
                speculative += 1
            jobs.append((name, version, self.preview_inputs(name) if exact else None, thumbnail))
        if jobs:
            def read():
                for name, version, inputs, thumbnail in jobs:
                    if name not in self.thumbnail_window:
                        continue
                    if inputs is not None and name in self.cache_window:
                        try:
                            result = self.model.cached_preview(name, *inputs)
                        except PREVIEW_ERRORS:
                            result = None
                        self.cache_results.put((name, version, result))
                        if result is not None:
                            continue
                    if thumbnail:
                        try:
                            image = self.model.thumbnail(name, (VIEW_W, VIEW_H))
                        except PREVIEW_ERRORS:
                            image = None
                        self.cache_results.put((name, None, image))

            self.cache_job = self.cache_reader.submit(read)
            self.cache_timer = self.after(1, self.receive_cached)

    def receive_cached(self):
        done = self.cache_job.done()
        while True:
            try:
                name, version, result = self.cache_results.get_nowait()
            except Empty:
                break
            if version is None:
                if result is None:
                    self.thumbnail_misses.add(name)
                elif name in self.thumbnail_window:
                    self.thumbnails[name] = result
                    if len(self.thumbnails) > 96:
                        self.thumbnails.popitem(last=False)
                    row = self.views.get(name)
                    if row is not None and row.images[0] is None:
                        row.draw()
                continue
            if self.revision.get(name, 0) != version or name not in self.cache_window:
                continue
            if result is None:
                self.cache_misses[name] = version
            else:
                if name in self.pending:
                    self.pending.remove(name)
                self.ready_at.pop(name, None)
                self.accept_preview(name, *result)
        if not done:
            self.cache_timer = self.after(4, self.receive_cached)
            return
        self.cache_job = self.cache_timer = None
        self.read_visible_cache()

    def prioritize(self, name):
        if name not in self.views:
            return
        if name in self.pending:
            self.pending.remove(name)
        self.pending.appendleft(name)

    def focus_key(self, key):
        self.active = key
        self.update_save()

    def changed(self, name, *, texts=(), fit=False, placements=()):
        if name in self.cache:
            self.cache_pixels -= self.cache.pop(name)[0]
        self.checked.discard(name)
        if name in self.preview_jobs:
            self.preview_jobs[name][2].set()
        self.revision[name] = self.revision.get(name, 0) + 1
        self.ready_at[name] = monotonic() + 0.12
        self.prioritize(name)
        if texts:
            for key in texts:
                self.model.search_terms[key] = self.model.search_pair(self.model.assets[key]["text"], self.texts[key])
                self.track_change(self.dirty_texts, key, self.texts, self.model.values)
            if self.query.get().strip():
                self.match_filter = None
                self.list_dirty = True
        if fit:
            self.track_change(self.dirty_widths, name, self.widths, self.model.fit)
        for key in placements:
            self.track_change(self.dirty_layout, key, self.placements, self.model.placements)
        self.update_save()

    @staticmethod
    def track_change(changes, key, current, saved):
        if current.get(key) == saved.get(key):
            changes.discard(key)
        else:
            changes.add(key)

    def leave_layout(self, event):
        for row in self.views.values():
            if (row.layout_bar is not None and event.widget != row
                    and not str(event.widget).startswith(str(row) + ".")):
                row.close_layout()

    def has_edits(self):
        return bool(self.dirty_texts or self.dirty_widths or self.dirty_layout)

    def update_save(self):
        enabled = self.has_edits() or self.active in self.model.conflicts
        self.save_button.state(["!disabled" if enabled else "disabled"])

    def change_type(self, subtype):
        self.subtype = subtype
        self.filter_list()

    def search_changed(self):
        if self.search_timer is not None:
            self.after_cancel(self.search_timer)
        self.search_timer = self.after(120, self.apply_search)

    def apply_search(self):
        self.search_timer = None
        self.filter_list()

    def filter_list(self, reset=True):
        if self.model is None:
            return
        for row in self.views.values():
            row.edited()
        query = self.query.get().strip().casefold()
        token = self.subtype, query
        if self.match_filter != token:
            groups = self.model.grouped
            if (self.match_filter and self.match_filter[0] == self.subtype
                    and self.match_filter[1] and query.startswith(self.match_filter[1])):
                groups = self.matches
            matches = {}
            terms = self.model.search_terms
            for name, keys in groups.items():
                if self.subtype != "picture" and self.model.assets[keys[0]]["picture_type"] != self.subtype:
                    continue
                if query and query not in name.casefold():
                    keys = [key for key in keys if query in terms[key]]
                    if not keys:
                        continue
                matches[name] = keys
            self.matches = matches
            self.match_filter = token
        pin = self.issues_first.get()
        self.visible_errors = {
            name for name in self.error_files
            if any(self.problems.get(k) for k in self.matches.get(name, ()))
        }
        self.visible_keys = self.matches.copy() if pin and self.visible_errors else self.matches
        if pin and self.visible_errors:
            for name in self.visible_errors:
                self.visible_keys[name] = sorted(self.matches[name], key=lambda k: not self.problems.get(k))
        y = max(0, self.sheet.canvasy(0))
        top = min(int(y // ROW_HEIGHT), len(self.names) - 1)
        anchor = self.names[top] if not reset and top >= 0 else None
        if pin and self.visible_errors:
            self.names = [n for n in self.matches if n in self.visible_errors]
            self.names.extend(n for n in self.matches if n not in self.visible_errors)
            for name in self.visible_errors if reset else self.visible_errors & self.issue_selection:
                keys = self.visible_keys[name]
                choice = self.region_choice.get(name)
                if choice not in keys or not self.problems.get(choice):
                    choice = keys[0]
                if reset or choice != self.region_choice.get(name):
                    self.positions.pop(name, None)
                    row = self.views.get(name)
                    if row and row.key == choice:
                        row.draw(reset=True)
                self.region_choice[name] = choice
            if reset or not self.problems.get(self.active):
                name = self.names[0]
                self.active = self.region_choice.get(name, self.visible_keys[name][0])
                self.update_save()
        else:
            self.names = list(self.matches)
        self.issue_selection.clear()
        self.list_dirty = False
        self.reorder_after = monotonic() + 0.18
        self.resize()
        if reset:
            self.validation = iter(self.names) if pin else iter(())
            self.unverified.clear()
            self.sheet.yview_moveto(0)
            if self.paint_timer is not None:
                self.after_cancel(self.paint_timer)
            self.paint_timer = self.after_idle(self.paint)
        elif anchor in self.visible_keys:
            offset = self.names.index(anchor) * ROW_HEIGHT + int(y % ROW_HEIGHT)
            self.sheet.yview_moveto(offset / (len(self.names) * ROW_HEIGHT))
        self.update_count()

    def update_count(self):
        text = f"{len(self.names)}张图片"
        if self.visible_errors:
            text += f"/有{len(self.visible_errors)}张报错"
        if text != self.count_text:
            self.count.configure(text=text)
            self.count_text = text

    def apply_issues(self, name, issues):
        self.checked.add(name)
        by_key = {}
        for key, line, col, message in issues:
            by_key.setdefault(key, []).append((line, col, message))
        pin = self.issues_first.get()
        for key in self.model.grouped[name]:
            problems = by_key.get(key, [])
            if key in self.model.conflicts and self.texts[key] == self.model.values[key]:
                problems.append((0, 0, self.model.conflicts[key]))
            if pin and bool(problems) != bool(self.problems.get(key)):
                self.list_dirty = True
                self.issue_selection.add(name)
            if problems:
                self.problems[key] = problems
            else:
                self.problems.pop(key, None)
        if any(self.problems.get(key) for key in self.model.grouped[name]):
            self.error_files.add(name)
        else:
            self.error_files.discard(name)
        if any(self.problems.get(key) for key in self.visible_keys.get(name, ())):
            self.visible_errors.add(name)
        else:
            self.visible_errors.discard(name)

    def accept_preview(self, name, original, preview, issues):
        self.apply_issues(name, issues)
        self.update_count()
        if name in self.views:
            self.views[name].update_preview(original, preview)
        # Retain nearby previews, bounded both for tiny strips and large sheets.
        size = sum(im.width * im.height for im in (original, preview) if im is not None)
        if size <= 12_000_000:
            if name in self.cache:
                self.cache_pixels -= self.cache.pop(name)[0]
            self.cache[name] = size, (original, preview)
            self.cache_pixels += size
            while len(self.cache) > 48 or self.cache_pixels > 12_000_000:
                self.cache_pixels -= self.cache.popitem(last=False)[1][0]

    def poll(self):
        if self.future is not None and self.future.done():
            if self.model is None:
                try:
                    self.model = self.future.result()
                except PREVIEW_ERRORS as exc:
                    self.status.configure(text=str(exc))
                    return
                self.future = None
                self.texts = self.model.values.copy()
                self.placements = self.model.placements.copy()
                self.widths = self.model.fit.copy()
                self.problems.update(self.model.known_problems)
                self.error_files.update(self.model.assets[k]["file"] for k in self.problems)
                for key, message in self.import_warnings.items():
                    if key in self.texts:
                        name = self.model.assets[key]["file"]
                        entry = self.model.cache.index.get(name)
                        if not entry or entry[0] != self.model.signature(name):
                            self.problems[key] = [(0, 0, message)]
                            self.error_files.add(name)
                for key, message in self.model.conflicts.items():
                    self.problems.setdefault(key, []).append((0, 0, message))
                    self.error_files.add(self.model.assets[key]["file"])
                name = self.focus_file
                if name in self.texts:
                    self.active = name
                    name = self.model.assets[name]["file"]
                    self.region_choice[name] = self.active
                if name in self.model.grouped and self.subtype != "picture":
                    self.subtype = self.model.assets[self.model.grouped[name][0]][
                        "picture_type"
                    ]
                    self.type_box.set(PICTURE_TYPES[self.subtype])
                self.change_type(self.subtype)
                if self.issues_first.get() and self.names and self.names[0] in self.error_files:
                    name = self.names[0]
                if name in self.names:
                    self.focus_file = name
                    self.sheet.yview_moveto(self.names.index(name) / len(self.names))
                self.status.configure(text="")
                self.update_tabs()
                if self.result:
                    self.show("pending" if self.panel.project.readable and self.model.library.pending() else "all", name)
                elif name in self.model.library.records and name in self.import_warnings:
                    self.show("pending", name)
                elif not self.model.grouped or not self.panel.project.readable:
                    self.show("all", name)
            elif isinstance(self.job, list):
                for name, version, issues in self.future.result():
                    if version != self.revision.get(name, 0) or not self.issues_first.get() or name not in self.visible_keys:
                        continue
                    if issues is None:
                        self.unverified.append(name)
                    else:
                        self.apply_issues(name, issues)
                self.update_count()
                self.future = None
            else:
                self.finish_preview(*self.job, self.future)
                self.future = None
        if self.model is not None and self.page == "translate":
            self.schedule_previews()
        if self.list_dirty and self.search_timer is None and monotonic() >= self.reorder_after:
            # Text, preview and alignment controls belong to the same edit.
            # Apply the diagnostics now, but postpone automatic navigation.
            focus = str(self.tk.call("focus"))
            if not any(row.adjusting or (row.layout_bar is not None and row.key == self.active)
                       or (focus.startswith(str(row) + ".") and
                       self.texts[row.key] != self.model.values[row.key]) for row in self.views.values()):
                self.filter_list(reset=False)
        self.poll_timer = self.after(16 if self.pending or self.preview_jobs else 35, self.poll)

    def background_preview(self, name):
        return self.future is not None and isinstance(self.job, tuple) and self.job[0] == name

    def finish_preview(self, name, version, job):
        if version != self.revision.get(name, 0):
            return
        try:
            result = job.result()
        except PREVIEW_ERRORS as exc:
            result = None, None, [(key, 0, 0, str(exc)) for key in self.model.grouped[name]]
        if result is not None:
            if name in self.pending:
                self.pending.remove(name)
            self.cache_misses.pop(name, None)
            self.ready_at.pop(name, None)
            self.accept_preview(name, *result)

    def schedule_previews(self, *, visible_only=False):
        for name, (version, job, _) in list(self.preview_jobs.items()):
            if job.done():
                del self.preview_jobs[name]
                self.finish_preview(name, version, job)
        now = monotonic()
        while len(self.preview_jobs) < VISIBLE_RENDERERS:
            name = next((
                n for n in self.pending
                if n not in self.preview_jobs and not self.background_preview(n)
                and now >= self.ready_at.get(n, 0)
                and (n not in self.model.cache.index or self.cache_misses.get(n) == self.revision.get(n, 0)
                     or n in self.ready_at)
            ), None)
            if name is None:
                self.read_visible_cache()
                break
            self.pending.remove(name)
            self.ready_at.pop(name, None)
            nearby = [
                self.preview_inputs(n)[0] for n in self.pending
                if n not in self.model.cache.index and n not in self.preview_jobs
                and n not in self.ready_at
            ][:3]
            stop = Event()
            self.preview_jobs[name] = (
                self.revision.get(name, 0),
                self.renderers.submit(self.model.preview, name, *self.preview_inputs(name), nearby=nearby, stop_event=stop),
                stop,
            )
        if visible_only or self.pending or self.preview_jobs or self.future is not None:
            return
        # Optional full-list diagnostics/prefetch never occupy a visible renderer.
        name = next((n for n, deadline in self.ready_at.items() if deadline <= now), None)
        if name is not None:
            del self.ready_at[name]
        elif self.issues_first.get():
            if self.unverified:
                name = self.unverified.popleft()
            else:
                jobs = []
                for candidate in self.validation:
                    if candidate in self.checked or candidate in self.ready_at:
                        continue
                    if candidate not in self.model.cache.index:
                        self.unverified.append(candidate)
                        break
                    jobs.append((candidate, self.revision.get(candidate, 0), self.preview_inputs(candidate)))
                    if len(jobs) == 32:
                        break
                if jobs:
                    self.job = jobs
                    self.future = self.executor.submit(self.validate_cached, jobs)
                elif self.unverified:
                    name = self.unverified.popleft()
        elif self.prefetch:
            name = next((n for n in self.prefetch if n not in self.checked and
                         (n not in self.model.cache.index or self.cache_misses.get(n) == self.revision.get(n, 0))), None)
            if name is None:
                self.prefetch.clear()
            else:
                self.prefetch.remove(name)
        if name is not None:
            self.job = name, self.revision.get(name, 0)
            self.future = self.executor.submit(self.model.preview, name, *self.preview_inputs(name))

    def validate_cached(self, jobs):
        results = []
        for name, version, inputs in jobs:
            entry = self.model.cache.index.get(name)
            valid = entry and entry[0] == self.model.cache.signature(name, *inputs)
            results.append((name, version, entry[1] if valid else None))
        return results

    def save(self):
        if not self.model:
            return False
        for row in self.views.values():
            row.edited()
        widths = {name: self.widths[name] for name in self.dirty_widths}
        edits = {key: self.texts[key] for key in sorted(self.dirty_texts)}
        if self.active in self.model.conflicts:
            edits[self.active] = self.texts[self.active]
        if edits or widths or self.dirty_layout:
            try:
                self.model.save(edits, widths, self.placements)
            except PREVIEW_ERRORS as exc:
                self.status.configure(text=str(exc), foreground="#9c291c")
                return False
            self.dirty_texts.clear()
            self.dirty_widths.clear()
            self.dirty_layout.clear()
            self.status.configure(text="", foreground="")
            self.panel.recount()
            for name in {self.model.assets[key]["file"] for key in edits}:
                self.prioritize(name)
        self.update_save()
        return True

    def close(self):
        if self.review and not self.review.leave():
            return
        if self.model:
            for row in self.views.values():
                row.edited()
            if self.has_edits() and not messagebox.askyesno(
                "关闭图片翻译",
                "有未保存的修改。确定放弃修改并关闭吗？",
                parent=self,
                default=messagebox.NO,
            ):
                return
        self.after_cancel(self.poll_timer)
        if self.search_timer is not None:
            self.after_cancel(self.search_timer)
        if self.paint_timer is not None:
            self.after_cancel(self.paint_timer)
        self.cache_window = self.thumbnail_window = ()
        if self.cache_timer is not None:
            self.after_cancel(self.cache_timer)
        self.cache_reader.shutdown(wait=False, cancel_futures=True)
        for _, _, stop in self.preview_jobs.values():
            stop.set()
        self.renderers.shutdown(wait=False, cancel_futures=True)
        self.executor.shutdown(wait=False, cancel_futures=True)
        if self.review:
            self.review.stop()
        self.destroy()
        self.panel.refresh()
