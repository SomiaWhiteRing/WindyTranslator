"""Generate and verify the immutable distribution file list after packaging."""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import tempfile
import zipfile

MANIFEST = "package-files.json"
PROGRAM = "WindyTranslator.exe"
HELPER = "WindyUpdater.exe"
HELPER_PATH = "_internal/" + HELPER
MAX_UNPACKED = 2 * 1024**3
MAX_FILES = 40000
MAX_MANIFEST = 8 * 1024**2


class InstallError(Exception):
    pass


def digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_json(path, value):
    path = Path(path)
    temporary = path.with_suffix(path.suffix + ".tmp")
    with temporary.open("w", encoding="utf-8") as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2)
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temporary, path)


def read_json(path, limit=MAX_MANIFEST):
    with Path(path).open("rb") as stream:
        value = stream.read(limit + 1)
    if len(value) > limit:
        raise InstallError("更新信息过大，请重新下载安装包。")
    return json.loads(value)


def safe_name(name):
    if not isinstance(name, str) or not name or "\\" in name:
        raise InstallError("安装包包含无效路径。")
    parts = name.split("/")
    if any(not part or part in (".", "..") or part.endswith((" ", "."))
           or re.search(r'[<>:"|?*\x00-\x1f]', part)
           or re.match(r"(?i)^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\.|$)", part) for part in parts):
        raise InstallError("安装包包含不安全的路径。")
    return name


def managed_name(name):
    safe_name(name)
    if name not in (PROGRAM, HELPER, MANIFEST) and not name.startswith(("_internal/", "tools/")):
        raise InstallError("安装包包含程序范围之外的文件。")
    return name


def contained(root, name):
    root = Path(root).resolve()
    path = root.joinpath(*PurePosixPath(safe_name(name)).parts)
    current = root
    for part in path.relative_to(root).parts:
        current = current / part
        if current.exists() or current.is_symlink():
            flags = current.lstat()
            if stat.S_ISLNK(flags.st_mode) or getattr(flags, "st_file_attributes", 0) & 0x400:
                raise InstallError("更新目录包含链接，请移至普通文件夹后重试。")
    if not path.resolve().is_relative_to(root):
        raise InstallError("更新路径超出程序目录。")
    return path


def load_manifest(root):
    data = read_json(contained(root, MANIFEST))
    files = data.get("files")
    if data.get("schemaVersion") != 1 or not isinstance(files, dict) or not 0 < len(files) <= MAX_FILES:
        raise InstallError("当前安装包缺少自动更新信息，请先手动安装完整新版。")
    seen = set()
    total = 0
    for name, item in files.items():
        managed_name(name)
        if name == MANIFEST or name.casefold() in seen or not isinstance(item, dict):
            raise InstallError("安装包文件清单无效。")
        seen.add(name.casefold())
        if type(item.get("size")) is not int or item["size"] < 0 or not re.fullmatch(r"[0-9a-f]{64}", str(item.get("sha256", ""))):
            raise InstallError("安装包文件校验信息无效。")
        total += item["size"]
    for name in files:
        parents = PurePosixPath(name).parents
        if any(str(parent).casefold() in seen for parent in parents if str(parent) != "."):
            raise InstallError("安装包文件与目录冲突。")
    if (total > MAX_UNPACKED or not {PROGRAM, "_internal/build-info.json"}.issubset(files)
            or not any(name in files for name in (HELPER_PATH, HELPER))):
        raise InstallError("安装包文件不完整或过大。")
    build = read_json(contained(root, "_internal/build-info.json"), 16384)
    if build.get("autoUpdateProtocol") != 1 or data.get("applicationBuildId") != build.get("applicationBuildId"):
        raise InstallError("此安装包不支持自动更新，请先手动安装完整新版。")
    return data


def verify_file(path, name, expected_hash, size=None):
    if not path.is_file() or (size is not None and path.stat().st_size != size) or digest(path) != expected_hash:
        raise InstallError(f"文件已修改或不完整：{name}。请保留修改后重新安装完整包。")


def verify_files(root, manifest):
    for name, info in manifest["files"].items():
        verify_file(contained(root, name), name, info["sha256"], info["size"])


