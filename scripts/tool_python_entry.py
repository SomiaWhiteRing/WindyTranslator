"""Private CPython entry point for the bundled Tk tools."""
import os
from pathlib import Path
import runpy
import sys


def main():
    runtime = Path(__file__).parent
    os.environ["TCL_LIBRARY"] = str(runtime / "tcl/tcl8.6")
    os.environ["TK_LIBRARY"] = str(runtime / "tcl/tk8.6")
    os.environ.pop("TCLLIBPATH", None)
    sys.argv.pop(0)
    entry = Path(sys.argv[0])
    # Isolated mode excludes the current directory. Resolve local imports (in
    # particular the auditor's core.py) and the public client explicitly.
    sys.path.insert(0, str(entry.parent))
    sys.path.append(str(entry.parent.parent))
    runpy.run_path(str(entry), run_name="__main__")


if __name__ == "__main__":
    main()
