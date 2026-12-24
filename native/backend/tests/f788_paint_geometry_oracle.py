"""Original f788 _RegionPainter geometry state oracle. Original functions
operate on explicit synthetic source arrays and the legal Misaki cells in the
pure render helper oracle. No saved layout, game assets, or painting outputs.
"""
from pathlib import Path
from types import SimpleNamespace
import argparse,json,hashlib,os,sys,tempfile,subprocess
import numpy as np
from PIL import Image
def norm(v):
 if isinstance(v,np.ndarray):return v.tolist()
 if isinstance(v,np.generic):return v.item()
 if isinstance(v,dict):return {k:norm(a)for k,a in v.items()}
 if isinstance(v,(tuple,list)):return [norm(a)for a in v]
 return v
def decode_table(array):return {(tuple(k)if isinstance(k,list)else k):tuple(v)for k,v in array}
def table(g):return [[list(k)if isinstance(k,tuple)else k,list(v)]for k,v in g.items()]
def main():
 parser=argparse.ArgumentParser(description=__doc__)
 parser.add_argument('--old-root',type=Path,required=True);parser.add_argument('--repo',type=Path,required=True);parser.add_argument('--helper-oracle',type=Path,required=True);parser.add_argument('--output',type=Path,required=True)
 args=parser.parse_args();sys.path.insert(0,str(args.old_root.resolve()))
 from core.engines.picture import render as old,bitmap
 from core.engines import picture_blocks
 rev='f788f226632c3a51559a296a7ea30961b134e8eb'
 for name,m in [('core/engines/picture/render.py',old),('core/engines/picture/bitmap.py',bitmap),('core/engines/picture_blocks.py',picture_blocks)]:
  assert Path(m.__file__).read_bytes()==subprocess.check_output(['git','-C',str(args.repo),'show',f'{rev}:{name}'])
 helper=json.loads(args.helper_oracle.read_bytes());all_glyphs=decode_table(next(c['inputs']['glyphs']for c in helper['cases']if c['kind']=='aligned_rows'))
 # Extend one actual original cell only by changing its explicit target
 # baseline metrics, to exercise the old measured stroke clipping solver.
 tall=dict(all_glyphs);g=tall[(8,'X')];tall[(8,'X')]=(g[0],g[1],-5,g[3],g[4],g[5])
 def region(source='日月',x=4,y=4,w=24,h=16,scale=1,**extra):
  rows=bitmap._styled_lines(source);adv=[[all_glyphs[(8,c)][0]for c,_ in line]for line in rows]
  r={'file':'synthetic.png','picture_id':'f0','x':x,'y':y,'width':w,'height':h,'scale':scale,'font_size':8,'kind':'fixed','text':source,
      'advances':adv,'background':bitmap._pack_pixels(np.full((len(rows)*16,1),3,np.uint8)),'shadow':None,'limits':[x,y,x+w,y+h],
      'placement':{'align':'left','bounds':[x,y,x+w,y+h]}}
  for key,val in extra.items():r[key]=val
  footprint=np.zeros((len(rows),16,w),bool)
  for i,line in enumerate(rows):
   pen=0
   for c,_ in line:
    advance,dx,dy,gw,gh,bits=all_glyphs[(8,c)]
    if gw:
     glyph=np.frombuffer(bits.encode('ascii'),np.uint8).reshape(gh,gw)==49
     for yy,xx in zip(*np.where(glyph)):
      yy+=max(dy,0);xx+=pen+dx
      if 0<=yy<16 and 0<=xx<w:footprint[i,yy,xx]=True
    pen+=advance
  r['ink']=bitmap._pack_mask(footprint);r['ink_palette']=bitmap._pack_pixels(np.ones(int(footprint.sum()),np.uint8))
  return r,footprint
 cases=[]
 def run(name,r_fp,target,*,size=(80,64),override=None,siblings=(),can_fit=False,painted=False,transparent=None,custom_glyphs=None):
  r,fp=r_fp;scale=r['scale'];logical=np.full((size[1]//scale,size[0]//scale),3,np.uint8)
  x,y,w,h=[r[k]for k in ('x','y','width','height')];pitch=r.get('row_pitch',16)
  for i,ink in enumerate(fp):
   offset=r.get('source_baselines',[j*pitch for j in range(len(fp))])[i]
   n=max(0,min(16,h-offset));logical[y+offset:y+offset+n,x:x+w][ink[:n]]=1
  # One original glyph owned by a successfully previously painted adjacent
  # run, to exercise restore logic without inventing a new owner.
  coverage=np.zeros(logical.shape,np.uint8)if painted else None
  if painted:
   logical[y,x]=7;coverage[y,x]=2
  physical=logical.repeat(scale,0).repeat(scale,1)
  original=Image.fromarray(physical);original.putpalette([j for i in range(256)for j in (i,i,i)])
  if isinstance(transparent,int):original.info['transparency']=transparent
  glyphs=all_glyphs if custom_glyphs is None else custom_glyphs
  regions=[(r,target)]+[(s,s['text'])for s in siblings]
  surface=SimpleNamespace(can_fit=can_fit,scale=scale,pixels=physical,original_cells=logical.copy(),canvas=logical.copy(),
                          original=original,regions=regions,placements={r['picture_id']:override}if override else {},
                          redraw_source=True,transparent=transparent,expanded={},painted=coverage,target_glyphs=glyphs)
  painter=old._RegionPainter(surface,r,target);assert painter._prepare_text()
  inputs={'region':r,'same_letters':painter.same_letters,'original_lines':painter.original_lines,'target_lines':painter.target_lines,
          'glyphs':table(painter.glyphs),'sprites':[[k,v.tolist()]for k,v in painter.sprites.items()],
          'physical':physical.tolist(),'original_size':size,'coverage':None if coverage is None else coverage.tolist(),
          'can_fit':can_fit,'override':override,'siblings':list(siblings),'transparency':transparent}
  steps=[]
  def snap(stage):
   names=['x','y','w','h','clip_top','pitch','source_baselines','line_count','source_line_count','source_width','widths','rows','placement','auto_space',
          'centered','visible_width','right_aligned','rim','outline','shadow_space','shadow_mask','allowed_pixels','baseline_shift']
   state={k:getattr(painter,k,None)for k in names}
   for k in ('centered','visible_width','right_aligned'):
    if state[k]is not None:state[k]=bool(state[k])
   return {'stage':stage,'state':norm(state),'target_lines':norm(painter.target_lines),'canvas':surface.canvas.tolist(),'expanded':norm(surface.expanded)}
  try:
   painter._measure();steps.append(snap('measure'))
   bg=None if surface.can_fit else painter._restore_background();steps.append(snap('restore'))
   painter._place();steps.append(snap('place'))
   desired,shadow_end=painter._wrap();steps.append(snap('wrap'));steps[-1]['desired']=desired;steps[-1]['shadow_end']=shadow_end
   if not painter.same_letters and not surface.can_fit and (len(painter.rows)>painter.line_count or(painter.line_count==1 and desired>painter.w)):
    old_size=(painter.w,painter.h)
    old_wrap=old._RegionPainter._wrap
    def observed_wrap(instance):
     result=old_wrap(instance)
     step=snap('nested_wrap');step['desired'],step['shadow_end']=result;steps.append(step)
     return result
    old._RegionPainter._wrap=observed_wrap
    try:painter._fit_lines(bg,desired)
    finally:old._RegionPainter._wrap=old_wrap
    steps.append(snap('fit_lines'))
    if (painter.w,painter.h)!=old_size:painter._expanded_bounds();steps.append(snap('expanded'))
   painter._align(desired,shadow_end);steps.append(snap('align'))
   painter._fit_strokes(bg);steps.append(snap('fit_strokes'))
   expected={'ok':True,'final':snap('final')}
  except picture_blocks.PictureLayoutError as e:
   expected={'ok':False,'error':str(e),'reason':e.reason,'geometry':e.geometry,'line':e.line,'column':e.column,'final':snap('failure')}
  cases.append({'name':name,'inputs':norm(inputs),'expected':norm(expected),'steps':norm(steps)})
 run('same-letter-redraw',region(),'日月')
 run('left-fixed',region(),'確認')
 run('restore-respects-adjacent-ink',region(),'確認',painted=True)
 run('automatic-side-space',region(text_space=[2,3,40,21]),'確認選択')
 run('right-anchor-source-bearing',region(source=' 日月 ',placement={'align':'right','bounds':[4,4,28,20]}),'X日 ')
 run('centered-original',region(placement={'align':'center','bounds':[4,4,28,20]}),'X日')
 run('center-layout-source-padding',region(source=' 日月\n日月',w=32,h=32,center_layout={'align':'center','bounds':[4,4,36,36],'source_padding':[' ','']}),' 確認\n日月')
 run('manual-center-override',region(),'確認',override={'align':'center','bounds':[10,6,44,22]})
 run('invalid-manual-bounds',region(),'確認',override={'align':'center','bounds':[-1,4,22,20]})
 run('manual-precomputed-mask',region(_manual_pixels=np.pad(np.ones((14,22),bool),1,constant_values=False)),'確認',override={'align':'left','bounds':[4,4,28,20]})
 run('manual-precomputed-null',region(_manual_pixels=None),'確認',override={'align':'left','bounds':[4,4,28,20]})
 run('old-row-pitch-irregular-baseline',region(source='日月\n確認',w=24,h=22,row_pitch=13,source_baselines=[0,13],source_background=bitmap._pack_pixels(np.full((22,1),3,np.uint8))),'確認\n日月')
 run('preserved-margin-stroke-fit',region(h=8,source='日月',preserved_pixels=[[0,0]],margin_obstacles=[[3,4,6]],text_space=[4,2,28,14]),'X日',custom_glyphs=tall)
 run('irregular-strokes-borrow-rows',region(h=7,text_space=[4,2,28,14]),'X日',custom_glyphs=tall)
 run('two-native-scale',region(scale=2,h=8,preserved_pixels=[[0,0]],text_space=[4,2,28,14]),'X日',size=(96,64),custom_glyphs=tall)
 run('outline-rim',region(outline=8,shadow=2),'確認')
 run('paragraph-row-redistribution',region(source='日月\n日月',w=16,h=32),'確認選択\n項目終了',size=(80,96))
 run('indent-wrap',region(source='日月\n日月',w=24,h=32,placement={'align':'left','bounds':[4,4,28,36],'row_indents':[0,8]}),'確認選択\n項目終了',size=(80,96))
 peer,_=region(x=2,y=4,w=8,h=16,source='日')
 run('last-column-width-expansion',region(x=14,y=4,w=12,h=16,source='日',preserve_right_margin=True,shadow=2),'確認選択',siblings=[peer])
 run('too-many-explicit-lines',region(),'日月\n確認\n項目')
 run('banner-size-and-shadow',region(w=24,h=16,kind='banner',shadow=2),'確認選択',can_fit=True)
 run('banner-width-error',region(w=24,h=16,kind='banner'),'A'*100,can_fit=True,size=(320,64))
 out={'revision':rev,'source_module_sha256':hashlib.sha256(Path(old.__file__).read_bytes()).hexdigest(),'scope':'actual old _RegionPainter geometry pure stages, generated synthetic index rasters/license target cells, no historical layouts or user source','cases':cases}
 args.output.write_text(json.dumps(out,ensure_ascii=False,separators=(',',':')))
 for c in cases:
  state=c['expected']['final']['state'];print(c['name'],c['expected']['ok'],[step['stage']for step in c['steps']],state['w'],state['h'],state['line_count'])
if __name__=='__main__':main()
