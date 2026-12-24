#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Sensors on Fedora (docs/sensors.md). Run with sudo, in this order:
#
#   install.sh files DIR           this tablet's sensor files, from tools/extract-sensors.sh
#   install.sh packages            hexagonrpc, libssc and iio-sensor-proxy with SSC support
#   install.sh hub TB_SENSORS HEXAGONRPCD
#                                  both programs, udev rules, start the hub's file server
#   install.sh cover near|far      the cover switch; which of the two "tb-sensors lid --print"
#                                  shows while the cover is closed
#   install.sh -r                  remove everything but the packages and the sensor files
set -eu
cd "$(dirname "$0")"
[ "$(id -u)" = 0 ] || { echo "run with sudo"; exit 1; }
# Where hexagonrpcd looks, from the device tree's model and compatible.
ROOT=/usr/share/qcom/sm8250/Lenovo/tb371fc
BIN=/usr/local/bin/tb-sensors
SERVER=/usr/local/bin/hexagonrpcd
SERVER_CONF=/etc/systemd/system/hexagonrpcd-sdsp.service.d/50-tb371fc.conf
# The DSP's own copy of the registry.
STATE=/var/lib/tb371fc-sensors
OVERRIDE=/etc/systemd/system/iio-sensor-proxy.service.d/50-tb371fc-hub.conf

