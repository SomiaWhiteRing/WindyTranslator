"""Native candidate enumeration for indexed images; Python validates and lays out each run."""
import ctypes as ct
from functools import lru_cache
from itertools import count
from pathlib import Path
import sys
import sysconfig
import weakref

import numpy as np

from core.utils import file_system


@lru_cache(maxsize=1)
def library():
    if sys.platform != "win32" or sysconfig.get_platform() != "win-amd64":
        return None
    override = file_system._picture_worker_resource_root
    root = Path(override or sys._MEIPASS) if override or getattr(sys, "frozen", False) else Path(__file__).resolve().parents[2]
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
    if hasattr(dll, "scan_spaced"):
        dll.scan_spaced.argtypes = [ptr, num, ptr, ptr, num, num, length]
        dll.scan_spaced.restype = ct.POINTER(num)
    if hasattr(dll, "scan_spaced_cached"):
        dll.scan_spaced_cached.argtypes = [ptr, num, ptr, ptr, num, num, ct.c_uint64, num, length]
        dll.scan_spaced_cached.restype = ct.POINTER(num)
    if hasattr(dll, "scan_repeated_rows"):
        dll.scan_repeated_rows.argtypes = [ptr, num, num, num, ptr, ptr, ptr]
        dll.scan_repeated_rows.restype = None
    if hasattr(dll, "scan_shadow_colors"):
        dll.scan_shadow_colors.argtypes = [ptr, num, num, ptr, num, num, num, num, length]
        dll.scan_shadow_colors.restype = ct.POINTER(num)
    if hasattr(dll, "scan_mixed_groups"):
        dll.scan_mixed_groups.argtypes = [ptr, ptr, ptr, num, num, ptr, num, length]
        dll.scan_mixed_groups.restype = ct.POINTER(num)
    if hasattr(dll, "scan_line_shapes"):
        dll.scan_prefix_font.argtypes = [ptr, ptr, num, ptr]
        dll.scan_prefix_font.restype = ptr
        dll.scan_prefix_font_free.argtypes = [ptr]
        dll.scan_prefix_font_free.restype = None
        dll.scan_line_shapes.argtypes = [ptr, num, num, ptr, num, num, num, num, ptr, length]
        dll.scan_line_shapes.restype = ct.POINTER(num)
    if hasattr(dll, "scan_stroke_row"):
        dll.scan_stroke_row.argtypes = [ptr, num, ptr, length]
        dll.scan_stroke_row.restype = ct.POINTER(num)
    if hasattr(dll, "scan_full_line"):
        dll.scan_full_font.argtypes = [ptr, ptr, ptr, ptr, ptr, num]
        dll.scan_full_font.restype = ptr
        dll.scan_full_font_free.argtypes = [ptr]
        dll.scan_full_font_free.restype = None
        dll.scan_full_line.argtypes = [ptr, num, ptr, num, num, length]
        dll.scan_full_line.restype = ct.POINTER(num)
    if hasattr(dll, "scan_fixed_line"):
        dll.scan_fixed_line.argtypes = [ptr, num, ptr, length]
        dll.scan_fixed_line.restype = ct.POINTER(num)
    if hasattr(dll, "scan_screened_fields"):
        dll.scan_screened_fields.argtypes = [ptr, num, num, num, ptr, length]
        dll.scan_screened_fields.restype = ct.POINTER(num)
    if hasattr(dll, "scan_qualified_anchors"):
        dll.scan_annotate_anchors.argtypes = [ptr, ptr, ptr, ptr, num]
        dll.scan_annotate_anchors.restype = num
        dll.scan_qualified_anchors.argtypes = [ptr, num, num, ptr, num, ptr, length]
        dll.scan_qualified_anchors.restype = ct.POINTER(num)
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


def prepare_anchor_font(bearings):
    if hasattr(bearings, "anchor_font_data"):
        return bearings.anchor_font_data
    masks, widths, anchors, shapes = [], [], [], []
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
        anchors.extend(key.tobytes().decode("utf-16-le") in bearings.anchor_keys for key in columns + 1)
        shapes.extend(shape for shape, keep in zip(group, clean) if keep)
    masks = np.concatenate(masks)
    widths = np.array(widths, np.uint8)
    anchors = np.array(anchors, np.uint8)
    bearings.anchor_font_data = masks, widths, anchors, tuple(shapes)
    return bearings.anchor_font_data


