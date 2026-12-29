"""14–17: run the real Rust session against freshly generated, silent RM data.

The Linux path runs the shipped RPGRewriter assembly under Mono, records the
Kai width protocol (not a Windows glyph metric claim), and launches only
recorders. The app never sees a real API key, a real project, or a game binary.
Windows: --backend <compiled rm_parity_backend.exe> --package <built dist/zip>
--expect-commit <full sha> uses the package frontend, native Kai, and the native
Rewriter (manifest SHA-checked). Only the test fixture launch targets are fake.
Linux: --backend <rm_parity_backend> --mono <mono-sgen>; a local Mono may require
MONO_PATH, MONO_CFG_DIR, MONO_GAC_PREFIX and MONO_IOMAP=all. --keep preserves
the generated artifacts. No WINE prefix, external network, or game music.
"""
from pathlib import Path
import argparse, contextlib, functools, hashlib, json, os, shutil, sys, subprocess, tempfile, time, threading, zipfile, uuid
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
from test_picture_migration_package import Backend, ber, lcf_blob as blob, lcf_chunk as chunk, show_picture, png8, Package
from test_legacy_picture_kai_oracle import fixture as tree_fixture
ROOT=Path(__file__).resolve().parents[1]
RAW="・ー—♪~⋯≫≪⇒"
MAPPED="·――～～…》《→"
DETECT_TEXT={
    "cp932":"日本語の文章です。たくさんのひらがなとカタカナを使って、このゲームのデータを安全に確認します。冒険者とお姫様が森の入り口で話しています。",
    "gbk":"这是原生简体中文游戏的数据，用来验证字符编码检测。玩家在树林里遇见了朋友，然后一起前往远处的城市。请勿将这里的示例当作日语或其他文字。",
    "utf8":"日本語のゲームデータです。こちらはユニコードの日本語メッセージで、文字を確実に読み取ります。次の冒険へ一緒に出かけましょう。",
}
# liblcf ReaderUtil::DetectEncodings(Database) samples System strings
# and named Terms fields, not switches. ChunkDatabase::terms=0x15 and
# ChunkTerms::save_game_message=0x92 (a real, unbounded text message).
# Source: EasyRPG/liblcf src/reader_util.cpp and generated/lcf/ldb/chunks.h.
DETECT_NAME={"cp932":"ibm-943_p15a-2003","gbk":"windows-936-2000","utf8":"utf-8"}
SEVEN={"game_title","map_names","map_event_names","switch_names","variable_names","common_event_names","troop_names"}

def write(p, s):
    p.parent.mkdir(parents=True,exist_ok=True)
    if isinstance(s,bytes): p.write_bytes(s)
    elif isinstance(s,str): p.write_bytes(s.encode("utf-8"))
    else: p.write_text(json.dumps(s,ensure_ascii=False,indent=2),encoding="utf-8")
def obj(p): return json.loads(p.read_text("utf-8-sig"))
def ident(p): return hashlib.sha256(p.read_bytes()).hexdigest()
def body(p): return p.read_text("utf-8-sig")
def make_exe(p,s):
    p.parent.mkdir(parents=True,exist_ok=True)
    if os.name=="nt":
        shutil.copy2(os.environ["WINDY_RM_TEST_HARNESS"],p)
        write(p.with_suffix(".parity.py"),f"#!{sys.executable}\n"+s)
    else:
        write(p,f"#!{sys.executable}\n"+s);p.chmod(0o755)
def prod(app): return app/("WindyTranslator.exe" if os.name=="nt" else "WindyBackend")
def cmd(code,text,enc): return ber(code)+ber(0)+blob(text.encode(enc))+ber(0)
def bank(d):
    return ber(len(d))+b"".join(ber(i)+b"".join(chunk(k,v) for k,v in fields)+b"\0" for i,fields in d)
def game_data(g, suffix="", code="cp932",title=None,charname=None,*,switch_only=False):
    enc=lambda t:t.encode(code)
    name=lambda t: enc(t+suffix)
    message=cmd(10110,"勇者です"+suffix,code)+bytes(4)
    common=bank([(1,[(1,name("公~共")), (0x15,ber(len(message))),(0x16,message)])])
    db=blob(b"LcfDataBase")
    for tag,n in [(0xf,"敵"),(0x17,"開"),(0x18,"変")]:
        # LCF database chunks are written in native ascending order.
        if tag==0x17 and not switch_only:
            db+=chunk(0x15,chunk(0x92,enc(DETECT_TEXT[code]))+b"\0")
        rows=[(1,[(1,name(n))]+([(2,ber(0)),(0x0b,ber(0))] if tag==0x0f else []))]
        if switch_only and tag==0x17:rows.append((2,[(1,enc(DETECT_TEXT[code]*3))]))
        db+=chunk(tag,bank(rows))
    db+=chunk(0x19,common)+b"\0"
    write(g/"RPG_RT.ldb",db)
    mp=cmd(10110,"こんにちは"+suffix,code)+show_picture("asset~a",codec=code)+bytes(4)
    page=bank([(1,([(0x15,enc(charname))] if charname else [])+[(0x33,ber(len(mp))),(0x34,mp)])])
    events=bank([(1,[(1,name("本~物")),(0x05,page)])])
    write(g/"Map0001.lmu",blob(b"LcfMapUnit")+chunk(0x51,events)+b"\0")
    write(g/"RPG_RT.ini",(f"[RPG_RT]\r\nGameTitle={title if title is not None else '役者'+suffix}\r\n[EasyRPG]\r\nEncoding=936\r\n").encode(code))
