#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Pack the boot image for recovery_a (AOSP boot image header v2, as the stock ABL expects).
#
#   tools/mkimage.sh OUT RAMDISK IMAGE
#
# Uses Image, the board DTB and configs/cmdline.txt from the build in OUT.
# The performance variants of that build (PERF= of build.sh) change the command
# line: configs/perf/NAME.cmdline has +WORD to add and -WORD to remove.
# CMDLINE_PERF=names overrides the list, for a variant that is only a command line.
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
CMD=" $(tr -d '\n' < "$R/configs/cmdline.txt") "
for v in ${CMDLINE_PERF-$(cat "$OUT/perf-variants" 2>/dev/null || true)}; do
	f=$R/configs/perf/$v.cmdline
	[ -f "$f" ] || continue
	while read -r w; do
		case "$w" in
		+*) CMD="$CMD${w#+} " ;;
		-*) case "$CMD" in *" ${w#-} "*) ;; *) echo "$v: no ${w#-} on the command line"; exit 1 ;; esac
			CMD=${CMD/ ${w#-} / } ;;
		esac
	done < "$f"
done
CMD=${CMD# }; CMD=${CMD% }
echo "command line: $CMD"
python3 "$R/tools/pack.py" pack --kernel "$K" --ramdisk "$RD" \
	--dtb "$DTB" \
	--cmdline "$CMD" --output "$IMG"
sz=$(stat -c %s "$IMG")
[ "$sz" -le $((99 * 1024 * 1024)) ] || { echo "image is $sz bytes: too large for recovery_a"; exit 1; }
sha256sum "$IMG"
