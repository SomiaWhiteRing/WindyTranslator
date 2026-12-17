"""Measure editable margins, placement and asset classifications."""

import json
import struct
from collections import defaultdict
from pathlib import Path

import numpy as np
from PIL import Image

from core.engines.picture_blocks import PictureLayoutError

from .bitmap import (
    FORMATS,
    GRAPHIC_FOLDERS,
    _geometry,
    _indexed,
    _source_paper,
    _styled_lines,
    _unpack_mask,
    load_image,
)


def _single_picture_band(a):
    # Check the entire canvas before consulting the font. An undecodable second
    # line still rules out the picture. Repeated side borders and horizontal
    # background gradients have the same column transitions on clear rows.
    h, w = a.shape[:2]
    if h < 4 or w < 3:
        return None
    edges = a[:, 1:] != a[:, :-1]
    if edges.ndim == 3:
        edges = edges.any(axis=2)
    signatures, counts = np.unique(
        np.packbits(edges, axis=1), axis=0, return_counts=True
    )
    if counts.max() < 2:
        return None
    background = np.unpackbits(signatures[counts.argmax()])[: w - 1].astype(bool)
    marks = edges != background
    # A one- or two-pixel bevel can change at the four corners of a panel.
    for side in (slice(0, 3), slice(-3, None)):
        if background[side].any():
            marks[:3, side] = marks[-3:, side] = False
    yy, xx = np.nonzero(marks)
    if not len(yy) or yy.max() - yy.min() >= 16:
        return None
    return int(yy.min()), int(yy.max()), int(xx.min()), int(xx.max())


def graphic_path(root, filename):
    return root / filename if "/" in filename else root / "Picture" / filename


def graphic_files(game):
    for dirname in GRAPHIC_FOLDERS:
        directory = game / dirname
        if not directory.is_dir():
            continue
        for path in directory.rglob("*"):
            if path.suffix.lower() in FORMATS and path.is_file():
                name = (path.name if dirname == "Picture" and path.parent == directory
                        else path.relative_to(game).as_posix())
                yield name, path


def default_placement(region):
    return region.get("center_layout", region["placement"])


def placement_limits(region):
    return region.get("text_space", region["limits"])


def _verify_text_spaces(assets, folder, measured=()):
    """Measure drawable margins on the untouched raster, independent of the erase box."""
    groups = defaultdict(list)
    for region in assets.values():
        groups[region["file"]].append(region)
    for filename, siblings in groups.items():
        if filename not in measured:
            _verify_file_spaces(siblings, lambda: load_image((folder / filename).read_bytes()))


