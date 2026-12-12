"""Measure editable margins, placement and asset classifications."""

import json
import struct
import unicodedata
import zlib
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
    _palette,
    _styled_lines,
    _unpack_mask,
    _unpack_pixels,
    load_image,
)
from .fields import _field_alignment, _single_picture_band


def _align_cell_fields(image, regions, image_scale=None):
    # The residual matcher stores the source ink cell even when the editable
    # field is wider. Measure its blank margins on the unmodified raster.
    frames = defaultdict(list)
    for region in regions:
        frames[region.get("frame")].append(region)
    changed = False
    for frame, siblings in frames.items():
        labels = [
            r
            for r in siblings
            if r.get("clip_top") == 2
            and "source_shadow" in r
            and len(r["advances"]) == 1
        ]
        if len(labels) < 2 or all("placement" in r for r in labels):
            continue
        scale = image_scale or siblings[0].get("scale", 1)
        pixels = np.asarray(image)[::scale, ::scale]
        left, right = 0, pixels.shape[1]
        if frame:
            cols, _ = siblings[0]["grid"]
            width = right // cols
            left = ((frame - 1) % cols) * width
            right = left + width
        measures = []
        for r in labels:
            x, y, w, h = _geometry(r)
            # Exact cells are recognized on indexed rasters with a flat base.
            # Beside the label, every scanline must agree on the blank colour.
            strip = pixels[y : y + h, left:right]
            patch = strip[:, x - left : x - left + w]
            if strip.ndim == 2:
                colors, counts = np.unique(patch, return_counts=True)
                blocked = (strip != colors[counts.argmax()]).any(axis=0)
            else:
                colors, counts = np.unique(
                    patch.reshape(-1, patch.shape[-1]), axis=0, return_counts=True
                )
                blocked = (strip != colors[counts.argmax()]).any(axis=(0, 2))
            before = np.flatnonzero(blocked[: x - left])
            after = np.flatnonzero(blocked[x - left + w :])
            lo = left + int(before[-1]) + 1 if before.size else left
            hi = x + w + int(after[0]) if after.size else right
            for other in siblings:
                if other is r:
                    continue
                l, t, end, b = default_placement(other)["bounds"]
                if t < y + h and y < b:
                    if end <= x:
                        lo = max(lo, (end + x + 1) // 2)
                    elif l >= x + w:
                        hi = min(hi, (x + w + l) // 2)
            end = x + sum(r["advances"][0])
            measures.append((x, x + end, end, y, lo, hi))
        for i, r in enumerate(labels):
            if "placement" in r:
                continue
            align, certain = _field_alignment(measures, i)
            if not certain:
                continue
            x, mid, end, y, lo, hi = measures[i]
            bottom = y + r["height"]
            start, stop = lo, hi
            if align == 0:
                start = x
            elif align == 2:
                stop = end
            elif abs(mid - lo - hi) > 2:
                # An off-centre column of labels still shares its own centre.
                start = max(lo, mid - hi)
                stop = mid - start
            r.update(
                placement={
                    "align": ("left", "center", "right")[align],
                    "bounds": [start, y, stop, bottom],
                },
                limits=[lo, y, hi, bottom],
                uncertain=False,
            )
            changed = True
    return changed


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
    if "center_layout" in region:
        return region["center_layout"]
    x, y, w, h = _geometry(region)
    return region.get("placement", {"align": "left", "bounds": [x, y, x + w, y + h]})


def placement_limits(region):
    x, y = region["x"], region["y"]
    original = region.get("placement", {}).get("bounds", [x, y, x + region["width"], y + region["height"]])
    return region.get("text_space", region.get("limits", original))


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
    boxes = [r.get("limits", default_placement(r)["bounds"]) for r in siblings]
    for region, box in zip(siblings, boxes):
        region.pop("text_space", None)
        region.pop("margin_obstacles", None)
        x, y, w, h = _geometry(region)
        right, bottom = x + w, y + h
        if (region.get("kind") != "fixed" or "placement" not in region
                or box != [x, y, right, bottom] or region["placement"]["bounds"] != box
                or region.get("cell_review") or region.get("sample_phase")):
            continue
        if image is None:
            image = read_image()
            indexed = _indexed(image)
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
        left = left_edge
        end = right if region.get("preserve_right_margin") else left_edge + fw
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
        pitch = region.get("row_pitch", 16)
        clip = region.get("clip_top", 0)
        tiles = _unpack_pixels(region["background"]).reshape(len(region["advances"]), 16, -1)
        if pitch > 16 or tiles.shape[2] not in (1, w):
            continue
        background = np.concatenate([tile[clip:clip+pitch] for tile in tiles[:-1]]
                                    + [tiles[-1, clip:]])[:h]
        if len(background) != h:
            continue
        if indexed is None:
            palette = np.unique(raster[y*scale:bottom*scale, x*scale:right*scale])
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
        if [left, top, end, base] != box:
            region["text_space"] = [left, top, end, base]


def _center_strip_bounds(region):
    if "\n" in region["text"] or region.get("cell_review"):
        return None
    placement = region.get("placement")
    if placement and (not region.get("uncertain") or placement["align"] not in ("left", "center")):
        return None
    x, y = region["x"], region["y"]
    box = region.get("limits", [x, y, x + region["width"], y + region["height"]])
    if box[1:] == [y, x + region["width"], y + region["height"]]:
        return box
    return None


def _strip_header(path):
    """Read peer geometry and palette without decoding its sheet of pixels."""
    if path.suffix.lower() == ".xyz":
        with path.open("rb") as f:
            header = f.read(8)
            if header[:4] == b"XYZ1":
                size = struct.unpack_from("<HH", header, 4)
                decoder = zlib.decompressobj()
                palette = bytearray()
                while len(palette) < 768:
                    chunk = f.read(1024)
                    if not chunk:
                        raise ValueError(f"Incomplete XYZ palette: {path}")
                    palette.extend(decoder.decompress(chunk, 768 - len(palette)))
                return size, np.frombuffer(palette, np.uint8).reshape(-1, 3)
    with Image.open(path) as image:
        if image.mode == "P" and image.palette is not None:
            mode, data = image.palette.getdata()
            # Pillow's getpalette() decodes the image; convert just its raw palette.
            sample = Image.new("P", (1, 1))
            sample.putpalette(data, mode)
            return image.size, _palette(sample)
        return image.size, None


def _infer_center_layouts(assets, original_folder, headers=None):
    frames = defaultdict(list)
    for region in assets.values():
        region.pop("center_layout", None)
        frames[region["file"], region.get("frame")].append(region)

    families = defaultdict(list)
    cached_file = None
    for (filename, frame), regions in frames.items():
        for region in regions:
            x, y = region["x"], region["y"]
            lines = _styled_lines(region["text"])
            advances = region["advances"]
            placement = region.get("placement", {})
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
                    l, t, r, b = placement.get("bounds", [x, y, x+region["width"], y+region["height"]])
                    bounds = [max(l, axis-r), t, min(r, axis-l), b]
                    if bounds[0] < bounds[2]:
                        region["center_layout"] = {"align": "center", "bounds": bounds, "source_padding": prefixes}
            box = _center_strip_bounds(region) if len(regions) == 1 else None
            if box is None:
                continue
            left, top, right, bottom = box
            scale = region["scale"]
            cols, rows = region.get("grid", (1, 1))
            if filename != cached_file:
                size, sheet_palette = (headers[filename] if headers is not None and filename in headers
                                       else _strip_header(original_folder / filename))
                sheet = None
                cached_file = filename
            fw, fh = size[0] // scale // cols, size[1] // scale // rows
            if fh > region["height"] + 16:
                continue
            ox = ((frame-1) % cols) * fw if frame else 0
            oy = ((frame-1) // cols) * fh if frame else 0
            background = zlib.decompress(bytes.fromhex(region["background"]))
            if len(background) != 16:
                continue
            palette = sheet_palette
            if palette is None:
                if sheet is None:
                    sheet = load_image((original_folder / filename).read_bytes())
                image = sheet.crop((ox*scale, oy*scale, (ox+fw)*scale, (oy+fh)*scale)) if frame else sheet
                indexed = _indexed(image)
                if indexed is None:
                    indexed = _indexed(image.crop(((x-ox)*scale, (y-oy)*scale,
                                                   (right-ox)*scale, (bottom-oy)*scale)))
                if indexed is None:
                    continue
                palette = _palette(indexed)
            text = "".join(ch for ch, _ in lines[0])
            prefix = text[:len(text) - len(text.lstrip(" 　"))]
            padding = sum(advances[0][:len(prefix)])
            # Share evidence across canvas widths, but keep different panel margins,
            # palette colours and compact East Asian typography in separate groups.
            compact = any(unicodedata.east_asian_width(ch) == "H" for ch in text)
            style = (scale, region.get("font_size", 12), fh, top-oy, bottom-oy, left-ox, ox+fw-right,
                     palette[list(background)].tobytes(), compact,
                     palette[region["shadow"]].tobytes() if region["shadow"] is not None else None)
            families[style].append((region, x+padding-left, sum(advances[0])-padding, right-left, prefix))

    for samples in families.values():
        em = samples[0][0].get("font_size", 12)
        # Copied bitmaps must not multiply a vote for one layout.
        shapes = {(start, width, span) for _, start, width, span, _ in samples}
        near = [(a, w, 2*a+w-s) for a, w, s in shapes if abs(2*a+w-s) <= 2*em]
        consensus = (len(near) * 3 >= len(shapes) * 2 and len({a for a, _, _ in near}) >= 3
                     and max((w for _, w, _ in near), default=0) - min((w for _, w, _ in near), default=0) >= 2*em)
        precise = [delta for _, _, delta in near if abs(delta) <= 2]
        offset = int(np.median(precise)) if precise else 0
        anchors = defaultdict(list)
        for start, width, span in shapes:
            anchors[span, start].append(width)
        for region, start, width, span, prefix in samples:
            if region.get("placement", {}).get("align") == "center":
                continue
            delta = 2*start + width - span
            if abs(delta) > (2*em if consensus else 4) or (not consensus and min(start, span-start-width) < em):
                continue
            # One grid-snapped start can serve two similar centred lengths.
            # Repeated starts across substantially different widths in the same
            # panel are stronger evidence for a fixed left edge.
            stable_width = 2 * em if consensus else em
            if any(abs(w-width) >= stable_width for a in range(start-1, start+2) for w in anchors[span, a]):
                continue
            l, t, r, b = region.get("limits", default_placement(region)["bounds"])
            axis = l + r + (offset if consensus else 0)
            region["center_layout"] = {"align": "center", "bounds": [max(l, axis-r), t, min(r, axis-l), b]}
            if prefix:
                region["center_layout"]["source_padding"] = [prefix]


def picture_pixel_origin(region):
    x, y, pad = region.get("sample_phase", (0, 0, 0))
    return x - 2*pad, y - 2*pad


def manual_placement_limits(region, image_size):
    if phase := region.get("sample_phase"):
        dx, dy, pad = phase
        return [pad, pad, pad + (image_size[0] - dx + 1)//2, pad + (image_size[1] - dy + 1)//2]
    cols, rows = region.get("grid", (1, 1))
    width = image_size[0] // region["scale"] // cols
    height = image_size[1] // region["scale"] // rows
    frame = region["frame"] - 1 if region.get("grid") and region.get("frame") else 0
    left, top = frame % cols * width, frame // cols * height
    return [left, top, left + width, top + height]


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
