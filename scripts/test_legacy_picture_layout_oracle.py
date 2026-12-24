"""Original f788 metadata oracle from freshly generated synthetic image tests.

This script regenerates the sibling public region oracle in a private
TemporaryDirectory. It never accepts a saved region/layout or game image as
an input. Use its output with WINDY_LEGACY_LAYOUT_ORACLE only for regression.
"""
from pathlib import Path
import argparse,sys,json,zlib,copy,tempfile,subprocess,os
from test_legacy_picture_oracle import check_old_root,SCALAR_DISABLED
p=argparse.ArgumentParser(description=__doc__)
p.add_argument('--legacy-root',type=Path,required=True)
p.add_argument('--output',type=Path,required=True)
p.add_argument('--font-mode',choices=('misaki','all'),default='misaki')
args=p.parse_args();root=args.legacy_root.resolve();check_old_root(root)
if os.name != 'nt':os.environ.setdefault('NPY_DISABLE_CPU_FEATURES',SCALAR_DISABLED)
with tempfile.TemporaryDirectory() as temporary:
    fresh=Path(temporary)/'region.json'
    subprocess.run([sys.executable,str(Path(__file__).with_name('test_legacy_picture_region_oracle.py').resolve()),'--legacy-root',str(root),'--output',str(fresh),'--font-mode',args.font_mode],check=True)
    source_cases=json.loads(fresh.read_text(encoding='utf-8'))
sys.path.insert(0,str(root))
import numpy as np
from PIL import Image
from core.utils import file_system
file_system._picture_worker_resource_root=str(root)
from core.engines.picture import recognition,layout as old
def bitmap(im):
 a=np.array(im.convert('RGBA'),np.uint8);mode={'P':'P','RGB':'Rgb','RGBA':'Rgba','L':'L'}[im.mode]
 pal=[] if mode!='P' else np.array(im.getpalette(),np.uint8).reshape(-1,3).tolist()
 idx=None if mode!='P' else dict(width=im.width,height=im.height,data=np.asarray(im,np.uint8).ravel().tolist())
 t=im.info.get('transparency'); trans='None' if t is None else {'Index':t}if isinstance(t,int)else {'Bytes':list(t)}if isinstance(t,bytes)else 'None'
 return dict(mode=mode,rgba=dict(width=im.width,height=im.height,data=a.reshape(-1,4).tolist()),indices=idx,palette=pal,transparency=trans)
def pimg(matrix,palette):
 a=np.array(matrix,np.uint8);im=Image.fromarray(a,'P');im.putpalette(np.array(palette,np.uint8).tobytes());return im
packed={'ink','ink_palette','background','source_shadow','source_shadow_colors','source_background'}
def fresh_row(c):
 row=copy.deepcopy(c['expected']);
 if row is None:return None
 for k in packed.intersection(row):row[k]=zlib.compress(bytes.fromhex(row[k])).hex()
 row.update(file=c['name']+'.png',scale=1);return row

cases=[];natural=[]
for c in source_cases:
 row=fresh_row(c)
 if row is None:continue
 raw=c['pixels'];im=pimg(np.array(raw['data'],np.uint8).reshape(raw['height'],raw['width']),c['palette'])
 natural.append((c['name'],row,im))

def case(name,im,rows,override=None):
 actual=copy.deepcopy(rows);old._verify_file_spaces(actual,lambda:im,image_scale=override)
 types=[old._single_picture_type(im,r,r['scale'])for r in actual]
 assets={str(i):r for i,r in enumerate(actual)};old._infer_center_layouts(assets)
 cases.append(dict(name=name,image=bitmap(im),rows=rows,override=override,expected=list(assets.values()),types=types))
for name,row,im in natural:case(name,im,[row]);
for name,row,im in natural[:3]:
 r=copy.deepcopy(row);r['scale']=2;scaled=im.resize((im.width*2,im.height*2),Image.Resampling.NEAREST);case('scale2_'+name,scaled,[r]);
for name,row,im in natural:
 if name=='synthetic_source_7':
  for flag in ['left','right','center','preserve_left_margin','preserve_right_margin','slot_width']:
   a=np.asarray(im).copy();x,y,w,h=(row[k]for k in ('x','y','width','height'));pal=np.array(im.getpalette(),np.uint8).reshape(-1,3)
   # Interior obstacle + exact equal RGB/different native index bevel.
   pal=np.vstack([pal,pal[0]]);a[y,x+w+1]=len(pal)-1;a[y+2,x+w+4]=3;a[y-1,x+w+1]=4;a[y+h+1,x-1]=4
   rr=copy.deepcopy(row)
   if flag in ('left','right','center'):rr['placement']['align']=flag
   elif flag=='slot_width':rr[flag]=w+2
   else:rr[flag]=True
   case('native_alias_obstacles_'+flag,pimg(a,pal),[rr]);
