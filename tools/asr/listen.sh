#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# 麦克风实时字幕。只在你运行时才听，Ctrl-C 停止；声音和文字都不写入磁盘。
# ./listen.sh                 用系统默认麦克风
# ./listen.sh --test 文件.wav  用录音文件按实时速度模拟，不开麦克风
# ./listen.sh --cohere [...]   每句说完再用 Cohere 重写一遍（占 1.6 GB 内存和 3 个大核）
set -euo pipefail
D="$(cd "$(dirname "$0")" && pwd)"
# common-begin
A="${ASR_HOME:-$HOME/asr}"; export ASR_HOME="$A"
[ -x "$A/venv/bin/python" ] || { echo "还没安装，先运行 install.sh" >&2; exit 1; }
# 选容量过半的核（骁龙 870 上是四个 A77: 4-7）；取不到就不绑核
big=""; max=0
for f in /sys/devices/system/cpu/cpu[0-9]*/cpu_capacity; do [ -r "$f" ] && { read -r c <"$f"; [ "$c" -le "$max" ] || max=$c; }; done
for f in /sys/devices/system/cpu/cpu[0-9]*/cpu_capacity; do
  [ -r "$f" ] && { read -r c <"$f"; [ $((c*2)) -le "$max" ] || { n="${f%/cpu_capacity}"; big="$big,${n##*cpu}"; }; }
done
RUN=("$A/venv/bin/python" -I)
if [ -n "$big" ] && taskset -c "${big#,}" true 2>/dev/null; then RUN=(taskset -c "${big#,}" "${RUN[@]}"); fi
# common-end
CO=(); [ "${1:-}" != --cohere ] || { CO=(--cohere); shift; }
if [ "${1:-}" = --test ]; then exec "${RUN[@]}" "$D/asr.py" listen "${THREADS:-1}" "${CO[@]}" "${2:?要给一个 wav 文件}"; fi
[ $# = 0 ] || { echo "用法: $0 [--cohere] [--test 文件.wav]"; exit 2; }
if command -v pw-record >/dev/null; then
  CAP=(pw-record --rate 16000 --channels 1 --format s16 --latency 100ms)
  h="$(LC_ALL=C pw-record --help 2>&1 || true)"; [[ "$h" != *--raw* ]] || CAP+=(--raw)   # 新版不加 --raw 会带 AU 文件头
  CAP+=(-)
elif command -v parec >/dev/null; then CAP=(parec --raw --rate=16000 --channels=1 --format=s16le --latency-msec=100)
else echo "找不到 pw-record 或 parec" >&2; exit 1; fi
exec "${RUN[@]}" "$D/asr.py" listen "${THREADS:-1}" "${CO[@]}" -- "${CAP[@]}"
