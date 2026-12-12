"""Exact small bitmap lettering in indexed RM picture resources."""
from functools import lru_cache
from itertools import chain, groupby, product
from pathlib import Path
import re
import struct
from threading import Lock
import zlib
from zipfile import ZipFile

from core.engines.exact_patterns import Automaton
import numpy as np
from PIL import ImageFont

from core.utils.file_system import get_modules_path
from core.utils.text_processing import has_japanese_letters


@lru_cache(maxsize=1)
def _misaki_shapes():
    # Key by visible columns. Each run of identical nonempty columns can
    # contract, but at least one copy of every stroke must survive.
    shapes = {}
    with ZipFile(Path(get_modules_path()) / "PictureFonts/misaki-gothic.zip") as archive:
        for year in ("2021", "2012"):
            for code, advance, columns in struct.iter_unpack("<IB8s", archive.read(year + ".columns")):
                columns = columns[:advance]
                visible = columns.strip(b"\0")
                runs = [(col, len(list(group))) for col, group in groupby(visible)]
                for counts in product(*(range(1, count + 1) if col else (count,) for col, count in runs)):
                    shape = b"".join(bytes([col]) * count for (col, _), count in zip(runs, counts))
                    removed = len(visible) - len(shape)
                    char = chr(code)
                    # Prefer a native complete shape, then fullwidth kana and
                    # Japanese text symbols over their Latin/halfwidth aliases.
                    priority = (removed, advance != 8, not (0x2160 <= code <= 0x216B or 0xFF10 <= code <= 0xFF5A), year != "2021", code)
                    if shape not in shapes or priority < shapes[shape][0]:
                        shapes[shape] = (priority, char, advance)
    return shapes


def _decode_strip(columns, *, parenthetical_gap=False):
    shapes = _misaki_shapes()
    end = len(columns.rstrip(b"\0"))

    @lru_cache(None)
    def suffix(start, allow_gap):
        if start == end:
            return (0, 0, 0), ()
        best = None
        for stop in range(start + 1, min(end, start + 8) + 1):
            shape = columns[start:stop]
            if not shape[-1] or shape not in shapes:
                continue
            rank, char, advance = shapes[shape]
            following = stop
            while following < end and not columns[following]:
                following += 1
            gap = following - stop
            if gap > (10 if allow_gap else 7):
                continue
            tail = suffix(following, allow_gap and gap <= 7)
            if tail is None:
                continue
            cost, letters = tail
            if gap > 7:
                # A long blank normally separates fields. The only exception
                # is a complete trailing qualifier inside paired parentheses.
                value = "".join(c for c, _ in letters)
                if (len(value) < 3 or (value[0], value[-1]) not in {("（", "）"), ("(", ")")}
                        or not has_japanese_letters(value[1:-1])
                        or any(c in value[1:-1] for c in "（）()")):
                    continue
            deviation = abs(following - start - advance) if letters else 0
            score = (cost[0] + 1, cost[1] + rank[0], cost[2] + deviation)
            candidate = score, ((char, start), *letters)
            if best is None or score < best[0]:
                best = candidate
        return best

    return suffix(len(columns) - len(columns.lstrip(b"\0")), parenthetical_gap)


def _region(pixels, palette, tables, sample_styles, x, y, width, height, ink, base, letters, shade, size, bounds, align, observed_cast=None):
    # The existing picture renderer stores masks on a 16-row backing cell.
    padded = np.zeros((16, width), np.uint8)
    padded[:height] = pixels[y:y + height, x:x + width]
    mask = np.zeros_like(padded, bool)
    mask[:height] = ink
    background = padded.copy()
    background[:height] = base
    data = (0, 0, width, 1, [letters], mask, background, shade, None)
    row = sample_styles(data, padded, palette, tables)
    # A single solid ink cannot change colour between sparse and dense letters.
    # A standard slot needs support across the whole line before it is reused.
    if np.unique(padded[mask]).size == 1 and len(set(re.findall(r"\\C\[([^]]+)\]", row["text"]))) > 1:
        rgb = bytes(palette[padded[mask][0]])
        marker = "#" + rgb.hex().upper()
        row["text"] = f"\\C[{marker}]" + "".join(c.replace("\\", "\\\\") for c, _, _ in letters)
        row["styles"] = {marker: (rgb * 256).hex()}
    shadow = np.zeros_like(mask)
    shadow[1:, 1:] = mask[:-1, :-1]
    shadow &= ~mask
    if observed_cast is not None:
        shadow[:height] = observed_cast
    row.update(x=x, y=y, height=height, kind="fixed", font_size=size,
               source_shadow=zlib.compress(np.packbits(shadow).tobytes()).hex(),
               placement={"bounds": bounds, "align": align}, limits=bounds.copy())
    return row


def small_balloon_regions(a,palette,tables,existing,sample_styles):
    """Read exact small type inside a rounded rectangle with a speech tip."""
    h,w=a.shape
    if not (58<=h<=240 and 100<=w<=340 and any(q["y"]<=12 for q in existing)):
        return []
    masks=[]
    occupied=[(q["x"],q["y"],q["x"]+q["width"],q["y"]+q["height"]) for q in existing]
    present=np.unique(a)
    for bg in present:
        color=palette[bg]
        if color.min()<236 or int(color.max())-int(color.min())>19:
            continue
        for t in range(1,h-11):
            edges=np.flatnonzero(np.diff(np.pad(a[t]==bg,1)))
            for lo,hi in zip(edges[::2],edges[1::2]):
                l,r=int(lo)-2,int(hi)+2
                if l<0 or r>w or not 30<=r-l<=100:
                    continue
                rim=a[t,l+1]
                if rim==bg or not 132<=int(palette[rim].min())<=224:
                    continue
                if (a[t,r-2]!=rim or not np.all(a[t+10,l+2:r-2]==bg)
                        or a[t+10,l+1]!=rim or a[t+10,r-2]!=rim):
                    continue
                if not all(a[y,l]==rim and a[y,r-1]==rim and np.all(a[y,l+1:r-1]==bg)
                           for y in (t+1,t+9)):
                    continue
                if not (np.all(a[t+2:t+9,l]==bg) and np.all(a[t+2:t+9,r-1]==bg)):
                    continue
                if any(l+1<R and L<r-1 and t+2<B and T<t+10 for L,T,R,B in occupied):
                    continue
                # A true speech bubble has a taper of 4, 2, then 0 light
                # pixels, bounded by its own rim on each of the three rows.
                pointer=False
                for y,direction in ((t-1,-1),(t+11,1)):
                    if not (0<=y+2*direction<h):
                        continue
                    for k in range(l+4,r-9):
                        if (np.array_equal(a[y,k:k+6],(rim,bg,bg,bg,bg,rim))
                                and np.array_equal(a[y+direction,k+1:k+5],(rim,bg,bg,rim))
                                and np.array_equal(a[y+2*direction,k+2:k+4],(rim,rim))):
                            pointer=True
                            break
                if not pointer:
                    continue
                left,top,right,bottom=l+1,t+2,r-1,t+10
                panel=a[top:bottom,left:right]
                colors=np.unique(panel)
                if len(colors)!=2 or bg not in colors:
                    continue
                pen=colors[colors!=bg][0]
                if palette[pen].max()>100:
                    continue
                ink=panel==pen
                parsed=_decode_strip(np.packbits(ink.T,axis=1).tobytes())
                if not parsed:
                    continue
                _,glyphs=parsed
                if len(glyphs)<3 or sum(has_japanese_letters(c) for c,_ in glyphs)<2:
                    continue
                stops=[pos for _,pos in glyphs[1:]]+[min(right-left,glyphs[-1][1]+8)]
                letters=[(ch,pos,end-pos) for (ch,pos),end in zip(glyphs,stops)]
                bounds=[left,top,right,bottom]
                q=_region(a,palette,tables,sample_styles,left,top,right-left,8,ink,
                          np.full_like(panel,bg),letters,None,8,bounds,"center",
                          observed_cast=np.zeros_like(ink))
                q["preserve_right_margin"]=True
                masks.append(q)
                occupied.append(tuple(bounds))
    return masks


