#!/bin/bash
# Pack the boot image for recovery_a (AOSP boot image header v2, as the stock ABL expects).
#
#   tools/mkimage.sh OUT RAMDISK IMAGE
#
# Uses Image, the board DTB and configs/cmdline.txt from the build in OUT.
# BDADDR=file (optional): this tablet's Bluetooth address, written by
# tools/extract-firmware.sh; it goes into the image's copy of the DTB.
# The image must stay under 99 MiB: the end of recovery_a holds the boot menu's
# settings block and the AVB footer. Flashing is described in tb371fc-index
# docs/device-testing.md; this script never touches a device.
set -euo pipefail
R=$(cd "$(dirname "$0")/.." && pwd)
OUT=$(realpath "${1:?usage: mkimage.sh OUT RAMDISK IMAGE}")
RD=$(realpath "${2:?}"); IMG=$(realpath -m "${3:?}")
K=$(mktemp); D=$(mktemp); trap 'rm -f "$K" "$D"' EXIT
gzip -9 -c "$OUT/arch/arm64/boot/Image" > "$K"
DTB=$OUT/arch/arm64/boot/dts/qcom/sm8250-lenovo-tb371fc.dtb
if [ -n "${BDADDR:-}" ]; then python3 "$R/tools/dtb-set-bdaddr.py" "$DTB" "$BDADDR" "$D"; DTB=$D; fi
python3 "$R/tools/pack.py" pack --kernel "$K" --ramdisk "$RD" \
	--dtb "$DTB" \
	--cmdline "$(tr -d '\n' < "$R/configs/cmdline.txt")" --output "$IMG"
sz=$(stat -c %s "$IMG")
[ "$sz" -le $((99 * 1024 * 1024)) ] || { echo "image is $sz bytes: too large for recovery_a"; exit 1; }
sha256sum "$IMG"
