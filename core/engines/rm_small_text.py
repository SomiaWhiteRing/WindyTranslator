"""Match the five supported bitmap faces against colour planes, without layout assumptions."""

import os
import struct
import unicodedata
from collections import defaultdict
from functools import lru_cache
from itertools import chain, groupby, product
from pathlib import Path
from typing import NamedTuple
from zipfile import ZipFile

import numpy as np
from PIL import ImageFont

from core.engines.exact_patterns import Automaton
from core.utils.file_system import get_modules_path
from core.utils.text_processing import has_japanese_letters


class Variant(NamedTuple):
    face: int
    char: str
    bearing: int
    advance: int
    bold: bool = False
    cropped_bottom: bytes = b""
    missing_column: int = 0  # negative for a cropped left edge


class Shape(NamedTuple):
    height: int
    columns: bytes
    variants: tuple[Variant, ...]
    area: int
    anchor: bool
    clipped: bool = False

    def mask(self):
        columns = np.frombuffer(self.columns, dtype="<u2")
        return (columns >> np.arange(self.height)[:, None]) & 1


class Hit(NamedTuple):
    left: int
    right: int
    shape: Shape


class FontIndex(NamedTuple):
    anchor: Automaton
    full: dict
    initials: dict
    runs: dict
    digits: dict


def _glyphs(wanted=None):
    archive = Path(get_modules_path()) / "PictureFonts" / "misaki-gothic.zip"
    with ZipFile(archive) as fonts:
        for edition in ("2021", "2012"):
            for code, advance, data in struct.iter_unpack("<IB8s", fonts.read(edition + ".columns")):
                columns = np.frombuffer(data[:advance], np.uint8)
                if columns.size and (wanted is None or chr(code) in wanted):
                    yield 0, chr(code), np.unpackbits(columns[:, None], axis=1).T

    chars = {}
    for code in chain(range(32, 256), range(0x8100, 0xFD00)):
        try:
            char = code.to_bytes(1 if code < 256 else 2, "big").decode("cp932")
        except UnicodeDecodeError:
            continue
        if len(char) == 1 and char.isprintable() and char.strip() and (wanted is None or char in wanted):
            chars[char] = None

    folder = Path(os.environ.get("WINDIR", "C:/Windows")) / "Fonts"
    faces = (("msgothic", 0, 10), ("msgothic", 0, 12), ("msgothic", 2, 12), ("msmincho", 0, 12))
    for face, (name, index, height) in enumerate(faces, 1):
        path = folder / (name + ".ttc")
        if not path.is_file():
            continue
        font = ImageFont.truetype(str(path), height, index=index)
        for char in chars:
            mask, (x, y) = font.getmask2(char, mode="1")
            advance = round(font.getlength(char))
            if advance <= 0 or not all(mask.size):
                continue
            # Preserve the proportional face's bearings relative to the same baseline.
            cell = np.zeros((height, advance), np.uint8)
            yy, xx = np.nonzero(np.asarray(mask).reshape(mask.size[::-1]))
            yy += y - 1
            xx += x
            inside = (xx >= 0) & (xx < advance) & (yy >= 0) & (yy < height)
            cell[yy[inside], xx[inside]] = 1
            yield face, char, cell


def _narrow_masks(columns, height, *, half=False):
    """Contract repeated columns without altering any distinct stroke."""
    if height == 8 or half:
        runs = [(c, len(list(run))) for c, run in groupby(columns)]
        counts = (range(1, n + 1) if c else (n,) for c, n in runs)
        for widths in product(*counts):
            if 4 <= sum(widths) < len(columns):
                yield tuple(c for (c, _), count in zip(runs, widths) for _ in range(count))
    elif height == 12 and len(columns) >= 7:
        for i in range(1, len(columns)):
            if columns[i] == columns[i - 1]:
                yield columns[:i] + columns[i + 1:]


def _imprint(cell):
    """One complete drawing pass. Keep the shadow distinguishable from the pen."""
    layer = np.zeros_like(cell)
    layer[1:, 1:] = cell[:-1, :-1] * 2
    layer[cell != 0] = 1
    return layer


