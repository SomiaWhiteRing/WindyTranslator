"""One-file source edits. The catalog and both script trees change as one operation."""

import json
import tempfile
from collections import defaultdict
from copy import deepcopy
from pathlib import Path

import numpy as np
from PIL import Image

from core.engines import picture_blocks
from core.engines import rm_picture_text as picture
from core.engines.picture import bitmap, layout, selection
from core.engines.picture.catalog import field_identity, identity
from core.engines.picture.joining import UNKNOWN
from core.external import easyrpg
from core.tasks.picture_scan_upgrade import _extend_catalog, _stage_picture_scripts
from core.tasks.picture_translation import _save_project_changes
from core.utils.task_control import exclusive_work


def _json(value):
    return (json.dumps(value, ensure_ascii=False) + "\n").encode("utf-8")


def source_bytes(data, name, *, checked=False):
    original = data.originals / name
    if original.is_file():
        content = original.read_bytes()
        if checked:
            picture.check_picture_base(data.game, name, content, data.rendered, data.file_names)
    else:
        if checked and (name in data.rendered or name in data.grouped):
            raise ValueError("工程缺少原图备份")
        content = picture.graphic_path(data.game, data.file_names.get(name, name)).read_bytes()
    record = data.library.records[name]
    expected = record.get("source") if original.is_file() or record.get("issue") != "decode" else None
    if checked and expected and expected != picture.picture_fingerprint(content):
        raise ValueError("原件与扫描记录不一致")
    return content


def preflight(data, restore, stop):
    """Inspect released script blocks, never unreleased drafts or the preview cache."""
    from core.tasks.picture_translation import _picture_blocks

    texts = defaultdict(list)
    if not restore:
        for path in data.scripts.rglob("*.txt"):
            if stop.is_set():
                return {}
            source = path.read_bytes()
            if b"#PictureText# " in source:
                for _, _, key, value in _picture_blocks(source.decode("utf-8-sig").splitlines(keepends=True)):
                    texts[key].append(value)
    outcomes = {}
    picture.stage_pictures(data.scripts, texts, None, data.encoding, data.language,
                           import_pictures=not restore, storage=data.storage, rendered=data.rendered,
                           file_names=data.file_names, library=data.library, outcomes=outcomes, stop=stop)
    return outcomes


def status(data, name, issues):
    record = data.library.records[name]
    choice = data.library.choice(name)
    if choice in ("keep", "ignore", "external", "changed"):
        return choice
    if record.get("issue"):
        return record["issue"]
    guard = data.library.guard(name)
    if record.get("suggested"):
        return "suggested"
    if guard == "partial":
        return "reading" if any(c.get("reason") == "reading" for c in record["candidates"]) else "partial"
    if guard == "replaced":
        return guard
    if name in issues or record.get("result", [""])[0] == "skip":
        return "error"
    keys = data.grouped.get(name, ())
    if data.unconfirmed.get(name):
        return "reading"
    if keys:
        return "translated" if all(data.values[k] != data.assets[k]["text"] for k in keys) else "fields"
    if record.get("unscanned"):
        return "unscanned"
    return "hint" if record.get("candidates") else "empty"


def scanner(data, stop=None):
    """Only explicit scan or structural edits need the game's current event index."""
    if not hasattr(data, "_scanner") or stop is not None:
        encoding = easyrpg.resolve_game_encoding(str(data.game), data.project.encoding)
        scan = picture._ProjectScan(data.game, None, encoding, data.originals, False, data.file_names,
                                    data.project.source_language, stop, None, None, preview=True)
        scan.maps = []
        scan.load_references(None, scan.maps)
        if stop is not None:
            return scan
        data._scanner = scan
    return data._scanner


def inventory(data, stop):
    """Populate a legacy library without publishing any new fields or replacing old work."""
    scan = scanner(data, stop)
    scan.scan()
    if stop.is_set():
        return
    proposed = defaultdict(dict)
    for key, region in scan.assets.items():
        proposed[region["file"]][key] = region
    records = data.library.records.copy()
    for name, info in scan.inventory.items():
        if not records.get(name, {}).get("unscanned"):
            continue
        entries = proposed[name]
        scan.filter_cells(name, entries)
        previous = set(data.grouped.get(name, ()))
        if previous - entries.keys():
            info["suggested"] = True
        for key, region in entries.items():
            if key not in previous:
                info["suggested"] = True
                info.setdefault("candidates", []).append(
                    {"box": selection.bounds(region), "text": selection.reading(region),
                     "reason": "suggested", "frame": region.get("frame")})
        records[name] = info
    if not stop.is_set():
        with exclusive_work(data.project.game, data.project.works_dir):
            _save_project_changes({data.storage / "inventory.json": _json(records)})
        data.library.records = records


