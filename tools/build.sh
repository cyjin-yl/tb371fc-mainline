#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Build the TB371FC kernel from a plain upstream checkout.
#
#   tools/build.sh LINUX_SRC OUT
#
# LINUX_SRC  a git clone of the kernel that has the tag named in KERNEL_BASE.
#            The series is applied on a branch "tb371fc", reset to that tag.
# OUT        build directory (O=). Gets Image, modules and the board DTB.
#
# Environment:
#   CROSS_COMPILE  default aarch64-linux-gnu-
#   JOBS           default: number of CPUs
#   PERF           names of performance variants to add, e.g. "gpu-bw lru-gen ufs-pm"
#                  (docs/performance.md). Default: none.
#   NPU=1          also apply patches/npu (clock controller tested; the NPU node needs the driver from npu/)
#   TARGETS        default: "Image modules qcom/sm8250-lenovo-tb371fc.dtb"
set -euo pipefail
R=$(cd "$(dirname "$0")/.." && pwd)
SRC=$(realpath "${1:?usage: build.sh LINUX_SRC OUT}")
OUT=$(realpath -m "${2:?usage: build.sh LINUX_SRC OUT}")
BASE=$(tr -d ' \n' < "$R/KERNEL_BASE")
CC_PREFIX=${CROSS_COMPILE:-aarch64-linux-gnu-}
J=${JOBS:-$(nproc)}
PERF=${PERF:-}
for v in $PERF; do
	[ -d "$R/patches/perf/$v" ] || [ -f "$R/configs/perf/$v.config" ] || [ -f "$R/configs/perf/$v.cmdline" ] ||
		{ echo "no performance variant $v"; exit 1; }
done
case " $PERF " in
*" cpu-ddr-ao "*)	# the GPU would lose its only DDR floor while the CPUs sleep
	case " $PERF " in *" gpu-bw "*) ;; *) echo "cpu-ddr-ao needs gpu-bw"; exit 1 ;; esac ;;
esac

cd "$SRC"
git rev-parse -q --verify "refs/tags/$BASE" >/dev/null || { echo "no tag $BASE in $SRC: git fetch --depth=1 origin tag $BASE"; exit 1; }
[ -z "$(git status --porcelain --untracked-files=no)" ] || { echo "$SRC has uncommitted changes"; exit 1; }
git checkout -q -B tb371fc "$BASE"
git am -q --3way "$R"/patches/tb371fc/*.patch
git am -q --3way "$R"/patches/mainline-7.3/*.patch
for v in $PERF; do
	[ ! -d "$R/patches/perf/$v" ] || git am -q --3way "$R/patches/perf/$v"/*.patch
done
[ "${NPU:-0}" != 1 ] || git am -q --3way "$R"/patches/npu/*.patch

# The defconfig is a savedefconfig: olddefconfig on it gives the full config.
mkdir -p "$OUT"
cp "$R/configs/tb371fc_defconfig" "$OUT/.config"
for v in $PERF; do
	[ ! -f "$R/configs/perf/$v.config" ] || cat "$R/configs/perf/$v.config" >> "$OUT/.config"
done
echo "$PERF" > "$OUT/perf-variants"   # read by mkimage.sh for the command line
make -C "$SRC" O="$OUT" ARCH=arm64 CROSS_COMPILE="$CC_PREFIX" olddefconfig
for v in $PERF; do
	[ -f "$R/configs/perf/$v.config" ] || continue
	while read -r l; do
		grep -qxF "$l" "$OUT/.config" || { echo "$v: olddefconfig dropped $l"; exit 1; }
	done < "$R/configs/perf/$v.config"
done
# shellcheck disable=SC2086
make -C "$SRC" O="$OUT" ARCH=arm64 CROSS_COMPILE="$CC_PREFIX" -j"$J" \
	${TARGETS:-Image modules qcom/sm8250-lenovo-tb371fc.dtb}
echo "kernel release: $(cat "$OUT/include/config/kernel.release")"
