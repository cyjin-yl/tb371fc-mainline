#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
# Derive the ml13 "Android-aligned" DTS from the decompiled ml12z DTS.
# Usage: dts-android-align.py in.dts out.dts  (phandles are those of the ml12u build)
import re, sys
s = open(sys.argv[1]).read()

def block(start):
    i = s.index(start)
    # node block ends at the first line that closes at the node's indentation
    ind = s[s.rindex('\n', 0, i) + 1:i]
    j = s.index('\n' + ind + '};', i)
    return i, j

def edit(start, fn):
    global s
    i, j = block(start)
    b = fn(s[i:j])
    s = s[:i] + b + s[j:]

def nodecoh(b):
    # drop only the node's own dma-coherent (first-level property)
    return re.sub(r'\n\t\t\tdma-coherent;', '', b, count=1)

edit('iommu@15000000 {', nodecoh)
edit('iommu@3da0000 {', nodecoh)

def mdss(b):
    b = b.replace('interconnects = <0xd3 0x07 0x00 0x09 0x01 0x00 0xd3 0x08 0x00 0x09 0x01 0x00>;',
                  'interconnects = <0xd3 0x07 0x00 0x09 0x01 0x00 0xd3 0x08 0x00 0x09 0x01 0x00 0x08 0x02 0x03 0x37 0x11 0x03>;', 1)
    b = b.replace('interconnect-names = "mdp0-mem", "mdp1-mem";',
                  'interconnect-names = "mdp0-mem", "mdp1-mem", "cpu-cfg";', 1)
    b = re.sub(r'\n\t\t\tresets = <0x02 0x00>;', '', b, count=1)
    assert 'cpu-cfg' in b and 'resets = <0x02 0x00>' not in b
    return b
edit('display-subsystem@ae00000 {', mdss)

def pcie(b):
    assert 'interconnects' not in b.split('\n\t\t\t\t')[0]
    return b.replace('\n\t\t\tresets = <0x03 0x04>;',
        '\n\t\t\tinterconnects = <0x4b 0x06 0x00 0x09 0x01 0x00 0x08 0x02 0x03 0x37 0x19 0x03>;'
        '\n\t\t\tinterconnect-names = "pcie-mem", "cpu-pcie";'
        '\n\t\t\tresets = <0x03 0x04>;', 1)
edit('pcie@1c00000 {', pcie)

def reg(ph):
    m = re.search(r'\n(\t+)[a-z0-9-]+ \{[^{}]*?phandle = <%s>;' % ph, s)
    assert m, ph
    i = m.start() + 1
    return s[i:s.index('};', i)]

for ph in ('0xc7', '0xc8'):
    old = reg(ph)
    new = old.replace('\t\t\t\t\tregulator-allow-set-load;\n', '')
    new = new.replace("regulator-allowed-modes = <0x01 0x03>;", "regulator-allowed-modes = <0x03>;")
    if 'regulator-always-on' not in new:
        new = new.replace('\t\t\t\t\tphandle = <%s>;' % ph, '\t\t\t\t\tregulator-always-on;\n\t\t\t\t\tphandle = <%s>;' % ph)
    s = s.replace(old, new, 1)
    print(new)

def refgen(b):
    return b.replace('compatible = "qcom,sm8250-refgen-regulator";',
        'compatible = "qcom,sm8250-refgen-regulator";\n\t\t\tregulator-enable-ramp-delay = <0x05>;\n\t\t\tregulator-always-on;', 1)
edit('regulator@88e7000 {', refgen)

open(sys.argv[2], 'w').write(s)
print('OK')
