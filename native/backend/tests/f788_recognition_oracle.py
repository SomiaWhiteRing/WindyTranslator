#!/usr/bin/env python3
"""Run original f788 physical recognition stages on explicit indexed sources.

This is development-only. Input from the caller is either actual decoded
indexed pixels with palette, or a verified static source manifest. No saved
layout is read. Original candidates are naturally located unless indicated
by supplied rows. Outputs contain numeric data and must remain private when
made from private sources.
"""
import argparse
import ast
import hashlib
from collections import Counter
from itertools import groupby,pairwise
import json
from pathlib import Path
import re
import unicodedata
import zlib
from typing import NamedTuple
import numpy as np
from f788_joining_oracle import load_original, line, decode_hit, REV
from legacy_background_oracle import load, verify, matrix, plate
from legacy_projection_oracle import sha

RECOGNITION_BLOB='aa166bc21e075a554efbb01cbc996da3a0769822'

def oracle(repo,modules,windows_root):
    rm,j,temp=load_original(repo,modules,windows_root)
    env=load(repo)
    import sys,types
    decoration=types.ModuleType('f788_decoration_oracle')
    import subprocess
    raw=subprocess.check_output(['git','-C',str(repo),'show',f'{REV}:core/engines/picture/decoration.py'])
    nodes=[n for n in ast.parse(raw).body if isinstance(n,ast.FunctionDef)]
    decoration.__dict__.update(np=np,Counter=Counter,_indexed=env['_indexed'])
    exec(compile(ast.Module(body=nodes,type_ignores=[]),'old-decoration','exec'),decoration.__dict__)
    env.update(re=re,unicodedata=unicodedata,Counter=Counter,groupby=groupby,pairwise=pairwise,NamedTuple=NamedTuple,joining=j,decoration=decoration,font_index=rm.font_index,locate=rm.locate,has_japanese_letters=sys.modules['core.utils.text_processing'].has_japanese_letters)
    tree=verify(repo,'core/engines/picture/recognition.py',RECOGNITION_BLOB)
    bitmap=verify(repo,'core/engines/picture/bitmap.py','e79f955465bbbdcdd7930b2c807935988d884902')
    chosen=[n for n in bitmap.body if (isinstance(n,ast.FunctionDef) and n.name in {'_pack_pixels','_pack_mask','_sample_style_slots'}) or (isinstance(n,ast.Assign) and any(isinstance(t,ast.Name) and t.id=='COLOR' for t in n.targets))]
    env['native_scan']=None # no System tables in this isolated stage; original fallback applies.
    exec(compile(ast.Module(body=chosen,type_ignores=[]),'old-region-bitmap','exec'),env)
    names={'_styled_text','_trailing_cast','_region','_banner','_block_fields','fields','_uncovered','_unread','PendingField','_substantial','_in_column','_vertical_runs','_short_label','_grid_labels','_balanced','_empty_tail','_panel','_complete','_ink','_crosses_baseline','_adjacent','_icon_edge','_include_sprites','_clipped_initial','_without_prefix','_prove_line','_text_grid','_end_ornament','_caption','_quoted_parts','_prove_rows','_panel_groups'}
    selected=[n for n in tree.body if isinstance(n,(ast.FunctionDef,ast.ClassDef)) and n.name in names]
    assert {n.name for n in selected}==names
    exec(compile(ast.Module(body=selected,type_ignores=[]),'old-recognition','exec'),env)
    return env,rm,j,temp

def proof(p):
    if p is None:return None
    l,b,i,pl=p
    return dict(line=line(l),bounds=list(b),ink=matrix(i),plate=plate(pl))

def candidate(p,alpha,env,pixels,palette):
    l,protected=env['_without_prefix'](p,pixels)
    m=env['_ink'](p,p.box)
    return dict(line=line(p),prefix=[line(l) if l.letters else None,protected],substantial=bool(env['_substantial'](p)),crosses=bool(env['_crosses_baseline'](p,pixels)),ink=matrix(m),proof=proof(env['_prove_line'](p,pixels,palette,(),alpha)))

def normalize_region(row):
    if row is None:return None
    out=dict(row)
    for key in ("ink","ink_palette","background","source_shadow","source_background","source_shadow_colors"):
        if key in out:out[key]=sha(zlib.decompress(bytes.fromhex(out[key])))
    return out

