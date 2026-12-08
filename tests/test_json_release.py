import json
import queue

import pytest

from core.api_clients.deepseek import CompletionResult
from core.config import DEFAULT_TRANSLATE_CONFIG
from core.tasks.json_creation import run_create_json
from core.tasks.json_release import (
    _apply_translations_to_file,
    _validate_translation_json_schema,
    run_release_json,
)
from core.tasks.translation_runtime import translate_batch


def test_validate_translation_json_schema_rejects_path_traversal():
    errors = _validate_translation_json_schema(
        {"../outside.txt": {"原文": {"text": "译文"}}},
        '{"../outside.txt": {}}',
    )

    assert len(errors) == 1
    assert "StringScripts 内相对路径" in errors[0]["message"]


def test_run_release_json_releases_translation_successfully(tmp_path):
    game_path = tmp_path / "Game"
    (game_path / "StringScripts_Origin").mkdir(parents=True)
    (game_path / "StringScripts").mkdir()
    (game_path / "StringScripts_Origin" / "Map001.txt").write_text("#Name#\n原文\n", encoding="utf-8")
    json_path = tmp_path / "translation_translated.json"
    json_path.write_text('{"Map001.txt": {"原文": {"text": "译文", "status": "success"}}}', encoding="utf-8")

    assert run_release_json(str(game_path), str(tmp_path), str(json_path), queue.Queue()) is True
    assert (game_path / "StringScripts" / "Map001.txt").read_text(encoding="utf-8") == "#Name#\n译文\n"


def test_apply_translations_write_failure_keeps_original(tmp_path, monkeypatch):
    path = tmp_path / "Map001.txt"
    original = "#Message#\n原文\n##\n"
    path.write_text(original, encoding="utf-8")
    monkeypatch.setattr("core.tasks.json_release.os.replace", lambda *_args: (_ for _ in ()).throw(OSError("locked")))

    try:
        _apply_translations_to_file(str(path), {"原文": {"text": "译文"}})
    except OSError as error:
        assert "locked" in str(error)
    else:
        raise AssertionError("write failure must propagate")

    assert path.read_text(encoding="utf-8") == original


@pytest.mark.parametrize("newline", ["\n", "\r\n"])
def test_stringpicture_pipeline_preserves_each_occurrences_blank_lines(tmp_path, newline):
    game = tmp_path / "Game"
    works = tmp_path / "Works"
    scripts = game / "StringScripts"
    backup = game / "StringScripts_Origin"
    scripts.mkdir(parents=True)
    backup.mkdir()
    # The exporter adds one separator newline in addition to the picture's
    # actual text. These three pictures share a translation, not their height.
    original = "".join(
        "#StringPicture#\nアイテム" + "\n" * (blank_lines + 1) + "##\n"
        for blank_lines in (0, 1, 9)
    )
    raw = original.replace("\n", newline).encode("utf-8")
    for folder in (scripts, backup):
        (folder / "Common0025.txt").write_bytes(raw)
    messages = queue.Queue()
    run_create_json(str(game), str(works), messages)
    extracted_path = works / "Game/untranslated/translation.json"
    extracted = json.loads(extracted_path.read_text(encoding="utf-8"))["Common0025.txt"]
    # Keep existing JSON keys usable, including translations made before the fix.
    assert list(extracted) == ["アイテム"]

    class Client:
        calls = 0

        def complete(self, model, messages, **kwargs):
            self.calls += 1
            return CompletionResult(
                content=json.dumps({"translations": [{"id": 1, "text": "道具"}]}),
                finish_reason="stop",
            )

    client = Client()
    items = [{"original_json_key": key, **row} for key, row in extracted.items()]
    translated = translate_batch(
        items, [], [], [], client,
        {**DEFAULT_TRANSLATE_CONFIG, "model": "fixture", "_apply_gbk_compatibility_postprocess": False},
    )
    assert client.calls == 1
    assert translated["アイテム"]["text"] == "道具"
    translated_path = tmp_path / "translation_translated.json"
    translated_path.write_text(json.dumps({"Common0025.txt": translated}), encoding="utf-8")

    # Releasing twice must restore from the backup without accumulating padding.
    for _ in range(2):
        assert run_release_json(str(game), str(works), str(translated_path), messages)
        assert (scripts / "Common0025.txt").read_text(encoding="utf-8") == original.replace("アイテム", "道具")
        assert (backup / "Common0025.txt").read_bytes() == raw
    assert not any(kind == "error" for kind, _ in messages.queue)


@pytest.mark.parametrize("translated_suffix", ["", "\n", "\n" * 9, "\n" * 12, "\r\n" * 9])
def test_stringpicture_restores_suffix_without_changing_body(tmp_path, translated_suffix):
    path = tmp_path / "Common0025.txt"
    source = " \u3000アイテム\n\n説明\t\u3000"
    target = " \u3000道具\n\n说明\t\u3000"
    original = "#StringPicture#\n" + source + "\n" * 10 + "##\n"
    path.write_text(original, encoding="utf-8")

    assert _apply_translations_to_file(str(path), {source: {"text": target + translated_suffix}}) == (1, 0)
    assert path.read_text(encoding="utf-8") == original.replace(source, target)


@pytest.mark.parametrize("translations", [
    {},
    {"アイテム": {"text": None}},
    {"アイテム": {"text": ""}},
    {"アイテム": {"text": " \n\t"}},
])
def test_stringpicture_without_translation_keeps_original(tmp_path, translations):
    path = tmp_path / "Common0025.txt"
    original = "#StringPicture#\nアイテム" + "\n" * 10 + "##\n#StringPicture#\n \t\u3000\n\n##\n"
    path.write_text(original, encoding="utf-8")

    assert _apply_translations_to_file(str(path), translations) == (0, 2)
    assert path.read_text(encoding="utf-8") == original


def test_stringpicture_fix_leaves_message_and_choice_formatting_unchanged(tmp_path):
    path = tmp_path / "Common0025.txt"
    original = "#Message#\n原文\n\n##\n#Choice#\n  原文  \n##\n"
    path.write_text(original, encoding="utf-8")

    assert _apply_translations_to_file(str(path), {"原文": {"text": "译文"}}) == (2, 0)
    assert path.read_text(encoding="utf-8") == "#Message#\n译文\n##\n#Choice#\n  译文  \n##\n"
