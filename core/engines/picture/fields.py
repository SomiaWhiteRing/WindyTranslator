"""Locate lines, separate columns and verify individual glyph runs."""

import re
from bisect import bisect_left
from collections import Counter, defaultdict
from functools import lru_cache
from itertools import groupby
from pathlib import Path

import numpy as np

from core.engines import picture_scan_native as native_scan
from core.engines.rm_picture_paragraphs import _enum_row
from core.utils.text_processing import has_japanese_letters

from .bitmap import (
    _MS_MINCHO,
    _MS_UI_GOTHIC,
    _cast_shadow,
    _font_file,
    _ink_runs,
    _shift_ink,
    _spaced_line,
    _tracked_path_layout,
    decode_line,
)


def _match_free_line(
    area, different, first, end, profiles, bearings, visible_bottom, *, isolated=False, shapes=None
):
    mask = different[:, first:end]
    if shapes is None and not 4 <= np.count_nonzero(mask.any(axis=1)) <= 14:
        return None
    pixels = area[:, first:end]
    dll = native_scan.library() if pixels.dtype == np.uint8 else None
    validate_shadows = getattr(dll, "scan_shadow_colors", None)

    def shadows():
        yield None
        if validate_shadows is not None:
            yield from native_scan.shadow_colors(validate_shadows, pixels, mask, visible_bottom)
        else:
            values = np.unique(pixels[mask]) if visible_bottom < 16 else [pixels[mask][-1]]
            yield from map(int, values)

    variants = (
        ((None if color < 0 else color, possible, tracked) for color, possible, tracked in shapes)
        if shapes is not None else ((shadow, None, True) for shadow in shadows())
    )
    for shadow, possible, tracked in variants:
        ink = mask if shadow is None else mask & (pixels != shadow)
        if shapes is None and shadow is not None and validate_shadows is None:
            offset = _shift_ink(ink)
            offset[visible_bottom:] = False
            if not np.array_equal(mask & ~ink, offset & ~ink):
                # A 12px paint surface clips the cast shadow at its lower
                # edge. Only accept this alternate surface when the entire
                # observed layer matches its exact clipping geometry.
                if ink[:2].any() or ink[14:].any():
                    continue
                offset[14:] = False
                if not np.array_equal(mask & ~ink, offset & ~ink):
                    continue
        if possible is None:
            origins = set()
            for length in range(1, min(3, ink.shape[1]) + 1):
                origins.update(bearings.get(ink[:, :length].tobytes(), ()))
            origins = sorted(origins)
        else:
            origins = [pos for pos in range(possible.bit_length()) if possible & (1 << pos)]
        for bearing in origins:
            start = first - bearing
            if start < 0 or (not isolated and different[:, start:first].any()):
                continue
            cell = np.pad(ink, ((0, 0), (bearing, 0)))
            # Many palette/position variants reach the same exact font cell.
            # Keep a bounded, per-run cache; the output still carries the
            # candidate's own coordinates, palette and measured shadow.
            cells, profile_refs = bearings.decoded_cells
            mask_key = cell.tobytes() if cell.shape[1] <= 128 else None
            for profile in profiles:
                if mask_key is None:
                    line = bearings.decode_cells(cell, profile)
                else:
                    if isinstance(profile, dict):
                        identity = id(profile)
                        profile_refs.setdefault(identity, profile)
                    else:
                        identity = profile
                    key = identity, mask_key
                    hit = cells.get(key)
                    if hit is None:
                        line = bearings.decode_cells(cell, profile)
                        if len(cells) >= 2048:
                            cells.pop(next(iter(cells)), None)
                        cells[key] = (line,)
                    else:
                        line = hit[0]
                if not line:
                    continue
                advance = line[-1][1] + line[-1][2]
                stop = min(area.shape[1], max(end, start + advance))
                if isolated or not different[:, end:stop].any():
                    cell = np.pad(cell, ((0, 0), (0, stop - end)))
                    return start, stop, line, cell, shadow, profile
        # The same glyphs can be painted with proportional tracking or with
        # a different face for individual characters. Keep the shadow test
        # above and require a complete tiling, including punctuation.
        if shadow is not None and tracked and ink.any():
            parsed = bearings.tracked_line(ink)
            if parsed:
                origin, line = parsed
                return first + origin, end, line, ink[:, origin:], shadow, "tracked"
    return None


class _ImageLineMatcher:
    """Reuse exact candidates across layout, palette and font passes on one image."""

    def __init__(self, profiles, bearings):
        self.profiles = profiles
        self.bearings = bearings
        self.results = {}

    def match(self, area, different, first, end, visible_bottom, *, isolated=False):
        # A source cell advances at most 16 px. Match and margin checks see
        # only this run and the adjacent bearings, even on a different panel.
        dll = native_scan.library() if area.dtype == np.uint8 and area.shape[0] == 16 else None
        shapes = None
        if dll is not None and hasattr(dll, "scan_line_shapes"):
            shapes = native_scan.line_shapes(
                dll, area[:, first:end], different[:, first:end], visible_bottom, self.bearings
            )
            if not shapes:
                return None
        key = (first, end, area.shape, area.dtype.str, visible_bottom, isolated,
               area[:, first:end].tobytes(),
               different[:, max(0, first-16):end+16].tobytes())
        if key in self.results:
            result = self.results[key]
            if result is None or result[-1] is not self.bearings.mixed or self.profiles[-1] is self.bearings.mixed:
                return result
        result = _match_free_line(area, different, first, end, self.profiles,
                                  self.bearings, visible_bottom, isolated=isolated, shapes=shapes)
        self.results[key] = result
        return result


def _single_line(a, matcher, band):
    """Decode one whole line, including all the unexplained ink on this canvas."""
    h, w = a.shape
    first_y, last_y, first_x, last_x = band
    margin = 15
    padded = np.pad(a, ((margin, margin), (0, 0)))
    for origin in range(last_y - 15, first_y + 1):
        top = origin + margin
        area = padded[top : top + 16]
        # The clean top and bottom margins locate the panel's actual side borders.
        cuts = (
            np.flatnonzero(
                (area[0, 1:] != area[0, :-1]) | (area[-1, 1:] != area[-1, :-1])
            )
            + 1
        )
        left = int(max((x for x in cuts if x <= first_x), default=0))
        right = int(min((x for x in cuts if x > last_x), default=w))
        if np.any((cuts > first_x) & (cuts <= last_x)):
            continue
        panel = area[:, left:right]
        transitions = np.flatnonzero((panel[:, 1:] != panel[:, :-1]).any(axis=0)) + 1
        gaps = np.r_[0, transitions, right - left]
        col = int(gaps[np.diff(gaps).argmax()])
        base = panel[:, col : col + 1]
        different = panel != base
        columns = np.flatnonzero(different.any(axis=0))
        if not len(columns):
            continue
        matched = matcher.match(
            panel,
            different,
            int(columns[0]),
            int(columns[-1]) + 1,
            h - origin,
        )
        if matched:
            start, stop, line, ink, shadow, profile = matched
            ink = np.pad(ink, ((0, 0), (0, panel.shape[1] - stop)))
            region = (left + start, top, right, 1, [line], ink, base, shadow, profile)
            return region, padded, max(0, origin), min(h, origin + 16), margin
    return None


def _profiles(engine_fonts):
    gothic = Path(_font_file("msgothic.ttc")).is_file()
    return (
        *engine_fonts,
        *((0, 2, 3, 4) if gothic else ()),
        *((_MS_MINCHO,) if Path(_font_file("msmincho.ttc")).is_file() else ()),
        *((_MS_UI_GOTHIC,) if gothic else ()),
    )


def _field_candidates(a, period):
    h, w = a.shape
    changes = a[:, period:] != a[:, :-period]
    cumulative = np.pad(changes.cumsum(0, dtype=np.int32), ((1, 0), (0, 0)))
    for y in range(h - 15):
        edges = cumulative[y + 16] != cumulative[y]
        if not edges.any():
            continue
        cuts = np.r_[0, np.flatnonzero(changes[y] | changes[y + 15]) + period, w]
        for i in np.flatnonzero(np.diff(cuts) >= 6):
            left, right = map(int, cuts[i : i + 2])
            columns = np.flatnonzero(edges[left : right - period]) + left + period
            if len(columns) < 2:
                continue
            gutters = np.r_[left, columns, right]
            widest = np.diff(gutters).argmax()
            if gutters[widest + 1] - gutters[widest] < period * 2:
                continue
            panel = a[y : y + 16, left:right]
            base = a[y : y + 16, gutters[widest] : gutters[widest] + 1]
            if period == 2:
                pair = a[y : y + 16, gutters[widest] : gutters[widest] + 2]
                if np.array_equal(pair[:, 0], pair[:, 1]):
                    continue
                base = pair[:, (np.arange(left, right) - gutters[widest]) % 2]
            different = panel != base
            xs = np.flatnonzero(different.any(0))
            groups = np.split(xs, np.flatnonzero(np.diff(xs) > 13) + 1)
            for j, group in enumerate(groups):
                if len(group) < 2:
                    continue
                first, end = int(group[0]), int(group[-1] + 1)
                lo = (
                    left if j == 0 else left + (int(groups[j - 1][-1]) + 1 + first) // 2
                )
                hi = (
                    right
                    if j + 1 == len(groups)
                    else left + (end + int(groups[j + 1][0])) // 2
                )
                yield y, left, right, int(gutters[widest]), first, end, lo, hi


def _picture_fields(
    a, matcher, occupied, period=1, column_hints=None, crowded=None
):
    """Find complete glyph runs inside a flat or horizontally shaded panel."""
    h, w = a.shape
    if h < 16 or w < 6:
        return []
    dll = native_scan.library() if a.dtype == np.uint8 else None
    if dll and hasattr(dll, "scan_screened_fields"):
        font = native_scan.prefix_font(dll, matcher.bearings)
        candidates = native_scan.rows(dll.scan_screened_fields, 8, a, period, font)
    else:
        candidates = (native_scan.rows(dll.scan_fields, 8, a, period) if dll else
                      _field_candidates(a, period))
    hits = []
    last = None
    for y, left, right, origin, first, end, lo, hi in candidates:
        if last != (y, left, right):
            last = y, left, right
            panel = a[y:y+16, left:right]
            base = a[y:y+16, origin:origin+period]
            if period == 2:
                base = base[:, (np.arange(left, right) - origin) % 2]
            different = panel != base
        found = matcher.match(
            panel, different, first, end, 16
        )
        if not found:
            continue
        start, stop, line, ink, shadow, profile = found
        # A lone stroke in a portrait or border is weak evidence for a label.
        if len(line) == 1 and (not line[0][0].isalnum() or ink.sum() < 12):
            continue
        x = left + start
        region = (
            x,
            y,
            left + stop,
            1,
            [line],
            ink,
            base if period == 1 else base[:, start:stop],
            shadow,
            profile,
        )
        hits.append(
            (
                int(ink.sum()),
                region,
                min(lo, x),
                max(hi, left + stop),
                left,
                right,
            )
        )
    fields = []
    for _, region, lo, hi, left, right in sorted(hits, key=lambda h: -h[0]):
        x, y, stop = region[:3]
        if any(
            cx < stop and x < cr and cy < y + 16 and y < cb
            for cx, cy, cr, cb in occupied
        ):
            if crowded is not None:
                ys = np.flatnonzero(region[5].any(1))
                first = y + int(ys[0])
                last = y + int(ys[-1]) + 1 + int(region[7] is not None)
                if not any(
                    cx < stop and x < cr and cy < last and first < cb
                    for cx, cy, cr, cb in occupied
                ):
                    crowded.append((region, first, last))
            continue
        occupied.append((x, y, stop, y + 16))
        fields.append((region, lo, hi, left, right))
    separated, origins = _separate_price_columns(fields, occupied, column_hints)
    joined = []
    for field in sorted(separated, key=lambda field: (field[0][1], field[0][0])):
        region, lo, hi, left, right = field
        x, y, stop, _, (line,), ink, base, shadow, font = region
        if joined:
            previous, prev_lo, _, pl, pr = joined[-1]
            px, py, pend, _, (pline,), pink, pbase, pshadow, pfont = previous
            gap = x - px - sum(g[2] for g in pline)
            # Keep a representable interior space unless other rows establish
            # an independent column at that pen origin.
            if (
                py == y
                and (pl, pr) == (left, right)
                and 0 < gap <= 24
                and font != "tracked"
                and pshadow == shadow
                and (pfont is font or isinstance(font, int) and pfont == font)
                and origins[left, right, x] < 2
                and not (column_hints and (left, right, x) in column_hints)
            ):
                background = pbase[
                    :, np.arange(stop - px) % min(period, pbase.shape[1])
                ]
                mask = np.zeros((16, stop - px), bool)
                mask[:, : pend - px] = pink
                mask[:, x - px :] = ink
                marked = mask.copy()
                if shadow is not None:
                    marked[1:, 1:] |= mask[:-1, :-1]
                if np.array_equal(a[y : y + 16, px:stop] != background, marked):
                    parsed = decode_line(mask, font)
                    if parsed:
                        occupied.remove((px, y, pend, y + 16))
                        occupied.remove((x, y, stop, y + 16))
                        occupied.append((px, y, stop, y + 16))
                        joined[-1] = (
                            (px, y, stop, 1, [parsed], mask, background, shadow, font),
                            prev_lo,
                            hi,
                            left,
                            right,
                        )
                        continue
        joined.append(field)
    return joined


