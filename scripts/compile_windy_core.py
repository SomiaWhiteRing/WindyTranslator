"""Compile the PyO3 extension for the interpreter running this script."""
import json
import os
import shutil
import subprocess
import sys
import sysconfig
from pathlib import Path


def main():
    root = Path(__file__).resolve().parents[1]
    target = root / "build" / "windy-core"
    subprocess.run(
        ["cargo", "build", "--locked", "--release", "--manifest-path", "native/windy_core/Cargo.toml"],
        cwd=root, check=True, env=dict(os.environ, PYO3_PYTHON=sys.executable, CARGO_TARGET_DIR=str(target)),
    )
    library = {"win32": "_windy_core.dll", "darwin": "lib_windy_core.dylib"}.get(sys.platform, "lib_windy_core.so")
    extension = root / "core" / ("_windy_core" + sysconfig.get_config_var("EXT_SUFFIX"))
    shutil.copyfile(target / "release" / library, extension)
    print(extension)

    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--manifest-path", "native/windy_core/Cargo.toml"],
        cwd=root,
    ))
    notices = {}
    for package in metadata["packages"]:
        if not package["source"]:
            continue
        paths = sorted(Path(package["manifest_path"]).parent.glob("LICENSE*"))
        if not paths:
            raise RuntimeError(f"Missing license for {package['name']}")
        for path in paths:
            text = path.read_text(encoding="utf-8").strip()
            notices.setdefault(text, []).append(f"{package['name']} {package['version']}")
    with (target / "windy-core-licenses.txt").open("w", encoding="utf-8") as stream:
        for text, packages in notices.items():
            stream.write(", ".join(packages) + "\n\n" + text + "\n\n")


if __name__ == "__main__":
    main()
