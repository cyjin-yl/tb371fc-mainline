#!/system/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Record what the vendor's NNAPI service sends to /dev/msm_npu for our own tiny
# network. Run as root on stock Android, in the directory with the tools.
#
#   capture.sh probe                 only ask and run, changes nothing
#   capture.sh session [SERVICE]     everything, about the stages see README.md
#   capture.sh restore OUT           put the original service back (also done at the
#                                    end, on errors, on hang-up and after 15 minutes)
#
# Nothing on a partition changes. SELinux stays as it is. A reboot also restores all.
set -u
# Android's own tools first, and nothing of Termux in the programs that we start
PATH=/system/bin:/vendor/bin:$PATH
unset LD_PRELOAD LD_LIBRARY_PATH
HERE=$(cd "$(dirname "$0")" && pwd)
DEV=${DEVICE:-qti-hta}
BASE=${BASE:-/data/local/tmp}
RC_FILES=${RC_FILES:-"/vendor/etc/init/*.rc /vendor/etc/init/hw/*.rc /odm/etc/init/*.rc"}
VENDOR_BIN=${VENDOR_BIN:-"/vendor/bin/sh -c :"}
IDLE=${IDLE:-10}
SETTLE=${SETTLE:-3}
LIMIT=${LIMIT:-900}
TRAP=${TRAP:-0}
# a service may run a very small network somewhere else, so go on with larger ones
CONFIGS=${CONFIGS:-"auto u8-32x32x16-k3 u8-32x32x32-k3 u8-64x64x32-k3 i8-32x32x16-k3"}
OUT=
T0=$(date +%s)

say() { echo "[$(($(date +%s) - T0)) s] $*"; }
fail() { say "STOP: $*"; exit 1; }
exe_pid() {
	for d in /proc/[0-9]*; do
		[ "$(readlink "$d/exe" 2>/dev/null)" = "$1" ] && echo "${d#/proc/}" && return 0
	done
	return 1
}
count() { cat "$1"/trace-*.txt 2>/dev/null | grep -c "^$2 "; }

# "NAME PATH" for each NN service
services() {
	for f in $RC_FILES; do		# a pattern may match nothing, and awk stops at a missing file
		[ -f "$f" ] && cat "$f" && echo
	done | awk '$1 == "service" && $3 ~ /neuralnetworks|nnhal/ { print $2, $3 }'
}

others() {		# processes of the service that are not our copy
	for d in /proc/[0-9]*; do
		[ "$(readlink "$d/exe" 2>/dev/null)" = "$EXE" ] || continue
		[ "${d#/proc/}" = "$(cat "$OUT/hal.pid" 2>/dev/null)" ] || echo "${d#/proc/}"
	done
}

stop_original() {
	setprop ctl.stop "$SVC"
	i=0
	while [ -n "$(others)" ]; do
		sleep 0.2
		i=$((i + 1))
		[ $i -lt 50 ] || fail "$SVC does not stop"
	done
}

hal_stop() {		# only the process that we started
	[ -f "$OUT/hal.pid" ] || return 0
	p=$(cat "$OUT/hal.pid")
	i=0
	# a process that has ended and waits for this shell has no exe
	while [ "$(readlink "/proc/$p/exe" 2>/dev/null)" = "$EXE" ] && [ $i -lt 50 ]; do
		[ $i -eq 0 ] && kill "$p"
		[ $i -eq 30 ] && kill -9 "$p"
		sleep 0.1
		i=$((i + 1))
	done
	rm -f "${OUT:?}/hal.pid"
}

restore() {
	if [ ! -f "$OUT/service" ]; then	# the watchdog was faster, or there is nothing to do
		[ -z "${EXE:-}" ] || hal_stop
		umount "$OUT/lib" 2>/dev/null
		return 0
	fi
	read -r SVC EXE < "$OUT/service"
	hal_stop
	setprop ctl.start "$SVC"
	i=0
	while [ $i -lt 50 ] && ! exe_pid "$EXE" > /dev/null; do
		sleep 0.2
		i=$((i + 1))
	done
	if exe_pid "$EXE" > /dev/null; then
		say "original service $SVC is running again"
		rm -f "${OUT:?}/service"
	else
		say "WARNING: $SVC did not start. Reboot to restore it."
	fi
	umount "$OUT/lib" 2>/dev/null
	chown -R 0 "$OUT"		# the service's user has no business there any more
	return 0
}

