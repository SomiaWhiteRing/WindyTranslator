"""Convert complete, independently erasable glyph runs to PictureText regions."""

import re
from typing import NamedTuple

import numpy as np

from core.engines.rm_small_text import locate
from core.utils.text_processing import has_japanese_letters

from . import decoration, joining
from .bitmap import _indexed, _pack_mask, _pack_pixels, _palette, _sample_style_slots
from .background import ExposedBand, Plate, prove_background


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
        colors = np.unique(pixels[y:b][self.band.visible])
        lookup = {bytes(palette[k]): int(k) for k in colors}
        covered = ~self.band.visible[:, x:r]
        values, inverse = np.unique(paper[:, x:r][covered], axis=0, return_inverse=True)
        if any(bytes(v) not in lookup for v in values):
            return
        indices = np.array([lookup[bytes(v)] for v in values], np.uint8)
        # Two indices may have the same RGB value. Keep exposed indices intact.
        background = pixels[y:b, x:r].copy()
        background[covered] = indices[inverse.ravel()]
        shadow = self.band.shadow
        shade = int(pixels[y:b, x:r][shadow][0])
        plate = Plate(background, shade, shadow, 0)
        return _region([(self.line, self.box, self.ink, plate)], pixels, palette, tables)


def _substantial(line):
    text = line.text
    # A single ideograph needs separate evidence from its column.
    if len(text) == 1:
        return "\u3400" <= text <= "\u9fff" and line.letters[0].hit.shape.anchor
    if sum(has_japanese_letters(c) for c in text) < 2:
        return False
    return (
        len(text) == 2
        or sum(c.hit.shape.area >= line.size and c.variant.char.isalnum() for c in line.letters) >= 2
    )


def _in_column(proof, rows):
    """A one-cell label must share a regularly spaced column with a longer label."""
    line, (x, y, _, _), _, plate = proof
    column = [
        (box[1], len(other.letters))
        for other, box, _, base in rows
        if abs(box[0] - x) <= 2 and other.size == line.size and plate.shade == base.shade
    ]
    for first, middle, last in zip(column, column[1:], column[2:]):
        pitch = middle[0] - first[0]
        if (
            first[0] <= y <= last[0]
            and line.size <= pitch <= line.size * 1.5
            and abs((last[0] - middle[0]) - pitch) <= 1
            and max(first[1], middle[1], last[1]) > 1
        ):
            return True
    return False


def _balanced(text, *, quotes=False):
    pairs = ("（）", "()", "【】", "［］", "[]")
    if quotes:
        pairs += ("「」", "『』")
    return all(text.count(a) == text.count(b) for a, b in pairs)


def _ink(line, box):
    x, y, right, bottom = box
    ink = np.zeros((bottom - y, right - x), bool)
    for letter in line.letters:
        hit = letter.hit
        mask = hit.shape.mask()
        offset = line.top - y
        lo = max(0, -offset)
        hi = min(len(mask), len(ink) - offset)
        if mask[:lo].any() or mask[hi:].any():
            return
        ink[offset + lo : offset + hi, hit.left - x : hit.right - x] = mask[lo:hi]
    return ink


