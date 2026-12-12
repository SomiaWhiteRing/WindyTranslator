"""Exact non-antialiased templates for the installed Windows Japanese bitmap fonts."""
import sys
from collections import defaultdict
from functools import lru_cache

import numpy as np


@lru_cache(maxsize=5)
def _windows_cells(face, pixel_size, cell_height):
    """Return integer-advance glyph masks, or no templates if unavailable."""
    if pixel_size != 12 or sys.platform != "win32":
        return {}
    import ctypes as C
    from ctypes import wintypes as W

    gdi = C.WinDLL("gdi32")

    def bind(name, result, *args):
        function = getattr(gdi, name)
        function.restype = result
        function.argtypes = args
        return function

    handle, integer, dword = W.HANDLE, C.c_int, W.DWORD
    select = bind("SelectObject", handle, handle, handle)
    delete = bind("DeleteObject", W.BOOL, handle)
    delete_dc = bind("DeleteDC", W.BOOL, handle)
    flush = bind("GdiFlush", W.BOOL)
    create = bind("CreateFontW", handle, *([integer] * 5), *([dword] * 8), W.LPCWSTR)
    draw = bind("TextOutW", W.BOOL, handle, integer, integer, W.LPCWSTR, integer)
    extent = bind("GetTextExtentPoint32W", W.BOOL, handle, W.LPCWSTR, integer, C.POINTER(W.SIZE))

    class BitmapInfo(C.Structure):
        _fields_ = [("size", dword), ("width", W.LONG), ("height", W.LONG),
                    ("planes", W.WORD), ("bits", W.WORD), ("compression", dword),
                    ("image", dword), ("x", W.LONG), ("y", W.LONG),
                    ("colors", dword), ("important", dword)]

    dc = bind("CreateCompatibleDC", handle, handle)(None)
    if not dc:
        return {}
    font = bitmap = old_font = old_bitmap = None
    image_width = max(32, pixel_size + 10)
    image_height = max(24, cell_height + 2)
    info = BitmapInfo(40, image_width, -image_height, 1, 32, 0, 0, 0, 0, 0, 0)
    bits = C.c_void_p()
    try:
        bitmap = bind("CreateDIBSection", handle, handle, C.POINTER(BitmapInfo),
                      W.UINT, C.POINTER(C.c_void_p), handle, dword)(
            dc, C.byref(info), 0, C.byref(bits), None, 0)
        font = create(-pixel_size, 0, 0, 0, 400, 0, 0, 0, 128, 0, 0, 3, 0, face)
        if not bitmap or not bits.value or not font:
            return {}
        old_bitmap, old_font = select(dc, bitmap), select(dc, font)
        if not old_bitmap or not old_font:
            return {}
        actual = C.create_unicode_buffer(80)
        bind("GetTextFaceW", integer, handle, integer, W.LPWSTR)(dc, len(actual), actual)
        normalized = actual.value.casefold().replace(" ", "")
        localized = {"MS Gothic": "\uff2d\uff33\u30b4\u30b7\u30c3\u30af",
                     "MS PGothic": "\uff2d\uff33\uff30\u30b4\u30b7\u30c3\u30af"}
        if normalized not in (face.casefold().replace(" ", ""), localized[face]):
            return {}
        bind("SetTextColor", dword, handle, dword)(dc, 0xffffff)
        bind("SetBkMode", integer, handle, integer)(dc, 1)
        pixels = np.ctypeslib.as_array((C.c_ubyte * (image_width * image_height * 4)).from_address(bits.value))
        pixels = pixels.reshape(image_height, image_width, 4)
        out = defaultdict(dict)
        for code in range(65536):
            char = code.to_bytes(1 if code < 256 else 2, "big").decode("cp932", "ignore")
            if len(char) != 1 or not (char.isprintable() or char == "\u3000"):
                continue
            size = W.SIZE()
            if not extent(dc, char, 1, C.byref(size)) or not 1 <= size.cx <= pixel_size+1:
                continue
            pixels.fill(0)
            draw(dc, 4, 0, char, 1)
            flush()
            mask = pixels[:, :, :3].any(2)
            end = 4 + size.cx
            if mask[:, :4].any() or mask[:, end:].any() or mask[cell_height:].any():
                continue
            key = np.packbits(mask[:cell_height, 4:end].T, axis=1).tobytes()
            table = out[size.cx]
            if key not in table or "\uff01" <= char <= "\uff5e":
                table[key] = char
        return dict(out)
    finally:
        if old_font:
            select(dc, old_font)
        if old_bitmap:
            select(dc, old_bitmap)
        if font:
            delete(font)
        if bitmap:
            delete(bitmap)
        delete_dc(dc)


def exact_cells(ink, templates, *, left_bearing=4):
    """Only accept lines whose pixels fit a continuous chain of full cells."""
    columns = np.flatnonzero(ink.any(0))
    if not len(columns):
        return None
    first, last = int(columns[0]), int(columns[-1])
    packed = np.packbits(ink.T, axis=1).tobytes()
    stride = (ink.shape[0]+7)//8
    tails = {x: (0, ()) for x in range(last + 1, min(ink.shape[1], last + 16) + 1)}
    for left in range(last, -1, -1):
        matches = []
        for width, table in templates.items():
            tail = tails.get(left+width)
            if tail is None:
                continue
            ch = table.get(packed[stride*left:stride*(left+width)])
            if ch is None or ch.isspace() and (left <= first or left+width > last):
                continue
            matches.append((1 + tail[0], ((ch, left, width),) + tail[1]))
        if matches:
            tails[left] = min(matches)
    reads = {tails[x][1] for x in range(max(0, first-left_bearing), first+1) if x in tails}
    return next(iter(reads)) if len(reads) == 1 else None
