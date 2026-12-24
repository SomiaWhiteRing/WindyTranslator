"""Use the locked zlib source headers with bundled FreeType on MSVC.

freetype-sys 0.24.0's published archive lacks its libz-sys Git submodule.
Cargo already obtains the real libz-sys package; use its header location and
its static library without copying to or modifying Cargo's registry cache.
"""
import json
import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "native/desktop/Cargo.toml"


def windows_overrides(env=None):
    env = dict(os.environ if env is None else env)
    if os.name != "nt":
        return {}
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1",
         "--manifest-path", str(MANIFEST), "--filter-platform", "x86_64-pc-windows-msvc"],
        cwd=ROOT, env=env))
    packages = [p for p in metadata["packages"] if p["name"] == "libz-sys"]
    if len(packages) != 1 or not packages[0].get("source", "").startswith("registry+"):
        raise RuntimeError("expected one locked registry libz-sys dependency")
    include = Path(packages[0]["manifest_path"]).parent / "src/zlib"
    if not all((include / name).is_file() for name in ("zlib.h", "zconf.h")):
        raise RuntimeError("locked zlib source headers are missing")
    # cc-rs permits shell-escaped arguments; this also handles spaces in
    # CARGO_HOME and preserves any existing compiler flags.
    key = "CFLAGS_x86_64_pc_windows_msvc"
    flags = next((env[k] for k in ("CFLAGS_x86_64-pc-windows-msvc", key,
                                   "HOST_CFLAGS", "CFLAGS") if env.get(k)), "")
    flag = f'-I"{include.as_posix()}"'
    if flag not in flags:
        flags = (flags + " " + flag).strip()
    return {
        "CC_SHELL_ESCAPED_FLAGS": "1",
        "LIBZ_SYS_STATIC": "1",
        "VCPKGRS_DISABLE": "1",
        key: flags,
        "CFLAGS_x86_64-pc-windows-msvc": flags,
    }


if __name__ == "__main__":
    overrides = windows_overrides()
    path = os.environ.get("GITHUB_ENV")
    if path:
        with open(path, "a", encoding="utf-8") as out:
            for key, value in overrides.items():
                if "\n" in value or "\r" in value:
                    raise RuntimeError("invalid build environment value")
                out.write(f"{key}={value}\n")
    else:
        print(json.dumps(overrides))
