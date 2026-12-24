#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Find flag macros that share a bit with a sibling flag.

A board patch that adds `#define PREFIX_FOO BIT(n)` beside upstream flags
can collide when a newer kernel adds its own flag on the same bit.
On 7.3, DSI_PHY_7NM_QUIRK_TB371FC_CLK_CFG0 and DSI_PHY_7NM_QUIRK_V7_2 were
both BIT(5): SM8250 was programmed as a V7.2 PHY and the panel stayed black.

Usage: bitcheck.py KERNEL_TREE BASE_REV   (checks files changed since BASE_REV)
       bitcheck.py KERNEL_TREE -- FILE...
"""
import collections, pathlib, re, subprocess, sys

DEF = re.compile(r'^#define\s+([A-Z0-9_]+)\s+(?:BIT|BIT_ULL)\((\d+)\)')

def stem(name):
    # DSI_PHY_7NM_QUIRK_V4_1 -> DSI_PHY_7NM_QUIRK; FOO_BAR_BAZ -> FOO_BAR
    for key in ('_QUIRK_', '_FLAG_', '_CAP_', '_FEATURE_'):
        if key in name:
            return name.split(key, 1)[0] + key[:-1]
    return name.rsplit('_', 1)[0]

def added_names(tree, rev, path):
    """Macro names our patches add to PATH (None: no base, report all)."""
    if rev is None:
        return None
    diff = subprocess.run(['git', '-C', str(tree), 'diff', rev, '--', path],
                          capture_output=True, text=True).stdout
    return {m.group(1) for l in diff.splitlines() if l.startswith('+')
            for m in [DEF.match(l[1:])] if m}

def check(path, ours=None):
    groups = collections.defaultdict(lambda: collections.defaultdict(list))
    text = pathlib.Path(path).read_text(errors='replace')
    for no, line in enumerate(text.splitlines(), 1):
        m = DEF.match(line)
        if m:
            groups[stem(m.group(1))][int(m.group(2))].append((m.group(1), no))
    bad = 0
    for bits in groups.values():
        for bit, names in sorted(bits.items()):
            if len({n for n, _ in names}) > 1 and (
                    ours is None or any(n in ours for n, _ in names)):
                bad += 1
                print(f'{path}: BIT({bit}) shared by ' +
                      ', '.join(f'{n} (line {l})' for n, l in names))
    return bad

def main():
    tree = pathlib.Path(sys.argv[1])
    rev = None
    if sys.argv[2] == '--':
        files = sys.argv[3:]
    else:
        rev = sys.argv[2]
        out = subprocess.run(['git', '-C', str(tree), 'diff', '--name-only', sys.argv[2],
                              '--', '*.c', '*.h'], capture_output=True, text=True, check=True).stdout
        files = [str(tree / f) for f in out.split()]
    files = [f if pathlib.Path(f).is_absolute() else str(tree / f) for f in files]
    files = [f for f in files if pathlib.Path(f).exists()]
    bad = sum(check(f, added_names(tree, rev, pathlib.Path(f).relative_to(tree)))
              for f in files)
    print(f'bitcheck: {len(files)} files, {bad} collisions')
    sys.exit(1 if bad else 0)

main()
