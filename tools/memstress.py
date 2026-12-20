#!/usr/bin/env python3
"""Pure memory-pressure control for the TB371FC hang.

Allocates anonymous memory in 64 MiB chunks until MemFree falls below a
target, keeps touching it so kswapd keeps reclaiming, holds for a while,
then exits.  No GPU, display or Firefox involved: run it with gdm stopped.

Usage: memstress.py [free_target_MiB=150] [hold_s=180]
"""
import mmap, sys, time

target = int(sys.argv[1]) if len(sys.argv) > 1 else 150
hold = int(sys.argv[2]) if len(sys.argv) > 2 else 180
CH = 64 << 20

def meminfo():
    d = {}
    for l in open('/proc/meminfo'):
        k, v = l.split(':')
        d[k] = int(v.split()[0]) >> 10
    return d

def touch(m):
    for off in range(0, CH, 4096):
        m[off] = (m[off] + 1) & 0xff

chunks = []
while meminfo()['MemFree'] > target and meminfo()['MemAvailable'] > 2 * target:
    m = mmap.mmap(-1, CH)
    touch(m)
    chunks.append(m)
    mi = meminfo()
    print('MEMSTRESS alloc=%dM free=%dM avail=%dM' % (len(chunks) * 64, mi['MemFree'], mi['MemAvailable']), flush=True)

end = time.time() + hold
while time.time() < end:
    for m in chunks:
        touch(m)
    mi = meminfo()
    print('MEMSTRESS hold free=%dM avail=%dM swapfree=%dM' % (mi['MemFree'], mi['MemAvailable'], mi['SwapFree']), flush=True)
print('MEMSTRESS done', flush=True)