def _adjacent(pixels, box, ink, size, protected):
    """Do not expose one end of a word when its neighbouring ink remains unexplained."""
    x, y, right, bottom = box
    active = np.zeros(256, bool)
    active[pixels[y:bottom, x:right][ink]] = True
    band = pixels[y:bottom]
    for side in (band[:, max(protected, x - size // 2) : x][:, ::-1], band[:, right : right + size // 2]):
        occupied = active[side]
        # A continuous separator closes the column.
        rails = np.flatnonzero(occupied.all(axis=0))
        if rails.size:
            occupied = occupied[:, : rails[0]]
        if occupied.sum() >= 2:
            return True
    return False


def _region(parts, pixels, palette, tables):
    """Serialize only verified fields. Blank space between lines is checked too."""
    x = min(part[1][0] for part in parts)
    right = max(part[1][2] for part in parts)
    y, bottom = parts[0][1][1], parts[-1][1][3]
    size, first = parts[0][0].size, parts[0][3]
    width, height = right - x, bottom - y
    source = pixels[y:bottom, x:right]
    base = source.copy()
    ink = np.zeros((len(parts) * 16, width), bool)
    shadow = np.zeros_like(ink)
    samples, advances, offsets = [], [], []
    for i, (line, box, mask, plate) in enumerate(parts):
        l, t, r, b = box
        if (
            t - y != 16 * i
            or line.size != size
            or plate.shade != first.shade
            or plate.outline != first.outline
            or (plate.protected and len(parts) > 1)
        ):
            return
        left, stop = l - x, r - x
        band = slice(t - y, b - y)
        if len(parts) > 1 and (
            not np.all(base[band, :left] == plate.pixels[:, :1])
            or not np.all(base[band, stop:] == plate.pixels[:, -1:])
        ):
            return
        ink[band, left:stop] = mask
        shadow[band, left:stop] = plate.shadow
        base[band, left:stop] = plate.pixels
        if i + 1 < len(parts) and np.ptp(source[b - y : (i + 1) * 16], axis=1).any():
            return
        offsets.append(left)
        starts = (
            [0]
            + [max(c.origin, prev.hit.right) - x for prev, c in zip(line.letters, line.letters[1:])]
            + [stop]
        )
        advances.append(np.diff(starts).tolist())
        for start, end in zip(starts, starts[1:]):
            yy, xx = np.nonzero(ink[band, start:end])
            samples.append((i, start, yy, xx, palette[source[t - y + yy, start + xx]]))

    atlas, styles, custom = _sample_style_slots(samples, tables)
    lines = []
    active = "0"
    for i, (line, _, _, _) in enumerate(parts):
        text = []
        start = 0
        for letter, step in zip(line.letters, advances[i]):
            marker = styles[i, start]
            if marker != active:
                text.append(f"\\C[{marker}]")
                active = marker
            text.append(letter.variant.char.replace("\\", "\\\\"))
            start += step
        lines.append("".join(text))

    bounds = [x, y, right, bottom]
    background = np.pad(base, ((0, len(ink) - height), (0, 0)), mode="edge")
    row = dict(
        x=x,
        y=y,
        width=width,
        height=height,
        kind="fixed",
        text="\n".join(lines),
        advances=advances,
        spills={},
        ink=_pack_mask(ink),
        ink_palette=_pack_pixels(source[ink[:height]]),
        atlas=atlas,
        styles=custom,
        background=_pack_pixels(background),
        shadow=first.shade,
        limits=bounds,
        placement={"align": "left", "bounds": bounds.copy()},
    )
    if any(offsets):
        row["placement"]["row_indents"] = offsets
    if first.protected:
        row["preserved_pixels"] = first.protected
    if first.shade is not None:
        row["source_shadow"] = _pack_mask(shadow)
        original = source[shadow[:height]]
        if np.any(original != first.shade):
            row["source_shadow_colors"] = _pack_pixels(original)
    if first.outline:
        row["outline"] = first.outline
    if size != 12:
        row["font_size"] = size
    if atlas is None and len(custom) == 1:
        row["source_default_style"] = next(iter(custom))
    return row


def _prove_line(line, pixels, palette, occupied, alpha, pending=None):
    # Prefixes remain on the original image, outside the writable region.
    prefix = re.match(r"(?:[◆●]+|[A-Za-zＡ-Ｚａ-ｚ]{1,6}(?:[:：]|[+＋](?=[←↑→↓])))", line.text)
    protected = 0
    if prefix:
        protected = line.letters[prefix.end() - 1].hit.right
        line = line._replace(letters=line.letters[prefix.end() :])
    if not _substantial(line):
        return
    h, w = pixels.shape
    l, top, r, end = line.box
    first, last = line.letters[0], line.letters[-1]
    left = max(protected, first.origin)
    # A bearing may overlap a panel border. Never include a distinct solid
    # rail in the writable box just because the first glyph has left padding.
    while left < l:
        rail = pixels[max(0, top) : end, left]
        if not rail.size or np.ptp(rail) or np.any(pixels[max(0, top) : end, left + 1] == rail[0]):
            break
        left += 1
    right = min(w, max(r + 1, last.origin + last.variant.advance))
    while right > r + 1:
        rail = pixels[max(0, top) : end, right - 1]
        if not rail.size or np.ptp(rail) or np.any(pixels[max(0, top) : end, right - 2] == rail[0]):
            break
        right -= 1
    # Prefer a fully witnessed rim over its interior, which can look like plain paper.
    for outline in (2, 1, 0):
        if outline:
            box = (
                max(protected, l - outline),
                max(0, top - outline),
                min(w, r + outline),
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
        if alpha[tile[ink]].any() or _adjacent(pixels, box, ink, line.size, protected):
            continue
        plate = prove_background(pixels, box, ink, palette, outline=outline)
        if plate is not None:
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


def fields(pixels, palette, lines, tables, *, transparency=None, existing=(), sheet=False, pending=None):
    """Only this gate may turn candidate text into editable fields."""
    alpha = np.zeros(256, bool)
    if isinstance(transparency, int):
        alpha[transparency] = True
    elif isinstance(transparency, bytes):
        alpha[: len(transparency)] = np.frombuffer(transparency, np.uint8) != 255
    occupied = [(r["x"], r["y"], r["x"] + r["width"], r["y"] + r["height"]) for r in existing]
    proved = []
    for line in lines:
        result = _prove_line(line, pixels, palette, occupied, alpha, pending)
        if result:
            occupied.append(result[1])
            proved.append(result)
    if (proved or pending) and (face := decoration.control_surface(pixels, palette)) is not None:
        if pending:
            pending.clear()
        proved = [p for p in proved if decoration.independent_value(pixels, p[1], p[3].pixels, face)]
    proved.sort(key=lambda p: (p[1][1], p[1][0]))
    proved = [p for p in proved if len(p[0].letters) > 1 or _in_column(p, proved)]
    if not sheet and not existing and len(proved) == 1 and _balanced(proved[0][0].text, quotes=True):
        banner = _banner(proved[0], pixels, palette, tables)
        if banner:
            return [banner]
    rows = [(box[0], box[1], line.text) for line, box, _, _ in proved]
    groups = {g[0]: g for g in joining.paragraphs(rows)}
    regions = []
    i = 0
    while i < len(proved):
        if i in groups and not existing and _balanced("".join(rows[j][2] for j in groups[i])):
            group = groups[i]
            block = _region([proved[j] for j in group], pixels, palette, tables)
            if block:
                regions.append(block)
                i = group[-1] + 1
                continue
        # An unmatched quotation can be the surviving half of a longer line.
        text = rows[i][2]
        if _balanced(text, quotes=True):
            regions.append(_region([proved[i]], pixels, palette, tables))
        i += 1
    return regions


def recognize(image, tables, *, existing=(), sheet=False, pending=None):
    indexed = _indexed(image)
    if indexed is None:
        return
    pixels = np.asarray(indexed)
    palette = _palette(indexed)
    scale = 1
    if not sheet and not existing and not any(d % 2 for d in pixels.shape):
        small = pixels[::2, ::2]
        if (
            np.array_equal(small, pixels[1::2, ::2])
            and np.array_equal(small, pixels[::2, 1::2])
            and np.array_equal(small, pixels[1::2, 1::2])
        ):
            pixels, scale = small, 2
    candidates = list(joining.lines(locate(pixels, palette)))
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
        transparency=indexed.info.get("transparency"),
    )
    if regions:
        return image, scale, regions
