#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
# Cut register tables out of a Qualcomm CamX sensor module (.bin), for the
# TB371FC camera drivers, which load them as firmware.
#
#   tools/camx-init.py MODULE.bin WHAT OUT
#   tools/camx-init.py --all CAMERA_DIR FIRMWARE_DIR
#
# WHAT   a register address (0x0790): the init sequence that starts with it, as
#        little-endian (u16 address, u16 value) pairs: hi1339/tb371fc-init.bin
#        hi1339-modes: the front sensor's modes   hi1339/tb371fc-modes.bin
#        s5k4h7:       the rear sensor's tables   s5k4h7/tb371fc-regs.bin
#        gt9772:       the rear lens settings     gt9772/tb371fc-regs.bin
#        The last three have the format of drivers/media/i2c/tb371fc-regfile.h.
# --all  make all four. CAMERA_DIR is the tablet's /vendor/lib64/camera (or a
#        copy), FIRMWARE_DIR for example /usr/lib/firmware.
#
# The module is a vendor file read from your own tablet: never commit it or OUT.
# CamX lays a register sequence out as one 80-byte record per register
# (id, addr, count; id+1, addr type, data type, op, x; id+2, delay), the records
# back to back, then the values 16 bytes apart.
#
# KNOWN has the SHA-256 sums of the tables the drivers were tested with. If a table
# of your module differs, the tool says so and writes it all the same.
import hashlib, os, struct, sys

FRONT = 'com.qti.sensormodule.AX6637_txd_hi1339_front.bin'
REAR = 'com.qti.sensormodule.AX6637_ofilm_s5k4h7_main.bin'
ALL = (  # what, module, output: as in boot/firmware.txt
    ('0x0790', FRONT, 'hi1339/tb371fc-init.bin'),
    ('hi1339-modes', FRONT, 'hi1339/tb371fc-modes.bin'),
    ('s5k4h7', REAR, 's5k4h7/tb371fc-regs.bin'),
    ('gt9772', REAR, 'gt9772/tb371fc-regs.bin'),
)
KNOWN = {
    'hi1339-modes 4208x3120':
        '90def1be29fbad6daa3ac5bfefc537f3bcadd9635cc645593ec9e7e90c57d06a',
    'hi1339-modes 4208x2368':
        'd98ae25c09ae6eb48212df9c3cc7ddfb03ee7573c6d4ebbbe22d1712bbb34c00',
    's5k4h7 0x0':
        'ea5dab4f7f405901a0a4209cdccc1a3dfe19b4d212e0d17052cf4761518a24a6',
    's5k4h7 3264x2448':
        '4d8aa92558111f642d971752d92d87ad5919a0d559043193f00f87251009e44d',
    's5k4h7 3264x1836':
        '476bfde51022f84db2a1a5d885abfe832e61d182c05036b3e2f1c60eb026cc8a',
    'gt9772 0x0':
        '5a3f817ed21c043f56fe9d1e1b557468266718a91315ba326d61aa35d66181ba',
}

