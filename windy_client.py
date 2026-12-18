"""External Python client for the native WindyTranslator executable. Standard library only."""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
from typing import Iterator


class WindyClient:
    """A private Rust session per client. Never import the desktop or its legacy backend."""

    def __init__(self, executable: str | Path | None = None):
        default = Path(__file__).with_name("WindyTranslator.exe")
        if not default.exists() and default.parent.name == "tools":
            default = default.parent.parent / default.name
        executable = Path(executable or default).resolve()
        self._root = executable.parent
        self._child = subprocess.Popen(
            [str(executable), "--stdio"],
            cwd=executable.parent,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        self._sequence = 0
        self._epoch = 0
        self.ready = self._read()
        while self.ready.get("event") == "log":
            self.ready = self._read()
        if self.ready.get("event") != "ready":
            self.close()
            raise RuntimeError("WindyTranslator could not start")

    def _read(self) -> dict:
        line = self._child.stdout.readline()
        if not line:
            raise RuntimeError(f"WindyTranslator disconnected ({self._child.poll()})")
        return json.loads(line)

    def _write(self, message: dict):
        self._child.stdin.write(json.dumps(message, ensure_ascii=False) + "\n")
        self._child.stdin.flush()

    def events(self, op: str, **fields) -> Iterator[dict]:
        """Consume the full iterator before issuing the next operation."""
        if op == "close":
            raise ValueError("Use close() to end a session")
        self._sequence += 1
        request_id = self._sequence
        if op == "path":
            self._epoch += 1
        self._write({**fields, "op": op, "epoch": self._epoch, "request_id": request_id})
        error = None
        while True:
            data = self._read()
            if data["event"] == "done" and data["request_id"] == request_id:
                if not data["ok"]:
                    raise RuntimeError(error or "WindyTranslator operation failed")
                return
            if data["event"] == "failed":
                error = data["text"]
            yield data

    def request(self, op: str, **fields) -> list[dict]:
        return list(self.events(op, **fields))

    def open_project(self, game: str | os.PathLike) -> list[dict]:
        return self.request("path", path=str(Path(game).resolve()))

    def search(self, query: str = "") -> list[list]:
        return next((e["groups"] for e in self.request("search", query=query) if e["event"] == "progress"), [])

    def run_tool(self, tool_id: str, option: str | None = None) -> subprocess.Popen:
        """Start a native built-in or use the caller’s interpreter for a script tool."""
        desc = next(
            item for item in self.request("tool_args", id=tool_id, option=option)
            if item["event"] == "tool_args"
        )
        if desc.get("runtime") == "builtin" and desc["id"] == tool_id:
            return subprocess.Popen(
                [self._child.args[0], "--run-tool", tool_id, *desc["args"]],
                cwd=desc["cwd"], stdout=sys.stdout, stderr=sys.stderr, stdin=subprocess.DEVNULL,
            )
        folder = (self._root / "tools" / tool_id).resolve()
        entry = Path(desc["entry"]).resolve()
        cwd = Path(desc["cwd"]).resolve()
        if not (entry.is_relative_to(folder) and cwd.is_relative_to(folder) and entry.suffix == ".py"):
            raise ValueError("Invalid tool location")
        return subprocess.Popen([sys.executable, "-X", "utf8", str(entry), *desc["args"]], cwd=cwd)

    def close(self):
        if self._child.poll() is None:
            try:
                self._write({"op": "close"})
            except BrokenPipeError:
                pass
        self._child.stdin.close()
        for _ in self._child.stdout:
            pass
        self._child.stdout.close()
        self._child.wait()

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.close()
