#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Start one system once, without a key press in the boot menu. Run as root, in
# Fedora or (from the card) in Android. The menu deletes the choice as it reads
# it, so the start after that is the normal one again.
#
#   tb-boot-next              list the choices
#   tb-boot-next NAME         restart into NAME now
#   tb-boot-next -s NAME      only set the choice, for the next time the menu starts
#
# NAME: android fastboot shell poweroff, an entry of the card (entries/NAME.conf),
# or image:images/FILE.img
set -eu
die() { echo "tb-boot-next: $*" >&2; exit 1; }

set_only=
if [ "${1:-}" = -s ]; then set_only=1; shift; fi

if [ -n "${CARD:-}" ]; then :
elif [ -e /system/bin/app_process ]; then
	for CARD in /mnt/media_rw/*/tb371fc-linux; do [ -d "$CARD" ] && break; done
else
	CARD=/mnt/sd/tb371fc-linux
fi
[ -d "$CARD" ] || die "no tb371fc-linux on the card"

if [ $# -eq 0 ]; then
	echo "android fastboot shell poweroff"
	for f in "$CARD"/entries/*.conf; do [ -f "$f" ] && f=${f##*/} && echo "${f%.conf}"; done
	for f in "$CARD"/images/*.img; do [ -f "$f" ] && echo "image:images/${f##*/}"; done
	exit 0
fi

case $1 in
android|fastboot|shell|poweroff) ;;
image:*/../*|image:../*) die "bad image path" ;;
image:*) [ -f "$CARD/${1#image:}" ] || die "no such image: ${1#image:}" ;;
*/*|.*) die "bad name" ;;
*) [ -f "$CARD/entries/$1.conf" ] || die "no such entry: $1" ;;
esac
[ "$(id -u)" = 0 ] || die "run it as root"

# never pull the system from under a package installation
if [ -z "$set_only" ]; then
	for d in /proc/[0-9]*; do
		read -r n < "$d/comm" 2>/dev/null || continue
		case $n in dnf|dnf5|rpm|flatpak) die "$n is running (PID ${d#/proc/}); try again when it is done" ;; esac
	done
fi

echo "$1" > "$CARD/bootmenu.once"
sync
[ "$(cat "$CARD/bootmenu.once")" = "$1" ] || die "could not write to the card"
echo "next start: $1"
[ -n "$set_only" ] && exit 0
if [ -e /system/bin/app_process ]; then
	exec svc power reboot recovery
else
	exec systemctl reboot --reboot-argument=recovery
fi
