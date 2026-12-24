#!/usr/bin/env python3
"""Additional controlled old-background branches (not a real-game parity claim)."""
import argparse,json,zipfile,struct
from pathlib import Path
import numpy as np

def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--misaki',required=True,type=Path);p.add_argument('--out',required=True,type=Path);a=p.parse_args()
    with zipfile.ZipFile(a.misaki) as z: raw=z.read('2021.columns')
    cells={chr(code):np.unpackbits(np.frombuffer(bits[:advance],np.uint8)[:,None],axis=1).T.astype(bool) for code,advance,bits in struct.iter_unpack('<IB8s',raw) if advance}
    x,y,w,h=12,10,24,14;box=[x,y,x+w,y+h];H,W=40,68;ink=np.zeros((h,w),bool);ink[3:11,3:19]=np.concatenate([cells[ch] for ch in '確認'],axis=1)
    cast=np.zeros_like(ink);cast[1:,1:]=ink[:-1,:-1];cast &= ~ink
    palette=[[24,40,56],[230,241,254],[8,8,8],[119,61,32],[40,70,90],[51,81,99],[64,90,120],[80,110,132],[95,125,147],[31,42,53]]
    def rim(body,r,ds):
        out=np.zeros_like(body)
        for j,i in np.argwhere(body):
            for dy in range(-r,r+1):
                for dx in range(-r,r+1):
                    if 0<dy*dy+dx*dx<=ds and 0<=j+dy<h and 0<=i+dx<w:out[j+dy,i+dx]=True
        return out&~body
    entries=[]
    for name in ['solid','cast','cross-rim','square-rim','radius2-rim','compound','row-gradient','checker','periodic','layered','border','broken-cast']:
        pix=np.zeros((H,W),np.uint8)
        if name=='row-gradient':pix[:]=4+np.minimum(np.arange(H)//5,4)[:,None]
        if name=='checker':pix[:]=4+((np.arange(H)[:,None]%2)^(np.arange(W)[None,:]%2))
        if name=='periodic':pix[:]=4+(np.arange(H)[:,None]%3+np.arange(W)[None,:]%4)%4
        if name=='layered':pix[:]=4+(np.arange(H)[:,None]%2+np.arange(W)[None,:]%3)%3;pix[:,:x+w//2]=0
        tile=pix[y:y+h,x:x+w]
        if name in ['cast','row-gradient','checker','periodic','layered','border','broken-cast','compound']:tile[cast]=2
        if name in ['cross-rim','square-rim','radius2-rim']:tile[rim(ink,2 if name=='radius2-rim' else 1,{'cross-rim':1,'square-rim':2,'radius2-rim':5}[name])]=3
        if name=='compound':tile[rim(ink|cast,1,2)]=3
        if name=='border':pix[y-1:y+h,x]=3
        if name=='broken-cast':j,i=np.argwhere(cast)[0];tile[j,i]=0
        tile[ink]=1
        entries.append(dict(case='controlled-'+name,pixels=pix.tolist(),palette=palette,bounds=box,ink=ink.astype(np.uint8).tolist()))
    with a.out.open('x') as f:
        for row in entries:f.write(json.dumps(row,separators=(',',':'))+'\n')
if __name__=='__main__':main()
