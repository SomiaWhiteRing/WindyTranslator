"""Compatibility launcher for source users. The desktop owns its backend."""

import subprocess
import sys


def main():
    if sys.argv[1:2] == ["--run-tool"]:
        from core.tools.manager import run_tool_host

        if len(sys.argv) < 4:
            raise SystemExit("Usage: main.py --run-tool DIR ENTRY [ARG ...]")
        return run_tool_host(sys.argv[2], sys.argv[3], sys.argv[4:])
    from scripts.compile_desktop import build_desktop

    try:
        exe = build_desktop()
    except subprocess.CalledProcessError as error:
        return error.returncode
    except PermissionError as error:
        raise SystemExit(f"无法更新主程序，请关闭正在运行的 WindyTranslator 后重试。\n{error}") from error
    command = [str(exe), *sys.argv[1:]]
    if sys.argv[1:2] == ["--stdio"]:
        return subprocess.call(command, stdin=sys.stdin, stdout=sys.stdout, stderr=sys.stderr)
    return subprocess.call(command)


if __name__ == "__main__":
    sys.exit(main())
