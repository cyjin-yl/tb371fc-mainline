#!/usr/bin/env python3
"""Prepare the files the boot menu needs to kexec the stock recovery.

usage: prepare-stock-recovery.py RECOVERY_IMG ANDROID_FDT OUTDIR

RECOVERY_IMG     the stock recovery_a image (boot image header v2), e.g. the
                 backup taken before the first Linux flash
ANDROID_FDT      /sys/firmware/fdt read on stock Android: the device tree after
                 the bootloader merged the DTBO and applied its fixups
                 (memory, serial number, board ids)
OUTDIR gets Image (uncompressed arm64), initrd, dtb and cmdline (the stock
image's own arguments only). pack.sh bundles it into the recovery_a image
with STOCK_RECOVERY=OUTDIR: the stock recovery belongs to the tablet, not to a
card. At boot the menu appends what the bootloader added to our own command
line (androidboot.*, the panel choice), so no device-specific argument is ever
stored in a file.

The DTB is the device's own (it carries its serial number property), so an
image built with it is device-local: never commit or publish that image.
"""
import pathlib
import struct
import sys
import zlib

DROP = ("androidboot.force_normal_boot=", "skip_initramfs")


def split_v2(d: bytes):
    if d[:8] != b"ANDROID!":
        sys.exit("not an Android boot image")
    ksz, _ka, rsz, _ra, ssz, _sa, _tags, page, ver, _os = struct.unpack_from("<10I", d, 8)
    if ver not in (1, 2):
        sys.exit(f"header v{ver} not handled")
    cmd = (d[64:64 + 512].rstrip(b"\0") + d[608:608 + 1024].rstrip(b"\0")).decode()
    pad = lambda n: (n + page - 1) // page * page
    o = page
    k = d[o:o + ksz]
    o += pad(ksz)
    r = d[o:o + rsz]
    return k, r, cmd


def raw_image(k: bytes) -> bytes:
    if k[:2] == b"\x1f\x8b":  # Image.gz, possibly with DTBs appended after the stream
        k = zlib.decompressobj(31).decompress(k)
    if k[56:60] != b"ARM\x64":
        sys.exit("kernel is not an arm64 Image after decompression (lz4 kernels are not handled)")
    size = struct.unpack_from("<Q", k, 16)[0]
    # an uncompressed Image-dtb also carries appended DTBs; image_size covers bss, so look for the FDT magic
    fdt = k.find(b"\xd0\x0d\xfe\xed", 64)
    return k[:fdt] if fdt > 0 and (size == 0 or fdt <= size) else k


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    img, fdt, out = sys.argv[1:]
    k, r, hdr_cmd = split_v2(pathlib.Path(img).read_bytes())
    d = pathlib.Path(fdt).read_bytes()
    if d[:4] != b"\xd0\x0d\xfe\xed":
        sys.exit("ANDROID_FDT is not a flattened device tree")
    args = [a for a in hdr_cmd.split() if not a.startswith(DROP)]
    o = pathlib.Path(out)
    o.mkdir(parents=True, exist_ok=True)
    image = raw_image(k)
    (o / "Image").write_bytes(image)
    (o / "initrd").write_bytes(r)
    (o / "dtb").write_bytes(d)
    (o / "cmdline").write_text(" ".join(args) + "\n")
    print(f"Image {len(image)} B, initrd {len(r)} B, dtb {len(d)} B, {len(args)} header arguments -> {o}")


if __name__ == "__main__":
    main()
