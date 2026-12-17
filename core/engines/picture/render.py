"""Lay out translated text and paint it on preserved source pixels."""

import struct
import zlib
from collections import Counter, defaultdict
from functools import lru_cache
from io import BytesIO
from itertools import accumulate, chain

import numpy as np
from PIL import Image

from core.engines.picture_blocks import PictureLayoutError, PictureWidthError
from core.utils.message_widths import query_glyphs
from core.utils.text_processing import has_japanese_letters

from .background import _rims
from .bitmap import (
    OUTLINES,
    COLOR,
    _cast_shadow,
    _geometry,
    _glyph_pixels,
    _indexed,
    _plain_lines,
    _source_paper,
    _styled_lines,
    _unpack_mask,
    _unpack_pixels,
    load_image,
)
from .layout import (
    checked_placement,
    default_placement,
    is_fitted_strip,
    load_layout,
    load_placements,
    manual_pixels,
    manual_placement_limits,
    overflow_room,
    placement_limits,
)


class TranslationBounds:
    """Use the import renderer and the project's saved placement for fixed fields."""
    def __init__(self, folder, originals, encoding, language):
        from core.engines.picture_blocks import editor_settings
        self.folder = folder
        self.originals = originals
        self.assets, self.atlases = load_layout(folder)
        self.files = defaultdict(list)
        for region in self.assets.values():
            self.files[region["file"]].append(region)
        self.placements = load_placements(folder)
        self.fit = set(editor_settings(folder).get("fit_width", ()))
        self.encoding, self.language = encoding, language

    def width(self, key):
        r = self.assets.get(key)
        if r is None or (r["kind"] == "banner" and r["file"] in self.fit):
            return None
        bounds = (self.placements[key]["bounds"] if key in self.placements
                  else r["center_layout"]["bounds"] if "center_layout" in r
                  else r.get("text_space", default_placement(r)["bounds"]))
        return bounds[2] - bounds[0]

    def problems(self, entries):
        if not entries:
            return {}
        chars = set().union(*(render_characters([(self.assets[key], text)]) for key, text in entries))
        glyphs = query_picture_glyphs(self.encoding, chars, self.folder.parent.parent,
                              font_language=self.language) if chars else {}
        issues = {}
        for key, text in entries:
            r = self.assets[key]
            data = (self.originals / r["file"]).read_bytes()
            try:
                # Even a single translation must respect its neighbours' occupied slots.
                rows = [(other, text if other is r else other["text"]) for other in self.files[r["file"]]]
                render_asset(data, rows, self.atlases, glyphs,
                             placements={key: self.placements[key]} if key in self.placements else None)
            except PictureLayoutError as error:
                issues[key] = str(error)
        return issues


def glyph_key(region, char):
    return (region["font_size"], char) if "font_size" in region else char


@lru_cache(maxsize=8192)
def _glyph_bounds(glyph):
    _, dx, dy, width, height, bits = glyph
    yy, xx = np.nonzero(np.frombuffer(bits.encode(), np.uint8).reshape(height, width) == 49)
    if xx.size:
        return (dx + int(xx.min()), dy + int(yy.min()), dx + int(xx.max()) + 1, dy + int(yy.max()) + 1)
    return None


def query_picture_glyphs(encoding, keys, game, font_language=None, *, stream=None):
    sizes = defaultdict(set)
    for key in keys:
        size, char = key if isinstance(key, tuple) else (12, key)
        sizes[size].add(char)
    glyphs = {}
    for size, chars in sizes.items():
        table = query_glyphs(encoding, chars, game, size=size, font_language=font_language, stream=stream)
        glyphs.update({(size, c) if size != 12 else c: mask for c, mask in table.items()})
    return glyphs


def _inline_styled_lines(region, text):
    art=region.get("inline_art")
    if not art:
        default = region.get("source_default_style", "0")
        if default == "0" and region.get("styles") and not COLOR.search(text):
            # When every original letter has a measured style, the System
            # default may have no contrast with this panel at all.
            tags = Counter(style for row in _styled_lines(region["text"]) for char, style in row if char.strip())
            if tags and tags.keys() <= region["styles"].keys():
                default = tags.most_common(1)[0][0]
        return _styled_lines(text, default)
    if any(0xE000<=ord(c)<0xE100 for c in text):
        raise PictureLayoutError(region,1,0,"图案占位符无效")
    for n in range(len(art)):
        token=f"⟦{n+1}⟧"
        if text.count(token)!=1:
            raise PictureLayoutError(region,1,0,f"必须保留一处图案占位符{token}")
        text=text.replace(token,chr(0xE000+n))
    if "⟦" in text or "⟧" in text:
        raise PictureLayoutError(region,1,0,"图案占位符无效")
    return _styled_lines(text,region.get("source_default_style","0"))


@lru_cache(maxsize=4096)
def _bold_glyph(glyph):
    """Apply the same one-pixel overprint before layout, clipping and shading."""
    advance, dx, dy, width, height, bits = glyph
    body = np.frombuffer(bits.encode("ascii"), np.uint8).reshape(height, width)
    expanded = np.full((height, width + 1), ord("0"), np.uint8)
    expanded[:, :-1] = body
    expanded[:, 1:] |= body
    return advance, dx, dy, width + 1, height, expanded.tobytes().decode("ascii")


def _source_inline_glyphs(region, canvas, normal):
    art = region.get("inline_art")
    if not art:
        return normal, {}
    x, y = region["x"], region["y"]
    background = _source_paper(region)
    glyphs = dict(normal)
    sprites = {}
    for n, (start, width, *source_row) in enumerate(art):
        ch = chr(0xE000+n)
        row = source_row[0] if source_row else 0
        pitch = region.get("row_pitch", 16)
        offset = region["source_baselines"][row] if "source_baselines" in region else row * pitch
        height = min(pitch, region["height"] - offset)
        raw = canvas[y+offset:y+offset+height, x+start:x+start+width]
        if raw.shape != (height, width):
            raise PictureLayoutError(region,1,0,"原图图案超出范围")
        sprites[ch] = raw
        backing = background[offset:offset+height]
        if backing.shape[1] != 1:
            backing = backing[:, start:start+width]
        bits = np.where(raw != backing, 49, 48).astype(np.uint8).tobytes().decode("ascii")
        glyphs[glyph_key(region,ch)] = (width, 0, -2, width, height, bits)
    return glyphs,sprites


def render_characters(regions):
    chars = set()
    for region, text in regions:
        if text != region["text"]:
            try:
                lines = _inline_styled_lines(region,text)
            except ValueError:
                # The painter reports malformed markup against its own field.
                continue
            if _plain_lines(lines) != _plain_lines(_inline_styled_lines(region,region["text"])):
                chars.update(glyph_key(region,ch) for line in lines for ch,_ in line
                             if not (region.get("inline_art") and 0xE000<=ord(ch)<0xE100))
    return chars


