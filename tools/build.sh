#!/bin/bash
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
#   NPU=1          also apply patches/npu (clock controller tested; the NPU node needs the driver from npu/)
#   TARGETS        default: "Image modules qcom/sm8250-lenovo-tb371fc.dtb"
set -euo pipefail
R=$(cd "$(dirname "$0")/.." && pwd)
SRC=$(realpath "${1:?usage: build.sh LINUX_SRC OUT}")
OUT=$(realpath -m "${2:?usage: build.sh LINUX_SRC OUT}")
BASE=$(tr -d ' \n' < "$R/KERNEL_BASE")
CC_PREFIX=${CROSS_COMPILE:-aarch64-linux-gnu-}
J=${JOBS:-$(nproc)}

cd "$SRC"
git rev-parse -q --verify "refs/tags/$BASE" >/dev/null || { echo "no tag $BASE in $SRC: git fetch --depth=1 origin tag $BASE"; exit 1; }
[ -z "$(git status --porcelain --untracked-files=no)" ] || { echo "$SRC has uncommitted changes"; exit 1; }
git checkout -q -B tb371fc "$BASE"
git am -q --3way "$R"/patches/tb371fc/*.patch
[ "${NPU:-0}" != 1 ] || git am -q --3way "$R"/patches/npu/*.patch

# The defconfig is a savedefconfig: olddefconfig on it gives the full config.
mkdir -p "$OUT"
cp "$R/configs/tb371fc_defconfig" "$OUT/.config"
make -C "$SRC" O="$OUT" ARCH=arm64 CROSS_COMPILE="$CC_PREFIX" olddefconfig
# shellcheck disable=SC2086
make -C "$SRC" O="$OUT" ARCH=arm64 CROSS_COMPILE="$CC_PREFIX" -j"$J" \
	${TARGETS:-Image modules qcom/sm8250-lenovo-tb371fc.dtb}
echo "kernel release: $(cat "$OUT/include/config/kernel.release")"
