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
# FILE.img for an Android boot image in images/ (started with kexec), or
# image:images/FILE.img for an ext4 root file system there
set -eu
die() { echo "tb-boot-next: $*" >&2; exit 1; }
# The menu mounts what image: names, so a boot image given that way never starts.
bootimg() { [ "$(head -c 8 "$1" 2>/dev/null | tr -d '\0')" = 'ANDROID!' ]; }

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
	for f in "$CARD"/images/*.img; do
		[ -f "$f" ] || continue
		if bootimg "$f"; then echo "${f##*/}"; else echo "image:images/${f##*/}"; fi
	done
	exit 0
fi

case $1 in
android|fastboot|shell|poweroff) ;;
image:*/../*|image:../*) die "bad image path" ;;
image:*)
	[ -f "$CARD/${1#image:}" ] || die "no such image: ${1#image:}"
	! bootimg "$CARD/${1#image:}" || die "that is a boot image, its name is ${1##*/}" ;;
*/*|.*) die "bad name" ;;
*.img) bootimg "$CARD/images/$1" || die "no such boot image: $1" ;;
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
	# the full path: Magisk runs service.d with BusyBox, whose own `svc` would be taken
	exec /system/bin/svc power reboot recovery
else
	exec systemctl reboot --reboot-argument=recovery
fi
