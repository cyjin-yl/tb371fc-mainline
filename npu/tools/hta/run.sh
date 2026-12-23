#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# run.sh DIR [-d LEVEL] : compile DIR/net.txt + DIR/data.bin, results in DIR. run.sh -l: list operations.
# A sandbox (bubblewrap) with our program, five files of the stock system and an empty /dev:
# no NPU, no ION, no DSP node, no network, nothing of the root file system.
#   HTA_LIB  directory with linker64, libc.so, libm.so, libdl.so, libhta_hexagon_runtime.so (private)
#   HTA_BIN  directory with htagen, liblog.so, libcdsprpc.so from build.sh
B=${HTA_BIN:-$(cd "$(dirname "$0")" && pwd)/bin}
V=${HTA_LIB:-$HOME/npu-replay/hta/hta-lib}
D=${1:?}; shift
set -- /b/htagen "$@"
if [ "$D" = -l ]; then set -- /b/htagen -l; D=/var/empty; else set -- "$@" /w/net.txt /w/data.bin /w; fi
[ -d "$D" ] || D=/run
exec timeout "${HTA_TIMEOUT:-60}" bwrap --unshare-all --die-with-parent --new-session --clearenv \
	--setenv LD_LIBRARY_PATH /b:/v --dev /dev --proc /proc --tmpfs /tmp \
	--ro-bind "$V/linker64" /system/bin/linker64 --ro-bind "$V/libc.so" /v/libc.so --ro-bind "$V/libm.so" /v/libm.so \
	--ro-bind "$V/libdl.so" /v/libdl.so --ro-bind "$V/libhta_hexagon_runtime.so" /v/libhta_hexagon_runtime.so \
	--ro-bind "$B" /b --bind "$D" /w --chdir /w "$@"