def _verify_file_spaces(siblings, read_image, image_scale=None):
    image = None
    palettes = {}
    boxes = [r["limits"] for r in siblings]
    for region, box in zip(siblings, boxes):
        region.pop("text_space", None)
        region.pop("margin_obstacles", None)
        x, y, w, h = _geometry(region)
        right, bottom = x + w, y + h
        placement = default_placement(region)["bounds"]
        # The source rectangle may own one extra row of verified shadow.
        if (region.get("kind") != "fixed"
                or box != [x, y, right, bottom] or placement not in (box, [x, y, right, bottom-1])):
            continue
        if image is None:
            image = read_image()
            indexed = None if image.mode != "P" and region.get("grid") else _indexed(image)
            if indexed is None:
                # Local palettes are sorted RGBA, including the alpha channel.
                rgba = np.asarray(image.convert("RGBA"))
                raster = rgba.view(">u4")[:, :, 0]
            else:
                raster = np.asarray(indexed)
        scale = image_scale if image_scale is not None else region["scale"]
        pixels = raster[::scale, ::scale]
        height, width = pixels.shape
        cols, rows = region.get("grid", (1, 1))
        fw, fh = width // cols, height // rows
        left_edge, top_edge = x // fw * fw, y // fh * fh
        left = x if region.get("preserve_left_margin") else left_edge
        end = right if region.get("preserve_right_margin") else left_edge + fw
        if "slot_width" in region:
            end = min(end, x + region["slot_width"])
        # Keep every neighbouring field's horizontal slot, even when its
        # letters end early. Never cross a frame or a non-background pixel.
        for other, (l, t, r, b) in zip(siblings, boxes):
            if other is region or b <= y or t >= bottom:
                continue
            if r <= x:
                left = max(left, r)
            elif l < x:
                left = x
            if l >= right:
                end = min(end, l)
            elif r > right:
                end = right
        background = _source_paper(region)
        if len(background) != h or background.shape[1] not in (1, w):
            continue
        if indexed is None:
            sample = (left_edge, top_edge, left_edge + fw, top_edge + fh) if region.get("grid") else tuple(box)
            if sample not in palettes:
                l, t, r, b = sample
                palettes[sample] = np.unique(raster[t*scale:b*scale, l*scale:r*scale])
            palette = palettes[sample]
            if len(palette) > 256 or background.max() >= len(palette):
                continue
            background = palette[background]
        # Compare every physical pixel of each logical column at enlarged scales.
        band = raster[y*scale:bottom*scale]
        def scan_margin(l, r, edge):
            mismatch = band[:, l*scale:r*scale] != edge.repeat(scale)[:, None]
            blocked = mismatch.reshape(h, scale, r-l, scale).any(axis=(1, 3))
            # A few pixels on a bevel or on the adjoining baseline need not
            # reserve an entire column. Keep those pixels individually protected.
            interior = blocked[1:-1] if indexed is not None and h >= 4 else blocked
            return blocked, np.flatnonzero(interior.any(axis=0))

        left_start = left
        left_mask, barriers = scan_margin(left, x, background[:, 0])
        if barriers.size:
            left += int(barriers[-1]) + 1
        right_mask, barriers = scan_margin(right, end, background[:, -1])
        if barriers.size:
            end = right + int(barriers[0])
        align = region["placement"]["align"]
        if align == "center":
            margin = min(x-left, end-right)
            left, end = x-margin, right+margin
        elif align == "right":
            end = right
        else:
            left = x
        obstacles = []

        def protect_runs(py, l, blocked):
            if not blocked.any():
                return
            changes = np.flatnonzero(np.diff(blocked, prepend=False, append=False))
            obstacles.extend([py, l + int(start), l + int(stop)]
                             for start, stop in changes.reshape(-1, 2))

        left_fringe = left_mask[:, left-left_start:]
        right_fringe = right_mask[:, :end-right]
        for l, mask in ((left, left_fringe), (right, right_fringe)):
            for dy in (0, h - 1):
                protect_runs(y + dy, l, mask[dy])

        # Test extra vertical padding over at least the old, wholly clean
        # width. In newly available corners keep any non-background pixels.
        dirty_left = np.flatnonzero(left_fringe.any(axis=0))
        dirty_right = np.flatnonzero(right_fringe.any(axis=0))
        clean_left = left + int(dirty_left[-1]) + 1 if dirty_left.size else left
        clean_end = right + int(dirty_right[0]) if dirty_right.size else end
        if align == "center":
            margin = min(x - clean_left, clean_end - right)
            clean_left, clean_end = x - margin, right + margin
        top, base = y, bottom
        for step, edge in ((-1, background[0]), (1, background[-1])):
            stripe = np.pad(np.broadcast_to(edge, (w,)), (x-left, end-right), mode="edge").repeat(scale)
            for dy in range(2):
                row = y-1-dy if step < 0 else bottom+dy
                if not top_edge <= row < top_edge + fh:
                    break
                mismatch = raster[row*scale:(row+1)*scale, left*scale:end*scale] != stripe
                blocked = mismatch.reshape(scale, end-left, scale).any(axis=(0, 2))
                if blocked[clean_left-left:clean_end-left].any():
                    break
                if blocked.any():
                    protect_runs(row, left, blocked)
                if step < 0:
                    top = row
                else:
                    base = row + 1
        if obstacles:
            region["margin_obstacles"] = obstacles
        if [left, top, end, base] != placement:
            region["text_space"] = [left, top, end, base]


