"""Identify frame edges, illustration strokes and desktop controls."""

import re
import unicodedata
import zlib
from collections import Counter, defaultdict, deque

import numpy as np

from core.engines.rm_small_text import _region as _small_bitmap_region
from core.engines.rm_small_text import cardinal_outline
from core.utils.text_processing import has_japanese_letters

from .bitmap import (
    COLOR,
    _cast_shadow,
    _geometry,
    _indexed,
    _ink_edges,
    _ink_runs,
    _pack_mask,
    _pack_pixels,
    _palette,
    _sample_styles,
    _spaced_line,
    _unpack_mask,
    _unpack_pixels,
    load_image,
)


def _partial_outlined_artwork(r, pixels, palette):
    """Do not mistake part of a complete bright outline for a drop shadow."""
    shade = r.get("shadow")
    x, y, w, h = _geometry(r)
    if (palette is None or shade is None or r.get("outline") or "ink_palette" not in r or not 9<=h<=14
            or not 18<=w<=144 or y<1 or y+h>=pixels.shape[0] or palette[shade].min()<215):
        return False
    colors = set(zlib.decompress(bytes.fromhex(r["ink_palette"])))
    if len(colors)!=1:
        return False
    ink = colors.pop()
    if int(palette[shade].min()) - int(palette[ink].max()) < 72:
        return False
    def outlined(l,r):
        slab = pixels[y-1:y+h+1,l:r]
        form = slab == ink
        halo = cardinal_outline(form)
        return (form, halo.sum()>=24 and 100*np.count_nonzero((slab==shade)&halo)>=96*halo.sum())
    _, intact = outlined(x,x+w)
    if not intact:
        return False
    for l,r,side in ((max(x-18,0),x,"left"),(x+w,min(x+w+18,pixels.shape[1]),"right")):
        if r-l<10:
            continue
        form, joins = outlined(l,r)
        occupied = np.flatnonzero(form.any(0))
        if joins and len(occupied)>=5 and form.sum()>=18:
            if (side=="left" and occupied[-1]>=r-l-6) or (side=="right" and occupied[0]<=5):
                return True
    return False


def _continuous_border_rule(pixels, x, y, right, bottom, ink, text):
    # A shaded edge may be decoded as dots and dashes from a single stroke.
    # Require its fully owned row to continue unchanged in the original,
    # at least one font cell beyond the guessed box and up to the image edge.
    if (ink.any(axis=1).sum() > 3 or not
            all(c in "\u4e00\u2015\u30fc\u30fb.\uff0e\uff65" or "\u2500" <= c <= "\u257f" for c in text)):
        return False
    width = pixels.shape[1]
    for left, end in ((x - 12, right), (x, right + 12)):
        if 0 <= left and end <= width and (left == 0 or end == width):
            edge = pixels[y:bottom, left:end]
            if np.any(np.all(edge == edge[:, :1], axis=1) & ink.all(axis=1)):
                return True
    return False


