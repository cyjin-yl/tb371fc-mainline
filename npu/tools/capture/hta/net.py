# SPDX-License-Identifier: GPL-2.0-only
from htalib import *
import random
H=W=int(sys.argv[1]) if len(sys.argv)>1 else 16; D=int(sys.argv[2]) if len(sys.argv)>2 else 32; K=int(sys.argv[3]) if len(sys.argv)>3 else D
SUP=sys.argv[4] if len(sys.argv)>4 else 'Supernode_8x8p32to8'
random.seed(5)
g=G(int(sys.argv[5]) if len(sys.argv)>5 else 0)
x=(g.node('INPUT',[],[((1,H,W,D),1)]),0)
fl=g.const((3,3,D,K),bytes(random.randrange(256) for _ in range(9*D*K)))
st=g.const((1,1,1,1),b'\0'*4)
st=g.const((1,1,1,1),b'\0')
bi=g.const((1,1,1,K),struct.pack('<%di'%K,*[random.randrange(-3000,3000) for _ in range(K)]))
f=g.f
# in 0..1, filter -1..1, output -4..4
n=g.node(SUP,[x,fl,f(0),f(1),f(-1),f(1),st,bi,f(-1),f(1),f(-4),f(4)],[((1,H,W,K),1),((1,1,1,1),4),((1,1,1,1),4)],1)
g.node('OUTPUT',[(n,0)],[])
t=time.time(); r=L.hexagon_hta_nn_prepare(g.g); print('prepare',r,'%.0f ms'%((time.time()-t)*1e3)); print('LOG',g.log()[:1500])
if r==0:
    for v in (1,2,1):
        random.seed(v); ib=C.create_string_buffer(bytes(random.randrange(256) for _ in range(H*W*D)),H*W*D); ob=C.create_string_buffer(H*W*K+256)
        I=T(1,H,W,D,C.addressof(ib),H*W*D,H*W*D,0); O=T(1,H,W,K,C.addressof(ob),H*W*K,H*W*K,0)
        t=time.time(); r=L.hexagon_hta_nn_execute_new(g.g,C.byref(I),U(1),C.byref(O),U(1)); dt=time.time()-t
        import hashlib; b=ob.raw[:H*W*K]; print('exec',r,'%.2f ms'%(dt*1e3),'out',O.b,O.h,O.w,O.d,O.valid,'distinct',len(set(b)),hashlib.sha256(b).hexdigest()[:12],b[:16].hex())
print('teardown',L.hexagon_hta_nn_teardown(g.g))
