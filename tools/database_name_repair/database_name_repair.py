"""Compatibility entry point for scripts that still use the original filename."""
from pathlib import Path
import subprocess
import sys


if __name__ == "__main__":
    tool = Path(__file__).resolve().parent
    exe = tool.parent.parent / "WindyTranslator.exe"
    sys.exit(subprocess.call([exe, "--run-tool", tool.name, *sys.argv[1:]],
                             stdin=sys.stdin, stdout=sys.stdout, stderr=sys.stderr))
