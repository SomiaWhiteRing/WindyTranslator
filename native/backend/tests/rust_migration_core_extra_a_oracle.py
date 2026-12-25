"""Read immutable 6f9af60 helpers and print oracle values for extra A tests."""
import ast, importlib, json, pathlib, re, subprocess, sys, tempfile
REV="6f9af607a4c9ce3606f928fa699076481bee1909"
REPO=pathlib.Path(__file__).resolve().parents[3]
def get(f):return subprocess.check_output(["git","show",REV+":"+f],cwd=REPO)
with tempfile.TemporaryDirectory() as d:
 root=pathlib.Path(d)
 for f in ["core/utils/control_tokens.py","core/utils/text_processing.py","core/tasks/translation_protocol.py"]:
  p=root/f;p.parent.mkdir(parents=True,exist_ok=True);p.write_bytes(get(f))
 sys.path.insert(0,d)
 from core.utils import text_processing as text, control_tokens
 from core.tasks import translation_protocol as protocol
 mod=ast.parse(get("core/tasks/translate.py"))
 node=next(n for n in mod.body if isinstance(n,ast.Assign) and any(isinstance(t,ast.Name) and t.id=="MONSTER_FACE_RE" for t in n.targets))
 expr=ast.get_source_segment(get("core/tasks/translate.py").decode(),node)
 scope={"re":re};exec(expr,scope);face=scope["MONSTER_FACE_RE"]
 print(json.dumps({"source_aliases":{l:text.is_japanese_source(l) for l in ["日本語","日语","ja-JP","JAPANESE","English"]},"faces":{v:face.fullmatch(v) is not None for v in ["ヾ(ツ)ノ","ノ(ω\N{GRAVE ACCENT})ノ"]}},ensure_ascii=False))
 for target,replies in [("简体中文",["未訳です","中文\ue100","中文[FACE:角色]后续","[MARKER:Message] 中文","7. 中文","中文・—"]),("ja-JP",["訳したです","中文\ue100","中文[FACE:角色]后续","[MARKER:Message] 訳した","7. 中文","訳したです"])]:
  results=[]
  for i,v in enumerate(replies):
   src=f"元の文章{i}です";t=protocol.encode(src);ok,restored,_=t.restore(v);repaired=text.repair_translation_format(src,restored);processed=text.post_process_translation(repaired,src)
   valid=ok and text.validate_translation(src,repaired,processed,allow_japanese="日" in target or target.lower().startswith("ja"))[0]
   results.append([valid,processed])
  print(json.dumps({"target":target,"results":results},ensure_ascii=False))
 src="\\F[顔][2]\\M[右]「原文」\\C[3][表示]\\!　\n\\CustomPlugin[入れ子[1]][次]続き\\^　\n"
 game=root/"game";(game/"js").mkdir(parents=True);(game/"js/plugins.js").write_text('var $plugins=[{"name":"LL_StandingPicture","status":true},{"name":"LL_StandingPictureBattle","status":false}];')
 p=control_tokens.profile_from_game(str(game));t=protocol.encode(src,p)
 print(json.dumps({"protected":t.text,"edges":t.edge_constraints(),"plugins":p.enabled_plugins,"rules":p.plugin_rules},ensure_ascii=False))
 a={"original_json_key":"ことば1後","text_to_translate":"ことば1後","original_marker":"Message","speaker_id":"Face1"}
 a["_source_context"]=[{"original_json_key":s,"text_to_translate":s,"original_marker":kind,"speaker_id":"Face1"} for s,kind in [("ことば1前","Name"),("ことば1間","Choice")]]
 messages=protocol.build_messages([a],[protocol.encode(a["text_to_translate"])],[],[],[],{"context_lines":2,"user_prompt_template":"{context_section}\n待翻译条目：\n{batch_text}"})
 print(json.dumps({"context_messages":messages},ensure_ascii=False))
