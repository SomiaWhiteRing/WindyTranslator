"""Indexed pixels, bitmap glyphs, System palettes and style sampling."""

import re
import struct
import sys
import zlib
from functools import cached_property
from io import BytesIO
from pathlib import Path
from zipfile import ZipFile

import numpy as np
from PIL import Image, UnidentifiedImageError

from core.engines import picture_scan_native as native_scan
from core.external.rtp_collection import RtpCollection
from core.utils.file_system import get_modules_path

FORMATS = {".png", ".bmp", ".xyz"}


GRAPHIC_FOLDERS = ("Picture", "Title", "Panorama")


COLOR = re.compile(r"\\C\[(1[0-9]|[0-9]|#[0-9A-Fa-f]{6})\]", re.IGNORECASE)


def _pack_pixels(values):
    return zlib.compress(values.tobytes()).hex()


def _pack_mask(mask):
    return _pack_pixels(np.packbits(mask))


def _unpack_pixels(encoded):
    return np.frombuffer(zlib.decompress(bytes.fromhex(encoded)), np.uint8)


def _source_paper(region):
    """Convert stored 16-row line cells back into the physical source rectangle."""
    height = region["height"]
    if region.get("source_baselines"):
        return _unpack_pixels(region["source_background"]).reshape(height, -1)
    pitch = region.get("row_pitch", 16)
    clip = region.get("clip_top", 0)
    data = _unpack_pixels(region["background"]).reshape(len(region["advances"]), 16, -1)
    if pitch == 16:
        return data.reshape(-1, data.shape[-1])[clip:clip+height]
    return np.concatenate([tile[clip:clip+pitch] for tile in data[:-1]] + [data[-1, clip:]])[:height]


def _unpack_mask(encoded, *, count=None):
    return np.unpackbits(_unpack_pixels(encoded), count=count)


def _palette(image):
    return np.asarray(image.getpalette(), dtype=np.uint8).reshape(-1, 3)


def _geometry(region):
    return region["x"], region["y"], region["width"], region["height"]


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
        try:
            width, height = struct.unpack_from("<HH", data, 4)
            raw = zlib.decompress(data[8:])
        except (struct.error, zlib.error) as error:
            raise UnidentifiedImageError("invalid XYZ data") from error
        if not width or not height or len(raw) < 768 + width * height:
            raise UnidentifiedImageError("incomplete XYZ image")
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
    def __init__(self):
        super().__init__()
        self.windows = {}

    @cached_property
    def packed(self):
        return np.ascontiguousarray(self, dtype=np.uint8)


def system_tables(game, encoding="932"):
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
    seen = set()
    for system in systems:
        if system.width < 160 or system.height < 80:
            continue
        rgb = np.array(system.convert("RGB"))
        # The top-left tile is the System window paper. Several sets can
        # share the text colours while using different window backgrounds.
        window = rgb[:32, :32].copy()
        tables.windows[window.tobytes()] = window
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
            # Keep the array alive through the native call even when two
            # workers populate the cached property at the same time.
            packed = tables.packed
            selected = native_scan.library().scan_styles(packed.ctypes.data, len(packed),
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


# Key by neighbour count, as in the original 4- and 8-connected layouts.
# The same stencil proves the source rim and paints the replacement.
OUTLINES = {
    count: (radius, tuple((y, x) for y in range(-radius, radius+1) for x in range(-radius, radius+1)
                         if 0 < x*x + y*y <= distance_squared))
    for count, radius, distance_squared in ((4, 1, 1), (8, 1, 2), (20, 2, 5))
}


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
