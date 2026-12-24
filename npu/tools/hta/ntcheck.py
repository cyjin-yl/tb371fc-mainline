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

def chunks(net):
    """[(place in the file, words)]"""
    h = words(net[:64]); at = 64; out = []
    while at:
        after = words(net[at:at + 64])[1]; out.append((at, words(net[at:after or h[10]]))); at = after
    return out

def parse(net):
    """layers [(instruction count, {channel: block words}, {channel: place of the block in the file})], relocation records"""
    layers = []; begin = chunks(net)
    for base, c in begin:
        cur = len(layers) - 1; at = 16
        for i in range(c[3] >> 16):
            size = c[at]; code = [c[j:j + 4] for j in range(at + 12, at + size // 4, 4)]
            layers.append([next(k for k, x in enumerate(code) if x[3] == 0x40000000) + 1, {}, {}]); at += size // 4
        p = c[8] // 4
        for _ in range(c[7] >> 16):
            x = c[p]; p += 1
            if x == 0x480: cur += 1
            if x & 0xffff in (0x801, 0x803):
                if x & 2:
                    o = c[6] + c[p]; layers[cur][1][x >> 16] = c[o // 4:(o + c[o // 4]) // 4]; layers[cur][2][x >> 16] = base + o
                p += 1
    recs = []; o = words(net[:64])[10]
    for i in range(words(net[:64])[8]):
        size, _, _, k = struct.unpack_from('<HHIH', net, o); recs.append([])
        for j in range(k):
            n, _, _, _, loc, v = struct.unpack_from('<IHHHII', net, o + 10 + 18 * j); recs[-1].append((begin[n - 1][0] + loc, v))
        o += size
    return layers, recs

def decisions(spec, net):
    """what the sample chose, in the form that ntformat.network() takes"""
    for l in spec['layers']:
        if l['op'] not in nf.OPS: raise nf.Unsupported('operation ' + l['op'])
    layers, recs = parse(net); ch = []; ni = len(spec['inputs'])
    place = {a: (j, v) for j, r in enumerate(recs) for a, v in r}         # block address -> (record, value)
    spot = lambda i, c: place[layers[i][2][c] + 16]
    wide = {}; mine = []; k = 0; T = [None] * ni        # T: where the tensors are (None: network input)
    pooled = lambda i, o: dict(ow=o[11], nx=o[14] + 1, nout=o[19] + 1, yt=(o[15] & 0xffff) + 1)
    for j, l in enumerate(spec['layers']):               # one layer of the file for each operation, or more
        src = l.get('from', [len(T) - 1 if j else 0])
        if l['op'] in ('add', 'concat'):
            copies = []; at = []
            for s in src:
                n, b, _ = layers[k]; copied = n == 22 and (T[s] is None or T[s] == spot(k, 1) and (l['op'] == 'add' or b[5][9] != b[5][11] * (b[5][12] + 1)))
                if T[s] is None and not copied: raise nf.Unsupported('no copy of an input')
                copies.append(pooled(k, b[5]) if copied else None); at.append(k); k += copied
            c = dict(copies=copies)
            if l['op'] == 'add':
                n, b, _ = layers[k]
                if n != 24: raise nf.Unsupported('other form of add')
                a = b[1][17]
                begin = [T[s] if q is None else spot(i, 5) for s, q, i in zip(src, copies, at)]; first = begin[1][1] < begin[0][1]
                c.update(first=int(first), a=a, gap=b[1][15], nin=b[1][29] + 1, nout=b[5][19] + 1, e=(code(net, k)[10][3] & 0x3ffff) >> 6, at=spot(k, 0)[1]); T.append(spot(k, 5)); k += 1
            elif any(depth(spec, j, s) % 32 for s in src[:-1]):
                mine.append((j, dict(op='conv', k=[1, 1]), k, False)); T.append(spot(k, 5)); k += 1
            elif j == len(spec['layers']) - 1:
                c.update(pooled(k, layers[k][1][5])); k += 1
            else: T.append(spot(k, 1 if layers[k][0] in (22, 26, 33) else 0 if layers[k][0] == 35 else 2))
            ch.append(c)
            if k > len(layers): raise nf.Unsupported('operations became one layer')
            continue
        if k >= len(layers): raise nf.Unsupported('operations became one layer')
        few = l['op'] == 'conv' and layers[k][0] == 33         # its results have 16 bits; is the next layer the one that packs?
        two = few and k + 1 < len(layers) and layers[k + 1][0] == 22 and all(layers[k + 1][1][1][i] == layers[k + 1][1][5][j2] for i, j2 in ((19, 10), (21, 15)))
        ch.append(None); mine.append((j, l, k, few)); k += 1 + two; wide[j] = few and not two; T.append(spot(k - 1, 5))
    if k != len(layers): raise nf.Unsupported('one operation became several layers')
    for _, l, i, two in mine:
        n, b, at = layers[i]
        if two:
            ch[_] = planar(l, b, None if wide[_] else layers[i + 1][1]); continue
        inp = b[0 if n == 35 else 1 if l['op'] in ('dwconv', 'maxpool', 'avgpool') else 2]
        if len(inp) < 35 and not wide.get(_ - 1): raise nf.Unsupported('other input block')
        if inp[20] != b[5][14]: raise nf.Unsupported('parts in x differ')
        if l['op'] == 'conv':
            S = {39: 'C', 54: 'A', 57: 'B', 42: 'D'}.get(n)
            if not S: raise nf.Unsupported('unknown schedule %d' % n)
            w = b[0 if S in 'BD' else 1]; g = 1 + (inp[2] >> 29 & 1); gr = ((inp[2] >> 20 & 0x7f) + 1) // 2
            kh = l.get('k', [3, 3])[0]; joint = spec['layers'][_]; Dn = (sum(nf.up(depth(spec, _, s), 32) for s in joint.get('from', [0])) if joint['op'] == 'concat' else nf.up(depth(spec, _), 32)) // g
            q = gr // g if S in 'BD' else Dn
            x = (dict(schedule=S, g=g, nt=w[22] + 1, q=q, r=kh * Dn // q // (w[18] + 1) if S == 'B' else kh,
                           yt=(b[5][15] & 0xffff) + 1, ow=b[5][11], nx=b[5][14] + 1, nin=inp[29] + 1, nw=w[29] + 1, nout=b[5][19] + 1))
            if joint['op'] == 'concat': ch[_]['pack'] = x
            else: ch[_] = x
        else:
            ch[_] = pooled(i, b[5])
            if l['op'] == 'dwconv' and not wide.get(_ - 1): ch[_]['e'] = 1 + (inp[2] >> 19 & 1)
            if n == 26 and ch[_]['yt'] <= l.get('k', [2, 2])[0]: ch[_]['again'] = code(net, i)[3][3] & 0x3fff0 != 0
    # which record is for which tensor
    kind = {}
    for i, (n, b, at) in enumerate(layers):
        for c, o in at.items():
            isin = c == (0 if n == 35 else 2 if n in (39, 54, 57, 42) else 1)
            kind.setdefault(place[o + 16][0], set()).add('out' if c == 5 else 'in' if isin else 'const')
    order = []; seen = 0
    for j in range(len(recs)):
        if kind[j] == {'in'}: order.append('in%d' % seen); seen += 1
        else: order.append('inter' if len(kind[j]) == 2 else next(iter(kind[j])))
    info = nf.network(spec, ch, values=lambda w, n, bits=8: [0] * n, order=order, cuts=cuts(net))[2]
    if seen != ni: raise nf.Unsupported('unused input')
    mids = [place[loc][1] - o for loc, o in info['first'] if loc in place]
    return ch, order, mids if len(mids) == len(info['first']) else None

def code(net, k):
    """instructions of layer k"""
    for _, c in chunks(net):
        if k < c[3] >> 16: break
        k -= c[3] >> 16
    at = 16
    for _ in range(k): at += c[at] // 4
    return [c[j:j + 4] for j in range(at + 12, at + c[at] // 4, 4)]

def cuts(net): return [c[3] >> 16 for _, c in chunks(net)]

def planar(l, b, c):
    """decisions of a convolution with few channels, from the blocks of its two layers"""
    i, o = b[1], b[5]; same = l.get('pad', 'same') == 'same'
    x = dict(schedule='planar', yt=(o[15] & 0xffff) + 1, nx=o[14] + 1, ox=o[9] // o[11], nin=(i[29] & 0xffff) + 1, nout=o[19] + 1,
             **(dict(yt2=(c[5][15] & 0xffff) + 1, ow=c[5][11], nx2=c[5][14] + 1) if c else dict(wide=True)))
    if i[24] or i[25]: x['shift'] = True
    return x

def depth(spec, i, t=None):
    """channels that operation i reads, or those of tensor t"""
    T = [s[2] for s in spec['inputs']]; n = len(T)
    for k, l in enumerate(spec['layers'][:i + 1]):
        d = [T[a] for a in l.get('from', [len(T) - 1 if k else 0])]
        T.append(l['out'] if l['op'] == 'conv' else sum(d) if l['op'] == 'concat' else d[0])
    return d[0] if t is None else T[t]

def compare(spec, net, consts, load, patches):
    """-> dict with the bytes compared and wrong, or raises Unsupported"""
    net = net[:words(net[:64])[7]]
    ch, order, mids = decisions(spec, net)
    for c in ch:        # the weights of an add are a free decision too
        if c and 'at' in c and consts: v = struct.unpack_from('<64h', consts, c['at']); c['w'] = v[0], v[32]
    mine, c, info = nf.network(spec, ch, order=order, inter=mids, cuts=cuts(net))
    # the sample has the constants (and intermediate) addresses filled in: do the same
    a = bytearray(mine); u = info['use']
    for k in ('const', 'inter'):
        if u[k]:
            loc, v = u[k][0]; base = struct.unpack_from('<I', net, loc)[0] - v & 0xffffffff
            if base & 0xfff: base = 1           # must be the start of a mapping
            for loc, v in u[k]: struct.pack_into('<I', a, loc, base + v & 0xffffffff)
    r = dict(bytes=max(len(net), len(a)), at=[i for i in range(max(len(net), len(a))) if i >= len(net) or i >= len(a) or net[i] != a[i]])
    r['wrong'] = len(r['at']); r['cbytes'] = len(c)
    r['cwrong'] = sum(x != y for x, y in zip(c.ljust(len(consts or b''), b'\0'), (consts or b'').ljust(len(c), b'\0')))
    # arguments of the load call
    if load:
        want = sorted(a for k, x in info['patches'].items() if k[:2] in ('in', 'ou') and k != 'inter' for a in x)
        r['load'] = load['flags'] == 44 and load['first'] == 64 + info['first_chunk'] and load['layers'] == len(info['layers']) and \
            sorted((p['chunk'], p['loc']) for p in patches[:-1]) == want and patches[-1]['value'] == load['iova'] + load['size'] and patches[-1]['chunk'] == load['size']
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
