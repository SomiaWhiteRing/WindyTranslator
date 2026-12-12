"""Resolve glyph alternatives and group lines by their physical coordinates."""

import re
from bisect import bisect_right
from typing import NamedTuple

from core.engines.rm_small_text import Hit, Variant


class Letter(NamedTuple):
    hit: Hit
    variant: Variant

    @property
    def origin(self):
        return self.hit.left - self.variant.bearing


class Line(NamedTuple):
    top: int
    size: int
    letters: tuple[Letter, ...]

    @property
    def box(self):
        return self.letters[0].hit.left, self.top, self.letters[-1].hit.right, self.top + self.size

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
                    (cost + min(6, abs(distance + p.bearing - p.advance)) + 2 * (p.face != v.face), p)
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


def lines(rows):
    """Competing projections may identify the same ink on neighbouring baselines."""
    choices = []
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
                continue
            score = sum(h.shape.area + height * h.shape.anchor for h in part)
            choices.append((score, Line(top, height, _variants(part))))

    selected = []
    for _, line in sorted(choices, key=lambda pair: (-pair[0], pair[1].box)):
        l, t, r, b = line.box
        if not any(
            2 * (min(r, right) - max(l, x)) >= min(r - l, right - x)
            and 2 * (min(b, bottom) - max(t, y)) >= min(b - t, bottom - y)
            for x, y, right, bottom in selected
        ):
            selected.append(line.box)
            yield line


def paragraphs(rows):
    """Select consecutive prose, with labels, columns and missing rows as boundaries."""
    group = []
    for i, (x, y, text) in enumerate(rows):
        shared = (i > 0 and rows[i - 1][1] == y) or (i + 1 < len(rows) and rows[i + 1][1] == y)
        eligible = not shared and not re.search(r"[:：→←↑↓◆★※【】［］\[\]]", text)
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
