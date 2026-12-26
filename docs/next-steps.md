# Next: remaining devices and graphics performance

Plan from 2026-12-22. **The order of the open work is in [handoff.md](handoff.md)**; this page keeps the background of each item. All devices were enabled at once on 2026-12-23 (patch 0018, DisplayPort with 0020). If something breaks, disable nodes in the DTB one at a time; the kernel stays the same.

For the performance work: **one change per image.** After each one, run the reproducer once and check the desktop. If a hang comes back, it is then clear which change brought it.

## Devices

Camera, sound, Wi-Fi, Bluetooth, touch, pen and the GPU are enabled in the normal image. Only the hang-test cmdline (`cmdline-ml12u.txt`) blacklists camera and sound. These nodes were still `disabled` when the plan was written; the second table has their state now:

| Order | Device | DT nodes | What is known |
|---|---|---|---|
| 1 | Compute DSP | `cdsp` | The firmware is already in our device-local set. The NPU is separate: [npu.md](npu.md). |
| 2 | Sensor DSP | `slpi` | The firmware is in the set. Starting the DSP is not enough: the sensors behind it also need their registry files and a user-space client. Both are prepared: [sensors.md](sensors.md). |
| 3 | USB 3, device mode | `usb_1_qmpphy`, PS5169 redriver | 6.12 (R226) reached SuperSpeed, with one plug orientation only and 3–6 MB/s over the network gadget. The USB console and adb use this port, so keep a USB 2 image ready. |
| 4 | USB host, PD, DP output | `pm8150b_typec`, `pm8150b_vbus`, `mdss_dp` | Unfinished on 6.12: PD attach timing was unsolved. Corrected 2026-12-23: the charger driver does not touch the Type-C (0x1500), PD (0x1700) or OTG registers, so both can run together. |

State (2026-12-24):

| Device | State |
|---|---|
| CDSP | Running. |
| SLPI | Running, and its sensor service is announced. It finds all its sensors, and the client runs since image `sens1`. The cover works as a lid switch, automatic brightness works; waking is untested: [sensors.md](sensors.md). |
| Type-C attach | Works at boot, with 0019. |
| USB 3, device mode | Bound, but links at high speed. Try a known USB 3 cable, then the R226 PHY tables. |
| USB host | Enabled, **not tested**: the user has no OTG adapter. |
| DisplayPort | Connector `DP-1` exists and the internal panel still works. **Output not tested**: the user has no display. |
| PD | Requests 5 V only. |

## Graphics and CPU performance

Causes, images and tools are in [performance.md](performance.md). In this order:

1. **Baseline:** three `tools/perf/tbperf.py` runs on image sd1, and the read-outs in Android.
2. **Image 1:** the 3.19 GHz step of CPU 7, the DPU and MX patches, no pseudo-NMI.
3. **Image 2:** GPU memory bandwidth, multi-gen LRU, UFS sleep.
4. **One at a time:** CPU DDR requests active-only (`cpu-ddr-ao`), `clk_ignore_unused`, `pd_ignore_unused`, `regulator_ignore_unused`, HZ=1000, DDR level for CPU 7.
5. **Frame pacing** at 120 and 144 Hz, with `planestorm` and a scrolling browser. Resolution and refresh changes must not flash.

## Boot menu

The screen stayed dark, so nothing could be chosen. `/init` loaded msm under the menu for touch. That removes the bootloader's lit framebuffer about 0.2 s after the first frame, the panel is cured about 8 s later, and the countdown ran on in the dark. Unattended tests never showed it, because `bootmenu.once` skips the menu.

- Fixed in `boot/init` (msm loads after the choice) and in `tb-bootmenu` (only visible seconds count): TB371FC-6.12 PR 177 (merged). **Seen working on the tablet on 2026-12-23:** the menu is lit and the volume keys move the selection.
- The menu needs the volume and power keys for now. To bring touch back without a dark phase, msm has to take over the lit display, or the reason the first modeset leaves the panel black has to be fixed in the panel or DSI driver.

## QEMU

Facts measured on the tablet go into the `qemu-tb371fc` model, so that kernel bugs show up there first. Memory given away with `qcom_scm_assign_mem()` is done in PR 253 (option `scm-mem-assign-reference=on`, off by default): with it, the 7.3.4–7.3.9 heap bug shows up as an Oops in 3 of 3 runs, and the `no-map` heap is clean in 3 of 3. Next: accesses to the reserved GPIOs 28–31, which hang the tablet.

## UniXNU

XNU on the tablet starts through kexec from this kernel, so it depends on a stable build of [the current kernel](../KERNEL_BASE). The first goal on hardware is one line of XNU output on the screen. In QEMU the loader is past the Image4 stop and waits for a root device (UniXNU-tb371fc PR 169, merged 2026-12-22). For the first try on the tablet, use the smaller image from before that change: it already writes to the panel in QEMU, and it is private.
