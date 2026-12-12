"""Read labels and dialogue inside RPG Maker windows."""

import zlib
from collections import Counter, defaultdict

import numpy as np

from core.engines.rm_small_text import _region as _small_bitmap_region
from core.engines.rm_small_text import cardinal_outline
from core.utils.text_processing import has_japanese_letters

from .bitmap import (
    COLOR,
    _cast_shadow,
    _ink_runs,
    _pack_mask,
    _pack_pixels,
    _rgb565,
    _sample_styles,
    _shift_ink,
    _spaced_line,
    _styled_lines,
    _unpack_pixels,
    decode_line,
)


def _region(a, x, top, right, nlines, profiles):
    """Recover every foreground and shadow pixel against a verified scanline background."""
    area = a[top : top + 16 * nlines, x:right]
    if area.shape != (16 * nlines, right - x) or area.shape[1] < 12:
        return None
    backgrounds = []
    for row in area:
        colors = np.bincount(row, minlength=256)
        backgrounds.append(colors.argmax())
    base = np.array(backgrounds, dtype=np.uint8)[:, None]
    different = area != base
    if not different.any() or different.mean() > 0.66:
        return None
    counts = Counter(area[different].tolist())
    for shadow in [None, *[c for c, _ in counts.most_common(3)]]:
        ink = different if shadow is None else different & (area != shadow)
        if shadow is not None:
            offset = _shift_ink(ink)
            if not np.array_equal(different & ~ink, offset & ~ink):
                continue
        for index in profiles:
            lines = []
            for i in range(nlines):
                mask = ink[i * 16 : i * 16 + 16]
                parsed = decode_line(mask, index)
                if parsed is None:
                    break
                lines.append(parsed)
            else:
                while lines and not lines[-1]:
                    lines.pop()
                if any(lines):
                    # Prefer the actual text origin over an equivalent layout padded
                    # by several synthetic spaces (e.g. centred battle prompts).
                    leading = sum(
                        next((start for ch, start, _ in row if ch.strip()), 0)
                        for row in lines
                    )
                    return (int(ink.sum()), -leading), (
                        x,
                        top,
                        right,
                        nlines,
                        lines,
                        ink,
                        base,
                        shadow,
                        index,
                    )
    # Some captured windows tile the same parchment twice vertically.
    # Recover covered pixels only when the two clean halves agree everywhere
    # they overlap and each hidden pixel has an unobstructed counterpart.
    if nlines == 4:
        for color, _ in counts.most_common(6):
            ink = area == color
            other_ink = np.roll(ink, 32, axis=0)
            if (ink & other_ink).any():
                continue
            other = np.roll(area, 32, axis=0)
            if np.any((area != other) & ~(ink | other_ink)):
                continue
            clean = np.where(ink, other, area)
            for index in profiles:
                lines = [decode_line(ink[i : i + 16], index) for i in range(0, 64, 16)]
                if None not in lines and any(lines):
                    while not lines[-1]:
                        lines.pop()
                    return (int(ink.sum()), 0), (x, top, right, nlines, lines, ink, clean, None, index)
    return None


