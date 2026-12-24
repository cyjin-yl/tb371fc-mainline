#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Join a split Qualcomm PIL image (NAME.mdt + NAME.bNN) into one ELF (.mbn).

Android keeps DSP and video firmware split: an .mdt (ELF header, program
headers and the signature segment) plus one .bNN file per loadable segment.
Mainline loads either form, but a single .mbn is the layout linux-firmware and
distributions use (qcom/<soc>/<vendor>/<device>/*.mbn), and the kernel then
needs no extra files next to it. Each segment is written at its p_offset, so
the result is the image the signing tool produced; the signature is unchanged.

    pil-squash.py NAME.mdt OUT.mbn
"""
import struct
import sys


def squash(mdt, out):
    base = mdt[:-4]
    h = open(mdt, "rb").read()
    if h[:4] != b"\x7fELF":
        sys.exit(f"{mdt}: not an ELF header")
    is64 = h[4] == 2
    if is64:
        phoff, = struct.unpack_from("<Q", h, 0x20)
        phentsize, phnum = struct.unpack_from("<HH", h, 0x36)
    else:
        phoff, = struct.unpack_from("<I", h, 0x1c)
        phentsize, phnum = struct.unpack_from("<HH", h, 0x2a)
    img = bytearray(h)
    for i in range(phnum):
        o = phoff + i * phentsize
        if is64:
            _, _, p_offset, _, _, p_filesz = struct.unpack_from("<IIQQQQ", h, o)
        else:
            _, p_offset, _, _, p_filesz = struct.unpack_from("<IIIII", h, o)
        if not p_filesz:
            continue
        try:
            seg = open(f"{base}.b{i:02d}", "rb").read()
        except FileNotFoundError:
            # segments already inside the .mdt (header, hash) have no .bNN
            if p_offset + p_filesz <= len(h):
                continue
            sys.exit(f"{base}.b{i:02d} missing")
        if len(seg) != p_filesz:
            sys.exit(f"{base}.b{i:02d}: {len(seg)} bytes, header says {p_filesz}")
        end = p_offset + len(seg)
        if len(img) < end:
            img.extend(b"\0" * (end - len(img)))
        img[p_offset:end] = seg
    open(out, "wb").write(img)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    squash(sys.argv[1], sys.argv[2])
