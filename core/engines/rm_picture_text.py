"""Exact 12 px RM200x picture text recognition and indexed-colour rendering."""

import json
import os
import re
import shutil
import stat
import struct
import sys
import tempfile
import unicodedata
import zlib
from bisect import bisect_left
from collections import Counter, defaultdict, deque
from concurrent.futures import ProcessPoolExecutor
from contextlib import ExitStack
from functools import cached_property, lru_cache
from io import BytesIO
from itertools import chain, groupby
from multiprocessing import current_process
from pathlib import Path
from threading import Lock
from time import monotonic
from zipfile import ZipFile

import ahocorasick
import numpy as np
from PIL import Image, ImageDraw, ImageFont, UnidentifiedImageError

from core.error_reports import ReportedPictureError
from core.engines import picture_scan_native as native_scan
from core.engines.rm_small_text import small_regions, small_strip
from core.engines.picture_blocks import (
    PictureLayoutError,
    PictureWidthError,
    format_block,
    resource_id,
)
from core.external.rtp_collection import RtpCollection
from core.utils.file_system import get_modules_path
from core.utils.message_widths import query_glyphs

FORMATS = {".png", ".bmp", ".xyz"}
GRAPHIC_FOLDERS = ("Picture", "Title", "Panorama")
COLOR = re.compile(r"\\C\[(1[0-9]|[0-9]|#[0-9A-Fa-f]{6})\]", re.IGNORECASE)


def load_image(data):
    if data.startswith(b"XYZ1"):
        if len(data) < 8:
            raise UnidentifiedImageError("incomplete XYZ header")
        width, height = struct.unpack_from("<HH", data, 4)
        if not width or not height:
            raise UnidentifiedImageError("empty XYZ image")
        raw = zlib.decompress(data[8:])
        if len(raw) < 768 + width * height:
            raise UnidentifiedImageError("incomplete XYZ palette or pixels")
        image = Image.frombytes("P", (width, height), raw[768:])
        image.putpalette(raw[:768])
        return image
    image = Image.open(BytesIO(data))
    image.load()
    return image


def _font_file(name):
    return str(Path(os.environ.get("WINDIR", "C:/Windows")) / "Fonts" / name)


_MS_MINCHO = 5


@lru_cache(maxsize=4)
def glyphs(index):
    if index == 3:
        # Two independently repeated Latin bitmap variants in RM2K captions.
        # Try them only after the ordinary font has failed the complete line.
        table = {w: dict(values) for w, values in glyphs(2).items()}
        for char, width, file, font_index in (
            ("z", 5, "msgothic.ttc", 2),
            ("2", 6, "msmincho.ttc", 1),
        ):
            if not Path(_font_file(file)).is_file():
                continue
            cell = Image.new("1", (width, 16))
            font = ImageFont.truetype(_font_file(file), 12, index=font_index)
            ImageDraw.Draw(cell).text((0, 1), char, font=font, fill=1)
            key = (np.asarray(cell) != 0).tobytes()
            table[width].setdefault(key, char)
        # A second historical Latin face uses a four-pixel advance and a
        # ten-row arc. Both halves must independently match, like other glyphs.
        arc = np.zeros((16, 4), bool)
        arc[np.arange(2, 12), [3, 2, 2, 1, 1, 1, 1, 2, 2, 3]] = True
        for char, mask in (("(", arc), (")", arc[:, ::-1])):
            table[4].setdefault(mask.tobytes(), char)
        return table
    font = (
        ImageFont.truetype(_font_file("msmincho.ttc"), 12, index=0)
        if index == _MS_MINCHO
        else ImageFont.truetype(_font_file("msgothic.ttc"), 12, index=index)
    )
    table = defaultdict(dict)
    for code in range(65536):
        try:
            char = code.to_bytes(1 if code < 256 else 2, "big").decode("cp932")
        except UnicodeDecodeError:
            continue
        if len(char) != 1 or not char.isprintable() and char != "　":
            continue
        width = round(font.getlength(char))
        if not 0 < width <= 16:
            continue
        cell = Image.new("1", (width, 16))
        ImageDraw.Draw(cell).text((0, 1), char, font=font, fill=1)
        key = (np.asarray(cell) != 0).tobytes()
        _add_glyph(table[width], key, char)
    return table


@lru_cache(maxsize=4096)
def _overhang(char):
    font = _proportional_font()
    if font.getbbox(char)[0] >= 0:
        return ()
    gutter = Image.new("1", (1, 16))
    ImageDraw.Draw(gutter).text((1, 1), char, fill=1, font=font)
    return tuple(np.flatnonzero(np.asarray(gutter)[:, 0]).tolist())


@lru_cache(maxsize=1)
def _proportional_font():
    return ImageFont.truetype(_font_file("msgothic.ttc"), 12, index=2)


def _add_glyph(table, key, char):
    existing = table.get(key, char)
    # CP932 fullwidth Latin capitals can be visually identical to Greek
    # and Cyrillic. Use the Japanese fullwidth Latin spelling in that case.
    if {existing, char} == {"―", "─"}:
        # CP932 horizontal bar and box-drawing rule share this 12px bitmap.
        # Prefer the punctuation spelling in textual lines; retain the ink.
        table[key] = "―"
    elif "Ａ" <= char <= "Ｚ" and not "Ａ" <= existing <= "Ｚ":
        table[key] = char
    else:
        # Bitmap-identical spellings share the first representative.
        table[key] = existing


def _source_fonts(game, encoding):
    # Existing pictures may be captures from either project font slot.
    # Historical RPG_RT bitmaps remain fallbacks for artwork made in the editor.
    codec = f"cp{encoding}"
    if str(encoding) == "65001":
        codes = (
            set(range(0x20, 0x530))
            | set(range(0x2000, 0x3400))
            | set(range(0x3400, 0xA000))
            | set(range(0xAC00, 0xD7A4))
            | set(range(0xFF01, 0xFFE7))
        )
        chars = {chr(c) for c in codes if chr(c).isprintable() or c == 0x3000}
    else:
        chars = set()
        for n in range(65536):
            ch = n.to_bytes(1 if n < 256 else 2, "big").decode(codec, errors="ignore")
            if len(ch) == 1 and (ch.isprintable() or ch == "　"):
                chars.add(ch)
    profiles = []
    for slot in (0, 1):
        table = defaultdict(dict)
        for char, (adv, x, y, w, h, bits) in query_glyphs(
            encoding, chars, game, slot=slot
        ).items():
            if not 0 < adv <= 16:
                continue
            yy, xx = np.where(
                np.frombuffer(bits.encode(), np.uint8).reshape(h, w) == 49
            )
            yy += 2 + y
            xx += x
            if len(xx) and (
                xx.min() < 0 or xx.max() >= adv or yy.min() < 0 or yy.max() >= 16
            ):
                continue
            if not len(xx) and char not in (" ", "　"):
                continue
            cell = np.zeros((16, adv), bool)
            cell[yy, xx] = True
            _add_glyph(table[adv], cell.tobytes(), char)
        if table not in profiles:
            profiles.append(table)
    return profiles


def decode_line(mask, index):
    natural = index == 4
    table = index if isinstance(index, dict) else glyphs(2 if natural else index)
    # Each state covers a complete suffix. Keep distinct parses rather than picking
    # the first approximate character. Blank advances have a canonical spelling.
    end = np.where(mask.any(axis=0))[0]
    if not len(end):
        return []
    # The final advance may extend into the right margin after its last ink.
    mask = np.pad(mask, ((0, 0), (0, 12)))
    limit = min(mask.shape[1], int(end[-1]) + 16)
    paths = {x: [] for x in range(int(end[-1]) + 1, limit + 1)}
    for x in range(int(end[-1]), -1, -1):
        found = []
        for width in sorted(table, reverse=True):
            stop = x + width
            if stop not in paths:
                continue
            cell = mask[:, x:stop]
            variants = [cell]
            if natural and paths[stop]:
                # The next glyph can paint the preceding cell's last column.
                # The previous glyph may own any subset of those same pixels.
                spill = _overhang(paths[stop][0][0])
                if any(not cell[y, -1] for y in spill):
                    continue
                for y in spill:
                    for prior in variants[:]:
                        cleared = prior.copy()
                        cleared[y, -1] = False
                        variants.append(cleared)
            chars = {table[width].get(v.tobytes()) for v in variants} - {None}
            if len(chars) != 1:
                continue
            char = chars.pop()
            if natural and x == 0 and _overhang(char):
                continue
            if not cell.any():
                # A bitmap records advances, not the encoding of invisible spaces.
                if not found:
                    found.append([(char, x, width), *paths[stop]])
                continue
            found.append([(char, x, width), *paths[stop]])
        # At the end of a bitmap, an ASCII stop and its fullwidth form can
        # differ solely in invisible trailing advance ("She is a HERO.").
        if len(found) > 1 and all(len(path) == 1 for path in found):
            compact = min(found, key=lambda path: path[0][2])
            code = ord(compact[0][0])
            if 0x21 <= code <= 0x7E and all(
                ord(path[0][0]) in (code, code + 0xFEE0) for path in found
            ):
                found = [compact]
        if len(found) == 1:
            paths[x] = found[0]
    result = paths.get(0)
    if natural and result:
        check = Image.new("1", (mask.shape[1], 16))
        ImageDraw.Draw(check).text(
            (0, 1), "".join(c for c, _, _ in result), font=_proportional_font(), fill=1
        )
        if not np.array_equal(np.asarray(check), mask):
            return None
    return result


def _rgb565(rgb):
    bits = np.array([5, 6, 5], dtype=np.uint8)
    value = rgb >> (8 - bits)
    return (value << (8 - bits)) | (value >> (2 * bits - 8))


def _system_name(game, encoding):
    path = game / "RPG_RT.ldb"
    if not path.exists():
        return ""

    def integer(stream):
        value = 0
        for byte in iter(lambda: stream.read(1), b""):
            value = (value << 7) | (byte[0] & 127)
            if byte[0] < 128:
                return value
        return 0

    def chunk(stream, wanted):
        while tag := integer(stream):
            length = integer(stream)
            if tag == wanted:
                return stream.read(length)
            stream.seek(length, 1)
        return b""

    with path.open("rb") as stream:
        if stream.read(integer(stream)) != b"LcfDataBase":
            return ""
        name = chunk(BytesIO(chunk(stream, 0x16)), 0x13)
    codec = "utf-8" if str(encoding) == "65001" else "cp" + str(encoding)
    return name.decode(codec, errors="replace").casefold()


class _SystemTables(list):
    @cached_property
    def packed(self):
        return np.ascontiguousarray(self, dtype=np.uint8)


def system_tables(game, encoding="932", *, window_tiles=None):
    default = _system_name(game, encoding)
    project = []
    systems = []
    folder = game / "System"
    if folder.is_dir():
        for path in sorted(folder.iterdir()):
            if path.suffix.lower() in FORMATS:
                try:
                    project.append(
                        (path.stem.casefold() == default, load_image(path.read_bytes()))
                    )
                except (OSError, ValueError, zlib.error):
                    continue
    rtp = Path(get_modules_path()) / "RTPCollection" / "rtp-content.zip"
    if rtp.exists():
        with RtpCollection(rtp) as collection:
            for entry, raw_name in collection.entries("2000"):
                if not entry["directory"] and raw_name.lower().replace(
                    b"\\", b"/"
                ).startswith(b"system/"):
                    systems.append(load_image(collection.read(entry)))
    elif (rtp.parent / "2000.zip").exists():
        with ZipFile(rtp.parent / "2000.zip") as archive:
            for name in archive.namelist():
                if (
                    name.lower().startswith("system/")
                    and Path(name).suffix.lower() in FORMATS
                ):
                    systems.append(load_image(archive.read(name)))
    systems = (
        [im for preferred, im in project if preferred]
        + systems
        + [im for preferred, im in project if not preferred]
    )
    tables = _SystemTables()
    seen = set()
    for system in systems:
        if system.width < 160 or system.height < 80:
            continue
        rgb = np.array(system.convert("RGB"))
        if window_tiles is not None:
            tile = rgb[:32, :32]
            if not any(np.array_equal(tile, known) for known in window_tiles):
                window_tiles.append(tile.copy())
        atlas = rgb[48:80, :160]
        for version in (atlas, _rgb565(atlas)):
            tiles = (
                version.reshape(2, 16, 10, 16, 3)
                .transpose(0, 2, 1, 3, 4)
                .reshape(20, 16, 16, 3)
            )
            key = tiles.tobytes()
            if key not in seen:
                seen.add(key)
                tables.append(tiles)
    return tables


def _region(a, x, top, right, nlines, profiles):
    """Recover every foreground and shadow pixel against a verified scanline background."""
    area = a[top : top + 16 * nlines, x:right]
    if area.shape != (16 * nlines, right - x) or area.shape[1] < 12:
        return None
    backgrounds = []
    for row in area:
        colors = np.bincount(row, minlength=256)
        backgrounds.append(colors.argmax())
    base = np.array(backgrounds, dtype=np.uint8)[:, None]
    different = area != base
    if not different.any() or different.mean() > 0.66:
        return None
    counts = Counter(area[different].tolist())
    for shadow in [None, *[c for c, _ in counts.most_common(3)]]:
        ink = different if shadow is None else different & (area != shadow)
        if shadow is not None:
            offset = np.zeros_like(ink)
            offset[1:, 1:] = ink[:-1, :-1]
            if not np.array_equal(different & ~ink, offset & ~ink):
                continue
        for index in profiles:
            lines = []
            for i in range(nlines):
                mask = ink[i * 16 : i * 16 + 16]
                parsed = decode_line(mask, index)
                if parsed is None:
                    break
                lines.append(parsed)
            else:
                while lines and not lines[-1]:
                    lines.pop()
                if any(lines):
                    # Prefer the actual text origin over an equivalent layout padded
                    # by several synthetic spaces (e.g. centred battle prompts).
                    leading = sum(
                        next((start for ch, start, _ in row if ch.strip()), 0)
                        for row in lines
                    )
                    return (int(ink.sum()), -leading), (
                        x,
                        top,
                        right,
                        nlines,
                        lines,
                        ink,
                        base,
                        shadow,
                        index,
                    )
    # Some captured windows tile the same parchment twice vertically.
    # Recover covered pixels only when the two clean halves agree everywhere
    # they overlap and each hidden pixel has an unobstructed counterpart.
    if nlines == 4:
        for color, _ in counts.most_common(6):
            ink = area == color
            other_ink = np.roll(ink, 32, axis=0)
            if (ink & other_ink).any():
                continue
            other = np.roll(area, 32, axis=0)
            if np.any((area != other) & ~(ink | other_ink)):
                continue
            clean = np.where(ink, other, area)
            for index in profiles:
                lines = [decode_line(ink[i : i + 16], index) for i in range(0, 64, 16)]
                if None not in lines and any(lines):
                    while not lines[-1]:
                        lines.pop()
                    return (int(ink.sum()), 0), (
                        x,
                        top,
                        right,
                        nlines,
                        lines,
                        ink,
                        clean,
                        None,
                        index,
                    )
    return None


def _patterned_strip(a, palette, left, right, profiles):
    """Read a caption over an indexed dither. Preserve the real, exposed pattern."""
    area = a[8:24, left:right]
    rgb = palette[area].astype(int)
    colors = np.unique(area)
    if not 2 <= len(colors) <= 48:
        return None
    masks = [area == c for c in colors]
    for component in (0, 1, 2):
        channel = rgb[:, :, component]
        for pivot in np.unique(channel)[1:]:
            masks.extend((channel >= pivot, channel < pivot))
    seen = set()
    for ink in masks:
        signature = ink.tobytes()
        if signature in seen or not ink.any() or ink[:1].any() or ink[14:].any():
            continue
        seen.add(signature)
        for index in profiles:
            line = decode_line(ink, index)
            if not line or not any(ch.strip() for ch, _, _ in line):
                continue
            offset = np.zeros_like(ink)
            offset[1:, 1:] = ink[:-1, :-1]
            shadow_mask = offset & ~ink
            shadow_colors = np.unique(area[shadow_mask])
            options = (
                [int(shadow_colors[0]), None] if len(shadow_colors) == 1 else [None]
            )
            for shadow in options:
                covered = ink if shadow is None else ink | shadow_mask
                clean = area.copy()
                for y, row in enumerate(area):
                    visible = np.flatnonzero(~covered[y])
                    if not len(visible):
                        break
                    bg = rgb[y, visible]
                    # Background dithering may use neighbouring palette shades.
                    # This check never relaxes the foreground glyph/colour match.
                    if np.ptp(bg, axis=0).max() > 24:
                        break
                    hidden = np.flatnonzero(covered[y])
                    if len(hidden):
                        nearest = np.abs(hidden[:, None] - visible).argmin(axis=1)
                        clean[y, hidden] = row[visible[nearest]]
                else:
                    return (int(ink.sum()), 0), (
                        left,
                        8,
                        right,
                        1,
                        [line],
                        ink,
                        clean,
                        shadow,
                        index,
                    )
    return None


def _system_window_line(a, palette, tiles, profiles, bearings):
    """Remove a stretched RM System background only on exact pixel evidence."""
    h, w = a.shape
    if h < 32 or w < 28:
        return
    xs = (2 * np.arange(8, w - 8) + 1) * 32 // (2 * w)
    ys = (2 * np.arange(8, h - 8) + 1) * 32 // (2 * h)
    inner = a[8:-8, 8:-8]
    for tile in tiles:
        if not np.array_equal(palette[inner[0]], tile[ys[0], xs]):
            continue
        clean = tile[ys[:, None], xs]
        different = (palette[inner] != clean).any(2)
        rows = np.flatnonzero(different.any(1))
        if not len(rows) or rows[-1] - rows[0] >= 16 or different[-1].any():
            continue
        low = max(0, int(rows[-1]) - 15)
        high = min(len(inner) - 16, int(rows[0]))
        for y in sorted(
            range(low, high + 1), key=lambda y: abs(2 * y + 16 - len(inner))
        ):
            area = inner[y : y + 16]
            marked = different[y : y + 16]
            for shade in np.unique(area[marked]):
                ink = marked & (area != shade)
                offset = np.zeros_like(ink)
                offset[1:, 1:] = ink[:-1, :-1]
                if not ink.any() or not np.array_equal(marked & ~ink, offset & ~ink):
                    continue
                start = 0
                for profile in profiles:
                    line = decode_line(ink, profile)
                    if line:
                        break
                else:
                    parsed = _spaced_line(ink, bearings.strokes)
                    if not parsed:
                        continue
                    start, line = parsed
                    profile = "spaced"
                background = area[:, start:].copy()
                hidden = marked[:, start:]
                target = clean[y : y + 16, start:]
                for color in np.unique(target[hidden], axis=0):
                    donors = inner[~different & (clean == color).all(2)]
                    if not len(donors) or not (donors == donors[0]).all():
                        break
                    background[hidden & (target == color).all(2)] = donors[0]
                else:
                    return (int(ink.sum()), 0), (
                        8 + start,
                        8 + y,
                        w - 8,
                        1,
                        [line],
                        ink[:, start:],
                        background,
                        int(shade),
                        profile,
                    )


