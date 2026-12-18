#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Strictly dry-run, non-flashing Android boot image v2 packager & verifier
for Lenovo TB371FC (Snapdragon 865 / SM8250).

Matches the exact stock `boot_a` AOSP `boot_img_hdr_v2` header layout
(1,660-byte header, 4,096-byte page size, 96 MiB = 100,663,296 B partition cap)
without external binaries or fastboot execution. Refuses to write to `/dev/*`
or any block/character device node.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import stat
import struct
import sys
from typing import Any

BOOT_MAGIC = b"ANDROID!"
BOOT_HEADER_VERSION_2 = 2
BOOT_HEADER_SIZE_V2 = 1660
BOOT_NAME_SIZE = 16
BOOT_ARGS_SIZE = 512
BOOT_EXTRA_ARGS_SIZE = 1024
BOOT_ID_SIZE = 32

# Stock Lenovo TB371FC `boot_a` v2 layout constants (verified read-only).
TB371FC_PAGE_SIZE = 4096
TB371FC_BASE = 0x00000000
TB371FC_KERNEL_OFFSET = 0x00008000
TB371FC_RAMDISK_OFFSET = 0x01000000
TB371FC_SECOND_OFFSET = 0x00000000
TB371FC_TAGS_OFFSET = 0x00000100
TB371FC_DTB_OFFSET = 0x01F00000
TB371FC_BOOT_PARTITION_BYTES = 96 * 1024 * 1024  # 100,663,296 bytes

DEFAULT_CMDLINE = "console=ttyMSM0,115200n8 earlycon=qcom_geni,0xa90000"


