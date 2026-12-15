"""File-oriented view of the same source and result files used by the translator."""
import csv
import json
import os
import re
from collections import defaultdict
from pathlib import Path

from core.engines import wolf
from core.engines.picture_blocks import translation_owner
from core.tasks import supplement
from core.tasks.translate import _is_reusable_translation_result, _reuse_translation_result
from core.utils import control_tokens, output_mode
from core.utils.file_system import write_json_atomic
from core.utils.task_control import WorkBusyError, exclusive_work
from tools.translation_issue_review.paused_review import load_paused_entries


class ProgressProject:
    def __init__(self, game, works_dir, encoding, *, files_only=False, source_language="日语"):
        self.source_language = source_language
        self.game, self.works_dir, self.encoding = game, works_dir, encoding
        work = output_mode.project_settings_path(game, works_dir).parent
        source = work / "untranslated" / "translation.json"
        self.output = work / "translated" / "translation_translated.json"
        self.source = {}
        self.results = {}
        self.issues = {}
        self.groups = defaultdict(list)
        self.labels = {}
        self.missing = {}
        rm = (Path(game) / "RPG_RT.lmt").is_file()
        stage = output_mode.picture_scan_state(game, works_dir) if rm else None
        self.has_pictures = rm and stage != "failed" and (source.is_file() or stage in ("ready", "exported"))
        self.has_picture_entries = False
        self.picture_files = {}
        self.picture_markers = {}
        self.excluded = set()
        self.busy = False
        self.readable = False
        if not source.is_file() or not Path(game).is_dir() or stage == "exported":
            return
        self.source = json.loads(source.read_text(encoding="utf-8-sig"))
        if self.output.is_file():
            self.results = json.loads(self.output.read_text(encoding="utf-8-sig"))
        self.readable = all(
            isinstance(data, dict) and all(
                name and isinstance(rows, dict) and all(isinstance(row, dict) for row in rows.values())
                for name, rows in data.items()
            )
            for data in (self.source, self.results)
        )
        if files_only or not self.readable:
            return
        self.has_picture_entries = any(row.get("picture_id") for rows in self.source.values() for row in rows.values())
        layout = Path(game)/"StringScripts"/"PictureText"/"layout.json"
        if self.has_picture_entries and layout.is_file():
            from core.engines.picture.catalog import Library
            from core.engines.rm_picture_text import picture_storage

            assets = json.loads(layout.read_text(encoding="utf-8"))["assets"]
            self.picture_files = {key:r["file"] for key,r in assets.items()}
            self.picture_markers = {key: r["inline_art"] for key, r in assets.items() if r.get("inline_art")}
            self.excluded = Library(picture_storage(Path(game), works_dir)).excluded()
        self.issues = load_paused_entries(self.output, self.results)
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
        for name, items in self.source.items():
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
            if items:
                self.labels[group] = label
                self.groups[group].extend((name, key) for key, row in items.items()
                                          if self.picture_files.get(row.get("picture_id")) not in self.excluded)

    def owner(self, pair):
        return translation_owner(self.source, pair)

    def state(self, pair):
        pair = self.owner(pair)
        name, key = pair
        result = self.results.get(name, {}).get(key, {})
        if _is_reusable_translation_result(result, self.source[name][key]):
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
        return self.results.get(name, {}).get(key, {}).get("failure_context") or ""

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
                if problems:
                    raise ValueError(problems[0][-1])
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
            self.results = results
            for pair in edits:
                self.issues.pop(pair, None)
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
