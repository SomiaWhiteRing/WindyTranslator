"""Compose a single scan from windows, line matches and verified source pixels."""

import re
import unicodedata
import zlib
from collections import Counter, defaultdict

import numpy as np
from PIL import Image

from core.engines.rm_small_text import (
    complete_spaced_ten_rows,
    framed_small_strip,
    small_balloon_regions,
    small_barred_prose,
    small_comparison_labels,
    small_key_legend,
    small_misaki_shadow_grid,
    small_outlined_strip,
    small_panel_labels,
    small_regions,
    small_shadowless_captions,
    small_shadowless_diagram_labels,
    small_strip,
    split_ink_strip,
)
from core.utils.text_processing import has_japanese_letters

from . import captions, decoration, joining, menus, outlines, templates, windows
from . import fields as field_reader
from . import labels as label_reader
from .bitmap import (
    _MS_UI_GOTHIC,
    _PICTURE_COLORED_ENEMY_LATIN,
    COLOR,
    _first_bearings,
    _geometry,
    _indexed,
    _ink_edges,
    _ink_runs,
    _pack_pixels,
    _palette,
    _plain_lines,
    _sample_styles,
    _shift_ink,
    _styled_lines,
    _unpack_mask,
    _unpack_pixels,
    load_image,
)
from .layout import (
    _align_cell_fields,
    _center_strip_bounds,
    _single_picture_type,
    _verify_file_spaces,
    default_placement,
)


def _missing_first_table_fields(image, a, tables, regions, bearings, existing, profiles):
    brackets = re.compile(r"【[一-鿿ぁ-ゖァ-ヺー]{1,4}】")
    fields = {(q["x"],q["y"],q["width"]):q for q in regions
              if q["height"] == 16 and brackets.fullmatch(COLOR.sub("",q["text"]))}
    if len(fields) < 2:
        return []
    recovered = []
    for (x, second, w), peer in fields.items():
        y = second-16
        below = fields.get((x,second+16,w))
        shade = peer["shadow"]
        if y < 3 or shade is None or not below or below["shadow"] != shade or w > 60:
            continue
        if not any(q["y"] == y and q["height"] == 16 and 4 <= x-q["x"]-q["width"] <= 50
                   for q in regions):
            continue
        if any(q["x"]<x+w and q["x"]+q["width"]>x and q["y"]<y+16 and q["y"]+q["height"]>y
               for q in (*regions,*existing)):
            continue
        box = a[y:y+16,x:x+w]
        bg = int(box[0,0])
        rail = a[y-3:y,x:x+w]
        if not (np.all(rail == rail[:,:1]) and np.all(rail != bg)):
            continue
        ink = (box!=bg) & (box!=shade)
        if not ink.any() or len(np.unique(box)) != 3:
            continue
        cast = _shift_ink(ink)
        if not np.array_equal(cast & ~ink, box==shade):
            continue
        crop = image.crop((x,y,x+w,y+16))
        found = recognize(crop, tables, bearings=bearings, profiles=profiles)
        if not found or found[1] != 1 or len(found[2]) != 1:
            continue
        field = found[2][0]
        if (field["x"],field["y"],field["width"],field["height"],field["shadow"]) != (0,0,w,16,shade):
            continue
        if (not brackets.fullmatch(COLOR.sub("",field["text"]))
                or zlib.decompress(bytes.fromhex(field["ink"])) != np.packbits(ink).tobytes()):
            continue
        field.update(x=x,y=y,uncertain=False,preserve_right_margin=True,limits=[x,y,x+w,y+16],
                     placement={"align":"right","bounds":[x,y,x+w,y+16]})
        recovered.append(field)
    return recovered


def _isolated_banner_rows(image, a, tables, profiles, bearings, regions):
    """Retry isolated lettering bands in tall, flat-background panels."""
    h,w=a.shape
    if h<4*w or h<400 or not 64<=w<=640 or len(regions)<5:
        return []
    edges=np.bincount(np.concatenate((a[:,0],a[:,-1])),minlength=256)
    bg=int(edges.argmax())
    if edges[bg]*10 < 19*h:
        return []
    active=(a != bg).any(axis=1)
    seams=_ink_edges(active)
    boxes=[(r["y"],r["y"]+r["height"]) for r in regions]
    results=[]
    for y,b in seams.reshape(-1,2).tolist():
        top,bottom=y-2,b+3
        if (not 10<=b-y<=11 or top<0 or bottom>h
                or active[top:y].any() or active[b:bottom].any()
                or any(top<last and first<bottom for first,last in boxes)):
            continue
        band=a[top:bottom]
        pen=band!=bg
        _,xs=np.nonzero(pen)
        # Centered, two-colour lines only. Decorative logos and nearby URLs
        # must pass the ordinary glyph matcher independently; no OCR guessing.
        if (len(xs)<35 or abs(int(xs.min()+xs.max()+1)-w)>8
                or np.unique(band[pen]).size!=1):
            continue
        crop=recognize(image.crop((0,top,w,bottom)),tables,profiles=profiles,bearings=bearings)
        if not crop or crop[1]!=1 or len(crop[2])!=1:
            continue
        row=crop[2][0]
        x,t=row["x"],row["y"]
        width,height=row["width"],row["height"]
        known={"text","x","y","width","height","background","shadow","spills",
               "advances","ink","ink_palette","styles","atlas","kind","placement","limits","uncertain"}
        plain=COLOR.sub("",row["text"])
        if (row.keys()-known or t!=0 or height!=bottom-top or row.get("shadow") is not None
                or "\n" in plain or not has_japanese_letters(plain)):
            continue
        mask=_unpack_mask(row["ink"], count=height*width).reshape(height,width).astype(bool)
        if mask.sum()!=pen.sum() or not np.array_equal(mask,pen[:,x:x+width]):
            continue
        row.update(y=top,placement={"align":"center","bounds":[0,top,w,bottom]}, limits=[0,top,w,bottom])
        results.append(row)
    return results


