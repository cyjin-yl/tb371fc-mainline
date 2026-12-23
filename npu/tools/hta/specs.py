#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
# Prints the descriptions of the corpus, one JSON object per line: specs.py > SPECS.jsonl
# Each group changes one key ("vary") of a base network. Base: 8x8x32, 3x3 convolution to 32,
# stride 1, padding "same", random weights and bias, input 0..1, weights -1..1, output -4..4.
import json

n = {}
def put(group, vary, value, spec):
    i = n[group] = n.get(group, 0) + 1
    print(json.dumps({'name': '%s-%03d' % (group, i), 'group': group, 'vary': vary, 'value': value, **spec}))

def one(op='conv', inp=(8, 8, 32), **l):
    x = {k: l.pop(k) for k in ('in_range', 'in_ranges') if k in l}
    return {'inputs': [list(inp)], **x, 'layers': [{'op': op, **l}]}

conv = lambda **k: one(**{'out': 32, **k})
put('base', None, None, conv())
put('base', 'repeat', 1, conv())
for g, axis in (('height', 0), ('width', 1)):
    for v in (1, 2, 3, 4, 5, 6, 7, 9, 10, 12, 15, 16, 17, 24, 31, 32, 33, 64, 128):
        s = [8, 8, 32]; s[axis] = v
        put(g, g, v, conv(inp=s))
for v in (1, 2, 3, 4, 8, 16, 31, 33, 48, 64, 96, 128, 256): put('indepth', 'input depth', v, conv(inp=(8, 8, v)))
for v in (1, 2, 3, 4, 8, 16, 31, 33, 48, 64, 65, 96, 128, 256): put('outdepth', 'output depth', v, conv(out=v))
for v in ((1, 1), (1, 3), (3, 1), (2, 2), (4, 4), (5, 5), (6, 6), (7, 7), (8, 8), (9, 9), (11, 11), (1, 7), (7, 1), (3, 5)):
    put('kernel', 'kernel', v, conv(k=v))
for v in ((2, 2), (1, 2), (2, 1), (3, 3), (4, 4), (8, 8)): put('stride', 'stride', v, conv(stride=v))
for v in ((2, 2), (3, 3)): put('stride1x1', 'stride', v, conv(k=[1, 1], stride=v))
for v in ('valid', 'na', 'mirror_reflect', 'mirror_symmetric', 'same_caffe'): put('pad', 'pad', v, conv(pad=v))
for v in ('all:0', 'all:1', 'all:-1', 'all:1000', 'all:0x7fffffff', 'all:-0x80000000', 'one:0:1000:0', 'one:1:1000:0',
          'one:31:1000:0', 'count:0', 'random:7'):
    put('bias', 'bias', v, conv(bias=v))
for v in ('all:0', 'all:1', 'all:2', 'all:127', 'all:128', 'all:129', 'all:254', 'all:255', 'count:0', 'count:8', 'random:7'):
    put('weights', 'weights', v, conv(weights=v, bias='all:0'))
# index = ((y * 3 + x) * 32 + in) * 32 + out; zero point of -1..1 is 128 or 127
for v in (0, 1, 2, 7, 8, 15, 16, 31, 32, 64, 256, 512, 992, 1023, 1024, 2048, 3072, 4096, 6144, 9215):
    put('weight1', 'weights', 'one:%d:255:0' % v, conv(weights='one:%d:255:0' % v, bias='all:0'))
for v in (0, 1, 32, 1024, 3072, 9215): put('weight1z', 'weights', 'one:%d:255:128' % v, conv(weights='one:%d:255:128' % v, bias='all:0'))
# the smallest one, where every weight can be followed by hand
for w in ('all:0', 'all:1', 'all:255', 'count:0', 'one:0:1:0', 'one:1:1:0', 'one:2:1:0'):
    put('tiny1x1', 'weights', w, conv(inp=(1, 1, 1), out=4, k=[1, 1], weights=w, bias='all:0'))
for v in ([0, .5], [0, 2], [0, 6], [0, 255], [-1, 1], [-1, 0], [-.5, 1.5], [-.1, .9], [0, 1.01], [-128, 127], [1, 2]):
    put('inrange', 'input range', v, conv(in_range=v))
for v in ([-.5, .5], [-2, 2], [0, 1], [-1, 0], [-1, .5], [-.25, 1], [-128, 127], [0, 255], [-1, 1.01], [-.01, .01]):
    put('wrange', 'weight range', v, conv(w_range=v))
for v in ([-.5, .5], [-2, 2], [-.0001, .0001], [-100, 100], [0, 1]): put('brange', 'bias range', v, conv(b_range=v))
for v in ([-1, 1], [-2, 2], [-8, 8], [-100, 100], [-.1, .1], [0, 1], [0, 6], [0, 4], [-6, 0], [-1, 6], [0, .01], [-4, 4.03], [-3.9, 4]):
    put('outrange', 'output range', v, conv(out_range=v))
