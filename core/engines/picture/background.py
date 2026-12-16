"""Prove a removable pixel layer from the exposed background and a measured cast."""

from typing import NamedTuple

import numpy as np

from .bitmap import OUTLINES, _cast_shadow, _SystemTables


class Plate(NamedTuple):
    pixels: np.ndarray
    shade: int | None
    shadow: np.ndarray
    outline: int
    protected: tuple = ()
    source_only: bool = False
    sampled_repeat: bool = False
    inner_shadow: int | None = None

    @classmethod
    def from_rgb(cls, tile, palette, exposed, covered, paper, shadow):
        """Map only covered pixels back to observed indices, leaving aliases intact."""
        lookup = {bytes(palette[i]): i for i in np.unique(exposed)}
        colors, inverse = np.unique(paper[covered], axis=0, return_inverse=True)
        if any(bytes(c) not in lookup for c in colors):
            return
        background = tile.copy()
        background[covered] = np.array([lookup[bytes(c)] for c in colors])[inverse.ravel()]
        return cls(background, int(tile[shadow][0]), shadow, 0)


class ExposedBand(NamedTuple):
    """Only original, visible samples may witness pixels hidden in another image."""

    key: tuple
    rgb: np.ndarray
    visible: np.ndarray
    shadow: np.ndarray

    @classmethod
    def measure(cls, pixels, palette, box, ink):
        x, y, r, b = box
        if not y or b >= len(pixels):
            return
        tile = pixels[y:b, x:r]
        shadow = _cast_shadow(ink)
        if not shadow.any() or np.ptp(tile[shadow]) or tile[shadow][0] in tile[ink]:
            return
        band = pixels[y:b]
        visible = np.ones(band.shape, bool)
        visible[:, x:r] = ~(ink | shadow)
        if np.isin(band[visible], tile[ink | shadow]).any():
            return
        # Require identical untouched scanlines on both sides of the band.
        key = pixels.shape, x, y, b, palette[pixels[[y - 1, b]]].tobytes()
        return cls(key, palette[band], visible, shadow)

    @staticmethod
    def combine(bands):
        paper = np.zeros_like(bands[0].rgb)
        known = np.zeros_like(bands[0].visible)
        for band in bands:
            common = known & band.visible
            if not np.array_equal(paper[common], band.rgb[common]):
                return
            paper[band.visible] = band.rgb[band.visible]
            known |= band.visible
        if known.all():
            return paper


def _border_art(pixels, box, ink, shadow, shade):
    """Keep neighbouring artwork, including pixels covering the projected cast."""
    x, y, r, b = box
    tile = pixels[y:b, x:r]
    free = ~(ink | shadow)
    interior = tile[1:-1, 2:-2][free[1:-1, 2:-2]]
    if not interior.size or np.ptp(interior):
        return None, ()
    paper = interior[0]
    marks = free & (tile != paper)
    if shade is not None:
        marks |= shadow & (tile != paper) & (tile != shade)
    if not marks.any():
        return None, ()
    remaining = marks.copy()
    for row, outside in ((0, y - 1), (-1, b)):
        cols = np.flatnonzero(marks[row])
        if cols.size and 0 <= outside < len(pixels):
            adjacent = pixels[outside, np.clip(x + cols[:, None] + [-1, 0, 1], 0, pixels.shape[1] - 1)]
            remaining[row, cols] &= ~(adjacent == tile[row, cols, None]).any(1)
    for edge, outside in ((slice(0, 2), x - 1), (slice(-2, None), r)):
        if not remaining[:, edge].any() or not 0 <= outside < pixels.shape[1]:
            continue
        adjacent = pixels[y:b, outside]
        rows, cols = np.nonzero(remaining[:, edge])
        visible = tile[:, edge][rows, cols]
        if (not np.ptp(adjacent) and (visible == adjacent[0]).all()
                or not np.ptp(tile[ink]) and np.unique(adjacent).size >= 3 and not np.isin(visible, tile[ink]).any()
                and np.all(np.any(adjacent[np.clip(rows[:, None]+[-1, 0, 1], 0, len(tile)-1)] != paper, axis=1))):
            remaining[:, edge] = False
    if remaining.any():
        return None, ()
    positions = tuple(map(tuple, np.argwhere(marks)[:, ::-1].tolist()))
    return np.where(marks, tile, paper), positions


