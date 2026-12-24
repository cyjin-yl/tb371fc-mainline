#!/bin/bash
# Check the utilisation clamp on a model of the SM8250's CPUs, without a tablet.
#
#   run.sh LINUX_SRC WORK [KERNEL_ARGS...]
#
# LINUX_SRC  the patched kernel source. It is changed: a test driver is added to
#            drivers/cpufreq, so use a throwaway copy or an overlay mount.
# WORK       build directory, about 200 MB
# Extra kernel arguments, e.g. clampsim.prime3187=1 for the 3187.2 MHz level.
#
# Needs qemu-system-aarch64, dtc, cpio and an arm64 cross compiler with a
# static libc. QEMU counts instructions instead of time (-icount), so the
# result does not depend on the speed or load of the host.
set -euo pipefail
Q=$(cd "$(dirname "$0")" && pwd)
SRC=$(realpath "${1:?usage: run.sh LINUX_SRC WORK [KERNEL_ARGS...]}")
W=$(realpath -m "${2:?usage: run.sh LINUX_SRC WORK [KERNEL_ARGS...]}")
shift 2
X=${CROSS_COMPILE:-aarch64-linux-gnu-}
mkdir -p "$W/root"
cp "$Q/clampsim.c" "$SRC/drivers/cpufreq/clampsim.c"
cp "$Q/clampsim.h" "$SRC/include/linux/clampsim.h"
grep -q clampsim "$SRC/drivers/cpufreq/Makefile" ||
	echo 'obj-y += clampsim.o' >> "$SRC/drivers/cpufreq/Makefile"

mk() { make -s -C "$SRC" O="$W" ARCH=arm64 CROSS_COMPILE="$X" "$@"; }
if [ ! -f "$W/.config" ]; then
	mk tinyconfig
	"$SRC/scripts/kconfig/merge_config.sh" -m -O "$W" "$W/.config" "$Q/kernel.config" > /dev/null
	mk olddefconfig
	while read -r l; do
		[[ $l != CONFIG_* ]] || grep -qxF "$l" "$W/.config" || echo "not set: $l"
	done < "$Q/kernel.config"
fi
mk -j"${JOBS:-2}" Image

"${X}gcc" -O2 -Wall -static -I"$Q" "$Q/init.c" -o "$W/root/init"
(cd "$W/root" && mkdir -p dev proc sys && echo init | cpio -o -H newc --quiet) > "$W/initrd"

# The virt machine's own device tree, plus the capacities of sm8250.dtsi.
M=virt,gic-version=3
qemu-system-aarch64 -M "$M,dumpdtb=$W/virt.dtb" -cpu cortex-a72 -smp 8 -m 512 -nic none -display none
for i in 0 1 2 3 4 5 6 7; do
	fdtput -t i "$W/virt.dtb" "/cpus/cpu@$i" capacity-dmips-mhz $((i < 4 ? 448 : 1024))
done
timeout "${TIMEOUT:-900}" qemu-system-aarch64 -M "$M" -cpu cortex-a72 -smp 8 -m 512 -nic none -nographic -no-reboot \
	-accel tcg,thread=single -icount shift=0,sleep=off \
	-dtb "$W/virt.dtb" -kernel "$W/arch/arm64/boot/Image" -initrd "$W/initrd" \
	-append "console=ttyAMA0 rdinit=/init panic=-1 $*" < /dev/null | tee "$W/log"
grep -q DONE "$W/log"
