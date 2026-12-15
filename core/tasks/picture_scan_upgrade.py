"""Add PictureText to existing RM200x work without re-exporting its edited prose."""

import io
import json
import os
import re
import shutil
import tempfile
from collections import Counter, defaultdict
from dataclasses import dataclass, field
from pathlib import Path

from core.engines import picture_blocks
from core.error_reports import PictureDiagnostics
from core.external import easyrpg, rpgrewriter
from core.tasks.json_creation import _extract_strings_from_file
from core.tasks.json_release import _extract_marker_type, _is_multiline_block_marker
from core.utils import output_mode
from core.utils.file_system import write_json_atomic

_EVENT = re.compile(r"^\*{3,}(?:Event|Troop|Common|Entry)\s*(\d+)\*{3,}", re.IGNORECASE)
_PAGE = re.compile(r"^[-=]{3,}Page\s*(\d+)[-=]{3,}", re.IGNORECASE)


def needs_scan(game, works_dir):
    game = Path(game)
    if output_mode.picture_scan_state(game, works_dir) != "legacy":
        return False
    work = output_mode.project_settings_path(game, works_dir).parent
    return (
        (work / "untranslated" / "translation.json").is_file()
        or any((work / "translated").glob("*.json"))
        or any((game / "StringScripts_Origin").rglob("*.txt"))
        or any((game / "StringScripts").rglob("*.txt"))
    )


@dataclass
class _Section:
    header: str = ""
    start: int = 0
    end: int = 0
    spans: dict = field(default_factory=dict)


def _sections(lines):
    """Identify script positions by event, page and occurrence of each command type."""
    event = 0
    current = _Section()
    sections = {(0, 0): current}
    counts = Counter()
    i = 0
    while i < len(lines):
        line = lines[i].rstrip("\r\n")
        ev, pg = _EVENT.match(line), _PAGE.match(line)
        if ev or pg:
            current.end = i
            if ev:
                event = int(ev[1])
            current = _Section(line, i)
            sections[event, int(pg[1]) if pg else 0] = current
            counts.clear()
            i += 1
            continue
        start = i
        tag = _extract_marker_type(line)
        if tag == "PictureText":
            identifier, _, i = picture_blocks.read_block(lines, i)
            kind = ("picture", identifier)
        elif tag:
            kind = ("field", tag)
            i += 1
            if tag == "Choice" or _is_multiline_block_marker(tag):
                while i < len(lines) and lines[i].strip() != "##":
                    i += 1
            i = min(i + 1, len(lines))
        elif line.lstrip().startswith("{{"):
            kind = ("detail", line.partition(":")[0])
            i += 1
        else:
            i += 1
            continue
        counts[kind] += 1
        current.spans[(*kind, counts[kind])] = (start, i)
    current.end = len(lines)
    return sections


def _insert_blocks(path, source, fresh_lines, fresh):
    raw = source.read_bytes() if source.is_file() else b""
    codec = "utf-8-sig" if raw.startswith(b"\xef\xbb\xbf") else "utf-8"
    lines = io.StringIO(raw.decode(codec), newline="").readlines()
    old = _sections(lines)
    events = {event for event, _ in old}
    insertions = defaultdict(list)
    newline = "\r\n" if b"\r\n" in raw else "\n"
    for address, section in fresh.items():
        event, page = address
        target = old.get(address)
        spans = target.spans if target else {}
        if not any(key[0] == "picture" and key not in spans for key in section.spans):
            continue
        end = (
            target.end
            if target
            else next(
                (other.start for pos, other in old.items() if pos > address), len(lines)
            )
        )
        if event not in events:
            insertions[end].append(fresh[event, 0].header + newline)
            events.add(event)
        if page and not target:
            insertions[end].append(section.header + newline)
        # Match the following command by its structural address. Body strings can
        # differ entirely between the original snapshot and released scripts.
        following = end
        missing = []
        for key, (first, last) in reversed(section.spans.items()):
            if key in spans:
                following = spans[key][0]
                while following > 0 and lines[following - 1].startswith("//"):
                    following -= 1
            elif key[0] == "picture":
                block = newline.join(s.rstrip("\r\n") for s in fresh_lines[first:last])
                missing.append((following, block + newline + newline))
        for at, block in reversed(missing):
            insertions[at].append(block)
    if insertions:
        for at in sorted(insertions, reverse=True):
            prefix = newline if at and not lines[at - 1].endswith(("\n", "\r")) else ""
            lines[at:at] = [prefix + "".join(insertions[at])]
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes("".join(lines).encode(codec))