def mono_cmd(a):
    if getattr(a,"shipped",None):return [str(a.shipped/"_internal/modules/RPGRewriter/RPGRewriter.exe")]
    return [str(a.mono.resolve()),str(ROOT/"modules/RPGRewriter/RPGRewriter.exe")]
def exporter(a,game,code,out):
    out.mkdir(parents=True)
    for f in game.iterdir():
        if f.suffix.lower() in [".lmu",".lmt",".ldb"]: shutil.copyfile(f,out/f.name)
    args=[str(out/"RPG_RT.lmt"),"-export","-readcode",code,"-filereadcode",code,"-miscreadcode",code]
    for flag in ["mapnames","mapeventnames","commoneventnames","switchnames","variablenames","troopnames"]:
        args+=["-"+flag,"Y"]
    r=subprocess.run(mono_cmd(a)+args,cwd=out,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env=dict(os.environ,MONO_IOMAP="all"),timeout=20)
    assert r.returncode==0,(r.stdout.decode("utf8",errors="replace"),(out/"error.log").read_text("utf8") if (out/"error.log").exists() else "")
    root=out/"StringScripts"; assert root.is_dir(),(out,args)
    return {str(p.relative_to(root)).replace("\\","/"):body(p) for p in root.rglob("*.txt")}

def ask(b,op,ok=True,**kw):
    b.seq+=1
    if op=="path":b.epoch+=1
    b.write(dict(kw,op=op,request_id=b.seq,epoch=b.epoch))
    ev=[];deadline=time.monotonic()+b.timeout
    while True:
        r=b.read(deadline);ev.append(r)
        if r.get("event")=="done" and r.get("request_id")==b.seq:
            failures=[x.get("text") for x in ev if x.get("event")=="failed"]
            if r["ok"]!=ok: raise AssertionError((op,kw,failures,list(b.log)))
            return ev
def task(b,n,ok=True):return ask(b,"action",ok,name=n)
def notes(client): return [json.loads(l) for l in client.read_text().splitlines()] if client.is_file() else []
def fixture(case,a,mode="legacy",src="932",server=None):
    case.mkdir()
    app=case/"app"; app.mkdir()
    game=case/"Game"; tree_fixture(game);game_data(game,code={"932":"cp932","936":"gbk","65001":"utf8"}.get(src,"cp932"))
    exe=prod(app);shipped=getattr(a,"shipped",None)
    binary=(shipped/"WindyTranslator.exe") if shipped else a.backend.resolve()
    try: os.link(binary,exe)
    except OSError: shutil.copy2(binary,exe)
    if shipped: write(app/"_internal/build-info.json",(shipped/"_internal/build-info.json").read_bytes())
    work=app/"Works"/game.name
    defaults=json.loads((ROOT/"native/backend/defaults.json").read_text())
    defaults["report_error_logs"]=False
    defaults["output_settings"].update(onboarding_seen=True,upgrade_notice_pending=False,default_mode=mode)
    defaults["updates"]["check_on_startup"]=False
    defaults["world_dict_config"].update(provider="openai",api_key="loopback-only",api_url=server or "http://127.0.0.1:1",model="fixture",enable_base_dictionary=False,character_prompt_template="CHAR {game_text}",entity_prompt_template="ENT {game_text}")
    defaults["translate_config"].update(provider="openai",api_key="loopback-only",api_url=server or "http://127.0.0.1:1",model="fixture",user_prompt_template="BATCH {batch_text}",max_retries=0,concurrency=1,stream=False,source_language="日语")
    defaults["pro_mode_settings"].update(export_source_encoding=src,rtp_options={},export_scope={k:False for k in SEVEN},auto_import_after_release=False)
    # Populate only the requested source, no private account configuration.
    write(app/"app_config.json",defaults)
    settings={"game_paths":{os.path.normcase(str(game.resolve())):{"source_encoding":src,"picture_text_scan_schema":3}},"output_settings":{"mode":mode,"legacy_encoding":"936"}}
    write(work/"project.json",settings)
    modules=app/"modules"
    for folder in ["PictureFonts","dict"]:
        folder_source=(shipped/"_internal/modules"/folder if shipped and folder=="PictureFonts" else ROOT/"modules"/folder)
        shutil.copytree(folder_source,modules/folder)
    (modules/"RTPCollection").mkdir()
    with zipfile.ZipFile(modules/"RTPCollection/rtp-content.zip","w") as z:
        z.writestr("manifest.json",json.dumps({"schema":1,"packs":dict.fromkeys(("2000","2000en","2000fix","2003","2003steam","2003zh_tw"),[])}))
    log=case/"calls.jsonl"
    env=f"import json,sys,os,shutil,subprocess\nfrom pathlib import Path\nr=Path({str(case)!r});log=r/'calls.jsonl'\n"
    native_kai=str(shipped/"_internal/modules/EasyRPG/Player.exe") if shipped else None
    make_exe(modules/"EasyRPG/Player.exe",env+f"actual={native_kai!r}\nsamples={[(k,v,chunk(0x15,chunk(0x92,DETECT_TEXT[k].encode(k))+bytes(1))) for k,v in DETECT_NAME.items()]!r}\n"+'''args=sys.argv[1:]; data=sys.stdin.read() if "--measure-widths" in args else ""
with log.open("a") as f:f.write(json.dumps(["kai",str(Path.cwd()),args,data])+"\\n")
if "--detect-encoding" in args and (r/"fail-detector").exists():sys.exit(29)
if actual and args:
 result=subprocess.run([actual]+args,input=data.encode(),stdout=subprocess.PIPE,stderr=subprocess.PIPE)
 if "--detect-encoding" in args:
  with log.open("a") as f:f.write(json.dumps(["actual-detector",str(Path.cwd()),result.returncode,result.stdout.decode("utf8",errors="replace"),result.stderr.decode("utf8",errors="replace")])+"\\n")
 if "--message-font-slots" in args:(r/"actual-slots.txt").write_bytes(result.stdout)
 elif "--measure-widths" in args:(r/"actual-widths.txt").write_bytes(result.stdout)
 sys.stdout.buffer.write(result.stdout);sys.stderr.buffer.write(result.stderr);sys.exit(result.returncode)
elif "--detect-encoding" in args:
 raw=Path("RPG_RT.ldb").read_bytes()
 matches=[output for codec,output,term_chunk in samples if term_chunk in raw]
 if len(matches)!=1:sys.exit(23)
 print(matches[0])
elif "--message-font-slots" in args: print("FONT 0")
elif "--measure-widths" in args:
 print("KAI-WIDTHS-1 "+args[1])
 for n in data.split(): print(n,6 if int(n)<128 else 12,6 if int(n)<128 else 12)
else: (r/"launched").write_text("bundled|"+os.getcwd())
''')
    make_exe(modules/"RPGRewriter/RPGRewriter.exe",env+f"real={mono_cmd(a)!r}\n"+'''args=sys.argv[1:]; here=Path.cwd(); stage=here/"StringScripts"
if args==["-rm3020-format"]:
 result=subprocess.run(real+args,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
 sys.stdout.buffer.write(result.stdout);sys.exit(result.returncode)
with log.open("a") as f:f.write(json.dumps(["rw",str(here),args,bytes(here.joinpath("RPG_RT.ldb").read_bytes()).hex(),here.joinpath("Map0001.lmu").read_bytes().hex()])+"\\n")
if (r/"fail-rewriter").exists(): sys.exit(29)
if "-import" in args:
 capture=r/"input-captured";shutil.copytree(stage,capture,dirs_exist_ok=True)
 shutil.copyfile(here/"kai-message-widths.txt",r/"widths.txt")
result=subprocess.run(real+args,env=dict(os.environ,MONO_IOMAP="all"),stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
if result.returncode or b"Unexpected error occurred" in result.stdout:
 sys.stderr.buffer.write(result.stdout);sys.exit(result.returncode or 8)
sys.stdout.buffer.write(result.stdout)
''')
    return app,game,work