# Two complete sibling rows sharing the same source: retain left/right slot.
name,row,base=next(x for x in natural if x[0]=='synthetic_source_3');r1=copy.deepcopy(row);r2=copy.deepcopy(row);dx=25
for k in ('x',):r2[k]+=dx
r2['limits'][0]+=dx;r2['limits'][2]+=dx;r2['placement']['bounds'][0]+=dx;r2['placement']['bounds'][2]+=dx
raw=np.asarray(base).copy();x,y,w,h=[row[k]for k in ('x','y','width','height')];raw[y:y+h,x+dx:x+dx+w]=raw[y:y+h,x:x+w]
case('sibling_slots',pimg(raw,np.array(base.getpalette(),np.uint8).reshape(-1,3)),[r1,r2])
# True-color entire global source and a native multi-frame source >256 colors;
# old recognition obtains its fresh source-local sorted RGBA palette.
_,_,base=next(x for x in natural if x[0]=='glyph_planes_0')
for mode in ['RGB','RGBA']:
 im=base.convert(mode);result=recognition.recognize(im,[],sheet=True,review=[])
 if result:
  _,scale,rows=result
  for r in rows:r.update(file='truecolor.png',scale=scale)
  case('truecolor_global_'+mode,im,copy.deepcopy(rows))
  tile=np.array(im);h,w=tile.shape[:2];channels=tile.shape[2];combined=np.concatenate([tile,tile.copy()],axis=1)
  for y in range(h):
   for x in range(w):
    i=y*w+x;combined[y,w+x]=[i%256,(i//256)%256,123] + ([128+(i%127)]if channels==4 else [])
  whole=Image.fromarray(combined,mode)
  for r in rows:r.update(grid=[2,1],frame=1)
  case('truecolor_frame_local_'+mode,whole,copy.deepcopy(rows))
# Old center-padding metadata independent of manually drawn source glyphs.
centers=[]
for i,(text,ad,indents)in enumerate([('　文\n文章文',[[8,8],[8,8,8]],None),(' 文\n文章文',[[8,8],[8,8,8]],None),('文\n文章文',[[8],[8,8,8]],None),('　文\n文章文',[[8,8],[8,8,8]],[0,2]),('　文\n文文',[[8,8],[8,8]],None),('\\C[#123456]　文\n文章文',[[8,8],[8,8,8]],None)]):
 row=dict(x=8,y=8,text=text,advances=ad,placement={'align':'left','bounds':[8,8,32,40]});
 if indents is not None:row['placement']['row_indents']=indents
 exp=copy.deepcopy(row);old._infer_center_layouts({'x':exp});centers.append(dict(row=row,expected=exp))
# Source-only family group: exact same native RGB caps with a padded member;
# another family has its own independent RGB caps.
with tempfile.TemporaryDirectory()as temp:
 root=Path(temp);assets={};images={}
 for i,(w,cap)in enumerate([(24,0),(16,0),(24,3)]):
  name=f'banner{i}.png';a=np.zeros((32,40),np.uint8);a[:,:8]=cap;im=pimg(a,[[24,36,48],[255,255,255],[0,0,0],[16,17,18]]);im.save(root/name);images[name]=bitmap(im)
  row=dict(file=name,x=8,y=8,width=w,height=16,text='文字',advances=[[w//2,w-w//2]],scale=1,shadow=None,limits=[8,8,8+w,24],placement={'align':'left','bounds':[8,8,8+w,24]},ink=zlib.compress(bytes(2*w)).hex(),background=zlib.compress(bytes(16*w)).hex());assets[str(i)]=row
 old_input=copy.deepcopy(assets);old.classify_pictures(assets,root);types=old.classify_picture_types(assets,root,{});old._verify_text_spaces(assets,root,{});old._infer_center_layouts(assets)
 families=dict(images=images,rows=[r for r in old_input.values()],expected=[r for r in assets.values()],types=types)
args.output.parent.mkdir(parents=True,exist_ok=True)
args.output.write_text(json.dumps(dict(cases=cases,centers=centers,families=families),ensure_ascii=False,separators=(',',':')),encoding='utf-8')
print('layout',len(cases),'centers',len(centers),'family',types,'truecolors',[c['name']for c in cases if 'truecolor' in c['name']])
