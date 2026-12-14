"""Resolve glyph alternatives and group lines by their physical coordinates."""

import re
import unicodedata
from bisect import bisect_right
from collections import defaultdict
from itertools import pairwise
from typing import NamedTuple

import numpy as np

from core.engines.rm_small_text import Hit, Shape, Variant

BUTTON = re.compile(r"[\[［][^\[\]［］]+[\]］]")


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

    @property
    def box(self):
        bottom = self.top + self.size + max(c.dy for c in self.letters)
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
        if char not in "０OＯ‖｡､" and not ("Α" <= char <= "Я"):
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


def punctuation(line, pixels):
    """Read very small marks only in measured gaps of an established baseline."""
    if line.size != 12 or line.top < 0 or line.top + line.size > len(pixels):
        return line
    band = pixels[line.top:line.top + line.size]
    letters = []
    for i, pen in enumerate(line.letters):
        letters.append(pen)
        if pen.variant.face != 3 or not pen.hit.shape.area:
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
        if not middle and not period:
            continue
        cell = band[:, pen.hit.left:pen.hit.right]
        yy, xx = np.nonzero(np.isin(band[:, x:stop], cell[pen.hit.shape.mask() != 0]))
        if middle and yy.tolist() == [5, 5, 6, 6] and xx.tolist() == [1, 2, 1, 2]:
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
            if gap == line.size // 2 and (b.variant.char.isascii() and b.variant.char.isalpha()
                                          or b.variant.char in "「『"):
                letters.append(spacer(a.end, gap, a.variant.face, line.size, " "))
            letters.append(b)
        line = line._replace(letters=tuple(letters))
    return [line]


def field_lines(line, pixels):
    """Cut at visible panel rails, then isolate controls and inline values."""
    band = pixels[max(0, line.top):line.box[3]]
    cuts = [0]
    for j, (left, right) in enumerate(pairwise(line.letters), 1):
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
            # A separately spaced value between two headings in a ruled panel.
            value = re.fullmatch(r"[A-Za-z0-9０-９]+([一-鿿])[A-Za-z0-9０-９]+", run.text)
            if value:
                i = value.start(1)
                c = run.letters[i]
                if run.letters[i-1].end < c.origin and c.end < run.letters[i+1].origin:
                    yield run._replace(letters=(c,), column_start=c.origin, column_end=c.end)
                    continue
        yield from _controls(run)


def _words(group):
    """Resolve a one-cell gap in running text. Leave columns and controls separate."""
    if len(group) < 2 or any(len(line.letters) < 2 or line.column_end for line in group):
        return group
    if len(group) == 2 and group[0].text[:2] == group[1].text[:2]:
        # Two matching phrases can have separate pictograms in equal
        # slots wider than a glyph. The raster proof must verify both.
        first, second = group
        width = second.letters[0].origin - first.letters[-1].end
        x = first.letters[0].origin - width
        if first.size < width <= first.size * 1.5 and x >= 0:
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
    word = list(first.letters)
    for line in group[1:]:
        prev, nxt = word[-1], line.letters[0]
        x = prev.end
        if (nxt.origin - x != first.size or prev.variant.face != nxt.variant.face
                or prev.variant.char in "。！？」』"):
            return group
        # Parentheses enclosing one full cell may frame an inline sprite.
        # Neither a space nor a sprite supplies ink to the glyph matcher.
        pair = prev.variant.char + nxt.variant.char
        sprite = first.size == 12 and pair in ("()", "（）")
        if not sprite and re.search("[()（）]", text):
            return group
        word.append(spacer(x, first.size, prev.variant.face, first.size, "\ufffc" if sprite else "　"))
        word.extend(line.letters)
    return [first._replace(letters=tuple(word))]


