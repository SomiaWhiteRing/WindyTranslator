"""Reusable exact PictureText renders and their validation results, local to a project."""
import hashlib
import json
import logging
import sqlite3
import sys
import zlib
from contextlib import closing
from pathlib import Path

from PIL import Image

from core.engines import rm_picture_text as picture
from core.engines.picture import bitmap, layout, render

log = logging.getLogger(__name__)


def _stamp(path):
    try:
        stat = path.stat()
    except FileNotFoundError:
        return None
    return stat.st_size, stat.st_mtime_ns


class PicturePreviewCache:
    def __init__(self, project_dir, game, folder, storage, encoding, language, *, file_names=None, first=None):
        self.path = project_dir / "picture-previews.sqlite3"
        self.game = game
        self.storage = storage
        self.file_names = picture.load_picture_filenames(storage) if file_names is None else file_names
        self.environment = self.environment_key(game, folder, encoding, language)
        self.index = {}
        self.enabled = True
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            with closing(sqlite3.connect(self.path)) as db, db:
                db.execute("CREATE TABLE IF NOT EXISTS entries "
                           "(name TEXT PRIMARY KEY, environment BLOB, signature BLOB, issues TEXT)")
                db.execute("CREATE TABLE IF NOT EXISTS images "
                           "(name TEXT PRIMARY KEY, preview BLOB)")
                sql = "SELECT name, signature, issues FROM entries WHERE environment=?"
                if first is None:
                    self._read_index(db, sql, (self.environment,))
                else:
                    marks = ",".join("?" for _ in first)
                    self._read_index(db, sql + f" AND name IN ({marks})", (self.environment, *first))
        except (OSError, sqlite3.Error, ValueError) as exc:
            self.disable(exc)

    def _read_index(self, db, sql, params):
        for name, signature, issues in db.execute(sql, params):
            self.index[name] = signature, json.loads(issues)

    def load_remaining(self, first):
        if not self.enabled:
            return
        try:
            with closing(sqlite3.connect(self.path)) as db:
                marks = ",".join("?" for _ in first)
                sql = f"SELECT name, signature, issues FROM entries WHERE environment=? AND name NOT IN ({marks})"
                self._read_index(db, sql, (self.environment, *first))
        except (sqlite3.Error, ValueError) as exc:
            self.disable(exc)

    @staticmethod
    def environment_key(game, folder, encoding, language):
        dependencies = [folder / "layout.json", game / "RPG_RT.ldb", game / "RPG_RT.ini",
                        game / "language/default/meta.ini"]
        dependencies.extend(sorted((game / "Font").glob("*")))
        for font_dir in sorted((game / "language").glob("*/Font")):
            dependencies.extend(sorted(font_dir.glob("*")))
            if font_dir.parent.name != "default":
                dependencies.append(font_dir.parent / "meta.ini")
        player = Path(picture.get_modules_path()) / "EasyRPG" / "Player.exe"
        if getattr(sys, "frozen", False):
            dependencies.append(Path(sys.executable))
            if player.resolve().is_relative_to(Path(sys.executable).parent.resolve()):
                dependencies.append(player)
        else:
            dependencies.extend((player, Path(__file__).with_name("picture_translation.py")))
            dependencies.extend(Path(module.__file__) for module in (picture, bitmap, layout, render))
        return PicturePreviewCache.digest([5, str(game.resolve()), str(encoding), language,
                                           [(str(path), _stamp(path)) for path in dependencies]])

    @staticmethod
    def pack(image):
        header = json.dumps([image.size, image.info.get("expanded_bounds", {})]).encode("utf8")
        return header + b"\n" + zlib.compress(image.convert("RGBA").tobytes(), 1)

    @staticmethod
    def unpack(data):
        header, pixels = data.split(b"\n", 1)
        size, bounds = json.loads(header)
        image = Image.frombytes("RGBA", tuple(size), zlib.decompress(pixels))
        image.info["expanded_bounds"] = bounds
        return image

    def disable(self, exc):
        self.enabled = False
        self.index.clear()
        log.warning("图片预览缓存不可用：%s", exc)

    @staticmethod
    def digest(value):
        payload = json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode("utf8")
        return hashlib.blake2b(payload, digest_size=16).digest()

    @staticmethod
    def file_signature(game, storage, name, texts, fit, placements, file_names=None):
        return PicturePreviewCache.digest([list(texts.items()), fit, placements, _stamp(storage / "original" / name),
                                           (file_names or {}).get(name, name),
                                           _stamp(picture.graphic_path(game, (file_names or {}).get(name, name))),
                                           _stamp(storage / "rendered.json"), _stamp(storage / "decisions.json")])

    def signature(self, name, texts, fit, placements):
        return self.file_signature(self.game, self.storage, name, texts, fit, placements, self.file_names)

    def get(self, name, signature):
        entry = self.index.get(name)
        if not self.enabled or entry is None or entry[0] != signature:
            return None
        try:
            with closing(sqlite3.connect(self.path)) as db:
                row = db.execute("SELECT preview, issues FROM images JOIN entries USING(name) "
                                 "WHERE name=? AND environment=? AND signature=?",
                                 (name, self.environment, signature)).fetchone()
            if row:
                preview, issues = row
                original = picture.load_image((self.storage / "original" / name).read_bytes()).convert("RGBA")
                preview = self.unpack(preview) if preview else (original if preview == b"" else None)
                return original, preview, json.loads(issues)
        except (sqlite3.Error, ValueError, OSError, zlib.error) as exc:
            self.disable(exc)
        return None

    def put(self, name, signature, original, preview, issues):
        if not self.enabled:
            return
        try:
            translated_pixels = b"" if preview is original else self.pack(preview) if preview is not None else None
            with closing(sqlite3.connect(self.path)) as db, db:
                db.execute("INSERT OR REPLACE INTO entries VALUES(?,?,?,?)",
                           (name, self.environment, signature, json.dumps(issues, ensure_ascii=False)))
                db.execute("INSERT OR REPLACE INTO images(name, preview) VALUES(?,?)",
                           (name, translated_pixels))
            self.index[name] = signature, issues
        except (sqlite3.Error, OSError) as exc:
            self.disable(exc)
