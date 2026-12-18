#!/bin/bash
# Assemble the firmware the boot ramdisk needs, from your own tablet and linux-firmware.
#
#   tools/extract-firmware.sh LINUX_FIRMWARE DEST
#
# LINUX_FIRMWARE  a checkout of linux-firmware (or a distribution's /usr/lib/firmware,
#                 uncompressed or .xz/.zst)
# DEST            the firmware tree to create (pass it to mkramdisk.sh)
#
# The device files are read over adb from the tablet's /vendor/firmware, which needs
# root (Magisk) on Android. They are signed vendor blobs: never commit or publish them.
# The list of files and where each comes from is boot/firmware.txt.
set -euo pipefail
R=$(cd "$(dirname "$0")/.." && pwd)
LF=$(realpath "${1:?usage: extract-firmware.sh LINUX_FIRMWARE DEST}")
DEST=$(realpath -m "${2:?usage: extract-firmware.sh LINUX_FIRMWARE DEST}")
ADB=${ADB:-adb}
mkdir -p "$DEST"
grep -vE '^\s*(#|$)' "$R/boot/firmware.txt" | while read -r path src from; do
	mkdir -p "$DEST/$(dirname "$path")"
	case $src in
	linux-firmware)
		f=$LF/$path
		if [ -f "$f" ]; then cp "$f" "$DEST/$path"
		elif [ -f "$f.xz" ]; then xz -dc "$f.xz" > "$DEST/$path"
		elif [ -f "$f.zst" ]; then zstd -qdc "$f.zst" > "$DEST/$path"
		else echo "missing in linux-firmware: $path"; exit 1; fi ;;
	device)
		$ADB exec-out "su -c 'cat $from'" > "$DEST/$path"
		[ -s "$DEST/$path" ] || { echo "could not read $from from the tablet"; exit 1; } ;;
	esac
	echo "$src	$path"
done
