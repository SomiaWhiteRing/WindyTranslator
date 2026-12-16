"""Convert complete, independently erasable glyph runs to PictureText regions."""

import re
import unicodedata
from collections import Counter
from itertools import groupby, pairwise
from typing import NamedTuple

import numpy as np

from core.engines.rm_small_text import font_index, locate
from core.utils.text_processing import has_japanese_letters

from . import decoration, joining
from .background import ExposedBand, Plate, prove_background, same_tone
from .bitmap import (
    COLOR,
    _cast_shadow,
    _indexed,
    _pack_mask,
    _pack_pixels,
    _palette,
    _sample_style_slots,
)


class PendingField(NamedTuple):
    line: joining.Line
    box: tuple
    ink: np.ndarray
    band: ExposedBand

    def finish(self, image, paper, tables):
        """Use only exact colours already present on this image's exposed paper."""
        pixels = np.asarray(image)
        palette = _palette(image)
        x, y, r, b = self.box
        visible = self.band.visible
        plate = Plate.from_rgb(pixels[y:b, x:r], palette, pixels[y:b][visible], ~visible[:, x:r],
                               paper[:, x:r], self.band.shadow)
        if plate is not None:
            return _region([(self.line, self.box, self.ink, plate)], pixels, palette, tables)


def _substantial(line):
    text = line.text
    # Single cells still require evidence from their layout.
    if len(text) == 1:
        return line.letters[0].hit.shape.anchor and has_japanese_letters(text)
    if re.fullmatch(r"\W*([ｦ-ﾝ])\1+\W*", text):
        return False
    if line.column_start and line.column_end and re.fullmatch("[A-Za-z][A-Za-z .-]+", text):
        return True
    if sum(has_japanese_letters(c) for c in text) < 2:
        # A numbered list entry, a labelled value or a quoted heading
        # can carry a complete meaning with a single Japanese letter.
        return any(c.hit.shape.anchor for c in line.letters) and bool(
            any(c.isdigit() for c in text)
            or re.fullmatch(r"[A-Za-z][A-Za-z .\-]+ [一-鿿]", unicodedata.normalize("NFKC", text))
            or re.fullmatch(r"[ァ-ヺ]ー|【[一-鿿]】|『[一-鿿]』|[一-鿿][α-ω:：]|[?？]+[:：][ぁ-ヺ一-鿿]", text)
        )
    return (
        len(text.rstrip("。！？")) == 2
        or sum(c.hit.shape.area >= line.size and c.variant.char.isalnum() for c in line.letters) >= 2
    )


def _in_column(proof, rows):
    """A short label needs neighbours verified on the same regular column."""
    line, (x, y, _, _), _, plate = proof
    column = [
        (box[1], len(other.letters))
        for other, box, _, base in rows
        if abs(box[0] - x) <= 2 and other.size == line.size and plate.shade == base.shade
    ]
    # Propagate evidence along the whole equally spaced run, without
    # crossing a heading, a missing row or a change of pitch.
    for i in range(len(column) - 2):
        first = column[i][0]
        pitch = column[i + 1][0] - first
        if first > y or not line.size <= pitch <= line.size * 1.5:
            continue
        for j in range(i + 2, len(column)):
            if abs(column[j][0] - first - (j - i) * pitch) > 1:
                break
            if column[j][0] >= y and any(n > 1 for _, n in column[i:j + 1]):
                return True
    return False


def _vertical_runs(proofs, pixels):
    """Square cells on one pitch with uninterrupted paper form a vertical label."""
    ends = {}
    for proof in proofs:
        line, (x, y, right, bottom), _, plate = proof
        if (len(line.letters) != 1 or line.column_end or plate.shade is None or plate.source_only
                or plate.protected or plate.outline
                or right - x != line.size or bottom - y != line.size or np.ptp(plate.pixels)):
            continue
        paper = plate.pixels[0, 0]
        if (x and np.any(pixels[y:bottom, x-1] != paper)
                or right < pixels.shape[1] and np.any(pixels[y:bottom, right] != paper)):
            continue
        key = line.size, paper, plate.shade
        run = []
        for pitch, dx in ((line.size, 0), (16, 0), (16, -1), (16, 1)):
            prev = key, x+dx, y-pitch
            seq = ends.get(prev)
            if (seq and abs(seq[0][1][0] - x) <= 1
                    and y - seq[0][1][1] == pitch * len(seq)
                    and np.all(pixels[y-pitch+line.size:y, max(0, x-1):right+1] == paper)):
                run = ends.pop(prev)
                break
        run.append(proof)
        ends[key, x, y] = run
    return {p[1]: run for run in ends.values() if len(run) > 1
            and (run[0][1][3] == run[1][1][1]
                 or len(run) >= 3 and any(re.search("[ぁ-ヺ]", q[0].text) for q in run)) for p in run}


def _short_label(proof, rows, pixels):
    """One exact cell needs a label boundary or the support of a column."""
    line, (x, y, r, b), ink, plate = proof
    if (line.column_start and line.column_end) or (len(line.letters) > 1 and _substantial(line)):
        return True
    if len(line.letters) == 1 and not "\u3400" <= line.text <= "\u9fff":
        return False
    if _in_column(proof, rows):
        return True
    # An isolated label on an otherwise empty strip accounts for the
    # complete raster. Runtime digit and character banks are filtered later.
    if np.ptp(plate.pixels) or plate.shade is None:
        return False
    paper = plate.pixels[0, 0]
    strip = len(rows) == 1 and len(pixels) <= (3 if plate.outline else 2) * line.size
    # A two-row column has no third baseline to prove the pitch. Require
    # a complete multi-letter partner and account for the entire image.
    pair = len(rows) == 2 and any(
        other.size == line.size and base.shade == plate.shade and np.all(base.pixels == paper)
        and ((len(other.letters) > 1 and box[0] == x and line.size <= abs(box[1] - y) <= 2 * line.size)
             or (len(pixels) == line.size and len(other.letters) == 1 and box[0] != x
                 and abs(x + box[2] - pixels.shape[1]) <= 1 and abs(box[0] - x) * 2 == pixels.shape[1]))
        for other, box, _, base in rows
    )
    if (strip or pair) and np.count_nonzero(pixels != paper) == sum(
            mask.sum() + base.shadow.sum() for _, _, mask, base in rows):
        return True
    if len(line.letters) > 1:
        return _icon_edge(pixels[y:b], x, line.size, ink, r)
    # A unit in the next row may be centred on a half-cell offset.
    if any(other.column_start and other.column_end and len(other.letters) == 1
           and other.size == line.size and abs(box[1] - y) == 16 and abs(box[0] - x) <= line.size // 2
           for other, box, _, _ in rows):
        return True
    # An isolated value between two full-height rails must be the only ink
    # in its slot. Two unrelated single characters on a template do not count.
    band = pixels[y:b]
    rails = np.flatnonzero((np.ptp(band, axis=0) == 0) & (band[0] != paper))
    if rails.size and rails[0] < x and rails[-1] >= r:
        left = rails[rails < x][-1] + 1
        right = rails[rails >= r][0]
        return (abs((left + right) - (x + r)) <= 2 and
                np.count_nonzero(band[:, left:right] != paper) == ink.sum() + plate.shadow.sum())
    return False


