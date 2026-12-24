"""Original f788 pure render helper oracle. All bitmaps are constructed test
arrays using only the repository's original licensed Misaki glyph cells;
no old layout or user game resource is opened. Target metrics are explicit.
"""
from pathlib import Path
import argparse,hashlib,json,os,sys,tempfile,subprocess
import numpy as np
def jsonval(v):
 if isinstance(v,np.ndarray):return v.tolist()
 if isinstance(v,np.generic):return v.item()
 if isinstance(v,bytes):return v.hex()
 if isinstance(v,set):return sorted([key(x)for x in v],key=str)
 return v
def normalize(v):
 if isinstance(v,dict):return {k:normalize(x)for k,x in v.items()}
 if isinstance(v,(list,tuple)):return [normalize(x)for x in v]
 return jsonval(v)
def key(k):return list(k)if isinstance(k,tuple)else k
def table(g):return [[key(k),list(v)]for k,v in g.items()]
def attempt(f,*a,**kw):
 try:return {'ok':True,'output':normalize(f(*a,**kw))}
 except (ValueError,KeyError,IndexError)as e:return {'ok':False,'error_type':type(e).__name__,'error':str(e)}
def case(out,kind,name,inputs,expected):
 out.append({'kind':kind,'name':name,'inputs':normalize(inputs),'expected':expected})
