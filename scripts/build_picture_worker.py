"""Build an optional Windows image-scan worker with a free-threaded interpreter.

Install PyInstaller, NumPy and Pillow into an isolated free-threaded environment,
then run this script with that environment's python.exe. Keep the generated
worker separate from the standard package unless that package's size is tested.
"""

import argparse
import os
from pathlib import Path
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("build_directory", type=Path)
    args = parser.parse_args()
    if os.name != "nt" or getattr(sys, "_is_gil_enabled", lambda: True)():
        parser.error("use a free-threaded Python on Windows")
    project = Path(__file__).resolve().parents[1]
    output = args.build_directory.resolve()
    output.mkdir(parents=True, exist_ok=True)
    excludes = (
        "tkinter", "ahocorasick", "win32api", "PIL.AvifImagePlugin",
        "PIL._avif",
    )
    status = subprocess.call([
        sys.executable, "-m", "PyInstaller", "--noconfirm", "--noupx", "--onedir",
        "--name", "WindyPictureWorker", "--paths", str(project),
        "--specpath", str(output), "--workpath", str(output / "build"),
        "--distpath", str(output / "dist"),
        *(arg for name in excludes for arg in ("--exclude-module", name)),
        str(project / "core" / "tasks" / "picture_scan_worker.py"),
    ], cwd=project)
    if status == 0:
        (output / "dist" / "WindyPictureWorker" / "dialogue-regions-v1").touch()
    return status


if __name__ == "__main__":
    raise SystemExit(main())