def _native_anchor(dll, bearings):
    if not hasattr(bearings, "native_trie"):
        masks, widths, anchors, shapes = prepare_anchor_font(bearings)
        trie = dll.scan_font(masks.ctypes.data, widths.ctypes.data, anchors.ctypes.data, len(widths))
        if not trie:
            raise MemoryError()
        bearings.native_shapes = tuple(shapes)
        weakref.finalize(bearings, dll.scan_font_free, trie)
        if hasattr(dll, "scan_annotate_anchors"):
            offsets = [0]
            entries, variants = [], []
            for is_exact, definitions in bearings.native_stroke_defs:
                variants.append(not is_exact)
                entries.extend(
                    (ord(ch), bearing, advance, penalty,
                     int(ch.isalnum()) + 2 * int("ぁ" <= ch <= "ヺ" or "一" <= ch <= "鿿" or "ｦ" <= ch <= "ﾟ"))
                    for ch, bearing, advance, penalty in definitions
                )
                offsets.append(len(entries))
            offsets = np.asarray(offsets, dtype=np.int32)
            entries = np.asarray(entries, dtype=np.int32)
            variants = np.asarray(variants, dtype=np.uint8)
            if not dll.scan_annotate_anchors(trie, offsets.ctypes.data, entries.ctypes.data,
                                             variants.ctypes.data, len(variants)):
                raise MemoryError()
        bearings.native_trie = trie
    return bearings.native_trie


def warm_anchor_font(bearings):
    dll = library()
    if dll is not None:
        _native_anchor(dll, bearings)


def anchor_rows(image, colors, bearings):
    if not len(colors) or not bearings.compact_strokes:
        return []
    dll = library()
    colors = np.asarray(colors, np.uint8)
    return rows(dll.scan_anchors, 4, image, colors.ctypes.data, len(colors), _native_anchor(dll, bearings))


def qualified_anchors(image, colors, bearings):
    if not len(colors) or not bearings.compact_strokes:
        return
    dll = library()
    image = np.ascontiguousarray(image)
    colors = np.asarray(colors, np.uint8)
    length = ct.c_int()
    data = dll.scan_qualified_anchors(image.ctypes.data, *image.shape, colors.ctypes.data,
                                      len(colors), _native_anchor(dll, bearings), ct.byref(length))
    if length.value < 0:
        raise MemoryError()
    if not length.value:
        return
    try:
        flat = np.ctypeslib.as_array(data, (length.value,)).tolist()
        pos = 0
        while pos < len(flat):
            fg, row, left, end, x, n = flat[pos:pos + 6]
            pos += 6
            glyphs = [
                (chr(flat[k]), *flat[k+1:k+6])
                for k in range(pos, pos + n, 6)
            ]
            pos += n
            yield fg, row, left, end, x, glyphs
    finally:
        dll.scan_free(data)


_row_tokens = count(1)


def spaced_row(width, strokes):
    dll = library()
    if dll is None or not hasattr(dll, "scan_spaced") or not strokes:
        return None
    offsets = np.empty(width + 1, dtype=np.int32)
    edges = []
    for left in range(width):
        offsets[left] = len(edges)
        for end, exact, definitions in strokes.get(left, ()):
            edges.extend((end, not exact, ord(ch), bearing, advance, penalty)
                         for ch, bearing, advance, penalty in definitions)
    offsets[width] = len(edges)
    return offsets, np.asarray(edges, dtype=np.int32), next(_row_tokens)


def spaced_path(columns, origin, row, allow_variant, *, absolute=False):
    offsets, edges, token = row
    if absolute:
        ink = columns
    else:
        ink = np.array(columns, dtype=np.int32)
        ink += origin
    dll = library()
    args = ink.ctypes.data, len(ink), offsets.ctypes.data, edges.ctypes.data, origin, allow_variant
    cached = getattr(dll, "scan_spaced_cached", None)
    rows = (
        result_rows(cached, 6, *args, token, len(offsets) - 1) if cached is not None
        else result_rows(dll.scan_spaced, 6, *args)
    )
    return [(chr(code), pen, left, end, advance, spaces)
            for code, pen, left, end, advance, spaces in rows]


def repeated_rows(fn, image, period):
    image = np.ascontiguousarray(image)
    clean = np.empty_like(image)
    valid = np.empty(len(image), bool)
    distinctive = np.empty_like(valid)
    fn(image.ctypes.data, *image.shape, period,
       clean.ctypes.data, valid.ctypes.data, distinctive.ctypes.data)
    return clean, valid, distinctive


def shadow_colors(fn, pixels, mask, visible):
    return [color for color, in result_rows(
        fn, 1, pixels.ctypes.data, *pixels.strides, mask.ctypes.data,
        *mask.strides, pixels.shape[1], visible,
    )]

