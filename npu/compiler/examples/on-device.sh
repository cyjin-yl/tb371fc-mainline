#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Runs networks of this compiler on the NPU and compares with software.
# Only networks that examples/compare.rs found to be byte for byte equal to the
# stock compiler's are used. Stops at the first error.
#
# On the build machine, after prepare.py and compare:
#   on-device.sh pack COMPARE-DIR NPUC OUT.tar.gz   (NPUC: static aarch64 binary)
# On the tablet, in the unpacked directory:
#   ./on-device.sh dry     compile only and check the hashes, no NPU
#   ./on-device.sh         the same, then run; uses sudo
set -euo pipefail

# From simple to complex, and with few results that are cut to 0 or 255:
# max pool, 1x1, 3x3, depthwise, stride 2, depthwise with 64 channels,
# convolution with 64 inputs, 1x1 + pool, depthwise + pool, depthwise + 1x1
CASES=${CASES:-maxpool-012 kernel-001 outrange-003 dw-001 stride-001 dw-009 indepth-010
       chain2-009 chain2-014 chain2-012}
NODE=/dev/accel/accel0

TMP=
trap '[ -z "$TMP" ] || rm -r -- "$TMP"' EXIT

die() { echo "STOP: $*" >&2; exit 1; }

pack() {
    local from=$1 npuc=$2 out=$3 tmp name
    TMP=$(mktemp -d)
    tmp=$TMP
    mkdir "$tmp/ntc" "$tmp/ntc/cases"
    cp -- "$npuc" "$tmp/ntc/npuc"
    cp -- "$0" "$tmp/ntc/on-device.sh"
    chmod 755 "$tmp/ntc/npuc" "$tmp/ntc/on-device.sh"
    for name in $CASES; do
        grep -qx 'exact true' "$from/$name/checked.txt" || die "$name is not equal to its sample"
        mkdir "$tmp/ntc/cases/$name"
        sed -n 's/^hash //p' "$from/$name/checked.txt" > "$tmp/ntc/cases/$name/hash"
        # The plans of the equal file go into the graph, so that nothing is chosen again.
        awk 'NR == FNR { if ($1 == "places") places = $2; if ($1 == "plans") for (i = 2; i <= NF; i++) plan[i - 1] = $i; next }
             $1 != "input" { $0 = $0 " plan=" plan[++n] } { print }
             END { if (places != "") print "places at=" places }' \
            "$from/$name/checked.txt" "$from/$name/graph.txt" > "$tmp/ntc/cases/$name/graph.txt"
        # Weights and biases of our own networks; pooling has none.
        find "$from/$name" -maxdepth 1 -name '[wb][0-9]*' -exec cp -t "$tmp/ntc/cases/$name" {} +
    done
    tar -C "$tmp" --owner=0 --group=0 -czf "$out" ntc
    echo "$out"
}

dry() {
    local name hash
    TMP=$(mktemp -d)
    for name in $CASES; do
        hash=$(./npuc compile "cases/$name/graph.txt" "$TMP" | sed -n 's/^hash //p') ||
            die "$name does not compile"
        [ "$hash" = "$(cat "cases/$name/hash")" ] || die "$name: hash $hash is not the checked one"
    done
    echo "all networks have the checked hash"
}

last_line_time() { sudo dmesg | sed -n 's/^\[ *\([0-9.]*\)\].*/\1/p' | tail -n 1; }

# Warnings and errors of the NPU driver, and every line of the SMMU, after time $1.
new_errors() {
    { sudo dmesg --level=emerg,alert,crit,err,warn | grep -iE 'npu|arm-smmu|Oops|BUG:|Unable to handle' || true
      sudo dmesg | grep -i 'arm-smmu' || true; } |
        awk -v t="$1" '{ s = $0; sub(/^\[ */, "", s); if (s + 0 > t + 0) print }' | sort -u
}

run() {
    local name since errors status n=0
    [ -c "$NODE" ] || die "there is no $NODE; modprobe qcom_npu"
    for name in $CASES; do
        echo "== $name: $(sed 1d "cases/$name/graph.txt" | cut -d ' ' -f 1-4 | paste -sd ';')"
        since=$(last_line_time)
        [ -n "$since" ] || die "cannot read dmesg"
        status=0
        sudo timeout -k 5 30 ./npuc check "cases/$name/graph.txt" "$(cat "cases/$name/hash")" || status=$?
        sleep 1
        errors=$(new_errors "$since")
        [ -z "$errors" ] || die "$name: kernel messages:
$errors"
        [ "$status" = 0 ] || die "$name failed with status $status (124: more than 30 s)"
        n=$((n + 1))
    done
    echo "$n networks passed, no kernel errors"
}

case ${1-run} in
pack) [ $# = 4 ] || die "usage: $0 pack COMPARE-DIR NPUC OUT.tar.gz"; pack "$2" "$3" "$4" ;;
dry) cd -- "$(dirname -- "$0")"; dry ;;
run) cd -- "$(dirname -- "$0")"; dry; run ;;
*) die "unknown command $1" ;;
esac
