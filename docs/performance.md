# Performance

What limits speed and smoothness on the tablet, what changes, and how to measure it. Each statement says how it is known: **measured** on the tablet, **source** (read in the kernel, the vendor tables or Mesa/Mutter), or **inferred**. No change below has run on the tablet yet, except the two `mainline-7.3` patches.

Limits: no clock or voltage above what the vendor ships for this chip, and frequencies only from the hardware lookup table or the vendor table.

## Baseline

Measured on image sd1 (7.3.10, HZ=250, Fedora 45 / GNOME 51).

| What | State |
|---|---|
| CPU top clocks | 1804.8 / 2419.2 / 2841.6 MHz (CPU0–3 / 4–6 / 7), schedutil, 1 ms rate limit, no boost frequency listed |
| CPU capacity | 284 / 871 / 1024 |
| GPU clocks | 305 to 670 MHz, all available; 83 % of the time at 305, 13 % at 670, about 8900 changes in 30 min |
| L3, DDR | L3 follows the CPU clock; both bandwidth monitors bound; about 5.4 GB/s requested from DDR at idle |
| UFS | 37.5 / 300 MHz, but held on for the whole session by `boot/init` |
| SD card | SDR104, bfq; a btrfs scrub read 56 MiB/s |
| Temperatures | CPU 43 °C, GPU 40 °C at light load |

There are no benchmark numbers yet. The first `tbperf` run on image sd1 is the baseline.

The normal image is already free of heavy debug options (source: the expanded config): no ftrace, kprobes, KASAN, KFENCE, lock debugging, list debugging or init-on-alloc.

## Causes

### CPU 7 stops at 2.84 GHz, not 3.19

`qcom-cpufreq-hw` disables every OPP of the DT and enables again only those that the hardware lookup table lists. A table row without a DT entry is dropped (source). `sm8250.dtsi` has 2841.6 and 3091.2 MHz (Snapdragon 865+), but not 3187.2 MHz (Snapdragon 870). Patch 0030 adds it. The voltage comes from the hardware table.

That the table of this tablet has the row is **inferred** from the chip's specification. Without the row, the patch does nothing. To confirm on an image without the patch:

    dmesg | grep -E 'Voltage update failed|failed to update OPP'

If the row is marked "one active core" (turbo), it becomes a boost frequency. `cpufreq/boost=1` is then not enough, because schedutil takes its reference from the clock without boost (source). The variant `cpu7-turbo` is for that case only.

### Nobody requests memory bandwidth for the GPU

The GPU node of `sm8250.dtsi` has no interconnect path, and the driver sends the A650's power controller a bandwidth table with only an "off" entry (source). The GPU gets whatever the CPUs, the display and the bandwidth monitors happen to request. This should cost most when the GPU is busy and the CPUs are slow: blur, scrolling, the first frames of an animation (inferred). Variant `gpu-bw` adds the vendor's LPDDR5 levels.

670 MHz is the top of the public vendor table (source). The 683 MHz once seen on Android is unexplained.

### Pseudo-NMI costs time on every interrupt unmask

This tablet runs it with "forced ICC_PMR_EL1 synchronisation" (measured, [debugging.md](debugging.md)): every unmask waits on a `dsb sy`. It was for hang reports. It is now only in `cmdline-debug.txt`.

### CPU requests keep DDR up while all CPUs sleep

The CPU paths have tag 0, which counts as "always", so the last request also applies in the sleep set (source). The vendor and current mainline use active-only. It should only help the battery, and it needs `gpu-bw`. Both bandwidth monitors already vote active-only, and neither the GPU nor the SD controller has a vote of its own. While all CPUs sleep, the CPU request is therefore the floor these two run on, next to what the display and USB ask for (source). Taking it away first could slow frames that wait for the GPU. So it is the variant `cpu-ddr-ao`, and `build.sh` refuses it without `gpu-bw`. The SD controller still has no vote then: compare the SD results.

### The display patches were not in the build

`tools/build.sh` skipped `patches/mainline-7.3`, so a build from this repository lacked them. Images packed from the maintained kernel tree, probably including sd1, have them already: expect no difference to those. Without 0001, the DPU's bandwidth check and clock use the previous frame, and one frame over the limit makes every later commit fail (seen with `planestorm`). Both patches were verified on the tablet earlier.

### Runnable real-time tasks force the top CPU clock

Without utilisation clamping, a runnable RT task (threaded interrupts, audio) makes schedutil ask for the maximum (source). `CONFIG_UCLAMP_TASK` is on now. It changes nothing until the sysctl below is set.

### Storage and memory