def _strokes(cell):
    """Horizontal stroke endpoints and their order, without blank bearings."""
    yy, xx = np.nonzero(cell)
    mask = cell[yy.min():yy.max()+1, xx.min():xx.max()+1]
    rows = (mask @ (1 << np.arange(mask.shape[1]))).tolist()
    starts = [row & ~(row << 1) for row in rows]
    ends = tuple(a | ((b & ~(b >> 1)) << 16) for a, b in zip(starts, rows))
    order = tuple(k for k, _ in groupby(a.bit_count() for a in starts))
    return len(rows), mask.shape[1], order, ends


def measured_cell(mask, advance):
    """Resolve one cell bounded on both sides, never an isolated glyph.

    Resampling can repeat a row or column. The sequence of stroke counts
    must be identical, and every start and end must be witnessed in both
    directions within a pixel. Competing readings cancel each other.
    """
    def covers(src, dst):
        padded = (0, *dst, 0)
        for stroke, a, b, c in zip(src, padded, padded[1:], padded[2:]):
            near = a | b | c
            if stroke & ~(near | near << 1 | near >> 1):
                return False
        return True

    # Only a measured half-cell may use a condensed full-width digit.
    # Keep these masks out of the unrestricted row search.
    if advance == 6 and len(mask) == 12:
        cols = (1 << np.arange(12, dtype=np.uint16)) @ mask
        left, right = np.flatnonzero(cols)[[0, -1]]
        if digit := font_index().digits.get(cols[left:right+1].astype("<u2").tobytes()):
            return digit
    height, width, order, seen = _strokes(mask)
    for span in (width, width-1):
        candidates = font_index().runs.get((advance, height, span, order), ())
        chars = {char for char, ref in candidates if covers(ref, seen) and covers(seen, ref)}
        if chars:
            return chars.pop() if len(chars) == 1 else None


