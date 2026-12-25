"""Build the offline RTP collection from the six source ZIPs."""
from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import struct
import tempfile
import zipfile


REPO_ROOT = Path(__file__).resolve().parents[1]
COLLECTION_FILENAME = "rtp-content.zip"
PACK_IDS = ("2000", "2000en", "2000fix", "2003", "2003steam", "2003zh_tw")


_EOCD_SIGNATURE = b"PK\x05\x06"
_CENTRAL_DIR_SIGNATURE = b"PK\x01\x02"
_EOCD_MIN_SIZE = 22
_MAX_ZIP_COMMENT = 65535


def _read_raw_zip_filenames(zip_path):
    """读取 ZIP 中央目录里的原始文件名字节。"""
    with open(zip_path, "rb") as fh:
        fh.seek(0, os.SEEK_END)
        file_size = fh.tell()
        tail_size = min(file_size, _EOCD_MIN_SIZE + _MAX_ZIP_COMMENT)

        fh.seek(file_size - tail_size)
        tail = fh.read(tail_size)
        eocd_index = tail.rfind(_EOCD_SIGNATURE)
        if eocd_index == -1:
            raise zipfile.BadZipFile(f"无法在 {zip_path} 中找到 EOCD。")

        _, disk_no, central_dir_disk_no, _, total_entries, central_dir_size, central_dir_offset, _ = struct.unpack_from(
            "<4s4H2LH",
            tail,
            eocd_index,
        )
        if disk_no or central_dir_disk_no:
            raise zipfile.BadZipFile(f"不支持分卷 ZIP: {zip_path}")

        fh.seek(central_dir_offset)
        remaining = central_dir_size
        raw_names = []

        while remaining > 0:
            header = fh.read(46)
            if len(header) != 46 or not header.startswith(_CENTRAL_DIR_SIGNATURE):
                raise zipfile.BadZipFile(f"{zip_path} 的中央目录损坏。")

            fields = struct.unpack("<4s6H3L5H2L", header)
            filename_len = fields[10]
            extra_len = fields[11]
            comment_len = fields[12]

            raw_names.append(fh.read(filename_len))
            fh.seek(extra_len + comment_len, os.SEEK_CUR)
            remaining -= 46 + filename_len + extra_len + comment_len

        if len(raw_names) != total_entries:
            raise zipfile.BadZipFile(
                f"{zip_path} 的中央目录条目数不一致: 期望 {total_entries}，实际 {len(raw_names)}。"
            )

        return raw_names


def _write_member(archive: zipfile.ZipFile, name: str, data: bytes):
    info = zipfile.ZipInfo(name, date_time=(2000, 1, 1, 0, 0, 0))
    info.compress_type = zipfile.ZIP_DEFLATED
    archive.writestr(info, data, compresslevel=9)


def pack_rtp_collection(source_dir: Path) -> Path:
    source_dir = Path(source_dir)
    output = source_dir / COLLECTION_FILENAME
    manifest = {"schema": 1, "packs": {}}
    seen = set()
    source_bytes = entry_count = 0
    temporary = tempfile.NamedTemporaryFile(dir=source_dir, suffix=".tmp", delete=False)
    temporary.close()
    try:
        with zipfile.ZipFile(temporary.name, "w") as destination:
            for pack_id in PACK_IDS:
                source = source_dir / f"{pack_id}.zip"
                raw_names = _read_raw_zip_filenames(source)
                source_bytes += source.stat().st_size
                entries = []
                with zipfile.ZipFile(source) as archive:
                    infos = archive.infolist()
                    if len(infos) != len(raw_names):
                        raise ValueError(f"RTP 文件清单不一致: {source.name}")
                    for info, raw_name in zip(infos, raw_names):
                        entry = {"name": base64.b64encode(raw_name).decode("ascii"), "directory": info.is_dir()}
                        if not info.is_dir():
                            data = archive.read(info)
                            digest = hashlib.sha256(data).hexdigest()
                            entry.update(sha256=digest, size=len(data))
                            if digest not in seen:
                                _write_member(destination, f"blobs/{digest}", data)
                                seen.add(digest)
                            entry_count += 1
                        entries.append(entry)
                manifest["packs"][pack_id] = entries
            _write_member(destination, "manifest.json", json.dumps(manifest, separators=(",", ":")).encode("utf-8"))
        os.replace(temporary.name, output)
    finally:
        Path(temporary.name).unlink(missing_ok=True)
    print(f"RTP: {entry_count} files, {len(seen)} unique contents; {source_bytes:,} -> {output.stat().st_size:,} bytes")
    return output


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=REPO_ROOT / "modules" / "RTPCollection")
    args = parser.parse_args()
    pack_rtp_collection(args.source)
