"""Compatibility launcher for source users. The desktop owns its backend."""

from pathlib import Path
import subprocess
import sys


def main():
    if sys.argv[1:2] == ["--run-tool"]:
        from core.tools.manager import run_tool_host

        if len(sys.argv) < 4:
            raise SystemExit("Usage: main.py --run-tool DIR ENTRY [ARG ...]")
        return run_tool_host(sys.argv[2], sys.argv[3], sys.argv[4:])
    exe = Path(__file__).resolve().with_name("WindyTranslator.exe")
    if not exe.is_file():
        raise SystemExit("请先编译 Rust 主程序。")
    return subprocess.call([str(exe), *sys.argv[1:]])


if __name__ == "__main__":
    sys.exit(main())
