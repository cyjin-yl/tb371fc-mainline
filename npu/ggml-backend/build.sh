#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 cyjin-yl
# SPDX-License-Identifier: AGPL-3.0-only
set -euo pipefail
cd "$(dirname "$0")"
: "${GGML_SRC:?set GGML_SRC to the absolute path of the matching ggml checkout}"
target=${1:-host}
args=()
case "$target" in
    host) args=(-DGGML_NATIVE=ON) ;;
    aarch64) args=(-DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR=aarch64
                  -DCMAKE_C_COMPILER=aarch64-linux-gnu-gcc -DCMAKE_CXX_COMPILER=aarch64-linux-gnu-g++
                  -DGGML_CPU_ARM_ARCH=armv8.2-a+dotprod+fp16) ;;
    *) echo 'usage: build.sh [host|aarch64]' >&2; exit 2 ;;
esac
cmake -S . -B "build-$target" -G Ninja -DGGML_SRC="$GGML_SRC" -DGGML_CCACHE=OFF -DCMAKE_BUILD_TYPE=Release "${args[@]}"
cmake --build "build-$target" --parallel "${JOBS:-2}" --target ggml-qcom-npu ggml-npu-test
