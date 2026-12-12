"""Complete captions, compact lists and aligned text on solid panels."""

import re
import unicodedata
import zlib
from collections import Counter, defaultdict

import numpy as np

from core.engines.rm_small_text import _region as _small_bitmap_region
from core.engines.rm_small_text import cardinal_outline
from core.utils.text_processing import has_japanese_letters

from .bitmap import (
    COLOR,
    _cast_shadow,
    _geometry,
    _ink_runs,
    _pack_mask,
    _pack_pixels,
    _plain_lines,
    _sample_styles,
    _shift_ink,
    _spaced_line,
    _styled_lines,
    _unpack_mask,
    _unpack_pixels,
)
from .menus import _unshaded_fill
from .outlines import _bold_line


def _observed_row_inks(a, old):
    """Group established rows by an ink color verified against their source mask."""
    families = defaultdict(list)
    for r in old:
        size = r.get('font_size', 12)
        if size not in (10, 12) or r.get('scale', 1) != 1 or r.get('frame') or (len(r.get('advances', ())) != 1) or (not r.get('ink')):
            continue
        x, y, w, h = (r[k] for k in ('x', 'y', 'width', 'height'))
        c = r.get('clip_top', 0)
        if c + h > 16 or min(x, y) < 0 or w <= 0 or (h <= 0) or (x + w > a.shape[1]) or (y + h > a.shape[0]):
            continue
        mask = _unpack_mask(r['ink'], count=16 * w).reshape(16, w)[c:c + h].astype(bool)
        if not mask.any():
            continue
        source = a[y:y + h, x:x + w][mask]
        i, n = Counter(map(int, source)).most_common(1)[0]
        if n == len(source):
            families[size, i].append(r)
    return families


def _proved_source_rows(a, palette, old, decode):
    """Propose exact cells only on a source band tied to an established row."""
    h, w = a.shape
    bg = int(np.bincount(a.ravel()).argmax())
    if np.count_nonzero(a == bg) * 2 < a.size:
        return []
    r = []
    for (size, ink_color), anchors in _observed_row_inks(a, old).items():
        # Equal ink on a different paper does not establish a continuation
        # (e.g. a form caption beside a white text field).
        anchors = [q for q in anchors if np.count_nonzero(
            a[q["y"]:q["y"]+q["height"], q["x"]:q["x"]+q["width"]] == bg
        ) * 2 >= q["width"] * q["height"]]
        if len(anchors) < 2 or len({q['y'] for q in anchors}) < 2 or ink_color == bg:
            continue
        ink = a == ink_color
        if not ink.any():
            continue
        span0 = np.flatnonzero(ink.any(0))
        lanes = np.split(span0, np.flatnonzero(np.diff(span0) >= size) + 1)
        for ax in lanes:
            x0, x1 = (int(ax[0]), int(ax[-1]) + 1)
            pool = [q for q in anchors if x0 - 2 <= q['x'] and q['x'] + q['width'] <= x1 + 4]
            if len(pool) < 2 or len({q['y'] for q in pool}) < 2:
                continue
            lane = ink[:, x0:x1]
            yy = _ink_runs(lane.any(1))
            yy = [(int(y), int(z)) for y, z in yy if 5 <= z - y <= size]
            if len(yy) < 3:
                continue
            pitch = Counter((q[0] - p[0] for p, q in zip(yy, yy[1:]) if size <= q[0] - p[0] <= 2 * size))
            if not pitch or pitch.most_common(1)[0][1] < 2:
                continue
            step = pitch.most_common(1)[0][0]
            # A matching interval elsewhere does not establish this line's phase.
            anchored = {i for i, (y, z) in enumerate(yy) if any((abs(q['y'] - y) <= 2 and q['y'] + q['height'] >= z - 2 for q in pool))}
            for i, (y, z) in enumerate(yy):
                nearby = {i}
                todo = [i]
                while todo:
                    at = todo.pop()
                    for j in (at - 1, at + 1):
                        if not 0 <= j < len(yy) or j in nearby:
                            continue
                        d = abs(yy[j][0] - yy[at][0])
                        if min(abs(d - step), abs(d - 2 * step)) <= 1:
                            nearby.add(j)
                            todo.append(j)
                if not nearby & anchored:
                    continue
                sub = lane[y:z]
                cols = np.flatnonzero(sub.any(0))
                x = x0 + int(cols[0])
                v = x0 + int(cols[-1]) + 1
                if any((x < u['x'] + u['width'] and u['x'] < v and (y < u['y'] + u['height']) and (u['y'] < z) for u in old)):
                    continue
                area = a[y:z, x:v]
                if not np.all((area == bg) | (area == ink_color)):
                    continue
                result = decode(area == ink_color, size)
                if result and has_japanese_letters(result):
                    r.append(dict(x=x, y=y, r=v, b=z, text=result, size=size, color=int(ink_color), anchors=len(pool), columns=len(lanes)))
    return r


def _recover_proved_source_rows(a, palette, tables, profiles, bearings, regions):
    if len(regions) < 2 or not any((r.get('font_size', 12) in (10, 12) for r in regions)):
        return []
    from core.engines import rm_small_text as small_text

    exact = {}

    def decoded(ink, size):
        h = len(ink)
        reads = {}
        for t in range(11 - h if size == 10 else 17 - h):
            q = np.pad(ink, ((t, size - h - t if size == 10 else 16 - h - t), (0, 0)))
            variants = (small_text._decode_tight_ten(tuple(map(int, small_text._tight_ten_columns(q))), small_text._tight_ten_shapes()),) if size == 10 else (bearings.decode_cells(q, p0) for p0 in profiles)
            for seq in variants:
                if seq:
                    reads[''.join((g[0] for g in seq))] = seq
        if len(reads) != 1:
            return None
        text = next(iter(reads))
        exact[size, ink.tobytes()] = reads[text]
        return text
    items = _proved_source_rows(a, palette, regions, decoded)
    if not items:
        return []
    bg = int(np.bincount(a.ravel()).argmax())
    H, W = a.shape
    added = []
    for v in items:
        x, y, right, bottom, size, ink_color = (v[k] for k in ('x', 'y', 'r', 'b', 'size', 'color'))
        ink = a[y:bottom, x:right] == ink_color
        letters = exact[size, ink.tobytes()]
        # Keep erasure inside the proven ink; allow drawing only over adjacent fill.
        limit_right = right
        for q in range(right, min(W, right + 2 * size)):
            if np.any(a[y:bottom, q] != bg):
                break
            limit_right = q + 1
        bot = bottom + int(bottom < H and np.all(a[bottom, x:limit_right] == bg))
        bound = [x, y, limit_right, bot]
        r = _small_bitmap_region(a, palette, tables, _sample_styles, x, y, right - x, bottom - y, ink, bg, list(letters), None, size, bound, 'left', np.zeros_like(ink))
        if size == 12:
            r.pop('font_size', None)
        added.append(r)
    return added


