"""Optional Rust index. File editing still uses the original JSON records."""
import json
import os
from collections.abc import Mapping
from concurrent.futures import ThreadPoolExecutor
from functools import lru_cache

if os.environ.get("WINDY_DISABLE_RUST") == "1":
    native = None
else:
    try:
        from core import _windy_core as native
    except ImportError:
        native = None


class IndexedMapping(Mapping):
    """Only materialize the requested script, group or image region."""

    def __init__(self, keys, load, cache_size):
        self._keys = dict.fromkeys(keys)
        self._load = lru_cache(maxsize=cache_size)(load)

    def __iter__(self):
        return iter(self._keys)

    def __len__(self):
        return len(self._keys)

    def __contains__(self, key):
        return key in self._keys

    def __getitem__(self, key):
        if key not in self._keys:
            raise KeyError(key)
        return self._load(key)

    def copy(self):
        return dict(self)


def documents(catalog, results):
    return IndexedMapping(catalog.names(results), lambda name: json.loads(catalog.document(results, name)), 24)


def load_catalog(source, output):
    if native:
        try:
            catalog = native.Catalog(source, output if output.is_file() else None)
        except ValueError:
            # Older projects can contain valid JSON with nonstandard metadata.
            pass
        else:
            return catalog, documents(catalog, False), documents(catalog, True)
    return (None, json.loads(source.read_text(encoding="utf-8-sig")),
            json.loads(output.read_text(encoding="utf-8-sig")) if output.is_file() else {})


def start_read(loader, *args):
    # The path probe and the progress tab can share an in-flight file read.
    pool = ThreadPoolExecutor(max_workers=1)
    future = pool.submit(loader, *args)
    pool.shutdown(wait=False)
    return future


def indexed_layout(folder):
    import numpy as np
    from core.engines.picture.layout import _validate_resource_name

    layout = native.Layout(folder / "layout.json")
    headers = {key: dict(file=name, kind=kind, text=text, picture_type=kind_id)
               for key, name, kind, text, kind_id in layout.metadata()}
    for filename in {row["file"] for row in headers.values()}:
        _validate_resource_name(filename)
    for key, art in layout.inline_art().items():
        headers[key]["inline_art"] = json.loads(art)

    def region(key):
        row = json.loads(layout.region(key))
        row.update(picture_id=key, picture_type=headers[key]["picture_type"])
        return row

    assets = IndexedMapping(headers, region, 512)
    assets.headers = headers
    atlases = [np.frombuffer(bytes.fromhex(s), np.uint8).reshape(20, 16, 16, 3) for s in layout.atlases()]
    return assets, atlases
