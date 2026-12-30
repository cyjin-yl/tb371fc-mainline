#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Build the boot ramdisk (boot menu + init) from parts, with nothing device-local in the repo.
#
#   tools/mkramdisk.sh OUT RAMDISK
#
# OUT      the kernel build directory from tools/build.sh, or an unpacked kernel release
# RAMDISK  the gzip'd cpio to write
#
# Environment (all required unless noted):
#   BUSYBOX   a static aarch64 busybox
#   BOOTMENU  tb-bootmenu, static aarch64 (tools/tb-bootmenu)
#   FIRMWARE  the tree made by tools/extract-firmware.sh
#   LVM       optional: static aarch64 lvm (Alpine's lvm2-static has /usr/sbin/lvm.static), for
#             root file systems on logical volumes
#   GT        optional: static aarch64 gt (libusbgx) for the USB gadget shell
#   KERNEL_SRC optional: the source tree, for modules_install (default: OUT's source link)
set -euo pipefail
R=$(cd "$(dirname "$0")/.." && pwd)
OUT=$(realpath "${1:?usage: mkramdisk.sh OUT RAMDISK}")
RD=$(realpath -m "${2:?usage: mkramdisk.sh OUT RAMDISK}")
: "${BUSYBOX:?} ${BOOTMENU:?} ${FIRMWARE:?}"
REL=$(cat "$OUT/include/config/kernel.release")
X=$(mktemp -d); trap 'chmod -R u+w "$X"; find "$X" -delete' EXIT

mkdir -p "$X"/{bin,dev,proc,sys,run,tmp,lib/firmware}
install -m 755 "$BUSYBOX" "$X/bin/busybox"
install -m 755 "$BOOTMENU" "$X/bin/tb-bootmenu"
[ -z "${LVM:-}" ] || install -m 755 "$LVM" "$X/bin/lvm"
[ -z "${GT:-}" ] || install -m 755 "$GT" "$X/bin/gt"
install -m 755 "$R/boot/init" "$X/init"
install -D -m 644 "$R/configs/cmdline.txt" "$X/etc/tb-image-cmdline"
cp -a "$FIRMWARE/." "$X/lib/firmware/"

# every module of this build: the boot menu hands them to the chosen system read-only
if [ -d "$OUT/lib/modules/$REL" ]; then
	mkdir -p "$X/lib/modules"
	cp -a "$OUT/lib/modules/$REL" "$X/lib/modules/"
else
	make -s -C "${KERNEL_SRC:-$(realpath "$OUT/source")}" O="$OUT" ARCH=arm64 \
		INSTALL_MOD_PATH="$X" INSTALL_MOD_STRIP=1 modules_install
fi
find "$X/lib/modules/$REL" -maxdepth 1 \( -name build -o -name source \) -exec rm -f {} +
depmod -b "$X" "$REL"

( cd "$X" && find . | LC_ALL=C sort | cpio -o -H newc -R 0:0 2>/dev/null | gzip -9 ) > "$RD"
echo "ramdisk $RD: release $REL, $(find "$X/lib/modules" -name '*.ko' | wc -l) modules, $(stat -c %s "$RD") bytes"
