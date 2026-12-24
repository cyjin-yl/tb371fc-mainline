#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# into-kernel.sh LINUX: build the NPU driver as part of the kernel tree LINUX.
# Its module is then signed and installed with the others, and does not mark
# the kernel as tainted.
set -eu
src=$(dirname "$0") acc=${1:?kernel tree}/drivers/accel
[ -f "$acc/Makefile" ] || { echo "no $acc/Makefile"; exit 1; }
mkdir -p "$acc/qcom_npu"
cp "$src"/npu_*.c "$src"/npu.h "$src"/qcom_npu_*.h "$acc/qcom_npu/"
printf '%s\n' '# SPDX-License-Identifier: GPL-2.0-only' 'obj-m := qcom_npu.o' \
	'qcom_npu-y := npu_drv.o npu_fw.o npu_gem.o npu_job.o' > "$acc/qcom_npu/Makefile"
# The Makefile of the kernel has no newline at its end.
grep -q qcom_npu "$acc/Makefile" || printf '\nobj-m += qcom_npu/\n' >> "$acc/Makefile"