def capture(rec,env,rm,j):
    p=np.asarray(rec['pixels'],dtype=np.uint8);pal=np.asarray(rec['palette'],dtype=np.uint8)[:,:3]
    alpha=np.asarray(rec.get('alpha',[False]*256),dtype=bool)
    sheet=rec.get('sheet',False)
    rows={(v['top'],v['size']):[decode_hit(rm,h) for h in v['hits']] for v in rec['rows']} if 'rows' in rec else rm.locate(p,pal)
    ls=list(j.candidates(rows,p));fields=[f for l in ls for f in j.field_lines(l,p)]
    proofs=env['_prove_rows'](fields,p,pal,(),alpha,sheet,None)
    short=[bool(env['_short_label'](x,proofs,p)) for x in proofs]
    vert=env['_vertical_runs'](proofs,p)
    final=[v for v,ok in zip(proofs,short) if ok or v[1] in vert]
    q=env['_text_grid'](p,ls) if ls else None
    block=None if q is None else [] if not q else dict(lines=[line(l) for l in q[0]],align=q[1],pitch=int(q[2]),caption=[proof(v) for v in env['_caption'](q[0],p,alpha)] if q[1]=='center' else None)
    groups={g[0]:g for g in j.paragraphs([(box[0],box[1],l.text) for l,box,*_ in final])}
    panels=[list(k) for k in env['_panel_groups'](final,groups,p)]
    transparency=bytes(np.where(alpha,0,255).astype(np.uint8))
    found=env['fields'](p,pal,ls,(),transparency=transparency,mode='P',sheet=sheet)
    read=list(env['_unread'](ls,found,1,p))
    return dict(id=rec['id'],pixels=p.tolist(),palette=pal.tolist(),alpha=alpha.tolist(),sheet=sheet,kind='supplied_hits' if 'rows' in rec else 'natural',
        candidates=[candidate(l,alpha,env,p,pal) for l in ls],field_lines=[candidate(l,alpha,env,p,pal) for l in fields],proved=[proof(v) for v in proofs],
        regions=[normalize_region(v) for v in found],review=read,short=short,vertical=[[list(k),[list(v[1]) for v in a]] for k,a in vert.items()],complete=[bool(env['_complete'](v,p)) for v in final],panel=[env['_panel'](v,p) for v in final],quoted=sorted(env['_quoted_parts'](final)),block=block,panel_groups=panels,control=env['decoration'].control_surface(p,pal))

def main():
    a=argparse.ArgumentParser(description=__doc__);a.add_argument('--repo',type=Path,required=True);a.add_argument('--modules',type=Path,required=True);a.add_argument('--windows-root',type=Path);a.add_argument('--indexed-input',type=Path);a.add_argument('--static-manifest',type=Path);a.add_argument('--source-root',type=Path);a.add_argument('--per-root',type=int,default=0,help='Optional deterministic sorted-source bound, 0 means all manifest entries');a.add_argument('--out',type=Path,required=True);args=a.parse_args()
    env,rm,j,temp=oracle(args.repo,args.modules,args.windows_root)
    counts=Counter();records=[]
    if args.indexed_input:
        records.extend(r for r in json.loads(args.indexed_input.read_bytes())['records'] if 'pixels' in r and 'palette' in r)
    if args.static_manifest:
        m=json.loads(args.static_manifest.read_bytes())['files'];m=m.values() if isinstance(m,dict) else m;groups=Counter()
        for x in sorted(m,key=lambda v:v['key']):
            if x['kind']!='native':continue
            rel=Path(x['key']);parts=rel.parts
            if rel.is_absolute() or '..' in parts or rel.suffix.lower() not in {'.png','.bmp','.xyz'} or not any(p.casefold() in {'picture','title','panorama'} for p in parts):raise ValueError('non-static source')
            group=parts[0]
            if args.per_root and groups[group]>=args.per_root:continue
            groups[group]+=1
            p=(args.source_root/rel).resolve()
            if not p.is_relative_to(args.source_root.resolve()):raise ValueError('source escaped isolation')
            raw=p.read_bytes();assert sha(raw)==x['sha256'] and len(raw)==x['bytes']
            im=env['load_image'](raw);r=env['raster'](im,whole=True)
            if r is None:counts['unindexed']+=1;continue
            px,pal,scale,transparency=r
            records.append(dict(id=x['sha256'],pixels=px,palette=pal,alpha=env['transparency_mask'](transparency,mode=im.mode)))
    with args.out.open('x') as out:
        for rec in records:
            row=capture(rec,env,rm,j);counts['source']+=1;counts['candidates']+=len(row['candidates']);counts['field_lines']+=len(row['field_lines']);counts['proved']+=len(row['proved']);out.write(json.dumps(row,ensure_ascii=False,separators=(',',':'),default=lambda v:int(v))+'\n')
    print(dict(counts,sha256=sha(args.out.read_bytes()),numpy=np.__version__))
    if temp:temp.cleanup()
if __name__=='__main__':main()
