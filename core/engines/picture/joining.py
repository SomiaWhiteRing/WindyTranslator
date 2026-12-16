"""Resolve glyph alternatives and group lines by their physical coordinates."""

import re
import unicodedata
from bisect import bisect_right
from collections import Counter, defaultdict
from itertools import groupby, pairwise
from typing import NamedTuple

import numpy as np

from core.engines.rm_small_text import Hit, Shape, Variant, font_index, measured_cell

BUTTON = re.compile(r"[\[［][^\[\]［］]+[\]］]")
ENUMERATOR = re.compile(r"[A-ZＡ-Ｚ0-9０-９][.．、)）]")
UNKNOWN = "\ufffd"  # Outside the source faces. A literal □ is a valid command symbol.


class Letter(NamedTuple):
    hit: Hit
    variant: Variant
    dy: int = 0

    @property
    def origin(self):
        return self.hit.left - self.variant.bearing

    @property
    def end(self):
        return self.origin + self.variant.advance


class Line(NamedTuple):
    top: int
    size: int
    letters: tuple[Letter, ...]
    column_end: int | None = None
    column_start: int = 0
    strip: bool = False

    @property
    def box(self):
        bottom = self.top + max(c.hit.shape.height + c.dy for c in self.letters)
        return self.letters[0].hit.left, self.top, self.letters[-1].hit.right, bottom

    @property
    def text(self):
        return "".join(c.variant.char for c in self.letters)


def _disjoint(hits):
    """Weighted interval scheduling. Prefer a detailed match over its fragments."""
    candidates = sorted(hits, key=lambda h: (h.right, h.left, h.shape.columns))
    ends = [hit.right for hit in candidates]
    costs = [0]
    back = []
    for i, hit in enumerate(candidates):
        j = bisect_right(ends, hit.left, 0, i)
        value = costs[j] + hit.shape.area**2 + 15 * hit.shape.anchor
        back.append(j if value > costs[-1] else None)
        costs.append(max(value, costs[-1]))
    row = []
    i = len(back)
    while i:
        i -= 1
        if back[i] is not None:
            row.append(candidates[i])
            i = back[i]
    return reversed(row)


def _variants(part):
    """Select the path with consistent advances and the fewest face changes."""
    costs = {v: 0 for v in part[0].shape.variants}
    trace = []
    for prev, hit in pairwise(part):
        step = {}
        for v in hit.shape.variants:
            distance = hit.left - v.bearing - prev.left
            step[v] = min(
                (
                    (cost + min(6, abs(distance + p.bearing - p.advance)) + 2 * (p.face != v.face)
                     + 4 * (p.bold != v.bold), p)
                    for p, cost in costs.items()
                ),
                key=lambda pair: pair[0],
            )
        trace.append(step)
        costs = {v: cost for v, (cost, _) in step.items()}
    path = [min(costs, key=costs.get)]
    for step in reversed(trace):
        path.append(step[path[-1]][1])
    letters = list(map(Letter, part, reversed(path)))
    # Resolve homographs only among readings of the very same pixels.
    # Keep the measured bearing and advance even when the spelling changes.
    text = "".join(c.variant.char for c in letters)
    for i, letter in enumerate(letters):
        char = letter.variant.char
        if (char not in "０OＯ‖｡､х" and not "Α" <= char <= "Я"
                and not "Ａ" <= char <= "ｚ"):
            continue
        choices = {v.char for v in letter.hit.shape.variants}
        before = text[i - 1] if i else ""
        after = text[i + 1:i + 2]
        if char in "０OＯΟО":
            if before.isdecimal() or after.isdecimal() or before in ("+", "＋", "-", "－"):
                prefer = "０0"
            elif before.isascii() and before.isalpha() and after.isascii() and after.isalpha():
                prefer = "OＯ"
            else:
                prefer = "Ｏ" if char in "ΟО" else char
        elif "Ａ" <= char <= "ｚ" and any(c.isascii() and c.isalpha() for c in before + after):
            prefer = unicodedata.normalize("NFKC", char)
        elif char == "х" and after.isdecimal():
            prefer = "×"
        elif "А" <= char <= "Я" and any(c.isdecimal() for c in choices) and not re.search("[А-Я]", before + after):
            prefer = sorted(c for c in choices if c.isdecimal())
        elif char == "‖":
            prefer = "Ⅱ"
        elif char in "｡､":
            prefer = unicodedata.normalize("NFKC", char)
        else:
            # CP932 contains identical Latin, Greek and Cyrillic capitals.
            # Prefer the Latin spelling of an acronym embedded in Japanese.
            prefer = sorted((c for c in choices if "Ａ" <= c <= "Ｚ" or "A" <= c <= "Z"), reverse=True)
        alias = next((c for c in prefer if c in choices), char)
        if alias != char:
            letters[i] = letter._replace(variant=letter.variant._replace(char=alias))
    return tuple(letters)


def spacer(x, width, face, size, char="　"):
    space = Variant(face, char, 0, width)
    return Letter(Hit(x, x, Shape(size, b"", (space,), 0, False)), space)


def _observed(x, mask, variant):
    columns = (1 << np.arange(len(mask), dtype=np.uint16)) @ mask
    shape = Shape(len(mask), columns.astype("<u2").tobytes(), (variant,), int(mask.sum()), False)
    return Letter(Hit(x, x + mask.shape[1], shape), variant)


