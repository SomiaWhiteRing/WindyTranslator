"""Compile the Rust desktop and PyO3 index for a source checkout or CI."""

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path


def main():
    root = Path(__file__).resolve().parents[1]
    manifest = root / "native/desktop/Cargo.toml"
    target = root / "build/windy-desktop"
    env = dict(os.environ, CARGO_TARGET_DIR=str(target))
    env.setdefault("CARGO_BUILD_JOBS", "4")
    subprocess.run(
        [sys.executable, root / "scripts/compile_windy_core.py"], cwd=root, check=True
    )
    subprocess.run(
        ["cargo", "build", "--release", "--locked", "--manifest-path", manifest],
        cwd=root,
        env=env,
        check=True,
    )
    exe = "WindyTranslator.exe"
    binary = target / "release" / exe
    shutil.copyfile(binary, root / exe)
    print(root / exe)

    metadata = json.loads(
        subprocess.check_output(
            [
                "cargo",
                "metadata",
                "--locked",
                "--format-version",
                "1",
                "--manifest-path",
                manifest,
                "--filter-platform",
                "x86_64-pc-windows-msvc",
            ],
            cwd=root,
            env=env,
        )
    )
    licenses = {}
    for package in metadata["packages"]:
        if not package["source"]:
            continue
        directory = Path(package["manifest_path"]).parent
        label = f"{package['name']} {package['version']}  {package['license'] or ''}"
        files = [
            p
            for p in directory.iterdir()
            if p.is_file()
            and p.name.upper().startswith(("LICENSE", "COPYING", "NOTICE", "COPYRIGHT"))
        ]
        if not files:
            licenses.setdefault(package["repository"] or package["source"], []).append(
                label
            )
        for path in sorted(files):
            body = path.read_text(encoding="utf-8", errors="replace").strip()
            licenses.setdefault(body, []).append(label)
    with (target / "desktop-licenses.txt").open("w", encoding="utf-8") as out:
        out.write("Made with Slint — https://slint.dev/\n\n")
        for body, names in licenses.items():
            out.write("\n".join(names) + "\n\n" + body + "\n\n")


if __name__ == "__main__":
    main()
