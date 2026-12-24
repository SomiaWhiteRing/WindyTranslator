#!/usr/bin/env python3
"""Evaluate original f788 background proposals on explicit numeric source inputs.

Inputs are test-stage indexed rasters, complete original ink masks and exact
bounds, not prior layout records. No output is an authorization to paint.
"""
import argparse
import ast
from functools import cached_property
import json
from pathlib import Path
import hashlib
import subprocess
from typing import NamedTuple
import numpy as np
from legacy_projection_oracle import BASE, old_functions, sha

BITMAP_BLOB='e79f955465bbbdcdd7930b2c807935988d884902'
BACKGROUND_BLOB='e1bc7a6822aea77d1f444e80602adc38920cb038'

def verify(repo,path,expected):
    raw=subprocess.check_output(['git','-C',str(repo),'show',f'{BASE}:{path}'])
    if hashlib.sha1(f'blob {len(raw)}\0'.encode()+raw).hexdigest()!=expected:raise ValueError('wrong source blob')
    return ast.parse(raw,filename=path)

def load(repo):
    env=old_functions(repo);env.update(NamedTuple=NamedTuple,cached_property=cached_property)
    tree=verify(repo,'core/engines/picture/bitmap.py',BITMAP_BLOB)
    selected=[n for n in tree.body if (isinstance(n,ast.ClassDef) and n.name=='_SystemTables') or (isinstance(n,ast.Assign) and any(isinstance(t,ast.Name) and t.id=='OUTLINES' for t in n.targets))]
    assert len(selected)==2
    exec(compile(ast.Module(body=selected,type_ignores=[]),'old-bitmap-classes','exec'),env)
    tree=verify(repo,'core/engines/picture/background.py',BACKGROUND_BLOB)
    chosen=[n for n in tree.body if isinstance(n,(ast.FunctionDef,ast.ClassDef))]
    exec(compile(ast.Module(body=chosen,type_ignores=[]),'old-background','exec'),env)
    return env

def matrix(a):
    if a is None:return None
    a=np.asarray(a,dtype=np.uint8)
    return dict(width=a.shape[1],height=a.shape[0],sha256=sha(a.tobytes()))

def plate(p):
    if p is None:return None
    return dict(pixels=matrix(p.pixels),shade=p.shade,shadow=matrix(p.shadow),outline=p.outline,
        protected=[list(pt) for pt in p.protected],source_only=p.source_only,sampled_repeat=p.sampled_repeat,inner_shadow=p.inner_shadow)

def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--repo',type=Path,required=True);p.add_argument('--input',type=Path,required=True);p.add_argument('--out',type=Path,required=True);args=p.parse_args()
    env=load(args.repo);n=0;found=[0,0,0]
    with args.input.open() as f,args.out.open('x') as out:
        for line in f:
            c=json.loads(line);pixels=np.asarray(c['pixels'],dtype=np.uint8);palette=np.asarray(c['palette'],dtype=np.uint8);ink=np.asarray(c['ink'],dtype=bool);box=tuple(c['bounds']);x,y,r,b=box;tile=pixels[y:b,x:r]
            assert ink.shape==tile.shape and ink.any()
            cast=env['_cast_shadow'](ink);free=~(ink|cast)
            t=env['_SystemTables']() if c.get('windows') else ()
            if c.get('windows'):t.windows={str(i):np.asarray(w,dtype=np.uint8) for i,w in enumerate(c['windows'])}
            outcomes=[]
            for outline in (0,1,2):
                o=env['prove_background'](pixels,box,ink,palette,outline=outline,tables=t);found[outline]+=o is not None;outcomes.append(plate(o))
            # Direct intermediate oracle on the very same input, independent
            # of whether the first-accepted legacy background used that model.
            shade=int(np.bincount(tile[cast]).argmax()) if cast.any() else None
            colors=np.unique(tile[free]); border, marks=env['_border_art'](pixels,box,ink,cast,shade)
            period=env['_periodic'](pixels,box,tile,free)
            band=env['ExposedBand'].measure(pixels,palette,box,ink)
            band_receipt=None if band is None else dict(width=band.key[0][1],height=band.key[0][0],x=band.key[1],y=band.key[2],bottom=band.key[3],boundary_rgb_sha256=sha(band.key[4]),rgb_sha256=sha(band.rgb.tobytes()),visible=matrix(band.visible),shadow=matrix(band.shadow))
            c['expected']=dict(band=band_receipt,proofs=outcomes,scanlines=matrix(env['_scanlines'](pixels,box,tile,free,palette)),
                two_tone=matrix(env['_two_tone'](pixels,box,free,colors)) if len(colors)==2 else None,
                border=matrix(border),border_protected=[list(v) for v in marks],
                periodic=None if period is None else [matrix(period[0]),int(period[1])],
                layered=matrix(env['_layered'](pixels,box,tile,free)))
            out.write(json.dumps(c,ensure_ascii=False,separators=(',',':'))+'\n');n+=1
    print(json.dumps(dict(cases=n,outline_0_1_2_success=found,source=BACKGROUND_BLOB,numpy=np.__version__,sha256=sha(args.out.read_bytes()))))

if __name__=='__main__':main()
