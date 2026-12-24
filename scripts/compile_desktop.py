"""Compile the native Rust desktop and backend for a source checkout or CI."""

import filecmp
import json
import os
import shutil
import stat
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "native/desktop/Cargo.toml"
TARGET = ROOT / "build/windy-desktop"
EXE = ROOT / "WindyTranslator.exe"
STAMP = TARGET / "launcher-inputs.json"


def _inputs():
    files = [ROOT / "RELEASE.md", ROOT / "assets/icon.ico", ROOT / "native/backend/defaults.json",
             ROOT / "scripts/compile_desktop.py", ROOT / "scripts/native_build_environment.py"]
    for name in ("desktop", "backend", "project_index"):
        crate = ROOT / "native" / name
        files.extend(crate.glob("Cargo.*"))
        files.extend(crate.glob("*.rs"))
        for folder in ("src", "ui"):
            files.extend((crate / folder).rglob("*"))
    files.extend((ROOT / ".cargo").glob("config*"))
    files.extend(ROOT.glob("rust-toolchain*"))
    inputs = {}
    for path in files:
        info = path.stat()
        if stat.S_ISREG(info.st_mode):
            inputs[str(path.relative_to(ROOT))] = [info.st_mtime_ns, info.st_size]
    return inputs


def _environment():
    env = dict(os.environ, CARGO_TARGET_DIR=str(TARGET))
    env.setdefault("CARGO_BUILD_JOBS", "4")
    if os.name == "nt":
        # Bundled FreeType's published MSVC source requires the locked
        # registry zlib headers, including ordinary desktop builds.
        if __package__:
            from .native_build_environment import windows_overrides
        else:
            from native_build_environment import windows_overrides
        env.update(windows_overrides(env))
    return env


def build_desktop(*, force=False):
    inputs = _inputs()
    if not force and EXE.is_file() and STAMP.is_file():
        try:
            previous = json.loads(STAMP.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            previous = None
        if previous == [EXE.stat().st_mtime_ns, inputs]:
            return EXE

    if not shutil.which("cargo"):
        raise SystemExit("未找到 Cargo，请安装 Rust 工具链并确认 cargo 在 PATH 中。")
    subprocess.run(
        ["cargo", "build", "--release", "--locked", "--manifest-path", MANIFEST],
        cwd=ROOT,
        env=_environment(),
        check=True,
    )
    binary = TARGET / "release" / EXE.name
    if not EXE.is_file() or not filecmp.cmp(binary, EXE, shallow=False):
        with tempfile.TemporaryDirectory(dir=TARGET) as staging:
            candidate = Path(staging) / EXE.name
            shutil.copyfile(binary, candidate)
            candidate.replace(EXE)
    STAMP.write_text(json.dumps([EXE.stat().st_mtime_ns, inputs]), encoding="utf-8")
    return EXE


def main():
    print(build_desktop(force=True))

    metadata = json.loads(
        subprocess.check_output(
            [
                "cargo",
                "metadata",
                "--locked",
                "--format-version",
                "1",
                "--manifest-path",
                MANIFEST,
                "--filter-platform",
                "x86_64-pc-windows-msvc",
            ],
            cwd=ROOT,
            env=_environment(),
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
    with (TARGET / "desktop-licenses.txt").open("w", encoding="utf-8") as out:
        out.write("Made with Slint — https://slint.dev/\n\n")
        for body, names in licenses.items():
            out.write("\n".join(names) + "\n\n" + body + "\n\n")


if __name__ == "__main__":
    main()
