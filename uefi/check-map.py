#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause-Patent
"""Check the UEFI memory map of the TB371FC against the memory of the tablet.

usage: check-map.py PlatformMemoryMapLib.c [board.dtb]

Fails if two ranges overlap, if a range is outside the memory, if memory is
missing, or if a range that belongs to firmware is mapped or free. With a DTB it
also compares the list below with its reserved-memory (needs fdtget).
"""
import re
import subprocess
import sys

# What the boot loader reports in /memory, 8 GB model.
RAM = [(0x80000000, 0xbbb00000), (0xc0000000, 0x280000000)]

# Reserved, and the CPU must not touch it: no mapping at all.
LOCKED = [
    (0x80000000, 0x80600000, "hypervisor"),
    (0x80b00000, 0x85e00000, "removed"),
    (0x86200000, 0x8bf00000, "DSP firmware"),
    (0x8bf00000, 0x90500000, "CDSP secure heap"),
]
# Reserved, but the CPU may read it.
RESERVED = [
    (0x80700000, 0x80860000, "AOP"),
    (0x80860000, 0x80880000, "command DB"),
    (0x80880000, 0x80894000, "XBL log"),
    (0x80900000, 0x80b00000, "SMEM"),
    (0x9c000000, 0x9e400000, "splash, panel timing"),
    (0xb0000000, 0xb0080000, "boot log"),
]
# The boot loader's kernel, device tree and ramdisk. In use while UEFI runs.
LOADER = (0xa0000000, 0xb0000000)

ENTRY = re.compile(r'\{\s*"([^"]+)"\s*,\s*(0x[0-9a-fA-F]+)\s*,\s*(0x[0-9a-fA-F]+)\s*,'
                   r'\s*(\w+)\s*,\s*(\w+)\s*,\s*(\w+)\s*,\s*(\w+)\s*,\s*(\w+)\s*\}')


def read_map(path):
    text = re.sub(r"/\*.*?\*/", "", open(path).read(), flags=re.S)
    text = re.sub(r"//.*", "", text)
    out = []
    for name, base, size, hob, _res, _cap, kind, _attr in ENTRY.findall(text):
        base, size = int(base, 16), int(size, 16)
        out.append((base, base + size, name, hob, kind))
    return sorted(out)


def overlap(a, b, c, d):
    return a < d and c < b


def main():
    bad = []
    entries = [e for e in read_map(sys.argv[1]) if e[0] >= 0x80000000]
    for x, y in zip(entries, entries[1:]):
        if x[1] > y[0]:
            bad.append(f"{x[2]} and {y[2]} overlap at {y[0]:#x}")
    # The registers below 0x80000000 are not looked at.
    memory = entries
    for lo, hi, name, _hob, _kind in memory:
        if not any(a <= lo and hi <= b for a, b in RAM):
            bad.append(f"{name} {lo:#x}-{hi:#x} is not memory of this tablet")
    for a, b in RAM:
        at = a
        for lo, hi, name, _hob, _kind in memory:
            if hi <= a or lo >= b:
                continue
            if lo > at:
                bad.append(f"missing {at:#x}-{lo:#x}")
            at = max(at, hi)
        if at < b:
            bad.append(f"missing {at:#x}-{b:#x}")
    for lo, hi, name, hob, kind in memory:
        for a, b, what in LOCKED:
            if overlap(lo, hi, a, b) and (hob != "HobOnlyNoCacheSetting" or kind != "Reserv"):
                bad.append(f"{name}: {what} must be reserved and not mapped")
        for a, b, what in RESERVED:
            if overlap(lo, hi, a, b) and kind != "Reserv":
                bad.append(f"{name}: {what} must be reserved")
        if overlap(lo, hi, *LOADER) and kind == "Conv":
            bad.append(f"{name}: free, but the boot loader's data is in it")
    if len(sys.argv) > 2:
        def get(*args):
            return subprocess.run(["fdtget", *args], capture_output=True, text=True, check=True).stdout.split()
        known = LOCKED + RESERVED
        for node in get("-l", sys.argv[2], "/reserved-memory"):
            path = "/reserved-memory/" + node
            if "reg" not in get("-p", sys.argv[2], path):
                continue                        # placed by the kernel itself
            v = [int(x, 16) for x in get("-t", "x", sys.argv[2], path, "reg")]
            lo = v[0] << 32 | v[1]
            hi = lo + (v[2] << 32 | v[3])
            if not any(a <= lo and hi <= b for a, b, _ in known):
                bad.append(f"device tree reserves {lo:#x}-{hi:#x}, not in the list of this script")
    for line in bad:
        print("map:", line)
    print(f"map: {len(entries)} ranges, {len(bad)} faults")
    return bool(bad)


if __name__ == "__main__":
    sys.exit(main())
