"""Read-only CI diagnostic of two entirely synthetic, separate same-byte picture resources."""
import json, pathlib, subprocess, sys, tempfile
from test_picture_migration_package import Misaki, png8, show_picture, common_events, lcf_blob, source_fingerprint, sha
ROOT=pathlib.Path(__file__).resolve().parents[1]
EXE=ROOT/'modules/RPGRewriter/RPGRewriter.exe'
FONT=Misaki(ROOT/'modules/PictureFonts/misaki-gothic.zip')
CODE='932'; codec=['-readcode',CODE,'-filereadcode',CODE,'-miscreadcode',CODE]
def call(stage,args,answer=False):
    p=subprocess.run([str(EXE),str(stage/'RPG_RT.lmt'),*args],cwd=stage,input=b'Y\n' if answer else b'',capture_output=True,timeout=60)
    if p.returncode!=0:raise RuntimeError((args,p.returncode,(p.stdout+p.stderr).decode('utf-8','replace')[-1000:]))
    return (p.stdout+p.stderr).decode('utf-8','replace')[-1000:]
def snap(game):
    out={}
    for f in sorted((game/'Picture').glob('*.png')):
        stat=f.stat();out[f.name]={'dev':stat.st_dev,'ino':stat.st_ino,'blake2b':source_fingerprint(f.read_bytes()),'sha256':sha(f.read_bytes())}
    return out
def refs(game,name):
    index=game/name;call(game,['-export','-pictureframes',str(index),*codec]);assert index.is_file()
    return json.loads(index.read_text(encoding='utf-8-sig'))
def for_name(frames,name):
    key=pathlib.PurePosixPath(name).stem.casefold()
    found=[v for k,v in frames.items() if pathlib.PurePosixPath(k.replace('\\','/')).stem.casefold()==key]
    assert len(found)==1,(name,frames)
    return found[0]
def main():
    stems=['画面甲','画面乙'];names=[s+'.png' for s in stems]
    for stem in stems: assert stem.encode('cp932').decode('cp932')==stem
    raw=bytearray(144*32);FONT.paint(raw,144,32,8,4,'通常攻撃');FONT.paint(raw,144,32,80,4,'項目選択')
    rendered=png8(144,32,raw)
    with tempfile.TemporaryDirectory(prefix='windy-two-physical-same-bytes-') as tmp:
        game=pathlib.Path(tmp);(game/'Picture').mkdir()
        for n in names: (game/'Picture'/n).write_bytes(rendered)
        events=[(1,'Generated independent same-image sources',[show_picture(stems[0],1,grid=(2,1,0,1)),show_picture(stems[1],2,grid=(1,2,0,1))])]
        (game/'RPG_RT.ldb').write_bytes(common_events(events,'cp932'))
        (game/'RPG_RT.lmt').write_bytes(lcf_blob(b'LcfMapTree')+bytes(4))
        (game/'RPG_RT.ini').write_bytes('[RPG_RT]\r\nGameTitle=Generated\r\n'.encode('cp932'))
        before=snap(game); assert set(before)==set(names)
        assert len({v['blake2b'] for v in before.values()})==1
        assert all(v['ino'] for v in before.values()) and len({(v['dev'],v['ino']) for v in before.values()})==2,'not distinct physical objects'
        frame_before=refs(game,'frame-before.json');own_before={n:for_name(frame_before,n) for n in names}
        assert own_before[names[0]]!=own_before[names[1]],own_before
        flog=call(game,['-F','Y',*codec]);f=game/'filelist.txt';assert f.is_file()
        lines=f.read_bytes().decode('utf-8-sig','replace').splitlines();out=[];prev='';pairs=[]
        for line in lines:
            if line.strip()=='___' and prev:
                new=''.join(ch if ch.isascii() else f'u{ord(ch):04x}' for ch in prev)
                out.append(new);pairs.append([prev,new]);prev=''
            else:out.append(line);prev=line
        (game/'input.txt').write_bytes(('\r\n'.join(out)+'\r\n').encode('utf-8'))
        rlog=call(game,['-rewrite','-all',*codec,'-writecode',CODE,'-filewritecode',CODE,'-miscwritecode',CODE,'-log','null'],True)
        after=snap(game);frame_after=refs(game,'frame-after.json')
        results=[]
        for old in names:
            item=before[old];same_ino=[n for n,v in after.items() if (v['dev'],v['ino'])==(item['dev'],item['ino'])]
            matches=[n for n,v in after.items() if n not in before and pathlib.Path(n).suffix.lower()==pathlib.Path(old).suffix.lower() and v['blake2b']==item['blake2b']]
            moved=same_ino[0] if len(same_ino)==1 else None
            new_ref=for_name(frame_after,moved) if moved else None
            results.append({'old':old,'same_physical_identity':same_ino,'current_native_fallback_matches':matches,'current_native_guard_would_reject':old not in after and len(matches)!=1,'moved':moved,'new_is_ascii':bool(moved and moved.isascii()),'source_sha_unchanged':bool(moved and item['sha256']==after[moved]['sha256']),'refs_before':own_before[old],'refs_after':new_ref,'actual_frame_ref_preserved':new_ref==own_before[old]})
        receipt={'rewriter_sha256':sha(EXE.read_bytes()),'before':before,'after':after,'raw_filelist_lines':lines,'actual_input_pairs':pairs,'frame_before':frame_before,'frame_after':frame_after,'results':results,'filelist_log':flog,'rewrite_log':rlog}
    print(json.dumps(receipt,ensure_ascii=False))
    pathlib.Path(sys.argv[1]).write_text(json.dumps(receipt,ensure_ascii=False,indent=2),encoding='utf-8')
if __name__=='__main__':main()
