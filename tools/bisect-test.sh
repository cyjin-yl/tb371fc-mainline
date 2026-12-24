#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# bisect-test.sh NAME: live-boot img-NAME, run split B, and print
#   RESULT good   heartbeat alive 150 s after membw (board rebooted to Android by sysrq)
#   RESULT bad    heartbeat stopped (wdtd stops feeding; qcom_wdt resets to Android)
#   RESULT skip   the image never came up, but the board found its way back to Android
#   RESULT stuck  the board is not back in Android: a person is needed
# Run as root from tablet-sd-rescue (tb.py, live-boot.sh, adbc on port 5038).
set -u
cd /tank/hot/tb371fc-work/tablet-sd-rescue
# one test on the board at a time (variants and side tests may overlap)
exec 8> /run/tb-bisect-test.lock; flock 8
# children that outlive the test (the adb server, live-boot) must not inherit fd 8,
# or they hold the lock for ever: every such call gets 8>&-
M=/tank/hot/tb371fc-work/mainline; N=$1; IMG=$M/img-$N/tb371fc-$N.img
log() { echo "$(date +%T) $*"; }
adb_state() { timeout 5 env ADB_PORT=5038 HOME=/root ./adbc get-state 2>/dev/null 8>&-; }
wait_android() { local end=$(( $(date +%s) + $1 ))
  while [ $(date +%s) -lt $end ]; do [ "$(adb_state)" = device ] && return 0; sleep 5; done; return 1; }
result() { log "RESULT $1"; echo "RESULT $1"; exit 0; }
cat > hbage.sh <<'H'
a=$(cut -d. -f1 /proc/uptime); b=$(dmesg | grep TB-BAT | tail -1 | sed -E 's/^\[ *([0-9]+)\..*/\1/'); echo "HB $((a-${b:-0}))"
H
wait_android 600 || { log "not in Android before the test"; result stuck; }
log "live-boot $N"
# live-boot.sh returns only once the board is back in Android (LIVE-DONE): run it
# in the background and wait for "card ready"
rm -f live-$N.out
(setsid env ADB_PORT=5038 bash live-boot.sh $N $IMG > live-$N.out 2>&1 < /dev/null 8>&- &)
end=$(( $(date +%s) + 400 ))
until grep -q "card ready" live-$N.out 2>/dev/null; do
  [ $(date +%s) -lt $end ] || { log "live-boot failed: $(tail -1 live-$N.out)"; result stuck; }
  sleep 3
done
end=$(( $(date +%s) + 300 )); up=
while [ $(date +%s) -lt $end ]; do
  o=$(timeout 12 python3 tb.py sh 'echo "W=$(systemctl is-active tb-wdtd) K=$(uname -r)"' 6 2>/dev/null)
  case "$o" in *W=active*) up=1; break;; esac
  sleep 5
done
if [ -z "$up" ]; then
  log "no shell with wdtd armed in 300 s: sysrq reboot through whatever shell answers"
  timeout 10 python3 tb.py sh "echo b > /proc/sysrq-trigger" 3 > /dev/null 2>&1
  wait_android 300 && result skip; result stuck
fi
log "up: $(echo "$o" | grep -o 'K=[^ ]*')"
# report what wdtd saw before the last reset (reason and USB state only; the dump
# itself stays on the card), then mark the dumps as read
d=$(timeout 12 python3 tb.py sh 'for f in /var/log/wdtd-dump-*.txt; do [ -e "$f" ] || continue; echo "DUMP $(basename $f) $(head -2 $f | tr "\n" " ")"; grep -a -i -E "dwc3|udc|gadget|usb [0-9]|typec|ps5169|pm8150b|vbus" $f | tail -5 | cut -c1-160 | sed "s/^/DUMPL /"; mv $f $f.seen; done' 8 2>/dev/null | grep -a -E '^DUMP' | sed -E 's/[0-9A-Fa-f]{2}(:[0-9A-Fa-f]{2}){5}/<mac>/g; s/[A-Z0-9]{12,}/<id>/g')
[ -n "$d" ] && echo "$d" | while read -r l; do log "$l"; done
# keep the board's tb-wdtd at the version in wdtd.py here (heartbeat + pty checks)
want=$(md5sum < wdtd.py | cut -c1-32)
have=$(timeout 12 python3 tb.py sh "md5sum < /usr/local/sbin/tb-wdtd.py" 6 2>/dev/null | grep -o '[0-9a-f]\{32\}' | head -1)
if [ "$have" != "$want" ]; then
  timeout 10 python3 tb.py sh ": > /root/wdtd.b64" 4 > /dev/null 2>&1
  for c in $(base64 -w1500 wdtd.py); do
    timeout 10 python3 tb.py sh "echo $c >> /root/wdtd.b64" 4 > /dev/null 2>&1
  done
  o=$(timeout 15 python3 tb.py sh "base64 -d /root/wdtd.b64 > /root/wdtd.py && md5sum < /root/wdtd.py | cut -c1-32 | grep -qx $want && command cp -f /root/wdtd.py /usr/local/sbin/tb-wdtd.py && systemctl restart tb-wdtd && sleep 2 && echo W2=\$(systemctl is-active tb-wdtd)" 10 2>/dev/null)
  case "$o" in *W2=active*) log "wdtd updated";; *) log "wdtd update failed: sysrq reboot"
    timeout 10 python3 tb.py sh "echo b > /proc/sysrq-trigger" 3 > /dev/null 2>&1
    wait_android 300 && result skip; result stuck;; esac
fi
sleep 20
timeout 50 python3 tb.py run testprep.sh 40 > /dev/null 2>&1
timeout 15 python3 tb.py sh "systemctl stop gdm; echo TBMARK-bisect-$N > /dev/kmsg; systemd-run --unit tbx-ms python3 /root/memstress.py 150 300 churn" 8 > /dev/null 2>&1
sleep 25
timeout 15 python3 tb.py sh "echo TBMARK-bisect-$N-bw > /dev/kmsg; systemd-run --unit tbx-bw python3 /root/membw.py 32 200" 8 > /dev/null 2>&1
log "membw started"
t0=$(date +%s); fails=0; res=good
while [ $(( $(date +%s) - t0 )) -lt 150 ]; do
  age=$(timeout 14 python3 tb.py run hbage.sh 8 2>/dev/null | grep -o 'HB [0-9-]*' | tail -1 | cut -d' ' -f2)
  if [ -z "$age" ] || [ "$age" -gt 15 ]; then fails=$((fails+1)); log "stall ${age:-noanswer}"; else fails=0; fi
  [ $fails -ge 2 ] && { res=bad; break; }
  sleep 5
done
log "after $(( $(date +%s) - t0 )) s: $res"
if [ $res = good ]; then
  timeout 10 python3 tb.py sh "sync; echo b > /proc/sysrq-trigger" 3 > /dev/null 2>&1
  wait_android 400 && result good; result stuck
fi
wait_android 600 && result bad
# the hang was seen but the watchdog did not bring the board back: the verdict is
# still bad, so wait (up to a day) for a person to hold the power key
log "bad, but the board is not back after 10 min: waiting for a power-key reset"
wait_android 86400 && result bad; result stuck
