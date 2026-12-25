#!/bin/bash
# SPDX-License-Identifier: BSD-2-Clause-Patent
# The kernel for the UEFI image: ramdisk and command line built in, so that the
# signature covers them. See docs/uefi.md.
#
#   uefi/kernel.sh OUT RAMDISK.cpio.gz [extra words for the command line]
#
# OUT      a COPY of the build directory of tools/build.sh, with its certs/ (the
#          modules in the ramdisk are signed with that key); its .config is changed
# RAMDISK  from tools/mkramdisk.sh. It holds firmware of your tablet, and so does
#          the kernel afterwards: do not publish it.
# Then: uefi/build.sh disk OUT/arch/arm64/boot/Image uefi.disk KEYS
set -euo pipefail
R=$(cd "$(dirname "$0")/.." && pwd)
OUT=$(realpath "${1:?usage: kernel.sh OUT RAMDISK [words]}"); RD=$(realpath "${2:?}"); shift 2
SRC=${KERNEL_SRC:-$(realpath "$OUT/source")}
C=$SRC/scripts/config
"$C" --file "$OUT/.config" -e BLK_DEV_INITRD --set-str INITRAMFS_SOURCE "$RD" \
	--set-str CMDLINE "$(tr -d '\n' < "$R/configs/cmdline.txt")${*:+ $*}" -e CMDLINE_FROM_BOOTLOADER
make -C "$SRC" O="$OUT" ARCH=arm64 CROSS_COMPILE="${CROSS_COMPILE:-aarch64-linux-gnu-}" olddefconfig
make -C "$SRC" O="$OUT" ARCH=arm64 CROSS_COMPILE="${CROSS_COMPILE:-aarch64-linux-gnu-}" -j"${JOBS:-$(nproc)}" Image
