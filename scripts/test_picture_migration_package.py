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
import configparser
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


def show_picture(name, slot=1, grid=None, runtime=False):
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
    text = name.encode("cp932")
    # EventCommand code, indentation, string parameter, integer vector.
    return ber(11110) + ber(0) + lcf_blob(text) + ber(len(p)) + b"".join(ber(v) for v in p)


def common_events(events):
    bank = bytearray(ber(len(events)))
    for number, name, commands in events:
        script = b"".join(commands) + bytes(4)
        bank.extend(ber(number))
        bank.extend(lcf_chunk(0x01, name.encode("cp932")))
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


def generate_game(game, font):
    picture = game / "Picture"
    picture.mkdir(parents=True)
    ordinary = bytearray(72*28)
    font.paint(ordinary,72,28,8,8,"項目選択",edition="2021")
    (picture/"ordinary.png").write_bytes(png8(72,28,ordinary))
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
    events = [(i+1, "Generated runtime fixture", [show_picture(n,slot=i+1,runtime=True) for n in names]) for i in range(4)]
    events.append((5,"Generated ordinary and frame fixture",[
        show_picture("ordinary",1),
        show_picture("framesheet",2,grid=(2,1,0,1)),
        show_picture("rail",3),
    ]))
    (game/"RPG_RT.ldb").write_bytes(common_events(events))
    (game/"RPG_RT.lmt").write_bytes(lcf_blob(b"LcfMapTree")+bytes(4))
    (game/"RPG_RT.ini").write_bytes(f"[RPG_RT]\r\nGameTitle={FIXTURE_TITLE}\r\n".encode("cp932"))
    return {"ordinary.png":"項目選択","framesheet.png":{1:"通常攻撃",2:"項目選択"},"runtime":names,"rail":"rail.png"}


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

    def request(self,op,**kwargs):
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
                require(value.get("ok") is True,f"{op}/{kwargs.get('name','')} failed: {list(self.log)}")
                return events
            if "png" in value:
                # A receipt must not contain previews or arbitrary byte streams.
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


