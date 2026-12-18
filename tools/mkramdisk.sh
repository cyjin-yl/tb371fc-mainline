#!/bin/bash
# Build the boot ramdisk (boot menu + init) from parts, with nothing device-local in the repo.
#
#   tools/mkramdisk.sh OUT RAMDISK
#
# OUT      the kernel build directory from tools/build.sh
# RAMDISK  the gzip'd cpio to write
#
# Environment (all required unless noted):
#   BUSYBOX   a static aarch64 busybox
#   BOOTMENU  tb-bootmenu, static aarch64 (see tb371fc-index docs/toolchain.md)
#   FIRMWARE  the tree made by tools/extract-firmware.sh
#   GT        optional: static aarch64 gt (libusbgx) for the USB gadget shell
#   KERNEL_SRC optional: the source tree, for modules_install (default: OUT's source link)
set -euo pipefail
R=$(cd "$(dirname "$0")/.." && pwd)
OUT=$(realpath "${1:?usage: mkramdisk.sh OUT RAMDISK}")
RD=$(realpath -m "${2:?usage: mkramdisk.sh OUT RAMDISK}")
: "${BUSYBOX:?} ${BOOTMENU:?} ${FIRMWARE:?}"
REL=$(cat "$OUT/include/config/kernel.release")
SRC=${KERNEL_SRC:-$(realpath "$OUT/source")}
X=$(mktemp -d); trap 'chmod -R u+w "$X"; find "$X" -delete' EXIT

mkdir -p "$X"/{bin,dev,proc,sys,run,tmp,lib/firmware}
install -m 755 "$BUSYBOX" "$X/bin/busybox"
install -m 755 "$BOOTMENU" "$X/bin/tb-bootmenu"
[ -z "${GT:-}" ] || install -m 755 "$GT" "$X/bin/gt"
install -m 755 "$R/boot/init" "$X/init"
install -D -m 644 "$R/configs/cmdline.txt" "$X/etc/tb-image-cmdline"
cp -a "$FIRMWARE/." "$X/lib/firmware/"

# every module of this build: the boot menu hands them to the chosen system read-only
make -s -C "$SRC" O="$OUT" ARCH=arm64 INSTALL_MOD_PATH="$X" INSTALL_MOD_STRIP=1 modules_install
find "$X/lib/modules/$REL" -maxdepth 1 \( -name build -o -name source \) -exec rm -f {} +
depmod -b "$X" "$REL"

# late module list, as paths in this release
grep -vE '^\s*(#|$)' "$R/boot/wifi-modules.txt" | while read -r m; do
	p=$(find "$X/lib/modules/$REL" -name "$m.ko" -print -quit)
	[ -n "$p" ] && echo "${p#"$X"}" || echo "warning: module $m not built" >&2
done > "$X/wifi-load.paths"

( cd "$X" && find . | LC_ALL=C sort | cpio -o -H newc -R 0:0 2>/dev/null | gzip -9 ) > "$RD"
echo "ramdisk $RD: release $REL, $(find "$X/lib/modules" -name '*.ko' | wc -l) modules, $(stat -c %s "$RD") bytes"