def _extend_catalog(origin, overlay, existing, types, *, affected_only=False):
    catalog = {} if existing is None else dict(existing)
    owners = {
        row["picture_id"]: [name, key]
        for name, rows in catalog.items()
        for key, row in rows.items()
        if row.get("picture_id") and not row.get("picture_ref")
    }
    scripts = {
        p.relative_to(root): p
        for root in ((overlay,) if affected_only else (origin, overlay))
        for p in root.rglob("*.txt")
    }
    for relative in sorted(scripts, key=lambda path: (path.parts[:-1], path.name)):
        script = scripts[relative]
        if existing is not None and not affected_only and b"#PictureText# " not in script.read_bytes():
            continue
        name = str(relative)
        previous = catalog.get(name, {})
        extracted = _extract_strings_from_file(str(script))
        additions = defaultdict(list)
        following = None
        # Keep the order and values of all existing JSON entries, including
        # user-added rows absent from this version of the game.
        for key in reversed(extracted):
            if key in previous:
                following = key
            elif existing is None or extracted[key].get("picture_id"):
                additions[following].append(key)
        for key, row in extracted.items():
            if ident := row.get("picture_id"):
                owner = owners.setdefault(ident, [name, key])
                row = {**previous.get(key, {}), **row, "picture_type": types[ident]}
                if owner == [name, key]:
                    row.pop("picture_ref", None)
                else:
                    row["picture_ref"] = owner
                extracted[key] = row
            elif key in previous:
                row = dict(previous[key])
                if "source_positions" in extracted[key]:
                    row["source_positions"] = extracted[key]["source_positions"]
                extracted[key] = row
        merged = {}
        for key, row in previous.items():
            for added in reversed(additions[key]):
                merged[added] = extracted[added]
            merged[key] = extracted.get(key, row)
        for added in reversed(additions[None]):
            merged[added] = extracted[added]
        if merged:
            catalog[name] = merged
    return catalog

def _stage_picture_scripts(game, stage, package, origin, live, encoding, export_scope, map_references, installs,
                           *, retired=None):
    fresh = package.parent
    selected_maps = None
    if map_references:
        blocks = json.loads((package / "blocks.json").read_text(encoding="utf-8"))
        resources = {key.partition("|")[0].casefold() for key in blocks}
        selected_maps = {
            name.casefold()
            for resource, maps in map_references[0].items()
            if resource.casefold() in resources
            for name in maps
        }
    for item in game.iterdir():
        suffix = item.suffix.lower()
        if not item.is_file() or suffix not in {".lmt", ".lmu", ".ldb"}:
            continue
        if suffix == ".lmu" and selected_maps is not None and item.name.casefold() not in selected_maps:
            continue
        shutil.copyfile(item, stage / item.name)
    for name in ("input.txt", "UserSettings.txt"):
        if (game / name).is_file():
            shutil.copyfile(game / name, stage / name)
    code, _, error = rpgrewriter.export_text_command(
        str(stage / "RPG_RT.lmt"), encoding, export_scope, picture_index=package / "blocks.json"
    )
    if code:
        raise RuntimeError(error or f"RPGRewriter 导出失败 ({code})")
    overlays = []
    for target in (origin, live):
        overlay = stage / (target.name + ".merged")
        if target == live and not any(live.rglob("*.txt")):
            shutil.copytree(origin, overlay, ignore=picture_blocks.script_metadata_only)
        if retired:
            from core.tasks.picture_translation import _rewrite_picture_blocks

            for name, identifiers in retired.items():
                dest = overlay / name
                raw = (dest if dest.is_file() else target / name).read_bytes()
                codec = "utf-8-sig" if raw.startswith(b"\xef\xbb\xbf") else "utf-8"
                output = _rewrite_picture_blocks(raw.decode(codec), dict.fromkeys(identifiers))
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(output.encode(codec))
        overlays.append(overlay)
    for candidate in package.rglob("*"):
        if not candidate.is_file() or candidate.suffix == ".txt":
            continue
        relative = candidate.relative_to(fresh)
        for overlay, target in zip(overlays, (origin, live)):
            path = target / relative
            if (
                not path.is_file()
                or path.read_bytes() != candidate.read_bytes()
            ):
                dest = overlay / relative
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(candidate, dest)
    for script in fresh.rglob("*.txt"):
        raw = script.read_bytes()
        if b"#PictureText# " in raw:
            lines = io.StringIO(raw.decode("utf-8-sig"), newline="").readlines()
            sections = _sections(lines)
            relative = script.relative_to(fresh)
            for overlay, target in zip(overlays, (origin, live)):
                dest = overlay / relative
                _insert_blocks(
                    dest,
                    dest if dest.exists() else target / relative,
                    lines,
                    sections,
                )
    for overlay, target in zip(overlays, (origin, live)):
        for staged in overlay.rglob("*"):
            if staged.is_file():
                relative = staged.relative_to(overlay)
                installs.append(
                    (
                        staged,
                        target / relative,
                        stage / (target.name + ".previous") / relative,
                    )
                )
    return overlays[0]


