"""The picture editor reads the same released blocks and renders the same assets as import."""

import io
import json
import os
import tempfile
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import nullcontext
from copy import copy
from functools import cached_property
from itertools import islice
from pathlib import Path
from subprocess import SubprocessError

from core.tasks.picture_preview_cache import PicturePreviewCache
from core.engines import picture_blocks
from core.engines import rm_picture_text as picture
from core.engines.picture.catalog import field_result
from core.tasks.picture_session import PictureSession, picture_groups, picture_references, stamp
from core.engines.picture.layout import image_size
from core.tasks.json_release import MULTILINE_BLOCK_MARKERS, _extract_marker_type, _is_multiline_block_marker
from core.tasks.native_progress import IndexedMapping, native
from core.tasks.translate import _reuse_translation_result
from core.utils.task_control import exclusive_work


def preview_error(exc):
    return getattr(exc, "strerror", None) or str(exc)


def _picture_blocks(lines):
    """Visit counted image blocks without extracting the unrelated dialogue."""
    i = 0
    while i < len(lines):
        line = lines[i]
        marker = "PictureText" if line.startswith("#PictureText# ") else _extract_marker_type(line) if "#" in line else None
        if marker == "PictureText":
            identifier, text, end = picture_blocks.read_block(lines, i)
            yield i, end, identifier, text
            i = end
        else:
            i += 1
            if marker and (_is_multiline_block_marker(marker) or marker == "Choice"):
                while i < len(lines) and lines[i].strip() != "##":
                    i += 1
                i += 1
            elif marker:
                i += 1


