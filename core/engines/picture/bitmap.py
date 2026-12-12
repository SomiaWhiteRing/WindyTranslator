"""Indexed pixels, bitmap glyphs, System palettes and style sampling."""

import os
import re
import struct
import sys
import unicodedata
import zlib
from bisect import bisect_left
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from functools import cached_property, lru_cache
from io import BytesIO
from pathlib import Path
from threading import Lock, local
from zipfile import ZipFile

import numpy as np
from PIL import Image, ImageDraw, ImageFont, UnidentifiedImageError

from core.engines import picture_scan_native as native_scan
from core.engines.exact_patterns import Automaton
from core.external.rtp_collection import RtpCollection
from core.utils.file_system import get_modules_path
from core.utils.message_widths import query_glyphs

FORMATS = {".png", ".bmp", ".xyz"}


GRAPHIC_FOLDERS = ("Picture", "Title", "Panorama")


COLOR = re.compile(r"\\C\[(1[0-9]|[0-9]|#[0-9A-Fa-f]{6})\]", re.IGNORECASE)


_PICTURE_ENEMY_LATIN = re.compile(r"[A-ZＡ-Ｚ0-9０-９a-zａ-ｚ]+(?:[-－ー][A-ZＡ-Ｚ0-9０-９a-zａ-ｚ]+)*")


_PICTURE_COLORED_ENEMY_LATIN = re.compile(rf"(?i:{COLOR.pattern})|{_PICTURE_ENEMY_LATIN.pattern}")


def _pack_pixels(values):
    return zlib.compress(values.tobytes()).hex()


def _pack_mask(mask):
    return _pack_pixels(np.packbits(mask))


def _unpack_pixels(encoded):
    return np.frombuffer(zlib.decompress(bytes.fromhex(encoded)), np.uint8)


def _unpack_mask(encoded, *, count=None):
    return np.unpackbits(_unpack_pixels(encoded), count=count)


def _palette(image):
    return np.asarray(image.getpalette(), dtype=np.uint8).reshape(-1, 3)


def _geometry(region):
    return region["x"], region["y"], region["width"], region["height"]


def _ink_edges(occupied):
    return np.flatnonzero(np.diff(np.r_[False, occupied, False]))


def _ink_runs(occupied):
    return _ink_edges(occupied).reshape(-1, 2)


def _shift_ink(ink):
    shifted = np.zeros_like(ink)
    shifted[1:, 1:] = ink[:-1, :-1]
    return shifted


def _cast_shadow(ink):
    shifted = _shift_ink(ink)
    shifted &= ~ink
    return shifted


def load_image(data):
    if data.startswith(b"XYZ1"):
        width, height = struct.unpack_from("<HH", data, 4)
        raw = zlib.decompress(data[8:])
        image = Image.frombytes("P", (width, height), raw[768:])
        image.putpalette(raw[:768])
        return image
    image = Image.open(BytesIO(data))
    image.load()
    if image.mode == "P":
        size = len(image.getpalette() or ()) // 3
        if size < 256 and image.getextrema()[1] >= size:
            raise UnidentifiedImageError("pixel references an undefined palette entry")
    return image


def _font_file(name):
    return str(Path(os.environ.get("WINDIR", "C:/Windows")) / "Fonts" / name)


_MS_UI_GOTHIC = 1  # msgothic.ttc face index


_MS_MINCHO = 5


