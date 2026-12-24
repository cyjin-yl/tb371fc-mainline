#!/bin/bash
# SPDX-License-Identifier: LGPL-2.1-or-later
# Our side of the protocol against the simulated sensor. Needs no TB371FC.
set -eu
cd "$(dirname "$0")"
d=$(mktemp -d)
trap 'rm -r "$d"' EXIT
mkdir "$d/store"
gcc -std=gnu11 -Wall -Wextra -g -fsanitize=address,undefined -o "$d/t" ../driver/tbfp.c ../tools/tbfp-test.c
gcc -std=gnu11 -Wall -Wextra -g -shared -fPIC -o "$d/fake.so" fake-sensor.c
t() {	# finger, expected line, steps...
	local want=$2
	echo "$1" > "$d/finger"
	FAKE_FINGER=$d/finger ASAN_OPTIONS=verify_asan_link_order=0 LD_PRELOAD=$d/fake.so \
		"$d/t" "$d/store" - "${@:3}" > "$d/out" 2>&1 || true
	if grep -q -- "$want" "$d/out"; then echo "ok: ${*:3}, finger $1: $want"; else cat "$d/out"; exit 1; fi
}
t 1 "sample 20, error 0" enroll:20
t 1 "^1 fingers" list
t 1 "^RECOGNISED" auth:3
t 2 "^not recognised, error 1006" auth:1
t s "^not recognised, error 1094" auth:1
t 2 "^2 fingers" enroll:20 list
t 1 "^1 fingers" remove-first list