def same_tone(samples, expected, palette):
    """Check a gradient row at source precision, including expanded 5-bit colours."""
    if np.all(samples == expected):
        return True
    actual, reference = palette[samples], palette[np.broadcast_to(expected, samples.shape)]
    delta = np.abs(actual.astype(np.int16) - reference)
    # A single step in a 5-bit ramp expands to 8 or 9. Only accept 9
    # when both endpoints really are levels of that ramp.
    if not (delta > 8).any():
        return True
    levels = np.rint(np.arange(32) * 255 / 31).astype(np.uint8)
    return (delta.max() == 9 and np.isin(actual[delta > 8], levels).all()
            and np.isin(reference[delta > 8], levels).all())


def _scanlines(pixels, box, tile, free, palette):
    if not free.any(axis=1).all():
        # A dense outline may hide an entire scanline. Both sides must
        # independently continue the same paper across the missing row.
        x, y, r, b = box
        visible = tile[free]
        if not visible.size or np.ptp(visible):
            return
        if not x or r == pixels.shape[1]:
            return
        missing = ~free.any(axis=1)
        if np.all(pixels[y:b, [x - 1, r]][missing] == visible[0]):
            return np.full_like(tile, visible[0])
        return
    sample = tile[np.arange(len(tile)), free.argmax(axis=1)]
    if np.any((tile != sample[:, None]) & free):
        y, x = np.nonzero(free)
        if not same_tone(tile[y, x], sample[y], palette):
            return
        votes = np.bincount(y * 256 + tile[y, x], minlength=len(tile) * 256)
        sample = votes.reshape(-1, 256).argmax(axis=1).astype(np.uint8)
    return np.where(free, tile, sample[:, None])


def _two_tone(pixels, box, free, colors):
    """A checker pattern factors into a row phase XOR a column phase."""
    # Propagate only between rows and columns linked by visible samples.
    # Disconnected components leave at least two possible fills.
    x, y, right, bottom = box
    top = max(0, y - 2)
    tile = pixels[top : bottom + 2, x:right]
    support = np.isin(tile, colors)
    support[y - top : bottom - top] = free
    free = support
    bits = tile == colors[1]
    rows = np.full(len(tile), -1, np.int8)
    cols = np.full(tile.shape[1], -1, np.int8)
    rows[free.sum(axis=1).argmax()] = 0
    while (cols < 0).any() or (rows < 0).any():
        yy, xx = np.nonzero(free & (rows[:, None] >= 0) & (cols < 0))
        cols[xx] = bits[yy, xx] ^ rows[yy]
        ry, cx = np.nonzero(free & (rows[:, None] < 0) & (cols >= 0))
        rows[ry] = bits[ry, cx] ^ cols[cx]
        if not len(cx) and not len(xx):
            return
    result = colors[rows[:, None] ^ cols]
    if np.ptp(rows) and np.ptp(cols) and np.array_equal(result[free], tile[free]):
        return result[y - top : bottom - top]


def _repeat_plate(band, area, phases, tile, free, *, row_period=None):
    """A matching period is only a proposal. Verify the exposed pixels and each hidden phase."""
    keep = np.ones(band.shape, bool)
    if row_period:
        # Don't let texture in neighbouring panels outvote an entire
        # exposed period of flat paper on this particular scanline.
        lo = np.min(tile, axis=1, initial=255, where=free)
        hi = np.max(tile, axis=1, initial=0, where=free)
        flat = (lo == hi) & (free.sum(axis=1) >= row_period)
        keep[flat] = band[flat] == lo[flat, None]
    keep[area] = free
    ids = phases * 256 + band
    counts = (int(phases.max()) + 1) * 256
    votes = np.bincount(ids[keep], minlength=counts).reshape(-1, 256)
    paper = np.zeros(256, bool)
    paper[tile[free]] = True
    # Never borrow ink from nearby labels. If this word hides a colour
    # entirely, require independent observations outside the word.
    seen = votes[:, paper].any(axis=1)
    votes *= np.where(seen[:, None], paper, ~np.isin(np.arange(256), tile[~free]))
    patch = phases[area]
    plate = votes.argmax(1)[patch].astype(np.uint8)
    if not np.array_equal(plate[free], tile[free]):
        return
    support = votes.max(1)
    if np.all(((support >= 2) & (2 * support > votes.sum(1)))[patch[~free]]):
        return plate


