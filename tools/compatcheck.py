#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Check that every enabled device-tree node has a driver in a kernel build.

A rebase can drop a driver without any build error: a config symbol is
renamed or loses a dependency, a board driver is left out of the import, a
DT compatible changes upstream. The node then just stays unbound, and the
hardware is "gone" only on the device. This check finds those cases from the
build output alone, before anything is flashed.

    compatcheck.py DTB MODDIR [BASE_DTB BASE_MODDIR]

DTB          the board DTB of the build
MODDIR       its installed module dir (lib/modules/<release>), with
             modules.alias and modules.builtin.modinfo
BASE_*       the same for a kernel known to work (e.g. the 6.12 build)

With one build it lists every enabled node none of whose compatibles any
driver matches (many are fine: nodes a parent driver consumes, like
"simple-bus" children or regulators). With a baseline it lists only the
regressions: nodes the baseline drove and the new build does not, with the
module that drove them. That list should be empty.

Needs dtc (env DTC, default "dtc"; the kernel build has one in
scripts/dtc/dtc).
"""
import os
import re
import subprocess
import sys
from pathlib import Path

DTC = os.environ.get("DTC", "dtc")


def nodes(dtb):
    """[(path, [compatibles])] of nodes enabled in the DTB (parents too)."""
    src = subprocess.run([DTC, "-q", "-I", "dtb", "-O", "dts", dtb],
                         capture_output=True, text=True, check=True).stdout
    out, stack = [], []          # stack: [path, compatibles, enabled]
    for raw in src.splitlines():
        line = raw.strip()
        m = re.match(r'(?:[\w-]+:\s*)?([\w,.@+-]+|/)\s*\{$', line)
        if m:
            name = m.group(1)
            parent = stack[-1][0] if stack else ""
            path = "/" if name == "/" else (parent.rstrip("/") + "/" + name)
            stack.append([path, [], True])
            continue
        if line == "};":
            path, compat, enabled = stack.pop()
            if compat and enabled and all(s[2] for s in stack):
                out.append((path, compat))
            continue
        if not stack:
            continue
        m = re.match(r'compatible\s*=\s*(.*);$', line)
        if m:
            stack[-1][1] = re.findall(r'"([^"]*)"', m.group(1))
        m = re.match(r'status\s*=\s*"([^"]*)";$', line)
        if m:
            stack[-1][2] = m.group(1) in ("okay", "ok")
    return out


def drivers(moddir):
    """{compatible: module} from modules.alias and modules.builtin.modinfo."""
    found = {}

    def add(alias, mod):
        # of:N*T*C<compat>  or  of:N*T*C<compat>C*
        m = re.match(r'of:N\*T\*C(.*?)(?:C\*)?$', alias)
        if m:
            found.setdefault(m.group(1).replace("\\", ""), mod)

    d = Path(moddir)
    for line in (d / "modules.alias").read_text().splitlines():
        parts = line.split()
        if len(parts) == 3 and parts[0] == "alias":
            add(parts[1], parts[2])
    info = d / "modules.builtin.modinfo"
    if info.exists():
        for rec in info.read_bytes().split(b"\0"):
            m = re.match(rb'([\w-]+)\.alias=(.*)', rec)
            if m:
                add(m.group(2).decode(errors="replace"), m.group(1).decode() + " (built-in)")
    return found


def driven(nodelist, table):
    return {path: next((table[c] for c in compat if c in table), None)
            for path, compat in nodelist}


def main():
    a = sys.argv[1:]
    if len(a) not in (2, 4):
        sys.exit(__doc__)
    new_nodes = nodes(a[0])
    new = driven(new_nodes, drivers(a[1]))
    compat_of = dict(new_nodes)
    if len(a) == 2:
        miss = [p for p, mod in new.items() if mod is None]
        for p in miss:
            print(f"no driver: {p}  {' '.join(compat_of[p])}")
        print(f"compatcheck: {len(new)} enabled nodes, {len(miss)} without a driver")
        return
    base_nodes = nodes(a[2])
    base = driven(base_nodes, drivers(a[3]))
    base_compat = dict(base_nodes)
    lost = []
    for p, mod in base.items():
        if mod is None:
            continue
        if p not in new:
            lost.append(f"node gone:  {p}  ({' '.join(base_compat[p])}; was {mod})")
        elif new[p] is None:
            lost.append(f"no driver:  {p}  {' '.join(compat_of[p])}  (was {mod})")
    for line in lost:
        print(line)
    print(f"compatcheck: {sum(m is not None for m in base.values())} nodes driven "
          f"in the baseline, {len(lost)} lost")
    sys.exit(1 if lost else 0)


main()
