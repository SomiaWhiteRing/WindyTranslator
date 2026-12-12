"""Corroborate dialogue and captions with other resources in the same game."""

import re
import unicodedata
import zlib
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from functools import lru_cache
from hashlib import sha256

import numpy as np
from PIL import UnidentifiedImageError

from core.engines.rm_small_text import _region as _small_bitmap_region, _ten_grid
from core.utils.text_processing import has_japanese_letters

from .bitmap import (
    COLOR,
    _cast_shadow,
    _geometry,
    _indexed,
    _pack_mask,
    _pack_pixels,
    _palette,
    _rgb565,
    _sample_styles,
    _shift_ink,
    _spaced_line,
    _unpack_mask,
    _unpack_pixels,
    load_image,
)
from .captions import _monochrome_field
from .layout import _strip_header
from .menus import _unshaded_fill, _witnessed_repeat


def _overlay_lines(ink, size, bearings):
    """Decode whole runs, without splitting at blank columns inside a character."""
    for y in np.flatnonzero(ink.any(1)).tolist():
        rows = ink[y:y+size]
        if len(rows) != size or not rows[:-1].any(1).all():
            continue
        cols = np.flatnonzero(rows[:-1].any(0))
        for run in np.split(cols, np.flatnonzero(np.diff(cols) > 8)+1):
            left, end = int(run[0]), int(run[-1])+1
            if end-left < size or rows[-1, left:end].any() or (y and ink[y-1, left:end].any()):
                continue
            if size == 10:
                start = max(0, left-4)
                for offset, _, mask, letters in _ten_grid(rows[:, start:end+5], [0]):
                    yield start+offset, y, mask[:-1], letters
            else:
                mask = rows[:-1, left:end+1]
                hit = bearings._decode_tracked(np.pad(mask, ((2, 3), (0, 0))), "strokes")
                if hit and sum(has_japanese_letters(c) for c, _, _ in hit[1]) >= 2:
                    offset, letters = hit
                    yield left+offset, y, mask[:, offset:], letters


def _frame_annotations(a, palette, peers, existing, bearings):
    """Recover changed lettering only when the scene behind it is also known."""
    changed = np.logical_or.reduce([a != peer for peer in peers])
    taken = np.zeros_like(changed)
    for r in existing:
        x, y, w, h = _geometry(r)
        taken[y:y+h, x:x+w] = True
    result = []
    for pen in np.flatnonzero(np.bincount(a[changed]) >= 30):
        ink = a == pen
        for size in (12, 10):
            for x, y, mask, letters in _overlay_lines(ink, size, bearings):
                h, w = mask.shape
                area = np.s_[y:y+h, x:x+w]
                if taken[area].any() or not changed[area][mask].any():
                    continue
                bg = _unshaded_fill(a, x, y, mask, pen, peers)
                if bg is None:
                    continue
                bounds = [x, y, x+w, y+h]
                if size == 12:
                    pad = ((2, 3), (0, 0))
                    row = _monochrome_field(np.pad(mask, pad), letters, palette, (),
                                            np.pad(bg, pad), int(pen), bounds, 2)
                else:
                    row = _small_bitmap_region(a, palette, (), _sample_styles, x, y, w, h, mask,
                                               bg, letters, None, size, bounds, "left", np.zeros_like(mask))
                taken[area] = True
                result.append(row)
    return result


def _framed_pixels(image):
    if image.mode == "P" and image.info.get("transparency") is None:
        a = np.asarray(image)
        if not np.ptp(np.r_[a[0], a[-1], a[:, 0], a[:, -1]]) and np.count_nonzero(a == a[0, 0])*2 < a.size:
            return a


def _framed_peer_rows(files, originals, existing, bearings, stop_event):
    """Compare opaque frames sharing an indexed palette and a uniform outer border."""
    groups = defaultdict(list)
    for name, path in files:
        if stop_event is not None and stop_event.is_set():
            return
        if any(r["scale"] != 1 or r.get("grid") for r in existing.get(name, {}).values()):
            continue
        saved = originals / name
        data = (saved if saved.is_file() else path).read_bytes()
        image = load_image(data)
        a = _framed_pixels(image)
        if a is not None:
            groups[bytes(image.getpalette()), a[0, 0]].append((name, data, a))
    for (colors, _), group in groups.items():
        if len(group) < 2 or not any(existing.get(key) for key, _, _ in group):
            continue
        palette = np.frombuffer(colors, np.uint8).reshape(-1, 3)
        for name, data, a in group:
            peers = [b for _, _, b in group if b is not a and np.count_nonzero(a != b)*4 < a.size]
            if peers:
                rows = _frame_annotations(a, palette, peers, existing[name].values(), bearings)
                if rows:
                    yield name, data, rows


def _choice_window_cursor(a, top):
    cursor = a[top+32:top+48,10:310]
    if cursor.shape != (16, 300):
        return False
    outer,inner = cursor[0,0],cursor[1,1]
    return (outer != inner
            and np.all(cursor[[0,-1]] == outer) and np.all(cursor[:,[0,-1]] == outer)
            and np.all(cursor[[1,-2],1:-1] == inner)
            and np.all(cursor[1:-1,[1,-2]] == inner))


def _dialogue_windows(image):
    """Match viewport-aligned window chrome, independently of text or file name."""
    indexed = _indexed(image)
    if indexed is None or indexed.size not in ((320, 80), (320, 240)):
        return
    a = np.asarray(indexed)
    palette = _palette(indexed)
    transparency = indexed.info.get("transparency")
    for top in range(0, indexed.height, 80):
        frame = a[top:top + 80]
        sides = frame[:, 1:] != frame[:, :-1]
        seams = (frame[1:, 8:-8] != frame[:-1, 8:-8]).sum(1)
        if (min(sides[:, :7].any(1).sum(), sides[:, -7:].any(1).sum()) < 40
                or min(seams[:4].max(), seams[-4:].max()) != 304):
            continue
        body = frame[8:-8, 8:-8]
        if transparency is not None and (not isinstance(transparency, int)
                or np.any(body == transparency)):
            continue
        rgb = palette[frame]
        key = (top, rgb[:8].tobytes(), rgb[-8:].tobytes(),
               rgb[8:-8, :24].tobytes(), rgb[8:-8, -24:].tobytes())
        rails = body[:, np.r_[:16, -16:0]]
        blank = np.isin(body, np.unique(rails)).all() and sum(
            np.isin(row, np.unique(rails[max(0, y - 1):y + 2])).all()
            for y, row in enumerate(body)
        ) >= 56
        yield key, rgb[8:-8, 8:-8], blank and not _choice_window_cursor(a, top+8)


def _dialogue_on_template(a, palette, top, base, tables, bearings, prefixes=None):
    """Require every changed pixel to be on a supported glyph or its exact shadow."""
    area = a[top:top + 64, 8:312]
    rgb = palette[area]
    different = (rgb != base).any(2)
    exposed_colors = np.bincount(area[~different], minlength=256)
    edges = np.flatnonzero(np.diff(np.pad(different.any(1).astype(np.int8), 1)))
    results = []
    for first, last in zip(edges[::2], edges[1::2]):
        if not 8 <= last - first <= 16:
            return []
        reads = {}
        for y in range(max(0, last - 16), min(int(first), len(area) - 16) + 1):
            row = area[y:y + 16]
            marks = different[y:y + 16]
            if marks.sum() != different[first:last].sum():
                continue
            for shade in np.unique(row[marks]):
                shadow = marks & (row == shade)
                ink = marks & ~shadow
                if not ink.any() or ink[-1].any() or ink[:, -1].any():
                    continue
                displaced = _shift_ink(ink)
                if not np.array_equal(displaced & ~ink, shadow):
                    continue
                matched = _spaced_line(ink, bearings.strokes)
                prefix = False
                if not matched and prefixes is not None:
                    witnessed = prefixes.get((y, ink.tobytes()))
                    if witnessed is not None:
                        x, char = witnessed
                        matched = x, [(char, 0, 12)]
                        prefix = True
                if not matched:
                    # Repeated punctuation can be drawn closer than the stock
                    # cell advance. The compact reader still covers every pixel.
                    matched = _spaced_line(ink, bearings.strokes, compact=True)
                    if (not matched or len(matched[1]) < 5
                            or matched[1][-2][0] != matched[1][-1][0]
                            or not unicodedata.category(matched[1][-1][0]).startswith("P")):
                        continue
                x, line = matched
                text = "".join(ch for ch, _, _ in line)
                end = x + max(l + width for _, l, width in line)
                if ((not prefix and len(text.strip()) < 3) or not has_japanese_letters(text)
                        or marks[:, :x].any() or marks[:, end:].any() or end > len(row[0])):
                    continue
                reads[y, x, tuple(line)] = (ink, end, int(shade))
        if len(reads) != 1:
            return []
        (y, x, line), (ink, end, shade) = next(iter(reads.items()))
        background = area[y:y + 16, x:end].copy()
        mask = different[y:y + 16, x:end]
        donor = base[y:y + 16, x:end]
        for color in np.unique(donor[mask], axis=0):
            indexes = np.flatnonzero((palette == color).all(1))
            if len(indexes) != 1:
                # Indexed screenshots may contain unused duplicate triplets.
                # Use an opaque entry actually exposed in this source panel.
                indexes = indexes[exposed_colors[indexes] > 0]
                if not len(indexes):
                    return []
            background[mask & (donor == color).all(2)] = indexes[exposed_colors[indexes].argmax()]
        left, right, baseline = x + 8, end + 8, y + top
        region = _sample_styles((
            left, baseline, right, 1, [line], ink[:, x:end], background, shade, "spaced",
        ), a, palette, tables)
        bounds = [left, baseline, right, baseline + 16]
        region.update(kind="fixed", limits=bounds, placement={"bounds": bounds.copy(), "align": "center"})
        results.append(region)
    return results