case ${1:-} in
files)
	dir=$(realpath "${2:?which directory?}")
	[ ! -e "$ROOT" ] || { echo "$ROOT exists; move it away first"; exit 1; }
	mkdir -p "$ROOT/sensors/registry" "$ROOT/socinfo"
	x="tar --no-same-owner -xpf"
	$x "$dir/sensors-config.tar" -C "$ROOT/sensors" --strip-components=3 \
		vendor/etc/sensors/config vendor/etc/sensors/sns_reg_config
	mv "$ROOT/sensors/sns_reg_config" "$ROOT/sensors/sns_reg.conf"
	$x "$dir/sensors-registry.tar" -C "$ROOT/sensors/registry" --strip-components=3 sensors/registry/registry
	$x "$dir/sensors-registry.tar" -C "$ROOT/sensors" --strip-components=2 sensors/registry/sns_reg_version
	# Without these two, for sensors that the tablet does not have: loading one hangs the DSP.
	$x "$dir/sensors-sdsp.tar" -C "$ROOT" --exclude=sns_bring_to_ear.so --exclude=wigig_sensing.so dsp/sdsp
	cp "$dir"/socinfo/* "$ROOT/socinfo/"
	# The registry is private to Android's system user; here the file server runs as "fastrpc".
	chown -R root:root "$ROOT"; chmod -R u=rwX,go=rX "$ROOT"
	echo "$ROOT: $(find "$ROOT/sensors/config" -type f | wc -l) config, $(find "$ROOT/sensors/registry" -type f | wc -l) registry files"
	;;
packages)
	install -m 644 mobility.repo /etc/yum.repos.d/tb371fc-mobility.repo
	dnf -y install hexagonrpc libssc iio-sensor-proxy
	# An installed Fedora build is not always replaced by "install".
	ldd /usr/libexec/iio-sensor-proxy | grep -q libssc || dnf -y upgrade iio-sensor-proxy
	ldd /usr/libexec/iio-sensor-proxy | grep -q libssc || { echo "iio-sensor-proxy has no SSC support"; exit 1; }
	;;
hub)
	[ -d "$ROOT/sensors/registry" ] || { echo "first: install.sh files DIR"; exit 1; }
	command -v ssccli > /dev/null || { echo "first: install.sh packages"; exit 1; }
	for f in "${2:?where is tb-sensors?}" "${3:?where is the patched hexagonrpcd?}"; do
		[ -f "$f" ] || { echo "no $f"; exit 1; }
	done
	if [ ! -e "$STATE" ]; then
		mkdir -m 700 "$STATE"
		cp -a "$ROOT/sensors/registry" "$ROOT/sensors/sns_reg_version" "$STATE/"
	fi
	# Restarting the server makes the DSP crash once and start again, so only for a change.
	action=start
	cmp -s "$3" "$SERVER" && cmp -s systemd/hexagonrpcd-sdsp-tb371fc.conf "$SERVER_CONF" || action=restart
	install -m 755 "$2" "$BIN"
	install -m 755 "$3" "$SERVER"
	install -D -m 644 systemd/hexagonrpcd-sdsp-tb371fc.conf "$SERVER_CONF"
	install -D -m 644 systemd/iio-sensor-proxy-hub.conf "$OVERRIDE"
	install -D -m 644 udev/81-tb371fc-sensors.rules /etc/udev/rules.d/81-tb371fc-sensors.rules
	systemctl daemon-reload
	udevadm control --reload
	systemctl enable hexagonrpcd-sdsp
	systemctl $action hexagonrpcd-sdsp
	# A crash of the DSP can come first, and the list from before it does not count.
	[ $action = start ] || sleep 20
	"$BIN" wait 40 hall accel gyro mag ambient_light
	udevadm trigger --settle /dev/fastrpc-sdsp
	udevadm trigger --subsystem-match=rpmsg
	systemctl restart iio-sensor-proxy
	echo "the sensor hub has all sensors"
	;;
cover)
	case ${2:-} in near|far) ;; *) echo "near or far?"; exit 1 ;; esac
	[ -x "$BIN" ] || { echo "first: install.sh hub TB_SENSORS HEXAGONRPCD"; exit 1; }
	# logind suspends on a closed lid unless told otherwise, so its setting has to be in
	# force before the switch exists.
	install -D -m 644 logind/50-tb371fc-cover.conf /etc/systemd/logind.conf.d/50-tb371fc-cover.conf
	systemctl reload systemd-logind
	for p in HandleLidSwitch HandleLidSwitchExternalPower; do
		busctl get-property org.freedesktop.login1 /org/freedesktop/login1 \
			org.freedesktop.login1.Manager $p | grep -q '"ignore"' ||
			{ echo "logind still has another $p; nothing enabled"; exit 1; }
	done
	mkdir -p /etc/tb371fc
	printf '# The magnet state that means "cover closed"\nCLOSED=%s\n' "$2" > /etc/tb371fc/cover.conf
	install -m 644 systemd/tb-cover.service /etc/systemd/system/
	install -m 644 systemd/tb-cover-screen.service /etc/systemd/user/
	systemctl daemon-reload
	systemctl --global enable tb-cover-screen
	systemctl enable tb-cover
	systemctl restart tb-cover
	echo "now, as the desktop user: systemctl --user daemon-reload; systemctl --user start tb-cover-screen"
	;;
-r)
	systemctl disable --now tb-cover hexagonrpcd-sdsp 2> /dev/null || :
	systemctl --global disable tb-cover-screen 2> /dev/null || :
	for f in /etc/systemd/system/tb-cover.service /etc/systemd/user/tb-cover-screen.service "$OVERRIDE" "$SERVER_CONF" \
		/etc/systemd/logind.conf.d/50-tb371fc-cover.conf /etc/tb371fc/cover.conf \
		/etc/udev/rules.d/81-tb371fc-sensors.rules /etc/yum.repos.d/tb371fc-mobility.repo "$BIN" "$SERVER"; do
		unlink "$f" 2> /dev/null || :
	done
	systemctl daemon-reload; systemctl reload systemd-logind; udevadm control --reload
	echo "Log out and in to stop the screen helper. Fedora's iio-sensor-proxy: dnf distro-sync iio-sensor-proxy."
	echo "The sensor files stay in $ROOT, the copy of the DSP in $STATE."
	;;
*)
	sed -n 's/^#   \(install\|  .*both\)/\1/p' install.sh; exit 1 ;;
esac
