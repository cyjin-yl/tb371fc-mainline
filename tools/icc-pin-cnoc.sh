#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Pin the SM8250 config NoC (BCM CN0) high through the interconnect debugfs
# test client, by voting on the CPU -> SDCC2 register path.
# Needs a kernel with INTERCONNECT_ALLOW_WRITE_DEBUGFS (debug only).
set -e
T=/sys/kernel/debug/interconnect/test_client
echo chm_apps > $T/src_node
echo qhs_sdc2 > $T/dst_node
echo 1 > $T/get
echo ${1:-1000000} > $T/avg_bw
echo ${1:-1000000} > $T/peak_bw
echo 1 > $T/commit
grep -A3 -E '^ *qhs_sdc2|^ *qhn_cnoc|^ *chm_apps' /sys/kernel/debug/interconnect/interconnect_summary | head -20
