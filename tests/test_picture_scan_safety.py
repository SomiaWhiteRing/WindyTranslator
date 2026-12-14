import struct
import unittest
import zlib

import numpy as np
from PIL import UnidentifiedImageError

from core.engines import rm_picture_text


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