def _tiled_dialogue_region(a, x, top, right, profiles):
    """Recover the window's repeated texture from other copies in the same panel."""
    area = a[top : top + 64, x:right]
    width = right - x
    if width < 64:
        return None
    # A colour that differs between both vertical copies is a possible ink.
    # No dominant-colour guess: each clean copy of each 32x32 phase must agree.
    changed = area[:32] != area[32:]
    colors = Counter(np.concatenate((area[:32][changed], area[32:][changed])).tolist())
    if not colors:
        return None
    samples = (np.pad(area.astype(np.int16), ((0, 0), (0, -width % 32)), constant_values=256)
               .reshape(2, 32, -1, 32).transpose(1, 3, 0, 2).reshape(32, 32, -1))
    for color, _ in colors.most_common(6):
        clean = (samples != color) & (samples != 256)
        low = np.min(samples, axis=2, where=clean, initial=256)
        high = np.max(samples, axis=2, where=clean, initial=-1)
        if not np.array_equal(low, high):
            continue
        base = np.tile(low.astype(np.uint8), (2, (width + 31) // 32))[:, :width]
        ink = area != base
        if not ink.any() or np.any(ink & (area != color)):
            continue
        for index in profiles:
            lines = [decode_line(ink[i:i + 16], index) for i in range(0, 64, 16)]
            if None not in lines and any(lines):
                while not lines[-1]:
                    lines.pop()
                leading = sum(next((start for char, start, _ in line if char.strip()), 0) for line in lines)
                return (int(ink.sum()), -leading), (x, top, right, 4, lines, ink, base, None, index)
    return None


def _patterned_strip(a, palette, left, right, profiles):
    """Read a caption over an indexed dither. Preserve the real, exposed pattern."""
    area = a[8:24, left:right]
    rgb = palette[area].astype(int)
    colors = np.unique(area)
    if not 2 <= len(colors) <= 48:
        return None
    masks = [area == c for c in colors]
    for component in (0, 1, 2):
        channel = rgb[:, :, component]
        for pivot in np.unique(channel)[1:]:
            masks.extend((channel >= pivot, channel < pivot))
    seen = set()
    for ink in masks:
        signature = ink.tobytes()
        if signature in seen or not ink.any() or ink[:1].any() or ink[14:].any():
            continue
        seen.add(signature)
        for index in profiles:
            line = decode_line(ink, index)
            if not line or not any(ch.strip() for ch, _, _ in line):
                continue
            offset = _shift_ink(ink)
            shadow_mask = offset & ~ink
            shadow_colors = np.unique(area[shadow_mask])
            options = (
                [int(shadow_colors[0]), None] if len(shadow_colors) == 1 else [None]
            )
            for shadow in options:
                covered = ink if shadow is None else ink | shadow_mask
                clean = area.copy()
                for y, row in enumerate(area):
                    visible = np.flatnonzero(~covered[y])
                    if not len(visible):
                        break
                    bg = rgb[y, visible]
                    # Background dithering may use neighbouring palette shades.
                    # This check never relaxes the foreground glyph/colour match.
                    if np.ptp(bg, axis=0).max() > 24:
                        break
                    hidden = np.flatnonzero(covered[y])
                    if len(hidden):
                        nearest = np.abs(hidden[:, None] - visible).argmin(axis=1)
                        clean[y, hidden] = row[visible[nearest]]
                else:
                    return (int(ink.sum()), 0), (left, 8, right, 1, [line], ink, clean, shadow, index)
    return None


def _rail_dither_line(a, profiles, bearings):
    """Recover a one-row window only when both exposed rails prove its dither."""
    h, w = a.shape
    if h != 32 or not 28 <= w <= 320 or w % 2:
        return
    left, right = 8, w - 8
    top, bottom = a[0, 4:-4], a[-3, 4:-4]
    if top.min() != top.max() or bottom.min() != bottom.max():
        return
    rail = a[8:24, right:right + 2]
    if not np.array_equal(a[8:24, left - 2:left], rail):
        return
    if np.count_nonzero(rail[:, 0] != rail[:, 1]) < 12:
        return

    area = a[8:24, left:right]
    background = np.tile(rail, (1, (right - left) // 2))
    changed = area != background
    result = None
    signature = None
    for shade in np.unique(area[changed]):
        shadow = changed & (area == shade)
        ink = changed & ~shadow
        if not ink.any() or ink[-1].any() or ink[:, -1].any():
            continue
        displaced = _shift_ink(ink)
        if not np.array_equal(displaced & ~ink, shadow):
            continue
        for profile in (*profiles, bearings.mixed):
            line = bearings.decode_cells(ink, profile)
            if not line or not has_japanese_letters("".join(ch for ch, _, _ in line)):
                continue
            key = int(shade), tuple(line)
            if result is not None and signature != key:
                return
            if result is None:
                signature = key
                result = (int(ink.sum()), 0), (
                    left, 8, right, 1, [line], ink, background, int(shade), profile,
                )
    return result


def _system_window_line(a, palette, tiles, profiles, bearings):
    """Remove a stretched RM System background only on exact pixel evidence."""
    h, w = a.shape
    if h < 32 or w < 28:
        return
    xs = (2 * np.arange(8, w - 8) + 1) * 32 // (2 * w)
    ys = (2 * np.arange(8, h - 8) + 1) * 32 // (2 * h)
    inner = a[8:-8, 8:-8]
    for tile in tiles:
        if not np.array_equal(palette[inner[0]], tile[ys[0], xs]):
            continue
        clean = tile[ys[:, None], xs]
        different = (palette[inner] != clean).any(2)
        rows = np.flatnonzero(different.any(1))
        if not len(rows) or rows[-1] - rows[0] >= 16 or different[-1].any():
            continue
        low = max(0, int(rows[-1]) - 15)
        high = min(len(inner) - 16, int(rows[0]))
        for y in sorted(range(low, high + 1), key=lambda y: abs(2 * y + 16 - len(inner))):
            area = inner[y : y + 16]
            marked = different[y : y + 16]
            for shade in np.unique(area[marked]):
                ink = marked & (area != shade)
                offset = _shift_ink(ink)
                if not ink.any() or not np.array_equal(marked & ~ink, offset & ~ink):
                    continue
                start = 0
                for profile in profiles:
                    line = decode_line(ink, profile)
                    if line:
                        break
                else:
                    parsed = _spaced_line(ink, bearings.strokes)
                    if not parsed:
                        continue
                    start, line = parsed
                    profile = "spaced"
                background = area[:, start:].copy()
                hidden = marked[:, start:]
                target = clean[y : y + 16, start:]
                for color in np.unique(target[hidden], axis=0):
                    donors = inner[~different & (clean == color).all(2)]
                    if not len(donors) or not (donors == donors[0]).all():
                        break
                    background[hidden & (target == color).all(2)] = donors[0]
                else:
                    return (int(ink.sum()), 0), (
                        8 + start,
                        8 + y,
                        w - 8,
                        1,
                        [line],
                        ink[:, start:],
                        background,
                        int(shade),
                        profile,
                    )


def _project_tiled_label(a, palette, tables, bearings):
    """Read a text strip only over a witnessed, unscaled project background tile."""
    height, width = a.shape
    tiles = getattr(tables, "project_pattern_tiles", ())
    if height != 32 or not 64 <= width <= 256 or not tiles:
        return None
    # The artwork and window chrome stay outside the inner label.
    x0 = 6
    interior = a[6:-6, x0:-x0]
    observed = palette[interior]
    columns = np.arange(interior.shape[1])
    rows = np.arange(len(interior))
    rail = [0, 1, len(interior) - 2, len(interior) - 1]
    area = interior[2:-2]
    results = {}
    for tile in tiles:
        for ty, tx in np.argwhere((tile == observed[0, 0]).all(2)):
            # Four complete exposed scanlines must independently agree.
            tiled_x = (columns + tx) % tile.shape[1]
            tiled_y = (rows + ty) % tile.shape[0]
            if not np.array_equal(tile[tiled_y[rail, None], tiled_x], observed[rail]):
                continue
            clean = tile[tiled_y[:, None], tiled_x]
            marked = (observed != clean).any(2)
            changes = marked[2:-2]
            if not changes.any():
                continue
            for shade in np.unique(area[changes]):
                ink = changes & (area != shade)
                cast = _cast_shadow(ink)
                if (not cast.any() or ink[-1].any() or ink[:, -1].any()
                        or not np.array_equal(changes & ~ink, cast)):
                    continue
                hit = _spaced_line(ink, bearings.strokes)
                if not hit or sum(has_japanese_letters(c) for c, _, _ in hit[1]) < 3:
                    continue
                start, seq = hit
                end = start + max(left + advance for _, left, advance in seq)
                if start < 0 or end > area.shape[1] or changes[:, :start].any() or changes[:, end:].any():
                    continue
                target = clean[2:-2, start:end]
                hidden = changes[:, start:end]
                fill = area[:, start:end].copy()
                for color in np.unique(target[hidden], axis=0):
                    donor = np.unique(interior[(clean == color).all(2) & ~marked])
                    if len(donor) != 1:
                        break
                    fill[hidden & (target == color).all(2)] = donor[0]
                else:
                    left, right = start + x0, end + x0
                    bounds = [left, 8, right, 24]
                    region = _sample_styles((left, 8, right, 1, [seq], ink[:, start:end],
                                             fill, int(shade), "anchored"), a, palette, tables)
                    region.update(kind="fixed", limits=bounds, preserve_right_margin=True,
                                  placement={"bounds": bounds.copy(), "align": "center"},
                                  source_shadow=_pack_mask(cast[:, start:end]))
                    results[left, right, tuple(seq), fill.tobytes()] = region
    return next(iter(results.values())) if len(results) == 1 else None


def _floating_caption_fill(crop, palette, covered, exposed):
    base = crop.copy()
    near = 0
    for y in np.flatnonzero(covered.any(1)):
        visible = np.flatnonzero(exposed[y])
        hidden = np.flatnonzero(covered[y])
        at = np.searchsorted(visible, hidden)
        if not np.all((at > 0) & (at < len(visible))):
            return
        left, right = visible[at - 1], visible[at]
        lo, hi = crop[y, left], crop[y, right]
        base[y, hidden] = np.where(hidden - left <= right - hidden, lo, hi)
        for i in np.flatnonzero(lo != hi):
            x = hidden[i]
            vertical = np.flatnonzero(exposed[:, x])
            j = np.searchsorted(vertical, y)
            if 0 < j < len(vertical):
                up, down = crop[vertical[j - 1:j + 1], x]
                if up == down and up in (lo[i], hi[i]):
                    base[y, x] = up
                    continue
            if np.abs(palette[lo[i]].astype(np.int16) - palette[hi[i]]).max() > 8:
                return
            near += 1
    return (base, near) if near * 25 <= covered.sum() else None


def _floating_caption_reads(a, palette, tables, bearings):
    """Read two native rows in a detached portrait bubble, preserving its alpha key."""
    counts = np.bincount(a.ravel(), minlength=len(palette))
    outside = counts.argmax()
    if 5 * counts[outside] < 4 * a.size:
        return []
    silhouette = a != outside
    ys = np.flatnonzero(silhouette.any(1))
    if not 36 <= len(ys) <= 44 or ys[-1] - ys[0] + 1 != len(ys):
        return []
    spans = [np.flatnonzero(silhouette[y]) for y in ys]
    left = np.array([row[0] for row in spans])
    right = np.array([row[-1] + 1 for row in spans])
    start, stop = np.bincount(left).argmax(), np.bincount(right).argmax()
    if (not 120 <= stop - start <= 288 or np.count_nonzero((left == start) & (right == stop)) * 3 < len(ys) * 2
            or np.any(left < start - 16) or np.any(right > stop + 16)):
        return []
    y = int(ys[0]) + 4
    x = int(start) + 4
    body = a[y:y + 32, x:stop - 4]
    if body.shape[0] != 32 or (body == outside).any():
        return []
    rgb = palette[body].astype(np.int16)
    shade_options = np.flatnonzero((palette.max(1) <= 70) & (counts >= 40))
    confirmed = {}
    visited = set()
    for shade in shade_options:
        # A dark cast can dominate a dense line. Never sample it as skin.
        sample = body[:, body.shape[1] // 2:-4]
        mode = np.array([np.bincount(row[row != shade], minlength=len(palette)).argmax()
                         for row in sample])
        delta = np.abs(rgb - palette[mode, None]).max(2)
        for contrast in (20, 28):
            marked = (delta > contrast) | (body == shade)
            portrait = np.flatnonzero(marked[:, :min(72, body.shape[1] // 2)].sum(0) > 20)
            if len(portrait) < 24 or len(portrait) > 52:
                continue
            first = portrait[-1] + 1
            for lo in range(first, first + 6):
                for hi in range(body.shape[1] - 8, body.shape[1] - 3):
                    marks = marked[:, lo:hi]
                    attempt = int(shade), lo, hi, marks.tobytes()
                    if attempt in visited:
                        continue
                    visited.add(attempt)
                    box = body[:, lo:hi]
                    backs = delta[:, lo:hi] <= 12
                    cast = box == shade
                    ink = marks & ~cast
                    products = []
                    deviations = []
                    uncertainty = 0
                    for top in (0, 16):
                        pen = ink[top:top + 16]
                        observed = cast[top:top + 16]
                        if not pen.any() or pen[-1].any():
                            break
                        shifted = _cast_shadow(pen)
                        gap = shifted != observed
                        errors = np.count_nonzero(gap)
                        deviations.append(errors)
                        owned = pen | observed
                        if errors and (
                            errors * 150 > owned.sum() or np.count_nonzero(gap.any(1)) != 1
                            or np.any(observed & ~(shifted | cardinal_outline(shifted)))
                        ):
                            break
                        read = _spaced_line(pen, bearings.strokes)
                        if not read:
                            break
                        begin, cells = read
                        end = begin + max(i + step for _, i, step in cells)
                        if (sum(has_japanese_letters(c) for c, _, _ in cells) < 4
                                or end > box.shape[1] or owned[:, :begin].any() or owned[:, end:].any()):
                            break
                        base = _floating_caption_fill(
                            box[top:top + 16], palette, owned, backs[top:top + 16] & ~owned
                        )
                        if base is None:
                            break
                        base, uncertain = base
                        uncertainty += uncertain
                        l, r = x + lo + begin, x + lo + end
                        bounds = [l, y + top, r, y + top + 16]
                        products.append((bounds, cells, pen[:, begin:end], observed[:, begin:end],
                                         base[:, begin:end], int(shade)))
                    if len(products) == 2 and min(deviations) == 0 and sum(deviations) <= 5:
                        geometry = tuple((tuple(bounds), tuple(ch for ch, _, _ in cells),
                                          pen.tobytes(), cast.tobytes(), shade)
                                         for bounds, cells, pen, cast, _, shade in products)
                        restored = tuple(base.tobytes() for _, _, _, _, base, _ in products)
                        options = confirmed.setdefault(geometry, {})
                        rank = uncertainty, lo - hi, lo
                        old = options.get(restored)
                        if old is None or rank < old[0]:
                            options[restored] = rank, products
    if not confirmed:
        return []

    def covers(long, short):
        for (large, letters, ink, cast, _, shade), (small, ref, other_ink, other_cast, _, other_shade) in zip(long, short):
            width = small[2] - small[0]
            if (large[:2] != small[:2] or large[2] < small[2] or
                    [ch for ch, _, _ in letters] != [ch for ch, _, _ in ref] or shade != other_shade
                    or not np.array_equal(ink[:, :width], other_ink)
                    or not np.array_equal(cast[:, :width], other_cast)):
                return False
        return True

    groups = list(confirmed.values())
    maximal = [options for options in groups if all(
        covers(next(iter(options.values()))[1], next(iter(other.values()))[1]) for other in groups
    )]
    if len(maximal) != 1:
        return []
    options = list(maximal[0].values())
    best = min(rank for rank, _ in options)
    winners = [plans for rank, plans in options if rank == best]
    if len(winners) != 1:
        return []
    rows = []
    for bounds, cells, ink, cast, background, shade in winners[0]:
        x, y, right, _ = bounds
        region = _small_bitmap_region(
            a, palette, tables, _sample_styles, x, y, right - x, 16,
            ink, background, cells, shade, 12, bounds, "left", cast
        )
        region.pop("font_size", None)
        rows.append(region)
    return rows


def _checker_fill_phases(area, colors):
    """Witness the two opposing checker rows and each source row's phase."""
    visible = np.isin(area, colors)
    exposed = visible.all(1)
    witnesses = area[exposed]
    if len(witnesses) < 4:
        return None
    row = witnesses[0]
    flipped = np.where(row == colors[0], colors[1], colors[0])
    codes = np.stack((row, flipped))
    cuts = np.r_[0, np.flatnonzero(np.diff(row)) + 1, len(row)]
    if len(cuts) < 4 or np.diff(cuts).min() < 4:
        return None
    agree = (((area[:, None] == codes) | ~visible[:, None]).all(2)
             & (visible.sum(1) >= 3)[:, None])
    return codes, agree, exposed


def _checker_window_caption(a, palette, tables, tiles, bearings):
    """Read a stock line in an independently repeated two-colour System fill."""
    h, w = a.shape
    if not (32 <= h <= 80 and 48 <= w <= 320 and tiles):
        return
    area = a[4:-4, 4:-4]
    edges = a[:, 1:] != a[:, :-1]
    seam = (area[1:] != area[:-1]).sum(1)
    if min(edges[:, :4].any(1).sum(), edges[:, -4:].any(1).sum()) < h // 2:
        return
    # The palette alone is not proof of a window. Check the physical rails.
    frame = (a[1:, 4:-4] != a[:-1, 4:-4]).sum(1)
    if min(frame[:4].max(), frame[-4:].max()) < 4 * (w - 8) // 5:
        return
    if not seam.any():
        return
    counts = np.bincount(area.ravel(), minlength=len(palette))
    colors = np.argsort(counts)[-2:].astype(np.uint8)
    if counts[colors[0]] == 0 or 5 * counts[colors].sum() < 3 * area.size:
        return
    rgb = {tuple(c) for c in palette[colors].tolist()}
    if len(rgb) != 2 or not any(
        rgb == {tuple(c) for c in np.unique(skin.reshape(-1, 3), axis=0).tolist()}
        for tile in tiles for skin in (tile, _rgb565(tile))
    ):
        return
    phases = _checker_fill_phases(area, colors)
    if phases is None:
        return
    codes, agree, exposed = phases
    witnessed = agree[exposed].sum(0)
    if min(witnessed) < 1 or witnessed.sum() != exposed.sum():
        return
    result = {}
    for y in range(len(area) - 15):
        lanes = agree[y:y + 16]
        if not np.all(lanes.sum(1) == 1):
            continue
        background = codes[lanes.argmax(1)]
        actual = area[y:y + 16]
        covered = actual != background
        if not covered.any() or covered[0].any() or covered[-1].any() or covered[:, [0, -1]].any():
            continue
        for shade in np.unique(actual[covered]):
            cast = covered & (actual == shade)
            ink = covered & ~cast
            shadow = _shift_ink(ink)
            if not ink.any() or not np.array_equal(cast, shadow & ~ink):
                continue
            match = _spaced_line(ink, bearings.strokes)
            if not match:
                continue
            start, line = match
            end = start + max(left + advance for _, left, advance in line)
            if (sum(has_japanese_letters(ch) for ch, _, _ in line) < 3
                    or end > actual.shape[1] or covered[:, :start].any() or covered[:, end:].any()):
                continue
            result[y, start, end, tuple(line), int(shade)] = ink, background
    if len(result) != 1:
        return
    (y, x, end, line, shade), (ink, background) = next(iter(result.items()))
    hit = (x + 4, y + 4, end + 4, 1, [line], ink[:, x:end], background[:, x:end], shade, "spaced")
    region = _sample_styles(hit, a, palette, tables)
    left, top, right = hit[:3]
    bounds = [left, top, right, top + 16]
    region.update(kind="fixed", limits=bounds, placement={"bounds": bounds.copy(), "align": "left"})
    return region


def _short_checker_outline_caption(a, palette, bearings, prior):
    """Recover an outlined two-row bubble over an independently witnessed checker."""
    h,w = a.shape
    if not (31 <= h <= 72 and 55 <= w <= 192 and len(prior)==1):
        return
    seed = prior[0]
    if not (seed.get("uncertain") and seed.get("ink_palette") and len(seed.get("advances",()))==1
            and seed["width"] <= 35):
        return
    colors,counts = np.unique(a,return_counts=True)
    pens = set(zlib.decompress(bytes.fromhex(seed["ink_palette"])))
    if not (4 <= len(colors) <= 7 and len(pens)==1):
        return
    pen, = pens
    shade = int(colors[np.argmin(palette[colors].sum(1))])
    if palette[pen].min() < 220 or pen == shade or palette[shade].max() > 52:
        return
    tones = [int(colors[i]) for i in np.argsort(counts)[::-1] if colors[i] not in (pen,shade)][:2]
    ref = min(tones,key=lambda c: palette[c].sum())
    ry,rx = np.where(a==ref)
    t,b = int(ry.min()),int(ry.max())+1
    L,R = int(rx.min()),int(rx.max())+1
    models = []
    for left in range(L,L+3):
        for right in range(R-3,R+1):
            if right-left < 48:
                continue
            area = a[t:b,left:right]
            ink,cast = area==pen,area==shade
            exposure = ~(ink|cast)
            if (not np.all(np.isin(area,[*tones,pen,shade])) or exposure.sum() < .35*area.size
                    or ink[:,[0,-1]].any() or ink[[0,-1]].any()):
                continue
            py,px = np.indices(area.shape)
            parity = (py+px)%2 == 0
            fill = next((v for c0,c1 in (tones,tones[::-1])
                         if np.array_equal((v:=np.where(parity,c0,c1).astype(np.uint8))[exposure],
                                           area[exposure])),None)
            if fill is None:
                continue
            halo = cardinal_outline(ink)
            if np.count_nonzero(cast^halo) > 2:
                continue
            models.append((-(right-left),left,right,ink,cast,fill,halo))
    if not models:
        return
    width = min(q[0] for q in models)
    best = [q for q in models if q[0]==width]
    if len(best)!=1:
        return
    _,left,right,ink,cast,fill,halo = best[0]
    colored = cast & halo
    bands = _ink_runs(ink.any(1))
    if len(bands)!=2 or not 10 <= bands[1,0]-bands[0,0] <= 15:
        return
    rows = []
    for lo,hi in bands:
        lo,hi = int(lo),int(hi)
        if not 8<=hi-lo<=13:
            return
        found = []
        for pad in range(17-hi+lo):
            y = lo-pad
            if y < 0:
                continue
            mark = np.pad(ink[lo:hi],((pad,16-hi+lo-pad),(0,0)))
            match = _spaced_line(mark,bearings.strokes)
            if match and sum(has_japanese_letters(c) for c,_,_ in match[1]) >= 3:
                found.append((y,match[0],match[1]))
        if len(found)!=1:
            return
        rows.extend(found)
    texts = ["".join(c for c,_,_ in line) for _,_,line in rows]
    if not any(COLOR.sub("",seed["text"]) in text for text in texts):
        return
    y0 = rows[0][0]
    pitch = rows[1][0]-y0
    x0 = min(min(q[1] for q in rows),int(np.flatnonzero((ink|cast).any(0))[0]))
    if not 10 <= pitch <= 15 or (ink|cast)[:y0].any() or (ink|cast)[:,:x0].any():
        return
    w0 = right-left-x0
    stacked_ink = np.zeros((32,w0),bool)
    stacked_cast = np.zeros_like(stacked_ink)
    bounds_y = [y0,int(bands[1,0]),len(ink)]
    for i, (y,start,line) in enumerate(rows):
        if start+sum(d for _,_,d in line) > ink.shape[1] or start < 0:
            return
        lo,hi = bounds_y[i:i+2]
        hi = min(hi,y+16)
        if lo<y or (ink|colored)[hi:bounds_y[i+1]].any():
            return
        care = np.s_[16*i+lo-y:16*i+hi-y,:]
        stacked_ink[care] = ink[lo:hi,x0:]
        stacked_cast[care] = colored[lo:hi,x0:]
    rgb = bytes(palette[pen]); style = "#"+rgb.hex().upper()
    text = chr(92)+"C["+style+"]"+"\n".join(texts)
    bounds = [left+x0,t+y0,right,b]
    protected = [[int(x-x0),int(y-y0)] for y,x in np.argwhere(cast & ~halo)]
    return dict(x=left+x0,y=t+y0,width=w0,height=b-t-y0,text=text,kind="fixed",
                background=_pack_pixels(np.full((32,1),tones[0],np.uint8)),
                source_background=_pack_pixels(fill[y0:,x0:]),ink=_pack_pixels(np.packbits(stacked_ink)),
                ink_palette=_pack_pixels(np.full(int(stacked_ink.sum()),pen,np.uint8)),
                shadow=shade,outline=True,source_shadow=_pack_pixels(np.packbits(stacked_cast)),
                source_baselines=[0,pitch],
                source_cell_height=16,row_pitch=pitch,spills={},atlas=None,
                styles={style:rgb.hex()*256},source_default_style=style,
                advances=[[line[0][2]+start-x0,*[d for _,_,d in line[1:]]] for _,start,line in rows],preserved_pixels=protected,
                limits=bounds,placement={"align":"left","bounds":bounds.copy()})


def _complete_checker_window_rows(a, palette, bearings, prior, transparency=None):
    """Replace scraps only when all content over a witnessed checker fill is exact."""
    h, w = a.shape
    if not (52 <= h <= 244 and 48 <= w <= 400 and len(prior) >= 2
            and any(r.get("width", 16) <= 12 for r in prior)
            and all(r.get("kind") == "fixed" for r in prior)):
        return
    # Check that the witness pixels are enclosed by full horizontal rails
    # and repeated vertical sides, not an isolated stripe in artwork.
    seams = (a[1:, 4:-4] != a[:-1, 4:-4]).sum(1)
    sides = a[:, 1:] != a[:, :-1]
    if (min(seams[:4].max(), seams[-4:].max()) < (w - 8) * 4 // 5
            or min(sides[:, :4].any(1).sum(), sides[:, -4:].any(1).sum()) < h * 4 // 5):
        return
    actual = a[4:-4, 4:-4]
    if transparency is not None and (not isinstance(transparency, int)
                                     or np.any(actual == transparency)):
        return
    counts = np.bincount(actual.ravel(), minlength=len(palette))
    colors = np.argsort(counts)[-2:].astype(np.uint8)
    if 3 * counts[colors].sum() < 2 * actual.size:
        return
    proof = _checker_fill_phases(actual, colors)
    if proof is None:
        return
    codes, agreement, exposed = proof
    if not np.all(agreement.sum(1) == 1) or min(agreement[exposed].sum(0)) < 2:
        return
    phases = agreement.argmax(1)
    turns = np.flatnonzero(phases[1:] != phases[:-1]) + 1
    if len(turns) < 3 or np.diff(turns).min() < 4:
        return
    fill = codes[phases]
    painted = actual != fill
    if painted[[0,-1]].any() or painted[:,[0,-1]].any():
        return
    bands = _ink_runs(painted.any(1))
    if not 3 <= len(bands) <= 15:
        return
    shades = np.bincount(actual[painted], minlength=len(palette))
    for shade in np.argsort(shades)[-3:]:
        if not shades[shade] or shade in colors or shade == 0 or palette[shade].max() > 96:
            continue
        shadow = painted & (actual == shade)
        ink = painted & ~shadow
        cast = _shift_ink(ink)
        if not np.array_equal(shadow, cast & ~ink):
            continue
        rows = []
        for top, bottom in bands:
            reads = []
            for y in range(max(0,bottom-16), min(top,len(actual)-16)+1):
                lane = np.s_[y:y+16, :]
                if painted[lane].sum() != painted[top:bottom].sum():
                    continue
                hit = _spaced_line(ink[lane], bearings.strokes)
                if not hit:
                    continue
                x, line = hit
                end = x + max(offset + advance for _, offset, advance in line)
                if (sum(has_japanese_letters(c) for c, _, _ in line) < 2
                        or end > actual.shape[1] or painted[lane][:,:x].any()
                        or painted[lane][:,end:].any()):
                    continue
                reads.append((x, y, end, line))
            if len(reads) != 1:
                break
            x, y, end, line = reads[0]
            x, y, end = int(x), int(y), int(end)
            lane = np.s_[y:y+16,x:end]
            limits = [x+4,y+4,w-4,y+20]
            row = _small_bitmap_region(a,palette,(),_sample_styles,x+4,y+4,end-x,16,
                                       ink[lane],fill[lane],line,int(shade),12,limits,"left",shadow[lane])
            row.pop("font_size",None)
            if len(row["styles"]) != 1:
                break
            row["source_default_style"] = next(iter(row["styles"]))
            rows.append(row)
        else:
            if (len({r["y"] % 16 for r in rows}) == 1
                    and all(any(r["x"] <= p["x"] and p["x"]+p["width"] <= r["x"]+r["width"]+1
                                and r["y"] <= p["y"] < r["y"]+16 for r in rows) for p in prior)):
                return rows


def _docked_window_reads(a, palette, tables, tiles, bearings, transparency=None):
    """Read a single-line window attached to a viewport corner."""
    if a.shape != (240, 320) or not tiles or (transparency is not None and not isinstance(transparency, int)):
        return []
    results = []
    for y, outside_y in ((0, 32), (208, 207)):
        band = a[y:y + 32]
        for outside_x in (0, 319):
            outside = a[outside_y, outside_x]
            cols = np.flatnonzero((band != outside).any(0))
            if not len(cols):
                continue
            x, r = int(cols[0]), int(cols[-1]) + 1
            width = r - x
            if not (32 <= width <= 160 and (x == 0 if outside_x else r == 320)):
                continue
            panel = band[:, x:r]
            if not np.array_equal(panel[0], panel[-1]):
                continue
            sides = panel[:, 1:] != panel[:, :-1]
            seams = (panel[1:, 8:-8] != panel[:-1, 8:-8]).sum(1)
            if (min(sides[:, :7].any(1).sum(), sides[:, -7:].any(1).sum()) < 24
                    or min(seams[:5].max(), seams[-5:].max()) < (width - 16) * 7 // 8):
                continue
            body = panel[8:24, 8:-8]
            if transparency is not None and np.any(body == transparency):
                continue
            rgb = palette[body]
            xs = (2 * np.arange(8, width - 8) + 1) * 32 // (2 * width)
            confirmed = {}
            for tile in tiles:
                for skin in (tile, _rgb565(tile)):
                    bare = skin[8:24, xs]
                    delta = np.abs(rgb.astype(np.int16) - bare).max(2)
                    changed = delta > 16
                    if (not changed.any() or changed[:, :4].any()
                            or np.any((delta > 8) & ~changed)):
                        continue
                    for shade in np.unique(body[changed]):
                        cast = changed & (body == shade)
                        ink = changed & ~cast
                        if not ink.any() or ink[-1].any() or ink[:, -1].any():
                            continue
                        shift = _shift_ink(ink)
                        if not np.array_equal(cast, shift & ~ink):
                            continue
                        read = _spaced_line(ink, bearings.strokes)
                        if not read:
                            continue
                        start, line = read
                        end = start + max(left + advance for _, left, advance in line)
                        text = "".join(ch for ch, _, _ in line)
                        if (len(text.strip()) < 3 or not has_japanese_letters(text)
                                or changed[:, :start].any() or changed[:, end:].any()):
                            continue
                        background = body.copy()
                        trusted = 0
                        for color in np.unique(bare.reshape(-1, 3), axis=0):
                            area = (bare == color).all(2)
                            hidden = area & changed
                            donors = body[area & ~changed]
                            if not len(donors):
                                if hidden.any():
                                    break
                                continue
                            counts = np.bincount(donors, minlength=256)
                            best = counts.argmax()
                            if hidden.any() and (counts[best] < 4
                                                 or np.count_nonzero(counts == counts[best]) != 1):
                                break
                            trusted += counts[best]
                            background[hidden] = best
                        else:
                            if trusted * 20 < (~changed).sum() * 19:
                                continue
                            crop = background[:, start:end]
                            confirmed[start, end, tuple(line), int(shade), palette[crop].tobytes()] = (
                                x + 8 + start, y + 8, x + 8 + end, 1, [line],
                                ink[:, start:end], crop, int(shade), "spaced",
                            )
            if len(confirmed) == 1:
                hit = next(iter(confirmed.values()))
                region = _sample_styles(hit, a, palette, tables)
                left, top, right = hit[:3]
                bounds = [left, top, right, top + 16]
                region.update(kind="fixed", limits=bounds, placement={"bounds": bounds.copy(), "align": "right"})
                results.append(region)
    return results


def _bulleted_menu_lines(a, profiles):
    """Decode labels within a solid frame, keeping repeated list markers outside every box."""
    h, w = a.shape
    if h < 32 or w < 24:
        return
    for top in reversed(range(min(8, h - 1))):
        row = a[top]
        edge = row[w // 2]
        ends = np.flatnonzero(row != edge)
        lefts, rights = ends[ends < w // 2], ends[ends > w // 2]
        left = int(lefts[-1]) + 1 if len(lefts) else 0
        right = int(rights[0]) - 1 if len(rights) else w - 1
        if right - left < 20 or left > 8 or w - right > 9:
            continue
        # All four sides of the inner rectangle must be visible.
        for bottom in range(h - 1, max(top + 28, h - 9), -1):
            if (
                (a[bottom, left : right + 1] == edge).all()
                and (a[top : bottom + 1, [left, right]] == edge).all()
                and a[top + 1, w // 2] != edge
            ):
                break
        else:
            continue
        break
    else:
        return
    panel = a[top + 1 : bottom, left + 1 : right]
    bg = np.bincount(panel.ravel()).argmax()
    painted = panel != bg
    ys = np.flatnonzero(painted.any(1))
    bands = np.split(ys, np.flatnonzero(np.diff(ys) > 1) + 1)
    if len(bands) < 2:
        return
    marker = None
    labels = []
    for band in bands:
        if not 1 <= len(band) <= 16:
            return
        cols = np.flatnonzero(painted[band].any(0))
        gaps = np.flatnonzero(np.diff(cols) > 1)
        if not len(gaps):
            return
        cut = int(gaps[0]) + 1
        lo, hi = int(cols[0]), int(cols[cut - 1]) + 1
        mark = panel[band, lo:hi]
        mark = mark[(mark != bg).any(1)]
        if not (3 <= len(mark) <= 8 and 3 <= hi - lo <= 8):
            return
        if marker is None:
            # The first non-background pixel of the last row is cast shadow.
            # A bullet has a solid, symmetric silhouette; a repeated initial
            # letter by itself must not establish a marker column.
            shade = mark[-1, np.flatnonzero(mark[-1] != bg)[0]]
            dot = (mark != bg) & (mark != shade)
            dot = dot[dot.any(1)][:, dot.any(0)]
            if not dot.size or not (
                np.array_equal(dot, dot[::-1])
                and np.array_equal(dot, dot[:, ::-1])
                and dot[dot.shape[0] // 2].all()
            ):
                return
            marker = (lo, mark)
        elif lo != marker[0] or not np.array_equal(mark, marker[1]):
            return
        first = int(cols[cut]) + left + 1
        row_start, row_end = top + 1 + int(band[0]), top + 1 + int(band[-1])
        labels.append((first, left + 1 + hi, row_start, row_end))
    for first, marker_end, row_start, row_end in labels:
        for y in range(max(top + 1, row_end - 15), min(row_start, bottom - 16) + 1):
            for x in range(first, max(marker_end - 1, first - 6), -1):
                hit = _region(a, x, y, right, 1, profiles)
                if hit and np.all(hit[1][6] == bg):
                    region = hit[1]
                    bounds = [x, y, right, y + 16]
                    yield (
                        region,
                        a,
                        y,
                        y + 16,
                        0,
                        {"align": "left", "bounds": bounds},
                        bounds.copy(),
                        False,
                    )
                    break
            else:
                continue
            break


def _repair_local_dialogue_rows(a,palette,bearings,regions):
    """Join or restore locally proved dialogue rows without assuming a whole pane."""
    h,w=a.shape
    if not (140<=h<=480 and 220<=w<=640 and 3<=len(regions)<=24):
        return regions
    anchor=defaultdict(list)
    for r in regions:
        if (r.get("kind")=="fixed" and r.get("height")==16 and not r.get("clip_top")
                and r.get("ink") and not r.get("frame") and r.get("shadow") is not None
                and len(r["advances"])==1 and r.get("ink_palette")):
            anchor[r["y"]].append(r)
    result=[]
    for y in sorted(anchor):
        head=anchor[y]
        nexts=anchor.get(y+16,[])
        if len(head)<2 or not nexts:
            continue
        first=min(head,key=lambda r:r["x"])
        sibling=min(nexts,key=lambda r:r["x"])
        if first["x"]!=sibling["x"] or first["shadow"]!=sibling["shadow"]:
            continue
        x0=first["x"];shadow=first["shadow"]
        if x0<9 or w-x0<104:
            continue
        xL=x0-7
        # Use exactly observed foreground colors on each source scanline.
        def source_pen(q):
            rw=q["width"]
            enc=_unpack_pixels(q["ink"])
            ink=np.unpackbits(enc,count=16*rw).reshape(16,rw).astype(bool)
            observed=a[q["y"]:q["y"]+16,q["x"]:q["x"]+rw]
            return [{int(k) for k in observed[i,ink[i]]} for i in range(16)]
        pens=source_pen(sibling)
        if sum(len(k)==1 for k in pens)<10 or any(len(k)>1 or shadow in k for k in pens):
            continue
        # Earlier labels must corroborate their sibling's painted row styles.
        if any(q and not q<=s for r in head for q,s in zip(source_pen(r),pens)):
            continue
        def one(top,old):
            if top<0 or top+16>h or a[top:top+16,xL:x0].shape!=(16,7):
                return None
            slab=a[top:top+16,xL:w-2]
            ink=np.zeros_like(slab,dtype=bool)
            for i, colors in enumerate(pens):
                if colors:
                    ink[i]=slab[i]==next(iter(colors))
            # Start with the connected writing strip and reject stray marks.
            cols=np.flatnonzero(ink.any(0))
            if not len(cols) or cols[0]!=x0-xL or cols[-1]-cols[0]<60:
                return None
            if np.any(np.diff(cols)>24):
                return None
            q=_spaced_line(ink,bearings.strokes)
            if not q or q[0]!=x0-xL:
                return None
            off,read=q
            text="".join(c for c,_,_ in read)
            if sum(has_japanese_letters(c) for c in text)<6:
                return None
            width=max(l+d for _,l,d in read)
            if not 60<=width<=w-x0-2:
                return None
            # The actual right rail can stop inside a window where a name tab
            # or a layer boundary covers other columns.
            cast = _cast_shadow(ink)
            if cast[:,:off].any():
                return None
            tail=int(np.flatnonzero((ink|cast).any(0))[-1])+1
            end=max(off+width,tail)
            top_ink=int(np.flatnonzero(ink.any(1))[0])
            # Exact left/right visible donors and every exposed cell must agree.
            tight=top_ink
            matches={}
            for clip in range(tight+1):
                for stop in range(end,end+3):
                    area=slab[clip:,:stop]
                    bg=area[:,0:1]
                    wasink=ink[clip:,:stop]
                    wasshadow=cast[clip:,:stop]
                    if (area.shape[1]!=stop or np.any(wasink[:,0]|wasshadow[:,0]|wasink[:,-1]|wasshadow[:,-1])
                            or not np.all(area[:,:off]==bg)
                            or not np.array_equal(area,np.where(wasink,area,np.where(wasshadow,shadow,bg)))):
                        continue
                    matches[clip]=(stop,bg)
                    break
                if matches:
                    break
            if not matches:
                return None
            clip,(end,bg)=next(iter(matches.items()))
            if any(not COLOR.sub("",r["text"]).replace(" ","") in text.replace(" ","") for r in old):
                return None
            for q0 in old:
                raw=_unpack_pixels(q0["ink"])
                ow=q0["width"];dx=q0["x"]-xL
                observed=np.unpackbits(raw,count=16*ow).reshape(16,ow).astype(bool)
                if not (0<=dx<=ink.shape[1]-ow and not (observed&~ink[:,dx:dx+ow]).any()):
                    return None
            width=end-off
            bounds=[x0,top+clip,x0+width,top+16]
            r0=_small_bitmap_region(a,palette,(),_sample_styles,x0,top+clip,width,16-clip,
                                    ink[clip:,off:end],bg,list(read),shadow,12,bounds,"left",cast[clip:,off:end])
            r0.pop("font_size",None)
            # Recover the same sampled ink ramp, not a fallback palette slot.
            entries=Counter(style for ch,style in _styled_lines(r0["text"])[0] if not ch.isspace())
            best,count=entries.most_common(1)[0]
            if best not in r0["styles"] or count*2<=entries.total():
                return None
            r0["source_default_style"]=best
            return r0
        last_y=y+32
        if last_y+16>h or any(r["y"]<last_y+16 and last_y<r["y"]+r["height"] for r in regions):
            continue
        new1=one(y,head)
        new2=one(last_y,())
        if new1 is None or new2 is None:
            continue
        result.append((head,[new1,new2]))
    if len(result)!=1:
        return regions
    head,new=result[0]
    return [r for r in regions if r not in head]+new


def _native_dialogue_stripes(a, palette, tables, bearings):
    """Recover original-width dialogue with independently exposed row colors."""
    if a.shape != (80, 320):
        return []
    if (not np.any(a[:4, 8:312] != a[4, 8:312])
            or not np.any(a[-4:, 8:312] != a[-5, 8:312])):
        return []
    mid = a[8:72]
    left, right = mid[:, 72:80], mid[:, 300:308]
    fill = right[:, :1]
    # Leave the separately visible 48px portrait outside the text lane.
    if (not np.all(left == fill) or not np.all(right == fill)
            or np.count_nonzero(mid[8:56, 16:64] != fill[8:56]) < 0.85 * 48**2):
        return []
    lane = mid[:, 80:312]
    out = []
    for y in range(0, 64, 16):
        original = lane[y:y+16]
        bg = fill[y:y+16]
        changed = original != bg
        if not changed.any():
            continue
        ink = ((palette[original].astype(np.int16) - palette[bg]) >= 40).any(2)
        cast = _cast_shadow(ink)
        if not cast.any() or (cast & ~changed).any():
            return []
        colors = np.bincount(original[cast], minlength=len(palette))
        shade = int(colors.argmax())
        if (colors[shade] < 0.85 * cast.sum()
                or np.abs(palette[original[cast]].astype(np.int16) - palette[shade]).max() > 16):
            return []
        stray = changed & ~(ink | cast)
        # Quantized adjacent pale bands sometimes leak beside the cast.
        # Keep these exact pixels, and accept no unexplained markings.
        if stray.sum() > max(2, cast.sum() // 20) or any(
                original[ry, rx] not in fill[max(0, y+ry-3):y+ry+4, 0]
                for ry, rx in np.argwhere(stray)):
            return []
        match = _spaced_line(ink, bearings.strokes)
        if not match:
            return []
        x, line = match
        if sum(has_japanese_letters(ch) for ch, _, _ in line) < 2:
            return []
        used = np.flatnonzero((ink | cast).any(0))
        if int(used[0]) < x:
            return []
        end = max(x + line[-1][1] + line[-1][2], int(used[-1]) + 1)
        if end > lane.shape[1] or stray[:, :x].any() or stray[:, end:].any():
            return []
        # Exposed row fill proves this space belongs to the same dialogue
        # lane; retain it so a longer translation need not fit the old ink.
        end = max(end, 220)
        q = np.s_[:, x:end]
        crop = original[q]
        base = np.where((ink | cast)[q], bg, crop)
        row = _sample_styles((0, 0, end-x, 1, [line], ink[q], base, None, "spaced"),
                             crop, palette, tables)
        form = cast[q]
        row.update(shadow=shade, source_shadow=_pack_mask(form),
                   source_shadow_colors=_pack_pixels(crop[form]))
        if stray.any():
            row["preserved_pixels"] = [[int(rx), int(ry)] for ry, rx in np.argwhere(stray[q])]
        x0, y0 = 80 + x, 8 + y
        bounds = [x0, y0, end + 80, y0 + 16]
        row.update(x=x0, y=y0, kind="fixed", limits=bounds,
                   placement={"align": "left", "bounds": bounds.copy()})
        out.append(row)
    return out if len(out) > 1 else []


def _paired_gradient_window_labels(a, palette, tables, bearings, existing):
    """Read native text over the identical interiors of two witnessed small windows."""
    h, w = a.shape
    top = a[:32]
    if not (h >= 64 and 120 <= w <= 640) or np.unique(top[4:28, :3]).size < 3:
        return []
    found = []
    for width in range(28, min(128, w // 3) + 1):
        panes = top[:, :width], top[:, -width:]
        l, r = panes
        if not (np.array_equal(l[:4], r[:4]) and np.array_equal(l[-4:], r[-4:])
                and np.array_equal(l[:, :4], r[:, :4]) and np.array_equal(l[:, -4:-1], r[:, -4:-1])):
            continue
        if (np.unique(l[:3, 4:-4]).size < 3
                or not np.all(l[:3, 4:-4] == l[:3, 4:5])
                or not np.all(l[-3:, 4:-4] == l[-3:, 4:5])
                or np.unique(l[4:28, :3]).size < 3
                or not np.all(l[4:28, :3] == l[4:5, :3])
                or not np.all(l[4:28, -3:-1] == l[4:5, -3:-1])):
            continue
        base = l[8:24, 4:5]
        if np.unique(base).size < 5:
            continue
        candidates = []
        for x, pane in zip((0, w-width), panes):
            if any(r["x"] < x+width and x < r["x"]+r["width"] and r["y"] < 28 for r in existing):
                continue
            slab = pane[8:24, 4:-4]
            if not (np.array_equal(slab[:, :1], base) and np.array_equal(slab[:, -1:], base)):
                continue
            delta = palette[slab].astype(np.int16) - palette[base].astype(np.int16)
            marked = slab != base
            ink = marked & (delta.sum(2) > 144)
            cast = _cast_shadow(ink)
            colors = np.unique(slab[cast])
            if (not ink.any() or not 1 <= len(colors) <= 3 or ink[-1].any()
                    or np.max(palette[colors]) > 64 or not np.array_equal(marked & ~ink, cast)
                    or any(np.unique(y[m]).size > 1 for y, m in zip(slab, ink))
                    or not (hit := _spaced_line(ink, bearings.strokes))):
                continue
            offset, letters = hit
            text = "".join(ch for ch, _, _ in letters)
            if sum(has_japanese_letters(ch) for ch in text) < 3 or not 0 <= offset <= 6:
                continue
            right = max(offset + max(dx + advance for _, dx, advance in letters),
                        int(np.flatnonzero(marked.any(0))[-1]) + 1)
            if right > slab.shape[1]:
                continue
            start, stop = x+4+offset, x+4+right
            source_cast = cast[:, offset:right]
            source_colors = slab[:, offset:right][source_cast]
            shade = int(np.bincount(source_colors).argmax())
            crop = (start, 8, stop, 1, [letters], ink[:, offset:right], base, shade, "spaced")
            row = _sample_styles(crop, a, palette, tables)
            box = [start, 8, stop, 24]
            row.update(kind="fixed", limits=box, placement={"align": "left", "bounds": box.copy()},
                       source_shadow=_pack_mask(source_cast),
                       source_shadow_colors=_pack_pixels(source_colors))
            candidates.append(row)
        if candidates:
            if found:
                return []
            found = candidates
    return found
