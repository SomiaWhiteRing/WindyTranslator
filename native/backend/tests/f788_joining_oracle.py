#!/usr/bin/env python3
"""Emit ordered original f788 joining stage results for explicitly supplied inputs.

The manifest is JSON {"records": [{"id":"...", "pixels":[[...]],
"palette":[[r,g,b],...]}, ...]}. The pixels must be the actual supplied
indexed matrix, not a reconstructed missing region. A record can instead
provide ordered "rows": [{"top":0,"size":8,"hits":[{"left":0,"right":1,
"shape":{"height":8,"columns":[1,0],"variants":[{"face":0,"char":"一",
"bearing":0,"advance":8,"bold":false,"cropped_bottom":[],"missing_column":0}],
"area":1,"anchor":false,"clipped":false}}]}]. Here shape.columns is the
original LE byte string; supplying actual rows isolates joining from the
locator. An optional pixels matrix enables the pixel-dependent later stages. A record
can instead provide ordered "text_rows": [[x,y,text], ...] to isolate the
original paragraph grouping without pixel-dependent candidates. With actual
"pixels" (or an explicitly synthetic test image), "field_inputs" may supply
original Line records to compare field segmentation independently of the
prior line-selection stage.

Provide --manifest and --output. Run with PYTHONHASHSEED=0 if reproducible
cross-process iteration of the old unordered Hit sets is desired (all original
ordered downstream outputs are compared without normalization). The Rust tests
read the resulting file through WINDY_LEGACY_JOINING_ORACLE. The exact Git revision below is loaded at
runtime; no historical layout cache or private asset is embedded in this
script. By default only the licensed bitmap font archive is used; a system
font directory can be supplied explicitly with --windows-root when running
on an authorized environment. The original Python automaton's bundled
fallback is available when the C provider is not installed, and reported.
"""
import argparse
import ast
from collections import defaultdict
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import types

import numpy as np

REV = "f788f226632c3a51559a296a7ea30961b134e8eb"


def load_original(repo, modules, windows_root):
    def show(path):
        return subprocess.check_output(["git", "-C", str(repo), "show", f"{REV}:{path}"]).decode("utf-8")

    def module(name, source=None):
        result = types.ModuleType(name)
        result.__file__ = f"<{REV}:{name}>"
        sys.modules[name] = result
        if source is not None:
            exec(compile(source, result.__file__, "exec"), result.__dict__)
        return result

    for name in ("core", "core.engines", "core.utils"):
        module(name).__path__ = []
    module("core.utils.file_system").get_modules_path = lambda: str(modules)
    # Load the unchanged property functions, not the unrelated full text
    # module's UI/dependency graph.
    tree = ast.parse(show("core/utils/text_processing.py"))
    names = {"KANA_LETTER_RE", "CJK_RE", "_DECORATIVE_HANDS_RE", "contains_japanese_kana", "has_japanese_letters"}
    nodes = []
    for node in tree.body:
        if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name) and node.targets[0].id in names:
            nodes.append(node)
        if isinstance(node, ast.FunctionDef) and node.name in names:
            nodes.append(node)
    properties = module("core.utils.text_processing")
    properties.re = re
    exec(compile(ast.Module(body=nodes, type_ignores=[]), f"<{REV}:unicode properties>", "exec"), properties.__dict__)
    try:
        import ahocorasick  # noqa: F401; old original module chooses this provider
    except ImportError:
        sys._is_gil_enabled = lambda: False  # select the actual bundled f788 fallback
    module("core.engines.exact_patterns", show("core/engines/exact_patterns.py"))
    if windows_root is None:
        missing_root = tempfile.TemporaryDirectory(prefix="f788-bitmap-only-")
        os.environ["WINDIR"] = missing_root.name
    else:
        missing_root = None
        os.environ["WINDIR"] = str(windows_root)
    rm = module("core.engines.rm_small_text", show("core/engines/rm_small_text.py"))
    j = module("core.engines.picture.joining", show("core/engines/picture/joining.py"))
    return rm, j, missing_root


def variant(v):
    return {"face": v.face, "char": v.char, "bearing": v.bearing, "advance": v.advance, "bold": v.bold,
            "cropped_bottom": list(v.cropped_bottom), "missing_column": v.missing_column}


def hit(h):
    s = h.shape
    return {"left": h.left, "right": h.right, "shape": {"height": s.height, "columns": list(s.columns),
            "variants": [variant(v) for v in s.variants], "area": s.area, "anchor": s.anchor, "clipped": s.clipped}}


def letter(c):
    return {"hit": hit(c.hit), "variant": variant(c.variant), "dy": c.dy}


