<!-- Copied from TB371FC-6.12 docs/NPU_PORT.md (2026-12-18); maintained here from now on. -->

# SM8250 NPU (NPU230) port

Status: **not working on Linux yet.** This page records what the stock system uses and where the downstream source lives. It also lays out the mainline-shaped port plan.
Firmware stays on the device: it is read from the tablet's `modem`/`firmware_mnt` partition at run time and is never committed.

## Port status

| Piece | State | Where |
|---|---|---|
| NPU clock controller (`npucc`) | Written for 7.3.9; builds (arm64 gcc, `W=1`, `-Werror`); binding and sm8250 DTBs pass `dt_binding_check` / `CHECK_DTBS`. **Probes on the tablet (2026-12-23, 7.3.10, image `clean4`)**: loaded by hand, no hang, all clocks registered, and the GDSC shows as off. PLL rates read back as 600 (PLL0), 1500 (PLL1) and 300 MHz (Q6SS). Since then the GDSC and all clocks have been switched on too, see "State on the tablet". | [`patches/npu/`](../patches/npu/) 0001–0003 |
| Firmware start (PAS 23) | **works** with the first bring-up driver; see "State on the tablet". It is part of the NPU driver, because the host must power the block and write the queue table before the firmware starts. | |
| DRM accel driver: buffers, networks, jobs, recovery, power management | works on the tablet, also with networks of the open compiler (2026-12-24) | `npu/`, see "The driver" |

Notes on `npucc` (details in the patch commit messages):
- Per-clock `vdd_cx` voting is dropped. The controller sits on CX through `power-domains`/`required-opps`. CX levels per NPU power level belong in the consumer's OPP table.
- `CAL_HM1` follows `CAL_HM0` through the shared PLL0/CRC divider and does not use downstream's dependent RCG ops. Its branches hang off the `CAL_HM1` RCG; downstream put them under `CAL_HM0`. Check this on hardware.
- The `qdsp6ss` (0x9800000) and `qdsp6ss_pll` (0x9810000) regions sit inside the range of the stock PIL node. The future PAS node must not map them. They can be written with the NPU GDSC off: the driver configures the Q6SS PLL at probe, and that did not hang the tablet.
- The patches carry no `Signed-off-by`; the submitter adds their own.

## What stock Android has

| Piece | Stock |
|---|---|
| Firmware | `/vendor/firmware_mnt/image/npu.mdt` + `npu.b00`…`npu.b06`, loaded by TZ PIL. Peripheral auth id (PAS) **23**, carveout `npu_mem@86900000` (5 MiB). The PIL node is `qcom,pil-tz-generic` at `0x9800000` (size `0x800000`), with an smem force-stop state. |
| Driver | `qcom,msm_npu@9800000`, compatible `qcom,msm-npu`, char device `/dev/msm_npu` |
| Registers | `tcm` 0x9900000/0x20000, `core` 0x99f0000/0x10000, `cc` 0x9980000/0x10000, `apss_shared` 0x17c00000, `tcsr` 0x1f40000 |
| IRQs | error, wdg_bite, ipc, general (GIC SPI 0x16c, 0x16e, 0x170, 0x16d) |
| Mailboxes | IPCC: `ipcc-glink`, `ipcc-smp2p`, `ipcc-ping` |
| Clocks | 28 clocks from `qcom,npucc-kona-v2` (0x9980000: cc, qdsp6ss, qdsp6ss_pll) plus GCC NPU clocks |
| Power | `vdd` (NPU GDSC) and `vdd_cx` (RPMh CX level), five `npu-pwrlevels`, and bandwidth votes NPU→LLCC→DDR |
| IOMMU | apps_smmu SIDs 0x1081, 0x1082, 0x10a1, 0x10a2 |
| User space | `libnpu.so`, `libhta_hexagon_runtime.so` (Android, bionic) |

## Mainline 6.12

- The DT has the `npu_mem` reserved region, the `npu_noc` interconnect and the NPU thermal zones only.
- No NPU clock controller and no NPU driver. `drivers/accel` has qaic, ivpu and habanalabs, none of them for this block.

## Downstream source

The source used is the public GPL-2.0 tree `LineageOS/android_kernel_xiaomi_sm8250` (branch `lineage-22.2`), from these paths:

- `drivers/media/platform/msm/npu/`: `npu_dev.c` (2713 lines: probe, power, ioctl), `npu_mgr.c` (3057: firmware state machine, network load/exec), `npu_host_ipc.c` (475: command/message queues in TCM), `npu_hw_access.c` (432)
- `drivers/clk/qcom/npucc-kona.c` (1315 lines, 42 clocks, `qcom,npucc-kona{,-v2}`)
- `include/uapi/linux/msm_npu.h` (ioctls `GET_INFO`, `MAP_BUF`, `UNMAP_BUF`, `LOAD_NETWORK{,_V2}`, `UNLOAD_NETWORK`, `EXEC_NETWORK{,_V2}`, `RECEIVE_EVENT`, `SET_PROP`, `GET_PROP`)
- `arch/arm64/boot/dts/vendor/qcom/kona-npu.dtsi`

How it works:
1. `subsystem_get("npu")` asks TZ to authenticate and start the firmware.
2. The driver turns on the "post-PIL" clocks.
3. It polls `REG_NPU_FW_CTRL_STATUS` in TCM for `MAIN_THREAD_READY`.
4. Commands go through ring queues in TCM. Each doorbell is an IPCC signal, and replies arrive on the `ipc` IRQ.
5. Networks are buffers that user space has already compiled. The driver only maps them (dma-buf through the SMMU) and passes their IOVAs to the firmware.

## Port plan (mainline-shaped, no downstream frameworks)

| Downstream | Replacement |
|---|---|
| `npucc-kona.c` (msm clk framework) | new `drivers/clk/qcom/npucc-sm8250.c` using mainline `clk-alpha-pll`, `clk-rcg2`, `clk-branch` and `gdsc`. Same register offsets, with a `qcom,sm8250-npucc` binding. |
| `subsystem_get("npu")` / PIL | `qcom_q6v5_pas`-style remoteproc entry: `qcom,sm8250-npu-pas`, `pas_id = 23`, `firmware = "qcom/sm8250/<board>/npu.mdt"`, `npu_mem` carveout, smem stop state |
| `msm-bus` / `devfreq_devbw` votes | `icc_set_bw()` through the mainline sm8250 interconnect provider (`npu_noc` is already in the DT; check the exact path endpoints against the downstream `src-dst-ports`) |
| `msm_dma_iommu_mapping` | `dma_buf_attach` + `dma_buf_map_attachment` against the NPU device's IOMMU domain |
| IPCC bridge mailbox | mainline `qcom-ipcc` mailbox client |
| char device `/dev/msm_npu` | `drivers/accel/qcom_npu/` (DRM accel node `/dev/accel/accelN`). New DRM-style ioctls, see "One interface for Linux and Android". The network format stays that of the firmware. |

## State on the tablet (2026-12-23, 7.3.10, image `clean4`)

Tried with the single-file bring-up driver that `npu/npu_fw.c` comes from, and a run-time overlay, no new boot image needed.

