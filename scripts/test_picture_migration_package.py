#!/usr/bin/env python3
"""Exercise the real packaged WindyTranslator.exe on a self-generated RM200x game.

No game downloads, RTP installation, private fonts, music, model calls, or test-only
recognizer/owner injection. This consumes an already-built CI artifact (directory,
EXE or ZIP), verifies the executable/dependency bytes against its package manifest,
and stages only the bytes needed by this smoke test in a fresh temporary directory.

Windows example:
  python scripts/test_picture_migration_package.py dist/WindyTranslator --expect-commit %GITHUB_SHA% --output picture-smoke.json
A ZIP may be passed instead of the unpacked directory. The caller should retain the
normal full ZIP/package-manifest verification as a separate package-integrity gate.

Use --self-test on Linux to check the synthetic binary/PNG/manifest generators
without claiming the PE executable ran. Font/Pillow parity is a separate CI test.
"""

from __future__ import annotations

import argparse
import base64
import configparser
import copy
from collections import deque
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import queue
import re
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
import zlib


FIXTURE_TITLE = "画像認識検証"


class SmokeError(RuntimeError):
    pass


def require(condition, detail):
    if not condition:
        raise SmokeError(detail)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def source_fingerprint(data):
    return hashlib.blake2b(data, digest_size=32).hexdigest()


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


class Package:
    """Read only the manifest and exact binary/font dependencies being tested."""

    files = (
        "WindyTranslator.exe",
        "_internal/build-info.json",
        "_internal/modules/RPGRewriter/RPGRewriter.exe",
        "_internal/modules/RPGRewriter/Newtonsoft.Json.dll",
        "_internal/modules/EasyRPG/Player.exe",
        "_internal/modules/PictureFonts/misaki-gothic.zip",
    )
    manifest_name = "package-files.json"

    def __init__(self, source, expected_commit, allow_local=False):
        source = Path(source).resolve(strict=True)
        self.archive = None
        self.root = None
        if source.is_file() and source.suffix.lower() == ".zip":
            self.archive = zipfile.ZipFile(source)
            names = self.archive.namelist()
            require(len(names) == len(set(names)), "duplicate ZIP entries")
            self.prefix = "WindyTranslator/"
        else:
            if source.is_file():
                require(source.name.lower() == "windytranslator.exe", "expected WindyTranslator.exe")
                source = source.parent
            if not (source / "WindyTranslator.exe").is_file() and (source / "WindyTranslator/WindyTranslator.exe").is_file():
                source = source / "WindyTranslator"
            require(source.is_dir(), "expected unpacked distribution directory")
            self.root = source
            self.prefix = ""
        self.manifest_raw = self.read(self.manifest_name)
        self.manifest = json.loads(self.manifest_raw)
        self.build_raw = self.read("_internal/build-info.json")
        self.build = json.loads(self.build_raw)
        b = self.build
        require(self.manifest.get("schemaVersion") == 1, "invalid distribution manifest schema")
        require(b.get("schemaVersion") == 1 and b.get("target") == "windows-x64", "invalid Windows build identity")
        require(b.get("applicationBuildId") == self.manifest.get("applicationBuildId"), "manifest/build identity mismatch")
        commit = b.get("commit", "")
        require(re.fullmatch(r"[0-9a-f]{40}", commit), "missing full source commit")
        if expected_commit:
            require(commit.lower() == expected_commit.lower(), f"wrong package commit {commit}, expected {expected_commit}")
        if not allow_local:
            require(re.fullmatch(r"windy:" + commit + r":[0-9]+\.[0-9]+", b["applicationBuildId"]), "not a pinned CI package build")
        require(isinstance(self.manifest.get("files"), dict), "missing manifest file list")

    def read(self, relative):
        path = PurePosixPath(relative)
        require(not path.is_absolute() and all(p not in ("", ".", "..") for p in path.parts), "invalid package relative name")
        if self.archive is not None:
            info = self.archive.getinfo(self.prefix + relative)
            require(not info.is_dir() and info.file_size < 128 * 1024 * 1024, "unexpected package member size")
            return self.archive.read(info)
        actual = self.root.joinpath(*path.parts)
        require(actual.is_file() and not actual.is_symlink() and actual.resolve().is_relative_to(self.root.resolve()), "invalid package file")
        return actual.read_bytes()

    def stage(self, destination):
        destination.mkdir(parents=True, exist_ok=False)
        receipt = {}
        for relative in self.files:
            expected = self.manifest["files"].get(relative)
            require(isinstance(expected, dict), f"unlisted required package file: {relative}")
            raw = self.read(relative)
            require(expected.get("size") == len(raw) and expected.get("sha256") == sha(raw), f"package byte verification failed: {relative}")
            path = destination.joinpath(*PurePosixPath(relative).parts)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(raw)
            receipt[relative] = sha(raw)
        # The distribution manifest is metadata, not an assertion that this
        # deliberately minimal stage contains RTP/tools or the update helper.
        (destination / self.manifest_name).write_bytes(self.manifest_raw)
        self.close()
        return receipt

    def close(self):
        if self.archive is not None:
            self.archive.close()
            self.archive = None


def ber(value):
    require(isinstance(value, int) and value >= 0, "invalid LCF integer")
    out = [value & 127]
    value >>= 7
    while value:
        out.append((value & 127) | 128)
        value >>= 7
    return bytes(reversed(out))


def lcf_blob(value):
    return ber(len(value)) + value


def lcf_chunk(tag, value):
    return ber(tag) + lcf_blob(value)


def show_picture(name, slot=1, grid=None, runtime=False, codec="cp932"):
    """Real RM200x ShowPicture opcode; extended grid uses 2003 params 22–25."""
    p = [0] * (30 if grid is not None else 14)
    p[0] = slot
    p[1] = 0
    p[2], p[3], p[5] = 160, 120, 100
    for k in (8, 9, 10, 11):
        p[k] = 100
    if runtime:
        # Same variable-coordinate alternative bank as the independent real
        # LCF role fixture: 48 choices in each of four physical event slots.
        require(grid is None, "runtime fixture must be a legacy single-cell command")
        p = [0] * 14
        p[0], p[1], p[5] = slot, 1, 100
    if grid is not None:
        p[22], p[23], p[24], p[25] = grid
    text = name.encode(codec)
    # EventCommand code, indentation, string parameter, integer vector.
    return ber(11110) + ber(0) + lcf_blob(text) + ber(len(p)) + b"".join(ber(v) for v in p)


def common_events(events, codec="cp932"):
    bank = bytearray(ber(len(events)))
    for number, name, commands in events:
        script = b"".join(commands) + bytes(4)
        bank.extend(ber(number))
        bank.extend(lcf_chunk(0x01, name.encode(codec)))
        bank.extend(lcf_chunk(0x15, ber(len(script))))
        bank.extend(lcf_chunk(0x16, script))
        bank.extend(b"\x00")
    return lcf_blob(b"LcfDataBase") + lcf_chunk(0x19, bytes(bank)) + b"\x00"


class Misaki:
    """Read the actual two licensed source-column archives packaged by Windy."""

    def __init__(self, archive):
        self.editions = {}
        with zipfile.ZipFile(archive) as z:
            for edition in ("2021", "2012"):
                raw = z.read(edition + ".columns")
                require(len(raw) % 13 == 0, "broken packaged bitmap archive")
                cells = {}
                for code, advance, data in struct.iter_unpack("<IB8s", raw):
                    if advance:
                        require(advance <= 8, "invalid bitmap font advance")
                        cells[chr(code)] = data[:advance]
                self.editions[edition] = cells

    def paint(self, raw, width, height, x, y, text, edition="2021", index=1):
        for c in text:
            cols = self.editions[edition][c]
            require(0 <= x and x + len(cols) <= width and 0 <= y and y + 8 <= height, "synthetic text crosses source boundary")
            for dx, value in enumerate(cols):
                for dy in range(8):
                    if value & (0x80 >> dy):
                        raw[(y + dy) * width + x + dx] = index
            x += len(cols)
        return x


def png_chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)


def png8(width, height, pixels):
    require(width * height == len(pixels) and all(v < 2 for v in pixels), "invalid synthetic P8 bitmap")
    data = b"".join(b"\0" + bytes(pixels[y * width : (y + 1) * width]) for y in range(height))
    return (
        b"\x89PNG\r\n\x1a\n"
        + png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 3, 0, 0, 0))
        + png_chunk(b"PLTE", bytes([250, 250, 250, 24, 24, 24]))
        + png_chunk(b"IDAT", zlib.compress(data))
        + png_chunk(b"IEND", b"")
    )


def paeth(a, b, c):
    value = a + b - c
    da, db, dc = abs(value - a), abs(value - b), abs(value - c)
    return a if da <= db and da <= dc else b if db <= dc else c


