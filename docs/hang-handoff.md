# Silent hang: handoff (2026-12-20, 13:56)

**Status (2026-12-23): SOLVED.** Stable 7.3.4–7.3.9 gave the ADSP memory that Linux was still using; v7.3.10 has the upstream fix, and with our series it passed the reproducer 6 of 6 times. Two later images with every DSP enabled also ran under memory load (158 s and 170 s) without a hang. The final clean image (`clean3`) has not had its own memory-load run. Read [the cause](hang-testing.md#the-cause) first; the last entries below have the current state. If a hang ever comes back, always check first that the DTB comes from the same 7.3.10 build. The older leads in this file are history.

Where the investigation of the TB371FC silent freeze on 7.3.9 stands. Each step's detail is in [debugging.md](debugging.md). How to run and judge the tests: [hang-testing.md](hang-testing.md).

## Symptom

- Under load the whole SoC freezes. The heartbeat stops, the USB serial goes away or stops answering, and nothing resets it.
- Sometimes RCU first reports a CPU with IRQs masked that does not answer the pseudo-NMI (`N-...0`). Hangwatch then resets the tablet after 45 s.
- The stuck CPU and its last traced access differ each time: an SMMU TLB sync, a DPU register poll, the broadcast timer and GIC, SDHCI, cpufreq/L3.

## Fast reproducer (seconds)

1. Boot ml12u (`img-ml12u`, base `dtb-ml12u-cpudebug.dtb`, `cmdline-ml12u.txt`) and run `testprep.sh`.
2. Start Firefox with `--marionette`, open 18 tabs (`ffo.py`), then start `fftabs.py cycle 300 25` and `memstress.py 150 240` together.
3. This freezes in 1–15 s, with or without display:
   - headless Firefox with gdm stopped also freezes;
   - software-rendered Firefox also freezes.

## Ruled out

- **DTB alignment with Android:**
  - SD interconnect votes (ml12z);
  - all safe differences together (ml13): no SMMU `dma-coherent`, MDSS `cpu-cfg` vote, PCIe votes, SD rails always on in HPM, refgen ramp delay and always-on, no MDSS reset;
  - the 0xffc00000 no-map reservation (ml12y).
- **IOMMU strictness:** `iommu.strict=0` (ml14).
- **msm GEM shrinker:** eviction off (ml15); shrinker fully off through the debug parameter `msm.shrinker_off` (ml16).
- **Memory alone:** single-threaded memstress with gdm stopped survives, even with swap exhausted (that only ends in a watchdog reset, which works).
- **Display, compositor and GPU:** headless Firefox still freezes.
- **CPU DVFS:** every policy pinned at a mid frequency still freezes.
- **Battery current:** the last-heartbeat current ranges from 0.75 A to 2.5 A.
- **Earlier work:** camera, audio, iris, GPU entirely, LLCC, DDR top level and DDR DVFS, cpuidle, OOM.

## Current lead

- The freeze needs many processes loading every core together with heavy memory activity.
- **Synthetic reproducer found (14:34):** `memstress.py 150 240 churn`, then `tlbstorm.py` plus `membw.py` together, with gdm stopped, freezes at once. See debugging.md, "all1". Split done: churn plus membw freezes at once (concurrent direct reclaim on all CPUs); churn plus tlbstorm does not. Next: swapoff, little vs big cores, and the 6.12 image r52.
- **6.12 control (14:57):** the 6.12 image r52 survives the same synthetic load that freezes 7.3.9 within a second. It is a 6.12 → 7.3 regression; next is bisecting (config/DT first, then kernel commits).
- **Pseudo-NMI ruled out (ml17, 15:08).** Next: diff bound drivers and modules between r52 and ml12u and blacklist the extras in batches; then a 6.12 → 7.3 kernel bisect.
- **Lead (15:27):** with `coresight_cpu_debug` unloaded at runtime, the synthetic reproducer runs (over 1.5 min, plus tlbstorm) where it froze within 1 s before. 6.12 never loads that driver. Reloading the module brings the freeze back within 2 s (15:31), so causality is confirmed. The nodes came from the ml12u test DTB, so every ml12u+ result tested this driver and not the original hang. Never ship cpu-debug nodes on this board. **ml19 (cpu-debug disabled) still froze instantly** (15:37, churn + membw + tlbstorm). The one surviving run was "probed, then removed", so the leftover probe state (OS lock cleared) is under suspicion. ml19 split B froze, and repeating the exact surviving sequence on ml12u froze too (15:55). **coresight_cpu_debug is not the cause**; the one survival is an unexplained outlier (uptime ruled out: a run started at uptime 392 s froze at 16:03). **Next: bisect 6.12 → 7.3 with split B** on a charged battery.

## Restore when done

- `/etc/gdm/custom.conf` from `custom.conf.tb-bak`;
- `~/.config/monitors.xml` from `monitors.xml.tb-bak-144`;
- `/root/hangwatch.orig`;
- `/etc/systemd/system.conf.d/tb-wdt.conf` (now `RuntimeWatchdogSec=0` for wdtd);
- `tb-wdtd.service` and `/usr/local/sbin/tb-wdtd.py` (liveness watchdog feeder);
- testprep effects;
- tablet debug files (`/root/*.py`, `/root/mods-*.txt`, `/root/drv-*.txt`);
- the `msm.shrinker_off` debug patch in the linux-7.3.9 tree (uncommitted);
- the serial root shell;
- on the workstation: the `linux-bisect` worktree, `out-bisect/`, `img-bs-*`, and `mlbuild.sh`/`mlpack.sh` (`.pre-bisect` copies; the `SRC`/`OUT` variables default to the old behaviour).

## Bisect status (2026-12-20 17:40)

- History v6.12..v7.3 fetched into the 7.3.9 tree; worktree `mainline/linux-bisect` (detached). Steps are built by `tools/bisect-step.sh` (vanilla, trimmed config, ml19 DTB, ml12u cmdline) into `out-bisect/`, and packed as `img-<name>`.
- Order:  test v7.3 (expect a freeze), build and test v6.12 (expect survival), then `git bisect start v7.3 v6.12`.
- A full-config step took over 30 min; the trimmed one takes about 25–35 min while the workstation is busy.
- **Overnight, unattended (running since 17:49):** freezes now reset themselves through `tb-wdtd` (verified 17:41–17:43: freeze → reset → Android, no button). `bisect-run.sh` loops build → live-boot → split B → `git bisect good/bad/skip`. Progress: `mainline/bisect-run.log`. Stops only on "stuck" (board not back in Android) or once it finds the first bad commit.
- Endpoint image bs-v7.3 was rebuilt at 17:49 with btrfs kept (the root filesystem).
- **18:07: vanilla v7.3 with the trimmed config does not freeze** (2 of 2 survived). The commit bisect is parked; `variants.sh` now tests what the trim removed, starting with DRM (`mainline/variant.log`).

18:50: the series kernel froze 3 of 3 (ml20 ×2 with msm blacklisted, ml19 ×1). The display stack is ruled out. The ml19 freeze at 18:44 was **not** reset by tb-wdtd: the screen kept scrolling, so the check kept passing. The board needs a manual power-button reset. Fix wdtd to also check the heartbeat age and a pty round trip before the next unattended run. bs-v7.3-full (vanilla, untrimmed) is still building.


19:30: bs-v7.3-full run 1 is invalid. An unexplained orderly poweroff ended it at 19:14:33 without a freeze, and the watchdog brought the board back to Android. testprep.sh now ignores the power key and stops upower (runtime only). `bs-v7.3-full2` (a rerun) is queued after the sound, media and wireless variants. bs-v7.3-snd is building.

20:01: vanilla v7.3 trimmed + SOUND: good 2/2 (19:35, 19:40). + MEDIA_SUPPORT: good 2/2 (19:48, 19:53). Sound and media are not the trigger on their own. Wireless (WLAN, cfg80211, mac80211, BT) is building, then the full-config rerun.

20:33: vanilla v7.3 trimmed + wireless (WLAN, cfg80211, mac80211, BT): good 2/2 (20:07, 20:12). **Vanilla v7.3 with the full series config (bs-v7.3-full2): good 2/2 (20:29, 20:34).** So the config is not the trigger; the code is. It is either the stable updates from 7.3 to 7.3.9 or the board series on top of 7.3.9. Queued next (`variants2.sh`, which adds a git-ref column):
- `ser-trim`: series HEAD 0b1727cee0f with the trimmed config. Bad means a series patch or the stable updates.
- `st-v7.3.9`: vanilla v7.3.9 trimmed. Bad means the stable updates; good puts it on the series patches, and the next step is bisecting the 23 series commits.

21:35: ser-trim (series HEAD, trimmed config): good, then "bad" at 21:12:40, and stuck again because wdtd v2 did not fire. **Lead: the "freeze" in these tests may be the USB gadget dying while the kernel keeps running** (console on screen kept scrolling at 18:44). wdtd v3 resets when the UDC leaves "configured" and dumps dmesg to `/var/log/wdtd-dump-*.txt` first (device-local, never commit). Next: confirm on the screen, read the dump, then bisect the series commits for the USB-loss trigger (charger, redriver, Type-C first).

00:20 (12-21): the 21:12 hang went unnoticed and the battery ran flat. A battery gate was tried in bisect-test.sh and removed again (the user found it unnecessary). wdtd v3 is deployed. st-v7.3.9 (vanilla 7.3.9, trimmed) is building. Guide for others: [hang-testing.md](hang-testing.md).

00:33 (12-21): **vanilla v7.3.9, trimmed: good, then bad (00:30).** The trigger is in the 7.3 → 7.3.9 **stable updates**, not in the board series. wdtd v3 reset the board within seconds this time. Fetched the stable history (`git fetch --shallow-exclude=v7.3 origin refs/tags/v7.3.9`): 7277 commits. `bisect-run.sh` started with `GOOD=v7.3 BAD=v7.3.9 CONFIRMED=1 GOOD_RUNS=4`. v7.3 has 12 good runs out of 12; v7.3.9 kernels hang in about half the runs. About 12 steps of 20–35 min each. Log: `mainline/bisect-run.log`.

01:10 (12-21): the console of st-v7.3.9 run 2 shows a **real CPU hang**: CPU 6 stopped about 0.2 s after membw and did not answer a pseudo-NMI for 10 s, while CPU 7 (kswapd, in zram) answered at once. An outside review (Gemini, relayed by the user) ranks `5cac0245ebe` mm/vmscan (TLB flush before unlocking the folio, after 7.3.5) first, then arm64 contpte and the page_alloc/shmem changes in 7.3–7.3.5. Detail and the full list are in debugging.md. The bisect's first midpoint (653f4e2491cc, 7.3.5) splits those two groups. After the bisect: v7.3.9 with `5cac0245ebe` reverted as a cross-check, and rerun any good node the end result looks doubtful on.

01:15 (12-21): bisect step 1, **653f4e2491cc (7.3.5): bad** at 01:06, 44 s after membw. This time the shell still answered, but the heartbeat was 127 s old. So the trigger is between v7.3 and 7.3.5. That **rules out the outside review's top pick, `5cac0245ebe`** (after 7.3.5). Its 7.3–7.3.5 group remains: arm64 contpte, page_alloc, shmem_writeout, slub. Step 2: aece5f74f1e4.

01:20 (12-21): handoff.
- Running: the stable bisect (`bisect-run.sh`, GOOD=v7.3 BAD=v7.3.9 CONFIRMED=1 GOOD_RUNS=4). Range v7.3..653f4e2491cc. Step 2 is aece5f74f1e4 (building). Progress is in `mainline/bisect-run.log`; each run is in `test-bs-<sha>-<n>.out`.
- Signature (both hangs read from the console): a big core (CPU 6 or 7) stops about 0.1–0.2 s after membw and ignores the pseudo-NMI. USB stays up. Candidates are in debugging.md: `b57cfd4da47`, the page_alloc trio, `1a0b5660087` and `f53ee5a6546` for 7.3.2–7.3.5; `f237a79af83` and `2465a3c31b3` for 7.3–7.3.2.
- After the bisect:
  1. If the end commit looks unrelated, rerun its good parent a few more times (a misjudged step is likely about 30 % of the time).
  2. A big-core control: v7.3.9 with CPUs 4–7 offline (or `maxcpus=4`), running the same reproducer.
  3. Revert the found commit on top of the series and confirm 4/4 good.
- If a run says `stuck`: look at the screen, hold the power key, and the next test prints the wdtd dump's reason (`DUMP` lines).

02:02 (12-21): bisect step 2, **aece5f74f1e4 (7.3.3): bad** at 01:52:32, 48 s after membw. This time the console stream also stopped at the membw mark (01:51:44), and **wdtd v3 did not reset the board**: after 10 min it was still in Fedora with the serial ports enumerated. A person is needed. Battery was 24 % at the start: with the gate gone, check the charge before long runs. Next bisect step: v7.3..aece5f74f1e4.

02:04 (12-21): the board was reset by hand. aece5f74f1e4 was marked bad (the hang was seen at 48 s) and the bisect restarted: 908 commits are left, about 10 steps. Step 3 is 4fd207f60873. `bisect-test.sh` now waits up to a day for a power-key reset after a hang, and still reports `bad`, so the bisect no longer exits on these.

## How to debug a hang yourself

Read these in order after any `bad` or `stuck` run. Paths are on the build host. Never commit console.log or a dump: they contain the device serial and MAC addresses. Quote only the lines you need, and filter out the kernel command line.

1. **The test log** (`mainline/test-<name>-<n>.out`). Note when membw started and how the hang was seen.
   - `stall noanswer`: the serial shell did not answer.
   - `stall <seconds>`: the shell answered, but the heartbeat was that old.
   - `DUMP` lines at the top of the next run: wdtd's reason (heartbeat, USB gadget, or a failed self-check) from before the last reset.
2. **The console** (`tablet-sd-rescue/console.log`; each line is stamped with the host time). Find `TBMARK-bisect-<name>-bw` and read on:
   - `rcu: INFO: rcu_preempt detected stalls on CPUs/tasks: N-...` gives the stuck CPU. `t=` is in jiffies (HZ=250, so 5000 jiffies ≈ 20 s). Subtract to get when it stopped.
   - `Sending NMI from CPU x to CPUs N` followed by `still haven't responded to the NMI`: the CPU is stuck below software (interrupts masked at PSTATE, or in a TLBI/DSB or bus transaction). A CPU that answers prints `NMI backtrace for cpu N` and its stack: that stack is what to read.
   - **Console stops right at the membw mark** with nothing after it: either the whole system stopped, or only the USB link died. Ask whoever is near the tablet whether the screen (`console=tty0`) still scrolls.
3. **Board state.** Is `/dev/ttyACM0` still there? What does `adbc get-state` (port 5038) say? `device` means it is back in Android. Serial ports present with no shell answer means it hangs in Fedora. Neither means it is off, flat, or booting.
4. **The watchdog did not reset the board** (step 2, 01:52; also 18:44 and 21:12). wdtd stops feeding when a check fails, and the qcom watchdog should then bite after 15 s, so the board should come back. When it doesn't:
   - Either wdtd kept feeding because its checks passed (look for `DUMP` lines on the next boot: none means it never saw a failure);
   - or the bite itself did not complete. The bite goes through the secure firmware, which may not finish if the bus is wedged.

   It is still open which of the two happens here. Next time, before holding the power key, write down what the screen shows.
5. **Narrow it down.** Change one thing at a time, and repeat survivals: a bad kernel hangs in only about half the runs. Use `variants.sh` for config, cmdline or tree variants, and `bisect-run.sh` for commit ranges. Notes on reading the results are in [hang-testing.md](hang-testing.md).
6. **Write it down as you go**: the result, the evidence lines and the next step, here and in debugging.md, then commit and push before the next run.

03:15 (12-21): bisect step 3, **4fd207f60873: good 4/4** (02:53–03:08). The trigger is in 4fd207f60873..aece5f74f1e4: 454 commits left, about 9 steps. Step 4 is a6a8d864fc71.

03:52 (12-21): bisect step 4, **a6a8d864fc71: good, then bad** (run 2 at 03:42:28, 48 s after membw). The console stopped right at the membw mark (03:41:40). The watchdog did not reset the board: it is hung in Fedora with the serial ports still enumerated, waiting for a power-key reset. The verdict is bad, so the range is now 4fd207f60873..a6a8d864fc71 (about 227 commits). When the watchdog fails, the console always stops at the membw mark with nothing after it. That suggests the whole SoC or the bus stops, which is also why the watchdog bite cannot complete.

13:05 (12-21): the board was powered back on (the battery had run flat while it hung). `bisect-test.sh` picked it up and recorded the bad result, and the bisect went on by itself. Waiting for a person after a hang works.

14:13 (12-21): step 5 (abd42823f88c) is still building after an hour. Only one cc1 is running, with 20–25 % I/O wait, and the host has 21 GB in swap from other users' work. With /tank/hot 92 % full, ZFS reads are slow. Nothing of ours to stop. The build gets there, but expect steps to take longer while the host is busy.

11:10 (12-22): bisect step 5, **abd42823f88c: good 4/4** (21:22–21:37 on 12-21; its build took 8 h on the busy host). 113 commits are left. Step 6, **dd14cc2bb808: bad** on run 1 (11:06:51, 43 s after membw). The console stopped at the membw mark and the board is hung in Fedora again, waiting for a power-key reset. The script records bad as soon as it is back. About 6 steps remain.

12:41 (12-22): the board came back after charging, and step 6 (dd14cc2bb808) was recorded bad at 11:11. Step 7 (ed81b5ad5903) is building slowly on the busy host: 387 build-log lines after 90 min. 56 commits are left, about 6 steps.

14:13 (12-22): the build host rebooted at about 13:02, during step 7's final link, and took the bisect with it. The git bisect state survives in the worktree, so `bisect-run.sh` was restarted with the same arguments; it rebuilds the same commit (ed81b5ad5903), mostly from the existing objects. After a host reboot, restart it like this: `GOOD=v7.3 BAD=v7.3.9 CONFIRMED=1 setsid nohup ./bisect-run.sh >> bisect-run.out 2>&1 < /dev/null &` in `mainline/`. The adb server on port 5038 restarts on its own.

15:31 (12-22): the host rebooted again (about 15:18) and the bisect was restarted the same way, still at step 7 (ed81b5ad5903). Note: `pgrep -f bisect-run.sh` run through a remote shell matches its own command line and wrongly reports RUNNING. Use `ps -eo args | grep '[b]isect-run'` instead.

16:25 (12-22): step 7 (ed81b5ad5903) run 1 **good** (15:46). Run 2 then waited 37 min for the test lock. The cause: when the host rebooted, `adbc get-state` started a fresh adb server from inside `bisect-test.sh`, and that daemon inherited fd 8, the `flock` on `/run/tb-bisect-test.lock`. So the lock never freed. `sudo fuser -v /run/tb-bisect-test.lock` showed the `adb … fork-server` holding it. Fix: `bisect-test.sh` now closes fd 8 (`8>&-`) on every call whose child can outlive the test (adbc, live-boot). The running test was paused with SIGSTOP, my port-5038 adb server was restarted without the fd, and the test was resumed with SIGCONT; run 2 started at 16:24. **Lesson: a lock fd must not leak into daemons.** If a test sits at "waiting for lock", check `fuser` first.

17:27 (12-22): step 7 run 2 **good** (16:29), but the bisect then sat idle for an hour. My SIGSTOP at 16:24 caused it. `sudo` notices when its child stops and stops itself (state T). The SIGCONT went only to the child, so `sudo` stayed stopped and never reaped the finished test. A `SIGCONT` to the `sudo` pid released it, and run 3 started at 17:27. **Lesson: to pause a test under sudo, stop and continue the `sudo` pid too, or don't pause at all.** Check with `ps -o pid,stat,args --ppid <bisect-run pid>`; look for T or Z.

18:35 (12-22): step 7 (ed81b5ad5903) **good 4/4** (runs 3–4 at 17:31 and 17:37). 28 commits were left, but then every build failed with `Error: fe52f762…: image not known`: the build user's podman storage had been reset at 17:16 (not by this work), and the pinned build image was gone. `bisect-run.sh` treated each failure as the commit's fault and ran `git bisect skip` nine times, until git said it could not bisect further. Fixes:
- `bisect-run.sh` now stops (exit 3) when a build fails for an environment reason (`image not known`, `No space left`, a podman `Error: `, a lock), instead of skipping.
- The image was rebuilt from `tools/kbuild-image/Containerfile` as `localhost/tb-kbuild:trixie` (`podman build -t localhost/tb-kbuild:trixie tools/kbuild-image`). `mlbuild.sh` now uses that tag (`ID=localhost/tb-kbuild:trixie`); the old file is kept as `mlbuild.sh.pre-image`.
- The bisect was replayed without the skips: `git bisect log > bisect-log-with-skips.txt`, keep only the `git bisect start/good/bad` lines in `bisect-replay.txt`, then `git bisect reset; git bisect replay bisect-replay.txt` and restart `bisect-run.sh`. Replay checks out every step, so on the slow disk it takes minutes. A killed replay leaves `linux-7.3.9/.git/worktrees/linux-bisect/index.lock`: delete it only when no git process is running.

Range now: ed81b5ad5903 (good)..dd14cc2bb808 (bad), 28 commits, about 5 steps.

19:10 (12-22): the replay finished (28 commits left, about 5 steps) and `bisect-run.sh` restarted at 18:42. Step 8, cce884b10b81, is building normally with the new image.

20:15 (12-22): **likely cause found by reading the diffs, and the series moved to v7.3.10.**

- **Cause.** Of the 57 commits in ed81b5ad5903..dd14cc2bb808 (the "28 left" above is git's count after the next step), only `827cf4797be` (fastrpc, in v7.3.4) touches this board's memory. It gives the ADSP remote heap to the ADSP while the DT still lets Linux use it. v7.3.10 has the DT fix `9ca0d4618c2f`. The mechanism, the evidence and the lessons are in [hang-testing.md](hang-testing.md#the-cause).
- **The bisect was stopped by hand** during step 8 (cce884b10b81), not by a failure. To resume it: `GOOD=v7.3 BAD=v7.3.9 CONFIRMED=1 ./bisect-run.sh`.
- **Direct test on the known-bad v7.3.9 kernel** (`exp-heap.sh`, log `exp-heap.log`), 4 runs each, alternating. A bad kernel hangs in about 2 of 3 runs, so one survival proves nothing.
  - `st739-nomap`: same kernel, heap `no-map` in the DTB. Run 1 good.
  - `st739-nofrpc`: same kernel and DTB, fastrpc blacklisted. Run 1 good.
- **The bump.** All patches apply to v7.3.10 without conflicts. The tree is still the directory `mainline/linux-7.3.9`, now on branch `tb371fc-7.3.10`, so the paths match and ccache hits; the old series is branch `tb371fc-7.3.9`. The uncommitted debug changes were saved to `mainline/debug-changes-on-7.3.9.patch` and are not in the new branch, nor is the "DEBUG ONLY" interconnect commit. `build-7310.sh` builds it into `out/` (progress in `build-7310.out`).
- **The patches in this repo were behind the tree.** `patches/tb371fc/0001` had an old `dpu_6_0_sm8250.h` that uses fields 7.3 no longer has, so a build from this repo would have failed. That is corrected, and 0015–0017 were added. `patches/tb371fc` plus `patches/mainline-7.3` on v7.3.10 now give exactly the tree being built. **Check this after every patch export:** apply the patches to a clean checkout with `git apply --index`, then compare `git write-tree` with `git rev-parse <branch>^{tree}`.
- **Console logger.** `conlog.py` does not come back after a host reboot, and nothing was recorded from 11:06 to 20:09. Start it again as root after every host reboot: `setsid nohup python3 conlog.py …/console.log &` in `tablet-sd-rescue/`.

Next: finish the 4+4 runs; pack 7.3.10 with **its own DTB**, run the reproducer at least 4 times, then use the desktop normally; then do "Restore when done".

20:18 (12-22): `st739-nomap` run 2 **good** (2/2 so far; `st739-nofrpc` 1/1). The 7.3.10 build is compiling. Everything after it runs by itself, in `mainline/` on the workstation:

| Script | What it does | Where to look |
|---|---|---|
| `build-7310.sh` | builds v7.3.10 + series into `out/` | `build-7310.out` ends in `BUILD-OK` or `BUILD-FAIL`; errors are in `build-7310.log` |
| `exp-heap.sh` | the 4+4 runs on the known-bad 7.3.9 kernel | `exp-heap.log` |
| `chain-7310.sh` | waits for the build, checks that the new DTB has the heap `no-map`, packs `s7310` (test cmdline) and `s7310p` (normal cmdline), waits for `exp-heap.sh`, then runs the reproducer 4 and 2 times | `chain-7310.log`, `test-s7310*-N.out` |

To take over:
- **The host rebooted** (`uptime -s`): none of the three comes back. Start `conlog.py` again, then `./mlbuild.sh Image modules dtbs` (it continues from the existing objects), append a `BUILD-OK` line to `build-7310.out` once it succeeds, and start `chain-7310.sh` with `setsid nohup`. Do not run `build-7310.sh` again: it would overwrite the saved 7.3.9 config. Rerun missing `exp-heap` runs one at a time with `sudo bash ../tablet-sd-rescue/bisect-test.sh st739-nomap`.
- **`stuck` in a log:** the scripts stop there. Hold the power key until the tablet restarts into Android, then start the remaining runs.
- **How to read the result:** 4 of 4 good on a kernel that hangs in 2 of 3 runs happens by luck about once in 80 tries. Both variants good means the ADSP heap is the cause. `nomap` bad and `nofrpc` good means fastrpc does more harm than this one region. Both bad means the cause is elsewhere: resume the bisect. If `s7310` hangs although both variants are good, there is a second cause in the board series.

20:38 (12-22): `st739-nomap` **good 3/3**, `st739-nofrpc` **good 3/3**. The 7.3.10 build is still compiling.

- `desk-7310.sh` now follows the chain. When all six `s7310*` runs are good, it updates `repo/`, packs `s7310m` (7.3.10, all devices, the fixed boot menu from `mainline/bm2`), boots the desktop and saves a read-only hardware and performance probe to `probe-7310.out`. Log: `desk-7310.log`. After a host reboot, start it again the same way as `chain-7310.sh`.
- `s7310m` stays in `recovery_a`, so the new menu can be tried by rebooting into recovery without a `bootmenu.once` file on the card.

20:45 (12-22): **the cause is confirmed on the known-bad v7.3.9 kernel.** `st739-nomap` **good 4/4** and `st739-nofrpc` **good 4/4**. The same kernel and ramdisk without either change hangs in about 2 of 3 runs, so eight survivals in a row happen by luck about once in 6,500 tries. Both changes only keep Linux and the ADSP from sharing the remote heap.

The 7.3.10 build moved to the NVMe root disk. On `/tank/hot` it made about 10 objects a minute with idle CPUs, because the disk is slow and nearly full.
- `~/tb371fc-fast/` on the workstation holds `linux/` (exported with `git archive` from branch `tb371fc-7.3.10`), `out/` and a new `ccache/`. `mainline/out` is now a link to that `out/`; the old directory is `out-hot-7310`.
- `mlbuild.sh` mounts the exported source over `/ml/linux-7.3.9` (old script: `mlbuild.sh.pre-fast`). **A commit in `linux-7.3.9` reaches the build only after a new export**, and `SRC=` for other trees still works.
- Start or resume the build with `fast-build.sh`; it writes `BUILD-OK` where `chain-7310.sh` waits for it.
- The compiler and binutils (173 MB) are copied to `~/tb371fc-fast/` too. **Corrected 2026-12-23:** the 7.3.10 build did not use these copies, because the edit that should mount them never reached `mlbuild.sh`. The build got faster (about 140 log lines a minute instead of 10) with the source, output and ccache moved; the toolchain was probably in the page cache by then. The mount is in the script since 02:29 (old script: `mlbuild.sh.pre-tc`).
- When a build crawls while CPUs are idle, check `head -2 /proc/pressure/io` first, then move everything a compile reads: source, output, ccache **and toolchain**.
- **21:59** v7.3.10 with our series built without errors (69 minutes on the NVMe). Its DTB has the ADSP remote heap as `no-map`. `s7310` packed at 22:09; `s7310p` still packing at 22:18. Six reproducer runs follow by themselves (`chain-7310.log`), then the desktop boot (`desk-7310.log`).
- Packing takes about 10 minutes per image because `modules_install` and the ramdisk still use `/tank/hot`. Next image: move that scratch directory to the NVMe too, and start testing the first image while the second one packs.
- **22:25** first v7.3.10 run (`s7310`): **good**. Up 68 s after the live boot started, 150 s under memory load without a hang. Run 2 also got through its load (22:30:07). Four more runs follow.
- **22:51** **v7.3.10: good 6/6** (`s7310` 4/4, `s7310p` with the normal command line 2/2). Back in Android at 22:51 by itself.
- **23:09** the desktop boot did not start: `desk-7310.sh` ran `live-boot.sh` without root, so it had no lock file and no adb, waited 300 s and gave up. The tablet stayed in Android; the kernel was not involved. `tablet_lock` now stops at once without access to the lock file, and `desk2-7310.sh` runs it with sudo (started 01:46, 12-23; log `desk-7310.log`).
- **01:53 (12-23)** **the desktop runs on v7.3.10** (`s7310m`: new init, menu that stays lit). At 01:57, 305 s up: GDM active, DSI panel enabled, ADSP running, sound, 16 video nodes, 4 media devices, Wi-Fi and Bluetooth present, no deferred devices, hottest sensor 42 °C. `firewalld.service` failed. GPU: up to 670 MHz available, `simple_ondemand`. CPU: `boost=0`, prime core capped at 2.84 GHz. These are the starting values for the performance work.
- `desk2-7310.sh` did not notice the desktop, for two reasons on the workstation, not the tablet: `/dev/ttyACM0` needs root, and Python started from `/tank/hot` can wait over 10 s for the disk. **Before calling the tablet hung because `tb.py` is silent**, copy `tb.py` to the NVMe and run it from there: `cd ~/tb371fc-fast; sudo -n python3 tb.py sh 'uptime' 15`.
- **02:22 (12-23)** **the boot menu works on the tablet** (`s7310m`): the user saw it lit and could move the selection with the volume keys. Touch in the menu is still off. To open the menu from Fedora: `systemctl reboot --reboot-argument=recovery`, with no `bootmenu.once` on the card.
- **02:23** the user chose Android in the menu: Android was up again about 20 s after the choice.
- **Battery:** 30 % at 22:50, 22 % at 01:44 (idle in Android, "AC powered"), 19 % at 01:57 in Fedora ("Charging"), 16 % at 02:23. It falls while connected to the workstation, in Android too, so that USB port does not supply enough. Charge from a wall charger between long tests.
- **02:30 (12-23)** image `all1`: patch 0018 enables CDSP, SLPI, Type-C, USB 3 and the host role in one step, as the user asked. Only the DTB and the init changed, so `~/tb371fc-fast/dtpack.sh NAME BASE CMDLINE` reuses the kernel and ramdisk of `img-BASE` and packs on the NVMe.
- **02:33 (12-23)** `all1` boots to the desktop, 80 s after the flash started. **CDSP, SLPI and ADSP all run**, all fastrpc nodes exist, nothing is deferred. The Type-C port, QMP PHY, PS5169 and FSA4480 are bound; USB can do `super-speed-plus` but is linked at high speed. **Memory load for 158 s with all of it on: no hang** (02:35–02:37).
- Why USB 3 did not link: the port controller sees the workstation cable as a *debug accessory* (Rp on both CC lines; registers 0x1509 = 0x2c, 0x150b = 0xa8, 0x1506 = 0x40). `qcom_pmic_typec_port.c` only looks at `CC_ATTACHED`, so TCPM believes nothing is plugged in. This may also be the unsolved "PD attach timing" on 6.12, where the orientation had to be fixed by hand. Fix being tested: `0019`.
- To read the port: `grep -E '^15' /sys/kernel/debug/regmap/0-02/registers` and `/sys/kernel/debug/usb/tcpm-*/log`.
- **02:39 (12-23)** `0019` tested by replacing the module on the running system: TCPM now attaches (partner present, sink/device, `SNK_READY`). **USB still links at high speed, in both orientations** (the second one with a temporary build that reports CC2). Two causes are open: the cable may have no SuperSpeed wires, or the PHY needs the board tables that R226 used on 6.12 (`experimental/r226/reference/stock-table-changes.txt` in TB371FC-6.12), which are not in this series. Try a known USB 3 cable first.
- To replace a module without a reboot: build it with `mlbuild.sh path/to/x.ko`, sign it with `out/scripts/sign-file sha512 out/certs/signing_key.pem out/certs/signing_key.x509 x.ko` (unsigned modules are refused), `tb.py push` it to `/run`, load its dependencies with `modprobe -a`, then `insmod`. This takes about two minutes instead of a full image.
- **02:49 (12-23)** image `all2` is packed but **not booted**: `all1` plus DisplayPort (0020), the Type-C fix (0019) and the new init order. It is at `~/tb371fc-fast/img-all2/`; start it with `sudo -n bash ~/tb371fc-fast/live-all.sh all2`. If the internal panel stays dark, msm is still waiting for the Type-C bridge chain: read `/sys/kernel/debug/devices_deferred` over serial, and go back to `all1`. Charge the tablet from a wall charger first (12 % at 02:46).
- **03:00 (12-23)** **`all2` boots, the user confirms that the panel is lit.** All three DSPs run, `DP-1` is present (disconnected), Type-C attaches at boot, nothing is deferred. **Memory load for 170 s: no hang** (one run). USB host and DisplayPort output are untested, because the user has no adapter or display.
- `firewalld` fails because the kernel has no nftables (`CONFIG_NF_TABLES`). Added to `configs/tb371fc_defconfig`; it needs the next kernel build and is not tested.
- **Battery:** 9 % at 03:03, under load it falls about 1 % a minute on the workstation port.
- **03:09 (12-23)** Clean kernel (nftables, no hang-debug options) is building on the workstation: `~/tb371fc-fast/clean-build.sh`, output `out-clean/`. Work from the NVMe clone `~/tb371fc-fast/repo`: pulls on `/tank/hot` take longer than 45 s and builds then use old files.
- UniXNU, QEMU only: the hardware loader now mounts our own APFS RAM disk and runs our own init as PID 1 (UniXNU-tb371fc PR #170, draft). Next is Apple's dyld and launchd. Nothing of this ran on the tablet.
- **03:15 (12-23)** `tailscaled` fails on this kernel for the same reason as `firewalld`: no nftables ("could not get iptables version"). Until the clean kernel runs, start it with a drop-in under `/run/systemd/system/tailscaled.service.d/` that sets `ExecStart` with `--tun=userspace-networking`; it is gone after a reboot, the login stays. In this mode other nodes can reach the tablet, but programs on the tablet do not reach the tailnet directly. With the clean kernel, test the normal mode without the drop-in.
- **03:17 (12-23)** GNOME shows no charging on a wall charger although the battery takes 2 A. Cause: `mm8013` reports `current_now` with the wrong sign, and UPower turns every negative current into "discharging" (`up-device-supply-battery.c`). Fixed in 0021, in the clean build, **not booted yet**. Readings of `current_now` in older notes and logs have the old sign: positive meant discharging.
- The relay on the tablet dropped from 03:15 to 03:18: the network had no upstream (DNS and tailscale failed too), Wi-Fi stayed associated, no suspend and no restart. The relay now has a user service, `~/.config/systemd/user/mcp-relay.service` (enabled, lingering on), with the package in `~/.local`. It starts when the manually started client exits. **Start at boot is not tested yet.** The shell of the relay is the normal user; root needs the USB serial shell.
- `qcom_pm8150b_charger` stops charging during system suspend (by design, nothing supervises the battery then). Auto-suspend is off in GNOME.
- **03:25 (12-23)** **Update without a PC.** `tools/flash-from-fedora.sh IMAGE SHA256`, run with sudo in Fedora on the tablet, saves `recovery_a`, writes it, reads it back, restores the old image if it differs, and boots the new image once. **Not run yet.** The modules come from the image's ramdisk, so one file is enough. The image goes over tailscale: the workstation connects to the tablet's tailnet address, and `tailscaled` in userspace mode forwards that to a listener on localhost (about 240 KiB/s through a relay; check the sha256). If the new image does not start, boot Android and write the saved file back from there.
- `CONFIG_UHID` and `CONFIG_INPUT_UINPUT` were only in the debug config, not in `configs/tb371fc_defconfig`; added. Compare `.config` files before you replace a kernel.
- **03:31 (12-23)** QEMU: draft PR qemu-tb371fc #254 makes 7.3.10 with the real board DT boot to userspace on the `tb371fc` machine (options off by default; the test kernel had no GPUCC/DISPCC and used `cpuidle.off=1`). Next there: GPUCC/DISPCC, the cpuidle slowdown, EL1 entry. UniXNU-tb371fc #170 is merged.
- **04:02 (12-23)** **`clean1` works** (flashed from Fedora with `tools/flash-from-fedora.sh`, no PC). firewalld and tailscaled run, UPower follows the current. **But it does not finish booting without a PC on the USB port.** `console=ttyGS1` makes the gadget console a system console; plymouthd writes to every console, and a write to a `ttyGS` port that no host has opened blocks (core dump: `ply_terminal_write` in `write()`). systemd waited from 53 s until the PC enumerated the gadget at 780 s. It is not a hang and not new: every earlier test had a PC connected. A tablet that "hangs" at boot on a wall charger: connect the PC first and look.
- Fix: `configs/cmdline.txt` has no `console=ttyGS1` any more. For hang tests use `configs/cmdline-debug.txt`, which has it together with `plymouth.ignore-serial-consoles`. Not booted yet.
- tailscaled also wants policy routing and `nft_compat` (iptables-nft with xt targets). Added to the defconfig.
- The card's `bootmenu.once` was still there after the first try: a reset by the power key loses writes that were not synced.
- **04:04 (12-23)** 0021 verified on the tablet: on a wall charger UPower says "charging", `on-battery: no`, `current_now` +1.93 A; on the PC port it says "discharging", which is true (the port gives less than the tablet uses). The relay service starts at boot. With firewalld running, a listener for image transfers needs its port opened (`firewall-cmd --add-port=47123/tcp`, runtime only) and must bind the tailnet address, because tailscaled now runs in its normal mode.
- **04:10 (12-23)** The reset at about 04:04 on `clean1` was **not a hang**. The test watchdog feeder (`tools/wdtd.py`) treated "USB gadget no longer configured for 20 s" as a freeze. The PC was unplugged at 04:03:30, the feeder stopped at 04:03:56 (`reason: usb gadget default`), the pretimeout fired at 04:04:11 and the board reset; the journal stays normal until 04:04:21. The refresh rate was 144 Hz throughout. The rule is removed; the feeder still resets the board when fork/exec, memory, pty or heartbeat checks fail. Before calling a reset a hang, read `/var/log/wdtd-dump-*` (first line is the reason) and `journalctl -b -1 -u tb-wdtd`.
- **04:09 (12-23)** `all2` with only `console=ttyGS1` removed from its command line boots to GDM on a wall charger with no PC (`graphical.target` 24 s into userspace). This confirms the boot stall fix. It is in `recovery_a` until `clean2` is built.
- **04:13 (12-23)** **Wall charging was limited to 1.5 A.** PD had agreed on 5 V 3 A, but PM8150B read the charger as a DCP (`APSD result 0x08`), and charger detection caps a DCP at 1.5 A (`ICL_MAX 0x1e`). With Firefox busy only about 0.3-0.5 A reached the battery. Patch 0023 makes the charger driver follow the port controller's contract, up to 3 A at 5 V. Built into `clean3`, not tested yet. To check: `input_current_limit` of `pm8150b-charger` should read 3000000 (AICL may settle lower).
- **04:19 (12-23)** `clean3` (0022, 0023, no `console=ttyGS1`) flashed from Fedora over tailscale and booted to GDM on the wall charger with no PC. `input current limit 3000000 uA`; AICL holds 3 A; the battery takes 1.98 A (0.3-0.5 A before, under a Firefox load, so not the same load). The battery current is now capped by the 2 A of the `battery` node, not by the input. firewalld, tailscaled and the relay are up, no failed unit. Unplug/replug of the charger not tested yet.
- **04:20 (12-23)** Charger unplugged for 5 s and plugged in again on `clean3`: the limit went back to charger detection at once, PD agreed on 3 A in the first second, AICL reached 3 A two seconds after the plug, and the battery took 1.9 A again after six. No reset by the watchdog. 0023 is verified on a PD wall charger; not on a USB-A charger or a PC port.
- tailscaled still reports missing `connmark` targets on `clean3`. `XT_MARK`, `XT_CONNMARK` and `NF_CONNTRACK_MARK` are in the defconfig for the next build.
- **04:40 (12-23)** Camera colours: patch 0024 (front Bayer order) loaded on the running `clean3` by replacing the module, and stock colour matrices for both cameras in `/etc/libcamera/ipa/simple/` (TB371FC-6.12 PR #178). After a reboot into `clean3` the old driver is back; the next image has the fix. Patch 0025 (3 A battery limit) is also for the next image. See [debugging.md, Cameras in user space](debugging.md#cameras-in-user-space).
- `sshd` is enabled on the tablet at the user's request (password login; the firewall already allowed ssh).
- **04:47 (12-23)** `clean4` (0024, 0025, NPU clock controller, sha256 `168ff6e7…`) flashed from Fedora and booted to GDM, about 85 s after the reboot. Both cameras list, front camera without the green cast, sshd, firewalld and tailscaled up, no failed unit. tailscaled still logs one missing mark/connmark message: `XT_TARGET_CONNMARK` and `XT_MATCH_CONNMARK` are off, only the core `XT_CONNMARK` is on.
- **04:48** `npucc-sm8250` loaded by hand on `clean4`: no hang. State and next step: [npu.md](npu.md).
- Slow builds: every compiler call read the wrapper script from `/tank/hot` (FUSE, seconds per call when that disk is busy). `mlbuild.sh` now mounts a copy from the NVMe (old script: `mlbuild.sh.pre-wrap`).
- **04:58–05:00 (12-23)** NPU powered, firmware started and loopback answered for the first time (`npu/`, see [npu.md](npu.md)). About 05:00 the tablet stopped responding while a debug command dumped the NPU clock registers with the NPU off and reloaded the clock driver. This is a bus access problem of that command, not the old memory hang.
- **05:02 (12-23)** The watchdog reset the tablet after the hang above and it came up in Android. Back in Fedora at 05:05.
- **Network drop-outs, open:** at 04:49 and 05:07 the tablet was unreachable for 1.5 to 2 minutes while the system kept running and Wi-Fi stayed associated. `tb-netlog.service` (user unit, `~/tb-update/net.log`) now records when the gateway or the internet stops answering, to tell the tablet from the access point.
- **05:12–05:14 (12-23)** NPU: 8 of 8 start/loopback/stop cycles after the clock driver fix, property queries answered. See [npu.md](npu.md).
- Network log so far: the third drop-out (05:13:16, 12 s) had the gateway answering and the internet not, so that one was behind the access point, not in the tablet. The two long ones were before the log existed.
- To restore when done, in addition to the list above: `tb-netlog.service` (user unit), `~/tb-update/{npu*.sh,net*,npu.log,npu-mods.tar}`; on the workstation `npumod.sh`, `npu-oot/`, `npucc-orig.c`, `restore.diff`, `npu-mods.tar`.
- **05:25 (12-23) state and next step.** The tablet runs `clean4` in Fedora; the NPU was tested with modules only. Next image: `clean4` plus `DRM_ACCEL=y`, the two connmark options, the npucc PLL fix and the NPU device tree node (`patches/npu/0004`). Kernel, modules and DTBs of that configuration build. It is **not packed, flashed or booted yet**: it waits for the DRM accel driver, which is being written and reviewed.
  - Do not ship the node without the driver: an enabled node with no driver keeps `sync_state` of its interconnects and power domains from running, so the boot votes stay.
  - Before the first boot of that image: `/etc/modprobe.d/tb-npucc.conf` on the tablet still blocks autoload of npucc. Keep it for the first boot, load by hand, and remove it only after that works.
  - To debug the NPU after a boot: `npusetup.sh`, `npuload.sh`, then `/sys/kernel/debug/npu/{boot,ping,props,state}`; steps and expected values are in [npu.md](npu.md). These scripts apply the test overlay, which must not be used on an image that has the node.
  - Rollback: flash `clean4` (sha256 `168ff6e7…77c48d0`) to `recovery_a`.
- **05:50 (12-23)** QEMU #255, #256 and #257 are merged. The user asked for: the NPU image as soon as the driver has passed review, then XNU first light from the boot menu (kexec from the card, no flash; runbook in UniXNU PR #171), then Metal on the Adreno 650, starting with one compute job on the QEMU model.
- **06:04–06:08 (12-23)** Image **`npu1`** (sha256 `0c6f9dc0…3638e34`) flashed from Fedora and booted: 7.3.10, `DRM_ACCEL=y`, NPU node, `qcom_npu.ko` under `extra/`. System healthy. `/dev/accel/accel0` works, buffers and warm start pass; results in [npu.md](npu.md). Next: timeout recovery, then autoload.
  - After a boot: `bash ~/tb-update/npusetup2.sh` (firmware path), `modprobe npucc-sm8250`, `modprobe qcom_npu`. The old `npuload.sh` with the overlay must not be used on this image. Both modules are in `/etc/modprobe.d/tb-npucc.conf` as blacklisted while testing.
  - Rollback: `recovery_a-before-tb371fc-npu1.img` in `~/tb-update` (that is `clean4`).
  - Rebuild the driver alone: `npuacc.sh` on the workstation (source `npu-acc/`), image: `EXTRA=…/qcom_npu.ko cleanpack.sh NAME clean1 cmdline`. To clean up later there: `npu-acc/`, `npuacc.sh`, `a64sys/`, `sendimg.sh`, `prebuild.sh`, `img-npu1`, `inst-npu1`, `pack-npu1.out`, `send-npu1.out`, `pre-accel.log`; on the tablet `/etc/udev/rules.d/70-tb371fc-npu.rules` stays.
- **06:10 (12-23)** NPU driver on `npu1`: recovery, user space start, idle power off and module reload pass too. The firmware is now copied from the tablet's own modem partition to Fedora's `/usr/lib/firmware/qcom/sm8250/lenovo/tb371fc/` and the blacklist file is removed, so the drivers load by themselves from the next boot. **That boot has not happened yet**: check `ls /dev/accel` and `dmesg` then. If it hangs, start the card from the boot menu with `clean4` flashed back, or add the blacklist again.
  - For the next image: put the NPU firmware into the ramdisk like the ADSP's (`boot/firmware.txt`, one `.mbn`, and change `firmware-name` in `patches/npu/0004` with it).
- **06:09–06:11 (12-23)** The invalid network did not disturb the NPU, and after a restart the NPU drivers load by themselves. Details in [npu.md](npu.md). This closes the open "that boot has not happened yet" above.
  - When searching dmesg for `BUG`, match case (`grep -E 'BUG:|Unable to handle'`): with `-i` the word "debug" gives false hits.
  - Being worked on: the SD card after s2idle (static analysis first; keep the tablet out of suspend until then).
- **06:25 (12-23)** SD card after s2idle: probable cause found without the tablet, see [debugging.md](debugging.md) ("A separate defect: the SD card does not survive system suspend"). Patches 0026 and 0027 are on branch `sd-resume`, image `sd1` is being built. Until it is tested: no suspend, no power key.
  - Risk of `sd1`: if the switched GPIO 75 does not work, the card is missing at boot and Fedora does not start. Way back: hold the power key, start Android, write `recovery_a-before-tb371fc-sd1.img` (or `npu1`) back to `recovery_a`.
- **06:29 (12-23)** Image **`sd1`** (sha256 `4742fcb5…f4ba7`, patches 0026 and 0027 on `npu1`) flashed and booted. The card comes up at SDR104 with GPIO 75 switched by sdhci-msm. The suspend test is `tools/sd-suspend-test.sh`.
- **06:31–06:39 (12-23)** **Suspend works.** With `sd1` the SD card survived 8 of 8 suspends, touch reports no resume error, Wi-Fi, NPU, charging and the DSPs are back afterwards. Details in [debugging.md](debugging.md). The rule "no suspend, no power key" is lifted for `sd1` and later images; it still holds for all older ones.
  - To repeat it: `sudo firewall-cmd --add-port=8099/tcp; sudo env BUSYBOX=<static busybox> BIND=<tailnet address> bash tools/sd-suspend-test.sh`, and poll `http://<address>:8099/log` from another machine. The busybox of the ramdisk is static.
  - Open: a finger test of the touch after a resume, long sleeps, power use while asleep. The battery does not charge while the system sleeps (by design of the charger driver, nothing supervises it then).
  - An older kernel started by kexec from `sd1` finds GPIO 75 low; it needs the hog or the new property to see the card.
  - To clean up later: workstation `sdpoll.sh`, `sd.log`, `bbx/`, `img-sd1`, `inst-sd1`, `send-sd1.out`; tablet `~/tb-update/{busybox,sd-suspend-test.sh,susp2.*,sd1recv.sh,bbrecv.sh,screcv.sh,npu-test}` and `/root/sd-s2idle-*.log`.
- **06:45–07:05 (12-23)** Speech recognition is installed in `~/asr` on the tablet from `tools/asr/` (three models, see its README). On the A77 cores with 2 threads: streaming 0.096, offline 0.048, SenseVoice 0.061 of real time, 340 to 540 MB of memory. Not tested: the microphone, that is for the user to start. Fedora 45 needs `lib` and `lib64` of the venv joined; `install.sh` does it.
  - Docker works, `--cpus` needs the next image; Flatpak was broken by a reboot of ours. See [containers.md](containers.md). **Before any reboot check for package and Flatpak transactions.**
  - The old copy `~/tb-update/flash.sh` on the tablet needs the new check too.
- **07:25-08:10 (12-23)** NPU driver: the debug option `debug_map_at` for replaying a recorded network is merged (off by default; simulator with KASAN: 434 checks, 0 failed; not run on the tablet). Next: put the new module in the next image, record one network on stock Android with `npu/tools/capture/`, replay it step by step (`npu-replay -n`, then `-r 0`).
  - Performance: the boot log shows `failed to update OPP for freq=3187200`, so the prime core's top level is missing in the DT. The desktop stutter is placement and clock of the shell's main thread, see [frame-pacing.md](frame-pacing.md). Both fixes and the container options go into one image. Baseline and result must both be measured on battery.
- **07:53 (12-24)** `pen1` (0034-0045, front camera SBGGR10, NPU clock fix and levels, GPU bandwidth, boot menu that clears a bare `boot-recovery`; sha256 `6bd45da8…324ea5bb`) flashed from Fedora and booted, no failed unit.
  - Audio: none of the earlier codec errors in the kernel log, headphone and microphone jacks report off. Playback and recording were not tested.
  - Pen: `ctn730-stylus` says present, charging, good, 100 %. A rise of the level was not seen, because the pen was full. The driver restarted the charger once at 9.8 s ("stuck while detecting the stylus"), then it worked. UPower does not list the pen, so GNOME does not show it.
  - NPU: levels 1 to 4 pass, see [npu.md](npu.md).
  - Front camera colours: waiting for somebody to look.
  - Still there: 12 clock warnings while the display driver takes over from simplefb (`dsi0_phy_pll_out_* already disabled`) and 2 of `spmi-pmic-arb`.
  - Rollback: `recovery_a-before-tb371fc-pen1.img` in `~/tb-update` (that is `perf1`).
- **08:20 (12-24)** The open NPU compiler works: 10 of 10 networks, every byte as the reference, after the driver sends load flags 0x2c ([npu.md](npu.md)). The fix is in `npu/`, **not in `pen1`**: it goes into the next image.
- **Cameras on `pen1`, open.** The user reports that neither camera works. Both are listed and deliver 30 fps, no kernel error. RAW statistics: the back camera gives only the black level even at the highest gain; the front camera saw a bright scene once and a faint glow in the middle later. Not decided whether the lenses were covered or something is wrong. Next: repeat with the lenses in the light. Rollback `perf1`.
- **08:20 (12-24) Do not use fastrpc on the sensor DSP (hexagonrpcd) until the driver is fixed.** The sensor DSP crashed 8 times in one boot while its file server was being set up. 56 s after the last crash the kernel hit an Oops: `kcompactd` copied into page `0xffe68`, which is in the no-map ADSP heap (`0xff800000`-`0xffffffff`), so 8 pages there had been given to the page allocator. No `/dev/fastrpc-adsp` user was running.
  - **Cause proven** in the source and reproduced in QEMU: a DSP crash removes the fastrpc `compute-cb` devices, buffers of clients are freed afterwards, and without IOMMU setup their IOVA is freed as if it were a physical address. Fixed by patches 0051 and 0052, not yet in an image ([sensors.md](sensors.md#dsp-crashes-damaged-the-kernels-memory)).
  - The tablet was restarted; no btrfs errors before or after. `hexagonrpcd-sdsp` and `iio-sensor-proxy` are **masked** on it. Undo after the fix: `systemctl unmask hexagonrpcd-sdsp iio-sensor-proxy`.
  - How to look for this: `/proc/kpageflags` of a no-map region. Every page must be `RESERVED`.
- **08:15** Patches 0001, 0013 and 0024 now load the camera tables from files (`tb-camera-files`, installed on the tablet; all tables and colour files equal the tested ones). The new modules were loaded once, on the damaged kernel: the back camera gave 31 frames, the front camera once only 1 frame of a constant value. **Repeat on a clean boot before putting them into an image.**
- **08:30 (12-24) Cameras on `pen1`, clean boot, with the drivers of the image.** The earlier black pictures were covered lenses. In GNOME Snapshot the user then saw green and purple alternate on a blue light (back camera) and no picture at all from the front camera; a few minutes later both the back camera and the colours were right, with nothing changed.
  - Not reproduced: 20 starts of the back camera with the flash LED at 40 of 255 (10 RAW, 10 through the software ISP) all have the right Bayer order (green at 00 and 11) and neutral colours. 20 starts of the front camera all deliver frames, but its lens was in the dark, so they say nothing about its picture.
  - Ideas, not tested: white balance swinging on a single-coloured, clipped or pulsed light; slow exposure control at the start.
  - Next time: note which camera, the light and the time, and leave the app open while somebody looks at the log.
- **08:40 (12-24) Front camera fixed (patch 0046), not in an image yet.** Reproduced on `pen1`: started with an odd gain value, the front camera sends one constant frame and stops. With the new module 14 gain values from 16 to 256, odd ones too, all gave 15 of 15 frames, and the brightness follows the gain. Details: [debugging.md](debugging.md), front camera.
  - The three new camera modules (tables from files, 0046) run on the tablet since 08:37 on a clean boot, both cameras stream, no Oops. They were loaded by hand: **after a restart the old ones of `pen1` are back**, until the next image.
  - The next image needs 0046, and the table files in the ramdisk.
  - The user says the back camera is right now, with the blue light and with other things. The green and purple picture is not explained.
- **08:46 (12-24) Front camera: white looked green after 0046; patch 0047 changes the Bayer order to `SGBRG10`.** The module with 0046 and 0047 is loaded on the tablet (by hand, gone after a restart). **The user confirms: both cameras are right.** The next image needs both patches.
- **09:08 (12-24) Image `sens1`** (sha256 `c036d2b6…0260b`): patches 0046, 0047, 0050 to 0052, camera tables from files, NPU load flags. No Oops, both cameras stream. The sensor client was unmasked and installed (`tb-sensors`, `hexagonrpcd`): all sensors found, no DSP crash, the no-map region stays reserved.
- **09:32 (12-24) Image `quiet1` is on the tablet** (sha256 `31c9fc68…59654`): `sens1` plus patches 0053 to 0059, the NPU driver built in the tree, and `boot/init` with log levels. Flashed from Fedora.
  - **Kernel warnings and errors per boot: 6 instead of 1178**, not tainted ([debugging.md](debugging.md#coloured-messages-at-boot)).
  - Checked: display clocks and their PLL, Wi-Fi, Bluetooth, keyboard cover and touchpad, sensors, both cameras (5 of 5 frames), NPU (10 of 10 networks of the open compiler, every byte as the reference). Audio devices are there, nothing was played. The clock KUnit tests pass in QEMU.
  - Not checked: rotation, cover closed, waking, pen charging, sound by ear.
  - The recordings of stock Android cannot be replayed on this image: they need the driver parameter `debug_map_at`, which is off and read-only. `npuc-2c` is a test build for an older driver and gets `Invalid argument`; use the normal `npuc`.
  - `mlbuild.sh` has a lock: a second build or pack ends at once, without a message. Run them one after the other.
  - Rollback: `recovery_a-before-tb371fc-quiet1.img` in `~/tb-update` (that is `sens1`).
- **09:46 (12-24) Cover and accelerometer measured with the user.** `tb-sensors lid --print`: closed is `near`, open is `far`. `monitor-sensor`: turning the tablet gives `left-up`, then `normal` again. `install.sh cover near` is done, `tb-cover` and `tb-cover-screen` run, and logind sees the lid switch.
  - Mutter's `PanelOrientationManaged` is false with the keyboard cover attached, so the picture will probably not turn then (Mutter turns it in touch mode only). Next: the user closes and opens the cover (screen off and on), and turns the tablet without the keyboard.
- **14:52 (12-24) Image `mode1`** (sha256 `8bb501cb…09483d`): `quiet1` plus patch 0060, a tablet-mode switch for the keyboard cover ([sensors.md](sensors.md#rotation)). Flashed from Fedora. Rollback: `recovery_a-before-tb371fc-mode1.img` in `~/tb-update` (that is `quiet1`).
  - Next, with the user: take the cover off, turn the tablet, put it back. Boot once with the cover off.
- **Fingerprint reader, not started.** The stock device tree has a `goodix,fingerprint` node with an interrupt (GPIO 23), a reset line (GPIO 85) and a supply, and no data bus. So the image data most likely goes straight to the secure world, where a signed program of the vendor does the matching. Android ROMs reuse that program and the vendor's service. Plan: power, reset and interrupt in a kernel driver; a channel to the secure world (check whether mainline's QSEECOM or QCOMTEE driver works on this firmware); a backend for fprintd. Not known: the protocol of the program.