def line(l):
    return {"top": int(l.top), "size": int(l.size), "letters": [letter(c) for c in l.letters],
            "column_end": l.column_end, "column_start": l.column_start, "strip": l.strip, "box": list(l.box), "text": l.text}


def decode_hit(rm, v):
    s = v["shape"]
    variants = tuple(rm.Variant(x["face"], x["char"], x["bearing"], x["advance"], x.get("bold", False),
                                bytes(x.get("cropped_bottom", [])), x.get("missing_column", 0)) for x in s["variants"])
    return rm.Hit(v["left"], v["right"], rm.Shape(s["height"], bytes(s["columns"]), variants, s["area"], s["anchor"], s.get("clipped", False)))


def decode_line(rm, j, value):
    def decode_letter(v):
        h = decode_hit(rm, v["hit"])
        x = v["variant"]
        original = rm.Variant(x["face"], x["char"], x["bearing"], x["advance"], x.get("bold", False),
                              bytes(x.get("cropped_bottom", [])), x.get("missing_column", 0))
        return j.Letter(h, original, v.get("dy", 0))
    return j.Line(value["top"], value["size"], tuple(map(decode_letter, value["letters"])),
                  value.get("column_end"), value.get("column_start", 0), value.get("strip", False))


def marks_value(marks):
    return [[h, b, [list(p) for p in values]] for (h, b), values in marks.items()]


def capture(j, source_id, kind, rows, pixels):
    marks = defaultdict(list)
    result = []
    for (top, size), hits in rows.items():
        h = list(hits)
        parts = j._parts(top, size, h, rows, marks)
        q = {"top": top, "size": size, "input": [hit(a) for a in h],
             "disjoint": [hit(a) for a in j._disjoint(h)], "parts": [[hit(a) for a in v] for v in parts],
             "variants": [[letter(a) for a in j._variants(v)] for v in parts]}
        if pixels is not None:
            counter = j._counter_labels(parts, top, size, pixels)
            q["counter"] = None if counter is None else [line(a) for a in counter]
        result.append(q)
    record = {"source_id": source_id, "kind": kind, "rows": result, "marks": marks_value(marks)}
    if pixels is not None:
        record["pixels"] = pixels.tolist()
        column_calls, step_calls = [], []
        original_column, original_step = j._column_label, j._stepped

        def observed_column(l, values, marks):
            out = original_column(l, values, marks)
            column_calls.append({"input": line(l), "output": line(out), "values": [
                [size, right, list(shape), [list(p) for p in sorted(positions)]] for (size, right, shape), positions in values.items()],
                "marks": marks_value(marks)})
            return out

        def observed_step(ls):
            result = list(original_step(ls))
            step_calls.append({"input": [line(v) for v in ls], "output": [line(v) for v in result]})
            return iter(result)

        j._column_label, j._stepped = observed_column, observed_step
        try:
            record["lines"] = [line(a) for a in j.lines(rows, pixels)]
        finally:
            j._column_label, j._stepped = original_column, original_step
        record["column_calls"], record["step_calls"] = column_calls, step_calls
        candidates = list(j.candidates(rows, pixels))
        record["candidates"] = [line(a) for a in candidates]
        record["field_lines"] = [[line(a) for a in j.field_lines(l, pixels)] for l in candidates]
        record["unresolved"] = [line(j.unresolved(l, pixels)) for l in candidates]
        record["without_art"] = [line(trimmed) if (trimmed := j.without_art(l, pixels)) is not None else None for l in candidates]
        if candidates:
            record["interrupted"] = j.interrupted(candidates)
        text_rows = sorted([(l.box[0], l.box[1], l.text) for l in candidates], key=lambda row: (row[1], row[0]))
        record["text_rows"] = text_rows
        record["paragraphs"] = list(j.paragraphs(text_rows))
    return record


