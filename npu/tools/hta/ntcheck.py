#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Compare networks made by ntformat.py with samples of htasample.py, byte for byte.

ntcheck.py CORPUS [-v]    CORPUS is a directory with index.jsonl, made by "htasample.py -c"

Free decisions of the stock compiler (schedule, number of output tiles, buffers, order of the
relocation records, place of intermediate tensors) are read from the sample first. The result
says how many samples also match with the decisions that ntformat.py makes by itself."""
import json, struct, sys
from collections import Counter
import ntformat as nf

def words(b): return struct.unpack('<%dI' % (len(b) // 4), b[:len(b) // 4 * 4])

def parse(net):
    """layers [(instruction count, {channel: block words}, {channel: offset of block})], relocation records"""
    c = words(net[64:64 + words(net[:64])[5]]); n, at = c[3] >> 16, 16; layers = []
    for i in range(n):
        size = c[at]; code = [c[j:j + 4] for j in range(at + 12, at + size // 4, 4)]
        layers.append([next(k for k, x in enumerate(code) if x[3] == 0x40000000) + 1, {}, {}]); at += size // 4
    p = c[8] // 4; cur = -1
    for _ in range(c[7] >> 16):
        x = c[p]; p += 1
        if x == 0x480: cur += 1
        if x & 0xffff in (0x801, 0x803):
            if x & 2:
                o = c[6] + c[p]; layers[cur][1][x >> 16] = c[o // 4:(o + c[o // 4]) // 4]; layers[cur][2][x >> 16] = o
            p += 1
    recs = []; o = words(net[:64])[10]
    for i in range(words(net[:64])[8]):
        size, _, _, k = struct.unpack_from('<HHIH', net, o)
        recs.append([struct.unpack_from('<II', net, o + 20 + 18 * j) for j in range(k)]); o += size
    return layers, recs

def decisions(spec, net):
    """what the sample chose, in the form that ntformat.network() takes"""
    for l in spec['layers']:
        if l['op'] not in nf.OPS: raise nf.Unsupported('operation ' + l['op'])
    layers, recs = parse(net); ch = []
    where = {}; todo = list(enumerate(spec['layers'])); mine = []; k = 0
    for j, l in todo:               # one layer of the file for each operation, or two
        two = l['op'] == 'conv' and k + 1 < len(layers) and layers[k][0] == 33
        mine.append((j, l, k, two)); k += 1 + two
    if k != len(layers) and not (layers[0][0] == 33 and layers[1][0] == 33): raise nf.Unsupported('one operation became several layers')
    for _, l, i, two in mine:
        n, b, at = layers[i]
        if two:
            if layers[i + 1][0] != 22: raise nf.Unsupported('16 bit values between two operations')
            if layers[i + 1][1][1][20]: raise nf.Unsupported('the pass that packs has parts in x')
            planar(l, b, layers[i + 1][1], ch)
            for b, at in ((x[1], x[2]) for x in layers[i:i + 2]):
                for c, o in at.items():
                    first = b is layers[0][1]; last = b is layers[-1][1]
                    where[o + 16] = 'const' if c in (0, 2) else 'in' if c == 1 and first else 'out' if c == 5 and last else 'inter'
            continue
        inp = b[0 if n == 35 else 1 if l['op'] in ('dwconv', 'maxpool', 'avgpool') else 2]
        if len(inp) < 35: raise nf.Unsupported('other input block')
        if inp[20] != b[5][14]: raise nf.Unsupported('parts in x differ')
        if l['op'] == 'conv':
            S = {39: 'C', 54: 'A', 57: 'B', 42: 'D'}.get(n)
            if not S: raise nf.Unsupported('unknown schedule %d' % n)
            w = b[0 if S in 'BD' else 1]; g = 1 + (inp[2] >> 29 & 1); gr = ((inp[2] >> 20 & 0x7f) + 1) // 2
            kh = l.get('k', [3, 3])[0]; Dn = nf.up(depth(spec, _), 32) // g
            q = gr // g if S in 'BD' else Dn
            ch.append(dict(schedule=S, g=g, nt=w[22] + 1, q=q, r=kh * Dn // q // (w[18] + 1) if S == 'B' else kh,
                           yt=(b[5][15] & 0xffff) + 1, ow=b[5][11], nx=b[5][14] + 1, nin=inp[29] + 1, nw=w[29] + 1, nout=b[5][19] + 1))
        else: ch.append(dict(ow=b[5][11], nx=b[5][14] + 1, nout=b[5][19] + 1, yt=(b[5][15] & 0xffff) + 1))
        for c, o in at.items():
            where[o + 16] = 'in' if b[c] is inp and i == 0 else 'out' if c == 5 and i == len(layers) - 1 else 'inter' if b[c] is inp or c == 5 else 'const'
    order = [where[r[0][0]] for r in recs][1:]
    inter = next((dict(r) for r in recs if where[r[0][0]] == 'inter'), {})
    mids = [inter[layers[i][2][5] + 16] for i in range(len(layers) - 1)]
    return ch, order, mids

def planar(l, b, c, ch):
    """decisions of a convolution with few channels, from the blocks of its two layers"""
    i, o = b[1], b[5]; same = l.get('pad', 'same') == 'same'
    x = dict(schedule='planar', yt=(o[15] & 0xffff) + 1, nx=o[14] + 1, ox=o[9] // o[11], nin=(i[29] & 0xffff) + 1, nout=o[19] + 1,
             yt2=(c[5][15] & 0xffff) + 1, nin2=c[1][29] + 1, nout2=c[5][19] + 1, ow=c[5][11])
    if i[24] or i[25]: x['shift'] = True
    ch.append(x)

def depth(spec, i):
    d = spec['inputs'][0][2]
    for l in spec['layers'][:i]: d = l.get('out', d) if l['op'] == 'conv' else d
    return d

def compare(spec, net, consts, load, patches):
    """-> dict with the bytes compared and wrong, or raises Unsupported"""
    net = net[:words(net[:64])[7]]
    ch, order, mids = decisions(spec, net)
    mine, c, info = nf.network(spec, ch, order=order, inter=mids)
    # the sample has the constants (and intermediate) addresses filled in: do the same
    a = bytearray(mine); u = info['use']
    for k in ('const', 'inter'):
        if u[k]:
            loc, v = u[k][0]; base = struct.unpack_from('<I', net, 64 + loc)[0] - v & 0xffffffff
            if base & 0xfff: base = 1           # must be the start of a mapping
            for loc, v in u[k]: struct.pack_into('<I', a, 64 + loc, base + v & 0xffffffff)
    r = dict(bytes=max(len(net), len(a)), at=[i for i in range(max(len(net), len(a))) if i >= len(net) or i >= len(a) or net[i] != a[i]])
    r['wrong'] = len(r['at']); r['cbytes'] = len(c)
    r['cwrong'] = sum(x != y for x, y in zip(c.ljust(len(consts or b''), b'\0'), (consts or b'').ljust(len(c), b'\0')))
    # arguments of the load call
    if load:
        want = sorted([u['in'][0][0], u['out'][0][0]])
        r['load'] = load['flags'] == 44 and load['first'] == 64 + words(net[:64])[5] and load['layers'] == len(info['layers']) and \
            sorted(p['loc'] for p in patches[:-1]) == want and patches[-1]['value'] == load['iova'] + load['size'] and patches[-1]['chunk'] == load['size']
    try: d = nf.network(spec, order=order, inter=mids)[0]; r['own'] = d == mine
    except (nf.Unsupported, struct.error): r['own'] = False
    return r

def corpus(d):
    for l in open(d + '/index.jsonl'):
        x = json.loads(l); r = x['result']
        if r.get('prepare') != 0: continue
        get = lambda b: open('%s/%s/blob-1-%d.bin' % (d, x['name'], b['blob'][0]), 'rb').read()
        net = consts = None
        for b in r['buffers']:
            if b['iova'] == r['load']['iova']: net = get(b)
        if len(r['buffers']) > 2 or any(l['op'] != 'maxpool' for l in x['spec']['layers']): consts = get(r['buffers'][1])
        yield x['name'], x['spec'], net, consts, r['load'], r['load_patches']

def report(samples, verbose=False):
    t = {}
    for name, spec, net, consts, load, patches in samples:
        ops = [l['op'] for l in spec['layers']]
        k = ops[0] if len(ops) == 1 else 'chain'
        if k == 'conv' and list(spec['layers'][0].get('k', [3, 3])) == [1, 1]: k = 'conv 1x1'
        s = t.setdefault(k, Counter())
        try: r = compare(spec, net, consts, load, patches)
        except nf.Unsupported as e: s['not covered'] += 1; s['- ' + str(e)] += 1; continue
        s['samples'] += 1; s['exact'] += not r['wrong']; s['bytes'] += r['bytes']; s['wrong'] += r['wrong']
        s['const exact'] += not r['cwrong']; s['cbytes'] += r['cbytes']; s['cwrong'] += r['cwrong']; s['load ok'] += r.get('load', 0); s['own choice'] += r['own'] and not r['wrong']
        if verbose and (r['wrong'] or r['cwrong'] or not r.get('load', 1)):
            print(name, json.dumps(spec), 'load', r.get('load'), 'constants', r['cwrong'], 'network', [hex(i) for i in r['at'][:12]])
    for k, s in sorted(t.items()):
        n = s['samples']
        print('%-9s covered %d, networks exact %d (bytes %.4f%%), constants exact %d, load call %d, exact with own decisions %d' %
              (k, n, s['exact'], 100 - 100 * s['wrong'] / max(1, s['bytes']), s['const exact'], s['load ok'], s['own choice']))
        if s['not covered']: print('          not covered %d:' % s['not covered'], ', '.join('%s %d' % (a[2:], b) for a, b in s.items() if a[:2] == '- '))
    return t

if __name__ == '__main__':
    if len(sys.argv) < 2: sys.exit(__doc__)
    report(corpus(sys.argv[1]), '-v' in sys.argv)
