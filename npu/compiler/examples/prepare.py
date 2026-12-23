#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Turn samples of ../tools/hta/htasample.py into graphs for the compiler.

usage: prepare.py CORPUSDIR OUTDIR

Reads only the descriptions of our own networks and the lists of addresses and
patches in result.json, never the network itself. compare.rs does the rest.
"""
import json, os, struct, sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '../../tools/hta'))
sys.dont_write_bytecode = True
from htasample import values


def text(r):
    return ','.join(repr(float(x)) for x in r)


def convert(src, dst):
    s = json.load(open(src + '/spec.json'))
    r = json.load(open(src + '/result.json'))
    if not r.get('load') or len(s['inputs']) != 1:
        return False
    known = {'op', 'from', 'k', 'stride', 'pad', 'out', 'mult', 'weights', 'bias', 'w_range', 'b_range', 'out_range'}
    h, w, d = s['inputs'][0]
    rng = s.get('in_ranges', {}).get('0', s.get('in_range', [0, 1]))
    out, files = ['input size=%d,%d,%d range=%s' % (h, w, d, text(rng))], {}
    for i, l in enumerate(s['layers']):
        op = l['op']
        pool = op == 'maxpool'
        if op not in ('conv', 'dwconv', 'maxpool') or set(l) - known or l.get('mult', 1) != 1 \
                or l.get('from', [i]) not in ([i], i) or l.get('pad', 'same') not in ('same', 'valid'):
            return False
        k = l.get('k', [2, 2] if pool else [3, 3])
        st = l.get('stride', [2, 2] if pool else [1, 1])
        line = 'kernel=%d,%d stride=%d,%d padding=%s' % (*k, *st, l.get('pad', 'same'))
        if not pool:
            o = l.get('out', d) if op == 'conv' else d
            n = k[0] * k[1] * d * (o if op == 'conv' else 1)
            files['w%d' % i] = bytes(values(l.get('weights', 'random:5'), n))
            files['b%d' % i] = struct.pack('<%di' % o, *values(l.get('bias', 'random:6'), o, 32))
            line += ' weights=w%d bias=b%d weight_range=%s bias_range=%s out_range=%s' % (
                i, i, text(l.get('w_range', [-1, 1])), text(l.get('b_range', [-1, 1])),
                text(l.get('out_range', [-4, 4])))
            if op == 'conv':
                line += ' channels=%d' % o
            d = o
        out.append({'conv': 'conv', 'dwconv': 'depthwise', 'maxpool': 'maxpool'}[op] + ' ' + line)
    os.makedirs(dst, exist_ok=True)
    for n, b in files.items():
        open(dst + '/' + n, 'wb').write(b)
    open(dst + '/graph.txt', 'w').write('\n'.join(out) + '\n')
    l = r['load']
    t = ['network %s/network.bin' % os.path.abspath(src),
         'load %d %d %d %d' % (l['iova'], l['size'], l['first'], l['layers'])]
    for b in r['buffers']:
        if b.get('blob'):
            t.append('buffer %d %d %s/blob-1-%s.bin' % (b['iova'], b['size'], os.path.abspath(src), b['blob'][0]))
    for p in r['load_patches']:
        t.append('patch %d %d %d %d %d %d' % tuple(p[k] for k in ('value', 'chunk', 'isize', 'vbits', 'shift', 'loc')))
    open(dst + '/sample.txt', 'w').write('\n'.join(t) + '\n')
    return True


if __name__ == '__main__':
    n = 0
    for name in sorted(os.listdir(sys.argv[1])):
        src = os.path.join(sys.argv[1], name)
        if os.path.exists(src + '/spec.json') and os.path.exists(src + '/result.json'):
            n += convert(src, os.path.join(sys.argv[2], name))
    print(n, 'samples with supported operations')
