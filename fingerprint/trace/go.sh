#!/bin/sh
# go.sh ARGS...: run in a sandbox: no network, no devices, stock files read-only, /data thrown away.
# Nothing reaches the secure world, except with real.py.
cd "$(dirname "$(readlink -f "$0")")"
[ -z "$STORE" ] || STORE="--bind $STORE /store --setenv FP_STORE /store"
[ -z "$REC" ] || STORE="$STORE --bind $REC /rec --setenv FP_REC 1"
exec bwrap --unshare-all --die-with-parent --ro-bind ../run /vendor/lib64 --ro-bind ../run/linker64 /system/bin/linker64 \
  $STORE --ro-bind . /tool --dev /dev --proc /proc --tmpfs /data --tmpfs /mnt --tmpfs /tmp --setenv LD_LIBRARY_PATH /tool/lib:/vendor/lib64 \
  --setenv LD_PRELOAD /tool/lib/shim.so --chdir /tmp /system/bin/linker64 /tool/run "$@"
