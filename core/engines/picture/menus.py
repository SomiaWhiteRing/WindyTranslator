"""Match menu cells, selection rails and repeating backgrounds."""

import re
import unicodedata
import zlib
from collections import Counter, defaultdict

import numpy as np

from core.engines.rm_small_text import _region as _small_bitmap_region
from core.utils.text_processing import has_japanese_letters

from .bitmap import (
    COLOR,
    _cast_shadow,
    _geometry,
    _ink_runs,
    _pack_mask,
    _pack_pixels,
    _rgb565,
    _sample_styles,
    _shift_ink,
    _spaced_line,
    _styled_lines,
    _unpack_mask,
    _unpack_pixels,
)


def _scanlined_panel_rows(a, palette, tables, bearings):
    """Recover text whose scanline fill is exposed on both sides of a panel."""
    h,w = a.shape
    if not (64 <= h <= 240 and 96 <= w <= 320):
        return []
    border = 5
    top = 7
    panel = a[top:-top,border:-border]
    fill = panel[:,-1:]
    shades = np.unique(fill)
    if (len(shades) != 2 or not np.all(panel[:,:3] == fill)
            or not np.all(panel[:,-3:] == fill)
            or np.count_nonzero(fill[1:] != fill[:-1]) * 10 < 9*(len(fill)-1)
            or palette[shades].max() > 132):
        return []
    bg = palette[fill].astype(np.int16)
    colors = palette[panel]
    ink = ((colors.astype(np.int16)-bg).max(2)>=72) & (np.ptp(colors,axis=2)<=12)
    foreign = ~ink & ~np.isin(panel,shades)
    if foreign.any():
        # A few grayscale pixels can be part of a colored icon's highlight.
        # Remove those from the row finder; the full crop check still
        # refuses to write any unexplained pixel.
        outside = np.pad(foreign,1)
        for dy in range(3):
            for dx in range(3):
                ink &= ~outside[dy:dy+len(panel),dx:dx+panel.shape[1]]
    dark = min(map(int,shades),key=lambda k:int(palette[k].sum()))
    cast = _cast_shadow(ink)
    changed = panel != fill
    cast &= changed & (panel == dark)
    boundaries = _ink_runs(ink.any(1))
    regions = []
    for y,z in boundaries:
        if not 8 <= z-y <= 14:
            continue
        cols = np.flatnonzero(ink[y:z].any(0))
        splits = np.flatnonzero(np.diff(cols) >= 18) + 1
        for l,r in zip(np.r_[0,splits],np.r_[splits,len(cols)]):
            start,stop = int(cols[l]),int(cols[r-1])+1
            if stop-start < 18:
                continue
            read = {}
            for base in range(max(0,int(z)-16), min(int(y),len(panel)-16)+1):
                # Padding between the physical ink and the next field is
                # available, but other ink and sprites cannot be owned.
                left,right = max(0,start-3),min(panel.shape[1],stop+10)
                image = panel[base:base+16,left:right]
                marks = ink[base:base+16,left:right]
                shadows = cast[base:base+16,left:right]
                if (not np.array_equal(changed[base:base+16,left:right], marks|shadows)
                        or not shadows.any() or marks.sum()!=ink[y:z,start:stop].sum()
                        or marks[-1].any()
                        or np.ptp(palette[image[marks]],axis=1).max(initial=0)>12):
                    continue
                for compact in (False,True):
                    q = _spaced_line(marks,bearings.strokes,compact=compact)
                    if not q:
                        continue
                    x,line = q
                    label = "".join(ch for ch,_,_ in line)
                    if sum(has_japanese_letters(ch) for ch in label) < 2:
                        continue
                    if (marks[:,:x]|shadows[:,:x]).any():
                        continue
                    actual = int(np.flatnonzero((marks|shadows).any(0))[-1])+1
                    end = max(actual,x+line[-1][1]+line[-1][2])
                    if end<=right-left:
                        read.setdefault(label,(base,left+x,left+end,line,marks[:,x:end],shadows[:,x:end]))
            if len(read) != 1:
                continue
            y0,x0,x1,line,mask,shadow = next(iter(read.values()))
            raw = panel[y0:y0+16,x0:x1]
            back = fill[y0:y0+16]
            reg = _sample_styles((0,0,x1-x0,1,[line],mask,back,None,"spaced"),raw,palette,tables)
            bounds = [x0+border,y0+top,x1+border,y0+top+16]
            reg.update(x=bounds[0],y=bounds[1],kind="fixed",limits=bounds,
                       placement={"align":"left","bounds":bounds.copy()},shadow=dark,
                       source_shadow=_pack_mask(shadow))
            regions.append(reg)
    return regions if len({r["y"] for r in regions}) >= 2 else []


