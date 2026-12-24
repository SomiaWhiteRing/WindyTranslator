"""Actual Windows original Kai-target six-tuple oracle.

Only the pinned Player.exe is needed (no RTP, audio, game bundle, or Windows
font file copying). All project records are freshly constructed silent LCF.
On Linux --fixture-only validates construction but never claims Kai execution.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sys

from test_legacy_picture_source_oracle import original_source_identity

REV = "f788f226632c3a51559a296a7ea30961b134e8eb"
PLAYER_BLOB = "bc1629bda96b52569b6c150e10f036a3d1e57ae6"

def sha(data):
    return hashlib.sha256(data).hexdigest()

def git_blob(data):
    return hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest()

def ber(value):
    out = [value & 127]
    while value >> 7:
        value >>= 7
        out.append(128 | (value & 127))
    return bytes(reversed(out))

def chunk(key, body):
    return ber(key) + ber(len(body)) + body

def fixture(root):
    root.mkdir(parents=True, exist_ok=False)
    # Original LCF minimal database System struct with defaults.
    db = b"\x0bLcfDataBase" + chunk(0x16, b"\0") + b"\0"
    # LMT global map-info array: root title and one normal child, actual
    # display-order enumeration, active node, and party start structure.
    # No event, resource or music references are present.
    info = (
        ber(2) + ber(0) + chunk(1, b"Glyph parity") + b"\0"
        + ber(1) + chunk(1, b"Silent map") + chunk(3, ber(1))
        + chunk(4, ber(1)) + b"\0"
    )
    lmt = b"\x0aLcfMapTree" + info + ber(2) + ber(0) + ber(1) + ber(1) + chunk(1, ber(1)) + b"\0"
    # No game is launched. A minimal map is included only to make the
    # metadata physically complete for engines checking project entries.
    lmu = b"\x0aLcfMapUnit\0"
    ini = b"[RPG_RT]\r\nGameTitle=Glyph parity\r\nFullPackageFlag=1\r\n"
    files = {"RPG_RT.ldb": db, "RPG_RT.lmt": lmt, "Map0001.lmu": lmu, "RPG_RT.ini": ini}
    for name, data in files.items():
        (root / name).write_bytes(data)
    return {name: sha(data) for name, data in files.items()}

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--legacy-root", type=Path)
    p.add_argument("--player", type=Path)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--fixture-only", action="store_true")
    args = p.parse_args()
    output = args.output.resolve()
    output.parent.mkdir(parents=True, exist_ok=True)
    # Non-ASCII and spaces exercise real project-path handling while short
    # enough that Python's ordinary resolved path and Rust's verbatim path
    # can both be tested by the actual binary.
    game = output.parent / "新字形 fixture"
    profile = fixture(game)
    metadata = {"revision": REV, "profile": profile, "game": str(game), "cases": []}
    if args.fixture_only:
        metadata["scope"] = "silent fixture construction only; no Kai execution"
        output.write_text(json.dumps(metadata, indent=2), encoding="utf-8")
        return
    if os.name != "nt" or not args.legacy_root or not args.player:
        raise SystemExit("Actual Windows Player.exe, --legacy-root and --player required")
    root = args.legacy_root.resolve()
    current = args.player.resolve()
    oldplayer = root / "modules/EasyRPG/Player.exe"
    actual = {}
    for tag, path in (("old", oldplayer), ("current", current)):
        data = path.read_bytes()
        assert git_blob(data) == PLAYER_BLOB, f"{tag} Player.exe differs from pinned actual old blob"
        actual[tag] = {"git_blob": PLAYER_BLOB, "sha256": sha(data)}
    assert actual["old"]["sha256"] == actual["current"]["sha256"]
    sys.path.insert(0, str(root))
    from core.utils import file_system, message_widths as old
    module_identity = original_source_identity(root, root, REV, "core/utils/message_widths.py", old)
    print("original Kai source identity:", module_identity)
    file_system._picture_worker_resource_root = str(root)
    # Execute the actual original query_glyphs body, wrapping only the
    # original subprocess wrapper to retain the actual raw sentinel row.
    original_query = old._query
    raw = []
    def record(*a, **kw):
        response = original_query(*a, **kw)
        raw.append(response)
        return response
    old._query = record
    # Broad real glyphs incl. whitespace, bounds/bearings, half and full
    # forms, Japanese, simplified Chinese, combining and missing scalars.
    # Actual negative bearing availability is reported, not synthesized.
    chars = set(chr(c) for c in range(32, 127))
    chars.update("ÁÀÂãéèíïñøßŁŜƒяאבأＡＢ０１＋－×÷―—‐…「」『』【】（）［］µΩⅡ∀☀★♪→〒¥￥髙﨑国國語中文汉漢确认確認風風雨あいうえおガグゃゅょヴﾊﾝｶｸﾞ")
    chars.update("\t\u00a0\u2002\u3000\u0300\u0301\u3099\u200d\u2060\ufffd\u0378")
    # Python escape literals above are intentionally superseded by their exact
    # astral scalar values, not split surrogate text.
    chars.update({chr(0x2ffff), chr(0x10fffe), chr(0x1f600)})
    requested = sorted(map(ord, chars))
    for encoding in ("932", "936"):
        for language in (None, "ja_JP", "zh_CN"):
            for size in (8, 10, 12):
                raw.clear()
                glyphs = old.query_glyphs(encoding, chars, game, font_language=language, size=size)
                assert len(raw) == 1, "Expected one actual original one-shot process"
                header, *rows = raw[0].splitlines()
                assert len(rows) > 1
                sentinel = []
                for row in rows:
                    code, advance, dx, dy, w, h, bits = row.split(" ")
                    if int(code) == 0x10ffff:
                        sentinel.append([int(advance), int(dx), int(dy), int(w), int(h), bits])
                assert len(sentinel) == 1, "Actual original missing sentinel absent or duplicated"
                assert glyphs, "Actual original glyph table empty"
                # Empty-mask whitespace must survive when its tuple differs
                # from the original sentinel; no arbitrary mask normalization.
                metadata["cases"].append({
                    "encoding": encoding, "language": language, "size": size,
                    "requested": requested, "glyphs": [[ord(c), list(v)] for c, v in glyphs.items()],
                    "raw": raw[0], "header": header, "sentinel": sentinel[0],
                    "missing": sorted(set(requested)-set(map(ord, glyphs))),
                    "negative_bearings": sum(v[1] < 0 or v[2] < 0 for v in glyphs.values()),
                    "whitespace": sum(c.isspace() and not v[-1] for c, v in glyphs.items()),
                })
    assert {name: sha((game / name).read_bytes()) for name in profile} == profile
    metadata.update(scope="Actual original Windows one-shot Kai protocol; compare directly with new Rust actual Player queries", player=str(current), player_identity=actual,
                    old_module_sha256=module_identity["checkout_sha256"], old_module_identity=module_identity,
                    python=sys.version, original_resolved_path=str(game.resolve()))
    output.write_text(json.dumps(metadata, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    print("original actual Kai cases", len(metadata["cases"]), "glyphs", sum(len(c["glyphs"]) for c in metadata["cases"]),
          "negative bearing tuples", sum(c["negative_bearings"] for c in metadata["cases"]), "empty whitespace tuples", sum(c["whitespace"] for c in metadata["cases"]),
          "missing requested", sum(len(c["missing"]) for c in metadata["cases"]), "Player SHA", actual["current"]["sha256"])
if __name__ == "__main__":
    main()
