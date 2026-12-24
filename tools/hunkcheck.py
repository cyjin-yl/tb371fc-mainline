#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Find series hunks that a fuzzy patch or a merge put in the wrong place.

For each file the old series changes, split three copies into top-level items
(functions, structs, tables, exports), named by what they define:

  OLD_VANILLA   the old upstream release (e.g. vanilla 6.12.114)
  OLD_PORTED    the same release with the series (the tree the device ran)
  NEW_PORTED    the new release with the series imported (e.g. 7.3.9 + series)

Every non-trivial line the series adds to an item must turn up in the same item of
NEW_PORTED. A line that turns up only in another item is MISPLACED: the bug class a
fuzzy hunk causes, and one that can still compile. A line found nowhere is MISSING,
which is fine where the new release replaced it on purpose: read and decide.

No compiler, no build tree, about a second for a whole series.

Usage: hunkcheck.py OLD_VANILLA OLD_PORTED NEW_PORTED file...
"""
import re, sys
from collections import Counter

NAME = [re.compile(r'^(?:static\s+)?(?:const\s+)?(?:struct|union|enum)\s+(\w+)\s*\{'),
        re.compile(r'(\w+)\s*\[[^\]]*\]\s*=\s*\{'),             # tables
        re.compile(r'(\w+)\s*=\s*\{'),                           # initialised objects
        re.compile(r'^#define\s+(\w+)'),
        re.compile(r'(\w+)\s*\(')]                               # functions, prototypes
SKIP = {'if', 'for', 'while', 'switch', 'sizeof', 'return', 'defined'}

def items(text):
    """Top-level items as {name: [lines]}. An item ends when its braces close or a
    statement ends at depth 0; comments above an item belong to it."""
    out, cur, depth, head, done = {}, [], 0, None, False
    def close():
        nonlocal cur, head, done
        if cur:
            key = head or ('@%d' % len(out))
            while key in out: key += "'"
            out[key] = cur
        cur, head, done = [], None, False
    for ln in text.split('\n'):
        if depth == 0 and done and ln.strip():
            close()
        cur.append(ln)
        code = re.sub(r'/\*.*?\*/|//.*', '', ln)
        st = code.strip()
        if depth == 0 and head is None and st and not st.startswith(('*', '/*', '#include', '#if', '#endif', '#else')):
            m = re.match(r'EXPORT_SYMBOL\w*\((\w+)\)', st)
            if m:
                head = 'EXPORT:' + m.group(1)
            else:
                for r in NAME:
                    m = r.search(code)
                    if m and m.group(1) not in SKIP:
                        head = m.group(1); break
        before = depth
        depth = max(depth + code.count('{') - code.count('}'), 0)
        if depth == 0 and (before > 0 or st.endswith(';') or (st.startswith('#') and not st.endswith('\\'))):
            done = True
    close()
    return out

def norm(l):
    return re.sub(r'\s+', ' ', l.strip())

def sig(n):
    return (len(n) >= 12 and not n.startswith(('*', '/*', '//'))
            and n not in ('return ret;', 'return 0;', 'if (ret)', 'break;', 'goto err;'))

def read(path):
    try:
        return open(path, errors='replace').read()
    except FileNotFoundError:
        return ''

def main():
    if len(sys.argv) < 5:
        sys.exit(__doc__)
    v, p, t = sys.argv[1:4]
    misplaced = missing = 0
    for f in sys.argv[4:]:
        iv, ip, it = items(read(f'{v}/{f}')), items(read(f'{p}/{f}')), items(read(f'{t}/{f}'))
        where, uniq = {}, Counter()
        for k, ls in it.items():
            for l in ls:
                where.setdefault(norm(l), set()).add(k)
        for ls in ip.values():
            for l in set(norm(x) for x in ls):
                uniq[l] += 1
        for k, ls in ip.items():
            added = Counter(n for n in map(norm, ls) if sig(n)) - Counter(map(norm, iv.get(k, [])))
            for l in added:
                homes = where.get(l, set())
                if k in homes:
                    continue
                if homes and k.startswith('@') and all(h.startswith('@') for h in homes):
                    continue  # unnamed declarations that only shifted position
                if homes and uniq[l] == 1:
                    misplaced += 1
                    print(f'MISPLACED {f}: [{k}] -> {sorted(homes)}: {l[:110]}')
                elif not homes:
                    missing += 1
                    print(f'MISSING   {f}: [{k}]: {l[:110]}')
    print(f'hunkcheck: {misplaced} misplaced, {missing} missing')

main()
