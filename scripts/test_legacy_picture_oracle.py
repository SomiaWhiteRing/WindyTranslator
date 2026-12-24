"""Generate independent original-f788 font/locator oracles, never game assets.

Use a separate pristine checkout of the fixed old commit and install the old
runtime dependencies in a test environment (NumPy 1.26.4, pyahocorasick 2.3.1;
Windows Pillow 10.4.0 BASIC and FreeType 2.13.2 for the historical font gate).
Example:
  python scripts/test_legacy_picture_oracle.py --legacy-root OLD --output-dir OUT
  WINDY_LEGACY_FONT_ORACLE=OUT/font.json cargo test ... -- --ignored
  WINDY_LEGACY_LOCATOR_ORACLE=OUT/locator.json cargo test ... -- --ignored
No system font bytes or glyph inventories are written; only table hashes,
source identities and newly synthesized test image pixels.
"""
import argparse
import base64
import hashlib
from importlib.metadata import version
import json
import os
from pathlib import Path
import subprocess
import sys

REVISION = "f788f226632c3a51559a296a7ea30961b134e8eb"
SCALAR_DISABLED = "AVX512F,AVX512_SKX,AVX512_CLX,AVX512_CNL,AVX512_ICL,AVX512_SPR,AVX2"


def encode(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def digest(value):
    return {"count": len(value), "sha256": sha(encode(value))}


def check_old_root(root):
    def git(*args):
        return subprocess.check_output(["git", "-C", str(root), *args], text=True).strip()

    if git("rev-parse", "HEAD") != REVISION:
        raise SystemExit(f"old source must be exact {REVISION}")
    scope = ["core", "modules/PictureFonts"]
    if git("status", "--porcelain", "--untracked-files=all", "--", *scope):
        raise SystemExit("old core/font source is modified; use a pristine old checkout")
    # Compare actual loaded source files, not merely a ref/branch label.
    for wanted in ("core/engines/rm_small_text.py", "core/engines/exact_patterns.py",
                   "core/utils/file_system.py", "modules/PictureFonts/misaki-gothic.zip"):
        if not (root / wanted).is_file():
            raise SystemExit(f"old checkout lacks {wanted}")
        if git("hash-object", str(root / wanted)) != git("rev-parse", f"{REVISION}:{wanted}"):
            raise SystemExit(f"source bytes not from fixed commit: {wanted}")


def variant(v):
    return [v.face, v.char, v.bearing, v.advance, v.bold, v.cropped_bottom.hex(), v.missing_column]


def font_oracle(old, np, PIL, cells, provider):
    # Immutable raw original cells are cached only to avoid rendering twice;
    # the following shape/index generation is the original Python unchanged.
    old._glyphs = lambda wanted=None: (g for g in cells if wanted is None or g[1] in wanted)
    raw = old._font_shapes()
    old._font_shapes = lambda: raw
    shapes, initials, clipped, runs, digits = raw
    old.font_index.cache_clear()
    idx = old.font_index()
    records, seeds, seen = [], {}, set()
    for h, data in [*shapes.keys(), *clipped.keys()]:
        if (h, data) in seen:
            continue
        seen.add((h, data))
        keys = idx.full.get(h)
        if keys is None:
            continue
        matches = [s for _, s in keys.iter(data.decode("utf-16-le")) if len(s.columns) == len(data)]
        if not matches:
            continue
        assert len(matches) == 1
        shape = matches[0]
        records.append([h, data.hex(), [variant(v) for v in shape.variants], shape.area, shape.anchor, shape.clipped])
        if shape.anchor:
            key = tuple((ord(c) >> ((h - 8) // 2)) & 255 for c in data.decode("utf-16-le"))
            seeds.setdefault(key, set()).add(h)
            if h == 12 and shape.variants[0].face == 1:
                key = tuple((ord(c) >> 3) & 255 for c in data.decode("utf-16-le"))
                seeds.setdefault(key, set()).add(10)
    seedrows = [[list(k), sorted(h)] for k, h in seeds.items()]
    for k, h in seedrows:
        assert [v for _, v in idx.anchor.iter("".join(map(chr, k))) if v[0] == len(k)] == [(len(k), tuple(h))]
    parts = {
        "cells": [[f, ch, int(m.shape[1]), int(m.shape[0]), m.astype(np.uint8).tobytes().hex()] for f, ch, m in cells],
        "shapes": records, "seeds": seedrows,
        "initials": [[f, d.hex(), v] for (f, d), v in initials.items()],
        "runs": [[a, h, w, list(o), [[c, list(e)] for c, e in sorted(r)]] for (a, h, w, o), r in runs.items()],
        "digits": [[d.hex(), c] for d, c in digits.items()],
    }
    return {**{k: digest(v) for k, v in parts.items()}, "provider": provider, "revision": REVISION}


def locator_oracle(old, np, cells, font_mode, provider):
    old._glyphs = lambda wanted=None: (g for g in cells if wanted is None or g[1] in wanted)
    old.font_index.cache_clear()
    idx = old.font_index()
    rng = np.random.default_rng(788)
    inputs = []

    def case(name, pal, src):
        src, pal = np.asarray(src, np.uint8), np.asarray(pal, np.uint8)
        planes = list(old._planes(src, pal))
        baselines = [digest([[y, s, k.encode("utf-16-le").hex()] for y, s, k in old._baselines(m, idx.anchor)]) for m in planes]
        rows = []
        for (top, h), hits in old.locate(src, pal).items():
            vals = [[a.left, a.right, a.shape.height, a.shape.columns.hex(), [variant(v) for v in a.shape.variants],
                     a.shape.area, a.shape.anchor, a.shape.clipped] for a in hits]
            vals.sort(key=encode)  # original set membership retained; dict row order retained
            rows.append([top, h, vals])
        inputs.append({"name": name, "width": src.shape[1], "height": src.shape[0], "palette": pal.tolist(),
                       "pixels": base64.b64encode(src.tobytes()).decode(), "planes": [sha(m.tobytes()) for m in planes],
                       "baselines": baselines, "rows_count": len(rows), "hit_count": sum(len(r[2]) for r in rows),
                       "rows_sha256": sha(encode(rows))})

    pal = np.asarray([[13,20,90],[240,240,240],[8,8,8],[98,21,33],[215,180,30],[160,160,160],
                      [80,21,40],[80,180,200],[40,180,80],[173,39,85]]+[[i,i//2,3*i%256] for i in range(246)], np.uint8)
    text = "文字確認通常攻撃項目選択日本語ひらがな１２３０ＡＢＣ。・"
    fonts = [dict(), dict()]
    for face, c, m in old._glyphs(set(text)):
        if face == 0:
            fonts[0].setdefault(c,m)
            fonts[1][c] = m
    if font_mode == "all":
        fonts += [{c: m for f, c, m in cells if f == face and c in text} for face in range(1,5)]
        if any(not f for f in fonts[2:]):
            raise SystemExit("actual installed Windows all-five profiles are required for --locator-fonts all")

    def draw(src, txt, x, y, pen=1, shadow=None, edition=0):
        mask = []
        for ch in txt:
            glyph = fonts[edition][ch]
            yy, xx = np.nonzero(glyph)
            mask.extend((int(y+b),int(x+a)) for b,a in zip(yy,xx))
            x += glyph.shape[1]
        if shadow is not None:
            for yy,xx in mask:
                if 0 <= yy+1 < src.shape[0] and 0 <= xx+1 < src.shape[1]:
                    src[yy+1,xx+1] = shadow
        for yy,xx in mask:
            if 0 <= yy < src.shape[0] and 0 <= xx < src.shape[1]:
                src[yy,xx] = pen

    case("tiny", pal[:2], [[0,1,0],[1,0,1],[0,1,0],[1,0,1],[0,1,0]])
    for n in [2,3,8,16,17,32,64,256]:
        for j in range(3):
            case(f"random_palette_{n}_{j}", pal[:n], rng.integers(0,n,(21+j,37+j),dtype=np.uint8))
    for i in range(8):
        src = np.full((45+i,120+i),i%4,np.uint8)
        draw(src,"文字確認",4,3,4+i%2,2,i%2)
        draw(src,"通常攻撃",8,18,1,2,(i+1)%2)
        draw(src,"項目選択",42,32,6,2,i%2)
        case(f"glyph_planes_{i}", pal, src)
    src = np.full((35,72),0,np.uint8)
    draw(src,"文字確認",0,-2); draw(src,"通常攻撃",50,29)
    case("glyph_frame_clip",pal,src)
    src = np.full((35,80),0,np.uint8)
    draw(src,"文字確認",15,9); draw(src,"項目選択",21,24); src[9:18,8]=1
    case("glyph_neighbours",pal,src)
    src = np.zeros((280,2048),np.uint8); step=max(64,512*1024//src.shape[1])
    draw(src,"文字確認",5,step-4,1,2); draw(src,"通常攻撃",100,step+1,1,2); draw(src,"項目選択",1000,step-11,5,2)
    case("wide_stripe_seam",pal,src)
    if font_mode == "all":
        for i in range(2,6):
            src = np.zeros((88,180), np.uint8)
            draw(src,"文字確認",4,4,1,2,i); draw(src,"通常攻撃",4,25,4,2,i)
            draw(src,"項目選択",31,46,1,2,i); draw(src,"ひらがな。１２３",2,68,5,2,i)
            case(f"actual_face_{i-1}_ordinary",pal,src)
    argsorts = []
    for n in [1,2,16,17,32,255,256]:
        for seed in range(6):
            a=rng.integers(0,1+seed,n,dtype=np.int64); b=rng.integers(0,10,n,dtype=np.int64); ratio=b/np.sqrt(a+1)
            argsorts.append({"int":a.tolist(),"float":ratio.tolist(),"int_order":a.argsort().tolist(),"float_order":ratio.argsort().tolist()})
    return {"revision":REVISION, "font_mode":font_mode, "provider":provider, "sources":inputs, "argsorts":argsorts}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-root",type=Path,required=True); parser.add_argument("--output-dir",type=Path,required=True)
    parser.add_argument("--locator-fonts",choices=("misaki","all"),default="misaki")
    args=parser.parse_args(); root=args.legacy_root.resolve(); check_old_root(root)
    if os.name != "nt":
        # The historical Windows 1.26.4 sort dispatch is scalar. Explicitly
        # disable Linux SIMD dispatch to make equal-valued index order exact.
        os.environ.setdefault("NPY_DISABLE_CPU_FEATURES",SCALAR_DISABLED)
    sys.path.insert(0,str(root))
    import numpy as np
    import PIL
    from PIL import features
    from core.utils import file_system
    file_system._picture_worker_resource_root=str(root)
    from core.engines import rm_small_text as old
    import ahocorasick
    if np.__version__ != "1.26.4" or version("pyahocorasick") != "2.3.1" or old.Automaton is not ahocorasick.Automaton:
        raise SystemExit("original NumPy 1.26.4 and native pyahocorasick 2.3.1 are required")
    if os.name != "nt" and any(np.core._multiarray_umath.__cpu_features__.get(k) for k in ("AVX512_SKX", "AVX2")):
        raise SystemExit("Linux NumPy SIMD argsort must be disabled before loading NumPy")
    cells = list(old._glyphs())
    fontdir=Path(os.environ.get("WINDIR","C:/Windows"))/"Fonts"
    provider={"python":sys.version.split()[0],"pillow":PIL.__version__,"freetype":features.version_module("freetype2"),
              "raqm":features.check_feature("raqm"),"numpy":np.__version__,"automaton":str(old.Automaton),"synthetic":False,
              "font_sha256":{n:sha((fontdir/n).read_bytes()) for n in ("msgothic.ttc","msmincho.ttc") if (fontdir/n).is_file()},
              "cell_counts_by_face":{str(i):sum(f==i for f,_,_ in cells) for i in range(5)}}
    original_shapes=old._font_shapes
    args.output_dir.mkdir(parents=True,exist_ok=True)
    font=font_oracle(old,np,PIL,cells,provider)
    (args.output_dir/"font.json").write_text(json.dumps(font,ensure_ascii=False,indent=2),encoding="utf-8")
    old._font_shapes=original_shapes
    loc_cells=[g for g in cells if args.locator_fonts=="all" or g[0]==0]
    loc=locator_oracle(old,np,loc_cells,args.locator_fonts,provider)
    (args.output_dir/"locator.json").write_bytes(encode(loc))
    print("f788 font inventories", {k:v for k,v in font.items() if k not in {"provider","revision"}})
    print("f788 locator",len(loc["sources"]),"images",len(loc["argsorts"]),"argsort controls")


if __name__=="__main__": main()
