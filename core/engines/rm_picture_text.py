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
from core.engines.picture.catalog import Library, field_identity, identity, read_records
from core.engines.picture.bitmap import (
    COLOR, FORMATS, GRAPHIC_FOLDERS, _free_threaded, _styled_lines, load_image, system_tables,
)
from core.engines.picture.layout import (
    _infer_center_layouts,
    _single_picture_type,
    _strip_header,
    _validate_resource_name,
    _verify_file_spaces,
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
    if len(shapes) < 48 or sum(len(r["advances"]) for r in entries.values()) < 48:
        return ()
    image = load_image(source.read_bytes())
    if image.mode != "P":
        return ()
    pixels = np.asarray(image)
    paper = np.bincount(pixels.ravel()).argmax()
    matched = []
    distinct = set()
    for key, row in entries.items():
        words = COLOR.sub("", row["text"]).split()
        if row["scale"] != 1 or row.get("grid") or not words or any(len(word) != 1 for word in words):
            continue
        x, y, w, h = (row[k] for k in ("x", "y", "width", "height"))
        ink = pixels[y:y+h, x:x+w] != paper
        if row.get("vertical"):
            pitch = row.get("row_pitch", 16)
            cells = [ink[i:i+pitch] for i in range(0, h, pitch)]
        else:
            cols = np.flatnonzero(ink.any(0))
            cells = [ink[:, part] for part in np.split(cols, np.flatnonzero(np.diff(cols) > 6) + 1)]
        if len(cells) == len(words) and (glyphs := {_cell_shape(cell) for cell in cells}) <= shapes:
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


def _unframed(image, tables, review):
    pending = []
    found = recognize(image, tables, pending=pending, review=review)
    return found[1:] if found else next(iter(pending), None)


def _recognize_file(data):
    try:
        image = load_image(data)
    except (UnidentifiedImageError, OSError, zlib.error):
        return None, None, []
    review = []
    return image.size, _unframed(image, _picture_worker.tables, review), review


def _scan_picture_path(path):
    try:
        data = path.read_bytes()
    except OSError:
        return None, None, None, None, []
    if len(data) <= 256 * 1024:
        size, result, review = _picture_worker.cached(data)
        if result and _free_threaded():
            result = deepcopy(result)
    else:
        size, result, review = _recognize_file(data)
    return size, result, data if result else None, picture_fingerprint(data), review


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
                try:
                    size = scan_path.stat().st_size
                except OSError:
                    size = 0
                pending.append((size, index, scan_path))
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
                 stop_event, report_status, on_issue, *, preview=False):
        self.game, self.folder, self.originals = game, folder, originals
        self.preview = preview
        self.decisions = read_records(originals.parent / "decisions.json")
        self.encoding = encoding
        self.stop_event, self.report_status, self.on_issue = stop_event, report_status, on_issue
        self.file_names = file_names or {}
        self.japanese_source = is_japanese_source(source_language)
        if self.report_status is not None:
            self.report_status("正在查找待扫描的图片…")
        self.layout = {"assets": {}, "atlases": []}
        self.inventory = {}
        self.measured = {}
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
        self.old_atlases = []
        if not extend and previous_layout.is_file():
            previous = json.loads(previous_layout.read_text(encoding="utf-8"))
            self.old_assets = previous["assets"]
            self.old_atlases = previous["atlases"]
            for key, r in self.old_assets.items():
                self.prior_ids[r["file"]][field_identity(r)] = key
        if not preview and any(not (self.originals / name).is_file() for name in (*self.known, *self.prior_ids)):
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
        if not self.preview and not saved.is_file():
            saved.parent.mkdir(exist_ok=True, parents=True)
            temporary = saved.with_name(saved.name + ".windy-copy")
            try:
                temporary.write_bytes(data)
                temporary.replace(saved)
            finally:
                temporary.unlink(missing_ok=True)
        index = self.decisions.get(filename, {}).get("next", 0)
        reserved = set(self.prior_ids[filename].values())
        for region in regions:
            region.update(file=filename, scale=scale)
            key = self.prior_ids[filename].get(field_identity(region))
            if key is None:
                while f"{ident}_{index}" in entries or f"{ident}_{index}" in reserved:
                    index += 1
                key = f"{ident}_{index}"
            self.assets[key] = entries[key] = region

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
                        self.inventory[name].pop("candidates", None)
                        self.record_regions(name, data, [row], 1)
        self.pending.clear()

    def read_frames(self, filename, image, cols, rows, uses):
        info = self.inventory[filename]
        info["grid"] = [cols, rows]
        regions = []
        fw, fh = image.width // cols, image.height // rows
        if not fw or not fh or image.width % cols or image.height % rows:
            info["issue"] = "grid-size"
            if self.on_issue is not None:
                self.on_issue(filename, "grid-size", width=image.width, height=image.height,
                         columns=cols, rows=rows)
            return []
        frames = sorted({n for _, _, n in uses})
        if 0 in frames:
            frames = range(1, cols * rows + 1)
        else:
            info["frames"] = frames
        numeric = decoration._numbered_sprite_frames(image, cols, rows) if self.japanese_source else 0
        if numeric:
            info["numbers"] = numeric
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
            review = []
            result = recognize(
                image.crop((x, y, x + fw, y + fh)),
                self.tables,
                existing=prior,
                sheet=True,
                review=review,
            )
            for item in review:
                l, t, r, b = item["box"]
                item.update(frame=frame, box=[l+x, t+y, r+x, b+y])
                info.setdefault("candidates", []).append(item)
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

    def valid_grid(self, filename, uses, saved, path):
        info = self.inventory[filename]
        grids = {(c, r) for c, r, _ in uses}
        if len(grids) > 1 or any(c < 0 or r < 0 for c, r in grids):
            info["issue"] = "invalid-grid"
            if self.on_issue is not None:
                if not self.known.get(filename) and all(c >= 0 and r >= 0 for c,r in grids):
                    try:
                        probe = load_image((saved if saved.is_file() else path).read_bytes())
                    except (UnidentifiedImageError, OSError, zlib.error):
                        info["issue"] = "decode"
                        self.on_issue(filename, "decode")
                        return False
                    if not _grid_conflict_has_text(probe, uses, self.tables):
                        return False
                self.on_issue(filename, "invalid-grid", grid_count=len(grids), grids=sorted(grids)[:4])
            return False
        return True

    def is_program_cell(self, path, stem, image, region):
        letter = COLOR.sub("", region["text"])
        if len(letter) != 1:
            return False
        if not _program_single_cell(image):
            return self.is_padded_runtime_character(path, image, region)
        # A unit belongs to a counter only if all ten digit files are referenced.
        if letter in "十百千万億兆位" and stem.count(letter) == 1:
            digits = (stem.replace(letter, d) for d in "0123456789")
            return all(name in self.preferred and self.usages.get(name) for name in digits)
        return False

    def scan_file(self, filename, path, future):
        saved = self.originals / filename
        actual = self.file_names.get(filename, filename)
        stem = actual[: -len(path.suffix)]
        uses = self.usages[actual.casefold()].copy()
        if self.preferred[stem.casefold()] == path:
            uses.update(self.usages[stem.casefold()])
        info = self.inventory[filename] = {"used": bool(uses)}
        if not self.valid_grid(filename, uses, saved, path):
            return
        cols, rows = next(((c, r) for c, r, _ in uses), (0, 0))
        image = result = None
        scale = 1
        review = []
        if future is not None:
            size, result, data, digest, review = future.result()
        else:
            try:
                data = (saved if saved.is_file() else path).read_bytes()
                image = load_image(data)
            except (UnidentifiedImageError, OSError, zlib.error):
                image = None
            size = image.size if image else None
            digest = picture_fingerprint(data) if size else None
        if size is None:
            info["issue"] = "decode"
            if self.on_issue is not None:
                self.on_issue(filename, "decode")
            return
        info["source"] = digest
        info["size"] = size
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
            if (self.japanese_source and not prior and max(size) <= 16
                    and filename in self.runtime_character_candidates and filename in self.runtime_character_images):
                info["issue"] = "runtime"
                return
            if future is None:
                result = _unframed(image, self.tables, review)
            if review:
                info["candidates"] = review
            if isinstance(result, PendingField):
                if not prior:
                    self.pending[result.band.key].append((filename, data, result))
                return
            if not result:
                if (self.japanese_source and max(size) <= 13 and not prior
                        and len(review) == 1 and len(review[0]["text"]) == 1):
                    info["issue"] = "single-cell"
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
            if self.is_program_cell(path, stem.casefold(), image, regions[0]):
                info["issue"] = "runtime"
                return
        self.record_regions(filename, data, regions, scale)
        # Reuse the raster while we have it. Additive scans and edits need
        # measurements after merging with their older siblings instead.
        if not prior and filename not in self.decisions and not self.preview:
            if image is None:
                image = load_image(data)
            _verify_file_spaces(regions, lambda: image)
            self.measured[filename] = (_single_picture_type(image, regions[0], scale)
                                       if len(regions) == 1 and not cols else "complex")

    def filter_cells(self, filename, entries):
        if not self.japanese_source or self.known.get(filename) or sum(len(r["advances"]) for r in entries.values()) < 48:
            return
        if not self.runtime_character_images:
            return
        source = self.originals / filename
        removed = _keyboard_cells(entries, source if source.is_file() else self.files[filename], self.runtime_cell_shapes)
        if not removed:
            return
        for key in removed:
            entries.pop(key)
            self.assets.pop(key, None)
        self.measured.pop(filename, None)
        info = self.inventory[filename]
        info.pop("candidates", None)
        if entries:
            info["controls"] = [r["limits"] for r in entries.values()]
        else:
            info["issue"] = "runtime"

    def apply_decisions(self):
        # Keep confirmed grouping on the exact original and frame assignment only.
        selected = {name: decision for name, decision in self.decisions.items()
                    if decision.get("edited") and (info := self.inventory.get(name))
                    and not (info.get("issue") or self.known.get(name)) and identity(info) == decision["base"]}
        if not selected:
            return
        self.assets = {key: r for key, r in self.assets.items() if r["file"] not in selected}
        atlas_index = {table.tobytes().hex(): i for i, table in enumerate(self.tables)}
        for name, decision in selected.items():
            info = self.inventory[name]
            for key in self.prior_ids[name].values():
                row = self.old_assets[key].copy()
                if row["atlas"] is not None:
                    encoded = self.old_atlases[row["atlas"]]
                    row["atlas"] = atlas_index.get(encoded)
                    if row["atlas"] is None:
                        raise ValueError(f"{name}：原图使用的系统配色已变化")
                self.assets[key] = row
            if decision.get("remaining"):
                info["candidates"] = decision["remaining"]
            else:
                info.pop("candidates", None)

    def write(self):
        self.apply_decisions()
        if not self.assets:
            return
        final = defaultdict(dict)
        for key, region in self.assets.items():
            final[region["file"]][key] = region
        for filename, added in final.items():
            if not self.decisions.get(filename, {}).get("edited"):
                self.filter_cells(filename, added)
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
            self.layout["assets"], self.originals, self.measured
        )
        self.folder.mkdir(parents=True, exist_ok=True)
        _verify_text_spaces(self.layout["assets"], self.originals, self.measured)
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
    map_references=None, inventory_path=None,
):
    scan = _ProjectScan(game, folder, encoding, originals, extend, file_names, source_language,
                        stop_event, report_status, on_issue)
    if scan.files:
        scan.load_references(inventory_scripts, map_references)
        scan.scan()
        if stop_event is not None and stop_event.is_set():
            return
        scan.write()
    if inventory_path is not None:
        inventory_path.write_text(json.dumps(scan.inventory, ensure_ascii=False), encoding="utf-8")
    return scan.inventory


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
    return current