class PictureTranslations:
    def __init__(self, project, encoding, language, *, only=None, initial=None, initial_count=1):
        self.project = project
        self.game = Path(project.game)
        self.scripts = self.game / "StringScripts"
        self.folder = self.scripts / "PictureText"
        self.storage = picture.picture_storage(self.game, project.works_dir)
        self.originals = self.storage / "original"
        self.session = getattr(project, "picture_session", None) or PictureSession()
        self.file_names = self.session.read(self.storage / "filenames.json",
                                            lambda: picture.load_picture_filenames(self.storage))
        self.assets, self.atlases = self.session.layout(self.folder)
        self.library = self.session.library(self.storage)
        self.placements = picture.load_placements(self.folder)
        self.encoding, self.language = str(encoding), language
        self.settings = picture_blocks.editor_settings(self.folder)
        selected = self.settings.get("result_file")
        self.output = project.output
        if (
            selected
            and Path(selected).name == selected
            and Path(selected).suffix.lower() == ".json"
        ):
            self.output = self.output.with_name(selected)
        results = {}
        if not (self.settings.get("released") and "fit_width" in self.settings):
            version = stamp(self.output)
            if version is not None:
                if self.output == project.output and version == getattr(project, "output_stamp", None):
                    results = project.results
                else:
                    results = json.loads(self.output.read_text(encoding="utf-8-sig"))

        refs = getattr(project, "picture_refs", None)
        if refs is None:
            refs = picture_references(project.source)
        if self.assets is getattr(project, "picture_assets", None):
            groups = project.picture_groups
        else:
            groups = picture_groups(self.assets, refs, project.readable)
        self.headers = getattr(self.assets, "headers", self.assets)
        if only is not None:
            groups = {name: keys for name, keys in groups.items() if name in only}
            self.assets = {k: self.assets[k] for k, r in self.headers.items() if r["file"] in only}

        self.remaining = None
        if initial and project.readable and len(groups) > 1:
            focus, subtype = initial
            name = self.assets[focus]["file"] if focus in self.assets and focus in refs else focus
            if name not in groups:
                name = next((n for n, keys in groups.items() if subtype not in picture_blocks.PICTURE_TYPES
                             or self.headers[keys[0]]["picture_type"] == subtype), None)
            if name is not None and len(groups) > initial_count:
                self.remaining = groups, refs, results
                # Keep the focused item first until the full list is available.
                following = (n for n in groups if n != name)
                groups = {name: groups[name], **{n: groups[n] for n in islice(following, initial_count - 1)}}
        first = tuple(groups) if self.remaining else None
        self.cache = PicturePreviewCache(self.output.parent, self.game, self.folder, self.storage,
                                         self.encoding, language, file_names=self.file_names, first=first)
        self.glyphs, self.missing, self.glyph_lock = self.session.glyphs(self.cache.environment)
        self.stream = None
        self.project_catalog = getattr(project, "catalog", None)
        self._load(groups, refs, results)

    @cached_property
    def rendered(self):
        return self.session.read(self.storage / "rendered.json", lambda: picture.load_rendered_pictures(self.storage))

    def load_remaining(self):
        # The worker owns its dictionaries. Tk keeps the first editor and its drafts.
        groups, refs, results = self.remaining
        self.cache.load_remaining(tuple(self.grouped))
        other = copy(self)
        other.remaining = None
        other._load({n: keys for n, keys in groups.items() if n not in self.grouped}, refs, results)
        return other

    def merge_remaining(self, other):
        self.grouped = self.remaining[0]
        self.remaining = None
        self.values.update(other.values)
        if self.project_catalog:
            self.refs = IndexedMapping(self.values, self.project_catalog.references, 256)
        else:
            self.refs.update(other.refs)
        self.live.update(other.live)
        self.fit.update(other.fit)
        self.conflicts.update(other.conflicts)
        self.known_problems.update(other.known_problems)

    def _script_blocks(self, path):
        def parse():
            if native:
                return native.script_blocks(path, MULTILINE_BLOCK_MARKERS)
            with path.open(encoding="utf-8-sig", errors="replace") as script:
                return [(key, text) for _, _, key, text in _picture_blocks(script.readlines())]

        return self.session.read(path, parse)

    def _load(self, groups, refs, results):
        self.grouped = groups
        identifiers = [k for keys in groups.values() for k in keys if k in refs]
        if self.project_catalog:
            self.refs = IndexedMapping(identifiers, self.project_catalog.references, 256)
            script_names = self.project_catalog.scripts(identifiers)
        else:
            self.refs = defaultdict(list, ((k, refs[k]) for k in identifiers))
            script_names = dict.fromkeys(name for pairs in self.refs.values() for name, _ in pairs)
        self.values, self.fit, self.conflicts = {}, {}, {}
        self.search_terms = {}
        self.known_problems = {}
        scripts = []
        for name in script_names:
            path = Path(name)
            if path.is_absolute() or path.drive or ".." in path.parts or path.suffix.lower() != ".txt":
                raise ValueError(f"无效的图片文字脚本路径：{name}")
            scripts.append(self.scripts / path)

        live = defaultdict(set)
        with (ThreadPoolExecutor(max_workers=8) if len(scripts) >= 32 else nullcontext()) as readers:
            files = readers.map(self._script_blocks, scripts) if readers else map(self._script_blocks, scripts)
            for blocks in files:
                for identifier, text in blocks:
                    if identifier in self.refs and text != self.headers[identifier]["text"]:
                        live[identifier].add(text)
        self.live = {k: min(values) for k, values in live.items()}
        released = self.settings.get("released")
        fitted = set(self.settings["fit_width"]) if "fit_width" in self.settings else None
        for filename, keys in groups.items():
            if not self.project.readable:
                self.values.update((key, self.headers[key]["text"]) for key in keys)
                self.fit[filename] = False
                continue
            for key in keys:
                region = self.headers[key]
                if self.project_catalog and self.output == self.project.output and (not results or results is self.project.results):
                    draft = self.project.picture_results[key]
                    result = draft if results else {}
                else:
                    name, entry = self.refs[key][0]
                    result = results.get(name, {}).get(entry, {})
                    draft = self.project.results.get(name, {}).get(entry, {}) if self.output == self.project.output else result
                value = None if released else result.get("text")
                self.values[key] = value = self.live.get(key, region["text"] if value is None else value)
                if len(live.get(key, ())) > 1:
                    self.conflicts[key] = "同一图片在多个引用处的译文不一致，请统一译文。"
                self.fit[filename] = region["kind"] == "banner" and (
                    filename in fitted if fitted is not None else result.get("picture_fit_width") is True
                )
                writeback = self.library.records.get(filename, {}).get("writeback", {}).get(key)
                problem = field_result(writeback, value, self.fit[filename], self.placements.get(key), draft)
                if problem:
                    self.known_problems[key] = [tuple(problem)]
            cached = self.cache.index.get(filename)
            if cached and (cached[1] or any(k in self.known_problems for k in keys)):
                signature, issues = cached
                if self.signature(filename) == signature:
                    for key in keys:
                        self.known_problems.pop(key, None)
                    for key, line, col, reason in issues:
                        self.known_problems.setdefault(key, []).append((line, col, reason))

    def search_text(self, key):
        if key not in self.search_terms:
            self.search_terms[key] = self.search_pair(self.headers[key]["text"], self.values[key])
        return self.search_terms[key]

    @staticmethod
    def text_search_terms(text):
        folded = text.casefold()
        if "\\C[" not in text and "\\c[" not in text:
            return folded
        plain = picture.COLOR.sub("", text).casefold()
        return folded + "\0" + plain if folded != plain else folded

    @classmethod
    def search_pair(cls, original, value):
        terms = cls.text_search_terms(original)
        return terms if value == original else terms + "\0" + cls.text_search_terms(value)

    def inputs(self, name):
        keys = self.grouped[name]
        return ({k: self.values[k] for k in keys}, self.fit[name],
                {k: self.placements[k] for k in keys if k in self.placements})

    def signature(self, name):
        return self.cache.signature(name, *self.inputs(name))

    def preview(self, filename, texts, fit, placements=None, *, nearby=(), stop_event=None):
        """Returns the original and preview images plus (region, line, column, reason)."""
        if stop_event is not None and stop_event.is_set():
            return None
        placements = self.placements if placements is None else placements
        placements = {k: placements[k] for k in texts if k in placements}
        signature = self.cache.signature(filename, texts, fit, placements) if self.cache.enabled else None
        cached = self.cache.get(filename, signature)
        if cached is not None:
            return cached
        source = (self.originals / filename).read_bytes()
        raster = picture.load_image(source)
        original = raster.convert("RGBA")
        if stop_event is not None and stop_event.is_set():
            return None
        if not fit and not placements and all(value == self.assets[key]["text"] for key, value in texts.items()):
            return original, original, []
        regions = [(self.assets[key], value) for key, value in texts.items()]
        try:
            self.prepare_glyphs(picture.render_characters(regions), nearby, stop_event)
            if stop_event is not None and stop_event.is_set():
                return None
            picture.check_picture_base(self.game, filename, source, self.rendered, self.file_names)
            protected = self.library.decisions.get(filename, {}).get("protected", ())
            preview, failures = picture.draw_file(raster, regions, self.atlases, self.glyphs, fit, placements, protected)
        except (ValueError, OSError, SubprocessError) as exc:
            message = preview_error(exc)
            return original, None, [(key, 0, 0, message) for key in texts]
        errors = [(error.picture_id, error.line, error.column, str(error)) for error in failures]
        if preview is not None:
            preview = preview.convert("RGBA")
        if signature is not None and (texts, fit, placements) == self.inputs(filename):
            self.cache.put(filename, signature, original, preview, errors)
        return original, preview, errors

    def prepare_glyphs(self, chars, nearby, stop_event):
        if not chars:
            return
        # Visible previews share one target font. Never start concurrent Player
        # processes for the same missing glyphs; image IO/rendering stays parallel.
        with self.glyph_lock:
            if stop_event is not None and stop_event.is_set():
                return
            unknown = chars - self.glyphs.keys() - self.missing
            if unknown:
                sizes = {glyph[0] if isinstance(glyph, tuple) else 12 for glyph in unknown}
                batch = unknown.copy()
                for neighbour in nearby:
                    for key, value in neighbour.items():
                        try:
                            for glyph in picture.render_characters([(self.assets[key], value)]):
                                if (glyph[0] if isinstance(glyph, tuple) else 12) in sizes:
                                    batch.add(glyph)
                        except ValueError:
                            continue  # Invalid colour tags are reported when that image is rendered.
                batch = {glyph for glyph in batch if glyph not in self.glyphs and glyph not in self.missing}
                try:
                    glyphs = picture.query_picture_glyphs(
                        self.encoding, batch, self.game, font_language=self.language, stream=self.stream
                    )
                except (ValueError, OSError, SubprocessError):
                    if batch == unknown:
                        raise
                    batch = unknown
                    glyphs = picture.query_picture_glyphs(
                        self.encoding, batch, self.game, font_language=self.language, stream=self.stream
                    )
                self.glyphs.update(glyphs)
                self.missing.update(batch - glyphs.keys())

    def save(self, edits, widths, placements=None):
        # Update all references in the current scripts so retrying Import immediately
        # uses the correction. Keep unrelated released texts and partial JSON files.
        with exclusive_work(self.project.game, self.project.works_dir):
            results = (
                json.loads(self.output.read_text(encoding="utf-8-sig"))
                if self.output.exists()
                else {}
            )
            changes = {}
            catalog = self.project.source
            scripts = defaultdict(dict)
            for key, value in edits.items():
                region = self.assets[key]
                refs = self.refs[key]
                for name, _ in refs:
                    scripts[self.scripts / name][key] = value
                name, entry = refs[0]
                rows = results.setdefault(name, {})
                row = dict(
                    rows.get(entry, {}),
                    text=value,
                    manual=True,
                    original_text=region["text"],
                    picture_id=key,
                )
                if region["kind"] == "banner":
                    row["picture_fit_width"] = widths.get(
                        region["file"], self.fit[region["file"]]
                    )
                else:
                    row.pop("picture_fit_width", None)
                rows[entry] = _reuse_translation_result(
                    row, catalog[name][entry]
                )
            width_rows_changed = False
            for filename, fit in widths.items():
                for key in self.grouped[filename]:
                    name, entry = self.refs[key][0]
                    row = results.get(name, {}).get(entry)
                    if row is not None and row.get("picture_fit_width") != fit:
                        row["picture_fit_width"] = fit
                        width_rows_changed = True
            settings = dict(
                self.settings,
                result_file=self.output.name,
                fit_width=sorted(k for k, on in {**dict.fromkeys(self.settings.get("fit_width", ()), True),
                                                 **self.fit, **widths}.items() if on),
            )
            if placements is not None and placements != self.placements:
                sizes = {}
                for key, setting in placements.items():
                    if setting != self.placements.get(key):
                        region = self.assets[key]
                        filename = region["file"]
                        if filename not in sizes:
                            sizes[filename] = image_size(self.originals / filename)
                        picture.checked_placement(region, setting, sizes[filename])
                payload = (
                    json.dumps(placements, ensure_ascii=False, indent=2) + "\n"
                ).encode("utf8")
                for folder in (
                    self.folder,
                    self.game / "StringScripts_Origin" / "PictureText",
                ):
                    if folder.is_dir():
                        changes[folder / "placements.json"] = payload
            for path, values in scripts.items():
                raw = path.read_bytes()
                codec = "utf-8-sig" if raw.startswith(b"\xef\xbb\xbf") else "utf8"
                changes[path] = _rewrite_picture_blocks(raw.decode(codec), values).encode(codec)
            if edits or width_rows_changed:
                changes[self.output] = (
                    json.dumps(results, ensure_ascii=False, indent=4) + "\n"
                ).encode("utf8")
            if edits or widths:
                changes[self.folder / "editor.json"] = (
                    json.dumps(settings, ensure_ascii=False, indent=4) + "\n"
                ).encode("utf8")
            _save_project_changes(changes)
            if edits or widths:
                self.settings = settings
            if placements is not None:
                self.placements = placements.copy()
            self.values.update(edits)
            for key in edits:
                self.search_terms.pop(key, None)
            self.live.update(edits)
            self.fit.update(widths)
            for key in edits:
                self.conflicts.pop(key, None)
            self.project.fit = set(settings["fit_width"])
            self.project.placements = self.placements
            if self.output == self.project.output and (edits or width_rows_changed):
                for key in edits:
                    self.project.issues.pop(self.refs[key][0], None)
                self.project.results_saved(results)
                self.project_catalog = self.project.catalog
                if self.project_catalog:
                    self.refs = IndexedMapping(self.values, self.project_catalog.references, 256)
            elif self.project_catalog:
                self.project._build_progress()

