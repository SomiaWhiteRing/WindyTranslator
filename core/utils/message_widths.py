"""EasyRPG Kai message advances, in native 320x240 pixels."""
import re
import subprocess
from contextlib import suppress
from functools import partial
from pathlib import Path
from threading import Lock, Thread, Timer

from core.utils import file_system
from core.utils.text_processing import apply_gbk_compatibility


def _command(encoding, game_path):
    worker_root = file_system._picture_worker_resource_root
    root = Path(worker_root) if worker_root else Path(__file__).resolve().parents[2]
    player = root / "modules" / "EasyRPG" / "Player.exe"
    return [str(player), "--measure-widths", encoding, "--project-path", str(Path(game_path).resolve())]


def _query(encoding, game_path, request, *options):
    return subprocess.run(
        [*_command(encoding, game_path), *options], input=request, capture_output=True, text=True, encoding="utf-8",
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0), check=True,
    ).stdout


class GlyphStream:
    """One default-slot Player process per open picture editor."""

    def __init__(self, encoding, game_path, language):
        self.encoding = str(encoding)
        self.command = [*_command(self.encoding, game_path), "--glyph-masks", "stream"]
        if language:
            self.command.extend(("--font-language", language))
        self.lock = Lock()
        self.process = None
        self.closed = self.unsupported = False

    def _start(self):
        self.process = p = subprocess.Popen(
            self.command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            encoding="utf-8", creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        # A Player predating glyph export may wait for EOF instead of sending a banner.
        timeout = Timer(5, p.kill)
        timeout.start()
        try:
            banner = p.stdout.readline().rstrip()
        finally:
            timeout.cancel()
        if banner not in (f"KAI-GLYPH-STREAM-1 {self.encoding} 0", f"KAI-GLYPH-STREAM-1 {self.encoding} 1"):
            self.unsupported = True
            raise ValueError("Player does not support glyph streaming")

    def request(self, size, codes):
        with self.lock:
            if self.closed:
                raise OSError("Picture editor closed")
            if self.unsupported:
                return None
            try:
                if self.process is None:
                    self._start()
                p = self.process
                p.stdin.write(f"{size} {codes}\n")
                p.stdin.flush()
                lines = []
                for line in p.stdout:
                    if line == "\n":
                        return "".join(lines)
                    lines.append(line)
            except (OSError, ValueError):
                pass
            self._discard()
            return None  # Retry a broken or unsupported stream with the one-shot command.

    def _discard(self):
        p, self.process = self.process, None
        if p is not None:
            with p:
                # Windows may report EINVAL while flushing a broken pipe.
                with suppress(OSError):
                    p.stdin.close()
                try:
                    p.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    p.kill()

    def close(self):
        self.closed = True

        def finish():
            with self.lock:
                self._discard()

        if self.process is not None or self.lock.locked():
            Thread(target=finish, daemon=True).start()


def query_widths(encoding: str, characters: set[str], game_path: Path, font_language=None) -> str:
    request = " ".join(str(ord(c)) for c in sorted(characters))
    options = ("--font-language", font_language) if font_language else ()
    table = _query(encoding, game_path, request, *options)
    if table.split("\n", 1)[0] != f"KAI-WIDTHS-1 {encoding}":
        raise ValueError("Invalid EasyRPG Kai width table")
    return table


def query_glyphs(encoding, characters, game_path, *, slot="default", font_language=None, size=12, stream=None):
    """Fetch advances, bearings and monochrome bitmaps from the active Kai font."""
    codes = {ord(ch) for ch in characters} | {0x10FFFF}
    options = ["--glyph-masks", str(slot)]
    if size != 12:
        options.extend(("--glyph-size", str(size)))
    if font_language:
        options.extend(("--font-language", font_language))
    request = " ".join(map(str, sorted(codes)))
    table = stream.request(size, request) if stream and slot == "default" else None
    header, *rows = (table or _query(str(encoding), game_path, request, *options)).splitlines()
    expected = (f"KAI-GLYPHS-1 {encoding} {s}" if size == 12 else f"KAI-GLYPHS-2 {encoding} {s} {size}" for s in (0, 1))
    if header not in expected:
        raise ValueError("Invalid EasyRPG Kai glyph table")
    result = {}
    for row in rows:
        code, advance, x, y, width, height, bits = row.split(" ")
        if len(bits) != int(width) * int(height):
            raise ValueError("Incomplete EasyRPG Kai glyph")
        result[chr(int(code))] = (int(advance), int(x), int(y), int(width), int(height), bits)
    missing = result.pop(chr(0x10FFFF))
    return {ch: glyph for ch, glyph in result.items() if glyph != missing and (glyph[-1] or ch.isspace())}


def query_font_slots(encoding, game_path):
    return _query(encoding, game_path, "", "--message-font-slots")


class MessageWidths:
    def __init__(self, encoding, game_path, texts, font_language=None):
        self.font_language = font_language
        self.encoding = encoding
        self.game_path = Path(game_path)
        self.advances = {}
        self.escape = {"932": "¥", "949": "₩"}.get(encoding, "\\")
        self.cache_characters(set(self.compatible("".join(texts))) | {" ", "\\", self.escape})
        font, *pages = query_font_slots(encoding, game_path).splitlines()
        self.inherited = font.split()[1]
        self.message_slots = {}
        # Original scripts preserve the message order, including empty messages.
        # Translation JSON deduplicates text within a file, possibly across slots.
        files = {}
        for row in pages:
            source, event, page, slots = row.split()
            if source == "Common":
                name = f"Database/Commons/Common{int(event):04}.txt"
            elif source == "Troop":
                name = "Database/Troops.txt"
            else:
                name = source.capitalize() + ".txt"
            files.setdefault(name, {})[int(event), int(page)] = slots
        for name, page_slots in files.items():
            path = self.game_path / "StringScripts_Origin" / name
            if not path.is_file():
                continue
            event = int(path.stem[6:]) if path.stem.startswith("Common") else 0
            page = 0
            messages = {}
            lines = iter(path.read_text(encoding="utf-8-sig").split("\n"))
            for line in lines:
                header = re.match(r"\*+(?:Event|Troop)(\d+)\*+", line)
                if header:
                    event = int(header[1])
                    page = 0
                elif header := re.match(r"-+Page(\d+)-+", line):
                    page = int(header[1])
                elif line.startswith("#Message#"):
                    block = []
                    for content in lines:
                        if content.strip() == "##":
                            break
                        block.append(content)
                    messages.setdefault((event, page), []).append("\n".join(block).rstrip("\n"))
            for location, keys in messages.items():
                slots = page_slots.get(location, "")
                for i, original in enumerate(keys):
                    slot = slots[i] if len(slots) == len(keys) else self.inherited
                    key = (name.casefold(), original)
                    if self.message_slots.get(key, slot) != slot:
                        slot = "?"
                    self.message_slots[key] = slot

    def compatible(self, text):
        return text if self.encoding == "65001" else apply_gbk_compatibility(text)

    def cache_characters(self, characters):
        missing = characters - self.advances.keys()
        if missing:
            for row in query_widths(self.encoding, missing, self.game_path, self.font_language).splitlines()[1:]:
                code, gothic, mincho = map(int, row.split())
                self.advances[chr(code)] = (gothic, mincho)

    def for_message(self, name, original):
        slot = self.message_slots.get((name.replace("\\", "/").casefold(), original), self.inherited)
        return partial(self.measure, slot=slot)

    def measure(self, line: str, slot=None) -> int:
        line = self.compatible(line)
        self.cache_characters(set(line))
        gothic = mincho = 0
        i = 0
        while i < len(line):
            ch = line[i]
            i += 1
            if ch == "$" and i < len(line) and line[i].isascii() and line[i].isalpha():
                gothic += 12
                mincho += 12
                i += 1
                continue
            if ch not in ("\\", self.escape) or i == len(line):
                g, m = self.advances[ch]
                gothic += g
                mincho += m
                continue
            command = line[i].lower()
            i += 1
            if line.startswith("[", i) and command in "csvnwetf":
                depth, end = 1, i + 1
                while depth and end < len(line):
                    if line[end] == "[":
                        depth += 1
                    elif line[end] == "]":
                        depth -= 1
                    end += 1
                if not depth:
                    i = end
            if command == "_":
                g, m = self.advances[" "]
                gothic += g // 2
                mincho += m // 2
            elif command in ("\\", self.escape):
                g, m = self.advances[command]
                gothic += g
                mincho += m
        slot = slot or self.inherited
        return gothic if slot == "0" else mincho if slot == "1" else max(gothic, mincho)
