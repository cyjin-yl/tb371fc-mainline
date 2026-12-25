#!/bin/bash
# SPDX-License-Identifier: BSD-2-Clause-Patent
# Build the small UEFI image for the TB371FC, see docs/uefi.md. It is made from
# source only; the binary drivers of the Renegade Project are not downloaded.
#
#   uefi/build.sh keys DIR                       make TEST keys in DIR
#   uefi/build.sh build [options]                build out/uefi.kernel
#       --keys DIR      Secure Boot with DIR/{PK,KEK,db}.cer
#       --release       no debug output (default: debug output on the panel)
#       --qemu          debug output on the UART, only for QEMU
#   uefi/build.sh disk LINUX.efi OUT [DIR]       the "ramdisk": a FAT file system
#                                                with LINUX.efi, signed with DIR/db.*
#   uefi/build.sh sdcard LINUX.efi OUT [DIR]     a GPT SD card image with a FAT32 ESP
#                                                containing LINUX.efi, signed with DIR/db.*
#
# WORK (default ./uefi-work) takes the sources and the build, about 1.2 GB.
# Needs: git make gcc g++ aarch64-linux-gnu-gcc iasl uuid-dev python3 (set
# PYTHON_COMMAND if needed), openssl; sbsigntool, dosfstools, mtools for "disk"
# (plus gdisk/sgdisk for "sdcard"). Keep the .key files out of git.
set -euo pipefail

EDK2=https://github.com/tianocore/edk2.git
EDK2_REV=e7aac7fc137e247edad22f7ee53b9a1fba227397
MSM=https://github.com/edk2-porting/edk2-msm.git
MSM_REV=e1952621f419f8db60ed28271264e1b5184c571d
FD_BASE=0xCE000000

here=$(cd "$(dirname "$0")" && pwd)
work=$(realpath -m "${WORK:-uefi-work}")
jobs=${JOBS:-2}

usage() { sed -n '6,22s/^# \{0,1\}//p' "$0"; exit 2; }

keys() {
	mkdir -p "$1"
	local n
	for n in PK KEK db; do
		if [ -e "$1/$n.key" ]; then
			echo "$1/$n.key is there already, not touched" >&2
			continue
		fi
		(umask 077; openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
			-subj "/CN=TB371FC TEST $n/" -keyout "$1/$n.key" -out "$1/$n.crt" 2>/dev/null)
		openssl x509 -in "$1/$n.crt" -outform DER -out "$1/$n.cer"
	done
	echo "test keys: $1"
}

fetch() { # url revision directory
	[ -e "$3/.git" ] || git init -q "$3"
	[ "$(git -C "$3" rev-parse -q --verify HEAD || true)" != "$2" ] || return 0
	git -C "$3" fetch -q --depth 1 "$1" "$2"
	git -C "$3" checkout -q --detach FETCH_HEAD
}