def _separate_hud_fields(image, a, tables, profiles, bearings, regions):
    """A long blank gutter separates distinct caption/value fields."""
    if len(regions) != 1 or not 16 <= a.shape[0] <= 64:
        return None
    old = regions[0]
    x, y, w, h = _geometry(old)
    if (h != 16 or old.get("kind") != "fixed" or not old.get("uncertain")
            or old.get("preserved_pixels") or old.get("clip_top") or len(old["advances"]) != 1):
        return None
    line = COLOR.sub("", old["text"])
    field = re.compile(r"[^\s:：]{1,8}[:：]")
    if len(line) != len(old["advances"][0]) or not field.match(line):
        return None
    edges = x + np.r_[0, np.cumsum(old["advances"][0])]
    splits = []
    desired = []
    start = 0
    for gap in re.finditer(r"[ 　]{3,}", line):
        if not field.match(line, gap.end()):
            continue
        left, right = int(edges[gap.start()]), int(edges[gap.end()])
        if right - left < 36 or not x < left < right < x + w:
            continue
        gutter = a[y:y+h, left+1:right-1]
        if not np.all(gutter == gutter[0, 0]):
            continue
        desired.append(line[start:gap.start()])
        start = gap.end()
        splits.append((left+right) // 2)
    if not splits:
        return None
    desired.append(line[start:])
    out = []
    for left, right, literal in zip([0, *splits], [*splits, image.width], desired):
        found = recognize(image.crop((left, 0, right, image.height)), tables,
                          profiles=profiles, bearings=bearings, sheet=True)
        if not found or found[1] != 1 or len(found[2]) != 1:
            return None
        r = found[2][0]
        if (r["y"] != y or "".join(COLOR.sub("", r["text"]).split()) != "".join(literal.split())):
            return None
        r["x"] += left
        for box in (r.get("limits"), r.get("placement", {}).get("bounds")):
            if box:
                box[0] += left
                box[2] += left
        out.append(r)
    return out


def _terminal_window_frame(image, pixels, tables, profiles, bearings, regions, window_tiles):
    """Re-read an isolated final window when the animated frames are proved."""
    height, width = pixels.shape
    if len(regions) != 1 or height < 144 or height <= width:
        return None
    old = regions[0]
    bg = pixels[0, 0]
    if not (np.all(pixels[:, 0] == bg) and np.all(pixels[:, -1] == bg)):
        return None
    body = pixels != bg
    bands = _ink_runs(body.any(1))
    if not 3 <= len(bands) <= 24 or height % len(bands):
        return None
    pitch = height // len(bands)
    indices = np.arange(len(bands))
    if (pitch < 48 or not np.all(np.diff(bands.sum(1)) == 2*pitch)
            or not np.array_equal(bands[:, 0] // pitch, indices)
            or not np.array_equal((bands[:, 1] - 1) // pitch, indices)):
        return None
    top, bottom = map(int, bands[-1])
    if not top <= old["y"] <= old["y"] + old["height"] <= bottom or bottom - top > 128:
        return None
    columns = np.flatnonzero(body[top:bottom].any(0))
    left, right = int(columns[0]), int(columns[-1]) + 1
    if (left < 4 or right > width - 4 or any(
            not body[y:end, left].any() or not body[y:end, right-1].any()
            or body[y:end, :left].any() or body[y:end, right:].any() for y, end in bands)):
        return None
    crop = image.crop((left, top, right, bottom))
    found = recognize(crop, tables, profiles=profiles, bearings=bearings, window_tiles=window_tiles)
    if not found or found[1] != 1 or not 2 <= len(found[2]) <= 6:
        return None
    reads = found[2]
    if (any(r.get("kind") != "fixed" or len(r["advances"]) != 1 for r in reads)
            or sum(r["text"] == old["text"] and r["x"] + left == old["x"]
                   and r["y"] + top == old["y"] for r in reads) != 1):
        return None
    offset = (left, top, left, top)
    for r in reads:
        r["x"] += left
        r["y"] += top
        if "limits" in r:
            r["limits"] = [v + d for v, d in zip(r["limits"], offset)]
        if "bounds" in r.get("placement", {}):
            r["placement"]["bounds"] = [v + d for v, d in zip(r["placement"]["bounds"], offset)]
    return reads


def _flat_pitched_card(image, a, tables, profiles, bearings, regions, *, band_limits=(3,8), partial=False):
    """Recover densely stacked monochrome lines on a proved flat panel."""
    h, w = a.shape
    if h < 36 or w < 48 or not regions:
        return None
    bg = a[0, -1]
    if not np.all(a[:, -1] == bg):
        return None
    active = a != bg
    edges = _ink_edges(active.any(axis=1))
    bands = edges.reshape(-1, 2)
    if not band_limits[0] <= len(bands) <= band_limits[1] or not 9 <= (bands[:, 1] - bands[:, 0]).min():
        return None
    steps = np.diff(bands[:, 0])
    pitch = int(steps.min())
    # A full blank cell separates paragraphs without changing their pitch.
    if (not 11 <= pitch <= 14 or np.any(steps % pitch)
            or not np.all(bands[:, 1] - bands[:, 0] < pitch)
            or int(bands[-1, 0]) + pitch > h or np.unique(a[active]).size != 1):
        return None
    # Only repair a demonstrably incomplete existing result; do not replace
    # a known good multiline result or choose a new decorative-text mode.
    if len(regions) >= len(bands) or any(len(r["advances"]) != 1 for r in regions):
        return None
    recovered = []
    bands_read = []
    for first, last in bands.tolist():
        # Allocate the background gap to the preceding line. Each replacement
        # stays within its physical cell independently of font bearing.
        stop = first + pitch
        crop = recognize(image.crop((0, first, w, stop)), tables, profiles=profiles,
                         bearings=bearings, sheet=True)
        if not crop or crop[1] != 1 or len(crop[2]) != 1:
            if partial:
                continue
            return None
        r = crop[2][0]
        x, y, width, height = (r[k] for k in ("x", "y", "width", "height"))
        if (len(r["advances"]) != 1 or r["shadow"] is not None
                or r.get("spills") or r.get("preserved_pixels")
                or r.get("source_baselines") or not has_japanese_letters(COLOR.sub("", r["text"]))
                or y + height > pitch):
            if partial:
                continue
            return None
        ink = _unpack_mask(r["ink"], count=16 * width).reshape(16, width).astype(bool)
        clip = r.get("clip_top", 0)
        physical = active[first:stop]
        if (ink.sum() != physical.sum()
                or not np.array_equal(ink[clip:clip+height], physical[y:y+height, x:x+width])):
            if partial:
                continue
            return None
        r["y"] += first
        for box in (r.get("limits"), r.get("placement", {}).get("bounds")):
            if box is not None:
                box[1] += first
                box[3] += first
        recovered.append(r)
        bands_read.append((first,last))

    # Do not trade away an already decoded fragment. Associate it with
    # the physical ink band, not merely a possibly clipped 16px rectangle.
    def normalize(value):
        return re.sub(r"\s+", "", COLOR.sub("", value))

    known = []
    for old in regions:
        old_ink = _unpack_mask(old["ink"], count=16 * old["width"]).reshape(16, old["width"])
        ink_y = np.flatnonzero(old_ink.any(axis=1)) + old["y"] - old.get("clip_top", 0)
        if not len(ink_y):
            return None
        known.append((old,int(ink_y[0]),int(ink_y[-1]),normalize(old["text"])))

    if not partial:
        if any(not any(first <= top <= bottom < last and literal in normalize(new["text"])
                       for (first,last),new in zip(bands_read,recovered))
               for _,top,bottom,literal in known):
            return None
        return recovered

    # A reading is independent when it owns a complete source ink band.
    # An unreadable sibling remains stock art; don't erase mismatching old text.
    accepted, replaced = [], set()
    for (first,last),new in zip(bands_read,recovered):
        conflicts = [(old,top,bottom,literal) for old,top,bottom,literal in known
                     if top < first+pitch and bottom >= first]
        if any(not (first <= top <= bottom < last and literal
                    and literal in normalize(new["text"])) for _,top,bottom,literal in conflicts):
            continue
        accepted.append(new)
        replaced.update(id(old) for old,_,_,_ in conflicts)
    if len(accepted) < 2 or len(accepted) <= len(replaced):
        return None
    return [old for old in regions if id(old) not in replaced] + accepted


def _framed_flat_pitched_card(image, a, tables, profiles, bearings, regions):
    # Keep titles and other artwork outside an independently proved box
    # out of the two-color row projection.
    h, w = a.shape
    if not regions or not (48 <= h <= 384 and 72 <= w <= 640):
        return None
    bg = a[0, 0]
    if not (a[:, 0] == bg).all() or not (a[:, -1] == bg).all():
        return None
    wide = np.flatnonzero((a != bg).sum(1) >= .80*w)
    for top, bottom in zip(wide[:-1], wide[1:]):
        if not 37 <= bottom-top <= h-2 or not np.array_equal(a[top],a[bottom]):
            continue
        rails = np.flatnonzero(a[top] != bg)
        l,r = int(rails[0]),int(rails[-1])
        color = a[top,l]
        if (not (a[top,l:r+1] == color).all()
                or not (a[top:bottom+1,[l,r]] == color).all()):
            continue
        x,y = l+1,int(top)+1
        body = a[y:bottom,x:r]
        if not (body[:,0] == bg).all() or not (body[:,-1] == bg).all():
            continue
        contained, outside, original, clipped = [], [], {}, set()
        for row in regions:
            if row['y'] < bottom and row['y']+row['height'] > y:
                if (not y <= row['y'] or row['y']+row['height'] > bottom
                        or not x <= row['x'] < r):
                    break
                local = dict(row,x=row['x']-x,y=row['y']-y)
                if row['x']+row['width'] > r:
                    # A logical final cell can extend beyond its real ink.
                    # Only replace it if the old drawing was already clipped
                    # inside the rails and the excess contains no owned pixels.
                    bounds = row.get('limits')
                    if (not bounds or not (x <= bounds[0] < bounds[2] <= r
                            and y <= bounds[1] < bounds[3] <= bottom)
                            or row.get('kind') != 'fixed' or len(row.get('advances',())) != 1
                            or row.get('shadow') is not None or not row.get('ink')
                            or any(row.get(key) for key in ('spills','preserved_pixels','source_baselines'))):
                        break
                    width = row['width']
                    mask = _unpack_mask(row['ink'], count=width*16).reshape(16,width)
                    if mask[:,r-row['x']:].any():
                        break
                    clipped.add(id(local))
                contained.append(local)
                original[id(local)] = row
            else:
                outside.append(row)
        else:
            found = _flat_pitched_card(image.crop((x,y,r,int(bottom))),body,
                                       tables,profiles,bearings,contained,band_limits=(2,12),partial=True)
            if not found or any(id(row) in clipped for row in found):
                continue
            for row in found:
                if id(row) in original:
                    outside.append(original[id(row)])
                    continue
                row['x'] += x
                row['y'] += y
                for box in (row.get('limits'),row.get('placement',{}).get('bounds')):
                    if box is not None:
                        box[0] += x
                        box[2] += x
                        box[1] += y
                        box[3] += y
            return outside + found
    return None


def _witnessed_double_core(image,pixels,tables,bearings,profiles,tiles):
    """Find a unique exact 2x raster when narrow, irregular matte edges were added."""
    h, w = pixels.shape
    if not (50 <= h <= 496 and 128 <= w <= 656) or (h%2==0 and w%2==0):
        return None
    cores = {}
    for dy in (0,1):
        for dx in (0,1):
            a=pixels[dy:dy+(h-dy)//2*2,dx:dx+(w-dx)//2*2]
            grid=a[::2,::2]
            mismatch=(grid!=a[::2,1::2])|(grid!=a[1::2,::2])|(grid!=a[1::2,1::2])
            if mismatch[4:-4,4:-4].any():
                continue
            gh,gw=grid.shape
            # Resolve conflicting trims at corners by keeping the largest exact rectangle.
            choices = []
            for t in range(5):
                for j in range(5):
                    body=mismatch[t:gh-j]
                    x=np.flatnonzero(body.any(0))
                    if ((x>=4)&(x<gw-4)).any():continue
                    left=max((int(c)+1 for c in x if c<4),default=0)
                    right=min((int(c) for c in x if c>=gw-4),default=gw)
                    if (left or right!=gw or t or j):
                        choices.append(((gh-t-j)*(right-left),left,t,right,gh-j))
            if not choices:continue
            best=max(a for a,*_ in choices)
            wins=[q for q in choices if q[0]==best]
            if len(wins)!=1:continue
            _,l,t,r,b=wins[0]
            if not 60 <= r-l <= 328 or not 24 <= b-t <= 248:continue
            raw=grid[t:b,l:r]
            if np.unique(raw).size<9 or (raw[:,1:]!=raw[:,:-1]).sum()<80 or (raw[1:]!=raw[:-1]).sum()<80:
                continue
            cores[(dx+2*l,dy+2*t)]=raw
    if len(cores)!=1:return None
    (dx,dy),raw=next(iter(cores.items()))
    sample=Image.fromarray(raw);sample.putpalette(image.getpalette());sample.info.update(image.info)
    found=recognize(sample,tables,profiles=profiles,bearings=bearings,window_tiles=tiles,_check_cropped_scale=False)
    if not found or found[1]!=1:return None
    ysize,xsize=raw.shape
    pad=8
    for r in found[2]:
        if r.get("kind")!="fixed" or r.get("frame") or r.get("sample_phase") or r.get("uncertain"):
            return None
        x,y,ww,hh=(r[k] for k in ("x","y","width","height"))
        if not (0<=x<x+ww<=xsize and 0<=y<y+hh<=ysize):return None
        placement=default_placement(r)
        pbound=placement["bounds"]
        oldlimits=r.get("limits",pbound)
        for key,box in [("placement",pbound),("limits",oldlimits)]:
            l,t,right,bottom=box; l=max(0,l); t=max(0,t); right=min(xsize,right);bottom=min(ysize,bottom)
            if not l<right or not t<bottom:return None
            bounds=[l+pad,t+pad,right+pad,bottom+pad]
            if key=="placement":r[key]={**placement,"bounds":bounds}
            else:r[key]=bounds
        r.update(x=x+pad,y=y+pad,sample_phase=[dx,dy,pad])
    return image,2,found[2]


def _cropped_double_read(image, pixels, tables, bearings, profiles, window_tiles):
    """Read the intact 2x raster in a cropped or separately framed image."""
    height, width = pixels.shape
    # Test the native artwork inside the usual eight-pixel window margin.
    inside = pixels[16:height-height%2-16, 16:width-width%2-16]

    def doubled(grid):
        ref = grid[::2, ::2]
        return ref.size and all(np.array_equal(ref[:part.shape[0], :part.shape[1]], part)
                                for y, x in ((0, 1), (1, 0), (1, 1))
                                if (part := grid[y::2, x::2]).size)

    # A cropped last row or column can leave a partial final 2x cell.
    whole = bool((height % 2 or width % 2) and doubled(pixels))
    entire = whole or doubled(inside)
    phase = None
    if not entire:
        candidates = []
        for dy, dx in ((0, 1), (1, 0), (1, 1)):
            origin = pixels[0, 0]
            if (np.all(pixels[:dy, :] == origin) and np.all(pixels[:, :dx] == origin)
                    and doubled(pixels[dy:, dx:])):
                candidates.append((dx, dy))
        if len(candidates) == 1:
            phase = candidates[0]
    if not whole and phase is None and min(height, width) < 34:
        return None
    # A frame can have independently drawn art where none of the text is.
    # Require all four sides to confirm the same sampling phase in that case.
    if phase is None and not entire and not all(doubled(edge) for edge in
                                                (inside[:2], inside[-2:], inside[:, :2], inside[:, -2:])):
        return None
    if phase is not None:
        dx, dy = phase
        crop = pixels[dy::2, dx::2]
        # A physically cropped cell must not prevent an exact glyph match.
        # The temporary border is never part of the editable source image.
        pad = 8
        native = np.pad(crop, pad, constant_values=pixels[0, 0])
    else:
        native = pixels[::2, ::2]
    sample = Image.fromarray(native)
    sample.putpalette(image.getpalette())
    sample.info.update(image.info)
    found = recognize(sample, tables if entire or phase is not None else (), bearings=bearings, profiles=profiles,
                      window_tiles=window_tiles, _check_cropped_scale=False)
    if not found or found[1] != 1:
        return None
    if phase is not None:
        left, top, right, bottom = pad, pad, pad + crop.shape[1], pad + crop.shape[0]
        for region in found[2]:
            if region.get("kind") != "fixed" or region.get("frame"):
                return None
            placement = default_placement(region)
            l, t, r, b = placement["bounds"]
            bounds = [max(l, left), max(t, top), min(r, right), min(b, bottom)]
            if bounds[0] >= bounds[2] or bounds[1] >= bounds[3]:
                return None
            region["placement"] = {**placement, "bounds": bounds}
            l, t, r, b = region.get("limits", placement["bounds"])
            region["limits"] = [max(l, left), max(t, top), min(r, right), min(b, bottom)]
            region["sample_phase"] = [dx, dy, pad]
        return image, 2, found[2]
    for region in found[2]:
        x, y, w, h = _geometry(region)
        source = [x, y, x+w, y+h]
        for l, t, r, b in (source, region.get("limits", source),
                           region.get("placement", {}).get("bounds", source)):
            if not (0 <= l < r <= (width+whole)//2 and 0 <= t < b <= (height+whole)//2):
                return None
            if not doubled(pixels[2*t:2*b, 2*l:2*r]):
                return None
        if not entire:
            # Use only original ink colors; separately drawn art may already
            # fill the palette, so an approximate stock ramp may not render.
            styles = Counter(style for line in _styled_lines(region["text"])
                             for ch, style in line if not ch.isspace())
            if not styles or region.get("kind") != "fixed":
                return None
            style, count = styles.most_common(1)[0]
            if style not in region["styles"] or count*2 <= styles.total():
                return None
            region["source_default_style"] = style
    return image, 2, found[2]


def _read_matted_window(image, pixels, tables, profiles, bearings, tiles, regions):
    """Use the existing one-line reader on a physically bounded window."""
    h, w = pixels.shape
    if h < 32 or w < 36:
        return regions
    for y, adjacent in ((0, 32), (h-32, h-33)) if h > 32 else ((0, None),):
        view = pixels[y:y+32]
        for side in (0, -1):
            outer = view[0, side]
            if (np.any(view[:, side] != outer)
                    or adjacent is not None and np.any(pixels[adjacent] != outer)):
                continue
            xs = np.flatnonzero((view != outer).any(0))
            if not xs.size:
                continue
            left, right = int(xs[0]), int(xs[-1])+1
            if not 28 <= right-left <= 320 or max(left, w-right) < 4:
                continue
            pane = view[:, left:right]
            rim, shade = pane[4, 0], pane[4, -1]
            if (outer in (rim, shade) or np.any(pane[0, 4:-4] != rim)
                    or np.any(pane[4:-4, 0] != rim) or np.any(pane[-1, 4:-4] != shade)
                    or np.any(pane[4:-4, -1] != shade)):
                continue
            # A raised frame may use a second color on the two far edges.
            # A two-tone frame needs an opaque, consistent light/dark pair,
            # not merely a change in palette index at one side.
            if rim != shade:
                if image.mode != "P" or image.info.get("transparency") is not None:
                    continue
                palette = np.asarray(image.getpalette(), np.int16).reshape(-1, 3)
                if np.min(palette[rim] - palette[shade]) < 48:
                    continue
            read = recognize(image.crop((left, y, right, y+32)), tables, profiles=profiles,
                             bearings=bearings, window_tiles=tiles, _check_matted_window=False)
            if not read or read[1] != 1 or len(read[2]) != 1:
                continue
            q = read[2][0]
            l, t, r, b = q["x"], q["y"], q["x"]+q["width"], q["y"]+q["height"]
            text = COLOR.sub("", q["text"]).strip()
            if (q.get("frame") or rim != shade and (q.get("uncertain") or q.get("shadow") != shade)
                    or not (4 <= l < r <= right-left-4 and t == 8 and b == 24)
                    or sum(has_japanese_letters(ch) for ch in text) < 2):
                continue
            actual = [l+left, t+y, r+left, b+y]
            ll, tt, rr, bb = actual
            def overlaps(p):
                return p["x"] < rr and p["x"]+p["width"] > ll and p["y"] < bb and p["y"]+p["height"] > tt
            prior = [p for p in regions if overlaps(p)]
            if any(p["x"] < ll or p["x"]+p["width"] > rr or p["y"] < tt or p["y"]+p["height"] > bb
                   or COLOR.sub("", p["text"]).strip() not in text for p in prior):
                continue
            # The surrounding image remains fixed in size. The two native
            # interior rails define the full editable slot.
            q.update(x=ll, y=tt, kind="fixed", limits=actual,
                     placement={"bounds": actual.copy(), "align": "left"})
            return [p for p in regions if p not in prior] + [q]
    return regions


class _PictureReader:
    """Share one raster and font set across the successive matching passes."""

    def __init__(self, image, pixels, palette, colors, original_indexed, scale, *,
                 tables, profiles, bearings, existing, sheet, window_tiles):
        self.image = image
        self.pixels, self.palette, self.colors = pixels, palette, colors
        self.indexed = image if palette is not None else None
        self.original_indexed = original_indexed
        self.source_indexed = original_indexed and image.info.get("transparency") is None
        self.scale, self.sheet, self.existing = scale, sheet, existing
        self.tables, self.profiles, self.bearings = tables, profiles, bearings
        self.window_tiles = window_tiles

    def native_strip(self):
        a, palette = self.pixels, self.palette
        profiles, bearings, tables = self.profiles, self.bearings, self.tables
        image = self.image
        h, w = self.pixels.shape
        transparent = image.info.get("transparency")
        if h == 32 and (transparent is None or isinstance(transparent, int)
                        and not np.any(a[6:-6, 6:-6] == transparent)):
            label = windows._project_tiled_label(a, palette, tables, bearings)
            if label is not None:
                return [label]
        if 14 <= h <= 18:
            label = outlines._compact_cardinal_label(a, palette, bearings, transparent)
            if label is not None:
                return [label]
        if 15 <= h <= 30 and (transparent is None or isinstance(transparent, int) and not np.any(a == transparent)):
            label = outlines._complete_diagonal_outline_strip(a, palette, tables, bearings, profiles)
            if label is not None:
                return [label]
        if transparent is None:
            caption = outlines._flat_cardinal_caption(a, palette, tables, bearings)
            if caption is not None:
                return [caption]
            return captions._short_pitch_monochrome_list(a, palette, tables, bearings)

    def window_rows(self):
        a, palette = self.pixels, self.palette
        profiles, bearings, tables = self.profiles, self.bearings, self.tables
        image = self.image
        window_tiles = self.window_tiles
        h, w = self.pixels.shape
        regions = []
        bands = ()
        if h == 32 or (w, h) == (320, 80):
            bands = (0,)
        elif (w, h) == (320, 240):
            bands = (0, 80, 160)
        for band in bands:
            strict_frame = True
            if h == 240:
                # A full screen can put a menu label on a dialogue baseline by
                # coincidence. A near-continuous frame alone is not enough:
                # only an exact tiled background and glyph match can confirm it.
                panel = a[band : band + 80]
                side_edges = panel[:, 1:] != panel[:, :-1]
                seams = (panel[1:, 8:-8] != panel[:-1, 8:-8]).sum(axis=1)
                if not (
                    side_edges[:, :7].any(axis=1).sum() >= 40
                    and side_edges[:, -7:].any(axis=1).sum() >= 40
                    and seams[:4].max() >= w - 24
                    and seams[-4:].max() >= w - 24
                ):
                    continue
                strict_frame = seams[:4].max() == seams[-4:].max() == w - 16
            positions = (
                [(8, w - 8), (56, w - 5)]
                if h == 32
                else [(8, w - 8), (80, w - 8), (8, w - 72)]
            )
            nlines = 1 if h == 32 else 4
            hits = []
            for x, right in positions:
                if right - x < 12:
                    continue
                found = windows._region(a, x, band + 8, right, nlines, profiles) if strict_frame else None
                if not found and h == 240:
                    found = windows._tiled_dialogue_region(a, x, band + 8, right, profiles)
                if found:
                    # Do not mistake a decodable suffix/prefix for a whole box.
                    # Only a portrait or a blank margin may occupy the excluded side.
                    _, region = found
                    box = a[band + 8 : band + 8 + nlines * 16, 8 : w - 8]
                    excluded = np.ones(box.shape, dtype=bool)
                    excluded[:, x - 8 : right - 8] = False
                    if nlines == 4 and x == 80:
                        excluded[8:56, 8:56] = False
                    if nlines == 4 and right == w - 72:
                        excluded[8:56, w - 72 : w - 24] = False
                    if excluded.any():
                        ink_colors = np.unique(a[band + 8 : band + 8 + nlines * 16, x:right][region[5]])
                        if np.isin(box[excluded], ink_colors).any():
                            continue
                    hits.append(found)
            if h == 32 and not hits and w > 16:
                found = windows._system_window_line(a, palette, window_tiles, profiles, bearings)
                if not found:
                    found = windows._patterned_strip(a, palette, 8, w - 8, profiles)
                if found:
                    hits.append(found)
            if hits:
                _, region = max(hits, key=lambda pair: pair[0])
                if nlines == 1 and field_reader._KEYCAP.search("".join(ch for ch, _, _ in region[4][0])):
                    x, y, end = region[:3]
                    bounds = [x, y, end, y + 16]
                    for sub, _, _, _, _, placement, limits, _ in field_reader._separate_shortcuts(
                        [(region, a, y, y + 16, 0, None, bounds, False)]
                    ):
                        r = _sample_styles(sub, a, palette, tables)
                        r.update(kind="fixed", placement=placement, limits=limits)
                        regions.append(r)
                else:
                    rendered = _sample_styles(region, a, palette, tables)
                    if h == 240:
                        rendered["dialogue"] = True
                    regions.append(rendered)
        if not regions and h != 32:
            hit = windows._system_window_line(a, palette, window_tiles, profiles, bearings)
            if hit:
                region = _sample_styles(hit[1], a, palette, tables)
                region["kind"] = "fixed"
                regions.append(region)
        if (h, w) == (240, 320):
            regions.extend(windows._docked_window_reads(
                a, palette, tables, window_tiles, bearings, image.info.get("transparency")
            ))
        return regions

    def read_fields(self, regions, column_hints):
        a, palette = self.pixels, self.palette
        profiles, bearings = self.profiles, self.bearings
        indexed = self.indexed
        existing = self.existing
        h, w = self.pixels.shape
        # Preserve existing IDs and editable rectangles on an additive project scan.
        occupied = [
            (r["x"], r["y"], r["x"] + r["width"], r["y"] + r["height"]) for r in existing
        ]
        regions = [
            r
            for r in regions
            if not any(
                x < r["x"] + r["width"]
                and r["x"] < right
                and y < r["y"] + r["height"]
                and r["y"] < bottom
                for x, y, right, bottom in occupied
            )
        ]
        occupied.extend((r["x"], r["y"], r["x"] + r["width"], r["y"] + r["height"]) for r in regions)
        menu = []
        if indexed is not None:
            for item in windows._bulleted_menu_lines(a, profiles):
                x, y, right = item[0][:3]
                if any(l < right and x < r and t < y + 16 and y < b for l, t, r, b in occupied):
                    continue
                menu.append(item)
                occupied.append((x, y, right, y + 16))
        # Keep separately editable controls when the same pixels also decode as
        # one mixed-font line. Only retry candidates that actually used this table.
        free_args = (column_hints, indexed, palette)
        matcher = field_reader._ImageLineMatcher((*profiles, bearings.mixed), bearings)
        matches = field_reader._free_matches(a, matcher, occupied.copy(), *free_args)
        if any(item[0][-1] is bearings.mixed for item in matches):
            matcher.profiles = profiles
            separate = field_reader._free_matches(a, matcher, occupied.copy(), *free_args)
            if separate:
                kept = [(m[0][0], m[2], m[0][2], m[3]) for m in separate]
                for item in matches:
                    x, _, end = item[0][:3]
                    if all(
                        end <= l or r <= x or item[3] <= top or bottom <= item[2]
                        for l, top, r, bottom in kept
                    ):
                        separate.append(item)
                matches = separate
        anchor_colors = ()
        ramps = {}
        if indexed is not None and h >= 12 and w >= 6:
            close_colors, anchor_colors, transitions = field_reader._shadow_ink_colors(a)
            if len(close_colors):
                field_reader._close_set_lines(a, bearings, occupied, matches, close_colors)
                if self.source_indexed:
                    for shade, pens in field_reader._shared_shadow_inks(transitions, palette, close_colors):
                        # Merge only the foreground used for matching. Sample
                        # colours and rebuild the original from the source.
                        ramps[shade] = pens
                        lookup = np.arange(256, dtype=np.uint8)
                        lookup[pens] = pens[0]
                        field_reader._close_set_lines(lookup[a], bearings, occupied, matches,
                                                      lookup[pens[:1]], source=a)
        taken = occupied + [(m[0][0], m[2], m[0][2], m[3]) for m in matches]
        matches.extend(field_reader._segmented_strip_lines(a, bearings, taken))
        if indexed is not None:
            if w >= 8 and len(anchor_colors):
                field_reader._anchored_lines(a, bearings, occupied, matches, anchor_colors,
                                             allow_plain=self.source_indexed and not self.sheet and self.scale == 1)
            joining._bridge_lines(a, matches, bearings, occupied, palette)
        legend = field_reader._shortcut_labels(menu + matches)
        self.has_key_column = bool(legend)
        editable = legend or list(field_reader._separate_shortcuts(menu + matches))
        if indexed is not None and not self.has_key_column:
            fields = joining._paragraph_matches(a, editable, bearings)
        else:
            fields = ((*m, 16) for m in editable)
        for field in fields:
            region = self.field_region(field, ramps)
            if region is not None:
                regions.append(region)
        return regions

    def field_region(self, field, ramps):
        a, palette = self.pixels, self.palette
        tables = self.tables
        indexed, colors = self.indexed, self.colors
        region, padded, y, bottom, margin, placement, limits, unsure, pitch = field
        x, top, right, n, lines, ink, base, shadow, profile = region
        if (profile == _MS_UI_GOTHIC and indexed is not None and shadow is None
                and len(lines) == 1 and len(lines[0]) == 1):
            # A proportional glyph cut out of a longer run is not a label.
            # Keep detached single glyphs; reject when the same ink continues
            # immediately outside the match on the same occupied scanlines.
            band = padded[top:top + 16]
            rows = ink.any(axis=1)
            colors_in_cell = np.unique(band[:, x:right][ink])
            if len(colors_in_cell) == 1 and any(
                np.count_nonzero((band[rows, l:r] == colors_in_cell[0]).any(axis=1)) >= 4
                for l, r in ((max(0, x - 2), x), (right, right + 2))
            ):
                return None
        if indexed is None:
            ids = np.unique(a[y:bottom, x:right])
            if len(ids) > 256:
                return None
            first_row = y - (top - margin)
            if not np.isin(base[first_row : first_row + bottom - y], ids).all():
                return None
            local = (
                np.searchsorted(ids, padded[top : top + 16, x:right]) .clip(0, len(ids) - 1)
                .astype(np.uint8)
            )
            background = (
                np.searchsorted(ids, base).clip(0, len(ids) - 1).astype(np.uint8)
            )
            local_shadow = None if shadow is None else int(np.searchsorted(ids, shadow))
            local_region = (0, 0, right - x, n, lines, ink, background, local_shadow, profile)
            reg = _sample_styles(local_region, local, colors[ids, :3], tables)
            reg["x"] = x
        else:
            reg = _sample_styles(region, padded, palette, tables, ramp=ramps.get(shadow))
        if unsure:
            # Unframed dots and dashes often come from particles. Keep
            # meaningful punctuation and button symbols, even on their own.
            plain = "".join(_plain_lines(_styled_lines(reg["text"])))
            if len(lines) == 1:
                first = y - (top - margin)
                if decoration._continuous_border_rule(
                    a, x, y, right, bottom, ink[first:first + bottom - y], plain
                ):
                    return None
            if len(lines) == 1 and decoration._unframed_flat_fragment(plain, ink, base):
                return None
            # Strokes in scenery may decode as the kanji for one. Treat
            # them as decoration only when a dubious run also contains a rule.
            if (len(lines) == 1 and plain.count(".") >= 2
                    and re.fullmatch(r"[一二三ニー─―.]+", plain)
                    and all(advance <= 2 for ch, _, advance in lines[0] if ch == ".")
                    and len(np.unique(base)) >= 4):
                # Tightly packed dots between horizontal strokes on a
                # varying background are an outline fragment, not text.
                return None
            if all(
                char.isspace()
                or char in ".．･・·‧…‥_＿−"
                or unicodedata.category(char) == "Pd"
                for char in plain
            ):
                return None
        if y > top - margin:
            reg["clip_top"] = y - (top - margin)
        reg["y"] = y
        reg["height"] = bottom - y
        if pitch != 16:
            reg["row_pitch"] = pitch
        reg["kind"] = "fixed"
        if placement:
            if indexed is None:
                # The source font cell may include an icon in its blank
                # bearing. Keep the original palette, and never widen the
                # editable box into that icon when an extension needs more colours.
                l, t, r, b = limits
                crop = a[min(y, t) : max(bottom, b), min(x, l) : max(right, r)]
                if not np.array_equal(ids, np.unique(crop)):
                    limits = [max(l, x), max(t, y), min(r, right), min(b, bottom)]
                    l, t, r, b = placement["bounds"]
                    placement["bounds"] = [
                        max(l, limits[0]),
                        max(t, limits[1]),
                        min(r, limits[2]),
                        min(b, limits[3]),
                    ]
            if "_source_baselines" in placement:
                reg["source_baselines"] = placement.pop("_source_baselines")
                reg["source_background"] = placement.pop("_source_bg")
            protected_tail = placement.pop("_protected_tail", ())
            if protected_tail:
                reg["preserved_pixels"] = protected_tail
            reg.update(placement=placement, limits=limits, uncertain=unsure)
        return reg

    def cells_and_labels(self, regions):
        a, palette = self.pixels, self.palette
        profiles, bearings, tables = self.profiles, self.bearings, self.tables
        image = self.image
        sheet, existing, scale = self.sheet, self.existing, self.scale
        h, w = self.pixels.shape
        regions.extend(joining._remaining_cells(a, palette, tables, bearings, [*existing, *regions]))
        joining._join_cell_runs(regions, a, palette, tables)
        joining._restore_clipped_line_heads(regions, a, palette, tables, bearings)
        joining._join_completed_cell_paragraphs(regions, a, palette, tables)
        if not sheet:
            joining._join_unruled_stat_rows(regions,a,palette,tables)
        if h >= 10:
            regions.extend(small_regions(a, palette, tables, [*existing, *regions], _sample_styles))
            regions.extend(small_balloon_regions(a,palette,tables,[*existing,*regions],_sample_styles))
            regions.extend(small_comparison_labels(a,palette,tables,[*existing,*regions],_sample_styles))
        # A small caption can occupy its own band above portrait art or
        # gauges. Isolate it only when both adjacent rows are blank and any
        # excluded side rails are part of a continuous top frame.
        if not sheet and 20 <= h <= 160 and 24 <= w <= 192:
            for inset in range(4):
                top, right = inset, w - inset
                if inset:
                    rail = a[top-1,inset-1]
                    if (not np.all(a[top-1,inset-1:right+1] == rail)
                            or not np.all(a[top:min(h,22),inset-1] == rail)
                            or not np.all(a[top:min(h,22),right] == rail)):
                        continue
                header = a[top:min(h,22),inset:right]
                blank = np.all(header == header[0,0],axis=1)
                if not blank[0] or blank.all():
                    continue
                start = int(np.argmax(~blank))
                ends = np.flatnonzero(blank[start:])
                if not len(ends) or not 7 <= ends[0] <= 10:
                    continue
                end = start + int(ends[0])
                start -= 1
                if any(r["x"] < right and r["x"]+r["width"] > inset
                       and r["y"] < top+end+1 and r["y"]+r["height"] > top+start
                       for r in (*existing,*regions)):
                    continue
                small = small_strip(header[start:end+1], palette, tables, _sample_styles)
                if not small:
                    small = split_ink_strip(header[start:end+1], palette, tables, _sample_styles)
                if not small or len(re.findall(r"[ぁ-ヺ一-鿿]", COLOR.sub("",small["text"]))) < 2:
                    continue
                off = top+start
                small["x"] += inset
                small["y"] += off
                for bounds in (small["placement"]["bounds"],small["limits"]):
                    bounds[:] = [bounds[0]+inset,bounds[1]+off,bounds[2]+inset,bounds[3]+off]
                regions.append(small)
                break
        if not sheet:
            small_grid=list(label_reader._small_grid_labels(a,palette,tables,[*existing,*regions]))
            regions.extend(small_grid)
            regions.extend(label_reader._small_neighbor_panel_header(a,palette,tables,small_grid,[*existing,*regions]))
            if not small_grid:
                gauge = list(label_reader._small_gauge_panel_header(a,palette,tables,bearings,[*existing,*regions]))
                if gauge and not (existing or regions):
                    # The exact caption provides the first trusted font
                    # shadow for otherwise isolated footer cells.
                    regions.extend(joining._remaining_cells(a,palette,tables,bearings,gauge))
                regions.extend(gauge)
        joining._join_clipped_quantity_prefixes(regions, a, palette, tables)
        joining._join_vertical_cells(regions, a, palette, tables)
        if not sheet:
            label_reader._restore_repeated_roster_prefixes(a,palette,tables,regions,existing)
            label_reader._restore_author_roster_suffixes(a,palette,tables,regions,bearings,existing)
            if not existing:
                label_reader._restore_ranked_skill_title(a,palette,tables,regions,bearings)
            label_reader._restore_flat_table_heads(a, palette, tables, regions, bearings, existing)
            label_reader._restore_lifted_table_closers(a,palette,tables,regions,bearings,existing)
            label_reader._restore_detached_halfwidth_voicing(a,palette,tables,regions,bearings,existing)
            label_reader._restore_last_list_item(a,palette,tables,regions,bearings,existing)
            if scale == 1:
                regions.extend(_missing_first_table_fields(image,a,tables,regions,bearings,existing,profiles))
                label_reader._restore_tight_framed_text(a,palette,tables,regions,bearings,existing)
                label_reader._restore_framed_sentence_end(a,palette,tables,regions,existing)
        joining._join_cell_runs(regions, a, palette, tables, parenthetical_only=True)
        joining._join_offset_list_fragments(a,regions,bearings)
        joining._group_framed_inline_art(a, regions, bearings)
        joining._group_inline_marks_in_repeated_stats(a, regions, bearings)
        if not sheet:
            regions.extend(label_reader._footer_field_labels(a, palette, tables, bearings, [*existing,*regions]))

    def standalone_fields(self, regions):
        a, palette = self.pixels, self.palette
        profiles, bearings, tables = self.profiles, self.bearings, self.tables
        image = self.image
        existing = self.existing
        window_tiles = self.window_tiles
        h, w = self.pixels.shape
        if not regions and not existing:
            if (h,w)==(12,12):
                badge = label_reader._gradient_badge(a, palette, tables, bearings)
                if badge:
                    regions.append(badge)
            elif (h,w)==(12,24):
                left = label_reader._gradient_badge_ink(a[:,:12],bearings)
                right = label_reader._gradient_badge_ink(a[:,12:],bearings)
                if left and right and left[1][1:] == right[1][1:]:
                    label = left[0]+right[0]
                    if label in bearings.picture_state_names:
                        mask = np.concatenate((left[1][0],right[1][0]),axis=1)
                        regions.append(label_reader._gradient_badge_region(a,palette,tables,label,mask,*left[1][1:]))
            elif (h,w)==(12,25) and np.all(a[:,12] == a[0,12]):
                # Two complete stock cells separated by one blank column are
                # separate fields, even if their gradients use different colours.
                left = label_reader._gradient_badge(a[:,:12],palette,tables,bearings)
                right = label_reader._gradient_badge(a[:,13:],palette,tables,bearings)
                if left and right:
                    right.update(x=13,limits=[13,0,25,12],
                                 placement={"bounds":[13,0,25,12],"align":"left"})
                    regions.extend((left,right))
            elif 20 <= h <= 64 and 24 <= w <= 320:
                # Matching outer rails and blank inner padding identify a lane;
                # do not slide a classifier over art or arbitrary image pixels.
                for y in range(2,h-13):
                    bg = a[y-1]
                    usable = (a[y+12] == bg) & (a[y-2] == a[y+13]) & (a[y-2] != bg)
                    if np.count_nonzero(usable) < 14:
                        continue
                    lane = a[y:y+12]
                    active = np.flatnonzero(usable & (lane != bg).any(axis=0))
                    if not len(active):
                        continue
                    for run in np.split(active, np.flatnonzero(np.diff(active)>2)+1):
                        left,right = int(run[0]),int(run[-1])+1
                        if not 8 <= right-left <= 12:
                            continue
                        for x in range(max(1,right-12),min(left,w-13)+1):
                            pad = slice(x-1,x+13)
                            if (not usable[pad].all() or not np.all(bg[pad] == bg[x])
                                    or not np.all(a[y-2,pad] == a[y-2,x])
                                    or not np.all(lane[:,(x-1,x+12)] == bg[x])):
                                continue
                            badge = label_reader._gradient_badge(lane[:,x:x+12], palette, tables, bearings)
                            if badge:
                                badge.update(x=x, y=y, limits=[x,y,x+12,y+12],
                                             placement={"bounds":[x,y,x+12,y+12],"align":"left"})
                                regions.append(badge)
                                break
                    if regions:
                        break
        if not (existing or regions) and (h, w) == (240, 320):
            if image.info.get("transparency") is None:
                regions.extend(windows._floating_caption_reads(a, palette, tables, bearings))
        if not (existing or regions) and 32 <= h <= 80:
            if image.info.get("transparency") is None:
                caption = windows._checker_window_caption(a, palette, tables, window_tiles, bearings)
                if caption is not None:
                    regions.append(caption)
        if ((h, w) == (240, 320) or 32 <= h <= 80):
            flat = outlines._isolated_cardinal_lines(a, palette, tables, bearings) if h == 240 else []
            for candidate in flat + outlines._outline_panel_rows(a, palette, tables, bearings):
                x, y, right, bottom = candidate["limits"]
                if any(x < r["x"] + r["width"] and right > r["x"]
                       and y < r["y"] + r["height"] and bottom > r["y"] for r in existing):
                    continue
                adjusted = templates._replace_dialogue_fragments(regions, [candidate], y)
                if adjusted is not None:
                    regions = adjusted
        if h == 32 and not (existing or regions):
            found = windows._rail_dither_line(a, profiles, bearings)
            if found:
                regions.append(_sample_styles(found[1], a, palette, tables))
        return regions

    def protect_artwork(self, regions):
        a, palette = self.pixels, self.palette
        profiles, bearings, tables = self.profiles, self.bearings, self.tables
        image, indexed = self.image, self.indexed
        sheet, existing, scale = self.sheet, self.existing, self.scale
        window = indexed is not None and not sheet
        if window and scale == 1:
            regions.extend(_isolated_banner_rows(image,a,tables,profiles,bearings,[*existing,*regions]))
            regions.extend(small_shadowless_captions(a,palette,tables,[*existing,*regions],_sample_styles))
            regions.extend(label_reader._version_marked_captions(a,palette,tables,bearings,[*existing,*regions]))
        if window:
            regions.extend(label_reader._matrix_header_badges(a,palette,tables,bearings,[*existing,*regions]))
            label_reader._trim_attached_icon_dot(regions,a,palette,tables)
        regions = [r for r in regions if not decoration._attached_artwork_rule(
            r, a, palette, sheet=sheet
        )]
        if window:
            decoration._trim_borrowed_frame_prefix(regions, a, palette, tables)
        decoration._trim_artwork_underline(regions, a)
        if window:
            label_reader._restore_blank_slot_closers(regions,a,palette,tables,existing)
            label_reader._protect_half_star_ratings(regions,a,palette,tables)
            label_reader._protect_repeated_multiplier_slots(regions,a,palette,tables)
        if window and scale == 1:
            label_reader._preserve_ambiguous_caption_names(a,palette,tables,regions)
        label_reader._protect_blank_percent_slots(regions, a)
        return regions

    def menu_and_panel_rows(self, regions):
        a, palette = self.pixels, self.palette
        profiles, bearings, tables = self.profiles, self.bearings, self.tables
        image, indexed = self.image, self.indexed
        original_indexed, source_indexed, window_tiles = self.original_indexed, self.source_indexed, self.window_tiles
        if not regions:
            caption = captions._underlined_edge_caption(a, palette, tables, bearings)
            if caption:
                regions.append(caption)
        if not regions:
            regions.extend(small_shadowless_diagram_labels(a, palette, tables, _sample_styles))
            if not regions:
                regions.extend(small_barred_prose(a, palette, tables, _sample_styles))
        if not regions:
            badge = (label_reader._framed_gradient_number_label(a,palette,tables,bearings)
                     or label_reader._framed_caption_before_ornament(a,palette,tables,bearings))
            if badge:
                regions.append(badge)
        regions.extend(menus._selected_row_in_double_frame(a,palette,tables,profiles,bearings,regions))
        rounded = menus._rounded_cursor_choice(a,palette,tables,bearings,regions)
        if rounded:
            regions.append(rounded)
        regions.extend(outlines._first_line_with_cast_shadow(a,palette,tables,profiles,bearings,regions))
        regions.extend(menus._restore_ruled_choice_gaps(a,palette,tables,bearings,regions))
        regions.extend(menus._end_of_framed_key_legend(a,palette,tables,bearings,regions))
        menus._pictured_viewport_lanes(a,palette,bearings,regions)
        recovered = (_flat_pitched_card(image, a, tables, profiles, bearings, regions)
                     or menus._flat_menu_rows(a, palette, tables, bearings, regions)
                     or _framed_flat_pitched_card(image, a, tables, profiles, bearings, regions)
                     or (source_indexed and captions._complete_compact_framed_card(
                         a, palette, tables, profiles, bearings, regions)))
        if recovered:
            regions = recovered
        terminal = _terminal_window_frame(image, a, tables, profiles, bearings, regions, window_tiles)
        if terminal:
            regions = terminal
        fields = _separate_hud_fields(image, a, tables, profiles, bearings, regions)
        if fields:
            regions = fields
        complete = menus._gradient_caption_gap(a, palette, tables, bearings, regions)
        if complete is not None:
            regions = [complete]
        regions = captions._plain_column_recovery(a,palette,tables,profiles,bearings,regions)
        regions = menus._viewport_cursor_rows(a, palette, tables, bearings, regions)
        regions.extend(menus._periodic_dialogue_rows(indexed, a, palette, tables, profiles, bearings, regions))
        if not regions:
            regions = (windows._native_dialogue_stripes(a, palette, tables, bearings)
                       or captions._neutral_paragraph_rows(a, palette, tables, bearings)
                       or menus._isolated_gradient_caption(a, palette, tables, bearings)
                       or menus._scanlined_panel_rows(a, palette, tables, bearings))
            if not regions and original_indexed and indexed.info.get("transparency") is None:
                caption = menus._localized_sampled_caption(a, palette, bearings)
                if caption is not None:
                    regions = [caption]
        regions.extend(menus._selected_cells_in_complete_frames(a,palette,tables,bearings,regions))
        menus._read_textured_menu_rows(a,palette,tables,bearings,window_tiles,regions)
        outlines._short_pitched_outline_caption(a,palette,tables,bearings,regions)
        for legend in small_key_legend(a,palette,tables,_sample_styles):
            x, y, w, h = _geometry(legend)
            value = COLOR.sub("",legend["text"])
            overlap = [r for r in regions if r["x"] < x+w and x < r["x"]+r["width"]
                       and r["y"] < y+h and y < r["y"]+r["height"]]
            # Replace only a provable contained substring of the same field.
            if any(r["x"]<x or r["x"]+r["width"]>x+w or r["y"]<y or r["y"]+r["height"]>y+h
                   or (prior := COLOR.sub("",r["text"])) not in value or prior == value for r in overlap):
                continue
            regions = [r for r in regions if r not in overlap] + [legend]
        strip = label_reader._complete_shadowless_color_strip(a,palette,tables,profiles,bearings,regions)
        if strip is None and source_indexed:
            strip = label_reader._finish_colored_edge_strip(a, palette, tables, bearings, regions)
        if strip is not None:
            regions = [strip]
        regions = menus._grid_dialogue_rows(indexed, a, palette, profiles, bearings, regions) or regions
        return regions

    def framed_rows(self, regions):
        a, palette = self.pixels, self.palette
        profiles, bearings, tables = self.profiles, self.bearings, self.tables
        indexed = self.indexed
        original_indexed = self.original_indexed
        h, w = self.pixels.shape
        regions.extend(captions._tight_monochrome_rows(a, palette, profiles, bearings, regions))
        if original_indexed and 14 <= h <= 20:
            trans = indexed.info.get("transparency")
            if trans is None or isinstance(trans, int) and not np.any(a == trans):
                framed = outlines._complete_rail_gradient_label(a, palette, tables, profiles, bearings, regions)
                if framed is not None:
                    regions = [framed]
        if original_indexed and 23 <= h <= 52:
            trans = indexed.info.get("transparency")
            if trans is None or isinstance(trans, int) and not np.any(a == trans):
                periodic = menus._complete_periodic_label(a, palette, tables, profiles, bearings, regions)
                if periodic is None:
                    periodic = menus._complete_grid_cast_caption(a, palette, bearings, regions, trans)
                if periodic is None:
                    periodic = menus._complete_short_tiled_frame(a, palette, tables, bearings, regions)
                if periodic is not None:
                    regions = [periodic]
        if original_indexed:
            cardinal = outlines._complete_plain_cardinal_prose(
                a, palette, tables, profiles, bearings, regions, indexed.info.get("transparency"))
            if cardinal is not None:
                regions = cardinal
            else:
                sheet_rows = outlines._complete_native_rows_in_cardinal_sheet(
                    a, palette, bearings, regions, indexed.info.get("transparency"))
                if sheet_rows is not None:
                    regions = sheet_rows
        regions.extend(menus._framed_repeat_missing_rows(a, palette, profiles, bearings, regions))
        if indexed.info.get("transparency") is None:
            regions = menus._complete_quantized_dialogue_rows(a, palette, profiles, bearings, regions)
            regions = menus._witnessed_native_horizontal_lanes(a, palette, bearings, regions)
            if original_indexed:
                regions = captions._restore_anchored_card_noise(a, palette, tables, bearings, regions)
                regions = label_reader._split_witnessed_choice_columns(a, palette, tables, bearings, regions)
                regions = joining._restore_witnessed_inline_cell_rows(a, palette, tables, bearings, regions)
                regions = joining._restore_inline_cells_in_native_strips(a, palette, tables, bearings, regions)
                regions = joining._restore_inline_cells_in_flat_cards(a, palette, tables, bearings, regions)
        return regions

    def window_contents(self, regions, check_matte):
        a, palette = self.pixels, self.palette
        profiles, bearings, tables = self.profiles, self.bearings, self.tables
        image, indexed = self.image, self.indexed
        source_indexed, window_tiles = self.source_indexed, self.window_tiles
        # Do not export short accidental font matches from confirmed desktop chrome.
        if regions:
            reads = [(r, COLOR.sub("", r["text"])) for r in regions]
            labels = [(r, text) for r, text in reads if any(ch.isalnum() for ch in text)]
            # A separator line may also match a punctuation glyph; it is not
            # evidence of an independently recognized in-game text field.
            if labels and all(r.get("uncertain") and r.get("kind") == "fixed"
                              and sum(has_japanese_letters(ch) for ch in text) <= 2
                              for r, text in labels):
                if ((len(labels) >= 3 and decoration._desktop_title_controls(image))
                        or (indexed is not None and decoration._desktop_cropped_controls(a, palette))):
                    return None
        if check_matte and indexed is not None:
            regions.extend(menus._selected_flat_menu_band(a, palette, tables, bearings, regions))
            regions = _read_matted_window(image, a, tables, profiles, bearings, window_tiles, regions)
            if source_indexed:
                regions.extend(windows._paired_gradient_window_labels(a, palette, tables, bearings, regions))
        if regions:
            regions = decoration._without_desktop_face_labels(image, regions)
        if source_indexed:
            regions = menus._recover_gradient_columns_on_rails(a, palette, bearings, regions)
        return regions

    def finish_indexed_rows(self, regions):
        a, palette = self.pixels, self.palette
        bearings, tables = self.bearings, self.tables
        indexed = self.indexed
        source_indexed, window_tiles = self.source_indexed, self.window_tiles
        if source_indexed:
            regions = captions._complete_witnessed_panel_rows(a, palette, tables, bearings, regions)
            regions = outlines._recover_cast_icon_title(a, palette, tables, bearings, regions)
            regions = captions._join_grid_indented_quotes(a, palette, tables, regions)
            if not self.has_key_column:
                paragraph = (captions._witnessed_solid_cast_paragraph(a, palette, tables, bearings, regions)
                             or captions._complete_edge_packed_cast(a, palette, bearings, regions))
                if paragraph is not None:
                    regions = [paragraph]
        regions = [r for r in regions if not decoration._tiny_fragment_inside_witnessed_run(a, r)]
        regions = outlines._restore_flat_cardinal_dialogue(a, palette, bearings, regions, indexed.info.get("transparency"))
        regions = outlines._restore_rail_cardinal_headers(a, palette, bearings, regions, indexed.info.get("transparency"))
        if source_indexed:
            diagonal = outlines._complete_diagonal_backed_label(a, palette, tables, bearings, regions)
            if diagonal is not None:
                regions = [diagonal]
            vertical = joining._recover_witnessed_vertical_columns(a, palette, bearings, regions)
            if vertical is not None:
                regions = vertical
        if (source_indexed
                and (bubble := windows._short_checker_outline_caption(a,palette,bearings,regions))):
            regions = [bubble]
        checker = windows._complete_checker_window_rows(a, palette, bearings, regions, indexed.info.get("transparency"))
        if checker is not None:
            regions = checker
        if regions and all(r.get("uncertain") for r in regions):
            # Lone target fragment amid tentative marks: preserve the other
            # reads, which are not exported as Japanese translation fields.
            target = [r for r in regions if r.get("paired_slot_closer")
                      or has_japanese_letters(COLOR.sub("", r["text"]))]
            if decoration._sparse_line_art_fragment(a, palette, target, indexed.info.get("transparency")):
                regions = [r for r in regions if r is not target[0]]
        if source_indexed:
            compact_grid = small_misaki_shadow_grid(a, palette, tables, regions, _sample_styles)
            if compact_grid:
                regions = compact_grid
            else:
                footer_controls = menus._bottom_matte_controls(a, palette, tables, bearings, regions)
                if footer_controls:
                    regions = footer_controls
            if regions:
                regions = captions._complete_tight_rail_rows(a, palette, bearings, regions)
                regions = captions._restore_ruled_card_lines(a, palette, bearings, regions)
                regions = outlines._recover_row_fill_outline_fragments(a, palette, bearings, regions)
                regions = outlines._recover_repeated_marker_outline_rows(a, palette, bearings, regions)
                regions = menus._recover_periodic_system_fill(a, palette, bearings, window_tiles, regions)
                regions = complete_spaced_ten_rows(a, palette, tables, regions, _sample_styles)
                regions = decoration._separate_exact_labels_from_sparse_art(a, palette, bearings, regions)
                regions = windows._repair_local_dialogue_rows(a, palette, bearings, regions)
        regions = label_reader._split_bracketed_stock_table(a,palette,tables,bearings,regions)
        if source_indexed:
            regions = captions._flat_panel_windows_paragraphs(a,palette,regions)
        return regions


def _resolve_label_numbers(regions, bearings):
    # A short resource abbreviation can carry a signed numeric value
    # too. Require two corroborating stat pairs on the same column.
    resource = defaultdict(list)
    stats = []
    for r in sorted(regions,key=lambda q:q["y"]):
        if len(r.get("advances",()))!=1:
            continue
        raw=COLOR.sub("",r["text"])
        normalized=unicodedata.normalize("NFKC",raw)
        stat=re.fullmatch(r"[一-鿿ぁ-ゖァ-ヺ]{1,6}([+\-−])([0-9]{1,3})",normalized)
        if stat:
            stats.append((r,stat.groups()))
            continue
        suffix=re.fullmatch(r"([A-Z]{1,3})([+\-−])([0-9]{1,3})O",normalized)
        advances=r["advances"][0]
        if not suffix or len(advances)<3 or advances[-2]!=advances[-1]:
            continue
        stem,sign,leading=suffix.groups()
        if any(values==(sign,leading) and abs(q["x"]-r["x"])<=2
               and 12<=r["y"]-q["y"]<=20
               and q["height"]==r["height"] and q["advances"][0][-1]==advances[-1]
               for q,values in stats):
            resource[(stem,sign,r["x"])].append((r,leading,raw))
    for group in resource.values():
        if len({(r["y"],digits) for r,digits,_ in group})<2 or len({digits for _,digits,_ in group})<2:
            continue
        for r,_,raw in group:
            r["text"]=r["text"][:-1]+("０" if "０"<=raw[-2]<="９" else "0")
    # A vertical series of the same short prefix is numeric if it
    # already contains an exact number and advances monotonically.
    prefixed = defaultdict(list)
    for r in regions:
        if len(r.get("advances",()))!=1:
            continue
        raw=COLOR.sub("",r["text"])
        match=re.fullmatch(r"([A-Za-z]{2,3})([0-9]{1,3})(O?)", unicodedata.normalize("NFKC",raw))
        if not match:
            continue
        prefix,digits,ambiguous=match.groups()
        adv=r["advances"][0]
        if ambiguous and (len(adv)<3 or adv[-2]!=adv[-1]):
            continue
        prefixed[prefix.upper()].append((r,int(digits)*(10 if ambiguous else 1),ambiguous,raw))
    for group in prefixed.values():
        exact=[q for q in group if not q[2]]
        if len(exact)<3:
            continue
        for anchor,value,_,_ in exact:
            for pitch in range(12,21):
                first=value
                chain=[]
                for index in range(1,4):
                    found=[q for q in group if q[2] and q[0]["y"]==anchor["y"]+pitch*index
                           and abs(q[0]["x"]-anchor["x"])<=2 and q[0]["height"]==anchor["height"]
                           and q[0]["advances"][0][-1]==anchor["advances"][0][-1]]
                    if len(found)!=1 or not 0<found[0][1]-first<=50:
                        break
                    chain.append(found[0])
                    first=found[0][1]
                if len(chain)==3:
                    for r,_,_,raw in chain:
                        r["text"]=r["text"][:-1]+("０" if "０"<=raw[-2]<="９" else "0")
    # Same-prefix, consecutive labels on both neighboring baselines
    # distinguish an ambiguous final O from a name or identifier.
    numbered = defaultdict(dict)
    pending = []
    for r in regions:
        if not r["text"][-1:].isalnum():
            continue
        line = COLOR.sub("", r["text"])
        suffix = re.fullmatch(r"([一-鿿ぁ-ゖァ-ヺー]{2,20})([0-9０-９]{1,3})(O?)", line)
        if not suffix:
            continue
        stem, digits, ambiguous = suffix.groups()
        key = r["x"], stem
        number = int(digits) * (10 if ambiguous else 1)
        if ambiguous:
            pending.append((r,key,number,"０" if "０" <= digits[-1] <= "９" else "0"))
        else:
            numbered[key][r["y"]] = number
    for r,key,n,zero in pending:
        ys = numbered[key]
        y = r["y"]
        if any(ys.get(y-pitch) == n-1 and ys.get(y+pitch) == n+1 for pitch in range(12,21)):
            r["text"] = r["text"][:-1] + zero
    # An exact database name can resolve an O in a numbered enemy roster.
    # Require an adjacent, independently recognized entry in the same column.
    for r in regions:
        if not r["text"].endswith("O"):
            continue
        entry = re.fullmatch(r"([0-9０-９]{1,5})[:：]([一-鿿ぁ-ゖァ-ヺー]{2,20}[0-9０-９]{1,3})O",
                             COLOR.sub("", r["text"]))
        if not entry:
            continue
        number, stem = entry.groups()
        zero = "０" if "０" <= stem[-1] <= "９" else "0"
        names = bearings.picture_enemy_names
        if stem+"O" in names or stem+zero not in names:
            continue
        for peer in regions:
            if abs(peer["x"] - r["x"]) > 2 or not 12 <= abs(peer["y"] - r["y"]) <= 20:
                continue
            neighbor = re.fullmatch(r"([0-9０-９]{1,5})[:：](.+)", COLOR.sub("", peer["text"]))
            if (neighbor and int(neighbor[1]) == int(number) + (1 if peer["y"] > r["y"] else -1)
                    and neighbor[2] in names):
                r["text"] = r["text"][:-1] + zero
                break


def _resolve_glyph_aliases(regions, bearings):
    for r in regions:
        if not r["text"].endswith("Ι"):
            continue
        label = COLOR.sub("", r["text"].rsplit("\n",1)[-1])
        if not re.fullmatch(r"[一-鿿ぁ-ゖァ-ヺー]{2,24}Ι", label):
            continue
        # An independently authored skill series identifies tier I without
        # converting Greek iota in an unrelated name or in any other context.
        names = bearings.picture_skill_names
        stem = label[:-1]
        if label not in names and stem+"Ⅰ" in names and stem+"Ⅱ" in names:
            r["text"] = r["text"][:-1]+"Ⅰ"
    for r in regions:
        if "Ι" not in r["text"]:
            continue
        # For a skill suffixed with a variant mark, or mentioned inside a
        # sentence, match the full katakana token and its authored variant.
        for match in reversed(list(re.finditer(
            r"(?<![ァ-ヺー])([ァ-ヺー]{2,24})Ι([α＋+]?)(?![ァ-ヺーA-Za-zα-ω＋+])", r["text"]
        ))):
            stem, variant = match.groups()
            names = bearings.picture_skill_names
            if (match[0] not in names and stem+"Ⅰ"+variant in names
                    and stem+"Ⅱ" in names):
                i = match.end(1)
                r["text"] = r["text"][:i]+"Ⅰ"+r["text"][i+1:]
    if any(r["text"].endswith("O") for r in regions):
        _resolve_label_numbers(regions, bearings)
    # Only change an internal zero when the project's exact enemy-name
    # spelling confirms O and does not also support the numeric spelling.
    def read_enemy_letter(match):
        original = match[0]
        if match[1] is not None or original.count("0") + original.count("０") != 1:
            return original
        token = unicodedata.normalize("NFKC", original).replace("ー", "-")
        if not re.fullmatch(r"[A-Z-]*[A-Z]0[A-Z][A-Z-]*", token) or len(token) < 5:
            return original
        names = bearings.picture_enemy_latin_tokens
        if token in names or token.replace("0", "O") not in names:
            return original
        return original.replace("0", "O").replace("０", "Ｏ")

    for r in regions:
        if re.search(r"[A-ZＡ-Ｚ][0０][A-ZＡ-Ｚ]", r["text"]):
            r["text"] = _PICTURE_COLORED_ENEMY_LATIN.sub(read_enemy_letter, r["text"])


def recognize(
    image,
    tables,
    engine_fonts=(),
    *,
    bearings=None,
    existing=(),
    sheet=False,
    column_hints=None,
    window_tiles=(),
    profiles=None,
    _check_cropped_scale=True,
    _check_matted_window=True,
):
    """Read an image in order: complete strips, physical rows, then contextual evidence."""
    if profiles is None:
        profiles = field_reader._profiles(engine_fonts)
    original_indexed = image.mode == "P"
    palette = colors = None
    indexed = _indexed(image)
    if indexed is None:
        if image.mode not in ("RGB", "RGBA"):
            return None
        # Keep the illustration lossless. Only an editable rectangle needs to
        # fit in a local indexed palette for the normal RM renderer.
        rgba = np.asarray(image.convert("RGBA"))
        colors, inverse = np.unique(rgba.reshape(-1, 4), axis=0, return_inverse=True)
        a = inverse.reshape(image.height, image.width)
    else:
        image = indexed
        a = np.asarray(image)
        palette = _palette(image)
    scale = 1
    saved_scale = next((r["scale"] for r in existing), None)
    if not sheet and saved_scale != 1 and not (image.width % 2 or image.height % 2):
        small = a[::2, ::2]
        if np.array_equal(small.repeat(2, 0).repeat(2, 1), a):
            a = small
            scale = 2
    h, w = a.shape
    # A raster made only of edge-to-edge stripes has no bounded ink shape.
    # Cropping it to individual cells must not manufacture punctuation.
    if not a.size or np.all(a == a[:, :1]) or np.all(a == a[:1]):
        return None
    if indexed is not None and not existing:
        strip = None
        if not sheet and 11 <= h <= 13:
            strip = outlines._dark_outlined_strip(a, palette, tables, profiles, bearings)
        if not strip and 8 <= h <= 12:
            strip = small_strip(a, palette, tables, _sample_styles)
        if not strip and not sheet:
            strip = (framed_small_strip(a, palette, tables, _sample_styles)
                     or small_outlined_strip(a, palette, tables, _sample_styles))
        if strip:
            return image, scale, [strip]

    if bearings is None:
        bearings = _first_bearings(profiles)
    reader = _PictureReader(
        image, a, palette, colors, original_indexed, scale, tables=tables, profiles=profiles,
        bearings=bearings, existing=existing, sheet=sheet, window_tiles=window_tiles,
    )
    standalone = not sheet and not existing
    native = standalone and scale == 1
    if native and original_indexed:
        strip = reader.native_strip()
        if strip:
            return image, scale, strip

    window = indexed is not None and not sheet
    regions = reader.window_rows() if window else []
    regions = reader.read_fields(regions, column_hints)
    if indexed is not None:
        reader.cells_and_labels(regions)
        if window:
            regions = reader.standalone_fields(regions)
    _resolve_glyph_aliases(regions, bearings)
    regions = reader.protect_artwork(regions)
    if native and window:
        regions = reader.menu_and_panel_rows(regions)
        regions = reader.framed_rows(regions)
    elif indexed is not None and sheet and not existing and scale == 1:
        regions = menus._system_cursor_sheet_row(a, palette, tables, bearings, regions)
    if standalone:
        regions = [r for r in regions if not (decoration._unframed_primitive_stroke(r, a)
                                               or decoration._animation_edge_stroke(r, a))]
        if indexed is not None and scale == 1:
            regions = [r for r in regions if not (decoration._across_vertical_gutters(r, a, palette)
                                                   or decoration._clipped_artwork_fragment(r, a))]
    if native:
        regions = reader.window_contents(regions, _check_matted_window)
        if regions is None:
            return None
        if original_indexed and not existing and len(regions) in (0, 2):
            regions = menus._shadow_menu_rows(a, palette, tables, bearings, regions) or regions
        if _check_cropped_scale and not regions and indexed is not None and min(h, w) >= 16:
            scaled = (_cropped_double_read(image, a, tables, bearings, profiles, window_tiles)
                      or _witnessed_double_core(image, a, tables, bearings, profiles, window_tiles))
            if scaled or not reader.source_indexed:
                return scaled
            if h == 16:
                strip = outlines._exact_double_rim_strip(a, palette, tables, bearings)
                if strip:
                    return image, scale, [strip]
            else:
                regions = (small_panel_labels(a, palette, _sample_styles)
                           or captions._plain_bold_rows(a, palette, profiles))
        elif original_indexed:
            regions = reader.finish_indexed_rows(regions)
        if not regions and reader.source_indexed and 11 <= h <= 16:
            strip = outlines._bold_outlined_strip(a, palette, profiles)
            if strip:
                return image, scale, [strip]
            if w >= 24 and np.all(a[:, 0] == a[0, 0]) and a[0, 0] != a[0, 1]:
                regions = captions._complete_solid_rows(a, palette, tables, bearings, [])
    vertical_order = len(regions) > 1 and all(r.get("vertical") for r in regions)
    return (
        (image, scale, sorted(regions, key=lambda r: (r["y"], -r["x"] if vertical_order else r["x"])))
        if regions
        else None
    )


def _variant_label(image, donors, tables, fonts, bearings):
    """Confirm missing pixels against independently decoded, recoloured siblings."""
    if image.mode != "P":
        return
    actual = np.asarray(image)
    rgba = np.asarray(image.convert("RGBA"))
    result = None
    for path, ref in donors:
        if ref.get("variant_source") or ref.get("scale", 1) != 1:
            continue
        source = load_image(path.read_bytes())
        if source.size != image.size or source.mode != "P":
            continue
        x, y, w, h = _geometry(ref)
        clip = ref.get("clip_top", 0)
        ideal = _unpack_mask(ref["ink"])
        ink = ideal[: 16 * w].reshape(16, w).astype(bool)
        visible = ink[clip : clip + h]
        original = np.asarray(source.convert("RGBA"))
        different = (original != rgba).any(axis=2)
        outside = different.copy()
        outside[y : y + h, x : x + w] = False
        if outside.any() or not (different[y : y + h, x : x + w] & visible).any():
            continue
        src = np.asarray(source)[y : y + h, x : x + w]
        dst = actual[y : y + h, x : x + w]
        background = _unpack_pixels(ref["background"])
        if len(np.unique(background)) != 1:
            continue
        bg = int(background[0])
        bg_pixels = src == bg
        if not bg_pixels.any() or different[y : y + h, x : x + w][bg_pixels].any():
            continue
        target_bg = np.unique(dst[bg_pixels])
        if len(target_bg) != 1:
            continue
        missing = (dst == target_bg[0]) & ~bg_pixels
        if not 0 < missing.sum() <= min(4, visible.sum() // 20):
            continue
        if not (different[y : y + h, x : x + w] & visible & ~missing).any():
            continue
        if (different[y : y + h, x : x + w] & ~missing & ~visible).any():
            continue
        # Every surviving colour must have one consistent target swatch.
        # A donor cannot introduce a stroke, change an icon or invent a colour.
        repaired = actual.copy()
        tile = repaired[y : y + h, x : x + w]
        for color in np.unique(src[~bg_pixels]):
            mark = src == color
            swatch = np.unique(dst[mark & ~missing])
            if len(swatch) != 1:
                break
            tile[mark & missing] = swatch[0]
        else:
            patched = image.copy()
            patched.frombytes(repaired.tobytes())
            hit = recognize(patched, tables, fonts, bearings=bearings)
            if not hit or len(hit[2]) != 1:
                continue
            reg = hit[2][0]
            if any(
                reg.get(k) != ref.get(k)
                for k in ("x", "y", "width", "height", "clip_top", "advances", "ink")
            ) or COLOR.sub("", reg["text"]) != COLOR.sub("", ref["text"]):
                continue
            # Source previews must reproduce the holes as well. Styles above
            # came from the independently verified, complete target colour run.
            cell = np.zeros((16, w), np.uint8)
            cell[clip : clip + h] = dst
            reg["ink_palette"] = _pack_pixels(cell[ink])
            if reg["shadow"] is not None:
                shades = np.full_like(cell, reg["shadow"])
                shades[:-1, :-1] = cell[1:, 1:]
                reg["shadow_palette"] = _pack_pixels(shades[ink])
            if result is not None and result != reg:
                return
            result = reg
            variant_source = ref["file"]
    if result is not None:
        result["variant_source"] = variant_source
    return result


def _read_picture_layout(image, tables, profiles, bearings, window_tiles):
    # Both serial and parallel scans need every physical label to infer
    # alignment, including Latin headers filtered out of translation later.
    result = recognize(image, tables, profiles=profiles, bearings=bearings, window_tiles=window_tiles)
    if not result:
        return None
    _, scale, regions = result
    _align_cell_fields(image, regions, scale)
    # Alignment needs peer rectangles on this image. Template confirmation
    # may still edit a preserved pixel later, so defer those margin checks.
    measured = all("kind" in r and len(r.get("preserved_pixels", ())) != 1 for r in regions)
    if measured:
        _verify_file_spaces(regions, lambda: image, scale)
    kind = _single_picture_type(image, regions[0], scale) if len(regions) == 1 else "complex"
    palette = None
    if len(regions) == 1 and image.mode == "P" and _center_strip_bounds(regions[0]) is not None:
        palette = _palette(image)
    return scale, regions, measured, kind, palette
