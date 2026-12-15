"""Project-owned evidence and user decisions, independent of the translation JSON."""

import json

from .layout import _validate_resource_name, graphic_files


def read_records(path):
    if not path.is_file():
        return {}
    records = json.loads(path.read_text("utf-8"))
    for filename in records:
        _validate_resource_name(filename)
    return records


def identity(record):
    return {key: record[key] for key in ("source", "grid", "frames", "numbers") if key in record}


def field_identity(region):
    return (tuple(region.get("grid", ())), region.get("frame"), region["scale"],
            region["x"], region["y"], region["width"], region["height"], region["ink"], region["text"])


def action(record, decision):
    if decision and decision["base"] != identity(record):
        return "changed"
    return decision.get("action", "")


def blocked(record, decision, translated):
    """The same guard applies to preview, ordinary import and recovery of blank translations."""
    choice = action(record, decision)
    if choice in ("keep", "external", "ignore", "changed"):
        return choice
    if record.get("issue"):
        return record["issue"]
    if record.get("suggested"):
        return "suggested"
    if any(c.get("blocking") for c in record.get("candidates", ())):
        return "partial"
    if any(k not in translated for k in decision.get("awaiting", ())):
        return "replaced"


class Library:
    def __init__(self, storage):
        self.folder = storage
        self.records = read_records(storage / "inventory.json")
        self.decisions = read_records(storage / "decisions.json")

    def include_files(self, game, names, managed):
        if not (self.folder / "inventory.json").is_file():
            stable = {actual: old for old, actual in names.items()}
            for name, _ in graphic_files(game):
                self.records[stable.get(name, name)] = {"unscanned": True}
        for name in managed:
            self.records.setdefault(name, {"unscanned": True})

    def choice(self, name):
        return action(self.records.get(name, {}), self.decisions.get(name, {}))

    def guard(self, name, translated=()):
        return blocked(self.records.get(name, {}), self.decisions.get(name, {}), translated)

    def excluded(self):
        return {name for name in self.decisions if self.choice(name) in ("keep", "ignore", "external", "changed")}

    def pending(self):
        remaining = set()
        for name, info in self.records.items():
            reason = self.guard(name)
            if reason not in ("keep", "ignore", "runtime", "single-cell") and (
                    reason or info.get("result", [""])[0] == "skip"):
                remaining.add(name)
        return remaining
