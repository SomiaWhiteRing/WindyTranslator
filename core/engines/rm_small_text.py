"""Exact small bitmap lettering in indexed RM picture resources."""
from functools import lru_cache
from itertools import chain, groupby, product
from pathlib import Path
import re
import struct
import zlib
from zipfile import ZipFile

import ahocorasick
import numpy as np
from PIL import ImageFont

from core.utils.file_system import get_modules_path
from core.utils.text_processing import has_japanese_letters


@lru_cache(maxsize=1)
def _misaki_shapes():
    # Key by visible columns. Each run of identical nonempty columns can
    # contract, but at least one copy of every stroke must survive.
    shapes = {}
    with ZipFile(Path(get_modules_path()) / "PictureFonts/misaki-gothic.zip") as archive:
        for year in ("2021", "2012"):
            for code, advance, columns in struct.iter_unpack("<IB8s", archive.read(year + ".columns")):
                columns = columns[:advance]
                visible = columns.strip(b"\0")
                runs = [(col, len(list(group))) for col, group in groupby(visible)]
                for counts in product(*(range(1, count + 1) if col else (count,) for col, count in runs)):
                    shape = b"".join(bytes([col]) * count for (col, _), count in zip(runs, counts))
                    removed = len(visible) - len(shape)
                    char = chr(code)
                    # Prefer a native complete shape, then fullwidth kana and
                    # Japanese text symbols over their Latin/halfwidth aliases.
                    priority = (removed, advance != 8, not (0x2160 <= code <= 0x216B or 0xFF10 <= code <= 0xFF5A), year != "2021", code)
                    if shape not in shapes or priority < shapes[shape][0]:
                        shapes[shape] = (priority, char, advance)
    return shapes


def _decode_strip(columns):
    shapes = _misaki_shapes()
    end = len(columns.rstrip(b"\0"))

    @lru_cache(None)
    def suffix(start):
        if start == end:
            return (0, 0, 0), ()
        best = None
        for stop in range(start + 1, min(end, start + 8) + 1):
            shape = columns[start:stop]
            if not shape[-1] or shape not in shapes:
                continue
            rank, char, advance = shapes[shape]
            following = stop
            while following < end and not columns[following]:
                following += 1
            # Large gaps separate independent fields.
            if following - stop > 7:
                continue
            tail = suffix(following)
            if tail is None:
                continue
            cost, letters = tail
            deviation = abs(following - start - advance) if letters else 0
            score = (cost[0] + 1, cost[1] + rank[0], cost[2] + deviation)
            candidate = score, ((char, start), *letters)
            if best is None or score < best[0]:
                best = candidate
        return best

    return suffix(len(columns) - len(columns.lstrip(b"\0")))


def _region(pixels, palette, tables, sample_styles, x, y, width, height, ink, base, letters, shade, size, bounds, align):
    # The existing picture renderer stores masks on a 16-row backing cell.
    padded = np.zeros((16, width), np.uint8)
    padded[:height] = pixels[y:y + height, x:x + width]
    mask = np.zeros_like(padded, bool)
    mask[:height] = ink
    background = padded.copy()
    background[:height] = base
    data = (0, 0, width, 1, [letters], mask, background, shade, None)
    row = sample_styles(data, padded, palette, tables)
    # A single solid ink cannot change colour between sparse and dense letters.
    # A standard slot needs support across the whole line before it is reused.
    if np.unique(padded[mask]).size == 1 and len(set(re.findall(r"\\C\[([^]]+)\]", row["text"]))) > 1:
        rgb = bytes(palette[padded[mask][0]])
        marker = "#" + rgb.hex().upper()
        row["text"] = f"\\C[{marker}]" + "".join(c.replace("\\", "\\\\") for c, _, _ in letters)
        row["styles"] = {marker: (rgb * 256).hex()}
    shadow = np.zeros_like(mask)
    shadow[1:, 1:] = mask[:-1, :-1]
    shadow &= ~mask
    row.update(x=x, y=y, height=height, kind="fixed", font_size=size,
               source_shadow=zlib.compress(np.packbits(shadow).tobytes()).hex(),
               placement={"bounds": bounds, "align": align}, limits=bounds.copy())
    return row


def small_strip(pixels, palette, tables, sample_styles):
    height, width = pixels.shape
    colors, counts = np.unique(pixels, return_counts=True)
    if len(colors) != 3 or width > 320:
        return
    bg = colors[counts.argmax()]
    for pen, shade in (colors[colors != bg], colors[colors != bg][::-1]):
        ink = pixels == pen
        cast = np.zeros_like(ink)
        cast[1:, 1:] = ink[:-1, :-1]
        if not np.array_equal(cast & ~ink, pixels == shade):
            continue
        yy, xx = np.where(ink)
        for top in range(max(0, int(yy.max()) - 7), min(int(yy.min()), height - 8) + 1):
            columns = np.packbits(ink[top:top + 8].T, axis=1).tobytes()
            decoded = _decode_strip(columns)
            if not decoded:
                continue
            _, glyphs = decoded
            if len(glyphs) < 2 and not any(re.search(r"[ぁ-ヺ一-鿿]", c) for c, _ in glyphs):
                continue
            # Retain original spacing for source replay, and use the panel
            # margins independently for positioning the translated line.
            right = int(xx.max()) + 1
            starts = [col for _, col in glyphs]
            start = starts[0]
            letters = [(c, p - start, q - p) for (c, _), p, q in
                       zip(glyphs, starts, [*starts[1:], right])]
            edge = min(width, right + 1)
            align = "center" if abs(start - (width - right)) <= 3 else "left"
            bounds = [0 if align == "center" else start, top, width, height]
            return _region(pixels, palette, tables, sample_styles, start, top, edge-start, height-top,
                           ink[top:, start:edge], bg, letters, int(shade), 8, bounds, align)


