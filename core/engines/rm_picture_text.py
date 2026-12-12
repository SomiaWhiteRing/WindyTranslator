"""Project scan, stable PictureText identifiers and image import."""

import json
import os
import re
import sys
import tempfile
import zlib
from collections import Counter, defaultdict
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
from contextlib import ExitStack
from copy import deepcopy
from functools import cached_property, lru_cache
from itertools import chain
from multiprocessing import current_process
from pathlib import Path
from threading import Lock, local
from time import monotonic

import numpy as np
from PIL import UnidentifiedImageError

from core.engines import picture_scan_native as native_scan
from core.engines.picture import captions, decoration, joining, menus, outlines, templates
from core.engines.picture import fields as field_reader
from core.engines.picture import labels as label_reader
from core.engines.picture.bitmap import (
    _MS_MINCHO,
    _MS_UI_GOTHIC,
    COLOR,
    FORMATS,
    GRAPHIC_FOLDERS,
    _first_bearings,
    _font_file,
    _free_threaded,
    _GlyphBearings,
    _indexed,
    _palette,
    _plain_lines,
    _source_fonts,
    _styled_lines,
    decode_line,
    glyphs,
    load_image,
    system_tables,
)
from core.engines.picture.layout import (
    _align_cell_fields,
    _infer_center_layouts,
    _strip_header,
    _validate_resource_name,
    _verify_text_spaces,
    checked_placement,
    classify_picture_types,
    classify_pictures,
    default_placement,
    graphic_files,
    graphic_path,
    is_fitted_strip,
    load_layout,
    load_placements,
    manual_placement_limits,
    picture_pixel_origin,
    picture_type_index,
    placement_limits,
)
from core.engines.picture.recognition import _read_picture_layout, _variant_label, recognize
from core.engines.picture.render import (
    TranslationBounds,
    glyph_key,
    query_picture_glyphs,
    render_asset,
    render_characters,
)
from core.engines.picture_blocks import PictureLayoutError, PictureWidthError, format_block, resource_id
from core.engines.rm_picture_roles import programmed_single_cell_banks, programmed_vertical_picture_banks
from core.error_reports import ReportedPictureError
from core.utils.file_system import get_modules_path
from core.utils.text_processing import has_japanese_letters, is_japanese_source

__all__ = (
    "COLOR", "FORMATS", "GRAPHIC_FOLDERS", "PictureFrameIndexError", "PictureLayoutError",
    "PictureWidthError", "TranslationBounds", "check_picture_base", "checked_placement",
    "classify_picture_types", "classify_pictures", "decode_line", "default_placement",
    "get_modules_path", "glyph_key", "glyphs", "graphic_files", "graphic_path", "is_fitted_strip",
    "load_image", "load_layout", "load_picture_filenames", "load_placements", "load_rendered_pictures",
    "manual_placement_limits", "native_scan", "picture_fingerprint", "picture_pixel_origin",
    "picture_storage", "picture_type_index", "placement_limits", "prepare", "query_picture_glyphs",
    "recognize", "render_asset", "render_characters", "stage_pictures", "system_tables",
)


def _program_picture_key(value, codec):
    # Decode first: a Shift-JIS trail byte can equal an ASCII backslash.
    return value.decode(codec).replace("\\", "/").casefold()


def _unique_program_picture_files(game, files, references):
    matches = defaultdict(list)
    for name, source in files.items():
        rel = source.relative_to(game)
        if len(rel.parts) < 2 or rel.parts[0].casefold() != "picture":
            continue
        key = "/".join((*rel.parts[1:-1], rel.stem)).casefold()
        if key in references:
            matches[key].append((name, source))
    # An event's extensionless name cannot prove which physical file is a glyph.
    return (items[0] for items in matches.values() if len(items) == 1)


def _program_single_cell(image):
    if image.mode != "P" or image.size not in ((12, 12), (13, 13), (16, 16)):
        return False
    if image.width <= 13:
        return True
    alpha = image.info.get("transparency")
    if not isinstance(alpha, int):
        return False
    a = np.asarray(image)
    if not (np.all(a[[0,-1]] == alpha) and np.all(a[:,[0,-1]] == alpha)):
        return False
    ys, xs = np.where(a != alpha)
    return bool(xs.size and np.ptp(xs) < 12 and np.ptp(ys) < 12)


def _cell_shape(ink):
    """Compare tight silhouettes independently of palette order and padding."""
    y, x = np.nonzero(ink)
    if x.size:
        tile = ink[y.min():y.max()+1, x.min():x.max()+1]
        return tile.shape, np.packbits(tile).tobytes()


def _keyboard_cells(entries, source, shapes):
    """Exclude selectable glyphs witnessed in a runtime bank, keeping button labels."""
    if len(shapes) < 48 or len(entries) < 48:
        return ()
    image = load_image(source.read_bytes())
    if image.mode != "P":
        return ()
    pixels = np.asarray(image)
    paper = np.bincount(pixels.ravel()).argmax()
    matched = []
    distinct = set()
    for key, r in entries.items():
        words = COLOR.sub("", r["text"]).split()
        if (r["scale"] != 1 or r.get("grid") or len(r["advances"]) != 1
                or not words or any(len(word) != 1 for word in words)):
            continue
        x, y = r["x"], r["y"]
        ink = pixels[y:y+r["height"], x:x+r["width"]] != paper
        cols = np.flatnonzero(ink.any(0))
        if not cols.size:
            continue
        runs = np.split(cols, np.flatnonzero(np.diff(cols) > 6) + 1)
        if len(runs) != len(words):
            continue
        glyphs = {_cell_shape(ink[:, c[0]:c[-1]+1]) for c in runs}
        if glyphs <= shapes:
            matched.append(key)
            distinct.update(glyphs)
    return matched if len(distinct) >= 48 else ()


class PictureFrameIndexError(ReportedPictureError):
    def __init__(self, status, stdout, stderr):
        self.result = (status or 1, stdout, stderr or "读取图片分帧信息失败")
        super().__init__(self.result[2])


def _prepare_thread_fonts(bearings, profiles):
    """Publish read-only font indexes before image tasks share them."""
    ink = np.zeros((16, 8), bool)
    # These cached properties hold mutable per-profile indexes or local state;
    # create them once before the initializer fans out requests.
    _ = (bearings._native_font_locks, bearings.native_fixed_fonts,
         bearings.native_full_fonts, bearings._decoded_cell_cache)
    def prepare_cells():
        bearings.cells = joining._cell_patterns(bearings)
        bearings.cell_signatures = {}

    with ThreadPoolExecutor(max_workers=8) as pool:
        tasks = [
            pool.submit(native_scan.warm_anchor_font, bearings),
            pool.submit(prepare_cells),
            pool.submit(native_scan.prefix_font, native_scan.library(), bearings),
            *(pool.submit(bearings.decode_cells, ink, profile) for profile in (*profiles, bearings.mixed)),
            pool.submit(bearings._decode_tracked, ink, "strokes"),
            pool.submit(bearings._decode_tracked, ink, "shifted_strokes", native=bearings.strokes),
        ]
        if bearings.icons:
            tasks.append(pool.submit(bearings._decode_tracked, ink, "icon_strokes"))
        for task in tasks:
            task.result()


_picture_worker = local()


