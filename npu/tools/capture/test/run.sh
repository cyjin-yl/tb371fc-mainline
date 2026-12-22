#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Off-device tests: the toy service, the recorder, the session script and the replay
# against devices played in user space. test/vm.sh does the same against a kernel.
#
#   test/run.sh [WORKDIR]            needs root (tmpfs mount, in a private namespace)
#   TEST_SH=mksh                     the shell for capture.sh, Android has mksh
#   UAPI=DIR                         where qcom_npu_accel.h is
#   ARM64_CC=, QEMU=                 also run the arm64 build under qemu-user
[ -n "$TEST_INNER" ] || exec env TEST_INNER=1 unshare -m "$0" "$@"
set -eu
T=$(cd "$(dirname "$0")" && pwd)
W=${1:-$(mktemp -d)}
UAPI=$(cd "${UAPI:-$T/../../..}" && pwd)
mkdir -p "$W"
W=$(cd "$W" && pwd)
n=0
ok() { n=$((n + 1)); echo "ok $n - $1"; }
bad() { echo "not ok $((n + 1)) - $1"; exit 1; }

build() {	# build DIR CC
	mkdir -p "$1"
	make -s -C "$T/.." CC="$2" UAPI="$UAPI" clean
	make -s -C "$T/.." CC="$2" UAPI="$UAPI" device npu-replay
	(cd "$T/.." && mv npucap.so npucap-run npucap-check nnprobe npu-replay "$1/" && cp capture.sh "$1/")
	$2 -O2 -Wall -Wextra -o "$1/neuralnetworks-toy" "$T/toy_hal.c"
	$2 -O2 -Wall -Wextra -shared -fPIC -Wl,-soname,libneuralnetworks.so -o "$1/libneuralnetworks.so" "$T/mock_nn.c"
	$2 -O2 -Wall -Wextra -shared -fPIC -I"$UAPI" -o "$1/fake.so" "$T/fake_npu.c"
}

transparent() {	# transparent DIR: bad calls look the same with the recorder
	mkdir "$1/e"
	LD_PRELOAD="$1/fake.so" "$1/neuralnetworks-toy" errors > "$1/without"
	LD_PRELOAD="$1/npucap.so:$1/fake.so" NPUCAP_DIR="$1/e" "$1/neuralnetworks-toy" errors > "$1/with"
	diff "$1/without" "$1/with" && grep -q "^npucap .* errno=1 " "$1/e"/trace-*.txt &&
		[ "$(grep -cE '^(err|unmapbuf|load|exec|other)' "$1/e"/trace-*.txt)" = 7 ]
}

session() {	# session NAME ENV...: capture.sh with an init and a service of our own
	s=$W/$1
	shift
	mkdir -p "$s/bin" "$s/out" "$s/toy"
	mkfifo "$s/toy/req" "$s/toy/resp"
	echo "service vendor.nn-toy $W/x86/neuralnetworks-toy" > "$s/toy.rc"
	cat > "$s/bin/setprop" <<-EOF
		#!/bin/sh
		echo "\$1 \$2" >> "$s/setprop.log"
		case \$1 in
		ctl.stop) kill \$(cat "$s/svc.pid")
			# what hwservicemanager does when a client asks for a service that is not there
			[ -z "\$TOY_RESPAWN" ] || [ -e "$s/respawned" ] || { touch "$s/respawned"; (sleep 0.5; exec "$s/bin/setprop" ctl.start again) & } ;;
		ctl.start) env LD_PRELOAD="$W/x86/fake.so" setsid "$W/x86/neuralnetworks-toy" > "$s/svc.log" 2>&1 & echo \$! > "$s/svc.pid" ;;
		esac
	EOF
	chmod +x "$s/bin/setprop"
	env "$@" TOY_DIR="$s/toy" "$s/bin/setprop" ctl.start vendor.nn-toy
	sleep 0.3
	env "$@" PATH="$s/bin:$PATH" TOY_DIR="$s/toy" BASE="$s/out" RC_FILES="$s/toy.rc" IDLE="${IDLE:-1}" SETTLE="${SETTLE:-1}" VENDOR_BIN=/bin/true \
		EXTRA_PRELOAD="$W/x86/fake.so" NNPROBE_LIB="$W/x86/libneuralnetworks.so" \
		${TEST_SH:-sh} "$W/x86/capture.sh" session > "$s/log" 2>&1 || { cat "$s/log"; kill "$(cat "$s/svc.pid")"; return 1; }
	[ "$(tr '\n' ' ' < "$s/setprop.log")" = "ctl.start vendor.nn-toy ctl.stop vendor.nn-toy ${AGAIN:-}ctl.start vendor.nn-toy " ] || return 1
	tail -n 1 "$s/log" | grep -q 'RESULT: PASS' || return 1
	kill "$(cat "$s/svc.pid")" || return 1		# it was running again
	! mount | grep -q "$s"
}

