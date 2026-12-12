"""Protect runtime digit inventories and control surfaces after glyph recognition."""

from collections import Counter

import numpy as np

from .bitmap import _indexed


def control_surface(pixels, palette):
    """Identify paper crossed by repeated bevels in both axes, without reading its labels."""
    light = palette.astype(np.int16).sum(1)
    neutral = np.ptp(palette, axis=1) <= 8
    faces = []
    for a in (pixels, pixels.T):
        paper, low, high, other = a[:-3], a[1:-2], a[2:-1], a[3:]
        bevel = (
            (paper == other)
            & neutral[paper]
            & neutral[low]
            & neutral[high]
            & (light[low] < light[paper])
            & (light[paper] < light[high])
        )
        stripes = np.flatnonzero(bevel.sum(1) >= 12)
        if len(stripes) < 2:
            return None
        faces.append(int(np.bincount(paper[stripes][bevel[stripes]]).argmax()))
    return faces[0] if faces[0] == faces[1] else None


def independent_value(pixels, box, paper, face):
    """On a form, only admit text on a separate flat, recessed input surface."""
    x, y, right, bottom = box
    if np.ptp(paper) or paper[0, 0] == face or y < 3 or bottom == len(pixels):
        return False
    # A recessed field has two continuous rails above its text. A label
    # embedded in a rail or a value sharing a button is not independent.
    surface = paper[0, 0]
    if np.any(pixels[bottom, x:right] != surface):
        return False
    rails = pixels[y - 3 : y, x:right]
    if np.ptp(rails, axis=1).any() or (rails[:, 0] != surface).sum() < 2:
        return False
    after = pixels[y:bottom, right:]
    edge = np.flatnonzero((after != surface).any(0))
    if not edge.size:
        return True
    rim = after[:, edge[0] : edge[0] + bottom - y]
    return not np.ptp(rim, axis=0).any()


def _numbered_sprite_frames(image, cols, rows):
    """Identify a frame inventory of consecutive numbers by repeated ink shapes."""
    w, h = image.width // cols, image.height // rows
    if cols * rows < 20 or not (1 <= h <= 16 and 1 <= w <= 48):
        return 0
    indexed = _indexed(image)
    if indexed is None:
        return 0
    pixels = np.asarray(indexed)
    cells = pixels.reshape(rows, h, cols, w).transpose(0, 2, 1, 3)
    shade = pixels[0, 0]
    shapes = []
    for row in cells:
        for cell in row:
            if np.any(cell[np.ix_([0, h - 1], [0, w - 1])] != shade):
                shapes.append(())
                continue
            ink = cell != shade
            xs = np.flatnonzero(ink.any(0))
            fields = np.split(xs, np.flatnonzero(np.diff(xs) > 1) + 1) if len(xs) else []
            sequence = []
            for field in fields:
                glyph = ink[:, field[0] : field[-1] + 1]
                yy = np.flatnonzero(glyph.any(1))
                glyph = glyph[yy[0] : yy[-1] + 1]
                sequence.append((glyph.shape, np.packbits(glyph).tobytes()))
            shapes.append(sequence)
    for start in (0, 1):
        digits, glyphs, counts = {}, {}, Counter()
        prefix = 0
        for i, shape in enumerate(shapes):
            number = str(i + start)
            if len(shape) != len(number):
                break
            if any(digits.get(d, ink) != ink or glyphs.get(ink, d) != d for d, ink in zip(number, shape)):
                break
            if len(set(zip(number, shape))) != len(set(number)) or len(set(number)) != len(set(shape)):
                break
            digits.update(zip(number, shape))
            glyphs.update(zip(shape, number))
            counts.update(number)
            prefix = i + 1
        if len(counts) == 10 and min(counts.values()) >= 2 and 4 * prefix >= 3 * len(shapes):
            return prefix
    return 0