def small_comparison_labels(a,palette,tables,existing,sample_styles):
    """Read repeated pairs of exact 8px comparison labels in a diagram."""
    h,w=a.shape
    if not (68<=h<=220 and 120<=w<=260 and any(q["y"]<=12 for q in existing)):
        return []
    taken=[(q["x"],q["y"],q["x"]+q["width"],q["y"]+q["height"]) for q in existing]
    output=[]
    for pen,count in zip(*np.unique(a,return_counts=True)):
        if count<60:
            continue
        color=palette[pen]
        if color.max()<145 or int(color.max())-int(color.min())<100:
            continue
        rows={}
        raster=a==pen
        for y in np.flatnonzero(raster[15:h-9].any(1))+15:
            y=int(y)
            mask=raster[y:y+8]
            if not np.any(mask[0]) or np.count_nonzero(mask)<30:
                continue
            active=np.flatnonzero(mask.any(0))
            cells=[]
            for columns in np.split(active,np.flatnonzero(np.diff(active)>6)+1):
                x=int(columns[0])
                r=int(columns[-1])+2
                if not (21<=r-x<=72 and r<=w):
                    continue
                q=a[y:y+9,x:r]
                colors=np.unique(q)
                if len(colors)!=3 or (q[-1]==pen).any() or (q[:,-1]==pen).any():
                    continue
                bg,shade=sorted((c for c in colors if c!=pen),key=lambda c:int(palette[c].sum()))
                if palette[bg].max()>55 or palette[shade].max()>105 or bg==shade:
                    continue
                ink=q==pen
                cast=np.zeros_like(ink)
                cast[1:,1:]=ink[:-1,:-1]
                cast &= ~ink
                if not np.array_equal(cast,q==shade):
                    continue
                parsed=_decode_strip(np.packbits(ink[:8].T,axis=1).tobytes())
                if not parsed or len(parsed[1])<4:
                    continue
                glyphs=parsed[1]
                text="".join(c for c,_ in glyphs)
                if not has_japanese_letters(text):
                    continue
                cells.append((x,r,y,int(bg),int(shade),text,glyphs))
            if len(cells)==2 and 14<=cells[1][0]-cells[0][1]<=120:
                rows[y]=cells
        for top,first in rows.items():
            for bottom,second in rows.items():
                if not 25<=bottom-top<=88 or any(abs(p[0]-q[0])>2 or p[3:5]!=q[3:5] for p,q in zip(first,second)):
                    continue
                ordinal=first[0][5][0]
                ordinal_next=second[0][5][0]
                numerals="一二三四五六七八九"
                if (ordinal not in numerals[:-1] or numerals[numerals.index(ordinal)+1]!=ordinal_next
                        or first[0][5][1:]!=second[0][5][1:]):
                    continue
                before,after=(re.fullmatch(r"(.+)[+＋]([0-9０-９]{1,2})",row[1][5]) for row in (first,second))
                if (not before or not after or before[1]!=after[1]
                        or int(after[2])-int(before[2])!=1 or int(before[2])!=numerals.index(ordinal)+1):
                    continue
                for x,r,y,bg,shade,_,glyphs in (*first,*second):
                    if any(x<R and L<r and y+9>T and y<B for L,T,R,B in taken):
                        break
                else:
                    for x,r,y,bg,shade,_,glyphs in (*first,*second):
                        bounds=[x,y,r,y+9]
                        stops=[pos for _,pos in glyphs[1:]]+[min(r-x,glyphs[-1][1]+8)]
                        letters=[(c,pos,end-pos) for (c,pos),end in zip(glyphs,stops)]
                        panel=a[y:y+9,x:r]
                        q=_region(a,palette,tables,sample_styles,x,y,r-x,9,panel==pen,
                                  np.full_like(panel,bg),letters,shade,8,bounds,"left",
                                  observed_cast=panel==shade)
                        q["preserve_right_margin"]=True
                        output.append(q)
                        taken.append(tuple(bounds))
    return output


@lru_cache(maxsize=1)
def _edge_folded_kana():
    variants = {}
    for shape,(_,char,_) in _misaki_shapes().items():
        if len(shape)<4 or not "ァ"<=char<="ヺ":
            continue
        # Only remove an edge column when every one of its pixels is
        # retained in the next column; never invent a horizontal stroke.
        if shape[0]!=shape[1] and shape[0]|shape[1]==shape[1]:
            variants.setdefault(shape[1:],set()).add(char)
        if shape[-1]!=shape[-2] and shape[-1]|shape[-2]==shape[-2]:
            variants.setdefault(shape[:-1],set()).add(char)
    return variants


def _decode_kana_with_one_fold(columns):
    shapes=_misaki_shapes()
    folded=_edge_folded_kana()
    end=len(columns.rstrip(b"\0"))
    @lru_cache(None)
    def route(start,remaining):
        if start==end:
            return ((),) if not remaining else ()
        found=set()
        for stop in range(start+1,min(end,start+8)+1):
            shape=columns[start:stop]
            if not shape[-1]:
                continue
            forward=stop
            while forward<end and not columns[forward]:
                forward+=1
            if forward-stop>3:
                continue
            regular=shapes.get(shape)
            choices=[]
            if regular and "ァ"<=regular[1]<="ー":
                choices.append((regular[1],remaining))
            if remaining:
                choices.extend((ch,False) for ch in folded.get(shape,()))
            for ch,left in choices:
                for tail in route(forward,left):
                    found.add(((ch,start),*tail))
                    if len(found)>1:
                        return tuple(found)
        return tuple(found)
    complete=route(len(columns)-len(columns.lstrip(b"\0")),True)
    if len(complete)==1 and len(complete[0])>=6:
        return ((0,0,0),complete[0])


def small_strip(pixels, palette, tables, sample_styles, *, framed=False, folded_kana=False):
    height, width = pixels.shape
    colors, counts = np.unique(pixels, return_counts=True)
    if len(colors) != 3 or width > 320:
        return
    bg = colors[counts.argmax()]
    for pen, shade in (colors[colors != bg], colors[colors != bg][::-1]):
        ink = pixels == pen
        cast = np.zeros_like(ink)
        cast[1:, 1:] = ink[:-1, :-1]
        cast &= ~ink
        shadow = pixels == shade
        errors = cast ^ shadow
        n_errors = np.count_nonzero(errors)
        if n_errors:
            # Only a verified enclosing frame can corroborate imperfect cast.
            # Never relax the glyph mask or borrow a distant coloured speck.
            if not framed or n_errors > 2 or np.count_nonzero(cast & shadow) < 12:
                continue
            painted_y, painted_x = np.where(ink)
            if any(not np.any((abs(painted_y - y) <= 2) & (abs(painted_x - x) <= 2))
                   for y, x in zip(*np.where(errors))):
                continue
        yy, xx = np.where(ink)
        for top in range(max(0, int(yy.max()) - 7), min(int(yy.min()), height - 8) + 1):
            columns = np.packbits(ink[top:top + 8].T, axis=1).tobytes()
            decoded = _decode_strip(columns)
            if not decoded and framed and not n_errors:
                decoded = _decode_strip(columns, parenthetical_gap=True)
            if not decoded and folded_kana:
                decoded = _decode_kana_with_one_fold(columns)
            if not decoded:
                continue
            _, glyphs = decoded
            if len(glyphs) < 2 and not any(re.search(r"[ぁ-ヺ一-鿿]", c) for c, _ in glyphs):
                continue
            # Retain original spacing for source replay, and use the panel
            # margins independently for positioning the translated line.
            right = int(xx.max()) + 1
            starts = [col for _, col in glyphs]
            start = starts[0]
            letters = [(c, p - start, q - p) for (c, _), p, q in
                       zip(glyphs, starts, [*starts[1:], right])]
            edge = min(width, right + 1)
            align = "center" if abs(start - (width - right)) <= 3 else "left"
            if n_errors and (
                len(glyphs) < 2
                or shadow[:top].any()
                or shadow[:, :start].any()
                or shadow[:, edge:].any()
            ):
                continue
            bounds = [0 if align == "center" else start, top, width, height]
            return _region(pixels, palette, tables, sample_styles, start, top, edge-start, height-top,
                           ink[top:, start:edge], bg, letters, int(shade), 8, bounds, align,
                           shadow[top:, start:edge] if n_errors else None)


