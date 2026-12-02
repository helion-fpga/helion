import sys,re,json
from collections import defaultdict
db='/Users/saksham/.cache/helion/prjxray-db/zynq7/'
fam=re.compile(r'^([NESW][NESWLR]?)(\d)')
def dirs(w, mode):
    if w in ('VCC','GND'): return []
    m=fam.match(w)
    if not m: return []
    f=m[1]
    if mode.startswith('diag'): return sorted({"NESW".find(c) for c in f if c in 'NESW'})
    return ["NESW".find(f[0])]
def levels(grid, thr, maxl=7):
    W=max(k[0] for k in grid)+1; H=max(k[1] for k in grid)+1
    su=[[0]*(W+1) for _ in range(H+1)]; sc=[[0]*(W+1) for _ in range(H+1)]
    for y in range(H):
        for x in range(W):
            u,c=grid.get((x,y),(0,0))
            su[y+1][x+1]=u+su[y][x+1]+su[y+1][x]-su[y][x]; sc[y+1][x+1]=c+sc[y][x+1]+sc[y+1][x]-sc[y][x]
    def rect(s,x,y,n): return s[y+n][x+n]+s[y][x]-s[y][x+n]-s[y+n][x]
    hot=max(((100*u/c if c else 0),(x,y,x,y)) for (x,y),(u,c) in grid.items())
    best=(0,hot[0],hot[1])
    for l in range(1,maxl+1):
        n=1<<l
        if n>W or n>H: break
        top=None
        for y in range(H-n+1):
            for x in range(W-n+1):
                c=rect(sc,x,y,n); p=100*rect(su,x,y,n)/c if c else 0
                if top is None or p>top[0]: top=(p,(x,y,x+n-1,y+n-1))
        if top and top[0]>=thr: best=(l,top[0],top[1])
    return best
caps={}
def cap(tt, mode):
    k=(tt,mode)
    if k in caps: return caps[k]
    j=json.load(open(db+f'tile_type_{tt}.json'))
    c=[0]*4
    if mode.endswith('track'):
        for w in j['wires']:
            for d in dirs(w,mode): c[d]+=1
    else:
        dst={p['dst_wire'] for p in j['pips'].values() if not int(p.get('is_pseudo','0') or 0)}
        for w in dst:
            for d in dirs(w,mode): c[d]+=1
    caps[k]=c; return c
def use_from(path, mode):
    use=defaultdict(lambda:[0,0,0,0])
    for line in open(path):
        line=line.strip()
        if '/' not in line: continue
        tile,rest=line.split('/',1)
        if '->' in rest:
            rest=rest.split('.',1)[1]
            for sep in ('<<->>','->>','->'):
                if sep in rest: w=rest.split(sep,1)[1]; break
        else: w=rest
        for d in dirs(w,mode): use[tile][d]+=1
    return use
def run(path, mode, thr=85):
    use=use_from(path,mode); out=[]
    for d,dn in enumerate("NESW"):
        g={}
        for t,u in use.items():
            if not t.startswith('INT_'): continue
            m=re.search(r'^(INT_[LR])_X(\d+)Y(\d+)$',t); g[(int(m[2]),int(m[3]))]=(u[d],cap(m[1],mode)[d])
        X=max(k[0] for k in g); Y=max(k[1] for k in g)
        for x in range(X+1):
            for y in range(Y+1): g.setdefault((x,y),(0,cap('INT_L' if x%2==0 else 'INT_R',mode)[d]))
        l=levels(g,thr); out.append(f"{dn}:L{l[0]} {l[1]:.1f}% {l[2]}")
    return out
if __name__ == '__main__':
  for p in sys.argv[2:]:
    print(p.rsplit('/',1)[1], sys.argv[1], *run(p, sys.argv[1]))
