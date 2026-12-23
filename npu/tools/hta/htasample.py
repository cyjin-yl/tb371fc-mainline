#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Compile networks with the stock library in the sandbox of run.sh and save the result.

One sample, from a JSON description:
  htasample.py OUTDIR '{"inputs": [[8,8,32]], "layers": [{"op": "conv", "k": [3,3], "out": 32}]}'
A corpus, one description per line of a file ("name" and other keys are copied to the index):
  htasample.py -c SPECS.jsonl CORPUSDIR

See README.md for all keys and for the files of a sample.
"""
import hashlib, json, os, random, re, struct, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))

class Net:
    """Writes net.txt and data.bin"""
    def __init__(s):
        s.n, s.t, s.d = 0x1000, [], bytearray()
    def data(s, b):
        s.d += bytes(-len(s.d) % 16)
        o = len(s.d); s.d += b
        return o
    def const(s, shape, b):
        s.n += 1
        s.t.append('const %d %d %d %d %d %d %d' % (s.n, *shape, s.data(b), len(b)))
        return s.n, 0
    def f32(s, x):
        return s.const((1, 1, 1, 1), struct.pack('<f', x))
    def i32(s, v):
        return s.const((1, 1, 1, len(v)), struct.pack('<%di' % len(v), *v))
    def node(s, op, pad, ins, outs):
        s.n += 1
        w = ['node', s.n, op, pad, len(ins)] + [x for i in ins for x in i] + [len(outs)]
        s.t.append(' '.join(str(x) for x in w + [x for sh, es in outs for x in (*sh, es)]))
        return s.n, 0
    def input(s, sh): s.t.append('in %d %d %d %d' % tuple(sh))
    def output(s, sh): s.t.append('out %d %d %d %d' % tuple(sh))
    def run(s, bufs): s.t.append('run data ' + ' '.join(str(s.data(b)) for b in bufs))
    def pattern(s, n): s.t.append('run pattern %d' % n)
    def write(s, d):
        os.makedirs(d, exist_ok=True)
        open(d + '/net.txt', 'w').write('\n'.join(s.t) + '\n')
        open(d + '/data.bin', 'wb').write(s.d)

def run(net, d, level=0):
    """Compile one Net into directory d. What the library says goes to d/log.txt"""
    net.write(d)
    for f in os.listdir(d):
        if re.match(r'(blob-|trace-|out-)', f):
            os.unlink(os.path.join(d, f))
    for i in range(3):              # 124: a time-out
        p = subprocess.run([HERE + '/run.sh', d] + (['-d', str(level)] if level else []), capture_output=True, text=True, errors='replace')
        if p.returncode != 124: break
    open(d + '/log.txt', 'w').write(p.stdout + p.stderr)
    r = {'exit': p.returncode, 'prepare': None, 'refused_node': None, 'runs': []}
    for l in p.stdout.splitlines():
        w = l.split()
        if w[0] == 'prepare': r['prepare'] = int(w[1])
        elif w[0] == 'node' and w[3] != '0': r['refused_node'] = w[2] + ' ' + w[3]
        elif w[0] == 'run': r['runs'].append(int(w[2]))
    return r

def values(what, n, bits=8):
    """Contents of a weight or bias array, see README.md"""
    if isinstance(what, list):
        return [what[i % len(what)] for i in range(n)]
    k, *a = str(what).split(':')
    a = [int(x, 0) for x in a]
    if k == 'random':
        r = random.Random(a[0])
        return [r.randrange(256) if bits == 8 else r.randrange(-3000, 3000) for _ in range(n)]
    if k == 'all':
        return [a[0]] * n
    if k == 'one':          # one:INDEX:VALUE:OTHERS
        return [a[1] if i == a[0] else a[2] for i in range(n)]
    if k == 'count':        # count:SHIFT, the low byte of index >> shift
        return [i >> a[0] & (255 if bits == 8 else 0x7fffffff) for i in range(n)]
    raise SystemExit('unknown contents: %r' % (what,))

PAD = {'na': 0, 'same': 1, 'valid': 2, 'mirror_reflect': 3, 'mirror_symmetric': 4, 'same_caffe': 5}

def dim(n, k, s, pad):
    return -(-n // s) if pad == 'same' else (n - k) // s + 1

def build(spec):
    """JSON description to Net. Defaults make the smallest convolution of the corpus."""
    g = Net(); f = g.f32
    mm = [((1, 1, 1, 1), 4)] * 2
    T = []                  # tensors: (id, shape hwd, min ref, max ref)
    # one INPUT node with several outputs; the library counts INPUT nodes, not tensors
    inp = g.node('INPUT', 0, [], [((1, *sh), 1) for sh in spec['inputs']])[0]
    for i, sh in enumerate(spec['inputs']):
        lo, hi = spec.get('in_ranges', {}).get(str(i), spec.get('in_range', [0, 1]))
        T.append(((inp, i), tuple(sh), lo, hi))
        g.input((1, *sh))
    ni = len(T)
    ref = lambda v: f(v) if not isinstance(v, tuple) else v
    outs = set(range(ni, ni + len(spec['layers'])))
    for l in spec['layers']:
        op, pad = l['op'], l.get('pad', 'same')
        src = l.get('from', [len(T) - 1 if len(T) > ni else 0])
        outs -= set(src)
        ins = [T[i] for i in src]
        x, (h, w, d), lo, hi = ins[0]
        s = l.get('stride', [1, 1]); lo2, hi2 = l.get('out_range', [-4, 4])
        out = None
        if op in ('conv', 'dwconv'):
            kh, kw = l.get('k', [3, 3]); od = l.get('out', d) if op == 'conv' else d * l.get('mult', 1)
            shape = (kh, kw, d, od if op == 'conv' else l.get('mult', 1))
            wd = bytes(values(l.get('weights', 'random:5'), kh * kw * shape[2] * shape[3]))
            wlo, whi = l.get('w_range', [-1, 1]); blo, bhi = l.get('b_range', [-1, 1])
            wt = g.const(shape, wd)
            st = g.const((1, s[0], s[1], 1), bytes(1))
            bi = g.i32(values(l.get('bias', 'random:6'), od, 32))
            out = dim(h, kh, s[0], pad), dim(w, kw, s[1], pad), od
            name = 'Supernode_8x8p32to8' if op == 'conv' else 'DepthwiseSupernode_8x8p32to8'
            a = [x, wt, ref(lo), ref(hi), f(wlo), f(whi), st, bi, f(blo), f(bhi), f(lo2), f(hi2)]
        elif op in ('maxpool', 'avgpool'):
            kh, kw = l.get('k', [2, 2]); s = l.get('stride', [2, 2])
            out = dim(h, kh, s[0], pad), dim(w, kw, s[1], pad), d
            name = 'QuantizedMaxPool_8' if op == 'maxpool' else 'QuantizedAvgPool_8'
            a = [x, ref(lo), ref(hi), g.const((1, kh, kw, 1), bytes(1)), g.const((1, s[0], s[1], 1), bytes(1))]
        elif op == 'add':
            y, sh2, l2, h2 = ins[1]
            out = h, w, max(d, sh2[2]); pad = l.get('pad', 'na')
            name = 'QuantizedAdd_8p8to8'
            a = [x, y, ref(lo), ref(hi), ref(l2), ref(h2)] + ([f(lo2), f(hi2)] if 'out_range' in l else [])
        elif op == 'concat':
            ax = l.get('axis', 3); pad = l.get('pad', 'na')
            out = [h, w, d]; out[ax - 1] = sum(t[1][ax - 1] for t in ins)
            name = 'QuantizedConcat_8'
            a = [g.i32([ax])] + [t[0] for t in ins] + [ref(t[2]) for t in ins] + [ref(t[3]) for t in ins]
        else:               # any operation of the library: give inputs and outputs by hand
            name = op; out = tuple(l['shape']); a = []
            for y in l['args']:
                if y in ('x', 'lo', 'hi'): a.append(x if y == 'x' else ref(lo if y == 'lo' else hi))
                elif isinstance(y, str) and y[0] == 't': a.append(T[src[int(y[1:])]][0])
                elif isinstance(y, dict) and 'window' in y: a.append(g.const((1, *y['window'], 1), bytes(1)))
                elif isinstance(y, dict):       # {"shape": [b,h,w,d], "u8" or "i32" or "f32": contents}
                    b, h2, w2, d2 = y['shape']; m = b * h2 * w2 * d2
                    v = bytes(values(y['u8'], m)) if 'u8' in y else struct.pack('<%d%s' % (m, 'i' if 'i32' in y else 'f'), *values(y.get('i32', y.get('f32')), m, 32))
                    a.append(g.const(y['shape'], v))
                else: a.append(f(y))
        name = l.get('name', name)
        n = g.node(name, PAD[pad], a, [((1, *out), 1)] + mm)
        T.append((n, tuple(out), (n[0], 1), (n[0], 2)))
    outs = sorted(outs)
    g.node('OUTPUT', 0, [T[i][0] for i in outs], [])
    for i in outs:
        g.output((1, *T[i][1]))
    if spec.get('runs', True):
        for i in range(3): g.pattern(i)
    return g

HEX = lambda s: int(s, 16)

def summary(d):
    """trace-1.txt as a dictionary: buffers, load arguments and patches, run patches"""
    r = {'buffers': [], 'load': None, 'load_patches': [], 'exec': []}
    buf = {}
    for l in open(d + '/trace-1.txt'):
        k, *kv = l.split()
        v = {a: HEX(b) for a, b in (x.split('=') for x in kv)}
        if k == 'mapbuf':
            buf[v['buf']] = {'buf': v['buf'], 'iova': v['iova'], 'size': v['size'], 'blob': []}
            if not r['load']: r['buffers'].append(buf[v['buf']])
        elif k == 'snap' and v['blob'] not in buf[v['buf']]['blob']:
            buf[v['buf']]['blob'].append(v['blob'])
        elif k == 'load':
            r['load'] = {x: v[x] for x in ('iova', 'size', 'first', 'flags', 'prio', 'perf', 'layers')}
        elif k == 'lpatch':
            r['load_patches'].append({x: v[x] for x in ('value', 'chunk', 'isize', 'vbits', 'shift', 'loc')})
        elif k == 'exec':
            r['exec'].append([])
        elif k == 'epatch':
            b = [x for x in buf.values() if x['iova'] == v['iova']][-1]
            r['exec'][-1].append({'id': v['id'], 'iova': v['iova'], 'buf': b['buf'], 'size': b['size'], 'blobs': b['blob']})
    return r

def sample(spec, d, level=0):
    r = run(build(spec), d, level)
    json.dump(spec, open(d + '/spec.json', 'w'))
    if r['prepare'] == 0:
        r.update(summary(d))
        b = [x for x in r['buffers'] if x['iova'] == r['load']['iova']][0]
        net = open('%s/blob-1-%d.bin' % (d, b['blob'][0]), 'rb').read()[:r['load']['size']]
        open(d + '/network.bin', 'wb').write(net)
        r['network_sha256'] = hashlib.sha256(net).hexdigest()
    json.dump(r, open(d + '/result.json', 'w'))
    return r

def corpus(specs, out):
    os.makedirs(out, exist_ok=True)
    ok = 0
    with open(out + '/index.jsonl', 'w') as ix:
        for l in open(specs):
            if not l.strip(): continue
            spec = json.loads(l); d = os.path.join(out, spec['name'])
            r = sample(spec, d)
            ok += r['prepare'] == 0
            ix.write(json.dumps({'name': spec['name'], 'spec': spec, 'result': r}) + '\n')
            print(spec['name'], 'exit', r['exit'], 'prepare', r['prepare'], r['refused_node'] or '', r['runs'], flush=True)
    print('%d compiled' % ok)

if __name__ == '__main__':
    a = sys.argv[1:]
    if len(a) == 3 and a[0] == '-c':
        corpus(a[1], a[2])
    elif len(a) in (2, 3):
        r = sample(json.loads(a[1]), os.path.abspath(a[0]), int(a[2]) if len(a) == 3 else 0)
        print(json.dumps(r, indent=1))
        sys.exit(r['prepare'] != 0)
    else:
        sys.exit(__doc__)