def decode_png8(data):
    """Exact index/palette comparison, including filter/CRC, not RGB rounding."""
    require(data.startswith(b"\x89PNG\r\n\x1a\n"), "not PNG")
    at, chunks = 8, {}
    while at < len(data):
        require(at + 12 <= len(data), "truncated PNG chunk")
        n = struct.unpack_from(">I", data, at)[0]
        kind = data[at+4:at+8]
        raw = data[at+8:at+8+n]
        require(len(raw) == n and at+12+n <= len(data), "truncated PNG payload")
        crc = struct.unpack_from(">I", data, at+8+n)[0]
        require(crc == zlib.crc32(kind+raw) & 0xFFFFFFFF, "PNG CRC mismatch")
        chunks.setdefault(kind, []).append(raw)
        at += 12+n
    require(len(chunks.get(b"IHDR", [])) == 1 and len(chunks.get(b"PLTE", [])) == 1 and b"IEND" in chunks, "invalid PNG metadata")
    w,h,depth,color,comp,filt,interlace = struct.unpack(">IIBBBBB", chunks[b"IHDR"][0])
    require((depth,color,comp,filt,interlace)==(8,3,0,0,0), "P8 source format changed")
    packed = zlib.decompress(b"".join(chunks[b"IDAT"]))
    require(len(packed)==h*(w+1), "unexpected PNG indexed byte count")
    out = bytearray()
    prior = bytes(w)
    for y in range(h):
        ft = packed[y*(w+1)]
        require(ft<=4, "invalid PNG row filter")
        row = bytearray(packed[y*(w+1)+1:(y+1)*(w+1)])
        for x in range(w):
            a = row[x-1] if x else 0
            b = prior[x]
            c = prior[x-1] if x else 0
            predictor = (0,a,b,(a+b)//2,paeth(a,b,c))[ft]
            row[x] = (row[x]+predictor)&255
        out.extend(row)
        prior = bytes(row)
    palette = chunks[b"PLTE"][0]
    require(max(out, default=0) < len(palette)//3, "index outside palette")
    return w,h,palette,b"".join(chunks.get(b"tRNS",[])),bytes(out)


def preview_rgba_sha(data):
    require(data.startswith(b"\x89PNG\r\n\x1a\n"),"actual preview is not PNG");at=8;chunks={}
    while at<len(data):
        n=struct.unpack_from(">I",data,at)[0];kind=data[at+4:at+8];raw=data[at+8:at+8+n]
        require(len(raw)==n and at+12+n<=len(data),"preview PNG truncated")
        require(struct.unpack_from(">I",data,at+8+n)[0]==(zlib.crc32(kind+raw)&0xffffffff),"preview PNG CRC")
        chunks.setdefault(kind,[]).append(raw);at+=12+n
    w,h,depth,color,comp,filt,interlace=struct.unpack(">IIBBBBB",chunks[b"IHDR"][0]);require((depth,color,comp,filt,interlace)==(8,6,0,0,0),"actual editor preview must be RGBA8")
    pitch=w*4;raw=zlib.decompress(b"".join(chunks[b"IDAT"]));require(len(raw)==h*(pitch+1),"preview RGBA size differs");prior=bytes(pitch);rgba=bytearray()
    for y in range(h):
        ft=raw[y*(pitch+1)];require(ft<=4,"preview filter");row=bytearray(raw[y*(pitch+1)+1:(y+1)*(pitch+1)])
        for x in range(pitch):
            a=row[x-4] if x>=4 else 0;b=prior[x];c=prior[x-4] if x>=4 else 0;v=(0,a,b,(a+b)//2,paeth(a,b,c))[ft];row[x]=(row[x]+v)&255
        rgba.extend(row);prior=row
    return sha(struct.pack("<QQ",w,h)+rgba)


def original_native_rgba_sha(image):
    w,h,palette,trns,pixels=image
    rgba=b"".join(palette[3*i:3*i+3]+bytes([trns[i] if i<len(trns) else 255]) for i in pixels)
    return sha(struct.pack("<QQ",w,h)+rgba)


def generate_game(game, font, source_code="932", ordinary_stem="ordinary", manual=False, duplicate_stem=None):
    codec = "cp932" if source_code=="932" else "gbk"
    title = FIXTURE_TITLE if source_code=="932" else "图像识别验证"
    ordinary_file=ordinary_stem+".png"
    picture = game / "Picture"
    picture.mkdir(parents=True)
    ordinary = bytearray(72*28)
    font.paint(ordinary,72,28,8,8,"項目選択",edition="2021")
    (picture/ordinary_file).write_bytes(png8(72,28,ordinary))
    duplicate_file=None
    if duplicate_stem is not None:
        duplicate_file=duplicate_stem+".png"
        require(duplicate_file!=ordinary_file and not duplicate_stem.isascii(),"same-byte fixture requires another physical non-ASCII source")
        duplicate_stem.encode(codec)
        (picture/duplicate_file).write_bytes((picture/ordinary_file).read_bytes())
        a,b=(picture/ordinary_file).stat(),(picture/duplicate_file).stat()
        require(a.st_ino and b.st_ino and (a.st_dev,a.st_ino)!=(b.st_dev,b.st_ino),"same-byte fixture accidentally shares one physical object")
    frames = bytearray(144*32)
    font.paint(frames,144,32,8,10,"通常攻撃",edition="2021")
    font.paint(frames,144,32,80,10,"項目選択",edition="2012")
    (picture/"framesheet.png").write_bytes(png8(144,32,frames))
    rail = bytearray(48*20)
    for x in range(7,40):
        rail[8*48+x] = 1
    for y in range(8,13):
        rail[y*48+7] = rail[y*48+39] = 1
    (picture/"rail.png").write_bytes(png8(48,20,rail))
    names = [f"runtime{i}" for i in range(48)]
    for name in names:
        cell = bytearray(12*12)
        font.paint(cell,12,12,2,2,"腕")
        (picture/(name+".png")).write_bytes(png8(12,12,cell))
    # Four real repeated program-event banks establish runtime source role
    # evidence independently of the ordinary label and the rail ornament.
    events = [(i+1, "Generated runtime fixture", [show_picture(n,slot=i+1,runtime=True,codec=codec) for n in names]) for i in range(4)]
    ordinary_commands=[show_picture(ordinary_stem,1,codec=codec),
        show_picture("framesheet",2,grid=(2,1,0,1),codec=codec),show_picture("rail",3,codec=codec)]
    if manual:
        # A real old f788 single-glyph *pending* source, not invented owner
        # metadata. The independently run old selection proved the complete
        # original 8x8 source cell only after explicit box selection.
        for i,name in enumerate(("manual", "manual_protected"),4):
            raw=bytearray(48*32);font.paint(raw,48,32,8,8,"腕");(picture/(name+".png")).write_bytes(png8(48,32,raw))
            ordinary_commands.append(show_picture(name,i,codec=codec))
    events.append((5,"Generated ordinary and frame fixture",ordinary_commands))
    if duplicate_stem is not None:
        events.append((6,"Generated independent same-byte source",[show_picture(duplicate_stem,1,codec=codec)]))
    (game/"RPG_RT.ldb").write_bytes(common_events(events,codec))
    (game/"RPG_RT.lmt").write_bytes(lcf_blob(b"LcfMapTree")+bytes(4))
    (game/"RPG_RT.ini").write_bytes(f"[RPG_RT]\r\nGameTitle={title}\r\n".encode(codec))
    return {ordinary_file:"項目選択","ordinary_file":ordinary_file,"duplicate_file":duplicate_file,"title":title,"source_code":source_code,"framesheet.png":{1:"通常攻撃",2:"項目選択"},"runtime":names,"rail":"rail.png","manual":manual}


def child_environment():
    env=os.environ.copy()
    for key in list(env):
        if key=="WINDY_UPDATE_TASK" or key.endswith("_API_KEY") or key in ("OPENAI_API_KEY","GITHUB_TOKEN","GH_TOKEN"):
            env.pop(key,None)
    env["PYTHONIOENCODING"]="utf-8"
    return env


class Backend:
    """Real native stdio protocol, bounded by a monotonic per-operation deadline."""

    def __init__(self, exe, timeout):
        self.timeout=timeout
        self.seq=0
        self.epoch=0
        self.queue=queue.Queue()
        self.log=deque(maxlen=40)
        self.stderr=deque(maxlen=40)
        self.process=subprocess.Popen(
            [str(exe),"--stdio"],cwd=exe.parent,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,
            encoding="utf-8",errors="strict",text=True,bufsize=1,
            creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0),env=child_environment(),
        )
        def stream_stdout():
            try:
                for line in self.process.stdout:
                    self.queue.put(line)
            except (UnicodeError,OSError) as exc:
                self.queue.put(exc)
            finally:
                self.queue.put(None)
        def stream_stderr():
            try:
                for line in self.process.stderr:
                    self.stderr.append(line.strip()[:1000])
            except (UnicodeError,OSError) as exc:
                self.stderr.append(str(exc))
        self.threads=[threading.Thread(target=stream_stdout,daemon=True),threading.Thread(target=stream_stderr,daemon=True)]
        for t in self.threads:t.start()
        try:
            deadline=time.monotonic()+timeout
            while True:
                value=self.read(deadline)
                if value.get("event")=="ready":
                    self.ready=value
                    break
        except BaseException:
            self.close(force=True)
            raise

    def read(self,deadline):
        wait=deadline-time.monotonic()
        require(wait>0,"backend response deadline exceeded")
        try:
            line=self.queue.get(timeout=wait)
        except queue.Empty as exc:
            raise SmokeError("backend response timeout") from exc
        if line is None or isinstance(line,Exception):
            raise SmokeError(f"backend disconnected: {line}; exit={self.process.poll()}; stderr={list(self.stderr)}")
        value=json.loads(line)
        require(isinstance(value,dict),"non-object backend event")
        if value.get("event") in ("log","status","failed","options"):
            self.log.append({k:v for k,v in value.items() if k in ("event","text","title","prompt","kind")})
        return value

    def write(self,value):
        require(self.process.poll() is None,"backend is not running")
        self.process.stdin.write(json.dumps(value,ensure_ascii=False)+"\n")
        self.process.stdin.flush()

    def request(self,op,expect_ok=True,**kwargs):
        self.seq+=1
        if op=="path":self.epoch+=1
        self.write(dict(kwargs,op=op,request_id=self.seq,epoch=self.epoch))
        until=time.monotonic()+self.timeout
        events=[]
        while True:
            value=self.read(until)
            event=value.get("event")
            if event=="options":
                raise SmokeError(f"unexpected modal during {op}/{kwargs.get('name','')}: {value.get('title')}")
            if event=="done" and value.get("request_id")==self.seq:
                self.last_ok=value.get("ok")
                if expect_ok is not None:require(self.last_ok is expect_ok,f"{op}/{kwargs.get('name','')} expected ok={expect_ok}, actual {self.last_ok}: {list(self.log)}")
                return events
            if "png" in value:
                # Keep only an independently decoded RGBA digest, never the
                # preview PNG/base64 payload or a screenshot in the receipt.
                png=value["png"]
                if event=="photo_preview":
                    value["preview_rgba_sha256"]=preview_rgba_sha(base64.b64decode(png,validate=True))
                value={k:v for k,v in value.items() if k!="png"}
            events.append(value)

    def close(self,force=False):
        if self.process.poll() is None and not force:
            try:
                self.write({"op":"close"})
                self.process.stdin.close()
                self.process.wait(timeout=15)
            except (BrokenPipeError,subprocess.TimeoutExpired,SmokeError):
                force=True
        if self.process.poll() is None:
            if os.name=="nt":
                subprocess.run(["taskkill","/PID",str(self.process.pid),"/T","/F"],capture_output=True,text=True,timeout=15,check=False)
            else:
                self.process.kill()
            self.process.wait(timeout=15)
        for t in self.threads:t.join(timeout=2)
        for stream in (self.process.stdout,self.process.stderr,self.process.stdin):
            if stream is not None and not stream.closed:
                try:stream.close()
                except BrokenPipeError:pass


def image_hashes(game):
    return {p.name:sha(p.read_bytes()) for p in sorted((game/"Picture").glob("*.png"))}


def raw_frame_reference(exe,game,probe,timeout,source_code="932"):
    # Independent direct Rewriter check; never supply this file to Windy's
    # actual export. The stdio backend must obtain its own natural index.
    probe.mkdir()
    for name in ("RPG_RT.ldb","RPG_RT.lmt","RPG_RT.ini"):
        (probe/name).write_bytes((game/name).read_bytes())
    # Source resources here are only this script's generated static PNGs.
    # Do not assume a frame exporter never consults its resource directory.
    (probe/"Picture").mkdir()
    for path in (game/"Picture").glob("*.png"):
        (probe/"Picture"/path.name).write_bytes(path.read_bytes())
    index=probe/"frame-index.json"
    cmd=[str(exe),str(probe/"RPG_RT.lmt"),"-export","-pictureframes",str(index),"-readcode",source_code,"-filereadcode",source_code,"-miscreadcode",source_code]
    done=subprocess.run(cmd,cwd=probe,input=b"",stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=timeout,env=child_environment(),creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
    require(done.returncode==0 and index.is_file(), "bundled Rewriter failed to generate actual frame-index file: " + (done.stdout+done.stderr).decode("utf-8",errors="replace")[-2000:])
    data=read_json(index)
    require(isinstance(data,dict),"invalid actual frame-index root")
    matches=[v for k,v in data.items() if Path(str(k).replace("\\","/")).stem.lower()=="framesheet"]
    require(len(matches)==1 and isinstance(matches[0],list) and len(matches[0])==1,"expected one actual ShowPicture frame index")
    observed=matches[0][0]
    require((observed.get("Item1"),observed.get("Item2"))==(2,1) and observed.get("Item3") in (1,2),f"unexpected real frame index: {observed}")
    return observed,sha(index.read_bytes())


def actual_picture_refs(index,name):
    data=read_json(index);stem=Path(name).stem.casefold()
    return [v for k,v in data.items() if Path(str(k).replace("\\","/")).stem.casefold()==stem]


def image_name(value):
    return Path(value.replace("\\","/")).name


def bounds(row):
    x,y,w,h=(row[k] for k in ("x","y","width","height"))
    require(all(isinstance(v,int) for v in (x,y,w,h)) and x>=0 and y>=0 and w>0 and h>0,"invalid actual output field geometry")
    return x,y,x+w,y+h


def rect_tuple(value):
    if isinstance(value,dict):
        return tuple(value[k] for k in ("left","top","right","bottom"))
    return tuple(value)


def json_sha(value):
    return sha(json.dumps(value,ensure_ascii=False,separators=(",",":"),allow_nan=False).encode("utf8"))


def allowed_physical_pixels(row,proof,source):
    # This fixture has a single native index-zero backing and no art. A short
    # target may use the old measured text-space, but outside the original
    # field only independently exposed neighboring original paper qualifies.
    # Do not count the entire text-space / frame rectangle as writable.
    width,height,palette,trns,raw=source
    a,b,c,d=rect_tuple(proof["bounds_px"])
    require(0<=a<c<=width and 0<=b<d<=height,"stored independent native source proof exceeds source")
    ll,tt,rr,bb=rect_tuple(row["limits"]);scale=proof["scale"]
    ll,tt,rr,bb=ll*scale,tt*scale,rr*scale,bb*scale
    allowed={y*width+x for y in range(max(b,tt),min(d,bb)) for x in range(max(a,ll),min(c,rr))}
    f0,f1,f2,f3=rect_tuple(proof["frame_px"])
    if row.get("text_space"):
        l,t,r,bot=(n*scale for n in rect_tuple(row["text_space"]))
        require(f0<=l<r<=f2 and f1<=t<bot<=f3,"old independently measured text-space escaped actual frame")
        for y in range(t,bot):
            for x in range(l,r):
                if a<=x<c and b<=y<d:continue
                nearest_x=min(c-1,max(a,x));nearest_y=min(d-1,max(b,y))
                # Both actual native source points must be identical exposed
                # backing, not only an RGB approximation or hidden ink.
                if raw[y*width+x]==raw[nearest_y*width+nearest_x]==0:allowed.add(y*width+x)
    for role in proof.get("protected_rects_px",[]):
        l,t,r,bot=rect_tuple(role)
        allowed.difference_update(y*width+x for y in range(max(0,t),min(height,bot)) for x in range(max(0,l),min(width,r)))
    return allowed


def verify_actual_source_proof(row,proof,original):
    w,h,palette,trns,raw=decode_png8(original);a,b,c,d=rect_tuple(proof["bounds_px"])
    require(proof["scale"]==1 and 0<=a<c<=w and 0<=b<d<=h,"fixture source transform differs")
    require(proof["source"]["fingerprint"]==source_fingerprint(original) and proof["source"]["width"]==w and proof["source"]["height"]==h,"proof original native identity differs")
    require(proof["render_region_sha256"]==json_sha(row),"actual schema3 stored row hash differs")
    within=[raw[y*w+x] for y in range(b,d) for x in range(a,c)];head=struct.pack("<QQ",c-a,d-b)
    masks=proof["source_mask_sha256"]
    primary=bytes(int(v==1) for v in within);zero=bytes(len(within))
    actual=b"".join(palette[3*v:3*v+3]+bytes([255,1,v]) for v in within)
    paper=(palette[:3]+bytes([255,1,0]))*len(within)
    require(masks["primary"]==sha(head+primary),"actual original primary native mask differs from independent source")
    require(masks["shadow"]==sha(head+zero),"unshadowed source wrongly has effect mask")
    require(masks["native_actual"]==sha(head+actual) and masks["native_paper"]==sha(head+paper),"actual native ink/paper RGBA/index proof differs")
    # Independently read the old packed source cells as well, not merely
    # accepting the proof's self-declared SHA. The fixture is one 8px line.
    packed=zlib.decompress(bytes.fromhex(row["ink"]));bits=bytes((packed[i//8]>>(7-i%8))&1 for i in range(len(within)))
    require(bits==primary,"exact old raw packed source ink differs from the actual image")
    bg=zlib.decompress(bytes.fromhex(row["background"]))
    require(len(bg)>=len(within) and all(v==0 for v in bg),"old source paper does not match true uniform paper")
    require(not proof.get("inline_art") and not proof.get("protected_rects_px"),"unexpected role/inline art in isolated positive fixture")


def validate_scan(game,work,before,fixture,selected_frame,receipt):
    scripts=game/"StringScripts"/"PictureText"
    layout_path=scripts/"layout.json"
    blocks_path=scripts/"blocks.json"
    layout=read_json(layout_path);blocks_data=read_json(blocks_path)
    require(layout.get("schema")==3 and layout.get("reader")=="f788-direct-fresh" and layout.get("id_namespace")=="lp3_" and isinstance(layout.get("assets"),dict),"official package did not emit fresh direct schema3 layout")
    assets=layout["assets"];proofs=layout["source_proofs"]
    require(set(assets)==set(proofs) and all(k.startswith("lp3_") for k in assets),"fresh fields lack independent native proof or new identity namespace")
    environment=layout.get("source_environment",{});profiles=environment.get("measured_fonts",[])
    expected_profiles={(0,8):14047,(1,10):7482,(2,12):7482,(3,12):7482,(4,12):7482}
    actual_profiles={(v.get("face"),v.get("height")):v.get("cells") for v in profiles if re.fullmatch(r"[0-9a-f]{64}",v.get("measured_sha256",""))}
    require(len(profiles)==5 and actual_profiles==expected_profiles,"actual production direct reader did not measure all five complete old source font profiles")
    providers=environment.get("font_source_fingerprints",{})
    require(set(providers)=={"misaki-gothic.zip","msgothic.ttc","msmincho.ttc"} and all(re.fullmatch(r"[0-9a-f]{64}",x) for x in providers.values()),"actual original source font file receipts missing")
    require(re.fullmatch(r"[0-9a-f]{64}",environment.get("ordered_system_sha256","")),"actual ordered System matrices fingerprint missing")
    receipt["synthetic_source_glyph_family"]="Misaki 8px; all five actual Windows reader profiles verified separately in this live production catalog"
    receipt["actual_runtime_font_sources"]=environment
    ordinary_name=fixture["ordinary_file"]
    ordinary_names=[ordinary_name]+([fixture["duplicate_file"]] if fixture.get("duplicate_file") else [])
    require(len(assets)==len(ordinary_names)+1,f"expected complete original f788 ordinary/frame fields; found {[(image_name(v['file']),v['text']) for v in assets.values()]}")
    ordinary=[(k,v) for k,v in assets.items() if image_name(v["file"]) in ordinary_names]
    framed=[(k,v) for k,v in assets.items() if image_name(v["file"])=="framesheet.png"]
    require(len(ordinary)==len(ordinary_names) and {image_name(v["file"]) for k,v in ordinary}==set(ordinary_names) and len(framed)==1,"field layout did not distinguish both independent original resources and frame")
    targets=dict(ordinary+framed)
    for ident,row in targets.items():
        n=image_name(row["file"])
        expect=fixture[ordinary_name] if n in ordinary_names else fixture["framesheet.png"][selected_frame]
        require(row["text"]==r"\C[#181818]"+expect,f"incorrect exact old raw reading {n}: {row['text']!r}")
        proof=proofs[ident];original=(game/"Picture"/n).read_bytes()
        require(proof["source"]["relative_path"]==row["file"] and layout["resources"][row["file"]]["source"]==proof["source"],f"actual original resource/proof identity mismatch {n}")
        require(layout["resources"][row["file"]]["actual"]==n and layout["resources"][row["file"]]["extensionless_alias"]==Path(n).stem,"actual original resource and preferred stem alias differ")
        verify_actual_source_proof(row,proof,original)
        a,b,c,d=bounds(row)
        if n in ordinary_names:
            require(row.get("frame") is None and (a,b,c,d)==(8,8,40,16) and proof["actual_frame"]=={"kind":"whole"} and rect_tuple(proof["frame_px"])==(0,0,72,28),"ordinary exact old physical geometry invalid")
        else:
            require(row.get("grid")==[2,1] and row.get("frame")==selected_frame and proof["actual_frame"]=={"kind":"sheet","grid":[2,1],"frame":selected_frame},"actual stdio frame disagrees with independent Rewriter")
            origin=(selected_frame-1)*72
            require((a,b,c,d)==(origin+8,10,origin+40,18) and rect_tuple(proof["frame_px"])==(origin,0,origin+72,32),"detected old text crosses selected frame")
        require(any(f" {ident}\n" in text.replace("\r\n","\n") for text in blocks_data.values() if isinstance(text,str)),f"field {ident} has no actual counted translation block")
    require(not any("runtime" in k.lower() or "rail" in k.lower() for k in blocks_data),"protected runtime/rail was exported")
    inventory_paths=list((work/"PictureText").glob("*/inventory.json"))
    require(len(inventory_paths)==1,"actual project picture inventory missing or ambiguous")
    inventory_path=inventory_paths[0]
    inventory=read_json(inventory_path)
    records={image_name(k):v for k,v in inventory.items()}
    require(set(records)==set(before),f"inventory source mismatch: expected {len(before)} actual {len(records)}")
    for n in fixture["runtime"]:
        record=records[n+".png"]
        require(record.get("issue")=="runtime",f"old actual runtime role was not proved {n}: {record}")
        require(record.get("source")==source_fingerprint((game/"Picture"/(n+".png")).read_bytes()),"runtime source fingerprint mismatch")
    require(records["rail.png"].get("source") and not records["rail.png"].get("candidates"),"rail negative not included or false candidate")
    if fixture.get("manual"):
        for name in ("manual.png","manual_protected.png"):
            rec=records[name];review=rec.get("candidates",[])
            require(rec.get("source")==source_fingerprint((game/"Picture"/name).read_bytes()) and not rec.get("issue") and len(review)==1 and review[0].get("text")=="腕" and review[0].get("box")==[8,8,15,16],"old natural manual fixture must be single actual original pending, not auto-exported")
            require(not any(v["file"]==name for v in assets.values()),"unapproved manual pending was auto-exported")
    require(image_hashes(game)==before,"export changed original source pictures")
    native_title=(game/"StringScripts_Origin"/"title.txt").read_text(encoding="utf-8-sig").splitlines()
    require(len(native_title)>=2 and native_title[1]==fixture["title"],"actual source legacy title was not decoded exactly")
    receipt["scan"]={"source_images":len(before),"fields":[{"id":k,"file":v["file"],"text":v["text"],"xyxy":bounds(v),"frame":v.get("frame"),"native_source_proof":True}
        for k,v in sorted(targets.items())],"runtime_protected":len(fixture["runtime"]),"rail_exported":False,
        "layout_sha256":sha(layout_path.read_bytes()),"blocks_sha256":sha(blocks_path.read_bytes()),"source_images_unchanged":True}
    return targets,inventory_path

def verify_owners(game,work,targets,source_code="932"):
    source=read_json(work/"untranslated"/"translation.json")
    proof=read_json(game/"StringScripts"/"PictureText"/"layout.json")["source_proofs"]
    found={k:[] for k in targets}
    refs=[]
    for file,rows in source.items():
        for key,meta in rows.items():
            pid=meta.get("picture_id")
            if pid not in targets:continue
            identity=proof[pid]["field_identity_sha256"]
            require(re.fullmatch(r"[0-9a-f]{64}",identity) and meta.get("picture_source_receipt")==identity,"actual translation owner/ref lacks exact fresh raw source/frame/field identity")
            if meta.get("picture_ref") is not None:
                refs.append((pid,meta["picture_ref"]))
            else:
                require(meta.get("text_to_translate")==targets[pid]["text"],"owner catalog text does not equal actual source")
                found[pid].append((file,key))
    require(all(len(x)==1 for x in found.values()),f"actual unique owner missing or duplicated: {found}")
    owners={k:v[0] for k,v in found.items()}
    for pid,ref in refs:
        require(list(owners[pid])==ref,"shared reference does not name actual owner")
    require(not any(row.get("picture_id") and row["picture_id"] not in targets for rows in source.values() for row in rows.values()),"unexpected extra exported picture owner")
    # The real source file must have the native #PictureText# block, not an
    # externally manufactured owner JSON mapping.
    for pid,(file,key) in owners.items():
        native=(game/"StringScripts_Origin"/file).read_text(encoding="utf-8-sig")
        require(any(line.endswith(" "+pid) and line.startswith("#PictureText# ") for line in native.splitlines()),"actual origin script lacks owner block")
    profile=verify_encoding_profile(work,source_code)
    require(not profile.get("picture_catalog_pending"),"create_json did not clear picture catalog pending")
    return owners


def verify_encoding_profile(work,expected):
    settings=read_json(work/"project.json")
    gs=settings.get("game_paths",{})
    require(len(gs)==1,"expected exactly one actual synthetic project profile")
    profile=next(iter(gs.values()))
    require(profile.get("source_encoding")==expected,f"actual source encoding state did not become {expected}: {profile.get('source_encoding')}")
    return profile


def verify_encoding_output(game,work,target,fixture):
    verify_encoding_profile(work,target)
    ini=configparser.ConfigParser(interpolation=None)
    codec={"65001":"utf-8-sig","936":"gbk","932":"cp932"}[target]
    ini.read_string((game/"RPG_RT.ini").read_text(encoding=codec))
    require(ini.get("EasyRPG","Encoding",fallback=None)==target,"actual encoding declaration was not updated")
    require(ini.get("RPG_RT","GameTitle",fallback=None)==fixture["title"],"actual legacy title did not survive encoding conversion")


def translation_values(work,targets,owners,fixture):
    source=read_json(work/"untranslated"/"translation.json");values={}
    for pid,row in targets.items():
        n=image_name(row["file"]);translation="手" if n=="manual.png" else ("菜单" if n==fixture["ordinary_file"] else ("选项" if n==fixture.get("duplicate_file") else ("攻击" if row["text"].endswith("通常攻撃") else "选择")))
        file,key=owners[pid];meta=source[file][key]
        require(meta["picture_id"]==pid and meta["text_to_translate"]==row["text"] and not meta.get("picture_ref"),"result source owner is not exact actual original")
        # Mirror an actual translation result's original identity, not a
        # made-up owner or API invocation; keep current source-bound fields.
        entry={k:copy.deepcopy(v) for k,v in meta.items() if k not in ("text_to_translate","picture_ref","source_positions")}
        entry.update(text=translation,status="success",original_text=meta["text_to_translate"])
        values.setdefault(file,{})[key]=entry
    return values


def actual_editor_preview(game,backend,targets,before):
    preview={};backend.request("pictures",result=False)
    try:
        for pid,row in targets.items():
            name=row["file"];events=backend.request("picture",action="choose",name=name)
            images=[v for v in events if v.get("event")=="photo_preview" and v.get("name")==name and v.get("preview_rgba_sha256")]
            infos=[v for v in events if v.get("event")=="photo_info" and v.get("name")==name]
            require(images and infos and not infos[-1].get("warning"),"actual full-source package preview absent or blocked: "+str(infos[-1:]));preview[pid]=images[-1]["preview_rgba_sha256"]
    finally:
        backend.request("picture",action="close")
    require(image_hashes(game)==before,"actual preview modified original sources")
    return preview


def check_actual_import(game,work,backend,targets,owners,inventory_path,before,fixture,receipt,target="65001"):
    path=work/"translated"/"translation_translated.json"
    values=translation_values(work,targets,owners,fixture)
    layout_path=game/"StringScripts"/"PictureText"/"layout.json"
    layout=read_json(layout_path);proofs=layout["source_proofs"]
    original_data={n:(game/"Picture"/n).read_bytes() for n in before}
    write_json(path,values)
    backend.request("action",name="release_json")
    previews=actual_editor_preview(game,backend,targets,before)
    backend.request("action",name="import")
    verify_encoding_output(game,work,target,fixture)
    changed={}
    import_records={image_name(k):v for k,v in read_json(inventory_path).items()}
    native_receipts=read_json(inventory_path.parent/"source_receipts_v3.json")
    for pid,row in targets.items():
        stable=image_name(row["file"]);n=image_name(layout["resources"][row["file"]]["actual"])
        old=decode_png8(original_data[n]);new_bytes=(game/"Picture"/n).read_bytes();new=decode_png8(new_bytes)
        w,h,palette,trns,raw=old
        require(old[:4]==new[:4],f"source indexed palette/alpha/dimensions mutated {n}")
        require(previews[pid]==original_native_rgba_sha(new),f"actual independently decoded preview and real importer differ {n}")
        diff={i for i,(a,b) in enumerate(zip(raw,new[4])) if a!=b}
        allowed=allowed_physical_pixels(row,proofs[pid],old)
        require(diff and diff<=allowed,f"actual short target write absent or outside independently verified original field {n}: changed={len(diff)} outside={len(diff-allowed)}")
        if stable=="framesheet.png":
            frame=row["frame"]
            require(all((frame-1)*72<=i%w<frame*72 for i in diff),"other physical frame was modified")
        require(import_records[stable].get("result",[])[0]=="write",f"actual writer did not report write {n}: {import_records[stable].get('result')}")
        backup=inventory_path.parent/"original"/row["file"]
        require(backup.is_file() and sha(backup.read_bytes())==before[n],f"original backup mismatch {n}")
        owner_receipt=native_receipts[row["file"]]
        require(owner_receipt["original_blake2b"]==source_fingerprint(original_data[n]) and owner_receipt["rendered_blake2b"]==source_fingerprint(new_bytes),"new independent original/current source receipt differs")
        changed[n]=len(diff)
    after=image_hashes(game)
    if fixture.get("duplicate_file"):
        pids={image_name(row["file"]):pid for pid,row in targets.items()}
        pair=[fixture["ordinary_file"],fixture["duplicate_file"]]
        actual=[image_name(layout["resources"][n]["actual"]) for n in pair]
        require(len(set(actual))==2 and all(n in changed for n in actual),"same-byte independent translated assets did not both receive their own writes")
        require(after[actual[0]]!=after[actual[1]] and previews[pids[pair[0]]]!=previews[pids[pair[1]]],"two independent same-byte original sources were rendered as one translation")
        receipt["same_byte_sources"]["distinct_actual_write_and_preview"]=True
    require(set(after)==set(before),"actual import created or removed unowned picture resource")
    require(all(after[n]==h for n,h in before.items() if n not in changed),"actual import modified another picture")
    backend.request("action",name="import")
    verify_encoding_output(game,work,target,fixture)
    require(image_hashes(game)==after,"repeat import changed picture bytes")
    # Restore through actual normal release/import with no translated fields.
    write_json(path,{})
    backend.request("action",name="release_json")
    backend.request("action",name="import")
    verify_encoding_output(game,work,target,fixture)
    require(image_hashes(game)==before,"normal release/import did not restore original source SHA")
    receipt["import"]={"ran":True,"changed_pixels":changed,"outside_allowed":0,"other_images_unchanged":True,
        "repeat_import_bytes_equal":True,"restored_all_source_sha256":True,"source_encoding_after":target,"legacy_title_preserved":True,"new_original_rendered_receipt":True,"actual_preview_equals_import_rgba":True}
    return values


def check_negative_imports(game,work,backend,targets,owners,before,fixture,values,receipt):
    path=work/"translated"/"translation_translated.json"
    layout_path=game/"StringScripts"/"PictureText"/"layout.json"
    # Wrong source receipt with a still authentic owner ID/raw text must not
    # make an unrelated original image identity eligible for old translations.
    false_values=copy.deepcopy(values);fake_pid=next(iter(targets));file,key=owners[fake_pid]
    require(re.fullmatch(r"[0-9a-f]{64}",false_values[file][key].get("picture_source_receipt","")),"actual output original source proof missing")
    false_values[file][key]["picture_source_receipt"]="0"*64
    write_json(path,false_values);backend.request("action",expect_ok=False,name="release_json")
    require(image_hashes(game)==before,"result belonging to wrong original source receipt mutated a picture");receipt["wrong_result_source_receipt_rejected"]=True
    write_json(path,values);backend.request("action",name="release_json")
    actual=read_json(layout_path)
    stale=copy.deepcopy(actual);stale["schema"]=2;stale["reader"]="obsolete"
    write_json(layout_path,stale)
    backend.request("action",name="import")
    require(image_hashes(game)==before,"old layout was silently accepted for image writeback")
    require(any("旧图片布局已失效" in str(v.get("text","")) for v in backend.log),"old layout was not explicitly reported invalid")
    receipt["old_layout_rejected"]=True
    backend.request("action",name="release_json")
    tampered=read_json(layout_path)
    pid=next(k for k,r in targets.items() if image_name(r["file"])==fixture["ordinary_file"])
    row=tampered["assets"][pid];p=tampered["source_proofs"][pid]
    # Alter a truly hidden paper byte under original ink. The attacker also
    # changes both stored region seals and the claimed native paper digest.
    mask=zlib.decompress(bytes.fromhex(row["ink"]));bg=bytearray(zlib.decompress(bytes.fromhex(row["background"])))
    pos=next(i for i in range(row["height"]*row["width"]) if mask[i//8]&(0x80>>(i%8)))
    require(bg[pos]==0,"hidden-paper negative has no real original underlying paper")
    bg[pos]=1;row["background"]=zlib.compress(bytes(bg)).hex()
    p["render_region_sha256"]=json_sha(row);p["reader_region_sha256"]=json_sha(row)
    img=decode_png8((game/"Picture"/fixture["ordinary_file"]).read_bytes());pal=img[2]
    head=struct.pack("<QQ",row["width"],row["height"])
    plane=[pal[:3]+bytes([255,1,0])]*(row["width"]*row["height"]);plane[pos]=pal[3:6]+bytes([255,1,1]);p["source_mask_sha256"]["native_paper"]=sha(head+b"".join(plane))
    write_json(layout_path,tampered)
    backend.request("action",expect_ok=False,name="import")
    require(image_hashes(game)==before,"self-resealed hidden source paper tamper wrote actual image")
    receipt["hidden_paper_tamper_rejected"]={"actual_hidden_index":pos,"before":0,"forged":1,"row_and_native_paper_self_seals_recomputed":True}
    backend.request("action",name="release_json")
    # Attack the real source owner, not an invented unrelated JSON key. Keep
    # the genuine image ID but change its origin text and provide the matching
    # forged source key and output. The exact live original ID/text/owner
    # binding must reject it, not let the forged block translate another field.
    file,key=owners[pid];origin=game/"StringScripts_Origin"/file;source_bytes=origin.read_bytes()
    bom=source_bytes.startswith(b"\xef\xbb\xbf");text=source_bytes.decode("utf-8-sig");nl="\r\n" if "\r\n" in text else "\n"
    old_text=targets[pid]["text"];forged_text=old_text+"偽";header=f"#PictureText# 1 {pid}{nl}";old_block=header+old_text+nl+"##";new_block=header+forged_text+nl+"##"
    require(text.count(old_block)==1,"actual unique origin owner block missing for adversarial edit")
    forged=text.replace(old_block,new_block,1);origin.write_bytes((b"\xef\xbb\xbf" if bom else b"")+forged.encode("utf8"))
    forged_values=copy.deepcopy(values);entry=forged_values[file].pop(key)
    require(key.startswith(old_text+"\n@PictureText "),"actual original source owner key does not preserve raw text")
    new_key=forged_text+key[len(old_text):];entry["original_text"]=forged_text;entry["text"]="伪造";forged_values[file][new_key]=entry
    try:
        write_json(path,forged_values)
        backend.request("action",expect_ok=False,name="release_json")
        require(image_hashes(game)==before,"tampered actual source owner wrote an original picture")
        receipt["actual_owner_tamper_rejected"]=True
    finally:
        # Only this test's synthetic origin script is restored, not a target
        # picture or a source backup; real user files are never accessed.
        origin.write_bytes(source_bytes)
    write_json(path,{})
    backend.request("action",name="release_json")
    backend.request("action",name="import")
    require(image_hashes(game)==before,"normal restore after negative control did not retain originals")


def check_readonly_rescan(game, work, backend, name, inventory_path):
    """Real published manual record, disposable mixed-view input, real locked Kai/stdio."""
    layout = game / "StringScripts/PictureText/layout.json"
    manual = inventory_path.parent / "manual_actions_v3.json"
    original_inventory = inventory_path.read_bytes()
    def evidence():
        files = [layout, manual]
        files.extend(p for p in [inventory_path.parent/"source_receipts_v3.json",
                                 inventory_path.parent/"decisions_v3.json"] if p.is_file())
        for folder in [game/"StringScripts", game/"StringScripts_Origin", work/"untranslated",
                       work/"translated", inventory_path.parent/"original"]:
            if folder.is_dir():
                files.extend(p for p in folder.rglob("*") if p.is_file())
        return ({str(p): sha(p.read_bytes()) for p in files}, image_hashes(game))
    def last(events):
        return next(e for e in reversed(events) if e.get("event") == "photo_review")
    observed = evidence()
    try:
        # A fresh scan cannot produce a formal manual owner and a new clue on
        # one asset. Model a stale/mixed *view* only; keep the actual original
        # bitmap, layout, saved manual actions and physical write proofs intact.
        mixed = read_json(inventory_path)
        entry = mixed[name]
        entry["candidates"] = list(entry.get("candidates") or []) + [{
            "origin":"supplemental-isolated-palette", "scope":"isolated-color-span",
            "text":"只读边界对照", "box":[0,0,8,8], "write_authorized":False,
            "blocking":False, "complete_field":False}]
        write_json(inventory_path, mixed)
        # No pending editor change: this only asks the application to refresh.
        backend.request("picture", action="save")
        view = last(backend.request("picture", action="choose", name=name))
        clue = next(i for i,row in enumerate(view["rows"]) if "只读边界对照" in row[0])
        formal = next(i for i,row in enumerate(view["rows"]) if row[0].startswith("（"))
        for mix in [False, True]:
            view = last(backend.request("picture", action="source_select", index=clue))
            if mix:
                view = last(backend.request("picture", action="source_select", index=formal, add=True))
            require(not view["region_commands"] and not view["dirty"],"selected clue left region toolbar enabled")
            backend.request("picture", action="rescan", expect_ok=False)
            view = last(backend.request("picture", action="view", mode=0))
            require(not view["dirty"] and not view["region_commands"],"rejected clue rescan staged an edit")
            backend.request("picture", action="save")
            require(evidence() == observed, "clue rescan damaged pre-existing manual correction or original")
    finally:
        inventory_path.write_bytes(original_inventory)
        backend.request("picture", action="save")
    # Normal unselected rescan remains available and clears the genuine stored
    # add only in the preview. Undo before saving must restore the old owner.
    backend.request("picture", action="choose", name=name)
    backend.request("picture", action="source_box", box=[24,4,40,20])
    view = last(backend.request("picture", action="cancel"))
    require(view["region_commands"] and not any(row[1] for row in view["rows"]), "unselected ordinary rescan was disabled")
    staged = last(backend.request("picture", action="rescan"))
    require(staged["dirty"], "ordinary rescan did not stage original recognition")
    undone = last(backend.request("picture", action="undo"))
    require(not undone["dirty"] and bool(undone["rows"]), "ordinary rescan could not be undone")
    require(evidence() == observed and inventory_path.read_bytes() == original_inventory,
            "uncommitted ordinary rescan changed published evidence")

def check_manual_selection(game,work,backend,original_targets,inventory_path,before,fixture,receipt):
    """Real stdio review UI selection, not an injected region or hand-built owner."""
    scripts=game/"StringScripts"/"PictureText";layout_path=scripts/"layout.json";origin=game/"StringScripts_Origin";name="manual.png"
    require(fixture.get("manual"),"manual source fixture missing")
    initial=read_json(layout_path);require(not any(r["file"]==name for r in initial["assets"].values()),"manual positive was already auto-exported")
    backend.request("pictures",result=True)
    try:
        backend.request("picture",action="choose",name=name)
        backend.request("picture",action="source_box",box=[4,4,20,20])
        events=backend.request("picture",action="add")
        review=[e for e in events if e.get("event")=="photo_review" and e.get("name")==name]
        require(review and review[-1].get("dirty") and review[-1].get("text")=="腕", "actual original selection did not produce complete old one-glyph reading")
        require(any(b[:4]==[8,8,16,16] and b[-1]==0 for b in review[-1].get("boxes",[])),"actual source selection physical glyph box differs")
        backend.request("picture",action="save")
        selected=read_json(layout_path);new={pid:r for pid,r in selected["assets"].items() if pid not in initial["assets"]}
        require(len(new)==1 and all(selected["assets"].get(k)==v for k,v in initial["assets"].items()),"manual source selection replaced an unrelated original field")
        pid,row=next(iter(new.items()));proof=selected["source_proofs"][pid]
        require(row["file"]==name and row.get("manual_explicit") is True and row["text"]==r"\C[#181818]腕" and bounds(row)==(8,8,16,16),"saved real source selection differs from the original f788 explicit field")
        verify_actual_source_proof(row,proof,(game/"Picture"/name).read_bytes())
        require(re.fullmatch(r"[0-9a-f]{64}",selected["manual_action_receipts"].get(name,"")),"manual source selection lacks actual replay receipt")
        replay=read_json(inventory_path.parent/"manual_actions_v3.json")[name]
        require(replay["source"]==source_fingerprint((game/"Picture"/name).read_bytes()) and re.fullmatch(r"[0-9a-f]{64}",replay["base_read_sha256"]) and len(replay["actions"])==1 and replay["actions"][0]["op"]=="add" and replay["actions"][0]["box_px"]==[4,4,20,20],"saved manual source action is not the actual UI box replay")
        require(image_hashes(game)==before,"saving manual selection modified original pictures")
        check_readonly_rescan(game,work,backend,name,inventory_path)
        receipt["readonly_rescan"]={"actual_saved_manual":True,"clue_only_and_mixed_rejected":True,"ordinary_unselected_staged_and_undone":True}
        # UI protection must actually forbid a later new field on those very
        # same physically observed source pixels, not just paint a rectangle.
        protected_name="manual_protected.png"
        backend.request("picture",action="choose",name=protected_name)
        backend.request("picture",action="source_box",box=[4,4,20,20])
        backend.request("picture",action="protect")
        backend.request("picture",action="save")
        protected_layout=sha(layout_path.read_bytes())
        backend.request("picture",action="choose",name=protected_name)
        backend.request("picture",action="source_box",box=[4,4,20,20])
        backend.request("picture",expect_ok=False,action="add")
        require(sha(layout_path.read_bytes())==protected_layout and image_hashes(game)==before,"manual add consumed a genuinely user-protected region")
        # Blank selection has no actual font proof; a programmatically owned
        # glyph also cannot be turned into writable static text.
        backend.request("picture",action="choose",name=name)
        backend.request("picture",action="source_box",box=[24,4,40,20])
        backend.request("picture",expect_ok=False,action="add")
        backend.request("picture",action="review",page=2)
        backend.request("picture",action="choose",name="runtime0.png")
        backend.request("picture",action="source_box",box=[0,0,12,12])
        backend.request("picture",expect_ok=False,action="add")
        require(sha(layout_path.read_bytes())==protected_layout and image_hashes(game)==before,"unproved manual selection changed actual original source or persisted field")
    finally:
        backend.request("picture",action="close")
    final=read_json(layout_path)
    require(final["assets"].get(pid)==row,"manual positive not preserved after independent negative tests")
    all_targets=dict(original_targets);all_targets[pid]=row
    owner_set=verify_owners(game,work,all_targets,"65001")
    file,key=owner_set[pid]
    require(not file.replace("\\","/").startswith("PictureText/Manual/"),"manual picture has actual LCF ShowPicture reference; owner was invented as standalone instead of actual Rewriter event")
    backend.request("action",name="create_json")
    require(verify_owners(game,work,all_targets,"65001")==owner_set,"actual create_json changed the manually referenced real owner")
    require(image_hashes(game)==before,"actual manual owner creation modified source pixels")
    manual_receipt={};check_actual_import(game,work,backend,{pid:row},{pid:owner_set[pid]},inventory_path,before,fixture,manual_receipt,"65001")
    require(image_hashes(game)==before,"normal actual manual translation clear/import did not restore original")
    receipt["manual_selection"]={"fixture_raw_auto_pending":True,"actual_ui_box":[4,4,20,20],"old_proven_box":[8,8,16,16],"exact_raw_text":row["text"],"id":pid,"actual_rewriter_owner":file,"saved_source_action_replay":True,"protected_box_rejected":True,"blank_box_rejected":True,"runtime_glyph_box_rejected":True,"preview_repeat_import_restore":manual_receipt["import"]}


def run_case(args,root,receipt,source_code="932",mode="utf8",ordinary_stem="ordinary",negative=True):
    root.mkdir(parents=True,exist_ok=True)
    package=Package(args.package,args.expect_commit,args.allow_local_build)
    receipt["build"]=package.build
    app=root/"package"
    try:
        receipt["package_bytes"]=package.stage(app)
    finally:
        package.close()
    ini={"selected_mode":"pro","report_error_logs":False,"enable_completion_notification":False,
        "updates":{"check_on_startup":False},
        "output_settings":{"default_mode":mode,"legacy_encoding":"936","onboarding_seen":True,"upgrade_notice_pending":False},
        "pro_mode_settings":{"export_source_encoding":source_code,"auto_import_after_release":False},
        "translate_config":{"api_key":"","source_language":"日语","target_language":"简体中文"},
        "world_dict_config":{"api_key":""}}
    write_json(app/"app_config.json",ini)
    game=root/"GeneratedRMFixture"
    font=Misaki(app/"_internal/modules/PictureFonts/misaki-gothic.zip")
    fixture=generate_game(game,font,source_code,ordinary_stem,manual=(negative and not args.scan_only),duplicate_stem="画面乙" if mode=="legacy" else None)
    before=image_hashes(game)
    data_before={n:sha((game/n).read_bytes()) for n in ("RPG_RT.ldb","RPG_RT.lmt","RPG_RT.ini")}
    receipt["stage"]="direct_frame_reference"
    observed,index_sha=raw_frame_reference(app/"_internal/modules/RPGRewriter/RPGRewriter.exe",game,root/"frame-probe",args.timeout,source_code)
    receipt["actual_rewriter_ran"]=True
    receipt["actual_rewriter_frame"]={"columns":observed["Item1"],"rows":observed["Item2"],"number":observed["Item3"],"sha256":index_sha}
    require(image_hashes(game)==before,"frame reference probe changed synthetic original game")
    ordinary_refs={}
    if fixture.get("duplicate_file"):
        pair=[fixture["ordinary_file"],fixture["duplicate_file"]]
        for n in pair:
            ordinary_refs[n]=actual_picture_refs(root/"frame-probe"/"frame-index.json",n)
        require(ordinary_refs[pair[0]]==ordinary_refs[pair[1]],"same-byte ordinary sources unexpectedly differ in actual original frame metadata")
        first,second=[(game/"Picture"/n).stat() for n in pair]
        require(before[pair[0]]==before[pair[1]] and (first.st_dev,first.st_ino)!=(second.st_dev,second.st_ino),"independent originals do not share bytes only")
        receipt["same_byte_sources"]={"names":pair,"original_sha256":before[pair[0]],"actual_original_frame_metadata":ordinary_refs,"original_physical_ids":[[first.st_dev,first.st_ino],[second.st_dev,second.st_ino]]}
    receipt["stage"]="start_package"
    receipt["attempted_executable_launch"]=True
    backend=Backend(app/"WindyTranslator.exe",args.timeout)
    receipt["actual_executable_ran"]=True
    try:
        require(backend.ready.get("version")==package.build["version"],"actual packaged executable version mismatch")
        backend.request("path",path=str(game))
        receipt["stage"]="actual_stdio_export"
        backend.request("action",name="export")
        require({n:sha((game/n).read_bytes()) for n in data_before}==data_before,"scan changed original LCF/INI")
        work=app/"Works"/game.name
        targets,inventory_path=validate_scan(game,work,before,fixture,observed["Item3"],receipt)
        if mode=="legacy":
            receipt["stage"]="actual_legacy_resource_rename"
            require(not ordinary_stem.isascii(),"legacy rename fixture needs actual non-ASCII source resource")
            backend.request("action",name="rename")
            stable_names=[fixture["ordinary_file"]]+([fixture["duplicate_file"]] if fixture.get("duplicate_file") else [])
            layout=read_json(game/"StringScripts"/"PictureText"/"layout.json")
            require(set(layout["assets"])==set(targets),"legacy rename lost fresh source IDs or used stale duplicate aliases")
            names=read_json(inventory_path.parent/"filenames_v3.json");mapping={}
            for stable in stable_names:
                current=layout["resources"][stable]["actual"]
                expected=''.join(ch if ch.isascii() else f'u{ord(ch):04x}' for ch in Path(stable).stem)+Path(stable).suffix
                require(current==expected and current.isascii() and current!=stable and current.lower().endswith(".png"),"real legacy rename did not bind exact stable original to its actual old ASCII name")
                require((game/"Picture"/current).is_file() and sha((game/"Picture"/current).read_bytes())==before[stable],"actual ASCII resource did not preserve source bytes")
                require(layout["resources"][stable]["extensionless_alias"]==Path(current).stem,"actual renamed alias did not rebind")
                require(names[stable]==current,"fresh filename/source identity receipt not rebound")
                mapping[stable]=current
            require(len(set(mapping.values()))==len(mapping),"same-byte original resources were conflated")
            new_observed,_=raw_frame_reference(app/"_internal/modules/RPGRewriter/RPGRewriter.exe",game,root/"renamed-frame-probe",args.timeout,source_code)
            require(new_observed==observed,"renaming unrelated names changed actual original frame selection")
            for stable,current in mapping.items():
                index=root/"renamed-frame-probe"/"frame-index.json"
                require(actual_picture_refs(index,stable)==[] and actual_picture_refs(index,current)==ordinary_refs[stable],"actual Rewriter frame metadata did not move to its ASCII alias")
            targets=layout["assets"];before=image_hashes(game)
            receipt["legacy_rename"]={"stable":stable_names[0],"actual":mapping[stable_names[0]],"mapping":mapping,"same_original_sha256":True,"fresh_ids_retained":True,"actual_rewriter_frame_metadata_preserved":True}
        receipt["stage"]="actual_stdio_create_json"
        backend.request("action",name="create_json")
        owners=verify_owners(game,work,targets,source_code)
        require(image_hashes(game)==before,"create_json changed source pictures")
        if fixture.get("duplicate_file"):
            pids={image_name(row["file"]):pid for pid,row in targets.items()}
            a,b=(owners[pids[n]] for n in (fixture["ordinary_file"],fixture["duplicate_file"]))
            require(a[0]!=b[0],"independent original Common events were merged into one actual source owner")
            receipt["same_byte_sources"]["distinct_actual_owners"]=[a[0],b[0]]
        receipt["owner"]={"fields":len(owners),"actual_unique":True,"catalog_pending_cleared":True,"source_encoding_before":source_code}
        if args.scan_only:
            receipt["import"]={"ran":False,"reason":"explicit --scan-only; not a full package writeback pass"}
            receipt["complete_package_acceptance"]=False
        else:
            receipt["stage"]="actual_stdio_release_preview_import_restore"
            values=check_actual_import(game,work,backend,targets,owners,inventory_path,before,fixture,receipt,"65001" if mode=="utf8" else "936")
            if negative:
                receipt["stage"]="independent_old_layout_hidden_paper_owner_negative"
                check_negative_imports(game,work,backend,targets,owners,before,fixture,values,receipt)
                receipt["stage"]="actual_manual_source_selection_and_protected_negative"
                check_manual_selection(game,work,backend,targets,inventory_path,before,fixture,receipt)
            receipt["complete_package_acceptance"]=True
        require((game/"StringScripts"/"PictureText"/"layout.json").is_file(),"layout disappeared after actual workflow")
    except BaseException:
        receipt["last_backend_log"]=list(backend.log)
        receipt["backend_stderr"]=list(backend.stderr)
        raise
    finally:
        backend.close()


def run(args,root,receipt):
    run_case(args,root/"primary-cp932",receipt)
    if not (args.scan_only or args.primary_only):
        # Two separate actual synthetic projects with independent app state.
        # GBK source filename/LCF to UTF-8, and genuine Shift-JIS non-ASCII
        # resource rename to the legacy GBK target. No actual game downloads.
        receipt["extended"]=[]
        for name,code,mode in [("cp936_nonascii_to_utf8","936","utf8"),("cp932_nonascii_legacy_rename","932","legacy")]:
            stage={"case":name};receipt["extended"].append(stage)
            run_case(args,root/name,stage,code,mode,"画面",negative=False)
    elif args.primary_only:
        receipt["extended_skipped"]="explicit --primary-only; no GBK/legacy rename package proof"
        receipt["complete_package_acceptance"]=False

def read_ber(raw,at):
    n=0
    for _ in range(6):
        b=raw[at];at+=1;n=(n<<7)|(b&127)
        if b&128==0:return n,at
    raise SmokeError("invalid BER self-test input")


def read_blob(raw,at):
    n,at=read_ber(raw,at)
    return raw[at:at+n],at+n


def test_manifest_stage(root):
    # Deliberately fake bytes only for testing the staging/identity contract.
    # These bytes are never executed or described as an official package.
    source=root/"fake-manifest-test"
    source.mkdir()
    commit="0"*40
    identity=f"windy:{commit}:1.1"
    build={"schemaVersion":1,"version":"2000.1.1","applicationBuildId":identity,"commit":commit,"target":"windows-x64"}
    data={}
    for name in Package.files:
        data[name]=(json.dumps(build).encode() if name.endswith("build-info.json") else ("not an executable: "+name).encode())
        target=source.joinpath(*PurePosixPath(name).parts)
        target.parent.mkdir(parents=True,exist_ok=True);target.write_bytes(data[name])
    write_json(source/Package.manifest_name,{"schemaVersion":1,"applicationBuildId":identity,
        "files":{key:{"size":len(raw),"sha256":sha(raw)} for key,raw in data.items()}})
    first=Package(source,commit)
    try:got=first.stage(root/"fake-unpacked-stage")
    finally:first.close()
    require(got=={key:sha(raw) for key,raw in data.items()},"unpacked manifest self-test")
    archive=root/"fake-package.zip"
    with zipfile.ZipFile(archive,"w",zipfile.ZIP_DEFLATED) as z:
        z.write(source/Package.manifest_name,"WindyTranslator/"+Package.manifest_name)
        for key in data:z.write(source.joinpath(*PurePosixPath(key).parts),"WindyTranslator/"+key)
    second=Package(archive,commit)
    try:require(second.stage(root/"fake-zip-stage")==got,"selective ZIP manifest self-test")
    finally:second.close()
    (source/"WindyTranslator.exe").write_bytes(b"tampered fake fixture")
    bad=Package(source,commit)
    try:
        bad.stage(root/"fake-bad-stage")
    except SmokeError as exc:
        require("package byte verification failed" in str(exc),"unexpected manifest failure")
    else:
        raise SmokeError("tampered fake manifest source was accepted")
    finally:bad.close()


def self_test(root,font_archive,receipt):
    test_manifest_stage(root)
    font=Misaki(font_archive)
    fixture=generate_game(root/"fixture",font)
    game=root/"fixture"
    require(len(image_hashes(game))==51,"synthetic image count")
    for p in (game/"Picture").glob("*.png"):
        decoded=decode_png8(p.read_bytes())
        require(len(decoded[-1])==decoded[0]*decoded[1],"PNG self-test")
    frame_bytes=show_picture("framesheet",2,(2,1,0,1))
    opcode,at=read_ber(frame_bytes,0)
    indent,at=read_ber(frame_bytes,at)
    name,at=read_blob(frame_bytes,at)
    count,at=read_ber(frame_bytes,at)
    params=[]
    for _ in range(count):
        v,at=read_ber(frame_bytes,at);params.append(v)
    require((opcode,indent,name,count,params[22:26],at)==(11110,0,b"framesheet",30,[2,1,0,1],len(frame_bytes)),"synthetic LCF frame command self-test")
    runtime_bytes=show_picture("runtime0",4,runtime=True)
    opcode,at=read_ber(runtime_bytes,0); indent,at=read_ber(runtime_bytes,at); name,at=read_blob(runtime_bytes,at); count,at=read_ber(runtime_bytes,at)
    params=[]
    for _ in range(count):
        v,at=read_ber(runtime_bytes,at);params.append(v)
    require((opcode,indent,name,count,params[:6],at)==(11110,0,b"runtime0",14,[4,1,0,0,0,100],len(runtime_bytes)),"runtime role LCF geometry self-test")
    raw=(game/"RPG_RT.ldb").read_bytes()
    title,at=read_blob(raw,0);tag,at=read_ber(raw,at);bank,at=read_blob(raw,at)
    n,_=read_ber(bank,0)
    require(title==b"LcfDataBase" and tag==0x19 and n==5 and raw[at:]==b"\0","synthetic LCF database self-test")
    require((game/"RPG_RT.lmt").read_bytes()==lcf_blob(b"LcfMapTree")+bytes(4),"synthetic map tree")
    raw_ini=(game/"RPG_RT.ini").read_bytes()
    require(FIXTURE_TITLE in raw_ini.decode("cp932"),"fixture CP932 title missing")
    try:raw_ini.decode("utf-8")
    except UnicodeDecodeError:pass
    else:raise SmokeError("fixture source title must exercise distinct CP932 decoding, not ASCII/UTF-8")
    for code,codec in [("936","gbk"),("932","cp932")]:
        g=root/(code+"-nonascii")
        case=generate_game(g,font,code,"画面")
        require((g/"Picture/画面.png").is_file() and len(image_hashes(g))==51,"real non-ASCII synthetic source missing")
        require("画面".encode(codec) in (g/"RPG_RT.ldb").read_bytes(),"actual raw LCF source filename encoding missing")
        require(case["title"] in (g/"RPG_RT.ini").read_bytes().decode(codec),"actual legacy source title encoding differs")
    m=root/"manual53";case=generate_game(m,font,manual=True)
    require(case["manual"] and len(image_hashes(m))==53,"actual synthetic manual sources missing")
    for n in ("manual","manual_protected"):
        data=decode_png8((m/"Picture"/(n+".png")).read_bytes())
        require(data[:2]==(48,32) and any(data[-1][y*48+x]==1 for y in range(8,16) for x in range(8,16)),"real single-glyph manual original missing")
        require(n.encode("ascii") in (m/"RPG_RT.ldb").read_bytes(),"manual source lacks actual ShowPicture LCF reference")
    # Independent decoder sanity: known RGBA pixels and valid filtered PNG.
    pixels=bytes([20,30,40,255,90,80,70,255]);preview=b"\x89PNG\r\n\x1a\n"+png_chunk(b"IHDR",struct.pack(">IIBBBBB",2,1,8,6,0,0,0))+png_chunk(b"IDAT",zlib.compress(b"\0"+pixels))+png_chunk(b"IEND",b"")
    require(preview_rgba_sha(preview)==sha(struct.pack("<QQ",2,1)+pixels),"independent actual preview PNG decode self-test")
    receipt.update({"self_test_only":True,"png_sources":51,"runtime_cells":48,"native_lcf_event_groups":5,
        "fixture_texts":fixture["framesheet.png"],"manifest_stage_directory_zip_tamper":True,"cp932_non_ascii_title":True,"cp936_and_cp932_actual_nonascii_resource_generators":True,"preview_rgba_decoder":True,"manual_source_generator_count":2,"manual_sources_with_real_lcf_reference":True,"actual_executable_ran":False})


def main():
    ap=argparse.ArgumentParser(description=__doc__,formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("package",nargs="?",help="unpacked Windows dist, WindyTranslator.exe, or actual CI ZIP")
    ap.add_argument("--expect-commit",default=os.environ.get("GITHUB_SHA"),help="exact pinned package commit")
    ap.add_argument("--allow-local-build",action="store_true",help="explicitly permit a local package identity for developer testing")
    ap.add_argument("--output",type=Path,help="write small JSON verification receipt, including failures")
    ap.add_argument("--timeout",type=float,default=240,help="seconds per native operation, including export/import")
    ap.add_argument("--scan-only",action="store_true",help="explicitly omit release/import; never report a full acceptance")
    ap.add_argument("--primary-only",action="store_true",help="developer-only primary fixture; not full non-ASCII package acceptance")
    ap.add_argument("--self-test",action="store_true",help="check synthetic generations without running Windows software")
    ap.add_argument("--font-archive",type=Path,default=Path(__file__).resolve().parents[1]/"modules/PictureFonts/misaki-gothic.zip",help="licensed bundle for self-test only")
    args=ap.parse_args()
    require(args.timeout>0,"timeout must be positive")
    receipt={"ok":False,"actual_executable_ran":False}
    start=time.monotonic()
    try:
        with tempfile.TemporaryDirectory(prefix="windy-picture-package-") as temp:
            root=Path(temp).resolve()
            if args.self_test:
                self_test(root,args.font_archive,receipt)
            else:
                require(os.name=="nt","actual package smoke requires Windows; use --self-test for generator-only checks")
                require(args.package is not None,"missing actual Windows package path")
                run(args,root,receipt)
                receipt["actual_executable_ran"]=True
            receipt["ok"]=True
    except Exception as exc:
        receipt["error"]=f"{type(exc).__name__}: {exc}"
        print(json.dumps(receipt,ensure_ascii=False),file=sys.stderr)
        raise
    finally:
        receipt["seconds"]=round(time.monotonic()-start,3)
        if args.output is not None:
            write_json(args.output,receipt)
    print(json.dumps(receipt,ensure_ascii=False))


if __name__=="__main__":
    main()
