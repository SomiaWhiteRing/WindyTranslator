"""Stage a private, relocatable Windows Tk runtime for the two bundled scripts."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "build"
DEST = BUILD / "tool-python"
BASE = Path(sys.base_prefix)
EXTENSIONS = (
    "_asyncio", "_bz2", "_ctypes", "_decimal", "_elementtree", "_hashlib", "_lzma",
    "_multiprocessing", "_overlapped", "_queue", "_socket", "_sqlite3", "_ssl", "_zoneinfo",
    "_tkinter", "_uuid", "pyexpat", "select", "unicodedata",
)
# Pure Python packages are loaded directly from the stdlib archive. Do not
# include the build machine's site-packages, venv, package manager or tests.
LIBRARIES = (
    "asyncio", "collections", "concurrent", "ctypes", "email", "encodings",
    "html", "http", "importlib", "json", "logging", "re", "tkinter",
    "multiprocessing", "sqlite3", "urllib", "xml", "xmlrpc", "zoneinfo",
)


def vc_runtime():
    """Use the DLLs from CPython or the x64 Visual C++ redistributable."""
    names = ("vcruntime140.dll", "vcruntime140_1.dll")
    if all((BASE / name).is_file() for name in names):
        return [BASE / name for name in names]
    for key in ("ProgramFiles", "ProgramFiles(x86)"):
        vs = Path(os.environ[key]) / "Microsoft Visual Studio"
        folders = vs.glob("*/*/VC/Redist/MSVC/*/x64/Microsoft.VC*.CRT")
        for folder in sorted(folders, reverse=True):
            if all((folder / name).is_file() for name in names):
                return [folder / name for name in names]
    raise FileNotFoundError("Missing x64 Visual C++ redistributable")


def add_sources(archive, root, package):
    for file in sorted((root / package).rglob("*.py")):
        if not {"test", "tests"} & set(file.relative_to(root).parts):
            archive.write(file, file.relative_to(root))


def prepare(runtime, dependencies):
    dlls = BASE / "DLLs"
    for file in (
        BASE / "python.exe", BASE / "python311.dll", BASE / "LICENSE.txt",
        *vc_runtime(), dlls / "tcl86t.dll", dlls / "tk86t.dll",
        dlls / "libffi-8.dll", dlls / "libcrypto-3.dll", dlls / "libssl-3.dll", dlls / "sqlite3.dll",
        *(dlls / f"{name}.pyd" for name in EXTENSIONS),
    ):
        shutil.copyfile(file, runtime / file.name)
    for name in ("tcl8", "tcl8.6", "tk8.6"):
        shutil.copytree(BASE / "tcl" / name, runtime / "tcl" / name,
                        ignore=shutil.ignore_patterns("demos"))
    for file in dependencies.glob("*.dist-info/LICEN*"):
        shutil.copyfile(file, runtime / f"{file.parent.stem}-{file.name}")

    lib = BASE / "Lib"
    with zipfile.ZipFile(runtime / "python311.zip", "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for file in sorted(lib.glob("*.py")):
            if not file.name.startswith(("test_", "antigravity", "this.")):
                archive.write(file, file.name)
        for name in LIBRARIES:
            add_sources(archive, lib, name)
        for name in ("openpyxl", "et_xmlfile"):
            add_sources(archive, dependencies, name)
    (runtime / "python311._pth").write_text("python311.zip\n.\n", encoding="ascii")
    shutil.copyfile(ROOT / "scripts/tool_python_entry.py", runtime / "launch.py")


def main():
    if sys.platform != "win32" or sys.version_info[:2] != (3, 11) or sys.maxsize <= 2**32:
        raise SystemExit("Use Windows x64 CPython 3.11 with Tcl/Tk.")
    BUILD.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=BUILD) as temp:
        dependencies = Path(temp) / "packages"
        subprocess.run([
            sys.executable, "-m", "pip", "install", "--disable-pip-version-check",
            "--no-compile", "--only-binary=:all:", "--no-deps", "--target", dependencies,
            "openpyxl==3.1.5", "et-xmlfile==2.0.0",
        ], check=True)
        runtime = Path(temp) / "runtime"
        runtime.mkdir()
        prepare(runtime, dependencies)
        # Check both real entry points with the staged runtime before publishing it.
        for tool, script in (("rm2k3_asset_auditor", "rm_asset_auditor.py"),
                             ("rpg_maker_proofreading", "workbench_app.py")):
            folder = ROOT / "tools" / tool
            subprocess.run([runtime / "python.exe", "-I", "-B", "-u", "-X", "utf8",
                            runtime / "launch.py", folder, folder / script, "--help"],
                           cwd=folder, stdout=subprocess.DEVNULL, check=True, timeout=60)
        if DEST.exists():
            DEST.rename(Path(temp) / "previous")
        # On Windows the just-executed python.exe can still prevent a directory rename.
        shutil.copytree(runtime, DEST)
    print(f"Prepared {DEST}")


if __name__ == "__main__":
    main()