def raw_frame_reference(exe,game,probe,timeout):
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
    cmd=[str(exe),str(probe/"RPG_RT.lmt"),"-export","-pictureframes",str(index),"-readcode","932","-filereadcode","932","-miscreadcode","932"]
    done=subprocess.run(cmd,cwd=probe,input=b"",stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=timeout,env=child_environment(),creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
    require(done.returncode==0 and index.is_file(), "bundled Rewriter failed to generate actual frame-index file: " + (done.stdout+done.stderr).decode("utf-8",errors="replace")[-2000:])
    data=read_json(index)
    require(isinstance(data,dict),"invalid actual frame-index root")
    matches=[v for k,v in data.items() if Path(str(k).replace("\\","/")).stem.lower()=="framesheet"]
    require(len(matches)==1 and isinstance(matches[0],list) and len(matches[0])==1,"expected one actual ShowPicture frame index")
    observed=matches[0][0]
    require((observed.get("Item1"),observed.get("Item2"))==(2,1) and observed.get("Item3") in (1,2),f"unexpected real frame index: {observed}")
    return observed,sha(index.read_bytes())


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


def authorized_pixels(row,width,height):
    evidence=row["evidence"]
    t=evidence["transform"]
    ox,oy,scale=(t[k] for k in ("origin_x","origin_y","scale"))
    allowed=set()
    for line in evidence["lines"]:
        for proof in (line["paper"],line.get("capacity")):
            if proof is None:continue
            a,b,c,d=rect_tuple(proof["rect"])
            a,b,c,d=ox+a*scale,oy+b*scale,ox+c*scale,oy+d*scale
            require(0<=a<c<=width and 0<=b<d<=height,"stored line proof exceeds source")
            allowed.update(y*width+x for y in range(b,d) for x in range(a,c))
    require(allowed,"no source paper evidence")
    for role in evidence.get("protected",[]):
        r=role.get("rect")
        if r is None:continue
        a,b,c,d=rect_tuple(r)
        a,b,c,d=ox+a*scale,oy+b*scale,ox+c*scale,oy+d*scale
        allowed.difference_update(y*width+x for y in range(max(0,b),min(height,d)) for x in range(max(0,a),min(width,c)))
    return allowed


def validate_scan(game,work,before,fixture,selected_frame,receipt):
    scripts=game/"StringScripts"/"PictureText"
    layout_path=scripts/"layout.json"
    blocks_path=scripts/"blocks.json"
    layout=read_json(layout_path);blocks_data=read_json(blocks_path)
    require(layout.get("schema")==2 and isinstance(layout.get("assets"),dict),"official package did not emit migrated layout")
    assets=layout["assets"]
    active_fonts=read_json(scripts/"font-sources.json")
    expected_faces={(1,10),(2,12),(3,12),(4,12)}
    loaded={(p.get("face"),p.get("height")) for p in active_fonts
            if p.get("loaded") is True and p.get("cells",0)>0 and re.fullmatch(r"[0-9a-f]{64}",p.get("sha256",""))}
    require(expected_faces<=loaded, f"actual packaged recognizer did not load every historical Windows font: {active_fonts}")
    receipt["actual_runtime_font_sources"]=active_fonts
    receipt["synthetic_source_glyph_family"]="Misaki 8px; Windows provider inventory separately verified in the same live scan"
    require(len(assets)==2,f"expected two complete ordinary/frame fields; found {[(image_name(v['file']),v['text']) for v in assets.values()]}")
    ordinary=[(k,v) for k,v in assets.items() if image_name(v["file"])=="ordinary.png"]
    framed=[(k,v) for k,v in assets.items() if image_name(v["file"])=="framesheet.png"]
    require(len(ordinary)==len(framed)==1,"field layout did not distinguish ordinary and framed resources")
    targets=dict(ordinary+framed)
    for ident,row in targets.items():
        n=image_name(row["file"])
        expect=fixture["ordinary.png"] if n=="ordinary.png" else fixture["framesheet.png"][selected_frame]
        require(row["text"]==expect and row.get("recognition_schema")==2 and row.get("evidence"),f"incorrect complete reading/evidence {n}")
        original=(game/"Picture"/n).read_bytes()
        require(row["source"]==source_fingerprint(original),f"wrong actual original fingerprint {n}")
        a,b,c,d=bounds(row)
        if n=="ordinary.png":
            require(row.get("frame") is None and 0<=a<c<=72 and 0<=b<d<=28,"ordinary actual geometry invalid")
        else:
            require(row.get("grid")==[2,1] and row.get("frame")==selected_frame, "actual stdio frame disagrees with independent Rewriter")
            require((selected_frame-1)*72<=a<c<=selected_frame*72 and 0<=b<d<=32,"detected text crosses selected frame")
        require(any(f" {ident}\n" in text.replace("\r\n","\n") for text in blocks_data.values() if isinstance(text,str)),f"field {ident} has no actual translation block")
    require(not any("runtime" in k.lower() or "rail" in k.lower() for k in blocks_data),"protected runtime/rail was exported")
    inventory_paths=list((work/"PictureText").glob("*/inventory.json"))
    require(len(inventory_paths)==1,"actual project picture inventory missing or ambiguous")
    inventory_path=inventory_paths[0]
    inventory=read_json(inventory_path)
    records={image_name(k):v for k,v in inventory.items()}
    require(set(records)==set(before),f"inventory source mismatch: expected {len(before)} actual {len(records)}")
    for n in fixture["runtime"]:
        record=records[n+".png"]
        require(any(role.get("kind")=="RuntimeGlyphBank" for role in record.get("roles",[])),f"real runtime role was not proved {n}")
        require(record.get("source")==source_fingerprint((game/"Picture"/(n+".png")).read_bytes()),"runtime source fingerprint mismatch")
    require(records["rail.png"].get("source"),"rail negative not included in scan inventory")
    require(image_hashes(game)==before,"export changed original source pictures")
    native_title=(game/"StringScripts_Origin"/"title.txt").read_text(encoding="utf-8-sig").splitlines()
    require(len(native_title)>=2 and native_title[1]==FIXTURE_TITLE,"actual source CP932 fixture title was not decoded exactly")
    receipt["scan"]={"source_images":len(before),"fields":[{"id":k,"file":v["file"],"text":v["text"],"xyxy":bounds(v),"frame":v.get("frame")}
        for k,v in sorted(targets.items())],"runtime_protected":len(fixture["runtime"]),"rail_exported":False,
        "layout_sha256":sha(layout_path.read_bytes()),"blocks_sha256":sha(blocks_path.read_bytes()),"source_images_unchanged":True}
    return targets,inventory_path


def verify_owners(game,work,targets):
    source=read_json(work/"untranslated"/"translation.json")
    found={k:[] for k in targets}
    refs=[]
    for file,rows in source.items():
        for key,meta in rows.items():
            pid=meta.get("picture_id")
            if pid not in targets:continue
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
    profile=verify_encoding_profile(work,"932")
    require(not profile.get("picture_catalog_pending"),"create_json did not clear picture catalog pending")
    return owners


def verify_encoding_profile(work,expected):
    settings=read_json(work/"project.json")
    gs=settings.get("game_paths",{})
    require(len(gs)==1,"expected exactly one actual synthetic project profile")
    profile=next(iter(gs.values()))
    require(profile.get("source_encoding")==expected,f"actual source encoding state did not become {expected}: {profile.get('source_encoding')}")
    return profile


def verify_utf8_output(game,work):
    verify_encoding_profile(work,"65001")
    ini=configparser.ConfigParser(interpolation=None)
    ini.read_string((game/"RPG_RT.ini").read_text(encoding="utf-8-sig"))
    require(ini.get("EasyRPG","Encoding",fallback=None)=="65001","UTF-8 encoding declaration was not updated")
    require(ini.get("RPG_RT","GameTitle",fallback=None)==FIXTURE_TITLE,"actual CP932 title did not survive conversion to UTF-8")


def check_actual_import(game,work,backend,targets,owners,inventory_path,before,receipt):
    path=work/"translated"/"translation_translated.json"
    values={}
    original_data={n:(game/"Picture"/n).read_bytes() for n in before}
    for pid,row in targets.items():
        n=image_name(row["file"])
        translation="菜单" if n=="ordinary.png" else ("攻击" if row["text"]=="通常攻撃" else "选择")
        file,key=owners[pid]
        values.setdefault(file,{})[key]={"text":translation,"status":"success"}
    write_json(path,values)
    backend.request("action",name="release_json")
    backend.request("action",name="import")
    verify_utf8_output(game,work)
    changed={}
    import_records={image_name(k):v for k,v in read_json(inventory_path).items()}
    for pid,row in targets.items():
        n=image_name(row["file"])
        old=decode_png8(original_data[n])
        new=decode_png8((game/"Picture"/n).read_bytes())
        w,h,palette,trns,raw=old
        require(old[:4]==new[:4],f"source indexed palette/alpha/dimensions mutated {n}")
        diff={i for i,(a,b) in enumerate(zip(raw,new[4])) if a!=b}
        allowed=authorized_pixels(row,w,h)
        require(diff and diff<=allowed,f"actual write absent or outside verified field {n}: changed={len(diff)} outside={len(diff-allowed)}")
        if n=="framesheet.png":
            frame=row["frame"]
            require(all((frame-1)*72<=i%w<frame*72 for i in diff),"other physical frame was modified")
        require(import_records[n].get("result",[])[0]=="write",f"actual writer did not report write {n}: {import_records[n].get('result')}")
        backup=inventory_path.parent/"original"/row["file"]
        require(backup.is_file() and sha(backup.read_bytes())==before[n],f"original backup mismatch {n}")
        changed[n]=len(diff)
    after=image_hashes(game)
    require(all(after[n]==h for n,h in before.items() if n not in changed),"actual import modified another picture")
    backend.request("action",name="import")
    verify_utf8_output(game,work)
    require(image_hashes(game)==after,"repeat import changed picture bytes")
    # Restore through normal release/import flow with no translated fields,
    # not by replacing target files from this test harness.
    write_json(path,{})
    backend.request("action",name="release_json")
    backend.request("action",name="import")
    verify_utf8_output(game,work)
    require(image_hashes(game)==before,"normal release/import did not restore original source SHA")
    receipt["import"]={"ran":True,"changed_pixels":changed,"outside_allowed":0,"other_images_unchanged":True,
        "repeat_import_bytes_equal":True,"restored_all_source_sha256":True,"source_encoding_after":"65001","cp932_title_preserved_in_utf8":True}


def run(args,root,receipt):
    package=Package(args.package,args.expect_commit,args.allow_local_build)
    receipt["build"]=package.build
    app=root/"package"
    try:
        receipt["package_bytes"]=package.stage(app)
    finally:
        package.close()
    ini={"selected_mode":"pro","report_error_logs":False,"enable_completion_notification":False,
        "updates":{"check_on_startup":False},
        "output_settings":{"default_mode":"utf8","legacy_encoding":"936","onboarding_seen":True,"upgrade_notice_pending":False},
        "pro_mode_settings":{"export_source_encoding":"932","auto_import_after_release":False},
        "translate_config":{"api_key":"","source_language":"日语","target_language":"简体中文"},
        "world_dict_config":{"api_key":""}}
    write_json(app/"app_config.json",ini)
    game=root/"GeneratedRMFixture"
    font=Misaki(app/"_internal/modules/PictureFonts/misaki-gothic.zip")
    fixture=generate_game(game,font)
    before=image_hashes(game)
    data_before={n:sha((game/n).read_bytes()) for n in ("RPG_RT.ldb","RPG_RT.lmt","RPG_RT.ini")}
    receipt["stage"]="direct_frame_reference"
    observed,index_sha=raw_frame_reference(app/"_internal/modules/RPGRewriter/RPGRewriter.exe",game,root/"frame-probe",args.timeout)
    receipt["actual_rewriter_ran"]=True
    receipt["actual_rewriter_frame"]={"columns":observed["Item1"],"rows":observed["Item2"],"number":observed["Item3"],"sha256":index_sha}
    require(image_hashes(game)==before,"frame reference probe changed synthetic original game")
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
        receipt["stage"]="actual_stdio_create_json"
        backend.request("action",name="create_json")
        owners=verify_owners(game,work,targets)
        require(image_hashes(game)==before,"create_json changed source pictures")
        receipt["owner"]={"fields":len(owners),"actual_unique":True,"catalog_pending_cleared":True,"source_encoding_before":"932"}
        if args.scan_only:
            receipt["import"]={"ran":False,"reason":"explicit --scan-only; not a full package writeback pass"}
            receipt["complete_package_acceptance"]=False
        else:
            receipt["stage"]="actual_stdio_release_import_restore"
            check_actual_import(game,work,backend,targets,owners,inventory_path,before,receipt)
            receipt["complete_package_acceptance"]=True
        require((game/"StringScripts"/"PictureText"/"layout.json").is_file(),"layout disappeared after actual workflow")
    except BaseException:
        receipt["last_backend_log"]=list(backend.log)
        receipt["backend_stderr"]=list(backend.stderr)
        raise
    finally:
        backend.close()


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
    receipt.update({"self_test_only":True,"png_sources":51,"runtime_cells":48,"native_lcf_event_groups":5,
        "fixture_texts":fixture["framesheet.png"],"manifest_stage_directory_zip_tamper":True,"cp932_non_ascii_title":True,"actual_executable_ran":False})


def main():
    ap=argparse.ArgumentParser(description=__doc__,formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("package",nargs="?",help="unpacked Windows dist, WindyTranslator.exe, or actual CI ZIP")
    ap.add_argument("--expect-commit",default=os.environ.get("GITHUB_SHA"),help="exact pinned package commit")
    ap.add_argument("--allow-local-build",action="store_true",help="explicitly permit a local package identity for developer testing")
    ap.add_argument("--output",type=Path,help="write small JSON verification receipt, including failures")
    ap.add_argument("--timeout",type=float,default=240,help="seconds per native operation, including export/import")
    ap.add_argument("--scan-only",action="store_true",help="explicitly omit release/import; never report a full acceptance")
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