hal_launch() {	# hal_launch SUBDIR
	"$HERE/npucap-run" -s "$OUT/snap" -e LD_PRELOAD="$OUT/lib/npucap.so${EXTRA_PRELOAD:+:$EXTRA_PRELOAD}" \
		-e NPUCAP_DIR="$OUT/$1" -e NPUCAP_TRAP="$TRAP" -- "$EXE" > "$OUT/$1/hal.log" 2>&1 &
	echo $! > "$OUT/hal.pid"
	# A client that asks before our copy is registered can make init start the original again.
	sleep "$SETTLE"
}

hal_start() {		# hal_start SUBDIR ARMED: our copy of the service, with the recorder
	[ -f "$OUT/service" ] || fail "the time limit is over, the original service is back"
	mkdir -m 700 "$OUT/$1" || fail "cannot create $OUT/$1"
	[ "$2" = 1 ] && : > "$OUT/$1/arm"
	chown -R "$HAL_UID" "$OUT/$1"
	hal_launch "$1"
	again=0
	n=0
	while :; do
		if [ -n "$(others)" ]; then
			[ $again = 0 ] || fail "init keeps starting the original service"
			say "init started the original service again, stopping both and trying once more"
			again=1
			n=0
			hal_stop
			stop_original
			rm -f "${OUT:?}/${1:?}"/trace-*.txt
			SETTLE=10
			hal_launch "$1"
			continue
		fi
		timeout 20 "$HERE/nnprobe" list > "$OUT/$1/devices.txt" 2>&1
		grep -q "^device $DEV " "$OUT/$1/devices.txt" && break
		sleep 0.5
		n=$((n + 1))
		[ $n -lt 30 ] || fail "our copy of the service does not offer $DEV, see $OUT/$1/hal.log"
	done
	[ -z "$(others)" ] || fail "init started the original service again"
	[ "$(count "$OUT/$1" npucap)" = 1 ] || fail "the recorder was not loaded into the service"
}

probe() {
	"$HERE/nnprobe" list || return 1
	"$HERE/nnprobe" grid -d "$DEV" || return 1
	"$HERE/nnprobe" run -d "$DEV"
}

meta() {		# meta SUBDIR: ioctl numbers and arguments only, no contents
	hal_start "$1" 0
	sleep "$IDLE"
	[ "$(count "$OUT/$1" load)" = 0 ] || fail "another program uses the NPU. Close all apps and try again."
	ran=0
	for CONFIG in $CONFIGS; do
		timeout 100 "$HERE/nnprobe" run -d "$DEV" -c "$CONFIG" > "$OUT/$1/probe-$CONFIG.txt" 2>&1
		r=$?
		cat "$OUT/$1/probe-$CONFIG.txt"
		case $r in
		0 | 4) ran=1 ;;
		3) continue ;;
		*) fail "the probe failed (status $r)" ;;
		esac
		[ "$(count "$OUT/$1" load)" = 0 ] || break
	done
	[ -z "$(others)" ] || fail "init started the original service again, so this says nothing"
	hal_stop
	[ $ran = 1 ] || fail "$DEV supports none of our networks"
	say "$1: $(count "$OUT/$1" mapbuf) MAP_BUF, $(count "$OUT/$1" load) LOAD_V2, $(count "$OUT/$1" exec) EXECUTE_V2, $(count "$OUT/$1" err) recorder errors"
	[ "$(count "$OUT/$1" load)" != 0 ] && [ "$(count "$OUT/$1" exec)" != 0 ]
}

no_npu() {
	[ "$(count "$OUT/$1" mapbuf)" = 0 ] ||
		say "buffers were mapped but no network was loaded from here: probably the compute DSP drives the NPU"
	fail "the networks ran without LOAD_V2 and EXECUTE_V2 on /dev/msm_npu: the stop rule in docs/npu.md applies"
}

record() {		# record SUBDIR PROBE-OPTIONS: with contents
	sub=$1
	shift
	hal_start "$sub" 1
	timeout 100 "$HERE/nnprobe" run -d "$DEV" -c "$CONFIG" -o "$OUT/$sub" "$@" > "$OUT/$sub/probe.txt" 2>&1
	r=$?
	rm -f "${OUT:?}/${sub:?}/arm"
	cat "$OUT/$sub/probe.txt"
	[ $r = 0 ] || [ $r = 4 ] || fail "the probe failed (status $r)"
	[ -z "$(others)" ] || fail "init started the original service again"
	hal_stop
}

