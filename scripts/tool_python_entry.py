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
    tool = Path(sys.argv[1])
    sys.argv = sys.argv[2:]
    entry = Path(sys.argv[0])
    # Restore the old host's import order even for a nested entry point.
    sys.path.insert(0, str(tool))
    vendor = tool / "vendor"
    if vendor.is_dir():
        sys.path.insert(0, str(vendor))
    sys.path.append(str(tool.parent))
    runpy.run_path(str(entry), run_name="__main__")


if __name__ == "__main__":
    main()
