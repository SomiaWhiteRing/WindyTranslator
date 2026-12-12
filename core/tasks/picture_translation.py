"""The picture editor reads the same released blocks and renders the same assets as import."""

import io
import json
import os
import tempfile
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import nullcontext
from itertools import chain
from pathlib import Path
from subprocess import SubprocessError
from threading import Lock

from core.tasks.picture_preview_cache import PicturePreviewCache
from core.engines import picture_blocks
from core.engines import rm_picture_text as picture
from core.tasks.json_release import _extract_marker_type, _is_multiline_block_marker
from core.tasks.translate import _reuse_translation_result
from core.utils.task_control import exclusive_work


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
    def __init__(self, project, encoding, language):
        self.project = project
        self.game = Path(project.game)
        self.scripts = self.game / "StringScripts"
        self.folder = self.scripts / "PictureText"
        self.storage = picture.picture_storage(self.game, project.works_dir)
        self.originals = self.storage / "original"
        self.rendered = picture.load_rendered_pictures(self.storage)
        self.file_names = picture.load_picture_filenames(self.storage)
        self.assets, self.atlases = picture.load_layout(self.folder)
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
        results = (
            json.loads(self.output.read_text(encoding="utf-8-sig"))
            if not (self.settings.get("released") and "fit_width" in self.settings) and self.output.is_file()
            else {}
        )
        self.grouped = defaultdict(list)
        self.refs = defaultdict(list)
        self.values, self.fit, self.conflicts = {}, {}, {}
        live = defaultdict(set)
        owners = {}
        scripts = []
        for name, rows in project.source.items():
            picture_keys = [
                (key, row)
                for key, row in rows.items()
                if row.get("picture_id") in self.assets
            ]
            if not picture_keys:
                continue
            path = Path(name)
            if (
                path.is_absolute()
                or path.drive
                or ".." in path.parts
                or path.suffix.lower() != ".txt"
            ):
                raise ValueError(f"无效的图片文字脚本路径：{name}")
            for key, row in picture_keys:
                pair = name, key
                identifier = row["picture_id"]
                self.refs[identifier].append(pair)
                if not row.get("picture_ref"):
                    owners.setdefault(identifier, pair)
            scripts.append(self.scripts / path)

        def read_lines(path):
            with path.open(encoding="utf-8-sig", errors="replace") as script:
                return script.readlines()

        # Overlap cold file opens; parse on one thread in the same order as before.
        with (ThreadPoolExecutor(max_workers=8) if len(scripts) >= 32 else nullcontext()) as readers:
            files = (
                chain.from_iterable(readers.map(read_lines, scripts[i:i + 32]) for i in range(0, len(scripts), 32))
                if readers else map(read_lines, scripts)
            )
            for lines in files:
                for _, _, identifier, text in _picture_blocks(lines):
                    if identifier in self.assets and text != self.assets[identifier]["text"]:
                        live[identifier].add(text)
        released = self.settings.get("released")
        self.search_terms = {}
        for key, region in self.assets.items():
            if region.get("cell_review"):
                if region.get("cell_anchor") in self.refs:
                    name = region["file"]
                    self.grouped[name].append(key)
                    self.values[key] = region["text"]
                    self.search_terms[key] = self.text_search_terms(region["text"])
                continue
            if key not in self.refs:
                continue
            filename = region["file"]
            self.grouped[filename].append(key)
            refs = self.refs[key]
            owner = owners.get(key, refs[0])
            if owner != refs[0]:
                refs.remove(owner)
                refs.insert(0, owner)
            result = results.get(owner[0], {}).get(owner[1], {})
            value = None if released else result.get("text")
            live_values = live.get(key, ())
            self.values[key] = value = min(live_values, default=region["text"] if value is None else value)
            self.search_terms[key] = self.search_pair(region["text"], value)
            if len(live_values) > 1:
                self.conflicts[key] = "同一图片在多个引用处的译文不一致，请统一译文。"
            self.fit[filename] = region["kind"] == "banner" and (
                filename in self.settings["fit_width"]
                if "fit_width" in self.settings
                else result.get("picture_fit_width") is True
            )
        self.glyphs = {}
        self.glyph_lock = Lock()
        self.missing = set()
        self.cached_review = {}
        self.cache = PicturePreviewCache(self.output.parent, self.game, self.folder, self.storage, self.encoding, language)
        self.known_problems = {}
        imported = self.folder / "import-issues.json"
        if imported.is_file():
            report = json.loads(imported.read_text("utf8"))
            if report["environment"] == self.cache.environment.hex():
                for name, (stamp, issues) in report["files"].items():
                    if name in self.grouped and self.signature(name).hex() == stamp:
                        for key, line, col, reason in issues:
                            self.known_problems.setdefault(key, []).append((line, col, reason))
        for name, (signature, issues) in self.cache.index.items():
            imported_issue = name in self.grouped and any(k in self.known_problems for k in self.grouped[name])
            if (issues or imported_issue) and name in self.grouped and self.signature(name) == signature:
                for key in self.grouped[name]:
                    self.known_problems.pop(key, None)
                for key, line, col, reason in issues:
                    self.known_problems.setdefault(key, []).append((line, col, reason))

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

    def cached_preview(self, name, texts, fit, placements):
        if name not in self.cache.index:
            return None
        hit = self.cache.get(name, self.cache.signature(name, texts, fit, placements))
        if hit is None:
            return None
        original, preview, issues, geometry = hit
        for key, (derived, review) in geometry.items():
            self.assets[key].update(derived)
            self.cached_review[key] = texts[key], review
        return original, preview, issues

    def needs_review(self, key, text, placements):
        r = self.assets[key]
        if key in placements or not r.get("uncertain") or text == r["text"]:
            return False
        if key in self.cached_review and self.cached_review[key][0] == text:
            return self.cached_review[key][1]
        try:
            widths = [
                sum(self.glyphs[picture.glyph_key(r, ch)][0] for ch, _ in line)
                for line in picture._styled_lines(text)
            ]
        except (KeyError, ValueError):
            return False
        l, _, right, _ = picture.default_placement(r)["bounds"]
        return widths != [sum(row) for row in r["advances"]] and any(
            0 < width < right - l for width in widths
        )

    def thumbnail(self, filename, size):
        source = picture.load_image((self.originals / filename).read_bytes())
        source.thumbnail(size)
        return source.convert("RGBA")

    def preview(self, filename, texts, fit, placements=None, *, nearby=(), stop_event=None):
        """Returns the original and preview images plus (region, line, column, reason)."""
        if stop_event is not None and stop_event.is_set():
            return None
        placements = self.placements if placements is None else placements
        placements = {k: placements[k] for k in texts if k in placements}
        cached = self.cached_preview(filename, texts, fit, placements)
        if cached is not None:
            return cached
        signature = self.cache.signature(filename, texts, fit, placements) if self.cache.enabled else None
        source = (self.originals / filename).read_bytes()
        raster = picture.load_image(source)
        original = raster.convert("RGBA")
        if stop_event is not None and stop_event.is_set():
            return None
        if not fit and not placements and all(value == self.assets[key]["text"] for key, value in texts.items()):
            return original, original, []
        errors = []
        chars = set()
        for key, text in texts.items():
            try:
                chars.update(picture.render_characters([(self.assets[key], text)]))
            except ValueError as exc:
                for i, line in enumerate(text.split("\n"), 1):
                    try:
                        picture._styled_lines(line)
                    except ValueError:
                        errors.append((key, i, 0, str(exc)))
        try:
            self.prepare_glyphs(chars, nearby, stop_event)
        except (ValueError, OSError, SubprocessError) as exc:
            return original, None, [(key, 0, 0, str(exc)) for key in texts]
        if stop_event is not None and stop_event.is_set():
            return None
        for key, text in texts.items():
            if chars & self.missing and text != self.assets[key]["text"]:
                for i, line in enumerate(text.split("\n"), 1):
                    missing = {ch for ch in line if picture.glyph_key(self.assets[key], ch) in self.missing}
                    if missing:
                        errors.append(
                            (key, i, 0, "目标字体缺少字符：" + "".join(sorted(missing)))
                        )
        invalid = {key for key, _, _, _ in errors}
        regions = [
            (self.assets[key], self.assets[key]["text"] if key in invalid else value)
            for key, value in texts.items()
        ]
        issues = []
        try:
            changed = any(
                region["text"] != value or region["picture_id"] in placements
                for region, value in regions
            )
            if changed:
                picture.check_picture_base(self.game, filename, source, self.rendered, self.file_names)
            rendered = (
                picture.render_asset(
                    raster,
                    regions,
                    self.atlases,
                    self.glyphs,
                    fit_width=fit,
                    problems=issues,
                    redraw_source=True,
                    placements=placements,
                    _as_image=True,
                )
                if fit or changed
                else None
            )
        except (ValueError, OSError) as exc:
            return (
                original,
                None,
                [
                    *errors,
                    *[(key, 0, 0, str(exc)) for key in texts if key not in invalid],
                ],
            )
        for region, line, column, reason in issues:
            errors.append((region["picture_id"], line, column, reason))
        if invalid == set(texts):
            preview = None
        else:
            preview = rendered if rendered is not None else original
        if stop_event is not None and stop_event.is_set():
            return None
        if signature is not None and (texts, fit, placements) == self.inputs(filename):
            geometry = {
                k: ({field: self.assets[k][field] for field in ("text_space", "center_layout", "margin_obstacles")
                     if field in self.assets[k]}, self.needs_review(k, value, placements))
                for k, value in texts.items()
            }
            self.cache.put(filename, signature, original, preview, errors, geometry)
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
                        self.encoding, batch, self.game, font_language=self.language
                    )
                except (ValueError, OSError, SubprocessError):
                    if batch == unknown:
                        raise
                    batch = unknown
                    glyphs = picture.query_picture_glyphs(
                        self.encoding, batch, self.game, font_language=self.language
                    )
                self.glyphs.update(glyphs)
                self.missing.update(batch - glyphs.keys())

    def _confirm_cells(self, confirmations, additions, new_refs, changes):
        following = defaultdict(list)
        catalog_path = self.project.output.parent.parent / "untranslated/translation.json"
        catalog = json.loads(catalog_path.read_text("utf-8-sig"))
        # Keep candidates sharing an anchor in their exported layout order.
        inserted_rows = {}
        for key, region in self.assets.items():
            if key not in confirmations:
                continue
            anchor = region["cell_anchor"]
            additions[anchor].append((key, region["text"]))
            new_refs[key] = []
            for name, anchor_entry in self.refs[anchor]:
                occurrence = int(anchor_entry.rsplit(" ", 1)[1])
                entry = picture_blocks.entry_key(key, occurrence, region["text"])
                pair = (name, entry)
                row = dict(catalog[name][anchor_entry], picture_id=key,
                           text_to_translate=region["text"], picture_type=region["picture_type"])
                if new_refs[key]:
                    row["picture_ref"] = list(new_refs[key][0])
                else:
                    row.pop("picture_ref", None)
                inserted_rows[pair] = row
                new_refs[key].append(pair)
                following[name, anchor_entry].append(pair)

        affected = {name for name, _ in following}
        for name in affected:
            rows = {}
            for entry, meta in catalog[name].items():
                rows[entry] = meta
                for pair in following.get((name, entry), ()):
                    rows[pair[1]] = inserted_rows[pair]
            catalog[name] = rows
        changes[catalog_path] = json.dumps(catalog, ensure_ascii=False, indent=2).encode("utf8")
        for tree in (self.scripts, self.game / "StringScripts_Origin"):
            folder = tree / "PictureText"
            if not (folder / "layout.json").is_file():
                continue
            layout = json.loads((folder / "layout.json").read_text("utf8"))
            for key in confirmations:
                region = layout["assets"][key]
                region.pop("cell_review")
                region["cell_confirmed"] = True
            changes[folder / "layout.json"] = json.dumps(layout, ensure_ascii=False).encode("utf8")
            blocks = json.loads((folder / "blocks.json").read_text("utf8"))
            for alias, block in blocks.items():
                if any(anchor in block for anchor in additions):
                    blocks[alias] = _rewrite_picture_blocks(block, {}, additions)
            changes[folder / "blocks.json"] = json.dumps(blocks, ensure_ascii=False).encode("utf8")
        return catalog, affected, following

    def save(self, edits, widths, placements=None, *, confirmations=(), confirm=None):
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
            additions = defaultdict(list)
            new_refs = {}
            if confirm is not None:
                confirmations = {*confirmations, confirm}
            if confirmations:
                catalog, affected, following = self._confirm_cells(confirmations, additions, new_refs, changes)
            scripts = defaultdict(dict)
            for key, value in edits.items():
                region = self.assets[key]
                refs = new_refs[key] if key in new_refs else self.refs[key]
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
            for key, refs in self.refs.items():
                filename = self.assets[key]["file"]
                if filename not in widths:
                    continue
                name, entry = refs[0]
                row = results.get(name, {}).get(entry)
                if row is not None and row.get("picture_fit_width") != widths[filename]:
                    row["picture_fit_width"] = widths[filename]
                    width_rows_changed = True
            settings = dict(
                self.settings,
                result_file=self.output.name,
                fit_width=sorted(k for k, on in {**self.fit, **widths}.items() if on),
            )
            if placements is not None and placements != self.placements:
                sizes = {}
                for key, setting in placements.items():
                    if setting != self.placements.get(key):
                        region = self.assets[key]
                        filename = region["file"]
                        if filename not in sizes:
                            sizes[filename] = picture._strip_header(self.originals / filename)[0]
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
            if confirmations:
                for tree in (self.scripts, self.game / "StringScripts_Origin"):
                    if (tree / "PictureText/layout.json").is_file():
                        for name in affected:
                            scripts.setdefault(tree / name, {})
            for path, values in scripts.items():
                raw = path.read_bytes()
                codec = "utf-8-sig" if raw.startswith(b"\xef\xbb\xbf") else "utf8"
                changes[path] = _rewrite_picture_blocks(raw.decode(codec), values, additions).encode(codec)
            if edits or width_rows_changed:
                changes[self.output] = (
                    json.dumps(results, ensure_ascii=False, indent=4) + "\n"
                ).encode("utf8")
            if edits or widths:
                changes[self.folder / "editor.json"] = (
                    json.dumps(settings, ensure_ascii=False, indent=4) + "\n"
                ).encode("utf8")
            _save_project_changes(changes)
            if confirmations:
                self.project.source = catalog
                self.refs.update(new_refs)
                for key in confirmations:
                    self.assets[key].pop("cell_review")
                    self.assets[key]["cell_confirmed"] = True
                for group, items in self.project.groups.items():
                    self.project.groups[group] = [
                        pair for item in items for pair in (item, *following.get(item, ()))
                    ]
            if edits or widths:
                self.settings = settings
            if placements is not None:
                self.placements = placements.copy()
            self.values.update(edits)
            self.fit.update(widths)
            for key in edits:
                self.conflicts.pop(key, None)
            if self.output == self.project.output:
                self.project.results = results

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


def _rewrite_picture_blocks(text, values, additions):
    lines = io.StringIO(text, newline="").readlines()
    rewritten = []
    last = 0
    for start, end, identifier, _ in _picture_blocks(lines):
        if identifier not in values and identifier not in additions:
            continue
        nl = "\r\n" if lines[start].endswith("\r\n") else "\n"
        rewritten.extend(lines[last:start])
        if identifier in values:
            rewritten.append(picture_blocks.format_block(identifier, values[identifier]).replace("\n", nl))
        else:
            rewritten.extend(lines[start:end])
        for key, original in additions.get(identifier, ()):
            block = picture_blocks.format_block(key, values.get(key, original))
            rewritten.append(nl + block.replace("\n", nl))
        last = end
    rewritten.extend(lines[last:])
    return "".join(rewritten)
