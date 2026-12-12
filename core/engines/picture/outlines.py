"""Verify outlined and inline glyphs against exposed background pixels."""

import zlib
from collections import defaultdict
from functools import lru_cache

import numpy as np

from core.engines.rm_small_text import _region as _small_bitmap_region
from core.engines.rm_small_text import cardinal_outline
from core.utils.text_processing import has_japanese_letters

from .bitmap import (
    _DIAGONAL_CAST_OFFSETS,
    _MS_MINCHO,
    _MS_UI_GOTHIC,
    COLOR,
    _cast_shadow,
    _first_bearings,
    _ink_runs,
    _pack_mask,
    _pack_pixels,
    _sample_styles,
    _shift_ink,
    _spaced_line,
    _unpack_mask,
    _unpack_pixels,
    glyphs,
)


def _short_pitched_outline_caption(a, palette, tables, bearings, regions):
    """Own an outline only when it stays inside the proved one-pixel halo."""
    height,width = a.shape
    if not 32 <= height <= 240 or not regions:
        return
    for seed in regions[:]:
        if (not seed.get("uncertain") or seed.get("kind") != "fixed"
                or seed.get("shadow") is None or seed.get("clip_top") != 2
                or not 8 <= seed["height"] <= 12 or not width//2 <= seed["x"]
                or len(seed.get("advances",())) != 1 or not seed.get("ink_palette")):
            continue
        pen_set = set(zlib.decompress(bytes.fromhex(seed["ink_palette"])))
        if len(pen_set) != 1:
            continue
        pen, shade = next(iter(pen_set)), int(seed["shadow"])
        if pen == shade or palette[pen].min() < 220 or palette[shade].max() > 72:
            continue
        # A picture can occupy the other half. The adjoining strip itself
        # must be three-colour, isolated and predominantly clear background.
        anchor = seed["x"]
        col = a[:,anchor]
        bg = int(np.bincount(col).argmax())
        if bg in (pen,shade) or 3*np.count_nonzero(col == bg) < 2*height:
            continue
        other = ~np.isin(a,(pen,shade,bg))
        bad = np.flatnonzero(other.any(0))
        left = int(bad[-1]+1) if len(bad) else 0
        if not width//3 <= left <= anchor-2 or width-left < 32:
            continue
        strip = a[:,left:]
        white = strip == pen
        on = np.flatnonzero(white.any(1))
        if not len(on):
            continue
        bands = np.split(on,np.flatnonzero(np.diff(on)>1)+1)
        if len(bands) != 2 or any(not 8 <= len(band) <= 12 for band in bands):
            continue
        pitch = int(bands[1][0] - bands[0][0])
        lower = seed["y"]-seed["clip_top"]
        top = lower-pitch
        if not 11 <= pitch <= 15 or top < 1 or lower+16 > height:
            continue
        covered = (strip != bg)
        yy, xx = np.nonzero(covered)
        bottom = int(yy[-1]+1)
        if yy[0] <= top or bottom > lower+16 or xx.min() < 2:
            continue
        darkest = strip == shade
        nearest = cardinal_outline(white)
        surround = np.zeros_like(white)
        pad = np.pad(white,1)
        for dx,dy in ((-1,-1),(1,-1),(-1,1),(1,1)):
            surround |= pad[1+dy:1+dy+height,1+dx:1+dx+white.shape[1]]
        if (np.any(nearest & ~darkest) or np.any(darkest & ~(nearest|surround))
                or np.count_nonzero(covered) > strip.size//3):
            continue

        w = width-left
        indices, lines, sources, inks, strokes = [], [], [], [], []
        divider = int(bands[1][0])
        for i, band in enumerate(bands):
            line_top = top+i*pitch
            letter_mask = np.zeros((16,w),bool)
            if not (line_top <= band[0] and band[-1] < line_top+16):
                break
            letter_mask[band-line_top] = white[band]
            if not letter_mask.any():
                break
            answer = _spaced_line(letter_mask,bearings.strokes)
            if not answer:
                break
            start,cells = answer
            text = "".join(c for c,_,_ in cells)
            if (sum(has_japanese_letters(c) for c in text) < 3
                    or (i == 1 and COLOR.sub("",seed["text"]) not in text)):
                break
            ends = [0,*[start+x for _,x,_ in cells[1:]],w]
            if not all(a0 < b0 for a0,b0 in zip(ends,ends[1:])):
                break
            dark = darkest[line_top:line_top+16].copy()
            if i == 0:
                dark[divider-line_top:] = False
            else:
                dark[:divider-line_top] = False
            original = np.full((16,w),bg,np.uint8)
            original[letter_mask] = pen
            original[dark] = shade
            lines.append([(c,l,r-l) for (c,_,_),l,r in zip(cells,ends,ends[1:])])
            sources.append(original)
            inks.append(letter_mask)
            strokes.append(dark)
            indices.append(start)
        if len(lines) != 2:
            continue
        overlap = [q for q in regions if q["x"]+q["width"] > left and q["y"] < bottom
                   and q["y"]+q["height"] > top]
        if len(overlap) != 1 or overlap[0] is not seed:
            continue
        item = (0,0,w,2,lines,np.vstack(inks),np.full((32,1),bg,np.uint8),shade,None)
        field = _sample_styles(item,np.vstack(sources),palette,tables)
        bounds = [left,top,width,bottom]
        field.update(x=left,y=top,height=bottom-top,row_pitch=pitch,kind="fixed",outline=True,
                     source_shadow=_pack_mask(np.vstack(strokes)),
                     limits=bounds,placement={"bounds":bounds.copy(),"align":"left","row_indents":indices})
        regions[regions.index(seed)] = field


def _first_line_with_cast_shadow(a, palette, tables, profiles, bearings, regions):
    """Recover a clipped ink pixel only when its intact cast shadow proves it."""
    found = []
    for row in regions:
        x, bottom, width, height = (row[k] for k in ("x","y","width","height"))
        y, right, shade = bottom-16, x+width, row.get("shadow")
        if (row.get("kind") != "fixed" or height != 16 or len(row["advances"]) != 1
                or shade is None or y < 3 or x < 1 or not 36 <= width <= 308
                or right >= a.shape[1] or row.get("placement", {}).get("align") != "left"):
            continue
        # An actual framed panel and clear matching side columns are needed
        # before assigning pixels above an already recognised paragraph.
        if (not np.all(a[y-1,x:right] == shade)
                or not np.all(a[y-2,x:right] == a[y-2,x]) or a[y-2,x] == shade
                or any(q["x"] < right and x < q["x"]+q["width"]
                       and q["y"] < bottom and y < q["y"]+q["height"]
                       for q in (*regions,*found))):
            continue
        base=a[y:bottom,right:right+1]
        if np.unique(base).size<2 or not np.array_equal(base[:,0],a[y:bottom,x-1]):
            continue
        raw=a[y:bottom,x:right]
        different=raw!=base
        shadow=different & (raw==shade)
        ink=different & ~shadow
        if different[0].any() or different[-1].any() or np.count_nonzero(ink)<15:
            continue
        allowed=_unpack_pixels(row["ink_palette"])
        if not np.isin(raw[ink],allowed).all():
            continue
        def cast(shape):
            shifted = _shift_ink(shape)
            return shifted & ~shape

        orphan=np.argwhere(shadow & ~cast(ink))
        if len(orphan)!=1:
            continue
        iy,ix=orphan[0]-1
        if min(iy,ix)<0 or different[iy,ix]:
            continue
        repaired=ink.copy()
        repaired[iy,ix]=True
        if not np.array_equal(cast(repaired),shadow):
            continue
        end=((int(np.flatnonzero(different.any(0))[-1])+12)//12)*12
        if not 36<=end<=min(width,108):
            continue
        outcomes={}
        for profile in (*profiles,bearings.mixed):
            line=bearings.decode_cells(repaired[:,:end],profile)
            if line and all(advance==12 for _,_,advance in line):
                value="".join(ch for ch,_,_ in line)
                if has_japanese_letters(value):
                    outcomes[value]=line
        if len(outcomes)!=1:
            continue
        line=next(iter(outcomes.values()))
        r=_sample_styles((x,y,x+end,1,[line],ink[:,:end],base,shade,"anchored"),a,palette,tables)
        bounds=[x,y,right,bottom]
        r.update(kind="fixed",placement={"align":"left","bounds":bounds},limits=bounds.copy())
        found.append(r)
    return found


def _complete_rail_gradient_label(a, palette, tables, profiles, bearings, prior):
    """Require a full native label and exact southeast shadow inside intact rails."""
    h,w = a.shape
    if not (14 <= h <= 20 and 30 <= w <= 224 and prior
            and any(r.get("uncertain") for r in prior)):
        return None
    outer, inner = a[1,0],a[1,1]
    if outer == inner or not (np.all(a[1:-1,[0,-1]]==outer)
            and np.all(a[1:-1,[1,-2]]==inner) and np.all(a[[1,-2],1:-1]==inner)):
        return None
    if any(r["x"] < 2 or r["x"] + r["width"] > w-2
           or r["y"] >= h-2 or r["y"] + r["height"] <= 2 for r in prior):
        return None
    body = a[2:-2,2:-2]
    if np.any(body == 0):
        return None
    values, counts = np.unique(body,return_counts=True)
    if not 4 <= len(values) <= 12 or counts.max() * 5 < body.size * 3:
        return None
    bg = int(values[counts.argmax()])
    shades = [int(i) for i in values if i != bg and palette[i].max()<80]
    if len(shades) != 1 or np.any(body == outer) or np.any(body == inner):
        return None
    shade = shades[0]
    ink = (body != bg) & (body != shade)
    shadow = _cast_shadow(ink)
    if (not np.array_equal(shadow,body==shade) or ink[-1].any() or ink[:,-1].any()
            or any(np.unique(row[t]).size>1 for row,t in zip(body,ink))):
        return None
    yy,xx = np.where(ink)
    if not len(xx) or not 8<=np.ptp(yy)+1<=12:
        return None
    first,last=int(xx.min()),int(xx.max())+1
    reads={}
    for left in range(max(0,first-3),first+1):
        for pad in range(17-len(ink)):
            mask=np.pad(ink[:,left:last],((pad,16-len(ink)-pad),(0,0)))
            for ext in range(9):
                view=np.pad(mask,((0,0),(0,ext)))
                options=[bearings.decode_cells(view,p) for p in profiles]
                q=bearings._decode_tracked(view,"strokes")
                if q and q[0]==0:
                    options.append(q[1])
                for seq in options:
                    if not seq or any(not 0<=x<last-left for _,x,_ in seq):
                        continue
                    text="".join(c for c,_,_ in seq).strip()
                    if sum(has_japanese_letters(c) for c in text)>=3:
                        reads[text] = (left,seq)
    if len(reads)!=1:
        return None
    left,seq=next(iter(reads.values()))
    x=left+2
    region=_small_bitmap_region(a,palette,tables,_sample_styles,x,2,w-2-x,h-4,
                ink[:,left:],bg,list(seq),shade,12,[x,2,w-2,h-2],"left",shadow[:,left:])
    region.pop("font_size",None)
    region.pop("shadow_palette",None)
    if len(region["styles"]) == 1 and set(COLOR.findall(region["text"])) == set(region["styles"]):
        region["source_default_style"]=next(iter(region["styles"]))
    return region


def _complete_diagonal_backed_label(a, palette, tables, bearings, prior):
    """Recover one fixed label only from repeatedly observed diagonal backing."""
    h, w = a.shape
    if not (22 <= h <= 48 and 42 <= w <= 240 and len(prior) == 1 and prior[0].get("uncertain")
            and prior[0].get("kind") == "fixed"):
        return None
    pane = a[3:-3, 4:-4]
    colors = np.unique(pane)
    light = palette[colors].astype(np.int16).mean(axis=1)
    if not 7 <= len(colors) <= 24:
        return None
    ordered = np.argsort(light)
    pen, shade = colors[ordered[-1]], colors[ordered[0]]
    if min(light[ordered[-1]] - light[ordered[-2]], light[ordered[1]] - light[ordered[0]]) < 27:
        return None
    ink = pane == pen
    cast = _cast_shadow(ink)
    covered = ink | cast
    if not np.array_equal(pane == shade, cast) or not cast.any() or covered[[0,-1]].any():
        return None
    yy, xx = np.where(ink)
    if not 8 <= np.ptp(yy) + 1 <= 12 or xx.min() < 1 or xx.max() + 2 >= pane.shape[1]:
        return None
    ys, xs = np.indices(pane.shape)
    backgrounds = []
    visible = ~covered
    for slope in (-1, 1):
        lanes = xs + slope * ys + h
        size = w + 2 * h
        lo = np.full(size, 256, dtype=np.int16)
        hi = np.full(size, -1, dtype=np.int16)
        np.minimum.at(lo, lanes[visible], pane[visible])
        np.maximum.at(hi, lanes[visible], pane[visible])
        counts = np.bincount(lanes[visible], minlength=size)
        if np.any(lo[lanes[visible]] != hi[lanes[visible]]) or (counts[lanes[covered]] < 2).any():
            continue
        backgrounds.append(hi[lanes].astype(a.dtype))
    if len(backgrounds) != 1:
        return None
    cy, cx = np.where(covered)
    x0, x1 = int(cx.min()), int(cx.max()) + 1
    old = prior[0]
    fragment = COLOR.sub("", old["text"]).strip()
    if not fragment:
        return None
    matches = []
    for top in range(max(0, int(yy.max()) - 14), min(int(yy.min()), len(ink) - 16)+1):
        result = _spaced_line(ink[top:top+16], bearings.strokes)
        if not result:
            continue
        left, line = result
        right = left + sum(advance for _, _, advance in line)
        text = "".join(c for c, _, _ in line)
        if sum(has_japanese_letters(c) for c in text) < 3 or not left <= x0 < x1 <= right <= pane.shape[1]:
            continue
        if not (left+4 <= old["x"] and old["x"]+old["width"] <= right+4
                and top <= cy.min() and cy.max() < top + 16
                and top+3 <= old["y"] and old["y"]+old["height"] <= top+19
                and fragment in text):
            continue
        bounds = [left+4, top+3, right+4, top+19]
        sel = np.s_[top:top+16, left:right]
        reg = _small_bitmap_region(a,palette,tables,_sample_styles,bounds[0],bounds[1],right-left,16,
                                    ink[sel],backgrounds[0][sel],line,int(shade),12,bounds,"left",cast[sel])
        if len(reg["styles"]) == 1 and set(COLOR.findall(reg["text"])) == set(reg["styles"]):
            reg["source_default_style"] = next(iter(reg["styles"]))
        reg.pop("font_size",None)
        reg.pop("shadow_palette",None)
        matches.append(reg)
    if len(matches) == 1:
        return matches[0]


def _restore_rail_cardinal_headers(a, palette, bearings, prior, transparency):
    """Widen a clipped title only on independently witnessed horizontal rails."""
    h,w=a.shape
    if not isinstance(transparency,int) or not 48<=h<=320 or not 64<=w<=400:
        return prior
    pending=[]
    for p in prior:
        if not (p.get("uncertain") and p.get("kind")=="fixed" and p.get("clip_top")
                and 10 <= p["width"] <= 54 and 8 <= p["height"] <= 13):
            continue
        x,py,r,b=p["x"],p["y"],p["x"]+p["width"],p["y"]+p["height"]
        shade=p.get("shadow")
        if shade in (None,0,transparency) or palette[shade].max()>88:
            continue
        for pad in (16,24,32):
            lo,hi=x-pad,r+pad
            if lo<0 or hi>w:
                continue
            for y in range(max(0,py-6), min(py-1,h-16)+1):
                if b>y+16:
                    continue
                pane=a[y:y+16,lo:hi]
                stripe=pane[:,:1]
                if (not np.all(pane[:,:3]==stripe) or not np.all(pane[:,-3:]==stripe)
                        or transparency not in stripe or not 2<=len(np.unique(stripe))<=4):
                    continue
                diff=pane!=stripe
                shadow=diff&(pane==shade)
                ink=diff&~shadow
                paint=np.unique(pane[ink])
                if (len(paint)!=1 or paint[0] in (0,transparency) or palette[paint[0]].min()<225
                        or not shadow.any() or not np.array_equal(shadow,cardinal_outline(ink))
                        or diff[[0,-1]].any()):
                    continue
                q=_spaced_line(ink,bearings.strokes)
                if not q:continue
                start,line=q
                end=int(np.flatnonzero(diff.any(0))[-1])+1
                first=int(np.flatnonzero(diff.any(0))[0])
                if not (first>=1 and first<=start+1 and end<hi-lo):
                    continue
                if (sum(has_japanese_letters(c) for c,_,_ in line)<3
                        or not (lo+first <= x and r <= lo+end+1)):
                    continue
                # The left border of even a perfectly matched glyph may be its cast.
                cuts=[0,*(start+off-first for _,off,_ in line[1:]),end-first]
                if any(l>=rr for l,rr in zip(cuts,cuts[1:])):
                    continue
                if any(other is not p and other["x"]<lo+end and other["x"]+other["width"]>lo+first
                        and other["y"]<y+16 and other["y"]+other["height"]>y for other in prior):
                    continue
                letters=[(c,l,rr-l) for (c,_,_),l,rr in zip(line,cuts,cuts[1:])]
                sl=np.s_[:,first:end]
                bounds = [lo + first, y, lo + end, y + 16]
                middle = (bounds[0] + bounds[2]) // 2
                row_fill = a[y] == stripe[0, 0]
                left = np.flatnonzero(~row_fill[:middle])
                right = np.flatnonzero(~row_fill[middle:])
                align = "left"
                if len(left) and len(right):
                    rail_left, rail_right = int(left[-1]) + 1, middle + int(right[0])
                    if (rail_left <= bounds[0] - 6 and bounds[2] + 6 <= rail_right
                            and abs(rail_left + rail_right - bounds[0] - bounds[2]) <= 4):
                        align = "center"
                row = _small_bitmap_region(a, palette, (), _sample_styles,
                    lo + first, y, end - first, 16, ink[sl],
                    np.broadcast_to(stripe, pane.shape)[sl], letters, int(shade), 12,
                    bounds, align, shadow[sl])
                row.pop("font_size",None)
                row.pop("shadow_palette",None)
                if len(row["styles"])!=1:continue
                row["source_default_style"]=next(iter(row["styles"]))
                row["outline"]=True
                pending.append((p,row))
    if not pending:return prior
    out=list(prior)
    for p in prior:
        found={(r["x"],r["y"],r["width"],r["text"]):r for q,r in pending if q is p}
        if len(found)==1:
            out[out.index(p)]=next(iter(found.values()))
    return out


def _exact_double_rim_strip(pixels, palette, tables, bearings):
    """Read one source line only within two closed rails and a solid interior."""
    h, w = pixels.shape
    if h != 16 or not 24 <= w <= 320:
        return None
    outer, rim, back = pixels[0,0], pixels[1,1], pixels[2,2]
    if len({outer, rim, back}) != 3:
        return None
    for inset, color in ((0, outer), (1, rim)):
        frame = pixels[inset:h-inset, inset:w-inset]
        if any(not np.all(side == color) for side in (frame[0], frame[-1], frame[:,0], frame[:,-1])):
            return None
    pane = pixels[2:-2, 2:-2]
    ink = pane != back
    pens = np.unique(pane[ink])
    if len(pens) != 1 or pens[0] in (outer, rim):
        return None
    brightness = palette[pens[0]].astype(np.int16) - palette[back]
    if np.max(np.abs(brightness)) < 64 or ink[:,[0,-1]].any():
        return None
    yy, xx = np.nonzero(ink)
    left_gap, right_gap = int(xx.min()), pane.shape[1] - 1 - int(xx.max())
    if np.ptp(yy) < 7 or abs(left_gap - right_gap) > 5:
        return None
    choices = [_spaced_line(np.pad(ink, ((top,4-top),(0,0))), bearings.strokes) for top in range(5)]
    lines = [q for q in choices if q]
    if len(lines) != 1:
        return None
    left, line = lines[0]
    width = sum(advance for _,_,advance in line)
    if not (0 <= left < left+width <= pane.shape[1]
            and ink[:,left:left+width].sum() == ink.sum()
            and has_japanese_letters("".join(ch for ch,_,_ in line))):
        return None
    # A continuous thin stroke can be split into two glyphs without leaving
    # unmatched paint. Neither the characters nor the split are proved.
    for (_,start,advance),(_,nxt,following) in zip(line,line[1:]):
        first = ink[:,left+start:left+start+advance]
        second = ink[:,left+nxt:left+nxt+following]
        if (first[:, -1] & second[:,0]).any() and first.any(1).sum() <= 2 and second.any(1).sum() <= 2:
            return None
    area = ink[:,left:left+width]
    bounds = [2,2,w-2,h-2]
    row = _small_bitmap_region(pixels, palette, tables, _sample_styles,
                               left+2, 2, width, h-4, area, back, line,
                               None, 12, bounds, "center")
    row.pop("font_size")
    return row


@lru_cache(maxsize=4)
def _bold_strokes(profile):
    """Combine each stock glyph with a copy one pixel to its right."""
    strokes = defaultdict(set)
    for width, cells in glyphs(profile).items():
        masks = np.frombuffer(b"".join(cells), np.bool_).reshape(-1, 16, width)
        widened = np.pad(masks, ((0, 0), (0, 0), (0, 1)))
        widened[:, :, 1:] |= masks
        columns = widened.any(axis=1)
        starts = columns.argmax(axis=1)
        ends = width + 1 - columns[:, ::-1].argmax(axis=1)
        packed = np.packbits(widened.transpose(0, 2, 1), axis=2)
        for ch, bits, left, end in zip(cells.values(), packed, starts, ends):
            if ch and ch.strip():
                strokes[bits[left:end].tobytes()].add((ch, int(left), width+1))
    return strokes


def _word_baselines(ink):
    """At a word space, allow one baseline change without dropping a stroke."""
    columns = np.flatnonzero(ink.any(0))
    gaps = columns[1:][np.diff(columns) > 4].tolist()
    for pad in range(17-len(ink)):
        mask = np.pad(ink, ((pad, 16-len(ink)-pad), (0, 0)))
        yield pad, mask
        for split in gaps:
            for dy in (-1, 1):
                if mask[-1 if dy > 0 else 0, split:].any():
                    continue
                shifted = mask.copy()
                shifted[:, split:] = np.roll(mask[:, split:], dy, axis=0)
                yield pad, shifted


def _bold_line(ink, profiles):
    """Require one reading of all strokes, including separately positioned words."""
    w = ink.shape[1]
    readings = {}
    fonts = [_bold_strokes(p) for p in profiles if p in (0, 2, _MS_UI_GOTHIC, _MS_MINCHO)]
    for pad, mask in _word_baselines(ink):
        for strokes in fonts:
            hit = _spaced_line(mask, strokes, compact=True)
            if hit and sum(has_japanese_letters(c) for c, _, _ in hit[1]) >= 2:
                x, line = hit
                readings.setdefault("".join(c for c, _, _ in line), (pad, x, line))
    if len(readings) != 1:
        return
    pad, x, line = next(iter(readings.values()))
    cuts = [0, *(x+dx for _, dx, _ in line[1:]), w]
    if any(l >= r for l, r in zip(cuts, cuts[1:])):
        return
    letters = [(c, l, r-l) for (c, _, _), l, r in zip(line, cuts, cuts[1:])]
    return pad, letters


def _bold_outlined_strip(a, palette, profiles):
    """Require a complete rim and a unique whole-line reading in one face."""
    h, w = a.shape
    bg = int(a[0, 0])
    if not 20 <= w <= 320 or np.any(a[np.ix_([0, h-1], [0, w-1])] != bg):
        return
    # The only colour touching the background must be the outline.
    edge_colors = np.unique(a[cardinal_outline(a == bg)])
    if len(edge_colors) != 1:
        return
    edge = int(edge_colors[0])
    ink = (a != bg) & (a != edge)
    if not ink.any() or ink[[0, -1]].any() or ink[:, [0, -1]].any():
        return
    rim = cardinal_outline(ink)
    if not np.array_equal(rim, a == edge) or any(np.unique(line[mask]).size > 1 for line, mask in zip(a, ink)):
        return
    hit = _bold_line(ink, profiles)
    if not hit:
        return
    pad, letters = hit
    # Sample colours on the logical font baseline to keep the gradient in
    # phase. The original glyphs and border retain their exact pixels.
    padding = ((pad, 16-h-pad), (0, 0))
    data = (0, 0, w, 1, [letters], np.pad(ink, padding), np.full((16, 1), bg, a.dtype), None, None)
    row = _sample_styles(data, np.pad(a, padding, constant_values=bg), palette, ())
    bounds = [0, 0, w, h]
    row.update(kind="fixed", height=h, clip_top=pad, limits=bounds,
               placement={"align": "left", "bounds": bounds.copy()}, outline=True,
               shadow=edge, source_shadow=_pack_mask(np.pad(rim, padding)))
    if len(row["styles"]) == 1:
        row["source_default_style"] = next(iter(row["styles"]))
    return row


def _dark_outlined_strip(a, palette, tables, profiles, bearings):
    """Read the entire original 12px line inside a proved light outline."""
    h, w = a.shape
    if not (11 <= h <= 13 and 18 <= w <= 320):
        return None
    colors = np.unique(a)
    if len(colors) != 3:
        return None
    pen, bg, edge = sorted(map(int, colors), key=lambda k: int(palette[k].sum()))
    if int(palette[edge].min()) - int(palette[pen].max()) < 160:
        return None
    ink = a == pen
    outline = cardinal_outline(ink)
    if not np.array_equal(outline, a == edge):
        return None
    xs = np.flatnonzero(ink.any(0))
    if not len(xs):
        return None
    if bearings is None:
        bearings = _first_bearings(profiles)
    first, end = int(xs[0]), int(xs[-1])+1
    readings = {}
    for x in range(max(0,first-3), first+1):
        width = ((end-x+11)//12)*12
        if not (2 <= width//12 <= 26 and abs(w-x-width) <= 4):
            continue
        visible = min(w-x,width)
        for top in range(17-h):
            padded = np.zeros((16,width), bool)
            padded[top:top+h,:visible] = ink[:,x:x+visible]
            for profile in (*profiles,bearings.mixed):
                line = bearings.decode_cells(padded,profile)
                if not line or any(advance!=12 for _,_,advance in line):
                    continue
                text = "".join(ch for ch,_,_ in line)
                if has_japanese_letters(text):
                    readings[text,x] = line
    if len(readings)!=1:
        return None
    (_, x), line = next(iter(readings.items()))
    cuts = [0, *(x+start for _,start,_ in line[1:]), w]
    if any(r <= l for l,r in zip(cuts,cuts[1:])):
        return None
    # Store physically available columns, not padding potentially supplied
    # by the last glyph's advance. The original can then be redrawn exactly.
    letters = [(ch,l,r-l) for (ch,_,_),l,r in zip(line,cuts,cuts[1:])]
    region = _small_bitmap_region(a, palette, tables, _sample_styles, 0, 0, w, h,
                                  ink, bg, letters, edge, 12, [0,0,w,h], "left", outline)
    region.pop("font_size", None)
    region.pop("shadow_palette", None)
    region["outline"] = True
    return region


def _recover_cast_icon_title(a, palette, tables, bearings, regions):
    """Rejoin a split title while preserving a detached leading graphic."""
    h,w=a.shape
    if not (40<=h<=96 and 80<=w<=384 and len(regions)>=4):
        return regions
    for below in regions:
        y=below["y"]-16
        shade=below.get("shadow")
        if (not 0<=y<=14 or shade is None or palette[shade].max()>80
                or below["height"]!=16 or below.get("kind")!="fixed"
                or not any(r["y"]==y+32 and r.get("shadow")==shade for r in regions)):
            continue
        raw=a[y:y+16]
        bg=raw[0,0]
        if shade==bg or not np.all(raw[:,0]==bg) or not np.all(raw[:,-1]==bg):
            continue
        mask=(raw!=bg)&(raw!=shade)
        cast=np.zeros_like(mask);cast[1:,1:]=mask[:-1,:-1]&~mask[1:,1:]
        if not np.array_equal(cast,raw==shade):
            continue
        cols=np.flatnonzero(mask.any(0))
        runs=np.split(cols,np.flatnonzero(np.diff(cols)>1)+1)
        if len(runs)<2 or not 3<=len(runs[0])<=10:
            continue
        icon_end=int(runs[0][-1])+1
        first=int(runs[1][0])
        x=icon_end+1
        right=int(cols[-1])+2
        if not x<first<=x+5 or right>=w or not np.all(raw[:,x:first]==bg):
            continue
        peers=[r for r in regions if r["y"]<y+16 and r["y"]+r["height"]>y and r["x"]>=x-2]
        if (len(peers)<2 or any(r["x"]+r["width"]>right+1 or r["y"]<y or r["y"]+r["height"]>y+16
                                or r.get("shadow")!=shade or (r["x"]<x and mask[:,r["x"]:x].any()) for r in peers)
                or any(r["x"]<x<r["x"]+r["width"] and r["y"]<y+16 and r["y"]+r["height"]>y and r not in peers for r in regions)):
            continue
        ink=mask[:,x:right]
        hit=_spaced_line(ink,bearings.strokes,compact=True)
        if not hit:
            continue
        start,seq=hit
        if sum(has_japanese_letters(c) for c,_,_ in seq)<4:
            continue
        cuts=[0,*(start+dx for _,dx,_ in seq[1:]),right-x]
        if any(l>=r for l,r in zip(cuts,cuts[1:])):
            continue
        line=[(c,l,r-l) for (c,_,_),l,r in zip(seq,cuts,cuts[1:])]
        src=raw[:,x:right]
        base=np.full((16,1),bg,dtype=a.dtype)
        exact=_sample_styles((0,0,right-x,1,[line],ink,base,shade,"anchored"),src,palette,tables)
        bounds=[x,y,w,y+16]
        exact.update(x=x,y=y,kind="fixed",placement={"align":"left","bounds":bounds},limits=bounds.copy())
        if exact["atlas"] is None and len(exact["styles"]) == 1:
            exact["source_default_style"] = next(iter(exact["styles"]))
        return [r for r in regions if r not in peers]+[exact]
    return regions


def _isolated_outline_label(a, palette, bearings):
    """Read an exact pale label without borrowing pixels from a separate accent field."""
    h, w = a.shape
    if not (18 <= h <= 20 and 48 <= w <= 384):
        return None
    bg = int(a[0, 0])
    if not np.all(a[[0, -1]] == bg):
        return None
    slots = np.unique(a)
    if len(slots) != 4:
        return None
    pens = [int(i) for i in slots if i != bg and palette[i].min() >= 235]
    shades = [int(i) for i in slots if i != bg and palette[i].max() <= 48]
    if len(pens) != 1 or len(shades) != 1:
        return None
    pen, shade = pens[0], shades[0]
    accent = next(int(i) for i in slots if i not in (bg, pen, shade))
    if np.ptp(palette[accent]) < 72:
        return None
    split = int(np.flatnonzero((a == accent).any(0))[0])
    white = np.flatnonzero((a[:, :split] == pen).any(0))
    if white.size < 12:
        return None
    end = int(white[-1]) + 1
    gap = np.flatnonzero((a[:, end:split] == bg).all(0))
    consecutive = gap[:-1][np.diff(gap) == 1]
    if not consecutive.size:
        return None
    right = end + int(consecutive[0])
    if right < 24 or np.any(a[:, right+2:split] == pen):
        return None
    stroke = a[:, :right] == shade
    ink = a[:, :right] == pen
    if np.any(cardinal_outline(ink) & ~stroke):
        return None
    padded = np.pad(ink, 2)
    nearby = np.logical_or.reduce([
        padded[2+dy:2+dy+h, 2+dx:2+dx+right]
        for dy in range(-2, 3) for dx in range(-2, 3)
    ])
    if np.any(stroke & ~nearby):
        return None
    reads = {}
    for y in range(h-15):
        if (ink | stroke)[:y].any() or (ink | stroke)[y+16:].any():
            continue
        match = _spaced_line(ink[y:y+16], bearings.strokes)
        if not match:
            continue
        offset, seq = match
        if sum(has_japanese_letters(c) for c, _, _ in seq) < 2 or offset > 3:
            continue
        cuts = [0, *(offset+dx for _, dx, _ in seq[1:]), right]
        if all(l < r for l, r in zip(cuts, cuts[1:])):
            reads[y] = [(c, l, r-l) for (c, _, _), l, r in zip(seq, cuts, cuts[1:])]
    if len(reads) != 1:
        return None
    y, letters = reads.popitem()
    bounds = [0, y, right, y+16]
    row = _small_bitmap_region(a, palette, (), _sample_styles, 0, y, right, 16,
                               ink[y:y+16], bg, letters, shade, 12, bounds, "left", stroke[y:y+16])
    row.pop("font_size", None)
    row.update(outline=8, preserve_right_margin=True)
    if len(row["styles"]) == 1:
        row["source_default_style"] = next(iter(row["styles"]))
    return row


def _isolated_accent_prefix(a, palette, bearings, anchor):
    """Read a caption while leaving the visibly separate value and its outline intact."""
    y, edge = anchor["y"], anchor["width"]
    bg = int(a[0, 0])
    values = set(map(int, np.unique(a)))
    white = next((i for i in values - {bg} if palette[i].min() >= 235), None)
    shade = next((i for i in values - {bg} if palette[i].max() <= 48), None)
    accent_slots = values - {bg, white, shade}
    if white is None or shade is None or len(accent_slots) != 1:
        return None
    accent = accent_slots.pop()
    match = _spaced_line(a[y:y+16, edge:] == accent, bearings.strokes)
    if not match:
        return None
    offset, letters = match
    cells = [(ch, dx, step) for ch, dx, step in letters if not ch.isspace()]
    k = len(cells) - 2
    if k < 3:
        return None
    opening, closing = cells[-2:]
    if (opening[0], closing[0]) not in (("(", ")"), ("（", "）")):
        return None
    if sum(has_japanese_letters(ch) for ch, _, _ in cells[:k]) < 3:
        return None
    start = edge + offset
    left, right = start - 2, start + opening[1] - 2
    if left < edge or right <= start or not np.all(a[:, edge:left] == bg):
        return None
    open_x, close_x = start + opening[1], start + closing[1]
    if not np.any(a[y:y+16, open_x+opening[2]:close_x] == white):
        return None
    # The source outline can reach two pixels outwards. Do not clear any
    # position that might belong to the following bracket or value.
    field = a[y:y+16, left:right]
    ink, shadow = field == accent, field == shade
    if (not (ink | shadow | (field == bg)).all()
            or (a[y:y+16, right:open_x] == accent).any()):
        return None
    w = right-left
    padded = np.pad(ink, 2)
    halo = np.logical_or.reduce([
        padded[2+dy:18+dy, 2+dx:2+dx+w]
        for dy in range(-2, 3) for dx in range(-2, 3)
    ])
    if np.any(shadow & ~halo):
        return None
    cuts = [0, *(start+dx-left for _, dx, _ in cells[1:k]), w]
    if not all(l < r for l, r in zip(cuts, cuts[1:])):
        return None
    seq = [(ch, l, r-l) for (ch, _, _), l, r in zip(cells[:k], cuts, cuts[1:])]
    bounds = [left, y, right, y+16]
    row = _small_bitmap_region(a, palette, (), _sample_styles, left, y, w, 16,
                               ink, bg, seq, shade, 12, bounds, "left", shadow)
    row.pop("font_size", None)
    row.update(outline=8, preserve_right_margin=True)
    if len(row["styles"]) == 1:
        row["source_default_style"] = next(iter(row["styles"]))
    return row


def _solid_palette_outline_label(a, palette, bearings, transparency):
    """Read opaque colored paint when every edge pixel is a full one-pixel ring."""
    height, width = a.shape
    if not (18 <= height <= 64 and 48 <= width <= 384):
        return None
    counts = np.bincount(a.ravel())
    colors = np.flatnonzero(counts)
    fill = int(counts.argmax())
    if (not 4 <= len(colors) <= 16 or 5 * counts[fill] < 3 * a.size
            or (transparency is not None and transparency != fill)):
        return None
    colors = colors[colors != fill]
    values = palette[colors].min(1)
    touched = a != fill
    options = {}
    for rank in np.unique(values):
        if rank < 80:
            continue
        pens = colors[values >= rank]
        edges = colors[values < rank]
        if not (len(pens) >= 2 and 1 <= len(edges) <= 3 and palette[edges].max() <= 80):
            continue
        ink = np.isin(a, pens)
        yy, xx = np.nonzero(ink)
        if not len(xx) or not 8 <= np.ptp(yy) + 1 <= 13:
            continue
        if not (0 < yy.min() and yy.max() + 1 < height
                and 0 < xx.min() and xx.max() + 1 < width):
            continue
        padded = np.pad(ink, 1)
        edge = np.logical_or.reduce([padded[dy:dy+height, dx:dx+width]
                                     for dy in range(3) for dx in range(3)]) & ~ink
        if not np.array_equal(edge, touched & ~ink) or np.array_equal(edge, cardinal_outline(ink)):
            continue
        shade = int(edges[counts[edges].argmax()])

        for y in range(max(0, int(yy.max()) - 14), min(height - 16, int(yy.min()) - 1) + 1):
            decoded = _spaced_line(ink[y:y+16], bearings.strokes)
            if not decoded or sum(has_japanese_letters(ch) for ch, _, _ in decoded[1]) < 3:
                continue
            start, seq = decoded
            left = min(start, int(xx.min()) - 1)
            right = max(start + max(dx + span for _, dx, span in seq), int(xx.max()) + 2)
            if not 0 <= left < right <= width:
                continue
            line = ([(" ", 0, start-left)] if start > left else []) + [
                (ch, start-left+dx, span) for ch, dx, span in seq
            ]
            area = a[y:y+16, left:right]
            shadow = edge[y:y+16, left:right]
            row = _sample_styles((left, y, right, 1, [line], ink[y:y+16, left:right],
                                  np.full((16, 1), fill, np.uint8), None, None),
                                 a, palette, ())
            if not row["styles"]:
                continue
            box = [left, y, right, y+16]
            row.update(kind="fixed", limits=box, outline=8, shadow=shade, preserve_right_margin=True,
                       placement={"bounds": box.copy(),
                                  "align": "center" if abs(left+right-width) <= 6 else "left"},
                       source_shadow=_pack_mask(shadow),
                       source_shadow_colors=_pack_pixels(area[shadow]),
                       source_default_style=next(iter(row["styles"])))
            options[(left, y, right, tuple(line))] = row
    return next(iter(options.values())) if len(options) == 1 else None


def _complete_diagonal_outline_strip(a, palette, tables, bearings, profiles):
    """Read a short line only if its full outline and row fill are explained."""
    h, w = a.shape
    if not (15 <= h <= 30 and 48 <= w <= 384):
        return None
    values = np.unique(a)
    if not 3 <= len(values) <= 8:
        return None
    pens = [i for i in values if int(palette[i].min()) >= 235]
    shades = [i for i in values if int(palette[i].max()) <= 48]
    if len(pens) != 1 or len(shades) != 1:
        return None
    pen, shade = int(pens[0]), int(shades[0])
    mask = a == pen
    mask[mask.all(axis=1)] = False
    yy, xx = np.nonzero(mask)
    if not len(yy) or not 9 <= yy[-1] - yy[0] + 1 <= 12:
        return None
    top, bottom = int(yy.min()) - 2, int(yy.max()) + 3
    left, right = int(xx.min()) - 1, int(xx.max()) + 2
    if top < 0 or bottom > h or left < 0 or right > w or right - left < 48:
        return None
    ink = mask[top:bottom, :]
    cardinal = cardinal_outline(ink)
    padded = np.pad(ink, 1)
    stroke = cardinal.copy()
    for dy, dx in _DIAGONAL_CAST_OFFSETS:
        stroke |= padded[1+dy:1+dy+len(ink), 1+dx:1+dx+w]
    stroke &= ~ink
    if np.array_equal(stroke, cardinal):
        return None
    strip = a[top:bottom]
    if not np.array_equal(stroke, strip == shade) or not np.array_equal(ink, strip == pen):
        return None
    base = []
    for row, drawn in zip(strip, ink | stroke):
        colors = np.unique(row[~drawn])
        if len(colors) != 1:
            return None
        base.append(colors[0])
    reads = set()
    for x in range(max(0, left - 3), left + 2):
        width = ((right - x + 11) // 12) * 12
        seen = min(w - x, width)
        for pad in range(17 - len(ink)):
            backing = np.zeros((16, width), bool)
            backing[pad:pad+len(ink), :seen] = ink[:, x:x+seen]
            for face in (*profiles, bearings.mixed):
                seq = bearings.decode_cells(backing, face)
                if not seq or sum(has_japanese_letters(c) for c, _, _ in seq) < 4:
                    continue
                cuts = [left, *(x+i for _, i, _ in seq[1:]), right]
                if all(a < b for a, b in zip(cuts, cuts[1:])):
                    reads.add(tuple((c, a-left, b-a) for (c, _, _), a, b in zip(seq, cuts, cuts[1:])))
    if len(reads) != 1:
        return None
    bounds = [left, top, right, bottom]
    row = _small_bitmap_region(a, palette, tables, _sample_styles, left, top, right - left,
                               bottom - top, ink[:, left:right], np.asarray(base)[:, None],
                               list(reads.pop()), shade, 12, bounds, "left", stroke[:, left:right])
    row.pop("font_size", None)
    row.pop("shadow_palette", None)
    if row["atlas"] is None and len(row["styles"]) == 1:
        row["source_default_style"] = next(iter(row["styles"]))
    row["outline"] = 8
    return row


def _exclude_continuous_frame_ink(a, palette, bearings, old):
    """Keep a witnessed page frame out of an otherwise exact text region."""
    h, w = a.shape
    x, y, rw, rh = (old[k] for k in ("x", "y", "width", "height"))
    clip = old.get("clip_top", 0)
    if (not old.get("uncertain") or old.get("kind") != "fixed" or not 10 <= rh <= 16
            or not 28 <= rw <= 116 or not 0 <= clip < clip+rh <= 16
            or not 0 <= y-clip <= h-16 or x+rw > w or not old.get("ink_palette")
            or len(old["advances"]) != 1):
        return None
    colors = set(zlib.decompress(bytes.fromhex(old["ink_palette"])))
    if len(colors) != 1:
        return None
    pen = next(iter(colors))
    if palette[pen].max() > 42:
        return None
    band = a[y:y+rh]
    for edge in range(max(x+20, x+rw-8), x+rw-2):
        if not (np.all(band[:, edge] == pen) and np.count_nonzero(a[:, edge] == pen) >= 4*rh):
            continue
        for second in range(edge+2, min(edge+5, x+rw)):
            if not (np.all(band[:, second] == pen)
                    and np.count_nonzero(a[:, second] == pen) >= 4*rh):
                continue
            left, outer = w-1-edge, w-1-second
            if not (0 <= outer < left < x and np.all(band[:, [left, outer]] == pen)):
                continue
            bars = np.flatnonzero(np.all(a[:, left:edge+1] == pen, axis=1))
            if not (np.any(bars < y) and np.any(bars >= y+rh)):
                continue
            # The intervening light stripe independently separates the two
            # rails. It must not be confused with an ordinary letter gap.
            stripe = band[:, edge+1:second]
            bg = int(stripe[0, 0])
            if palette[bg].min() <= 240 or not np.all(stripe == bg):
                continue
            top = y-clip
            tile = a[top:top+16, x:edge]
            if not np.isin(tile, (bg, pen)).all():
                continue
            ink = tile == pen
            if ink[:clip].any() or ink[clip+rh:].any():
                continue
            match = _spaced_line(ink, bearings.strokes)
            if not match or match[0]:
                continue
            line = match[1]
            if max(dx+step for _, dx, step in line) != edge-x:
                continue
            body = "".join(ch for ch, _, _ in line)
            source = "".join(COLOR.sub("", old["text"]).split())
            prefix = "".join(body.split())
            if (not source.startswith(prefix) or len(source) <= len(prefix)
                    or sum(has_japanese_letters(ch) for ch in body) < 3):
                continue
            bounds = [x, y, edge, y+rh]
            row = _small_bitmap_region(a, palette, (), _sample_styles, x, top,
                                       edge-x, 16, ink, bg, line, None, 12, bounds,
                                       "left", np.zeros_like(ink))
            row.pop("font_size", None)
            row.update(y=y, height=rh, clip_top=clip, preserve_right_margin=True)
            if len(row["styles"]) == 1:
                row["source_default_style"] = next(iter(row["styles"]))
            return row
    return None


def _complete_flat_line_lead(a, palette, bearings, old):
    """Restore the missing start of an exact, otherwise unbroken flat-backed line."""
    if (not old.get("uncertain") or old.get("kind") != "fixed" or old.get("clip_top")
            or old["height"] != 16 or old["width"] < 40 or len(old["advances"]) != 1):
        return None
    x, y, w = (old[k] for k in ("x", "y", "width"))
    lo, hi = max(0, x-30), min(a.shape[1], x+w+8)
    lane = a[y:y+16, lo:hi]
    if lane.shape[0] != 16 or not lane.size:
        return None
    slots, counts = np.unique(lane, return_counts=True)
    fill = [int(i) for i, n in zip(slots, counts) if palette[i].min() > 240 and n*4 > 3*lane.size]
    pen = [int(i) for i, n in zip(slots, counts) if palette[i].max() <= 42 and n >= 20]
    if len(fill) != 1 or len(pen) != 1:
        return None
    bg, fg = fill[0], pen[0]
    ink = lane == fg
    match = _spaced_line(ink, bearings.strokes)
    if not match:
        return None
    offset, line = match
    left = lo + offset
    width = max(dx+step for _, dx, step in line)
    right = left + width
    if not (lo+2 <= left < x-5 and x+w <= right <= hi-2):
        return None
    text = "".join(ch for ch, _, _ in line)
    full = "".join(text.split())
    suffix = "".join(COLOR.sub("", old["text"]).split())
    if not suffix or full == suffix or not full.endswith(suffix):
        return None
    if sum(has_japanese_letters(ch) for ch in text) < 3:
        return None
    # An actual gutter signals that these are separate fields, not a prefix.
    a_left = np.flatnonzero(ink[:, :x-lo].any(0))
    a_right = np.flatnonzero(ink[:, x-lo:].any(0))
    if not len(a_left) or not len(a_right) or x-lo+a_right[0]-a_left[-1]-1 > 3:
        return None
    sample = a[y:y+16, left:right]
    clip = 0
    while clip < 2 and not (sample[clip] == fg).any() and not np.isin(sample[clip], (fg,bg)).all():
        clip += 1
    # Only leading blank template rows may be virtual; an annotation in the
    # physically writable band makes the whole proposed replacement unsafe.
    if (not np.isin(sample[clip:], (fg,bg)).all()
            or not np.all(a[y+clip:y+16, left-2:left] == bg)
            or not np.all(a[y+clip:y+16, right:right+2] == bg)):
        return None
    full_mask = ink[:, offset:offset+width]
    bounds = [left, y+clip, right, y+16]
    row = _small_bitmap_region(a, palette, (), _sample_styles, left, y, width, 16,
                               full_mask, bg, line, None, 12, bounds, "left",
                               np.zeros_like(full_mask))
    row.pop("font_size", None)
    row.update(y=y+clip, height=16-clip, clip_top=clip, preserve_right_margin=True)
    if len(row["styles"]) == 1:
        row["source_default_style"] = next(iter(row["styles"]))
    return row


def _flat_cardinal_caption(a, palette, tables, bearings):
    """Read a short centred line when every non-background pixel is owned."""
    h, w = a.shape
    if not (17 <= h <= 28 and 58 <= w <= 320):
        return None
    values, counts = np.unique(a, return_counts=True)
    if len(values) != 3 or counts.max() * 5 < a.size * 3:
        return None
    bg = values[counts.argmax()]
    pen, shade = sorted(values[values != bg], key=lambda c: int(palette[c].sum()), reverse=True)
    if palette[pen].min() < 224 or palette[shade].max() > 64:
        return None
    ink = a == pen
    stroke = cardinal_outline(ink)
    if not np.array_equal(stroke, a == shade):
        return None
    yy, xx = np.nonzero(ink)
    top, bottom = int(yy.min()), int(yy.max()) + 1
    x, right = int(xx.min()) - 2, int(xx.max()) + 3
    margin = min(x, w - right)
    if (not 8 <= bottom - top <= 13 or len(xx) < 38
            or margin < 4 or abs(x - (w-right)) > 8):
        return None
    readings = {}
    for y in range(max(0, bottom - 14), min(top - 2, h - 16) + 1):
        mask = ink[y:y+16, x:right]
        q = _spaced_line(mask, bearings.strokes, compact=True)
        if not q:
            continue
        left, cells = q
        text = "".join(c for c, _, _ in cells)
        if sum(has_japanese_letters(c) for c in text) < 3:
            continue
        cuts = [0, *(left + offset for _, offset, _ in cells[1:]), right - x]
        if any(l >= r for l, r in zip(cuts, cuts[1:])):
            continue
        letters = [(c, l, r-l) for (c, _, _), l, r in zip(cells, cuts, cuts[1:])]
        readings[y, tuple(letters)] = mask
    if len(readings) != 1:
        return None
    (y, letters), mask = readings.popitem()
    bounds = [x - margin, y, right + margin, y + 16]
    row = _small_bitmap_region(a, palette, tables, _sample_styles, x, y, right-x, 16,
        mask, bg, letters, shade, 12, bounds, "center", stroke[y:y+16, x:right])
    row.pop("font_size", None)
    row.pop("shadow_palette", None)
    if row["atlas"] is None and len(row["styles"]) == 1:
        row["source_default_style"] = next(iter(row["styles"]))
    row["outline"] = True
    return row


def _whole_cardinal_paint(a, palette, trans=None, *, opaque_outline=False):
    """Find a flat indexed backing and its complete two-tone native paint."""
    counts = np.bincount(a.ravel(), minlength=len(palette))
    vals = np.flatnonzero(counts)
    bg = int(counts.argmax())
    if len(vals) != 3 or 4 * counts[bg] < 3 * a.size:
        return None
    if trans is not None and (not isinstance(trans, int) or trans in vals and trans != bg):
        return None
    shade, pen = sorted(map(int, vals[vals != bg]), key=lambda i: int(palette[i].sum()))
    if ((shade == 0 and (not opaque_outline or trans is not None)) or pen == 0
            or palette[shade].max() > 64 or palette[pen].min() < 224):
        return None
    ink = a == pen
    halo = cardinal_outline(ink)
    if not np.array_equal(a == shade, halo):
        return None
    return bg, shade, ink, halo


def _compact_cardinal_label(a, palette, bearings, transparency):
    """Read a whole short strip from exact native ink and four-neighbor outline."""
    height, width = a.shape
    counts = np.bincount(a.ravel())
    colors = np.flatnonzero(counts)
    if not (14 <= height <= 18 and width >= 48 and len(colors) == 3):
        return None
    fill = int(counts.argmax())
    if transparency is not None and transparency != fill:
        return None
    shade, pen = sorted((int(i) for i in colors if i != fill), key=lambda i: int(palette[i].sum()))
    if not np.all(a[[0, -1]] == fill) or palette[shade].max() > 64 or palette[pen].min() < 224:
        return None
    ink = a == pen
    outline = cardinal_outline(ink)
    if not np.array_equal(a == shade, outline):
        return None
    yy, xx = np.nonzero(ink | outline)
    proposals = []
    for y in range(max(0, int(yy.max()) - 15), int(yy.min()) + 1):
        patch = ink[y:y + 16]
        padded = np.pad(patch, ((0, 16 - len(patch)), (0, 0)))
        hit = _spaced_line(padded, bearings.strokes)
        if not hit or sum(has_japanese_letters(ch) for ch, _, _ in hit[1]) < 2:
            continue
        x, line = hit
        left = min(x, int(xx.min()))
        right = max(int(xx.max()) + 1, x + line[-1][1] + line[-1][2])
        if not 0 <= left < right <= width:
            continue
        span = len(patch)
        letters = [(ch, bearing + x - left, step) for ch, bearing, step in line]
        bounds = [left, y, right, y + span]
        margin = width - right
        align = "right" if left > margin + 4 else "left" if margin > left + 4 else "center"
        result = _small_bitmap_region(
            a, palette, (), _sample_styles, left, y, right - left, span,
            patch[:, left:right], fill, letters, shade, 12, bounds, align,
            outline[y:y + span, left:right],
        )
        result.pop("font_size", None)
        result.pop("shadow_palette", None)
        if len(result["styles"]) == 1:
            result.update(outline=True, source_default_style=next(iter(result["styles"])),
                          preserve_right_margin=True)
            proposals.append(result)
    return proposals[0] if len(proposals) == 1 else None


def _restore_whole_cardinal_label(a,palette,bearings,prior):
    """Restore a cropped label only when its full native ink and outline are exact."""
    h,w=a.shape
    clip=prior.get("clip_top",0)
    if not (24<=h<=40 and 34<=w<=240 and 1<=clip<=5
            and prior.get("kind")=="fixed" and prior.get("uncertain") and prior.get("ink")
            and not prior.get("frame") and prior.get("shadow") is not None):
        return
    y=prior["y"]-clip
    if not 0<=y<=h-16:
        return
    source = a
    rail = y + 16
    fill_index = a[y, 0]
    # An exposed, unbroken fill row can separate a title from adjacent art.
    separator = y + 14
    if (separator + 2 < h and (a[separator] == fill_index).all()
            and (a[separator-1] != fill_index).any()
            and (a[separator+1] != fill_index).any()):
        rail = separator + 1
        a = a.copy()
        a[rail:] = fill_index
    proof=_whole_cardinal_paint(a,palette)
    keep = np.zeros_like(a, dtype=bool)
    if proof is not None:
        bg,shade,full,halo=proof
        if prior["shadow"]!=shade:
            return
    else:
        # The old source may leave one deliberate hole or an enclosed
        # extra dark pixel. Keep measured paint instead of synthesizing it.
        values, counts = np.unique(a, return_counts=True)
        if len(values) != 3 or 4*counts.max() < 3*a.size:
            return
        bg = int(values[counts.argmax()])
        shade = int(prior["shadow"])
        if shade == bg or shade not in values or palette[shade].max() > 64:
            return
        pen = next(int(k) for k in values if k not in (bg, shade))
        if pen == 0 or palette[pen].min() < 224:
            return
        full = a == pen
        actual = a == shade
        expected = cardinal_outline(full)
        halo = actual & expected
        different = actual ^ expected
        if different.sum() != 1 or halo.sum() < 64:
            return
        yy, xx = np.argwhere(different)[0]
        if not (1 <= yy < h-1 and 1 <= xx < w-1) or halo[yy-1:yy+2, xx-1:xx+2].sum() < 2:
            return
        keep = actual & ~expected
    paint=full|halo|keep
    if paint[:y].any() or paint[y+16:].any() or paint[:,[0,-1]].any():
        return
    glyphs=full[y:y+16]
    old_x,old_w,h0=prior["x"],prior["width"],prior["height"]
    if clip+h0>16:
        return
    old=_unpack_mask(prior["ink"], count=16*old_w).reshape(16,old_w)[clip:clip+h0].astype(bool)
    if not old.any() or np.any(old&~glyphs[clip:clip+h0,old_x:old_x+old_w]):
        return
    got=_spaced_line(glyphs,bearings.strokes)
    if not got:
        return
    x,line=got
    if sum(has_japanese_letters(ch) for ch,_,_ in line)<2:
        return
    cols=np.flatnonzero(paint.any(0))
    left=min(x,int(cols[0]));right=max(int(cols[-1])+1,x+line[-1][1]+line[-1][2])
    if not 0<=left<=old_x or right>w or old_x+old_w>right:
        return
    seq=[(c,s+x-left,step) for c,s,step in line]
    bounds=[left,y,w,rail]
    if rail < y+16:
        keep[rail:y+16] |= source[rail:y+16] != bg
    local_keep = keep[y:y+16, left:right]
    fill = np.where(local_keep, source[y:y+16, left:right], bg).astype(np.uint8) if local_keep.any() else bg
    row=_small_bitmap_region(source,palette,(),_sample_styles,left,y,right-left,16,
                  glyphs[:,left:right],fill,seq,shade,12,bounds,"left",halo[y:y+16,left:right])
    if local_keep.any():
        row["preserved_pixels"] = [[int(x), int(y)] for y,x in np.argwhere(local_keep)]
    row.pop("font_size",None)
    if len(row["styles"])!=1:
        return
    row.update(outline=True,source_default_style=next(iter(row["styles"])),preserve_right_margin=True)
    return row


def _restore_framed_text_without_new_shadow(a, palette, bearings, prior):
    """Separate native lettering from irregular old paint inside a proved flat frame."""
    h,w=a.shape
    clip=prior.get("clip_top",0)
    shade=prior.get("shadow")
    y=prior["y"]-clip
    if not (24<=h<=40 and 50<=w<=240 and 1<=clip<=4 and 1<=y<h-16
            and shade is not None and prior.get("kind")=="fixed"
            and prior.get("uncertain") and not prior.get("frame")):
        return
    bg=int(a[y-1,w//2])
    side=a[y-1:y+17]
    sides=(side==bg).all(0)
    left=next((x for x in range(2,7) if sides[x] and (side[:,x-1]!=bg).all()),None)
    right=next((x for x in range(w-2,w-7,-1) if sides[x-1] and (side[:,x]!=bg).all()),None)
    if left is None or right is None or not (side[[0,-1],left:right]==bg).all():
        return
    if not ((a[0,left:right]!=bg).all() and (a[-1,left:right]!=bg).all()):
        return
    part=a[y:y+16,left:right]
    vals=set(map(int,np.unique(part)))
    if len(vals)!=3 or shade==bg or not {shade,bg}<=vals:
        return
    pen=(vals-{shade,bg}).pop()
    delta=palette[bg].astype(np.int16)-palette[shade]
    ink=part==pen
    cast=part==shade
    if palette[pen].min()<224 or (delta<0).any() or not 12<=delta.max()<=64:
        return
    got=_spaced_line(ink,bearings.strokes)
    if not got:
        return
    x,line=got
    text="".join(ch for ch,_,_ in line)
    if (left+x!=prior["x"] or text!=COLOR.sub("",prior["text"])
            or sum(has_japanese_letters(ch) for ch in text)<2):
        return
    start=x+line[-1][1]
    terminal=ink.copy()
    terminal[:,:start]=False
    nearby=terminal.copy()
    for _ in range(4):
        nearby |= cardinal_outline(nearby)
    if not (cast & cardinal_outline(terminal)).any() or np.any(cast&~nearby):
        return
    cols=np.flatnonzero((ink|cast).any(0))
    end=max(int(cols[-1])+1,start+line[-1][2])
    if cols[0]<x or end>=right-left:
        return
    limits=[left+x,y,right,y+16]
    row=_small_bitmap_region(a,palette,(),_sample_styles,left+x,y,end-x,16,
                 ink[:,x:end],bg,line,shade,12,limits,"left",cast[:,x:end])
    row.pop("font_size",None)
    row["source_shadow_only"]=True
    return row


def _complete_plain_cardinal_prose(a, palette, tables, profiles, bearings, prior, trans=None):
    """Recover a plain card only when every non-fill pixel is proven native paint."""
    h,w=a.shape
    if not (44<=h<=300 and 88<=w<=384 and 1<=len(prior)<=16
            and all(r.get("uncertain") and r.get("kind")=="fixed" for r in prior)):
        return None
    proof = _whole_cardinal_paint(a, palette, trans)
    if proof is None:
        return None
    bg, shade, ink, halo = proof
    bands=_ink_runs(ink.any(1))
    if not 3<=len(bands)<=16:
        return None
    pitch=int(np.diff(bands[:,0]).min())
    if not 15<=pitch<=24 or np.any(np.diff(bands[:,0])%pitch):
        return None
    out=[];left_edges=[]
    for top,bottom in bands:
        top,bottom=int(top),int(bottom)
        cols=np.flatnonzero(ink[top:bottom].any(0))
        first,end=int(cols[0]),int(cols[-1])+1
        if not (9<=bottom-top<=12 and top>=2 and bottom+2<=h and first>=2 and end+2<=w):
            return None
        y,stop=top-2,bottom+2
        left_edges.append(first)
        if np.count_nonzero(ink[y:stop]) != np.count_nonzero(ink[top:bottom]):
            return None
        reads={}
        for x in range(max(1,first-3),first+1):
            for pad in range(17-bottom+top):
                mask=np.pad(ink[top:bottom,x:end],((pad,16-bottom+top-pad),(0,0)))
                for ext in range(5):
                    padded=np.pad(mask,((0,0),(0,ext)))
                    choices=[bearings.decode_cells(padded,p) for p in profiles]
                    q=_spaced_line(padded,bearings.strokes,compact=True)
                    if q and q[0]==0:choices.append(q[1])
                    q=bearings._decode_tracked(padded,"strokes")
                    if q and q[0]==0:
                        choices.append(q[1])
                    for seq in choices:
                        if seq and all(0<=l<end-x for _,l,_ in seq):
                            text="".join(c for c,_,_ in seq).strip()
                            if sum(has_japanese_letters(c) for c in text)>=3:
                                reads[text]=(x,seq,pad)
        if len(reads)!=1:
            return None
        x,seq,pad=next(iter(reads.values()))
        left=x-1;right=end+1
        cuts=[0,*(1+l for _,l,_ in seq[1:]),right-left]
        if any(l>=r for l,r in zip(cuts,cuts[1:])):
            return None
        letters=[(c,l,r-l) for (c,_,_),l,r in zip(seq,cuts,cuts[1:])]
        bounds=[left,y,w,stop]
        row=_small_bitmap_region(a,palette,tables,_sample_styles,left,y,right-left,stop-y,
                ink[y:stop,left:right],bg,letters,shade,12,bounds,"left",halo[y:stop,left:right])
        row.pop("font_size",None)
        row.pop("shadow_palette",None)
        row["outline"]=True
        if len(row["styles"])==1 and set(COLOR.findall(row["text"]))==set(row["styles"]):
            row["source_default_style"]=next(iter(row["styles"]))
        out.append((pad,row))
    if len({phase for phase,_ in out})!=1 or max(left_edges)-min(left_edges)>3:
        return None
    result=[r for _,r in out]
    if not all(any(r["y"]<p["y"]+p["height"] and p["y"]<r["y"]+r["height"]
                   for r in result) for p in prior):
        return None
    return result


def _complete_native_rows_in_cardinal_sheet(a, palette, bearings, prior, trans=None):
    """Recover only target-script rows from a whole page of witnessed bitmap outline."""
    h, w = a.shape
    if not (64 <= h <= 900 and 64 <= w <= 384 and 2 <= len(prior) <= 16
            and all(r.get("uncertain") and r.get("kind")=="fixed" for r in prior)):
        return
    proof = _whole_cardinal_paint(a, palette, trans)
    if proof is None:
        return None
    bg, shade, ink, shade_mask = proof
    paint = ink | shade_mask
    bands=_ink_runs(paint.any(1))
    if not 4<=len(bands)<=24:
        return
    reads=[]
    for top,bottom in bands:
        if not 8<=bottom-top<=14:
            return
        matches=[]
        for y in range(max(0,bottom-16),min(top,h-16)+1):
            lane=np.s_[y:y+16,:]
            if np.count_nonzero(paint[lane])!=np.count_nonzero(paint[top:bottom]):
                continue
            hit=_spaced_line(ink[lane],bearings.strokes)
            if hit:
                matches.append((y,*hit))
        if len(matches)!=1:
            return
        reads.append(matches[0])
    if len({y%16 for y,_,_ in reads})!=1 or len({left for _,left,_ in reads})!=1:
        return
    rows=[]
    for y, left, line in reads:
        if sum(has_japanese_letters(c) for c,_,_ in line)<3:
            continue
        lo,hi=np.flatnonzero(paint[y:y+16].any(0))[[0,-1]]
        if not 1<=lo<=left+1 or hi>=w-1:
            return
        lo,hi=int(lo),int(hi)+1
        cuts=[0,*(left+pos-lo for _,pos,_ in line[1:]),hi-lo]
        if any(l>=r for l,r in zip(cuts,cuts[1:])):
            return
        converted=[(c,l,r-l) for (c,_,_),l,r in zip(line,cuts,cuts[1:])]
        sl=np.s_[y:y+16,lo:hi]
        bounds=[lo,y,w,y+16]
        reg=_small_bitmap_region(a,palette,(),_sample_styles,lo,y,hi-lo,16,
                                  ink[sl],bg,converted,shade,12,bounds,"left",shade_mask[sl])
        reg.pop("font_size",None)
        reg.pop("shadow_palette",None)
        reg["outline"]=True
        if len(reg["styles"])!=1:return
        reg["source_default_style"]=next(iter(reg["styles"]))
        rows.append(reg)
    if len(rows)<2 or not all(any(r["x"]<=p["x"] and p["x"]+p["width"]<=r["x"]+r["width"]
                                   and r["y"]<=p["y"] and p["y"]+p["height"]<=r["y"]+r["height"]
                                   for r in rows) for p in prior):
        return
    return rows


def _restore_flat_cardinal_dialogue(a, palette, bearings, prior, trans=None):
    """Recover complete stock dialogue only where the full solid lane is witnessed."""
    if a.shape != (240,320) or trans is not None or not prior:
        return prior
    out=list(prior)
    for top in (0,80,160):
        fixed=[p for p in out if top+8 <= p["y"] < top+72]
        if not fixed or any(p.get("kind")!="fixed" or not p.get("uncertain")
                            or p["x"]<76 or p["x"]+p["width"]>315 for p in fixed):
            continue
        frame=a[top:top+80]
        sides=frame[:,1:]!=frame[:,:-1]
        seams=(frame[1:,8:-8]!=frame[:-1,8:-8]).sum(1)
        if (min(sides[:,:7].any(1).sum(),sides[:,-7:].any(1).sum())<60
                or min(seams[:4].max(),seams[-4:].max())<298):
            continue
        lane=a[top+8:top+72,76:315]
        proof = _whole_cardinal_paint(lane, palette, opaque_outline=True)
        if proof is None:
            continue
        bg, shade, ink, cast = proof
        if bg == 0:
            continue
        paint=ink|cast
        if paint[:, [0, -1]].any() or paint[[0, -1]].any():
            continue
        rows=[]
        for y in range(0,64,16):
            if not paint[y:y+16].any():continue
            raw=ink[y:y+16]
            if not (hit:=_spaced_line(raw,bearings.strokes)):
                break
            x,line=hit
            if sum(has_japanese_letters(ch) for ch,_,_ in line)<3:
                break
            support=np.flatnonzero(paint[y:y+16].any(0))
            left,right=int(support[0]),int(support[-1])+1
            left = min(left, x)
            right = max(right, x + max(off+width for _,off,width in line))
            if not 1 <= left < right < lane.shape[1]:
                break
            cuts=[0,*(x+p-left for _,p,_ in line[1:]),right-left]
            if any(i>=j for i,j in zip(cuts,cuts[1:])):
                break
            seq=[(c,l,r-l) for (c,_,_),l,r in zip(line,cuts,cuts[1:])]
            sl=np.s_[y:y+16,left:right]
            full_y=top+8+y
            limits=[76+left,full_y,315,full_y+16]
            row=_small_bitmap_region(a,palette,(),_sample_styles,76+left,full_y,right-left,16,
                 ink[sl],bg,seq,shade,12,limits,"left",cast[sl])
            row.pop("font_size",None)
            row.pop("shadow_palette",None)
            if len(row["styles"])!=1:break
            row["outline"]=True
            row["source_default_style"]=next(iter(row["styles"]))
            rows.append(row)
        else:
            if len(rows)>=2 and all(any(r["y"]<=p["y"] and p["y"]+p["height"]<=r["y"]+16
                    and r["x"]<=p["x"] and p["x"]+p["width"]<=r["x"]+r["width"]+1
                    for r in rows) for p in fixed):
                out=[p for p in out if p not in fixed]+rows
    return out


def _isolated_cardinal_lines(a, palette, tables, bearings):
    """Read bright stock lettering with a complete one-pixel dark border."""
    height, width = a.shape
    if width < 58 or height < 32:
        return []
    counts = np.bincount(a.ravel(), minlength=len(palette))
    bg = counts.argmax()
    if 5 * counts[bg] < 3 * a.size:
        return []
    palette = np.asarray(palette)
    fronts = np.flatnonzero((counts >= 30) & (palette.min(1) >= 224))
    borders = np.flatnonzero((counts >= 30) & (palette.max(1) <= 64))
    if not len(fronts) or not len(borders) or len(fronts) * len(borders) > 16:
        return []
    rows = []
    for pen in fronts:
        ink = a == pen
        edges = np.flatnonzero(np.diff(np.pad(ink.any(1).astype(np.int8), 1)))
        for top, bottom in zip(edges[::2], edges[1::2]):
            if not 8 <= bottom - top <= 13 or top < 2 or bottom + 1 >= height:
                continue
            xs = np.flatnonzero(ink[top:bottom].any(0))
            x, end = int(xs[0]) - 2, int(xs[-1]) + 3
            if x < 0 or end > width:
                continue
            reads = {}
            for y in range(max(0, bottom - 15), min(top, height - 16) + 1):
                mask = ink[y:y + 16, x:end]
                outline = cardinal_outline(mask)
                if (outline[0].any() or outline[-1].any() or outline[:, 0].any()
                        or outline[:, -1].any() or mask.sum() != ink[top:bottom].sum()):
                    continue
                crop = a[y:y + 16, x:end]
                if np.any(crop[~(mask | outline)] != bg):
                    continue
                sides = np.unique(crop[outline])
                if len(sides) != 1 or sides[0] not in borders:
                    continue
                hit = _spaced_line(mask, bearings.strokes)
                if not hit:
                    continue
                left, cells = hit
                literal = "".join(ch for ch, _, _ in cells)
                if sum(has_japanese_letters(ch) for ch in literal) < 3:
                    continue
                # The renderer partitions the original ink across consecutive
                # advances, including the physical padding before the first cell.
                if left + max(l + advance for _, l, advance in cells) > end - x:
                    continue
                cuts = [0, *(left + l for _, l, _ in cells[1:]), end - x]
                if any(lo >= hi for lo, hi in zip(cuts, cuts[1:])):
                    continue
                letters = [(ch, lo, hi - lo) for (ch, _, _), lo, hi in zip(cells, cuts, cuts[1:])]
                reads[y, tuple(letters)] = mask, outline, int(sides[0])
            if len(reads) != 1:
                continue
            (y, letters), (mask, stroke, shade) = next(iter(reads.items()))
            bounds = [x, y, end, y + 16]
            row = _small_bitmap_region(a, palette, tables, _sample_styles,
                x, y, end - x, 16, mask, bg, letters, shade, 12, bounds, "left", stroke)
            row.pop("font_size", None)
            row.pop("shadow_palette", None)
            row["outline"] = True
            rows.append(row)
    return rows


def _outline_panel_rows(a, palette, tables, bearings):
    """Read stock outlined text without treating the surrounding frame as its fill."""
    height, width = a.shape
    if not (32 <= height <= 240 and 58 <= width <= 320):
        return []
    counts = np.bincount(a.ravel(), minlength=len(palette))
    if height > 80 and 5 * counts.max() < 3 * a.size:
        return []
    fronts = np.flatnonzero((counts >= 30) & (palette.min(1) >= 224))
    borders = np.flatnonzero((counts >= 30) & (palette.max(1) <= 64))
    if not len(fronts) or not len(borders) or len(fronts) * len(borders) > 16:
        return []
    candidates = []
    for pen in fronts:
        ink = a == pen
        for y in range(1, height - 16):
            band = ink[y:y + 16]
            xs = np.flatnonzero(band.any(0))
            if len(xs) < 18:
                continue
            for run in np.split(xs, np.flatnonzero(np.diff(xs) >= 14) + 1):
                x, end = int(run[0]) - 2, int(run[-1]) + 3
                if x < 0 or end > width or end - x < 24:
                    continue
                mask = band[:, x:end]
                if (not 8 <= mask.any(1).sum() <= 13 or ink[y - 1, x:end].any()
                        or ink[y + 16, x:end].any()):
                    continue
                outline = cardinal_outline(mask)
                if mask[0].any() or mask[-1].any() or outline[:, 0].any() or outline[:, -1].any():
                    continue
                crop = a[y:y + 16, x:end]
                sides = np.unique(crop[outline])
                if len(sides) != 1 or sides[0] not in borders:
                    continue
                shadow = int(sides[0])
                if not np.array_equal(crop == shadow, outline):
                    continue
                hit = _spaced_line(mask, bearings.strokes)
                if not hit:
                    continue
                left, cells = hit
                text = "".join(ch for ch, _, _ in cells)
                count = sum(has_japanese_letters(ch) for ch in text)
                if count < 3 and not (count == 2 and (text[-1] in "▼▲" or len(text) >= 4)):
                    continue
                if left + max(pos + advance for _, pos, advance in cells) > end - x + 4:
                    continue
                cuts = [0, *(left + pos for _, pos, _ in cells[1:]), end - x]
                if any(lo >= hi for lo, hi in zip(cuts, cuts[1:])):
                    continue
                covered = mask | outline
                background = crop.copy()
                for yy in np.flatnonzero(covered.any(1)):
                    # The two unpainted edge columns may be the panel rails.
                    exposed = crop[yy, ~covered[yy]]
                    if len(exposed) < 2 or not np.all(exposed == exposed[0]):
                        exposed = crop[yy, 1:-1][~covered[yy, 1:-1]]
                    if len(exposed) < 2 or not np.all(exposed == exposed[0]):
                        break
                    background[yy, covered[yy]] = exposed[0]
                else:
                    letters = [(ch, lo, hi - lo) for (ch, _, _), lo, hi in zip(cells, cuts, cuts[1:])]
                    bounds = [x, y, end, y + 16]
                    row = _small_bitmap_region(a, palette, tables, _sample_styles, x, y, end - x, 16,
                                               mask, background, letters, shadow, 12, bounds, "left", outline)
                    row.pop("font_size", None)
                    row.pop("shadow_palette", None)
                    row["outline"] = True
                    candidates.append((row, not covered[-1].any()))

    def cross_columns(r, q):
        return r["x"] < q["limits"][2] and q["x"] < r["limits"][2]

    rows = [r for r, _ in candidates]
    for r, trim in candidates:
        if trim and any(q["y"] == r["limits"][3] - 1 and cross_columns(r, q) for q in rows):
            r["height"] -= 1
            r["limits"][3] -= 1
            r["placement"]["bounds"][3] -= 1

    return [r for r in rows if not any(
        r is not q and cross_columns(r, q) and
        r["y"] < q["limits"][3] and q["y"] < r["limits"][3] for q in rows
    )]


def _recover_row_fill_outline_fragments(a,palette,bearings,prior):
    """Complete short outlined rows only with exact eight-neighbour outline and fill."""
    h,w=a.shape
    if not (80<=h<=400 and 2<=len(prior)<=24):
        return prior
    results={}
    for old in prior:
        if (not old.get("uncertain") or old.get("kind")!="fixed" or not old.get("ink")
                or not old.get("ink_palette") or old.get("frame")
                or len(old["advances"])!=1 or not 8<=old["height"]<=13):
            continue
        x,y,ow,oh=(old[k] for k in ("x","y","width","height"))
        clip=old.get("clip_top",0)
        if not (8<=ow<=56 and 0<=clip<=16-oh):
            continue
        pens=set(zlib.decompress(bytes.fromhex(old["ink_palette"])))
        if len(pens)!=1:
            continue
        pen=next(iter(pens))
        if palette[pen].min()<224:
            continue
        local_x,right=max(0,x-64),min(w,x+ow+40)
        local_y,bottom=max(0,y-4),min(h,y+oh+4)
        mask=a[local_y:bottom,local_x:right]==pen
        ys=np.flatnonzero(mask[:,x-local_x:x-local_x+ow].any(1))
        hits={}
        for ink_top,ink_end in _ink_runs(mask.any(1)):
            if not len(ys) or ys[0]>ink_end or ys[-1]<ink_top:
                continue
            xx=np.flatnonzero(mask[ink_top:ink_end].any(0))
            groups=np.split(xx,np.flatnonzero(np.diff(xx)>=7)+1)
            if not len(xx):
                continue
            for group in groups:
                if group[0]+local_x >= x+ow or group[-1]+local_x<x:
                    continue
                l,r=int(group[0])+local_x,int(group[-1])+1+local_x
                frag=a[local_y+ink_top:local_y+ink_end,l:r]==pen
                ny,nx=np.nonzero(frag)
                t,b=local_y+ink_top+int(ny.min()),local_y+ink_top+1+int(ny.max())
                if not(9<=b-t<=12 and 18<=r-l<=120 and 2<=l<r<=w-2 and 2<=t<b<=h-2):
                    continue
                top=int(t)-2;bt=int(b)+2
                left=l-1;edge=r+1
                slab=a[top:bt,left-1:edge+1]
                ink=slab==pen
                padded=np.pad(ink,1)
                stroke=np.zeros_like(ink)
                for dy,dx in ((0,1),(1,0),(2,1),(1,2),(0,0),(0,2),(2,0),(2,2)):
                    stroke|=padded[dy:dy+len(ink),dx:dx+ink.shape[1]]
                stroke&=~ink
                shade=np.unique(slab[stroke])
                if (len(shade)!=1 or palette[shade[0]].max()>72
                        or not np.array_equal(stroke,slab==shade[0]) or stroke[:,[0,-1]].any()):
                    continue
                if not np.array_equal(slab[:,0],slab[:,-1]):
                    continue
                bg=slab[:,0:1]
                if not np.array_equal(slab,np.where(ink,pen,np.where(stroke,shade[0],bg))):
                    continue
                data=_unpack_pixels(old["ink"])
                old_mask=np.unpackbits(data,count=16*ow).reshape(16,ow)[clip:clip+oh].astype(bool)
                yy0,xx0=np.nonzero(old_mask)
                if (not len(yy0) or not (t<=y+yy0.min()<=y+yy0.max()<b and l<=x+xx0.min()<=x+xx0.max()<r)
                        or np.any(a[yy0+y,xx0+x]!=pen)):
                    continue
                # Keep the verified right-hand fill pixel as room for translated outlines.
                edge+=1
                if any(q is not old and q["x"]<edge and left<q["x"]+q["width"]
                       and q["y"]<bt and top<q["y"]+q["height"] for q in prior):
                    continue
                physical=ink[:,1:]
                for pad in range(17-len(physical)):
                    p=np.pad(physical,((pad,16-len(physical)-pad),(0,0)))
                    q=_spaced_line(p,bearings.strokes)
                    if not q:
                        continue
                    start,line=q
                    text="".join(c for c,_,_ in line); previous=COLOR.sub("",old["text"])
                    if (not previous or previous not in text or sum(has_japanese_letters(c) for c in text)<2):
                        continue
                    if text==previous and old["height"]>=bt-top:
                        continue
                    cuts=[0,*(start+dx for _,dx,_ in line[1:]),edge-left]
                    if np.any(np.diff(cuts)<=0):
                        continue
                    seq=[(c,x,R-x) for (c,_,_),x,R in zip(line,cuts,cuts[1:])]
                    signature=(left,top,edge,bt,tuple(seq),pad)
                    hits[signature]=(physical,bg,stroke[:,1:],int(shade[0]))
        if len(hits)!=1:
            continue
        (left,top,edge,bt,seq,_),(physical,bg,stroke,shade)=hits.popitem()
        bounds=[left,top,edge,bt]
        r=_small_bitmap_region(a,palette,(),_sample_styles,left,top,edge-left,bt-top,
                                  physical,bg,seq,shade,12,bounds,"left",stroke)
        r.pop("font_size",None)
        r.pop("shadow_palette",None)
        r["outline"]=8
        if len(r["styles"])!=1:
            continue
        r["source_default_style"]=next(iter(r["styles"]))
        results[id(old)]=r
    def overlaps(a,b):
        l,t,r,q=a["limits"]
        L,T,R,Q=b["limits"]
        return l<R and L<r and t<Q and T<q

    return [new if (new:=results.get(id(old))) is not None and not any(
        q is not new and overlaps(new,q) for q in results.values()
    ) else old for old in prior] if results else prior


def _recover_repeated_marker_outline_rows(a,palette,bearings,prior):
    """Prove complete outlined rows and restore separately witnessed list markers."""
    h,w=a.shape
    if not 4<=len(prior)<=96 or not 64<=h<=1024 or not 64<=w<=768:
        return prior
    phases=defaultdict(list)
    for old in prior:
        if (old.get('kind')!='fixed' or old.get('frame') or not old.get('ink_palette')
                or not 1<=old.get('clip_top',0)<=5 or not 8<=old['height']<=13
                or not 12<=old['width']<=48 or len(old.get('advances',()))!=1):
            continue
        y=old['y']-old['clip_top']
        if y<0 or y+16>h: continue
        ids=set(zlib.decompress(bytes.fromhex(old['ink_palette'])))
        if len(ids)!=1: continue
        pen=next(iter(ids)); raw=a[y:y+16]
        # A repeated lane has a solid margin, not a guessed palette.
        x=old['x']
        if x<16 or x+old['width']+2>=w: continue
        edge=raw[:,-2:]
        if not np.all(edge==edge[0,0]): continue
        paper=int(edge[0,0])
        if pen==paper or palette[pen].max()<=palette[paper].max(): continue
        ink=raw==pen
        cols=np.flatnonzero(ink.any(0))
        if not len(cols) or cols[0]<2 or cols[0]+24>x or cols[-1]>=w-3:continue
        read=_spaced_line(ink,bearings.strokes)
        if not read:continue
        offset,seq=read
        if sum(has_japanese_letters(c) for c,_,_ in seq)<4:continue
        l,r=int(cols[0])-1,int(cols[-1])+2
        p=np.pad(ink,1)
        ring=np.logical_or.reduce([p[dy:dy+16,dx:dx+w] for dy,dx in ((dy,dx) for dy in range(3) for dx in range(3))])&~ink
        tail=ring[:,l+4:r]
        if not tail.any():continue
        colors=np.unique(raw[:,l+4:r][tail])
        if len(colors)!=1:continue
        shade=int(colors[0])
        if shade in (paper,pen) or palette[shade].max()>80:continue
        phases[pen,paper,shade,y%16].append((old,raw,y,ink,ring,l,r,offset,seq))
    changes={}
    lanes=defaultdict(list)
    for (pen,paper,shade,phase),rows in phases.items():
        left=min(q[5] for q in rows)
        for old,raw,y,ink,ring,l,r,offset,seq in rows:
            if l<=left+2:
                lanes[pen,paper,shade,phase,left,raw[:,:left].tobytes()].append((old,raw,y,ink,ring,l,r,offset,seq))
    for (pen,paper,shade,_,left,_),group in lanes.items():
        if len(group)<4:continue
        for old,raw,y,ink,ring,l,r,offset,seq in group:
            width=r-l
            backdrop=np.full((16,width),paper,np.uint8)
            ink_here=ink[:,l:r]
            ring_here=ring[:,l:r].copy()
            # The right margin is separately witnessed paper. A narrow left edge
            # may carry a repeated marker which must be inferred from other lanes.
            for j,x in ((j,x) for j in range(16) for x in range(l,min(left+2,r))):
                witnesses={int(other[j,x]) for other_old,other,_,fg,band,*_ in group if other_old is not old and (
                    not (fg|band)[j,x] or other[j,x] not in (pen,shade,paper))}
                if len(witnesses)!=1:break
                backdrop[j,x-l]=next(iter(witnesses))
            else:
                mark=(backdrop!=paper)&(backdrop!=shade)
                ring_here&=~mark
                expected=np.where(ink_here,pen,np.where(ring_here,shade,backdrop))
                if not np.array_equal(raw[:,l:r],expected):continue
                if not (mark.any() or (backdrop==shade).any()):continue
                if any(o is not old and y<o['y']+o['height'] and o['y']<y+16 and l<o['x']+o['width'] and o['x']<r for o in prior):continue
                cuts=[0,*[offset+x-l for _,x,_ in seq[1:]],width]
                if min(np.diff(cuts))<=0:continue
                letters=[(c,i,j-i) for (c,_,_),i,j in zip(seq,cuts,cuts[1:])]
                q=_small_bitmap_region(a,palette,(),_sample_styles,l,y,width,16,ink_here,backdrop,letters,shade,12,[l,y,r,y+16],'left',ring_here)
                q.pop('font_size',None);q.pop('shadow_palette',None)
                if len(q['styles'])!=1:continue
                q.update(outline=8,source_default_style=next(iter(q['styles'])))
                protected=mark|((backdrop!=paper)&~ink_here&~ring_here)
                q['preserved_pixels']=[[int(xx),int(yy)] for yy,xx in zip(*np.where(protected))]
                changes[id(old)]=q
    return [changes.get(id(old),old) for old in prior]
