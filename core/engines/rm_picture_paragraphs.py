"""Group verified RM picture lines into editable fields before writing PictureText."""

import re
from collections import Counter, defaultdict

import numpy as np


def _enum_row(value):
    parts=re.split(r"[・･]",value.strip())
    return len(parts)>=2 and all(re.fullmatch(r"[ァ-ヺ一-鿿A-Za-z0-9の々ー]{2,}",term) for term in parts)


def _separated_gradient_prose(a, matches):
    """Use actual whitespace between text blocks on a row-gradient panel."""
    rows = {}
    for i, (r, raster, t, b, margin, place, bounds, uncertain) in enumerate(matches):
        if t not in rows:
            rows[t] = []
        rows[t].append(i)
    for y, row in sorted(rows.items()):
        if y-16 in rows or len(row)!=1:
            continue
        group=[]
        yy=y
        while yy in rows and len(rows[yy])==1:
            group.append(rows[yy][0]); yy+=16
        if yy in rows or not 3<=len(group)<=8:
            continue
        source=[matches[i] for i in group]
        r0=source[0][0]
        x=r0[0]
        if not x or y<7 or yy+2>len(a) or r0[7] is None:
            continue
        right={q[5]["bounds"][2] for q in source if q[5] and q[5]["align"]=="left"}
        if len(right)!=1:
            continue
        right=next(iter(right))
        if not 0<x<right-12<a.shape[1]-12:
            continue
        span=a[y-7:y,x-1:right]
        tail=a[yy:yy+2,x-1:right]
        if not np.all(span==span[:,[-1]]) or not np.all(tail==tail[:,[-1]]):
            continue
        # The gap must be on one actual panel, not a preceding flat banner.
        if len({int(value) for q in source for value in q[0][6][:,0]})<5:
            continue
        values=[]
        for q in source:
            r,raster,t,b,margin,p,limits,tight=q
            if (not p or tight or p["align"]!="left" or p["bounds"][2]!=right
                    or r[0]!=x or t!=r[1] or b!=t+16 or margin or r[6].shape!=(16,1)
                    or r[7]!=r0[7] or r[2]>right):
                break
            text="".join(c for c,_,_ in r[4][0]).strip()
            if (len(text)<10 or not re.search("[ぁ-ゖ]",text)
                    or re.search(r"[【】\[\]<>：:→←※]|^[・●○◆★]",text)):
                break
            values.append(text)
        if len(values)!=len(group) or not any(s.endswith("、") for s in values[:-1]):
            continue
        if not values[-1].endswith(("。","！","？","!","?","」")):
            continue
        if any(i not in group and a0[2]<yy and a0[3]>y for i,a0 in enumerate(matches)):
            continue
        yield group,y


def _repair_line_edges(a, matches, bearings):
    for i,(r,raster,t,b,margin,place,bounds,tight) in enumerate(matches):
        x,top,right,_,(line,),ink,background,shadow,kind=r
        if (not tight or kind!="anchored" or not place or len(line)<6
                or line[0][0]!="|" or not 1<=line[0][2]<=4
                or not 2<=x or not 2<=t<b<=len(a)-2
                or background.shape[1] not in (1,right-x)):
            continue
        step=line[0][2]
        if line[1][1]!=step or not any(abs(m[0][0]-(x+step))<=1
                                        and abs(m[2]-t)<=40 and not m[7] for m in matches):
            continue
        rail=a[t-2:b+2,x-2:x+step]
        vertical=rail[:,3] if step>=2 else ()
        outer_rail = (2<=x<=8 and step>=2 and background.shape[1]==right-x
                      and np.all(rail[:,:3]==rail[:,[0]])
                      and np.all(vertical==vertical[0]) and np.unique(rail[:,0]).size>=2
                      and not np.any(rail[:,0]==vertical[0]))
        # An inset illustration can have a one-column spur at its edge.
        # It extends into the top margin and is connected sideways to
        # the illustration there, where this text line has no ink.
        portrait_edge = (step==1 and x>=12 and t<=3 and x<a.shape[1]-2
                         and np.all(a[:t+2,x-3:x+1]==a[t,x])
                         and np.all(a[:t+2,x+1:x+3]==r[6][8,0])
                         and a[t,x]!=r[6][8,0])
        if not (outer_rail or portrait_edge):
            continue
        # The apparent pipe adjoins the outer bevel for longer than one
        # glyph, so exclude its columns from both text and erase bounds.
        trimmed=(x+step,top,right,1,[[(ch,start-step,adv) for ch,start,adv in line[1:]]],
                 ink[:,step:],background if background.shape[1]==1 else background[:,step:],shadow,kind)
        left=max(x+step,bounds[0])
        limits=[left,*bounds[1:]]
        where={**place,"bounds":[max(x+step,place["bounds"][0]),*place["bounds"][1:]]}
        matches[i]=(trimmed,raster,t,b,margin,where,limits,tight)
    fixed_leads=[]
    if bearings is not None:
        if 5 <= len(matches) <= 24:
            fixed_leads = _restore_heading_leads(a, matches, bearings)
        _restore_prose_leads(a, matches, bearings)
        if 8 <= len(matches) <= 30:
            _restore_bullet_leads(a, matches, bearings)
    return fixed_leads


def _restore_heading_leads(a, matches, bearings):
    fixed_leads = []
    # If a heading is followed by one continuous body block, later
    # rows prove its left margin. Recover missing leading cells only
    # from a unique, fully covered run of actual stock glyph pixels.
    for i,(r,raster,t,b,margin,place,limits,tight) in enumerate(matches):
        left,top,right,_,(line,),ink,base,shade,font=r
        y=top-margin
        if (font!="anchored" or not tight or shade is None or t!=y
                or not 16<=y<=len(a)-64 or len(line)<7 or not place
                or place["align"]!="left"):
            continue
        nxt=[[q for q in matches if q[0][1]-q[4]==y+16*j and q[5]
              and q[5]["align"]=="left" and not q[7]
              and q[0][2]-q[0][0]>=100] for j in (1,2,3)]
        if any(len(v)!=1 for v in nxt):
            continue
        trio=[q[0] for q in nxt]
        x=trio[0][0][0]
        bg=base[8,0]
        if (any(q[0][0]!=x or q[0][6][8,0]!=bg for q in trio)
                or not 20<=left-x<=84
                or not "".join(c for c,_,_ in trio[-1][0][4][0]).endswith(("。","！","？"))
                or not any(q[0][1]-q[4]==y-16 and abs(q[0][0]-x)<=2 and
                           "".join(c for c,_,_ in q[0][4][0]).startswith(("【","[","［"))
                           for q in matches)
                or any(k!=i and q[0][0]<left and x<q[0][2] and q[2]<y+16 and t<q[3]
                       for k,q in enumerate(matches))):
            continue
        colors=np.unique(raster[top:top+16,left:right][ink])
        if len(colors)!=1:
            continue
        fg=colors[0]
        whole=a[y:y+16,x:right]
        prefix=whole[:,:left-x]
        mask=prefix==fg
        widths=[n for _,_,n in line if 9<=n<=14]
        found=[]
        for width in sorted(set(widths)):
            if (left-x)%width or not 2<=(left-x)//width<=7:
                continue
            chars=[]
            for offset in range(0,left-x,width):
                cell=mask[:,offset:offset+width]
                cols=np.flatnonzero(cell.any(0))
                if not len(cols) or np.count_nonzero(cell)<10:
                    break
                key=np.packbits(cell[:,cols[0]:cols[-1]+1].T).tobytes()
                opts={c for c,dx,n in bearings.bridge_strokes.get(key,())
                      if abs(dx-cols[0])<=1 and abs(n-width)<=1}
                if len(opts)!=1:
                    break
                ch=next(iter(opts))
                if not ("ぁ"<=ch<="ヺ" or "一"<=ch<="鿿"):
                    break
                chars.append((ch,offset,width))
            if len(chars)*width==left-x:
                found.append(chars)
        if len(found)!=1:
            continue
        planned=np.concatenate((mask,ink),axis=1)
        cast=np.zeros_like(planned)
        cast[1:,1:]=planned[:-1,:-1]
        # Every visible foreground pixel must be recognised. Existing
        # suffix colour is permitted only on its already owned mask.
        exposed=~planned
        unclaimed=np.argwhere(exposed&~((whole==bg)|((whole==shade)&cast)))
        # A recovered boundary may abut pixels already protected by
        # the original suffix matcher. Preserve only those pixels.
        pending=[]
        if len(unclaimed):
            if not (len(unclaimed)<=2 and base.shape==(16,right-left)
                    and all(dx==left-x and whole[dy,dx]==shade and base[dy,0]==shade
                            for dy,dx in unclaimed)):
                continue
            pending=[(y+int(dy),x+int(dx)) for dy,dx in unclaimed]
        if not np.all(whole[planned]==fg):
            continue
        bounds=[x,t,right,y+16]
        chars=[*found[0],*((c,n+left-x,v) for c,n,v in line)]
        patch_bg=np.full((16,right-x if pending else 1),bg,dtype=a.dtype)
        for yy,xx in pending:
            patch_bg[yy-y,xx-x]=a[yy,xx]
        joined=(x,y,right,1,[chars],planned,patch_bg,shade,font)
        fixed_leads.append(([i,*[next(k for k,m in enumerate(matches) if m is q[0]) for q in nxt]],y))
        matches[i]=(joined,a,t,y+16,0,{**place,"bounds":bounds,
                                       "_verified_control_pixels":pending},bounds,tight)
    return fixed_leads


def _restore_prose_leads(a, matches, bearings):
    # Recover one exact glyph at the anchored line's clipped left
    # edge only when both adjacent prose lines prove the same margin.
    for i,(r,raster,t,b,margin,place,limits,tight) in enumerate(matches):
        left,top,right,_,(line,),ink,base,shade,font=r
        y=top-margin
        if (font!="anchored" or not tight or shade is None or y<16
                or y+32>len(a) or len(line)<8 or not 8<=left<=a.shape[1]//3
                or not place or place["align"]!="left"):
            continue
        def peers(at):
            return [q for q in matches if q[0][1]-q[4]==at and q[5]
                    and q[5]["align"]=="left" and not q[7]
                    and q[0][2]-q[0][0]>=80
                    and re.search("[ぁ-ゖ]", "".join(c for c,_,_ in q[0][4][0]))]
        prev,after=peers(y-16),peers(y+16)
        if len(prev)!=1 or len(after)!=1:
            continue
        x=prev[0][0][0]
        if (x!=after[0][0][0] or not 8<=left-x<=13 or t!=y
                or prev[0][0][6][8,0]!=base[8,0] or after[0][0][6][8,0]!=base[8,0]
                or any(k!=i and q[2]<b and t<q[3] and q[0][0]<left and x<q[0][2]
                       for k,q in enumerate(matches))):
            continue
        bg=base[8,0]
        colors=np.unique(raster[top:top+16,left:right][ink])
        if len(colors)!=1:
            continue
        fg=colors[0]
        band=a[y:y+16,x:left]
        stroke=band==fg
        cols=np.flatnonzero(stroke.any(0))
        if (not len(cols) or cols[0]>1 or np.count_nonzero(stroke)<14
                or not np.isin(band,(bg,fg,shade)).all()
                or not np.all((band[0]==bg)&(band[-1]==bg))):
            continue
        predict=np.zeros_like(stroke)
        predict[1:,1:]=stroke[:-1,:-1]
        if np.any((band==shade)&~predict):
            continue
        key=np.packbits(stroke[:,cols[0]:cols[-1]+1].T).tobytes()
        chars={c for c,off,adv in bearings.bridge_strokes.get(key,())
               if off==cols[0] and abs(adv-(left-x))<=1}
        if len(chars)!=1:
            continue
        ch=next(iter(chars))
        if not ("ぁ"<=ch<="ヺ" or "一"<=ch<="鿿"):
            continue
        joined=(x,y,right,1,[[(ch,0,left-x)]+[(c,j+left-x,n) for c,j,n in line]],
                np.concatenate((stroke,ink),axis=1),
                np.concatenate((np.full((16,left-x),bg,dtype=base.dtype),
                                np.broadcast_to(base,(16,right-left))),axis=1),shade,font)
        # The earlier clipped rectangle can stop before the
        # glyph shadow. Only extend across its verified cast.
        whole=joined[5]
        cast=np.zeros_like(whole)
        cast[1:,1:]=whole[:-1,:-1]
        source=a[y:y+16,x:right]
        exception=np.argwhere(~whole&~((source==bg)|((source==shade)&cast)))
        underlay=joined[6].copy()
        if (len(exception)>2 or any(dx<left-x or source[dy,dx]!=shade
                or underlay[dy,dx]!=shade for dy,dx in exception)):
            continue
        underlay[(source==shade)&cast]=bg
        joined=(*joined[:6],underlay,*joined[7:])
        end=y+16
        bounds=[x,t,right,end]
        pending=[(y+int(dy),x+int(dx)) for dy,dx in exception]
        matches[i]=(joined,a,t,end,0,{**place,"bounds":bounds,
                          "_verified_control_pixels":pending},bounds,tight)


def _restore_bullet_leads(a, matches, bearings):
    # Repeated bullet/title and description pairs establish a title
    # margin independently of what any one heading happens to say.
    starters=defaultdict(list)
    bullets="★☆●○◆◇"
    for q in matches:
        row=q[0]
        if row[4][0][0][0] in bullets and q[5] and q[5]["align"]=="left":
            starters[row[0]].append(q)
    for i,(r,raster,t,b,margin,place,limits,tight) in enumerate(matches):
        left,top,right,_,(line,),ink,base,shade,font=r
        y=top-margin
        if (font!="anchored" or not tight or shade is None or not place
                or not 2<=len(line)<=9 or not 0<=y<=len(a)-16
                or abs(t-y)>1 or not 16<=right-left<=86):
            continue
        for x,prior in starters.items():
            if not 20<=left-x<=26:
                continue
            ya=sorted(q[0][1]-q[4] for q in prior if 28<=y-(q[0][1]-q[4])<=100)
            if (len(ya)<3 or abs(y-ya[-1]-32)>2
                    or any(abs(end-start-32)>1 for start,end in zip(ya,ya[1:]))):
                continue
            ref=max(prior,key=lambda q:q[0][1]-q[4])
            if ref[0][1]-ref[4]>=y or ref[0][6][8,0]!=base[8,0]:
                continue
            following=[q for q in matches if 14<=q[0][1]-q[4]-y<=17
                       and abs(q[0][0]-x)<=2 and q[0][4][0][0][0] in "・•" and not q is matches[i]]
            if len(following)!=1 or any(k!=i and q[2]<y+16 and t<q[3]
                and q[0][0]<left and x<q[0][2] for k,q in enumerate(matches)):
                continue
            inks=np.unique(raster[top:top+16,left:right][ink])
            if len(inks)!=1:
                continue
            fg,bg=inks[0],base[8,0]
            span=left-x
            width=ref[0][4][0][0][2]
            if not 9<=width<=14 or abs(span-2*width)>2:
                continue
            raw=a[y:y+16,x:right]
            glyphs=raw[:,:span]==fg
            prefix=[]
            for o,e in ((0,width),(width,span)):
                tile=glyphs[:,o:e]
                cols=np.flatnonzero(tile.any(0))
                if len(cols)<5:
                    break
                key=np.packbits(tile[:,cols[0]:cols[-1]+1].T).tobytes()
                opts={c for c,dx,n in bearings.bridge_strokes.get(key,())
                      if abs(dx-cols[0])<=1 and abs(n-(e-o))<=2}
                if len(opts)!=1:
                    break
                prefix.append((next(iter(opts)),o,e-o))
            if (len(prefix)!=2 or prefix[0][0] not in bullets
                    or not ("一"<=prefix[1][0]<="鿿" or "ぁ"<=prefix[1][0]<="ヺ")):
                continue
            mask=np.concatenate((glyphs,ink),axis=1)
            cast=np.zeros_like(mask)
            cast[1:,1:]=mask[:-1,:-1]
            extra=np.argwhere(~mask&~((raw==bg)|((raw==shade)&cast)))
            if np.any(raw[mask]!=fg):
                continue
            # Do not take ownership of unsupported pixels between
            # independently decoded cells. An isolated pair in the
            # shadow tone can remain part of the source background.
            if (len(extra)>2 or any(dx!=width or raw[dy,dx]!=shade
                    for dy,dx in extra)
                    or (len(extra)==2 and abs(int(extra[0][0])-int(extra[1][0]))<3)):
                continue
            lastdraw=np.where((raw!=bg).any(1))[0]
            if not len(lastdraw):
                continue
            end=y+int(lastdraw[-1])+1
            bounds=[x,y,right,end]
            back=np.full((16,right-x if len(extra) else 1),bg,dtype=a.dtype)
            for dy,dx in extra:
                back[dy,dx]=raw[dy,dx]
            safe=[[int(dx),int(dy)] for dy,dx in extra]
            complete=(x,y,right,1,[[*prefix,*[(c,k+span,v) for c,k,v in line]]],
                      mask,back,shade,font)
            matches[i]=(complete,a,y,end,0,{**place,"bounds":bounds,"_protected_tail":safe},bounds,tight)
            break


