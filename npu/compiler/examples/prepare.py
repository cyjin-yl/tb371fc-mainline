#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Turn samples of ../tools/hta/htasample.py into graphs for the compiler.

usage: prepare.py CORPUSDIR OUTDIR

Reads only the descriptions of our own networks and the lists of addresses and
patches in result.json, never the network itself. compare.rs does the rest.
"""
import collections, json, os, struct, sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '../../tools/hta'))
sys.dont_write_bytecode = True
from htasample import values


def text(r):
    return ','.join(repr(float(x)) for x in r)


NAMES = {'conv': 'conv', 'dwconv': 'depthwise', 'maxpool': 'maxpool', 'avgpool': 'avgpool',
         'add': 'add', 'concat': 'concat'}
KNOWN = {'op', 'from', 'k', 'stride', 'pad', 'out', 'mult', 'weights', 'bias', 'w_range', 'b_range', 'out_range'}


def convert(src, dst):
    """None if it worked, else why not."""
    s = json.load(open(src + '/spec.json'))
    r = json.load(open(src + '/result.json'))
    if not r.get('load'):
        return 'no network'
    out, files, depths = [], {}, []
    for i, (h, w, d) in enumerate(s['inputs']):
        rng = s.get('in_ranges', {}).get(str(i), s.get('in_range', [0, 1]))
        out.append('input name=t%d size=%d,%d,%d range=%s' % (i, h, w, d, text(rng)))
        depths.append(d)
    for i, l in enumerate(s['layers']):
        op = l['op']
        if op not in NAMES:
            return 'operation ' + op
        if set(l) - KNOWN:
            return 'fields of %s: %s' % (op, ' '.join(sorted(set(l) - KNOWN)))
        if l.get('mult', 1) != 1:
            return 'depth multiplier'
        # Not applicable: like valid, see the format page.
        if l.get('pad') == 'na':
            l['pad'] = 'valid'
        if l.get('pad', 'same') not in ('same', 'valid'):
            return 'padding %s' % l['pad']
        # Tensors have numbers: first the inputs, then the results of the layers.
        source = l.get('from', [len(depths) - 1])
        source = source if isinstance(source, list) else [source]
        line = 'name=t%d from=%s' % (len(depths), ','.join('t%d' % t for t in source))
        d = depths[source[0]]
        weights = op in ('conv', 'dwconv')
        if op == 'concat':
            d = sum(depths[t] for t in source)
        elif op == 'add':
            if 'out_range' not in l:
                return 'add without a range'
            line += ' out_range=' + text(l['out_range'])
        else:
            k = l.get('k', [3, 3] if weights else [2, 2])
            st = l.get('stride', [1, 1] if weights else [2, 2])
            line += ' kernel=%d,%d stride=%d,%d padding=%s' % (*k, *st, l.get('pad', 'same'))
        if weights:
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
        depths.append(d)
        out.append(NAMES[op] + ' ' + line)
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


if __name__ == '__main__':
    n, skipped = 0, collections.Counter()
    for name in sorted(os.listdir(sys.argv[1])):
        src = os.path.join(sys.argv[1], name)
        if os.path.exists(src + '/spec.json') and os.path.exists(src + '/result.json'):
            why = convert(src, os.path.join(sys.argv[2], name))
            n += why is None
            skipped.update([why] if why else [])
    print(n, 'samples with supported operations')
    for why, count in skipped.most_common():
        print(count, 'skipped:', why)