def _grid_labels(proofs, pixels, palette, alpha, occupied):
    """Measure each enclosed cell on an established row or column of single labels."""
    labels = [p for p in proofs if len(p[0].letters) == 1 and p[2].shape == (p[0].size,) * 2]
    cells = {}
    for axis, raster in enumerate((pixels.T, pixels)):
        bands = Counter((box[axis], line.size) for line, box, _, _ in labels)
        for (start, size), count in bands.items():
            if count < 2 or not 0 < start < len(raster) - size:
                continue
            band = raster[start-1:start+size+1]
            rails = np.flatnonzero(np.ptp(band, axis=0) == 0).tolist()
            for a, b in pairwise(rails):
                if b - a != size + 1 or np.ptp(band[[0, -1], a:b+1]):
                    continue
                x, y = (a + 1, start) if axis else (start, a + 1)
                r, bottom = x + size, y + size
                tile = pixels[y:bottom, x:r]
                if (tile == band[0, a]).any() or any(
                    x < rr and l < r and y < bb and t < bottom for l, t, rr, bb in occupied
                ):
                    continue
                cells[x, y, r, bottom] = tile

    matches = {}
    for box, tile in cells.items():
        size = len(tile)
        lines = joining.lines(locate(tile, palette), tile)
        line = next((l for l in lines if l.size == size and l.top == 0 and len(l.letters) == 1), None)
        proof = line and _prove_line(line, tile, palette, (), alpha)
        if proof and proof[1] == (0, 0, size, size):
            matches[box] = line, proof[2], proof[3]
            labels.append((line, box, proof[2], proof[3]))

    # An ink colour can coincide with the paper. A fully visible copy
    # must reproduce every pixel, cast included, with only the paper changed.
    for box in cells.keys() - matches.keys():
        tile = cells[box]
        copies = {}
        for line, (x, y, r, b), ink, plate in labels:
            if ink.shape != tile.shape or plate.shade is None or plate.outline or np.ptp(plate.pixels):
                continue
            stroke = ink | plate.shadow
            paper = tile[~stroke]
            if (paper.size and not np.ptp(paper) and paper[0] != plate.shade and paper[0] in tile[ink]
                    and np.array_equal(tile[stroke], pixels[y:b, x:r][stroke])):
                copies[line.text] = line, ink, plate._replace(pixels=np.full_like(tile, paper[0]))
        if len(copies) == 1:
            matches[box] = next(iter(copies.values()))

    for box, (line, ink, plate) in matches.items():
        x, y, r, _ = box
        letter, = line.letters
        dx = x - letter.origin
        hit = letter.hit
        moved = letter._replace(hit=hit._replace(left=hit.left+dx, right=hit.right+dx))
        yield joining.Line(y, line.size, (moved,), r, x), box, ink, plate


def _balanced(text, *, quotes=False):
    text = unicodedata.normalize("NFKC", text)
    pairs = ("()", "【】", "[]")
    if quotes:
        pairs += ("「」", "『』")
    return all(text.count(a) == text.count(b) for a, b in pairs)


def _empty_tail(proof, pixels):
    line, (_, y, right, bottom), _, plate = proof
    tail = pixels[y:bottom, right:right+line.size]
    return tail.shape[1] == line.size and np.all(tail == plate.pixels[:, -1:])


def _panel(proof, pixels, *, continuation=False):
    """Measure the paper up to two uninterrupted panel edges, in source coordinates."""
    _, (x, y, right, bottom), _, plate = proof
    if plate.protected or np.ptp(plate.pixels, axis=1).any() or x == 0 or right == pixels.shape[1]:
        return
    band = pixels[y:bottom]
    occupied = band != plate.pixels[:, :1]
    left = np.flatnonzero(occupied[:, :x].any(0))
    end = np.flatnonzero(occupied[:, right:].any(0))
    if left.size and end.size:
        a, b = int(left[-1]), right + int(end[0])
        # A portrait beside the text can end halfway down the last line.
        if occupied[:, b].all() and (continuation or occupied[:, a].all()):
            return a + 1, b


def _complete(proof, pixels):
    line, (x, _, right, bottom), _, _ = proof
    if line.strip or _balanced(line.text, quotes=True):
        return True
    # A centred caption that fills its panel can literally contain an
    # unmatched parenthesis. Never manufacture the missing character.
    if _balanced(line.text + ")", quotes=True) and (panel := _panel(proof, pixels)):
        left, end = panel
        if end - right < line.size and abs(left + end - x - right) <= 2:
            return True
    # A cropped right edge can omit the closing bracket of a note.
    # Keep the literal source only when the last cell itself is clipped.
    if (right == pixels.shape[1] and line.letters[-1].end > right
            and "[" in line.text and _balanced(line.text + "]", quotes=True)):
        return True
    # A speaker can use an opening quote alone as a speech marker. Only
    # accept this reading if the continuation area is demonstrably empty.
    if not line.text.startswith(("「", "【")) or not _balanced(line.text[1:], quotes=True):
        return False
    if line.text.startswith("【"):
        return _empty_tail(proof, pixels)
    below = pixels[bottom:bottom+line.size, x:right]
    return len(below) == line.size and _empty_tail(proof, pixels) and not np.ptp(below, axis=1).any()


def _ink(line, box):
    x, y, right, bottom = box
    ink = np.zeros((bottom - y, right - x), bool)
    for letter in line.letters:
        hit = letter.hit
        mask = hit.shape.mask()
        offset = line.top - y + letter.dy
        lo = max(0, -offset)
        hi = min(len(mask), len(ink) - offset)
        if mask[:lo].any() or mask[hi:].any():
            return
        ink[offset + lo : offset + hi, hit.left - x : hit.right - x] = mask[lo:hi]
    return ink