def synthetic_controls(rm, j):
    """Auxiliary branch tests drawn from the original licensed Misaki cells.

    These are explicitly constructed Line inputs, never natural acceptance
    counts or replacements for actual original-index source comparisons.
    """
    examples = [
        ("button", "[確認][終了]", {}),
        ("wide-controls", "［確認］［終了］", {}),
        ("framed", "●確認●項目", {}),
        ("arrow-control", "<確認[選択]終了>", {}),
        ("stars-caption", "評価:★★★", {}),
        ("digit-unit", "長:12m", {}),
        ("blank-caption", "番号:", {}),
        ("ordinary-bracket", "説明[確認]次", {}),
        ("ordinary-colon", "説明:確認", {}),
        ("half-gap", "ABCD", {2: 4}),
        ("closed-separated", "確認終了", {2: 8}),
        ("weak-edge-foreign", "◆確認項目", {}),
        ("weak-edge-same", "◆確認項目", {}),
    ]
    wanted = set("".join(text for _, text, _ in examples))
    cells = {}
    for face, char, cell in rm._glyphs(wanted):
        if face == 0:
            cells.setdefault(char, cell)
    if wanted.difference(cells):
        raise ValueError("required original Misaki control test glyph cells missing")
    font = rm.font_index().full[8]
    for name, value, gaps in examples:
        letters = []
        x = 2
        for i, ch in enumerate(value):
            x += gaps.get(i, 0)
            cell = cells[ch]
            left, right = map(int, np.flatnonzero(cell.any(0))[[0, -1]])
            right += 1
            columns = ((1 << np.arange(8, dtype=np.uint16)) @ cell[:, left:right]).astype("<u2")
            shape = font.get(columns.tobytes().decode("utf-16-le"))
            variant = rm.Variant(0, ch, left, cell.shape[1])
            if variant not in shape.variants:
                raise ValueError("original control cell absent from the complete old font index")
            letters.append(j.Letter(rm.Hit(x + left, x + right, shape), variant))
            x += cell.shape[1]
        pixels = np.zeros((8, x + 2), dtype=np.uint8)
        for i, c in enumerate(letters):
            mask = c.hit.shape.mask().astype(bool)
            tile = pixels[:, c.hit.left:c.hit.right]
            if name == "weak-edge-foreign" and i == 0:
                for k, (y, x) in enumerate(zip(*np.where(mask))):
                    tile[y, x] = 3 + k % 4
            else:
                tile[mask] = 1
        if name == "weak-edge-same":
            pixels[:3, 1] = [3, 4, 5]
        if name == "closed-separated":
            a, b = letters[1], letters[2]
            pixels[:, (a.hit.right + b.hit.left) // 2] = 5
        yield {"id": f"synthetic-licensed-Misaki-control-{name}",
               "pixels": pixels.tolist(), "field_inputs": [line(j.Line(0, 8, tuple(letters)))]}

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[3])
    parser.add_argument("--modules", type=Path)
    parser.add_argument("--windows-root", type=Path)
    parser.add_argument("--manifest", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--synthetic-controls", action="store_true", help="append auxiliary original Misaki positional-control tests")
    args = parser.parse_args()
    rm, j, missing_font_root = load_original(args.repo, args.modules or args.repo / "modules", args.windows_root)
    manifest = json.loads(args.manifest.read_bytes())
    output = []
    inputs = list(manifest["records"])
    if args.synthetic_controls:
        inputs.extend(synthetic_controls(rm, j))
    for rec in inputs:
        if "text_rows" in rec and "rows" not in rec and "pixels" not in rec:
            text_rows = rec["text_rows"]
            output.append({"source_id": rec["id"], "kind": "supplied_text_rows_same_input",
                           "rows": [], "marks": [], "text_rows": text_rows,
                           "paragraphs": list(j.paragraphs(text_rows))})
            continue
        pixels = np.asarray(rec["pixels"], dtype=np.uint8) if "pixels" in rec else None
        if "field_inputs" in rec:
            if pixels is None:
                raise ValueError("field inputs require explicit pixel matrix")
            field_inputs = [decode_line(rm, j, q) for q in rec["field_inputs"]]
            output.append({"source_id": rec["id"], "kind": "supplied_field_lines_same_input",
                           "rows": [], "marks": [], "field_pixels": pixels.tolist(),
                           "field_inputs": [{"input": line(v), "output": [line(q) for q in j.field_lines(v, pixels)],
                                             "without_art": None if (t := j.without_art(v, pixels)) is None else line(t)}
                                            for v in field_inputs]})
            continue
        if "rows" in rec:
            rows = { (row["top"], row["size"]): [decode_hit(rm, h) for h in row["hits"]] for row in rec["rows"] }
            kind = ("trace_actual_bounded_crop_same_input" if rec.get("source_scope") == "bounded_crop" else
                    "trace_actual_full_source_same_input") if pixels is not None else "trace_same_input"
        else:
            if pixels is None:
                raise ValueError("actual source matrix required when no ordered Hit rows are supplied")
            palette = np.asarray(rec["palette"], dtype=np.uint8)[:, :3]
            rows = rm.locate(pixels, palette)
            kind = "legacy_natural_original_crop_misaki" if args.windows_root is None else "legacy_natural_indexed_source"
        output.append(capture(j, rec["id"], kind, rows, pixels))
    args.output.write_text(json.dumps({"source": REV, "oracle_automaton": str(rm.Automaton.__module__), "python_hash_seed": os.environ.get("PYTHONHASHSEED", "process-random"), "records": output}, ensure_ascii=False,
                                     separators=(",", ":")), encoding="utf-8")
    if missing_font_root is not None:
        missing_font_root.cleanup()


if __name__ == "__main__":
    main()
