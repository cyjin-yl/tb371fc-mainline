#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Prepare the stock recovery for bundling into the recovery_a image.

usage: prepare-stock-recovery.py RECOVERY_IMG ANDROID_FDT OUTDIR

RECOVERY_IMG     the stock recovery_a image, e.g. the backup taken before the
                 first Linux flash (the whole 100 MiB partition is fine)
ANDROID_FDT      /sys/firmware/fdt read on stock Android: the device tree after
                 the bootloader merged the DTBO and applied its fixups
                 (memory, serial number, board ids)

OUTDIR gets recovery.img, cut to what its header describes (the partition's
padding and AVB footer dropped), and fdt. pack.sh bundles both with
STOCK_RECOVERY=OUTDIR: the stock recovery belongs to the tablet, not to a
card. The menu starts it like any other boot image (see src/bootimg.rs), with
this tree instead of the image's own DTB, and appends what the bootloader
added to our command line, so no device-specific argument is stored.

The tree is the device's own (it carries its serial number property), so an
image built with it is device-local: never commit or publish that image.
"""
import pathlib
import struct
import sys


def used_length(d: bytes) -> int:
    if d[:8] != b"ANDROID!":
        sys.exit("not an Android boot image")
    ver = struct.unpack_from("<I", d, 40)[0]
    up = lambda n, p: (n + p - 1) // p * p
    if ver >= 3:
        k, r = struct.unpack_from("<2I", d, 8)
        return 4096 + up(k, 4096) + up(r, 4096)
    k, _, r, _, s, _, _, page = struct.unpack_from("<8I", d, 8)
    dtbo = struct.unpack_from("<I", d, 1632)[0] if ver >= 1 else 0
    dtb = struct.unpack_from("<I", d, 1648)[0] if ver >= 2 else 0
    return page + sum(up(n, page) for n in (k, r, s, dtbo, dtb))


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    img, fdt, out = sys.argv[1:]
    d = pathlib.Path(img).read_bytes()
    n = used_length(d)
    f = pathlib.Path(fdt).read_bytes()
    if f[:4] != b"\xd0\x0d\xfe\xed":
        sys.exit("ANDROID_FDT is not a flattened device tree")
    o = pathlib.Path(out)
    o.mkdir(parents=True, exist_ok=True)
    (o / "recovery.img").write_bytes(d[:n])
    (o / "fdt").write_bytes(f)
    print(f"recovery.img {n} B (of {len(d)}), fdt {len(f)} B -> {o}")


if __name__ == "__main__":
    main()