def _separate_price_columns(fields, occupied, column_hints):
    origins = Counter((field[3], field[4], field[0][0]) for field in fields)
    if column_hints is not None:
        for column, count in origins.items():
            if count >= 2:
                column_hints.add(column)
    separated = []
    price_edges = Counter()
    for region, *_ in fields:
        x, _, _, _, (line,), *_ = region
        if re.fullmatch(r"[0-9０-９]+[^\d\s]{1,2}", "".join(ch for ch, _, _ in line)):
            price_edges[x + sum(width for _, _, width in line)] += 1
    for region, lo, hi, left, right in fields:
        x, y, stop, _, (line,), ink, base, shadow, profile = region
        # A word after a blank advance can be the start of the next table
        # column. Require that same pen origin independently on other rows.
        cuts = [
            i
            for i in range(1, len(line))
            if not line[i - 1][0].strip()
            and line[i][0].strip()
            and (
                origins[left, right, x + line[i][1]] >= 2
                or column_hints is not None
                and (left, right, x + line[i][1]) in column_hints
            )
        ]
        value = "".join(ch for ch, _, _ in line)
        amount = re.search(r"[0-9０-９]+[^\d\s]{1,2}$", value)
        if amount and amount.start() and any(
            price_edges.get(edge, 0) >= 2
            for edge in range(x + sum(g[2] for g in line) - 1, x + sum(g[2] for g in line) + 2)
        ):
            cuts = sorted(set([*cuts, amount.start()]))
        if not cuts:
            separated.append((region, lo, hi, left, right))
            continue
        occupied.remove((x, y, stop, y + 16))
        for i, j in zip([0, *cuts], [*cuts, len(line)]):
            part = line[i:j]
            while part and not part[-1][0].strip():
                part = part[:-1]
            if not part:
                continue
            start = part[0][1]
            end = min(stop - x, part[-1][1] + part[-1][2] + int(shadow is not None))
            sub = (
                x + start,
                y,
                x + end,
                1,
                [[(ch, dx - start, w) for ch, dx, w in part]],
                ink[:, start:end],
                base if base.shape[1] == 1 else base[:, start:end],
                shadow,
                profile,
            )
            separated.append(
                (
                    sub,
                    lo if i == 0 else x + start,
                    hi if j == len(line) else x + line[j][1],
                    left,
                    right,
                )
            )
            occupied.append((x + start, y, x + end, y + 16))
    return separated, origins


def _field_alignment(measures, index):
    l, mid, r, y, left, right = measures[index]
    votes = [0, 0, 0]
    for j, (ol, om, orr, oy, pl, pr) in enumerate(measures):
        if (
            j == index
            or oy == y
            or abs(oy - y) > 80
            or abs(pl - left) > 2
            or abs(pr - right) > 2
        ):
            continue
        # Equal-width copies carry no alignment evidence.
        if abs((r - l) - (orr - ol)) <= 2:
            continue
        for k, agrees in enumerate(
            (abs(ol - l) <= 1, abs(om - mid) <= 2, abs(orr - r) <= 1)
        ):
            votes[k] += agrees
    winner = votes.index(max(votes))
    certain = max(votes) > 0 and votes.count(max(votes)) == 1
    return winner, certain


def _field_layouts(a, fields, occupied):
    # Compare pen origins and advances, never the shadow or the ink bounding box.
    measures = []
    for region, _, _, left, right in fields:
        x = region[0]
        width = sum(c[2] for c in region[4][0])
        measures.append((x, 2 * x + width, x + width, region[1], left, right))
    for index, (region, lo, hi, left, right) in enumerate(fields):
        x, y, stop = region[:3]
        l, mid, r = measures[index][:3]
        for cx, cy, cr, cb in occupied:
            if cy < y + 16 and y < cb:
                if cr <= x:
                    lo = max(lo, cr)
                if cx >= stop:
                    hi = min(hi, cx)
        winner, certain = _field_alignment(measures, index)
        if not certain:
            # A symmetric panel or an anchored left margin can break a tie.
            if abs(mid - left - right) <= 2 and (x - left) >= 3:
                winner = 1
            else:
                winner = 0
        if winner == 1:
            room = min(mid - 2 * lo, 2 * hi - mid)
            l = max(lo, (mid - room) // 2)
            r = min(hi, mid - l)
        elif winner == 2:
            l, r = lo, min(r, hi)
        else:
            l, r = x, hi
        # The manual bounds can borrow blank padding but cannot cross a rule,
        # an illustration, another field, or the edge of this frame.
        nearest_above = max(
            (cb for cx, cy, cr, cb in occupied if cx < hi and lo < cr and cb <= y),
            default=0,
        )
        nearest_below = min(
            (cy for cx, cy, cr, cb in occupied if cx < hi and lo < cr and cy >= y + 16),
            default=len(a),
        )
        top, bottom = y, y + 16
        while top > (nearest_above + y) // 2 and np.array_equal(
            a[top - 1, lo:hi], a[y, lo:hi]
        ):
            top -= 1
        while bottom < (nearest_below + y + 16) // 2 and np.array_equal(
            a[bottom, lo:hi], a[y + 15, lo:hi]
        ):
            bottom += 1
        yield (
            region,
            {
                "align": ("left", "center", "right")[winner],
                "bounds": [int(l), y, int(r), y + 16],
            },
            [lo, top, hi, bottom],
            not certain,
        )


