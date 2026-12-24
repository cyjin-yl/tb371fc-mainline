#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""All-core memory-traffic load for the TB371FC hang, without memory pressure.

Starts one worker per CPU. Each worker owns a private anonymous buffer and
keeps copying halves of it into each other (memmove through bytes slices),
which streams through L1/L2/L3/LLCC to DDR on every core at once. The buffer
size per worker is small enough that MemFree stays high: no reclaim.

Usage: membw.py [MiB_per_worker=64] [seconds=180] [cpus=all, e.g. 0-3 or 4,5,6,7]
"""
import mmap, os, sys, time

mib = int(sys.argv[1]) if len(sys.argv) > 1 else 64
secs = int(sys.argv[2]) if len(sys.argv) > 2 else 180
n = os.cpu_count() or 8

def parse(spec):
    out = []
    for part in spec.split(','):
        a, _, b = part.partition('-')
        out += range(int(a), int(b or a) + 1)
    return out

cpus = parse(sys.argv[3]) if len(sys.argv) > 3 else list(range(n))

def work(cpu):
    os.sched_setaffinity(0, {cpu})
    size = mib << 20
    half = size // 2
    m = mmap.mmap(-1, size, flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS)
    m[:] = os.urandom(1 << 20) * mib
    end = time.time() + secs
    rounds = 0
    while time.time() < end:
        m[:half] = m[half:]
        m[half:] = m[:half]
        rounds += 1
    print('MEMBW cpu%d rounds=%d' % (cpu, rounds), flush=True)
    os._exit(0)

pids = []
for c in cpus:
    p = os.fork()
    if p == 0:
        work(c)
    pids.append(p)
print('MEMBW started %d workers x %d MiB for %d s' % (len(cpus), mib, secs), flush=True)
for p in pids:
    os.waitpid(p, 0)
print('MEMBW done', flush=True)
