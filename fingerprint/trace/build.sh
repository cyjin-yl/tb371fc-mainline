#!/bin/sh
# build in ~/fp/tool against ~/fp/run
set -e
cd "$(dirname "$0")"; L=../run
F="-O1 -Wall -Wno-unused -fno-builtin -fno-stack-protector -fPIC -nostdlib -Wl,--hash-style=both -Wl,-z,max-page-size=4096 -Wl,--allow-shlib-undefined"
mkdir -p lib
gcc $F -shared -Wl,-soname,libQSEEComAPI.so qseecom.c -o lib/libQSEEComAPI.so $L/libc.so
gcc $F -shared -Wl,-soname,libion.so ion.c -o lib/libion.so $L/libc.so
gcc $F -shared -Wl,-soname,libgoodixhwfingerprint.so hidlstub.c -o lib/libgoodixhwfingerprint.so
gcc $F -shared -Wl,-soname,shim.so shim.c -o lib/shim.so $L/libc.so
gcc $F -fPIE -pie -Wl,--dynamic-linker=/system/bin/linker64 run.c -o run $L/libc.so $L/libdl.so
echo built
