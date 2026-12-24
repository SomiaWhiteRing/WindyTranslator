"""Original manual source-selection oracle on self-created indexed sources.
Only the original licensed bitmap cells and exact f788 functions are used;
no user game, old layout, or writer output is read.
"""
import argparse,json,os,sys,tempfile
from pathlib import Path
import numpy as np
from PIL import Image
sys.path.insert(0,str(Path(__file__).resolve().parents[3]/"scripts"))
from test_legacy_picture_source_oracle import original_source_identity

def norm(v):
 if isinstance(v,np.generic):return v.item()
 if isinstance(v,np.ndarray):return v.tolist()
 if isinstance(v,(list,tuple)):return [norm(x)for x in v]
 if isinstance(v,dict):return {k:norm(a)for k,a in v.items()}
 return v

def main():
 p=argparse.ArgumentParser(description=__doc__)
 p.add_argument('--legacy-root',type=Path,required=True)
 p.add_argument('--repo',type=Path,required=True)
 p.add_argument('--output',type=Path,required=True)
 a=p.parse_args();root=a.legacy_root.resolve();sys.path.insert(0,str(root))
 temp=tempfile.TemporaryDirectory(prefix='f788-Misaki-selection-');os.environ['WINDIR']=temp.name
 from core.utils import file_system
 file_system._picture_worker_resource_root=str(root)
 from core.engines.picture import selection,recognition,joining,bitmap
 from core.engines import rm_small_text
 rev='f788f226632c3a51559a296a7ea30961b134e8eb'
 identities={}
 for name,m in [('core/engines/picture/selection.py',selection),('core/engines/picture/recognition.py',recognition),('core/engines/picture/joining.py',joining),('core/engines/rm_small_text.py',rm_small_text)]:
  identities[name]=original_source_identity(root,a.repo,rev,name,m)
  print('original selection source identity:',name,identities[name])
 cells={c:bits for f,c,bits in rm_small_text._glyphs(set('確認項目選択終了文章次画面')) if f==0 and bits.shape==(8,8)}
 assert set('確認項目選択終了')<=cells.keys()
 palette=np.zeros((256,3),np.uint8);palette[0]=[40,80,100];palette[1]=[245,230,220];palette[2]=[12,16,20];palette[3]=[120,150,80]
 def paint(lines,w=88,h=40,mutate=None):
  ink=np.zeros((h,w),bool)
  for x,y,text in lines:
   for i,c in enumerate(text):ink[y:y+8,x+i*8:x+(i+1)*8]=cells[c]
  if mutate:
   mutate(ink)
  pixels=np.zeros((h,w),np.uint8);pixels[bitmap._cast_shadow(ink)]=2;pixels[ink]=1;return pixels
 def image(pixels):
  im=Image.fromarray(pixels);im.putpalette(palette.ravel().tolist());return im
 def attempt(f,*args,**kw):
  try:return {'ok':True,'output':norm(f(*args,**kw))}
  except ValueError as e:return {'ok':False,'error':str(e)}
 samples=[]
 def add(name,pixels,info,box,split=None,value=None,protected=()):
  im=image(pixels)
  expected=attempt(selection.prove_selection,im,info,box,[],split=split,value=value,protected=protected)
  samples.append({'kind':'selection','name':name,'pixels':pixels.tolist(),'palette':palette.tolist(),'info':info,'box':box,'split':split,'text':value,'protected':protected,'expected':expected})
  print(name, expected['ok'],[r['text']for r in expected.get('output',[])]if expected['ok']else expected['error'])
 old_region={'x':4,'y':8,'width':32,'height':16,'scale':2,'text':'\\C[2]確認⟦1⟧\\C[#C0FF10]項目\n終了\\\\'}
 for v in ['確認⟦1⟧項目\n終了\\','選択⟦1⟧項目\n終了\\','確認⟦2⟧項目\n終了\\','確認項目\n終了\\','    ','確認⟦1⟧項目\r終了\\','確認⟦1⟧項目\n終了Z']:
  samples.append({'kind':'correct','name':v,'region':old_region,'text':v,'expected':attempt(selection.correct,old_region,v)})
 plain=paint([(6,5,'確認項目')])
 add('whole',plain,{},[4,3,40,15])
 add('drag-one-cell-keeps-run',plain,{},[15,5,19,13])
 add('same-row-split',plain,{},[4,3,40,15],split=2)
 add('invalid-split',plain,{},[4,3,40,15],split=0)
 supplied=paint([(6,5,'確認項選')])
 add('wrong-supplied-reading',supplied,{},[4,3,40,15],value='選択終了')
 add('exact-supplied-reading',supplied,{},[4,3,40,15],value='確認項選')
 def delete_mid(ink):
  ys,xs=np.nonzero(ink[5:13,14:22]);ink[5+ys[len(ys)//3],14+xs[len(xs)//3]]=False
 damaged=paint([(6,5,'確認項選')],mutate=delete_mid)
 add('literal-damaged-cell',damaged,{},[4,3,40,15],value='確認項選')
 def extra_mid(ink):
  ys,xs=np.nonzero(~ink[5:13,14:22]);ink[5+ys[len(ys)//3],14+xs[len(xs)//3]]=True
 extra=paint([(6,5,'確認項選')],mutate=extra_mid)
 add('literal-extra-stroke',extra,{},[4,3,40,15],value='確認項選')
 two=paint([(6,5,'確認項目'),(6,21,'選択終了')],h=48)
 add('merge-two-rows',two,{},[4,3,40,31])
 add('split-two-rows',two,{},[4,3,40,31],split=1)
 add('bad-multi-row-split',two,{},[4,3,40,31],split=3)
 add('outside-image',plain,{},[-1,3,40,15])
 add('inventory-role',plain,{'issue':'runtime'},[4,3,40,15])
 add('sheet-absolute-frame',np.hstack([plain,plain]),{'grid':[2,1],'frames':[2]},[92,3,128,15])
 add('sheet-unavailable',np.hstack([plain,plain]),{'grid':[2,1],'frames':[1]},[92,3,128,15])
 add('sheet-cross-boundary',np.hstack([plain,plain]),{'grid':[2,1]},[80,3,100,15])
 add('sheet-number-bank',np.hstack([plain,plain]),{'grid':[2,1],'numbers':1},[4,3,40,15])
 add('exact-scale2',plain.repeat(2,0).repeat(2,1),{},[8,6,80,30])
 add('no-letter',plain,{},[60,22,80,36])
 a.output.write_text(json.dumps({'revision':rev,'scope':'actual original source selection on fresh synthetic native indexed rasters and legal Misaki cells','source_identity':identities,'cases':samples},ensure_ascii=False,separators=(',',':')),encoding='utf-8')
 print('cases',len(samples),'positive',sum(c['expected']['ok']for c in samples));temp.cleanup()
if __name__=='__main__':main()
