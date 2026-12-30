#!/system/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Come back from Android without a person.
#
# A test system that hangs is ended by the watchdog, and the boot loader then
# starts Android. If nothing can reach Android there (screen locked, no Wi-Fi,
# no Termux), the tablet stays there until somebody picks it up. This script
# starts the named system again after a while, once, if it was asked to.
#
#   tb-android-return.sh install            in Android, as root: run at each start
#   tb-android-return.sh remove
#   tb-android-return.sh arm NAME [SECONDS] in Fedora or Android, before a test
#   tb-android-return.sh cancel             in Fedora or Android: stay here
#
# The request is a file on the card, so Fedora can write it. It is taken away
# before it is used, so it can never cause a loop. A person who has unlocked the
# tablet keeps it: nothing is restarted then.
# Needs a root solution that runs /data/adb/service.d (Magisk, KernelSU, APatch).
set -u
SERVICE=${SERVICE:-/data/adb/service.d/50-tb-android-return.sh}
WAIT_CARD=${WAIT_CARD:-120}
STEP=${STEP:-5}
OWN=/dev/tb-return-card
say() { echo "tb-android-return: $*"; [ -e /dev/kmsg ] && [ "${CARD:-}" = "" ] && echo "tb-android-return: $*" >/dev/kmsg 2>/dev/null; :; }
die() { say "$*" >&2; exit 1; }

find_card() {
	[ -n "${CARD:-}" ] && { C=$CARD; [ -d "$C" ]; return; }
	for C in /mnt/media_rw/*/tb371fc-linux /mnt/sd/tb371fc-linux "$OWN/tb371fc-linux"; do
		[ -d "$C" ] && return 0
	done
	return 1
}

# Android may not mount the card before the first unlock.
mount_card() {
	for d in /sys/class/block/mmcblk*p1; do
		[ -e "$d" ] || continue
		grep -q '^PARTNAME=tb371fc-card$' "$d/uevent" || continue
		mkdir -p "$OWN"
		mount -t exfat -o noatime "/dev/block/${d##*/}" "$OWN" && return 0
	done
	return 1
}

in_use() {
	dumpsys window 2>/dev/null | grep -q 'mDreamingLockscreen=false' &&
		dumpsys power 2>/dev/null | grep -q 'mWakefulness=Awake'
}

run() {
	t=0
	until find_card; do
		[ "$t" -ge "$WAIT_CARD" ] && { mount_card && find_card && break; say "no card"; exit 0; }
		sleep "$STEP"; t=$((t + STEP))
	done
	[ -f "$C/return.once" ] || exit 0
	read -r name secs < "$C/return.once" || :
	case ${secs:-} in ''|*[!0-9]*) secs=420 ;; esac
	mv "$C/return.once" "$C/return.running" && sync || exit 0
	say "starting $name in $secs s unless cancelled"
	t=0
	while [ "$t" -lt "$secs" ]; do
		sleep "$STEP"; t=$((t + STEP))
		[ -f "$C/return.running" ] || { say "cancelled"; exit 0; }
	done
	rm -f "$C/return.running"; sync
	in_use && { say "somebody is using the tablet, staying"; exit 0; }
	say "starting $name"
	CARD=$C exec sh "$C/tools/tb-boot-next.sh" "$name"
}

case ${1:-run} in
run) run ;;
install)
	[ "$(id -u)" = 0 ] || die "run it as root"
	[ -d "${SERVICE%/*}" ] || die "no ${SERVICE%/*}"
	cp "$0" "$SERVICE" && chmod 755 "$SERVICE" && say "installed" ;;
remove) rm -f "$SERVICE" ;;
arm)
	find_card || die "no tb371fc-linux on the card"
	case ${2:-} in ''|*/*|.*) die "which system?" ;; esac
	[ -f "$C/entries/$2.conf" ] || die "no such entry: $2"
	echo "$2 ${3:-420}" > "$C/return.once"; sync; say "armed: $2" ;;
cancel)
	find_card || die "no tb371fc-linux on the card"
	rm -f "$C/return.once" "$C/return.running"; sync; say "cancelled" ;;
*) die "install, remove, arm NAME [SECONDS] or cancel" ;;
esac
