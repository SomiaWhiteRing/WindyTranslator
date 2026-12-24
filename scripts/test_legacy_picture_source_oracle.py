"""Prove the original Python file is the exact pinned Git source.

Git may check an LF text blob out with CRLF on Windows. Accept only that
whole-file checkout transformation, and only when Git's clean conversion
reproduces the pinned blob. Any other edit remains an error.
"""
import hashlib
from pathlib import Path
import subprocess


def original_source_identity(root, repo, revision, name, module):
    source = Path(module.__file__).resolve()
    assert source == (Path(root) / name).resolve(), f"Unexpected imported original source: {source}"
    actual = source.read_bytes()
    git = ["git", "-C", str(repo)]
    expected = subprocess.check_output([*git, "show", f"{revision}:{name}"])
    oid = subprocess.check_output([*git, "rev-parse", f"{revision}:{name}"]).decode("ascii").strip()
    eol = "exact"
    if actual != expected:
        # No universal-newline or whitespace normalization: only the precise
        # LF blob -> full CRLF checkout allowed by this repository's filter.
        assert b"\r" not in expected and actual == expected.replace(b"\n", b"\r\n"), name
        clean_oid = subprocess.check_output(
            [*git, "hash-object", f"--path={name}", "--stdin"], input=actual
        ).decode("ascii").strip()
        assert clean_oid == oid, f"Git clean conversion differs for {name}: {clean_oid} != {oid}"
        assert compile(actual, name, "exec") == compile(expected, name, "exec"), name
        eol = "git-proved-crlf"
    return {
        "git_blob": oid,
        "blob_sha256": hashlib.sha256(expected).hexdigest(),
        "checkout_sha256": hashlib.sha256(actual).hexdigest(),
        "checkout_form": eol,
    }
