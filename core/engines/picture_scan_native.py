"""Optional System-palette sampling for recognized glyphs."""

import ctypes as ct
from functools import lru_cache
from pathlib import Path
import sys
import sysconfig

from core.utils import file_system


@lru_cache(maxsize=1)
def library():
    if sys.platform != "win32" or sysconfig.get_platform() != "win-amd64":
        return None
    override = file_system._picture_worker_resource_root
    root = (
        Path(override or sys._MEIPASS)
        if override or getattr(sys, "frozen", False)
        else Path(__file__).resolve().parents[2]
    )
    path = root / "modules/PictureScan/picture_scan.dll"
    try:
        dll = ct.CDLL(str(path))
    except OSError:
        return None
    ptr, num = ct.c_void_p, ct.c_int
    dll.scan_styles.argtypes = [ptr, num, ptr, ptr, ptr, num, ptr]
    dll.scan_styles.restype = num
    return dll
