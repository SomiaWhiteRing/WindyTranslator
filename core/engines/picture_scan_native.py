"""Native candidate enumeration for indexed images; Python validates and lays out each run."""
import ctypes as ct
from functools import lru_cache
from pathlib import Path
import sys
import sysconfig
import weakref

import numpy as np


@lru_cache(maxsize=1)
def library():
    if sys.platform != "win32" or sysconfig.get_platform() != "win-amd64":
        return None
    root = Path(sys._MEIPASS) if getattr(sys, "frozen", False) else Path(__file__).resolve().parents[2]
    path = root / "modules/PictureScan/picture_scan.dll"
    try:
        dll = ct.CDLL(str(path))
    except OSError:
        return None
    ptr, num = ct.c_void_p, ct.c_int
    length = ct.POINTER(num)
    for name, args, result in (
        ("scan_font", [ptr, ptr, ptr, num], ptr),
        ("scan_font_free", [ptr], None),
        ("scan_free", [ptr], None),
        ("scan_cell_seeds", [ptr, ptr, ptr, num, num, num, ptr, num, length], ct.POINTER(num)),
        ("scan_styles", [ptr, num, ptr, ptr, ptr, num, ptr], num),
        ("scan_fields", [ptr, num, num, num, length], ct.POINTER(num)),
        ("scan_close", [ptr, num, num, ptr, num, length], ct.POINTER(num)),
        ("scan_anchors", [ptr, num, num, ptr, num, ptr, length], ct.POINTER(num)),
    ):
        fn = getattr(dll, name)
        fn.argtypes, fn.restype = args, result
    return dll


def rows(fn, width, image, *args):
    image = np.ascontiguousarray(image)
    return result_rows(fn, width, image.ctypes.data, *image.shape, *args)


def result_rows(fn, width, *args):
    length = ct.c_int()
    data = fn(*args, ct.byref(length))
    if length.value < 0:
        raise MemoryError()
    if not length.value:
        return []
    try:
        return np.ctypeslib.as_array(data, (length.value,)).reshape(-1, width).tolist()
    finally:
        library().scan_free(data)


def anchor_rows(image, colors, bearings):
    dll = library()
    if not len(colors) or not bearings.compact_strokes:
        return []
    if not hasattr(bearings, "native_trie"):
        masks, widths, anchors = [], [], []
        weights = 1 << np.arange(12, dtype=np.uint16)
        # Group shapes by width to convert the complete font in NumPy batches.
        grouped = {}
        for shape in bearings.compact_strokes:
            grouped.setdefault(len(shape)//2, []).append(shape)
        for width, group in grouped.items():
            if width > 16:
                continue
            bits = np.unpackbits(np.frombuffer(b"".join(group), np.uint8)).reshape(-1, width, 16)
            clean = ~(bits[:, :, :2].any((1, 2)) | bits[:, :, 14:].any((1, 2)))
            columns = (bits[clean, :, 2:14] @ weights).astype("<u2")
            masks.append(columns.ravel())
            widths.extend([width] * len(columns))
            anchors.extend(key.tobytes().decode("utf-16-le") in bearings.anchors for key in columns + 1)
        masks = np.concatenate(masks)
        widths = np.array(widths, np.uint8)
        anchors = np.array(anchors, np.uint8)
        trie = dll.scan_font(masks.ctypes.data, widths.ctypes.data, anchors.ctypes.data, len(widths))
        if not trie:
            raise MemoryError()
        bearings.native_trie = trie
        weakref.finalize(bearings, dll.scan_font_free, trie)
    colors = np.asarray(colors, np.uint8)
    return rows(dll.scan_anchors, 4, image, colors.ctypes.data, len(colors), bearings.native_trie)
