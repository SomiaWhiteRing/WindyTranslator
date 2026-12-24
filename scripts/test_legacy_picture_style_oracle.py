"""Independent fixed-f788 style/glyph-pixel oracle. No game or font data.

Pass --native-library with a local library compiled from the fixed original
core/engines/native/picture_scan.cpp to compare BOTH original paths. Omitting
it checks the historical Python fallback and still verifies the known digest.
"""
import argparse,sys,json,hashlib,ctypes as ct
from pathlib import Path
from types import SimpleNamespace as N
from test_legacy_picture_oracle import check_old_root
parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument('--legacy-root',type=Path,required=True)
parser.add_argument('--native-library',type=Path)
parser.add_argument('--output',type=Path,required=True)
args=parser.parse_args();root=args.legacy_root.resolve();check_old_root(root)
sys.path.insert(0,str(root))
import numpy as np
from core.engines.picture import bitmap as old
from core.engines.picture import recognition
if args.native_library:
    lib=ct.CDLL(str(args.native_library.resolve()));ptr,num=ct.c_void_p,ct.c_int
    lib.scan_styles.argtypes=[ptr,num,ptr,ptr,ptr,num,ptr];lib.scan_styles.restype=num
    old.native_scan.library=lambda:lib
else:
    old.native_scan.library=lambda:None
all=[]; enc=lambda v:json.dumps(v,ensure_ascii=False,separators=(',',':')).encode()

def prepare(t,s):
    tbl=old._SystemTables();tbl.extend(t);samples=[(i,start,np.array(yy),np.array(xx),np.array(rgb,np.uint8))for(i,start,yy,xx,rgb)in s]
    ref=old._sample_style_slots(samples,list(tbl)); native=old._sample_style_slots(samples,tbl)
    assert ref==native, (ref[0],native[0],ref[1],native[1])
    return tbl,samples,ref

def case(t,s):
    tbl,samples,(a,m,c)=prepare(t,s)
    a0=[[N(variant=N(char=z))for z in list('文\\\ufffc字')],[N(variant=N(char=z))for z in list('確認\ufffc')]]
    parts=[(N(letters=x),None,None,None)for x in a0]
    lines,atlas,custom=recognition._styled_text(parts,samples,[[4,2,3,4],[4,4,5]],tbl)
    assert (atlas,custom)==(a,c)
    all.append([a,[[i,x,v]for(i,x),v in m.items()],list(map(list,c.items())),lines])

def sample(i,start,coords,colors): return (i,start,[y for y,x in coords],[x for y,x in coords],colors)

case([],[])
case([],[sample(0,0,[(0,0),(0,1)],[(1,2,3),(2,3,4)]),sample(0,4,[(0,1),(1,1)],[(2,3,4),(6,7,8)]),sample(0,6,[(0,0),(1,1)],[(1,2,3),(8,9,10)]),sample(1,0,[(0,0),(0,0),(0,2)],[(80,22,0),(1,2,3),(11,12,13)]),sample(1,4,[(15,15),(0,2)],[(15,17,19),(11,12,13)])])

def tab(t):
    a=np.zeros((20,16,16,3),np.uint8); a[:]=230
    for s in range(20):
      for y in range(16):
        for x in range(16):
          a[s,y,x]=[(17*s+5*t+3*y+7*x)%251,(11*s+19*t+2*y+4*x)%251,(23*s+13*t+y+3*x)%251]
    return a
for q in range(48):
    tables=[tab(q*2+i)for i in range(q%3+1)]
    # Exact shared slots and distinguishable equal-error ties, both actual
    # source branches. Keep observed coordinate order unsorted deliberately.
    if q%3==0:tables[0][3]=tables[0][1]
    if q%5==0:
      tables[0][7,2,2]=[80,80,80]; tables[0][8,2,2]=[82,80,80]
    samples=[]
    for j,start in enumerate([0,4,6,9,0,4,8]):
      li=0 if j<4 else 1; atlas=(q+j)%len(tables); slot=(j*7+q*3)%20
      coords=[((q+j*2+k*5)%16,(j+k*3+q*2)%16)for k in range((j+q)%5+1)]
      colors=[]
      for k,(y,x) in enumerate(coords):
        color=tables[atlas][slot,(y+2)%16,(x+2)%16].astype(int)
        if (q+j)%4==1:color=np.clip(color+((k+j)%15-7),0,255)
        if (q+j)%6==3:color=(q*13%255,j*17%255,k*47%255)
        colors.append(color.tolist()if hasattr(color,'tolist')else color)
      samples.append(sample(li,start,coords,colors))
    if q%5==0:samples.append(sample(1,12,[(0,0)],[(81,80,80)]))
    case(tables,samples)
# relative glyph pixel extraction, including truncated rows/columns and empty.
coords=[]
mask=np.fromfunction(lambda y,x:(3*y+5*x+y*x)%11<3,(33,19),dtype=int)
for li in range(4):
 for start,width in [(0,5),(3,8),(17,7),(22,4),(9,0)]:
  yy,xx=old._glyph_pixels(mask,li,start,width);coords.append([yy.tolist(),xx.tolist()])
a,b=hashlib.sha256(enc(all)).hexdigest(),hashlib.sha256(enc(coords)).hexdigest()
assert (len(all),len(coords),a,b)==(50,20,'8158c6c9fd9a414a63457dc83127b3864cf2e5d9dd4770f33f395ed16d83e517','f82cdb0e52ae446db61cce01d2b566a8ad63a6d1665ce130910eda4c4f4f372d')
args.output.parent.mkdir(parents=True,exist_ok=True)
args.output.write_bytes(enc({'style':all,'pixels':coords}))
print('f788 styles',len(all),'glyph coordinates',len(coords),'C++ actual' if args.native_library else 'Python fallback only',a,b)
