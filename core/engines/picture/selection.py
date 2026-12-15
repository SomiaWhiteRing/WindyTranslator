"""Source editing uses the same glyphs and paper proof as automatic recognition."""

import re
from itertools import groupby, pairwise

import numpy as np

from core.engines.rm_small_text import Variant, _glyphs, locate

from . import joining, recognition
from .bitmap import COLOR, _cast_shadow


def bounds(r):
    scale = r.get("scale", 1)
    return [n * scale for n in (r["x"], r["y"], r["x"] + r["width"], r["y"] + r["height"])]


def overlaps(a, b):
    return a[0] < b[2] and b[0] < a[2] and a[1] < b[3] and b[1] < a[3]


def reading(region):
    return COLOR.sub("", region["text"]).replace("\\\\", "\\")


def correct(region, value):
    """A reading can change the spelling of a cell, never its footprint or placeholders."""
    if not value.strip() or "\r" in value or "\0" in value:
        raise ValueError("请核对原文")
    source = reading(region)
    if value == source:
        return region
    tokens = r"⟦\d+⟧|[\n⟦⟧]|."
    old = re.findall(tokens, source)
    new = re.findall(tokens, value)
    if len(old) != len(new) or any(a != b and (len(a) != 1 or len(b) != 1 or a in "\n⟦⟧" or b in "\n⟦⟧")
                                    for a, b in zip(old, new, strict=True)):
        raise ValueError("请保留字格、行数和图案占位符。分组有误可拆分或合并")
    letters = iter(new)
    parts = []
    for m in re.finditer(rf"(?:{COLOR.pattern})|\\\\|{tokens}", region["text"], COLOR.flags):
        if COLOR.fullmatch(m[0]):
            parts.append(m[0])
        else:
            parts.append(next(letters).replace("\\", "\\\\"))
    return dict(region, text="".join(parts))


def _frame(image, info, box):
    left, top, right, bottom = box
    if not (0 <= left < right <= image.width and 0 <= top < bottom <= image.height):
        raise ValueError("选区超出原图")
    if not info.get("grid"):
        return image, 0, 0, None
    cols, rows = info["grid"]
    w, h = image.width // cols, image.height // rows
    x, y = left // w * w, top // h * h
    frame = y // h * cols + x // w + 1
    if (right > x + w or bottom > y + h or frame <= info.get("numbers", 0)
            or "frames" in info and frame not in info["frames"]):
        raise ValueError("请在同一可用帧内选择文字")
    return image.crop((x, y, x+w, y+h)), x, y, frame


def _supplied_line(runs, pixels, value):
    """Test the user's spelling, never infer the missing letters from a partial shape."""
    first, last = runs[0], runs[-1]
    size, y = first.size, first.top
    leading, trailing = first.letters[0], last.letters[-1]
    x, end = leading.origin, trailing.end
    if (not value.strip() or any(r.top != y or r.size != size or r.column_end or r.column_start for r in runs)
            or x < 0 or y < 0 or end > pixels.shape[1] or y+size > len(pixels)
            or end-x != len(value)*size or not leading.hit.shape.anchor or not trailing.hit.shape.anchor):
        raise ValueError("请框选同一行、两端字形完整的等宽文字")
    tile = pixels[y:y+size, x:end]
    sample = leading.hit
    colors = tile[:, sample.left-x:sample.right-x][sample.shape.mask() != 0]
    ink = tile == colors[0]
    cast = _cast_shadow(ink)
    paper = tile[~(ink | cast)]
    if np.ptp(colors) or not paper.size or np.ptp(paper) or (cast.any() and np.ptp(tile[cast])):
        raise ValueError("无法确认完整的笔画和底色")
    # Every visible stroke must be present in the same face. The two
    # boundary cells and a majority of the row must match exactly.
    faces = {v.face for v in leading.hit.shape.variants} & {v.face for v in trailing.hit.shape.variants}
    masks = {(face, char): cell for face, char, cell in _glyphs(set(value))
             if face in faces and cell.shape == (size, size)}
    observed = ink.reshape(size, len(value), size).transpose(1, 0, 2)
    for face in sorted(faces):
        if any((face, char) not in masks for char in value):
            continue
        glyphs = np.stack([masks[face, char] for char in value]).astype(bool)
        complete = (observed == glyphs).all((1, 2))
        if (complete[0] and complete[-1] and 2*complete.sum() > len(value) and not (observed & ~glyphs).any()
                and (2*observed.sum((1, 2)) >= glyphs.sum((1, 2))).all()):
            letters = tuple(joining._observed(x+i*size, observed[i], Variant(face, c, 0, size))
                            for i, c in enumerate(value))
            return joining.Line(y, size, letters)
    raise ValueError("原文与原图笔画不符")