def split_ink_strip(pixels, palette, tables, sample_styles):
    """Two adjacent small font runs may have separate colours/baselines."""
    h,w = pixels.shape
    colors = np.unique(pixels)
    if len(colors) != 4 or h < 8:
        return
    bg = pixels[0,0]
    non_bg = colors[colors != bg]
    # One ink color can also have a two-tone cast. Treat the two observed
    # colors as one shadow only if their union is exactly the displaced mask.
    for pen in non_bg:
        shadows = non_bg[non_bg != pen]
        if np.any(palette[shadows].max(axis=1) >= palette[pen].max()):
            continue
        ink = pixels == pen
        cast = np.zeros_like(ink)
        cast[1:,1:] = ink[:-1,:-1]
        cast &= ~ink
        if np.array_equal(cast, (pixels != bg) & ~ink):
            counts = [np.count_nonzero(pixels == shade) for shade in shadows]
            return small_strip(np.where(cast, shadows[int(np.argmax(counts))],pixels),
                               palette,tables,sample_styles)
    for shade in non_bg:
        ink = (pixels != bg) & (pixels != shade)
        cast = np.zeros_like(ink)
        cast[1:,1:] = ink[:-1,:-1]
        cast &= ~ink
        if not np.array_equal(cast, pixels == shade):
            continue
        parts = []
        for pen in non_bg[non_bg != shade]:
            layer = pixels == pen
            yy,xx = np.where(layer)
            tails = []
            for top in range(max(0,int(yy.max())-7),min(int(yy.min()),h-8)+1):
                match = _decode_strip(np.packbits(layer[top:top+8].T,axis=1).tobytes())
                if match:
                    tails.append((top,match[1]))
            if len(tails) != 1:
                break
            top,glyphs = tails[0]
            parts.append((int(xx.min()),int(xx.max())+1,top,glyphs))
        if len(parts) != 2:
            continue
        parts.sort()
        left, right = parts
        if not (0 <= right[0]-left[1] <= 3 and abs(right[2]-left[2]) <= 1):
            continue
        glyphs = left[3] + right[3]
        if len(glyphs) < 3 or not has_japanese_letters("".join(c for c,_ in glyphs)):
            continue
        x,y = glyphs[0][1],min(left[2],right[2])
        end = min(w,right[1]+1)
        glyph_positions = [p for _,p in glyphs] + [right[1]]
        letters = [(char,at-x,stop-at) for (char,at),stop in zip(glyphs,glyph_positions[1:])]
        align = "center" if abs(x-(w-right[1])) <= 3 else "left"
        limits = [0 if align == "center" else x,y,w,h]
        return _region(pixels,palette,tables,sample_styles,x,y,end-x,h-y,
                       ink[y:,x:end],bg,letters,int(shade),8,limits,align)



def framed_small_strip(pixels, palette, tables, sample_styles):
    """Decode an intact short label without treating its frame as glyph ink."""
    height, width = pixels.shape
    if not (13 <= height <= 20 and 16 <= width <= 324):
        return
    # Follow a complete rectangular ring, not a loose rectangular contour.
    # Check inset as well as flush borders; the inside must independently
    # satisfy the exact three-colour font and drop-shadow checks.
    for inset in (0, 1, 2):
        right, bottom = width - inset - 1, height - inset - 1
        inner_height = bottom - inset - 1
        if not 8 <= inner_height <= 12:
            continue
        border = pixels[inset, inset]
        edges = (pixels[inset, inset:right + 1], pixels[bottom, inset:right + 1],
                 pixels[inset:bottom + 1, inset], pixels[inset:bottom + 1, right])
        left, top = inset + 1, inset + 1
        inner = pixels[top:bottom, left:right]
        background = inner[0, 0]
        if not all(np.all(edge == border) for edge in edges):
            # A multicolour ring needs its own continuous, uniform moat.
            if not inset or not (
                all(np.all(edge != background) for edge in edges)
                and np.all(pixels[inset - 1, inset - 1:right + 2] == background)
                and np.all(pixels[bottom + 1, inset - 1:right + 2] == background)
                and np.all(pixels[inset - 1:bottom + 2, inset - 1] == background)
                and np.all(pixels[inset - 1:bottom + 2, right + 1] == background)
            ):
                continue
        # Require background on the inside of each vertical edge, so the
        # frame never supplies a piece of a clipped letter.
        if background == border or not (
            np.all(inner[:, 0] == background)
            and np.all(inner[:, -1] == background)
        ):
            continue
        row = small_strip(inner, palette, tables, sample_styles, framed=True)
        if row:
            row["x"] += left
            row["y"] += top
            for bounds in (row["placement"]["bounds"], row["limits"]):
                bounds[:] = [bounds[0] + left, bounds[1] + top, bounds[2] + left, bounds[3] + top]
            return row


@lru_cache(maxsize=1)
def _gothic10():
    import os
    path = Path(os.environ.get("WINDIR", "C:/Windows")) / "Fonts/msgothic.ttc"
    table = {}
    if not path.is_file():
        return table
    font = ImageFont.truetype(str(path), 10)
    for code in chain(range(0x20, 0x100), range(0x8100, 0xFD00)):
        try:
            char = code.to_bytes(1 if code < 256 else 2, "big").decode("cp932")
        except UnicodeDecodeError:
            continue
        if len(char) != 1 or not char.isprintable():
            continue
        mask = font.getmask(char, mode="1")
        if mask.size in ((5, 10), (10, 10)):
            bits = np.array(mask).reshape(10, mask.size[0]) != 0
            if bits.any():
                table.setdefault(np.packbits(bits, axis=0).T.tobytes(), char)
    return table


# Bracketed input labels and arrow symbols keep their original raster,
# including the narrow cells in a mixed-width label such as an arrow key.
_INPUT_LABEL = re.compile(r"\[[^\[\]]+\]|［[^［］]+］|[\u2190-\u21ff]+")


