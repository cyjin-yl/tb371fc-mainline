# SPDX-License-Identifier: GPL-2.0-only
# Minimal binding for the stock libhta_hexagon_runtime.so, see docs/npu.md, "Getting a compiled
# network". Names and argument order as in AOSP's hexagon_nn_controller.h. Run through run.sh.
# The library keeps the pointers it gets: everything stays in G.keep until the end.
import ctypes as C,sys,struct,time
L=C.CDLL('/vendor/lib64/libhta_hexagon_runtime.so')
U=C.c_uint32
class In(C.Structure): _fields_=[('src',U),('idx',U)]
class Out(C.Structure): _fields_=[('rank',U),('sz',U*8),('es',U),('zo',C.c_int),('st',C.c_float)]
class T(C.Structure): _fields_=[('b',U),('h',U),('w',U),('d',U),('data',C.c_void_p),('len',C.c_int),('valid',U),('unused',U)]
raw=(C.c_char_p*418).in_dll(L,'hta_hexagon_nn_op_names')
NAMES=[(x or b'').decode() for x in raw]
def op(n): return NAMES.index(n)
class G:
    def __init__(s,dbg=0):
        s.g=U(); print('init',L.hexagon_hta_nn_init(C.byref(s.g)))
        if dbg: print('dbg',L.hexagon_hta_nn_set_debug_level(s.g,dbg))
        s.n=0x1000; s.keep=[]
    def const(s,shape,data):
        s.n+=1; b=C.create_string_buffer(bytes(data),len(data)); s.keep.append(b)
        r=L.hexagon_hta_nn_append_const_node(s.g,U(s.n),*[U(x) for x in shape],b,U(len(data)))
        if r: print('const ret',r)
        return (s.n,0)
    def f(s,x): return s.const((1,1,1,1),struct.pack('<f',x))
    def node(s,name,ins,outs,pad=0):
        s.n+=1; I=(In*max(1,len(ins)))(*[In(*i) for i in ins])
        O=(Out*max(1,len(outs)))()
        for o,(sh,es) in zip(O,outs):
            o.rank=4; o.es=es
            for k,v in enumerate(sh): o.sz[k]=v
        s.keep+=[I,O]
        r=L.hexagon_hta_nn_append_node(s.g,U(s.n),U(op(name)),pad,I,U(len(ins)),O,U(len(outs)))
        print('node',name,op(name),'ret',r); return s.n
    def log(s):
        b=C.create_string_buffer(65536); L.hexagon_hta_nn_getlog(s.g,b,U(65536)); return b.value.decode(errors='replace')