def package_entries(archive):
    entries = archive.infolist()
    if len(entries) > MAX_FILES * 2:
        raise InstallError("更新包文件数量过多。")
    seen, files, total = set(), [], 0
    for entry in entries:
        # PowerShell Compress-Archive may use backslashes; normalize before validation.
        name = entry.filename.replace("\\", "/").rstrip("/")
        safe_name(name)
        if not name.startswith("WindyTranslator/") and name != "WindyTranslator":
            raise InstallError("请选择 WindyTranslator 完整发行 ZIP。")
        if name.casefold() in seen:
            raise InstallError("更新包包含重复文件。")
        seen.add(name.casefold())
        mode = entry.external_attr >> 16
        if stat.S_IFMT(mode) not in (0, stat.S_IFREG, stat.S_IFDIR) or entry.flag_bits & 1:
            raise InstallError("更新包包含链接或加密文件。")
        if entry.is_dir() or entry.filename.endswith("\\"):
            continue
        relative = managed_name(name.removeprefix("WindyTranslator/"))
        total += entry.file_size
        if total > MAX_UNPACKED or entry.file_size > MAX_UNPACKED:
            raise InstallError("更新包解压后过大。")
        files.append((entry, relative))
    return files, total


def extract_package(package_path, staged, build_id, progress):
    with zipfile.ZipFile(package_path) as archive:
        files, total = package_entries(archive)
        if shutil.disk_usage(staged.parent).free < total * 2 + 128 * 1024**2:
            raise InstallError("磁盘空间不足，请清理空间后重试。")
        done = 0
        for entry, name in files:
            target = contained(staged, name)
            target.parent.mkdir(parents=True, exist_ok=True)
            written = 0
            with archive.open(entry) as source, target.open("xb") as output:
                while chunk := source.read(256 * 1024):
                    written += len(chunk)
                    if written > entry.file_size:
                        raise InstallError("更新包文件长度不符。")
                    output.write(chunk)
                    done += len(chunk)
                    progress(90 + min(7, 7 * done / max(total, 1)), "正在准备新版…")
            if written != entry.file_size:
                raise InstallError("更新包文件不完整。")
    new = load_manifest(staged)
    if new["applicationBuildId"] != build_id or {name for _, name in files} != set(new["files"]) | {MANIFEST}:
        raise InstallError("更新包与网站发布的版本不一致。")
    verify_files(staged, new)
    return new


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", type=Path)
    parser.add_argument("--verify-zip", action="store_true")
    args = parser.parse_args()
    root = args.path.resolve()
    if args.verify_zip:
        if not 0 < root.stat().st_size <= 95_000_000:
            raise ValueError("Distribution must not exceed 95,000,000 bytes")
        with zipfile.ZipFile(root) as archive:
            entry = archive.getinfo("WindyTranslator/_internal/build-info.json")
            if entry.file_size > 16384:
                raise ValueError("Build metadata is too large")
            build_id = json.loads(archive.read(entry))["applicationBuildId"]
        with tempfile.TemporaryDirectory(prefix="windy-package-verify-") as temporary:
            staged = Path(temporary) / "staged"
            staged.mkdir()
            extract_package(root, staged, build_id, lambda *_: None)
        print(f"Verified distribution ZIP: {root.stat().st_size} bytes")
        return
    if not (root / HELPER_PATH).is_file() or (root / HELPER).exists():
        raise ValueError(f"Updater must be packaged only at {HELPER_PATH}")
    build = json.loads((root / "_internal/build-info.json").read_text(encoding="utf-8"))
    files = {}
    for path in sorted(root.rglob("*")):
        if path.is_symlink():
            raise ValueError(f"Package contains a link: {path}")
        if path.is_file() and path.relative_to(root).as_posix() != MANIFEST:
            name = managed_name(path.relative_to(root).as_posix())
            files[name] = {"size": path.stat().st_size, "sha256": digest(path)}
    write_json(root / MANIFEST, {"schemaVersion": 1, "applicationBuildId": build["applicationBuildId"], "files": files})
    verify_files(root, load_manifest(root))
    print(f"Verified {len(files)} distribution files")


if __name__ == "__main__":
    main()
