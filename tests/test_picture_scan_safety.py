import json
import struct
import unittest
import zlib
from pathlib import Path
from tempfile import TemporaryDirectory

import numpy as np
from PIL import UnidentifiedImageError

from core.engines import rm_picture_text
from core.error_reports import ReportedPictureError


def _xyz(width, height, payload):
    return b"XYZ1" + struct.pack("<HH", width, height) + zlib.compress(payload)


class TestPictureScanSafety(unittest.TestCase):
    def test_valid_xyz_preserves_pixels_and_palette(self):
        palette = bytes(range(256)) * 3
        pixels = b"\xfe"

        with rm_picture_text.load_image(_xyz(1, 1, palette + pixels)) as image:
            self.assertEqual(image.mode, "P")
            self.assertEqual(image.size, (1, 1))
            self.assertEqual(image.tobytes(), pixels)
            self.assertEqual(bytes(image.getpalette()), palette)

    def test_bad_xyz_raises_picture_decode_error(self):
        palette = bytes(768)
        cases = {
            "short header": b"XYZ1",
            "zero width": _xyz(0, 1, palette),
            "zero height": _xyz(1, 0, palette),
            "short palette": _xyz(1, 1, palette[:-1]),
            "short pixels": _xyz(1, 1, palette),
        }
        for name, data in cases.items():
            with self.subTest(case=name), self.assertRaises(UnidentifiedImageError):
                rm_picture_text.load_image(data)

    def test_python_anchor_candidates_skip_empty_index(self):
        pixels = np.zeros((12, 8), dtype=np.uint8)
        pixels[:, 1::2] = 1
        colors = np.unique(pixels)
        bearings = rm_picture_text._first_bearings(())

        self.assertEqual(len(bearings.anchors), 0)
        candidates = list(rm_picture_text._anchor_candidates(pixels, colors, bearings))
        self.assertEqual(candidates, [])

    def test_stage_only_skips_verified_picture_edits(self):
        name = "sample.xyz"
        palette = bytes.fromhex("000000 ffffff 0000ff 00ff00") + bytes(756)
        original = _xyz(1, 1, palette + b"\x01")
        edited = _xyz(1, 1, palette + b"\x03")
        layout = {
            "assets": {"field": {
                "file": name, "text": r"\C[#FFFFFF]I", "kind": "fixed",
                "x": 0, "y": 0, "width": 1, "height": 1, "scale": 1,
                "advances": [[1]], "spills": {}, "shadow": None, "atlas": None, "styles": {},
                "ink": zlib.compress(b"\x80\x00").hex(),
                "background": zlib.compress(bytes(16)).hex(),
            }},
            "atlases": [], "picture_types": {name: "complex"},
            "text_space_version": 2, "center_layout_version": 1,
        }
        with TemporaryDirectory() as directory:
            project = Path(directory)
            scripts = project / "StringScripts"
            folder = scripts / "PictureText"
            origin = project / "StringScripts_Origin" / "PictureText"
            current = project / "Picture" / name
            local = folder / "original" / name
            saved = origin / "original" / name
            managed = origin / "rendered" / name
            for path in (current, local, saved, managed):
                path.parent.mkdir(parents=True, exist_ok=True)
            for path in (current, local, saved):
                path.write_bytes(original)
            (folder / "layout.json").write_text(json.dumps(layout), encoding="utf-8")

            def stage_color(destination, color, **callbacks):
                return rm_picture_text.stage_pictures(
                    scripts, {"field": [rf"\C[#{color}]I"]}, destination, "932", **callbacks
                )

            # Seed genuine prior managed bytes without a system font.
            seed = project / "seed"
            self.assertEqual(stage_color(seed, "0000FF"), [(name, True)])
            prior = (seed / "Picture" / name).read_bytes()
            with rm_picture_text.load_image(prior) as picture:
                self.assertEqual(picture.convert("RGB").getpixel((0, 0)), (0, 0, 255))

            for case, live, previous, hard in (
                ("valid edit", edited, prior, False),
                ("empty live image", b"", prior, True),
                ("empty managed image", edited, b"", True),
            ):
                with self.subTest(case=case):
                    current.write_bytes(live)
                    managed.write_bytes(previous)
                    staging = project / "stage"
                    skipped, issues, queued = [], [], []
                    callbacks = dict(
                        on_source_conflict=skipped.append,
                        on_issue=lambda filename, reason, **_: issues.append((filename, reason)),
                        on_staged_source=lambda filename, _: queued.append(filename),
                    )
                    if hard:
                        with self.assertRaises(ReportedPictureError) as raised:
                            stage_color(staging, "FF0000", **callbacks)
                        self.assertIn(name, str(raised.exception))
                    else:
                        self.assertEqual(stage_color(staging, "FF0000", **callbacks), [])
                    self.assertEqual(skipped, [] if hard else [name])
                    self.assertEqual(issues, [(name, "redraw-source-modified")] if hard else [])
                    self.assertEqual(queued, [])
                    self.assertFalse((staging / "Picture" / name).exists())
                    self.assertEqual(current.read_bytes(), live)
                    self.assertEqual(managed.read_bytes(), previous)
                    self.assertEqual(local.read_bytes(), original)
                    self.assertEqual(saved.read_bytes(), original)