@lru_cache(maxsize=5)
def glyphs(index):
    if index == 3:
        # Two independently repeated Latin bitmap variants in RM2K captions.
        # Try them only after the ordinary font has failed the complete line.
        table = {w: dict(values) for w, values in glyphs(2).items()}
        for char, width, file, font_index in (("z", 5, "msgothic.ttc", 2), ("2", 6, "msmincho.ttc", 1)):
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
    def font(slot):
        glyph_set = query_glyphs(encoding, chars, game, slot=slot)
        # Batch equally shaped glyphs into a single raster operation. Preserve
        # the original character order when resolving identical bitmaps.
        groups = defaultdict(list)
        for char, (advance, x, y, width, height, bits) in glyph_set.items():
            if 0 < advance <= 16:
                groups[advance, x, y + 2, width, height].append((char, bits))
        cells = {}
        for (advance, x, y, width, height), members in groups.items():
            n = len(members)
            mask = np.frombuffer("".join(bits for _, bits in members).encode(), np.uint8)
            mask = (mask.reshape(n, height, width) == 49)
            x0, x1 = max(0, -x), min(width, advance - x)
            y0, y1 = max(0, -y), min(height, 16 - y)
            black = mask.sum(axis=(1, 2))
            glyphs = np.zeros((n, 16, advance), bool)
            if x0 < x1 and y0 < y1:
                ink = mask[:, y0:y1, x0:x1]
                valid = black == ink.sum(axis=(1, 2))
                glyphs[:, y + y0:y + y1, x + x0:x + x1] = ink
            else:
                valid = black == 0
            for i, (char, _) in enumerate(members):
                if valid[i] and (black[i] or char in (" ", "　")):
                    cells[char] = advance, glyphs[i].tobytes()

        table = defaultdict(dict)
        for char in glyph_set:
            if char in cells:
                advance, key = cells[char]
                _add_glyph(table[advance], key, char)
        return table

    if _free_threaded():
        with ThreadPoolExecutor(max_workers=2) as executor:
            tables = list(executor.map(font, (0, 1)))
    else:
        tables = [font(0), font(1)]
    return tables[:1] if tables[0] == tables[1] else tables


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
            if 0x21 <= code <= 0x7E and all(ord(path[0][0]) in (code, code + 0xFEE0) for path in found):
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


def _read_picture_item_names(path, encoding, table=0x0d):
    """Optional author-source corroboration, read only after a bounded candidate."""
    def read_int(stream):
        value=0
        for _ in range(5):
            b=stream.read(1)
            if not b:
                raise EOFError()
            value=(value<<7)|(b[0]&127)
            if b[0]<128:
                return value
        raise ValueError("invalid LCF integer")

    def fields(stream):
        while tag:=read_int(stream):
            count=read_int(stream)
            yield tag,count

    out=set()
    codec="utf-8" if str(encoding)=="65001" else "cp"+str(encoding)
    try:
        with Path(path).open("rb") as stream:
            if read_int(stream)!=11 or stream.read(11)!=b"LcfDataBase":
                return frozenset()
            for tag,n in fields(stream):
                if tag==table:
                    if not 0<n<=16*1024*1024:
                        return frozenset()
                    section=BytesIO(stream.read(n))
                    count=read_int(section)
                    if not 0<count<=100000:
                        return frozenset()
                    for _ in range(count):
                        read_int(section)  # item number, not a second name
                        for field,size in fields(section):
                            if field!=1 or not 1<=size<=192:
                                section.seek(size,1)
                                continue
                            raw=section.read(size)
                            if len(raw)!=size:
                                raise EOFError()
                            try:
                                name=raw.decode(codec)
                            except UnicodeError:
                                continue
                            name=re.sub(r"^(?:\\?\$[A-Za-z])+", "",name).strip()
                            if name and not any(ord(c)<32 for c in name):
                                out.add(name)
                    break
                stream.seek(n,1)
    except (OSError,EOFError,ValueError,LookupError):
        return frozenset()
    return frozenset(out)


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


def _project_pattern_tiles(game):
    """Read small original background components, not screenshot-derived guesses."""
    folder = game / "Panorama"
    if not folder.is_dir():
        return ()
    tiles = {}
    for path in sorted(folder.iterdir()):
        try:
            if path.suffix.lower() not in FORMATS or not path.is_file() or path.stat().st_size > 16384:
                continue
            image = load_image(path.read_bytes())
            if image.size != (32, 32):
                continue
            rgba = np.asarray(image.convert("RGBA"))
        except (OSError, ValueError, zlib.error):
            continue
        if not np.all(rgba[..., 3] == 255):
            continue
        rgb = np.ascontiguousarray(rgba[..., :3])
        if len(np.unique(rgb.reshape(-1, 3), axis=0)) >= 4:
            tiles.setdefault(rgb.tobytes(), rgb)
    return tuple(tiles.values())


