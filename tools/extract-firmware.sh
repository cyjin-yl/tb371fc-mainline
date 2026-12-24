#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Assemble the firmware the boot ramdisk needs, from your own tablet and linux-firmware.
#
#   tools/extract-firmware.sh LINUX_FIRMWARE DEST
#
# LINUX_FIRMWARE  a checkout of linux-firmware (or a distribution's /usr/lib/firmware,
#                 uncompressed or .xz/.zst)
# DEST            the firmware tree to create (pass it to mkramdisk.sh)
#
# The device files are read over adb from the tablet (/vendor/firmware and the modem
# partition at /vendor/firmware_mnt), which needs
# root (Magisk) on Android. They are signed vendor blobs: never commit or publish them.
# The list of files and where each comes from is boot/firmware.txt.
#
# It also writes DEST.bd-address, this tablet's Bluetooth address as Android
# shows it; pass it to mkimage.sh as BDADDR=. Device-local: never commit it.
set -euo pipefail
R=$(cd "$(dirname "$0")/.." && pwd)
LF=$(realpath "${1:?usage: extract-firmware.sh LINUX_FIRMWARE DEST}")
DEST=$(realpath -m "${2:?usage: extract-firmware.sh LINUX_FIRMWARE DEST}")
ADB=${ADB:-adb}
mkdir -p "$DEST"
# read a file from the tablet; the size check catches a short read
pull() {
	$ADB exec-out "su -c 'cat $1'" > "$2"
	want=$($ADB exec-out "su -c 'stat -c %s $1'" | tr -d '\r')
	[ -s "$2" ] && [ "$(stat -c %s "$2")" = "$want" ] || { echo "could not read $1 from the tablet"; exit 1; }
}
# This unit's speaker build selects the amplifier tuning (TLMM 71 high: QS).
# The stock amplifier driver publishes the container it chose; debugfs is the
# fallback (not mounted on stock Android).
if [ -z "${SPEAKER:-}" ]; then
	g=$($ADB exec-out "su -c 'cat /sys/class/huaqin/interface/hw_info/tfa98xx 2>/dev/null; grep -m1 \"gpio71 \" /sys/kernel/debug/gpio 2>/dev/null'" | tr -d '\r')
	case $g in *_QS.cnt*|*gpio71\ *high*) SPEAKER=QS ;; *_YC.cnt*|*gpio71\ *low*) SPEAKER=YC ;;
	*) echo "cannot tell the speaker build; set SPEAKER=QS or SPEAKER=YC"; exit 1 ;; esac
	echo "speaker build: $SPEAKER"
fi
grep -vE '^\s*(#|$)' "$R/boot/firmware.txt" | sed "s/{SPEAKER}/$SPEAKER/" | while read -r path src from; do
	mkdir -p "$DEST/$(dirname "$path")"
	case $src in
	linux-firmware)
		f=$LF/$path
		if [ -f "$f" ]; then cp "$f" "$DEST/$path"
		elif [ -f "$f.xz" ]; then xz -dc "$f.xz" > "$DEST/$path"
		elif [ -f "$f.zst" ]; then zstd -qdc "$f.zst" > "$DEST/$path"
		else echo "missing in linux-firmware: $path"; exit 1; fi ;;
	device)
		pull "$from" "$DEST/$path" ;;
	device-pil)
		# the .mdt and every .bNN next to it, joined into one .mbn
		t=$(mktemp -d); b=${from%.mdt}; n=$(basename "$b")
		pull "$from" "$t/$n.mdt"
		for seg in $($ADB exec-out "su -c 'ls $b.b[0-9][0-9]'" | tr -d '\r'); do
			pull "$seg" "$t/$(basename "$seg")"
		done
		python3 "$R/tools/pil-squash.py" "$t/$n.mdt" "$DEST/$path"
		rm -r "$t" ;;
	device-camx:*)
		# register tables, cut from the CamX sensor module that carries them; a
		# tablet with other cameras can still boot, so this is not an error
		t=$(mktemp)
		pull "$from" "$t"
		python3 "$R/tools/camx-init.py" "$t" "${src#device-camx:}" "$DEST/$path" ||
			{ echo "warning: no $path, see boot/firmware.txt"; rm "$t"; continue; }
		rm "$t" ;;
	*) echo "unknown source $src for $path"; exit 1 ;;
	esac
	echo "$src	$path"
done
# The factory Bluetooth address (Settings > About > Status), for the DT's local-bd-address.
a=$($ADB exec-out "su -c 'settings get secure bluetooth_address'" | tr -d '\r\n')
if printf '%s' "$a" | grep -Eq '^[0-9A-Fa-f]{2}(:[0-9A-Fa-f]{2}){5}$'; then
	(umask 077; printf '%s\n' "$a" > "$DEST.bd-address"); echo "device	$DEST.bd-address"
else
	echo "no Bluetooth address from Android (turn Bluetooth on once); BDADDR stays unset"
fi
