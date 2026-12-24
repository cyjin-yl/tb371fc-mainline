#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Broadcast TLB-invalidate storm for the TB371FC hang, without memory pressure.

One process per CPU, each with two threads, loops: mmap a small anonymous
region, touch every page, munmap it. Each munmap of a populated range on an
mm that has run on more than one CPU makes arm64 issue inner-shareable TLBI
(broadcast DVM to all cores and to DVM-snooping SMMUs) plus a DSB.  Memory use
stays tiny.

Usage: tlbstorm.py [seconds=180] [pages=64]
"""
import mmap, os, sys, threading, time

secs = int(sys.argv[1]) if len(sys.argv) > 1 else 180
pages = int(sys.argv[2]) if len(sys.argv) > 2 else 64
n = os.cpu_count() or 8

def loop(end, out):
    k = 0
    while time.time() < end:
        m = mmap.mmap(-1, pages * 4096)
        for off in range(0, pages * 4096, 4096):
            m[off] = 1
        m.close()
        k += 1
    out.append(k)

def work(cpu):
    os.sched_setaffinity(0, {cpu, (cpu + 1) % n})
    end = time.time() + secs
    out = []
    ts = [threading.Thread(target=loop, args=(end, out)) for _ in range(2)]
    for t in ts: t.start()
    for t in ts: t.join()
    print('TLBSTORM cpu%d unmaps=%d' % (cpu, sum(out)), flush=True)
    os._exit(0)

pids = []
for c in range(n):
    p = os.fork()
    if p == 0:
        work(c)
    pids.append(p)
print('TLBSTORM started %d procs x 2 threads, %d pages, %d s' % (n, pages, secs), flush=True)
for p in pids:
    os.waitpid(p, 0)
print('TLBSTORM done', flush=True)