- Each unmap of an SD or Wi-Fi buffer waits for an SMMU invalidation (source; 6154 in one 8 MiB write, measured). DMA-FQ batches them.
- The vendor kernel limits CPU idle latency to 44 µs during SD transfers, mainline does not. The deepest cluster state takes 6.6 ms to leave (source). Whether that slows small reads is what the "44 us" lines of `tbperf` show. If they are clearly better, the fix is a latency request in `sdhci-msm`.
- The classic LRU is used for reclaim. The multi-gen LRU usually needs less CPU under pressure.
- About 1 GB of dirty data can wait for a slow card, and an `fsync` then waits with it.

## Plan

`tools/build.sh` builds image 1. `PERF="name ..."` adds variants: patches in `patches/perf/NAME`, options in `configs/perf/NAME.config`, command line words in `configs/perf/NAME.cmdline`. `mkimage.sh` takes the command line words from the same build.

### Image 1: low risk

    tools/build.sh linux out

| Change | Expect | Risk |
|---|---|---|
| 0030: 3187.2 MHz for CPU 7 | up to 12 % for one busy thread, if the row exists | more heat at the top step, see below |
| 0033: no kernel flags in the board DT | none; needed to test the flags later | none: the image has the same flags |
| `mainline-7.3` 0001 and 0002 | nothing new if the old image had them | low, tested before |
| No pseudo-NMI | cheaper interrupts and locks | a hang reports less |
| `loglevel=4`, no `ignore_loglevel` | faster boot; `dmesg` keeps everything | none |
| `UCLAMP_TASK` | none by itself | low |

**Heat at 3.19 GHz.** What limits it (source): the kernel lowers the clocks of CPUs 4 to 7 when a sensor of theirs reaches 90 °C, and powers off at 110 °C. The clock hardware can also throttle by itself, but the limits it uses come from the firmware, and mainline sets none for this chip. There is no battery current limit and no case temperature limit. On earlier all-core loads, CPUs 4 to 7 already sat at 86 to 92 °C (measured, [debugging.md](debugging.md)), so 0030 cannot help there: it is for one or two busy threads. Do the first runs with the battery above 50 %. To go back without a new image:

    echo 2841600 > /sys/devices/system/cpu/cpufreq/policy7/scaling_max_freq

### Image 2: after image 1 is stable

    PERF="gpu-bw lru-gen ufs-pm" tools/build.sh linux out

| Variant | Expect | Risk and extra test |
|---|---|---|
| `gpu-bw` | more GPU speed when memory limits it | a bandwidth request with each GPU clock change. Repeat the Ctrl+Tab test; `interconnect_summary` must list `3d00000.gpu` |
| `lru-gen` | fewer stalls with little free memory | changes the reclaim path. Repeat [hang-testing.md](hang-testing.md). Off switch: `echo 0 > /sys/kernel/mm/lru_gen/enabled` |
| `ufs-pm` | less heat; UFS may sleep | why the hold was added is only noted as a test ("r33 discriminator"). Watch for `ufshcd` errors, and suspend once |

The three act on different things, so one image can hold them all. If something breaks, build without one of them.

### Image 3: one experiment for each image

Add one name to the list of image 2.

| Variant | Question |
|---|---|
| `cpu-ddr-ao` | less power with the screen on and little to do? The memory-limited GPU test and the SD test must not get worse |
| `cpu7-turbo` | only if 3187200 shows up in `scaling_boost_frequencies` |
| `cpu7-ddr-top` | does DDR at 2736 MHz (vendor LPDDR5 table) for CPU 7's top steps lower the latency enough to pay for the power? |
| `hz1000` | steadier frames under CPU load? More timer interrupts |
| `unused-regulators`, `unused-domains`, `unused-clocks` | in this order. Drops one `*_ignore_unused` flag. The clocks are the risky one: check display, touch, audio, camera, Wi-Fi, USB and suspend |

The last three and `ufs-pm` need no new kernel. `CMDLINE_PERF` replaces the whole list, so name the older ones too:

    CMDLINE_PERF="ufs-pm unused-regulators" tools/mkimage.sh out ramdisk.cpio.gz test.img

### Settings in Fedora

In `settings/perf/`, none installed by the build. Try them one at a time, by hand first.

| File | Goes to | Try by hand (root) |
|---|---|---|
| `sysctl.d/60-tb371fc-writeback.conf` | `/etc/sysctl.d/` | `sysctl -p FILE` |
| `udev/60-tb371fc-dma-fq.rules` | `/etc/udev/rules.d/` | `echo DMA-FQ > /sys/bus/platform/devices/8804000.mmc/iommu_group/type` (back only by reboot) |
| `tmpfiles.d/60-tb371fc-thp64k.conf` | `/etc/tmpfiles.d/` | `echo always > /sys/kernel/mm/transparent_hugepage/hugepages-64kB/enabled` |

