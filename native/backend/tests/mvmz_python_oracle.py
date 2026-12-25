"""Regenerate the committed MV/MZ differential fixture, or run the pinned
Python exporter/importer on a synthetic directory created by the Rust tests.
No game is executed, no network or API access is needed. Requires a checkout
with the historical Git objects. Usage: python .../mvmz_python_oracle.py layout
(or export /tmp/generated-project, import /tmp/generated-project).
"""
import importlib
import json
import queue
import subprocess
import sys
import tempfile
from pathlib import Path

REV="6f9af607a4c9ce3606f928fa699076481bee1909"
def main():
    with tempfile.TemporaryDirectory() as tmp:
        root=Path(tmp)
        for f in ("core/engines/mvmz.py","core/utils/file_system.py"):
            p=root/f
            p.parent.mkdir(parents=True,exist_ok=True)
            p.write_bytes(subprocess.check_output(["git","show",REV+":"+f],cwd=Path(__file__).resolve().parents[3]))
        sys.path.insert(0,str(root))
        mod=importlib.import_module("core.engines.mvmz")
        mode=sys.argv[1]
        if mode!="layout":
            if mode not in ("export","import"): raise ValueError(mode)
            game=Path(sys.argv[2]).resolve()
            # Never run the oracle on a real project.
            assert game.name=="generated-project" and (game.parent/"permit-synthetic-python-oracle").is_file()
            (mod.export_to_string_scripts if mode=="export" else mod.import_from_string_scripts)(str(game),queue.Queue())
            return
        sysdb={"advanced":{"uiAreaWidth":540,"screenWidth":816,"fontSize":20},"faceSize":80,"iconSize":28,"editor":{"messageWidth1":18,"messageWidth2":10}}
        profiles=[
            ({},[]),(sysdb,[]),
            (sysdb,[{"name":"NRP_MessageWindow","status":True,"parameters":{"MessageFontSize":"22","WindowWidth":"(Graphics.boxWidth-44)/2"}}]),
            (sysdb,[{"name":"NRP_MessageWindow","status":True,"parameters":{"MessageFontSize":"18","WindowWidth":"Graphics._width * .5 - (20 + 30)"}}]),
            (sysdb,[{"name":"NRP_MessageWindow","status":False,"parameters":{"MessageFontSize":"4","WindowWidth":"60"}}]),
            (sysdb,[{"name":"NRP_MessageWindow","status":True,"parameters":{"MessageFontSize":"24","WindowWidth":"Graphics.boxWidth / 0"}}]),
            (sysdb,[{"name":"NRP_MessageWindow","status":True,"parameters":{"WindowWidth":"window.innerWidth || 400"}}]),
            (sysdb,[{"name":"QuestSystem","status":True,"parameters":{"WindowSize":json.dumps({"CommandWindowWidth":350})}}])
        ]
        cases=[
            "かきくけこ、。」「終！ AB!? １２３４５",
            "天地玄黄宇宙洪荒日月盈昃辰宿列張"*2,
            "Ae\u0301Ω·漢字 α\u200d漢 IV ～ ｱ Ａ©∞□끝",
            "\\C[2]色\\I[1]図標\\FS[38]字字字\\{字\\}末",
            "説明文\\C[0]直接報酬：百円、追加。‥",
            "First\t\tline with punctuation,\n次の行\n",
        ]
        (root/"data").mkdir();(root/"js").mkdir()
        profiles_out=[]
        for system,plugins in profiles:
            (root/"data/System.json").write_text(json.dumps(system),encoding="utf8")
            (root/"js/plugins.js").write_text("var $plugins="+json.dumps(plugins)+";",encoding="utf8")
            layout=mod._load_mvmz_message_layout(str(root),str(root/"data"))
            quest=mod._load_questsystem_detail_units(str(root),str(root/"data"),layout)
            profiles_out.append(dict(system=system,plugins=plugins,metrics=[layout.base_font_size,layout.no_face_units,layout.face_units,layout.icon_units],quest=quest,
                expected=[dict(plain=mod._wrap_mvmz_message_text(s,has_face=False,layout=layout),
                    face=mod._wrap_mvmz_message_text(s,has_face=True,layout=layout),
                    detail=mod._wrap_questsystem_detail_text(s,limit_units=quest,layout=layout) if quest else None) for s in cases]))
        print(json.dumps(dict(rev=REV,cases=cases,profiles=profiles_out),ensure_ascii=False,indent=2))
if __name__=="__main__":
    main()