def _bulleted_menu_lines(a, profiles):
    """Decode labels within a solid frame, keeping repeated list markers outside every box."""
    h, w = a.shape
    if h < 32 or w < 24:
        return
    for top in reversed(range(min(8, h - 1))):
        row = a[top]
        edge = row[w // 2]
        ends = np.flatnonzero(row != edge)
        lefts, rights = ends[ends < w // 2], ends[ends > w // 2]
        left = int(lefts[-1]) + 1 if len(lefts) else 0
        right = int(rights[0]) - 1 if len(rights) else w - 1
        if right - left < 20 or left > 8 or w - right > 9:
            continue
        # All four sides of the inner rectangle must be visible.
        for bottom in range(h - 1, max(top + 28, h - 9), -1):
            if (
                (a[bottom, left : right + 1] == edge).all()
                and (a[top : bottom + 1, [left, right]] == edge).all()
                and a[top + 1, w // 2] != edge
            ):
                break
        else:
            continue
        break
    else:
        return
    panel = a[top + 1 : bottom, left + 1 : right]
    bg = np.bincount(panel.ravel()).argmax()
    painted = panel != bg
    ys = np.flatnonzero(painted.any(1))
    bands = np.split(ys, np.flatnonzero(np.diff(ys) > 1) + 1)
    if len(bands) < 2:
        return
    marker = None
    labels = []
    for band in bands:
        if not 1 <= len(band) <= 16:
            return
        cols = np.flatnonzero(painted[band].any(0))
        gaps = np.flatnonzero(np.diff(cols) > 1)
        if not len(gaps):
            return
        cut = int(gaps[0]) + 1
        lo, hi = int(cols[0]), int(cols[cut - 1]) + 1
        mark = panel[band, lo:hi]
        mark = mark[(mark != bg).any(1)]
        if not (3 <= len(mark) <= 8 and 3 <= hi - lo <= 8):
            return
        if marker is None:
            # The first non-background pixel of the last row is cast shadow.
            # A bullet has a solid, symmetric silhouette; a repeated initial
            # letter by itself must not establish a marker column.
            shade = mark[-1, np.flatnonzero(mark[-1] != bg)[0]]
            dot = (mark != bg) & (mark != shade)
            dot = dot[dot.any(1)][:, dot.any(0)]
            if not dot.size or not (
                np.array_equal(dot, dot[::-1])
                and np.array_equal(dot, dot[:, ::-1])
                and dot[dot.shape[0] // 2].all()
            ):
                return
            marker = (lo, mark)
        elif lo != marker[0] or not np.array_equal(mark, marker[1]):
            return
        first = int(cols[cut]) + left + 1
        row_start, row_end = top + 1 + int(band[0]), top + 1 + int(band[-1])
        labels.append((first, left + 1 + hi, row_start, row_end))
    for first, marker_end, row_start, row_end in labels:
        for y in range(max(top + 1, row_end - 15), min(row_start, bottom - 16) + 1):
            for x in range(first, max(marker_end - 1, first - 6), -1):
                hit = _region(a, x, y, right, 1, profiles)
                if hit and np.all(hit[1][6] == bg):
                    region = hit[1]
                    bounds = [x, y, right, y + 16]
                    yield (
                        region,
                        a,
                        y,
                        y + 16,
                        0,
                        {"align": "left", "bounds": bounds},
                        bounds.copy(),
                        False,
                    )
                    break
            else:
                continue
            break


def _glyph_pixels(ink, line, start, width, spills):
    cell = ink[line * 16 : line * 16 + 16, start : start + width]
    following = spills.get(f"{line},{start + width}")
    if following:
        cell = cell.copy()
        cell[following, -1] = False
    yy, xx = np.where(cell)
    own = spills.get(f"{line},{start}")
    if own:
        yy = np.concatenate((yy, own))
        xx = np.concatenate((xx, np.full(len(own), -1)))
    return yy, xx


def _sample_styles(region, a, palette, tables):
    x, top, right, nlines, lines, ink, base, shadow, font_index = region
    spills = {}
    if font_index == 4:
        for li, line in enumerate(lines):
            for char, start, _ in line:
                rows = _overhang(char)
                if rows:
                    spills[f"{li},{start}"] = rows
    samples = []
    for li, line in enumerate(lines):
        for ch, start, width in line:
            yy, xx = _glyph_pixels(ink, li, start, width, spills)
            if len(yy):
                color = palette[a[top + li * 16 + yy, x + start + xx]]
                samples.append((li, start, yy, xx, color))

    # Pick ONE System graphic/precision for the complete region. A second
    # graphic reusing the same colour in another slot is not a conflict.
    # Indexed screenshots can perturb colours by one 5-bit channel step.
    # All ink samples must pass the bound; outlines still match bit-for-bit.
    selected, slots, best_rank = None, [None] * len(samples), None
    if isinstance(tables, _SystemTables) and tables and native_scan.library():
        if samples:
            coords = np.concatenate([((yy + 2) % 16) * 16 + (xx + 2) % 16
                                     for _, _, yy, xx, _ in samples]).astype(np.uint8)
            rgb = np.concatenate([colors for _, _, _, _, colors in samples])
            offsets = np.array([0, *(len(yy) for _, _, yy, _, _ in samples)], np.int32).cumsum(dtype=np.int32)
            votes = np.empty(len(samples), np.int32)
            selected = native_scan.library().scan_styles(tables.packed.ctypes.data, len(tables),
                        coords.ctypes.data, rgb.ctypes.data, offsets.ctypes.data, len(samples), votes.ctypes.data)
            if selected < 0:
                raise MemoryError()
            slots = [slot if slot >= 0 else None for slot in votes.tolist()]
        else:
            selected = 0
    else:
        for atlas_id, table in enumerate(tables):
            chosen = []
            covered = exact = total_error = 0
            for _, _, yy, xx, colors in samples:
                delta = np.abs(
                    table[:, (yy + 2) % 16, (xx + 2) % 16].astype(np.int16) - colors
                )
                maxima = delta.max(axis=(1, 2))
                valid = np.flatnonzero(maxima <= 8)
                if not len(valid):
                    chosen.append(None)
                    continue
                errors = delta[valid].sum(axis=(1, 2))
                nearest = valid[errors == errors.min()]
                slot = int(nearest[0])
                if len(nearest) > 1:
                    observed = table[nearest][:, (yy + 2) % 16, (xx + 2) % 16]
                    if not np.all(observed == observed[0]):
                        # A tie between distinguishable colours supplies no slot ID.
                        chosen.append(None)
                        continue
                chosen.append(slot)
                covered += len(yy)
                exact += int((delta[slot] == 0).all(axis=1).sum())
                total_error += int(errors.min())
            rank = (covered, exact, -total_error)
            if best_rank is None or rank > best_rank:
                selected, slots, best_rank = atlas_id, chosen, rank
    markers = {}
    custom = {}
    groups = []

    for i, (li, start, yy, xx, colors) in enumerate(samples):
        if slots[i] is not None:
            # Equal-colour slots within the chosen atlas use the first number.
            markers[li, start] = str(slots[i])
            continue
        obs = {
            (int(y + 2) % 16, int(k + 2) % 16): tuple(rgb.tolist())
            for y, k, rgb in zip(yy, xx, colors)
        }
        for known, positions in groups:
            if not set(known.values()).isdisjoint(obs.values()) and all(
                known.get(point, value) == value for point, value in obs.items()
            ):
                known.update(obs)
                positions.append((li, start))
                break
        else:
            groups.append((obs, [(li, start)]))
    for pending, run in groups:
        colors = np.array(list(pending.values()), dtype=np.uint8)
        coords = np.array(list(pending))
        axis = np.arange(16)
        distance = (abs(axis[:, None, None] - coords[:, 0]) * 16
                    + abs(axis[None, :, None] - coords[:, 1]))
        fill = colors[distance.argmin(axis=2)]
        key = "#" + bytes(colors[0]).hex().upper()
        while key in custom and custom[key] != fill.tobytes().hex():
            key = f"#{(int(key[1:], 16) + 1) % 0x1000000:06X}"
        custom[key] = fill.tobytes().hex()
        for where in run:
            markers[where] = key
    active = "0"
    text = []
    for li, line in enumerate(lines):
        parts = []
        for ch, start, width in line:
            style = markers.get((li, start))
            if style is not None and style != active:
                parts.append(f"\\C[{style}]")
                active = style
            parts.append(ch.replace("\\", "\\\\"))
        text.append("".join(parts))
    result = {
        "text": "\n".join(text),
        "x": x,
        "y": top,
        "width": right - x,
        "height": 16 * nlines,
        "background": zlib.compress(base.tobytes()).hex(),
        "shadow": shadow,
        "spills": spills,
        "advances": [[width for _, _, width in line] for line in lines],
        "ink": zlib.compress(np.packbits(ink).tobytes()).hex(),
        "ink_palette": zlib.compress(
            a[top : top + ink.shape[0], x:right][ink].tobytes()
        ).hex(),
        "styles": custom,
        "atlas": selected,
    }
    if font_index == "anchored" and shadow is not None:
        actual = ~ink & (a[top:top+len(ink), x:right] == shadow) & (base != shadow)
        result["source_shadow"] = zlib.compress(np.packbits(actual).tobytes()).hex()
    elif font_index == "spaced" and shadow is not None:
        actual = a[top : top + 16, x:right] == shadow
        result["source_shadow"] = zlib.compress(np.packbits(actual).tobytes()).hex()
    elif shadow is not None:
        # Dithered shadows can use several palette indices for the same
        # stroke. Keep their original samples just as we do for the ink.
        visible = ink[:-1, :-1] & ~ink[1:, 1:]
        samples = a[top + 1 : top + ink.shape[0], x + 1 : right][visible]
        if np.any(samples != shadow):
            shades = np.full(ink.shape, shadow, dtype=np.uint8)
            shades[:-1, :-1][visible] = samples
            result["shadow_palette"] = zlib.compress(shades[ink].tobytes()).hex()
    return result


def _indexed(image):
    if image.mode == "P":
        return image
    if image.mode not in ("RGB", "L", "RGBA") or image.getcolors(256) is None:
        return None
    # Assign one index per actual colour, including distinct alpha values.
    rgba = np.array(image.convert("RGBA"))
    values, inverse = np.unique(rgba.reshape(-1, 4), axis=0, return_inverse=True)
    indexed = Image.frombytes("P", image.size, inverse.astype(np.uint8).tobytes())
    indexed.putpalette(values[:, :3].tobytes())
    if image.mode == "RGBA":
        indexed.info["transparency"] = values[:, 3].tobytes()
    return indexed


class _GlyphBearings(defaultdict):
    """Prefix index and compatible fixed-grid glyphs for mixed-font runs."""

    @cached_property
    def compact_strokes(self):
        # Some proportional bitmap exports omit a blank column, or collapse
        # adjacent identical columns. Every distinct stroke is preserved.
        variants = defaultdict(set)
        for packed, definitions in self.strokes.items():
            for i in range(2, len(packed) - 2, 2):
                if packed[i:i + 2] in (b"\0\0", packed[i-2:i], packed[i+2:i+4]):
                    key = packed[:i] + packed[i + 2:]
                    if key not in self.strokes:
                        variants[key].update((ch, left, advance - 1)
                                             for ch, left, advance in definitions)
        compact = {key: values for key, values in variants.items()
                   if len({v[0] for v in values}) == 1}
        return compact | self.strokes

    @cached_property
    def bridge_strokes(self):
        # A cropped sprite can lose its first or last bitmap column. Only
        # use an exact, unique remainder between independently matched text.
        clipped = defaultdict(set)
        for packed, definitions in self.strokes.items():
            if len(packed) < 16:
                continue
            for left, right in ((1, 0), (0, 1)):
                key = packed[2*left:len(packed)-2*right]
                if key.startswith(b"\0\0") or key.endswith(b"\0\0"):
                    continue
                clipped[key].update((ch, bearing, advance-1) for ch, bearing, advance in definitions)
            # Integer stretching of runs of identical bitmap columns can
            # move an endpoint by one pixel while preserving the width.
            columns = np.frombuffer(packed, np.uint16)
            starts = np.r_[0, np.flatnonzero(columns[1:] != columns[:-1]) + 1]
            if len(starts) == 3 and columns[0] == columns[-1]:
                counts = np.diff(np.r_[starts, len(columns)])
                for shift in (-1, 1):
                    lengths = counts + [shift, -2*shift, shift]
                    if lengths.min() <= 0:
                        continue
                    resized = np.repeat(columns[starts], lengths)
                    shape = np.unpackbits(resized.view(np.uint8)).reshape(-1, 16)
                    for dy in (-1, 0, 1):
                        if dy and shape[:, 0 if dy < 0 else -1].any():
                            continue
                        key = np.packbits(np.roll(shape, dy, axis=1)).tobytes()
                        clipped[key].update(definitions)
        extra = {key: values for key, values in clipped.items() if len({v[0] for v in values}) == 1}
        return extra | self.shifted_strokes | self.compact_strokes

    @cached_property
    def anchors(self):
        index = ahocorasick.Automaton()
        weights = 1 << np.arange(12, dtype=np.uint16)
        for packed, definitions in self.strokes.items():
            shape = np.unpackbits(np.frombuffer(packed, np.uint8)).reshape(-1, 16)
            if (len(shape) < 4 or shape.sum() < 10 or shape[:, :2].any()
                    or shape[:, 14:].any() or not any(ch.isalnum() for ch, _, _ in definitions)):
                continue
            key = (shape[:, 2:14] @ weights + 1).astype("<u2").tobytes().decode("utf-16-le")
            index.add_word(key, len(key))
        index.make_automaton()
        return index

    def tracked_line(self, ink):
        line = _spaced_line(ink, self.strokes)
        if line:
            return line
        mixed = _spaced_line(ink, self.shifted_strokes, native=self.strokes)
        if mixed:
            for dy in (-1, 1):
                if not ink[0 if dy < 0 else -1].any() and _spaced_line(
                    np.roll(ink, dy, axis=0), self.strokes
                ):
                    return None
        if mixed or not self.icons:
            return mixed
        return _spaced_line(ink, self.icon_strokes)

    @cached_property
    def icon_strokes(self):
        return self.icons | self.strokes

    @cached_property
    def shifted_strokes(self):
        # Some pictures mix glyphs with a one-pixel baseline difference.
        # A shift is allowed only if it preserves the entire bitmap.
        shifted = {}
        for bits, variants in self.strokes.items():
            mask = np.unpackbits(np.frombuffer(bits, np.uint8)).reshape(-1, 16)
            for dy in (-1, 1):
                if mask[:, 0 if dy < 0 else -1].any():
                    continue
                key = np.packbits(np.roll(mask, dy, axis=1)).tobytes()
                if key not in self.strokes:
                    shifted.setdefault(key, set()).update(variants)
        shifted.update(self.strokes)
        return shifted

    @cached_property
    def overprints(self):
        """Index both paint orders of distinct standard masks for the same character."""
        by_char = defaultdict(list)
        for shape, variants in self.strokes.items():
            for char, bearing, advance in variants:
                by_char[char].append((shape, bearing, advance))
        index = defaultdict(list)
        for char, variants in by_char.items():
            if len(variants) < 2:
                continue
            layers = []
            for shape, bearing, advance in variants:
                bits = np.frombuffer(shape, np.uint8).reshape(-1, 2)
                mask = np.unpackbits(bits, axis=1).T
                ink = np.zeros((16, 17), dtype=bool)
                ink[:, bearing : bearing + len(bits)] = mask
                shadow = np.zeros_like(ink)
                shadow[1:, 1:] = ink[:-1, :-1]
                layers.append((ink, shadow, advance))
            for lower, lower_shadow, _ in layers:
                for upper, upper_shadow, advance in layers:
                    if np.array_equal(lower, upper):
                        continue
                    ink = upper | (lower & ~upper_shadow)
                    shadow = (lower_shadow | upper_shadow) & ~ink
                    cols = np.flatnonzero(ink.any(0))
                    first, end = int(cols[0]), int(cols[-1]) + 1
                    # Shadows from the lower glyph can outlast the final ink.
                    right = int(np.flatnonzero((ink | shadow).any(0))[-1]) + 1
                    shape = np.packbits(ink[:, first:end].T, axis=1).tobytes()
                    shade = np.packbits(shadow[:, first:right].T, axis=1).tobytes()
                    entry = (shade, (char, first, advance))
                    if entry not in index[shape]:
                        index[shape].append(entry)
        return index


def _first_bearings(profiles, game=None):
    # An exact prefix of the first inked glyph suggests possible pen origins.
    # Leave the last column out because proportional glyphs can overhang it.
    bearings = _GlyphBearings(set)
    bearings.icons = {}
    if game is not None:
        exfont = next((p for p in game.iterdir() if p.name.casefold() == "exfont.png"), None)
        data = exfont.read_bytes() if exfont else None
        if data is None and os.name == "nt" and (game / "RPG_RT.exe").is_file():
            import win32api
            import pywintypes

            try:
                module = win32api.LoadLibraryEx(str(game / "RPG_RT.exe"), 0, 2)
                try:
                    data = win32api.LoadResource(module, 2, "EXFONT")
                finally:
                    win32api.FreeLibrary(module)
            except pywintypes.error:
                pass
        if data:
            try:
                sheet = np.asarray(load_image(data).convert("L"))
            except (OSError, ValueError):
                sheet = None
            if sheet is not None and sheet.shape == (48, 156) and len(np.unique(sheet)) == 2:
                for y in range(0, 48, 12):
                    for x in range(0, 156, 12):
                        icon = sheet[y:y+12, x:x+12] != sheet[0, 0]
                        cols = np.flatnonzero(icon.any(0))
                        if len(cols) < 4:
                            continue
                        for top in range(5):
                            cell = np.zeros((16, 12), bool)
                            cell[top:top+12] = icon
                            bits = np.packbits(cell[:, cols[0]:cols[-1]+1].T, axis=1).tobytes()
                            bearings.icons[bits] = {("\ufffc", int(cols[0]), 12)}
    bearings.mixed = defaultdict(dict)
    bearings.strokes = defaultdict(set)
    for profile in profiles:
        table = (
            profile
            if isinstance(profile, dict)
            else glyphs(2 if profile == 4 else profile)
        )
        for width, cells in table.items():
            for bits, char in cells.items():
                if width in (6, 12):
                    merged = bearings.mixed[width]
                    if bits not in merged:
                        merged[bits] = char
                    elif merged[bits] != char:
                        merged[bits] = None
                if not char or not char.strip():
                    continue
                cell = np.frombuffer(bits, np.uint8).reshape(16, width)
                columns = np.flatnonzero(cell.any(axis=0))
                if not len(columns):
                    continue
                first = columns[0]
                last = columns[-1] + 1
                shape = np.packbits(cell[:, first:last].T, axis=1).tobytes()
                bearings.strokes[shape].add((char, int(first), width))
                length = min(3, max(1, width - first - 1))
                bearings[cell[:, first : first + length].tobytes()].add(int(first))
                if width == 6 and char in "0123456789":
                    # Score counters can centre proportional digit bitmaps in
                    # equal-width cells. Retain all strokes and the baseline.
                    last = columns[-1] + 1
                    start = (width - (last - first)) // 2
                    centered = np.zeros_like(cell)
                    centered[:, start : start + last - first] = cell[:, first:last]
                    key = centered.tobytes()
                    if key not in merged or merged[key] == char:
                        merged[key] = char
                    else:
                        merged[key] = None
                    size = min(3, max(1, width - start - 1))
                    bearings[centered[:, start : start + size].tobytes()].add(
                        int(start)
                    )
    return bearings


def _match_free_line(
    area, different, first, end, profiles, bearings, visible_bottom, *, isolated=False
):
    mask = different[:, first:end]
    if not 4 <= np.count_nonzero(mask.any(axis=1)) <= 14:
        return None
    pixels = area[:, first:end]
    shadows = np.unique(pixels[mask]) if visible_bottom < 16 else [pixels[mask][-1]]
    for shadow in (None, *map(int, shadows)):
        ink = mask if shadow is None else mask & (pixels != shadow)
        if shadow is not None:
            offset = np.zeros_like(ink)
            offset[1:, 1:] = ink[:-1, :-1]
            offset[visible_bottom:] = False
            if not np.array_equal(mask & ~ink, offset & ~ink):
                # A 12px paint surface clips the cast shadow at its lower
                # edge. Only accept this alternate surface when the entire
                # observed layer matches its exact clipping geometry.
                if ink[:2].any() or ink[14:].any():
                    continue
                offset[14:] = False
                if not np.array_equal(mask & ~ink, offset & ~ink):
                    continue
        origins = set()
        for length in range(1, min(3, ink.shape[1]) + 1):
            origins.update(bearings.get(ink[:, :length].tobytes(), ()))
        for bearing in sorted(origins):
            start = first - bearing
            if start < 0 or (not isolated and different[:, start:first].any()):
                continue
            cell = np.pad(ink, ((0, 0), (bearing, 0)))
            for profile in profiles:
                line = decode_line(cell, profile)
                if not line:
                    continue
                advance = line[-1][1] + line[-1][2]
                stop = min(area.shape[1], max(end, start + advance))
                if isolated or not different[:, end:stop].any():
                    cell = np.pad(cell, ((0, 0), (0, stop - end)))
                    return start, stop, line, cell, shadow, profile
        # The same glyphs can be painted with proportional tracking or with
        # a different face for individual characters. Keep the shadow test
        # above and require a complete tiling, including punctuation.
        if shadow is not None and ink.any():
            parsed = bearings.tracked_line(ink)
            if parsed:
                origin, line = parsed
                return first + origin, end, line, ink[:, origin:], shadow, "tracked"
    return None


class _ImageLineMatcher:
    """Reuse exact candidates across layout, palette and font passes on one image."""

    def __init__(self, profiles, bearings):
        self.profiles = profiles
        self.bearings = bearings
        self.results = {}

    def match(self, area, different, first, end, visible_bottom, *, isolated=False):
        # A source cell advances at most 16 px. Match and margin checks see
        # only this run and the adjacent bearings, even on a different panel.
        key = (first, end, area.shape, area.dtype.str, visible_bottom, isolated,
               area[:, first:end].tobytes(),
               different[:, max(0, first-16):end+16].tobytes())
        if key in self.results:
            result = self.results[key]
            if result is None or result[-1] is not self.bearings.mixed or self.profiles[-1] is self.bearings.mixed:
                return result
        result = _match_free_line(area, different, first, end, self.profiles,
                                  self.bearings, visible_bottom, isolated=isolated)
        self.results[key] = result
        return result


def _single_line(a, matcher, band):
    """Decode one whole line, including all the unexplained ink on this canvas."""
    h, w = a.shape
    first_y, last_y, first_x, last_x = band
    margin = 15
    padded = np.pad(a, ((margin, margin), (0, 0)))
    for origin in range(last_y - 15, first_y + 1):
        top = origin + margin
        area = padded[top : top + 16]
        # The clean top and bottom margins locate the panel's actual side borders.
        cuts = (
            np.flatnonzero(
                (area[0, 1:] != area[0, :-1]) | (area[-1, 1:] != area[-1, :-1])
            )
            + 1
        )
        left = int(max((x for x in cuts if x <= first_x), default=0))
        right = int(min((x for x in cuts if x > last_x), default=w))
        if np.any((cuts > first_x) & (cuts <= last_x)):
            continue
        panel = area[:, left:right]
        transitions = np.flatnonzero((panel[:, 1:] != panel[:, :-1]).any(axis=0)) + 1
        gaps = np.r_[0, transitions, right - left]
        col = int(gaps[np.diff(gaps).argmax()])
        base = panel[:, col : col + 1]
        different = panel != base
        columns = np.flatnonzero(different.any(axis=0))
        if not len(columns):
            continue
        matched = matcher.match(
            panel,
            different,
            int(columns[0]),
            int(columns[-1]) + 1,
            h - origin,
        )
        if matched:
            start, stop, line, ink, shadow, profile = matched
            ink = np.pad(ink, ((0, 0), (0, panel.shape[1] - stop)))
            region = (left + start, top, right, 1, [line], ink, base, shadow, profile)
            return region, padded, max(0, origin), min(h, origin + 16), margin
    return None


def _profiles(engine_fonts):
    return (
        *engine_fonts,
        *((0, 2, 3, 4) if Path(_font_file("msgothic.ttc")).is_file() else ()),
        *((_MS_MINCHO,) if Path(_font_file("msmincho.ttc")).is_file() else ()),
    )


def _field_candidates(a, period):
    h, w = a.shape
    changes = a[:, period:] != a[:, :-period]
    cumulative = np.pad(changes.cumsum(0, dtype=np.int32), ((1, 0), (0, 0)))
    for y in range(h - 15):
        edges = cumulative[y + 16] != cumulative[y]
        if not edges.any():
            continue
        cuts = np.r_[0, np.flatnonzero(changes[y] | changes[y + 15]) + period, w]
        for i in np.flatnonzero(np.diff(cuts) >= 6):
            left, right = map(int, cuts[i : i + 2])
            columns = np.flatnonzero(edges[left : right - period]) + left + period
            if len(columns) < 2:
                continue
            gutters = np.r_[left, columns, right]
            widest = np.diff(gutters).argmax()
            if gutters[widest + 1] - gutters[widest] < period * 2:
                continue
            panel = a[y : y + 16, left:right]
            base = a[y : y + 16, gutters[widest] : gutters[widest] + 1]
            if period == 2:
                pair = a[y : y + 16, gutters[widest] : gutters[widest] + 2]
                if np.array_equal(pair[:, 0], pair[:, 1]):
                    continue
                base = pair[:, (np.arange(left, right) - gutters[widest]) % 2]
            different = panel != base
            xs = np.flatnonzero(different.any(0))
            groups = np.split(xs, np.flatnonzero(np.diff(xs) > 13) + 1)
            for j, group in enumerate(groups):
                if len(group) < 2:
                    continue
                first, end = int(group[0]), int(group[-1] + 1)
                lo = (
                    left if j == 0 else left + (int(groups[j - 1][-1]) + 1 + first) // 2
                )
                hi = (
                    right
                    if j + 1 == len(groups)
                    else left + (end + int(groups[j + 1][0])) // 2
                )
                yield y, left, right, int(gutters[widest]), first, end, lo, hi


def _picture_fields(
    a, matcher, occupied, period=1, column_hints=None, crowded=None
):
    """Find complete glyph runs inside a flat or horizontally shaded panel."""
    h, w = a.shape
    if h < 16 or w < 6:
        return []
    dll = native_scan.library() if a.dtype == np.uint8 else None
    candidates = (native_scan.rows(dll.scan_fields, 8, a, period) if dll else
                  _field_candidates(a, period))
    hits = []
    last = None
    for y, left, right, origin, first, end, lo, hi in candidates:
        if last != (y, left, right):
            last = y, left, right
            panel = a[y:y+16, left:right]
            base = a[y:y+16, origin:origin+period]
            if period == 2:
                base = base[:, (np.arange(left, right) - origin) % 2]
            different = panel != base
        found = matcher.match(
            panel, different, first, end, 16
        )
        if not found:
            continue
        start, stop, line, ink, shadow, profile = found
        # A lone stroke in a portrait or border is weak evidence for a label.
        if len(line) == 1 and (not line[0][0].isalnum() or ink.sum() < 12):
            continue
        x = left + start
        region = (
            x,
            y,
            left + stop,
            1,
            [line],
            ink,
            base if period == 1 else base[:, start:stop],
            shadow,
            profile,
        )
        hits.append(
            (
                int(ink.sum()),
                region,
                min(lo, x),
                max(hi, left + stop),
                left,
                right,
            )
        )
    fields = []
    for _, region, lo, hi, left, right in sorted(hits, key=lambda h: -h[0]):
        x, y, stop = region[:3]
        if any(
            cx < stop and x < cr and cy < y + 16 and y < cb
            for cx, cy, cr, cb in occupied
        ):
            if crowded is not None:
                ys = np.flatnonzero(region[5].any(1))
                first = y + int(ys[0])
                last = y + int(ys[-1]) + 1 + int(region[7] is not None)
                if not any(
                    cx < stop and x < cr and cy < last and first < cb
                    for cx, cy, cr, cb in occupied
                ):
                    crowded.append((region, first, last))
            continue
        occupied.append((x, y, stop, y + 16))
        fields.append((region, lo, hi, left, right))
    origins = Counter((field[3], field[4], field[0][0]) for field in fields)
    if column_hints is not None:
        for column, count in origins.items():
            if count >= 2:
                column_hints.add(column)
    separated = []
    price_edges = Counter()
    for region, *_ in fields:
        x, _, _, _, (line,), *_ = region
        if re.fullmatch(r"[0-9０-９]+[^\d\s]{1,2}", "".join(ch for ch, _, _ in line)):
            price_edges[x + sum(width for _, _, width in line)] += 1
    for region, lo, hi, left, right in fields:
        x, y, stop, _, (line,), ink, base, shadow, profile = region
        # A word after a blank advance can be the start of the next table
        # column. Require that same pen origin independently on other rows.
        cuts = [
            i
            for i in range(1, len(line))
            if not line[i - 1][0].strip()
            and line[i][0].strip()
            and (
                origins[left, right, x + line[i][1]] >= 2
                or column_hints is not None
                and (left, right, x + line[i][1]) in column_hints
            )
        ]
        value = "".join(ch for ch, _, _ in line)
        amount = re.search(r"[0-9０-９]+[^\d\s]{1,2}$", value)
        if amount and amount.start() and any(
            price_edges.get(edge, 0) >= 2
            for edge in range(x + sum(g[2] for g in line) - 1, x + sum(g[2] for g in line) + 2)
        ):
            cuts = sorted(set([*cuts, amount.start()]))
        if not cuts:
            separated.append((region, lo, hi, left, right))
            continue
        occupied.remove((x, y, stop, y + 16))
        for i, j in zip([0, *cuts], [*cuts, len(line)]):
            part = line[i:j]
            while part and not part[-1][0].strip():
                part = part[:-1]
            if not part:
                continue
            start = part[0][1]
            end = min(stop - x, part[-1][1] + part[-1][2] + int(shadow is not None))
            sub = (
                x + start,
                y,
                x + end,
                1,
                [[(ch, dx - start, w) for ch, dx, w in part]],
                ink[:, start:end],
                base if base.shape[1] == 1 else base[:, start:end],
                shadow,
                profile,
            )
            separated.append(
                (
                    sub,
                    lo if i == 0 else x + start,
                    hi if j == len(line) else x + line[j][1],
                    left,
                    right,
                )
            )
            occupied.append((x + start, y, x + end, y + 16))
    joined = []
    for field in sorted(separated, key=lambda field: (field[0][1], field[0][0])):
        region, lo, hi, left, right = field
        x, y, stop, _, (line,), ink, base, shadow, font = region
        if joined:
            previous, prev_lo, _, pl, pr = joined[-1]
            px, py, pend, _, (pline,), pink, pbase, pshadow, pfont = previous
            gap = x - px - sum(g[2] for g in pline)
            # Keep a representable interior space unless other rows establish
            # an independent column at that pen origin.
            if (
                py == y
                and (pl, pr) == (left, right)
                and 0 < gap <= 24
                and font != "tracked"
                and pshadow == shadow
                and (pfont is font or isinstance(font, int) and pfont == font)
                and origins[left, right, x] < 2
                and not (column_hints and (left, right, x) in column_hints)
            ):
                background = pbase[
                    :, np.arange(stop - px) % min(period, pbase.shape[1])
                ]
                mask = np.zeros((16, stop - px), bool)
                mask[:, : pend - px] = pink
                mask[:, x - px :] = ink
                marked = mask.copy()
                if shadow is not None:
                    marked[1:, 1:] |= mask[:-1, :-1]
                if np.array_equal(a[y : y + 16, px:stop] != background, marked):
                    parsed = decode_line(mask, font)
                    if parsed:
                        occupied.remove((px, y, pend, y + 16))
                        occupied.remove((x, y, stop, y + 16))
                        occupied.append((px, y, stop, y + 16))
                        joined[-1] = (
                            (px, y, stop, 1, [parsed], mask, background, shadow, font),
                            prev_lo,
                            hi,
                            left,
                            right,
                        )
                        continue
        joined.append(field)
    return joined


def _field_alignment(measures, index):
    l, mid, r, y, left, right = measures[index]
    votes = [0, 0, 0]
    for j, (ol, om, orr, oy, pl, pr) in enumerate(measures):
        if (
            j == index
            or oy == y
            or abs(oy - y) > 80
            or abs(pl - left) > 2
            or abs(pr - right) > 2
        ):
            continue
        # Equal-width copies carry no alignment evidence.
        if abs((r - l) - (orr - ol)) <= 2:
            continue
        for k, agrees in enumerate(
            (abs(ol - l) <= 1, abs(om - mid) <= 2, abs(orr - r) <= 1)
        ):
            votes[k] += agrees
    winner = votes.index(max(votes))
    certain = max(votes) > 0 and votes.count(max(votes)) == 1
    return winner, certain


def _field_layouts(a, fields, occupied):
    # Compare pen origins and advances, never the shadow or the ink bounding box.
    measures = []
    for region, _, _, left, right in fields:
        x = region[0]
        width = sum(c[2] for c in region[4][0])
        measures.append((x, 2 * x + width, x + width, region[1], left, right))
    for index, (region, lo, hi, left, right) in enumerate(fields):
        x, y, stop = region[:3]
        l, mid, r = measures[index][:3]
        for cx, cy, cr, cb in occupied:
            if cy < y + 16 and y < cb:
                if cr <= x:
                    lo = max(lo, cr)
                if cx >= stop:
                    hi = min(hi, cx)
        winner, certain = _field_alignment(measures, index)
        if not certain:
            # A symmetric panel or an anchored left margin can break a tie.
            if abs(mid - left - right) <= 2 and (x - left) >= 3:
                winner = 1
            else:
                winner = 0
        if winner == 1:
            room = min(mid - 2 * lo, 2 * hi - mid)
            l = max(lo, (mid - room) // 2)
            r = min(hi, mid - l)
        elif winner == 2:
            l, r = lo, min(r, hi)
        else:
            l, r = x, hi
        # The manual bounds can borrow blank padding but cannot cross a rule,
        # an illustration, another field, or the edge of this frame.
        nearest_above = max(
            (cb for cx, cy, cr, cb in occupied if cx < hi and lo < cr and cb <= y),
            default=0,
        )
        nearest_below = min(
            (cy for cx, cy, cr, cb in occupied if cx < hi and lo < cr and cy >= y + 16),
            default=len(a),
        )
        top, bottom = y, y + 16
        while top > (nearest_above + y) // 2 and np.array_equal(
            a[top - 1, lo:hi], a[y, lo:hi]
        ):
            top -= 1
        while bottom < (nearest_below + y + 16) // 2 and np.array_equal(
            a[bottom, lo:hi], a[y + 15, lo:hi]
        ):
            bottom += 1
        yield (
            region,
            {
                "align": ("left", "center", "right")[winner],
                "bounds": [int(l), y, int(r), y + 16],
            },
            [lo, top, hi, bottom],
            not certain,
        )


def _repeated_rows(a, period):
    """Infer a tile only from two adjacent, identical copies on the same scanline."""
    h, w = a.shape
    clean = a.copy()
    valid = np.zeros(h, bool)
    distinctive = np.zeros(h, bool)
    columns = np.arange(w, dtype=np.int32)
    positions = columns[:-period]
    # Longest consecutive equal run in each row. argmax keeps the first
    # run on a tie, just like the scalar scan. Bound scratch space on sheets.
    for top in range(0, h, 64):
        block = a[top:top+64]
        equal = block[:, period:] == block[:, :-period]
        last_break = np.maximum.accumulate(np.where(equal, -1, positions), axis=1)
        lengths = positions - last_break
        ends = lengths.argmax(axis=1)
        rows = np.arange(len(block))
        longest = lengths[rows, ends]
        rows = rows[longest >= period]
        if not len(rows):
            continue
        starts = ends[rows] + 1 - longest[rows]
        tile = block[rows[:, None], starts[:, None] + columns[:period]]
        paint = tile[np.arange(len(rows))[:, None], (columns - starts[:, None]) % period]
        clean[top + rows] = paint
        valid[top + rows] = np.count_nonzero(block[rows] == paint, axis=1) * 2 > w
        distinctive[top + rows] = (True if period == 1 else
                                    (tile[:, :period//2] != tile[:, period//2:]).any(axis=1))
    return clean, valid, distinctive


_KEYCAP = re.compile(
    r"\[(?:(?:(?:Ctrl|Alt|Shift)\+)*(?:[A-Z]|F(?:[1-9]|1[0-9]|2[0-4])|"
    r"Shift|Ctrl|Alt|Space|Enter|Return|Esc(?:ape)?|Tab|Backspace|Delete|"
    r"Home|End|Page ?(?:Up|Down)|Left|Right|Up|Down)|[←→↑↓ 　]+)\]|\ufffc",
    re.IGNORECASE,
)


def _label_parts(line):
    """Keep spaces inside labels, but leave shortcut tokens and their padding painted."""
    text = "".join(ch for ch, _, _ in line)
    start = 0
    for key in _KEYCAP.finditer(text):
        end = key.start()
        while end > start and text[end - 1].isspace():
            end -= 1
        if end > start:
            yield line[start:end]
        start = key.end()
        while start < len(line) and text[start].isspace():
            start += 1
    if start < len(line):
        yield line[start:]


def _separate_shortcuts(matches):
    for match in matches:
        region, raster, y, bottom, margin, _, limits, _ = match
        x, top, right, n, (line,), ink, base, shadow, font = region
        if len(line) > 1 and line[0][0] == "◆":
            offset = line[1][1]
            x += offset
            line = [(ch, dx - offset, adv) for ch, dx, adv in line[1:]]
            ink = ink[:, offset:]
            if base.shape[1] != 1:
                base = base[:, offset:]
            region = (x, top, right, n, [line], ink, base, shadow, font)
            limits = [max(x, limits[0]), *limits[1:]]
            placement = dict(match[5] or {"align": "left", "bounds": limits})
            placement["bounds"] = [
                max(x, placement["bounds"][0]),
                *placement["bounds"][1:],
            ]
            match = region, raster, y, bottom, margin, placement, limits, match[-1]
        value = "".join(ch for ch, _, _ in line)
        columns = re.fullmatch(r"([A-Z]{2,})([一-鿿ァ-ヺ]{1,3})([A-Z]{2,}[0-9０-９]+)", value)
        parts = None
        if columns:
            # Adjacent caption/value columns can have no gutter at all.
            # Require the two captions to share ink and the value to have
            # a distinct swatch before partitioning their editable rectangles.
            a0, a1 = columns.end(1), columns.end(2)
            starts = [0, line[a0][1], line[a1][1], line[-1][1] + line[-1][2]]
            pixels = raster[top:top+16, x:right]
            swatches = [set(pixels[:, l:r][ink[:, l:r]]) for l, r in zip(starts, starts[1:])]
            captions = swatches[0] & swatches[2]
            if captions - swatches[1] and swatches[1] - (swatches[0] | swatches[2]):
                parts = (line[:a0], line[a0:a1], line[a1:])
        if parts is None and not _KEYCAP.search(value):
            yield match
            continue
        for part in parts or _label_parts(line):
            start = part[0][1]
            end = min(right - x, part[-1][1] + part[-1][2])
            if shadow is not None:
                # Do not erase a neighbouring key's shadow or claim the first
                # ink column of the next key as this label's trailing shadow.
                if start and ink[:-1, start - 1].any():
                    continue
                if end < right - x and ink[:-1, end - 1].any():
                    if ink[:, end].any():
                        continue
                    end += 1
            after = np.flatnonzero(ink[:, end:].any(0))
            hi = min(limits[2], x + end + int(after[0])) if len(after) else limits[2]
            bounds = [max(x + start, limits[0]), y, hi, bottom]
            sub = (
                x + start,
                top,
                x + end,
                n,
                [[(ch, dx - start, adv) for ch, dx, adv in part]],
                ink[:, start:end],
                base if base.shape[1] == 1 else base[:, start:end],
                shadow,
                font,
            )
            yield (
                sub,
                raster,
                y,
                bottom,
                margin,
                {"align": "left", "bounds": bounds},
                bounds.copy(),
                False,
            )


def _mixed_picture_lines(a, matcher, occupied, symbol_columns=()):
    """Recover labels beside artwork, with two clean guard rows around the ink."""
    h, w = a.shape
    if h < 14 or w < 12:
        return
    # Logical font rows 0 and 15 are outside the editable strip. A footer
    # can end at the frame edge, or row 0 can belong to the preceding panel.
    padded = np.pad(a, ((1, 1), (0, 0)))
    for period in (1, 2, 4, 8, 16, 32, 64):
        if 3 * period > w:
            break
        clean, valid, distinctive = _repeated_rows(a, period)
        if not np.any(valid & distinctive):
            continue
        different = (a != clean) & valid[:, None]
        valid_count = np.r_[0, valid.cumsum()]
        distinct_count = np.r_[0, distinctive.cumsum()]
        starts = (valid_count[14:] - valid_count[:-14] == 14) & (distinct_count[14:] != distinct_count[:-14])
        for y in np.flatnonzero(starts).tolist():
            strip = different[y : y + 14]
            columns = np.flatnonzero(strip.any(0))
            if len(columns) < 3:
                continue
            mask = np.pad(strip, ((1, 1), (0, 0)))
            area = padded[y : y + 16]
            for group in np.split(columns, np.flatnonzero(np.diff(columns) > 13) + 1):
                if len(group) < 3:
                    continue
                left, right = int(group[0]), int(group[-1]) + 1
                if any(
                    l <= left and right <= r and t < y + 14 and y < b
                    for l, t, r, b in occupied
                ):
                    continue
                # A narrow gutter is useful only if the neighbouring ink styles
                # also differ. Try the complete run first to retain colour changes.
                parts = [(left, right)]
                match = None
                if not (strip[0, left:right].any() or strip[-1, left:right].any()):
                    match = matcher.match(
                        area, mask, left, right, 15, isolated=True
                    )
                if match is None:
                    parts = []
                    last_colors = set()
                    # A separately matched symbol on another row establishes
                    # this column. Require a real ink gutter at its right edge.
                    icon_cells = [
                        (sx, tx)
                        for sx, tx in symbol_columns
                        if left < tx < right
                        and not strip[:, tx - 1 : tx + 1].any(axis=0).all()
                    ]
                    for component in np.split(
                        group, np.flatnonzero(np.diff(group) > 1) + 1
                    ):
                        l, r = int(component[0]), int(component[-1]) + 1
                        if strip[:, l:r].all(axis=0).any() or any(
                            sx <= l and r <= tx for sx, tx in icon_cells
                        ):
                            # A cursor outline can share the first ink colour.
                            # Its uninterrupted vertical stroke separates fields.
                            last_colors = set()
                            continue
                        colors = set(np.unique(area[:, l:r][mask[:, l:r]]).tolist())
                        shared = colors & last_colors
                        if (
                            parts
                            and last_colors
                            and (
                                len(shared) > 1
                                or colors <= last_colors
                                or last_colors <= colors
                            )
                        ):
                            parts[-1] = (parts[-1][0], r)
                        else:
                            parts.append((l, r))
                        last_colors = colors
                    if parts == [(left, right)]:
                        continue
                for l, r in parts:
                    if strip[0, l:r].any() or strip[-1, l:r].any():
                        continue
                    parsed = match or matcher.match(
                        area, mask, l, r, 15, isolated=True
                    )
                    if not parsed:
                        continue
                    origin, stop, line, ink, shadow, font = parsed
                    if sum(ch.isalnum() for ch, _, _ in line) < 2:
                        continue
                    if any(
                        lx < r and l < rx and ty < y + 14 and y < by
                        for lx, ty, rx, by in occupied
                    ):
                        continue
                    covered = ink.copy()
                    if shadow is not None:
                        covered[1:, 1:] |= ink[:-1, :-1]
                    # The fullwidth opening/closing punctuation can overhang an
                    # icon with its empty advance. Every painted pixel must still
                    # belong to the isolated component, including the shadow.
                    observed = np.zeros_like(covered)
                    observed[:, l - origin : r - origin] = mask[:, l:r]
                    if not np.array_equal(observed, covered):
                        continue
                    # Restore only the matched ink and its verified shadow.
                    bg = area[:, origin:stop].copy()
                    np.copyto(
                        bg[1:15], clean[y : y + 14, origin:stop], where=covered[1:15]
                    )
                    region = (origin, y, stop, 1, [line], ink, bg, shadow, font)
                    prev_marks = columns[columns < l]
                    next_marks = columns[columns >= r]
                    lo = (
                        max(origin, int(prev_marks[-1]) + 1)
                        if len(prev_marks)
                        else origin
                    )
                    if len(next_marks):
                        fence = int(next_marks[0])
                        hi = min(fence, (stop + fence) // 2)
                    else:
                        hi = w
                    for lx, ty, rx, by in occupied:
                        if ty < y + 14 and y < by:
                            if rx <= l:
                                lo = max(lo, rx)
                            if lx >= r:
                                hi = min(hi, lx)
                    limits = [lo, y, hi, y + 14]
                    center = 2 * origin + sum(adv for _, _, adv in line)
                    centered = lo > origin and hi < stop and abs(lo + hi - center) <= 2
                    bounds = limits.copy()
                    if centered:
                        bounds[0] = max(lo, center - hi)
                        bounds[2] = center - bounds[0]
                    occupied.append((max(lo, origin), y, min(stop, hi), y + 14))
                    yield (
                        region,
                        padded,
                        y,
                        y + 14,
                        1,
                        {"align": "center" if centered else "left", "bounds": bounds},
                        limits,
                        True,
                    )


def _panel_lines(a, matcher, occupied, column_hints):
    crowded = []
    fields = _picture_fields(
        a, matcher, occupied, column_hints=column_hints, crowded=crowded
    )
    if a.shape[1] >= 6 and np.any((a[:, 2:] == a[:, :-2]) & (a[:, 2:] != a[:, 1:-1])):
        fields.extend(
            _picture_fields(
                a,
                matcher,
                occupied,
                period=2,
                column_hints=column_hints,
                crowded=crowded,
            )
        )
    symbol_columns = set()
    origins = Counter(region[0] for region, *_ in fields)
    row_starts = {}
    for region, *_ in fields:
        x, y = region[:2]
        if origins[x] > 1:
            row_starts[y] = min(x, row_starts.get(y, x))
    for region, placement, limits, unsure in _field_layouts(a, fields, occupied):
        x, y, right, n, (line,), ink, base, shadow, font = region
        if (
            row_starts.get(y, x) < x
            and len(line) > 2
            and "\u25a0" <= line[0][0] <= "\u25ff"  # Geometric Shapes
        ):
            offset = line[1][1]
            if (
                offset == 12
                and not ink[:, offset - 1].any()
                and any(ch.isalnum() for ch, _, _ in line[1:])
            ):
                symbol_columns.add((x, x + offset))
                region = (
                    x + offset,
                    y,
                    right,
                    n,
                    [[(ch, pos - offset, w) for ch, pos, w in line[1:]]],
                    ink[:, offset:],
                    base if base.shape[1] == 1 else base[:, offset:],
                    shadow,
                    font,
                )
                limits = [max(limits[0], x + offset), *limits[1:]]
                placement = {
                    "align": "left",
                    "bounds": [x + offset, y, limits[2], y + 16],
                }
        yield region, a, y, y + 16, 0, placement, limits, unsure
    yield from _mixed_picture_lines(a, matcher, occupied, symbol_columns)
    # A neighbouring row can occupy the unused ascent or descent of a font
    # cell. Keep its existing rectangle and claim only the free height.
    for region, first, last in crowded:
        x, y, right = region[:3]
        neighbours = [(t, b) for l, t, r, b in occupied if l < right and x < r]
        if any(t < last and first < b for t, b in neighbours):
            continue
        top = max([y] + [b for t, b in neighbours if b <= first])
        bottom = min([y + 16] + [t for t, b in neighbours if last <= t])
        bounds = [x, top, right, bottom]
        occupied.append(tuple(bounds))
        yield (
            region,
            a,
            top,
            bottom,
            0,
            {"align": "left", "bounds": bounds},
            bounds.copy(),
            True,
        )


def _restore_dithered_background(raster, lookup, top, x, covered, base, limits):
    h, w = covered.shape
    clean = raster[top : top + h, x : x + w].copy()
    pattern = np.broadcast_to(base, clean.shape)
    left, end = limits[0], limits[2]
    for sy in np.flatnonzero(covered.any(axis=1)):
        row = raster[top + sy, left:end]
        hidden = np.flatnonzero(covered[sy])
        exposed = np.ones(len(row), dtype=bool)
        local = hidden + x - left
        exposed[local[(local >= 0) & (local < len(row))]] = False
        for color in np.unique(pattern[sy, hidden]):
            donors = np.flatnonzero(exposed & (lookup[row] == color)) + left
            if not len(donors):
                return None
            positions = hidden[pattern[sy, hidden] == color]
            for phase in (0, 1):
                cols = positions[(positions + x) % 2 == phase]
                choices = donors[donors % 2 == phase]
                if not len(choices):
                    choices = donors
                nearest = choices[np.abs(cols[:, None] + x - choices).argmin(axis=1)]
                clean[sy, cols] = raster[top + sy, nearest]
    return clean


def _dithered_panel_lines(a, palette, transparency, matcher, occupied):
    """Try a palette-noise fallback; the glyph and shadow masks must still match exactly."""
    histogram = np.bincount(a.ravel(), minlength=len(palette))
    used = np.flatnonzero(histogram)
    counts = histogram[used]
    rgb = palette[used].astype(np.int16)
    distances = np.abs(rgb[:, None] - rgb[None, :]).max(axis=2)
    lookup = np.arange(len(palette), dtype=np.uint8)
    remaining = {
        i
        for i, index in enumerate(used)
        if index != 0
        and not (isinstance(transparency, int) and index == transparency)
        and not (
            isinstance(transparency, bytes)
            and index < len(transparency)
            and transparency[index] != 255
        )
    }
    while remaining:
        first = remaining.pop()
        group = [first]
        for i in group:
            near = remaining.intersection(np.flatnonzero(distances[i] <= 2))
            remaining.difference_update(near)
            group.extend(near)
        # Don't collapse a gradient by chaining many small differences.
        if len(group) > 1 and np.ptp(rgb[group], axis=0).max() <= 6:
            lookup[used[group]] = used[group[np.argmax(counts[group])]]
    if np.array_equal(lookup[used], used):
        return
    simplified = lookup[a]
    padded = np.pad(a, ((1, 1), (0, 0)))
    for region, _, y, bottom, margin, placement, limits, unsure in _panel_lines(
        simplified, matcher, occupied.copy(), None
    ):
        x, top, right, n, lines, ink, base, shadow, font = region
        raster = padded if margin else a
        original = raster[top : top + 16, x:right]
        covered = ink.copy()
        if shadow is not None:
            shifted = np.zeros_like(ink)
            shifted[1:, 1:] = ink[:-1, :-1]
            visible = shifted & ~ink
            if visible.any():
                shadow = int(np.bincount(original[visible]).argmax())
            covered |= shifted
        # Keep exposed art untouched; sample only verified background on
        # the same scanline, preferring the same checkerboard phase.
        clean = _restore_dithered_background(
            raster, lookup, top, x, covered, base, limits
        )
        if clean is not None:
            yield (
                (x, top, right, n, lines, ink, clean, shadow, font),
                raster,
                y,
                bottom,
                margin,
                placement,
                limits,
                unsure,
            )


def _single_picture_band(a):
    # Check the entire canvas before consulting the font. An undecodable second
    # line still rules out the picture. Repeated side borders and horizontal
    # background gradients have the same column transitions on clear rows.
    h, w = a.shape[:2]
    if h < 4 or w < 3:
        return None
    edges = a[:, 1:] != a[:, :-1]
    if edges.ndim == 3:
        edges = edges.any(axis=2)
    signatures, counts = np.unique(
        np.packbits(edges, axis=1), axis=0, return_counts=True
    )
    if counts.max() < 2:
        return None
    background = np.unpackbits(signatures[counts.argmax()])[: w - 1].astype(bool)
    marks = edges != background
    # A one- or two-pixel bevel can change at the four corners of a panel.
    for side in (slice(0, 3), slice(-3, None)):
        if background[side].any():
            marks[:3, side] = marks[-3:, side] = False
    yy, xx = np.nonzero(marks)
    if not len(yy) or yy.max() - yy.min() >= 16:
        return None
    return int(yy.min()), int(yy.max()), int(xx.min()), int(xx.max())


def _spaced_line(ink, strokes, overprints=None, offset=0, *, native=None, compact=False, origin_x=0, suffixes=None):
    """Cover every ink column with exact standard glyphs on one baseline."""
    columns = np.flatnonzero(ink.any(0)).tolist()
    packed = np.packbits(ink.T, axis=1).tobytes()
    if not columns:
        return
    first = columns[0]
    if not overprints and not any(
        packed[first * 2 : end * 2] in strokes
        for end in range(first + 1, min(first + 16, columns[-1] + 1) + 1)
    ):
        return
    best = {}
    for left in reversed(columns):
        absolute = origin_x + left
        # Bearings in these 16-column glyphs cannot reach back across this margin.
        reusable = suffixes is not None and left >= 16
        if reusable and absolute in suffixes:
            best[left] = suffixes[absolute]
            continue
        choices = {}
        for width in range(1, min(16, columns[-1] - left + 1) + 1):
            end = left + width
            shapes = (
                overprints.get((offset + left, offset + end)) if overprints else None
            )
            if not shapes:
                shapes = strokes.get(packed[2 * left : 2 * end])
            if not shapes:
                continue
            index = bisect_left(columns, end)
            tails = (
                best.get(columns[index], {}) if index < len(columns) else {origin_x + end: (0, [])}
            )
            for ch, bearing, advance in shapes:
                pen = absolute - bearing
                if pen < origin_x and left != columns[0]:
                    continue
                for next_pen, (cost, tail) in tails.items():
                    gap = next_pen - (pen + advance)
                    # Narrow marks can share more than four blank bearing
                    # columns. Their ink has already been partitioned at end.
                    if tail and (next_pen <= pen if compact else gap < -4):
                        continue
                    # Small offsets are tracking; whole blank advances are spaces.
                    spaces = max(0, gap // 6) if tail else 0
                    score = cost + 12 + (abs(gap - spaces * 6) if tail else 0)
                    score += int(advance != (6 if ch.isascii() else 12))
                    # Prefer Japanese fullwidth Latin over an identical Greek
                    # or Cyrillic capital when both occupy the same cell.
                    score += int("Α" <= ch <= "Ω" or "А" <= ch <= "Я")
                    if native is not None and packed[2 * left : 2 * end] not in native:
                        score += 6
                    if pen in choices and score > choices[pen][0]:
                        continue
                    entry = (ch, pen, absolute, origin_x + end, advance, spaces)
                    candidate = (score, [entry, *tail])
                    if pen not in choices or candidate < choices[pen]:
                        choices[pen] = candidate
        best[left] = choices
        if reusable:
            suffixes[absolute] = choices
    if not best[columns[0]]:
        return
    _, path = min(best[columns[0]].values())
    if origin_x:
        path = [(ch, pen-origin_x, left-origin_x, end-origin_x, advance, spaces)
                for ch, pen, left, end, advance, spaces in path]
    if native is not None:
        letters = [packed[2*left:2*end] for ch, _, left, end, _, _ in path if ch.isalnum()]
        if not letters or sum(shape in native for shape in letters) * 2 <= len(letters):
            return
    if sum(ch.isalnum() for ch, *_ in path) < 2 and not (
        len(path) == 1
        and overprints
        and (offset + path[0][2], offset + path[0][3]) in overprints
    ):
        return
    # Store the actual advances. A tightly tracked pair may share its cell's
    # blank bearing, but the partition must never bisect a painted stroke.
    starts = []
    previous_end = 0
    for ch, pen, _, end, advance, spaces in path:
        start = max(previous_end, pen)
        starts.append((ch, start))
        for pos in range(spaces // 2):
            starts.append(("　", max(end, pen + advance) + pos * 12))
        if spaces % 2:
            starts.append((" ", max(end, pen + advance) + spaces // 2 * 12))
        previous_end = end
    stop = min(ink.shape[1], max(previous_end, pen + advance))
    origin = starts[0][1]
    line = [
        (ch, x - origin, right - x)
        for (ch, x), (_, right) in zip(starts, [*starts[1:], ("", stop)])
    ]
    return origin, line


def _short_strip_lines(a, matcher, occupied):
    """Allow a standard font cell to extend into the blank margin of a short asset."""
    h, w = a.shape
    if not 12 <= h <= 16 or w < 12:
        return
    colors, counts = np.unique(a, return_counts=True)
    bg = colors[counts.argmax()]
    if counts.max() * 3 < a.size:
        return
    pad = 4
    padded = np.pad(a, ((pad, pad), (0, 0)), constant_values=bg)
    blocked = [(l, t + pad, r, b + pad) for l, t, r, b in occupied]
    # A portrait can share several ink colours with its caption. Split at
    # an actual gutter, and never offer the portrait's pixels for repaint.
    columns = np.flatnonzero((a != bg).any(0))
    gaps = np.flatnonzero(np.diff(columns) > 2)
    icon_end = 0
    if len(gaps):
        edge = int(columns[gaps[0]]) + 1
        if edge <= 16 and any(
            len(np.unique(row[row != bg])) >= 3 for row in a[:, :edge]
        ):
            # A multi-colour leading character can also have a gutter. Give
            # it the same exact font check before treating it as artwork.
            cap = a[:, : int(columns[gaps[0] + 1])]
            yy, xx = np.nonzero(cap != bg)
            cap_line = _single_line(
                cap,
                matcher,
                (int(yy.min()), int(yy.max()), int(xx.min()) - 1, int(xx.max())),
            )
            if not cap_line or not any(ch.isalnum() for ch, _, _ in cap_line[0][4][0]):
                padded[:, :edge] = bg
                blocked.append((0, 0, edge, h + 2 * pad))
                icon_end = edge
    for region, raster, top, bottom, margin, placement, limits, unsure in _panel_lines(
        padded, matcher, blocked, None
    ):
        # Only use virtual space to establish the pen origin. All actual ink
        # and shadow must be present in the original image.
        x, y, right, _, _, ink, _, shadow, _ = region
        pen = y - margin - pad
        yy = np.flatnonzero(ink.any(axis=1)) + pen
        if yy[0] < 0 or yy[-1] + int(shadow is not None) >= h:
            continue
        top = max(0, top - pad)
        bottom = min(h, bottom - pad)
        for box in (placement["bounds"], limits):
            box[1] = max(0, box[1] - pad)
            box[3] = min(h, box[3] - pad)
        occupied.append((x, top, right, bottom))
        yield region, raster, top, bottom, margin + pad, placement, limits, unsure
    if icon_end and not occupied:
        # A final shadow pixel may fall below the physical canvas. The
        # whole-line decoder checks every visible pixel against that edge.
        strip = padded[pad : pad + h]
        yy, xx = np.nonzero(strip != bg)
        found = _single_line(
            strip,
            matcher,
            (int(yy.min()), int(yy.max()), int(xx.min()) - 1, int(xx.max())),
        )
        if found:
            region, raster, top, bottom, margin = found
            x, _, right, _, (line,), _, _, _, _ = region
            if x >= icon_end and sum(ch.isalnum() for ch, _, _ in line) >= 2:
                bounds = [x, top, right, bottom]
                occupied.append(tuple(bounds))
                yield (
                    region,
                    raster,
                    top,
                    bottom,
                    margin,
                    {"align": "left", "bounds": bounds},
                    bounds.copy(),
                    False,
                )

    if occupied:
        return
    # On a tight flat label the widest "background" column may be inside a
    # glyph. Use the strip's actual background index and the physical edges.
    strip = padded[pad : pad + h]
    different = strip != bg
    yy, xx = np.nonzero(different)
    if not len(xx):
        return
    first, end = int(xx.min()), int(xx.max()) + 1
    raster = np.pad(strip, ((15, 15), (0, 0)), constant_values=bg)
    for origin in range(int(yy.max()) - 15, int(yy.min()) + 1):
        top = 15 + origin
        area = raster[top : top + 16]
        found = matcher.match(
            area, area != bg, first, end, h - origin
        )
        if not found:
            continue
        x, stop, line, ink, shadow, profile = found
        if x < icon_end or not any(c.isalnum() for c, _, _ in line):
            continue
        width = sum(advance for _, _, advance in line)
        if x + width > w or (len(line) == 1 and width < 12 and w != width):
            continue
        # Keep the full clean right margin available for translation.
        ink = np.pad(ink, ((0, 0), (0, w - stop)))
        base = np.full((16, 1), bg, dtype=a.dtype)
        region = (x, top, w, 1, [line], ink, base, shadow, profile)
        y, bottom = max(0, origin), min(h, origin + 16)
        bounds = [x, y, w, bottom]
        centered = x > icon_end and abs(2 * x + width - w - icon_end) <= 1
        place = [icon_end if centered else x, y, w, bottom]
        occupied.append(tuple(bounds))
        yield (
            region,
            raster,
            y,
            bottom,
            15,
            {"align": "center" if centered else "left", "bounds": place},
            [icon_end, y, w, bottom],
            False,
        )
        return

    # Some labels use separate font/spacing runs, or have a hand-edited
    # shadow. Separate the two layers and require a complete exact ink parse.
    for shade in (*colors[colors != bg], None):
        ink = different if shade is None else different & (strip != shade)
        shadow = np.zeros_like(ink) if shade is None else strip == shade
        offset = np.zeros_like(ink)
        offset[1:, 1:] = ink[:-1, :-1]
        expected = offset & ~ink
        if shade is not None:
            if (
                not shadow.any()
                or np.count_nonzero(shadow ^ expected) * 5 > shadow.sum()
            ):
                continue
            nearby = np.pad(ink | expected, 2)
            near_ink = np.logical_or.reduce(
                [nearby[dy : dy + h, dx : dx + w] for dy in range(5) for dx in range(5)]
            )
            if (shadow & ~near_ink).any():
                continue
        start = icon_end
        # A solid leading diamond may have its bottom tip clipped. Reserve
        # its entire glyph cell, including its shadow, for the original art.
        if not start and w >= 24:
            col = ink[:, :12]
            yy, xx = np.nonzero(col)
            if len(xx):
                radius = (xx.max() - xx.min()) // 2
                cy, cx = yy.min() + radius, xx.min() + radius
                ys, xs = np.indices(col.shape)
                diamond = abs(ys - cy) + abs(xs - cx) <= radius
                if (
                    radius >= 3
                    and np.array_equal(col[: cy + radius], diamond[: cy + radius])
                    and not (col & ~diamond).any()
                ):
                    start = 12
        yy = np.flatnonzero(different[:, start:].any(1))
        if not len(yy):
            continue
        for origin in range(int(yy[-1]) - 15, int(yy[0]) + 1):
            top = origin + 15
            area = raster[top : top + 16, start:]
            mask = (area != bg) & (area != shade)
            if not mask.any():
                continue
            parsed = _spaced_line(mask, matcher.bearings.strokes)
            if not parsed:
                continue
            dx, line = parsed
            x = start + dx
            if (area[:, :dx] != bg).any():
                continue
            y, bottom = max(0, origin), min(h, origin + 16)
            base = np.full((16, 1), bg, dtype=a.dtype)
            region = (
                x,
                top,
                w,
                1,
                [line],
                mask[:, dx:],
                base,
                None if shade is None else int(shade),
                "spaced",
            )
            bounds = [x, y, w, bottom]
            occupied.append(tuple(bounds))
            yield (
                region,
                raster,
                y,
                bottom,
                15,
                {"align": "left", "bounds": bounds},
                [start, y, w, bottom],
                False,
            )
            return


def _segmented_strip_lines(a, bearings, occupied):
    """Separate exact glyph runs from artwork sharing a short panel's baseline."""
    h, w = a.shape
    if not 12 <= h <= 32 or w < 6:
        return
    colors, counts = np.unique(a, return_counts=True)
    bg = colors[counts.argmax()]
    # Uniform frame rows and columns enclose the text on some help bars.
    active = (a != a[:, :1]).any(1)
    ys = np.flatnonzero(active)
    if not len(ys):
        return
    raster = np.pad(a, ((15, 15), (0, 0)), constant_values=bg)
    for band in np.split(ys, np.flatnonzero(np.diff(ys) > 1) + 1):
        if not 8 <= len(band) <= 16:
            continue
        y0, y1 = int(band[0]), int(band[-1]) + 1
        strip = a[y0:y1]
        left, right = 0, w
        while (
            left < right
            and (strip[:, left] == strip[0, left]).all()
            and strip[0, left] != bg
        ):
            left += 1
        while (
            right > left
            and (strip[:, right - 1] == strip[0, right - 1]).all()
            and strip[0, right - 1] != bg
        ):
            right -= 1
        if any(
            l <= left and r >= right and t <= y0 and b >= y1 for l, t, r, b in occupied
        ):
            continue
        strip = strip[:, left:right]
        different = strip != bg
        if not different.any():
            continue
        shade = int(np.bincount(strip[different]).argmax())
        # On solid panels the ink can outnumber its shadow. Prefer the
        # palette entry whose complete mask equals the down-right cast.
        colors = np.unique(strip[different])
        for color in colors[colors != shade] if len(colors) == 2 else ():
            candidate_ink = different & (strip != color)
            cast = np.zeros_like(candidate_ink)
            cast[1:, 1:] = candidate_ink[:-1, :-1]
            if np.array_equal(cast & ~candidate_ink, strip == color):
                shade = int(color)
                break
        strokes = different & (strip != shade)
        shift = np.zeros_like(strokes)
        shift[1:, 1:] = strokes[:-1, :-1]
        shadow_errors = ((shift & ~strokes) != (strip == shade)).sum(0)
        for origin in range(y1 - 16, y0 + 1):
            ink = np.zeros((16, right - left), dtype=bool)
            ink[y0 - origin : y1 - origin] = strokes
            columns = ink.any(0)
            packed = np.packbits(ink.T, axis=1).tobytes()
            known = np.zeros_like(columns)
            blocked = shadow_errors > 0
            for x in np.flatnonzero(columns).tolist():
                for stop in range(x + 1, min(x + 16, len(columns)) + 1):
                    if packed[2 * x : 2 * stop] in bearings.strokes:
                        known[x:stop] = True
                        # Permit one edited shadow pixel inside a verified wide
                        # glyph. Thin pieces of a key diagram cannot vouch for it.
                        if stop - x >= 6 and shadow_errors[x:stop].sum() == 1:
                            blocked[x:stop] = False
            overprints = defaultdict(set)
            verified_shadow = np.zeros_like(blocked)
            if np.any(columns & (~known | blocked)):
                actual_shadow = np.zeros_like(ink)
                actual_shadow[y0 - origin : y1 - origin] = strip == shade
                shadow_bits = np.packbits(actual_shadow.T, axis=1).tobytes()
                for x in np.flatnonzero(columns).tolist():
                    for stop in range(x + 1, min(x + 16, len(columns)) + 1):
                        shape = packed[2 * x : 2 * stop]
                        if (
                            shape in bearings.strokes
                            and not blocked[x : stop + 1].any()
                        ):
                            continue
                        for required, glyph in bearings.overprints.get(shape, ()):
                            right_edge = x + len(required) // 2
                            if shadow_bits[2 * x : 2 * right_edge] != required:
                                continue
                            if columns[stop:right_edge].any():
                                continue
                            # Verify the unpainted remainder of the glyph cell too.
                            cell_end = min(len(columns), x - glyph[1] + glyph[2])
                            following = np.flatnonzero(columns[right_edge:cell_end])
                            gap_end = (
                                right_edge + int(following[0])
                                if len(following)
                                else cell_end
                            )
                            if actual_shadow[:, right_edge:gap_end].any():
                                continue
                            verified_shadow[x:right_edge] = True
                            overprints[x, stop].add(glyph)
                            known[x:stop] = True
                            blocked[x:right_edge] = False
            # Keep an entire connected silhouette when any part is unexplained.
            painted = np.flatnonzero(columns)
            for chunk in np.split(painted, np.flatnonzero(np.diff(painted) > 1) + 1):
                if len(chunk) and not known[chunk].all():
                    blocked[chunk] = True
            # Also reserve its cast shadow before finding editable runs.
            blocked[1:] |= (blocked & columns)[:-1].copy()
            for l, t, r, b in occupied:
                if t < y1 and y0 < b:
                    blocked[max(0, l - left) : max(0, r - left)] = True
            free = np.flatnonzero(~blocked)
            found = []
            for chunk in np.split(free, np.flatnonzero(np.diff(free) > 1) + 1):
                if not len(chunk) or (len(chunk) < 12 and not overprints):
                    continue
                lo, hi = int(chunk[0]), int(chunk[-1]) + 1
                mask = ink[:, lo:hi]
                if not mask.any():
                    continue
                parsed = _spaced_line(mask, bearings.strokes, overprints, lo)
                if not parsed:
                    # An arrowhead can itself contain exact punctuation strokes.
                    # Keep the adjacent ink island with its rejected diagram.
                    painted = np.flatnonzero(mask.any(0))
                    gaps = np.flatnonzero(np.diff(painted) > 1)
                    if not len(gaps):
                        continue
                    before = int(painted[gaps[0]] + 2)
                    after = int(painted[gaps[-1] + 1])
                    candidates = []
                    if lo and painted[0] <= 1:
                        candidates.append((lo + before, hi))
                    if hi < right - left and painted[-1] >= hi - lo - 2:
                        candidates.append((lo, lo + after))
                    if len(candidates) == 2:
                        candidates.append((lo + before, lo + after))
                    for alt_lo, alt_hi in candidates:
                        mask = ink[:, alt_lo:alt_hi]
                        if mask.any():
                            parsed = _spaced_line(
                                mask, bearings.strokes, overprints, alt_lo
                            )
                            if parsed:
                                lo, hi = alt_lo, alt_hi
                                break
                    if not parsed:
                        continue
                dx, line = parsed
                start = left + lo + dx
                end = left + hi
                cut = slice(lo + dx, hi)
                visible_shadow = strip[:, cut] == shade
                expected_shadow = (shift & ~strokes)[:, cut]
                if not visible_shadow.any() or (
                    np.count_nonzero(
                        (visible_shadow ^ expected_shadow) & ~verified_shadow[cut]
                    )
                    * 5
                    > visible_shadow.sum()
                ):
                    continue
                # Include only scanlines from this band or its clean margin.
                y, bottom = max(origin, 0), min(origin + 16, h)
                above = np.flatnonzero((a[y:y0, start:end] != bg).any(1))
                below = np.flatnonzero((a[y1:bottom, start:end] != bg).any(1))
                if len(above):
                    y += int(above[-1]) + 1
                if len(below):
                    bottom = y1 + int(below[0])
                bounds = [start, y, end, bottom]
                base = np.full((16, 1), bg, dtype=a.dtype)
                region = (
                    start,
                    origin + 15,
                    end,
                    1,
                    [line],
                    mask[:, dx:],
                    base,
                    shade,
                    "spaced",
                )
                found.append(
                    (
                        region,
                        raster,
                        y,
                        bottom,
                        15,
                        {"align": "left", "bounds": bounds},
                        bounds.copy(),
                        False,
                    )
                )
            if found:
                occupied.extend((m[0][0], m[2], m[0][2], m[3]) for m in found)
                yield from found
                break


def _single_picture_line(a, matcher):
    band = _single_picture_band(a)
    if band is None:
        return None
    h = a.shape[0]
    direct = _single_line(a, matcher, band)
    if direct:
        return direct
    # For a repeating texture require two aligned background samples, one on
    # each side of all the lettering. Work on their exact colour differences.
    first, last, left, right = band
    if first < 16 or last >= h - 16:
        return None
    above, middle, below = a[:-32], a[16:-16], a[32:]
    agree = above == below
    residual = np.where(agree & (middle == above), 0, middle.astype(np.int32) + 1)
    found = _single_line(
        residual, matcher, (first - 16, last - 16, left, right)
    )
    if not found:
        return None
    (x, top, right, n, lines, ink, base, shadow, profile), _, y, bottom, margin = found
    if base.any() or top - margin != y or bottom - y != 16:
        return None
    bad = np.flatnonzero(~agree[y:bottom, x:right].all(axis=0))
    width = int(bad[0]) if len(bad) else right - x
    if width < sum(advance for _, _, advance in lines[0]) or ink[:, width:].any():
        return None
    clean = above[y:bottom, x : x + width]
    region = (
        x,
        y + 16,
        x + width,
        n,
        lines,
        ink[:, :width],
        clean,
        None if shadow is None else shadow - 1,
        profile,
    )
    return region, a, y + 16, bottom + 16, 0


def _close_candidates(a, colors):
    h, w = a.shape
    for fg in colors:
        pixels = a == fg
        if not pixels.any():
            continue
        # A glyph can start at y=-2: only its blank font ascent is virtual.
        padded = np.pad(pixels, ((2, 3), (0, 0)))
        sums = np.pad(padded.cumsum(0, dtype=np.int32), ((1, 0), (0, 0)))
        for top in range(h - 11):
            y = top - 2
            interior = sums[top+14] - sums[top+2]
            clear = ~(padded[top+1] | padded[top+14])
            cols = np.flatnonzero((interior != 0) & clear)
            if len(cols) < 4:
                continue
            breaks = np.diff(cols) > 13
            obstacles = np.flatnonzero(~clear)
            if len(obstacles):
                breaks |= np.diff(np.searchsorted(obstacles, cols)) != 0
            for group in np.split(cols, np.flatnonzero(breaks) + 1):
                if len(group) < 4:
                    continue
                x, end = int(group[0]), min(w, int(group[-1]) + 2)
                # Use only the verified paint area. The unused rows of the
                # source cell may belong to another line, frame or portrait.
                mask = np.zeros((16, end - x), bool)
                mask[2:14] = pixels[top:top+12, x:end]
                sy = np.flatnonzero(mask.any(1))
                if len(sy) < 4:
                    continue
                t = y + int(sy[0])
                b = min(h, y + int(sy[-1]) + 2)
                cast = np.zeros_like(mask)
                cast[1:, 1:] = mask[:-1, :-1]
                cast &= ~mask
                visible = slice(t-y, b-y)
                obs = a[t:b, x:end]
                shade_pixels = obs[cast[visible]]
                if not len(shade_pixels) or not np.all(shade_pixels == shade_pixels[0]):
                    continue
                shade = int(shade_pixels[0])
                ground = obs[~(mask | cast)[visible]]
                if not len(ground) or not np.all(ground == ground[0]) or ground[0] in (fg, shade) or fg == shade:
                    continue
                yield fg, top, x, end, t, b, shade, int(ground[0])


def _close_set_lines(a, bearings, occupied, matches):
    """Find full standard strokes where neighbouring rows occupy the cell margins."""
    h, w = a.shape
    if h < 12 or w < 6:
        return
    # Count actual down-right colour transitions. Both a rare local ink and
    # its cast shadow can be absent from the most frequent background colours.
    first, second = a[:-1, :-1], a[1:, 1:]
    changed = first != second
    pairs = first[changed].astype(np.uint16) * 256 + second[changed]
    if not len(pairs):
        return
    counts = np.bincount(pairs, minlength=65536).reshape(256, 256)
    top_shade = counts.max(1)
    raster = np.pad(a, ((2, 2), (0, 0)), mode="edge")
    claimed = list(occupied)
    # A small label may lose the global frequency vote to a large drawing.
    # A consistent down-right destination still identifies its ink locally.
    ranked = np.argsort(top_shade)[::-1]
    predictable = 4 * top_shade >= 3 * counts.sum(1)
    colors = np.array([fg for fg in dict.fromkeys([*ranked[:12], *ranked[predictable[ranked]]])
                       if top_shade[fg] >= 4], dtype=np.uint8)
    dll = native_scan.library() if a.dtype == np.uint8 else None
    candidates = (native_scan.rows(dll.scan_close, 8, a, colors.ctypes.data, len(colors))
                  if dll else _close_candidates(a, colors))
    for fg, top, x, end, t, b, shade, bg in candidates:
        y = top - 2
        mask = np.zeros((16, end-x), bool)
        mask[2:14] = a[top:top+12, x:end] == fg
        if any(l < end and x < r and ty < b and t < by for l, ty, r, by in claimed):
            continue
        overlaps = [i for i, m in enumerate(matches)
                    if m[0][0] < end and x < m[0][2] and m[2] < b and t < m[3]]
        if any(matches[i][0][0] <= x and end <= matches[i][0][2]
               and matches[i][2] <= t and b <= matches[i][3] for i in overlaps):
            continue
        parsed = bearings.tracked_line(mask)
        if not parsed and not overlaps:
            # The entire foreground, cast and ground agree, and no
            # existing run occupies these tightly tracked cells.
            parsed = _spaced_line(mask, bearings.strokes, compact=True)
        if not parsed:
            continue
        # Prefer a full run over a suffix on the same baseline. An
        # independently decoded column, shortcut, or neighbouring row
        # must not lose any ink. Only replace strict ink subsets.
        replace = []
        trim = {}
        for i in overlaps:
            prior, _, old_top, old_bottom, margin, *_ = matches[i]
            yy, xx = np.nonzero(prior[5])
            yy += prior[1] - margin - y
            xx += prior[0] - x
            if yy.size and y + yy.min() >= b:
                trim[i] = (b, old_bottom)
                continue
            if yy.size and y + yy.max() + 1 + int(prior[7] is not None) <= t:
                trim[i] = (old_top, t)
                continue
            if (not len(xx) or len(xx) >= mask.sum() or yy.min() < 0 or yy.max() >= 16
                    or xx.min() < 0 or xx.max() >= end-x or not mask[yy, xx].all()
                    or abs(prior[1] - margin - y) > 2):
                break
            replace.append(i)
        else:
            for i, (new_top, new_bottom) in trim.items():
                prior, image, _, _, margin, placement, limits, unsure = matches[i]
                limits = [limits[0], new_top, limits[2], new_bottom]
                left, _, right, _ = placement["bounds"]
                placement = dict(placement, bounds=[left, new_top, right, new_bottom])
                matches[i] = prior, image, new_top, new_bottom, margin, placement, limits, unsure
            for i in reversed(replace):
                del matches[i]
            overlaps = []
        if overlaps:
            continue
        origin, line = parsed
        x += origin
        base = np.full((16, 1), bg, dtype=a.dtype)
        bounds = [x, t, end, b]
        region = (x, top, end, 1, [line], mask[:, origin:], base, shade, "tracked")
        matches.append((region, raster, t, b, 2,
                        {"align": "left", "bounds": bounds}, bounds.copy(), True))
        claimed.append(bounds)
    # Reserve the usable ascent and descent for taller translated glyphs.
    # A frame or another row ends the available space.
    edges = [(m[0][0], m[2], m[0][2], m[3]) for m in matches]
    for i, (reg, image, t, b, margin, placement, limits, unsure) in enumerate(matches):
        if image is not raster:
            continue
        x, top, right = reg[:3]
        neighbours = [(t0, b0) for j, (l, t0, r, b0) in enumerate(edges)
                      if i != j and x < r and l < right]
        neighbours.extend((t0, b0) for l, t0, r, b0 in occupied if x < r and l < right)
        lo = max([0, top-margin] + [(end+t)//2 for _, end in neighbours if end <= t])
        hi = min([h, top-margin+16] + [(start+b)//2 for start, _ in neighbours if b <= start])
        bg = reg[6][0, 0]
        while t > lo and (a[t-1, x:right] == bg).all():
            t -= 1
        while b < hi and (a[b, x:right] == bg).all():
            b += 1
        bounds = [x, t, right, b]
        matches[i] = reg, raster, t, b, margin, dict(placement, bounds=bounds), bounds.copy(), unsure


def _anchor_candidates(a, colors, bearings):
    if not len(colors) or not len(bearings.anchors):
        return
    h, w = a.shape
    for fg in colors:
        pixels = np.pad(a == fg, ((4, 4), (0, 0)))
        count = len(pixels) - 11
        keys = np.ones((count, w + 1), dtype="<u2")
        for dy in range(12):
            keys[:, :w] += pixels[dy:dy + count].astype(np.uint16) << dy
        keys[:, -1] = 4098
        anchors = defaultdict(set)
        for end, width in bearings.anchors.iter(keys.tobytes().decode("utf-16-le")):
            row, end = divmod(end, w + 1)
            anchors[row].add((end + 1 - width, end + 1))
        for row, hits in anchors.items():
            if len(hits) < 2:
                continue
            band = np.zeros((16, w), bool)
            band[2:14] = pixels[row:row+12]
            cols = np.flatnonzero(band.any(0)).tolist()
            packed = np.packbits(band.T, axis=1).tobytes()
            # Longest continuously explained span starting at each ink column.
            # Decorations end a path even when their colour equals the letters'.
            paths = {}
            strokes = bearings.compact_strokes
            for left in reversed(cols):
                best = (left, 0)
                for end in range(left + 1, min(w, left + 16) + 1):
                    if packed[2*left:2*end] not in strokes:
                        continue
                    i = bisect_left(cols, end)
                    right, anchors_after = (paths.get(cols[i], (end, 0))
                                            if i < len(cols) and cols[i] - end <= 8 else (end, 0))
                    if not anchors_after and right == (cols[i] if i < len(cols) else -1):
                        right = end
                    best = max(best, (right, anchors_after + int((left, end) in hits)))
                paths[left] = best
            for left in cols:
                end, strength = paths[left]
                if strength >= 2:
                    yield fg, row, left, end


def _anchored_lines(a, bearings, occupied, matches):
    """Locate standard strokes first; verify each proposed run against its own background."""
    h, w = a.shape
    if h < 12 or w < 8:
        return
    raster = np.pad(a, ((6, 6), (0, 0)), mode="edge")
    pairs = a[:-1, :-1].astype(np.int32) * 256 + a[1:, 1:]
    transitions = np.bincount(pairs.ravel(), minlength=65536).reshape(256, 256)
    np.fill_diagonal(transitions, 0)
    candidates = []
    colors = np.flatnonzero(transitions.max(1) >= 8)
    candidates_by_row = (native_scan.anchor_rows(a, colors, bearings) if a.dtype == np.uint8 and native_scan.library()
                         else _anchor_candidates(a, colors, bearings))
    for fg, grouped in groupby(candidates_by_row, key=lambda r: r[0]):
        pixels = np.pad(a == fg, ((4, 4), (0, 0)))
        for row, runs in groupby(grouped, key=lambda r: r[1]):
            band = np.zeros((16, w), bool)
            band[2:14] = pixels[row:row+12]
            stop = previous_end = -1
            for _, _, left, end in runs:
                if left < stop:
                    continue
                # Include the last shadow and any positive first-cell bearing.
                x = max(0, left - 2)
                while x < left and band[:, x:left].any():
                    x += 1
                right = min(w, end + 1)
                ink = band[:, x:right].copy()
                if right > end:
                    ink[:, -1] = False
                if end != previous_end:
                    native_suffixes, compact_suffixes = {}, {}
                    previous_end = end
                parsed = _spaced_line(ink, bearings.strokes, compact=True,
                                      origin_x=x, suffixes=native_suffixes)
                if not parsed:
                    parsed = _spaced_line(ink, bearings.compact_strokes, native=bearings.strokes, compact=True,
                                          origin_x=x, suffixes=compact_suffixes)
                if not parsed:
                    continue
                origin, line = parsed
                x += origin
                ink = ink[:, origin:]
                if not re.search("[ぁ-ヺ一-鿿ｦ-ﾟ]", "".join(c for c, _, _ in line)):
                    continue
                # The 12-row signature has two blank ascent rows in the font cell.
                y = row - 6
                tile = raster[row:row+16, x:right]
                cast = np.zeros_like(ink)
                cast[1:, 1:] = ink[:-1, :-1]
                cast &= ~ink
                free = ~(ink | cast)
                base = np.zeros((16, 1), np.uint8)
                for sy in range(16):
                    exposed = tile[sy, free[sy]]
                    if len(exposed):
                        base[sy] = np.bincount(exposed).argmax()
                    elif sy:
                        base[sy] = base[sy-1]
                foreign = free & (tile != base)
                first, last = np.flatnonzero(ink.any(1))[[0, -1]]
                # Existing art outside the editable ascent/descent is excluded.
                lo, hi = max(0, -y), min(16, h-y)
                top = max(lo, max(np.flatnonzero(foreign[:first].any(1)), default=lo-1)+1)
                bottom = min(hi, last+1+next(iter(np.flatnonzero(foreign[last+1:].any(1))), 15-last))
                if bottom <= top:
                    continue
                visible = slice(top, bottom)
                # A border can touch a glyph's blank bearing. Preserve these
                # pixels in the clean plate. Only accept a contiguous text
                # field; an unexplained object in its middle divides the field.
                actual_cast = cast & (tile != base)
                shades, frequencies = np.unique(tile[visible][actual_cast[visible]], return_counts=True)
                if not len(shades):
                    continue
                shade = int(shades[frequencies.argmax()])
                # Glyph sprites can carry their own shadow instead of a
                # translation of the final, tightly spaced ink. Trace its
                # actual palette layer from the verified cast inside the
                # glyphs. Isolated marks and strokes of other colours stay
                # outside the stencil.
                footprint = ink | (actual_cast & (tile == shade))
                sprite_shadow = np.zeros_like(ink)
                extra = foreign & (tile == shade)
                extra[:first] = False
                extra[last+2:] = False
                if extra.any():
                    for ch, start, advance in line:
                        cell = slice(max(0, start-1), start+advance+1)
                        allowed = extra[:, cell]
                        if not allowed.any():
                            continue
                        seed = footprint[:, cell]
                        while True:
                            pad = np.pad(seed, 1)
                            adjacent = (pad[:-2, 1:-1] | pad[2:, 1:-1] |
                                        pad[1:-1, :-2] | pad[1:-1, 2:] |
                                        pad[:-2, :-2] | pad[:-2, 2:] |
                                        pad[2:, :-2] | pad[2:, 2:])
                            grown = seed | (adjacent & allowed)
                            if np.array_equal(grown, seed):
                                break
                            seed = grown
                        sprite_shadow[:, cell] |= allowed & seed
                other = np.flatnonzero((foreign & ~sprite_shadow)[first:last+1].any(0))
                if len(other) and np.any((other >= line[0][2]) &
                                         (other < line[-1][1])):
                    continue
                if shade == fg or (len(shades) > 1 and not len(other)):
                    continue
                if len(other):
                    base = np.where(ink | ((cast | sprite_shadow) & (tile == shade)), base, tile)
                t, b = y + int(top), y + int(bottom)
                if any(l < right and x < r and ty < b and t < by for l, ty, r, by in occupied):
                    continue
                bounds = [x, t, right, b]
                region = (x, row, right, 1, [line], ink, base, shade, "anchored")
                candidates.append((region, raster, t, b, 6, {"align": "left", "bounds": bounds},
                                   bounds.copy(), True))
                stop = end
    for item in sorted(candidates, key=lambda m: -int(m[0][5].sum())):
        region, _, t, b, margin, *_ = item
        x, top, right, _, _, ink, *_ = region
        replace = []
        trim = {}
        ink_top, ink_bottom = np.flatnonzero(ink.any(1))[[0, -1]] + top - margin
        for i, (prior, _, pt, pb, pm, *_) in enumerate(matches):
            if prior[2] <= x or right <= prior[0] or pb <= t or b <= pt:
                continue
            yy, xx = np.nonzero(prior[5])
            if not len(yy):
                continue
            pt_ink = prior[1] - pm + int(yy.min())
            pb_ink = prior[1] - pm + int(yy.max()) + 1 + int(prior[7] is not None)
            if pb_ink <= ink_top:
                t = max(t, min(pb, int(ink_top)))
                trim[i] = pt, min(pb, t)
                continue
            if ink_bottom + 2 <= pt_ink:
                b = min(b, max(pt, int(ink_bottom+2)))
                trim[i] = max(b, pt), pb
                continue
            yy += prior[1] - pm - top + margin
            xx += prior[0] - x
            if (not len(xx) or xx.min() < 0 or xx.max() >= right-x or yy.min() < 0
                    or yy.max() >= 16 or not ink[yy, xx].all() or len(xx) >= ink.sum()):
                break
            replace.append(i)
        else:
            for i, (lo, hi) in trim.items():
                prior, image, _, _, pm, place, limits, uncertain = matches[i]
                lim = [limits[0], lo, limits[2], hi]
                if place:
                    place = dict(place, bounds=[place["bounds"][0], lo, place["bounds"][2], hi])
                matches[i] = prior, image, lo, hi, pm, place, lim, uncertain
            for i in reversed(replace):
                del matches[i]
            bounds = [x, t, right, b]
            matches.append((region, raster, t, b, margin, {"align": "left", "bounds": bounds},
                            bounds.copy(), True))


def _bridge_lines(a, matches, bearings, occupied):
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


def _paragraph_matches(a, matches):
    """Join wrapped prose only when the whole editable rectangle is explained."""
    rows = {}
    origins = sorted({m[0][0] for m in matches})
    for i, (region, _, _, _, margin, placement, _, _) in enumerate(matches):
        x, top, _, _, (line,), _, base, _, font = region
        value = "".join(ch for ch, _, _ in line)
        if (placement and placement["align"] == "left" and font != 4
                and len(value.strip()) >= 4 and re.search("[ぁ-ゖ]", value)
                and not re.search(r"[→←↑↓◆★※【】［］\[\]]", value)):
            origin = next(v for v in origins if x-2 <= v <= x)
            rows[origin, top - margin] = i, value
    consumed = set()
    for x, y in sorted(rows, key=lambda pos: (pos[1], pos[0])):
        pitch = next((step for step in (16, 15, 14, 13, 12) if (x, y+step) in rows), 16)
        group = []
        pos = y
        single_column = True
        col = x
        while (col, pos) in rows:
            i, value = rows[col, pos]
            if i in consumed:
                break
            group.append(i)
            if value.rstrip().endswith(("。", "！", "？", "」", "』", "!", "?", "ます", "です", "ません")):
                break
            # Short, independently aligned menu labels often share a left
            # edge. Require a continuation or a line filled to the last cell.
            r, _, t, b, *_ = matches[i]
            edge = r[2]
            gutter = np.flatnonzero((a[t:b, edge:] != r[6][0, 0]).any(0))
            space = int(gutter[0]) if len(gutter) else a.shape[1] - edge
            has_sibling = any(m[0][0] >= edge and m[2] < b and t < m[3] for m in matches)
            if has_sibling:
                break
            single_column &= not len(gutter)
            if not single_column and space > 16 and not re.search(
                r"(?:[のをにがはとでてもへな、，]|ため|から|だが|よる|ながら|した|する)$", value.rstrip()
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
            if re.search(r"[:：]", rows[col, pos][1]):
                break
        if len(group) < 2:
            continue
        # Text and shadows from any other field (including a price or icon)
        # invalidate the rectangle, even when successive labels share an x.
        regions = [matches[i][0] for i in group]
        x = min(r[0] for r in regions)
        right = max(r[2] for r in regions)
        width = right - x
        shadow = regions[0][7]
        bg = regions[0][6][8, 0]
        mask = np.zeros((16 * len(group), width), bool)
        shades = np.zeros_like(mask)
        lines = []
        for j, (i, r) in enumerate(zip(group, regions)):
            if r[7] != shadow or np.bincount(r[6].ravel()).argmax() != bg:
                break
            dx = r[0] - x
            area = np.s_[j*16:(j+1)*16, dx:r[2]-x]
            mask[area] = r[5]
            line = r[4][0].copy()
            if dx:
                line = [(ch, start + dx, adv) if k else (ch, 0, adv + dx)
                        for k, (ch, start, adv) in enumerate(line)]
            lines.append(line)
            if shadow is not None:
                tile = matches[i][1][r[1]:r[1]+16, r[0]:r[2]]
                if r[-1] == "anchored":
                    shades[area] = (tile == shadow) & (tile != r[6]) & ~r[5]
                else:
                    shades[area][1:, 1:] = r[5][:-1, :-1] & ~r[5][1:, 1:]
                lo, hi = matches[i][2:4]
                start = y + j*pitch
                shades[area][:max(0,lo-start)] = False
                shades[area][hi-start:] = False
        else:
            t, b = matches[group[0]][2], matches[group[-1]][3]
            physical = np.zeros((pitch*(len(group)-1)+16, width), bool)
            covered = np.zeros_like(physical)
            for j, r in enumerate(regions):
                physical[j*pitch:j*pitch+16] |= mask[j*16:(j+1)*16]
                covered[j*pitch:j*pitch+16] |= shades[j*16:(j+1)*16]
            covered |= physical
            cut = slice(t-y, b-y)
            actual = a[t:b, x:right]
            permitted = np.ones_like(physical)
            indents = [r[0]-x if r[0]-x > 2 else 0 for r in regions]
            for j, indent in enumerate(indents):
                permitted[j*pitch:(j+1)*pitch if j+1<len(group) else None, :indent] = False
            clean = np.full((len(physical), 1), bg, dtype=a.dtype)
            for sy, (row, free) in enumerate(zip(actual, permitted[cut] & ~covered[cut])):
                exposed = row[free]
                if exposed.size:
                    clean[t-y+sy] = exposed[0]
            if not np.array_equal((actual != clean[cut]) & permitted[cut], covered[cut] & permitted[cut]):
                continue
            if shadow is not None and np.any(actual[(covered & ~physical)[cut]] != shadow):
                continue
            # Keep the physical newlines and the largest jointly verified
            # blank margin available for an edited translation.
            extra = min(matches[i][6][2] for i in group)
            if extra > right:
                dirty = np.flatnonzero((a[t:b, right:extra] != bg).any(0))
                extra = right + int(dirty[0]) if len(dirty) else extra
            bounds = [x, t, max(right, extra), b]
            # Sampling uses 16-row font cells even when the source leading
            # is tighter. Keep the physical pitch for the existing renderer.
            raster = np.full((len(mask), right), bg, dtype=a.dtype)
            background = np.full((len(mask), width if any(indents) else 1), bg, dtype=a.dtype)
            for j, i in enumerate(group):
                r, original = matches[i][:2]
                background[j*16:(j+1)*16] = clean[j*pitch:j*pitch+16]
                raster[j*16:(j+1)*16, x:right] = clean[j*pitch:j*pitch+16]
                raster[j*16:(j+1)*16, r[0]:r[2]] = original[r[1]:r[1]+16, r[0]:r[2]]
                if indents[j]:
                    start = y + j*pitch
                    lo, hi = max(0, -start), min(16, len(a)-start)
                    protected = a[start+lo:start+hi, x:r[0]]
                    background[j*16+lo:j*16+hi, :indents[j]] = protected
                    raster[j*16+lo:j*16+hi, x:r[0]] = protected
            region = (x, 0, right, len(lines), lines, mask,
                      background, shadow, "anchored")
            placement = {"align": "left", "bounds": bounds}
            if any(indents):
                placement["row_indents"] = indents
            yield region, raster, t, b, -y, placement, bounds.copy(), False, pitch
            consumed.update(group)
    yield from ((*m, 16) for i, m in enumerate(matches) if i not in consumed)


def _free_matches(a, matcher, occupied, column_hints, indexed, palette):
    matches = []
    single = _single_picture_line(a, matcher) if not occupied else None
    if single:
        region, raster, y, bottom, _margin = single
        x, top, right, _, (line,), _, base, _, _ = region
        left = x
        if base.shape[1] == 1 and indexed is not None:
            while left and np.array_equal(raster[top : top + 16, left - 1], base[:, 0]):
                left -= 1
        width = sum(ch[2] for ch in line)
        center = 2 * x + width
        centered = abs(center - left - right) <= 2 and left < x
        l = max(left, center - right) if centered else x
        r = center - l if centered else right
        matches.append(
            (
                *single,
                {
                    "align": "center" if centered else "left",
                    "bounds": [l, y, r, bottom],
                },
                [left, y, right, bottom],
                True,
            )
        )
    else:
        matches.extend(_panel_lines(a, matcher, occupied, column_hints))
        matches.extend(_short_strip_lines(a, matcher, occupied))
        if indexed is not None:
            matches.extend(
                _dithered_panel_lines(
                    a,
                    palette,
                    indexed.info.get("transparency"),
                    matcher,
                    occupied,
                )
            )
    return matches


def _cell_patterns(bearings):
    # The font raster occupies rows 2..13 of the 16-pixel EasyRPG cell.
    patterns = defaultdict(lambda: defaultdict(list))
    for bits, variants in bearings.strokes.items():
        stroke = np.unpackbits(np.frombuffer(bits, np.uint8)).reshape(-1, 16).T
        if stroke[:2].any() or stroke[14:].any():
            continue
        for ch, bearing, width in variants:
            if (
                not (width in (6, 12) or (3 <= width < 6 and not ch.isalnum()))
                or bearing + stroke.shape[1] > width
            ):
                continue
            mask = np.zeros((12, width), np.uint8)
            mask[:, bearing : bearing + stroke.shape[1]] = stroke[2:14]
            columns = mask.T @ (1 << np.arange(12, dtype=np.uint16))
            if width == 6 and unicodedata.category(ch).startswith("P"):
                # Tightly tracked labels may spend only the ink width and its
                # shadow on punctuation between two ordinary font cells.
                tight = max(3, stroke.shape[1] + 1)
                if tight < width and bearing + tight <= width:
                    compact = columns[bearing : bearing + tight]
                    patterns[tight][compact.tobytes()].append(
                        (ch, "full", mask[:, bearing : bearing + tight])
                    )
            if width == 12 and mask[-1].any():
                # A dark final scanline can use the same palette index as the shadow.
                patterns[width][(columns & 2047).tobytes()].append(
                    (ch, "last_row", mask)
                )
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
            difference = int(
                np.count_nonzero(mask != ink) + np.count_nonzero(cast != shades)
            )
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
                        (
                            x,
                            y,
                            cell_width,
                            ch,
                            mode == "left_clip",
                            bg,
                            shadow,
                            int(visible.sum()),
                        )
                    )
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
                (
                    r["x"] + sum(advances),
                    r["y"] - r.get("clip_top", 0) + 2,
                    advances[-1],
                    r["shadow"],
                )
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
            source_shadow=zlib.compress(np.packbits(source_shadow).tobytes()).hex(),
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


def _join_cell_runs(regions, pixels, palette, tables):
    """Join a recovered glyph run to its continuation on the same 16px baseline."""
    groups = defaultdict(list)
    for r in regions:
        if (r.get("kind") == "fixed" and len(r["advances"]) == 1
                and not r.get("spills") and not r.get("cell_review")
                and not r.get("preserved_pixels") and "local_palette" not in r
                and default_placement(r)["align"] == "left"):
            groups[r["y"] - r.get("clip_top", 0)].append(r)
    for top, line in groups.items():
        run = []
        for r in sorted(line, key=lambda item: item["x"]):
            if run:
                last = run[-1]
                left = _plain_lines(_styled_lines(last["text"]))[0]
                right = _plain_lines(_styled_lines(r["text"]))[0]
                touches = last["x"] + sum(last["advances"][0]) == r["x"]
                # A clipped cell matcher can find a suffix or prefix after the
                # other matcher has claimed its neighbour. Keep UI fields apart.
                continuation = (
                    re.search(r"[\u3041-\u30ff\u3400-\u9fff]$", left)
                    and re.match(r"[\u3041-\u30ff\u3400-\u9fff]", right)
                    and (len(left) == 1 or re.match(r"[ぁ-ゖ]", right)
                         or (re.search(r"[ァ-ヺー]$", left) and re.match(r"[ァ-ヺー]", right)))
                )
                if (not touches or not continuation
                        or not any(p.get("clip_top") == 2 and "source_shadow" in p for p in (last, r))
                        or last["atlas"] != r["atlas"]
                        or any(c in left + right for c in "[]［］【】←→↑↓")
                        or any(other is not r and other["x"] == r["x"]
                               and 0 < abs(other["y"] - r["y"]) <= 18 for other in regions)):
                    run = []
            run.append(r)
            if len(run) < 2:
                continue
            first, second = run[-2:]
            # Both erase masks must describe the same flat area, including
            # the gap between the top edges of differently clipped cells.
            bases = [zlib.decompress(bytes.fromhex(p["background"])) for p in (first, second)]
            if len(set(bases[0] + bases[1])) != 1:
                run = [r]
                continue
            x = first["x"]
            y = min(first["y"], second["y"])
            end = second["x"] + second["width"]
            bottom = max(p["y"] + p["height"] for p in (first, second))
            width = end - x
            source = np.full((16, width), bases[0][0], dtype=np.uint8)
            source[y-top:bottom-top] = pixels[y:bottom, x:end]
            ink = np.zeros_like(source, dtype=bool)
            verified_shadow = np.zeros_like(ink)
            advances = []
            text = []
            active = "0"
            styles = {}
            collision = False
            for part in (first, second):
                offset = part["x"] - x
                sw = part["width"]
                bits = zlib.decompress(bytes.fromhex(part["ink"]))
                mask = np.unpackbits(np.frombuffer(bits, np.uint8))[:16*sw].reshape(16, sw)
                ink[:, offset:offset+sw] |= mask.astype(bool)
                if "source_shadow" in part:
                    bits = zlib.decompress(bytes.fromhex(part["source_shadow"]))
                    verified_shadow[:, offset:offset+sw] |= np.unpackbits(
                        np.frombuffer(bits, np.uint8))[:16*sw].reshape(16, sw).astype(bool)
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
                offset = 0
                for part in (first, second):
                    for (ch, _), advance in zip(_styled_lines(part["text"])[0], part["advances"][0]):
                        letters.append((ch, offset, advance))
                        offset += advance
                sampled = _sample_styles((0, 0, width, 1, [letters], ink, source[:, :1],
                                          first["shadow"], None), source, palette, tables)
                text = [sampled["text"]]
                styles = sampled["styles"]

            shadows = (source != bases[0][0]) & ~ink
            # Protect icons, borders and all other unexplained pixels inside
            # the proposed union, even if the two advance boxes touch.
            cast = np.zeros_like(ink)
            cast[1:, 1:] = ink[:-1, :-1]
            if np.any(shadows & ~(cast | verified_shadow)):
                run = [r]
                continue
            bounds = [x, y, default_placement(second)["bounds"][2], bottom]
            if collision:
                first["atlas"] = sampled["atlas"]
            first.update(x=x, y=y, width=width, height=bottom-y, clip_top=y-top,
                         background=zlib.compress(bytes([bases[0][0]])*16).hex(),
                         text="".join(text), advances=[advances], styles=styles,
                         ink=zlib.compress(np.packbits(ink).tobytes()).hex(),
                         ink_palette=zlib.compress(source[ink].tobytes()).hex(),
                         source_shadow=zlib.compress(np.packbits(shadows).tobytes()).hex(),
                         source_shadow_colors=zlib.compress(source[shadows].tobytes()).hex(),
                         placement={"align": "left", "bounds": bounds}, limits=bounds.copy())
            first.pop("shadow_palette", None)
            regions.remove(second)
            run = [first]


def _align_cell_fields(image, regions, image_scale=None):
    # The residual matcher stores the source ink cell even when the editable
    # field is wider. Measure its blank margins on the unmodified raster.
    frames = defaultdict(list)
    for region in regions:
        frames[region.get("frame")].append(region)
    changed = False
    for frame, siblings in frames.items():
        labels = [
            r
            for r in siblings
            if r.get("clip_top") == 2
            and "source_shadow" in r
            and len(r["advances"]) == 1
        ]
        if len(labels) < 2 or all("placement" in r for r in labels):
            continue
        scale = image_scale or siblings[0].get("scale", 1)
        pixels = np.asarray(image)[::scale, ::scale]
        left, right = 0, pixels.shape[1]
        if frame:
            cols, _ = siblings[0]["grid"]
            width = right // cols
            left = ((frame - 1) % cols) * width
            right = left + width
        measures = []
        for r in labels:
            x, y, w, h = (r[k] for k in ("x", "y", "width", "height"))
            # Exact cells are recognized on indexed rasters with a flat base.
            # Beside the label, every scanline must agree on the blank colour.
            strip = pixels[y : y + h, left:right]
            patch = strip[:, x - left : x - left + w]
            if strip.ndim == 2:
                colors, counts = np.unique(patch, return_counts=True)
                blocked = (strip != colors[counts.argmax()]).any(axis=0)
            else:
                colors, counts = np.unique(
                    patch.reshape(-1, patch.shape[-1]), axis=0, return_counts=True
                )
                blocked = (strip != colors[counts.argmax()]).any(axis=(0, 2))
            before = np.flatnonzero(blocked[: x - left])
            after = np.flatnonzero(blocked[x - left + w :])
            lo = left + int(before[-1]) + 1 if before.size else left
            hi = x + w + int(after[0]) if after.size else right
            for other in siblings:
                if other is r:
                    continue
                l, t, end, b = default_placement(other)["bounds"]
                if t < y + h and y < b:
                    if end <= x:
                        lo = max(lo, (end + x + 1) // 2)
                    elif l >= x + w:
                        hi = min(hi, (x + w + l) // 2)
            end = x + sum(r["advances"][0])
            measures.append((x, x + end, end, y, lo, hi))
        for i, r in enumerate(labels):
            if "placement" in r:
                continue
            align, certain = _field_alignment(measures, i)
            if not certain:
                continue
            x, mid, end, y, lo, hi = measures[i]
            bottom = y + r["height"]
            start, stop = lo, hi
            if align == 0:
                start = x
            elif align == 2:
                stop = end
            elif abs(mid - lo - hi) > 2:
                # An off-centre column of labels still shares its own centre.
                start = max(lo, mid - hi)
                stop = mid - start
            r.update(
                placement={
                    "align": ("left", "center", "right")[align],
                    "bounds": [start, y, stop, bottom],
                },
                limits=[lo, y, hi, bottom],
                uncertain=False,
            )
            changed = True
    return changed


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
):
    if profiles is None:
        profiles = _profiles(engine_fonts)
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
        palette = np.array(image.getpalette(), dtype=np.uint8).reshape(-1, 3)
    scale = 1
    saved_scale = next((r["scale"] for r in existing), None)
    if not sheet and saved_scale != 1 and not (image.width % 2 or image.height % 2):
        small = a[::2, ::2]
        if np.array_equal(small.repeat(2, 0).repeat(2, 1), a):
            a = small
            scale = 2
    h, w = a.shape
    if indexed is not None and 8 <= h <= 12 and not existing:
        strip = small_strip(a, palette, tables, _sample_styles)
        if strip:
            return image, scale, [strip]
    regions = []
    bands = ()
    if indexed is not None and not sheet:
        if h == 32 or (w, h) == (320, 80):
            bands = (0,)
        elif (w, h) == (320, 240):
            bands = (0, 80, 160)
    if bearings is None:
        bearings = _first_bearings(profiles)
    for band in bands:
        if h == 240:
            # A full screen can put a menu label on a dialogue baseline by
            # coincidence. Only treat a visibly framed window as a standard box.
            panel = a[band : band + 80]
            side_edges = panel[:, 1:] != panel[:, :-1]
            frame_seams = (panel[1:, 8:-8] != panel[:-1, 8:-8]).all(axis=1)
            if not (
                side_edges[:, :7].any(axis=1).sum() >= 40
                and side_edges[:, -7:].any(axis=1).sum() >= 40
                and frame_seams[:4].any()
                and frame_seams[-4:].any()
            ):
                continue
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
            found = _region(a, x, band + 8, right, nlines, profiles)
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
                    ink_colors = np.unique(
                        a[band + 8 : band + 8 + nlines * 16, x:right][region[5]]
                    )
                    if np.isin(box[excluded], ink_colors).any():
                        continue
                hits.append(found)
        if h == 32 and not hits and w > 16:
            found = _system_window_line(a, palette, window_tiles, profiles, bearings)
            if not found:
                found = _patterned_strip(a, palette, 8, w - 8, profiles)
            if found:
                hits.append(found)
        if hits:
            _, region = max(hits, key=lambda pair: pair[0])
            if nlines == 1 and _KEYCAP.search("".join(ch for ch, _, _ in region[4][0])):
                x, y, end = region[:3]
                bounds = [x, y, end, y + 16]
                for sub, _, _, _, _, placement, limits, _ in _separate_shortcuts(
                    [(region, a, y, y + 16, 0, None, bounds, False)]
                ):
                    r = _sample_styles(sub, a, palette, tables)
                    r.update(kind="fixed", placement=placement, limits=limits)
                    regions.append(r)
            else:
                regions.append(_sample_styles(region, a, palette, tables))
    if indexed is not None and not sheet and not regions and h != 32:
        hit = _system_window_line(a, palette, window_tiles, profiles, bearings)
        if hit:
            region = _sample_styles(hit[1], a, palette, tables)
            region["kind"] = "fixed"
            regions.append(region)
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
    occupied.extend(
        (r["x"], r["y"], r["x"] + r["width"], r["y"] + r["height"]) for r in regions
    )
    menu = []
    if indexed is not None:
        for item in _bulleted_menu_lines(a, profiles):
            x, y, right = item[0][:3]
            if any(
                l < right and x < r and t < y + 16 and y < b for l, t, r, b in occupied
            ):
                continue
            menu.append(item)
            occupied.append((x, y, right, y + 16))
    # Keep separately editable controls when the same pixels also decode as
    # one mixed-font line. Only retry candidates that actually used this table.
    free_args = (column_hints, indexed, palette if indexed is not None else None)
    matcher = _ImageLineMatcher((*profiles, bearings.mixed), bearings)
    matches = _free_matches(a, matcher, occupied.copy(), *free_args)
    if any(item[0][-1] is bearings.mixed for item in matches):
        matcher.profiles = profiles
        separate = _free_matches(a, matcher, occupied.copy(), *free_args)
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
    if indexed is not None:
        _close_set_lines(a, bearings, occupied, matches)
    taken = occupied + [(m[0][0], m[2], m[0][2], m[3]) for m in matches]
    matches.extend(_segmented_strip_lines(a, bearings, taken))
    if indexed is not None:
        _anchored_lines(a, bearings, occupied, matches)
        _bridge_lines(a, matches, bearings, occupied)
    editable = list(_separate_shortcuts(menu + matches))
    for (
        region,
        padded,
        y,
        bottom,
        margin,
        placement,
        limits,
        unsure,
        pitch,
    ) in (_paragraph_matches(a, editable) if indexed is not None else ((*m, 16) for m in editable)):
        x, top, right, n, lines, ink, base, shadow, profile = region
        if indexed is None:
            ids = np.unique(a[y:bottom, x:right])
            if len(ids) > 256:
                continue
            first_row = y - (top - margin)
            if not np.isin(base[first_row : first_row + bottom - y], ids).all():
                continue
            local = (
                np.searchsorted(ids, padded[top : top + 16, x:right])
                .clip(0, len(ids) - 1)
                .astype(np.uint8)
            )
            background = (
                np.searchsorted(ids, base).clip(0, len(ids) - 1).astype(np.uint8)
            )
            local_shadow = None if shadow is None else int(np.searchsorted(ids, shadow))
            local_region = (
                0,
                0,
                right - x,
                n,
                lines,
                ink,
                background,
                local_shadow,
                profile,
            )
            reg = _sample_styles(local_region, local, colors[ids, :3], tables)
            reg["x"] = x
        else:
            reg = _sample_styles(region, padded, palette, tables)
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
            reg.update(placement=placement, limits=limits, uncertain=unsure)
        regions.append(reg)
    if indexed is not None:
        regions.extend(
            _remaining_cells(a, palette, tables, bearings, [*existing, *regions])
        )
        _join_cell_runs(regions, a, palette, tables)
        if h >= 10:
            regions.extend(small_regions(a, palette, tables, [*existing, *regions], _sample_styles))
    return (
        (image, scale, sorted(regions, key=lambda r: (r["y"], r["x"])))
        if regions
        else None
    )


def graphic_path(root, filename):
    return root / filename if "/" in filename else root / "Picture" / filename


def default_placement(region):
    if "center_layout" in region:
        return region["center_layout"]
    x, y, w, h = (region[k] for k in ("x", "y", "width", "height"))
    return region.get("placement", {"align": "left", "bounds": [x, y, x + w, y + h]})


def placement_limits(region):
    x, y = region["x"], region["y"]
    original = region.get("placement", {}).get("bounds", [x, y, x + region["width"], y + region["height"]])
    return region.get("text_space", region.get("limits", original))


def _verify_text_spaces(assets, folder, measured=()):
    """Measure drawable margins on the untouched raster, independent of the erase box."""
    groups = defaultdict(list)
    for region in assets.values():
        groups[region["file"]].append(region)
    for filename, siblings in groups.items():
        if filename not in measured:
            _verify_file_spaces(siblings, lambda: load_image((folder / filename).read_bytes()))


def _verify_file_spaces(siblings, read_image, image_scale=None):
    image = None
    boxes = [r.get("limits", default_placement(r)["bounds"]) for r in siblings]
    for region, box in zip(siblings, boxes):
        region.pop("text_space", None)
        region.pop("margin_obstacles", None)
        x, y, w, h = (region[k] for k in ("x", "y", "width", "height"))
        right, bottom = x + w, y + h
        if (region.get("kind") != "fixed" or "placement" not in region
                or box != [x, y, right, bottom] or region["placement"]["bounds"] != box
                or "local_palette" in region or region.get("cell_review")):
            continue
        if image is None:
            image = read_image()
            indexed = _indexed(image)
            if indexed is None:
                # Local palettes are sorted RGBA, including the alpha channel.
                rgba = np.asarray(image.convert("RGBA"))
                raster = rgba.view(">u4")[:, :, 0]
            else:
                raster = np.asarray(indexed)
        scale = image_scale if image_scale is not None else region["scale"]
        pixels = raster[::scale, ::scale]
        height, width = pixels.shape
        cols, rows = region.get("grid", (1, 1))
        fw, fh = width // cols, height // rows
        left_edge, top_edge = x // fw * fw, y // fh * fh
        left, end = left_edge, left_edge + fw
        # Keep every neighbouring field's horizontal slot, even when its
        # letters end early. Never cross a frame or a non-background pixel.
        for other, (l, t, r, b) in zip(siblings, boxes):
            if other is region or b <= y or t >= bottom:
                continue
            if r <= x:
                left = max(left, r)
            elif l < x:
                left = x
            if l >= right:
                end = min(end, l)
            elif r > right:
                end = right
        pitch = region.get("row_pitch", 16)
        clip = region.get("clip_top", 0)
        tiles = np.frombuffer(zlib.decompress(bytes.fromhex(region["background"])),
                              np.uint8).reshape(len(region["advances"]), 16, -1)
        if pitch > 16 or tiles.shape[2] not in (1, w):
            continue
        background = np.concatenate([tile[clip:clip+pitch] for tile in tiles[:-1]]
                                    + [tiles[-1, clip:]])[:h]
        if len(background) != h:
            continue
        if indexed is None:
            palette = np.unique(raster[y*scale:bottom*scale, x*scale:right*scale])
            if len(palette) > 256 or background.max() >= len(palette):
                continue
            background = palette[background]
        # Compare every physical pixel of each logical column at enlarged scales.
        band = raster[y*scale:bottom*scale]
        def scan_margin(l, r, edge):
            mismatch = band[:, l*scale:r*scale] != edge.repeat(scale)[:, None]
            blocked = mismatch.reshape(h, scale, r-l, scale).any(axis=(1, 3))
            # A few pixels on a bevel or on the adjoining baseline need not
            # reserve an entire column. Keep those pixels individually protected.
            interior = blocked[1:-1] if indexed is not None and h >= 4 else blocked
            return blocked, np.flatnonzero(interior.any(axis=0))

        left_start = left
        left_mask, barriers = scan_margin(left, x, background[:, 0])
        if barriers.size:
            left += int(barriers[-1]) + 1
        right_mask, barriers = scan_margin(right, end, background[:, -1])
        if barriers.size:
            end = right + int(barriers[0])
        align = region["placement"]["align"]
        if align == "center":
            margin = min(x-left, end-right)
            left, end = x-margin, right+margin
        elif align == "right":
            end = right
        else:
            left = x
        obstacles = []

        def protect_runs(py, l, blocked):
            if not blocked.any():
                return
            changes = np.flatnonzero(np.diff(blocked, prepend=False, append=False))
            obstacles.extend([py, l + int(start), l + int(stop)]
                             for start, stop in changes.reshape(-1, 2))

        left_fringe = left_mask[:, left-left_start:]
        right_fringe = right_mask[:, :end-right]
        for l, mask in ((left, left_fringe), (right, right_fringe)):
            for dy in (0, h - 1):
                protect_runs(y + dy, l, mask[dy])

        # Test extra vertical padding over at least the old, wholly clean
        # width. In newly available corners keep any non-background pixels.
        dirty_left = np.flatnonzero(left_fringe.any(axis=0))
        dirty_right = np.flatnonzero(right_fringe.any(axis=0))
        clean_left = left + int(dirty_left[-1]) + 1 if dirty_left.size else left
        clean_end = right + int(dirty_right[0]) if dirty_right.size else end
        if align == "center":
            margin = min(x - clean_left, clean_end - right)
            clean_left, clean_end = x - margin, right + margin
        top, base = y, bottom
        for step, edge in ((-1, background[0]), (1, background[-1])):
            stripe = np.pad(np.broadcast_to(edge, (w,)), (x-left, end-right),
                            mode="edge").repeat(scale)
            for dy in range(2):
                row = y-1-dy if step < 0 else bottom+dy
                if not top_edge <= row < top_edge + fh:
                    break
                mismatch = raster[row*scale:(row+1)*scale, left*scale:end*scale] != stripe
                blocked = mismatch.reshape(scale, end-left, scale).any(axis=(0, 2))
                if blocked[clean_left-left:clean_end-left].any():
                    break
                if blocked.any():
                    protect_runs(row, left, blocked)
                if step < 0:
                    top = row
                else:
                    base = row + 1
        if obstacles:
            region["margin_obstacles"] = obstacles
        if [left, top, end, base] != box:
            region["text_space"] = [left, top, end, base]


def _center_strip_bounds(region):
    if "\n" in region["text"] or region.get("cell_review"):
        return None
    placement = region.get("placement")
    if placement and (not region.get("uncertain") or placement["align"] not in ("left", "center")):
        return None
    x, y = region["x"], region["y"]
    box = region.get("limits", [x, y, x + region["width"], y + region["height"]])
    if box[1:] == [y, x + region["width"], y + region["height"]]:
        return box
    return None


def _strip_header(path):
    """Read peer geometry and palette without decoding its sheet of pixels."""
    if path.suffix.lower() == ".xyz":
        with path.open("rb") as f:
            header = f.read(8)
            if header[:4] == b"XYZ1":
                size = struct.unpack_from("<HH", header, 4)
                decoder = zlib.decompressobj()
                palette = bytearray()
                while len(palette) < 768:
                    chunk = f.read(1024)
                    if not chunk:
                        raise ValueError(f"Incomplete XYZ palette: {path}")
                    palette.extend(decoder.decompress(chunk, 768 - len(palette)))
                return size, np.frombuffer(palette, np.uint8).reshape(-1, 3)
    with Image.open(path) as image:
        if image.mode == "P" and image.palette is not None:
            mode, data = image.palette.getdata()
            # Pillow's getpalette() decodes the image; convert just its raw palette.
            sample = Image.new("P", (1, 1))
            sample.putpalette(data, mode)
            return image.size, np.asarray(sample.getpalette(), np.uint8).reshape(-1, 3)
        return image.size, None


def _infer_center_layouts(assets, original_folder, headers=None):
    frames = defaultdict(list)
    for region in assets.values():
        region.pop("center_layout", None)
        frames[region["file"], region.get("frame")].append(region)

    families = defaultdict(list)
    cached_file = None
    for (filename, frame), regions in frames.items():
        for region in regions:
            x, y = region["x"], region["y"]
            lines = _styled_lines(region["text"])
            advances = region["advances"]
            placement = region.get("placement", {})
            if len(lines) > 1 and not placement.get("row_indents") and placement.get("align", "left") == "left":
                # Identical starts (lists) and identical lengths give no evidence
                # of centering. Measure the pen after the literal layout padding.
                starts, axes, prefixes = [], [], []
                for line, widths in zip(lines, advances):
                    text = "".join(ch for ch, _ in line)
                    prefix = text[:len(text) - len(text.lstrip(" 　"))]
                    prefixes.append(prefix)
                    if len(prefix) < len(text):
                        start = x + sum(widths[:len(prefix)])
                        starts.append(start)
                        axes.append(start + x + sum(widths))
                if len(axes) >= 2 and max(starts) - min(starts) >= 3 and max(axes) - min(axes) <= 2:
                    axis = int(np.median(axes))
                    l, t, r, b = placement.get("bounds", [x, y, x+region["width"], y+region["height"]])
                    bounds = [max(l, axis-r), t, min(r, axis-l), b]
                    if bounds[0] < bounds[2]:
                        region["center_layout"] = {"align": "center", "bounds": bounds, "source_padding": prefixes}
            box = _center_strip_bounds(region) if len(regions) == 1 else None
            if box is None:
                continue
            left, top, right, bottom = box
            scale = region["scale"]
            cols, rows = region.get("grid", (1, 1))
            if filename != cached_file:
                size, sheet_palette = (headers[filename] if headers is not None and filename in headers
                                       else _strip_header(original_folder / filename))
                sheet = None
                cached_file = filename
            fw, fh = size[0] // scale // cols, size[1] // scale // rows
            if fh > region["height"] + 16:
                continue
            ox = ((frame-1) % cols) * fw if frame else 0
            oy = ((frame-1) // cols) * fh if frame else 0
            background = zlib.decompress(bytes.fromhex(region["background"]))
            if len(background) != 16:
                continue
            palette = sheet_palette
            if palette is None:
                if sheet is None:
                    sheet = load_image((original_folder / filename).read_bytes())
                image = sheet.crop((ox*scale, oy*scale, (ox+fw)*scale, (oy+fh)*scale)) if frame else sheet
                indexed = _indexed(image)
                if indexed is None:
                    indexed = _indexed(image.crop(((x-ox)*scale, (y-oy)*scale,
                                                   (right-ox)*scale, (bottom-oy)*scale)))
                if indexed is None:
                    continue
                palette = np.asarray(indexed.getpalette(), np.uint8).reshape(-1, 3)
            text = "".join(ch for ch, _ in lines[0])
            prefix = text[:len(text) - len(text.lstrip(" 　"))]
            padding = sum(advances[0][:len(prefix)])
            # Share evidence across canvas widths, but keep different panel margins,
            # palette colours and compact East Asian typography in separate groups.
            compact = any(unicodedata.east_asian_width(ch) == "H" for ch in text)
            style = (scale, region.get("font_size", 12), fh, top-oy, bottom-oy, left-ox, ox+fw-right,
                     palette[list(background)].tobytes(), compact,
                     palette[region["shadow"]].tobytes() if region["shadow"] is not None else None)
            families[style].append((region, x+padding-left, sum(advances[0])-padding, right-left, prefix))

    for samples in families.values():
        em = samples[0][0].get("font_size", 12)
        # Copied bitmaps must not multiply a vote for one layout.
        shapes = {(start, width, span) for _, start, width, span, _ in samples}
        near = [(a, w, 2*a+w-s) for a, w, s in shapes if abs(2*a+w-s) <= 2*em]
        consensus = (len(near) * 3 >= len(shapes) * 2 and len({a for a, _, _ in near}) >= 3
                     and max((w for _, w, _ in near), default=0) - min((w for _, w, _ in near), default=0) >= 2*em)
        precise = [delta for _, _, delta in near if abs(delta) <= 2]
        offset = int(np.median(precise)) if precise else 0
        anchors = defaultdict(list)
        for start, width, span in shapes:
            anchors[span, start].append(width)
        for region, start, width, span, prefix in samples:
            if region.get("placement", {}).get("align") == "center":
                continue
            delta = 2*start + width - span
            if abs(delta) > (2*em if consensus else 4) or (not consensus and min(start, span-start-width) < em):
                continue
            # One grid-snapped start can serve two similar centred lengths.
            # Repeated starts across substantially different widths in the same
            # panel are stronger evidence for a fixed left edge.
            stable_width = 2 * em if consensus else em
            if any(abs(w-width) >= stable_width for a in range(start-1, start+2) for w in anchors[span, a]):
                continue
            l, t, r, b = region.get("limits", default_placement(region)["bounds"])
            axis = l + r + (offset if consensus else 0)
            region["center_layout"] = {"align": "center", "bounds": [max(l, axis-r), t, min(r, axis-l), b]}
            if prefix:
                region["center_layout"]["source_padding"] = [prefix]


def manual_placement_limits(region, image_size):
    cols, rows = region.get("grid", (1, 1))
    width = image_size[0] // region["scale"] // cols
    height = image_size[1] // region["scale"] // rows
    frame = region["frame"] - 1 if region.get("grid") and region.get("frame") else 0
    left, top = frame % cols * width, frame // cols * height
    return [left, top, left + width, top + height]


def checked_placement(region, setting, image_size):
    limits = manual_placement_limits(region, image_size)
    bounds = setting.get("bounds")
    if (
        setting.get("align") not in ("left", "center", "right")
        or not isinstance(bounds, list)
        or len(bounds) != 4
        or not all(type(v) is int for v in bounds)
        or not (
            limits[0] <= bounds[0] < bounds[2] <= limits[2]
            and limits[1] <= bounds[1] < bounds[3] <= limits[3]
        )
    ):
        raise PictureLayoutError(region, 1, 0, "排版范围超出可用区域")
    return setting


def load_placements(folder):
    path = folder / "placements.json"
    return json.loads(path.read_text(encoding="utf-8")) if path.is_file() else {}


class PictureFrameIndexError(ReportedPictureError):
    def __init__(self, status, stdout, stderr):
        self.result = (status or 1, stdout, stderr or "读取图片分帧信息失败")
        super().__init__(self.result[2])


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
        x, y, w, h = (ref[k] for k in ("x", "y", "width", "height"))
        clip = ref.get("clip_top", 0)
        ideal = np.unpackbits(
            np.frombuffer(zlib.decompress(bytes.fromhex(ref["ink"])), np.uint8)
        )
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
        background = np.frombuffer(
            zlib.decompress(bytes.fromhex(ref["background"])), np.uint8
        )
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
            reg["ink_palette"] = zlib.compress(cell[ink].tobytes()).hex()
            if reg["shadow"] is not None:
                shades = np.full_like(cell, reg["shadow"])
                shades[:-1, :-1] = cell[1:, 1:]
                reg["shadow_palette"] = zlib.compress(shades[ink].tobytes()).hex()
            if result is not None and result != reg:
                return
            result = reg
            variant_source = ref["file"]
    if result is not None:
        result["variant_source"] = variant_source
    return result


def _confirm_template_pixels(assets, originals, peers):
    """Verify a foreign pixel against alternating solid cells on the same panel."""
    pending = defaultdict(list)
    for r in assets.values():
        if len(r.get("preserved_pixels", ())) == 1 and r["scale"] == 1 and not r.get("grid"):
            pending[r["file"]].append(r)
    for name, rows in pending.items():
        image = load_image((originals / name).read_bytes())
        source = np.asarray(image.convert("RGB"))
        for r in rows:
            dx, dy = r["preserved_pixels"][0]
            x, y = r["x"], r["y"]
            advance = r["advances"][0][0]
            if (advance != 12 or any(a != advance for a in r["advances"][0])
                    or y < 1 or x < 2 or y + 12 >= image.height):
                continue
            cell = dx // advance
            if cell < 3:
                continue
            right = x + (cell + 1) * advance
            for other, path in peers[image.size]:
                if other == name:
                    continue
                saved = originals / other
                ref = np.asarray(load_image((saved if saved.is_file() else path).read_bytes()).convert("RGB"))
                if not (np.array_equal(ref[y-1, x:right], source[y-1, x:right])
                        and np.array_equal(ref[y+12, x:right], source[y+12, x:right])
                        and np.array_equal(ref[y:y+12, x-2:x], source[y:y+12, x-2:x])):
                    continue
                stripe = ref[y:y+12, x:right]
                colors = stripe[0, ::advance]
                if (np.array_equal(colors[0], colors[1])
                        or not np.array_equal(colors[2:], colors[:-2])
                        or not np.all(stripe == colors.repeat(advance, axis=0))
                        or not np.array_equal(ref[y+dy, x+dx], source[y+dy, x+dx])):
                    continue
                base = np.frombuffer(zlib.decompress(bytes.fromhex(r["background"])), np.uint8).reshape(16, -1).copy()
                py = dy + r.get("clip_top", 0)
                flat = int(base[0, 0])
                residue = base != flat
                if residue.sum() != 1 or not residue[py, dx]:
                    continue
                base[py, dx] = flat
                r["background"] = zlib.compress(base.tobytes()).hex()
                r["template_pixels"] = r.pop("preserved_pixels")
                break


def _init_picture_worker(game, tables, engine_fonts, tiles):
    global _worker_profiles, _worker_tables, _worker_tiles, _worker_bearings, _small_picture_cache
    _worker_tables, _worker_tiles = tables, tiles
    _worker_profiles = _profiles(engine_fonts)
    _worker_bearings = _first_bearings(_worker_profiles, game)
    _small_picture_cache = lru_cache(maxsize=32)(_recognize_file)


def _recognize_file(data):
    try:
        image = load_image(data)
    except (UnidentifiedImageError, OSError, zlib.error):
        return None, None
    result = recognize(image, _worker_tables, profiles=_worker_profiles, bearings=_worker_bearings,
                       window_tiles=_worker_tiles)
    if not result:
        return image.size, None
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
        palette = np.asarray(image.getpalette(), np.uint8).reshape(-1, 3)
    return image.size, (scale, regions, measured, kind, palette)


def _scan_picture_path(path):
    data = path.read_bytes()
    # Cache exact file bytes, including the palette. The parent receives an
    # independent set of regions through the process queue for each filename.
    read = _small_picture_cache if len(data) <= 256 * 1024 else _recognize_file
    size, result = read(data)
    return size, result, data if result else None


def _initial_scan_jobs(files, usages, preferred, pool, limit, on_done=None):
    # Commit results in the same order as the serial scanner. Frames share
    # column hints and variant retries depend on earlier donors, so stay local.
    jobs = deque()
    for name, path in sorted(files.items()):
        stem = name[:-len(path.suffix)].casefold()
        uses = usages[name.casefold()]
        if preferred[stem] == path:
            uses = uses | usages[stem]
        future = None
        if all(not cols and not rows for cols, rows, _ in uses):
            future = pool.submit(_scan_picture_path, path)
            if on_done is not None:
                future.add_done_callback(on_done)
        jobs.append((name, path, False, future))
        if len(jobs) >= limit:
            yield jobs.popleft()
    yield from jobs


def prepare(
    game, folder, encoding="932", *, extend=False, stop_event=None,
    inventory_scripts=None, report_status=None, on_issue=None,
):
    if report_status is not None:
        report_status("正在查找待扫描的图片…")
    layout = {"assets": {}, "atlases": []}
    blocks = {}
    if extend and (folder / "layout.json").is_file():
        layout = json.loads((folder / "layout.json").read_text(encoding="utf-8"))
        blocks = json.loads((folder / "blocks.json").read_text(encoding="utf-8"))
    known = defaultdict(dict)
    for key, region in layout["assets"].items():
        region.pop("center_layout", None)  # Re-evaluate peer evidence after an additive scan.
        known[region["file"]][key] = region
    assets = {}
    previous = game / "StringScripts_Origin" / "PictureText"
    prior_ids = defaultdict(dict)
    previous_layout = previous / "layout.json"
    old_assets = {}
    if not extend and previous_layout.is_file():
        old_assets = json.loads(previous_layout.read_text(encoding="utf-8"))["assets"]
        for key, r in old_assets.items():
            prior_ids[r["file"]][(r["x"], r["y"], r["text"], r["scale"])] = key
    # EasyRPG resolves extensionless names in BMP, PNG, XYZ order.
    files = {}
    for dirname in GRAPHIC_FOLDERS:
        directory = game / dirname
        if directory.is_dir():
            for path in directory.rglob("*"):
                if path.is_file() and path.suffix.lower() in FORMATS:
                    filename = (path.name if dirname == "Picture" and path.parent == directory
                                else path.relative_to(game).as_posix())
                    files[filename] = path
    preferred = {}
    for filename, path in sorted(
        files.items(),
        key=lambda item: (
            (".bmp", ".png", ".xyz").index(item[1].suffix.lower()),
            item[0],
        ),
    ):
        preferred.setdefault(filename[: -len(path.suffix)].casefold(), path)
    if not files:
        return
    from core.external.rpgrewriter import export_scope_args, run_rpgrewriter_command
    from core.tasks.supplement import TYPES

    if report_status is not None:
        report_status("正在读取地图中的图片引用…")
    usages = defaultdict(set)
    with tempfile.TemporaryDirectory() as tmp:
        frame_index = Path(tmp) / "frames.json"
        args = ["-export", "-pictureframes", str(frame_index), "-readcode", encoding,
                "-filereadcode", encoding, "-miscreadcode", encoding]
        full_scope = (["-inventoryscripts", str(inventory_scripts), *export_scope_args(dict.fromkeys(TYPES, True))]
                      if inventory_scripts is not None else [])
        status, stdout, error = run_rpgrewriter_command(str(game / "RPG_RT.lmt"), args + full_scope)
        if full_scope and (status or not frame_index.is_file()):
            # An optional field export must not block the ordinary frame index.
            (inventory_scripts / "inventory.json").unlink(missing_ok=True)
            status, stdout, error = run_rpgrewriter_command(str(game / "RPG_RT.lmt"), args)
        if status or not frame_index.is_file():
            if on_issue is not None:
                on_issue(None, "frame-index", exit_code=status)
            raise PictureFrameIndexError(status, stdout, error)
        for name, uses in json.loads(
            frame_index.read_text(encoding="utf-8-sig")
        ).items():
            usages[name.casefold()].update(
                (u["Item1"], u["Item2"], u["Item3"]) for u in uses
            )
    window_tiles = []
    tables = system_tables(game, encoding, window_tiles=window_tiles)
    engine_fonts = _source_fonts(game, encoding)
    bearings = _first_bearings(_profiles(engine_fonts), game)
    # Group related stems before scanning; confirmation always requires a
    # full raster comparison. Defer misses so directory order cannot matter.
    siblings = Counter()

    def family(path):
        stem = re.sub(
            r"(?:(?<=\d)|[-_])[a-z]+(?=[])}]*$)", "", path.stem, flags=re.IGNORECASE
        )
        return path.parent, stem.casefold()

    for path in files.values():
        siblings[family(path)] += 1
    donors = defaultdict(list)
    pending = []

    peers = defaultdict(list)
    alignment_changed = False
    measured_spaces, measured_types, headers = set(), {}, {}
    total, completed, last_update = len(files), 0, 0.0
    progress_lock = Lock()

    def advance(future=None):
        nonlocal completed, last_update
        if future is not None and (future.cancelled() or future.exception() is not None):
            return
        with progress_lock:
            if completed == total or (stop_event is not None and stop_event.is_set()):
                return
            completed += 1
            now = monotonic()
            if completed == total or now - last_update >= 0.5:
                last_update = now
                percent = (completed * 1000 // total) / 10
                report_status(f"正在扫描图片：{completed:,} / {total:,}（{percent:.1f}%）")

    def report_scan(jobs):
        nonlocal completed
        for job in jobs:
            yield job
            if job[3] is None:  # Local jobs count once, even if skipped or unreadable.
                advance()
        with progress_lock:
            if stop_event is not None and stop_event.is_set():
                return
            # All results have been consumed, but the last future callback may still be pending.
            if completed < total:
                completed = total
                report_status(f"正在扫描图片：{total:,} / {total:,}（100.0%）")
            report_status("正在复核图片版面…")

    if report_status is not None:
        report_status(f"正在扫描图片：0 / {total:,}（0.0%）")
        last_update = monotonic()
    with ExitStack() as workers:
        count = min(8, os.cpu_count() or 1)
        main = getattr(sys.modules.get("__main__"), "__file__", None)
        spawnable = getattr(sys, "frozen", False) or (main and Path(main).is_file())
        if (count > 1 and len(files) >= 256 and not extend and not previous.exists()
                and spawnable and not current_process().daemon):
            pool = workers.enter_context(ProcessPoolExecutor(count, initializer=_init_picture_worker,
                                         initargs=(game, tables, engine_fonts, window_tiles)))
            scan = _initial_scan_jobs(
                files, usages, preferred, pool, 3 * count,
                advance if report_status is not None else None,
            )
        else:
            scan = ((name, path, False, None) for name, path in sorted(files.items()))
        if report_status is not None:
            scan = report_scan(scan)
        for filename, path, retry, future in chain(scan, pending):
            if stop_event is not None and stop_event.is_set():
                return
            ident = resource_id(filename)
            source = previous / "original" / filename
            saved = folder / "original" / filename
            stem = filename[: -len(path.suffix)]
            uses = usages[filename.casefold()].copy()
            if preferred[stem.casefold()] == path:
                uses.update(usages[stem.casefold()])
            grids = {(c, r) for c, r, _ in uses}
            if len(grids) > 1 or any(c < 0 or r < 0 for c, r in grids):
                if on_issue is not None:
                    on_issue(filename, "invalid-grid", grid_count=len(grids), grids=sorted(grids)[:4])
                continue
            cols, rows = next(iter(grids), (0, 0))
            recognized = None
            if future is not None:
                size, result, data = future.result()
                if result is not None:
                    scale, regions, measured, kind, palette = result
                    recognized = scale, regions
                    if measured:
                        measured_spaces.add(filename)
                    measured_types[filename] = kind
                    headers[filename] = size, palette
                if size is None:
                    if on_issue is not None:
                        on_issue(filename, "decode")
                    continue
            else:
                data = path.read_bytes()
                last = previous / "rendered" / filename
                if known[filename] and saved.is_file():
                    data = saved.read_bytes()
                elif last.is_file() and source.is_file() and last.read_bytes() == data:
                    rendered = folder / "rendered" / filename
                    rendered.parent.mkdir(exist_ok=True, parents=True)
                    shutil.copyfile(last, rendered)
                    data = source.read_bytes()
                try:
                    image = load_image(data)
                except (UnidentifiedImageError, OSError, zlib.error):
                    if on_issue is not None:
                        on_issue(filename, "decode")
                    continue
                size = image.size
            if not retry:
                peers[size].append((filename, path))
            regions = []
            if cols and rows:
                fw, fh = image.width // cols, image.height // rows
                if not fw or not fh or image.width % cols or image.height % rows:
                    if on_issue is not None:
                        on_issue(filename, "grid-size", width=image.width, height=image.height,
                                 columns=cols, rows=rows)
                    continue
                frames = sorted({n for _, _, n in uses})
                if 0 in frames:
                    frames = range(1, cols * rows + 1)
                hints = set()
                for frame in frames:
                    if not 1 <= frame <= cols * rows:
                        continue
                    if stop_event is not None and stop_event.is_set():
                        return
                    x = (frame - 1) % cols * fw
                    y = (frame - 1) // cols * fh
                    prior = [
                        dict(r, x=r["x"] - x, y=r["y"] - y)
                        for r in known[filename].values()
                        if x <= r["x"] < x + fw and y <= r["y"] < y + fh
                    ]
                    result = recognize(
                        image.crop((x, y, x + fw, y + fh)),
                        tables,
                        engine_fonts,
                        bearings=bearings,
                        existing=prior,
                        sheet=True,
                        column_hints=hints,
                    )
                    if result:
                        for reg in result[2]:
                            reg["x"] += x
                            reg["y"] += y
                            reg.update(frame=frame, grid=[cols, rows], kind="fixed")
                            for box in (
                                reg.get("limits"),
                                reg.get("placement", {}).get("bounds"),
                            ):
                                if box:
                                    box[:] = [
                                        box[0] + x,
                                        box[1] + y,
                                        box[2] + x,
                                        box[3] + y,
                                    ]
                            regions.append(reg)
                scale = 1
            else:
                if retry:
                    region = _variant_label(
                        image, donors[family(path)], tables, engine_fonts, bearings
                    )
                    if region:
                        regions = [region]
                        scale = 1
                else:
                    if future is None:
                        result = recognize(image, tables, engine_fonts, bearings=bearings,
                                           existing=known[filename].values(), window_tiles=window_tiles)
                        recognized = result[1:] if result else None
                    if recognized:
                        scale, regions = recognized
                    if siblings[family(path)] > 1 and 12 <= size[1] <= 16:
                        found = list(known[filename].values()) + regions
                        if len(found) == 1 and found[0].get("scale", 1) == 1:
                            donors[family(path)].append((saved, found[0]))
                        elif not found:
                            pending.append((filename, path, True, None))
            if future is None and (regions or known[filename]):
                # New and cached regions vote together on an additive project scan.
                for r in regions:
                    r["scale"] = scale
                alignment_changed |= _align_cell_fields(
                    image, [*known[filename].values(), *regions]
                )
            if not regions:
                continue
            # Keep IDs and original body text for previously editable regions, even
            # if the current recognizer spells a visually identical glyph differently.
            entries = known[filename].copy()
            saved.parent.mkdir(exist_ok=True, parents=True)
            saved.write_bytes(data)
            index = 0
            reserved = set(prior_ids[filename].values())
            for region in regions:
                key = prior_ids[filename].get(
                    (region["x"], region["y"], region["text"], scale)
                )
                if key is None:
                    while f"{ident}_{index}" in entries or f"{ident}_{index}" in reserved:
                        index += 1
                    key = f"{ident}_{index}"
                region.update(file=filename, scale=scale)
                assets[key] = entries[key] = region
            by_frame = defaultdict(list)
            for key, r in sorted(
                entries.items(), key=lambda pair: (pair[1]["y"], pair[1]["x"])
            ):
                if r.get("cell_review"):
                    anchor = next(
                        (
                            parent
                            for parent, other in entries.items()
                            if not other.get("cell_review")
                            and other.get("frame") == r.get("frame")
                            and len(other["advances"]) == 1
                            and other["x"] + sum(other["advances"][0]) == r["x"]
                            and other["y"] - other.get("clip_top", 0)
                            == r["y"] - r.get("clip_top", 0)
                        ),
                        None,
                    )
                    if anchor:
                        r["cell_anchor"] = anchor
                    previous_region = old_assets.get(key, {})
                    if (
                        previous_region.get("cell_confirmed")
                        and previous_region.get("ink") == r["ink"]
                        and source.is_file()
                        and source.read_bytes() == data
                    ):
                        r.pop("cell_review")
                        r["cell_confirmed"] = True
                    else:
                        continue
                suffix = f"|{cols}x{rows}|{r['frame']}" if r.get("frame") else ""
                by_frame[suffix].append(format_block(key, r["text"]))
            for suffix, parts in by_frame.items():
                blocks[filename + suffix] = "\n".join(parts)
                if preferred[stem.casefold()] == path:
                    blocks[stem + suffix] = blocks[filename + suffix]
    if assets:
        _confirm_template_pixels(assets, folder / "original", peers)
        classify_pictures(assets, folder / "original")
        # Only store atlases actually selected by recognized pictures.
        used = sorted({v["atlas"] for v in assets.values() if v["atlas"] is not None})
        indices = {}
        for index in used:
            encoded = tables[index].tobytes().hex()
            if encoded not in layout["atlases"]:
                layout["atlases"].append(encoded)
            indices[index] = layout["atlases"].index(encoded)
        for region in assets.values():
            if region["atlas"] is not None:
                region["atlas"] = indices[region["atlas"]]
        layout["assets"].update(assets)
        layout["picture_types"] = classify_picture_types(
            layout["assets"], folder / "original", measured_types
        )
    if assets or alignment_changed:
        _verify_text_spaces(layout["assets"], folder / "original", measured_spaces)
        _infer_center_layouts(layout["assets"], folder / "original", headers)
        layout["center_layout_version"] = 1
        layout["text_space_version"] = 2
        if old_assets:
            saved = {}
            sizes = {}
            for key, setting in load_placements(previous).items():
                if key not in assets or key not in old_assets:
                    continue
                before, after = old_assets[key], assets[key]
                filename = after["file"]
                if filename not in sizes:
                    sizes[filename] = _strip_header(folder / "original" / filename)[0]
                size = sizes[filename]
                l, t, r, b = manual_placement_limits(after, size)
                ol, ot, orr, ob = setting["bounds"]
                if (
                    before.get("grid") == after.get("grid")
                    and before.get("frame") == after.get("frame")
                    and before["scale"] == after["scale"]
                    and l <= ol
                    and t <= ot
                    and r >= orr
                    and b >= ob
                ):
                    saved[key] = checked_placement(after, setting, size)
            if saved:
                (folder / "placements.json").write_text(
                    json.dumps(saved), encoding="utf-8"
                )
        (folder / "layout.json").write_text(
            json.dumps(layout, ensure_ascii=False), encoding="utf-8"
        )
        (folder / "blocks.json").write_text(
            json.dumps(blocks, ensure_ascii=False), encoding="utf-8"
        )


def _styled_lines(text):
    active = "0"
    result = []
    for line in text.split("\n"):
        chars = []
        cursor = 0
        while cursor < len(line):
            match = COLOR.match(line, cursor)
            if match:
                active = match[1].upper()
                cursor = match.end()
            elif line.startswith("\\\\", cursor):
                chars.append(("\\", active))
                cursor += 2
            elif line[cursor : cursor + 3].upper() == "\\C[":
                raise ValueError(f"Invalid PictureText colour at {line[cursor:]}")
            else:
                chars.append((line[cursor], active))
                cursor += 1
        result.append(chars)
    return result


def _plain_lines(lines):
    return ["".join(char for char, _ in line) for line in lines]


def is_fitted_strip(size, regions):
    """A tight, single-line title strip with symmetric eight-pixel end caps."""
    if len(regions) != 1:
        return False
    r = regions[0]
    scale = r["scale"]
    if not (
        r.get("kind", "banner") == "banner"
        and size[1] == 32 * scale
        and r["x"] == r["y"] == 8
        and r["height"] == 16
        and size[0] == (16 + r["width"]) * scale
        and len(r["advances"]) == 1
    ):
        return False
    advance = sum(r["advances"][0])
    if advance <= r["width"]:
        return advance == r["width"]
    # Some title cards end exactly at the last stroke/shadow and trim the
    # unused final advance, e.g. 507創作の町.
    mask = np.unpackbits(
        np.frombuffer(zlib.decompress(bytes.fromhex(r["ink"])), np.uint8)
    )
    columns = np.flatnonzero(mask[: 16 * r["width"]].reshape(16, -1).any(axis=0))
    return bool(
        len(columns) and columns[-1] + 1 + int(r["shadow"] is not None) == r["width"]
    )


def classify_pictures(assets, original_folder):
    by_file = defaultdict(list)
    for region in assets.values():
        by_file[region["file"]].append(region)
    families = defaultdict(list)
    for filename, regions in by_file.items():
        if all("kind" in r for r in regions):
            continue
        r = regions[0]
        if len(regions) == 1 and r["height"] == 16 and r["y"] == 8 and r["x"] == 8:
            im = load_image((original_folder / filename).read_bytes())
            if im.height == 32 * r["scale"]:
                # A fixed-width family can include a line which happens to fit
                # exactly. Compare both end caps with its padded siblings.
                rgb = np.asarray(im.convert("RGB"))[:: r["scale"], :: r["scale"]]
                key = (im.width, rgb[:, :8].tobytes(), rgb[:, -8:].tobytes())
                families[key].append((r, is_fitted_strip(im.size, regions)))
                continue
        for r in regions:
            r["kind"] = "fixed"
    for members in families.values():
        kind = "banner" if all(tight for _, tight in members) else "fixed"
        for region, _ in members:
            region["kind"] = kind


def classify_picture_types(assets, original_folder, measured=None):
    """One management category per resource. Resizing remains a region capability."""
    by_file = defaultdict(list)
    for region in assets.values():
        by_file[region["file"]].append(region)
    types = {}
    for filename, regions in by_file.items():
        types[filename] = "complex"
        if len(regions) != 1 or regions[0].get("grid") or regions[0].get("frame"):
            continue
        r = regions[0]
        if r.get("kind") == "banner":
            types[filename] = "banner"
            continue
        if measured is not None and filename in measured:
            types[filename] = measured[filename]
            continue
        _validate_resource_name(filename)
        source = original_folder / filename
        if not source.is_file():
            continue
        types[filename] = _single_picture_type(load_image(source.read_bytes()), r, r["scale"])
    return types


def _single_picture_type(image, r, scale):
    a = np.asarray(image)[::scale, ::scale]
    h, w = a.shape[:2]
    x, y = r["x"], r["y"]
    if (
        w <= 320
        and h in (80, 240)
        and r["height"] == 64
        and y in (8, 88, 168)
        and x in (8, 80)
    ):
        # A captured window on an otherwise empty canvas is still a
        # dialogue box. An illustrated screen around it belongs to the UI.
        outside = np.concatenate((a[: y - 8], a[y + 72 :]))
        if np.all(outside == outside[:, :1]):
            return "dialogue"
    elif (
        h == 32
        and r["height"] == 16
        and y == 8
        and x in (8, 56)
        and "placement" not in r
    ):
        return "banner"
    elif len(r["advances"]) == 1:
        if h <= 16 and w > h:
            # Allow one leading icon, but don't promote a row of controls
            # to a banner just because only one label could be decoded.
            left = a[:, :x]
            right = a[:, x + r["width"] :]
            if (x <= h + 2 or np.all(left == left[:, :1])) and np.all(
                right == right[:, :1]
            ):
                return "banner"
        band = _single_picture_band(a)
        if (
            band
            and y <= band[0]
            and band[1] < y + r["height"]
            and x - 1 <= band[2]
            and band[3] < x + r["width"]
        ):
            return "banner"
    return "complex"


def _validate_resource_name(filename):
    parts = filename.split("/")
    if (len(parts) > 1 and parts[0] not in GRAPHIC_FOLDERS
            or any(not part or part in (".", "..") or "\\" in part or ":" in part for part in parts)
            or Path(parts[-1]).suffix.lower() not in FORMATS):
        raise ValueError("Invalid PictureText resource path")


def picture_type_index(layout, original_folder):
    if "picture_types" not in layout:
        layout["picture_types"] = classify_picture_types(
            layout["assets"], original_folder
        )
    return {
        key: layout["picture_types"][r["file"]] for key, r in layout["assets"].items()
    }


class DeferredPictureGeometry:
    """Prepare legacy erase margins per image and alignment votes per compatible group."""
    def __init__(self):
        self.spaces = {}
        self.groups = defaultdict(dict)
        self.memberships = defaultdict(set)

    def index(self, assets, folder, spaces, centers):
        self.folder = folder
        frames = defaultdict(dict)
        for key, region in assets.items():
            name = region["file"]
            if spaces:
                self.spaces.setdefault(name, {})[key] = region
            if centers:
                frames[name, region.get("frame")][key] = region
        for (name, _), entries in frames.items():
            r = next(iter(entries.values()))
            # These three dimensions are also part of the exact style signature.
            # Keep whole frames together so a multi-field frame never votes as a strip.
            if len(entries) == 1 and _center_strip_bounds(r) is not None:
                group = (r["scale"], r.get("font_size", 12), r["height"])
            else:
                group = name
            self.memberships[name].add(group)
            self.groups[group].update(entries)

    def prepare(self, name):
        if name in self.spaces:
            _verify_text_spaces(self.spaces[name], self.folder)
            del self.spaces[name]
        for group in self.memberships.get(name, ()):
            if group in self.groups:
                _infer_center_layouts(self.groups[group], self.folder)
                del self.groups[group]
        self.memberships.pop(name, None)


def load_layout(folder, *, deferred=None):
    layout = json.loads((folder / "layout.json").read_text(encoding="utf-8"))
    assets = layout["assets"]
    types = picture_type_index(layout, folder / "original")
    for key, region in assets.items():
        region["picture_id"] = key
        region["picture_type"] = types[key]
        _validate_resource_name(region["file"])
    classify_pictures(assets, folder / "original")
    spaces = layout.get("text_space_version") != 2
    centers = layout.get("center_layout_version") != 1
    if deferred is not None:
        if spaces or centers:
            deferred.index(assets, folder / "original", spaces, centers)
    else:
        if spaces:
            _verify_text_spaces(assets, folder / "original")
        if centers:
            _infer_center_layouts(assets, folder / "original")
    atlases = [
        np.frombuffer(bytes.fromhex(s), np.uint8).reshape(20, 16, 16, 3)
        for s in layout["atlases"]
    ]
    return assets, atlases


class TranslationBounds:
    """Use the import renderer and the project's saved placement for fixed fields."""
    def __init__(self, folder, encoding, language):
        from core.engines.picture_blocks import editor_settings
        self.folder = folder
        self.assets, self.atlases = load_layout(folder)
        self.placements = load_placements(folder)
        self.fit = set(editor_settings(folder).get("fit_width", ()))
        self.encoding, self.language = encoding, language

    def width(self, key):
        r = self.assets.get(key)
        if r is None or (r["kind"] == "banner" and r["file"] in self.fit):
            return None
        bounds = (self.placements[key]["bounds"] if key in self.placements
                  else r["center_layout"]["bounds"] if "center_layout" in r
                  else r.get("text_space", default_placement(r)["bounds"]))
        return bounds[2] - bounds[0]

    def problems(self, entries):
        if not entries:
            return {}
        chars = set().union(*(render_characters([(self.assets[key], text)]) for key, text in entries))
        glyphs = query_picture_glyphs(self.encoding, chars, self.folder.parent.parent,
                              font_language=self.language) if chars else {}
        issues = {}
        for key, text in entries:
            r = self.assets[key]
            if render_characters([(r, text)]) - glyphs.keys():
                continue
            data = (self.folder / "original" / r["file"]).read_bytes()
            try:
                render_asset(data, [(r, text)], self.atlases, glyphs, placements=self.placements)
            except PictureLayoutError as error:
                issues[key] = str(error)
        return issues


def glyph_key(region, char):
    return (region["font_size"], char) if "font_size" in region else char


@lru_cache(maxsize=8192)
def _glyph_bounds(glyph):
    _, dx, dy, width, height, bits = glyph
    yy, xx = np.nonzero(np.frombuffer(bits.encode(), np.uint8).reshape(height, width) == 49)
    if xx.size:
        return (dx + int(xx.min()), dy + int(yy.min()),
                dx + int(xx.max()) + 1, dy + int(yy.max()) + 1)
    return None


def query_picture_glyphs(encoding, keys, game, font_language=None):
    sizes = defaultdict(set)
    for key in keys:
        size, char = key if isinstance(key, tuple) else (12, key)
        sizes[size].add(char)
    glyphs = {}
    for size, chars in sizes.items():
        table = query_glyphs(encoding, chars, game, size=size, font_language=font_language)
        glyphs.update({(size, c) if size != 12 else c: mask for c, mask in table.items()})
    return glyphs


def render_characters(regions):
    chars = set()
    for region, text in regions:
        if text != region["text"]:
            lines = _styled_lines(text)
            if _plain_lines(lines) != _plain_lines(_styled_lines(region["text"])):
                chars.update(glyph_key(region, ch) for line in lines for ch, _ in line)
    return chars


def _resize_strip(canvas, r, width):
    # Work on the erased window, including its top and bottom borders. Keep
    # both end caps and splice source columns; never stretch letters/corners.
    x, y, w, h = (r[k] for k in ("x", "y", "width", "height"))
    clean = canvas.copy()
    clean[y : y + h, x : x + w] = np.frombuffer(
        zlib.decompress(bytes.fromhex(r["background"])), np.uint8
    ).reshape(h, -1)
    mid = clean[:, x : x + w]
    if width < w:
        drop = w - width

        def seam(i):
            # Where the removed span joins, compare the two overlapping columns.
            if i == 0 or i == width:
                return (mid.shape[0] + 1, 0)
            return (
                np.count_nonzero(mid[:, i - 1] != mid[:, i + drop - 1])
                + np.count_nonzero(mid[:, i] != mid[:, i + drop]),
                abs(2 * i - width),
            )

        cut = min(range(width + 1), key=seam)
        mid = np.concatenate((mid[:, :cut], mid[:, cut + drop :]), axis=1)
    elif width > w:
        # Pick the shortest best-matching horizontal repeat, e.g. 1 for
        # a flat fill, >1 for a tiled or dithered frame.
        periods = range(1, min(32, w // 2) + 1)
        period = min(
            periods, key=lambda n: np.mean(mid[:, n:] != mid[:, :-n]), default=1
        )
        at = max(period, w // 2)
        tile = mid[:, at - period : at]
        fill = np.take(tile, np.arange(width - w) % period, axis=1)
        mid = np.concatenate((mid[:, :at], fill, mid[:, at:]), axis=1)
    return np.concatenate((clean[:, :x], mid, clean[:, x + w :]), axis=1)


def _right_aligned_rows(region, lines, glyphs, width, wrap, row_indent, use_source_edge):
    """Wrap and position using the same visible extents, including explicit blanks."""
    margins = []
    if use_source_edge:
        sw = region["width"]
        packed = np.frombuffer(zlib.decompress(bytes.fromhex(region["ink"])), np.uint8)
        n = len(region["advances"])
        mask = np.unpackbits(packed)[:n*16*sw].reshape(n, 16, sw)
        clip = region.get("clip_top", 0)
        pitch = region.get("row_pitch", 16)
        for i, line in enumerate(_styled_lines(region["text"])):
            row_top = i * pitch - clip
            visible = mask[i, max(0, -row_top):max(0, region["height"] - row_top)]
            columns = np.flatnonzero(visible.any(axis=0))
            tail = 0
            for j in range(len(line) - 1, -1, -1):
                if not line[j][0].isspace():
                    break
                tail += region["advances"][i][j]
            margins.append(max(0, sw - 1 - int(columns[-1]) - tail) if columns.size else 0)

    rows = []
    for li, line in enumerate(lines):
        start = 0
        while True:
            i = len(rows)
            anchor = width - (margins[i] if i < len(margins) else 0)
            pen = right = tail = 0
            left = None
            stop = start
            for ch, _ in line[start:]:
                glyph = glyphs[glyph_key(region, ch)]
                bounds = _glyph_bounds(glyph)
                near = pen + bounds[0] if bounds else pen
                next_left = near if left is None else min(left, near)
                next_right = max(right, pen + bounds[2]) if bounds else right
                next_tail = 0 if bounds else tail + glyph[0]
                if wrap and stop > start and anchor - next_right - next_tail + next_left < row_indent(i):
                    break
                left, right, tail = next_left, next_right, next_tail
                pen += glyph[0]
                stop += 1
            rows.append((li, start, stop, anchor - right - tail))
            if stop == len(line):
                break
            start = stop
    return rows


def _protect_margin(region, x, y, width, height, allowed):
    for row, start, stop in region.get("margin_obstacles", ()):
        left, right = max(x, start), min(x + width, stop)
        if y <= row < y + height and left < right:
            if allowed is None:
                allowed = np.ones((height, width), dtype=bool)
            allowed[row-y, left-x:right-x] = False
    return allowed


def _fit_baseline_on_background(region, rows, lines, widths, glyphs, pixels, painted, bg,
                                x, y, width, height, pitch, clip):
    """Test the actual glyph pixels when an entire neighbouring scanline isn't blank."""
    scale = region["scale"]
    frame_height = pixels.shape[0] // scale // region.get("grid", (1, 1))[1]
    frame_top = region["y"] // frame_height * frame_height
    bounds = region["placement"]["bounds"]
    top = max(frame_top, bounds[1] - 2)
    bottom = min(frame_top + frame_height, bounds[3] + 2)
    if not top <= y < y + height <= bottom:
        return None
    allowed = np.ones((bottom - top, width), dtype=bool)
    columns = np.clip(np.arange(x, x + width) - region["x"], 0, bg.shape[1] - 1)
    for py in chain(range(top, y), range(y + height, bottom)):
        edge = bg[0 if py < y else -1, columns]
        strip = pixels[py*scale:(py+1)*scale, x*scale:(x+width)*scale]
        allowed[py-top] = (strip == edge.repeat(scale)).reshape(scale, width, scale).all((0, 2))
    # A stepped paragraph may wrap around a portrait. Keep that indentation
    # on the destination scanline even when a baseline crosses into the next row.
    insets = region["placement"].get("row_indents", ())
    if insets:
        row_top = region["y"] - region.get("clip_top", 0)
        for py in range(top, bottom):
            i = min(max(0, (py - row_top) // pitch), len(insets) - 1)
            if insets[i]:
                allowed[py-top, :max(0, region["x"] + insets[i] - x)] = False
    for dx, dy in region.get("preserved_pixels", ()):
        px, py = region["x"] + dx - x, region["y"] + dy - top
        if 0 <= py < len(allowed) and 0 <= px < width:
            allowed[py, px] = False

    _protect_margin(region, x, top, width, bottom-top, allowed)
    strokes_x, strokes_y = [], []
    for row, (li, start, stop, pos) in enumerate(rows):
        for (ch, _), advance in zip(lines[li][start:stop], widths[li][start:stop]):
            _, dx, dy, gw, gh, bits = glyphs[glyph_key(region, ch)]
            sy, sx = np.nonzero(np.frombuffer(bits.encode(), np.uint8).reshape(gh, gw) == 49)
            strokes_x.append(pos + dx + sx)
            offset = 0 if "font_size" in region else 2
            strokes_y.append(y - top + row * pitch - clip + offset + dy + sy)
            pos += advance
    xx, yy = np.concatenate(strokes_x), np.concatenate(strokes_y)
    if xx.min() < 0 or xx.max() >= width:
        return None
    for shift in (0, -1, 1, -2, 2):
        sy = yy + shift
        if sy.min() < 0 or sy.max() >= len(allowed) or not allowed[sy, xx].all():
            continue
        if painted is not None and (painted[top + sy, x + xx] == 2).any():
            continue
        return top, clip + top - y - shift, allowed
    return None


def render_asset(
    data,
    regions,
    atlases,
    target_glyphs,
    *,
    fit_width=False,
    problems=None,
    redraw_source=False,
    placements=None,
    _coverage=None,
):
    """Paint changed regions from the same original raster on every import."""
    placements = placements or {}
    # A manual box can reach an unedited neighbour. Include its glyphs in
    # the overlap check just as the preview does.
    if placements and any(r.get("picture_id") in placements for r, _ in regions):
        redraw_source = True
    original = load_image(data)
    image = _indexed(original)
    if image is None:
        composed = original.copy()
        coverage = np.zeros((original.height, original.width), np.uint8)
        for region, text in regions:
            key = region.get("picture_id")
            if text == region["text"] and not redraw_source and key not in placements:
                continue
            scale = region["scale"]
            ox, oy, right, bottom = placement_limits(region)
            ox, oy = min(ox, region["x"]), min(oy, region["y"])
            right = max(right, region["x"] + region["width"])
            bottom = max(bottom, region["y"] + region["height"])
            box = (ox * scale, oy * scale, right * scale, bottom * scale)
            source = original.crop(box)
            if key in placements:
                l, t, r, b = checked_placement(region, placements[key], original.size)["bounds"]
                new_x, new_y = min(ox, l), min(oy, t)
                right, bottom = max(right, r), max(bottom, b)
                expanded = (new_x*scale, new_y*scale, right*scale, bottom*scale)
                if expanded != box:
                    # Preserve the recognised local palette. In the extended area
                    # only composited strokes are pasted onto the original artwork.
                    tile_image = Image.new(source.mode, ((right-new_x)*scale, (bottom-new_y)*scale),
                                           source.getpixel((0, 0)))
                    tile_image.paste(source, ((ox-new_x)*scale, (oy-new_y)*scale))
                    source = tile_image
                    ox, oy, box = new_x, new_y, expanded
            tile = BytesIO()
            source.save(tile, format="PNG")
            local = {**region, "x": region["x"] - ox, "y": region["y"] - oy}
            # This local palette patch lies wholly within the source frame.
            local.pop("grid", None)

            def relative(box, origin_x=ox, origin_y=oy):
                l, t, r, b = box
                return [l - origin_x, t - origin_y, r - origin_x, b - origin_y]

            overrides = {}
            if "placement" in region:
                local["placement"] = {
                    **region["placement"],
                    "bounds": relative(region["placement"]["bounds"]),
                }
                local["limits"] = relative(region["limits"])
                if "text_space" in region:
                    local["text_space"] = relative(region["text_space"])
            if "center_layout" in region:
                local["center_layout"] = {**region["center_layout"], "bounds": relative(region["center_layout"]["bounds"])}
            if key in placements:
                overrides[key] = {
                    **placements[key],
                    "bounds": relative(placements[key]["bounds"]),
                }
            local_coverage = np.zeros((bottom - oy, right - ox), np.uint8)
            result = render_asset(
                tile.getvalue(),
                [(local, text)],
                atlases,
                target_glyphs,
                problems=problems,
                redraw_source=redraw_source,
                placements=overrides,
                _coverage=local_coverage,
            )
            patch = load_image(result)
            changed = np.any(np.asarray(patch) != np.asarray(source), axis=2)
            marks = local_coverage.repeat(scale, axis=0).repeat(scale, axis=1)
            prior = coverage[box[1]:box[3], box[0]:box[2]]
            if ((prior == 2) & (marks == 2)).any():
                error = PictureLayoutError(region, 1, 0, "文字与相邻区域重叠")
                if problems is None:
                    raise error
                problems.append((region, 1, 0, str(error)))
            visible = ((prior == 0) & changed) | ((marks != 0) & (marks >= prior))
            composed.paste(patch, box, Image.fromarray(visible))
            np.maximum(prior, marks, out=prior)
        out = BytesIO()
        composed.save(out, format=original.format)
        return out.getvalue()
    pixels = np.array(image)
    scale = regions[0][0]["scale"]
    canvas = pixels[::scale, ::scale].copy()
    colors = list(zip(*[iter(image.getpalette())] * 3))
    used = set(np.unique(pixels).tolist())
    transparent = image.info.get("transparency")
    reserved = {0} | ({transparent} if isinstance(transparent, int) else set())
    if isinstance(transparent, bytes):
        reserved.update(i for i, alpha in enumerate(transparent) if alpha != 255)
    lookup = {rgb: i for i, rgb in enumerate(colors) if i not in reserved}
    available = [i for i in range(255, 0, -1) if i not in used and i not in reserved]
    can_fit = fit_width and is_fitted_strip(original.size, [r for r, _ in regions])
    # Occupancy distinguishes decorative shadow (1) from foreground ink (2).
    painted = _coverage
    if painted is None and len(regions) > 1:
        painted = np.zeros(canvas.shape, np.uint8)
    for region, text in regions:
        key = region.get("picture_id")
        override = placements.get(key)
        if (
            text == region["text"]
            and not can_fit
            and not redraw_source
            and not override
        ):
            continue
        x, y, w, h = (region[k] for k in ("x", "y", "width", "height"))
        original_lines = _styled_lines(region["text"])
        target_lines = _styled_lines(text)
        same_letters = _plain_lines(original_lines) == _plain_lines(target_lines)
        widths = [
            [
                region["advances"][li][n] if same_letters else target_glyphs[glyph_key(region, ch)][0]
                for n, (ch, _) in enumerate(line)
            ]
            for li, line in enumerate(target_lines)
        ]
        clip_top = region.get("clip_top", 0)
        pitch = region.get("row_pitch", 16)
        line_count = (
            len(region["advances"]) if pitch != 16 else (clip_top + h + 15) // 16
        )
        source_line_count = line_count
        source_width = w
        if not can_fit:
            bg = np.frombuffer(
                zlib.decompress(bytes.fromhex(region["background"])), np.uint8
            ).reshape(line_count * 16, -1)
            if pitch != 16:
                bg = np.concatenate(
                    [
                        bg[i * 16 + clip_top : i * 16 + clip_top + pitch]
                        for i in range(line_count - 1)
                    ]
                    + [bg[(line_count - 1) * 16 + clip_top :]]
                )
                bg = bg[:h]
            else:
                bg = bg[clip_top : clip_top + h]
            left, right = x, x + w
            if "limits" in region:
                left = max(left, region["limits"][0])
                right = min(right, region["limits"][2])
            target = canvas[y:y+h, left:right]
            restore = np.broadcast_to(bg, (h, w))[:, left-x:right-x]
            if painted is None:
                target[:] = restore
            else:
                # An adjacent translated glyph may use a verified blank edge row.
                np.copyto(target, restore, where=painted[y:y+h, left:right] == 0)
        placement = None
        automatic = region.get("center_layout") or region.get("placement")
        if not can_fit and (override or (automatic and not same_letters)):
            placement = (
                checked_placement(region, override, original.size) if override else automatic
            )
            x, y, right, bottom = placement["bounds"]
            w, h = right - x, bottom - y
            capacity = (h + clip_top + pitch - 1) // pitch
            line_count = capacity if override and not same_letters else min(source_line_count, capacity)
        if placement and placement["align"] == "center" and "center_layout" in region:
            for line, metrics, prefix in zip(target_lines, widths, region["center_layout"].get("source_padding", ())):
                if prefix and "".join(ch for ch, _ in line).startswith(prefix):
                    metrics[:len(prefix)] = [0] * len(prefix)
        auto_space = region.get("text_space") if placement and not override and not same_letters and "center_layout" not in region else None
        if auto_space:
            # Preserve the alignment anchor when exposing the verified side margins.
            x, right = auto_space[0], auto_space[2]
            w = right - x
        visible_width = not can_fit and not same_letters and (
            placement is None or placement["align"] in ("left", "right")
        )
        # Physical rows retain offsets into the editable text so validation can
        # highlight the exact suffix even after several soft line breaks.
        wrap = not same_letters and line_count > 1 and not can_fit
        insets = region.get("placement", {}).get("row_indents", ())
        def row_indent(index):
            if not insets or same_letters or index >= len(insets) or not insets[index]:
                return 0
            return max(0, region["x"] + insets[index] - x)
        right_aligned = placement and placement["align"] == "right" and not same_letters
        rows = []
        desired = shadow_end = 0
        if right_aligned:
            rows = _right_aligned_rows(region, target_lines, target_glyphs, w, wrap, row_indent,
                                       use_source_edge=not override)
        else:
            for li, line in enumerate(target_lines):
                start = 0
                pos = indent = row_indent(len(rows))
                for letter, (ch, _) in enumerate(line):
                    adv = widths[li][letter]
                    left, right = 0, adv
                    if not same_letters and (wrap or can_fit or visible_width):
                        bounds = _glyph_bounds(target_glyphs[glyph_key(region, ch)])
                        if bounds:
                            left = min(0, bounds[0])
                            right = bounds[2] if visible_width else max(adv, bounds[2])
                            if can_fit and region["shadow"] is not None:
                                shadow_end = max(shadow_end, pos + bounds[2] + 1)
                    if wrap and letter > start and pos + right > w:
                        rows.append((li, start, letter, indent))
                        start, pos = letter, 0
                    if wrap and letter == start:
                        indent = pos = row_indent(len(rows)) - left
                    desired = max(desired, pos + right)
                    pos += adv
                rows.append((li, start, len(line), indent))
        if len(rows) > line_count:
            message = f"译文排版后需要 {len(rows)} 行，文字区域最多容纳 {line_count} 行"
            last_line = None
            for li, start, _, _ in rows[line_count:]:
                if li != last_line:
                    error = PictureLayoutError(region, li + 1, start, message,
                                               char=target_lines[li][start][0] if target_lines[li] else None)
                    if problems is None:
                        raise error
                    problems.append((region, li + 1, start, str(error)))
                    last_line = li
        if can_fit:
            limit = 320 // scale - 16
            if desired > limit:
                li = max(range(len(widths)), key=lambda n: sum(widths[n]))
                col = next(
                    (
                        i
                        for i, total in enumerate(np.cumsum(widths[li]))
                        if total > limit
                    ),
                    max(0, len(widths[li]) - 1),
                )
                error = PictureWidthError(
                    region,
                    li + 1,
                    col,
                    (desired + 16) * scale,
                    320,
                    window=True,
                )
                if problems is None:
                    raise error
                problems.append((region, li + 1, col, str(error)))
            w = min(max(desired, shadow_end), limit)
            canvas = _resize_strip(canvas, region, w)
        if placement and not right_aligned and placement["align"] != "left":
            for i, (li, start, stop, indent) in enumerate(rows):
                spare = max(0, w - sum(widths[li][start:stop]) - indent)
                rows[i] = li, start, stop, indent + (spare // 2 if placement["align"] == "center" else spare)
        allowed_pixels = None
        baseline_shift = 0
        if placement and not same_letters:
            # A tightly cropped source line may have shorter ascenders than
            # its translation. Only the ink needs to fit the verified rectangle.
            upper, lower = None, None
            for visual_row, (li, start, stop, _) in enumerate(rows[:line_count]):
                for ch, _ in target_lines[li][start:stop]:
                    bounds = _glyph_bounds(target_glyphs[glyph_key(region, ch)])
                    if bounds:
                        base_y = visual_row * pitch + (0 if "font_size" in region else 2)
                        first = base_y + bounds[1]
                        last = base_y + bounds[3]
                        upper = first if upper is None else min(upper, first)
                        lower = last if lower is None else max(lower, last)
            if upper is not None:
                original_clip = clip_top
                if lower - h > upper and auto_space:
                    # Prefer the original frame. Borrow at most two verified
                    # rows only when the strokes need them.
                    top, bottom = auto_space[1], auto_space[3]
                    clip_top -= y - top
                    y, h = top, bottom - top
                if lower - h <= upper:
                    clip_top = min(upper, max(clip_top, lower - h))
                elif not override and region.get("placement") and region.get("kind") == "fixed":
                    fit = _fit_baseline_on_background(
                        region, rows[:line_count], target_lines, widths, target_glyphs, pixels,
                        painted, bg, x, y, w, h, pitch, clip_top
                    )
                    if fit is not None:
                        y, clip_top, allowed_pixels = fit
                        h = len(allowed_pixels)
                baseline_shift = y - placement["bounds"][1] + original_clip - clip_top
        if placement and not override and allowed_pixels is None:
            allowed_pixels = _protect_margin(region, x, y, w, h, None)
        rect = canvas[y:y+h, x:x+w]
        touched = np.zeros(rect.shape, np.uint8) if painted is not None else None
        prior = painted[y:y+h, x:x+w] if painted is not None else None
        check_overlap = prior is not None and (prior == 2).any()
        first_contact = None

        def mark_strokes(py, px, line, column, char):
            nonlocal first_contact
            touched[py, px] = 2
            if check_overlap and first_contact is None:
                hits = np.flatnonzero(prior[py, px] == 2)
                if hits.size:
                    j = hits[0]
                    first_contact = (line, column, char, x + int(px[j]), y + int(py[j]))

        def draw_shadow(py, px, color):
            if allowed_pixels is not None or check_overlap:
                free = allowed_pixels[py, px] if allowed_pixels is not None else np.ones(py.shape, bool)
                if check_overlap:
                    free &= prior[py, px] != 2
                py, px = py[free], px[free]
                if not np.isscalar(color):
                    color = color[free]
            rect[py, px] = color
            if touched is not None:
                touched[py, px] = np.maximum(touched[py, px], 1)

        if (
            can_fit
            and text == region["text"]
            and w == region["width"]
            and not redraw_source
        ):
            # Enabling fit on an untouched, already fitted original is a no-op.
            return data
        if same_letters:
            bits = np.frombuffer(
                zlib.decompress(bytes.fromhex(region["ink"])), np.uint8
            )
            sw = source_width
            source_ink = np.unpackbits(bits)[: source_line_count * 16 * sw].reshape(
                -1, sw
            )
            original_shadow = None
            if "source_shadow" in region:
                raw = zlib.decompress(bytes.fromhex(region["source_shadow"]))
                original_shadow = np.unpackbits(np.frombuffer(raw, np.uint8))[
                    : source_ink.size
                ].reshape(source_ink.shape)
            shadow_colors = None
            if "source_shadow_colors" in region:
                shadow_colors = np.zeros_like(source_ink)
                shadow_colors[original_shadow != 0] = np.frombuffer(
                    zlib.decompress(bytes.fromhex(region["source_shadow_colors"])), np.uint8
                )
            source_shades = None
            if "shadow_palette" in region:
                source_shades = np.zeros_like(source_ink)
                source_shades[source_ink != 0] = np.frombuffer(
                    zlib.decompress(bytes.fromhex(region["shadow_palette"])), np.uint8
                )
            if "ink_palette" in region:
                source_colors = np.zeros_like(source_ink)
                source_colors[source_ink != 0] = np.frombuffer(
                    zlib.decompress(bytes.fromhex(region["ink_palette"])), np.uint8
                )
            else:
                # Earlier exports kept the indexed source alongside their glyph mask.
                # Read its ink indices before repainting the erased text area.
                ox, oy = region["x"], region["y"]
                source_colors = pixels[::scale, ::scale][
                    oy : oy + region["height"], ox : ox + sw
                ]
        active = None
        for visual_row, (li, start, stop, pos) in enumerate(rows[:line_count]):
            width_error = False
            source_pos = 0
            for letter in range(start, stop):
                ch, arg = target_lines[li][letter]
                if active != arg:
                    active = arg
                    if arg.startswith("#"):
                        texture = region["styles"].get(arg)
                        if texture:
                            tile = np.frombuffer(
                                bytes.fromhex(texture), np.uint8
                            ).reshape(16, 16, 3)
                        else:
                            tile = np.broadcast_to(
                                tuple(bytes.fromhex(arg[1:])), (16, 16, 3)
                            )
                    elif region["atlas"] is not None:
                        tile = atlases[region["atlas"]][int(arg)]
                    else:
                        raise ValueError(
                            f"{region['file']}: missing System graphic for {arg}"
                        )
                adv = widths[li][letter]
                leading_blank_outside = right_aligned and ch.isspace() and pos < 0
                if (not same_letters or override) and not width_error and (
                    leading_blank_outside or (pos + adv > w and (not visible_width or ch.isspace()))
                ):
                    needed = w - pos if leading_blank_outside else pos + sum(widths[li][letter:stop])
                    error = PictureWidthError(region, li + 1, letter, needed, w, char=ch)
                    if problems is None:
                        raise error
                    if not can_fit:
                        problems.append((region, li + 1, letter, str(error)))
                    width_error = True
                if same_letters:
                    source_advance = region["advances"][li][letter]
                    yy, xx = _glyph_pixels(
                        source_ink, li, source_pos, source_advance, region["spills"]
                    )
                    if original_shadow is not None:
                        # The last glyph's shadow can extend past its advance.
                        end = (
                            sw
                            if letter + 1 == len(target_lines[li])
                            else source_pos + source_advance
                        )
                        sy, sx = np.nonzero(
                            original_shadow[16 * li : 16 * li + 16, source_pos:end]
                        )
                        sy, sx = sy + pitch * visual_row - clip_top, sx + pos
                        fits = (sy >= 0) & (sy < h) & (sx >= 0) & (sx < w)
                        shades = region["shadow"] if shadow_colors is None else shadow_colors[
                            li * 16 + sy[fits] - visual_row * pitch + clip_top,
                            source_pos + sx[fits] - pos,
                        ]
                        draw_shadow(sy[fits], sx[fits], shades)
                else:
                    _, bearing_x, bearing_y, gw, gh, bits = target_glyphs[glyph_key(region, ch)]
                    yy, xx = np.where(
                        np.frombuffer(bits.encode(), np.uint8).reshape(gh, gw) == 49
                    )
                    xx += bearing_x
                    yy += bearing_y + (0 if "font_size" in region else 2)
                if len(yy):
                    sy, sx = visual_row * pitch + yy - clip_top, pos + xx
                    casts_shadow = region["shadow"] is not None and not (
                        same_letters and original_shadow is not None
                    )
                    fits = (sy >= 0) & (sx >= 0) & (sy < h) & (sx < w)
                    if not fits.all():
                        error = PictureLayoutError.pixels(
                            region, li+1, letter, ch, "字形", sx, sy, w, h, baseline_shift
                        )
                        if problems is None:
                            raise error
                        if not width_error:
                            problems.append((region, li + 1, letter, str(error)))
                    if allowed_pixels is not None:
                        blocked = np.flatnonzero(fits)[~allowed_pixels[sy[fits], sx[fits]]]
                        if blocked.size:
                            i = blocked[0]
                            error = PictureLayoutError(
                                region, li + 1, letter, f"字形与保留的图像像素重叠（{x+sx[i]}, {y+sy[i]}）", char=ch
                            )
                            if problems is None:
                                raise error
                            problems.append((region, li + 1, letter, str(error)))
                            fits[blocked] = False
                    if not fits.all():
                        sy, sx, yy, xx = sy[fits], sx[fits], yy[fits], xx[fits]
                    if casts_shadow:
                        fits = (sy + 1 < h) & (sx + 1 < w)
                        shade = region["shadow"]
                        if same_letters and source_shades is not None:
                            shade = source_shades[
                                li * 16 + yy[fits], source_pos + xx[fits]
                            ]
                        draw_shadow(sy[fits] + 1, sx[fits] + 1, shade)
                    if touched is not None:
                        mark_strokes(sy, sx, li + 1, letter, ch)
                    if same_letters and arg == original_lines[li][letter][1]:
                        rect[sy, sx] = source_colors[li * 16 + yy, source_pos + xx]
                        source_pos += source_advance
                        pos += adv
                        continue
                    tile_x = (xx + 2) if same_letters else (xx - bearing_x + 2)
                    tile_y = (
                        (yy + 2)
                        if same_letters
                        else (yy + 2 - max(0, gh + bearing_y - 12))
                    )
                    for py, px, rgb in zip(sy, sx, tile[tile_y % 16, tile_x % 16]):
                        color = tuple(map(int, rgb))
                        if color not in lookup:
                            if not available:
                                raise ValueError(
                                    f"{region['file']}: palette has no room for {color}"
                                )
                            i = available.pop()
                            if i < len(colors) and lookup.get(colors[i]) == i:
                                del lookup[colors[i]]
                            colors.extend([(0, 0, 0)] * max(0, i + 1 - len(colors)))
                            colors[i] = color
                            lookup[color] = i
                        i = lookup[color]
                        if i in available:
                            available.remove(i)
                        rect[py, px] = i
                pos += adv
                if same_letters:
                    source_pos += source_advance
        if touched is not None:
            if first_contact is not None:
                line, column, char, px, py = first_contact
                count = np.count_nonzero((prior == 2) & (touched == 2))
                error = PictureLayoutError(region, line, column,
                                           f"文字与相邻区域重叠 {count} px，首处 ({px}, {py})",
                                           char=char)
                if problems is None:
                    raise error
                problems.append((region, line, column, str(error)))
            np.maximum(prior, touched, out=prior)
    for region, text in regions:
        saved = region.get("preserved_pixels", ())
        if text == region["text"]:
            saved = (*saved, *region.get("template_pixels", ()))
        for dx, dy in saved:
            x, y = region["x"] + dx, region["y"] + dy
            canvas[y, x] = pixels[y * scale, x * scale]
    pixels = canvas.repeat(scale, 0).repeat(scale, 1)
    if pixels.shape[::-1] != image.size:
        resized = Image.new("P", pixels.shape[::-1])
        resized.info.update(image.info)
        image = resized
    else:
        image = image.copy()
    image.frombytes(pixels.tobytes())
    image.putpalette(bytes(v for color in colors for v in color))
    if data.startswith(b"XYZ1"):
        palette = bytes(image.getpalette()).ljust(768, b"\x00")
        return (
            b"XYZ1"
            + struct.pack("<HH", *image.size)
            + zlib.compress(palette + image.tobytes())
        )
    out = BytesIO()
    if original.mode != "P":
        image = image.convert(original.mode)
    image.save(out, format=original.format or "PNG")
    return out.getvalue()


class PictureSourceMismatch(ValueError):
    """The bytes already read during the source check do not match."""

    def __init__(self, filename, current, managed):
        super().__init__(f"{filename}：图片在导出后已被修改")
        self.current = current
        self.managed = managed


def check_picture_base(game, filename, original):
    current = graphic_path(game, filename).read_bytes()
    if current != original:
        previous = game / "StringScripts_Origin" / "PictureText" / "rendered" / filename
        managed = previous.read_bytes() if previous.is_file() else None
        if current != managed:
            raise PictureSourceMismatch(filename, current, managed)
    return current


def _read_regular_picture_snapshot(path, before=None):
    before = path.lstat() if before is None else before
    if not stat.S_ISREG(before.st_mode):
        raise ValueError("expected a regular picture file")
    with path.open("rb") as source:
        opened = os.fstat(source.fileno())
        if not stat.S_ISREG(opened.st_mode) or not os.path.samestat(before, opened):
            raise ValueError("picture changed while opening validation source")
        data = source.read()
        after = os.fstat(source.fileno())
    if (len(data), opened.st_mtime_ns) != (after.st_size, after.st_mtime_ns) or opened.st_size != after.st_size:
        raise ValueError("picture changed while reading validation source")
    return opened, data


def _read_managed_picture_snapshot(game, filename):
    path = game / "StringScripts_Origin" / "PictureText" / "rendered" / filename
    directory = game
    try:
        for part in path.relative_to(game).parts[:-1]:
            directory = directory / part
            if not stat.S_ISDIR(directory.lstat().st_mode):
                raise ValueError("managed picture directory is not a directory")
        before = path.lstat()
    except FileNotFoundError:
        # An absent entry in a checked path is not an unreadable or empty ledger.
        return None
    return _read_regular_picture_snapshot(path, before)[1]


def _confirmed_picture_source_edit(game, filename, current_backup, saved_backup, original, conflict):
    local_stat, local = _read_regular_picture_snapshot(current_backup)
    saved_stat, saved = _read_regular_picture_snapshot(saved_backup)
    if os.path.samestat(local_stat, saved_stat) or local != original or saved != original:
        return False
    managed = _read_managed_picture_snapshot(game, filename)
    if managed != conflict.managed:
        return False
    try:
        # Deliberately decode the already-read live bytes; never re-read the live file.
        for raw in (original, conflict.current, managed):
            if raw is not None:
                with load_image(raw) as image:
                    image.load()
    except Exception:
        # Only proof failed. The caller will emit the original local hard diagnosis.
        return False
    return True


def backup_picture_originals(game, works_dir, originals):
    """Keep the first scanned originals separately from mutable StringScripts."""
    from hashlib import blake2s
    from core.utils.output_mode import project_key, project_settings_path

    project = blake2s(project_key(game).encode("utf-8"), digest_size=8).hexdigest()
    backup = project_settings_path(game, works_dir).parent / "PictureText" / project / "original"
    for source in originals.rglob("*"):
        if source.is_file():
            target = backup / source.relative_to(originals)
            if not target.exists():
                target.parent.mkdir(parents=True, exist_ok=True)
                temporary = target.with_name(target.name + ".windy-copy")
                try:
                    shutil.copyfile(source, temporary)
                    temporary.replace(target)
                finally:
                    temporary.unlink(missing_ok=True)
    return backup


def stage_pictures(
    scripts,
    translations,
    stage,
    target_encoding,
    font_language=None,
    *,
    on_overflow=None,
    on_issue=None,
    import_pictures=True,
    backup=None,
    on_staged_source=None,
    on_source_conflict=None,
):
    folder = scripts / "PictureText"
    previous = scripts.parent / "StringScripts_Origin" / "PictureText" / "rendered"
    old_pictures = {path.relative_to(previous).as_posix() for path in previous.rglob("*") if path.is_file()}
    if not import_pictures:
        translations = {}
    if not translations and not old_pictures:
        return []
    assets, atlases = load_layout(folder) if translations else ({}, [])
    from core.engines.picture_blocks import editor_settings

    settings = editor_settings(folder) if translations else {}
    fitted = set(settings.get("fit_width", ()))
    placements = load_placements(folder) if translations else {}
    grouped = defaultdict(list)
    for key, values in translations.items():
        region = assets[key]
        filename = region["file"]
        changed = {value for value in values if value != region["text"]}
        if len(changed) > 1:
            raise ValueError(
                f"{filename}: conflicting translations for shared PictureText"
            )
        grouped[filename].append((region, next(iter(changed), region["text"])))
    for filename in sorted(old_pictures - grouped.keys()):
        _validate_resource_name(filename)
        grouped[filename] = []
    chars = set().union(*(render_characters(regions) for regions in grouped.values()))
    glyphs_out = (
        query_picture_glyphs(
            target_encoding, chars, scripts.parent, font_language=font_language
        )
        if chars
        else {}
    )
    missing = chars - glyphs_out.keys()
    outputs = []
    for filename, regions in grouped.items():
        for region, text in regions:
            missing_here = render_characters([(region, text)]) & missing if missing else ()
            if missing_here:
                absent = "".join(sorted({key[-1] for key in missing_here}))
                if on_issue is not None:
                    on_issue(filename, "missing-glyph", missing_count=len(set(absent)))
                error = PictureLayoutError(region, 1, 0, f"目标字体缺少字符：{absent}")
                if on_overflow is None:
                    raise error
                on_overflow(error)
                break
        else:
            missing_here = ()
        if missing_here:
            continue
        changed = any(r["text"] != text for r, text in regions)
        fit = changed and filename in fitted and regions[0][0].get("kind") == "banner"
        if not changed and filename not in old_pictures:
            continue
        local_original = folder / "original" / filename
        saved_original = scripts.parent / "StringScripts_Origin" / "PictureText" / "original" / filename
        original = local_original if local_original.is_file() else saved_original
        if not original.is_file() and backup is not None:
            original = backup / filename
        if not original.is_file():
            if on_issue is not None:
                on_issue(filename, "redraw-no-original" if changed else "restore-no-original")
                if changed:
                    raise ReportedPictureError(f"{filename}：缺少原图备份")
            if not changed:
                continue
        data = original.read_bytes()
        try:
            checked_source = check_picture_base(scripts.parent, filename, data)
        except (FileNotFoundError, ValueError) as error:
            if isinstance(error, PictureSourceMismatch) and changed and on_source_conflict is not None:
                try:
                    confirmed = _confirmed_picture_source_edit(
                        scripts.parent, filename, local_original, saved_original, data, error
                    )
                except (OSError, ValueError, TypeError):
                    confirmed = False
                if confirmed:
                    on_source_conflict(filename)
                    continue
            if on_issue is not None:
                action = "redraw" if changed else "restore"
                reason = "source-missing" if isinstance(error, FileNotFoundError) else "source-modified"
                on_issue(filename, f"{action}-{reason}")
                if changed:
                    raise ReportedPictureError(str(error)) from error
            if changed:
                raise
            continue
        if changed:
            try:
                rendered = render_asset(
                    data,
                    regions,
                    atlases,
                    glyphs_out,
                    fit_width=fit,
                    placements=placements,
                )
            except PictureLayoutError as error:
                if on_issue is not None:
                    on_issue(filename, error.reason, **error.geometry)
                if on_overflow is None:
                    raise
                on_overflow(error)
                continue
            changed = rendered != data
            data = rendered
        destination = graphic_path(stage, filename)
        destination.parent.mkdir(exist_ok=True, parents=True)
        destination.write_bytes(data)
        if on_staged_source is not None:
            on_staged_source(filename, checked_source)
        outputs.append((filename, changed))
    return outputs