def _picture_scan_processes(total):
    count = min(16, max(1, (os.cpu_count() or 1) - 1), max(1, total // 64))
    if sys.platform == "win32":
        import ctypes

        # MEMORYSTATUSEX: size, load, then seven 64-bit byte counters.
        memory = (ctypes.c_uint64 * 8)(64)
        if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(memory)):
            # A worker reserves more committed memory than it keeps resident.
            # Budget the two separately so free RAM is not charged for both.
            resident = ((memory[2] >> 20) - 1536) // 256
            committed = ((memory[4] >> 20) - 1536) // 768
            count = max(1, min(count, resident, committed))
    return count


def _init_picture_worker(tables, engine_fonts, tiles, bearing_state):
    worker = _picture_worker
    worker.tables, worker.tiles = tables, tiles
    worker.profiles = field_reader._profiles(engine_fonts)
    if isinstance(bearing_state, _GlyphBearings):
        worker.bearings = bearing_state
    else:
        index, attributes = bearing_state
        worker.bearings = _GlyphBearings(set, index)
        vars(worker.bearings).update(attributes)
    worker.picture_cache = lru_cache(maxsize=32)(_recognize_file)
    worker.legacy_cache = lru_cache(maxsize=32)(_recognize_legacy_file)
    # Processes already copy results at the queue boundary. Threaded results
    # must not share mutable region dictionaries with the cached recognition.
    worker.copy_results = isinstance(bearing_state, _GlyphBearings)


def _recognize_file(data):
    try:
        image = load_image(data)
    except (UnidentifiedImageError, OSError, zlib.error):
        return None, None
    worker = _picture_worker
    return image.size, _read_picture_layout(image, worker.tables, worker.profiles, worker.bearings, worker.tiles)


def _scan_picture_path(path):
    data = path.read_bytes()
    # Cache exact file bytes, including the palette. The parent receives an
    # independent set of regions through the process queue for each filename.
    small = len(data) <= 256 * 1024
    read = _picture_worker.picture_cache if small else _recognize_file
    size, result = read(data)
    if result and small and _picture_worker.copy_results:
        result = deepcopy(result)
    return size, result, data if result else None


def _recognize_legacy_file(data, existing=()):
    try:
        image = load_image(data)
    except (UnidentifiedImageError, OSError, zlib.error):
        return None, None
    result = recognize(image, _picture_worker.tables, profiles=_picture_worker.profiles,
                       bearings=_picture_worker.bearings, existing=existing, window_tiles=_picture_worker.tiles)
    return image.size, result[1:] if result else None


def _scan_legacy_picture(path, saved, existing):
    data = (saved if saved.is_file() else path).read_bytes()
    if not existing and len(data) <= 256 * 1024:
        size, result = _picture_worker.legacy_cache(data)
        if result and _picture_worker.copy_results:
            result = deepcopy(result)
    else:
        size, result = _recognize_legacy_file(data, existing)
    # The parent still aligns new and existing regions together and writes backups.
    return size, result, data if result or existing else None


def _initial_scan_jobs(files, usages, preferred, pool, limit, on_done=None,
                       *, known=None, originals=None, file_names=None):
    # Commit in serial order, but start larger jobs first within a bounded
    # window so a single large image does not delay the whole worker queue.
    ordered = sorted(files.items())
    for start in range(0, len(ordered), limit):
        batch = ordered[start:start+limit]
        pending = []
        for index, (name, path) in enumerate(batch):
            actual = file_names.get(name, name) if file_names is not None else name
            stem = actual[:-len(path.suffix)].casefold()
            uses = usages[actual.casefold()]
            if preferred[stem] == path:
                uses = uses | usages[stem]
            if all(not cols and not rows for cols, rows, _ in uses):
                saved = originals / name
                scan_path = saved if saved.is_file() else path
                pending.append((scan_path.stat().st_size, index, saved, scan_path))
        futures = {}
        for _, index, saved, scan_path in sorted(pending, key=lambda job: -job[0]):
            name, path = batch[index]
            if known is None:
                future = pool.submit(_scan_picture_path, scan_path)
            else:
                future = pool.submit(
                    _scan_legacy_picture, path, saved, tuple(known.get(name, {}).values()),
                )
            if on_done is not None:
                future.add_done_callback(on_done)
            futures[index] = future
        for index, (name, path) in enumerate(batch):
            yield name, path, False, futures.pop(index, None)


def _grid_conflict_has_text(image, uses, tables, engine_fonts, bearings):
    """An incompatible crop matters only if it prevents editing probable text."""
    w,h = image.size
    crops = set()
    for c,r,frame in uses:
        if c == r == 0:
            crops.add((0,0,w,h,False))
            continue
        if not c or not r or w%c or h%r or c*r > 32:
            return True  # The actual frames cannot be safely audited.
        fw,fh = w//c,h//r
        valid = range(c*r) if not frame else (frame-1,)
        for n in valid:
            if not 0 <= n < c*r:
                return True
            x,y = (n%c)*fw,(n//c)*fh
            crops.add((x,y,x+fw,y+fh,True))
    for x,y,r,b,sheet in crops:
        found = recognize(image.crop((x,y,r,b)),tables,engine_fonts,bearings=bearings,sheet=sheet)
        if found and any(row["height"] > 7 for row in found[2]):
            return True
    return False


def _refine_picture_layout(image, tables, bearings, regions):
    """Resolve line breaks and columns before applying the language filter."""
    w, h = image.size
    if image.mode == "P" and 3 <= len(regions) <= 18 and 160 <= w <= 640 and 96 <= h <= 512:
        pixels = np.asarray(image)
        palette = _palette(image)
        alpha = image.info.get("transparency")
        paragraph = captions._centered_cardinal_paragraph(pixels, palette, bearings, regions, alpha)
        if paragraph is not None:
            return [paragraph]
        regions = captions._centered_outline_blocks(pixels, palette, bearings, regions, alpha)
        if len(regions) == 4:
            regions = captions._centered_plain_doublets(pixels, palette, bearings, regions, alpha) or regions
    if len(regions) == 1 and decoration._shadow_halfwidth_alias(image, regions[0]):
        return []
    return label_reader._split_witnessed_numeric_columns(image, tables, regions)


def _recover_picture_fields(image, tables, bearings, regions, *, filtered):
    """Recover fields anchored by surrounding rows of an indexed original."""
    if image.mode != "P":
        return
    w, h = image.size
    alpha = image.info.get("transparency")
    if (w < 36 or h < 56) and not (filtered and len(regions) == 2):
        return
    pixels = np.asarray(image)
    palette = _palette(image)
    if alpha is None:
        if filtered and len(regions) == 2:
            regions.extend(label_reader._native_stat_gap_rows(pixels, palette, tables, bearings, regions))
        if 96 <= w <= 640 and 56 <= h <= 4096:
            regions.extend(captions._adjacent_cast_card_rows(pixels, palette, tables, bearings, regions))
    regions.extend(captions._centered_credit_latin_gap(pixels, palette, tables, bearings, regions, alpha))
    if alpha is None:
        regions.extend(captions._witnessed_latin_rows(pixels, palette, tables, bearings, regions))
    if (120 <= w <= 768 and 96 <= h <= 600
            and (alpha is None or isinstance(alpha, int))):
        gap = label_reader._native_color_list_gap(pixels, palette, bearings, regions, alpha)
        if gap is not None:
            regions.append(gap)


def _recover_picture_label(image, tables, bearings):
    """With no surviving anchors, require a complete, independently backed field."""
    alpha = image.info.get("transparency")
    if image.mode != "P" or (alpha is not None and not isinstance(alpha, int)):
        return []
    pixels = np.asarray(image)
    palette = _palette(image)
    label = outlines._solid_palette_outline_label(pixels, palette, bearings, alpha)
    if label is not None:
        return [label]
    rows = label_reader._compact_adjacent_label_rows(pixels, palette, bearings, alpha)
    if rows:
        return rows
    caption = captions._flat_native_caption(pixels, palette, bearings, alpha)
    if caption is not None:
        return [caption]
    return (menus._witnessed_rail_menu_rows(pixels, palette, tables, bearings, alpha)
            or captions._complete_solid_rows(pixels, palette, tables, bearings, [], alpha))


def _complete_picture_edges(image, tables, bearings, regions):
    """Preserve independent neighbours when completing a clipped edge."""
    if image.mode != "P" or image.info.get("transparency") is not None:
        return regions
    size = image.size
    w, h = size
    if 18 <= h <= 20 and 48 <= w <= 384:
        pixels = np.asarray(image)
        palette = _palette(image)
        label = outlines._isolated_outline_label(pixels, palette, bearings)
        if label:
            edge = label["width"]
            overlaps = [r for r in regions if r["x"] < edge]
            body = COLOR.sub("", label["text"])
            upgraded = None
            if (all(r.get("kind") == "fixed" and r["x"]+r["width"] <= edge
                    and COLOR.sub("", r["text"]) in body for r in overlaps)
                    and not any(COLOR.sub("", r["text"]) == body for r in overlaps)):
                upgraded = [r for r in regions if r not in overlaps] + [label]
            prefix = outlines._isolated_accent_prefix(pixels, palette, bearings, label)
            if prefix and not any(
                r["x"] < prefix["x"]+prefix["width"]
                and prefix["x"] < r["x"]+r["width"] for r in regions
            ):
                upgraded = (regions if upgraded is None else upgraded) + [prefix]
            if upgraded is not None:
                return upgraded
    elif 25 <= h <= 64 and 48 <= w <= 640 and len(regions) >= 3 and any(r.get("uncertain") for r in regions):
        palette = _palette(image)
        return captions._packed_cast_rows(np.asarray(image), palette, tables, bearings, regions) or regions
    elif w >= 150 and h >= 65 and any(r.get("uncertain") and (
            10 <= r["height"] <= 16 and r["width"] >= 28
            or size == (320, 240) and 8 <= r["height"] <= 14 and r.get("clip_top")
    ) for r in regions):
        pixels = np.asarray(image)
        palette = _palette(image)
        for index, prior in enumerate(regions):
            full = (outlines._exclude_continuous_frame_ink(pixels, palette, bearings, prior)
                    or outlines._complete_flat_line_lead(pixels, palette, bearings, prior)
                    or menus._periodic_zero_ink_lead(pixels, palette, bearings, prior))
            if not full:
                continue
            l, t, rr, b = full["limits"]
            if any(r is not prior and r["x"] < rr and r["x"]+r["width"] > l
                   and r["y"] < b and r["y"]+r["height"] > t for r in regions):
                continue
            regions[index] = full
    return regions


def _verify_source_regions(source, tables, bearings, row_profiles, regions, *, new, japanese):
    """Reject unowned ink before backing up a file or emitting editable fields."""
    original = _indexed(source)
    if original is None:
        return regions
    pixels = np.asarray(original)
    regions = [r for r in regions if not decoration._source_layer_owns_ink(pixels, r)]
    if not regions:
        return []
    opaque = original.info.get("transparency") is None
    palette = _palette(original)
    if japanese and new and source.mode == "P":
        if len(pixels) <= 16 and len(regions) > 1:
            rejected = decoration._unread_strip_cells(pixels, regions)
            regions = [r for r in regions if id(r) not in rejected]
        if len(regions) == 1 and label_reader._uncertain_digit_axis_mark(pixels, regions[0]):
            return []
        if opaque:
            if len(regions) == 2:
                pair = (label_reader._witnessed_indented_dialogue_pair(pixels, palette, bearings, regions, None)
                        or captions._recover_two_tight_title_rows(pixels, palette, bearings, regions))
                if pair is not None:
                    regions = [pair]
            if decoration._sparse_cell_illustration(pixels, bearings, regions):
                return []
            if len(regions) == 1:
                row = regions[0]
                if (decoration._lone_match_in_unproved_compact_rows(pixels, bearings, row)
                        or decoration._unbacked_clipped_label(pixels, palette, bearings, row)):
                    return []
                upper = captions._recover_rule_prefixed_row(pixels, palette, bearings, row)
                restored = (captions._complete_solid_caption_prefix(pixels, palette, tables, row)
                            or outlines._restore_whole_cardinal_label(pixels, palette, bearings, row)
                            or outlines._restore_framed_text_without_new_shadow(pixels, palette, bearings, row))
                if restored is not None:
                    regions = [restored]
                else:
                    regions = captions._bounded_packed_caption_pane(pixels, palette, bearings, row) or regions
                if upper is not None:
                    regions = [upper, *regions]
                elif (len(regions) == 1 and regions[0] is row and row.get("uncertain")
                      and row["height"] == 16 and row.get("shadow") is None and not row.get("clip_top")):
                    regions = captions._complete_solid_rows(pixels, palette, tables, bearings, regions)
    if row_profiles and len(regions) >= 2:
        recovered = captions._recover_proved_source_rows(pixels, palette, tables, row_profiles, bearings, regions)
        regions.extend(r for r in recovered if not decoration._source_layer_owns_ink(pixels, r))
        if opaque:
            if new and any(r.get("height") == 16 and r.get("shadow") is None for r in regions):
                regions = captions._complete_solid_rows(pixels, palette, tables, bearings, regions)
            regions.extend(captions._witnessed_packed_prose(pixels, palette, tables, row_profiles, bearings, regions))
            if new:
                sidebar = captions._recover_exact_sidebar_rows(pixels, palette, tables, row_profiles, bearings, regions)
                if sidebar:
                    regions = sidebar
                elif japanese and source.mode == "P" and len(regions) >= 5:
                    regions = captions._recover_compact_caption_body(pixels, palette, bearings, regions)
    if new and japanese and opaque and source.mode == "P":
        regions = captions._verify_whole_words(pixels, palette, bearings, regions)
    return regions


def _picture_script_blocks(entries):
    """Emit confirmed text in physical reading order, keeping frame keys separate."""
    by_frame = defaultdict(list)
    for key, r in sorted(entries.items(), key=lambda pair: (pair[1]["y"], pair[1]["x"])):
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
            continue
        suffix = ""
        if r.get("frame"):
            cols, rows = r["grid"]
            suffix = f"|{cols}x{rows}|{r['frame']}"
        by_frame[suffix].append(format_block(key, r["text"]))
    return by_frame


def _picture_family(path):
    stem = re.sub(r"(?:(?<=\d)|[-_])[a-z]+(?=[])}]*$)", "", path.stem, flags=re.IGNORECASE)
    return path.parent, stem.casefold()


class _ProjectScan:
    """One export's evidence, persistent region IDs and per-file measurements."""

    def __init__(self, game, folder, encoding, originals, extend, file_names, source_language,
                 stop_event, report_status, on_issue):
        self.game, self.folder, self.originals = game, folder, originals
        self.encoding = encoding
        self.stop_event, self.report_status, self.on_issue = stop_event, report_status, on_issue
        self.file_names = file_names or {}
        self.japanese_source = is_japanese_source(source_language)
        if self.report_status is not None:
            self.report_status("正在查找待扫描的图片…")
        self.layout = {"assets": {}, "atlases": []}
        self.blocks = {}
        if extend and (self.folder / "layout.json").is_file():
            self.layout = json.loads((self.folder / "layout.json").read_text(encoding="utf-8"))
            self.blocks = json.loads((self.folder / "blocks.json").read_text(encoding="utf-8"))
        self.known = defaultdict(dict)
        for key, region in self.layout["assets"].items():
            region.pop("center_layout", None)  # Re-evaluate peer evidence after an additive scan.
            self.known[region["file"]][key] = region
        self.assets = {}
        self.previous = self.game / "StringScripts_Origin" / "PictureText"
        # Recompute full exports from the original, reusing IDs for unchanged fields.
        # Only additive scans keep previous regions in self.known.
        self.prior_ids = defaultdict(dict)
        previous_layout = self.previous / "layout.json"
        if not previous_layout.is_file():
            self.previous = self.game / "StringScripts" / "PictureText"
            previous_layout = self.previous / "layout.json"
        self.old_assets = {}
        if not extend and previous_layout.is_file():
            self.old_assets = json.loads(previous_layout.read_text(encoding="utf-8"))["assets"]
            for key, r in self.old_assets.items():
                self.prior_ids[r["file"]][(r["x"], r["y"], r["text"], r["scale"])] = key
        if any(not (self.originals / name).is_file() for name in (*self.known, *self.prior_ids)):
            raise FileNotFoundError("Works 中缺少已扫描图片的原图备份，不能用当前图片替代。")
        # EasyRPG resolves extensionless names in BMP, PNG, XYZ order.
        self.stable_names = {current: old for old, current in self.file_names.items()}
        self.files = {self.stable_names.get(name, name): path for name, path in graphic_files(self.game)}
        self.preferred = {}
        for filename, path in sorted(
            self.files.items(),
            key=lambda item: ((".bmp", ".png", ".xyz").index(item[1].suffix.lower()), item[0]),
        ):
            actual = self.file_names.get(filename, filename)
            self.preferred.setdefault(actual[: -len(path.suffix)].casefold(), path)
        self.threaded = _free_threaded() and len(self.files) >= 256 and native_scan.library() is not None
        # Group related stems before scanning; confirmation always requires a
        # full raster comparison. Defer misses so directory order cannot matter.
        self.siblings = Counter(_picture_family(path) for path in self.files.values())
        self.runtime_cell_shapes = set()
        self.preserving = bool(self.known)
        self.donors = defaultdict(list)
        self.pending = []

        self.peers = defaultdict(list)
        self.standalone = defaultdict(list)
        self.framed_sizes = set()
        self.dialogue_files = {}
        self.alignment_changed = False
        # Worker measurements belong only to the regions actually measured.
        # Check ownership once after filters, regrouping and peer recovery.
        self.measurements = {}
        self.total, self.completed, self.last_update = len(self.files), 0, 0.0
        self.progress_lock = Lock()

    def scan_fonts(self):
        window_tiles = []
        if self.threaded:
            # Independent sources use their own font faces and raster tables.
            with ThreadPoolExecutor(max_workers=5) as fonts:
                palette_job = fonts.submit(system_tables, self.game, self.encoding, window_tiles=window_tiles)
                source_job = fonts.submit(_source_fonts, self.game, self.encoding)
                font_jobs = []
                if Path(_font_file("msgothic.ttc")).is_file():
                    font_jobs.extend(fonts.submit(glyphs, index) for index in (0, 2, _MS_UI_GOTHIC))
                if Path(_font_file("msmincho.ttc")).is_file():
                    font_jobs.append(fonts.submit(glyphs, _MS_MINCHO))
                tables, engine_fonts = palette_job.result(), source_job.result()
                for font_job in font_jobs:
                    font_job.result()
        else:
            tables = system_tables(self.game, self.encoding, window_tiles=window_tiles)
            engine_fonts = _source_fonts(self.game, self.encoding)
        profiles = field_reader._profiles(engine_fonts)
        bearings = _first_bearings(profiles, self.game)
        bearings.item_db=(self.game / "RPG_RT.ldb",self.encoding)
        if self.threaded and bearings.strokes:
            _prepare_thread_fonts(bearings, profiles)
        elif len(self.files) >= 256 and native_scan.library() and bearings.strokes:
            native_scan.prepare_anchor_font(bearings)
        return tables, window_tiles, engine_fonts, bearings

    def load_references(self, inventory_scripts, map_references):
        from core.external.rpgrewriter import export_scope_args, run_rpgrewriter_command
        from core.tasks.supplement import TYPES

        if self.report_status is not None:
            self.report_status("正在读取地图中的图片引用…")
        self.usages = defaultdict(set)
        # Font and palette discovery only read the game; run them alongside the
        # external map index rather than extending the interval before the scan.
        with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(max_workers=1) as startup:
            fonts = startup.submit(self.scan_fonts)
            frame_index = Path(tmp) / "frames.json"
            args = ["-export", "-pictureframes", str(frame_index), "-readcode", self.encoding,
                    "-filereadcode", self.encoding, "-miscreadcode", self.encoding]
            full_scope = (["-inventoryscripts", str(inventory_scripts), *export_scope_args(dict.fromkeys(TYPES, True))]
                          if inventory_scripts is not None else [])
            map_index = Path(tmp) / "picture-maps.json"
            lmt = str(self.game / "RPG_RT.lmt")
            if map_references is not None and inventory_scripts is None:
                indexed_args = args + ["-picturemapindex", str(map_index)]
                status, stdout, error = run_rpgrewriter_command(lmt, indexed_args)
                if not status and frame_index.is_file() and map_index.is_file():
                    map_references.append(json.loads(map_index.read_text(encoding="utf-8-sig")))
                else:
                    status, stdout, error = run_rpgrewriter_command(lmt, args)
            else:
                status, stdout, error = run_rpgrewriter_command(lmt, args + full_scope)
            if full_scope and (status or not frame_index.is_file()):
                # An optional field export must not block the ordinary frame index.
                (inventory_scripts / "inventory.json").unlink(missing_ok=True)
                status, stdout, error = run_rpgrewriter_command(str(self.game / "RPG_RT.lmt"), args)
            if status or not frame_index.is_file():
                if self.on_issue is not None:
                    self.on_issue(None, "frame-index", exit_code=status)
                raise PictureFrameIndexError(status, stdout, error)
            for name, uses in json.loads(frame_index.read_text(encoding="utf-8-sig")).items():
                self.usages[name.casefold()].update((u["Item1"], u["Item2"], u["Item3"]) for u in uses)
            self.tables, self.window_tiles, self.engine_fonts, self.bearings = fonts.result()
        self.profiles = field_reader._profiles(self.engine_fonts)
        self.row_profiles = self.profiles if self.encoding == "932" else ()

    @cached_property
    def vertical_picture_banks(self):
        codec = "utf-8" if self.encoding == "65001" else f"cp{self.encoding}"
        return {raw.decode(codec, "replace").casefold(): shape
                for raw,shape in programmed_vertical_picture_banks(self.game).items()}

    def advance(self, future=None):
        if future is not None and (future.cancelled() or future.exception() is not None):
            return
        with self.progress_lock:
            if self.completed == self.total or (self.stop_event is not None and self.stop_event.is_set()):
                return
            self.completed += 1
            now = monotonic()
            if self.completed == self.total or now - self.last_update >= 0.5:
                self.last_update = now
                percent = (self.completed * 1000 // self.total) / 10
                self.report_status(f"正在扫描图片：{self.completed:,} / {self.total:,}（{percent:.1f}%）")

    def report_scan(self, jobs):
        for job in jobs:
            yield job
            if job[3] is None or self.preserving:
                self.advance()
        with self.progress_lock:
            if self.stop_event is not None and self.stop_event.is_set():
                return
            # All results have been consumed, but the last future callback may still be pending.
            if self.completed < self.total:
                self.completed = self.total
                self.report_status(f"正在扫描图片：{self.total:,} / {self.total:,}（100.0%）")
            self.report_status("正在复核图片版面…")

    def confirm_numbered_title(self, path, actual, size, scale, region, data):
        # Require matching raster titles on both neighboring series members.
        if scale != 1 or not 12 <= size[1] <= 32 or not region["text"].endswith(("O", "Ι")):
            return
        label = COLOR.sub("", region["text"])
        base = actual[:-len(path.suffix)]
        variants = []
        shared = None
        if label.endswith("Ι"):
            match = re.fullmatch(r"([一-鿿ぁ-ゖァ-ヺー]{2,24})Ι", label)
            seq = re.search(r"[0-9]{1,8}$", base)
            if not match or not seq:
                return
            width = len(seq[0])
            prefix = base[:seq.start()]
            for offset, suffix in enumerate(("Ⅱ", "Ⅲ"), 1):
                number = str(int(seq[0])+offset)
                if len(number) > width:
                    return
                variants.append((prefix+number.zfill(width), match[1]+suffix))
            character = "Ⅰ"
        else:
            match = re.fullmatch(r"([一-鿿ぁ-ゖァ-ヺー]{2,24})([0-9０-９]{1,3})O", label)
            quantity = False
            if match is None:
                match = re.fullmatch(r"([^×\\n]{2,28}×)([0-9０-９]{1,3})O", label)
                quantity = match is not None and has_japanese_letters(match[1])
                if not quantity:
                    return
            advances = region["advances"]
            if not match or len(advances) != 1 or advances[0][-1] != advances[0][-2]:
                return
            stem, digit = match.groups()
            wide = "０" <= digit[-1] <= "９"
            character = "０" if wide else "0"
            corrected = stem+digit+character
            indexed_quantity = quantity and not base.endswith(corrected)
            seq = re.search(r"[0-9]{1,8}$", base) if indexed_quantity else None
            if not seq and not base.endswith(corrected):
                return
            prefix=base[:seq.start()] if seq else base[:-len(corrected)]
            number=int(digit)*10
            if seq:
                # File order finds only candidates; their decoded counters
                # and exact same left-hand raster provide the evidence.
                if len(advances[0])!=len(label):
                    return
                edge=region["x"]+sum(advances[0][:len(stem)])
                box=(0,0,edge,size[1])
                shared=(box,load_image(data).convert("RGB").crop(box).tobytes())
            for step in (-1,1):
                n=number+step
                digits=str(n)
                if wide:
                    digits="".join(chr(ord(c)+0xFEE0) for c in digits)
                if seq:
                    m=str(int(seq[0])+step)
                    if len(m)>len(seq[0]):
                        return
                    member=prefix+m.zfill(len(seq[0]))
                else:
                    member=prefix+stem+digits
                variants.append((member,stem+digits))
        for member, expected in variants:
            name = member+path.suffix
            stable = self.stable_names.get(name, name)
            sibling = self.files.get(stable)
            if sibling is None:
                return
            backed_up = self.originals / stable
            try:
                peer = load_image((backed_up if backed_up.is_file() else sibling).read_bytes())
            except (UnidentifiedImageError, OSError, zlib.error):
                return
            if peer.size != size or (shared is not None and peer.convert("RGB").crop(shared[0]).tobytes()!=shared[1]):
                return
            other = recognize(peer, self.tables, self.engine_fonts, bearings=self.bearings, window_tiles=self.window_tiles)
            if not other or other[1] != scale or len(other[2]) != 1:
                return
            row = other[2][0]
            if row["y"] != region["y"] or row["height"] != region["height"] or COLOR.sub("", row["text"]) != expected:
                return
        region["text"] = region["text"][:-1]+character

    @cached_property
    def runtime_character_candidates(self):
        role_names = programmed_single_cell_banks(self.game / "RPG_RT.ldb")
        if not role_names:
            return {}
        codec = "utf-8" if str(self.encoding) == "65001" else f"cp{self.encoding}"
        references = set()
        for value in role_names:
            try:
                references.add(_program_picture_key(value, codec))
            except (LookupError, UnicodeError):
                continue
        return dict(_unique_program_picture_files(self.game, self.files, references))

    @cached_property
    def runtime_character_images(self):
        groups = defaultdict(dict)
        for name, source in self.runtime_character_candidates.items():
            try:
                img = load_image(source.read_bytes())
            except (OSError, ValueError, zlib.error):
                continue
            if _program_single_cell(img):
                pixels = np.asarray(img)
                paper = np.bincount(pixels.ravel()).argmax()
                groups[img.size, bytes(img.getpalette())][name] = _cell_shape(pixels != paper)
        images = set()
        for bank in groups.values():
            if len(bank) >= 48:
                images.update(bank)
                self.runtime_cell_shapes.update(bank.values())
        return images

    @cached_property
    def runtime_padded_characters(self):
        return programmed_single_cell_banks(self.game / "RPG_RT.ldb", padded=True)

    def is_padded_runtime_character(self, path, im, region):
        x,y,body_width,height=(region[k] for k in ("x","y","width","height"))
        if (x,y,height)!=(8,8,16) or not 4<=body_width<=16 or im.size!=(body_width+16,32):
            return False
        codec = "utf-8" if str(self.encoding) == "65001" else f"cp{self.encoding}"
        try:
            if path.stem.encode(codec) not in self.runtime_padded_characters:
                return False
        except (LookupError, UnicodeError):
            return False
        if im.mode != "P":
            return False
        a = np.asarray(im)
        bg = a[0,0]
        return all(np.all(strip==bg) for strip in (a[:8],a[24:],a[:,:8],a[:,-8:]))

    def record_regions(self, filename, data, regions, scale, cols=0, rows=0, *, fresh=(), source=None):
        if scale == 1 and not (cols or rows) and any(len(r.get("advances", ())) == 1 for r in regions):
            if source is None:
                source = load_image(data)
            regions = _verify_source_regions(
                source, self.tables, self.bearings, self.row_profiles, regions,
                new=not self.known.get(filename),
                japanese=self.japanese_source,
            )
            if not regions:
                return dict(fresh)
        ident = resource_id(filename)
        saved = self.originals / filename
        # Keep IDs and original body text for previously editable regions, even
        # if the current recognizer spells a visually identical glyph differently.
        entries = self.known[filename].copy()
        entries.update(fresh)
        if not saved.is_file():
            saved.parent.mkdir(exist_ok=True, parents=True)
            temporary = saved.with_name(saved.name + ".windy-copy")
            try:
                temporary.write_bytes(data)
                temporary.replace(saved)
            finally:
                temporary.unlink(missing_ok=True)
        index = 0
        reserved = set(self.prior_ids[filename].values())
        for region in regions:
            key = self.prior_ids[filename].get((region["x"], region["y"], region["text"], scale))
            if key is None:
                while f"{ident}_{index}" in entries or f"{ident}_{index}" in reserved:
                    index += 1
                key = f"{ident}_{index}"
            region.update(file=filename, scale=scale)
            self.assets[key] = entries[key] = region
            if region.get("cell_review"):
                old = self.old_assets.get(key, {})
                if old.get("cell_confirmed") and old.get("ink") == region["ink"] and saved.read_bytes() == data:
                    region.pop("cell_review")
                    region["cell_confirmed"] = True
        return entries

    def scan(self):
        if self.report_status is not None:
            self.report_status(f"正在扫描图片：0 / {self.total:,}（0.0%）")
            self.last_update = monotonic()
        with ExitStack() as workers:
            # Text-only releases have no old image regions to merge. Use the full
            # parallel first-scan path even when adding images to their old scripts.
            count = min(12, max(1, os.cpu_count() or 1), max(1, self.total // 48)) if self.threaded else _picture_scan_processes(self.total)
            main = getattr(sys.modules.get("__main__"), "__file__", None)
            spawnable = getattr(sys, "frozen", False) or (main and Path(main).is_file())
            if count > 1 and self.total >= 256 and (self.threaded or (spawnable and not current_process().daemon)):
                executor = ThreadPoolExecutor if self.threaded else ProcessPoolExecutor
                state = self.bearings if self.threaded else (dict(self.bearings), vars(self.bearings))
                pool = executor(count, initializer=_init_picture_worker,
                                initargs=(self.tables, self.engine_fonts, self.window_tiles, state))
                # ExitStack avoids waiting for jobs not yet started when cancelled.
                workers.callback(pool.shutdown, wait=True, cancel_futures=True)
                window = max(12 * count, min(self.total, 768)) if self.threaded else 12 * count
                scan = _initial_scan_jobs(
                    self.files, self.usages, self.preferred, pool, window,
                    self.advance if self.report_status is not None and not self.preserving else None,
                    known=self.known if self.preserving else None, originals=self.originals, file_names=self.file_names,
                )
            else:
                scan = ((name, path, False, None) for name, path in sorted(self.files.items()))
            if self.report_status is not None:
                scan = self.report_scan(scan)
            for filename, path, retry, future in chain(scan, self.pending):
                if self.stop_event is not None and self.stop_event.is_set():
                    return
                self.scan_file(filename, path, retry, future)

    def read_frames(self, filename, image, cols, rows, uses):
        regions = []
        fw, fh = image.width // cols, image.height // rows
        if not fw or not fh or image.width % cols or image.height % rows:
            if self.on_issue is not None:
                self.on_issue(filename, "grid-size", width=image.width, height=image.height,
                         columns=cols, rows=rows)
            return []
        frames = sorted({n for _, _, n in uses})
        if 0 in frames:
            frames = range(1, cols * rows + 1)
        numeric = decoration._numbered_sprite_frames(image, cols, rows) if self.japanese_source else 0
        hints = set()
        for frame in frames:
            if 1 <= frame <= numeric:
                continue
            if not 1 <= frame <= cols * rows:
                continue
            if self.stop_event is not None and self.stop_event.is_set():
                return []
            x = (frame - 1) % cols * fw
            y = (frame - 1) // cols * fh
            prior = [
                dict(r, x=r["x"] - x, y=r["y"] - y)
                for r in self.known[filename].values()
                if x <= r["x"] < x + fw and y <= r["y"] < y + fh
            ]
            result = recognize(
                image.crop((x, y, x + fw, y + fh)),
                self.tables,
                self.engine_fonts,
                bearings=self.bearings,
                existing=prior,
                sheet=True,
                column_hints=hints,
            )
            if result:
                for reg in result[2]:
                    reg["x"] += x
                    reg["y"] += y
                    reg.update(frame=frame, grid=[cols, rows], kind="fixed")
                    for box in (reg.get("limits"), reg.get("placement", {}).get("bounds")):
                        if box:
                            box[:] = [box[0] + x, box[1] + y, box[2] + x, box[3] + y]
                    regions.append(reg)
        return regions

    def scan_file(self, filename, path, retry, future):
        saved = self.originals / filename
        actual = self.file_names.get(filename, filename)
        stem = actual[: -len(path.suffix)]
        uses = self.usages[actual.casefold()].copy()
        if self.preferred[stem.casefold()] == path:
            uses.update(self.usages[stem.casefold()])
        grids = {(c, r) for c, r, _ in uses}
        if len(grids) > 1 or any(c < 0 or r < 0 for c, r in grids):
            if self.on_issue is not None:
                if not self.known[filename] and all(c >= 0 and r >= 0 for c,r in grids):
                    try:
                        probe = load_image((saved if saved.is_file() else path).read_bytes())
                    except (UnidentifiedImageError, OSError, zlib.error):
                        self.on_issue(filename, "decode")
                        return
                    if not _grid_conflict_has_text(probe, uses, self.tables, self.engine_fonts, self.bearings):
                        return
                self.on_issue(filename, "invalid-grid", grid_count=len(grids), grids=sorted(grids)[:4])
            return
        cols, rows = next(iter(grids), (0, 0))
        image = result = None
        scale = 1
        if future is not None:
            size, result, data = future.result()
            if size is None:
                if self.on_issue is not None:
                    self.on_issue(filename, "decode")
                return
            if self.preserving and data is not None:
                image = load_image(data)
        else:
            data = (saved if saved.is_file() else path).read_bytes()
            try:
                image = load_image(data)
            except (UnidentifiedImageError, OSError, zlib.error):
                if self.on_issue is not None:
                    self.on_issue(filename, "decode")
                return
            size = image.size
        if (not retry and not (cols or rows) and not self.known.get(filename)
                and 128 <= size[1] <= 1024 and size[1] % 16 == 0):
            banks = self.vertical_picture_banks
            bank = banks.get(actual.casefold())
            if bank is None and self.preferred[stem.casefold()] == path:
                bank = banks.get(stem.casefold())
            if bank is not None and bank[0] == size[1]:
                cols,rows = 1,size[1]//bank[1]
                if data is None:
                    data = (saved if saved.is_file() else path).read_bytes()
                if image is None:
                    image = load_image(data)
                uses = {(cols,rows,0)}
        if not retry:
            self.peers[size].append((filename, path))
            if self.japanese_source and not (cols or rows) and not self.known.get(filename):
                self.standalone[size].append((filename, path))
            if self.japanese_source and not (cols or rows) and size in ((320, 80), (320, 240)):
                self.dialogue_files[filename] = saved if saved.is_file() else path
        regions = []
        if cols and rows:
            regions = self.read_frames(filename, image, cols, rows, uses)
        elif retry:
            region = _variant_label(image, self.donors[_picture_family(path)], self.tables, self.engine_fonts, self.bearings)
            if region:
                regions = [region]
        else:
            if future is None:
                if self.preserving:
                    found = recognize(image, self.tables, profiles=self.profiles, bearings=self.bearings,
                                      existing=self.known[filename].values(), window_tiles=self.window_tiles)
                    result = found[1:] if found else None
                else:
                    result = _read_picture_layout(image, self.tables, self.profiles, self.bearings, self.window_tiles)
            if result is not None:
                scale, regions = result[:2]
                if not self.preserving:
                    measured, kind, palette = result[2:]
                    self.measurements[filename] = tuple(regions), measured, kind, (size, palette)
        self.finish_file(filename, path, actual, data, image, size, regions, scale, cols, rows, retry,
                         can_retry=result is None)

    def finish_file(self, filename, path, actual, data, image, size, regions, scale, cols, rows, retry, *, can_retry):
        # Tiny regions cannot hold a replacement at the scan scale.
        regions = [r for r in regions if r["height"] > 7]
        single = not (cols or rows or retry)
        new_picture = self.japanese_source and not (cols or rows) and not self.known.get(filename)
        if self.japanese_source and single and scale == 1 and regions:
            if image is None:
                image = load_image(data)
            regions = _refine_picture_layout(image, self.tables, self.bearings, regions)
        if single and len(regions) == 1:
            self.confirm_numbered_title(path, actual, size, scale, regions[0], data)

        # A non-translatable image cannot supply a backed-up donor.
        if self.japanese_source:
            before = len(regions)
            regions = [
                r for r in regions
                if r.get("paired_slot_closer") or r.get("witnessed_latin_lane")
                or has_japanese_letters("\n".join(_plain_lines(_styled_lines(r["text"]))))
            ]
            if new_picture and single and (not regions or scale == 1):
                if regions:
                    _recover_picture_fields(image, self.tables, self.bearings, regions, filtered=len(regions) != before)
                elif (48 <= size[0] <= 384 and 18 <= size[1] <= 64
                      or 120 <= size[0] <= 768 and 20 <= size[1] <= 96
                      or 56 <= size[0] <= 160 and 48 <= size[1] <= 144):
                    if data is None:
                        saved = self.originals / filename
                        data = (saved if saved.is_file() else path).read_bytes()
                    if image is None:
                        image = load_image(data)
                    regions = _recover_picture_label(image, self.tables, self.bearings)
                    scale = 1
        if new_picture and len(regions) == 1 and scale == 1:
            letter = COLOR.sub("", regions[0]["text"])
            # A single unrelated label must not trigger a second read of
            # every image referenced by the project's character banks.
            if len(letter) == 1 and _program_single_cell(image):
                # A unit cell belongs to a counter only when the project
                # actually references all ten matching digit files.
                stem = actual[:-len(path.suffix)].casefold()
                if letter in "十百千万億兆位" and stem.count(letter) == 1:
                    digits = (stem.replace(letter, d) for d in "0123456789")
                    if all(name in self.preferred and self.usages.get(name) for name in digits):
                        return
                if filename in self.runtime_character_candidates and filename in self.runtime_character_images:
                    return
            elif len(letter) == 1 and self.is_padded_runtime_character(path, image, regions[0]):
                return
        if single and 12 <= size[1] <= 16 and self.siblings[_picture_family(path)] > 1:
            found = list(self.known[filename].values()) + regions
            if len(found) == 1 and found[0].get("scale", 1) == 1:
                self.donors[_picture_family(path)].append((self.originals / filename, found[0]))
            elif not found and can_retry:
                self.pending.append((filename, path, True, None))
        if (not single or self.preserving) and (regions or self.known[filename]):
            # New and cached regions vote together on an additive project scan.
            for r in regions:
                r["scale"] = scale
            self.alignment_changed |= _align_cell_fields(
                image, [*self.known[filename].values(), *regions]
            )
        if new_picture and single and scale == 1 and image is not None:
            regions = _complete_picture_edges(image, self.tables, self.bearings, regions)
            if regions and size not in self.framed_sizes and templates._framed_pixels(image) is not None:
                self.framed_sizes.add(size)
        if regions:
            self.record_regions(filename, data, regions, scale, cols, rows, source=image)

    def recover_peers(self):
        if self.framed_sizes:
            existing = defaultdict(dict)
            for key, region in self.assets.items():
                existing[region["file"]][key] = region
            for size in sorted(self.framed_sizes):
                files = self.standalone[size]
                # Only compare small sets of stills; a bank of animation frames
                # must not trigger an all-pairs scan.
                if not 2 <= len(files) <= 32:
                    continue
                for name, data, rows in templates._framed_peer_rows(
                    files, self.originals, existing, self.bearings, self.stop_event
                ):
                    self.record_regions(name, data, rows, 1, fresh=existing[name])
        if len(self.dialogue_files) > 1:
            fresh = defaultdict(dict)
            for key, region in self.assets.items():
                if region["file"] in self.dialogue_files:
                    fresh[region["file"]][key] = region
            for name, data, top, regions in templates._dialogue_template_reads(
                self.dialogue_files, self.tables, self.bearings, self.stop_event, window_tiles=self.window_tiles,
            ):
                if self.known[name]:
                    continue
                previous = fresh[name]
                upgraded = templates._replace_dialogue_fragments(list(previous.values()), regions, top)
                if upgraded is None:
                    continue
                for key in previous:
                    self.assets.pop(key)
                fresh[name] = self.record_regions(name, data, upgraded, 1)
        menu_fragments = defaultdict(dict)
        for key, region in self.assets.items():
            name = region["file"]
            if (name.partition("/")[0].casefold() == "panorama" and not self.known[name]
                    and tuple(region.get("grid", (1, 1))) == (1, 1)
                    and region.get("scale", 1) == 1):
                menu_fragments[name][key] = region
        if any(sum(bool(r.get("uncertain")) for r in group.values()) >= 2
               for group in menu_fragments.values()):
            for name, data, upgraded in templates._menu_peer_ink_reads(self.files, menu_fragments, self.bearings, self.stop_event):
                for key in menu_fragments[name]:
                    self.assets.pop(key)
                self.record_regions(name, data, upgraded, 1)

    def recover_dialogue(self):
        # This fallback is for standalone native dialogue sprites, not windows
        # blended into a screenshot. Prefer established reads and templates.
        recognized = defaultdict(dict)
        for key, r in self.assets.items():
            if r["file"] in self.dialogue_files:
                recognized[r["file"]][key] = r
        for name, prior in recognized.items():
            if self.stop_event is not None and self.stop_event.is_set():
                return
            if self.known[name]:
                continue
            anchored = Counter(r["y"]//80 for r in prior.values()
                               if not r.get("uncertain") and r.get("kind") == "fixed"
                               and r["y"]%80 in (8, 24, 40, 56) and r["x"] in (8, 80))
            if not anchored or max(anchored.values()) < 2:
                continue
            try:
                data = self.dialogue_files[name].read_bytes()
                image = _indexed(load_image(data))
            except (UnidentifiedImageError, OSError, zlib.error):
                continue
            if image is not None:
                palette = _palette(image)
                found = menus._periodic_dialogue_rows(image, np.asarray(image), palette,
                            self.tables, self.row_profiles, self.bearings, list(prior.values()), final_anchors=True)
                found = [r for r in found if anchored[r["y"]//80] >= 2 and r.get("preserved_pixels")]
                if found:
                    self.record_regions(name, data, found, 1, fresh=prior)
        for name, _ in self.peers[320, 80]:
            if name not in self.dialogue_files or self.known.get(name) or name in recognized:
                continue
            if self.stop_event is not None and self.stop_event.is_set():
                return
            try:
                data = self.dialogue_files[name].read_bytes()
                image = _indexed(load_image(data))
            except (UnidentifiedImageError, OSError, zlib.error):
                continue
            if image is not None:
                palette = _palette(image)
                found = menus._periodic_dialogue_rows(image, np.asarray(image), palette,
                                                self.tables, self.row_profiles, self.bearings, [], block_fill=True)
                if found:
                    self.record_regions(name, data, found, 1)

    def recover_captions(self):
        if 8 <= len(self.peers[320, 80]) <= 256:
            cards = dict(self.peers[320, 80])
            card_regions = defaultdict(dict)
            for key, row in chain(self.layout["assets"].items(), self.assets.items()):
                if row["file"] in cards:
                    card_regions[row["file"]][key] = row
            if any(0 < len(group) and all(r.get("uncertain") and r["width"] <= 20 for r in group.values())
                   for group in card_regions.values()):
                for name, data, new_row in templates._peer_witnessed_caption_cards(cards, card_regions, self.bearings, self.stop_event):
                    if self.known.get(name):
                        continue
                    for key in card_regions.get(name, ()):
                        self.assets.pop(key, None)
                    self.record_regions(name, data, [new_row], 1)
        if len(self.peers[320, 240]) > 1 and (self.assets or self.known):
            viewport = {name: path for name, path in self.peers[320, 240]}
            by_file = defaultdict(dict)
            for key, row in chain(self.layout["assets"].items(), self.assets.items()):
                if row["file"] in viewport:
                    by_file[row["file"]][key] = row
            for name, data, found in templates._dialogue_layer_reads(
                viewport, by_file, self.originals, self.tables, self.bearings, self.stop_event
            ):
                by_file[name] = self.record_regions(name, data, found, 1, fresh=by_file[name])
            for name, seen in by_file.items():
                if self.stop_event is not None and self.stop_event.is_set():
                    return
                if (len(seen) < 2 or self.known.get(name)
                        or any(r.get("scale", 1) != 1 or r.get("grid") for r in seen.values())):
                    continue
                path = self.originals / name
                try:
                    data = path.read_bytes()
                    original = load_image(data)
                except (UnidentifiedImageError, OSError, zlib.error):
                    continue
                if original.mode == "P" and original.info.get("transparency") is None:
                    palette = _palette(original)
                    found = captions._complete_spaced_solid_caption(
                        np.asarray(original), palette, self.bearings, list(seen.values()))
                    if found:
                        seen = self.record_regions(name, data, found, 1, fresh=seen)
                    repaired = list(captions._complete_spaced_caption_lead(
                        np.asarray(original), palette, self.bearings, list(seen.values())))
                    if repaired:
                        replaced = {id(old) for old, _ in repaired}
                        fresh = {}
                        for key, row in seen.items():
                            if id(row) in replaced:
                                self.assets.pop(key, None)
                            else:
                                fresh[key] = row
                        seen = self.record_regions(name, data, [r for _, r in repaired], 1, fresh=fresh)
                    before = list(seen.values())
                    reconciled = captions._reconcile_centered_caption_gap(np.asarray(original), palette, self.bearings, before)
                    if reconciled is before:
                        reconciled = captions._complete_centered_flat_fragment(np.asarray(original), palette, self.bearings, before)
                    if reconciled is not before:
                        kept = {id(r) for r in reconciled}
                        previous = {id(r) for r in before}
                        fresh = {}
                        for key, row in seen.items():
                            if id(row) in kept:
                                fresh[key] = row
                            else:
                                self.assets.pop(key, None)
                        self.record_regions(name, data,
                                       [r for r in reconciled if id(r) not in previous], 1, fresh=fresh)
                    elif templates._unproved_layered_dialogue_fragments(np.asarray(original), palette, self.bearings, before):
                        for key in seen:
                            self.assets.pop(key, None)

    def write(self):
        measured_spaces, measured_types, headers = set(), {}, {}
        if self.assets:
            # Produce script references only from the final layout. Peer reads can
            # replace an entire provisional file, including its last visible row.
            final = defaultdict(dict)
            for key, region in self.assets.items():
                final[region["file"]][key] = region
            for filename, added in final.items():
                if self.japanese_source and not self.known.get(filename):
                    source = self.originals / filename
                    rejected = set(_keyboard_cells(added, source, self.runtime_cell_shapes))
                    rejected.update(decoration._unclaimed_cast_fragments(added, source))
                    for key in rejected:
                        del self.assets[key], added[key]
                    if not added:
                        continue
                if filename in self.measurements:
                    scanned, measured, kind, header = self.measurements[filename]
                    if len(scanned) == len(added) and all(old is new for old, new in zip(scanned, added.values())):
                        if measured:
                            measured_spaces.add(filename)
                        measured_types[filename] = kind
                        headers[filename] = header
                entries = self.known[filename] | added if self.known[filename] else added
                path = self.files[filename]
                actual = self.file_names.get(filename, filename)
                stem = actual[:-len(path.suffix)]
                parts_by_frame = _picture_script_blocks(entries)
                for suffix, parts in parts_by_frame.items():
                    self.blocks[actual + suffix] = "\n".join(parts)
                    if self.preferred[stem.casefold()] == path:
                        self.blocks[stem + suffix] = self.blocks[actual + suffix]
            templates._confirm_template_pixels(self.assets, self.originals, self.peers)
            classify_pictures(self.assets, self.originals)
            # Only store atlases actually selected by recognized pictures.
            used = sorted({v["atlas"] for v in self.assets.values() if v["atlas"] is not None})
            indices = {}
            for index in used:
                encoded = self.tables[index].tobytes().hex()
                if encoded not in self.layout["atlases"]:
                    self.layout["atlases"].append(encoded)
                indices[index] = self.layout["atlases"].index(encoded)
            for region in self.assets.values():
                if region["atlas"] is not None:
                    region["atlas"] = indices[region["atlas"]]
            self.layout["assets"].update(self.assets)
            self.layout["picture_types"] = classify_picture_types(
                self.layout["assets"], self.originals, measured_types
            )
        if self.assets or self.alignment_changed:
            self.folder.mkdir(parents=True, exist_ok=True)
            _verify_text_spaces(self.layout["assets"], self.originals, measured_spaces)
            _infer_center_layouts(self.layout["assets"], self.originals, headers)
            if self.old_assets:
                saved = {}
                sizes = {}
                for key, setting in load_placements(self.previous).items():
                    if key not in self.assets or key not in self.old_assets:
                        continue
                    before, after = self.old_assets[key], self.assets[key]
                    filename = after["file"]
                    if filename not in sizes:
                        sizes[filename] = _strip_header(self.originals / filename)[0]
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
                    (self.folder / "placements.json").write_text(json.dumps(saved), encoding="utf-8")
            (self.folder / "layout.json").write_text(
                json.dumps(self.layout, ensure_ascii=False), encoding="utf-8"
            )
            (self.folder / "blocks.json").write_text(
                json.dumps(self.blocks, ensure_ascii=False), encoding="utf-8"
            )


def prepare(
    game, folder, encoding="932", *, originals, extend=False, stop_event=None,
    inventory_scripts=None, report_status=None, on_issue=None, file_names=None, source_language="日语",
    map_references=None,
):
    scan = _ProjectScan(game, folder, encoding, originals, extend, file_names, source_language,
                        stop_event, report_status, on_issue)
    if not scan.files:
        return
    scan.load_references(inventory_scripts, map_references)
    scan.scan()
    if stop_event is not None and stop_event.is_set():
        return
    if scan.japanese_source:
        for recover in (scan.recover_peers, scan.recover_dialogue, scan.recover_captions):
            recover()
            if stop_event is not None and stop_event.is_set():
                return
    scan.write()


def picture_storage(game, works_dir):
    from hashlib import blake2s

    from core.utils.file_system import get_executable_dir
    from core.utils.output_mode import project_key, project_settings_path

    if works_dir is None:
        works_dir = Path(get_executable_dir()) / "Works"
    project = blake2s(project_key(game).encode("utf-8"), digest_size=8).hexdigest()
    return project_settings_path(game, works_dir).parent / "PictureText" / project


def picture_fingerprint(data):
    from hashlib import blake2b
    return blake2b(data, digest_size=32).hexdigest()


def load_rendered_pictures(storage):
    path = storage / "rendered.json"
    return json.loads(path.read_text(encoding="utf-8")) if path.is_file() else {}


def load_picture_filenames(storage):
    path = storage / "filenames.json"
    if not path.is_file():
        return {}
    names = json.loads(path.read_text(encoding="utf-8"))
    for old, current in names.items():
        _validate_resource_name(old)
        _validate_resource_name(current)
    return names


def check_picture_base(game, filename, original, rendered, file_names=None):
    current = graphic_path(game, (file_names or {}).get(filename, filename)).read_bytes()
    if current != original and rendered.get(filename) != picture_fingerprint(current):
        raise ValueError(f"{filename}：图片与 Works 原图或最近一次导入不一致")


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
    storage,
    rendered,
    file_names=None,
):
    folder = scripts / "PictureText"
    originals = storage / "original"
    old_pictures = rendered.keys()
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
            raise ValueError(f"{filename}: conflicting translations for shared PictureText")
        grouped[filename].append((region, next(iter(changed), region["text"])))
    for filename in sorted(old_pictures - grouped.keys()):
        _validate_resource_name(filename)
        grouped[filename] = []
    chars = set().union(*(render_characters(regions) for regions in grouped.values()))
    glyphs_out = (
        query_picture_glyphs(target_encoding, chars, scripts.parent, font_language=font_language)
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
        original = originals / filename
        if not original.is_file():
            if on_issue is not None:
                on_issue(filename, "redraw-no-original" if changed else "restore-no-original")
                if changed:
                    raise ReportedPictureError(f"{filename}：缺少原图备份")
            if not changed:
                continue
        data = original.read_bytes()
        try:
            check_picture_base(scripts.parent, filename, data, rendered, file_names)
        except (FileNotFoundError, ValueError) as error:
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
                pixels = render_asset(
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
            changed = pixels != data
            data = pixels
        destination = graphic_path(stage, (file_names or {}).get(filename, filename))
        destination.parent.mkdir(exist_ok=True, parents=True)
        destination.write_bytes(data)
        outputs.append((filename, changed))
    return outputs