The udev rule has not been tried. After a boot with it, `cat` the `type` file: it must say `DMA-FQ`.

The real-time clamp moved to `settings/pacing/`, which belongs with the shell clamp: [frame-pacing.md](frame-pacing.md).

GPU polling can be tried after `gpu-bw`: `echo 20 > /sys/class/devfreq/3d00000.gpu/polling_interval` (default 50 ms, 6 frames at 120 Hz).

### Not in this plan

- **Mutter frame deadlines.** Mutter 51 waits for the GPU fence itself and never tells the kernel when the frame is due, so the kernel's deadline boost cannot work (source). That needs a Mutter patch.
- **Thermal zones for the case.** The board DT has none, so nothing in the kernel protects against a hot case. Watch this in the 10-minute run with 3.19 GHz.
- **Left as they are:** schedutil's rate limit, LLCC and L3 tables, bfq, read-ahead, zstd zram, CPU errata workarounds, GPU preemption and idle clamp.

## Measure

`tools/perf/tbperf.py` needs Python, and `tbperf-load`, a static program:

    aarch64-linux-gnu-gcc -O3 -mcpu=cortex-a76 -static -pthread tools/perf/tbperf-load.c -o tools/perf/tbperf-load

Copy both to the tablet. Use the same `tbperf-load` for every run. Without it, the script builds one if the tablet has gcc.

    tbperf.py run --label sd1 -o sd1-1.json      # as the desktop user, on the desktop
    sudo tbperf.py run --only sd,gpu -o sd1-root.json
    tbperf.py compare sd1-1.json image1-1.json
    tbperf.py sustain 10 -o sd1-heat.json        # stay with it

A full run is planned for about a minute; the first one also writes a 256 MiB test file to `~/.cache/tbperf`.

| Part | Shows |
|---|---|
| cpu | integer and float speed for one core of each cluster, each cluster and all cores; the real clock, from a chain of dependent additions (one per cycle) and from the cycle counter |
| mem | read, write and copy bandwidth; latency in 2 MiB and 64 MiB |
| sd | 4k random reads at depth 1 and 8, 1M sequential reads, O_DIRECT. As root also with the vendor's 44 µs idle limit |
| gpu | full-screen frames without a window: one shader limited by memory, one by the GPU clock, with the share of time at each clock. As root also the GPU's bandwidth request |
| pacing | a maximised GTK 4 window, timed by the compositor, idle and with all CPUs busy: average, **1% low** (the mean rate of the slowest 1 % of frames), missed refreshes, longest frame |

For a fair comparison:

- same brightness, refresh rate and charger state, screen on, nothing else running, start below about 45 °C;
- three runs of each image. Changes under about 3 % are noise. The 1% low varies more;
- battery power counts only off the charger. The gauge averages, so short parts mean little. For idle power, read it over 10 minutes.

What the results decide:

- `cpu7 clock` near 3187 MHz: 0030 works. If it stays at 2841, look at the `dmesg` lines above.
- The memory-limited GPU test gains and the shader-limited one does not: `gpu-bw` does what it should. Before image 2, run the GPU part once with all CPUs on the `performance` governor. If the memory-limited result rises, the diagnosis is right.
- `sustain` falls over 10 minutes: the top clock is not sustainable, and lower temperatures matter more than another step.

`sustain` stops by itself at 100 °C (CPU), 95 °C (GPU and other chip sensors) or 45 °C (battery). It cannot see the case temperature.

The JSON has no host name, serial number or full command line (Android's bootloader puts the serial number there).

**Never read** the whole QFPROM, `/dev/mem`, or register dumps in debugfs (`regmap` of qdsp6ss or npucc) for a benchmark; the tablet can hang. With the NPU clock driver loaded, that includes `clk_summary`.

### Worth reading in Android

These are plain reads, on a rooted shell:

    cd /sys/devices/system/cpu/cpufreq/policy7
    cat scaling_available_frequencies scaling_boost_frequencies cpuinfo_max_freq
    cat /sys/class/kgsl/kgsl-3d0/gpu_available_frequencies

- 3187200 in the first list: the row exists, and 0030 is enough.
- 3187200 in the boost list: `cpu7-turbo` may be needed. The vendor driver marks more rows as boost than mainline does, so image 1 decides.
- A GPU clock above 670 MHz: only then is there a vendor level to add, with its voltage from Lenovo's table.