| Step | Result |
|---|---|
| CX, GDSC and all 28 clocks on, no firmware | works, registers and TCM readable, off again works |
| Firmware start (PAS 23, split `npu.mdt`/`npu.b0x` from the tablet's own modem partition) | **works**: `MAIN_THREAD_READY` 52 ms after the request, status `0x6b` |
| Power level message on the high priority queue | acknowledged (status `0x1806b`) |
| Loopback command | 3 of 3 answered, reply data equal, by interrupt |
| Firmware stop | works, GDSC goes off |
| Second start without reloading the clock driver | **fixed**, 5 of 5 start/loopback/stop cycles (05:12, same RCG settings each time). Before: `npu_cc_pll0 failed to enable!` (-110). Cause measured (05:07): after the firmware stop, PLL0, PLL1 (L, calibration L, mode) and the four CRC registers read 0. Stopping the firmware resets the clock controller, and the driver wrote these settings only at probe. Power on/off without firmware keeps them. Fix: `npucc-sm8250` configures a reset PLL again in its prepare step (the downstream driver does the same), and the NPU driver switches clocks and GDSC off *before* PAS shutdown, so that the shared RCGs save their settings while they are still valid. |
| Property queries (`cat props`, 05:14) | the firmware answers without a network loaded. `fw_caps` (0x1005): status 0, 8 values `2007 80000005 0 0 0 0 0 0` (meaning not known). `dcvs_mode` 0, `dcvs_mode_max` 5. `hw_version`, `fw_version` and `clk_gating_mode` return status 0x2714 (10004) with no values, so probably not supported by this firmware. |
| Load and run a network | **not done**, needs buffers in the driver and a compiled network |

The sequence now also waits for the DSP core's power controller to go off (TCSR `0x01f7700c` bit 0) before the clocks stop, and reports power level 1, the lowest one in the downstream DT.

Open before networks can run:
1. **A compiled network.** The firmware takes only networks compiled for it (ACO). The format is not public. An open compiler for a few operations now exists, see "The open compiler". See "Getting a compiled network" below.
2. **Upstream rule:** DRM drivers need a real open user space before they can be merged. Until there is one, the driver stays out of tree and its ioctls are unstable.
3. The new driver on the tablet: see "The driver".

Lessons:
- `qcom_scm_pas_supported()` returns 0 on this TrustZone for every image, also for the ADSP and CDSP that are running. Do not use it as a check.
- **Do not dump the whole NPU clock controller through regmap debugfs.** The tablet stopped responding during a command that did this with the NPU off and then reloaded the clock driver. Which of the two did it is not known. Read single registers, with the GDSC on.
- Do not reload `npucc-sm8250` after the firmware has run: probe writes to the Q6SS PLL with the GDSC off, which is only known to be safe before the first firmware start. Reboot to test a new clock driver.
- The boot DTB has no `__symbols__`, and nodes nobody refers to have no phandle. `npu/npu-overlay-test.c` gives them fixed ones. The other numbers in `npu/npu-overlay.dts` belong to one DTB: check them in `/proc/device-tree`.

In an image: [`npu/into-kernel.sh LINUX`](../npu/into-kernel.sh) puts the driver into the kernel tree before the build.

How to try it without a new image:
1. Build `npu/` with `make M=...` against the running kernel's build tree and sign both modules.
2. Copy `npu.*` from the read-only mounted modem partition to `<dir>/qcom/sm8250/lenovo/tb371fc/` and the compiled overlay to `<dir>/npu-test.dtbo`. Write `<dir>` to `/sys/module/firmware_class/parameters/path`. Keep `<dir>` under `/run`; the firmware is never committed.
3. `modprobe npucc-sm8250`, then `insmod` the driver and the overlay module.
4. In `/sys/kernel/debug/npu`: `echo 1 > boot`, `echo 1 > ping`, `cat state`, `echo 0 > boot`.

Order of work:
1. **Clock controller:** ported (`patches/npu/`, probes on the device). On the tablet `/etc/modprobe.d/tb-npucc.conf` keeps it from loading by itself; use `modprobe npucc-sm8250`. Next, check against stock that the NPU GDSC turns on and that `npu_core_clk` runs. Do the read-only checks first.
2. **Firmware start (done):** boot the firmware and read `FW_CTRL_STATUS` in TCM for `MAIN_THREAD_READY`. This is the first proof the block is alive.
3. **IPC (loopback done):** the `GET_INFO`/properties round trip is next.
4. **Buffer mapping and network load/exec**, then the thermal and power levels.

## The driver

An out-of-tree DRM accel driver in `npu/`, one module `qcom_npu.ko`. The interface is still unstable.

| File | Content |
|---|---|
| `qcom_npu_accel.h` | the ioctls, for user space too |
| `qcom_npu_debug.h` | one more ioctl for replays, off by default, not part of the interface |
| `npu_drv.c` | DRM device, `GET_PARAM`, power management, debugfs, probe |
| `npu_fw.c` | power, queues, interrupts, firmware start, stop and recovery |
| `npu_gem.c` | buffers |
| `npu_job.c` | networks and jobs |
| `tools/npu-test.c` | test program, only libc and kernel headers |

How it behaves:
- One open client at a time (`EBUSY` for the second), because all networks share one address space and addresses inside a network cannot be checked. Closing the node ends the mapping of every buffer for the NPU, also of buffers that another process still holds as a dma-buf.
- The driver refuses to start without an SMMU domain that translates (`iommu.passthrough=1`), because a network could then reach physical memory.
- A job waits for its input fence. Closing the node ends that wait and cancels the jobs that have not started; only the running job is waited for.
- The firmware starts at the first use. One second after the last use it is stopped warm: it stays in memory and TrustZone is not involved. While a network is loaded it stays on.
- After a timeout, a watchdog bite or an error interrupt the firmware is stopped completely, all networks are lost, and waiting jobs fail. The next use starts it again.
- System suspend waits for the running job and stops the firmware. Networks are lost; load them again. If one was loaded, the firmware is stopped completely and the next start is a cold one, because it is not known if it would remember the network. The downstream driver never stops the firmware with a network loaded.

Who may open the node: the file mode is the only access control, and whoever may open it can load networks nobody has checked, crash the firmware and keep the only client slot. Give it to one group. The kernel creates the node with mode 0600, but systemd's default rules give accel nodes to `render` with mode 0666 (seen in Fedora on the tablet). A udev rule, for example `/etc/udev/rules.d/71-npu.rules`, with a group `npu` made by `groupadd -r npu`:

```
SUBSYSTEM=="accel", KERNEL=="accel*", DRIVERS=="qcom-npu", GROUP="npu", MODE="0660", TAG-="uaccess"
```

On Android the same in `ueventd.rc` (not tried; pick the group of the service that uses the NPU):

```
subsystem accel
    devname uevent_devname

/dev/accel/accel0    0660    system    system
```

debugfs, `/sys/kernel/debug/npu/`: `boot`, `ping`, `props`, `state` as before, `hold` (stay at the level for jobs), `force_cold` (every start goes through TrustZone) and `inject_timeout` (ignore the next reply).

Checked: `W=1`, sparse and checkpatch. The driver code also ran in a virtual machine with KASAN and lockdep, with the registers, clocks, TrustZone and firmware replaced by a simulation. That covers the locking, error paths, job order, suspend and unload. It says nothing about the hardware: the simulated firmware behaves as we think the real one does, and there was no SMMU. For "Buffers at chosen addresses" the simulation got an IOMMU: the kernel's own DMA API, address allocator and page table code, with a simulated TLB; only `arm-smmu` itself is missing.

Results on the tablet (2026-12-23 06:06–06:08, image `npu1`: 7.3.10 with `DRM_ACCEL=y`, the NPU node and `qcom_npu.ko` in the ramdisk):

| Step | Result |
| --- | --- |
| Boot with the NPU node, drivers not autoloaded | desktop, Wi-Fi, services normal, no new kernel errors |
| `modprobe npucc-sm8250`, `modprobe qcom_npu` | `/dev/accel/accel0` appears, firmware stays off, IOMMU group type `DMA` |
| Node mode | systemd's default is `0666 root:render`. Set to `0660 root:render` with a udev rule |
| `npu-test` | 0 failed: buffers up to 16 MiB contiguous below 4 GiB behind the real SMMU, dma-buf export and import, a buffer from the system heap, all argument checks |
| Cold start (`force_cold`) | 7 of 7, 56 to 67 ms, ping ok, properties as before |
| **Warm start** | 22 of 22, 7 to 11 ms (average 8 ms, cold average 62 ms), ping ok |
| Recovery (`inject_timeout`) | the ping times out, the driver stops the firmware, the next ping restarts it cold and works |
| `npu-test -f` | 0 failed; user space starts the firmware, it powers off by itself when idle |
| `rmmod` and load again | the node goes and comes back, cold start and ping ok |
| Firmware from `/usr/lib/firmware/qcom/sm8250/lenovo/tb371fc/` | ok, no firmware path setting needed |

Also run: the invalid network (`npu-test -L`, 06:09). The firmware **accepted** it (status 0), the unload worked and property reads and a ping still answered. So a successful load does not prove that a network is valid; a wrong one may only fail when it is executed. The test does not execute it.

Autoload (06:11): after a restart `npucc_sm8250` and `qcom_npu` load by themselves at about 8 s, the node has mode 0660 `root:render`, the firmware loads from `/usr/lib/firmware` (cold start 80 ms) and answers a ping.

Suspend (06:38, image `sd1`): `systemctl suspend` with `boot` at 1. The firmware was stopped, and after the resume it started warm (9 ms) and answered. Also ok after seven suspends with the NPU off.

Not run on the tablet: suspend with a network loaded, a crash or watchdog bite of the firmware, executing an invalid network, and any real network.

Test plan for the tablet, in this order; look at `dmesg` and `state` after each step:
1. `ls -l /dev/accel/accel0` and `getfacl`: only the group chosen above has access. Then `npu-test`: buffers and argument checks. Does not start the firmware.
2. `force_cold` on: `echo 1 > boot`, `ping`, `props`, then `echo 0 > boot`, `echo 1 > boot`, `ping`. `dmesg` must say `cold start` both times. This is the path that is known to work.
3. `force_cold` off: `echo 0 > boot`, `echo 1 > boot`, `ping`. **First test of the warm stop and start.**
4. `inject_timeout`, then `ping` twice: the first fails, the second must work. Then `echo 0 > boot`, else the next step cannot see the firmware stop.
5. `npu-test -f`, wait two seconds: `state` must say `loaded`, powered 0.
6. System suspend and resume, idle and with `boot` at 1. Needs the SD card fix (patch 0026) when the root is on the card.
7. Last, because it can crash the firmware: `npu-test -L` loads an invalid network.

Successful loads and runs were seen on 2026-12-23, see "Getting a compiled network". Not known: the meaning of the capability words, of the load flags (see "The open compiler on the tablet") and of the status codes, and if networks survive a warm stop (the driver assumes that they do not).

The overlay can be removed with the accel node or an exported dma-buf still open: the driver unmaps all buffers first. This was only tried in the simulation, so close them first on the tablet.

### Speed: power levels, memory bandwidth, system cache

**Works on the tablet since 2026-12-24 local time (image `pen1`), levels 1 to 4.** In the order of the test at the end of this section: rates and PLL lock as in the table, every replay 0 wrong bytes, no error line in `dmesg`, 40 to 43 °C. Level 4 ran 10,000 times in a row. Levels 6 and 7 were not tried.

Median (minimum) of one run, in ms, from `npu-replay -r 20 -b 200`:

| `max_level` | network `mid` | network `big` |
|---|---|---|
| 0, as before | 0.525 (0.464) | 1.414 (1.262) |
| 1 | 0.541 (0.460) | 1.406 (1.293) |
| 2 | 0.391 (0.344) | 1.097 (0.972) |
| 3 | 0.314 (0.275) | 0.870 (0.754) |
| **4** | **0.266 (0.235)** | **0.650 (0.569)** |

So level 4 takes about half the time of before. The time includes the driver and the wake-up of the program, and it varies: later series at level 4 with 1,000 and 10,000 runs had medians of 0.41 for `mid` and 0.70 to 0.83 for `big`. These are not the networks of the Android table below, so they do not say how we compare with stock.

`sys_cache` = 1 gives right results (12 replays, 2,000 timed runs). Medians 0.378 against 0.413 and 0.725 against 0.829 in one pair of series, with nearly the same minimum. That is within the spread between series, so no gain is shown and it stays off.

The table is the one for SM8250 v2 in the downstream device tree, with the rates that the clock driver really has. Rates in MHz.

| Level (`max_level`) | CX | `cal_hm0/1` | `core` | `llm` | `dsp_core` | Memory, MB/s |
|---|---|---|---|---|---|---|
| 1 LOWSVS | LOW_SVS | 300 | 100 | 100 | 300 | 1804 |
| 2 SVS | SVS | 406 | 200 | 200 | 400 | 3072 |
| 3 SVS_L1 | SVS_L1 | 533 | 333 | 214 | 500 | 6220 |
| **4 NOM, the default limit** | NOM | 730 | 429 | 300 | 660 | 7216 |
| 6 TURBO | TURBO | 920 | 500 | 300 | 800 | 8368 |
| 7 TURBO_L1 | TURBO_L1 | 1000 | 500 | 300 | 800 | 10944 |

- **Limit.** A fuse tells the stock driver how fast a chip may run. We do not read it, so 6 and 7 may be too much for this one. Only root can allow them: `/sys/module/qcom_npu/parameters/max_level` (mode 0600). The clocks above 4 are not known to be safe here.
- **Without levels.** `max_level` = 0, from the next firmware start on, is what the driver did before: rates of level 1, 100 MB/s, CX at TURBO all the time. `max_level` = 1 is not the same: CX goes down to LOW_SVS and jobs get 1804 MB/s. So if level 1 gives wrong results and 0 does not, look at the voltage first.
- **When.** Before a load or a run the driver goes to the highest allowed level and votes for its memory bandwidth. 100 ms after the last job it goes back to level 1 and 100 MB/s. Autosuspend comes later (1 s).
- **Order.** Up: CX, memory, tell the firmware what comes, clocks, check, tell the firmware that it is done. Down: tell, clocks, check, tell, then CX and memory. The clock framework does not vote for voltage, so the driver must.
- **Checks.** After each change every rate is read back, and the lock bits of PLL0 and PLL1 are read too, because the clock framework does not report a PLL that failed to lock. The PLL of the DSP cannot be checked this way; if it fails, the firmware does not answer.
- **Errors.** Firmware refuses a level: stay at the old one until the next start. Clock error: lowest level until the next start. If even that fails, or the firmware does not answer: stop it, networks are lost, as after a timeout. A job at a lower level than wanted is not an error.
- **Temperature.** The driver reads the zone `npu-thermal` before each job: from 85 °C at most level 3, from 95 °C level 1, back 5 °C below. Without a reading, at most level 2. Nothing changes in the middle of a job. This is not a cooling device: that needs `cooling-maps` in the device tree and so a new image. The stock limits are 100 °C and more; the zone in our device tree has one trip at 90 °C, which does nothing by itself.
- **The firmware asks for less** (notification 0x2000): a value of 1 to 6 lowers the level from the next job on. Other values mean no limit. It never raises the level. Not seen on the tablet yet.
- **System cache:** `sys_cache` (root, default off, from the next firmware start on). Mainline has the NPU slice for SM8250 (`LLCC_NPU`, number 23, 3 MB). The driver writes the number into the 20 cache registers as the GPL downstream driver does and activates the slice. Off by default until a replay on the tablet has shown right results and a gain.

debugfs: `state` shows level, limits, PLL registers and clock rates. `hold` = 1 goes to the level that a job would get and stays there when idle, `hold` = 0 ends that.

**Clock driver.** Reading `npucc-sm8250` against the downstream driver: changing PLL0 and the Q6SS PLL while they run works the same way in both. One bug, in `patches/npu/0002`: preparing PLL1 after a firmware stop also wrote the CRC registers of the CAL_HM clocks, which can be running from PLL0 by then. Downstream does that for PLL0 only. The patch is fixed, but that **needs a new image**. The driver also avoids the case, so it can be used with the old image: when level 3 or above is allowed, it prepares PLL1 at power on, before the CAL_HM clocks run. So if `max_level` goes from 1 or 2 to a higher one, level 3 and above work only from the next firmware start on.

Simulation (KASAN, lockdep): all levels up and down, the order of voltage, clocks and notifications, temperature, firmware limits, refused levels, failing clocks and PLLs, failing CX votes, crash at level 7, warm start, system cache. The voltage a rate needs is written in the simulation from the same downstream tables, so it cannot find an error in those.

Test on the tablet, one level at a time. For each level first the clocks without a network, then one run, then many:
1. `modprobe -r qcom_npu`, load the new module with `debug_map_at=31 max_level=0`. `npu-replay DIR`: 0 wrong bytes. This checks the module with the old power settings.
2. `max_level` = 1. In debugfs `echo 1 > boot; echo 1 > hold; cat state`: level, rates and PLL lock (bit 31 set, bit 22 clear) as in the table. Read `temp` of the zone `npu-thermal`. `echo 0 > hold; echo 0 > boot`.
3. `dmesg` now, and after each of the next commands: `npu-replay -r RUN DIR`, `npu-replay DIR` with 0 wrong bytes, `npu-replay -r RUN -b 200 DIR` for the time. No `arm-smmu` line, no "refuses", "not locked", "wanted ... got", timeout or watchdog.
4. Steps 2 and 3 with 2, 3 and 4. With `boot` at 0 before each change of `max_level`. Stop at the first problem.
5. Last, at level 4: `sys_cache` = 1.

### Buffers at chosen addresses

Only for replaying a recorded network ([`tools/capture`](../npu/tools/capture/README.md)). Off by default. `modprobe qcom_npu debug_map_at=N` turns it on for root (`CAP_SYS_RAWIO`) and taints the kernel. Works on the tablet since 2026-12-23.

| Question | Answer, from the sources of 7.3.10 |
|---|---|
| May a driver call `iommu_map()` in the domain of the DMA API? | Yes. The check is `__IOMMU_DOMAIN_PAGING`, which `IOMMU_DOMAIN_DMA` has. `ipa_mem.c`, for a block of the same SoC family behind the same kind of SMMU, does it. The domain cannot be replaced while a driver is bound. |
| Can the DMA API hand out an address that is in use this way? | No. `iommu_dma_alloc_iova()` never goes above the DMA mask, neither from the tree nor from its cache of freed addresses. With `debug_map_at=N` the mask is N bits, and chosen addresses start at 2^N. The NPU does not share the domain: no other device in `sm8250.dtsi` has overlapping stream IDs. The driver also checks each automatic address, so a mistake here gives an error and not a collision. |
| Why not reserve the range in the allocator? | `reserve_iova()` needs the `iova_domain`, which is private to `dma-iommu.c`. `dma_iova_try_alloc()` takes no address. |
| Why not look for a mapping with `iommu_iova_to_phys()`? | If the SMMU has address translation operations, the SMMU driver uses them and prints two error lines for every page that is free. The driver compares with its own list of buffers, which is complete. The page table code would refuse to map over an entry anyway. |
| Same attributes? | Yes. The DMA API uses read, write and, for a coherent device only, `IOMMU_CACHE`. The driver does the same. The NPU node has no `dma-coherent`, so both mappings are non-cacheable, as the write-combined CPU mapping. The CPU cache was cleaned when the first mapping was made. |

Lifetime: the chosen address belongs to the buffer and goes in one place, together with the first mapping and before the pages: when the buffer is freed, when the node is closed or its client dies, and when the device goes. Networks and jobs hold their buffers. `iommu_unmap()` flushes the TLB before it returns. The first address stays valid, so moving a buffer does not disturb a network or job that has it already. Recovery and suspend do not touch mappings: the page tables are in memory, only the networks are lost.

Tested in the simulation with KASAN and lockdep: all errors, free, unload, close and kill during a job, crash, timeout, runtime and system suspend, driver and device removal, failures in the middle of a mapping, four threads that place and free buffers next to running jobs, and `npu-replay` with a recording of the toy network of the capture tests. Not one page stayed mapped and no stale TLB entry was used.

On the tablet, before a replay: `modprobe qcom_npu debug_map_at=31`, then `npu-test` as root. It puts buffers at chosen addresses and looks for errors; `dmesg` must show no `arm-smmu` message. This tests the page tables only. That the NPU reads and writes through such an address, only a replay can show.

Then in this order, with a look at `dmesg` after each: `npu-replay -n DIR` (places the buffers, does not start the NPU), `npu-replay -r RUN DIR` for one run, `npu-replay DIR` for all. Stop at the first `arm-smmu` line, timeout, error interrupt or watchdog bite.

The replays of 2026-12-23 ran at the lowest power level, with 100 MB/s of memory bandwidth and without system cache, whatever the recording asked for. Since then the driver has levels, see "Speed" above. It does not use the perf mode in the recording.

Limit: chosen addresses must be at 16 MiB or above. If the stock system places buffers lower, this needs another way.

## The open compiler

[`npu/compiler`](../npu/compiler/README.md) (`npuc`, Rust, AGPL-3.0-only) compiles convolution, 1x1 convolution, depthwise convolution, max pooling and chains of up to 5 of these. It was written only from [npu-network-format.md](npu-network-format.md), by a side that did not look at vendor files or samples. It also has a runner for this driver and a software reference.

| Question | Answer (2026-12-23) |
|---|---|
| Same file as the stock compiler? | 233 of 263 samples, byte for byte: conv 163, 1x1 3, depthwise 32, max pool 23, chains 12. In 45 of them only with a plan that is not our first choice. 22 are different and 8 are refused; most of these are forms that the format page does not cover. |
| Shapes that are not covered? | refused with the reason |
| Did it run on the NPU? | **Yes, 2026-12-24**: ten networks, every byte equal to the software reference. See the next section. |

Run only networks that are equal to a sample. `npu/compiler/examples/on-device.sh` does this with ten networks, compares with software and stops at the first error; the steps are in the README of the compiler. The driver chooses all addresses. The runner writes those of the constants and of the tensors between layers into the network, and gives input and output as load patches.

## The open compiler on the tablet

**Works since 2026-12-24** (image `pen1` with a rebuilt `qcom_npu.ko`, normal parameters: `debug_map_at=0`, level 4). `on-device.sh` passes with all ten networks: five inputs each, 81,920 output bytes in total, **every byte equal** to the software reference, no kernel errors. `npuc` did not have to change.

**Second round, the same day** (image `hap4`, its own module): 17 networks, 15 of them new, all equal to a stock sample. Five inputs each, 20,998,080 output bytes, **every byte equal** to the software reference, no kernel errors.

| Networks | What is new in them | Time of one run, ms |
|---|---|---|
| avgpool-001, -012, -005 | average pooling, without and with padding | 0.19, 0.31, 0.20 |
| concat-001, -007, -005 | concat in depth, with a new range, with a channel gap | 0.57, 0.33, 0.37 |
| addr-001, -007 | add | 0.22, 0.42 |
| branch-001, -004, chain2-005 | conv + add, conv + concat, conv + average pooling | 0.27, 0.33, 0.63 |
| wide-dwconv-33, wide-maxpool-58 | wide images | 0.62, 1.05 |
| schedD-conv-01, few-conv-19 | schedule D; few channels | 0.72, 0.67 |

Limits: in the last two networks 95 % and 99.8 % of the output bytes are 0 or 255, so they say little about rounding. Command: `CASES="avgpool-001 …" on-device.sh`.

**Cause.** The driver sent load flags 0. The stock user space loads every network with flags 0x2c. With 0 the firmware loads the network and then refuses `EXECUTE_V2` with status 0x271e (10014). The replays worked because `npu-replay` sends the recorded flags.

**Proof.** The same recorded stock network, only this field changed: 0x2c runs with 0 wrong bytes, 0 gives `EREMOTEIO`, 0x2c runs again. The same recording with other flags:

| Load flags | Result |
|---|---|
| 0x2c, 0x28, 0x24, 0x0c, 0x20, 0x04 | 0 wrong bytes |
| 0x08, 0 | load accepted, run refused; status 0x271e was read with 0x08 |

So 0x04 or 0x20 is enough. What the bits mean is not known. The driver uses the stock value.

**Fix** (`npu/npu_job.c`): the driver sends 0x2c itself. For user space the field stays "must be zero". A refused run now prints its status in `dmesg`, rate limited. This needs the new module: the one in image `pen1` still sends 0.

Time of one run in ms, mean of 20 with the wait, two passes of the script:

| Network | first pass | second pass |
|---|---|---|
| maxpool-012 | 0.255 | 0.622 |
| kernel-001 | 0.180 | 0.220 |
| outrange-003 | 0.584 | 0.335 |
| dw-001 | 0.213 | 0.238 |
| stride-001 | 0.754 | 0.556 |
| dw-009 | 0.323 | 0.243 |
| indepth-010 | 0.650 | 0.977 |
| chain2-009 | 0.208 | 0.289 |
| chain2-014 | 0.290 | 0.219 |
| chain2-012 | 0.292 | 0.208 |

These networks are small, so this is mostly the cost of a job, and it varies between passes.

Also seen: the output of the NPU fits a reference that rounds in both steps (`>> e1` and `>> e2`). The other three kinds of rounding give wrong bytes in every network with a convolution.

### A complete network: MobileNet v1 0.25, 128x128

**Works since 2026-12-24** (driver unchanged, level 4, `debug_map_at=0`): 29 layers with the real weights in one file, 2 chunks, 16 bit values between the first two layers. Three photos and noise: **all 4,004 output bytes equal** to the software reference, no kernel errors, **1.70 ms for one run** (mean of 20, with the wait, without the conversion of input and output). Command: `run-model.sh` in the README of the compiler.

The first run gave 3,961 wrong bytes and no error. How the cause was found:

| Step | Result |
|---|---|
| `whole-0`: the same layers and sizes with the weights of the sample | every byte equal, so chunks, patches, 16 bit values and the driver are right |
| `npuc trace`: tensors that are still in memory after the run | right after layers 0 and 2, wrong after layer 7 |
| each of the layers 2 to 14 and 23 to 28 alone with the real weights | wrong: depthwise 3, 7, 9, 11, 13, 23. Right: all convolutions, the average pooling, depthwise 5 and 25 |
| difference for each channel | the NPU adds only 1/32 of the bias |

**Cause: a depthwise convolution that computes one column at once (always with stride 2) needs its bias times 32.** Its sums have 5 more bits, which the shift by e1 + 5 takes away. The format page did not say so, and could not: none of the 326 depthwise layers with a bias in the samples has one that is not 0 after the conversion to steps. For the same reason the earlier runs, all of samples, say nothing about biases of depthwise layers. Of 773 convolutions 4 have one; MobileNet now confirms the rule for those with its real biases.

So a file that is equal to a sample proves only what the values of the sample use. A bias with one column of 16 bit values at once (`e = 1`, `SHIFT(e1 + 4)`) was tested on the NPU on 2026-12-25 (stride 2 and odd width, raw and real biases, 9,640 output bytes total, every byte equal to the software reference, no kernel errors): it needs its bias times 16.

On 2026-12-25, biases in schedules B and D (163,840 output bytes each, non-zero positive and negative biases), standalone `copy` (identity and requantisation, 40,960 bytes each), explicit asymmetric padding (`padding=top,bottom,left,right`), self-add (`add from=y,y`), a 72-layer two-file network, an extended TFLite chain (`PAD` + `CONV_2D` + constant `MUL`/`ADD` + `QUANTIZE` + `MEAN` + `FULLY_CONNECTED`), and three full 224x224 ImageNet networks all ran bit-exact on `/dev/accel/accel0` (level 4, `debug_map_at=0`, SELinux Enforcing, 0 kernel errors, 0 SELinux denials):

| Network (224x224) | Files / layers / blocks | Byte diff vs software | Mean latency (20 runs) |
|---|---|---|---|
| MobileNet v1 1.0 | 1 file (2 chunks) / 29 layers / 115 blocks | 0 of 1,001 (cat, noise, gradient + 5 synthetic) | **3.48 ms** |
| MobileNetV2 1.0 | 1 file (3 chunks) / 64 layers (10 residual adds, 1280ch) / 255 blocks | 0 of 1,001 (cat, noise, gradient) | **4.16 ms** |
| Inception v1 | **2 files** (`part0` 66 + `part1` 9) / 75 NPU layers / 271 blocks | 0 of 1,001 (cat, noise, gradient) | **9.51 ms** (7.96 + 1.55) |

Schedule B and D biases require no extra scaling factor (plain `rnd(b / (si * sw))`, same as schedules A and C).

On 2026-12-26, Wave 2 extended `npuc` with per-channel weight quantisation lowering (1–4 scale buckets per layer), channel `select` (fused with `concat`), dilated/grouped convolutions, `depth_multiplier > 1`, `SUB` / `SPLIT` / `SLICE` / `STRIDED_SLICE`, and NPU piecewise-linear activations (`LEAKY_RELU`, `PRELU`, `LOGISTIC`, `TANH`, `HARD_SWISH`), plus 64-depth-group (2,048-channel) `1x1` `copy`. Hardware testing on `tf2_mobilenet_v2_1.0_224_ptq` uncovered an undocumented `Add` ring constraint: `t = nout * a / 4` must be an exact integer (`nout * a` divisible by 4); `56x56x5` had chosen `a = 254, nout = 3` (`762 / 4 = 190` truncated), corrupting output from slot 760 onward. Enforcing `(nout * a) % 4 == 0` in `plan.rs` restored bit-exact output across the whole model. All 10 targeted Wave-2 feature tests (`w2_select_fusion`, `w2_copy_2048`, `w2_pc_exact`, `w2_pc_multi`, `w2_ops_exact`, `w2_leaky`, `w2_prelu`, `w2_sigmoid`, `w2_tanh`, `w2_hswish`; 0.24–0.76 ms each) and three modern TF2 per-channel INT8 PTQ 224x224 ImageNet models ran bit-exact on `/dev/accel/accel0` (level 4, `debug_map_at=0`, SELinux Enforcing, 0 kernel errors, 0 SMMU faults, 0 SELinux denials):

| Per-channel PTQ network (224x224) | Files / layers / blocks | NPU vs software (cat, grad, noise) | Mean latency (20 runs) | Top-1 on cat photo |
|---|---|---|---|---|
| TF2 MobileNet v1 1.0 PTQ (`e4b7ecf7`) | **2 files** (`69+53`) / 122 layers / 485 blocks | **0 of 1,001** bytes differ (3/3 inputs) | **10.83–11.41 ms** | Egyptian cat (class 286) |
| TF2 MobileNetV2 1.0 PTQ (`5d313724`) | **4 files** (`59+70+65+16`) / 210 layers / 833 blocks | **0 of 1,001** bytes differ (3/3 inputs) | **15.19–16.20 ms** | Egyptian cat (class 286) |
| TFHub TF2 ResNet-50 PTQ (`26e94334`) | **4 files** (`62+66+64+25`) / 217 layers / 857 blocks | **0 of 4,004** bytes (`1,001 f32`) differ (3/3 inputs) | **33.27–34.01 ms** | Egyptian cat (0-idx class 285, p=0.549) |

On 2026-12-26, Wave 3 added native strided spatial scatter (`interleave` via output transfer block strides), DAG multi-file partitioning across skip connections, range-changing `PAD`/`PADV2`, `RESIZE_NEAREST_NEIGHBOR`, `RESIZE_BILINEAR` (`align_corners=false/true`, `half_pixel_centers=true`, 1x1 broadcast), `TRANSPOSE_CONV` (per-tensor and per-channel via `sh*sw` phase convolutions), and factored large-kernel global `AVERAGE_POOL_2D` (`kh*kw > 168`). Hardware bring-up of Keras U-Net 128 uncovered two NPU230 Depthwise constraints now enforced in `plan.rs` and documented in `docs/npu-network-format.md`: output SRAM bias reservation (`nout * ow * yt + 4 * D <= 1024`) and multi-group strided row coverage (`my * Y >= (ny * yt - 1) * sh + kh`). All 10 targeted Wave-3 micro-tests (`w3_pad_range`, `w3_resize_nn`, 5 `w3_resize_bil_*` modes, `w3_tconv_pt`, `w3_tconv_pc`, `w3_deeplab_aspp`; 0.21–1.49 ms each) and unmodified Keras MobileNetV2 U-Net 128x128 segmentation ran **100% bit-exact** on `/dev/accel/accel0` (level 4, `debug_map_at=0`, SELinux Enforcing, 0 kernel errors, 0 SMMU faults, 0 SELinux denials):

| Wave-3 network (segmentation / upsampling) | Files / layers / blocks | NPU vs software | Mean latency (20 runs) | Output sanity |
|---|---|---|---|---|
| Keras MobileNetV2 U-Net 128x128 (`keras_post_training_unet_mv2_128_quant.tflite`) | **7 DAG files** (4 skip connections) / 294 layers | **0 of 49,152** bytes differ (`dog128.bin`, `in0.bin`) | **16.10–16.71 ms** | **91.39% pixel acc / 77.17% mIoU** on Coral `dog_segmentation.bmp` vs GT mask |
| DeepLabv3 ASPP head pattern (`w3_deeplab_aspp`) | 1 file / 39 layers / 89 blocks (33x33 global pool + 1x1→33x33 + 33→66 bilinear) | **0 of 457,380** bytes differ (5 inputs) | **1.494 ms** | Exact bit-for-bit match |

On 2026-12-26, Wave 4 removed the three major remaining edge-model blockers: zero-copy input/output depth-group chunking for `> 1,024`-channel (`D > 32`) `DEPTHWISE_CONV_2D`, `MaxPool`, and padded `AvgPool` (using input transfer block row stride `w * in_groups` and slot-aligned group offsets `in_group * w * 32`, zero extra weights or copies), trailing channel-axis `ARG_MAX` (op 56, `i64`/`i32`/`u8`) on CPU alongside `SOFTMAX`, exact vertical X-strip tiling (`src/tile.rs`) for `width > 224` sub-graphs with backward receptive-field propagation and explicit left/right halo padding (bit-exact vs untiled software reference), and quarter-square PWL dynamic elementwise `MUL` (op 18, including `1x1xC` Squeeze-and-Excitation broadcast), plus a dead-filter scale floor in per-channel bucketing (`bucket_per_channel`). Hardware verification of 256x256 U-Net and 513x513 DeepLabv3 also extended the Wave-3 Depthwise row-coverage rule to single-group (`D = 1`) stride-1 `ny > 1` layers (`my * Y >= (ny * yt - 1) * sh + kh`, preventing firmware `status 0x2712` while keeping MobileNet v1 0.25 baseline `hash 2378003a666164a9` bit-identical). All 7 targeted Wave-4 micro-tests (`w4_dw_1152`, `w4_dw_1280_s2`, `w4_mp_1088`, `w4_wide_stem`, `w4_wide_up`, `w4_dyn_mul`, `w4_se_mul`; 0.25–1.74 ms each) and five newly unblocked unmodified public TFLite models ran **100% bit-exact** on `/dev/accel/accel0` (level 4, `debug_map_at=0`, SELinux Enforcing, 0 kernel errors, 0 SMMU faults, 0 SELinux denials):

| Wave-4 network (high-channel / wide segmentation) | Parts / NPU units / layers | NPU vs software | Mean latency (20 runs) | Output sanity (vs LiteRT) |
|---|---|---|---|---|
| **TF2 MobileNetV3-EdgeTPU 1.0 224x224** (`tf2_mobilenet_v3_edgetpu_1.0_224_ptq.tflite`) | 4 files / 266 layers (1,280ch Depthwise) | **0 of 1,001** raw bytes (`0 / 4,004` softmax) | **15.291 ms** | Top-1 `military uniform` (0.548 vs LiteRT 0.523) |
| **EfficientNet-EdgeTPU-S 224x224** (`efficientnet-edgetpu-S_quant.tflite`) | 4 files / 234 layers (1,152 & 1,536ch Depthwise) | **0 of 1,001** raw bytes (`0 / 4,004` softmax) | **25.057 ms** | Matches LiteRT top-3 on `grace_hopper.bmp` |
| **EfficientNet-EdgeTPU-M 240x240** (`efficientnet-edgetpu-M_quant.tflite`) | 6 parts / **7 NPU units** (2-strip 240x240 stem + 1,152/1,536ch Depthwise) / 297 layers | **0 of 4,004** softmax bytes | **44.424 ms** | Top-1 `military uniform` (0.728 vs LiteRT 0.711), all top-3 match |
| **DeepLabv3 MobileNetV2 513x513** (`deeplabv3_mnv2_dm05_pascal_quant.tflite`, all 72/72 ops + CPU `ARG_MAX`) | 6 parts / **11 NPU units** (3-strip 513→129 stem + 2+3-strip 129→513 bilinear) / 98 NPU layers | **0 of 5,526,549** raw bytes (**0 / 2,105,352** `i64` `ARG_MAX` bytes on `dog` & `bird`) | **25.903 ms** | **98.57%** (`dog`) & **99.34%** (`bird`) pixel agreement vs LiteRT |
| **Keras MobileNetV2 U-Net 256x256** (`keras_post_training_unet_mv2_256_quant.tflite`) | 13 parts / **15 NPU units** (2-strip 256→128 stem + 2-strip 128→256 interleave) / 344 layers | **0 of 196,608** bytes differ (`dog256.bin`) | **38.546 ms** | Bit-exact vs untiled full-width software reference |

On 2026-12-26, Wave 5 added the NPU230 output-LUT subsystem to `npuc`: a clean-room piecewise-cubic output-LUT fitter and evaluator (`src/lut.rs`, up to 64 segments per channel, engine range `2c000000..2cfc0000`; see `docs/npu-isa-sweep.md` §2.2), TFLite `GELU` lowered through the documented EXP-minus-RSQRT decomposition, native elementwise `MUL`/`SUB` and fused ReLU (sweep §2.1, §2.3, §2.4), and a pure-NPU transformer block example (`examples/transformer.rs`) that works around the missing `BATCH_MATMUL` with per-head 1x1 `CONV_2D` + `MUL`. All hardware runs were on `/dev/accel/accel0` (Lenovo TB371FC, level 4, `debug_map_at=0`, SELinux Enforcing, 0 kernel errors): 12 single-input tests via `check` with the hash gate; 7 two-input tests via `run` + `reference` + `cmp -l` (before Wave 6):

| Wave-5 test (single input, `check`) | Hash | Bytes verified vs software | Time for one run |
|---|---|---|---|
| `w5_conv_lut_1x1` (Conv + output LUT) | `e87a13e584828f66` | **0 of 2,048** differ, `result: equal` | **0.350 ms** |
| `w5_conv_lut_3x3` | `23c6275a93899ce6` | **0 of 2,048** differ | **0.224 ms** |
| `w5_lut_exp` | `8e54c50115bf53ee` | **0 of 2,048** differ | **0.265 ms** |
| `w5_lut_gelu` (EXP-minus-RSQRT) | `a57c74e4c65d2552` | **0 of 8,192** differ | **0.257 ms** (0.365 ms standalone) |
| `w5_lut_hswish` | `78094ef4554760d7` | **0 of 2,048** differ | **0.268 ms** |
| `w5_lut_recip` | `412f040d9589bab4` | **0 of 2,048** differ | **0.289 ms** |
| `w5_lut_rsqrt` | `cbbd46541268b980` | **0 of 2,048** differ | **0.214 ms** |
| `w5_lut_sigmoid` | `84edd180d7cd4d2a` | **0 of 2,048** differ | **0.212 ms** |
| `w5_lut_silu` | `ee96cb50b17490f9` | **0 of 512** differ | **0.280 ms** |
| `w5_lut_tanh` | `0807b3f169f7d753` | **0 of 2,048** differ | **0.226 ms** |
| `w5_mul_self` (native `MUL`) | `6da515c085461efa` | **0 of 4,096** differ | **0.264 ms** |
| `w5_relu_fusion` | `303fd9376e68bd0d` | **0 of 2,048** differ | **0.271 ms** |

The SE-style GELU test (`w5_tflite_se_gelu`, unpinned, hash `922188fa1621b186`) also passed `check`: 24 of 2,048 bytes off by one, within tolerance.

| Wave-5 test (two inputs, `run` vs `reference`) | Hash | Bytes differ (`cmp -l`) | Wall-clock upper bound per run |
|---|---|---|---|
| `w5_bcast_reshape` (2D broadcast + reshape) | `61e58bebde8695bd` | **0** | **≈13.5 ms** |
| `w5_mul_large` (large elementwise `MUL`) | `3a7bea039b9f11db` | **0** | **≈8.5 ms** |
| `w5_mul_relu` (`MUL` + fused ReLU) | `855e4d2ab3f2f68c` | **0** | **≈5.0 ms** |
| `w5_mul_se` (Squeeze-and-Excitation `MUL`) | `ae2efcf856ef73e0` | **0** | **≈8.0 ms** |
| `w5_mul_small` | `65466e0dc98e2690` | **0** | **≈5.0 ms** |
| `w5_sub` (native `SUB`) | `a2b3cc6559b0970c` | **0** | **≈6.0 ms** |
| `w5_sub_relu` (`SUB` + fused ReLU) | `4ac68677e986a040` | **0** | **≈8.5 ms** |

The two-input times are wall-clock **upper bounds** (best of three 20-run loops; standalone `run` walls in the same order were ≈51.2 / 7.4 / 8.7 / 11.4 / 12.1 / 6.5 / 10.6 ms). They include host-side process and device-setup overhead and are not in-run NPU latencies.

The pure-NPU transformer block (`examples/transformer.rs`; per-head 1x1 `CONV_2D` projections + native `MUL`/`SUB` + LUT) ran **0 of 2,048** bytes differ against software across its three parts (hashes `a8e8b2ba14f4cbbb`, `284bbb556649af3d`, `75ff899c6d0bc7fa`); part times were 0.827 / 2.032 / 1.771 ms, **4.629 ms** total.

### Wave 6 on TB371FC (2026-12-26)

The old automatic plan for MobileNet v1 0.25 (128×128) still encodes as `2378003a666164a9` when forced. The earlier sample plan was `7affb555f9d28d63`. The corrected automatic plan `aa462e5c01a7e3bd` ran in 1.974 ms on an all-zero input with 0 of 1,001 raw bytes different and no firmware stall. For the 64×64×16, stride-2, 3×3 depthwise layer the old `yt=6` produces six output parts. The last row needs `(36-1)*2+3 = 73` rows but the five 14-row DMA parts supply 70. The single-group, single-strip exception let this pass. Automatic planning now requires `my*Y >= (ny*yt-1)*sh+kh` for every depthwise candidate. With `yt=5`, six 12-row parts supply 72 rows and 35 output rows require 71. Forced short plans can be compiled offline for comparison. The device loader refuses them.

The static arm64 binary ran through hash-locked `timeout 15 npuc check` on `/dev/accel/accel0` with SELinux Enforcing. Each test batch left zero kernel errors, SMMU faults or new AVCs. The temporary directory was removed after each batch. Two-input uint8 Add/Sub/Mul matched both supplied tuples and five deterministic cases each.

| A16W8 test | Hash | Equal bytes (five cases) | ms/run |
|---|---|---:|---:|
| Conv 1×1 | 33a7b3388d47e9d9 | 5,120 | 0.194 |
| Depthwise 1×1 | 3aaa26ca37ca0625 | 5,120 | 0.186 |
| Conv 3×3 SAME | 2d1a88a2863ad113 | 20,480 | 0.178 |
| Depthwise 3×3 SAME | 938f58c2e7708845 | 20,480 | 0.203 |
| Add | 2cda9f95e573e74d | 10,240 | 0.245 |
| Sub | d6f17a0d28c761ce | 10,240 | 0.457 |
| Mul | d64ee5d845aa5ca8 | 10,240 | 0.190 |
| Max 3×3 SAME | d3c245523db6054a | 10 | 0.174 |
| Tanh LUT | 653306092df1e917 | 10,240 | 0.180 |

A 1×1 negative input (code 10000 in −1 to 1) retained its value after 3×3 max pooling. Padding uses the minimum code 0. An exhaustive ramp matched 131,072/131,072 bytes each for tanh (−1 to 1) and GELU (−4 to 4). The ramp timing varied from 0.287 to 52.582 ms for tanh with no corresponding firmware error. Native `PRelu_V2` remains disabled. ISA sweep §2.5 omits the full loop descriptors for units 0, 2 and 3 and does not specify the general scaling rule for the positive branch.

The `transformer_kv` example uses two heads, RMS normalization, two-key softmax via sigmoid of the logit difference, and a SiLU feed-forward layer. The current K/V replaces the single historical slot at each step.

| Blocks | Activation | File hash | First-step cosine | Max abs error | Bytes checked over 20 steps | ms/step | tokens/s |
|---:|---|---|---:|---:|---:|---:|---:|
| 1 | A8W8 | `d2b0d89ff7f8e34d` | 0.999902308 | 0.022271752 | 1,920 | 1.290352 | 774.982 |
| 1 | A16W8 | `3f02402f45d59560` | 1.000000000 | 0.000093699 | 3,840 | 1.981525 | 504.662 |
| 2 | A8W8 | `f469dae5dba70f51` | 0.999894679 | 0.022452176 | 3,200 | 2.239510 | 446.526 |
| 2 | A16W8 | `5c66708a0a7de948` | 0.999999881 | 0.000120461 | 6,400 | 2.612186 | 382.821 |

Each step runs one file (31 or 56 NPU layers). Latency includes NHWC packing, submission, wait, readback and state transfer. It excludes compilation, loading, output poisoning and reference evaluation. The host feeds the 32-channel result back as the next embedding and replaces each block's cached K and V. All bytes including the cache matched the software NPU reference. Accuracy compares the first output embedding against independent FP32 arithmetic with the same deterministic projections. The cosine rounds to nine decimal places. This measures a two-token sliding window with synthetic embeddings and no vocabulary projection or sampling.

## One interface for Linux and Android

Requirement (owner, 2026-12-23): Linux programs can use the NPU, and somebody who ports Android to this kernel can use the same driver.

| Layer | Choice | Reason |
|---|---|---|
| Kernel | **DRM accel** (`/dev/accel/accelN`), GEM buffer handles, versioned DRM ioctls | The mainline subsystem for NPUs (`rocket`, `ethosu`, `ivpu`, `amdxdna`, `qaic`). It is plain kernel UAPI, so it is the same for glibc and bionic. |
| Buffer sharing | **dma-buf** through PRIME import/export | Used by camera, video and GPU on both systems: no copies between them and the NPU |
| Completion | **drm_syncobj / sync_file** | Android fences are sync_file descriptors, so no second mechanism is needed |
| Application | a **LiteRT (TensorFlow Lite) external delegate**, one source, built for glibc and for the NDK | The delegate is a shared library with a C interface that the runtime loads. Mesa's Teflon works like this on Linux. |

Rules that follow:
- No Android-only kernel interface: no `/dev/msm_npu`, no ION handles, no vendor hooks. This replaces the earlier idea of keeping the `msm_npu.h` ioctls. If the stock `libnpu.so` is ever used, a user space shim translates its ioctls.
- Do not build on NNAPI: Google deprecated it in Android 15 and points to LiteRT.
- Android needs only integration on top: a `ueventd` rule for the node (see "The driver"), SELinux labels and the firmware path.
- The Hexagon CDSP is separate and already has a mainline interface (`fastrpc`). Qualcomm has posted an accel driver for it (`accel/qda`, v2 in August 2026); it was not found merged.

Not checked: whether LiteRT on Android accepts a third-party NPU delegate in every app (its own NPU path uses vendor packages), and whether Teflon builds with the NDK. Neither changes the kernel interface.

Sources: [accel/rocket](https://docs.kernel.org/accel/rocket/index.html), [Teflon](https://docs.mesa3d.org/teflon.html), [NNAPI migration](https://developer.android.com/ndk/guides/neuralnetworks/migration-guide), [accel/qda](https://lwn.net/Articles/1059949/).

## User space: the open part

The firmware runs networks that the Qualcomm toolchain has already compiled: SNPE/QNN, whose x86 host tools emit the NPU binary. The on-device runtime `libnpu.so` is an Android (bionic) library.

On Linux the choices are:
- (a) run the stock `libnpu.so` through a bionic loader (libhybris-style) on top of the new driver;
- (b) write a small native runtime that submits networks already compiled on the host, through the same ioctls.

Option (a) needs a shim from the stock ioctls to the DRM ones. Quantisation is done offline and does not depend on this choice.

## Getting a compiled network

**Works since 2026-12-23: the stock library compiles networks that we write, on the tablet, without NNAPI and without an SDK.** `/vendor/lib64/libhta_hexagon_runtime.so` is part of stock Android. It takes a graph node by node, compiles it, opens `/dev/msm_npu` itself and runs it. Its exported functions have the names and argument order of the public `hexagon_nn_controller.h` (AOSP, `hardware/qcom/neuralnetworks/hvxservice`) with the prefix `hexagon_hta_nn_`.

| Function | Use |
|---|---|
| `init`, `teardown` | open and close a graph |
| `append_const_node`, `append_node` | build it: `INPUT`, constants, operations, `OUTPUT` |
| `prepare` | compile and load (LOAD_V2) |
| `execute_new` | run (EXECUTE_V2), 8-bit NHWC in and out |
| `set_debug_level` 9 | very detailed log, `logcat` tag `hta-runtime`. Use it for every error code. |
| `serialize`, `prepare_from_offline_model` | not tried |

What cost time:
- **The library keeps the pointers that `append_node` and `append_const_node` get, it does not copy.** Keep all arrays alive until `prepare` is done. Otherwise it crashes at changing places.
- `data_valid_len` of the output tensor must be set to its full size, otherwise `execute_new` returns -12.
- Operation numbers are the index into the exported table `hta_hexagon_nn_op_names` (418 names; `Supernode_8x8p32to8` = 180, `DepthwiseSupernode_8x8p32to8` = 181, `QuantizedMaxPool_8` = 25). Not every name is supported by the NPU.
- NNAPI is no way to the NPU on this tablet. Its devices are `qti-default`, `qti-dsp`, `qti-gpu` and the CPU; there is no `qti-hta`, and no vendor library but this one and `libnpu.so` names `/dev/msm_npu`.
- Termux: installing `clang` would have upgraded Mesa and LLVM; use the prebuilt tools.

Results on stock Android (kernel 4.19, 3x3 convolutions, random weights, one input at a time, time of `execute_new` with format conversion):

| Network | MAC | median | best |
|---|---|---|---|
| 16x16x32 to 32 | 2 M | 0.68 ms | 0.35 ms |
| 56x56x64 to 64 | 116 M | 2.86 ms | 0.68 ms |
| 64x64x128 to 128 | 604 M | 4.01 ms | 2.34 ms |
| 64x64x256 to 256 | 2416 M | 6.53 ms | 4.70 ms |
| 128x128x128 to 256 | 4832 M | 11.04 ms | 8.54 ms |

These are the reference for Linux. Equal inputs gave equal outputs. Correctness: the first 16 output bytes of the smallest network were compared with a reference written in Python: 13 equal, 3 differ by 1 (rounding). The rest was not compared.

**Recordings.** Four networks (three single convolutions and a chain of strided convolution, depthwise, 1x1 and max pool), three runs each, recorded with [`npucap`](../npu/tools/capture/README.md): all complete, results the same as without the recorder. The compiled network is small (1664 bytes for one layer, 4800 for four) and has 3 address patches at load and 2 at each run. All buffers are above 0xffd60000. Recordings and library copies are private and stay on the tablet's card.

**Replay on Linux: works since 2026-12-23** (7.3.10, image `perf1`, `debug_map_at=31`, firmware started by our driver). In the order of "Buffers at chosen addresses": `npu-test` 0 failed, all buffers placed, then the runs. 43 runs of the four networks, each compared byte for byte with the recording, with the expected bytes inverted before the run: **0 wrong bytes**, no `arm-smmu` line, no timeout. Cold start of the firmware 99 ms, warm start 11 ms. So loading, address patches, running, the completion message and the memory path of the driver are right for convolution, depthwise convolution and max pool. The low power level and the missing system cache do not change results. Not measured yet: speed on Linux, power, long runs, several clients.

After a replay go back to normal: `modprobe -r qcom_npu; modprobe qcom_npu`.

**Next**
1. Test the power levels on the tablet and measure (`npu-replay -b`), see "Speed".
2. Use the patch tables in the recording, so that the driver places the buffers itself.
3. Compiling without Android: **works since 2026-12-23**, see [`tools/hta`](../npu/tools/hta/README.md). The library runs on Fedora in a sandbox, and its output for the four recorded networks is equal to the recordings, byte for byte. It does not touch the NPU. Next: load such a network with our driver. The format of these networks is described in [npu-network-format.md](npu-network-format.md), as a base for a free compiler.

**Second path: Qualcomm's current SDK (QAIRT).** It still lists SM8250 for AIP/HTA and has arm64 Android and arm64 glibc libraries, but no x86-64 HTA library, so networks are probably compiled on arm64. Its licence has to be accepted by the owner first. If its Linux libraries only need `/dev/msm_npu`, a user space shim to our driver could run them.

Do not guess the format by sending random data to the firmware.

**What to expect.** Qualcomm's published Inception v3 figures for the RB5 (same SoC family; AIP = NPU plus HVX): 193 to 260 inferences/s at 60 inferences/W, against 125/s at 35/W for three DSP threads. Its strength is quantized convolution networks, not language models.

**Usable sooner on Linux** (published by one author on another SM8250 device, not measured here): LiteRT GPU over Turnip for vision (yolo11n-320 in 17.7 ms), and the compute DSP over FastRPC for language models (Qwen3-1.7B at 20 tokens/s with about one CPU core instead of four). Both free the CPU more than they speed things up.
Sources: [RB5 Inception v3](https://docs.qualcomm.com/bundle/publicresource/80-88500-4/topics/151_Inception_v3_performance.md), [HTA software](https://docs.qualcomm.com/bundle/publicresource/80-88500-4/topics/150_HTA_software.md), [AIP runtime](https://docs.qualcomm.com/bundle/publicresource/80-63442-10/topics/aip_runtime.md), [S20 FE measurements](https://github.com/andpushkin/s20fe-play).