@contextlib.contextmanager
def backend(app):
    b=Backend(prod(app),90)
    try: yield b
    finally:b.close()
def path(b,g):return ask(b,"path",path=str(g))
def exists_unchanged(x,old):return x.exists() and x.read_bytes()==old

def proof14(d,a):
    for mode,code,mapped in [("legacy","936",MAPPED),("utf8","65001",RAW)]:
        case=d/("import-"+mode);app,game,work=fixture(case,a,mode)
        # The actual rewriter emits this dialogue and resource name from LCF.
        orig=exporter(a,game,"932",case/"initial")
        mapfile=next(k for k in orig if k.lower()=="map0001.txt")
        text=orig[mapfile]; assert "こんにちは" in text and "#Message#" in text,text
        live=game/"StringScripts";live.mkdir()
        for k,v in orig.items():write(live/k,v)
        changed=text.replace("こんにちは",RAW).replace("*****Event1*****","*****Event1***** ~EVENT-HEADER",1)
        write(live/mapfile,changed+"\n{{resource: asset~a}}\n");write(live/"title.txt","#GameTitle#\r\n"+RAW+"\r\n")
        source={mapfile:{"seed":{"text_to_translate":"seed","original_marker":"Message","speaker_id":"NARRATION"}}}
        write(work/"untranslated/translation.json",source)
        originals={p:ident(p) for p in [live/mapfile,live/"title.txt",work/"untranslated/translation.json"]}
        with backend(app) as b:path(b,game);task(b,"import")
        cap=body(case/"input-captured"/mapfile)
        assert mapped in cap and "~EVENT-HEADER" in cap and "asset~a" in cap,cap
        binary=exporter(a,game,code,case/"readback")
        assert mapped in binary[mapfile],(binary[mapfile],mapped)
        assert "asset~a" in (game/"Map0001.lmu").read_bytes().decode("ascii",errors="ignore")
        assert body(live/mapfile).count(RAW)==1 and all(ident(p)==h for p,h in originals.items())
        ini=(game/"RPG_RT.ini").read_bytes();decoded=ini.decode("utf-8-sig" if mode=="utf8" else "gbk")
        assert f"GameTitle={mapped}" in decoded and (ini.startswith(b"\xef\xbb\xbf")== (mode=="utf8")),decoded
        used=next(row[3] for row in notes(case/"calls.jsonl") if row[0]=="kai" and row[3])
        assert set(map(ord,mapped))<=set(map(int,used.split())),used
        # Exercise the same review Book::load/measure API used by the tool UI.
        out=work/"translated/translation_translated.json"
        write(out,{mapfile:{"seed":{"text":RAW,"original_marker":"Message","speaker_id":"NARRATION"}}})
        review=subprocess.run([str(a.backend.resolve()),"--review-width",str(out),str(game),RAW],cwd=app,capture_output=True,text=True,timeout=20)
        assert review.returncode==0,(review.stdout,review.stderr)
        width=json.loads(review.stdout)
        if getattr(a,"shipped",None):
            table=body(case/"actual-widths.txt").splitlines();assert table[0]==f"KAI-WIDTHS-1 {code}"
            metrics={int(n):(int(x),int(y)) for n,x,y in (line.split() for line in table[1:] if line.strip())}
            slot=body(case/"actual-slots.txt").splitlines()[0].split()[1]
            gothic=sum(metrics[ord(c)][0] for c in mapped);mincho=sum(metrics[ord(c)][1] for c in mapped)
            expected={"0":gothic,"1":mincho}.get(slot,max(gothic,mincho))
        else:expected=sum(6 if ord(c)<128 else 12 for c in mapped)
        assert width==[expected],(width,expected,mapped)
        review_request=next(row[3] for row in reversed(notes(case/"calls.jsonl")) if row[0]=="kai" and row[3])
        assert set(map(int,review_request.split()))==set(map(ord,mapped)),(review_request,mapped)
        print(f"14 {mode}: reimported '{mapped}' in real LCF + title; resource/event/JSON/TXT intact",flush=True)

