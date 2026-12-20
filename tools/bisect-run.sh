#!/bin/bash
# bisect-run.sh: unattended 6.12 -> 7.3 bisect of the reclaim freeze. Run as the
# build user; tests run through sudo. Endpoints are confirmed first.
set -u
M=/tank/hot/tb371fc-work/mainline; R=/tank/hot/tb371fc-work/tablet-sd-rescue
S=$M/linux-bisect; L=$M/bisect-run.log
log() { echo "$(date +%T) $*" | tee -a $L >&2; }
build() { $M/bisect-step.sh "$1" > $M/step-$1.out 2>&1; }
test1() { sudo -n bash $R/bisect-test.sh "$1" > $M/test-$1-$2.out 2>&1
          grep -o 'RESULT [a-z]*' $M/test-$1-$2.out | tail -1 | cut -d' ' -f2; }
# a freeze is definite; a survival must repeat (one run in about 15 survived once)
judge() { local r; r=$(test1 "$1" 1); log "$1 run 1: $r"
  if [ "$r" = good ]; then r=$(test1 "$1" 2); log "$1 run 2: $r"; fi
  echo "$r"; }
checkout() { (cd $S && git checkout -q -f --detach "$1") >> $L 2>&1; }
endpoint() { local tag=$1 want=$2 n=bs-$1 r
  if [ ! -f $M/img-$n/tb371fc-$n.img ]; then checkout $tag; build $n || { log "$n build failed"; exit 1; }; fi
  r=$(judge $n); [ "$r" = stuck ] && { log "stuck at $n: needs a person"; exit 2; }
  [ "$r" = "$want" ] || { log "endpoint $tag is $r, expected $want: stopping"; exit 1; }
  log "endpoint $tag confirmed $r"; }
log "=== bisect-run start"
grep -q "endpoint v7.3 confirmed" $L 2>/dev/null || endpoint v7.3 bad
grep -q "endpoint v6.12 confirmed" $L 2>/dev/null || endpoint v6.12 good
cd $S
git bisect log > /dev/null 2>&1 || { git bisect start v7.3 v6.12 >> $L 2>&1; }
while :; do
  n=bs-$(git rev-parse --short=12 HEAD)
  log "step $n"
  if ! build $n; then log "$n build failed: skip"; git bisect skip >> $L 2>&1; continue; fi
  r=$(judge $n)
  case "$r" in
    good|bad|skip) out=$(git bisect $r 2>&1); echo "$out" >> $L ;;
    *) log "stuck at $n: needs a person"; exit 2 ;;
  esac
  rm -rf $M/img-$n
  if echo "$out" | grep -q "is the first bad commit"; then log "=== DONE"; echo "$out" | head -20 | tee -a $L; exit 0; fi
done
