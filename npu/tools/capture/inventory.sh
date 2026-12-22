#!/system/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# What the capture needs to know about this Android. Run as root. Only reads.
# Prints no serial number, build fingerprint, account or network data.
ROOT=${INVENTORY_ROOT:-}		# for the test
sec() { echo; echo "== $1"; }

sec system
for p in ro.build.version.release ro.build.version.sdk ro.board.first_api_level ro.board.platform ro.debuggable; do
	echo "$p=$(getprop $p)"
done
echo "kernel $(uname -r) $(uname -m)"
echo "uid $(id -u) context $(tr -d '\0' < /proc/self/attr/current 2>/dev/null)"
echo "selinux $(getenforce 2>/dev/null)"
zcat "$ROOT/proc/config.gz" 2>/dev/null |
	grep -E '^CONFIG_(MSM_NPU|SECCOMP_FILTER|TMPFS|ION|DEBUG_FS|DMABUF_HEAPS|IKCONFIG)='

sec node
ls -lZ "$ROOT/dev/msm_npu" "$ROOT/dev/ion" "$ROOT/dev/dma_heap" 2>/dev/null

sec "neural network services"
grep -lE 'neuralnetworks|nnhal' "$ROOT"/vendor/etc/init/*.rc "$ROOT"/odm/etc/init/*.rc 2>/dev/null |
while read -r rc; do
	echo "-- ${rc#"$ROOT"}"
	grep -vE '^[[:space:]]*(#|$)' "$rc"
done
for d in "$ROOT"/proc/[0-9]*; do
	exe=$(readlink "$d/exe" 2>/dev/null)
	case $exe in
	*neuralnetworks*)
		echo "-- running: $exe, ELF class $(od -An -tu1 -j4 -N1 "$d/exe" | tr -d ' ') (2 = 64 bit)"
		grep -E '^(Uid|Gid|Groups|CapEff|Seccomp|NoNewPrivs|Umask):' "$d/status"
		echo "context $(tr -d '\0' < "$d/attr/current" 2>/dev/null)"
		grep -oE '/[^ ]*(npu|hta|hexagon|hvx|dsprpc|QTI|qti)[^ ]*\.so' "$d/maps" | sort -u
		ls -l "$d/fd" 2>/dev/null | grep -oE '/dev/[a-z_0-9-]*(npu|dsp|ion|kgsl)[a-z_0-9-]*' | sort | uniq -c
		;;
	esac
done

sec "libraries (name, size, sha256)"
for f in "$ROOT"/vendor/lib64/*npu*.so "$ROOT"/vendor/lib64/*[Hh][Tt][Aa]*.so "$ROOT"/vendor/lib64/*[Nn]eural*.so \
	 "$ROOT"/vendor/lib/*npu*.so "$ROOT"/vendor/lib/*[Hh][Tt][Aa]*.so; do
	[ -f "$f" ] && echo "${f#"$ROOT"} $(stat -c %s "$f") $(sha256sum < "$f" | cut -d' ' -f1)"
done
ls -d "$ROOT"/apex/com.android.neuralnetworks/lib*/libneuralnetworks.so 2>/dev/null

sec "firmware (compare with the files Linux loads)"
for f in "$ROOT"/vendor/firmware_mnt/image/npu.* "$ROOT"/vendor/firmware/npu.*; do
	[ -f "$f" ] && echo "${f##*/} $(stat -c %s "$f") $(sha256sum < "$f" | cut -d' ' -f1)"
done

sec tools
for t in clang make sha256sum setsid mount; do
	echo "$t: $(command -v $t || ls "/data/data/com.termux/files/usr/bin/$t" 2>/dev/null || echo missing)"
done
df -k "$ROOT/data/local/tmp" 2>/dev/null | awk 'NR == 2 { print "free in /data/local/tmp: " int($4 / 1024) " MiB" }'