def _save_project_changes(changes):
    originals, pending, written = {}, {}, []
    try:
        for path, data in changes.items():
            old = path.read_bytes() if path.exists() else None
            if data == old:
                continue
            originals[path] = old
            path.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.NamedTemporaryFile(
                dir=path.parent, delete=False
            ) as tmp:
                pending[path] = Path(tmp.name)
                tmp.write(data)
        for path, tmp_path in pending.items():
            os.replace(tmp_path, path)
            written.append(path)
    except OSError:
        for path in reversed(written):
            if originals[path] is None:
                path.unlink()
            else:
                path.write_bytes(originals[path])
        raise
    finally:
        for tmp_path in pending.values():
            tmp_path.unlink(missing_ok=True)


def _rewrite_picture_blocks(text, values):
    lines = io.StringIO(text, newline="").readlines()
    rewritten = []
    last = 0
    for start, end, identifier, _ in _picture_blocks(lines):
        if identifier not in values:
            continue
        nl = "\r\n" if lines[start].endswith("\r\n") else "\n"
        rewritten.extend(lines[last:start])
        if values[identifier] is not None:
            rewritten.append(picture_blocks.format_block(identifier, values[identifier]).replace("\n", nl))
        last = end
    rewritten.extend(lines[last:])
    return "".join(rewritten)
