# SPDX-License-Identifier: GPL-2.0-only
from htalib import *
import random
def run(H,W,D,K,N):
    g=G(0); f=g.f; random.seed(3)
    x=(g.node('INPUT',[],[((1,H,W,D),1)]),0)
    n=g.node('Supernode_8x8p32to8',[x,g.const((3,3,D,K),random.randbytes(9*D*K)),f(0),f(1),f(-1),f(1),g.const((1,1,1,1),b'\0'),g.const((1,1,1,K),b'\0'*4*K),f(-1),f(1),f(-4),f(4)],[((1,H,W,K),1),((1,1,1,1),4),((1,1,1,1),4)],1)
    g.node('OUTPUT',[(n,0)],[])
    if L.hexagon_hta_nn_prepare(g.g): print('prepare failed',H,W,D,K); return
    m=H*W*D; o=H*W*K; ib=C.create_string_buffer(random.randbytes(m),m); ob=C.create_string_buffer(o)
    I=T(1,H,W,D,C.addressof(ib),m,m,0); O=T(1,H,W,K,C.addressof(ob),o,o,0); ts=[]
    for _ in range(N):
        t=time.perf_counter(); r=L.hexagon_hta_nn_execute_new(g.g,C.byref(I),U(1),C.byref(O),U(1)); ts.append((time.perf_counter()-t)*1e3)
        if r: print('exec',r); break
    ts.sort(); mac=H*W*9*D*K; print('BENCH %dx%dx%d->%d %.0f MMAC n=%d median %.2f ms best %.2f ms = %.2f TMAC/s median'%(H,W,D,K,mac/1e6,len(ts),ts[len(ts)//2],ts[0],mac/ts[len(ts)//2]/1e9),flush=True)
    L.hexagon_hta_nn_teardown(g.g)
for a in ((16,16,32,32,300),(56,56,64,64,300),(64,64,128,128,300),(64,64,256,256,200),(128,128,128,256,100)): run(*a)