def align_up(size: int, page_size: int) -> int:
    if size <= 0:
        return 0
    return ((size + page_size - 1) // page_size) * page_size


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def ensure_safe_output_path(path: pathlib.Path) -> None:
    """Refuse block/char devices and any `/dev/` target so flashing cannot happen."""
    resolved = path.resolve(strict=False)
    for candidate in (path, resolved):
        parts = candidate.parts
        if len(parts) >= 2 and parts[0] == "/" and parts[1] == "dev":
            raise ValueError(f"Refusing to write boot image to device path: {candidate}")
    if path.exists():
        mode = path.lstat().st_mode
        if stat.S_ISBLK(mode) or stat.S_ISCHR(mode) or stat.S_ISFIFO(mode):
            raise ValueError(f"Refusing to write boot image to special file: {path}")


def compute_aosp_boot_id(
    kernel: bytes,
    ramdisk: bytes,
    second: bytes = b"",
    recovery_dtbo: bytes = b"",
    dtb: bytes = b"",
) -> bytes:
    """Compute the standard AOSP mkbootimg v2 SHA-1 `id[32]` field."""
    h = hashlib.sha1()
    for blob in (kernel, ramdisk, second):
        h.update(blob)
        h.update(struct.pack("<I", len(blob)))
    # AOSP mkbootimg v1/v2 appends recovery_dtbo and dtb with u32 lengths.
    h.update(recovery_dtbo)
    h.update(struct.pack("<I", len(recovery_dtbo)))
    h.update(dtb)
    h.update(struct.pack("<I", len(dtb)))
    return h.digest().ljust(BOOT_ID_SIZE, b"\x00")


def pack_boot_v2_bytes(
    kernel: bytes,
    ramdisk: bytes,
    dtb: bytes,
    *,
    cmdline: str = DEFAULT_CMDLINE,
    board_name: str = "",
    os_version: int = 0,
    page_size: int = TB371FC_PAGE_SIZE,
    base: int = TB371FC_BASE,
    kernel_offset: int = TB371FC_KERNEL_OFFSET,
    ramdisk_offset: int = TB371FC_RAMDISK_OFFSET,
    second_offset: int = TB371FC_SECOND_OFFSET,
    tags_offset: int = TB371FC_TAGS_OFFSET,
    dtb_offset: int = TB371FC_DTB_OFFSET,
    max_partition_bytes: int = TB371FC_BOOT_PARTITION_BYTES,
) -> bytes:
    """Build an AOSP `boot_img_hdr_v2` image in memory, enforcing partition bounds."""
    if not kernel:
        raise ValueError("Kernel payload must be non-empty")
    if not dtb:
        raise ValueError("DTB payload must be non-empty for header_version=2")
    if page_size not in (2048, 4096, 8192, 16384):
        raise ValueError(f"Unsupported page_size: {page_size}")

    name_b = board_name.encode("ascii")
    if len(name_b) >= BOOT_NAME_SIZE:
        raise ValueError(f"board_name exceeds {BOOT_NAME_SIZE - 1} ASCII bytes")
    cmd_b = cmdline.encode("ascii")
    if len(cmd_b) >= BOOT_ARGS_SIZE + BOOT_EXTRA_ARGS_SIZE:
        raise ValueError(
            f"cmdline exceeds {BOOT_ARGS_SIZE + BOOT_EXTRA_ARGS_SIZE - 1} ASCII bytes"
        )
    cmd_head = cmd_b[:BOOT_ARGS_SIZE].ljust(BOOT_ARGS_SIZE, b"\x00")
    cmd_extra = cmd_b[BOOT_ARGS_SIZE:].ljust(BOOT_EXTRA_ARGS_SIZE, b"\x00")

    boot_id = compute_aosp_boot_id(kernel, ramdisk, b"", b"", dtb)

    hdr = bytearray()
    hdr += BOOT_MAGIC
    hdr += struct.pack(
        "<10I",
        len(kernel),
        (base + kernel_offset) & 0xFFFFFFFF,
        len(ramdisk),
        (base + ramdisk_offset) & 0xFFFFFFFF,
        0,
        (base + second_offset) & 0xFFFFFFFF,
        (base + tags_offset) & 0xFFFFFFFF,
        page_size,
        BOOT_HEADER_VERSION_2,
        os_version & 0xFFFFFFFF,
    )
    hdr += name_b.ljust(BOOT_NAME_SIZE, b"\x00")
    hdr += cmd_head
    hdr += boot_id
    hdr += cmd_extra
    hdr += struct.pack("<IQ", 0, 0)  # recovery_dtbo_size, recovery_dtbo_offset
    hdr += struct.pack("<I", BOOT_HEADER_SIZE_V2)
    hdr += struct.pack("<IQ", len(dtb), base + dtb_offset)
    if len(hdr) != BOOT_HEADER_SIZE_V2:
        raise RuntimeError(f"Internal header length error: {len(hdr)}")

    out = bytearray()
    out += hdr
    out += b"\x00" * (page_size - len(hdr))
    for blob in (kernel, ramdisk, dtb):
        if blob:
            out += blob
            pad = align_up(len(blob), page_size) - len(blob)
            if pad:
                out += b"\x00" * pad

    if len(out) > max_partition_bytes:
        raise ValueError(
            f"Packed boot image ({len(out)} B) exceeds partition limit ({max_partition_bytes} B)"
        )
    return bytes(out)


def parse_and_verify_boot_v2(
    data: bytes,
    *,
    max_partition_bytes: int = TB371FC_BOOT_PARTITION_BYTES,
    require_tb371fc_offsets: bool = True,
) -> dict[str, Any]:
    """Parse and strictly validate an Android boot image v2 byte buffer."""
    if len(data) < BOOT_HEADER_SIZE_V2:
        raise ValueError(f"Buffer shorter than v2 header ({len(data)} < {BOOT_HEADER_SIZE_V2})")
    if data[:8] != BOOT_MAGIC:
        raise ValueError(f"Invalid boot image magic: {data[:8]!r}")

    (
        ksize,
        kaddr,
        rsize,
        raddr,
        ssize,
        saddr,
        taddr,
        psize,
        hver,
        osver,
    ) = struct.unpack_from("<10I", data, 8)
    name = data[48:64].split(b"\x00", 1)[0].decode("ascii", "replace")
    cmd_head = data[64:576].split(b"\x00", 1)[0]
    boot_id = data[576:608]
    cmd_extra = data[608:1632].split(b"\x00", 1)[0]
    dtbo_size, dtbo_off = struct.unpack_from("<IQ", data, 1632)
    hsize, = struct.unpack_from("<I", data, 1644)
    dtb_size, dtb_addr = struct.unpack_from("<IQ", data, 1648)

    if hver != BOOT_HEADER_VERSION_2:
        raise ValueError(f"Expected header_version=2, got {hver}")
    if hsize != BOOT_HEADER_SIZE_V2:
        raise ValueError(f"Expected header_size={BOOT_HEADER_SIZE_V2}, got {hsize}")
    if psize == 0 or (psize & (psize - 1)) != 0 or psize < 2048:
        raise ValueError(f"Invalid page_size: {psize}")
    if len(data) > max_partition_bytes:
        raise ValueError(f"Image size {len(data)} exceeds partition limit {max_partition_bytes}")

    expected_total = (
        psize
        + align_up(ksize, psize)
        + align_up(rsize, psize)
        + align_up(ssize, psize)
        + align_up(dtbo_size, psize)
        + align_up(dtb_size, psize)
    )
    if len(data) < expected_total:
        raise ValueError(f"Truncated boot image: {len(data)} < {expected_total}")

    if require_tb371fc_offsets:
        checks = (
            ("page_size", psize, TB371FC_PAGE_SIZE),
            ("kernel_addr", kaddr, TB371FC_BASE + TB371FC_KERNEL_OFFSET),
            ("ramdisk_addr", raddr, TB371FC_BASE + TB371FC_RAMDISK_OFFSET),
            ("tags_addr", taddr, TB371FC_BASE + TB371FC_TAGS_OFFSET),
            ("dtb_addr", dtb_addr, TB371FC_BASE + TB371FC_DTB_OFFSET),
        )
        for field, got, want in checks:
            if got != want:
                raise ValueError(
                    f"TB371FC boot v2 {field} mismatch: got 0x{got:x}, expected 0x{want:x}"
                )

    pos = psize
    k_blob = data[pos : pos + ksize]
    pos += align_up(ksize, psize)
    r_blob = data[pos : pos + rsize]
    pos += align_up(rsize, psize)
    s_blob = data[pos : pos + ssize]
    pos += align_up(ssize, psize)
    dtbo_blob = data[pos : pos + dtbo_size]
    pos += align_up(dtbo_size, psize)
    dtb_blob = data[pos : pos + dtb_size]

    expected_id = compute_aosp_boot_id(k_blob, r_blob, s_blob, dtbo_blob, dtb_blob)

    return {
        "schema": "tb371fc-boot-v2-receipt-v1",
        "dry_run_only": True,
        "flashed": False,
        "image_bytes": len(data),
        "expected_payload_bytes": expected_total,
        "partition_limit_bytes": max_partition_bytes,
        "partition_utilization_pct": round(len(data) * 100.0 / max_partition_bytes, 2),
        "image_sha256": sha256_bytes(data),
        "magic": BOOT_MAGIC.decode("ascii"),
        "header_version": hver,
        "header_size": hsize,
        "page_size": psize,
        "os_version_hex": f"0x{osver:08x}",
        "board_name": name,
        "cmdline": (cmd_head + cmd_extra).decode("ascii", "replace"),
        "kernel_size": ksize,
        "kernel_addr_hex": f"0x{kaddr:08x}",
        "kernel_sha256": sha256_bytes(k_blob),
        "ramdisk_size": rsize,
        "ramdisk_addr_hex": f"0x{raddr:08x}",
        "ramdisk_sha256": sha256_bytes(r_blob),
        "second_size": ssize,
        "second_addr_hex": f"0x{saddr:08x}",
        "tags_addr_hex": f"0x{taddr:08x}",
        "recovery_dtbo_size": dtbo_size,
        "recovery_dtbo_offset_hex": f"0x{dtbo_off:x}",
        "dtb_size": dtb_size,
        "dtb_addr_hex": f"0x{dtb_addr:08x}",
        "dtb_sha256": sha256_bytes(dtb_blob),
        "aosp_id_sha1_matches": (boot_id == expected_id),
    }


def verify_stock_dump_sha256(path: pathlib.Path, expected_sha256: str) -> dict[str, Any]:
    """Read-only SHA-256 verification helper for stock partition backup files."""
    expected = expected_sha256.strip().lower()
    if len(expected) != 64 or any(c not in "0123456789abcdef" for c in expected):
        raise ValueError(f"Invalid expected SHA-256 digest: {expected_sha256!r}")
    actual = sha256_file(path)
    if actual != expected:
        raise ValueError(f"Stock dump SHA-256 mismatch: got {actual}, expected {expected}")
    return {
        "path": path.name,
        "bytes": path.stat().st_size,
        "sha256": actual,
        "verified": True,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_pack = sub.add_parser("pack", help="Pack a dry-run boot.img v2 to a regular file")
    p_pack.add_argument("--kernel", type=pathlib.Path, required=True)
    p_pack.add_argument("--ramdisk", type=pathlib.Path, default=None)
    p_pack.add_argument("--dtb", type=pathlib.Path, required=True)
    p_pack.add_argument("--cmdline", default=DEFAULT_CMDLINE)
    p_pack.add_argument("--board", default="")
    p_pack.add_argument("--output", type=pathlib.Path, required=True)
    p_pack.add_argument("--receipt", type=pathlib.Path, default=None)

    p_ver = sub.add_parser("verify", help="Verify header & digests of an existing boot.img v2")
    p_ver.add_argument("image", type=pathlib.Path)
    p_ver.add_argument("--allow-custom-offsets", action="store_true")

    p_sha = sub.add_parser("verify-stock-sha256", help="Read-only SHA-256 check of a partition dump")
    p_sha.add_argument("dump", type=pathlib.Path)
    p_sha.add_argument("--expected-sha256", required=True)

    args = parser.parse_args(argv)
    if args.cmd == "pack":
        ensure_safe_output_path(args.output)
        kernel = args.kernel.read_bytes()
        ramdisk = args.ramdisk.read_bytes() if args.ramdisk else b""
        dtb = args.dtb.read_bytes()
        blob = pack_boot_v2_bytes(
            kernel, ramdisk, dtb, cmdline=args.cmdline, board_name=args.board
        )
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_bytes(blob)
        receipt = parse_and_verify_boot_v2(blob)
        if args.receipt:
            ensure_safe_output_path(args.receipt)
            args.receipt.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
        print(json.dumps(receipt, indent=2))
        return 0

    if args.cmd == "verify":
        receipt = parse_and_verify_boot_v2(
            args.image.read_bytes(),
            require_tb371fc_offsets=not args.allow_custom_offsets,
        )
        print(json.dumps(receipt, indent=2))
        return 0

    if args.cmd == "verify-stock-sha256":
        result = verify_stock_dump_sha256(args.dump, args.expected_sha256)
        print(json.dumps(result, indent=2))
        return 0

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
