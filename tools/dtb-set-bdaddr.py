#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Write a Bluetooth address into a DTB's local-bd-address placeholder.

    tools/dtb-set-bdaddr.py DTB ADDRESS_FILE OUT_DTB

The board DT carries `local-bd-address = [00 00 00 00 00 00]` on the QCA6390
node, the upstream convention for a bootloader to fill. The stock ABL does not,
so the image build does: btqca then gives the controller this address itself,
on any distribution. ADDRESS_FILE holds the address as shown by Android
(AA:BB:CC:DD:EE:FF), as written by tools/extract-firmware.sh. The property is
stored least significant byte first. The address is device-local: the patched
DTB goes only into this tablet's image.
"""
import re
import struct
import sys

FDT_BEGIN_NODE, FDT_END_NODE, FDT_PROP, FDT_NOP, FDT_END = 1, 2, 3, 4, 9


def main():
    dtb_path, addr_path, out_path = sys.argv[1:4]
    text = open(addr_path).read().strip()
    if not re.fullmatch(r"[0-9A-Fa-f]{2}(:[0-9A-Fa-f]{2}){5}", text):
        sys.exit(f"{addr_path}: not an address of the form AA:BB:CC:DD:EE:FF")
    value = bytes(reversed(bytes.fromhex(text.replace(":", ""))))

    dtb = bytearray(open(dtb_path, "rb").read())
    magic, _, off_struct, off_strings = struct.unpack_from(">IIII", dtb, 0)
    if magic != 0xD00DFEED:
        sys.exit(f"{dtb_path}: not a DTB")

    def name_at(off):
        return dtb[off:dtb.index(0, off)].decode()

    hits, pos = [], off_struct
    while True:
        (tok,) = struct.unpack_from(">I", dtb, pos)
        pos += 4
        if tok == FDT_BEGIN_NODE:
            pos = (dtb.index(0, pos) + 4) & ~3
        elif tok == FDT_PROP:
            length, nameoff = struct.unpack_from(">II", dtb, pos)
            pos += 8
            if name_at(off_strings + nameoff) == "local-bd-address" and length == 6:
                hits.append(pos)
            pos = (pos + length + 3) & ~3
        elif tok in (FDT_END_NODE, FDT_NOP):
            pass
        elif tok == FDT_END:
            break
        else:
            sys.exit(f"{dtb_path}: bad token {tok} at {pos - 4}")

    if len(hits) != 1:
        sys.exit(f"{dtb_path}: expected one 6-byte local-bd-address, found {len(hits)}")
    dtb[hits[0]:hits[0] + 6] = value
    open(out_path, "wb").write(dtb)


if __name__ == "__main__":
    main()