dw = lambda **k: one(**{'op': 'dwconv', **k})
put('dw', None, None, dw())
for v in ((4, 8, 32), (16, 8, 32), (8, 16, 32), (8, 8, 1), (8, 8, 8), (8, 8, 16), (8, 8, 33), (8, 8, 64), (8, 8, 128)): put('dw', 'input', v, dw(inp=v))
for v in ((1, 1), (5, 5), (7, 7), (2, 2), (1, 3), (3, 1)): put('dw', 'kernel', v, dw(k=v))
for v in ((2, 2), (1, 2), (3, 3)): put('dw', 'stride', v, dw(stride=v))
put('dw', 'pad', 'valid', dw(pad='valid')); put('dw', 'mult', 2, dw(mult=2))
for v in ('all:0', 'all:1', 'all:255', 'count:0', 'one:0:255:0', 'one:1:255:0', 'one:32:255:0', 'one:96:255:0', 'one:287:255:0'):
    put('dw', 'weights', v, dw(weights=v, bias='all:0'))
for v in ('all:0', 'one:0:1000:0', 'count:0'): put('dw', 'bias', v, dw(bias=v))
for v in ([-1, 1], [0, 6]): put('dw', 'output range', v, dw(out_range=v))
for op in ('maxpool', 'avgpool'):
    p = lambda **k: one(op=op, **k)
    put(op, None, None, p())
    for v in ((4, 8, 32), (16, 8, 32), (8, 16, 32), (7, 8, 32), (8, 7, 32), (8, 8, 1), (8, 8, 16), (8, 8, 33), (8, 8, 64)): put(op, 'input', v, p(inp=v))
    for v in ((1, 1), (3, 3), (4, 4), (5, 5), (7, 7), (8, 8), (2, 1), (1, 2)): put(op, 'kernel', v, p(k=v))
    for v in ((1, 1), (1, 2), (2, 1), (3, 3), (4, 4)): put(op, 'stride', v, p(stride=v))
    for v in ('valid', 'na'): put(op, 'pad', v, p(pad=v))
    put(op, 'input range', [-1, 1], p(in_range=[-1, 1]))
def two(op, a=(8, 8, 32), b=(8, 8, 32), ra=(0, 1), rb=(0, 1), src=(0, 1), **l):
    return {'inputs': [list(a), list(b)][:max(src) + 1], 'in_ranges': {'0': list(ra), '1': list(rb)}, 'layers': [{'op': op, 'from': list(src), **l}]}
for op, x in (('add', {}), ('add', {'out_range': [0, 2]}), ('concat', {})):
    g = op + ('r' if x else '')
    put(g, None, None, two(op, **x))
    put(g, 'same input twice', None, two(op, src=(0, 0), **x))
    for v in ((4, 8, 32), (8, 16, 32), (8, 8, 16), (8, 8, 64)): put(g, 'both inputs', v, two(op, v, v, **x))
    for v in ([0, 2], [-1, 1], [0, .5]): put(g, 'second range', v, two(op, rb=v, **x))
