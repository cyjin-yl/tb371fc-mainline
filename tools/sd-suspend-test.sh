#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# sd-suspend-test.sh: does the SD card with the root file system survive s2idle?
# Six sleeps of 12 s and one of 60 s, each ended by an RTC alarm; after each one
# an uncached read and a durable write. Everything runs from RAM, so a lost card
# still gives a log; then the tablet resets itself.
# usage: BUSYBOX=/path/static-busybox [BIND=address] bash sd-suspend-test.sh     (root; stop heavy jobs first)
# BIND: address for the log server, best one of a private network. The log is served without a password.
# On another LAN machine BEFOREHAND:
#   while :; do curl -sm3 -o l.new http://BIND-ADDRESS:8099/log && mv l.new sd.log; sleep 2; done
R=/run/sdt
if [ -z "$SDT" ]; then
  sync
  [ "$(id -u)" = 0 ] && [ -x "$BUSYBOX" ] || { echo "root and BUSYBOX needed"; exit 1; }
  D=$(basename "$(readlink -f "$(findmnt -nvo SOURCE /)")"); K=$(basename "$(dirname "$(readlink -f /sys/class/block/$D)")")
  case $K in mmcblk*) ;; *) echo "root is not on the card: $K"; exit 1;; esac
  mkdir -p $R && mount -t tmpfs -o size=64m,mode=700,noswap tmpfs $R && mkdir $R/bin $R/www || exit 1
  cp "$BUSYBOX" $R/bin/busybox && cp "$0" $R/s2.sh && $R/bin/busybox --install -s $R/bin || exit 1
  for a in sh dd dmesg httpd watchdog timeout chvt awk; do [ -e $R/bin/$a ] || { echo "busybox lacks $a"; exit 1; }; done
  $R/bin/dd if=/dev/$K of=/dev/null bs=1M count=1 iflag=direct 2>/dev/null || { echo "no direct read"; exit 1; }
  if [ ! -d /sys/module/rtc_pm8xxx ]; then	# registering rtc0 sets the wall clock from the raw PMIC counter
    t=$(date +%s); modprobe rtc-pm8xxx || exit 1; date -s @$((t+1)) >/dev/null
  fi
  systemctl stop tb-wdtd
  cd $R; export SDT=1 K PATH=$R/bin DISKLOG=/root/sd-s2idle-$(date +%s).log
  setsid $R/bin/busybox sh $R/s2.sh </dev/null >/dev/null 2>&1 &
  echo "running; log: $R/www/log and $DISKLOG"; exit 0
fi
L=$R/www/log; : >$L
log() { echo "$(cut -d' ' -f1 /proc/uptime) $*" >>$L; echo "SDTEST $*" >/dev/kmsg; }
watchdog -F -T 30 -t 5 /dev/watchdog0 & W=$!		# TERM disarms it
( sleep 900; echo b >/proc/sysrq-trigger ) & DL=$!
httpd -f -p "${BIND:-127.0.0.1}:8099" -h $R/www & H=$!
sleep 1; kill -0 $W 2>/dev/null || log "WARNING: watchdog not taken over"
SEQ=$(cat /sys/block/$K/diskseq)
bounded() { # SECONDS CMD...: rc 1 on error or when stuck in the kernel
  s=$1; shift; rm -f $R/ok; ( "$@" 2>>$L && : >$R/ok ) & p=$!
  while [ $s -gt 0 ] && kill -0 $p 2>/dev/null; do sleep 1; s=$((s-1)); done
  kill $p 2>/dev/null; [ -e $R/ok ]; }
klog() { dmesg | sed -n "/SDTEST BEGIN $n\$/,\$p" | grep -v SDTEST |
  grep -E 'mmc|8804000|PM:|BTRFS|nvt|ath11k|mhi|pcie|vreg_l[69]c|rror|imeout|imed out|WARNING|BUG:' | tail -n 150 | sed 's/^/  | /' >>$L; }
end() { # restore normal operation
  log "RESULT $*"; bounded 20 dd if=$L of=$DISKLOG conv=fsync
  kill $DL; kill $W; sleep 2; kill $H
  PATH=/usr/bin:/usr/sbin systemctl start tb-wdtd; exit 0; }
dead() { # the root is gone: 60 s on the network and on the screen, then reset
  log "RESULT CARD LOST: $*"
  ( timeout 5 chvt 3; tail -n 40 $L >/dev/tty3 ) &
  sleep 60; echo b >/proc/sysrq-trigger; sleep 30; }
card() { # same disk object, uncached read, durable write
  [ "$(cat /sys/block/$K/diskseq 2>/dev/null)" = "$SEQ" ] || { why="disk removed or re-enumerated"; return 1; }
  bounded 40 dd if=/dev/$K of=/dev/null bs=1M count=64 skip=$((n*64)) iflag=direct || { why="read"; return 1; }
  [ "$(cat /sys/block/$K/diskseq 2>/dev/null)" = "$SEQ" ] || { why="disk removed after read"; return 1; }
  bounded 40 dd if=$L of=$DISKLOG conv=fsync || { why="write"; return 1; }; }
RTC=; for r in /sys/class/rtc/rtc*; do case $(cat $r/name) in *pm8xxx*) RTC=$r;; esac; done
irqs() { awk '/pm8xxx_rtc_alarm/{for(i=2;i<=9;i++)s+=$i}END{print s+0}' /proc/interrupts; }
n=0; log "BEGIN 0"; log "kernel $(uname -r) rtc=$RTC wakeup=$(cat $RTC/device/power/wakeup)"
card || end "ABORT before suspend: $why"
# alarm must fire while awake, or nothing would end the sleep (the watchdog is off then)
[ -w "$RTC/wakealarm" ] || end "ABORT no wakealarm"
a=$(irqs); echo 0 >$RTC/wakealarm; echo +3 >$RTC/wakealarm; sleep 6
[ "$(irqs)" -gt "$a" ] || end "ABORT RTC alarm does not fire"
bad=0
for S in 12 12 12 12 12 12 60; do
  n=$((n+1)); log "BEGIN $n"; bounded 40 sync || dead "sync before cycle $n"
  c=$(timeout 10 cat /sys/power/wakeup_count)
  echo 0 >$RTC/wakealarm; t0=$(cat $RTC/since_epoch); echo +$S >$RTC/wakealarm
  # with wakeup_count an alarm that fires too early aborts the suspend
  if echo $c >/sys/power/wakeup_count; then echo freeze >/sys/power/state; rc=$?; else rc=count; fi 2>>$L
  t=$(( $(cat $RTC/since_epoch) - t0 )); echo 0 >$RTC/wakealarm
  log "cycle $n: want $S s, rc=$rc, RTC $t s, wake irq $(cat /sys/power/pm_wakeup_irq 2>/dev/null), failed: $(cat /sys/power/suspend_stats/last_failed_dev) $(cat /sys/power/suspend_stats/last_failed_step)"
  if card; then log "cycle $n: card OK"; else klog; dead "cycle $n: $why"; fi
  klog; bounded 40 dd if=$L of=$DISKLOG conv=fsync || dead "log write, cycle $n"
  [ "$rc" = 0 ] && [ $t -ge $((S-3)) ] || bad=$((bad+1))
  [ $n = 1 ] && [ $bad = 1 ] && end "first cycle did not sleep; card OK"
  sleep 15	# Wi-Fi back, log can be fetched
done
end "card OK after $n cycles, $bad without a full sleep"
