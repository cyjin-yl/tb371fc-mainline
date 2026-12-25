#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Pack a kernel build for a GitHub release: Image, DTB, modules, configuration. No firmware
# and nothing of one tablet: the DTB is the one from the build, without a Bluetooth address.
#
#   tools/release/pack-kernel.sh OUT MODULES FILE.tar.zst
#
# OUT      the build directory; MODULES  its INSTALL_MOD_PATH (modules_install, stripped)
# The archive has the layout of OUT, as tools/mkramdisk.sh and tools/mkimage.sh expect it.
set -euo pipefail
R=$(cd "$(dirname "$0")/../.." && pwd)
OUT=$(realpath "${1:?usage: pack-kernel.sh OUT MODULES FILE}"); MOD=$(realpath "${2:?}"); F=$(realpath -m "${3:?}")
REL=$(cat "$OUT/include/config/kernel.release")
! grep -E '^CONFIG_EXTRA_FIRMWARE="..*"' "$OUT/.config" || { echo "firmware is built in"; exit 1; }
X=$(mktemp -d); trap 'find "$X" -delete' EXIT
D=arch/arm64/boot/dts/qcom/sm8250-lenovo-tb371fc.dtb
install -D -m 644 "$OUT/arch/arm64/boot/Image" "$X/arch/arm64/boot/Image"
install -D -m 644 "$OUT/$D" "$X/$D"
install -D -m 644 "$OUT/include/config/kernel.release" "$X/include/config/kernel.release"
install -m 644 "$OUT/.config" "$X/.config"
install -m 644 "$OUT/System.map" "$X/System.map"
mkdir -p "$X/lib/modules"; cp -a "$MOD/lib/modules/$REL" "$X/lib/modules/"
find "$X/lib/modules/$REL" -maxdepth 1 \( -name build -o -name source \) -delete
[ -z "$(find "$X" -name '*.mbn' -o -name '*.fw' -o -name '*.jsn' -o -path '*lib/firmware*')" ]
install -m 644 "$R/LICENSES/GPL-2.0-only.txt" "$X/COPYING"
for w in "$HOME" "$(id -un)@"; do ! grep -rlF -- "$w" "$X" || { echo "found $w"; exit 1; }; done
tar -C "$X" --sort=name --owner=0 --group=0 --numeric-owner -cf - . | zstd -q -19 -T0 -f -o "$F"