def _counter_labels(parts, top, size):
    """Separate fixed captions from blank numeric slots and their punctuation."""
    if len(parts) < 2 or not (
        any(v.char in "%％】" for v in parts[-1][-1].shape.variants)
        or any(v.char == "×" for v in parts[0][0].shape.variants)
    ):
        return
    runs = [_variants(part) for part in parts]
    words = ["".join(c.variant.char for c in run) for run in runs]
    if (words[0] == "×" and len(words) == 2 and re.fullmatch("[一-鿿]", words[1])
            or words[-1] in ("%", "％") and all(re.fullmatch("[%％]?[一-鿿]", w) for w in words[:-1])):
        # The percent sign of the preceding value can touch the next label.
        groups = [(run[-1],) for run in runs if run[-1].hit.shape.anchor]
    elif (words[0].count("【") == 1 and not words[0].startswith("【")
          and re.fullmatch(r"[A-Za-z/＋+％%]*[＋+％%]】", "".join(words[1:]))):
        cut = words[0].index("【")
        groups = [runs[0][:cut], runs[0][cut+1:]]
    else:
        return
    return [Line(top, size, part, part[-1].end, part[0].origin) for part in groups
            if any(c.hit.shape.anchor for c in part)]


def lines(rows):
    """Competing projections may identify the same ink on neighbouring baselines."""
    choices = []
    values = defaultdict(set)
    slots = []
    for (top, height), hits in rows.items():
        parts = [[]]
        for hit in _disjoint(hits):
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
        counters = _counter_labels(parts, top, height)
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
                    start = part[0].left - part[0].shape.variants[0].bearing
                    values[height, part[-1].right, part[-1].shape.columns].add((top, start))
                continue
            score = sum(h.shape.area + height * h.shape.anchor for h in part)
            choices.append((score, Line(top, height, _variants(part))))

    selected = []
    baselines = {}
    for _, line in sorted(choices, key=lambda pair: (-pair[0], pair[1].box)):
        l, t, r, b = line.box
        if len(line.letters) == 1 and any(
            abs(t - y) == 1 and line.size == h and a <= l and r <= z and z - a <= h * 1.5
            for y, h, a, z in slots
        ):
            line = line._replace(column_start=line.letters[0].origin, column_end=line.letters[0].end)
        column = values.get((line.size, r, line.letters[-1].hit.shape.columns), ())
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
                    line = line._replace(letters=line.letters[:j], column_end=max(c.origin, previous.hit.right + 1))
                    r = line.box[2]
                    break
        if not any(
            2 * (min(r, right) - max(l, x)) >= min(r - l, right - x)
            and 2 * (min(b, bottom) - max(t, y)) >= min(b - t, bottom - y)
            for x, y, right, bottom in selected
        ):
            selected.append(line.box)
            baselines.setdefault((line.top, line.size), []).append(line)
    ordered = [line for group in baselines.values() for line in _words(sorted(group, key=lambda l: l.box[0]))]
    # A one-pixel baseline change may split a continuous bold run. Keep
    # the measured origin of every glyph; never warp either fragment.
    bold = []
    for line in sorted(ordered, key=lambda item: item.box[0]):
        if len(line.letters) < 2 or not all(ch.variant.bold for ch in line.letters):
            yield line
            continue
        for i, prev in enumerate(bold):
            top = min(prev.top, line.top)
            if (prev.size == line.size and max(prev.box[3], line.box[3]) - top == line.size + 1
                    and 0 <= line.box[0] - prev.box[2] < line.size // 2):
                letters = tuple(c._replace(dy=c.dy+v.top-top) for v in (prev, line) for c in v.letters)
                bold[i] = Line(top, line.size, letters)
                break
        else:
            bold.append(line)
    yield from bold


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
    for i, (x, y, text) in enumerate(rows):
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
        shared = (i > 0 and rows[i - 1][1] == y) or (i + 1 < len(rows) and rows[i + 1][1] == y)
        opening = re.search(r"[(（][^）)]*$", text)
        eligible = not shared and (text.startswith(("「", "『")) or opening
                                   or not re.search(r"[:：→←↑↓◆★※【】［］\[\]]", text))
        if group:
            _, py, prev = rows[group[-1]]
            if not (
                eligible
                and y - py == 16
                and -1 <= x - rows[group[0]][0] <= 12
                and not opening
                and not prev.endswith(("」", "』"))
                and not text.startswith(("「", "『"))
            ):
                yield from _sentences(rows, group)
                group = []
        if eligible:
            group.append(i)
    yield from _sentences(rows, group)


def _sentences(rows, group):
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
    if all(s.startswith(("・", "･")) for s in values):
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
