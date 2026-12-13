"""Convert complete, independently erasable glyph runs to PictureText regions."""

import re
import unicodedata
from typing import NamedTuple

import numpy as np

from core.engines.rm_small_text import locate
from core.utils.text_processing import has_japanese_letters

from . import decoration, joining
from .bitmap import _cast_shadow, _indexed, _pack_mask, _pack_pixels, _palette, _sample_style_slots
from .background import ExposedBand, Plate, prove_background, same_tone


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
    """A short label needs neighbours verified on the same regular column."""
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


def _complete(proof, pixels):
    line, (x, y, right, bottom), _, plate = proof
    if _balanced(line.text, quotes=True):
        return True
    # A speaker can use an opening quote alone as a speech marker. Only
    # accept this reading if the continuation area is demonstrably empty.
    if not line.text.startswith("「") or not _balanced(line.text[1:], quotes=True):
        return False
    tail = pixels[y:bottom, right:right+line.size]
    below = pixels[bottom:bottom+line.size, x:right]
    return (tail.shape[1] == len(below) == line.size and np.all(tail == plate.pixels[:, -1:])
            and not np.ptp(below, axis=1).any())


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
    active = np.zeros(256, bool)
    active[pixels[y:bottom, x:right][ink]] = True
    band = pixels[y:bottom]
    paper = np.unique(band[:, x:right][~ink])
    stop = min(column_end or band.shape[1], right + size // 2)
    for side in (band[:, max(protected, x - size // 2) : x][:, ::-1], band[:, right:stop]):
        # A solid separator closes the column. Blank paper does not.
        occupied = active[side]
        rails = np.flatnonzero((np.ptp(side, axis=0) == 0) & ~np.isin(side[0], paper))
        if rails.size:
            occupied = occupied[:, : rails[0]]
        if occupied.sum() >= 2:
            return True
    return False


def _include_sprites(tile, ink, cells):
    """An inline cell must be distinct from the text on otherwise solid paper."""
    free = ~ink
    for x, width in cells:
        free[:, x:x + width] = False
    paper = np.unique(tile[free])
    if len(paper) != 1:
        return False
    pen = np.unique(tile[ink])
    for x, width in cells:
        patch = tile[:, x:x + width]
        if not (patch == paper[0]).any() or np.isin(patch[patch != paper[0]], pen).all():
            return False
        ink[:, x:x + width] = patch != paper[0]
    return True


def _region(parts, pixels, palette, tables, *, align="left", pitch=16):
    """Serialize only verified fields. Blank space between lines is checked too."""
    x = min(part[1][0] for part in parts)
    right = max(part[1][2] for part in parts)
    if align == "center":
        x = min(x, pixels.shape[1] - right)
        right = pixels.shape[1] - x
    y, bottom = parts[0][1][1], parts[-1][1][3]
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
            or plate.outline != first.outline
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
        if i + 1 < len(parts):
            gap = source[b-y:parts[i+1][1][1]-y]
            if not same_tone(gap, gap[:, :1], palette):
                return
        offsets.append(left)
        starts = (
            [0]
            + [max(c.origin, prev.hit.right) - x for prev, c in zip(line.letters, line.letters[1:])]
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

    bounds = [x, y, right, bottom]
    indices = np.minimum(np.add.outer(baselines, np.arange(16)).ravel(), height - 1)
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
        ink_palette=_pack_pixels(source[indices][ink]),
        atlas=atlas,
        styles=custom,
        background=_pack_pixels(base[indices]),
        shadow=first.shade,
        limits=bounds,
        placement={"align": align, "bounds": bounds.copy()},
    )
    if pitch != 16:
        row["row_pitch"] = pitch
    if len(parts) == 1 and parts[0][0].column_end is not None:
        row["preserve_right_margin"] = True
    if any(start != i * pitch for i, start in enumerate(baselines)):
        row["source_baselines"] = baselines
        row["source_background"] = _pack_pixels(base)
    if align == "left" and any(offsets):
        row["placement"]["row_indents"] = offsets
    if first.protected:
        row["preserved_pixels"] = first.protected
    if first.shade is not None:
        row["source_shadow"] = _pack_mask(shadow)
        original = source[indices][shadow]
        if np.any(original != first.shade):
            row["source_shadow_colors"] = _pack_pixels(original)
    if first.outline:
        row["outline"] = first.outline
    if sprites:
        row["inline_art"] = sprites
    elif all(c.variant.bold for line, *_ in parts for c in line.letters if c.hit.shape.anchor):
        row["bold"] = True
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
    elif line.text.startswith(("・", "･")) and len(line.letters) > 1:
        mark, following = line.letters[:2]
        if mark.origin + mark.variant.advance != following.origin:
            protected = mark.hit.right
            line = line._replace(letters=line.letters[1:])
    if not (_substantial(line) or re.fullmatch(r"[一-鿿][+＋－-]\d+", line.text)) or _crosses_baseline(line, pixels):
        return
    h, w = pixels.shape
    l, top, r, end = line.box
    first, last = line.letters[0], line.letters[-1]
    # Measure from the ink outwards. The nominal cell may cross a panel
    # border or extend off the canvas, especially for opening punctuation.
    band = pixels[max(0, top):end]
    left = max(protected, first.origin)
    right = min(line.column_end or w, max(r + 1, last.end))
    for col in range(l - 1, left - 1, -1):
        if not np.ptp(band[:, col]) and not np.any(band[:, col + 1] == band[0, col]):
            left = col + 1
            break
    for col in range(r + 1, right):
        if not np.ptp(band[:, col]) and not np.any(band[:, col - 1] == band[0, col]):
            right = col
            break
    cells = [(c.origin - left, c.variant.advance) for c in line.letters if c.variant.char == "\ufffc"]
    # Prefer a fully witnessed rim over its interior, which can look like plain paper.
    for outline in ((0,) if cells else (2, 1, 0)):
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
        if alpha[tile[ink]].any() or _adjacent(pixels, box, ink, line.size, protected, line.column_end):
            continue
        if cells and (len(tile) != line.size or not _include_sprites(tile, ink, cells)):
            return
        plate = prove_background(pixels, box, ink, palette, outline=outline)
        if plate is not None:
            return line, box, ink, plate
        if (
            not outline
            and pending is not None
            and len(line.letters) > 1 and _substantial(line)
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
           or line.box[3] > h or re.search(r"[\ufffc:：◆★※【】［］\[\]]", line.text) for line in lines):
        return
    # Ignore the bevel of a shallow panel. Uniform scanlines can be
    # horizontal rules, but cannot constitute a row of glyphs.
    body = pixels[:, size // 2:w - size // 2] if compact else pixels
    yy = np.flatnonzero(np.ptp(body, axis=1))
    if not len(yy) or abs(int(yy[0] + yy[-1]) + 1 - h) > size // 2:
        return
    bands = np.split(yy, np.flatnonzero(np.diff(yy) > (1 if compact else 2)) + 1)
    if (any(not size // 2 <= len(b) <= size + 1 for b in bands)
            or any(not size <= b[0] - a[0] <= 18 for a, b in zip(bands, bands[1:]))):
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
    steps = [b - a for a, b in zip(tops, tops[1:])]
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
        parts = [_prove_line(line, pixels, palette, (), alpha) for line in lines]
    if not parts or not all(parts):
        return []
    region = _region(parts, pixels, palette, tables, align=align, pitch=pitch)
    return [region] if region else []


def fields(pixels, palette, lines, tables, *, transparency=None, existing=(), sheet=False, pending=None):
    """Only this gate may turn candidate text into editable fields."""
    alpha = np.zeros(256, bool)
    if isinstance(transparency, int):
        alpha[transparency] = True
    elif isinstance(transparency, bytes):
        alpha[: len(transparency)] = np.frombuffer(transparency, np.uint8) != 255
    occupied = [(r["x"], r["y"], r["x"] + r["width"], r["y"] + r["height"]) for r in existing]
    if lines and not existing and not sheet:
        regions = _block_fields(lines, pixels, palette, tables, alpha)
        if regions is not None:
            return regions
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
    proved = [p for p in proved if (len(p[0].letters) > 1 and _substantial(p[0])) or _in_column(p, proved)]
    if (proved and (len(proved) < len(lines) or any(not _balanced(p[0].text) for p in proved))
            and joining.interrupted(lines)):
        return []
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
        if _complete(proved[i], pixels):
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
