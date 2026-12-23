#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Copy the sensor hub's files from your own tablet, over adb with root (Magisk) on Android.
#
#   tools/extract-sensors.sh DEST        then: settings/sensors/install.sh files DEST
#
# The configuration and the registry (with this tablet's factory calibration) are vendor
# material and device-local: never commit or publish DEST. docs/sensors.md says what each is.
set -eu
DEST=${1:?usage: extract-sensors.sh DEST}
ADB=${ADB:-adb}
mkdir -p "$DEST/socinfo"
# tar keeps the modification times: the hub compares them with the ones in its registry.
pull() {
	$ADB exec-out "su -c 'tar -C $1 -cf - $2 2>/dev/null'" > "$DEST/$3"
	tar -tf "$DEST/$3" | grep -q "$4" || { echo "$3: $4 is missing"; exit 1; }
	echo "$3"
}
pull / vendor/etc/sensors sensors-config.tar sns_reg_config
pull /mnt/vendor/persist sensors sensors-registry.tar registry/registry/
pull /vendor dsp/sdsp sensors-sdsp.tar fastrpc_shell_2
for f in hw_platform platform_subtype platform_subtype_id platform_version revision soc_id; do
	$ADB exec-out "su -c 'cat /sys/devices/soc0/$f'" > "$DEST/socinfo/$f"
	[ -s "$DEST/socinfo/$f" ] || { echo "socinfo/$f is empty"; exit 1; }
done
echo socinfo
