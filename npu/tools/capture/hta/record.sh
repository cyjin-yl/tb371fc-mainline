#!/system/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Stock Android, root shell: sh record.sh OUTDIR. Records four networks with npucap.so.
# The recordings contain output of the vendor's compiler: keep them private.
HERE=$(cd "$(dirname "$0")" && pwd)
umask 077; mkdir -p "$1"; O=$(cd "$1" && pwd)
rec() {
	d=$O/$1; shift
	mkdir -p "$d"; touch "$d/arm"
	NPUCAP_DIR=$d LD_PRELOAD=$HERE/../npucap.so sh "$HERE/run.sh" "$@" > "$d/run.txt" 2>&1
	rm "$d/arm"
	grep -E '^(prepare|exec|CANNOT)' "$d/run.txt"
	"$HERE/../npucap-check" "$d" | tail -1
}
rec small net.py 16 32 32
rec mid net.py 56 64 64
rec big net.py 64 128 128
rec chain chain.py