def _tight_letters(line, pixels):
    """Use the measured space between two letters of a single-colour face.

    Neighbouring glyphs can share a column. Its pixels must be exactly
    the union of both lost edges. A narrow mark cannot start a word.
    """
    if line.top < 0 or line.top + line.size > len(pixels) or len(line.letters) < 2:
        return line
    band = pixels[line.top:line.top+line.size]
    letters = list(line.letters)
    for i in range(len(letters)-2, -1, -1):
        a = letters[i]
        j = i + 1
        if letters[j].variant.char == "　":
            j += 1
        if not a.hit.shape.area or j == len(letters):
            continue
        b = letters[j]
        # A narrow Latin key can share a bitmap with a full-width Greek
        # letter. Only prefer the half-cell reading when the next origin
        # actually rules out a full advance.
        if ("Α" <= a.variant.char <= "Я" and b.origin < a.end
                and a.hit.right - a.hit.left <= line.size // 2 and b.hit.shape.anchor):
            key = measured_cell(a.hit.shape.mask(), line.size // 2)
            if key and key.isascii() and key.isupper():
                letters[i] = a = a._replace(variant=a.variant._replace(char=key))
        x, end = a.hit.right, b.hit.left
        if not b.hit.shape.area or not 0 < end-x <= line.size + 2 or a.variant.face != b.variant.face:
            continue
        mark = band[:, x:end]
        if not np.ptp(mark):
            continue
        pen = band[:, a.hit.left:x][a.hit.shape.mask()[-line.size:] != 0]
        other = band[:, end:b.hit.right][b.hit.shape.mask()[-line.size:] != 0]
        if not len(pen) or np.ptp(pen) or not np.all(other == pen[0]):
            continue
        mask = mark == pen[0]
        if not mask.any():
            continue
        if end == x+1 and a.variant.missing_column > 0 > b.variant.missing_column:
            union = a.variant.missing_column | -b.variant.missing_column
            if int((1 << np.arange(line.size)) @ mask[:, 0]) == union:
                letters[i] = _observed(a.hit.left, np.hstack((a.hit.shape.mask(), mask)), a.variant)
            continue
        if not a.hit.shape.anchor:
            continue
        left, right = np.flatnonzero(mask.any(0))[[0, -1]]
        patch = mask[:, left:right+1]
        if (b.variant.char.isdecimal() and patch.shape[1] <= line.size // 2
                and patch.any(1).sum() >= line.size // 2
                and (char := measured_cell(patch, line.size // 2))):
            v = Variant(a.variant.face, char, 0, line.size // 2)
        elif not b.hit.shape.anchor:
            continue
        elif patch.shape[1] < 3:
            columns = (1 << np.arange(line.size, dtype=np.uint16)) @ patch
            matches = [v for _, shape in font_index().full[line.size].iter(columns.tobytes().decode("utf-16-le"))
                       if len(shape.columns) == columns.nbytes for v in shape.variants if v.char in "、。"]
            if not matches:
                continue
            v = matches[0]._replace(bearing=0)
        elif j > i+1 and (char := measured_cell(patch, line.size)):
            v = Variant(a.variant.face, char, 0, line.size)
        else:
            continue
        letters[i+1:j] = [_observed(x + int(left), patch, v)]
    return line._replace(letters=tuple(letters))


def unresolved(line, pixels):
    """Mark one bounded but unread cell. A matching colour is not a reading."""
    bottom = line.box[3]
    if line.top < 0 or bottom > len(pixels):
        return line
    band = pixels[line.top:bottom]
    letters = list(line.letters)
    if len(band) != line.size:
        # In a raised line a partial body can match an unvoiced kana
        # even though the upper margin contains the rest of the letter.
        for i, (a, b) in enumerate(pairwise(letters)):
            if not a.dy or a.variant.missing_column <= 0 or not b.hit.shape.anchor:
                continue
            left, right = a.hit.left, b.hit.left
            tile = band[:, left:right]
            if right-left > line.size + 2 or np.unique(tile).size != 2:
                continue
            pen = tile[a.dy:a.dy+line.size, :a.hit.right-left][a.hit.shape.mask() != 0]
            if not np.ptp(pen) and np.any(tile[:a.dy] == pen[0]):
                letters[i] = _observed(left, tile == pen[0], Variant(a.variant.face, UNKNOWN, 0, right-left))
                return line._replace(letters=tuple(letters))
        return line
    for i, (a, b) in enumerate(pairwise(letters)):
        if (a.end > b.origin and a.hit.shape.clipped and re.fullmatch("[ｦ-ﾝ]{2}", line.text[i:i+2])
                and i and re.search("[ァ-ヺ]", line.text[:i])):
            left, right = a.hit.left, b.hit.right
            if a.hit.right <= b.hit.left and right-left <= line.size:
                cell = np.zeros((line.size, right-left), bool)
                for v in (a, b):
                    cell[:, v.hit.left-left:v.hit.right-left] = v.hit.shape.mask()
                letters[i:i+2] = [_observed(left, cell, Variant(a.variant.face, UNKNOWN, 0, right-left))]
                return line._replace(letters=tuple(letters))
        if not a.hit.shape.anchor or a.end < a.hit.right:
            continue
        stop = i + 2 if b.variant.char == "　" else i + 1
        if stop >= len(letters):
            continue
        c = letters[stop]
        end = c.origin
        if c.variant.char.isdecimal() and line.size // 2 <= c.hit.left - a.end < line.size:
            end = c.hit.left
        elif not c.hit.shape.anchor or end-a.end not in (line.size // 2, line.size):
            continue
        if end > c.hit.left or c.variant.face != a.variant.face:
            continue
        width = end - a.end
        pens = [band[:, v.hit.left:v.hit.right][v.hit.shape.mask() != 0] for v in (a, c)]
        cell = band[:, a.end:end]
        mark = np.isin(cell, np.intersect1d(*pens))
        if mark.sum() >= 8 and mark.any(1).sum() >= 4 and mark.any(0).sum() >= 3:
            letters[i+1:stop] = [_observed(a.end, mark, Variant(a.variant.face, UNKNOWN, 0, width))]
            return line._replace(letters=tuple(letters))
    return line


def punctuation(line, pixels):
    """Read very small marks only in measured gaps of an established baseline."""
    if line.size == 10:
        line = _tight_letters(line, pixels)
        lift = max(c.hit.shape.height for c in line.letters) - line.size
        if lift:
            letters = tuple(c._replace(dy=c.dy + lift + line.size - c.hit.shape.height) for c in line.letters)
            return line._replace(top=line.top - lift, letters=letters)
        return line
    if line.size != 12 or line.top < 0 or line.top + line.size > len(pixels):
        return line
    band = pixels[line.top:line.top + line.size]
    letters = []
    for i, pen in enumerate(line.letters):
        if pen.variant.char == "　" and pen.variant.advance == line.size and i:
            prev = letters[-1].hit
            colors = band[:, prev.left:prev.right][prev.shape.mask().astype(bool)]
            if colors.size and not np.ptp(colors):
                mark = band[:, pen.origin:pen.end] == colors[0]
                if mark.any():
                    pen = _filled_cell(pen, mark)
        if (pen.variant.char == "O" and letters and letters[-1].variant.char.isdecimal()
                and letters[-1].end == pen.origin and pen.variant.advance == 6
                and measured_cell(pen.hit.shape.mask(), 6) == "0"):
            pen = pen._replace(variant=pen.variant._replace(char="0"))
        letters.append(pen)
        if not pen.hit.shape.area or pen.dy:
            continue
        x = pen.end
        following = line.letters[i+1] if i+1 < len(line.letters) else None
        stop = following.hit.left if following else min(x+2, band.shape[1])
        if x < pen.hit.right or stop <= x or stop - x > line.size:
            continue
        # A period cannot seed a glyph search. The raised dot also occurs
        # a pixel below the nominal baseline on proportional type.
        middle = following and following.origin - x == 6
        period = pen.variant.char in "0123456789%" or (
            following and following.origin - x == 2 and pen.variant.char.isalnum()
        )
        half = following and stop - x == 6 and following.variant.char.isalpha()
        if not half and (pen.variant.face != 3 or not middle and not period):
            continue
        cell = band[:, pen.hit.left:pen.hit.right]
        mark = np.isin(band[:, x:stop], cell[pen.hit.shape.mask() != 0])
        yy, xx = np.nonzero(mark)
        if half and len(yy) >= 8 and (char := measured_cell(mark, 6)):
            variant = Variant(pen.variant.face, char, 0, 6)
            columns = (1 << np.arange(12, dtype=np.uint16)) @ mark
            shape = Shape(12, columns.astype("<u2").tobytes(), (variant,), len(yy), False)
        elif middle and yy.tolist() == [5, 5, 6, 6] and xx.tolist() == [1, 2, 1, 2]:
            variant = Variant(3, "・", 1, 6)
            shape = Shape(12, (3 << 5).to_bytes(2, "little") * 2, (variant,), 4, False)
        elif period and len(yy) == 1 and yy[0] in (9, 10) and xx[0] < 2:
            variant = Variant(3, ".", int(xx[0]), int(xx[0]) + 1)
            shape = Shape(12, (1 << int(yy[0])).to_bytes(2, "little"), (variant,), 1, False)
        else:
            continue
        left = x + variant.bearing
        letters.append(Letter(Hit(left, left + len(shape.columns) // 2, shape), variant))
    return line._replace(letters=tuple(letters))


def _filled_cell(cell, mark):
    """A full-cell gap may contain a stretched glyph or a symmetric pictogram."""
    columns = (1 << np.arange(len(mark), dtype=np.uint16)) @ mark
    left, right = np.flatnonzero(columns)[[0, -1]]
    body = columns[left:right+1]
    if char := measured_cell(mark, len(mark)):
        v = cell.variant._replace(char=char)
        shape = Shape(len(mark), columns.astype("<u2").tobytes(), (v,), int(mark.sum()), False)
        return Letter(Hit(cell.origin, cell.end, shape), v)
    if (len(body) >= len(mark)-1 and np.array_equal(body, body[::-1])
            and mark.any(1).sum() >= len(mark)-1):
        return spacer(cell.origin, len(mark), cell.variant.face, len(mark), "\ufffc")
    return cell


def _button(line, start, stop):
    """Re-evaluate bracket bearings within one button, without the adjacent shortcut."""
    letters = list(line.letters[start:stop])
    for j in (0, -1):
        c = letters[j]
        variants = [v for v in c.hit.shape.variants if v.char in "[]"]
        if variants:
            letters[j] = Letter(c.hit, min(variants, key=lambda v: (v.advance != line.size // 2,
                                                                   v.face != c.variant.face)))
    return line._replace(letters=tuple(letters), column_start=letters[0].origin,
                         column_end=letters[-1].end)


def _controls(line):
    """Find independent key labels, or a selection flanked by two arrow controls."""
    text = line.text
    # A colon closes a caption before the rating symbols or a blank slot.
    caption_end = re.match(r"(?:[一-鿿][:：](?=\d+[a-zA-Zａ-ｚＡ-Ｚ]+$)|.*[:：](?=★*$))", text)
    if caption_end:
        caption = line.letters[:caption_end.end()]
        return [line._replace(letters=caption, column_end=caption[-1].end)]
    # A name enclosed by matching bullets and followed by a caption
    # shares the baseline. Leave both bullets outside the writable cells.
    framed = re.fullmatch(r"([■●◆])(.+?)\1([一-鿿]+)", text)
    if framed:
        return [_slot(line.top, line.size, line.letters[slice(*framed.span(i))]) for i in (2, 3)]
    buttons = list(BUTTON.finditer(text))
    if (len(buttons) >= 2 and not any(re.search(r"[:：]", b[0]) for b in buttons)
            and not re.search(r"[ぁ-ヿ一-鿿]", BUTTON.sub("", text))):
        return [_button(line, *match.span()) for match in buttons]
    if len(buttons) == 1 and text.startswith("<") and text.endswith(">"):
        first, last = buttons[0].span()
        if first > 1 and last < len(text) - 1:
            return [line._replace(letters=line.letters[1:first], column_start=line.size),
                    _button(line, first, last),
                    line._replace(letters=line.letters[last:-1], column_end=line.letters[-2].end)]
    # Keep measured half-cell spaces, including English words and suffixes.
    if any(c.variant.char.isascii() and c.variant.char.isalpha() for c in line.letters):
        letters = [line.letters[0]]
        for a, b in pairwise(line.letters):
            gap = b.origin - a.end
            if line.size // 3 <= gap <= line.size // 2 and (
                    b.variant.char.isascii() and b.variant.char.isalpha() or b.variant.char in "「『"
                    or a.variant.char.isascii() and a.variant.char.isalpha() and b.hit.shape.anchor):
                letters.append(spacer(a.end, gap, a.variant.face, line.size, " "))
            letters.append(b)
        line = line._replace(letters=tuple(letters))
    return [line]


def without_art(line, pixels):
    """Retry a rejected edge only for weak marks embedded in a separate drawing."""
    band = pixels[line.top:line.top+line.size]
    if len(band) != line.size or len(line.letters) < 3:
        return
    for end in (0, -1):
        letters = line.letters if not end else line.letters[::-1]
        for i, c in enumerate(letters[:-2]):
            if c.hit.shape.anchor or c.hit.shape.clipped or c.variant.char.isdecimal() or not c.hit.shape.area:
                break
            nxt = letters[i+1]
            a, b = c.hit.left, c.hit.right
            patch = band[:, max(0, b-line.size):b] if not end else band[:, a:a+line.size]
            if np.unique(patch).size < 4:
                break
            mark = band[:, a:b][c.hit.shape.mask().astype(bool)]
            neighbour = band[:, nxt.hit.left:nxt.hit.right]
            if np.isin(mark, neighbour).all() and nxt.variant.char != "】":
                break
            if nxt.hit.shape.anchor or nxt.variant.char.isdecimal() or nxt.variant.char in "【】":
                part = letters[i+1:]
                return line._replace(letters=part[::-1] if end else part)


def field_lines(line, pixels):
    """Cut at visible panel rails, then isolate controls and inline values."""
    band = pixels[max(0, line.top):line.box[3]]
    # On a single-line icon strip a bracket's blank bearing can extend
    # into the preceding icon. Use the visible edge and keep its caption
    # separate from a description across a clean half-cell gutter.
    if (len(pixels) == line.size and line.text.startswith("【") and "】" in line.text[:-1]
            and line.letters[0].origin < line.size <= line.box[0]
            and np.unique(band[:, :line.size]).size > 3):
        stop = line.text.index("】") + 1
        left, right = line.letters[stop-1:stop+1]
        gap = band[:, left.hit.right+1:right.hit.left]
        if gap.shape[1] >= line.size // 2 and not np.ptp(gap, axis=1).any():
            yield line._replace(letters=line.letters[:stop], column_start=line.box[0], column_end=left.hit.right+1)
            yield line._replace(letters=line.letters[stop:], column_start=right.origin)
            return
    cuts = [0]
    for j, (left, right) in enumerate(pairwise(line.letters), 1):
        # Check the entire gap between measured cells. A separator
        # can occupy that whole gap, leaving no paper in its middle.
        if (left.end < right.origin and left.hit.shape.anchor and right.hit.shape.anchor
                and left.variant.advance == right.variant.advance == line.size):
            rail = band[:, left.end:right.origin]
            if (rail.size and not np.ptp(rail) and not np.any(band[:, left.hit.left:left.end] == rail[0, 0])
                    and not np.any(band[:, right.origin:right.hit.right] == rail[0, 0])):
                cuts.append(j)
                continue
        if right.hit.left - left.hit.right < 4:
            continue
        gap = band[:, left.hit.right+1:right.hit.left-1]
        if np.ptp(gap[0]) and not np.ptp(gap, axis=0).any():
            # A solid stroke in the same ink can be part of a drawing.
            edges = band[:, [left.hit.right-1, right.hit.left]]
            if not np.isin(gap[0], edges).all():
                cuts.append(j)
    cuts.append(len(line.letters))
    for start, end in pairwise(cuts):
        run = line._replace(letters=line.letters[start:end])
        if len(cuts) > 2:
            if len(run.letters) == 1:
                cell = run.letters[0]
                if (cell.hit.shape.anchor and 0 < cell.origin < cell.end < band.shape[1]
                        and not np.ptp(band[:, [cell.origin-1, cell.end]])
                        and not np.any(band[:, cell.origin:cell.end] == band[0, cell.end])):
                    yield _slot(line.top, line.size, run.letters)
                    continue
            # A separately spaced value between two headings in a ruled panel.
            value = re.fullmatch(r"[A-Za-z0-9０-９]+([一-鿿])[A-Za-z0-9０-９]+", run.text)
            if value:
                i = value.start(1)
                c = run.letters[i]
                if run.letters[i-1].end < c.origin and c.end < run.letters[i+1].origin:
                    yield _slot(line.top, line.size, (c,))
                    continue
        yield from _controls(run)


def _words(group, pixels):
    """Resolve a one-cell gap in running text. Leave columns and controls separate."""
    if len(group) < 2 or any(len(line.letters) < 2 or line.column_end or line.box[3] != line.top + line.size
                              for line in group):
        return group
    if len(group) == 2 and group[0].text[:2] == group[1].text[:2]:
        # Two matching phrases can have separate pictograms in equal
        # slots wider than a glyph. The raster proof must verify both.
        first, second = group
        width = second.letters[0].origin - first.letters[-1].end
        x = first.letters[0].origin - width
        band = pixels[first.top:first.top+first.size]
        if (first.size < width <= first.size * 1.5 and x >= 0 and len(band) == first.size
                and all(np.ptp(band[:, start:start+width], axis=1).any()
                        for start in (x, first.letters[-1].end))):
            face = first.letters[0].variant.face
            letters = (
                spacer(x, width, face, first.size, "\ufffc"), *first.letters,
                spacer(first.letters[-1].end, width, face, first.size, "\ufffc"), *second.letters,
            )
            return [first._replace(letters=letters)]
    text = "".join(line.text for line in group)
    if re.search(r"\d[％%]?[）)]?$", group[0].text) and re.search(r"[:：+＋－-]", group[1].text):
        return text_rows(group) or group
    if not re.search("[ぁ-ゖ]", text) or re.search(r"[:：→←↑↓◆★※【】［］\[\]]", text):
        return group
    first = group[0]
    # Sentence punctuation is not a column break inside one quotation.
    enclosed = text[0] + text[-1] in ("「」", "『』") and not re.search("[「」『』]", text[1:-1])
    word = list(first.letters)
    for line in group[1:]:
        prev, nxt = word[-1], line.letters[0]
        x = prev.end
        gap = nxt.origin - x
        if gap > first.size:
            # A punctuation bearing at the end of a fragment was chosen
            # without the next word. A whole slot fixes that bearing.
            for v in prev.hit.shape.variants:
                if (v.char == prev.variant.char and nxt.origin - (prev.hit.left - v.bearing + v.advance) == first.size):
                    word[-1] = prev = Letter(prev.hit, v)
                    x, gap = prev.end, first.size
                    break
        if (not first.size // 2 < gap <= first.size or prev.variant.face != nxt.variant.face
                or (prev.variant.char in "。！？」』" and not enclosed)):
            return group
        # Parentheses enclosing one full cell may frame an inline sprite.
        # Neither a space nor a sprite supplies ink to the glyph matcher.
        pair = prev.variant.char + nxt.variant.char
        sprite = first.size == 12 and pair in ("()", "（）")
        if not sprite and re.search("[()（）]", text) and not first.text.startswith("・"):
            return group
        word.append(spacer(x, gap, prev.variant.face, first.size, "\ufffc" if sprite else "　"))
        word.extend(line.letters)
    return [first._replace(letters=tuple(word))]


def _columns(groups, pixels):
    """Compare label positions across rows before interpreting gaps as spaces."""
    starts = defaultdict(set)
    for row in groups:
        for line in row:
            if ENUMERATOR.match(line.text):
                for match in ENUMERATOR.finditer(line.text):
                    starts[line.size, match[0][1]].add((line.top, line.letters[match.start()].origin))
    for row in groups:
        if len(row) == 2 and row[0].size == 10 and any(len(r.letters) == 1 for r in row):
            a, b = row
            prev, nxt = a.letters[-1], b.letters[0]
            gap = nxt.origin - prev.end
            if 0 < gap <= a.size and not a.column_end and not b.column_start:
                space = spacer(prev.end, gap, prev.variant.face, a.size)
                joined = _tight_letters(a._replace(letters=(*a.letters, space, *b.letters)), pixels)
                if space not in joined.letters:
                    yield joined
                    continue
        for line in _words(row, pixels):
            label = ENUMERATOR.match(line.text)
            if not label or len(line.letters) < 4 or not (peers := starts.get((line.size, label[0][1]))):
                yield line
                continue
            cuts = [0]
            for match in ENUMERATOR.finditer(line.text):
                at = match.start()
                if not at or match[0][1] != line.text[1]:
                    continue
                x = line.letters[at].origin
                if any(y != line.top and abs(left - x) <= 2 and (y, line.letters[0].origin) in peers
                       for y, left in peers):
                    cuts.append(at)
            if len(cuts) == 1:
                yield line
                continue
            for start, stop in pairwise([*cuts, len(line.letters)]):
                letters = line.letters[start:stop]
                if letters[-1].variant.char.isspace():
                    letters = letters[:-1]
                yield line._replace(letters=letters, column_start=letters[0].origin,
                                    column_end=letters[-1].end if stop < len(line.letters) else line.column_end)


def _slot(top, size, letters):
    return Line(top, size, letters, letters[-1].end, letters[0].origin)


def _counter_labels(parts, top, size, pixels):
    """Separate fixed captions from blank numeric slots and their punctuation."""
    if len(parts) < 2 or not (len(parts[-1]) == 1
                               or any(v.char in "%％】" for v in parts[-1][-1].shape.variants)):
        return
    runs = [_variants(part) for part in parts]
    words = ["".join(c.variant.char for c in run) for run in runs]
    if words[-1].endswith(("%", "％")) and all(re.fullmatch(r"[\d%％]*[一-鿿]?[\d%％]*", w) for w in words):
        # A value or the preceding percent sign can touch the next caption.
        groups = [(c,) for run in runs for c in run if c.hit.shape.anchor]
    elif len(words) == 2 and words[1] in ("%", "％"):
        groups = [runs[0]]
    elif (len(words) % 2 == 0 and re.fullmatch("[一-鿿]", words[-1])
          and all(unit == words[-1] for unit in words[1::2])):
        # An unrecognised character between two words is not a counter.
        # A writable label and its suffix require an actual blank slot.
        for word, label, unit in zip(words[::2], runs[::2], runs[1::2]):
            if word == "×":
                continue
            start, end = label[-1].end, unit[0].origin
            if end - start < size or np.ptp(pixels[top:top+size, start:end], axis=1).any():
                return
            if not (word.startswith("【") and word.endswith("】")) and (
                    end - start > size * 1.5 or len(words) == 2 and len(word) == 1):
                return
        groups = runs
    elif (words[0].count("【") == 1 and not words[0].startswith("【")
          and re.fullmatch(r"[A-Za-z/＋+％%]*[＋+％%]】", "".join(words[1:]))):
        cut = words[0].index("【")
        groups = [runs[0][:cut], runs[0][cut+1:]]
    else:
        return
    return [_slot(top, size, part) for part in groups if any(c.hit.shape.anchor for c in part)]


def _parts(top, height, hits, rows, marks):
    """Resolve overlapping hits and split a baseline at gaps wider than a half-cell."""
    # A strong glyph may contain a short mark on the neighbouring
    # baseline. Do not let that fragment join a different word.
    other = [h for y in (top-1, top+1) for h in rows.get((y, height), ()) if h.shape.anchor]
    parts = [[]]
    for hit in _disjoint(hits):
        if not hit.shape.anchor and any(a.left <= hit.left and a.right >= hit.right for a in other):
            continue
        char = hit.shape.variants[0].char
        if char in "○×х":
            marks[height, char == "○"].append((hit.left, top))
        part = parts[-1]
        if part and hit.left - part[-1].right > 1:
            prev = part[-1]
            gap = min(
                abs(hit.left - v.bearing - (prev.left - p.bearing + p.advance))
                for v in hit.shape.variants
                for p in prev.shape.variants
            )
            if gap > height // 2:
                parts.append([])
        parts[-1].append(hit)
    if not parts[0]:
        return []
    if len(parts) > 1 and not any(h.shape.anchor for h in parts[0]):
        head = _variants(parts[0])
        if "".join(c.variant.char for c in head).startswith("\\>"):
            body = _variants(parts[1])
            gap = body[0].origin - head[-1].end
            if 0 < gap <= height and any(c.hit.shape.anchor for c in body):
                mark = "\ufffc" if gap == height and head[-1].variant.char in "「『" else "　"
                cell = spacer(head[-1].end, gap, head[-1].variant.face, height, mark)
                parts[:2] = [[*parts[0], cell.hit, *parts[1]]]
    return parts


def _column_label(line, values, marks):
    """Separate a right-aligned price or repeated indicator from its caption."""
    column = values.get((line.size, line.box[2], line.letters[-1].hit.shape.columns), ())
    if len(column) >= 2:
        starts = {start for _, start in column}
        for j, c in enumerate(line.letters[1:], 1):
            previous = line.letters[j-1]
            if c.hit.left <= previous.hit.right or not re.fullmatch(r"\d+[^\d\s]?", line.text[j:]):
                continue
            # A longer right-aligned price can begin earlier than
            # every other row while still sharing their digit columns.
            spaced = c.origin > previous.end or c.origin == min(starts) and c.hit.left > previous.hit.right + 1
            if spaced and any(d.origin in starts for d in line.letters[j:] if d.variant.char.isdecimal()):
                return line._replace(letters=line.letters[:j], column_end=max(c.origin, previous.hit.right + 1))
    for first, symbols in ((True, "○"), (False, "×х")):
        c = line.letters[0 if first else -1]
        if (c.variant.char in symbols and len(line.letters) > 1
                and any(abs(c.hit.left-x) <= 1 and abs(line.top-y) >= line.size
                        for x, y in marks[line.size, first])):
            if first:
                line = line._replace(letters=line.letters[1:], column_start=min(c.end, line.letters[1].hit.left))
            else:
                line = line._replace(letters=line.letters[:-1], column_end=c.hit.left)
    return line


def lines(rows, pixels):
    """Competing projections may identify the same ink on neighbouring baselines."""
    choices = []
    values = defaultdict(set)
    slots = []
    marks = defaultdict(list)
    for (top, height), hits in rows.items():
        parts = _parts(top, height, hits, rows, marks)
        counters = _counter_labels(parts, top, height, pixels)
        if counters:
            for line in counters:
                score = sum(c.hit.shape.area + height * c.hit.shape.anchor for c in line.letters)
                choices.append((score, line))
            continue
        for i, part in enumerate(parts):
            if not any(h.shape.anchor for h in part):
                # A coloured value can sit a pixel above a row of headings.
                if i + 1 < len(parts) and len(part) >= 2 and len(parts[i+1]) >= 2:
                    pair = part[-2:] + parts[i+1][:2]
                    if all(re.fullmatch("[A-Za-z]", h.shape.variants[0].char) for h in pair):
                        slots.append((top, height, pair[1].right, pair[2].left))
                # Numeric columns do not create fields, but their right edges
                # identify the same column when a long label touches a price.
                if len(part) >= 2 and all(h.shape.variants[0].char.isdecimal() for h in part[:-1]):
                    # Use the whole run to resolve the first digit's
                    # bearing, just as for a number touching a label.
                    start = _variants(part)[0].origin
                    values[height, part[-1].right, part[-1].shape.columns].add((top, start))
                continue
            score = sum(h.shape.area + height * h.shape.anchor for h in part)
            choices.append((score, Line(top, height, _variants(part))))

    selected = []
    ordered = []
    for _, line in sorted(choices, key=lambda pair: (-pair[0], pair[1].box)):
        l, t, r, b = line.box
        if len(line.letters) == 1 and any(
            abs(t - y) == 1 and line.size == h and a <= l and r <= z and z - a <= h * 1.5
            for y, h, a, z in slots
        ):
            line = _slot(t, line.size, line.letters)
        line = _column_label(line, values, marks)
        # Compare the confirmed letters. A duplicate comma or number on
        # another baseline must not hide a unique intervening character.
        anchors = [c.hit for c in line.letters if c.hit.shape.anchor]
        if not anchors:
            continue
        start, end = anchors[0].left, anchors[-1].right
        if not any(
            2 * (min(end, right) - max(start, x)) >= min(end - start, right - x)
            and 2 * (min(b, bottom) - max(t, y)) >= min(b - t, bottom - y)
            for x, y, right, bottom in selected
        ):
            selected.append(line.box)
            ordered.append(line)
    # A wide name can touch its category on some rows. Use the other
    # rows' independent opening brackets to locate the column boundary.
    baselines = list(_stepped(ordered))
    starts = {}
    for line in baselines:
        starts[line.top] = min(starts.get(line.top, line.box[0]), line.box[0])
    tags = Counter((l.size, l.box[0]) for l in baselines
                   if not l.column_start and starts[l.top] < l.box[0] and l.text.startswith("【") and "】" in l.text)
    by_row = defaultdict(list)
    for line in baselines:
        j = line.text.rfind("【")
        if j >= 0 and "】" in line.text[j:] and tags[line.size, line.letters[j].hit.left] >= 2:
            left = line.letters[j].hit.left
            edge = left if j and line.letters[j-1].hit.right >= left-1 else left-1
            if j:
                yield line._replace(letters=line.letters[:j], column_end=edge)
            yield line._replace(letters=line.letters[j:], column_start=max(line.column_start, edge))
            continue
        by_row[line.top, line.size].append(line)
    yield from _columns(by_row.values(), pixels)


def _strip_cells(runs, width, height):
    """Recover fixed slots witnessed by regularly repeated label openings.

    A strip may have no frame metadata: the game scrolls it through a
    viewport. Its bearings can cross a slot boundary, its ink cannot.
    """
    first = runs[0]
    if height > 2 * first.size or width < 3 * height or any(
            r.top != first.top or r.size != first.size or r.column_end for r in runs):
        return
    glyphs = sorted((c for line in runs for c in line.letters), key=lambda c: c.hit.left)
    openings = Counter(c.variant.char for c in glyphs if unicodedata.category(c.variant.char) == "Ps")
    if not openings:
        return
    marker, count = openings.most_common(1)[0]
    if count < 3:
        return
    starts = [c.hit.left for c in glyphs if c.variant.char == marker]
    step = starts[1] - starts[0]
    if (step <= first.size * 2 or width % step or starts[0] % step >= first.size
            or any(b - a != step for a, b in pairwise(starts))):
        return
    cells = defaultdict(list)
    for c in glyphs:
        slot = c.hit.left // step
        if c.hit.right > (slot+1) * step:
            return
        part = cells[slot]
        if part:
            gap = c.origin - part[-1].end
            if gap > first.size * 2:
                return
            if gap > first.size // 2:
                part.append(spacer(part[-1].end, gap, c.variant.face, first.size))
        part.append(c)
    if len(cells) == len(starts):
        return [Line(first.top, first.size, tuple(part), (i+1)*step, i*step, strip=True)
                for i, part in cells.items()]


def candidates(rows, pixels):
    runs = list(lines(rows, pixels))
    if runs:
        runs = _strip_cells(runs, pixels.shape[1], len(pixels)) or runs
    # A repeated, separately coloured sign marks a column for live values.
    signs = Counter((r.size, r.letters[-1].origin, r.text[-1]) for r in runs
                    if len(r.letters) > 1 and r.text[-1] in "+＋-－")
    for line in runs:
        line = punctuation(line, pixels)
        last = line.letters[-1]
        if (len(line.letters) > 1 and signs[line.size, last.origin, last.variant.char] >= 2 and line.top >= 0
                and line.box[3] <= len(pixels) and not any(c.dy for c in line.letters)):
            band = pixels[line.top:line.top + line.size]
            prior = line.letters[-2].hit
            body = band[:, prior.left:prior.right][prior.shape.mask() != 0]
            sign = band[:, last.hit.left:last.hit.right][last.hit.shape.mask() != 0]
            if body.size and sign.size and not np.isin(sign, body).any():
                line = line._replace(letters=line.letters[:-1], column_end=last.origin)
        if any(c.hit.shape.clipped and "ｦ" <= c.variant.char <= "ﾝ" for c in line.letters):
            line = unresolved(line, pixels)
        if (line.text.startswith(("「", "『")) and not line.text.endswith(("」", "』"))
                and "　" in line.text and any(
                    line.size <= other.top - line.top <= line.size * 2 and other.text.endswith(("」", "』"))
                    for other in runs)):
            at = line.text.index("　")
            if at + 1 < len(line.letters):
                yield line._replace(letters=line.letters[:at], column_end=line.letters[at].origin)
                yield line._replace(letters=line.letters[at+1:], column_start=line.letters[at+1].origin)
                continue
        yield line


def _stepped(ordered):
    """Keep a word together when adjacent glyphs change baseline by a pixel."""
    # Glyphs on a stepped baseline can share a projected comma or digit.
    # Drop the duplicate span, keeping each glyph at its measured height.
    shifted = []
    for line in sorted(ordered, key=lambda item: item.box[0]):
        if line.column_end:
            yield line
            continue
        for i, prev in enumerate(shifted):
            top = min(prev.top, line.top)
            if (prev.size != line.size or line.column_start or prev.column_end
                    or abs(prev.top + prev.letters[-1].dy - line.top) != 1
                    or max(prev.box[3], line.box[3]) - top > line.size + 2):
                continue
            common = sum(c.hit.right <= prev.box[2] for c in line.letters)
            inc = line.letters[common:]
            if not inc:
                continue
            if common:
                pairs = zip(prev.letters[-common:], line.letters)
                if any(a.hit[:2] != b.hit[:2] or a.hit.shape.anchor for a, b in pairs):
                    continue
            if (0 <= inc[0].hit.left - prev.box[2] <= line.size // 2
                    and (common or abs(inc[0].origin - prev.letters[-1].end) <= 1
                         or all(c.variant.bold for c in prev.letters + inc))):
                letters = tuple(c._replace(dy=c.dy+y-top)
                                for y, part in ((prev.top, prev.letters), (line.top, inc)) for c in part)
                shifted[i] = prev._replace(top=top, letters=letters)
                break
        else:
            shifted.append(line)
    yield from shifted


def text_rows(lines):
    """Rejoin gaps inside an isolated block, without treating tracking as spaces."""
    by_top = defaultdict(list)
    for line in lines:
        by_top[line.top].extend(line.letters)
    size = lines[0].size
    rows = []
    for top, letters in sorted(by_top.items()):
        run = sorted(letters, key=lambda c: c.hit.left)
        continuous = sum(abs(b.origin - a.end) <= 1 for a, b in pairwise(run)) * 2 >= len(run)
        word = [run[0]]
        for prev, c in pairwise(run):
            gap = c.origin - prev.end
            if gap > size or c.hit.left < prev.hit.right:
                return []
            if (continuous and gap >= size // 3
                    and not prev.variant.char.isspace() and not c.variant.char.isspace()):
                word.append(spacer(prev.end, gap, c.variant.face, size, " " if gap <= size // 2 else "　"))
            word.append(c)
        rows.append(Line(top, size, tuple(word)))
    return rows


def interrupted(lines):
    """Touching lines of running text form a single block, even across an unread row."""
    size = lines[0].size
    tops = sorted({line.top for line in lines})
    return (
        len(tops) > 1
        and all(b - a == size for a, b in pairwise(tops))
        and all(line.size == size and re.search("[ぁ-ゖ]", line.text) for line in lines)
    )


def paragraphs(rows):
    """Select consecutive prose, with labels, columns and missing rows as boundaries."""
    group = []
    delimiters = None
    for i, (x, y, text) in enumerate(rows):
        value = unicodedata.normalize("NFKC", text)
        shared = (i > 0 and rows[i - 1][1] == y) or (i + 1 < len(rows) and rows[i + 1][1] == y)
        if delimiters:
            if (not shared and y - rows[i-1][1] == 16 and abs(x - rows[group[0]][0]) <= 12
                    and not text.startswith(("・", "●", "◆", "★", "【"))):
                group.append(i)
                left, right, depth = delimiters
                depth += value.count(left) - value.count(right)
                if depth <= 0:
                    yield group
                    group, delimiters = [], None
                else:
                    delimiters = left, right, depth
                continue
            if len(group) > 1:
                yield group
            group, delimiters = [], None
        # A short-pitch continuation can have a vertically centred label
        # beside it. Only group the description column across that label.
        if text.endswith(("、", "､", "，")):
            for j in range(i + 1, len(rows)):
                xx, yy, _ = rows[j]
                if yy - y >= 16:
                    break
                if yy - y >= 12 and abs(xx - x) <= 1:
                    yield [i, j]
                    break
        if not shared:
            for left, right in ("()", "【】"):
                depth = value.count(left) - value.count(right)
                if depth > 0 and right not in value[value.rfind(left):]:
                    yield from _sentences(rows, group)
                    group, delimiters = [i], (left, right, depth)
                    break
            if delimiters:
                continue
        eligible = not shared and (text.startswith(("「", "『"))
                                   or not re.search(r"[:：→←↑↓◆★※【】［］\[\]]", text))
        if group and (not eligible or y - rows[group[-1]][1] != 16
                      or not -1 <= x - rows[group[0]][0] <= 12
                      or re.fullmatch("[「『][^」』]*", text)):
            yield from _sentences(rows, group)
            group = []
        if eligible:
            group.append(i)
    yield from _sentences(rows, group)


def _sentences(rows, group):
    if len(group) < 2:
        return
    values = [rows[i][2] for i in group]
    # An unread cell can hold back a wrapped sentence. It cannot
    # establish a larger paragraph across complete sentences.
    if any(UNKNOWN in s for s in values) and any(s.endswith(("。", "！", "？")) for s in values[:-1]):
        for missing, span in groupby(group, lambda i: UNKNOWN in rows[i][2]):
            if not missing:
                yield from _sentences(rows, list(span))
        return
    # A quoted term may begin on the next line or end at the margin.
    # A single sentence closure on the last aligned row joins those
    # terms. Keep distinct speakers and lists independently editable.
    if any(re.search("[「」『』]", s) for s in values):
        if (len(group) > 1 and values[-1].endswith(("。", "！", "？"))
                and all(abs(rows[i][0] - rows[group[0]][0]) <= 2 for i in group)
                and all(len(s) >= 4 and not re.search(r"[。！？][」』]?$", s) for s in values[:-1])
                and not any(s.startswith(("・", "･")) for s in values)):
            yield group
            return
        start = 0
        for end, (prev, text) in enumerate(pairwise(values), 1):
            if prev.endswith(("」", "』")) or text.startswith(("「", "『")):
                if _prose(rows, group[start:end]):
                    yield group[start:end]
                start = end
        group = group[start:]
    if not _prose(rows, group):
        return
    # Keep wrapped sentences editable separately if both sides are
    # self-contained paragraphs. A short closing line stays with its text.
    if not any(re.search(r"[「『（(]", rows[j][2]) for j in group):
        for i in range(2, len(group) - 1):
            if (rows[group[i-1]][2].endswith(("。", "！", "？"))
                    and _prose(rows, group[:i]) and _prose(rows, group[i:])):
                yield group[:i]
                group = group[i:]
                break
    yield group


def _prose(rows, group):
    if len(group) < 2:
        return False
    values = [rows[i][2] for i in group]
    markers = sum(s.startswith(("・", "･")) for s in values)
    if markers == len(values):
        return False
    # A single bullet can introduce a whole explanation. Without a
    # bullet, repeated complete actions are separate menu choices.
    if (not markers and all(s.endswith(("。", "！", "？")) for s in values)
            and max(Counter(s[-4:] for s in values).values()) * 2 > len(values)):
        return False
    if re.search(r"[(（][^）)]*$", values[0]) and values[-1].endswith(("）", ")")):
        return True
    if values[0].startswith(("「", "『")):
        return values[-1].endswith(("」", "』", "？", "！", "。", "!", "?"))
    if any("「" in s or "」" in s or "『" in s or "』" in s for s in values):
        return False
    # Repeated value columns stay independent even if a note follows the list.
    if sum(bool(re.search(r".+[（(][^()（）]+[）)]$", s)) for s in values) >= 2:
        return False
    return (
        all(len(s) >= 4 for s in values[:-1])
        and (len(values[-1]) >= 4 or values[-1].endswith(("。", "！", "？")))
        and max(map(len, values)) >= 7
        and any(re.search("[，。！？、；]", s) for s in values)
        and (len(group) >= 3 or not values[0].endswith(("。", "！", "？")))
    )