def decide(data, names, choice):
    """Non-structural choices need no script rewrite, including undo."""
    with exclusive_work(data.project.game, data.project.works_dir):
        library = data.library
        decisions = library.decisions.copy()
        for name in names:
            record = library.records[name]
            old = decisions.get(name, {})
            if choice and library.choice(name) == "changed":
                raise ValueError("原件或帧已变动，请重新核对")
            if choice == "use-source":
                decisions[name] = old.copy()
                decisions[name].pop("awaiting", None)
                continue
            decisions[name] = dict(old, base=identity(record), action=choice)
            if not choice and not old.get("edited") and not old.get("next"):
                decisions.pop(name)
        _save_project_changes({library.folder / "decisions.json": _json(decisions)})
        library.decisions = decisions


class SourceEdit:
    def __init__(self, data, name):
        self.data, self.name = data, name
        self.record = data.library.records[name]
        self.decision = data.library.decisions.get(name, {})
        self.original = source_bytes(data, name, checked=True)
        self.image = picture.load_image(self.original)
        self.before = {k: r for k, r in data.assets.items() if r["file"] == name}
        self.entries = self.before.copy()
        self.atlases = list(data.atlases)
        self.rescan = False
        self.protected = list(self.decision.get("protected", ()))
        self.history = []
        self.next = max([self.decision.get("next", 0), *(int(k.rsplit("_", 1)[1])+1 for k in self.before)])

    @property
    def retired(self):
        return self.before.keys() - self.entries.keys()

    @property
    def added(self):
        return self.entries.keys() - self.before.keys()

    def _replace(self, remove, rows, *, tables=None, record=None):
        # Reuse only an unchanged physical field. Retired numbers stay reserved.
        entries = {k: r for k, r in self.entries.items() if k not in remove}
        reusable = {field_identity(r): k for k, r in self.before.items()}
        for row in rows:
            r = dict(row, file=self.name)
            if tables is not None and r["atlas"] is not None:
                table = tables[r["atlas"]]
                index = next((i for i, other in enumerate(self.atlases) if np.array_equal(other, table)), None)
                if index is None:
                    index = len(self.atlases)
                    self.atlases.append(table)
                r["atlas"] = index
            key = reusable.get(field_identity(r))
            if not key or key in entries or self.before[key].get("cell_review") != r.get("cell_review"):
                key = f"{picture_blocks.resource_id(self.name)}_{self.next}"
                self.next += 1
            r["picture_id"] = key
            if record is None and any(selection.overlaps(selection.bounds(other), selection.bounds(r))
                                      for other in entries.values()):
                raise ValueError("选区与其他译项重叠，请先选择要替换的整项")
            entries[key] = r
        automatic = record is not None
        if not automatic:
            record = self.record.copy()
            record.pop("suggested", None)
            remaining = [c for c in record.get("candidates", ()) if not any(
                selection.overlaps(c["box"], selection.bounds(r)) for r in rows
            )]
            if remaining:
                record["candidates"] = remaining
            else:
                record.pop("candidates", None)
        self.history.append((self.entries, self.record, self.rescan, self.protected))
        self.entries, self.record = entries, record
        self.rescan = automatic

    def undo(self):
        if self.history:
            self.entries, self.record, self.rescan, self.protected = self.history.pop()

    def protect(self, box):
        if any(selection.overlaps(box, selection.bounds(r)) for r in self.entries.values()):
            raise ValueError("保护区与原文字格重叠")
        record = self.record.copy()
        record["candidates"] = [c for c in record.get("candidates", ()) if not (
            box[0] <= c["box"][0] and box[1] <= c["box"][1] and box[2] >= c["box"][2] and box[3] >= c["box"][3])]
        self._replace([], [], record=record)
        self.rescan = False
        self.protected = [*self.protected, box]

    def select(self, box, *, replace=(), split=None, value=None):
        scan = scanner(self.data)
        if self.record.get("unscanned"):
            self.record = self._scan(scan)
        rows = selection.prove_selection(self.image, self.record, box, scan.tables, split=split,
                                         value=value, protected=self.protected)
        if replace:
            # Keep explicit readings on the same physical cells, including an
            # approved digit when the two halves of its sentence are joined.
            prior = sorted((self.entries[k] for k in replace), key=lambda r: (r["y"], r["x"]))
            old = "".join(selection.reading(r).replace("\n", "") for r in prior)
            current = "".join(selection.reading(r).replace("\n", "") for r in rows)
            if old != current and len(old) == len(current):
                source = iter(old)
                rows = [selection.correct(r, "".join(c if c == "\n" else next(source) for c in selection.reading(r)))
                        for r in rows]
        self._replace(replace, rows, tables=scan.tables)

    def regroup(self, keys, *, split=None):
        if len(keys) > 1 and any(self.entries[k].get("preserve_left_margin") for k in keys):
            raise ValueError("不能跨越预留栏位")
        boxes = [selection.bounds(self.entries[k]) for k in keys]
        box = [(min if i < 2 else max)(values) for i, values in enumerate(zip(*boxes, strict=True))]
        self.select(box, replace=keys, split=split)

    def correct(self, key, value):
        if isinstance(key, int):
            # Verify and correct a suggestion in one undoable edit. The
            # intermediate unresolved spelling must never become an entry.
            box = self.record["candidates"][key]["box"]
            tables = scanner(self.data).tables
            row, = selection.prove_selection(self.image, self.record, box, tables, protected=self.protected)
            self._replace([], [selection.correct(row, value)], tables=tables)
            return
        r = selection.correct(self.entries[key], value).copy()
        if r.pop("cell_review", False):
            r["cell_confirmed"] = True
            r.pop("cell_anchor", None)
        self._replace([key], [r])

    def remove(self, keys):
        self._replace(keys, [])

    def _scan(self, scan):
        scan.assets.clear()
        scan.pending.clear()
        scan.scan_file(self.name, scan.files[self.name], None)
        scan.filter_cells(self.name, scan.assets)
        record = scan.inventory[self.name]
        if record.get("issue"):
            raise ValueError("素材用途或原图无法确认")
        return record

    def suggest(self):
        scan = scanner(self.data)
        record = self._scan(scan)
        self._replace(self.entries, scan.assets.values(), tables=scan.tables, record=record)

    def cleared(self):
        """Preview only measured background, never a filled selection rectangle."""
        indexed = bitmap._indexed(self.image)
        if indexed is None:
            return self.image.convert("RGBA")
        result = indexed.copy()
        for r in self.entries.values():
            box = selection.bounds(r)
            tile = np.broadcast_to(bitmap._source_paper(r), (r["height"], r["width"]))
            scale = r["scale"]
            patch = Image.fromarray(tile.repeat(scale, axis=0).repeat(scale, axis=1))
            patch.putpalette(indexed.getpalette())
            result.paste(patch, box)
        return result.convert("RGBA")

    def _validate(self):
        data = self.data
        if not data.project.readable:
            raise ValueError("请先制作 JSON")
        if source_bytes(data, self.name, checked=True) != self.original:
            raise ValueError("原图已经变化")
        if self.record.get("issue") or self.record.get("unscanned"):
            raise ValueError("请先核对原图与帧")
        entries = deepcopy(self.entries)
        for r in entries.values():
            if self.record.get("controls") and r.get("limits") not in self.record["controls"]:
                raise ValueError("仅可修改已核对的按钮文字")
            if any(selection.overlaps(box, selection.bounds(r)) for box in self.protected):
                raise ValueError("原文触及保护区")
            if UNKNOWN in r["text"]:
                raise ValueError("请核对空方框处的原文")
            r.pop("picture_type", None)
            if len(entries) != 1:
                r["kind"] = "fixed"
        layout._verify_file_spaces(list(entries.values()), lambda: self.image)
        for key, r in entries.items():
            if key in data.placements:
                picture.checked_placement(r, data.placements[key], self.image.size)
        if entries:
            check = picture.render_asset(self.image, [(r, r["text"]) for r in entries.values()], self.atlases, {},
                                         redraw_source=True, _as_image=True)
            if check.convert("RGBA").tobytes() != self.image.convert("RGBA").tobytes():
                raise ValueError("按原文回绘与原图不一致")
        return entries

    def save(self):
        data = self.data
        with (exclusive_work(data.project.game, data.project.works_dir),
              tempfile.TemporaryDirectory(prefix=".windy-review-", dir=data.game) as tmp):
            entries = self._validate()
            changes = self._publish(entries, Path(tmp))
            _save_project_changes(changes)
        self.history.clear()

    def _publish(self, entries, stage):
        data, name = self.data, self.name
        scan = scanner(data)
        live, origin = data.scripts, data.game / "StringScripts_Origin"
        if not origin.is_dir():
            raise ValueError("缺少原始脚本")
        target = data.folder / "layout.json"
        package = json.loads(target.read_text("utf8")) if target.exists() else {"assets": {}, "picture_types": {}}
        assets = package["assets"]
        for key in self.before:
            del assets[key]
        for key, r in entries.items():
            r.pop("picture_id", None)
            assets[key] = r
        package["atlases"] = [a.tobytes().hex() for a in self.atlases]
        types = package["picture_types"]
        if len(entries) == 1:
            row, = entries.values()
            types[name] = ("banner" if row["kind"] == "banner" else "complex" if row.get("grid")
                           else layout._single_picture_type(self.image, row, row["scale"]))
        elif entries:
            types[name] = "complex"
        else:
            types.pop(name, None)
        actual = data.file_names.get(name, name)
        stem = actual.rsplit(".", 1)[0]
        aliases = [actual]
        if scan.preferred[stem.casefold()] == scan.files[name]:
            aliases.append(stem)
        path = data.folder / "blocks.json"
        blocks = json.loads(path.read_text("utf8")) if path.exists() else {}
        blocks = {alias: text for alias, text in blocks.items()
                  if alias.split("|")[0] not in aliases and not any(
                      m[2] in self.before for line in text.splitlines() if (m := picture_blocks.HEADER.fullmatch(line)))}
        by_frame = picture._picture_script_blocks(entries)
        full = {alias + suffix: "\n".join(parts) for suffix, parts in by_frame.items() for alias in aliases}
        blocks.update(full)
        placements = {k: p for k, p in data.placements.items() if k in assets}
        changes = {}
        if entries and not (data.originals / name).is_file():
            changes[data.originals / name] = self.original
        for parent in (origin, live):
            folder = parent / "PictureText"
            changes[folder / "layout.json"] = _json(package)
            changes[folder / "blocks.json"] = _json(blocks)
            if placements != data.placements:
                changes[folder / "placements.json"] = _json(placements)
        self._scripts(changes, stage, scan, full, picture.picture_type_index(package))
        self._record(changes)
        return changes

    def _scripts(self, changes, stage, scan, full, types):
        data = self.data
        retired = defaultdict(set)
        for key in self.retired:
            for name, _ in data.refs[key]:
                retired[name].add(key)
        catalog = data.project.source.copy()
        for name in retired:
            catalog[name] = {k: r for k, r in catalog[name].items() if r.get("picture_id") not in self.retired}
        new = {k for k in self.added if not self.entries[k].get("cell_review")}
        if new or retired:
            package = stage / "StringScripts" / "PictureText"
            package.mkdir(parents=True)
            # Include surviving neighbours as positional anchors for new blocks.
            (package / "blocks.json").write_bytes(_json(full))
            installs = []
            origin = data.game / "StringScripts_Origin"
            overlay = _stage_picture_scripts(data.game, stage, package, origin, data.scripts, scan.encoding,
                                             {}, scan.maps, installs, retired=retired)
            for src, dest, _ in installs:
                if src.suffix == ".txt":
                    changes[dest] = src.read_bytes()
            catalog = _extend_catalog(origin, overlay, catalog, types, affected_only=True)
        published = {row["picture_id"] for rows in catalog.values() for row in rows.values()
                     if row.get("picture_id") and not row.get("picture_ref")}
        if (new - published) or self.retired & published:
            raise ValueError("原始脚本与图片引用不一致")
        for key in self.before.keys() & self.entries.keys():
            for name, entry in data.refs[key]:
                if catalog[name][entry].get("picture_type") != types[key]:
                    catalog[name] = {**catalog[name], entry: dict(catalog[name][entry], picture_type=types[key])}
        changes[data.project.output.parent.parent / "untranslated/translation.json"] = _json(catalog)

    def _record(self, changes):
        data, name = self.data, self.name
        records = data.library.records.copy()
        records[name] = self.record.copy()
        records[name].pop("result", None)
        decisions = data.library.decisions.copy()
        drafts = dict(self.decision.get("drafts", {}))
        for key in self.retired:
            original = self.before[key]["text"]
            text = data.values.get(key)
            if text and text != original:
                drafts[key] = [original, text]
        saved = {"base": identity(self.record), "next": self.next, "edited": not self.rescan}
        if self.protected:
            saved["protected"] = self.protected
        if saved["edited"] and self.record.get("candidates"):
            saved["remaining"] = self.record["candidates"]
        if drafts:
            saved["drafts"] = drafts
        awaiting = set(self.decision.get("awaiting", ()))
        changed = [selection.bounds(self.before[k]) for k in self.retired if k in drafts or k in awaiting]
        awaiting.intersection_update(self.entries)
        awaiting.update(k for k in self.added if any(
            selection.overlaps(selection.bounds(self.entries[k]), prior) for prior in changed))
        if awaiting:
            saved["awaiting"] = sorted(awaiting)
        decisions[name] = saved
        changes[data.storage / "inventory.json"] = _json(records)
        changes[data.storage / "decisions.json"] = _json(decisions)
        for path in {data.output, data.project.output}:
            if self.retired and path.is_file():
                results = json.loads(path.read_text("utf-8-sig"))
                for key in self.retired:
                    for filename, entry in data.refs[key]:
                        results.get(filename, {}).pop(entry, None)
                changes[path] = _json(results)
