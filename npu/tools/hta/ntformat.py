#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Reference encoder for networks of the NPU230 (SM8250). It follows docs/npu-network-format.md.

network(spec, choices) returns (network file, constants, info) for one operation or a chain of
network of operations: conv, dwconv, maxpool, avgpool, add and concat. A spec looks like the ones of htasample.py. choices holds
one dictionary per layer and overrides the free decisions of a compiler (see choose_conv).
This file was derived only by comparing inputs and outputs of the stock compiler. It has never
been run on the NPU."""
import math, struct

class Unsupported(Exception): pass

# ---- numbers ----------------------------------------------------------------------------------
def f32(x): return struct.unpack('<f', struct.pack('<f', x))[0]
def up(a, b): return -(-a // b)
def rnd(x): return math.floor(x + .5)
def scale(r): return f32(f32(f32(r[1]) - f32(r[0])) / 255.0)
def zero(r): return rnd(f32(-f32(r[0]) / scale(r)))

def requant(si, sw, out, so=None):
    """Shifts e1, e2 and multiplier m. The output factor si*sw/so is about m / 2**(e1+e2)."""
    big = max(abs(f32(out[0])), abs(f32(out[1]))) / (si * sw)
    m = si * sw / (so or scale(out))
    e1, e2 = 0, 15
    while math.floor(big / 2 ** e1) > 32767: e1 += 1
    while m * 2 ** (e1 + e2) >= 32767.5: e2 -= 1
    m = rnd(m * 2 ** (e1 + e2))
    while m and m % 2 == 0 and e2 > 1: m //= 2; e2 -= 1
    return e1, e2, m

def window(n, k, s, same):
    """output size, size of the input window with padding, padding before and after"""
    o = up(n, s) if same else (n - k) // s + 1
    if o < 1: raise Unsupported('kernel larger than the input')
    size = (o - 1) * s + k
    p = max(size - n, 0)
    return o, size, p // 2, p - p // 2

# ---- instructions -----------------------------------------------------------------------------
def hl(hi, lo): return (hi << 4 & 0xffff) << 16 | lo << 4 & 0xffff
def sign(z): return (z & 0x1ffff) >> 14        # upper 3 bits of the 17 bit zero point of the result
def borrow(z): return -z >> 16 & 1             # the zero point of the input is subtracted; bit 16 of the 17 bit number -z
def pair(x): return (x & 0xffff) * 0x10001

def level(unit, lv, A, B, C, D, E, tag=0, tot=0, ctl=0, s0=0, s1=0, p0=0, p1=0, p2=0):
    """One loop level of an address unit: three instructions"""
    v = 0x61 + 8 * lv | (tag & 0x7ff) << 14 | A << 25 | B << 41 | C << 57 | D << 73 | E << 89
    u = (unit << 24) + (lv << 18)
    return [(v & 0xffffffff, v >> 32 & 0xffffffff, v >> 64 & 0xffffffff, 0x20000000 + u),
            (tot << 18 & 0xffffffff, tot << 18 & 0xffffffff | tot >> 14, ctl | tot >> 14, 0x20200000 + u + (s0 << 6) + s1),
            (p0, p1, p2, 0x20400000 + u)]

END = [(0xd, 0, 0, 0x40000000)]
NONE = 0xffffffff

# ---- transfer blocks --------------------------------------------------------------------------
def load_input(kind, w, D, H, W, pads, nbuf, zp, groups=None, nx=1, step=0):
    """groups: depth groups in one transfer; the rest is done by repeating it. nx parts next to
    each other, each starts step columns after the one before"""
    top, bottom, left, right = pads
    b = [0] * (37 if left or right else 35)
    b[0] = 4 * len(b); b[2] = kind; b[7] = NONE
    if D > 1: b[9] = b[10] = w
    b[15] = w * D; b[17] = 1; b[18] = D - 1
    b[19] = pair(W - 1); b[21] = pair(H - 1)
    b[26] = right | left << 6 | bottom << 12 | top << 20
    if nx > 1: b[11] = step; b[12] = step - left; b[20] = nx - 1
    b[29] = nbuf - 1; b[31] = (zp | zp << 8) & 0xffff
    b[32] = b[33] = w * (D if groups is None else groups); b[34] = pair(W - 1)
    if left or right: b[35] = pair(max(left - 1, 0)); b[36] = pair(max(right - 1, 0))
    return b

def load_const(kind, slots, nbuf=1):
    b = [0] * 30
    b[0] = 0x78; b[2] = kind; b[7] = NONE; b[9] = b[10] = slots; b[16] = pair(slots - 1); b[29] = nbuf - 1
    return b

def store(kind, ow, oh, O, T, line, last, nbuf, nx=1):
    b = [0] * 22; all_ = ow * nx
    b[0] = 0x58; b[2] = kind; b[5] = NONE
    b[7] = ow; b[11] = all_; b[8] = all_ * oh * O; b[9] = all_ * O; b[6] = all_ * T; b[14] = nx - 1
    b[10] = pair(ow - 1); b[15] = pair(oh - 1); b[17] = pair(line - 1); b[18] = last; b[19] = nbuf - 1
    return b

BLK = lambda ch: ('blk', ch << 16 | 0x803)
CAL = ('cal', 0x801)
START, TAIL = [0x480, 0x80409], [0x800404, 0x20404]

class Layer:
    """code: instructions; blocks: [(channel, words, 'in' 'out' 'weights' or 'bias')]; cmds; consts: (bias, weights)"""

# ---- operations -------------------------------------------------------------------------------
def head(l, shape, ch):
    """ow, W: columns of one part (output and input window); ch['ow']: columns of all nx parts"""
    h, w, d = shape[:3]; pool = l['op'] in ('maxpool', 'avgpool')
    kh, kw = l.get('k', [2, 2] if pool else [3, 3]); sh, sw = l.get('stride', [2, 2] if pool else [1, 1])
    pad = l.get('pad', 'same')
    if pad not in ('same', 'valid', 'na', 'same_caffe'): raise Unsupported('padding ' + pad)
    oh, H, pt, pb = window(h, kh, sh, pad == 'same'); ow, W, pl, pr = window(w, kw, sw, pad == 'same')
    if ch.get('ow', ow) > ow:       # more columns than needed, made from padding
        ow = ch['ow']; W = (ow - 1) * sw + kw; pr = max(W - pl - w, 0)
    nx = ch.get('nx') or 1
    if ow % nx: raise Unsupported('parts of different width')
    ow //= nx
    if nx > 1: W = (ow - 1) * sw + kw
    pitch = shape[3] if len(shape) > 3 else w
    return h, pitch, d, kh, kw, sh, sw, oh, H, ow, W, (pt, pb, pl, pr), nx

def again(I, count, at=3):
    """14 bits of the count are in the first instruction of the level, the rest runs over into the next"""
    I[at] = I[at][:3] + (I[at][3] | (count & 0x3fff) << 4,)
    I[at + 1] = (I[at + 1][0] | count >> 14,) + I[at + 1][1:]

def columns(l, shape, ch):
    """fewest parts in x, so that the input ring holds two windows of one output row (own choice)"""
    if ch.get('yt') or ch.get('nx'): return ch
    ow = need(l, shape)
    for nx in range(1, ow + 1):
        c = {**ch, 'nx': nx, 'ow': up(ch.get('ow', ow), nx) * nx}
        _, _, _, kh, _, sh, sw, _, _, xt, W, pads, _ = head(l, shape, c)
        if nx > 1 and xt * sw < pads[2]: break
        e = 2 if l['op'] == 'dwconv' and xt % 2 == 0 and sw == 1 else 1
        if xt <= 504 and up(kh, sh) * sh * W * e <= 1024: return c
    return ch

def rows(ch, h, H, W, kh, sh, oh, ow, pads, e, exact=False):
    """Split the work into output parts of yt rows and input parts of Y rows (depthwise and pooling)"""
    yt = ch.get('yt') or oh
    if not ch.get('yt'):            # one part when it fits, else at least two window buffers
        if yt * ow > 504 or H * W * e > 1024:
            while yt > 1 and (yt * ow > 504 or up((yt - 1) * sh + kh, sh) * sh * W * e > 1024): yt -= 1
    ny = up(oh, yt); Y = (yt - 1) * sh + kh
    # several parts: whole steps
    if ny > 1 or kh < sh and up(Y, sh) * sh < h and not exact: Y = up(Y, sh) * sh
    my = up(H, Y)
    # all output parts that fit in the rounded input are computed, also when they are not needed
    ny = max(ny, ((my * Y - kh) // sh + 1) // yt)
    if Y * W * e > 1024: raise Unsupported('needs parts in x')
    return yt, ny, Y, my, (pads[0], max(my * Y - pads[0] - h, 0)) + tuple(pads[2:])

def split(bi, bo, w, D, Y, my, ny, top):
    if my > 1: bi[13] = Y * w * D; bi[14] = (Y - top) * w * D; bi[22] = my - 1
    bo[16] = ny - 1

def need(l, shape):
    """real number of output columns"""
    return head(l, shape, {})[9]

def bias_ints(l, si, sw, values, n, O):
    lo, hi = l.get('b_range', [-1, 1]); f = (f32(hi) - f32(lo)) / 2 ** 32 / (si * sw)
    v = [rnd(x * f) for x in values(l.get('bias', 'random:6'), n, 32)]
    return struct.pack('<%di' % (up(O * 128, 256) * 64), *v + [0] * (up(O * 128, 256) * 64 - n))

def choose_conv(K, D, O, oh, ow, kh, kw, sh, sw, only=None, top=0, left=0):
    """A choice that keeps inside the limits seen in samples. It is often not the one of the stock
    compiler. The fewest input slots read, then the fewest output parts. The first part must reach
    real rows and columns: with several parts, a part is not smaller than the padding before it."""
    g = 2 if D == 2 else 1; Dn = D // g; best = None
    for nx in [only] if only else range(1, ow + 1):
        xt = up(ow, nx)
        if nx > 1 and not only and xt == up(ow, nx - 1): continue
        if nx > 1 and xt * sw < left: break
        W = (xt - 1) * sw + kw
        for yt in range(oh, 0, -1):
            ny = up(oh, yt)
            if yt < oh and (ny == up(oh, yt + 1) or yt * sh < top): continue
            P = ((yt - 1) * sh + kh) * W; n = yt * xt; cost = nx * ny * P
            if best and cost >= best[0]: continue
            for nt in range(1, O + 1):
                if O % nt: continue
                T = O // nt; w = 32 * K * D * T; c = dict(nt=nt, yt=yt, nx=nx, ow=xt * nx)
                if K * Dn == 1 and P * D <= 512 and n * T + O <= 1024: c.update(schedule='C', g=g, q=1, r=1)
                elif 5 * n * T + 4 * O <= 1024 and K * Dn > 1 and P * D <= 512 and w <= 1024: c.update(schedule='A', g=g, q=Dn, r=kh)
                elif 5 * n * T + 4 * O <= 2048 and K * D > 1 and P <= 512 and 32 * T * K // kh <= 512: c.update(schedule='B', g=1, q=1, r=1)
                else: continue
                best = cost, c; break
    if not best: raise Unsupported('no schedule fits')
    return best[1]

def conv(l, shape, rng, ch, values):
    if ch.get('schedule') == 'planar': return planar(l, shape, {k: v for k, v in ch.items() if k != 'schedule'}, values, rng)
    h, w, d, kh, kw, sh, sw, oh, H, ow, W, pads, nx = head(l, shape, ch)
    o = l['out']; D, O = up(d, 32), up(o, 32); K = kh * kw; c = ch
    if not ch.get('schedule'):
        c = {**choose_conv(K, D, O, oh, ow * nx, kh, kw, sh, sw, ch.get('nx'), pads[0], pads[2]), **ch}
        h, w, d, kh, kw, sh, sw, oh, H, ow, W, pads, nx = head(l, shape, c)
    # several windows: each makes yt output rows and has its own copy of the shared input rows
    yt = c.get('yt') or oh; ny = up(oh, yt); n = yt * ow; full, H = H, (yt - 1) * sh + kh
    if ny > 1: pads = (pads[0], max((ny * yt - 1) * sh + kh - pads[0] - h, 0)) + tuple(pads[2:])
    S, g, nt, q, r = c['schedule'], c['g'], c['nt'], c['q'], c['r']
    T, Dn, P = O // nt, D // g, H * W; small = S in 'BD'     # weights in small pieces, half of the ring
    if S in 'CD' and K * Dn != 1: raise Unsupported('schedule needs a 1x1 kernel and one depth step')
    insize = P * D; wsize = K * D * T * 32; chunk = 32 * g * T * kw * r * q if small else wsize
    nin = min(8, 1024 // (P * g * q if small else insize)); nw = min(8, (1024 if small else 2048) // chunk)
    nin, nw = c.get('nin') or nin, c.get('nw') or nw
    few = n * T < 64 and S != 'D'; m = n * T - 1 if few else 0; z = 0x100 if few else 0
    nout = (c.get('nout') or min(4, 1024 // (n * T + O))) if S == 'C' else c.get('nout') or 1
    I = []; X = 0x80000000; line = 32 * g * T
    sums, outer = (K * Dn - 1) * nt * ny * nx, 1     # a loop count has 16 bits: move prime factors to the next level outside
    while sums > 65535:
        f = next(f for f in range(2, nt * ny * nx + 1) if (nt * ny * nx // outer) % f == 0); sums //= f; outer *= f
    if S in 'AC':
        I += level(0, 0, nt, 1, 1, 1, 2, s0=insize * nx * ny % 1024, s1=1)
        I += level(0, 1, 1, 1, nx, ny, 11, s0=W * kh * g, s1=1, p0=hl(insize % 1024, insize % 1024), p1=insize * nx % 1024 << 4)
        I += level(0, 2, kh, 1, 1, Dn, 11, s0=W * g, s1=1, p0=hl(g, g), p1=P * g << 4)
        I += level(0, 3, ow, yt, T, kw, 9, tot=n * K * Dn * T - 1, ctl=0x40c00000 | nin - 1 << 24, s0=sw * g, s1=1, p0=sh * W * g << 4, p1=g << 4, p2=0x80)
        I += level(1, 0, nx, ny, nt, 1, 2, ctl=X, p0=wsize % 2048 << 20)
        I += level(1, 1, T, kw, kh, Dn, 9, tot=T * K * Dn * ny * nx - 1, ctl=0xc0800000 | nw - 1 << 24, s0=32 * g, p0=hl(line * kw, line), p1=line * K % 2048 << 4, p2=0x80)
        I += level(2, 0, n, T, ny * nx, nt, 0, p0=0x40, p1=4 * T << 4)
        if S == 'A':
            hold = (X >> 1 | m << 24) & NONE if few else 0
            I += level(2, 1, outer, 1, 1, 1, 10, tag=O)
            I += level(2, 2, ow, yt, T, sums, 9, tag=O, tot=m, ctl=hold, s0=4 * T, p0=hl(4, 4 * ow * T), p2=z)
            I += level(3, 0, outer, 1, 1, 1, 10, tag=O)
            I += level(3, 1, ow, yt, T, sums, 25, tag=O, tot=m, ctl=hold, s0=4 * T, p0=hl(4, 4 * ow * T), p2=z)
            I += level(3, 2, nt * ny * nx, 1, 1, 1, 10, tag=n * T + O)
            I += level(3, 3, ow, yt, T, 1, 25, tag=n * T + O, tot=n * T - 1, ctl=0x40000000, s0=1, p0=hl(ow, ow * T), p1=n * T << 4, p2=0x80)
        else:
            I += level(3, 0, up(nt * ny * nx, nout), 1, 1, 1, 10, tag=O)
            I += level(3, 1, ow, yt, T, nout, 25, tag=O, tot=n * T - 1, ctl=0x40000000 | nout - 1 << 24, s0=1, p0=hl(ow, ow * T), p1=n * T << 4, p2=0x80)
    else:                       # strides in the rings of 1024 slots are taken modulo 1024
        hold = 0xc0000000 | m << 24 if few else X
        R = lambda x: x % 1024
        I += level(0, 0, nt, 1, 1, 1, 2, s0=R(insize * nx * ny), s1=1)
        I += level(0, 1, kh // r, Dn // q, nx, ny, 11, s0=W * g * r, s1=1, p0=hl(R(insize), R(P * g * q)), p1=R(insize * nx) << 4)
        I += level(0, 2, r, 1, q, 1, 11, s0=W * g, s1=1, p0=hl(P * g, g), p1=kw * g << 4)
        I += level(0, 3, ow, yt, T, kw, 9, tot=n * K * q * T - 1, ctl=0x40c00000 | nin - 1 << 24, s0=sw * g, s1=1, p0=sh * W * g << 4, p1=g << 4, p2=0x80)
        I += level(1, 0, ny, nt, 1, 1, 2, s0=R(wsize * nx), p0=R(wsize * nx * ny) << 4)
        I += level(1, 1, 1, kh // r, Dn // q, nx, 11, s0=R(chunk), p0=hl(R(chunk * (kh // r)), R(chunk)), p1=R(wsize) << 4)
        I += level(1, 2, T, kw, r, q, 9, tot=T * kw * r * q - 1, ctl=0x40400000 | nw - 1 << 24, s0=32 * g, p0=hl(line * kw, line), p1=line * kw * r << 4, p2=0x80)
        I += level(2, 0, n, T, ny * nx, nt, 0, ctl=X, p0=0x40, p1=4 * T << 4)
        if S == 'B': I += level(2, 1, outer, 1, 1, 1, 2, tag=O, ctl=X) + \
             level(2, 2, ow, yt, T, sums, 9, tag=O, tot=m, ctl=hold, s0=4 * T, p0=hl(4, 4 * ow * T), p2=z)
        if S == 'B':
            I += level(3, 0, outer, 1, 1, 1, 2, tag=O, ctl=X)
            I += level(3, 1, ow, yt, T, sums, 25, tag=O, tot=m, ctl=hold, s0=4 * T, p0=hl(4, 4 * ow * T), p2=z)
        at, lv = (n * T + O, 2) if S == 'B' else (O, 0)
        I += level(3, lv, up(nt * ny * nx, nout), 1, 1, 1, 10, tag=at, ctl=X)
        I += level(3, lv + 1, ow, yt, T, nout, 25, tag=at, tot=n * T - 1, ctl=0xc0000000 | nout - 1 << 24, s0=1, p0=hl(ow, ow * T), p1=n * T << 4, p2=0x80)
    wr, outr = l.get('w_range', [-1, 1]), l.get('out_range', [-4, 4])
    zi, zw, zo = zero(rng), zero(wr), zero(outr); e1, e2, mul = requant(scale(rng), scale(wr), outr)
    f = 0xc000 if g == 2 else 0; mm = 0x3cc00000 if g == 2 else 0x2d400000
    shift = (0x51000000, 0x70000 | e1 << 10 | e2 << 5, 0)
    I += [(0x7a1, 0xffffff80, 0x101cff | f, 0x24000000), (0x7a1, 0xffffff80, (0x1008ff if small else 0x1004ff) | f, 0x25000000), (0x2a828021, 0xd57d7fa0, 0xa0df, 0x26000000)]
    if S in 'AB': I += [(0x2a828061, 0xd57d7fa0, 0x10a8df if few else 0xa8df, 0x26040000)]
    I += [(0x80000029, 0x7fffff82, mm | 0x618fd, 0x27000028), (0x80000069, 0x7fffff82, mm | 0x458fd, 0x27040018)]
    if S in 'AB':
        I += [(0x55050061, 0xaafaffc0, 0x1011bf, 0x28000000), (0x08000000, 0x10000, 0, 0x28200000), (0x55050029, 0xaafaffc0, 0x1490bf, 0x28040000), shift + (0x28240000,),
              (0x01541401, 0xfeabebff, 0x4012 if few else 0x12, 0x29000000), (0x01541400, 0xfeabebff, 0x5036, 0x29040000)]
    else:
        I += [(0x55050021, 0xaafaffc0, 0x1090bf, 0x28000000), shift + (0x28200000,), (0x01541400, 0xfeabebff, 0x4012, 0x29000000), (0x55050069, 0xaafaffc0, 0xbf, 0x2a000000)]
    I += [((-zi & 0xffff) << 16 | (0x1311 if S == 'B' else 0x111), (zo << 18 | -2 * zw & 0x3ffff | borrow(zi)) & NONE, 0x80000 | mul << 3 | sign(zo), 0x2b000000), (NONE, 0, 0, 0x2b080000)] + END
    x = Layer(); x.code = I
    groups = q * g if small else D
    bi = load_input((0x08008641 if nx > 1 else 0x08008a41) | 2 * groups - 1 << 20 | (0x20000000 if g == 2 else 0), w, D, H, W, pads, nin, zi, groups, nx, ow * sw)
    if nt > 1: bi[3] = nt - 1
    if ny > 1: bi[13] = yt * sh * w * D; bi[14] = (yt * sh - pads[0]) * w * D; bi[22] = ny - 1
    bw = load_const(0x8601, chunk, nw); bw[18] = wsize // chunk - 1; bw[22] = nt - 1
    if small: bw[20] = ny * nx - 1    # the weights are read again for every window
    if nt > 1: bw[13] = bw[14] = wsize
    bb = load_const(0x38401, 4 * O)
    bo = store(0x9a09 if nx > 1 else 0xa209, ow, yt, O, T, n * T, (O if S in 'CD' else n * T + O) << 7 | (0x10000000 if small else 0), nout, nx)
    bo[12] = nt - 1; bo[13] = pair(T - 1); bo[16] = ny - 1
    wc, bc = (0, 1) if small else (1, 0)
    x.blocks = [(2, bi, 'in'), (wc, bw, 'weights'), (bc, bb, 'bias'), (5, bo, 'out')]
    x.cmds = START + [BLK(2), BLK(wc), BLK(bc), BLK(5), 0x70409, CAL, 0x10404] + \
        ([0x10408, 0x80404, 0x20408, 0x408, 0x50408, 0x402, 0x100404, 0x40404] if small else [0x408, 0x40404, 0x20408, 0x10408, 0x50408, 0x402, 0x100404, 0x80404]) + TAIL
    # weights: [nt][Dn/q][kh/r][q][r][kw][T][32 outputs][32*g inputs]
    raw = values(l.get('weights', 'random:5'), K * d * o); G = 32 * g; out = bytearray([zw & 255]) * (K * D * O * 1024); p = 0
    for t in range(nt):
        for a in range(0, Dn, q):
            for y0 in range(0, kh, r):
                for b in range(a, a + q):
                    for y in range(y0, y0 + r):
                        for xx in range(kw):
                            for oo in range(t * T * 32, (t + 1) * T * 32):
                                if oo < o:
                                    base = ((y * kw + xx) * d + b * G) * o + oo
                                    for i in range(min(G, d - b * G)): out[p + i] = raw[base + i * o]
                                p += G
    x.consts = bias_ints(l, scale(rng), scale(wr), values, o, O), bytes(out)
    x.shape, x.range, x.choice = (oh, need(l, shape), o, ow * nx), outr, c
    return x

# Padding in x that the input unit makes itself. It makes 2, 4, 5 or 6 columns on the left (word 24 of the
# block: that number, word 25: its code); unit 0 then starts later by the columns that are too many.
SHIFT = {0: 0x308, 2: 0x10f, 4: 0x10e, 5: 0x209, 6: 0x10d}
def left_columns(pl, sw):
    n = {(1, 1): 5, (1, 2): 5, (1, 3): 4, (3, 1): 4, (3, 2): 5, (3, 3): 6}.get((pl, sw), pl)
    if n not in SHIFT: raise Unsupported('left padding')
    return n

def planar(l, shape, ch, values, rng):
    """Convolution of 1 to 15 channels, the form of the stock compiler. Two layers: a convolution of planes
    [d][h][columns] with 16 bit results, then a pass that makes 8 bit and the usual order."""
    c = dict(ch); h, w, d = shape[:3]; o = l['out']; T = up(o, 32); G = 2 * T
    kh, kw = l.get('k', [3, 3]); sh, sw = l.get('stride', [1, 1]); same = l.get('pad', 'same') == 'same'; K = kh * kw
    oh, H, pt, pb = window(h, kh, sh, same); ow, W, pl, pr = window(w, kw, sw, same); shift = c.get('shift', False)
    nx = c.get('nx') or up(ow, 32); ox = c.get('ox') or 32 * nx; xt = ox // nx; yt = c.get('yt') or min(oh, 14)
    if ch == {}:        # as many rows as fit: input 2048 slots, output 30
        while yt > 1 and (2 * (up((ox - 1) * sw + kw, 32) + 1) * ((yt - 1) * sh + kh) * d > 2048 or yt > 15): yt -= 1
    ny = up(oh, yt); xs = up(xt, 32); Y = (yt - 1) * sh + kh
    if pt > yt * sh: h, pt, pb = h + pt + pb, 0, 0      # then the rows of the padding are in memory too
    # columns in memory: with the padding, or without it when the input unit makes it
    wm = up(w, 32) if shift else up((ox - 1) * sw + kw, 32)     # it can be less than the image: the rest is not in memory
    if not shift and xt % 32: wm = max(wm, up(w, 32))
    part = wm if shift or nx == 1 else up((xt - 1) * sw + kw, 32); f = 2 * (part + shift); step = wm if xt % 32 else xs * sw
    size = f * Y * d; nin = c.get('nin') or min(8, 2048 // size); nout = c.get('nout') or min(4, 30 // (yt * xs))
    if ch == {} and (not nin or not nout or 2 * K * d * T > 1024 or ow > 512): raise Unsupported('planar form: too large')
    s1 = left_columns(pl, sw) if shift else 0; s2 = SHIFT[s1] if shift else 0; lo = s1 - pl << 8 if shift else 0
    tag = 8 * yt * nout * xs
    I = level(0, 0, xs, G, nx, ny, 2, ctl=0x80000000, s0=2 * sw, p0=hl(size, 0), p1=size * nx % 2048 << 4)
    I += level(0, 1, kw, kh, d, yt, 9, tot=K * d * yt * xs * G - 1, ctl=0xc0800000 | nin - 1 << 24, s1=4, p0=hl(f * Y, f), p1=f * sh << 4, p2=0x80)
    for k in (0, 3): I[k] = (I[k][0] | lo,) + I[k][1:]
    I += level(1, 0, xs, G, nx, ny, 2, s1=1, p0=hl(0, K * d))
    I += level(1, 1, kw, kh, d, yt, 9, s0=1, s1=1, p0=hl(K, kw))
    I += level(2, 0, ny, 1, 1, 1, 2, tag=tag)
    I += level(2, 1, yt, xs, G, nx, 9, tag=tag, p0=hl(2, 0))
    I += level(3, 0, yt, xs, nout, up(G * nx * ny, nout), 24, tot=yt * xs - 1, ctl=0x40000000 | nout - 1 << 24, s0=32 * xs, p0=hl(32 * yt * xs, 32), p2=0x80)
    wr, outr = l.get('w_range', [-1, 1]), l.get('out_range', [-4, 4])
    s16 = f32(f32(f32(outr[1]) - f32(outr[0])) / 65535); z16 = rnd(f32(-f32(outr[0]) / s16))     # the results between the layers
    zi, zw, zo = zero(rng), zero(wr), zero(outr); e1, e2, mul = requant(scale(rng), scale(wr), outr, s16)
    I += [(0x7a1, 0xffffff80, 0x1074ff + (sw - 1 << 8), 0x24000000), (0x7a1, 0xffffff80, 0x14ff, 0x25000000), (0xa8021, 0xfff57f80, 0xd4ff, 0x26000000),
          (0xa8021, 0xfff57f80, 0x14618ff, 0x27000008), (0xa8061, 0xfff57f80, 0xc610ff, 0x27040008), (0x150021, 0xffeaff80, 0x1f080ff, 0x28000000),
          (0x11000000, 0x70000 | e1 << 10 | e2 << 5, 0, 0x28200000), (0x5400, 0xffffabfe, 0x4003, 0x29000000), (0x150061, 0xffeaff80, 0xff, 0x2a000000),
          ((-zi & 0xffff) << 16 | 0x111, z16 << 18 & NONE | -2 * zw & 0x3ffff | borrow(zi), 0x80000 | mul << 3 | sign(z16), 0x2b000000), (NONE, 0, 0, 0x2b080000)] + END
    x = Layer(); x.code = I
    bi = [0] * 32; bi[0] = 0x80; bi[2] = 0x886c1; bi[7] = NONE; bi[9] = bi[10] = step; bi[17] = wm; bi[11] = yt * sh * wm; bi[12] = (yt * sh - pt) * wm
    bi[13] = bi[14] = h * wm * d; bi[15] = h * wm; bi[16] = pair(part - 1); bi[18] = nx - 1; bi[19] = pair(Y - 1); bi[20] = ny - 1; bi[21] = pair(d - 1)
    bi[24], bi[25] = s1, s2; bi[26] = pt << 6 | max((ny * yt - 1) * sh + kh - pt - h, 0); bi[29] = size - 1 << 16 | nin - 1; bi[31] = (zi | zi << 8) & 0xffff
    bw = load_const(0x88401, K * d * T); bb = load_const(0x38401, 4 * T); bb[9] = bb[10] = 0; bb[28] = tag * 128
    bo = [0] * 22; bo[0] = 0x58; bo[2] = 0x38609; bo[5] = NONE; bo[6] = 1; bo[7] = 64 * xs * T; bo[8] = ox * G * yt; bo[9] = ox * G; bo[11] = G; bo[12] = G - 1
    bo[13] = pair(32 * xs - 1); bo[14] = nx - 1; bo[15] = pair(yt - 1); bo[16] = ny - 1; bo[17] = pair(32 * xs * yt - 1); bo[19] = nout - 1
    x.blocks = [(1, bi, 'in'), (2, bw, 'weights'), (0, bb, 'bias'), (5, bo, 'out')]
    x.cmds = START + [BLK(1), BLK(2), BLK(0), BLK(5), 0x70409, CAL, 0x10404, 0x20408, 0x100404, 0x408, 0x40404, 0x10408, 0x50408, 0x402, 0x80404] + TAIL
    raw = values(l.get('weights', 'random:5'), K * d * o)       # [2T][d][kh][kw][16 outputs]
    wb = bytes(raw[(k * d + i) * o + j] if j < o else zw & 255 for a in range(G) for i in range(d) for k in range(K) for j in range(16 * a, 16 * a + 16))
    x.consts = bias_ints(l, scale(rng), scale(wr), values, o, T), wb
    x.shape, x.range, x.choice, x.bytes = (oh, ow, o, ow), outr, c, ny * yt * ox * G * 32
    x.wide = (ox * G, s16, z16)
    if c.get('wide'): return x          # the next operation reads the 16 bit values itself
    c2 = dict(ow=c.get('ow') or ow, nx=c.get('nx2')); c2['yt'] = c.get('yt2') or min(oh, 1024 // (2 * c2['ow'] // (c2['nx'] or 1)))
    y = wide_pool({'op': 'maxpool', 'k': [1, 1], 'stride': [1, 1]}, x, c2); y.choice = c
    return [x, y]

def load_wide(kind, x, W, Y, pads, nin, z, nx, step):
    """Input block for 16 bit values: a column has two slots, 16 channels in each; row: slots in memory of one row"""
    row, T = x.wide[0], up(x.shape[2], 32); G = 2 * T; top, bottom, left, right = pads
    b = [0] * (35 if T == 1 else 32); b[2] = kind; b[7] = NONE; b[15] = row; b[16] = pair(1); b[17] = G; b[18] = T - 1
    b[19] = pair(W - 1); b[21] = pair(Y - 1); b[26] = right | left << 6 | bottom << 12 | top << 20; b[29] = nin - 1; b[31] = z & 0xffff
    if nx > 1: b[11] = step * G; b[12] = (step - left) * G; b[20] = nx - 1
    if T > 1: b[9] = b[10] = 2
    else:
        b[32] = b[33] = row; b[34] = pair(2 * W - 1)
        if left or right: b += [pair(max(2 * left - 1, 0)), pair(max(2 * right - 1, 0))]
    b[0] = 4 * len(b); return b

def split_wide(bi, bo, row, Y, my, ny, top):
    if my > 1: bi[13] = Y * row; bi[14] = (Y - top) * row; bi[22] = my - 1
    bo[16] = ny - 1

def wide_pool(l, x, ch):
    """Max pooling of the 16 bit values that planar() leaves; the result has 8 bits. With a 1x1 window it only packs"""
    outr = x.range; row, s16, z16 = x.wide
    h, w, d, kh, kw, sh, sw, oh, H, ow, W, pads, nx = head(l, x.shape[:3], ch)
    T = up(d, 32); K = kh * kw; yt, ny, Y, my, pads = rows(ch, h, H, W, kh, sh, oh, ow, pads, 2)
    P, oh2, part = my * Y * W * 2, ny * yt, ow * yt; nin, nout = min(16, 2048 // (Y * W * 2)), min(16, 1024 // part)
    first, late = (yt <= kh, kh) if ny == 1 else (sh < kh, (kh - 1) // sh); e1, e2, mul = requant(s16, 1, outr)
    J = level(0, 0, oh2, nx, T, 1, 2, ctl=0x80040000, s0=2 * sh * W, p0=hl(P * nx % 2048, P % 2048))
    J += level(0, 1, kw, kh, 2, ow, 9, tot=2 * ow * K * (yt + late if first else yt) - 1, ctl=0xc0800000 | nin - 1 << 24, s0=2, p0=hl(1, 2 * W), p1=2 * sw << 4, p2=0x80)
    if first: again(J, 2 * part * K)
    J += level(3, 0, T, 1, 1, 1, 2, s0=ow * oh2 * nx % 1024, s1=1)
    J += level(3, 1, 2, ow, oh2, nx, 25, tot=2 * part - 1, ctl=0x40100000 | nout - 1 << 24, s1=33, p0=hl(ow, 1), p1=ow * oh2 % 1024 << 4, p2=0x80)
    J += [(0x7a1, 0xffffff80, 0x1014ff, 0x24000000), (0x28021, 0xfffd7f80, 0x10c420ff, 0x27000008), (0x28061, 0xfffd7f80, 0x104420ff, 0x27040008),
          (0x50021, 0xfffaff80, 0x80ff, 0x28000000), (0x51000000, 0x70000 | e1 << 10 | e2 << 5, 0, 0x28200000), (0x1400, 0xffffebfe, 0x4013, 0x29000000), (0x50061, 0xfffaff80, 0xff, 0x2a000000),
          ((-z16 & 0xffff) << 16 | 0x1001, zero(outr) << 18 & NONE | borrow(z16), 0x80000 | mul << 3 | sign(zero(outr)), 0x2b000000), (1, 0, 0, 0x2b080000)] + END
    y = Layer(); y.code = J; bo = store(0xa601, ow, yt, T, 1, part, 0x20000000, nout, nx); bo[12] = T - 1
    bi = load_wide(0x813a601 if T == 1 else 0x3a601, x, W, Y, pads, nin, 0, nx, ow * sw); split_wide(bi, bo, row, Y, my, ny, pads[0])
    y.blocks = [(1, bi, 'in'), (5, bo, 'out')]; y.cmds = START + [BLK(1), BLK(5), 0x70409, CAL, 0x10404, 0x10408, 0x50408, 0x402, 0x80404] + TAIL
    y.consts, y.shape, y.range, y.choice = None, (oh, need(l, x.shape[:3]), d, ow * nx), outr, ch
    return y

def wide_dwconv(l, x, ch, values):
    """Depthwise convolution of the 16 bit values that planar() leaves"""
    rng = x.range; row, s16, z16 = x.wide
    h, w, d, kh, kw, sh, sw, oh, H, ow, W, pads, nx = head(l, x.shape[:3], ch); D = up(d, 32); K = kh * kw
    two = ow % 2 == 0 and sw == 1; e = 2 if two else 1; X = ow // e
    yt, ny, Y, my, pads = rows(ch, h, H, W, kh, sh, oh, ow, pads, 2); P, oh2, part = my * Y * W * 2, ny * yt, ow * yt
    nin, nw = min(16, 2048 // (Y * W * 2)), min(8, 1024 // (K * 2)); first = yt <= kh if ny == 1 else sh < kh; late = kh if ny == 1 else (kh - 1) // sh
    nout = ch.get('nout') or next(v for v in (8, 4, 2, 1) if D * ny * nx % v == 0 and v * part <= 1024)
    I = level(0, 0, oh2, nx, D, 1, 2, ctl=0x80040000, s0=sh * W * 2, p0=hl(P * nx % 2048, P % 2048))
    I += level(0, 1, kw, kh, 1, X, 9, tot=X * K * (yt + late if first else yt) - 1, ctl=0xc0800000 | nin - 1 << 24, s0=2, p0=hl(2, W * 2), p1=2 * e * sw << 4, p2=0x80)
    if first: again(I, X * yt * K)
    I += level(1, 0, oh2, nx, D, 1, 2, p0=K * 2 << 20)
    I += level(1, 1, kw, kh, 1, X, 9, tot=X * oh2 * nx * K - 1, ctl=0x40400000 | nw - 1 << 24, s0=2, p0=hl(2, kw * 2), p2=0x80)
    I += level(2, 0, 1, X * nx, oh2, D, 0, s0=4, s1=1, p1=4 << 4)
    I += level(3, 0, D * ny * nx // nout, 1, 1, 1, 2, tag=D, s1=1)
    I += level(3, 1, 1, X, yt, nout, 25, tag=D, tot=X * yt - 1, ctl=0x40000000 | nout - 1 << 24, s0=1, s1=1, p0=hl(ow, e), p1=part << 4, p2=0x80)
    wr, outr = l.get('w_range', [-1, 1]), l.get('out_range', [-4, 4]); zw, zo = zero(wr), zero(outr); e1, e2, mul = requant(s16, scale(wr), outr)
    I += [(0x7a1, 0xffffff80, 0x10a4ff if two else 0x1054ff, 0x24000000), (0x7a1, 0xffffff80, 0x10d4ff if two else 0x1054ff, 0x25000000),
          (0x28021, 0xfffd7f80, 0xe0ff if two else 0xa0ff, 0x26000000), (0x28021, 0xfffd7f80, 0x14618ff if two else 0x94618ff, 0x27000008), (0x28061, 0xfffd7f80, 0xc610ff if two else 0x8c610ff, 0x27040008),
          (0x50021, 0xfffaff80, 0x3080ff if two else 0x1080ff, 0x28000000), (0x51000000, 0x70000 | (e1 if two else e1 + 4) << 10 | e2 << 5, 0, 0x28200000),
          (0x1400, 0xffffebfe, 0x4013, 0x29000000), (0x50061, 0xfffaff80, 0xff, 0x2a000000),
          ((-z16 & 0xffff) << 16 | 0x1111, (zo << 18 | -2 * zw & 0x3ffff | borrow(z16)) & NONE, 0x80000 | mul << 3 | sign(zo), 0x2b000000), (0xf if two else NONE, 0, 0, 0x2b080000)] + END
    y = Layer(); y.code = I; bw = load_const(0x8a601, K, nw); bw[15] = bw[17] = K * D; bw[18] = D - 1
    bo = store(0xa609, ow, yt, D, 1, part, 0x20000000 | D << 7, nout, nx); bo[12] = D - 1
    bi = load_wide(0x813a641 if D == 1 else 0x3a641, x, W, Y, pads, nin, z16, nx, ow * sw); split_wide(bi, bo, row, Y, my, ny, pads[0])
    y.blocks = [(1, bi, 'in'), (0, bw, 'weights'), (2, load_const(0x38401, 4 * D), 'bias'), (5, bo, 'out')]
    y.cmds = START + [BLK(1), BLK(0), BLK(2), BLK(5), 0x70409, CAL, 0x10404, 0x20408, 0x100404, 0x10408, 0x408, 0x50408, 0x402, 0x80404, 0x40404] + TAIL
    raw = values(l.get('weights', 'random:5'), K * d)
    out = bytes(raw[k * d + c] if c < d else zw & 255 for a in range(D) for k in range(K) for c in range(32 * a, 32 * a + 32))
    y.consts = bias_ints(l, s16, scale(wr), values, d, D), out
    y.shape, y.range, y.choice = (oh, need(l, x.shape[:3]), d, ow * nx), outr, ch
    return y

def dwconv(l, shape, rng, ch, values):
    ch = columns(l, shape, ch)
    h, w, d, kh, kw, sh, sw, oh, H, ow, W, pads, nx = head(l, shape, ch)
    if l.get('mult', 1) != 1: raise Unsupported('depth multiplier')
    D = up(d, 32); K, n = kh * kw, oh * ow
    e = ch.get('e') or (2 if ow % 2 == 0 and sw == 1 else 1)     # output columns made together
    if ch.get('yt') and e == 2 and not ch.get('e'):      # two only if the window fits then
        yt = ch['yt']; Y = (yt - 1) * sh + kh
        if (up(Y, sh) * sh if yt < oh or kh < sh and up(Y, sh) * sh < h else Y) * W * 2 > 1024: e = 1
    X = ow // e
    yt, ny, Y, my, pads = rows(ch, h, H, W, kh, sh, oh, ow, pads, e)
    P, oh2, part = my * Y * W * e, ny * yt, ow * yt
    nin = min(16, 2048 // (Y * W * e)); nw = min(8, 1024 // (K * e)); first = yt <= kh if ny == 1 else sh < kh
    late = kh if ny == 1 else (kh - 1) // sh
    nout = ch.get('nout') or next(x for x in (8, 4, 2, 1) if D * ny * nx % x == 0 and x * part <= 1024)
    I = level(0, 0, oh2, nx, D, 1, 2, ctl=0x80040000, s0=sh * W * e, p0=hl(P * nx % 2048, P % 2048))
    I += level(0, 1, kw, kh, 1, X, 9, tot=X * K * (yt + late if first else yt) - 1, ctl=0xc0800000 | nin - 1 << 24, s0=e, p0=hl(e, W * e), p1=sw * e * e << 4, p2=0x80)
    if first: again(I, X * yt * K)
    I += level(1, 0, oh2, nx, D, 1, 2, p0=K * e << 20)
    I += level(1, 1, kw, kh, 1, X, 9, tot=X * oh2 * nx * K - 1, ctl=0x40400000 | nw - 1 << 24, s0=e, p0=hl(e, kw * e), p2=0x80)
    I += level(2, 0, 1, X * nx, oh2, D, 0, s0=4, s1=1, p1=4 << 4)
    I += level(3, 0, D * ny * nx // nout, 1, 1, 1, 2, tag=D, s1=1)
    I += level(3, 1, 1, X, yt, nout, 25, tag=D, tot=X * yt - 1, ctl=0x40000000 | nout - 1 << 24, s0=1, s1=1, p0=hl(ow, e), p1=part << 4, p2=0x80)
    wr, outr = l.get('w_range', [-1, 1]), l.get('out_range', [-4, 4])
    zi, zw, zo = zero(rng), zero(wr), zero(outr); e1, e2, mul = requant(scale(rng), scale(wr), outr)
    two = e == 2
    I += [(0x7a1, 0xffffff80, 0x10a4ff if two else 0x1064ff, 0x24000000), (0x7a1, 0xffffff80, 0x10d4ff if two else 0x1064ff, 0x25000000),
          (0x28021, 0xfffd7f80, 0xe0ff if two else 0xa0ff, 0x26000000), (0x28021, 0xfffd7f80, 0x14618ff if two else 0xd4618ff, 0x27000008), (0x28061, 0xfffd7f80, 0xc610ff if two else 0xcc610ff, 0x27040008),
          (0x50021, 0xfffaff80, 0x3080ff if two else 0x1080ff, 0x28000000), (0x51000000, 0x70000 | (e1 if two else e1 + 5) << 10 | e2 << 5, 0, 0x28200000),
          (0x1400, 0xffffebfe, 0x4013, 0x29000000), (0x50061, 0xfffaff80, 0xff, 0x2a000000),
          ((-zi & 0xffff) << 16 | 0x1111, (zo << 18 | -2 * zw & 0x3ffff | borrow(zi)) & NONE, 0x80000 | mul << 3 | sign(zo), 0x2b000000), (0xf if two else NONE, 0, 0, 0x2b080000)] + END
    x = Layer(); x.code = I
    bw = load_const(0x8a601 if two else 0xa601, K, nw); bw[15] = bw[17] = K * D; bw[18] = D - 1
    bo = store(0xa609, ow, yt, D, 1, part, 0x20000000 | D << 7, nout, nx); bo[12] = D - 1
    x.blocks = [(1, load_input(0x0818a641 if two else 0x0810a641, w, D, Y, W, pads, nin, zi, 1, nx, ow * sw), 'in'), (0, bw, 'weights'), (2, load_const(0x38401, 4 * D), 'bias'), (5, bo, 'out')]
    split(x.blocks[0][1], bo, w, D, Y, my, ny, pads[0])
    x.cmds = START + [BLK(1), BLK(0), BLK(2), BLK(5), 0x70409, CAL, 0x10404, 0x20408, 0x100404, 0x10408, 0x408, 0x50408, 0x402, 0x80404, 0x40404] + TAIL
    raw = values(l.get('weights', 'random:5'), K * d)       # [D][kh][kw][32]
    out = bytes(raw[k * d + c] if c < d else zw & 255 for a in range(D) for k in range(K) for c in range(32 * a, 32 * a + 32))
    x.consts = bias_ints(l, scale(rng), scale(wr), values, d, D), out
    x.shape, x.range, x.choice = (oh, need(l, shape), d, ow * nx), outr, dict(nout=nout, yt=yt, nx=nx)
    return x

def pool(l, shape, rng, ch, average=False, out=None):
    """Max pooling; average pooling without padding; with a 1x1 window a copy, to another range if out is given"""
    ch = columns(l, shape, ch)
    h, w, d, kh, kw, sh, sw, oh, H, ow, W, pads, nx = head(l, shape, ch)
    if average and any(head(l, shape, {})[11]): raise Unsupported('average pooling with padding')
    D = up(d, 32); K, n = kh * kw, oh * ow
    yt, ny, Y, my, pads = rows(ch, h, H, W, kh, sh, oh, ow, pads, 1, average)
    P, oh2, part = my * Y * W, ny * yt, ow * yt
    nin, nout = min(16, 2048 // (Y * W)), min(16, 1024 // part)
    first, late = (yt <= kh, kh) if ny == 1 else (sh < kh, (kh - 1) // sh); first = ch.get('again', first); z = zero(rng); zo = zero(out or rng)
    e1, e2, m = requant(scale(rng), 1, out) if out else requant(scale(rng) / K, 1, rng) if average else (0, 1, 2)
    I = level(0, 0, oh2, nx, D, 1, 2, ctl=0x80040000, s0=sh * W, p0=hl(P * nx % 2048, P % 2048))
    I += level(0, 1, kw, kh, 1, ow, 9, tot=ow * K * (yt + late if first else yt) - 1, ctl=0xc0800000 | nin - 1 << 24, s0=1, p0=hl(1, W), p1=sw << 4, p2=0x80)
    if first: again(I, part * K)
    if average:                 # here the last count is only in the second place
        all_ = K * D * nx * ow * oh2 - 1; U = level(1, 0, K, D * nx * ow, oh2, 1, 0, ctl=0x47400000, p2=0x80)
        I += [U[0], (0, all_ << 18 & NONE, U[1][2] | all_ >> 14, U[1][3]), U[2]]
    I += level(3, 0, D, 1, 1, 1, 2, s0=ow * oh2 * nx % 1024, s1=1)
    I += level(3, 1, 1, ow, oh2, nx, 25, tot=part - 1, ctl=0x40100000 | nout - 1 << 24, s0=1, s1=1, p0=hl(ow, 1), p1=ow * oh2 % 1024 << 4, p2=0x80)
    shift = (0x51000000 if average else 0x11000000, 0x70000 | e1 << 10 | e2 << 5, 0, 0x28200000)
    if average:
        I += [(0x7a1, 0xffffff80, 0x1064ff, 0x24000000), (0x7a1, 0xffffff80, 0x1010ff, 0x25000000), (0x28021, 0xfffd7f80, 0xc4610ff, 0x27000008), (0x28061, 0xfffd7f80, 0xcc610ff, 0x27040008), (0x50021, 0xfffaff80, 0x1080ff, 0x28000000)]
    else:
        I += [(0x7a1, 0xffffff80, 0x1014ff, 0x24000000), (0x28021, 0xfffd7f80, 0x14c420ff, 0x27000008), (0x28061, 0xfffd7f80, 0x144420ff, 0x27040008), (0x50021, 0xfffaff80, 0xc0ff, 0x28000000)]
    I += [shift, (0x1400, 0xffffebfe, 0x4013, 0x29000000), (0x50061, 0xfffaff80, 0xff, 0x2a000000),
          ((-z & 0xffff) << 16 | (0x1011 if average else 0x1001), (zo << 18 | borrow(z)) & NONE, 0x80000 | m << 3 | sign(zo), 0x2b000000), (NONE if average else 1, 0, 0, 0x2b080000)] + END
    x = Layer(); x.code = I
    bo = store(0xa601, ow, yt, D, 1, part, 0x20000000, nout, nx); bo[12] = D - 1
    x.blocks = [(1, load_input(0x0810a641 if average else 0x0810a601, w, D, Y, W, pads, nin, z if average else 0, 1, nx, ow * sw), 'in')] + ([(0, load_const(0x8401, 1, 8), 'bias')] if average else []) + [(5, bo, 'out')]
    split(x.blocks[0][1], bo, w, D, Y, my, ny, pads[0])
    x.cmds = START + ([BLK(1), BLK(0), BLK(5), 0x70409, CAL, 0x10404, 0x10408, 0x408, 0x50408, 0x402, 0x80404, 0x40404] if average else [BLK(1), BLK(5), 0x70409, CAL, 0x10404, 0x10408, 0x50408, 0x402, 0x80404]) + TAIL
    x.consts, x.shape, x.range, x.choice = ((b'\1' + bytes(31), b'') if average else None), (oh, need(l, shape), d, ow * nx), out or rng, dict(yt=yt, nx=nx)
    return x

def maxpool(l, shape, rng, ch, values): return pool(l, shape, rng, ch)
def avgpool(l, shape, rng, ch, values):
    return edgepool(l, shape, rng, ch) if any(head(l, shape, {})[11]) else pool(l, shape, rng, ch, True)

def edgepool(l, shape, rng, ch):
    """Average pooling with padding: the mean of the real values in the window. A depthwise convolution
    with a weight of its own for each output place and no bias"""
    ch = columns(l, shape, ch); same = l.get('pad', 'same') == 'same'
    h, w, d, kh, kw, sh, sw, oh, H, ow, W, pads, nx = head(l, shape, ch)
    D = up(d, 32); K = kh * kw; cols = need(l, shape)
    pt, pl = window(shape[0], kh, sh, same)[2], window(shape[1], kw, sw, same)[2]; real = shape[1]
    yt, ny, Y, my, pads = rows(ch, h, H, W, kh, sh, oh, ow, pads, 1, True)
    P, oh2, part = my * Y * W, ny * yt, ow * yt; R = lambda x: x % 1024
    nin, nout = min(16, 1024 // (Y * W)), min(16, 1024 // part); size = up(part * K, 32); row = ow * K
    span = lambda i, k, s, p, n: max(min(i * s - p + k, n) - max(i * s - p, 0), 0)
    count = lambda y, x: span(y, kh, sh, pt, h) * span(x, kw, sw, pl, real)
    seen = {count(y, x) for y in range(oh) for x in range(cols)}; L = math.lcm(*seen); lo = 0
    if L > 1 << 24 and not ch.get('large'): raise Unsupported('average of many different counts')     # the stock compiler writes the factor 0
    if L // min(seen) > 255: lo = 1 / max(seen); L = 255 / (1 / min(seen) - lo)
    # single precision decides the ties
    step = f32((f32(1 / min(seen)) - f32(lo)) / 255) if lo else 1 / L
    zw = -rnd(f32(f32(lo) / step)); z = zero(rng); m, e2 = rnd(32768 / L), 15
    while m % 2 == 0 and e2 > 1: m //= 2; e2 -= 1
    weight = lambda y, x: (rnd(f32(f32(1 / count(y, x)) / step)) if y < oh and x < cols else 0) + zw & 255
    I = level(0, 0, nx, D, 1, 1, 2, s0=R(P), p0=hl(0, R(P * nx)))
    I += level(0, 1, ow, 1, yt, ny, 11, ctl=0x200000, s0=sw, p0=hl(W * sh, 0), p1=W * sh * yt << 4)
    more = sh < kh and ny > 1
    I += level(0, 2, kw, kh, 1, 1, 9, tot=ow * K * (yt + (kh - 1) // sh if more else yt) - 1, ctl=0x40400000 | nin - 1 << 24, s0=1, p0=hl(1, W), p2=0x80)
    I += level(1, 0, nx, D, 1, 1, 2, ctl=0x80000000, s0=size * ny % 2048, p0=hl(0, size * ny * nx % 2048))
    # strides of the weights are in bytes here; 16 bits each, one after the other from bit 1 of s
    I += level(1, 1, ow, 1, yt, ny, 11, ctl=0x80100000, s1=2 * K | (row & 1) << 17, p0=row >> 1 | (row & 1) << 15 | row >> 1 << 16, p1=size << 4)
    I += level(1, 2, kw, kh, 1, 1, 9, tot=part * K - 1, ctl=0xc1800000, s1=2 | (kw & 1) << 17, p0=kw >> 1 | (K & 1) << 31, p1=K >> 1, p2=0x80)
    if more: again(I, part * K, 6); again(I, part * K, 15)
    I += level(3, 0, D, 1, 1, 1, 2, s0=R(ow * oh2 * nx), s1=1)
    I += level(3, 1, 1, ow, oh2, nx, 25, tot=part - 1, ctl=0x40100000 | nout - 1 << 24, s0=1, s1=1, p0=hl(ow, 1), p1=R(ow * oh2) << 4, p2=0x80)
    I += [(0x7a1, 0xffffff80, 0x1018ff, 0x24000000), (0x7a1, 0xffffff80, 0x1068ff, 0x25000000), (0x2800021, 0xfd7fff80, 0x44610ff, 0x27000008), (0x2800061, 0xfd7fff80, 0x4c610ff, 0x27040008),
          (0x5000021, 0xfaffff80, 0xc0ff, 0x28000000), (0x11000000, 0x70000 | e2 << 5, 0, 0x28200000), (0x140000, 0xffebfffe, 0x4013, 0x29000000), (0x5000061, 0xfaffff80, 0xff, 0x2a000000),
          ((-z & 0xffff) << 16 | 0x1011, (z << 18 | -2 * zw & 0x3ffff | borrow(z)) & NONE, 0x80000 | m << 3 | sign(z), 0x2b000000), (1, 0, 0, 0x2b080000)] + END
    x = Layer(); x.code = I
    bw = load_const(0xa601, size, 2); bw[9] = bw[10] = 0; bw[15] = bw[17] = size; bw[18] = D - 1; bw[22] = nx * ny - 1
    if nx * ny > 1: bw[13] = bw[14] = size
    bo = store(0xa601, ow, yt, D, 1, part, 0x20000000, nout, nx); bo[12] = D - 1
    x.blocks = [(0, load_input(0x0810a641, w, D, Y, W, pads, nin, z, 1, nx, ow * sw), 'in'), (1, bw, 'weights'), (5, bo, 'out')]
    split(x.blocks[0][1], bo, w, D, Y, my, ny, pads[0])
    x.cmds = START + [BLK(0), BLK(1), BLK(5), 0x70409, CAL, 0x10404, 0x408, 0x10408, 0x50408, 0x402, 0x40404, 0x80404] + TAIL
    table = b''.join(b''.join(bytes([weight(b * yt + y, a * ow + i)]) * K for y in range(yt) for i in range(ow)).ljust(size * 32, b'\0') for a in range(nx) for b in range(ny))
    x.consts, x.shape, x.range, x.choice = (b'', table), (oh, cols, d, ow * nx), rng, dict(yt=yt, nx=nx)
    return x

def weight_pair(sa, sb):
    """Two 16 bit weights in the ratio of the scales. The stock compiler takes the same pair in 170 of 178 samples"""
    big, small = max(sa, sb), min(sa, sb)
    if big == small: return 1, 1
    r = f32(small / big); top = 65535
    while top * (1 + r) >= 16384: top = top * 7 // 8
    n = lambda m: rnd(f32(f32(m * r) + .5) - .5) or 1
    m = min(range(top, 0, -1), key=lambda m: abs(f32(n(m) / m) - r))         # the largest of the best
    return (m, n(m)) if sa >= sb else (n(m), m)

def slots(shape): return shape[0] * (shape[3] if len(shape) > 3 else shape[1]) * up(shape[2], 32)
def add_parts(N, ch):
    """slots of a part, number of parts"""
    a = ch.get('a') or min(up(N, 4) * 4, 256); return a, up(N, a)

def add(l, shape, rngs, ch, values):
    """Sum of two tensors. It takes them as lists of slots; the second starts gap slots after the first"""
    c = dict(ch); a, m = add_parts(slots(shape), c); gap = c.get('gap') or a * m; e = c.get('e') or 2; R = up(a, e)
    nin = c.get('nin') or min(8, 512 // a); nout = c.get('nout') or min(8, 1000 // a); tag = nout * a // 4
    if 'out_range' not in l: raise Unsupported('add without a range of the result')
    outr = l['out_range']; sa, sb = scale(rngs[0]), scale(rngs[1])
    wa, wb = c.get('w') or weight_pair(sa, sb)
    e1, e2, mul = requant(max(sa, sb) / max(wa, wb), 1, outr)
    I = level(0, 0, 2, R, m, 1, 0, tot=2 * R - 1, ctl=0xc0800000 | nin - 1 << 24, s0=2 * a, p0=hl(4 * a, 2 * e), p1=4 * a * m % 2048 << 4, p2=0x80)
    I += level(1, 0, 2, R, m, 1, 0, s0=2)
    I += level(2, 0, 1, R, m, 1, 0, tag=tag, s1=1)
    I += level(3, 0, R, nout, up(m, nout), 1, 24, tot=R - 1, ctl=0x40000000 | nout - 1 << 24, s0=e, s1=1, p0=hl(0, a), p2=0x80)
    I += [(0x7a1, 0xffffff80, 0x10a0ff if e == 2 else 0x1000ff, 0x24000000), (0x7a1, 0xffffff80, 0x10ff, 0x25000000), (0xa1, 0xffffff00, 0xd0ff, 0x26000000), (0xa1, 0xffffff00, 0x14618ff, 0x27000008),
          (0xe1, 0xffffff00, 0xc610ff, 0x27040008), (0x121, 0xfffffe80, 2 * e - 1 << 20 | 0x80ff, 0x28000000), (0x51000000, 0x70000 | e1 << 10 | e2 << 5, 0, 0x28200000),
          (4, 0xfffffffa, 0x4003, 0x29000000), (0x161, 0xfffffe80, 0xff, 0x2a000000), (0x111, zero(outr) << 18 & NONE, 0x80000 | mul << 3 | sign(zero(outr)), 0x2b000000), ((1 << 2 * e) - 1, 0, 0, 0x2b080000)] + END
    x = Layer(); x.code = I
    bi = [0] * 30; bi[0] = 0x78; bi[2] = 0x88601; bi[7] = NONE; bi[15] = gap; bi[16] = pair(a - 1); bi[17] = a; bi[18] = m - 1; bi[21] = pair(1); bi[29] = nin - 1
    if m > 1: bi[9] = bi[10] = a
    bb = load_const(0x38401, 4); bb[28] = tag * 128
    bo = [0] * 22; bo[0] = 0x58; bo[2] = 0x8609; bo[5] = NONE; bo[6] = bo[11] = a; bo[7] = a * m; bo[10] = bo[17] = pair(a - 1); bo[12] = m - 1; bo[18] = 0x20000000; bo[19] = nout - 1
    x.blocks = [(1, bi, 'in'), (2, bb, 'bias'), (0, load_const(0x38401, 4), 'weights'), (5, bo, 'out')]
    x.cmds = START + [BLK(1), BLK(2), BLK(0), BLK(5), 0x70409, CAL, 0x10404, 0x20408, 0x100404, 0x408, 0x40404, 0x10408, 0x50408, 0x402, 0x80404] + TAIL
    bias = -(zero(rngs[0]) * wa + zero(rngs[1]) * wb)
    x.consts = struct.pack('<32i', *[bias] * 32).ljust(256, b'\0'), struct.pack('<64h', *[wa] * 32 + [wb] * 32)
    x.shape, x.range, x.choice = tuple(shape), outr, dict(a=a, e=e, w=(wa, wb)); x.bytes = a * m * 32
    return x

OPS = {'conv': conv, 'dwconv': dwconv, 'maxpool': maxpool, 'avgpool': avgpool, 'add': add, 'concat': None}

# ---- container --------------------------------------------------------------------------------
def tensor_bytes(x):
    if getattr(x, 'bytes', 0): return x.bytes
    shape = x.shape; return shape[0] * shape[3] * up(shape[2], 32) * 32

CHUNK = 30720       # own choice; the longest chunk of the stock compiler has 30848 bytes

class Chunk:
    """Some layers with their code, blocks and commands"""
    def __init__(self): self.code, self.dma, self.cmds, self.count, self.ncmd, self.nblk = b'', [], [], 0, 0, 0
    def add(self, x):
        """-> [(channel, place of the block, role)]"""
        start = len(self.code); ins = list(x.code) + [(NONE,) * 4] * (1 - len(x.code) % 2); at = {}; blocks = []
        self.code += struct.pack('<12I', len(ins) * 16 + 48, *[0] * 7, 1, 0, 0, 0) + b''.join(struct.pack('<4I', *y) for y in ins)
        for chn, b, role in x.blocks: at[chn] = 4 * len(self.dma); blocks.append((chn, at[chn], role)); self.dma += b
        for y in x.cmds: self.cmds += [y[1], start if y[0] == 'cal' else at[y[1] >> 16]] if isinstance(y, tuple) else [y]
        self.ncmd += len(x.cmds); self.nblk += len(x.blocks); self.count += 1; return blocks
    def size(self, x):
        """length with one more layer"""
        words = len(self.code) // 4 + 12 + 4 * (len(x.code) | 1) + len(self.dma) + sum(len(b) for _, b, _ in x.blocks) + 16
        return up(up(words, 8) * 8 + len(self.cmds) + sum(2 if isinstance(y, tuple) else 1 for y in x.cmds), 8) * 32
    def pack(self, number, follow, length):
        self.dma_at = 64 + len(self.code); cmd_at = up(self.dma_at + 4 * len(self.dma), 32) * 32
        c = struct.pack('<16I', number, follow, 0x30000 | length, self.count << 16 | 3, 64, self.nblk << 16 | 2, self.dma_at, self.ncmd << 16 | 1, cmd_at, *[0] * 7) + self.code
        c = (c + struct.pack('<%dI' % len(self.dma), *self.dma)).ljust(cmd_at, b'\0') + struct.pack('<%dI' % len(self.cmds), *self.cmds)
        return c.ljust(up(len(c), 32) * 32, b'\0')

class Tensor:
    """at: 'in0', 'in1' .. or 'inter'; home: None or (tensor that holds it, offset in bytes, depth groups of the holder)"""
    layer = None
    def __init__(self, shape, rng, at='inter'): self.shape, self.range, self.at, self.home, self.size = tuple(shape), rng, at, None, 0
    def place(self): return (self.home[0], self.home[1]) if self.home else (self, 0)

def copy_layer(t, ch, out=None): return pool({'op': 'maxpool', 'k': [1, 1], 'stride': [1, 1]}, t.shape, t.range, ch or {}, out=out)

def pack(depths, rng):
    """1x1 convolution that moves channels: weight 1 from the place of a channel to its new place, else 0"""
    o = sum(depths); d = sum(up(x, 32) * 32 for x in depths); w = bytearray(d * o); at = new = 0
    for x in depths:
        for i in range(x): w[(at + i) * o + new + i] = 1
        at += up(x, 32) * 32; new += x
    return dict(op='conv', k=[1, 1], stride=[1, 1], out=o, w_range=[0, 255], out_range=rng, weights=list(w), bias='all:0')

def join(t, holder, offset, groups, ch, rng, steps):
    """Bring tensor t into the holder: its own layer writes there, or a copy is made. -> the tensor there"""
    if not ch and t.at == 'inter' and not t.home and (rng is None or list(t.range) == list(rng)): t.home = (holder, offset, groups); return t
    x = copy_layer(t, {} if ch in (None, True) else ch, rng); u = Tensor(x.shape, x.range); u.size = tensor_bytes(x); u.home = (holder, offset, groups); steps.append((x, [t], u)); return u

def joint_ranges(spec, T, choices):
    """A convolution that writes directly into the tensor of a concat uses the range of that tensor"""
    R = [t.range for t in T]; n = len(R); wide = {}; froms = [l.get('from', [n + i - 1 if i else 0]) for i, l in enumerate(spec['layers'])]
    for i, (l, src) in enumerate(zip(spec['layers'], froms)):
        r = [R[k] for k in src]; j = [min(a[0] for a in r), max(a[1] for a in r)]
        R.append(j if l['op'] == 'concat' else l.get('out_range', [-4, 4]) if l['op'] in ('conv', 'dwconv', 'add') else r[0])
        if l['op'] != 'concat': continue
        copies = ((choices or [None] * 99)[i] or {}).get('copies') or [None] * len(src)
        for k, c in zip(src, copies):
            if not c and k >= n and spec['layers'][k - n]['op'] in ('conv', 'dwconv') and sum(f.count(k) for f in froms) == 1: wide[k] = j
    return wide

def network(spec, choices=None, values=None, order=None, inter=None, cuts=None):
    """order: order of the relocation records; inter: offsets of the intermediate tensors in their
    buffer (default: one after the other). Inputs of a layer: 'from', numbers of tensors: first the
    network inputs, then the results of the layers. add and concat first make copies of their inputs
    where needed; choices of these: {'copies': [None or choices of the copy, ..], ...}
    cuts: how many layers each chunk has (default: as many as fit)"""
    if values is None: from htasample import values
    T = [Tensor(s, spec.get('in_ranges', {}).get(str(i), spec.get('in_range', [0, 1])), 'in%d' % i) for i, s in enumerate(spec['inputs'])]
    n = len(T); wide = joint_ranges(spec, T, choices); steps = []                      # steps: (layer, tensors read, tensor written)
    for i, l in enumerate(spec['layers']):
        if l['op'] not in OPS: raise Unsupported(l['op'])
        src = [T[k] for k in l.get('from', [len(T) - 1 if i else 0])]; c = (choices or [{}] * 99)[i] or {}
        if l['op'] in ('add', 'concat'):
            copies = c.get('copies') or [None] * len(src); c = {k: v for k, v in c.items() if k != 'copies'}; J = Tensor(src[0].shape, None); at = 0
            if l['op'] == 'add':
                if len(src) != 2 or src[0].shape[:3] != src[1].shape[:3]: raise Unsupported('add of different shapes')
                N = slots(copy_layer(src[0], copies[0]).shape if copies[0] or src[0].at != 'inter' else src[0].shape); a, m = add_parts(N, c); gap = c.get('gap') or a * m
                first = c.get('first', 0)       # the input that comes first in memory
                got = [join(t, J, 0 if k == first else gap * 32, 0, copies[k], None, steps) for k, t in enumerate(src)]
                if any(slots(t.shape) != N or t.shape != got[0].shape for t in got): raise Unsupported('add: rows of different length')
                J.size = (gap + a * m) * 32; x = add(l, got[0].shape, [t.range for t in (src[::-1] if first else src)], c, values)
                out = Tensor(x.shape, x.range); out.size = tensor_bytes(x); steps.append((x, [J], out)); T.append(out)
            else:
                if l.get('axis', 3) != 3: raise Unsupported('concat in another direction')
                rng = [min(t.range[0] for t in src), max(t.range[1] for t in src)]; D = sum(up(t.shape[2], 32) for t in src); W = set()
                for t, k in zip(src, copies):
                    s = join(t, J, at, D, k, rng, steps); at += s.shape[3] * up(t.shape[2], 32) * 32; W.add(s.shape[3])
                if len(W) > 1: raise Unsupported('concat: rows of different length')
                J.shape = s.shape[:2] + (sum(t.shape[2] for t in src),) + s.shape[3:]; J.range = rng; J.size = s.shape[0] * at
                if any(t.shape[2] % 32 for t in src[:-1]):      # close the gaps with a 1x1 convolution
                    J.shape = s.shape[:2] + (32 * D,) + s.shape[3:]
                    x = conv(pack([t.shape[2] for t in src], rng), J.shape, rng, c.get('pack') or {}, values)
                    out = Tensor(x.shape, x.range); out.size = tensor_bytes(x); steps.append((x, [J], out)); T.append(out); continue
                T.append(J)
                if i == len(spec['layers']) - 1:        # the output is always written by one layer
                    x = copy_layer(J, c); out = Tensor(x.shape, x.range); steps.append((x, [J], out))
            continue
        if n + i in wide: l = {**l, 'out_range': wide[n + i]}
        w = src[0].layer        # 16 bit values
        if w and l['op'] not in ('maxpool', 'dwconv'): raise Unsupported('16 bit values')
        x = wide_pool(l, w, c) if w and l['op'] == 'maxpool' else wide_dwconv(l, w, c, values) if w else OPS[l['op']](l, src[0].shape, src[0].range, c, values); x = x if isinstance(x, list) else [x]
        for y in x:
            out = Tensor(y.shape, y.range); out.size = tensor_bytes(y); steps.append((y, src[:1], out)); src = [out]
        if c.get('wide'): out.layer = y
        T.append(out)
    L = [s[0] for s in steps]; steps[-1][2].at = 'out'; mids = []; top = 0
    for x, src, out in steps:                   # place the intermediate tensors in the order in which they are written
        J = out.place()[0]
        if J.at == 'inter' and J not in mids: mids.append(J)
        if out.at == 'inter' and not any(J is q.place()[0] for s in steps for q in s[1]): raise Unsupported('several outputs')
        if out.home and out.home[2]:            # a part of the depth of a larger tensor
            b = next(b for _, b, role in x.blocks if role == 'out'); own = up(out.shape[2], 32)
            if len(b) != 22 or b[8] % own: raise Unsupported('concat: output block')
            b[8] = b[8] // own * out.home[2]; b[9] = b[9] // own * out.home[2]
    for k, J in enumerate(mids):
        J.offset = inter[k] if inter else top; top = max(top, J.offset + up(J.size, 1024) * 1024)
    def spot(t): J, o = t.place(); return (J.at, (J.offset if J.at == 'inter' else 0) + o)
    names = ['in%d' % i for i in range(n)]; first = {}
    consts, use = b'', {k: [] for k in names + ['out', 'inter', 'const']}; chunks = []; c = Chunk()
    for x, src, out in steps:
        if c.count == cuts[len(chunks)] if cuts else c.count and c.size(x) > CHUNK: chunks.append(c); c = Chunk()
        consts = consts.ljust(up(len(consts), 256) * 256, b'\0')
        for chn, loc, role in c.add(x):
            at = len(chunks), loc + 16
            if role in ('in', 'out'):
                k, v = spot(src[0] if role == 'in' else out); use[k].append((*at, v)); J, o = out.place()
                if role == 'out' and k == 'inter': first.setdefault(mids.index(J), (*at, o))
            else: use['const'].append((*at, len(consts) + (len(x.consts[0]) if role == 'weights' else 0)))
        if x.consts: consts += x.consts[0] + x.consts[1]
    chunks.append(c); body = b''; begin = []; sizes = [len(c.pack(0, 0, 0)) for c in chunks]
    for i, c in enumerate(chunks):
        begin.append(64 + len(body)); more = i + 1 < len(chunks)
        body += c.pack(i + 1, begin[i] + sizes[i] if more else 0, sizes[i + 1] if more else 0)
    place = lambda i, loc: chunks[i].dma_at + loc          # in the chunk
    order = order or [k for k in names + ['out', 'inter', 'const'] if use[k]]
    table = b''
    for i, k in enumerate(order):
        table += struct.pack('<HHIH', 10 + 18 * len(use[k]), i, 0, len(use[k])) + b''.join(struct.pack('<IHHHII', c + 1, 4, 32, 0, place(c, loc), v) for c, loc, v in use[k])
    table = table.ljust(up(len(table), 32) * 32, b'\0'); nrec = len(order); csz = len(body)
    head_ = struct.pack('<16I', 0x72417453, 64, 0x20001, 64 + csz + 130 * nrec + len(table), len(chunks), sizes[0], max(sizes), 64 + csz + len(table), nrec, 130 * nrec, 64 + csz, nrec, len(table), 0, 0, 0)
    patches = {k: [(c + 1, place(c, loc)) for c, loc, v in x] for k, x in use.items()}
    use = {k: [(begin[c] + place(c, loc), v) for c, loc, v in x] for k, x in use.items()}        # places in the file
    return head_ + body + table, consts, dict(use=use, patches=patches, first_chunk=sizes[0], layers=L, order=order, inter_size=top, first=[(begin[c] + place(c, loc), o) for c, loc, o in map(first.get, range(len(mids)))])