def _crosses_baseline(line, pixels):
    """A straight stroke continuing into the next cell can be part of a drawing."""
    h, w = pixels.shape
    for letter in line.letters:
        hit = letter.hit
        if hit.shape.anchor or not line.size - 1 <= hit.shape.area <= line.size:
            continue
        yy, xx = np.nonzero(hit.shape.mask())
        if not np.all(np.diff(yy) == 1) or np.ptp(np.diff(xx)):
            continue
        y, x = yy + line.top + letter.dy, xx + hit.left
        for i, j in ((0, 1), (-1, -2)):
            py, px = 2 * y[i] - y[j], 2 * x[i] - x[j]
            if 0 <= py < h and 0 <= px < w and pixels[py, px] == pixels[y[i], x[i]]:
                return True
    return False


def _adjacent(pixels, box, ink, size, protected, column_end=None):
    """Do not expose one end of a word when its neighbouring ink remains unexplained."""
    x, y, right, bottom = box
    active = np.zeros((len(ink), 256), bool)
    yy, xx = np.nonzero(ink)
    active[yy, pixels[y+yy, x+xx]] = True
    band = pixels[y:bottom]
    paper = np.unique(band[:, x:right][~ink])
    stop = min(column_end or band.shape[1], right + size // 2)
    for side in (band[:, max(protected, x - size // 2) : x][:, ::-1], band[:, right:stop]):
        # A solid separator closes the column. Blank paper does not.
        occupied = active[np.arange(len(ink))[:, None], side]
        rails = np.flatnonzero(~np.isin(side, paper).any(axis=0))
        if rails.size:
            occupied = occupied[:, : rails[0]]
        if occupied.sum() >= 2:
            return True
    return False


def _icon_edge(band, x, size, ink, right):
    """Only isolate an adjacent cell if it has its own graphic evidence."""
    if x < size or len(band) != size or not ink.any():
        return False
    tile = band[:, x:right]
    cast = _cast_shadow(ink)
    paper = tile[~ink & ~cast]
    if not paper.size or np.ptp(paper):
        return False
    bg = paper[0]
    shades = tile[cast & (tile != bg)]
    neighbour = band[:, x-size:x]
    if not shades.size:
        # A menu cursor or arrow can share the pen with its label.
        # Verify its whole silhouette, including the shaft if present.
        neighbour = band[:, max(0, x-size*3//2):x]
        rails = np.flatnonzero((np.ptp(neighbour, axis=0) == 0) & (neighbour[0] != bg))
        gutter = neighbour[:, rails[-1]+1:] if rails.size else neighbour
        mark = gutter != bg
        yy, xx = np.nonzero(mark)
        if not xx.size or xx.min() == 0 or xx.max()+1 == gutter.shape[1] or np.ptp(gutter[mark]):
            return False
        cursor = mark[yy.min():yy.max()+1, xx.min():xx.max()+1]
        h, w = cursor.shape
        head = h//2 + 1
        if h % 2 == 0 or not 3 <= head <= w <= size:
            return False
        distance = np.abs(np.arange(h)[:, None] - h//2)
        if not np.array_equal(cursor[:, -head:], distance + np.arange(head) < head):
            return False
        if w == head:
            return bool(rails.size)
        shaft = cursor[:, :-head]
        return np.array_equal(shaft, np.broadcast_to(distance <= shaft[:, 0].sum()//2, shaft.shape))
    if np.ptp(shades):
        return False
    pen = tile[ink]
    # A drawing may share highlights with the lettering. Its own colours
    # must reach the last occupied columns before the clean gutter.
    foreign = ~np.isin(neighbour, np.unique(tile))
    if (foreign[:, -size//4:].any() and np.unique(neighbour[foreign]).size > 2
            and not np.isin(neighbour[:, np.flatnonzero(foreign.any(0))[-1]+1:], pen).any()
            and np.array_equal(tile == shades[0], cast) and shades[0] != bg):
        return True
    for end in range(x, max(size - 1, x - 3), -1):
        if end < x and np.any(band[:, end] != bg):
            break
        icon = band[:, end-size:end]
        body = (icon != bg) & (icon != shades[0])
        yy, xx = np.nonzero(body)
        if not xx.size:
            continue
        if end == size and not (icon == shades[0]).any() and not np.isin(icon[body], pen).all():
            return True
        # Repeated geometric bullets and solid pictograms have a symmetric
        # silhouette and a cast independent of the word next to them.
        mark = body[yy.min():yy.max()+1, xx.min():xx.max()+1]
        if (mark.sum() * 3 >= mark.size and np.array_equal(mark, mark[:, ::-1])
                and (np.array_equal(_cast_shadow(body), icon == shades[0])
                     or (end == size and np.unique(icon[body]).size > 2))):
            return True
    return False


def _include_sprites(tile, ink, cells):
    """An inline cell must be distinct from the text on otherwise solid paper."""
    pen = np.unique(tile[ink])
    if len(pen) == 1:
        # Repeated inline pictograms may share both ink and cast with
        # the caption. Verify every pixel of that same two-layer drawing.
        body = tile == pen[0]
        cast = _cast_shadow(body)
        paper = tile[~(body | cast)]
        if (cast.any() and paper.size and not np.ptp(paper) and not np.ptp(tile[cast])
                and paper[0] != tile[cast][0] and all(body[:, x:x+w].any() for x, w in cells)):
            for x, width in cells:
                ink[:, x:x+width] = body[:, x:x+width]
            return True
    free = ~ink
    for x, width in cells:
        free[:, x:x + width] = False
    paper = np.unique(tile[free])
    if len(paper) != 1:
        return False
    for x, width in cells:
        patch = tile[:, x:x + width]
        if not (patch == paper[0]).any() or np.isin(patch[patch != paper[0]], pen).all():
            return False
        ink[:, x:x + width] = patch != paper[0]
    return True


def _styled_text(parts, samples, advances, tables):
    """Apply source palette changes and number inline art across the entire block."""
    atlas, styles, custom = _sample_style_slots(samples, tables)
    lines = []
    active = "0"
    sprite = 0
    for i, (line, _, _, _) in enumerate(parts):
        text = []
        start = 0
        for letter, step in zip(line.letters, advances[i]):
            marker = styles.get((i, start), active)
            if marker != active:
                text.append(f"\\C[{marker}]")
                active = marker
            if letter.variant.char == "\ufffc":
                sprite += 1
                text.append(f"⟦{sprite}⟧")
            else:
                text.append(letter.variant.char.replace("\\", "\\\\"))
            start += step
        lines.append("".join(text))
    return lines, atlas, custom


def _trailing_cast(line, x, bottom, last, paper, outside, shade):
    """Verify a spill using the last ink row, including a clipped cell's lost stroke."""
    if np.ptp(paper) or paper[0] == shade or not np.any(outside == shade):
        return
    cast = np.r_[False, last[:-1]]
    for c in line.letters:
        if c.variant.cropped_bottom and line.top + c.dy + line.size == bottom:
            start = c.hit.left - x + 1
            part = cast[start:c.hit.right-x+1]
            part |= np.frombuffer(c.variant.cropped_bottom, bool, count=len(part))
    if np.array_equal(outside, np.where(cast, shade, paper)):
        return cast


def _region(parts, pixels, palette, tables, *, align="left", pitch=16):
    """Serialize only verified fields. Blank space between lines is checked too."""
    x = min(part[1][0] for part in parts)
    right = max(part[1][2] for part in parts)
    if align == "center":
        x = min(x, pixels.shape[1] - right)
        right = pixels.shape[1] - x
    y, bottom = parts[0][1][1], parts[-1][1][3]
    placement = [x, y, right, bottom]
    size, first = parts[0][0].size, parts[0][3]
    width, height = right - x, bottom - y
    source = pixels[y:bottom, x:right]
    # The on-disk layout stores a 16-row tile per line. Physical spacing
    # can be tighter, or the source baseline can vary by a pixel.
    ink = np.zeros((len(parts) * 16, width), bool)
    shadow = np.zeros_like(ink)
    base = source.copy()
    baselines = []
    samples, advances, offsets, sprites = [], [], [], []
    for i, (line, box, mask, plate) in enumerate(parts):
        l, t, r, b = box
        if (
            line.size != size
            or plate.shade != first.shade
            or plate.inner_shadow != first.inner_shadow
            or plate.outline != first.outline or plate.source_only != first.source_only
            or (plate.protected and len(parts) > 1)
        ):
            return
        left, stop = l - x, r - x
        baselines.append(t - y)
        band = slice(t - y, b - y)
        if len(parts) > 1 and (
            not same_tone(base[band, :left], plate.pixels[:, :1], palette)
            or not same_tone(base[band, stop:], plate.pixels[:, -1:], palette)
        ):
            return
        slot = slice(i * 16, i * 16 + b - t)
        ink[slot, left:stop] = mask
        shadow[slot, left:stop] = plate.shadow
        base[band, left:stop] = plate.pixels
        # A cast can spill into the leading after any line. Verify the
        # complete scanline before extending erasure; keep the pen fixed.
        next_top = parts[i+1][1][1] if i+1 < len(parts) else len(pixels)
        if (plate.shade is not None and not plate.outline and not plate.source_only
                and b < next_top and b-t < pitch):
            cast = _trailing_cast(line, x, b, ink[slot.stop-1], base[b-y-1], pixels[b, x:right], plate.shade)
            if cast is not None:
                shadow[slot.stop] = cast
                if b == bottom:
                    bottom += 1
                    height += 1
                    source = pixels[y:bottom, x:right]
                    base = np.vstack((base, base[-1]))
                else:
                    base[b-y] = base[b-y-1]
                b += 1
        if i + 1 < len(parts):
            gap = source[b-y:parts[i+1][1][1]-y]
            if not same_tone(gap, gap[:, :1], palette):
                return
        offsets.append(left)
        starts = (
            [0]
            + [max(c.origin, prev.hit.right) - x for prev, c in pairwise(line.letters)]
            + [stop]
        )
        advances.append(np.diff(starts).tolist())
        for letter, start, end in zip(line.letters, starts, starts[1:]):
            if letter.variant.char == "\ufffc":
                sprites.append([start, end - start] if len(parts) == 1 else [start, end - start, i])
                continue
            yy, xx = np.nonzero(ink[slot, start:end])
            if yy.size:
                samples.append((i, start, yy, xx, palette[source[t - y + yy, start + xx]]))

    lines, atlas, custom = _styled_text(parts, samples, advances, tables)
    bounds = [x, y, right, bottom]
    indices = np.minimum(np.add.outer(baselines, np.arange(16)).ravel(), height - 1)
    row = {
        "x": x,
        "y": y,
        "width": width,
        "height": height,
        "kind": "fixed",
        "text": "\n".join(lines),
        "advances": advances,
        "spills": {},
        "ink": _pack_mask(ink),
        "ink_palette": _pack_pixels(source[indices][ink]),
        "atlas": atlas,
        "styles": custom,
        "background": _pack_pixels(base[indices]),
        "shadow": first.shade,
        "limits": bounds,
        "placement": {"align": align, "bounds": placement},
    }
    if pitch != 16:
        row["row_pitch"] = pitch
    if len(parts) == 1 and size == 10:
        placement[1] += line.box[3] - line.top - size
    if len(parts) == 1 and parts[0][0].strip:
        row["slot_width"] = parts[0][0].column_end - x
    elif len(parts) == 1 and parts[0][0].column_end is not None:
        row["preserve_right_margin"] = True
    if any(start != i * pitch for i, start in enumerate(baselines)):
        row["source_baselines"] = baselines
        row["source_background"] = _pack_pixels(base)
    if align == "left" and any(offsets):
        row["placement"]["row_indents"] = offsets
    if first.protected:
        row["preserved_pixels"] = first.protected
    if any(part[3].sampled_repeat for part in parts):
        row["sampled_repeat"] = True
    if first.shade is not None:
        row["source_shadow"] = _pack_mask(shadow)
        if first.source_only:
            row["source_shadow_only"] = True
        original = source[indices][shadow]
        if np.any(original != first.shade):
            row["source_shadow_colors"] = _pack_pixels(original)
    if first.outline:
        row["outline"] = first.outline
        if first.inner_shadow is not None:
            row["inner_shadow"] = first.inner_shadow
    if sprites:
        row["inline_art"] = sprites
    elif {c.variant.bold for line, *_ in parts for c in line.letters if c.hit.shape.anchor} == {True}:
        row["bold"] = True
    if size != 12:
        row["font_size"] = size
    if atlas is None and len(custom) == 1:
        row["source_default_style"] = next(iter(custom))
    return row


def _clipped_initial(line, pixels, alpha):
    """Recognise an incomplete first cell only with its original shadow intact."""
    size = line.size
    offset = line.letters[0].origin - size
    face = line.letters[0].variant.face
    if (line.top or len(pixels) != size or (offset < size and offset != -1) or face not in (2, 4)
            or len(line.letters) < 2 or line.letters[-1].end > pixels.shape[1]
            or any(c.origin != offset + i * size or c.variant.face != face or c.variant.advance != size
                   for i, c in enumerate(line.letters, 1))):
        return
    start = max(0, offset)
    width = line.letters[0].origin - start
    box = start, 0, line.letters[-1].end, size
    tile = pixels[:, start:box[2]]
    ink = _ink(line, box)
    shadow = _cast_shadow(ink)
    shades = tile[shadow]
    visible = ~(ink | shadow)
    visible[:, :width] = False
    paper = tile[visible]
    if not paper.size or np.ptp(paper) or not shades.size or np.ptp(shades) or shades[0] == paper[0]:
        return
    first = tile[:, :width]
    mask = (first != paper[0]) & (first != shades[0])
    shadow[:, :width] = first == shades[0]
    key = face, (mask.astype(np.uint8) + shadow[:, :width].astype(np.uint8) * 2).tobytes()
    char = font_index().initials.get(key)
    if not char or not np.isin(first[mask], tile[ink]).all():
        return
    ink[:, :width] = mask
    if np.isin(tile[ink], (paper[0], shades[0])).any() or alpha[tile[ink]].any():
        return
    prefix = joining.spacer(start, width, face, size, char)
    return (line._replace(letters=(prefix, *line.letters)), box, ink,
            Plate(np.full_like(tile, paper[0]), int(shades[0]), shadow, 0))


def _without_prefix(line, pixels):
    # Prefixes remain on the original image, outside the writable region.
    prefix = re.match(r"(?:[◆●■←→↑↓]+|[A-Za-zＡ-Ｚａ-ｚ]{1,6}(?:[:：](?!\d)|[+＋](?=[←↑→↓])))", line.text)
    protected = max(0, line.column_start)
    if len(line.letters) > 1 and line.text.startswith((":", "：")) and line.box[0] > line.size:
        protected = max(protected, line.letters[0].hit.right)
        line = line._replace(letters=line.letters[1:])
    elif prefix:
        protected = max(protected, line.letters[prefix.end() - 1].hit.right)
        line = line._replace(letters=line.letters[prefix.end() :])
    elif (len(pixels) == line.size and len(line.letters) > 1 and unicodedata.category(line.text[0]).startswith("P")
          and line.letters[0].origin >= line.size // 2 and line.letters[0].hit.right <= line.size < line.letters[1].origin
          and not np.ptp(pixels[:, line.size:line.letters[1].origin])
          and np.unique(pixels[:, :line.size]).size > 3):
        # A stroke inside a multicolour icon can resemble punctuation.
        protected = line.size
        line = line._replace(letters=line.letters[1:])
    elif line.text.startswith(("・", "･")) and len(line.letters) > 1:
        mark, following = line.letters[:2]
        # The same printed dot can have different bearings in the
        # proportional and fixed faces. A bold pass adds one ink column.
        if not any(mark.hit.left - v.bearing + v.advance + v.bold == following.origin
                   for v in mark.hit.shape.variants if v.char in ("・", "･")) and mark.end != following.origin:
            protected = mark.hit.right
            line = line._replace(letters=line.letters[1:])
    return line, protected


def _prove_line(line, pixels, palette, occupied, alpha, pending=None, tables=()):
    line, protected = _without_prefix(line, pixels)
    if not _substantial(line) or _crosses_baseline(line, pixels):
        return
    h, w = pixels.shape
    l, top, r, end = line.box
    first, last = line.letters[0], line.letters[-1]
    # Measure from the ink outwards. The nominal cell may cross a panel
    # border or extend off the canvas, especially for opening punctuation.
    band = pixels[max(0, top):end]
    left = max(protected, first.origin)
    limit = min(line.column_end or w, w)
    right = min(limit, max(r + 1, last.end))
    if line.column_start and line.text.startswith("【") and line.text.endswith("】"):
        # A closed tag owns no part of the cursor in its trailing bearing.
        if right > r+1 and np.ptp(band[:, r+1:right]):
            right = r+1
        line = line._replace(column_end=right)
    for col in range(l - 1, left - 1, -1):
        if not np.isin(band[:, col], band[:, col + 1]).any():
            left = col + 1
            break
    for col in range(r, right):
        if not np.isin(band[:, col], band[:, max(l, col-2):col]).any():
            right = col
            break
    cells = [(c.origin - left, c.variant.advance) for c in line.letters if c.variant.char == "\ufffc"]
    # Prefer a fully witnessed rim over its interior, which can look like plain paper.
    for outline in ((0,) if cells else (2, 1, 0)):
        if outline:
            box = (
                max(protected, l - outline),
                max(0, top - outline),
                min(limit, r + outline),
                min(h, end + outline - 1),
            )
        else:
            box = left, max(0, top), right, min(h, end)
        x, y, stop, bottom = box
        if bottom - y < 8 or any(
            x < rr and ll < stop and y < bb and tt < bottom for ll, tt, rr, bb in occupied
        ):
            continue
        ink = _ink(line, box)
        if ink is None:
            continue
        tile = pixels[y:bottom, x:stop]
        if alpha[tile[ink]].any():
            continue
        if _adjacent(pixels, box, ink, line.size, protected, line.column_end) and (
            outline or not _icon_edge(pixels[y:bottom], x, line.size, ink, stop)
            or _adjacent(pixels, box, ink, line.size, x, line.column_end)
        ):
            continue
        if cells and (len(tile) != line.size or not _include_sprites(tile, ink, cells)):
            return
        plate = prove_background(pixels, box, ink, palette, outline=outline, tables=tables)
        if plate is None and not outline and not cells and not np.ptp(tile[ink]):
            # A clipped side bearing can retain part of the original
            # edge stroke. It must touch the proven pen in one column.
            pen = tile == tile[ink][0]
            yy, xx = np.nonzero(pen & ~ink)
            if (len(yy) and not np.ptp(xx) and yy[-1]-yy[0]+1 == len(yy)
                    and ink[max(0, yy[0]-1):yy[-1]+2, max(0, xx[0]-1):xx[0]+2].any()):
                ink = pen
                plate = prove_background(pixels, box, ink, palette, tables=tables)
        if plate is not None:
            if not outline and plate.shade is not None and any(c.hit.shape.clipped for c in line.letters):
                # Cropping can also remove the outer column of the cast.
                # Its interior must still support the surviving strokes.
                missing = _cast_shadow(ink) & ~plate.shadow
                if any(c.hit.shape.clipped and missing[:, c.hit.left-x+1:c.hit.right-x].any()
                       for c in line.letters):
                    return
            return line, box, ink, plate
        if (
            not outline
            and pending is not None
            and len(line.letters) > 1
            and _balanced(line.text, quotes=True)
        ):
            band = ExposedBand.measure(pixels, palette, box, ink)
            if band is not None:
                pending.append(PendingField(line, box, ink, band))


def _banner(proof, pixels, palette, tables):
    """Only layout uses the end caps of a resizable strip, after text verification."""
    line, box, ink, plate = proof
    left, top, right, bottom = box
    if (
        line.size != 12
        or "\ufffc" in line.text
        or plate.outline
        or plate.protected
        or pixels.shape != (32, right + 8)
        or (left, top, bottom) != (8, 10, 22)
    ):
        return
    paper = pixels[8:24, left:right].copy()
    if np.ptp(paper[[0, 1, -2, -1]], axis=1).any():
        return
    paper[2:-2] = plate.pixels
    pad = ((2, 2), (0, 0))
    plate = plate._replace(pixels=paper, shadow=np.pad(plate.shadow, pad))
    row = _region([(line, (left, 8, right, 24), np.pad(ink, pad), plate)], pixels, palette, tables)
    del row["kind"]  # Compare the end caps of the entire family before enabling resizing.
    return row


def _text_grid(pixels, lines):
    """Find the complete ink bands on a centred caption or a compact panel.

    Use the visible rows, independently of recognition. A missing row must
    not turn the rest of the paragraph into separate translation entries.
    """
    h, w = pixels.shape
    size = lines[0].size
    if h <= size * 2 or h > w or w < 3 * size:
        return
    centered = h > 32 and not np.ptp(pixels[[0, -1]]) and not np.ptp(pixels[:, [0, -1]])
    compact = h <= 3 * size and not np.ptp(pixels[0])
    if not (compact or centered) or not any(_substantial(line) for line in lines):
        return
    if any(line.size != size or line.column_end or line.top < 0 or line.box[3] != line.top + size
           or line.box[3] > h or re.search(r"[\ufffc:：◆★※［］\[\]]", line.text)
           or ("【" in line.text and "】" in line.text) for line in lines):
        return
    # Ignore the bevel of a shallow panel. Uniform scanlines can be
    # horizontal rules, but cannot constitute a row of glyphs.
    body = pixels[:, size // 2:w - size // 2] if compact else pixels
    yy = np.flatnonzero(np.ptp(body, axis=1))
    if not len(yy) or abs(int(yy[0] + yy[-1]) + 1 - h) > size // 2:
        return
    bands = np.split(yy, np.flatnonzero(np.diff(yy) > (1 if compact else 2)) + 1)
    if (any(not size // 2 <= len(b) <= size + 1 for b in bands)
            or any(not size <= b[0] - a[0] <= 18 for a, b in pairwise(bands))):
        return
    compact = compact and len(bands) == 2 and bands[1][0] - bands[0][0] < 16
    for band in bands:
        xs = np.flatnonzero(np.any(np.diff(body[band], axis=1), axis=0))
        if xs[-1] - xs[0] < size:
            return
        centered = centered and abs(int(xs[0] + xs[-1]) + 2 - body.shape[1]) <= size
        compact = compact and xs[0] <= 2
    tops = sorted({line.top for line in lines})
    if centered and len(bands) > 1:
        prose = {line.top for line in lines if re.search("[ぁ-ゖ]", line.text)}
        centered = len(prose) * 2 >= len(tops)
    if not (centered or compact) or (centered and any(re.search("[→←↑↓]", line.text) for line in lines)):
        return
    if len(tops) != len(bands) or any(abs(b[0] - y) > 2 for b, y in zip(bands, tops)):
        return []
    steps = [b - a for a, b in pairwise(tops)]
    if any(step <= size or step > 17 for step in steps) or (compact and steps[0] >= 16):
        return
    return joining.text_rows(lines), "left" if compact else "center", min(16, max(steps, default=16))


def _end_ornament(line, band, paper, pen):
    """Keep a complete decorative cell only when it accounts for the end of a centred row."""
    last = line.letters[-1]
    known = unicodedata.category(last.variant.char) == "So"
    start = last.origin if known else last.end
    end = start + line.size
    if (start < 0 or end > band.shape[1] or abs(line.box[0] + end - band.shape[1]) > 2
            or (band[:, end:] != paper).any()):
        return
    cell = band[:line.size, start:end]
    mark = cell == pen
    if not mark.any() or not np.array_equal(_cast_shadow(mark), (cell != paper) & ~mark):
        return
    # Never promote a clipped word or an arbitrary unknown glyph. An
    # unlabelled pictogram needs a dense, symmetric body and an intact cast.
    body = mark[:, :-1]
    if not known and (body.sum() * 2 < body.size or not np.array_equal(body, body[:, ::-1])):
        return
    sprite = joining.spacer(start, line.size, last.variant.face, line.size, "\ufffc")
    letters = line.letters[:-1] if known else line.letters
    return line._replace(letters=(*letters, sprite)), end, mark


def _caption(lines, pixels, alpha):
    """Verify the entire centred caption, including punctuation and the last row of shadow."""
    h, w = pixels.shape
    paper = pixels[0, 0]
    size = lines[0].size
    remaining = np.any(pixels != paper, axis=1)
    for line in lines:
        remaining[line.top:line.top + size + 1] = False
    if remaining.any():
        return []
    parts = []
    for line in lines:
        top = line.top
        bottom = min(h, top + size + 1)
        band = pixels[top:bottom]
        columns = np.flatnonzero(np.any(band != paper, axis=0))
        if not columns.size or abs(int(columns[0] + columns[-1]) + 1 - w) > size:
            return []
        x, r = int(columns[0]), int(columns[-1]) + 1
        if x > line.box[0] or r < line.box[2]:
            return []
        ink = _ink(line, (x, top, r, bottom))
        tile = band[:, x:r]
        if ink is None or _crosses_baseline(line, pixels):
            return []
        pen = tile[ink]
        if not pen.size or paper in pen or alpha[pen].any():
            return []
        if size == 12 and len(lines) > 1 and not np.ptp(pen):
            art = _end_ornament(line, band, paper, pen[0])
            if art:
                line, end, mark = art
                if end > r:
                    ink = np.pad(ink, ((0, 0), (0, end - r)))
                    r = end
                    tile = band[:, x:r]
                ink[:size, -size:] = mark
        shadow = (tile != paper) & ~ink
        cast = _cast_shadow(ink)
        # A clipped cast may omit pixels. A detached stroke is not a cast.
        if shadow.any():
            shade = int(tile[shadow][0])
            if np.ptp(tile[shadow]) or shade in pen or (shadow & cast).sum() * 2 < cast.sum():
                return []
            if np.any(shadow & ~cast & ~_cast_shadow(shadow & cast)):
                return []
        else:
            shade = None
        plate = Plate(np.full_like(tile, paper), shade, shadow, 0)
        parts.append((line, (x, top, r, bottom), ink, plate))
    return parts


def _block_fields(candidates, pixels, palette, tables, alpha):
    block = _text_grid(pixels, candidates)
    if not block:
        return block
    lines, align, pitch = block
    if not lines or not _balanced("".join(line.text for line in lines), quotes=True):
        return []
    if align == "center":
        parts = _caption(lines, pixels, alpha)
    else:
        parts = [_prove_line(line, pixels, palette, (), alpha, tables=tables) for line in lines]
    if not parts or not all(parts):
        return []
    region = _region(parts, pixels, palette, tables, align=align, pitch=pitch)
    if region:
        return [region]
    # Even with two complete lines, the margin of the shorter one
    # can contain artwork. Keep their individual proofs in that case.
    return None if align == "left" else []


def transparency_mask(transparency, mode=None):
    alpha = np.zeros(256, bool)
    # Indexed RM pictures ignore nonzero PNG transparency keys.
    if isinstance(transparency, int) and (mode != "P" or not transparency):
        alpha[transparency] = True
    elif isinstance(transparency, bytes):
        alpha[: len(transparency)] = np.frombuffer(transparency, np.uint8) != 255
    return alpha


def _quoted_parts(proved):
    # A space before a highlighted value is not spare width. The surrounding
    # quotation witnesses completeness without joining across the reserved slot.
    indexes = set()
    for i, (first, (x, y, right, _), *_) in enumerate(proved[:-2]):
        if not first.text.startswith(("「", "『")) or _balanced(first.text, quotes=True):
            continue
        middle, (left, t, _, _), *_ = proved[i+1]
        last, (end_x, end_y, _, _), *_ = proved[i+2]
        if (t == y and left - right >= first.size // 2 and first.size <= end_y - y <= first.size * 2
                and abs(end_x - x) <= first.size * 2 and last.text.endswith(("」", "』"))
                and _balanced(first.text + middle.text + last.text, quotes=True)):
            indexes.update((i, i+1, i+2))
    return indexes


def _prove_rows(lines, pixels, palette, tables, alpha, existing, sheet, pending):
    """Measure complete rows, including unread cells needed for paragraph boundaries."""
    occupied = [(r["x"], r["y"], r["x"] + r["width"], r["y"] + r["height"]) for r in existing]
    proved = []
    for line in lines:
        result = None
        if len(lines) == 1 and not existing and not sheet and joining.UNKNOWN not in line.text:
            result = _clipped_initial(line, pixels, alpha)
        if not result:
            share = pending if joining.UNKNOWN not in line.text else None
            result = _prove_line(line, pixels, palette, occupied, alpha, share, tables)
        if not result and (trimmed := joining.without_art(line, pixels)):
            result = _prove_line(trimmed, pixels, palette, occupied, alpha, tables=tables)
        if not result and len(lines) > 1:
            measured = joining.unresolved(line, pixels)
            if measured is not line:
                result = _prove_line(measured, pixels, palette, occupied, alpha, tables=tables)
        if result:
            occupied.append(result[1])
            proved.append(result)
    if (proved or pending) and (face := decoration.control_surface(pixels, palette)) is not None:
        if pending:
            pending.clear()
        proved = [p for p in proved if decoration.independent_value(pixels, p[1], p[3].pixels, face)]
    elif len(proved) > 1 and not existing and not sheet:
        proved.extend(_grid_labels(proved, pixels, palette, alpha, occupied))
    proved.sort(key=lambda p: (p[1][1], p[1][0]))
    return proved


def _panel_groups(proved, grouped, pixels):
    """Recover unpunctuated blocks within one panel, never across columns or list markers."""
    taken = {i for group in grouped.values() for i in group}
    counts = Counter(box[1] for _, box, _, _ in proved)
    columns = {}
    for _, (x, y, _, bottom), _, _ in proved:
        columns[x] = columns.get(x, (y,))[0], bottom
    runs = []
    previous = panel = None
    for i, (line, (_, y, _, _), _, _) in enumerate(proved):
        text = line.text
        if (i in taken or counts[y] != 1 or line.column_end or line.column_start or len(text) < 3
                or re.search(r"[:：=＝〔〕【】「」『』。！？・●◆★※→←↑↓]", text) or joining.UNKNOWN in text):
            previous = None
            continue
        if previous is not None and y - previous == 16 and panel == _panel(proved[i], pixels, continuation=True):
            runs[-1][1].append(i)
        else:
            panel = _panel(proved[i], pixels)
            if panel:
                runs.append((panel, [i]))
        previous = y if panel else None

    for (left, end), group in runs:
        if len(group) < 2:
            continue
        boxes = [proved[i][1] for i in group]
        starts = [box[0] for box in boxes]
        if max(starts) - min(starts) > 2:
            if len(group) == 2 and all(abs(x + r - pixels.shape[1]) <= 2 for x, _, r, _ in boxes):
                yield group, "center"
            continue
        # A list can fill the same panel as prose. An isolated stretch
        # inside a longer column is not a paragraph, nor are names with
        # just a single linking kana on each row.
        top, bottom = columns[starts[0]]
        if bottom - top > end - left or max(r - x for x, _, r, _ in boxes) * 3 < 2 * (end - left):
            continue
        text = [proved[i][0].text for i in group]
        if (all(len(s) >= 5 and re.search("[ぁ-ゖ]", s) for s in text)
                and any(re.search("[ぁ-ゖ]{2}", s) for s in text)):
            yield group, "left"


def fields(pixels, palette, lines, tables, *, transparency=None, existing=(), sheet=False, pending=None, mode=None):
    """Group rows on the original frame before deciding which readings can be exported."""
    alpha = transparency_mask(transparency, mode)
    if lines and not existing and not sheet:
        regions = _block_fields(lines, pixels, palette, tables, alpha)
        if regions is not None:
            return regions
    lines = [field for line in lines for field in joining.field_lines(line, pixels)]
    proved = _prove_rows(lines, pixels, palette, tables, alpha, existing, sheet, pending)
    vertical = {} if sheet or existing else _vertical_runs(proved, pixels)
    proved = [p for p in proved if p[1] in vertical or _short_label(p, proved, pixels)]
    if (proved and joining.interrupted(lines)
            and (len(proved) < len(lines) or any(joining.UNKNOWN in p[0].text or not _balanced(p[0].text)
                                                 for p in proved))):
        return []
    if not sheet and not existing and len(proved) == 1 and _balanced(proved[0][0].text, quotes=True):
        banner = _banner(proved[0], pixels, palette, tables)
        if banner:
            return [banner]
    rows = [(box[0], box[1], line.text) for line, box, _, _ in proved]
    quoted = _quoted_parts(proved)
    groups = {} if existing else {g[0]: g for g in joining.paragraphs(rows)}
    alignment = {}
    if not existing and len(proved) > 1:
        for group, align in _panel_groups(proved, groups, pixels):
            groups[group[0]] = group
            alignment[group[0]] = align
    regions = []
    used = set()
    for i, proof in enumerate(proved):
        if i in quoted:
            row = _region([proof], pixels, palette, tables)
            if i+1 < len(rows) and rows[i+1][1] == rows[i][1]:
                row["preserve_right_margin"] = True
            elif rows[i-1][1] == rows[i][1]:
                row["preserve_left_margin"] = True
            regions.append(row)
            continue
        if column := vertical.get(proof[1]):
            if proof is column[0]:
                row = _region(column, pixels, palette, tables, pitch=column[1][1][1]-column[0][1][1])
                row.update(vertical=True, preserve_right_margin=True)
                regions.append(row)
            continue
        if i in used:
            continue
        group = groups.get(i)
        if group and used.isdisjoint(group):
            text = "".join(rows[j][2] for j in group)
            end = group[-1]
            # Some source notes omit a closing parenthesis. Keep the
            # literal spelling only when the next item and clear tail
            # independently establish the boundary.
            complete = _balanced(text) or (
                text.startswith("・") and _balanced(text + ")") and end+1 < len(rows)
                and rows[end+1][1] - rows[end][1] == 16 and rows[end+1][2].startswith(("・", "【", "★"))
                and _empty_tail(proved[end], pixels)
            )
            pitch = rows[group[1]][1] - rows[i][1]
            block = complete and _region([proved[j] for j in group], pixels, palette, tables,
                                         align=alignment.get(i, "left"), pitch=pitch)
            if block:
                regions.append(block)
                used.update(group)
                continue
        # An unmatched quotation can be the surviving half of a longer line.
        if _complete(proof, pixels):
            regions.append(_region([proof], pixels, palette, tables))
    return regions


def _uncovered(lines, regions):
    """Keep unproved columns even when another field intersects the row."""
    for line in lines:
        x, y, right, _ = line.box
        covered = [(r["x"], r["x"] + r["width"]) for r in regions
                   if r["x"] < right and x < r["x"] + r["width"]
                   and r["y"] <= y + line.size // 2 < r["y"] + r["height"]]
        if not covered:
            if _substantial(line):
                yield line
        elif not any(l <= x and right <= r for l, r in covered):
            for visible, run in groupby(line.letters, lambda c, spans=covered: not any(
                    l <= (c.hit.left + c.hit.right) // 2 < r for l, r in spans)):
                if visible:
                    part = tuple(run)
                    if any(c.hit.shape.anchor for c in part):
                        yield line._replace(letters=part)


def _unread(lines, regions, scale, pixels):
    """Keep locations for review, never speculative text in the translation catalog."""
    for r in regions:
        if joining.UNKNOWN in r["text"]:
            x, y = r["x"], r["y"]
            yield {"box": [v * scale for v in (x, y, x+r["width"], y+r["height"])],
                   "text": COLOR.sub("", r["text"]), "size": r.get("font_size", 12),
                   "scale": scale, "blocking": True, "reason": "reading"}
    for line in _uncovered(lines, regions):
        x, y, right, bottom = line.box
        line = joining.unresolved(line, pixels)
        anchors = sum(c.hit.shape.anchor for c in line.letters)
        item = {"box": [max(0, v * scale) for v in (x, y, right, bottom)], "text": line.text,
                "size": line.size, "scale": scale}
        if joining.UNKNOWN in line.text or anchors >= 3:
            item["blocking"] = True
            item["reason"] = "reading" if joining.UNKNOWN in line.text else "incomplete"
        yield item


def raster(image, *, whole):
    indexed = _indexed(image)
    if indexed is None:
        return
    pixels = np.asarray(indexed)
    palette = _palette(indexed)
    scale = 1
    if whole and not any(d % 2 for d in pixels.shape):
        small = pixels[::2, ::2]
        if (
            np.array_equal(small, pixels[1::2, ::2])
            and np.array_equal(small, pixels[::2, 1::2])
            and np.array_equal(small, pixels[1::2, 1::2])
        ):
            pixels, scale = small, 2
    return pixels, palette, scale, indexed.info.get("transparency")


def recognize(image, tables, *, existing=(), sheet=False, pending=None, review=None):
    source = raster(image, whole=not (sheet or existing))
    if source is None:
        return
    pixels, palette, scale, transparency = source
    candidates = list(joining.candidates(locate(pixels, palette), pixels))
    # Cross-image evidence is limited to a whole, isolated, opaque line.
    share = (
        pending is not None
        and len(candidates) == 1
        and image.mode == "P"
        and scale == 1
        and "transparency" not in image.info
        and not existing
        and not sheet
    )
    regions = fields(
        pixels,
        palette,
        candidates,
        tables,
        existing=existing,
        sheet=sheet,
        pending=pending if share else None,
        transparency=transparency, mode=image.mode,
    )
    if regions and any(r.get("sampled_repeat") for r in regions):
        # A map visible through a dialogue window can repeat under just a
        # name or a syllable. Verify the surface across the text column.
        missing = list(_unread(candidates, regions, scale, pixels))
        regions = [r for r in regions if not r.get("sampled_repeat") or not any(
            h.get("blocking") and abs(h["box"][0] - r["x"] * scale) <= h["size"] * scale
            and abs(h["box"][1] - r["y"] * scale) <= h["size"] * 2 * scale for h in missing)]
    if review is not None:
        review.extend(_unread(candidates, regions, scale, pixels))
    regions = [r for r in regions if joining.UNKNOWN not in r["text"]]
    if regions:
        return image, scale, regions