def system_tables(game, encoding="932", *, window_tiles=None):
    default = _system_name(game, encoding)
    project = []
    systems = []
    folder = game / "System"
    if folder.is_dir():
        for path in sorted(folder.iterdir()):
            if path.suffix.lower() in FORMATS:
                try:
                    project.append((path.stem.casefold() == default, load_image(path.read_bytes())))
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
    if window_tiles is not None:
        tables.project_pattern_tiles = _project_pattern_tiles(game)
    tables.cursor_tiles = tuple(
        np.array(im.convert("RGB"))[:32, start:start+32].copy()
        for _, im in project if im.width >= 128 and im.height >= 32
        for start in (64, 96)
    )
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
                version.reshape(2, 16, 10, 16, 3) .transpose(0, 2, 1, 3, 4) .reshape(20, 16, 16, 3)
            )
            key = tiles.tobytes()
            if key not in seen:
                seen.add(key)
                tables.append(tiles)
    return tables


def _glyph_pixels(ink, line, start, width, spills, cell_height=16):
    cell = ink[line * cell_height : (line + 1) * cell_height, start : start + width]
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


def _sample_styles(region, a, palette, tables, *, ramp=None):
    x, top, right, nlines, lines, ink, base, shadow, font_index = region
    # An ASCII O at the end of a signed numeric bonus is a 0, not an
    # English letter. Limit this to a complete CJK attribute/value line.
    for i, line in enumerate(lines):
        if not any(ch == "O" for ch, _, _ in line):
            continue
        text = "".join(ch for ch, _, _ in line)
        signed = re.fullmatch(r"[○●・]?[一-鿿ぁ-ゖァ-ヺ]{1,12}[+＋][0-9０-９]{1,3}(O)[%％]?", text)
        if signed:
            j = signed.start(1)
            _, left, advance = line[j]
            previous, _, digit_advance = line[j-1]
            if advance == digit_advance:
                zero = "０" if "０" <= previous <= "９" else "0"
                lines = list(lines)
                lines[i] = [*line[:j], (zero, left, advance), *line[j+1:]]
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
    # Sparse punctuation can match a system colour by itself even though it
    # belongs to a gradient. Measure a verified ramp as a single font tile.
    indices = a[top:top+len(ink), x:right][ink]
    if ramp is not None and samples and np.ptp(indices) and np.isin(indices, ramp).all():
        y = np.nonzero(ink)[0] % 16
        levels = np.unique(y)
        votes = np.bincount(y*256 + indices, minlength=16*256).reshape(16, 256)
        tones = votes.argmax(1)
        # Preserve horizontal colour changes when scanlines do not explain the ink.
        if np.ptp(tones[levels]) and 4*votes.max(1).sum() >= 3*len(indices):
            samples = [(*samples[0][:2], levels, np.zeros_like(levels), palette[tones[levels]])]
    selected, markers, custom = _sample_style_slots(samples, tables)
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
        "background": _pack_pixels(base),
        "shadow": shadow,
        "spills": spills,
        "advances": [[width for _, _, width in line] for line in lines],
        "ink": _pack_mask(ink),
        "ink_palette": _pack_pixels(indices),
        "styles": custom,
        "atlas": selected,
    }
    if font_index == "anchored" and shadow is not None:
        actual = ~ink & (a[top:top+len(ink), x:right] == shadow) & (base != shadow)
        result["source_shadow"] = _pack_mask(actual)
    elif font_index == "spaced" and shadow is not None:
        actual = a[top : top + 16, x:right] == shadow
        result["source_shadow"] = _pack_mask(actual)
    elif shadow is not None:
        # Dithered shadows can use several palette indices for the same
        # stroke. Keep their original samples just as we do for the ink.
        visible = ink[:-1, :-1] & ~ink[1:, 1:]
        samples = a[top + 1 : top + ink.shape[0], x + 1 : right][visible]
        if np.any(samples != shadow):
            shades = np.full(ink.shape, shadow, dtype=np.uint8)
            shades[:-1, :-1][visible] = samples
            result["shadow_palette"] = _pack_pixels(shades[ink])
    return result


