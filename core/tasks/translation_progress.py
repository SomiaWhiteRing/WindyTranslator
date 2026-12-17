"""File-oriented view of the same source and result files used by the translator."""
import csv
import json
import os
import re
from collections import defaultdict
from pathlib import Path

from core.engines import wolf
from core.engines.picture.catalog import field_result
from core.engines.picture_blocks import editor_settings, translation_owner
from core.tasks import supplement
from core.tasks.native_progress import IndexedMapping, documents, load_catalog, start_read
from core.tasks.picture_session import PictureSession, picture_groups, picture_references, stamp
from core.tasks.translate import _is_reusable_translation_result, _reuse_translation_result
from core.utils import control_tokens, output_mode
from core.utils.file_system import write_json_atomic
from core.utils.task_control import WorkBusyError, exclusive_work
from tools.translation_issue_review.paused_review import load_paused_entries


class ProgressProject:
    def __init__(self, game, works_dir, encoding, *, files_only=False, source_language="日语", picture_session=None):
        self.source_language = source_language
        self.picture_session = picture_session or PictureSession()
        self.picture_assets = self.picture_groups = self.picture_refs = None
        self.output_stamp = None
        self.catalog = self.progress = None
        self.picture_results = {}
        self.file_groups = {}
        self.game, self.works_dir, self.encoding = game, works_dir, encoding
        work = output_mode.project_settings_path(game, works_dir).parent
        source = self.source_path = work / "untranslated" / "translation.json"
        self.output = work / "translated" / "translation_translated.json"
        self.source = {}
        self.results = {}
        self.issues = {}
        self.groups = defaultdict(list)
        self.labels = {}
        self.missing = {}
        rm = (Path(game) / "RPG_RT.lmt").is_file()
        stage = output_mode.picture_scan_state(game, works_dir) if rm else None
        self.has_pictures = stage in ("ready", "exported")
        self.has_picture_entries = False
        self.picture_files = {}
        self.picture_markers = {}
        self.writeback = {}
        self.fit = set()
        self.placements = {}
        self.excluded = set()
        self.busy = False
        self.readable = False
        if not source.is_file() or not Path(game).is_dir() or stage == "exported":
            return
        self.output_stamp = stamp(self.output)
        catalog = self.picture_session.read(source, lambda: start_read(load_catalog, source, self.output), self.output)
        layout = Path(game) / "StringScripts" / "PictureText" / "layout.json"
        assets = None
        if self.has_pictures and layout.is_file():
            # Overlap independent layout/metadata reads with the catalog.
            self.picture_session.layout(layout.parent, prefetch=True)
            if files_only:
                # The scan record alone already makes this tab available.
                return
            from core.engines.rm_picture_text import picture_storage

            storage = picture_storage(Path(game), works_dir)
            self.picture_session.library(storage, prefetch=True)
            assets, _ = self.picture_session.layout(layout.parent)
            library = self.picture_session.library(storage)
        self.catalog, self.source, self.results = catalog.result()
        self.readable = self.catalog is not None or all(
            isinstance(data, dict) and all(
                name and isinstance(rows, dict) and all(isinstance(row, dict) for row in rows.values())
                for name, rows in data.items()
            )
            for data in (self.source, self.results)
        )
        if files_only or not self.readable:
            return
        if self.catalog:
            self._picture_index()
        else:
            self.picture_refs = picture_references(self.source)
        self.has_picture_entries = bool(self.picture_refs)
        if assets is not None:
            self.picture_assets = assets
            self.picture_groups = picture_groups(assets, self.picture_refs, self.readable)
        if self.has_picture_entries and (assets is not None or layout.is_file()):
            from core.engines.rm_picture_text import load_placements, picture_storage

            if assets is None:
                # Older layouts lack the type index used by the picture editor.
                assets = json.loads(layout.read_text(encoding="utf-8"))["assets"]
                library = self.picture_session.library(picture_storage(Path(game), works_dir))
            headers = getattr(assets, "headers", assets)
            self.picture_files = {key:r["file"] for key,r in headers.items()}
            self.picture_markers = {key: r["inline_art"] for key, r in headers.items() if r.get("inline_art")}
            self.excluded = library.excluded()
            self.writeback = {k: entry for r in library.records.values() for k, entry in r.get("writeback", {}).items()}
            self.fit = set(editor_settings(layout.parent).get("fit_width", ()))
            self.placements = load_placements(layout.parent)
        self.issues = load_paused_entries(self.output, self.results, self.source)
        self.profile = control_tokens.profile_from_game(game)
        maps = {}
        self.scan_error = ""
        if rm:
            try:
                with exclusive_work(game, works_dir):
                    data = supplement.inventory(game, works_dir, encoding)
                self.missing, maps = data["missing"], data["maps"]
            except WorkBusyError:
                self.busy = True
            except (ValueError, RuntimeError, OSError) as error:
                self.scan_error = str(error)
        for name in self.source:
            group, label = name, ""
            path = Path(name)
            if rm:
                if re.fullmatch(r"map\d+\.txt", name, re.I):
                    group, label = str(path.with_suffix(".lmu")), maps.get(name.lower(), "")
                elif path.as_posix().lower() == "database/maptree.txt":
                    group, label = "RPG_RT.lmt", "地图树"
                elif name.lower() == "title.txt":
                    group, label = "RPG_RT.ini", "游戏配置"
                elif path.parts[0].lower() == "database":
                    group, label = "RPG_RT.ldb", "数据库"
            self.file_groups[name] = group
            self.labels[group] = label
        self._build_progress()

    def _picture_index(self):
        self.picture_results = {}
        self.picture_completed = {}
        for key, text, fit, layout, completed, original in self.catalog.pictures():
            if layout:
                name, entry = self.catalog.references(key)[0]
                result = self.results[name][entry]
            else:
                result = {"text": text, "picture_fit_width": fit}
            self.picture_results[key] = result
            if completed:
                self.picture_completed[key] = original
        self.picture_refs = IndexedMapping(self.picture_results, self.catalog.references, 256)

    def _build_progress(self):
        if self.catalog:
            excluded = {k for k, name in self.picture_files.items() if name in self.excluded}
            states = {}
            for key, original in self.picture_completed.items():
                result = self.picture_results[key]
                state, _ = self.picture_state(key, result, original)
                if state != "done":
                    states[key] = state
            issues = {pair: issue[1] for pair, issue in self.issues.items()}
            self.progress = self.catalog.progress(self.file_groups, self.labels, excluded, states, issues)
            self.groups = IndexedMapping(self.labels, self.progress.pairs, 4)
            return
        self.groups = defaultdict(list)
        for name, items in self.source.items():
            if items:
                self.groups[self.file_groups[name]].extend(
                    (name, key) for key, row in items.items()
                    if self.picture_files.get(row.get("picture_id")) not in self.excluded)

    def results_saved(self, results):
        self.output_stamp = stamp(self.output)
        if self.catalog:
            self.picture_session.files.pop(self.source_path, None)
            try:
                self.catalog = self.catalog.with_results(self.output)
            except (OSError, ValueError):
                # The write already succeeded. Keep the in-memory edits usable.
                self.catalog = self.progress = None
                self.picture_refs = picture_references(self.source)
            else:
                self.source = documents(self.catalog, False)
                self.results = documents(self.catalog, True)
                self._picture_index()
                self._build_progress()
                return
        self.results = results
        self._build_progress()

    def owner(self, pair):
        return translation_owner(self.source, pair)

    def picture_state(self, identifier, result, original):
        entry = self.writeback.get(identifier)
        text = result["text"]
        problem = field_result(entry, text, self.picture_files.get(identifier) in self.fit,
                               self.placements.get(identifier), result)
        if problem is not None:
            return ("issue", problem[2]) if problem else ("done", "")
        if text != original or entry:
            return "pending", ""
        return "done", ""

    def state(self, pair):
        pair = self.owner(pair)
        name, key = pair
        result = self.results.get(name, {}).get(key, {})
        source = self.source[name][key]
        if _is_reusable_translation_result(result, source) or result.get("status") == "layout":
            if identifier := source.get("picture_id"):
                return self.picture_state(identifier, result, source["text_to_translate"])[0]
            return "done"
        if pair in self.issues or result.get("status") == "fallback":
            return "issue"
        return "new"

    def original(self, pair):
        name, key = pair
        row = self.source[name][key]
        return row["text_to_translate"] if row.get("original_marker") == "PictureText" else key

    def translation(self, pair):
        pair = self.owner(pair)
        name, key = pair
        if pair in self.issues:
            return self.issues[pair][1]
        return self.results.get(name, {}).get(key, {}).get("text", "")

    def reason(self, pair):
        pair = self.owner(pair)
        name, key = pair
        if pair in self.issues:
            return self.issues[pair][2]
        result = self.results.get(name, {}).get(key, {})
        source = self.source[name][key]
        if source.get("picture_id") and result.get("status") in ("success", "layout"):
            return self.picture_state(source["picture_id"], result, source["text_to_translate"])[1]
        return result.get("failure_context") or ""

    def validate(self, pair, text):
        name, key = pair
        original = self.original(pair)
        if not text.strip():
            return "译文为空"
        if identifier := self.source[name][key].get("picture_id"):
            from core.engines.picture.render import _inline_styled_lines

            if identifier not in self.picture_files:
                return "未找到图片原文"
            try:
                _inline_styled_lines({"file": self.picture_files[identifier],
                                      "inline_art": self.picture_markers.get(identifier)}, text)
            except ValueError as exc:
                return str(exc)
            return ""
        if text.count("\n") != original.count("\n"):
            return "译文行数与原文不一致"
        ok, reason = control_tokens.validate_restored_text(original, text, profile=self.profile)
        if ok and self.source[name][key].get("wolf_codes"):
            ok, reason = wolf.validate_translation_transport(key, text, wolf.get_optional_transport_tags(self.game))
        return "" if ok else reason

    def save(self, edits, *, picture_output=None):
        edits = {self.owner(pair): value for pair, value in edits.items()}
        ids = {pair: self.source[pair[0]][pair[1]].get("picture_id") for pair in edits}
        if any(ids.values()):
            from core.tasks.picture_translation import PictureTranslations

            for pair, value in edits.items():
                if problem := self.validate(pair, value):
                    raise ValueError(problem)
            if picture_output is None:
                from core.config import DEFAULT_CONFIG
                picture_output = output_mode.get_profile(DEFAULT_CONFIG, self.game, self.works_dir)["target_encoding"], None
            values = {key: edits[pair] for pair, key in ids.items() if key}
            names = {self.picture_files[key] for key in values}
            editor = PictureTranslations(self, *picture_output, only=names)
            for name in names:
                texts, fit, placements = editor.inputs(name)
                texts.update({k: values[k] for k in texts if k in values})
                _, _, problems = editor.preview(name, texts, fit, placements)
                for identifier, _, _, reason in problems:
                    if identifier in values:
                        raise ValueError(reason)
            editor.save(values, {})
            for pair, key in ids.items():
                if key and editor.output == self.output:
                    del edits[pair]
                    self.issues.pop(pair, None)
            if not edits:
                return
        with exclusive_work(self.game, self.works_dir):
            results = json.loads(self.output.read_text(encoding="utf-8-sig")) if self.output.exists() else {}
            for (name, key), value in edits.items():
                problem = self.validate((name, key), value)
                if problem:
                    raise ValueError(problem)
                rows = results.setdefault(name, {})
                result = dict(rows.get(key, {}), text=value, manual=True)
                if identifier := ids[name, key]:
                    result.update(picture_id=identifier, original_text=self.original((name, key)))
                rows[key] = _reuse_translation_result(result, self.source[name][key])
            write_json_atomic(self.output, results)
            for pair in edits:
                self.issues.pop(pair, None)
            self.results_saved(results)
            corrections = self.output.with_name("fallback_corrections.csv")
            if corrections.is_file():
                with corrections.open(encoding="utf-8-sig", newline="") as stream:
                    rows = list(csv.reader(stream))
                kept = [row for row in rows if tuple(row[:2]) not in edits]
                if len(kept) != len(rows):
                    tmp = corrections.with_suffix(".csv.tmp")
                    with tmp.open("w", encoding="utf-8-sig", newline="") as stream:
                        csv.writer(stream, quoting=csv.QUOTE_ALL).writerows(kept)
                    os.replace(tmp, corrections)
