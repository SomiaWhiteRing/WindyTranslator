"""Recover small labels, table cells and numeric fields."""

import re
import unicodedata
from collections import Counter, defaultdict
from functools import lru_cache

import numpy as np

from core.engines.rm_small_text import _region as _small_bitmap_region
from core.engines.rm_small_text import small_strip
from core.utils.text_processing import has_japanese_letters

from .bitmap import (
    COLOR,
    _cast_shadow,
    _geometry,
    _ink_runs,
    _pack_mask,
    _pack_pixels,
    _palette,
    _plain_lines,
    _sample_styles,
    _shift_ink,
    _spaced_line,
    _styled_lines,
    _unpack_mask,
    _unpack_pixels,
)
from .layout import default_placement, placement_limits


def _small_grid_labels(a, palette, tables, occupied):
    h,w = a.shape
    if not (24 <= h <= 256 and 36 <= w <= 384):
        return
    grids = defaultdict(list)
    for y in range(h-9):
        row = a[y]
        edges = np.flatnonzero(row[1:] != row[:-1])+1
        if len(edges) < 5:
            continue
        segments=defaultdict(list)
        for l,r in zip(edges[:-1],edges[1:]):
            width=int(r-l)
            if 16 <= width <= 128:
                segments[(row[l],width)].append((int(l),int(r)))
        for (rail,width), spans in segments.items():
            if len(spans) < 2:
                continue
            for bottom in range(y+9,min(h,y+14)):
                if all(np.all(a[bottom,l:r] == rail)
                       and np.all(a[y:bottom,l] == rail)
                       and np.all(a[y:bottom,r-1] == rail)
                       for l,r in spans):
                    grids[(tuple(spans),bottom-y)].append(y)
                    break
    for (spans,height), panel_rows in grids.items():
        if len(panel_rows) < 2:
            continue
        two_columns=len(spans)==2
        if two_columns:
            pitch=np.diff(panel_rows)
            # Two boxes alone are not a grid. Require repeated equal spacing
            # before using small type in a two-column panel.
            if len(panel_rows)<3 or pitch[0]<=height or not np.all(pitch==pitch[0]):
                continue
        output = []
        retry = []
        decoded_rows = defaultdict(int)
        for y in panel_rows:
            b=y+height
            for l,r in spans:
                if any(q["x"] < r and l < q["x"]+q["width"]
                       and q["y"] < b and y < q["y"]+q["height"] for q in occupied):
                    continue
                inner=a[y+1:b,l+1:r-1]
                bg=inner[0,0]
                if not (np.all(inner[0] == bg) and np.all(inner[-1] == bg)):
                    continue
                label=small_strip(inner,palette,tables,_sample_styles)
                if not label:
                    retry.append((y,b,l,r))
                    continue
                if not re.search(r"[ぁ-ヺ一-鿿]",COLOR.sub("",label["text"])):
                    continue
                label["x"] += l+1
                label["y"] += y+1
                for bounds in (label["placement"]["bounds"],label["limits"]):
                    bounds[:] = [bounds[0]+l+1,bounds[1]+y+1,bounds[2]+l+1,bounds[3]+y+1]
                output.append(label)
                decoded_rows[y]+=1
        if two_columns and sum(n==2 for n in decoded_rows.values())<3:
            continue
        if len(output) >= 4 and len(decoded_rows) >= 2:
            if two_columns:
                for y,b,l,r in retry:
                    if decoded_rows.get(y)!=1:
                        continue
                    label=small_strip(a[y+1:b,l+1:r-1],palette,tables,_sample_styles,framed=True,folded_kana=True)
                    if label:
                        label["x"]+=l+1
                        label["y"]+=y+1
                        for bounds in (label["placement"]["bounds"],label["limits"]):
                            bounds[:]=[bounds[0]+l+1,bounds[1]+y+1,bounds[2]+l+1,bounds[3]+y+1]
                        output.append(label)
            yield from output
            return


def _small_neighbor_panel_header(a,palette,tables,grid,occupied):
    """A boxed header may repeat the exact label in a nearby small grid."""
    if len(grid)<6:
        return
    words={COLOR.sub("",q["text"]) for q in grid}
    grid_left=min(q["x"] for q in grid)
    top=min(q["y"] for q in grid)
    h,w=a.shape
    for y in range(max(0,top-35),top-9):
        row=a[y]
        edges=np.flatnonzero(row[1:]!=row[:-1])+1
        for l,r in zip(edges[:-1],edges[1:]):
            if not 33<=r-l<=100 or not 2<=grid_left-r<=23:
                continue
            rail=row[l]
            if palette[rail].min()<170:
                continue
            end=next((b for b in range(y+34,min(h,y+105))
                      if np.all(a[b,l:r]==rail) and np.all(a[y:b,l]==rail)
                      and np.all(a[y:b,r-1]==rail)),None)
            if end is None:
                continue
            box=a[y+1:y+15,l+1:r-1]
            bg=box[0,0]
            if bg==rail or not np.all(box[0]==bg) or not np.all(box[-1]==bg):
                continue
            if any(q["x"]<r-1 and q["x"]+q["width"]>l+1 and q["y"]<y+15
                   and q["y"]+q["height"]>y+1 for q in occupied):
                continue
            label=small_strip(box,palette,tables,_sample_styles)
            if not label or COLOR.sub("",label["text"]) not in words:
                continue
            label["x"]+=int(l)+1
            label["y"]+=y+1
            for bounds in (label["placement"]["bounds"],label["limits"]):
                bounds[:]=[bounds[0]+int(l)+1,bounds[1]+y+1,bounds[2]+int(l)+1,bounds[3]+y+1]
            label["preserve_right_margin"]=True
            yield label
            return


def _small_gauge_panel_header(a, palette, tables, bearings, occupied):
    """Read a standalone bitmap caption above two matching boxed gauges."""
    h,w=a.shape
    if not (100<=h<=400 and 120<=w<=640):
        return
    for y in range(0,h-55):
        row=a[y]
        cuts=np.r_[0,np.flatnonzero(row[1:]!=row[:-1])+1,w].tolist()
        for l,r in zip(cuts,cuts[1:]):
            if not 34<=r-l<=100:
                continue
            rail=row[l]
            if palette[rail].min()<170 or (y and np.all(a[y-1,l:r]==rail)):
                continue
            if not (np.all(a[y+1:y+54,l]==rail) and np.all(a[y+1:y+54,r-1]==rail)):
                continue
            panel=a[y+1:y+55,l+1:r-1]
            bg=panel[0,0]
            if bg==rail or not np.all(panel[0]==bg):
                continue
            frames=[]
            for t in range(10,43):
                x=np.flatnonzero(panel[t]!=bg)
                if len(x)<panel.shape[1]*3//4 or x[-1]-x[0]+1!=len(x):
                    continue
                p,q=int(x[0]),int(x[-1]+1)
                ink=panel[t,p]
                if not (0<p<q<panel.shape[1] and palette[ink].min()>=170
                        and np.all(panel[t,p:q]==ink)):
                    continue
                end=next((b for b in range(t+6,min(t+13,len(panel)))
                    if np.all(panel[b,p:q]==ink) and np.all(panel[t:b,p]==ink)
                    and np.all(panel[t:b,q-1]==ink)),None)
                if end is not None and np.unique(panel[t+1:end,p+1:q-1]).size>=4:
                    frames.append((t,end,p,q,int(ink)))
            if len(frames)!=2 or frames[0][2:]!=frames[1][2:]:
                continue
            top,end,*_=frames[0]
            if (not 11<=top<=15 or frames[1][0]-top<end-top+4
                    or frames[1][1]-frames[1][0]!=end-top):
                continue
            if any(q["x"]<r-1 and q["x"]+q["width"]>l+1 and q["y"]<y+1+top
                   and q["y"]+q["height"]>y+1 for q in occupied):
                continue
            label=small_strip(panel[:top],palette,tables,_sample_styles)
            if not label or COLOR.sub("",label["text"]) not in bearings.picture_skill_names:
                continue
            label["x"]+=l+1
            label["y"]+=y+1
            for bounds in (label["placement"]["bounds"],label["limits"]):
                bounds[:]=[bounds[0]+l+1,bounds[1]+y+1,bounds[2]+l+1,bounds[3]+y+1]
            label["preserve_right_margin"]=True
            yield label
            return


def _footer_field_labels(a, palette, tables, bearings, occupied):
    h, w = a.shape
    if not (32 <= h <= 160 and 32 <= w <= 192):
        return
    for inset in range(1, 4):
        border, left, right = h-inset-1, inset+1, w-inset-1
        top = border-16
        rail = a[border,inset]
        if (not np.all(a[border,inset:right+1] == rail)
                or not np.all(a[top:border,inset] == rail)
                or not np.all(a[top:border,right] == rail)):
            continue
        tile = a[top:border,left:right]
        bg = tile[0,0]
        if rail == bg or not np.all(tile[0] == bg) or not np.all(tile[-1] == bg):
            continue
        cols = np.flatnonzero((tile != bg).any(axis=0))
        if len(cols) < 12:
            continue
        spans = np.split(cols, np.flatnonzero(np.diff(cols) > 1)+1)
        found = []
        for labels, field in zip(spans, spans[1:]):
            x, stop, field_x, field_end = (int(labels[0]), int(labels[-1])+1,
                                           int(field[0]),int(field[-1])+1)
            if not (8 <= stop-x <= 16 and 1 <= field_x-stop <= 6 and field_end-field_x >= 10):
                continue
            box = tile[:,field_x:field_end]
            rows = np.flatnonzero((box != bg).any(axis=1))
            t, b = int(rows[0]), int(rows[-1])
            edge = box[t,0]
            if not (b-t >= 8 and edge != bg and np.all(box[t] == edge) and np.all(box[b] == edge)
                    and np.all(box[t:b+1,0] == edge) and np.all(box[t:b+1,-1] == edge)
                    and np.all(np.all(box[t+1:b,1:-1] == bg, axis=0)
                               | np.all(box[t+1:b,1:-1] == edge, axis=0))
                    and np.all(box[t+1:b,1:-1] == bg, axis=0).any()):
                continue
            if any(r["x"] < left+field_x and left+x < r["x"]+r["width"]
                   and r["y"] < border and top < r["y"]+r["height"] for r in occupied):
                continue
            source = tile[:,x:stop]
            # Prefer a complete observed cast over a colour-based glyph guess.
            for shade in np.unique(source[source != bg]):
                ink = (source != bg) & (source != shade)
                cast = _cast_shadow(ink)
                if not np.array_equal(cast,source == shade):
                    continue
                active = np.flatnonzero(ink.any(axis=0))
                if not len(active):
                    continue
                bits = np.packbits(ink[:,active[0]:active[-1]+1].T).tobytes()
                choices = {(char,delta,adv) for char,delta,adv in bearings.bridge_strokes.get(bits,())
                           if re.fullmatch(r"[一-鿿ぁ-ゖァ-ヺ]",char) and 10 <= adv <= 12}
                if len(choices) != 1:
                    continue
                char, delta, advance = choices.pop()
                if delta != int(active[0]) or advance > stop-x:
                    continue
                start, end = left+x,left+stop
                region = (start,top,end,1,[[(char,0,advance)]],ink,
                          np.full((16,1),bg,a.dtype),int(shade),None)
                row = _sample_styles(region,a,palette,tables)
                bounds = [start,top,left+field_x,border]
                row.update(y=top,height=16,kind="fixed",placement={"bounds":bounds,"align":"left"},
                           limits=bounds.copy(),uncertain=False)
                found.append(row)
                break
        # A lone decorative shape is insufficient; require a repeated footer design.
        if len(found) >= 2:
            yield from found
            return


