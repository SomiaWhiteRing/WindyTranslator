"""Reusable read-only inputs for the current game's picture editor."""
from collections import defaultdict
from copy import copy
from threading import Lock

from core.engines.picture.catalog import Library
from core.tasks.native_progress import indexed_layout, native, start_read


def stamp(path):
    try:
        info = path.stat()
    except FileNotFoundError:
        return None
    return info.st_mtime_ns, info.st_size


class PictureSession:
    def __init__(self):
        self.files = {}
        self.font = None

    def read(self, path, loader, *dependencies):
        version = (stamp(path), *(stamp(p) for p in dependencies))
        cached = self.files.get(path)
        if cached and cached[0] == version:
            return cached[1]
        value = loader()
        self.files[path] = version, value
        return value

    def layout(self, folder, *, prefetch=False):
        path = folder / "layout.json"
        if not path.is_file():
            return {}, []
        def load():
            if native:
                return indexed_layout(folder)
            from core.engines.picture.layout import load_layout
            return load_layout(folder)

        future = self.read(path, lambda: start_read(load))
        if not prefetch:
            return future.result()

    def library(self, storage, *, prefetch=False):
        # Review replaces the decisions mapping when the user saves changes.
        future = self.read(storage / "inventory.json", lambda: start_read(Library, storage),
                           storage / "decisions.json")
        if not prefetch:
            return copy(future.result())

    def glyphs(self, environment):
        if not self.font or self.font[0] != environment:
            self.font = environment, ({}, set(), Lock())
        return self.font[1]


def picture_references(source):
    refs = defaultdict(list)
    owners = {}
    for name, rows in source.items():
        for key, row in rows.items():
            if identifier := row.get("picture_id"):
                pair = name, key
                refs[identifier].append(pair)
                if not row.get("picture_ref"):
                    owners.setdefault(identifier, pair)
    for identifier, owner in owners.items():
        pairs = refs[identifier]
        if owner != pairs[0]:
            pairs.remove(owner)
            pairs.insert(0, owner)
    return refs


def picture_groups(assets, refs, readable):
    groups = defaultdict(list)
    for key, region in getattr(assets, "headers", assets).items():
        if not readable or key in refs:
            groups[region["file"]].append(key)
    return groups