def main():
 parser=argparse.ArgumentParser(description=__doc__)
 parser.add_argument('--old-root',type=Path,required=True,help='explicit old f788 source checkout')
 parser.add_argument('--repo',type=Path,required=True,help='Git repository containing exact original revision')
 parser.add_argument('--resource-root',type=Path,help='directory containing original modules/PictureFonts')
 parser.add_argument('--output',type=Path,required=True)
 args=parser.parse_args()
 sys.path.insert(0,str(args.old_root.resolve()))
 font_root=tempfile.TemporaryDirectory(prefix='f788-render-bitmap-only-')
 os.environ['WINDIR']=font_root.name
 from core.utils import file_system
 file_system._picture_worker_resource_root=str((args.resource_root or args.old_root).resolve())
 from core.engines.picture import render as old,bitmap
 from core.engines import rm_small_text
 rev='f788f226632c3a51559a296a7ea30961b134e8eb'
 for name,mod in [('core/engines/picture/render.py',old),('core/engines/picture/bitmap.py',bitmap),('core/engines/rm_small_text.py',rm_small_text)]:
  expected=subprocess.check_output(['git','-C',str(args.repo),'show',f'{rev}:{name}'])
  if Path(mod.__file__).read_bytes()!=expected:raise ValueError(f'old module not exact {rev}: {name}')
 wanted=set('ABCD XYZ確認選択終了項目説明日月長短（）、。[]［］□')-{' '}
 cells={}
 for face,ch,cell in rm_small_text._glyphs(wanted):
  if face==0:cells.setdefault(ch,cell)
 assert wanted<=cells.keys()
 glyphs={}
 for ch,cell in cells.items():
  yy,xx=np.where(cell);left=int(xx.min());right=int(xx.max())+1;top=int(yy.min());bottom=int(yy.max())+1
  body=cell[top:bottom,left:right]
  glyphs[(8,ch)]=(cell.shape[1],left,top-2,body.shape[1],body.shape[0],''.join('1'if a else '0'for a in body.ravel()))
 glyphs[(8,' ')]=(4,0,0,0,0,'')
 glyphs[(8,'X')]=(glyphs[(8,'X')][0],-1,-3,*glyphs[(8,'X')][3:])
 # A valid explicit default-size target fixture, not a Windows font claim.
 glyphs['A']=glyphs[(8,'A')]
 out=[]
 for rg in ({},{'font_size':8},{'font_size':12}):
  case(out,'glyph_key',str(rg),{'region':rg,'char':'A'},{'ok':True,'output':key(old.glyph_key(rg,'A'))})
 for ch in ['A','日','X',' ']:
  g=glyphs[(8,ch)]
  case(out,'glyph_bounds',ch,{'glyph':g},attempt(old._glyph_bounds,g))
  case(out,'bold_glyph',ch,{'glyph':g},attempt(old._bold_glyph,g))
 base={'file':'synthetic.bmp','x':4,'y':4,'width':24,'height':16,'font_size':8,'scale':1,'text':'日月','row_pitch':16,
       'placement':{'bounds':[4,4,28,20]},'limits':[4,4,28,20],'shadow':None,'advances':[[8,8]]}
 for name,r,t in [('plain',base,'確認'),('source-default',{**base,'source_default_style':'#A02030'},'確認\\C[2]選択\n終了'),
                  ('majority',dict(base,text='\\C[2]日\\C[3]月\\C[2]日',styles={'2':'sample','3':'sample'}),'確認'),
                  ('ordered-style-tie',dict(base,text='\\C[3]日\\C[2]月',styles={'2':'sample','3':'sample'}),'確認'),
                  ('invalid-color',base,'\\C[99]確認'),
                  ('art-once',dict(base,inline_art=[[6,5]]),'確認⟦1⟧終了'),
                  ('art-missing',dict(base,inline_art=[[6,5]]),'確認終了'),
                  ('art-duplicate',dict(base,inline_art=[[6,5]]),'⟦1⟧確認⟦1⟧終了'),
                  ('art-invalid-private',dict(base,inline_art=[[6,5]]),'確認\uE000⟦1⟧'),
                  ('art-invalid-token',dict(base,inline_art=[[6,5]]),'確認⟦1⟧⟦2⟧')]:
  case(out,'inline_styled_lines',name,{'region':r,'text':t},attempt(old._inline_styled_lines,r,t))
 art_region=dict(base,inline_art=[[6,5]],background=bitmap._pack_pixels(np.full((16,1),3,np.uint8)),text='日⟦1⟧月')
 canvas=np.full((24,36),3,np.uint8);canvas[6:10,11:14]=[[4,3,5],[5,6,5],[3,6,3],[4,3,4]]
 for name,r,a in [('one-native-icon',art_region,canvas),('out-of-source',dict(art_region,inline_art=[[33,7]]),canvas)]:
  try:g,s=old._source_inline_glyphs(r,a,glyphs);result={'ok':True,'output':{'glyphs':table(g),'sprites':[[k,v.tolist()]for k,v in s.items()]}}
  except ValueError as ex:result={'ok':False,'error_type':type(ex).__name__,'error':str(ex)}
  case(out,'source_inline_glyphs',name,{'region':r,'canvas':a,'normal':table(glyphs)},result)
 for name,inputs in [('style-only',[(base,'\\C[2]日月')]),('changed',[(base,'確認')]),
                     ('art-target',[(art_region,'確認⟦1⟧終了')]),('invalid-art',[(art_region,'確認終了')])]:
  try:result={'ok':True,'output':sorted([key(k)for k in old.render_characters(inputs)],key=str)}
  except ValueError as ex:result={'ok':False,'error_type':type(ex).__name__,'error':str(ex)}
  case(out,'render_characters',name,{'regions':inputs},result)
 # Source window strip with exact nonuniform repeat, preserved border/end columns.
 strip=np.tile(np.arange(22,dtype=np.uint8)%3,(8,1));strip[0,:]=1;strip[-1,:]=2
 r={'x':4,'y':1,'width':12,'height':6,'background':bitmap._pack_pixels(strip[1:7,4:16].copy())}
 for width in [6,12,19,24]:
  case(out,'resize_strip',f'periodic-{width}',{'canvas':strip,'region':r,'width':width},attempt(old._resize_strip,strip,r,width))
 # Original source masks, including left bearing and trailing explicit blank.
 rowmask=np.zeros((16,24),np.uint8);rowmask[2:9,2:8]=1;rowmask[3:8,10:14]=1
 align_r=dict(base,text='A日 ',advances=[[glyphs[(8,c)][0]for c in 'A日 ']],ink=bitmap._pack_mask(rowmask))
 for name,text,width,wrap,source,center,indent in [
  ('right-edge','確認 ',24,False,True,False,[0,0]),('center','X日 ',24,False,False,True,[1,0]),
  ('wrap','確認選択',18,True,False,False,[2,1,0]),('empty','',20,True,False,True,[0]),
  ('negative-near','X ',17,False,False,False,[1])]:
  rows=bitmap._styled_lines(text);getindent=lambda i:indent[min(i,len(indent)-1)]
  case(out,'aligned_rows',name,{'region':align_r,'lines':rows,'glyphs':table(glyphs),'width':width,'wrap':wrap,'source_edge':source,'center':center,'indents':indent},attempt(old._aligned_rows,align_r,rows,glyphs,width,wrap,getindent,source,center))
 for name,text,available in [('original-break','確認選択\n項目終了',[30,30]),('balance-new','確認選択項目終了',[24,24,24]),
                             ('japanese-punct','確認、選択\n（項目）',[24,32]),('ascii-word','ABCD\nXYZ',[15,24]),('insufficient','確認終了',[1,1])]:
  lines=bitmap._styled_lines(text);widths=[[glyphs[(8,c)][0]for c,_ in row]for row in lines]
  edges=[[[(b[0],b[2])if (b:=old._glyph_bounds(glyphs[(8,c)]))else (0,w) for (c,_),w in zip(row,ws)]for row,ws in zip(lines,widths)]][0]
  # Explicit per-char extents in these fixtures; original caller computes them
  # from the same glyph bounds. Glyph metrics are stable for each codepoint.
  ext=lambda ch,w:(b[0],b[2])if(b:=old._glyph_bounds(glyphs[(8,ch)]))else (0,w)
  case(out,'paragraph_lines',name,{'lines':lines,'widths':widths,'available':available,'edges':edges},attempt(old._paragraph_lines,lines,widths,available,ext))
 margin_r=dict(base,preserved_pixels=[[1,1],[100,100]],margin_obstacles=[[6,5,10],[13,2,7]])
 for name,r,allowed in [('create',margin_r,None),('existing',margin_r,np.ones((10,16),bool)),('none',base,None)]:
  case(out,'protect_margin',name,{'region':r,'x':4,'y':4,'width':16,'height':10,'allowed':allowed.copy()if allowed is not None else None},attempt(old._protect_margin,r,4,4,16,10,allowed))
 # Baseline shift is proved against actual surrounding palette indices.
 # Synthetic physical source body has clean neighboring paper, then
 # independent obstacles and transparent-alias cases.
 f=dict(base,x=4,y=4,width=16,height=8,advances=[[8]],limits=[4,3,20,13],placement={'bounds':[4,4,20,12]},shadow=2)
 bg=np.full((8,1),3,np.uint8);physical=np.full((20,28),3,np.uint8)
 lines=bitmap._styled_lines('日');widths=[[glyphs[(8,'日')][0]]];rows=[(0,0,1,0)]
 for name,src,painted,trans,margin,clip,rg in [
  ('clean',physical.copy(),None,None,2,0,f),
  ('forced-painted',physical.copy(),np.full((20,28),2,np.uint8),None,2,0,f),
  ('foreign-margin',physical.copy(),None,None,2,-2,dict(f,preserved_pixels=[[0,0]])),
  ('transparent-outer',physical.copy(),None,3,2,-2,f),
  ('zero-margin',physical.copy(),None,None,0,0,f)]:
  if name=='foreign-margin':src[12:14,4:20]=5
  pars={'region':rg,'rows':rows,'lines':lines,'widths':widths,'glyphs':table(glyphs),'pixels':src,'painted':painted,'bg':bg,'x':4,'y':4,'width':16,'height':8,'pitch':16,'clip':clip,'transparency':trans,'margin':margin}
  case(out,'fit_baseline',name,pars,attempt(old._fit_baseline_on_background,rg,rows,lines,widths,glyphs,src,painted,bg,4,4,16,8,16,clip,transparency=trans,margin=margin))
 # Original visible zero pen with and without separately observed cast. This
 # tests actual indexed zero and exact background outside the footprint.
 zero_r=dict(base,x=2,y=2,width=24,height=16,advances=[[8,8,8]],text='確認項',shadow=None)
 source=np.full((24,30),3,np.uint8);mask=np.zeros((16,24),bool)
 for i,ch in enumerate('確認項'):
  cell=cells[ch];mask[2:10,i*8:i*8+cell.shape[1]]=cell
 patch=source[2:18,2:26];patch[mask]=0
 zero_r.update(ink=bitmap._pack_mask(mask),ink_palette=bitmap._pack_pixels(np.zeros(int(mask.sum()),np.uint8)),background=bitmap._pack_pixels(np.full((16,1),3,np.uint8)))
 cast=bitmap._cast_shadow(mask);cast_source=source.copy();cast_source[2:18,2:26][cast]=2
 for name,r,c,casted in [('visible-zero',zero_r,source.copy(),False),('true-cast',dict(zero_r,shadow=2,source_shadow=bitmap._pack_mask(cast)),cast_source.copy(),True),
                          ('unexpected-zero',zero_r,source.copy(),False),('cast-missing',dict(zero_r,shadow=2),cast_source.copy(),True),
                          ('zero-paper',dict(zero_r,background=bitmap._pack_pixels(np.zeros((16,1),np.uint8))),source.copy(),False)]:
  if name=='unexpected-zero':c[2,2]=0
  if name=='cast-missing':
   yy,xx=np.nonzero(cast);c[yy[0]+2,xx[0]+2]=3
  case(out,'source_uses_only_zero_ink',name,{'region':r,'cells':c,'cast':casted},attempt(old._source_uses_only_zero_ink,r,c,cast=casted))
 value={'revision':'f788f226632c3a51559a296a7ea30961b134e8eb','scope':'original pure functions, explicitly constructed bitmap arrays with real licensed Misaki cells; no historical layout or source asset','source_module_sha256':hashlib.sha256(Path(old.__file__).read_bytes()).hexdigest(),'cases':out}
 args.output.write_text(json.dumps(value,ensure_ascii=False,separators=(',',':'),default=jsonval))
 print('cases',len(out));print([(x['kind'],x['name'],x['expected']['ok'])for x in out]);font_root.cleanup()
if __name__=='__main__':main()