def mixed_groups(fn, image, different, starts, symbol_columns):
    image = np.ascontiguousarray(image)
    different = np.ascontiguousarray(different)
    starts = np.ascontiguousarray(starts)
    symbols = np.asarray(tuple(symbol_columns), dtype=np.int32)
    rows = result_rows(fn, 5, image.ctypes.data, different.ctypes.data, starts.ctypes.data,
                       *image.shape, symbols.ctypes.data, len(symbols))
    groups = {}
    for y, left, right, start, stop in rows:
        if start < 0:
            parts = []
            groups.setdefault(y, []).append((left, right, parts, None))
        else:
            parts.append((start, stop))
    return groups

def prefix_font(dll, bearings):
    if not hasattr(bearings, "native_prefix_font"):
        groups = {}
        for key, starts in bearings.items():
            groups.setdefault(len(key), []).append((key, sum(1 << pos for pos in starts)))
        keys, origins = [], []
        for size, group in groups.items():
            shapes = np.frombuffer(b"".join(key for key, _ in group), np.uint8).reshape(-1, size)
            packed = np.packbits(shapes, axis=1, bitorder="little")
            padded = np.zeros((len(group), 8), np.uint8)
            padded[:, :packed.shape[1]] = packed
            encoded = padded.view("<u8").ravel()
            encoded |= np.uint64(size // 16) << np.uint64(48)
            keys.append(encoded)
            origins.extend(mask for _, mask in group)
        keys = np.concatenate(keys) if keys else np.empty(0, np.uint64)
        origins = np.asarray(origins, dtype=np.int32)
        columns = np.zeros(65536, np.uint8)
        for shapes in (bearings.strokes, bearings.icons):
            first = np.frombuffer(b"".join(glyph[:2] for glyph in shapes), dtype=">u2")
            columns[first] = columns[first << 1] = columns[first >> 1] = 1
        font = dll.scan_prefix_font(keys.ctypes.data, origins.ctypes.data, len(keys), columns.ctypes.data)
        if not font:
            raise MemoryError()
        bearings.native_prefix_font = font
        weakref.finalize(bearings, dll.scan_prefix_font_free, font)
    return bearings.native_prefix_font


def line_shapes(dll, pixels, mask, visible, bearings):
    return result_rows(dll.scan_line_shapes, 3, pixels.ctypes.data, *pixels.strides,
                       mask.ctypes.data, *mask.strides, pixels.shape[1], visible,
                       prefix_font(dll, bearings))

def full_font(dll, owner, source, native, choices):
    keys = [shape for shape in source if len(shape) <= 32]
    bits = b"".join(keys)
    widths = np.asarray([len(shape)//2 for shape in keys], dtype=np.uint8)
    offsets = [0]
    definitions = []
    for shape in keys:
        definitions.extend((ord(ch), bearing, advance, penalty)
                           for ch, bearing, advance, penalty in choices(tuple(source[shape])))
        offsets.append(len(definitions))
    offsets = np.asarray(offsets, dtype=np.int32)
    definitions = np.asarray(definitions, dtype=np.int32)
    variants = np.asarray([native is not None and shape not in native for shape in keys], dtype=np.uint8)
    font = dll.scan_full_font(ct.c_char_p(bits), widths.ctypes.data, offsets.ctypes.data,
                              definitions.ctypes.data, variants.ctypes.data, len(keys))
    if not font:
        raise MemoryError()
    weakref.finalize(owner, dll.scan_full_font_free, font)
    return font


def full_path(packed, width, font, compact, variant):
    return [(chr(code), pen, left, end, advance, spaces)
            for code, pen, left, end, advance, spaces in result_rows(
                library().scan_full_line, 6, ct.c_char_p(packed), width, font, compact, variant)]

def fixed_font(dll, bearings, table):
    source = {}
    for width, cells in table.items():
        entries = [(key, value) for key, value in cells.items() if value is not None]
        if not entries:
            continue
        glyphs = np.frombuffer(b"".join(mask for mask, _ in entries), np.uint8).reshape(-1, 16, width)
        packed = np.packbits(glyphs.transpose(0, 2, 1), axis=2)
        for key, (_, value) in zip(packed, entries):
            source[key.tobytes()] = ((value, 0, width, 0),)
    return full_font(dll, bearings, source, None, tuple)


def fixed_path(ink, font):
    packed = np.packbits(ink.T, axis=1).tobytes()
    return [(chr(char), x, advance) for char, x, advance in result_rows(
        library().scan_fixed_line, 3, ct.c_char_p(packed), ink.shape[1], font)]