def _sample_style_slots(samples, tables):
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
                delta = np.abs(table[:, (yy + 2) % 16, (xx + 2) % 16].astype(np.int16) - colors)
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
    return selected, markers, custom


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
    def picture_item_names(self):
        return _read_picture_item_names(*self.item_db) if getattr(self,"item_db",None) else frozenset()

    @cached_property
    def picture_skill_names(self):
        return _read_picture_item_names(*self.item_db, table=0x0c) if getattr(self, "item_db", None) else frozenset()

    @cached_property
    def picture_enemy_names(self):
        return _read_picture_item_names(*self.item_db, table=0x0e) if getattr(self, "item_db", None) else frozenset()

    @cached_property
    def picture_enemy_latin_tokens(self):
        return frozenset(
            unicodedata.normalize("NFKC", token).replace("ー", "-")
            for name in self.picture_enemy_names
            for token in _PICTURE_ENEMY_LATIN.findall(name)
        )

    @cached_property
    def picture_state_names(self):
        return _read_picture_item_names(*self.item_db, table=0x12) if getattr(self, "item_db", None) else frozenset()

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
    def compact_stroke_index(self):
        # Encode each exact 16-bit column as one Unicode code point.
        index = Automaton()
        for shape, definitions in self.compact_strokes.items():
            if len(shape) <= 32:
                columns = (np.frombuffer(shape, dtype=">u2").astype(np.uint32) + 0x10000)
                choices = _spaced_glyph_choices(tuple(definitions))
                japanese = any(
                    "ぁ" <= ch <= "ヺ" or "一" <= ch <= "鿿" or "ｦ" <= ch <= "ﾟ"
                    for ch, *_ in choices
                )
                index.add_word(columns.astype(">u4").tobytes().decode("utf-32-be"), (
                    len(shape) // 2, shape in self.strokes, choices, japanese,
                ))
        index.make_automaton()
        return index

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
    def anchor_keys(self):
        keys = set()
        weights = 1 << np.arange(12, dtype=np.uint16)
        by_width = defaultdict(list)
        for packed, definitions in self.strokes.items():
            if len(packed) >= 8 and any(ch.isalnum() for ch, _, _ in definitions):
                by_width[len(packed)//2].append(packed)
        for width, words in by_width.items():
            bits = np.unpackbits(np.frombuffer(b"".join(words), np.uint8)).reshape(-1, width, 16)
            clean = (~(bits[:, :, :2].any((1, 2)) | bits[:, :, 14:].any((1, 2)))
                     & (bits.sum((1, 2)) >= 10))
            signatures = (bits[clean, :, 2:14] @ weights + 1).astype("<u2")
            keys.update(row.tobytes().decode("utf-16-le") for row in signatures)
        return keys

    @cached_property
    def anchors(self):
        index = Automaton()
        for key in self.anchor_keys:
            index.add_word(key, len(key))
        index.make_automaton()
        return index

    @cached_property
    def native_stroke_defs(self):
        return [
            (shape in self.strokes, _spaced_glyph_choices(tuple(self.compact_strokes[shape])))
            for shape in self.native_shapes
        ]

    @cached_property
    def native_fixed_fonts(self):
        return {}

    def decode_cells(self, cell, profile):
        dll = native_scan.library()
        if profile == 4 or dll is None or not hasattr(dll, "scan_fixed_line"):
            return decode_line(cell, profile)
        key = id(profile) if isinstance(profile, dict) else profile
        fonts = self.native_fixed_fonts
        if key not in fonts:
            with self._native_font_locks.setdefault(("fixed", key), Lock()):
                if key not in fonts:
                    table = profile if isinstance(profile, dict) else glyphs(profile)
                    font = None if max(table, default=0) > 16 else native_scan.fixed_font(dll, self, table)
                    fonts[key] = font, table
        font, _ = fonts[key]
        return native_scan.fixed_path(cell, font) if font else decode_line(cell, profile)

    @cached_property
    def _decoded_cell_cache(self):
        return local()

    @property
    def decoded_cells(self):
        cache = self._decoded_cell_cache
        if not hasattr(cache, "entries"):
            cache.entries = {}, {}
        return cache.entries

    @cached_property
    def _native_font_locks(self):
        return {}

    @cached_property
    def native_full_fonts(self):
        return {}

    def _decode_tracked(self, ink, name, *, native=None):
        source = getattr(self, name)
        dll = native_scan.library()
        font = None
        if dll is not None and hasattr(dll, "scan_full_line"):
            fonts = self.native_full_fonts
            font = fonts.get(name)
            if font is None:
                with self._native_font_locks.setdefault(("tracked", name), Lock()):
                    font = fonts.get(name)
                    if font is None:
                        font = fonts[name] = native_scan.full_font(dll, self, source, native, _spaced_glyph_choices)
        return _spaced_line(ink, source, native=native, full_font=font)

    def tracked_line(self, ink):
        line = self._decode_tracked(ink, "strokes")
        if line:
            return line
        mixed = self._decode_tracked(ink, "shifted_strokes", native=self.strokes)
        if mixed:
            for dy in (-1, 1):
                if not ink[0 if dy < 0 else -1].any() and self._decode_tracked(
                    np.roll(ink, dy, axis=0), "strokes"
                ):
                    return None
        if mixed or not self.icons:
            return mixed
        return self._decode_tracked(ink, "icon_strokes")

    @cached_property
    def icon_strokes(self):
        return self.icons | self.strokes

    @cached_property
    def shifted_strokes(self):
        # Shift packed columns rather than unpacking each glyph separately.
        # Either move is allowed only if every original pixel survives.
        shifted = {}
        by_width = defaultdict(list)
        for bits, variants in self.strokes.items():
            by_width[len(bits)//2].append((bits, variants))
        for width, entries in by_width.items():
            words = np.frombuffer(b"".join(bits for bits, _ in entries), dtype=">u2").reshape(-1, width)
            up = (words << 1).astype(">u2")
            down = (words >> 1).astype(">u2")
            move_up = ~((words & 0x8000).any(1))
            move_down = ~((words & 1).any(1))
            for i, (_, variants) in enumerate(entries):
                for allowed, cell in ((move_up[i], up[i]), (move_down[i], down[i])):
                    if allowed:
                        key = cell.tobytes()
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
                shadow = _shift_ink(ink)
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


def _embedded_exfont(path):
    """Read a bitmap resource without loading or executing the game's code."""
    import ctypes as ct
    from ctypes import wintypes as wt

    kernel = ct.WinDLL("kernel32", use_last_error=True)
    signatures = {
        "LoadLibraryExW": (wt.HMODULE, (wt.LPCWSTR, wt.HANDLE, wt.DWORD)),
        "FindResourceW": (wt.HRSRC, (wt.HMODULE, wt.LPCWSTR, ct.c_void_p)),
        "SizeofResource": (wt.DWORD, (wt.HMODULE, wt.HRSRC)),
        "LoadResource": (wt.HGLOBAL, (wt.HMODULE, wt.HRSRC)),
        "LockResource": (ct.c_void_p, (wt.HGLOBAL,)),
        "FreeLibrary": (wt.BOOL, (wt.HMODULE,)),
    }
    for name, (result, args) in signatures.items():
        function = getattr(kernel, name)
        function.restype, function.argtypes = result, args
    module = kernel.LoadLibraryExW(str(path), None, 2)  # LOAD_LIBRARY_AS_DATAFILE
    if not module:
        return None
    try:
        resource = kernel.FindResourceW(module, "EXFONT", 2)  # RT_BITMAP
        if not resource:
            return None
        size = kernel.SizeofResource(module, resource)
        data = kernel.LoadResource(module, resource)
        if data and size:
            address = kernel.LockResource(data)
            if address:
                return ct.string_at(address, size)
        return None
    finally:
        kernel.FreeLibrary(module)


def _first_bearings(profiles, game=None):
    # An exact prefix of the first inked glyph suggests possible pen origins.
    # Leave the last column out because proportional glyphs can overhang it.
    bearings = _GlyphBearings(set)
    bearings.icons = {}
    if game is not None:
        exfont = next((p for p in game.iterdir() if p.name.casefold() == "exfont.png"), None)
        data = exfont.read_bytes() if exfont else None
        if data is None and os.name == "nt" and (game / "RPG_RT.exe").is_file():
            data = _embedded_exfont(game / "RPG_RT.exe")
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
    seen_tables = set()
    for profile in profiles:
        table = (
            profile
            if isinstance(profile, dict)
            else glyphs(2 if profile == 4 else profile)
        )
        identity = id(table)
        if identity in seen_tables:
            continue
        seen_tables.add(identity)
        for width, cells in table.items():
            if width in (6, 12):
                merged = bearings.mixed[width]
                for bits, char in cells.items():
                    if bits not in merged:
                        merged[bits] = char
                    elif merged[bits] != char:
                        merged[bits] = None
            painted = [(bits, char) for bits, char in cells.items() if char and char.strip()]
            if not painted:
                continue
            rasters = np.frombuffer(b"".join(bits for bits, _ in painted), np.uint8).reshape(-1, 16, width)
            inked = rasters.any(axis=1)
            lefts = inked.argmax(axis=1)
            rights = width - inked[:, ::-1].argmax(axis=1)
            packed = np.packbits(rasters.transpose(0, 2, 1), axis=2).reshape(-1, 2 * width)
            for i in np.flatnonzero(inked.any(axis=1)).tolist():
                char = painted[i][1]
                cell = rasters[i]
                first, last = int(lefts[i]), int(rights[i])
                shape = packed[i, first * 2:last * 2].tobytes()
                bearings.strokes[shape].add((char, first, width))
                length = min(3, max(1, width - first - 1))
                bearings[cell[:, first : first + length].tobytes()].add(first)
                if width == 6 and char in "0123456789":
                    # Score counters can centre proportional digit bitmaps in
                    # equal-width cells. Retain all strokes and the baseline.
                    start = (width - (last - first)) // 2
                    centered = np.zeros_like(cell)
                    centered[:, start : start + last - first] = cell[:, first:last]
                    key = centered.tobytes()
                    if key not in merged:
                        merged[key] = char
                    elif merged[key] != char:
                        merged[key] = None
                    size = min(3, max(1, width - start - 1))
                    bearings[centered[:, start : start + size].tobytes()].add(start)
    return bearings


@lru_cache(maxsize=8192)
def _spaced_glyph_choices(shapes):
    # Shapes with identical bearing/advance have the same transitions; only
    # their fixed penalty and character tie-break can choose between them.
    best = {}
    for ch, bearing, advance in shapes:
        penalty = int(advance != (6 if ch.isascii() else 12)) + int("Α" <= ch <= "Ω" or "А" <= ch <= "Я")
        geometry = bearing, advance
        value = penalty, ch
        if geometry not in best or value < best[geometry]:
            best[geometry] = value
    return tuple((ch, bearing, advance, penalty) for (bearing, advance), (penalty, ch) in best.items())


def _spaced_line(ink, strokes, overprints=None, offset=0, *, native=None, compact=False,
                 origin_x=0, suffixes=None, row_strokes=None, native_row=None,
                 prepared=None, full_font=None):
    """Cover every ink column with exact standard glyphs on one baseline."""
    if prepared is None:
        columns = np.flatnonzero(ink.any(0)).tolist()
        packed = np.packbits(ink.T, axis=1).tobytes()
        width, packed_origin = ink.shape[1], 0
    else:
        columns, packed, width = prepared
        packed_origin = origin_x
    if not len(columns):
        return
    first, last = int(columns[0]) - packed_origin, int(columns[-1]) - packed_origin
    if row_strokes is not None:
        if not any(
            end <= origin_x + last + 1 and (exact or native is not None)
            for end, exact, _ in row_strokes.get(origin_x + first, ())
        ):
            return
    elif not overprints and not any(
        packed[first * 2 : end * 2] in strokes
        for end in range(first + 1, min(first + 16, last + 1) + 1)
    ):
        return

    def glyphs(left):
        if row_strokes is not None:
            for end, exact, definitions in row_strokes.get(origin_x + left, ()):
                if end > origin_x + last + 1:
                    break
                if exact or native is not None:
                    yield end - origin_x, not exact, definitions
            return
        for end in range(left + 1, min(left + 16, last + 1) + 1):
            shape = packed[2 * left : 2 * end]
            definitions = (
                overprints.get((offset + left, offset + end)) if overprints else None
            ) or strokes.get(shape)
            if definitions:
                yield end, native is not None and shape not in native, _spaced_glyph_choices(tuple(definitions))
    if full_font is not None:
        path = native_scan.full_path(packed, width, full_font, compact, native is not None)
        if not path:
            return
    elif native_row is not None:
        path = native_scan.spaced_path(columns, origin_x, native_row, native is not None,
                                       absolute=prepared is not None)
        if not path:
            return
    else:
        best = {}
        for left in reversed(columns):
            absolute = origin_x + left
            # Bearings in these 16-column glyphs cannot reach back across this margin.
            reusable = suffixes is not None and left >= 16
            if reusable and absolute in suffixes:
                best[left] = suffixes[absolute]
                continue
            choices = {}
            for end, variant, definitions in glyphs(left):
                index = bisect_left(columns, end)
                tails = (
                    best.get(columns[index], {}) if index < len(columns) else {origin_x + end: (0, [])}
                )
                if not tails:
                    continue
                native_penalty = 6 * variant
                for ch, bearing, advance, penalty in definitions:
                    pen = absolute - bearing
                    if pen < origin_x and left != first:
                        continue
                    for next_pen, (cost, tail) in tails.items():
                        gap = next_pen - (pen + advance)
                        # Narrow marks can share more than four blank bearing
                        # columns. Their ink has already been partitioned at end.
                        if tail and (next_pen <= pen if compact else gap < -4):
                            continue
                        # Small offsets are tracking; whole blank advances are spaces.
                        spaces = gap // 6 if tail and gap >= 6 else 0
                        score = cost + 12 + penalty + native_penalty + (abs(gap - spaces * 6) if tail else 0)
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
        letters = [packed[2*(packed_origin+left):2*(packed_origin+end)]
                   for ch, _, left, end, _, _ in path if ch.isalnum()]
        if not letters or sum(shape in native for shape in letters) * 2 <= len(letters):
            return
    if sum(ch.isalnum() for ch, *_ in path) < 2 and not (
        len(path) == 1
        and overprints
        and (offset + path[0][2], offset + path[0][3]) in overprints
    ):
        return
    return _tracked_path_layout(path, width)


def _tracked_path_layout(path, width):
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
    stop = min(width, max(previous_end, pen + advance))
    origin = starts[0][1]
    line = [
        (ch, x - origin, right - x)
        for (ch, x), (_, right) in zip(starts, [*starts[1:], ("", stop)])
    ]
    return origin, line


_DIAGONAL_CAST_OFFSETS = ((-1, -1), (-1, 1), (1, -1), (1, 1))


def _free_threaded():
    return not getattr(sys, "_is_gil_enabled", lambda: True)()


def _styled_lines(text, initial="0"):
    active = initial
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
