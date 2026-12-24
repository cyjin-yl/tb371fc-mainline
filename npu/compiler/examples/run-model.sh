#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Runs one complete network, imported from a TFLite model, on the NPU with test
# images and compares every byte with `npuc reference`.
#
# The files of the network are not in the repository. This directory needs:
#   npuc            the compiler and runner
#   compare         examples/compare.rs, only for `prepare`
#   model.tflite    the model, and model.sha256 with its checksum
#   images/*.in     NHWC bytes; labels.txt with a name for each class (optional)
#
#   ./run-model.sh prepare SAMPLE-DIR   import the model, take the plans of an equal sample
#                                       and check that the file has the same structure
#   ./run-model.sh dry                  all checks before a run, without the NPU
#   ./run-model.sh                      the same, then run; uses sudo
set -euo pipefail

NODE=/dev/accel/accel0
die() { echo "STOP: $*" >&2; exit 1; }
cd -- "$(dirname -- "$0")"

model() { sha256sum --quiet --strict -c model.sha256 || die "the model is another file"; }

prepare() {
    model
    ./npuc import model.tflite .
    # Writes graph.txt with plans to planned.txt.
    ./compare structure graph.txt "$1" planned.txt | tee structure.txt
    grep -qx 'same structure: yes' structure.txt || die "the structure is not that of the sample"
    mkdir -p out
    ./npuc compile planned.txt out | sed -n 's/^hash //p' > hash
    grep -q "hash $(cat hash)\$" structure.txt || die "the hash is not the one of the structure check"
    sha256sum planned.txt [wb][0-9]* > files.sha256
}

dry() {
    local image
    model
    sha256sum --quiet --strict -c files.sha256 || die "the graph or its weights changed"
    grep -qx 'same structure: yes' structure.txt || die "the structure was not checked"
    [ ! -e out/part1 ] || die "there are old files of several parts in out"
    # Compiling fails if a block leaves its tensor or its constants.
    ./npuc compile planned.txt out > out/log || die "the network does not compile"
    grep 'all inside their tensors' out/log || die "no result of the bounds check"
    [ "hash $(cat hash)" = "$(grep '^hash ' out/log)" ] || die "the hash is not the checked one"
    for image in images/*.in; do
        ./npuc reference planned.txt "$image" out/soft
        echo "$image, in software: $(best out/soft)"
    done
    echo "checks passed: model, structure, bounds, hash $(cat hash)"
}

# The three largest values of a file of f32.
best() {
    od -An -v -tf4 -w4 "$1" | awk '{ print NR - 1, $1 }' | sort -k 2,2 -g -r | head -n 3 |
        while read -r class p; do
            printf '%s %s (%.3f); ' "$class" "$(sed -n "$((class + 1))p" labels.txt 2>/dev/null)" "$p"
        done
}

last_line_time() { sudo dmesg | sed -n 's/^\[ *\([0-9.]*\)\].*/\1/p' | tail -n 1; }

# Warnings and errors of the NPU driver, and every line of the SMMU, after time $1.
new_errors() {
    { sudo dmesg --level=emerg,alert,crit,err,warn | grep -iE 'npu|arm-smmu|Oops|BUG:|Unable to handle' || true
      sudo dmesg | grep -i 'arm-smmu' || true; } |
        awk -v t="$1" '{ s = $0; sub(/^\[ */, "", s); if (s + 0 > t + 0) print }' | sort -u
}

run() {
    local since errors status=0
    [ -c "$NODE" ] || die "there is no $NODE; modprobe qcom_npu"
    since=$(last_line_time)
    [ -n "$since" ] || die "cannot read dmesg"
    sudo timeout -k 5 60 ./npuc check planned.txt "$(cat hash)" images/*.in > out/run 2>&1 || status=$?
    cat out/run
    sleep 1
    errors=$(new_errors "$since")
    [ -z "$errors" ] || die "kernel messages:
$errors"
    [ "$status" = 0 ] || die "failed with status $status (124: more than 60 s)"
    grep -qx 'result: equal' out/run || die "not every byte is equal"
    echo "passed: every byte equal, no kernel errors"
}

case ${1-run} in
prepare) [ $# = 2 ] || die "usage: $0 prepare SAMPLE-DIR"; prepare "$2" ;;
dry) dry ;;
run) dry; run ;;
*) die "unknown command $1" ;;
esac