def proof15(d,a):
    for i,(codec,src,mode) in enumerate([("gbk","932","legacy"),("cp932","932","legacy"),("utf-8-sig","932","utf8"),("utf-8","936","legacy")]):
        app,g,w=fixture(d/f"ini-{i}",a,mode,src);case=app.parent
        settings=obj(app/"app_config.json");settings["pro_mode_settings"]["export_scope"]["game_title"]=True;write(app/"app_config.json",settings)
        ini="[Other]\r\nGameTitle=Wrong\r\n[RPG_RT]\r\nGameTitle=かな\r\n[EasyRPG]\r\nEncoding=936\r\n"
        write(g/"RPG_RT.ini",ini.encode(codec))
        direct={"ReadMe.TXT":"かな".encode("cp932"),"Euc.txt":"さくら".encode("euc_jp"),"ascii.txt":b"ok\n","sub/notes.txt":"かな".encode("cp932"),"utf8.txt":"かな".encode(),"binary.txt":b"\x00\x82\xa9","unrepresentable.txt":"かな神".encode("cp932")}
        for n,v in direct.items():write(g/n,v)
        with backend(app) as b:path(b,g);task(b,"initialize");task(b,"export")
        assert body(g/"StringScripts/title.txt").splitlines()[1]=="かな",(codec,src)
        for n,v in direct.items():
            expected=(("かな" if n=="ReadMe.TXT" else "さくら").encode("gbk")
                      if src=="932" and mode=="legacy" and n in ["ReadMe.TXT","Euc.txt"] else v)
            assert (g/n).read_bytes()==expected,(n,(g/n).read_bytes().hex(),expected.hex())
        print(f"15 INI {codec}/{src}/{mode}: title correct; root notes and six exclusions checked",flush=True)

def selector(b,labels,ok=True):
    ev=task(b,"supplement")
    opts=next(e for e in ev if e.get("event")=="options" and e.get("kind")=="supplement")
    flags=[any(pair[0].startswith(label+"（") for label in labels) for pair in opts["checks"]]
    assert sum(flags)==len(labels),(labels,opts["checks"])
    return ask(b,"answer",ok,accepted=True,checks=flags)

