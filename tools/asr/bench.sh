#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# 测速: ./bench.sh            三个模型全跑
#       ./bench.sh stream     只跑一个: stream | offline | sense | cohere（cohere 要先 install.sh --cohere）
#       ./bench.sh offline 我的.wav    转写自己的 16 位 WAV（建议 30 秒以内）
# 线程数: THREADS=1 ./bench.sh（默认 2，cohere 默认 4），只用大核
set -euo pipefail
D="$(cd "$(dirname "$0")" && pwd)"; . <(sed -n '/^# common-begin/,/^# common-end/p' "$D/listen.sh")
if [ $# -gt 0 ]; then M=("$1"); shift; else M=(stream offline sense); fi
rc=0
for m in "${M[@]}"; do
  "${RUN[@]}" "$D/asr.py" bench "$m" "${THREADS:-$([ "$m" = cohere ] && echo 4 || echo 2)}" "$@" 2> >(grep -vE "resampler|_sample_rate|^ggml_vulkan|^load_backend|^$" >&2) || { echo "$m 失败" >&2; rc=1; }
done
exit $rc
