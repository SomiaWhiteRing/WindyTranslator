"""PictureText contracts for detection, editable fields and safe writeback."""

import json
import struct
from pathlib import Path
from zipfile import ZipFile

import numpy as np
from PIL import Image

from core.engines import rm_picture_text as picture
from core.engines import rm_small_text
from core.engines.picture.bitmap import _pack_mask, _pack_pixels
from core.engines.picture.joining import _cjk_paragraph_runs

MODULES = Path(picture.__file__).resolve().parents[2] / "modules"


def test_translation_rect_stays_inside_the_border(monkeypatch):
    monkeypatch.setattr(rm_small_text, "get_modules_path", lambda: MODULES)
    with ZipFile(MODULES / "PictureFonts/misaki-gothic.zip") as archive:
        records = struct.iter_unpack("<IB8s", archive.read("2021.columns"))
        glyphs = {chr(code): cols for code, advance, cols in records if advance == 8}

    def read_label(border):
        pixels = np.zeros((11 + 2 * border, 68 + 2 * border), np.uint8)
        if border:
            pixels[1, 1:-1] = pixels[-2, 1:-1] = 3
            pixels[1:-1, 1] = pixels[1:-1, -2] = 3
        for i, ch in enumerate("ソード"):
            mask = np.unpackbits(np.frombuffer(glyphs[ch], dtype=np.uint8)[:, None], axis=1).T.astype(bool)
            x, y = border + 20 + i * 8, border + 2
            pixels[y:y+8, x:x+8][mask] = 1
            shade = pixels[y+1:y+9, x+1:x+9]
            shade[mask & (shade != 1)] = 2
        image = Image.fromarray(pixels)
        image.putpalette([0, 0, 0, 255, 255, 255, 80, 80, 80, 200, 40, 40])
        return picture.recognize(image, ())[2][0]

    plain, framed = read_label(0), read_label(2)
    assert "ソード" in plain["text"] and framed["text"] == plain["text"]
    assert framed["limits"] == [v + 2 for v in plain["limits"]]
    assert framed["placement"]["bounds"] == [v + 2 for v in plain["placement"]["bounds"]]


def _match(y, text, x=1):
    bounds = [x, y, 146, y + 16]
    line = [(c, j * 12, 12) for j, c in enumerate(text)]
    region = (x, y, x + len(text) * 12, 1, [line], None, np.zeros((16, 1), np.uint8), None, 0)
    return region, None, y, y + 16, 0, {"align": "left", "bounds": bounds}, bounds, False


def test_paragraphs_stop_at_fields_columns_and_blank_rows():
    canvas = np.zeros((128, 146), np.uint8)

    def groups(*rows):
        return [ids for ids, _, _ in _cjk_paragraph_runs(canvas, rows, set())]

    first = _match(0, "弗莱姆消失期间")
    second = _match(16, "闯入森林的青蛙。")
    last = _match(32, "害得村里人头疼。")
    assert groups(first, second, last) == [[0, 1, 2]]
    assert groups(first, last) == []
    assert groups(first, _match(0, "另一列数值", 70), second) == []
    for boundary in (_match(16, "价格：一百文"), _match(16, "【属性】"), _match(16, "攻击力增强", 50)):
        assert groups(first, boundary, last) == []


def test_shared_translation_preserves_each_files_inline_pixels(tmp_path):
    game = tmp_path / "game"
    scripts, pictures = game / "StringScripts", game / "Picture"
    originals = tmp_path / "work" / "original"
    for folder in (scripts / "PictureText", pictures, originals):
        folder.mkdir(parents=True)
    assets, sources = {}, {}
    for i in (1, 2):
        raw = np.zeros((16, 100), np.uint8)
        raw[4:8, i:7+i] = 20 + i
        raw[7:12, 14+i:17+i] = 50 + i
        name = f"{i}.png"
        image = Image.fromarray(raw)
        image.putpalette(np.repeat(np.arange(256, dtype=np.uint8), 3).tolist())
        image.save(originals / name)
        (pictures / name).write_bytes((originals / name).read_bytes())
        sources[name] = raw
        assets[str(i)] = {
            "text": "⟦1⟧⟦2⟧", "file": name, "kind": "fixed", "scale": 1, "x": 0, "y": 0,
            "width": 100, "height": 16, "inline_art": [[0, 12], [12, 12]], "advances": [[12, 12]],
            "background": _pack_pixels(raw[:, -1]), "ink": _pack_mask(raw != 0),
            "ink_palette": _pack_pixels(raw[raw != 0]), "styles": {}, "atlas": 0, "shadow": None,
            "spills": {}, "placement": {"align": "left", "bounds": [0, 0, 100, 16]}, "limits": [0, 0, 100, 16],
        }
    atlas = np.full((20, 16, 16, 3), 250, np.uint8).tobytes().hex()
    layout = {"assets": assets, "atlases": [atlas], "picture_types": dict.fromkeys(sources, "complex")}
    (scripts / "PictureText/layout.json").write_text(json.dumps(layout), "utf8")
    dest, bad = tmp_path / "stage", tmp_path / "bad"
    shared = {"1": ["⟦2⟧⟦1⟧"], "2": ["⟦2⟧⟦1⟧"]}
    options = {"storage": originals.parent, "rendered": {}}
    assert picture.stage_pictures(scripts, shared, dest, "936", **options) == [(n, True) for n in sources]
    errors = []
    invalid = {"1": ["⟦1⟧"], "2": ["⟦1⟧⟦1⟧⟦2⟧"]}
    assert picture.stage_pictures(scripts, invalid, bad, "936", on_overflow=errors.append, **options) == []
    assert len(errors) == 2 and not (bad / "Picture").exists()
    for name, raw in sources.items():
        expected = np.hstack((raw[:, 12:24], raw[:, :12], raw[:, 24:]))
        np.testing.assert_array_equal(np.asarray(picture.load_image((dest / "Picture" / name).read_bytes())), expected)
        assert (pictures / name).read_bytes() == (originals / name).read_bytes()