def proof16(d,a):
    case=d/"supplement";app,g,w=fixture(case,a)
    with backend(app) as b:
        path(b,g);task(b,"export");task(b,"create_json")
        inv=w/"extraction_inventory.json"; src=w/"untranslated/translation.json"
        before=obj(inv);assert set(before["missing"])==SEVEN,before
        name=next(iter(before["missing"]["map_event_names"])); live=g/"StringScripts"/name; origin=g/"StringScripts_Origin"/name
        # Work with actual exported anchors. No-Message copy, empty field, and
        # seemingly valid metadata inside all four dialogue types coexist.
        raw=body(origin);lines=raw.splitlines(True)
        ordinary="".join(lines);head=lines[0];assert "Event1" in head
        spoof="#Message#\n**********Event99**********\n#EventName#\n偽\n##\n#Choice#\n#EventName#\n偽\n##\n#ScrollText#\n#EventName#\n偽\n##\n#StringPicture#\n#EventName#\n偽\n##\n"
        base=ordinary.replace(head,head+"#EventName#\n\n",1)+spoof
        write(origin,base);write(live,base)
        # Produce a legitimate legacy unbound catalog, including the marker-shaped dialogue.
        task(b,"create_json")
        state=obj(w/"project.json");state.pop("supplement_catalog_origin",None);write(w/"project.json",state)
        contents=obj(src)
        existing=next(iter(contents[name]))
        contents[name][existing]["manual_example"]="preserve"
        write(src,contents)
        active=g/"StringScripts/Database/Commons/Common0001.txt"
        original=g/"StringScripts_Origin/Database/Commons/Common0001.txt"
        active_before=body(active)
        active.write_text("#CommonEventName#\n人工译名\n\n"+active_before,encoding="utf8")
        live.unlink()
        inv.unlink();ask(b,"refresh")
        current=obj(inv);assert set(current["missing"])==SEVEN,current
        rs=current["missing"]["map_event_names"][name]
        assert len(rs)==1 and rs[0][-1]=="本~物",rs
        selector(b,["地图事件名称","公共事件名称"])
        assert body(origin)==base.replace("#EventName#\n\n","#EventName#\n本~物\n",1)
        assert body(live)==body(origin) and spoof in body(live)
        assert "人工译名" in body(active) and "公~共" not in body(active) and active_before in body(active)
        assert "公~共" in body(original)
        assert set(obj(inv)["missing"])==SEVEN-{"map_event_names","common_event_names"}
        assert obj(src)[name][existing]["manual_example"]=="preserve" and obj(src)[name]["本~物"]["original_marker"]=="EventName"
        hashes=[ident(p) for p in [live,origin,src,inv,active,original]]
        selector(b,[])
        assert hashes==[ident(p) for p in [live,origin,src,inv,active,original]]
        old=obj(inv);oldorigin=g/"StringScripts_Origin";saveold=g/"old-origin";oldorigin.rename(saveold)
        shutil.copytree(saveold,oldorigin); game_data(g,"乙")
        # Substitution at precisely the same absolute game path. Do not
        # allow the old inv to be used if the new full-export helper fails.
        fail=case/"fail-rewriter";write(fail,"1")
        ask(b,"refresh");assert obj(inv)==old
        ev=task(b,"supplement");opt=next(e for e in ev if e.get("kind")=="supplement");assert not opt["checks"],opt
        ask(b,"answer",accepted=False)
        fail.unlink();ask(b,"refresh")
        fresh=obj(inv);assert fresh["origin"]!=old["origin"] and "乙" in str(fresh["missing"]["switch_names"]),fresh
        prior=ident(src);selector(b,["开关名称"],ok=False)
        assert ident(src)==prior and "乙" not in str(obj(src)),"mixed source generations"
        # New generation's own normal export/create, not an ad-hoc catalog.
        task(b,"export");task(b,"create_json")
        selector(b,["开关名称"])
        assert "開乙" in str(obj(src)) and "開乙" in body(g/"StringScripts/Database/Switches.txt")
        # Keep b's confirmation window open; another independent session
        # rebuilds a valid manifest after a directory substitution at the
        # identical path. A current *disk* receipt alone is not sufficient.
        ev=task(b,"supplement");opts=next(e for e in ev if e.get("kind")=="supplement")
        checks=[p[0].startswith("变量名称（") for p in opts["checks"]]; assert sum(checks)==1
        prev=g/"previous-window-origin"; oldorigin.rename(prev);shutil.copytree(prev,oldorigin)
        with backend(app) as second:path(second,g)
        before_files=[ident(src),ident(inv)]
        ask(b,"answer",False,accepted=True,checks=checks)
        assert [ident(src),ident(inv)]==before_files

    print("16 real seven-field re-export; missing/replaced manifest, missing live, all dialogue spoofs, manual/nonempty/metadata, idempotence, failure & replacement isolation passed",flush=True)

def proof16_unbound_extra(d,a):
    case=d/"unbound-extra";app,g,w=fixture(case,a)
    with backend(app) as b:
        path(b,g);task(b,"export");task(b,"create_json")
        inv=w/"extraction_inventory.json";src=w/"untranslated/translation.json";settings=w/"project.json"
        doc=obj(src);state=obj(settings);state.pop("supplement_catalog_origin",None);write(settings,state)
        name=next(iter(obj(inv)["missing"]["map_event_names"]))
        live=g/"StringScripts"/name;origin=g/"StringScripts_Origin"/name
        original=body(origin);assert "こんにちは" in original
        write(origin,original.replace("こんにちは","甲です"));write(live,body(origin))
        matched=dict(doc[name].pop("こんにちは"));matched["text_to_translate"]="甲です";matched["custom_proof"]="kept"
        doc[name]["甲です"]=matched
        good=json.loads(json.dumps(doc));doc[name]["乙です"]={"text_to_translate":"乙です","original_marker":"Message","speaker_id":"NARRATION"}
        write(src,doc)
        ask(b,"refresh")
        frozen={p:ident(p) for p in [src,origin,live,inv,settings]}
        selector(b,["地图事件名称"],ok=False)
        assert all(ident(p)==digest for p,digest in frozen.items()) and "supplement_catalog_origin" not in obj(settings)
        # Same project, remove only the unmatched old normal key. Legitimate
        # old picture entries are outside the non-picture identity proof.
        good.setdefault("PictureText/synthetic.txt",{})["旧画像"]=dict(text_to_translate="旧画像",original_marker="PictureText",speaker_id="NARRATION",picture_id="old-001")
        write(src,good);ask(b,"refresh");selector(b,["地图事件名称"])
        assert obj(src)[name]["甲です"]["custom_proof"]=="kept" and "乙です" not in obj(src)[name]
        assert obj(src)["PictureText/synthetic.txt"]["旧画像"]==good["PictureText/synthetic.txt"]["旧画像"]
        assert "本~物" in body(origin) and obj(settings)["supplement_catalog_origin"]==obj(inv)["origin"]
    print("16 unbound 甲+乙 catalog rejected without any writes; exact 甲 catalog with prior metadata/picture accepted",flush=True)