def image_size(path):
    if path.suffix.lower() == ".xyz":
        with path.open("rb") as f:
            header = f.read(8)
            if header[:4] == b"XYZ1":
                return struct.unpack_from("<HH", header, 4)
    with Image.open(path) as image:
        return image.size


def _infer_center_layouts(assets):
    for region in assets.values():
        region.pop("center_layout", None)
        x, y = region["x"], region["y"]
        lines = _styled_lines(region["text"])
        advances = region["advances"]
        placement = region["placement"]
        if len(lines) > 1 and not placement.get("row_indents") and placement.get("align", "left") == "left":
            # Identical starts (lists) and identical lengths give no evidence
            # of centering. Measure the pen after the literal layout padding.
            starts, axes, prefixes = [], [], []
            for line, widths in zip(lines, advances):
                text = "".join(ch for ch, _ in line)
                prefix = text[:len(text) - len(text.lstrip(" 　"))]
                prefixes.append(prefix)
                if len(prefix) < len(text):
                    start = x + sum(widths[:len(prefix)])
                    starts.append(start)
                    axes.append(start + x + sum(widths))
            if len(axes) >= 2 and max(starts) - min(starts) >= 3 and max(axes) - min(axes) <= 2:
                axis = int(np.median(axes))
                l, t, r, b = placement["bounds"]
                bounds = [max(l, axis-r), t, min(r, axis-l), b]
                if bounds[0] < bounds[2]:
                    region["center_layout"] = {"align": "center", "bounds": bounds, "source_padding": prefixes}


def manual_placement_limits(region, image_size):
    """A drag stays in the source frame. Ink is checked against that frame at paint time."""
    cols, rows = region.get("grid", (1, 1))
    width = image_size[0] // region["scale"] // cols
    height = image_size[1] // region["scale"] // rows
    frame = region["frame"] - 1 if region.get("grid") and region.get("frame") else 0
    left, top = frame % cols * width, frame // cols * height
    return [left, top, left + width, top + height]


def _blank_pixels(region, bounds, pixels, paper, regions):
    """Compare the untouched raster with the nearest edge of the measured background."""
    l, t, r, b = bounds
    s = region["scale"]
    x, y, w, h = _geometry(region)
    if pixels.dtype != np.uint8:
        # True-colour patches use a local, sorted RGBA palette.
        palette = np.unique(pixels[y*s:(y+h)*s, x*s:(x+w)*s])
        paper = palette[paper]
    yy = np.clip(np.arange(t, b) - y, 0, paper.shape[0] - 1)
    xx = np.clip(np.arange(l, r) - x, 0, paper.shape[1] - 1)
    expected = paper[yy[:, None], xx]
    raster = pixels[t*s:b*s, l*s:r*s].reshape(b-t, s, r-l, s)
    free = (raster == expected[:, None, :, None]).all(axis=(1, 3))
    for other, _ in regions:
        if other is region:
            continue
        left, top, right, bottom = other["limits"]
        if left < r and right > l and top < b and bottom > t:
            free[max(top-t, 0):bottom-t, max(left-l, 0):right-l] = False
    return free


def manual_pixels(region, bounds, pixels, regions):
    # The existing automatic area already accounts for the source ink being erased.
    l, t, r, b = bounds
    left, top, right, bottom = placement_limits(region)
    if left <= l and top <= t and right >= r and bottom >= b:
        return None
    free = _blank_pixels(region, bounds, pixels, _source_paper(region), regions)
    if left < r and right > l and top < b and bottom > t:
        free[max(top-t, 0):bottom-t, max(left-l, 0):right-l] = True
    return free