def _localized_sampled_caption(a,palette,bearings):
    """Read an isolated stock label and retain every measured nearby shade."""
    h,w=a.shape
    if not (128<=h<=360 and 160<=w<=640):
        return
    bg=int(a[0,0])
    if palette[bg].max()>16:
        return
    marks=a!=bg
    count=int(marks.sum())
    if not 120<=count<=min(2000,a.size//35):
        return
    ys,xs=np.where(marks)
    top,bottom=int(ys.min()),int(ys.max())+1
    l,r=int(xs.min()),int(xs.max())+1
    if not (10<=bottom-top<=14 and 34<=r-l<=220 and top>=3 and l>=3 and r<=w-3
            and bottom<=h-3):
        return
    raw=a[top:bottom,l:r]
    vals=np.unique(raw[raw!=bg])
    if len(vals)<48:
        return
    rgb=palette.astype(np.int16)
    levels=np.unique(rgb[vals].sum(1))
    candidates={}
    for lo,hi in zip(levels,levels[1:]):
        if hi-lo<78:
            continue
        bright=(rgb[raw].sum(2)>=hi)&(raw!=bg)
        faint=(raw!=bg)&~bright
        if np.unique(raw[bright]).size<18 or np.unique(raw[faint]).size<18 or not 60<=bright.sum()<=faint.sum()*2:
            continue
        if faint.sum()>3*bright.sum():
            continue
        pad=np.pad(bright,2)
        near=np.logical_or.reduce([pad[i:i+len(raw),j:j+raw.shape[1]]
                  for i in range(5) for j in range(5)])
        if (faint&~near).any():
            continue
        for y in range(max(0,bottom-16),min(top,h-16)+1):
            ink=np.pad(bright,((top-y,y+16-bottom),(0,0)))
            got=_spaced_line(ink,bearings.strokes)
            if not got:
                continue
            start,line=got
            if start>2 or sum(has_japanese_letters(ch) for ch,_,_ in line)<4:
                continue
            end=max(r,l+start+line[-1][1]+line[-1][2])
            if end>w or end-r>4:
                continue
            candidates[y,start,tuple(line),ink.tobytes()]=(end,ink)
    if len(candidates)!=1:
        return
    (y,start,line,_),(end,ink)=next(iter(candidates.items()))
    data=a[y:y+16,l:end]
    ink=np.pad(ink,((0,0),(0,end-r)))
    shadows=(data!=bg)&~ink
    shade=int(np.bincount(data[shadows]).argmax())
    seq=[(ch,dx+start,advance) for ch,dx,advance in line]
    bounds=[l,y,end,y+16]
    r0=_small_bitmap_region(a,palette,(),_sample_styles,l,y,end-l,16,ink,bg,seq,shade,12,bounds,"left",shadows)
    r0.pop("font_size",None)
    if not r0.get("styles"):
        return
    r0.update(source_default_style=next(iter(r0["styles"])),preserve_right_margin=True,
              source_shadow_colors=_pack_pixels(data[shadows]))
    return r0


def _isolated_gradient_caption(a, palette, tables, bearings):
    """Read a single stock caption over a proved solid dark background."""
    h, w = a.shape
    if not (16 <= h <= 64 and 72 <= w <= 320):
        return []
    bg = a[-1, -1]
    if palette[bg].max() > 64 or not np.all(a[:, -4:] == bg):
        return []
    changed = a != bg
    ys, xs = np.where(changed)
    if not len(ys) or ys[-1] - ys[0] >= 14:
        return []
    raw = a[ys[0]:ys[-1]+1]
    colors = np.unique(raw[raw != bg])
    if not 5 <= len(colors) <= 24:
        return []
    value = palette.max(1).astype(np.int16)
    levels = np.unique(value[colors])
    if len(levels) < 2:
        return []
    gap = np.diff(levels)
    cut = int(gap.argmax())
    if gap[cut] < 64 or levels[cut] <= value[bg]:
        return []
    bright = (value[raw] > levels[cut]) & (raw != bg)
    if (np.unique(raw[bright]).size < 3
            or any(np.unique(row[mark]).size > 1 for row, mark in zip(raw, bright))):
        return []
    cast = _cast_shadow(bright)
    if not cast.any():
        return []
    shade = raw[cast][0]
    if shade == bg or not np.array_equal(raw == shade, cast):
        return []
    edge = (raw != bg) & ~(bright | cast)
    if edge.any():
        adjacent = np.zeros_like(bright)
        padded = np.pad(bright, 1)
        for dy in range(3):
            for dx in range(3):
                adjacent |= padded[dy:dy+len(raw), dx:dx+w]
        edge_rgb = palette[raw[edge]]
        if ((edge & ~adjacent).any() or edge.sum() * 3 > cast.sum()
                or (edge_rgb.max(1) != edge_rgb.min(1)).any()
                or (edge_rgb.max(1) <= value[shade]).any()):
            return []
    reads = {}
    for offset in range(max(0, int(ys[-1])-15), min(int(ys[0]), h-16)+1):
        mask = np.zeros((16, w), bool)
        mask[ys[0]-offset:ys[-1]-offset+1] = bright
        for compact in (False, True):
            result = _spaced_line(mask, bearings.strokes, compact=compact)
            if result:
                start, line = result
                label = ''.join(ch for ch, _, _ in line)
                if sum(has_japanese_letters(ch) for ch in label) >= 5 and start <= xs.min():
                    reads.setdefault(label, (offset, start, line, mask))
    if len(reads) != 1:
        return []
    top, x, line, mask = next(iter(reads.values()))
    end = max(int(xs.max())+1, x+line[-1][1]+line[-1][2])
    if end > w-4:
        return []
    crop = a[top:top+16, x:end]
    ink = mask[:, x:end]
    shadow = (crop != bg) & ~ink
    region = _sample_styles((0, 0, end-x, 1, [line], ink, np.full((16,1), bg, a.dtype), None, "spaced"),
                            crop, palette, tables)
    bounds = [x, top, w-4, top+16]
    region.update(x=x, y=top, kind="fixed", shadow=int(shade), limits=bounds,
                  placement={"align": "left", "bounds": bounds.copy()},
                  source_shadow=_pack_mask(shadow),
                  source_shadow_colors=_pack_pixels(crop[shadow]))
    return [region]


def _witnessed_repeat(pixels, covered):
    """Infer measured source texture; covered pixels never vote."""
    h, w = pixels.shape
    result = None
    # A flat horizontal scanline is also a period, even in a vertical gradient.
    for step in range(1, w//3 + 1):
        visible_pair = ~(covered[:, :-step] | covered[:, step:])
        if np.any(visible_pair & (pixels[:, :-step] != pixels[:, step:])):
            continue
        tail = (-w) % step
        src = np.pad(pixels, ((0, 0), (0, tail))).reshape(h, -1, step)
        seen = ~np.pad(covered, ((0, 0), (0, tail)), constant_values=True).reshape(src.shape)
        if np.any(seen.sum(1) < 2):
            continue
        low = np.where(seen, src, 255).min(1)
        high = np.where(seen, src, 0).max(1)
        if not np.array_equal(low, high):
            continue
        candidate = low[:, np.arange(w)%step]
        if result is not None and not np.array_equal(result, candidate):
            return None
        result = candidate
    return result


def _unshaded_fill(a, x, y, ink, fg, peers=()):
    """Recover only the ink. Demand agreement on every exposed background pixel."""
    h, w = ink.shape
    tile = a[y:y+h, x:x+w]
    if not np.array_equal(tile == fg, ink):
        return
    exposed = ~ink
    colors = np.where(exposed, tile, 255).min(1)
    flat = (colors == np.where(exposed, tile, 0).max(1)) & exposed.any(1)
    if flat.any() and not np.ptp(colors[flat]):
        if flat.all():
            return np.full_like(tile, colors[0])
        # A line crossing into tiled scenery can have a flat top or bottom.
        origin = max(0, x-16)
        strip = a[y:y+h, origin:x+w+16][~flat]
        repeat = _witnessed_repeat(strip, strip == fg)
        if repeat is not None:
            base = np.full_like(tile, colors[flat][0])
            base[~flat] = repeat[:, x-origin:x+w-origin]
            return base

    # An unlettered copy of a panel may be offset horizontally in another frame.
    result = None
    for other in peers:
        views = np.lib.stride_tricks.sliding_window_view(other[y:y+h], w, axis=1).transpose(1, 0, 2)
        for plate in views[(views[:, exposed] == tile[exposed]).all(1)]:
            if np.any(plate == fg):
                continue
            if result is not None and not np.array_equal(result, plate):
                return
            result = plate
    return result


def _witnessed_block_fill(lane, covered):
    """Restore color blocks from their visible edges, without guessing a hue."""
    filled = lane.copy()
    grids = []
    for row, hidden, out in zip(lane, covered, filled):
        if not hidden.any():
            continue
        visible = row[~hidden]
        if len(visible) < 2:
            return None
        if np.all(visible == visible[0]):
            out[hidden] = visible[0]
            continue
        # Only abrupt boundaries whose two pixels are still visible may vote.
        edges = np.flatnonzero((row[1:] != row[:-1]) & ~(hidden[1:] | hidden[:-1])) + 1
        if len(edges) < 3:
            return None
        spacing = int(np.gcd.reduce(np.diff(edges)))
        answers = defaultdict(set)
        for step in range(2, spacing+1):
            if spacing % step:
                continue
            phase = int(edges[0] % step)
            candidate = row.copy()
            cuts = np.arange(phase or step, len(row), step)
            for cols in np.split(np.arange(len(row)), cuts):
                known = row[cols][~hidden[cols]]
                if len(known) < min(2, len(cols)) or not np.all(known == known[0]):
                    break
                candidate[cols[hidden[cols]]] = known[0]
            else:
                answers[candidate.tobytes()].add((step, phase))
        if len(answers) != 1:
            return None
        answer, observed = next(iter(answers.items()))
        out[:] = np.frombuffer(answer, dtype=lane.dtype)
        grids.append(observed)
    return filled if len(grids) >= 2 and set.intersection(*grids) else None


def _shared_rail_colors(left, right):
    """A background shade must be visible on both rails on the same row."""
    flat = (left == right[:, :1]).all(1) & (right == right[:, :1]).all(1)
    return np.unique(right[flat, 0])


def _periodic_zero_ink_lead(a, palette, bearings, old):
    """Recover a clipped fragment on a witnessed repeated fill without changing color-key ink."""
    if (a.shape not in ((240, 320), (80, 320)) or not old.get("uncertain")
            or old.get("kind") != "fixed" or not 8 <= old["height"] <= 14
            or not old.get("clip_top") or not old.get("ink_palette")
            or len(old["advances"]) != 1):
        return None
    x, y, w = (old[k] for k in ("x", "y", "width"))
    y -= old["clip_top"]
    shade = old.get("shadow")
    if (not 0 <= y <= len(a)-16 or shade in (None, 0)
            or palette[0].min() < 170 or palette[shade].max() > 70
            or any(zlib.decompress(bytes.fromhex(old["ink_palette"])))):
        return None
    band = a[y:y+16]
    columns = np.flatnonzero((band == 0).any(0))
    clusters = np.split(columns, np.flatnonzero(np.diff(columns) > 6)+1)
    match = [c for c in clusters if c.size and c[0] < x+w and c[-1] >= x]
    if len(match) != 1:
        return None
    cols = match[0]
    lo, hi = max(0, int(cols[0])-3), min(320, int(cols[-1])+5)
    observed = band[:,lo:hi] == 0
    read = _spaced_line(observed, bearings.strokes)
    if not read:
        return None
    offset, line = read
    left = lo+offset
    width = max(dx+step for _,dx,step in line)
    if not (lo <= left < x-5 and left+width <= hi):
        return None
    native = "".join(ch for ch, _, _ in line)
    text = "".join(native.split())
    suffix = "".join(COLOR.sub("", old["text"]).split())
    if (not suffix or text == suffix or not text.endswith(suffix)
            or sum(has_japanese_letters(ch) for ch in text) < 3):
        return None
    tile = band[:,left:left+width]
    ink = tile == 0
    shadows = tile == shade
    cast = _cast_shadow(ink)
    if np.any(cast & ~shadows):
        return None
    fringe = shadows & ~cast
    if np.count_nonzero(fringe) > 1 or fringe[:,1:].any():
        return None
    base = _witnessed_repeat(tile, ink | shadows)
    if base is None or len(np.unique(base)) < 2 or np.any(base == 0):
        return None
    bounds = [left, y, left+width, y+16]
    row = _small_bitmap_region(a, palette, (), _sample_styles, left, y, width, 16,
                               ink, base, line, shade, 12, bounds, "left", cast)
    row.pop("font_size", None)
    row.update(source_zero_cast_ink=True, preserve_right_margin=True)
    if fringe.any():
        row["preserved_pixels"] = [[int(px), int(py)] for py, px in np.argwhere(fringe)]
    if len(row["styles"]) == 1:
        row["source_default_style"] = next(iter(row["styles"]))
    return row


def _periodic_dialogue_rows(image, a, palette, tables, profiles, bearings, existing, *,
                            block_fill=False, final_anchors=False):
    """Read missing exact rows from a witnessed source fill."""
    if a.shape not in ((80, 320), (240, 320)):
        return []
    alpha = image.info.get("transparency")
    recovered = []
    for frame_y in range(0, len(a), 80):
        frame = a[frame_y:frame_y + 80]
        top = frame_y + 8
        anchors = [r for r in existing if top <= r["y"] < top + 64]
        frame_rows = []
        proved_blocks = False
        edges = frame[:, 1:] != frame[:, :-1]
        seams = (frame[1:, 8:-8] != frame[:-1, 8:-8]).sum(1)
        panel_width = a.shape[1] - 16
        # Permit a few unchanged pixels along an otherwise continuous border.
        if (min(edges[:, :7].any(1).sum(), edges[:, -7:].any(1).sum()) < 40
                or min(seams[:4].max(), seams[-4:].max()) < panel_width - 4):
            continue
        panel = frame[8:-8, 8:-8]
        if isinstance(alpha, int) and np.any(panel == alpha):
            continue
        if isinstance(alpha, bytes) and any(
                c < len(alpha) and alpha[c] != 255 for c in np.unique(panel)):
            continue
        first = min((r["x"] for r in anchors), default=80)
        for y in range(top, top + 64, 16):
            if any(r["y"] < y + 16 and y < r["y"] + r["height"] for r in anchors):
                continue
            # Try the text lane after the engine's portrait slot only if the
            # other recognized rows leave it clear as well.
            for left in ((8, 80) if first >= 80 else (8,)):
                candidates = _periodic_lane_candidates(
                    a, palette, tables, profiles, bearings, anchors, top, left, y, block_fill, final_anchors,
                )
                if candidates:
                    if len(candidates) == 1:
                        row, block = candidates[0]
                        frame_rows.append(row)
                        proved_blocks |= block
                    break
        if block_fill and not proved_blocks:
            continue
        if anchors or len(frame_rows) >= 2 or proved_blocks:
            recovered.extend(frame_rows)
    return recovered


def _periodic_lane_candidates(a, palette, tables, profiles, bearings, anchors, top, left, y, block_fill, final_anchors):
    lane = a[y:y + 16, left:312]
    intensity = palette[lane].astype(np.int16).sum(2)
    levels = np.unique(intensity)
    if len(levels) < 3:
        return []
    masks = [lane == c for c in np.unique(lane)]
    for lo, hi in zip(levels, levels[1:]):
        if hi - lo >= 36:
            masks.extend((intensity <= lo, intensity >= hi))
    tested = set()
    candidates = []
    for ink in masks:
        if not 30 <= ink.sum() <= lane.size // 3 or (ink[0].any() and ink[-1].any()):
            continue
        signature = np.packbits(ink).tobytes()
        if signature in tested:
            continue
        tested.add(signature)
        xs = np.flatnonzero(ink.any(0))
        x, end = int(xs[0]), int(xs[-1]) + 1
        reads = {tuple(found) for profile in profiles
                 if (found := bearings.decode_cells(ink[:, x:end], profile))}
        tracked = not reads
        if tracked:
            # Clipped bearings can change an advance even when
            # every stroke matches the same stock glyphs exactly.
            match = bearings._decode_tracked(ink[:, x:end], "strokes")
            if match and match[0] == 0:
                reads.add(tuple(match[1]))
        if len(reads) != 1:
            continue
        letters = next(iter(reads))
        if sum(has_japanese_letters(ch) for ch, _, _ in letters) < (3 if anchors else 2):
            continue
        cast = _shift_ink(ink)
        base = _witnessed_repeat(lane, ink | cast)
        found_blocks = False
        if base is None and block_fill and left == 80 and x < 4:
            base = _witnessed_block_fill(lane, ink | cast)
            found_blocks = base is not None
        stray = np.zeros_like(ink)
        if base is None:
            # Independently visible stripes determine the fill.
            # Protect quantized background samples next to the text.
            outer_l = a[y:y+16, left-8:left]
            outer_r = a[y:y+16, 300:308]
            stripe = outer_r[:, :1]
            if not np.all(outer_l == stripe) or not np.all(outer_r == stripe):
                continue
            base = np.broadcast_to(stripe, lane.shape)
            stray = (lane != base) & ~(ink | cast)
            if stray.sum() > max(2, (cast & ~ink).sum()//20):
                continue
            if final_anchors:
                fill_colors = _shared_rail_colors(a[top:top+64, left-8:left], a[top:top+64, 300:308])
                if not np.isin(lane[stray], fill_colors).all():
                    continue
            else:
                fill_neighbor = a[max(top,y-3):min(top+64,y+19), 300]
                if any(lane[ry, rx] not in fill_neighbor[
                        max(0,y+ry-max(top,y-3)-3):y+ry-max(top,y-3)+4]
                       for ry,rx in np.argwhere(stray)):
                    continue
        diff = lane != base
        shadow = diff & cast & ~ink
        if np.any(ink & ~diff) or np.any(diff & ~(ink | cast | stray)) or not shadow.any():
            continue
        # Unowned pixels must not enlarge the writable area.
        w = int(np.flatnonzero((ink | shadow).any(0))[-1]) + 1 - x
        has_stray = bool(stray.any())
        if final_anchors and not has_stray:
            continue
        q = np.s_[:, x:x + w]
        bounds = [left + x, y, left + x + w, y + 16]
        shade = int(np.bincount(lane[shadow]).argmax())
        # Measure the original ramp in the late repair. Nearly
        # matching stock ramps can otherwise split one source color.
        colors = () if final_anchors else tables
        row = _small_bitmap_region(
            a, palette, colors, _sample_styles, left + x, y, w, 16,
            ink[q], base[q], list(letters), shade, 12, bounds, "left", shadow[q],
        )
        row.pop("font_size", None)
        row["source_shadow_colors"] = _pack_pixels(lane[shadow])
        if _set_periodic_row_colors(row, tables, palette, lane, ink, x, letters, anchors, base, tracked, stray, q):
            candidates.append((row, found_blocks))
    return candidates


def _set_periodic_row_colors(row, tables, palette, lane, ink, x, letters, anchors, base, tracked, stray, q):
    has_stray = bool(stray.any())
    # An approximated System ramp may request colours absent
    # from a full indexed palette. Quantize only that ramp to
    # colours actually present in the source strokes.
    if row["atlas"] is not None:
        atlas = tables[row["atlas"]]
        styled = _styled_lines(row["text"])[0]
        ink_colors = defaultdict(Counter)
        if len(styled) == len(letters):
            for (_, dx, advance), (_, style) in zip(letters, styled):
                sl = np.s_[:,x+dx:x+dx+advance]
                ink_colors[style].update(map(int,lane[sl][ink[sl]]))
        built, remapped, previous = [], {}, None
        for ch, style in styled:
            if style not in remapped:
                replacement = style
                if not style.startswith("#"):
                    ramp = atlas[int(style)]
                    known = (ramp[..., None, :] == palette).all(3).any(2)
                    if not known.all():
                        observed = ink_colors[style]
                        if not observed:
                            built = []
                            break
                        all_colors = [color for color, _ in observed.most_common()]
                        available = palette[all_colors]
                        distances = np.abs(ramp[..., None, :].astype(np.int16) - available).sum(3)
                        clipped = available[distances.argmin(2)]
                        replacement = "#" + bytes(available[0]).hex().upper()
                        # There is no unambiguous mapping if two
                        # source styles need different ramps.
                        if replacement in row["styles"] and row["styles"][replacement] != clipped.tobytes().hex():
                            built = []
                            break
                        row["styles"][replacement] = clipped.tobytes().hex()
                remapped[style] = replacement
            marker = remapped[style]
            if marker != previous:
                built.append(f"\\C[{marker}]")
                previous = marker
            built.append(ch.replace("\\", "\\\\"))
        if not built:
            return False
        if any(k != v for k, v in remapped.items()):
            row["text"] = "".join(built)
    if not anchors or tracked or has_stray or base.min() == base.max():
        styles = Counter(style for ch, style in _styled_lines(row["text"])[0] if not ch.isspace())
        style, count = styles.most_common(1)[0]
        if style in row["styles"] and count * 2 > styles.total():
            row["source_default_style"] = style
    if (not anchors or has_stray) and "source_default_style" not in row:
        # A recovered block must allow plain translated text.
        if row["atlas"] is None:
            return False
        ramp = tables[row["atlas"]][0]
        if not (ramp[..., None, :] == palette).all(3).any(2).all():
            return False
    if has_stray:
        row["preserved_pixels"] = [[int(rx),int(ry)] for ry,rx in np.argwhere(stray[q])]
    return True


def _grid_dialogue_rows(image, a, palette, profiles, bearings, prior):
    """Complete exact dialogue on a rectangular pixel grid witnessed through the text."""
    if (a.shape != (80, 320) or len(prior) < 2
            or any(not r.get("uncertain") or r.get("kind") != "fixed" for r in prior)):
        return []
    if image.info.get("transparency") is not None:
        return []
    edges = a[:, 1:] != a[:, :-1]
    seams = (a[1:, 8:-8] != a[:-1, 8:-8]).sum(1)
    if min(edges[:, :7].any(1).sum(), edges[:, -7:].any(1).sum()) < 40 or min(seams[:4].max(), seams[-4:].max()) < 300:
        return []
    for left, right in ((80, 312), (80, 240)):
        # The second lane leaves both stock portrait slots outside the proof.
        if right < 312 and (len(np.unique(a[16:64, 256:304])) < 12 or len(np.unique(a[16:64, 16:64])) < 12):
            continue
        if any(r["x"] < left or r["x"] + r["width"] > right for r in prior):
            continue
        pixels = a[4:-4, left:right]
        dy = np.flatnonzero((pixels[1:] != pixels[:-1]).sum(1) >= pixels.shape[1] // 3) + 1
        dx = np.flatnonzero((pixels[:, 1:] != pixels[:, :-1]).sum(0) >= pixels.shape[0] // 3) + 1
        if min(len(dx), len(dy)) < 3:
            continue
        sx, sy = (int(np.gcd.reduce(np.diff(es))) for es in (dx, dy))
        if min(sx, sy) < 2:
            continue

        changed = False
        fill = pixels.copy()
        for ys in np.split(np.arange(len(pixels)), np.arange(dy[0] % sy or sy, len(pixels), sy)):
            for xs in np.split(np.arange(pixels.shape[1]), np.arange(dx[0] % sx or sx, pixels.shape[1], sx)):
                patch = np.s_[ys[0]:ys[-1]+1, xs[0]:xs[-1]+1]
                src = pixels[patch]
                if np.all(src == src[0, 0]):
                    continue
                votes = np.bincount(src.ravel())
                color = votes.argmax()
                witness = src == color
                if votes[color] * 2 <= src.size or min(witness.any(0).sum(), witness.any(1).sum()) < 2:
                    break
                fill[patch] = color
                changed = True
            else:
                continue
            break
        else:
            difference = pixels != fill
            if not changed or difference[:4].any() or difference[-4:].any():
                continue
            observed = ~difference
            # Both axes must still be visible without using any pixel about to be erased.
            xw = np.flatnonzero(((pixels[:, 1:] != pixels[:, :-1]) & observed[:, 1:] & observed[:, :-1]).sum(0) >= 2) + 1
            yw = np.flatnonzero(((pixels[1:] != pixels[:-1]) & observed[1:] & observed[:-1]).sum(1) >= 2) + 1
            if len(xw) < 3 or len(yw) < 3 or np.any((xw - dx[0]) % sx) or np.any((yw - dy[0]) % sy):
                continue
            delta = palette[pixels].astype(np.int16).sum(2) - palette[fill].astype(np.int16).sum(2)
            rows = []
            for y in range(8, 72, 16):
                line = np.s_[y-4:y+12]
                edited, value = difference[line], delta[line]
                if not edited.any():
                    continue
                candidates = {}
                for sign in (1, -1):
                    contrast = sign * value
                    for cutoff in np.unique(contrast[edited & (contrast > 0)]):
                        ink = edited & (contrast >= cutoff)
                        if ink.sum() < 18:
                            break
                        cast = _shift_ink(ink)
                        if np.any(edited & ~(ink | cast)):
                            continue
                        previous = np.flatnonzero(ink.any(0))
                        x, end = int(previous[0]), int(previous[-1])+1
                        glyphs = ink[:, x:end]
                        reads = {tuple(r) for profile in profiles if (r := bearings.decode_cells(glyphs, profile))}
                        if not reads and (tracked := bearings._decode_tracked(glyphs, "strokes")) and tracked[0] == 0:
                            reads.add(tuple(tracked[1]))
                        if len(reads) != 1:
                            continue
                        letters = next(iter(reads))
                        if sum(has_japanese_letters(ch) for ch, _, _ in letters) < 3:
                            continue
                        shadow = edited & ~ink
                        rightmost = int(np.flatnonzero(edited.any(0))[-1])+1
                        width = rightmost - x
                        if edited[:, :x].any():
                            continue
                        q = np.s_[:, x:rightmost]
                        source = pixels[line]
                        shade = int(np.bincount(source[shadow]).argmax()) if shadow.any() else None
                        bounds = [left+x, y, left+rightmost, y+16]
                        row = _small_bitmap_region(a, palette, (), _sample_styles, left+x, y, width, 16,
                                                   ink[q], fill[line][q], list(letters), shade, 12, bounds, "left", shadow[q])
                        row.pop("font_size", None)
                        if shadow.any():
                            row["source_shadow_colors"] = _pack_pixels(source[shadow])
                        if len(row["styles"]) != 1:
                            continue
                        row["source_default_style"] = next(iter(row["styles"]))
                        candidates[(letters, ink.tobytes())] = row
                if len(candidates) != 1:
                    break
                rows.append(next(iter(candidates.values())))
            else:
                if len(rows) < 2 or any(
                    not any(q["x"] <= r["x"] and r["x"]+r["width"] <= q["x"]+q["width"]+1
                            and q["y"] <= r["y"] and r["y"]+r["height"] <= q["y"]+16 for q in rows)
                    for r in prior
                ):
                    continue
                if sum(q["width"] for q in rows) > sum(r["width"] for r in prior):
                    return rows
    return []


def _framed_repeat_missing_rows(a, palette, profiles, bearings, existing):
    """Complete an empty baseline where both exact glyphs and repeated source fill are proved."""
    h, w = a.shape
    if not existing or not 96 <= w <= 640:
        return []
    if 40 <= h <= 80:
        panes = [(0, h)]
    elif (h, w) == (240, 320):
        panes = [(y, y+80) for y in range(0, h, 80)]
    else:
        return []
    out = []
    for first, last in panes:
        top = first+8
        anchors = [r for r in existing if top <= r["y"] < last-8 and r.get("kind") == "fixed"
                   and (r["y"]-r.get("clip_top", 0)-top) % 16 == 0]
        if not anchors:
            continue
        left = min(r["x"] for r in anchors)
        if left < 8 or left > w//3:
            continue
        frame = a[first:last]
        rails = frame[:, 1:] != frame[:, :-1]
        seams = (frame[1:, 8:-8] != frame[:-1, 8:-8]).sum(1)
        if (min(rails[:, :7].any(1).sum(), rails[:, -7:].any(1).sum()) < len(frame)//2
                or min(seams[:4].max(), seams[-4:].max()) * 10 < (w-16)*9):
            continue

        for y in range(top, last-8-15, 16):
            if any(r["y"] < y+16 and y < r["y"]+r["height"] for r in existing):
                continue
            lane = a[y:y+16, left:w-8]
            lum = palette[lane].astype(np.int16).sum(2)
            options = {}
            for sign in (1,-1):
                value = sign*lum
                levels = np.unique(value)
                for lo, hi in zip(levels, levels[1:]):
                    if hi-lo < 20:
                        continue
                    ink = value >= hi
                    if not 30 <= ink.sum() <= lane.size//3:
                        continue
                    xx = np.flatnonzero(ink.any(0))
                    x, end = int(xx[0]), int(xx[-1])+1
                    if end-x < 20 or ink[0].any() and ink[-1].any():
                        continue
                    view = ink[:, x:end]
                    reads = {tuple(v) for p in profiles if (v := bearings.decode_cells(view,p))}
                    if not reads and (v := bearings._decode_tracked(view,"strokes")) and v[0] == 0:
                        reads.add(tuple(v[1]))
                    if len(reads) != 1:
                        continue
                    letters = next(iter(reads))
                    if sum(has_japanese_letters(ch) for ch, _, _ in letters) < 3:
                        continue
                    cast = _shift_ink(ink)
                    base = _witnessed_repeat(lane, ink|cast)
                    if base is None:
                        continue
                    edited = lane != base
                    shadow = edited & cast & ~ink
                    if np.any(ink & ~edited) or np.any(edited & ~(ink|cast)) or not shadow.any():
                        continue
                    end = int(np.flatnonzero(edited.any(0))[-1])+1
                    q = np.s_[:,x:end]
                    shade = int(np.bincount(lane[shadow]).argmax())
                    bounds = [left+x,y,left+end,y+16]
                    row = _small_bitmap_region(a,palette,(),_sample_styles,left+x,y,end-x,16,
                                               ink[q],base[q],list(letters),shade,12,bounds,"left",shadow[q])
                    row.pop("font_size",None)
                    styles = Counter(style for ch, style in _styled_lines(row["text"])[0] if not ch.isspace())
                    primary,count = styles.most_common(1)[0]
                    if primary not in row["styles"] or count*2 <= styles.total():
                        continue
                    row["source_default_style"] = primary
                    row["source_shadow_colors"] = _pack_pixels(lane[shadow])
                    options[(letters,ink.tobytes())] = row
            if len(options) == 1:
                out.append(next(iter(options.values())))
    return out


def _witnessed_quantized_lane(lane, palette, ink, cast):
    """Repaint only verified strokes using two nearby observed background rails."""
    base = lane.copy()
    shadow = np.zeros_like(ink)
    for y, (source, writing) in enumerate(zip(lane, ink|cast)):
        if not writing.any():
            continue
        visible = np.flatnonzero(~writing)
        if len(visible) < 48:
            return None
        observed = palette[np.unique(source[visible])].astype(np.int16)
        if np.ptp(observed, axis=0).max() > 6:
            return None
        for x in np.flatnonzero(writing):
            if not ink[y,x]:
                nearest = np.abs(observed-palette[source[x]].astype(np.int16)).max(1).min()
                if nearest <= 6:
                    continue
                if nearest < 14:
                    return None
                shadow[y,x] = True
            at = int(np.searchsorted(visible,x))
            if at < 2 or len(visible)-at < 2:
                return None
            x0,x1 = int(visible[at-1]),int(visible[at])
            base[y,x] = source[x0 if x-x0 <= x1-x else x1]
    return base,shadow


def _witnessed_native_horizontal_lanes(a,palette,bearings,regions):
    """Complete anchored lines with physical viewport edges and exact row ink."""
    if a.shape != (240,320) or not regions:
        return regions
    result = list(regions)
    for top in (0,80,160):
        supports = [r for r in regions if r.get("kind")=="fixed" and r.get("ink")
                    and top+8 <= r["y"] < top+72 and (r["y"]-top) % 16 == 8
                    and 8 <= r["x"] <= 86 and r.get("shadow") is not None]
        if not supports:
            continue
        left = 8 if min(r["x"] for r in supports)<28 else 80
        if left==80 and min(r["x"] for r in supports)<80:
            continue
        panel=a[top:top+80]
        sides=panel[:,1:]!=panel[:,:-1]
        seams=(panel[1:,8:312]!=panel[:-1,8:312]).sum(1)
        if min(sides[:,:7].any(1).sum(),sides[:,-7:].any(1).sum())<72 or min(seams[:4].max(),seams[-4:].max())<303:
            continue
        lane=panel[8:72,left:312]
        rails=panel[8:72,304:312]
        if not (rails==rails[:,:1]).all():
            continue
        fill=rails[:,:1]
        supported=set()
        for r in supports:
            supported.update(r["y"]+16*i for i in range(len(r["advances"])))
        for y in range(0,64,16):
            absolute=y+top+8
            if min(abs(absolute-z) for z in supported)>16:
                continue
            if any(r["x"] + r["width"] > left and r["y"] < absolute + 16
                   and r["y"] + r["height"] > absolute for r in regions):
                continue
            original=lane[y:y+16]
            bg=fill[y:y+16]
            changed=original!=bg
            if not 45 <= changed.sum() <= original.size//2:
                continue
            if (original==bg).sum(1).min()<max(24,original.shape[1]//4):
                continue
            values=palette[original].astype(np.int16).sum(2)
            levels=np.unique(values[changed])
            choices={}
            for h in [levels[0],*(hi for lo,hi in zip(levels,levels[1:]) if hi-lo>=18)]:
                ink=changed & (values>=h)
                matched=_spaced_line(ink,bearings.strokes)
                if not matched:
                    continue
                x,letters=matched
                text=''.join(ch for ch,_,_ in letters)
                if sum(has_japanese_letters(ch) for ch in text)<2:
                    continue
                if left==80 and x>6:
                    continue
                shadow = _cast_shadow(ink)
                shadow &= changed
                if not shadow.any():
                    continue
                known_shade=[r["shadow"] for r in supports]
                shade=int(np.bincount(original[shadow]).argmax())
                if shade not in known_shade or (original[shadow]==shade).sum()*100 < shadow.sum()*85:
                    continue
                if np.abs(palette[original[shadow]].astype(np.int16)-palette[shade]).max()>20:
                    continue
                stray=changed & ~(ink|shadow)
                if stray.sum()>max(2,shadow.sum()//8):
                    continue
                sy,sx=np.nonzero(stray)
                source=palette[original[sy,sx]].astype(np.int16)
                if (np.abs(source-palette[bg[sy,0]])>[9,5,9]).any():
                    continue
                extent=np.flatnonzero((ink|shadow).any(0))
                if extent[0]<x:
                    continue
                end=max(x+letters[-1][1]+letters[-1][2],int(extent[-1])+1)
                if end>lane.shape[1]:
                    continue
                q=np.s_[:,x:end]
                area=original[q]
                erasure=np.where((ink|shadow)[q],bg,area)
                row=_sample_styles((0,0,end-x,1,[letters],ink[q],erasure,None,"spaced"),area,palette,())
                row.update(shadow=shade,source_shadow=_pack_mask(shadow[q]),
                           source_shadow_colors=_pack_pixels(area[shadow[q]]))
                if stray[q].any():
                    row["preserved_pixels"]=[[int(rx),int(ry)] for ry,rx in np.argwhere(stray[q])]
                px=left+x
                limits=[px,absolute,left+end,absolute+16]
                row.update(x=px,y=absolute,kind="fixed",limits=limits,placement={"align":"left","bounds":limits.copy()})
                choices[(tuple(letters),ink.tobytes())]=row
            if len(choices)==1:
                result.extend(choices.values())
    return result


def _complete_quantized_dialogue_rows(a, palette, profiles, bearings, regions):
    """Complete an anchored native dialogue band, including physically attached panels."""
    h,w = a.shape
    if w != 320 or h < 48 or h > 240 or not regions:
        return regions
    anchors = [r for r in regions if r.get("kind") == "fixed" and not r.get("frame")
               and 0 < r["height"] <= 64 and r.get("ink")]
    if not anchors:
        return regions
    anchor_top = lambda r: r["y"] - r.get("clip_top",0)
    bounds = []
    if h in (80,160,240):
        for top in range(0,h,80):
            supports = [r for r in anchors if top <= anchor_top(r) < top+80 and (anchor_top(r)-top) % 16 == 8]
            if not supports or min(r["x"] for r in supports)>92:
                continue
            panel = a[top:top+80]
            sides = panel[:,1:] != panel[:,:-1]
            seams = (panel[1:,8:-8] != panel[:-1,8:-8]).sum(1)
            border = (min(sides[:,:7].any(1).sum(), sides[:,-7:].any(1).sum()) >= 40
                      and min(seams[:4].max(),seams[-4:].max()) >= 275)
            attached = top > 0 and np.count_nonzero(a[top]!=a[top-1]) >= 304 and len(supports)>=2
            if border or attached:
                left = 0 if attached and not border else max(0, min(r["x"] for r in supports)-8)
                bounds.extend((y,left,320 if attached and not border else 312) for y in range(top+8,top+72,16))
    else:
        aligned = defaultdict(list)
        for r in anchors:
            if 80 <= r["x"] < 96 and r.get("row_pitch", 16) == 16:
                aligned[anchor_top(r)%16].extend(anchor_top(r)+16*i for i in range(len(r.get("advances",()))))
        for ys in aligned.values():
            ys = sorted(set(ys))
            if len(ys) >= 2 and ys[1]-ys[0] == 16 and ys[0] >= 16:
                bounds.append((ys[0]-16,72,312))
    result = list(regions)
    for y,left,right in sorted(set(bounds)):
        overlap = [r for r in regions if r["y"] < y+16 and r["y"]+r["height"] > y]
        if any(not r.get("uncertain") or r.get("kind") != "fixed"
               or anchor_top(r)!=y or not r.get("ink") for r in overlap):
            continue
        lane = a[y:y+16,left:right]
        lum = palette[lane].astype(np.int16).sum(2)
        found = {}
        plain = lambda s: "".join(COLOR.sub("",s).split())
        levels = np.unique(lum)
        for threshold in (hi for lo,hi in zip(levels,levels[1:]) if hi-lo >= 20):
            ink = lum >= threshold
            xx = np.flatnonzero(ink.any(0))
            if len(xx)<20 or not 30 <= ink.sum() <= lane.size//3:
                continue
            x0,x1 = int(xx[0]),int(xx[-1])+1
            q = ink[:,x0:x1]
            exact = {tuple(row) for pr in profiles if (row:=bearings.decode_cells(q,pr))}
            if not exact and (row:=bearings._decode_tracked(q,"strokes")) and row[0] == 0:
                exact.add(tuple(row[1]))
            if len(exact)!=1:
                continue
            letters = next(iter(exact))
            text = "".join(ch for ch,_,_ in letters)
            if sum(has_japanese_letters(ch) for ch in text)<3 or len(plain(text))<=sum(len(plain(r["text"])) for r in overlap):
                continue
            if any(not plain(r["text"]) or plain(r["text"]) not in plain(text) for r in overlap):
                continue
            for r in overlap:
                old = _unpack_mask(r["ink"])
                if old.size < 16*r["width"]:
                    break
                iy,ix = np.nonzero(old[:16*r["width"]].reshape(16,r["width"]))
                ix += r["x"]-left
                if not len(ix) or ix.min()<0 or ix.max()>=ink.shape[1] or not ink[iy,ix].all():
                    break
            else:
                cast = _shift_ink(ink)
                witness = _witnessed_quantized_lane(lane,palette,ink,cast)
                if witness is None:
                    continue
                fill,shadow = witness
                if shadow.any():
                    x1 = max(x1,int(np.flatnonzero(shadow.any(0))[-1])+1)
                mask = np.s_[:,x0:x1]
                shade = int(np.bincount(lane[shadow]).argmax()) if shadow.any() else None
                limits = [left+x0,y,left+x1,y+16]
                part = _small_bitmap_region(a,palette,(),_sample_styles,left+x0,y,x1-x0,16,
                                            ink[mask],fill[mask],list(letters),shade,12,limits,"left",shadow[mask])
                part.pop("font_size",None)
                if shadow.any():
                    part["source_shadow_colors"] = _pack_pixels(lane[shadow])
                styles = Counter(style for ch,style in _styled_lines(part["text"])[0] if not ch.isspace())
                mode,count = styles.most_common(1)[0]
                if mode not in part["styles"] or count*2<=styles.total():
                    continue
                part["source_default_style"] = mode
                found[(letters,ink.tobytes())] = part
        if len(found)==1:
            result = [r for r in result if r not in overlap]+list(found.values())
    return result


def _witnessed_rail_menu_rows(a, palette, tables, bearings, transparency):
    """Recover consecutive exact menu rows from backing independently exposed on both sides."""
    height, width = a.shape
    if not (48 <= height <= 144 and 56 <= width <= 160):
        return []
    corridor = a[:, 6:-6]
    votes = {}
    for y in range(4, height - 15):
        row = corridor[y:y + 16]
        donors = row[:, -8:]
        base = donors[:, -1:]
        if not np.all(donors == base) or len(np.unique(base)) < 2:
            continue
        levels = palette[row].max(2)
        brightest_fill = int(palette[base].max())
        variants = {}
        for threshold in np.unique(levels):
            if threshold <= brightest_fill:
                continue
            pen = levels >= threshold
            if pen[0].any() or pen[-1].any() or not (decoded := _spaced_line(pen, bearings.strokes)):
                continue
            start, line = decoded
            end = start + max(left + advance for _, left, advance in line)
            if (start < 2 or end > row.shape[1] - 8
                    or sum(has_japanese_letters(ch) for ch, _, _ in line) < 2
                    or not np.all(row[:, start - 1:start] == base)):
                continue
            if transparency is not None and np.any(row[:, start - 1:] == transparency):
                continue
            changes = row != base
            cast = _cast_shadow(pen)
            if (not cast.any() or not np.array_equal(changes[:, start:] & ~pen[:, start:], cast[:, start:])
                    or changes[:, end:].any()):
                continue
            colors = np.unique(row[cast])
            if len(colors) != 1 or palette[colors[0]].max() >= brightest_fill:
                continue
            variants[(start, tuple(line))] = (start, end, line, pen, cast, base, int(colors[0]))
        if len(variants) == 1:
            votes[y] = next(iter(variants.values()))

    covers = []
    for y, first in sorted(votes.items()):
        if y - 16 in votes:
            continue
        chain = [(y, first)]
        following = y + 16
        while following in votes and votes[following][0] == first[0] and votes[following][-1] == first[-1]:
            chain.append((following, votes[following]))
            following += 16
        if len(chain) >= 3:
            covers.append(chain)
    if len(covers) != 1:
        return []
    result = []
    for y, (start, end, line, pen, cast, base, shade) in covers[0]:
        x, right = start + 6, end + 6
        box = [x, y, right, y + 16]
        paper = np.broadcast_to(base, (16, right - x)).copy()
        part = _sample_styles((x, y, right, 1, [line], pen[:, start:end], paper, shade, "anchored"),
                              a, palette, tables)
        align = "center" if abs(x + right - width) <= 6 else "left"
        part.update(kind="fixed", limits=box, preserve_right_margin=True,
                    placement={"bounds": box.copy(), "align": align},
                    source_shadow=_pack_mask(cast[:, start:end]))
        result.append(part)
    return result


def _gradient_caption_gap(a, palette, tables, bearings, regions):
    """Join two fragments only when real pixels prove the missing middle."""
    if len(regions) != 2:
        return None
    first, last = sorted(regions, key=lambda r: r["x"])
    left_stop = first["x"] + first["width"]
    if (first["y"] != last["y"] or last["x"] - left_stop < 18
            or any(r.get("kind") != "fixed" or len(r["advances"]) != 1
                   or not 12 <= r["height"] <= 16 or r.get("preserved_pixels")
                   for r in regions)):
        return None
    y = first["y"]
    x, right = first["x"] - 8, last["x"] + last["width"] + 12
    if x < 1 or right >= a.shape[1] or y < 4 or y + 16 > a.shape[0]:
        return None
    original = a[y-4:y+16, x:right]
    fill = original[:, :1]
    if not (np.all(original[:, :4] == fill) and np.all(original[:, -4:] == fill)):
        return None
    ink = ((palette[original].astype(np.int16) - palette[fill]) >= 48).any(2)
    # Nearby bearings can mark spaces, but a blank column gutter still
    # separates two fields. The middle also needs its own visible ink.
    columns = np.flatnonzero(ink.any(0))
    if (len(columns) < 2 or np.diff(columns).max() > 15
            or not ink[:, left_stop-x:last["x"]-x].any()):
        return None
    changed = original != fill
    cast = _cast_shadow(ink)
    if not cast.any() or (cast & ~changed).any():
        return None
    shade = int(original[cast][0])
    if np.any(original[cast] != shade):
        return None
    stray = changed & ~(ink | cast)
    # A few terminal pixels can be the next exposed gradient stripe.
    # They remain in the background and are protected during writeback.
    if stray.any():
        rows = np.flatnonzero(stray.any(1))
        row = int(rows[0])
        if (stray.sum() > max(2, cast.sum() // 50) or len(rows) != 1
                or row + 1 == len(original) or row != np.flatnonzero(cast.any(1))[-1]
                or np.any(original[row, stray[row]] != fill[row+1, 0])):
            return None

    cols = np.flatnonzero((ink | cast).any(0))
    left, end = int(cols[0]), int(cols[-1]) + 1
    reads = {}
    for offset in range(len(original) - 15):
        tile = ink[offset:offset+16, left:end]
        if tile.sum() != ink.sum():
            continue
        for compact in (False, True):
            match = _spaced_line(tile, bearings.strokes, compact=compact)
            if match:
                start, cells = match
                literal = "".join(ch for ch, _, _ in cells)
                reads.setdefault(literal, (offset, start, cells))
    if len(reads) != 1:
        return None
    literal, (offset, start, cells) = next(iter(reads.items()))
    plain = "".join(literal.split())
    if any("".join(COLOR.sub("", r["text"]).split()) not in plain for r in regions):
        return None
    keep = np.s_[offset:offset+16, left:end]
    tile, shadow = ink[keep], cast[keep]
    cropped = original[keep]
    base = np.where(tile | shadow, fill[offset:offset+16], cropped)
    cells = [(ch, advance_x+start, width) for ch, advance_x, width in cells]
    out = _sample_styles((0, 0, end-left, 1, [cells], tile, base, None, "spaced"),
                         cropped, palette, tables)
    out["source_shadow"] = _pack_mask(shadow)
    out["shadow"] = shade
    if stray.any():
        out["preserved_pixels"] = [[int(px), int(py)] for py, px in np.argwhere(stray[keep])]
    top = y - 4 + offset
    bounds = [x+left, top, x+end, top+16]
    out.update(x=x+left, y=top, kind="fixed", limits=bounds,
               placement={"align": "left", "bounds": bounds.copy()})
    return out


def _restore_ruled_choice_gaps(a, palette, tables, bearings, prior):
    """Recover empty slots between already verified, ruled menu choices."""
    cohorts = defaultdict(set)
    for row in prior:
        text = COLOR.sub("",row["text"])
        adv = row.get("advances", ())
        x,y,h = (row[k] for k in ("x","y","height"))
        if (not text.startswith("■") or not 4 <= len(text) <= 13 or h != 14
                or len(adv)!=1 or not adv[0] or adv[0][0]!=12
                or not row.get("text","").startswith(r"\C[#FFFFFF]")):
            continue
        cohorts[x,y%16].add(y)
    out=[]
    for (x,_), ys in cohorts.items():
        if not 4<=len(ys)<=10 or max(ys)-min(ys)>144:
            continue
        left=x+12
        for y in range(min(ys)+16,max(ys),16):
            if y in ys or y+14>=a.shape[0] or left+25>=a.shape[1]:
                continue
            bg, rail = a[y,left], a[y-1,left]
            if not (palette[bg]==0).all() or rail==bg or not (64<=palette[rail].min()<=192):
                continue
            edges = (a[y-1,left:]!=rail) | (a[y+14,left:]!=rail)
            different = np.flatnonzero(edges)
            right = min(a.shape[1],left+144,left+(int(different[0]) if len(different) else a.shape[1]))
            if right-left < 36:
                continue
            slab=a[y:y+14,left:right]
            white=(palette[slab]==255).all(2)
            foreign=(slab!=bg)&~white
            if foreign.any():
                right=left+int(np.flatnonzero(foreign.any(0))[0])
                slab=slab[:,:right-left]
                white=white[:,:right-left]
            if right-left<36 or not white.any():
                continue
            # The slot begins after the existing 12-pixel cursor column.
            # The equal rails, cutout and exact masks are independent evidence.
            if (np.count_nonzero((palette[a[y:y+14,x:left]]==255).all(2))<40
                    or any(q["y"]<y+14 and q["y"]+q["height"]>y and
                           q["x"]<right and q["x"]+q["width"]>left for q in prior)):
                continue
            bits=np.pad(white,((1,1),(0,0)))
            q=_spaced_line(bits,bearings.strokes,compact=False)
            if not q:
                continue
            start, line=q
            if (start!=0 or not 3<=len(line)<=12 or
                    any(not has_japanese_letters(ch) for ch,_,_ in line)):
                continue
            w=line[-1][1]+line[-1][2]
            if w>right-left or bits[:,w:].any():
                continue
            src=np.pad(slab[:,:w],((1,1),(0,0)),constant_values=int(bg))
            r=_sample_styles((0,0,w,1,[line],bits[:,:w],np.full_like(src,bg),None,"spaced"),
                             src,palette,tables)
            bounds=[left,y,left+w,y+14]
            r.update(x=left,y=y,height=14,clip_top=1,kind="fixed",limits=bounds,
                     placement={"align":"left","bounds":bounds.copy()})
            out.append(r)
    return out


def _end_of_framed_key_legend(a, palette, tables, bearings, regions):
    """Read one last exact line above the bottom rail of a key legend."""
    def key_label(t):
        t = unicodedata.normalize("NFKC", COLOR.sub("",t))
        return re.fullmatch(r"[A-Za-z0-9]{1,6}\s*:\s*(.+)",t)

    rows=[r for r in regions if r.get("height",0)<=16
          and r["text"].startswith(r"\C[#FFFFFF]") and key_label(r["text"])]
    out=[]
    for seed in rows:
        x, y, w, h = _geometry(seed)
        top=y+h
        if top-2<0 or top+10>=a.shape[0]:
            continue
        at=x+w//2
        strip=a[top-2]
        bg=strip[at]
        if not (palette[bg]==0).all():
            continue
        ll=np.flatnonzero(strip[:at]!=bg)
        rr=np.flatnonzero(strip[at:]!=bg)
        if not len(ll) or not len(rr):
            continue
        left,right=int(ll[-1])+1,at+int(rr[0])
        if not 60<=right-left<=160 or x+w>right or left>x:
            continue
        frame=strip[left-1]
        if (frame!=strip[right] or not (64<=palette[frame].min()<=192)
                or not any(o is not seed and 10<=y-o["y"]<=20 and
                           left<=o["x"] and o["x"]+o["width"]<=right for o in rows)):
            continue
        bottom=next((j for j in range(top+10,min(top+16,a.shape[0]))
                    if (a[j,left-1:right+1]==frame).all()),None)
        if bottom is None or not ((a[y:bottom,left-1]==frame) & (a[y:bottom,right]==frame)).all():
            continue
        if any(o["y"]<bottom and o["y"]+o["height"]>top and o["x"]<right
               and o["x"]+o["width"]>left for o in (*regions, *out)):
            continue
        slab=a[top:bottom,left:right]
        ink=(palette[slab]==255).all(2)
        if not np.array_equal(slab!=bg,ink):
            continue
        ys=np.flatnonzero(ink.any(1))
        if not len(ys) or not 9<=ys[-1]-ys[0]+1<=13:
            continue
        found={}
        for clip in range(17-len(slab)):
            bits=np.pad(ink,((clip,16-clip-len(slab)),(0,0)))
            q=_spaced_line(bits,bearings.strokes,compact=False)
            if not q:
                continue
            start,line=q
            w1=line[-1][1]+line[-1][2]
            t="".join(ch for ch,_,_ in line)
            m=key_label(t)
            if (m and sum(has_japanese_letters(ch) for ch in m[1])>=3
                    and start+w1<=right-left and not ink[:,:start].any()
                    and not ink[:,start+w1:].any()):
                found.setdefault(t,(clip,bits,start,w1,line))
        if len(found)!=1:
            continue
        clip,bits,start,w1,line=next(iter(found.values()))
        src=np.pad(slab[:,start:start+w1],((clip,16-clip-len(slab)),(0,0)),constant_values=int(bg))
        r=_sample_styles((0,0,w1,1,[line],bits[:,start:start+w1],np.full_like(src,bg),None,"spaced"),
                         src,palette,tables)
        rect=[left+start,top,left+start+w1,bottom]
        r.update(x=rect[0],y=top,height=bottom-top,clip_top=clip,kind="fixed",limits=rect,
                 placement={"align":"left","bounds":rect.copy()})
        out.append(r)
    return out


def _shadow_menu_rows(a, palette, tables, bearings, prior):
    """Read one column of shadowed choices on the physical rows, not 16 px slots."""
    h, w = a.shape
    if not (36 <= h <= 240 and 12 <= w <= 160):
        return
    if prior:
        # Two known labels fix the text column, shadow and interval to examine.
        if len(prior) != 2 or any(r.get("kind") != "fixed" or len(r["advances"]) != 1 for r in prior):
            return
        first, last = sorted(prior, key=lambda r: r["y"])
        shade = first.get("shadow")
        if shade is None or last.get("shadow") != shade or first["x"] != last["x"]:
            return
        top, bottom = first["y"] + first["height"], last["y"]
        left = first["x"] - 8
        if left < 0 or bottom - top < 12:
            return
        panel = a[top:bottom, left:]
        fill = panel[:, :1]
        # Exclude the vertical rail. The exposed strip alongside the
        # labels must agree on the backing colour on every scanline.
        rails = np.flatnonzero((panel != fill).all(0))
        if not len(rails) or rails[0] < 20 or not np.all(panel[:, :4] == fill):
            return
        panel = panel[:, :rails[0]]
    else:
        # Borderless strips can start and end right on the first and last
        # ink columns. Require the entire bitmap to decode on a single grid.
        top = left = 0
        panel = a
        counts = np.bincount(a.ravel())
        bg = int(counts.argmax())
        if counts[bg] * 2 < a.size:
            return
        counts[bg] = 0
        shade = int(counts.argmax())
        fill = np.full((h, 1), bg, a.dtype)

    bands = _ink_runs((panel != fill).any(1))
    if (len(bands) < (2 if prior else 3) or bands[-1, 0] + 12 > len(panel)
            or not all(10 <= end - start <= 12 for start, end in bands)):
        return
    pitch = int(bands[1, 0] - bands[0, 0])
    if not 12 <= pitch <= 16 or not np.all(np.diff(bands[:, 0]) == pitch):
        return
    if prior and last["y"] - first["y"] != pitch * (len(bands) + 1):
        return
    result = []
    for start in bands[:, 0].tolist():
        end = start + 12
        raw = panel[start:end]
        shadow = raw == shade
        ink = (raw != fill[start:end]) & ~shadow
        if not shadow.any() or not ink.any():
            return
        # A moved dot can be located by its original shadow. Only use
        # that position for matching; keep the original pixels for redraw.
        expected = _cast_shadow(ink)
        delta = np.argwhere(expected != shadow)
        probe = ink
        if len(delta) == 2 and prior:
            (y, x), (yy, xx) = delta
            if y == 0 or x == 0 or yy != y or xx != x+1 or shadow[y,x] == shadow[yy,xx]:
                return
            probe = ink.copy()
            probe[y-1, x-1:xx] = shadow[y, x:xx+1]
            if not np.array_equal(_cast_shadow(probe), shadow):
                return
        elif len(delta) and (not prior or len(delta) != 1 or (shadow & ~expected).any()):
            return
        reads = []
        for clip in range(5):
            band = np.pad(probe, ((clip, 4-clip), (0, 0)))
            if found := bearings._decode_tracked(band, "strokes"):
                reads.append(found)
        if len(reads) != 1:
            return
        x, line = reads[0]
        if sum(has_japanese_letters(c) for c, _, _ in line) < 2 or any(c.isspace() for c, _, _ in line):
            return
        right = max(x + sum(step for _, _, step in line), int(np.flatnonzero((ink | shadow).any(0))[-1])+1)
        if right > raw.shape[1] or (ink | shadow)[:, :x].any():
            return
        bounds = [left+x, top+start, left+right, top+end]
        row = _small_bitmap_region(a, palette, tables, _sample_styles, left+x, top+start,
                                   right-x, 12, ink[:, x:right], fill[start:end], line,
                                   shade, 12, bounds, "left", shadow[:, x:right])
        row.pop("font_size", None)
        row.pop("shadow_palette", None)
        result.append(row)
    origins = [r["x"] for r in (*prior, *result)]
    if max(origins) - min(origins) <= 3:
        return sorted([*prior, *result], key=lambda r: r["y"])


def _flat_menu_rows(a, palette, tables, bearings, prior):
    """Read densely tracked colored rows without mixing their palette inks."""
    h, w = a.shape
    if not prior or not 36 <= h <= 120 or w < 64:
        return None
    bg = a[0, 0]
    if not ((a[:, 0] == bg).all() and (a[:, -1] == bg).all()):
        return None
    ink = a != bg
    # A native-size cutout can omit the window and leave an independent
    # portrait on a single matte. Do not include that artwork in the text lane.
    portrait = False
    if (h, w) == (80, 320) and not ink[:, 64:80].any():
        face = np.s_[16:64, 16:64]
        portrait = (ink[face].sum() >= 0.9 * 48**2
                    and ink[:, :64].sum() == ink[face].sum()
                    and np.unique(a[:, 80:][ink[:, 80:]]).size == 1)
    if portrait:
        ink[:, :80] = False
    elif len(prior) < 2 or not (palette[bg] == 0).all():
        return None
    bands = _ink_runs(ink.any(1))
    if not (2 if portrait else 3) <= len(bands) <= 9:
        return None
    result = []
    literals = []
    for begin, end in bands.tolist():
        if not 8 <= end - begin <= 12:
            return None
        cols = np.flatnonzero(ink[begin:end].any(0))
        x, right = int(cols[0]) - 2, int(cols[-1]) + 3
        if x < 0 or right > w:
            return None
        mask = ink[begin:end, x:right]
        readings = {}
        for clip in range(17 - len(mask)):
            logical = np.pad(mask, ((clip, 16-clip-len(mask)), (0, 0)))
            for compact in (False, True):
                found = _spaced_line(logical, bearings.strokes, compact=compact)
                if found:
                    start, line = found
                    readings.setdefault("".join(ch for ch, _, _ in line), (clip, start, line))
        if len(readings) != 1:
            return None
        literal, (clip, start, line) = next(iter(readings.items()))
        stop = min(h, end + 1)
        if start < 0 or mask[:, :start].any() or clip + stop - begin > 16:
            return None
        mask = mask[:, start:]
        x += start
        starts = [c[1] for c in line] + [line[-1][1] + line[-1][2]]
        # The painted bearing of the next glyph may reach just left of the
        # end of a tracked blank. Attribute it before reconstructing styles.
        for i, (ch, pos, width) in enumerate(line[:-1]):
            if ch.isspace() and not line[i+1][0].isspace():
                edge = np.flatnonzero(mask[:, pos:pos+width].any(0))
                if len(edge) and edge[0] >= width - 2:
                    starts[i+1] = pos + int(edge[0])
        cells = [(ch, starts[i], starts[i+1] - starts[i]) for i, (ch, _, _) in enumerate(line)]
        claimed = np.zeros(mask.shape[1], bool)
        for ch, pos, width in cells:
            if not ch.isspace():
                claimed[pos:pos+width] = True
        if mask[:, ~claimed].any():
            return None
        src = np.pad(a[begin:stop, x:right], ((clip, 16-clip-stop+begin), (0, 0)),
                     constant_values=int(bg))
        row = _sample_styles((0, 0, right-x, 1, [cells], src != bg, np.full_like(src, bg),
                              None, "spaced"), src, palette, tables)
        bounds = [x, begin, right, stop]
        row.update(x=x, y=begin, height=stop-begin, clip_top=clip, kind="fixed",
                   limits=bounds, placement={"align": "left", "bounds": bounds.copy()})
        result.append(row)
        literals.append((begin, end, "".join(literal.split())))
    # Never replace a known fragment unless the original MASK and text
    # belong to exactly the same recovered physical band.
    for old in prior:
        if len(old["advances"]) != 1:
            return None
        w0 = old["width"]
        old_ink = _unpack_mask(old["ink"], count=16*w0).reshape(16, w0)
        saved = np.flatnonzero(old_ink.any(1)) + old["y"] - old.get("clip_top", 0)
        plain = "".join(COLOR.sub("", old["text"]).split())
        if not len(saved) or not any(start <= saved[0] and saved[-1] < end and plain in text
                                     for start, end, text in literals):
            return None
    return result if sum(len(x[2]) for x in literals) > sum(
        len("".join(COLOR.sub("", r["text"]).split())) for r in prior) else None


def _system_cursor_sheet_row(a, palette, tables, bearings, rows):
    """Use the actual cursor skin to recover its exact tracked text row."""
    h, w = a.shape
    tiles = getattr(tables, "cursor_tiles", ())
    if not tiles or len(rows) < 2 or not (48 <= h <= 128 and 72 <= w <= 200):
        return rows
    # Standard 16px cursor: two 8px edge tiles and a repeating 16px middle.
    x = np.arange(8, w-8) - 4
    xx = np.where(x < 8, x, np.where(x >= w-16, 32-(w-8-x), 8+(x-8) % 16))
    y = np.arange(16)
    yy = np.where(y < 8, y, 16+y)
    lookup = {tuple(c): i for i, c in enumerate(palette)}
    found = {}
    for top in range(8, h-16, 16):
        raw = a[top:top+16, 8:w-8]
        rgb = palette[raw]
        seen = [r for r in rows if r["y"] < top+16 and r["y"]+r["height"] > top]
        for skin in tiles:
            expected = skin[yy[:, None], xx]
            delta = expected.astype(np.int16) - rgb
            change = (delta != 0).any(2)
            ink = delta.max(2) >= 60
            if not ink.any() or change[[0, -1]].any():
                continue
            footprint = _cast_shadow(ink)
            shadow = change & ~ink
            # Depending on cursor phase, pale cast pixels can be identical
            # to the underlying tile. No unaccounted mark may remain.
            if (shadow & ~footprint).any() or shadow.sum() < 0.45 * footprint.sum():
                continue
            parsed = _spaced_line(ink, bearings.strokes, compact=True)
            if not parsed:
                continue
            start, letters = parsed
            literal = "".join(ch for ch, _, _ in letters)
            if start or sum(has_japanese_letters(ch) for ch in literal) < 3:
                continue
            if any("".join(COLOR.sub("", r["text"]).split()) not in "".join(literal.split())
                   for r in seen):
                continue
            end = max(letters[-1][1]+letters[-1][2], int(np.flatnonzero(change.any(0))[-1])+1)
            end = min(end, w-16)
            cut, mask, cast = raw[:, :end], change[:, :end], shadow[:, :end]
            base = cut.copy()
            background = expected[:, :end]
            colors = np.unique(background[mask], axis=0)
            if any(tuple(c) not in lookup for c in colors) or not cast.any():
                continue
            for color in colors:
                base[mask & (background == color).all(2)] = lookup[tuple(color)]
            row = _sample_styles((0, 0, end, 1, [letters], ink[:, :end], base,
                                  None, "spaced"), cut, palette, tables)
            bounds = [8, top, w-8, top+16]
            row.update(x=8, y=top, kind="fixed", limits=bounds,
                       placement={"align": "left", "bounds": bounds.copy()},
                       shadow=int(np.bincount(cut[cast]).argmax()),
                       source_shadow=_pack_mask(cast),
                       source_shadow_colors=_pack_pixels(cut[cast]))
            found[(top, literal, base.tobytes())] = (row, seen)
    if len(found) != 1:
        return rows
    row, seen = next(iter(found.values()))
    return [r for r in rows if r not in seen] + [row]


def _viewport_cursor_rows(a, palette, tables, bearings, rows):
    """Read a cursor inside a native screenshot using its exposed rails."""
    if a.shape != (240,320) or not rows:
        return rows
    candidates = {(r["x"], r["y"]+dy+adjust) for r in rows if len(r["advances"]) == 1
                  for dy in (-32,-16,16,32) for adjust in (-2,0,2)}
    found = []
    boxes = set()
    for x, y in sorted(candidates):
        if not 0 <= y <= 224 or not 4 <= x <= 300:
            continue
        rail = a[y]
        spans = np.r_[0,np.flatnonzero(rail[1:] != rail[:-1])+1,320]
        for lo, hi in zip(spans, spans[1:]):
            lo, hi = int(lo), int(hi)
            if not (3 <= x-lo <= 7 and 36 <= hi-lo <= 192):
                continue
            if (lo,y,hi) in boxes:
                continue
            boxes.add((lo,y,hi))
            frame = a[y:y+16,lo:hi]
            outer, inner = frame[0,0], frame[1,1]
            if (outer == inner or
                    not np.all(frame[-1] == outer) or not np.all(frame[:,[0,-1]] == outer)
                    or not np.all(frame[[1,-2],1:-1] == inner)
                    or not np.all(frame[1:-1,[1,-2]] == inner)):
                continue
            cut = frame[:,2:-2]
            fill = cut[:,-1:]
            changed = cut != fill
            if (not .02 < changed.mean() < .55
                    or changed[[0,1,-2,-1]].any()
                    or len(np.unique(fill[2:-2])) < 2
                    or palette[inner].max() < int(palette[fill[2:-2,0]].max())+24):
                continue
            px = palette[cut].astype(np.int16)
            ink = (px - palette[fill]).max(2) >= 24
            shadow = _cast_shadow(ink)
            if not shadow.any() or not np.array_equal(changed, ink|shadow):
                continue
            # A large physical gutter separates a menu name from its numeric cost.
            used = np.flatnonzero(changed.any(0))
            gaps = np.flatnonzero(np.diff(used) >= 24)
            last = int(used[gaps[0]]+1) if len(gaps) else cut.shape[1]
            box_end = int(used[gaps[0]+1]-2) if len(gaps) else cut.shape[1]
            cast_colors = np.unique(cut[:,:last][shadow[:,:last]])
            if len(cast_colors) != 1 or not np.array_equal(cut[:,:last] == cast_colors[0],shadow[:,:last]):
                continue
            got = _spaced_line(ink[:,:last], bearings.strokes)
            if not got:
                # The last cell may have a few empty advance columns.
                got = _spaced_line(ink[:,:box_end], bearings.strokes)
            if not got or sum(has_japanese_letters(ch) for ch, _, _ in got[1]) < 3:
                continue
            start, line = got
            end = max(start+line[-1][1]+line[-1][2], int(used[used<last][-1])+1)
            left = lo+2+start
            if not 2 <= left-lo <= 8 or end > box_end or changed[:,:start].any():
                continue
            if any(r["x"] < lo+2+end and left < r["x"]+r["width"]
                   and r["y"] < y+14 and y+2 < r["y"]+r["height"] for r in (*rows,*found)):
                continue
            region = _sample_styles((left,y,lo+2+end,1,[line],ink[:,start:end],
                                     fill,int(cast_colors[0]),"spaced"),a,palette,tables)
            limits = [left,y+2,lo+2+box_end,y+14]
            region.update(y=y+2,height=12,clip_top=2,kind="fixed",limits=limits,placement={"align":"left","bounds":limits[:]})
            found.append(region)
    return rows + found if found else rows


def _pictured_viewport_lanes(a,palette,bearings,regions):
    """Recover exact text and cast on verified periodic panels in a screenshot strip."""
    h,w=a.shape
    if h!=240 or w%320 or not 2<=w//320<=12:
        return
    for origin in range(0,w,320):
        pane=a[160:,origin:origin+320]
        rails=np.bincount(pane[0,5:-5],minlength=len(palette))
        foot=np.bincount(pane[-2,5:-5],minlength=len(palette))
        if rails.max()<280 or foot.max()<280:
            continue
        for y in (168,184,200,216):
            l=origin+76
            slab=a[y:y+16,l:origin+312]
            peers=[r for r in regions if r["x"]+r["width"]>l and r["x"]<origin+312 and
                   r["y"]+r["height"]>y and r["y"]<y+16]
            if any(r["height"]>16 or r["x"]<l or r["x"]+r["width"]>origin+312 for r in peers):
                continue
            trials={}
            for pen in np.unique(slab):
                if palette[pen].max()<195:
                    continue
                ink=slab==pen
                if (ink.sum()<55 or ink.sum()>1000 or ink[0].any() or ink[-1].any()
                        or ink[:,:2].any() or ink[:,-2:].any()):
                    continue
                cast = _cast_shadow(ink)
                shades=np.unique(slab[cast])
                if len(shades)!=1 or palette[shades[0]].max()>185:
                    continue
                q=_spaced_line(ink,bearings.strokes,compact=False)
                if not q:
                    continue
                x,line=q
                t="".join(ch for ch,_,_ in line)
                end=x+line[-1][1]+line[-1][2]
                owned=ink|cast
                if (sum(has_japanese_letters(ch) for ch in t)<4 or end>slab.shape[1]
                        or owned[:,:x].any() or owned[:,end:].any() or
                        any(COLOR.sub("",r["text"]) not in t for r in peers)
                        or any(t==COLOR.sub("",r["text"]) for r in peers)):
                    continue
                bg=None
                for period in (8,12,16,24,32,48):
                    ref=np.empty((16,period),slab.dtype)
                    coverage=0
                    strong=True
                    for j in range(period):
                        donor=slab[:,j::period]
                        blank=(~owned[:,j::period])
                        full=blank.any(1)
                        count=blank.sum(1)
                        if not full.all():
                            strong=False
                            break
                        col=donor[np.arange(16),blank.argmax(1)]
                        if ((donor!=col[:,None])&blank).any():
                            strong=False
                            break
                        ref[:,j]=col
                        coverage+=int((count>=2).sum())
                    if strong and coverage*10>=9*ref.size:
                        bg=ref[:,np.arange(slab.shape[1])%period]
                        break
                if bg is None or not np.array_equal(slab!=bg,owned):
                    continue
                trials[t]=(x,end,line,ink,bg,int(shades[0]))
            if len(trials)!=1:
                continue
            x,end,line,ink,bg,shade=next(iter(trials.values()))
            # The source uses one solid ink color, not a System gradient.
            r=_sample_styles((0,0,end-x,1,[line],ink[:,x:end],bg[:,x:end],shade,"spaced"),
                             slab[:,x:end],palette,())
            bounds=[l+x,y,l+end,y+16]
            r.update(x=l+x,y=y,kind="fixed",limits=bounds,
                     placement={"align":"left","bounds":bounds.copy()})
            regions[:]=[p for p in regions if p not in peers]+[r]


def _rounded_cursor_choice(a,palette,tables,bearings,regions):
    """Read an unclaimed stock choice inside a symmetric stepped cursor."""
    for row in regions:
        x, y, w, h = _geometry(row)
        top=y-16
        right=x+w
        if (h!=16 or not 24<=w<=96 or w%12 or x<6 or right+5>=a.shape[1]
                or top<0 or y+32>a.shape[0]
                or not row["text"].startswith(r"\C[#FFFFFF]")
                or not any(o["x"]==x and o["y"]==y+16 and o["width"]==w
                           and o["height"]==16 and o["text"].startswith(r"\C[#FFFFFF]")
                           for o in regions)):
            continue
        if any(o["y"]<y and o["y"]+o["height"]>top and o["x"]<right
               and o["x"]+o["width"]>x for o in regions):
            continue
        left=a[top:y,x-5:x]
        mirror=a[top:y,right:right+5][:,::-1]
        shade=left[0,0]
        if not (np.array_equal(left,mirror) and np.array_equal(left,left[::-1])
                and (left[:,0]==shade).all() and palette[shade].max()<=72
                and all(len(np.unique(left[j]))>=3 for j in (2,3,12,13))):
            continue
        bg=left[:,-1:]
        if len(np.unique(bg))<4:
            continue
        view=a[top:y,x:right]
        # Independently observed face and rail colors differ by row. Only
        # the original glyph and its exact down-right cast may differ.
        changed=view!=bg
        ink=changed&(view!=shade)
        cast = _cast_shadow(ink)
        if (not np.array_equal(cast,changed&(view==shade)) or not ink.any()
                or palette[view[ink]].min()<170):
            continue
        q=_spaced_line(ink,bearings.strokes,compact=False)
        if not q:
            continue
        start,line=q
        word="".join(ch for ch,_,_ in line)
        if start or len(word)<2 or not has_japanese_letters(word):
            continue
        r=_sample_styles((0,0,w,1,[line],ink,bg,int(shade),"spaced"),view,palette,tables)
        bounds=[x,top,right,y]
        r.update(x=x,y=top,kind="fixed",limits=bounds, placement={"align":"left","bounds":bounds.copy()})
        return r


def _selected_row_in_double_frame(a, palette, tables, profiles, bearings, regions):
    """Read the missed selected row without changing either cursor rail."""
    if len(regions) < 2:
        return []
    h, w = a.shape
    result = []
    for row in regions:
        x, y, shade = row["x"], row["y"]-16, row.get("shadow")
        stop = row.get("placement", {}).get("bounds", (0,0,0,0))[2]
        if (row.get("kind") != "fixed" or shade is None or row["height"] != 16
                or len(row["advances"]) != 1 or not 3 <= x or not 0 <= y < h-32
                or not 34 <= stop-x <= 190 or stop >= w
                or not any(other["x"] == x and other["y"] == y+32 and other["height"] == 16
                           and other.get("shadow") == shade for other in regions)):
            continue
        # Two nested complete physical rails separate the highlighted field
        # from the outer panel. Match their pixels, not the menu wording.
        frame = None
        for l in range(x-5, x-2):
            if l < 0:
                continue
            for r in range(stop-3, stop+1):
                view = a[y:y+16,l:r]
                if view.shape[1] < x-l+27:
                    continue
                outer, inner = view[0,0], view[1,1]
                if outer == inner or shade in (outer,inner):
                    continue
                if (np.all(view[[0,-1]] == outer) and np.all(view[:,[0,-1]] == outer)
                        and np.all(view[[1,-2],1:-1] == inner)
                        and np.all(view[1:-1,[1,-2]] == inner)):
                    frame = r-3
                    break
            if frame is not None:
                break
        if frame is None or frame <= x or not np.array_equal(a[y:y+16,x-1], a[y:y+16,frame]):
            continue
        if any(q["x"] < frame and x < q["x"]+q["width"] and
               q["y"] < y+16 and y < q["y"]+q["height"] for q in (*regions,*result)):
            continue
        base = a[y:y+16,frame:frame+1]
        raw = a[y:y+16,x:frame]
        changed = raw != base
        shadow = changed & (raw == shade)
        ink = changed & ~shadow
        exact = _cast_shadow(ink)
        if ink.sum() < 24 or not np.array_equal(exact, shadow):
            continue
        footprint = np.flatnonzero(changed.any(0))
        width = ((int(footprint[-1])+12)//12)*12
        if not 36 <= width <= frame-x:
            continue
        # Require that every candidate cell belongs to one of the original
        # profiles and that the transcribed line is independent of the panel.
        readings = {}
        for profile in (*profiles,bearings.mixed):
            cells = bearings.decode_cells(ink[:,:width],profile)
            if cells and all(advance == 12 for _,_,advance in cells):
                word = "".join(c for c,_,_ in cells)
                if has_japanese_letters(word):
                    readings[word] = cells
        if len(readings) != 1:
            continue
        cells = next(iter(readings.values()))
        reg = _sample_styles((x,y,x+width,1,[cells],ink[:,:width],base,shade,"anchored"),
                             a,palette,tables)
        limits = [x,y,frame,y+16]
        reg.update(kind="fixed",placement={"align":"left","bounds":limits[:]},limits=limits)
        result.append(reg)
    return result


def _selected_cells_in_complete_frames(a, palette, tables, bearings, regions):
    # Recover native labels in a complete two-rail cursor, including fields
    # beside values on the same row. No font or background approximation.
    height, width = a.shape
    if min(a.shape) < 16:
        return []
    phases = {(p["y"]-p.get("clip_top",0)) % 16 for p in regions
              if 14 <= p["height"] <= 16 and p.get("kind") == "fixed"}
    # A standalone 16px cursor itself fixes the phase without neighbours.
    if height == 16 and not regions:
        phases.add(0)
    if not phases:
        return []
    result = []
    for y in range(height-15):
        if y % 16 not in phases:
            continue
        top, bottom = a[y], a[y+15]
        if np.count_nonzero(top == bottom) < 24:
            continue
        edges = np.flatnonzero(top[1:] != top[:-1]) + 1
        for l, b in zip(np.r_[0,edges], np.r_[edges,width]):
            if b-l < 24 or not np.array_equal(top[l:b], bottom[l:b]):
                continue
            frame = a[y:y+16, l:b]
            outer, inner = frame[0,0], frame[1,1]
            if (outer == inner or not np.all(frame[:,[0,-1]] == outer)
                    or not np.all(frame[[1,-2],1:-1] == inner)
                    or not np.all(frame[1:-1,[1,-2]] == inner)
                    or not np.array_equal(frame[:,2], frame[:,-3])):
                continue
            base, body = frame[:,2:3], frame[:,2:-2]
            fg = body != base
            if not fg.any():
                continue
            parts = np.flatnonzero(fg.any(0))
            groups = np.split(parts, np.flatnonzero(np.diff(parts)>8)+1)
            for shade in np.unique(body[fg]):
                cast = fg & (body == shade)
                ink = fg & ~cast
                exact = _shift_ink(ink)
                if not np.array_equal(cast, exact & ~ink):
                    continue
                for cluster in groups:
                    left, right = max(0, int(cluster[0])-4), min(body.shape[1], int(cluster[-1])+6)
                    if any(int(other[0]) < right and left <= int(other[-1])
                           for other in groups if other is not cluster):
                        continue
                    match = _spaced_line(ink[:,left:right], bearings.strokes)
                    if not match:
                        continue
                    off, glyphs = match
                    text = "".join(c for c,_,_ in glyphs)
                    start = left+off
                    end = start+max(pos+advance for _,pos,advance in glyphs)
                    if (sum(has_japanese_letters(c) for c in text) < 2
                            or start > int(cluster[0]) or end <= int(cluster[-1])
                            or end > body.shape[1]):
                        continue
                    x, stop = int(l+2+start), int(l+2+end)
                    if (fg[:2,start:end].any() or fg[-2:,start:end].any()
                            or any(q["x"] < stop and x < q["x"]+q["width"]
                                   and q["y"] < y+14 and y+2 < q["y"]+q["height"] for q in (*regions,*result))):
                        continue
                    label = _sample_styles((x,y,stop,1,[glyphs],ink[:,start:end],base,int(shade),"anchored"),
                                           a,palette,tables)
                    limits = [x,y+2,stop,y+14]
                    label.update(y=y+2, height=12, clip_top=2, kind="fixed",
                                 placement={"align":"left","bounds":limits.copy()}, limits=limits)
                    result.append(label)
    return result


def _top_docked_menu_frames(a):
    height, width = a.shape
    top = a[0]
    edges = np.r_[0, np.flatnonzero(top[1:] != top[:-1])+1, width]
    for start, stop in zip(edges[:-1],edges[1:]):
        if stop-start < 28:
            continue
        tint = top[start]
        for cap in range(2,6):
            left, right = int(start-cap), int(stop+cap)
            if left < 0 or right > width:
                continue
            stripe = a[cap:,left]
            breaks = np.flatnonzero(stripe != tint)
            bottom = 2*cap+int(breaks[0] if len(breaks) else len(stripe))
            if not 32 <= bottom <= height:
                continue
            wall = a[cap:bottom-cap,right-1]
            if np.bincount(wall).max() < len(wall)-4:
                continue
            rail = a[bottom-1,start:stop]
            core = a[bottom-cap-1,start:stop]
            if (np.bincount(rail).max() >= stop-start-3
                    and 3*np.count_nonzero(rail != core) >= 2*(stop-start)):
                yield left,right,bottom


def _read_textured_menu_rows(a, palette, tables, bearings, tiles, regions):
    """Recover stock labels only where a known System fill fits independent pixels."""
    if len(regions) < 3 or not tiles:
        return
    frames = tuple(dict.fromkeys(_top_docked_menu_frames(a)))
    if len(frames) < 2 or not any(l == 0 and any(r == ll for ll,_,_ in frames) for l,r,_ in frames):
        return
    for l,r,b in frames:
        if sum(l <= p["x"] < r and p["y"] < b and p["height"] >= 8 for p in regions) < 2:
            continue
        pane = a[8:b-8,l+8:r-8]
        xs = np.arange(8,r-l-8)*32//(r-l)
        ys = np.arange(8,b-8)*32//b
        candidates = {}
        for tile in tiles:
            if not np.any(tile[:,1:] != tile[:,:-1]):
                continue
            for skin in (tile,_rgb565(tile)):
                bg = skin[np.ix_(ys,xs)]
                agrees = (palette[pane] == bg).all(2)
                sample = agrees[16:] if len(ys)>=48 else agrees
                holdout = max(sample[:,-min(8,len(xs)//5):].all(1).mean(), agrees[-8:].mean())
                if holdout >= .99 and sample.mean() >= .75:
                    candidates[bg.tobytes()] = bg, agrees
        if len(candidates) != 1:
            continue
        bg, agrees = next(iter(candidates.values()))
        rgb, inverse = np.unique(bg.reshape(-1,3),axis=0,return_inverse=True)
        ids = inverse.reshape(pane.shape)
        low = np.full(len(rgb),256,np.int16)
        high = np.full(len(rgb),-1,np.int16)
        np.minimum.at(low, ids[agrees], pane[agrees])
        np.maximum.at(high, ids[agrees], pane[agrees])
        proven = low == high
        for y in range(0,len(ys)-15,16):
            obs = pane[y:y+16]
            delta = ~agrees[y:y+16]
            # A rounded cursor may just frame the same System fill. Do
            # not sample or repaint the two horizontal rails at either end.
            rails = obs[[0,1,14,15]]
            inset = (np.all(rails == rails[:,:1])
                     and np.array_equal(rails[:2],rails[:1:-1])
                     and rails[0,0] != rails[1,0] and delta[[0,1,14,15]].mean() > .9)
            clip = 2 if inset else 0
            if clip:
                delta[:clip] = delta[-clip:] = False
            cols = np.flatnonzero(delta.any(0))
            if not len(cols):
                continue
            for group in np.split(cols,np.flatnonzero(np.diff(cols)>7)+1):
                left,right = max(0,int(group[0])-4), min(obs.shape[1],int(group[-1])+5)
                wanted = ids[y:y+16,left:right]
                if not proven[wanted[clip:16-clip]].all():
                    continue
                actual = obs[:,left:right]
                base = low[wanted].astype(np.uint8)
                if clip:
                    base[:clip] = actual[:clip]
                    base[-clip:] = actual[-clip:]
                changed = actual != base
                if changed[0].any() or changed[-1].any():
                    continue
                for shade in (None,*map(int,np.unique(actual[changed]))):
                    ink = changed if shade is None else changed & (actual != shade)
                    if shade is not None:
                        cast = _shift_ink(ink)
                        if not np.array_equal(cast & ~ink, changed & ~ink):
                            continue
                    read = _spaced_line(ink,bearings.strokes)
                    if not read:
                        continue
                    begin, glyphs = read
                    label = "".join(ch for ch,_,_ in glyphs)
                    end = begin+max(x+step for _,x,step in glyphs)
                    if (sum(has_japanese_letters(ch) for ch in label) < 2
                            or end > actual.shape[1] or changed[:,:begin].any() or changed[:,end:].any()):
                        continue
                    x,t = l+8+left+begin,y+8+clip
                    w, h = end-begin,16-2*clip
                    overlaps = [q for q in regions if q["x"] < x+w and x < q["x"]+q["width"]
                                and q["y"] < t+h and t < q["y"]+q["height"]]
                    if any(q["x"] < x or q["x"]+q["width"] > x+w or q["height"] > 16
                           or (prior := COLOR.sub("",q["text"])) not in label or prior == label for q in overlaps):
                        continue
                    item = (0,0,w,1,[glyphs],ink[:,begin:end],base[:,begin:end],shade,"anchored" if shade is not None else None)
                    row = _sample_styles(item,actual[:,begin:end],palette,tables)
                    bounds = [x,t,x+w,t+h]
                    row.update(x=x,y=t,height=h,clip_top=clip,kind="fixed",
                               placement={"align":"left","bounds":bounds.copy()},limits=bounds)
                    regions[:] = [q for q in regions if q not in overlaps]
                    regions.append(row)
                    break


def _recover_periodic_system_fill(a, palette, bearings, tiles, prior):
    """Read standard text only over a pixel-verified, repeated System tile."""
    h, w = a.shape
    if not prior or not tiles or not (96 <= min(h, w) <= max(h, w) <= 768):
        return prior
    if not any(r.get("kind") == "fixed" and r.get("clip_top") for r in prior):
        return prior
    pane = a[8:-8, 8:-8]
    xs, ys = np.arange(8, w - 8) % 32, np.arange(8, h - 8) % 32
    candidates = {}
    actual = palette[pane]
    for tile in tiles:
        if not np.any(tile[:, 1:] != tile[:, :-1]):
            continue
        rgb = tile[ys[:, None], xs]
        visible = (actual == rgb).all(2)
        if visible.mean() < .7 or not visible.all(1).any():
            continue
        colors, inverse = np.unique(rgb.reshape(-1, 3), axis=0, return_inverse=True)
        ids = inverse.reshape(pane.shape)
        low = np.full(len(colors), 256, np.int16)
        high = np.full(len(colors), -1, np.int16)
        np.minimum.at(low, ids[visible], pane[visible])
        np.maximum.at(high, ids[visible], pane[visible])
        if not (low == high).all():
            continue
        base = low[ids].astype(np.uint8)
        changed = pane != base
        pens = np.unique(pane[changed])
        if len(pens) != 2:
            continue
        for pen, shade in (pens, pens[::-1]):
            ink = changed & (pane == pen)
            cast = _cast_shadow(ink)
            if np.array_equal(cast, changed & ~ink):
                candidates[(base.tobytes(), int(pen), int(shade))] = base, ink, cast, int(shade)
    if len(candidates) != 1:
        return prior
    base, ink, cast, shade = next(iter(candidates.values()))
    added, replaced = [], set()
    for y in range(0, len(base) - 15, 16):
        body, shadow = ink[y:y + 16], cast[y:y + 16]
        if shadow[0].any() or body[-1].any():
            continue
        parse = _spaced_line(body, bearings.strokes)
        if not parse:
            continue
        start, seq = parse
        if sum(has_japanese_letters(ch) for ch, _, _ in seq) < 2:
            continue
        used = np.flatnonzero((body | shadow).any(0))
        left = min(start, int(used[0]))
        right = min(base.shape[1], max(int(used[-1]) + 1, start + max(x + step for _, x, step in seq)))
        bounds = [left + 8, y + 8, right + 8, y + 24]
        x, t, R, B = bounds
        overlaps = [q for q in prior if q["x"] < R and q["x"] + q["width"] > x
                    and q["y"] < B and q["y"] + q["height"] > t]
        if any(q["x"] < x or q["x"] + q["width"] > R or q["y"] < t
               or q["y"] + q["height"] > B or q.get("frame") for q in overlaps):
            continue
        cuts = [0, *[start + x - left for _, x, _ in seq[1:]], right - left]
        if min(np.diff(cuts)) <= 0:
            continue
        glyphs = [(ch, x, r - x) for (ch, _, _), x, r in zip(seq, cuts, cuts[1:])]
        reg = _small_bitmap_region(a, palette, (), _sample_styles, x, t, R-x, B-t,
                                   body[:, left:right], base[y:y+16,left:right], glyphs,
                                   shade, 12, bounds, "left", shadow[:, left:right])
        if len(reg["styles"]) != 1:
            continue
        reg.pop("font_size", None)
        reg["source_default_style"] = next(iter(reg["styles"]))
        added.append(reg)
        replaced.update(map(id, overlaps))
    return [q for q in prior if id(q) not in replaced] + added if len(added) >= 3 and replaced else prior


def _complete_grid_cast_caption(a,palette,bearings,prior,trans=None):
    """Read a stock caption once every backing phase and cast pixel is exact."""
    h,w=a.shape
    if not (24<=h<=48 and 112<=w<=400 and 1<=len(prior)<=4
            and all(r.get("kind")=="fixed" and r.get("uncertain") for r in prior)):
        return None
    if trans is not None and (not isinstance(trans,int) or np.any(a==trans)):
        return None
    results={}
    for cut in (3,4,5):
        pane=a[cut:-cut,cut:-cut]
        counts=np.bincount(pane.ravel(),minlength=len(palette))
        vals=np.flatnonzero(counts)
        if len(vals)!=4:
            continue
        pen=[int(c) for c in vals if palette[c].min()>=224 and counts[c]>=32]
        if len(pen)!=1:continue
        pen=pen[0]
        ink=pane==pen
        cast = _cast_shadow(ink)
        if not cast.any() or not ink.any():continue
        shades=np.unique(pane[cast])
        if len(shades)!=1:continue
        shade=int(shades[0])
        if shade==pen or not np.array_equal(pane==shade,cast) or palette[shade].max()>96:
            continue
        occupied=ink|cast
        if occupied[:,[0,-1]].any() or occupied[[0,-1]].any():
            continue
        fill=_witnessed_repeat(pane,occupied)
        if fill is None or len(np.unique(fill))!=2:
            continue
        ys,xs=np.nonzero(occupied)
        first,last=int(ys.min()),int(ys.max())+1
        if not 10<=last-first<=15 or xs.max()-xs.min()<40:
            continue
        for y in range(max(0,last-16),min(first,len(pane)-16)+1):
            r=_spaced_line(ink[y:y+16],bearings.strokes)
            if not r:continue
            x,line=r
            end=max(int(xs.max())+1,x+max(l+advance for _,l,advance in line))
            if (x>int(xs.min()) or end>pane.shape[1] or x>44
                    or sum(has_japanese_letters(c) for c,_,_ in line)<4):
                continue
            l0,t0=cut+x,cut+y
            if any(p["x"]<l0-2 or p["x"]+p["width"]>cut+end+1
                   or p["y"]<t0-2 or p["y"]+p["height"]>t0+18 for p in prior):
                continue
            if any(5*p["width"]>=4*(end-x) for p in prior):
                continue
            crop=np.s_[y:y+16,x:end]
            bounds=[l0,t0,w-cut,t0+16]
            reg=_small_bitmap_region(a,palette,(),_sample_styles,l0,t0,end-x,16,
                                      ink[crop],fill[crop],line,shade,12,bounds,"left",cast[crop])
            reg.pop("font_size",None)
            if len(reg["styles"])!=1:continue
            reg["source_default_style"]=next(iter(reg["styles"]))
            if pen == 0:
                reg["source_zero_cast_ink"] = True
            results[(l0,t0,end-x,reg["text"])]=reg
    return next(iter(results.values())) if len(results)==1 else None


def _complete_short_tiled_frame(a, palette, tables, bearings, prior):
    """Read native text over a completely witnessed, narrowly framed tile."""
    h, w = a.shape
    if not (h == 32 and 32 <= w <= 320 and len(prior) <= 3):
        return None
    if any(not r.get("uncertain") or r.get("kind") != "fixed" or r.get("frame")
           or r.get("spills") or not r.get("ink")
           for r in prior):
        return None
    # Require three complete matching rails, leaving corners untouched.
    # With no earlier text anchor, distinguish all three rim layers as well.
    rim = 3
    colors = a[:rim,rim]
    if not prior and len(set(colors)) != rim:
        return None
    for i,color in enumerate(colors):
        if any(not np.all(edge == color) for edge in
               (a[i,rim:-rim], a[h-1-i,rim:-rim], a[rim:-rim,i], a[rim:-rim,w-1-i])):
            return None
    pane = a[rim:-rim, rim:-rim]
    colors, amount = np.unique(pane, return_counts=True)
    if len(colors) != 3:
        return None
    pen = colors[amount.argmin()]
    bases = colors[colors != pen]
    shades = palette.astype(np.int16)
    if min(np.max(np.abs(shades[pen]-shades[c])) for c in bases) < 64:
        return None
    ink = pane == pen
    py, px = np.nonzero(ink)
    if (not 8 <= np.ptp(py) <= 11 or px.min() < 1 or px.max() >= pane.shape[1]-1
            or abs(int(px.min()+px.max()) - (pane.shape[1]-1)) > 12):
        return None
    visible = ~ink
    coords = np.indices(pane.shape)
    backing = None
    for sy in range(2, 7):
        for sx in range(2, 7):
            phase = (coords[0] % sy) * sx + coords[1] % sx
            active = phase[visible]
            if np.any(np.bincount(active, minlength=sx*sy) < 4):
                continue
            lo = np.full(sx*sy, 256, np.int16)
            hi = np.full(sx*sy, -1, np.int16)
            np.minimum.at(lo, active, pane[visible])
            np.maximum.at(hi, active, pane[visible])
            if not np.array_equal(lo, hi):
                continue
            unit = lo.reshape(sy,sx)
            if np.all(unit == unit[:1]) or np.all(unit == unit[:, :1]):
                continue
            candidate = lo[phase]
            if backing is not None and not np.array_equal(backing, candidate):
                return None
            backing = candidate
    if backing is None:
        return None
    candidates = []
    for top in range(max(0, int(py.max())-15), min(int(py.min()),len(pane)-16)+1):
        mask = ink[top:top+16]
        if q := _spaced_line(mask, bearings.strokes):
            candidates.append((top,q))
    if len(candidates) != 1:
        return None
    top, (left,line) = candidates[0]
    width = sum(size for _,_,size in line)
    if not (0 <= left < left+width <= pane.shape[1] and ink[top:top+16,left:left+width].sum() == ink.sum()
            and sum(has_japanese_letters(ch) for ch,_,_ in line) >= (1 if prior else 2)):
        return None
    tx, ty = left+rim, top+rim
    owned = np.zeros_like(a, bool)
    for q in prior:
        x, y, wq, hq = (q[k] for k in ("x","y","width","height"))
        clip = q.get("clip_top", 0)
        if not (tx <= x < x+wq <= tx+width and ty <= y < y+hq <= ty+16 and 0<=clip<=16-hq):
            return None
        raw = _unpack_pixels(q["ink"])
        mask = np.unpackbits(raw,count=16*wq).reshape(16,wq)[clip:clip+hq].astype(bool)
        if np.any(mask & (a[y:y+hq,x:x+wq] != pen)):
            return None
        if q.get("shadow") is not None:
            if not q.get("source_shadow"):
                return None
            raw_cast = _unpack_pixels(q["source_shadow"])
            cast = np.unpackbits(raw_cast,count=16*wq).reshape(16,wq)[clip:clip+hq].astype(bool)
            tile = backing[y-rim:y-rim+hq,x-rim:x-rim+wq]
            if np.any(cast & (a[y:y+hq,x:x+wq] != tile)):
                return None  # A true source shadow is not backing.
        owned[y:y+hq,x:x+wq] |= mask
    if owned.sum() * 5 >= ink.sum() * 4:
        return None
    limit = [tx,ty,tx+width,ty+16]
    result = _small_bitmap_region(
        a,palette,tables,_sample_styles,tx,ty,width,16,ink[top:top+16,left:left+width],
        backing[top:top+16,left:left+width],line,None,12,limit,"left")
    result.pop("font_size")
    return result


def _recover_gradient_columns_on_rails(a, palette, bearings, prior):
    """Read an entire stock-font column only with repeated clean table rails."""
    h, w = a.shape
    if not (80 <= h <= 256 and 128 <= w <= 512):
        return prior
    phases = defaultdict(list)
    min_rail = max(40, w // 5)
    r0, r1, r2, r3 = a[:-3], a[1:-2], a[2:-1], a[3:]
    pattern = (r0 != r1) & (r0 != r2) & (r1 != r2) & (r2 == r3)
    if not pattern[13:].any():
        return prior
    changes = a[:, 1:] != a[:, :-1]
    four_changes = changes[:-3] | changes[1:-2] | changes[2:-1] | changes[3:]
    prefix = np.pad(np.cumsum(four_changes, axis=1, dtype=np.int16), ((0, 0), (1, 0)))
    long_rail = (prefix[:, min_rail-1:] == prefix[:, :w-min_rail+1])
    rows = np.flatnonzero((long_rail & pattern[:, :w-min_rail+1]).any(1))
    for y in rows[rows >= 13].tolist():
        slab = a[y:y + 4]
        edges = np.flatnonzero(np.r_[True, four_changes[y], True])
        bands = set()
        for left, right in zip(edges, edges[1:]):
            if right - left < min_rail:
                continue
            rail, shade, paper, next_paper = map(int, slab[:, left])
            if paper == next_paper and len({rail, shade, paper}) == 3:
                bands.add((rail, shade, paper))
        for band in bands:
            for pitch in (15, 16):
                phases[(pitch, (y - 13) % pitch, *band)].append(y - 13)
    groups = [(len(tops), key, tops) for key, tops in phases.items() if len(tops) >= 5]
    if not groups:
        return prior
    groups.sort(reverse=True)
    n, (pitch, _, rail, shade, paper), tops = groups[0]
    if (len(groups) > 1 and n == groups[1][0]) or not np.any(np.diff(tops) == pitch):
        return prior
    base = np.full((pitch, 1), paper, np.uint8)
    base[13, 0], base[14, 0] = rail, shade
    fields = []
    for top in tops:
        raw = a[top:top + pitch]
        if len(raw) != pitch:
            continue
        ink = (raw != base) & (raw != shade)
        cast = _cast_shadow(ink)
        cast[13:15] = False  # The original rail eclipses the shadow.
        fields.append((top, raw, ink, cast))
    if len(fields) < 5:
        return prior
    busy = np.logical_or.reduce([ink.any(0) for _, _, ink, _ in fields])
    gaps = _ink_runs(~busy)
    def candidate(left, right):
        rows = []
        for y, raw, full_ink, full_cast in fields:
            if not np.array_equal(raw[:, right:right+1], base):
                continue
            field = raw[:, left:right]
            ink, cast = full_ink[:, left:right], full_cast[:, left:right]
            if (ink[13:15].any() or not np.array_equal(cast, (field == shade) & (field != base))
                    or any(len(np.unique(values[mask])) > 1 for values, mask in zip(field, ink))
                    or len(np.unique(field[ink])) < 3):
                continue
            read = _spaced_line(np.pad(ink, ((0, 16 - pitch), (0, 0))), bearings.strokes)
            if not read or read[0] != 0:
                continue
            _, letters = read
            if len(letters) < 3 or sum(has_japanese_letters(ch) for ch, _, _ in letters) < 2:
                continue
            occupied = np.flatnonzero((ink | cast).any(0))
            width = min(right-left, max(int(occupied[-1])+1, max(x+s for _, x, s in letters)))
            edge = left + width
            overlaps = [p for p in prior if p["x"] < edge and left < p["x"] + p["width"]
                        and p["y"] < y + pitch and y < p["y"] + p["height"]]
            stable = [p for p in overlaps if p.get("frame") or p.get("paired_slot_closer")
                      or has_japanese_letters(COLOR.sub("", p["text"]))]
            if any(p["x"] < left or p["x"] + p["width"] > edge or p["y"] < y
                   or p["y"] + p["height"] > y + pitch or p.get("frame") for p in stable):
                continue
            cuts = [0, *[x for _, x, _ in letters[1:]], width]
            if min(np.diff(cuts)) <= 0:
                continue
            cells = [(ch, x, r-x) for (ch, _, _), x, r in zip(letters, cuts, cuts[1:])]
            box = [left, y, edge, y + pitch]
            rows.append((box, ink[:, :width], cast[:, :width], cells, overlaps))
        return rows

    # Start of the column precedes a long physical gutter. Maximal coverage
    # alone is unsafe: a substring may match on more rows than the real column.
    for _, first in gaps:
        left = int(first)
        proposals = []
        for a0, a1 in gaps:
            if a1 - a0 < 3:
                continue
            right = min(int(a0) + 2, int(a1) - 1)
            if not 36 <= right - left <= 300:
                continue
            rows = candidate(left, right)
            if 4 * len(rows) >= 3 * len(fields):
                proposals.append((sum(len(cells) for _, _, _, cells, _ in rows), right, rows))
        if proposals:
            _, _, selected = max(proposals, key=lambda p: p[:2])
            rows, removed = [], set()
            for box, ink, cast, cells, overlaps in selected:
                x, y, edge, _ = box
                width = edge - x
                row = _small_bitmap_region(a, palette, (), _sample_styles, x, y, width, pitch,
                                           ink, np.broadcast_to(base, (pitch, width)), cells,
                                           shade, 12, box, "left", cast)
                row.pop("font_size", None)
                row.pop("shadow_palette", None)
                if len(row["styles"]) != 1:
                    continue
                row["source_default_style"] = next(iter(row["styles"]))
                row["preserved_pixels"] = [[x, t] for t in (13, 14) for x in range(width)]
                rows.append(row)
                removed.update(map(id, overlaps))
            if 4 * len(rows) >= 3 * len(fields):
                return [p for p in prior if id(p) not in removed] + rows
    return prior


def _complete_periodic_label(a, palette, tables, profiles, bearings, prior):
    """Read centered native labels once every occluded fill pixel has a repeat witness."""
    h,w = a.shape
    if not (23 <= h <= 52 and 80 <= w <= 384 and prior and len(prior)<=3
            and all(r.get("kind")=="fixed" for r in prior)):
        return None
    colors=np.unique(a)
    dark=[int(i) for i in colors if int(palette[i].max()) <= 55]
    if len(dark)!=1 or not 6<=len(colors)<=48:
        return None
    pen=dark[0]
    ink=a==pen
    yy,xx=np.where(ink)
    if not len(xx):
        return None
    top,bottom,left,end=int(yy.min()),int(yy.max())+1,int(xx.min()),int(xx.max())+1
    if (not 9<=bottom-top<=12 or top<5 or h-bottom<5 or end-left<40 or
            abs(left + end - w)>12 or any(r["y"]>bottom or r["y"]+r["height"]<top or r["x"] < left-4
                   or r["x"] + r["width"] > end+4 for r in prior)
            or any(5*r["width"] >= 4*(end-left) for r in prior)):
        return None
    for cut in range(min(9,left-1,w-end-1)+1):
        stop=w-cut
        zone=a[cut:h-cut,cut:stop]
        seen=~ink[cut:h-cut,cut:stop]
        if min(zone.shape)<3 or top-cut<2 or h-cut-bottom<2:
            continue
        bare=seen.all(1)
        if (bare.sum()<4 or int(palette[zone[seen]].min())-int(palette[pen].max())<100):
            continue
        for pitch in range(6,min(64,zone.shape[1]//3)+1):
            if not np.array_equal(zone[bare,:-pitch],zone[bare,pitch:]):
                continue
            template=np.empty((len(zone),pitch),a.dtype)
            for x in range(pitch):
                cells=zone[:,x::pitch]
                exposed=seen[:,x::pitch]
                if not exposed.any(1).all():
                    break
                evidence=cells[np.arange(len(zone)),exposed.argmax(1)]
                if np.any((cells!=evidence[:,None])&exposed):
                    break
                template[:,x]=evidence
            else:
                if np.unique(template).size < 6:
                    continue
                row_ink=ink[top:bottom]
                matches={}
                for x in range(max(cut,left-3),left+1):
                    for pad in range(17-len(row_ink)):
                        mask=np.pad(row_ink[:,x:end],((pad,16-len(row_ink)-pad),(0,0)))
                        for ext in range(5):
                            trial=np.pad(mask,((0,0),(0,ext)))
                            choices=[bearings.decode_cells(trial,p) for p in profiles]
                            tracked=bearings._decode_tracked(trial,"strokes")
                            if tracked and tracked[0]==0:
                                choices.append(tracked[1])
                            for seq in choices:
                                if seq and all(0<=d<end-x for _,d,_ in seq):
                                    text="".join(c for c,_,_ in seq).strip()
                                    if sum(has_japanese_letters(c) for c in text)>=4:
                                        matches[text]=(x,seq)
                if len(matches)!=1 or top+12>h-cut:
                    return None
                x,seq=next(iter(matches.values()))
                base=template[top-cut:top+12-cut][:,(np.arange(x,end)-cut)%pitch]
                bounds=[cut,top,stop,top+12]
                row=_small_bitmap_region(a,palette,tables,_sample_styles,x,top,end-x,12,
                        ink[top:top+12,x:end],base,list(seq),None,12,bounds,"center")
                row.pop("font_size",None)
                if row["atlas"] is None and len(row["styles"])==1:
                    row["source_default_style"]=next(iter(row["styles"]))
                return row
    return None


def _selected_flat_menu_band(a, palette, tables, bearings, regions):
    """Read a selected row when two exact peers establish its menu grid."""
    if len(regions) < 2:
        return []
    h, w = a.shape
    candidates = [row for row in regions
                  if row["height"] == 16 and row.get("shadow") is None and not row.get("frame")
                  and row.get("placement", {}).get("align") == "center"
                  and not row.get("uncertain") and len(row.get("advances", ())) == 1]
    result = []
    for first in candidates:
        y = first["y"] - 16
        center = first["x"] + first["width"] // 2
        if not (0 <= y <= h-48 and 24 <= center < w-24):
            continue
        peers = [r for r in candidates if r["y"] == y+32
                 and abs(r["x"] + r["width"]//2 - center) <= 2]
        if len(peers) != 1:
            continue
        left = min(first["x"], peers[0]["x"])
        right = max(r["x"] + r["width"] for r in (first, *peers))
        for l, edge in ((l, 2*center-l+d)
                        for l in range(max(1, left-10), left+2) for d in (-1, 0, 1, 2)):
            if not right-1 <= edge < w or any(
                q["y"] < y+16 and y < q["y"] + q["height"]
                and q["x"] < edge and l < q["x"] + q["width"] for q in (*regions, *result)
            ):
                continue
            view = a[y:y+48, l:edge]
            base = view[:, 0]
            plain = base[-1]
            shades = set(base[:16].tolist()) - {int(plain)}
            if (len(shades) != 1 or not (view[:, -1] == base).all()
                    or not (base[16:] == plain).all() or palette[plain].min() < 210
                    or not (a[y:y+16, [l-1, edge]] == plain).all()):
                continue
            shade = shades.pop()
            if palette[shade].min() < 100 or int(palette[plain].min())-int(palette[shade].max()) < 10:
                continue
            ink = view != base[:, None]
            selected = base[:16] == shade
            pens = np.unique(view[ink])
            if (not 6 <= selected.sum() <= 14 or len(pens) != 1 or palette[pens[0]].max() > 75
                    or not ink[16:32].any() or not ink[32:].any()
                    or ink[:16][selected].sum()*2 <= ink[:16].sum()):
                continue
            found = _spaced_line(ink[:16], bearings.strokes)
            if not found:
                continue
            offset, letters = found
            width = sum(g[2] for g in letters)
            if (abs(2*offset+width-(edge-l)) > 6
                    or sum(has_japanese_letters(c) for c, _, _ in letters) < 2
                    or ink[:16, :offset].any() or ink[:16, offset+width:].any()):
                continue
            x = l+offset
            r = _sample_styles((x,y,x+width,1,[letters],ink[:16,offset:offset+width],
                                base[:16,None],None,"anchored"),a,palette,tables)
            bounds = [l+1,y,edge-1,y+16]
            r.update(kind="fixed", placement={"align": "center", "bounds": bounds}, limits=bounds.copy())
            result.append(r)
            break
    return result


def _bottom_matte_controls(a, palette, tables, bearings, prior):
    """Read exact independent cells in three paced rows on a witnessed solid footer."""
    h,w = a.shape
    if not (h >= 160 and 160 <= w <= 384 and prior):
        return []
    bg = a[-1,0]
    if not np.all(a[-2:] == bg):
        return []
    colors = np.unique(a[-72:])
    if not 2 <= len(colors) <= 10:
        return []
    successes = []
    for c in colors:
        if c == bg or np.max(np.abs(palette[c].astype(np.int16)-palette[bg])) < 96:
            continue
        others = (a != bg) & (a != c)
        ys = np.flatnonzero(others.any(1))
        if not len(ys):
            continue
        top = int(ys[-1])+1
        if not 36 <= h-top <= 72:
            continue
        ink = a[top:] == c
        y = np.flatnonzero(ink.any(1))
        if not len(y) or y[0] < 3:
            continue
        bands = np.split(y,np.flatnonzero(np.diff(y)>1)+1)
        if len(bands)<3:
            continue
        stops = [int(b[0]) for b in bands[:3]]
        pitch = stops[1]-stops[0]
        if not 10<=pitch<=14 or stops[2]-stops[1]!=pitch or len(bands[0])!=len(bands[1]) or not 8<=len(bands[0])<pitch:
            continue
        native_bands = [ink[s:s+pitch-1] for s in stops]
        if any(len(s)!=pitch-1 for s in native_bands):
            continue
        # A tiny horizontal leader repeated at the same position belongs
        # to the layout; do not absorb it into a wider key caption.
        reference = np.flatnonzero(native_bands[0].any(0))
        leaders = []
        for group in np.split(reference,np.flatnonzero(np.diff(reference)>12)+1):
            lo,hi = int(group[0]),int(group[-1]+1)
            chunk = native_bands[0][:,lo:hi]
            if (hi-lo <= 12 and chunk.any(1).sum() <= 3
                    and all(np.array_equal(chunk,q[:,lo:hi]) for q in native_bands[1:])):
                leaders.append((lo,hi))
        rows, seen = [], []
        for start in stops:
            if start+pitch>len(ink):
                break
            band = ink[start:start+pitch-1].copy()
            for lo,hi in leaders:
                band[:,lo:hi] = False
            xx = np.flatnonzero(band.any(0))
            groups = np.split(xx,np.flatnonzero(np.diff(xx)>12)+1)
            if len(groups)<2:
                break
            seen.append([int(x[0]) for x in groups if x.size])
            vals=[]
            for group in groups:
                l,rr=int(group[0]),int(group[-1]+1)
                if rr-l < 8:
                    continue
                sample=band[:,l:rr]
                matches=[]
                for n in range(17-len(band)):
                    if v:=_spaced_line(np.pad(sample,((n,16-len(band)-n),(0,0))),bearings.strokes):
                        letters=v[1]; text="".join(ch for ch,_,_ in letters)
                        if len(letters)>=2 and has_japanese_letters(text) and v[0]==0 and sum(size for _,_,size in letters)==rr-l:
                            matches.append((n,letters))
                if len(matches)!=1:
                    continue
                y0 = top+start-1
                matte=a[y0:y0+pitch,l:rr]
                raw=matte==c
                if raw.sum()!=sample.sum() or np.any(matte[(~raw)]!=bg):
                    continue
                letters = list(matches[0][1])
                ch, pos, advance = letters[-1]
                for pad in range(1, min(3,max(0,12-advance),w-rr) + 1):
                    if not np.all(a[y0:y0+pitch,rr:rr+pad] == bg):
                        break
                    letters[-1]=(ch,pos,advance+pad)
                added=letters[-1][2]-advance
                if added:
                    raw=np.pad(raw,((0,0),(0,added)))
                rr+=added
                box=[l,y0,rr,y0+pitch]
                row=_small_bitmap_region(a,palette,tables,_sample_styles,l,y0,rr-l,pitch,raw,bg,
                                         letters,None,12,box,"left")
                row.pop('font_size')
                key="#"+bytes(palette[c]).hex().upper()
                row["styles"]={key:(bytes(palette[c])*256).hex()}
                row["source_default_style"]=key
                vals.append(row)
            rows.append(vals)
        if len(rows)!=3 or len(rows[0])<2 or len(rows[1])<2:
            continue
        old=[]
        for q in prior:
            pix_x,pix_y,wq,hq=(q[k] for k in ("x","y","width","height"))
            if pix_y+hq<=top:
                continue
            if not q.get("uncertain") or not q.get("ink") or q.get("kind")!="fixed" or q.get("shadow") is not None:
                break
            clip=q.get("clip_top",0)
            if not 0 <= clip <= 16-hq:
                break
            raw=_unpack_pixels(q["ink"])
            mask=np.unpackbits(raw,count=16*wq).reshape(16,wq)[clip:clip+hq]
            yy,xx=np.nonzero(mask)
            if not len(yy):
                break
            before=COLOR.sub("",q["text"]); oy=yy+pix_y;ox=xx+pix_x
            if np.any(a[oy,ox]!=c) or not any(
                ((abs(pix_x-r["x"])<=2 and COLOR.sub("",r["text"]).startswith(before))
                 or (abs(pix_x+wq-r["x"]-r["width"])<=3 and COLOR.sub("",r["text"]).endswith(before)))
                and r["x"]<=ox.min() and ox.max()<r["x"]+r["width"]
                and r["y"]<=oy.min() and oy.max()<r["y"]+r["height"]
                for band in rows for r in band):
                break
            old.append(q)
        else:
            if old and any(abs(l-u)<=2 for l in seen[0] for u in seen[1]):
                successes.append([q for q in prior if q not in old]+[q for band in rows for q in band])
    return successes[0] if len(successes)==1 else []