replay() { env LD_PRELOAD="$1/fake.so" "$1/npu-replay" "$2"; }

build "$W/x86" "${CC:-cc}"

transparent "$W/x86" || bad "recorder is transparent for errors"
ok "recorder is transparent for errors"

session plain || bad "session"
A=$(echo "$W"/plain/out/npucap-*/a) M=${A%/a}/meta
grep -q '3 words are addresses that moved, 0 other' "$A/../check.txt" || bad "moved addresses"
[ -z "$(ls "$M" | grep blob)" ] && grep -q '^load .* armed=0' "$M"/trace-*.txt || bad "stage 2 without contents"
ok "session: complete, service restored, stage 2 without contents, 3 addresses moved"
session raw TOY_RAW=1 || bad "session falls back to trap mode"
ls -d "$W"/raw/out/npucap-*/meta-trap > /dev/null
ok "session falls back to trap mode"
AGAIN="ctl.start again ctl.stop vendor.nn-toy "
session respawn TOY_RESPAWN=1 || bad "session when init starts the original again"
AGAIN=
grep -q 'stopping both' "$W/respawn/log" || bad "session notices the second service"
ok "session notices that init started the original again"

replay "$W/x86" "$A" > "$W/replay.txt" || { cat "$W/replay.txt"; bad "replay"; }
grep -q '^PASS: 3 of 3' "$W/replay.txt" || bad "replay of all runs"
ok "replay gives the recorded bytes: $(grep -m1 '^ok' "$W/replay.txt")"
! FAKE_NPU_DEAD=1 replay "$W/x86" "$A" > "$W/dead.txt" && grep -q '^FAIL run .*, 0 wrong' "$W/dead.txt" ||
	bad "replay notices an NPU that does nothing"
ok "replay notices an NPU that does nothing: $(grep -m1 '^FAIL run' "$W/dead.txt")"

if [ -n "${ARM64_CC:-}" ] && [ -n "${QEMU:-}" ]; then
	build "$W/arm64" "$ARM64_CC"
	d=$W/arm64
	r="$QEMU -L ${SYSROOT:-/usr/aarch64-linux-gnu}"
	q="$r -E LD_PRELOAD=$d/npucap.so:$d/fake.so -E NPUCAP_DIR=$d/a"
	mkdir "$d/toy" "$d/a"
	touch "$d/a/arm"
	mkfifo "$d/toy/req" "$d/toy/resp"
	TOY_DIR=$d/toy $q "$d/neuralnetworks-toy" &
	p=$!
	TOY_DIR=$d/toy NNPROBE_LIB=$d/libneuralnetworks.so $r "$d/nnprobe" run -o "$d/a" > "$d/probe.txt" || bad "arm64 probe"
	kill $p
	$r "$d/npucap-check" "$d/a" > "$d/check.txt" || { cat "$d/check.txt"; bad "arm64 recording"; }
	$r -E LD_PRELOAD="$d/fake.so" "$d/npu-replay" "$d/a" > "$d/replay.txt" || { cat "$d/replay.txt"; bad "arm64 replay"; }
	ok "arm64 build under qemu-user: recording and replay"
fi
make -s -C "$T/.." clean
echo "all $n tests passed, files in $W"