def _dialogue_selection_rails(crop, palette, covered):
    """Prove two thin, contrasting horizontal rails from their exposed runs."""
    candidates = {}
    for y in range(1, len(crop) - 1):
        visible = crop[y, 16:-16][~covered[y, 16:-16]]
        if len(visible) < 232 or not np.all(visible == visible[0]):
            continue
        color = visible[0]
        sides = [crop[z, 16:-16][~covered[z, 16:-16]] for z in (y - 1, y + 1)]
        if all(len(row) > 200 and np.count_nonzero(row == color) < len(row) // 10
               and np.abs(np.median(palette[row], axis=0) - palette[color]).max() > 24
               for row in sides):
            candidates[y] = color
    pairs = [(y, z, c) for y, c in candidates.items() for z, d in candidates.items()
             if 4 <= z - y <= 13 and c == d]
    if len(pairs) == 1:
        y, z, c = pairs[0]
        return {y: c, z: c}
    return {}


def _dialogue_grid_background(
    crop, palette, start_y=0, side_gap=16, *, keep_rails=False, phase=(8, 0), strict_fit=False,
):
    """Rebuild an RM stretched 32x32 fill only from unanimous visible cell pixels."""
    green = palette[crop, 1]
    levels = np.unique(green)
    candidates = zip(levels[:-1], levels[1:])
    # Test the window cell pitch, anchored at the interior row and full-width x.
    phase_x, phase_y = phase
    y = (2 * (np.arange(len(crop)) + start_y + phase_y) + 1) * 32 // 160
    x = (2 * (np.arange(304) + phase_x) + 1) * 32 // 640
    cells = y[:, None] * 32 + x
    result = None
    for lo, hi in candidates:
        if int(hi) - int(lo) < 12:
            continue
        ink = green >= hi
        projected = _shift_ink(ink)
        shadow = projected & ~ink
        if not shadow.any() or ink[:, :side_gap].any() or ink[:, -side_gap:].any():
            continue
        shades = np.unique(crop[shadow])
        if len(shades) != 1 or not np.array_equal(crop == shades[0], shadow):
            continue
        covered = ink | shadow
        rails = _dialogue_selection_rails(crop, palette, covered) if keep_rails else {}
        probe = ~covered
        ordinary = covered.copy()
        for row in rails:
            probe[row] = False
            ordinary[row] = False
        visible = cells[probe]
        low = np.full(1024, 256, np.int16)
        high = np.full(1024, -1, np.int16)
        np.minimum.at(low, visible, crop[probe])
        np.maximum.at(high, visible, crop[probe])
        hidden = cells[ordinary]
        votes = np.bincount(visible, minlength=1024)
        if np.any(votes[hidden] == 0):
            continue
        if strict_fit:
            matches = ((votes >= 2) & (low == high))[visible].sum()
            if len(hidden) < 300 or 8 * matches < 7 * len(visible):
                continue
        isolated = np.unique(hidden[votes[hidden] == 1])
        if strict_fit and len(isolated):
            continue  # Never extrapolate a sparsely witnessed alternate grid.
        # A grid cell with one visible pixel needs two independently exposed
        # neighbours of the same colour bracketing it on one physical axis.
        stable = (votes >= 4) & (low == high)
        for cell in isolated:
            same = stable & (low == low[cell])
            row, col = divmod(int(cell), 32)
            if not ((0 < col < 31 and same[cell-1] and same[cell+1])
                    or (0 < row < 31 and same[cell-32] and same[cell+32])):
                break
        else:
            isolated = ()
        if len(isolated):
            continue
        fill = low[cells]
        long_caption = len(crop) == 64 and len(hidden) >= 300
        varied = low[hidden] != high[hidden]
        if varied.any():
            uncertain = 0
            nearby = np.unique(hidden[varied])
            valid = True
            for cell in nearby:
                seen = (cells == cell) & probe
                owned = (cells == cell) & ordinary
                colors, counts = np.unique(crop[seen], return_counts=True)
                spread = np.ptp(palette[colors].astype(np.int16), axis=0).max()
                if spread > 6 and not strict_fit:
                    valid = False
                    break
                mode = colors[counts.argmax()]
                for row in np.flatnonzero(owned.any(1)):
                    line = crop[row, seen[row]]
                    # Prefer a shade witnessed on this exact scanline.
                    if long_caption and len(line) >= 2 and np.all(line == line[0]):
                        fill[row, owned[row]] = line[0]
                    elif spread <= 6:
                        fill[row, owned[row]] = mode
                        if spread:
                            uncertain += np.count_nonzero(owned[row])
                    else:
                        valid = False
                        break
                if not valid:
                    break
            budget = max(12, len(hidden) // 20)
            if long_caption:
                # Full dialogue can use a small panel-relative budget;
                # it must still cover no more than a quarter of the ink.
                budget = max(budget, min(crop.size // 100, len(hidden) // 4))
            if not valid or uncertain > budget:
                continue
        base = palette[crop].copy()
        base[ordinary] = palette[fill[ordinary]]
        for row, color in rails.items():
            base[row, covered[row]] = palette[color]
        if result is not None and not np.array_equal(result, base):
            return
        result = base
    return result


def _dialogue_diagonal_reads(a, palette, top, tables, bearings):
    """Rebuild a native dialogue fill only when its observed diagonal bands agree."""
    # Native 320x80 window, with the standard 48px portrait at x=16.
    # Keep the 8px right rail out and use the exposed backing above and below the lines.
    window_top = top - 8
    probe = a[window_top + 4:window_top + 76, 64:312]
    rgb = palette[probe]
    light = rgb.max(axis=2)
    levels = np.unique(light)
    if len(levels) < 6:
        return []
    gaps = np.diff(levels)
    split = gaps.argmax()
    if gaps[split] < 24 or (gaps == gaps[split]).sum() != 1:
        return []
    ink = light >= levels[split+1]
    if ink.sum() < 72:
        return []
    displaced = _shift_ink(ink)
    shadow = displaced & ~ink
    if len(np.unique(probe[shadow])) != 1:
        return []
    covered = ink | shadow
    if covered[:4].any() or covered[-4:].any() or covered[:, 0].any() or covered[:, -1].any():
        return []
    # 10 px per column and 2.5 px per row in a native stretched 32x32 skin.
    cols = np.arange(64, 312) // 10
    rows = 2 * np.arange(4, 76) // 5
    bands = cols[None, :] + rows[:, None]
    cells = cols[None, :] + 32 * rows[:, None]
    colors = (rgb[..., 0].astype(np.int32) << 16) | (rgb[..., 1].astype(np.int32) << 8) | rgb[..., 2]
    visible = ~covered
    lo = np.full(64, 1 << 24, np.int32)
    hi = np.full(64, -1, np.int32)
    np.minimum.at(lo, bands[visible], colors[visible])
    np.maximum.at(hi, bands[visible], colors[visible])
    if not np.array_equal(lo[bands[visible]], hi[bands[visible]]):
        return []
    used = np.zeros(1024, bool)
    used[cells[visible]] = True
    y, x = np.divmod(np.flatnonzero(used), 32)
    votes = np.bincount(x + y, minlength=64)
    if np.any(votes[bands[covered]] < 2) or len(np.unique(hi[hi >= 0])) < 6:
        return []
    # Prove the non-repeating island is situated only in the engine's portrait rectangle.
    left = palette[a[top:top+64, 8:64]]
    left_bands = np.arange(8, 64)[None, :] // 10 + 2 * np.arange(8, 72)[:, None] // 5
    encoded = (left[..., 0].astype(np.int32) << 16) | (left[..., 1].astype(np.int32) << 8) | left[..., 2]
    expected = hi[left_bands]
    differs = (expected >= 0) & (expected != encoded)
    face = np.zeros(differs.shape, bool)
    face[8:56, 8:56] = True
    if (differs & ~face).any() or (differs & face).sum() < 48*48*9//10:
        return []
    base = palette[a[top:top+64, 8:312]].copy()
    patch = base[:, 64-8:]
    mapped = hi[bands[4:-4]]
    masked = covered[4:-4]
    patch[masked] = np.stack((mapped >> 16, (mapped >> 8) & 255, mapped & 255), axis=-1)[masked]
    result = _dialogue_on_template(a, palette, top, base, tables, bearings)
    return result if len(result) >= 2 else []


def _dialogue_striped_backing(lane):
    """Witness the same diagonal tile in three exposed repeats."""
    rail = lane[:, -48:].reshape(16, 3, 16)
    phase = rail[0, 0]
    diagonal = (np.arange(16)[:, None] + np.arange(16)) % 16
    if (not np.all(rail == rail[:, :1]) or len(np.unique(phase)) < 2
            or not np.array_equal(phase[diagonal], rail[:, 0])):
        return None
    return phase[(np.arange(16)[:, None] + np.arange(lane.shape[1]) - lane.shape[1]) % 16]


def _dialogue_striped_lead(lane, palette, bearings):
    """Prove a leading native fixed-grid label, retaining independent backing specks."""
    base = _dialogue_striped_backing(lane)
    if base is None or np.any(lane[:, :16] != base[:, :16]):
        return
    occupied = np.flatnonzero((lane != base).any(0))
    if not len(occupied):
        return
    end = 16 + 12 * ((int(occupied[-1]) - 16 + 12) // 12)
    if not 28 <= end <= 16 + 12 * 6:
        return
    sample, base = lane[:, 16:end], base[:, 16:end]
    delta = sample != base
    colors = palette[sample].astype(np.int16)
    levels = colors.sum(2)
    result = {}
    for shade in np.unique(sample[delta]):
        shadow = delta & (sample == shade)
        if not shadow.any():
            continue
        for floor in np.unique(levels[delta & ~shadow]):
            ink = delta & ~shadow & (levels >= floor)
            if not ink.any() or ink[-1].any() or ink[:, -1].any():
                continue
            cast = _shift_ink(ink)
            if not np.array_equal(shadow, cast & ~ink):
                continue
            left = delta & ~(ink | shadow)
            if (left.sum() * 16 > ink.sum()
                    or np.any(np.abs(colors[left] - palette[base[left]]).max(axis=1) > 16)):
                continue
            line = []
            for x in range(0, sample.shape[1], 12):
                cell = ink[:, x:x+12]
                columns = np.flatnonzero(cell.any(0))
                if not len(columns):
                    break
                first, last = int(columns[0]), int(columns[-1]) + 1
                packed = np.packbits(cell[:, first:last].T, axis=1).tobytes()
                letters = {c for c, bearing, advance in bearings.strokes.get(packed, ())
                           if bearing == first and advance == 12}
                if len(letters) != 1:
                    break
                line.append((letters.pop(), x, 12))
            if len(line) * 12 != sample.shape[1] or not any(has_japanese_letters(c) for c, _, _ in line):
                continue
            result[ink.tobytes(), int(shade)] = line, ink, shadow, base, int(shade), left
    if len(result) == 1:
        return next(iter(result.values()))


def _dialogue_striped_lead_region(a, palette, top, tables, row):
    line, ink, shadow, base, shade, left = row
    right = 80 + ink.shape[1]
    r = _sample_styles((80, top, right, 1, [line], ink, base, shade, "anchored"), a, palette, tables)
    bounds = [80, top, right, top + 16]
    r.update(kind="fixed", limits=bounds, placement={"bounds": bounds.copy(), "align": "left"},
             source_shadow=_pack_mask(shadow))
    if left.any():
        r["preserved_pixels"] = [[int(x), int(y)] for y, x in zip(*np.nonzero(left))]
    return r


def _dialogue_diagonal_suffix_rows(a, palette, top, tables, bearings):
    """Recover exact native text before a single separate non-font cell."""
    rows = []
    for y in range(top, top + 64, 16):
        lane = a[y:y + 16, 64:312]
        base = _dialogue_striped_backing(lane)
        if base is None:
            continue
        marks = lane != base
        columns = np.flatnonzero(marks.any(0))
        if not len(columns) or columns[0] < 16 or columns[-1] >= lane.shape[1] - 48:
            continue

        def exact_cast(left, right, shade):
            pixels = lane[:, left:right]
            owning = marks[:, left:right]
            cast = owning & (pixels == shade)
            ink = owning & ~cast
            if not cast.any() or not ink.any() or ink[-1].any() or ink[:, -1].any():
                return None
            projected = _shift_ink(ink)
            if np.array_equal(projected & ~ink, cast):
                return ink

        options = {}
        last = int(columns[-1])
        for cut in range(last + 1, max(last - 12, int(columns[0])), -1):
            for shade in np.unique(lane[:, :cut][marks[:, :cut]]):
                ink = exact_cast(0, cut, shade)
                if ink is None or not (decoded := _spaced_line(ink, bearings.strokes)):
                    continue
                start, line = decoded
                text = ''.join(ch for ch, _, _ in line)
                if start != 16 or len(text.strip()) < 3 or not has_japanese_letters(text):
                    continue
                end = start + max(x + w for _, x, w in line)
                if marks[:, end:cut].any() or marks[:, :start].any() or end > cut + 1:
                    continue
                suffix = last >= end
                if suffix:
                    extra = columns[columns >= end] - end
                    if extra[0] > 2 or extra[-1] >= 12:
                        continue
                    icon = exact_cast(end, end + 13, shade)
                    if icon is None or _spaced_line(icon, bearings.strokes):
                        continue
                options[(start, end, tuple(line), int(shade), suffix)] = None
            if options and not any(key[-1] for key in options):
                break
        full = [key for key in options if not key[-1]]
        if len(full or options) != 1:
            continue
        start, end, line, shade, suffix = next(iter(full or options))
        if not suffix:
            continue
        ink = exact_cast(0, end, shade)
        if ink is None:
            continue
        ink = ink[:, start:end]
        left, right = start + 64, end + 64
        row = _sample_styles((left, y, right, 1, [line], ink, base[:, start:end], shade, "spaced"),
                             a, palette, tables)
        bounds = [left, y, right, y + 16]
        row.update(kind="fixed", limits=bounds, placement={"bounds": bounds.copy(), "align": "left"})
        rows.append(row)
    return rows


def _dialogue_lane_background(crop, palette):
    """Keep unrelated marks in the window when several exact lanes have intact fill."""
    base = palette[crop].copy()
    proven = 0
    for y in range(0, len(crop), 16):
        lane = _dialogue_grid_background(crop[y:y + 16], palette, y, side_gap=8, keep_rails=True)
        if lane is not None:
            base[y:y + 16] = lane
            proven += 1
    return base if proven >= 2 else None


def _dialogue_phase_reads(a, palette, top, tables, bearings):
    """Try adjacent sampling phases only when exposed texture proves the pitch."""
    crop = a[top:top + 64, 8:312]
    accepted = None
    for y in range(5):  # The repeated phase of a 2.5-pixel vertical pitch.
        for x in range(6, 11):  # No more than two pixels from the normal crop.
            if (x, y) == (8, 0):
                continue
            base = _dialogue_grid_background(crop, palette, phase=(x, y), strict_fit=True)
            if base is None:
                continue
            regions = _dialogue_on_template(a, palette, top, base, tables, bearings)
            if regions:
                if accepted is not None and not np.array_equal(accepted[0], base):
                    return []
                accepted = base, regions
    return accepted[1] if accepted else []


def _dialogue_portrait_reads(a, palette, top, tables, bearings, tiles):
    """Use the actual System skin while leaving native portrait cells intact."""
    content = palette[a[top:top + 64, 8:312]]
    xs = (2 * np.arange(8, 312) + 1) * 32 // 640
    ys = (2 * np.arange(8, 72) + 1) * 32 // 160
    accepted = {}
    for tile in tiles:
        for skin in (tile, _rgb565(tile)):
            expected = skin[ys[:, None], xs].copy()
            different = (content != expected).any(2)
            if not different.any() or different.mean() > 0.35:
                continue
            portraits = 0
            # The editor draws 48px faces at the usual 16px panel inset.
            for start in (8, 248):
                face = np.s_[8:56, start:start + 48]
                margin = different[6:58, start - 2:start + 50]
                marked = np.count_nonzero(different[face])
                if marked < 0.9 * 48 * 48 or marked != np.count_nonzero(margin):
                    continue
                expected[face] = content[face]
                portraits += 1
            if not portraits:
                continue
            found = _dialogue_on_template(a, palette, top, expected, tables, bearings)
            if len(found) >= 2:
                if len({row["x"] for row in found}) == 1:
                    for row in found:
                        row["placement"]["align"] = "left"
                accepted[expected.tobytes()] = found
    return next(iter(accepted.values())) if len(accepted) == 1 else []


def _dialogue_dual_portrait_reads(a, palette, top, tables, bearings, tiles, peers):
    """Borrow erased pixels from a same-frame shot showing different dialogue."""
    body = palette[a[top:top + 64, 8:312]]
    xs = (2 * np.arange(8, 312) + 1) * 32 // 640
    ys = (2 * np.arange(8, 72) + 1) * 32 // 160
    accepted = {}
    samples = None
    for tile in tiles:
        for skin in (tile, _rgb565(tile)):
            expected = skin[ys[:, None], xs].astype(np.int16)
            difference = np.abs(body.astype(np.int16) - expected).max(2)
            marks = difference > 18
            thick = marks[8:56].sum(0) > 30
            left = np.flatnonzero(thick[:72])
            right = np.flatnonzero(thick[-72:]) + 232
            if (len(left) != 48 or len(right) != 48
                    or left[-1] - left[0] != 47 or right[-1] - right[0] != 47):
                continue
            lo, hi = int(left[-1]) + 1, int(right[0])
            faces = (np.s_[8:56, left[0]:lo], np.s_[8:56, hi:right[-1] + 1])
            if any(marks[face].sum() < 0.9 * 48 * 48 for face in faces):
                continue
            unowned = marks.copy()
            for face in faces:
                unowned[face] = False
            if unowned[:, :lo].any() or unowned[:, hi:].any():
                continue
            panel = np.s_[:, lo:hi]
            ink = marks[panel]
            if not ink.any() or np.any((difference[panel] > 12) & ~ink):
                continue
            if samples is None:
                samples = list(peers)
            for peer in samples:
                if any(not np.array_equal(body[face], peer[face]) for face in faces):
                    continue
                colors = peer[panel]
                other_distance = np.abs(colors.astype(np.int16) - expected[panel]).max(2)
                other_ink = other_distance > 18
                if (not other_ink.any() or np.any((other_distance > 12) & ~other_ink)
                        or np.any(ink & other_ink)
                        or not np.array_equal(body[panel][~(ink | other_ink)],
                                              colors[~(ink | other_ink)])):
                    continue
                base = body.copy()
                base[panel][ink] = colors[ink]
                found = _dialogue_on_template(a, palette, top, base, tables, bearings)
                if not found:
                    continue
                for row in found:
                    # The last stock cell can have unused advance beyond the
                    # foreground. Do not let translated glyphs enter the face.
                    row["limits"][2] = min(row["limits"][2], hi + 8)
                    row["placement"]["bounds"] = row["limits"].copy()
                accepted[base.tobytes()] = found
    return next(iter(accepted.values())) if len(accepted) == 1 else []


def _dialogue_system_reads(a, palette, top, tables, bearings, tiles):
    """Restore a whole caption with a mapped System skin and local scanline witnesses."""
    crop = a[top:top + 64, 8:312]
    rgb = palette[crop]
    xs = (2 * np.arange(8, 312) + 1) * 32 // 640
    ys = (2 * np.arange(8, 72) + 1) * 32 // 160
    accepted = {}
    for raw in tiles:
        for skin in (raw, _rgb565(raw)):
            expected = skin[ys[:, None], xs]
            delta = np.abs(rgb.astype(np.int16) - expected).max(2)
            marks = delta > 16
            visible = ~marks
            if (marks.sum() < 200 or not visible.any()
                    or np.any((delta > 12) & visible)
                    or np.count_nonzero((delta > 8) & visible) * 32 > visible.sum()):
                continue
            base = rgb.copy()
            uncertain = 0
            for y in np.flatnonzero(marks.any(1)):
                targets = np.unique(expected[y, marks[y]], axis=0)
                for color in targets:
                    samples = (expected[y] == color).all(1)
                    donors = np.flatnonzero(samples & visible[y])
                    covered = np.flatnonzero(samples & marks[y])
                    if len(donors) < 2:
                        break
                    values = crop[y, donors]
                    colors, counts = np.unique(values, return_counts=True)
                    if np.ptp(palette[colors].astype(np.int16), axis=0).max() > 8:
                        break
                    distance = np.abs(palette[colors].astype(np.int16) - color).sum(1)
                    order = np.lexsort((distance, -counts))
                    side = np.searchsorted(donors, covered)
                    lower = values[np.maximum(0, side - 1)]
                    upper = values[np.minimum(len(values) - 1, side)]
                    bracketed = (side > 0) & (side < len(values)) & (lower == upper)
                    if len(colors) > 1 and not bracketed.all():
                        first, second = order[:2]
                        if counts[first] == counts[second] and distance[first] == distance[second]:
                            break
                        uncertain += np.count_nonzero(~bracketed)
                    base[y, covered] = palette[np.where(bracketed, lower, colors[order[0]])]
                else:
                    continue
                break
            else:
                if uncertain * 50 > marks.sum():
                    continue
                regions = _dialogue_on_template(a, palette, top, base, tables, bearings)
                if len(regions) >= 2:
                    accepted[base.tobytes()] = regions
    return next(iter(accepted.values())) if len(accepted) == 1 else []


def _dialogue_sampled_palette_rows(a, palette, top, tables, bearings, tiles):
    """Read an empty lane when its exact glyphs, cast and quantized System fill agree."""
    raw = a[top:top + 64, 80:312]
    if raw.shape != (64, 232):
        return []
    values = palette[raw].astype(np.int16)
    xx = (2 * np.arange(80, 312) + 1) * 32 // 640
    yy = (2 * np.arange(8, 72) + 1) * 32 // 160
    found = defaultdict(list)
    for source in tiles:
        for skin in (source, _rgb565(source)):
            ideal = skin[yy[:, None], xx].astype(np.int16)
            delta = values - ideal
            for row in range(0, 64, 16):
                ink = delta[row:row + 16].max(2) >= 50
                if not 24 <= ink.sum() <= 1300 or not np.array_equal(ink, delta[row:row + 16].max(2) >= 76):
                    continue
                out = _spaced_line(ink, bearings.strokes)
                if not out:
                    continue
                left, seq = out
                L = ''.join((c for c, _, _ in seq))
                if sum(has_japanese_letters(c) for c in L) < 3:
                    continue
                cast = _cast_shadow(ink)
                if not cast.any() or (delta[row:row + 16][cast].min(1) > -18).any():
                    continue
                mask = ink | cast
                colors = palette[raw[row:row + 16]]
                error = int(np.abs(delta[row:row + 16][~mask]).max(initial=0))
                if error > 14:
                    continue
                clip = raw[row:row + 16]
                expected = ideal[row:row + 16]
                base = clip.copy()
                classes = []
                for k in np.flatnonzero(mask.any(1)):
                    for color in np.unique(expected[k, mask[k]], axis=0):
                        classes.append((k, color))
                for k, color in classes:
                    same = (expected[k] == color).all(1)
                    clean = np.flatnonzero(~mask[k] & same)
                    refs = np.unique(clip[k, clean])
                    if not len(refs):
                        break
                    scores = np.abs(palette[refs].astype(np.int16) - color).max(1)
                    best = refs[scores == scores.min()]
                    if len(best) != 1 or scores.min() > 8:
                        break
                    covered = np.flatnonzero(mask[k] & same)
                    flanks = (clean[clean < covered[0]], clean[clean > covered[-1]])
                    # A nominal tile color can appear in several indexed
                    # shades. Two exposed pixels can witness a competing
                    # fill; a lone boundary pixel cannot establish a seam.
                    if any(len(side) >= 2 and not (clip[k, side] == best[0]).any() for side in flanks):
                        break
                    base[k, mask[k] & same] = best[0]
                else:
                    coords = np.flatnonzero(mask.any(0))
                    right = max(int(coords[-1]) + 1, left + sum((g[2] for g in seq)))
                    if left > coords[0] or right > raw.shape[1]:
                        continue
                    ramps = {}
                    for k, pen in enumerate(ink):
                        if not pen.any():
                            continue
                        ids = clip[k, pen]
                        if np.ptp(palette[np.unique(ids)].astype(np.int16), axis=0).max() > 28:
                            break
                        ramps[k] = int(np.bincount(ids).argmax())
                    else:
                        if not ramps:
                            continue
                        x = int(80 + left)
                        y = int(top + row)
                        end = int(80 + right)
                        shadow = int(np.bincount(clip[cast]).argmax())
                        ink = ink[:, left:right]
                        shade = cast[:, left:right]
                        region = _sample_styles((x, y, end, 1, [seq], ink, base[:, left:right], shadow, 'anchored'), a, palette, tables)
                        colors = np.array([palette[ramps[min(ramps, key=lambda q: abs(q - i))]] for i in range(16)], np.uint8)
                        theme = '#' + bytes(colors[min(ramps)]).hex().upper()
                        region['styles'] = {theme: colors[:, None, :].repeat(16, axis=1).tobytes().hex()}
                        region['text'] = chr(92) + 'C[' + theme + ']' + L
                        region.update(kind='fixed', _sampled_fill=True, limits=[x, y, end, y + 16], placement={'align': 'left', 'bounds': [x, y, end, y + 16]}, source_shadow=_pack_mask(shade), source_shadow_colors=_pack_pixels(clip[:, left:right][shade]))
                        found[row].append((error, region))
    rows = []
    for i, vs in sorted(found.items()):
        best = min((e for e, _ in vs))
        keys = {(r['x'], r['text'], r['background']): r for e, r in vs if e == best}
        if len(keys) == 1:
            rows.extend(keys.values())
    return rows


def _dialogue_quantized_rows(a, palette, top, tables, bearings, tiles):
    """Recover a stock window row only when its original fill is witnessed."""
    # A physical cursor below the upper two lines proves this is a
    # choice window, rather than a dialogue with a face on the left.
    choices = _choice_window_cursor(a, top)
    x0 = 8 if choices else 80
    lane = a[top:top+64,x0:312]
    rgb = palette[lane].astype(np.int16)
    x = np.arange(x0,312)
    tx = (2*x+1)*32//640
    ty = (2*np.arange(8,72)+1)*32//160
    recovered = {}
    for tile in tiles:
        for skin in (tile, _rgb565(tile)):
            pane = skin[ty[:, None], tx]
            for y in range(0, 32 if choices else 64, 16):
                raw = lane[y:y+16]
                expected = pane[y:y+16]
                delta = rgb[y:y+16] - expected
                ink = delta.max(2) >= 75
                if ink.sum() < 48:
                    continue
                cast = _cast_shadow(ink)
                if not cast.any() or not np.array_equal(raw == raw[cast][0], cast):
                    continue
                mask = ink | cast
                if np.abs(delta[~mask]).max(initial=0) > (16 if choices else 12):
                    continue
                got = _spaced_line(ink, bearings.strokes)
                if not got or sum(has_japanese_letters(ch) for ch, _, _ in got[1]) < 5:
                    continue
                # Adjacent exposed source pixels must agree on both sides.
                # Check short repeat phases too, but never choose between
                # conflicting fill colors or invent a color from the tile.
                background = raw.copy()
                for row, col in np.argwhere(mask):
                    donors = np.flatnonzero(~mask[row] & (expected[row] == expected[row,col]).all(1))
                    options = set()
                    for step in (1, 2, 3, 4, 5, 8):
                        samples = donors[(donors-col) % step == 0]
                        i = np.searchsorted(samples, col)
                        if 2 <= i <= len(samples)-2:
                            colors = raw[row, samples[i-2:i+2]]
                            if np.all(colors == colors[0]):
                                options.add(int(colors[0]))
                    if not options and choices and len(donors) >= 12:
                        # A field at the left edge has no pixels to its left.
                        # Only an entirely unanimous exposed skin color can
                        # replace the missing bilateral evidence there.
                        real = raw[row,donors]
                        if np.all(real == real[0]):
                            options.add(int(real[0]))
                    if len(options) != 1:
                        break
                    background[row, col] = options.pop()
                else:
                    base = palette[a[top:top+64, 8:312]].copy()
                    base[y:y+16,x0-8:] = palette[background]
                    found = _dialogue_on_template(a, palette, top, base, tables, bearings)
                    if len(found) == 1:
                        r = found[0]
                        r["placement"]["align"] = "left"
                        recovered.setdefault(r["y"], {})[r["text"], r["background"]] = r
    rows = [next(iter(options.values())) for _, options in sorted(recovered.items())
            if len(options) == 1]
    return rows or ([] if choices else _dialogue_sampled_palette_rows(
        a, palette, top, tables, bearings, tiles
    ))


def _dialogue_prefix_witness(region, top, witnesses):
    """Keep an exact leading stock cell from a complete, longer source line."""
    text = COLOR.sub("", region["text"])
    if sum(has_japanese_letters(ch) for ch in text) < 3 or not has_japanese_letters(text[0]):
        return
    if region["advances"][0][0] != 12:
        return
    width = region["width"]
    raw = region["ink"]
    glyph = _unpack_mask(raw)
    glyph = glyph[:16 * width].reshape(16, width)[:, :12]
    x, y = region["x"] - 8, region["y"] - top
    mask = np.zeros((16, 304), bool)
    mask[:, x:x + 12] = glyph
    witnesses[y, mask.tobytes()][x, text[0]].add((width, raw))


def _dialogue_peer_rows(a, palette, top, known, peers, tables, bearings):
    """Recover an exact repeated lane without flattening its neighbouring artwork."""
    def signature(row):
        return tuple(row[k] for k in ("x", "y", "width", "height", "text", "ink"))

    def overlap(box, other):
        x, y, r, b = box
        return (x < other[2] and r > other[0] and y < other[3] and b > other[1])

    rgb = palette[a]
    verified = {signature(row) for row in known}
    occupied = [tuple(row["limits"]) for row in known]
    fills = defaultdict(dict)
    for peer_a, peer_palette, rows in peers:
        peer_rgb = peer_palette[peer_a]
        shared = verified.intersection(signature(row) for row in rows)
        if sum(np.array_equal(rgb[y:y + h, x:x + w], peer_rgb[y:y + h, x:x + w])
               for x, y, w, h, _, _ in shared) < 2:
            continue
        for row in rows:
            box = tuple(row["limits"])
            x, y, r, b = box
            if (b - y != 16 or not (10 <= x < r <= 310 and top <= y < b <= top + 64)
                    or any(overlap(box, old) for old in occupied)):
                continue
            crop = np.s_[y - 2:b + 2, x - 2:r + 2]
            if not np.array_equal(rgb[crop], peer_rgb[crop]):
                continue
            indexes = _unpack_pixels(row["background"])
            fill = peer_palette[indexes].reshape(16, r - x, 3)
            fills[box][signature(row), fill.tobytes()] = row, fill
    proved = []
    for (x, y, r, b), options in fills.items():
        if len(options) != 1:
            continue
        row, fill = next(iter(options.values()))
        base = rgb[top:top + 64, 8:312].copy()
        base[y - top:b - top, x - 8:r - 8] = fill
        reads = _dialogue_on_template(a, palette, top, base, tables, bearings)
        if len(reads) == 1 and signature(reads[0]) == signature(row):
            proved.append(reads[0])
    return [row for row in proved if not any(
        other is not row and overlap(row["limits"], other["limits"]) for other in proved
    )]


def _textured_title_donor(a,palette,top,donor,tables,bearings):
    """Keep just the locally verified regions of a matching window asset."""
    area=a[top+8:top+72,8:312]
    rgb=palette[area]
    backdrop=rgb.copy()
    donor=donor[8:72,8:312]
    hits=[]
    for y in (0,16,32,48):
        obs=rgb[y:y+16]
        ref=donor[y:y+16]
        n=obs.shape[1]
        # The right-hand text lane is independent of the face and its mask.
        l=72
        flags=(obs!=ref).any(2)
        active=np.flatnonzero(flags[:,l:].any(0))+l
        for col in np.split(active,np.flatnonzero(np.diff(active)>=16)+1):
            if not len(col):continue
            lo,hi=int(col[0]),int(col[-1])+1
            if lo-4<l or hi+4>n or not 20<=hi-lo<=228:
                continue
            # Isolate only a shape whose immediate surrounding original
            # texture is identical. All changed pixels must be classified.
            crop=slice(lo-4,hi+4)
            if flags[:,lo-4:lo].any() or flags[:,hi:hi+4].any():
                continue
            before = slice(max(0,y-4),y)
            after = slice(y+16,min(64,y+20))
            # A comparable texture on separate rows must also agree exactly;
            # a merely similar set of colors is not an erasure source.
            if not (np.array_equal(rgb[before,crop],donor[before,crop])
                    and np.array_equal(rgb[after,crop],donor[after,crop])):
                continue
            trial=backdrop.copy()
            trial[y:y+16,crop]=ref[:,crop]
            # The source texture is quantized; preserve only observed ink colors.
            rows=_dialogue_on_template(a,palette,top+8,trial,(),bearings)
            if len(rows)==1 and rows[0]["y"]==top+8+y:
                hits.append(rows[0])
    return hits


def _title_captions_from_window_assets(files,tables,bearings,stop_event):
    titles=[(name,path) for name,path in files.items() if name.casefold().startswith("title/")]
    if not titles:
        return
    targets=[]
    for name,path in titles:
        try:
            data=path.read_bytes()
            im=_indexed(load_image(data))
        except (UnidentifiedImageError,OSError,zlib.error):
            continue
        if im is not None and im.size==(320,240):
            targets.append((name,data,np.asarray(im).copy(), _palette(im)))
    if not targets:
        return
    proofs=defaultdict(dict)
    seen=set()
    for name,path in files.items():
        if (stop_event is not None and stop_event.is_set()):
            return
        if name.casefold().startswith("title/"):
            continue
        try:
            if _strip_header(path)[0]!=(320,80):
                continue
            donor=np.asarray(load_image(path.read_bytes()).convert("RGB"))
        except (UnidentifiedImageError,OSError,ValueError,zlib.error):
            continue
        for tile in (donor,_rgb565(donor)):
            key=sha256(tile.tobytes()).digest()
            if key in seen:
                continue
            seen.add(key)
            for target,_,a,palette in targets:
                for top in range(0,240,80):
                    # Demand an independent stretch of identical window pixels
                    # below any title caption before trying the full mask.
                    exposed=palette[a[top+60:top+65,88:296]]
                    if not np.array_equal(exposed,tile[60:65,88:296]):
                        continue
                    hits=_textured_title_donor(a,palette,top,tile,tables,bearings)
                    if len({r["y"] for r in hits})<2:
                        continue
                    key=tuple((r["x"],r["y"],r["text"],r["background"]) for r in hits)
                    proofs[target,top][key]=hits
    for name,data,_,_ in targets:
        for top in range(0,240,80):
            options=proofs[name,top]
            if len(options)==1:
                yield name,data,top,next(iter(options.values()))


def _pale_window_chrome(key):
    """Group candidate donors by the outer frame while ignoring light quantization."""
    _,top,bottom,left,right=key
    left=np.frombuffer(left,np.uint8).reshape(-1,24,3)[:,:8]
    right=np.frombuffer(right,np.uint8).reshape(-1,24,3)[:,-8:]
    edge=np.concatenate((np.frombuffer(top[:3840],np.uint8),np.frombuffer(bottom[-3840:],np.uint8),
                         left.ravel(),right.ravel()))
    return (edge>>3).tobytes()


def _peer_palette_map(source, palette, sample, colors, bare, visible, tolerance, min_pixels):
    """Map exposed peer colors back to unique source indices using shared bare pixels."""
    common = bare & visible
    result = np.full(source.shape, -1, np.int16)
    codes = set()
    for color in np.unique(sample[visible]):
        locations = (sample == color) & visible
        known = common & locations
        if np.count_nonzero(known) < min_pixels:
            return None
        values = np.unique(source[known])
        if (len(values) != 1 or int(values[0]) in codes
                or np.abs(palette[values[0]].astype(np.int16) - colors[color]).max() > tolerance):
            return None
        code = int(values[0])
        codes.add(code)
        result[locations] = code
    return result


def _quantized_pale_peer_rows(a, palette, top, bearings, peers):
    """Use only exact palette correspondences in independently exposed papers."""
    lo,hi=80,240
    panel=np.s_[top:top+64,lo:hi]
    original=a[panel]
    rgb=palette[original]
    naked=rgb.min(2)>190
    if naked.sum()*20<19*naked.size or naked.all():
        return []
    colors,counts=np.unique(original[naked],return_counts=True)
    if not 2<=len(colors)<=5 or counts.min()<32:
        return []
    restoration=np.full(original.shape,-1,np.int16)
    witness_masks=set()
    for peer in peers:
        candidate=peer[:,lo-8:hi-8]
        visible=candidate.min(2)>190
        known=naked&visible
        if known.sum()*20<17*original.size:
            continue
        seen, labels = np.unique(candidate.reshape(-1, 3), axis=0, return_inverse=True)
        labels = labels.reshape(original.shape)
        if len(np.unique(labels[visible])) != len(colors):
            continue
        fill = _peer_palette_map(original, palette, labels, seen, naked, visible, 8, 32)
        if fill is None:
            continue
        exposed=~naked&visible
        if not exposed.any():
            continue
        token=np.packbits(visible).tobytes()
        if token in witness_masks:
            continue
        if np.any(exposed&(restoration>=0)&(restoration!=fill)):
            return []
        restoration[exposed]=fill[exposed]
        witness_masks.add(token)
    if len(witness_masks)<2 or np.any(restoration[~naked]<0):
        return []
    index_fill = original.copy()
    index_fill[~naked] = restoration[~naked]
    base = palette[a[top:top+64,8:312]].copy()
    base[:,lo-8:hi-8] = palette[index_fill]
    result = _dialogue_on_template(a, palette, top, base, (), bearings)
    if not result or any(r["x"] < lo or r["x"]+r["width"] > hi for r in result):
        return []
    for r in result:
        y, x = r["y"]-top, r["x"]-lo
        # Keep the exact proven source indices even when a portrait uses
        # the same RGB value in a different palette slot.
        backing = index_fill[y:y+r["height"], x:x+r["width"]]
        r["background"] = _pack_pixels(backing)
        r["limits"][2] = min(r["limits"][2], hi)
        r["placement"]["bounds"] = r["limits"].copy()
    return result


def _within_raw_ink(a, old, new, pen=0):
    """A fragment's empty padding is not evidence of text beyond the proved row."""
    x, y, w, h = _geometry(old)
    ys,xs=np.where(a[y:y+h,x:x+w]==pen)
    return bool(len(xs) and new["x"]<=x+int(xs.min()) and x+int(xs.max())<new["x"]+new["width"]
                and new["y"]<=y+int(ys.min()) and y+int(ys.max())<new["y"]+new["height"])


def _menu_peer_ink_rows(a, palette, peers, bearings, prior):
    """Read a split-pane text row only when real other frames expose its exact backing."""
    out = []
    for left, right in ((8,154),(166,312)):
        anchors = [r for r in prior if r.get("uncertain") and r.get("kind")=="fixed"
                   and left <= r["x"] < r["x"] + r["width"] <= right and 8 <= r["height"] <= 16]
        if len(anchors) < 2:
            continue
        trials = {}
        for y in sorted({pos for r in anchors for pos in range(max(4,r["y"]-4),min(r["y"]+1,220))}):
            source = a[y:y+16,left:right]
            ink = source == 0
            if not 24 <= ink.sum() <= source.size // 4 or ink[[0,-1]].any() or ink[:,[0,-1]].any():
                continue
            if len(np.unique(source[~ink])) > 5 or palette[0].max() > 64:
                continue
            hit = _spaced_line(ink,bearings.strokes)
            if not hit:
                continue
            x, line = hit
            if sum(has_japanese_letters(c) for c,_,_ in line) < 3:
                continue
            width = max(dx+step for _,dx,step in line)
            if x + width > source.shape[1] or ink[:,:x].any() or ink[:,x+width:].any():
                continue
            l, rr = left+x, left+x+width
            box = dict(x=l, y=y, width=width, height=16)
            if not any(_within_raw_ink(a,r,box) for r in anchors):
                continue
            fill = np.full(source.shape,-1,np.int16)
            witnesses=set()
            complete_witness = False
            for peer, colors in peers:
                sample = peer[y:y+16, left:right]
                viable = colors[sample].max(2) > 65
                if np.count_nonzero(viable & ~ink) * 5 < 3 * source.size:
                    continue
                mapped = _peer_palette_map(source, palette, sample, colors, ~ink, viable, 6, 1)
                if mapped is not None:
                    if np.any(ink&(fill>=0)&(mapped>=0)&(fill!=mapped)):
                        break
                    complete_witness |= bool(np.all(mapped[ink] >= 0))
                    shape=np.packbits(viable).tobytes()
                    if shape not in witnesses and np.any(ink&(mapped>=0)):
                        witnesses.add(shape)
                        mask=ink&(mapped>=0)
                        fill[mask]=mapped[mask]
            else:
                if (not complete_witness and len(witnesses)<2) or np.any(fill[ink]<0):
                    continue
                original=source.copy()
                original[ink]=fill[ink]
                bounds=[l,y,rr,y+16]
                result=_small_bitmap_region(a,palette,(),_sample_styles,l,y,width,16,
                     ink[:,x:x+width],original[:,x:x+width],line,None,12,bounds,"left")
                result.pop("font_size",None)
                result["preserve_right_margin"] = True
                trials[(l,y,width,result["text"])]=result
        ordered = sorted(trials.values(),key=lambda r:r["y"])
        if len({r["y"] for r in ordered}) != len(ordered):
            continue
        for i,r in enumerate(ordered):
            if i+1 < len(ordered):
                pitch = ordered[i+1]["y"]-r["y"]
                if pitch < 16:
                    raw = a[r["y"]+pitch:r["y"]+16,r["x"]:r["x"]+r["width"]]
                    if pitch<12 or np.any(raw==0):
                        break
                    # The renderer keeps a full 16px template, not a cropped tile.
                    r["height"]=pitch
                    r["limits"][3]=r["y"]+pitch
                    r["placement"]["bounds"][3]=r["y"]+pitch
        else:
            out.extend(ordered)
    return out


def _menu_peer_ink_reads(files, fresh, bearings, stop_event=None):
    """Index candidates by the outer window; paint authority stays with the raw text lane."""
    def read(path):
        try:
            with path.open("rb") as file:
                head = file.read(26)
            if not head.startswith(b"\x89PNG") or head[16:24] != bytes.fromhex("00000140000000f0"):
                return None
            image = load_image(path.read_bytes())
            if image.mode != "P" or image.info.get("transparency") is not None:
                return None
        except (UnidentifiedImageError, OSError, zlib.error):
            return None
        a = np.asarray(image)
        palette = _palette(image)
        rgb = palette[a]
        border = np.concatenate((rgb[:7].ravel(), rgb[-7:].ravel(),
                                 rgb[:, :6].ravel(), rgb[:, -6:].ravel()))
        return (border >> 3).tobytes(), a, palette

    candidates = [name for name, group in fresh.items()
                  if sum(bool(r.get("uncertain")) for r in group.values()) >= 2]
    candidate_names = set(candidates)
    groups = defaultdict(list)
    for name in candidates:
        if stop_event is not None and stop_event.is_set():
            return
        if specimen := read(files[name]):
            key, a, palette = specimen
            groups[key].append((name, a, palette))
    if not groups:
        return
    for name, path in files.items():
        if stop_event is not None and stop_event.is_set():
            return
        if name in candidate_names or name.partition("/")[0].casefold() != "panorama":
            continue
        if (specimen := read(path)) and specimen[0] in groups:
            key, a, palette = specimen
            if len(groups[key]) <= 12:
                groups[key].append((name, a, palette))

    def overlap(a, b):
        return (a["x"] < b["x"]+b["width"] and b["x"] < a["x"]+a["width"]
                and a["y"] < b["y"]+b["height"] and b["y"] < a["y"]+a["height"])

    for group in groups.values():
        if not 3 <= len(group) <= 12:
            continue
        for name, a, palette in group:
            if stop_event is not None and stop_event.is_set():
                return
            if name not in candidate_names:
                continue
            prior = list(fresh[name].values())
            peers = [(b, colors) for n, b, colors in group if n != name]
            rows = _menu_peer_ink_rows(a, palette, peers, bearings, prior)
            if len(rows) < 2:
                continue
            # Several adjacent rows may touch an old box's empty padding.
            # Decide replacement for the whole set, never by that padding.
            retained = [p for p in prior if not (p.get("uncertain") and p.get("kind") == "fixed"
                        and any(_within_raw_ink(a, p, r) for r in rows))]
            if not any(overlap(p, r) for p in retained for r in rows):
                yield name, files[name].read_bytes(), retained + rows


class _DialogueSources:
    def __init__(self, files, stop_event):
        self.files, self.stop_event = files, stop_event

    def read(self, entry):
        name, path = entry
        if self.stop_event is not None and self.stop_event.is_set():
            return name, path, ()
        try:
            image = load_image(path.read_bytes())
        except (UnidentifiedImageError, OSError, zlib.error):
            return name, path, ()
        # Nonblank bodies are only needed if a verified donor matches.
        return name, path, [(key, panel if blank else None, image.height == 80)
                            for key, panel, blank in _dialogue_windows(image)]

    def other_panels(self, name, key):
        for peer, path in self.panel_paths[key]:
            if peer == name:
                continue
            try:
                im = load_image(path.read_bytes())
            except (UnidentifiedImageError, OSError, zlib.error):
                continue
            for chrome, panel, blank in _dialogue_windows(im):
                if chrome == key and not blank:
                    yield panel

    def near_paper_peers(self, name, chrome):
        for peer, path in self.pale_paths[chrome].items():
            if peer == name:
                continue
            try:
                im = load_image(path.read_bytes())
            except (UnidentifiedImageError, OSError, zlib.error):
                continue
            for key, panel, _ in _dialogue_windows(im):
                if _pale_window_chrome(key) == chrome:
                    yield panel

    def index(self):
        donors, pending = {}, []
        self.panel_paths = defaultdict(list)
        self.pale_paths = defaultdict(dict)
        with ThreadPoolExecutor(max_workers=min(12, len(self.files))) as pool:
            for name, path, windows in pool.map(self.read, self.files.items()):
                for key, panel, single in windows:
                    if single:
                        self.pale_paths[_pale_window_chrome(key)][name] = path
                    if panel is None:
                        pending.append((name, path, key))
                        self.panel_paths[key].append((name, path))
                    elif key not in donors:
                        donors[key] = panel
                    elif donors[key] is not None and not np.array_equal(donors[key], panel):
                        donors[key] = None
        stripe_peers = defaultdict(dict)
        for key, images in self.panel_paths.items():
            # The portrait can tint the left rail without changing the backing.
            stripe_peers[key[:3] + key[4:]].update(images)
        return donors, pending, self.panel_paths, self.pale_paths, stripe_peers


def _dialogue_template_reads(files, tables, bearings, stop_event=None, *, window_tiles=()):
    yield from _title_captions_from_window_assets(files,tables,bearings,stop_event)
    sources = _DialogueSources(files, stop_event)
    donors, pending, panel_paths, pale_paths, stripe_peers = sources.index()
    other_panels = sources.other_panels
    near_paper_peers = sources.near_paper_peers
    @lru_cache(maxsize=128)
    def exact_lead(path, frame):
        try:
            peer = _indexed(load_image(path.read_bytes()))
        except (UnidentifiedImageError, OSError, zlib.error):
            return
        if peer is None or peer.info.get("transparency") is not None:
            return
        palette = _palette(peer)
        row = _dialogue_striped_lead(np.asarray(peer)[frame:frame + 16, 64:312], palette, bearings)
        if row is not None and not row[-1].any():
            return tuple(row[0]), row[1].tobytes(), row[2].tobytes(), palette[row[3]].tobytes()

    witnesses = defaultdict(lambda: defaultdict(lambda: defaultdict(set)))
    deferred, accepted = [], []
    complete = defaultdict(list)
    for name, path, key in pending:
        if stop_event is not None and stop_event.is_set():
            return
        base = donors.get(key)
        if key in donors and base is None:
            continue  # Two conflicting blank templates.
        try:
            data = path.read_bytes()
            image = _indexed(load_image(data))
        except (UnidentifiedImageError, OSError, zlib.error):
            continue
        if image is None or not any(other == key and not blank for other, _, blank
                                    in _dialogue_windows(image)):
            continue
        a = np.asarray(image)
        palette = _palette(image)
        top = key[0] + 8
        crop = a[top:top + 64, 8:312]
        if image.height == 80:
            found = _dialogue_portrait_reads(a, palette, top, tables, bearings, window_tiles)
            if not found and len(panel_paths[key]) > 1:
                found = _dialogue_dual_portrait_reads(
                    a, palette, top, tables, bearings, window_tiles, other_panels(name, key)
                )
            if not found and image.info.get("transparency") is None:
                chrome = _pale_window_chrome(key)
                if 3 <= len(pale_paths[chrome]) <= 24:
                    found = _quantized_pale_peer_rows(a, palette, top, bearings,
                                                      near_paper_peers(name, chrome))
            if found:
                yield name, data, key[0], found
            continue
        if base is None:
            base = _dialogue_grid_background(crop, palette)
        found = _dialogue_on_template(a, palette, top, base, tables, bearings) if base is not None else []
        if not found and key in donors:
            measured = _dialogue_grid_background(crop, palette)
            if measured is not None:
                base = measured
                found = _dialogue_on_template(a, palette, top, base, tables, bearings)
        partial = False
        if not found:
            lanes = _dialogue_lane_background(crop, palette)
            if lanes is not None:
                found = _dialogue_on_template(a, palette, top, lanes, tables, bearings)
                if len(found) < 2:
                    found = []
                partial = bool(found)
        if not found:
            found = _dialogue_phase_reads(a, palette, top, tables, bearings)
        if not found and window_tiles:
            found = _dialogue_system_reads(a, palette, top, tables, bearings, window_tiles)
        if not found and window_tiles and len(panel_paths[key]) > 1:
            found = _dialogue_dual_portrait_reads(
                a, palette, top, tables, bearings, window_tiles, other_panels(name, key)
            )
        if not found and image.info.get("transparency") is None:
            found = _dialogue_diagonal_reads(a, palette, top, tables, bearings)
        if not found and window_tiles:
            found = _dialogue_quantized_rows(a, palette, top, tables, bearings, window_tiles)
            partial = bool(found)
        if not found and image.info.get("transparency") is None:
            found = _dialogue_diagonal_suffix_rows(a, palette, top, tables, bearings)
            partial = bool(found)
        if (found and image.info.get("transparency") is None
                and all(r["y"] >= top + 16 for r in found)
                and any(r["x"] == 80 and r["y"] in (top + 16, top + 32) for r in found)):
            lead = _dialogue_striped_lead(a[top:top + 16, 64:312], palette, bearings)
            if lead is not None:
                line, ink, cast, fill, shade, left = lead
                peers = stripe_peers[key[:3] + key[4:]]
                if (not left.any() or (1 < len(peers) <= 32 and any(
                    exact_lead(peer_path, top) == (tuple(line), ink.tobytes(), cast.tobytes(),
                                                  palette[fill].tobytes())
                    for peer, peer_path in peers.items() if peer != name
                ))):
                    found = [_dialogue_striped_lead_region(a, palette, top, tables, lead), *found]
        if found:
            for region in found:
                _dialogue_prefix_witness(region, top, witnesses[key])
            family = key[:2] + key[3:]  # An overlay may alter bottom chrome.
            whole = {row["y"] for row in found} == set(range(top, top + 64, 16))
            if len(found) >= 3 and (not partial or whole):
                complete[family].append((a, palette, found))
            accepted.append((name, data, family, a, palette, found, partial and not whole))
        elif base is not None:
            changed = (palette[crop] != base).any(2)
            ys, xs = np.nonzero(changed)
            if len(xs) and xs.max() - xs.min() <= 12 and ys.max() - ys.min() < 16:
                deferred.append((name, data, key, a, palette, base))
    for name, data, family, a, palette, found, partial in accepted:
        if stop_event is not None and stop_event.is_set():
            return
        if partial and complete.get(family):
            extra = _dialogue_peer_rows(a, palette, family[0] + 8, found,
                                        complete[family], tables, bearings)
            if extra:
                found = sorted(found + extra, key=lambda row: (row["y"], row["x"]))
        yield name, data, family[0], found
    for name, data, key, a, palette, base in deferred:
        if stop_event is not None and stop_event.is_set():
            return
        prefixes = {}
        for signature, sources in witnesses[key].items():
            if len(sources) == 1:
                head, masks = next(iter(sources.items()))
                if len(masks) >= 2:
                    prefixes[signature] = head
        if prefixes:
            found = _dialogue_on_template(a, palette, key[0] + 8, base, tables, bearings, prefixes)
            if found:
                yield name, data, key[0], found


def _replace_dialogue_fragments(old, new, top):
    """Only replace existing fragments if the decoded line covers their text and pixels."""
    candidates = []
    for row in new:
        if row.pop("_sampled_fill", False) and any(
            row["x"] < r["x"] + r["width"] and r["x"] < row["x"] + row["width"]
            and row["y"] < r["y"] + r["height"] and r["y"] < row["y"] + row["height"]
            for r in old
        ):
            # A sampled fill can recover an empty lane but need not restyle
            # a row that the direct reader already decoded.
            continue
        candidates.append(row)
    if not candidates:
        return None
    new = candidates

    def overlap(r):
        # Existing annotations in another lane of the same window stay intact.
        return r["y"] < top + 80 and r["y"] + r["height"] > top and any(
            r["x"] < q["x"] + q["width"] and r["x"] + r["width"] > q["x"]
            and r["y"] < q["y"] + q["height"] and r["y"] + r["height"] > q["y"]
            for q in new
        )

    def contained(r, other):
        return (other["x"] <= r["x"]
                and r["x"] + r["width"] <= other["x"] + other["width"]
                and other["y"] <= r["y"]
                and r["y"] + r["height"] <= other["y"] + other["height"])

    def plain(text):
        return re.sub(r"\s+", "", COLOR.sub("", text))

    inside = [r for r in old if overlap(r)]
    if [plain(r["text"]) for r in inside] == [plain(r["text"]) for r in new]:
        return
    if any(not any(contained(r, q) and plain(r["text"]) in plain(q["text"]) for q in new)
           for r in inside):
        return
    return [r for r in old if not overlap(r)] + new


def _dialogue_layer_rows(a, palette, layer, rows, blanks, tables, bearings):
    """Restore a composited text layer from an independently visible clean layer."""
    rgb = palette[a]
    background = layer[0, 0]
    candidates = {}
    for row in rows:
        x, y, w = (row[k] for k in ("x", "y", "width"))
        patch = np.s_[y:y + 16, x:x + w]
        owned = (layer[patch] != background).any(2)
        if (owned.sum() < 30 or 2 * owned.sum() > owned.size
                or not np.array_equal(layer[patch][owned], rgb[patch][owned])):
            continue
        candidates[x, y, w] = row, patch, owned, {}
    if not candidates:
        return []
    for ref in blanks:
        for row, patch, owned, matches in candidates.values():
            fill = ref[patch]
            source = rgb[patch]
            if (not np.array_equal(fill[~owned], source[~owned])
                    or np.any((fill == source).all(2) & owned)):
                continue
            # Every color underneath the glyphs must be shown at least twice
            # on the very same scanline, outside the text in both layers.
            if not all(
                np.count_nonzero((line == color).all(1) & ~mark) >= 2
                for line, mark in zip(fill, owned)
                for color in np.unique(line[mark], axis=0)
            ):
                continue
            matches[fill[owned].tobytes()] = fill[owned]
    result = []
    for (x, y, w), (row, patch, owned, matches) in candidates.items():
        if len(matches) != 1:
            continue
        top = max(0, min(y - 16, 176))
        base = rgb[top:top + 64, 8:312].copy()
        base[y - top:y - top + 16, x - 8:x - 8 + w][owned] = next(iter(matches.values()))
        verified = _dialogue_on_template(a, palette, top, base, tables, bearings)
        if len(verified) == 1:
            fresh = verified[0]
            if (fresh["limits"] == [x, y, x + w, y + 16]
                    and COLOR.sub("", fresh["text"]) == COLOR.sub("", row["text"])):
                if row.get("placement", {}).get("align") in ("left", "center", "right"):
                    fresh["placement"]["align"] = row["placement"]["align"]
                result.append(fresh)
    return result


def _peer_witnessed_caption_cards(files, by_file, bearings, stop_event=None):
    """Recover native card text only over unanimous independently visible fill."""
    if not 8 <= len(files) <= 256:
        return
    groups = defaultdict(list)
    for name, path in files.items():
        if stop_event is not None and stop_event.is_set():
            return
        try:
            data = path.read_bytes()
            image = load_image(data)
        except (UnidentifiedImageError, OSError, ValueError, zlib.error):
            continue
        if image.mode != "P" or image.size != (320, 80):
            continue
        a = np.asarray(image)
        alpha = image.info.get("transparency")
        # Transparency on the decorative rim is not inside the area we
        # reconstruct. Keep the rim untouched; require opacity in the pane.
        if alpha is not None and (not isinstance(alpha, int) or (a[8:72,8:312] == alpha).any()):
            continue
        palette = _palette(image)
        colors = ((palette[:,0].astype(np.uint32) << 16)
                  | (palette[:,1].astype(np.uint32) << 8) | palette[:,2])
        raw = a[8:72,8:312]
        brightness = palette.astype(np.int16).sum(1)[raw]
        levels = np.unique(brightness)
        forms = []
        for lo, hi in zip(levels, levels[1:]):
            if hi-lo < 120:
                continue
            ink = brightness <= lo
            if not 260 <= ink.sum() <= raw.size//3:
                continue
            shade = np.zeros_like(ink)
            for y in range(0,64,16):
                shade[y+1:y+16,1:] = ink[y:y+15,:-1] & ~ink[y+1:y+16,1:]
            sampled = np.unique(raw[shade])
            if len(sampled) == 1 and np.array_equal(raw==sampled[0],shade):
                forms.append((ink,shade,int(sampled[0])))
        if len(forms) != 1:
            continue
        ink,shade,dark = forms[0]
        frame = np.r_[a[:6].ravel(),a[-6:].ravel(),a[:,:6].ravel(),a[:,-6:].ravel()]
        groups[colors[frame].tobytes()].append((name,data,palette,colors,raw,ink,shade,dark))
    for group in groups.values():
        if len(group) < 8:
            continue
        min_color = np.full((64,304),0xffffffff,np.uint32)
        max_color = np.zeros((64,304),np.uint32)
        votes = np.zeros((64,304),np.uint16)
        distinct = set()
        for name,data,palette,colors,raw,ink,shade,dark in group:
            rgb = colors[raw]
            signature = rgb.tobytes()
            if signature in distinct:
                continue
            distinct.add(signature)
            clear = ~(ink|shade)
            min_color[clear] = np.minimum(min_color[clear],rgb[clear])
            max_color[clear] = np.maximum(max_color[clear],rgb[clear])
            votes[clear] += 1
        if len(distinct) < 8 or (min_color[votes>0] != max_color[votes>0]).any():
            continue
        for name,data,palette,colors,raw,ink,shade,dark in group:
            if stop_event is not None and stop_event.is_set():
                return
            prior=by_file.get(name,{})
            if any(not r.get("uncertain") or r["width"] > 20 or r.get("grid")
                   or r.get("frame") or r.get("scale",1)!=1 for r in prior.values()):
                continue
            owned=ink|shade
            if (votes[owned]<2).any():
                continue
            decoded=[]
            for i in range(0,64,16):
                q=ink[i:i+16]
                got = _spaced_line(q,bearings.strokes) if q.any() else (0,[])
                if not got:
                    break
                decoded.append(got)
            if (len(decoded)!=4 or sum(bool(v) for _,v in decoded)<3
                    or any(x or (line and sum(has_japanese_letters(c) for c,_,_ in line)<2)
                           for x,line in decoded)):
                continue
            extent=np.flatnonzero(owned.any(0))
            width=max(int(extent[-1])+1,max(line[-1][1]+line[-1][2] for _,line in decoded if line))
            if width>304:
                continue
            for r in prior.values():
                x, y, w, h = _geometry(r)
                clip=r.get("clip_top",0)
                if not (8<=x<x+w<=8+width and 8<=y<y+h<=72 and 0<=clip<=16-h and r.get("ink")):
                    break
                old=_unpack_mask(r["ink"], count=16*w).reshape(16,w)[clip:clip+h].astype(bool)
                if not old.any() or (old&~ink[y-8:y-8+h,x-8:x-8+w]).any():
                    break
            else:
                fill=raw.copy()
                for k in np.unique(max_color[owned]):
                    ids=np.flatnonzero(colors==k)
                    if len(ids)!=1:
                        break
                    fill[owned&(max_color==k)]=ids[0]
                else:
                    lines=[line for _,line in decoded]
                    tile=raw[:,:width]
                    strokes=shade[:,:width]
                    r=_sample_styles((0,0,width,4,lines,ink[:,:width],fill[:,:width],dark,None),tile,palette,())
                    if len(r["styles"])!=1:
                        continue
                    box=[8,8,8+width,72]
                    r.update(x=8,y=8,width=width,height=64,kind="fixed",limits=box,
                             placement={"align":"left","bounds":box.copy()},
                             source_shadow=_pack_mask(strokes),
                             source_shadow_colors=_pack_pixels(tile[strokes]),
                             source_default_style=next(iter(r["styles"])))
                    yield name,data,r


def _unproved_layered_dialogue_fragments(a, palette, bearings, regions):
    """Refuse cropped subtitle guesses when distinct source texture is unproved."""
    if a.shape != (240,320) or not 2<=len(regions)<=4:
        return False
    lanes=[]
    mixed=0
    for r in sorted(regions,key=lambda q:q["y"]):
        if (r.get("kind")!="fixed" or not r.get("uncertain") or not r.get("clip_top")
                or r.get("frame") or r.get("grid") or r.get("preserved_pixels")
                or r.get("shadow") is None or not r.get("ink_palette")):
            return False
        x, y, w, h = _geometry(r)
        phase=y-r["clip_top"]
        if not (160<=phase<=224 and 104<=x and x+w<=316 and 8<=h<=15):
            return False
        pen=set(zlib.decompress(bytes.fromhex(r["ink_palette"])))
        if len(pen)!=1:
            return False
        pen=pen.pop()
        if int(palette[pen].min())<180:
            return False
        lane=a[phase:phase+16,80:312]
        ink=lane==pen
        match=_spaced_line(ink,bearings.strokes)
        if not match or not 80<=match[0]+80<=96:
            return False
        start,line=match
        if x-(start+80)<24 or sum(has_japanese_letters(ch) for ch,_,_ in line)<4:
            return False
        shadow = _cast_shadow(ink)
        if not shadow.any() or np.any(lane[shadow]!=r["shadow"]):
            return False
        columns=np.flatnonzero((ink|shadow).any(0))
        begin=max(0,int(columns[0])-4)
        end=min(lane.shape[1],int(columns[-1])+5)
        local=lane[:,begin:end]
        hidden=(ink|shadow)[:,begin:end]
        if _witnessed_repeat(local,hidden) is not None:
            return False
        exposed=local[~hidden]
        if np.unique(exposed).size>=6 and np.bincount(exposed).max()*10<9*len(exposed):
            mixed+=1
        lanes.append(phase)
    return mixed>=2 and all(y-x==16 for x,y in zip(lanes,lanes[1:]))


def _dialogue_layer_reads(files, by_file, originals, tables, bearings, stop_event=None):
    """Find text-only sprites that share a verified row with a richer picture."""
    def geometry(row):
        return tuple(row[k] for k in ("x", "y", "width", "height", "scale"))

    def signature(row):
        return geometry(row), COLOR.sub("", row["text"])

    def load(name):
        try:
            path = originals / name
            data = (path if path.is_file() else files[name]).read_bytes()
            return data, _indexed(load_image(data))
        except (UnidentifiedImageError, OSError, zlib.error):
            return None, None

    def clean_layers(source, target):
        for name in files:
            if name in (source, target):
                continue
            if stop_event is not None and stop_event.is_set():
                return
            _, image = load(name)
            if (image is not None and image.size == (320, 240)
                    and image.info.get("transparency") is None):
                yield np.asarray(image.convert("RGB"))

    by_signature = defaultdict(set)
    for name, rows in by_file.items():
        for row in rows.values():
            by_signature[signature(row)].add(name)
    pending = defaultdict(list)
    for source, regions in by_file.items():
        if stop_event is not None and stop_event.is_set():
            return
        rows = sorted(regions.values(), key=lambda row: row["y"])
        if (len(rows) < 3 or len({row["x"] for row in rows}) != 1
                or any(row["height"] != 16 or row["scale"] != 1 or row["x"] < 8
                       or row["x"] + row["width"] > 312 or not 0 <= row["y"] <= 224
                       or row.get("grid") for row in rows)
                or any(q["y"] - r["y"] != 16 for r, q in zip(rows, rows[1:]))):
            continue
        lookups = set().union(*(by_signature[signature(row)] for row in rows))
        if not any(t != source and len(by_file[t]) < len(rows) for t in lookups):
            continue
        _, image = load(source)
        if image is None or image.size != (320, 240):
            continue
        layer = np.asarray(image.convert("RGB"))
        mask = (layer != layer[0, 0]).any(2)
        for row in rows:
            x, y, w = (row[k] for k in ("x", "y", "width"))
            mask[y:y + 16, x:x + w] = False
        if mask.any():
            continue
        for target in sorted(lookups - {source}):
            seen = by_file[target].values()
            if len(seen) >= len(rows) or any(row.get("grid") for row in seen):
                continue
            missing = [r for r in rows if not any(
                r["x"] < q["x"] + q["width"] and r["x"] + r["width"] > q["x"]
                and r["y"] < q["y"] + q["height"] and r["y"] + r["height"] > q["y"] for q in seen
            )]
            if not missing:
                continue
            data, pic = load(target)
            if (pic is None or pic.size != (320, 240)
                    or pic.info.get("transparency") is not None):
                continue
            a = np.asarray(pic)
            palette = _palette(pic)
            rgb = palette[a]
            anchors = {signature(row) for row in seen}
            for row in rows:
                if signature(row) not in anchors:
                    continue
                x, y, w = (row[k] for k in ("x", "y", "width"))
                patch = np.s_[y:y + 16, x:x + w]
                ink = (layer[patch] != layer[0, 0]).any(2)
                if ink.any() and np.array_equal(layer[patch][ink], rgb[patch][ink]):
                    break
            else:
                continue
            found = _dialogue_layer_rows(
                a, palette, layer, missing, clean_layers(source, target), tables, bearings
            )
            if found:
                pending[target].append((data, found))
    for target, options in pending.items():
        if len(options) == 1:  # Do not choose between different overlay sources.
            data, found = options[0]
            yield target, data, found


def _confirm_template_pixels(assets, originals, peers):
    """Verify a foreign pixel against alternating solid cells on the same panel."""
    pending = defaultdict(list)
    for r in assets.values():
        if len(r.get("preserved_pixels", ())) == 1 and r["scale"] == 1 and not r.get("grid"):
            pending[r["file"]].append(r)
    for name, rows in pending.items():
        image = load_image((originals / name).read_bytes())
        source = np.asarray(image.convert("RGB"))
        for r in rows:
            dx, dy = r["preserved_pixels"][0]
            x, y = r["x"], r["y"]
            advance = r["advances"][0][0]
            if (advance != 12 or any(a != advance for a in r["advances"][0])
                    or y < 1 or x < 2 or y + 12 >= image.height):
                continue
            cell = dx // advance
            if cell < 3:
                continue
            right = x + (cell + 1) * advance
            for other, path in peers[image.size]:
                if other == name:
                    continue
                saved = originals / other
                ref = np.asarray(load_image((saved if saved.is_file() else path).read_bytes()).convert("RGB"))
                if not (np.array_equal(ref[y-1, x:right], source[y-1, x:right])
                        and np.array_equal(ref[y+12, x:right], source[y+12, x:right])
                        and np.array_equal(ref[y:y+12, x-2:x], source[y:y+12, x-2:x])):
                    continue
                stripe = ref[y:y+12, x:right]
                colors = stripe[0, ::advance]
                if (np.array_equal(colors[0], colors[1])
                        or not np.array_equal(colors[2:], colors[:-2])
                        or not np.all(stripe == colors.repeat(advance, axis=0))
                        or not np.array_equal(ref[y+dy, x+dx], source[y+dy, x+dx])):
                    continue
                base = _unpack_pixels(r["background"]).reshape(16, -1).copy()
                py = dy + r.get("clip_top", 0)
                flat = int(base[0, 0])
                residue = base != flat
                if residue.sum() != 1 or not residue[py, dx]:
                    continue
                base[py, dx] = flat
                r["background"] = _pack_pixels(base)
                r["template_pixels"] = r.pop("preserved_pixels")
                break
