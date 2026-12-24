#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# variants.sh: build and test config variants of the checked-out bisect tree, one
# per line of variants.txt ("name|NOTRIM|EXTRA[|REF]"). A survival is repeated once.
set -u
M=/tank/hot/tb371fc-work/mainline; R=/tank/hot/tb371fc-work/tablet-sd-rescue; L=$M/variant.log
log() { echo "$(date +%T) $*" | tee -a $L; }
while IFS='|' read -r n notrim extra ref; do
  [ -z "$n" ] && continue; grep -q "^.* $n final:" $L 2>/dev/null && continue
  log "build $n (notrim=${notrim:-0} extra=${extra})"
  if [ -n "${ref:-}" ]; then git -C $M/linux-bisect checkout -q --detach "$ref" || { log "$n final: checkoutfail"; continue; }; log "$n at $(git -C $M/linux-bisect log --oneline -1)"; fi
  NOTRIM=$notrim EXTRA=$extra $M/bisect-step.sh $n > $M/step-$n.out 2>&1 < /dev/null || { log "$n final: buildfail"; continue; }
  r=
  for i in 1 2; do
    sudo -n bash $R/bisect-test.sh $n > $M/test-$n-$i.out 2>&1 < /dev/null
    r=$(grep -o 'RESULT [a-z]*' $M/test-$n-$i.out | tail -1 | cut -d' ' -f2); log "$n run $i: $r"
    [ "$r" = good ] || break
  done
  log "$n final: $r"
  [ "$r" = stuck ] && { log "stuck: needs a person"; exit 2; }
done < $M/variants.txt
log "=== variants done"
