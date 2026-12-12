"""Join strokes and physical rows without consuming neighbouring fields."""

import re
import unicodedata
import zlib
from collections import Counter, defaultdict

import numpy as np

from core.engines import picture_scan_native as native_scan
from core.engines.rm_picture_paragraphs import ParagraphGroups
from core.engines.rm_small_text import _region as _small_bitmap_region
from core.utils.text_processing import has_japanese_letters

from .bitmap import (
    COLOR,
    _cast_shadow,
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
from .layout import default_placement


def _bridge_two_ink_fragments(a, left, right, matches, bearings, palette, occupied):
    # A compact field can have differently coloured strokes in the same glyph.
    # Keep this recovery inside a framed-looking table cell and demand an exact
    # match over the corridor; an unknown glyph is not permission to erase it.
    r, s = left[0], right[0]
    x, y, edge = r[:3]
    y -= left[4]
    start, stop = s[0], s[2]
    t, b = min(left[2], right[2]), max(left[3], right[3])
    bg, shadow = r[6][8,0], r[7]
    if (palette is None or not 3 <= start-edge <= 24 or len(r[4][0]) < 4 or len(s[4][0]) < 2
            or y != s[1]-right[4] or not (0 <= y and y+16 <= len(a))
            or shadow is None or s[7] != shadow or s[6][8,0] != bg
            or not y <= t < b <= y+16 or b-t < 11):
        return
    left_text="".join(ch for ch,_,_ in r[4][0])
    right_text="".join(ch for ch,_,_ in s[4][0])
    material = (len(re.findall(r"×[0-9]+[、､，,]",left_text))>=2
                and bool(re.fullmatch(r"[ぁ-ヺ一-鿿][^、､，,×]*×[0-9]+[、､，,]?",right_text)))
    neighbors = [m for m in matches if m is not left and m is not right]
    label = any(m[0][2]+4 <= x and t <= m[2] <= t+8 and m[3] >= b-2 for m in neighbors)
    following = any(abs(m[0][0]-x)<=(2 if material else 1) and b <= m[2] <= b+3 and m[0][2]-x>=32
                    and (m[0][6][8,0]==bg or (material and m[0][6].shape[1]>=20
                         and np.count_nonzero(m[0][6][8,4:20]==bg)>=14))
                    for m in neighbors)
    if not (label and following) or any(
        l < stop and x < rr and t < bb and tt < b for l,tt,rr,bb in occupied
    ) or any(m[0][0] < stop and x < m[0][2] and t < m[3] and m[2] < b for m in neighbors):
        return
    rgb = palette[:,:3].astype(int)
    left_ink = np.unique(left[1][r[1]:r[1]+16,x:edge][r[5]])
    right_ink = np.unique(right[1][s[1]:s[1]+16,start:stop][s[5]])
    if len(right_ink) != 1 or right_ink[0] not in left_ink or len(left_ink) > 2:
        return
    fg = right_ink[0]
    tile = a[y:y+16,x:stop]
    corridor = tile[:,edge-x:start-x]
    visible = np.s_[t-y:b-y]
    odd = np.unique(corridor[visible])
    alt = [v for v in odd if v not in (bg,fg,shadow)
           and max(abs(rgb[v]-rgb[fg])) <= 32 and np.all(rgb[v] >= rgb[fg]-6)]
    if ((len(alt)!=1 and not (material and not alt))
            or any(v not in (fg,*alt) for v in left_ink)):
        return
    colors=(fg,*alt)
    cross = np.isin(corridor,colors)
    cross[:t-y] = cross[b-y:] = False
    cols = np.flatnonzero(cross.any(0))
    if not len(cols):
        return
    bits = np.packbits(cross[:,cols[0]:cols[-1]+1].T).tobytes()
    single = bearings.bridge_strokes.get(bits, ())
    ghost = None
    if len({ch for ch,_,_ in single})==1:
        ch, bearing, adv = min(single)
        fill = [(ch,int(cols[0])-bearing,adv)]
    elif material and not alt:
        # A missing extreme foreground dot can still have its own cast.
        # Test exact stock glyphs with that one virtual dot. The raw dot
        # is not repainted and all physically visible pixels still agree.
        if not 5<=cross.shape[1]<=12 or not 9<=np.count_nonzero(cross)<=30:
            return
        recovered=set()
        for px in (0,cross.shape[1]-2):
            if cross[:,px].any() or px==cols[0] or abs(px-cols[0])>1:
                continue
            for py in range(max(t-y,3),min(b-y-1,12)):
                if (corridor[py,px]!=bg or corridor[py+1,px+1]!=shadow
                        or not cross[py,px+1] or cross[py+1,px+1]
                        or np.any(cross[max(0,py-1):py+1,max(0,px-1):px+1])):
                    continue
                virtual=cross.copy()
                virtual[py,px]=True
                vc=np.flatnonzero(virtual.any(0))
                key=np.packbits(virtual[:,vc[0]:vc[-1]+1].T).tobytes()
                for c,left,adv in bearings.bridge_strokes.get(key,()):
                    if left==vc[0] and adv>=vc[-1]+1:
                        recovered.add((c,0,py,px))
        if len(recovered)!=1:
            return
        c,start_pos,py,px = recovered.pop()
        if not re.fullmatch(r"[ぁ-ヺ一-鿿]",c):
            return
        ghost = (py+1,edge-x+px+1)
        fill = [(c,start_pos,cross.shape[1])]
    else:
        recovered = _spaced_line(cross,bearings.bridge_strokes,compact=True)
        if not recovered:
            return
        _, fill = recovered
        if not 1 <= len(fill) <= 2:
            return
    if fill[0][1] < 0 or fill[-1][1] >= start-edge:
        return
    mask = np.concatenate((r[5],cross,s[5]),axis=1)
    paint=np.isin(tile,colors)
    if not np.array_equal(mask[visible],paint[visible]):
        return
    # Shadows immediately touch the glyph mask. Preserve horizontal border
    # rows (not text) as the original uniform background color.
    cast = np.zeros_like(mask)
    for dy in (0,1,2):
        for dx in (0,1,2):
            cast[dy:,dx:] |= mask[:len(mask)-dy,:mask.shape[1]-dx]
    if ghost is not None:
        cast[ghost]=True
    bg_rows=np.full((16,1),bg,dtype=a.dtype)
    inner=visible.start
    outer=visible.stop
    if np.all(tile[inner]==tile[inner,0]) and not mask[inner].any():
        bg_rows[inner,0]=tile[inner,0]
    if np.all(tile[outer-1]==tile[outer-1,0]) and not mask[outer-1].any():
        bg_rows[outer-1,0]=tile[outer-1,0]
    remaining=(tile!=bg_rows) & ~mask & ~((tile==shadow)&cast)
    if remaining[visible].any():
        return
    mask[:inner] = mask[outer:] = False
    end = stop-x
    points = ([(ch,p) for ch,p,_ in r[4][0]]
              +[(ch,edge-x+p) for ch,p,_ in fill]
              +[(ch,start-x+p) for ch,p,_ in s[4][0]])
    line=[(ch,p,z-p) for (ch,p),(_,z) in zip(points,points[1:]+[("",end)])]
    if not all(w>0 for _,_,w in line):
        return
    bounds=[x,t,stop,b]
    return ((x,y,stop,1,[line],mask,bg_rows,shadow,"anchored"),a,t,b,0,
            {"align":"left","bounds":bounds,"_quantity_bridge": ghost is not None},bounds.copy(),True)


def _bridge_author_item_glyph(a,left,right,matches,bearings,occupied):
    # A one-glyph break can be corroborated by the author's database, but
    # only inside a material-shaped field whose actual pixels are accounted for.
    r,s=left[0],right[0]
    x,phase,edge=r[:3]
    top=phase-left[4]
    start,stop=s[0],s[2]
    t,b=min(left[2],right[2]),max(left[3],right[3])
    if (not 7<=start-edge<=18 or not 25<=t<b<=len(a)-2 or not 40<=len(a)<=104
            or top<0 or top+16>len(a) or t<top or b>top+16 or s[1]-right[4]!=top
            or r[-1]!="anchored" or s[-1]!="anchored"
            or r[7] is None or s[7]!=r[7] or not getattr(bearings,"item_db",None)):
        return
    opening="".join(c for c,_,_ in r[4][0])
    ending="".join(c for c,_,_ in s[4][0])
    prior=re.fullmatch(r"([ぁ-ヺ一-鿿ー]{3,18})",opening)
    trailing=re.fullmatch(r"[、､，,]([ぁ-ヺ一-鿿ー]{3,18})×[0-9]{1,3}",ending)
    prev_qty=re.fullmatch(r"([ぁ-ヺ一-鿿ー]{3,18})×[0-9]{1,3}[、､，,]",opening)
    rest_qty=re.fullmatch(r"[.:：]([ぁ-ヺ一-鿿ー]{2,12})×[0-9]{1,3}[、､，,]",ending)
    replacing=bool(prev_qty and rest_qty and s[4][0][0][2]<=3)
    if not (prior and trailing or replacing):
        return
    others=[q for q in matches if q is not left and q is not right]
    following=[q for q in others if abs(q[0][0]-x)<=2 and q[2]==b-1 and q[3]>b+8]
    if replacing and len(following)==1:
        row=following[0][0]
        yy=b-1-(row[1]-following[0][4])
        if (0<=yy<16 and b-top<=16
                and not r[5][b-1-top].any() and not s[5][b-1-top].any()):
            expected=np.zeros(stop-x,bool)
            start_row=max(x,row[0])
            end_row=min(stop,row[2])
            if start_row<end_row:
                expected[start_row-x:end_row-x]=row[5][yy,start_row-row[0]:end_row-row[0]]
            if np.array_equal(a[b-1,x:stop]!=r[6][8,0],expected):
                b-=1
    if replacing and max(left[2],right[2])-t<=2:
        nt=max(left[2],right[2])
        # Neither recognized fragment owns these two possible top bevel rows.
        if not r[5][t-top:nt-top].any() and not s[5][t-top:nt-top].any():
            t=nt
    if not any(q[0][2]+4<x and q[2]<b and q[3]>t and q[5] and q[5]["align"]=="center" for q in others):
        return
    if not any(abs(q[0][0]-x)<=2 and (12<=abs(q[0][1]-q[4]-top)<=16)
               and q[0][2]-q[0][0]>=48 and (q[2]>=b-1 or q[3]<=t+1)
               for q in others):
        return
    if any(l<stop and x<rr and t<bb and tt<b for l,tt,rr,bb in occupied):
        return
    if any(q[0][0]<stop and x<q[0][2] and t<q[3] and q[2]<b for q in others):
        return
    names=bearings.picture_item_names
    if replacing:
        if prev_qty[1] not in names:
            return
        endings=rest_qty[1]
        choices={n[0] for n in names if len(n)==len(endings)+1 and n.endswith(endings)}
        removed=s[4][0][0][2]
    else:
        if trailing[1] not in names:
            return
        beginnings=prior[1]
        choices={n[-1] for n in names if len(n)==len(beginnings)+1 and n.startswith(beginnings)}
        removed=0
    if not choices or len(choices)>12:
        return
    start+=removed
    bg,shade=r[6][8,0],r[7]
    fg=np.unique(left[1][r[1]:r[1]+16,x:edge][r[5]])
    if len(fg)!=1 or bg in (fg[0],shade):
        return
    fg=fg[0]
    tile=a[top:top+16,x:stop]
    raw=tile[:,edge-x:start-x]
    actual=raw==fg
    actual[:t-top]=actual[b-top:]=False
    cols=np.flatnonzero(actual.any(0))
    if (not len(cols) or not 6<=cols[-1]-cols[0]+1<=13
            or not 12<=np.count_nonzero(actual)<=75):
        return
    observed=np.packbits(actual[:,cols[0]:cols[-1]+1].T).tobytes()
    if bearings.bridge_strokes.get(observed):
        return  # Exact recognition has priority over database corroboration.
    best={}
    for packed,alts in bearings.bridge_strokes.items():
        letters=choices.intersection(c for c,_,_ in alts)
        if not letters:
            continue
        width=len(packed)//2
        if not 5<=width<=14:
            continue
        shape=np.unpackbits(np.frombuffer(packed,np.uint8)).reshape(width,16).T.astype(bool)
        for x0 in range(max(0,int(cols[0])-1),min(int(cols[0])+2,actual.shape[1]-width+1)):
            for dy in (-1,0,1):
                if dy and shape[0 if dy<0 else -1].any():
                    continue
                expected=np.zeros_like(actual)
                expected[:,x0:x0+width]=np.roll(shape,dy,axis=0)
                expected[:t-top]=expected[b-top:]=False
                agree=np.count_nonzero(expected&actual)
                difference=int(np.count_nonzero(expected!=actual))
                for c in letters:
                    candidate=(difference,-int(agree),x0)
                    if difference<=6 and agree>=15 and agree>=3*difference:
                        best[c]=min(best.get(c,candidate),candidate)
    if len(best)!=1:
        return
    found,(_,_,slot)=next(iter(best.items()))
    base=np.full((16,1),bg,dtype=a.dtype)
    base[0,0]=tile[0,0] if np.all(tile[0]==tile[0,0]) else bg
    lm=r[5].copy()
    rm=s[5][:,removed:].copy()
    mask=np.concatenate((lm,actual,rm),axis=1)
    visible=np.s_[t-top:b-top]
    if not np.array_equal(tile[visible]==fg,mask[visible]):
        return
    cast=np.zeros_like(mask)
    for dy,dx in ((0,1),(1,0),(1,1),(1,2),(2,1),(2,2)):
        cast[dy:,dx:]|=mask[:16-dy,:mask.shape[1]-dx]
    other=(tile!=base)&~mask&~((tile==shade)&cast)
    if np.any(other[visible]):
        return
    mask[:t-top]=mask[b-top:]=False
    points=[(c,k) for c,k,_ in r[4][0]]
    points.append((found,edge-x+slot))
    points.extend((c,s[0]-x+k) for c,k,_ in s[4][0][bool(removed):])
    line=[(c,k,n-k) for (c,k),(_,n) in zip(points,points[1:]+[("",stop-x)])]
    if not all(w>0 for _,_,w in line):
        return
    xy=[x,t,stop,b]
    return ((x,top,stop,1,[line],mask,base,shade,"anchored"),a,t,b,0,
            {"align":"left","bounds":xy,"_author_item":True},xy.copy(),True)


def _bridge_broken_number(a,left,right,matches,bearings,occupied):
    r,s=left[0],right[0]
    x,top,edge=r[:3]
    stop=s[2]
    y=top-left[4]
    text="".join(c for c,_,_ in r[4][0])
    suffix="".join(c for c,_,_ in s[4][0])
    if (r[-1]!="anchored" or s[-1]!="anchored" or r[7] is None or r[7]!=s[7]
            or not (0<=y<=len(a)-16) or s[1]-right[4]!=y
            or not re.search(r"[+−-][0-9]+[、､，,].+[+−-]\.$",text)
            or not re.match(r"^[0-9][、､，,]",suffix) or len(suffix)<8):
        return
    start=x+r[4][0][-1][1]
    end=s[0]
    bg,shade=r[6][8,0],r[7]
    if (not 5<=end-start<=9 or not start<edge<=end or s[6][8,0]!=bg
            or any(q is not left and q is not right and q[0][0]<stop and x<q[0][2]
                   and q[2]<min(left[3],right[3]) and min(left[2],right[2])<q[3]
                   for q in matches)
            or any(l<stop and x<rr and t<y+16 and y<b for l,t,rr,b in occupied)):
        return
    source=a[y:y+16,x:stop]
    slot=source[:,start-x:end-x]
    base=np.full(source.shape,bg,dtype=a.dtype)
    for q in (r,s):
        leftcol=q[0]-x
        base[:,leftcol:q[2]-x]=q[6]
    rails=[]
    for j in (0,15):
        values,counts=np.unique(source[j],return_counts=True)
        z=int(np.argmax(counts))
        if counts[z]*5>=source.shape[1]*4 and np.all(slot[j]==values[z]) and values[z]!=shade:
            base[j,start-x:end-x]=values[z]
            rails.append(j)
    glyph=(slot!=bg)&(slot!=shade)
    glyph[rails]=False
    cols=np.flatnonzero(glyph.any(0))
    if not len(cols) or np.count_nonzero(glyph)<10:
        return
    key=np.packbits(glyph[:,cols[0]:cols[-1]+1].T).tobytes()
    options={c for c,k,n in bearings.bridge_strokes.get(key,())
             if c in "0123456789" and abs(n-(end-start))<=2}
    if len(options)!=1:
        return
    ink=np.zeros_like(source,dtype=bool)
    ink[:,:start-x]=r[5][:,:start-x]
    ink[:,start-x:end-x]=glyph
    ink[:,end-x:]=s[5]
    cast = _shift_ink(ink)
    base[:,start-x:end-x][glyph]=bg
    base[cast&(source==shade)]=bg
    extra=~ink&~((source==base)|((source==shade)&cast))
    t,b=min(left[2],right[2]),max(left[3],right[3])
    if not y<=t<b<=y+16 or np.any(extra[t-y:b-y]) or ink[:t-y].any() or ink[b-y:].any():
        return
    base[:t-y]=source[:t-y]
    base[b-y:]=source[b-y:]
    line=[*r[4][0][:-1],(next(iter(options)),start-x,end-start), *((c,k+end-x,n) for c,k,n in s[4][0])]
    t,b=min(left[2],right[2]),max(left[3],right[3])
    bounds=[x,t,stop,b]
    return ((x,y,stop,1,[line],ink,base,shade,"anchored"),
            a,t,b,0,{"align":"left","bounds":bounds},bounds.copy(),True)


def _bridge_lines(a, matches, bearings, occupied, palette=None):
    # Decode only the space between two independently recognized runs. A
    # shifted baseline or cropped end column in this cell cannot seed a row.
    ordered = sorted(matches, key=lambda m: m[0][0])
    for left in ordered:
        if not any(m is left for m in matches):
            continue
        for right in ordered:
            if not any(m is right for m in matches):
                continue
            r, s = left[0], right[0]
            y = r[1] - left[4]
            dy = s[1] - right[4] - y

            # A short label and a counter can share one exactly empty digit
            # cell. Confirm plain background and the full cast before joining.
            if (dy == 0 and y+16 == len(a) and r[7] is not None and r[7] == s[7]
                    and r[-1] == s[-1] and left[2] == y
                    and 2 <= len(r[4][0]) <= 4 and len(s[4][0]) == 1
                    and r[4][0][-1][2] == s[4][0][0][2] == s[0]-r[2]
                    and 10 <= s[0]-r[2] <= 16
                    and re.fullmatch(r"[一-鿿][ぁ-ゖ]{1,3}", "".join(ch for ch, _, _ in r[4][0]))
                    and s[4][0][0][0] in "回個枚本人日分秒"
                    and not any(q is not left and q is not right and q[3] > y+2
                                and q[0][0] < s[2] and q[0][2] > r[0] for q in matches)
                    and not any(l < s[2] and r[0] < rr and t < y+16 and y < b for l,t,rr,b in occupied)):
                x, end = r[0], s[2]
                gap = s[0]-r[2]
                page = a[y:y+16,x:end]
                bg = r[6][8,0]
                if np.all(r[6] == bg) and np.all(s[6] == bg):
                    ink = np.concatenate((r[5], np.zeros((16,gap),dtype=bool), s[5]),axis=1)
                    cast = _shift_ink(ink)
                    if np.array_equal(page[~ink] != bg, cast[~ink]) and np.all(page[cast & ~ink] == r[7]):
                        bounds = [x,y,end,y+16]
                        line = [*r[4][0], ("　",r[2]-x,gap), (s[4][0][0][0],s[0]-x,gap)]
                        joined = (x,y,end,1,[line],ink,np.full((16,1),bg,a.dtype),r[7],r[-1])
                        recovered = (joined,a,y,y+16,0,{"align":"left","bounds":bounds},bounds.copy(),False)
                        matches[:] = [m for m in matches if m is not left and m is not right]
                        matches.append(recovered)
                        left = recovered
                        continue
            recovered = _bridge_broken_number(a,left,right,matches,bearings,occupied)
            if recovered is None:
                recovered = _bridge_two_ink_fragments(a,left,right,matches,bearings,palette,occupied)
            if recovered is None:
                recovered = _bridge_author_item_glyph(a,left,right,matches,bearings,occupied)
            if recovered is not None:
                matches[:] = [m for m in matches if m is not left and m is not right]
                matches.append(recovered)
                left = recovered
                continue
            if (not 0 <= s[0]-r[2] <= 16 or abs(dy)>1 or r[7] is None
                    or r[7]!=s[7] or y<0 or y+16>len(a) or
                    any(len(v[4][0])<2 for v in (r,s))):
                continue
            x, end = r[0], s[2]
            tile = a[y:y+16,x:end]
            bg = r[6][8,0]
            if s[6][8,0] != bg:
                continue
            color = np.unique(left[1][r[1]:r[1]+16,x:r[2]][r[5]])
            if len(color)!=1 or not np.all(right[1][s[1]:s[1]+16,s[0]:end][s[5]] == color[0]):
                continue
            ink = tile == color[0]
            if not np.array_equal(ink[:,:r[2]-x],r[5]) or not np.array_equal(
                    ink[:,s[0]-x:],np.roll(s[5],dy,axis=0)):
                continue
            joined = [(ch, start) for ch,start,adv in r[4][0]]
            gap = ink[:,r[2]-x:s[0]-x]
            cols = np.flatnonzero(gap.any(0))
            if len(cols):
                bits = np.packbits(gap[:,cols[0]:cols[-1]+1].T).tobytes()
                choices = bearings.bridge_strokes.get(bits, ())
                if not choices:
                    continue
                ch, bearing, _ = min(choices, key=lambda v:(not v[0].isalnum(), v))
                joined.append((ch, r[2]-x+max(0,int(cols[0])-bearing)))
            elif s[0] - r[2] > 2:
                continue
            if not re.search("[ぁ-ゖ]", "".join(ch for ch,_ in joined)) and not len(cols):
                continue
            joined.extend((ch,s[0]-x+start) for ch,start,adv in s[4][0])
            line = [(ch,start,stop-start) for (ch,start),(_,stop)
                    in zip(joined,joined[1:]+[("",end-x)])]
            # Every non-background pixel of the joined rectangle must belong
            # to the verified ink or its shadow, including the intervening cell.
            if not np.isin(tile,[bg,color[0],r[7]]).all():
                continue
            t, b = min(left[2],right[2]), min(y+16,max(left[3],right[3]))
            if np.any((tile!=bg)[:max(0,t-y)]) or np.any((tile!=bg)[b-y:]):
                continue
            bounds = [x,t,end,b]
            new = ((x,y,end,1,[line],ink,np.full((16,1),bg,a.dtype),r[7],"anchored"),
                   a,t,b,0,{"align":"left","bounds":bounds},bounds.copy(),True)
            matches[:] = [m for m in matches if m is not left and m is not right]
            matches.append(new)
            left = new
    _separate_repeated_delimiters(a, bearings, matches, occupied)


def _separate_repeated_delimiters(a, bearings, matches, occupied):
    # Repeated opening delimiters at a shared ink column identify a table
    # field even on rows where its neighbour runs up against it.
    columns = defaultdict(dict)
    for r, image, _, _, margin, *_ in matches:
        for ch, start, adv in r[4][0]:
            if ch in "【［[":
                cols = np.flatnonzero(r[5][:,start:start+adv].any(0))
                if len(cols):
                    columns[r[0]+start+int(cols[0]),ch][r[1]-margin] = r
    for (x, opener), ys in columns.items():
        if len(ys) < 2:
            continue
        closer = {"【":"】","［":"］","[":"]"}[opener]
        for y in sorted({r[1]-margin for r, _, _, _, margin, *_ in matches}):
            if y<0 or y+16>len(a):
                continue
            strip = a[y:y+16,x:]
            for fg in np.unique(strip[:,0]):
                ink = strip == fg
                packed = np.packbits(ink.T,axis=1).tobytes()
                if not any(any(ch==opener for ch,_,_ in bearings.strokes.get(packed[:2*n], ()))
                           for n in range(1,min(16,len(packed)//2)+1)):
                    continue
                active = np.flatnonzero(ink.any(0))
                for last in active[1:]:
                    end = int(last)+1
                    if not any(any(ch==closer for ch,_,_ in bearings.strokes.get(packed[2*max(0,end-n):2*end], ()))
                               for n in range(1,min(16,end)+1)):
                        continue
                    sw = min(len(strip[0]),end+1)
                    mask = ink[:,:sw].copy()
                    if sw>end:
                        mask[:,-1] = False
                    decoded = _spaced_line(mask,bearings.bridge_strokes,compact=True)
                    if not decoded:
                        continue
                    _, line = decoded
                    if (line[0][0]!=opener or line[-1][0]!=closer or
                            not any(ch.isalnum() for ch,_,_ in line[1:-1])):
                        continue
                    old = [m for m in matches if abs(m[0][1]-m[4]-y)<=1 and m[0][0]<x+sw and x<m[0][2]]
                    if (any(l<x+sw and x<r and t<y+16 and y<b for l,t,r,b in occupied)
                            or any(m[0][2]>x+sw+6 for m in old)):
                        continue
                    ref = old[0][0] if old else ys[min(ys,key=lambda yy:abs(yy-y))]
                    bg, shadow = ref[6][8,0],ref[7]
                    if shadow is None or not np.isin(strip[:,:sw],[bg,fg,shadow]).all():
                        continue
                    prefixes = []
                    for m in old:
                        r = m[0]
                        if r[0]>=x or not r[5][:,:x-r[0]].any():
                            continue
                        split = next((k for k,(ch,s,adv) in enumerate(r[4][0])
                                      if ch==opener and abs(r[0]+s-x)<=6),None)
                        if split is None and r[2] > x+2:
                            break
                        part = r[4][0][:split]
                        if not part:
                            continue
                        cut = x-r[0]
                        ch,s,adv = part[-1]
                        part = [*part[:-1],(ch,s,min(adv,cut-s))]
                        if part[-1][2]<=0:
                            break
                        bounds = [r[0],m[2],x,m[3]]
                        pre = (*r[:2],x,1,[part],r[5][:,:cut],r[6][:,:cut],*r[7:])
                        prefixes.append((pre,*m[1:5],{"align":"left","bounds":bounds},bounds.copy(),False))
                    else:
                        matches[:] = [m for m in matches if all(m is not q for q in old)]
                        matches.extend(prefixes)
                        bounds = [x,y,x+sw,y+16]
                        r = (x,y,x+sw,1,[line],mask,np.full((16,1),bg,a.dtype),shadow,"anchored")
                        matches.append((r,a,y,y+16,0,{"align":"left","bounds":bounds},bounds.copy(),False))
                        break


def _cjk_paragraph_runs(a, matches, consumed):
    """Propose prose blocks without treating all neighbouring fields as prose."""
    remaining = [(i, m) for i, m in enumerate(matches) if i not in consumed]
    if len(remaining) < 2:
        return
    # One match per physical row. Keep labelled fields and competing columns
    # as barriers, even if their text also contains CJK characters.
    rows = {}
    for i, m in remaining:
        r, _, top, bottom, margin, placement, limits, _ = m
        y = r[1] - margin
        value = "".join(c for c, _, _ in r[4][0]).strip()
        cjk = sum("\u3400" <= c <= "\u9fff" for c in value)
        eligible = (
            placement and r[-1] != 4 and not re.search("[ぁ-ゖァ-ヺ]", value)
            and cjk >= 2 and cjk * 3 >= len(value)
            and not re.search(r"[:：→←↑↓◆★※【】［］\[\]]", value)
            and not value.startswith(("·", "・", "●", "○", "―", "-"))
        )
        rows.setdefault(y, []).append((i, m, value, cjk, eligible))
    ordered = sorted(rows)
    for y in ordered:
        if len(rows[y]) != 1:
            continue
        i, first, value, cjk, eligible = rows[y][0]
        if i in consumed or not eligible or cjk < 4:
            continue
        r = first[0]
        compact = r[0] <= 4 and a.shape[1] <= 220
        # On an otherwise blank dialogue card a centred lead is evidence,
        # even if the continuation has an intentional offset.
        dialogue = len(remaining) <= 4 and first[5]["align"] == "center"
        if dialogue:
            bg = r[6][8, 0]
            t0, b0 = min(m[2] for _, m in remaining), max(m[3] for _, m in remaining)
            dialogue = (t0 > 0 and b0 < len(a)
                        and np.all(a[t0-1, :] == bg) and np.all(a[b0, :] == bg))
        pitch = next((p for p in (16, 15, 14, 13, 12) if y+p in rows), 0)
        if not pitch:
            continue
        group = [i]
        values = [value]
        cjk_counts = [cjk]
        pos = y
        while compact or dialogue or not values[-1].endswith(("。", "！", "？", "!", "?", "」", "』")):
            pos += pitch
            if pos not in rows or len(rows[pos]) != 1:
                break
            j, following, label, number, good = rows[pos][0]
            if j in consumed or not good:
                break
            if not dialogue and abs(following[0][0] - r[0]) > 2:
                break
            if not dialogue and following[5]["align"] != "left":
                break
            if first[6][2] != following[6][2] and not dialogue:
                break
            group.append(j)
            values.append(label)
            cjk_counts.append(number)
        if len(group) < 2:
            continue
        # Stacked "skill name (explanation)" rows are complete list entries,
        # not wrapped lines, even though their explanations contain commas.
        if any(re.fullmatch(r"[^\s，。！？、；：()（）]{2,14}[（(][^）)]+[）)]", label) for label in values):
            continue
        punctuation = any(re.search("[，。！？、；]", label) for label in values)
        if dialogue or (first[5]["align"] == "left" and (
            (compact and len(group) >= 3 and max(cjk_counts) >= 7 and punctuation)
            or (punctuation and len(values[0]) >= 10)
        )):
            yield group, y, pitch


class _ParagraphRaster:
    """Compare the proposed lines with physical ink, cast and exposed background."""

    def __init__(self, pixels, matches, group, y, pitch, offsets, irregular, protect_tail, right_guard, verified_source_bg):
        self.pixels, self.matches, self.group = pixels, matches, group
        self.baseline, self.pitch, self.offsets = y, pitch, offsets
        self.irregular, self.protect_tail = irregular, protect_tail
        self.right_guard, self.verified_source_bg = right_guard, verified_source_bg
        self.regions = [matches[i][0] for i in group]
        self.left = min(r[0] for r in self.regions)
        self.right = max(r[2] for r in self.regions)

    def compose(self, bearings):
        if bearings is not None and not self.irregular:
            self._complete_first_cell(bearings)
            if len(self.group) >= 3:
                self._extend_inner_rows(bearings)
                if self.protect_tail:
                    self._complete_suffix(bearings)
        if not self._collect_ink():
            return None
        self._project_shadows()
        if not self._sample_background():
            return None
        if not np.array_equal(self.observed, self.claimed):
            if np.any(self.claimed & ~self.observed):
                return None
            self.missing = self.observed & ~self.claimed
            self._preserve_accents()
            if not self._verify_margins():
                return None
            self._protect_rails()
            self._protect_corners()
            self._protect_lower_edge()
            if not self._verify_tail():
                return None
        return self._result()

    def _complete_first_cell(self, bearings):
        a, x, y = self.pixels, self.left, self.baseline
        pitch, group = self.pitch, self.group
        if (len(group) >= 2 and pitch == 16
                and a.shape[1]<=180 and x<=4):
            # A narrow edge fragment can be a clipped piece of a full glyph.
            # Replace it only if the original recognized pixels are an exact
            # strict subset of one complete shape at the same physical slot.
            i=group[0]
            r,raster,t,b,margin,place,limits,tight=self.matches[i]
            left,top,edge,_,(line,),ink,base,shade,font=r
            lpos,span=line[-1][1:]
            win=a.shape[1]-left-lpos
            if (font=="anchored" and tight and shade is not None and len(line)>=6
                    and 0<span<=4 and 7<=win<=12 and edge<a.shape[1]
                    and left==x==self.regions[1][0] and t==y and b==y+16
                    and self.matches[group[1]][2]==b and not any(
                        j!=i and z[2]<b and t<z[3] and z[0][2]>left+lpos
                        for j,z in enumerate(self.matches))):
                colors=np.unique(raster[top:top+16,left:edge][ink])
                if len(colors)==1:
                    bg,fg=base[8,0],colors[0]
                    tail=a[y:b,left+lpos:]
                    mask=tail==fg
                    old=ink[:,lpos:]
                    cols=np.flatnonzero(mask.any(0))
                    if (old.shape[1]<=mask.shape[1] and np.any(old)
                            and np.all(mask[:,:old.shape[1]][old])
                            and np.count_nonzero(old)*2<=np.count_nonzero(mask)
                            and len(cols) and cols[0]<=1 and np.isin(tail,(bg,fg,shade)).all()):
                        key=np.packbits(mask[:,cols[0]:cols[-1]+1].T).tobytes()
                        opts={c for c,off,adv in bearings.bridge_strokes.get(key,())
                              if abs(adv-win)<=1 and abs(off-cols[0])<=1}
                        out=next(iter(opts)) if len(opts)==1 else ""
                        if out and ("ぁ"<=out<="ヺ" or "一"<=out<="鿿"):
                            bg_field=np.broadcast_to(base,(16,edge-left))
                            full_bk=np.concatenate((bg_field[:,:lpos],np.full((16,win),bg,dtype=base.dtype)),axis=1)
                            full_ink=np.concatenate((ink[:,:lpos],mask),axis=1)
                            fixed=(left,y,a.shape[1],1,[[*line[:-1],(out,lpos,win)]],full_ink,full_bk,shade,font)
                            self.matches=self.matches.copy()
                            self.matches[i]=(fixed,a,t,b,0,{**place,"bounds":[x,t,a.shape[1],b]},[x,t,a.shape[1],b],tight)
                            self.regions[0]=fixed
                            self.right=a.shape[1]

    def _extend_inner_rows(self, bearings):
        a, x, y = self.pixels, self.left, self.baseline
        right = self.right
        pitch, group = self.pitch, self.group
        source_matches = self.matches
        # An anchored interior row can end one kana early. Try the sliver
        # inside this paragraph only; never consume an independent region.
        for j in range(1, len(group) - 1):
            i = group[j]
            r, raster, t, b, margin, place, limits, unsure = self.matches[i]
            left, top, edge, _, (line,), ink, base, shade, font = r
            sy = y + j*pitch
            # An indented body can reach the edge on its last line
            # beside an illustration, then return to the page margin.
            portrait_exit=(j>=2 and left-x>=16 and right==a.shape[1]
                           and b==sy+16 and base.shape==(16,edge-left)
                           and self.matches[group[j+1]][2]==b and self.regions[j+1][0]==x
                           and all(abs(q[0]-left)<=2 for q in self.regions[:j]))
            if (font != "anchored" or shade is None
                    or not (portrait_exit or (base.shape==(16,1) and left==x))
                    or not (3 <= right-edge <= 16 and 0 <= sy <= len(a)-16)
                    or top - margin != sy):
                continue
            if any(k not in group and q[0][0] < right and edge < q[0][2]
                   and q[2] < b and t < q[3] for k, q in enumerate(self.matches)):
                continue
            colors = np.unique(raster[top:top+16,left:edge][ink])
            if len(colors) != 1:
                continue
            fg, bg = colors[0], base[8, 0]
            tail = a[sy:sy+16,edge:right]
            if not np.isin(tail, (bg, fg, shade)).all():
                continue
            active = np.flatnonzero((tail != bg).any(0))
            tail_ink = tail == fg
            cols = np.flatnonzero(tail_ink.any(0))
            if (not len(cols) or cols[0]>1
                    or (not portrait_exit and active[-1]>=tail.shape[1]-1)):
                continue
            if portrait_exit and (cols[0]!=0 or np.count_nonzero(tail_ink)<12
                    or not np.all((tail[0]==bg)&(tail[-1]==bg))):
                continue
            bits = np.packbits(tail_ink[:,cols[0]:cols[-1]+1].T).tobytes()
            choices = {ch for ch, _, _ in bearings.bridge_strokes.get(bits, ())}
            if len(choices) != 1:
                continue
            ch = next(iter(choices))
            if not ("ぁ" <= ch <= "ゖ"):
                continue
            size = int(active[-1]) + 1
            if portrait_exit:
                base=np.concatenate((base,np.full((16,size),bg,dtype=base.dtype)),axis=1)
            part = (left, sy, edge+size, 1, [[*line, (ch, edge-left, size)]],
                    np.concatenate((ink, tail_ink[:, :size]), axis=1), base, shade, font)
            if self.matches is source_matches:
                self.matches = self.matches.copy()
            self.regions[j] = part
            self.matches[i] = (part, a, t, b, 0, place, limits, unsure)

    def _complete_suffix(self, bearings):
        a, y = self.pixels, self.baseline
        right = self.right
        group = self.group
        i=group[-1]
        r,raster,t,b,margin,place,limits,unsure=self.matches[i]
        l,top,edge,_,(line,),ink,base,shade,font=r
        sy=y+self.offsets[-1]
        # A tight final line cannot establish its own right margin, but the
        # neighboring rows can. Recover only a completely decoded short suffix.
        if (font=="anchored" and shade is not None and base.shape==(16,1)
                and 4<=right-edge<=4*max(adv for _,_,adv in line)
                and 0<=sy<=len(a)-16 and b==sy+16
                and not any(k not in group and q[0][0]<right and edge<q[0][2]
                            and q[2]<b and t<q[3] for k,q in enumerate(self.matches))):
            colors=np.unique(a[sy:sy+16,l:edge][ink])
            suffix=a[sy:sy+16,edge:right]
            bg=base[8,0]
            if len(colors)==1 and np.isin(suffix,(bg,colors[0],shade)).all():
                mask=suffix==colors[0]
                found = []
                # A one-pixel overhang may touch an otherwise exact
                # final kana. Resolve only one matched kana plus an
                # exact stop, treating its width variants as aliases.
                edge_rows=np.flatnonzero(mask[:,0])
                cuts=np.flatnonzero(mask[:,1:].any(0))+1
                spans=np.split(cuts,np.flatnonzero(np.diff(cuts)>1)+1) if len(cuts) else []
                if (len(edge_rows)==1 and len(spans)==2 and spans[0][0]==1
                        and mask[edge_rows[0],1:3].all()
                        and 7<=len(spans[0])<=12 and 2<=len(spans[1])<=8
                        and 1<=spans[1][0]-spans[0][-1]-1<=2):
                    defs=[bearings.strokes.get(np.packbits(mask[:,pos].T).tobytes(),()) for pos in spans]
                    kana={ch for ch,_,_ in defs[0]}
                    ends={"。" if ch=="｡" else ch for ch,_,_ in defs[1]}
                    if len(kana)==len(ends)==1:
                        ch,stop=next(iter(kana)),next(iter(ends))
                        if "ぁ"<=ch<="ゖ" and stop in "。！？":
                            at=int(spans[1][0])
                            found=[(ch,0,at),(stop,at,int(spans[1][-1])+1-at)]
                if found:
                    if (1<=len(found)<=3 and 0<=found[0][1]<=3 and
                            all(ch.strip() and not ch.isascii() for ch,_,_ in found)):
                        active=np.flatnonzero((suffix!=bg).any(0))
                        end=max(int(active[-1])+1, max(k+adv for _,k,adv in found))
                        if end<=suffix.shape[1]:
                            addition=[(ch,k+edge-l,adv) for ch,k,adv in found]
                            part=(l,sy,edge+end,1,[[*line,*addition]],
                                np.concatenate((ink,mask[:,:end]),axis=1),base,shade,font)
                            self.matches=self.matches.copy()
                            self.regions[-1]=part
                            self.matches[i]=(part,a,t,b,0,place,limits,unsure)

    def _collect_ink(self):
        a, x, y = self.pixels, self.left, self.baseline
        right = self.right
        pitch, group = self.pitch, self.group
        self.width = right - x
        self.shadow = self.regions[0][7]
        self.bg = self.regions[0][6][8, 0]
        self.mask = np.zeros((16 * len(group), self.width), bool)
        self.shades = np.zeros_like(self.mask)
        self.lines = []
        # Exact row backgrounds may legitimately have a different palette value
        # on every scanline of the same panel. Allow that only when both lateral
        # margins corroborate the recorded background for every source row.
        row_backgrounds = [np.bincount(r[6].ravel()).argmax() for r in self.regions]
        same_row_background = (
            any(value != self.bg for value in row_backgrounds)
            and pitch == 16 and not self.irregular and all(
                r[0] == x and r[6].shape == (16, 1) and r[1] == y + j * pitch
                and self.matches[i][2:4] == (r[1], r[1] + 16)
                and 0 < x and right < a.shape[1]
                and np.array_equal(a[r[1]:r[1]+16, x-1], r[6][:, 0])
                and np.array_equal(a[r[1]:r[1]+16, right], r[6][:, 0])
                for j, (i, r) in enumerate(zip(group, self.regions))
            )
        )
        for j, (i, r) in enumerate(zip(group, self.regions)):
            if r[7] != self.shadow or (not same_row_background and row_backgrounds[j] != self.bg):
                return False
            dx = r[0] - x
            area = np.s_[j*16:(j+1)*16, dx:r[2]-x]
            self.mask[area] = r[5]
            line = r[4][0].copy()
            if dx:
                line = [(ch, start + dx, adv) if k else (ch, 0, adv + dx)
                        for k, (ch, start, adv) in enumerate(line)]
            self.lines.append(line)
            if self.shadow is not None:
                tile = self.matches[i][1][r[1]:r[1]+16, r[0]:r[2]]
                if r[-1] == "anchored":
                    self.shades[area] = (tile == self.shadow) & (tile != r[6]) & ~r[5]
                else:
                    # Keep only shadow pixels present in the source. Any other
                    # unexplained ink still blocks merging below.
                    self.shades[area][1:, 1:] = (r[5][:-1, :-1] & ~r[5][1:, 1:]
                                                 & (tile[1:, 1:] == self.shadow))
                lo, hi = self.matches[i][2:4]
                start = y + self.offsets[j]
                self.shades[area][:max(0,lo-start)] = False
                self.shades[area][hi-start:] = False
        return True

    def _project_shadows(self):
        a, x, y = self.pixels, self.left, self.baseline
        width, right = self.width, self.right
        bg, shadow, pitch, group = self.bg, self.shadow, self.pitch, self.group
        self.t, self.b = self.matches[group[0]][2], self.matches[group[-1]][3]
        # If the clipped final baseline is just above a demonstrable
        # two-tone rail, there may still be one physical row of glyph cast.
        self.last_clip = False
        if (self.protect_tail and len(group)==2 and 12<=pitch<=14 and x>0
                and self.regions[0][0]==x+1 and self.regions[-1][0]==x
                and self.regions[-1][-1]=="anchored" and self.regions[0][-1]=="anchored"
                and self.b==y+pitch+13 and self.b+2<len(a) and width>=48):
            row=a[self.b:self.b+3,x+1:right]
            rail=row[2,0]
            if (rail not in (bg,shadow) and np.all(row[2]==rail)
                    and np.count_nonzero(~np.isin(row[1],(bg,shadow,rail)))*5>=row.shape[1]*4
                    and np.count_nonzero(row[0]==bg)*2>row.shape[1]):
                self.last_clip = True
                self.b += 1
        self.physical = np.zeros((self.offsets[-1]+16, width), bool)
        self.covered = np.zeros_like(self.physical)
        for j, r in enumerate(self.regions):
            self.physical[self.offsets[j]:self.offsets[j]+16] |= self.mask[j*16:(j+1)*16]
            self.covered[self.offsets[j]:self.offsets[j]+16] |= self.shades[j*16:(j+1)*16]
            # A clipped last glyph can cast one extra column of shadow.
            # Require the original pixel to have the verified shadow colour.
            edge = r[2] - x
            row = y + self.offsets[j]
            if shadow is not None and edge < width:
                for k in np.flatnonzero(r[5][:-1, -1]):
                    dy = row + int(k) + 1
                    if self.t <= dy < self.b and a[dy, r[2]] == shadow:
                        self.covered[dy-y, edge] = True
        if self.protect_tail and shadow is not None:
            for j,i in enumerate(group[:-1]):
                stop=self.matches[i][3]-y
                if not (0 < stop < len(self.physical) and 0 <= y+stop < len(a)):
                    continue
                # The old row clip can end immediately before an actual
                # shadow. Its source stroke still proves ownership.
                real = a[y+stop,x:right] == shadow
                self.covered[stop,1:] |= real[1:] & self.physical[stop-1,:-1]
        if self.last_clip and shadow is not None:
            stop=self.b-1-y
            real=a[self.b-1,x:right]==shadow
            self.covered[stop,1:] |= real[1:] & self.physical[stop-1,:-1]
        self.covered |= self.physical

    def _sample_background(self):
        a, x, y = self.pixels, self.left, self.baseline
        t, b, width, right = self.t, self.b, self.width, self.right
        bg, shadow, group = self.bg, self.shadow, self.group
        self.cut = slice(t-y, b-y)
        self.actual = a[t:b, x:right]
        self.permitted = np.ones_like(self.physical)
        self.indents = [r[0]-x if r[0]-x > 2 else 0 for r in self.regions]
        for j, indent in enumerate(self.indents):
            self.permitted[self.offsets[j]:self.offsets[j+1] if j+1<len(group) else None, :indent] = False
        self.clean = np.full((len(self.physical), 1), bg, dtype=a.dtype)
        for sy, (row, free) in enumerate(zip(self.actual, self.permitted[self.cut] & ~self.covered[self.cut])):
            exposed = row[free]
            if exposed.size:
                # In a framed cell the first unclaimed pixel can land on
                # an antialiased edge. Estimate the fill from the row.
                if self.protect_tail:
                    colors, counts = np.unique(exposed, return_counts=True)
                    self.clean[t-y+sy] = colors[np.argmax(counts)]
                else:
                    color = exposed[0]
                    # A portrait indent can leave only one exposed boundary
                    # shadow before a long run of the proven flat background.
                    # Prefer that background; pixel ownership is checked below.
                    if (color == shadow and any(self.indents)
                            and np.count_nonzero(exposed == bg)*4 >= exposed.size*3):
                        color = bg
                    self.clean[t-y+sy] = color
        self.preserve = []
        if self.right_guard is not None:
            start,stop,left_edge=self.right_guard
            gy0,gy1,gx=max(t,start)-y,min(b,stop)-y,left_edge-x
            if 0<=gx<width and gy0<gy1:
                if np.any(self.covered[gy0:gy1,gx:]):
                    return False
                self.permitted[gy0:gy1,gx:]=False
                self.preserve.extend([column,py-(t-y)] for py in range(gy0,gy1)
                                for column in range(gx,width))
        for i in group:
            for yy,xx in (self.matches[i][5] or {}).get("_verified_control_pixels",()):
                py,px=yy-y,xx-x
                if (t<=yy<b and 0<=px<width and not self.covered[py,px]
                        and self.permitted[py,px] and a[yy,xx]==shadow):
                    self.preserve.append([px,yy-t])
                    self.permitted[py,px]=False
        self.observed = (self.actual != self.clean[self.cut]) & self.permitted[self.cut]
        self.claimed = self.covered[self.cut] & self.permitted[self.cut]
        return True

    def _preserve_accents(self):
        x, y = self.left, self.baseline
        t, width = self.t, self.width
        bg, shadow, pitch, group = self.bg, self.shadow, self.pitch, self.group
        # An isolated horizontal accent can share the shadow hue.
        # Keep the entire run in a tight crop when most of it has no
        # supporting stroke and the next baseline is still clear.
        if self.protect_tail and pitch==16 and shadow is not None:
            for j,i in enumerate(group[:-1]):
                sy=self.matches[i][3]-t
                base_y=self.offsets[j]+y
                if (self.regions[j][-1]!="anchored" or t+sy!=base_y+14
                        or not 0<sy<len(self.missing)-1 or not self.missing[sy].any()):
                    continue
                columns=np.flatnonzero(self.actual[sy]==shadow)
                for run in np.split(columns,np.flatnonzero(np.diff(columns)>1)+1):
                    if not 6<=len(run)<=16 or not np.all(self.actual[sy+1,run]==bg):
                        continue
                    if (not self.missing[sy,run].all() and np.count_nonzero(self.missing[sy,run])*4<len(run)*3
                            or np.count_nonzero(self.physical[t+sy-y-1,run-1])*4>len(run)
                            or run[0]<1 or np.any(self.physical[t+sy-y,run])):
                        continue
                    self.preserve.extend([int(px),sy] for px in run)
                    self.missing[sy,run]=False
        # A tight inner row can leave a few short shadows just beyond
        # its cutoff even after the predicted cast has been recovered.
        if self.protect_tail and pitch==16 and len(group)>=3 and shadow is not None:
            for j,i in enumerate(group[1:-1],1):
                seam=self.matches[i][3]-t
                if (self.regions[j][-1]!="anchored" or t+seam!=y+self.offsets[j]+13
                        or not 0<seam<len(self.missing)-1):
                    continue
                px=np.flatnonzero(self.missing[seam])
                if (0<len(px)<=3 and np.all(self.actual[seam,px]==shadow)
                        and np.all(self.actual[seam+1,px]==bg)
                        and np.count_nonzero(self.claimed[seam])>=5*len(px)
                        and all(np.any(self.claimed[seam,max(0,k-4):k+5]) for k in px)):
                    self.preserve.extend([int(k),seam] for k in px)
                    self.missing[seam,px]=False
        # A composed source line may already prove a few shadow-tone
        # dots belong to its background. Carry that existing pixel
        # evidence across the vertical join rather than reclassifying it.
        if self.verified_source_bg and self.protect_tail and shadow is not None and pitch in (12,13,14):
            yy,xx=np.nonzero(self.missing)
            if 0<len(xx)<=64 and np.all(self.actual[yy,xx]==shadow):
                for py,px in zip(yy,xx):
                    sy,sx=t+int(py),x+int(px)
                    for j,(i,r) in enumerate(zip(group,self.regions)):
                        row,col=sy-y-self.offsets[j],sx-r[0]
                        if (r[6].shape[1]>1 and self.matches[i][2]<=sy<self.matches[i][3]
                                and 0<=row<16 and 0<=col<min(r[6].shape[1],r[2]-r[0])
                                and not r[5][row,col] and r[6][row,col]==shadow):
                            self.preserve.append([int(px),int(py)])
                            self.missing[py,px]=False
                            break
        # A clipped glyph's already owned shadow can extend one more
        # source row. Admit only short shadow runs touching that owned
        # shadow, with clean space before the following matched strokes.
        if self.protect_tail and len(group)==2 and 12<=pitch<=14 and shadow is not None:
            seam=self.matches[group[0]][3]-t
            if 0<seam<len(self.missing)-1 and not self.physical[t+seam-y].any():
                xs=np.flatnonzero(self.missing[seam])
                if 0<len(xs)<=4:
                    for run in np.split(xs,np.flatnonzero(np.diff(xs)>1)+1):
                        lo=max(0,int(run[0])-1)
                        hi=min(width,int(run[-1])+2)
                        if (len(run)<=2 and np.all(self.actual[seam,run]==shadow)
                                and np.any(self.claimed[seam-1,lo:hi] & (self.actual[seam-1,lo:hi]==shadow))
                                and np.all(self.actual[seam+1,lo:hi]==bg)
                                and not any(k not in group and q[0][0]<x+hi and x+lo<q[0][2]
                                            and q[2]<=t+seam<q[3] for k,q in enumerate(self.matches))):
                            self.covered[t+seam-y,run]=True
                            self.missing[seam,run]=False

    def _verify_margins(self):
        a, x, y = self.pixels, self.left, self.baseline
        t, width = self.t, self.width
        bg, shadow, pitch, group = self.bg, self.shadow, self.pitch, self.group
        # Preserve tiny source shadows beside the last visible glyph.
        # A neighbouring match can never donate pixels to this paragraph.
        extra_y, extra_x = np.nonzero(self.missing)
        tail_shadow = (shadow is not None and 0 < len(extra_x) <= 2
            and np.all(self.actual[extra_y, extra_x] == shadow)
            and all(any(r[2] <= x+int(dx) <= r[2]+3
                        and self.matches[i][2] <= t+int(dy) <= self.matches[i][3]
                        for i,r in zip(group,self.regions))
                    and not any(n not in group and m[0][0] <= x+int(dx) < m[0][2]
                                and m[2] <= t+int(dy) < m[3] for n,m in enumerate(self.matches))
                    for dy,dx in zip(extra_y,extra_x)))
        # A clipped portrait edge can touch the first allowed column.
        # The same tone must continue into the excluded art, not text.
        art_shadow = (shadow is not None and any(self.indents) and 0 < len(extra_x) <= 2
            and all(2 <= dx < width-2 and self.actual[dy,dx] == shadow
                    and np.all(self.actual[dy,dx+1:dx+3] == bg)
                    and np.all(self.actual[dy,dx-2:dx] != bg)
                    and not self.permitted[t-y+dy,dx-1]
                    for dy,dx in zip(extra_y,extra_x)))
        boxed_specks = False
        if (self.protect_tail and len(group)==2 and 12<=pitch<=14 and shadow is not None
                and 0<len(extra_x)<=2):
            boxed_specks = True
            for dy,dx in zip(extra_y,extra_x):
                sy,sx=t+int(dy),x+int(dx)
                nearby=a[sy-1:sy+2,sx-2:sx+3]
                if (nearby.shape!=(3,5) or a[sy,sx]!=shadow
                        or not np.all(nearby[[0,2]]==bg)
                        or not np.isin(nearby[1],(bg,shadow)).all()
                        or np.count_nonzero(nearby[1]==shadow)>2
                        or not any(r[2]-1<=sx<=r[2]+max(6,max(w for _,_,w in r[4][0]))
                                   and self.matches[i][2]<=sy<self.matches[i][3]
                                   for i,r in zip(group,self.regions))
                        or any(i not in group and r[0][0]<=sx<r[0][2]
                               and r[2]<=sy<r[3] for i,r in enumerate(self.matches))):
                    boxed_specks = False
                    break
        # An isolated foreign-colour pixel need not split otherwise
        # continuous text. Keep it, and do not change row boundaries.
        isolated_mark = False
        if (len(extra_x)==1 and len(group)>=4 and pitch==16 and not self.irregular
                and self.right_guard is None and not any(self.indents)
                and all(r[0]==x and r[6].shape==(16,1) for r in self.regions)
                and np.all(self.clean[self.cut]==bg)):
            sy,sx=t+int(extra_y[0]),x+int(extra_x[0])
            nearby=a[sy-1:sy+2,sx-1:sx+2]
            color=a[sy,sx]
            isolated_mark = (nearby.shape==(3,3) and color not in (bg,shadow)
                and np.count_nonzero(nearby==bg)==8
                and not any(np.any(self.matches[i][1][r[1]:r[1]+16,r[0]:r[2]][r[5]]==color)
                            for i,r in zip(group,self.regions)))
        if tail_shadow or art_shadow or boxed_specks or isolated_mark:
            self.preserve.extend([int(dx),int(dy)] for dy,dx in zip(extra_y,extra_x))
            self.missing[extra_y,extra_x] = False
        elif not self.protect_tail:
            return False
        return True

    def _protect_rails(self):
        a, x = self.pixels, self.left
        t, b, width, right = self.t, self.b, self.width, self.right
        bg, shadow, pitch, group = self.bg, self.shadow, self.pitch, self.group
        # If a glyph's bearing reaches a straight frame edge, the
        # recognition rectangle can include the rail even though none
        # of the recognized strokes touch it. Preserve that rail.
        if len(self.missing) >= 20 and width >= 48:
            for xx in (0,width-1):
                col = self.actual[:,xx]
                shade, freq = np.unique(col,return_counts=True)
                peak = int(np.argmax(freq))
                if shade[peak]==bg or freq[peak]*5 < len(col)*4 or np.any(self.claimed[:,xx]):
                    continue
                for yy in np.flatnonzero(self.missing[:,xx]):
                    self.preserve.append([xx,int(yy)])
                self.missing[:,xx] = False
        # A clipped first line may start just inside a beveled frame
        # while the next row's bearing reaches one column farther left.
        # A solid exterior rail proves that the exposed run is framing.
        if self.last_clip:
            first=group[0]
            seam=self.matches[first][3]-t
            if (self.regions[0][0]==x+1 and 10<=seam<=16 and self.missing[:seam,0].all()
                    and not np.any(self.claimed[:seam,0])
                    and np.all(self.actual[:seam,0]==self.actual[0,0])
                    and self.actual[0,0] not in (bg,shadow)
                    and np.all(a[t:t+seam,x-1]==a[t,x-1])
                    and a[t,x-1] not in (bg,shadow,self.actual[0,0])
                    and not np.any((a[t:t+seam,x-1]==self.actual[:seam,1])&self.claimed[:seam,1])):
                self.preserve.extend([0,sy] for sy in range(seam))
                self.missing[:seam,0]=False
        # Keep source accents beyond the verified short last line
        # and the bevel corner outside the first glyph's advance.
        if self.last_clip and len(self.preserve)>=12:
            last=self.missing[-1].copy()
            positions=np.flatnonzero(last)
            last_edge=self.regions[-1][2]-x
            if (0<len(positions)<=6 and all(k==0 or k>=last_edge for k in positions)
                    and all(k==0 or (self.actual[-1,k]==shadow and self.actual[-2,k]==bg)
                            for k in positions)
                    and (not last[0] or (self.actual[-1,0] not in (bg,shadow)
                         and self.actual[-1,0]==a[b+1,x]
                         and a[b-1,x-1]!=a[b-2,x-1]))):
                self.preserve.extend([int(k),len(self.missing)-1] for k in positions)
                self.missing[-1,positions]=False
        # An exact same-line bridge can leave the following
        # shorter row touching a beveled rail. Keep the unused bottom
        # tail and the descending outer bevel; neither is translatable.
        if (self.protect_tail and len(group)==2 and (self.matches[group[0]][5] or {}).get("_quantity_bridge")
                and 12<=pitch<=14 and b+1<len(a) and x>=2 and width>=70):
            line_y=len(self.missing)-1
            edge2=self.regions[-1][2]-x
            pos=np.flatnonzero(self.missing[line_y])
            left=self.regions[0][0]-x
            if (line_y>=2 and 1<=len(pos)<=7 and left in (1,2)
                    and all(k<left or k>=edge2+3 for k in pos)
                    and all(k<left or (self.actual[-1,k]==shadow
                            and np.all(self.actual[-3:-1,k]==bg)) for k in pos)):
                lo=x+left
                rail=a[b:b+2,lo:right]
                c=rail[1,0]
                if (c not in (bg,shadow) and np.all(rail[1]==c)
                        and np.count_nonzero(~np.isin(rail[0],(bg,shadow,c)))*5>=rail.shape[1]*4
                        and all(k>=left or (k>0 and self.actual[-1,k]==a[b-2,x+k-1]
                                and self.actual[-1,k] not in (bg,shadow,c)) for k in pos)):
                    self.preserve.extend([int(k),line_y] for k in pos)
                    self.missing[line_y,pos]=False

    def _protect_corners(self):
        a, x, y = self.pixels, self.left, self.baseline
        t, b, width, right = self.t, self.b, self.width, self.right
        bg, shadow, pitch, group = self.bg, self.shadow, self.pitch, self.group
        # Preserve a closed bottom bevel around a database-corroborated
        # material row; only a proven continuous cast can be erased.
        if (self.protect_tail and len(group)==2 and (self.matches[group[0]][5] or {}).get("_author_item")
                and 12<=pitch<=14 and b+1<len(a) and x>=2 and width>=70):
            end2=self.regions[-1][2]-x
            if 2<=end2<width-1:
                cast_rows=np.flatnonzero(self.missing[:-1,end2])
                if (2<=len(cast_rows)<=6 and np.all(np.diff(cast_rows)==1)
                        and np.all(self.actual[cast_rows,end2-1:end2+1]==shadow)
                        and np.all(self.covered[t-y+cast_rows,end2-1])
                        and np.all(self.physical[t-y+cast_rows,end2-2])
                        and np.all(self.actual[cast_rows,end2+1]==bg)):
                    self.covered[t-y+cast_rows,end2]=True
                    self.missing[cast_rows,end2]=False
            sy=len(self.missing)-1
            cols=np.flatnonzero(self.missing[sy])
            edge=self.regions[0][0]-x
            rail=a[b:b+2,x+max(edge,1):right]
            if (sy>=2 and 1<=len(cols)<=20 and rail.size
                    and np.all(rail[1]==rail[1,0]) and rail[1,0] not in (bg,shadow)
                    and np.count_nonzero(~np.isin(rail[0],(bg,shadow,rail[1,0])))*5>=rail.shape[1]*4):
                keep=[int(k) for k in cols
                      if (k>=end2+2 and self.actual[-1,k]==shadow and np.all(self.actual[-3:-1,k]==bg))
                      or (k<=edge and self.actual[-1,k]==a[b-2,x+k-1]
                          and self.actual[-1,k] not in (bg,shadow,rail[1,0]))]
                self.preserve.extend([k,sy] for k in keep)
                self.missing[sy,keep]=False
        # At a rounded frame's upper corner a one-pixel intruder
        # belongs to the outer rail only if the same ink continues
        # toward the outside, beyond the claimed left/right edge.
        if self.protect_tail and width >= 48 and t > 0:
            for row in range(min(2,len(self.missing))):
                for edge,outside in ((0,x-1),(width-1,right)):
                    if not (0 <= outside < a.shape[1] and self.missing[row,edge]):
                        continue
                    color=self.actual[row,edge]
                    if color in (bg,shadow) or any(np.any(self.matches[i][1][
                            r[1]:r[1]+16,r[0]:r[2]][r[5]] == color)
                            for i,r in zip(group,self.regions)):
                        continue
                    horizontal=(a[t+row,outside]==color and
                                np.count_nonzero(a[t+row-1,max(0,outside-2):outside+3]==color)>=2)
                    # A bevel may use multiple adjacent flat colors.
                    # Infer its outer run only from pixels outside the text.
                    alo,ahi=((max(0,x-3),x) if edge==0
                             else (right,min(a.shape[1],right+3)))
                    rail=a[t+row+1:t+row+5,alo:ahi]
                    bevel=(rail.shape==(4,3) and np.all(rail==rail[0]) and
                           np.all(rail[0]!=bg) and color in rail[0])
                    if not (horizontal or bevel):
                        continue
                    self.preserve.append([edge,row])
                    self.missing[row,edge]=False
        # A visually continuous frame rail at the bottom of a proven
        # cell may share the font colour. Protect it, not as a glyph.
        # A short line can expose an antialiased bottom frame one
        # row before its solid core. A uniform, full-width next row
        # establishes that these are boundary pixels, not a glyph.
        if self.protect_tail and len(self.missing) >= 20 and width >= 48:
            lower = len(self.missing)-2
            for row in range(lower,len(self.missing)):
                if not self.missing[row].any() or self.claimed[row].any() or t+row+1>=len(a):
                    continue
                neigh=a[t+row+1,x:right]
                shade,freq=np.unique(neigh,return_counts=True)
                major=int(np.argmax(freq))
                if shade[major]==bg or freq[major]*5<width*4:
                    continue
                self.preserve.extend([int(px),row] for px in np.flatnonzero(self.missing[row]))
                self.missing[row]=False

    def _protect_lower_edge(self):
        a, x = self.pixels, self.left
        t, b, width, right = self.t, self.b, self.width, self.right
        bg, shadow, pitch, group = self.bg, self.shadow, self.pitch, self.group
        # A shadow-colored bevel can cross the last baseline without
        # touching the short final line. Require the two flat frame
        # tones below it and transparent space above the unclaimed tail.
        if self.protect_tail and shadow is not None and width >= 48 and b+1 < len(a):
            sy = len(self.missing)-1
            xx = np.flatnonzero(self.missing[sy])
            edge = self.regions[-1][2]-x
            if (len(xx) and sy >= 2 and xx[0] > edge and np.all(self.actual[sy,xx]==shadow)
                    and np.all(self.actual[sy-2:sy,edge:]==bg)
                    and not any(n not in group and q[2] <= b-1 < q[3]
                                and q[0][0] < right and q[0][2] > x+edge
                                for n,q in enumerate(self.matches))):
                rail = a[b:b+2,x:right]
                upper = np.unique(rail[0])
                lower = rail[1,0]
                if (len(upper) <= 2 and not np.isin(upper,(bg,shadow,lower)).any()
                        and lower not in (bg,shadow) and np.all(rail[1]==lower)):
                    self.preserve.extend([int(px),sy] for px in xx)
                    self.missing[sy]=False
        # In a packed paragraph a thin background accent between
        # clipped baselines can remain visible behind both lines.
        # Preserve only short horizontal runs of one non-text hue.
        if self.protect_tail and shadow is not None:
            yy,xx=np.nonzero(self.missing)
            if len(xx) and len(np.unique(yy))==1:
                row=int(yy[0])
                tone=np.unique(self.actual[yy,xx])
                if (len(tone)==1 and tone[0] not in (bg,shadow) and len(xx)*4<=width
                        and any(abs(t+row-self.matches[i][3])<=1 for i in group[:-1])
                        and not any(np.any(np.isin(tone, np.unique(
                            self.matches[i][1][r[1]:r[1]+16,r[0]:r[2]][r[5]]
                        ))) for i,r in zip(group,self.regions))):
                    chunks=np.split(xx,np.flatnonzero(np.diff(xx)>1)+1)
                    if all(len(q)>=4 for q in chunks):
                        self.preserve.extend([int(px),row] for px in xx)
                        self.missing[row]=False
        # A bevel can intrude one pixel at the short side of the
        # lower corner. Keep it only if exterior colours connect both
        # the vertical side and the full-width rail immediately below.
        if self.protect_tail and pitch in (12,13,14) and len(group)==2 and x>=2:
            yy,xx=np.nonzero(self.missing)
            if len(xx)==1 and yy[0]>=len(self.missing)-3 and xx[0]==0:
                row=int(yy[0])
                sy=t+row
                tone=self.actual[row,0]
                outside=a[sy-3:sy,x-2:x]
                nxt=a[sy+1:sy+3,x+1:right]
                if (sy+2<len(a) and tone not in (bg,shadow) and not self.claimed[row,0]
                        and np.any(np.all(outside[:3]==outside[0],axis=0))
                        and np.count_nonzero(nxt!=bg)*20>=nxt.size*19
                        and a[sy+1,x]==a[sy+1,x+1] and a[sy-1,x]==bg
                        and tone not in a[t:b,x+1:right][self.physical[self.cut,1:]]):
                    self.preserve.append([0,int(yy[0])])
                    self.missing[row,0]=False
        for sy in range(max(0, len(self.missing)-2), len(self.missing)):
            px = np.flatnonzero(self.missing[sy])
            if not len(px):
                continue
            if np.any(px+x < self.regions[-1][2]):
                continue
            edge_row = self.actual[sy]
            changes = np.r_[0, np.flatnonzero(edge_row[1:] != edge_row[:-1])+1, width]
            if any((q-p)*5 >= width*3 and edge_row[p] != bg for p,q in zip(changes,changes[1:])):
                self.preserve.extend([int(px0), sy] for px0 in px)
                self.missing[sy] = False
        # A tight two-row numeric cell can have clipped original
        # shadow just outside one detected line. It is not another
        # character: retain those few pixels at their original positions.
        if self.protect_tail and pitch == 13 and len(group)==2 and shadow is not None:
            yy, xx = np.nonzero(self.missing)
            if (0 < len(xx) <= 8 and np.all(self.actual[yy,xx] == shadow)
                    and all(re.search(r"[0-9０-９].*[+＋×−-]|[+＋×−-].*[0-9０-９]",
                                      "".join(c for c,_,_ in r[4][0])) for r in self.regions)):
                self.preserve.extend([int(px),int(py)] for py,px in zip(yy,xx))
                self.missing[yy,xx] = False

    def _verify_tail(self):
        x, y = self.left, self.baseline
        t = self.t
        pitch, group = self.pitch, self.group
        yy, xx = np.nonzero(self.missing)
        # The fixed-width description field may have a few trailing
        # ornament pixels on its shorter line. They stay untouchable.
        if (len(xx) > 32 or np.any(yy + t < y + pitch)
                or np.any(xx + x < self.regions[-1][2])
                or any(np.any(np.isin(self.actual[yy, xx], np.unique(
                    self.matches[i][1][r[1]:r[1]+16, r[0]:r[2]][r[5]]
                ))) for i, r in zip(group, self.regions))):
            return False
        self.preserve.extend([int(px), int(py)] for py, px in zip(yy, xx))
        return True

    def _result(self):
        a, x, y = self.pixels, self.left, self.baseline
        t, b, width, right = self.t, self.b, self.width, self.right
        bg, shadow, pitch, group = self.bg, self.shadow, self.pitch, self.group
        if shadow is not None and np.any(self.actual[(self.covered & ~self.physical)[self.cut]] != shadow):
            return
        # Keep the physical newlines and the largest jointly verified
        # blank margin available for an edited translation.
        extra = min(self.matches[i][6][2] for i in group)
        if extra > right:
            dirty = np.flatnonzero((a[t:b, right:extra] != bg).any(0))
            extra = right + int(dirty[0]) if len(dirty) else extra
        bounds = [x, t, max(right, extra), b]
        # Sampling uses 16-row font cells even when the source leading
        # is tighter. Keep the physical pitch for the existing renderer.
        raster = np.full((len(self.mask), right), bg, dtype=a.dtype)
        background = np.full((len(self.mask), width if any(self.indents) else 1), bg, dtype=a.dtype)
        for j, i in enumerate(group):
            r, original = self.matches[i][:2]
            background[j*16:(j+1)*16] = self.clean[self.offsets[j]:self.offsets[j]+16]
            raster[j*16:(j+1)*16, x:right] = self.clean[self.offsets[j]:self.offsets[j]+16]
            raster[j*16:(j+1)*16, r[0]:r[2]] = original[r[1]:r[1]+16, r[0]:r[2]]
            if self.indents[j]:
                start = y + self.offsets[j]
                lo, hi = max(0, -start), min(16, len(a)-start)
                protected = a[start+lo:start+hi, x:r[0]]
                background[j*16+lo:j*16+hi, :self.indents[j]] = protected
                raster[j*16+lo:j*16+hi, x:r[0]] = protected
        region = (x, 0, right, len(self.lines), self.lines, self.mask, background, shadow, "anchored")
        placement = {"align": "left", "bounds": bounds}
        if self.irregular:
            placement["_source_baselines"] = self.offsets
            placement["_source_bg"] = _pack_pixels(self.clean[self.cut])
        if self.preserve:
            placement["_protected_tail"] = self.preserve
        if any(self.indents):
            placement["row_indents"] = self.indents
        return region, raster, t, b, -y, placement, bounds.copy(), False, pitch


def _assemble_paragraph(a, matches, group, y, pitch, bearings=None, *, protect_tail=False, uneven_rows=False, right_guard=None, verified_source_bg=False):
    nominal = [j * pitch for j in range(len(group))]
    offsets = [matches[i][0][1] - matches[i][4] - y for i in group]
    irregular = offsets != nominal
    if irregular and (not uneven_rows or offsets[0] != 0
                      or any(abs(shift-base) > 2 for shift, base in zip(offsets, nominal))
                      or len({matches[i][0][0] for i in group}) != 1):
        return None
    raster = _ParagraphRaster(a, matches, group, y, pitch, offsets, irregular,
                              protect_tail, right_guard, verified_source_bg)
    return raster.compose(bearings)


def _paragraph_matches(a, matches, bearings=None):
    """Assemble each physical row once and keep ungrouped fields editable."""
    if len(matches) < 2:
        yield from ((*m, 16) for m in matches)
        return
    groups = ParagraphGroups(a, matches, bearings, _assemble_paragraph)
    groups.collect(_spaced_line)
    for ids, y, pitch in _cjk_paragraph_runs(a, groups.matches, groups.consumed):
        groups.join(ids, y, pitch)
    yield from groups.paragraphs
    yield from ((*m, 16) for i, m in enumerate(groups.matches) if i not in groups.consumed)


def _cell_patterns(bearings):
    # The font raster occupies rows 2..13 of the 16-pixel EasyRPG cell.
    patterns = defaultdict(lambda: defaultdict(list))
    grouped = defaultdict(list)
    for bits, variants in bearings.strokes.items():
        grouped[len(bits)//2].append((bits, variants))
    weights = 1 << np.arange(12, dtype=np.uint16)
    prepared = {}
    for size, glyphs_at_width in grouped.items():
        full = np.unpackbits(np.frombuffer(b"".join(bits for bits, _ in glyphs_at_width), np.uint8))
        full = full.reshape(-1, size, 16)
        clean = ~(full[:, :, :2].any((1, 2)) | full[:, :, 14:].any((1, 2)))
        strokes = full[:, :, 2:14]
        keys = strokes @ weights
        for i in np.flatnonzero(clean).tolist():
            prepared[glyphs_at_width[i][0]] = strokes[i].T, keys[i]
    for bits, definitions in bearings.strokes.items():
        if bits not in prepared:
            continue
        stroke, stroke_key = prepared[bits]
        size = len(stroke_key)
        for ch, bearing, width in definitions:
            if (
                not (width in (6, 12) or (3 <= width < 6 and not ch.isalnum()))
                or bearing + size > width
            ):
                continue
            mask = np.zeros((12, width), np.uint8)
            mask[:, bearing:bearing+size] = stroke
            columns = np.zeros(width, dtype=keys.dtype)
            columns[bearing:bearing+size] = stroke_key
            if width == 6 and unicodedata.category(ch).startswith("P"):
                # Tightly tracked labels may spend only the ink width and its
                # shadow on punctuation between two ordinary font cells.
                tight = max(3, size + 1)
                if tight < width and bearing + tight <= width:
                    compact = columns[bearing : bearing + tight]
                    patterns[tight][compact.tobytes()].append(
                        (ch, "full", mask[:, bearing : bearing + tight])
                    )
            if width == 12 and mask[-1].any():
                # A dark final scanline can use the same palette index as the shadow.
                patterns[width][(columns & 2047).tobytes()].append((ch, "last_row", mask))
            patterns[width][columns.tobytes()].append((ch, "full", mask))
            if width == 12 and columns[0] and ch.isalnum():
                # The pen edge can clip the ink after the full shadow was drawn.
                columns[0] = 0
                patterns[width][columns.tobytes()].append((ch, "left_clip", mask))
    return patterns


def _next_cell(crop, previous, background, shadow, patterns):
    """Use the preceding cells' palette. Return the observed ink, never invent a stroke."""
    colors = np.unique(previous)
    colors = colors[(colors != background) & (colors != shadow)]
    ink = np.isin(crop, colors)
    shades = crop == shadow
    foreign = (crop != background) & ~ink & ~shades
    if foreign.sum() > 1 or ink.sum() < 4 or not shades.any():
        return
    columns = ink.T @ (1 << np.arange(12, dtype=np.uint16))

    def lookup():
        for ch, mode, mask in patterns.get(columns.tobytes(), ()):
            if mode == "full":
                yield ch, mask

    def compare(options):
        shapes = {}
        for ch, mask in options:
            cast = np.zeros_like(ink)
            cast[1:, 1:] = mask[:-1, :-1]
            cast[1:, 0] = np.isin(previous[:-1, -1], colors)
            cast &= ~mask.astype(bool)
            difference = int(np.count_nonzero(mask != ink) + np.count_nonzero(cast != shades))
            if difference > 2:
                continue
            key = mask.tobytes()
            if key not in shapes or ch < shapes[key][1]:
                shapes[key] = (difference, ch, mask, cast)
        return shapes

    shapes = compare(lookup())
    exact = [s for s in shapes.values() if s[0] == 0]
    if exact:
        if len(exact) != 1 or not foreign.any():
            return
        _, ch, mask, cast = exact[0]
        return ch, False, (crop != background) & ~(mask.astype(bool) | cast)
    # One divergent ink pixel can hide a stroke or come from nearby artwork.
    # The independently checked shadow must still fit. Ambiguous shapes stay out.
    if not foreign.any():
        options = []
        for col in range(len(columns)):
            for row in range(12):
                columns[col] ^= 1 << row
                options.extend(lookup())
                columns[col] ^= 1 << row
        shapes.update(compare(options))
    if len(shapes) == 1:
        _, ch, mask, cast = next(iter(shapes.values()))
        preserve = (crop != background) & ~((ink & mask.astype(bool)) | (shades & cast))
        return ch, True, preserve


def _remaining_cells(a, palette, tables, bearings, regions):
    """Read intact font cells among ornaments, ruling lines and close-set labels."""
    h, w = a.shape
    if h < 12 or not regions:
        return []
    busy = np.zeros((h, w), bool)
    for r in regions:
        x, y = r["x"], r["y"]
        busy[y : y + r["height"], x : x + r["width"]] = True
    counts = np.bincount(a[~busy], minlength=256)
    bg = int(counts.argmax())
    residual = ~busy & (a != bg)
    if residual.sum() < 8 or counts[bg] < residual.sum() // 3:
        return []
    ys, xs = np.where(residual)
    x0, x1 = max(0, int(xs.min()) - 13), min(w, int(xs.max()) + 14)
    y0, y1 = max(0, int(ys.min()) - 12), min(h, int(ys.max()) + 13)
    if y1 - y0 < 12 or x1 - x0 < 6:
        return []
    tile = a[y0:y1, x0:x1]
    # A shadow is a recurring destination of a down-right transition.
    counts = np.bincount(
        a[1:, 1:][residual[:-1, :-1] & residual[1:, 1:] & (a[:-1, :-1] != a[1:, 1:])],
        minlength=256,
    )
    shadows = {r["shadow"] for r in regions if r["shadow"] is not None}
    shadows.update(int(s) for s in counts.argsort()[-9:] if counts[s] >= 4)
    if not hasattr(bearings, "cells"):
        bearings.cells = _cell_patterns(bearings)
        bearings.cell_signatures = {}
    candidates, dark_baselines = _cell_candidates(a, bearings, tile, busy, shadows, bg, x0, x1, y0)
    cells = _select_cells(a, busy, candidates)
    protected, reviews = _extend_cell_pairs(a, busy, cells, regions, bearings, bg)
    found = _cell_rows(a, palette, tables, busy, cells, protected, reviews, dark_baselines)
    # A decoded label next to an exact one-pixel frame supplies the
    # background and shadow for otherwise isolated single-cell text.
    for label in found.copy():
        y = label["y"]
        if (label["advances"] != [[12]] or label.get("cell_review") or label.get("preserved_pixels")
                or not (0 < y < h-12) or not re.fullmatch(r"[一-鿿ぁ-ヺ]", COLOR.sub("",label["text"]))):
            continue
        shade = label["shadow"]
        start = label["x"] + label["width"]
        for x in range(start+1, min(start+5,w-12)):
            rail = a[y-1,x-1]
            if rail in (bg,shade) or not np.all(a[y-1:y+13,x-1]==rail):
                continue
            while x+12<w:
                frame = a[y-1:y+13,x-1:x+13]
                crop = frame[1:-1,1:-1]
                if (not np.all(frame[[0,-1]]==rail) or not np.all(frame[:,[0,-1]]==rail)
                        or busy[y:y+12,x:x+12].any()):
                    break
                ink = (crop!=bg)&(crop!=shade)
                cast = _shift_ink(ink)
                if not np.array_equal(cast&~ink, crop==shade):
                    break
                key = (ink.T @ (1 << np.arange(12,dtype=np.uint16))).tobytes()
                hits = {ch for ch,kind,_ in bearings.cells[12].get(key,()) if kind=="full"}
                if len(hits)!=1 or not re.fullmatch(r"[一-鿿ぁ-ヺ]", next(iter(hits))):
                    break
                paint = np.pad(ink,((2,2),(0,0)))
                raster = np.pad(crop,((2,2),(0,0)),constant_values=bg)
                base = np.full((16,1),bg,np.uint8)
                reg = _sample_styles((0,0,12,1,[[(hits.pop(),0,12)]],paint,base,shade,None),
                                     raster,palette,tables)
                bounds = [x,y,x+12,y+12]
                reg.update(x=x,y=y,height=12,clip_top=2,kind="fixed",preserve_right_margin=True,
                           placement={"align":"left","bounds":bounds.copy()},limits=bounds)
                found.append(reg)
                busy[y:y+12,x:x+12] = True
                x += 13
            break
    return found


def _cell_candidates(a, bearings, tile, busy, shadows, bg, x0, x1, y0):
    candidates = []
    dark_baselines = {}
    for shadow in sorted(shadows):
        if shadow == bg:
            continue
        ink = (tile != bg) & (tile != shadow)
        ny = len(tile) - 11
        columns = np.zeros((ny, tile.shape[1]), np.uint16)
        for dy in range(12):
            columns |= ink[dy : dy + ny].astype(np.uint16) << dy
        dll = native_scan.library()
        if dll:
            shadow_columns = np.zeros_like(columns)
            for dy in range(12):
                shadow_columns |= (tile[dy:dy+ny] == shadow).astype(np.uint16) << dy
            busy_centers = np.ascontiguousarray(busy[y0+5:y0+5+ny, x0:x1])
        else:
            shadow_sum = np.pad((tile == shadow).cumsum(0, dtype=np.int32).cumsum(1, dtype=np.int32),
                            ((1, 0), (1, 0)))
        for width, patterns in bearings.cells.items():
            nx = tile.shape[1] - width + 1
            if nx <= 0:
                continue
            if width not in bearings.cell_signatures:
                keys = np.frombuffer(b"".join(patterns), np.uint16).reshape(-1, width)
                fingerprints = np.zeros(len(keys), np.uint32)
                for column in keys.T:
                    fingerprints = fingerprints * 65599 + column
                lookup = np.zeros(1 << 20, bool)
                lookup[fingerprints & (len(lookup)-1)] = True
                bearings.cell_signatures[width] = lookup
            lookup = bearings.cell_signatures[width]
            if dll:
                points = native_scan.result_rows(dll.scan_cell_seeds, 2, columns.ctypes.data,
                            shadow_columns.ctypes.data, busy_centers.ctypes.data, ny, tile.shape[1],
                            width, lookup.ctypes.data, len(lookup)-1)
            else:
                # Exact foreground keys are only probed near an observed shadow.
                # Exclude the interior of already editable rectangles.
                seeds = (columns[:, :nx] | columns[:, 1 : nx + 1]) != 0
                seeds |= columns[:, 2 : nx + 2] != 0
                seeds |= columns[:, width - 1 : width - 1 + nx] != 0
                seeds |= columns[:, width // 2 : width // 2 + nx] != 0
                seeds &= ~busy[y0 + 5 : y0 + 5 + ny, x0 + width // 2 : x0 + width // 2 + nx]
                # Every accepted cell contains a shadow and its full foreground key.
                seeds &= (shadow_sum[12:, width:] + shadow_sum[:-12, :-width]
                          - shadow_sum[:-12, width:] - shadow_sum[12:, :-width]) > 0
                if not seeds.any():
                    continue
                fingerprints = np.zeros((ny, nx), np.uint32)
                for offset in range(width):
                    fingerprints = fingerprints * 65599 + columns[:, offset:offset+nx]
                seeds &= lookup[fingerprints & (len(lookup)-1)]
                points = zip(*np.nonzero(seeds))
            for yy, xx in points:
                options = patterns.get(columns[yy, xx : xx + width].tobytes())
                if not options:
                    continue
                x, y = int(xx) + x0, int(yy) + y0
                locked = busy[y : y + 12, x : x + width]
                if locked.any() and (locked[:, :-1].any() or not locked[:, -1].all()):
                    continue
                crop = a[y : y + 12, x : x + width]
                visible = (crop != bg) & (crop != shadow)
                if visible.sum() < 3:
                    continue
                actual = crop == shadow
                for ch, mode, mask in options:
                    shifted = np.zeros_like(actual)
                    shifted[1:, 1:] = mask[:-1, :-1]
                    # A preceding glyph may cast into the first column.
                    if x:
                        prev = a[y : y + 11, x - 1]
                        shifted[1:, 0] = (prev != bg) & (prev != shadow)
                    if mode == "last_row":
                        shifted[-1] |= mask[-1].astype(bool)
                    shifted &= ~visible
                    if not np.array_equal(actual, shifted) or not actual.any():
                        continue
                    if locked.any() and visible[:, -1].any():
                        continue
                    cell_width = width - int(locked.any())
                    if mode == "last_row":
                        dark_baselines[x, y, ch, shadow] = mask[-1, :cell_width]
                    candidates.append(
                        (x, y, cell_width, ch, mode == "left_clip", bg, shadow, int(visible.sum()))
                    )
    return candidates, dark_baselines


def _select_cells(a, busy, candidates):
    # Prefer the most complete standard cell and its ordinary (unclipped) form.
    starts = {
        (x, y, shadow) for x, y, width, ch, clipped, bg, shadow, pixels in candidates
    }
    ends = {
        (x + width, y, shadow)
        for x, y, width, ch, clipped, bg, shadow, pixels in candidates
    }
    candidates.sort(
        key=lambda c: (
            c[4],
            -int((c[0], c[1], c[6]) in ends) - int((c[0] + c[2], c[1], c[6]) in starts),
            -c[7],
            not c[3].isalnum(),
            not c[3].isascii(),
            "Α" <= c[3] <= "Я",
            c[1],
            c[0],
            c[3],
        )
    )
    cells = {}
    for x, y, width, ch, clipped, bg, shadow, pixels in candidates:
        if busy[y : y + 12, x : x + width].any():
            continue
        if (
            clipped
            and x
            and np.any((a[y : y + 12, x - 1] != bg) & (a[y : y + 12, x - 1] != shadow))
        ):
            continue
        # Isolated punctuation and simple strokes need surrounding text evidence.
        if pixels < 12 or not ch.isalnum():
            if not (ch.isalnum() or unicodedata.category(ch).startswith("P")) or not (
                (x, y, shadow) in ends or (x + width, y, shadow) in starts
            ):
                continue
        cells[x, y] = (width, ch, bg, shadow)
        busy[y : y + 12, x : x + width] = True
    return cells


def _extend_cell_pairs(a, busy, cells, regions, bearings, bg):
    h, w = a.shape
    # Anchor the retry on an intact pair, including pairs retained by an
    # additive project scan. Never use a guessed cell as the next anchor.
    anchors = set()
    for (x, y), (width, ch, _, shadow) in cells.items():
        previous = cells.get((x - width, y))
        if previous and previous[0] == width and previous[3] == shadow:
            anchors.add((x + width, y, width, shadow))
    for r in regions:
        if r["shadow"] is None or len(r["advances"]) != 1 or r.get("cell_review"):
            continue
        advances = r["advances"][0]
        if len(advances) >= 2 and advances[-1] == advances[-2]:
            anchors.add(
                (r["x"] + sum(advances), r["y"] - r.get("clip_top", 0) + 2, advances[-1], r["shadow"])
            )
    protected = {}
    reviews = set()
    for x, y, width, shadow in sorted(anchors):
        if (
            width not in (6, 12)
            or x < 2 * width
            or x + width > w
            or y < 0
            or y + 12 > h
            or busy[y : y + 12, x : x + width].any()
        ):
            continue
        result = _next_cell(
            a[y : y + 12, x : x + width],
            a[y : y + 12, x - 2 * width : x],
            bg,
            shadow,
            bearings.cells[width],
        )
        if result:
            ch, review, preserve = result
            cells[x, y] = (width, ch, bg, shadow)
            protected[x, y] = preserve
            busy[y : y + 12, x : x + width] = True
            if review:
                reviews.add((x, y))
    return protected, reviews


def _cell_rows(a, palette, tables, busy, cells, protected, reviews, dark_baselines):
    h, w = a.shape
    found = []
    while cells:
        x, y = min(cells, key=lambda p: (p[1], p[0]))
        width, ch, bg, shadow = cells.pop((x, y))
        lines = [[(ch, 0, width)]]
        right = x + width
        pitch = 16
        # Group horizontal neighbours before considering a vertical run.
        while (
            (x, y) not in reviews
            and (right, y) not in reviews
            and (right, y) in cells
            and cells[right, y][2:] == (bg, shadow)
        ):
            adv, ch, _, _ = cells.pop((right, y))
            lines[0].append((ch, right - x, adv))
            right += adv
        if len(lines[0]) == 1 and width == 12 and (x, y) not in protected:
            while cells.get((x, y + 12 * len(lines)), ())[2:] == (bg, shadow):
                key = (x, y + 12 * len(lines))
                if (
                    key in protected
                    or cells[key][0] != width
                    or (right, key[1]) in cells
                ):
                    break
                adv, ch, _, _ = cells.pop(key)
                lines.append([(ch, 0, adv)])
                pitch = 12
        n = len(lines)
        # Preserve the last row of shadow where it extends below the cell.
        bottom = y + (n - 1) * pitch + 12
        if bottom < h and not busy[bottom, x:right].any():
            row = a[bottom, x:right]
            if np.all((row == bg) | (row == shadow)):
                bottom += 1
        if right < w and not busy[y:bottom, right].any():
            edge = a[y:bottom, right]
            source_edge = a[y : bottom - 1, right - 1]
            casts = (source_edge != bg) & (source_edge != shadow)
            if (
                casts.any()
                and edge[0] == bg
                and np.array_equal(edge[1:], np.where(casts, shadow, bg))
            ):
                right += 1
        raster = np.full((16 * n, right - x), bg, np.uint8)
        for k in range(n):
            dy = y + k * pitch
            count = min(bottom - dy, 12 if k + 1 < n else 13)
            raster[16 * k + 2 : 16 * k + 2 + count] = a[dy : dy + count, x:right]
        ink = (raster != bg) & (raster != shadow)
        for k, line in enumerate(lines):
            for char, start, advance in line:
                hidden = dark_baselines.get((x + start, y + k * pitch, char, shadow))
                if hidden is not None:
                    ink[16 * k + 13, start : start + advance] |= hidden.astype(bool)
        decoration = np.zeros_like(ink)
        for k, line in enumerate(lines):
            for _, start, advance in line:
                mask = protected.get((x + start, y + k * pitch))
                if mask is not None:
                    decoration[16 * k + 2 : 16 * k + 14, start : start + advance] = mask
        ink &= ~decoration
        source_shadow = (raster == shadow) & ~ink & ~decoration
        background = np.full_like(raster, bg)
        # Preserve incoming shadow from the preceding icon or adjacent text,
        # and unrelated marks immediately below the final font cell.
        incoming = np.zeros_like(source_shadow)
        incoming[:, 0] = source_shadow[:, 0]
        if bottom > y + (n - 1) * pitch + 12:
            own = np.zeros(right - x, bool)
            own[1:] = ink[-3, :-1]
            incoming[-2] |= source_shadow[-2] & ~own
        source_shadow &= ~incoming
        background[incoming] = shadow
        background[decoration] = raster[decoration]
        if not (incoming.any() or decoration.any()):
            background = background[:, :1]
        reg = _sample_styles(
            (0, 0, right - x, n, lines, ink, background, shadow, None),
            raster,
            palette,
            tables,
        )
        reg.update(
            x=x,
            y=y,
            height=bottom - y,
            clip_top=2,
            kind="fixed",
            source_shadow=_pack_mask(source_shadow),
        )
        if pitch != 16:
            reg["row_pitch"] = pitch
        if decoration.any():
            reg["preserved_pixels"] = [
                [int(px), int(py - 2)] for py, px in zip(*np.nonzero(decoration))
            ]
        if (x, y) in reviews:
            reg["cell_review"] = True
        found.append(reg)
    return found


def _join_cell_runs(regions, pixels, palette, tables, *, material_pair=False, verified_prefix=False, parenthetical_only=False):
    """Join a recovered glyph run to its continuation on the same 16px baseline."""
    if not material_pair and not parenthetical_only:
        _join_quantity_fragments(regions,pixels,palette,tables)
    groups = defaultdict(list)
    for r in regions:
        if (r.get("kind") == "fixed" and len(r["advances"]) == 1
                and not r.get("spills") and not r.get("cell_review")
                and not r.get("preserved_pixels")
                and default_placement(r)["align"] == "left"
                and (not parenthetical_only or re.search(r"[()\uFF08\uFF09]", COLOR.sub("", r["text"])))):
            groups[r["y"] - r.get("clip_top", 0)].append(r)
    for top, line in groups.items():
        run = []
        for r in sorted(line, key=lambda item: item["x"]):
            if run:
                last = run[-1]
                left = _plain_lines(_styled_lines(last["text"]))[0]
                right = _plain_lines(_styled_lines(r["text"]))[0]
                gap = r["x"] - last["x"] - sum(last["advances"][0])
                note = (0 <= gap <= 8 and re.search(r"(?:です|ます|ません)$", left)
                        and re.fullmatch(r"[（(][ぁ-ゖァ-ヺ一-鿿]{2,5}[）)]", right))
                # A clipped cell matcher can find a suffix or prefix after the
                # other matcher has claimed its neighbour. Keep UI fields apart.
                continuation = (
                    re.search(r"[\u3041-\u30ff\u3400-\u9fff]$", left)
                    and re.match(r"[\u3041-\u30ff\u3400-\u9fff]", right)
                    and (len(left) == 1 or re.match(r"[ぁ-ゖ]", right)
                         or (re.search(r"[ァ-ヺー]$", left) and re.match(r"[ァ-ヺー]", right)))
                )
                # A decimal or signed value directly followed by its own
                # comma belongs to an uninterrupted recovered list. Keep
                # requiring exact glyph+shadow coverage for the union.
                numeric_fragment = (gap==0 and min(last["height"],r["height"])<=14
                                    and all(p.get("clip_top")==2 and "source_shadow" in p for p in (last,r))
                                    and bool(re.search(r"[+−-][0-9０-９]{2,}$",left))
                                    and bool(re.match(r"^[、､，,][一-鿿ぁ-ヺ]",right)))
                # An exact adjacent run may close the same inline
                # parenthetical item even without a clipped edge.
                closes_item = (
                    parenthetical_only and gap == 0 and left.startswith(("・", "･"))
                    and left.rstrip().endswith(("＋", "+", "、"))
                    and ((left.count("（") == 1 and "）" not in left
                          and right.endswith("）") and right.count("）") == 1 and "（" not in right)
                         or (left.count("(") == 1 and ")" not in left
                             and right.endswith(")") and right.count(")") == 1 and "(" not in right))
                )
                if parenthetical_only and not closes_item:
                    run = [r]
                    continue
                material_fragment=material_pair
                if ((not note and (gap != 0 or not (continuation or numeric_fragment or material_fragment or closes_item) or last["atlas"] != r["atlas"]))
                        or not (material_fragment or closes_item or any(p.get("clip_top") == 2 and "source_shadow" in p for p in (last, r)))
                        or (not verified_prefix and any(c in left + right for c in "[]［］【】←→↑↓"))
                        or any(other is not r and other["x"] == r["x"]
                               and 0 < abs(other["y"] - r["y"]) <= 18 for other in regions)):
                    run = []
            run.append(r)
            if len(run) < 2:
                continue
            first, second = run[-2:]
            if _merge_cell_pair(pixels, palette, tables, top, first, second, numeric_fragment or material_fragment):
                regions.remove(second)
                run = [first]
            else:
                run = [second]


def _clipped_word_edges(source, background, ink, shadows, shade):
    """Allow neighbouring artwork at the edge of a fully explained word."""
    if (not np.array_equal(shadows, _cast_shadow(ink)) or np.ptp(source[ink])
            or np.any(source[shadows] != shade)):
        return
    active = ink | shadows
    paper = background[active]
    start, last = np.flatnonzero(active.any(1))[[0, -1]]
    if np.ptp(paper) or np.any(background[start+1:last] != paper[0]):
        return
    return int(start), background != paper[0]


def _merge_cell_pair(pixels, palette, tables, top, first, second, allow_distinct_fill):
    # Both erase masks must describe the same flat area, including
    # the gap between the top edges of differently clipped cells.
    bases = [zlib.decompress(bytes.fromhex(p["background"])) for p in (first, second)]
    flat = len(set(bases[0] + bases[1])) == 1
    clipped = not flat and not allow_distinct_fill
    if clipped and (first["shadow"] is None or first["shadow"] != second["shadow"]
                    or first["x"] + first["width"] != second["x"]):
        return False
    x = first["x"]
    y = min(first["y"], second["y"])
    end = second["x"] + second["width"]
    bottom = max(p["y"] + p["height"] for p in (first, second))
    width = end - x
    if flat:
        background = np.broadcast_to(np.uint8(bases[0][0]), (16, width))
    else:
        # Recovered adjacent runs may carry distinct per-pixel
        # background masks. Compose them losslessly, never flatten
        # surviving original pixels into the neighbouring fill.
        backgrounds=[]
        for base, part in zip(bases,(first,second)):
            tile=np.frombuffer(base,np.uint8).reshape(16,-1)
            tile=np.broadcast_to(tile,(16,part["width"])).copy()
            lo,hi=part["y"]-top,part["y"]-top+part["height"]
            # Do not extend either erase mask into a row excluded
            # by that fragment's original clipping bounds.
            for start, stop in ((y-top,lo),(hi,bottom-top)):
                if start<stop:
                    cell_x=part["x"]
                    tile[start:stop]=pixels[top+start:top+stop,cell_x:cell_x+part["width"]]
            backgrounds.append(tile)
        background=np.concatenate(backgrounds,axis=1)
        if background.shape!=(16,width):
            return False
    source = background.copy()
    source[y-top:bottom-top] = pixels[y:bottom, x:end]
    ink = np.zeros_like(source, dtype=bool)
    verified_shadow = np.zeros_like(ink)
    advances = []
    text = []
    active = "0"
    styles = {}
    collision = first["atlas"] != second["atlas"]
    for part in (first, second):
        offset = part["x"] - x
        sw = part["width"]
        bits = zlib.decompress(bytes.fromhex(part["ink"]))
        mask = np.unpackbits(np.frombuffer(bits, np.uint8))[:16*sw].reshape(16, sw).astype(bool)
        lo,hi=part["y"]-top,part["y"]-top+part["height"]
        if not flat:
            mask[:lo]=False
            mask[hi:]=False
        ink[:, offset:offset+sw] |= mask
        if "source_shadow" in part:
            bits = zlib.decompress(bytes.fromhex(part["source_shadow"]))
            owned=np.unpackbits(np.frombuffer(bits,np.uint8))[:16*sw].reshape(16,sw).astype(bool)
            if not flat:
                owned[:lo]=False
                owned[hi:]=False
            verified_shadow[:,offset:offset+sw] |= owned
        if advances:
            advances[-1] += offset-sum(advances)
        advances.extend(part["advances"][0])
        for ch, style in _styled_lines(part["text"])[0]:
            if active != style:
                text.append(f"\\C[{style}]")
                active = style
            text.append(ch.replace("\\", "\\\\"))
        for style, tile in part["styles"].items():
            if style in styles and styles[style] != tile:
                collision = True
            styles[style] = tile
    if collision:
        # Two independently inferred textures may share a HEX marker.
        # Infer their colours from all original glyph samples together.
        letters = []
        for part in (first, second):
            offset = part["x"] - x
            for (ch, _), advance in zip(_styled_lines(part["text"])[0], part["advances"][0]):
                letters.append((ch, offset, advance))
                offset += advance
        sampled = _sample_styles((0, 0, width, 1, [letters], ink, source[:, :1],
                                  first["shadow"], None), source, palette, tables)
        text = [sampled["text"]]
        styles = sampled["styles"]

    shadows = (source != background) & ~ink
    # Protect icons, borders and all other unexplained pixels inside
    # the proposed union, even if the two advance boxes touch.
    cast = _shift_ink(ink)
    if np.any(shadows & ~(cast | verified_shadow)):
        return False
    if clipped:
        edges = _clipped_word_edges(source, background, ink, shadows, first["shadow"])
        if edges is None:
            return False
        start, border = edges
        y = top + start
        protected = np.argwhere(border[start:bottom-top])
        if len(protected):
            first["preserved_pixels"] = protected[:, ::-1].tolist()
    bounds = [x, y, default_placement(second)["bounds"][2], bottom]
    if collision:
        first["atlas"] = sampled["atlas"]
    first.update(x=x, y=y, width=width, height=bottom-y, clip_top=y-top,
                 background=zlib.compress(bytes([bases[0][0]])*16 if flat
                                          else background.tobytes()).hex(),
                 text="".join(text), advances=[advances], styles=styles,
                 ink=_pack_mask(ink),
                 ink_palette=_pack_pixels(source[ink]),
                 source_shadow=_pack_mask(shadows),
                 source_shadow_colors=_pack_pixels(source[shadows]),
                 placement={"align": "left", "bounds": bounds}, limits=bounds.copy())
    first.pop("shadow_palette", None)
    return True


def _join_quantity_fragments(regions,pixels,palette,tables):
    for mid in regions.copy():
        if (mid.get("kind")!="fixed" or mid.get("clip_top")!=2
                or "source_shadow" not in mid or mid.get("preserved_pixels")
                or mid.get("spills") or len(mid["advances"])!=1):
            continue
        symbol=_plain_lines(_styled_lines(mid["text"]))[0]
        if not re.fullmatch(r"[ぁ-ヺ一-鿿]",symbol):
            continue
        y=mid["y"]
        last=mid["x"]+mid["width"]
        before=[r for r in regions if r["y"]==y and r["x"]+r["width"]==mid["x"] and r.get("clip_top")==1
                and r.get("kind")=="fixed" and len(r["advances"])==1 and not r.get("spills")]
        after=[r for r in regions if r["y"]==y and r["x"]==last and r.get("clip_top")==1
               and r.get("kind")=="fixed" and len(r["advances"])==1 and not r.get("spills")]
        if len(before)!=1 or len(after)!=1:
            continue
        first,tail=before[0],after[0]
        if (not all(part["atlas"]==mid["atlas"] for part in (first,tail))
                or not re.search(r"[一-鿿ぁ-ヺ]$",_plain_lines(_styled_lines(first["text"]))[0])
                or not re.match(r"^[×x][0-9０-９]+[、､，,]",_plain_lines(_styled_lines(tail["text"]))[0])
                or not any(r["y"]<y<r["y"]+r["height"] and r["x"]+r["width"]+4<first["x"]
                           for r in regions)):
            continue
        first_safe,middle_safe,tail_safe=first.copy(),mid.copy(),tail.copy()
        w=mid["width"]
        for key in ("ink","source_shadow"):
            arr=_unpack_mask(mid[key])[:16*w].reshape(16,w).copy()
            arr[:2]=False
            arr[2+mid["height"]:]=False
            shifted=np.concatenate((arr[1:],np.zeros((1,w),np.uint8)),axis=0)
            middle_safe[key]=_pack_mask(shifted)
        bg=_unpack_pixels(mid["background"]).reshape(16,-1)
        middle_safe["background"]=_pack_pixels(np.concatenate((bg[1:],bg[-1:]),axis=0))
        middle_safe["clip_top"]=1
        trial=[first_safe,middle_safe,tail_safe]
        _join_cell_runs(trial,pixels,palette,tables,material_pair=True)
        if len(trial)==1 and all(part in regions for part in (first,mid,tail)):
            regions[regions.index(first)]=trial[0]
            regions.remove(mid)
            regions.remove(tail)


def _restore_clipped_line_heads(regions, pixels, palette, tables, bearings):
    for tail in regions.copy():
        x, y = tail["x"], tail["y"]
        clip = tail.get("clip_top", 0)
        if (x < 12 or clip not in (1,2) or tail.get("kind") != "fixed"
                or tail.get("spills") or tail.get("preserved_pixels") or "source_shadow" not in tail
                or len(tail["advances"]) != 1 or tail["shadow"] is None):
            continue
        text = COLOR.sub("",tail["text"])
        prompt = re.fullmatch(r"[ぁ-ゖ][^\[\]\n]{5,60}[？?]\[[A-Za-z ]{1,10}\]",text)
        framed = (clip==2 and tail["height"]==12
                  and re.fullmatch(r"[ァ-ヺー]{2,20}[Ⅰ-ⅫＩΙ]?",text))
        if not (prompt or framed):
            continue
        top = y-clip
        if top < 0 or top+16 > len(pixels):
            continue
        left = x-12
        h = tail["height"]
        if any(r is not tail and r["x"] < x and r["x"]+r["width"] > left
               and r["y"] < y+h and y < r["y"]+r["height"] for r in regions):
            continue
        stored = zlib.decompress(bytes.fromhex(tail["background"]))
        if len(set(stored)) != 1:
            continue
        bg, shade = stored[0], tail["shadow"]
        tile = pixels[top:top+16,left:x]
        if framed:
            # A complete top/bottom pair can clip a scan band, but it is
            # not part of either glyph and must remain outside the edit.
            frame = pixels[top+1,left]
            if (frame in (bg,shade)
                    or not np.all(pixels[top+1,left:x+12] == frame)
                    or not np.all(pixels[top+14,left:x+12] == frame)):
                continue
            tile = tile.copy()
            tile[[1,14]] = bg
        ink = (tile != bg) & (tile != shade)
        cast = _cast_shadow(ink)
        protected = None
        if framed and not np.array_equal(cast,tile==shade):
            outer = np.flatnonzero(tile[:,0] != bg)
            if len(outer)==1 and left>=3:
                row = int(outer[0])
                color = int(tile[row,0])
                local = pixels[top+row-1:top+row+2,left-3:left]
                tail_colors = zlib.decompress(bytes.fromhex(tail["ink_palette"]))
                if (clip <= row < clip+h and color != shade and color not in tail_colors
                        and pixels[top+row,left-1] not in (bg,shade) and (local==color).any()
                        and not (tile[:,1:] == color).any()):
                    protected = (row,color)
                    tile[row,0] = bg
                    ink[row,0] = False
                    cast[:] = False
                    cast[1:,1:] = ink[:-1,:-1]
                    cast &= ~ink
        if ((ink|cast)[:clip].any() or (ink|cast)[clip+h:].any()
                or not np.array_equal(cast,tile==shade)):
            continue
        cols = np.flatnonzero(ink.any(axis=0))
        if not len(cols):
            continue
        key = np.packbits(ink[:,cols[0]:cols[-1]+1].T).tobytes()
        chars = {c for c,origin,advance in bearings.bridge_strokes.get(key,())
                 if re.fullmatch(r"[ァ-ヺ]" if framed else r"[ぁ-ゖ]",c)
                 and abs(origin-cols[0]) <= 1 and 11 <= advance <= 12}
        if len(chars) != 1:
            continue
        background = np.full((16,12 if protected else 1),bg,pixels.dtype)
        if protected:
            background[protected[0],0] = protected[1]
        glyph = (left,top,x,1,[[(chars.pop(),0,12)]],ink,background,shade,None)
        head = _sample_styles(glyph,pixels,palette,tables)
        head.update(y=y,height=h,clip_top=clip,kind="fixed", source_shadow=_pack_mask(cast))
        trial = [head,tail.copy()]
        _join_cell_runs(trial,pixels,palette,tables,material_pair=True,verified_prefix=True)
        if len(trial) == 1 and tail in regions:
            if protected:
                trial[0]["preserved_pixels"] = [[0,protected[0]-clip]]
            regions[regions.index(tail)] = trial[0]


def _join_clipped_quantity_prefixes(regions, pixels, palette, tables):
    for prefix in regions.copy():
        if (prefix not in regions or prefix.get("kind") != "fixed"
                or prefix.get("clip_top", 0) not in (1, 2)
                or "source_shadow" not in prefix or prefix.get("spills")
                or prefix.get("preserved_pixels") or len(prefix["advances"]) != 1):
            continue
        char = _plain_lines(_styled_lines(prefix["text"]))[0]
        if not re.fullmatch(r"[ぁ-ヺ一-鿿]", char) or prefix["advances"] != [[prefix["width"]]]:
            continue
        base = prefix["y"] - prefix["clip_top"]
        edge = prefix["x"] + prefix["width"]
        tail = [r for r in regions if r is not prefix and r.get("kind") == "fixed"
                and r["x"] == edge and r["y"] - r.get("clip_top", 0) == base
                and len(r["advances"]) == 1 and r["atlas"] == prefix["atlas"]]
        if len(tail) != 1:
            continue
        tail, = tail
        value = _plain_lines(_styled_lines(tail["text"]))[0]
        if not re.fullmatch(r"(?:[ぁ-ヺ][^×、､，,]*×[0-9]+[、､，,]){2,}", value):
            continue
        if not any(r["x"]+r["width"]+4 < prefix["x"]
                   and base < r["y"] < base+15
                   and default_placement(r)["align"] == "center" for r in regions):
            continue
        trial = [prefix.copy(), tail.copy()]
        _join_cell_runs(trial, pixels, palette, tables, material_pair=True)
        if len(trial) == 1:
            regions[regions.index(prefix)] = trial[0]
            regions.remove(tail)
            _join_completed_cell_paragraphs(regions, pixels, palette, tables, quantity_prefix=trial[0])


def _join_unruled_stat_rows(regions, a, palette, tables):
    """Keep a repeated tall table's tightly spaced stat rows in one band."""
    h,w=a.shape
    if h<max(320,2*w):
        return
    entries={}
    material_starts={}
    quantity=r"×[0-9０-９]{1,3}(?=[、､，, ]|$)"
    for r in regions:
        if (r.get("kind")=="fixed" and r["height"]==32
                and r.get("source_shadow") is not None
                and r.get("placement",{}).get("align")=="left"):
            lines=COLOR.sub("",r["text"]).split("\n")
            if len(lines)==2 and all(len(re.findall(quantity,t))>=2 for t in lines):
                material_starts[(r["x"],r["y"])]=r["placement"]["bounds"][2]
        if (r.get("kind")=="fixed" and not r.get("clip_top") and not r.get("spills")
                and not r.get("preserved_pixels") and r["height"]==16
                and r.get("shadow") is not None and len(r.get("advances",()))==1
                and r.get("placement",{}).get("align")=="left"):
            entries.setdefault((r["x"],r["y"]),[]).append(r)
    output=[]
    used=set()
    signed=r"[+\-−＋－][0-9０-９]+"
    scale=r"[×x][0-9０-９]+(?:[.．][0-9０-９]+倍?|倍)|[0-9０-９]+[%％]"
    for (x,y),items in entries.items():
        following=entries.get((x,y+16),())
        if len(items)!=1 or len(following)!=1:
            continue
        first,second=items[0],following[0]
        if id(first) in used or id(second) in used or first["shadow"]!=second["shadow"]:
            continue
        p,q=(r["placement"]["bounds"] for r in (first,second))
        if p!=[x,y,q[2],y+16] or q!=[x,y+16,p[2],y+32]:
            continue
        right=p[2]
        if not (0<=x<right<=w and right-x>=96 and 6<=y and y+38<=h):
            continue
        texts=[COLOR.sub("",r["text"]) for r in (first,second)]
        signs=[len(re.findall(signed,t)) for t in texts]
        numbers=[n+len(re.findall(scale,t)) for n,t in zip(signs,texts)]
        lead=bool(re.fullmatch(r"(?:[一-鿿]{2,12}[、､，,]){2,5}",texts[0]))
        if not (sum(signs)>=2 and (min(numbers)>=1 and sum(numbers)>=3 or lead and signs[1]>=2)):
            continue
        if any(n<2 and re.search(r"×[0-9０-９]+(?:[、､，,]|$)",t) for n,t in zip(signs,texts)):
            continue
        bg=a[y-1,right-1]
        if not np.all(a[y-6:y,x:right]==bg):
            continue
        if not np.all(a[y+32:y+38,x:right]==bg):
            # A separately proven material list may start immediately
            # after the stats. It must never be absorbed by this group.
            if (material_starts.get((x,y+32))!=right
                    or not np.all(a[y+32:y+34,x:right]==bg)):
                continue
        if any(r is not first and r is not second and r["x"]<right and x<r["x"]+r["width"]
               and r["y"]<y+32 and y<r["y"]+r["height"] for r in regions):
            continue
        width=right-x
        lines=[]
        mask=np.zeros((32,width),bool)
        for i,(r,text) in enumerate(zip((first,second),texts)):
            adv=r["advances"][0]
            rw=r["width"]
            if len(adv)!=len(text) or rw>width or sum(adv)>rw:
                break
            saved=_unpack_pixels(r["background"])
            if not np.all(saved==bg):
                break
            starts=np.r_[0,np.cumsum(adv[:-1])]
            lines.append([(c,int(u),d) for c,u,d in zip(text,starts,adv)])
            mask[i*16:i*16+16,:rw]=_unpack_mask(r["ink"], count=rw*16).reshape(16,rw)
        if len(lines)!=2:
            continue
        pixels=a[y:y+32,x:right]
        shade=first["shadow"]
        cast = _cast_shadow(mask)
        if not np.array_equal(cast,pixels==shade) or not np.all(pixels[~(cast|mask)]==bg):
            continue
        crop=(x,y,right,2,lines,mask,np.full((32,1),bg,dtype=a.dtype),shade,None)
        field=_sample_styles(crop,a,palette,tables)
        bounds=[x,y,right,y+32]
        field.update(kind="fixed",uncertain=False,
                     source_shadow=_pack_mask(cast),
                     preserve_right_margin=True,placement={"align":"left","bounds":bounds.copy()},limits=bounds)
        output.append(field)
        used.update((id(first),id(second)))
    if output:
        regions[:]=[r for r in regions if id(r) not in used]+output


def _join_completed_cell_paragraphs(regions, a, palette, tables, *, quantity_prefix=None):
    # The residual-cell pass can complete a vertically wrapped first line
    # only after the earlier paragraph linker ran.
    for first in regions.copy():
        if (first not in regions or (quantity_prefix is not None and first is not quantity_prefix)
                or not first.get("limits") or not (first.get("placement") or {}).get("bounds")):
            continue
        x=first["x"]
        clip=first.get("clip_top",0)
        word1=_plain_lines(_styled_lines(first["text"]))[0]
        materials=(first.get("kind")=="fixed" and len(first.get("advances",()))==1
                   and len(re.findall(r"×[0-9０-９]+",word1))>=2
                   and word1.endswith(("、","､","，",",")))
        if clip not in (1,2) and not materials:
            continue
        y=first["y"]-clip
        if y<0:
            continue
        spec=bool(len(word1)>=10 and word1.endswith(("、","､","，",","))
                  and len(re.findall(r"[-+][0-9０-９]+",word1))>=2)
        prose=("source_shadow" in first and re.fullmatch(r"[ぁ-ゖァ-ヺー々一-鿿。、！？]{9,}(?:[がをにのとてもで、]|だが|ため)",word1))
        if not prose and not spec and not materials:
            continue
        following = [r for r in regions if abs(r["x"]-x)<=2 and
                     ((prose and r["y"]-r.get("clip_top",0)==y+16 and r.get("placement",{}).get("align")=="center")
                      or ((spec or materials) and (r["x"]==x or (quantity_prefix is first and r["x"]==x+1))
                          and 12<=r["y"]-r.get("clip_top",0)-y<=15
                          and ("source_shadow_colors" in r or (quantity_prefix is first and "source_shadow" in r))
                          and r.get("placement",{}).get("align")=="left"))]
        if len(following) != 1:
            continue
        second = following[0]
        if not second.get("limits") or not second["placement"].get("bounds"):
            continue
        word2 = _plain_lines(_styled_lines(second["text"]))[0]
        l, _, right, _ = second["placement"]["bounds"]
        pitch=second["y"]-second.get("clip_top",0)-y
        if pitch!=16:
            span=max(first["width"],second["width"])
            right=x+span
            base=a[first["y"]:first["y"]+1,x:right]
            rail=a[second["y"]+second["height"]:second["y"]+second["height"]+3,x:right]
            signed=spec and bool(re.match(r"^[一-鿿ぁ-ヺ]{1,6}[-+][0-9０-９]+[、､，,]",word2))
            quantities=(materials and bool(re.match(r"^[一-鿿ぁ-ヺ][^、､，,]{1,20}×[0-9０-９]+[、､，,]",word2))
                        and len(re.findall(r"×[0-9０-９]+",word2))>=2)
            if (not (signed or quantities)
                    or not any(r["x"]+r["width"]+4<x and first["y"]<r["y"]<second["y"]
                               <r["y"]+r["height"]<second["y"]+second["height"] for r in regions)
                    or not rail.size or not any(np.count_nonzero(row!=base[0])*5>=span*4 for row in rail)):
                continue
        if pitch==16 and (not re.fullmatch(r"[ぁ-ゖァ-ヺー々一-鿿。、！？]{10,}", word2)
                or min(first["width"],second["width"]) < (right-l)*3//4
                or max(abs(2*r["x"]+r["width"]-l-right) for r in (first,second)) > 5):
            continue
        bottom = second["y"] + second["height"]
        if any(r is not first and r is not second and first["y"] < r["y"]+r["height"]
               and r["y"] < bottom and (pitch==16 or (r["x"]<right and x<r["x"]+r["width"]))
               for r in regions):
            continue
        matches = []
        verified = a.copy()
        for r in (first,second):
            width = r["width"]
            top = r["y"] - r.get("clip_top",0)
            values = _styled_lines(r["text"])
            if (r.get("kind") != "fixed" or len(values) != 1 or len(r["advances"]) != 1
                    or top+16 > len(a) or r.get("spills") or r.get("preserved_pixels")
                    or len(values[0]) != len(r["advances"][0])):
                break
            pos, line = 0, []
            for (ch,_), advance in zip(values[0],r["advances"][0]):
                line.append((ch,pos,advance))
                pos += advance
            ink = _unpack_mask(r["ink"])
            ink = ink[:16*width].reshape(16,width).astype(bool)
            bg = _unpack_pixels(r["background"]).reshape(16,-1)
            # Only normalise shades already mapped by the same-row joiner.
            if "source_shadow_colors" in r:
                mask = _unpack_mask(r["source_shadow"])
                mask = mask[:16*width].reshape(16,width).astype(bool)
                colors = _unpack_pixels(r["source_shadow_colors"])
                tile = verified[top:top+16,r["x"]:r["x"]+width]
                if np.any(mask & ink) or not np.array_equal(tile[mask],colors):
                    break
                tile[mask] = r["shadow"]
            item = (r["x"],top,r["x"]+width,1,[line],ink,bg,r["shadow"],"anchored")
            matches.append((item,verified,r["y"],r["y"]+r["height"],0,r["placement"],r["limits"],False))
        if len(matches) != 2:
            continue
        para = _assemble_paragraph(verified,matches,[0,1],y,pitch,
                                   protect_tail=pitch!=16,verified_source_bg=pitch!=16)
        if para is None:
            continue
        region,padded,t,b,margin,_,_,_,_ = para
        args = _sample_styles(region,padded,palette,tables)
        if "source_shadow" in args:
            width = args["width"]
            mask = _unpack_mask(args["source_shadow"])
            mask = mask[:32*width].reshape(32,width).astype(bool)
            raw = np.vstack([a[y+j*pitch:y+j*pitch+16,args["x"]:args["x"]+width] for j in range(2)])
            args["source_shadow_colors"] = _pack_pixels(raw[mask])
        bounds = [x if quantity_prefix is first else l,t,right,b]
        args.update(y=t,height=b-t,kind="fixed",placement={"align":"center" if pitch==16 else "left","bounds":bounds},limits=bounds.copy())
        if pitch!=16:
            args["row_pitch"]=pitch
            if para[5].get("_protected_tail"):
                args["preserved_pixels"]=para[5]["_protected_tail"]
        if t > y:
            args["clip_top"] = t-y
        regions[regions.index(first)] = args
        regions.remove(second)


def _recover_witnessed_vertical_columns(a, palette, bearings, prior):
    """Use exact native glyphs, cast and exposed backing to read vertical dialogue."""
    h, w = a.shape
    if not (64 <= h <= 256 and 42 <= w <= 140 and 6 <= len(prior) <= 24
            and all(q.get("kind") == "fixed" and q["height"] == 16 and not q.get("frame")
                    and not q.get("vertical") and not q.get("preserved_pixels") for q in prior)):
        return None
    top = min(q["y"] for q in prior)
    left = min(q["x"] for q in prior) - 8
    right = max(q["x"] + q["width"] for q in prior) + 2
    if not (4 <= top <= 16 and 4 <= left < right <= w - 4
            and all((q["y"] - top) % 16 == 0 for q in prior)):
        return None
    body = a[top-2:h-4, left:right]
    fill = body[:, :1]
    if (not np.all(body[:, :2] == fill) or not np.all(body[:, -2:] == fill)
            or not 2 <= len(np.unique(fill)) <= 16):
        return None
    colors = np.unique(body[body != fill])
    if not 2 <= len(colors) <= 24:
        return None
    light = palette[colors].astype(np.int16).mean(axis=1)
    order = np.argsort(light)
    shade = int(colors[order[0]])
    if light[order[1]] - light[order[0]] < 32:
        return None
    ink = (body != fill) & (body != shade)
    cast = _cast_shadow(ink)
    if not np.array_equal(cast, body == shade) or not cast.any() or (ink | cast)[:2].any():
        return None
    # The ink columns must be genuinely disjoint, separated by exposed fill.
    spans = np.flatnonzero(np.diff(np.r_[0, ink.any(0), 0])).reshape(-1, 2)
    if (len(spans) != 2 or not 9 <= spans[1, 0] - spans[0, 1] <= 32
            or not all(6 <= r-l <= 12 for l, r in spans)):
        return None

    recovered = []
    for lo, hi in reversed(spans):
        l, r = max(0, int(lo)-2), min(body.shape[1], int(hi)+3)
        marked = (ink | cast)[:, l:r]
        rows = np.flatnonzero(marked.any(1))
        if not len(rows):
            return None
        count = (int(rows[-1]) - 2) // 16 + 1
        if not 4 <= count <= 14 or 2 + 16*count > len(body):
            return None
        lines = []
        for n in range(count):
            sl = np.s_[2+16*n:18+16*n, l:r]
            tile = ink[sl]
            cols = np.flatnonzero(tile.any(0))
            if not len(cols):
                return None
            options = bearings.bridge_strokes.get(np.packbits(tile[:,cols[0]:cols[-1]+1].T).tobytes(), ())
            letters = {ch for ch, off, advance in options
                       if 0 <= int(cols[0])-off <= r-l-advance}
            if len(letters) != 1:
                return None
            lines.append([(letters.pop(), 0, r-l)])
        if sum(has_japanese_letters(line[0][0]) for line in lines) < 4:
            return None
        sl = np.s_[2:2+16*count, l:r]
        raw = body[sl]
        bounds = [left+l, top, left+r, top+16*count]
        reg = _sample_styles((0, 0, r-l, count, lines, ink[sl], fill[2:2+16*count], shade, None),
                             raw, palette, ())
        reg.update(x=bounds[0], y=top, kind="fixed", vertical=True, limits=bounds.copy(),
                   placement={"align": "center", "bounds": bounds},
                   source_shadow=_pack_mask(cast[sl]))
        recovered.append(reg)
    return recovered


def _join_vertical_cells(regions, pixels, palette, tables):
    # Use a continuous, closed narrow lane, not merely equal x coordinates.
    lanes = defaultdict(list)
    for r in regions:
        limits = r.get("limits")
        if (r.get("kind") != "fixed" or r.get("frame") or r["height"]!=16
                or r.get("clip_top") or r.get("spills") or r.get("preserved_pixels")
                or not limits or not 13 <= limits[2]-limits[0] <= 24
                or r.get("placement",{}).get("align")!="center"):
            continue
        lines = _plain_lines(_styled_lines(r["text"]))
        if len(lines)!=1 or not re.fullmatch(r"[ぁ-ゖァ-ヺ一-鿿々ー]",lines[0]):
            continue
        if r.get("advances")!=[[r["width"]]]:
            continue
        lanes[limits[0],limits[2]].append((r,lines[0]))
    for (left,right),matches in lanes.items():
        if not 1<=left<right<pixels.shape[1] or len(matches)<6:
            continue
        matches.sort(key=lambda pair: pair[0]["y"])
        ys=[r["y"] for r,_ in matches]
        if any(b-a!=16 for a,b in zip(ys,ys[1:])):
            continue
        top,bottom=ys[0],ys[-1]+16
        side=pixels[top:bottom,[left-1,right]]
        letters=''.join(ch for _,ch in matches)
        if (not np.all(side==side[0,0]) or not re.search("[ぁ-ゖァ-ヺ]",letters)
                or not re.search("[一-鿿]",letters)
                or any(abs(r["x"]*2+r["width"]-left-right)>4 for r,_ in matches)):
            continue
        group={id(r) for r,_ in matches}
        if any(id(r) not in group and r["x"]<right and r["x"]+r["width"]>left
               and r["y"]<bottom and r["y"]+r["height"]>top for r in regions):
            continue
        raw=pixels[top:bottom,left:right]
        fills,counts=np.unique(raw,return_counts=True)
        bg=fills[counts.argmax()]
        shadow=matches[0][0]["shadow"]
        if bg==side[0,0] or shadow in (None,bg,side[0,0]):
            continue
        ink=np.zeros(raw.shape,bool)
        lines=[]
        for j,(r,ch) in enumerate(matches):
            width=r["width"]; start=r["x"]-left
            if r.get("shadow")!=shadow or start<0 or start+width>raw.shape[1]:
                break
            mask=_unpack_mask(r["ink"])
            mask=mask[:16*width].reshape(16,width).astype(bool)
            ink[j*16:(j+1)*16,start:start+width]=mask
            lines.append([(ch,start,width)])
        if len(lines)!=len(matches):
            continue
        cast = _shift_ink(ink)
        if (len(np.unique(raw[ink]))!=1 or np.any(raw[ink]==bg)
                or np.any((raw!=bg) & ~ink & ~((raw==shadow)&cast))):
            continue
        cluster=_sample_styles((0,0,right-left,len(lines),lines,ink,
                               np.full((len(raw),1),bg,dtype=raw.dtype),shadow,None),
                               raw,palette,tables)
        bounds=[left,top,right,bottom]
        cluster.update(x=left,y=top,kind="fixed",placement={"align":"center","bounds":bounds},
                       limits=bounds.copy(),vertical=True)
        regions[:]=[r for r in regions if id(r) not in group]+[cluster]


def _group_framed_inline_art(a, regions, bearings):
    """Group one line of text interrupted by immutable source raster spans."""
    if not (bearings is not None and 19<=len(a)<=28 and len(regions)==2):
        return
    parts=sorted(regions,key=lambda r:r["x"])
    first,last=parts
    y=first["y"]
    if (y<2 or y+17>=len(a)
            or any(r.get("kind")!="fixed" or r["y"]!=y or r["height"]!=16
                   or r.get("clip_top") or r.get("preserved_pixels") or r.get("spills")
                   or len(r["advances"])!=1 for r in parts)):
        return
    if not _plain_lines(_styled_lines(last["text"]))[0].endswith(("。","！","？",".","!","?")):
        return
    raw_base=[zlib.decompress(bytes.fromhex(r["background"])) for r in parts]
    if any(len(set(b))!=1 for b in raw_base) or raw_base[0][0]!=raw_base[1][0]:
        return
    bg=raw_base[0][0]
    shadow=first["shadow"]
    if shadow is None or shadow==bg or last["shadow"]!=shadow or first["atlas"]!=last["atlas"]:
        return
    p0,p1=first["x"],last["x"]
    e0,e1=p0+first["width"],p1+last["width"]
    strip=a[y:y+16]
    rails=np.flatnonzero((strip!=bg).all(axis=0))
    before=rails[rails<p0]; after=rails[rails>=e1]
    if not len(before) or not len(after):
        return
    l,r=int(before[-1]+1),int(after[0])
    if not (l<p0<e0<p1<e1<=r) or r-l<100:
        return
    top,bottom=a[y-1,l:r],a[y+17,l:r]
    if (not np.all(top==top[0]) or not np.all(bottom==top[0])
            or top[0]==bg or np.any(strip[:,e1:r]!=bg)):
        return
    combined=_compose_inline_line(a,parts,l,r,((l,p0),(e0,p1)),bg,bearings)
    if combined is not None:
        regions[:]=[combined]


def _join_offset_list_fragments(a, regions, bearings):
    for left in regions.copy():
        value = COLOR.sub("",left["text"])
        if (left not in regions or not re.fullmatch(r"[・･](?:[ァ-ヺーα-ωⅠ-Ⅳ]+[、､]){2,}",value)):
            continue
        edge=left["x"]+left["width"]
        for right in regions:
            continuation=COLOR.sub("",right["text"])
            x,y=right["x"],right["y"]
            gap=x-edge
            if (not 0<=gap<=3 or not 0<left["y"]-y<=2
                    or not re.fullmatch(r"[ァ-ヺーα-ωⅠ-Ⅳ]+(?:[、､][ァ-ヺーα-ωⅠ-Ⅳ]+)+",continuation)
                    or left["atlas"]!=right["atlas"] or left["shadow"]!=right["shadow"]
                    or left["shadow"] is None or any(z["height"]!=16 or z.get("clip_top")
                           or len(z["advances"])!=1 or z.get("spills") or z.get("preserved_pixels")
                           or z.get("inline_art") or default_placement(z)["align"]!="left" for z in (left,right))):
                continue
            l,r=left["x"],x+right["width"]
            colors=set(zlib.decompress(bytes.fromhex(left["background"])))
            if len(colors)!=1 or set(zlib.decompress(bytes.fromhex(right["background"])))!=colors:
                continue
            bg,=colors
            if any(z is not left and z is not right
                   and z["x"]<r and l<z["x"]+z["width"] and z["y"]<y+16 and y<z["y"]+z["height"]
                   and np.any(a[max(y,z["y"]):min(y+16,z["y"]+z["height"]),
                                max(l,z["x"]):min(r,z["x"]+z["width"])]!=bg) for z in regions):
                continue
            if not np.all(a[y:y+16,edge:x]==bg) or not np.all(a[y+16:left["y"]+16,l:edge]==bg):
                continue
            w=left["width"]
            ink=_unpack_mask(left["ink"], count=16*w).reshape(16,w)
            offset=left["y"]-y
            shifted=np.pad(ink,((offset,0),(0,gap)))[:16]
            adv=left["advances"][0].copy()
            adv[-1]+=gap
            first={**left,"y":y,"width":w+gap,"advances":[adv], "ink":_pack_mask(shifted)}
            joined=_compose_inline_line(a,[first,right],l,r,(),bg,bearings)
            if joined:
                joined.pop("inline_art",None)
                regions[regions.index(left)]=joined
                regions.remove(right)
                break


def _compose_inline_line(a, parts, l, r, gaps, bg, bearings):
    first=parts[0]
    y=first["y"]
    shadow=first["shadow"]
    strip=a[y:y+16]
    source=strip[:,l:r]
    ink=np.zeros_like(source,dtype=bool)
    shades=np.zeros_like(ink)
    styles={}
    for reg in parts:
        off=reg["x"]-l
        w=reg["width"]
        cell=source[:,off:off+w]
        raw=zlib.decompress(bytes.fromhex(reg["ink"]))
        k=np.unpackbits(np.frombuffer(raw,np.uint8))[:16*w].reshape(16,w).astype(bool)
        dark=((cell==shadow)&~k)
        if np.any((cell!=bg)&~(k|dark)) or np.any(k & (cell==bg)):
            return
        ink[:,off:off+w]=k
        shades[:,off:off+w]=dark
        for key,value in reg["styles"].items():
            if key in styles and styles[key]!=value:
                return
            styles[key]=value
    sprites=[]
    for start,edge in gaps:
        if not 8<=edge-start<=18:
            return
        block=strip[:,start:edge]
        opaque=block!=bg
        fg=opaque&(block!=shadow)
        yy,xx=np.nonzero(fg)
        if not (len(yy)>=9 and int(np.ptp(yy))>=6 and int(np.ptp(xx))>=5
                and len(np.unique(block[fg]))<=4):
            return
        k=np.packbits(fg[:,xx.min():xx.max()+1].T).tobytes()
        if bearings.bridge_strokes.get(k) or _spaced_line(fg,bearings.bridge_strokes,compact=True):
            return
        if np.any(opaque[[0,-1]]):
            return
        sprites.append([start-l,edge-start])
        ink[:,start-l:edge-l]=opaque
    if not np.array_equal(source!=bg,ink|shades):
        return
    words,advances=[],[]
    source_pieces=[(l+offset,[span],f"⟦{n+1}⟧") for n,(offset,span) in enumerate(sprites)]
    for part in parts:
        widths=part["advances"][0]
        if sum(widths)!=part["width"]:
            return
        source_pieces.append((part["x"],widths,part["text"]))
    cur=l
    for x,widths,word in sorted(source_pieces):
        if x!=cur:
            return
        cur+=sum(widths)
        words.append(word)
        advances.extend(widths)
    bounds=[l,y,r,y+16]
    output={**first,"x":l,"width":r-l,"text":"".join(words),"advances":[advances],
            "background":zlib.compress(bytes([bg])*16).hex(),
            "ink":_pack_mask(ink),
            "ink_palette":_pack_pixels(source[ink]),
            "source_shadow":_pack_mask(shades),
            "styles":styles,"placement":{"align":"left","bounds":bounds},
            "limits":bounds.copy(),"inline_art":sprites}
    output.pop("shadow_palette",None)
    output.pop("source_shadow_colors",None)
    return output


def _group_inline_marks_in_repeated_stats(a, regions, bearings):
    if bearings is None or len(a)<384 or len(regions)<24:
        return
    rows=defaultdict(list)
    columns=Counter()
    for r in regions:
        if (r.get("kind")=="fixed" and r["height"]==16 and not r.get("clip_top")
                and not r.get("preserved_pixels") and not r.get("spills")
                and len(r["advances"])==1 and not r.get("inline_art")
                and r.get("placement",{}).get("align")=="left"):
            rows[r["y"]].append(r)
            columns[r["x"]]+=1
    for y,parts in rows.items():
        if len(parts)!=2:
            continue
        first,last=sorted(parts,key=lambda r:r["x"])
        previous=rows.get(y-16,())
        if (columns[first["x"]]<8 or len(previous)!=1 or previous[0]["x"]!=first["x"]
                or last["shadow"]!=first["shadow"] or last["atlas"]!=first["atlas"]):
            continue
        heading=_plain_lines(_styled_lines(previous[0]["text"]))[0]
        lhs=_plain_lines(_styled_lines(first["text"]))[0]
        rhs=_plain_lines(_styled_lines(last["text"]))[0]
        if (not re.fullmatch(r"[ぁ-ヺ一-鿿ー]{3,14}",heading)
                or len(re.findall(r"[-−+][0-9]{2,}",lhs))<2
                or not re.search(r"[-−+][0-9]{2,}$",lhs)
                or not re.match(r"^[ぁ-ヺ一-鿿ー]{1,6}[-−+][0-9]{2,}",rhs)):
            continue
        x=first["x"]
        e=first["x"]+first["width"]
        end=last["x"]+last["width"]
        if not 8<=last["x"]-e<=16 or not 120<=end-x<=400:
            continue
        raw=[zlib.decompress(bytes.fromhex(q["background"])) for q in (first,last)]
        if any(len(set(b))!=1 for b in raw) or raw[0][0]!=raw[1][0]:
            continue
        bg=raw[0][0]
        if first["shadow"] in (None,bg):
            continue
        # Additional translation width is available only across proven flat fill.
        empty=np.all(a[y:y+16,end:]==bg,axis=0)
        active=np.flatnonzero(~empty)
        r=min(a.shape[1],end+int(active[0]) if len(active) else a.shape[1])
        # Preserve the table's outside margin but use the rest of this
        # row if it is explicitly proven blank by the source raster.
        r=max(end,min(r,a.shape[1]-min(x,16)))
        combined=_compose_inline_line(a,(first,last),x,r,((e,last["x"]),),bg,bearings)
        if combined is not None:
            regions[regions.index(first)]=combined
            regions.remove(last)


def _restore_witnessed_inline_cell_rows(a, palette, tables, bearings, regions, *, slot_width=6):
    """Keep one unproved narrow cell as source art, between exactly read spans."""
    h,w=a.shape
    minimum=58 if slot_width==12 else 72
    if not (minimum<=h<=176 and 144<=w<=320 and 1<=len(regions)<=10):
        return regions
    anchors=[r for r in regions if r.get("kind")=="fixed" and r["height"]==16
             and not r.get("clip_top") and not r.get("uncertain") and r.get("limits")
             and r.get("shadow") is not None and len(r.get("advances",()))==1]
    restored=[]
    for top,anchor in sorted(((r["y"]+d,r) for r in anchors for d in (-16,16)),key=lambda z:z[0]):
        l,_,r,_=anchor["limits"]
        if (top<8 or top+16>=h or not 2<=l<=8 or not 2<=w-r<=8
                or not 4<=anchor["x"]<=15
                or any(o["y"]<top+16 and o["y"]+o["height"]>top for o in regions+restored)):
            continue
        lane=a[top:top+16,l:r]
        bg=lane[:,:1]
        shade=anchor["shadow"]
        if not ((lane[:,:3]==bg).all() and (lane[:,-3:]==bg).all()):
            continue
        ink=(lane!=bg)&(lane!=shade)
        cast = _cast_shadow(ink)
        pen=np.unique(lane[ink])
        if (not 3<=len(pen)<=12 or palette[pen].min()<75 or not np.array_equal(cast,lane==shade)
                or np.any(lane[cast]==np.broadcast_to(bg,lane.shape)[cast])
                or _spaced_line(ink,bearings.strokes,compact=True)):
            continue
        anchor_bg=a[anchor["y"]:anchor["y"]+16,l:l+1]
        anchor_lane=a[anchor["y"]:anchor["y"]+16,l:r]
        anchor_ink=(anchor_lane!=anchor_bg)&(anchor_lane!=shade)
        if not set(pen)<=set(np.unique(anchor_lane[anchor_ink])):
            continue
        readings=[]
        for x in range(14,r-l-44):
            if ink[:,x-1].any() or ink[:,x+slot_width-1].any():
                continue
            q=ink[:,x:x+slot_width]
            if (not 2*slot_width<=q.sum()<=(34 if slot_width==6 else 84) or not q[:,0].any() or q[[0,-1]].any()
                    or cast[:,x].any() or cast[:,x+slot_width].any()):
                continue
            right_ink=int(np.flatnonzero(q.any(0))[-1])+1
            if np.packbits(q[:,:right_ink].T,axis=1).tobytes() in bearings.strokes:
                continue
            right=_spaced_line(ink[:,x+slot_width:],bearings.strokes,compact=True)
            if not right or right[0] or sum(has_japanese_letters(c) for c,_,_ in right[1])<4:
                continue
            left=_spaced_line(ink[:,:x],bearings.strokes,compact=True)
            if not left:
                origin=x-12
                if abs(l+origin-anchor["x"])>2 or np.any(ink[:,:origin]):
                    continue
                cell=ink[:,origin:x]
                columns=np.flatnonzero(cell.any(0))
                if not len(columns):
                    continue
                b,e=int(columns[0]),int(columns[-1])+1
                key=np.packbits(cell[:,b:e].T,axis=1).tobytes()
                defs={c for c,bearing,adv in bearings.strokes.get(key,()) if bearing==b and adv==12}
                if len(defs)!=1 or not has_japanese_letters(next(iter(defs))):
                    continue
                left=(origin,[(next(iter(defs)),0,12)])
            start,prefix=left
            if (abs(l+start-anchor["x"])>2 or start+prefix[-1][1]+prefix[-1][2]!=x):
                continue
            seq=prefix+[(chr(0xE000),x-start,slot_width)]+[(c,k+x+slot_width-start,v) for c,k,v in right[1]]
            readings.append((start,x,seq))
            if len(readings)>1:
                break
        if len(readings)!=1:
            continue
        start,x,line=readings[0]
        end=max(start+line[-1][1]+line[-1][2],int(np.flatnonzero((ink|cast).any(0))[-1])+1)
        if end>r-l:
            continue
        ink[:,x:x+slot_width]|=cast[:,x:x+slot_width]
        cast[:,x:x+slot_width]=False
        bounds=[l+start,top,r,top+16]
        row=_small_bitmap_region(a,palette,tables,_sample_styles,l+start,top,end-start,16,
                   ink[:,start:end],bg,line,shade,12,bounds,"left",cast[:,start:end])
        row.pop("font_size",None)
        row.update(inline_art=[[x-start,slot_width]],text=row["text"].replace(chr(0xE000),"\u27e61\u27e7"))
        # Token styling is never a new source color for the translated text.
        tags=COLOR.findall(row["text"])
        if not tags:
            continue
        row["source_default_style"]=tags[0]
        restored.append(row)
    return regions+restored


def _inline_fragments_match(tile, row, parts, *, x=0):
    y=row["y"]
    if not 2<=len(parts)<=8:
        return False
    if any(r["x"]<x+row["x"] or r["x"]+r["width"]>x+row["x"]+row["width"]
           or r["y"]<y or r["y"]+r["height"]>y+16 or r.get("frame")
           or r.get("preserved_pixels") or r.get("kind")!="fixed"
           or not r.get("clip_top") or r.get("shadow")!=row["shadow"]
           or not r.get("ink") for r in parts):
        return False
    bg=tile[y:y+16,3:4]
    for r in parts:
        k=r["width"]
        o=_unpack_mask(r["ink"], count=16*k).reshape(16,k)
        clip=r["clip_top"]
        top=r["y"]-y
        hh=r["height"]
        raw=tile[r["y"]:r["y"]+hh,r["x"]-x:r["x"]-x+k]
        if clip+hh>16 or np.any(o[clip:clip+hh] & ((raw==bg[top:top+hh])|(raw==row["shadow"]))):
            return False
    return True


def _restore_inline_cells_in_flat_cards(a, palette, tables, bearings, regions):
    h,w=a.shape
    if not (58<=h<=72 and 144<=w<=320 and 4<=len(regions)<=10):
        return regions
    anchors=[r for r in regions if r.get("kind")=="fixed" and r["height"]==16
             and r.get("shadow") is not None and not r.get("uncertain") and not r.get("clip_top")]
    if (len(anchors)!=2 or anchors[0]["x"]!=anchors[1]["x"]
            or abs(anchors[0]["y"]-anchors[1]["y"])!=32):
        return regions
    y=(anchors[0]["y"]+anchors[1]["y"])//2
    if not ((a[:,0:4]==a[0,0]).all() and (a[:,-4:]==a[0,0]).all()):
        return regions
    local=[dict(r,limits=[3,r["y"],w-3,r["y"]+16]) for r in anchors]
    for row in _restore_witnessed_inline_cell_rows(a,palette,tables,bearings,local,slot_width=12)[len(local):]:
        parts=[r for r in regions if r["y"]<y+16 and r["y"]+r["height"]>y]
        if row["y"]==y and _inline_fragments_match(a,row,parts):
            return [r for r in regions if r not in parts]+[row]
    return regions


def _restore_inline_cells_in_native_strips(a, palette, tables, bearings, regions):
    """Recover a broken row only within independently witnessed viewport lanes."""
    h,w=a.shape
    if not (72<=h<=96 and w%320==0 and 3<=w//320<=12):
        return regions
    native=[r for r in regions if r.get("kind")=="fixed" and r["height"]==16
            and not r.get("clip_top") and not r.get("uncertain") and r.get("limits")
            and r.get("shadow") is not None and r["x"]%320==8
            and r["x"]%320+r["width"]<=316]
    if len({r["x"]//320 for r in native})<3:
        return regions
    removed=set()
    restored=[]
    for x in range(0,w,320):
        anchors=[r for r in native if x<=r["x"]<x+320]
        if not any(r["y"]+16==s["y"] for r in anchors for s in anchors):
            continue
        tile=a[:,x:x+320]
        local=[dict(r,x=r["x"]-x,limits=[3,r["y"],317,r["y"]+16]) for r in anchors]
        for row in _restore_witnessed_inline_cell_rows(tile,palette,tables,bearings,local)[len(local):]:
            y=row["y"]
            parts=[r for r in regions if r["x"]<x+320 and r["x"]+r["width"]>x
                   and r["y"]<y+16 and r["y"]+r["height"]>y]
            if _inline_fragments_match(tile,row,parts,x=x):
                row["x"]+=x
                row["limits"]=[v+d for v,d in zip(row["limits"],(x,0,x,0))]
                row["placement"]["bounds"]=row["limits"].copy()
                removed.update(map(id,parts))
                restored.append(row)
    return [r for r in regions if id(r) not in removed]+restored if restored else regions
