"""Capture original f788 _region calls on self-generated images only.

Feed its fresh result to WINDY_LEGACY_REGION_ORACLE. Relative glyph, resolved
layer and row metadata are old function inputs; no historical layouts or real
game source are read. Font profiles may be selected exactly as in the sibling
public locator oracle. This file must never be used to publish font inventories.
"""
import argparse, base64, json, sys, zlib
from pathlib import Path
from test_legacy_picture_oracle import check_old_root, encode, locator_oracle, SCALAR_DISABLED

parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument("--legacy-root",type=Path,required=True)
parser.add_argument("--output",type=Path,required=True)
parser.add_argument("--font-mode",choices=("misaki","all"),default="misaki")
args=parser.parse_args()
root=args.legacy_root.resolve();check_old_root(root)
import os
if os.name!="nt":os.environ.setdefault("NPY_DISABLE_CPU_FEATURES",SCALAR_DISABLED)
sys.path.insert(0,str(root))
import numpy as np
from PIL import Image
from importlib.metadata import version
from core.utils import file_system
file_system._picture_worker_resource_root=str(root)
from core.engines import rm_small_text as font
import ahocorasick
if np.__version__!="1.26.4" or version("pyahocorasick")!="2.3.1" or font.Automaton is not ahocorasick.Automaton:raise SystemExit("old NumPy/Aho mismatch")
if os.name!="nt" and any(np.core._multiarray_umath.__cpu_features__.get(k) for k in ("AVX512_SKX","AVX2")):raise SystemExit("scalar NumPy sort not active")
from core.engines.picture import recognition as old
from core.engines.picture import background,joining
from core.engines.rm_small_text import Hit,Shape,Variant
cells=[c for c in font._glyphs() if args.font_mode=="all" or c[0]==0]
source_cases=locator_oracle(font,np,cells,args.font_mode,{})["sources"]
original=old._region
captures=[]; current=''
packed={'ink','ink_palette','background','source_shadow','source_shadow_colors','source_background'}
def mat(v):return {'width':int(v.shape[1]),'height':int(v.shape[0]),'data':v.ravel().tolist()}
def vdata(v):return dict(face=v.face,ch=v.char,bearing=v.bearing,advance=v.advance,bold=bool(v.bold),cropped_bottom=list(v.cropped_bottom),missing_column=v.missing_column)
def ldata(line):
 return dict(top=line.top,size=line.size,letters=[{'dy':c.dy,'variant':vdata(c.variant),'hit':{'left':c.hit.left,'right':c.hit.right,'shape':dict(height=c.hit.shape.height,columns=list(c.hit.shape.columns),variants=[vdata(v)for v in c.hit.shape.variants],area=c.hit.shape.area,anchor=bool(c.hit.shape.anchor),clipped=bool(c.hit.shape.clipped))}}for c in line.letters],column_end=line.column_end,column_start=line.column_start,strip=bool(line.strip))
def serialize(parts,pixels,palette,tables,*,align='left',pitch=16):
 result=original(parts,pixels,palette,tables,align=align,pitch=pitch)
 vals=[]
 for l,box,mask,plate in parts:
  vals.append(dict(line=ldata(l),bounds=list(box),ink=mat(mask),plate=dict(pixels=mat(plate.pixels),shade=plate.shade,shadow=mat(plate.shadow),outline=plate.outline,protected=plate.protected,source_only=bool(plate.source_only),sampled_repeat=bool(plate.sampled_repeat),inner_shadow=plate.inner_shadow)))
 expect=None if result is None else {k:(zlib.decompress(bytes.fromhex(v)).hex()if k in packed else v)for k,v in result.items()}
 captures.append(dict(name=current,parts=vals,pixels=mat(pixels),palette=palette.tolist(),tables=[[{'height':im.shape[0],'width':im.shape[1],'data':im.reshape(-1,3).tolist()}for im in t]for t in tables],align=align,pitch=pitch,expected=expect))
 return result
old._region=serialize
for src in source_cases:
 if 'glyph_' not in src['name'] and 'actual_face_' not in src['name'] and 'stripe' not in src['name']:continue
 current=src['name'];w,h=src['width'],src['height'];im=Image.frombytes('P',(w,h),base64.b64decode(src['pixels']));im.putpalette(np.array(src['palette'],np.uint8).tobytes());old.recognize(im,[],sheet=True,review=[])
