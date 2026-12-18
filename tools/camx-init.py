#!/usr/bin/env python3
# Write a sensor's init register table from a Qualcomm CamX sensor module (.bin),
# as little-endian (u16 addr, u16 val) pairs, the format the kernel driver loads
# (hi1339: /lib/firmware/hi1339/tb371fc-init.bin).
#
#   tools/camx-init.py MODULE.bin FIRST_REG OUT
#
# The module is a vendor file read from your own tablet: never commit it or OUT.
# CamX lays a register sequence out as one 80-byte record per register
# (id, addr, count; id+1, addr type, data type, op, x; id+2, delay), the records
# back to back, then the values 16 bytes apart. The init sequence is the block
# whose first register is FIRST_REG (0x0790 on the HI-1339 front module).
import struct, sys

if len(sys.argv) != 4:
    sys.exit('usage: camx-init.py MODULE.bin FIRST_REG OUT')
d = open(sys.argv[1], 'rb').read()
first = int(sys.argv[2], 0)
W = struct.unpack_from('<%dQ' % (len(d) // 8), d)
recs, i = [], 0
while i < len(W) - 10:
    a = W[i]
    if (0x10 < a < 0x100000 and W[i + 3] == a + 1 and W[i + 8] == a + 2
            and 1 <= W[i + 2] <= 64 and W[i + 4] in (1, 2) and W[i + 5] in (1, 2)):
        recs.append((8 * i, W[i + 1])); i += 10
    else:
        i += 1
blocks, cur = [], []
for r in recs:
    if cur and r[0] != cur[-1][0] + 80:
        blocks.append(cur); cur = []
    cur.append(r)
if cur:
    blocks.append(cur)
for b in blocks:
    if b[0][1] != first:
        continue
    p = b[-1][0] + 80 - 8
    if p + 16 * len(b) > len(d):
        sys.exit('truncated value table for the %#06x block' % first)
    out = b''.join(struct.pack('<HH', reg, struct.unpack_from('<Q', d, p + 16 * k)[0] & 0xffff)
                   for k, (_, reg) in enumerate(b))
    open(sys.argv[3], 'wb').write(out)
    print('%s: %d registers' % (sys.argv[3], len(b)))
    break
else:
    sys.exit('no register block starting at %#06x' % first)