session() {
	[ "$(id -u)" = 0 ] || fail "not root"
	for f in npucap.so npucap-run npucap-check nnprobe; do
		[ -f "$HERE/$f" ] || fail "$HERE/$f is missing"
	done
	SVC=${1:-}
	n=$(services | grep -c .)
	[ -n "$SVC" ] || [ "$n" = 1 ] || { services; fail "$n services, give the name of one"; }
	# shellcheck disable=SC2046
	set -- $(services | awk -v s="$SVC" 's == "" || $1 == s')
	SVC=${1:-}
	EXE=${2:-}
	[ -n "$EXE" ] || fail "no such service"
	EXE=$(readlink -f "$EXE")
	PID=$(exe_pid "$EXE") || fail "$SVC does not run"
	say "service $SVC, $EXE"
	[ "$(od -An -tu1 -j4 -N1 "$EXE" | tr -d ' ')" = 2 ] || fail "$EXE is not a 64-bit program"
	free=$(df -k "$BASE" | awk 'END { print int($(NF - 2) / 1024) }')
	[ "$free" -ge 600 ] || fail "only $free MiB free in $BASE, 600 are needed"

	OUT=$BASE/npucap-$(date +%m%d-%H%M%S)
	mkdir -m 711 "$OUT" "$OUT/lib" || fail "cannot create $OUT"
	mkdir -m 700 "$OUT/snap" "$OUT/pre"
	say "output in $OUT"
	for f in status environ oom_score_adj; do cat "/proc/$PID/$f" > "$OUT/snap/$f"; done
	HAL_UID=$(awk '/^Uid:/ { print $2 }' "$OUT/snap/status")

	# The vendor linker namespace is isolated. It makes an exception for tmpfs.
	mount -t tmpfs -o mode=0755,size=2m tmpfs "$OUT/lib" || fail "no tmpfs"
	trap 'umount "$OUT/lib" 2>/dev/null' EXIT
	cp "$HERE/npucap.so" "$OUT/lib/" && chmod 755 "$OUT/lib/npucap.so"
	# shellcheck disable=SC2086
	LD_PRELOAD="$OUT/lib/npucap.so" NPUCAP_DIR="$OUT/pre" NPUCAP_TRAP=1 $VENDOR_BIN > "$OUT/pre/log" 2>&1
	line=$(cat "$OUT"/pre/trace-*.txt 2>/dev/null | head -n 1)
	echo "$line"
	case $line in
	*" trap=1 "*" errno=1 "*) say "preflight: the recorder loads into a vendor program, trap mode works" ;;
	*" errno=1 "*) say "preflight: the recorder loads, trap mode does NOT work" ;;
	*) cat "$OUT/pre/log"; fail "preflight: the recorder does not load. Nothing was changed." ;;
	esac

	say "stage 1: the original service, nothing changed"
	timeout 200 sh "$HERE/capture.sh" probe > "$OUT/probe.txt" 2>&1
	r=$?
	cat "$OUT/probe.txt"
	grep -q "^device $DEV " "$OUT/probe.txt" || fail "there is no $DEV. Nothing was changed."
	# SELinux may keep the original service, but not our copy, from answering a root program
	[ $r = 0 ] || say "the original service did not run our network (status $r), going on with our copy"

	say "stage 2: our copy of the service, arguments only"
	trap restore EXIT
	trap 'exit 1' HUP INT TERM
	echo "$SVC $EXE" > "$OUT/service"
	setsid sh "$HERE/capture.sh" watchdog "$OUT" "$LIMIT" > /dev/null 2>&1 < /dev/null &
	stop_original
	if ! meta meta; then
		[ "$TRAP" = 0 ] || no_npu meta
		say "nothing seen through libc, trying trap mode"
		TRAP=1
		meta meta-trap || no_npu meta-trap
	fi

	say "stage 3: recording"
	record a -i 1,2,1
	record b -i 1,2 -D
	say "stage 4: check"
	"$HERE/npucap-check" "$OUT/a" "$OUT/b" > "$OUT/check.txt" 2>&1
	r=$?
	cat "$OUT/check.txt"
	restore
	say "$(du -sk "$OUT" | awk '{ print $1 }') KiB in $OUT. It holds a compiled network: keep it private."
	if [ $r = 0 ]; then
		say "RESULT: PASS, complete recording"
	else
		say "RESULT: FAIL, see $OUT/check.txt"
	fi
	return $r
}

case ${1:-} in
probe) probe ;;
session) shift; session "$@" ;;
restore) OUT=${2:?which output directory}; restore ;;
watchdog)
	OUT=$2
	i=0
	while [ $i -lt "$3" ]; do
		sleep 5
		i=$((i + 5))
		[ -f "$OUT/service" ] || exit 0
	done
	restore ;;
*) sed -n '3,14p' "$0"; exit 64 ;;
esac
