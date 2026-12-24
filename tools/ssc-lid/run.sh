#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Tests the lid switch at the sensor DSP without a tablet: the KUnit tests of its messages,
# then the driver against a sensor hub in user space (init.c), in a small KASAN kernel in QEMU.
#
#   run.sh LINUX DIR     LINUX: the source tree with our patches, DIR: output
#
# Good: "ALL-DONE, passed" and "ok 1 qcom-ssc-lid", no "BAD", no "BUG:", no "WARNING:".
# Needs aarch64-linux-gnu-gcc, qemu-system-aarch64, cpio and what a kernel build needs.
set -eu
here=$(realpath "$(dirname "$0")"); linux=$(realpath "$1"); mkdir -p "$2"; cd "$2"; dir=$PWD
export ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu- KCONFIG_ALLCONFIG="$here/config"
mk() { nice -n 19 make -s -C "$linux" O="$dir/obj" "$@"; }

mk allnoconfig
mk -j"$(nproc)" Image headers
mkdir -p rd
${CROSS_COMPILE}gcc -O1 -static -nostdlib -fno-stack-protector -I"$linux/tools/include/nolibc" \
	-include "$linux/tools/include/nolibc/nolibc.h" \
	-Iobj/usr/include -o rd/init "$here/init.c" -lgcc
(cd rd; echo init | cpio -o -H newc --quiet) > rd.cpio

qemu() {
	machine=$1; shift
	timeout 300 nice -n 15 qemu-system-aarch64 -M "virt,gic-version=3$machine" -cpu cortex-a72 \
		-smp 4 -m 1G -nographic -nodefaults -serial stdio "$@" < /dev/null
}
qemu ,dumpdtb=v.dtb 2> /dev/null
dtc=obj/scripts/dtc/dtc
{ $dtc -q -I dtb -O dts v.dtb | sed '$d'
echo 'cover-switch { compatible = "lenovo,tb371fc-cover-switch"; wakeup-source; }; };'; } > t.dts
$dtc -q -I dts -O dtb -o t.dtb t.dts
qemu "" -dtb t.dtb -kernel obj/arch/arm64/boot/Image -initrd rd.cpio \
	-append "console=ttyAMA0" > log 2>&1 || echo "QEMU stopped with $?"
grep -aE "ALL-DONE|^good|^BAD|cannot |ok [0-9]|BUG:|WARNING:|Oops|malformed" log
