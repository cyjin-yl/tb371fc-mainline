# Silent hang: handoff (2026-12-20, 13:56)

Where the investigation of the TB371FC silent freeze on 7.3.9 stands. Each step's detail is in [debugging.md](debugging.md).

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
- **Synthetic reproducer found (14:34):** `memstress.py 150 240 churn`, then `tlbstorm.py` plus `membw.py` together, with gdm stopped, freezes at once. See debugging.md, "all1". Next: split tlbstorm from membw.
  - If it freezes: the CPU, cache, interconnect or DDR path under all-core memory traffic. Then compare with fewer cores and with big cores only.
  - If it survives: add memstress on top, then try a non-Firefox multi-process load.

## Restore when done

- `/etc/gdm/custom.conf` from `custom.conf.tb-bak`;
- `~/.config/monitors.xml` from `monitors.xml.tb-bak-144`;
- `/root/hangwatch.orig`;
- `/etc/systemd/system.conf.d/tb-wdt.conf`;
- testprep effects;
- tablet debug files (`/root/*.py`);
- the `msm.shrinker_off` debug patch in the linux-7.3.9 tree (uncommitted);
- the serial root shell.