for v in ((8, 8, 16), (8, 8, 64)): put('concat', 'second input', v, two('concat', b=v))
for v in (1, 2): put('concat', 'axis', v, two('concat', axis=v))
for v in ([0, 1], [0, 4], [-1, 3], [-2, 2]): put('addr', 'output range', v, two('add', out_range=v))
# Other operations, once each. The arguments are written from memory of the public hexagon_nn
# operation list. So "refused" can also mean that the arguments are wrong.
i32 = lambda *v: {'shape': [1, 1, 1, len(v)], 'i32': list(v)}
u8 = lambda *s: {'shape': list(s), 'u8': 'random:5'}
bias, stride = {'shape': [1, 1, 1, 32], 'i32': 'random:6'}, {'window': [1, 1]}
R = ['x', 'lo', 'hi']; W = [-1.0, 1.0]; O = [-4.0, 4.0]; same = [8, 8, 32]
for op, shape, args, n_in, pad in (
        ('QuantizedRelu_8', same, R, 1, 'na'), ('QuantizedReluX_8', same, R + [6.0], 1, 'na'), ('QuantizedClamp_8', same, R + [0.25, 0.75], 1, 'na'),
        ('QuantizedSigmoid_8', same, R, 1, 'na'), ('QuantizedTanh_8', same, R, 1, 'na'), ('QuantizedSoftmax_8', same, R + [1.0], 1, 'na'),
        ('QuantizedHardSwish_8', same, R, 1, 'na'), ('QuantizedSwish_8', same, R, 1, 'na'), ('QuantizedPRelu_8', same, R + [0.25], 1, 'na'),
        ('QuantizedL2Pool_8', [4, 4, 32], R + [{'window': [2, 2]}] * 2, 1, 'same'), ('QuantizedLRN_8', same, R + [{'shape': [1, 1, 1, 5], 'f32': [1]}, 1.0, 0.1, 0.5], 1, 'na'),
        ('QuantizedMul_8x8to8', same, ['x', 't1', 'lo', 'hi', 'lo', 'hi', 0.0, 1.0], 2, 'na'), ('QuantizedSub_8p8to8', same, ['x', 't1', 'lo', 'hi', 'lo', 'hi'], 2, 'na'),
        ('QuantizedMaximum_8', same, ['x', 't1', 'lo', 'hi', 'lo', 'hi'], 2, 'na'), ('QuantizedMinimum_8', same, ['x', 't1', 'lo', 'hi', 'lo', 'hi'], 2, 'na'),
        ('QuantizedResizeBilinear_8', [16, 16, 32], ['x', i32(16, 16), 'lo', 'hi'], 1, 'na'), ('ResizeNearestNeighbor_8', [16, 16, 32], ['x', i32(16, 16), 'lo', 'hi'], 1, 'na'),
        ('DepthToSpace_8', [16, 16, 8], ['x', i32(2), 'lo', 'hi'], 1, 'na'), ('SpaceToDepth_8', [4, 4, 128], ['x', i32(2), 'lo', 'hi'], 1, 'na'),
        ('QuantizedReshape', [4, 16, 32], ['x', i32(1, 4, 16, 32), 'lo', 'hi'], 1, 'na'), ('QuantizedFlatten', [1, 1, 2048], R, 1, 'na'),
        ('QuantizedPad_8', [10, 10, 32], R + [{'shape': [1, 1, 4, 2], 'i32': [0, 0, 1, 1, 1, 1, 0, 0]}], 1, 'na'),
        ('QuantizedSlice_8', [4, 4, 32], ['x', i32(0, 2, 2, 0), i32(1, 4, 4, 32), 'lo', 'hi'], 1, 'na'), ('Transpose_8', [8, 32, 8], ['x', i32(0, 1, 3, 2), 'lo', 'hi'], 1, 'na'),
        ('Requantize_8to8', same, R + [0.0, 2.0], 1, 'na'), ('QuantizedChannelShuffle_8', same, [i32(4), 'x', 'lo', 'hi'], 1, 'na'),
        ('Supernode_8x8p8to8', same, ['x', u8(3, 3, 32, 32), 'lo', 'hi'] + W + [stride, u8(1, 1, 1, 32)] + W + O, 1, 'same'),
        ('QuantizedConv2d_8x8to32', same, ['x', u8(3, 3, 32, 32), 'lo', 'hi'] + W + [stride], 1, 'same'),
        ('QuantizedGroupedConv2d_8x8p32to8', same, ['x', u8(3, 3, 16, 32), 'lo', 'hi'] + W + [stride, bias] + W + [i32(2)] + O, 1, 'same'),
        ('QuantizedDilatedConv2d_8x8p32to8', same, ['x', u8(3, 3, 32, 32), 'lo', 'hi'] + W + [stride, bias] + W + O + [i32(2, 2)], 1, 'same'),
        ('QuantizedTransposeConv2d_8x8p32to8', [16, 16, 32], ['x', u8(2, 2, 32, 32), 'lo', 'hi'] + W + [{'shape': [1, 1, 2, 2], 'i32': 'all:0'}, {'window': [2, 2]}, bias] + W + O, 1, 'na'),
        ('SuperFC_8x8p32to8', [1, 1, 32], ['x', u8(1, 1, 2048, 32), 'lo', 'hi'] + W + [bias] + W + O, 1, 'na'),
        ('Supernode_8x8p32to8_ref', same, ['x', u8(3, 3, 32, 32), 'lo', 'hi'] + W + [stride, bias] + W + O, 1, 'same')):
    put('op', 'operation', op, {'inputs': [same] * n_in, 'layers': [{'op': op, 'from': list(range(n_in)), 'shape': shape, 'args': args, 'pad': pad}]})
# chains: every pair of layers
kinds = {'conv': {'op': 'conv', 'out': 32}, 'conv1': {'op': 'conv', 'out': 32, 'k': [1, 1]}, 'dw': {'op': 'dwconv'},
         'max': {'op': 'maxpool'}, 'avg': {'op': 'avgpool'}}
for a in kinds:
    for b in kinds:
        put('chain2', 'layers', [a, b], {'inputs': [[8, 8, 32]], 'layers': [dict(kinds[a]), dict(kinds[b])]})
c = {'op': 'conv', 'out': 32}
for op in ('add', 'concat'):
    put('branch', 'layers', 'input, conv + ' + op, {'inputs': [[8, 8, 32]], 'layers': [c, {'op': op, 'from': [0, 1], **({'out_range': [-4, 5]} if op == 'add' else {})}]})
    put('branch', 'layers', 'conv, conv(conv) + ' + op, {'inputs': [[8, 8, 32]], 'layers': [c, c, {'op': op, 'from': [1, 2], **({'out_range': [-8, 8]} if op == 'add' else {})}]})
    put('branch', 'layers', 'conv, conv of input + ' + op + ' + conv', {'inputs': [[8, 8, 32]], 'layers': [c, {**c, 'from': [0]}, {'op': op, 'from': [1, 2], **({'out_range': [-8, 8]} if op == 'add' else {})}, c]})
for v in range(3, 7): put('chainN', 'number of convolutions', v, {'inputs': [[8, 8, 32]], 'layers': [c] * v})