def overflow_room(region, box, pixels, paper, regions):
    """Extra width or whole rows on contiguous paper, only after ordinary layout failed."""
    x, y, right, bottom = box
    width = right - x
    if (region.get("kind") != "fixed" or region["placement"]["align"] != "left"
            or "slot_width" in region or "center_layout" in region):
        return width, 0
    _, _, edge, floor = manual_placement_limits(region, pixels.shape[::-1])
    neighbours = [r for r, _ in regions
                  if r is not region and r.get("frame") == region.get("frame")]
    peers = [r for r in neighbours if r["y"] < bottom and r["y"] + r["height"] > y]
    if region.get("preserve_right_margin"):
        # Only a last column followed by clean paper and a frame edge qualifies.
        # A partial vertical obstruction may be a price, icon or cursor.
        if right >= edge or not peers or any(r["x"] + r["width"] > x for r in peers):
            return width, 0
        free = _blank_pixels(region, (right, y, edge, bottom), pixels, paper, regions)
        inside = free[1:-1] if len(free) >= 4 else free
        stops = np.flatnonzero(~inside.all(axis=0))
        if stops.size and inside[:, stops[0]].any():
            return width, 0
        stops = np.flatnonzero(~free.all(axis=0))
        return width + (int(stops[0]) if stops.size else edge - right), 0

    # A solitary title or button does not establish a paragraph.
    pitch = region.get("row_pitch", 16)
    if peers or (len(region["advances"]) == 1 and not any(
        r["x"] == x and r["y"] + len(r["advances"]) * pitch == y for r in neighbours
    )):
        return width, 0
    start = max(bottom, placement_limits(region)[3])
    if floor - bottom < pitch or start >= floor:
        return width, 0
    free = _blank_pixels(region, (x, start, right, floor), pixels, paper, regions)
    stops = np.flatnonzero(~free.all(axis=1))
    if stops.size:
        first = int(stops[0])
        floor = start + first
        # Leave a separator before another run of text on a scrolling sheet.
        if free[first].any() or any(r["y"] == floor for r in neighbours):
            floor -= pitch
    return width, max(0, (floor - bottom) // pitch)


def checked_placement(region, setting, image_size):
    limits = manual_placement_limits(region, image_size)
    bounds = setting.get("bounds")
    if (
        setting.get("align") not in ("left", "center", "right")
        or not isinstance(bounds, list)
        or len(bounds) != 4
        or not all(type(v) is int for v in bounds)
        or not (
            limits[0] <= bounds[0] < bounds[2] <= limits[2]
            and limits[1] <= bounds[1] < bounds[3] <= limits[3]
        )
    ):
        raise PictureLayoutError(region, 1, 0, "排版范围超出可用区域")
    return setting


def load_placements(folder):
    path = folder / "placements.json"
    return json.loads(path.read_text(encoding="utf-8")) if path.is_file() else {}


def is_fitted_strip(size, regions):
    """A tight, single-line title strip with symmetric eight-pixel end caps."""
    if len(regions) != 1:
        return False
    r = regions[0]
    scale = r["scale"]
    if not (
        r.get("kind", "banner") == "banner"
        and size[1] == 32 * scale
        and r["x"] == r["y"] == 8
        and r["height"] == 16
        and size[0] == (16 + r["width"]) * scale
        and len(r["advances"]) == 1
    ):
        return False
    advance = sum(r["advances"][0])
    if advance <= r["width"]:
        return advance == r["width"]
    # Some title cards end exactly at the last stroke/shadow and trim the
    # unused final advance, e.g. 507創作の町.
    mask = _unpack_mask(r["ink"])
    columns = np.flatnonzero(mask[: 16 * r["width"]].reshape(16, -1).any(axis=0))
    return bool(len(columns) and columns[-1] + 1 + int(r["shadow"] is not None) == r["width"])


def classify_pictures(assets, original_folder):
    by_file = defaultdict(list)
    for region in assets.values():
        by_file[region["file"]].append(region)
    families = defaultdict(list)
    for filename, regions in by_file.items():
        if all("kind" in r for r in regions):
            continue
        r = regions[0]
        if len(regions) == 1 and r["height"] == 16 and r["y"] == 8 and r["x"] == 8:
            im = load_image((original_folder / filename).read_bytes())
            if im.height == 32 * r["scale"]:
                # A fixed-width family can include a line which happens to fit
                # exactly. Compare both end caps with its padded siblings.
                rgb = np.asarray(im.convert("RGB"))[:: r["scale"], :: r["scale"]]
                key = (im.width, rgb[:, :8].tobytes(), rgb[:, -8:].tobytes())
                families[key].append((r, is_fitted_strip(im.size, regions)))
                continue
        for r in regions:
            r["kind"] = "fixed"
    for members in families.values():
        kind = "banner" if all(tight for _, tight in members) else "fixed"
        for region, _ in members:
            region["kind"] = kind


def classify_picture_types(assets, original_folder, measured=None):
    """One management category per resource. Resizing remains a region capability."""
    by_file = defaultdict(list)
    for region in assets.values():
        by_file[region["file"]].append(region)
    types = {}
    for filename, regions in by_file.items():
        types[filename] = "complex"
        if len(regions) != 1 or regions[0].get("grid") or regions[0].get("frame"):
            continue
        r = regions[0]
        if r.get("kind") == "banner":
            types[filename] = "banner"
            continue
        if measured is not None and filename in measured:
            types[filename] = measured[filename]
            continue
        _validate_resource_name(filename)
        source = original_folder / filename
        if not source.is_file():
            continue
        types[filename] = _single_picture_type(load_image(source.read_bytes()), r, r["scale"])
    return types


def _single_picture_type(image, r, scale):
    a = np.asarray(image)[::scale, ::scale]
    h, w = a.shape[:2]
    x, y = r["x"], r["y"]
    if r["placement"]["align"] == "center" and h > 32 and x * 2 + r["width"] == w:
        if all(np.all(strip == a[0, 0]) for strip in (a[:y], a[y+r["height"]:], a[:, :x], a[:, w-x:])):
            return "dialogue"
    if (
        w <= 320
        and h in (80, 240)
        and r["height"] == 64
        and y in (8, 88, 168)
        and x in (8, 80)
    ):
        # A captured window on an otherwise empty canvas is still a
        # dialogue box. An illustrated screen around it belongs to the UI.
        outside = np.concatenate((a[: y - 8], a[y + 72 :]))
        if np.all(outside == outside[:, :1]):
            return "dialogue"
    elif (
        h == 32
        and r["height"] == 16
        and y == 8
        and x in (8, 56)
        and "placement" not in r
    ):
        return "banner"
    elif len(r["advances"]) == 1:
        if h <= 16 and w > h:
            # Allow one leading icon, but don't promote a row of controls
            # to a banner just because only one label could be decoded.
            left = a[:, :x]
            right = a[:, x + r["width"] :]
            if (x <= h + 2 or np.all(left == left[:, :1])) and np.all(right == right[:, :1]):
                return "banner"
        band = _single_picture_band(a)
        if (
            band
            and y <= band[0]
            and band[1] < y + r["height"]
            and x - 1 <= band[2]
            and band[3] < x + r["width"]
        ):
            return "banner"
    return "complex"


def _validate_resource_name(filename):
    parts = filename.split("/")
    if (len(parts) > 1 and parts[0] not in GRAPHIC_FOLDERS
            or any(not part or part in (".", "..") or "\\" in part or ":" in part for part in parts)
            or Path(parts[-1]).suffix.lower() not in FORMATS):
        raise ValueError("Invalid PictureText resource path")


def picture_type_index(layout):
    return {
        key: layout["picture_types"][r["file"]] for key, r in layout["assets"].items()
    }


def load_layout(folder):
    layout = json.loads((folder / "layout.json").read_text(encoding="utf-8"))
    assets = layout["assets"]
    types = picture_type_index(layout)
    for filename in {region["file"] for region in assets.values()}:
        _validate_resource_name(filename)
    for key, region in assets.items():
        region["picture_id"] = key
        region["picture_type"] = types[key]
    atlases = [
        np.frombuffer(bytes.fromhex(s), np.uint8).reshape(20, 16, 16, 3)
        for s in layout["atlases"]
    ]
    return assets, atlases
