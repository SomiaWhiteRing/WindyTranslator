"""Reusable exact PictureText renders and their validation results, local to a project."""
import hashlib
import json
import logging
import sqlite3
import struct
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
    def __init__(self, project_dir, game, folder, storage, encoding, language):
        self.path = project_dir / "picture-previews.sqlite3"
        self.game = game
        self.storage = storage
        self.file_names = picture.load_picture_filenames(storage)
        self.environment = self.environment_key(game, folder, encoding, language)
        self.index = {}
        self.enabled = True
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            with closing(sqlite3.connect(self.path)) as db, db:
                db.execute("CREATE TABLE IF NOT EXISTS entries "
                           "(name TEXT PRIMARY KEY, environment BLOB, signature BLOB, issues TEXT)")
                db.execute("CREATE TABLE IF NOT EXISTS images "
                           "(name TEXT PRIMARY KEY, preview BLOB, geometry BLOB)")
                for name, signature, issues in db.execute(
                    "SELECT name, signature, issues FROM entries WHERE environment=?", (self.environment,)
                ):
                    self.index[name] = signature, json.loads(issues)
        except (OSError, sqlite3.Error, ValueError) as exc:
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
        return PicturePreviewCache.digest([3, str(game.resolve()), str(encoding), language,
                                           [(str(path), _stamp(path)) for path in dependencies]])

    @staticmethod
    def pack(image):
        rgba = image.convert("RGBA")
        return struct.pack("<II", *rgba.size) + zlib.compress(rgba.tobytes(), 1)

    @staticmethod
    def unpack(data):
        return Image.frombytes("RGBA", struct.unpack_from("<II", data), zlib.decompress(data[8:]))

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
                row = db.execute("SELECT preview, geometry, issues FROM images JOIN entries USING(name) "
                                 "WHERE name=? AND environment=? AND signature=?",
                                 (name, self.environment, signature)).fetchone()
            if row:
                preview, geometry, issues = row
                original = picture.load_image((self.storage / "original" / name).read_bytes()).convert("RGBA")
                preview = self.unpack(preview) if preview else (original if preview == b"" else None)
                return original, preview, json.loads(issues), json.loads(zlib.decompress(geometry))
        except (sqlite3.Error, ValueError, OSError, zlib.error, struct.error) as exc:
            self.disable(exc)
        return None

    def put(self, name, signature, original, preview, issues, geometry):
        if not self.enabled:
            return
        try:
            translated_pixels = b"" if preview is original else self.pack(preview) if preview is not None else None
            metadata = zlib.compress(json.dumps(geometry, ensure_ascii=False).encode("utf8"), 1)
            with closing(sqlite3.connect(self.path)) as db, db:
                db.execute("INSERT OR REPLACE INTO entries VALUES(?,?,?,?)",
                           (name, self.environment, signature, json.dumps(issues, ensure_ascii=False)))
                db.execute("INSERT OR REPLACE INTO images(name, preview, geometry) VALUES(?,?,?)",
                           (name, translated_pixels, metadata))
            self.index[name] = signature, issues
        except (sqlite3.Error, OSError) as exc:
            self.disable(exc)


def record_import_issues(game, works_dir, encoding, language, failures):
    """Keep the successful import's diagnostics available after restarting the editor."""
    from core.utils.file_system import write_json_atomic

    folder = game / "StringScripts/PictureText"
    path = folder / "import-issues.json"
    if not failures and not path.exists():
        return
    try:
        files = {}
        storage = picture.picture_storage(game, works_dir)
        file_names = picture.load_picture_filenames(storage)
        for name, (texts, fit, placements, issues) in failures.items():
            stamp = PicturePreviewCache.file_signature(game, storage, name, texts, fit, placements, file_names)
            files[name] = stamp.hex(), issues
        write_json_atomic(path, {"environment": PicturePreviewCache.environment_key(
            game, folder, encoding, language).hex(), "files": files})
    except OSError as exc:
        log.warning("无法保存图片导入诊断：%s", exc)
