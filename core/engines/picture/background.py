"""Prove a removable pixel layer from the exposed background and a measured cast."""

from typing import NamedTuple

import numpy as np

from .bitmap import OUTLINES, _cast_shadow


class Plate(NamedTuple):
    pixels: np.ndarray
    shade: int | None
    shadow: np.ndarray
    outline: int
    protected: tuple = ()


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


def _border_art(pixels, box, free):
    """Keep marks continuing into the field from above or below on flat paper."""
    x, y, r, b = box
    tile = pixels[y:b, x:r]
    interior = tile[1:-1][free[1:-1]]
    if not interior.size or np.ptp(interior):
        return None, ()
    paper = interior[0]
    marks = free & (tile != paper)
    if not marks.any():
        return None, ()
    for row, outside in ((0, y - 1), (-1, b)):
        cols = np.flatnonzero(marks[row])
        if not cols.size:
            continue
        if not 0 <= outside < len(pixels):
            return None, ()
        adjacent = pixels[outside, np.clip(x + cols[:, None] + [-1, 0, 1], 0, pixels.shape[1] - 1)]
        if not (adjacent == tile[row, cols, None]).any(1).all():
            return None, ()
    positions = tuple(map(tuple, np.argwhere(marks)[:, ::-1].tolist()))
    return np.where(marks, tile, paper), positions


def _scanlines(pixels, box, tile, free, palette):
    if not free.any(axis=1).all():
        # A dense outline may hide an entire scanline. Both sides must
        # independently continue the same paper across the missing row.
        x, y, r, b = box
        visible = tile[free]
        if not x or r == pixels.shape[1] or not visible.size or np.ptp(visible):
            return
        missing = ~free.any(axis=1)
        if np.all(pixels[y:b, [x - 1, r]][missing] == visible[0]):
            return np.full_like(tile, visible[0])
        return
    sample = tile[np.arange(len(tile)), free.argmax(axis=1)]
    if np.any((tile != sample[:, None]) & free):
        # Palette reduction can put adjacent samples of one gradient in
        # neighbouring 5-bit bins. Never change any of the exposed samples.
        y, x = np.nonzero(free)
        colors = palette[tile[y, x]].astype(np.int16)
        if np.any(np.abs(colors - palette[sample[y]]) > 8):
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


def _periodic(pixels, box, tile, free):
    """Infer a repeating source tile. Require consensus underneath every stroke."""
    left, top, right, bottom = box
    width = right - left
    paper = np.zeros(256, bool)
    paper[tile[free]] = True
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
        phases = (np.arange(len(band))[:, None] % period) * period + np.arange(band.shape[1]) % period
        patch = phases[top - y0 : bottom - y0, left - x0 : right - x0]
        ids = phases * 256 + band
        keep = np.ones(band.shape, bool)
        keep[top - y0 : bottom - y0, left - x0 : right - x0] = free
        votes = np.bincount(ids[keep], minlength=period * period * 256).reshape(-1, 256)
        # A short label can hide every occurrence of a rare colour in
        # the field. Only an entirely unwitnessed phase can use that wider
        # palette, and the same majority proof applies outside the field.
        seen = votes[:, paper].any(axis=1)
        outside = ~np.isin(np.arange(256), tile[~free])
        votes *= np.where(seen[:, None], paper, outside)
        plate = votes.argmax(1)[patch].astype(np.uint8)
        if not np.array_equal(plate[free], tile[free]):
            continue
        support = votes.max(1)
        if np.all(((support >= 2) & (2 * support > votes.sum(1)))[patch[~free]]):
            return plate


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
            if np.any(tile[ink] == shade) or (edge and np.ptp(shades)):
                continue
        free = ~(ink | shadow)
        protected = ()
        base = _scanlines(pixels, box, tile, free, palette)
        if base is None:
            base, protected = _border_art(pixels, box, free)
        if base is None:
            colors = np.unique(tile[free])
            if len(colors) == 2:
                base = _two_tone(pixels, box, free, colors)
            if base is None and len(colors) > 1 and not np.isin(tile[ink], colors).any():
                repeats.append((free, edge, shadow))
        if base is not None:
            yield base, edge, shadow, protected
    for free, edge, shadow in repeats:
        yield _periodic(pixels, box, tile, free), edge, shadow, ()


def prove_background(pixels, box, ink, palette, *, outline=0):
    """Test whole layers, never individual pixels guessed to be defects."""
    x, y, r, b = box
    tile = pixels[y:b, x:r]
    for base, edge, shadow, protected in _backgrounds(pixels, box, ink, palette, outline):
        if base is None or np.any(tile[ink] == base[ink]):
            continue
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
        return Plate(base, shade, shadow, edge, protected)
