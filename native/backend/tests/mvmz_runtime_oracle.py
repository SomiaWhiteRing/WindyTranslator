"""Offline MV runtime + real font raster proof. Run the ignored Rust test that
constructs an original synthetic game, releases translation JSON and imports it.
WINDY_TEST_MV_CORE points at the four public MIT files from:
 https://github.com/rpgtkoolmv/corescript/tree/master/js
rpg_windows/{Window_Base,Window_Message}.js and
rpg_objects/{Game_Interpreter,Game_Message}.js. Do not download a real game.
No third-party game scripts, data, music or graphics are needed or executed.
Optional WINDY_TEST_MV_EVIDENCE points at a directory for the two PNG pages.
"""
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

core, game = map(Path,sys.argv[1:3])
expected = {
    "Window_Base.js": "356dddfe8e9ce9b417ea5b2ba8cdd4749d92aab3",
    "Window_Message.js": "6e5895f948e87fc84f6387f905f18c1a234b9c8b",
    "Game_Message.js": "827292802a0489fa97d5e374d1aeaf2e3af6b48e",
    "Game_Interpreter.js": "33d709bc1c1488878621efe1cf154b83533f5713",
}
sources = []
for name, git_blob in expected.items():
    data = (core/name).read_bytes()
    # Verify the *exact* official Git blob. No remote invocation or eval of
    # the synthetic fixture's contents; only trusted core logic is loaded.
    assert hashlib.sha1(f"blob {len(data)}\0".encode()+data).hexdigest() == git_blob, name
    sources.append(data.decode("utf-8"))
lst=json.loads(game.read_text("utf-8-sig"))["events"][1]["pages"][0]["list"]
font_path=os.environ.get("WINDY_TEST_CJK_FONT","/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc")
font=ImageFont.truetype(font_path,28)
chars=set("".join(cmd["parameters"][0] for cmd in lst if cmd["code"] in (401,405)))
widths={ch:font.getlength(ch) for ch in chars if ch!="\n"}
# Stub only assets/OS/input. Actual event commands, message gathering, face
# indents, text processing, width advancement, wait/newPage conditions and
# all glyph draw positions execute in the original MV methods.
harness=r"""
const input=JSON.parse(require('fs').readFileSync(0,'utf8'));
const assert=require('node:assert/strict');
function Window(){}
const TextManager={currencyUnit:'円'},ImageManager={reserveFace:()=>null};
const Graphics={boxWidth:296,boxHeight:624},Input={isRepeated:()=>false},TouchInput={isRepeated:()=>false};
const $gameSystem={isChinese:()=>true,isKorean:()=>false};
"""
run=r"""
const $gameMessage=new Game_Message();
const list=input.list;
const run=(code)=>{
  const ip=new Game_Interpreter();
  ip._list=list;ip._index=list.findIndex(c=>c.code===code);assert(ip._index>=0);
  ip.executeCommand();
  assert.equal(ip._waitMode,'message');
};
run(101);assert.equal($gameMessage.faceName(),'Face_A');
const logical=$gameMessage.allText().split('\n');
assert.deepEqual(logical,['天地玄','黄宇宙','洪荒日','月盈昃','辰宿列','張','']);
const op=[];let page=-1;
const w=Object.create(Window_Message.prototype);w.width=w.windowWidth();w.height=w.windowHeight();
w.contents={fontSize:28,width:w.contentsWidth(),height:w.contentsHeight(),clear(){page++},
  measureTextWidth(c){const n=input.widths[c];assert(Number.isFinite(n));return n*this.fontSize/28},
  drawText(c,x,y,maxWidth,h){const advance=this.measureTextWidth(c);
    op.push({c,x,y,h,advance,page,size:this.fontSize});
    assert(x>=168&&x+advance<=this.width,'glyph extends outside window');
    assert(y>=0&&y+h<=this.height,'line extends below window');}};
w.windowskin={getPixel:()=>"#fff"};
// Window positioning, skin, focus, saved system font selection and input are
// platform shims, not substitutions for message flow/line measurements.
w.updatePlacement=()=>{};w.updateBackground=()=>{};w.open=()=>{};
w.startMessage();let loops=0;
while(w._textState){assert(++loops<500);w.pause=false;w._waitCount=0;w.updateMessage()}
assert.equal(page+1,2);assert.equal(op.map(g=>g.c).join(''),'天地玄黄宇宙洪荒日月盈昃辰宿列張');
$gameMessage.clear();
run(105);assert.equal($gameMessage.scrollMode(),true);assert.equal($gameMessage.allText(),'天\n地\n人');
process.stdout.write(JSON.stringify({pages:page+1,rows:logical.length,scrollRows:3,
  dimensions:[w.contents.width,w.contents.height],op}));
"""
result=subprocess.run(["node","-e",harness+"\n"+"\n".join(sources)+"\n"+run],input=json.dumps({"list":lst,"widths":widths}),capture_output=True,text=True)
if result.returncode:
    raise RuntimeError(result.stderr)
r=json.loads(result.stdout);frames=[]
for page in range(r["pages"]):
    img=Image.new("L",r["dimensions"],0);draw=ImageDraw.Draw(img)
    for glyph in (g for g in r["op"] if g["page"]==page):
        x,y=glyph["x"],glyph["y"];text=glyph["c"];box=font.getbbox(text,anchor="lt")
        assert x+box[0]>=168 and x+box[2]<=img.width
        assert y+box[1]>=0 and y+box[3]<=img.height
        draw.text((x,y),text,fill=255,font=font,anchor="lt")
    assert img.getbbox();frames.append({"page":page+1,"inkBox":img.getbbox(),"pixels":sum(px!=0 for px in img.tobytes()),"rasterSha256":hashlib.sha256(img.tobytes()).hexdigest()})
    if len(sys.argv)>3:
        root=Path(sys.argv[3]);root.mkdir(parents=True,exist_ok=True);img.save(root/f"page-{page+1}.png")
del r["op"];print(json.dumps({**r,"ink":frames,"outOfBounds":0},ensure_ascii=False))