def proof15_reextract(d,a):
    # The exact same directory/settings are reused while LCF data/INI are
    # replaced by freshly generated, different actual encoded game bytes.
    case=d/"reextract";app,g,w=fixture(case,a,src="65001")
    cfg=obj(app/"app_config.json");cfg["pro_mode_settings"]["export_scope"]["game_title"]=True;write(app/"app_config.json",cfg)
    conf=w/"project.json";key=os.path.normcase(str(g.resolve()))
    direct={"note.txt":"かな".encode("cp932"),"modern.txt":"かな".encode("utf8")}
    for n,v in direct.items():write(g/n,v)
    with backend(app) as b:
        path(b,g)
        # New Japanese CP932 LCF even though saved profile was UTF-8; INI
        # is a separate GBK file so its misleading declaration cannot
        # determine the data encoding.
        game_data(g,code="cp932")
        ini="[RPG_RT]\r\nGameTitle=かな\r\n[EasyRPG]\r\nEncoding=936\r\n".encode("gbk")
        write(g/"RPG_RT.ini",ini)
        task(b,"initialize")
        assert obj(conf)["game_paths"][key]["source_encoding"]=="932"
        assert (g/"note.txt").read_bytes()=="かな".encode("gbk") and (g/"modern.txt").read_bytes()==direct["modern.txt"]
        assert (g/"RPG_RT.ini").read_bytes()==ini
        task(b,"export");assert body(g/"StringScripts/title.txt").splitlines()[1]=="かな"
        assert "こんにちは" in body(g/"StringScripts/Map0001.txt")
        # Same path again, truly GBK data and independent UTF-8 BOM INI;
        # the stale CP932 setting must NOT convert even a Japanese README.
        game_data(g,code="gbk",title="简体中文")
        ini="[RPG_RT]\r\nGameTitle=简体中文\r\n[EasyRPG]\r\nEncoding=932\r\n".encode("utf-8-sig")
        write(g/"RPG_RT.ini",ini);write(g/"note.txt",direct["note.txt"])
        task(b,"initialize")
        assert obj(conf)["game_paths"][key]["source_encoding"]=="936"
        assert (g/"note.txt").read_bytes()==direct["note.txt"] and (g/"RPG_RT.ini").read_bytes()==ini
        task(b,"export");assert body(g/"StringScripts/title.txt").splitlines()[1]=="简体中文"
        proof={p:ident(p) for p in [conf,g/"RPG_RT.ini",g/"note.txt",g/"Map0001.lmu"]}
        write(case/"fail-detector","1");task(b,"initialize",ok=False)
        assert all(ident(p)==digest for p,digest in proof.items())

    print("15 same-path UTF8→CP932→GBK actual data detection, notes, independent INI and subsequent export passed",flush=True)

def make_native_launch_probe(p,a,request,role):
    # Keep the bundled recorder's existing Python delegate for actual
    # --detect-encoding/Kai queries. Only the no-argument launch uses a
    # native receipt. On Linux preserve the shebang as a delegate too;
    # both hosts therefore exercise the very same native launch helper.
    if os.name!="nt" and p.is_file():
        write(p.with_suffix(".parity.py"),p.read_bytes())
        p.unlink()
    if not p.is_file():shutil.copy2(a.backend.resolve(),p)
    write(p.with_suffix(".launch.json"),{"request":str(request),"role":role})

def launch_diagnostics(b,case,nonce,code,wanted):
    log=case/"calls.jsonl"
    return {"encoding":code,"expected_role":wanted,"nonce":nonce,
        "detector_and_calls":notes(log)[-12:],"backend_log":list(b.log),
        "stderr":list(b.stderr),
        "receipts":[(p.name,p.read_text("utf-8",errors="replace")) for p in case.glob(nonce+".*.json")]}

