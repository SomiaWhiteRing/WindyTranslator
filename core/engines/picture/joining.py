"""Resolve glyph alternatives and group lines by their physical coordinates."""

import re
from bisect import bisect_right
from collections import defaultdict
from typing import NamedTuple

from core.engines.rm_small_text import Hit, Shape, Variant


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
    for prev, hit in zip(part, part[1:]):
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
    return tuple(map(Letter, part, reversed(path)))


def spacer(x, width, face, size, char="　"):
    space = Variant(face, char, 0, width)
    return Letter(Hit(x, x, Shape(size, b"", (space,), 0, False)), space)


def _words(group):
    """Resolve a one-cell gap in running text. Leave columns and controls separate."""
    if len(group) < 2 or any(len(line.letters) < 2 or line.column_end for line in group):
        return group
    text = "".join(line.text for line in group)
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


def lines(rows):
    """Competing projections may identify the same ink on neighbouring baselines."""
    choices = []
    values = defaultdict(set)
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
        for part in parts:
            if not any(h.shape.anchor for h in part):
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
        column = values.get((line.size, r, line.letters[-1].hit.shape.columns), ())
        if len(column) >= 2:
            starts = {start for _, start in column}
            for j, c in enumerate(line.letters[1:], 1):
                if (c.origin in starts and c.origin > line.letters[j - 1].end
                        and re.fullmatch(r"\d+[^\d\s]?", line.text[j:])):
                    line = line._replace(letters=line.letters[:j], column_end=c.origin)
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
        continuous = sum(abs(b.origin - a.end) <= 1 for a, b in zip(run, run[1:])) * 2 >= len(run)
        word = [run[0]]
        for prev, c in zip(run, run[1:]):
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
        and all(b - a == size for a, b in zip(tops, tops[1:]))
        and all(line.size == size and re.search("[ぁ-ゖ]", line.text) for line in lines)
    )


def paragraphs(rows):
    """Select consecutive prose, with labels, columns and missing rows as boundaries."""
    group = []
    for i, (x, y, text) in enumerate(rows):
        shared = (i > 0 and rows[i - 1][1] == y) or (i + 1 < len(rows) and rows[i + 1][1] == y)
        eligible = not shared and (text.startswith(("「", "『")) or not re.search(r"[:：→←↑↓◆★※【】［］\[\]]", text))
        if group:
            _, py, prev = rows[group[-1]]
            if not (
                eligible
                and y - py == 16
                and 0 <= x - rows[group[0]][0] <= 12
                and not prev.endswith(("」", "』"))
                and not text.startswith(("「", "『"))
            ):
                if _prose(rows, group):
                    yield group
                group = []
        if eligible:
            group.append(i)
    if _prose(rows, group):
        yield group


def _prose(rows, group):
    if len(group) < 2:
        return False
    values = [rows[i][2] for i in group]
    if all(s.startswith(("・", "･")) for s in values):
        return False
    if (
        values[0].startswith(("（", "("))
        and not values[0].endswith(("）", ")"))
        and values[-1].endswith(("）", ")"))
    ):
        return True
    if values[0].startswith(("「", "『")):
        return values[-1].endswith(("」", "』", "？", "！", "。", "!", "?"))
    if any("「" in s or "」" in s or "『" in s or "』" in s for s in values):
        return False
    # Repeated value columns stay independent even if a note follows the list.
    if sum(bool(re.search(r".+[（(][^()（）]+[）)]$", s)) for s in values) >= 2:
        return False
    return (
        all(len(s) >= 4 for s in values)
        and max(map(len, values)) >= 7
        and any(re.search("[，。！？、；]", s) for s in values)
        and (len(group) >= 3 or not values[0].endswith(("。", "！", "？")))
    )
