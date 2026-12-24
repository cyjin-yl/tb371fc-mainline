#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# flash-from-fedora.sh IMAGE SHA256: write a boot image into recovery_a from the
# running Fedora, without a PC, and boot it once. Run it with sudo.
#
# It writes recovery_a only. The old content is saved next to IMAGE, and comes
# back by itself when the read-back differs. Nothing reboots until the end.
set -uo pipefail
IMG=${1:?image} WANT=${2:?sha256}
SIZE=104857600
CARD=/mnt/sd/tb371fc-linux
BACKUP=$(dirname "$IMG")/recovery_a-before-$(basename "$IMG")

die() { echo "STOP: $*"; exit 1; }
part_sha() { # part_sha BYTES: sha256 of the start of recovery_a, from the disk
	blockdev --flushbufs "$P"
	head -c "$1" "$P" | sha256sum | cut -d' ' -f1
}
footer() { [ "$(tail -c 64 "$1" | head -c 4)" = AVBf ]; }

[ "$(id -u)" = 0 ] || die "run it with sudo"
[ -f "$IMG" ] || die "no image $IMG"
[ "$(sha256sum "$IMG" | cut -d' ' -f1)" = "$WANT" ] || die "the image is damaged"
len=$(stat -c %s "$IMG")
[ "$len" -le $((99 * 1024 * 1024)) ] || die "the image is too large"
[ "$(head -c 8 "$IMG")" = 'ANDROID!' ] || die "not a boot image"

P=$(readlink -f /dev/disk/by-partlabel/recovery_a)
[ -b "$P" ] || die "no recovery_a"
[ "$(sed -n 's/^PARTNAME=//p' "/sys/class/block/${P##*/}/uevent")" = recovery_a ] || die "PARTNAME"
[ "$(blockdev --getsize64 "$P")" = "$SIZE" ] || die "partition size"
footer "$P" || die "no AVB footer on recovery_a"
[ -f "$CARD/entries/fedora.conf" ] || die "no boot entries on the card"
if fuser -s /usr/lib/sysimage/rpm/.rpm.lock 2>/dev/null; then die "a package transaction is running"; fi
# Flatpak: revokefs-fuse during the download, the staging lock during the import,
# fresh directories during the deployment.
if pgrep -x revokefs-fuse > /dev/null ||
	fuser -s /var/lib/flatpak/repo/tmp/staging-*-lock 2> /dev/null ||
	[ -n "$(find /var/lib/flatpak/app /var/lib/flatpak/runtime -maxdepth 4 -mmin -1 2> /dev/null | head -n 1)" ]; then
	die "a Flatpak installation is running, or ended less than a minute ago"
fi

echo "saving the old recovery_a"
cp --reflink=never "$P" "$BACKUP" && sync "$BACKUP" || die "backup"
[ "$(sha256sum "$BACKUP" | cut -d' ' -f1)" = "$(part_sha "$SIZE")" ] || die "the backup differs"

echo "writing"
dd if="$IMG" of="$P" bs=1M conv=fsync status=none
if [ "$(part_sha "$len")" != "$WANT" ] || ! footer "$P"; then
	dd if="$BACKUP" of="$P" bs=1M conv=fsync status=none
	[ "$(part_sha "$SIZE")" = "$(sha256sum "$BACKUP" | cut -d' ' -f1)" ] || die "write failed AND the old image did not come back; do not reboot"
	die "write failed; the old image is back"
fi

echo fedora > "$CARD/bootmenu.once" && sync || die "card write failed; the new image is in place"
echo "OK: recovery_a verified, rebooting into it in 5 s"
sleep 5
systemctl reboot --reboot-argument=recovery