def _repeated_rows(a, period):
    """Infer a tile only from two adjacent, identical copies on the same scanline."""
    h, w = a.shape
    scan_rows = getattr(native_scan.library(), "scan_repeated_rows", None) if a.dtype == np.uint8 else None
    if scan_rows is not None:
        return native_scan.repeated_rows(scan_rows, a, period)
    clean = a.copy()
    valid = np.zeros(h, bool)
    distinctive = np.zeros(h, bool)
    columns = np.arange(w, dtype=np.int32)
    positions = columns[:-period]
    # Longest consecutive equal run in each row. argmax keeps the first
    # run on a tie, just like the scalar scan. Bound scratch space on sheets.
    for top in range(0, h, 64):
        block = a[top:top+64]
        equal = block[:, period:] == block[:, :-period]
        last_break = np.maximum.accumulate(np.where(equal, -1, positions), axis=1)
        lengths = positions - last_break
        ends = lengths.argmax(axis=1)
        rows = np.arange(len(block))
        longest = lengths[rows, ends]
        rows = rows[longest >= period]
        if not len(rows):
            continue
        starts = ends[rows] + 1 - longest[rows]
        tile = block[rows[:, None], starts[:, None] + columns[:period]]
        paint = tile[np.arange(len(rows))[:, None], (columns - starts[:, None]) % period]
        clean[top + rows] = paint
        valid[top + rows] = np.count_nonzero(block[rows] == paint, axis=1) * 2 > w
        distinctive[top + rows] = (True if period == 1 else
                                    (tile[:, :period//2] != tile[:, period//2:]).any(axis=1))
    return clean, valid, distinctive


_KEYCAP = re.compile(
    r"\[(?:(?:(?:Ctrl|Alt|Shift)\+)*(?:[A-Z]|F(?:[1-9]|1[0-9]|2[0-4])|"
    r"Shift|Ctrl|Alt|Space|Enter|Return|Esc(?:ape)?|Tab|Backspace|Delete|"
    r"Home|End|Page ?(?:Up|Down)|Left|Right|Up|Down)|[←→↑↓ 　]+)\]|\ufffc",
    re.IGNORECASE,
)


def _label_parts(line):
    """Keep spaces inside labels, but leave shortcut tokens and their padding painted."""
    text = "".join(ch for ch, _, _ in line)
    start = 0
    for key in _KEYCAP.finditer(text):
        end = key.start()
        while end > start and text[end - 1].isspace():
            end -= 1
        if end > start:
            yield line[start:end]
        start = key.end()
        while start < len(line) and text[start].isspace():
            start += 1
    if start < len(line):
        yield line[start:]


def _enum_transition(value):
    return re.match(r"^([ァ-ヺ一-鿿A-Za-z0-9の々ー]{2,}[・･‥…]{2,}。)(?=.{5,}$)",value)


def _field_value(m):
    r = m[0]
    return "".join(ch for ch, _, _ in r[4][0])


def _field_origin(region, index):
    dx = region[4][0][index][1]
    nz = np.flatnonzero(region[5][:, dx:].any(0))
    return region[0] + dx + (int(nz[0]) if len(nz) else 0)


def _mark_shape(region, index):
    offset = region[4][0][index][1]
    ink = region[5][:, offset:]
    ys, xs = np.nonzero(ink)
    if not len(xs):
        return None
    mask = ink[ys.min():ys.max()+1, xs.min():xs.max()+1]
    return mask.shape, np.packbits(mask).tobytes()


class _FieldSplitter:
    """Separate controls and table columns using shared visual evidence."""

    def __init__(self, matches):
        self.matches = matches
        # A suffix column can be tiled at a fixed origin even when the first
        # recognition pass decoded it as part of each preceding item name.
        self.price_pattern = r"(?:[0-9]{3,11}|[０-９]{3,11})[ＧG]"
        self.price_origins = Counter(_field_origin(m[0], 0) for m in self.matches
                                if re.fullmatch(self.price_pattern, _field_value(m)))
        self.price_edges = Counter(m[0][2] for m in self.matches
                              if re.search(r"\s" + self.price_pattern + "$", _field_value(m)))
        self.price_cells = [(m[2], m[0][0], m[0][2]) for m in self.matches
                       if re.fullmatch(self.price_pattern, _field_value(m))]
        self.price_labels = [(m[2], m[0][0], m[0][2]) for m in self.matches
                        if re.search("[ぁ-ゖァ-ヺ一-鿿]",_field_value(m))]
        self.standalone_marks = Counter((_field_origin(m[0], 0), _mark_shape(m[0], 0)) for m in self.matches
                                   if re.fullmatch(r"[\u00d7\u0445xX\uff58\uff38]", _field_value(m)))
        self.bracket_origins = Counter()
        self.suffix_origins = defaultdict(set)
        self.independent_tags = []
        self.left_fields = {(m[2], m[0][0]) for m in self.matches}
        for m in self.matches:
            r = m[0]
            suffix = re.search(r"【[^【】]{1,8}】$", _field_value(m))
            if suffix:
                origin = _field_origin(r, suffix.start())
                self.bracket_origins[origin] += 1
                if suffix.start():
                    self.suffix_origins[suffix[0]].add(origin)
                if suffix.start() == 0:
                    self.independent_tags.append((m[2], _field_origin(r, 0)))

    def right_aligned_prices(self, x, y, edge):
        # A right-aligned number changes its left coordinate as digits
        # change. Validate the fixed right boundary using independent
        # label/price pairs on distinct nearby rows.
        rows={py for py,px,pr in self.price_cells
              if 0<abs(py-y)<=80 and abs(pr-edge)<=2 and
              any(abs(py-ly)<=1 and abs(lx-x)<=2 and lr<=px for ly,lx,lr in self.price_labels)}
        return len(rows)>=3

    def aligned_tag_gap(self, region, cut, y):
        x = region[0]
        start = _field_origin(region, cut)
        before = np.flatnonzero(region[5][:, :region[4][0][cut][1]].any(0))
        if not len(before) or start - x - before[-1] - 1 < 8:
            return False
        return len({ty for ty, tx in self.independent_tags
                    if abs(tx - start) <= 3 and ty != y and (ty, x) in self.left_fields}) >= 3

    def split(self, match, skip=0):
        region, raster, y, bottom, margin, _, limits, _ = match
        x, top, right, n, (line,), ink, base, shadow, font = region
        if len(line) > 1 and line[0][0] == "◆":
            skip = 1
        if skip:
            offset = line[skip][1]
            x += offset
            line = [(ch, dx - offset, adv) for ch, dx, adv in line[skip:]]
            ink = ink[:, offset:]
            if base.shape[1] != 1:
                base = base[:, offset:]
            region = (x, top, right, n, [line], ink, base, shadow, font)
            limits = [max(x, limits[0]), *limits[1:]]
            placement = dict(match[5] or {"align": "left", "bounds": limits})
            placement["bounds"] = [
                max(x, placement["bounds"][0]),
                *placement["bounds"][1:],
            ]
            match = region, raster, y, bottom, margin, placement, limits, match[-1]
        value = "".join(ch for ch, _, _ in line)
        columns = re.fullmatch(r"([A-Z]{2,})([一-鿿ァ-ヺ]{1,3})([A-Z]{2,}[0-9０-９]+)", value)
        parts = None
        if columns:
            # Adjacent caption/value columns can have no gutter at all.
            # Require the two captions to share ink and the value to have
            # a distinct swatch before partitioning their editable rectangles.
            a0, a1 = columns.end(1), columns.end(2)
            starts = [0, line[a0][1], line[a1][1], line[-1][1] + line[-1][2]]
            pixels = raster[top:top+16, x:right]
            swatches = [set(pixels[:, l:r][ink[:, l:r]]) for l, r in zip(starts, starts[1:])]
            captions = swatches[0] & swatches[2]
            if captions - swatches[1] and swatches[1] - (swatches[0] | swatches[2]):
                parts = (line[:a0], line[a0:a1], line[a1:])
        field_parts = fixed_unit = fixed_numbered = False
        if parts is None:
            parts, cut, fixed_unit = self._price_or_unit(match, value)
            if cut is None:
                parts, cut, fixed_numbered = self._column_parts(match, value)
            if cut is None:
                parts, cut = self._heading_parts(match, value)
            if parts is not None:
                field_parts = True
                if shadow is not None and (ink[:-1, line[cut][1]-1].any()
                                            and ink[:, line[cut][1]].any()):
                    # No unambiguous cut through touching ink and shadow.
                    yield match
                    return
        if parts is None and not _KEYCAP.search(value):
            yield match
            return
        fields = []
        for part in parts or _label_parts(line):
            start = part[0][1]
            end = min(right - x, part[-1][1] + part[-1][2])
            if shadow is not None:
                # Do not erase a neighbouring key's shadow or claim the first
                # ink column of the next key as this label's trailing shadow.
                if start and ink[:-1, start - 1].any():
                    if not field_parts or ink[:, start].any():
                        continue
                    # The preceding cell owns the shadow in this empty bearing.
                    start += 1
                    part = [(ch, max(dx, start), adv - (start - dx) if dx < start else adv)
                            for ch, dx, adv in part]
                if end < right - x and ink[:-1, end - 1].any():
                    if ink[:, end].any():
                        continue
                    end += 1
            after = np.flatnonzero(ink[:, end:].any(0))
            hi = min(limits[2], x + end + int(after[0])) if len(after) else limits[2]
            if fixed_numbered or (fixed_unit and start == 0):
                hi = min(hi, x + end)
            bounds = [max(x + start, limits[0]), y, hi, bottom]
            sub = (
                x + start,
                top,
                x + end,
                n,
                [[(ch, dx - start, adv) for ch, dx, adv in part]],
                ink[:, start:end],
                base if base.shape[1] == 1 else base[:, start:end],
                shadow,
                font,
            )
            split = (
                sub,
                raster,
                y,
                bottom,
                margin,
                {"align": "left", "bounds": bounds},
                bounds.copy(),
                False,
            )
            if field_parts:
                fields.append(split)
            else:
                yield split
        if field_parts:
            # Splitting a field is all-or-nothing: keep all prior text when a
            # slice would intersect a neighbouring ink or shadow pixel.
            yield from fields if len(fields) == len(parts) else (match,)

    def _price_or_unit(self, match, value):
        region, raster, y, bottom, margin, _, limits, _ = match
        x, top, right, _, (line,), ink, base, shadow, _ = region
        parts = cut = None
        fixed_unit = False
        price = re.search(self.price_pattern + "$", value)
        units = re.fullmatch(r"([ぁ-ゖァ-ヺー一-鿿]{4,})[ 　]+×", value)
        heading_pair = re.fullmatch(r"([ぁ-ゖァ-ヺー一-鿿]{4,})[ 　]+([一-鿿]{1,5}[A-ZＡ-Ｚ]{2,4}[:：])", value)
        # An empty numeric slot can end in a printed percent sign.
        # Keep that unit in the image when a detached label follows it.
        blank_percent = re.fullmatch(r"(?:([一-鿿])[\u3000 ]+)?([%％])([一-鿿])", value)
        if blank_percent:
            mark, label = blank_percent.start(2), blank_percent.start(3)
            mark_x = x + line[mark][1]
            label_x = line[label][1]
            unit_width = line[mark][2]
            if blank_percent[1]:
                left_end = line[0][2]
                blank_slot = (line[mark][1] - left_end >= unit_width * 2
                              and not ink[:, left_end:line[mark][1]].any())
            else:
                blank_slot = any(
                    abs(q[0][1] - q[4] - (top - margin)) <= 1
                    and unit_width * 2 <= mark_x - q[0][2] <= unit_width * 5
                    and re.fullmatch(r"[一-鿿]", _field_value(q))
                    for q in self.matches
                )
            if (blank_slot and label_x == line[mark][1] + unit_width
                    and not ink[:, label_x-1].any()):
                fixed_unit = True
        if fixed_unit:
            parts = (line[:1], line[label:]) if mark else (line[label:],)
            cut = label
        elif (price and price.start() > 2 and re.search("[ぁ-ゖァ-ヺ一-鿿]", value[:price.start()])
                and (sum(self.price_origins[q] for q in range(_field_origin(region, price.start())-2,
                                                          _field_origin(region, price.start())+3)) >= 3
                     or (value[price.start()-1].isspace() and sum(self.price_edges[q] for q in range(right-2,right+3))>=2)
                     or self.right_aligned_prices(x,y,right)
                     or (re.search(r"[ 　]{3,}$", value[:price.start()])
                         and x+line[price.start()][1] >= raster.shape[1]*3//5))):
            cut = price.start()
            parts = (line[:cut], line[cut:])
        elif (self.standalone_marks and len(line) >= 3 and value.endswith((" \u00d7", "\u3000\u00d7"))
                and any(ch.isalpha() for ch in value[:-1])
                and sum(self.standalone_marks[pos, _mark_shape(region, len(line)-1)]
                        for pos in range(_field_origin(region, len(line)-1)-1,
                                         _field_origin(region, len(line)-1)+2)) >= 3):
            # Binding to the physically repeated mark column excludes it
            # without using identifiers or the text in the item name.
            cut = len(line)-1
            left = line[:cut]
            while left and left[-1][0].isspace():
                left = left[:-1]
            parts = (left,)
        elif (units and sum(q[0][0]==x and abs(q[2]-y)<=36 and q[2]!=y
                            and re.fullmatch(r"[ぁ-ゖァ-ヺー一-鿿]{4,}", _field_value(q)) is not None
                            for q in self.matches)>=3):
            cut = len(value)-1
            parts = (line[:units.end(1)],)
        elif heading_pair:
            cut = heading_pair.start(2)
            hx = x+line[cut][1]
            if x>=raster.shape[1]//2 and any(
                a[2] >= bottom and a[2]-bottom<=6 and x<a[0][0]<hx
                and b[2]==a[2] and hx<b[0][0]<=hx+28
                for a in self.matches for b in self.matches
            ):
                parts = (line[:heading_pair.end(1)], line[cut:])
        return parts, cut, fixed_unit

    def _column_parts(self, match, value):
        region, raster, y, bottom, margin, _, limits, _ = match
        x, top, right, _, (line,), ink, base, shadow, _ = region
        parts = cut = None
        fixed_numbered = False
        buttons = list(re.finditer(r"[\[［](?:[ぁ-ゖァ-ヺ一-鿿A-Z]{1,9}|Page[0-9]{2})[\]］]", value))
        compact_buttons = (
            len(buttons) >= 2 and buttons[0].start() == 0
            and all(re.fullmatch(r"(?:[ \u3000A-Z←→↑↓]|Sh|Ctrl|Alt)*", value[a.end():b.start()])
                    for a, b in zip(buttons, buttons[1:]))
            and re.fullmatch(r"[ \u3000A-Z←→↑↓]*", value[buttons[-1].end():])
        )
        stat_columns = re.fullmatch(
            r"([一-鿿][ \u3000]+[0-9０-９]*?)[ \u3000]+([一-鿿](?:[ \u3000]+[0-9０-９]+[％%]?)?)",
            value,
        ) or re.fullmatch(
            r"([一-鿿]{2,4} [0-9０-９]{1,4})\u3000+([一-鿿]{2,4} [0-9０-９]{1,4})",
            value,
        )
        if stat_columns is None:
            compact = re.fullmatch(
                r"([一-鿿]{2,4} [0-9０-９]{1,4})\u3000+([一-鿿]{2,4}[0-9０-９]{1,4})",
                value,
            )
            if compact:
                start = line[compact.end(1)][1]
                end = line[compact.start(2)][1]
                gap = raster[top:top+16, x+start:x+end]
                background = base if base.shape[1] == 1 else base[:, start:end]
                if end - start >= 6 and not ink[:, start:end].any() and np.array_equal(gap, np.broadcast_to(background, gap.shape)):
                    stat_columns = compact
        tabs = re.fullmatch(r"([一-鿿]{2})[ 　]+([一-鿿]{2})", value)
        keyed_fields = list(re.finditer(r"(?:[A-Z]{2,4}|[一-鿿]{1,4})[：:][^ 　：:]+", value))
        navigation = re.fullmatch(r"([Ａ-Ｚ一-鿿]{2,4})[ 　]+([［\[][^]］]{5,18}[]］])[ 　]+([Ａ-Ｚ一-鿿]{2,4})", value)
        grid_tabs = list(re.finditer(r"[一-鿿]{2}", value))
        quantities = re.fullmatch(r"([一-鿿]{1,4}[ 　]+個)[ 　]{2,}([一-鿿]{1,4}[ 　]+個)", value)
        numbered = re.fullmatch(
            r"((\d{2})[:：][^\u3000]{4,})\u3000+((\d{2})[:：].{4,})", value)
        if numbered:
            start = line[numbered.end(1)][1]
            stop = line[numbered.start(3)][1]
            gap = raster[top:top+16,x+start:x+stop]
            fill = base if base.shape[1]==1 else base[:,start:stop]
            peers = {int(p[1]) for row in self.matches if row[0][0]==x and 0<abs(row[2]-y)<=64
                     if (p:=re.match(r"(\d{2})[:：]",_field_value(row)))}
            next_id = int(numbered[4])
            if (next_id != int(numbered[2])+1 or not
                    (set(range(next_id+1,next_id+4)) <= peers
                     or set(range(next_id-4,next_id-1)) <= peers)
                    or not all(has_japanese_letters(numbered[n]) for n in (1,3))
                    or stop-start < 12 or not np.array_equal(gap,np.broadcast_to(fill,gap.shape))):
                numbered = None
        if (len(keyed_fields) >= 3 and keyed_fields[0].start() == 0
                and keyed_fields[-1].end() == len(line)
                and all(set(value[a.end():b.start()]) <= {"　", " "}
                        and "　" in value[a.end():b.start()]
                        for a, b in zip(keyed_fields, keyed_fields[1:]))):
            parts = tuple(line[q.start():q.end()] for q in keyed_fields)
            cut = keyed_fields[1].start()
        elif navigation:
            parts = tuple(line[navigation.start(i):navigation.end(i)] for i in (1, 2, 3))
            cut = navigation.start(2)
        elif (len(grid_tabs) >= 5 and re.fullmatch(r"[一-鿿]{2}(?:[ 　]+[一-鿿]{2}){4,}", value)
              and max(line[b.start()][1]-line[a.start()][1] for a,b in zip(grid_tabs,grid_tabs[1:]))
                  - min(line[b.start()][1]-line[a.start()][1] for a,b in zip(grid_tabs,grid_tabs[1:])) <= 6):
            parts = tuple(line[q.start():q.end()] for q in grid_tabs)
            cut = grid_tabs[1].start()
        elif quantities and "　" in value:
            parts = (line[:quantities.end(1)], line[quantities.start(2):])
            cut = quantities.start(2)
        elif (tabs and "　" in value and len(self.matches) >= 2
                and x + line[tabs.start(2)][1] < raster.shape[1] // 2
                and any(m[2] >= bottom and m[0][0] > x + line[tabs.start(2)][1]
                        for m in self.matches)):
            parts = (line[:tabs.end(1)], line[tabs.start(2):])
            cut = tabs.start(2)
        elif compact_buttons:
            parts = tuple(line[button.start():button.end()] for button in buttons)
            cut = buttons[1].start()
        elif numbered:
            fixed_numbered = True
            cut = numbered.start(3)
            parts = (line[:numbered.end(1)], line[cut:])
        elif stat_columns and (len(value) <= 16 and "　" in value):
            parts = (line[:stat_columns.end(1)], line[stat_columns.start(2):])
            cut = stat_columns.start(2)
        return parts, cut, fixed_numbered

    def _heading_parts(self, match, value):
        region, raster, y, bottom, margin, _, limits, _ = match
        x, top, right, _, (line,), ink, base, shadow, _ = region
        parts = cut = None
        separator = re.fullmatch(
            r"([A-Z]{2,6}[：:][^：:]*?[ぁ-ゖァ-ヺ一-鿿])[ \u3000]+([A-Z]{2,6}\.)",
            value,
        )
        bracket = re.search(r"【[^【】]{1,8}】$", value)
        heading = re.match(r"【[^【】]{2,24}】(?=[※★●]|[A-Z]{2,4}[：:] *[0-9０-９])", value)
        enum_cut=_enum_transition(value)
        if enum_cut and not (re.search("[ぁ-ゖ]{2}",value[enum_cut.end():])
                             and all(any(q[0][0]==x and q[0][1]-q[4]==yy and _enum_row(_field_value(q))
                                         for q in self.matches)
                                     for yy in (top-margin-16,top-margin-32,top-margin-48))):
            enum_cut=None
        inline_note = re.search(r"[。！？][ 　]*([※†‡])[^。！？※†‡]{2,12}$",value)
        if heading and not re.search(r"[。！？]", heading[0]):
            cut = heading.end()
            parts = (line[:cut], line[cut:])
        elif enum_cut:
            cut=enum_cut.end()
            parts=(line[:cut],line[cut:])
        elif (inline_note and inline_note.start()>=5
              and any(q[0][0]==x and 12<=q[2]-y<=18 and len(_field_value(q))>=6
                      and not _field_value(q).startswith(("※","†","‡","★","●","【")) for q in self.matches)):
            cut=inline_note.start(1)
            left=line[:cut]
            while left and left[-1][0].isspace():
                left=left[:-1]
            parts=(left,line[cut:])
        elif (separator and (separator.start(2)-separator.end(1) >= 3
                          or "　" in value[separator.end(1):separator.start(2)])
                and x + line[separator.start(2)][1] >= 2 * raster.shape[1] // 3):
            cut = separator.start(2)
            parts = (line[:separator.end(1)], line[cut:])
        elif bracket and bracket.start() and (
                # A single ideograph in a compact suffix can repeat
                # because the item names have equal length. Actual
                # blank bearings, not alignment alone, prove a field.
                not (re.fullmatch(r"【[一-鿿]】",bracket[0])
                     and re.fullmatch(r"[一-鿿ぁ-ヺ]",value[bracket.start()-1])
                     and ink[:,:line[bracket.start()][1]].any()
                     and any(abs(other-_field_origin(region,bracket.start()))>=8
                             for other in self.suffix_origins[bracket[0]])
                     and _field_origin(region,bracket.start())-x
                         - int(np.flatnonzero(ink[:,:line[bracket.start()][1]].any(0))[-1]) < 9)
        ) and (
                sum(self.bracket_origins[pos] for pos in range(
                    _field_origin(region, bracket.start()) - 1, _field_origin(region, bracket.start()) + 2)) >= 3
                or (re.search(r"[ 　]{2,}$", value[:bracket.start()])
                    and self.aligned_tag_gap(region, bracket.start(), y))):
            # Standalone sibling cells with the same left-column origin
            # prove this is a table; the real gutter is still required.
            cut = bracket.start()
            left = line[:cut]
            while left and not left[-1][0].strip():
                left = left[:-1]
            parts = (left, line[cut:])
        return parts, cut


def _shortcut_labels(matches):
    """Recognize a complete two-column legend before grouping neighbouring lines."""
    if len(matches) < 4 or len(matches) % 2:
        return
    ordered = sorted(matches, key=lambda m: (m[2], m[0][0]))
    keys, labels = ordered[::2], ordered[1::2]
    if len({_field_value(key) for key in keys}) < 2:
        return
    left, right = keys[0][0][0], labels[0][0][0]
    offsets = []
    for key, label in zip(keys, labels):
        if (key[2:4] != label[2:4] or key[0][0] != left or label[0][0] != right
                or key[0][2] > right or not _KEYCAP.fullmatch(f"[{_field_value(key)}]")):
            return
        prefix = re.match(r"[:：]\s+(?=\S)", _field_value(label))
        if not prefix:
            return
        offsets.append(prefix.end())
    splitter = _FieldSplitter(labels)
    return [part for m, skip in zip(labels, offsets) for part in splitter.split(m, skip)]


def _separate_shortcuts(matches):
    splitter = _FieldSplitter(matches)
    for match in matches:
        yield from splitter.split(match)


def _mixed_picture_lines(a, matcher, occupied, symbol_columns=(), transparency=None):
    """Recover labels beside artwork, with two clean guard rows around the ink."""
    h, w = a.shape
    if h < 14 or w < 12:
        return
    # Logical font rows 0 and 15 are outside the editable strip. A footer
    # can end at the frame edge, or row 0 can belong to the preceding panel.
    padded = np.pad(a, ((1, 1), (0, 0)))
    get_groups = getattr(native_scan.library(), "scan_mixed_groups", None) if a.dtype == np.uint8 else None
    for period in (1, 2, 4, 8, 16, 32, 64):
        if 3 * period > w:
            break
        clean, valid, distinctive = _repeated_rows(a, period)
        if not np.any(valid & distinctive):
            continue
        if period == 1 and isinstance(transparency, int) and not valid.all():
            # Dense strokes can cover most of a scanline. Only bridge holes
            # bounded on all four sides by the declared transparent index.
            fill = clean[:, 0]
            for start, end in _ink_runs(~valid):
                if (start and end < h and end - start <= 2
                        and np.all(fill[start-1:end+1] == transparency)
                        and np.all(a[start:end, [0, -1]] == transparency)):
                    valid[start:end] = True
        different = (a != clean) & valid[:, None]
        valid_count = np.r_[0, valid.cumsum()]
        distinct_count = np.r_[0, distinctive.cumsum()]
        starts = (valid_count[14:] - valid_count[:-14] == 14) & (distinct_count[14:] != distinct_count[:-14])
        native_groups = (
            native_scan.mixed_groups(get_groups, a, different, starts, symbol_columns)
            if get_groups is not None else None
        )
        for y in (native_groups if native_groups is not None else np.flatnonzero(starts).tolist()):
            strip = different[y : y + 14]
            columns = np.flatnonzero(strip.any(0))
            if len(columns) < 3:
                continue

            vertical = None
            if native_groups is None:
                vertical = strip.all(axis=0)
                groups = (
                    (int(group[0]), int(group[-1]) + 1, None, group)
                    for group in np.split(columns, np.flatnonzero(np.diff(columns) > 13) + 1)
                    if len(group) >= 3
                )
            else:
                groups = native_groups[y]
            yield from _mixed_row_fields(
                matcher, occupied, padded, strip, columns, groups, clean, y, vertical, symbol_columns
            )


def _mixed_row_fields(matcher, occupied, padded, strip, columns, groups, clean, y, vertical, symbol_columns):
    w = strip.shape[1]
    guard = strip[0] | strip[-1]
    mask = np.pad(strip, ((1, 1), (0, 0)))
    area = padded[y : y + 16]
    for left, right, native_parts, group in groups:
        if any(
            l <= left and right <= r and t < y + 14 and y < b
            for l, t, r, b in occupied
        ):
            continue
        # A narrow gutter is useful only if the neighbouring ink styles
        # also differ. Try the complete run first to retain colour changes.
        parts = [(left, right)]
        match = None
        if not guard[left:right].any():
            match = matcher.match(
                area, mask, left, right, 15, isolated=True
            )
        if match is None:
            if native_parts is not None:
                parts = native_parts
            else:
                parts = []
                last_colors = set()
                # A separately matched symbol on another row establishes
                # this column. Require a real ink gutter at its right edge.
                icon_cells = [
                    (sx, tx)
                    for sx, tx in symbol_columns
                    if left < tx < right
                    and not strip[:, tx - 1 : tx + 1].any(axis=0).all()
                ]
                cuts = (np.flatnonzero(np.diff(group) > 1) + 1).tolist()
                for start, stop in zip([0, *cuts], [*cuts, len(group)]):
                    l, r = int(group[start]), int(group[stop - 1]) + 1
                    if vertical[l:r].any() or any(
                        sx <= l and r <= tx for sx, tx in icon_cells
                    ):
                        # A cursor outline can share the first ink colour.
                        # Its uninterrupted vertical stroke separates fields.
                        last_colors = set()
                        continue
                    colors = set(area[:, l:r][mask[:, l:r]].tolist())
                    shared = colors & last_colors
                    if (
                        parts
                        and last_colors
                        and (
                            len(shared) > 1
                            or colors <= last_colors
                            or last_colors <= colors
                        )
                    ):
                        parts[-1] = (parts[-1][0], r)
                    else:
                        parts.append((l, r))
                    last_colors = colors
            if parts == [(left, right)]:
                continue
        for l, r in parts:
            if guard[l:r].any():
                continue
            parsed = match or matcher.match(
                area, mask, l, r, 15, isolated=True
            )
            if not parsed:
                continue
            origin, stop, line, ink, shadow, font = parsed
            if sum(ch.isalnum() for ch, _, _ in line) < 2:
                continue
            if any(
                lx < r and l < rx and ty < y + 14 and y < by
                for lx, ty, rx, by in occupied
            ):
                continue
            covered = ink.copy()
            if shadow is not None:
                covered[1:, 1:] |= ink[:-1, :-1]
            # The fullwidth opening/closing punctuation can overhang an
            # icon with its empty advance. Every painted pixel must still
            # belong to the isolated component, including the shadow.
            observed = np.zeros_like(covered)
            observed[:, l - origin : r - origin] = mask[:, l:r]
            if not np.array_equal(observed, covered):
                continue
            # Restore only the matched ink and its verified shadow.
            bg = area[:, origin:stop].copy()
            np.copyto(
                bg[1:15], clean[y : y + 14, origin:stop], where=covered[1:15]
            )
            region = (origin, y, stop, 1, [line], ink, bg, shadow, font)
            prev_marks = columns[columns < l]
            next_marks = columns[columns >= r]
            lo = (
                max(origin, int(prev_marks[-1]) + 1)
                if len(prev_marks)
                else origin
            )
            if len(next_marks):
                fence = int(next_marks[0])
                hi = min(fence, (stop + fence) // 2)
            else:
                hi = w
            for lx, ty, rx, by in occupied:
                if ty < y + 14 and y < by:
                    if rx <= l:
                        lo = max(lo, rx)
                    if lx >= r:
                        hi = min(hi, lx)
            limits = [lo, y, hi, y + 14]
            center = 2 * origin + sum(adv for _, _, adv in line)
            centered = lo > origin and hi < stop and abs(lo + hi - center) <= 2
            bounds = limits.copy()
            if centered:
                bounds[0] = max(lo, center - hi)
                bounds[2] = center - bounds[0]
            occupied.append((max(lo, origin), y, min(stop, hi), y + 14))
            yield (
                region,
                padded,
                y,
                y + 14,
                1,
                {"align": "center" if centered else "left", "bounds": bounds},
                limits,
                True,
            )


def _panel_lines(a, matcher, occupied, column_hints, transparency=None):
    crowded = []
    fields = _picture_fields(
        a, matcher, occupied, column_hints=column_hints, crowded=crowded
    )
    # Phase-two panels require an alternating base at least four columns wide.
    if a.shape[1] >= 6 and np.any(
        (a[:, :-3] == a[:, 2:-1]) & (a[:, 1:-2] == a[:, 3:]) & (a[:, :-3] != a[:, 1:-2])
    ):
        fields.extend(
            _picture_fields(
                a,
                matcher,
                occupied,
                period=2,
                column_hints=column_hints,
                crowded=crowded,
            )
        )
    symbol_columns = set()
    origins = Counter(region[0] for region, *_ in fields)
    row_starts = {}
    for region, *_ in fields:
        x, y = region[:2]
        if origins[x] > 1:
            row_starts[y] = min(x, row_starts.get(y, x))
    for region, placement, limits, unsure in _field_layouts(a, fields, occupied):
        x, y, right, n, (line,), ink, base, shadow, font = region
        if (
            row_starts.get(y, x) < x
            and len(line) > 2
            and "\u25a0" <= line[0][0] <= "\u25ff"  # Geometric Shapes
        ):
            offset = line[1][1]
            if (
                offset == 12
                and not ink[:, offset - 1].any()
                and any(ch.isalnum() for ch, _, _ in line[1:])
            ):
                symbol_columns.add((x, x + offset))
                region = (
                    x + offset,
                    y,
                    right,
                    n,
                    [[(ch, pos - offset, w) for ch, pos, w in line[1:]]],
                    ink[:, offset:],
                    base if base.shape[1] == 1 else base[:, offset:],
                    shadow,
                    font,
                )
                limits = [max(limits[0], x + offset), *limits[1:]]
                placement = {
                    "align": "left",
                    "bounds": [x + offset, y, limits[2], y + 16],
                }
        yield region, a, y, y + 16, 0, placement, limits, unsure
    yield from _mixed_picture_lines(a, matcher, occupied, symbol_columns, transparency)
    # A neighbouring row can occupy the unused ascent or descent of a font
    # cell. Keep its existing rectangle and claim only the free height.
    for region, first, last in crowded:
        x, y, right = region[:3]
        neighbours = [(t, b) for l, t, r, b in occupied if l < right and x < r]
        if any(t < last and first < b for t, b in neighbours):
            continue
        top = max([y] + [b for t, b in neighbours if b <= first])
        bottom = min([y + 16] + [t for t, b in neighbours if last <= t])
        bounds = [x, top, right, bottom]
        occupied.append(tuple(bounds))
        yield (
            region,
            a,
            top,
            bottom,
            0,
            {"align": "left", "bounds": bounds},
            bounds.copy(),
            True,
        )


def _restore_dithered_background(raster, lookup, top, x, covered, base, limits):
    h, w = covered.shape
    clean = raster[top : top + h, x : x + w].copy()
    pattern = np.broadcast_to(base, clean.shape)
    left, end = limits[0], limits[2]
    for sy in np.flatnonzero(covered.any(axis=1)):
        row = raster[top + sy, left:end]
        hidden = np.flatnonzero(covered[sy])
        exposed = np.ones(len(row), dtype=bool)
        local = hidden + x - left
        exposed[local[(local >= 0) & (local < len(row))]] = False
        for color in np.unique(pattern[sy, hidden]):
            donors = np.flatnonzero(exposed & (lookup[row] == color)) + left
            if not len(donors):
                return None
            positions = hidden[pattern[sy, hidden] == color]
            for phase in (0, 1):
                cols = positions[(positions + x) % 2 == phase]
                choices = donors[donors % 2 == phase]
                if not len(choices):
                    choices = donors
                nearest = choices[np.abs(cols[:, None] + x - choices).argmin(axis=1)]
                clean[sy, cols] = raster[top + sy, nearest]
    return clean


def _dithered_panel_lines(a, palette, transparency, matcher, occupied):
    """Try a palette-noise fallback; the glyph and shadow masks must still match exactly."""
    histogram = np.bincount(a.ravel(), minlength=len(palette))
    used = np.flatnonzero(histogram)
    counts = histogram[used]
    rgb = palette[used].astype(np.int16)
    distances = np.abs(rgb[:, None] - rgb[None, :]).max(axis=2)
    lookup = np.arange(len(palette), dtype=np.uint8)
    remaining = {
        i
        for i, index in enumerate(used)
        if index != 0
        and not (isinstance(transparency, int) and index == transparency)
        and not (
            isinstance(transparency, bytes)
            and index < len(transparency)
            and transparency[index] != 255
        )
    }
    while remaining:
        first = remaining.pop()
        group = [first]
        for i in group:
            near = remaining.intersection(np.flatnonzero(distances[i] <= 2))
            remaining.difference_update(near)
            group.extend(near)
        # Don't collapse a gradient by chaining many small differences.
        if len(group) > 1 and np.ptp(rgb[group], axis=0).max() <= 6:
            lookup[used[group]] = used[group[np.argmax(counts[group])]]
    if np.array_equal(lookup[used], used):
        return
    simplified = lookup[a]
    padded = np.pad(a, ((1, 1), (0, 0)))
    for region, _, y, bottom, margin, placement, limits, unsure in _panel_lines(
        simplified, matcher, occupied.copy(), None
    ):
        x, top, right, n, lines, ink, base, shadow, font = region
        raster = padded if margin else a
        original = raster[top : top + 16, x:right]
        covered = ink.copy()
        if shadow is not None:
            shifted = _shift_ink(ink)
            visible = shifted & ~ink
            if visible.any():
                shadow = int(np.bincount(original[visible]).argmax())
            covered |= shifted
        # Keep exposed art untouched; sample only verified background on
        # the same scanline, preferring the same checkerboard phase.
        clean = _restore_dithered_background(
            raster, lookup, top, x, covered, base, limits
        )
        if clean is not None:
            yield (
                (x, top, right, n, lines, ink, clean, shadow, font),
                raster,
                y,
                bottom,
                margin,
                placement,
                limits,
                unsure,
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


def _short_strip_lines(a, matcher, occupied):
    """Allow a standard font cell to extend into the blank margin of a short asset."""
    h, w = a.shape
    if not 12 <= h <= 16 or w < 12:
        return
    colors, counts = np.unique(a, return_counts=True)
    bg = colors[counts.argmax()]
    if counts.max() * 3 < a.size:
        return
    pad = 4
    padded = np.pad(a, ((pad, pad), (0, 0)), constant_values=bg)
    blocked = [(l, t + pad, r, b + pad) for l, t, r, b in occupied]
    # A portrait can share several ink colours with its caption. Split at
    # an actual gutter, and never offer the portrait's pixels for repaint.
    columns = np.flatnonzero((a != bg).any(0))
    gaps = np.flatnonzero(np.diff(columns) > 2)
    icon_end = 0
    if len(gaps):
        edge = int(columns[gaps[0]]) + 1
        if edge <= 16 and any(
            len(np.unique(row[row != bg])) >= 3 for row in a[:, :edge]
        ):
            # A multi-colour leading character can also have a gutter. Give
            # it the same exact font check before treating it as artwork.
            cap = a[:, : int(columns[gaps[0] + 1])]
            yy, xx = np.nonzero(cap != bg)
            cap_line = _single_line(
                cap,
                matcher,
                (int(yy.min()), int(yy.max()), int(xx.min()) - 1, int(xx.max())),
            )
            if not cap_line or not any(ch.isalnum() for ch, _, _ in cap_line[0][4][0]):
                padded[:, :edge] = bg
                blocked.append((0, 0, edge, h + 2 * pad))
                icon_end = edge
    for region, raster, top, bottom, margin, placement, limits, unsure in _panel_lines(
        padded, matcher, blocked, None
    ):
        # Only use virtual space to establish the pen origin. All actual ink
        # and shadow must be present in the original image.
        x, y, right, _, _, ink, _, shadow, _ = region
        pen = y - margin - pad
        yy = np.flatnonzero(ink.any(axis=1)) + pen
        if yy[0] < 0 or yy[-1] + int(shadow is not None) >= h:
            continue
        top = max(0, top - pad)
        bottom = min(h, bottom - pad)
        for box in (placement["bounds"], limits):
            box[1] = max(0, box[1] - pad)
            box[3] = min(h, box[3] - pad)
        occupied.append((x, top, right, bottom))
        yield region, raster, top, bottom, margin + pad, placement, limits, unsure
    if icon_end and not occupied:
        # A final shadow pixel may fall below the physical canvas. The
        # whole-line decoder checks every visible pixel against that edge.
        strip = padded[pad : pad + h]
        yy, xx = np.nonzero(strip != bg)
        found = _single_line(
            strip,
            matcher,
            (int(yy.min()), int(yy.max()), int(xx.min()) - 1, int(xx.max())),
        )
        if found:
            region, raster, top, bottom, margin = found
            x, _, right, _, (line,), _, _, _, _ = region
            if x >= icon_end and sum(ch.isalnum() for ch, _, _ in line) >= 2:
                bounds = [x, top, right, bottom]
                occupied.append(tuple(bounds))
                yield (
                    region,
                    raster,
                    top,
                    bottom,
                    margin,
                    {"align": "left", "bounds": bounds},
                    bounds.copy(),
                    False,
                )
    if not occupied:
        yield from _flat_strip_lines(a, padded, pad, matcher, occupied, colors, bg, icon_end)


def _flat_strip_lines(a, padded, pad, matcher, occupied, colors, bg, icon_end):
    h, w = a.shape
    # On a tight flat label the widest "background" column may be inside a
    # glyph. Use the strip's actual background index and the physical edges.
    strip = padded[pad : pad + h]
    different = strip != bg
    yy, xx = np.nonzero(different)
    if not len(xx):
        return
    first, end = int(xx.min()), int(xx.max()) + 1
    raster = np.pad(strip, ((15, 15), (0, 0)), constant_values=bg)
    for origin in range(int(yy.max()) - 15, int(yy.min()) + 1):
        top = 15 + origin
        area = raster[top : top + 16]
        found = matcher.match(
            area, area != bg, first, end, h - origin
        )
        if not found:
            continue
        x, stop, line, ink, shadow, profile = found
        if x < icon_end or not any(c.isalnum() for c, _, _ in line):
            continue
        width = sum(advance for _, _, advance in line)
        if x + width > w or (len(line) == 1 and width < 12 and w != width):
            continue
        # Keep the full clean right margin available for translation.
        ink = np.pad(ink, ((0, 0), (0, w - stop)))
        base = np.full((16, 1), bg, dtype=a.dtype)
        region = (x, top, w, 1, [line], ink, base, shadow, profile)
        y, bottom = max(0, origin), min(h, origin + 16)
        bounds = [x, y, w, bottom]
        centered = x > icon_end and abs(2 * x + width - w - icon_end) <= 1
        place = [icon_end if centered else x, y, w, bottom]
        occupied.append(tuple(bounds))
        yield (
            region,
            raster,
            y,
            bottom,
            15,
            {"align": "center" if centered else "left", "bounds": place},
            [icon_end, y, w, bottom],
            False,
        )
        return

    # Some labels use separate font/spacing runs, or have a hand-edited
    # shadow. Separate the two layers and require a complete exact ink parse.
    for shade in (*colors[colors != bg], None):
        ink = different if shade is None else different & (strip != shade)
        shadow = np.zeros_like(ink) if shade is None else strip == shade
        offset = _shift_ink(ink)
        expected = offset & ~ink
        if shade is not None:
            if (
                not shadow.any()
                or np.count_nonzero(shadow ^ expected) * 5 > shadow.sum()
            ):
                continue
            nearby = np.pad(ink | expected, 2)
            near_ink = np.logical_or.reduce(
                [nearby[dy : dy + h, dx : dx + w] for dy in range(5) for dx in range(5)]
            )
            if (shadow & ~near_ink).any():
                continue
        start = icon_end
        # A solid leading diamond may have its bottom tip clipped. Reserve
        # its entire glyph cell, including its shadow, for the original art.
        if not start and w >= 24:
            col = ink[:, :12]
            yy, xx = np.nonzero(col)
            if len(xx):
                radius = (xx.max() - xx.min()) // 2
                cy, cx = yy.min() + radius, xx.min() + radius
                ys, xs = np.indices(col.shape)
                diamond = abs(ys - cy) + abs(xs - cx) <= radius
                if (
                    radius >= 3
                    and np.array_equal(col[: cy + radius], diamond[: cy + radius])
                    and not (col & ~diamond).any()
                ):
                    start = 12
        yy = np.flatnonzero(different[:, start:].any(1))
        if not len(yy):
            continue
        for origin in range(int(yy[-1]) - 15, int(yy[0]) + 1):
            top = origin + 15
            area = raster[top : top + 16, start:]
            mask = (area != bg) & (area != shade)
            if not mask.any():
                continue
            parsed = _spaced_line(mask, matcher.bearings.strokes)
            if not parsed:
                continue
            dx, line = parsed
            x = start + dx
            if (area[:, :dx] != bg).any():
                continue
            y, bottom = max(0, origin), min(h, origin + 16)
            base = np.full((16, 1), bg, dtype=a.dtype)
            region = (
                x,
                top,
                w,
                1,
                [line],
                mask[:, dx:],
                base,
                None if shade is None else int(shade),
                "spaced",
            )
            bounds = [x, y, w, bottom]
            occupied.append(tuple(bounds))
            yield (
                region,
                raster,
                y,
                bottom,
                15,
                {"align": "left", "bounds": bounds},
                [start, y, w, bottom],
                False,
            )
            return


def _segmented_strip_lines(a, bearings, occupied):
    """Separate exact glyph runs from artwork sharing a short panel's baseline."""
    h, w = a.shape
    if not 12 <= h <= 32 or w < 6:
        return
    colors, counts = np.unique(a, return_counts=True)
    bg = colors[counts.argmax()]
    # Uniform frame rows and columns enclose the text on some help bars.
    active = (a != a[:, :1]).any(1)
    ys = np.flatnonzero(active)
    if not len(ys):
        return
    raster = np.pad(a, ((15, 15), (0, 0)), constant_values=bg)
    for band in np.split(ys, np.flatnonzero(np.diff(ys) > 1) + 1):
        if not 8 <= len(band) <= 16:
            continue
        y0, y1 = int(band[0]), int(band[-1]) + 1
        strip = a[y0:y1]
        left, right = 0, w
        while (
            left < right
            and (strip[:, left] == strip[0, left]).all()
            and strip[0, left] != bg
        ):
            left += 1
        while (
            right > left
            and (strip[:, right - 1] == strip[0, right - 1]).all()
            and strip[0, right - 1] != bg
        ):
            right -= 1
        if any(
            l <= left and r >= right and t <= y0 and b >= y1 for l, t, r, b in occupied
        ):
            continue
        strip = strip[:, left:right]
        different = strip != bg
        if not different.any():
            continue
        shade = int(np.bincount(strip[different]).argmax())
        # On solid panels the ink can outnumber its shadow. Prefer the
        # palette entry whose complete mask equals the down-right cast.
        colors = np.unique(strip[different])
        for color in colors[colors != shade] if len(colors) == 2 else ():
            candidate_ink = different & (strip != color)
            cast = _shift_ink(candidate_ink)
            if np.array_equal(cast & ~candidate_ink, strip == color):
                shade = int(color)
                break
        strokes = different & (strip != shade)
        shift = _shift_ink(strokes)
        shadow_errors = ((shift & ~strokes) != (strip == shade)).sum(0)
        for origin in range(y1 - 16, y0 + 1):
            ink, free, overprints, verified_shadow = _strip_columns(
                strokes, shadow_errors, strip, shade, origin, left, y0, bearings, occupied
            )
            found = []
            for chunk in np.split(free, np.flatnonzero(np.diff(free) > 1) + 1):
                if not len(chunk) or (len(chunk) < 12 and not overprints):
                    continue
                lo, hi = int(chunk[0]), int(chunk[-1]) + 1
                mask = ink[:, lo:hi]
                if not mask.any():
                    continue
                parsed = _spaced_line(mask, bearings.strokes, overprints, lo)
                if not parsed:
                    # An arrowhead can itself contain exact punctuation strokes.
                    # Keep the adjacent ink island with its rejected diagram.
                    painted = np.flatnonzero(mask.any(0))
                    gaps = np.flatnonzero(np.diff(painted) > 1)
                    if not len(gaps):
                        continue
                    before = int(painted[gaps[0]] + 2)
                    after = int(painted[gaps[-1] + 1])
                    candidates = []
                    if lo and painted[0] <= 1:
                        candidates.append((lo + before, hi))
                    if hi < right - left and painted[-1] >= hi - lo - 2:
                        candidates.append((lo, lo + after))
                    if len(candidates) == 2:
                        candidates.append((lo + before, lo + after))
                    for alt_lo, alt_hi in candidates:
                        mask = ink[:, alt_lo:alt_hi]
                        if mask.any():
                            parsed = _spaced_line(
                                mask, bearings.strokes, overprints, alt_lo
                            )
                            if parsed:
                                lo, hi = alt_lo, alt_hi
                                break
                    if not parsed:
                        continue
                dx, line = parsed
                start = left + lo + dx
                end = left + hi
                cut = slice(lo + dx, hi)
                visible_shadow = strip[:, cut] == shade
                expected_shadow = (shift & ~strokes)[:, cut]
                if not visible_shadow.any() or (
                    np.count_nonzero(
                        (visible_shadow ^ expected_shadow) & ~verified_shadow[cut]
                    )
                    * 5
                    > visible_shadow.sum()
                ):
                    continue
                # Include only scanlines from this band or its clean margin.
                y, bottom = max(origin, 0), min(origin + 16, h)
                above = np.flatnonzero((a[y:y0, start:end] != bg).any(1))
                below = np.flatnonzero((a[y1:bottom, start:end] != bg).any(1))
                if len(above):
                    y += int(above[-1]) + 1
                if len(below):
                    bottom = y1 + int(below[0])
                bounds = [start, y, end, bottom]
                base = np.full((16, 1), bg, dtype=a.dtype)
                region = (
                    start,
                    origin + 15,
                    end,
                    1,
                    [line],
                    mask[:, dx:],
                    base,
                    shade,
                    "spaced",
                )
                found.append(
                    (
                        region,
                        raster,
                        y,
                        bottom,
                        15,
                        {"align": "left", "bounds": bounds},
                        bounds.copy(),
                        False,
                    )
                )
            if found:
                occupied.extend((m[0][0], m[2], m[0][2], m[3]) for m in found)
                yield from found
                break


def _strip_columns(strokes, shadow_errors, strip, shade, origin, left, y0, bearings, occupied):
    y1 = y0 + len(strip)
    right = left + strip.shape[1]
    ink = np.zeros((16, right - left), dtype=bool)
    ink[y0 - origin : y1 - origin] = strokes
    columns = ink.any(0)
    packed = np.packbits(ink.T, axis=1).tobytes()
    known = np.zeros_like(columns)
    blocked = shadow_errors > 0
    for x in np.flatnonzero(columns).tolist():
        for stop in range(x + 1, min(x + 16, len(columns)) + 1):
            if packed[2 * x : 2 * stop] in bearings.strokes:
                known[x:stop] = True
                # Permit one edited shadow pixel inside a verified wide
                # glyph. Thin pieces of a key diagram cannot vouch for it.
                if stop - x >= 6 and shadow_errors[x:stop].sum() == 1:
                    blocked[x:stop] = False
    overprints = defaultdict(set)
    verified_shadow = np.zeros_like(blocked)
    if np.any(columns & (~known | blocked)):
        actual_shadow = np.zeros_like(ink)
        actual_shadow[y0 - origin : y1 - origin] = strip == shade
        shadow_bits = np.packbits(actual_shadow.T, axis=1).tobytes()
        for x in np.flatnonzero(columns).tolist():
            for stop in range(x + 1, min(x + 16, len(columns)) + 1):
                shape = packed[2 * x : 2 * stop]
                if (
                    shape in bearings.strokes
                    and not blocked[x : stop + 1].any()
                ):
                    continue
                for required, glyph in bearings.overprints.get(shape, ()):
                    right_edge = x + len(required) // 2
                    if shadow_bits[2 * x : 2 * right_edge] != required:
                        continue
                    if columns[stop:right_edge].any():
                        continue
                    # Verify the unpainted remainder of the glyph cell too.
                    cell_end = min(len(columns), x - glyph[1] + glyph[2])
                    following = np.flatnonzero(columns[right_edge:cell_end])
                    gap_end = (
                        right_edge + int(following[0])
                        if len(following)
                        else cell_end
                    )
                    if actual_shadow[:, right_edge:gap_end].any():
                        continue
                    verified_shadow[x:right_edge] = True
                    overprints[x, stop].add(glyph)
                    known[x:stop] = True
                    blocked[x:right_edge] = False
    # Keep an entire connected silhouette when any part is unexplained.
    painted = np.flatnonzero(columns)
    for chunk in np.split(painted, np.flatnonzero(np.diff(painted) > 1) + 1):
        if len(chunk) and not known[chunk].all():
            blocked[chunk] = True
    # Also reserve its cast shadow before finding editable runs.
    blocked[1:] |= (blocked & columns)[:-1].copy()
    for l, t, r, b in occupied:
        if t < y1 and y0 < b:
            blocked[max(0, l - left) : max(0, r - left)] = True
    free = np.flatnonzero(~blocked)
    return ink, free, overprints, verified_shadow


def _single_picture_line(a, matcher):
    band = _single_picture_band(a)
    if band is None:
        return None
    h = a.shape[0]
    direct = _single_line(a, matcher, band)
    if direct:
        return direct
    # For a repeating texture require two aligned background samples, one on
    # each side of all the lettering. Work on their exact colour differences.
    first, last, left, right = band
    if first < 16 or last >= h - 16:
        return None
    above, middle, below = a[:-32], a[16:-16], a[32:]
    agree = above == below
    residual = np.where(agree & (middle == above), 0, middle.astype(np.int32) + 1)
    found = _single_line(
        residual, matcher, (first - 16, last - 16, left, right)
    )
    if not found:
        return None
    (x, top, right, n, lines, ink, base, shadow, profile), _, y, bottom, margin = found
    if base.any() or top - margin != y or bottom - y != 16:
        return None
    bad = np.flatnonzero(~agree[y:bottom, x:right].all(axis=0))
    width = int(bad[0]) if len(bad) else right - x
    if width < sum(advance for _, _, advance in lines[0]) or ink[:, width:].any():
        return None
    clean = above[y:bottom, x : x + width]
    region = (
        x,
        y + 16,
        x + width,
        n,
        lines,
        ink[:, :width],
        clean,
        None if shadow is None else shadow - 1,
        profile,
    )
    return region, a, y + 16, bottom + 16, 0


def _close_candidates(a, colors):
    h, w = a.shape
    rows = h - 11
    if rows <= 0:
        return
    for fg in colors:
        pixels = a == fg
        if not pixels.any():
            continue
        # A glyph can start at y=-2: only its blank font ascent is virtual.
        padded = np.pad(pixels, ((2, 3), (0, 0)))
        sums = np.pad(padded.cumsum(0, dtype=np.int32), ((1, 0), (0, 0)))
        # Batch exactly the same four-column gate before entering the Python
        # loop. On full-screen illustrations most rows cannot host a run.
        clear_rows = ~(padded[1:1 + rows] | padded[14:14 + rows])
        eligible = (sums[14:14 + rows] != sums[2:2 + rows]) & clear_rows
        for top in np.flatnonzero(np.count_nonzero(eligible, axis=1) >= 4):
            y = int(top) - 2
            clear = clear_rows[top]
            cols = np.flatnonzero(eligible[top])
            breaks = np.diff(cols) > 13
            obstacles = np.flatnonzero(~clear)
            if len(obstacles):
                breaks |= np.diff(np.searchsorted(obstacles, cols)) != 0
            for group in np.split(cols, np.flatnonzero(breaks) + 1):
                if len(group) < 4:
                    continue
                x, end = int(group[0]), min(w, int(group[-1]) + 2)
                # Use only the verified paint area. The unused rows of the
                # source cell may belong to another line, frame or portrait.
                mask = np.zeros((16, end - x), bool)
                mask[2:14] = pixels[top:top+12, x:end]
                sy = np.flatnonzero(mask.any(1))
                if len(sy) < 4:
                    continue
                t = y + int(sy[0])
                b = min(h, y + int(sy[-1]) + 2)
                cast = _cast_shadow(mask)
                visible = slice(t-y, b-y)
                obs = a[t:b, x:end]
                shade_pixels = obs[cast[visible]]
                if not len(shade_pixels) or not np.all(shade_pixels == shade_pixels[0]):
                    continue
                shade = int(shade_pixels[0])
                ground = obs[~(mask | cast)[visible]]
                if not len(ground) or not np.all(ground == ground[0]) or ground[0] in (fg, shade) or fg == shade:
                    continue
                yield fg, top, x, end, t, b, shade, int(ground[0])


def _shadow_ink_colors(a):
    """Measure down-right colour transitions once for both stroke readers."""
    first, second = a[:-1, :-1], a[1:, 1:]
    changed = first != second
    pairs = first[changed].astype(np.uint16) * 256 + second[changed]
    if not len(pairs):
        return (), (), None
    counts = np.bincount(pairs, minlength=65536).reshape(256, 256)
    top_shade = counts.max(1)
    # A small label may lose the global frequency vote to a large drawing.
    # A consistent down-right destination still identifies its ink locally.
    ranked = np.argsort(top_shade)[::-1]
    predictable = 4 * top_shade >= 3 * counts.sum(1)
    colors = np.array([fg for fg in dict.fromkeys([*ranked[:12], *ranked[predictable[ranked]]])
                       if top_shade[fg] >= 4], dtype=np.uint8)
    return colors, np.flatnonzero(top_shade >= 8), counts


def _shared_shadow_inks(counts, palette, colors):
    """Group tones only when every exposed stroke casts the same shadow."""
    targets = counts.argmax(1)
    shades, votes = np.unique(targets[colors], return_counts=True)
    for shade in shades[votes >= 2]:
        pens = np.flatnonzero((targets == shade) & (counts[:, shade] > 0))
        # Keep independently coloured words apart. Within a ramp, the
        # variation must be small relative to its contrast with the cast.
        rgb = palette[pens].astype(np.int16)
        contrast = np.abs(rgb - palette[shade]).max(1).min()
        if 4 * np.ptp(rgb, axis=0).max() >= contrast:
            continue
        destinations = counts[pens].any(0)
        destinations[pens] = destinations[shade] = False
        if not destinations.any():
            yield int(shade), pens


def _close_set_lines(a, bearings, occupied, matches, colors, *, source=None):
    """Find full standard strokes where neighbouring rows occupy the cell margins."""
    h, w = a.shape
    raster = np.pad(a if source is None else source, ((2, 2), (0, 0)), mode="edge")
    claimed = list(occupied)
    dll = native_scan.library() if a.dtype == np.uint8 else None
    candidates = (native_scan.rows(dll.scan_close, 8, a, colors.ctypes.data, len(colors))
                  if dll else _close_candidates(a, colors))
    for fg, top, x, end, t, b, shade, bg in candidates:
        y = top - 2
        mask = np.zeros((16, end-x), bool)
        mask[2:14] = a[top:top+12, x:end] == fg
        if any(l < end and x < r and ty < b and t < by for l, ty, r, by in claimed):
            continue
        overlaps = [i for i, m in enumerate(matches)
                    if m[0][0] < end and x < m[0][2] and m[2] < b and t < m[3]]
        if any(matches[i][0][0] <= x and end <= matches[i][0][2]
               and matches[i][2] <= t and b <= matches[i][3] for i in overlaps):
            continue
        parsed = bearings.tracked_line(mask)
        if not parsed and not overlaps:
            # The entire foreground, cast and ground agree, and no
            # existing run occupies these tightly tracked cells.
            parsed = _spaced_line(mask, bearings.strokes, compact=True)
        if not parsed:
            continue
        # Prefer a full run over a suffix on the same baseline. An
        # independently decoded column, shortcut, or neighbouring row
        # must not lose any ink. Only replace strict ink subsets.
        replace = []
        trim = {}
        for i in overlaps:
            prior, _, old_top, old_bottom, margin, *_ = matches[i]
            yy, xx = np.nonzero(prior[5])
            yy += prior[1] - margin - y
            xx += prior[0] - x
            if yy.size and y + yy.min() >= b:
                trim[i] = (b, old_bottom)
                continue
            if yy.size and y + yy.max() + 1 + int(prior[7] is not None) <= t:
                trim[i] = (old_top, t)
                continue
            if (not len(xx) or len(xx) >= mask.sum() or yy.min() < 0 or yy.max() >= 16
                    or xx.min() < 0 or xx.max() >= end-x or not mask[yy, xx].all()
                    or abs(prior[1] - margin - y) > 2):
                break
            replace.append(i)
        else:
            for i, (new_top, new_bottom) in trim.items():
                prior, image, _, _, margin, placement, limits, unsure = matches[i]
                limits = [limits[0], new_top, limits[2], new_bottom]
                left, _, right, _ = placement["bounds"]
                placement = dict(placement, bounds=[left, new_top, right, new_bottom])
                matches[i] = prior, image, new_top, new_bottom, margin, placement, limits, unsure
            for i in reversed(replace):
                del matches[i]
            overlaps = []
        if overlaps:
            continue
        origin, line = parsed
        x += origin
        base = np.full((16, 1), bg, dtype=a.dtype)
        bounds = [x, t, end, b]
        region = (x, top, end, 1, [line], mask[:, origin:], base, shade, "tracked")
        matches.append((region, raster, t, b, 2,
                        {"align": "left", "bounds": bounds}, bounds.copy(), True))
        claimed.append(bounds)
    # Reserve the usable ascent and descent for taller translated glyphs.
    # A frame or another row ends the available space.
    edges = [(m[0][0], m[2], m[0][2], m[3]) for m in matches]
    for i, (reg, image, t, b, margin, placement, limits, unsure) in enumerate(matches):
        if image is not raster:
            continue
        x, top, right = reg[:3]
        neighbours = [(t0, b0) for j, (l, t0, r, b0) in enumerate(edges)
                      if i != j and x < r and l < right]
        neighbours.extend((t0, b0) for l, t0, r, b0 in occupied if x < r and l < right)
        lo = max([0, top-margin] + [(end+t)//2 for _, end in neighbours if end <= t])
        hi = min([h, top-margin+16] + [(start+b)//2 for start, _ in neighbours if b <= start])
        bg = reg[6][0, 0]
        while t > lo and (a[t-1, x:right] == bg).all():
            t -= 1
        while b < hi and (a[b, x:right] == bg).all():
            b += 1
        bounds = [x, t, right, b]
        matches[i] = reg, raster, t, b, margin, dict(placement, bounds=bounds), bounds.copy(), unsure


def _anchor_candidates(a, colors, bearings):
    h, w = a.shape
    for fg in colors:
        pixels = np.pad(a == fg, ((4, 4), (0, 0)))
        count = len(pixels) - 11
        keys = np.ones((count, w + 1), dtype="<u2")
        for dy in range(12):
            keys[:, :w] += pixels[dy:dy + count].astype(np.uint16) << dy
        keys[:, -1] = 4098
        anchors = defaultdict(set)
        for end, width in bearings.anchors.iter(keys.tobytes().decode("utf-16-le")):
            row, end = divmod(end, w + 1)
            anchors[row].add((end + 1 - width, end + 1))
        for row, hits in anchors.items():
            if len(hits) < 2:
                continue
            band = np.zeros((16, w), bool)
            band[2:14] = pixels[row:row+12]
            cols = np.flatnonzero(band.any(0)).tolist()
            packed = np.packbits(band.T, axis=1).tobytes()
            # Longest continuously explained span starting at each ink column.
            # Decorations end a path even when their colour equals the letters'.
            paths = {}
            strokes = bearings.compact_strokes
            for left in reversed(cols):
                best = (left, 0)
                for end in range(left + 1, min(w, left + 16) + 1):
                    if packed[2*left:2*end] not in strokes:
                        continue
                    i = bisect_left(cols, end)
                    right, anchors_after = (paths.get(cols[i], (end, 0))
                                            if i < len(cols) and cols[i] - end <= 8 else (end, 0))
                    if not anchors_after and right == (cols[i] if i < len(cols) else -1):
                        right = end
                    best = max(best, (right, anchors_after + int((left, end) in hits)))
                paths[left] = best
            for left in cols:
                end, strength = paths[left]
                if strength >= 2:
                    yield fg, row, left, end


@lru_cache(maxsize=8192)
def _has_anchor_japanese(definitions):
    return any("ぁ" <= ch <= "ヺ" or "一" <= ch <= "鿿" or "ｦ" <= ch <= "ﾟ"
               for ch, *_ in definitions)


def _anchored_lines(a, bearings, occupied, matches, colors, *, allow_plain=False):
    """Locate standard strokes first; verify each proposed run against its own background."""
    h, w = a.shape
    raster = np.pad(a, ((6, 6), (0, 0)), mode="edge")
    candidates = []
    dll = native_scan.library() if a.dtype == np.uint8 else None
    qualified = dll is not None and hasattr(dll, "scan_qualified_anchors")
    if qualified:
        candidates_by_row = native_scan.qualified_anchors(a, colors, bearings)
    else:
        candidates_by_row = native_scan.anchor_rows(a, colors, bearings) if dll else _anchor_candidates(a, colors, bearings)
    scan_strokes = getattr(dll, "scan_stroke_row", None)
    for fg, grouped in groupby(candidates_by_row, key=lambda r: r[0]):
        pixels = np.pad(a == fg, ((4, 4), (0, 0)))
        for row, runs in groupby(grouped, key=lambda r: r[1]):
            band = np.zeros((16, w), bool)
            band[2:14] = pixels[row:row+12]
            if not qualified:
                packed = np.packbits(band.T, axis=1).tobytes()
                columns = np.frombuffer(packed, dtype=">u2").astype(np.uint32)
                row_strokes = defaultdict(list)
                japanese = set()
                if scan_strokes is not None:
                    rows = native_scan.result_rows(scan_strokes, 3, band.ctypes.data, w, bearings.native_trie)
                    definitions_by_index = bearings.native_stroke_defs
                    for left, end, key in rows:
                        exact, definitions = definitions_by_index[key]
                        row_strokes[left].append((end, exact, definitions))
                        if _has_anchor_japanese(definitions):
                            japanese.add(left)
                else:
                    row_bits = (columns + 0x10000).astype(">u4").tobytes().decode("utf-32-be")
                    for end, (width, exact, definitions, has_japanese) in bearings.compact_stroke_index.iter(row_bits):
                        left = end + 1 - width
                        row_strokes[left].append((end + 1, exact, definitions))
                        if has_japanese:
                            japanese.add(left)
                if not japanese:
                    continue
                japanese = sorted(japanese)
                native_row = native_scan.spaced_row(w, row_strokes)
                if native_row is not None:
                    ink_columns = np.flatnonzero(columns).astype(np.int32)
            stop = previous_end = -1
            for run in runs:
                left, end = run[2:4]
                if left < stop:
                    continue
                if qualified:
                    x, path = run[4:]
                    right = min(w, end + 1)
                    parsed = _tracked_path_layout(path, right - x)
                    ink = None
                else:
                    # Include the last shadow and any positive first-cell bearing.
                    x = max(0, left - 2)
                    while x < left and band[:, x:left].any():
                        x += 1
                    # This recovery path accepts only a run containing Japanese.
                    # If no exact glyph can provide one, its layout cannot pass.
                    first_japanese = bisect_left(japanese, x)
                    if first_japanese == len(japanese) or japanese[first_japanese] >= end:
                        continue
                    right = min(w, end + 1)
                    prepared = ink = None
                    if native_row is not None:
                        lo = bisect_left(ink_columns, x)
                        hi = bisect_left(ink_columns, end, lo)
                        prepared = ink_columns[lo:hi], packed, right - x
                    else:
                        ink = band[:, x:right].copy()
                        if right > end:
                            ink[:, -1] = False
                    if end != previous_end:
                        native_suffixes, compact_suffixes = {}, {}
                        previous_end = end
                    parsed = _spaced_line(ink, bearings.strokes, compact=True,
                                          origin_x=x, suffixes=native_suffixes, row_strokes=row_strokes,
                                          native_row=native_row, prepared=prepared)
                    if not parsed:
                        parsed = _spaced_line(ink, bearings.compact_strokes, native=bearings.strokes, compact=True,
                                              origin_x=x, suffixes=compact_suffixes, row_strokes=row_strokes,
                                              native_row=native_row, prepared=prepared)
                if not parsed:
                    continue
                origin, line = parsed
                x += origin
                if ink is None:
                    ink = band[:, x:right].copy()
                    if right > end:
                        ink[:, -1] = False
                else:
                    ink = ink[:, origin:]
                if not re.search("[ぁ-ヺ一-鿿ｦ-ﾟ]", "".join(c for c, _, _ in line)):
                    continue
                evidence = _anchor_background(raster, row, x, right, ink, line, fg, occupied)
                if evidence is None and allow_plain and not matches and not occupied:
                    evidence = _plain_anchor(a, row-4, x, right, ink, line, fg, bearings)
                if evidence is None:
                    continue
                base, shade, t, b = evidence
                # Don't retry the same verified stroke with shifted cell cuts.
                stop = end
                # A long sprite stroke can be split into several matching
                # glyphs (e.g. 一). Require the stroke to cross a cell boundary
                # and dominate the ink rather than discarding short text.
                if len(line) > 1:
                    row_ink = ink.sum(axis=1)
                    densest = int(row_ink.argmax())
                    if 5 * row_ink[densest] >= 4 * row_ink.sum():
                        edges = np.flatnonzero(np.diff(ink[densest], prepend=False, append=False))
                        typical_advance = np.median([advance for ch, _, advance in line if not ch.isspace()])
                        if any(
                            end - start >= 1.5 * typical_advance
                            and any(start < cell < end for _, cell, _ in line[1:])
                            for start, end in zip(edges[::2], edges[1::2])
                        ):
                            continue
                bounds = [x, t, right, b]
                region = (x, row, right, 1, [line], ink, base, shade, "anchored")
                candidates.append((region, raster, t, b, 6, {"align": "left", "bounds": bounds},
                                   bounds.copy(), True))
    _merge_anchored_lines(matches, candidates, raster)


def _plain_anchor(a, y, x, right, ink, line, fg, bearings):
    """Prove an isolated word. Keep punctuated/segmented rows for the line reader."""
    if (y < 0 or y+12 > len(a) or x < 6 or right+6 > a.shape[1] or ink[13].any()
            or not all(ch.isalnum() for ch, _, _ in line)
            or sum(has_japanese_letters(ch) for ch, _, _ in line) < 2):
        return
    band = a[y:y+12, x-6:right+6]
    bg = band[-1, 0]
    if (bg == fg or (y and np.any(a[y-1, x:right] == fg))
            or not np.array_equal(band != bg, np.pad(ink[2:14], ((0, 0), (6, 6))))
            or not bearings._decode_tracked(ink, "strokes")):
        return
    return np.full((16, 1), bg, a.dtype), None, y, y+12


def _anchor_background(raster, row, x, right, ink, line, fg, occupied):
    h = len(raster) - 12
    # The 12-row signature has two blank ascent rows in the font cell.
    y = row - 6
    tile = raster[row:row+16, x:right]
    cast = _cast_shadow(ink)
    free = ~(ink | cast)
    base = np.zeros((16, 1), np.uint8)
    for sy in range(16):
        exposed = tile[sy, free[sy]]
        if len(exposed):
            base[sy] = np.bincount(exposed).argmax()
        elif sy:
            base[sy] = base[sy-1]
    foreign = free & (tile != base)
    first, last = np.flatnonzero(ink.any(1))[[0, -1]]
    # Existing art outside the editable ascent/descent is excluded.
    lo, hi = max(0, -y), min(16, h-y)
    top = max(lo, max(np.flatnonzero(foreign[:first].any(1)), default=lo-1)+1)
    bottom = min(hi, last+1+next(iter(np.flatnonzero(foreign[last+1:].any(1))), 15-last))
    if bottom <= top:
        return None
    visible = slice(top, bottom)
    # A border can touch a glyph's blank bearing. Preserve these
    # pixels in the clean plate. Only accept a contiguous text
    # field; an unexplained object in its middle divides the field.
    actual_cast = cast & (tile != base)
    frequencies = np.bincount(tile[visible][actual_cast[visible]])
    if not len(frequencies):
        return None
    shade = int(frequencies.argmax())
    # Glyph sprites can carry their own shadow instead of a
    # translation of the final, tightly spaced ink. Trace its
    # actual palette layer from the verified cast inside the
    # glyphs. Isolated marks and strokes of other colours stay
    # outside the stencil.
    footprint = ink | (actual_cast & (tile == shade))
    sprite_shadow = np.zeros_like(ink)
    extra = foreign & (tile == shade)
    extra[:first] = False
    extra[last+2:] = False
    if extra.any():
        for ch, start, advance in line:
            cell = slice(max(0, start-1), start+advance+1)
            allowed = extra[:, cell]
            if not allowed.any():
                continue
            seed = footprint[:, cell]
            while True:
                pad = np.zeros((seed.shape[0] + 2, seed.shape[1] + 2), bool)
                pad[1:-1, 1:-1] = seed
                adjacent = (pad[:-2, 1:-1] | pad[2:, 1:-1] |
                            pad[1:-1, :-2] | pad[1:-1, 2:] |
                            pad[:-2, :-2] | pad[:-2, 2:] |
                            pad[2:, :-2] | pad[2:, 2:])
                grown = seed | (adjacent & allowed)
                if np.array_equal(grown, seed):
                    break
                seed = grown
            sprite_shadow[:, cell] |= allowed & seed
    other = np.flatnonzero((foreign & ~sprite_shadow)[first:last+1].any(0))
    if len(other) and np.any((other >= line[0][2]) &
                             (other < line[-1][1])):
        return None
    if shade == fg or (not len(other) and np.count_nonzero(frequencies) > 1):
        return None
    if len(other):
        base = np.where(ink | ((cast | sprite_shadow) & (tile == shade)), base, tile)
    t, b = y + int(top), y + int(bottom)
    if any(l < right and x < r and ty < b and t < by for l, ty, r, by in occupied):
        return None
    return base, shade, t, b


def _merge_anchored_lines(matches, candidates, raster):
    for item in sorted(candidates, key=lambda m: -int(m[0][5].sum())):
        region, _, t, b, margin, *_ = item
        x, top, right, _, _, ink, *_ = region
        replace = []
        trim = {}
        ink_top, ink_bottom = np.flatnonzero(ink.any(1))[[0, -1]] + top - margin
        for i, (prior, _, pt, pb, pm, *_) in enumerate(matches):
            if prior[2] <= x or right <= prior[0] or pb <= t or b <= pt:
                continue
            yy, xx = np.nonzero(prior[5])
            if not len(yy):
                continue
            pt_ink = prior[1] - pm + int(yy.min())
            pb_ink = prior[1] - pm + int(yy.max()) + 1 + int(prior[7] is not None)
            if pb_ink <= ink_top:
                t = max(t, min(pb, int(ink_top)))
                trim[i] = pt, min(pb, t)
                continue
            if ink_bottom + 2 <= pt_ink:
                b = min(b, max(pt, int(ink_bottom+2)))
                trim[i] = max(b, pt), pb
                continue
            yy += prior[1] - pm - top + margin
            xx += prior[0] - x
            if (not len(xx) or xx.min() < 0 or xx.max() >= right-x or yy.min() < 0
                    or yy.max() >= 16 or not ink[yy, xx].all() or len(xx) >= ink.sum()):
                break
            replace.append(i)
        else:
            for i, (lo, hi) in trim.items():
                prior, image, _, _, pm, place, limits, uncertain = matches[i]
                lim = [limits[0], lo, limits[2], hi]
                if place:
                    place = dict(place, bounds=[place["bounds"][0], lo, place["bounds"][2], hi])
                matches[i] = prior, image, lo, hi, pm, place, lim, uncertain
            for i in reversed(replace):
                del matches[i]
            bounds = [x, t, right, b]
            matches.append((region, raster, t, b, margin, {"align": "left", "bounds": bounds},
                            bounds.copy(), True))


def _free_matches(a, matcher, occupied, column_hints, indexed, palette):
    matches = []
    single = _single_picture_line(a, matcher) if not occupied else None
    if single:
        region, raster, y, bottom, _margin = single
        x, top, right, _, (line,), _, base, _, _ = region
        left = x
        if base.shape[1] == 1 and indexed is not None:
            while left and np.array_equal(raster[top : top + 16, left - 1], base[:, 0]):
                left -= 1
        width = sum(ch[2] for ch in line)
        center = 2 * x + width
        centered = abs(center - left - right) <= 2 and left < x
        l = max(left, center - right) if centered else x
        r = center - l if centered else right
        matches.append(
            (
                *single,
                {
                    "align": "center" if centered else "left",
                    "bounds": [l, y, r, bottom],
                },
                [left, y, right, bottom],
                True,
            )
        )
    else:
        transparency = indexed.info.get("transparency") if indexed is not None else None
        matches.extend(_panel_lines(a, matcher, occupied, column_hints, transparency))
        matches.extend(_short_strip_lines(a, matcher, occupied))
        if indexed is not None:
            matches.extend(
                _dithered_panel_lines(
                    a,
                    palette,
                    transparency,
                    matcher,
                    occupied,
                )
            )
    return matches