def sentence_stop(value):
    return value.rstrip().endswith(("。", "！", "？", "!", "?", "）", ")"))


def quantity_list(value):
    parts = re.split(r"[\u3001\uff64\uff0c]", value.strip().rstrip("\u3001\uff64\uff0c"))
    return bool(parts) and all(re.fullmatch(r"[^\d:=+\u00d7\uff1a\uff1d]{2,}\u00d7[0-9\uff10-\uff19]+", p.strip()) for p in parts)


_NUMERIC = r"(?:\d.*[+\u00d7%\uff05\uff0d-]|[+\u00d7%\uff05\uff0d-].*\d)"
_STAT = r"(?:[：:][+-]?|[+-])[0-9０-９]+"
_SECTION_MARKS = ("★", "☆", "●", "○", "◆")


class ParagraphGroups:
    """Keep physical line ownership separate from layout proposals.

    A proposal must explain its whole rectangle. Each source line can be
    committed at most once, including fragments consumed by repaired rows.
    """

    def __init__(self, a, matches, bearings, assemble):
        self.a = a
        self.matches = list(matches)
        self.bearings = bearings
        self.assemble = assemble
        self.consumed = set()
        self.paragraphs = []

    def accept(self, ids, *paragraphs):
        if any(p is None for p in paragraphs) or not self.consumed.isdisjoint(ids):
            return False
        self.consumed.update(ids)
        self.paragraphs.extend(paragraphs)
        return True

    def join(self, ids, y, pitch, *, rows=None, source_ids=None, **layout):
        sources = ids if source_ids is None else source_ids
        paragraph = self.assemble(
            self.a, self.matches if rows is None else rows, ids, y, pitch,
            self.bearings, **layout
        )
        return self.accept(sources, paragraph)

    def collect(self, decode_line):
        leads = _repair_line_edges(self.a, self.matches, self.bearings)
        self.labels = ["".join(ch for ch, _, _ in m[0][4][0]).strip() for m in self.matches]
        self._index_columns()
        for group, y in _separated_gradient_prose(self.a, self.matches):
            self.accept(group, self.assemble(self.a, self.matches, group, y, 16))
        if self.bearings is not None:
            self._split_decimals(decode_line)
            self._clipped_values(decode_line)
            self._backed_values(decode_line)
        self._prose_blocks(leads)
        self._framed_fields()
        self._framed_text()
        self._stat_rows()
        self._index_baselines()
        self._bracketed_values()
        self._section_body()
        self._list_intro()
        self._keyed_values()
        self._marked_notes()
        self._numbered_sections()
        self._heading_wraps()
        self._inline_notes()
        self._bracketed_notes()
        self._item_suffixes()
        self._framed_bodies()
        self._catalogue_rows()
        self._wrapped_text()
        self._centered_fields()
        self._centered_cards()

    def _index_columns(self):
        a, matches = self.a, self.matches
        rows = {}
        origins = sorted({m[0][0] for m in matches})
        row_text = self.labels
        baselines = sorted(m[0][1]-m[4] for m in matches)
        # Script choice alone is weak evidence: a Katakana/kanji row is a
        # plausible wrap in a proven single prose column, not in a menu.
        prose_column = (4 <= len(matches) <= 16 and len(origins) <= 3
                        and max(origins)-min(origins) <= 2 and min(origins) <= 4
                        and a.shape[1] <= a.shape[0]*3//2
                        and all(13 <= q-p <= 17 for p,q in zip(baselines,baselines[1:]))
                        and sum(bool(re.search("[ぁ-ゖ]", line)) for line in row_text)*4 >= len(matches)*3
                        and sum(bool(re.search(r"[。！？]",line)) for line in row_text) >= 2
                        and all(not re.search(r"[:：=＝]|^[・※★【]",line) for line in row_text))
        for i, (region, _, _, _, margin, placement, _, _) in enumerate(matches):
            x, top, _, _, (line,), _, base, _, font = region
            value = "".join(ch for ch, _, _ in line)
            plain = value.strip()
            narrow = x <= 2 and a.shape[1] <= 160
            mention = (x <= 4 and a.shape[1] <= 170
                       and re.match(r"^【[^【】]{2,16}】(?=(?:は|が|を|に|で|との|という)[^、。].{3,})",plain))
            short_end = narrow and re.fullmatch(r"[ぁ-ゖァ-ヺー々一-鿿]{2,11}。", plain)
            note = narrow and plain.startswith("※") and re.search(r"(?:すると|すと|したとき|の場合|のとき|なら)$", plain)
            if (placement and placement["align"] == "left" and font != 4
                    and not re.match(r"[^=＝：:]{2,20}[=＝]", value)
                    and (len(plain) >= 4 or short_end)
                    and (re.search("[ぁ-ゖ]", value) or short_end or prose_column
                         or re.fullmatch(r"[ァ-ヺー]{2,}[。！？]", plain))
                    and not re.search(r"[→←↑↓◆★※【】［］\[\]]", plain[mention.end():] if mention else plain[1:] if note else plain)):
                origin = next(v for v in origins if x-2 <= v <= x)
                rows[origin, top - margin] = i, value
        every_row = {}
        for m in matches:
            rr = m[0]
            if m[5] and m[5]["align"] == "left":
                every_row[rr[0], rr[1] - m[4]] = "".join(ch for ch, _, _ in rr[4][0])
        short_list = set()
        for x, y in every_row:
            for pitch in (12, 13, 14, 15, 16):
                if (x, y-pitch) in every_row or (x, y+3*pitch) not in every_row:
                    continue
                seq = []
                pos = y
                while (x, pos) in every_row:
                    seq.append((x, pos))
                    pos += pitch
                if len(seq) >= 4 and all(
                    len(every_row[key].strip()) <= 12
                    and not re.search(r"[、。！？：:!.?｡]", every_row[key])
                    for key in seq
                ):
                    short_list.update((xx, yy, pitch) for xx, yy in seq)
        # Tracked labels can shift a pixel between physical rows, unlike the
        # perfectly even baseline assumed by the first list check.
        stacks = defaultdict(list)
        for (x,y),label in sorted(every_row.items()):
            if x*5 >= a.shape[1]*3 and len(label.strip())<=12 and not re.search(r"[、。！？：:!.?｡]",label):
                stack = stacks[x]
                if stack and not 15<=y-stack[-1]<=17:
                    stack.clear()
                stack.append(y)
                if len(stack)>=5:
                    short_list.update((x,yy,pitch) for yy in (stack if len(stack)==5 else (y,))
                                      for pitch in (12,13,14,15,16))
            else:
                stacks[x].clear()
        # Menus can contain blank separator rows or slight bearing shifts.
        # Infer a repeated grid from the entire column rather than from
        # uninterrupted runs of labels.
        grid = defaultdict(dict)
        proven_menu = set()
        row_edges = {}
        for q in matches:
            at = (q[0][0], q[0][1]-q[4])
            row_edges[at] = max(q[0][2], row_edges.get(at, 0))
        for (xx, yy), label in every_row.items():
            column = next(v for v in origins if xx - 2 <= v <= xx)
            grid[column][yy] = label.strip(), row_edges[xx,yy]
        short_label = lambda v: len(v)<=12 and not re.search(r"[、。！？：:!.?｡]",v)
        for column, entries in grid.items():
            if len(entries)<4:
                continue
            ticks = set(entries)
            short = {yy for yy, (value, _) in entries.items() if short_label(value)}
            if len(short)*5<len(ticks)*4:
                continue
            stepped = max(sum(yy%16==phase for yy in short) for phase in range(16))
            menu_column = (len(entries)>=12 and a.shape[0]>=a.shape[1]*3 and stepped*5>=len(short)*4)
            menu_table = sum(
                len(ticks.intersection(values))>=4 and abs(peer-column)>=45
                for peer,values in grid.items() if peer!=column
            )>=2
            # A short CJK line may still fill the usable column and wrap.
            # Only the narrow rows of a mixed tall one-column sheet are list evidence.
            if menu_column or menu_table:
                protected = short.copy()
                if menu_column and not menu_table:
                    # A mixed one-column sheet can interleave a paragraph with
                    # its short labels. A run filling the available width and
                    # ending in sentence punctuation is not a run of labels.
                    for yy in short:
                        span = [yy+16*j for j in range(3)]
                        if (span[1] in entries and span[2] in entries
                                and all((entries[z][1]-column)*5 >= (a.shape[1]-column)*4 for z in span)
                                and all(re.search("[ぁ-ゖ]", entries[z][0]) for z in span)
                                and re.search(r"[。！？]$",entries[span[-1]][0])
                                and all(not re.search(r"[。！？:：]",entries[z][0]) for z in span[:-1])):
                            protected.difference_update(span)
                proven_menu.update((column,yy,pp) for yy in protected for pp in (12,13,14,15,16))
        short_list.update(proven_menu)
        self.origins, self.rows = origins, rows
        self.short_list, self.proven_menu = short_list, proven_menu
        self.prose_column = prose_column


    def _split_decimals(self, decode_line):
        a, matches, bearings = self.a, self.matches, self.bearings
        consumed = self.consumed
        # A split decimal in a framed description establishes the physical
        # baseline, while the preceding row establishes its left canvas.
        # Reconstruct the complete row from ink, and require every already
        # recognised piece to agree in its original order.
        if 4<=len(matches)<=18:
            for j,(r,raster,t,b,margin,place,limits,tight) in enumerate(matches):
                rx,rtop,edge,_,(line,),ink,bg_map,shade,font=r
                y=rtop-margin
                word="".join(c for c,_,_ in line)
                if (j in consumed or not tight or shade is None or not 12<=b-t<=16
                        or not re.fullmatch(r"[.．][0-9０-９]{1,2}",word)
                        or not (0<t-y<=2 and 0<=y<=len(a)-16 and b<=y+16)):
                    continue
                bg=bg_map[8,0]
                prior=[i for i,q in enumerate(matches) if i not in consumed and
                       12<=y-(q[0][1]-q[4])<=15 and q[2]<t<=q[3]
                       and 30<=rx-q[0][0]<=100 and q[0][2]>=rx+40
                       and q[0][6][8,0]==bg and q[0][7]==shade
                       and len(re.findall(r"[+−-]\d+", "".join(c for c,_,_ in q[0][4][0])))>=2]
                if len(prior)!=1:
                    continue
                i=prior[0]
                x=matches[i][0][0]
                if not any(q[0][2]+4<=x and q[2]<t<q[3]<=b for q in matches):
                    continue
                qtail=[k for k,q in enumerate(matches) if k not in consumed and k not in (i,j)
                       and 0<=q[0][0]-edge<=2 and q[2]==t and q[3]==b
                       and q[0][6][8,0]==bg and q[0][7]==shade and len(q[0][4][0])>=6]
                if len(qtail)!=1:
                    continue
                k=qtail[0]
                q=matches[k]
                stop=q[0][2]
                known="".join(c for c,_,_ in q[0][4][0])
                material_y=[u[2] for idx,u in enumerate(matches) if idx not in (i,j,k)
                            and abs(u[0][0]-x)<=2 and b+2<=u[2]<=b+12]
                if not material_y or any(p not in (i,j,k) and other[0][0]<stop and x<other[0][2]
                                          and other[2]<b and t<other[3] for p,other in enumerate(matches)):
                    continue
                color=np.unique(raster[rtop:rtop+16,rx:edge][ink])
                if len(color)!=1:
                    continue
                fg=color[0]
                raw=a[y:y+16,x:stop]
                # A separately recognised fragment can touch the horizontal
                # border. Its scope ends before the first full-width rail.
                clipped=next((cut for cut in range(max(t+11,b-3),b)
                              if np.count_nonzero(a[cut,x:stop]!=bg)*5>=(stop-x)*4),b)
                mask=raw==fg
                mask[:t-y]=mask[clipped-y:]=False
                result=decode_line(mask,bearings.bridge_strokes,compact=True)
                if not result:
                    continue
                origin,decoded=result
                value="".join(c for c,_,_ in decoded)
                if (origin!=0 or not value.endswith(word+known)
                        or not re.search(r"[0-9]{1,2}[~～−–-][0-9]{1,2}.{1,7}[×xXх][0-9]+",value)):
                    continue
                cast=np.zeros_like(mask)
                cast[1:,1:]=mask[:-1,:-1]
                real=raw[t-y:clipped-y]
                u=np.argwhere(~((real==bg)|mask[t-y:clipped-y]|((real==shade)&cast[t-y:clipped-y])))
                pbase=q[0][6]
                if len(u):
                    if (len(u)>10 or len({int(dx) for _,dx in u})!=1
                            or any(pbase.shape[1]<=x+dx-q[0][0] or x+dx<q[0][0]
                                   or real[dy,dx]!=shade or pbase[t+dy-y,x+dx-q[0][0]]!=shade
                                   for dy,dx in u)):
                        continue
                background=np.full(raw.shape,bg,dtype=a.dtype)
                for dy,dx in u:
                    background[t+dy-y,dx]=shade
                fixed=(x,y,stop,1,[decoded],mask,background,shade,"tracked")
                bounds=[x,t,stop,clipped]
                trial=matches.copy()
                proof=[(t+int(dy),x+int(dx)) for dy,dx in u]
                trial[j]=(fixed,a,t,clipped,0,{"align":"left","bounds":bounds,
                                     "_verified_control_pixels":proof},bounds,tight)
                trial[k]=(q[0],q[1],b,b,*q[4:])
                py=matches[i][0][1]-matches[i][4]
                self.join([i, j], py, y - py, protect_tail=True, rows=trial, source_ids=(i, j, k))

    def _clipped_values(self, decode_line):
        a, matches, bearings = self.a, self.matches, self.bearings
        consumed = self.consumed
        # If a framed description has a verified clipped value, test a
        # short exact suffix before splitting the two rows into translation
        # items. The source masks, not a dictionary, determine the suffix.
        if 4<=len(matches)<=16:
            for j,(r,raster,t,b,margin,place,limits,tight) in enumerate(matches):
                x,top,edge,_,(line,),ink,bg_map,shade,font=r
                y=top-margin
                if (j in consumed or not tight or font!="tracked" or shade is None
                        or bg_map.shape!=(16,1) or not 0<t-y<=2 or not 12<=b-y<=15
                        or len(line)<10 or line[-1][0] not in "0123456789"
                        or not 20<=x<edge<a.shape[1]-19 or y<12 or y+16>len(a)):
                    continue
                bg=bg_map[8,0]
                prior=[i for i,q in enumerate(matches)
                       if i not in consumed and q[0][0]==x and 12<=y-(q[0][1]-q[4])<=15
                       and q[0][6][8,0]==bg and q[0][7]==shade
                       and q[3]<=t and edge<=q[0][2]<=edge+60
                       and len(re.findall(r"[+−-]\d+", "".join(c for c,_,_ in q[0][4][0])))>=2]
                if len(prior)!=1 or not any(q[0][2]+4<=x and q[2]<y<q[3]
                        and q[2]>=matches[prior[0]][2] and q[3]<b for q in matches):
                    continue
                i=prior[0]
                stop=min(a.shape[1],matches[i][0][2]+10,edge+54)
                frame=a[b:min(len(a),b+3),x:stop]
                if not frame.size or not any(np.count_nonzero(row!=bg)*5>=len(row)*4 for row in frame):
                    continue
                if any(k not in (i,j) and z[0][0]<stop and edge<z[0][2] and z[2]<b and t<z[3]
                       for k,z in enumerate(matches)):
                    continue
                colors=np.unique(raster[top:top+16,x:edge][ink])
                if len(colors)!=1:
                    continue
                fg=colors[0]
                band=a[y:y+16,edge:stop]
                new=band==fg
                new[:t-y]=new[b-y:]=False
                tail=np.flatnonzero(new.any(0))
                if not len(tail) or tail[0]>3 or not 19<=tail[-1]+1<=53:
                    continue
                end=int(tail[-1])+1
                mask=new[:,:end]
                decoded=decode_line(mask,bearings.bridge_strokes,compact=True)
                if not decoded:
                    continue
                offset,parts=decoded
                if not re.fullmatch(r"[0-9]{1,2}[%％][ぁ-ゖァ-ヺ一-鿿]{2,5}",
                                    "".join(c for c,_,_ in parts)):
                    continue
                # Verify local glyph uniqueness as well as the proposed order.
                def exact(char,k,n):
                    tile=mask[:,offset+k:offset+k+n]
                    cols=np.flatnonzero(tile.any(0))
                    if not len(cols):
                        return False
                    key=np.packbits(tile[:,cols[0]:cols[-1]+1].T).tobytes()
                    return {c for c,_,_ in bearings.bridge_strokes.get(key,())}=={char}
                if not all(exact(c,k,n) for c,k,n in parts):
                    continue
                # This final pixel column may contain the exact last cast.
                end=min(band.shape[1],end+1)
                whole=new[:,:end]
                cast=np.zeros_like(whole)
                cast[1:,1:]=whole[:-1,:-1]
                test=band[t-y:b-y,:end]
                if np.any(~((test==bg)|whole[t-y:b-y]|((test==shade)&cast[t-y:b-y]))):
                    continue
                wide=edge+end
                fixed=(x,y,wide,1,[[*line,*[(c,edge-x+offset+k,n) for c,k,n in parts]]],
                       np.concatenate((ink,whole),axis=1),bg_map,shade,"tracked")
                bounds=[x,t,wide,b]
                trial=matches.copy()
                trial[j]=(fixed,a,t,b,0,{**place,"bounds":bounds},bounds,tight)
                sy=matches[i][0][1]-matches[i][4]
                self.join([i, j], sy, y - sy, protect_tail=True, rows=trial)

    def _backed_values(self, decode_line):
        a, matches, bearings = self.a, self.matches, self.bearings
        consumed = self.consumed
        # A bevel can divide a wrapped quantity list after its comma.
        # Re-read the unfinished fragment within the observed last baseline.
        for i,first in enumerate(matches):
            upper,_,ut,ub,um,up,_,_ = first
            top=upper[1]-um
            text1="".join(c for c,_,_ in upper[4][0])
            if (i in consumed or not up or up["align"]!="left"
                    or len(re.findall(r"×[0-9]+[、､，,]",text1))<2
                    or not text1.endswith(("、","､","，",","))):
                continue
            for j,second in enumerate(matches):
                r,original,t,b,margin,place,limits,tight=second
                x,r0,edge=r[:3]
                sy=r0-margin
                source=r[4][0]
                value="".join(c for c,_,_ in source)
                if (j in consumed or not place or place["align"]!="left"
                        or x!=upper[0] or not 12<=sy-top<=14
                        or not sy<=t<b<=sy+15 or b+1>=len(a)
                        or t<ub-1 or not re.search(r"×[0-9]+[、､，,][：:;；.]$",value)
                        or source[-1][2]>4 or edge-x<48):
                    continue
                if not any(q[0][2]+4<x and ut<q[2]<t<q[3]<b for q in matches):
                    continue
                split=x+source[-2][1]
                stop=min(a.shape[1],split+92,upper[2]+8)
                if not 25<=stop-split<=92:
                    continue
                bg,shade=r[6][8,0],r[7]
                color=np.unique(original[r0:r0+16,x:edge][r[5]])
                rail=a[b:b+2,split:stop]
                if (len(color)!=1 or shade in (None,bg,color[0])
                        or not np.all(rail[1]==rail[1,0]) or rail[1,0] in (bg,shade,color[0])
                        or np.count_nonzero(~np.isin(rail[0],(bg,shade,color[0])))*5<rail.shape[1]*3):
                    continue
                if any(k not in (i,j) and t<q[3] and q[2]<b and q[0][0]<stop and split<q[0][2]
                       for k,q in enumerate(matches)):
                    continue
                tile=a[sy:sy+16,split:stop]
                ink=(tile==color[0])
                ink[:t-sy]=ink[b-sy:]=False
                cols=np.flatnonzero(ink.any(0))
                if not len(cols) or cols[0]>2 or not 30<=cols[-1]+1<=84:
                    continue
                width=min(int(cols[-1])+3,tile.shape[1])
                ink=ink[:,:width]
                decoded=decode_line(ink,bearings.bridge_strokes,compact=True)
                if not decoded:
                    continue
                inner,line=decoded
                label="".join(c for c,_,_ in line)
                if not re.fullmatch(r"[、､，,][ぁ-ヺ一-鿿ー]{2,8}×[0-9]{1,3}",label):
                    continue
                cast=np.zeros_like(ink)
                for dy,dx in ((0,1),(1,0),(1,1),(1,2)):
                    cast[dy:,dx:] |= ink[:16-dy,:width-dx]
                keep=tile[t-sy:b-sy,:width]
                if np.any(~((keep==bg)|ink[t-sy:b-sy]|((keep==shade)&cast[t-sy:b-sy]))):
                    continue
                base=np.broadcast_to(r[6],r[5].shape)[:,:split-x]
                physical=r[5][:,:split-x].copy()
                physical[:t-sy]=physical[b-sy:]=False
                right=split+width
                full=np.concatenate((physical,ink),axis=1)
                bounds=[x,t,right,b]
                fixed=(x,sy,right,1,[[*source[:-2],*[(c,split-x+inner+k,n) for c,k,n in line]]],
                       full,np.concatenate((base,np.full((16,width),bg,dtype=a.dtype)),axis=1),
                       shade,"anchored")
                trial=matches.copy()
                trial[j]=(fixed,a,t,b,0,{**place,"bounds":bounds},bounds,tight)
                if self.join([i, j], top, sy - top, protect_tail=True, verified_source_bg=True, rows=trial):
                    break
    def _prose_blocks(self, fixed_leads):
        a, matches, consumed, prose_column, rows, short_list, origins = self.a, self.matches, self.consumed, self.prose_column, self.rows, self.short_list, self.origins
        for group,y in fixed_leads:
            if any(i in consumed for i in group):
                continue
            self.join(group, y, 16)
        # Only a visually proven prose column may use uneven source baselines.
        # Record the actual positions; translations use the regular grid.
        if prose_column and len(origins)==1 and len(rows)==len(matches):
            ordered = sorted(rows.items(), key=lambda item: item[0][1])
            run, chunks = [], []
            for (_, y), (i, text) in ordered:
                run.append((i,y))
                v=matches[i][0]
                if text.rstrip().endswith(("\u3002","\uff01","\uff1f")) and (v[2]-v[0])*5 < a.shape[1]*4:
                    chunks.append(run)
                    run=[]
            if run:
                chunks.append(run)
            for run in chunks:
                if len(run)<3 or all(py-run[0][1]==n*16 for n,(_,py) in enumerate(run)):
                    continue
                ids=[i for i,_ in run]
                self.join(ids, run[0][1], 16, uneven_rows=True)
        # Repeated symbols immediately to the left make a vertical menu even
        # when the symbol itself is not recognised as a text glyph.
        marker_rows = defaultdict(list)
        for (x,y),(i,value) in rows.items():
            if x<12 or y<0 or y+16>len(a) or len(value.strip())>12:
                continue
            side = a[y:y+16,x-12:x]
            active = side != side[:,-1:]
            if int(active.sum())<10 or not np.any(active.any(1)) or active.all(1).any():
                continue
            marker_rows[(x,side.tobytes())].append(y)
        for (x,_),ys in marker_rows.items():
            yy=set(ys)
            for y in yy:
                if (y+16 in yy or y-16 in yy) and len(yy)>=3:
                    short_list.add((x,y,16))
        # A tall, narrow article with visible blank lines can contain several
        # sentences per paragraph. The blank lines, not sentence stops, split it.
        if a.shape[1] <= 180 and a.shape[0] >= 4*a.shape[1] and len(matches) >= 12:
            ordered = sorted(range(len(matches)), key=lambda i: matches[i][0][1]-matches[i][4])
            blocks = []
            group = []
            for i in ordered:
                r, _, t, b, margin, place, limits, _ = matches[i]
                v = "".join(c for c, _, _ in r[4][0]).strip()
                y = r[1]-margin
                valid = (r[0] <= max(4,a.shape[1]//18) and place and place["align"] == "left" and len(v) >= 5
                         and re.search("[ぁ-ゖァ-ヺ一-鿿]",v) and not v.startswith(("＊","*","※","・","【","★"))
                         and not re.search(r"[：:＝=×%％]",v))
                if group and (not valid or y != group[-1][0]+16):
                    blocks.append(group)
                    group = []
                if valid:
                    group.append((y,i))
            if group:
                blocks.append(group)
            substantive = [p for p in blocks if len(p) >= 3]
            def sentence_end(block):
                tail = matches[block[-1][1]][0][4][0]
                return "".join(ch for ch, _, _ in tail).rstrip().endswith(("。","！","？","!","?"))
            if (len(substantive)>=3 and sum(sentence_end(block) for block in substantive)>=3
                    and sum(map(len,substantive))>=len(matches)*3//5):
                for block in substantive:
                    y=block[0][0]
                    group=[i for _,i in block]
                    self.join(group, y, 16)

    def owns_frame(self, i, j, *, inset_label=False, interior=(), max_span=None):
        a, matches = self.a, self.matches
        r, _, top, _, _, _, _, _ = matches[i]
        rr, _, _, bottom, _, _, _, _ = matches[j]
        x, edge = min(r[0], rr[0]), max(r[2], rr[2])
        bg = r[6][8,0]
        if not 20 <= bottom-top <= (max_span or (52 if interior else 36)) or edge-x < 48:
            return False
        strip = a[top:bottom]
        middle = strip[len(strip)//2]
        for left in range(x-1,max(-1,x-10),-1):
            shade = middle[left]
            if shade == bg or np.count_nonzero(strip[:,left]==shade)*5 < len(strip)*4:
                continue
            span = (edge-x)*2 if inset_label else (edge-x)*5//3
            rightmost = min(a.shape[1],left+span+1)
            for right in range(edge,rightmost):
                if middle[right] != shade or np.count_nonzero(strip[:,right]==shade)*5 < len(strip)*4:
                    continue
                width = right-left+1
                up = a[max(0,top-5):top+1,left:right+1]
                down = a[max(0,bottom-2):bottom+5,left:right+1]
                closed_bottom = np.any(np.count_nonzero(down == shade,axis=1)*4 >= width*3)
                if interior and not closed_bottom:
                    # A connected beveled bottom seam can change shade
                    # across adjacent compartments. It still must leave
                    # the cell background across essentially the full span.
                    closed_bottom = np.any(np.count_nonzero(down != bg,axis=1)*20 >= width*19)
                if (np.any(np.count_nonzero(up == shade,axis=1)*4 >= width*3)
                        and closed_bottom
                        and not any(k not in (i,j,*interior) and left < m[0][2] and m[0][0] < right
                                    and top < m[3] and m[2] < bottom for k,m in enumerate(matches))):
                    return True
        return False


    def _framed_fields(self):
        matches = self.matches
        consumed = self.consumed
        # A nearby header spanning both baselines is independent evidence of
        # the adjacent cell. Accept compact percentage/rating rows only in
        # that cell, not in successive independent rows elsewhere on the page.
        rate = r"[:\uff1a][\u25ce\u25cb\u25b3\u00d7\u25cf]"
        for i, first in enumerate(matches):
            r, _, t, b, margin, placement, _, _ = first
            value = "".join(ch for ch, _, _ in r[4][0])
            condition = (len(value.strip()) >= 12 and re.search("[ぁ-ゖ]", value)
                         and re.search(r"(?:した時|したとき|の場合|する場合|の時|のとき|なら|すると)$",value.rstrip()))
            complete = (len(value.strip())>=10 and value.rstrip().endswith("。")
                        and re.search("[ぁ-ゖ]",value) and not re.search(r"[:：★●◆※]",value))
            # A comma-terminated list can start without numbers when the
            # side label spans both rows and the last row supplies the values.
            list_head = (re.fullmatch(r"(?:[^、､，,：:。！？【】]{2,26}[、､，,]){2,6}", value.strip())
                         and re.search(r"[一-鿿ぁ-ヺｦ-ﾟ]", value))
            if not placement or (not (condition or complete or list_head) and not re.search(_NUMERIC, value)):
                continue
            y = r[1] - margin
            for j, second in enumerate(matches):
                nr, _, nt, nb, nm, np_place, _, _ = second
                pitch = nr[1] - nm - y
                text2 = "".join(ch for ch, _, _ in nr[4][0])
                offset = nr[0] - r[0]
                indented = (0 < offset < max(12, (r[2]-r[0])//3)
                            and nr[2] >= r[2]-(r[2]-r[0])//3
                            and text2.startswith(("\u3001", "\uff64", "\uff0c")))
                if (j in consumed or i in consumed or not 12 <= pitch <= 16
                        or not np_place or (abs(offset) > 2 and not indented) or nt < b - 1):
                    continue
                numeric_second = re.search(_NUMERIC, text2) or re.search(rate, text2)
                clause = (condition and len(text2.strip())>=8 and re.search("[ぁ-ゖ]",text2)
                          and text2.rstrip().endswith("。") and not re.search(r"[：:●★◆※]",text2))
                side_header = any(m[0][2] + 4 < r[0] and t < m[2] < b < m[3] < nb
                                  for m in matches)
                if (list_head and not (condition or complete or re.search(_NUMERIC, value))
                        and not (side_header and numeric_second and abs(offset) <= 2
                                 and np_place["align"] == placement["align"] == "left"
                                 and nr[6][8,0] == r[6][8,0])):
                    continue
                same_cell = (complete and side_header and np_place["align"]==placement["align"]=="left"
                             and len(text2.strip())>=10 and text2.rstrip().endswith("。")
                             and bool(re.search("[ぁ-ゖ]",text2))
                             and not re.search(r"[:：★●◆※]",text2)
                             and min(r[2]-r[0],nr[2]-nr[0])*4>=max(r[2]-r[0],nr[2]-nr[0])*3
                             and self.owns_frame(i,j,inset_label=True))
                if complete and not (condition or re.search(_NUMERIC,value) or same_cell):
                    continue
                if not (same_cell or ((numeric_second or clause) and side_header)):
                    # A visible side label plus a closed content compartment can
                    # own a short continuation with no independent numeric cues.
                    # Do not generalize this to adjacent unframed list labels.
                    contents = (side_header and len(text2.strip())>=3
                                and not re.match(r"[【［★●◆]",text2)
                                and re.search(r"[一-鿿ぁ-ヺ]",text2))
                    if not (contents or numeric_second
                            or (len(text2.strip())>=8 and re.search(r"[+×－=]",text2))):
                        continue
                    # A side label overlapping both baselines independently
                    # identifies this cell. Its short unfinished line need not
                    # visually fill as much of the frame as bare text does.
                    labelled_wrap = contents and bool(re.search(r"[、､，,]$",value.rstrip()))
                    if not self.owns_frame(i,j,inset_label=labelled_wrap):
                        continue
                self.join([i, j], y, pitch, protect_tail=True)
                break

    def _framed_text(self):
        a, matches = self.a, self.matches
        consumed = self.consumed
        # Two aligned rows occupying almost the entire height of one short
        # image can be a sentence. Require an unfinished phrase and both
        # rows to share the frame; never apply this to multi-row tables.
        if len(matches) == 2 and not consumed:
            i, j = sorted(range(2), key=lambda n: matches[n][2])
            r, _, t, b, margin, place, limits, _ = matches[i]
            rr, _, nt, nb, mm, target, ll, _ = matches[j]
            y = r[1] - margin
            pitch = rr[1] - mm - y
            s = "".join(ch for ch, _, _ in r[4][0]).strip()
            v = "".join(ch for ch, _, _ in rr[4][0]).strip()
            opening = dict(zip("(（【[［", ")）】]］"))
            closing = set(opening.values())
            stack = []
            valid = True
            for ch in s:
                if ch in opening:
                    stack.append(opening[ch])
                elif ch in closing and (not stack or stack.pop() != ch):
                    valid = False
                    break
            wrapped_bracket = valid and bool(stack)
            if wrapped_bracket:
                for ch in v:
                    if ch in opening:
                        stack.append(opening[ch])
                    elif ch in closing and (not stack or stack.pop() != ch):
                        wrapped_bracket = False
                        break
                wrapped_bracket &= not stack
            # A closed cell whose first row fills the usable width can carry
            # the final item of a punctuated list onto the next short row.
            comma_wrap = (len(re.findall(r"[、､，]",s)) >= 3 and len(v)*2 <= len(s)+2
                          and 0 <= limits[2]-r[2] <= 18 and self.owns_frame(i,j))
            # Nearly full lines in one short frame may wrap after a verb, too.
            # Require actual prose punctuation in the closing row.
            frame_sentence = (
                min(r[2]-r[0],rr[2]-rr[0])*5 >= a.shape[1]*4
                and not re.search(r"(?:です|ます|ません|でした|ました)$",s)
                and all(re.search("[ぁ-ゖ]",z) for z in (s,v))
                and bool(re.search(r"[。！？](?:[^。！？]+[）)])?$",v))
                and self.owns_frame(i,j)
            )
            if (place and target and place["align"] == target["align"] == "left"
                    and abs(r[0]-rr[0]) <= 2 and 12 <= pitch <= 16 and b <= nt+1
                    and (nb-t)*4 >= a.shape[0]*3
                    and (r[2]-r[0])*2 >= a.shape[1]
                    and len(s) >= 7 and len(v) >= 4
                    and (wrapped_bracket or comma_wrap or frame_sentence or re.search(r"[\u306e\u3092\u306b\u304c\u3067\u3068\u3078\u3001\uff64\uff0c]$", s))
                    and not re.search(r"[\u3002\uff01\uff1f:：]", s)
                    and (wrapped_bracket or not re.match(r"^[\u2605\u203b\u3010:+×]", v))
                    and (wrapped_bracket or not re.search(r"[:：]", v))):
                self.join([i, j], y, pitch, protect_tail=True)

        # A compact three-line text cell remains one field when its own
        # perimeter proves ownership. No neighboring portrait or label is added.
        if len(matches)==3 and not consumed:
            ordered=sorted(range(3),key=lambda n: matches[n][0][1]-matches[n][4])
            group=[matches[i] for i in ordered]
            boxes=[m[0] for m in group]
            y=boxes[0][1]-group[0][4]
            texts=["".join(ch for ch,_,_ in box[4][0]).strip() for box in boxes]
            if (all(m[5] and m[5]["align"]=="left" for m in group)
                    and max(q[0] for q in boxes)-min(q[0] for q in boxes)<=2
                    and all(q[1]-m[4]==y+j*16 for j,(m,q) in enumerate(zip(group,boxes)))
                    and min(q[2]-q[0] for q in boxes)>=110
                    and all(len(t)>=11 and re.search("[ぁ-ゖ]",t) and not re.search(r"[:：=＝【】]",t)
                            and not t.startswith(("・","●","○","※","◆","★","☆")) for t in texts)
                    and texts[-1].endswith(("。","！","？"))
                    and self.owns_frame(ordered[0],ordered[-1],interior=ordered[1:-1])):
                self.join(ordered, y, 16, protect_tail=True)

        # A framed page can contain two separate prose blocks. Use a
        # full blank lead-in and both near-full rows to distinguish a
        # wrapping second block from two neighboring menu items.
        if 3<=len(matches)<=8 and 64<=a.shape[0]<=160 and a.shape[1]>=180:
            seq=sorted(range(len(matches)),key=lambda n:matches[n][0][1]-matches[n][4])
            for j in range(1,len(seq)-1):
                i,k=seq[j:j+2]
                if i in consumed or k in consumed:
                    continue
                aa,m=matches[i],matches[k]
                r,rr=aa[0],m[0]
                x=r[0]
                right=min(aa[6][2],m[6][2])
                y=r[1]-aa[4]
                pitch=rr[1]-m[4]-y
                bg=r[6][8,0]
                start=matches[seq[j-1]][3]
                first,second=["".join(ch for ch,_,_ in z[4][0]).strip() for z in (r,rr)]
                if (15<=pitch<=17 and right-x>=a.shape[1]*4//5
                        and abs(rr[0]-x)<=2 and abs(m[2]-aa[3])<=1
                        and a.shape[0]-m[3]<=10 and aa[2]-start>=8
                        and all(q[2]-q[0]>=(right-x)*4//5 for q in (r,rr))
                        and all(re.search("[ぁ-ゖ]",v) for v in (first,second))
                        and not re.search(r"(?:[。！？）)]|です|ます|ません|でした|ました)$",first)
                        and not re.search(r"[:：]",first+second)
                        and re.search(r"[。！？](?:[^。！？]*[）)])?$",second)
                        and np.all(a[start+1:aa[2],x:right]==bg)):
                    self.join([i, k], y, pitch, protect_tail=True)
    def _stat_rows(self):
        a, matches, consumed = self.a, self.matches, self.consumed
        # A trailing comma after several labelled statistics keeps their last
        # wrapped value in the same field, not in the following section.
        # Matching complete label/value rows are parallel records, not wrapping.
        fields = re.compile(r"([一-鿿ぁ-ゖァ-ヺ]{1,8})[：:][+−－＋-]?[0-9０-９]+[%％]?")
        def stat_record(text):
            columns = text.rstrip("、，").split("、") if "，" not in text else re.split("[、，]", text.rstrip("、，"))
            names = [fields.fullmatch(column.strip()) for column in columns]
            return tuple(m[1] for m in names) if len(names)>=2 and all(names) else ()
        for i, first in enumerate(matches):
            if i in consumed:
                continue
            r, _, t, b, margin, place, _, _ = first
            y = r[1] - margin
            v = "".join(c for c, _, _ in r[4][0]).strip()
            stat_tail = bool(re.search(_STAT + r"[%％]?[、，]$", v))
            compact_final = (8<=len(v)<14 and stat_tail and len(re.findall(_STAT,v))==2
                             and first[6][2]-r[0]>=72 and b+16>=len(a)-8)
            if (not ((len(v) >= 14 and len(re.findall(_STAT, v)) >= 2 and stat_tail) or compact_final)
                    or not place or place["align"] != "left"):
                continue
            following = [(j, m) for j, m in enumerate(matches)
                         if j not in consumed and 12 <= m[0][1]-m[4]-y <= 16
                         and abs(m[0][0]-r[0]) <= 2 and m[2] >= b-1 and m[5]
                         and (m[5]["align"] == "left"
                              or (compact_final and m[5]["align"]=="center" and m[6][2]==first[6][2]))]
            if len(following) != 1:
                continue
            j, m = following[0]
            vv = "".join(c for c, _, _ in m[0][4][0]).strip()
            row = stat_record(v)
            if row and row == stat_record(vv):
                continue
            final_value = (compact_final and m[6][2]==first[6][2]
                           and bool(re.search(r"[、，][一-鿿ぁ-ヺ]{1,8}"+_STAT+r"[%％]?$",vv))
                           and not re.search(r"[:：＝=【】]",vv)
                           and not any(k!=j and m[2]<=q[2]<m[3] for k,q in enumerate(matches)))
            if not final_value and not re.match(r"[一-鿿ぁ-ゖァ-ヺ]{1,8}" + _STAT + r"[%％]?(?:[、，]|$)", vv):
                continue
            pitch = m[0][1] - m[4] - y
            group = [i, j]
            if final_value:
                # A leading blank interval and a closed lower border can enclose
                # a complete specification block, even with a keyed row inside it.
                lead = []
                for pos in (y-2*pitch,y-pitch):
                    options = [k for k,q in enumerate(matches)
                               if k not in consumed and q[0][1]-q[4]==pos and q[5]
                               and q[5]["align"]=="left" and abs(q[0][0]-r[0])<=2
                               and q[6][2]==first[6][2]]
                    if len(options)!=1:
                        break
                    lead.append(options[0])
                if len(lead)==2:
                    k,n=lead
                    start=matches[k][2]
                    stop=m[3]
                    left=r[0]
                    right=first[6][2]
                    bg=r[6][8,0]
                    pane=a[start:stop,left:right]
                    frame=a[stop:min(len(a),stop+8),left:right]
                    words=["".join(c for c,_,_ in matches[q][0][4][0]) for q in lead]
                    other=any(q not in (k,n,i,j) and start<z[3] and z[2]<stop
                              and z[0][0]<right and left<z[0][2] for q,z in enumerate(matches))
                    if (not other and pane.shape[1]>=72 and start>=pitch and frame.size
                            and len(words[0])>=7 and words[0].endswith(("、","，"))
                            and re.fullmatch(r"[^:：、。！？]{1,7}[:：].{6,}",words[1])
                            and np.all(a[start-pitch:start,left:right]==bg)
                            and any(np.count_nonzero(row!=bg)*5>=row.size*4 for row in frame)):
                        group=[k,n,i,j]
            if not self.join(group, y - (len(group) - 2) * pitch, pitch) and len(group) > 2:
                self.join([i, j], y, pitch)

    def _index_baselines(self):
        matches = self.matches
        by_line = defaultdict(list)
        for i, m in enumerate(matches):
            rr = m[0]
            if m[5] and m[5]["align"] in ("left", "center"):
                by_line[rr[1] - m[4]].append(i)
        self.by_line = by_line
        self.section_count = Counter((v[0], m[6][2]) for v, m in zip(self.labels, matches) if v.startswith(_SECTION_MARKS))
        heading_lines = defaultdict(list)
        for position, indices in by_line.items():
            heading_lines[position].extend(indices)
        for n,m in enumerate(matches):
            if m[5] and m[5]["align"] == "right":
                heading_lines[m[0][1]-m[4]].append(n)
        self.heading_lines = heading_lines
        self.ordered_headings = sorted(heading_lines.items())


    def _bracketed_values(self):
        matches = self.matches
        consumed, labels = self.consumed, self.labels
        by_line = self.by_line
        # A wrapped bracketed explanation can have a sentence stop inside
        # it and its continuation can be deliberately indented under a bullet.
        for i, (r, _, t, b, margin, place, lim, _) in enumerate(matches):
            v = labels[i]
            if not place or place["align"] != "left" or not v.startswith(("・", "･")):
                continue
            if sum(v.count(c) for c in ("、", "､", "，")) < 2 or v.endswith(("。", "！", "？")):
                continue
            y = r[1]-margin
            followers = []
            for j,(rr,_,tt,bb,mm,pp,ll,_) in enumerate(matches):
                vv = labels[j]
                pitch = rr[1]-mm-y
                if (j in consumed or not 12 <= pitch <= 16 or tt < b-1
                        or not 0 <= rr[0]-r[0] <= 12 or not pp or lim[2] != ll[2]
                        or not vv or vv.startswith((*_SECTION_MARKS,"・","･","※","【"))
                        or re.search(r"[。！？:：]", vv)):
                    continue
                if v.endswith(("、","､","，")) and re.search(r"[、､，]",vv):
                    followers.append((j,pitch))
                elif len(vv) <= 4 and any(
                        labels[z].startswith(_SECTION_MARKS) and matches[z][6][2] == lim[2]
                        for z in by_line.get(y+2*pitch, ())):
                    followers.append((j,pitch))
            if len(followers) == 1 and i not in consumed:
                j,pitch = followers[0]
                self.join([i, j], y, pitch)


        # An infobox entry can wrap a bracketed value onto the next physical
        # line. A visible symbol prefix does not change the bracket boundary.
        for y, slot in by_line.items():
            if len(slot)!=1 or len(by_line.get(y+16,()))!=1:
                continue
            i,j=slot[0],by_line[y+16][0]
            r,q=matches[i],matches[j]
            first,last=labels[i],labels[j]
            head=re.match(r"^([^\w\s【】［］]{0,2})([【［])",first)
            if i in consumed or j in consumed or not head or len(first)<8 or len(last)<5:
                continue
            prefix,opening=head.groups()
            closing="】" if opening=="【" else "］"
            # An immediately adjoining ranked field is drawn on the same row
            # as the bracket closer; a repeated source prefix still proves
            # the two lines belong to the same bracketed specification.
            suffix = last.partition(closing)[2].strip()
            ranked_tail = (prefix and last.startswith(prefix) and first.endswith(("、", "，", ","))
                           and re.search(_NUMERIC, first)
                           and re.fullmatch(r"[一-鿿ぁ-ヺ・]{2,16}[:：][◎○△×●]", suffix))
            if (first.count(opening)!=1 or closing in first or opening in last
                    or last.count(closing)!=1 or (suffix and not ranked_tail)
                    or not 0<=q[0][0]-r[0][0]<=12 or r[5]["align"]!="left"
                    or (prefix and not last.startswith(prefix))):
                continue
            neighbors=by_line.get(y-16,())
            title = by_line.get(y-32, ())
            inset_value = (ranked_tail and len(neighbors)==len(title)==1
                           and 8 <= matches[neighbors[0]][0][0]-r[0][0] <= 48
                           and abs(matches[title[0]][0][0]-r[0][0]) <= 2
                           and re.match(r"^[ぁ-ゖァ-ヺ一-鿿]", labels[title[0]]))
            if (not inset_value and (len(neighbors)!=1
                    or not re.match(r"^[ぁ-ゖァ-ヺ一-鿿]",labels[neighbors[0]])
                    or abs(matches[neighbors[0]][0][0]-r[0][0])>2)):
                continue
            self.join([i, j], y, 16, protect_tail=True)

    def _section_body(self):
        matches = self.matches
        consumed, labels = self.consumed, self.labels
        by_line = self.by_line
        # A statistical series wrapped between two bracketed section titles
        # can put its shared value at the end of a list on the closing row.
        header_pattern = re.compile(r"^[【〔［\[][^。:：]{1,22}[】〕］\]]")
        list_separator = re.compile(r"[、､，・･]")
        for y, lead in by_line.items():
            if len(lead) != 1:
                continue
            i = lead[0]
            value = labels[i]
            first = matches[i]
            r = first[0]
            enumerated = len(list_separator.findall(value))>=2 and bool(re.search(r"[:：]",value))
            shared_value = (value.endswith(("、","､","，")) and len(re.findall("[:：]",value))>=2
                            and bool(re.search(r"[0-9０-９][%％]",value)))
            full_series = (r[2]-r[0])*3 >= (first[6][2]-r[0])*2 and not sentence_stop(value)
            if i in consumed or first[5]["align"]!="left" or not enumerated or not (shared_value or full_series):
                continue
            candidates = []
            def section(pos):
                return any(abs(matches[k][0][0]-r[0])<=3 and header_pattern.match(labels[k])
                           for k in by_line.get(pos, ()))
            for pitch in (16,15,14,13,12):
                next_rows = by_line.get(y+pitch, ())
                if len(next_rows)!=1 or not section(y-pitch) or not section(y+2*pitch):
                    continue
                j=next_rows[0]
                second=matches[j]
                ending=labels[j]
                cells=re.split(r"[:：]",ending)
                common_tail = (shared_value and len(cells)==2 and len(cells[0])>=8
                               and len(list_separator.findall(cells[0]))>=2 and 1<=len(cells[1])<=6)
                series_tail = (full_series and second[6][2]==first[6][2]
                               and len(ending)>=5 and not header_pattern.match(ending)
                               and not re.match(r"^[★☆●○※◆・･]",ending)
                               and bool(re.search(r"[一-鿿ぁ-ヺ][^。！？]*[:：＋+-]",ending)))
                if (j not in consumed and second[5]["align"]=="left" and abs(second[0][0]-r[0])<=2
                        and second[2]>=first[3]-1 and not sentence_stop(ending)
                        and (common_tail or series_tail)):
                    candidates.append((j,pitch))
            if len(candidates)==1:
                j,pitch=candidates[0]
                self.join([i, j], y, pitch)

        # A single continuous prose column can run until the next section
        # title. Source font bearings sometimes label its final row centered.
        for y, first_rows in by_line.items():
            if len(first_rows)!=1:
                continue
            i=first_rows[0]
            r=matches[i][0]
            span=matches[i][6][2]-r[0]
            if i in consumed or span<100 or matches[i][5]["align"]!="left":
                continue
            options=[]
            for pitch in (16,15,14,13,12):
                titles=[k for k in by_line.get(y-pitch, ())
                        if abs(matches[k][0][0]-r[0])<=2 and header_pattern.match(labels[k])]
                if not titles:
                    continue
                group=[]
                for pos in range(y,y+7*pitch,pitch):
                    placed=by_line.get(pos, ())
                    if any(abs(matches[k][0][0]-r[0])<=2 and header_pattern.match(labels[k])
                           for k in placed):
                        clipped=sum(matches[k][6][2]!=matches[i][6][2] for k in group)
                        if (len(group)>=3 and (sentence_stop(labels[group[-1]]) or clipped==1)
                                and 2*clipped<=len(group)
                                and any(not sentence_stop(labels[k]) for k in group[:-1])):
                            options.append((group,pitch,clipped))
                        break
                    if len(placed)!=1:
                        break
                    j=placed[0]
                    v=labels[j]
                    m=matches[j]
                    # A clipped match can expose the last glyph rather
                    # than the shared column's right edge. The two enclosing
                    # headings and majority of rows still determine scope.
                    clipped=(m[4]>0 and m[6][2]==m[0][2] and m[6][2]<matches[i][6][2])
                    tail=any(abs(matches[z][0][0]-r[0])<=2 and header_pattern.match(labels[z])
                             for z in by_line.get(pos+pitch,()))
                    if (j in consumed or not 0 <= m[0][0]-r[0] <= 5
                            or (m[6][2]!=matches[i][6][2] and not clipped)
                            or len(v)<12 or (m[0][2]-m[0][0] < span*3//5 and not tail)
                            or not re.search("[ぁ-ゖ]",v) or re.search(r"[:：=＝【】]",v)
                            or (v.startswith((*_SECTION_MARKS,"※","†","‡","・","･"))
                                and not re.match(r"^[○●][のはにをがと]",v))):
                        break
                    group.append(j)
            if len(options)==1:
                group,pitch,clipped=options[0]
                self.join(group, y, pitch, protect_tail=bool(clipped))

    def _list_intro(self):
        a, matches = self.a, self.matches
        consumed, labels = self.consumed, self.labels
        by_line = self.by_line
        # A framed list may begin with a two-row note followed by its
        # first short heading and a bullet. The same left axis and width
        # define the introductory field; don't absorb the list below it.
        if by_line:
            start = min(by_line)
            options = []
            for pitch in (16,15,14,13,12):
                seq = [by_line.get(start+n*pitch,()) for n in range(4)]
                if any(len(indexes)!=1 for indexes in seq):
                    continue
                i,j,heading,body = [indexes[0] for indexes in seq]
                r,rr,head,_ = [matches[k][0] for k in (i,j,heading,body)]
                top,bottom=matches[i][2],matches[j][3]
                lim=matches[i][6]
                lead,prose,cue,detail=[labels[k] for k in (i,j,heading,body)]
                if (i in consumed or j in consumed or top < 2 or top > pitch or not lead.startswith(("※","†","‡"))
                        or not (len(lead)>=14 and len(prose)>=14 and sentence_stop(prose))
                        or not re.search("[ぁ-ゖ]",prose)
                        or prose.startswith((*_SECTION_MARKS,"・","･","※","†","‡","【","■","□"))
                        or not cue.startswith(("■","□","▪","▫")) or not detail.startswith(("・","･"))
                        or any(matches[k][5]["align"]!="left" or abs(matches[k][0][0]-r[0])>2
                               or abs(matches[k][6][2]-lim[2])>2 for k in (i,j,heading,body))
                        or min(r[2]-r[0],rr[2]-rr[0])*2 < lim[2]-r[0]
                        or 3*(head[2]-head[0]) > lim[2]-r[0]):
                    continue
                bg=r[6][8,0]
                def upright(left,right):
                    rail=a[top:bottom,max(0,left):min(a.shape[1],right)]
                    for col in rail.T:
                        colors,counts=np.unique(col,return_counts=True)
                        if len(counts) and np.any((colors!=bg)&(counts*4>=len(col)*3)):
                            return True
                    return False
                edge=min(r[0],rr[0])
                if upright(edge-10,edge) and upright(lim[2],lim[2]+10):
                    options.append((i,j,pitch))
            if len(options)==1:
                i,j,pitch=options[0]
                self.join([i, j], start, pitch)

    def _keyed_values(self):
        a, matches = self.a, self.matches
        consumed, labels = self.consumed, self.labels
        by_line = self.by_line
        # The final value of a repeated-label panel may carry a hanging row
        # aligned to the first glyph after its colon. Stop at a visible lower
        # frame rail, never borrowing rows from the panel below it.
        for i,(r,_,top,bottom,margin,_,lim,_) in enumerate(matches):
            label=re.match(r"^[一-鿿ぁ-ヺ]{1,8}[:：](.{5,})$",labels[i])
            if i in consumed or label is None or not re.search(r"[0-9０-９]",label[1]):
                continue
            colon_end=label.start(1)
            if colon_end>=len(r[4][0]) or r[2]-r[0]<(lim[2]-r[0])*4//5:
                continue
            x=r[0]
            y=r[1]-margin
            if not any(abs(q[0][0]-x)<=2 and abs(q[3]-top)<=1 and
                       re.match(r"^[一-鿿ぁ-ヺ]{1,8}[:：]",labels[k])
                       for k,q in enumerate(matches) if k!=i):
                continue
            start=x+r[4][0][colon_end][1]
            candidates=[j for j,q in enumerate(matches) if j not in consumed and j!=i
                        and abs(q[2]-bottom)<=1 and abs(q[0][0]-start)<=2
                        and q[0][2] < lim[2] and 3<=len(labels[j])<=13
                        and not re.search(r"[:：。！？【】]",labels[j])]
            if len(candidates)!=1:
                continue
            j=candidates[0]
            end=matches[j][3]
            rail=a[top:end,max(0,x-6):x]
            below=a[end:end+7,x:lim[2]]
            if (not rail.size or not below.size or end-top not in range(27,34)
                    or any(k not in (i,j) and q[2]<end and top<q[3] and x<=q[0][0]<lim[2]
                           for k,q in enumerate(matches))):
                continue
            bg=r[6][8,0]
            sides={v for col in rail.T for v,n in zip(*np.unique(col,return_counts=True)) if v!=bg and n*5>=len(col)*4}
            if not any(np.count_nonzero(row==shade)*4>=below.shape[1]*3 for row in below for shade in sides):
                continue
            eligible=matches
            q=matches[j]
            qregion=q[0]
            offset=y+16-qregion[1]+q[4]
            if (0<offset<=2 and q[2]==y+16 and qregion[5] is not None
                    and not np.any(qregion[5][:offset])):
                ink=np.zeros_like(qregion[5])
                ink[:-offset]=qregion[5][offset:]
                background=np.full_like(qregion[6],bg)
                background[:-offset]=qregion[6][offset:]
                shifted=(qregion[0],qregion[1]+offset,*qregion[2:5],ink,background,*qregion[7:])
                eligible=list(matches)
                eligible[j]=(shifted,q[1],*q[2:])
            self.join([i, j], y, 16, protect_tail=True, rows=eligible)

        # In a repeated key/value panel, an unkeyed line between two
        # labels belongs to its preceding value, without making the next
        # key part of the translation. Require neighbouring keyed rows and
        # a clean, vertically repeated side margin to establish the panel.
        key_value = re.compile(r"^([^\s:：。！？]{1,12})[:：].{2,}")
        for y, candidates in by_line.items():
            if len(candidates)!=1:
                continue
            i=candidates[0]
            r,_,t,b,_,place,lim,_=matches[i]
            key=key_value.match(labels[i])
            if (i in consumed or not key or place["align"]!="left" or
                    len(labels[i])-len(key[1]) < 6 or lim[2]-r[0] < 70):
                continue
            choices=[]
            for pitch in (16,15,14,13,12):
                seq=[by_line.get(y+k*pitch,()) for k in (-1,1,2)]
                if any(len(g)!=1 for g in seq):
                    continue
                prev,j,after=[g[0] for g in seq]
                if j in consumed or not all(p not in consumed and matches[p][5]["align"]=="left"
                                and abs(matches[p][0][0]-r[0])<=2 for p in (prev,j,after)):
                    continue
                before,future=key_value.match(labels[prev]),key_value.match(labels[after])
                u=labels[j]
                m=matches[j]
                if (not before or not future or len({key[1],before[1],future[1]})!=3
                        or key_value.match(u) or len(u)<4 or not re.search("[ぁ-ゖ]",u)
                        or u.startswith(("・","･","●","○","※","◆","★","☆","■","□","【","―","-"))
                        or m[2]<b-1 or abs(m[6][2]-lim[2])>2):
                    continue
                close=m[3]
                edge=min(r[0],m[0][0])
                rail=a[t:close,max(0,edge-10):edge]
                bg=r[6][8,0]
                if not any(np.any(color!=bg) and
                           max(np.unique(color,return_counts=True)[1])*4>=len(color)*3
                           for color in rail.T):
                    continue
                choices.append((j,pitch))
            if len(choices)==1:
                j,pitch=choices[0]
                self.join([i, j], y, pitch)

    def _marked_notes(self):
        matches = self.matches
        consumed, labels = self.consumed, self.labels
        by_line = self.by_line
        # A marked note can use a flush-left wrap rather than a hanging
        # indent. Only join it when the preceding prose ends, its own leading
        # row is unfinished, and later same-column lines close its sentence.
        for y, ids in by_line.items():
            if len(ids) != 1:
                continue
            i = ids[0]
            r, _, t, b, _, place, lim, _ = matches[i]
            v = labels[i]
            if (i in consumed or place["align"] != "left" or not v.startswith(("※","†","‡"))
                    or len(v) < 7 or sentence_stop(v)
                    or r[2]-r[0] < (lim[2]-r[0])*3//5):
                continue
            if y and not any(len(by_line.get(y-p,()))==1
                             and sentence_stop(labels[by_line[y-p][0]])
                             and abs(matches[by_line[y-p][0]][0][0]-r[0])<=2
                             for p in (16,15,14,13,12)):
                continue
            options = []
            for pitch in (16,15,14,13,12):
                group = [i]
                for pos in range(y+pitch,y+4*pitch,pitch):
                    candidates = by_line.get(pos,())
                    if len(candidates)!=1:
                        break
                    j = candidates[0]
                    rr, _, tt, bb, _, pp, ll, _ = matches[j]
                    v = labels[j]
                    if (j in consumed or pp["align"]!="left" or abs(rr[0]-r[0])>2
                            or abs(ll[2]-lim[2])>2 or tt < matches[group[-1]][3]-1
                            or len(v)<3 or v.startswith((*_SECTION_MARKS,"・","･","※","†","‡","【"))
                            or re.search(r"[:：=＝【】]",v)):
                        break
                    group.append(j)
                    if sentence_stop(v):
                        options.append((group,pitch))
                        break
            if len(options)==1:
                group,pitch=options[0]
                self.join(group, y, pitch)

    def _numbered_sections(self):
        matches = self.matches
        consumed, labels = self.consumed, self.labels
        heading_lines = self.heading_lines
        # Consecutive numbered keys within a single headed bullet form a
        # specification, not independent menu entries, if the next heading
        # closes the group and the final physical line has no new key.
        ordered_key=re.compile(r"(?:^|[、。 　])([1-9一二三四五六七八九])([^0-9一二三四五六七八九：:、。 　]{1,3})[:：]")
        ordinal={ch:n for seq in ("123456789","一二三四五六七八九") for n,ch in enumerate(seq,1)}
        for y, inds in self.ordered_headings:
            if len(inds)!=1:
                continue
            i=inds[0]
            r=matches[i][0]
            if i in consumed or not labels[i].startswith(("・","･")) or not sentence_stop(labels[i]):
                continue
            slots=[heading_lines.get(y+16*q,()) for q in (-1,1,2,3,4)]
            if any(len(f)!=1 for f in slots):
                continue
            prior,j,k,l,after=(f[0] for f in slots)
            if (not labels[prior].startswith(_SECTION_MARKS) or not labels[after].startswith(_SECTION_MARKS)
                    or labels[prior][0]!=labels[after][0]
                    or not all(abs(matches[n][0][0]-r[0])<=2 for n in (prior,j,k,l,after))
                    or not all(matches[n][6][2]==matches[i][6][2] for n in (j,k,l))
                    or any(n in consumed for n in (j,k,l))):
                continue
            a_order=ordered_key.findall(labels[j])
            b_order=ordered_key.findall(labels[k])
            keys=a_order+b_order
            if (len(a_order)!=2 or len(b_order)!=1 or
                    [ordinal[ch] for ch,_ in keys]!=[1,2,3]
                    or len({unit for _,unit in keys})!=1
                    or not ordered_key.match(labels[j]) or not ordered_key.match(labels[k])
                    or re.search(r"[:：【】]",labels[l]) or not sentence_stop(labels[l])
                    or labels[l].startswith((*_SECTION_MARKS,"※","・"))):
                continue
            group=[i,j,k,l]
            self.join(group, y, 16)

        # A standalone parenthetical note can span several complete
        # sentences. Its closing bracket, not those stops, ends the note.
        for y,slot in self.ordered_headings:
            if len(slot)!=1:
                continue
            i=slot[0]
            r=matches[i]
            v=labels[i]
            if (i in consumed or not v.startswith(("（","(")) or len(v)<12
                    or not r[5] or r[5]["align"]!="left"):
                continue
            pair=("（","）") if v.startswith("（") else ("(",")")
            balance=lambda text:text.count(pair[0])-text.count(pair[1])
            depth=balance(v)
            prior=heading_lines.get(y-16,())
            if (depth!=1 or len(prior)!=1 or not labels[prior[0]].startswith(("・","･",*_SECTION_MARKS))
                    or len(labels[prior[0]])>14 or abs(matches[prior[0]][0][0]-r[0][0])>2):
                continue
            group=[i]
            for pos in range(y+16,y+8*16,16):
                choices=heading_lines.get(pos,())
                if len(choices)!=1:
                    break
                n=choices[0]
                q=matches[n]
                word=labels[n]
                if (n in consumed or abs(q[0][0]-r[0][0])>1 or q[0][7]!=r[0][7]
                        or q[6][2]>r[6][2] or not q[5] or q[5]["align"]!="left"
                        or len(word)<7 or word.startswith((*_SECTION_MARKS,"【","※","・","･"))):
                    break
                depth+=balance(word)
                group.append(n)
                if depth<=0:
                    follows=heading_lines.get(pos+16,())
                    if (depth==0 and word.endswith(pair[1]) and len(group)>=3
                            and len(follows)==1 and labels[follows[0]].startswith(("【",*_SECTION_MARKS))):
                        self.join(group, y, 16, protect_tail=True)
                    break

    def _heading_wraps(self):
        a, matches, bearings = self.a, self.matches, self.bearings
        consumed, labels = self.consumed, self.labels
        section_count, heading_lines = self.section_count, self.heading_lines
        # In a repeated-heading sheet a long bullet may fall back to a
        # tightly cropped OCR box. Use its neighboring section rail, with a
        # terminating sentence before the next explicit heading or note.
        for y, inds in self.ordered_headings:
            if len(inds) != 1:
                continue
            i = inds[0]
            first = matches[i]
            r = first[0]
            v = labels[i]
            complete=sentence_stop(v)
            if (i in consumed or not v.startswith(("・","･")) or len(v)<16
                    or re.search(r"[：:【】]",v)):
                continue
            prior = heading_lines.get(y-16,())
            if not prior:
                continue
            tail_note=(complete and any(labels[k].startswith(("※","†","‡","＊","*"))
                        and abs(matches[k][0][0]-r[0])<=2
                        and matches[k][6][2]==first[6][2]
                        for k in heading_lines.get(y+32,())))
            if complete and not tail_note:
                continue
            headers = [k for k in prior if labels[k].startswith(_SECTION_MARKS)
                       and abs(matches[k][0][0]-r[0])<=2
                       and (section_count[labels[k][0],matches[k][6][2]]>=2
                            or (tail_note and len(labels[k])<9
                                and any(labels[n].startswith("【") for n in heading_lines.get(y-32,()))))]
            if len(headers)!=1:
                continue
            rail = matches[headers[0]][6][2]
            if (not 0<=rail-r[2]<=3*max(q[2] for q in r[4][0])
                    or r[2]-r[0] < (rail-r[0])*4//5):
                continue
            group = [i]
            for pos in (y+16,y+32,y+48):
                cand = heading_lines.get(pos,())
                if len(cand)!=1:
                    break
                j=cand[0]
                m=matches[j]
                value=labels[j]
                if (value.startswith((*_SECTION_MARKS,"※","†","‡","【","＊","*")) and len(group)>=2
                        and sentence_stop(labels[group[-1]])):
                    self.join(group, y, 16)
                    break
                offset=m[0][0]-r[0]
                clipped_full=(complete and tail_note and m[7] and m[0][-1] in ("anchored","tracked")
                              and -1<=offset<=1 and m[6][2]==m[0][2]
                              and m[0][2]-m[0][0]>=(rail-r[0])*9//10)
                if (j in consumed or not (2<=offset<=12 or clipped_full) or not value
                        or (complete and not (len(value)>=10 and sentence_stop(value)))
                        or value.startswith((*_SECTION_MARKS,"・","･","※","†","‡","【"))
                        or re.search(r"[：:【】]",value)
                        or (m[6][2] != rail and m[6][2] != m[0][2])):
                    break
                group.append(j)

        # Several consecutive item-name rows form one list. The last item can
        # share a baseline with a new prose block; each retains its own ink.
        for y,slot in self.ordered_headings:
            seq=[heading_lines.get(y+16*k,()) for k in range(3)]
            ending=heading_lines.get(y+48,())
            if any(len(v)!=1 for v in seq) or len(ending)!=2:
                continue
            first,second,third=[v[0] for v in seq]
            r=matches[first][0]
            if (any(k in consumed or not _enum_row(labels[k]) or matches[k][0][0]!=r[0]
                    for k in (first,second,third))):
                continue
            l,n=sorted(ending,key=lambda k:matches[k][0][0])
            trailing,body=matches[l],matches[n]
            if (l in consumed or n in consumed or trailing[0][0]!=r[0]
                    or not re.fullmatch(r"[ァ-ヺ一-鿿A-Za-z0-9の々ー]{2,}[・･‥…]{2,}。",labels[l])
                    or not re.search("[ぁ-ゖ]{2}",labels[n]) or trailing[0][2]>body[0][0]):
                continue
            tails=[]
            for pos in (y+64,y+80,y+96):
                cand=heading_lines.get(pos,())
                if len(cand)!=1:
                    break
                k=cand[0]
                if k in consumed or abs(matches[k][0][0]-r[0])>1 or re.search(r"^([・※★【]|[^、。]{1,10}[:：])",labels[k]):
                    break
                tails.append(k)
                if sentence_stop(labels[k]):
                    break
            if len(tails)<2 or not sentence_stop(labels[tails[-1]]):
                continue
            para1=self.assemble(a,matches,[first,second,third,l],y,16,bearings,
                                       protect_tail=True,right_guard=(body[2],body[3],body[0][0]))
            para2=self.assemble(a,matches,[n,*tails],y+48,16,bearings,protect_tail=True)
            self.accept((first, second, third, l, n, *tails), para1, para2)

    def _inline_notes(self):
        matches = self.matches
        consumed, labels = self.consumed, self.labels
        heading_lines = self.heading_lines
        # Complete the body before an inline note without giving the body
        # ownership of the note's portion of the second physical row.
        for y,ix in self.ordered_headings:
            for j in ix:
                q=matches[j]
                if j in consumed or not sentence_stop(labels[j]) or len(labels[j])<7:
                    continue
                notes=[k for k in ix if k!=j and 0<=matches[k][0][0]-q[0][2]<=4
                       and re.fullmatch(r"[※†‡][一-鿿ぁ-ヺー]{2,9}",labels[k])]
                if len(notes)!=1:
                    continue
                n=matches[notes[0]]
                for pitch in (16,15,14):
                    prev=[i for i in heading_lines.get(y-pitch,()) if i not in consumed
                          and matches[i][0][0]==q[0][0]
                          and len(labels[i])>=9 and not sentence_stop(labels[i])
                          and not re.search(r"^[※†‡・★●■【]|[:：=＝]",labels[i])]
                    if len(prev)!=1:
                        continue
                    i=prev[0]
                    if self.join([i, j], y - pitch, pitch, protect_tail=True, right_guard=(n[2], n[3], n[0][0])):
                        break

        # An explicit note can start at the end of another physical line and
        # resume at that line's original margin. Do not claim the prefix.
        for y,ix in self.ordered_headings:
            for i in ix:
                m=matches[i]
                lead=labels[i]
                if (i in consumed or not re.fullmatch(r"[※†‡][一-鿿ぁ-ヺー]{2,9}",lead)):
                    continue
                earlier=[k for k in ix if k!=i and matches[k][0][2]<=m[0][0]
                         and 0<=m[0][0]-matches[k][0][2]<=4 and sentence_stop(labels[k])]
                if len(earlier)!=1:
                    continue
                left=matches[earlier[0]][0][0]
                for pitch in (16,15,14):
                    followers=[k for k in heading_lines.get(y+pitch,())
                               if k not in consumed and matches[k][0][0]==left
                               and len(labels[k])>=7 and sentence_stop(labels[k])
                               and not re.search(r"^[※†‡・■★【]|[:：=＝]",labels[k])]
                    if len(followers)!=1:
                        continue
                    j=followers[0]
                    if self.join([i, j], y, pitch, protect_tail=True):
                        break

        # A visible annotation marker opens a wrapped note. Font clipping
        # may hide its nominal box edge; a tight, aligned continuation remains
        # in the note until the next section marker or empty baseline.
        note_marks=("※","†","‡","＊")
        note_end=(*_SECTION_MARKS,*note_marks,"■","□","【","・","･")
        for y,inds in self.ordered_headings:
            if len(inds)!=1:
                continue
            i=inds[0]
            r,_,top,_,_,place,lim,_=matches[i]
            span=lim[2]-r[0]
            if (i in consumed or not labels[i].startswith(note_marks)
                    or place["align"]!="left" or span<90
                    or r[2]-r[0]<span*4//5 or sentence_stop(labels[i])):
                continue
            advance=max(w for _,_,w in r[4][0])
            for pitch in (16,15,14,13,12):
                if y+pitch not in heading_lines:
                    continue
                group=[i]
                for pos in range(y+pitch,y+7*pitch,pitch):
                    found=heading_lines.get(pos,())
                    if len(found)!=1:
                        break
                    j=found[0]
                    m=matches[j]
                    v=labels[j]
                    if (j in consumed or v.startswith(note_end) or len(v)<8
                            or abs(m[0][0]-r[0])>2 or abs(m[6][2]-lim[2])>advance//2
                            or not re.search("[ぁ-ゖ]",v) or re.search(r"[:：=＝【】]",v)):
                        break
                    group.append(j)
                    following=heading_lines.get(pos+pitch,())
                    if sentence_stop(v):
                        if not following or all(labels[k].startswith(note_end) for k in following):
                            self.join(group, y, pitch)
                        break
                if i in consumed:
                    break

    def _bracketed_notes(self):
        a, matches = self.a, self.matches
        consumed, labels = self.consumed, self.labels
        by_line, section_count, heading_lines = self.by_line, self.section_count, self.heading_lines
        def parentheses(text):
            return sum(text.count(c) for c in "(（") - sum(text.count(c) for c in ")）")

        for y in sorted(by_line):
            for i in by_line[y]:
                if i in consumed:
                    continue
                first = matches[i]
                r = first[0]
                value = "".join(ch for ch, _, _ in r[4][0])
                open_count = parentheses(value)
                label = value.lstrip()
                bullet = label.startswith(("・", "･", "●", "○", "※", "★", "☆"))
                full_row = r[2] - r[0] >= (first[6][2]-r[0])*4//5
                hanging = (bullet and len(label) >= 13 and "【" not in label
                           and not label.endswith(("。","！","？","!","?","）",")"))
                           and (full_row or label.endswith(("を","に","の","は","が","て","で","際","、","､"))))
                headed = (bullet and len(label) >= 13 and any(
                    labels[z].startswith(_SECTION_MARKS)
                    and section_count[labels[z][0], first[6][2]] >= 2
                    and abs(matches[z][0][0]-r[0]) <= 3
                    and matches[z][6][2] == first[6][2]
                    for pp in (16, 15, 14, 13, 12) for z in by_line.get(y-pp, ())))
                hanging |= headed
                if (first[5]["align"] != "left" or len(label) < 10 or
                        not ((open_count > 0 and (bullet or re.match(r"[A-Za-z]{1,3}[0-9０-９]+[：:]", label))) or hanging)):
                    continue
                # A shortened closing line may be classified as right-aligned
                # because of its indent. Its shared cell and unmatched opening
                # bracket can still prove that it is a continuation.
                following = heading_lines if headed or open_count > 0 else by_line
                pitch = next((p for p in (16, 15, 14, 13, 12) if y+p in following), 0)
                if not pitch:
                    continue
                group = [i]
                line_count = 8 if headed else 6
                for pos in range(y+pitch, y+line_count*pitch, pitch):
                    after = [labels[k] for k in by_line.get(pos+pitch, ())
                             if abs(matches[k][0][0]-r[0]) <= 4]
                    closes = any(v.startswith((*_SECTION_MARKS,"※","†","‡","【")) for v in after)
                    at_bottom = pos+2*pitch >= len(a)
                    # An author can omit the closing bracket. The next
                    # explicit bullet, not a guessed closing glyph, supplies
                    # the boundary of this indented two-line item.
                    def unclosed_tail(k):
                        m = matches[k]
                        vv = labels[k]
                        return (open_count == 1 and len(group) == 1 and bullet and full_row
                                and 4 <= m[0][0]-r[0] <= 12 and sentence_stop(vv)
                                and parentheses(vv) == 0 and abs(m[6][2]-first[6][2]) <= 1
                                and any(z.startswith(("・","･",*_SECTION_MARKS,"【")) for z in after))

                    options = [j for j in following.get(pos, ()) if j not in consumed
                               and (3 if hanging and not headed and open_count == 0 else -2) <= matches[j][0][0] - r[0] <= 14
                               and (headed or matches[j][5]["align"] != "right"
                                    or (open_count > 0 and parentheses(labels[j]) < 0)
                                    or unclosed_tail(j))
                               and (matches[j][6][2] == first[6][2]
                                    # A clipped line can report its glyph's right
                                    # bearing instead of the cell's right edge.
                                    # In open brackets, accept an observed edge
                                    # within half a font cell of the shared edge.
                                    or (open_count>0
                                        and (first[4]>0 and first[6][2]==r[2]
                                             or matches[j][4]>0 and matches[j][6][2]==matches[j][0][2])
                                        and abs(matches[j][6][2]-first[6][2])
                                            <= max(q[2] for q in r[4][0])//2)
                                    or (open_count > 0 and matches[j][7]
                                         and matches[j][0][-1]=="anchored"
                                         and matches[j][6][2]==matches[j][0][2]
                                         and 0<first[6][2]-matches[j][6][2]<=2*max(q[2] for q in r[4][0])
                                         and abs(matches[j][0][2]-r[2])<=max(q[2] for q in r[4][0])
                                         and any(matches[k][6][2]==first[6][2]
                                                 and abs(matches[k][0][0]-matches[j][0][0])<=2
                                                 and parentheses(labels[k])==-open_count
                                                 for k in following.get(pos+pitch,())))
                                    or (open_count > 0 and len(group)==1 and first[4] > 0
                                        and first[6][2] == r[2]
                                        and 0 < matches[j][6][2]-r[2] <= 2*max(q[2] for q in r[4][0])
                                        and parentheses(labels[j]) == -open_count
                                        and -2 <= matches[j][0][0]-r[0] <= max(q[2] for q in r[4][0])//2)
                                    or (headed and (closes or at_bottom) and sentence_stop(labels[j])
                                        and matches[j][6][2] == matches[j][0][2] <= first[6][2]
                                        and matches[j][0][7] == r[7]))]
                    if len(options) != 1:
                        break
                    j = options[0]
                    next_value = "".join(ch for ch, _, _ in matches[j][0][4][0])
                    if next_value.lstrip().startswith(("・", "･", "●", "○", "※", "★", "☆", "【")):
                        break
                    equation = (headed and closes and matches[j][0][0]-r[0] >= 3
                                and bool(re.fullmatch(r"[^:：=＝【】]{1,8}[=＝][^:：=＝【】]+[。！？]", next_value.strip())))
                    if hanging and open_count == 0 and (len(next_value.strip()) < 5
                            or (not equation and re.search(r"[:：=＝【】]", next_value))):
                        break
                    repaired_boundary = unclosed_tail(j)
                    group.append(j)
                    open_count += parentheses(next_value)
                    if repaired_boundary:
                        open_count = 0
                        break
                    if open_count <= 0 and (not hanging or (not headed and sentence_stop(next_value))):
                        break
                if len(group) >= 2 and open_count <= 0:
                    fixed_clip = any(matches[k][7] and matches[k][0][-1]=="anchored"
                                     and 0<first[6][2]-matches[k][6][2] for k in group[1:-1])
                    self.join(group, y, pitch, protect_tail=fixed_clip)

    def _item_suffixes(self):
        matches = self.matches
        consumed, labels = self.consumed, self.labels
        by_line = self.by_line
        # A bare list suffix belongs to the preceding item, not to a
        # new translation entry. Repeated markers and the same text rail
        # distinguish it from an independent note below prose.
        for y, indexes in by_line.items():
            for i in indexes:
                if i in consumed or not re.fullmatch(r"(?:など|等)[。．]?", labels[i].strip()):
                    continue
                r, _, _, _, _, place, lim, _ = matches[i]
                if place["align"] != "left":
                    continue
                for pitch in (16, 15, 14, 13, 12):
                    prior = [[j for j in by_line.get(y-step*pitch, ())
                              if labels[j].lstrip().startswith(("・", "･"))
                              and abs(matches[j][0][0]-r[0]) <= 2
                              and matches[j][6][2] == lim[2]]
                             for step in (1, 2)]
                    if not all(len(z)==1 for z in prior):
                        continue
                    j = prior[0][0]
                    if j in consumed or labels[j].rstrip().endswith(tuple("。．！？!?")):
                        continue
                    if self.join([j, i], y - pitch, pitch):
                        break

        # An auto-alignment estimate can call the shorter closing line
        # centered. The matched quote and same physical cell own that line.
        quote_pairs = (("\u300c","\u300d"),("\u300e","\u300f"),("\u201c","\u201d"))
        for y, indexes in by_line.items():
            for i in indexes:
                if i in consumed:
                    continue
                r, _, t, b, _, place, lim, _ = matches[i]
                v = labels[i]
                opened = [close for start,close in quote_pairs if v.count(start)==v.count(close)+1]
                if len(opened)!=1 or place["align"]!="left" or len(v)<6:
                    continue
                close = opened[0]
                options = []
                for pitch in (16, 15, 14, 13, 12):
                    for j in by_line.get(y+pitch, ()):
                        rr, _, tt, bb, _, pp, ll, _ = matches[j]
                        vv = labels[j]
                        if (j not in consumed and pp["align"]=="center"
                                and abs(rr[0]-r[0]) <= 12 and tt >= b-1
                                and lim[2]==ll[2] and len(vv)>=5 and vv.endswith(close)
                                and all(start not in vv for start,_ in quote_pairs)
                                and vv.count(close)==1):
                            options.append((j,pitch))
                if len(options)==1:
                    j,pitch=options[0]
                    self.join([i, j], y, pitch)
    def _framed_bodies(self):
        a, matches, bearings, consumed, labels, by_line = self.a, self.matches, self.bearings, self.consumed, self.labels, self.by_line
        # In a centered three-line dialogue card, an addressee is part
        # of the following request, not a standalone menu-style field.
        if not consumed and len(matches)==3:
            lead, address, body = sorted(range(3),key=lambda k:matches[k][0][1]-matches[k][4])
            seq = [matches[k] for k in (lead,address,body)]
            rs = [m[0] for m in seq]
            yy = [q[1]-m[4] for q,m in zip(rs,seq)]
            bg = rs[0][6][8,0]
            if (yy[1]-yy[0]==yy[2]-yy[1]==16
                    and all(m[5] and m[5]["align"]=="center"
                            and abs(q[0]+q[2]-a.shape[1])<=5 for q,m in zip(rs,seq))
                    and all(8<=len(labels[k])<=24 and re.search("[ぁ-ゖ]",labels[k]) for k in (lead,address,body))
                    and re.search(r"(?:よ|ね|ぞ|。|！|？)$",labels[lead])
                    and re.search(r"(?:皆(?:さん|様)?|みんな|方々)$",labels[address])
                    and re.search(r"(?:ね|よ|ください|下さい|くれ)[。！!ー～]?$",labels[body])
                    and np.all(a[:seq[0][2],:]==bg) and np.all(a[seq[-1][3]:,:]==bg)):
                self.join([address, body], yy[1], 16)

        # Keep a visually separate exclamation above a compact body. In
        # longer centered cards an independent complete lead-in can likewise
        # stay outside the unfinished clause that follows it.
        if len(matches)==4 and not consumed:
            seq=sorted(range(4),key=lambda k:matches[k][0][1]-matches[k][4])
            mm=[matches[k] for k in seq]
            ss=[labels[k] for k in seq]
            rs=[m[0] for m in mm]
            yy=[q[1]-m[4] for q,m in zip(rs,mm)]
            bg=rs[0][6][8,0]
            if (3<=len(ss[0])<=8 and re.search(r"[～ー♪!！]$",ss[0])
                    and all(abs(q[0]+q[2]-a.shape[1])<=6 for q in rs)
                    and all(15<=b-a0<=17 for a0,b in zip(yy,yy[1:]))
                    and all(re.fullmatch(r"[ぁ-ゖァ-ヺー々一-鿿、。！？…‥・～ 　]{7,}",v) for v in ss[1:])):
                j0=1 if re.search(r"(?:[をにがはのもでと]|なら|から|ても|けれど)$",ss[1]) else 2
                joins=ss[j0:3]
                left=min(q[0] for q in rs)
                right=max(q[2] for q in rs)
                top,bottom=mm[0][2],mm[-1][3]
                pitch=round((yy[-1]-yy[j0])/(3-j0))
                if (all(re.search(r"(?:[をにがはのもでと]|なら|から|ても|けれど)$",v) for v in joins)
                        and np.all(a[:top,:]==bg) and np.all(a[bottom:,:]==bg)
                        and np.all(a[top:bottom,:left]==bg) and np.all(a[top:bottom,right:]==bg)
                        and all(np.all(a[m[2]:m[3],left:q[0]]==bg)
                                and np.all(a[m[2]:m[3],q[2]:right]==bg) for q,m in zip(rs,mm))):
                    paragraph=self.assemble(a,matches,seq[j0:],yy[j0],pitch,bearings)
                    if paragraph is not None:
                        centers=sorted(q[0]+q[2] for q in rs[j0:])
                        dx=centers[len(centers)//2]-a.shape[1]
                        bounds=[max(0,dx),mm[j0][2],min(a.shape[1],a.shape[1]+dx),bottom]
                        pos={**paragraph[5],"align":"center","bounds":bounds}
                        pos.pop("row_indents",None)  # The verified surrounding area is blank.
                        self.accept(seq[j0:], (*paragraph[:5],pos,bounds.copy(),*paragraph[7:]))

        # A distinct framed body below other fields can own several rows
        # even when a sentence crosses the middle line of the frame.
        for y,heads in sorted(by_line.items()):
            if y<16 or len(heads)!=1:
                continue
            i=heads[0]
            first=matches[i]
            x,_,edge=first[0][:3]
            if i in consumed or first[5]["align"]!="left" or x<4 or edge-x<60:
                continue
            pitch=16
            if any(first[2]-pitch//2 < m[3] <= first[2] and abs(m[0][0]-x)<=2 for m in matches):
                continue
            group=[]
            for pos in range(y,y+8*pitch,pitch):
                ids=by_line.get(pos,())
                rs=[k for k in ids if k not in consumed and abs(matches[k][0][0]-x)<=2]
                if len(rs)!=1:
                    break
                k=rs[0]
                v=labels[k]
                if (len(v)<8 or v.startswith(("【","★","＊","※","・"))
                        or not re.fullmatch(r"[ぁ-ゖァ-ヺー々一-鿿。、！？… 　]{8,}",v)):
                    break
                group.append(k)
                if (len(group)>=4 and sentence_stop(v)
                        and all(not sentence_stop(labels[j]) for j in group[:-1])
                        and self.owns_frame(i,k,interior=group[1:-1],max_span=128)):
                    if self.join(group, y, pitch):
                        break

        # Text can run around a left illustration and resume at the normal
        # page margin the moment the artwork ends. Test the complete block
        # before accepting shorter groups that start part way through it.
        if not consumed and 110<=a.shape[1]<=190 and 64<=a.shape[0]<=200 and 5<=len(matches)<=12:
            ids=sorted(range(len(matches)),key=lambda k:matches[k][0][1]-matches[k][4])
            coords=[matches[k][0][0] for k in ids]
            lead=coords[0]
            y=matches[ids[0]][0][1]-matches[ids[0]][4]
            switch=next((n for n,col in enumerate(coords) if col<=4),0)
            if (y in (0,1) and 2<=switch<=4 and 30<=lead<=a.shape[1]//2
                    and max(abs(col-lead) for col in coords[:switch])<=2):
                bg=matches[ids[0]][0][6][8,0]
                above=a[y:y+switch*16,:lead-3]
                if above.size and np.count_nonzero(above!=bg)*3>=above.size:
                    body=[]
                    for j,k in enumerate(ids):
                        m=matches[k]
                        q=m[0]
                        v=labels[k]
                        if (q[1]-m[4] != y+j*16 or len(v)<5 or
                                (j>=switch and (q[0]>4 or v.startswith(("＊","*","※","★","・","●","【"))))
                                or (q[2]-q[0] < (a.shape[1]-q[0])*3//5
                                    and not (j>switch and sentence_stop(v)))):
                            break
                        if j in (switch-1,switch) and v.endswith(("。","！","!")):
                            break
                        body.append(k)
                    if (len(body)>=switch+2
                            and not any(labels[k].endswith(("。","！","!"))
                                        or (j!=switch-1 and labels[k].endswith(("？","?")))
                                        for j,k in enumerate(body[:-1]))
                            and (len(body)==len(ids)
                                 or labels[ids[len(body)]].startswith(("＊","*","※","★","・","●","【")))):
                        self.join(body, y, 16)

    def _catalogue_rows(self):
        a, matches, consumed, labels = self.a, self.matches, self.consumed, self.labels
        # Long, repeated item sheets can put several quantity-list rows
        # under one description. The uninterrupted column and blank final
        # row distinguish a wrapped list from another record's values.
        if len(a)>=400 and len(matches)>=20:
            qrows=defaultdict(list)
            for j,m in enumerate(matches):
                if m[5] and m[5]["align"]=="left":
                    qrows[m[0][0],m[0][1]-m[4]].append(j)
            groups=[]
            for (x,y),slot in sorted(qrows.items()):
                if (len(slot)!=1 or not quantity_list(labels[slot[0]]) or y<16
                        or y+47>=len(a)):
                    continue
                prior=[j for xx in range(x-1,x+2) for j in qrows.get((xx,y-16),())]
                n=[j for xx in range(x-1,x+2) for j in qrows.get((xx,y+16),())]
                if (len(n)!=1 or not quantity_list(labels[n[0]])
                        or any(quantity_list(labels[j]) for j in prior)):
                    continue
                j,k=slot[0],n[0]
                left=min(x,matches[k][0][0])
                right=max(matches[j][0][2],matches[k][0][2])
                bg=matches[j][0][6][8,0]
                if (right-left<100 or matches[k][0][6][8,0]!=bg or
                        not np.all(a[y+32:y+48,left:right]==bg)):
                    continue
                groups.append((j,k,y))
            if len(groups)>=3:
                for j,k,y in groups:
                    if j in consumed or k in consumed:
                        continue
                    self.join([j, k], y, 16)

        # Repeated numeric record markers establish a title/value grid even
        # when markers themselves will not be translation units.
        record_markers = {(m[0][0], m[0][1]-m[4]) for j,m in enumerate(matches)
                          if re.fullmatch(r"[0-9０-９]{2,6}",labels[j].strip())}

        # A number/title/value catalogue may wrap the value across two rows;
        # records on either side prove the field's ends independently of content.
        self.record_markers = record_markers
        if len(record_markers)>=4:
            catalogue = defaultdict(list)
            for k,q in enumerate(matches):
                if q[5] and q[5]["align"] == "left":
                    catalogue[q[0][0],q[0][1]-q[4]].append((k,labels[k]))
            for i,m in enumerate(matches):
                r=m[0]
                x,y=r[0],r[1]-m[4]
                v=labels[i]
                punctuated=(len(re.findall(_STAT,v))>=2 and v.endswith(("、","､","，",",")))
                short_stat=bool(re.fullmatch(r"[一-鿿ぁ-ヺ]{1,4}[+\-]?[0-9０-９]{2,4}",v))
                if i in consumed or not (punctuated or short_stat) or not m[5] or m[5]["align"]!="left":
                    continue
                for pitch in (16,15,14,13,12):
                    cols=range(x-2,x+3)
                    if not all(any((xx,y+dy) in record_markers for xx in cols)
                               for dy in (-pitch*2,pitch*2)):
                        continue
                    title=[q for xx in cols for q in catalogue.get((xx,y-pitch),())]
                    following=[q for xx in cols for q in catalogue.get((xx,y+pitch),())]
                    if (len(title)!=1 or len(following)!=1 or not
                            re.fullmatch(r"[一-鿿ぁ-ヺー・々]{2,14}",title[0][1])):
                        continue
                    j,two=following[0]
                    q=matches[j]
                    if (j in consumed or q[6][2]!=m[6][2] or not q[5] or q[5]["align"]!="left"
                            or q[0][2]-q[0][0]<max(r[2]-x, m[6][2]-x)*9//20):
                        continue
                    if not (punctuated and len(two)>=8 and re.search("[ぁ-ゖ]",two)
                            and two.endswith(("。","！","？"))
                            or short_stat and len(re.findall(r"[0-9０-９]+[%％]",two))>=2):
                        continue
                    if self.join([i, j], y, pitch):
                        break

    def _wrapped_text(self):
        a, matches, consumed, prose_column, rows, short_list, proven_menu, record_markers = self.a, self.matches, self.consumed, self.prose_column, self.rows, self.short_list, self.proven_menu, self.record_markers
        for x, y in sorted(rows, key=lambda pos: (pos[1], pos[0])):
            pitch = next((step for step in (16, 15, 14, 13, 12) if (x, y+step) in rows), 16)
            initial = rows[x, y][1]
            if len(initial.strip()) < 4 or not re.search("[ぁ-ゖ]", initial):
                continue
            # A narrow, long run of short, equally pitched names is a list, not
            # prose. Do not use the absence of punctuation as a join signal here.
            if (x, y, pitch) in short_list:
                continue
            group = []
            pos = y
            single_column = True
            col = x
            while (col, pos) in rows:
                i, value = rows[col, pos]
                if i in consumed or (col,pos,pitch) in proven_menu:
                    break
                group.append(i)
                tail = value.rstrip()
                follow = rows.get((col,pos+pitch))
                if tail.endswith(("。","！","？","」","』","!","?")):
                    break
                if (tail.endswith(("ます","です","ません")) and (follow is None
                        or not follow[1].lstrip().startswith(("ので","けれど","ことから")))):
                    break
                # Short, independently aligned menu labels often share a left
                # edge. Require a continuation or a line filled to the last cell.
                r, _, t, b, *_ = matches[i]
                edge = r[2]
                # A border at the verified right limit is not a sibling field.
                # Keep actual content to the right inside the same rectangle as
                # a barrier, and require a sentence-shaped continuation.
                bound = matches[i][6][2]
                next_row = rows.get((col, pos + pitch))
                framed_prose = (
                    next_row is not None and matches[next_row[0]][6][2] == bound
                    and bound < a.shape[1] - 1 and bound - x > 100
                    and len(value.strip()) >= 8 and len(next_row[1].strip()) >= 5
                    and not next_row[1].lstrip().startswith(("・", "●", "○", "※", "◆", "★", "☆"))
                    and (re.search(r"[、。！？]", next_row[1])
                         or re.search("[ぁ-ゖ].{2,}[ぁ-ゖ]", next_row[1]))
                )
                gutter = np.flatnonzero((a[t:b, edge:bound if framed_prose else a.shape[1]]
                                         != r[6][0, 0]).any(0))
                space = int(gutter[0]) if len(gutter) else bound - edge
                has_sibling = any(m[0][0] >= edge and m[2] < b and t < m[3] for m in matches)
                if has_sibling:
                    break
                single_column &= not len(gutter)
                compact_continuation = False
                if x <= 2 and a.shape[1] <= 160 and edge-x >= a.shape[1]*3//5:
                    # A close-set block can wrap several times before its first
                    # full stop. Verify that span rather than just the next line.
                    for step in range(1, 7):
                        tail = rows.get((col, pos + step*pitch))
                        if (tail is None or tail[0] in consumed or
                                (not prose_column and not re.fullmatch(r"[ぁ-ゖァ-ヺー々一-鿿、。！？，…「」・（）0-9０-９ ]{3,}", tail[1].strip()))):
                            break
                        if tail[1].rstrip().endswith("。"):
                            compact_continuation = True
                            break
                        if matches[tail[0]][0][2] - col < a.shape[1]*3//5:
                            break
                if not single_column and space > 16 and not compact_continuation and not re.search(
                    r"(?:[のをにがはとでてもへな、，]|ため|から|だが|よる|ながら|した|する|という)$", value.rstrip()
                ):
                    break
                pos += pitch
                if (col, pos) not in rows:
                    # Wrapped text can move left when it clears a portrait.
                    # Require artwork beside the old line, and a single next
                    # field whose width reaches back underneath the portrait.
                    following = [l for l, yy in rows if yy == pos and l + 16 < col
                                 and matches[rows[l, yy][0]][0][2] > col]
                    if (len(following) != 1 or has_sibling or any(
                            m[0][0] < col and m[0][2] > following[0] and m[2] < b and t < m[3]
                            for m in matches) or
                            not (a[t:b, following[0]:col] != r[6][2, 0]).any()):
                        break
                    col = following[0]
                next_i, continuation = rows[col, pos]
                tail = value.rstrip()
                qty_a, qty_b = quantity_list(tail), quantity_list(continuation)
                if qty_a != qty_b:
                    other = continuation if qty_a else tail
                    if re.search(_NUMERIC, other) and not other.rstrip().endswith(("\u3001","\uff0c","\uff64",",")):
                        break
                # A short, completed label/value entry is not a paragraph header.
                # A real wrap needs a line reaching the cell edge, a connective,
                # or a short second value line.
                keyed = re.match(r"^[^\s\u3001\u3002\uff01\uff1f:\uff1a]{1,12}[:\uff1a]", tail)
                if keyed and col == x:
                    pitch_width = max((adv for _, _, adv in r[4][0]), default=12)
                    next_region = matches[next_i][0]
                    if (bound-edge > pitch_width
                            and not tail.endswith(tuple("\u3092\u306b\u3067\u3068\u3078\u304c\u306e\u304b\u3001\uff64\uff0c"))
                            and not re.fullmatch(r"[\uff08(][^\uff08\uff09()]+[\uff09)]", continuation.strip())
                            # Enumeration plus a complete terminal line can be
                            # one labelled request rather than a new paragraph.
                            and not (re.search(r"[\u3001\uff0c,]",tail)
                                     and continuation.rstrip().endswith(("\u3002","\uff01","\uff1f")))
                            and next_region[2]-next_region[0] > (bound-x)*3//5):
                        break
                # A narrow title between repeated markers is not the start of
                # a long numeric field on the following baseline.
                if (len(group)==1 and re.search(_NUMERIC,continuation)
                        and not re.search(r"[、。，,.！？]",tail)
                        and matches[next_i][0][2]-col >= 2*(edge-x)
                        and any((col+dx,y-pitch) in record_markers for dx in range(-2,3))
                        and (any((col+dx,y+2*pitch) in record_markers for dx in range(-2,3))
                             or (any((col+dx,y+3*pitch) in record_markers for dx in range(-2,3))
                                 and np.all(a[y+2*pitch:y+3*pitch,col:bound]==r[6][8,0])))):
                    break
                if re.search(r"[:：]", continuation) or continuation.lstrip().startswith(
                    ("・", "･", "●", "○", "※", "◆", "★", "☆", "―", "-")
                ):
                    break
            if len(group) < 2:
                continue
            self.join(group, y, pitch)


    def _centered_fields(self):
        a, matches, bearings = self.a, self.matches, self.bearings
        consumed, labels = self.consumed, self.labels
        # A label and key name spanning two centred rows are one help hint.
        for i,(r,_,t,b,margin,p,limits,_) in enumerate(matches):
            value="".join(ch for ch,_,_ in r[4][0]).strip()
            if i in consumed or r[0]<a.shape[1]*2//3 or not re.fullmatch(r"[一-鿿ぁ-ゖ]{2,7}は",value):
                continue
            y=r[1]-margin
            for j,(rr,_,tt,bb,mm,pp,ll,_) in enumerate(matches):
                pitch=rr[1]-mm-y
                key="".join(ch for ch,_,_ in rr[4][0]).strip()
                if (j in consumed or not 12<=pitch<=16 or tt<b-2
                        or abs(rr[0]+rr[2]-r[0]-r[2])>6
                        or not re.fullmatch(r"[ァ-ヺー]{2,9}(?:キー|ボタン)",key)):
                    continue
                if self.join([i, j], y, pitch):
                    break

        # A framed description can be centred below independent stats/title.
        # Keep the proof local to the two rows and their uninterrupted side margins.
        centered = defaultdict(list)
        for i, (r, _, t, b, margin, place, limits, _) in enumerate(matches):
            if i not in consumed and place and place["align"] == "center":
                centered[r[1]-margin].append(i)
        for y, pair in sorted(centered.items()):
            following = centered.get(y+16, [])
            if len(pair) != 1 or len(following) != 1 or centered.get(y-16) or centered.get(y+32):
                continue
            i, j = pair[0], following[0]
            if i in consumed or j in consumed:
                continue
            r, _, t, b, _, place, limits, _ = matches[i]
            rr, _, tt, bb, _, place2, limits2, _ = matches[j]
            l, right = limits[0], limits[2]
            text1, text2 = ("".join(ch for ch, _, _ in q[4][0]).strip() for q in (r,rr))
            if (limits2[0] != l or limits2[2] != right or t != y or b != tt or tt != y+16
                    or min(r[2]-r[0], rr[2]-rr[0]) < (right-l)*3//4
                    or abs(r[0]+r[2]-l-right) > 5 or abs(rr[0]+rr[2]-l-right) > 5
                    or not all(re.fullmatch(r"[ぁ-ゖァ-ヺー々一-鿿。、！？… ]{10,}", v) for v in (text1,text2))
                    or not re.search(r"(?:[がをにのとてもで、]|だが|ため)$", text1)
                    or any(n not in (i,j) and m[2] < bb and t < m[3] for n,m in enumerate(matches))):
                continue
            bg = r[6][8, 0]
            if (not np.all(a[t:bb,l:min(r[0],rr[0])] == bg)
                    or not np.all(a[t:bb,max(r[2],rr[2]):right] == bg)):
                continue
            paragraph = self.assemble(a, matches, [i,j], y, 16, bearings)
            if paragraph is not None:
                bounds = [l,t,right,bb]
                self.accept((i,j), (*paragraph[:5], {"align":"center", "bounds":bounds}, bounds.copy(), *paragraph[7:]))

        # One clean dialogue block can be printed on a consistent optical
        # axis even when the per-line alignments disagree by a few pixels.
        if not consumed and len(matches)==3:
            ids=sorted(range(3),key=lambda k:matches[k][0][1]-matches[k][4])
            ms=[matches[k] for k in ids]
            regs=[m[0] for m in ms]
            y=regs[0][1]-ms[0][4]
            pitch=regs[1][1]-ms[1][4]-y
            left=min(r[0] for r in regs)
            right=max(r[2] for r in regs)
            w=a.shape[1]
            top,bottom=ms[0][2],ms[-1][3]
            bg=regs[0][6][8,0]
            spans=[r[2]-r[0] for r in regs]
            axes=[r[0]+r[2] for r in regs]
            starts=[r[0] for r in regs]
            centered=max(abs(axis-w) for axis in axes)<=pitch*3//4
            left_aligned=max(starts)-min(starts)<=1 and max(spans)-min(spans)<=2*pitch
            if (14<=pitch<=17 and top>=pitch//2 and a.shape[0]-bottom>=pitch//2
                    and (centered or left_aligned) and left>=2*pitch and w-right>=2*pitch
                    and min(spans)>=w*2//5 and min(spans)*10>=max(spans)*7
                    and not sentence_stop(labels[ids[0]])
                    and not re.search(r"(?:です|ます|だ|だよ|たよ|いるよ|ですね|ますね|だね)$",labels[ids[0]])
                    and not any(re.search(r"(?:だろう?|でしょう)$",labels[k]) for k in ids[:-1])
                    and all(re.fullmatch(r"[ぁ-ゖァ-ヺー々一-鿿Ⅰ-Ⅻ、。！？…　 ]{10,}",
                                         re.sub(r"『([^『』]+)』|「([^「」]+)」",r"\1\2",labels[k]))
                            and regs[j][1]-ms[j][4]==y+j*pitch
                            for j,k in enumerate(ids))
                    and np.all(a[:top,:]==bg) and np.all(a[bottom:,:]==bg)
                    and np.all(a[top:bottom,:left]==bg) and np.all(a[top:bottom,right:]==bg)):
                # An introductory naming line ending in a complete pair of
                # quotes can stand independently. Group its uninterrupted
                # body without moving or folding the quote into the body.
                first_label=labels[ids[0]]
                tagged=first_label.endswith(("』","」")) and any(
                    first_label.count(l)==first_label.count(r)>0 for l,r in (("『","』"),("「","」")))
                body=ids[1:] if tagged else ids
                if tagged and (not centered or sentence_stop(labels[body[0]])):
                    body=[]
                body_y=y+pitch if tagged else y
                body_top=ms[1][2] if tagged else top
                para=self.assemble(a,matches,body,body_y,pitch,bearings) if body else None
                if para is not None:
                    bounds=[0 if centered else left,body_top,w if centered else right,bottom]
                    place={**para[5],"align":"center" if centered else "left","bounds":bounds}
                    if centered:
                        place.pop("row_indents",None)
                    self.accept(body, (*para[:5],place,bounds.copy(),*para[7:]))

    def _centered_cards(self):
        a, matches, bearings = self.a, self.matches, self.bearings
        consumed, labels = self.consumed, self.labels
        # A plain card with one long Japanese line per baseline, all centred
        # on the canvas, is a dialogue block, not a list of selectable fields.
        if 2 <= len(matches) <= 4 and not consumed:
            group = sorted(range(len(matches)), key=lambda i: matches[i][0][1] - matches[i][4])
            rows_on_card = [matches[i] for i in group]
            y = rows_on_card[0][0][1] - rows_on_card[0][4]
            t, b = rows_on_card[0][2], rows_on_card[-1][3]
            bg = rows_on_card[0][0][6][8, 0]
            left, right = min(m[0][0] for m in rows_on_card), max(m[0][2] for m in rows_on_card)
            if (t > 0 and b < len(a) and left > 4 and right < a.shape[1]-4
                    and np.all(a[:t, :] == bg) and np.all(a[b:, :] == bg)
                    and np.all(a[t:b, :left] == bg) and np.all(a[t:b, right:] == bg)
                    and all(m[0][1] - m[4] == y + j*16
                            and abs(m[0][0] + m[0][2] - a.shape[1]) <= 8
                            and re.fullmatch(r"[ぁ-ゖァ-ヺー々一-鿿。、！？…「」?！～ ]{8,}", "".join(
                                c for c, _, _ in m[0][4][0]).strip())
                            and sum("ぁ" <= c <= "ゖ" for c, _, _ in m[0][4][0]) >= 3
                            and (j == len(rows_on_card)-1 or re.search(
                                r"(?:[のをにがはとでてもへ、，]|ため|だが)$",
                                "".join(c for c, _, _ in m[0][4][0]).rstrip()))
                            for j, m in enumerate(rows_on_card))):
                paragraph = self.assemble(a, matches, group, y, 16, bearings)
                if paragraph is not None:
                    # There is no artwork to preserve inside the clean side margins.
                    bounds = [0, t, a.shape[1], b]
                    self.accept(group, (*paragraph[:5], {"align": "center", "bounds": bounds}, bounds.copy(), *paragraph[7:]))
        # A clean full-card, two-line caption can be one translation unit even
        # where the author put a stop at the physical break. A short menu label
        # or an independent heading is not enough evidence.
        if len(matches) in (2,3) and not consumed:
            ordered=sorted(range(len(matches)),key=lambda n: matches[n][0][1]-matches[n][4])
            i,j=ordered[-2:]
            r,rr=matches[i][0],matches[j][0]
            t,b=matches[i][2],matches[j][3]
            y=r[1]-matches[i][4]
            pitch=rr[1]-matches[j][4]-y
            w=a.shape[1]
            left=min(r[0],rr[0])
            right=max(r[2],rr[2])
            bg=r[6][8,0]
            labels_pair=[labels[k] for k in (i,j)]
            lead = matches[ordered[0]]
            greeting = (len(ordered)==3 and 1<=len(labels[ordered[0]])<=5
                        and lead[3]<=t and abs(lead[0][0]+lead[0][2]-w)<=5
                        and lead[0][2]-lead[0][0]<min(r[2]-r[0],rr[2]-rr[0])//2
                        and bool(re.search(r"[～ー♪!！]$",labels[ordered[0]])))
            top_clear = np.all(a[:t,:]==bg) if len(ordered)==2 else (
                greeting and np.all(a[:lead[2]]==bg) and np.all(a[lead[3]:t]==bg)
                and np.all(a[lead[2]:lead[3],:lead[0][0]]==bg)
                and np.all(a[lead[2]:lead[3],lead[0][2]:]==bg))
            shifted_question = (len(ordered)==2 and labels_pair[-1].endswith(("？","?"))
                                and abs(r[0]+r[2]-rr[0]-rr[2])<=4
                                and abs(r[0]+r[2]-w)*10<=w
                                and not sentence_stop(labels_pair[0])
                                and all(matches[k][5] and matches[k][5]["align"]=="center" for k in (i,j)))
            mid_ok = shifted_question or (max(abs(q[0]+q[2]-w) for q in (r,rr))<=8
                      or abs(r[0]+r[2]-w)<=3 and abs(rr[0]+rr[2]-w)<=12)
            ornament=[]
            if greeting and not sentence_stop(labels_pair[0]):
                py,px=np.nonzero(a[t:b,right:]!=bg)
                if len(px) and py.min()>=pitch and px.min()<=pitch//2:
                    lo,hi=int(px.min()),int(px.max())
                    top,end=int(py.min()),int(py.max())
                    if hi-lo+1<=pitch and end-top+1<=pitch-2 and len(px)*3>=(hi-lo+1)*(end-top+1):
                        ornament=[[right+cx-left,cy] for cy in range(top,end+1) for cx in range(lo,hi+1)]
            if (28<=b-t<=36 and y>=8 and t>0 and b<=len(a)-8 and left>=8 and right<=w-8
                    and 15<=pitch<=17 and abs(matches[i][3]-matches[j][2])<=1
                    and mid_ok and all(q[2]-q[0]>=w//4 for q in (r,rr))
                    and max(len(s) for s in labels_pair)>=10
                    and all(re.fullmatch(r"[ぁ-ゖァ-ヺー々一-鿿。、！？…‥・～ 　]{7,}",s)
                            for s in labels_pair)
                    and (shifted_question or all(re.search(r"[ぁ-ゖ]{2}",s) for s in labels_pair))
                    and top_clear and np.all(a[b:,:]==bg)
                    and np.all(a[t:b,:left]==bg) and (ornament or np.all(a[t:b,right:]==bg))):
                paragraph=self.assemble(a,matches,[i,j],y,pitch,bearings)
                if paragraph is not None:
                    dx=round((r[0]+r[2]+rr[0]+rr[2])/2)-w if shifted_question else 0
                    bounds=[max(0,dx),t,min(w,w+dx),b]
                    pos={**paragraph[5],"align":"center","bounds":bounds}
                    pos.pop("row_indents",None)
                    if ornament:
                        pos["_protected_tail"]=[*pos.get("_protected_tail",()),*ornament]
                    self.accept((i,j), (*paragraph[:5],pos,bounds.copy(),*paragraph[7:]))

        # A short greeting can precede a separate wrapped centred statement.
        # An extra unmatched line above does not make the actual text a list.
        if not consumed and 2 <= len(matches) <= 5 and a.shape[0] <= 120 and a.shape[1] >= 220:
            order = sorted(range(len(matches)),key=lambda i:matches[i][0][1]-matches[i][4])
            card = [matches[i] for i in order]
            bg = card[0][0][6][8,0]
            if (all(abs(q[0][0]+q[0][2]-a.shape[1]) <= 10 for q in card)
                    and np.all(a[:card[0][2],:] == bg) and np.all(a[card[-1][3]:,:] == bg)):
                for pos, i in enumerate(order[:-1]):
                    if i in consumed:
                        continue
                    y = matches[i][0][1]-matches[i][4]
                    group = [i]
                    for j in order[pos+1:]:
                        first,second = matches[group[-1]],matches[j]
                        r,rr=first[0],second[0]
                        if j in consumed or rr[1]-second[4] != y+len(group)*16:
                            break
                        v,w=("".join(ch for ch,_,_ in q[4][0]).strip() for q in (r,rr))
                        # A conditional particle is unfinished. An object
                        # followed by a kanji stem ending in i-row kana can
                        # continue into the following sentence-ending row.
                        chain = (re.search(r"[をとに][一-鿿]{1,5}[いきぎしじちにびみり]$",v)
                                 and re.search(r"^[一-鿿ぁ-ゖァ-ヺ].{5,}",w)
                                 and not re.search(r"[。！？]",v))
                        if (not (chain or re.search(r"(?:よう|ほど|から|だが|ならば?|ながら|ものの|ので|を|に|が|で|て|へ|、)$",v))
                                or len(v)<8 or len(w)<4 or not re.search("[ぁ-ゖ]",v+w)
                                or re.search(r"[→←◆★※【】［］\[\]:：＝=]",v+w)):
                            break
                        group.append(j)
                    while len(group)>1:
                        current=[matches[j] for j in group]
                        t,b=current[0][2],current[-1][3]
                        left=min(q[0][0] for q in current)
                        right=max(q[0][2] for q in current)
                        if np.all(a[t:b,:left] == bg) and np.all(a[t:b,right:] == bg):
                            paragraph=self.assemble(a,matches,group,y,16,bearings)
                            if paragraph is not None:
                                bounds=[0,t,a.shape[1],b]
                                self.accept(group, (*paragraph[:5], {"align":"center","bounds":bounds},bounds.copy(),*paragraph[7:]))
                                break
                        group.pop()
