#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# 安装语音识别到 ~/asr。普通用户运行，不需要 root，可重复运行（断点续传）。
# 用法: ./install.sh [-y] [--no-sensevoice] [--cohere]
# Hugging Face 连不上时: HF_MIRROR=https://hf-mirror.com ./install.sh（所有文件都校验 SHA-256）
set -euo pipefail
DEST="$HOME/asr"; HERE="$(cd "$(dirname "$0")" && pwd)"
YES=0; SENSE=1; COHERE=0; once=0  # once: MB，不用解压的下载
for a in "$@"; do case "$a" in
  -y) YES=1;; --no-sensevoice) SENSE=0;; --cohere) COHERE=1;;
  *) echo "用法: $0 [-y] [--no-sensevoice] [--cohere]"; exit 2;; esac; done
die(){ echo "错误: $*" >&2; exit 1; }
[ "$(id -u)" != 0 ] || [ "${ASR_TEST_ROOT:-}" = 1 ] || die "请用普通用户运行，不要用 root / sudo"
for c in curl sha256sum python3 df stat; do command -v $c >/dev/null || die "缺少命令 $c"; done
ARCH="$(uname -m)"
case "$ARCH" in aarch64|x86_64) ;; *) die "不支持的架构 $ARCH";; esac

R=https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models
HF="${HF_MIRROR:-https://huggingface.co}"; HF="${HF%/}"
Q=$HF/csukuangfj2/sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25/resolve/68818b2313fe77bd06f6a7c5068ff3ef59d02b8a/test_wavs
# 字节数 sha256 URL
MODELS="133895136 fa5f63d618e5a01526e275a358bb7772e403f84808a4769fba52cffd8160bf74 $R/sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-punct-int8-2026-06-05.tar.bz2
136396739 5d02c36d7b44e886b7c8f0d8e051f8713acab96c264bb6ef9e718be39a6a2224 $R/sherpa-onnx-x-asr-zipformer-transducer-zh-en-punct-int8-2026-06-03.tar.bz2"
[ $SENSE = 0 ] || MODELS="$MODELS
163002883 7d1efa2138a65b0b488df37f8b89e3d91a60676e416f515b952358d83dfd347e $R/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17.tar.bz2"
WAVS="1003794 b43bbd0bd982c3cc88081f64389bf29fe9e9a01287d44f0b15887bc49c2b352a $Q/fast1.wav
1831074 3cc59ec494f71135ff5761717e20597f0559b43f793dd72ae4924b86c5e038d8 $Q/raokouling.wav
741186 33f85268f7fbad6b3152b9ab051edab1a85082fde66bccff61d7f5ef7b437e58 $Q/noise2.wav
1677606 7ae35f5d8f038e518f3abdeda5f78d71cb2f67c9ca29cb9a49a0b4d0702909bd $Q/f1_noise.wav"
CO="1404711296 27ce7f9d9a69bf00353e8d69a17a4a79f070fad993a3e836ab76514589da8890 $HF/handy-computer/cohere-transcribe-2.0-gguf/resolve/c5ee570b152bafdede71a08da15a10526d889209/cohere-transcribe-2.0-Q4_K_M.gguf"
COF="$DEST/models/cohere-transcribe-2.0-Q4_K_M.gguf"
if [ "$ARCH" = aarch64 ]; then
  UV="17124948 48006965143d897c13ea391911db5611305bddbfb87cd3703ee5ffe72515a471 https://files.pythonhosted.org/packages/c0/6d/7b67b9def9b7f3fa40141c2fba461f33e88d3c55f0be90e55c77386b201d/uv-0.14.0-py3-none-manylinux_2_28_aarch64.whl"
else
  UV="17846710 db600d1278ae358b79cad74f956e1e147a9d234303dbf67c2749bb9f0446bb66 https://files.pythonhosted.org/packages/82/2e/71128f4d8235d7d82560f0c9ab305f26880a2122e4402f464dff7aae14f1/uv-0.14.0-py3-none-manylinux2014_x86_64.manylinux_2_17_x86_64.whl"
fi