def _crossbars(cell, left, right):
    """Move one horizontal stroke within an otherwise constant vertical stem."""
    h = len(cell)
    rows = (cell @ (1 << np.arange(h))).tolist()
    for y in range(2, h - 2):
        stem = rows[y-1]
        if (stem and rows[y-2] == stem == rows[y+1] == rows[y+2]
                and rows[y] & stem == stem and rows[y].bit_count() >= h // 2):
            for step in (-1, 1):
                moved = cell[:, left:right].copy()
                moved[[y, y+step]] = moved[[y+step, y]]
                yield ((1 << np.arange(h, dtype=np.uint16)) @ moved).astype("<u2").tobytes()


def _edge_shapes(variant, cell, columns, fallback, clipped, runs):
    """Index small baseline shifts and clipped glyphs without seeding new lines."""
    h, advance = cell.shape
    face, char, left = variant.face, variant.char, variant.bearing
    if h == 12 and (char.isdecimal() or char in ":：+＋・、。×"
                    or face == 3 and (char.isascii() or "α" <= char <= "ω") and char.isalpha()):
        if not cell[-1].any():
            fallback[h, (columns << 1).tobytes()].append(variant)
        if not cell[0].any():
            fallback[h, (columns >> 1).tobytes()].append(variant)
    if char == "、" and len(columns) == 3:
        fallback[h, columns[:-1].tobytes()].append(variant)
    western = advance * 2 == h and (char.isdecimal() or h == 10 and char.isascii() and char.isalpha())
    if h in (10, 12) and (western or advance == h and has_japanese_letters(char)):
        height, width, order, ends = _strokes(cell)
        runs[advance, height, width, order].add((char, ends))
    if len(columns) >= 5 and (has_japanese_letters(char) or "Ａ" <= char <= "Ｚ"):
        data = columns.tobytes()
        clipped[h, data[2:]].append(variant._replace(bearing=left+1, missing_column=-int(columns[0])))
        clipped[h, data[:-2]].append(variant._replace(missing_column=int(columns[-1])))
        for edge in (0, h-1):
            if cell[edge].any():
                cut = (columns & ((1 << h) - 1 - (1 << edge))).tobytes()
                bottom = cell[-1, left:left+len(columns)].tobytes() if edge else b""
                clipped[h, cut].append(variant._replace(cropped_bottom=bottom))
        # Disconnected components can have independent baselines.
        if h == 12 and not columns.all():
            cut = int(np.argmin(columns))
            if not (columns[:cut] >> (h-1)).any():
                moved = columns.copy()
                moved[:cut] <<= 1
                fallback[h, moved.tobytes()].append(variant)


def _voiced_shapes(kana, fallback):
    """Combine the 10 px body and its detached mark before matching fragments."""
    signs = {"\u3099": (1, 2, 1, 2), "\u309a": (2, 5, 2)}
    for char, cell in kana.items():
        parts = unicodedata.normalize("NFD", char)
        if len(parts) != 2 or parts[0] not in kana:
            continue
        # The native voiced form can make room for the accent by
        # shortening a stroke. Keep that clearance in the body.
        body = kana[parts[0]] & cell
        left, right = map(int, np.flatnonzero(body.any(0))[[0, -1]])
        columns = (1 << np.arange(2, 12, dtype=np.uint16)) @ body[:, left:right+1]
        variant = Variant(1, char, left, 10)
        mark = np.asarray(signs[parts[1]], "<u2")
        for overlap in range(1, 4):
            for dy in range(4):
                data = np.pad(columns, (0, len(mark) - overlap))
                data[-len(mark):] |= mark << dy
                fallback[12, data.tobytes()].append(variant)


def _font_shapes():
    """Always prefer natural glyphs over compressed or overprinted alternatives."""
    shapes = defaultdict(list)
    fallback = defaultdict(list)
    clipped = defaultdict(list)
    initials = {}
    runs = defaultdict(set)
    digits = defaultdict(set)
    kana = {}
    fixed = {}
    level = {}
    for face, char, cell in _glyphs():
        if not (
            char.isalnum()
            or unicodedata.category(char).startswith("P")
            or unicodedata.category(char) == "Sc"
            or char in "+＋－×÷≠=＝<>＜＞≦≧~～%％○☆★→↓↑←●◎△□■◆∞♪"
        ):
            continue
        h, advance = cell.shape
        visible = np.flatnonzero(cell.any(0))
        if not len(visible):
            continue
        left = int(visible[0])
        columns = ((1 << np.arange(h, dtype=np.uint16)) @ cell[:, left : visible[-1]+1]).astype("<u2")
        options = shapes[h, columns.tobytes()]
        variant = Variant(face, char, left, advance)
        if variant not in options:
            options.append(variant)
        _edge_shapes(variant, cell, columns, fallback, clipped, runs)
        if h == 10 and "ぁ" <= char <= "ヺ":
            kana[char] = cell
        if h == 12 and "０" <= char <= "９":
            for mask in _narrow_masks(tuple(columns.tolist()), h, half=True):
                if len(mask) <= h // 2:
                    digits[np.asarray(mask, "<u2").tobytes()].add(unicodedata.normalize("NFKC", char))
        letter = has_japanese_letters(char) or "Ａ" <= char <= "Ｚ"
        if letter or char == "ー":
            for mask in _narrow_masks(tuple(columns.tolist()), h):
                adjusted = variant._replace(advance=advance - len(columns) + len(mask))
                alts = fallback[h, np.asarray(mask, "<u2").tobytes()]
                if adjusted not in alts:
                    alts.append(adjusted)
            if face in (2, 4) and advance == h and len(visible) >= 5:
                # A cropped or overprinted initial can only complete a
                # measured strip. Its entire cast is part of the lookup.
                layer = _imprint(cell)
                cropped = layer.copy()
                cropped[cell[:, left] != 0, left] = 0
                key = face, cropped.tobytes()
                initials[key] = None if key in initials else char
                if face == 2:
                    fixed[char] = cell
                    for data in _crossbars(cell, left, visible[-1]+1):
                        fallback[h, data].append(variant)
                elif char in fixed:
                    # At a cropped left edge a second pass starts one
                    # pixel earlier and can cover both ink and shadow.
                    upper = _imprint(fixed[char])[:, 1:]
                    key = 2, np.where(upper, upper, layer[:, :-1]).tobytes()
                    initials[key] = None if key in initials else char
                    union = fixed[char] | cell
                    span = np.flatnonzero(union.any(0))
                    data = (1 << np.arange(h, dtype=np.uint16)) @ union[:, span[0]:span[-1]+1]
                    fallback[h, data.astype("<u2").tobytes()].append(variant._replace(bearing=int(span[0])))
        # Synthetic bold is the same bitmap overprinted one pixel to the right.
        # Keep its original pen advance and require the complete expanded ink.
        if h == 12:
            stroke = np.zeros(len(columns)+1, "<u2")
            stroke[:-1] = columns
            stroke[1:] |= columns
            shapes[h, stroke.tobytes()].append(variant._replace(bold=True))
        # The long vowel mark also appears drawn as a level rule. Keep
        # the measured width and baseline, including the leading pixel.
        if char in "ーｰ一" and np.count_nonzero(columns != columns[-1]) == 1:
            level[h, np.full_like(columns, columns[-1]).tobytes()] = variant

    _voiced_shapes(kana, fallback)
    for key, variants in fallback.items():
        if len({unicodedata.normalize("NFKC", v.char) for v in variants}) == 1:
            if key in shapes and variants[0].char == "×":
                shapes[key].extend(variants)
            else:
                shapes.setdefault(key, variants)
    for key, variant in level.items():
        # An exact glyph (e.g. a minus sign) takes precedence over a levelled stroke.
        shapes.setdefault(key, [variant])

    digits = {key: next(iter(chars)) for key, chars in digits.items() if len(chars) == 1 and (12, key) not in shapes}
    return shapes, initials, clipped, runs, digits


@lru_cache(maxsize=1)
def font_index():
    """Index the middle eight rows for discovery and full columns for verification."""
    shapes, initials, clipped, runs, digits = _font_shapes()
    seeds = defaultdict(set)
    full = {}
    for (height, data), variants in shapes.items():
        key = data.decode("utf-16-le")
        area = sum(ord(c).bit_count() for c in key)
        if area < 2:
            continue
        rows = 0
        for c in key:
            rows |= ord(c)
        # Lines, dots and punctuation can complete a word but cannot establish a baseline.
        strong = (
            rows.bit_count() >= 4
            and len(key) - key.count("\0") >= 4
            and area >= max(9, rows.bit_count() + 2)
            and len(set(key)) >= 3
            and any(has_japanese_letters(v.char) for v in variants)
        )
        if strong:
            shift = (height - 8) // 2
            seeds["".join(chr((ord(c) >> shift) & 255) for c in key)].add(height)
            if height == 12 and variants[0].face == 1:
                seeds["".join(chr((ord(c) >> 3) & 255) for c in key)].add(10)
        if height not in full:
            full[height] = Automaton()
        full[height].add_word(key, Shape(height, data, tuple(variants), area, strong))

    for (height, data), variants in clipped.items():
        if (height, data) in shapes or len({v.char for v in variants}) != 1:
            continue
        key = data.decode("utf-16-le")
        area = sum(ord(c).bit_count() for c in key)
        if area >= 8 and len(set(key)) >= 2 and key[0] != "\0" and key[-1] != "\0":
            full[height].add_word(key, Shape(height, data, tuple(variants), area, False, clipped=True))

    anchor = Automaton()
    for key, heights in seeds.items():
        anchor.add_word(key, (len(key), tuple(sorted(heights))))
    for table in (anchor, *full.values()):
        table.make_automaton()
    return FontIndex(anchor, full, initials, runs, digits)


def _planes(pixels, palette):
    """Separate brightness, chroma and repeated solid inks; use only colours present."""
    counts = np.bincount(pixels.ravel(), minlength=len(palette))
    used = np.flatnonzero(counts)
    if len(used) < 2:
        return
    gray = (palette.astype(np.int32) @ [77, 150, 29]) >> 8
    planes = [gray >= 128, gray < 128, gray >= 200, gray < 72]
    for channel in (*palette.T, palette.min(1), palette.max(1)):
        planes.extend((channel >= 128, channel < 128))

    # A gradient can cross every fixed threshold. On an indexed image,
    # isolate the ink by removing the dominant fill and shade together.
    if len(used) > 2:
        order = counts.argsort()
        for shade in order[-3:-1]:
            foreground = counts > 0
            foreground[[order[-1], shade]] = False
            planes.append(foreground)
        # Mixed UI themes may have separate casts for their title and body.
        # A dark neutral ramp can be excluded as a whole on coloured paper.
        if counts[order[-1]] * 2 > pixels.size and gray[order[-1]] >= 72:
            light = (counts > 0) & (gray >= 72)
            light[order[-1]] = False
            planes.append(light)
            # A warm or cool highlight can fade to a neutral grey ramp.
            red, _, blue = palette.T
            planes.extend((light & (red >= blue), light & (red <= blue)))

    # A dark pen on a dark background may have no threshold crossing.
    # Count colour transitions, irrespective of their absolute brightness.
    edges = np.zeros(len(palette))
    for first, second in ((pixels[:, :-1], pixels[:, 1:]), (pixels[:-1], pixels[1:])):
        boundary = first != second
        for side in (first, second):
            edges += np.bincount(side[boundary], minlength=len(palette))
    # Classify a neutral ramp at 5-bit precision. Its light end can also
    # occur in the scenery, so only a dark contour can be the cast shadow.
    neutral = (np.ptp(palette >> 3, axis=1) <= 1) & (counts > 0)
    if 2 < neutral.sum() < len(used):
        dark = edges * neutral * (gray < 128)
        if dark.any():
            neutral[dark.argmax()] = False
        planes.append(neutral)
    for pen in (edges / np.sqrt(counts + 1)).argsort()[-8:]:
        if edges[pen] >= 8:
            planes.append(np.arange(len(palette)) == pen)

    seen = set()
    for selection in planes:
        signature = selection[used].tobytes()
        if signature in seen:
            continue
        seen.add(signature)
        if 8 <= counts[selection].sum() <= pixels.size - 5:
            yield selection[pixels]


def _baselines(mask, anchor):
    # One byte per column, with a few blank bearing rows outside the canvas.
    padded = np.pad(mask.astype(np.uint8), ((3, 11), (0, 0)))
    height, width = mask.shape
    rows = len(padded) - 7
    packed = padded[:rows].copy()
    for j in range(1, 8):
        packed |= padded[j : j + rows] << j
    offsets = set()
    for end, (length, sizes) in anchor.iter(packed.tobytes().decode("latin1")):
        y, x = divmod(end, width)
        if x + 1 < length:
            continue
        for size in sizes:
            top = y - (size - 8) // 2
            if 0 <= top <= height + 6 - size:
                offsets.add((top, size))
    for y, size in sorted(offsets):
        values = packed[y].astype("<u2")
        if size > 8:
            values |= (packed[y + 8].astype(np.uint16) & ((1 << (size - 8)) - 1)) << 8
        yield y - 3, size, values.tobytes().decode("utf-16-le")


def locate(pixels, palette):
    """Return exact foreground candidates by physical baseline and font size."""
    rows = defaultdict(set)
    height, width = pixels.shape
    if height < 6 or width < 4:
        return rows
    index = font_index()
    # Bound transient masks for large panoramas, while retaining complete cells at seams.
    step = max(64, 512 * 1024 // width)
    for start in range(0, height, step):
        for mask in _planes(pixels[start : start + step + 12], palette):
            raised = set()
            for y, size, columns in _baselines(mask, index.anchor):
                if y >= step or (start and y < 0):
                    continue
                hits = []
                for end, shape in index.full[size].iter(columns):
                    right = end + 1
                    left = right - len(shape.columns) // 2
                    if right - left < 3 and (
                        (left and ord(columns[left - 1])) or (right < width and ord(columns[right]))
                    ):
                        continue
                    hit = Hit(left, right, shape)
                    if size == 12 and shape.variants[0].face == 1:
                        # A raised kana still belongs to its 10 px baseline.
                        raised.add((y + 2, 10))
                        rows[start + y + 2, 10].add(hit)
                    else:
                        hits.append(hit)
                if (y, size) in raised or any(h.shape.anchor for h in hits):
                    rows[start + y, size].update(hits)
    return rows
