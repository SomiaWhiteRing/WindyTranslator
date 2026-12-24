#!/usr/bin/env python3
"""Run the *actual* f788 bitmap projection on explicitly authorized static inputs.

This is a development-only stage oracle: no game execution, no old layout,
no translation services, and no image output. Input paths/identities must be
supplied by a caller from an isolated source manifest; the result is private
numeric test data, not a production layout or an authorization to write.
"""
import argparse
import ast
import base64
import hashlib
import json
from io import BytesIO
from pathlib import Path
import struct
import subprocess
import zlib

import numpy as np
from PIL import Image, UnidentifiedImageError, __version__ as pillow_version

BASE = 'f788f226'
FILES = {
    'core/engines/picture/bitmap.py': ('e79f955465bbbdcdd7930b2c807935988d884902',
        ['_palette', '_shift_ink', '_cast_shadow', 'load_image', '_rgb565', '_indexed']),
    'core/engines/picture/recognition.py': ('aa166bc21e075a554efbb01cbc996da3a0769822',
        ['transparency_mask', 'raster']),
}

def old_functions(repo):
    env = dict(np=np, Image=Image, UnidentifiedImageError=UnidentifiedImageError,
               BytesIO=BytesIO, struct=struct, zlib=zlib)
    for name, (expected, names) in FILES.items():
        raw = subprocess.check_output(['git', '-C', str(repo), 'show', f'{BASE}:{name}'])
        blob = hashlib.sha1(f'blob {len(raw)}\0'.encode()+raw).hexdigest()
        if blob != expected:
            raise ValueError(f'old source blob mismatch for {name}')
        tree = ast.parse(raw, filename=name)
        chosen = [node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name in names]
        if {node.name for node in chosen} != set(names):
            raise ValueError(f'old function inventory mismatch for {name}')
        # Compile the original function bodies unchanged, supplying their
        # standard imports. This avoids importing unrelated runtime/API code.
        exec(compile(ast.Module(body=chosen, type_ignores=[]), name, 'exec'), env)
    return env

def sha(blob):
    return hashlib.sha256(blob).hexdigest()

def pack(blob):
    return base64.b64encode(zlib.compress(blob)).decode('ascii')

def transparency(value, *, original=False):
    if value is None: return 'None'
    if isinstance(value, bytes): return {'Bytes': list(value)}
    if isinstance(value, int) and 0 <= value <= 255: return {'Index': value}
    if original: return 'None' # RGB/L keys are ignored by old `_indexed` after actual RGBA conversion.
    raise ValueError(f'unexpected projected transparency {value!r}')

def projected(env, image, whole):
    result = env['raster'](image, whole=whole)
    if result is None: return None
    pixels, palette, scale, transpar = result
    return dict(width=int(pixels.shape[1]), height=int(pixels.shape[0]), scale=scale,
                pixels_sha256=sha(pixels.tobytes()), palette_sha256=sha(palette.tobytes()),
                transparency=transparency(transpar),
                alpha_sha256=sha(env['transparency_mask'](transpar, mode=image.mode).astype(np.uint8).tobytes()))

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--repo', required=True, type=Path)
    p.add_argument('--source-root', required=True, type=Path)
    p.add_argument('--manifest', required=True, type=Path)
    p.add_argument('--out', required=True, type=Path)
    args=p.parse_args()
    manifest=json.loads(args.manifest.read_bytes())
    items=manifest['files']
    if isinstance(items,dict): items=list(items.values())
    env=old_functions(args.repo)
    count=0; mode_counts={}; rejected=0
    with args.out.open('x',encoding='utf-8') as f:
        for item in items:
            if item['kind']!='native': continue
            relative=Path(item['key'])
            if relative.is_absolute() or '..' in relative.parts or not any(c.casefold() in {'picture','title','panorama'} for c in relative.parts):
                raise ValueError('invalid explicit source graphic identity')
            if relative.suffix.lower() not in {'.png','.bmp','.xyz'}: raise ValueError('non-static manifest member')
            source=(args.source_root/relative).resolve()
            if not source.is_relative_to(args.source_root.resolve()): raise ValueError('source path escaped isolation')
            raw=source.read_bytes()
            if len(raw)!=item['bytes'] or sha(raw)!=item['sha256']:raise ValueError(f'original source not identical: {relative}')
            image=env['load_image'](raw)
            mode=image.mode; mode_counts[mode]=mode_counts.get(mode,0)+1
            legacy_mode={'P':'P','RGB':'Rgb','L':'L','RGBA':'Rgba'}.get(mode,'Other')
            rgba=np.asarray(image.convert('RGBA'),dtype=np.uint8)
            indexed=pack(np.asarray(image,dtype=np.uint8).tobytes()) if mode=='P' else None
            expected=projected(env,image,True)
            if expected is None: rejected+=1
            row=dict(source_sha256=item['sha256'],width=image.width,height=image.height,mode=legacy_mode,
                     pillow_mode=mode,rgba=pack(rgba.tobytes()),indices=indexed,
                     palette=env['_palette'](image).tolist() if mode=='P' else [],
                     transparency=transparency(image.info.get('transparency'),original=True),
                     original_transparency_repr=repr(image.info.get('transparency')),
                     whole=expected,sheet=projected(env,image,False))
            f.write(json.dumps(row,ensure_ascii=False,separators=(',',':'))+'\n')
            count+=1
    print(json.dumps(dict(commit=BASE,oracle_blobs=FILES,pillow=pillow_version,numpy=np.__version__,
                          source_manifest_sha256=sha(args.manifest.read_bytes()),images=count,modes=mode_counts,
                          unsupported=rejected,output_sha256=sha(args.out.read_bytes())),ensure_ascii=False))

if __name__=='__main__': main()