def _clipped_inset_fragment(r, pixels, text):
    # A shallow uncertain match can borrow its edge bars from the screenshot.
    # Two bevel rails delimit the real field independently of the decoded box.
    x, y, w, h = _geometry(r)
    bars = "|\u2502\u2503\uff5c"
    if (not 8 <= h <= 14 or len(text) < 2 or not any(c.isalnum() for c in text)
            or (text[0] not in bars and text[-1] not in bars)):
        return False
    height, width = pixels.shape
    for anchor in {x + min(w-1, n) for n in (8, 12, w//2)}:
        colors, counts = np.unique(pixels[y:y+h, anchor], return_counts=True)
        face = colors[counts.argmax()]

        def rails(start, stop):
            for yy in range(start, stop):
                row = pixels[yy]
                color = row[anchor]
                if color == face:
                    continue
                left = np.flatnonzero(row[:anchor] != color)
                right = np.flatnonzero(row[anchor+1:] != color)
                l = left[-1] + 1 if len(left) else 0
                b = right[0] + anchor + 1 if len(right) else width
                if b-l >= 2*h:
                    yield yy, l, b, color

        lower = list(rails(y+h, min(height, y+h+6)))
        for top, l0, b0, upper_color in rails(max(0, y-5), y):
            for bottom, l1, b1, lower_color in lower:
                if upper_color == lower_color or abs(l0-l1) > 2 or abs(b0-b1) > 2:
                    continue
                l, b = max(l0, l1), min(b0, b1)
                walls = []
                if l-x >= 2 and text[0] in bars:
                    walls.append(l-1)
                if x+w-b >= 2 and b+1 < width and text[-1] in bars:
                    walls.append(b+1)
                if not any(np.all(pixels[top:bottom+1, col] == pixels[top, col]) for col in walls):
                    continue
                ink = pixels[y:y+h, l:b] != face
                marks = int(ink.sum())
                # A box that crosses a real wall and misses a large part of
                # the same printed row is not a complete target-font label.
                if not 8 <= marks <= .37 * ink.size:
                    continue
                outside = ink[:, :max(0, x-l)].sum() + ink[:, max(0, x+w-l):].sum()
                if 3*int(outside) >= marks:
                    return True
    return False


def _desktop_spin_control(gray, pixels, x, y, w, h):
    # Require a recessed input under the label plus two actual mirrored
    # spinner triangles on its right. The text itself is not used as evidence.
    center = x + w//2
    top = y+h
    for yy in range(max(y,top-4),min(top+5,pixels.shape[0]-20)):
        rail = gray[pixels[yy]]
        if rail[center] != 160 or gray[pixels[yy+1,center]] != 105:
            continue
        left = np.flatnonzero(rail[:center]!=160)
        right = np.flatnonzero(rail[center:]!=160)
        l = int(left[-1])+1 if len(left) else 0
        r = center+int(right[0]) if len(right) else len(rail)
        if not 40 <= r-l <= 160 or not (gray[pixels[yy+1,l+1:r-1]]==105).all():
            continue
        bottom = gray[pixels[yy+18:yy+20,l+1:r]]
        if not (((bottom[0]>=226)&(bottom[0]<=227)).all() and (bottom[1]==255).all()):
            continue
        a = gray[pixels[yy+4:yy+15,(l+r)//2:r-2]]
        for ink in (0,109):
            for start in np.flatnonzero(a[0]==ink):
                if start<2 or start+3>a.shape[1]:
                    continue
                up = a[:3,start-2:start+3]
                down = a[-3:,start-2:start+3]
                tip = np.array([[240,240,ink,240,240],[240,ink,ink,ink,240],[ink]*5])
                if np.array_equal(up,tip) and np.array_equal(down,tip[::-1]):
                    return True
    return False


def _desktop_table_cell(gray,pixels,x,y,w,h):
    # A desktop list header has adjacent beveled buttons, even if the
    # right/bottom part of the original list was clipped by the screenshot.
    cx=x+w//2
    start = max(0,y-72)
    stop = min(y+1,pixels.shape[0]-20)
    col = gray[pixels[start:stop+1,cx]]
    for t in (np.flatnonzero((col[:-1]==160)&(col[1:]==105))+start):
        row=gray[pixels[t]]
        li=np.flatnonzero(row[:cx]!=160)
        ri=np.flatnonzero(row[cx:]!=160)
        l=int(li[-1])+1 if len(li) else 0
        r=cx+int(ri[0]) if len(ri) else len(row)
        if r-l<128 or x<l+2 or x+w>r:
            continue
        end=t+16
        if y<t+2 or y==end:
            continue
        if (not (gray[pixels[t+1:end+1,l]]==160).all()
                or not (gray[pixels[t+1:end+1,l+1]]==105).all()
                or not (gray[pixels[end+1:end+3,l+2:r]]==255).all()):
            continue
        header=gray[pixels[t+2:end,l+2:r]]
        seams=np.flatnonzero(((header[:,:-1]==160)&(header[:,1:]==255)).all(0))
        if not ((seams>=32) & (seams<=header.shape[1]-24)).any():
            continue
        if y>=end+1 and not ((gray[pixels[end+1:min(y+h,pixels.shape[0]),l:l+2]]==[160,105]).all()):
            continue
        src=gray[pixels[y:y+h,x:x+w]]
        face=240 if y<end else 255
        if 2*np.count_nonzero(src==face)>=src.size and not (src<0).any():
            return True
    return False


def _desktop_stacked_checkboxes(gray,pixels,x,y,w,h):
    left,top=max(0,x-61),max(0,y-29)
    view=gray[pixels[top:y+40,left:x+w]]
    H=view.shape[0]
    x,y=x-left,y-top

    def bordered(cx,yy):
        if yy<0 or yy+11>H:
            return False
        v=view[yy:yy+11,cx:cx+11]
        return ((v[[0,-1]]==160).all() and (v[:,[0,-1]]==160).all()
                and np.isin(v[1:-1,1:-1],(0,255)).all()
                and (v[1:-1,1:-1]==255).sum()>=42)

    if (view[y:y+h,x:x+w]==255).mean()<.57:
        return False
    for yy in range(max(0,y-5),min(H-10,y+6)):
        for cx in range(max(3,x-58),x-11):
            if view[yy,cx]!=160 or not bordered(cx,yy):
                continue
            if not (view[yy:yy+11,cx-3:cx]==[160,105,255]).all():
                continue
            if sum(bordered(cx,yy+12*d) for d in (-2,-1,1,2))>=2:
                return True
    return False


def _desktop_checkbox_field_row(gray, pixels, x, y, w, h):
    # Require an actual recessed checkbox and a matching sibling row with
    # the same adjacent input well; a gray palette or a square is not enough.
    left, top = max(0, x-30), max(0, y-66)
    view = gray[pixels[top:y+72, left:x+w+242]]
    x, y = x-left, y-top
    if (view[y:y+h, x:x+w] == 240).mean() < .57:
        return False

    def checkbox(a, b):
        m = view[b:b+13, a:a+13]
        return (m.shape == (13,13) and (m[0,:12] == 160).all()
                and (m[:-1,0] == 160).all() and (m[-1] == 255).all()
                and (m[:,-1] == 255).all() and (m[1,1:11] == 105).all()
                and (m[2:11,1] == 105).all() and (m[2:11,2:11] == 255).all()
                and np.isin(m[1:12,11], (226,227)).all()
                and np.isin(m[11,1:12], (226,227)).all())

    def input_width(a, b):
        m = view[b-4:b+16, a:]
        if m.shape[0] != 20 or m.shape[1] < 48 or m[0,0] != 160:
            return 0
        stop = np.flatnonzero(m[0] != 160)
        i = int(stop[0]) if len(stop) else 0
        if (48 <= i <= 236 and (m[:,i] == 255).all()
                and (m[:19,0] == 160).all() and (m[1,1:i-1] == 105).all()
                and (m[1:18,1] == 105).all() and (m[18,1:i] == 227).all()
                and (m[19,:i] == 255).all()):
            return i
        return 0

    for b in range(max(4,y-3), min(len(view)-15,y+5)):
        for a in range(max(0,x-30), x-12):
            if view[b,a] != 160 or not checkbox(a,b):
                continue
            for c in range(x+w+5, min(x+w+138, view.shape[1]-48)):
                width = input_width(c,b)
                if width and any(18 <= abs(t-b) <= 60 and view[t,a] == 160
                                 and checkbox(a,t) and input_width(c,t) == width
                                 for t in range(4,len(view)-15)):
                    return True
    return False


def _desktop_radio_pair(gray,pixels,x,y,w,h):
    left,top=max(0,x-24),max(0,y-30)
    view=gray[pixels[top:y+39,left:x+w]]
    x,y=x-left,y-top
    local=view[y:y+h,x:x+w]
    if (local==240).mean()<.55:
        return False

    def icon(xx,yy):
        a=view[yy:yy+12,xx:xx+12]
        if a.shape!=(12,12) or not np.isin(a,(0,105,160,240,255,226,227)).all():
            return None
        if ((a[0]==160).sum()!=4 or (a[-1]==255).sum()!=4
                or not (a[0,[0,-1]]==240).all() or not (a[-1,[0,-1]]==240).all()
                or (a==255).sum()<30 or not (a==105).any()):
            return None
        ink=a==0
        if ink[:, :3].any() or ink[:, 9:].any() or ink[:3].any() or ink[9:].any():
            return None
        return np.where(ink,255,a),int(ink.sum())

    for xx in range(max(0,x-24),x-12):
        for yy in range(max(0,y-2),y+5):
            current=icon(xx,yy)
            if current is None:
                continue
            for step in (-20,20,-18,18,-22,22):
                if yy+step<0:continue
                apart=icon(xx,yy+step)
                if apart and np.array_equal(apart[0],current[0]) and sorted((apart[1],current[1]))==[0,12]:
                    return True
    return False


def _desktop_disabled_button(gray,pixels,x,y,w,h):
    left,top=max(0,x-235),max(0,y-10)
    view=gray[pixels[top:y+h+13,left:x+w+235]]
    x,y=x-left,y-top
    W=view.shape[1]
    for yy in range(max(0,y-8),y):
        if yy+25>len(view):
            break
        visible=view[yy]==255
        ranges=_ink_runs(visible)
        for l,r in ranges:
            if not 44<=r-l<=110 or not l+3<=x<x+w<=r-3:
                continue
            def edges(a,b):
                return (b<W and (view[yy+1,a+1:b-1]==227).all()
                        and (view[yy+23,a+1:b]==160).all()
                        and (view[yy+24,a:b+1]==105).all()
                        and (view[yy+1:yy+24,b-1]==160).all()
                        and (view[yy:yy+25,b]==105).all())
            if not edges(l,r) or not any(b-a==r-l and (b<l or r<a) and edges(a,b) for a,b in ranges):
                continue
            face=view[y:min(y+h,yy+23),x:x+w]
            if (face.size and (face==240).mean()>=.50 and (face==160).any()
                    and np.isin(face,(160,240,255)).all()):
                return True
    return False


def _desktop_disabled_field_suffix(gray,pixels,x,y,w,h):
    face = gray[pixels[y:y+h,x:x+w]]
    if ((face==240).mean()<.45 or not (face==160).any()
            or not (face==255).any() or not np.isin(face,(160,240,255)).all()):
        return False
    # A disabled suffix must hug a real input well with a matching
    # duplicate button elsewhere, not just share its background color.
    left,top = max(0,x-344),max(0,y-90)
    a = gray[pixels[top:y+112,left:x+154]]
    x,y = x-left,y-top

    def seal(t,r):
        if r<35 or not (a[t:t+20,r]==255).all():
            return None
        start = np.flatnonzero(a[t,max(0,r-237):r]!=160)
        l = max(0,r-237)+(int(start[-1])+1 if len(start) else 0)
        m = a[t:t+20,l:r]
        if (not 35<=r-l<=236 or not (m[:19,0]==160).all()
                or not (m[1,1:-1]==105).all() or not (m[1:18,1]==105).all()
                or not (m[1:19,-1]==227).all()
                or not (m[18,1:]==227).all() or not (m[19]==255).all()):
            return None
        tail = m[:,-28:]
        if ((tail[2:18,3:-3]==255).sum()<14 or (tail[2:18,3:-3]==105).sum()<8):
            return None
        return tail

    for t in range(max(0,y-4),min(len(a)-19,y+1)):
        for r in range(max(35,x-20),x-5):
            if a[t,r]!=255 or a[t,r-1]!=160:
                continue
            terminal = seal(t,r)
            if terminal is None:
                continue
            l,e = max(35,r-117),min(a.shape[1],r+118)
            for b,c in np.argwhere((a[:-19,l:e]==255)&(a[:-19,l-1:e-1]==160)):
                c += l
                if abs(b-t)>84 or (abs(b-t)<19 and abs(c-r)<35):
                    continue
                other = seal(b,c)
                if other is not None and np.array_equal(other,terminal):
                    return True
    return False


def _recessed_control(gray, pixels, x, y, w, h, white, clipped):
    """A white text field can contain authored text. A selector also has a gray button."""
    above = max(0, y-128)
    band = gray[pixels[above:y+2, x:x+w-2]]
    tops = np.flatnonzero((band[:-1] == 160).all(1) & (band[1:] == 105).all(1)) + above
    for top in tops:
        if top >= y-3:
            below = gray[pixels[y+h:y+h+6, x:x+w-2]]
            ends = np.flatnonzero((np.isin(below[:-1], (226, 227)) & (below[1:] == 255)).all(1))
            if not len(ends):
                continue
            # Follow the entire rail, including the area beyond the last glyph.
            rail = gray[pixels[top]]
            left = np.flatnonzero(rail[:x] != 160)
            right = np.flatnonzero(rail[x:] != 160)
            start = int(left[-1])+3 if len(left) else 0
            stop = x+int(right[0])-1 if len(right) else len(rail)
            body = gray[pixels[top+2:y+h+ends[0], start:stop]]
            return not (white and start <= x and x+w <= stop and np.isin(body, (0, 255)).all())
        # A cropped list has a vertical rail continuing up to the header.
        if white and clipped and h <= 14 and y-top >= 24:
            wall = gray[pixels[top+2:y+h, max(0, x-8):x]]
            if wall.shape[1] >= 3 and ((wall[:, :-2] == 160).all(0)
                    & (wall[:, 1:-1] == 105).all(0) & (wall[:, 2:] == 255).all(0)).any():
                return True
    return False


def _editor_dialog_fragment(r, pixels, palette):
    # Classic desktop controls have paired bevels that are independent of
    # the text. Require the chrome plus an uncertain black bitmap reading.
    if palette is None or not r.get("uncertain") or r.get("kind") != "fixed":
        return False
    black = r["text"].startswith(r"\C[#000000]")
    disabled=r["text"].startswith((r"\C[#A0A0A0]",r"\C[#9F9F9F]"))
    if not (black or disabled) or r.get("outline"):
        return False
    x, y, w, h = _geometry(r)
    if not (x >= 3 and (12 if disabled else 20) <= w and 10 <= h <= 16):
        return False
    palette = np.asarray(palette, dtype=np.int16)
    gray = np.where((palette == palette[:, :1]).all(axis=1), palette[:,0], -1)
    tones = set(gray)
    canonical = {105,160,240}
    alternate = {104,159,239}
    if not {0,255} <= tones:
        return False
    if not canonical <= tones:
        # An indexed export can shift every neutral chrome tone by one.
        # Accept the coherent alternate ramp only for measuring the rails.
        if not alternate <= tones or canonical & tones or not {226,227} & tones:
            return False
        gray[np.isin(gray, list(alternate))] += 1
    local = gray[pixels[y:y+h, x:x+w]]
    if 100*np.count_nonzero(local < 0) > 2*local.size:
        return False

    if disabled and w<=42 and _desktop_disabled_field_suffix(gray,pixels,x,y,w,h):
        return True
    if disabled and w>=20 and _desktop_disabled_button(gray,pixels,x,y,w,h):
        return True
    if black and _desktop_table_cell(gray,pixels,x,y,w,h):
        return True
    if black and (local==255).mean()>=.57 and _desktop_stacked_checkboxes(gray,pixels,x,y,w,h):
        return True
    if black and _desktop_checkbox_field_row(gray,pixels,x,y,w,h):
        return True
    if black and (local==240).mean()>=.55 and _desktop_radio_pair(gray,pixels,x,y,w,h):
        return True
    if w>=36 and 100*np.count_nonzero((local==240) | ((not black) & (local==255)))>=48*local.size and _desktop_spin_control(gray,pixels,x,y,w,h):
        return True
    if not black:
        return False

    white = 100*np.count_nonzero(local == 255) >= 59*local.size
    face = 100*np.count_nonzero(local == 240) >= 59*local.size
    if (white or face) and _recessed_control(gray, pixels, x, y, w, h, white, r.get("clip_top")):
        return True

    # Gray grouped option: two mirrored thin rails surround the label;
    # a nearby recessed white field confirms independent dialog chrome.
    if w < 36 or not face:
        return False
    above = max(0,y-45)
    a = gray[pixels[above:y+h+15, x:x+w]]
    shadow = (a>=226)&(a<=227)
    pair = ((a[:-1] == 255)&shadow[1:]).all(axis=1)
    mirror = (shadow[:-1]&(a[1:] == 255)).all(axis=1)
    first = np.flatnonzero(pair & np.r_[mirror[1:],False]) + above
    lower = np.flatnonzero(pair) + above
    recess = np.flatnonzero(((a[:-1] == 160)&(a[1:] == 105)).all(axis=1)) + above
    return bool(((y-14<=first)&(first<y)).any()
                and ((y+h<=lower)&(lower<=y+h+12)).any()
                and (recess<y-14).any())


def _source_run_continues(pixels, region, color):
    """Check if an uncertain rectangle cuts through ink on both sides."""
    if region.get("kind") != "fixed" or not region.get("uncertain"):
        return False
    x, y, w, h = _geometry(region)
    clip = region.get("clip_top", 0)
    height, width = pixels.shape
    step = max(region["advances"][0], default=0)
    if not 2 <= step <= 16 or not x or x+w >= width:
        return False
    bound = max(2, step//2)
    left, right = max(0, x-step), min(width, x+w+step)
    top, bottom = max(0, y-h), min(height, y+2*h)
    tx, ty = x-left, y-top
    area = pixels[top:bottom, left:right] == color

    def sides():
        line = area[ty:ty+h]
        before, after = line[:, :tx], line[:, tx+w:]
        ll = np.flatnonzero(before.sum(0) > 1)
        rr = np.flatnonzero(after.sum(0) > 1)
        return (len(ll) and len(rr) and max(tx-1-ll[-1], rr[0]) <= bound
                and min(before.any(1).sum(), after.any(1).sum())*2 >= h+2)

    if not sides():
        return False
    # Side ink from a connected border is not an adjoining glyph.
    seen = np.zeros_like(area)
    hh, ww = area.shape
    for sy, sx in np.argwhere(area).tolist():
        if seen[sy, sx]:
            continue
        pending = deque([(sy, sx)])
        seen[sy, sx] = True
        points = []
        ya = yb = sy
        xa = xb = sx
        while pending:
            u, v = pending.popleft()
            points.append((u, v))
            ya, yb = min(ya, u), max(yb, u)
            xa, xb = min(xa, v), max(xb, v)
            for nu, nv in ((u-1, v), (u+1, v), (u, v-1), (u, v+1)):
                if 0 <= nu < hh and 0 <= nv < ww and area[nu, nv] and not seen[nu, nv]:
                    seen[nu, nv] = True
                    pending.append((nu, nv))
        if ((ya < ty or yb >= ty+h) and xa < tx and xb >= tx+w) or yb-ya+1 >= h+6:
            for u, v in points:
                area[u, v] = False
    if not sides():
        return False

    # A multicolored perimeter can still enclose the known source fill.
    bg = region.get("background")
    if bg:
        source_fill = _unpack_pixels(bg)
        if source_fill.size % 16 == 0:
            source_fill = source_fill.reshape(16, -1)[clip:clip+h]
            if source_fill.size and np.all(source_fill == source_fill[0, 0]):
                occupied = pixels[top:bottom, left:right] != source_fill[0, 0]
                upper = np.flatnonzero(occupied[:ty, tx:tx+w].mean(1) >= .9)
                lower = np.flatnonzero(occupied[ty+h:, tx:tx+w].mean(1) >= .9)
                if len(upper) and len(lower):
                    ya, yb = int(upper[-1]), ty+h+int(lower[0])+1
                    walls = occupied[ya:yb].all(0)
                    for j in np.flatnonzero(walls[:tx]):
                        if occupied[ya, j:tx].all() and occupied[yb-1, j:tx].all():
                            area[:, j] = False
                    for j in np.flatnonzero(walls[tx+w:])+tx+w:
                        if occupied[ya, tx+w:j+1].all() and occupied[yb-1, tx+w:j+1].all():
                            area[:, j] = False
    return bool(sides())


def _source_layer_owns_ink(pixels, region):
    # An exact glyph-shaped crop can belong to a larger drawing. Follow
    # only the ink witnessed in the original and reject shared structures
    # before creating an editable region or backing up a new resource.
    if region.get("frame") or len(region.get("advances", ())) != 1 or not region.get("ink"):
        return False
    x, y, w, h = _geometry(region)
    clip = region.get("clip_top", 0)
    height, width = pixels.shape
    if clip < 0 or clip + h > 16 or min(x, y) < 0 or min(w, h) <= 0 or x+w > width or y+h > height:
        return False
    ink = _unpack_mask(region["ink"], count=16*w).reshape(16, w)[clip:clip+h].astype(bool)
    n = int(ink.sum())
    if not n:
        return False
    vals, counts = np.unique(pixels[y:y+h, x:x+w][ink], return_counts=True)
    i = int(counts.argmax())
    needed = (4*n+4)//5
    if counts[i] < needed:
        return False
    color = vals[i]
    if 9*counts[i] >= 8*n and _source_run_continues(pixels, region, color):
        return True
    depth = max(4, min(w, h)//3)
    exits = {}
    touches = False
    for axis, panel, l, t, span, cross in ((0, pixels, x, y, w, h), (1, pixels.T, y, x, h, w)):
        for side, edge, outer, direction in ((0, t, t-depth, -1), (1, t+cross-1, t+cross-1+depth, 1)):
            if not 0 <= edge+direction < len(panel):
                continue
            rows = panel[min(edge,edge+direction):max(edge,edge+direction)+1, l:l+span]
            touches |= (rows == color).all(0).any()
            if not 0 <= outer < len(panel):
                continue
            stripe = panel[min(edge,outer):max(edge,outer)+1, l:l+span]
            for i in np.flatnonzero((stripe == color).all(0)):
                v = int(i)
                pos = (edge,l+v) if axis == 0 else (l+v,edge)
                exits[pos] = (2*axis+side,v,span)
    if not touches:
        return False

    x0,x1 = max(0,x-2*w),min(width,x+3*w)
    y0,y1 = max(0,y-2*h),min(height,y+3*h)
    active = pixels[y0:y1,x0:x1] == color
    owned = np.zeros_like(active)
    local_y,local_x = y-y0,x-x0
    owned[local_y:local_y+h,local_x:local_x+w] = ink & active[local_y:local_y+h,local_x:local_x+w]
    owned_count = int(owned.sum())
    for start_y,start_x in np.argwhere(owned).tolist():
        if not active[start_y,start_x]:
            continue
        queue = deque([(start_y,start_x)])
        active[start_y,start_x] = False
        top=bottom=start_y
        left=right=start_x
        area=hits=0
        reached = {}
        repeated_exit = False
        while queue:
            u,v = queue.popleft()
            area += 1
            hits += bool(owned[u,v])
            left,right = min(left,v),max(right,v)
            top,bottom = min(top,u),max(bottom,u)
            exit_witness = exits.get((u+y0,v+x0))
            if exit_witness:
                which,point,span = exit_witness
                lo,hi = reached.get(which,(point,point))
                lo,hi = min(lo,point),max(hi,point)
                reached[which] = lo,hi
                repeated_exit |= 2*(hi-lo) >= span
            wide,tall = right-left+1,bottom-top+1
            substantial = area >= owned_count*8 and (
                (wide >= 3*w and 2*tall >= 3*h) or (tall >= 3*h and 2*wide >= 3*w)
            )
            # A connected stroke can turn into surrounding artwork at a junction.
            if hits >= needed and (
                substantial or repeated_exit
                or (region.get("uncertain") and len({side // 2 for side in reached}) == 2)
            ):
                return True
            for a,b in ((u-1,v),(u+1,v),(u,v-1),(u,v+1)):
                if 0 <= a < active.shape[0] and 0 <= b < active.shape[1] and active[a,b]:
                    active[a,b] = False
                    queue.append((a,b))
        owned_count_remaining = int(owned[active].sum())
        if owned_count_remaining < needed:
            return False
    return False


def _stepped_artwork_edge(pixels, x, y, ink):
    """Every claimed ink pixel must lie on a source contour crossing both sides."""
    h, w = ink.shape
    colors = np.unique(pixels[y:y+h, x:x+w][ink])
    if len(colors) != 1:
        return False
    top, bottom = max(0, y-4), min(len(pixels), y+h+4)
    stroke = pixels[top:bottom, x-4:x+w+4] == colors[0]
    owned = np.pad(ink, ((y-top, bottom-y-h), (4, 4)))
    # A shallow drawn edge can step vertically between adjacent columns.
    # Require a physical same-color path, not a nearby pixel of the same color.
    for area, mask in ((stroke, owned), (stroke[:, ::-1], owned[:, ::-1])):
        reached = area[:, 0].copy()
        for column, marks in zip(area[:, 1:].T, mask[:, 1:].T):
            adjoining = reached.copy()
            adjoining[1:] |= reached[:-1]
            adjoining[:-1] |= reached[1:]
            reached = column & adjoining
            if not reached.any() or (marks & ~reached).any():
                return False
    return True


def _ink_is_chromatic_boundary(r, a, palette, text):
    """Prove a horizontal art contour when its apparent cast is another fill."""
    if palette is None or not r.get("clip_top") or r.get("shadow") is None or not r.get("ink"):
        return False
    text = unicodedata.normalize("NFKC",text)
    ruled = set("一-‐–—―−ー_")
    if (not 2 <= len(text) <= 4 or sum(c in ruled for c in text) < 2
            or any(c not in ruled.union({"`","'","´"}) for c in text)):
        return False
    x, y, w, h = _geometry(r)
    clip = r["clip_top"]
    if not (15 <= w <= 60 and 8 <= h <= 13 and clip+h <= 16 and 0 <= x < x+w <= a.shape[1]):
        return False
    ink = _unpack_mask(r["ink"], count=16*w).reshape(16,w)[clip:clip+h].astype(bool)
    counts = ink.sum(1)
    z = int(counts.argmax())
    if counts[z] < 12 or counts[z]*5 < 4*ink.sum() or not 3 <= y+z < a.shape[0]-3:
        return False
    cols = np.flatnonzero(ink[z])
    if len(cols) < 2 or np.diff(cols).max(initial=0) > 3:
        return False
    stroke = a[y+z, x+cols]
    if not np.all(stroke == stroke[0]) or palette[stroke[0]].max() > 80:
        return False
    start,stop = x+int(cols[0]),x+int(cols[-1])+1
    upper,lower = a[y+z-3:y+z,start:stop],a[y+z+1:y+z+4,start:stop]
    if not (np.all(upper == upper[0,0]) and np.all(lower == r["shadow"])):
        return False
    hi,lo = palette[upper[0,0]].astype(np.int16),palette[r["shadow"]].astype(np.int16)
    return bool(np.abs(hi-lo).max() >= 64)


def _attached_artwork_rule(r, pixels, palette=None, *, sheet=False):
    # A thin contour can be parsed as several horizontal marks. Leave real
    # punctuation alone unless the actual ink or cast continues at both edges.
    if not r.get("uncertain") or r.get("kind") != "fixed":
        return False
    if _editor_dialog_fragment(r, pixels, palette) or _partial_outlined_artwork(r,pixels,palette):
        return True
    text = "".join(COLOR.sub("", r["text"]).split())
    if _ink_is_chromatic_boundary(r,pixels,palette,text):
        return True
    if _clipped_inset_fragment(r, pixels, text):
        return True
    horizontal = "一ーｰ‐‑–—―−－-＿_"
    separators = "|│"
    boxes = set("|\uff5c").union(map(chr, range(0x2500,0x2580)))
    rules = boxes.union("\u4e00-\u2010\u2011\u2012\u2013\u2014\u2015\u2212\uff0d\u30fc\u30fb\uff65\u00b7", map(chr,range(0x2160,0x216c)))
    line_like = set(text) <= rules
    control_rule = line_like and bool(boxes.intersection(text))
    if len(text) < 2 or not control_rule and any(c not in horizontal + "━・･" + separators for c in text):
        return False
    x, y, w, h = _geometry(r)
    clip = r.get("clip_top", 0)
    if clip + h > 16:
        return False
    owned = _unpack_mask(r["ink"], count=16*w).reshape(16, w)[clip:clip+h].astype(bool)
    if control_rule and h <= 14:
        rows = owned.sum(1)
        strongest = int(rows.max())
        if owned.mean() >= .65 or (5*strongest >= 4*w and 5*strongest >= 3*int(rows.sum())):
            return True
    if any(c in separators for c in text):
        # A webpage divider or a window seam may look like a vertical bar
        # plus dashes. It is artwork only when the source line really runs
        # out of both vertical edges of the candidate.
        if y == 0 or y + h + 4 > pixels.shape[0] or h < 8:
            return False
        col = x + np.flatnonzero(owned.all(axis=0))
        stripe = pixels[y-1:y+h+4, col]
        return np.any((stripe == stripe[:1]).all(axis=0))
    # Low-detail glow and palette ramps can create exact horizontal runs
    # without a visible ink edge. Compare to actual pixels, not guessed fill.
    rows, cols = np.nonzero(owned)
    if (palette is not None and len(rows) and rows[-1] - rows[0] <= 2
            and y + rows[-1] + 3 < pixels.shape[0]):
        color = palette[pixels[y + rows, x + cols]].astype(np.int16)
        # A large OCR rectangle may contain just two shades of a dithered
        # background rail. In that case require continuity on both sides.
        shifts = (2, 3) if h <= 12 else (-3, -2, 2, 3) if y + rows[0] >= 3 else ()
        if shifts and all(np.abs(color - palette[pixels[y + rows + shift, x + cols]]).max() <= 2
                          for shift in shifts):
            return True
    if x < 4 or x + w + 4 > pixels.shape[1] or any(c not in horizontal for c in text):
        return False
    if sheet and clip and rows.size:
        # A sprite may interrupt a long painted rail. If every candidate ink
        # row is witnessed at both sides over its full width, it is the rail,
        # even if a nearer character or effect breaks the connection.
        def spans(row, shade):
            runs = _ink_edges(row == shade)
            return (runs[1::2] - runs[::2]).max(initial=0) >= w

        def rail(ry):
            stripe = pixels[y+ry]
            colors = np.unique(stripe[x:x+w][owned[ry]])
            return len(colors) == 1 and spans(stripe[:x], colors[0]) and spans(stripe[x+w:], colors[0])

        if all(rail(int(ry)) for ry in np.unique(rows)):
            return True
    if _stepped_artwork_edge(pixels, x, y, owned):
        return True
    if "source_shadow" in r:
        cast = _unpack_mask(r["source_shadow"], count=16*w).reshape(16, w)[clip:clip+h]
        owned |= cast.astype(bool)
    left = pixels[y:y+h, x-4:x+1]
    right = pixels[y:y+h, x+w-1:x+w+4]
    return (np.any(owned[:, 0] & (left == left[:, -1:]).all(axis=1))
            and np.any(owned[:, -1] & (right == right[:, :1]).all(axis=1)))


def _trim_borrowed_frame_prefix(regions, pixels, palette, tables):
    # At a clipped baseline, a full-height panel wall may pass the glyph
    # matcher as one or more vertical bars. Crop the wall, not the real text.
    for i, r in enumerate(regions):
        if (not r.get("uncertain") or r.get("kind") != "fixed"
                or not r.get("clip_top") or r.get("spills") or r.get("preserved_pixels")
                or r.get("source_shadow_colors") is not None or len(r.get("advances", ())) != 1):
            continue
        text = COLOR.sub("", r["text"])
        x, y, w, h = _geometry(r)
        clip = r["clip_top"]
        top = y-clip
        adv = r["advances"][0]
        if (not 8 <= h <= 14 or top < 0 or top+16 > len(pixels)
                or y < 2 or y+h+2 > len(pixels) or len(text) != len(adv) or sum(adv) != w):
            continue
        mask = _unpack_mask(r["ink"], count=16*w).reshape(16, w).astype(bool)
        # An edge is art only when every claimed mark continues as a solid
        # rail outside the glyph box. Test both ends of the same baseline.
        cuts = []
        for side in (1, -1):
            oriented, value = mask[:, ::side], text[::side]
            edge = 0
            for count, advance in enumerate(adv[::side][:-2], 1):
                edge += advance
                if not 1 <= edge <= h:
                    break
                if not all(ch.isalnum() or ch == "_" for ch in value[count:count+2]):
                    continue
                front = oriented[clip:clip+h, :edge]
                cols = np.flatnonzero(front.all(axis=0))
                if not len(cols) or front.sum() != len(cols)*h or oriented[:, edge-1].any():
                    continue
                if side < 0:
                    cols = w-1-cols
                stripe = pixels[y-2:y+h+2, x+cols]
                full = stripe == stripe[2]
                if (np.all(full[2:-2]) and np.all(full[:2].all(axis=0) | full[-2:].all(axis=0))
                        and 2*full.all(axis=0).sum() >= len(cols)):
                    cuts.append((side, count, edge))
        if not cuts or len({side for side, _, _ in cuts}) != len(cuts):
            continue
        lo, hi, begin, end = 0, w, 0, len(adv)
        for side, count, cut in cuts:
            if side > 0:
                lo, begin = cut, count
            else:
                hi, end = w-cut, len(adv)-count
        if end-begin < 2:
            continue
        bg = _unpack_pixels(r["background"]).reshape(16, -1)
        if bg.shape[1] not in (1, w):
            continue
        clean = bg[:, lo:hi] if bg.shape[1] == w else bg
        advances = adv[begin:end]
        starts = np.r_[0, np.cumsum(advances[:-1])].tolist()
        line = list(zip(text[begin:end], starts, advances))
        item = (0, 0, hi-lo, 1, [line], mask[:, lo:hi], clean, r["shadow"], None)
        cropped = pixels[top:top+16, x+lo:x+hi]
        field = _sample_styles(item, cropped, palette, tables)
        if r.get("source_shadow"):
            shade = _unpack_mask(r["source_shadow"], count=16*w).reshape(16, w)
            field["source_shadow"] = _pack_mask(shade[:, lo:hi])
        bounds = [x+lo, y, x+hi, y+h]
        field.update(x=x+lo, y=y, height=h, clip_top=clip, kind="fixed", uncertain=True,
                     placement={"align": "left", "bounds": bounds.copy()}, limits=bounds)
        regions[i] = field


def _trim_artwork_underline(regions, pixels):
    for r in regions:
        if (not re.search(r"[】］][_\uff3f]$",COLOR.sub("",r["text"]))
                or r.get("kind")!="fixed" or r.get("clip_top")!=2
                or len(r["advances"])!=1 or len(r["advances"][0])<4
                or r.get("preserved_pixels") or r.get("spills") or "source_shadow" not in r
                or not 4 <= r["advances"][0][-1] <= 7):
            continue
        x, y, w, h = _geometry(r)
        split=w-r["advances"][0][-1]
        if h!=12 or abs(split-sum(r["advances"][0][:-1]))>1 or y+h>=len(pixels):
            continue
        mask, shadow = [
            _unpack_mask(r[k])[:16*w] .reshape(16,w).astype(bool)
            for k in ("ink","source_shadow")
        ]
        end=2+h-1
        expected = mask[:,split:]
        # A real underline can cast a shadow below its stroke, not above it.
        # Preserve a bottom-edge mark only when the same obstruction extends
        # into the next physical row and already occludes its upper bearings.
        if (expected.sum()<3 or int(expected[end].sum())!=int(expected.sum())
                or np.count_nonzero(shadow[:end,split:])<3):
            continue
        outside = pixels[y+h,x+split:x+w]
        clear = pixels[y,x+split:x+w]
        if np.count_nonzero(outside!=clear)<3:
            continue
        row = pixels[y+h-1,x+split:x+w]
        if len(np.unique(row[expected[end]]))!=1:
            continue
        # Leave the decorated edge out of both erase and placement masks.
        bg=_unpack_pixels(r["background"]).reshape(16,-1)
        if bg.shape[1] not in (1,w):
            continue
        for key, use in (("ink_palette",mask),("shadow_palette",mask),("source_shadow_colors",shadow)):
            if key in r:
                palette=np.zeros((16,w),np.uint8)
                palette[use]=_unpack_pixels(r[key])
                r[key]=_pack_pixels(palette[:,:split][use[:,:split]])
        r.update(width=split,advances=[r["advances"][0][:-1]],
                 text=re.sub(r"(?:\\C\[[^]]+\])+$","",r["text"][:-1]),
                 background=_pack_pixels(bg[:,:split]),
                 ink=_pack_mask(mask[:,:split]),
                 source_shadow=_pack_mask(shadow[:,:split]),
                 limits=[x,y,x+split,y+h], preserve_right_margin=True,
                 placement={"bounds":[x,y,x+split,y+h],"align":"left"})


def _shadow_halfwidth_alias(image, row):
    """A faint two-character read must not own part of a different bright text run."""
    if (not row.get("uncertain") or not row.get("clip_top") or not row.get("ink_palette")
            or not 8<=row["height"]<=16 or not 6<=row["width"]<=22 or image.mode!="P"):
        return False
    text=COLOR.sub("",row["text"])
    if not 1<=len(text)<=3 or not all("\uff66"<=ch<="\uff9d" for ch in text):
        return False
    a=np.asarray(image)
    palette=_palette(image)
    x, y, w, h = _geometry(row)
    if not (0<=x<x+w<=a.shape[1] and 3<=y<y+h<=len(a)):
        return False
    source=np.unique(_unpack_pixels(row["ink_palette"]))
    if len(source)!=1 or palette[source[0]].max()>155:
        return False
    limit=palette[source[0]].max()+30
    x0,x1=max(0,x-12),min(a.shape[1],x+124)
    box=palette[a[y-3:y+h,x0:x1]].min(2)>=limit
    ys,xs=np.nonzero(box)
    here=box[:,x-x0:x-x0+w]
    if (len(xs)<110 or len(np.unique(xs))<45 or int(np.ptp(ys))>15
            or not (here[3:].sum()>=12 and here[3:].any(0).sum()>=w*.65)):
        return False
    # Both tones occupy the same vertical strokes; the muted read is not
    # independent foreground in the source panel.
    local=a[y:y+h,x:x+w]==source[0]
    near=np.pad(here[3:],1)
    attached=np.logical_or.reduce([near[dy:dy+h,dx:dx+w] for dy in range(3) for dx in range(3)])
    return bool(local.any() and (local & attached).sum()*2>=local.sum())


def _unframed_flat_fragment(plain, ink, background):
    """Parallel strokes alone cannot establish a Japanese text field."""
    dots = ".\uff0e\u30fb\uff65\u2026"
    rules = "-\u2013\u2014\u2212\u2500\uff0d\u4e00\u30fc"
    glyphs = "".join(plain.split())
    depth = np.count_nonzero(ink.any(1))
    if "一" in glyphs:
        others = set(glyphs) - {"一"}
        if others and all(c in "-‐‑‒–—―−－" or "─" <= c <= "╿"
                          or (depth <= 3 and c in "=＝") for c in others):
            return True
    return (len(glyphs) >= 2 and any(c in rules for c in glyphs)
            and all(c in dots + rules for c in glyphs)
            and (depth == 1 or depth <= 3 and any(c in dots for c in glyphs))
            and len(np.unique(background)) >= 4)


def _numbered_sprite_frames(image, cols, rows):
    """Identify a frame inventory of consecutive numbers by repeated ink shapes."""
    w, h = image.width//cols, image.height//rows
    if cols*rows < 20 or not (1 <= h <= 16 and 1 <= w <= 48):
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
            if np.any(cell[np.ix_([0, h-1], [0, w-1])] != shade):
                shapes.append(())
                continue
            ink = cell != shade
            xs = np.flatnonzero(ink.any(0))
            fields = np.split(xs, np.flatnonzero(np.diff(xs) > 1)+1) if len(xs) else []
            sequence = []
            for field in fields:
                glyph = ink[:, field[0]:field[-1]+1]
                yy = np.flatnonzero(glyph.any(1))
                glyph = glyph[yy[0]:yy[-1]+1]
                sequence.append((glyph.shape, np.packbits(glyph).tobytes()))
            shapes.append(sequence)
    for start in (0, 1):
        digits, glyphs, counts = {}, {}, Counter()
        prefix = 0
        for i, shape in enumerate(shapes):
            number = str(i+start)
            if len(shape) != len(number):
                break
            if any(digits.get(d, ink) != ink or glyphs.get(ink, d) != d
                   for d, ink in zip(number, shape)):
                break
            if len(set(zip(number, shape))) != len(set(number)) or len(set(number)) != len(set(shape)):
                break
            digits.update(zip(number, shape))
            glyphs.update(zip(shape, number))
            counts.update(number)
            prefix = i+1
        if len(counts) == 10 and min(counts.values()) >= 2 and 4*prefix >= 3*len(shapes):
            return prefix
    return 0


def _unframed_primitive_stroke(region, pixels=None):
    """Short unanchored rules and dots do not establish an editable text row."""
    if (not region.get("uncertain") or region.get("frame") or region.get("kind") != "fixed"
            or not region.get("ink")):
        return False
    width, height = region["width"], region["height"]
    lines = region.get("advances", ())
    # A single cropped cell may trace a contour instead of owning any ink.
    # Require every supposed ink pixel to continue into the same outside rail.
    partial_cell = (pixels is not None and len(lines) == 1 and len(lines[0]) == 1
                    and 0 < width < lines[0][0]
                    and region.get("shadow") is None and not region.get("spills")
                    and height <= 16)
    text_height = 8 <= height <= 13 and width >= 12
    full_cell_rail = (pixels is not None and height == 16 and 12 <= width <= 135
                      and not region.get("spills"))
    if not (partial_cell or text_height or full_cell_rail):
        return False
    raw = _unpack_pixels(region["ink"])
    bits = np.unpackbits(raw)
    count = min(height, len(bits)//width)
    mask = bits[:count*width].reshape(-1,width).astype(bool)
    if partial_cell:
        x, y = region["x"], region["y"]
        yy, xx = np.nonzero(mask)
        if len(xx) and 0 <= y <= pixels.shape[0] - count and 0 <= x <= pixels.shape[1] - width:
            source = pixels[y + yy, x + xx]
            for edge, rail in ((0, pixels[y:y+count, max(0, x-4):x]),
                               (width-1, pixels[y:y+count, x+width:x+width+4])):
                if (rail.shape[1] == 4 and (xx == edge).any()
                        and (xx.max() <= 2 if edge == 0 else xx.min() >= width-3)
                        and (rail[yy] == source[:, None]).all()):
                    return True
    if full_cell_rail and count == height:
        # A thin stroke of an apparent full-size glyph can be part of the
        # same parallel stripe field. Verify that the ink continues outside
        # its OCR rectangle and that the neighbouring rows are rails too.
        x, y = region["x"], region["y"]
        active = np.flatnonzero(mask.any(1))
        if (1 <= len(active) <= 3 and mask.sum(1).max() * 5 >= 4 * width
                and 24 <= x <= pixels.shape[1]-width-24
                and 0 <= y <= pixels.shape[0]-height):
            rail = pixels[max(0,y-4):y+height+4, x-24:x+width+24]
            transitions = (rail[:, 1:] != rail[:, :-1]).sum(1)
            if (transitions <= 2).sum() * 5 >= 4 * len(rail):
                right = x + width
                for i in active:
                    row = pixels[y+i]
                    if ((mask[i,0] and (row[x-4:x] == row[x]).all())
                            or (mask[i,-1] and (row[right:right+4] == row[right-1]).all())):
                        return True
    if not text_height:
        return False
    occupied = mask.any(1)
    if region["height"] <= 10 and 1 <= int(occupied.sum()) <= 3:
        if count < 3 or not (mask[2:] & mask[1:-1] & mask[:-2]).any():
            return True

    # Intersecting illustration edges can parse as consecutive bars even
    # when the line has a tall bounding box. Require some two-dimensional
    # glyph ink for an otherwise unanchored, uncertain field.
    if region.get("spills") or len(lines) != 1:
        return False
    advances = lines[0]
    if sum(advances) != width:
        return False
    columns = np.cumsum([0, *advances])
    nonempty = 0
    for left, right in zip(columns, columns[1:]):
        yy, xx = np.nonzero(mask[:, left:right])
        if len(xx):
            nonempty += 1
            if np.ptp(xx) > 1 and np.ptp(yy) > 1:
                return False
    return nonempty >= 2


def _animation_edge_stroke(r, pixels):
    """Reject a thin contour that demonstrably belongs to an animation cut."""
    if (pixels is None or not r.get("uncertain") or r.get("frame") or r.get("spills")
            or r.get("kind") != "fixed" or not r.get("ink")):
        return False
    height, width = pixels.shape
    x, y, w, h = _geometry(r)
    lines = r.get("advances", ())
    if (height < 4 * width or width < 64 or not 8 <= h <= 16
            or not 16 <= w <= 72 or len(lines) != 1 or len(lines[0]) < 2):
        return False
    # Infer repeated cell boundaries from actual background gaps, not a preset size.
    key = pixels[0, 0]
    if not (np.all(pixels[:, :4] == key) and np.all(pixels[:, -4:] == key)):
        return False
    occupied = (pixels != key).any(1)
    ends = np.flatnonzero(occupied[:-1] & ~occupied[1:]) + 1
    if len(ends) < 4:
        return False
    pitch = int(np.gcd.reduce(np.diff(ends)))
    if not (width // 2 <= pitch <= 2 * width and height % pitch == 0 and ends[0] % pitch == 0):
        return False
    if not y // pitch < (y + h - 1) // pitch:
        return False
    clip = r.get("clip_top", 0)
    if not 0 <= clip <= 16-h:
        return False
    raw = _unpack_pixels(r["ink"])
    mask = np.unpackbits(raw, count=16*w).reshape(16, w)[clip:clip+h]
    active = np.flatnonzero(mask.any(1))
    if not len(active) or active[-1]-active[0] > 2:
        return False
    end = y + int(active[-1]) + 1
    if end % pitch or x < 4 or x + w + 4 > width:
        return False
    if mask.any(0).sum()*5 < 4*w or np.count_nonzero(mask.sum(0) > 1) > 2:
        return False
    def continues(j, side):
        row = pixels[y+j]
        cols = np.flatnonzero(mask[j])
        col = int(cols[0] if side < 0 else cols[-1])
        if (col if side < 0 else w - 1 - col) > 1:
            return False
        origin = x + col
        near = row[origin-3:origin] if side < 0 else row[origin+1:origin+4]
        return (near == row[origin]).all()
    return (any(continues(int(j), -1) for j in active)
            and any(continues(int(j), 1) for j in active))


def _across_vertical_gutters(region, pixels, palette):
    """Reject a short horizontal reading across three evidenced vertical lanes."""
    lines = region.get("advances", ())
    if (not region.get("uncertain") or not region.get("clip_top") or region.get("frame")
            or region.get("vertical") or region.get("kind") != "fixed"
            or len(lines) != 1 or len(lines[0]) != 2):
        return False
    x, y, w, h = _geometry(region)
    if not (8 <= h <= 13 and 18 <= w <= 32 and x >= h+4 and x+w <= pixels.shape[1]
            and y+3*h <= pixels.shape[0]):
        return False
    window = palette[pixels[y:y+4*h, x-h-4:x+w]]
    if np.median(window.min(2)) < 160:
        return False
    ink = window.max(2) < 119
    spans = _ink_runs(ink.any(0))
    if len(spans) != 3 or (spans[1:,0]-spans[:-1,1] < 2).any():
        return False
    boundaries = np.cumsum([0, *lines[0]]) + h+4
    for i, (left, right) in enumerate(spans):
        if not 6 <= right-left <= 15:
            return False
        if (i == 0 and right > boundaries[0]) or (i and not
                boundaries[i-1]-1 <= left < right <= boundaries[i]+1):
            return False
        lane = ink[:, left:right]
        rows = _ink_runs(lane.any(1))
        if (lane[:h].sum() < 12 or lane[2*h:3*h].sum() < 8
                or not any(5 <= end-start <= 14 and h <= start <= 2*h for start,end in rows)):
            return False
    return True


def _sparse_line_art_fragment(a, palette, prior, trans=None):
    """Reject a lone uncertain read within a witnessed surrounding line drawing."""
    h,w=a.shape
    if not (64<=h<=400 and 80<=w<=640 and len(prior)==1):
        return False
    r=prior[0]
    if (r.get("kind")!="fixed" or not r.get("uncertain")
            or not 5<=r["width"]<=23 or not 8<=r["height"]<=18):
        return False
    counts=np.bincount(a.ravel(),minlength=len(palette))
    bg=int(counts.argmax())
    if counts[bg] * 10 < a.size * 9 or palette[bg].min() < 245:
        return False
    pens=np.flatnonzero((palette.max(1)<72)&(counts>=12))
    if not len(pens) or isinstance(trans,bytes):
        return False
    pen=int(pens[np.argmax(counts[pens])])
    if 50 * counts[pen] < 49 * counts[pens].sum():
        return False
    if trans==pen:
        return False
    ink=a==pen
    n=int(counts[pen])
    if n*300<a.size or n*12>a.size:
        return False
    x,y,rw,rh=(r[k] for k in ("x","y","width","height"))
    if not (0<=x<x+rw<=w and 0<=y<y+rh<=h and 5<=ink[y:y+rh,x:x+rw].sum()<=46):
        return False
    lx,ty,rx,by=max(0,x-24),max(0,y-24),min(w,x+rw+24),min(h,y+rh+24)
    local=a[ty:by,lx:rx]
    if not np.all((local==bg)|(local==pen)):
        return False
    mark=local==pen
    # A short caption painted on an empty lane is not a drawing stroke,
    # even on an illustrated image. Require marks nearby on both sides
    # in the same lane, and at least one transverse band of the figure.
    l,t=x-lx,y-ty
    same=mark[t:t+rh]
    if (min(same[:,:l].sum(),same[:,l+rw:].sum())<3
            or same[:,:l].sum()+same[:,l+rw:].sum()<14
            or max(mark[:t].sum(),mark[t+rh:].sum())<24):
        return False
    # Independent long diagonal runs in opposing directions, with thin
    # horizontal/vertical rails, establish line art (not a solid textbox).
    thick=np.count_nonzero(ink[:-1,:-1]&ink[1:,:-1]&ink[:-1,1:]&ink[1:,1:])
    if thick*22>n:
        return False
    windows=np.lib.stride_tricks.sliding_window_view(ink,(9,9))
    for diag in (windows,windows[:,:,:,::-1]):
        if np.count_nonzero(diag.diagonal(axis1=2,axis2=3).all(-1))<9:
            return False
    across=np.lib.stride_tricks.sliding_window_view(ink,20,axis=1).all(-1)
    down=np.lib.stride_tricks.sliding_window_view(ink,20,axis=0).all(-1)
    return bool(across.any() and down.any())


def _clipped_artwork_fragment(region, pixels):
    """Do not export a short guess when the same ink continues over textured art."""
    lines = region.get("advances", ())
    if (not region.get("uncertain") or not region.get("clip_top") or region.get("frame")
            or region.get("vertical") or region.get("kind") != "fixed"
            or len(lines) != 1 or len(lines[0]) != 2
            or not region.get("ink_palette") or not region.get("background")):
        return False
    x, y, w, h = _geometry(region)
    if not (8 <= h <= 13 and 18 <= w <= 28):
        return False
    restored = _unpack_pixels(region["background"])
    if restored.size % w:
        return False
    # Side-to-side variation distinguishes the art from a solid or vertical-gradient fill.
    rows = restored.reshape(-1, w)
    if np.count_nonzero(np.ptp(rows, axis=1)) < h//2:
        return False
    colors = np.unique(_unpack_pixels(region["ink_palette"]))
    if len(colors) != 1:
        return False
    index = colors[0]
    step = max(lines[0])
    # A quiet edge and repeated stroke density witness the rest of the same line.
    for edge, direction in ((x, -1), (x+w, 1)):
        a, b = sorted((edge,edge+3*direction*step))
        if a < 0 or b > pixels.shape[1] or y < 2 or y+h+2 > pixels.shape[0]:
            continue
        band = pixels[y-2:y+h+2,a:b] == index
        if min(band[:2].sum(),band[-2:].sum()) > 2:
            continue
        for cell in np.split(band[2:-2], 3, axis=1):
            if cell.sum() < 2*h or cell.any(0).sum() < step//2 or cell.any(1).sum() < h//2:
                break
        else:
            return True
    return False


def _unclaimed_cast_fragments(entries, source):
    """Reject incomplete text only after all same-page and peer repairs."""
    pixels = None
    for key, r in entries.items():
        shade = r.get("shadow")
        if (shade is None or r.get("kind") != "fixed"
                or r["scale"] != 1 or len(r["advances"]) != 1
                or any(r.get(k) for k in ("grid", "vertical", "template_pixels", "preserved_pixels", "outline"))):
            continue
        x, y, w, h = _geometry(r)
        short = len(r["advances"][0]) <= 2
        if (h > 16 or r.get("source_cell_height", 16) != 16 or r.get("cell_confirmed")
                or (not short and not r.get("uncertain"))):
            continue
        inks = np.unique(_unpack_pixels(r["ink_palette"]))
        if len(inks) != 1:
            continue
        # A cropped outline sometimes survives as a drop-shadow match. Its
        # dark pixels follow all four sides of the ink even on a flat fill.
        restored = _unpack_pixels(r["background"])
        textured = (restored.size == 16 * w
                    and np.count_nonzero(np.ptp(restored.reshape(16, w), axis=1)) >= h // 2)
        ordinary_cast = False
        if textured:
            if not r.get("uncertain") or h == 16:
                continue
        else:
            if not r.get("source_shadow"):
                continue
            clip = r.get("clip_top", 0)
            mask, stroke = (_unpack_mask(r[k], count=16 * w).reshape(16, w)[clip:clip+h].astype(bool)
                            for k in ("ink", "source_shadow"))
            ordinary_cast = short and np.array_equal(stroke, _cast_shadow(mask))
            outline = h < 16 and r.get("uncertain") and np.array_equal(stroke, cardinal_outline(mask))
            if not stroke.any() or not (ordinary_cast or outline):
                continue
        if pixels is None:
            image = load_image(source.read_bytes())
            if image.mode != "P":
                return
            pixels = np.asarray(image)
        if textured:
            body = pixels[y:y+h, x:x+w]
            shadow_colors = np.unique(body[_cast_shadow(body == inks[0])])
            if shade not in shadow_colors:
                continue
        step = max(r["advances"][0])
        for l, end in ((x-step, x), (x+w, x+w+step)):
            if l < 0 or end > pixels.shape[1]:
                continue
            if any(q is not r and q["x"] < end and q["x"] + q["width"] > l
                   and q["y"] < y+h and q["y"] + q["height"] > y for q in entries.values()):
                continue
            band = pixels[y:y+h, l:end]
            ink = band == inks[0]
            if not textured:
                cols = np.flatnonzero(ink.any(0))
                # Ascender and descender padding is not part of a short glyph.
                height = mask.any(1).sum() if ordinary_cast else h
                if len(cols) < step//2 or ink.any(1).sum() < height//2:
                    continue
                gap = step - 1 - cols[-1] if end == x else cols[0]
                if gap >= step//2:
                    continue
                if ordinary_cast:
                    # For ordinary text require a torn edge, not a neighbouring
                    # icon, shortcut or amount separated by a blank column.
                    cast = _cast_shadow(ink)
                    if gap or cast.sum() < h//2 or not np.all(band[cast] == shade):
                        continue
            else:
                # Dithered shadows may use multiple colours, all of which
                # must be witnessed under the already recognized ink.
                cast = _cast_shadow(ink)
                if (cast.sum() < h//2 or not np.all(np.isin(band[cast], shadow_colors))
                        or max(ink.any(0).sum(), ink.any(1).sum()) < h//2):
                    continue
            yield key
            break


def _unread_strip_cells(pixels, regions):
    """An unparsed cell in the same ink and shadow breaks a continuous strip."""
    rejected = set()
    ordered = sorted(regions, key=lambda r: r["x"])
    for left, right in zip(ordered, ordered[1:]):
        shade = left.get("shadow")
        if shade is None or shade != right.get("shadow"):
            continue
        if any(r["y"] or r["height"] != len(pixels) or r.get("inline_art")
               or r.get("kind") != "fixed" or not r.get("ink_palette") for r in (left, right)):
            continue
        gap = pixels[:, left["x"] + left["width"]:right["x"]]
        if gap.shape[1] != max(left["advances"][0] + right["advances"][0]):
            continue
        pens = np.intersect1d(_unpack_pixels(left["ink_palette"]), _unpack_pixels(right["ink_palette"]))
        ink = np.isin(gap, pens)
        if ink.any(1).sum() >= len(pixels)//2 and np.array_equal(_cast_shadow(ink), gap == shade):
            rejected.update((id(left), id(right)))
    return rejected


def _unbacked_clipped_label(a, palette, bearings, q):
    """Do not expose a clipped suffix of an exact line over unproved textured fill."""
    h,w = a.shape
    clip = q.get("clip_top",0)
    if not (24 <= h <= 44 and 72 <= w <= 384 and q.get("uncertain") and clip
            and q.get("kind") == "fixed" and q["width"] <= 36 and q.get("ink_palette")
            and not any(q.get(k) for k in ("frame","source_baselines","preserved_pixels","template_pixels"))):
        return False
    y = q["y"]-clip
    if not 0 <= y <= h-16:
        return False
    pens = set(zlib.decompress(bytes.fromhex(q["ink_palette"])))
    if len(pens) != 1:
        return False
    pen, = pens
    slab = a[y:y+16]
    marks = slab == pen
    cols = np.flatnonzero(marks.any(0))
    if not len(cols):
        return False
    left,right = int(cols[0]),int(cols[-1])+1
    if left < 12 or right+12 > w or left >= q["x"]-4:
        return False
    # Inspect original paper at least three pixels from all strokes, so
    # a nearby one-pixel cast cannot account for a second background color.
    pad = np.pad(marks,3)
    near = np.logical_or.reduce([pad[dy:dy+16,dx:dx+w] for dy in range(7) for dx in range(7)])
    field = np.s_[:,left-2:right+2]
    exposed = slab[field][~near[field]]
    c,n = np.unique(exposed,return_counts=True)
    if (len(c) != 2 or n.min() < 6 or palette[c].max() > 96
            or palette[pen].max() < 180 or np.any(
                ~np.isin(slab[:,left-10:left-2],c) | ~np.isin(slab[:,right+2:right+10],c))):
        return False
    decoded = _spaced_line(marks,bearings.strokes)
    if not decoded:
        return False
    start, line = decoded
    full = unicodedata.normalize("NFKC","".join(ch for ch,_,_ in line)).replace(" ","")
    frag = unicodedata.normalize("NFKC",COLOR.sub("",q["text"])).replace(" ","")
    if not (len(frag) >= 2 and len(full) >= len(frag)+1 and full.endswith(frag)):
        return False
    tail = start+line[-len(frag)][1]
    return abs(tail-q["x"]) <= 3


def _desktop_classic_modal(box):
    """Recognize an intact classic modal from its border, header and three bottom buttons."""
    h, w = box.shape[:2]
    if not (180<=w<=800 and 140<=h<=700):return None
    rail=box[0,0]
    if np.ptp(rail)<60 or not ((box[[0,-1]]==rail).all() and (box[:,[0,-1]]==rail).all()):return None
    bar=box[1,1]
    if np.ptp(bar)<60 or np.array_equal(bar,rail):return None
    ratios=(box[:42,1:-1]==bar).all(2).mean(1)
    foot=np.flatnonzero(ratios[1:]<.7)
    if not len(foot):return None
    end=int(foot[0])+1
    if not 16<=end<=36 or ratios[1:end].min()<.75:return None
    inner=box[end+1:-1,1:-1]
    face=inner[-3,0]
    if (face.min()<218 or face.min()>=248 or np.ptp(face)>18
            or (inner==face).all(2).mean()<.30):return None
    for y in range(h-44,h-6):
        lo=box[y].min(1);hi=box[y].max(1)
        rails=(lo>=75)&(hi<=175)&(hi-lo<=10)
        runs=_ink_runs(rails)
        widths=[r-l for l,r in runs if 20<=r-l<=w*.4]
        if len(widths)==3 and max(widths)-min(widths)<=8 and sum(widths)>=w*.52:
            return face,bar,end
    return None


def _desktop_recessed_form(a):
    """Independently repeated, recessed input fields witness a desktop form."""
    h, w = a.shape[:2]
    lo=a.min(2);hi=a.max(2)
    if (hi-lo<=30).mean()<.87 or (lo>=225).mean()<.34:return False
    dark=(lo>=60)&(hi<=195)&(hi-lo<=44);white=lo>=246
    rails=[]
    for y,row in enumerate(dark[:-1]&white[1:]):
        for x,x2 in _ink_runs(row):
            if not 22<=x2-x or x<3 or y+9>=h:continue
            for left in (x-2,x-1,x):
                if dark[y+1:y+9,left].mean()>=.75 and white[y+1:y+9,left+1:left+4].mean()>=.72:
                    rails.append((int(x),int(y),int(x2-x)));break
    if len(rails)<6:return False
    rows={y for _,y,_ in rails}; cols=defaultdict(list)
    for x,y,w in rails:cols[x,w].append(y)
    if len(rows)<3 or max(rows)-min(rows)<65:return False
    paired=[ys for ys in cols.values() if len(ys)>=2 and max(ys)-min(ys)>=24]
    return len(paired)>=2 or any(len(ys)>=3 for ys in paired)


def _desktop_beveled_title(image):
    """Return a classic title band only when the border and all controls agree."""
    w, h = image.size
    if w < 176 or h < 60:
        return None
    a = np.asarray(image.crop((0, 0, w, 26)).convert("RGB"))
    for y in range(3):
        face, light, shade, ink = a[y, 0], a[y+1, 1], a[y+1, -2], a[y, -1]
        levels = [int(c.astype(int).sum()) for c in (ink, shade, face, light)]
        if not all(l < r for l, r in zip(levels, levels[1:])):
            continue
        if not (np.all(a[y,:-1] == face) and np.all(a[y+1,1:-2] == light)
                and np.all(a[y+2,2:-2] == face) and np.all(a[y+21,2:-2] == face)
                and np.all(a[y+1:y+22,0] == face) and np.all(a[y+1:y+22,-1] == ink)
                and np.all(a[y+1:y+22,-2] == shade)):
            continue
        bar = a[y+3,-5]
        if np.array_equal(bar, face) or not np.array_equal(a[y+3,w//2:-3], a[y+20,w//2:-3]):
            continue
        # Right-aligned beveled controls: minimize, maximize, close.
        for last in range(w-25, w-15):
            buttons = [a[y+5:y+19, x:x+16] for x in (last-34,last-18,last)]
            if not all(np.all(b[0,:-1] == light) and np.all(b[:-1,0] == light)
                       and np.all(b[:,-1] == ink) and np.all(b[-1] == ink)
                       and np.all(b[-2,1:-1] == shade) and np.all(b[1:-1,-2] == shade)
                       for b in buttons):
                continue
            minimize, maximize, close = (b[1:-2,1:-2] for b in buttons)
            dash = np.zeros((11,13), bool)
            dash[8:10,3:9] = True
            diag = np.eye(7, dtype=bool) | np.fliplr(np.eye(7, dtype=bool))
            cross = np.zeros_like(dash)
            cross[2:9,3:10] = diag
            cross[2:9,4:11] |= diag
            square = np.ones((9,9), bool)
            square[2:-1,1:-1] = False
            box = np.zeros_like(dash)
            box[1:10,2:11] = square
            if (np.array_equal((minimize == ink).all(2), dash)
                    and np.array_equal((maximize == shade).all(2), box)
                    and np.array_equal((close == ink).all(2), cross)):
                return y+3, y+21
    return None


def _desktop_combo_grid(rgb):
    """A repeated column of classic recessed drop-down controls proves UI chrome."""
    h,w=rgb.shape[:2]
    if not (140<=h<=600 and 130<=w<=800):
        return False
    gray=rgb[:,:,0].astype(np.int16)
    neutral=(rgb==rgb[:,:,:1]).all(2)
    gray[~neutral]=-1
    if np.count_nonzero((gray==240)|(gray==255))*4<3*h*w:
        return False
    wanted=np.zeros((4,7),bool)
    for i in range(4):
        wanted[i,i:7-i]=True
    lanes=defaultdict(list)
    for y,x in zip(*np.nonzero(gray[8:-10,10:-10]==0)):
        y+=8;x+=10
        if x<14 or x+13>w or y+11>=h or y<8 or gray[y,x+6]!=0:
            continue
        if not np.array_equal(gray[y:y+4,x:x+7]==0,wanted):
            continue
        l=x-4
        control=gray[y-6:y+10,l:l+17]
        if (not np.all(control[:-2,0]==227) or not np.all(control[0,:-1]==227)
                or not np.all(control[:,-1]==105) or not np.all(control[1:-2,-2]==160)
                or not np.all(control[2:-2,2:-2][~(control[2:-2,2:-2]==0)]==240)):
            continue
        if not (np.all(gray[y-7,l-24:l+17]==105)
                and np.all(gray[y-8,l-24:l+17]==160)
                and np.count_nonzero(gray[y-5:y+8,l-24:l]==255)>=24*8):
            continue
        lanes[l].append(y)
    return any(len(ys)>=4 and max(ys)-min(ys)>=80 and min(np.diff(sorted(ys)))>=17 for ys in lanes.values())


def _without_desktop_face_labels(image, regions):
    """Remove desktop panel chrome, not the authored contents of its fields."""
    if min(image.size) < 140:
        return regions
    if any(r.get("uncertain") and r["y"] < 23 for r in regions):
        title = _desktop_beveled_title(image)
        if title is not None:
            top, bottom = title
            regions = [r for r in regions if not (
                r.get("uncertain") and r.get("kind") == "fixed"
                and top <= r["y"] < r["y"] + r["height"] <= bottom
                and sum(has_japanese_letters(ch) for ch in COLOR.sub("",r["text"])) <= 2
            )]
            if not regions:
                return []
    rgb = np.asarray(image.convert("RGB"))
    if any(r.get("uncertain") for r in regions) and _desktop_combo_grid(rgb):
        def combo_face(r):
            if not r.get("uncertain") or r.get("kind")!="fixed" or r.get("frame"):
                return False
            x, y, w, h = _geometry(r)
            b=rgb[y:y+h,x:x+w]
            if b.shape[:2]!=(h,w) or not (b==b[:,:,:1]).all():
                return False
            gray=b[:,:,0]
            if np.isin(gray,(0,105,160,227,240,255)).all() and (gray==240).mean()>=.7:
                return True
            if (x<1 or y<1 or not np.isin(gray,(160,240,255)).all()
                    or (gray==240).mean()<.5 or not (gray==255).any()):
                return False
            # Disabled UI text is embossed, not a normal game font shadow.
            probe=rgb[y-1:y+h-1,x-1:x+w-1]
            return np.array_equal((probe==160).all(2)&(gray!=160),gray==255)
        regions=[r for r in regions if not combo_face(r)]
        if not regions:
            return []
    modal = _desktop_classic_modal(rgb)
    if modal is None and not _desktop_recessed_form(rgb):
        return regions
    def face_label(r):
        if r.get("frame") or (modal is None and (not r.get("uncertain") or r.get("shadow") is not None)):
            return False
        x, y, w, h = _geometry(r)
        box=rgb[y:y+h,x:x+w]
        if box.shape[:2]!=(h,w):return False
        lo=box.min(2);hi=box.max(2)
        # Do not discard authored content in the editable white field itself.
        face=(lo>=222)&(lo<248)&(hi-lo<=26)
        if modal is not None:
            pane,bar,top=modal
            return ((box==pane).all(2).mean()>=.47 or
                    (y+h<=top and (box==bar).all(2).mean()>=.5))
        return face.mean()>=.48 and (lo>=248).mean()<.04
    return [r for r in regions if not face_label(r)]


def _desktop_title_controls(image):
    """Identify captured desktop chrome by its three independently visible controls."""
    w, h = image.size
    if w < 480 or h < 240:
        return False
    a = np.asarray(image.crop((0, 0, w, 56)).convert("RGB"), dtype=np.int16)
    side = a[:, 3*w//4:w-5]
    colors, counts = np.unique(side.reshape(-1, 3), axis=0, return_counts=True)
    for color in colors[np.argsort(-counts)[:3]]:
        exact = (side == color).all(2)
        rail = exact.mean(1) >= .85
        runs = _ink_runs(rail)
        for top, end in runs:
            if top > 4 or not 21 <= end-top <= 48 or end >= len(a)-2:
                continue
            if ((a[end+1:len(a)] != color).any(2).mean(1) > .9).sum() < 2:
                continue
            delta = np.abs(side[top:end] - color).max(2)
            for cut in (48, 84, 120, 160):
                high = delta >= cut
                ranges = _ink_runs(high.any(0))
                if len(ranges) != 3 or np.ptp(np.diff(ranges[:, 0])) > 3:
                    continue
                glyphs, middles = [], []
                for left, right in ranges:
                    glyph = high[:, left:right]
                    y = np.flatnonzero(glyph.any(1))
                    glyphs.append(glyph[y[0]:y[-1]+1])
                    middles.append((int(y[0])+int(y[-1]))/2)
                dash, square, close = glyphs
                n = square.shape[1]
                if not 7 <= n <= 22 or np.ptp(middles) > 1.5 or any(abs(g.shape[1]-n)>1 for g in glyphs):
                    continue
                if dash.shape[0] > 3 or not dash.all() or square.shape != (n,n) or close.shape != (n,n):
                    continue
                outline = np.ones((n, n), bool)
                outline[1:-1, 1:-1] = False
                diagonals = np.eye(n, dtype=bool) | np.fliplr(np.eye(n, dtype=bool))
                if np.array_equal(square, outline) and np.array_equal(close, diagonals):
                    return True
    return False


def _desktop_cropped_controls(pixels, palette):
    """Confirm classic desktop controls even when title buttons were cropped."""
    h, w = pixels.shape
    if h < 60 or w < 92:
        return False
    rgb = palette[pixels].astype(np.int16)
    gray = rgb.mean(2)
    neutral = np.ptp(rgb, axis=2) <= 16
    center = np.s_[:, w//8:7*w//8]
    q, near = gray[center], neutral[center]
    pale = ((q >= 244) & near).mean(1)
    rim = ((q >= 145) & (q <= 174) & near).mean(1)
    recess = ((q >= 91) & (q <= 119) & near).mean(1)
    for top in np.flatnonzero((rim[:-1] >= .88) & (recess[1:] >= .88)) + 2:
        if not 12 <= top <= h-48 or (pale[top:top+48] >= .58).mean() < .82:
            continue
        wall = gray[top:top+48, :max(8, w//7)]
        side = ((wall >= 146) & (wall <= 174)).mean(0)
        if not ((side[:-1] > .82) & ((wall >= 244).mean(0)[1:] > .91)).any():
            continue
        # The list owns repeated, exactly rasterized markers on an indented
        # row grid. A pale dialogue box and isolated diamonds are not enough.
        dark = rgb[top:top+132, :max(36, min(w//2, 144))].max(2) < 32
        for size in range(3, 7):
            cols = np.arange(-size, size+1)
            diamond = (abs(cols[:, None]) + abs(cols)) <= size
            tip = dark[:len(dark)-2*size, size:-size]
            yy, xx = np.nonzero(tip & ~dark[:len(tip), size-1:-size-1] & ~dark[:len(tip), size+1:1-size])
            markers = {(int(y), int(x)) for y, x in zip(yy, xx)
                       if np.array_equal(dark[y:y+2*size+1, x:x+2*size+1], diamond)}
            for y, x in markers:
                for pitch in range(2*size+2, 2*size+7):
                    rows = [{u for v, u in markers if v == y+i*pitch and (u-x)%pitch == 0}
                            for i in (1, 2, 3)]
                    if all(rows) and len({x}.union(*rows)) >= 2:
                        return True

    # Mirrored arrows in three recessed numeric steppers on the same column
    # are independent witnesses even if an overlapping dialog owns the text.
    dark = rgb.max(2) < 48
    tip = np.array([[0, 0, 1, 0, 0], [0, 1, 1, 1, 0], [1]*5], bool)
    center = dark[5:-24, 5:-8]
    ry, rx = np.nonzero(center & ~dark[5:-24, 4:-9] & ~dark[5:-24, 6:-7]
                        & dark[7:-22, 3:-10] & dark[7:-22, 7:-6])
    controls = defaultdict(set)
    for y, x in zip(ry+5, rx+5):
        if not np.array_equal(dark[y:y+3, x-2:x+3], tip):
            continue
        for spacing in range(7, 15):
            b = y + spacing
            if not np.array_equal(dark[b:b+3, x-2:x+3], tip[::-1]):
                continue
            trim = gray[y-3:b+6, x-4:x+5]
            bevel = (trim >= 65) & (trim <= 174)
            if ((trim[:3] > 220).mean() > .75 and (trim[-3:] > 220).mean() > .64
                    and (bevel.sum(1) >= 7).any()):
                seen = controls[x, spacing]
                seen.add(int(y))
                if len(seen) >= 3 and max(seen)-min(seen) >= 2*(spacing+5):
                    return True
    return False


def _lone_match_in_unproved_compact_rows(a, bearings, region):
    """Reject a stray cell inside a block of shorter, unproved source lettering."""
    h,w=a.shape
    if not (48<=h<=96 and 96<=w<=240 and region.get("uncertain")
            and region.get("kind")=="fixed" and not region.get("frame")
            and region["height"]==16 and 5<=region["width"]<=10
            and region.get("shadow") is None
            and len(COLOR.sub("",region["text"]).strip())==1):
        return False
    bg=a[0,0]
    ink=a!=bg
    if not len(np.unique(a))==2 or ink[:,[0,-1]].any() or ink[[0,-1],:].any():
        return False
    y=np.flatnonzero(ink.any(1))
    rows=np.split(y,np.flatnonzero(np.diff(y)>1)+1)
    if (len(rows)!=3 or not 7<=len(rows[0])<=9
            or any(len(r)!=len(rows[0]) for r in rows)):
        return False
    gap1=int(rows[1][0]-rows[0][0])
    gap2=int(rows[2][0]-rows[1][0])
    if not (gap1==gap2 and 9<=gap1<=12
            and region["y"]<=rows[0][0] and region["y"]+16>rows[0][-1]):
        return False
    for band in rows:
        raw=ink[band]
        cols=np.flatnonzero(raw.any(0))
        if len(cols)<26 or cols[-1]-cols[0]<36:
            return False
        for shift in range(17-len(band)):
            cell=np.pad(raw,((shift,16-shift-len(band)),(0,0)))
            if _spaced_line(cell,bearings.strokes,compact=True) is not None:
                return False
    return True


def _tiny_fragment_inside_witnessed_run(a, r):
    """A thin exact match is not editable on its own inside a larger source line."""
    if r.get('kind') != 'fixed' or r.get('frame') or not 1 <= r['width'] <= 8:
        return False
    height, width = a.shape
    shade = r.get('shadow')
    if shade is None or not (12 <= height <= 96 and 48 <= width <= 400):
        return False
    bg=int(np.bincount(a.ravel()).argmax())
    if shade==bg:return False
    mask=(a!=bg)&(a!=shade);cast=a==shade
    shadow = _cast_shadow(mask)
    if not np.array_equal(shadow,cast):return False
    y,x,w,h=(r[k] for k in ('y','x','width','height'))
    if not 0 <= y < y+h <= height or min(x,width-(x+w)) < 12:
        return False
    # Both immediate flanks must be real strokes on the same scanlines,
    # not a border or a detached control to one side.
    visible=mask[y:y+h]
    left=np.flatnonzero(visible[:,max(0,x-32):x].any(0));right=np.flatnonzero(visible[:,x+w:x+w+32].any(0))
    if len(left)<12 or len(right)<12:return False
    if min(32,x)-left[-1]>3 or right[0]>=3:return False
    l=max(0,x-32)+int(left[-1]);e=x+w+int(right[0])
    for q in (visible[:,max(0,l-8):l+1],visible[:,e:e+9]):
        if q.sum()<12 or q.any(1).sum()<6:return False
    return True


def _separate_exact_labels_from_sparse_art(a,palette,bearings,regions):
    """Do not export glyph-like fragments of a geometrically separate drawing."""
    h,w=a.shape
    if not (120<=h<=480 and 120<=w<=640 and 1<=len(regions)<=14):
        return regions
    count=np.bincount(a.ravel())
    colors=np.flatnonzero(count)
    counts=count[colors]
    if len(colors)!=2 or counts.max()*20<a.size*19:
        return regions
    bg,fg=colors[np.argsort(counts)[::-1]]
    if np.max(np.abs(palette[fg].astype(np.int16)-palette[bg]))<140:
        return regions
    ink=a==fg
    claims={}
    for axis in (0,1):
        view=ink if axis==0 else ink.T
        active=np.flatnonzero(view.any(1))
        gaps=np.flatnonzero(np.diff(active)>=3)
        for i in gaps:
            end,start=int(active[i])+1,int(active[i+1])
            if axis==1 and start-end<12:
                continue
            for flip in (False,True):
                textbar=view[:end] if flip else view[start:]
                drawing=view[start:] if flip else view[:end]
                ty,tx=np.nonzero(textbar)
                ay,ax=np.nonzero(drawing)
                if not len(ty) or not len(ay):
                    continue
                ah,aw=np.ptp(ay)+1,np.ptp(ax)+1
                if (ah<75 or aw<90 or len(ay)*10>=ah*aw or len(set(ay))<55):
                    continue
                offset=0 if flip else start
                (ys,xs)=((ty+offset,tx) if axis==0 else (tx,ty+offset))
                t,E,l,R=int(min(ys)),int(max(ys))+1,int(min(xs)),int(max(xs))+1
                if not (9<=E-t<=12 and 66<=R-l<=220):
                    continue
                old_text=[];bad=[]
                for q in regions:
                    x,y,qw,qh=(q[k] for k in ("x","y","width","height"))
                    p0,pend=(y,y+qh) if axis==0 else (x,x+qw)
                    text_side=(pend<=end if flip else p0>=start-2)
                    art_side=(p0>=start if flip else pend<=start)
                    if text_side and l-2<=x and x+qw<=R+3 and t-3<=y<E and q.get("kind")=="fixed":
                        old_text.append(q)
                    elif art_side and q.get("kind")=="fixed" and not q.get("frame"):
                        txt=COLOR.sub("",q["text"]).strip()
                        jp=sum(has_japanese_letters(c) for c in txt)
                        neighbors=(ink[max(0,y-8):y,x:x+qw].any(),
                                   ink[y+qh:y+qh+8,x:x+qw].any(),
                                   ink[y:y+qh,max(0,x-12):x].any(),
                                   ink[y:y+qh,x+qw:x+qw+12].any())
                        if sum(neighbors)>=1 and ((jp<=2 and q.get("uncertain")) or (jp<=3 and 6*jp<len(txt))):
                            bad.append(q)
                        else:
                            break
                    else:
                        break
                else:
                    if not bad:
                        continue
                    xl,xr=max(0,l-3),min(w,R+5)
                    src=ink[t:E,xl:xr]
                    hits=[]
                    for pad in range(17-(E-t)):
                        q=_spaced_line(np.pad(src,((pad,16-(E-t)-pad),(0,0))),bearings.strokes)
                        if q:
                            hits.append((pad,q))
                    if len(hits)!=1:
                        continue
                    pad,(dx,seq)=hits[0]
                    text="".join(c for c,_,_ in seq)
                    if sum(has_japanese_letters(c) for c in text)<5:
                        continue
                    if old_text:
                        if len(old_text)!=1 or COLOR.sub("",old_text[0]["text"])!=text:
                            continue
                        kept = old_text[0]
                        only_style = list(kept.get("styles",{}))
                        if len(only_style)==1 and only_style[0].startswith("#"):
                            kept = dict(kept,source_default_style=only_style[0])
                        claims[(0,tuple(sorted(map(id,bad))))]=([kept],bad,None)
                        continue
                    x=xl+dx;width=max(i+j for _,i,j in seq)
                    if not x<=l<R<=x+width<=w or E>t+12 or t+12>h:
                        continue
                    # The left/right partition proves separation; verify our
                    # writable band against the exact foreground or flat fill.
                    tile=a[t:t+12,x:x+width]
                    if np.count_nonzero(tile==fg)!=len(ys):
                        continue
                    mask=tile==fg
                    q=_small_bitmap_region(a,palette,(),_sample_styles,x,t,width,12,mask,bg,list(seq),
                                           None,12,[x,t,x+width,t+12],"left",np.zeros_like(mask))
                    q.pop("font_size",None)
                    if len(q.get("styles",{}))!=1:
                        continue
                    q["source_default_style"]=next(iter(q["styles"]))
                    claims[(x,t,width,tuple(sorted(map(id,bad))))]=(old_text,bad,q)
    if len(claims)!=1:
        return regions
    keep,_,new=next(iter(claims.values()))
    return keep+[new] if new is not None else keep


def _sparse_cell_illustration(pixels, bearings, regions):
    """Keep incidental matches out of a sparsely drawn, glyph-grid illustration."""
    # On an otherwise unread page, a column of isolated glyphs interleaved
    # with dense unrecognised lines is not a set of independent labels.
    if len(regions) >= 4 and all(r.get("shadow") is None and r["width"] <= 36
                                 and r.get("kind") == "fixed" and not r.get("frame") for r in regions):
        columns = defaultdict(list)
        for r in regions:
            if len(COLOR.sub("", r["text"])) == 1:
                columns[r["x"]].append(r["y"])
        for ys in columns.values():
            if len(ys) < 4 or len(set(np.diff(sorted(ys)))) != 1:
                continue
            bg = pixels[0, 0]
            if all(y >= 12 and (pixels[y-12:y] != bg).any(0).sum() > pixels.shape[1] // 2 for y in ys):
                return True
    if not regions or any(not q.get("uncertain") or q.get("frame") or q.get("spills")
                          or q.get("shadow") is not None or q.get("kind") != "fixed"
                          or q["height"] != 16 or not q.get("ink") for q in regions):
        return False
    h, w = pixels.shape
    if min(h, w) < 120:
        return False
    bg = pixels[0, 0]
    if not np.all(pixels[np.ix_([0, h-1], [0, w-1])] == bg):
        return False
    if np.count_nonzero(pixels == bg) * 20 < 19 * pixels.size:
        return False
    marks = set()
    for q in regions:
        x, y, width = q["x"], q["y"], q["width"]
        if not (0 <= x <= w-width and 0 <= y <= h-16 and q.get("clip_top", 0) == 0):
            return False
        raw = _unpack_pixels(q["ink"])
        mask = np.unpackbits(raw, count=16*width).reshape(16, width).astype(bool)
        marks.update(np.unique(pixels[y:y+16, x:x+width][mask]))
    if len(marks) != 1 or bg in marks:
        return False
    ink = pixels == next(iter(marks))
    ys, xs = np.nonzero(ink)
    if not len(ys) or np.ptp(ys) < 120 or np.ptp(xs) < 120:
        return False
    gaps = np.flatnonzero(~ink[ys[0]:ys[-1]+1].any(1)) + ys[0]
    counts = np.bincount(gaps % 12, minlength=12)
    phase = int(counts.argmax())
    if counts[phase] < 5 or (counts[phase] + max(counts[(phase-1) % 12], counts[(phase+1) % 12])) < len(gaps) * .85:
        return False
    strips, dense = [], []
    for y in range(phase, h, 12):
        mask = ink[y+1:y+12]
        cols = np.flatnonzero(mask.any(0))
        if not len(cols):
            continue
        left, right = int(cols[0]), int(cols[-1])
        strips.append((left, right, left + right, int(mask.sum()), right-left+1))
        if mask.sum() >= right-left+1:
            dense.append(mask)
    if len(strips) < 10 or sum(z[3] < z[4] for z in strips)*5 < 4*len(strips):
        return False
    for axis in range(3):
        edges = np.array([z[axis] for z in strips])
        if any((np.abs(edges - x) <= 2).sum() * 3 >= 2 * len(edges) for x in edges):
            return False
    # A whole line shields the file; a few local matches do not prove a line.
    for mask in dense:
        for top in range(17-len(mask)):
            probe = np.pad(mask, ((top, 16-len(mask)-top), (0, 0)))
            if _spaced_line(probe, bearings.strokes):
                return False
    return True
