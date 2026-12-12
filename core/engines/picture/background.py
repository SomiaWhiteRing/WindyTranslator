"""Prove a removable pixel layer from the exposed background and a measured cast."""

from typing import NamedTuple

import numpy as np

from .bitmap import _cast_shadow


class Plate(NamedTuple):
    pixels: np.ndarray
    shade: int | None
    shadow: np.ndarray
    outline: int
    protected: tuple = ()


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


def _scanlines(tile, free, palette):
    if not free.any(axis=1).all():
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


def _periodic(pixels, box, tile, free, colors):
    """Infer a repeating source tile. Require consensus underneath every stroke."""
    left, top, right, bottom = box
    width = right - left
    # Reject an offset at its first conflict with the revealed paper.
    for period in range(2, min(width, pixels.shape[1] // 2 + 1, 65)):
        pairs = free[:, period:] & free[:, :-period]
        if pairs.sum() < period or np.any(pairs & (tile[:, period:] != tile[:, :-period])):
            continue
        # Avoid a large phase space on long strips without vertical repeats.
        if period > max(tile.shape[0], pixels.shape[0] // 2):
            break
        # Count witnesses in the paper palette only. Other labels can share
        # the same texture phase but cannot supply the missing background.
        y0, x0 = max(0, top - 3 * period), max(0, left - 8 * period)
        band = pixels[y0 : bottom + 3 * period, x0 : right + 8 * period]
        phases = (np.arange(len(band))[:, None] % period) * period + np.arange(band.shape[1]) % period
        patch = phases[top - y0 : bottom - y0, left - x0 : right - x0]
        ids = phases * 256 + band
        keep = np.isin(band, colors)
        keep[top - y0 : bottom - y0, left - x0 : right - x0] = free
        votes = np.bincount(ids[keep], minlength=period * period * 256).reshape(-1, 256)
        plate = votes.argmax(1)[patch].astype(np.uint8)
        if not np.array_equal(plate[free], tile[free]):
            continue
        support = votes.max(1)
        if np.all(((support >= 2) & (2 * support > votes.sum(1)))[patch[~free]]):
            return plate


def _rims(ink):
    rim = np.zeros_like(ink)
    rim[1:] |= ink[:-1]
    rim[:-1] |= ink[1:]
    rim[:, 1:] |= ink[:, :-1]
    rim[:, :-1] |= ink[:, 1:]
    yield 4, rim & ~ink
    rim[1:, 1:] |= ink[:-1, :-1]
    rim[:-1, 1:] |= ink[1:, :-1]
    rim[1:, :-1] |= ink[:-1, 1:]
    rim[:-1, :-1] |= ink[1:, 1:]
    yield 8, rim & ~ink


def prove_background(pixels, box, ink, palette, *, outline=False):
    """Test whole layers, never individual pixels guessed to be defects."""
    x, y, r, b = box
    tile = pixels[y:b, x:r]
    variants = _rims(ink) if outline else ((0, np.zeros_like(ink)), (0, _cast_shadow(ink)))
    for edge, shadow in variants:
        shade = None
        if shadow.any():
            shades = tile[shadow]
            shade = int(np.bincount(shades).argmax())
            if np.any(tile[ink] == shade) or (edge and np.ptp(shades)):
                continue
        free = ~(ink | shadow)
        protected = ()
        base = _scanlines(tile, free, palette)
        if base is None:
            base, protected = _border_art(pixels, box, free)
        if base is None:
            colors = np.unique(tile[free])
            if len(colors) == 2:
                base = _two_tone(pixels, box, free, colors)
            if base is None and len(colors) > 1 and not np.isin(tile[ink], colors).any():
                base = _periodic(pixels, box, tile, free, colors)
        if base is None or np.any(tile[ink] == base[ink]):
            continue
        if shade is not None:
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
