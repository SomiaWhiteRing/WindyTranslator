"""Counted PictureText blocks share the event script with normal messages."""

import base64
import json
import re

HEADER = re.compile(r"#PictureText# ([1-9][0-9]*) ([A-Za-z0-9_-]+)\Z")
_LEADING_DEFAULT = re.compile(r"^([ 　\n]*)\\C\[0\]")
PICTURE_TYPES = {"dialogue": "图片对白框", "banner": "文字横幅", "complex": "复杂图片"}


class PictureLayoutError(ValueError):
    def __init__(self, region, line, column, message, *, char=None, reason="layout", geometry=None):
        self.reason = reason
        self.geometry = geometry or {}
        self.filename, self.line, self.column = region["file"], line, column
        self.picture_id = region.get("picture_id", self.filename)
        position = f"第 {line} 行" + (f"第 {column+1} 字「{char}」" if char is not None else "")
        if space := region.get("text_space"):
            message += f"；已核对底纹范围 {space}"
        super().__init__(f"{self.filename} {position}：{message}")

    @classmethod
    def pixels(cls, region, line, column, char, part, x, y, width, height, shift):
        distances = (("左", -int(x.min())), ("右", int(x.max())+1-width),
                     ("上", -int(y.min())), ("下", int(y.max())+1-height))
        over = "、".join(f"向{side} {amount} px" for side, amount in distances if amount > 0)
        adjustment = f"，基线已移动 {shift:+d} px" if shift else ""
        return cls(region, line, column, f"{part}超出排版范围（{over}，可用 {width}×{height} px{adjustment}）",
                   char=char, reason="out-of-bounds",
                   geometry={"width": width, "height": height,
                             "overflow_px": [max(0, amount) for _, amount in distances]})


class PictureWidthError(PictureLayoutError):
    def __init__(self, region, line, column, needed, limit, *, window=False, char=None):
        message = (
            f"横幅宽度 {needed} 像素，超过游戏窗口的 {limit} 像素"
            if window
            else f"译文需要 {needed} 像素，文字区域只有 {limit} 像素"
        )
        super().__init__(region, line, column, message, char=char, reason="width",
                         geometry={"needed_px": needed, "limit_px": limit})


def editor_settings(folder):
    path = folder / "editor.json"
    return json.loads(path.read_text(encoding="utf-8")) if path.is_file() else {}


def resource_id(filename):
    return (
        base64.urlsafe_b64encode(filename.encode("utf-8")).decode("ascii").rstrip("=")
    )


def format_block(identifier, text):
    return f"#PictureText# {text.count(chr(10)) + 1} {identifier}\n{text}\n##\n"


def read_block(lines, start):
    match = HEADER.fullmatch(lines[start].rstrip("\r\n"))
    if not match:
        raise ValueError(f"Invalid PictureText header at line {start + 1}")
    end = start + 1 + int(match[1])
    if end >= len(lines) or lines[end].rstrip("\r\n") != "##":
        raise ValueError(f"Incomplete PictureText block at line {start + 1}")
    text = "\n".join(
        line.removesuffix("\n").removesuffix("\r") for line in lines[start + 1 : end]
    )
    return match[2], text, end + 1


def entry_key(identifier, occurrence, original):
    return f"{original}\n@PictureText {identifier} {occurrence}"


def translation_owner(sources, pair):
    name, key = pair
    return tuple(sources.get(name, {}).get(key, {}).get("picture_ref") or pair)


def sync_existing_picture_copies(sources, results, updated):
    """Keep old manually saved reference rows consistent when their owner is saved."""
    for name, rows in results.items():
        for key, row in rows.items():
            owner = translation_owner(sources, (name, key))
            if owner != (name, key) and owner in updated:
                row.update(results[owner[0]][owner[1]])


def align_picture_results(sources, results):
    """Reuse translations from before the exporter omitted the initial default colour."""
    for name, items in results.items():
        source = sources.get(name)
        if not isinstance(source, dict) or not isinstance(items, dict):
            continue
        for old in list(items):
            if old in source or "\n@PictureText " not in old:
                continue
            new = _LEADING_DEFAULT.sub(r"\1", old, count=1)
            if new == old or not source.get(new, {}).get("picture_id"):
                continue
            result = items.pop(old)
            if new not in items:
                result = dict(result)
                if isinstance(result.get("text"), str):
                    result["text"] = _LEADING_DEFAULT.sub(r"\1", result["text"], count=1)
                if "original_text" in result:
                    result["original_text"] = source[new]["text_to_translate"]
                items[new] = result