def upgrade(game_path, works_dir, source_encoding, export_scope, message_queue, *, source_language="日语"):
    """Caller holds the normal game/work lock. Publish the flag last."""
    game = Path(game_path)
    if not needs_scan(game, works_dir):
        return True
    from core.engines import rm_picture_text

    work = output_mode.project_settings_path(game, works_dir).parent
    storage = rm_picture_text.picture_storage(game, works_dir)
    originals = storage / "original"
    file_names = rm_picture_text.load_picture_filenames(storage)
    source_json = work / "untranslated" / "translation.json"
    live, origin = game / "StringScripts", game / "StringScripts_Origin"
    if not any(origin.rglob("*.txt")):
        raise ValueError("缺少 StringScripts_Origin 原文脚本，已停止补扫；请先恢复原文备份。")
    encoding = easyrpg.resolve_game_encoding(str(game), source_encoding)
    message_queue.put(("status", "正在为旧工程补扫图片文字…"))
    work.mkdir(parents=True, exist_ok=True)
    with (
        tempfile.TemporaryDirectory(prefix=".windy-picture-scan-", dir=game) as temp,
        tempfile.TemporaryDirectory(prefix=".picture-scan-", dir=work) as json_temp,
    ):
        stage = Path(temp)
        fresh = stage / "StringScripts"
        package = fresh / "PictureText"
        types = {}
        installs = []
        stop = getattr(message_queue, "stop_event", None)
        # Keep recognition records; the original pixels stay in Works.
        for baseline in (origin, live):
            prior = baseline / "PictureText"
            path = prior / "layout.json"
            if not path.is_file():
                continue
            package.mkdir(parents=True, exist_ok=True)
            for metadata in prior.glob("*.json"):
                if metadata.is_file() and metadata.name != "editor.json":
                    shutil.copyfile(metadata, package / metadata.name)
            break
        # On a clean 12.4 project, failed recognition or publication must not
        # leave a batch of original images with no matching layout in Works.
        scan_originals = originals if (package / "layout.json").is_file() else Path(json_temp) / "original"
        map_references = []
        with PictureDiagnostics("rescan", message_queue) as diagnostics:
            from core.tasks.picture_scan_worker import try_prepare

            assisted = scan_originals != originals and try_prepare(
                game, package, encoding, originals=scan_originals, file_names=file_names,
                source_language=source_language, stop=stop, message_queue=message_queue,
                diagnostics=diagnostics, map_references=map_references, staging=Path(json_temp),
            )
            if not assisted:
                rm_picture_text.prepare(
                    game, package, encoding, originals=scan_originals, extend=True, stop_event=stop,
                    inventory_path=Path(json_temp) / "pictures.json",
                    file_names=file_names,
                    report_status=lambda text: message_queue.put(("status", text)),
                    on_issue=diagnostics.record, source_language=source_language,
                    map_references=map_references,
                )
        if stop is not None and stop.is_set():
            return False
        message_queue.put(("status", "正在更新工程…"))
        installs.append((Path(json_temp) / "pictures.json", storage / "inventory.json",
                         Path(json_temp) / "previous-inventory.json"))
        if (package / "layout.json").is_file():
            path = package / "layout.json"
            layout = json.loads(path.read_text(encoding="utf-8"))
            types = rm_picture_text.picture_type_index(layout)
            if scan_originals != originals:
                for image in scan_originals.rglob("*"):
                    if image.is_file():
                        relative = image.relative_to(scan_originals)
                        target = originals / relative
                        if target.is_file():
                            if target.read_bytes() != image.read_bytes():
                                raise ValueError(f"{relative}：图片与 Works 原图备份不一致")
                        else:
                            installs.append((image, target, Path(json_temp) / "previous-original" / relative))
            origin_overlay = _stage_picture_scripts(
                game, stage, package, origin, live, encoding, export_scope, map_references, installs
            )
            if source_json.exists() or any((work / "translated").glob("*.json")):
                old = (
                    json.loads(source_json.read_text(encoding="utf-8-sig"))
                    if source_json.exists()
                    else None
                )
                new = _extend_catalog(origin, origin_overlay, old, types)
                if (
                    new != old
                    or (
                        old is not None
                        and any(
                            list(rows) != list(old.get(name, {}))
                            for name, rows in new.items()
                        )
                    )
                ):
                    generated = Path(json_temp) / "new.json"
                    write_json_atomic(generated, new)
                    installs.append(
                        (generated, source_json, Path(json_temp) / "old.json")
                    )
        count = len(types)
        if stop is not None and stop.is_set():
            return False
        installed = []
        created_dirs = set()
        try:
            for staged, target, backup in installs:
                for directory in target.parents:
                    if directory.is_dir():
                        break
                    created_dirs.add(directory)
                target.parent.mkdir(parents=True, exist_ok=True)
                if target.exists():
                    backup.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(target, backup)
                os.replace(staged, target)
                installed.append((staged, target, backup))
            output_mode.record_picture_scan_locked(game, works_dir, encoding, True)
        except Exception:
            for staged, target, backup in reversed(installed):
                if backup.exists():
                    os.replace(backup, target)
                else:
                    os.replace(target, staged)
            for directory in sorted(
                created_dirs, key=lambda path: len(path.parts), reverse=True
            ):
                directory.rmdir()
            raise
    message = f"旧工程图片文字扫描完成，共 {count} 个文字区域。"
    message_queue.put(("success", message))
    message_queue.put(("status", message))
    return True
