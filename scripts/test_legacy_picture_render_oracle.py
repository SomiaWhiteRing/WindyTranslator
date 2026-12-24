"""Original complete f788 painter oracle, fresh synthetic sources only.
The JSON includes original actual source cells and all original execution
phases. Target tuples are explicitly fabricated controls, never Kai claims.
"""
import argparse,copy,base64,json,hashlib,os,sys,tempfile,subprocess,zlib
from pathlib import Path
from types import SimpleNamespace as N
from test_legacy_picture_oracle import check_old_root,SCALAR_DISABLED
p=argparse.ArgumentParser();p.add_argument('--legacy-root',type=Path,required=True);p.add_argument('--output',type=Path,required=True);p.add_argument('--font-mode',choices=('misaki','all'),default='misaki');args=p.parse_args();root=args.legacy_root.resolve();check_old_root(root)
if os.name!='nt':os.environ.setdefault('NPY_DISABLE_CPU_FEATURES',SCALAR_DISABLED)
sys.path.insert(0,str(root))
import numpy as np
from PIL import Image
from importlib.metadata import version
from core.utils import file_system
file_system._picture_worker_resource_root=str(root)
from core.engines import rm_small_text as font
import ahocorasick
if np.__version__!="1.26.4" or version("pyahocorasick")!="2.3.1" or font.Automaton is not ahocorasick.Automaton:raise SystemExit("original NumPy/Aho mismatch")
if os.name!="nt" and any(np.core._multiarray_umath.__cpu_features__.get(k)for k in ("AVX512_SKX","AVX2")):raise SystemExit("scalar NumPy sort not active")
from core.engines.picture import layout,recognition,render,background,joining,bitmap
from core.engines.picture_blocks import PictureLayoutError

