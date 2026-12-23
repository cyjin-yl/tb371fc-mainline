#!/system/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Stock Android, root shell: sh run.sh SCRIPT.py [ARG]... with Termux's python3
T=/data/data/com.termux/files/usr
cd "$(dirname "$0")" || exit 1
export LD_LIBRARY_PATH=/vendor/lib64:$T/lib PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1
exec timeout 60 $T/bin/python3 "$@"
