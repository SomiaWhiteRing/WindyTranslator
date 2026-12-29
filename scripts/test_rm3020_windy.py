"""Maniac 3020: ship-gated Windy stdio -> real writer -> LCF byte oracle.
No real projects, model requests, or game assets. Invoked by test_rust26_rm.
"""
import base64
import json


def proof(d, a):
    from test_rust26_rm import (backend, bank, ber, blob, chunk, fixture, ident,
                                obj, path, task, write)
    # UTF-8 no-op, and the real two-step CP932 -> GBK import followed by
    # in-place revisions. The independent oracle builds complete LMU bytes
    # directly; a matching result cannot hide command or neighbor drift.
    source = ["\n", "\n\n", " 目~\r\n\t同文  ", "同文", "", "\\V[1]\\!", "明示空", "##\n#Message#"]
    def map_bytes(words, codec):
        def cmd(op,text,args=(),indent=0):
            return (ber(op)+ber(indent)+blob(text.encode(codec))+ber(len(args))
                    +b"".join(ber(x & 0xffffffff) for x in args))
        cc = cmd(10110,"Neighbor")
        for i,text in enumerate(words):
            cc += cmd(3020,text,(0,-1,0,1,1,0,0),i%2)
        cc += cmd(3020,"assets/file.dat",(0,1,0,0xc01,0,0,0))
        cc += cmd(12410,"SENTINEL")+cmd(0,"")
        page=bank([(2,[(0x33,ber(len(cc))),(0x34,cc)])])
        return blob(b"LcfMapUnit")+chunk(0x51,bank([(3,[(1,b"EV"),(5,page)])]))+b"\0"
    def inspect(root):
        raw=(root/"Map0001.txt").read_text("utf-8-sig").splitlines()
        return [json.loads(base64.urlsafe_b64decode(s.split(" ",1)[1]+"==="))
                for s in raw if s.startswith("@RM3020V2 ")]
    for enc,mode,target in [("65001","utf8","utf8"),("932","legacy","gbk")]:
        case=d/("rm3020-"+enc);app,game,work=fixture(case,a,mode,src=enc)
        codec={"932":"cp932","65001":"utf8"}[enc]
        lmu=game/"Map0001.lmu";write(lmu,map_bytes(source,codec))
        with backend(app) as b:
            path(b,game);task(b,"export");task(b,"create_json")
            src=game/"StringScripts_Origin";live=game/"StringScripts"
            rows=inspect(src);assert [o["source"] for o in rows]==source,rows
            assert [o["ordinal"] for o in rows]==list(range(len(source)))
            assert all(base64.b64decode(o["raw"])==t.encode(codec) for o,t in zip(rows,source))
            cats=obj(work/"untranslated/translation.json")["Map0001.txt"]
            seen=[(k,m["text_to_translate"]) for k,m in cats.items() if "rm3020_receipt" in m]
            assert [v for _,v in seen]==["目~","同文","同文","明示空","##","#Message#"],seen
            assert len({k for k,_ in seen})==len(seen)
            dest=work/"translated/translation_translated.json"
            expected=source.copy()
            def deploy(changes,ok=True):
                write(dest,{"Map0001.txt":{k:dict(text=v,status="success",manual=True,
                     rm3020_receipt=cats[k]["rm3020_receipt"]) for k,v in changes}})
                task(b,"release_json");task(b,"import",ok)
            def check():
                assert lmu.read_bytes()==map_bytes(expected,target), (case,expected)
                assert not list(game.rglob(".rpgrewriter-3020-applied.json"))
            deploy([]);check()
            first,second=seen[1][0],seen[2][0]
            deploy([(first,"改~"),(second,"一"),(seen[3][0],"")])
            expected[2]=" 目~\r\n\t改"+("～" if target=="gbk" else "~")+"  "
            expected[3]="一";expected[6]="";check()
            # On an already translated game, keep A's previously translated
            # first span when only its second span is now supplied, and vice versa.
            deploy([(seen[0][0],"別"),(second,"二")])
            expected[2]=expected[2].replace("目~","別");expected[3]="二";check()
            deploy([(first,"同文"),(second,"同文")])
            expected[2]=" 別\r\n\t同文  ";expected[3]="同文";check()
            deploy([(seen[0][0],"目~"),(seen[3][0],"明示空")])
            expected[2]=source[2];expected[6]=source[6];check()
            # Corrupt the actual game externally, retaining a previously valid
            # script/selection. The whole staged transaction must abort.
            foreign=expected.copy();foreign[3]="外部";write(lmu,map_bytes(foreign,target))
            originals={f:ident(f) for f in (lmu,game/"RPG_RT.ldb",game/"RPG_RT.ini",
                                              work/"project.json",work/"rm3020-applied-v2.json")}
            deploy([(second,"禁止")],False)
            assert all(ident(f)==h for f,h in originals.items())
        print("3020 actual Rust/CLI byte roundtrip and re-edit:",codec,"->",target,flush=True)
