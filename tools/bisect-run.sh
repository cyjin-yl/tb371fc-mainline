#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# bisect-run.sh: unattended bisect of the hang between GOOD and BAD (defaults:
# v6.12..v7.3; the 2026-12-21 run used GOOD=v7.3 BAD=v7.3.9). Run as the build
# user; tests run through sudo. Endpoints are confirmed first unless CONFIRMED=1.
# The hang is intermittent (about half the runs on a bad kernel), so a commit
# counts as good only after GOOD_RUNS survivals (default 4); one hang is bad.
set -u
M=/tank/hot/tb371fc-work/mainline; R=/tank/hot/tb371fc-work/tablet-sd-rescue
S=$M/linux-bisect; L=$M/bisect-run.log
log() { echo "$(date +%T) $*" | tee -a $L >&2; }
build() { $M/bisect-step.sh "$1" > $M/step-$1.out 2>&1; }
test1() { sudo -n bash $R/bisect-test.sh "$1" > $M/test-$1-$2.out 2>&1
          grep -o 'RESULT [a-z]*' $M/test-$1-$2.out | tail -1 | cut -d' ' -f2; }
GOOD=${GOOD:-v6.12}; BAD=${BAD:-v7.3}; GOOD_RUNS=${GOOD_RUNS:-4}
# a hang is definite; a survival must repeat
judge() { local r i
  for i in $(seq 1 $GOOD_RUNS); do r=$(test1 "$1" $i); log "$1 run $i: $r"; [ "$r" = good ] || break; done
  echo "$r"; }
checkout() { (cd $S && git checkout -q -f --detach "$1") >> $L 2>&1; }
endpoint() { local tag=$1 want=$2 n=bs-$1 r
  if [ ! -f $M/img-$n/tb371fc-$n.img ]; then checkout $tag; build $n || { log "$n build failed"; exit 1; }; fi
  r=$(judge $n); [ "$r" = stuck ] && { log "stuck at $n: needs a person"; exit 2; }
  [ "$r" = "$want" ] || { log "endpoint $tag is $r, expected $want: stopping"; exit 1; }
  log "endpoint $tag confirmed $r"; }
log "=== bisect-run start"
if [ "${CONFIRMED:-0}" != 1 ]; then
  grep -q "endpoint $BAD confirmed" $L 2>/dev/null || endpoint $BAD bad
  grep -q "endpoint $GOOD confirmed" $L 2>/dev/null || endpoint $GOOD good
fi
cd $S
git bisect log > /dev/null 2>&1 || { git bisect start $BAD $GOOD >> $L 2>&1; }
while :; do
  n=bs-$(git rev-parse --short=12 HEAD)
  log "step $n"
  if ! build $n; then
    # a broken build environment (image gone, disk full, lock) is not the commit's
    # fault: skipping would drain the bisect, so stop unless the error is in the source
    if grep -qE 'image not known|No space left|Error: |cannot open .*lock' $M/step-$n.out $M/build-$n.log 2>/dev/null; then
      log "$n build failed in the environment: stopping (see step-$n.out)"; exit 3; fi
    log "$n build failed: skip"; git bisect skip >> $L 2>&1; continue; fi
  r=$(judge $n)
  case "$r" in
    good|bad|skip) out=$(git bisect $r 2>&1); echo "$out" >> $L ;;
    *) log "stuck at $n: needs a person"; exit 2 ;;
  esac
  rm -rf $M/img-$n
  if echo "$out" | grep -q "is the first bad commit"; then log "=== DONE"; echo "$out" | head -20 | tee -a $L; exit 0; fi
done