@lru_cache(maxsize=1)
def _gothic10_index():
    font = _gothic10()
    if not font:
        return None
    index = Automaton()
    for columns, char in font.items():
        index.add_word(columns.decode("utf-16-le"), (len(columns) // 2, char))
    index.make_automaton()
    return index


def _text_runs(columns, font):
    # The 5- and 10-column glyph keys are whole packed pixel columns.
    # Enumerate exact hits once, then connect only those starts that exist.
    hits = {}
    for last, (advance, char) in font.iter(columns.decode("utf-16-le")):
        hits.setdefault(last + 1 - advance, []).append((advance, char))
    paths = {}
    ends = set()
    for x in sorted(hits, reverse=True):
        for advance, char in hits[x]:
            end = x + advance
            right = paths[end][0] if end in paths else end
            if x not in paths or (right, advance) > (paths[x][0], paths[x][2]):
                paths[x] = (right, char, advance)
        ends.add(x + paths[x][2])
    for start in sorted(paths.keys() - ends):
        cells = []
        pos = start
        while pos in paths:
            _, char, advance = paths[pos]
            cells.append((char, pos, advance))
            pos += advance
        text = "".join(c for c, _, _ in cells)
        last = 0
        for token in _INPUT_LABEL.finditer(text):
            if token.start() > last:
                yield cells[last:token.start()]
            last = token.end()
        if last < len(cells):
            yield cells[last:]


def small_barred_prose(pixels, palette, tables, sample_styles):
    # Independent end bars and regular blank scanlines corroborate a screen
    # of real small type. Only complete exact rows are safe to export.
    h,w = pixels.shape
    if not (64 <= h <= 288 and 96 <= w <= 480):
        return []
    bar = pixels[0,w//2]
    full = (pixels[:,3:-3] == bar).all(1)
    if not full[[0,-1]].all():
        return []
    inside = np.flatnonzero(~full)
    if len(inside) < 46:
        return []
    y0,y1 = int(inside[0]),int(inside[-1])+1
    if not 2 <= y0 == h-y1 <= 16 or full[y0:y1].any():
        return []
    table = pixels[y0:y1]
    bg = table[0,0]
    if bg == bar or not (table[:,[0,-1]] == bg).all():
        return []
    ink = table != bg
    bands = np.flatnonzero(np.diff(np.r_[False,ink.any(1),False])).reshape(-1,2)
    if (not 5 <= len(bands) <= 24 or not (bands[:,1]-bands[:,0] == 9).all()
            or (np.diff(bands[:,0]) == 10).sum() < 3 or bands[-1,1] >= len(table)):
        return []
    tones = np.unique(table[ink])
    if (len(tones) != 1 or tones[0] == bar
            or int(palette[tones[0]].min())-int(palette[bg].max()) < 96):
        return []
    font = _gothic10_index()
    if not font:
        return []
    result = []
    for y,_ in bands:
        y = int(y)
        lane = ink[y:y+10]
        packed = np.packbits(lane,axis=0).T.copy().tobytes()
        spans = {}
        for letters in _text_runs(packed,font):
            if len(letters)<4 or sum(has_japanese_letters(c) for c,_,_ in letters)<3:
                continue
            l = letters[0][1]
            r = letters[-1][1]+letters[-1][2]
            if l < 3 or r > w-3 or lane[:,:l].any() or lane[:,r:].any():
                continue
            spans[(l,r,"".join(c for c,_,_ in letters))] = letters
        if len(spans) != 1:
            continue
        (l,r,_),letters = next(iter(spans.items()))
        cells = [(c,x-l,a) for c,x,a in letters]
        shape = lane[:,l:r]
        top = y0+y
        result.append(_region(pixels,palette,tables,sample_styles,l,top,r-l,10,shape,
                              bg,cells,None,10,[l,top,w-3,top+10],"left",np.zeros_like(shape)))
    return result if len(result) >= (len(bands)+1)//2 else []


def small_regions(pixels, palette, tables, occupied, sample_styles):
    height, width = pixels.shape
    if height < 10 or width < 10:
        return
    # Search light text on a flat or checkerboard panel. The luminance split
    # proposes candidates only; the complete ink, cast and background below
    # must independently explain every pixel of a run.
    light = (palette.max(1) >= 144)[pixels]
    taken = np.zeros_like(light)
    for r in occupied:
        taken[r["y"]:r["y"]+r["height"], r["x"]:r["x"]+r["width"]] = True
    light[taken] = False
    font = _gothic10_index()
    if not font:
        return
    for y in range(height - 9):
        band = light[y:y+10]
        if not band.any():
            continue
        cols = np.packbits(band, axis=0).T.copy().tobytes()
        for cells in _text_runs(cols, font):
            if len(cells) < 2 or not has_japanese_letters("".join(c for c, _, _ in cells)):
                continue
            x = cells[0][1]
            pos = cells[-1][1] + cells[-1][2]
            letters = [(c, at-x, advance) for c, at, advance in cells]
            if band[:, pos-1].any():
                # A halfwidth glyph can reach its cell edge. Include its
                # one-pixel cast only if the neighbouring column has no ink.
                if pos == width or band[:, pos].any():
                    continue
                pos += 1
            w = pos-x
            if taken[y:y+10, x:pos].any():
                continue
            ink = band[:, x:pos]
            cast = np.zeros_like(ink)
            cast[1:, 1:] = ink[:-1, :-1]
            cast &= ~ink
            tile = pixels[y:y+10, x:pos]
            shades = np.unique(tile[cast])
            if len(shades) != 1 or ink[-1].any() or ink[:, -1].any():
                continue
            background = tile.copy()
            free = ~(ink | cast)
            parity = np.indices(ink.shape).sum(0) % 2
            for phase in (0, 1):
                colors = np.unique(tile[free & (parity == phase)])
                if len(colors) != 1 or colors[0] == shades[0]:
                    break
                background[parity == phase] = colors[0]
            else:
                bounds = [x, y, pos, y+10]
                taken[y:y+10, x:pos] = True
                yield _region(pixels, palette, tables, sample_styles, x, y, w, 10, ink, background,
                              letters, int(shades[0]), 10, bounds, "left")



def small_misaki_shadow_grid(pixels, palette, tables, prior, sample_styles):
    """Read a regular matrix of exact small-font labels with a true source cast."""
    h,w = pixels.shape
    if not (44 <= h <= 112 and 100 <= w <= 384 and len(prior) <= 2
            and all(q.get("uncertain") and q.get("kind")=="fixed" and not q.get("frame")
                    and not q.get("spills") for q in prior)):
        return []
    colors, counts = np.unique(pixels, return_counts=True)
    if len(colors) != 3 or counts.max() * 4 < 3*pixels.size:
        return []
    bg = colors[counts.argmax()]
    foreground = sorted((int(v) for v in colors if v != bg),key=lambda v:int(palette[v].sum()))
    shade, pen = foreground
    ink, cast = pixels == pen, pixels == shade
    if palette[pen].max() < 144 or ink[[0,-1]].any() or ink[:,[0,-1]].any():
        return []
    shifted = np.zeros_like(ink)
    shifted[1:,1:] = ink[:-1,:-1]
    if not np.array_equal(shifted & ~ink,cast):
        return []
    ys = np.flatnonzero(ink.any(1))
    if not len(ys):
        return []
    bands = np.split(ys, np.flatnonzero(np.diff(ys)>1)+1)
    if not 3 <= len(bands) <= 6 or any(len(y)!=7 for y in bands):
        return []
    yp = np.diff([y[0] for y in bands])
    if not np.all(yp==yp[0]) or not 10<=yp[0]<=16:
        return []
    out,ranges = [],[]
    for band in bands:
        y = int(band[0])
        cols = np.flatnonzero(ink[band].any(0))
        cells = np.split(cols,np.flatnonzero(np.diff(cols)>8)+1)
        if not 3 <= len(cells) <= 8:
            return []
        starts = np.array([c[0] for c in cells])
        pitch = np.diff(starts)
        if not 24 <= pitch.min() <= pitch.max() <= 72 or np.ptp(pitch)>3:
            return []
        if ranges and (len(starts)!=len(ranges[0]) or np.max(abs(starts-ranges[0]))>2):
            return []
        ranges.append(starts)
        for cell in cells:
            x, right = int(cell[0]), int(cell[-1]+2)
            if not 14<=right-x<=50:
                return []
            native = ink[y:y+8,x:right]
            result = _decode_strip(np.packbits(native.T,axis=1).tobytes())
            if not result or result[0][1] or len(result[1])<3 or not has_japanese_letters("".join(c for c,_ in result[1])):
                return []
            letters = [(c, pos, (result[1][i+1][1] if i+1<len(result[1]) else right-x)-pos)
                       for i,(c,pos) in enumerate(result[1])]
            box = [x,y,right,y+8]
            row = _region(pixels,palette,tables,sample_styles,x,y,right-x,8,native,bg,
                          letters,shade,8,box,"left",cast[y:y+8,x:right])
            # Reuse the observed ink RGB rather than allocating a default near-white palette slot.
            token = "#"+bytes(palette[pen]).hex().upper()
            row["styles"] = {token:(bytes(palette[pen])*256).hex()}
            row["source_default_style"] = token
            out.append(row)
    allowed = np.zeros_like(ink)
    for q in out:
        x,y,wq,hq = (q[k] for k in ("x","y","width","height"))
        allowed[y:y+hq,x:x+wq] = True
    if np.any((ink | cast)&~allowed):
        return []
    for q in prior:
        x,y,wq,hq = (q[k] for k in ("x","y","width","height"))
        clip = q.get("clip_top",0)
        if not q.get("ink") or not (0 <= x < x+wq <= w and 0 <= y < y+hq <= h and 0<=clip<=16-hq):
            return []
        original = np.frombuffer(zlib.decompress(bytes.fromhex(q["ink"])),np.uint8)
        mask = np.unpackbits(original,count=16*wq).reshape(16,wq)[clip:clip+hq].astype(bool)
        if np.any(mask&~((ink|cast)&allowed)[y:y+hq,x:x+wq]):
            return []
    return out


def small_shadowless_captions(pixels, palette, tables, occupied, sample_styles):
    """Read a complete centered ten-pixel line beside established text."""
    h,w=pixels.shape
    if h<256 or w>320 or not occupied:
        return
    font=_gothic10_index()
    if not font:
        return
    anchors=[(q["y"]+q["height"],q["x"],q["width"]) for q in occupied
             if 8<=q["height"]<=16 and abs(2*q["x"]+q["width"]-w)<=5]
    if not anchors:
        return
    taken=np.zeros_like(pixels,dtype=bool)
    for q in occupied:
        x,y,r,b=(q[k] for k in ("x","y","width","height"))
        taken[y:y+b,x:x+r]=True
    rows=sorted({y for b,_,_ in anchors for y in range(b,min(h-9,b+48))})
    for y in rows:
        strip=pixels[y:y+10]
        bg=strip[0,0]
        if not (np.all(strip[:,[0,-1]]==bg) and not taken[y:y+10].any()):
            continue
        ink=strip!=bg
        if not ink[0].any() or ink[-1].any():
            continue
        fg=np.unique(strip[ink])
        if len(fg)!=1 or int(palette[fg[0]].min())-int(palette[bg].min())<80:
            continue
        columns=np.packbits(ink,axis=0).T.copy().tobytes()
        for cells in _text_runs(columns,font):
            if not 6<=len(cells)<=30 or sum(has_japanese_letters(c) for c,_,_ in cells)<3:
                continue
            x=cells[0][1]
            end=cells[-1][1]+cells[-1][2]
            if end>=w or abs(x+end-w)>10 or ink[:,:x].any() or ink[:,end:].any():
                continue
            w0=end-x
            letters=[(c,l-x,k) for c,l,k in cells]
            body=ink[:,x:end]
            bounds=[x,y,end,y+10]
            taken[y:y+10,x:end]=True
            yield _region(pixels,palette,tables,sample_styles,x,y,w0,10,body,bg,
                          letters,None,10,bounds,"left",np.zeros_like(body))
            break


def _tight_ten_columns(mask):
    return np.packbits(mask,axis=0,bitorder="little").T.copy().view("<u2").ravel()


@lru_cache(maxsize=1)
def _build_tight_ten_shapes():
    """Keep both tight strokes and unambiguous full cells from the same fonts."""
    from collections import defaultdict
    from os import environ

    fonts=Path(environ.get("WINDIR","C:/Windows"))/"Fonts"
    tables=defaultdict(set)
    cells = {}
    for file,face in (("msgothic.ttc",0),("msgothic.ttc",1),("msgothic.ttc",2),("msmincho.ttc",0)):
        path=fonts/file
        if not path.is_file():
            continue
        font=ImageFont.truetype(str(path),10,index=face)
        for code in chain(range(0x20,0x100),range(0x8100,0xFD00)):
            try:
                ch=code.to_bytes(1 if code<256 else 2,"big").decode("cp932")
            except UnicodeDecodeError:
                continue
            if len(ch)!=1 or not ch.isprintable() or not ch.strip():
                continue
            src=font.getmask(ch,mode="1")
            width,height=src.size
            if not (2<=width<=12 and 3<=height<=10):
                continue
            bitmap=(np.asarray(src)>0).reshape(height,width)
            ys,xs=np.nonzero(bitmap)
            if not len(xs):
                continue
            if face == 0 and src.size == (10, 10):
                key = bitmap.tobytes()
                cells[key] = ch if cells.get(key, ch) == ch else None
            vis=bitmap[ys.min():ys.max()+1,xs.min():xs.max()+1]
            padded=np.zeros((10,vis.shape[1]),dtype=bool)
            padded[:len(vis)]=vis
            columns=tuple(map(int,_tight_ten_columns(padded)))
            tables[columns].add((ch,width))
    return tables, cells


_tight_ten_lock = Lock()


def _tight_ten_shapes(*, full_cells=False):
    # Free-threaded picture workers should build this index only once.
    with _tight_ten_lock:
        tight, cells = _build_tight_ten_shapes()
    return cells if full_cells else tight


def _decode_tight_ten(key, shapes, *, outlined=False, tracked=False, key_fields=False):
    @lru_cache(None)
    def suffix(i):
        if i==len(key):
            return 0, ((),)
        best=None
        result={}
        for k in range(i+(1 if key_fields else 2),min(len(key),i+12)+1):
            if not key[k-1]:
                continue
            columns = key[i:k]
            union = 0
            for column in columns:
                union |= int(column)
            top = (union & -union).bit_length() - 1
            if top > (8 if outlined else 4):
                continue
            variants = shapes.get(tuple(int(c) >> top for c in columns), ())
            if key_fields and len(columns)==1:
                variants = [(ch,w) for ch,w in variants if ch in ":："]
            if key_fields and i==0 and any(ch=="Z" for ch,_ in variants):
                variants = [(ch,w) for ch,w in variants if ch!="Ζ"]
            if not variants:
                continue
            ahead=k
            while ahead<len(key) and not key[ahead]:
                ahead+=1
            gap=ahead-k
            if gap > (10 if outlined else 8 if key_fields else 5 if tracked else 4):
                continue
            tail_cost, tails=suffix(ahead)
            for ch,advance in variants:
                dev=abs(ahead-i-advance)
                if not tails or (ahead<len(key) and dev > (6 if key_fields else 4 if outlined or tracked else 3)):
                    continue
                cost=tail_cost+dev
                if best is None or cost<best:
                    best=cost
                    result.clear()
                if cost!=best:
                    continue
                for tail in tails:
                    p=((ch,i,ahead-i),*tail)
                    result.setdefault("".join(x[0] for x in p),p)
                    if len(result)>3:
                        break
        return best, tuple(result.values())[:3]

    _, candidates=suffix(0)
    return candidates[0] if len(candidates)==1 else ()



def _fold_ten_columns(columns):
    return tuple(int(c) for c, _ in groupby(columns))


@lru_cache(maxsize=1)
def _folded_ten_shapes():
    from collections import defaultdict
    direct, loss = defaultdict(set), defaultdict(set)
    for columns, variants in _build_tight_ten_shapes()[0].items():
        shape = _fold_ten_columns(columns)
        if len(shape) < 2:
            continue
        forms = {(char, advance, len(columns)) for char, advance in variants}
        direct[shape].update(forms)
        for i, column in enumerate(columns):
            # An entirely lost column must be a single foreground pixel.
            if column and not column & (column-1):
                reduced = _fold_ten_columns(columns[:i] + columns[i+1:])
                if len(reduced) >= 2 and reduced[0] and reduced[-1]:
                    loss[reduced].update(forms)
    return direct, loss


def _decode_one_folded_column(key, direct, loss):
    @lru_cache(None)
    def suffix(i, available):
        if i == len(key):
            return ((0, 0, "", ()),)
        results = {}
        for end in range(i+2, min(len(key), i+12)+1):
            columns = key[i:end]
            if not columns[-1]:
                continue
            union = 0
            for c in columns:
                union |= int(c)
            shift = (union & -union).bit_length()-1
            if shift > 4:
                continue
            shape = _fold_ten_columns(int(c) >> shift for c in columns)
            after = end
            while after < len(key) and not key[after]:
                after += 1
            if after-end > 5:
                continue
            for missing, table in ((0, direct), (1, loss)):
                if missing > available:
                    continue
                for char, advance, width in table.get(shape, ()):
                    spacing = abs(after-i-advance)
                    horizontal = abs(end-i+missing-width)
                    if (after < len(key) and spacing > 4) or horizontal > 2:
                        continue
                    for dropped, cost, text, path in suffix(after, available-missing):
                        value = char + text
                        candidate = (dropped+missing, cost+spacing+horizontal,
                                     value, ((char,i,after-i), *path))
                        if value not in results or candidate < results[value]:
                            results[value] = candidate
        return tuple(sorted(results.values())[:2])

    options = suffix(0, 1)
    if not options or options[0][0] != 1:
        return ()
    if len(options) > 1 and options[1][1]-options[0][1] < 4:
        # Stroke loss can make different glyphs look identical. Only recover
        # when the physically observed advances separate the possible readings.
        return ()
    return options[0][3]



def _bracketed_note_boundary(ink):
    """Find a different field fenced off by opposing source brackets."""
    xs = np.flatnonzero(ink.any(0))
    if not len(xs):
        return None
    edges = np.flatnonzero(np.diff(xs) > 1)
    if len(edges) < 3:
        return None
    last = int(xs[edges[-1]+1])
    finish = int(xs[-1])+1
    for i, gap in zip(edges[:-1], edges[1:]):
        end = int(xs[i])+1
        first, right = int(xs[i+1]), int(xs[gap])+1
        # Leave an unsupported qualifier untouched only at a measured
        # inter-field gap, never at a child glyph's bearing within a word.
        if (end < 48 or first-end < 4 or last-right < 10
                or not 2 <= right-first == finish-last <= 4):
            continue
        a, b = ink[:,first:right], ink[:,last:finish]
        if not np.array_equal(a, b[:,::-1]):
            continue
        yy, xx = np.nonzero(a)
        if (7 <= len(yy) <= 10 and np.all(np.diff(yy) == 1)
                and xx[0] == xx[-1] == a.shape[1]-1
                and np.count_nonzero(xx == 0) >= 2):
            return end
    return None


def _centered_ten_caption(ink):
    """Require the complete, centered shape of a single isolated caption."""
    h,w = ink.shape
    ys = np.flatnonzero(ink.any(1))
    if len(ys) != 9 or ys[-1]-ys[0] != 8 or ys[0]+10 > h or abs(ys[0]+ys[-1]+1-h)>6:
        return []
    xs = np.flatnonzero(ink.any(0))
    l,r = int(xs[0]), int(xs[-1])+1
    if not 36 <= r-l <= 184 or abs(l+r-w)>6 or np.diff(xs).max()>5:
        return []
    y = int(ys[0])
    lane = ink[y:y+10, l:r]
    letters = _decode_tight_ten(tuple(_tight_ten_columns(lane)), _tight_ten_shapes())
    if not 4 <= len(letters) <= 22 or sum(has_japanese_letters(c) for c,_,_ in letters)<3:
        return []
    return [(l,y,r,lane,letters)]


def _tracked_ten_paragraph(ink):
    """A solid-ground paragraph can widen its tracking by one blank pixel."""
    bands = np.flatnonzero(np.diff(np.r_[False,ink.any(1),False])).reshape(-1,2)
    if not 3 <= len(bands) <= 6 or not np.all(bands[:,1]-bands[:,0] == 9):
        return []
    pitch = np.diff(bands[:,0])
    if not 11 <= pitch[0] <= 24 or not np.all(pitch == pitch[0]) or bands[-1,1] == len(ink):
        return []
    shapes = _tight_ten_shapes()
    out = []
    for y,_ in bands:
        lane = ink[y:y+10]
        visible = np.flatnonzero(lane.any(0))
        left,right = int(visible[0]), int(visible[-1])+1
        if not 30 <= right-left <= 184 or out and left != out[0][0]:
            return []
        tile = lane[:,left:right]
        letters = _decode_tight_ten(tuple(_tight_ten_columns(tile)), shapes, tracked=True)
        if (not 4 <= len(letters) <= 22 or sum(has_japanese_letters(c) for c,_,_ in letters)<3
                or any(not 10<=advance<=14 for _,_,advance in letters[:-1])):
            return []
        out.append((left,int(y),right,tile,letters))
    return out


def _ten_pixel_prompt(ink, choices, shapes):
    """The two decoded choices witness a short header on the same ink layer."""
    bands = np.flatnonzero(np.diff(np.r_[False,ink.any(1),False])).reshape(-1,2)
    if len(bands) != 2 or not np.all(bands[:,1]-bands[:,0] == 9):
        return []
    top,bottom = map(int,bands[:,0])
    same_row = [q for q in choices if q["y"] == bottom]
    if len(choices) != 2 or len(same_row) != 2 or not 10 <= bottom-top <= 16:
        return []
    whole = ink[top:top+10]
    xs = np.flatnonzero(whole.any(0))
    l,r = int(xs[0]), int(xs[-1])+1
    first = min(same_row,key=lambda q:q["x"])
    if (l != first["x"] or not 18 <= r-l <= first["width"]
            or np.diff(xs).max() > 5):
        return []
    lane = whole[:,l:r]
    letters = _decode_tight_ten(tuple(_tight_ten_columns(lane)),shapes)
    if not 2 <= len(letters) <= 4 or sum(has_japanese_letters(c) for c,_,_ in letters)<2:
        return []
    return [(l,top,r,lane,letters)]


def small_key_legend(pixels, palette, tables, sample_styles):
    """Read isolated stock-font key legends on a two-colour picture."""
    import re
    h,w = pixels.shape
    if not 64 <= h <= 384 or not 96 <= w <= 480:
        return []
    counts = np.bincount(pixels.ravel(),minlength=256)
    if (counts!=0).sum() != 2:
        return []
    bg = int(counts.argmax())
    fg = int(np.flatnonzero((counts!=0)&(np.arange(256)!=bg))[0])
    if (counts[fg] < 100 or counts[fg]*30 > pixels.size
            or np.max(np.abs(palette[fg].astype(np.int16)-palette[bg])) < 80):
        return []
    mask = pixels == fg
    rows = np.flatnonzero(mask.any(1))
    if not len(rows) or not 8 <= rows[-1]-rows[0]+1 <= 9:
        return []
    y = int(rows[0])
    if y+10 > h or pixels[y+9].max() != bg or (y>20 and h-int(rows[-1])>20):
        return []
    ink = mask[y:y+10]
    cols = np.flatnonzero(ink.any(0))
    groups = np.split(cols,np.flatnonzero(np.diff(cols)>10)+1)
    if not 2 <= len(groups) <= 5:
        return []
    fields = []
    codes = _tight_ten_shapes()
    key_count = 0
    for group in groups:
        left,right = int(group[0]), int(group[-1]+1)
        sub = ink[:,left:right]
        key = tuple(map(int,_tight_ten_columns(sub)))
        parsed = _decode_tight_ten(key,codes,tracked=True,key_fields=True)
        text = "".join(ch for ch,_,_ in parsed)
        if sum(has_japanese_letters(ch) for ch in text) < 2:
            continue
        key_count += bool(re.match(r"^(?:[A-Z]\d{0,2}|[\u2190-\u2193]{1,4})[:\uff1a]",text))
        bounds = [left,y,right,y+10]
        fields.append(_region(pixels,palette,tables,sample_styles,left,y,right-left,10,sub,bg,
                              list(parsed),None,10,bounds,"left",np.zeros_like(sub)))
    return fields if key_count >= 2 else []


def _ten_grid(ink, starts):
    """An exact, common cell origin keeps narrow marks from splitting into punctuation."""
    spans = []
    for y in starts:
        cols = np.flatnonzero(ink[y:y+10].any(0))
        spans.append((y, int(cols[0]), int(cols[-1])+1))
    lefts = [left for _, left, _ in spans]
    cells = _tight_ten_shapes(full_cells=True)
    result = []
    origins = range(max(0, max(lefts)-9), min(lefts)+1)
    for x, step in product(origins, (10, 11)):
        rows = []
        for y, _, end in spans:
            width = (end-x-1)//step*step + 10
            if width < 20 or x+width > ink.shape[1]:
                break
            mask = ink[y:y+10, x:x+width]
            if end > x+width or (step > 10 and mask[:, 10::step].any()):
                break
            offsets = range(0, width, step)
            chars = [cells.get(mask[:, i:i+10].tobytes()) for i in offsets]
            if not all(chars) or sum(map(has_japanese_letters, chars)) < 2:
                break
            rows.append((x, y, mask, [(c, i, min(step, width-i)) for c, i in zip(chars, offsets)]))
        else:
            if result:
                return []
            result = rows
    return result


def small_panel_labels(pixels, palette, sample_styles):
    """Require repeated exact labels, either on a common grid or inside a closed rim."""
    h, w = pixels.shape
    if h < 20 or w < 30:
        return []
    counts = np.bincount(pixels.ravel())
    bg = int(counts.argmax())
    flat = counts[bg]*4 >= 3*pixels.size
    framed = h <= 240 and w <= 320 and 3 <= np.count_nonzero(counts) <= 16
    if not (flat or framed):
        return []
    for pen in np.flatnonzero(counts >= 65):
        if pen == bg:
            continue
        ink = pixels == pen
        bands = np.flatnonzero(np.diff(ink.any(1), prepend=False, append=False)).reshape(-1, 2)
        starts = [y for y, end in bands.tolist() if end-y == 9 and end < h]
        if flat and len(starts) == len(bands) >= 2:
            rows = []
            for x, y, mask, letters in _ten_grid(ink, starts):
                width = mask.shape[1]
                if width < 30 or not np.all(mask | (pixels[y:y+10, x:x+width] == bg)):
                    rows = []
                    break
                row = _region(pixels, palette, (), sample_styles, x, y, width, 10, mask, bg,
                              letters, None, 10, [x, y, x+width, y+10], "left", np.zeros_like(mask))
                if len(row["styles"]) == 1:
                    row["source_default_style"] = next(iter(row["styles"]))
                rows.append(row)
            if rows:
                return rows
        if framed and starts:
            rows = _outlined_menu(pixels, palette, sample_styles, ink, starts)
            if rows:
                return rows
    return []


def _outlined_menu(pixels, palette, sample_styles, ink, starts):
    """Retain button shortcuts and demand matching paper and outline on aligned fields."""
    groups = {}
    for y in starts:
        if not y:
            continue
        cols = np.flatnonzero(ink[y:y+9].any(0))
        for run in np.split(cols, np.flatnonzero(np.diff(cols) > 10)+1):
            x, end = int(run[0]), int(run[-1])+1
            if not x or end >= pixels.shape[1] or end-x < 14:
                continue
            mask = ink[y-1:y+10, x-1:end+1]
            outline = cardinal_outline(mask)
            tile = pixels[y-1:y+10, x-1:end+1]
            edges = np.unique(tile[outline])
            paper = np.unique(tile[~(mask | outline)])
            if len(edges) != 1 or len(paper) != 1 or edges[0] == paper[0]:
                continue
            key = tuple(_tight_ten_columns(mask[1:, 1:-1]))
            decoded = _decode_tight_ten(key, _tight_ten_shapes(), outlined=True)
            text = "".join(ch for ch, _, _ in decoded)
            if len(decoded) >= 4 and re.match(r"^[A-ZＡ-Ｚ][:：]", text):
                first = decoded[2][1]
                decoded = [(c, dx-first, adv) for c, dx, adv in decoded[2:]]
                x += first
                mask, outline = mask[:, first:], outline[:, first:]
                if mask[:, 0].any() or not np.array_equal(cardinal_outline(mask), outline):
                    continue
            if len(decoded) < 2 or not all(has_japanese_letters(ch) for ch, _, _ in decoded):
                continue
            bg, edge = int(paper[0]), int(edges[0])
            groups.setdefault((bg, edge), []).append((x, y, end, mask, outline, decoded))
    result = []
    for (bg, edge), fields in groups.items():
        for x, y, end, mask, outline, decoded in fields:
            if not any((x == l and y != t) or (x != l and y == t) for l, t, *_ in fields):
                continue
            bounds = [x-1, y-1, end+1, y+10]
            result.append(_outlined_ten_row(pixels, palette, (), sample_styles, mask, outline,
                                            bg, edge, decoded, bounds, bounds.copy(), "left"))
    return result


def small_shadowless_diagram_labels(pixels,palette,tables,sample_styles):
    """Read exact compact proportional text without touching neighboring art."""
    h,w=pixels.shape
    if not (120<=h<=512 and 120<=w<=640):
        return
    amounts=np.bincount(pixels.ravel(),minlength=256)
    bg=int(amounts.argmax())
    if amounts[bg]*4<pixels.size*3:
        return
    fills=[int(f) for f in np.flatnonzero((amounts>=40)&(amounts<=pixels.size//13))
           if f!=bg and np.max(abs(palette[f].astype(np.int16)-palette[bg]))>=90]
    if not (0<len(fills)<=24):
        return
    shapes=None
    for fg in fills:
        ink_color = pixels == fg
        if np.count_nonzero(amounts) == 2:
            lines = _tracked_ten_paragraph(ink_color)
            align = "left" if lines else "center"
            lines = lines or _centered_ten_caption(ink_color)
            if lines:
                for l,y,r,ink,letters in lines:
                    yield _region(pixels,palette,tables,sample_styles,l,y,r-l,10,ink,bg,
                                  letters,None,10,[l,y,r,y+10],align,np.zeros_like(ink))
                continue
        taken = np.zeros_like(pixels, dtype=bool)
        found = []
        rejected = []
        # The region needs all nine ink rows and at least 45 physical
        # pixels. Reject empty/sparse candidate windows before reading columns.
        row_counts = np.count_nonzero(ink_color, axis=1)
        window = np.lib.stride_tricks.sliding_window_view(row_counts, 9)[:-1]
        viable = np.flatnonzero(window.all(axis=1) & (window.sum(axis=1) >= 45))
        for y in viable:
            y = int(y)
            color = ink_color[y:y+10]
            tile = pixels[y:y+10]
            safe = np.all((tile == bg) | color, axis=0) & ~taken[y:y+10].any(0)
            contact = np.flatnonzero(safe & color.any(0))
            if len(contact) < 18:
                continue
            # Count impassable columns between two ink columns. This is
            # equivalent to breaking at each sprite/other colour, without
            # constructing many small arrays for the empty drawing area.
            divisions = np.cumsum(~safe, dtype=np.int32)[contact]
            cuts = np.flatnonzero((np.diff(contact) > 5) | (np.diff(divisions) != 0)) + 1
            for start, stop in zip(np.r_[0, cuts], np.r_[cuts, len(contact)]):
                if stop-start < 18:
                    continue
                l, r = int(contact[start]), int(contact[stop-1])+1
                ink = color[:,l:r]
                if not (20 <= r-l <= 184 and ink[0].any() and not ink[-1].any()
                        and np.count_nonzero(ink.any(1)) == 9 and np.count_nonzero(ink) >= 45):
                    continue
                if shapes is None:
                    shapes = _tight_ten_shapes()
                if not shapes:
                    return
                letters = _decode_tight_ten(tuple(_tight_ten_columns(ink)), shapes)
                if not 4 <= len(letters) <= 22 or sum(has_japanese_letters(c) for c,_,_ in letters) < 2:
                    if not letters:
                        rejected.append((l,y,r))
                    continue
                taken[y:y+10,l:r] = True
                found.append(_region(pixels,palette,tables,sample_styles,l,y,r-l,10,ink,bg,
                                     letters,None,10,[l,y,r,y+10],"left",np.zeros_like(ink)))
        # Independent captions on one baseline corroborate the diagram style.
        if len({r["y"] for r in found}) < len(found):
            yield from found
            if np.count_nonzero(amounts) == 2:
                for l,y,r,ink,letters in _ten_pixel_prompt(ink_color,found,shapes):
                    yield _region(pixels,palette,tables,sample_styles,l,y,r-l,10,ink,bg,
                                  letters,None,10,[l,y,r,y+10],"left",np.zeros_like(ink))
            support = [(r["x"], r["y"], r["x"]+r["width"]) for r in found]
            fold = None
            for l,y,r in rejected:
                if (r-l < 48 or taken[y:y+10,l:r].any()
                        or not any(abs(x-l) <= 2 and 11 <= y-top <= 25 for x,top,_ in support)):
                    continue
                ink = ink_color[y:y+10,l:r]
                note = _bracketed_note_boundary(ink)
                if note is not None:
                    r = l+note
                    ink = ink[:,:note]
                if not any(11 <= bottom-y <= 25 and min(r,end)-max(l,x) >= (r-l)//2
                           for x,bottom,end in support):
                    continue
                if fold is None:
                    with _tight_ten_lock:
                        fold = _folded_ten_shapes()
                letters = _decode_one_folded_column(tuple(_tight_ten_columns(ink)), *fold)
                if 6 <= len(letters) <= 22 and sum(has_japanese_letters(c) for c,_,_ in letters) >= 5:
                    taken[y:y+10,l:r] = True
                    yield _region(pixels, palette, tables, sample_styles, l, y, r-l, 10,
                                  ink, bg, letters, None, 10, [l,y,r,y+10], "left")



def _join_ten_parts(pixels, bg, ink_color, found, shapes, palette, tables, sample_styles):
    """Keep measured spaces between exact ten-pixel runs on a witnessed fill."""
    if shapes is None or len(found) < 3:
        return found
    h,w=pixels.shape
    bands=sorted({r["y"] for r in found})
    if len(bands)<2:
        return found
    starts=np.flatnonzero(np.diff(np.r_[False,ink_color.any(1),False])).reshape(-1,2)
    anchors=[int(y) for y,b in starts if b-y==9 and int(y) in bands]
    if len(anchors)<2:
        return found
    all_y=[int(y) for y,b in starts if int(b)-int(y)==9]
    pitches={v-u for u,v in zip(all_y,all_y[1:]) if 12<=v-u<=24}
    if len(pitches)!=1 or any((y-anchors[0])%next(iter(pitches)) for y in anchors):
        return found
    pitch=next(iter(pitches))
    results=[]
    remove=set()
    for y,b in starts:
        y,b=int(y),int(b)
        if b-y!=9 or y+10>h or not any(12<=abs(int(yy)-y)<=24 and int(bb)-int(yy)==9 and (int(yy)-y)%pitch==0 for yy,bb in starts):
            continue
        arr=ink_color[y:y+10]
        if arr[-1].any():
            continue
        xx=np.flatnonzero(arr.any(0))
        groups=np.split(xx,np.flatnonzero(np.diff(xx)>5)+1)
        if not 2<=len(groups)<=6:
            continue
        l,R=int(xx[0]),int(xx[-1])+1
        if not 36<=R-l<=256 or not np.all((pixels[y:y+10,l:R]==bg)|arr[:,l:R]):
            continue
        near=[r for r in found if r["y"]==y]
        if not near:
            continue # no new non-anchored grouping; another pass can check those
        if min(abs(r["x"]-l) for r in near)>2:
            continue
        seq=[]
        valid=True
        for g in groups:
            a,e=int(g[0]),int(g[-1])+1
            if seq:
                prev=seq[-1][1]+seq[-1][2]
                if not 4<=a-l-prev<=13:
                    valid=False
                    break
                seq.append((" ",prev,a-l-prev))
            q=_decode_tight_ten(tuple(_tight_ten_columns(arr[:,a:e])),shapes)
            if not q or not any(has_japanese_letters(c) for c,_,_ in q):
                valid=False
                break
            seq.extend((c,x+a-l,d) for c,x,d in q)
        if not valid or not sum(has_japanese_letters(c) for c,_,_ in seq)>=6:
            continue
        mask=arr[:,l:R]
        vals="".join(c for c,_,_ in seq)
        if not all(r["x"]>=l and r["x"]+r["width"]<=R
                   and re.sub(r"\\C\[[^\]]+\]", "", r["text"]) in vals for r in near):
            continue
        row=_region(pixels,palette,(),sample_styles,l,y,R-l,10,mask,bg,seq,None,10,
                    [l,y,R,y+10],"left",np.zeros_like(mask))
        if len(row["styles"])!=1:
            continue
        row["source_default_style"]=next(iter(row["styles"]))
        results.append(row)
        remove.update(map(id,near))
    return [r for r in found if id(r) not in remove]+results


def complete_spaced_ten_rows(pixels, palette, tables, prior, sample_styles):
    """Reunite small-font parts only with repeated same-color line witnesses."""
    h,w=pixels.shape
    if not (120<=h<=512 and 120<=w<=640 and 3<=len(prior)<=100):
        return prior
    families={}
    for r in prior:
        if (r.get("font_size")!=10 or r.get("kind")!="fixed" or r.get("height")!=10
                or r.get("shadow") is not None or r.get("frame") or r.get("clip_top")
                or not r.get("ink_palette")):
            continue
        pens=set(zlib.decompress(bytes.fromhex(r["ink_palette"])))
        if len(pens)==1:
            families.setdefault(next(iter(pens)),[]).append(r)
    if not families:
        return prior
    bg=int(np.bincount(pixels.ravel()).argmax())
    shapes=None
    result=prior
    for pen,family in families.items():
        if pen==bg or len(family)<3 or len({r["y"] for r in family})<2:
            continue
        if shapes is None:
            shapes=_tight_ten_shapes()
        parsed=_join_ten_parts(pixels,bg,pixels==pen,family,shapes,palette,tables,sample_styles)
        if parsed is family or parsed==family:
            continue
        remove={id(r) for r in family if not any(r is q for q in parsed)}
        fresh=[q for q in parsed if not any(q is r for r in family)]
        if any(r["x"]<q["x"]+q["width"] and q["x"]<r["x"]+r["width"]
               and r["y"]<q["y"]+q["height"] and q["y"]<r["y"]+r["height"]
               for q in fresh for r in result if id(r) not in remove):
            continue
        result=[r for r in result if id(r) not in remove]+fresh
    return result


def cardinal_outline(ink):
    """Return the four-connected visible rim, clipped to the source canvas."""
    rim = np.zeros_like(ink)
    rim[1:] |= ink[:-1]
    rim[:-1] |= ink[1:]
    rim[:, 1:] |= ink[:, :-1]
    rim[:, :-1] |= ink[:, 1:]
    return rim & ~ink


def _outlined_ten_row(pixels, palette, tables, sample_styles, ink, outline, bg, edge, decoded, box, bounds, align):
    left, top, right, bottom = box
    letters = [(ch, dx+1 if i else 0, advance+(i == 0)) for i, (ch, dx, advance) in enumerate(decoded)]
    row = _region(pixels, palette, tables, sample_styles, left, top, right-left, bottom-top,
                  ink, bg, letters, edge, 10, bounds, align, outline)
    row.pop("shadow_palette", None)
    row["outline"] = True
    return row


def small_outlined_strip(pixels, palette, tables, sample_styles):
    """Read one exact 10 px text line with a closed four-neighbor outline."""
    h, w = pixels.shape
    if not (11 <= h <= 16 and 24 <= w <= 320):
        return
    colors, counts = np.unique(pixels, return_counts=True)
    if len(colors) != 3 or counts.max() * 2 <= pixels.size:
        return
    bg = colors[counts.argmax()]
    for pen, edge in (colors[colors != bg], colors[colors != bg][::-1]):
        if int(palette[pen].sum()) - int(palette[edge].sum()) < 192:
            continue
        ink = pixels == pen
        if ink[[0, -1]].any() or ink[:, [0, -1]].any():
            continue
        outline = cardinal_outline(ink)
        if not np.array_equal(outline, pixels == edge):
            continue
        yy, xx = np.nonzero(ink)
        if len(xx) < 36 or yy.max() - yy.min() != 8:
            continue
        x, end, y = int(xx.min()), int(xx.max())+1, int(yy.min())
        key = tuple(_tight_ten_columns(ink[y:y+10, x:end]))
        decoded = _decode_tight_ten(key, _tight_ten_shapes(), outlined=True)
        if not 4 <= len(decoded) <= 24 or sum(has_japanese_letters(c) for c, _, _ in decoded) < 3:
            continue
        left, right = x-1, end+1
        align = "center" if abs(left-(w-right)) <= 3 else "left"
        bounds = [0 if align == "center" else left, 0, w, h]
        return _outlined_ten_row(pixels, palette, tables, sample_styles, ink[:, left:right],
                                 outline[:, left:right], bg, int(edge), decoded, [left, 0, right, h], bounds, align)
