"""Compatibility launcher for source users. The desktop owns its backend."""

import subprocess
import sys
import time


def main():
    if sys.argv[1:2] == ["--run-tool"] and len(sys.argv) >= 4 and sys.argv[3].endswith(".py"):
        from core.tools.manager import run_tool_host

        return run_tool_host(sys.argv[2], sys.argv[3], sys.argv[4:])
    from scripts.compile_desktop import build_desktop

    try:
        exe = build_desktop()
    except subprocess.CalledProcessError as error:
        return error.returncode
    except PermissionError as error:
        raise SystemExit(f"无法更新主程序，请关闭正在运行的 WindyTranslator 后重试。\n{error}") from error
    command = [str(exe), *sys.argv[1:]]
    if sys.argv[1:2] in (["--stdio"], ["--run-tool"]):
        return subprocess.call(command, stdin=sys.stdin, stdout=sys.stdout, stderr=sys.stderr)
    # Sleep between polls so Windows Python can deliver KeyboardInterrupt.
    # The private pipe lets the desktop finish pending writes before exit.
    with subprocess.Popen([exe, "--launcher", *sys.argv[1:]], stdin=subprocess.PIPE, bufsize=0) as child:
        try:
            while child.poll() is None:
                time.sleep(0.1)
        except KeyboardInterrupt:
            if child.poll() is None:
                child.stdin.write(b"close\n")
        return child.wait()


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