@lru_cache(maxsize=1)
def _gothic10():
    import os
    path = Path(os.environ.get("WINDIR", "C:/Windows")) / "Fonts/msgothic.ttc"
    table = {}
    if not path.is_file():
        return table
    font = ImageFont.truetype(str(path), 10)
    for code in chain(range(0x20, 0x100), range(0x8100, 0xFD00)):
        try:
            char = code.to_bytes(1 if code < 256 else 2, "big").decode("cp932")
        except UnicodeDecodeError:
            continue
        if len(char) != 1 or not char.isprintable():
            continue
        mask = font.getmask(char, mode="1")
        if mask.size in ((5, 10), (10, 10)):
            bits = np.array(mask).reshape(10, mask.size[0]) != 0
            if bits.any():
                table.setdefault(np.packbits(bits, axis=0).T.tobytes(), char)
    return table


# Bracketed input labels and arrow symbols keep their original raster,
# including the narrow cells in a mixed-width label such as an arrow key.
_INPUT_LABEL = re.compile(r"\[[^\[\]]+\]|［[^［］]+］|[\u2190-\u21ff]+")


@lru_cache(maxsize=1)
def _gothic10_index():
    font = _gothic10()
    if not font:
        return None
    index = ahocorasick.Automaton()
    for columns, char in font.items():
        index.add_word(columns.decode("utf-16-le"), (len(columns) // 2, char))
    index.make_automaton()
    return index


def _text_runs(columns, font):
    # The 5- and 10-column glyph keys are whole packed pixel columns.
    # Enumerate exact hits once, then connect only those starts that exist.
    hits = {}
    for last, (advance, char) in font.iter(columns.decode("utf-16-le")):
        hits.setdefault(last + 1 - advance, []).append((advance, char))
    paths = {}
    ends = set()
    for x in sorted(hits, reverse=True):
        for advance, char in hits[x]:
            end = x + advance
            right = paths[end][0] if end in paths else end
            if x not in paths or (right, advance) > (paths[x][0], paths[x][2]):
                paths[x] = (right, char, advance)
        ends.add(x + paths[x][2])
    for start in sorted(paths.keys() - ends):
        cells = []
        pos = start
        while pos in paths:
            _, char, advance = paths[pos]
            cells.append((char, pos, advance))
            pos += advance
        text = "".join(c for c, _, _ in cells)
        last = 0
        for token in _INPUT_LABEL.finditer(text):
            if token.start() > last:
                yield cells[last:token.start()]
            last = token.end()
        if last < len(cells):
            yield cells[last:]


def small_regions(pixels, palette, tables, occupied, sample_styles):
    height, width = pixels.shape
    if height < 10 or width < 10:
        return
    # Search light text on a flat or checkerboard panel. The luminance split
    # proposes candidates only; the complete ink, cast and background below
    # must independently explain every pixel of a run.
    light = (palette.max(1) >= 144)[pixels]
    taken = np.zeros_like(light)
    for r in occupied:
        taken[r["y"]:r["y"]+r["height"], r["x"]:r["x"]+r["width"]] = True
    light[taken] = False
    font = _gothic10_index()
    if not font:
        return
    for y in range(height - 9):
        band = light[y:y+10]
        if not band.any():
            continue
        cols = np.packbits(band, axis=0).T.copy().tobytes()
        for cells in _text_runs(cols, font):
            if len(cells) < 2 or not has_japanese_letters("".join(c for c, _, _ in cells)):
                continue
            x = cells[0][1]
            pos = cells[-1][1] + cells[-1][2]
            letters = [(c, at-x, advance) for c, at, advance in cells]
            if band[:, pos-1].any():
                # A halfwidth glyph can reach its cell edge. Include its
                # one-pixel cast only if the neighbouring column has no ink.
                if pos == width or band[:, pos].any():
                    continue
                pos += 1
            w = pos-x
            if taken[y:y+10, x:pos].any():
                continue
            ink = band[:, x:pos]
            cast = np.zeros_like(ink)
            cast[1:, 1:] = ink[:-1, :-1]
            cast &= ~ink
            tile = pixels[y:y+10, x:pos]
            shades = np.unique(tile[cast])
            if len(shades) != 1 or ink[-1].any() or ink[:, -1].any():
                continue
            background = tile.copy()
            free = ~(ink | cast)
            parity = np.indices(ink.shape).sum(0) % 2
            for phase in (0, 1):
                colors = np.unique(tile[free & (parity == phase)])
                if len(colors) != 1 or colors[0] == shades[0]:
                    break
                background[parity == phase] = colors[0]
            else:
                bounds = [x, y, pos, y+10]
                taken[y:y+10, x:pos] = True
                yield _region(pixels, palette, tables, sample_styles, x, y, w, 10, ink, background,
                              letters, int(shades[0]), 10, bounds, "left")