def _framed_gradient_number_label(a, palette, tables, bearings):
    """Read an exact mixed-width label in a physically enclosed stock window."""
    h,w=a.shape
    if not 24<=h<=36 or not 76<=w<=200:
        return None
    rails=a[:3,w//2]
    if (len(set(rails))!=3 or not (a[:3,3:-4]==rails[:,None]).all()
            or not (a[-3:,3:-4]==rails[:,None]).all()
            or not (a[4:-4,:3]==rails).all() or not (a[4:-4,-3:]==rails).all()):
        return None
    y=(h-16)//2
    slab=a[y:y+16,3:-3]
    bg=slab[:,:1]
    changed=slab!=bg
    if (len(np.unique(bg))<8 or not np.array_equal(bg,slab[:,-1:]) or not changed.any()
            or not (a[4:y,3:-3]==a[4:y,3:4]).all()
            or not (a[y+16:h-4,3:-3]==a[y+16:h-4,3:4]).all()):
        return None
    for shade in np.unique(slab[changed]):
        if palette[shade].max()>64:
            continue
        ink=changed & (slab!=shade)
        cast = _cast_shadow(ink)
        if not np.array_equal(cast,changed & (slab==shade)):
            continue
        q=_spaced_line(ink,bearings.strokes,compact=False)
        if not q:
            continue
        x,line=q
        value="".join(ch for ch,_,_ in line)
        field=re.fullmatch(r"(.+?)[:：]\s*([0-9]{2,6})",value)
        end=x+line[-1][1]+line[-1][2]
        if (not field or sum(has_japanese_letters(ch) for ch in field[1])<3
                or end>slab.shape[1] or changed[:,:x].any() or changed[:,end:].any()):
            continue
        r=_sample_styles((0,0,end-x,1,[line],ink[:,x:end],bg,int(shade),"spaced"),
                         slab[:,x:end],palette,tables)
        bounds=[3,y,w-3,y+16]
        r.update(x=x+3,y=y,kind="fixed",limits=bounds,
                 placement={"align":"center","bounds":bounds.copy()})
        return r


def _framed_caption_before_ornament(a,palette,tables,bearings):
    """Recover an exact caption up to a real gap before a small ornament."""
    if a.shape!=(80,320):
        return None
    rails=a[:3,160]
    if (len(set(rails))!=3 or not (a[:3,4:-4]==rails[:,None]).all()
            or not (a[-3:,4:-4]==rails[:,None]).all()
            or not (a[4:-4,:3]==rails).all() or not (a[4:-4,-3:]==rails).all()):
        return None
    body=a[4:-4,4:-4]
    fill=body[:,:1]
    if len(np.unique(fill))<8 or not np.array_equal(fill,body[:,-1:]):
        return None
    yy=np.flatnonzero((body!=fill).any(1))+4
    if not len(yy):
        return None
    for top in range(8,65,16):
        if yy[0]<top or yy[-1]>=top+16:
            continue
        slab=a[top:top+16,4:-4]
        bg=slab[:,:1]
        marks=slab!=bg
        edges=_ink_runs(marks.any(0))
        if len(edges)<3:
            continue
        end = int(edges[-2,1])
        begin,stop = map(int,edges[-1])
        if not (end>=58 and 2<=begin-end<=12 and 6<=stop-begin<=14):
            continue
        for shade in np.unique(slab[marks]):
            if palette[shade].max()>64:
                continue
            ink=marks&(slab!=shade)
            cast = _cast_shadow(ink)
            if (not np.array_equal(cast,marks&(slab==shade))
                    or _spaced_line(ink[:,begin:stop],bearings.strokes) is not None):
                continue
            q=_spaced_line(ink[:,:begin],bearings.strokes,compact=False)
            if not q:
                continue
            x,line=q
            t="".join(ch for ch,_,_ in line)
            w=line[-1][1]+line[-1][2]
            if (sum(has_japanese_letters(c) for c in t)<5
                    or not end<=x+w<=begin or marks[:,:x].any()):
                continue
            r=_sample_styles((0,0,w,1,[line],ink[:,x:x+w],bg,int(shade),"spaced"),
                             slab[:,x:x+w],palette,tables)
            bounds=[4+x,top,4+begin,top+16]
            r.update(x=4+x,y=top,kind="fixed",limits=bounds,
                     placement={"align":"left","bounds":bounds.copy()})
            return r


def _gradient_badge_ink(a, bearings):
    h, w = a.shape
    # A text badge may fill one complete engine cell, leaving no margin.
    # Require the exact stock shape, gradient rows, and clipped cast.
    colors, counts = np.unique(a, return_counts=True)
    candidates = {}
    if 5 <= len(colors) <= 12:
        for bg in colors[np.argsort(counts)[-3:]]:
            for shade in colors[np.argsort(counts)[-3:]]:
                if bg == shade:
                    continue
                ink = (a != bg) & (a != shade)
                cast = _cast_shadow(ink)
                if (not np.array_equal(cast, a == shade) or len(np.unique(a[ink])) < 3
                        or any(len(np.unique(row[mask])) > 1 for row,mask in zip(a,ink))):
                    continue
                cols = np.flatnonzero(ink.any(axis=0))
                for pad in (2,1,3,0,4):
                    mask = np.pad(ink, ((pad,4-pad),(0,0)))
                    bits = np.packbits(mask[:,cols[0]:cols[-1]+1].T).tobytes()
                    for char, origin, advance in bearings.bridge_strokes.get(bits,()):
                        if origin == cols[0] and advance == w and re.fullmatch(r"[一-鿿]",char):
                            candidates.setdefault(char,(mask,bg,shade,pad))
    if len(candidates) == 1:
        return candidates.popitem()


def _gradient_badge(a, palette, tables, bearings):
    found = _gradient_badge_ink(a,bearings)
    if found:
        char,(mask,bg,shade,pad) = found
        return _gradient_badge_region(a,palette,tables,char,mask,bg,shade,pad)


def _gradient_badge_region(a,palette,tables,text,mask,bg,shade,pad):
    h,w = a.shape
    pixels = np.pad(a, ((pad,4-pad),(0,0)), constant_values=bg)
    line = [(c,i*12,12) for i,c in enumerate(text)]
    region = (0,0,w,1,[line],mask,np.full((16,1),bg,a.dtype),int(shade),None)
    reg = _sample_styles(region,pixels,palette,tables)
    limits = [0,0,w,h]
    reg.update(y=0,height=h,clip_top=pad,kind="fixed",
               limits=limits,placement={"bounds":limits.copy(),"align":"left"})
    return reg


def _matrix_header_badges(a, palette, tables, bearings, occupied):
    h,w=a.shape
    if h!=w or not 80<=h<=640:
        return []
    for left in range(0,5):
        for right in range(w-1,max(left,w-5)-1,-1):
            if (right-left)%13 or right-left<65:
                continue
            rail=a[left,left]
            xs=np.arange(left,right+1,13)
            if not (np.all(a[xs,left:right+1]==rail) and np.all(a[left:right+1,xs]==rail)):
                continue
            base=left+1
            heads=[]
            recolored=[]
            matched=0
            for edge in xs[1:-1].tolist():
                at=edge+1
                tiles=((at,base,a[base:base+12,at:at+12]), (base,at,a[at:at+12,base:base+12]))
                decoded=[_gradient_badge_ink(t,bearings) for _,_,t in tiles]
                if all(decoded):
                    top,side=decoded
                    if top[0]!=side[0] or not np.array_equal(top[1][0],side[1][0]):
                        return []
                    matched+=1
                elif any(decoded):
                    known=0 if decoded[0] else 1
                    recolored.append((tiles[known][2],decoded[known],tiles[1-known]))
                heads.extend((x,y,t,d) for (x,y,t),d in zip(tiles,decoded) if d)
            if matched<4 or 4*matched<3*(len(xs)-2):
                continue
            for original,record,(x,y,tile) in recolored:
                c,(ink,bg,shade,pad)=record
                ground=original==bg
                if not ground.any() or not np.array_equal(tile[~ground],original[~ground]):
                    continue
                alternate=np.unique(tile[ground])
                if len(alternate)!=1 or alternate[0] in (bg,shade):
                    continue
                # No tolerance: the entire badge is identical after swapping
                # background colour; that colour hides part of the glyph.
                if not np.any(tile[ink[pad:pad+12]]==alternate[0]):
                    continue
                heads.append((x,y,tile,(c,(ink,alternate[0],shade,pad))))
            output=[]
            for x,y,t,d in heads:
                def hits(r):
                    u,l=max(x,r["x"]),max(y,r["y"])
                    v,b=min(x+12,r["x"]+r["width"]),min(y+12,r["y"]+r["height"])
                    if u>=v or l>=b:
                        return False
                    if "ink" not in r or len(r.get("advances",()))!=1:
                        return True
                    w=r["width"]
                    m=_unpack_mask(r["ink"], count=16*w).reshape(16,w).astype(bool)
                    cast=np.zeros_like(m)
                    if r.get("source_shadow") is not None:
                        cast=_unpack_mask(r["source_shadow"], count=16*w).reshape(16,w).astype(bool)
                    elif r["shadow"] is not None:
                        cast[1:,1:]=m[:-1,:-1]
                    ty=r["y"]-r.get("clip_top",0)
                    return (m|cast)[l-ty:b-ty,u-r["x"]:v-r["x"]].any()
                if any(hits(r) for r in occupied):
                    continue
                c,(mask,bg,shade,pad)=d
                field=_gradient_badge_region(t,palette,tables,c,mask,bg,shade,pad)
                limits=[x,y,x+12,y+12]
                field.update(x=x,y=y,limits=limits,placement={"align":"left","bounds":limits.copy()})
                output.append(field)
            return output
    return []


def _restore_blank_slot_closers(regions, a, palette, tables, existing):
    for field in regions.copy():
        text=COLOR.sub("",field["text"])
        opener=re.search(r"([【［（])[ \u3000]*[A-Za-z/]{1,12}[+＋]$",text)
        if not opener or field["height"]!=16 or len(field["advances"])!=1 or field["shadow"] is None:
            continue
        x,y,w=field["x"],field["y"],field["width"]
        edge=x+w
        if edge+16>=a.shape[1]:
            continue
        advances=field["advances"][0]
        if len(advances)!=len(text):
            continue
        left=x+sum(advances[:opener.start()])
        begin=a[y:y+16,left:left+advances[opener.start()]]
        bg=a[y:y+16,edge:edge+1]
        shade=field["shadow"]
        lhs=(begin!=bg)&(begin!=shade)
        columns=np.flatnonzero(lhs.any(0))
        if not 3<=len(columns)<=7:
            continue
        width=len(columns)+2
        following=a[y:y+16,edge:min(edge+37,a.shape[1])]
        hot=np.flatnonzero((following!=bg).any(0))
        if not len(hot) or not 8<=hot[0]<=30:
            continue
        start=edge+int(hot[0])
        end=start+width
        if end+2>a.shape[1] or not np.all(a[y:y+16,end:end+2]==bg):
            continue
        if any(q is not field and q["x"]<end and q["x"]+q["width"]>edge
               and q["y"]<y+16 and q["y"]+q["height"]>y for q in (*regions,*existing)):
            continue
        box=a[y:y+16,start:end]
        ink=(box!=bg)&(box!=shade)
        expected=np.pad(lhs[:,columns[0]:columns[-1]+1][:,::-1],((0,0),(0,2)))
        if not np.array_equal(ink,expected):
            continue
        cast = _shift_ink(ink)
        if not np.array_equal(cast&~ink,box==shade):
            continue
        closer={"【":"】","［":"］","（":"）"}[opener[1]]
        crop=(start,y,end,1,[[(closer,0,width)]],ink,bg.copy(),shade,None)
        tail=_sample_styles(crop,a,palette,tables)
        bounds=[start,y,end,y+16]
        tail.update(kind="fixed",uncertain=False,preserve_right_margin=True,paired_slot_closer=True,
                    placement={"align":"left","bounds":bounds.copy()},limits=bounds)
        regions.append(tail)
        bounds=default_placement(field)["bounds"]
        field["placement"]={**default_placement(field),"bounds":[bounds[0],bounds[1],edge,bounds[3]]}
        field["preserve_right_margin"]=True
        if "limits" in field:
            l,t,_,bottom=field["limits"]
            field["limits"]=[l,t,edge,bottom]


def _version_marked_captions(a, palette, tables, bearings, occupied):
    """Export proven lettering around a repeated original version bitmap."""
    h,w=a.shape
    if h<256 or not 100<=w<=320 or len(occupied)<4:
        return
    bg=a[0,0]
    used=np.zeros(h,bool)
    for q in occupied:
        used[q["y"]:q["y"]+q["height"]]=True
    bands=[]
    ys=np.flatnonzero((a!=bg).any(1))
    for part in np.split(ys,np.flatnonzero(np.diff(ys)>1)+1):
        if not len(part):
            continue
        t=int(part[0]); e=int(part[-1])+1; y=t-1
        if (not 10<=e-t<=12 or y<0 or y+16>h or used[y:y+16].any()
                or not used[max(0,y-96):min(h,y+96)].any()):
            continue
        row=a[y:y+16]
        tone=np.unique(row)
        if len(tone)!=2 or not np.all(row[:,[0,-1]]==bg):
            continue
        fg=int(tone[tone!=bg][0])
        if int(palette[fg].min())-int(palette[bg].min())<100:
            continue
        bands.append((y,row,row!=bg))
    stamps=set()
    def pieces():
        for y,row,ink in bands:
            for x in range(w-31,23,-1):
                k=ink[:,x:x+6]
                if not 12<=np.count_nonzero(k)<=42:
                    continue
                key=np.packbits(k).tobytes()
                tail=ink[:,x+6:x+12]
                repeated=(tail.any() and not np.array_equal(k,tail)
                          and np.array_equal(tail,ink[:,x+12:x+18])
                          and np.array_equal(tail,ink[:,x+18:x+24]))
                if repeated:
                    yield y,row,ink,x,x+24,key,False
                elif key in stamps:
                    yield y,row,ink,x,x+6,key,True
    for ordinal in (False,True):
        patched=set()
        for y,row,ink,x,end,key,short in pieces():
            if short!=ordinal or y in patched:
                continue
            left=_spaced_line(ink[:,:x],bearings.bridge_strokes,compact=True)
            right=_spaced_line(ink[:,end:],bearings.bridge_strokes,compact=True)
            if not left or not right or sum(has_japanese_letters(c) for c,_,_ in left[1])<3:
                continue
            dx,tail=right
            if not ordinal and sum(has_japanese_letters(c) for c,_,_ in tail)<4:
                continue
            if ordinal:
                if "".join(c for c,_,_ in tail[:2]).lower() not in ("st","nd","rd","th") or len(tail)!=3:
                    continue
                shift=tail[2][1]
                dx+=shift; tail=[(tail[-1][0],0,tail[-1][2])]
                if not has_japanese_letters(tail[0][0]):
                    continue
            stamps.add(key)
            patched.add(y)
            for start,letters,limit in ((left[0],left[1],x),(end+dx,tail,w)):
                width=min(limit-start,letters[-1][1]+letters[-1][2])
                if width<8 or width<letters[-1][1]+letters[-1][2]:
                    continue
                data=(0,0,width,1,[letters],ink[:,start:start+width],np.full((16,1),bg,a.dtype),None,None)
                out=_sample_styles(data,row[:,start:start+width],palette,tables)
                bounds=[start,y,start+width,y+16]
                out.update(x=start,y=y,height=16,kind="fixed",preserve_right_margin=True,
                           placement={"align":"left","bounds":bounds.copy()},limits=bounds)
                yield out


def _preserve_ambiguous_caption_names(a, palette, tables, regions):
    """Keep ambiguous Latin names in the original tall caption, not as guessed text."""
    h, w = a.shape
    if h < 2*w or not 100 <= w <= 320 or len(regions) < 5:
        return
    untouched = []
    for r in regions:
        if (r.get("height") != 16 or r.get("kind") != "fixed"
                or len(r.get("advances", ())) != 1 or r.get("inline_art")
                or r.get("spills") or r.get("clip_top") or r.get("font_size")):
            untouched.append(r)
            continue
        body = COLOR.sub("", r["text"])
        normalized = unicodedata.normalize("NFKC", body)
        adv = r["advances"][0]
        if (len(normalized) != len(body) or len(adv) != len(body)
                or sum(adv) != r["width"] or "\n" in body or "\\" in body
                or not has_japanese_letters(body)):
            untouched.append(r)
            continue
        pattern = r"\([A-Z0 ]{5,}\)|(?<![A-Z0])[A-Z0]{3,}(?: [A-Z0]{3,})*(?![A-Z0])"
        names = [m for m in re.finditer(pattern, normalized)
                 if re.search(r"[A-Z]0[A-Z]", m[0]) and not (normalized[:m.start()]+normalized[m.end():]).isascii()]
        if len(names) != 1:
            untouched.append(r)
            continue
        name = names[0]
        pos = np.cumsum([0,*adv]).tolist()
        x, y, width = r["x"], r["y"], r["width"]
        raster = a[y:y+16,x:x+width]
        ink = _unpack_mask(r["ink"])[:16*width].reshape(16,width).astype(bool)
        base = _unpack_pixels(r["background"])
        if len(base) != 16 or len(set(base)) != 1 or r.get("shadow_palette"):
            untouched.append(r)
            continue
        base = base.reshape(16,1)
        shadow = r["shadow"]
        known = ink | (raster == base)
        if shadow is not None:
            known |= raster == shadow
        if not known.all() or np.any(raster[ink] == np.broadcast_to(base, raster.shape)[ink]):
            untouched.append(r)
            continue
        parts = []
        for i, j in ((0,name.start()), (name.end(),len(body))):
            while i < j and body[i].isspace():
                i += 1
            while i < j and body[j-1].isspace():
                j -= 1
            if not has_japanese_letters(body[i:j]):
                continue
            start,end = pos[i],pos[j]
            if not np.any(ink[:,start:end]):
                break
            letters=[(body[k],pos[k]-start,adv[k]) for k in range(i,j)]
            data=(0,0,end-start,1,[letters],ink[:,start:end],base,shadow,"spaced")
            fragment=_sample_styles(data,raster[:,start:end],palette,tables)
            bounds=[x+start,y,x+end,y+16]
            fragment.update(x=x+start,y=y,kind="fixed",preserve_right_margin=True,
                            placement={"align":"left","bounds":bounds.copy()},limits=bounds)
            parts.append(fragment)
        if parts:
            untouched.extend(parts)
        else:
            untouched.append(r)
    regions[:] = untouched


def _protect_blank_percent_slots(regions, pixels):
    """Do not let a translated label grow into a blank numeric slot."""
    for field in regions:
        text = COLOR.sub("",field["text"])
        bracket = re.search(r"([【［（])[ぁ-ゖァ-ヺ一-鿿]{1,8}$",text)
        if not bracket or len(field["advances"])!=1:
            continue
        x,y = field["x"],field["y"]
        edge,bottom = x+field["width"],y+field["height"]
        bounds = default_placement(field)["bounds"]
        closer = {"【":"】","［":"］","（":"）"}[bracket[1]]
        for tail in regions:
            if (tail["y"] != y or tail["height"] != field["height"]
                    or not 8 <= tail["x"]-edge <= 36
                    or COLOR.sub("",tail["text"]) not in ("%"+closer,"％"+closer)):
                continue
            slot = pixels[y:bottom,edge:tail["x"]]
            if not np.all(slot == slot[:,:1]):
                continue
            # Keep a verified suffix in the export as its own fixed-width
            # field. Neither editable field owns the runtime number slot.
            tail["paired_slot_closer"] = True
            tail_bounds = [tail["x"], y, tail["x"]+tail["width"], bottom]
            tail["placement"] = {"align":"left","bounds":tail_bounds.copy()}
            tail["limits"] = tail_bounds
            tail["preserve_right_margin"] = True
            bounds = [bounds[0],bounds[1],min(bounds[2],edge),bounds[3]]
            field["placement"] = {**default_placement(field),"bounds":bounds}
            field["preserve_right_margin"] = True
            if "limits" in field:
                field["limits"] = [field["limits"][0],field["limits"][1],edge,field["limits"][3]]
            break


def _protect_half_star_ratings(regions, a, palette, tables):
    # A deliberately cut star is an image rating, not a missing character.
    # Retain the whole star run at its original position when it is verified.
    for i,r in enumerate(regions):
        text = COLOR.sub("",r["text"])
        line = re.fullmatch(r"([一-鿿ぁ-ヺ]{2,12}[:：])(★{1,12})",text)
        if (not line or r.get("kind")!="fixed" or r.get("clip_top") or r["height"]!=16
                or len(r["advances"])!=1 or r.get("spills") or r.get("preserved_pixels")
                or r["shadow"] is None):
            continue
        x,y,w = (r[k] for k in ("x","y","width"))
        advances = r["advances"][0]
        n = sum(advances[:len(line[1])])
        if (len(advances)!=len(text) or sum(advances)!=w or set(advances[len(line[1]):])!={12}
                or x+w+12>a.shape[1]):
            continue
        shade = r["shadow"]
        base = _unpack_pixels(r["background"])
        if len(np.unique(base))!=1:
            continue
        bg = base[0]
        whole, half = (a[y:y+16,left:left+12] for left in (x+w-12,x+w))
        colors = set(np.unique(whole))-{bg,shade}
        if len(colors)!=1 or not np.isin(half,(bg,shade,*colors)).all():
            continue
        pen, = colors
        ink = np.zeros_like(whole,dtype=bool)
        ink[:,:6] = whole[:,:6]==pen
        cast = _shift_ink(ink)
        cast[:,6:] = False
        if not np.array_equal(ink,half==pen) or not np.array_equal(cast&~ink,half==shade):
            continue
        old = _unpack_mask(r["ink"], count=16*w).reshape(16,w).astype(bool)
        widths = advances[:len(line[1])]
        starts = np.r_[0,np.cumsum(widths[:-1])].tolist()
        letters = [(c,off,adv) for c,off,adv in zip(line[1],starts,widths)]
        raster = a[y:y+16,x:x+n]
        region = (0,0,n,1,[letters],old[:,:n],base.reshape(16,-1)[:,:n],shade,None)
        field = _sample_styles(region,raster,palette,tables)
        if "source_shadow" in r:
            cast = _unpack_mask(r["source_shadow"], count=16*w).reshape(16,w)
            field["source_shadow"] = _pack_mask(cast[:,:n])
        bounds = [x,y,x+n,y+16]
        field.update(x=x,y=y,height=16,kind="fixed",uncertain=False,preserve_right_margin=True,
                     placement={"align":"left","bounds":bounds.copy()},limits=bounds)
        regions[i] = field


def _protect_repeated_multiplier_slots(regions, a, palette, tables):
    # Repeated crosses followed by blank values are game-rendered counters,
    # not the final Cyrillic letter of each independently editable label.
    entries=[]
    for r in regions:
        if (r.get("kind")!="fixed" or r.get("clip_top") or r["height"]!=16
                or len(r["advances"])!=1 or r.get("spills") or r.get("preserved_pixels")
                or "source_shadow" in r):
            continue
        text=COLOR.sub("",r["text"])
        if not re.fullmatch(r"[一-鿿ぁ-ゖァ-ヺα-ω]{2,6}[х×]",text):
            continue
        x,y,w=r["x"],r["y"],r["width"]
        adv=r["advances"][0]
        n=sum(adv[:-1])
        if not 6<=w-n<=12 or n<12 or len(text)!=len(adv):
            continue
        bounds=default_placement(r)["bounds"]
        if x+w+6>min(bounds[2],a.shape[1]):
            continue
        blank=a[y+2:y+14,x+w:x+w+6]
        if blank.shape!=(12,6) or not (blank==blank[0,0]).all():
            continue
        ink=_unpack_mask(r["ink"], count=16*w).reshape(16,w).astype(bool)
        glyph=ink[:,n:]
        side=np.flatnonzero(glyph.any(0))
        if not len(side) or side[0]<2:
            continue
        entries.append((r,text,n,ink,np.packbits(glyph).tobytes(),x+n+int(side[0])))
    families=defaultdict(list)
    for i in entries:
        families[i[4]].append(i)
    for group in families.values():
        rows=Counter(g[0]["y"] for g in group)
        cols=Counter(g[5] for g in group)
        if sum(n>=2 for n in rows.values())<3 or sum(n>=2 for n in cols.values())<2:
            continue
        for r,text,n,ink,_,_ in group:
            x,y,w=r["x"],r["y"],r["width"]
            n+=1  # One blank-ink column belongs to the label shadow.
            base=_unpack_pixels(r["background"]).reshape(16,-1)
            adv=r["advances"][0][:-1]
            starts=np.r_[0,np.cumsum(adv[:-1])].tolist()
            line=[(c,pos,d) for c,pos,d in zip(text[:-1],starts,adv)]
            crop=(0,0,n,1,[line],ink[:,:n],base[:,:n],r["shadow"],None)
            field=_sample_styles(crop,a[y:y+16,x:x+n],palette,tables)
            bounds=[x,y,x+n,y+16]
            field.update(x=x,y=y,height=16,kind="fixed",uncertain=False,
                         preserve_right_margin=True,placement={"align":"left","bounds":bounds.copy()},limits=bounds)
            regions[regions.index(r)]=field


def _trim_attached_icon_dot(regions, a, palette, tables):
    # A single bright pixel at an icon edge can have the same silhouette
    # as a dot. Keep the icon if the original dot is physically attached.
    for i,r in enumerate(regions):
        text=COLOR.sub("",r["text"])
        if (not re.fullmatch(r"\.[一-鿿ぁ-ゖァ-ヺー]{3,12}",text)
                or not r.get("uncertain") or r.get("kind")!="fixed"
                or r.get("clip_top") or r.get("preserved_pixels") or r.get("spills")
                or len(r.get("advances",()))!=1 or r.get("source_shadow_colors") is not None):
            continue
        x, y, w, h = _geometry(r)
        adv=r["advances"][0]
        n=adv[0]
        if not (4<=n<=7 and 12<=h<=16 and x>=8 and y+16<=a.shape[0]
                and len(adv)==len(text) and sum(adv)==w):
            continue
        mask=_unpack_mask(r["ink"], count=16*w).reshape(16,w).astype(bool)
        dot=np.argwhere(mask[:,:n])
        if dot.shape!=(1,2) or dot[0,1]!=0:
            continue
        row=int(dot[0,0])
        base=_unpack_pixels(r["background"]).reshape(16,-1)
        if not (8<=row<=h-2 and base.shape[1] in (1,w)):
            continue
        clean=base[:,n:] if base.shape[1]==w else base
        bg=clean[0,0]
        if not (clean[:h]==bg).all():
            continue
        art=a[y+row-3:y+row+3,x-8:x]
        # Genuine punctuation has no dense multicolour continuation to
        # the left. An adjacent tinted icon touches several rows at this edge.
        if (np.count_nonzero(art[:,-1]!=bg)<4 or np.unique(art[art!=bg]).size<4
                or art[3,-1]==bg or np.count_nonzero(art!=bg)<24):
            continue
        if (a[y+row,x]==bg or (a[y:y+h,x+n-1]!=bg).any()
                or np.count_nonzero(a[y:y+h,x:x+n]!=bg)<4):
            continue
        starts=np.r_[0,np.cumsum(adv[1:-1])].tolist()
        line=[(c,pos,d) for c,pos,d in zip(text[1:],starts,adv[1:])]
        crop=(0,0,w-n,1,[line],mask[:,n:],clean,r["shadow"],None)
        field=_sample_styles(crop,a[y:y+16,x+n:x+w],palette,tables)
        if r.get("source_shadow") is not None:
            shade=_unpack_mask(r["source_shadow"], count=16*w).reshape(16,w).astype(bool)
            field["source_shadow"]=_pack_mask(shade[:,n:])
        bounds=[x+n,y,x+w,y+h]
        field.update(x=x+n,y=y,height=h,kind="fixed",uncertain=False,
                     preserve_right_margin=True,placement={"align":"left","bounds":bounds.copy()},limits=bounds)
        regions[i]=field


def _restore_flat_table_heads(a, palette, tables, regions, bearings, existing):
    # A raster export can lose dots from the first live ink row but retain the
    # whole one-pixel cast below them. Repair only an authored table label.
    for r in regions:
        x, y, w, h = _geometry(r)
        shade = r["shadow"]
        if not r.get("uncertain") or h != 16 or y < 3 or shade is None:
            continue
        prefix = COLOR.sub("", r["text"])
        if not re.fullmatch(r"[一-鿿ぁ-ゖァ-ヺー]{2,6}", prefix):
            continue
        near = [q for q in regions if q["y"] in (y+16,y+32) and q["height"] == 16]
        if not all(any(q["y"] == row and abs(q["x"]-x) <= 2 and q["shadow"] == shade
                       for q in near) for row in (y+16,y+32)):
            continue
        columns = {q["x"] for q in near if q["y"] == y+16 and 18 <= q["x"]-x <= 144}
        columns &= {q["x"] for q in near if q["y"] == y+32}
        if not columns:
            continue
        end = min(columns)-2
        if end <= x+w+4 or any(q is not r and q["x"]<end and q["x"]+q["width"]>x
                                and q["y"]<y+16 and q["y"]+q["height"]>y
                                for q in (*regions,*existing)):
            continue
        box = a[y:y+16,x:end]
        bg = int(box[0,0])
        rail = a[y-3:y,x:end]
        if not (np.all(rail == rail[:,:1]) and np.all(rail != bg)):
            continue
        colors = set(np.unique(box)) - {bg,shade}
        if len(colors) != 1:
            continue
        ink = box == colors.pop()
        cast = box == shade
        live_rows = np.flatnonzero(ink.any(1))
        if not len(live_rows) or live_rows[0] not in (1,2,3) or ink[:,-2:].any():
            continue
        top = live_rows[0]
        virtual = ink.copy()
        virtual[top,:-1] = cast[top+1,1:] | (ink[top,:-1] & ink[top+1,1:])
        if not 1 <= np.count_nonzero(virtual[top] != ink[top]) <= 3:
            continue
        offset = np.zeros_like(ink)
        offset[1:,1:] = virtual[:-1,:-1]
        if not np.array_equal(offset & ~ink, cast):
            continue
        decoded = _spaced_line(virtual, bearings.strokes)
        if not decoded:
            continue
        origin, line = decoded
        label = "".join(ch for ch,_,_ in line)
        if not label.startswith(prefix) or len(label) <= len(prefix) or label not in bearings.picture_item_names:
            continue
        right = max(origin+sum(advance for _,_,advance in line), np.flatnonzero((ink|cast).any(0))[-1]+1)
        if ink[:,:origin].any() or cast[:,:origin].any() or right >= end-x:
            continue
        l, rr = x+origin, x+int(right)
        restored = _sample_styles((l,y,rr,1,[line],ink[:,origin:right],
                                   np.full((16,1),bg,dtype=a.dtype),shade,"spaced"),a,palette,tables)
        restored.update(kind="fixed", uncertain=False, preserve_right_margin=True,
                        placement={"align":"left","bounds":[l,y,end,y+16]},
                        limits=[l,y,end,y+16])
        r.update(restored)


class _FramedPair:
    """Read each physical line once, then decide which fields belong together."""

    def __init__(self, pixels, palette, tables, bearings, regions):
        self.pixels, self.palette, self.tables = pixels, palette, tables
        self.bearings, self.regions = bearings, regions

    def locate(self, existing):
        h,w = self.pixels.shape
        if not (40 <= h <= 64 and 72 <= w <= 192):
            return
        title = next((q for q in self.regions if q["y"] <= 4 and q["height"] == 16
                      and re.fullmatch(r"【[^】]+】", COLOR.sub("",q["text"]))),None)
        if title is None:
            return
        self.top = title["y"]+title["height"]
        self.bg = self.pixels[self.top,w//2]
        if self.pixels[self.top,0] == self.bg or self.pixels[self.top,-1] == self.bg:
            return
        margins = np.flatnonzero(self.pixels[self.top] != self.bg)
        self.left = max((int(k)+1 for k in margins if k < w//2),default=0)
        self.right = min((int(k) for k in margins if k > w//2),default=w)
        if not (2<=self.left<=6 and 2<=w-self.right<=6):
            return
        self.bottom = next((y for y in range(h-5,h-1) if np.all(self.pixels[y,self.left:self.right]!=self.bg)
                       and np.all(self.pixels[y,self.left:self.right]==self.pixels[y,self.left])
                       and np.all(self.pixels[y+1,self.left:self.right]!=self.bg) and np.all(self.pixels[y+1,self.left:self.right]==self.pixels[y+1,self.left])),None)
        if self.bottom is None or not 25<=self.bottom-self.top<=29:
            return
        if not (np.all(self.pixels[self.top:self.bottom,self.left-2:self.left] != self.bg)
                and np.all(self.pixels[self.top:self.bottom,self.right:self.right+2] != self.bg)):
            return
        if any(q["y"]<self.bottom and q["y"]+q["height"]>self.top and q["x"]<self.right and q["x"]+q["width"]>self.left
               for q in existing):
            return
        self.body=[q for q in self.regions if q is not title and q["y"]+q["height"]>self.top and q["y"]<self.bottom]
        if len(self.body)<3 or any(q["x"]<self.left or q["x"]+q["width"]>self.right for q in self.body):
            return
        self.box = self.pixels[self.top:self.bottom,self.left:self.right]
        colors = np.unique(self.box)
        self.shade = min(colors,key=lambda v:int(self.palette[v].sum()))
        if self.shade==self.bg:
            return
        colors = colors[(colors!=self.bg)&(colors!=self.shade)]
        if not 2<=len(colors)<=26 or int(self.palette[colors].min()) < int(self.palette[self.bg].max())+20:
            return
        self.ink = (self.box!=self.bg)&(self.box!=self.shade)
        self.cast = np.zeros_like(self.ink)
        self.cast[1:,1:] = self.ink[:-1,:-1]
        self.cast &= ~self.ink
        if not np.array_equal(self.box==self.shade,self.cast):
            return
        live = np.flatnonzero(self.ink.any(1))
        if len(live)<10:
            return
        parts = np.split(live,np.flatnonzero(np.diff(live)>=3)+1)
        if len(parts)!=2 or any(len(rows)<7 for rows in parts) or not 0<=parts[0][0]<=3:
            return
        self.pitch = int(parts[1][0]-parts[0][0])
        if not 12<=self.pitch<=14 or parts[0][-1]>=self.pitch or parts[1][-1]>=self.pitch+13:
            return
        return True

    def read_rows(self):
        self.cells = []
        self.lines = []
        self.values = []
        self.prose = []
        self.sources = []
        self.tracked = []
        for s,t in ((0,self.pitch),(self.pitch,len(self.ink))):
            if t-s >16:
                return
            tile=np.pad(self.box[s:t],((0,16-t+s),(0,0)),constant_values=self.bg)
            cell_ink=np.pad(self.ink[s:t],((0,16-t+s),(0,0)))
            cell_cast=np.pad(self.cast[s:t],((0,16-t+s),(0,0)))
            parsed=_spaced_line(cell_ink,self.bearings.strokes)
            widened_tracking = not parsed
            if widened_tracking:
                # A tracking change at one or two slots can break the stock
                # path. Only accept a complete enclosed sentence or stat row;
                # a majority of its letters must still be stock shapes.
                parsed=_spaced_line(cell_ink,self.bearings.bridge_strokes,native=self.bearings.strokes,compact=True)
                if parsed:
                    raw="".join(ch for ch,_,_ in parsed[1])
                    fields=re.split(r"[.,、､]",raw.rstrip(".,、､"))
                    signed=r"[一-鿿]{1,6}[+＋−-][0-9０-９]{1,3}"
                    numeric=r"[一-鿿]{1,6}[0-9０-９]{1,3}[%％]"
                    prose_candidate=(re.fullmatch(r"[一-鿿ぁ-ゖァ-ヺー。、・！？（）A-Z]{5,32}",raw)
                                     and len(re.findall(r"[ぁ-ゖァ-ヺ]",raw))>=2)
                    stat_candidate=(s==0 and 3<=len(fields)<=6
                                    and sum(bool(re.fullmatch(signed,f)) for f in fields)>=2
                                    and all(re.fullmatch(signed+"|"+numeric,f) for f in fields))
                    if not (prose_candidate or stat_candidate):
                        parsed=None
            if not parsed or parsed[0]>2:
                return
            start, row = parsed
            value="".join(ch for ch,_,_ in row)
            plain=(bool(re.fullmatch(r"[一-鿿ぁ-ゖァ-ヺー。、・！？（）A-Z]{5,32}", value))
                   and len(re.findall(r"[ぁ-ゖァ-ヺ]",value))>=2)
            # A printed multiplier tied to a level is a single effect caption,
            # not an extension of the upper numeric fields.
            if s and re.fullmatch(r"[A-Z][a-z]?[0-9]{1,2}[一-鿿ぁ-ゖァ-ヺー・]{2,16}×[0-9]{1,2}(?:[.．][0-9]{1,2})?倍",value):
                plain=True
            # A lower effect caption can also contain an inline resource amount.
            # Keep it with its prose, never with the separate upper stats.
            if s and re.fullmatch(r"[一-鿿ぁ-ゖァ-ヺーｦ-ﾟ]{5,20}[A-Z]{1,3}[0-9]{1,3}[一-鿿ぁ-ゖァ-ヺー]{2,8}",value):
                plain=True
            fragments=[q for q in self.body if s <= q["y"]-self.top < t]
            if plain and any(COLOR.sub("",q["text"]) not in value for q in fragments):
                return
            line=[(ch,pos+start,advance) if i else (ch,0,advance+start)
                  for i,(ch,pos,advance) in enumerate(row)]
            self.lines.append(line)
            self.cells.append((tile,cell_ink,cell_cast))
            self.values.append(value)
            self.prose.append(plain)
            self.sources.append(fragments)
            self.tracked.append(widened_tracking)
        return True

    def recover(self):
        # A rank-led prerequisite above a separately labelled effect is its own
        # line. Keep the full first cast, but never merge into the labelled row.
        self.paired_label = (not any(self.tracked) and re.fullmatch(r"[Ⅰ-Ⅻ][一-鿿ぁ-ゖァ-ヺー]{5,20}",self.values[0])
                and re.fullmatch(r"[一-鿿]{2,7}[:：][○●][一-鿿ぁ-ゖァ-ヺー]{3,20}",self.values[1])
                )
        if (self.paired_label and len(self.sources[0])>=2
                and all(COLOR.sub("",q["text"]) in self.values[0] for q in self.sources[0])
                and not self.ink[self.pitch].any()):
            n=self.pitch+1
            padding=((0,16-n),(0,0))
            pixels=np.pad(self.box[:n],padding,constant_values=self.bg)
            mask=np.pad(self.ink[:n],padding)
            shadows=np.pad(self.cast[:n],padding)
            crop=(0,0,self.right-self.left,1,[self.lines[0]],mask,np.full((16,1),self.bg,dtype=self.pixels.dtype),int(self.shade),None)
            region=_sample_styles(crop,pixels,self.palette,self.tables)
            bounds=[self.left,self.top,self.right,self.top+n]
            region.update(x=self.left,y=self.top,height=n,kind="fixed",uncertain=False,
                          source_shadow=_pack_mask(shadows),
                          preserve_right_margin=True,placement={"align":"left","bounds":bounds.copy()},limits=bounds)
            drop={id(q) for q in self.sources[0]}
            self.regions[:]=[q for q in self.regions if id(q) not in drop]+[region]
        self._restore_fields()
        effects = (not any(self.tracked) and re.fullmatch(
            r"([A-Z]{1,3}[一-鿿]{1,6}[+＋−-][0-9０-９]{1,4})[.、､]"
            r"([Ⅰ-Ⅻ][α-ω]?[×x][0-9０-９]{1,3}(?:[.．][0-9０-９]{1,3})?倍?)",
            self.values[1]))
        if (effects and re.search(r"[+＋−-][0-9０-９].*[+＋−-][0-9０-９]",self.values[0])
                and len(self.sources[1])==1 and COLOR.sub("",self.sources[1][0]["text"])==self.values[1]):
            # Keep the authored field separator fixed and keep the decimal with
            # its multiplier, even though both are drawn using the same dot.
            tile,mask,shadows=self.cells[1]
            full=self.lines[1]
            dot=effects.end(1)
            start,stop=full[dot][1],full[dot+1][1]
            touch=np.zeros_like(mask)
            touch[1:,start+1:stop+1]=mask[:-1,start:stop]
            touch &= shadows
            # Keep the separator ink and preserve any cast it shares with the
            # following field.
            if not mask[0].any() and mask[:,start:stop].any():
                new=[]
                for lo,hi,u,v in ((0,dot,0,start),(dot+1,len(full),stop,self.right-self.left)):
                    fg=mask[:,u:v]
                    fixed=touch[:,u:v]
                    observed=shadows[:,u:v] & ~fixed
                    observed[0]=False
                    expected = _shift_ink(fg)
                    if not np.array_equal(expected & ~fg,observed) or fg[:,-1].any():
                        break
                    line=[(c,x-u,d) for c,x,d in full[lo:hi]]
                    crop=(0,0,v-u,1,[line],fg,np.full((16,1),self.bg,dtype=self.pixels.dtype),int(self.shade),None)
                    field=_sample_styles(crop,tile[:,u:v],self.palette,self.tables)
                    y=self.top+self.pitch+1
                    bounds=[self.left+u,y,self.left+v,self.bottom]
                    field.update(x=self.left+u,y=y,height=self.bottom-y,clip_top=1,kind="fixed",
                                 uncertain=False,source_shadow=_pack_mask(observed),
                                 preserve_right_margin=True,placement={"align":"left","bounds":bounds.copy()},limits=bounds)
                    if fixed.any():
                        field["preserved_pixels"]=[[int(x),int(d)-1] for d,x in zip(*np.nonzero(fixed))]
                    new.append(field)
                if len(new)==2:
                    self.regions[:]=[q for q in self.regions if q is not self.sources[1][0]]+new
        labelled_effect = self.paired_label and all(COLOR.sub("",q["text"]) in self.values[1] for q in self.sources[1])
        if self.prose == [False,True] or labelled_effect:
            # A caption below numeric fields is independently editable. Don't
            # merge its geometry with the stats or consume their final shadow.
            if ((not labelled_effect and not re.search(r"[+＋−-][0-9０-９]|[0-9０-９][%％]",self.values[0]))
                    or len(self.sources[1])<2 or self.cells[1][1][0].any()):
                return
            tile,mask,shadows=self.cells[1]
            shadows[0]=False
            crop=(0,0,self.right-self.left,1,[self.lines[1]],mask,np.full((16,1),self.bg,dtype=self.pixels.dtype),int(self.shade),None)
            region=_sample_styles(crop,tile,self.palette,self.tables)
            y=self.top+self.pitch+1
            region.update(x=self.left,y=y,height=self.bottom-y,clip_top=1,kind="fixed",uncertain=False,
                          source_shadow=_pack_mask(shadows),
                          preserve_right_margin=True,placement={"align":"left","bounds":[self.left,y,self.right,self.bottom]},
                          limits=[self.left,y,self.right,self.bottom])
            drop={id(q) for q in self.sources[1]}
            self.regions[:]=[q for q in self.regions if id(q) not in drop]+[region]
            return
        if not all(self.prose) or sum(len(re.findall(r"[ぁ-ゖァ-ヺ]",s)) for s in self.values)<5:
            return
        capitals=[re.findall(r"[A-Z]", row) for row in self.values]
        if any(capitals) and (len(capitals[0])!=1 or capitals[0]!=capitals[1]
                or not all(re.search(r"[一-鿿ぁ-ゖァ-ヺ][A-Z][一-鿿ぁ-ゖァ-ヺ]",row) for row in self.values)):
            return
        area, mask, shadows=(np.vstack([row[i] for row in self.cells]) for i in range(3))
        crop=(0,0,self.right-self.left,2,self.lines,mask,np.full((32,1),self.bg,dtype=self.pixels.dtype),int(self.shade),None)
        region=_sample_styles(crop,area,self.palette,self.tables)
        region.update(x=self.left,y=self.top,height=self.bottom-self.top,kind="fixed",row_pitch=self.pitch,uncertain=False,
                      source_shadow=_pack_mask(shadows),
                      preserve_right_margin=True,placement={"align":"left","bounds":[self.left,self.top,self.right,self.bottom]},
                      limits=[self.left,self.top,self.right,self.bottom])
        drop={id(q) for q in self.body}
        self.regions[:]=[q for q in self.regions if id(q) not in drop]+[region]

    def _restore_fields(self):
        for ix, (head,line,known,is_prose) in enumerate(zip(self.values,self.lines,self.sources,self.prose)):
            if is_prose:
                continue
            start = ix*self.pitch
            end = self.pitch+1 if ix == 0 else len(self.box)
            clip = ix  # Keep the preceding row's remaining cast.
            if clip and self.ink[start].any():
                continue
            used = set()
            restored = []
            signed=r"[一-鿿]{1,6}(?:・[一-鿿]{1,3})?[+＋−-][0-9０-９]{1,3}"
            percent=r"[一-鿿]{1,6}[0-9０-９]{1,3}[%％]"
            # Blank space is a divider only when the complete row consists of
            # distinct signed fields and the raster itself shows the gap.
            spaced=bool(re.fullmatch(signed+r"(?: "+signed+r"){1,4}",head)
                        and any(ch==" " and advance>=6 for ch,_,advance in line))
            for token in re.finditer(r"[^.、､ ]+" if spaced else r"[^.、､]+",head):
                i,j=token.span()
                value=token[0]
                numeric = re.fullmatch(signed+"|"+percent, value)
                # A trailing effect clause shares the card but not the value's
                # translation slot. Keep it on its own proven glyph rectangle.
                clause = (ix == 1 and i and re.search(r"(?:[+＋−-][0-9０-９]+|[0-9０-９][%％])[.、､]$", head[:i])
                          and re.fullmatch(r"[0-9A-Za-z]{0,3}[一-鿿ぁ-ゖァ-ヺーα-ωⅠ-Ⅻ・]{5,28}",value)
                          and re.search(r"[ぁ-ゖァ-ヺ]",value))
                ranked_prefix = (ix == 1 and i == 0 and re.fullmatch(r"[Ⅰ-Ⅻ][一-鿿ぁ-ゖァ-ヺー]{3,12}",value)
                                 and re.fullmatch(r"[.、､][一-鿿]{1,6}[+＋−-][0-9０-９]{1,3}[.、､]?",head[j:]))
                if not numeric and not clause and not ranked_prefix:
                    continue
                u=line[i][1]
                v=line[j-1][1]+line[j-1][2]
                if v-u<18 or v>self.right-self.left or (v==self.right-self.left and not clause):
                    continue
                candidates=[q for q in known if q["x"]<self.left+v and q["x"]+q["width"]>self.left+u]
                if len(candidates)<(1 if ranked_prefix else 2) or any(id(q) in used for q in candidates):
                    continue
                pieces=[COLOR.sub("",q["text"]).rstrip(".、､") for q in candidates]
                if ranked_prefix and pieces != [value[1:]]:
                    continue
                if any(q["x"]<self.left+u or q["x"]+q["width"]>self.left+v+6 or not frag or frag not in value
                       for q,frag in zip(candidates,pieces)):
                    continue
                preserved = []
                tail = self.ink[start:end,v-1]
                if tail.any() and self.tracked[ix] and j < len(line) and not self.ink[start:end,v].any():
                    # The tracked path can use the visual width without leaving
                    # room for its one-pixel cast. Own a blank-ink column only.
                    v += 1
                elif tail.any():
                    # A wide percent can cast into the first column of the
                    # following punctuation. Preserve the visible punctuation.
                    if (not value.endswith(("%","％")) or j==len(line) or v+1>=self.right-self.left):
                        continue
                    dots=np.flatnonzero(self.ink[start:end,v])
                    if not (1<=len(dots)<=3 and dots[0]>=self.pitch-4
                            and all(start+d+1<end and self.ink[start+d+1,v+1] for d in dots)):
                        continue
                    v += 1
                    preserved = [[v-u-1,int(d)] for d in dots]
                orig=self.box[start:end,u:v]
                fg=self.ink[start:end,u:v].copy()
                actual_cast=self.cast[start:end,u:v].copy()
                actual_cast[:clip]=False
                if preserved:
                    fg[:,-1]=False
                if i and head[i-1] in ".、､" and u:
                    # The separator may have its ink and cast in the opening
                    # character's blank bearing. Keep only proven foreign dots.
                    before = np.flatnonzero(self.ink[start:end,u-1])
                    if len(before) and before[0]>=self.pitch-2:
                        overlap = [int(d)+1 for d in before if d+1<len(fg) and actual_cast[d+1,0]]
                        actual_cast[overlap,0]=False
                        preserved.extend([0,y] for y in overlap)
                        edge = np.flatnonzero(fg[:,0])
                        if 1<=len(edge)<=2 and edge[0]>=self.pitch-2 and abs(int(edge[0])-int(before[-1]))<=1:
                            fg[edge,0]=False
                            preserved.extend([0,int(y)] for y in edge)
                            overlap = [int(d)+1 for d in edge if d+1<len(fg) and actual_cast[d+1,1]]
                            actual_cast[overlap,1]=False
                            preserved.extend([1,y] for y in overlap)
                expect = _shift_ink(fg)
                if not np.array_equal(expect & ~self.ink[start:end,u:v],actual_cast):
                    continue
                pad=((0,16-len(orig)),(0,0))
                props=(0,0,v-u,1,[[(ch,pos-u,advance) for ch,pos,advance in line[i:j]]],
                       np.pad(fg,pad),np.full((16,1),self.bg,dtype=self.pixels.dtype),int(self.shade),None)
                field=_sample_styles(props,np.pad(orig,pad,constant_values=self.bg),self.palette,self.tables)
                l,r=self.left+u,self.left+v
                bounds=[l,self.top+start+clip,r,self.top+end]
                field.update(x=l,y=bounds[1],height=end-start-clip,kind="fixed",uncertain=False,
                             source_shadow=_pack_mask(np.pad(actual_cast,pad)),
                             preserve_right_margin=True,placement={"align":"left","bounds":bounds.copy()},limits=bounds)
                if clip:
                    field["clip_top"]=clip
                if preserved:
                    field["preserved_pixels"]=[[x,y-clip] for x,y in preserved]
                restored.append(field)
                used.update(id(q) for q in candidates)
            if restored:
                self.regions[:]=[q for q in self.regions if id(q) not in used]+restored


def _restore_tight_framed_text(a, palette, tables, regions, bearings, existing):
    pair = _FramedPair(a, palette, tables, bearings, regions)
    if pair.locate(existing) and pair.read_rows():
        pair.recover()


def _restore_repeated_roster_prefixes(a, palette, tables, regions, existing):
    heads = defaultdict(dict)
    for q in regions:
        plain = COLOR.sub("",q["text"])
        match = re.fullmatch(r"([?？]{2,4})([:：])([^\n:：]+)",plain)
        if match and q["height"]==16 and not q.get("clip_top") and len(q["advances"])==1:
            widths = tuple(q["advances"][0][:len(match[1])])
            heads[(q["x"],match[1],match[2],widths,q["shadow"])][q["y"]] = q
    for tail in regions:
        text = COLOR.sub("",tail["text"])
        suffix = re.fullmatch(r"([:：])([^\n:：]{1,6})",text)
        clip = tail.get("clip_top",0)
        if not suffix or not clip or len(tail["advances"])!=1 or tail["shadow"] is None:
            continue
        x,y = tail["x"],tail["y"]-clip
        end = x+tail["width"]
        if y<0 or y+16>len(a):
            continue
        for (left,prefix,colon,widths,shade),rows in heads.items():
            if suffix[1]!=colon or shade!=tail["shadow"] or left+sum(widths)!=x:
                continue
            if any(q is not tail and q["x"]<end and q["x"]+q["width"]>left and
                   q["y"]<y+16 and q["y"]+q["height"]>y for q in (*regions,*existing)):
                continue
            # At a roster edge both reference rows can be on the same side.
            if not any(all(k in rows and np.array_equal(a[y:y+16,left:x],a[k:k+16,left:x])
                           for k in pair) for pair in ((y-32,y-16),(y-16,y+16),(y+16,y+32))):
                continue
            tile = a[y:y+16,left:end]
            bg = tile[0,0]
            colors = np.unique(tile)
            ink = (tile!=bg)&(tile!=shade)
            cast = _shift_ink(ink)
            if len(colors)!=3 or not np.array_equal(cast & ~ink,tile==shade):
                continue
            advances = (*widths,*tail["advances"][0])
            if len(advances)!=len(prefix+text) or sum(advances)>end-left:
                continue
            line=[]
            pos=0
            for ch,width in zip(prefix+text,advances):
                line.append((ch,pos,width))
                pos+=width
            fixed=_sample_styles((left,y,end,1,[line],ink,np.full((16,1),bg,dtype=a.dtype),shade,None),a,palette,tables)
            bounds = [left,y,end,y+16]
            fixed.update(kind="fixed",clip_top=0,uncertain=False,preserve_right_margin=True,
                         placement={"align":"left","bounds":bounds.copy()},limits=bounds)
            tail.update(fixed)
            break


def _restore_author_roster_suffixes(a, palette, tables, regions, bearings, existing):
    for tail in regions:
        if not tail.get("uncertain") or tail["height"]!=16 or tail["shadow"] is None:
            continue
        text=COLOR.sub("",tail["text"])
        match=re.fullmatch(r"([?？]{2,4}[:：])([一-鿿ぁ-ゖァ-ヺー]{2,20})([A-ZＡ-Ｚ])",text)
        if not match:
            continue
        left,y=tail["x"],tail["y"]
        stem=match[2]
        if not any(q["y"] in (y-16,y+16) and abs(q["x"]-left)<=2
                   and COLOR.sub("",q["text"])==match[1]+stem for q in regions):
            continue
        shade=tail["shadow"]
        tracked=a[y:y+16,left:min(a.shape[1],left+tail["width"]+14)]
        bg=tracked[0,0]
        empty=(tracked==bg).all(0)
        edge=next((x for x in range(tail["width"],len(empty)-1) if empty[x] and empty[x+1]),None)
        if edge is None or edge-tail["width"]<3:
            continue
        width=edge+1
        end=left+width
        if any(q is not tail and q["x"]<end and q["x"]+q["width"]>left
               and q["y"]<y+16 and q["y"]+q["height"]>y for q in (*regions,*existing)):
            continue
        tile=tracked[:,:width]
        if len(np.unique(tile))!=3:
            continue
        ink=(tile!=bg)&(tile!=shade)
        actual=tile==shade
        cast = _cast_shadow(ink)
        missing=cast & ~actual
        if (np.any(actual & ~cast) or missing[:,:width-1].any() or missing.sum()>2):
            continue
        parsed=_spaced_line(ink,bearings.bridge_strokes,native=bearings.strokes,compact=True)
        if not parsed or parsed[0]!=0:
            continue
        line=parsed[1]
        full="".join(c for c,_,_ in line)
        if not full.startswith(text) or not re.fullmatch(r"[A-ZＡ-Ｚ]{1,2}",full[len(text):]):
            continue
        names=bearings.picture_enemy_names
        if stem not in names or full[len(match[1]):] not in names or text[len(match[1]):] in names:
            continue
        recovered=_sample_styles((left,y,end,1,[line],ink,np.full((16,1),bg,dtype=a.dtype),shade,"spaced"),
                                 a,palette,tables)
        bounds=[left,y,end,y+16]
        recovered.update(kind="fixed",uncertain=False,preserve_right_margin=True,
                         placement={"align":"left","bounds":bounds.copy()},limits=bounds)
        tail.update(recovered)


def _restore_ranked_skill_title(a, palette, tables, regions, bearings):
    if len(regions)!=1 or a.shape[0]!=16 or a.shape[1]>180:
        return
    r=regions[0]
    x,w,shade=r["x"],r["width"],r["shadow"]
    if not (24<=x<=28 and r["y"]==0 and r["height"]==16 and shade is not None
            and len(r["advances"])==1):
        return
    text=COLOR.sub("",r["text"])
    if not re.fullmatch(r"[ぁ-ゖァ-ヺ一-鿿ー]{3,18}",text):
        return
    left=x-24
    view=a[:,left:x+w]
    bg=view[0,0]
    if len(np.unique(view))!=3:
        return
    ink=(view!=bg)&(view!=shade)
    actual=view==shade
    cast = _shift_ink(ink)
    if not np.array_equal(cast & ~ink,actual):
        return
    first=ink[:,:12]
    columns=np.flatnonzero(first.any(0))
    if len(columns)<7:
        return
    key=np.packbits(first[:,columns[0]:columns[-1]+1].T).tobytes()
    if ("★",int(columns[0]),12) not in bearings.strokes.get(key,()):
        return
    names=[name for name in bearings.picture_skill_names if len(name)==len(text)+2
           and name.endswith(text) and re.fullmatch(r"★[一-鿿]",name[:2])]
    if not 1<=len(names)<=8 or text in bearings.picture_skill_names:
        return
    options={name[1] for name in names}
    verified=set()
    body=ink[:,12:24]
    for shape, variants in bearings.strokes.items():
        for character,origin,advance in variants:
            if character not in options or advance!=12 or origin+len(shape)//2>12:
                continue
            stock=np.zeros_like(body)
            stock[:,origin:origin+len(shape)//2]=np.unpackbits(np.frombuffer(shape,np.uint8).reshape(-1,2),axis=1).T
            delta=np.flatnonzero((stock ^ body).any(1))
            if not len(delta):
                verified.add(character)
                continue
            # The authored glyph can shift exactly one intact horizontal stroke.
            # Require all other rows and all positions within the stroke to agree.
            if len(delta)==2 and delta[1]-delta[0]==1:
                p,q=delta
                up=body[p] & ~stock[p]
                down=stock[q] & ~body[q]
                if np.array_equal(up,down) and np.count_nonzero(up)>=4 and not np.any(stock[p]&~body[p] | body[q]&~stock[q]):
                    verified.add(character)
    if len(verified)!=1:
        return
    chars=next(name for name in names if name[1] in verified)
    spans=[12,12,*r["advances"][0]]
    if len(chars)!=len(spans) or sum(spans)>view.shape[1]:
        return
    line=[]
    pos=0
    for ch,advance in zip(chars,spans):
        line.append((ch,pos,advance))
        pos+=advance
    fixed=_sample_styles((left,0,x+w,1,[line],ink,np.full((16,1),bg,dtype=a.dtype),shade,None),a,palette,tables)
    bounds=[left,0,x+w,16]
    fixed.update(kind="fixed",uncertain=False,preserve_right_margin=True,
                 placement={"align":"left","bounds":bounds.copy()},limits=bounds)
    r.update(fixed)


def _restore_lifted_table_closers(a, palette, tables, regions, bearings, existing):
    for r in regions:
        if not r.get("uncertain") or r["height"]!=16 or len(r["advances"])!=1 or r["shadow"] is None:
            continue
        text=COLOR.sub("",r["text"])
        if not re.fullmatch(r"【[一-鿿ぁ-ゖァ-ヺー]{2,7}",text):
            continue
        left,y=r["x"],r["y"]
        start=left+r["width"]
        end=start+18
        if y<3 or end>=a.shape[1] or sum(r["advances"][0])!=r["width"]:
            continue
        if not all(any(q["y"]==yy and abs(q["x"]-left)<=3 and q["shadow"]==r["shadow"]
                       and re.fullmatch(r"【[一-鿿ぁ-ゖァ-ヺー]{1,8}】",COLOR.sub("",q["text"]))
                       for q in regions) for yy in (y+16,y+32)):
            continue
        if any(q is not r and q["x"]<end and q["x"]+q["width"]>left and
               q["y"]<y+16 and q["y"]+q["height"]>y for q in (*regions,*existing)):
            continue
        tile=a[y:y+16,left:end]
        shade=r["shadow"]
        bg=tile[0,0]
        rail=a[y-3:y,left:end]
        if not np.all(rail==rail[:,:1]) or np.any(rail==bg) or len(np.unique(tile))!=3:
            continue
        ink=(tile!=bg)&(tile!=shade)
        cast = _shift_ink(ink)
        if not np.array_equal(cast & ~ink,tile==shade) or np.any(a[y:y+16,end]!=bg):
            continue
        added=ink[:,-18:]
        kanji,close=added[:,:12],added[:,12:]
        if not close.any() or close[-1].any():
            continue
        # The close and just the right component of its adjacent glyph were
        # lifted together. Match exact shapes after one shared row shift.
        close=np.roll(close,1,axis=0)
        cols=np.flatnonzero(close.any(0))
        key=np.packbits(close[:,cols[0]:cols[-1]+1].T).tobytes()
        if not any(ch=="】" and off==cols[0] for ch,off,_ in bearings.strokes.get(key,())):
            continue
        letters=set()
        cols=np.flatnonzero(kanji.any(0))
        for split in (int(k) for k in cols[1:] if k>=2 and k<=9
                      and not kanji[:,k-2:k].any() and not kanji[-1,k:].any()):
            fixed=kanji.copy()
            fixed[:,split:]=np.roll(fixed[:,split:],1,axis=0)
            key=np.packbits(fixed[:,cols[0]:cols[-1]+1].T).tobytes()
            letters.update(ch for ch,off,advance in bearings.strokes.get(key,())
                           if "一"<=ch<="鿿" and off==cols[0] and advance==12)
        if len(letters)!=1:
            continue
        width=[*r["advances"][0],12,6]
        line=[]
        pos=0
        for ch,advance in zip(text+letters.pop()+"】",width):
            line.append((ch,pos,advance))
            pos+=advance
        fixed=_sample_styles((left,y,end,1,[line],ink,np.full((16,1),bg,dtype=a.dtype),shade,None),a,palette,tables)
        bounds=[left,y,end,y+16]
        fixed.update(kind="fixed",uncertain=False,preserve_right_margin=True,limits=bounds,
                     placement={"align":"right","bounds":bounds.copy()})
        r.update(fixed)


def _restore_detached_halfwidth_voicing(a, palette, tables, regions, bearings, existing):
    for r in regions:
        text=COLOR.sub("",r["text"])
        if (r["height"]!=16 or not r.get("uncertain") or len(r["advances"])!=1 or r["shadow"] is None
                or not re.match(r"^[ﾞﾟ][ｦ-ﾝ]{2}",text)):
            continue
        x,y=r["x"],r["y"]
        shade=r["shadow"]
        before=[q for q in regions if q["y"]==y and q["height"]==16 and q["shadow"]==shade
                and 6<=x-q["x"]-q["width"]<=10 and q["text"].endswith(("+","＋"))]
        if len(before)!=1:
            continue
        left=before[0]["x"]+before[0]["width"]
        end=x+r["width"]
        if any(q is not r and q["x"]<end and q["x"]+q["width"]>left and
               q["y"]<y+16 and q["y"]+q["height"]>y for q in (*regions,*existing)):
            continue
        tile=a[y:y+16,left:end]
        bg=tile[0,0]
        if len(np.unique(tile))!=3:
            continue
        ink=(tile!=bg)&(tile!=shade)
        observed=tile==shade
        cast = _cast_shadow(ink)
        missed=np.argwhere(observed & ~cast)
        if len(missed)!=1 or np.any(cast & ~observed):
            continue
        yy,xx=missed[0]
        gap=x-left
        if not (1<=xx<gap and 1<=yy<=14 and tile[yy-1,xx-1]==bg):
            continue
        glyph=ink[:,:gap].copy()
        glyph[yy-1,xx-1]=True
        cols=np.flatnonzero(glyph.any(0))
        key=np.packbits(glyph[:,cols[0]:cols[-1]+1].T).tobytes()
        heads={ch for ch,off,advance in bearings.bridge_strokes.get(key,())
               if "ｶ"<=ch<="ﾎ" and abs(off-cols[0])<=1 and abs(advance-gap)<=1
               and len(unicodedata.normalize("NFKC",ch+text[0]))==1}
        if len(heads)!=1:
            continue
        letters=[(heads.pop(),0,gap)]
        base=gap
        for ch,advance in zip(text,r["advances"][0]):
            letters.append((ch,base,advance))
            base+=advance
        fixed=_sample_styles((left,y,end,1,[letters],ink,np.full((16,1),bg,dtype=a.dtype),shade,"spaced"),
                             a,palette,tables)
        bounds=[left,y,end,y+16]
        fixed.update(kind="fixed",uncertain=False,preserve_right_margin=True,
                     limits=bounds,placement={"align":"left","bounds":bounds.copy()})
        r.update(fixed)


def _restore_last_list_item(a, palette, tables, regions, bearings, existing):
    for r in regions:
        if not r.get("uncertain") or r["height"]!=16 or len(r["advances"])!=1 or r["shadow"] is None:
            continue
        original=COLOR.sub("",r["text"])
        field=re.fullmatch(r"[一-鿿]{2,6}[:：]([一-鿿ぁ-ゖァ-ヺー]{2,28})",original)
        if not field:
            continue
        x,y,shadow=r["x"],r["y"],r["shadow"]
        if y+18>=len(a) or x+r["width"]+22>=a.shape[1]:
            continue
        pen=np.unique(_unpack_pixels(r["ink_palette"]))
        if len(pen)!=1:
            continue
        background=a[y,x]
        scan=a[y:y+16,x:min(x+r["width"]+84,a.shape[1])]
        border=np.flatnonzero(~np.isin(scan,(background,shadow,pen[0])).all(0))
        if not len(border):
            continue
        w=int(border[0])
        edge=x+w
        if not 22<=w-r["width"]<=72:
            continue
        rail=a[y,edge]
        if (not np.all(a[y:y+16,edge]==rail) or not np.all(a[y+17,x:edge+1]==rail)
                or not np.all(a[y+16,x:edge]==background) or not np.all(scan[:,w-2:w]==background)):
            continue
        if any(q is not r and q["x"]<edge and q["x"]+q["width"]>x
               and q["y"]<y+16 and q["y"]+q["height"]>y for q in (*regions,*existing)):
            continue
        names=bearings.picture_item_names
        if field[1] not in names:
            continue
        tile=scan[:,:w]
        ink=tile==pen[0]
        cast = _shift_ink(ink)
        if not np.array_equal(cast & ~ink,tile==shadow):
            continue
        decoded=_spaced_line(ink,bearings.bridge_strokes,native=bearings.strokes,compact=True)
        if not decoded or decoded[0]!=0:
            continue
        line=decoded[1]
        text="".join(ch for ch,_,_ in line)
        if not text.startswith(original):
            continue
        item=re.fullmatch(r"[,、､，]([一-鿿ぁ-ゖァ-ヺー]{2,28})",text[len(original):])
        # Some authored names end in a star used by menus but omitted in
        # the printed list. The exact foreground determines whether it exists.
        if not item or not any(item[1]+suffix in names for suffix in ("","★","☆")):
            continue
        fixed=_sample_styles((x,y,edge,1,[line],ink,np.full((16,1),background,dtype=a.dtype),shadow,"spaced"),
                             a,palette,tables)
        bounds=[x,y,edge,y+16]
        fixed.update(kind="fixed",uncertain=False,preserve_right_margin=True,
                     placement={"align":"left","bounds":bounds.copy()},limits=bounds)
        r.update(fixed)


def _restore_framed_sentence_end(a, palette, tables, regions, existing):
    for main in regions.copy():
        if main["height"] != 32 or main.get("clip_top") or len(main["advances"])!=2:
            continue
        first=COLOR.sub("",main["text"]).split("\n")
        if len(first)!=2 or not (first[0].endswith(("、","，")) and first[1].endswith(("を","が","に"))):
            continue
        x,y=main["x"],main["y"]
        if not any(q["x"]==x and q["y"]+q["height"]==y and q["text"].endswith("。")
                   for q in regions if q is not main):
            continue
        follows=[q for q in regions if q["y"]==y+32 and q["height"]==16 and x<=q["x"]<=x+5
                 and not q.get("clip_top") and len(q["advances"])==1 and q["text"].endswith("。")]
        if len(follows)!=1:
            continue
        tail=follows[0]
        text=COLOR.sub("",tail["text"])
        if not re.fullmatch(r"[Ⅰ-ⅫＩＶＸΙ]{1,4}[α-ω]?[一-鿿ぁ-ゖァ-ヺー]{6,24}。",text):
            continue
        right=main.get("limits",[0,0,0,0])[2]
        end=y+48
        if (not x+100<right<a.shape[1] or end>=a.shape[0]
                or tail.get("limits",[0,0,0,0])[2]!=right or main["x"]+main["width"]>right
                or tail["x"]+tail["width"]>right or tail["shadow"]!=main["shadow"]):
            continue
        if any(q is not main and q is not tail and q["x"]<right and q["x"]+q["width"]>x
               and q["y"]<end and q["y"]+q["height"]>y for q in (*regions,*existing)):
            continue
        tile=a[y:end,x:right]
        bg=tile[0,0]
        shade=main["shadow"]
        rail=a[y,right]
        if len(np.unique(tile))!=3 or not np.all(a[y:end,right]==rail) or rail in np.unique(tile):
            continue
        ink=(tile!=bg)&(tile!=shade)
        cast = _shift_ink(ink)
        if not np.array_equal(cast&~ink,tile==shade):
            continue
        rows=[]
        for value,adv,indent in zip((*first,text),(*main["advances"],tail["advances"][0]),(0,0,tail["x"]-x)):
            if len(value)!=len(adv) or sum(adv)+indent>right-x:
                break
            widths=[adv[0]+indent,*adv[1:]]
            pos=0
            row=[]
            for ch,n in zip(value,widths):
                row.append((ch,pos,n))
                pos+=n
            rows.append(row)
        if len(rows)!=3:
            continue
        group=(x,y,right,3,rows,ink,np.full((48,1),bg,dtype=a.dtype),shade,None)
        found=_sample_styles(group,a,palette,tables)
        bounds=[x,y,right,end]
        found.update(kind="fixed",uncertain=False,preserve_right_margin=True,
                     placement={"align":"left","bounds":bounds.copy()},limits=bounds)
        i=regions.index(main)
        regions[i]=found
        regions.remove(tail)


def _native_stat_gap_rows(a, palette, tables, bearings, regions):
    """Recover exact left-hand fields in a native table bracketed by two reads."""
    if len(regions) != 2:
        return []
    upper, lower = sorted(regions, key=lambda r: r["y"])
    y0, y1 = upper["y"], lower["y"]
    if (upper["x"] != lower["x"] or upper["height"] != 16 or lower["height"] != 16
            or not 48 <= y1 - y0 <= 96 or (y1 - y0) % 16
            or lower.get("shadow") is None or y1 + 16 > len(a)):
        return []
    x, shade = lower["x"], lower["shadow"]
    end = x + lower["width"]
    if not 0 <= x < end <= a.shape[1]:
        return []
    sample = a[y0 + 16:y1 + 16, x:end]
    counts = np.bincount(sample.ravel())
    fill = int(counts.argmax())
    if 3 * counts[fill] < 2 * sample.size or shade == fill:
        return []

    candidates = []
    structure = None
    for y in range(y1, y0, -16):
        row = a[y:y + 16, x:end]
        ink = (row != fill) & (row != shade)
        shadow = row == shade
        cast = _shift_ink(ink)
        if (not shadow.any() or not np.array_equal(cast & ~ink, shadow)
                or not (hit := _spaced_line(ink, bearings.strokes)) or hit[0] != 0):
            return []
        glyphs = [(ch, left, width) for ch, left, width in hit[1] if not ch.isspace()]
        breaks = [i for i, (ch, _, _) in enumerate(glyphs)
                  if unicodedata.category(ch).startswith("P")]
        if len(breaks) != 1:
            return []
        split = breaks[0]
        before, after = glyphs[:split], glyphs[split + 1:]
        if (not before or len(after) < 2 or not all(ch.isdecimal() for ch, _, _ in after[:-1])
                or not after[-1][0].isascii() or not after[-1][0].isalpha()
                or after[-1][1] + after[-1][2] != row.shape[1]):
            return []
        _, boundary, separator_width = glyphs[split]
        signature = (glyphs[split], after[-1], ink[:, boundary:boundary + separator_width].tobytes())
        if y == y1:
            expected = "".join(COLOR.sub("", lower["text"]).split())
            if ("".join(ch for ch, _, _ in glyphs) != expected
                    or not any(has_japanese_letters(ch) for ch, _, _ in before)):
                return []
            structure = signature
            continue
        if (signature != structure or len(before) < 2
                or not all(ch.isascii() and ch.isalpha() for ch, _, _ in before)
                or np.any(ink[:, boundary - 1])):
            return []
        # A separate left field may be translated without reflowing the
        # witnessed separator and the right-aligned value column.
        label = ink[:, :boundary]
        limits = [x, y, x + boundary, y + 16]
        region = _sample_styles((x, y, x + boundary, 1, [before], label,
                                 np.full(label.shape, fill, np.uint8), shade, "spaced"),
                                a, palette, tables)
        region.update(kind="fixed", limits=limits,
                      placement={"bounds": limits.copy(), "align": "left"},
                      preserve_right_margin=True)
        candidates.append(region)
    return candidates[::-1]


@lru_cache(maxsize=1)
def _five_by_seven_digits():
    segments = {
        "a": (0, slice(None)), "b": (slice(1, 3), 4), "c": (slice(4, 6), 4),
        "d": (6, slice(None)), "e": (slice(4, 6), 0), "f": (slice(1, 3), 0),
        "g": (3, slice(None)),
    }
    result = []
    for drawn in ("abcdef", "bc", "abdeg", "abcdg", "bcfg", "acdfg", "acdefg", "abc",
                  "abcdefg", "abcdfg"):
        raster = np.zeros((7, 5), bool)
        for segment in drawn:
            raster[segments[segment]] = True
        result.append(raster)
    return tuple(result)


def _uncertain_digit_axis_mark(a, region):
    """Reject a small glyph alias only inside a witnessed raster number ladder."""
    if (not region.get("uncertain") or not region.get("ink") or region["height"] != 16
            or not 5 <= region["width"] <= 8 or region.get("shadow") is not None
            or len(COLOR.sub("", region["text"])) != 1):
        return False
    width = region["width"]
    bits = _unpack_pixels(region["ink"])
    source = np.unpackbits(bits, count=16*width).reshape(16, width)
    yy, xx = np.nonzero(source)
    if not len(xx) or np.ptp(xx) != 4 or np.ptp(yy) != 6:
        return False
    gx, gy = region["x"] + int(xx.min()), region["y"] + int(yy.min())
    height, width = a.shape
    if not (1 <= gx and gx + 5 < width and 0 <= gy <= height - 7):
        return False
    digits = _five_by_seven_digits()
    signal = source[int(yy.min()):int(yy.max())+1, int(xx.min()):int(xx.max())+1].astype(bool)
    options = [n for n, mask in enumerate(digits) if np.array_equal(signal, mask)]
    if len(options) != 1:
        return False
    current = options[0]
    mark = a[gy:gy+7, gx:gx+5]
    paper = int(a[gy, gx-1])
    colors = np.unique(mark[signal])
    if len(colors) != 1 or colors[0] == paper:
        return False
    ink = int(colors[0])

    def exact(y, mask):
        patch = a[y:y+7, gx-1:gx+6]
        expected = np.full((7, 7), paper, np.uint8)
        expected[:, 1:-1][mask] = ink
        return np.array_equal(patch, expected)

    if not exact(gy, signal):
        return False
    for pitch in range(10, 29):
        peers = []
        for n, mask in enumerate(digits):
            y = gy + (n-current)*pitch
            if n != current and 0 <= y <= height-7 and exact(y, mask):
                peers.append(n)
        if len(peers) >= 4 and min(peers) < current < max(peers):
            return True
    return False


def _witnessed_indented_dialogue_pair(a, palette, bearings, regions, transparency):
    """Join adjacent native lines from the same proved dialogue lane."""
    if a.shape not in ((80, 320), (240, 320)) or len(regions) != 2 or transparency is not None:
        return None
    first, second = sorted(regions, key=lambda r: r["y"])
    if any(r.get("kind") != "fixed" or r.get("frame") or r.get("outline")
           or r["height"] != 16 or r.get("clip_top") or r.get("limits") is None for r in regions):
        return None
    x, y = first["x"], first["y"]
    la, _, ra, _ = first["limits"]
    lb, _, rb, _ = second["limits"]
    shade = first.get("shadow")
    if (not 48 <= x <= 96 or second["y"] != y+16 or second["x"] != x+12
            or y % 80 not in (8, 24) or la != lb or ra != rb or shade is None
            or second.get("shadow") != shade or ra < a.shape[1]-10):
        return None
    texts = [COLOR.sub("", r["text"]) for r in (first, second)]
    if (not texts[0].startswith("「") or texts[0].endswith("」")
            or texts[1].startswith(("「", "『"))):
        return None
    left, rail = x-8, ra-8
    if not 0 <= left < rail <= a.shape[1]:
        return None
    slab = a[y:y+32, left:rail]
    if len(slab) != 32:
        return None
    base = slab[:, -1:]
    if not np.all(slab[:, :3] == base) or not np.all(slab[:, -8:] == base):
        return None
    cuts = []
    lines = []
    full_ink = np.zeros_like(slab, bool)
    full_cast = np.zeros_like(slab, bool)
    for index, previous in enumerate((first, second)):
        section = slice(16*index, 16*(index+1))
        row = slab[section]
        marked = row != base[section]
        ink = marked & (row != shade)
        cast = _cast_shadow(ink)
        hit = _spaced_line(ink, bearings.strokes)
        if not hit or not cast.any() or not np.array_equal(cast, marked & ~ink):
            return None
        start, seq = hit
        if (start+left != previous["x"]
                or "".join(ch for ch, _, _ in seq) != texts[index]):
            return None
        edge = start + max(dx+span for _, dx, span in seq)
        if edge > row.shape[1] or marked[:, :start].any() or marked[:, edge:].any():
            return None
        cuts.append(edge)
        lines.append(([("　", 0, 12)] if index else [])
                     + [(ch, start+dx-(x-left), width) for ch, dx, width in seq])
        full_ink[section], full_cast[section] = ink, cast
    end = max(cuts)
    origin = x-left
    pixels = a[y:y+32, x:left+end]
    shadow = full_cast[:, origin:end]
    region = _sample_styles((x, y, left+end, 2, lines, full_ink[:, origin:end],
                             base.copy(), shade, None), a, palette, ())
    bounds = [x, y, rail, y+32]
    region.update(kind="fixed", dialogue=True, limits=bounds,
                  placement={"bounds": bounds.copy(), "align": "left"},
                  source_shadow=_pack_mask(shadow),
                  source_shadow_colors=_pack_pixels(pixels[shadow]))
    if len(region["styles"]) == 1:
        region["source_default_style"] = next(iter(region["styles"]))
    return region


def _native_color_list_gap(a, palette, bearings, regions, transparency):
    """Fill one missing, color-marked row of a proven flat native list."""
    if not 5 <= len(regions) <= 12:
        return None
    ordered = sorted(regions, key=lambda r: r["y"])
    left = ordered[0]["x"]
    if any(abs(r["x"] - left) > 1 or r["height"] != 16 or r.get("kind") != "fixed"
           or r.get("uncertain") or r.get("frame") for r in ordered):
        return None
    ys = [r["y"] for r in ordered]
    intervals = np.diff(ys)
    pitch = int(np.median(intervals) + .5)
    skipped = np.flatnonzero(np.abs(intervals - pitch) > 1)
    if (not 17 <= pitch <= 30 or len(skipped) != 1
            or abs(int(intervals[skipped[0]]) - 2 * pitch) > 1):
        return None
    before, after = ys[skipped[0]], ys[skipped[0]+1]
    rails = a[before + 16:after, np.r_[:8, -8:0]]
    if rails.size == 0 or not np.all(rails == rails[0, 0]):
        return None
    fill = int(rails[0, 0])
    if transparency is not None and transparency != fill:
        return None
    for r in ordered:
        y = r["y"]
        if not (0 <= y <= len(a) - 16 and r.get("shadow") in (None, fill)
                and np.all(a[y:y+16, :8] == fill) and np.all(a[y:y+16, -8:] == fill)):
            return None
    choices = {}
    for y in range(before + pitch - 1, before + pitch + 2):
        if abs(after - y - pitch) > 1 or y + 16 > after:
            continue
        if np.any(a[before+16:y] != fill) or np.any(a[y+16:after] != fill):
            continue
        row = a[y:y + 16]
        ink = row != fill
        colors = np.unique(row[ink])
        if not (2 <= len(colors) <= 4) or ink[0].any() or ink[-1].any():
            continue
        if np.any(np.abs(palette[colors].astype(np.int16) - palette[fill]).max(1) < 64):
            continue
        if not (read := _spaced_line(ink, bearings.strokes)):
            continue
        x, line = read
        end = x + max(offset + width for _, offset, width in line)
        if (abs(x - left) > 4 or not 8 <= x < end <= a.shape[1] - 8
                or sum(has_japanese_letters(ch) for ch, _, _ in line) < 4
                or ink[:, :x].any() or ink[:, end:].any()):
            continue
        bounds = [x, y, end, y+16]
        region = _sample_styles((x, y, end, 1, [line], ink[:, x:end],
                                 np.full((16, 1), fill, np.uint8), None, None), a, palette, ())
        if len(region["styles"]) < 2:
            continue
        region.update(kind="fixed", limits=bounds, preserve_right_margin=True,
                      placement={"bounds": bounds.copy(), "align": "left"})
        choices[(x, y, end, tuple(line))] = region
    return next(iter(choices.values())) if len(choices) == 1 else None


def _compact_adjacent_label_rows(a, palette, bearings, transparency):
    """Separate short native labels from adjacent non-text artwork on witnessed fill."""
    height, width = a.shape
    if not 24 <= height <= 40 or not 48 <= width <= 384:
        return []
    candidates = {}
    for y in range(height // 2 - 9, height // 2 - 4):
        row = a[y:y + 16]
        equal = np.all(row[:, :-1] == row[:, 1:], axis=0)
        for x in range(14, width - 25):
            rail = row[:, x - 1:x]
            if len(np.unique(rail)) < 2 or not np.any(row[:, max(1, x-24):x-2] != rail):
                continue
            for size in (24, 36, 48):
                right = x + size
                if right + 2 >= width or not equal[right] or not np.all(rail == row[:, right:right+1]):
                    continue
                lane = row[:, x:right]
                if transparency is not None and np.any(lane == transparency):
                    continue
                marked = lane != rail
                if not marked.any() or marked[0].any() or marked[-1].any():
                    continue
                variants = {}
                for shade in np.unique(lane[marked]):
                    ink = marked & (lane != shade)
                    shadow = marked & ~ink
                    if not shadow.any() or not ink.any() or ink[:, -1].any():
                        continue
                    if palette[shade].max() >= palette[lane[ink]].min():
                        continue
                    cast = _shift_ink(ink)
                    if not np.array_equal(cast & ~ink, shadow):
                        continue
                    found = _spaced_line(ink, bearings.strokes)
                    if not found or found[0] != 0:
                        continue
                    line = found[1]
                    if (sum(advance for _, _, advance in line) != size
                            or sum(has_japanese_letters(ch) for ch, _, _ in line) < 2):
                        continue
                    key = (int(shade), tuple(line))
                    variants[key] = (ink, shadow)
                if len(variants) == 1:
                    (shade, line), (ink, shadow) = next(iter(variants.items()))
                    limits = [x, y, right, y+16]
                    base = np.broadcast_to(rail, lane.shape).copy()
                    region = _sample_styles((x, y, right, 1, [line], ink, base, shade, "anchored"),
                                             a, palette, ())
                    region.update(kind="fixed", limits=limits, preserve_right_margin=True,
                                  placement={"bounds": limits.copy(), "align": "center"},
                                  source_shadow=_pack_mask(shadow))
                    candidates[(x, y, right)] = region
    results = []
    for key, region in sorted(candidates.items()):
        x, y, right = key
        if not any(k != key and x < k[2] and k[0] < right and abs(y-k[1]) < 16 for k in candidates):
            results.append(region)
    return results


def _finish_colored_edge_strip(a, palette, tables, bearings, regions):
    """Extend an exact right-hand read over a single complete colored strip."""
    h, w = a.shape
    if not (12 <= h <= 15 and w <= 320 and 1 <= len(regions) <= 2):
        return None
    ordered = sorted(regions, key=lambda q: q["x"])
    x = ordered[-1]["x"]
    if ordered[0]["x"] <= 0 or x+ordered[-1]["width"] != w:
        return None
    if any(q["x"]+q["width"] != r["x"] for q,r in zip(ordered, ordered[1:])):
        return None
    back = a[0,0]
    if (a[[0,-1]] != back).any() or np.count_nonzero(a == back) * 2 <= a.size:
        return None
    ink = a != back
    for old in ordered:
        clip = old.get("clip_top", 0)
        ll, width = old["x"], old["width"]
        if (not old.get("ink") or not 0 <= clip <= 16-h or old["y"] != 0 or old["height"] != h
                or old.get("kind") != "fixed" or old.get("shadow") is not None
                or old.get("spills") or old.get("frame")):
            return None
        raw = _unpack_pixels(old["ink"])
        known = np.unpackbits(raw, count=16*width).reshape(16,width)[clip:clip+h]
        if not np.array_equal(known, ink[:,ll:ll+width]):
            return None
    cols = np.flatnonzero(ink.any(0))
    if len(cols) < 24 or np.diff(cols).max() > 11:
        return None
    values, counts = np.unique(a[ink], return_counts=True)
    if len(values) < 4:
        return None
    body = values[counts.argmax()]
    accent = ink & (a != body)
    if not accent[:, :x].any() or accent[:, x:].any():
        return None
    shades = [np.unique(a[y][mask]) for y, mask in enumerate(accent) if mask.any()]
    if any(len(c) != 1 for c in shades):
        return None
    light = palette[np.array([c[0] for c in shades])].astype(np.int16).sum(axis=1)
    if not (np.all(np.diff(light) >= 0) or np.all(np.diff(light) <= 0)):
        return None
    choices = [q for y in range(17-h) if (q := _spaced_line(
        np.pad(ink, ((y,16-h-y),(0,0))), bearings.strokes))]
    if len(choices) != 1:
        return None
    left, line = choices[0]
    if left != 0 or sum(size for _,_,size in line) != w:
        return None
    starts = {pen for _,pen,_ in line}
    if sum(pen < ordered[0]["x"] for _,pen,_ in line) < 4:
        return None
    for old in ordered:
        ll, rr = old["x"], old["x"] + old["width"]
        if ll not in starts or rr != w and rr not in starts:
            return None
        prior = COLOR.sub("", old["text"])
        if "".join(ch for ch,pen,_ in line if ll <= pen < rr) != prior:
            return None
    styles = []
    for _,pen,width in line:
        own = ink[:,pen:pen+width]
        color = accent[:,pen:pen+width]
        if color.any() and not np.array_equal(color, own):
            return None
        styles.append(color.any())
    slots = np.flatnonzero(styles)
    if not slots.size or slots[0] == 0 or slots[-1] == len(line)-1 or np.diff(slots).max(initial=0) > 1:
        return None
    row = _small_bitmap_region(a, palette, tables, _sample_styles,
                               0, 0, w, h, ink, back, line, None, 12,
                               [0,0,w,h], "left")
    row.pop("font_size")
    return row


def _complete_shadowless_color_strip(a, palette, tables, profiles, bearings, regions):
    """Join color fragments only if every remaining stroke is an exact glyph."""
    if not 12 <= len(a) <= 17 or len(regions) < 2:
        return None
    ordered = sorted(regions, key=lambda p: p["x"])
    first, last = ordered[0], ordered[-1]
    x, y, h, clip = first["x"], first["y"], first["height"], first.get("clip_top", 0)
    if (x < 4 or not 12 <= h <= 16 or y+h > len(a) or clip+h > 16
            or any(p["y"] != y or p["height"] != h or p.get("clip_top", 0) != clip
                   or p.get("kind") != "fixed" or p.get("shadow") is not None
                   or p.get("spills") or len(p["advances"]) != 1
                   or not all(advance == 12 for advance in p["advances"][0]) for p in ordered)):
        return None
    if any(p["x"]+p["width"] != q["x"] for p, q in zip(ordered, ordered[1:])):
        return None
    view = a[y:y+h]
    bg = view[0,x-1]
    if not np.all(view[:,x-4:x] == bg):
        return None
    width = last["x"]+last["width"]-x
    if width % 12 or np.unique(view[:,x:x+width]).size < 3:
        return None
    marks = view[:,x:] != bg
    columns = np.flatnonzero(marks.any(0))
    jumps = np.flatnonzero(np.diff(columns) > 8)
    end = int(columns[jumps[0]]+1 if len(jumps) else columns[-1]+1)
    if end < width+12 or end+4 > marks.shape[1] or marks[:,end:end+4].any():
        return None
    grid = 12*((end+11)//12)
    ink = np.pad(marks[:,:end], ((clip,16-clip-h),(0,grid-end)))
    prefix = "".join(COLOR.sub("", p["text"]) for p in ordered)
    for cut in range(grid, width, -12):
        trailing = np.flatnonzero(ink[:,cut:].any(0))
        punctuation = []
        edge = cut
        if len(trailing):
            # A compact punctuation run can be narrower than one native cell.
            splits = np.split(trailing,np.flatnonzero(np.diff(trailing)>1)+1)
            starts = [int(group[0]) for group in splits]
            if (len(starts) < 2 or starts[0] > 3 or not 3 <= starts[1]-starts[0] <= 6
                    or not np.all(np.diff(starts) == starts[1]-starts[0])):
                continue
            pitch = starts[1]-starts[0]
            kinds = []
            for group in splits:
                left, right = int(group[0]),int(group[-1]+1)
                shape = np.packbits(ink[:,cut+left:cut+right].T,axis=1).tobytes()
                chars = {ch for ch,_,_ in bearings.strokes.get(shape,())}
                if len(chars) != 1 or right-left >= pitch:
                    break
                kinds.extend(chars)
            if len(kinds) != len(splits) or len(set(kinds)) != 1 or kinds[0] not in "!?！？":
                continue
            edge = cut+len(splits)*pitch
            if edge < end or edge+4 > marks.shape[1] or marks[:,end:edge+4].any():
                continue
            punctuation = [(ch,cut+index*pitch,pitch) for index,ch in enumerate(kinds)]
        elif edge+4 > marks.shape[1] or marks[:,end:edge+4].any():
            continue
        matches = {}
        for profile in (*profiles,bearings.mixed):
            chars = bearings.decode_cells(ink[:,:cut],profile)
            if chars and all(advance == 12 for _,_,advance in chars):
                text = "".join(c for c,_,_ in chars)
                matches[text] = chars
        if len(matches) != 1:
            continue
        text, glyphs = next(iter(matches.items()))
        if not text.startswith(prefix) or not has_japanese_letters(text[len(prefix):]):
            continue
        source = np.pad(view[:,x:x+edge],((clip,16-clip-h),(0,0)),constant_values=bg)
        owned = source != bg
        base = np.full((16,1),bg,np.uint8)
        region = _sample_styles((0,0,edge,1,[glyphs+punctuation],owned,base,None,None),source,palette,tables)
        bounds = [x,y,x+edge,y+h]
        region.update(x=x,y=y,height=h,clip_top=clip,kind="fixed",
                      placement={"align":"left","bounds":bounds.copy()},limits=bounds)
        return region
    return None


def _split_witnessed_numeric_columns(image, tables, regions):
    """Split a full-width label/value row even if the label fills its cell."""
    if len(regions) < 7:
        return regions
    shape = re.compile(r"^([^\w\s]{1,5})([0-9\uff10-\uff19]{1,5})(\w{2,10})$")
    def literal(row):
        return "".join(_plain_lines(_styled_lines(row["text"])))
    lines = defaultdict(list)
    for row in regions:
        if (row.get("kind") == "fixed" and not row.get("frame")
                and 12 <= row["height"] <= 16 and row.get("shadow") is not None
                and len(row.get("advances", ())) == 1):
            lines[row["y"]-row.get("clip_top",0)].append(row)
    proposals = []
    for top, rows in lines.items():
        if len(rows) != 1:
            continue
        row = rows[0]
        x = row["x"]
        values = []
        for d in (16,32,48):
            pair = sorted(lines.get(top-d, ()),key=lambda r:r["x"])
            if len(pair) != 2 or pair[0]["x"] != x or pair[0]["width"] + x >= pair[1]["x"]:
                break
            left,right = pair
            if not all(r.get("shadow")==row["shadow"] for r in pair):
                break
            if not (pattern:=shape.fullmatch(literal(right))) or not has_japanese_letters(pattern[3]):
                break
            values.append((right["x"],pattern[1],pattern[3]))
        if len(values) != 3 or len(set(values))!=1:
            continue
        column,prefix,unit = values[0]
        cut = column-x
        widths = row["advances"][0]
        stops = np.cumsum(widths).tolist()
        if cut not in stops[:-1] or row.get("spills") or row.get("source_baselines"):
            continue
        point = stops.index(cut)+1
        text=literal(row)
        if len(text)!=len(widths):
            continue
        if not (pattern:=shape.fullmatch(text[point:])) or (pattern[1],pattern[3])!=(prefix,unit):
            continue
        proposals.append((row,top,cut,text,point))
    if not proposals or image.mode!="P":
        return regions
    a=np.asarray(image)
    palette=_palette(image)
    out=regions.copy()
    for row,top,cut,text,point in proposals:
        x,w,y,h=row["x"],row["width"],row["y"],row["height"]
        if top < 0 or top+16 > a.shape[0] or x+w > a.shape[1]:
            continue
        raw=a[top:top+16,x:x+w]
        def read(name):
            return _unpack_pixels(row[name])
        ink=np.unpackbits(read("ink"))[:16*w].reshape(16,w).astype(bool)
        backing=np.broadcast_to(read("background").reshape(16,-1),raw.shape)
        cast = _cast_shadow(ink)
        if ((cast[1:,cut] & ink[:-1,cut-1]).any()
                or not np.array_equal((raw!=backing)&~ink,cast)
                or not (raw[cast]==row["shadow"]).all()):
            continue
        bounds=placement_limits(row)
        splits=[]
        for l,r,chars,widths in (
            (0,cut,text[:point],row["advances"][0][:point]),
            (cut,w,text[point:],row["advances"][0][point:])):
            offsets=[0,*np.cumsum(widths).tolist()[:-1]]
            box=[x+l,y,x+r if l==0 else bounds[2],y+h]
            selected=_sample_styles((x+l,top,x+r,1,[list(zip(chars,offsets,widths))],
                                      ink[:,l:r],backing[:,l:r],row["shadow"],"anchored"),
                                    a,palette,tables)
            selected.update(y=y,height=h,kind="fixed",limits=box,placement={"align":"left","bounds":box.copy()})
            if "clip_top" in row:
                selected["clip_top"]=row["clip_top"]
            splits.append(selected)
        out = [v for v in out if v is not row] + splits
    return out


def _split_witnessed_choice_columns(a, palette, tables, bearings, regions):
    """Keep two fields independently editable when the adjacent row proves both columns."""
    h,w=a.shape
    if not (64<=h<=160 and 96<=w<=320 and 3<=len(regions)<=10):
        return regions
    def eligible(r):
        return (r.get("kind")=="fixed" and r["height"]==16 and not r.get("clip_top")
                and not r.get("frame") and r.get("shadow") is not None and r.get("limits")
                and len(r.get("advances",()))==1)
    def plain(text):
        return "".join(COLOR.sub("",text).split()).replace("\uff0e",".")
    def layer(y,l,r,shade):
        band=a[y:y+16,l:r]
        bg=band[:,:1]
        if not ((band[:,:3]==bg).all() and (band[:,-3:]==bg).all()):
            return
        ink=(band!=bg)&(band!=shade)
        cast = _cast_shadow(ink)
        if (not np.array_equal(band==shade,cast) or np.any(band[cast]==np.broadcast_to(bg,band.shape)[cast])
                or not ink.any() or palette[band[ink]].min()<75):
            return
        return ink,cast,bg
    for row in regions:
        if not eligible(row) or row.get("uncertain") or row["y"]<16 or row["width"]<108:
            continue
        y=row["y"]
        l,_,r,_=row["limits"]
        if not 2<=l<=8 or not 2<=w-r<=8 or y+16>h:
            continue
        peers=sorted((v for v in regions if eligible(v) and v["y"]==y-16
                      and v["shadow"]==row["shadow"]), key=lambda v:v["x"])
        if len(peers)!=2:
            continue
        a0,b0=(v["x"] for v in peers)
        if (abs(a0-row["x"])>1 or b0-(a0+peers[0]["width"])<16
                or not a0+42<=b0<=r-30 or row["x"]+row["width"]<=b0+25):
            continue
        found=layer(y,l,r,row["shadow"])
        above=layer(y-16,l,r,row["shadow"])
        if found is None or above is None:
            continue
        ink,cast,bg=found
        used=(ink|cast).any(0)
        c=b0-l
        if not 4<=c<=len(used)-8 or used[c-3:c].any() or not used[c:c+4].any():
            continue
        ls=np.flatnonzero(used[:c])
        if not ls.size:
            continue
        cut=(int(ls[-1])+1+c)//2
        if c-cut<3 or cut-int(ls[-1])<3:
            continue
        left_start=max(0,a0-l-1)
        right_start=c-1
        above_used=(above[0]|above[1]).any(0)
        if any(v[:left_start].any() or v[cut:right_start].any() for v in (used,above_used)):
            continue
        results=[]
        for (q0,q1),peer in zip(((left_start,cut),(right_start,r-l)),peers):
            votes=[]
            for pixels in (above[0],ink):
                vote=_spaced_line(pixels[:,q0:q1],bearings.strokes,compact=True)
                if vote is None:
                    break
                start,letters=vote
                name="".join(ch for ch,_,_ in letters)
                if abs(l+q0+start-peer["x"])>1 or sum(has_japanese_letters(ch) for ch in name)<2:
                    break
                votes.append((start,letters,name))
            if len(votes)!=2 or plain(peer["text"])!=plain(votes[0][2]):
                break
            start,line,name=votes[1]
            p=q0+start
            owned=np.flatnonzero(used[q0:q1])
            if int(owned[0])<start:
                break
            end=q0+max(int(owned[-1])+1,start+line[-1][1]+line[-1][2])
            if end>q1:
                break
            bounds=[l+p,y,l+q1,y+16]
            v=_small_bitmap_region(a,palette,tables,_sample_styles,l+p,y,end-p,16,
                     ink[:,p:end],bg,line,row["shadow"],12,bounds,"left",cast[:,p:end])
            v.pop("font_size",None)
            results.append((v,name))
        if len(results)==2 and plain(row["text"])==plain("".join(t for _,t in results)):
            return [v for v in regions if v is not row]+[v for v,_ in results]
    return regions


def _split_bracketed_stock_table(a, palette, tables, bearings, prior):
    """Leave repeated bracket rails out of paired text fields on a proved flat panel."""
    h, w = a.shape
    if not (len(prior) >= 8 and 120 <= w <= 640 and 96 <= h <= 768):
        return prior
    counts = np.bincount(a.ravel())
    paper = int(counts.argmax())
    if counts[paper] < .75*a.size:
        return prior
    ys = Counter(q["y"] for q in prior if q.get("kind") == "fixed"
                 and q["height"] == 16 and not q.get("clip_top") and q.get("shadow") is not None)
    starts = sorted(y for y,n in ys.items() if n >= 2 and y+16 <= h)
    runs = []
    for y in starts:
        if not runs or y-runs[-1][-1] != 16:
            runs.append([])
        runs[-1].append(y)

    def cast(ink):
        s = _cast_shadow(ink)
        return s

    additions, replaced = [], set()
    for run in runs:
        if len(run) < 4:
            continue
        anchors = [q for q in prior if q["y"] in run]
        colors = {q.get("shadow") for q in anchors}
        if len(colors) != 1:
            continue
        shade, = colors
        if shade in (None, paper):
            continue
        reads = []
        for y in run:
            slab = a[y:y+16]
            shadow = slab == shade
            ink = (slab != paper) & ~shadow
            if not np.array_equal(cast(ink), shadow):
                break
            match = _spaced_line(ink, bearings.strokes)
            if not match:
                break
            off, cells = match
            opens = [(x+off,d) for c,x,d in cells if c in "[［"]
            closes = [(x+off,d) for c,x,d in cells if c in "]］"]
            if len(opens) != 1 or len(closes) != 1:
                break
            limits = []
            rails = []
            for left,width in (*opens, *closes):
                marked = np.flatnonzero(ink[:,left:left+width].any(0))
                if not len(marked):
                    break
                x0,x1 = left+int(marked[0]), left+int(marked[-1])+2
                if not (2 <= x1-x0 <= 8 and x1 < w and not ink[:,x1-1].any()):
                    break
                limits.append((x0,x1))
                rails.append(slab[:,x0:x1].tobytes())
            if len(limits) != 2 or not 45 <= limits[1][0]-limits[0][1] <= 280:
                break
            reads.append((y, slab, ink, shadow, tuple(limits), tuple(rails)))
        if len(reads) != len(run) or len({(q[4],q[5]) for q in reads}) != 1:
            continue
        batch = []
        for y,slab,ink,shadow,limits,_ in reads:
            for x0,right in ((0,limits[0][0]), (limits[0][1],limits[1][0])):
                mask = ink[:,x0:right]
                sh = shadow[:,x0:right]
                hit = _spaced_line(mask,bearings.strokes)
                if (not hit or not np.array_equal(cast(mask),sh)
                        or not has_japanese_letters("".join(c for c,_,_ in hit[1]))):
                    break
                start, line = hit
                used = np.flatnonzero((mask|sh).any(0))
                end = max(start+line[-1][1]+line[-1][2], int(used[-1])+1)
                if start < 0 or start > used[0] or end > right-x0:
                    break
                field = mask[:,start:end]
                start += x0
                q = _sample_styles((start,y,x0+end,1,[line],field,np.full(field.shape,paper,a.dtype),
                                    shade,"spaced"),a,palette,tables)
                bounds = [start,y,right,y+16]
                q.update(kind="fixed",limits=bounds,placement={"align":"left","bounds":bounds.copy()})
                batch.append(q)
        if len(batch) == 2*len(run):
            additions.extend(batch)
            replaced.update(id(q) for q in anchors)
    return [q for q in prior if id(q) not in replaced]+additions
