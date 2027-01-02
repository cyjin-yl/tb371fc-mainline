# Debugging on the device

How hangs and other faults are investigated on 7.3, and what each investigation found. Device-testing rules (flashing, privacy) are in [tb371fc-index](https://github.com/cyjin-yl/tb371fc-index/blob/main/docs/device-testing.md).

## Kernel console over USB

The tablet has no reachable UART, and stock Android reserves no `ramoops` region (its reserved memory holds only `boot_log_region` and `mem_dump_region`; `/sys/fs/pstore` stays empty). A hard hang therefore leaves nothing on disk. The kernel console goes out over USB instead:

- The gadget has two ACM functions. `GS0` is the debug shell; `GS1` carries only the kernel console (`console=ttyGS1` in [`configs/cmdline.txt`](../configs/cmdline.txt)).
- `CONFIG_U_SERIAL_CONSOLE=y` alone does not register a console. u_serial attaches one only when the configfs attribute asks for it, so [`boot/init`](../boot/init) writes `1` to `functions/acm.GS1/console` before linking the function. Without it `console=ttyGS1` silently registers nothing.
- On the host, a small logger reads the `-if02` port of the tablet's `/dev/serial/by-id` entry and prefixes each line with the host time. The console replays the log buffer when it attaches, so boot messages arrive too.
- The console FIFO in u_serial is 8 KiB, and what does not fit is dropped (`[missed N bytes]`). A stall's ftrace dump is megabytes printed in a fraction of a second; the first ml12 dump lost 1.9 MB, including the stuck CPU's newest events. The `u_serial.console_buf_kb=` parameter (series patch) enlarges the FIFO for debug boots (ml12b: 4096). After a hang, wait about two minutes before forcing a restart, so the FIFO drains.
- The log contains the bootloader command line and with it the serial number. Keep it on the host; commit only filtered excerpts.

## Debug options stay built in

`CONFIG_ARM64_PSEUDO_NMI`, `CONFIG_SOFTLOCKUP_DETECTOR` and `CONFIG_HARDLOCKUP_DETECTOR` are in the defconfig permanently. Pseudo-NMI is enabled at runtime by `irqchip.gicv3_pseudo_nmi=1`; without the parameter its cost is close to zero.

The reason is build time. Changing any of these options rewrites `autoconf.h`, which nearly every object includes: the whole kernel rebuilds and ccache misses almost every object (about 1.5 to 2 hours on the shared host, against a few minutes for an incremental driver or DT change). Turn debug features on and off with command-line parameters, never with config toggles.

## Method: chasing a hard hang

The method used above, in order. Each step is cheap to rerun on a later kernel.

1. **Get the log off the device before it dies.** The kernel console goes over USB (`console=ttyGS1`, see above) to a logger on the host. Add `ignore_loglevel loglevel=7` so nothing is filtered. Without it a hard hang leaves no trace, because there is no ramoops.
2. **Turn on the detectors at boot.** These are built in permanently and switched by command-line parameters, so no rebuild is needed: the RCU stall detector, the soft/hard lockup detectors, and `irqchip.gicv3_pseudo_nmi=1`.
3. **Find a reliable trigger.** Run one load at a time from a root shell, with no desktop session: I/O, Wi-Fi, the GPU, cameras, audio and display modes. Then combine them. A table of test, kernel and result (above) keeps it honest. Refute a hypothesis with a run before dropping it, and write the refutation down.
4. **Read the stall report.** The stuck CPU is the one listed as `N-...0` that does not answer the backtrace request. The CPUs that do answer are bystanders.
5. **Tell a lock from a bus stall:**
   - Without pseudo-NMI, the backtrace request is an IPI, and a CPU with interrupts masked cannot answer it.
   - With pseudo-NMI, a CPU spinning with interrupts masked does answer and shows its lock or loop.
   - If it still does not answer and is not idle (`cpuidle.off=1` rules out a wedged idle state), it is stuck in a single instruction: an MMIO access that never completes (clock, power domain or interconnect path down) or a firmware call.
6. **Name the device.** Use `CONFIG_TRACE_MMIO_ACCESS` with `trace_event=rwmmio:* trace_buf_size=64K rcupdate.rcu_cpu_stall_ftrace_dump=1`. The stall report dumps each CPU's recent register accesses. A `rwmmio_read` without a `rwmmio_post_read` on the stuck CPU gives the address and caller. Map the address to a block with the DT `reg` ranges.
7. **Fix in source.** Fix the driver, DT or clock/interconnect vote that leaves the block unreachable. Do not rely on a cmdline workaround. Then rerun the trigger from step 3 as the regression test.

Two practical notes:
- A config toggle rebuilds the whole kernel, so batch the tracing options into one build.
- A hard hang loses unsynced writes. Keep test scripts and edits synced (`sync`) before each run, and check package integrity (`rpm -Va` on recent transactions, `flatpak repair`) after a forced restart.

## Lessons from the reclaim-freeze hunt

Mistakes and traps from December 2026, so they are not repeated:
- **Know what a test image adds.** ml12u added 8 `arm,coresight-cpu-debug` nodes for one diagnostic, and every later test DTB inherited them. One survival with the driver unloaded then looked like the cause; it was not. Before concluding, diff the DTB and the module list against the last known-good setup (`dtc -I dtb -O dts | grep -c ...` per image).
- **One survival proves little.** The freeze reproduced about 14 times in 15. A "fixed" result needs a repeat of the exact same sequence before anything is built on it. A freeze is definite. The bisect therefore needs two passes for "good" and one for "bad".
- **Check the obvious covariates cheaply first:** uptime, module state, THP, swap, cluster, pseudo-NMI. Each took one run and closed a theory.
- **A watchdog fed by PID 1 does not catch a partial freeze.** Only processes that touch the allocator stall; init keeps running. Feed the watchdog from a check that exercises the stuck path (see `tools/wdtd.py`).
- **A liveness check must cover the path that actually stops.** tb-wdtd's own check (fork `/bin/true` and touch anonymous memory) caught most freezes but not the 18:44 one: the screen kept scrolling and the check kept passing while the serial shell and the heartbeat were dead. Before trusting a watchdog overnight, check it against the symptom your test uses to call a run bad (here: heartbeat age and a shell reply), not against a stand-in.
- **The serial root shell is interactive, so `cp` is `cp -i`.** A script `cp` over an existing file waits on an "overwrite?" prompt and the step fails silently. In commands sent through `tb.py sh`, write `command cp -f`, and print the command's output when a step fails.
- **Know the root filesystem before trimming a config.** The card root is btrfs (`PARTLABEL=fedora-root`), not the exFAT/ext4 loop image the init also supports. A trimmed bisect kernel without btrfs sat in the ramdisk's "alive" loop.
- **A config change costs what it touches.** ccache falls back to preprocessor mode when `autoconf.h` changes, so a one-symbol change (btrfs back on) rebuilt in about 3 min. A broad trim changes many files' preprocessed output and rebuilds almost everything (about 25 min). Settle the trim before the first build.
- **Vendor patches may be inert.** The series' SD patches (redriver GPIO, 150 MHz) did nothing for a long time, because the DTB did not set their properties; the redriver GPIO turned out to be the fix for suspend (patch 0026). Check the DT for the property a patch reads before carrying the patch into a bisect.
- **Long git operations over ssh get killed by the command timeout** and leave `index.lock`/"initializing" worktrees behind. Run checkouts in the background (`setsid nohup`).
- **Reboot from Fedora with sysrq** (`sync; echo b > /proc/sysrq-trigger`), not `systemctl reboot`: shutdown can hang. It also works from the ramdisk shell when the root never mounted.
- **adb and serial output carry device identifiers.** Mask them (`sed -E 's/[A-Z0-9]{8,}/<serial>/g'`) before they reach a log or a document.

## Boot menu shows only Android: the card's boot partition is damaged

2026-12-23. After a restart the menu offered no Fedora. Fedora itself was intact.

**Cause.** Another program on the tablet (a coding agent) had benchmarked random writes on the whole disk, `/dev/mmcblk0`, not on a file. Its two rounds wrote 14000 blocks of 4 KiB in the first 256 MiB, while p1 was mounted. Nothing showed until the next boot. The proof: its script used fixed random seeds, and the 12615 distinct blocks computed from them are exactly the 12615 damaged blocks. The first 256 MiB hold the start of p1 (exFAT, menu entries); p2 (btrfs) starts at 8 GiB and was not touched.

**Rule. Benchmark writes on a file, never on `/dev/mmcblk0` or a partition.** Tell other agents on the device too.

**Recognise it.** In the diagnostic shell (menu entry 诊断终端): `dmesg | grep -i exfat` shows `invalid boot record signature`, while `/proc/partitions` still lists p1 and p2.

**Repair.** Write nothing before step 3 is done.

1. Look at p2 read-only: `mount -t btrfs -o ro,rescue=nologreplay /dev/mmcblk0p2 DIR`, then, on the unmounted partition or with `--force`, `btrfs check --readonly --check-data-csum`. Run it in the background with a log in `/run`.
2. The backup boot region of exFAT is at sectors 12 to 23 of p1. If it is intact, it gives the layout, and the files can be found by walking the directories from an image. The `entries/*.conf` files are small and can be searched for as text.
3. Copy the damaged area to the computer and compare the sha256 on both sides. In 512 KiB pieces, compressed, as base64 through the serial shell, 256 MiB took under a minute. The raw second port (`ttyGS1`) lost bytes.
4. Make a new exFAT of the same size on the computer: `truncate -s 8G n.img; mkfs.exfat -L TB371FC -c 32K n.img` (with `-b 1M` exfatprogs 1.4.5 failed). Only its first 4 MiB are not zero.
5. Check that p1 starts at sector 2048, has 16777216 sectors and is not mounted. Write the 4 MiB to **p1**, drop the caches, read back and compare.
6. Mount p1, create `tb371fc-linux/{entries,images,logs}`, put back `entries/fedora.conf`, unmount, and mount again read-only to compare the files.

**Serial shell stuck in a command.** Ctrl-C does not reach it. Disconnecting the USB device from the computer's side starts a new shell, without restarting the tablet: write `0` and then `1` to `/sys/bus/usb/devices/BUS-PORT/authorized`. The first command after that may go unanswered. Avoid the cause: no `grep -r` over a mounted root, because it blocks on FIFOs; use `find -type f` and `timeout`.

### Writing to the card from the diagnostic shell (2027-01-02, new 256 GB card)

| What was seen | Cause | What to do |
|---|---|---|
| `mmc0: tuning execution failed: -5`, I/O errors, a write that never ends. **A file has the right hash at first and a wrong one once the cache is dropped** | The menu's 6.12 kernel runs this card at 202 MHz (SDR104). At 50 MHz the same writes went through and were right. Not tried with a newer kernel, or with another card of this type | Before the first write: `echo 50000000 > /sys/kernel/debug/mmc0/clock`. After it: `sync; echo 3 > /proc/sys/vm/drop_caches`, and only then `sha256sum`. About 20 MB/s |
| a file sent over the serial port arrives broken, or commands begin with `AT` | ModemManager on the PC sends `AT` to every new serial port | Wait about 15 s after the port appears, compare the SHA-256 on the tablet and send again if it differs |
| typed commands arrive with letters missing | A `head -c N` of a broken transfer still reads the same line | `killall head`, and begin each command with Ctrl-U and a new line |
| the system starts by itself while you still prepare something | After 30 s the menu starts the first entry of the card | Have everything ready first, then restart and choose 诊断终端 |

A large file on the card need not be sent whole: send the changed blocks, write them in place with `dd conv=notrunc`, drop the cache, and compare the hash of
those blocks. 183 MiB of a 24 GiB image took 40 s this way, with the card in the tablet.

## Choosing Android comes back to the boot menu

2026-12-23. Every start of Android from the menu ended in the menu again.

**Cause.** The `misc` partition (`/dev/sda3`, 1 MiB) held `boot-recovery` in its first 32 bytes, the request that "restart to recovery" stores. The bootloader starts `recovery_a` until the recovery system clears it. Our menu took the place of the stock recovery and did not clear it. **Android writes it at each `reboot recovery`** (checked 2026-12-23: empty before the start of Android, there again after `tb-boot-next.sh fedora`). So until the new menu is installed, clear it after each trip from Android to Fedora.

**Not affected:** a restart from Linux with the reason `recovery`. It works without this request.

**Look (read-only):** `sudo head -c 32 /dev/disk/by-partlabel/misc | tr -d '\0'`. Nothing is the normal state.

**Repair.** `misc` is on the list of partitions that are never written. The owner allowed this one exception: 32 zero bytes at offset 0, and only if the command is exactly `boot-recovery` and the fields after it (status, and arguments up to byte 832) are empty. A request with arguments can be a data wipe or an update; do not touch it blindly. Make a copy of the whole partition first, and compare all other bytes afterwards. The vendor keeps its own data at 0x8000.

The menu will do this by itself before it restarts into Android: `src/bcb.rs` in `tb-bootmenu`. It needs a new recovery image.

## Unattended hang runs

A hang no longer needs anyone at the tablet:
- **Two `tb-debug-hangwatch@{0,4}` services**, each pinned to its own CPU, read `/dev/kmsg`. On an RCU stall, lockup or panic report they wait 45 s, so the USB console can drain the ftrace dump, then restart the tablet with sysrq `b`.
- **The hardware watchdog is fed by `tb-wdtd` (`tools/wdtd.py`), not by systemd.** systemd's `RuntimeWatchdogSec` fed it from PID 1, and PID 1 kept running through the reclaim freeze, so the board never reset. wdtd feeds only after fork+exec, a fresh 4 MiB allocation and a file write all succeed within 5 s. With `qcom_wdt` at 15 s, a freeze resets the board to Android 40–80 s later. systemd's `RuntimeWatchdogSec` must be `0`, because the device can only be opened once.
- **`tb-debug-autotest.timer`** (`OnBootSec=90s`) starts the per-CPU counter load, but only while `/root/autotest` exists. Use a timer, not `ExecStartPre=sleep 90`: systemd's start timeout kills the sleep, and the service fails.
- **`cnt.py` uses `multiprocessing.get_context("fork")`.** Python 3.14 defaults to `forkserver`, which re-imports an unguarded script; the workers then never start, and the only output is `CNT-START`.

The tablet falls back to Android after the restart. On the host, `hang-loop.sh IMG NAME N` repeats live boots: each round collects the previous round's logs and boots the image again.

These are debug components in the card's root filesystem: `/usr/local/sbin/tb-debug-hangwatch`, `/etc/systemd/system/tb-debug-*.service`, `/etc/systemd/system.conf.d/tb-debug-watchdog.conf`, `/root/autotest`, `/usr/local/sbin/tb-wdtd.py` with `tb-wdtd.service`, and `/etc/systemd/system.conf.d/tb-wdt.conf`. Remove them, together with the serial root shell, when the investigation ends.

## System hangs (solved in v7.3.10)

**Kept as history.** Cause and fix: [hang-testing.md](hang-testing.md#the-cause). The guesses below come from before that.

**Symptom.** Under sustained load, mostly heavy downloads over Wi-Fi (a large `dnf` install), the desktop freezes and needs a forced restart. Shutdown has also shown RCU errors.

**Evidence so far.**

| Test | Kernel | Result |
|---|---|---|
| microSD write alone (4 GB `dd` from urandom, about 82 s) | ml10 | no hang; one `dpu_kms_wait_for_commit_done … -110` |
| Wi-Fi download alone (about 7.5 MB/s) | ml10 | after about 4.5 minutes: `rcu_preempt detected stalls` on CPU 4, which did not answer the backtrace IPI for 10 s; system dead |
| Wi-Fi download + microSD write | ml10a (`pcie_aspm=off`) | after about 100 s: the same stall on CPU 1, again no answer to the IPI, repeated 70 s later; system dead |
| Wi-Fi download + microSD write, GDM stopped, display pipeline off (`active=0`) | ml10a | 10 minutes, about 3 GB downloaded and 4 GB written: no stall |
| same boot, GDM greeter on screen (display scanning, nothing rendering) | ml10a | 5 minutes: no stall |
| same boot, the user logs in during the run | ml10a | stall on CPU 5 starting at the login itself (`rfkill: input handler enabled`, then the stall 21 s later dated back to that moment); the desktop never appears |
| no session, root shell, one at a time: `cam -l`; 20 frames from each camera; raw ALSA playback/capture (`plughw`, no UCM); kmscube on the GPU 45 s | ml10a | each clean |
| no session: kmscube + the I/O stress together, 5 minutes | ml10a | clean |
| no session: the user's PipeWire + WirePlumber started as user services | ml10a | clean |
| no session: full modeset to 144.15 Hz (modetest, page flipping) + the I/O stress, 2 minutes | ml10a | clean |
| GDM autologin with the saved rate set to 120 Hz (no 144 Hz switch), no I/O stress | ml10a | stall on CPU 7 about 2 s after the session started; just before it the four TFA98xx amplifiers start (`Startup of device [pri_l]…[sec_r] is a warmstart`, twice) |
| 6.12 (r52), same stress | r52 | 3-minute round clean; the 10-minute round lost USB at 9 minutes. Not a fair control: on this root 6.12 shows no desktop (black from boot) and its audio never probes |
| root shell: 100 rapid speaker restarts (profile off/HiFi + short silent stream, gaps from 0 ms) | ml11 | clean |
| desktop session, Flathub installs and downloads | ml11 | frozen screen, often with no stall report at all |
| desktop session, heavy I/O, `cpuidle.off=1` | ml11n | stall on CPU 3; the pseudo-NMI backtrace request went unanswered for 10 s |
| earlier freezes | ml8, ml9 | `dpu_crtc_frame_event_cb … overflow`, then silence |

**Reading the stall line.** `1-...0: (3 ticks this GP) idle=…/1/… softirq=11403/11403`: CPU 1 is online and not idle, took 3 timer ticks after the grace period began and then none, and ran no softirq since. The trailing `0` means the RCU irq_work queued to it has never run. CPU 1 has had interrupts masked, or has been stalled in one instruction, since a moment shortly after the grace period started.

**Narrowed (2026-12-19, partly superseded by the ml11 results below: later hangs came under I/O alone, and rapid restarts stayed clean).** Not the I/O stress (the last login hung without it), not the 144 Hz switch (it hung at 120 Hz), not the GPU, the cameras, the user's PipeWire alone, or a single speaker start: the raw ALSA test started all four TFA98xx amplifiers once (`warmstart` ×4) and stayed clean. At login they start twice within 70 ms (PipeWire opening, closing and reopening the speaker path), and the stall begins about 2 s later. The open candidates are that quick restart of the speaker path (TFA98xx, the LPASS TDM/MI2S ports and their ADSP-provided clocks) and whatever else gnome-session starts in those seconds. Next: ml11's pseudo-NMI backtrace of the stuck CPU at an autologin, then a rapid start/stop/start of the speaker PCM from the root shell (silence only).

**What the session start brings.** The heavy I/O alone does not hang 7.3, and neither does a lit, static screen. The hang starts when a user session starts (or stops: shutdown has shown the same stall, and so has a camera capture). A session starts PipeWire and WirePlumber, which open the audio card (ADSP) and enumerate the cameras through libcamera (CCI, CSIPHY, camss power-up), and gnome-shell, which renders on the GPU. A CPU that never answers an IPI fits an MMIO access to a block whose clock or power domain is off, and camss on SM8250 is new to this port on 7.3. The next test starts each of these from the root shell with no session: `cam -l`, then an audio stream, then a GPU client.

**Refuted: ASPM.** 7.x applies all ASPM states (L0s, L1, L1 substates) by default on devicetree platforms (`pci 0000:01:00.0: ASPM: default states L0s L1`; 6.12 did not). A link that fails to leave a low-power state would leave a CPU's MMIO read to the QCA6390 hanging. ml10a ran with ASPM off ("PCIe ASPM is disabled" confirmed) and hung the same way, so ASPM is not the cause, and `pcie_aspm=off` is not carried.

**What the evidence says.** One CPU sits with interrupts masked and never returns. Without pseudo-NMI the backtrace request is an ordinary IPI, so a CPU with interrupts masked cannot answer. The other CPUs' traces (normal timer softirq, an `__alloc_skb`) are bystanders.

**A second 7.3-only symptom, at every boot.** While msm probes the DSI PHY, `of_clk_add_hw_provider()` reparents the display clock controller's orphaned DSI clocks onto the new PLL and enables it before the PHY is configured: `DSI PLL(0) lock failed, status=0x00000000` 12 times, then a `dsi0_phy_pll_out_dsiclk already disabled` warning (`clk_core_reparent_orphans_nolock` → `__clk_set_parent_after`). The display works afterwards. Every 7.3 boot (ml8, ml10, ml10a) shows it; the 6.12 boots (r52) never did. It is not shown to cause the hang, but it is a 7.3 regression in the same display clock path as the commit timeouts, and it is kept on the list.

**ml11 results (2026-12-19).** Pseudo-NMI and the hard-lockup detector are on ("GICv3: Pseudo-NMIs enabled using forced ICC_PMR_EL1 synchronisation").
- A rapid speaker restart from the root shell (100 rounds of profile off/HiFi plus a short silent stream, gaps down to 0 ms) stayed clean, so the double amplifier start at login is not enough on its own.
- Several hangs were silent: no stall report at all, the screen simply froze. They came under heavy I/O (Flathub installs, downloads, SD writes).
- ml11n added `cpuidle.off=1` and still hung. The RCU stall report named CPU 3, and `Sending NMI from CPU 7 to CPUs 3` ended with "these CPUS still haven't responded to the NMI".
- A CPU that is not idle and does not take a pseudo-NMI is stuck inside one instruction: a bus (MMIO) access that never completes, or a firmware call. It is not a lock or a loop with interrupts masked. cpuidle is refuted too.

**ml12, first hang (2026-12-19).** CPU 7 stalled and did not answer the pseudo-NMI. CPU 6, waiting on a cross-call to it, reported a soft lockup. The grace period began at about 302.0 s, about 1 s after the four amplifiers started (300.99 s, one start, likely a notification sound). The ml10a login hang also followed an amplifier start by about 2 s; ml11n had no amplifier start in the two minutes before its stall. The ftrace dump arrived but lost its newest 1.9 MB through the console FIFO (above). ml12b repeats the test with a 4 MiB FIFO and 32 KiB per-CPU trace buffers.

**ml12b, two hangs with complete dumps (2026-12-19).** The 4 MiB console FIFO delivered the whole ftrace dump both times.
- **Hang 1 (schedutil).** CPU 7 stalled. Its last MMIO was a completed cpufreq step to its top OPP (index 19, 2.84 GHz).
- **Hang 2 (all policies on `performance`, no frequency changes).** It hung within two minutes, so DVFS transitions are refuted. RCU named CPUs 6 and then 4, and neither answered the pseudo-NMI. CPUs 2, 3 and 7 recorded nothing after the same moment (about 120.7 s). Idle CPUs do not hold up RCU, so they were most likely lost in idle at the same time. CPUs 0, 1 and 5 kept running for 40 s more.
- **What the dumps show.** On every lost CPU the last MMIO had completed (`rwmmio_post_*` present). So no CPU is waiting on a device register. A CPU that takes no pseudo-NMI and has no MMIO outstanding is waiting on an ordinary memory access, which points at the memory/interconnect path, not at a peripheral.
- **What was running at that moment.** Three of the lost CPUs had just submitted GPU work: the a6xx `fenced_write` of the ringbuffer WPTR, with the AHB fence reporting 0. One was in an apps-SMMU TLB sync, which completed. PipeWire was ringing the LPASS IPCC doorbell. The SD card was under heavy read/write.
- **A caveat on reading the trace.** A CPU running user space performs no MMIO, so "last MMIO" is not the time a CPU stopped. Only the RCU report tells which CPUs were non-idle and lost.
- **Memory map, checked against Android's live tree.** Android never maps two fixed regions that 7.3 uses as RAM: `res_xbl_uefi_log` (0x80880000, 80 KiB) and `boot_log` (0xb0000000, 512 KiB). Both are bootloader log buffers and are being added for parity. Android's other hole, 0xffc00000 (128 KiB), is its dynamically placed `mailbox_region`, not firmware memory. a650 does not enable IFPC, so the GMU power collapse is not involved.
- **Next: ml12c.** The same kernel with the GPU and GMU nodes disabled (the desktop renders with llvmpipe), under the same load. If it does not hang, the GPU path (LLCC slices, SMMU, GMU bandwidth votes) is next.

**ml12c: GPU off, still hangs (2026-12-19).** With the GPU and GMU nodes disabled (llvmpipe desktop), the system hung about 3 s after the I/O stress started (Wi-Fi download plus a 4 GB SD write). The hang was silent: no RCU report, and the USB shell was dead. The last console line was `dpu_encoder_frame_done_timeout`. The GPU is therefore not required. The pattern across all runs:
- display off + stress: clean;
- display scanning + session activity + DMA-heavy I/O: hang;
- several CPUs lost on ordinary memory accesses.

That points at the SoC interconnect starving or deadlocking under concurrent DMA. Ruled out by reading the source: 7.3 programs no NoC QoS on sm8250, and the LLCC slice table is unchanged from 6.12 (`need_llcc_cfg` only became `skip_llcc_cfg`, with the same effect).

Next, ml12d enables the interconnect debugfs test client, which is debug only and not part of the series. It will read `interconnect_summary` under load, then pin the DDR and NoC votes at maximum and rerun the load. Remaining 7.3-vs-6.12 diffs to inspect: `sdhci-msm` (266 changed lines), `rpmhpd` (268) and the sm8250 interconnect provider (738).

**ml12d/ml12e: interconnect votes (2026-12-19).**
- **A real defect, fixed.** 7.3 marks `CRYPTO_DEV_QCE` as `depends on BROKEN`, so nothing binds `crypto@1dfa000`. Its interconnect path makes fw_devlink hold the `sync_state()` of `mc_virt` (163d000) and `aggre2_noc` (1700000) forever (`sync_state() pending due to 1dfa000.crypto`). Every path therefore keeps its boot-time INT_MAX vote, and DDR, LLCC and all NoCs stay at maximum. The device DTS now disables the node. With that, `sync_state()` runs and the votes fall to what the consumers request: about 3.7 GB/s average and 5.4 GB/s peak on EBI, and 1.7 GB/s for MDP.
- **Not the hang.** The system hung both with all votes at maximum (every run before ml12e) and with real votes (ml12e: CPU 7, `0 ticks this GP`, no answer to the pseudo-NMI). So bandwidth starvation is refuted.
- **Still open.** `xm_sdc2`/`qhs_sdc2` carry no vote while idle. The SD controller only votes while it is active.
- **ml12e's victim.** CPU 7's last MMIO was the SDHCI command-register write that starts a CMD18 (multi-block read with ADMA), issued from Firefox's cache I/O thread.

**Next: CPU load alone.** Every root-shell test with little CPU load stayed clean, and every full desktop session hung. The llvmpipe desktop (ml12c), which loads all eight cores, hung fastest. The next test is an all-core CPU load from the root shell with no session and no I/O. A hang would point at CPU power delivery or limits (LMh/BCL), not at a peripheral.

**CPU load with a session (ml12e, 2026-12-19).** The test: eight shell busy-loops pinned one per CPU, started from the root shell. *Correction:* the run was not load alone. The user also logged in to the desktop and opened Firefox and GNOME Software, which updated over the network and from Flathub. Both runs therefore had a session, a GPU client, network and disk I/O on top of the busy-loops. The first clean control is the unattended counter run below, with only the GDM greeter up.
- **Run 1.** The tablet reset itself into Android within 1.5 to 4 minutes, with nothing on the console. Android's boot reason says only "reboot".
- **Run 2.** A monitor wrote every thermal zone and policy frequency to kmsg every 2 s. Gold and prime were held by thermal throttling at about 86 to 92 °C, with their frequencies moving all the time. Silver stayed at 1.8 GHz and about 78 °C. At about 265 s, CPUs 1 (silver) and 6 stopped. Neither answered the pseudo-NMI. Temperatures before the stall were steady, nowhere near a hardware trip. The rest of the system limped on for about 80 s and then died.
- **What this means.** Read with the correction above. It is not overheating, not a peripheral, and not the victim CPU's own DVFS: CPU 1's frequency never changed. Every frequency change on gold or prime also casts an L3 vote (`qcom_osm_l3_set`, EPSS perf state 0x320) and a DDR vote through the CPU OPP table. The L3 is shared by all CPUs, and an L3 transition that goes wrong would stall every CPU touching memory. That matches "lost on an ordinary memory access, no answer to the pseudo-NMI".
- **The osm-l3 driver is not the difference.** Its changes from 6.12 to 7.3 are structural (dynamic node ids, `lut_max_entries`); the register writes are the same.
- **Next: ml12f.** The `interconnects` property is removed from all eight CPU nodes, so no L3 or DDR votes are cast from cpufreq, under the same CPU load. Surviving well past 4 minutes would implicate those votes.

**The clean control: CPU load alone does not hang (ml12e, 2026-12-19).** `cnt.py` loaded all eight cores for 20 minutes, with only the GDM greeter up: no login, no browser, no package updates. Every counter rose at a steady rate to the end (silver about 540 increments per 2 s, gold and prime about 2,200 to 2,800), and nothing stalled. Every earlier hang under load had a session that downloaded or rendered at the same time, and those hangs came within 1.5 to 9 minutes. So CPU load alone is not enough. The automated rounds now add one ingredient at a time through `/root/autotest`: `net` (an endless download over Wi-Fi), then `disk`.

**User repro: camera in the browser (ml12e, 2026-12-20).** The user switched between the front and back cameras in the GNOME camera app. The first two switches gave bad greys, and after that both cameras showed corrupted images, but nothing hung. Back in Firefox, they restored every tab and opened a webcam test page. About 2.5 minutes earlier there had been a DPU `vblank timeout`, and just before the hang `crtc event 1 overflow` was logged repeatedly. Then the watchdog reported `hard LOCKUP on cpu 2`. For the first time the victim answered the pseudo-NMI:
- **Where CPU 2 was.** `pc` was in `tick_check_broadcast_expired`, called from `cpu_idle_poll` in `do_idle`.
- **Its interrupt state.** `pstate` had no DAIF bits set, and `pmr` was `0xe0`, which leaves interrupts open.

So CPU 2 was neither stuck nor masked. It was in the idle poll loop, which runs while this CPU's tick broadcast has expired, and it was waiting for the broadcast timer's IPI. That IPI never came, so its hrtimers stopped, and the watchdog called it a hard lockup.

This points at the tick broadcast path: the `arch_mem_timer` interrupt from the MMIO timer at 17c20000, which Linux 7.x serves through the new standalone `arm_arch_timer_mmio` driver, or the CPU that this interrupt is routed to. One wedged CPU that owns the broadcast interrupt would leave every idle CPU without its timer. That matches the recurring "timer wakeup didn't happen" and the several CPUs lost in each hang. The system froze completely within 45 s, and nothing more was logged.

ml11n (`cpuidle.off=1`) still hung, but there the victim did not answer the NMI. So the broadcast path may spread the hang rather than start it.

**Deep idle off: still hangs; the victim is stuck on a DPU register write (2026-12-20).** At runtime, every CPU was limited to WFI (`cpuidle/state1/disable`), which turns off the `cpu-sleep-*` states that stop the local timer. The user's camera and browser repro still hung, so the tick broadcast is not the cause.
- **The stuck CPU.** RCU named CPU 3 (`0 ticks`, not idle), and CPU 3 did not answer the NMI.
- **The ftrace record.** CPU 3's last event is an `rwmmio_write` with no `rwmmio_post_write`: `dpu_hw_setup_format_impl` writing `0x80000001` to SSPP offset `0x38`. It came about 21 s before the stall report, which is when the grace period began.
- **Reading.** A store that the CPU cannot retire means the path to the slave is backed up. Earlier last accesses hit other blocks (SDHCI, GPU, SMMU, IPCC). So the shared interconnect path may be what jams, not one peripheral.
- **Precursors.** Both hangs on 2026-12-20 came after the speaker amplifiers started (`Active_profile:music`) and after DPU errors (`vblank timeout`, `crtc event 1 overflow`).

**Camera unbound: inconclusive (2026-12-20).** `qcom-camss` was unbound at runtime while WirePlumber held `/dev/video*`. That oopsed CameraManager in `v4l2_ioctl` (use after free), and the oops used up the ftrace buffer. About 4 minutes later CPU 7 stalled and did not answer the NMI. The pen kept working at first, so the other CPUs limped on. The camera may not be needed for the hang, but the oops taints this run. The repeat should keep camss from loading at boot (`module_blacklist=qcom_camss`).

**ml12h: no camera at all, still hangs; the victim is stuck on an RPMh write (2026-12-20).** ml12h is the ml12e kernel with `module_blacklist=qcom_camss`, so camss never loaded. The user used the desktop normally, and it hung after about 3.5 minutes. The camera is ruled out.
- **The stuck CPU.** RCU named CPU 7. It had 22 ticks in this grace period and did not answer the NMI.
- **Its last events.** CPU 7 was running `sugov:7`, the schedutil kthread of the prime CPU's policy. Its last events were a completed `qcom_cpufreq_hw_target_index` write (index 7), then `rpmh_rsc_send_data` → `__tcs_buffer_write`.
- **The write that never completed.** It wrote `0x6fffffff` to a TCS `CMD_DATA` register, and no `rwmmio_post_write` followed. Read as a BCM command, `0x6fffffff` is commit + valid with vote_x = vote_y = 0x3fff: a bandwidth vote clamped to the maximum.
- **The earlier match.** ml12b hang1 also lost CPU 7 inside `sugov:7`, in the middle of a cpufreq step.
- **Reading.** A store to the apps RSC that never retires. One candidate is a write into a TCS that the RSC still treats as busy. ml12f (no CPU bandwidth votes) still hung, so other RPMh users (DPU, GPU, SDHCI, Wi-Fi votes) may reach the same state.
- **Next: ml12i.** It adds `rpmh:*` trace events, `trace_buf_size=128K` and `u_serial.console_buf_kb=16384`, so that each TCS's send and `tx_done` history leads up to the stuck write.

**ml12i to ml12k: a lost console, then a full trace (2026-12-20).**
- **ml12i lost its hang.** `u_serial.console_buf_kb=16384` asked kmalloc for 16 MiB, beyond its 4 MiB limit, so the console never registered. The u_serial patch now allocates the FIFO with `kvmalloc`.
- **ml12j froze completely.** The user woke the screen from blank and opened a page in Firefox. 28 s later `frame done timeout` was logged, and then nothing: no stall report, and the hardware watchdog did not reset the tablet (a bite presumably goes through TZ, which cannot run then).
- **A caveat for ml12h to ml12k.** `module_blacklist=qcom_camss` leaves sync_state pending for 163d000, 1740000, 1500000 and 9100000, which wait on camss. Their nodes keep INT_MAX votes, so every MC0 (DDR, BCM `0x50000`) vote is clamped to the maximum `0x6fffffff`. The maxed MC0 write seen in ml12h follows from this. ml12e hung with real votes, so this is not the cause.

**ml12k: full trace of all eight CPUs (2026-12-20).** The user opened bilibili in Firefox.
- **The stuck CPUs.** RCU named CPUs 3 and 7, and neither answered the NMI. Both stopped within 17 ms of each other, at about 190.55 s.
- **Their last events.** CPU 3's last event was a GPU `fenced_write`; its fence-status read completed (0). CPU 7's last event was `sugov:7` reading the LMh throttle register, which also completed. Neither has an unfinished MMIO.
- **The other CPUs.** They kept working for another 40 s, including RPMh sends to MC0, SH0 and others through TCS 0. So the RSC and the buses were fine.

A CPU that never answers a pseudo-NMI and has no MMIO in flight is probably not running at EL1. The likely place is EL2 (the Qualcomm hypervisor), on a stage-2 fault: a touch of memory that the hypervisor or firmware protects. That explains the pattern seen so far:
- **Random victims.** Any CPU that gets such a page can be caught.
- **Memory pressure matters.** Firefox, Flathub and bilibili trigger it, and pure CPU load (no allocation) never does.
- **Some hangs are total.** They take out every reporter.

Comparing with Android's live DT found two reserved regions missing from ours, both in what Linux treats as free RAM: `res_xbl_uefi_log` (0x80880000, 80 KiB) and `boot_log` (0xb0000000, 512 KiB).

**Next: ml12l.** It is the ml12k kernel and cmdline, with a DTB that adds both regions as `no-map`.

**ml12l: the reserved regions do not fix it (2026-12-20).** The user played a video on bilibili. The first frames were fine, and then it hung.
- **The order of events.** First the buddy watchdog reported `hard LOCKUP on cpu 0`: CPU 0 was in `cpu_idle_poll`, waiting for a tick broadcast. Then RCU named CPU 7, which did not answer the NMI.
- **CPU 7's last events.** It was coming out of a power-collapse idle state: CPU_PM_EXIT → `gic_cpu_pm_notifier` → `gic_cpu_sys_reg_init`. Its last event is a completed read of `GICD_CTLR` (`0x12`). The ICC system-register writes come next, and those are not traced.
- **The broadcast link.** CPU 0's wait is the same broadcast wait seen in the first camera hang. A dead CPU 7 that owns the broadcast interrupt would leave the idle CPUs without their timers.
- **Automatic restart.** `tb-debug-hangwatch` restarted the tablet into Android.

**The victims so far, by kind:**
- **(a) A store that never retires:** the DPU SSPP write (idle states off) and the RSC TCS `CMD_DATA` write (ml12h).
- **(b) A CPU that stops with no MMIO in flight and never answers the NMI:** after `sugov:7` and a GPU fenced write (ml12k), and in the GIC CPU-interface re-init after idle (ml12l).

Both kinds fit a CPU that cannot finish a memory-system transaction (a store, a barrier, a GIC stream access). Every load that triggers it is bursty (browser, video, store). Steady all-core load for 20 minutes never did, and neither did a fixed low clock without cpufreq (ml12f); only bursty load has. So power delivery is now a suspect: load steps on the CPU rails (di/dt droop).

**Next: a frequency cap at runtime.** The ml12l image again, with every policy's `scaling_max_freq` lowered. This gives more voltage margin and smaller load steps.

**Frequency cap: still hangs, CPU 7 dies at the same spot (2026-12-20).** The image was ml12l, with all policies capped at runtime to about 60 % of each frequency table: silver 1171 MHz, gold 1670 MHz, prime 2074 MHz. The user played a bilibili video, and it hung.
- **Where CPU 7 stopped.** Its last traced event was again the `GICD_CTLR` read in `gic_cpu_sys_reg_init`, on CPU_PM_EXIT after a power collapse. Twice in a row, the same instruction window.
- **Power delivery.** The cap makes a voltage droop unlikely.
- **The audio timing.** In both ml12l runs, the speaker amplifiers started twice about 30 s apart (`Active_profile:music`: 775.7/806.4 s and 167.7/197.5 s), and CPU 7 stopped about 8 s after the second start. Earlier hangs also followed amplifier starts.

**Next: ml12m.** The ml12l DTB, with `module_blacklist=qcom_camss,snd_soc_sm8250`, so there is no sound card and no AFE port ever starts. The test plays the same video, muted.

**ml12m: no sound card, still hangs (2026-12-20).** The image had no `snd_soc_sm8250`, so no AFE port ever started. The user pressed Firefox's local translation button on a web page, and it hung about 80 s after boot.
- **What was reported.** Only `hard LOCKUP on cpu 0`, with CPU 0 again in `cpu_idle_poll` waiting for a tick broadcast. The system died before an RCU report, and only `tb-debug-hangwatch@0` logged.
- **Audio.** Ruled out.
- **The idle-state DT.** The 6.12 and 7.3 `sm8250.dtsi` idle states and domain idle states are identical (labels only), so that is not a 7.3 regression in the DT.

What has been ruled out so far: camera, audio, GPU, temperature, power-delivery margin (frequency cap), deep idle (it hung with idle states off), DVFS and bandwidth votes, and the two missing reserved regions. Every hang so far had network traffic or a desktop session; none of the offline runs hung (the camera app, the 20-minute CPU load, the greeter idle). Wi-Fi is ath11k on PCIe0. A stuck PCIe transaction can back up the NoC behind it, which would fit victims stuck on random slaves. ml12b hang1 showed `dw_pcie_read_dbi` in hard-IRQ context just before the end.

**Bursty load without network, then with Wi-Fi (2026-12-20).** `burst.py` gives every CPU random 2 to 50 ms busy bursts and 2 to 80 ms sleeps, with 1 to 16 MiB `mmap`/touch/`munmap` churn. With Wi-Fi off it ran 5.5 minutes clean. With Wi-Fi on and an endless download (about 9 MB/s) it ran another 1.5 minutes clean. Then the user opened Firefox, switched quickly between several bilibili videos and went to Zhihu, and it hung at once.
- **The only line.** `dpu_encoder_frame_done_timeout` (enc35), then total silence, just as in ml12j.
- **What this rules out.** The network, and CPU and memory churn as such. The trigger is display activity.

**Android's idle use (read-only, 2026-12-20).** The stock cmdline has `lpm_levels.sleep_disabled=1`, but that only covers boot: after boot `sleep_disabled` is `N`, and CPU 7's C1 (power collapse) usage was already 106. So Android power-collapses the CPUs too.

**The suspect: DPU virtual planes, on by default in 7.3.** `dpu_use_virtual_planes = true` in `dpu_kms.c`; 6.12 has no such option. With virtual planes, SSPPs are assigned to planes on every commit, and one SSPP can serve two planes (multirect). The stuck write in the idle-off round was in `dpu_hw_sspp_setup_multirect`/`dpu_hw_setup_format_impl`. Quick video switching in Firefox reconfigures planes all the time. A bad SSPP setup could wedge the MDP fetch, and the MDP's AXI master could then back up the memory path for everyone.

**Next: ml12n.** The ml12m image with `msm.dpu_use_virtual_planes=0`. It was accepted (no "unknown parameter"), and the DRM state shows the fixed mapping `plane-0 → sspp_0`.

**A separate defect, fixed on 2026-12-23 with patch 0026: the SD card did not survive system suspend (2026-12-20).** In the first ml12n boot the tablet entered s2idle at 220 s (from the greeter). On resume:
- **Touch.** `nvt_pm_resume` failed (-1).
- **The SD card.** `mmc0: error -84 doing runtime resume`, then `card aaaa removed`. The root btrfs lost its device, and the system went black and unresponsive.

So re-initialising the SD card after suspend fails with a CRC/tuning error. Until the fix, hang tests masked `sleep.target` and `suspend.target` on the card (debug only).

Cause found by static analysis (2026-12-23): the BayHub BH201 SD redriver between the SoC and the slot has its power enable on GPIO 75, and our DT held it high for good (`sd-pwr-hog`).

- System suspend always ends in `mmc_power_off()`: L9C and L6C go off, so the card starts again at 3 V and 400 kHz. The redriver was never reset and probably still is in its 1.8 V SDR104 mode.
- The first init after boot meets a fresh redriver, so it works. Host runtime PM only gates clocks and never cuts card power, so that it works all day says nothing about this path.
- BayHub's own driver lowers this GPIO on every bus power off, raises it on every power on and waits 100 ms. Patch 0026 does the same with the `redriver-power-gpios` support that was already in the driver but not used by the DT.
- Other candidates before the test: SDHC2 registers lost in a CX collapse (about 10 %; downstream restores them, mainline does not), supply timing (8 %), pads or CDR (7 %).
- `nvt_pm_resume failed (-1)` has a separate cause: msm turns the panel on only in `.complete`, after every `.resume`, so the in-cell touch chip is still in reset. Patch 0027 leaves the restart to the panel follower.

Result with image `sd1` (0026 and 0027), `tools/sd-suspend-test.sh` and one `systemctl suspend`:

- 8 of 8 suspends slept the full time (6 of 12 s, one of 60 s, one of about 20 s), and after each one the root on the card was read uncached and written, or used normally. No `-84`, no card removal, no btrfs error.
- `failed to resume: error -1` is gone; the touch firmware loads when the panel comes back. **Not checked: a finger on the screen after a resume.**
- The RTC alarm wakes the tablet from s2idle. Wi-Fi is back after 10 to 30 s, the relay after up to 2 minutes, so a short silence after a resume is not a hang.
- **What this does not prove:** the old behaviour was not measured again on the same day as a control, and how the redriver behaves inside is still inferred. Sleeps of hours and the power use while asleep are not tested.

**Virtual planes cannot be turned off on this panel (ml12n, 2026-12-19).** With `msm.dpu_use_virtual_planes=0`, every gnome-shell page flip failed with `drmModeAtomicCommit: E2BIG`, and the session stayed black. The panel is 2944 pixels wide, beyond one layer mixer (2560), so the CRTC uses two mixers. A full-screen plane then needs one pipe per half. The fixed mapping can only do that with parallel multirect on one SSPP, which the buffers in use do not allow, so the commit fails. Virtual planes give each half its own SSPP.

**What Android's SDE does (live DT, read-only):**
- **Line widths.** `qcom,sde-sspp-linewidth = 4096`, `qcom,sde-mixer-linewidth = 2560`, `qcom,sde-dsc-linewidth = 2048`.
- **Pipes.** Source split is on, and multirect ("smart DMA") is `smart_dma_v2p5`.
- **Mixers.** 11 blend stages.

Android also splits each layer across two pipes, so the two-pipe layout is not the difference. The suspect is how 7.3 shares SSPPs: multirect parallel (both halves on one SSPP) and multirect shared (two planes on one SSPP).

**Next: ml12o.** It adds a debug-only parameter, `msm.dpu_no_multirect=1` (`dpu_plane.c`), which makes both multirect paths decline. Every half-plane then gets its own SSPP; sm8250 has 8. Everything else is as in ml12m.

**ml12o result: multirect is not the cause.** Every half-plane had its own SSPP (`multirect_mode=none`, `solo` in `dri/0/state`), and the session still froze. The user opened Firefox, switched a few bilibili videos and opened Zhihu, without pressing translate. About 50 s after the console marker, the first sign was `vblank timeout` / `wait for commit done returned -110` twice. Within the same second the console went silent and the serial root shell stopped answering. There was no lockup or stall message, so hangwatch never fired, and the user power-cycled.

Most earlier rounds died the same way (ml12j/ml12k/burst round): a DPU frame-done or vblank timeout first, then the whole machine. The display engine stops finishing frames before the CPUs die, which points at the MDP fetch stuck on the bus, not at SSPP allocation. The debug parameter was dropped from the source.

**Android runs the panel at 144 Hz** (`dumpsys display`: renderFrameRate 144, modes 30/60/120/144). The stock mode strings are `2944x1840x{30,60,120,144}x375888vid`: one DSI pixel clock for all modes, the same design as our panel driver. Our driver marks 120 Hz preferred.

**Next: ml12m with the DPU core clock and MDP bandwidth pinned at maximum** (`dri/0/core_perf`, `perf_mode` fixed) before the user logs in. No rebuild needed. If the freeze goes away, the fix belongs in the DPU core-perf calculation for this 2944x1840 dual-DSI DSC mode (clock/bandwidth too low or lowered too early). Then compare with the stock `qcom,sde-*` clock and bandwidth limits.

**ml12m-perf: froze at 85 s, before the clock/bandwidth pin was applied.** The first sign was again two `vblank timeout` / `-110` pairs, then silence. The only command in flight was a `find` over the `dri` debugfs directories, which reads no files. Earlier rounds froze without any command, so it is very unlikely to be the trigger, but it is recorded. Several rounds now die right after the user logs in. That is when gnome-shell applies the user's monitor configuration, possibly including a 120 → 144 Hz switch, which our panel driver does seamlessly by changing the horizontal front porch. Next round: hold at the greeter, read the session's `monitors.xml` rate, pin `core_perf`, then log in.

**ml12m-perf2: pinning bandwidth does not help, and the display engine keeps running.** The DPU core clock was already at its 460 MHz maximum at the greeter. `core_perf` was set to fixed mode (clock 460 MHz, ab 13.7 GB/s, ib 16.6 GB/s, bandwidth release off) before login. The greeter runs the preferred 120 Hz mode, while the user's `monitors.xml` asks for 144.151 Hz, so every login switches 120 → 144 Hz.

Timeline after the console marker:
- **186 s:** the user logs in (`rfkill` input handler toggles).
- **231 s:** `crtc91 event 1 overflow` starts and continues for at least 20 s (50 printed, hundreds suppressed).
- **After that:** silence, and the tablet reset to Android.

Event 1 is frame done. The hardware keeps raising frame-done interrupts at a normal rate, but the frame-event work never runs, so the event pool runs out. Here the display engine is alive while kernel work stops, which matches the full ftrace of ml12k and ml12l: one or two CPUs stop dead (no MMIO in flight, no NMI answer) while the others keep running for tens of seconds. The vblank timeouts in other rounds fit the same picture: the waiter's wakeup never runs. Display bandwidth and clock are ruled out. Next: keep the session at 120 Hz to test the refresh switch.

**ml12m-120: the refresh switch is not the cause; CPU 7 again.** The user's `monitors.xml` rate was changed to 120 Hz (backup kept beside it), so the login did no refresh change.

Timeline after the console marker:
- **~98 s:** the user logs in.
- **142 s and 147 s:** two vblank-timeout pairs.
- **~170 s:** RCU stall on **CPU 7**, which does not answer the NMI. The RCU grace-period kthread is starved on CPU 3 (its backtrace answers, in `sched_clock`).

CPU 7 (the prime core, alone in its cluster) is now the CPU that dies in most rounds with a usable trace (ml12h, ml12k, ml12l, ml12l-cap, ml12m-120). Next: take CPU 7 offline at runtime before login. If the freeze goes away, the fault is in CPU 7's own power/idle/frequency path.

**ml12m-nocpu7: CPU 7 is not the cause.** CPU 7 was taken offline at runtime (`psci: CPU7 killed`). The user restored their Firefox tabs and switched tabs rapidly with Ctrl+Tab, which froze the tablet at once. Nothing reached the console after the marker. Rapid Ctrl+Tab in Firefox is the fastest repro so far.

**ml12m-gpuon: GPU runtime PM is not the cause, and the SMMU shows up.** `3d00000.gpu` and `3d6a000.gmu` were held active with `power/control=on`. Ctrl+Tab froze it again. This time the RCU stall dump fired: CPU 1 stalled, and the grace-period kthread was starved on CPU 3. Neither CPU answered the NMI.

The ftrace buffer was dumped, and every CPU's last event was a completed access (`pa.py`):

| CPU | Last event | Time |
|---|---|---|
| 1, 3, 4, 5 | `qcom_smmu_tlb_sync` (write TLBSYNC, poll TLBSTATUS until 0) | 117.2–117.5 s |
| 2 | GPU `fenced_write` | 117.4 s |
| 6 | `a6xx_gpu_busy` (devfreq) | 117.4 s |
| 7 | `sugov`, RPMh/L3 | 118.1 s |
| 0 | DPU interrupts | until 138 s |

So seven of eight CPUs went quiet within one second, and four of them had just synced TLBs. The two context banks synced sit at offsets 0x887f0 and 0x907f0 of one ioremap. That matches the apps SMMU (0x15000000, 1 MiB, context banks from +0x80000) as context banks 8 and 16, to be confirmed with `/proc/vmallocinfo`. There were no SMMU fault messages.

Rapid tab switching maps and unmaps many buffers, and each unmap syncs the TLB. New lead: an apps SMMU TLB invalidation stalls a client (display fetch) or the bus while the display is scanning out, and CPUs then die on their next access. Next: identify which devices own context banks 8 and 16, then compare with how the stock kernel configures the apps SMMU.

**The SMMU context bank synced before the freeze is the SD card's.** The test was run at the greeter with a 4 MiB trace buffer while writing 8 MiB with `O_DIRECT` to the SD-card root. That caused 6154 TLB syncs at the same address as in the gpuon freeze (`…835887f0`, apps SMMU CB 8), all from `arm_smmu_tlb_inv_range_s1`: one sync per 4 KiB page, because the DMA domain is strict. So the syncs on CPUs 1/3/4/5 before the gpuon freeze were ordinary root-filesystem I/O (restoring Firefox tabs reads and writes a lot). They show that storage I/O was heavy when the CPUs stopped, not that the SMMU wedged the bus. The lead is downgraded: the common pattern stays "most CPUs go quiet within about a second, after a completed access, without answering the NMI", with the display, GPU and storage all busy.

**ml12p (`llcc` disabled in DT): LLCC is not the cause.** The LLCC driver bound no device, so neither the GPU nor anything else used system cache slices. The user logged in at ~400 s and switched tabs with Ctrl+Tab. At ~468 s, CPUs 3–7 went quiet within 60 ms. CPU 4's RCU stall was reported at 489 s, and CPU 4 did not answer the NMI.

Last completed access per CPU (`pa.py`):

| CPU | Last completed access |
|---|---|
| 3 | SMMU TLB sync (another SMMU, `…338d7f0`) |
| 4 | `a6xx_gpu_busy` (GPU devfreq) |
| 5 | GPU `fenced_write` |
| 6, 7 | SD card command writes (`sdhci_send_command`) |

**GPU register access appears in every trace with data** (ml12k, gpuon, ml12p). Next, ml12q: `gpu@3d00000` and `gmu@3d6a000` disabled in DT, so GNOME and Firefox render on the CPU. If Ctrl+Tab no longer freezes, the GPU (or its bus traffic) is the trigger.

**ml12q (GPU and GMU disabled in DT): the GPU is not the cause.** There was no `3d00000.gpu` device, and gnome-shell rendered on the CPU. The user logged in at ~160 s and switched tabs with Ctrl+Tab. At 189.5 s came `enc35 frame done timeout`, then total silence: no RCU report, no shell.

Every freeze so far has had both the DSI panel scanning out (the display errors come first) and heavy root-filesystem I/O on the SD card (restoring Firefox tabs; SD commands and SD-domain TLB syncs in the traces). The unattended runs that never froze (cnt.py, burst.py) did little disk I/O. Next, unattended at the greeter: sustained SD read/write stress with no user session.

**Unattended SD stress (ml12m, greeter only): no freeze.** Six minutes of 256 MiB `O_DIRECT` write/read loops plus small-file reads with cache drops ran clean. So did eight minutes of `kmscube -A` (GPU rendering, atomic page flips) with the same SD stress. Heavy storage I/O alone and plain page flipping do not freeze the tablet.

**`planestorm` and a DPU bandwidth-check bug (2026-12-19).**

*Method.* `planestorm` is a Rust tool: static musl, raw DRM ioctls, source under `tools/planestorm/`. It churns planes the way rapid tab switching does. Usage: stop gdm, then run `planestorm [seconds] [max_overlays]`.

Each frame it:
- allocates fresh dumb buffers;
- enables a random set of planes, some scaled, sized up to the mixer width and beyond;
- commits non-blocking;
- frees the previous frame's buffers.

Fills are fixed dark grey (`0x202020` primary, `0x282828` overlays), so the panel does not flash.

*Symptom.* After about 40 frames, every commit failed with `-E2BIG`:

    dpu_core_perf_crtc_check: exceeds bandwidth: 16872452kb > 16600000kb

The number stayed the same whatever the frame held. Even a primary-only modeset was rejected. `drm.debug=0x10` on one primary-only frame showed:

    dpu_core_perf_crtc_check: crtc=91 clk_rate=760435200 core_ib=800000 core_ab=3476276
    dpu_core_perf_aggregate:  crtc=91 bw=16872451200

That frame needs 3.48 GB/s: 2944 × 2050 × 120 Hz × 4 B × 1.2 (the inefficiency factor). The check compared 16.87 GB/s against the 16.6 GB/s limit (`max_bw_high`).

*Cause.* The DPU perf code reads the previous frame's numbers in three places (`drivers/gpu/drm/msm/disp/dpu1/`; mainline master has all three):

1. **Plane numbers are computed too late.** `plane_fetch_bw` and `plane_clk` are filled only in `dpu_plane_sspp_atomic_update()` (`dpu_plane.c`), which runs at commit time. During `atomic_check` the new plane state holds the values copied from that plane's last commit. A newly enabled plane counts as 0, and a resized plane counts at its old size.
2. **Clock uses committed planes.** `_dpu_core_perf_calc_clk()` (`dpu_core_perf.c`) walks `drm_atomic_crtc_for_each_plane(plane, crtc)`, the planes currently on the CRTC, and reads `plane->state`, which is the committed state.
3. **The limit check sums committed CRTC states.** `dpu_core_perf_crtc_check()` writes the new frame's needs into the new CRTC state. But `dpu_core_perf_aggregate()` sums `tmp_crtc->state`, the committed state, which during check is the previous frame. The `-E2BIG` decision is therefore made on the previous frame.

*Effects.*
- A frame above the bus limit passes whenever the previous frame was small, and gets committed. `planestorm`'s frame ~40 did exactly this.
- From then on every commit is checked against that committed over-limit frame and fails with `-E2BIG`, even a modeset to the primary plane alone. The screen freezes. Restarting gdm could not draw a frame either; only a reboot recovered.
- Bus votes (`core_ab`/`core_ib`) and the core clock are one frame late. On a frame that grows, the hardware fetches more than was voted for until the next commit. This was not observed directly here (ml12m-perf2 pinned the votes and still hung).
- The `-E2BIG` with `dpu_use_virtual_planes=0` (ml12n) went through the same check.

*Not proven.* Whether this causes the whole-system hang is not shown. The over-limit frame that `planestorm` committed did not hang the hardware, and the system stayed responsive over serial. The system hang has no `exceeds bandwidth` line before it. This bug explains display freezes, not CPU stalls.

*Also seen, not fixed.* `dpu_crtc_atomic_check()` calls `atomic_inc(&bandwidth_ref)` before `dpu_core_perf_crtc_check()`, including for checks that then fail or are TEST_ONLY. The matching decrement is on frame-done and disable, so references may leak. This needs reading before any change.

*Upstream.* A search reported a commit "drm/msm/dpu: compute the CRTC bandwidth from the state being checked" (480ba24). Master as fetched on 2026-12-19 still reads `tmp_crtc->state` in the aggregate, and still computes the plane numbers only at update time.

*Fix (in tree, to be exported as one patch):*
- `dpu_plane_calc_perf(plane_state, mode)` computes `plane_fetch_bw` and `plane_clk` from the pipe configuration. `dpu_crtc_atomic_check()` calls it for each new plane state on the CRTC after the planes are assigned. `dpu_plane_sspp_atomic_update()` no longer computes them.
- `_dpu_core_perf_calc_clk()` walks the planes of the CRTC state being checked (`drm_atomic_crtc_state_for_each_plane_state`).
- `dpu_core_perf_aggregate()` takes the atomic commit. During check, each CRTC contributes its new state if it is in the commit and its committed state otherwise. The bus-vote path passes `NULL`, because after the swap the committed states are the new ones.

*Verified on ml12r (2026-12-20).* `planestorm 60 6` ran with gdm stopped:
- 932 frames were committed and 242 were rejected.
- Rejection values vary with the frame, for example `20094855kb` and `17623440kb` against 16600000kb. They were no longer one stuck number.
- Commits kept passing after each rejection, so `-E2BIG` no longer sticks.
- No vblank or frame-done timeouts were logged.
- gdm drew normally when restarted afterwards.

Next: repeat the Firefox Ctrl+Tab test on ml12r.

*ml12r Ctrl+Tab (2026-12-20): still hangs, so this bug is not the hang.* The user restored Firefox tabs and held Ctrl+Tab. The logged sequence was:
- after boot, `planestorm` rejections only, each a real per-frame value;
- nearly 4 minutes with no display errors;
- 345.40 s: `vblank timeout` and `wait for commit done returned -110`, twice;
- 346.10 s: `enc35 frame done timeout`.

Nothing more was printed after that. The serial root shell stopped answering, and no `exceeds bandwidth` line came before the hang. The hang pattern is unchanged: the video interface stops delivering vblank, then the whole SoC wedges. The perf fix stays in the series because it fixes real display freezes, but the hang must be looked for elsewhere in the display path.

*Rail levels: mainline lets MX sit below MMCX; Android never does (2026-12-20).* RPMh levels: 64 LOW_SVS, 128 SVS, 192 SVS_L1, 256 NOM.

Android, awake at the home screen, from `/sys/class/regulator`:
- MX (`pm8150a_s3_level`) = 256;
- CX (`pm8150_s3_level`) = 256;
- MMCX (`pm8150a_s4_level`) = 256.

Android gives MMCX's level regulator an MX supply, `pm8150a_s3_mmcx_sup_level`. That supply follows MMCX (also 256), so MX ≥ MMCX always holds.

Mainline ml12r3, from `/sys/kernel/debug/pm_genpd/*/perf_state`, read both at the login screen and while the user was switching Firefox tabs:
- MX = 192;
- CX = 192;
- MMCX = 256.

In `drivers/pmdomain/qcom/rpmhpd.c`, SM8250 gives CX an MX parent (`cx_w_mx_parent`), but plain `mmcx` has no parent. Nothing keeps MX up when the display raises MMCX, so the memories of the MMCX logic run one level under their logic. That fits a hang that needs display load and wedges the SoC with no software trace.

ml12r3, Firefox tab switching by the user, hung at about 119 s. CPU 6 stalled; the last traced events were:
- CPU 6, 119.009 s: a DPU commit worker reading the CTL flush register. The read completed.
- CPU 5, 119.039 s: GPU `fenced_write`.
- CPU 3, 119.037 s: an SDHCI command.
- CPU 2, 119.118 s: an SMMU TLB sync.
- CPU 0, 140.025 s: `rwmmio_read` from `dpu_core_irq` with **no matching post_read**. A read of a DPU register in the DPU interrupt handler never returned.

So the MDSS register space itself stops answering. That is what a CPU sees when the block it is reading has lost its clock or a usable voltage. It fits MX being below MMCX.

Fix under test (ml12s): add `mmcx_w_mx_parent`/`mmcx_ao_w_mx_parent` and use them for SM8250, so genpd raises MX to at least the MMCX level.

*ml12s (MMCX gets an MX parent): still hangs.* The fix took effect: `mx/sub_domains` lists `cx` and `mmcx`, and MX = MMCX = 256 at the desktop. The user held Ctrl+Tab for over a minute, and the hang came at about 117 s. The first sign was `crtc91 event 1 overflow`: frame events were still arriving but nobody consumed them. CPUs 6 and 2 did not answer the NMI backtrace. Their last traced events:
- CPU 6, 116.617 s: GPU `fenced_write`, which completed;
- CPU 2, 116.683 s: `a6xx_hfi_send_msg` waiting for the GMU's reply interrupt.

Other CPUs were in DPU flush reads, SMMU syncs and SDHCI. Wi-Fi (ath11k over PCIe) kept working after the hang (CPU 0 at 137 s), so PCIe is not wedged. MX ≥ MMCX stays in the series as a correctness fix, but it does not cure the hang.

Next, ml12t: rule out voltage entirely. The DT pins CX and MMCX at TURBO (`required-opps` on gcc → CX, and on dispcc → MMCX), and MX follows through the parents.

*ml12t (CX and MMCX pinned at TURBO in the DT): hung about 1 minute after boot.* The last kernel line came at 62 s, after the user logged in. Nothing followed: no RCU stall, no hangwatch. It was a silent hang like ml12q and ml12m-nocpu7. My read of the rail levels did not run in time, so the TURBO pin is not confirmed at run time. Still, raising the rails did not prevent the hang; at best it came sooner. Together with ml12s, an undervoltage on MX, CX or MMCX is unlikely to be the cause. Side effect of the DT change: `gcc` now reports `sync_state() pending due to 3d6a000.gmu`.

*Automated repro works: hang in 9 s (ml12s2, 2026-12-20).* Setup: 18 tabs opened from recent history through Marionette, then `fftabs.py cycle 180 25`. The cycle started at 557.26 s and `event 1 overflow` appeared at 565.87 s. CPU 1 stalled and did not answer the NMI.

Its last traced event, at 558.417 s, was the SDHCI command-register write in `sdhci_send_command`, from Firefox's StreamTrans (cache I/O) thread. The write completed. CPUs 4 and 6 also last traced SDHCI command writes at 558.45–558.50 s. CPU 3's last event was an SMMU sync. CPUs 0, 2 and 5 kept running until the dump at 589 s, in GMU stop, ath11k and DPU flush.

Across all traced hangs, the stuck CPU's last MMIO access had completed. It then never ran another traced access and never took the pseudo-NMI. Which driver it was in varies: GPU fenced write, GMU HFI, DPU, SDHCI. That pattern points at the CPU sitting in a higher exception level (EL2 hypervisor or EL3 firmware, e.g. an SCM/PSCI call or a trapped access), or stalled on a non-MMIO memory access. Linux cannot see either.

Next, ml12u: read each CPU's program counter from outside, with the CoreSight CPU debug block. EDPCSR keeps working when the core is wedged. The DT adds `arm,coresight-cpu-debug` nodes at `0x7n10000`, one per core, following the stock layout of CTI at `0x7n20000` and ETM at `0x7n40000`. Each node carries `arm,primecell-periphid` so the generic AMBA ID matches, and uses `apb_pclk` from AOSS QMP. The cmdline adds `coresight_cpu_debug.enable=1`, and hangwatch panics instead of resetting, so the panic notifier prints every CPU's PC.

*ml12u (CoreSight CPU debug nodes, function_graph on PSCI and SCM entry points, fully automatic): silent hang within 90 s.*

Setup:
- gdm autologin for the test user; the original is in `/etc/gdm/custom.conf.tb-bak`. **Restore it after testing.**
- Firefox started with `--marionette`, 17 history tabs, `fftabs.py cycle 300 25`.
- The trace filter: `psci_cpu_suspend_enter`, `psci_enter_domain_idle_state`, `__scm_smc_call`, `qcom_scm_call`, `qcom_scm_call_atomic`, `qcom_scm_io_readl`, `qcom_scm_io_writel`, plus the rwmmio events.

Results:
- The cpu-debug nodes probed at `0x7n10000`, but every core reports "sample-based profiling isn't implemented". On these ARMv8.2 cores (A55/A77) PC sampling is in the PMU (PMPCSR, FEAT_PCSRv8p2), not in EDPCSR, and `coresight-cpu-debug` cannot use it. Getting the PC of a stuck core would need a PMPCSR reader at `0x7n30000`.
- The hang was completely silent. The console (USB gadget serial) printed nothing after the start marker: no RCU stall, no dump, no hangwatch, and no reset by the hardware watchdog either.

*PMPCSR reader, `tools/pcsample` (2026-12-20): blocked by debug authentication.*
- `tools/pcsample` is an out-of-tree module. It maps each core's PMU page (`0x7n30000`), unlocks it through PMLAR, and reads PMPCSR, PMCID1SR, PMVIDSR and EDPRSR. It exports `/sys/kernel/debug/pcsample` and prints three rounds from a panic notifier. The module must be signed with the build's `certs/signing_key.pem`, or insmod fails with "Key was rejected by service".
- All eight cores report PMDEVID = 1 (PC sampling present). But every PMPCSR read is all-ones, also on a core spinning in `yes` with cpuidle disabled.
- EDPRSR reads `0x28b` or `0x281`: EDAD (bit 7) and EPMAD (bit 9) are set. The production fuses disable external debug and external PMU access, so PC sampling from outside the core is not available on this device. CTI halt needs the same authentication. This approach is closed; the stuck CPU must be located from in-kernel traces instead.

*Faster serial shell, `tools/tb.py`.*
- `tb.py sh "cmd" [timeout]` sends one command over the USB gadget serial console with a unique end marker and returns the output, in about 0.7 s per round trip. It retries once (Ctrl-C, resend) if no marker comes back.
- `tb.py push LOCAL REMOTE [mode]` sends a file as one gzip+base64 here-doc and checks sha256; a 40 KB module takes about 1 s. `tb.py run script.sh` runs a local script. This replaces hand-quoted nested commands, which had left the shell at a `>` continuation prompt.
- Pitfall: root's `mv` is aliased to `mv -i` and waits on a prompt; the tool uses `command mv -f`.
- Pitfall: building one module target (`M=` or a single `.ko`) leaves `modules.order` incomplete, and the next `modules_install` fails. Run a full `Image modules` build before packing.

*ml12u2 round r1 (2026-12-20, automated): RCU stall on CPU 5 after 20 s of tab cycling.*
- The stall line is `5-...0`. The trailing `0` means the RCU irq_work sent to CPU 5 never ran, so CPU 5 is stuck with interrupts masked. The pseudo-NMI backtrace did not arrive either.
- CPU 5's last traced access is an SDHCI command write (offset `0x0e`, value `0x193a`, CMD25 multi-block write), and the write completed. ml12s2 ended the same way on CPU 1. That makes two of the last three stuck CPUs ending right after an SDHCI register write.
- The other CPUs kept running: PCIe/ath11k, GPU devfreq, SMMU TLB sync and RPMh all completed.
- Working hypothesis: a register write that the bus rejects (for example to a block whose clock or config-NoC path is off) raises an asynchronous external abort. On Qualcomm parts SError is routed to EL3, and if the secure monitor does not return, the core is lost with no Linux output. This fits the varied last drivers (GPU, GMU, DPU, SDHCI). It would also fit the watchdog not resetting, since the bite is handled by the same secure side. Not yet proven.

*ml12u3/ml12u4 (2026-12-20): two silent hangs, and the hardware watchdog does not fire.*
- ml12u3 hung less than a minute after tab cycling began, with no console output at all.
- ml12u4: systemd was set to `RuntimeWatchdogSec=15s` (in `/etc/systemd/system.conf.d/tb-wdt.conf`; the journal confirms "hardware timeout of 15s"). The hang came within 30 ms of the start marker. The only output was `vblank timeout` / `wait for commit done returned -110`. After more than two minutes there was still no reset.
- So in a whole-system hang the qcom_wdt bite does not reset the SoC. The bite is serviced by the secure side, so this is consistent with the secure world or the bus it uses being wedged too. The ml12u2 r1 hang did reset on its own, but only minutes later, so that reset was probably not this watchdog either.
- Logs are not lost by a reset: the console streams over USB serial to the workstation as it is printed.
- Workstation helpers in `tablet-sd-rescue/`: `tbready.sh` polls the serial shell every 3 s until the GNOME session is up, and `tbwatch.sh` logs when the console goes quiet and when it comes back.

*ml12u5 (2026-12-20): silent hang with battery logging; battery ruled out.*
- A `tb-bat` unit wrote the mm8013 gauge's capacity, voltage and current to kmsg every 0.5 s.
- The system hung about 25 s into tab cycling, with no console output. At the last sample the battery was at 68 % and 3.927 V and charging. The lowest voltage during the load burst at Firefox start was 3.872 V.
- So a low battery is not the cause: the hang happens with a healthy, charging battery. A sub-millisecond droop cannot be excluded at this sampling rate, but the PMIC would then normally log a reset reason.
- Pitfall: after a workstation reboot, `conlog.py` (the console logger) and `tbwatch.sh` are not running and `/tmp` is empty. Restart both before testing, and keep run scripts in `tablet-sd-rescue/` (for example `ffrun.sh`), not in `/tmp`.

*ml12u6 (2026-12-20): event stream to the console; the last event before a silent hang is a max DDR vote.*
- Method: `trace_pipe` is copied to `/dev/kmsg` by a SCHED_FIFO `sed` (unit `tb-evpipe`), so events reach the serial console live and survive a hang without a dump. `tracepoint_printk` cannot be switched on at runtime without the `tp_printk` boot parameter.
- Filters are needed:
  - Without them, the console's own USB runtime-PM events feed back into the stream (hundreds per second), and CPU genpd suspend/resume floods it.
  - `!~` is not accepted in event filters; use positive `~` globs on display/GPU device and clock names. The result is about 45 events per second at idle.
- Events: rpm suspend/resume (display, GPU), clk enable/disable/set_rate (disp_cc, gpu_cc), `icc_set_bw_end`, `rpmh_send_msg`.
- Result: the system hung 4.4 s after the start marker. The last events:
  - GPU runtime resume/suspend calls every 2 to 5 ms;
  - a display-controller resume;
  - then the LLCC bwmon (`9091000.pmu`) interrupt voting `llcc_mc -> ebi`. Its RPMh message wrote `0x6fffffff` to BCM address `0x50000`, which is vote_x = vote_y = 0x3fff, the saturated maximum, plus a second BCM at `0x5007c`.
  - Nothing after that.
- Next test: limit the DDR maximum (bwmon OPP ceiling) and check whether the hang goes away. That would point at DDR DVFS to its top level under display+GPU load, for example a dependency rail that is not raised along with it.

*ml12v (2026-12-20): DDR capped at 2092 MHz (top bwmon OPP removed from both bwmon tables), still hangs.*
- Hung 0.5 s after the start marker. `crtc91 event 1 overflow` appeared at once.
- The last event was again the LLCC bwmon interrupt changing the DDR vote, this time to peak 7216000 kBps (1804 MHz), followed by nothing.
- So the top DDR level is not the cause. In both streamed hangs, though, the last thing that happened was a DDR frequency change requested by the LLCC bwmon during display+GPU activity.
- Stream filter update: `icc_set_bw_end` and `rpmh_send_msg` from schedutil (CPU L3/DDR votes) produce thousands of events per second and jam the serial shell. Disable them and use `icc_set_bw` filtered on `dev ~ "*pmu*" || dev ~ "ae0*" || dev ~ "3d*"`.
- Pitfall: `systemd-run --user -M ezra@ … firefox` started exiting within a second, with no output, after several hard resets. Starting it as a system unit with `--uid=ezra` and explicit `XDG_RUNTIME_DIR`, `WAYLAND_DISPLAY` and `DBUS_SESSION_BUS_ADDRESS` works.
- Pitfall: a redroid container on the workstation also shows up in `adb devices`. A bare `adb get-state` can report "device" while the tablet is frozen in Fedora. Always go through `adbc`, which passes `-s`.
- Next, ml12w: the LLCC bwmon table holds only the top OPP, so it always votes the same value and DDR is not switched by bwmon at all.

*Android DDR/GPU policy, read from devfreq (2026-12-20).*
- The LLCC→DDR `bw_hwmon` is capped at 6881 MB/s (about 1804 MHz). DDR levels up to 10437 (2736 MHz) are reachable only through the CPU memlat/compute governors.
- The GPU (`msm-adreno-tz`) runs between 410 and 683 MHz and never lower.
- CPU L3 is driven by `mem_latency`.

*ml12w (2026-12-20): LLCC bwmon reduced to a single (top) OPP, so it never switches DDR; still hangs.*
- The test was run by hand (the user opened tabs and switched). The stream showed no LLCC bwmon DDR votes at all, and the system hung anyway.
- The last events: GPU runtime suspend from hard-IRQ context, GPU resume/suspend every few ms, a display-controller resume.
- DDR DVFS is ruled out; the bwmon events before the ml12u6/ml12v hangs were coincidence.
- Pitfall: a `firefox --dbus-service` instance (started by the GNOME search provider) makes every new `firefox` hand its command over and exit with status 0 and no output. Kill that instance, or start with `--no-remote`.
- Next: disable all cpuidle states at runtime (WFI only, so neither the CPUs nor the cluster power-collapse through PSCI). A wedged secure monitor during a PSCI power-down would explain why the watchdog does not reset.

*ml12u7 (2026-12-20, cpuidle off): not a hang but a failed resume from s2idle.*
- The test never started: Firefox, launched from a system unit, kept exiting silently.
- While idle, GNOME suspended the system (s2idle; "OOM killer disabled" at 621 s).
- On resume:
  - the touch controller failed to reload its firmware (`PM: failed to resume: error -1`);
  - `mmc0: error -84 doing runtime resume`;
  - btrfs on the SD root then logged write errors against `<missing disk>`.
- With the root filesystem gone, userspace wedged while the kernel kept running: the lock screen reported "authentication error", the serial root shell did not even echo, and Firefox could not start. This looks like a soft lockup but is the known SD-after-s2idle bug.
- For hang tests: mask the sleep targets and disable the screen lock in the test session (`systemctl mask sleep.target suspend.target`, `gsettings set org.gnome.desktop.screensaver lock-enabled false`, and idle-delay 0).

*ml12u8 r10 (2026-12-20): all cpuidle states disabled (WFI only, no CPU or cluster power collapse), still hangs.*
- Silent hang 0.53 s after the start marker. The last streamed events were GPU runtime-resume calls.
- PSCI idle and power collapse are ruled out.
- Firefox pitfall: after several hard resets during startup, Firefox shows "Open Firefox in Troubleshoot Mode?". Every new launch then hands over to the instance holding that dialog and exits with status 0. Set `MOZ_DISABLE_AUTO_SAFE_MODE=1`. Never choose "Refresh Firefox", which resets the profile; Troubleshoot Mode also disables hardware acceleration and would change the repro.
- Next suspect: the iris video decoder. The tab set includes video sites, and the user's early repros involved switching videos. Its firmware runs on the video core under TZ control, which could explain a bus or secure-side wedge that defeats the watchdog. Test: unbind or unload iris, then repeat.

*ml12u9 (2026-12-20): `rmmod qcom_iris` blocks (correction: the SoC did not hang).*
- The system was idle on the desktop and Firefox was not started; `/dev/video0` and `/dev/video1` existed and `qcom_iris` had refcount 0.
- `rmmod qcom_iris` never returned, and the serial root shell stopped answering because the command held it.
- I first read this as the silent SoC hang, because the console printed nothing more. That was wrong: an idle system prints no kernel messages, and the desktop kept working.
- Lessons:
  - "Console quiet" is not a hang unless a heartbeat (for example the `tb-bat` kmsg line) also stops.
  - Run commands that can block (rmmod, unbind) under `timeout` or as a `systemd-run` unit, so the serial shell is never held.
- Several minutes later the whole system froze on its own, without any further input; the user saw the desktop hang. So a blocked iris teardown does lead to the full hang, just with a delay. That keeps iris a strong suspect.
- Next: boot with `qcom_iris` in `module_blacklist` (image ml12x) and repeat the Firefox repro.

*ml12x r11 (2026-12-20): `qcom_iris` blacklisted (no `/dev/video*`), still hangs.*
- The user saw the hang about 40 s into tab cycling. iris is therefore not the cause. The rmmod-then-freeze on ml12u9 was the same underlying fault surfacing elsewhere.
- No console data for this run: the workstation had rebooted, and the restarted `conlog.py` was not actually running. That was not checked before the test.
- Fix: `tbready.sh` now writes a marker to `/dev/kmsg` and fails loudly unless the marker shows up in `console.log`.
- `console.log` had grown to 350 MB from the event streams; it was rotated and compressed.

*ml12u10 r12 (2026-12-20): GPU kept powered (`power/control=on`) with devfreq min 400 MHz, as on Android; still hangs.*
- The system hung while Firefox was starting (uptime 63 s), before tab cycling. The heartbeat and the event stream stopped within 2 s of each other. The last events were bwmon votes.
- GPU runtime PM and low GPU clocks are ruled out.
- Is it just OOM? Unlikely:
  - The hardware watchdog is fed by systemd from userspace. Under memory thrash it would starve and the SoC would reset after 15 s; it never resets.
  - The device has 8 GB of RAM plus 4 GB of zram.
  - ml12u2 r1 showed a CPU stuck with interrupts masked.
  - ml12u9 froze on an idle desktop without Firefox.
- To settle it, the heartbeat now also logs MemAvailable, SwapFree and memory PSI (`/run/tbhb.sh`, started by `testprep.sh`).

*ml12u11 r13 (2026-12-20): not OOM, but memory falls fast before the hang.*
- The heartbeat logged memory every 2 s:
  - Opening 18 tabs took MemAvailable from 5.0 GB to 2.8 GB.
  - During tab cycling it fell about 400 MB every 2 s: 2810 → 2385 → 2026 → 1722 MB.
  - Then the system hung (about 7 s into cycling).
- Swap stayed untouched (3787 MB free) and memory PSI stayed at 0. The system was not out of memory.
- Something allocates about 200 MB/s while tabs switch: GPU/display buffers, CMA, or a leak. The hang happens during that allocation burst.
- Next round: a 1 s heartbeat with Shmem, CmaFree, AnonPages, Slab, VmallocUsed and MemFree, to see which pool is growing.

*Memory map comparison with Android (2026-12-20), prompted by an outside review.*
- Linux's memblock (`node 0: [mem …]` at boot) covers `0xc0000000-0x27fffffff` contiguously. Android's `/proc/iomem` has System RAM `c0000000-ffbfffff` and then `ffc20000-…`.
- So **`0xffc00000-0xffc1ffff` (128 KiB) is not RAM on Android but is ordinary memory on mainline**. No reserved-memory node covers it.
- It sits just below 4 GiB, at the top of ZONE_DMA32. In Linux it lies inside an early `reserved` span (`f9800000-ffffffff`: swiotlb, CMA 32 MiB at `0xfd800000`, then early memblock allocations).
- If the region is guarded by an XPU or the hypervisor, a CPU or DMA access would be stopped at EL2/EL3. That fits every symptom: silent stop, no pseudo-NMI, no watchdog reset.
- Not proven. Early boot allocations may already touch it without trouble, which would argue against a static lock.
- The other Android holes are already excluded on mainline:
  - `0xbbb00000-0xbfffffff` is not in Linux's memory at all.
  - `0x80860000` and `0x8bf00000` are covered by no-map nodes.
- Test, image ml12y: the ml12u DT plus a `no-map` node at `0xffc00000` of size `0x20000`.

*Correction: the qcom_wdt bite does not reset this device at all (2026-12-20).*
- I requested a normal reboot from Fedora (`systemctl reboot`, with `RebootWatchdogSec=30s`), and the shutdown stalled.
- The console then showed `watchdog0: pretimeout event` at 100 s and again at 118 s. So the bark interrupt reaches Linux, the kernel is alive, and the watchdog is armed. Yet the bite never reset the SoC.
- A watchdog that never resets is therefore a property of this platform (bite routed to TZ and not acted on, or disabled), not evidence that the secure side is wedged during the hang. Earlier reasoning that relied on "even the watchdog does not reset" is withdrawn.
- Practical: a hang or a stuck shutdown always needs a long press of the power key.

*ml12u12 (2026-12-20): the same hang during a normal shutdown, without Firefox.*
- `systemctl reboot` from an idle desktop stalled. At 123 s the RCU stall detector reported `1-...0`: CPU 1 stuck with interrupts masked, not answering the pseudo-NMI. Other CPUs kept running and dumping.
- So the fault does not need Firefox or display load; a shutdown is enough.
- CPU 1's last traced accesses, at 101.685 s, all in hard-IRQ context from idle:
  - the arch_mem_timer (the MMIO broadcast timer used while CPUs are in deep idle) programming its next event;
  - then `gic_set_affinity` masking an SPI, waiting for RWP, rewriting its IROUTER and unmasking it;
  - nothing after that.
- The stuck CPU in ml12u2 r1 had no arch_timer or GIC accesses in its last events, so this is not a universal last step. GIC/broadcast-timer interrupt migration during shutdown is noted as a lead.

*ml12y (2026-12-20): reserving 0xffc00000 as no-map does not help.*
- Linux maps `0xffc00000-0xffc1ffff`, Android does not. The stock DTB shows this is Android's dynamically placed `mailbox_region` (no-map, 0x20000, 0x400000 alignment), not a fixed hole.
- ml12y adds a no-map reservation there. It hung about one minute into the tab cycle: the USB serial vanished, then the tablet reset to Android. Ruled out.

*Whole-tree DTB comparison with Android: the remaining hardware differences.*
The running Android DTB was compared node by node with the 7.3.9 DTB. Binding-syntax differences aside, these differ in hardware behaviour:
- SMMU:
  - Android's apps_smmu and kgsl_smmu have no `dma-coherent`; mainline marks both coherent.
  - Android does not put sdhc_2 or UFS behind apps_smmu; mainline does (SID 0x4a0 for SD).
  - Android sets `qcom,skip-init` and per-SID ACTLR values; mainline has neither.
- Interconnect votes missing in mainline but present in Android:
  - sdhc_2: SDCC2→EBI and CPU→SDCC2 (config NoC);
  - MDSS: CPU→DISPLAY_CFG (config NoC register path);
  - PCIe0: PCIe→EBI and CPU→PCIE_0_CFG;
  - both SMMUs have their own bus votes (mainline's arm-smmu has no interconnect support, so this one cannot be mirrored in DT).
- SD power: Android keeps vmmc/vqmmc (l9c, l6c) in HPM and always on (`qcom,vdd-always-on`, `restore-after-cx-collapse`, `pwr-gpios` GPIO 75). Mainline allows LPM via `regulator-allow-set-load`. GPIO 75 is already output-high from the bootloader under mainline.
- Display: Android has refgen `proxy-consumer-enable` and `regulator-enable-ramp-delay = <5>`, no MDSS reset, and a separate display RSC.

Two test images follow from this:
- **ml12z**: only the sdhc_2 votes (`sdhc-ddr`, `cpu-sdhc`) plus `opp-peak-kBps`/`opp-avg-kBps` in its OPP table. The votes show up in `interconnect_summary` (`xm_sdc2`, `qhs_sdc2`).
- **ml13, "Android-aligned"**: ml12z plus all the other safe differences at once:
  - no `dma-coherent` on either SMMU;
  - MDSS `cpu-cfg` vote, no MDSS reset;
  - PCIe0 `pcie-mem` and `cpu-pcie` votes;
  - l9c/l6c always on, HPM only;
  - refgen always on with a 5 µs ramp delay.

  If ml13 stops the hang, bisect its changes. Taking SD and UFS out of the SMMU is the riskiest change (the root filesystem is on SD) and is tested last, alone.
- ml12z result: it hung too, about 70 s into the tab cycle. The SD votes alone do not fix it.
  - Memory was tight but not out: avail 2.4 GB, free about 70 MB, **CMA free 1 MB**, swap untouched.
  - kswapd0 was reclaiming. Before the hang it sat in D state in `dma_fence_default_wait`, i.e. the msm GEM shrinker waiting for the GPU.
  - CPU 7 (kswapd0, IRQs off) last ran `qcom_smmu_tlb_sync`: it polled a context bank's TLBSTATUS until it read 0 (sync done), then never traced again.
  - CPU 3 (a DPU commit worker) last polled the CTL flush register and then also stopped answering the NMI.
  - RCU also reported "timer wakeup didn't happen … possible timer handling issue on cpu=3".
  - The hangwatch self-rescue restarted the tablet 45 s later.
  - Reading: the hang follows an SMMU unmap under memory pressure. That fits the coherent page-table walk (`dma-coherent` on the SMMUs, which Android does not set), which ml13 removes.
- ml13 result: it hung too, about 10 s into the tab cycle, faster than any earlier image.
  - All changes were checked as applied: no `coherent` on apps_smmu, MDSS `cpu-cfg` present, PCIe up.
  - The console stopped mid-stream at 76.8 s with no RCU stall or hangwatch report. MemAvailable had fallen from 2.6 GB to 1.7 GB in five seconds, CMA 37 MB free, PSI 0.
  - So aligning the DTB with Android does not fix the hang. The SMMU `dma-coherent`, the config-NoC votes, the SD regulator modes and the MDSS reset are ruled out as the cause, at least as a set.
- ml14 (ml12u DTB, cmdline plus `iommu.strict=0`; the boot log confirms lazy TLB invalidation): hung about 10 s into the tab cycle, silent like ml13. The serial shell stopped answering, and no RCU stall or hangwatch report came out.
  - Strict-mode TLB syncs from DMA-API users (SD, PCIe, USB) are therefore not the trigger. This does not cover drm/msm's own `iommu_unmap` calls.
  - In ml13 and ml14 the battery current was 2.1–2.3 A in the seconds before the freeze, against about 0.9 A in ml12z. This is noted, not yet explained.
  - Next control: `tools/memstress.py` with gdm stopped (no display, GPU or Firefox load). It pushes MemFree below 150 MB, so kswapd reclaims, and holds for 3 minutes.
    - If that freezes, the fault is in memory or MM, not GPU/DPU/SMMU.
    - If it survives, the next cuts are a headless tab cycle and taking sdhc_2 out of the SMMU.
- Pure memory-pressure control on ml12u (gdm stopped, no GPU/display/Firefox load), with `tools/memstress.py`:
  - ms1 (stop at free < 150 MB, hold 3 min): free stayed around 70–100 MB, kswapd reclaimed, zram swapped about 60 MB. No hang. This is lower than the 200–300 MB at which ml13 and ml14 froze.
  - ms2 (stop at free < 40 MB, hold 150 s): swap filled to within about 50 MB, MemAvailable 17–35 MB, memory PSI 40–47%. The system thrashed but kept its heartbeat for about 2.5 min.
    - Then the heartbeat stopped and `watchdog0: pretimeout event` was logged, with systemd's 15 s runtime watchdog no longer petted. The tablet reset.
    - That is an exhaustion livelock, which the watchdog handled. It is not the silent freeze, where nothing resets.
  - Reading: memory pressure, kswapd, zram and the physical memory map alone do not cause the freeze. The remaining suspects are what kswapd drives when GPU buffers exist: the msm GEM shrinker (purge/evict, then `iommu_unmap` on the GPU SMMU, which `iommu.strict` does not cover), or the display path.
  - Side note: here the watchdog did reset the SoC. During the earlier stuck shutdown systemd may already have stopped the watchdog, so that case did not show that the bite is broken.
  - Next: with the desktop and Firefox up, trigger the shrinker by hand through debugfs `dri/*/shrink` with no memory pressure. Then run the tab cycle with `msm.enable_eviction=0`.
- ml12u, shrink-trigger run (2026-12-20 13:04): froze before any manual shrink was sent.
  - Firefox had 18 tabs open and was idle, not cycling. About a minute after it started, free had fallen to 111 MB and CMA to 2 MB, with avail at 2.6 GB.
  - The only command running was a read of debugfs `dri/0/gem`.
  - The heartbeat stopped at 13:04:25 and the serial shell returned an I/O error. Silent freeze, no reset.
  - Again the freeze comes as MemFree reaches the low watermark (kswapd wakes) while GPU/KMS buffers exist.
- ml15 (ml12u, cmdline plus `msm.enable_eviction=0`; `/sys/module/msm/parameters/enable_eviction` reads N): tests whether stopping GEM eviction (swap-out of WILLNEED buffers) avoids the freeze.
  - The purge path for DONTNEED buffers still runs, so a hang here does not clear the shrinker.
  - The cut after that is a debug knob that makes `msm_gem_shrinker_count()` return 0, disabling the shrinker entirely.
- ml15 result:
  - The tab cycle alone ran for 4 min without a hang. Free settled around 570–600 MB and never reached the watermark. The fftabs unit then ended as failed (reason not read).
  - At 13:11:43 `memstress.py 150 300` was started with Firefox still open. The heartbeat stopped within about a second, and the tablet froze silently.
  - **Fast reproducer:** desktop with Firefox (GPU/KMS buffers live) plus a push toward the reclaim watermark gives a freeze in seconds. The same push with gdm stopped (ms1, ms2 above) does not.
  - Disabling eviction does not help. Remaining suspects: the shrinker's purge path, or something else kswapd/direct reclaim does while msm buffers are mapped.
- ml16 (debug patch to `msm_gem_shrinker.c`: module parameter `msm.shrinker_off`, which makes `msm_gem_shrinker_count()` return 0; cmdline `msm.shrinker_off=1`): the same fast reproducer with the msm shrinker fully disabled.
- ml16 result: `shrinker_off` read Y. With Firefox open (18 tabs, idle) the fast reproducer froze about 15 s after memstress started.
  - The last heartbeat showed free 78 MB, CMA 3 MB, avail 2.1 GB, PSI 1.9.
  - **The msm GEM shrinker is not the cause**, neither purge nor eviction.
  - Next cuts, all with the fast reproducer on ml12u:
    1. desktop without Firefox (only gnome-shell's buffers);
    2. Firefox with software rendering;
    3. gdm stopped and headless Firefox.
- Cut 1 (ml12u, desktop up, no Firefox, memstress 150 180): froze after about 2 min.
  - At the freeze free was around 80 MB, CMA 16 MB and swap lightly used. RCU then reported `2-...0`, CPU 2 not answering the NMI, and hangwatch reset the tablet.
  - Firefox is not needed; the desktop plus reclaim is enough.
  - CPU 2's last events, at 144.4669 s, ran in `sugov:0`, the schedutil worker for the little cluster that CPU 2 belongs to:
    - an RPMh TCS trigger (interconnect vote);
    - then `qcom_osm_l3_set` writing L3 level 0xd. That is the usual top level: 80 such writes in this log, 320 in the previous one.
    - Nothing came after the L3 write. The CPU was stuck with IRQs enabled and never answered the pseudo-NMI.
  - The stuck CPU and its last access have differed every time (kswapd after a TLB sync, a DPU worker, the broadcast timer, SDHCI, now cpufreq). A CPU that wedges wherever it happens to be points at the CPU itself rather than one device. CPU voltage and frequency changes under load are now a lead:
    - memory pressure makes kswapd busy, so schedutil raises clocks;
    - CPU voltage on SM8250 is set by the OSM/EPSS firmware behind cpufreq-hw, not by the RPMh rails tested earlier.
  - Next: pin every cpufreq policy at a fixed mid frequency (no transitions) and run the fast reproducer.
- CPU pinned (ml12u; every policy on the performance governor, capped at a mid frequency: 1171.2 / 1478.4 / 1747.2 MHz):
  - cpupin1, desktop plus memstress 150 180: ran the full 3 min with free around 80 MB. No hang.
  - cpupin2, Firefox tab cycle plus memstress 150 240: froze about 3 s after the start, at free 106 MB.
  - **CPU DVFS is ruled out**; cpupin1 surviving was luck or lower load.
  - Pattern so far:
    - reclaim without display or GPU never froze;
    - desktop plus reclaim froze in about 2 min;
    - Firefox tab switching plus reclaim froze in seconds.
  - Freezes come faster as the GPU and display get busier. Working hypothesis: under reclaim, GPU or display buffers end up on physical pages that a device access then wedges on (XPU or protected memory, bus error), reached through the SMMU. That would also explain why the stuck CPU and its last access vary.
  - Next: the same run with Firefox using software rendering.
- Firefox with software rendering (`LIBGL_ALWAYS_SOFTWARE=1`, `MOZ_WEBRENDER_SOFTWARE=1`; Firefox held no `renderD` fd), tab cycle plus memstress: froze about 1 s after the start, at free 463 MB. Firefox's own GPU use is not needed.
- Battery current at the last heartbeat before each freeze ranged from 745 mA (the idle-Firefox freeze) to 2.47 A. Across 1169 heartbeats the median is 978 mA and p95 1.71 A. Current or supply droop is not the trigger, at the 1 s sampling available.
- Next: gdm stopped, headless Firefox tab cycle plus memstress (no display or compositor at all).
- Headless (gdm stopped, gnome-shell gone, `firefox --headless --marionette` with 18 tabs, tab cycle plus memstress 150 240): froze about 3 s after the start.
  - At the last heartbeat free was 96 MB and the current 2.0 A.
  - **Display, compositor and GPU are not needed.**
  - What separates freezing from surviving runs is now load shape:
    - single-threaded memstress survives even at swap exhaustion (ms2);
    - Firefox's many processes loading every core, together with reclaim, freeze in seconds.
  - Next: `tools/membw.py`, one memory-streaming worker pinned to each CPU, without memory pressure. If that freezes, the fault is in the CPU/cache/interconnect/DDR path under all-core memory traffic. If it survives, add reclaim on top.
- bw1 (ml12u, gdm stopped, `membw.py 64 180`, eight workers of 64 MiB): ran the full 3 min at about 2.1 A with no hang. All-core memory traffic alone is fine.
- bw2 (`membw.py 64 240` plus `memstress.py 150 240`, gdm stopped): free stayed around 190–350 MB for over 2.5 min with no hang. No swap-out happened, so reclaim was light.
- What Firefox adds that these lack: many multi-threaded processes that constantly map and unmap memory. On arm64 every such munmap, and every page kswapd unmaps, issues inner-shareable TLBI: DVM broadcast to every core and to DVM-snooping SMMUs, then a DSB. The kswapd CPU in ml12z was stuck right after a TLB sync.
  - Next: `tools/tlbstorm.py`, one process per CPU with two threads looping mmap, touch, munmap. It is a TLBI broadcast storm without memory pressure.
- tlb1 (`tlbstorm.py 180 64`, gdm stopped): ran the full 3 min, about 350k munmaps per process, at about 1.65 A. No hang.
- tlb2 (`tlbstorm.py 240 64` plus `memstress.py 150 240`): over 2 min at free about 126 MB with no hang.
  - In the memstress hold phase only existing pages are re-touched; nothing new is allocated. So free sits at the watermark but reclaim barely runs. Firefox, by contrast, allocates all the time.
  - `memstress.py` gained a `churn` mode: in the hold phase it faults in a fresh 64 MiB chunk and then frees an old one, in a loop. Every round dips below the watermark, so kswapd and direct reclaim keep running (here mostly page cache).
- churn2 (`memstress.py 150 180 churn` alone, gdm stopped): free around 130–220 MB for about 2 min with no hang.
- **all1, a synthetic reproducer without Firefox, display or GPU:**
  - started `memstress.py 150 240 churn`, then 25 s later `tlbstorm.py 200 64` and `membw.py 32 200` together;
  - the heartbeat stopped the same second the two loads started (14:34:41), at free 138 MB and 0.86 A;
  - silent freeze.
  - So the trigger is **continuous reclaim plus many-process all-core load**. Each alone survives, and tlbstorm plus non-churning memstress survived.
  - Next: split it: churn plus tlbstorm, and churn plus membw.
- Split A (`memstress.py 150 240 churn`, plus `tlbstorm.py 200 64` from 25 s in): over 2 min at free 115–170 MB, swap starting to be used, 1.6–1.75 A. No hang. The TLBI storm is not the trigger.
- Split B (the same churn run, then tlbstorm stopped and `membw.py 32 200` started): the heartbeat stopped the same second membw started (14:40:30), at free 153 MB. Silent freeze.
  - membw alone survived 3 min (bw1), and membw with non-churning memstress survived 4 min (bw2). So the freeze is not the memory streaming itself.
  - It is membw's start-up during active reclaim: eight processes on eight CPUs each fault in and fill a fresh 32 MiB buffer at once. With free at the watermark, that means **concurrent direct reclaim on every CPU**. Firefox spawning and growing content processes does the same.
- Next, each with the split-B recipe:
  1. after `swapoff -a` (is zram involved?);
  2. membw on the little cores 0–3 only, then the big cores 4–7 only (`membw.py` now takes a CPU list);
  3. the 6.12 image r52 (`claude-dev/img-r52`). It cannot light the panel but runs headless over serial. A pass there means a 6.12 to 7.3 regression that can be bisected.
- Little cores only (churn, then `membw.py 32 200 0-3`): froze about 14 s after membw started (last heartbeat 14:53:27, free 117 MB, membw's buffers already faulted in). Not specific to the big cluster; the little cluster alone is enough.
  - This run's console shows `watchdog0: pretimeout event` at 83.88 s, then the tablet reset on its own back to Android.
- **6.12 control (r52, kernel 6.12.114-tb371fc-icc1, same SD rootfs, gdm stopped, heartbeat read over the serial shell because 6.12's printk does not reach console.log):**
  - churn, then `membw.py 32 200` on all eight CPUs: alive 12 s later, where 7.3 froze within 1 s;
  - still alive 51 s in, with zram swapping (SwapFree 3609 MB), PSI 1.6 and 2.45 A;
  - `tlbstorm.py 150 64` added on top: still alive at 199 s uptime, with free 126 MB.
  - **The same synthetic load that freezes 7.3.9 in seconds runs on 6.12.** This is a 6.12 → 7.3 regression (kernel code or the 7.3 DT/config), not a hardware, firmware or SoC-erratum limit. The fast command-line reproducer makes a bisect practical.
  - 6.12 ran the full load for over 4 min (still alive at 275 s uptime, cap 17%).
- Config and cmdline differences that bear on this signature (from `/proc/config.gz` on r52 and `out/.config` on 7.3):
  - both: THP always (defrag madvise on 6.12), CONTPTE, NUMA_BALANCING, PER_VMA_LOCK, PREEMPT, HZ 250, MEMCG, COMPACTION, HW_AFDBM; MGLRU off in both;
  - 7.3 only: `ARM64_HAFT=y` (the A55/A77 lack FEAT_HAFT, so unused) and **`ARM64_PSEUDO_NMI=y` with `irqchip.gicv3_pseudo_nmi=1` on the cmdline**. ml10a's cmdline did not have it; it was added for NMI backtraces.
  - With pseudo-NMI, `local_irq_disable` masks through the GIC priority mask (ICC_PMR_EL1) instead of PSTATE.DAIF. The freeze signature is a CPU stuck "with IRQs masked" that does not answer the NMI, during heavy reclaim (many IRQ-off sections and IPIs). That matches a PMR/priority-masking problem with this platform's GIC and secure firmware.
  - **ml17**: ml12u with `irqchip.gicv3_pseudo_nmi=1` removed, nothing else changed. Run the split-B reproducer on it.
- ml17 result: pseudo-NMI confirmed off (not on `/proc/cmdline`; boot log "watchdog: NMI not fully supported"). Churn, then 8-CPU membw: froze within a second of membw starting (last heartbeat 15:08:32, TBMARK at 15:08:33). **Pseudo-NMI is not the cause.**
- Remaining difference between surviving 6.12 and freezing 7.3: kernel code, plus which drivers are bound and active. The 6.12 image cannot light the panel, so its display stack and possibly others never run. Next:
  1. compare loaded modules and bound drivers between r52 and ml12u, then blacklist the extra 7.3 ones in batches and rerun the reproducer;
  2. if that does not isolate it, bisect the kernel between 6.12 and 7.3 with the reproducer.
- **Module and driver diff, r52 (6.12) against ml12u (7.3)**, from `lsmod` and every `/sys/bus/*/drivers/*` link, with gdm stopped on 7.3:
  - modules only on 7.3: audio (q6*, apr, wcd), fastrpc, qcom_iris, pd-mapper, rpmsg_char/ctrl, qrtr_smd, rfcomm, ubwc_config, drm_gpuvm, **`coresight_cpu_debug`**;
  - modules only on 6.12: camss, venus, qcrypto, **`lmh`**, spmi adc_tm5, sdam, reboot-mode, ipv6, …;
  - bound only on 7.3: `arch-timer-mmio` (17c20000.timer, the MMIO broadcast timer is a platform driver on 7.x), genpd providers (a new bus on 7.x), audio, `qcom-pon`.
  - The 8 `arm,coresight-cpu-debug` nodes were added by the ml12u test DTB (for EDPCSR sampling) and were inherited by every later test DTB (ml12v–ml18). ml12t and earlier have none. 6.12 does not load the driver.
- **coresight_cpu_debug removed (ml12u, `modprobe -r coresight_cpu_debug` at runtime, then the split-B reproducer):**
  - churn, then 8-CPU `membw.py 32 200`: alive 15 s later and still alive 64 s in, at 2.3 A, free 158 MB. Every earlier 7.3 run froze within a second.
  - `tlbstorm.py 150 64` added on top: still alive about 1 min 50 s into the combined load.
  - **Leading cause: the CoreSight CPU debug driver.** When loaded, it writes each CPU's EDPRCR to request "core no power-down", which changes how cores and clusters enter and leave power collapse. pcsample also showed external debug is fuse-locked on this part, which raises the chance that touching these registers is unsafe here.
  - **Causality confirmed (15:31):** `modprobe coresight_cpu_debug` again, then the same churn + membw: the heartbeat stopped 2 s after membw started (15:31:51) and the serial shell stopped answering.
  - **Consequence:** every synthetic-reproducer freeze and every "ruled out" result from ml12u onward (ml12y–ml17, the cluster split, no-swap, 6.12 against 7.3) was measured with this driver loaded. Those runs tested the cpu-debug freeze, not the original hang.
  - The original Firefox hang predates ml12u (ml12c–ml12t had no cpu-debug nodes), so it has another cause or a rarer path to the same stall. Next: ml19 = ml12u DTB with the 8 nodes `status = "disabled"`, then rerun both the Firefox tab cycle and the synthetic reproducer.
  - ml18 (MMIO broadcast timer disabled in DT) is packed but parked; it still has the cpu-debug nodes.
- **ml19 (ml12u DTB with the 8 cpu-debug nodes disabled, driver never bound):** churn, then `membw.py 32 200` and `tlbstorm.py 150 64` started together at 15:37:05 (cap 7%). The heartbeat stopped at once and the serial shell went silent. **Not having the driver at all does not prevent the freeze.**
  - The only surviving 7.3 run had the driver probed at boot and then removed. Probe leaves per-CPU state behind (it clears each core's OS lock through MMIO and can set EDPRCR), and removal does not restore it.
- **ml19 split B (churn, then `membw.py 32 200` alone), 15:48:02:** froze within a second. Running tlbstorm alongside was not the difference.
  - What probe leaves behind: `debug_init_arch_data()` runs on each CPU, sets `CS_UNLOCK` (software lock) and writes `EDOSLAR = 0` (OS lock). Removal restores neither. While loaded, the driver also holds the `apb_pclk` (QDSS) clock and registers a panic notifier; `enable=0` by default, so EDPRCR is untouched unless debugfs turns it on.
  - Next: repeat the surviving sequence exactly on ml12u (boot, `modprobe -r coresight_cpu_debug`, split B) to rule out luck.
  - The frozen ml19 run logged one more line 4 s after the heartbeat stopped: `geni_i2c 98c000.i2c: Timeout cancel_m_cmd` (15:48:06). So at least one CPU still ran interrupts and printk for a few seconds.
- **Repeat of the surviving sequence (ml12u, boot, `modprobe -r coresight_cpu_debug`, split B), 15:55:42, cap 3%:** froze within a second. **The earlier survival does not reproduce, and coresight_cpu_debug is not the cause** (loaded, removed, or never bound: all three freeze). The ml12u+ results stand as tests of the original freeze after all.
  - Uptime is not the difference either. The survival started membw at uptime 274 s. The reload test froze at 576 s. A run with the module unloaded, gdm stopped and membw started at uptime 392 s (16:03:59, cap 1%) froze within a second.
  - That leaves the one survival as an outlier (about 1 in 15 runs). The freeze reproduces reliably on 7.3 and never on 6.12. **Next, on a charged battery: bisect the kernel between 6.12 and 7.3 with split B** (same DTB family; each step about 15 min of build time on the workstation).
- **THP off (ml12u, `transparent_hugepage/enabled=never` and `defrag=never` at runtime, split B), 16:30:40:** froze within a second. Both kernels default to THP `always` with defrag `madvise`, so **THP is ruled out**.
- **Unattended recovery from the freeze (17:40):** systemd fed `/dev/watchdog0` (`qcom_wdt`, 15 s) from PID 1, and PID 1 keeps running during the freeze, so the board never reset. The rig now uses `tools/wdtd.py` (unit `tb-wdtd.service`, systemd `RuntimeWatchdogSec=0`).
  - It feeds the watchdog only after a liveness check: fork+exec `/bin/true`, fault in 4 MiB of fresh anonymous memory, write `/run/wdtd.stamp`, all within 5 s.
  - Test on ml12u (split B): the heartbeat stopped 19 s after membw (17:41:38); the board reset by itself 40–80 s later and was back in Android with adb at 17:43:08. No button press was needed.
  - With wdtd running, the freeze came about 19 s after membw instead of within 1 s.
- **Unattended bisect loop (17:45):** `tools/bisect-run.sh` (build user) drives `tools/bisect-step.sh` (build and pack) and `tools/bisect-test.sh` (root: live-boot, split B, classify).
  - Each test waits until `tb-wdtd` is active on the booted kernel, stops gdm, runs churn plus membw, and polls the heartbeat age every ~5 s for 150 s.
  - Results: two stale or unanswered polls mean **bad** (the watchdog brings the board back to Android). A full 150 s means **good**, followed by a sysrq reboot to Android. If the image never comes up it is **skip**. If the board doesn't return to Android it is **stuck**, and the loop stops for a person.
  - A survival must repeat (two runs) because of the one unexplained survival. Endpoints are confirmed first: v7.3 must be bad, v6.12 good. Otherwise the loop stops.
  - Log: `mainline/bisect-run.log`; per-test output `test-<name>-<run>.out`.
  - **Endpoint v7.3, vanilla + trimmed config: both runs survived** the full 150 s (18:01, 18:06) under real pressure (free about 100 MB, shmem 6.6 GB, up to 1.9 A). The loop stopped as designed ("endpoint v7.3 is good").
    - So the freeze is not in core kernel history: it needs something the trim removed or the board series adds.
    - Prime suspect: **the msm DRM/display stack**. Every "display ruled out" run only stopped gdm, so the DRM driver and panel stayed up. The 6.12 control never lit the panel at all.
    - `tools/variants.sh` builds and tests config variants on v7.3 (`tools/variants.txt`): DRM back (started 18:06), then the full config, then sound, media, and wireless one at a time. Log: `mainline/variant.log`.
  - **DRM variant (vanilla v7.3 + DRM=m), run 1 good (18:25).** msm never initialized on that boot: vanilla lacks this board's panel support, so there is no scanout. This variant can't answer the display question.
  - **ml20 = the series kernel (ml12u build) + ml19 DTB + `module_blacklist=qcom_camss,snd_soc_sm8250,msm`.** This is the direct display test: the same kernel that freezes, without the display stack. It runs twice, then ml19 as the same-harness control (expected to freeze), while the full-config variant builds (`side-tests.sh`, results in `variant.log`). `bisect-test.sh` now holds a lock, so only one test uses the board at a time.
  - **ml20 result (18:32): froze** (heartbeat stopped as membw started; reset by the watchdog). The log shows "Module msm is blacklisted". **The display/DRM stack is not needed for the freeze.** The DRM variant's second run was good too (18:30).
  - ml20 run 2 (18:42) and ml19 run 1 (18:44, msm loaded) froze too. Freeze rate with the series kernel is 3 of 3 tonight; vanilla v7.3 trimmed is 4 of 4 good (including the DRM variant).
  - **The watchdog did not reset after the ml19 freeze (18:44).** Six minutes later the board was still in Fedora and the serial shell did not answer, but the user saw the screen still scrolling. So the kernel kept running and tb-wdtd's check kept passing: `/bin/true` plus touching 4 MB of anonymous memory is not enough. The earlier freezes that reset had blocked even that. Next wdtd version: also check what really stops, for example a reply from a getty-like path (write to and read back from a pty), reading a file that is not in the page cache, and the age of the TB-BAT heartbeat in dmesg. Reset if any of those is stuck.
  - wdtd v2 (`tools/wdtd.py`): also stops feeding on a failed pty round trip or a TB-BAT heartbeat older than 30 s (read from `/dev/kmsg`; armed only after the first heartbeat). To install it, run `wdt-setup.sh` again after the board is back. bisect-test.sh now installs the current wdtd.py on the board after boot when its md5 differs. Installed and active on the card at 19:02.
  - **bs-v7.3-full run 1 (19:12) is invalid**, though variant.log calls it "bad". The board did not freeze. Under full pressure (free about 100 MB, shmem 6.6 GB) the heartbeat kept running until 19:14:32. Then systemd started an **orderly poweroff** at 19:14:33 (plymouth-poweroff, then systemd-poweroff). The kernel log shows no reason: no thermal or battery message. That points to a userspace request, such as logind seeing a power-key event or upower acting on a battery reading from the untrimmed vanilla drivers. The poweroff hung after "watchdog did not stop", and the qcom watchdog brought the board back to Android, so it was back without help. Rerun bs-v7.3-full after the variants. Before that run, keep logind away from the power key and keep upower from powering off (`HandlePowerKey=ignore`, testprep) so a stray event can't end the test. Done: testprep.sh writes `/run/systemd/logind.conf.d/tb-test.conf` (power key ignored) and stops upower. The rerun is `bs-v7.3-full2` in variants.txt.
  - Vanilla v7.3 trimmed + SOUND: good 2/2. Vanilla v7.3 trimmed + MEDIA_SUPPORT: good 2/2. Neither group alone brings back the freeze.
  - Vanilla v7.3 trimmed + wireless: good 2/2. **Vanilla v7.3 with the untrimmed series config: good 2/2 (rerun, 20:29 and 20:34).** The config is ruled out. The trigger is in the code: the 7.3 to 7.3.9 stable updates or the board series. Next: series HEAD with the trimmed config, then vanilla v7.3.9 trimmed (`tools/variants.sh` now takes an optional fourth field, a git ref to check out before building).
  - **Series HEAD with the trimmed config (ser-trim): run 1 good (21:10), run 2 "bad" (21:12:40, 19 s after membw).** wdtd v2 did not reset the board here either.
  - **What "bad" may really be.** At 21:12:21 the console stream (ttyACM1) and the shell (ttyACM0) stopped together. Both run over the same USB gadget. At 18:44 the user saw the screen (`console=tty0`) still scrolling kernel messages minutes after both USB ports went silent. So in at least some "bad" runs the kernel and the heartbeat kept running and **only the USB gadget link died**. That explains why wdtd v2 kept feeding (heartbeat fresh, pty fine). The series' u_serial patch is inert here: no `console_buf_kb` on the cmdline, so the FIFO is the default 8 KiB. Candidates that touch USB and exist only in the series: the PM8150B charger (VBUS/role while the board charges at about 0.8 A), the PS5169 redriver and the Type-C wiring. This needs confirming: on the next "bad", look at the screen, and read the wdtd dump.
  - wdtd v3: if the UDC leaves "configured" for 20 s after reaching it, wdtd saves `dmesg -T`, meminfo and memory PSI to `/var/log/wdtd-dump-*.txt`, syncs, and then stops feeding. Side effect on the test rig: unplugging USB while in Fedora resets the board after about 35 s.
  - **st-v7.3.9 run 2 (00:28, vanilla 7.3.9 trimmed) was a real CPU hang, not a USB loss.** membw was marked at 88.0 s. At 109.2 s RCU reports `rcu_preempt detected stalls on CPUs/tasks: 6-...0 (detected by 4, t=5252 jiffies)`; at HZ=250 that is about 21 s, so CPU 6 stopped about 0.2 s after membw started. CPU 4 sent a pseudo-NMI to CPU 6, and after 10 s CPU 6 still had not answered. CPU 7, which was running kswapd, answered at once (`pmr: 000000e0`). The console kept printing over USB until `sysrq: Resetting` at 164.3 s; the shell polls got no answer. With `irqchip.gicv3_pseudo_nmi=1`, `spin_lock_irqsave` masks only the PMR, so a plain lock deadlock still takes the NMI. A core that ignores it is stuck with PSTATE.I set, or below software: in a TLBI/DSB or a bus transaction. So there are at least two failure modes: this CPU hang, and the USB-only loss seen in some series runs, which may have a separate cause (dwc3 End Transfer changes in 7.3.y).
  - **Candidate list from an outside review (Gemini, relayed by the user, 2026-12-21; not yet checked against the bisect).** It reviewed the v7.3..v7.3.9 commits and ranked them by fit with "ignores pseudo-NMI under all-core bandwidth load plus reclaim":
    1. After 7.3.5, synchronous TLB flushes in reclaim and mm:
       - `5cac0245ebe` mm/vmscan: flush deferred writable TLB entries before unlocking the folio. It moves `try_to_unmap_flush_dirty()` to right after `try_to_unmap()` in `shrink_folio_list()`, so dirty folios trigger a TLBI-IS broadcast plus `dsb(ish)` at once instead of in batches.
       - `96579abb286` mm: flush stale TLB entries before installing a CoW'ed folio.
       - `857f77fbcc1` mm/mmu_gather: flush pending references early.
    2. Between 7.3 and 7.3.5:
       - `2465a3c31b3` arm64/mm contpte;
       - the page_alloc highatomic and `__GFP_NORETRY` changes (`fb413b6201f`, `296b3ba06f2`, `0c36ef49c53`);
       - `f53ee5a6546` shmem_writeout hold-off;
       - `65b64795bbc` slub sheaves refill.
    3. The USB-only loss: the dwc3 gadget End Transfer recovery commits (for example `cb77cf17a17`).
    4. Unlikely: the arm64 suspend changes (their SME/S1POE/GCS parts are behind alternatives SM8250 does not take), osq and hrtick.
  - Its probability note is worth keeping. A bad kernel hangs in about half the runs, so with `GOOD_RUNS=4` a bad step passes as good 6 % of the time, and over about 12 steps there is roughly a 30 % chance that at least one step is misjudged. If the bisect ends on an unrelated commit, rerun that step's good node a few more times before suspecting anything else. A quick cross-check once the board is free: v7.3.9 with only `5cac0245ebe` reverted (it falls in the second half if the first midpoint, 653f4e2491cc in 7.3.5, comes out good).
  - **Bisect step 1, 653f4e2491cc (7.3.5): bad, with the same signature** (from the console, also noted in the outside review's follow-up). CPU 7 stopped about 0.1 s after membw (RCU stall 21 s later). CPU 5's pseudo-NMI to CPU 7 got no answer in 10 s; CPU 4 answered in 1.6 ms (`pmr: 000000e0`, in python3). USB stayed up. **Both hangs so far are on big cores (CPU 6, CPU 7).** All of 7.3.5..7.3.9 is out: `5cac0245ebe`, the slub/mmu_gather/CoW flushes, osq, arm64 suspend, hrtick and the dwc3 End Transfer series.
  - The outside review's follow-up on v7.3..653f4e2491cc (3637 commits). It found no SM8250 runtime change in cpufreq, gic-v3, dwc3, arm-smmu, sdhci-msm or locking, and no obvious software deadlock with PSTATE.I set. Its picks:
    - **7.3.2..7.3.5:**
      - `b57cfd4da47` mm/memory: fix truncation removing mapped folios. It moves `tlb_flush_mmu_tlbonly()`/`tlb_flush_rmaps()` before `zap_empty_pte_table()`, still under the PTL, and widens `sync_with_folio_pmd_zap()`. This is the only change in the range that reorders page-table teardown against the TLB flush.
      - The page_alloc trio (`0c36ef49c53` skips direct reclaim for costly `__GFP_NORETRY`; `fb413b6201f`/`296b3ba06f2` split `ALLOC_NON_BLOCK` from the highatomic reserves).
      - `1a0b5660087` mm/vma seqcount overflow (per-VMA locks, every fault).
      - `f53ee5a6546` shmem_writeout hold-off (unlikely alone: the hang also reproduced with swap off).
    - **7.3..7.3.2:**
      - `f237a79af83` sched/cache: asym packing over cache-aware scheduling on hybrid systems. It changes migration towards the A77 big cores, and both hangs were on big cores.
      - `2465a3c31b3` arm64 contpte valid-PTE check (small and clean).
    - Its overall view: either one of these mm/sched changes pushes the A77 cores' TLB or bus traffic past a hardware or firmware limit, or the trigger is outside arch/mm/sched.
  - Remaining difference between freezing ml20 and surviving vanilla-trimmed v7.3: the board series patches, or a trimmed subsystem other than DRM (Wi-Fi/ath11k over PCIe, Bluetooth, q6 audio services, iris/media, KVM, netfilter, debug info). The full-config vanilla variant is building next (18:30), then sound, media and wireless one at a time.
  - First attempt (17:45): bs-v7.3 stopped in the ramdisk ("alive" loop). The root is **btrfs** (`PARTLABEL=fedora-root`), and the trim had dropped `BTRFS_FS`. With btrfs kept as a module, bs-v7.3 was rebuilt (17:49) and the loop restarted after it. The board was returned to Android with sysrq through the ramdisk shell.
- **2026-12-22: cause found and confirmed (solved).** Stable 7.3.4–7.3.9 give the ADSP remote heap to the ADSP while the page allocator still uses it (`reusable`, so CMA). Fixed upstream by the `no-map` change in v7.3.10. See [hang-testing.md, The cause](hang-testing.md#the-cause). The leads above are kept as history: judge each one again on 7.3.10 before spending time on it.
- **Kernel bisect setup (16:20):** mainline history v6.12..v7.3 (163,807 commits, about 18 steps) was fetched into the 7.3.9 tree with `--shallow-since=2024-11-10`, and the worktree `linux-bisect` was created from it.
  - Each step is built and packed by `tools/bisect-step.sh` from the **vanilla** commit, with no patches. The series' SD changes (redriver power GPIO, SDCC2 150 MHz) have no effect with this DTB: no `redriver-power-gpios` property and no 150 MHz OPP. The redriver patch also does not apply to 6.12.
  - Every step uses the fixed ml19 DTB (built from 7.3, cpu-debug off) and the ml12u cmdline. The config is ml12u's `.config`, trimmed for build speed (no debug info, DRM, sound, media, Wi-Fi or Bluetooth: all ruled out), plus `olddefconfig`. A full-config step took over 30 min.
  - Build: `SRC=linux-bisect OUT=out-bisect` (mlbuild/mlpack now take both). The 7.3.9 tree and `out/` are untouched.
  - Test per step: boot, wait for the serial shell, stop gdm (if a display comes up), run split B. Good means the heartbeat survives 60 s after membw starts; bad means it freezes.
  - Endpoints are checked first: vanilla v7.3 must freeze and vanilla v6.12 must survive with this DTB and boot set.
- No-swap run (`swapoff -a`, SwapFree 0; churn, then `membw.py 32 200` on all CPUs): froze within a second of membw starting (14:50:15, free 152 MB). **zram and swap are not involved**; page-cache reclaim alone is enough.
- Both are DTB-only changes to the ml12u build (same kernel, same cmdline). The script that derives the ml13 DTS is `tools/dts-android-align.py`. Once a change proves itself it moves into `sm8250.dtsi` or the board DTS as a proper patch.

That the watchdog does not reset in the silent case is itself a clue. The APSS watchdog bite is handled by the secure side; if the secure world or the bus to it is wedged, nothing resets the SoC.

*Automating the Firefox repro (2026-12-20).*
- `tools/ctrltab` (uinput) does not work on the current kernel, because `CONFIG_INPUT_UINPUT` and `CONFIG_UHID` were off. Both are now `=m` in the 7.3 config. UHID is also needed by Bluetooth HID keyboards.
- `tools/fftabs` drives Firefox through Marionette instead. Start Firefox with `--marionette` and with `MOZ_REMOTE_ALLOW_SYSTEM_ACCESS=1` in its environment (chrome context needs it), for example:

      systemd-run --user -M USER@ -E MOZ_REMOTE_ALLOW_SYSTEM_ACCESS=1 firefox --marionette

  Then run `fftabs.py restore|cycle|count`. `cycle` calls `gBrowser.tabContainer.advanceSelectedTab(1, true)`, the same call Ctrl+Tab makes.
- Pitfall: a crashed Firefox keeps its tab list only until the next clean start. Restarting it twice without restoring replaced `previous.jsonlz4` and `recovery.*`, and the tab set was lost. Restore first (`fftabs.py restore`) before any restart.

*ml12r2 (2026-12-20): hang while opening Firefox, before any key automation.* The sequence was:
- 424 s: the panel was powered on again (DSC PPS dump, touch firmware reload, i.e. a screen unblank);
- about 505 s: the hang, with no display error at all this time (no vblank or frame-done timeout);
- 526 s: RCU reported a stall on CPU 7;
- 546 s: the RCU stall triggered an ftrace dump of the `rwmmio` trace;
- 664 s: hangwatch reset the board.

The last traced events per CPU were:

| CPU | last event | what |
|---|---|---|
| 7 (stalled) | 505.621 s | `fenced_write` → `gpu_write` (GMU AHB fence), last read completed |
| 6 | 505.596 s | the same GPU `fenced_write` path, kworker |
| 2 | 505.705 s | `qcom_smmu_tlb_sync` on the context bank at `0x835887f0` (the SD card's, see above) |
| 5 | 509.62 s | RPMh TCS trigger |
| 1, 0, 3, 4 | up to 546 s | timer interrupts and idle, SDHCI commands |

CPU 7's last MMIO access completed, so it is not stuck on a traced MMIO read. `irqchip.gicv3_pseudo_nmi=1` and the perf hardlockup detector are already on, yet earlier hangs never answered the NMI backtrace. So the CPU is most likely blocked in hardware, on a bus transaction that never completes, rather than spinning in software. That would be a SoC-level wedge, not a driver lock.

The display controller (DPU) votes MMCX through its OPP table (`required-opps`); this is to be checked at run time next.

*SD card after repeated hard power-offs (2026-12-20).* All checks were clean:
- From Android, `fsck.exfat` 1.2.3 (check only) on the exFAT boot partition found no errors.
- In Fedora (ml12r2), `btrfs device stats /` showed 0 for write, read, flush, corruption and generation errors.
- A read-only `btrfs scrub start -B -r /` read 7.42 GiB in 2 min 15 s at 56 MiB/s and found no errors.
- dmesg had no mmc I/O errors and no btrfs csum or other errors.

The many forced resets have not damaged the card, and btrfs's copy-on-write held up.

*Why frames exceed the limit, and compression.*
- The limit is the same as Android's. The stock DT has `qcom,sde-max-bw-high-kbps = 16600000` and `qcom,sde-max-bw-low-kbps = 13700000`.
- The desktop already uses Qualcomm UBWC compression. In the debugfs state, gdm's primary plane is XR30 with modifier `0x0500000000000001` (`DRM_FORMAT_MOD_QCOM_COMPRESSED`), picked by mutter and Mesa.
- Mainline's `_dpu_plane_calc_bw()` counts the uncompressed size (`src_w × vtotal × fps × bpp`, times a downscale factor). It does not divide by a compression ratio. The estimate is therefore conservative: a frame that would fit is sometimes rejected, and the compositor then composes it on the GPU.
- A full-screen layer at 120 Hz costs about 3.5 GB/s. Mutter normally scans out a single plane, so the desktop rarely gets near the limit.
- `planestorm` deliberately uses linear dumb buffers, up to 7 large overlays and downscaling, so it reaches the limit at about 5 large layers.
- Android behaves the same way. Its hardware composer test-commits a layer layout and falls back to GPU composition when the driver rejects it.

**ml12f: no cpufreq at all, still hangs (2026-12-19).** Removing `interconnects` from the CPU nodes made the CPU OPP tables invalid: their `opp-peak-kBps` has no path left ("opp key field not found"). qcom-cpufreq-hw then failed to register, and the CPUs stayed at the bootloader frequency. The run had the desktop session plus eight busy-loops at about 50 °C. CPU 2 stalled after about 7 minutes. So DVFS, L3/DDR votes from cpufreq and temperature are all refuted; at lower clocks it only took longer.

ml12e and ml12f both also reported `rcu_preempt kthread timer wakeup didn't happen … Possible timer handling issue`, and the victim always shows `0 ticks this GP`. A CPU that takes no timer tick, no IPI and no pseudo-NMI may still be executing, just deaf to interrupts. The other CPUs then hang on cross-calls to it (the soft lockup in `smp_call_function_single` seen on ml12).

**Next: per-CPU progress counters.** `cnt.py` runs one worker pinned per CPU, each bumping its own shared-memory counter, and two monitors on CPUs 0 and 4 that log all counters to kmsg every 2 s. If the victim's counter keeps rising after the stall, the CPU is running but receives no interrupts (GIC delivery). If it stops, the CPU is truly stuck.

**ml12: name the device.** `CONFIG_TRACE_MMIO_ACCESS` records every `readl`/`writel` through the `rwmmio` trace events. ml12 boots with `trace_event=rwmmio:* trace_buf_size=64K rcupdate.rcu_cpu_stall_ftrace_dump=1`. When RCU reports the stall it dumps the trace buffer; the stuck CPU's last `rwmmio_read` without a matching `rwmmio_post_read` gives the register address and the calling function. The small per-CPU buffer keeps the dump short over the USB console. Tracing costs throughput, so it stays off the release cmdline.

**Noise, fixed: q6afe "Unknown cmd 0x100f6".** 0x100f6 is the acknowledgement of `AFE_CMD_REMOTE_LPASS_CORE_HW_DEVOTE_REQUEST`, which `q6afe_unvote_lpass_core_hw()` sends without waiting when audio goes idle. The callback did not list it, so every idle logged an error. The patch accepts the acknowledgement. It is unrelated to the hang, but an MMIO to the LPASS codec macros after this unvote is on the ml12 watch list.

**Next.** ml11 enables pseudo-NMI, which interrupts code running with interrupts masked:
- If the stuck CPU answers, its backtrace names the lock or loop.
- If it still does not answer, the CPU is stalled on a bus transaction that never completes: an access to a block whose clock, power domain or interconnect path is down. The display errors above (commit timeouts, frame overflow under load) point the same way, at bandwidth on the shared NoC. That would put the interconnect votes (`icc_sync_state` dropping unused bandwidth) and the bring-up parameters `clk_ignore_unused pd_ignore_unused regulator_ignore_unused` under review.
- Either way, the same stress on the 6.12 kernel (r52) tells whether this is a 7.3 regression. If 6.12 holds, the cause is in what differs between the two builds, and it can be bisected by series patch and by config instead of guessed.

## Cameras in user space

What the kernel side needed is in the [import log](import-log.md#parity-with-612). User space needed three more things, all in the TB371FC-6.12 overlay. **After installing the overlay, run `sudo tb-camera-files` once**: it makes the colour matrices and the drivers' register tables from the tablet's own stock vendor partition. Those numbers are not in any repository.

- **`/dev/dma_heap/*` for the seat user.** libcamera's soft ISP allocates its buffers from the dma-buf heap. The heap was mode 0660, group `video`, and the desktop user is not in that group, so GNOME Snapshot said no camera was found. The fix is `TAG+="uaccess"` for `SUBSYSTEM=="dma_heap"` (`70-tb371fc-dma-heap.rules`), which gives the heap to the active seat's user like every other camera node, not a group membership.
- **The sensors' black level.** Both sensors output a pedestal of 64 (10-bit). libcamera's simple pipeline has no `CameraSensorHelper` for HI-1339 or S5K4H7, so it does not know it, and the picture came out grey and washed out. A yaml file per sensor sets `BlackLevel: blackLevel: 4096` (the 16-bit scale) and keeps the default `Awb`, `Adjust` and `Agc`. The back camera has looked right since then.
- **Orientation.** The DT `rotation` is the angle by which the image must be turned counter-clockwise to be upright. The front sensor's `rotation = <270>` is correct (the image needs 90° clockwise); applications that honour the property, such as Snapshot, turn it.
- **Bayer order of the front camera: `SGBRG10` (2026-12-24, patch 0047), as stock names it.** Bit 7 of register `0x0204` moves the pattern by one pixel. The driver wrote the gain there (see patch 0046), so the pattern changed with the gain, and every earlier measurement was made with the wrong register value. Lesson: check that the registers have their stock values before measuring a property of the sensor. The older text: patch 0024 said `SBGGR10`. The driver first said `SGRBG10` (green cast), then `SRGGB10` (red and blue swapped, wrong faces while the back camera was right). Measured with the screen as a light: a red screen raises phase (1,1) against green (0.42 to 0.53) and lowers (0,0) (0.80 to 0.66), repeated twice. Stock and two public drivers name the pattern `GBRG`; ours starts one column later, the reason is not known.
- **Colour matrices of both cameras (2026-12-23).** The software ISP had none, so colours were pale and off. The `Ccm` entries that `tb-camera-files` writes to `/etc/libcamera/ipa/simple/<sensor>.yaml` are the stock matrices (`cc13`, 7 colour temperatures). Without it libcamera uses `/usr/share/libcamera/ipa/simple/<sensor>.yaml` from the overlay, which has only the black level: pale colours. The yaml files were also missing on the tablet, so the black level was not removed either.
- **The front camera has no picture, or a dark one (2026-12-24, patch 0046).** The driver wrote the analogue gain to `0x0204`; the right register is `0x0212`. An odd value in `0x0204` at stream start gives one frame of a constant value and then nothing, so it depended on where the auto exposure had stopped last time. An older note said that `0x0212` has no effect; that was wrong.
  - How it was found: RAW statistics against every gain step. The brightness must follow the gain; here it had two values only.
  - Where the right address is: the register block of the stock camera module file, next to the frame length and exposure registers.
  - To test a sensor driver, start the stream many times with different control values, odd ones too. One good start proves little.

How to check a Bayer order, without looking at a picture:
1. Capture a raw frame with `cam -c N -s role=raw --capture=25 --file=...` and average the four phases per tile, after removing the pedestal (64).
2. The two phases that are equal in every tile are green. In white light they are also the brightest.
3. To tell red from blue, change only the light: show a full red, then a full blue screen, capture a raw frame of each, repeat. The phase whose ratio to green rises under red is red. Works in a dark room with averages below one count. **Do not** decide it from the stock white points (`refPtV1`): red and blue swapped at one colour temperature looks like another colour temperature. That mistake cost us a day.
4. An average of the processed picture shows a green cast, but not a red/blue swap: the white balance hides that.

To replace a sensor driver without a reboot: stop `wireplumber` (it holds the camera nodes), `modprobe -r qcom_camss`, `rmmod` the sensor, `insmod` the signed new one, `modprobe qcom_camss`, start `wireplumber`. Capture a frame afterwards.

To read stock tuning: the files are in `/vendor/lib64/camera` (mount `vendor_a` read-only). A symbol entry has a name and, at +48 and +56, the offset and size of its data. Offsets count from the start of the data section, which you find by matching one known block. Colour matrices are 72-byte records: start and end of the colour temperature range, then nine floats. The files stay on the device.

Register tables, in `/usr/lib/firmware` or the boot ramdisk ([`boot/firmware.txt`](../boot/firmware.txt)):

| File | Without it |
|---|---|
| `hi1339/tb371fc-init.bin`, `hi1339/tb371fc-modes.bin` | the front camera does not stream; the log says `cannot load hi1339/... make it from the stock camera files with camx-init.py` |
| `s5k4h7/tb371fc-regs.bin` | the back camera uses the tables of MediaTek's GPL driver (log: `using the built-in tables`) |
| `gt9772/tb371fc-regs.bin` | the lens driver uses the chip's defaults; the lens may ring longer after a step |

The files are read when a camera first streams (the lens: at probe). Reload the sensor module after changing them.

Open:
- **Sensor helpers.** Without a `CameraSensorHelper`, libcamera's AGC does not know the gain model: S5K4H7 gain = code / 32 (0x20–0x400), HI-1339 gain = code / 16 (16–256). Helpers for both belong upstream in libcamera.

## Clock at boot (RTC)

The PM8150 RTC counts seconds since it was last reset, not since 1970, and stock Android keeps the offset in its own storage. `rtc-pm8xxx` is a module, so it registers after PID 1 has already bumped the clock to its build epoch. `CONFIG_RTC_HCTOSYS` then sets the clock *back* to early 1970. Anything that runs before NTP sees 1970. The visible failure: an offline dnf update ran at 1970 and rejected every package ("Failed to read package header", because the signatures were dated in the future).

- **Mainline fix (pending):** `rtc-pm8xxx` can read the offset from an nvmem cell (`nvmem-cells = <&rtc_offset>; nvmem-cell-names = "offset";`, as on the X13s). The cell must sit in a PMIC SDAM region that nothing else writes. That needs read-only SDAM dumps across Android and Linux boots to find a cell that never changes. Until a cell is proven unused, nothing writes to SDAM.
- **Now:** the Fedora overlay's `tb-rtc-offset` keeps the offset in `/var/lib/tb371fc/rtc-offset`. It restores the clock right after rtc0 appears (before `time-set.target`), and saves the offset again once chrony is synchronised. It moves the clock forward only, never back. Other root filesystems get it through the overlay pin.

## Do not read the whole QFPROM

On 2026-12-23 at about 07:28 the tablet (image `sd1`) stopped answering during a command that dumped the raw fuse device (`od /sys/bus/nvmem/devices/qfprom*/nvmem`), and was in stock Android a few minutes later, as after a watchdog reset. The user saw the reboot. The likely cause is a fuse range that Linux may not read. This was not repeated and there is no log that proves it.

- Read a single fuse through the driver that owns the cell. For the GPU speed bin, `available_frequencies` of the GPU already gives the answer: all levels up to 670 MHz are offered.
- The same goes for `/dev/mem` and for debugfs register maps of blocks that may be off or protected.

## Audio errors at boot

Image of 2026-12-23, kernel 7.3.10. Every boot logged the lines below, although the speakers and the microphone worked. Patches 0034 to 0041 fix the causes. They are compiled and checked, but **not yet run on the tablet**.

| Message | Cause | Fix |
|---|---|---|
| `Impedance detect ramp error, c1=3, x1=0x0` (4 times on most boots), and `Headphone Jack` and `Mic Jack` always on | see below | 0036 to 0039 |
| `missing qcom,mbhc-buttons-vthreshold-microvolt entry` | no button levels in the DT, so all headset buttons would count as the first one | 0039: the values of the SM8250 MTP |
| `qcom,dmic-sample-rate dt entry missing` | no DMIC rate for the VA macro | 0041: 600 kHz, as in the stock DT. The tablet uses no DMIC there |
| `din-ports (5) mismatch with controller (6)` and three more | the SoundWire controllers report one port more per direction than the stock and the upstream DT use. The driver already worked with the smaller number | 0034: complain only if the DT has more ports than the controller |
| `SWR read enable valid mismatch` (once) | a status interrupt when the microphone stream starts. The driver enabled every interrupt; the GPL vendor driver leaves this one off (mask `0x1FDFD`) | 0035: leave it off, too. All error interrupts stay on |
| `MultiMedia1: ASoC: no backend DAIs enabled` (once) | WirePlumber opens each PCM in both directions when it looks at the card. MultiMedia1 offered a capture side, but nothing can feed it | 0041: MultiMedia1 is playback only |
| control names `truncated to 'Primary Left TFA ...'` | ALSA keeps 43 characters. The profile names in the amplifier's container are long | 0041: prefixes `Pri L`, `Sec R`, `Sec L`, `Pri R` |

Do not "fix" the port counts by raising them in `sm8250.dtsi`, as upstream did for SM8650. The output ports come first in the DAI numbers, so `<&swr2 0>`, the microphone, would become a playback DAI.

0035 stops a status report at its source; it does not change the stream. Whether samples are lost at that moment was not measured; the driver never did anything about it but print the line.

**The headset that is not there.** The tablet has no 3.5 mm jack. The stock DT says that a headset goes through USB-C (`qcom,msm-mbhc-usbc-audio-supported = 1`) and an FSA4480 analog switch. Upstream's `wcd938x` knows only the 3.5 mm jack: it looks for a plug as soon as the sound card exists. With nothing connected to the pins, and the wrong switch type in the DT, it found one, and then measured the impedance of nothing.

How it works now:

1. The Type-C driver sees an analog headset (Audio Accessory Mode) and tells the FSA4480, as before.
2. The FSA4480 connects the lines and tells the codec, through `port@1` in the DT.
3. Only then does the codec look at the plug: headphones or headset, impedance, buttons.

The codec is on purpose not linked to the connector itself. The Type-C port waits for every switch in its graph, so charging and the USB rescue shell would wait for the sound modules.

The headset also had no path for sound. 0040 adds the headphone output and the headset microphone, and [`settings/audio`](../settings/audio/) has the profile that uses them. A digital USB-C headset is a normal USB sound card and needs none of this.

How to test (new image; no recording needed):

```sh
# 1. None of the messages. Expect no output.
journalctl -k -b | grep -E 'ramp error|vthreshold|dmic-sample-rate|din-ports|dout-ports|valid mismatch|no backend|truncated'
# 2. With only the charger, or nothing, in the USB-C port: both "values=off".
for c in 'Headphone Jack' 'Mic Jack'; do amixer -c0 cget iface=CARD,name="$c" | tail -1; done
# 3. MultiMedia1 is playback only, MultiMedia2 is capture.
cat /proc/asound/pcm
# 4. Speakers and microphone are still there.
wpctl status
```

5. Unplug and plug the charger, and use USB with a computer. Both must work as before; look for `fsa4480` and `typec` in the log.
6. With an analog USB-C headset, or a USB-C to 3.5 mm adapter without its own chip: both jack controls go on when it is plugged in and off when it is taken out. Then install the profile from `settings/audio`, start at a low volume, and play something. Without such a headset, step 6 stays open.

`alsactl` keeps the old amplifier control names in `/var/lib/alsa/asound.state`. It may say once that it cannot restore them.

## The pen does not charge

Cause, up to 2026-12-23: the NXP CTN730 charger behind the magnetic dock had no devicetree node and its bus (`i2c1`) was disabled, so no driver was bound. The imported driver would not have charged either. It only read messages, and the chip starts with charging disabled.

Patches 0042 to 0044 add the binding, a new driver (`ctn730_charger`, `CONFIG_CHARGER_CTN730`) and the node. The driver enables charging after every start of the chip. The chip stops by itself when the pen is full or the chip is too hot; after a hot stop the driver enables it again after 60 s. A chip that does not answer is power-cycled three times, then left off until the next resume.

The touch controller also reports a pen battery level (`nt36523-stylus-battery`). It sends 0 on this tablet while the pen writes, so 0 means "not known", not empty. Patch 0045 ignores it. The real level comes from the charger, only while the pen is docked.

Not tested on the tablet yet. To test:

```sh
# 1. The driver is bound. Expect the "driver" link.
ls -l /sys/bus/i2c/devices/*-0028/
# 2. With the pen on the dock for 5 s: PRESENT=1, STATUS=Charging or Full, CAPACITY.
cat /sys/class/power_supply/ctn730-stylus/uevent
# 3. Take the pen off: after a few seconds PRESENT=0 and no CAPACITY.
# 4. No "restarting the charger", no "giving up". The interrupt count stops growing without a pen.
journalctl -k -b | grep -i ctn730; grep ctn730 /proc/interrupts
```

If the chip gives no sign of life, look at the reset line (GPIO 84) first. Its polarity comes from Lenovo's source and was not measured.

## Coloured messages at boot

Plymouth shows kernel messages of priority 4 (warning, orange) and lower (error, red) in the details view. Hiding them hides real faults too, so each one was traced to its source. `sudo dmesg -l emerg,alert,crit,err,warn | wc -l` went from **1178 to 6** between the images `sens1` and `quiet1`, and `/proc/sys/kernel/tainted` is 0.

| Message | Cause | Change |
|---|---|---|
| `DSI PLL(0) lock failed`, 12 clock warnings with a backtrace | The clock core enabled the parent of a clock that got its parent late, and simplefb held clocks of a PLL that nobody could enable yet | 0053, 0054 |
| `smpf1` not found, two failed `pmic-spmi` probes with a backtrace | The DT described a PM8009 that this tablet does not have | 0054 |
| `supply … not found, using dummy regulator` | PCIe PHY: supplies missing in the DT. The rest: optional supplies that the drivers asked for as if they were required | 0054, 0056 |
| `[NVT-ts-spi] …` | Information logged as errors | 0055 |
| `isr: tx_sig`, `phy driver is not ready`, `Returned feature report did not match`, `HCI_IBS_WAKE_ACK in tx state 0` | Normal events | 0057 |
| `reserved memory is beyond device's set DMA address range` | fastrpc set its DMA mask too late | 0058 |
| `Unsorted reg_defaults` | rx_macro joins two tables | 0059 |
| `loading out-of-tree module` | The NPU driver was built outside the tree | `npu/into-kernel.sh` |
| `TB371FC-R38B …` | A line written to `/dev/kmsg` without a level is a warning | `boot/init` writes `<6>` |
| `… is marked executable` | exFAT makes all files executable | `boot/init` corrects the unit files it copies from the card |

What is left:

- `Kernel image misaligned`: the boot loader does it.
- `ITS: No ITS available`: true for this SoC.
- Three `Not disabling unused …`: what `clk_ignore_unused` and its relatives on the command line ask for.
- `Bluetooth: hci0: Frame reassembly failed (-84)`: once in the first boot of `quiet1`, not in the 7 boots before it. Most likely noise on the line while the chip powers up (not proven); its setup finished normally after it.

How to do it again:

1. Which supplies exist is in the command DB, `/sys/kernel/debug/cmd-db`. An address that is not there does not exist on the board.
2. Clock core changes: build with `CLK_KUNIT_TEST` for QEMU's `virt` machine. Without `KUNIT_AUTORUN_ENABLED` the tests are built in but do not run; pass `kunit.enable=1 kunit.autorun=1` and look for `ok` lines. No output is not a pass.
3. After such a change look at what it touched, not only at the log: picture, Wi-Fi, Bluetooth, keyboard cover, cameras, sensors, NPU.

## Slow shutdown

**Seen:** turning off or restarting Fedora took one to two minutes. The journal of one shutdown had 63 s, most of it in two gaps of 40 s and 16 s.

**Cause:** our own debug aid, not the port. `serial-getty@ttyGS0` logged root in on the USB serial port by itself. Its `login` and `bash` ignored SIGTERM, so systemd waited for its stop timeout, and after the kill they stayed stuck for some seconds more. Stopping only that unit by hand took 48 s, which reproduces it.

**Fix (2026-12-30):** the automatic login and the drop-in that started it are gone from the card. A restart after the change took about 20 s from the command until USB went away (before: 1 to 2 minutes).

**How to look for the next one:**

1. `journalctl -b -1 -o short-monotonic | tail -n 300`, and look for gaps of more than a few seconds.
2. The lines right after a gap name the unit: `State 'stop-sigterm' timed out. Killing.` or `Stopping timed out`.
3. Stop that unit alone in a running system with `time systemctl stop UNIT`. If this is slow too, the unit is the cause. Fix that unit; do not lower the timeout for all.

If you need a root shell on USB serial for a debug session, remove it afterwards.

## SDXC initialisation after a warm restart (2027-01-02)

On a TB371FC with a SanDisk SR256, Android could read the card but
recovery 7.3.11 twice failed with `mmc0: error -84 writing Cache Enable
bit`. The first attempt recorded command and data CRC errors and the
second a data CRC error. Linux `drivers/mmc/core/sd.c` enables the cache
through the SD extension register write (CMD49) after selecting bus speed.
The absent block device explains both the empty menu and the unconsumed
`bootmenu.once`. The previous OS in this run was Android.

On the unmounted, childless SDCC2 host, a retry with SDR104 and DDR50
removed from `mmc0/caps` (`405f020f` → `4047020f`) reached SDR50 at
100 MHz with 1.8 V signalling. Reading the entire 38,699,008-byte v83
image from read-only exFAT produced Android's digest and no CRC errors.
Patch 0098 moves that choice to the board DT before enumeration. Its
`sdhci-caps-mask` high cell clears bits 1 and 2 of `CAPABILITIES_1`.
This also limits Linux systems that inherit this controller. The card
keeps the CMD11 handshake, redriver sequencing and integrity checks.
This experiment did not measure the physical waveform or prove which
component limits timing margin.

### Recovery and COM checks

On 2027-01-02 the tablet booted the 7.3.11-tb371fc.97 release kernel
with the board mask above, the rebuilt menu from `c82233b` and saved
`debug=1`. Three consecutive recovery-to-recovery warm restarts each
reached the menu on `simplefb`. The init log placed the serial shell launch
before the card mount and `touch /run/stay` stopped the countdown. On each boot the
host reported `4047020f`, SDR50, 100 MHz, four lines, 1.80 V signalling
and 2.9–3.0 V VDD. All three full v83 image reads matched the Android
digest. Command and data CRC and timeout counters were zero on each boot.
Writing `macos` to `/run/bootmenu.once` then launched the registered
entry and UniXNU began reading the card.

Two further orderly macOS v83 restarts into this recovery produced the
same SDR50 parameters, zero command/data CRC errors and timeouts and a
matching full v83 digest. The macOS image in both runs predates UniXNU's
SDCC2 power-down change. These five restarts exercise the recovery fix.

The next three successful warm returns came from v83, recovery and
UniXNU `owner-01`, respectively. The last one used the shutdown hook
from `e3d2a7e` and reached a logged-in macOS 27.3 desktop before an
orderly restart. All eight runs reached the same SDR50 configuration,
passed the full v83 checksum and recorded zero command and data CRC
errors and timeouts. The controller settings describe the Linux probe.
The outgoing rail voltages still need electrical measurement.

A second orderly `owner-01` restart with the updated Wi-Fi root and
one additional recovery restart brought the total to ten (five from
recovery, three from v83 and two from `owner-01`). Both passed the
same checks with `debug=1`. The former logged a single missing command
completion during the preceding macOS startup. Linux read back all
38,699,008 bytes of the reference image correctly on both returns.

By 2027-01-03 (UTC+8), seven returns from recovery, three from v83,
two from `owner-01` and one each from `owner-smc-01` and `owner-smc-03`
had passed all 14 first probes and reference reads. On the four most
recent returns, `debug=1` exposed the shell before mount, caps remained
`4047020f`, and CRC and timeout counters stayed at zero. `owner-smc-03`
also logged one missing command completion during its own macOS startup.

Two more restarts from recovery and three from macOS `owner-smc-04`
brought the total to 19 first-probe successes. Each returned at SDR50,
100 MHz, four lines, 1.80 V signalling and 2.9–3.0 V VDD. Each matched
the full reference digest with all four CRC and timeout counters at
zero. The three macOS boots logged 1, 1 and 0 commands without a
completion bit during their own card initialization.

An independent Linux 7.3.11 source build produced 994 in-tree modules.
The rebuilt DTB with patch 0098 matched the separately compiled board DTB
byte for byte (SHA-256 `0db11c453357b43f06a0da4e5192b0179bc5cc1264d7c953db2e2ef3c2544214`).
The source-built `Image` had SHA-256
`ddcb56148a093ad470f4fc8ee3cd50ece56e95152115b1efcfcc0114cb5d04f0`.
The recovery used on the tablet kept the release kernel and its 996
matching signed modules.

On the Linux workstation, ModemManager probed the new ACM ports with
AT and QCDM traffic for about 25 seconds. During that interval a second
reader could consume part of the console reply. The following rule in
`/run/udev/rules.d/77-tb371fc-com.rules` worked for this session. It
matches the recovery manufacturer's string as well as the USB IDs because
other Linux gadgets use the same IDs.

```udev
SUBSYSTEM=="tty", KERNEL=="ttyACM*", ATTRS{idVendor}=="1d6b", ATTRS{idProduct}=="0104", ATTRS{manufacturer}=="TB371FC", ENV{ID_MM_DEVICE_IGNORE}="1", ENV{ID_MM_PORT_IGNORE}="1"
SUBSYSTEM=="tty", KERNEL=="ttyACM*", ATTRS{idVendor}=="1209", ATTRS{idProduct}=="371f", ATTRS{manufacturer}=="TB371FC", ENV{ID_MM_DEVICE_IGNORE}="1", ENV{ID_MM_PORT_IGNORE}="1"
```

The second rule follows the tablet into UniXNU. Both ignore properties
were present after enumeration with each USB ID pair.

Run `udevadm control --reload-rules` before the next enumeration. Check
both `ID_MM_*_IGNORE=1` properties with `udevadm info -q property -n
/dev/ttyACM0` and repeat for the log port, adjusting the port numbers
for the host. Use one reader per port. The workstation rule lasts until
the workstation reboots. The menu's own debug setting lives in recovery.
