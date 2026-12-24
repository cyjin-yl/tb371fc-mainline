#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# What does the kernel do with the buffers of fastrpc clients when the DSP crashes?
# Boots a small KASAN kernel in QEMU (3 GB, SMMUv3), where IOVAs just below 4 GiB are also RAM.
#
#   run.sh LINUX DIR     LINUX: a source tree of your own (frtest.c is added to it), DIR: output
#
# Good: "ALL-DONE", "freed pages ... 0" each time, no "BUG:", no "refcount_t".
# A warning in fastrpc_mmap() is an outdated lock assertion of mainline and harmless.
# Needs aarch64-linux-gnu-gcc, qemu-system-aarch64, cpio and what a kernel build needs.
set -eu
here=$(realpath "$(dirname "$0")"); linux=$(realpath "$1"); mkdir -p "$2"; cd "$2"; dir=$PWD
export ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu- KCONFIG_ALLCONFIG="$here/config"
mk() { nice -n 19 make -s -C "$linux" O="$dir/obj" "$@"; }

m=$linux/drivers/misc
cp "$here/frtest.c" "$m/"
# Not in place, the tree may be a hard-linked copy.
grep -q frtest "$m/Makefile" || { { cat "$m/Makefile"; echo 'obj-y += frtest.o'; } > mk.new; mv -f mk.new "$m/Makefile"; }
mk allnoconfig
mk -j"$(nproc)" Image headers
mkdir -p rd
${CROSS_COMPILE}gcc -O1 -static -nostdlib -fno-stack-protector -include "$linux/tools/include/nolibc/nolibc.h" \
	-Iobj/usr/include -o rd/init "$here/init.c" -lgcc
(cd rd; echo init | cpio -o -H newc --quiet) > rd.cpio

qemu() {
	machine=$1; shift
	timeout 600 nice -n 15 qemu-system-aarch64 -M "virt,iommu=smmuv3,gic-version=3$machine" -cpu cortex-a72 \
		-smp 4 -m 3G -nographic -nodefaults -serial stdio "$@" < /dev/null
}
qemu ,dumpdtb=v.dtb 2> /dev/null
dtc=obj/scripts/dtc/dtc
$dtc -q -I dtb -O dts -o v.dts v.dtb
smmu=$(sed -n '/smmuv3@/,/}/s/.*phandle = <\(.*\)>.*/\1/p' v.dts)
{ sed '$d' v.dts; sed "s/SMMU/$smmu/" "$here/nodes.dtsi"; echo '};'; } > t.dts
$dtc -q -I dts -O dtb -o t.dtb t.dts
qemu "" -dtb t.dtb -kernel obj/arch/arm64/boot/Image -initrd rd.cpio \
	-append "console=ttyAMA0 kasan_multi_shot" > log 2>&1 || echo "QEMU stopped with $?"
grep -aE "ALL-DONE|freed pages|^==|BUG:|Oops|refcount_t|CHANGED" log | cut -c1-110 | sort | uniq -c
