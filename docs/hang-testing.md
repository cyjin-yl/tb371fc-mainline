# Testing the TB371FC hang: a guide

**The hang is solved: v7.3.10 has the fix ([the cause](#the-cause)).** This guide stays for the next hard freeze, whatever its cause.

How to reproduce, judge and narrow down the system hang of 7.3.4 to 7.3.9, and how to run it unattended. The running log of results is [hang-history.md](hang-history.md); the detail and the lessons learned are in [debugging.md](debugging.md).

## What you need

- The tablet, with Android on internal storage and Fedora on the SD card. Its USB-C cable goes to the build host (here "the workstation"), which charges the tablet and carries adb and the USB serial ports.
- On the host, in `tablet-sd-rescue/`:
  - `live-boot.sh`: writes a test image to `recovery_a` and boots it;
  - `tb.py`: the serial shell (ttyACM0) and the console log (ttyACM1 → `console.log`);
  - `adbc`: adb. Use a private adb server port (`ADB_PORT=5038`) so other adb users on the host are not disturbed.
- From this repo's `tools/`: `bisect-step.sh` (build), `bisect-test.sh` (one judged test), `variants.sh` + `variants.txt` (a queue of build-and-test variants), `wdtd.py` (watchdog feeder), `memstress.py` and `membw.py` (the load).

Rules that keep the tablet safe:
- Only `recovery_a` is written; `live-boot.sh` checks the partition, backs it up and verifies the AVB footer.
- Never write other partitions or change the active slot.
- Never reboot while a package manager runs on the tablet.

## The reproducer (about 30 s)

In Fedora, as root:

1. `systemctl stop gdm`
2. `systemd-run --unit tbx-ms python3 /root/memstress.py 150 300 churn` (fills about 6.6 GB of shmem and keeps reclaim busy)
3. After 25 s: `systemd-run --unit tbx-bw python3 /root/membw.py 32 200` (memory bandwidth load on all CPUs)

On a kernel that has the bug, the board "freezes" within about 20 s of step 3. `testprep.sh` sets things up before a run:
- starts the `TB-BAT` heartbeat: one kernel-log line per second with battery and memory figures;
- ignores the power key and stops upower for this boot only, so a stray event can't power the board off mid-test.

## Judging a run

`bisect-test.sh NAME` boots `img-NAME`, runs the reproducer and polls the heartbeat's age over the serial shell every 5 s for 150 s:

| Result | Meaning |
|---|---|
| `good` | The heartbeat stayed fresh for 150 s. The script reboots the board to Android with sysrq. |
| `bad` | Two polls in a row were stale or unanswered. |
| `skip` | The image never came up, but the board got back to Android. |
| `stuck` | The board did not return to Android: **a person is needed**. |

Repeat before you trust a result:
- A survival proves little: count a variant as good only after **two** good runs (`variants.sh` does this).
- A variant that froze even once is bad.

**Caveat (open question): "bad" means the host lost the board, not proof that the kernel stopped.** In some runs only the USB gadget link died: both serial ports went silent in the same second, while the screen (`console=tty0`) kept scrolling kernel messages. When a run goes bad, look at the screen. If text still scrolls, the kernel is alive. Read the wdtd dump (below) after the next boot.

## Recovering without a person

The board must come back by itself, or an overnight queue stops at the first hang. Three layers do this:

1. **tb-wdtd** (`tools/wdtd.py`, installed as `tb-wdtd.service`; `bisect-test.sh` refreshes it on every boot) feeds the qcom hardware watchdog (15 s) only while these all pass:
   - fork+exec and a fresh anonymous allocation finish within 5 s;
   - a pty round trip works;
   - the `TB-BAT` heartbeat is younger than 30 s.

   It used to check the USB gadget state as well. That reset a healthy tablet 20 s after its PC was unplugged, so the check is gone.

   Before it stops feeding, it writes `dmesg`, meminfo and memory PSI to `/var/log/wdtd-dump-*.txt` and syncs. Those files are device-local: never commit them. Requires `RuntimeWatchdogSec=0` for systemd, because the watchdog device can be opened only once.
2. **A poweroff that hangs** still ends in a watchdog reset, because the watchdog is never stopped ("watchdog did not stop").
3. **Battery:** Fedora under this load drains the battery even on USB power (about 20 % an hour), and a board hung in Fedora dies flat. Keep an eye on the charge between runs (`adbc shell dumpsys battery`).

Why each layer exists (each one was learned from a failure):
- systemd feeding the watchdog from PID 1 never reset the board: PID 1 kept running.
- wdtd v1 checked only fork and memory, which still worked in a partial hang.
- wdtd v2 added the heartbeat and pty checks, but those stayed fine when only USB died.
- The battery ran flat on a hung board overnight (a battery gate before each test was tried and dropped at the user's request).

## Narrowing it down

Change one thing per variant, and keep the DTB and the cmdline the same across all of them:
- `dtb-ml19-nodbg.dtb`;
- `cmdline-ml12u.txt`, or a copy with an added `module_blacklist=` for module tests.

Make one `variants.txt` line per variant: `name|NOTRIM|EXTRA|REF`.
- `NOTRIM=1` keeps the full config. Otherwise the config is trimmed to a quick build: no debug info, DRM, sound, media, Wi-Fi/BT, KVM, netfilter, etc. BTRFS stays: the root fs is btrfs.
- `EXTRA` holds `scripts/config` arguments, for example `-m DRM` or `-e SOUND`.
- `REF` is an optional git ref to check out in the `linux-bisect` worktree.

Then run `variants.sh`: it logs to `variant.log`, skips variants that already have a final result, and stops at `stuck`.

What has been ruled out so far (results in hang-history.md):

| Variant | Result | Conclusion |
|---|---|---|
| Vanilla v7.3, trimmed | good 2/2 | — |
| … + DRM | good 2/2 | — |
| … + sound | good 2/2 | — |
| … + media | good 2/2 | — |
| … + Wi-Fi/BT | good 2/2 | — |
| Vanilla v7.3, full series config | good 2/2 | The config is not the trigger. |
| Series kernel (7.3.9 + board series), msm blacklisted | bad | The display stack is not needed. |
| Series HEAD, trimmed | good, then bad | The trigger is in the code. |
| Vanilla v7.3.9, trimmed | good, then bad | The trigger is in the 7.3 → 7.3.9 stable updates, not the board series. |
| Bisect v7.3..v7.3.9, steps 1–7 | 57 commits left, `ed81b5ad5903`..`dd14cc2bb808` | Read the diffs: see [The cause](#the-cause). |

Notes for a bisect of the stable updates (`GOOD=v7.3 BAD=v7.3.9 CONFIRMED=1 bisect-run.sh`):
- A commit counts as good only after 4 survivals (`GOOD_RUNS`), because a bad kernel hangs in only about half the runs.
- The worktree's stable history was shallow: fetch it first with `git fetch --shallow-exclude=v7.3 origin refs/tags/v7.3.9`, then check that `git rev-list --count v7.3..v7.3.9` is in the thousands, not 1.

## The cause

**Stable 7.3.4 to 7.3.9 give the ADSP memory that Linux is still using.** Confirmed on 2026-12-22 on the known-bad 7.3.9 kernel, which hangs in about 2 of 3 runs: with the heap `no-map` in the DTB it survived 4 of 4, and with fastrpc blacklisted 4 of 4. **v7.3.10 with our series is good in 6 of 6 runs** (22:20–22:51, two command lines, about 150 s of memory load each); at the old rate that happens by luck about once in 700 tries.

1. `sm8250.dtsi` declared the ADSP remote heap (`adsp-rpc-remote-heap`, 8 MiB) as `reusable`. That makes it a CMA region: while no driver has allocated it, the page allocator lends its pages to ordinary movable allocations.
2. Commit `827cf4797be` ("misc: fastrpc: Allocate entire reserved memory for Audio PD in probe", upstream `9e47ad9c562e`, first in **v7.3.4**) hands that whole region to the ADSP with `qcom_scm_assign_mem()` when fastrpc probes, and takes it away from Linux. It does not allocate it from CMA first.
3. The page allocator does not know, and still lends those pages out. Under memory pressure a CPU touches one and the access never completes. The CPU is stuck below software, so it does not answer the pseudo-NMI, and other CPUs follow.

That is why it needs memory pressure, why the stuck CPU and its last access differ each time, and why no config, display or DT-vote change cured it. Before 7.3.4 the region was allocated and handed over only when user space started the audio PD.

**The fix is upstream:** `9ca0d4618c2f` ("arm64: dts: qcom: sm8250: Make the ADSP remote heap no-map", upstream `c5e78d1c30a5`, by Jianping Li), in **v7.3.10**. It changes one line, `reusable;` to `no-map;`, so Linux never uses that memory. The fix is in the **device tree**: a 7.3.10 kernel booted with an older DTB still has the bug, so always pack the DTB from the same build.

Not explained yet: on 2026-12-20 one boot of the series kernel ran for about a minute with `CmaFree` at 1 MB and fastrpc bound. A second cause is therefore still possible, which is why 7.3.10 gets the full reproducer and not only a boot test.

### Lessons

- **Once a bisect is down to some tens of commits, read them.** Of the 57 left, one touched this board's memory. Reading took less time than one build.
- **Check what the next stable release fixes** before bisecting further. `git log --oneline v7.3.9..v7.3.10 -- arch/arm64/boot/dts/qcom drivers/misc/fastrpc.c` shows it.
- **For a CPU that hangs below software, list who else owns memory.** Look at `reserved-memory` nodes marked `reusable`, and at every `qcom_scm_assign_mem()` caller that uses them. Watch `CmaFree` in the heartbeat: it drops just before these hangs.
- **Test a suspected cause directly, on the known-bad image.** Two one-line variants, each run 4 times: the same kernel with the heap `no-map` in the DTB, and the same kernel and DTB with `module_blacklist=…,fastrpc`.

## When something goes wrong

| Symptom | Cause and fix |
|---|---|
| No `/dev/ttyACM0`, `tb.py` gives `OSError: [Errno 5]` | The board is hung, rebooting, in Android, or off. Check adb. |
| The board is off after a test | Check the battery, then the console log for an orderly poweroff (a stray power-key event). |
| `stuck` with `/dev/ttyACM0` still present | The board is hung in Fedora and wdtd kept feeding. Look at the screen, hold the power key, then read the wdtd dump. |
| A step over `tb.py sh` "fails" silently | The serial root shell is interactive: `cp` is `cp -i` and waits on a prompt. Use `command cp -f`. |
| A build or checkout over ssh dies half-way | Long git operations get killed with the session and leave `index.lock`. Run them under `setsid nohup`. |
| A test image sits in the ramdisk "alive" loop | The kernel can't mount the root fs. Is `BTRFS_FS` still enabled? |
| `live-boot.sh` says "tablet not in Android" while the tablet is in Android | It ran without root, so it could not use adb. Start it with `sudo -n env ADB_PORT=5038`. |
| `live-boot.sh` never returns | It returns only when the board is back in Android. Run it in the background and wait for "card ready". |
| Two tests collide | `bisect-test.sh` holds `/run/tb-bisect-test.lock`. Use it for anything else that drives the board. |

## Privacy

Console logs, dmesg, journals, cmdlines and adb output contain the device serial, MAC addresses and network names. Never commit them. Mask adb output, for example `sed -E 's/[A-Z0-9]{8,}/<serial>/g'`, and quote only the lines you need.