sources() {
	mkdir -p "$work"
	if [ ! -e "$work/edk2/.patched" ]; then
		fetch "$EDK2" "$EDK2_REV" "$work/edk2"
		git -C "$work/edk2" submodule update -q --init --depth 1 -- \
			BaseTools/Source/C/BrotliCompress/brotli \
			MdeModulePkg/Library/BrotliCustomDecompressLib/brotli \
			MdeModulePkg/Universal/RegularExpressionDxe/oniguruma \
			CryptoPkg/Library/OpensslLib/openssl
		if [ -d "$here/edk2-patches" ]; then
			git -C "$work/edk2" -c user.name=build -c user.email=build@localhost am -q --keep-cr "$here"/edk2-patches/*.patch
		fi
		touch "$work/edk2/.patched"
	fi
	if [ ! -e "$work/msm/.patched" ]; then
		fetch "$MSM" "$MSM_REV" "$work/msm"
		git -C "$work/msm" -c user.name=build -c user.email=build@localhost am -q "$here"/*.patch
		touch "$work/msm/.patched"
	fi
}

build_image() {
	local target=DEBUG uart=0 keydir="" defs=()
	while [ $# -gt 0 ]; do
		case $1 in
		--keys) keydir=$(realpath "$2"); shift ;;
		--release) target=RELEASE ;;
		--qemu) uart=1 ;;
		*) usage ;;
		esac
		shift
	done
	if [ -n "$keydir" ]; then
		defs=(-D SECURE_BOOT_ENABLE=TRUE -D "PK_DEFAULT_FILE=$keydir/PK.cer"
			-D "KEK_DEFAULT_FILE1=$keydir/KEK.cer" -D "DB_DEFAULT_FILE1=$keydir/db.cer")
	fi
	sources
	local min=$work/msm/Platform/Lenovo/sm8250/tb371fc-min
	python3 "$here/check-map.py" "$work/msm/Platform/Lenovo/sm8250/Library/tb371fc/PlatformMemoryMapLib/PlatformMemoryMapLib.c"

	export WORKSPACE=$work PACKAGES_PATH=$work/edk2:$min/stub:$work/msm
	export EDK_TOOLS_PATH=$work/edk2/BaseTools CONF_PATH=$work/Conf
	export GCC5_AARCH64_PREFIX=${CROSS_COMPILE:-aarch64-linux-gnu-}
	export PYTHON_COMMAND=${PYTHON_COMMAND:-python3}
	mkdir -p "$CONF_PATH" "$work/out"
	make -s -C "$EDK_TOOLS_PATH" -j "$jobs"
	(
		cd "$work/edk2"
		set +eu --
		. ./edksetup.sh >/dev/null
		cd "$work"
		nice build -q -n "$jobs" -a AARCH64 -t GCC5 -b "$target" \
			-p Platform/Lenovo/sm8250/tb371fc-min.dsc -D "USE_UART=$uart" \
			-D "FIRMWARE_VER=$(git -C "$here" rev-parse --short HEAD 2>/dev/null || echo unknown)" \
			"${defs[@]}"
	)
	local fd=$work/Build/tb371fc-min/${target}_GCC5/FV/TB371FC_MIN_UEFI.fd shim=$work/out/shim
	"${GCC5_AARCH64_PREFIX}gcc" -c -o "$shim.o" -DUEFI_BASE=$FD_BASE \
		-DUEFI_SIZE="$(stat -c %s "$fd")" "$min/shim.S"
	"${GCC5_AARCH64_PREFIX}objcopy" -O binary "$shim.o" "$shim.bin"
	cat "$shim.bin" "$fd" >"$work/out/uefi.kernel"
	gzip -9nkf "$work/out/uefi.kernel"
	rm "$shim.o" "$shim.bin"
	ls -l "$work/out/"
}

disk() {
	local efi=$1 out=$2 dir=${3:-}
	tmp=$(mktemp -d)	# not local: the trap runs after the function
	trap 'rm -rf "$tmp"' EXIT
	if [ -n "$dir" ]; then
		sbsign --key "$dir/db.key" --cert "$dir/db.crt" --output "$tmp/efi" "$efi"
	else
		cp "$efi" "$tmp/efi"
	fi
	rm -f "$out"
	truncate -s $(($(stat -c %s "$tmp/efi") / 1048576 + 3))M "$out"
	mkfs.vfat -n TB371FC "$out" >/dev/null
	mmd -i "$out" ::/EFI ::/EFI/BOOT
	mcopy -i "$out" "$tmp/efi" ::/EFI/BOOT/BOOTAA64.EFI
	ls -l "$out"
}

sdcard() {
	local efi=$1 out=$2 dir=${3:-}
	tmp=$(mktemp -d)	# not local: the trap runs after the function
	trap 'rm -rf "$tmp"' EXIT
	if [ -n "$dir" ]; then
		sbsign --key "$dir/db.key" --cert "$dir/db.crt" --output "$tmp/efi" "$efi"
	else
		cp "$efi" "$tmp/efi"
	fi
	local efi_mb=$(($(stat -c %s "$tmp/efi") / 1048576 + 1))
	local need_mb=$((efi_mb + 40))
	local total_mb=64
	while [ "$total_mb" -lt "$need_mb" ]; do total_mb=$((total_mb * 2)); done
	local part_mb=$((total_mb - 4))
	rm -f "$out"
	truncate -s "${total_mb}M" "$out"
	sgdisk -o -n "1:2048:+${part_mb}M" -t 1:ef00 -c 1:TB371FC_ESP "$out" >/dev/null
	truncate -s "${part_mb}M" "$tmp/esp.fat"
	mkfs.vfat -F 32 -n TB371FC_ESP "$tmp/esp.fat" >/dev/null
	mmd -i "$tmp/esp.fat" ::/EFI ::/EFI/BOOT
	mcopy -i "$tmp/esp.fat" "$tmp/efi" ::/EFI/BOOT/BOOTAA64.EFI
	dd if="$tmp/esp.fat" of="$out" bs=512 seek=2048 conv=notrunc status=none
	ls -l "$out"
}

cmd=${1:-}
shift || usage
case $cmd in
keys) [ $# = 1 ] || usage; keys "$1" ;;
build) build_image "$@" ;;
disk) [ $# = 2 ] || [ $# = 3 ] || usage; disk "$@" ;;
sdcard) [ $# = 2 ] || [ $# = 3 ] || usage; sdcard "$@" ;;
*) usage ;;
esac
