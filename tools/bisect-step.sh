#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# bisect-step.sh [NAME]: build the vanilla commit checked out in linux-bisect
# (no patches: the series' SD patches are inert with this DTB) and pack it
# with the ml19 DTB (cpu-debug off) and the ml12u cmdline, trimmed config.
set -euo pipefail
M=/tank/hot/tb371fc-work/mainline; S=$M/linux-bisect
cd $S
SHA=$(git rev-parse --short=12 HEAD); NAME=${1:-bs-$SHA}
echo "$(date +%T) step $NAME at $(git describe --tags HEAD 2>/dev/null || echo $SHA)"
mkdir -p $M/out-bisect
cp $M/out/.config $M/out-bisect/.config
# Trim for build speed: drop debug info and the subsystems already ruled out
# (display/GPU, audio, camera, Wi-Fi, Bluetooth). The root is btrfs (PARTLABEL=fedora-root): keep it.
# NOTRIM=1 keeps the full config; EXTRA="-m DRM ..." re-enables parts after the trim.
[ -n "${NOTRIM:-}" ] || $S/scripts/config --file $M/out-bisect/.config -d DEBUG_INFO_DWARF_TOOLCHAIN_DEFAULT \
  -d DEBUG_INFO_DWARF4 -d DEBUG_INFO_DWARF5 -e DEBUG_INFO_NONE -d DRM -d SOUND \
  -d MEDIA_SUPPORT -d WLAN -d BT -d CFG80211 -d MAC80211 -d NFS_FS \
  -d KVM -d VIRTUALIZATION -d NETFILTER -d BRIDGE -d WIREGUARD -d NET_SCHED -d CAN \
  -d NFC -d MTD -d UBIFS_FS -d XFS_FS -d F2FS_FS -d NTFS3_FS -d STAGING -d ATA \
  -d USB_SERIAL -d USB_NET_DRIVERS -d RC_CORE -d INPUT_JOYSTICK -d INPUT_TABLET -d ETHERNET \
  -e EXFAT_FS -e EXT4_FS -e BLK_DEV_LOOP
[ -z "${EXTRA:-}" ] || $S/scripts/config --file $M/out-bisect/.config ${EXTRA}
export SRC=linux-bisect OUT=out-bisect
$M/mlbuild.sh olddefconfig > $M/build-$NAME.log 2>&1
$M/mlbuild.sh Image modules >> $M/build-$NAME.log 2>&1 || { echo "BUILD-FAIL $NAME"; tail -5 $M/build-$NAME.log; exit 1; }
cd $M
FIRMWARE=$M/fw-ml6 ./mlpack.sh $NAME dtb-ml19-nodbg.dtb cmdline-ml12u.txt
rm -rf $M/inst-$NAME
echo "$(date +%T) STEP-DONE $NAME"