def _selected_lines(lines, box, pixels, value):
    """A drag selects existing glyph runs, it never clips the pixels used for proof."""
    left, top, right, bottom = box
    rows = []
    for line in lines:
        if not top <= line.top + line.size // 2 < bottom:
            continue
        hits = [c for c in line.letters if c.hit.shape.area]
        if any(left <= (c.hit.left + c.hit.right) // 2 < right for c in hits):
            rows.append(line)
    rows.sort(key=lambda r: (r.top, r.box[0]))
    if rows and value:
        yield _supplied_line(rows, pixels, value)
        return
    for _, group in groupby(rows, lambda r: r.top):
        first, *rest = group
        letters = list(first.letters)
        for run in rest:
            end = letters[-1].end
            gap = run.letters[0].origin - end
            if (run.size != first.size or gap > first.size or letters[-1].hit.right > run.box[0]
                    or run.column_start or first.column_end):
                raise ValueError("选区包含不同栏位")
            if gap > first.size // 2:
                letters.append(joining.spacer(end, gap, letters[-1].variant.face, first.size))
            letters.extend(run.letters)
        yield first._replace(letters=tuple(letters), column_end=rest[-1].column_end if rest else first.column_end)


def prove_selection(image, info, box, tables, *, split=None, value=None, protected=()):
    if info.get("issue") or info.get("unscanned"):
        raise ValueError("此素材尚未通过用途检查")
    frame_image, x, y, frame = _frame(image, info, box)
    source = recognition.raster(frame_image, whole=not frame)
    if source is None:
        raise ValueError("无法核对底图")
    pixels, palette, scale, transparency = source
    local = [(v - offset) // scale for v, offset in zip(box, (x, y, x, y), strict=True)]
    l, t, right, bottom = local
    for dx, dy, sample in ((0, 0, pixels), (l, t, pixels[t:bottom, l:right])):
        hits = locate(sample, palette)
        if dx or dy:
            # Only the discovery of a rare ink colour is localized. All
            # grouping, neighbouring ink and paper checks see the whole frame.
            hits = {(y0+dy, h): {c._replace(left=c.left+dx, right=c.right+dx) for c in group}
                    for (y0, h), group in hits.items()}
        lines = joining.candidates(hits, pixels)
        parts = (part for line in lines for part in joining.field_lines(joining.unresolved(line, pixels), pixels))
        rows = list(_selected_lines(parts, local, pixels, value))
        if rows:
            break
    if not rows:
        raise ValueError("选区内没有可核对的字形")
    groups = [rows]
    if split is not None:
        if len(rows) > 1:
            if not 0 < split < len(rows):
                raise ValueError("请在两行之间拆分")
            groups = [rows[:split], rows[split:]]
        else:
            line, = rows
            if not 0 < split < len(line.letters):
                raise ValueError("请在两个字之间拆分")
            left, right = line.letters[:split], line.letters[split:]
            edge = max(left[-1].hit.right, right[0].origin)
            if edge > right[0].hit.left or not left[-1].hit.shape.area or not right[0].hit.shape.area:
                raise ValueError("分界处有重叠笔画或空格")
            groups = [[line._replace(letters=left, column_end=edge)],
                      [line._replace(letters=right, column_start=edge)]]
    regions = []
    alpha = recognition.transparency_mask(transparency, image.mode)
    occupied = []
    for group in groups:
        proofs = []
        for line in group:
            # A protected cursor or neighbouring label is a real column
            # boundary. The selection rectangle itself grants no such right.
            l, t, r, b = line.box
            for left, top, right, bottom in protected:
                if top <= y+t*scale and bottom >= y+b*scale:
                    if right <= x+l*scale:
                        line = line._replace(column_start=max(line.column_start, (right-x+scale-1)//scale))
                    elif left >= x+r*scale:
                        line = line._replace(column_end=min(line.column_end or pixels.shape[1], (left-x)//scale))
            proof = recognition._prove_line(line, pixels, palette, occupied, alpha, tables=tables)
            if not proof:
                raise ValueError("无法完整还原文字下的底图")
            proofs.append(proof)
            occupied.append(proof[1])
        pitches = {b.top - a.top for a, b in pairwise(group)}
        if len(pitches) > 1 or any(p < group[0].size or p > 2 * group[0].size for p in pitches):
            raise ValueError("各行无法共用排版")
        r = recognition._region(proofs, pixels, palette, tables, pitch=next(iter(pitches), 16))
        if not r:
            raise ValueError("行间有其他内容，不能合并")
        if r.get("sampled_repeat") and any(
                c.get("blocking") and not overlaps(box, c["box"]) for c in info.get("candidates", ())):
            raise ValueError("底纹只在局部重复，无法确认同一文字区的底图")
        r["scale"] = scale
        if frame:
            r.update(x=r["x"] + x, y=r["y"] + y, grid=info["grid"], frame=frame)
            for b in (r["limits"], r["placement"]["bounds"]):
                b[:] = [b[0]+x, b[1]+y, b[2]+x, b[3]+y]
        regions.append(r)
    return regions