# 有现成轮子的 Python: 3.12-3.15，普通版（非 free-threaded），且能建 venv
py_ok(){ "$1" -I -c 'import sys,sysconfig,venv,ensurepip
sys.exit(not((3,12)<=sys.version_info[:2]<=(3,15) and not sysconfig.get_config_var("Py_GIL_DISABLED")))' 2>/dev/null; }
PY=""
for p in ${ASR_PYTHON:-python3 python3.15 python3.14 python3.13 python3.12}; do
  p="$(command -v "$p" 2>/dev/null)" && py_ok "$p" && { PY="$p"; break; }
done

unpacked(){ [ -f "$DEST/models/$(basename "$1" .tar.bz2)/.ok" ]; }
total=0; add(){ total=$((total+$1)); }
echo "安装到: $DEST"
while read -r n _ u; do unpacked "$u" || { add "$n"; echo "  模型  $((n/1000000)) MB  $(basename "$u")"; }; done <<<"$MODELS"
while read -r n _ u; do [ -f "$DEST/samples/$(basename "$u")" ] || add "$n"; done <<<"$WAVS"
if ! "$DEST/venv/bin/python" -I -c 'import sherpa_onnx,numpy' 2>/dev/null; then
  add 35000000; echo "  运行库 约 35 MB  sherpa-onnx 2.0.4 + numpy"
  if [ -z "$PY" ]; then add 50000000; echo "  系统 Python（$(python3 -V)）没有合适的轮子，另下载独立 Python 3.14，约 50 MB，也只放在 $DEST"; fi
fi
if [ $COHERE = 1 ]; then
  [ -f "$COF" ] || { add "${CO%% *}"; once=1405; echo "  模型  1405 MB  $(basename "$COF")"; }
  "$DEST/venv/bin/python" -I -c 'import transcribe_cpp' 2>/dev/null || { add 19000000; echo "  运行库 约 19 MB  transcribe-cpp 0.6.0"; }
fi
echo "总下载量: 约 $((total/1000000)) MB（不算 Cohere，装好约占 700 MB）"
if [ $YES = 0 ] && [ $total -gt 0 ]; then read -r -p "继续？[y/N] " a; [[ "$a" = [yY]* ]] || exit 0; fi
mkdir -p "$DEST"/{dl,models,samples,npu}
free=$(( $(df -Pk "$DEST" | awk 'NR==2{print $4}') / 1024 ))
[ $total = 0 ] || [ "$free" -gt $((total/1000000*2-once+400)) ] || die "磁盘空间不够，只剩 ${free} MB"

good(){ [ -f "$1" ] && [ "$(stat -c %s "$1")" = "$2" ] && echo "$3  $1" | sha256sum -c --status; }
# get 文件 字节 sha256 URL: 未完成的留在 .part，下次续传；校验不过就删掉重下一次
get(){
  local f=$1 n=$2 s=$3 u=$4 t part; part="$f.part"
  good "$f" "$n" "$s" && return
  for t in 1 2; do
    echo "下载 $(basename "$f")"
    if [ "$(stat -c %s "$part" 2>/dev/null || echo 0)" != "$n" ]; then
      curl -fL --proto '=https' --proto-redir '=https' --progress-bar --retry 5 --retry-delay 3 --retry-all-errors --connect-timeout 20 -C - -o "$part" "$u" \
        || { [ "$(stat -c %s "$part" 2>/dev/null || echo 0)" -ge "$n" ] || die "下载中断: $(basename "$f")。再运行一次会接着下"; }
    fi
    if good "$part" "$n" "$s"; then mv -f "$part" "$f"; echo "校验通过 $(basename "$f")"; return; fi
    echo "校验不过，删除重下" >&2; rm -f "$part"
  done
  die "$(basename "$f") 两次校验都不过，停止"
}

if ! "$DEST/venv/bin/python" -I -c 'import sherpa_onnx,numpy' 2>/dev/null; then
  if [ -z "$PY" ]; then
    read -r n s u <<<"$UV"; w="$DEST/dl/$(basename "$u")"; get "$w" "$n" "$s" "$u"
    python3 -I - "$w" "$DEST/dl/uv" <<'P'
import sys,zipfile,os
z=zipfile.ZipFile(sys.argv[1]); n=[x for x in z.namelist() if x.endswith('/scripts/uv')][0]
open(sys.argv[2],'wb').write(z.read(n)); os.chmod(sys.argv[2],0o755)
P
    export UV_PYTHON_INSTALL_DIR="$DEST/python" UV_CACHE_DIR="$DEST/dl/uv-cache" UV_NO_CONFIG=1
    "$DEST/dl/uv" python install --no-bin 3.14
    PY="$("$DEST/dl/uv" python find --managed-python 3.14)"; py_ok "$PY" || die "独立 Python 不可用"
    rm -rf "$DEST/dl/uv" "$DEST/dl/uv-cache" "$w"
  fi
  echo "使用 $("$PY" -V) ($PY)"
  "$PY" -m venv --clear "$DEST/venv"
  # Fedora 45 的 venv 把 lib 和 lib64 分成两个目录，sherpa-onnx 的两个轮子会被拆开，互相找不到动态库。合成一个。
  if [ -d "$DEST/venv/lib64" ] && [ ! -L "$DEST/venv/lib64" ]; then
    cp -a "$DEST/venv/lib64/." "$DEST/venv/lib/"; rm -rf "$DEST/venv/lib64"; ln -s lib "$DEST/venv/lib64"
  fi
  "$DEST/venv/bin/python" -m pip install --isolated --disable-pip-version-check --no-cache-dir --no-deps --only-binary :all: --require-hashes -r "$HERE/requirements.txt"
fi

while read -r n s u; do
  unpacked "$u" && continue
  a="$DEST/dl/$(basename "$u")"; d="$(basename "$u" .tar.bz2)"
  get "$a" "$n" "$s" "$u"; echo "解压 $d"; rm -rf "$DEST/models/$d"
  python3 -I -c 'import sys,tarfile; tarfile.open(sys.argv[1]).extractall(sys.argv[2],filter="data")' "$a" "$DEST/models"
  touch "$DEST/models/$d/.ok"; rm -f "$a"
done <<<"$MODELS"
while read -r n s u; do get "$DEST/samples/$(basename "$u")" "$n" "$s" "$u"; done <<<"$WAVS"
if [ $COHERE = 1 ]; then
  read -r n s u <<<"$CO"; get "$COF" "$n" "$s" "$u"
  "$DEST/venv/bin/python" -I -c 'import transcribe_cpp' 2>/dev/null || \
    "$DEST/venv/bin/python" -m pip install --isolated --disable-pip-version-check --no-cache-dir --no-deps --only-binary :all: --require-hashes -r "$HERE/requirements-cohere.txt"
fi
if [ "$HERE" != "$DEST" ]; then
  cp "$HERE"/{asr.py,bench.sh,listen.sh,install.sh,requirements.txt,requirements-cohere.txt,README.md} "$DEST/"; cp -r "$HERE/npu/." "$DEST/npu/"
fi
"$DEST/venv/bin/python" -I -c 'import sherpa_onnx,numpy; print("运行库正常: sherpa-onnx",sherpa_onnx.__version__)'
echo "完成。测速: ~/asr/bench.sh    实时字幕: ~/asr/listen.sh    占用: $(du -sh "$DEST" | cut -f1)"