def _packed_cast_rows(a, palette, tables, bearings, prior):
    """Join fragmented short labels only when every stroke and cast is witnessed."""
    h, w = a.shape
    if not (25 <= h <= 64 and 48 <= w <= 640 and len(prior) >= 3
            and any(r.get("uncertain") for r in prior)
            and all(r.get("kind") == "fixed" for r in prior)):
        return []
    bg = int(a[0, 0])
    if not all(np.all(edge == bg) for edge in (a[0], a[-1], a[:, 0], a[:, -1])):
        return []
    colors, counts = np.unique(a, return_counts=True)
    if len(colors) < 4 or np.count_nonzero(a == bg) * 3 < 2 * a.size:
        return []
    shades = [int(c) for c, n in zip(colors, counts) if c != bg
              and n >= 30 and palette[c].max() <= 64]
    proofs = []
    for shade in shades:
        ink = (a != bg) & (a != shade)
        cast = _cast_shadow(ink)
        if not np.array_equal(cast, a == shade):
            continue
        bands = _ink_runs(ink.any(1))
        if not 2 <= len(bands) < len(prior) or np.any(bands[:, 1]-bands[:, 0] > 12):
            continue
        pitches = np.diff(bands[:, 0])
        pitch = int(pitches[0])
        if not 12 <= pitch <= 15 or np.any(pitches != pitch):
            continue
        # Both baselines must admit the same exact glyph phase.
        for lead in range(1, 4):
            result = []
            for index, (first, end) in enumerate(bands):
                y = int(first) - lead
                height = pitch if index+1 < len(bands) else min(16, h-y)
                if y < 0 or end > y+height:
                    break
                physical = ink[y:y+height]
                if physical[:lead].any():
                    break
                match = _spaced_line(np.pad(physical, ((0, 16-height), (0, 0))), bearings.strokes)
                if not match:
                    break
                x, line = match
                width = max(dx + step for _, dx, step in line)
                if (sum(has_japanese_letters(ch) for ch, _, _ in line) < 4
                        or any(step != 12 for _, _, step in line) or x+width > w):
                    break
                box = [x, y, x+width, y+height]
                region = _small_bitmap_region(
                    a, palette, tables, _sample_styles, x, y, width, height,
                    physical[:, x:x+width], bg, line, shade, 12, box, "left",
                    cast[y:y+height, x:x+width],
                )
                region.pop("font_size", None)
                region["preserve_right_margin"] = True
                if region["atlas"] is None and len(region["styles"]) == 1:
                    region["source_default_style"] = next(iter(region["styles"]))
                result.append(region)
            if len(result) != len(bands) or len({r["x"] for r in result}) != 1:
                continue
            covered = np.zeros_like(ink)
            for row in result:
                l, t, r, b = row["limits"]
                covered[t:b, l:r] = True
            if np.any((ink | cast) & ~covered):
                continue
            # Do not replace an accepted read unless its literal glyphs are
            # contained on the same proved physical line.
            if any(not any(
                row["y"] <= old["y"] + min(3, old["height"]//2) < row["y"] + row["height"]
                and row["x"] <= old["x"] < row["x"] + row["width"]
                and COLOR.sub("", old["text"]) in COLOR.sub("", row["text"])
                for row in result) for old in prior if not old.get("uncertain")):
                continue
            proofs.append(result)
    return proofs[0] if len(proofs) == 1 else []


def _witnessed_packed_prose(a, palette, tables, profiles, bearings, existing):
    """Recover complete text pairs that share a demonstrated compact line pitch."""
    h, w = a.shape
    if not (72 <= h <= 960 and 96 <= w <= 640 and len(existing) >= 2):
        return []
    counts = np.bincount(a.ravel())
    bg = int(counts.argmax())
    if counts[bg] * 4 < a.size * 3:
        return []
    rows = {}
    for (size, color), anchors in _observed_row_inks(a, existing).items():
        if size != 12 or color == bg or len(anchors) < 2:
            continue
        if np.abs(palette[bg].astype(int) - palette[color]).max() < 128:
            continue
        ink = a == color
        bands = _ink_runs(ink.any(1))
        pairs = []
        for (y, end), (z, after) in zip(bands, bands[1:]):
            if not (10 <= end-y <= 12 and 10 <= after-z <= 12 and 12 <= z-y <= 14 and z-end <= 2):
                continue
            pair = []
            pitch = int(z-y)
            for y, end in ((y,end),(z,after)):
                xs = np.flatnonzero(ink[y:end].any(0))
                x, edge = int(xs[0]), int(xs[-1]+1)
                bb = min(h, int(y)+pitch)
                if edge-x < 42 or end > bb or np.any(ink[end:bb]):
                    break
                visible = a[y:bb, x:edge]
                if not np.isin(visible, (bg,color)).all():
                    break
                overlaps = [r for r in existing if r["x"] < edge and x < r["x"]+r["width"]
                            and r["y"] < bb and y < r["y"]+r["height"]]
                witnessed = any(r in anchors and abs(r["x"]-x) <= 2 and abs(r["y"]-y) <= 2
                                and abs(r["x"]+r["width"]-edge) <= 2 for r in overlaps)
                pair.append((int(y),bb,x,edge,witnessed,bool(overlaps)))
            if len(pair) == 2 and abs(pair[0][2]-pair[1][2]) <= 1:
                pairs.append((pitch,pair))
        witnessed = {(pitch,pair[0][2]) for pitch,pair in pairs if all(v[4] for v in pair)}
        for pitch,pair in pairs:
            if (pitch,pair[0][2]) not in witnessed or any(v[5] for v in pair):
                continue
            picks = []
            for y,bottom,x,edge,_,_ in pair:
                mask = ink[y:bottom, x:edge]
                occupied = np.flatnonzero(mask.any(1))
                glyphs = mask[:int(occupied[-1])+1]
                decoded = {}
                for pad in range(17-len(glyphs)):
                    face = np.pad(glyphs, ((pad,16-len(glyphs)-pad),(0,0)))
                    for offset in (0,1,2,3,4):
                        cells = np.pad(face, ((0,0),(0,offset)))
                        for profile in profiles:
                            seq = bearings.decode_cells(cells, profile)
                            if seq and all(0 <= left < edge-x for _,left,_ in seq):
                                decoded["".join(c for c,_,_ in seq),pad] = seq
                    tracked = bearings._decode_tracked(face,"strokes")
                    if tracked and not tracked[0] and all(0 <= left < edge-x for _,left,_ in tracked[1]):
                        seq = tracked[1]
                        decoded["".join(c for c,_,_ in seq),pad] = seq
                if len(decoded)!=1:
                    break
                (text,pad), seq = decoded.popitem()
                if sum(has_japanese_letters(c) for c in text) < 5:
                    break
                right = edge
                while right < w and np.all(a[y:bottom,right] == bg):
                    right += 1
                bounds = [x,y,right,bottom]
                out = _small_bitmap_region(a,palette,tables,_sample_styles,x,y,edge-x,bottom-y,
                                           mask,bg,list(seq),None,12,bounds,"left")
                out.pop("font_size",None)
                if out["atlas"] is None and len(out["styles"]) == 1:
                    out["source_default_style"] = next(iter(out["styles"]))
                picks.append((pad,out))
            if len(picks)==2 and picks[0][0]==picks[1][0]:
                # Consecutive witnessed pairs may share their middle row.
                for _, out in picks:
                    rows.setdefault((out["x"], out["y"]), out)
    return list(rows.values())


def _recover_compact_caption_body(a,palette,bearings,prior):
    """Replace fragmented body lines by one proved compact paragraph."""
    h,w=a.shape
    if not (160<=w<=480 and 90<=h<=300 and 5<=len(prior)<=28):
        return prior
    bg=int(a[0,0])
    if (a==bg).sum()*5<4*a.size:
        return prior
    heads=[q for q in prior if q.get("kind")=="fixed" and q["height"]==16 and q.get("shadow") is not None
           and not q.get("clip_top") and q["y"]<h//2 and q["width"]<w//2
           and abs(2*q["x"]+q["width"]-w)<=20]
    for head in heads:
        top=head["y"]+head["height"]
        shade=int(head["shadow"])
        if shade==bg or top+36>h:
            continue
        banner=a[top-16:top]
        banner_ink=(banner!=bg)&(banner!=shade)
        banner_shadow = _cast_shadow(banner_ink)
        check=_spaced_line(banner_ink,bearings.strokes)
        if (not check or not np.array_equal(banner_shadow,banner==shade)
                or ''.join(c for c,_,_ in check[1])!=COLOR.sub("",head["text"])):
            continue
        remaining=a[top:]
        mark=(remaining!=bg)&(remaining!=shade)
        segments=_ink_runs(mark.any(1))
        if len(segments)<3 or segments[0][0]!=0:
            continue
        pitch=int(segments[1][0])
        if not 12<=pitch<=14:
            continue
        count=0
        for i,(s,t) in enumerate(segments[:8]):
            if s!=i*pitch or not (9<=t-s<=pitch-1):
                break
            count+=1
        if not 3<=count<=7:
            continue
        bottom=top+count*pitch
        if bottom>h:
            continue
        body=[q for q in prior if top<=q["y"] and q["y"]+q["height"]<=bottom]
        if len(body)<=count or not all(q.get("kind")=="fixed" and q.get("shadow")==shade
                         and q.get("ink") and not q.get("frame") for q in body):
            continue
        if any(q not in body and q["y"]<bottom and q["y"]+q["height"]>top for q in prior):
            continue
        raw=a[top:bottom]
        ink=(raw!=bg)&(raw!=shade)
        cast=raw==shade
        options=[]
        for lead in range(1,min(3,16-pitch)+1):
            pieces=[]
            for i in range(count):
                local=raw[i*pitch:(i+1)*pitch]
                pen=ink[i*pitch:(i+1)*pitch]
                stroke=cast[i*pitch:(i+1)*pitch]
                seen = _cast_shadow(pen)
                if not np.array_equal(stroke,seen):
                    break
                masked=np.pad(pen,((lead,16-pitch-lead),(0,0)))
                got=_spaced_line(masked,bearings.strokes)
                if not got:
                    break
                start,line=got
                extent=np.flatnonzero((pen|stroke).any(0))
                low=min(start,int(extent[0]));high=max(start+line[-1][1]+line[-1][2],int(extent[-1])+1)
                if high>w or abs(low+high-(2*head["x"]+head["width"]))>20 or sum(has_japanese_letters(c) for c,_,_ in line)<5:
                    break
                if any(len(np.unique(rr[pp]))>1 for rr,pp in zip(local,pen)):
                    break
                pieces.append((start,line,low,high,local,pen,stroke))
            if len(pieces)==count:
                options.append((lead,pieces))
        if len(options)!=1:
            continue
        for q in body:
            x,y,ww,hh=(q[k] for k in ("x","y","width","height"))
            clip=q.get("clip_top",0)
            if not 0<=clip<=16-hh:
                break
            patch=_unpack_mask(q["ink"], count=16*ww).reshape(16,ww)[clip:clip+hh].astype(bool)
            if not patch.any() or np.any(patch&~ink[y-top:y-top+hh,x:x+ww]):
                break
        else:
            lead,pieces=options[0]
            left=min(z[2] for z in pieces);right=max(z[3] for z in pieces)
            layers=[];inks=[];shadows=[];lines=[]
            for start,line,low,high,tile,pi,sh in pieces:
                q=np.s_[:,left:right]
                pads=((lead,16-lead-pitch),(0,0))
                layers.append(np.pad(tile[q],pads,constant_values=bg))
                inks.append(np.pad(pi[q],pads))
                shadows.append(np.pad(sh[q],pads))
                cuts=[0,*[start+dx-left for _,dx,_ in line[1:]],high-left]
                if any(x>=y for x,y in zip(cuts,cuts[1:])):
                    break
                lines.append([(c,x,y-x) for (c,_,_),x,y in zip(line,cuts,cuts[1:])])
            if len(lines)!=count:
                continue
            layer=np.vstack(layers)
            ii=np.vstack(inks)
            ss=np.vstack(shadows)
            r=_sample_styles((0,0,right-left,count,lines,ii,np.full((16*count,1),bg,np.uint8),shade,None),
                layer,palette,())
            if len(r["styles"])!=1:
                continue
            bounds=[left,top,right,bottom]
            r.update(x=left,y=top,height=bottom-top,clip_top=lead,row_pitch=pitch,kind="fixed",limits=bounds,
                    placement={"align":"center","bounds":bounds.copy()},
                    source_shadow=_pack_mask(ss),
                    source_shadow_colors=_pack_pixels(layer[ss]),
                    source_default_style=next(iter(r["styles"])))
            remove={id(q) for q in body}
            return [q for q in prior if id(q) not in remove]+[r]
    return prior


def _complete_centered_flat_fragment(a, palette, bearings, prior):
    """Use existing centered lines to recover a clipped line on a solid card."""
    h, w = a.shape
    if not (4 <= len(prior) <= 32 and 96 <= h <= 640 and 96 <= w <= 640):
        return prior
    fragments = [r for r in prior if r.get("uncertain") and r.get("kind") == "fixed"
                 and not r.get("frame") and r.get("ink") and r.get("shadow") is None
                 and 4 <= r["width"] <= 18 and r["height"] <= 16]
    if not fragments:
        return prior
    colors, counts = np.unique(a,return_counts=True)
    if len(colors) != 2 or counts.max()*5 < a.size*4:
        return prior
    bg, fg = colors[np.argsort(counts)[::-1]]
    if np.abs(palette[fg].astype(int) - palette[bg]).max() < 128:
        return prior
    ink = a == fg
    bands = _ink_runs(ink.any(1))
    anchors = [r for r in prior if r.get("kind") == "fixed" and not r.get("uncertain")
               and r.get("shadow") is None and "placement" in r
               and r["placement"].get("align") == "center"
               and len(r["advances"]) == 1 and not r.get("frame")]
    result = {}
    for old in fragments:
        x, y, ow, oh = (old[k] for k in ("x","y","width","height"))
        clip = old.get("clip_top",0)
        if clip + oh > 16:
            continue
        raw = _unpack_pixels(old["ink"])
        mask = np.unpackbits(raw,count=16*ow).reshape(16,ow)[clip:clip+oh].astype(bool)
        yy = np.flatnonzero(mask.any(1)) + y
        family = [r for r in anchors if abs(r["y"]-y) <= 80]
        if yy.size == 0 or len(family) < 3:
            continue
        bounds = [r["placement"]["bounds"] for r in family]
        left = max(q[0] for q in bounds)
        right = min(q[2] for q in bounds)
        if (right-left<24 or left-min(q[0] for q in bounds)>2
                or max(q[2] for q in bounds)-right>2):
            continue
        for t, b in bands:
            t,b = int(t),int(b)
            if not (t <= yy.min() <= yy.max() < b and 9 <= b-t <= 12 and t+12<=h):
                continue
            if not np.array_equal(mask, ink[y:y+oh,x:x+ow] & ((np.arange(y,y+oh)[:,None]>=t)&(np.arange(y,y+oh)[:,None]<b))):
                continue
            _,xx2 = np.where(ink[t:b])
            l,e = int(xx2.min()),int(xx2.max())+1
            if not (left <= l < e <= right and abs(l+e-left-right)<=4
                    and e-l >= 3*ow and np.all(a[b:t+12] == bg)):
                continue
            q1,q2 = max(left,l-3),min(right,e+4)
            candidates = {}
            for pad in range(17-(b-t)):
                row = np.pad(ink[t:b,q1:q2],((pad,16-(b-t)-pad),(0,0)))
                match = _spaced_line(row,bearings.strokes)
                if not match:
                    continue
                offset,chars = match
                gx = q1+offset
                size = max(i+k for _,i,k in chars)
                if left<=gx<=l and e<=gx+size<=right:
                    candidates[gx,size,tuple(chars),pad] = row
            if len(candidates)!=1:
                continue
            gx,size,chars,_ = next(iter(candidates))
            text = "".join(c for c,_,_ in chars)
            if (COLOR.sub("",old["text"]) not in text
                    or sum(has_japanese_letters(c) for c in text) < 3
                    or any(r is not old and r["x"] < right and left < r["x"]+r["width"]
                           and r["y"] < t+12 and t < r["y"]+r["height"] for r in prior)):
                continue
            mask2 = ink[t:t+12,gx:gx+size]
            r = _small_bitmap_region(a,palette,(),_sample_styles,gx,t,size,12,
                                      mask2,bg,list(chars),None,12,[left,t,right,t+12],
                                      "center",np.zeros_like(mask2))
            r.pop("font_size",None)
            if r["atlas"] is None and len(r["styles"])==1:
                r["source_default_style"] = next(iter(r["styles"]))
            result[id(old)] = r
    return [result.get(id(r),r) for r in prior] if result else prior


def _reconcile_centered_caption_gap(a,palette,bearings,prior):
    """Rejoin exact fragmented prose between two fully witnessed caption lines."""
    h,w=a.shape
    if not (200<=w<=480 and 120<=h<=320 and 5<=len(prior)<=16):
        return prior
    bg=int(a[0,0])
    if (a==bg).sum()*5<4*a.size:
        return prior
    anchors=sorted((r for r in prior if r.get("kind")=="fixed" and r["height"]==16
                    and not r.get("uncertain") and r.get("shadow") is not None
                    and r.get("placement",{}).get("align")=="center"
                    and not r.get("frame") and not r.get("clip_top")),key=lambda r:r["y"])
    for first,last in zip(anchors,anchors[1:]):
        y=first["y"]+16
        bottom=last["y"]
        pitch=bottom-y
        shade=first["shadow"]
        if not 13<=pitch<=16 or last["shadow"]!=shade or shade==bg:
            continue
        if not all(abs(2*q["x"]+q["width"]-w)<=12 for q in (first,last)):
            continue
        middle=[q for q in prior if y<=q["y"] and q["y"]+q["height"]<=bottom]
        if len(middle)<3 or min(q["width"] for q in middle)>8:
            continue
        if any(q.get("shadow")!=shade or not q.get("ink") or q.get("frame")
               or q.get("kind")!="fixed" or "placement" in q for q in middle):
            continue
        raw=a[y:bottom]
        ink=(raw!=bg)&(raw!=shade)
        cast=raw==shade
        expected=np.zeros_like(ink);expected[1:,1:]=ink[:-1,:-1]&~ink[1:,1:]
        if not np.array_equal(cast,expected) or not cast.any():
            continue
        if any(np.unique(row[m]).size>1 for row,m in zip(raw,ink)):
            continue
        for q in middle:
            x,t,ww,hh=(q[k] for k in ("x","y","width","height"))
            clip=q.get("clip_top",0)
            if not 0<=clip<=16-hh:
                break
            old=_unpack_mask(q["ink"], count=16*ww).reshape(16,ww)[clip:clip+hh].astype(bool)
            if not old.any() or (old&~ink[t-y:t-y+hh,x:x+ww]).any():
                break
        else:
            got=_spaced_line(np.pad(ink,((0,16-pitch),(0,0))),bearings.strokes)
            if not got:
                continue
            l,line=got
            width=max(line[-1][1]+line[-1][2],int(np.flatnonzero((ink|cast).any(0))[-1])+1-l)
            if not (2*width>=w and l+width<=w and abs(2*l+width-w)<=8
                    and sum(has_japanese_letters(ch) for ch,_,_ in line)>=8):
                continue
            if (ink|cast)[:,:l].any() or (ink|cast)[:,l+width:].any():
                continue
            bounds=[0,y,w,bottom]
            r=_small_bitmap_region(a,palette,(),_sample_styles,l,y,width,pitch,ink[:,l:l+width],
                   bg,line,shade,12,bounds,"center",cast[:,l:l+width])
            r.pop("font_size",None)
            if len(r.get("styles",()))!=1:
                continue
            r.update(source_default_style=next(iter(r["styles"])),preserve_right_margin=True)
            remove={id(q) for q in middle}
            return [q for q in prior if id(q) not in remove]+[r]
    return prior


def _complete_spaced_caption_lead(a, palette, bearings, regions):
    """Extend a proven clipped caption without erasing the prior line's pixels."""
    companions = defaultdict(dict)
    for q in regions:
        if (q.get("kind")=="fixed" and q.get("shadow") is not None and q.get("ink")
                and q["height"]==16 and q["width"]>=72 and not q.get("frame")
                and not q.get("clip_top") and not q.get("clip_bottom")):
            companions[q["x"],q["shadow"]][q["y"]]=q
    for (left,shade), rows in companions.items():
        for y,old in sorted(rows.items()):
            if y<max(2,a.shape[0]//2) or not old.get("uncertain") or not 8<=left<=a.shape[1]//3:
                continue
            pitch_choices=[s for s in range(17,25) if y+s in rows and y+2*s in rows]
            if len(pitch_choices)!=1:
                continue
            pitch=pitch_choices[0]
            raw=a[y:y+16,left:]
            bg=int(raw[-1,0])
            if bg==shade or not (raw[-1]==bg).all() or not (a[y:y+16,left-8:left]==bg).all():
                continue
            pen=(raw!=bg)&(raw!=shade)
            if not pen[0].any() or pen[1].any() or pen[0,:old["width"]].any():
                continue
            above=a[y-1,left:]
            upper=pen[0].copy()
            pen[:2]=False
            cast = _cast_shadow(pen)
            if not (raw[cast]==shade).all():
                continue
            extra=(raw!=bg)&~(pen|cast)
            if not 4<=extra.sum()<=40 or extra[2:].any() or extra[:,:old["width"]].any():
                continue
            guessed=np.zeros_like(extra)
            guessed[0,1:]=(above[:-1]!=bg)&(above[:-1]!=shade)
            guessed[0]&=~upper
            guessed[1,1:]=upper[:-1]
            if not np.array_equal(guessed, extra&~np.pad(upper[None,:],((0,15),(0,0)))) or not (raw[guessed]==shade).all():
                continue
            basic=_unpack_mask(old["ink"], count=16*old["width"]).reshape(16,-1).astype(bool)
            if not np.array_equal(pen[:,:old["width"]],basic):
                continue
            colors=[]
            for offset,row in enumerate(pen):
                values=np.unique(raw[offset,row])
                if len(values)>1:
                    break
                if not len(values):
                    continue
                for shift in (pitch,2*pitch):
                    r=rows[y+shift]
                    witness=a[y+shift+offset,left:left+r["width"]]
                    iv=np.unique(witness[(witness!=bg)&(witness!=shade)])
                    if len(iv)!=1 or iv[0]!=values[0]:
                        break
                else:
                    colors.append(values[0])
                    continue
                break
            else:
                if len(colors)<8:
                    continue
                got=_spaced_line(pen,bearings.strokes)
                if not got:
                    continue
                start,line=got
                before=COLOR.sub("",old["text"])
                reading=''.join(c for c,_,_ in line)
                if (start or not reading.startswith(before)
                        or sum(has_japanese_letters(c) for c in reading[len(before):])<2):
                    continue
                width=max(line[-1][1]+line[-1][2],int(np.flatnonzero((pen|cast|extra).any(0))[-1])+1)
                if width>raw.shape[1] or width-old["width"]>96 or (a[y:y+16,left+width:left+width+4]!=bg).any():
                    continue
                b=[left,y,left+width,y+16]
                if any(q is not old and q["y"]<b[3] and q["y"]+q["height"]>y
                       and q["x"]<b[2] and q["x"]+q["width"]>left for q in regions):
                    continue
                ink,sh,keep=pen[:,:width],cast[:,:width],extra[:,:width]
                base=np.where(ink|sh,bg,raw[:,:width])
                repair=_small_bitmap_region(a,palette,(),_sample_styles,left,y,width,16,ink,base,line,shade,12,b,"left",sh)
                repair.pop("font_size",None)
                if len(repair["styles"])==1:
                    repair.update(preserved_pixels=[[int(x),int(t)] for t,x in np.argwhere(keep)],
                                  source_default_style=next(iter(repair["styles"])))
                    yield old,repair


def _complete_spaced_solid_caption(a, palette, bearings, regions):
    """Complete the next solid-fill caption lane only after two pixel witnesses."""
    h, w = a.shape
    if not (192 <= w <= 480 and 128 <= h <= 320) or len(regions) < 2:
        return []
    anchors = defaultdict(list)
    for r in regions:
        if (r["height"] == 16 and r["width"] >= 72 and r.get("kind") == "fixed"
                and r.get("ink") and r.get("shadow") is not None and not r.get("frame")
                and not r.get("clip_top") and not r.get("clip_bottom")
                and r["y"] >= h//2 and 12 <= r["x"] <= w//3):
            anchors[r["x"], r["shadow"]].append(r)
    out = {}
    for (x, shade), same in anchors.items():
        same.sort(key=lambda r:r["y"])
        for first, second in zip(same,same[1:]):
            step=second["y"]-first["y"]
            y=second["y"]+step
            if not 17 <= step <= 24 or y+16 > h:
                continue
            if any(r["y"] < y+16 and y < r["y"]+r["height"]
                   and r["x"] + r["width"] > x for r in regions):
                continue
            a0=a[first["y"]:first["y"]+16,x:x+first["width"]]
            a1=a[second["y"]:second["y"]+16,x:x+second["width"]]
            raw=a[y:y+16,x:]
            bg=int(np.bincount(raw[:2].ravel()).argmax())
            if bg==shade or not (raw[:2]==bg).all():
                continue
            if not all((a[y+i, x-8:x]==bg).all() for i in range(16)):
                continue
            if not all(np.count_nonzero(v==bg)>=v.size//2 for v in (a0,a1)):
                continue
            pal=palette.astype(np.int16)
            saw=[]
            for reg,source in ((first,a0),(second,a1)):
                ink=_unpack_mask(reg["ink"])
                ink=ink[:source.size].reshape(source.shape).astype(bool)
                shade_present=(source==shade)&~ink
                cast = _cast_shadow(ink)
                if (np.any(ink&(source==shade)) or np.any(ink&(source==bg))
                            or not np.array_equal(cast[2:],shade_present[2:])):
                    break
                row_colors=[np.unique(row[marks]) for row,marks in zip(source,ink)]
                if any(len(c)>1 for c in row_colors):
                    break
                saw.append(row_colors)
            if len(saw)!=2:
                continue
            linked=[u[0] if len(u)==len(v)==1 and u[0]==v[0] else -1 for u,v in zip(*saw)]
            if sum(k>=0 for k in linked)<8:
                continue
            content=np.flatnonzero((raw!=bg).any(0))
            if not content.size:
                continue
            if content[-1]>=raw.shape[1]-12:
                # Only a tiny independently painted corner mark may be omitted.
                gaps=np.flatnonzero(np.diff(content)>=14)
                if gaps.size:
                    ix=int(gaps[-1])+1
                    q=raw[:,int(content[ix]):]
                    mark=q!=bg
                    if (int(content[ix])>=raw.shape[1]-12 and 1<=mark.sum()<=24
                            and not mark[:-6].any()
                            and not np.any(np.isin(q[mark],[shade,*[k for k in linked if k>=0]]))):
                        raw=raw[:,:int(content[ix-1])+1]
            ink=(raw!=bg)&(raw!=shade)
            cast=raw==shade
            expected = _cast_shadow(ink)
            if not np.array_equal(cast,expected) or (raw==bg).sum()<raw.size//2:
                continue
            colors=[np.unique(row[marks]) for row,marks in zip(raw,ink)]
            if any(len(c)>1 or (len(c) and k>=0 and c[0]!=k) for c,k in zip(colors,linked)):
                continue
            if sum(len(c)>0 and k>=0 for c,k in zip(colors,linked))<8:
                continue
            if any(len(c) and k<0 and (pal[c[0]].max()<100 or min(np.abs(pal[c[0]]-pal[k1]).max() for k1 in linked if k1>=0)>32)
                   for c,k in zip(colors,linked)):
                continue
            got=_spaced_line(ink,bearings.strokes)
            if not got:
                continue
            start,line=got
            if start!=0 or sum(has_japanese_letters(ch) for ch,_,_ in line)<5:
                continue
            width=max(line[-1][1]+line[-1][2],int(np.flatnonzero((ink|cast).any(0))[-1])+1)
            if width>raw.shape[1]:
                continue
            bounds=[x,y,x+width,y+16]
            # The indexed original, not a near-matching System atlas,
            # owns the exact gradient and its colors for writing back.
            r = _small_bitmap_region(
                a, palette, (), _sample_styles, x, y, width, 16, ink[:, :width],
                np.full((16, width), bg, np.uint8), line, shade, 12, bounds, "left", cast[:, :width])
            r.pop("font_size",None)
            if len(r.get("styles", ())) != 1:
                continue
            r["source_default_style"]=next(iter(r["styles"]))
            out[x,y]=r
    return list(out.values())


def _centered_plain_doublets(a, palette, bearings, prior, transparency):
    """Keep a blank paragraph separator while joining the short lines beside it."""
    height,width=a.shape
    if len(prior)!=4 or not (96<=height<=512 and 160<=width<=640):
        return []
    colors,counts=np.unique(a,return_counts=True)
    if len(colors)!=2 or counts.max()<.88*a.size:
        return []
    bg=int(colors[counts.argmax()])
    pen=int(colors[counts.argmin()])
    if (palette[bg].max()>32 or palette[pen].min()<210
            or (transparency is not None and transparency!=bg)):
        return []
    ink=a==pen
    bands=_ink_runs(ink.any(1))
    if len(bands)!=4:
        return []
    rows=[]
    for (first,last),old in zip(bands,sorted(prior,key=lambda r:r["y"])):
        first,last=int(first),int(last)
        if not 8<=last-first<=13:
            return []
        sample=ink[first:last]
        reads={}
        original="".join(_plain_lines(_styled_lines(old["text"])))
        for pad in range(17-last+first):
            mask=np.pad(sample,((pad,16-last+first-pad),(0,0)))
            if hit:=_spaced_line(mask,bearings.strokes,compact=True):
                x,seq=hit
                end=x+max(dx+step for _,dx,step in seq)
                if (abs(x+end-width)<=10 and 0<=x<end<=width
                        and "".join(c for c,_,_ in seq)==original):
                    reads[(first-pad,x,tuple(seq))]=(first-pad,x,end,seq,mask)
        if len(reads)!=1:
            return []
        rows.append(next(iter(reads.values())))
    ys=[r[0] for r in rows]
    pitch=ys[1]-ys[0]
    if not 11<=pitch<=15 or ys[3]-ys[2]!=pitch or ys[2]-ys[1]!=2*pitch:
        return []
    if ys[0]<0 or ys[-1]+16>height:
        return []
    paragraphs=[]
    for first,second in (rows[:2],rows[2:]):
        lx=min(first[1],second[1])
        rx=max(first[2],second[2])
        y0,y1=first[0],second[0]+16
        parts=[]
        for _,x,_,seq,_ in (first,second):
            lead=[(" ",0,x-lx)] if x>lx else []
            parts.append(lead+[(ch,dx+x-lx,step) for ch,dx,step in seq])
        mask=np.concatenate((first[-1][:,lx:rx],second[-1][:,lx:rx]))
        backing=np.full((32,1),bg,np.uint8)
        source=np.where(mask,pen,bg).astype(np.uint8)
        p=_sample_styles((0,0,rx-lx,2,parts,mask,backing,None,None),source,palette,())
        if len(p["styles"])!=1:
            return []
        bounds=[lx,y0,rx,y1]
        p.update(x=lx,y=y0,height=y1-y0,kind="fixed",limits=bounds,row_pitch=pitch,
                 source_baselines=[0,pitch],source_default_style=next(iter(p["styles"])),
                 source_background=_pack_pixels(np.full((y1-y0,1),bg,np.uint8)),
                 placement={"align":"center","bounds":bounds.copy()})
        paragraphs.append(p)
    return paragraphs


def _centered_cardinal_paragraph(a, palette, bearings, prior, transparency):
    """Read a centered paragraph only when every painted line is witnessed."""
    height,width=a.shape
    if not (96 <= height <= 512 and 160 <= width <= 640 and prior):
        return None
    colors,counts=np.unique(a,return_counts=True)
    if len(colors)!=3 or counts.max()<.64*a.size:
        return None
    paper=int(colors[counts.argmax()])
    if transparency is not None and transparency!=paper:
        return None
    others=sorted((int(i) for i in colors if i!=paper),key=lambda i:int(palette[i].sum()))
    edge,pen=others
    if (palette[paper].max()>40 or palette[pen].min()<210 or palette[edge].max()>160):
        return None
    ink=a==pen
    ring=a==edge
    expected=cardinal_outline(ink)
    if (ring & ~expected).any():
        return None
    bands=_ink_runs(ink.any(1))
    if not 5<=len(bands)<=18:
        return None
    rows=[]
    for first,last in bands:
        first,last=int(first),int(last)
        if not 8<=last-first<=13:
            return None
        if (expected[first-1:last+1]&~ring[first-1:last+1]).sum()>1:
            return None
        reads={}
        for y in range(max(0,last-16),min(first,height-16)+1):
            layer=ink[y:y+16]
            if layer.sum()!=ink[first:last].sum():
                continue
            if found:=_spaced_line(layer,bearings.strokes,compact=True):
                start,seq=found
                text="".join(c for c,_,_ in seq)
                right=start+max(x+step for _,x,step in seq)
                if (sum(has_japanese_letters(c) for c in text)>=4 and 1<=start<right<width-1
                        and abs(start+right-width)<=12
                        and not layer[:,:start].any() and not layer[:,right:].any()):
                    reads[(y,start,tuple(seq))]=(y,start,right,seq)
        if len(reads)!=1:
            return None
        rows.append(next(iter(reads.values())))
    pitch=rows[1][0]-rows[0][0]
    if not 17<=pitch<=24 or any(b[0]-a[0]!=pitch for a,b in zip(rows,rows[1:])):
        return None
    lx=min(x for _,x,_,_ in rows)-1
    rx=max(right for _,_,right,_ in rows)+1
    y0,y1=rows[0][0],rows[-1][0]+16
    if ring[:y0].any() or ring[y1:].any():
        return None
    local=[a[y:y+16,lx:rx] for y,_,_,_ in rows]
    # All color on the canvas must lie inside one of the exact source rows.
    if sum(int((z!=paper).sum()) for z in local)!=int((a!=paper).sum()):
        return None
    return _centered_outline_region(rows, local, palette, paper, pen, edge, pitch, lx, rx)


def _centered_outline_region(rows, local, palette, paper, pen, edge, pitch, lx, rx):
    y0, y1 = rows[0][0], rows[-1][0] + 16
    lines=[]
    for _,x,_,seq in rows:
        if pitch < 16:
            # Absorb the horizontal padding in the outside advances. It is
            # part of the source outline, not whitespace for the translator.
            cuts = [0, *(x-lx+col for _, col, _ in seq[1:]), rx-lx]
            lines.append([(c, l, r-l) for (c, _, _), l, r in zip(seq, cuts, cuts[1:])])
        else:
            begin=[(" ",0,x-lx)] if x>lx else []
            lines.append(begin+[(c,x-lx+col,w) for c,col,w in seq])
    raster=np.concatenate(local)
    edges=raster==edge
    base=np.full((len(raster),1),paper,np.uint8)
    region=_sample_styles((0,0,rx-lx,len(lines),lines,raster==pen,base,None,None), raster,palette,())
    if len(region["styles"])!=1:
        return None
    bounds=[lx,y0,rx,y1]
    region.update(x=lx,y=y0,height=y1-y0,row_pitch=pitch,
                  source_baselines=[i*pitch for i in range(len(lines))],
                  kind="fixed",limits=bounds,placement={"align":"center","bounds":bounds.copy()},
                  outline=True,shadow=edge,source_default_style=next(iter(region["styles"])),
                  source_shadow=_pack_mask(edges),
                  source_background=_pack_pixels(np.full((y1-y0,1),paper,np.uint8)))
    return region


def _centered_outline_blocks(a, palette, bearings, prior, transparency):
    """Read isolated paragraphs even when the sheet also contains an illustrated heading."""
    counts = np.bincount(a.ravel())
    colors = np.flatnonzero(counts)
    if len(colors) != 3:
        return prior
    paper = int(counts.argmax())
    if transparency is not None and transparency != paper:
        return prior
    edge, pen = sorted(map(int, colors[colors != paper]), key=lambda c: int(palette[c].sum()))
    if palette[pen].min() < 210 or palette[edge].max() > 72:
        return prior
    ink = a == pen
    groups = []
    for top, bottom in _ink_runs((a != paper).any(1)).tolist():
        # Consecutive 12 px cells can share one outline row. Prove every
        # non-background pixel before combining them into one editable area.
        if top < 1 or bottom + 2 > len(a) or (bottom-top) % 12 != 1:
            continue
        strip = ink[top:bottom]
        if strip[::12].any() or not np.array_equal(cardinal_outline(strip), a[top:bottom] == edge):
            continue
        rows, layers = [], []
        for y in range(top-1, bottom-2, 12):
            mask = np.pad(ink[y+2:y+13], ((2, 3), (0, 0)))
            hit = bearings._decode_tracked(mask, "strokes")
            if not hit:
                break
            x, seq = hit
            right = x + sum(advance for _, _, advance in seq)
            if (x < 1 or right >= a.shape[1] or abs(x + right - a.shape[1]) > 12
                    or sum(has_japanese_letters(c) for c, _, _ in seq) < 2):
                break
            rows.append((y, x, right, seq))
            layer = np.full_like(mask, paper, dtype=np.uint8)
            layer[mask] = pen
            layer[cardinal_outline(mask)] = edge
            layers.append(layer)
        else:
            if not rows:
                continue
            lx = min(x for _, x, _, _ in rows) - 1
            rx = max(right for _, _, right, _ in rows) + 1
            block = _centered_outline_region(rows, [v[:, lx:rx] for v in layers],
                                             palette, paper, pen, edge, 12, lx, rx)
            if block:
                groups.append(block)
    if not any(len(r["advances"]) > 1 for r in groups):
        return prior
    kept = []
    for old in prior:
        overlaps = [r for r in groups if r["y"] < old["y"] + old["height"]
                    and old["y"] < r["y"] + r["height"]]
        if not overlaps:
            kept.append(old)
        elif len(overlaps) != 1 or COLOR.sub("", old["text"]) not in COLOR.sub("", overlaps[0]["text"]):
            return prior
    return sorted(kept + groups, key=lambda r: (r["y"], r["x"]))


def _flat_native_caption(a, palette, bearings, transparency):
    """Read a whole centered caption on a single-color backing without an outline."""
    height, width = a.shape
    if not (20 <= height <= 96 and 120 <= width <= 768):
        return None
    counts = np.bincount(a.ravel())
    colors = np.flatnonzero(counts)
    if len(colors) != 2:
        return None
    fill = int(counts.argmax())
    pen = int(next(i for i in colors if i != fill))
    if (counts[fill] * 20 < a.size * 17 or palette[fill].max() > 32 or palette[pen].min() < 224
            or (transparency is not None and transparency != fill)):
        return None
    ink = a == pen
    bands = np.flatnonzero(np.diff(np.pad(ink.any(1).astype(np.int8), 1))).reshape(-1, 2)
    if not 1 <= len(bands) <= 3:
        return None
    rows = []
    for first, last in bands:
        if not 8 <= last - first <= 13:
            return None
        exact = {}
        for y in range(max(0, int(last) - 16), min(int(first), height - 16) + 1):
            mask = ink[y:y + 16]
            if mask.sum() != ink[first:last].sum():
                continue
            if hit := _spaced_line(mask, bearings.strokes):
                x, seq = hit
                end = x + max(left + advance for _, left, advance in seq)
                if (sum(has_japanese_letters(ch) for ch, _, _ in seq) >= (4 if len(bands) == 1 else 2)
                        and abs(x + end - width) <= 14 and 0 <= x < end <= width
                        and not mask[:, :x].any() and not mask[:, end:].any()):
                    exact[(y, x, tuple(seq))] = (y, x, end, seq)
        if len(exact) != 1:
            return None
        rows.append(next(iter(exact.values())))

    if not any(sum(has_japanese_letters(ch) for ch, _, _ in seq) >= 4 for _, _, _, seq in rows):
        return None
    phases = np.diff([row[0] for row in rows])
    pitch = int(phases[0]) if len(phases) else 16
    if not 16 <= pitch <= 22 or np.any(phases != pitch):
        return None
    center = [x + end for _, x, end, _ in rows]
    if max(center) - min(center) > 12:
        return None
    left = min(x for _, x, _, _ in rows)
    right = max(end for _, _, end, _ in rows)
    top, bottom = rows[0][0], rows[-1][0] + 16
    lines = []
    for _, x, _, seq in rows:
        prefix = [(" ", 0, x - left)] if x > left else []
        lines.append(prefix + [(ch, x - left + offset, advance) for ch, offset, advance in seq])
    raster = np.concatenate([a[y:y + 16, left:right] for y, _, _, _ in rows])
    paper = np.full((len(raster), 1), fill, np.uint8)
    region = _sample_styles((0, 0, right - left, len(rows), lines, raster == pen, paper, None, None),
                            raster, palette, ())
    if len(region["styles"]) != 1:
        return None
    region["source_default_style"] = next(iter(region["styles"]))
    bounds = [left, top, right, bottom]
    region.update(x=left, y=top, height=bottom - top, row_pitch=pitch, kind="fixed", limits=bounds,
                  source_background=_pack_pixels(np.full((bottom-top, right-left), fill, np.uint8)),
                  placement={"bounds": bounds.copy(), "align": "center"})
    return region


def _neutral_paragraph_rows(pixels, palette, tables, bearings):
    """Recover exact stock lines after palette quantization on a plain black canvas."""
    h, w = pixels.shape
    a = pixels
    if h < 36 or w < 64:
        return []
    # Two well-separated neutral levels distinguish clean light letter bodies
    # and their small dark halos from monochrome illustrations.
    order=np.bincount(a.ravel(),minlength=len(palette))
    bg=int(order.argmax())
    used=palette[order>0]
    if (not (palette[bg]==0).all() or order[bg] < a.size//2
            or np.any(used!=used[:,0,None])
            or np.any((used[:,0]>32)&(used[:,0]<220))):
        return []
    ink=palette[a,0]>=220
    if not ink.any():
        return []
    near=np.pad(ink,1)
    collar=np.logical_or.reduce([near[y:y+h,x:x+w] for y in range(3) for x in range(3)])
    neutral=(a!=bg)&~ink
    halo=neutral&collar
    outside=palette[a[neutral&~collar],0]
    if outside.size>max(1,halo.sum()//100) or (outside>8).any():return []
    bands=_ink_runs(ink.any(axis=1))
    if len(bands) < 3:
        return []
    out=[]
    prev=0
    for j,(y,t) in enumerate(bands):
        if (not 8<=t-y<=14 or y==0 or t==h
                or ink[y:t,0].any() or ink[y:t,-1].any()):continue
        top, bottom = int(y) - 1, int(t) + 1
        if (top < prev or (j and top <= bands[j-1, 1])
                or (j+1 < len(bands) and bottom >= bands[j+1, 0])):
            continue
        covered=ink[top:bottom]|halo[top:bottom]
        cols=np.flatnonzero(covered.any(0))
        x,r=int(cols[0]),int(cols[-1])+1
        if r - x < 48:
            continue
        width=r-x; height=bottom-top
        # Try a visual baseline position, but do not use approximate glyphs.
        choices={}
        for pad in range(17-height):
            bits=np.pad(ink[top:bottom,x:r],((pad,16-height-pad),(0,0)))
            for compact in (False,True):
                decoded=_spaced_line(bits, bearings.strokes, compact=compact)
                if decoded is None:continue
                word=''.join(c for c,xx,adv in decoded[1])
                choices.setdefault(word,(pad,bits,decoded))
        if len(choices) != 1:
            continue
        pad,bits,(start,line)=next(iter(choices.values()))
        text=''.join(c for c,xx,adv in line)
        if sum(has_japanese_letters(c) for c in text) < 4:
            continue
        line=[(c,start+xx,adv) for c,xx,adv in line]
        observed=np.pad(a[top:bottom,x:r],((pad,16-height-pad),(0,0)),constant_values=bg)
        shadow=np.pad(halo[top:bottom,x:r],((pad,16-height-pad),(0,0)))
        base = observed.copy()
        base[bits | shadow] = bg
        # A representative bright value styles the translation. Keep the
        # real per-pixel indices for exact original-source redraw.
        styl=observed.copy()
        bright=np.bincount(observed[bits],minlength=len(palette)).argmax()
        styl[bits]=bright
        reg=_sample_styles((0,0,width,1,[line],bits,base,None,'spaced'),styl,palette,tables)
        reg['ink_palette']=_pack_pixels(observed[bits])
        reg['source_shadow']=_pack_mask(shadow)
        reg['source_shadow_colors']=_pack_pixels(observed[shadow])
        reg['shadow']=bg
        bounds=[x,top,r,bottom]
        reg.update(x=x,y=top,height=height,clip_top=pad,kind='fixed',placement={'align':'left','bounds':bounds.copy()},limits=bounds)
        out.append(reg)
        prev=bottom
    return out if len(out)>=3 else []


def _complete_compact_framed_card(a, palette, tables, profiles, bearings, prior):
    """Recover complete native rows inside a witnessed narrow double border."""
    h,w = a.shape
    if not (30 <= h <= 112 and 72 <= w <= 384 and prior and any(r.get("uncertain") for r in prior)):
        return None
    rim = a[0,1]
    if palette[rim].min() < 210 or not np.all(a[0,1:-1]==rim):
        return None
    side = (a[:,[0,1,w-2,w-1]] == rim).all(1)
    if not side[1]:
        return None
    breaks = np.flatnonzero(~side[2:])
    if not len(breaks):
        return None
    bottom = int(breaks[0] + 2)
    if not 28 <= bottom < h or not np.all(a[bottom,1:-1] == rim):
        return None
    if not np.all(a[bottom-1,2:-2] == rim) or (bottom+1 < h and np.unique(a[bottom+1:]).size != 1):
        return None
    body = a[2:bottom-1,2:-2]
    # RPG picture loading may key index zero regardless of PNG alpha.
    # Alias only opaque indices in this newly editable panel.
    if np.any(body == 0):
        return None
    used, count = np.unique(body,return_counts=True)
    bg = used[count.argmax()]
    dark = np.all(palette[body] == palette[bg],axis=2)
    if palette[bg].max() > 72 or dark.mean() < .62:
        return None
    bands = _ink_runs(~dark.all(1))
    if not 2 <= len(bands) <= 8 or not np.isin(np.diff(bands[:,0]), (12,13)).all():
        return None
    result = []
    for t,b in bands:
        y = int(t)+2
        if not 9 <= b-t <= 11 or y+12 > bottom-1:
            return None
        pixels = body[t:b]
        mask = ~dark[t:b]
        cols = np.flatnonzero(mask.any(0))
        first,last = int(cols[0]),int(cols[-1])+1
        if last-first < 24 or np.unique(pixels[mask]).size != 1:
            return None
        reads = {}
        for l in range(max(0,first-3),first+1):
            for pad in range(17-len(mask)):
                line = np.pad(mask[:,l:last],((pad,16-len(mask)-pad),(0,0)))
                def use(seq):
                    if not seq:return
                    text = "".join(c for c,_,_ in seq).strip()
                    if text and all(0 <= x < last-l for _,x,_ in seq):
                        reads[text] = (l, seq)
                for pad_right in (0,1,2,3,4):
                    data = np.pad(line,((0,0),(0,pad_right)))
                    for profile in profiles:
                        use(bearings.decode_cells(data,profile))
                    q = bearings._decode_tracked(data,"strokes")
                    if q and q[0] == 0:
                        use(q[1])
        if len(reads)!=1:
            return None
        text,(l,seq) = reads.popitem()
        if not (has_japanese_letters(text) or (len(text) >= 6 and text.isascii() and any(c.isalpha() for c in text))):
            return None
        x,right = l+2,last+2
        crop = body[t:t+12,l:last]
        ink = ~dark[t:t+12,l:last]
        if np.count_nonzero(ink)!=np.count_nonzero(mask):
            return None
        fill = np.where(ink,bg,crop)
        bounds = [x,y,w-2,y+12]
        row = _small_bitmap_region(a,palette,tables,_sample_styles,x,y,right-x,12,ink,fill,
                                   list(seq),None,12,bounds,"left")
        row.pop("font_size",None)
        if row["atlas"] is None and len(row["styles"]) == 1:
            row["source_default_style"] = next(iter(row["styles"]))
        result.append(row)
    if all(any(r["y"] < n["y"]+12 and n["y"] < r["y"]+r["height"] for n in result) for r in prior):
        return result
    return None


def _group_flat_windows_prose(rows, paper, *, minimum=6, center=None):
    """Keep adjacent anchored prose as paragraphs, with original source offsets."""
    if len(rows) < minimum or not all(has_japanese_letters(r["text"]) for r in rows):
        return rows
    origins = [r["x"] for r in rows]
    if center is None and max(origins)-min(origins) > 10:
        return rows
    steps = np.diff([r["y"] for r in rows])
    pitch = int(np.median(steps))
    if not (19 <= pitch <= 27 if minimum == 6 else 9 <= pitch <= 27) or np.count_nonzero(np.abs(steps-pitch) <= 4) < len(steps)-2:
        return rows
    cuts = np.r_[0, np.flatnonzero(steps >= (pitch*3+1)//2)+1, len(rows)]
    if any(steps[i] > pitch+4 and i+1 not in cuts for i in range(len(steps))):
        return rows


    def plane(r, key):
        raw = _unpack_pixels(r[key])
        return np.unpackbits(raw, count=r["height"]*r["width"]).reshape(r["height"], r["width"])

    paragraphs = []
    for a,b in zip(cuts, cuts[1:]):
        chunk = rows[a:b]
        if len(chunk) == 1:
            paragraphs.extend(chunk)
            continue
        left = min(r["x"] for r in chunk)
        top, bottom = chunk[0]["y"], chunk[-1]["y"]+chunk[-1]["height"]
        right = max(r["x"]+r["width"] for r in chunk)
        width = right-left
        cell = max(r["height"] for r in chunk)
        ink = np.zeros((len(chunk)*cell, width), np.uint8)
        cast = np.zeros_like(ink)
        pens, styles, baselines, offsets = [], {}, [], []
        for i, r in enumerate(chunk):
            rect = np.s_[i*cell:i*cell+r["height"], :r["width"]]
            ink[rect] = plane(r, "ink")
            if r.get("source_shadow"):
                cast[rect] = plane(r, "source_shadow")
            pens.append(zlib.decompress(bytes.fromhex(r["ink_palette"])))
            styles.update(r["styles"])
            baselines.append(r["y"]-top)
            offsets.append(r["x"]-left)
        box = [left, top, right, bottom]
        q = dict(chunk[0], x=left, y=top, width=width, height=bottom-top,
                 text="\n".join(r["text"] for r in chunk),
                 advances=[r["advances"][0] for r in chunk],
                 background=_pack_pixels(np.full((16*len(chunk),1),paper,np.uint8)),
                 source_background=_pack_pixels(np.full((bottom-top,1),paper,np.uint8)),
                 styles=styles, row_pitch=int(np.ceil(np.median(np.diff(baselines)))),
                 ink=_pack_pixels(np.packbits(ink)), ink_palette=zlib.compress(b"".join(pens)).hex(),
                 source_cell_height=cell, source_baselines=baselines, source_line_offsets=offsets,
                 source_shadow=_pack_pixels(np.packbits(cast)), limits=box,
                 placement={"align":"left", "bounds":box.copy()})
        if center is not None:
            q["placement"] = {"align":"center", "bounds":[center,top,right,bottom]}
            q["limits"] = q["placement"]["bounds"].copy()
        paragraphs.append(q)
    return paragraphs


def _flat_panel_windows_paragraphs(a, palette, prior):
    """Rebuild complete proportional rows inside a solid, visibly bounded panel."""
    from core.engines.rm_windows_bitmap_font import _windows_cells, exact_cells

    h, w = a.shape
    if not (prior and 120 <= w <= 512 and 80 <= h <= 400):
        return prior
    edges = np.r_[0, np.flatnonzero(a[0,1:] != a[0,:-1])+1, w]
    added = []
    for L,R in zip(edges,edges[1:]):
        L,R = int(L),int(R)
        if not 80 <= R-L < w or not any(L <= q["x"] < R for q in prior):
            continue
        body = a[:,L:R]
        paper = int(body[0,0])
        if palette[paper].max() > 45 or (body[-1] != paper).any():
            continue
        counts = np.bincount(body.ravel())
        panels = []
        for pen in np.flatnonzero(counts >= 80):
            if pen == paper or np.abs(palette[pen].astype(np.int16)-palette[paper]).max() < 100:
                continue
            ink = body == pen
            bands = _ink_runs(ink.any(1))
            recognized = []
            for first,end in bands:
                first,end = int(first),int(end)
                height = end-first
                region = body[first:end]
                if not (7 <= height <= 12 and not np.any((region != paper)&(region != pen))
                        and np.all(region[:,[0,-1]] == paper)):
                    continue
                codes = []
                nominal,cell = 12,16
                font = _windows_cells("MS PGothic",nominal,cell)
                if not font:
                    continue
                for lead in range(cell+1-height):
                    row = np.pad(ink[first:end], ((lead,cell-height-lead),(0,0)))
                    line = exact_cells(row,font,left_bearing=8)
                    if line and sum(has_japanese_letters(c) for c,_,_ in line) >= 3:
                        codes.append((first-lead, nominal, line))
                if len(codes) != 1:
                    continue
                y,nominal,line = codes[0]
                x = L+line[0][1]
                bottom = max(end, y+nominal)
                raw = a[y:bottom,x:R]
                if y < 0 or bottom > h or np.any((raw != pen)&(raw != paper)):
                    continue
                mask = raw == pen
                if not np.array_equal(mask.sum(), np.count_nonzero(ink[first:end])):
                    continue
                color = bytes(palette[pen])
                style = "#"+color.hex().upper()
                slash = chr(92)
                text = f"{slash}C[{style}]"+"".join(c.replace(slash,slash*2) for c,_,_ in line)
                bounds = [x,y,R,bottom]
                q = dict(text=text, x=x,y=y,width=R-x,height=bottom-y,kind="fixed",shadow=None,
                         background=_pack_pixels(np.full((16,1),paper,np.uint8)),
                         source_background=_pack_pixels(np.full((bottom-y,1),paper,np.uint8)),
                         ink=_pack_pixels(np.packbits(mask)), ink_palette=_pack_pixels(raw[mask]),
                         source_cell_height=bottom-y,source_baselines=[0],row_pitch=nominal,
                         source_font_size=nominal,spills={},advances=[[d for _,_,d in line]],atlas=None,
                         styles={style:color.hex()*256},source_default_style=style,
                         limits=bounds,placement={"align":"left","bounds":bounds.copy()})
                centers = np.flatnonzero(mask.any(0))
                recognized.append((q,x+(int(centers[0])+int(centers[-1]))/2))
            chunks = []
            for q,center in recognized:
                if (not chunks or q["row_pitch"] != chunks[-1][-1][0]["row_pitch"]
                        or abs(q["y"]-chunks[-1][-1][0]["y"]-q["row_pitch"]) > 3):
                    chunks.append([])
                chunks[-1].append((q,center))
            for chunk in chunks:
                if len(chunk) < 3:
                    continue
                block,centers = zip(*chunk)
                axis = L+(R-L)/2
                centered = L if all(abs(c-axis) <= 8 for c in centers) else None
                joined = _group_flat_windows_prose(list(block),paper,minimum=3,center=centered)
                if len(joined) == 1:
                    panels.extend(joined)
        # Need an independently known source anchor somewhere in the same panel.
        if any(q["x"] >= p["x"] and q["y"] >= p["y"]-4
               and q["x"]+q["width"] <= p["x"]+p["width"]
               and q["y"]+q["height"] <= p["y"]+p["height"]+3
               for q in prior for p in panels):
            added.extend(panels)
    if not added:
        return prior
    return [q for q in prior if not any(p["x"] <= q["x"] < p["x"]+p["width"]
                                      and p["y"]-3 <= q["y"] < p["y"]+p["height"]
                                      for p in added)]+added


def _unique_noisy_full_cell(cell, strokes):
    """Only accept one measured pixel drift, with no rival within two."""
    raw=int.from_bytes(np.packbits(cell.T,axis=1).tobytes(),"big")
    matched={}
    for key, defs in strokes.items():
        w=len(key)//2
        if w>12:
            continue
        bits=int.from_bytes(key,"big")
        for ch, offset, advance in defs:
            if advance!=12 or not 0<=offset<=12-w:
                continue
            distance=(raw ^ (bits << (16*(12-offset-w)))).bit_count()
            if distance<=2:
                matched[ch]=min(distance,matched.get(ch,3))
                if len(matched)>1:
                    return
    if len(matched)==1:
        ch,distance=next(iter(matched.items()))
        if distance==1 and has_japanese_letters(ch):
            return ch


def _restore_anchored_card_noise(a, palette, tables, bearings, regions):
    """Complete a flat three-row card with a single physically bounded noisy glyph."""
    h,w=a.shape
    if not (58<=h<=72 and 144<=w<=384 and 3<=len(regions)<=10):
        return regions
    anchors=[r for r in regions if r.get("kind")=="fixed" and r["height"]==16
             and not r.get("uncertain") and not r.get("frame") and not r.get("clip_top")
             and r.get("shadow") is not None and len(r.get("advances",()))==1]
    if len(anchors)!=2 or anchors[0]["x"]!=anchors[1]["x"]:
        return regions
    left=anchors[0]["x"]
    y0,y1=sorted(r["y"] for r in anchors)
    if not (3<=left<=16 and y0%16==8 and y1-y0 in (16,32)):
        return regions
    if y1-y0==32:
        top=y0+16
    else:
        top=y0-16 if y0>=24 else y1+16
    if top<0 or top+16>h:
        return regions
    pieces=[r for r in regions if r["y"]<top+16 and r["y"]+r["height"]>top]
    if not 2<=len(pieces)<=6 or any(r.get("kind")!="fixed" or r.get("frame")
             or not r.get("clip_top") or r["y"]-r["clip_top"]!=top for r in pieces):
        return regions
    shade=anchors[0]["shadow"]
    if anchors[1]["shadow"]!=shade or any(r.get("shadow")!=shade for r in pieces):
        return regions
    band=a[top:top+16]
    bg=int(band[0,0])
    if (shade==bg or not (a[:,[0,-1]]==bg).all()
            or not (band[:,:left]==bg).all() or not (band[:,-4:]==bg).all()):
        return regions
    ink=(band!=bg)&(band!=shade)
    halo = _cast_shadow(ink)
    if not np.array_equal(halo,band==shade):
        return regions
    if not ink.any() or palette[band[ink]].min()<75:
        return regions
    raw_slices=[]
    for x in range(left+24,w-36):
        if ink[:,x-1].any() and ink[:,x].any():
            continue
        prefix=_spaced_line(ink[:,:x],bearings.strokes,compact=True)
        if not prefix or prefix[0]!=left:
            continue
        endpoint=left+prefix[1][-1][1]+prefix[1][-1][2]
        prefix_text="".join(q[0] for q in prefix[1])
        if endpoint!=x or sum(has_japanese_letters(ch) for ch in prefix_text)<2:
            continue
        suffix=_spaced_line(ink[:,x+12:],bearings.strokes,compact=True)
        if not suffix or suffix[0] or sum(has_japanese_letters(q[0]) for q in suffix[1])<3:
            continue
        raw_slices.append((x,prefix[1],suffix[1]))
        if len(raw_slices)>6:
            return regions
    choices=[]
    for x,prefix,suffix in raw_slices:
        ch=_unique_noisy_full_cell(ink[:,x:x+12],bearings.strokes)
        if not ch:
            continue
        seq=prefix+[(ch,x-left,12)]+[(c,x+12-left+k,v) for c,k,v in suffix]
        literal="".join(q[0] for q in seq)
        norm=lambda t:"".join(COLOR.sub("",t).split())
        if all(norm(r["text"]) in norm(literal) for r in pieces):
            choices.append(seq)
    if len(choices)!=1:
        return regions
    line=choices[0]
    tail=max(left+line[-1][1]+line[-1][2],int(np.flatnonzero((ink|halo).any(0))[-1])+1)
    if tail>w:
        return regions
    bounds=[left,top,tail,top+16]
    result=_small_bitmap_region(a,palette,tables,_sample_styles,left,top,tail-left,16,
                  ink[:,left:tail],bg,line,shade,12,bounds,"left",halo[:,left:tail])
    result.pop("font_size",None)
    return [r for r in regions if r not in pieces]+[result]


def _plain_column_terminal_pixel(body, bearings):
    """Allow one absent terminal stroke only at a physically tight right edge."""
    height, width = body.shape
    right = int(np.flatnonzero(body.any(0))[-1]) + 1
    if width - right > 3 or width < 120:
        return
    shapes = bearings.mixed.get(12, {})
    readings = {}
    for pad in range(17 - height):
        mask = np.pad(body, ((pad, 16 - pad - height), (0, 0)))
        for start in range(max(0, width - 15), width - 11):
            if mask[:, start + 12:].any():
                continue
            tile = mask[:, start:start + 12].copy()
            for dy, dx in np.argwhere(~tile):
                if not (pad <= dy < pad + height and start + dx >= width - 3):
                    continue
                tile[dy, dx] = True
                char = shapes.get(tile.tobytes())
                tile[dy, dx] = False
                if not char:
                    continue
                mask[dy, start + dx] = True
                match = _spaced_line(mask, bearings.strokes)
                mask[dy, start + dx] = False
                if not match:
                    continue
                x, line = match
                end_char, position, advance = line[-1]
                end = x + position + advance
                if (end_char != char or x + position != start or end > width
                        or sum(w == 12 for _, _, w in line) < 8):
                    continue
                key = x, tuple(line), int(dy) - pad, start + int(dx)
                readings[key] = (x, end - x, line)
                if len(readings) > 1:
                    return
    if readings:
        return next(iter(readings.values()))


def _plain_column_intro(a, palette, tables, bearings, regions, anchors, bg, ink, art_top, cut):
    """Separate a touching introduction at the next line's verified ink boundary."""
    for anchor in anchors:
        x, y, w, h = _geometry(anchor)
        clip = anchor.get("clip_top", 0)
        if not (x < cut and 12 <= y < art_top and 1 <= clip <= 2
                and h + clip <= 16 and w >= 72 and anchor.get("ink")):
            continue
        owned = _unpack_mask(anchor["ink"])
        owned = owned[:16 * w].reshape(16, w)[clip:clip + h]
        active = np.flatnonzero(owned.any(1))
        if not len(active) or active[0] not in (1, 2):
            continue
        if not np.array_equal(owned[active[0]:], ink[y + active[0]:y + h, x:x + w]):
            continue
        end = y + int(active[0])
        blank = np.flatnonzero((a[:end] == bg).all(1))
        if not len(blank):
            continue
        start = int(blank[-1]) + 1
        body = ink[start:end]
        if not (8 <= len(body) <= 13 and ((a[start:end] == bg) | body).all()):
            continue
        if any(r is not anchor and r["y"] < end and r["y"] + r["height"] > start for r in regions):
            continue
        matches = {}
        for pad in range(17 - len(body)):
            packed = np.pad(body, ((pad, 16 - len(body) - pad), (0, 0)))
            parsed = _spaced_line(packed, bearings.strokes)
            if not parsed:
                continue
            left, line = parsed
            right = left + max(g + width for _, g, width in line)
            text = "".join(c for c, _, _ in line)
            if left == x and right <= a.shape[1] and len(text) >= 8 and has_japanese_letters(text):
                matches[left, tuple(line)] = right
        if len(matches) != 1:
            continue
        (left, line), right = next(iter(matches.items()))
        region = _small_bitmap_region(a, palette, tables, _sample_styles,
            left, start, right - left, end - start, body[:, left:right], bg, line,
            None, 12, [left, start, right, end], "left")
        region.pop("font_size", None)
        region.pop("source_shadow", None)
        # Tighten only the empty rows on top of the existing line. Keeping
        # its source baseline lets both original masks and placement survive.
        next_line = dict(anchor, y=end, height=h - (end-y), clip_top=clip + end-y)
        for k in ("limits", "text_space"):
            if k in anchor:
                l, t, r, b = anchor[k]
                next_line[k] = [l, max(end, t), r, b]
        if "placement" in anchor:
            l, t, r, b = anchor["placement"]["bounds"]
            next_line["placement"] = dict(anchor["placement"], bounds=[l, max(end, t), r, b])
        return anchor, next_line, region


def _plain_column_recovery(a, palette, tables, profiles, bearings, regions):
    """Read whole stock-font rows beyond a real illustration gutter."""
    h, w = a.shape
    if h < 128 or w < 180:
        return regions
    anchors = [r for r in regions if r.get("kind") == "fixed" and r.get("shadow") is None
               and r.get("font_size",12) == 12 and len(r["advances"]) == 1]
    if len(anchors) < 5:
        return regions
    amounts = np.bincount(a.ravel(), minlength=256)
    bg = int(amounts.argmax())
    if amounts[bg]*3 < a.size*2:
        return regions
    amounts[bg] = 0
    pen = int(amounts.argmax())
    pen_colors = (palette == palette[pen]).all(1)
    ink = pen_colors[a]
    bare = a == bg
    left_art = ~(bare[:,:w//4] | ink[:,:w//4])
    iy, ix = np.nonzero(left_art)
    if len(iy) < 36 or iy[-1]-iy[0] < 64:
        return regions
    top, bottom = max(0,int(iy[0])-8), min(h,int(iy[-1])+16)
    art_right = int(ix.max())+1
    blank = bare[top:bottom].all(0)
    seams = _ink_runs(blank)
    cuts = [int(r) for l,r in seams.tolist()
            if art_right <= l <= art_right+28 and r-l >= 3 and r <= w//2]
    if len(cuts) != 1:
        return regions
    cut = cuts[0]
    band = a[top:bottom,cut:]
    strokes = ink[top:bottom,cut:]
    if not (bare[top:bottom,cut:] | strokes).all():
        return regions
    # Check that the right side already contains more than one real line.
    # The gutter by itself only proves separation, never the font.
    if sum(r["x"] >= cut and top <= r["y"] < bottom and r["width"] >= 60 for r in anchors) < 2:
        return regions
    bands = _ink_runs(strokes.any(1))
    fresh = []
    replaced = set()
    for first,last in bands.tolist():
        body = strokes[first:last]
        if not 8 <= len(body) <= 13:
            continue
        y = top+first
        xs = np.flatnonzero(body.any(0))
        lo,hi = int(xs[0]),int(xs[-1])+1
        if not 60 <= hi-lo <= 300:
            continue
        readings = {}
        for x in range(max(0,lo-5),lo+1):
            width = ((hi-x+11)//12)*12
            if x+width > band.shape[1]:
                continue
            tile = body[:,x:x+width]
            for pad in range(17-len(body)):
                full = np.pad(tile, ((pad,16-pad-len(body)),(0,0)))
                for profile in (*profiles,bearings.mixed):
                    line = bearings.decode_cells(full,profile)
                    if not line or any(advance!=12 for _,_,advance in line):
                        continue
                    text = "".join(c for c,_,_ in line).strip()
                    if len(text)<5 or not has_japanese_letters(text):
                        continue
                    current = readings.get(text)
                    if current is None or x >= current[0]:
                        readings[text] = (x,width,line)
        if not readings:
            # With a verified plain gutter and isolated ink rows, a narrow
            # glyph or an authored space can shift otherwise exact stock cells.
            for pad in range(17 - len(body)):
                mask = np.pad(body, ((pad, 16 - pad - len(body)), (0, 0)))
                parsed = _spaced_line(mask, bearings.strokes)
                if not parsed:
                    continue
                x, line = parsed
                text = "".join(c for c, _, _ in line).strip()
                width = max(l + advance for _, l, advance in line)
                if (len(text) < 5 or not has_japanese_letters(text)
                        or sum(advance == 12 for _, _, advance in line) < 5
                        or x > lo or hi > x + width or x + width > body.shape[1]):
                    continue
                current = readings.get(text)
                if current is None or x > current[0]:
                    readings[text] = (x, width, line)
        if not readings and body.shape[1] - hi <= 3:
            end = _plain_column_terminal_pixel(body, bearings)
            if end:
                text = "".join(c for c, _, _ in end[2]).strip()
                if has_japanese_letters(text):
                    readings[text] = end
        if len(readings) != 1:
            continue
        text, (local,width,line) = next(iter(readings.items()))
        x = cut+local
        overlaps = [r for r in regions if r["x"] < x+width and x < r["x"]+r["width"]
                    and min(y+len(body),r["y"]+r["height"])-max(y,r["y"]) >= len(body)//2]
        if any(r not in anchors for r in overlaps):
            continue
        before = [COLOR.sub("",r["text"]).strip() for r in overlaps]
        if text in before or any(not s or s not in text for s in before):
            continue
        new = _small_bitmap_region(a,palette,tables,_sample_styles,x,y,width,len(body),
                                   body[:,local:local+width],bg,line,None,12,
                                   [x,y,x+width,y+len(body)],"left")
        new.pop("font_size", None)
        new.pop("source_shadow", None)
        fresh.append(new)
        replaced.update(id(r) for r in overlaps)
    intro = _plain_column_intro(a, palette, tables, bearings, regions, anchors, bg, ink, top, cut)
    if intro:
        anchor, adjusted, lead = intro
        replaced.add(id(anchor))
        fresh.extend((adjusted, lead))
    return [r for r in regions if id(r) not in replaced]+fresh if fresh else regions


def _monochrome_ink(a, palette):
    counts = np.bincount(a.ravel())
    colors = np.flatnonzero(counts)
    if len(colors) != 2:
        return None
    bg, fg = sorted(colors, key=counts.__getitem__, reverse=True)
    if counts[bg] < a.size * .72 or np.abs(palette[fg].astype(np.int16) - palette[bg]).max() < 128:
        return None
    return a == fg, int(bg), int(fg)


def _monochrome_field(mask, letters, palette, tables, bg, fg, bounds, clip):
    x, y, _, bottom = bounds
    width = mask.shape[1]
    paper = np.full((16, 1), bg, np.uint8) if np.isscalar(bg) else bg
    observed = np.where(mask, fg, paper).astype(np.uint8)
    spec = (0, 0, width, 1, [letters], mask, paper, None, "spaced")
    row = _sample_styles(spec, observed, palette, tables)
    row.update(x=x, y=y, height=bottom - y, clip_top=clip, kind="fixed", limits=bounds,
               placement={"align": "left", "bounds": bounds.copy()})
    if row["atlas"] is None and len(row["styles"]) == 1:
        row["source_default_style"] = next(iter(row["styles"]))
    return row


def _verify_whole_words(a, palette, bearings, regions):
    """Keep provisional fragments for layout recovery, then check both ends."""
    candidates = (r for r in regions if r.get("uncertain") and r.get("kind") == "fixed"
                  and not r.get("outline") and not r.get("vertical") and r["height"] <= 16
                  and COLOR.sub("", r["text"]).isalnum())
    result = list(regions)
    for (size, pen), group in _observed_row_inks(a, candidates).items():
        if size != 12:
            continue
        for r in group:
            x, y, w, h = _geometry(r)
            top = y + 2 - r.get("clip_top", 0)
            if top < 0 or top+12 > len(a):
                continue
            band = a[top:top+12] == pen
            cols = np.flatnonzero(band.any(0))
            cuts = np.flatnonzero(np.diff(cols) > 5)
            before, after = cuts[cols[cuts] < x], cuts[cols[cuts+1] >= x+w]
            if not len(cols):
                continue
            l = min(x, int(cols[before[-1]+1] if len(before) else cols[0]))
            end = max(x+w, int(cols[after[0]] if len(after) else cols[-1])+1)
            if (l == x and end == x+w) or any(
                q is not r and q["x"] < end and l < q["x"]+q["width"]
                and q["y"] < top+12 and top < q["y"]+q["height"] for q in result
            ):
                continue
            ink = band[:, l:end]
            mask = np.pad(ink, ((2, 2), (0, 0)))
            hit = bearings._decode_tracked(mask, "strokes")
            if not hit:
                # Even a single proved neighbour invalidates an isolated suffix.
                if _adjoining_letter(mask[:, :x-l], bearings, True) or _adjoining_letter(mask[:, x+w-l:], bearings, False):
                    result.remove(r)
                continue
            part = COLOR.sub("", r["text"])
            word = "".join(c for c, _, _ in hit[1])
            if hit[0] or not word.isalnum() or part == word or part not in word:
                continue
            bg = _unshaded_fill(a, l, top, ink, pen)
            if bg is None:
                result.remove(r)
            else:
                paper = np.pad(bg, ((2, 2), (0, 0)))
                result[result.index(r)] = _monochrome_field(mask, hit[1], palette, (), paper, pen,
                                                            [l, top, end, top+12], 2)
    return result


def _adjoining_letter(mask, bearings, left):
    cols = np.flatnonzero(mask.any(0))
    if len(cols) < 5:
        return False
    shape = np.packbits(mask[:, cols[0]:cols[-1]+1].T, axis=1).tobytes()
    for w in range(5, min(12, len(shape)//2)+1):
        key = shape[-2*w:] if left else shape[:2*w]
        if any(has_japanese_letters(c) for c, _, _ in bearings.strokes.get(key, ())):
            return True
    return False


def _plain_bold_rows(a, palette, profiles):
    """Use blank gutters to isolate lines from taller artwork on the same fill."""
    counts = np.bincount(a.ravel())
    bg = int(counts.argmax())
    if counts[bg] * 4 < a.size * 3:
        return []
    ink = a != bg
    columns = np.flatnonzero(ink.any(0))
    result = []
    for group in np.split(columns, np.flatnonzero(np.diff(columns) > 6) + 1):
        if len(group) < 24:
            continue
        start, end = int(group[0]), int(group[-1])+1
        for y, bottom in _ink_runs(ink[:, start:end].any(1)).tolist():
            if not 9 <= bottom-y <= 13:
                continue
            xs = np.flatnonzero(ink[y:bottom, start:end].any(0))
            if np.diff(xs).max(initial=0) > 6:
                continue
            l, r = start + int(xs[0]), start + int(xs[-1])+1
            mask = ink[y:bottom, l:r]
            pens = a[y:bottom, l:r][mask]
            if np.ptp(pens) or np.any(mask & ~np.pad(mask[:, 1:], ((0,0),(0,1)))
                                        & ~np.pad(mask[:, :-1], ((0,0),(1,0)))):
                continue
            hit = _bold_line(mask, profiles)
            if hit:
                pad, letters = hit
                padded = np.pad(mask, ((pad, 16-len(mask)-pad), (0, 0)))
                result.append(_monochrome_field(padded, letters, palette, (), bg, int(pens[0]),
                                                [l, y, r, bottom], pad))
    return result


def _solid_row(band, left, y, bg, fg, palette, tables, bearings):
    """Require an entire native line, including its blank descent, on proved fill."""
    ink = band == fg
    if ink[-1].any() or not np.all(ink | (band == bg)):
        return None
    mask = np.pad(ink, ((2, 2), (0, 0)))
    hit = bearings._decode_tracked(mask, "strokes")
    if not hit:
        return None
    start, letters = hit
    if sum(has_japanese_letters(ch) for ch, _, _ in letters) < 2:
        return None
    if "■" <= letters[0][0] <= "◿":
        step = letters[0][2]
        start += step
        letters = [(ch, x-step, advance) for ch, x, advance in letters[1:]]
    end = start + sum(c[2] for c in letters)
    bounds = [left + start, y, left + end, y+12]
    return _monochrome_field(mask[:, start:end], letters, palette, tables, bg, fg, bounds, 2)


def _complete_solid_band(a, palette, tables, bearings, regions, bg):
    """An object below the ink can split a 16 px cell. Verify the full 12 px band."""
    old = regions[0]
    x, y, w, _ = _geometry(old)
    y += 2
    band = a[y:y+12]
    columns = np.flatnonzero((band != bg).any(0))
    if not len(columns) or np.any(a[y-1, columns] != bg):
        return regions
    part = COLOR.sub("", old["text"])
    rows = []
    extended = False
    for run in np.split(columns, np.flatnonzero(np.diff(columns) > 12) + 1):
        left, end = int(run[0]), int(run[-1]) + 1
        strip = band[:, left:end]
        pen = strip[strip != bg][0]
        row = _solid_row(strip, left, y, bg, pen, palette, tables, bearings)
        if not row:
            return regions
        if left < x+w and x < end:
            text = COLOR.sub("", row["text"])
            if extended or text == part or not (text.startswith(part) or text.endswith(part)):
                return regions
            extended = True
        rows.append(row)
    return rows if extended else regions


def _complete_solid_rows(a, palette, tables, bearings, regions, transparency=None):
    """Let a whole line replace a prefix or suffix, then check its immediate neighbours."""
    bg = int(np.bincount(a.ravel()).argmax())
    if np.count_nonzero(a == bg) * 2 < a.size:
        return regions
    height = len(a)
    if not regions:
        # On a short framed strip the horizontal border can touch the top
        # of the letters. Ignore only constant rails outside the text.
        if not 12 <= height <= 24:
            return []
        starts = np.flatnonzero(np.ptp(a[:, 1:-1], axis=1))
        if not starts.size or starts[0] + 12 > height:
            return []
        y = int(starts[0])
        if np.ptp(a[y:y+12, [0, -1]], axis=0).any():
            return []
        band = a[y:y+12, 1:-1]
        pens = np.unique(band[band != bg])
        if len(pens) != 1 or pens[0] == transparency:
            return []
        row = _solid_row(band, 1, y, bg, pens[0], palette, tables, bearings)
        return [row] if row else []

    if len(regions) == 1:
        return _complete_solid_band(a, palette, tables, bearings, regions, bg)

    result = list(regions)
    for (size, fg), anchors in _observed_row_inks(a, regions).items():
        if size != 12 or fg == bg:
            continue
        lines = []
        for r in anchors:
            if r.get("shadow") is None:
                # Font-cell matches include ascenders; tight matches start at the ink.
                first = int(np.argmax(_unpack_mask(r["ink"], count=16*r["width"]))) // r["width"]
                lines.append((r["y"] - r.get("clip_top", 0) + first, r))
        rows = {y for y, _ in lines}
        if len(rows) < 2:
            continue
        ink = a == fg
        # Reclaim clipped rows first. Their old 16 px boxes can extend
        # into adjacent 12 px lines even though the ink never overlaps.
        neighbours = {pos + step for pos in rows for step in (-12, 12)}
        for y in [*sorted(rows), *sorted(neighbours - rows)]:
            if y < 1 or y + 12 > height:
                continue
            cols = np.flatnonzero(ink[y:y+12].any(0))
            if len(cols) < 12:
                continue
            for run in np.split(cols, np.flatnonzero(np.diff(cols) > 6) + 1):
                left, right = int(run[0]), int(run[-1]) + 1
                if right - left < 24 or ink[y-1, left:right].any():
                    continue
                if not any(r["x"] < right and r["x"] + r["width"] > left
                           and abs(pos-y) in (0, 12) for pos, r in lines):
                    continue
                overlap = [r for r in result if r["x"] < right and r["x"] + r["width"] > left
                           and r["y"] < y+12 and r["y"] + r["height"] > y]
                if overlap and (len(overlap) != 1 or (y, overlap[0]) not in lines):
                    continue
                row = _solid_row(a[y:y+12, left:right], left, y, bg, fg, palette, tables, bearings)
                if not row:
                    continue
                if overlap:
                    text, part = (COLOR.sub("", r["text"]) for r in (row, overlap[0]))
                    if text == part or not (text.startswith(part) or text.endswith(part)):
                        continue
                    result.remove(overlap[0])
                result.append(row)
                lines.append((y, row))
    return result


def _short_pitch_monochrome_list(a, palette, tables, bearings):
    """Require one measured line pitch to explain every painted row in a column."""
    height, width = a.shape
    if not (120 <= height <= 640 and 48 <= width <= 384):
        return []
    left = 0
    plane = _monochrome_ink(a, palette)
    if plane is None:
        # A solid sidebar or divider is outside the text canvas. Never crop
        # through a variable column: that could silently lose neighbouring art.
        active = np.flatnonzero((a != a[0]).any(axis=0))
        if not len(active):
            return []
        start, end = int(active[0]), int(active[-1]) + 1
        paper = a[0, start]
        edges = np.flatnonzero(a[0] != paper)
        left = int(edges[edges < start].max(initial=-1)) + 1
        width = int(edges[edges >= end].min(initial=width))
        if width - left < 48 or width - left == a.shape[1]:
            return []
        plane = _monochrome_ink(a[:, left:width], palette)
        if plane is None:
            return []
    ink, bg, fg = plane
    if ink.sum() < ink.size * .025:
        return []
    occupied = ink.any(1)
    starts = np.flatnonzero(occupied & ~np.r_[False, occupied[:-1]])
    if len(starts) < 8:
        return []
    # A 12 px glyph does not imply a 12 px baseline step. Only a complete,
    # consistent grid below may consume the page, including blank slots.
    steps = np.diff(starts)
    votes = np.bincount(steps[(steps >= 12) & (steps <= 16)])
    if not len(votes):
        return []
    pitch = int(votes.argmax())
    phases = np.bincount(starts % pitch, minlength=pitch)
    phases = np.flatnonzero(phases >= max(4, int(phases.max()) // 2))
    candidates = sorted({(int(y)+shift) % pitch for y in phases for shift in (0,-1)})
    accepted = {}
    for phase in candidates:
        rows = []
        for y in range(phase-pitch, height, pitch):
            top, bottom = max(0,y), min(height,y+pitch)
            if top >= bottom or not occupied[top:bottom].any():
                continue
            if bottom-top != pitch:
                break
            row = ink[top:bottom]
            yy, xx = np.nonzero(row)
            x, right = int(xx.min()), int(xx.max())+1
            lo, hi = int(yy.min()), int(yy.max())+1
            if not (2 <= left + x < left + right <= a.shape[1] - 2 and 8 <= hi-lo <= 12 and right-x >= 8):
                break
            crop = row[lo:hi,x:right]
            matches = []
            for clip in range(17 - pitch):
                pad = lo + clip
                if pad + len(crop) > 16:
                    continue
                mask = np.pad(crop, ((pad,16-len(crop)-pad),(0,0)))
                q = _spaced_line(mask,bearings.strokes,compact=True)
                if q:
                    matches.append((clip,mask,q))
            if len(matches)!=1:
                break
            clip,mask,(offset,seq)=matches[0]
            # Prolonged marks and separators can share masks across
            # baselines; require a real Japanese letter in every slot.
            if not any(has_japanese_letters(c) and unicodedata.category(c) == "Lo" for c,_,_ in seq):
                break
            cuts=[0,*(offset+pos for _,pos,_ in seq[1:]),right-x]
            if any(l>=r for l,r in zip(cuts,cuts[1:])):
                break
            letters=[(ch,l,r-l) for (ch,_,_),l,r in zip(seq,cuts,cuts[1:])]
            rows.append((y,y+lo,x,right,clip,mask,letters))
        else:
            if len(rows)<8:
                continue
            anchors=[r[2] for r in rows]
            aligned = max(sum(abs(x-k)<=2 for x in anchors) for k in set(anchors))*5 >= len(rows)*3
            if not aligned and not all(abs(left + x + right - width) <= 12 for _, _, x, right, *_ in rows):
                continue
            # Window phases that merely assign a blank row to one side
            # are equivalent if their absolute ink and complete text agree.
            signature=tuple((yy,x,right,tuple(seq)) for _,yy,x,right,_,_,seq in rows)
            prior=accepted.get(signature)
            if prior is None or sum(r[4] for r in rows) < sum(r[4] for r in prior[0]):
                accepted[signature] = rows, aligned
    if len(accepted)!=1:
        return []
    rows, aligned = next(iter(accepted.values()))
    result = []
    for y, _, x, _, clip, mask, seq in rows:
        row = _monochrome_field(mask, seq, palette, tables, bg, fg, [left+x, y, width, y+pitch], clip)
        if not aligned:
            row["limits"][0] = left
            row["placement"] = {"align": "center", "bounds": row["limits"].copy()}
        result.append(row)
    return result


def _bounded_packed_caption_pane(a, palette, bearings, old):
    """Recover compact native text only within a physically closed two-color pane."""
    h, w = a.shape
    if not (128 <= w <= 640 and 80 <= h <= 480 and old.get("uncertain")
            and old.get("kind") == "fixed" and old.get("ink") and old.get("shadow") is None
            and len(COLOR.sub("", old["text"])) == 1 and not old.get("clip_top")):
        return []
    x, y, width, height = (old[k] for k in ("x", "y", "width", "height"))
    if not (3 <= width <= 8 and 9 <= height <= 16 and width+x <= w and y+height <= h):
        return []
    mask=_unpack_mask(old["ink"], count=16*width).reshape(16,width)[:height].astype(bool)
    lane=a[y:y+height,x:x+width]
    pix=np.unique(lane[mask])
    if len(pix)!=1 or pix[0]==0 or palette[pix[0]].min()<180:
        return []
    pen=int(pix[0])
    window=a[y:y+height,max(0,x-8):min(w,x+width+20)]
    bg=int(np.bincount(window.ravel()).argmax())
    if bg==pen or palette[bg].max()>72:
        return []
    allowed=(a==bg)|(a==pen)
    sides=Counter()
    for k in np.flatnonzero(mask.any(1)):
        r=allowed[y+k]
        if not r[x:x+width].all():
            return []
        edge_l=np.flatnonzero(~r[:x])
        edge_r=np.flatnonzero(~r[x+width:])
        left=int(edge_l[-1])+1 if edge_l.size else 0
        right=x+width+int(edge_r[0]) if edge_r.size else w
        sides[left,right]+=1
    (l,r),support=sides.most_common(1)[0]
    if support*4 < sum(sides.values())*3 or not 76<=r-l<=min(300,w-16):
        return []
    rows=allowed[:,l:r].all(1)
    before=np.flatnonzero(~rows[:y])
    after=np.flatnonzero(~rows[y:])
    top=int(before[-1])+1 if before.size else 0
    bottom=y+int(after[0]) if after.size else h
    if not (64<=bottom-top<=260 and y+height<=bottom):
        return []
    vertical=[~allowed[top:bottom,edge] for edge in (l-1,r) if 0<=edge<w]
    horizontal=[~allowed[edge,l:r] for edge in (top-1,bottom) if 0<=edge<h]
    if not (vertical and max(v.sum()*4 for v in vertical)>=3*(bottom-top)
            and horizontal and max(v.sum()*4 for v in horizontal)>=3*(r-l)):
        return []
    ink=a[top:bottom,l:r]==pen
    if not ink.any() or ink[:,[0,-1]].any():
        return []
    spans=_ink_runs(ink.any(1))
    if not 5<=len(spans)<=18 or any(not 9<=b-t<=12 for t,b in spans):
        return []
    deltas=np.diff(spans[:,0])
    pitches=[d for d in range(11,16) if (deltas==d).sum()>=3 and np.isin(deltas,(d,2*d)).all()]
    if len(pitches)!=1:
        return []
    pitch=pitches[0]
    accepted=[]
    for lead in range(1,4):
        out=[]
        for begin,end in spans:
            t=int(begin)-lead
            if t<0 or t+pitch>len(ink) or end>t+pitch or ink[t:begin].any():
                break
            physical=ink[t:t+pitch]
            full=np.pad(physical,((0,16-pitch),(0,0)))
            got=_spaced_line(full,bearings.strokes)
            if not got:
                break
            off,line=got
            if sum(has_japanese_letters(c) for c,_,_ in line)<3:
                break
            width=max(line[-1][1]+line[-1][2],int(np.flatnonzero(full.any(0))[-1])+1-off)
            if off+width>r-l or (physical[:,:off]).any() or physical[:,off+width:].any():
                break
            out.append((l+off,top+t,width,line,physical[:,off:off+width]))
        if len(out)==len(spans) and max(v[0] for v in out)-min(v[0] for v in out)<=1:
            accepted.append(out)
    if len(accepted)!=1:
        return []
    pigment_y,pigment_x=np.nonzero(mask)
    ox,oy=pigment_x+x,pigment_y+y
    proven=[]
    for l,t,width,line,shape in accepted[0]:
        if (len(ox) and ((l<=ox)&(ox<l+width)&(t<=oy)&(oy<t+pitch)).all()
                and shape[oy-t,ox-l].all()):
            proven.append((l,t))
    if len(proven)!=1:
        return []
    out=[]
    for l,t,width,line,shape in accepted[0]:
        bounds=[l,t,r,t+pitch]
        o=_small_bitmap_region(a,palette,(),_sample_styles,l,t,width,pitch,shape,bg,line,None,12,bounds,"left")
        o.pop("font_size",None)
        if len(o["styles"])!=1:
            return []
        o.update(source_default_style=next(iter(o["styles"])),preserve_right_margin=True)
        out.append(o)
    return out


def _recover_exact_sidebar_rows(a, palette, tables, profiles, bearings, prior):
    """Tightly spaced native captions on a plain side lane; keep unresolved rows intact."""
    h,w=a.shape
    if not (100<=h<=480 and 192<=w<=640 and prior and len(prior)<=16
            and all(r.get("uncertain") and r.get("kind")=="fixed" for r in prior)):
        return None
    colors, counts=np.unique(a,return_counts=True)
    if len(colors)!=2 or counts.min()*6>a.size:
        return None
    bg,pen=(int(i) for i in colors[np.argsort(counts)[::-1]])
    if pen==0 or palette[bg].max()>72 or palette[pen].min()<190:
        return None
    ink=a==pen
    yy,xx=np.where(ink)
    if not len(xx) or int(xx.min())*3<w or int(xx.max())>=w-2:
        return None
    spans=_ink_runs(ink.any(1))
    if not 3<=len(spans)<=40 or any(not 9<=z-y<=12 for y,z in spans):
        return None
    steps=np.diff(spans[:,0])
    if not np.any(steps==12) or not np.all((steps>=12)&(steps<=48)&(np.minimum(steps%12,(-steps)%12)<=1)):
        return None
    found=[]
    for top,end in spans:
        if top+12>h or np.any(ink[end:top+12]):
            continue
        row=ink[top:end]
        columns=np.flatnonzero(row.any(0))
        left,right=int(columns[0]),int(columns[-1])+1
        if right-left<24:
            continue
        reads={}
        for x in range(max(0,left-3),left+1):
            for pad in range(17-len(row)):
                for ext in range(5):
                    mask=np.pad(row[:,x:right],((pad,16-len(row)-pad),(0,ext)))
                    options=[bearings.decode_cells(mask,p) for p in profiles]
                    q=_spaced_line(mask,bearings.strokes,compact=True)
                    if q and q[0]==0:
                        options.append(q[1])
                    q=bearings._decode_tracked(mask,"strokes")
                    if q and q[0]==0:
                        options.append(q[1])
                    for seq in options:
                        if (seq and sum(has_japanese_letters(c) for c,_,_ in seq)>=2
                                and all(0<=d<right-x for _,d,_ in seq)):
                            reads["".join(c for c,_,_ in seq).strip()]=(x,seq,pad)
        if len(reads)!=1:
            continue
        x,seq,pad=next(iter(reads.values()))
        found.append((int(top),x,right,seq,pad))
    if len(found)*4<len(spans)*3 or len(found)<3:
        return None
    phases=Counter(v[-1] for v in found)
    phase,n=phases.most_common(1)[0]
    if n*4<len(spans)*3:
        return None
    recovered=[]
    for y,x,right,seq,pad in found:
        if pad!=phase:
            continue
        bounds=[x,y,w,y+12]
        r=_small_bitmap_region(a,palette,tables,_sample_styles,x,y,right-x,12,
                  ink[y:y+12,x:right],bg,list(seq),None,12,bounds,"left")
        r.pop("font_size",None)
        if len(r["styles"])==1 and set(COLOR.findall(r["text"]))==set(r["styles"]):
            r["source_default_style"]=next(iter(r["styles"]))
        recovered.append(r)
    def relation(old,new):
        """One uncertain fragment can overlap metadata of a neighboring row."""
        if not old.get("ink"):return False,False
        w0,h0=old["width"],old["height"]
        clip=old.get("clip_top",0)
        if old.get("scale",1)!=1 or clip<0 or clip+h0>16:
            return False,False
        bits=_unpack_mask(old["ink"], count=16*w0).reshape(16,w0)[clip:clip+h0]
        y,x=np.nonzero(bits)
        if not len(x):return False,False
        x,y=x+old["x"],y+old["y"]
        inside=(x>=new["x"])&(x<new["x"]+new["width"])&(y>=new["y"])&(y<new["y"]+new["height"])
        return bool(inside.any()),bool(inside.all())
    # If a prior fragment spans protected ink outside this proof, leave both alone.
    accepted=[]
    for r in recovered:
        if all(not overlaps or wholly for overlaps,wholly in (relation(old,r) for old in prior)):
            accepted.append(r)
    if not accepted:
        return None
    removed=[old for old in prior if any(relation(old,r)[1] for r in accepted)]
    return ([old for old in prior if old not in removed]+accepted) if removed else None


def _restore_ruled_card_lines(a,palette,bearings,prior):
    """Join full native rows over a separately witnessed ruled-panel backing."""
    h,w=a.shape
    if not (42<=h<=168 and 128<=w<=480 and 5<=len(prior)<=32):
        return prior
    if not all(r.get("uncertain") and r.get("kind")=="fixed" and r.get("ink")
               and not r.get("frame") for r in prior):
        return prior
    rim=a[0,0]
    if not (np.all(a[[0,-1]]==rim) and np.all(a[:,[0,-1]]==rim)):
        return prior
    colors,counts=np.unique(a[1:-1,1:-1],return_counts=True)
    if len(colors)!=3 or rim in colors:
        return prior
    bg=colors[counts.argmax()]
    other=colors[colors!=bg]
    rule,pen=sorted(other,key=lambda x:int(palette[x].astype(int).sum()))
    if (np.abs(palette[pen].astype(int)-palette[rule]).max()<100
            or np.abs(palette[pen].astype(int)-palette[bg]).max()<100):
        return prior
    visible=(a!=pen)&(a!=rim)
    ruled=a==rule
    def rails(axis):
        n=ruled.sum(axis)
        return np.flatnonzero((n>=8)&(4*n>=3*visible.sum(axis)))
    ylines,xlines=rails(1),rails(0)
    def periodic(offsets,edge):
        if len(offsets)<3:
            return False
        pitch=int(offsets[0])
        return (8<=pitch<=32 and np.all(np.diff(offsets)==pitch)
                and 1<=edge-int(offsets[-1])<=pitch+1)
    if not periodic(ylines,h-1) or not periodic(xlines,w-1):
        return prior
    fill=np.full_like(a,bg)
    fill[ylines,:]=rule;fill[:,xlines]=rule
    fill[[0,-1]]=rim;fill[:,[0,-1]]=rim
    ink=a==pen
    if not np.array_equal(a[~ink],fill[~ink]):
        return prior
    bands=_ink_runs(ink.any(1))
    if not 3<=len(bands)<=8:
        return prior
    steps=np.diff(bands[:,0])
    if not 12<=steps[0]<=18 or not np.all(steps==steps[0]):
        return prior
    matched=[]
    for t,bottom in bands:
        t,bottom=int(t),int(bottom)
        local=ink[t:bottom]
        if not 9<=bottom-t<=12:
            return prior
        hits=[]
        for pad in range(17-(bottom-t)):
            p=np.pad(local,((pad,16-(bottom-t)-pad),(0,0)))
            if q:=_spaced_line(p,bearings.strokes):
                hits.append((pad,q))
        if len(hits)!=1:
            return prior
        pad,(x,seq)=hits[0]
        end=x+max(off+span for _,off,span in seq)
        side=np.flatnonzero(local.any(0))
        if not (1<=x<=side[0] and side[-1]<end<w-1):
            return prior
        text="".join(c for c,_,_ in seq)
        if sum(has_japanese_letters(c) for c in text)<2:
            return prior
        matched.append((t,bottom,pad,x,end,seq,text))
    if len({p[2] for p in matched})!=1 or np.ptp([r[3] for r in matched[1:]])>2:
        return prior
    old_by=defaultdict(list)
    for old in prior:
        x,y,ow,oh=(old[k] for k in ("x","y","width","height"))
        clip=old.get("clip_top",0)
        if not (0<=clip<=16-oh and 0<=x<=w-ow and 0<=y<=h-oh):
            return prior
        p=_unpack_pixels(old["ink"])
        sub=np.unpackbits(p,count=16*ow).reshape(16,ow)[clip:clip+oh].astype(bool)
        yy,xx=np.nonzero(sub)
        if not len(xx) or (sub & ~ink[y:y+oh,x:x+ow]).any():
            return prior
        for i,(t,bottom,_,gx,end,_,text) in enumerate(matched):
            if t<=yy.min()+y<=yy.max()+y<bottom and gx<=xx.min()+x<=xx.max()+x<end:
                if COLOR.sub("",old["text"]) not in text:
                    return prior
                old_by[i].append(old)
                break
        else:
            return prior
    if any(not old_by[i] for i in range(len(matched))):
        return prior
    added,removed=[],set()
    for i,(t,bottom,pad,x,end,seq,text) in enumerate(matched):
        group=old_by[i]
        if len(group)<2:
            continue
        h2=max(12,bottom-t)
        if t+h2>=h-1 or ink[bottom:t+h2].any():
            return prior
        w2=end-x
        mask=ink[t:t+h2,x:end]
        bounds=[x,t,end,t+h2]
        r=_small_bitmap_region(a,palette,(),_sample_styles,x,t,w2,h2,mask,fill[t:t+h2,x:end],
                                  seq,None,12,bounds,"left",np.zeros_like(mask))
        r.pop("font_size",None)
        if len(r["styles"])!=1:
            return prior
        r["source_default_style"]=next(iter(r["styles"]))
        added.append(r)
        removed.update(map(id,group))
    return [r for r in prior if id(r) not in removed]+added if added else prior


def _complete_solid_caption_prefix(a, palette, tables, prior):
    """Read a full native caption when the old fragment lies on the same solid strip."""
    from core.engines.rm_windows_bitmap_font import _windows_cells, exact_cells

    h,w = a.shape
    if not (80 <= w <= 768 and 64 <= h <= 640 and prior.get("kind") == "fixed"
            and 6 <= prior["width"] <= 48 and 8 <= prior["height"] <= 16
            and prior.get("ink_palette") and not prior.get("outline") and prior.get("shadow") is None):
        return
    old = COLOR.sub("",prior["text"]).strip()
    if not 2 <= len(old) <= 4 or not has_japanese_letters(old):
        return
    colors = set(zlib.decompress(bytes.fromhex(prior["ink_palette"])))
    if len(colors) != 1 or not (font := _windows_cells("MS PGothic",12,16)):
        return
    pen, = colors
    x = prior["x"]
    picks = []
    for y in range(max(0,prior["y"]-2),min(h-16,prior["y"]+5)+1):
        area = a[y:y+16]
        patch = area[:,x:x+prior["width"]]
        counts = np.bincount(patch.ravel())
        paper = int(counts.argmax())
        if (paper==pen or counts[paper] < .6*patch.size or np.abs(
                palette[pen].astype(np.int16)-palette[paper]).max() < 90):
            continue
        broad = ((area==paper)|(area==pen)).all(0)
        if not broad[x:x+prior["width"]].all():
            continue
        edges = _ink_runs(broad)
        left,right = next((int(l),int(r)) for l,r in edges if l<=x<r)
        if right-left < prior["width"]+24:
            continue
        ink = area[:,left:right] == pen
        found = exact_cells(ink,font,left_bearing=8)
        if not found:
            continue
        text = "".join(c for c,_,_ in found)
        if not (text.startswith(old) and len(text) >= len(old)+3 and
                sum(has_japanese_letters(c) for c in text) >= 4):
            continue
        start = found[0][1]
        right0 = found[-1][1]+found[-1][2]
        if abs(left+start-x) > 2:
            continue
        line = [(c,l-start,d) for c,l,d in found]
        body = ink[:,start:right0]
        q = _sample_styles((left+start,y,left+right0,1,[line],body,
                            np.full(body.shape,paper,a.dtype),None,"spaced"),a,palette,tables)
        bounds = [left+start,y,right,y+16]
        q.update(kind="fixed", limits=bounds, placement={"align":"left","bounds":bounds.copy()})
        picks.append(q)
    return picks[0] if len(picks)==1 else None


def _recover_rule_prefixed_row(a, palette, bearings, previous):
    """Keep a detached drawn rule while reading the adjacent stock-font row."""
    h,w=a.shape
    if (not (96<=w<=768 and 32<=h<=768) or previous.get("frame")
            or previous.get("kind")!="fixed" or len(previous.get("advances", ()))!=1):
        return
    colors, counts = np.unique(a, return_counts=True)
    if len(colors)!=2:
        return
    paper=colors[counts.argmax()]
    if counts.max()<.87*a.size:
        return
    pen=colors[colors!=paper][0]
    stop=previous["y"]-previous.get("clip_top",0)
    low=max(0,stop-26)
    if not 12<=stop<=h:
        return
    marks=a[low:stop]==pen
    active=np.flatnonzero(marks.any(1))
    if not len(active):
        return
    top,last=int(active[0]),int(active[-1])+1
    if last-top>13 or np.any(np.diff(active)>1):
        return
    row=marks[top:last]
    xs=np.flatnonzero(row.any(0))
    if not len(xs):
        return
    first=int(xs[0])
    lines=[]
    for y, lane in enumerate(row):
        if not lane[first]:
            continue
        ends=np.flatnonzero(~lane[first:])
        right=first+int(ends[0]) if len(ends) else w
        if not 24<=right-first<=min(w//3,84) or right>=w-24:
            continue
        neighbors=row[max(0,y-1):min(len(row),y+2),max(0,first-1):right+1].copy()
        neighbors[min(y,1),first-max(0,first-1):right-max(0,first-1)]=False
        if neighbors.any() or row[:,:right].sum()!=right-first:
            continue
        lines.append(right)
    if len(lines)!=1:
        return
    left=lines[0]
    picks=[]
    for y in range(max(0,low+last-16),low+top+1):
        height=min(16,stop-y)
        if not 11<=height<=16:
            continue
        foreground=a[y:y+height,left:]==pen
        q=_spaced_line(np.pad(foreground,((0,16-height),(0,0))),bearings.strokes)
        if not q or sum(has_japanese_letters(c) for c,_,_ in q[1])<4:
            continue
        start,text=q
        used=np.flatnonzero(foreground.any(0))
        if start<0 or (foreground[:,:start]).any():
            continue
        right=min(w-left,max(int(used[-1])+1,start+max(x+s for _,x,s in text)))
        cuts=[0,*[x for _,x,_ in text[1:]],right-start]
        if min(np.diff(cuts))<=0:
            continue
        cells=[(c,x,r-x) for (c,_,_),x,r in zip(text,cuts,cuts[1:])]
        picks.append((left+start,y,right-start,height,cells))
    if len(picks)!=1:
        return
    x,y,width,height,cells=picks[0]
    body=a[y:y+height,x:x+width]==pen
    bounds=[x,y,x+width,y+height]
    recovered=_small_bitmap_region(a,palette,(),_sample_styles,x,y,width,height,body,
                    np.full(body.shape,paper,np.uint8),cells,None,12,bounds,"left",np.zeros_like(body))
    recovered.pop("font_size",None)
    recovered.pop("shadow_palette",None)
    if len(recovered["styles"])==1:
        recovered["source_default_style"]=next(iter(recovered["styles"]))
        return recovered


def _underlined_edge_caption(a, palette, tables, bearings):
    """Recover a complete stock row without taking ownership of its drawn rule."""
    h, w = a.shape
    if not (12 <= h <= 16 and 36 <= w <= 240):
        return
    paper = a[0, -1]
    if not np.all(a[:, -1] == paper):
        return
    changed = a != paper
    active = np.flatnonzero(changed.any(1))
    if not len(active):
        return
    rule = int(active[-1])
    if rule < 10 or rule == h - 1:
        return
    columns = np.flatnonzero(changed[rule])
    if len(columns) < w * .65 or np.any(np.diff(columns) != 1):
        return
    shadows = np.unique(a[rule - 1][changed[rule - 1]])
    if len(shadows) != 1:
        return
    shade = int(shadows[0])
    body = a[:rule]
    ink = (body != paper) & (body != shade)
    lanes = [np.unique(row[mask]) for row, mask in zip(body, ink)]
    pens = set().union(*(set(lane) for lane in lanes))
    if (len(pens) < 2 or any(len(lane) > 1 for lane in lanes)
            or not set(a[rule, columns]).issubset(pens) or not ink[0].any()):
        return
    cast = _cast_shadow(ink)
    if not np.array_equal(body == shade, cast):
        return
    picks = []
    for clip in range(17 - rule):
        blank = ((clip, 16 - rule - clip), (0, 0))
        mask = np.pad(ink, blank)
        read = _spaced_line(mask, bearings.strokes)
        if not read:
            continue
        x, line = read
        if len(line) < 4 or sum(has_japanese_letters(c) for c, _, _ in line) < 2:
            continue
        used = np.flatnonzero((ink | cast).any(0))
        end = max(x + line[-1][1] + line[-1][2], int(used[-1]) + 1)
        if not (columns[0] <= x <= used[0] and end <= columns[-1] + 1):
            continue
        picks.append((clip, x, end, line, mask))
    if len(picks) != 1:
        return
    clip, x, end, line, mask = picks[0]
    backing = np.full((16, end - x), paper, np.uint8)
    area = backing.copy()
    area[clip:clip + rule] = a[:rule, x:end]
    q = _sample_styles((0, 0, end - x, 1, [line], mask[:, x:end], backing, shade, "spaced"),
                       area, palette, tables)
    bounds = [x, 0, end, rule]
    q.update(x=x, y=0, height=rule, kind="fixed", clip_top=clip,
             limits=bounds, placement={"align": "left", "bounds": bounds.copy()})
    return q


def _recover_two_tight_title_rows(a, pal, bearings, old):
    """Separate two exactly read title rows from a witnessed striped fill."""
    if len(old)!=2:
        return
    seeds=sorted(old,key=lambda q:q['y'])
    if not all(q.get('uncertain') and q.get('clip_top') and q.get('ink_palette') and q.get('kind')=='fixed' for q in seeds):
        return
    paint=[set(zlib.decompress(bytes.fromhex(q['ink_palette']))) for q in seeds]
    if len(paint[0])!=1 or paint[0]!=paint[1]:
        return
    pen=next(iter(paint[0]))
    top, second=(q['y']-q['clip_top'] for q in seeds)
    pitch=second-top; bottom=second+16
    h,w=a.shape
    if not (64<=w<=256 and 10<=pitch<=14 and 1<=top and bottom+3<=h):
        return
    view=a[top:bottom]
    quiet=a[bottom:bottom+3]
    fg=(view==pen)&(quiet[:1]!=pen)
    hit=np.flatnonzero(fg.any(0))
    if not len(hit): return
    left,right=max(0,int(hit[0])-3),min(w,int(hit[-1])+4)
    if any(q['x']<left or q['x']+q['width']>right or q['y']<top or q['y']+q['height']>bottom for q in seeds):
        return
    patch=view[:,left:right]
    donor=quiet[:,left:right]
    if not np.all(donor==donor[:1]) or len(np.unique(donor))<3:return
    f=fg[:,left:right]
    separators=[j for j in range(pitch-1,pitch+3) if not f[j].any()]
    if len(separators)!=1:return
    split=separators[0]
    out=[]
    for y,clip0,clip1 in [(0,0,split),(pitch,split+1,len(f))]:
        s=f[y:y+16].copy();s[:max(0,clip0-y)]=False;s[max(0,clip1-y):]=False
        q=_spaced_line(s,bearings.strokes)
        if not q or sum(has_japanese_letters(c) for c,_,_ in q[1])<4:return
        start,seq=q
        cuts=[start,*[start+x for _,x,_ in seq[1:]],max(start+sum(v for _,_,v in seq),int(np.flatnonzero(s.any(0))[-1])+1)]
        if max(cuts)>right-left or min(np.diff(cuts))<=0:return
        letters=[(c,l,r-l) for (c,_,_),l,r in zip(seq,cuts,cuts[1:])]
        if start:letters.insert(0,(' ',0,start))
        out.append((s,letters))
    p=np.pad(f,2)
    near=np.logical_or.reduce([p[y:y+len(f),x:x+f.shape[1]] for y in range(1,4) for x in range(1,4)])
    rim=np.logical_or.reduce([p[y:y+len(f),x:x+f.shape[1]] for y in range(5) for x in range(5)])
    extras=(patch!=donor[:1])&~f
    ids,counts=np.unique(patch[extras],return_counts=True)
    idx=sorted(zip(counts,ids),reverse=True)
    if not 2<=len(idx)<=3 or (len(idx)==3 and idx[-1][0]>1) or idx[1][0]<f.sum()//4:
        return
    shades = [int(item[1]) for item in idx[:2]]
    outer = [i for i in shades if np.any(extras & (patch == i) & ~near)]
    if len(outer) != 1:
        return
    color = outer[0]
    other = next(i for i in shades if i != color)
    white=extras&(patch==color);gray=extras&(patch==other)
    if (white&~rim).any() or (gray&~near).any() or not (white&~near).any():return
    border=white|gray
    if not border[split].any():return
    width=right-left; height=bottom-top
    packed=np.concatenate((patch[:16],patch[pitch:pitch+16]))
    shadow=np.zeros_like(packed,bool);shadow[:pitch]=border[:pitch];shadow[16:]=border[pitch:]
    text=_sample_styles((0,0,width,2,[cells for _,cells in out],np.concatenate([v for v,_ in out]),
                  np.broadcast_to(donor[:1],packed.shape),color,"anchored"),packed,pal,())
    z=lambda x:_pack_pixels(x)
    bounds=[left,top,right,bottom]
    text.update(x=left,y=top,width=width,height=height,row_pitch=pitch,source_baselines=[0,pitch],
      source_background=z(np.broadcast_to(donor[:1],patch.shape)),kind='fixed',outline=8,
      placement={'align':'center','bounds':bounds.copy()},limits=bounds,
      source_shadow=z(np.packbits(shadow)),source_shadow_colors=z(packed[shadow]),
      preserved_pixels=[[int(x),int(y)] for y,x in np.argwhere(extras&~border)])
    text['source_default_style']=next(iter(text['styles']))
    return text


def _complete_tight_rail_rows(a, palette, bearings, regions):
    """Complete a fragment only in its precisely witnessed writable band."""
    h, w = a.shape
    if w < 96 or h < 24:
        return regions
    result = {}
    for old in regions:
        if (not old.get("uncertain") or old.get("kind") != "fixed" or old.get("frame")
                or not old.get("clip_top") or len(old["advances"]) != 1
                or not old.get("ink_palette") or not old.get("ink")):
            continue
        x, y, rw, rh = (old[k] for k in ("x", "y", "width", "height"))
        if not (12 <= rw <= 48 and 8 <= rh <= 12 and old["clip_top"] + rh <= 16):
            continue
        cols = np.arange(max(0, x - 96), min(w, x + rw + 48))
        left = int(cols[0])
        unique = set(zlib.decompress(bytes.fromhex(old["ink_palette"])))
        if len(unique) != 1:
            continue
        pen = next(iter(unique))
        raw = _unpack_pixels(old["ink"])
        clip = old["clip_top"]
        old_ink = np.unpackbits(raw, count=16*rw).reshape(16,rw)[clip:clip+rh].astype(bool)
        reads = {}
        ambiguous = False
        for t in range(max(0,y+rh-12), min(y,h-12)+1):
            strip = a[t:t+12, cols]
            mask = strip == pen
            if not np.array_equal(mask[y-t:y-t+rh,x-left:x-left+rw], old_ink):
                continue
            witnessed = set()
            for pitch in range(2,7):
                for start in range(x+rw, min(x+rw+12,w)):
                    if start + 3*pitch > cols[-1]+1:
                        break
                    right = strip[:,start-left:start-left+3*pitch]
                    tile = right[:,:pitch]
                    if ((tile == pen).any() or len(np.unique(tile)) != 2
                            or not np.array_equal(right[:,:-pitch],right[:,pitch:])
                            or not (tile != tile[:,:1]).any()):
                        continue
                    if np.any(np.abs(palette[int(pen)].astype(int) - palette[np.unique(tile)].astype(int)).max(1) < 80):
                        continue
                    base = tile[:,(cols-start)%pitch]
                    evidence = base.tobytes()
                    if evidence in witnessed:
                        continue
                    witnessed.add(evidence)
                    ok = ((strip == base) | mask).all(0)
                    if not ok[x-left:x-left+rw].all():
                        continue
                    bad = cols[~ok]
                    l = max(int(left),max((int(q)+1 for q in bad if q < x),default=left))
                    r = min(int(cols[-1])+1,min((int(q) for q in bad if q >= x+rw),default=int(cols[-1])+1))
                    xs = cols[l-left:r-left][mask[:,l-left:r-left].any(0)]
                    if not len(xs) or xs[0]-l<3*pitch or r-xs[-1]-1<3*pitch:
                        continue
                    groups = np.split(xs, np.flatnonzero(np.diff(xs)>=8)+1)
                    field = next((g for g in groups if g[0]<x+rw and x<=g[-1]),None)
                    if field is None or not np.all(np.isin(xs[(xs>=x)&(xs<x+rw)],field)):
                        continue
                    f1, f2 = int(field[0]),int(field[-1])+1
                    q1,q2=max(l,f1-3),min(r,f2+3)
                    physical = mask[:,q1-left:q2-left]
                    if not 10 <= int(physical.any(1).sum()) <= 12:
                        continue
                    for pad in range(5):
                        found = _spaced_line(np.pad(physical,((pad,4-pad),(0,0))),bearings.strokes)
                        if not found:
                            continue
                        offset, seq = found
                        gx = q1+offset
                        width = max(i+k for _,i,k in seq)
                        text = "".join(ch for ch,_,_ in seq)
                        prior = COLOR.sub("",old["text"])
                        if (not prior or prior not in text or text == prior or len(text)<3
                                or sum(has_japanese_letters(c) for c in text)<2
                                or gx > f1 or gx+width < f2 or gx+width>q2
                                or not gx <= x < x+rw <= gx+width):
                            continue
                        box = [gx,t,gx+width,t+12]
                        if any(gx < r["x"]+r["width"] and r["x"]<gx+width and
                               t <r["y"]+r["height"] and r["y"]<t+12 for r in regions if r is not old):
                            continue
                        signature = tuple(box),tuple(seq),pad
                        pixels = base[:,gx-left:gx-left+width]
                        if signature in reads and not np.array_equal(reads[signature],pixels):
                            ambiguous = True
                        reads[signature] = pixels
        if ambiguous or len(reads) != 1:
            continue
        (box,seq,_),pixels = reads.popitem()
        gx,t,edge,bt = box
        mask = a[t:bt,gx:edge] == pen
        row = _small_bitmap_region(a,palette,(),_sample_styles,gx,t,edge-gx,12,
                                  mask,pixels,list(seq),None,12,list(box),"left",np.zeros_like(mask))
        row.pop("font_size",None)
        if row["atlas"] is None and len(row["styles"])==1:
            row["source_default_style"]=next(iter(row["styles"]))
        result[id(old)] = row
    def overlaps(new, other):
        l,t,r,b = new["limits"]
        L,T,R,B = other["limits"]
        return l < R and L < r and t < B and T < b

    return [candidate if (candidate := result.get(id(old))) is not None and not any(
        other is not candidate and overlaps(candidate,other) for other in result.values()
    ) else old for old in regions]


def _adjacent_cast_card_rows(a, palette, tables, bearings, anchors):
    """Use an exact card row's two exposed fill rails for its adjacent baselines."""
    h, w = a.shape
    result = {}
    for row in anchors:
        x, y = row["x"], row["y"]
        right = row.get("placement", {}).get("bounds", [0, 0, 0, 0])[2]
        shade = row.get("shadow")
        if (row.get("uncertain") or row.get("clip_top") or row["height"] != 16
                or row.get("kind") != "fixed" or shade is None or x < 5 or y < 8
                or not x + 28 <= right <= min(w - 8, x + 180)):
            continue
        left = x - 3
        for top in (y - 16, y + 16):
            if top < 8 or top + 24 > h or any(q["y"] < top + 16 and top < q["y"] + q["height"]
                                               for q in anchors):
                continue
            slab = a[top:top+16, left:right]
            bg = slab[:, :1]
            if (not np.all(slab[:, :2] == bg) or not np.all(slab[:, -2:] == bg)
                    or np.unique(bg).size < 6 or (bg == shade).any()
                    or not np.any(a[top:top+16, right:right+4] != bg)):
                continue
            shadow = slab == shade
            if shadow.sum() < 20:
                continue
            delta = np.abs(palette[slab].astype(np.int16) - palette[bg]).max(2)
            ink = (delta > 8) & ~shadow
            cast = _cast_shadow(ink)
            stray = (slab != bg) & ~ink & ~shadow
            if stray.sum() > 4 or not np.array_equal(cast, shadow):
                continue
            match = _spaced_line(ink, bearings.strokes)
            if not match:
                continue
            start, letters = match
            value = "".join(ch for ch, _, _ in letters)
            if (abs(left + start - x) > 2 or not (
                sum(has_japanese_letters(ch) for ch in value) >= 4
                or re.fullmatch(r"[A-Za-z]{2,}(?: +[A-Za-z]{2,}){2,}", value)
            )):
                continue
            bounds = [left + start, top, right, top + 16]
            base = np.where(stray[:, start:], slab[:, start:], bg)
            spec = (left + start, top, right, 1, [letters], ink[:, start:], base, shade, "spaced")
            q = _sample_styles(spec, a, palette, tables)
            q.update(kind="fixed", limits=bounds, placement={"align": "left", "bounds": bounds.copy()})
            if stray.any():
                q["preserved_pixels"] = [[int(xx), int(yy)] for yy, xx in np.argwhere(stray[:, start:])]
            result[(top, left + start)] = q
    return list(result.values())


def _centered_credit_latin_gap(a, palette, tables, bearings, prior, transparency):
    """Read a Latin credit only between independent centered stock captions."""
    h,w = a.shape
    if not (3 <= len(prior) <= 12 and 56 <= h <= 256 and 70 <= w <= 512):
        return []
    colors, counts = np.unique(a, return_counts=True)
    if len(colors) != 3 or counts.max() < .72*a.size:
        return []
    paper = int(colors[counts.argmax()])
    if transparency is not None and transparency != paper:
        return []
    shade, pen = sorted((int(c) for c in colors if c != paper),key=lambda c:int(palette[c].sum()))
    if palette[shade].max() > 90 or palette[pen].min() < 138:
        return []
    ink = a == pen
    cast = _cast_shadow(ink)
    if not np.array_equal(cast, a == shade):
        return []

    def centered(y):
        if not 0 <= y <= h-16:
            return False
        xs = np.flatnonzero(ink[y:y+16].any(0))
        return len(xs) > 12 and abs(int(xs[0])+int(xs[-1])+1-w) <= 8

    anchors = {q["y"] for q in prior if q.get("kind") == "fixed" and q.get("height") == 16
               and not q.get("clip_top") and has_japanese_letters(COLOR.sub("",q["text"]))
               and centered(q["y"])}
    if len(anchors) < 3:
        return []
    candidates = []
    for top in sorted(anchors):
        y = top+16
        if y+16 not in anchors or not centered(y) or any(
                q["y"] < y+16 and y < q["y"]+q["height"] for q in prior):
            continue
        slab = ink[y:y+16]
        mask = cast[y:y+16]
        local = _cast_shadow(slab)
        if not np.array_equal(mask,local):
            continue
        found = _spaced_line(slab,bearings.strokes)
        if not found:
            continue
        start, line = found
        text = unicodedata.normalize("NFKC","".join(c for c,_,_ in line))
        if (not re.fullmatch(r"[A-Za-z][A-Za-z0-9&.' -]*",text)
                or sum(c.isalpha() for c in text) < 5):
            continue
        occupied = np.flatnonzero((slab|mask).any(0))
        end = max(start+line[-1][1]+line[-1][2],int(occupied[-1])+1)
        if not 1 <= start <= occupied[0] or end > w-1:
            continue
        body = slab[:,start:end]
        pack = (start,y,end,1,[line],body,np.full(body.shape,paper,a.dtype),shade,"spaced")
        q = _sample_styles(pack,a,palette,tables)
        bounds = [1,y,w-1,y+16]
        q.update(kind="fixed", limits=bounds, placement={"align":"center","bounds":bounds.copy()},
                 witnessed_latin_lane=True)
        candidates.append(q)
    return candidates


def _witnessed_latin_rows(a, palette, tables, bearings, existing):
    """Recover complete Latin rows on a shared native-font canvas, not standalone artwork."""
    h, w = a.shape
    if len(existing) < 4 or not (96 <= h <= 4096 and 36 <= w <= 512):
        return []
    counts = np.bincount(a.ravel())
    fill = int(counts.argmax())
    if counts[fill] < .85 * a.size or np.count_nonzero(counts) > 12:
        return []
    groups = {}
    for r in existing:
        x, y, shade = r["x"], r["y"], r.get("shadow")
        if (r["height"] == 16 and shade is not None and shade != fill
                and r["width"] >= 24 and 0 <= x < w and 0 <= y <= h - 16
                and has_japanese_letters(COLOR.sub("", r["text"]))):
            groups.setdefault((x, y % 16, shade), set()).add(y)
    if not groups:
        return []
    (left, phase, shade), anchors = max(groups.items(), key=lambda pair: len(pair[1]))
    if len(anchors) < 4 or max(anchors) - min(anchors) < 48:
        return []

    def cast_mask(ink):
        cast = _shift_ink(ink)
        return cast & ~ink

    colors = {}
    for y in anchors:
        slab = a[y:y + 16, left:]
        ink = (slab != fill) & (slab != shade)
        if ink.any() and np.array_equal(cast_mask(ink), slab == shade):
            for color in np.unique(slab[ink]):
                colors[int(color)] = colors.get(int(color), 0) + 1

    rows = []
    for y in range(phase, h - 15, 16):
        if any(r["y"] < y + 16 and y < r["y"] + r["height"] for r in existing):
            continue
        source = a[y:y + 16]
        if np.any(source[:, :left] != fill):
            continue
        slab = source[:, left:]
        shadow = slab == shade
        if not shadow.any():
            continue
        ink = (slab != fill) & ~shadow
        if (not ink.any() or any(colors.get(int(i), 0) < 3 for i in np.unique(slab[ink]))
                or ink[-1].any() or ink[:, -1].any() or not np.array_equal(cast_mask(ink), shadow)):
            continue
        if not (hit := _spaced_line(ink, bearings.strokes)):
            continue
        start, glyphs = hit
        value = "".join(ch for ch, _, _ in glyphs)
        if value and unicodedata.category(value[0]).startswith("P"):
            value = value[1:].lstrip()
        if start > 6 or not re.fullmatch(r"[A-Za-z]{2,}(?: +[A-Za-z]{2,})*", value):
            continue
        if sum(ch.isalpha() for ch in value) < 5:
            continue
        right = max(max(dx + advance for _, dx, advance in glyphs) + start,
                    int(np.flatnonzero((ink | shadow).any(0))[-1]) + 1)
        if right > slab.shape[1]:
            continue
        mask = ink[:, start:right]
        spec = (left + start, y, left + right, 1, [glyphs], mask,
                np.full(mask.shape, fill, a.dtype), shade, "spaced")
        row = _sample_styles(spec, a, palette, tables)
        bounds = [left + start, y, left + right, y + 16]
        row.update(kind="fixed", limits=bounds, placement={"align": "left", "bounds": bounds.copy()})
        rows.append(row)
    return rows


def _tight_monochrome_rows(a, palette, profiles, bearings, existing):
    """Recover exact rows without borrowing padding from adjacent painted lines."""
    h, w = a.shape
    if not (24 <= h <= 4096 and 36 <= w <= 384):
        return []
    if h > 96 and not existing:
        return []
    plane = _monochrome_ink(a, palette)
    if plane is None:
        return []
    ink, bg, fg = plane
    bands = _ink_runs(ink.any(1))
    missing = [(int(y), int(end), i) for i, (y, end) in enumerate(bands) if not any(
        r["y"] < end and y < r["y"]+r["height"] for r in existing
    )]
    if not missing:
        return []
    if h <= 96:
        if not 2 <= len(bands) <= 4 or not (np.diff(bands[:, 0]) >= 10).all() or not (np.diff(bands[:, 0]) <= 16).all():
            return []
        if bands[0, 0] > 2 and bands[-1, 1] < h-2 and min(np.diff(bands[:, 0])) >= 15:
            return []
    else:
        # On a tall page use the distance to a verified neighbour in the
        # same physical column. Unrelated rows elsewhere cannot vouch for it.
        anchors = [r for r in existing if r.get("kind") == "fixed" and not r.get("uncertain")
                   and r.get("shadow") in (None, bg) and len(r.get("advances", ())) == 1]
        adjacent = []
        for y, end, i in missing:
            if len(existing) >= 8 and i in (0, len(bands)-1) and (y <= 2 or end >= h-2):
                adjacent.append((y, end, i))
                continue
            xs = np.flatnonzero(ink[y:end].any(0))
            if any(10 <= abs(y - r["y"] - r.get("clip_top", 0)) <= 16
                   and xs[0] < r["x"] + r["width"] and r["x"] <= xs[-1] for r in anchors):
                adjacent.append((y, end, i))
        missing = adjacent

    result = []
    phases = []
    for y, end, _ in missing:
        height = end-y
        if not 8 <= height <= 13:
            return []
        xs = np.flatnonzero(ink[y:end].any(0))
        left, right = int(xs[0]), int(xs[-1])+1
        if right-left < 20:
            return []
        view = ink[y:end, left:right]
        matches = {}
        for pad in range(17-height):
            mask = np.pad(view, ((pad, 16-height-pad), (0, 0)))
            reads = {tuple(v) for p in profiles if (v := bearings.decode_cells(mask, p))}
            if not reads and (tracked := bearings._decode_tracked(mask, "strokes")) and tracked[0] == 0:
                reads.add(tuple(tracked[1]))
            for letters in reads:
                if all(0 <= dx < right-left for _, dx, _ in letters):
                    matches[(pad, letters)] = mask
        if len(matches) != 1:
            return []
        (pad, letters), mask = matches.popitem()
        text = "".join(ch for ch, _, _ in letters)
        if sum(has_japanese_letters(ch) for ch in text) < 2 and not (
            h > 96 and len(text.split()) >= 3 and sum(ch.isascii() and ch.isalpha() for ch in text) >= 8
        ):
            return []
        phases.append(pad)
        row = _monochrome_field(mask, list(letters), palette, (), bg, fg, [left, y, right, end], pad)
        if len(row["styles"]) != 1:
            return []
        result.append(row)
    if len(set(phases)) == 1:
        return result
    return []


def _join_grid_indented_quotes(a,palette,tables,regions):
    """Tie individually witnessed rows to a shared fixed-cell quotation."""
    if len(regions)<3 or not (48<=a.shape[0]<=256 and a.shape[1]>=96):
        return regions
    pairs={"「":"」","『":"』","“":"”"}
    begins=[]
    rows=defaultdict(list)
    for r in regions:
        if (r.get("kind")!="fixed" or r["height"]!=16 or r.get("uncertain")
                or r.get("frame") or r.get("clip_top") or r.get("source_baselines")
                or r.get("row_pitch",16)!=16 or r.get("spills")
                or r.get("shadow") is None or "source_shadow" not in r):
            continue
        text=COLOR.sub("",r["text"])
        advances=r.get("advances",())
        if (not text or "\n" in text or len(advances)!=1 or len(text)!=len(advances[0])
                or len(set(advances[0]))!=1):
            continue
        cell=advances[0][0]
        if not 8<=cell<=16 or len(text)*cell!=r["width"]:
            continue
        row=(r,text,cell)
        rows[r["y"]].append(row)
        if text[0] in pairs and len(text)>=6 and not text.endswith(pairs[text[0]]):
            begins.append(row)

    def unpack(v,key,shape):
        raw=_unpack_pixels(v[key])
        return np.unpackbits(raw,count=shape[0]*shape[1]).reshape(shape).astype(bool)

    removed=set()
    joined=[]
    colors=palette.astype(np.int16)
    for start,text,cell in begins:
        x=start["x"]
        y=start["y"]
        group=[(start,text,cell)]
        close=pairs[text[0]]
        for yy in range(y+16,min(a.shape[0]-15,y+16*7),16):
            eligible=[q for q in rows.get(yy,()) if q[2]==cell and x<=q[0]["x"]<=x+2*cell
                      and (q[0]["x"]-x)%cell==0 and len(q[1])>=5
                      and q[1][0] not in pairs]
            if len(eligible)!=1:break
            q=eligible[0]
            group.append(q)
            if q[1].endswith(close):break
        if len(group)<3 or not group[-1][1].endswith(close):
            continue
        offsets=[q[0]["x"]-x for q in group[1:]]
        # Two rows confirm an indentation instead of a one-off x shift.
        depth=max(offsets)
        if not depth or offsets.count(depth)<2:
            continue
        titles=[q for q in rows.get(y-16,()) if q[0]["x"]==x and q[2]==cell
                and 2<=len(q[1])<=8 and q[1].endswith(("：",":"))]
        if len(titles)==1:group.insert(0,titles[0])
        y=group[0][0]["y"]
        right=max(q[0]["x"]+q[0]["width"] for q in group)
        height=len(group)*16
        ids={id(q[0]) for q in group}
        if ids & removed or right+3>a.shape[1] or any(q[0]["shadow"]!=start["shadow"] for q in group):
            continue
        raw=a[y:y+height,x:right]
        ref=a[y:y+height,right:right+3]
        ref_colors=colors[ref]
        if np.abs(ref_colors-ref_colors[:,:1]).max(initial=0)>10:
            continue
        ink=np.zeros(raw.shape,bool)
        cast=np.zeros_like(ink)
        bg=raw.copy()
        lines=[]
        for j,(r,value,cell) in enumerate(group):
            w=r["width"]
            dx=r["x"]-x
            span=(slice(16*j,16*j+16),slice(dx,dx+w))
            q=unpack(r,"ink",(16,w)); shadow=unpack(r,"source_shadow",(16,w))
            expected=np.zeros_like(q);expected[1:,1:]=q[:-1,:-1]&~q[1:,1:]
            if not np.array_equal(shadow,expected):
                break
            row_bg=_unpack_pixels(r["background"]).reshape(16,-1)
            if np.any((raw[span]!=row_bg)&~(q|shadow)):
                break
            bg[span]=row_bg
            ink[span]=q;cast[span]=shadow
            lines.append([(c,k*cell,cell) for k,c in enumerate("\u3000"*(dx//cell)+value)])
        else:
            # Every non-text pixel, including the indentation, must continue
            # the same background across the full width of the paragraph.
            if np.abs(colors[bg]-ref_colors[:,:1]).max(initial=0)>10:
                continue
            found=_sample_styles((0,0,right-x,len(group),lines,ink,bg,start["shadow"],"anchored"),raw,palette,tables)
            bound=[x,y,right,y+height]
            found.update(x=x,y=y,kind="fixed",limits=bound,placement={"align":"left","bounds":bound.copy()},
                         source_shadow=_pack_mask(cast),
                         source_shadow_colors=_pack_pixels(raw[cast]))
            removed.update(ids)
            joined.append(found)
    return [r for r in regions if id(r) not in removed]+joined if joined else regions


def _complete_edge_packed_cast(a, palette, bearings, previous):
    """Rejoin packed prose only if every glyph and its full diagonal cast are proved."""
    h,w = a.shape
    if not (h in (24,36,48) and 120<=w<=640 and h//12 < len(previous) <= 24):
        return None
    if not all(r.get("uncertain") and r.get("kind") == "fixed" and r.get("ink")
               and not r.get("frame") and not r.get("spills")
               and r.get("shadow") is not None and len(r["advances"]) == 1 for r in previous):
        return None
    colors,counts=np.unique(a,return_counts=True)
    shadows={r["shadow"] for r in previous}
    if len(colors)!=3 or len(shadows)!=1:
        return None
    shade=shadows.pop()
    if shade not in colors:
        return None
    bg,pen=(int(colors[i]) for i in np.argsort(counts)[::-1] if colors[i]!=shade)
    if np.max(np.abs(palette[pen].astype(int)-palette[bg]))<128:
        return None
    ink,cast=a==pen,a==shade
    expected = _cast_shadow(ink)
    if not cast.any() or not np.array_equal(cast,expected):
        return None
    pitch=12
    bands=_ink_runs(ink.any(1))
    if (len(bands)!=h//pitch or not np.array_equal(bands[:,0],np.arange(0,h,pitch))
            or np.any((bands[:,1]-bands[:,0]<9)|(bands[:,1]-bands[:,0]>=pitch))):
        return None
    spans=[int(np.flatnonzero(ink[t:b].any(0))[-1])+1 for t,b in bands]
    if min(spans[:-1])*3 < 2*w or spans[-1] > max(spans[:-1]):
        return None
    candidates={}
    for pad in range(17-pitch):
        lines=[]
        for t in range(0,h,pitch):
            q=_spaced_line(np.pad(ink[t:t+pitch],((pad,16-pitch-pad),(0,0))),bearings.strokes)
            if not q or q[0] or sum(has_japanese_letters(c) for c,_,_ in q[1])<4:
                break
            line=q[1]
            cuts=[0,*(x for _,x,_ in line[1:]),min(w,line[-1][1]+line[-1][2])]
            if np.any(np.diff(cuts)<=0):
                break
            lines.append([(c,x,z-x) for (c,_,_),x,z in zip(line,cuts,cuts[1:])])
        else:
            candidates[pad]=lines
    if len(candidates)!=1:
        return None
    pad,lines=next(iter(candidates.items()))
    for r in previous:
        x,y,rw,rh=(r[k] for k in ("x","y","width","height"))
        clip=r.get("clip_top",0)
        if not (0<=clip<=16-rh and 0<=x<=w-rw and 0<=y<=h-rh):
            return None
        raw=_unpack_pixels(r["ink"])
        mask=np.unpackbits(raw,count=16*rw).reshape(16,rw)[clip:clip+rh].astype(bool)
        ys=np.flatnonzero(mask.any(1))+y
        if (not len(ys) or ys.min()//pitch!=ys.max()//pitch or (mask & ~ink[y:y+rh,x:x+rw]).any()
                or COLOR.sub("",r["text"]) not in "".join(c for c,_,_ in lines[ys.min()//pitch])):
            return None
    def pack(mat,fill=0):
        return np.vstack([np.pad(mat[i:i+pitch],((pad,16-pitch-pad),(0,0)),constant_values=fill)
                          for i in range(0,h,pitch)])
    area,mask,shadow=pack(a,bg),pack(ink),pack(cast)
    result=_sample_styles((0,0,w,len(lines),lines,mask,np.full((16*len(lines),1),bg,np.uint8),shade,None),
                          area,palette,())
    if len(result["styles"])!=1:
        return None
    bounds=[0,0,w,h]
    result.update(x=0,y=0,height=h,clip_top=pad,row_pitch=pitch,kind="fixed",limits=bounds,uncertain=False,
                  placement={"align":"left","bounds":bounds.copy()},
                  source_shadow=_pack_mask(shadow),
                  source_shadow_colors=_pack_pixels(area[shadow]),
                  source_default_style=next(iter(result["styles"])))
    return result


def _witnessed_solid_cast_paragraph(a, pal, table, b, regs):
    """Rejoin fragmented stock text only if every source stroke and cast is owned."""
    if len(regs)<5:return
    a=np.asarray(a);h,w=a.shape
    if not (47<=h<=112 and 60<=w<=400):return
    shades={r.get('shadow') for r in regs}
    if len(shades)!=1 or None in shades:return
    shade=shades.pop()
    bg=int(np.bincount(a.ravel()).argmax())
    if shade==bg:return
    ink=(a!=bg)&(a!=shade); cast=a==shade
    expected=np.zeros_like(ink);expected[1:,1:]=ink[:-1,:-1]&~ink[1:,1:]
    # Nothing besides the flat fill, the exact glyph ink and its one-pixel cast.
    if not np.array_equal(expected,cast):return
    support=ink|cast
    ys=np.flatnonzero(support.any(1));xs=np.flatnonzero(support.any(0))
    if len(ys)<28 or len(xs)<45:return
    l,pixel_right=int(xs[0]),int(xs[-1])+1
    first,last=int(ys[0]),int(ys[-1])
    out=[]
    for top in range(max(0,first-15),first+1):
        n=(last-top+16)//16; bottom=top+n*16
        if n<3 or n>=len(regs) or bottom>h:continue
        lns=[]; right=pixel_right
        for row in range(n):
            mask=ink[top+16*row:top+16*(row+1),l:]
            got=_spaced_line(mask,b.strokes)
            if not got:break
            offset,s=got
            if offset!=0 or sum(has_japanese_letters(c) for c,_,_ in s)<3:break
            ends=[x for _,x,_ in s[1:]]+[s[-1][1]+s[-1][2]]
            right=max(right,l+ends[-1]);lns.append([(c,x,r-x) for (c,x,_),r in zip(s,ends)])
        else:
            if right>w or not all(l<=r['x'] and r['x']+r['width']<=right and top<=r['y'] and r['y']+r['height']<=bottom for r in regs):
                continue
            out.append((l,top,right,bottom,lns))
    if len(out)!=1:return
    l,t,r,e,lns=out[0];raw=a[t:e,l:r];s=ink[t:e,l:r];q=cast[t:e,l:r]
    one=_sample_styles((0,0,r-l,len(lns),lns,s,np.full(raw.shape,bg,np.uint8),shade,'anchored'),raw,pal,table)
    bounds=[l,t,r,e]
    one.update(x=l,y=t,width=r-l,height=e-t,kind='fixed',limits=bounds,placement={'align':'left','bounds':bounds.copy()},
        source_shadow=_pack_mask(q),source_shadow_colors=_pack_pixels(raw[q]))
    return one


def _complete_witnessed_panel_rows(a,palette,tables,bearings,regions):
    """Complete unoccupied 16px lanes in an already witnessed panel."""
    h,w=a.shape
    if not (70<=h<=256 and 144<=w<=400) or not regions:return regions
    anchors=[r for r in regions if (r.get("kind")=="fixed" and not r.get("uncertain") and not r.get("frame")
             and not r.get("clip_top") and r["height"]%16==0 and r.get("shadow") is not None)]
    if len(anchors)<2:return regions
    side=a[:,1:]!=a[:,:-1]
    seams=(a[1:,7:-7]!=a[:-1,7:-7]).sum(1)
    if (min(side[:,:6].any(1).sum(),side[:,-6:].any(1).sum())<.72*h
            or min(seams[:5].max(),seams[-5:].max())<.8*(w-14)):return regions
    phases={r["y"]%16 for r in anchors}
    if len(phases)!=1:return regions
    phase=next(iter(phases)); ref0=min(r["x"] for r in anchors); edge=w-4
    if ref0> w//3:return regions
    lefts=range(max(4,ref0-23),min(ref0+1,edge-36),3)
    out=list(regions)
    pal=palette.astype(np.int16)
    short_pending=defaultdict(dict)
    for slot in range(phase,max(r["y"] for r in anchors),16):
        if any(r["y"] <= slot < r["y"]+r["height"] for r in regions):continue
        readings={}
        for top in (slot,slot-1,slot+1):
            if top<4 or top+16>h-4:continue
            flank=a[top:top+16,w-8:edge]
            usual=flank[:,2:3]
            if not ((np.abs(pal[flank]-pal[usual]).max(2)<=10).sum(1)>=3).all():continue
            for left in lefts:
                raw=a[top:top+16,left:edge]
                rgb=pal[raw]-pal[usual]
                lum=rgb.sum(2)
                levels = (95, 125) if ((lum >= 95) & (lum < 125)).any() else (95,)
                for level in levels:
                    ink=lum>=level
                    if not 35<=ink.sum()<=1300:continue
                    expect=np.zeros_like(ink);expect[1:,1:]=ink[:-1,:-1]&~ink[1:,1:]
                    delta=np.abs(rgb).max(2)
                    if not expect.any() or delta[~(ink|expect)].max(initial=0)>10 or delta[expect].min(initial=255)<12:
                        continue
                    ans=_spaced_line(ink,bearings.strokes)
                    if not ans:continue
                    offset,seq=ans; text=''.join(c for c,_,_ in seq)
                    jp=sum(has_japanese_letters(c) for c in text)
                    if jp<2 or len(text)<3:continue
                    right=max(offset+sum(w for _,_,w in seq),int(np.flatnonzero((ink|expect).any(0))[-1])+1)
                    if right>raw.shape[1] or (ink|expect)[:,:offset].any() or (ink|expect)[:,right:].any():
                        continue
                    x=left+offset
                    if any(q["y"]<top+15 and q["y"]+q["height"]>top+1 and q["x"]<left+right
                           and q["x"]+q["width"]>x for q in out):continue
                    base=raw.copy()
                    for y,write in enumerate(ink|expect):
                        safe=np.flatnonzero(~write)
                        fill=np.flatnonzero(write)
                        idx=np.searchsorted(safe,fill)
                        if idx.size and (idx[0]==0 or idx[-1]==len(safe)):
                            break
                        l,r=safe[idx-1],safe[idx]
                        if np.abs(pal[raw[y,l]]-pal[raw[y,r]]).max(initial=0)>10:
                            break
                        base[y,fill]=raw[y,np.where(fill-l<=r-fill,l,r)]
                    else:
                        crop=raw[:,offset:right]; shape=ink[:,offset:right];cast=expect[:,offset:right]
                        ends=[0,*[s for _,s,_ in seq[1:]],right-offset]
                        if any(l>=r for l,r in zip(ends,ends[1:])):continue
                        cells=[(c,l,r-l) for (c,_,_),l,r in zip(seq,ends,ends[1:])]
                        shade=int(np.bincount(crop[cast]).argmax())
                        reg=_sample_styles((0,0,right-offset,1,[cells],shape,base[:,offset:right],shade,"anchored"),crop,palette,tables)
                        bound=[x,top,left+right,top+16]
                        reg.update(x=x,y=top,kind="fixed",limits=bound,placement={"align":"left","bounds":bound.copy()},
                          source_shadow=_pack_mask(cast),source_shadow_colors=_pack_pixels(crop[cast]))
                        cols=np.flatnonzero((shape|cast).any(0))
                        mask=shape[:,cols[0]:cols[-1]+1]
                        # Blank bearings may yield several box starts for the
                        # very same ink. Keep the earliest proven left edge.
                        signature=(mask.shape, np.packbits(mask).tobytes())
                        key=(top,x+cols[0],text,signature)
                        prior=readings.get(key)
                        if prior is None or x<prior["x"]:
                            readings[key]=reg
        if len(readings)==1:
            (top,visual_x,text,signature),reg=next(iter(readings.items()))
            if sum(has_japanese_letters(c) for c in text)<3:
                short_pending[(visual_x,signature,text)][top]=reg
            else:
                out.append(reg)
    # A short reading needs a second physically identical witness.
    for peers in short_pending.values():
        if len(peers)>1:
            out.extend(peers.values())
    return out
