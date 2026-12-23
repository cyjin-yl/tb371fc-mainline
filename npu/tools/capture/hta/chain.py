# SPDX-License-Identifier: GPL-2.0-only
from htalib import *
import random,hashlib
# conv 3x3 stride 2 32->64, depthwise 3x3, conv 1x1 64->128, max pool 2x2
random.seed(9); H=W=112
def rb(n): return random.randbytes(n)
g=G(0); f=g.f; mm=[((1,1,1,1),4)]*2
s1=g.const((1,1,1,1),b'\0'); s2=g.const((1,2,2,1),b'\0'); w2=g.const((1,2,2,1),b'\0')
def bias(k): return g.const((1,1,1,k),struct.pack('<%di'%k,*[random.randrange(-3000,3000) for _ in range(k)]))
x=(g.node('INPUT',[],[((1,H,W,32),1)]),0)
a=g.node('Supernode_8x8p32to8',[x,g.const((3,3,32,64),rb(9*32*64)),f(0),f(1),f(-1),f(1),s2,bias(64),f(-1),f(1),f(0),f(6)],[((1,56,56,64),1)]+mm,1)
b=g.node('DepthwiseSupernode_8x8p32to8',[(a,0),g.const((3,3,64,1),rb(9*64)),(a,1),(a,2),f(-1),f(1),s1,bias(64),f(-1),f(1),f(0),f(6)],[((1,56,56,64),1)]+mm,1)
c=g.node('Supernode_8x8p32to8',[(b,0),g.const((1,1,64,128),rb(64*128)),(b,1),(b,2),f(-1),f(1),s1,bias(128),f(-1),f(1),f(0),f(6)],[((1,56,56,128),1)]+mm,1)
d=g.node('QuantizedMaxPool_8',[(c,0),(c,1),(c,2),w2,s2],[((1,28,28,128),1)]+mm,2)
g.node('OUTPUT',[(d,0)],[])
t=time.time(); r=L.hexagon_hta_nn_prepare(g.g); print('prepare',r,'%.0f ms'%((time.time()-t)*1e3))
if r==0:
    for v in (1,2,1):
        random.seed(v); n=H*W*32; m=28*28*128; ib=C.create_string_buffer(rb(n),n); ob=C.create_string_buffer(m)
        I=T(1,H,W,32,C.addressof(ib),n,n,0); O=T(1,28,28,128,C.addressof(ob),m,m,0)
        t=time.time(); r=L.hexagon_hta_nn_execute_new(g.g,C.byref(I),U(1),C.byref(O),U(1)); dt=time.time()-t
        print('exec',r,'%.2f ms'%(dt*1e3),'distinct',len(set(ob.raw)),hashlib.sha256(ob.raw).hexdigest()[:12])
L.hexagon_hta_nn_teardown(g.g)
