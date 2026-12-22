#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# The recorder against a real arm64 kernel: a device node, dma-bufs from a dma-heap,
# a seccomp filter. The device is test/vm/fake_msm_npu.c.
#
#   test/vm.sh KERNEL_SOURCE KERNEL_BUILD WORKDIR
#
# The kernel needs MODULES, DEVTMPFS, DMABUF_HEAPS_SYSTEM, SECCOMP_FILTER, no signatures.
set -eu
T=$(cd "$(dirname "$0")" && pwd)
S=$1 K=$2 W=$3 X=${CROSS_COMPILE:-aarch64-linux-gnu-}
L=${SYSROOT:-/usr/aarch64-linux-gnu}/lib
mkdir -p "$W/root/lib" "$W/root/proc" "$W/root/dev" "$W/mod"
make -s -C "$T/.." CC="${X}gcc" clean
make -s -C "$T/.." CC="${X}gcc" npucap.so npucap-check nnprobe
(cd "$T/.." && mv npucap.so npucap-check nnprobe "$W/root/")
"${X}gcc" -static -O2 -Wall -Wextra -o "$W/root/init" "$T/vm/init.c"
"${X}gcc" -O2 -Wall -Wextra -o "$W/root/toy_hal" "$T/toy_hal.c"
"${X}gcc" -O2 -Wall -Wextra -shared -fPIC -o "$W/root/libneuralnetworks.so" "$T/mock_nn.c"
cp "$L/ld-linux-aarch64.so.1" "$L/libc.so.6" "$W/root/lib/"
make -s -C "$S" O="$K" ARCH=arm64 CROSS_COMPILE="$X" M="$T/vm" MO="$W/mod" modules
cp "$W/mod/fake_msm_npu.ko" "$W/root/"
(cd "$W/root" && mkdir -p dev && { [ -e dev/console ] || mknod dev/console c 5 1; } &&
	find . | cpio -o -H newc 2>/dev/null | gzip -1 > "$W/initrd.gz")
timeout "${LIMIT:-300}" qemu-system-aarch64 -M virt -nic none -cpu cortex-a57 -smp 2 -m 512M -display none \
	-monitor none -serial "file:$W/console.log" -no-reboot -kernel "$K/arch/arm64/boot/Image" \
	-initrd "$W/initrd.gz" -append "console=ttyAMA0 loglevel=4 panic=1" || true
tr -d '\r' < "$W/console.log" | grep '^TEST' || tail -n 40 "$W/console.log"
grep -q '^TEST all: ok' "$W/console.log"
