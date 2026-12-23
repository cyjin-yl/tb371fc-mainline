#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Build the capture tools for Android on a PC, without the NDK and without a
# compiler on the tablet: build-android.sh WORKDIR. The result is in WORKDIR/out.
# Needs clang, lld, binutils, curl, python3. Headers, start files and the
# compiler runtime come from the Termux packages (checked against its index).
# The C library is only a list of names here; the tablet's own one is used.
set -eu
SRC=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$1/out"; cd "$1"
URL=https://packages.termux.dev/apt/termux-main
curl -fsS $URL/dists/stable/main/binary-aarch64/Packages -o Packages
python3 -I -c '
for b in open("Packages").read().split("\n\n"):
    d = dict(l.split(": ", 1) for l in b.split("\n") if ": " in l and l[0] != " ")
    if d.get("Package") in ("ndk-sysroot", "libcompiler-rt"): print(d["Filename"], d["SHA256"])' > list
while read -r f h; do
	n=${f##*/}
	echo "$h  $n" | sha256sum -c --status 2>/dev/null || curl -fsS "$URL/$f" -o "$n"
	echo "$h  $n" | sha256sum -c
	mkdir -p root; ar p "$n" data.tar.xz | tar -xJ -C root
done < list
R=$PWD/root/data/data/com.termux/files/usr
RT=$(find "$R" -name 'libclang_rt.builtins-aarch64-android.a')
T=--target=aarch64-linux-android30
CC="clang $T --sysroot=$R -isystem $R/include -isystem $R/include/aarch64-linux-android -O2 -Wall -Wextra -mno-outline-atomics"
START="$R/lib/crtbegin_dynamic.o" END="$R/lib/crtend_android.o"

# -fPIC: bionic has no copy relocations, so its variables must go through the GOT
for p in nnprobe npucap-run npucap-check; do $CC -fPIC -c "$SRC/$p.c" -o $p.o; done
names=$(readelf -sW nnprobe.o npucap-run.o npucap-check.o "$START" | awk '$7 == "UND" && $8 != "" { print $8 }' |
	sort -u | grep -vE '^(main|__(pre)?init_array_.*|__fini_array_.*)$')
stub() {	# FILE NAME...
	f=$1; shift
	for s; do
		case $s in
		stderr|stdout|stdin|environ|optarg) echo "void *$s;" ;;
		optind) echo "int $s;" ;;
		*) echo "void $s(void) {}" ;;
		esac
	done > stub.c
	clang $T -w -ffreestanding -fno-builtin -shared -nostdlib -fuse-ld=lld -Wl,-soname,$f -o $f stub.c
}
stub libdl.so $(echo "$names" | grep '^dl')
stub libc.so $(echo "$names" | grep -v '^dl')
for p in nnprobe npucap-run npucap-check; do
	ld.lld -pie --no-undefined -dynamic-linker /system/bin/linker64 -z now -z relro -z max-page-size=16384 \
		--hash-style=both -s -o out/$p "$START" $p.o libc.so libdl.so "$RT" "$END"
done
$CC -std=gnu11 -ffreestanding -fPIC -fvisibility=hidden -fno-stack-protector -U_FORTIFY_SOURCE -shared -nostdlib \
	-fuse-ld=lld -Wl,-soname,npucap.so -Wl,-z,now -Wl,-z,relro -Wl,--hash-style=both -Wl,-s -o out/npucap.so "$SRC/npucap.c"
sha256sum out/*