# Controlled valid physical layers, independently generated from arbitrary
# simple glyph geometry and original region model. No font material.
palette=np.array([[20,40,60],[240,226,220],[8,8,8],[45,67,89],[60,80,70],[8,9,10],[90,20,40],[25,44,65]],np.uint8)
def fake_line(y,h,x,text,bold=False,strip=False,columns=None,dy=0,cropped=None):
 letters=[]
 for i,ch in enumerate(text):
  cols=columns if columns is not None else [5,38,17,72]
  v=Variant(0,ch,0,5,bold=bold,cropped_bottom=bytes(cropped)if cropped and i==0 else b'')
  s=Shape(h+dy, np.asarray(cols,np.dtype('<u2')).tobytes(), (v,),sum(c.bit_count()for c in cols),True)
  letters.append(joining.Letter(Hit(x+i*5,x+i*5+len(cols),s),v,dy))
 return joining.Line(y,h,tuple(letters),x+33 if strip else None,0,strip)
def part(pixels,line,box,*,shade=2,outline=0,protected=(),source_only=False,sampled_repeat=False,inner=None,spill=False):
 x,y,r,b=box;ink=np.zeros((b-y,r-x),bool)
 for c in line.letters:
  m=c.hit.shape.mask().astype(bool)
  if c.dy>=0:
   area=ink[c.dy:c.dy+m.shape[0],c.hit.left-x:c.hit.right-x];area|=m[:area.shape[0],:area.shape[1]]
 shadow=old._cast_shadow(ink)if shade is not None else np.zeros_like(ink)
 tile=pixels[y:b,x:r];base=tile.copy();tile[ink]=1
 if shade is not None:tile[shadow]=shade
 if spill:
  cast=np.r_[False,ink[-1,:-1]];pixels[b,x:r]=np.where(cast,shade,base[-1])
 return(line,box,ink,background.Plate(base,shade,shadow,outline,protected,source_only,sampled_repeat,inner))
for k in range(18):
 current='synthetic_source_'+str(k);pixels=np.zeros((58,70),np.uint8);parts=[];align='left';pitch=16
 # 10/12/8px base; 12/14 row pitch and variations, bold, strip, sprites,
 # source-only shadow, protected points, outline/inner shadow and offsets.
 h=10 if k==2 else 8 if k==6 else 12;y=4;x=5
 line=fake_line(y,h,x,'文\ufffc字'if k==4 else '文字',bold=k==3,strip=k==5,dy=1 if k==2 else 0,columns=[5,38,17,(1<<(h-1))|4] if k==1 else None,cropped=[0,0,0,1]if k==1 else None)
 parts.append(part(pixels,line,(x,y,x+12,y+h+(2 if k==2 else 0)),shade=None if k==6 else 2,outline=4 if k==7 else 0,protected=((1,2),)if k==8 else (),source_only=k==9,sampled_repeat=k==10,inner=2 if k==7 else None,spill=k==1))
 if k in(11,12,13,14,15,16):
  pitch=14;y2=19 if k==11 else 17;x2=7;line2=fake_line(y2,12,x2,'確認');parts.append(part(pixels,line2,(x2,y2,x2+12,y2+12),shade=5 if k==13 else 2,protected=((0,0),)if k==14 else ()))
  if k==12:pixels[16,10]=1 # gap rejection
  if k==15:pixels[4,18]=1 # side-column disagreement
  if k==16:pixels[17,5]=7 # valid small observed palette deviation
 if k==17:
  box=parts[0][1];mask=parts[0][3].shadow;pixels[box[1]:box[3],box[0]:box[2]][mask]=5 # actual distinct shadow colors
 if k==0:align='center'
 old._region(parts,pixels,palette,[],align=align,pitch=pitch)
args.output.parent.mkdir(parents=True,exist_ok=True)
args.output.write_text(json.dumps(captures,ensure_ascii=False,separators=(',',':'),default=lambda v:int(v)),encoding='utf-8')
print('cases',len(captures),'pass',sum(c['expected']is not None for c in captures),'natural',[(c['name'],c['expected']is not None)for c in captures if not c['name'].startswith('synthetic')]);
