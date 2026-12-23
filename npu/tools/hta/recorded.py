#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
# The four networks that ../capture/hta/record.sh recorded on stock Android, as htagen input:
#   recorded.py RECORDINGS WORKDIR
# generates them again on this system and compares every byte that goes to the NPU.
import glob, os, random, subprocess, sys
from htasample import Net, run

def conv(h, d, k):
    random.seed(5)
    g = Net(); f = g.f32
    x = g.node('INPUT', 0, [], [((1, h, h, d), 1)])
    fl = g.const((3, 3, d, k), bytes(random.randrange(256) for _ in range(9 * d * k)))
    g.const((1, 1, 1, 1), bytes(4))
    st = g.const((1, 1, 1, 1), bytes(1))
    bi = g.i32([random.randrange(-3000, 3000) for _ in range(k)])
    n = g.node('Supernode_8x8p32to8', 1, [x, fl, f(0), f(1), f(-1), f(1), st, bi, f(-1), f(1), f(-4), f(4)],
               [((1, h, h, k), 1), ((1, 1, 1, 1), 4), ((1, 1, 1, 1), 4)])
    g.node('OUTPUT', 0, [n], [])
    g.input((1, h, h, d)); g.output((1, h, h, k))
    for v in (1, 2, 1):
        random.seed(v)
        g.run([bytes(random.randrange(256) for _ in range(h * h * d))])
    return g

def chain():
    random.seed(9); h = 112; rb = random.randbytes
    g = Net(); f = g.f32; mm = [((1, 1, 1, 1), 4)] * 2
    s1 = g.const((1, 1, 1, 1), bytes(1)); s2 = g.const((1, 2, 2, 1), bytes(1)); w2 = g.const((1, 2, 2, 1), bytes(1))
    bias = lambda k: g.i32([random.randrange(-3000, 3000) for _ in range(k)])
    S, D = 'Supernode_8x8p32to8', 'DepthwiseSupernode_8x8p32to8'
    x = g.node('INPUT', 0, [], [((1, h, h, 32), 1)])
    a = g.node(S, 1, [x, g.const((3, 3, 32, 64), rb(9 * 32 * 64)), f(0), f(1), f(-1), f(1), s2, bias(64), f(-1), f(1), f(0), f(6)], [((1, 56, 56, 64), 1)] + mm)
    b = g.node(D, 1, [a, g.const((3, 3, 64, 1), rb(9 * 64)), (a[0], 1), (a[0], 2), f(-1), f(1), s1, bias(64), f(-1), f(1), f(0), f(6)], [((1, 56, 56, 64), 1)] + mm)
    c = g.node(S, 1, [b, g.const((1, 1, 64, 128), rb(64 * 128)), (b[0], 1), (b[0], 2), f(-1), f(1), s1, bias(128), f(-1), f(1), f(0), f(6)], [((1, 56, 56, 128), 1)] + mm)
    d = g.node('QuantizedMaxPool_8', 2, [c, (c[0], 1), (c[0], 2), w2, s2], [((1, 28, 28, 128), 1)] + mm)
    g.node('OUTPUT', 0, [d], [])
    g.input((1, h, h, 32)); g.output((1, 28, 28, 128))
    for v in (1, 2, 1):
        random.seed(v)
        g.run([rb(h * h * 32)])
    return g

def events(d):
    """Addresses of the buffers, and the loads and runs with all buffers before each call"""
    t = [p for p in glob.glob(d + '/trace-*.txt') if '\nload ' in open(p).read()][0]
    pid = t.split('-')[-1][:-4]
    out, bufs, iovas, blob, written = [], {}, [], {}, set()
    for l in open(t):
        k, *kv = l.split()
        v = dict(x.split('=') for x in kv if '=' in x)
        if k == 'mapbuf':
            bufs[v['buf']] = v['size'], v['iova']
            iovas.append('iova 0x' + v['iova'])
        elif k == 'snap' and v['post'] == '1':
            if blob[v['buf']] != v['blob']:     # results of the NPU, ours does not compute
                written.add(v['buf'])
        elif k == 'snap':
            blob[v['buf']] = v['blob']
            b = open('%s/blob-%s-%d.bin' % (d, pid, int(v['blob'], 16)), 'rb').read()
            out.append(('buffer', bufs[v['buf']], b) if v['buf'] not in written else ('written', bufs[v['buf']]))
        elif k in ('load', 'exec', 'lpatch', 'epatch'):
            for x in ('seq', 'fd', 'npufd', 'net', 'statsblob'):
                v.pop(x, None)
            out.append((k, v))
    return out, iovas

if __name__ == '__main__':
    rec, work = sys.argv[1:]
    bad = 0
    for name, g in (('small', conv(16, 32, 32)), ('mid', conv(56, 64, 64)), ('big', conv(64, 128, 128)), ('chain', chain())):
        d = os.path.join(work, name)
        a, iovas = events(os.path.join(rec, name))
        g.t[:0] = iovas
        r = run(g, d)
        if r['prepare'] != 0:
            print(name, 'FAILED', r); bad = 1; continue
        b = [('written', y[1]) if x[0] == 'written' and y[0] == 'buffer' else y for x, y in zip(a, events(d)[0])]
        size = sum(len(x[2]) for x in a if x[0] == 'buffer')
        if a == b:
            print(name, 'equal: %d records, %d buffers with %d bytes; %d not compared, the NPU had written them' %
                  (len(a), sum(x[0] == 'buffer' for x in a), size, sum(x[0] == 'written' for x in a)))
            continue
        bad = 1
        print(name, 'DIFFERENT', len(a), len(b))
        for i, (x, y) in enumerate(zip(a, b)):
            if x == y:
                continue
            if x[0] == y[0] == 'buffer':
                n = [j for j, (p, q) in enumerate(zip(x[2], y[2])) if p != q]
                print('  record', i, x[1], y[1], len(n), 'bytes differ, first at', [hex(j) for j in n[:8]],
                      'last', hex(n[-1]) if n else '')
            else:
                print('  record', i, x[:2], y[:2])
    sys.exit(bad)
