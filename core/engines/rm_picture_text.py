"""Project scan, stable PictureText identifiers and image import."""

import json
import os
import sys
import tempfile
import zlib
from collections import defaultdict
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
from contextlib import ExitStack
from copy import deepcopy
from functools import cached_property, lru_cache
from multiprocessing import current_process
from pathlib import Path
from threading import Lock, local
from time import monotonic

import numpy as np
from PIL import UnidentifiedImageError

from core.engines import picture_scan_native as native_scan
from core.engines import rm_small_text
from core.engines.picture import decoration
from core.engines.picture.bitmap import (
    COLOR, FORMATS, GRAPHIC_FOLDERS, _free_threaded, _styled_lines, load_image, system_tables,
)
from core.engines.picture.layout import (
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
from core.engines.picture.background import ExposedBand
from core.engines.picture.recognition import PendingField, recognize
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
from core.utils.text_processing import is_japanese_source

__all__ = (
    "COLOR", "FORMATS", "GRAPHIC_FOLDERS", "PictureFrameIndexError", "PictureLayoutError",
    "PictureWidthError", "TranslationBounds", "check_picture_base", "checked_placement",
    "classify_picture_types", "classify_pictures", "default_placement",
    "get_modules_path", "glyph_key", "graphic_files", "graphic_path", "is_fitted_strip",
    "load_image", "load_layout", "load_picture_filenames", "load_placements", "load_rendered_pictures",
    "manual_placement_limits", "native_scan", "picture_fingerprint", "picture_pixel_origin",
    "picture_storage", "picture_type_index", "placement_limits", "prepare", "query_picture_glyphs",
    "recognize", "render_asset", "render_characters", "stage_pictures", "_styled_lines", "system_tables",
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


_picture_worker = local()


def _picture_scan_processes(total):
    count = min(8, max(1, (os.cpu_count() or 1) - 1), max(1, total // 128))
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


def _init_picture_worker(tables):
    _picture_worker.tables = tables
    _picture_worker.cached = lru_cache(maxsize=32)(_recognize_file)


def _unframed(image, tables):
    pending = []
    found = recognize(image, tables, pending=pending)
    return found[1:] if found else next(iter(pending), None)


def _recognize_file(data):
    try:
        image = load_image(data)
    except (UnidentifiedImageError, OSError, zlib.error):
        return None, None
    return image.size, _unframed(image, _picture_worker.tables)


def _scan_picture_path(path):
    data = path.read_bytes()
    if len(data) <= 256 * 1024:
        size, result = _picture_worker.cached(data)
        if result and _free_threaded():
            result = deepcopy(result)
    else:
        size, result = _recognize_file(data)
    return size, result, data if result else None


def _initial_scan_jobs(files, usages, preferred, pool, limit, on_done=None,
                       *, originals, file_names):
    # Commit in serial order, but start larger jobs first within a bounded
    # window so a single large image does not delay the whole worker queue.
    ordered = sorted(files.items())
    for start in range(0, len(ordered), limit):
        batch = ordered[start:start+limit]
        pending = []
        for index, (name, path) in enumerate(batch):
            actual = file_names.get(name, name)
            stem = actual[:-len(path.suffix)].casefold()
            uses = usages[actual.casefold()]
            if preferred[stem] == path:
                uses = uses | usages[stem]
            if all(not cols and not rows for cols, rows, _ in uses):
                saved = originals / name
                scan_path = saved if saved.is_file() else path
                pending.append((scan_path.stat().st_size, index, scan_path))
        futures = {}
        for _, index, scan_path in sorted(pending, key=lambda job: -job[0]):
            future = pool.submit(_scan_picture_path, scan_path)
            if on_done is not None:
                future.add_done_callback(on_done)
            futures[index] = future
        for index, (name, path) in enumerate(batch):
            yield name, path, futures.pop(index, None)


def _grid_conflict_has_text(image, uses, tables):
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
        found = recognize(image.crop((x,y,r,b)),tables,sheet=sheet)
        if found and any(row["height"] > 7 for row in found[2]):
            return True
    return False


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
        self.threaded = _free_threaded()
        self.runtime_cell_shapes = set()
        self.pending = defaultdict(list)
        self.total, self.completed, self.last_update = len(self.files), 0, 0.0
        self.progress_lock = Lock()

    def load_references(self, inventory_scripts, map_references):
        from core.external.rpgrewriter import export_scope_args, run_rpgrewriter_command
        from core.tasks.supplement import TYPES

        if self.report_status is not None:
            self.report_status("正在读取地图中的图片引用…")
        self.usages = defaultdict(set)
        # Font and palette discovery only read the game; run them alongside the
        # external map index rather than extending the interval before the scan.
        with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(max_workers=1) as startup:
            tables = startup.submit(system_tables, self.game, self.encoding)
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
            self.tables = tables.result()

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
            if job[2] is None:
                self.advance()
        with self.progress_lock:
            if self.stop_event is not None and self.stop_event.is_set():
                return
            # All results have been consumed, but the last future callback may still be pending.
            if self.completed < self.total:
                self.completed = self.total
                self.report_status(f"正在扫描图片：{self.total:,} / {self.total:,}（100.0%）")
            self.report_status("正在复核图片版面…")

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
        if not (4 <= body_width <= 16 and im.size == (body_width+16, 32) and x == 8 and 8 <= y <= 12):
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

    def record_regions(self, filename, data, regions, scale):
        ident = resource_id(filename)
        saved = self.originals / filename
        entries = self.known[filename].copy()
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
                if self.threaded:
                    rm_small_text.font_index()
                pool = executor(count, initializer=_init_picture_worker,
                                initargs=(self.tables,))
                # ExitStack avoids waiting for jobs not yet started when cancelled.
                workers.callback(pool.shutdown, wait=True, cancel_futures=True)
                window = max(12 * count, min(self.total, 768)) if self.threaded else 12 * count
                scan = _initial_scan_jobs(
                    self.files, self.usages, self.preferred, pool, window,
                    self.advance if self.report_status is not None else None,
                    originals=self.originals, file_names=self.file_names,
                )
            else:
                scan = ((name, path, None) for name, path in sorted(self.files.items()))
            if self.report_status is not None:
                scan = self.report_scan(scan)
            for filename, path, future in scan:
                if self.stop_event is not None and self.stop_event.is_set():
                    return
                self.scan_file(filename, path, future)
        # Resolve only the missing backgrounds. Never rescan glyphs or use a
        # reconstructed field as evidence for another asset.
        for records in self.pending.values():
            if len(records) < 2:
                continue
            if self.stop_event is not None and self.stop_event.is_set():
                return
            paper = ExposedBand.combine([field.band for _, _, field in records])
            if paper is not None:
                for name, data, field in records:
                    row = field.finish(load_image(data), paper, self.tables)
                    if row:
                        self.record_regions(name, data, [row], 1)
        self.pending.clear()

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
                existing=prior,
                sheet=True,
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

    def scan_file(self, filename, path, future):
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
                    if not _grid_conflict_has_text(probe, uses, self.tables):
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
        else:
            data = (saved if saved.is_file() else path).read_bytes()
            try:
                image = load_image(data)
            except (UnidentifiedImageError, OSError, zlib.error):
                if self.on_issue is not None:
                    self.on_issue(filename, "decode")
                return
            size = image.size
        if (not (cols or rows) and not self.known.get(filename)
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
        prior = self.known.get(filename, {})
        if cols and rows:
            regions = self.read_frames(filename, image, cols, rows, uses)
        else:
            if future is None:
                result = _unframed(image, self.tables)
            if isinstance(result, PendingField):
                if not prior:
                    self.pending[result.band.key].append((filename, data, result))
                return
            if not result:
                return
            scale, regions = result
            if prior:
                regions = [r for r in regions if not any(
                    old["scale"] != scale or (
                        old["x"] < r["x"] + r["width"] and r["x"] < old["x"] + old["width"]
                        and old["y"] < r["y"] + r["height"] and r["y"] < old["y"] + old["height"]
                    ) for old in prior.values()
                )]
        if not regions:
            return
        if self.japanese_source and not (prior or cols or rows) and scale == 1 and len(regions) == 1:
            if image is None:
                image = load_image(data)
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
        self.record_regions(filename, data, regions, scale)

    def write(self):
        if not self.assets:
            return
        final = defaultdict(dict)
        for key, region in self.assets.items():
            final[region["file"]][key] = region
        for filename, added in final.items():
            if self.japanese_source and not self.known.get(filename):
                for key in _keyboard_cells(added, self.originals / filename, self.runtime_cell_shapes):
                    del self.assets[key], added[key]
                if not added:
                    continue
            entries = self.known[filename] | added if self.known[filename] else added
            path = self.files[filename]
            actual = self.file_names.get(filename, filename)
            stem = actual[:-len(path.suffix)]
            parts_by_frame = _picture_script_blocks(entries)
            for suffix, parts in parts_by_frame.items():
                self.blocks[actual + suffix] = "\n".join(parts)
                if self.preferred[stem.casefold()] == path:
                    self.blocks[stem + suffix] = self.blocks[actual + suffix]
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
            self.layout["assets"], self.originals
        )
        self.folder.mkdir(parents=True, exist_ok=True)
        _verify_text_spaces(self.layout["assets"], self.originals)
        _infer_center_layouts(self.layout["assets"], self.originals)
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