def proof17_reextract_launch(d,a):
    case=d/"launch-reextract";app,g,w=fixture(case,a,src="932")
    request=case/"launch-request.json"
    local=g/"RPG_RT.exe"
    bundled=app/"modules/EasyRPG/Player.exe"
    make_native_launch_probe(local,a,request,"RPG_RT")
    make_native_launch_probe(bundled,a,request,"bundled")
    key=os.path.normcase(str(g.resolve()))
    with backend(app) as b:
        path(b,g)
        for enc,wanted,expected_prog in [("utf8","bundled",bundled),("cp932","RPG_RT",local)]:
            game_data(g,code=enc)
            source_hash=ident(g/"RPG_RT.ldb")
            nonce=uuid.uuid4().hex
            write(request,{"nonce":nonce})
            assert not list(case.glob(nonce+".*.json"))
            # The history remains 932 before both launches. The actual
            # LCF data changes independently and determines the player.
            saved=obj(w/"project.json")["game_paths"][key]["source_encoding"]
            assert saved=="932",saved
            print("17r launch request:",json.dumps({"encoding":enc,"historical_profile":saved,"wanted":wanted,
                  "expected_exe":str(expected_prog),"cwd":str(g),"ldb_sha256":source_hash,"nonce":nonce}),flush=True)
            start_calls=len(notes(case/"calls.jsonl"))
            task(b,"start_game")
            calls=notes(case/"calls.jsonl")[start_calls:]
            detect=[r for r in calls if r[0]=="kai" and r[2]==["--detect-encoding"]]
            assert len(detect)==1 and Path(detect[0][1]).samefile(g),launch_diagnostics(b,case,nonce,enc,wanted)
            if getattr(a,"shipped",None):
                actual=[r for r in calls if r[0]=="actual-detector"]
                assert len(actual)==1 and actual[0][2]==0 and actual[0][3].strip().casefold()==DETECT_NAME[enc],launch_diagnostics(b,case,nonce,enc,wanted)
                print("17r actual detector:",json.dumps(actual),flush=True)
            # Await an atomic complete receipt for this nonce; no reused
            # marker, no interpreting successful dispatch as successful
            # launch, and a specific diagnostic if the process never
            # starts, starts in the wrong place or fails after starting.
            deadline=time.monotonic()+15
            while time.monotonic()<deadline:
                completed=list(case.glob(nonce+".*.complete.json"))
                if completed:break
                time.sleep(.03)
            else:raise AssertionError(("17r native launch receipt timeout",launch_diagnostics(b,case,nonce,enc,wanted)))
            started=list(case.glob(nonce+".*.started.json"))
            assert len(completed)==len(started)==1,launch_diagnostics(b,case,nonce,enc,wanted)
            entry,end=obj(started[0]),obj(completed[0])
            assert entry["phase"]=="started" and end["phase"]=="complete" and end["pid"]>0
            for field in ["nonce","pid","role","exe","cwd","argv"]:
                assert entry[field]==end[field],(field,entry,end)
            assert end["nonce"]==nonce and end["role"]==wanted and end["argv"]==[]
            assert Path(end["exe"]).samefile(expected_prog) and Path(end["cwd"]).samefile(g),(end,expected_prog,g)
            assert end["ldb_sha256"]==source_hash and ident(g/"RPG_RT.ldb")==source_hash
            print("17r actual native process receipt:",json.dumps(end,ensure_ascii=False),flush=True)
        # A failed detector does not start either program. Keep earlier
        # successful receipts and use a distinct nonce for the rejection.
        nonce=uuid.uuid4().hex;write(request,{"nonce":nonce})
        write(case/"fail-detector","1")
        fail_calls=len(notes(case/"calls.jsonl"))
        ev=task(b,"start_game",ok=False)
        assert any(e.get("event")=="failed" and "EasyRPG 编码检测失败" in e.get("text","") for e in ev),ev
        attempts=[r for r in notes(case/"calls.jsonl")[fail_calls:] if r[0]=="kai" and r[2]==["--detect-encoding"]]
        assert len(attempts)==1 and Path(attempts[0][1]).samefile(g),attempts
        deadline=time.monotonic()+2
        while time.monotonic()<deadline:
            assert not list(case.glob(nonce+".*.json")),launch_diagnostics(b,case,nonce,"failure","none")
            time.sleep(.03)
        print("17r failed detector: no native receipt",flush=True)
    print("17 actual same-path changed source selects UTF8 safe Player then native RPG_RT, not saved historical code",flush=True)

def proof17_launch(d,a):
    sets=[("65001",["Player","bundled"],"Player"),("65001",["Game","RPG_RT","bundled"],"bundled"),("65001",["RPG_RT"],None),("932",["Player","Game","RPG_RT"],"Player"),("932",["Game","RPG_RT"],"Game"),("932",["RPG_RT"],"RPG_RT"),("932",["bundled"],None)]
    for i,(code,files,wanted) in enumerate(sets):
        case=d/f"launch-{i}"; app,g,w=fixture(case,a,src=code)
        if "bundled" not in files: (app/"modules/EasyRPG/Player.exe").unlink()
        for n in set(files)-{"bundled"}:
            make_exe(g/(n+".exe"),f"from pathlib import Path\nimport os\nPath({str(case/'launched')!r}).write_text({n+'|'!r}+os.getcwd())")
        with backend(app) as b:
            path(b,g);task(b,"start_game",wanted is not None)
            for _ in range(150):
                if not wanted or (case/"launched").exists():break
                time.sleep(.01)
        assert (body(case/"launched") if (case/"launched").exists() else None)==(wanted+"|"+str(g) if wanted else None)
    print("17 real process selection/cwd and refusal 7/7",flush=True)

