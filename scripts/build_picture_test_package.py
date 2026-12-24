"""Build a PR-only, no-media package for the actual picture workflow smoke.

The executable is built by scripts/compile_desktop.py from the pinned
Windows checkout. The package includes only the six files required by the
synthetic picture workflow; it is not a distribution or update package.
"""
from pathlib import Path
import argparse
import hashlib
import json
import zipfile
from test_picture_migration_package import Package

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    source_paths = {
        "WindyTranslator.exe": ROOT / "WindyTranslator.exe",
        "_internal/build-info.json": ROOT / "build/build-info.json",
    }
    for name in Package.files:
        if name.startswith("_internal/modules/"):
            source_paths[name] = ROOT / name.removeprefix("_internal/")
    if set(source_paths) != set(Package.files):
        raise RuntimeError("unexpected picture test package file list")
    info = json.loads(source_paths["_internal/build-info.json"].read_bytes())
    manifest = {"schemaVersion": 1, "applicationBuildId": info["applicationBuildId"], "files": {}}
    with zipfile.ZipFile(args.output, "x", compression=zipfile.ZIP_DEFLATED) as archive:
        for name, path in sorted(source_paths.items()):
            if not path.is_file() or path.is_symlink():
                raise RuntimeError(f"missing genuine source build dependency: {name}")
            data = path.read_bytes()
            manifest["files"][name] = {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
            archive.writestr("WindyTranslator/" + name, data)
        archive.writestr("WindyTranslator/" + Package.manifest_name, json.dumps(manifest))
    print("Prepared the isolated picture test ZIP (not a release distribution).")


if __name__ == "__main__":
    main()
