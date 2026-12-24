"""Adapt actual independently captured original writer measure-entry receipts
into the geometry comparator. Nothing is inferred from the final translated
rows; only actual before-geometry source/state and observed old outcomes.
"""
import argparse,base64,json
from pathlib import Path
import numpy as np
GEOMETRY={'x','y','w','h','clip_top','pitch','source_baselines','line_count','source_line_count','source_width','widths','rows',
          'placement','auto_space','centered','visible_width','right_aligned','rim','outline','shadow_space','shadow_mask','allowed_pixels','baseline_shift'}
STAGE={'_measure':'measure','_restore_background':'restore','_place':'place','_wrap':'wrap','_fit_lines':'fit_lines',
       '_expanded_bounds':'expanded','_align':'align','_fit_strokes':'fit_strokes'}
def matrix(a,boolean=False):
 if a is None:return None
 if isinstance(a,list):return a
 if a['kind']!='u8':raise ValueError('unexpected actual original packed matrix type')
 values=np.frombuffer(base64.b64decode(a['data']),dtype=np.uint8).reshape(a['shape'])
 if boolean:values=values.astype(bool)
 return values.tolist()
def state(v):
 out={k:a for k,a in v.items()if k in GEOMETRY}
 for k in ('allowed_pixels','shadow_mask'):
  if out.get(k)is not None:out[k]=matrix(out[k],True)
 return out
def snapshot(e,name):
 return {'stage':name,'state':state(e['state']),'target_lines':e['state']['target_lines']}
def main():
 parser=argparse.ArgumentParser(description=__doc__)
 parser.add_argument('--writer-oracle',type=Path,required=True);parser.add_argument('--output',type=Path,required=True)
 args=parser.parse_args();root=json.loads(args.writer_oracle.read_bytes())
 assert root['revision']=='f788f226632c3a51559a296a7ea30961b134e8eb'
 records=[]
 for c in root['cases']:
  trace=c['trace']
  for at,e in enumerate(trace):
   if e['event']!='measure_entry':continue
   assert 'region' in e and 'surface_regions'in e and 'region_ordinal'in e
   r=e['region'].copy();ordinal=e['region_ordinal'];rows=[p[0]for p in e['surface_regions']]
   assert rows[ordinal]==r
   rows.pop(ordinal)
   if isinstance(r.get('_manual_pixels'),dict):r['_manual_pixels']=matrix(r['_manual_pixels'],True)
   trans=e['transparent']
   if isinstance(trans,dict):trans=trans['bytes']
   entries=[]
   for item in trace[at+1:]:
    if item['event']=='measure_entry' or item.get('attempt')!=e['attempt']:break
    if item.get('painter')!=e['painter']:continue
    entries.append(item)
   stages=[item for item in entries if item.get('event')=='stage' and item.get('stage')in STAGE]
   steps=[];failure=None;wrap_count=0
   for item in stages:
    if item.get('error'):
     failure=item;break
    name=STAGE[item['stage']]
    if name=='wrap':
     if wrap_count:name='nested_wrap'
     wrap_count+=1
    s=snapshot(item,name)
    if item['stage']=='_wrap':s['desired'],s['shadow_end']=item['result']
    steps.append(s)
    if item['stage']=='_measure' and e['can_fit']:
     # Original geometry deliberately skips restoring fitted strips; record
     # the unchanged boundary, not an invented old function invocation.
     steps.append(dict(s,stage='restore'))
   if failure:
    final=snapshot(failure,'failure');err=failure['error']
    expected={'ok':False,'error':err['message'],'reason':err['reason'],'geometry':err['geometry'],'line':err['line'],'column':err['column'],'final':final}
   else:
    finish=next(item for item in stages if item['stage']=='_fit_strokes')
    begin=next((item for item in entries if item.get('event')=='begin'),None)
    final=snapshot(finish,'final')
    if begin is not None:final['canvas']=matrix(begin['canvas'])
    expected={'ok':True,'final':final}
   i={'region':r,'region_ordinal':ordinal,'siblings':rows,'same_letters':e['state']['same_letters'],
      'original_lines':e['state']['original_lines'],'target_lines':e['state']['target_lines'],'glyphs':e['glyphs'],
      'sprites':[[k,matrix(v)]for k,v in e['sprites'].items()],'physical':matrix(e['physical']),'initial_canvas':matrix(e['canvas']),
      'coverage':matrix(e['painted']),'original_size':e['original_size'],'can_fit':e['can_fit'],'override':e['state']['override'],'transparency':trans}
   records.append({'name':f"{c['name']}/{e['attempt']}/{e['painter']}",'inputs':i,'expected':expected,'steps':steps})
 args.output.write_text(json.dumps({'revision':root['revision'],'scope':'actual independently captured old writer geometry input and outcomes; fresh synthetic original reader/source and controlled cases, no historical layout','cases':records},ensure_ascii=False,separators=(',',':')))
 print('original actual independent geometry calls',len(records),'passes',sum(c['expected']['ok']for c in records))
if __name__=='__main__':main()