class FakeAI(BaseHTTPRequestHandler):
    def log_message(self,*args):pass
    def do_POST(self):
        assert self.client_address[0]=="127.0.0.1"
        raw=json.loads(self.rfile.read(int(self.headers.get("Content-Length",0))))
        self.server.calls.append(raw)
        q=raw["messages"][-1]["content"]
        if "BATCH " in q:
            data=json.JSONDecoder().raw_decode(q.split("BATCH ",1)[1].strip())[0]
            ans=json.dumps({"translations":[{"id":r["id"],"text":"测试译文"+str(r["id"])} for r in data]},ensure_ascii=False)
        else:ans="原文,译文,类别,描述" if q.startswith("ENT") else "原文,译文,对应原名,性别,年龄,性格,口吻,描述"
        content=json.dumps({"choices":[{"message":{"content":ans},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}).encode()
        self.send_response(200);self.send_header("Content-Type","application/json");self.send_header("Content-Length",str(len(content)));self.end_headers();self.wfile.write(content)

def proof17_easy(d,a):
    server=ThreadingHTTPServer(("127.0.0.1",0),FakeAI);server.calls=[]
    t=threading.Thread(target=server.serve_forever,daemon=True);t.start()
    try:
        for mode in ["legacy","utf8"]:
            case=d/("easy-"+mode);app,g,work=fixture(case,a,mode=mode,src="65001" if mode=="legacy" else "936",server=f"http://127.0.0.1:{server.server_port}/v1")
            # A real, silent, synthetically named physical resource. Use the
            # non-picture path to avoid making any image-migration assertion.
            game_data(g,charname="かな")
            pixels=png8(24,32,bytes(24*32));write(g/"CharSet/かな.png",pixels)
            before_map=(g/"Map0001.lmu").read_bytes()
            data=(g/"RPG_RT.ldb").read_bytes()
            with backend(app) as b:
                path(b,g);ev=task(b,"easy_flow")
            titles=[e["text"] for e in ev if e.get("event")=="easy_status"]
            assert len(titles)==9 and all(s in t for s,t in zip(["初始化","导出文本","重写文件名","制作JSON","生成世界观字典","翻译JSON","释放JSON","导入文本","翻译完成"],titles)),titles
            writes=[row for row in notes(case/"calls.jsonl") if row[0]=="rw"]
            exports=[i for i,r in enumerate(writes) if "-export" in r[2] and "-pictureframes" not in r[2]]; ren=[i for i,r in enumerate(writes) if "-F" in r[2]]
            assert exports and ("-import" in writes[-1][2]) and all(writes[i][3]==data.hex() and writes[i][4]==before_map.hex() and writes[i][2][writes[i][2].index("-readcode")+1]=="932" for i in exports),writes
            assert (bool(ren)==(mode=="legacy")) and (not ren or max(exports)<min(ren)),writes
            assert (g/"CharSet/かな.png").read_bytes()==pixels
            if mode=="legacy":
                assert (g/"CharSet/u304bu306a.png").read_bytes()==pixels
            else: assert not (g/"CharSet/u304bu306a.png").exists()
            field=(g/"Map0001.lmu").read_bytes()
            wanted=("u304bu306a".encode() if mode=="legacy" else "かな".encode("utf8"))
            assert chunk(0x15,wanted) in field,("lost actual character-file reference",field.hex(),wanted)
            assert "测试译文" in str(obj(work/"translated/translation_translated.json"))
            assert "测试译文" in str(exporter(a,g,"936" if mode=="legacy" else "65001",case/"easy-reread"))
            print(f"17 {mode}: all eight real dispatched stages, stale-profile re-detection, actual LCF/filename and loopback-only translation passed",flush=True)
    finally:server.shutdown();server.server_close()

def detector_preflight(d, player):
    # This is a native binary probe, not the Linux recorder; all source
    # bytes are generated and are intentionally free of real game assets.
    assert player.is_file(),player
    print("Kai native detector SHA-256:",ident(player),flush=True)
    for codec,expected in DETECT_NAME.items():
        for old in (True,False):
            g=d/("detector-"+codec+("-old-switch-only" if old else "-terms"))
            tree_fixture(g);game_data(g,code=codec,switch_only=old)
            # INI encoding hint intentionally differs from the LCF data.
            wrong="932" if codec!="cp932" else "936"
            write(g/"RPG_RT.ini",f"[RPG_RT]\r\nGameTitle=Independent INI\r\n[EasyRPG]\r\nEncoding={wrong}\r\n".encode("ascii"))
            r=subprocess.run([str(player.resolve()),"--detect-encoding"],cwd=g,capture_output=True,timeout=30)
            out=r.stdout.decode("utf-8").strip()
            print(json.dumps({"fixture":g.name,"declared_ini":wrong,"ldb_sha256":ident(g/"RPG_RT.ldb"),
                              "terms_bytes":0 if old else len(DETECT_TEXT[codec].encode(codec)),
                              "native_stdout":out,"returncode":r.returncode,"expected":None if old else expected},ensure_ascii=False),flush=True)
            if not old:
                assert r.returncode==0 and out.casefold()==expected,(codec,out,r.stderr)
    print("Actual Kai three distinct detected encodings with independently wrong INI: passed",flush=True)

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--backend",type=Path)
    mode=parser.add_mutually_exclusive_group();mode.add_argument("--mono",type=Path);mode.add_argument("--package",type=Path)
    parser.add_argument("--detect-only",action="store_true")
    parser.add_argument("--player",type=Path)
    parser.add_argument("--expect-commit")
    parser.add_argument("--keep",type=Path);parser.add_argument("--cases",default="14,15,15r,16,16r,17a,17b,17r,3020")
    args=parser.parse_args()
    if args.detect_only:
        if os.name!="nt" or not args.player:
            parser.error("--detect-only requires native Windows and --player <actual PE>")
    elif not args.backend or not (args.mono or args.package) or args.player:
        parser.error("full suite requires --backend and --mono or --package")
    os.environ["NO_PROXY"]="localhost,127.0.0.1"; os.environ["no_proxy"]=os.environ["NO_PROXY"]
    from test_rm3020_windy import proof as proof3020
    funcs={"3020":proof3020,"14":proof14,"15":proof15,"15r":proof15_reextract,"16":proof16,"16r":proof16_unbound_extra,"17a":proof17_launch,"17b":proof17_easy,"17r":proof17_reextract_launch}
    def run(d):
        if args.detect_only:
            detector_preflight(d,args.player.resolve())
            return
        if args.package:
            if os.name!="nt" or not args.expect_commit:parser.error("--package requires native Windows and --expect-commit")
            args.shipped=(d/"verified-package").resolve()
            receipt=Package(args.package,args.expect_commit,allow_local=True).stage(args.shipped)
            os.environ["WINDY_RM_TEST_HARNESS"]=str(args.backend.resolve())
            print("Native package bytes:",json.dumps(receipt),flush=True)
            detector_preflight(d,args.shipped/"_internal/modules/EasyRPG/Player.exe")
        elif os.name=="nt":parser.error("On Windows use --package, not --mono.")
        for key in args.cases.split(","):funcs[key](d,args)
    if args.keep:
        d=args.keep.resolve();d.mkdir(parents=True,exist_ok=False);run(d)
    else:
        with tempfile.TemporaryDirectory(prefix="windy-rm26-") as tmp:run(Path(tmp))
if __name__=="__main__":main()
