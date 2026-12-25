"""Generate the old Python reference for this particular fixture; no translators or game writers."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

revision = "6f9af607a4c9ce3606f928fa699076481bee1909"
checkout = Path(sys.argv[1]).resolve()
if subprocess.check_output(["git", "-C", str(checkout), "rev-parse", "HEAD"], text=True).strip() != revision:
    raise SystemExit("Provide the unmodified historical checkout at " + revision)
sys.path.insert(0, str(checkout))
from core.engines import wolf

base = Path(__file__).resolve().parent
documents = json.loads((base / "roundtrip.json").read_text("utf-8"))
rows = []
with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    for name, document in documents.items():
        path = root / name
        path.parent.mkdir(exist_ok=True)
        path.write_text(json.dumps(document, ensure_ascii=False), "utf-8")
    usage = wolf._analyze_json_usage(str(root), set())
    for name in sorted(documents):
        for metadata, raw in wolf._json_entries(str(root), str(root / name), usage):
            metadata, text = wolf._encode_wolf_transport(metadata, raw)
            rows.append(dict(file=name, path=metadata["path"], marker=metadata.get("marker", "Message"), value=text, m=metadata))
output = json.dumps(rows, ensure_ascii=False, indent=2) + "\n"
if "--check" in sys.argv[2:]:
    assert (base / "python-v8-expected.json").read_text("utf-8") == output
else:
    (base / "python-v8-expected.json").write_text(output, "utf-8")


# The independent dispatch oracle uses the same historical analysis, but records only
# dataflow roles (the roundtrip golden above already checks transport and metadata).
callback_docs = json.loads((base / "callbacks.json").read_text("utf-8"))
with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    for name, document in callback_docs.items():
        path = root / name
        path.parent.mkdir(exist_ok=True)
        path.write_text(json.dumps(document, ensure_ascii=False), "utf-8")
    usage = wolf._analyze_json_usage(str(root), set())
    callback_rows = [
        [name, metadata["path"], metadata.get("marker", "Message"), text]
        for name in sorted(callback_docs)
        for metadata, text in wolf._json_entries(str(root), str(root / name), usage)
    ]
callback_output = json.dumps(callback_rows, ensure_ascii=False, indent=1) + "\n"
if "--check" in sys.argv[2:]:
    assert (base / "callbacks-python-v8.json").read_text("utf-8") == callback_output
else:
    (base / "callbacks-python-v8.json").write_text(callback_output, "utf-8")


# Bound comparison expressions must keep the precise identifier owner and reference paths.
typed_results = {}
for expression in ("<choice>泉の鍵|灯の鍵", "泉の鍵"):
    import copy
    typed_docs = copy.deepcopy(documents)
    commands = typed_docs["maps/Room.json"]["events"][0]["pages"][0]["list"]
    commands.insert(14, {"code": 112, "intArgs": [1, 1600013], "stringArgs": [expression], "indent": 0})
    for index, command in enumerate(commands):
        command["index"] = index
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        for name, document in typed_docs.items():
            path = root / name
            path.parent.mkdir(exist_ok=True)
            path.write_text(json.dumps(document, ensure_ascii=False), "utf-8")
        usage = wolf._analyze_json_usage(str(root), set())
        entries = wolf._json_entries(str(root), str(root / "databases/DataBase.json"), usage)
        metadata = next(m for m, raw in entries if raw == "泉の鍵")
        typed_results[expression] = [metadata["marker"], metadata["identifier_reference_complete"], metadata["identifier_references"]]
typed_output = json.dumps(typed_results, ensure_ascii=False, indent=1) + "\n"
if "--check" in sys.argv[2:]:
    assert (base / "typed-python-v8.json").read_text("utf-8") == typed_output
else:
    (base / "typed-python-v8.json").write_text(typed_output, "utf-8")
