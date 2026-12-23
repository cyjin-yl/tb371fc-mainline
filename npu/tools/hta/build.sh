#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Build htagen and its two stub libraries into bin/, on arm64 Linux with gcc. No NDK needed.
# Links to the stock libc.so and libdl.so in HTA_LIB, see run.sh.
set -eu
cd "$(dirname "$0")"
V=${HTA_LIB:-$HOME/npu-replay/hta/hta-lib}
mkdir -p bin
CC="gcc -std=gnu11 -O2 -Wall -Wextra -fPIC -fno-stack-protector -U_FORTIFY_SOURCE -mno-outline-atomics -nostdlib -Wl,-z,now,--hash-style=both,-dynamic-linker,/system/bin/linker64,--allow-shlib-undefined"
$CC -shared -DLOG -Wl,-soname,liblog.so,--version-script=log.map -o bin/liblog.so stubs.c "$V/libc.so"
$CC -shared -Wl,-soname,libcdsprpc.so -o bin/libcdsprpc.so stubs.c "$V/libc.so"
# --export-dynamic: the library must find open() and ioctl() here
$CC -I../capture -pie -Wl,--export-dynamic,--no-as-needed -o bin/htagen htagen.c "$V/libc.so" "$V/libdl.so"