def blocks(d):
    """The register sequences in the file: lists of (address, value)."""
    W = struct.unpack_from('<%dQ' % (len(d) // 8), d)
    recs, i = [], 0
    while i < len(W) - 10:
        a = W[i]
        if (0x10 < a < 0x100000 and W[i + 3] == a + 1 and W[i + 8] == a + 2
                and 1 <= W[i + 2] <= 64 and W[i + 4] in (1, 2) and W[i + 5] in (1, 2)):
            recs.append((8 * i, W[i + 1], W[i + 5])); i += 10
        else:
            i += 1
    out, cur = [], []
    for r in recs:
        if cur and r[0] != cur[-1][0] + 80:
            out.append(cur); cur = []
        cur.append(r)
    if cur:
        out.append(cur)
    res = []
    for b in out:
        p = b[-1][0] + 80 - 8
        if p + 16 * len(b) <= len(d):
            res.append([(reg, struct.unpack_from('<Q', d, p + 16 * k)[0] & (0xffff if size == 2 else 0xff))
                        for k, (_, reg, size) in enumerate(b)])
    return res

def pairs(t):
    return b''.join(struct.pack('<HH', *x) for x in t)

def sha(t):
    return hashlib.sha256(pairs(t)).hexdigest()

def pick(name, cands):
    """One table out of the candidates: the known one, else the only one."""
    uniq = {sha(t): t for t in cands}
    if not uniq:
        raise ValueError('%s: not found in the module' % name)
    if KNOWN[name] in uniq:
        return uniq[KNOWN[name]], True
    if len(uniq) > 1:
        raise ValueError('%s: %d different tables, none is the known one' % (name, len(uniq)))
    return next(iter(uniq.values())), False

def regfile(value_size, tables):
    out = struct.pack('<4sBBH', b'TBRT', 1, value_size, len(tables))
    for (w, h), t in tables:
        out += struct.pack('<4H', w, h, len(t), 0) + pairs(t)
    return out

def make(what, d):
    """(file contents, summary) for one WHAT."""
    bl = blocks(d)
    if what == 'hi1339-modes':
        # 0x0b12 and 0x0b14: width and height of the picture
        size, modes = 2, [(4208, 3120), (4208, 2368)]
        found = {m: [t for t in bl if (dict(t).get(0x0b12), dict(t).get(0x0b14)) == m] for m in modes}
    elif what == 's5k4h7':
        # 0x034c to 0x034f: the same, one byte each
        size, modes = 1, [(0, 0), (3264, 2448), (3264, 1836)]
        def dim(t):
            g = dict(t).get
            return g(0x034c, 0) << 8 | g(0x034d, 0), g(0x034e, 0) << 8 | g(0x034f, 0)
        found = {m: [t for t in bl if dim(t) == m] for m in modes[1:]}
        # the common table; its "writes" to the read-only chip ID are left out
        found[0, 0] = [[x for x in t if x[0] > 1] for t in bl if {0x0b05, 0x3074, 0x3c32} <= set(dict(t))]
    elif what == 'gt9772':
        size, modes = 1, [(0, 0)]
        found = {(0, 0): [t for t in bl if t[0] == (0xed, 0xab)]}
    else:
        first = int(what, 0)
        for t in bl:
            if t[0][0] == first:
                return pairs(t), '%d registers' % len(t)
        raise ValueError('no register block starting at %#06x' % first)
    out, note = [], []
    for m in modes:
        t, known = pick('%s %dx%d' % ((what,) + m), found[m])
        if any(a > 0xffff for a, _ in t) or size == 1 and any(v > 0xff for _, v in t):
            raise ValueError('%s: values out of range' % what)
        out.append((m, t))
        note.append('%s %d registers, %s' % ('%dx%d' % m if any(m) else 'common', len(t),
                    'as tested' if known else 'NOT the table that was tested'))
    return regfile(size, out), '; '.join(note)

def write(path, data):
    os.makedirs(os.path.dirname(path) or '.', exist_ok=True)
    with open(path + '.new', 'wb') as f:
        f.write(data)
    os.replace(path + '.new', path)

def main(a):
    if len(a) != 3:
        sys.exit('usage: camx-init.py MODULE.bin WHAT OUT | camx-init.py --all CAMERA_DIR FIRMWARE_DIR')
    jobs = [tuple(a)]
    if a[0] == '--all':
        jobs = [(os.path.join(a[1], m), w, os.path.join(a[2], o)) for w, m, o in ALL]
    bad = 0
    for module, what, out in jobs:
        try:
            with open(module, 'rb') as f:
                data, note = make(what, f.read())
            write(out, data)
            print('%s: %s' % (out, note))
        except (OSError, ValueError) as e:
            print('%s: not made: %s' % (out, e), file=sys.stderr)
            bad = 1
    return bad

if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