def _draw_file(data, regions, atlases, glyphs, fit, placements, protected):
    for region, text in regions:
        missing = render_characters([(region, text)]) - glyphs.keys()
        if missing:
            absent = "".join(sorted({key[-1] for key in missing}))
            raise PictureLayoutError(region, 1, 0, f"目标字体缺少字符：{absent}", reason="missing-glyph",
                                     geometry={"missing_count": len(absent)})
    pixels = render_asset(data, regions, atlases, glyphs, fit_width=fit, placements=placements)
    if protected:
        check_protected(load_image(data), load_image(pixels), protected, regions[0][0])
    return pixels


def check_protected(original, result, boxes, region):
    for box in boxes:
        if original.size != result.size or (original.crop(box).convert("RGBA").tobytes()
                                           != result.crop(box).convert("RGBA").tobytes()):
            raise PictureLayoutError(region, 1, 0, "排版触及保护区")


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
    library=None,
    outcomes=None,
    stop=None,
):
    """A dry run (stage=None) and actual import resolve and paint the very same files."""
    folder = scripts / "PictureText"
    if not import_pictures:
        translations = {}
    from core.engines.picture_blocks import editor_settings

    library = library or Library(storage)
    strict = outcomes is None
    if strict:
        outcomes = {}
    assets, atlases = load_layout(folder) if import_pictures and (folder / "layout.json").is_file() else ({}, [])
    fitted = set(editor_settings(folder).get("fit_width", ())) if translations else set()
    placements = load_placements(folder) if translations else {}
    grouped = defaultdict(list)
    for key, values in translations.items():
        region = assets[key]
        filename = region["file"]
        changed = {value for value in values if value != region["text"]}
        if len(changed) > 1:
            outcomes[filename] = ("skip", "conflict")
        grouped[filename].append((region, next(iter(changed), region["text"])))
    for filename in sorted(rendered.keys() - grouped.keys()):
        _validate_resource_name(filename)
        grouped[filename] = []
    if not strict:
        for key in assets.keys() - translations.keys():
            if not assets[key].get("cell_review"):
                outcomes[assets[key]["file"]] = ("skip", "missing-reference")
    chars = set()
    for name, rows in grouped.items():
        translated = {r["picture_id"] for r, value in rows if value.strip() and r["text"] != value}
        reason = library.guard(name, translated) if import_pictures else None
        if reason:
            outcomes[name] = ("keep" if reason in ("keep", "external", "ignore") else "skip", reason)
        elif name not in outcomes:
            try:
                chars.update(render_characters(rows))
            except ValueError as exc:
                outcomes[name] = ("skip", str(exc))
    glyphs = query_picture_glyphs(target_encoding, chars, scripts.parent, font_language=font_language) if chars else {}
    outputs = []
    for filename, regions in grouped.items():
        if stop is not None and stop.is_set():
            return []
        if filename in outcomes:
            continue
        changed = any(r["text"] != text for r, text in regions)
        if not changed and filename not in rendered:
            outcomes[filename] = ("none", "")
            continue
        original = storage / "original" / filename
        try:
            data = original.read_bytes()
            current = check_picture_base(scripts.parent, filename, data, rendered, file_names)
            if (expected := library.records.get(filename, {}).get("source")) and picture_fingerprint(data) != expected:
                raise ValueError("原图备份与扫描记录不一致")
        except (OSError, ValueError) as exc:
            reason = ("no-original" if not original.is_file() else
                      "source-missing" if isinstance(exc, FileNotFoundError) else "source-modified")
            if on_issue is not None:
                on_issue(filename, ("redraw-" if changed else "restore-") + reason)
            if strict:
                raise
            outcomes[filename] = ("skip", reason)
            continue
        if changed:
            fit = filename in fitted and regions[0][0].get("kind") == "banner"
            protected = library.decisions.get(filename, {}).get("protected", ())
            try:
                pixels = _draw_file(data, regions, atlases, glyphs, fit, placements, protected)
            except PictureLayoutError as error:
                if on_issue is not None:
                    on_issue(filename, error.reason, **error.geometry)
                if on_overflow is None and stage is not None:
                    raise
                if on_overflow is not None:
                    on_overflow(error)
                outcomes[filename] = ("skip", str(error))
                continue
            except ValueError as exc:
                if strict:
                    raise
                outcomes[filename] = ("skip", str(exc))
                continue
            changed = pixels != data
            data = pixels
        op = "write" if changed else "restore"
        outcomes[filename] = (op if current != data else "none", "")
        if stage is not None:
            destination = graphic_path(stage, (file_names or {}).get(filename, filename))
            destination.parent.mkdir(exist_ok=True, parents=True)
            destination.write_bytes(data)
        outputs.append((filename, changed))
    return outputs