def _resize_strip(canvas, r, width):
    # Work on the erased window, including its top and bottom borders. Keep
    # both end caps and splice source columns; never stretch letters/corners.
    x, y, w, h = _geometry(r)
    clean = canvas.copy()
    clean[y : y + h, x : x + w] = _unpack_pixels(r["background"]).reshape(h, -1)
    mid = clean[:, x : x + w]
    if width < w:
        drop = w - width

        def seam(i):
            # Where the removed span joins, compare the two overlapping columns.
            if i == 0 or i == width:
                return (mid.shape[0] + 1, 0)
            return (
                np.count_nonzero(mid[:, i - 1] != mid[:, i + drop - 1])
                + np.count_nonzero(mid[:, i] != mid[:, i + drop]),
                abs(2 * i - width),
            )

        cut = min(range(width + 1), key=seam)
        mid = np.concatenate((mid[:, :cut], mid[:, cut + drop :]), axis=1)
    elif width > w:
        # Pick the shortest best-matching horizontal repeat, e.g. 1 for
        # a flat fill, >1 for a tiled or dithered frame.
        periods = range(1, min(32, w // 2) + 1)
        period = min(periods, key=lambda n: np.mean(mid[:, n:] != mid[:, :-n]), default=1)
        at = max(period, w // 2)
        tile = mid[:, at - period : at]
        fill = np.take(tile, np.arange(width - w) % period, axis=1)
        mid = np.concatenate((mid[:, :at], fill, mid[:, at:]), axis=1)
    return np.concatenate((clean[:, :x], mid, clean[:, x + w :]), axis=1)


def _aligned_rows(region, lines, glyphs, width, wrap, row_indent, use_source_edge, center):
    """Wrap and position using the same visible extents, including explicit blanks."""
    margins = []
    if use_source_edge:
        sw = region["width"]
        packed = _unpack_pixels(region["ink"])
        n = len(region["advances"])
        mask = np.unpackbits(packed)[:n*16*sw].reshape(n, 16, sw)
        pitch = region.get("row_pitch", 16)
        for i, line in enumerate(_styled_lines(region["text"])):
            row_top = i * pitch
            visible = mask[i, max(0, -row_top):max(0, region["height"] - row_top)]
            columns = np.flatnonzero(visible.any(axis=0))
            tail = 0
            for j in range(len(line) - 1, -1, -1):
                if not line[j][0].isspace():
                    break
                tail += region["advances"][i][j]
            margins.append(max(0, sw - 1 - int(columns[-1]) - tail) if columns.size else 0)

    rows = []
    for li, line in enumerate(lines):
        start = 0
        while True:
            i = len(rows)
            anchor = width - (margins[i] if i < len(margins) else 0)
            pen = right = tail = 0
            left = None
            stop = start
            for ch, _ in line[start:]:
                glyph = glyphs[glyph_key(region, ch)]
                bounds = _glyph_bounds(glyph)
                near = pen + bounds[0] if bounds else pen
                next_left = near if left is None else min(left, near)
                next_right = max(right, pen + bounds[2]) if bounds else right
                next_tail = 0 if bounds else tail + glyph[0]
                if wrap and stop > start and anchor - next_right - next_tail + next_left < row_indent(i):
                    break
                left, right, tail = next_left, next_right, next_tail
                pen += glyph[0]
                stop += 1
            pos = anchor - right - tail
            if center:
                pos = (pos - (left or 0) + row_indent(i)) // 2
            rows.append((li, start, stop, pos))
            if stop == len(line):
                break
            start = stop
    return rows


def _paragraph_lines(lines, widths, available, extent):
    """Redistribute the same styled glyphs within one overflowing paragraph."""
    text = list(chain.from_iterable(lines))
    widths = list(chain.from_iterable(widths))
    advances = list(accumulate(widths, initial=0))
    edges = [extent(ch, w) for (ch, _), w in zip(text, widths)]
    # Keep as many original breaks as possible without stranding punctuation
    # or splitting a word. Each state holds the best path to a character offset.
    paths = {0: (0, 0, ())}
    preferred = list(accumulate(map(len, lines)))
    if len(available) != len(lines):
        # New rows have no original break. Balance their measured widths.
        preferred = [None] * len(available)
    for i, (limit, original) in enumerate(zip(available, preferred)):
        remaining = len(available) - i - 1
        next_paths = {}
        for start, (penalty, moved, cuts) in paths.items():
            for end in range(start + 1, len(text) - remaining + 1):
                # Test the visible right edge, not the trailing advance space.
                if advances[end-1] - advances[start] + edges[end-1][1] - edges[start][0] > limit:
                    break
                if not remaining and end != len(text):
                    continue
                before = text[end - 1][0]
                after = text[end][0] if end < len(text) else ""
                bad = (before in "（【「『“" or (after and after in "，。！？；：、）》】」』”")
                       or (before.isascii() and after.isascii() and before.isalnum() and after.isalnum()))
                distance = (abs(end - original) if original is not None else
                            abs(advances[end] * len(available) - advances[-1] * (i+1)))
                cost = penalty + bool(bad), moved + distance, (*cuts, end)
                if end not in next_paths or cost < next_paths[end]:
                    next_paths[end] = cost
        paths = next_paths
    if len(text) in paths:
        cuts = paths[len(text)][2]
        return [text[a:b] for a, b in zip((0, *cuts), cuts)]


def _protect_margin(region, x, y, width, height, allowed):
    for dx, dy in region.get("preserved_pixels", ()):
        px, py = region["x"] + dx - x, region["y"] + dy - y
        if 0 <= py < height and 0 <= px < width:
            if allowed is None:
                allowed = np.ones((height, width), dtype=bool)
            allowed[py, px] = False
    for row, start, stop in region.get("margin_obstacles", ()):
        left, right = max(x, start), min(x + width, stop)
        if y <= row < y + height and left < right:
            if allowed is None:
                allowed = np.ones((height, width), dtype=bool)
            allowed[row-y, left-x:right-x] = False
    return allowed


def _fit_baseline_on_background(region, rows, lines, widths, glyphs, pixels, painted, bg,
                                x, y, width, height, pitch, clip, *, transparency=None, margin=2):
    """Test the actual glyph pixels when an entire neighbouring scanline isn't blank."""
    scale = region["scale"]
    frame_height = pixels.shape[0] // scale // region.get("grid", (1, 1))[1]
    frame_top = region["y"] // frame_height * frame_height
    bounds = region["placement"]["bounds"]
    top = max(frame_top, bounds[1] - margin)
    bottom = min(frame_top + frame_height, bounds[3] + margin)
    if not top <= y < y + height <= bottom:
        return None
    allowed = np.ones((bottom - top, width), dtype=bool)
    columns = np.clip(np.arange(x, x + width) - region["x"], 0, bg.shape[1] - 1)
    # A cropped backing row can still contain somebody else's visible
    # outline. Equal palette indices alone don't establish a blank margin.
    paint = set()
    if region["shadow"] is not None:
        paint.add(region["shadow"])
    for key in ("ink_palette", "source_shadow_colors"):
        if region.get(key):
            paint.update(zlib.decompress(bytes.fromhex(region[key])))
    _, verified_top, _, verified_bottom = placement_limits(region)
    if isinstance(transparency, int):
        transparent_ids = (transparency,)
    elif isinstance(transparency, bytes):
        transparent_ids = tuple(i for i, alpha in enumerate(transparency) if alpha < 255)
    else:
        transparent_ids = ()
    for py in chain(range(top, y), range(y + height, bottom)):
        edge = bg[0 if py < y else -1, columns]
        strip = pixels[py*scale:(py+1)*scale, x*scale:(x+width)*scale]
        same = (strip == edge.repeat(scale)).reshape(scale, width, scale).all((0, 2))
        if transparent_ids and not verified_top <= py < verified_bottom:
            # Matching invisible indices only establish that a pixel is empty,
            # not that this crop is permitted to make it visible.
            same &= ~np.isin(edge, transparent_ids)
        allowed[py-top] = same & ~np.isin(edge, tuple(paint))
    # A stepped paragraph may wrap around a portrait. Keep that indentation
    # on the destination scanline even when a baseline crosses into the next row.
    insets = region["placement"].get("row_indents", ())
    if insets:
        row_top = region["y"]
        for py in range(top, bottom):
            i = min(max(0, (py - row_top) // pitch), len(insets) - 1)
            if insets[i]:
                allowed[py-top, :max(0, region["x"] + insets[i] - x)] = False
    _protect_margin(region, x, top, width, bottom-top, allowed)
    strokes_x, strokes_y = [], []
    for row, (li, start, stop, pos) in enumerate(rows):
        for (ch, _), advance in zip(lines[li][start:stop], widths[li][start:stop]):
            _, dx, dy, gw, gh, bits = glyphs[glyph_key(region, ch)]
            sy, sx = np.nonzero(np.frombuffer(bits.encode(), np.uint8).reshape(gh, gw) == 49)
            strokes_x.append(pos + dx + sx)
            offset = 0 if "font_size" in region else 2
            strokes_y.append(y - top + row * pitch - clip + offset + dy + sy)
            pos += advance
    xx, yy = np.concatenate(strokes_x), np.concatenate(strokes_y)
    if xx.min() < 0 or xx.max() >= width:
        return None
    for shift in (0, -1, 1, -2, 2):
        sy = yy + shift
        if sy.min() < 0 or sy.max() >= len(allowed) or not allowed[sy, xx].all():
            continue
        if painted is not None and (painted[top + sy, x + xx] == 2).any():
            continue
        return top, clip + top - y - shift, allowed
    return None


def _source_uses_only_zero_ink(region, cells, *, cast=False):
    """Verify index zero is the original visible ink, never the restored fill."""
    if (region.get("vertical") or region.get("row_pitch", 16) != 16
            or (region.get("shadow") is not None and not cast)
            or not region.get("ink") or not region.get("ink_palette") or not region.get("background")):
        return False
    x, y, w, h = _geometry(region)
    if (len(region.get("advances", ())) != 1 or not 0 < h <= 16
            or not 0 <= x < x + w <= cells.shape[1] or not 0 <= y < y + h <= len(cells)):
        return False
    if h < 16 and sum(has_japanese_letters(c) for c in COLOR.sub("", region.get("text", ""))) < 3:
        # Do not make isolated marks or possible art fragments writable
        # merely because their clipped mask happens to use index zero.
        return False
    ink = zlib.decompress(bytes.fromhex(region["ink_palette"]))
    if not ink or any(ink):
        return False
    packed = _unpack_pixels(region["ink"])
    backing = _unpack_pixels(region["background"])
    if packed.size * 8 < 16 * w or backing.size not in (16, 16 * w):
        return False
    footprint = np.unpackbits(packed, count=16*w).reshape(16,w)[:h].astype(bool)
    visible = cells[y:y+h,x:x+w]
    fill = np.broadcast_to(backing.reshape(16,-1)[:h], visible.shape)
    # Unrendered baseline padding is not pasted. A zero inside the real
    # crop, or a mismatch to exposed backing, is a different matter.
    owned = footprint
    if cast:
        shade = region.get("shadow")
        if shade in (None, 0):
            return False
        if region.get("source_shadow"):
            projected = _unpack_mask(region["source_shadow"], count=16*w).reshape(16, w)[:h].astype(bool)
        else:
            projected = _cast_shadow(footprint)
        real = visible == shade
        owned = footprint | projected
        preserved = region.get("preserved_pixels", ())
        if preserved:
            # A witnessed isolated left-edge pixel is retained, not reused
            # as ink or inferred as part of the replacement shadow.
            if len(preserved) != 1:
                return False
            px, py = preserved[0]
            if px != 0 or not 0 <= py < h or owned[py, px] or not real[py, px]:
                return False
            real[py, px] = False
            owned[py, px] = True
        if not np.array_equal(real, projected):
            return False
    return (footprint.sum() == len(ink) and np.array_equal(footprint, visible == 0)
            and not np.any(fill == 0) and np.array_equal(fill[~owned], visible[~owned]))


def _observed_palette_style(region, lines, reserved, *, allow_atlas=False):
    """Select the dominant measured foreground ramp, never another run's colors."""
    if region.get("source_default_style"):
        return None
    styles = Counter(style for row in lines for char, style in row if not char.isspace())
    if not styles:
        return None
    style, count = styles.most_common(1)[0]
    split_default = False
    measured_aliases = ()
    if count * 2 <= styles.total():
        if not allow_atlas:
            return None
        # On the capacity retry, punctuation around a caption need not
        # outvote the measured color of the letters themselves.
        letters = Counter(tag for row in lines for ch, tag in row if ch.isalnum())
        if not letters:
            return None
        style, count = letters.most_common(1)[0]
        if count * 2 <= letters.total():
            # A quantized screenshot can split the nominal default ramp
            # between its System tag and its measured hexadecimal tag.
            split_default = region["atlas"] is not None and letters["0"] >= 2
            if not split_default:
                # Two quantized tags may describe the same measured ramp.
                # Decide from measured foreground indices, not the labels
                # or synthesized tiles, and only on the capacity retry.
                tags=tuple(styles)
                if len(tags)!=2 or any(tag not in region["styles"] for tag in tags):
                    return None
                measured_aliases=tags
                style=tags[0]
    if (not split_default and style not in region["styles"]
            and (not allow_atlas or region["atlas"] is None or not style.isdecimal())):
        return None
    width = region["width"]
    shape = (len(lines) * 16, width)
    bits = _unpack_pixels(region["ink"])
    ink = np.unpackbits(bits)[:shape[0] * width].reshape(shape)
    indices = np.zeros_like(ink)
    indices[ink != 0] = _unpack_pixels(region["ink_palette"])
    observed = defaultdict(set)
    for row, (line, advances) in enumerate(zip(lines, region["advances"])):
        pos = 0
        for (_, tag), width in zip(line, advances):
            if (tag == style or tag in measured_aliases
                    or (split_default and (tag == "0" or tag in region["styles"]))):
                y, x = _glyph_pixels(ink, row, pos, width)
                observed[tag].update(indices[16 * row + y, pos + x].tolist())
            pos += width
    if measured_aliases:
        first,second=(observed[k]-reserved for k in measured_aliases)
        if len(first&second)>=5 and (first<=second or second<=first) and abs(len(first)-len(second))<=1:
            return style,sorted(first|second)
        return None
    if split_default:
        default_ids = observed["0"] - reserved
        if len(default_ids) < 3:
            return None
        aliases = [tag for tag, ids in observed.items()
                   if tag.startswith("#") and tag in region["styles"]
                   and default_ids <= ids - reserved
                   and (letters["0"] + letters[tag]) * 2 > letters.total()]
        if len(aliases) != 1:
            return None
        style = aliases[0]
    if ids := sorted(observed[style] - reserved):
        return style, ids
    return None


def _explicit_source_ramps(region, original, target, reserved):
    """Measure explicitly retained source styles separately on capacity retry."""
    tags={t for row in target for c,t in row if not c.isspace()}
    source={t for row in original for c,t in row if not c.isspace()}
    if (not tags or not tags <= source or region.get("inline_art")
            or not all(t in region["styles"] or (t.isdecimal() and region["atlas"] is not None) for t in tags)):
        return {}
    width=region["width"]
    mask=_unpack_mask(region["ink"], count=16*width*len(original)).reshape(16*len(original),width)
    colors=np.zeros_like(mask)
    colors[mask!=0]=_unpack_pixels(region["ink_palette"])
    out={tag:set() for tag in tags}
    for y,(line,advances) in enumerate(zip(original,region["advances"])):
        start=0
        for (char,tag),width in zip(line,advances):
            if tag in out and not char.isspace():
                yy,xx=_glyph_pixels(mask,y,start,width)
                out[tag].update(colors[16*y+yy,start+xx].tolist())
            start+=width
    candidates={tag:sorted(ids-reserved) for tag,ids in out.items()}
    return candidates if all(candidates.values()) else {}


class _PicturePaletteCapacityError(ValueError):
    pass


def render_asset(
    data,
    regions,
    atlases,
    target_glyphs,
    *,
    fit_width=False,
    redraw_source=False,
    placements=None,
    _coverage=None,
    _as_image=False,
):
    """Paint changed regions from the same original raster on every import."""
    options = dict(fit_width=fit_width, redraw_source=redraw_source,
                   placements=placements, _coverage=_coverage, _as_image=_as_image)
    saved_coverage = _coverage.copy() if _coverage is not None else None
    try:
        return _render_asset(data, regions, atlases, target_glyphs, **options)
    except _PicturePaletteCapacityError:
        # Only reuse measured source colours after running out of palette slots.
        if saved_coverage is not None:
            _coverage[:] = saved_coverage
        return _render_asset(data, regions, atlases, target_glyphs, **options,
                             _reuse_measured_palette=True)


def _render_local_palettes(original, regions, atlases, target_glyphs, placements, redraw_source, _as_image):
    """Recreate the palette on the same crop that was used for recognition."""
    composed = original.copy()
    sheet = bool(regions[0][0].get("grid"))
    groups = defaultdict(list)
    for index, (region, text) in enumerate(regions):
        groups[region["frame"] if sheet else index].append((region, text))
    coverage = None if sheet else np.zeros((original.height, original.width), np.uint8)
    raster = np.asarray(original.convert("RGBA")).view(">u4")[:, :, 0] if placements and not sheet else None
    for entries in groups.values():
        if not redraw_source and all(v == r["text"] for r, v in entries):
            continue
        region = entries[0][0]
        scale = region["scale"]
        if sheet:
            ox, oy, right, bottom = manual_placement_limits(region, original.size)
        else:
            ox, oy, right, bottom = placement_limits(region)
            ox, oy = min(ox, region["x"]), min(oy, region["y"])
            right = max(right, region["x"] + region["width"])
            bottom = max(bottom, region["y"] + region["height"])
        box = (ox*scale, oy*scale, right*scale, bottom*scale)
        source = original.crop(box)
        if not sheet and (setting := placements.get(region.get("picture_id"))):
            l, t, r, b = checked_placement(region, setting, original.size)["bounds"]
            new_x, new_y = min(ox, l), min(oy, t)
            right, bottom = max(right, r), max(bottom, b)
            expanded = (new_x*scale, new_y*scale, right*scale, bottom*scale)
            if expanded != box:
                # Extend the raster without adding colours to the source palette.
                tile_image = Image.new(source.mode, ((right-new_x)*scale, (bottom-new_y)*scale),
                                       source.getpixel((0, 0)))
                tile_image.paste(source, ((ox-new_x)*scale, (oy-new_y)*scale))
                source = tile_image
                ox, oy, box = new_x, new_y, expanded

        def relative(bounds, x=ox, y=oy):
            l, t, r, b = bounds
            return [l-x, t-y, r-x, b-y]

        local_entries, overrides = [], {}
        for entry, value in entries:
            key = entry.get("picture_id")
            local = {**entry, "x": entry["x"] - ox, "y": entry["y"] - oy}
            local.pop("grid", None)
            for field in ("placement", "center_layout"):
                if field in entry:
                    local[field] = {**entry[field], "bounds": relative(entry[field]["bounds"])}
            for field in ("limits", "text_space"):
                if field in entry:
                    local[field] = relative(entry[field])
            if "margin_obstacles" in entry:
                local["margin_obstacles"] = [(y-oy, a-ox, b-ox) for y, a, b in entry["margin_obstacles"]]
            if key in placements:
                bounds = placements[key]["bounds"]
                if not sheet:
                    local["_manual_pixels"] = manual_pixels(entry, bounds, raster, regions)
                overrides[key] = {**placements[key], "bounds": relative(bounds)}
            local_entries.append((local, value))
        marks = None if sheet else np.zeros((bottom-oy, right-ox), np.uint8)
        patch = render_asset(source, local_entries, atlases, target_glyphs, redraw_source=redraw_source,
                             placements=overrides, _coverage=marks, _as_image=True)
        if sheet:
            composed.paste(patch, box)
            for key, (l, t, r, b) in patch.info.get("expanded_bounds", {}).items():
                composed.info.setdefault("expanded_bounds", {})[key] = [l+ox, t+oy, r+ox, b+oy]
            continue
        changed = np.any(np.asarray(patch) != np.asarray(source), axis=2)
        marks = marks.repeat(scale, axis=0).repeat(scale, axis=1)
        prior = coverage[box[1]:box[3], box[0]:box[2]]
        if ((prior == 2) & (marks == 2)).any():
            raise PictureLayoutError(region, 1, 0, "文字与相邻区域重叠")
        visible = ((prior == 0) & changed) | ((marks != 0) & (marks >= prior))
        composed.paste(patch, box, Image.fromarray(visible))
        np.maximum(prior, marks, out=prior)
    if _as_image:
        return composed
    out = BytesIO()
    composed.save(out, format=original.format)
    return out.getvalue()


class _IndexedCanvas:
    """Shared pixels, editable palette and stroke ownership for one image."""

    def __init__(self, image, original, regions, atlases, target_glyphs, placements,
                 fit_width, redraw_source, coverage, reuse_palette):
        self.image, self.original = image, original
        self.regions, self.atlases, self.target_glyphs = regions, atlases, target_glyphs
        self.placements, self.redraw_source = placements, redraw_source
        self.reuse_palette = reuse_palette
        self.pixels = np.array(image)
        self.scale = regions[0][0]["scale"]
        self.original_cells = self.pixels[::self.scale, ::self.scale]
        self.canvas = self.original_cells.copy()
        self.colors = list(zip(*[iter(image.getpalette())] * 3))
        self.used = set(np.unique(self.pixels).tolist())
        self.transparent = image.info.get("transparency")
        self.reserved = {0} | ({self.transparent} if isinstance(self.transparent, int) else set())
        if isinstance(self.transparent, bytes):
            self.reserved.update(i for i, alpha in enumerate(self.transparent) if alpha != 255)
        self.lookup = {rgb: i for i, rgb in enumerate(self.colors) if i not in self.reserved}
        self.available = [i for i in range(255, 0, -1) if i not in self.used and i not in self.reserved]
        self.can_fit = fit_width and is_fitted_strip(original.size, [r for r, _ in regions])
        # Occupancy distinguishes decorative shadow (1) from foreground ink (2).
        self.painted = coverage
        if self.painted is None and len(regions) > 1:
            self.painted = np.zeros(self.canvas.shape, np.uint8)
        self.ink_indices = None
        self.expanded = {}

    def finish(self, data, _as_image):
        pixels, image = self.pixels, self.image
        for region, _ in self.regions:
            for dx, dy in region.get("preserved_pixels", ()):
                x, y = region["x"] + dx, region["y"] + dy
                self.canvas[y, x] = self.original_cells[y, x]
        if self.scale == 2 and not self.can_fit:
            # Update only changed native cells: leave separately drawn high-
            # resolution pixels untouched and preserve a partial edge cell.
            changed = self.canvas != pixels[::2, ::2]
            expanded = self.canvas.repeat(2, 0).repeat(2, 1)[:image.height, :image.width]
            mask = changed.repeat(2, 0).repeat(2, 1)[:image.height, :image.width]
            pixels = np.where(mask, expanded, pixels)
        else:
            pixels = self.canvas.repeat(self.scale, 0).repeat(self.scale, 1)
        if pixels.shape[::-1] != image.size:
            resized = Image.new("P", pixels.shape[::-1])
            resized.info.update(image.info)
            image = resized
        else:
            image = image.copy()
        image.frombytes(pixels.tobytes())
        image.putpalette(bytes(v for color in self.colors for v in color))
        if _as_image:
            preview = image if self.original.mode == "P" else image.convert(self.original.mode)
            if self.expanded:
                preview.info["expanded_bounds"] = self.expanded
            return preview
        if data.startswith(b"XYZ1"):
            palette = bytes(image.getpalette()).ljust(768, b"\x00")
            return (
                b"XYZ1"
                + struct.pack("<HH", *image.size)
                + zlib.compress(palette + image.tobytes())
            )
        out = BytesIO()
        if self.original.mode != "P":
            image = image.convert(self.original.mode)
        image.save(out, format=self.original.format or "PNG")
        return out.getvalue()

    def palette_index(self, color):
        index = self.lookup.get(color)
        if index is None:
            if not self.available:
                return None
            index = self.available.pop()
            if index < len(self.colors) and self.lookup.get(self.colors[index]) == index:
                del self.lookup[self.colors[index]]
            self.colors.extend([(0, 0, 0)] * max(0, index + 1 - len(self.colors)))
            self.colors[index] = color
            self.lookup[color] = index
        elif index in self.available:
            self.available.remove(index)
        return index

    def nearest_source_ink(self, color):
        if self.ink_indices is None:
            self.ink_indices = {
                i for row, _ in self.regions
                for i in zlib.decompress(bytes.fromhex(row["ink_palette"]))
                if i in self.used and i not in self.reserved
            }
        rgb = np.asarray(color, np.int16)
        matches = defaultdict(list)
        for index in self.ink_indices:
            distance = int(np.abs(rgb - self.colors[index]).max())
            if distance <= 6:
                matches[distance].append(index)
        if matches and len(best := matches[min(matches)]) == 1:
            return best[0]
        return None


class _RegionPainter:
    """Lay out and paint one field against the immutable source raster."""

    def __init__(self, surface, region, text):
        self.surface = surface
        self.region, self.text = region, text
        self.override = surface.placements.get(region.get("picture_id"))
        self.shadow_space = region.get("text_space")
        self.shadow_mask = None

    def paint(self):
        if not self._prepare_text():
            return
        self._select_colors()
        self._measure()
        background = None if self.surface.can_fit else self._restore_background()
        self._place()
        desired, shadow_end = self._wrap()
        if (not self.same_letters and not self.surface.can_fit and
                (len(self.rows) > self.line_count or (self.line_count == 1 and desired > self.w))):
            size = self.w, self.h
            self._fit_lines(background, desired)
            if (self.w, self.h) != size:
                self._expanded_bounds()
        self._align(desired, shadow_end)
        self._fit_strokes(background)
        if (self.surface.can_fit and self.text == self.region["text"]
                and self.w == self.region["width"] and not self.surface.redraw_source):
            return True
        self._begin_paint()
        if self.same_letters:
            self._read_source_ink()
        for visual_row, (line, start, stop, pos) in enumerate(self.rows[:self.line_count]):
            self._paint_row(visual_row, line, start, stop, pos)
        self._finish_paint()

    def _prepare_text(self):
        self.near_colors = {}
        self.automatic_style = COLOR.search(self.text) is None
        if (
            self.text == self.region["text"]
            and not self.surface.can_fit
            and not self.surface.redraw_source
            and not self.override
        ):
            return False
        self.x, self.y, self.w, self.h = (self.region[k] for k in ("x", "y", "width", "height"))
        self.original_lines = _inline_styled_lines(self.region,self.region["text"])
        try:
            self.target_lines = _inline_styled_lines(self.region, self.text)
        except PictureLayoutError:
            raise
        except ValueError as exc:
            raise PictureLayoutError(self.region, 1, 0, str(exc)) from exc
        self.glyphs,self.sprites = _source_inline_glyphs(self.region,self.surface.original_cells,self.surface.target_glyphs)
        if self.region.get("vertical") and self.text != self.region["text"]:
            self.target_lines = [[glyph] for row in self.target_lines for glyph in row] or [[]]
        self.same_letters = _plain_lines(self.original_lines) == _plain_lines(self.target_lines)
        if not self.same_letters:
            missing = [(i, j, ch) for i, line in enumerate(self.target_lines, 1)
                       for j, (ch, _) in enumerate(line) if glyph_key(self.region, ch) not in self.glyphs]
            if missing:
                line, column, char = missing[0]
                absent = "".join(dict.fromkeys(ch for _, _, ch in missing))
                raise PictureLayoutError(self.region, line, column, f"目标字体缺少字符：{absent}",
                                         char=char, reason="missing-glyph", geometry={"missing_count": len(absent)})
        if not self.same_letters and self.region.get("bold"):
            keys = {glyph_key(self.region, char) for row in self.target_lines for char, _ in row}
            self.glyphs = {key: _bold_glyph(self.glyphs[key]) for key in keys}
        if self.same_letters and self.automatic_style and not (self.surface.can_fit or self.surface.redraw_source or self.override):
            # With no explicit recolor request, unchanged lettering keeps its
            # existing source glyph pixels even if the style tags were omitted.
            return False
        return True

    def _select_colors(self):
        self.observed_ids = ()
        self.retained_ramps={}
        # A quantized indexed picture may have both an approximate System
        # match and an exact sampled ramp. Prefer the source indices when
        # that single ramp accounts for every foreground pixel on the line.
        if (not self.same_letters and self.region.get("styles")
                and self.surface.original.mode == "P" and self.surface.transparent is None
                and len(self.original_lines) == 1 and not self.sprites):
            ids = _unpack_pixels(self.region["ink_palette"])
            yy, _ = np.nonzero(_unpack_mask(self.region["ink"], count=16*self.region["width"]).reshape(16, -1))
            colors = np.asarray(self.surface.colors, dtype=np.int32)
            for tag in self.region["styles"]:
                tile = self._texture(tag)
                if (len(yy) == len(ids) and len(ids) and np.array_equal(tile[(yy+2) % 16, 0], colors[ids])
                        and not np.ptp(tile, axis=1).any() and not np.isin(ids, _source_paper(self.region)).any()):
                    ramp = np.unique(ids)
                    self.retained_ramps[tag] = ramp.tolist()
                    if self.automatic_style:
                        self.target_lines = [[(char, tag) for char, _ in row] for row in self.target_lines]
                    break
        if self.surface.reuse_palette and not self.automatic_style and not self.override and not self.same_letters:
            reserved = self.surface.reserved
            # On an opaque, full palette the original pen can be slot zero.
            # Reuse that index only for its measured style, never recolour it.
            if self.surface.transparent is None and _source_uses_only_zero_ink(
                self.region, self.surface.original_cells, cast=self.region["shadow"] is not None
            ):
                reserved = reserved - {0}
            self.retained_ramps = _explicit_source_ramps(self.region, self.original_lines, self.target_lines, reserved)
        self.retained_colors={tag:np.asarray([self.surface.colors[i] for i in indices],np.int32)
                         for tag,indices in self.retained_ramps.items()}
        if (not self.surface.available or self.surface.reuse_palette) and self.automatic_style and not self.override and not self.same_letters:
            observed = _observed_palette_style(self.region, self.original_lines, self.surface.reserved,
                                               allow_atlas=self.surface.reuse_palette)
            if (observed is None and self.surface.reuse_palette and self.surface.transparent is None
                    and _source_uses_only_zero_ink(self.region, self.surface.original_cells)):
                # Reuse the original ink index; never reclaim or recolor its palette slot.
                observed = _observed_palette_style(self.region, self.original_lines, self.surface.reserved - {0}, allow_atlas=True)
            if observed:
                style, self.observed_ids = observed
                self.observed_rgb = np.asarray([self.surface.colors[i] for i in self.observed_ids], np.int32)
                self.target_lines = [[(char, style) for char, _ in row] for row in self.target_lines]

    def _measure(self):
        self.widths = [
            [
                self.region["advances"][li][n] if self.same_letters else self.glyphs[glyph_key(self.region, ch)][0]
                for n, (ch, _) in enumerate(line)
            ]
            for li, line in enumerate(self.target_lines)
        ]
        self.clip_top = 0
        self.pitch = self.region.get("row_pitch", 16)
        self.source_baselines = self.region.get("source_baselines")
        self.line_count = (
            len(self.region["advances"]) if self.pitch != 16 or self.source_baselines else (self.clip_top + self.h + 15) // 16
        )
        self.source_line_count = self.line_count
        self.source_width = self.w

    def _restore_background(self):
        bg = _source_paper(self.region)
        left, right = self.x, self.x + self.w
        if "limits" in self.region:
            left = max(left, self.region["limits"][0])
            right = min(right, self.region["limits"][2])
        target = self.surface.canvas[self.y:self.y+self.h, left:right]
        restore = np.broadcast_to(bg, (self.h, self.w))[:, left-self.x:right-self.x]
        if self.surface.painted is None:
            target[:] = restore
        else:
            # An adjacent translated glyph may use a verified blank edge row.
            np.copyto(target, restore, where=self.surface.painted[self.y:self.y+self.h, left:right] == 0)
        return bg

    def _place(self):
        self.placement = None
        automatic = default_placement(self.region)
        if not self.surface.can_fit and (self.override or not self.same_letters):
            self.placement = (
                checked_placement(self.region, self.override, self.surface.original.size) if self.override else automatic
            )
            self.x, self.y, right, bottom = self.placement["bounds"]
            self.w, self.h = right - self.x, bottom - self.y
            capacity = (self.h + self.clip_top + self.pitch - 1) // self.pitch
            self.line_count = capacity if self.override and not self.same_letters else min(self.source_line_count, capacity)
        if self.placement and self.placement["align"] == "center" and "center_layout" in self.region:
            for line, metrics, prefix in zip(self.target_lines, self.widths, self.region["center_layout"].get("source_padding", ())):
                if prefix and "".join(ch for ch, _ in line).startswith(prefix):
                    metrics[:len(prefix)] = [0] * len(prefix)
        self.auto_space = self.region.get("text_space") if self.placement and not self.override and not self.same_letters and "center_layout" not in self.region else None
        if self.auto_space:
            # Preserve the alignment anchor when exposing the verified side margins.
            self.x, right = self.auto_space[0], self.auto_space[2]
            self.w = right - self.x
        self.centered = (self.placement and not self.override and not self.same_letters
                         and self.region["placement"]["align"] == "center")
        self.visible_width = not self.surface.can_fit and not self.same_letters and (
            self.placement is None or self.placement["align"] in ("left", "right") or self.centered
        )

    def _extent(self, ch, advance):
        bounds = _glyph_bounds(self.glyphs[glyph_key(self.region, ch)])
        if not bounds:
            return 0, advance
        left = bounds[0] if self.right_aligned or self.centered else min(0, bounds[0])
        return left, bounds[2] if self.visible_width else max(advance, bounds[2])

    def _wrap(self):
        # Physical rows retain offsets into the editable text so validation can
        # highlight the exact suffix even after several soft line breaks.
        wrap = not self.same_letters and self.line_count > 1 and not self.surface.can_fit
        insets = self.region["placement"].get("row_indents", ())
        def row_indent(index):
            if not insets or self.same_letters or index >= len(insets) or not insets[index]:
                return 0
            return max(0, self.region["x"] + insets[index] - self.x)
        self.right_aligned = self.placement and self.placement["align"] == "right" and not self.same_letters
        self.rows = []
        desired = shadow_end = 0
        if self.right_aligned or self.centered:
            self.rows = _aligned_rows(self.region, self.target_lines, self.glyphs, self.w, wrap, row_indent,
                                      use_source_edge=self.right_aligned and not self.override, center=self.centered)
        else:
            for li, line in enumerate(self.target_lines):
                start = 0
                pos = indent = row_indent(len(self.rows))
                for letter, (ch, _) in enumerate(line):
                    adv = self.widths[li][letter]
                    left, right = 0, adv
                    if self.surface.can_fit and not self.same_letters and self.region["shadow"] is not None:
                        bounds = _glyph_bounds(self.glyphs[glyph_key(self.region, ch)])
                        if bounds:
                            shadow_end = max(shadow_end, pos + bounds[2] + 1)
                    if not self.same_letters and (wrap or self.surface.can_fit or self.visible_width):
                        left, right = self._extent(ch, adv)
                    if wrap and letter > start and pos + right > self.w:
                        self.rows.append((li, start, letter, indent))
                        start, pos = letter, 0
                    if wrap and letter == start:
                        indent = pos = row_indent(len(self.rows)) - left
                    desired = max(desired, pos + right)
                    pos += adv
                self.rows.append((li, start, len(line), indent))
        return desired, shadow_end

    def _fit_lines(self, background, desired):
        if self.region.get("vertical") or self.sprites or len(self.target_lines) != len(self.original_lines):
            return
        for lines in (self.original_lines, self.target_lines):
            values = _plain_lines(lines)
            if any(not value.strip() for value in values) or any(
                value.lstrip().startswith(("・", "●", "◆", "★", "※", "【", "■")) for value in values[1:]
            ):
                return
        count = len(self.target_lines)
        if count > self.line_count:
            return
        insets = self.region["placement"].get("row_indents", ())
        available = [self.w] * count
        for i, inset in enumerate(insets[:count]):
            if inset:
                available[i] -= max(0, self.region["x"] + inset - self.x)
        original = self.target_lines, self.widths, self.rows
        limit = self.line_count
        letters = sum(map(len, self.target_lines))
        while count <= min(limit, letters):
            if count > 1:
                lines = _paragraph_lines(self.target_lines, self.widths, available, self._extent)
                if lines:
                    self.target_lines = lines
                    self.widths = [[self.glyphs[glyph_key(self.region, ch)][0] for ch, _ in row] for row in lines]
                    self._wrap()
                    if len(self.rows) <= count:
                        if count > self.line_count:
                            self.h += (count - self.line_count) * self.pitch
                            self.line_count = count
                            self.auto_space = None
                        return
                    self.target_lines, self.widths, self.rows = original
            if count == self.line_count and not self.override:
                box = (self.x, self.y, self.x+self.w, self.y+self.h)
                width, rows = overflow_room(self.region, box, self.surface.pixels, background, self.surface.regions)
                if self.w < desired <= width:
                    self.w = width
                    self.auto_space = None
                    return
                limit += rows
            count += 1
            available.append(self.w)

    def _expanded_bounds(self):
        # A shadow may use the next clear pixel without moving the baseline.
        _, _, edge, floor = manual_placement_limits(self.region, self.surface.original.size)
        extra = int(self.region["shadow"] is not None)
        right, bottom = self.x + self.w, self.y + self.h
        box = [self.x, self.y, min(edge, right+extra), min(floor, bottom+extra)]
        mask = manual_pixels(self.region, box, self.surface.pixels, self.surface.regions)
        if mask is not None:
            if box[2] > right and not mask[:self.h, -1].any():
                box[2] = right
            if box[3] > bottom and not mask[-1, :self.w].any():
                box[3] = bottom
        self.shadow_space, self.shadow_mask = box, mask
        if key := self.region.get("picture_id"):
            self.surface.expanded[key] = box

    def _align(self, desired, shadow_end):
        if len(self.rows) > self.line_count:
            message = f"译文排版后需要{len(self.rows)}行，文字区域最多容纳{self.line_count}行"
            li, start, _, _ = self.rows[self.line_count]
            raise PictureLayoutError(self.region, li + 1, start, message,
                                     char=self.target_lines[li][start][0] if self.target_lines[li] else None)
        if self.surface.can_fit:
            limit = 320 // self.surface.scale - 16
            if desired > limit:
                li = max(range(len(self.widths)), key=lambda n: sum(self.widths[n]))
                col = next(
                    (
                        i
                        for i, total in enumerate(np.cumsum(self.widths[li]))
                        if total > limit
                    ),
                    max(0, len(self.widths[li]) - 1),
                )
                raise PictureWidthError(
                    self.region,
                    li + 1,
                    col,
                    (desired + 16) * self.surface.scale,
                    320,
                    window=True,
                )
            self.w = min(max(desired, shadow_end), limit)
            self.surface.canvas = _resize_strip(self.surface.canvas, self.region, self.w)
        if self.placement and not (self.right_aligned or self.centered) and self.placement["align"] != "left":
            for i, (li, start, stop, indent) in enumerate(self.rows):
                spare = max(0, self.w - sum(self.widths[li][start:stop]) - indent)
                self.rows[i] = li, start, stop, indent + (spare // 2 if self.placement["align"] == "center" else spare)
        edge = self.region.get("outline")
        self.rim, self.outline = OUTLINES[edge] if edge and not self.same_letters else (0, ())
        if self.outline and self.placement and self.placement["align"] == "left":
            self.rows = [(li, start, stop, pos + self.rim) for li, start, stop, pos in self.rows]

    def _fit_strokes(self, bg):
        self.allowed_pixels = None
        self.baseline_shift = 0
        if self.placement and not self.same_letters:
            # A tightly cropped source line may have shorter ascenders than
            # its translation. Only the ink needs to fit the verified rectangle.
            upper, lower = None, None
            for visual_row, (li, start, stop, _) in enumerate(self.rows[:self.line_count]):
                for ch, _ in self.target_lines[li][start:stop]:
                    if ch in self.sprites and len(self.sprites[ch]) == self.h:
                        # A full-height sprite fills its cell independently of the text baseline.
                        continue
                    bounds = _glyph_bounds(self.glyphs[glyph_key(self.region, ch)])
                    if bounds:
                        base_y = visual_row * self.pitch + (0 if "font_size" in self.region else 2)
                        first = base_y + bounds[1] - self.rim
                        last = base_y + bounds[3] + self.rim
                        upper = first if upper is None else min(upper, first)
                        lower = last if lower is None else max(lower, last)
            if upper is not None:
                original_clip = self.clip_top
                if lower - self.h > upper and self.auto_space:
                    # Prefer the original frame. Borrow at most two verified
                    # rows only when the strokes need them.
                    top, bottom = self.auto_space[1], self.auto_space[3]
                    self.clip_top -= self.y - top
                    self.y, self.h = top, bottom - top
                fits = lower - self.h <= upper
                if fits:
                    self.clip_top = min(upper, max(self.clip_top, lower - self.h))
                if (not self.override and self.region.get("kind") == "fixed"
                        and (not fits or self.region.get("preserved_pixels"))):
                    fit = _fit_baseline_on_background(
                        self.region, self.rows[:self.line_count], self.target_lines, self.widths, self.glyphs, self.surface.pixels,
                        self.surface.painted, bg, self.x, self.y, self.w, self.h, self.pitch, self.clip_top,
                        transparency=self.surface.transparent, margin=0 if fits else 2,
                    )
                    if fit is not None:
                        self.y, self.clip_top, self.allowed_pixels = fit
                        self.h = len(self.allowed_pixels)
                self.baseline_shift = self.y - self.placement["bounds"][1] + original_clip - self.clip_top
        if self.override:
            self.allowed_pixels = (self.region["_manual_pixels"] if "_manual_pixels" in self.region else
                                   manual_pixels(self.region, self.override["bounds"], self.surface.pixels, self.surface.regions))
        if self.placement:
            self.allowed_pixels = _protect_margin(self.region, self.x, self.y, self.w, self.h, self.allowed_pixels)

    def _begin_paint(self):
        self.rect = self.surface.canvas[self.y:self.y+self.h, self.x:self.x+self.w]
        self.touched = np.zeros(self.rect.shape, np.uint8) if self.surface.painted is not None or self.outline else None
        self.prior = self.surface.painted[self.y:self.y+self.h, self.x:self.x+self.w] if self.surface.painted is not None else None
        self.check_overlap = self.prior is not None and (self.prior == 2).any()
        self.first_contact = None

    def mark_strokes(self, py, px, line, column, char):
        self.touched[py, px] = 2
        if self.check_overlap and self.first_contact is None:
            hits = np.flatnonzero(self.prior[py, px] == 2)
            if hits.size:
                j = hits[0]
                self.first_contact = (line, column, char, self.x + int(px[j]), self.y + int(py[j]))

    def draw_shadow(self, py, px, color):
        if self.allowed_pixels is not None or self.check_overlap:
            free = self.allowed_pixels[py, px] if self.allowed_pixels is not None else np.ones(py.shape, bool)
            if self.check_overlap:
                free &= self.prior[py, px] != 2
            py, px = py[free], px[free]
            if not np.isscalar(color):
                color = color[free]
        if self.outline:
            free = self.touched[py, px] != 2
            py, px = py[free], px[free]
        self.rect[py, px] = color
        if self.touched is not None:
            self.touched[py, px] = np.maximum(self.touched[py, px], 1)

    def _draw_margin_shadow(self, py, px, shade):
        """Paint only the part of a translated drop shadow outside the layout box."""
        space = self.shadow_space
        if not space or self.override or self.surface.can_fit:
            return
        left, top, right, bottom = space
        py, px = py + self.y, px + self.x
        free = (py >= top) & (py < bottom) & (px >= left) & (px < right)
        if self.shadow_mask is not None:
            free[free] = self.shadow_mask[py[free] - top, px[free] - left]
        for row, start, stop in self.region.get("margin_obstacles", ()):
            free &= ~((py == row) & (px >= start) & (px < stop))
        py, px = py[free], px[free]
        # These pixels lie outside self.touched. Record them on the shared
        # canvas so a neighbouring field restores only unpainted background.
        painted = self.surface.painted
        if painted is not None:
            free = painted[py, px] == 0
            py, px = py[free], px[free]
            painted[py, px] = 1
        self.surface.canvas[py, px] = shade

    def _read_source_ink(self):
        bits = _unpack_pixels(self.region["ink"])
        self.source_ink = np.unpackbits(bits)[: self.source_line_count * 16 * self.source_width].reshape(
            -1, self.source_width
        )
        self.original_shadow = None
        if self.region["shadow"] is not None and "source_shadow" in self.region:
            raw = zlib.decompress(bytes.fromhex(self.region["source_shadow"]))
            self.original_shadow = np.unpackbits(np.frombuffer(raw, np.uint8))[
                : self.source_ink.size
            ].reshape(self.source_ink.shape)
        self.shadow_colors = None
        if "source_shadow_colors" in self.region:
            self.shadow_colors = np.zeros_like(self.source_ink)
            self.shadow_colors[self.original_shadow != 0] = _unpack_pixels(self.region["source_shadow_colors"])
        self.source_colors = np.zeros_like(self.source_ink)
        self.source_colors[self.source_ink != 0] = _unpack_pixels(self.region["ink_palette"])

    def _texture(self, arg):
        if arg.startswith("#"):
            texture = self.region["styles"].get(arg)
            if texture:
                tile = np.frombuffer(bytes.fromhex(texture), np.uint8).reshape(16, 16, 3)
            else:
                tile = np.broadcast_to(tuple(bytes.fromhex(arg[1:])), (16, 16, 3))
        elif self.region["atlas"] is not None:
            tile = self.surface.atlases[self.region["atlas"]][int(arg)]
        else:
            raise ValueError(f"{self.region['file']}: missing System graphic for {arg}")
        return tile

    def _source_letter(self, li, letter, pos, source_pos, baseline):
        source_advance = self.region["advances"][li][letter]
        yy, xx = _glyph_pixels(self.source_ink, li, source_pos, source_advance)
        if self.original_shadow is not None:
            # The last glyph's shadow can extend past its advance.
            end = (
                self.source_width
                if letter + 1 == len(self.target_lines[li])
                else source_pos + source_advance
            )
            sy, sx = np.nonzero(
                self.original_shadow[16 * li : 16 * (li + 1), source_pos:end]
            )
            sy, sx = sy + baseline - self.clip_top, sx + pos
            fits = (sy >= 0) & (sy < self.h) & (sx >= 0) & (sx < self.w)
            shades = self.region["shadow"] if self.shadow_colors is None else self.shadow_colors[
                li * 16 + sy[fits] - baseline + self.clip_top,
                source_pos + sx[fits] - pos,
            ]
            self.draw_shadow(sy[fits], sx[fits], shades)
        return yy, xx

    def _paint_row(self, visual_row, li, start, stop, pos):
        active = None
        baseline = self.source_baselines[li] if self.same_letters and self.source_baselines else visual_row * self.pitch
        source_pos = 0
        for letter in range(start, stop):
            ch, arg = self.target_lines[li][letter]
            if active != arg:
                active = arg
                tile = self._texture(arg)
            adv = self.widths[li][letter]
            leading_blank_outside = self.right_aligned and ch.isspace() and pos < 0
            if (not self.same_letters or self.override) and (
                leading_blank_outside or (pos + adv > self.w and (not self.visible_width or ch.isspace()))
            ):
                needed = self.w - pos if leading_blank_outside else pos + sum(self.widths[li][letter:stop])
                raise PictureWidthError(self.region, li + 1, letter, needed, self.w, char=ch)
            self._paint_glyph(li, letter, tile, pos, baseline, source_pos)
            pos += adv
            if self.same_letters:
                source_pos += adv

    def _paint_glyph(self, li, letter, tile, pos, baseline, source_pos):
        ch, arg = self.target_lines[li][letter]
        if self.same_letters:
            yy, xx = self._source_letter(li, letter, pos, source_pos, baseline)
        else:
            _, bearing_x, bearing_y, gw, gh, bits = self.glyphs[glyph_key(self.region, ch)]
            yy, xx = np.where(np.frombuffer(bits.encode(), np.uint8).reshape(gh, gw) == 49)
            xx += bearing_x
            yy += bearing_y + (0 if "font_size" in self.region else 2)
        if not len(yy):
            return
        sy, sx = baseline + yy - self.clip_top, pos + xx
        if not self.same_letters and ch in self.sprites and len(self.sprites[ch]) == self.h:
            sy = yy
        casts_shadow = self.region["shadow"] is not None and ch not in self.sprites and not (
            self.same_letters and self.original_shadow is not None
            or not self.same_letters and self.region.get("source_shadow_only")
        )
        fits = (sy >= 0) & (sx >= 0) & (sy < self.h) & (sx < self.w)
        if not fits.all():
            # Keep the first bad character for selection, measure the entire visual line for resizing.
            left, right = int(sx.min()), int(sx.max()) + 1
            if not self.same_letters and (left < 0 or right > self.w):
                _, start, stop, pen = next(row for row in self.rows if row[0] == li and row[1] <= letter < row[2])
                for j in range(start, stop):
                    key = glyph_key(self.region, self.target_lines[li][j][0])
                    advance = self.widths[li][j]
                    bounds = _glyph_bounds(self.glyphs[key])
                    left = min(left, pen + (bounds[0] if bounds else 0))
                    right = max(right, pen + (bounds[2] if bounds else advance))
                    pen += advance
            raise PictureLayoutError.pixels(
                self.region, li+1, letter, ch, left, right, sy, self.w, self.h, self.baseline_shift
            )
        if self.allowed_pixels is not None:
            blocked = np.flatnonzero(~self.allowed_pixels[sy, sx])
            if blocked.size:
                i = blocked[0]
                raise PictureLayoutError(
                    self.region, li + 1, letter, f"字形与保留的图像像素重叠（{self.x+sx[i]},{self.y+sy[i]}）", char=ch
                )
        if casts_shadow and not self.outline:
            py, px = sy + 1, sx + 1
            fits = (py >= 0) & (py < self.h) & (px >= 0) & (px < self.w)
            shade = self.region["shadow"]
            if not self.same_letters and not fits.all():
                self._draw_margin_shadow(py[~fits], px[~fits], shade)
            self.draw_shadow(py[fits], px[fits], shade)
        if self.touched is not None:
            self.mark_strokes(sy, sx, li + 1, letter, ch)
        if ch in self.sprites or (self.same_letters and arg == self.original_lines[li][letter][1]):
            if self.same_letters:
                self.rect[sy, sx] = self.source_colors[li * 16 + yy, source_pos + xx]
            else:
                self.rect[sy, sx] = self.sprites[ch][yy,xx]
            return
        tile_x = (xx + 2) if self.same_letters else (xx - bearing_x + 2)
        tile_y = (
            (yy + 2)
            if self.same_letters
            else (yy + 2 - max(0, gh + bearing_y - 12))
        )
        for py, px, rgb in zip(sy, sx, tile[tile_y % 16, tile_x % 16]):
            self.rect[py, px] = self._color_index(arg, rgb)

    def _color_index(self, arg, rgb):
        color = tuple(map(int, rgb))
        if arg in self.retained_colors:
            key = (arg, color)
            if key not in self.near_colors:
                distance = np.square(self.retained_colors[arg] - rgb).sum(1)
                self.near_colors[key] = self.retained_ramps[arg][int(distance.argmin())]
            return self.near_colors[key]
        if self.observed_ids:
            if color not in self.near_colors:
                distance = np.square(self.observed_rgb - rgb).sum(1)
                self.near_colors[color] = self.observed_ids[int(distance.argmin())]
            return self.near_colors[color]
        index = self.surface.palette_index(color)
        if index is None and self.automatic_style:
            if color not in self.near_colors:
                self.near_colors[color] = self.surface.nearest_source_ink(color)
            index = self.near_colors[color]
        if index is None:
            retry = not self.override and not self.same_letters and not self.surface.reuse_palette
            error = _PicturePaletteCapacityError if retry else ValueError
            raise error(f"{self.region['file']}: palette has no room for {color}")
        return index

    def _finish_paint(self):
        if self.outline:
            pen = self.touched == 2
            if (shade := self.region.get("inner_shadow")) is not None:
                cast = _cast_shadow(pen)
                self.draw_shadow(*np.nonzero(cast), shade)
                pen |= cast
            for edge, rim in _rims(pen, self.rim):
                if edge == len(self.outline):
                    self.draw_shadow(*np.nonzero(rim), self.region["shadow"])
                    break
        if self.prior is not None:
            if self.first_contact is not None:
                line, column, char, px, py = self.first_contact
                count = np.count_nonzero((self.prior == 2) & (self.touched == 2))
                raise PictureLayoutError(self.region, line, column,
                                         f"文字与相邻区域重叠{count}px，首处（{px},{py}）", char=char)
            np.maximum(self.prior, self.touched, out=self.prior)


def _render_asset(
    data,
    regions,
    atlases,
    target_glyphs,
    *,
    fit_width,
    redraw_source,
    placements,
    _coverage,
    _as_image,
    _reuse_measured_palette=False,
):
    placements = placements or {}
    # A manual box can reach an unedited neighbour. Include its glyphs in
    # the overlap check just as the preview does.
    if placements and any(r.get("picture_id") in placements for r, _ in regions):
        redraw_source = True
    original = data if isinstance(data, Image.Image) else load_image(data)
    image = None if original.mode != "P" and regions[0][0].get("grid") else _indexed(original)
    if image is None:
        return _render_local_palettes(
            original, regions, atlases, target_glyphs, placements, redraw_source, _as_image
        )
    surface = _IndexedCanvas(
        image, original, regions, atlases, target_glyphs, placements, fit_width,
        redraw_source, _coverage, _reuse_measured_palette,
    )
    for region, text in regions:
        if _RegionPainter(surface, region, text).paint():
            return original if _as_image else data
    return surface.finish(data, _as_image)