# Synthetic target painter fixtures, not Kai measurements. Keep complete old
# tuple (advance,bearingX,bearingY,width,height,bit string), incl blank.
target={}; chars='中文新字短空长测试左高右低段落确认甲乙丙丁天地玄黄。・\\ '
for size in (8,10,12):
 for i,c in enumerate(chars):
  if c==' ':g=(size//2,0,0,0,0,'')
  else:
   w=5 if size>8 else 4;h=5+(i%2);dx=-1 if c=='左'else 1;dy=-2 if c=='高'else 1
   bits=''.join('1' if (y+x+i)%3==0 or y==h-1 else '0'for y in range(h)for x in range(w));g=(w+1,dx,dy,w,h,bits)
  target[c if size==12 else (size,c)]=g

def norm(v):
 if isinstance(v,np.ndarray):return arr(v)
 if isinstance(v,np.generic):return v.item()
 if isinstance(v,dict):return {str(k):norm(x)for k,x in v.items()}
 if isinstance(v,(list,tuple)):return [norm(x)for x in v]
 if isinstance(v,set):return sorted(v)
 if isinstance(v,bytes):return dict(bytes=v.hex())
 return v

def arr(a):
 a=np.asarray(a)
 if a.dtype==np.bool_ or a.dtype==np.uint8: return dict(shape=list(a.shape),kind='u8',data=base64.b64encode(a.astype(np.uint8).tobytes()).decode())
 return dict(shape=list(a.shape),kind='values',data=a.ravel().tolist())

def glyph_map(table):return [[list(k)if isinstance(k,tuple)else k,list(v)]for k,v in table.items()]
def image_receipt(im):return dict(mode=im.mode,width=im.width,height=im.height,raw=arr(np.asarray(im)),rgba=arr(np.asarray(im.convert('RGBA'))),palette=im.getpalette()if im.mode=='P' else None,transparency=norm(im.info.get('transparency')),expanded=norm(im.info.get('expanded_bounds',{})))
def error_receipt(e):return dict(type=type(e).__name__,message=str(e),**{k:norm(getattr(e,k))for k in ('reason','geometry','filename','line','column','picture_id')if hasattr(e,k)})

def matrix_diff(before,after):
 if before.shape!=after.shape:return dict(resized=arr(after))
 yy,xx=np.nonzero(before!=after);return [[int(y),int(x),int(before[y,x]),int(after[y,x])]for y,x in zip(yy,xx)]

trace=[];attempt_stack=[];attempt_counter=0;painter_counter=0;paintstack=[]
P=render._RegionPainter;stage_names=('_prepare_text','_select_colors','_measure','_restore_background','_place','_wrap','_fit_lines','_expanded_bounds','_align','_fit_strokes');originals={n:getattr(P,n)for n in ('_begin_paint','_paint_glyph','mark_strokes','draw_shadow','_draw_margin_shadow','_finish_paint','_color_index',*stage_names)};old_render=render._render_asset
fields=('x','y','w','h','pitch','clip_top','baseline_shift','rows','widths','target_lines','original_lines','same_letters','automatic_style','visible_width','right_aligned','centered','source_baselines','source_width','source_line_count','line_count','rim','outline','shadow_space','shadow_mask','placement','override','auto_space','allowed_pixels','observed_ids','retained_ramps','retained_colors')
def snap(obj,names): return {n:norm(getattr(obj,n,None)) for n in names}

def dispatch(*a,**kw):
 global attempt_counter
 attempt_counter+=1;aid=attempt_counter;attempt_stack.append(aid);trace.append(dict(event='attempt',attempt=aid,depth=len(attempt_stack)-1,reuse_measured=kw.get('_reuse_measured_palette',False),fit=kw.get('fit_width'),redraw=kw.get('redraw_source')))
 try:
  result=old_render(*a,**kw);trace.append(dict(event='attempt_end',attempt=aid,ok=True));return result
 except Exception as e:
  trace.append(dict(event='attempt_end',attempt=aid,ok=False,error=error_receipt(e)));raise
 finally:attempt_stack.pop()
render._render_asset=dispatch

def ensure_id(self):
 global painter_counter
 if not hasattr(self,'_oracle_id'):painter_counter+=1;self._oracle_id=painter_counter
 return self._oracle_id

def stage_wrapper(name):
 def wrapper(self,*a,**kw):
  ensure_id(self);event=dict(event='stage',stage=name,attempt=attempt_stack[-1],painter=self._oracle_id,picture_id=self.region.get('picture_id'))
  if name=='_measure':
   surf=self.surface;trace.append(dict(event='measure_entry',attempt=attempt_stack[-1],painter=self._oracle_id,picture_id=self.region.get('picture_id'),region=norm(self.region),region_ordinal=next(i for i,(r,v)in enumerate(surf.regions)if r is self.region),surface_regions=norm(surf.regions),state=snap(self,fields),glyphs=glyph_map(self.glyphs),sprites={k:arr(v)for k,v in self.sprites.items()},source=arr(surf.original_cells),physical=arr(surf.pixels),canvas=arr(surf.canvas),painted=norm(surf.painted),scale=surf.scale,can_fit=surf.can_fit,overrides=norm(surf.placements),original_mode=surf.original.mode,original_size=list(surf.original.size),transparent=norm(surf.transparent),colors=norm(surf.colors),reserved=norm(surf.reserved),available=norm(surf.available)))
  try:
   result=originals[name](self,*a,**kw);event['result']=norm(result);return result
  except Exception as e:event['error']=error_receipt(e);raise
  finally:event['state']=snap(self,fields);trace.append(event)
 return wrapper
for name in stage_names:setattr(P,name,stage_wrapper(name))

def begin(self,*a,**kw):
 result=originals['_begin_paint'](self,*a,**kw);ensure_id(self)
 surf=self.surface
 trace.append(dict(event='begin',attempt=attempt_stack[-1],painter=self._oracle_id,picture_id=self.region.get('picture_id'),region=norm(self.region),state=snap(self,fields),source=arr(surf.original_cells),canvas=arr(surf.canvas),rect=arr(self.rect),painted=norm(surf.painted),prior=norm(self.prior),touched=norm(self.touched),colors=norm(surf.colors),reserved=norm(surf.reserved),used=norm(surf.used),available=norm(surf.available),glyphs=glyph_map(self.glyphs),sprites={k:arr(v)for k,v in self.sprites.items()}))
 return result

def glyph(self,li,letter,tile,pos,baseline,source_pos):
 info=dict(event='glyph',attempt=attempt_stack[-1],painter=self._oracle_id,li=li,letter=letter,pos=pos,baseline=baseline,source_pos=source_pos,target=self.target_lines[li][letter],tile=arr(np.asarray(tile,np.uint8)),calls=[])
 before=self.rect.copy();paintstack.append(info)
 try:result=originals['_paint_glyph'](self,li,letter,tile,pos,baseline,source_pos);return result
 except Exception as e:info['error']=error_receipt(e);raise
 finally:
  paintstack.pop();info.update(diff=matrix_diff(before,self.rect),touched=norm(self.touched),color_count=len(self.surface.colors));trace.append(info)

def mark(self,py,px,line,column,char):
 event=dict(kind='strokes',yx=[[int(y),int(x)]for y,x in zip(py,px)],line=line,column=column,char=char)
 if paintstack:paintstack[-1]['calls'].append(event)
 return originals['mark_strokes'](self,py,px,line,column,char)

def shade(self,py,px,color):
 before=self.rect.copy();result=originals['draw_shadow'](self,py,px,color);event=dict(kind='shadow',yx=[[int(y),int(x)]for y,x in zip(py,px)],color=norm(color),diff=matrix_diff(before,self.rect))
 if paintstack:paintstack[-1]['calls'].append(event)
 else:trace.append(dict(event='shadow',attempt=attempt_stack[-1],painter=self._oracle_id,call=event))
 return result

def margin(self,py,px,color):
 before=self.surface.canvas.copy();result=originals['_draw_margin_shadow'](self,py,px,color);event=dict(kind='margin_shadow',yx=[[int(y),int(x)]for y,x in zip(py,px)],color=norm(color),diff=matrix_diff(before,self.surface.canvas))
 if paintstack:paintstack[-1]['calls'].append(event)
 else:trace.append(dict(event='margin_shadow',attempt=attempt_stack[-1],painter=self._oracle_id,call=event))
 return result

def color(self,arg,rgb):
 idx=originals['_color_index'](self,arg,rgb)
 if paintstack:paintstack[-1]['calls'].append(dict(kind='color',style=arg,rgb=list(map(int,rgb)),index=int(idx)))
 return idx

def finish(self,*a,**kw):
 before=self.surface.canvas.copy();event=dict(event='finish',attempt=attempt_stack[-1],painter=self._oracle_id)
 try:return originals['_finish_paint'](self,*a,**kw)
 except Exception as e:event['error']=error_receipt(e);raise
 finally:event.update(diff=matrix_diff(before,self.surface.canvas),after=arr(self.surface.canvas),touched=norm(self.touched),painted=norm(self.surface.painted),prior=norm(self.prior),colors=norm(self.surface.colors),first_contact=norm(self.first_contact));trace.append(event)
P._begin_paint=begin;P._paint_glyph=glyph;P.mark_strokes=mark;P.draw_shadow=shade;P._draw_margin_shadow=margin;P._color_index=color;P._finish_paint=finish

# Fixed licensed repository Misaki source text. On a real Windows profile,
# optional source face 2 natural 12px cases also use actual original font.
source_chars=set('文字確認通常攻撃項目選択新しい世界ひらがな')
profiles={0:{},2:{}}
for face,c,m in font._glyphs(source_chars):
 if face in profiles:profiles[face].setdefault(c,m)
if args.font_mode=='misaki':
 old_glyphs=font._glyphs;font._glyphs=lambda wanted=None:(g for g in old_glyphs(wanted)if g[0]==0);font.font_index.cache_clear()

def draw(a,txt,x,y,pen=1,shade_index=2,face=0):
 dots=[]
 for c in txt:
  m=profiles[face][c];yy,xx=np.nonzero(m);dots.extend((int(y+v),int(x+u))for v,u in zip(yy,xx));x+=m.shape[1]
 if shade_index is not None:
  for yy,xx in dots:
   if 0<=yy+1<a.shape[0]and 0<=xx+1<a.shape[1]:a[yy+1,xx+1]=shade_index
 for i,(yy,xx) in enumerate(dots):
  if 0<=yy<a.shape[0]and 0<=xx<a.shape[1]:a[yy,xx]=pen[i%len(pen)]if isinstance(pen,list)else pen
 return dots

def pimg(a,palette,trans=None):
 im=Image.fromarray(np.asarray(a,np.uint8),'P');im.putpalette(np.asarray(palette,np.uint8).tobytes());
 if trans is not None:im.info['transparency']=trans
 return im
palette=[[13,20,90],[240,240,240],[8,8,8],[98,21,33],[215,180,30],[160,160,160],[80,21,40],[80,180,200],[40,180,80],[173,39,85]]+[[i,i//2,3*i%256]for i in range(246)]

def fresh(im,name,tables=(),sheet=False):
 result=recognition.recognize(im,tables,sheet=sheet,review=[])
 if not result:return []
 _,scale,rows=result
 for i,r in enumerate(rows):r.update(file=name+'.png',scale=scale,picture_id=f'{name}_{i}');r.setdefault('kind','fixed')
 layout._verify_file_spaces(rows,lambda:im);layout._infer_center_layouts({r['picture_id']:r for r in rows});return rows

cases=[];missing=[];eligibility=[]

def case(name,im,regions,changes,atlases=(),fit=False,redraw=False,placements=None,source_scope='natural fresh old recognize'):
 global trace,attempt_counter,painter_counter,attempt_stack,paintstack
 if not regions:missing.append(name);return
 rows=copy.deepcopy(regions);mapping=[(r,changes.get(i,r['text']))for i,r in enumerate(rows)];trace=[];attempt_counter=0;painter_counter=0;attempt_stack=[];paintstack=[]
 before=image_receipt(im);result=None;error=None
 try:result=image_receipt(render.render_asset(im,mapping,atlases,target,fit_width=fit,redraw_source=redraw,placements=placements,_as_image=True))
 except (PictureLayoutError,ValueError) as e:error=error_receipt(e)
 assert image_receipt(im)==before, 'old source mutated'
 cases.append(dict(name=name,scope=source_scope,source=before,regions=rows,target_text=[v for r,v in mapping],atlases=[arr(a)for a in atlases],fit_width=fit,redraw_source=redraw,placements=placements or {},expected=result,error=error,trace=trace))
 print(name,'ok'if result else error['type'],len(trace),flush=True)

# Original natural single field with a normal shadow and mixed native colours.
a=np.zeros((42,96),np.uint8);draw(a,'文字確認',8,10,1,2);im=pimg(a,palette);rows=fresh(im,'basic')
case('same_text',im,rows,{})
case('short_translation',im,rows,{0:'中文'})
case('explicit_recolor_same_letters',im,rows,{0:'\\C[#EE9911]'+bitmap.COLOR.sub('',rows[0]['text'])}if rows else {})
case('same_letters_redraw',im,rows,{},redraw=True)
case('missing_target',im,rows,{0:'⊿'})
case('overlong_target',im,rows,{0:'新'*100})
case('negative_bearing',im,rows,{0:'左字'})
case('scaled_native',im.resize((im.width*2,im.height*2),Image.Resampling.NEAREST),fresh(im.resize((im.width*2,im.height*2),Image.Resampling.NEAREST),'scaled'),{0:'中文'})
for mode in ('RGB','RGBA'):
 new=im.convert(mode);rr=fresh(new,'true'+mode);case('truecolor_'+mode,new,rr,{0:'中文'})
# Actual native index alias with exact same color, and tRNS transparent zero.
pa=copy.deepcopy(palette);pa[5]=pa[1];ad=np.zeros((42,96),np.uint8);draw(ad,'文字確認',8,10,[1,5],2);alias=pimg(ad,pa);r=fresh(alias,'aliases');case('native_alias_same_text',alias,r,{});case('native_alias_translate',alias,r,{0:'中文'});case('native_alias_redraw',alias,r,{},redraw=True)
transparent=pimg(ad,pa,bytes([0]+[255]*255));r=fresh(transparent,'transparency');case('native_trns_unchanged',transparent,r,{},redraw=True);case('native_trns_translate',transparent,r,{0:'中文'})
partial=pimg(ad,pa,bytes([0]+[255]*4+[128]+[255]*250));r=fresh(partial,'partialalpha');review=[];check=recognition.recognize(partial,[],review=review);eligibility.append(dict(name='native_partial_alpha_alias',source=image_receipt(partial),original_reader_accepted=bool(check),review=review));
if r:case('native_partial_alpha_alias_redraw',partial,r,{},redraw=True);case('native_partial_alpha_alias_translate',partial,r,{0:'中文'})
# Actual simultaneous sibling source fields and manual collision path.
b=np.zeros((48,160),np.uint8);draw(b,'文字確認',6,3,1,2);draw(b,'通常攻撃',88,3,1,2);draw(b,'項目選択',32,24,4,2);multi=pimg(b,palette);rr=fresh(multi,'multi')
case('siblings_two_changed',multi,rr,{0:'中文',1:'短字'});
if len(rr)>1:
 override={rr[0]['picture_id']:{'align':'left','bounds':rr[1]['placement']['bounds']}}
 case('manual_sibling_overlap',multi,rr,{0:'中文'},placements=override)
# Source palette genuinely full and old atlas approximates every observed
# original glyph pixel. Explicit retained style must take capacity retry.
fullpal=[[i,3*i%256,5*i%256]for i in range(256)];fullpal[0]=[12,22,32];fullpal[1]=[230,230,230];fullpal[2]=[3,3,3];fullpal[3]=[233,220,210]
full=np.zeros((64,112),np.uint8);draw(full,'文字確認',8,7,3,2);full[50:53,:]=np.arange(336,dtype=np.uint16).astype(np.uint8).reshape(3,112)
tables=bitmap._SystemTables();t=np.full((20,16,16,3),[80,80,80],np.uint8);t[3]=[232,219,209];tables.append(t)
fi=pimg(full,fullpal);fr=fresh(fi,'full',tables)
case('palette_capacity_retry_actual_style',fi,fr,{0:'\\C[3]中文'},tables)
case('palette_capacity_failure_unknown_style',fi,fr,{0:'\\C[#123456]中文'},tables)
# Opaque index zero actual pen (not transparent), all native slots consumed.
zeropal=copy.deepcopy(fullpal);zeropal[0]=[248,248,248];zeropal[1]=[12,22,32];zero=np.ones((64,112),np.uint8);draw(zero,'文字確認',8,7,0,None);zero[50:53,:]=np.arange(336,dtype=np.uint16).astype(np.uint8).reshape(3,112);zi=pimg(zero,zeropal);zr=fresh(zi,'zero')
case('opaque_index_zero_redraw',zi,zr,{},redraw=True);case('opaque_index_zero_translation',zi,zr,{0:'中文'})
# Natural local non-P frame: full source palette >256, recognized left frame
# before combining. This is original frame region coordinate transform x=0.
frame=im.convert('RGBA');fr=fresh(frame,'local',sheet=True);tile=np.asarray(frame);joined=np.concatenate([tile,tile.copy()],axis=1);h,w=tile.shape[:2]
for y in range(h):
 for x in range(w):
  n=y*w+x;joined[y,w+x]=[n%256,n//256,123,128+n%127]
for row in fr:row.update(grid=[2,1],frame=1)
case('local_truecolor_frame',Image.fromarray(joined,'RGBA'),fr,{0:'中文'})
# Independent source geometry layer cases from actual old _region, generated
# by sibling oracle fresh in this run (never read old stored layout).
with tempfile.TemporaryDirectory()as temp:
 fresh_path=Path(temp)/'regions.json';script=Path(__file__).with_name('test_legacy_picture_region_oracle.py').resolve();subprocess.run([sys.executable,str(script),'--legacy-root',str(root),'--output',str(fresh_path),'--font-mode',args.font_mode],check=True,stdout=subprocess.DEVNULL)
 src=json.loads(fresh_path.read_text(encoding='utf-8'))
for control,text in [(0,'中文'),(1,'中文'),(2,'中文'),(3,'中文'),(4,'中⟦1⟧'),(7,'中文'),(8,'中文'),(9,'中文'),(11,'中文\n短字'),(17,'中文')]:
 c=next(c for c in src if c['name']==f'synthetic_source_{control}');r=copy.deepcopy(c['expected']);r.update(file=f'controlled{control}.png',scale=1,picture_id=f'controlled_{control}')
 for key in ('ink','ink_palette','background','source_shadow','source_shadow_colors','source_background'):
  if key in r:r[key]=zlib.compress(bytes.fromhex(r[key])).hex()
 px=c['pixels'];pic=pimg(np.array(px['data'],np.uint8).reshape(px['height'],px['width']),c['palette']);layout._verify_file_spaces([r],lambda:pic)
 case(f'controlled_region_{control}',pic,[r],{0:text},source_scope='controlled fresh old _region with independent physical masks')
 if control==4:case('invalid_inline_art_token',pic,[r],{0:'中文'},source_scope='controlled fresh old _region with independent physical masks')
 if control==11:case('controlled_paragraph_reflow',pic,[r],{0:'中文新字'*4+'\n字'},source_scope='controlled fresh old _region, uneven target lines')
# Physically measured complete 12px banner proof; old _banner/_region
# produce the fresh region, then original full-family endcap logic.
bg=np.zeros((32,40),np.uint8);line_letters=[];mask=np.zeros((12,24),bool)
for i,ch in enumerate('文字'):
 cols=[1,18,36,88,124,36,18,1,4,8,16,32];v=font.Variant(2,ch,0,12);shape=font.Shape(12,np.asarray(cols,'<u2').tobytes(),(v,),sum(c.bit_count()for c in cols),True);hit=font.Hit(8+12*i,20+12*i,shape);line_letters.append(joining.Letter(hit,v));mask[:,12*i:12*(i+1)]=shape.mask()!=0
line=joining.Line(10,12,tuple(line_letters));shadow=bitmap._cast_shadow(mask);tile=bg[10:22,8:32];paper=tile.copy();tile[shadow]=2;tile[mask]=1;plate=background.Plate(paper,2,shadow,0)
r=recognition._banner((line,(8,10,32,22),mask,plate),bg,np.asarray(palette,np.uint8),[]);banner=pimg(bg,palette)
if r:
 r.update(file='banner.png',scale=1,picture_id='banner_0');
 with tempfile.TemporaryDirectory()as temp:
  banner.save(Path(temp)/'banner.png');layout.classify_pictures({'banner':r},Path(temp))
 case('banner_shrink',banner,[r],{0:'中'},fit=True,source_scope='controlled fresh old _banner full physical proof')
 case('banner_expand',banner,[r],{0:'中文新短长'},fit=True,source_scope='controlled fresh old _banner full physical proof')
 case('banner_too_wide',banner,[r],{0:'中'*100},fit=True,source_scope='controlled fresh old _banner full physical proof')
else:missing.append('controlled_banner')
# Try full natural vertical grouping first; the independent direct old
# _vertical_runs proof is separately labeled if no natural small-face group.
vert=np.zeros((48,32),np.uint8)
for i,ch in enumerate('文字確認'):draw(vert,ch,8,4+i*8,1,2)
vi=pimg(vert,palette);vr=fresh(vi,'vertical')
if any(r.get('vertical')for r in vr):case('natural_vertical',vi,vr,{0:'中文'})
else:missing.append('natural_vertical small-face input not accepted as vertical')
vert=np.zeros((48,32),np.uint8);proofs=[]
for i,ch in enumerate('文字語'):
 x,y,w,h=8,4+12*i,12,12;cols=[1,18,36,88,124,36,18,1,4,8,16,32];v=font.Variant(2,ch,0,12);shape=font.Shape(12,np.asarray(cols,'<u2').tobytes(),(v,),sum(c.bit_count()for c in cols),True);hit=font.Hit(x,x+w,shape);line=joining.Line(y,h,(joining.Letter(hit,v),));mask=shape.mask()!=0;shade=bitmap._cast_shadow(mask);tile=vert[y:y+h,x:x+w];paper=tile.copy();tile[shade]=2;tile[mask]=1;proofs.append((line,(x,y,x+w,y+h),mask,background.Plate(paper,2,shade,0)))
vertical=recognition._vertical_runs(proofs,vert)
if vertical:
 col=vertical[proofs[0][1]];r=recognition._region(col,vert,np.asarray(palette,np.uint8),[],pitch=col[1][1][1]-col[0][1][1]);r.update(vertical=True,preserve_right_margin=True,file='vertical.png',scale=1,picture_id='vertical_0');vi=pimg(vert,palette);layout._verify_file_spaces([r],lambda:vi)
 case('controlled_vertical_run',vi,[r],{0:'中文新'},source_scope='controlled independent complete source cells, actual old _vertical_runs->_region')
else:missing.append('controlled_vertical_run')
# Optional actual Windows sourced glyph profiles: natural 12px source and
# old original renderer; target tuple remains synthetic in this script.
if args.font_mode=='all' and profiles[2]:
 a=np.zeros((46,120),np.uint8);draw(a,'文字確認',8,8,1,2,face=2);pic=pimg(a,palette);rr=fresh(pic,'natural12');case('actual_source12_translation',pic,rr,{0:'中文新'})
else:missing.append('actual_source12_translation Windows font unavailable')
args.output.parent.mkdir(parents=True,exist_ok=True);args.output.write_text(json.dumps(dict(revision='f788f226632c3a51559a296a7ea30961b134e8eb',font_mode=args.font_mode,target_glyphs=glyph_map(target),cases=cases,eligibility=eligibility,missing=missing),ensure_ascii=False,separators=(',',':'),default=norm),encoding='utf-8')
print('cases',len(cases),'success',sum(c['expected']is not None for c in cases),'reject',sum(c['error']is not None for c in cases),'missing',missing,flush=True)
