"""Optional free-threaded worker for the first scan of a legacy project."""

import json
import logging
import os
import subprocess
import sys
from pathlib import Path
from threading import Event, Thread
from time import monotonic

from core.utils import file_system

log = logging.getLogger(__name__)


def _command():
    # No helper is needed if the application is already running without the GIL.
    if not getattr(sys, "_is_gil_enabled", lambda: True)():
        return None
    if not getattr(sys, "frozen", False):
        # A source checkout may explicitly select a runtime that reads its code.
        python = Path(os.environ.get("WINDY_PICTURE_PYTHON", ""))
        if python.is_absolute() and python.is_file():
            return [str(python), "-B", "-m", "core.tasks.picture_scan_worker"]
    root = Path(file_system.get_application_path())
    binary = root / "modules" / "PictureScan" / "worker" / "WindyPictureWorker.exe"
    # Old helpers contain their own recognizer and would silently use old rules.
    if binary.is_file() and binary.with_name("picture-glyphs-v3").is_file():
        return [str(binary)]
    return None


def try_prepare(game, package, encoding, *, originals, file_names, source_language,
                stop, message_queue, diagnostics, map_references, staging):
    command = _command()
    if command is None:
        return False

    root = Path(file_system.get_application_path())
    request = staging / "picture-request.json"
    cancelled = staging / "picture-cancelled"
    request.write_text(json.dumps({
        "root": str(root),
        "game": str(game),
        "folder": str(package),
        "originals": str(originals),
        "encoding": encoding,
        "file_names": file_names,
        "source_language": source_language,
        "cancelled": str(cancelled),
    }), encoding="utf-8")
    if stop is not None and stop.is_set():
        return True

    command.append(str(request))
    try:
        process = subprocess.Popen(
            command, stdout=subprocess.PIPE, text=True, encoding="utf-8",
            stderr=None if sys.stderr is not None else subprocess.DEVNULL,
            cwd=root, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            env={**os.environ, "OPENBLAS_NUM_THREADS": "1", "OMP_NUM_THREADS": "1"},
        )
    except OSError:
        log.warning("图片扫描助手未能启动，继续使用内置扫描器。", exc_info=True)
        return False

    done = Event()

    def cancel():
        # Let the existing recognizer close its files and unwind normally.
        while not done.wait(0.1):
            if stop.is_set():
                cancelled.touch()
                return

    watcher = Thread(target=cancel, daemon=True) if stop is not None else None
    if watcher is not None:
        watcher.start()
    ready = finished = False
    try:
        with process:
            for line in process.stdout:
                kind, data = json.loads(line)
                if kind == "ready":
                    ready = True
                elif kind == "status":
                    message_queue.put(("status", data))
                elif kind == "issue":
                    filename, reason, geometry = data
                    diagnostics.record(filename, reason, **geometry)
                elif kind == "result":
                    map_references.extend(data)
                    finished = True
                elif kind == "error":
                    raise RuntimeError(data)
            code = process.wait()
        if stop is not None and stop.is_set():
            return True
        if not ready and code != 0:
            log.warning("图片扫描助手不可用（%s），继续使用内置扫描器。", code)
            return False
        if code != 0 or not finished:
            raise RuntimeError(f"图片扫描助手异常退出（{code}）")
        return True
    finally:
        done.set()
        if watcher is not None:
            watcher.join()


def _main(request):
    settings = json.loads(Path(request).read_text(encoding="utf-8"))
    file_system._picture_worker_resource_root = settings["root"]
    from core.engines import rm_picture_text

    if not rm_picture_text._free_threaded() or rm_picture_text.native_scan.library() is None:
        return 2

    def emit(kind, data):
        print(json.dumps((kind, data)), flush=True)

    def issue(name, reason, **geometry):
        emit("issue", [name, reason, geometry])

    cancelled = Path(settings["cancelled"])

    class Stop:
        next_check = 0.0
        signalled = False

        def is_set(self):
            if self.signalled:
                return True
            now = monotonic()
            if now >= self.next_check:
                self.next_check = now + 0.05
                if cancelled.exists():
                    self.signalled = True
            return self.signalled

    refs = []
    emit("ready", 1)
    try:
        rm_picture_text.prepare(
            Path(settings["game"]), Path(settings["folder"]), settings["encoding"],
            originals=Path(settings["originals"]), extend=True, stop_event=Stop(),
            file_names=settings["file_names"], source_language=settings["source_language"],
            on_issue=issue, report_status=lambda text: emit("status", text),
            map_references=refs,
            inventory_path=Path(request).parent / "pictures.json",
        )
    except Exception as exc:
        log.exception("图片扫描助手失败")
        emit("error", str(exc))
        return 1
    emit("result", refs)
    return 0


if __name__ == "__main__":
    raise SystemExit(_main(sys.argv[1]))