def _periodic(pixels, box, tile, free):
    """Locate both tiled surfaces and horizontal repeats across a change of background."""
    left, top, right, bottom = box
    width = right - left
    for period in range(2, min(64, min(pixels.shape) // 2) + 1):
        pairs = free[:, period:] & free[:, :-period]
        if np.any(pairs & (tile[:, period:] != tile[:, :-period])):
            continue
        if pairs.sum() < period:
            # Look beyond the box only when another patch corroborates a
            # repeat. Unrelated motifs must not vote through a narrow slot.
            peers = [
                pixels[top:bottom, x : x + width]
                for x in (left - period, left + period)
                if 0 <= x <= pixels.shape[1] - width
            ]
            if not any(np.count_nonzero(free & (peer == tile)) * 2 >= free.sum() for peer in peers):
                continue
        y0, x0 = max(0, top - 3 * period), max(0, left - 8 * period)
        band = pixels[y0 : bottom + 3 * period, x0 : right + 8 * period]
        rows = np.arange(len(band))[:, None]
        columns = np.arange(band.shape[1]) % period
        area = np.s_[top-y0:bottom-y0, left-x0:right-x0]
        phases = (rows % period) * period + columns
        plate = _repeat_plate(band, area, phases, tile, free)
        if plate is not None:
            return plate, period
        if pairs.sum() >= period:
            # A stripe need not repeat vertically. Test the independent
            # rows and the two diagonal projections without guessing holes.
            strip = band[area[0]]
            phases = np.arange(len(tile))[:, None] * period + columns
            plate = _repeat_plate(strip, np.s_[:, area[1]], phases, tile, free, row_period=period)
            if plate is not None:
                return plate, period
            for slope in (-1, 1):
                phases = (columns + slope * rows) % period
                plate = _repeat_plate(band, area, phases, tile, free)
                if plate is not None:
                    return plate, period


def _layered(pixels, box, tile, free):
    """Find a repeat confined to one side of a flat panel boundary.

    A word may span two surfaces. A flat strip needs a visible sample
    on every scanline it occupies. The textured part needs an independent
    matching run at the same height. Conflicting fills disqualify it.
    """
    x, y, _, _ = box
    # Font bearings may cross the next panel. Only the footprint needs
    # reconstruction; keep the original pixels around it untouched.
    yy, xx = np.nonzero(~free)
    cut = np.s_[yy.min():yy.max()+1, xx.min():xx.max()+1]
    original = tile
    tile, free = tile[cut], free[cut]
    x += cut[1].start
    y += cut[0].start
    if not free.any(axis=1).all() or not free.any(axis=0).all():
        return
    for axis in (0, 1):
        # A change of surface is visible as a contiguous run of uniform
        # columns (or rows) with a colour absent from the other surface.
        lo = np.min(tile, axis=axis, where=free, initial=255)
        hi = np.max(tile, axis=axis, where=free, initial=0)
        uniform = lo == hi
        for color in np.unique(lo[uniform]):
            span = uniform & (lo == color)
            if span.sum() < 2 or np.count_nonzero(np.diff(span)) != 1:
                continue
            mask = np.broadcast_to(span if axis == 0 else span[:, None], tile.shape)
            visible = free & ~mask
            if (tile[visible] == color).any() or np.unique(tile[visible]).size < 2:
                continue
            # Evaluate whole copies. Isolated matching specks in artwork
            # never supply a pixel underneath a glyph.
            band = pixels[y:y+len(tile)]
            known = free | mask
            plate = np.where(mask, color, tile)
            paper = np.zeros(256, bool)
            paper[tile[visible]] = True
            required = visible.sum()
            for offset in range(band.shape[1]-tile.shape[1]+1):
                if abs(offset-x) < 2:
                    continue
                other = band[:, offset:offset+tile.shape[1]]
                observed = paper[other] & ~mask
                if (observed & visible).sum()*2 < required or ((tile != other) & observed & visible).any():
                    continue
                if ((plate != other) & observed & known).any():
                    break
                plate[observed] = other[observed]
                known |= observed
            else:
                if known.all():
                    result = original.copy()
                    result[cut] = plate
                    return result


def _rims(ink, radius):
    h, w = ink.shape
    padded = np.pad(ink, radius)
    for count, (reach, steps) in OUTLINES.items():
        if reach != radius:
            continue
        rim = np.zeros_like(ink)
        for dy, dx in steps:
            y, x = dy + radius, dx + radius
            rim |= padded[y : y + h, x : x + w]
        yield count, rim & ~ink


def _backgrounds(pixels, box, ink, palette, outline):
    """Check each local fill before considering repeats outside the field."""
    x, y, r, b = box
    tile = pixels[y:b, x:r]
    repeats = []
    variants = _rims(ink, outline) if outline else ((0, np.zeros_like(ink)), (0, _cast_shadow(ink)))
    for edge, shadow in variants:
        shade = None
        if shadow.any():
            shades = tile[shadow]
            shade = int(np.bincount(shades).argmax())
            if np.any(tile[ink] == shade):
                continue
            if edge and np.ptp(shades):
                # On a three-colour, isolated label, the actual rim may
                # have a broken pixel. Preserve its observed silhouette.
                actual = tile == shade
                free = tile[~(ink | actual)]
                if (not free.size or np.ptp(free) or np.ptp(tile[ink])
                        or 32 * np.count_nonzero(shadow ^ actual) > shadow.sum()
                        or np.count_nonzero(pixels != free[0]) != actual.sum() + ink.sum()):
                    continue
                yield np.full_like(tile, free[0]), edge, actual, (), False
                continue
        free = ~(ink | shadow)
        if not edge and shade is not None:
            # A resampled label can displace a cast locally or duplicate
            # one scanline. Require a single ink layer, shade and paper.
            actual = tile == shade
            supported = actual & shadow
            extra = actual & ~shadow
            if np.count_nonzero(actual ^ shadow) < supported.sum():
                dy, dx = np.nonzero(extra)
                aligned = not len(dy) or len(dy) > 1 and (not np.ptp(dx) or not np.ptp(dy))
                if not aligned:
                    near = np.lib.stride_tricks.sliding_window_view(np.pad(supported | ink, 1), (3, 3))
                    aligned = near[extra].any((1, 2)).all()
                if aligned:
                    paper = tile[~(ink | actual)]
                    if paper.size and not np.ptp(paper):
                        yield np.full_like(tile, paper[0]), edge, actual, (), False
                        continue
                    shadow = shadow | extra
                    free &= ~extra
        protected = ()
        base = _scanlines(pixels, box, tile, free, palette)
        if base is None:
            base, protected = _border_art(pixels, box, ink, shadow, shade)
        if base is None:
            colors, counts = np.unique(tile[free], return_counts=True)
            if len(colors) == 2:
                if (counts.min() == 1 and shadow.any() and not np.ptp(tile[shadow])
                        and not np.isin(tile[ink], colors).any()):
                    # Leave a solitary exposed fleck on the paper. Neither its
                    # colour nor its position is part of the measured cast.
                    base = np.where(free, tile, colors[counts.argmax()])
                    protected = tuple(map(tuple, np.argwhere(base != colors[counts.argmax()])[:, ::-1].tolist()))
                else:
                    base = _two_tone(pixels, box, free, colors)
                if base is None and shade is None and not np.ptp(tile[ink]) and not np.isin(tile[ink], colors).any():
                    # A different coloured border around an inset character
                    # is artwork. Only the common exposed paper can replace ink.
                    paper, edge_color = colors[counts.argsort()[::-1]]
                    accent = tile == edge_color
                    yy, xx = np.nonzero(accent)
                    inside = ink[yy.min():yy.max()+1, xx.min():xx.max()+1]
                    if np.ptp(xx) <= len(tile) and inside.any() and (
                            accent[yy.min(), xx.min():xx.max()+1].all()
                            and accent[yy.max(), xx.min():xx.max()+1].all()
                            and accent[yy.min():yy.max()+1, xx.min()].all()
                            and not inside[[0, -1]].any()):
                        base = np.where(ink, paper, tile)
                        protected = tuple(zip(xx.tolist(), yy.tolist()))
            if base is None and len(colors) > 1 and not np.isin(tile[ink], colors).any():
                repeats.append((free, edge, shadow))
        if base is not None:
            yield base, edge, shadow, protected, False
    for free, edge, shadow in repeats:
        result = _periodic(pixels, box, tile, free)
        if result is None:
            yield _layered(pixels, box, tile, free), edge, shadow, (), True
            continue
        plate, period = result
        # An exposed, textured scanline repeating across the panel
        # witnesses a common fill, not just a pattern behind one word.
        above, below = pixels[max(0, y - 2):y], pixels[b:b + 2]
        # Leave the bezel out, but require two complete repeats in the interior.
        border = len(tile) // 2
        margin = np.vstack((above, below))[:, border:-border]
        across = (margin[:, :-period] == margin[:, period:]).all(1)
        witnessed = margin.shape[1] >= 2*period and np.any(across & (np.ptp(margin, axis=1) != 0))
        yield plate, edge, shadow, (), not witnessed


def _window_paper(pixels, box, ink, palette, windows):
    """Match the game's tiled or stretched System window at the original phase."""
    x, y, r, b = box
    tile = pixels[y:b, x:r]
    shadow = _cast_shadow(ink)
    visible = ~(ink | shadow)
    if not shadow.any() or np.ptp(tile[shadow]) or np.unique(tile[visible]).size < 2:
        return
    shade = int(tile[shadow][0])
    if shade in tile[ink] or shade in tile[visible]:
        return
    yy = (2 * np.arange(y, b) + 1) * 16 // len(pixels)
    xx = (2 * np.arange(x, r) + 1) * 16 // pixels.shape[1]
    exposed = palette[tile[visible]]
    match = None
    tiled = np.ix_(np.arange(y, b) % 32, np.arange(x, r) % 32)
    for window in windows:
        for paper in (window[np.ix_(yy, xx)], window[tiled]):
            if not np.array_equal(paper[visible], exposed):
                continue
            if match is not None and not np.array_equal(match, paper):
                return
            match = paper
    if match is not None:
        return Plate.from_rgb(tile, palette, tile[visible], ~visible, match, shadow)


def prove_background(pixels, box, ink, palette, *, outline=0, tables=()):
    """Test whole layers, never individual pixels guessed to be defects."""
    x, y, r, b = box
    tile = pixels[y:b, x:r]
    if outline == 2:
        # A stroke around both the pen and its one-pixel cast. All
        # three layers must have distinct, completely observed colours.
        cast = _cast_shadow(ink)
        shades = tile[cast]
        if shades.size and not np.ptp(shades):
            for edge, rim in _rims(ink | cast, 1):
                border, paper = tile[rim], tile[~(ink | cast | rim)]
                if not border.size or not paper.size or np.ptp(border) or np.ptp(paper):
                    continue
                colors = {int(shades[0]), int(border[0]), int(paper[0])}
                if len(colors) == 3 and colors.isdisjoint(tile[ink].tolist()):
                    return Plate(np.full_like(tile, paper[0]), int(border[0]), rim | cast, edge,
                                 inner_shadow=int(shades[0]))
    for base, edge, shadow, protected, repeated in _backgrounds(pixels, box, ink, palette, outline):
        if base is None or np.any(tile[ink] == base[ink]):
            continue
        # Two near-black palette entries can pass the paper tolerance.
        # An exact cast covering every off-paper pixel is stronger evidence.
        if not outline and not shadow.any() and np.ptp(base):
            cast = _cast_shadow(ink)
            paper = tile[~(ink | cast)]
            if (cast.any() and paper.size and not np.ptp(paper) and not np.ptp(tile[cast])
                    and tile[cast][0] != paper[0] and tile[cast][0] not in tile[ink]):
                return Plate(np.full_like(tile, paper[0]), int(tile[cast][0]), cast, 0)
        shade = None
        if shadow.any():
            seen = shadow & (tile != base)
            if seen.sum() * 2 < shadow.sum():
                continue
            shades = tile[seen]
            spread = np.ptp(palette[shades], axis=0).max()
            contrast = np.abs(palette[tile[ink]].astype(np.int16) - palette[base[ink]]).max(1)
            if spread > contrast.mean() / 2:
                continue
            shade = int(np.bincount(shades).argmax())
            shadow = seen
        return Plate(base, shade, shadow, edge, protected, sampled_repeat=repeated)
    if not outline and not np.ptp(tile[ink]):
        # Flood-filled lettering can retain its old dark paper in
        # enclosed counters. Restore those holes only for source redraw.
        colors, counts = np.unique(tile[~ink], return_counts=True)
        if len(colors) == 2 and not np.isin(colors, tile[ink]).any():
            paper, dark = colors[counts.argsort()[::-1]]
            holes = tile == dark
            if (not holes[[0, -1]].any() and not holes[:, [0, -1]].any()
                    and np.all(palette[dark] <= palette[paper])):
                exposed = tile == paper
                touching = np.roll(exposed, 1, 0) | np.roll(exposed, -1, 0)
                touching |= np.roll(exposed, 1, 1) | np.roll(exposed, -1, 1)
                if not (holes & touching & ~_cast_shadow(ink)).any():
                    return Plate(np.full_like(tile, paper), int(dark), holes, 0, source_only=True)
    if not outline and isinstance(tables, _SystemTables):
        return _window_paper(pixels, box, ink, palette, tables.windows.values())
