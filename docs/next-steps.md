# Next: remaining devices and graphics performance

Plan from 2026-12-22, after the move to v7.3.10. 7.3.10 passed the hang reproducer on 2026-12-22 (6 of 6, see [hang-handoff.md](hang-handoff.md)), so this work is open. Nothing here is done until its row says so.

**On 2026-12-23 the user chose to enable all devices at once** (patch 0018: CDSP, SLPI, Type-C, USB 3, host role). DisplayPort follows as a second image, because it can darken the internal panel. If something breaks, disable nodes in the DTB one at a time; the kernel stays the same.

For the performance work: **one change per image.** After each one, run the reproducer once and check the desktop. If a hang comes back, it is then clear which change brought it.

## Devices

Camera, sound, Wi-Fi, Bluetooth, touch, pen and the GPU are enabled in the normal image. Only the hang-test cmdline (`cmdline-ml12u.txt`) blacklists camera and sound. These nodes are still `disabled` in the board DT:

| Order | Device | DT nodes | What is known |
|---|---|---|---|
| 1 | Compute DSP | `cdsp` | The firmware is already in our device-local set. The NPU is separate: [npu.md](npu.md). |
| 2 | Sensor DSP | `slpi` | The firmware is in the set. Starting the DSP is not enough: the sensors behind it also need their registry files and a user-space client. |
| 3 | USB 3, device mode | `usb_1_qmpphy`, PS5169 redriver | 6.12 (R226) reached SuperSpeed, with one plug orientation only and 3–6 MB/s over the network gadget. The USB console and adb use this port, so keep a USB 2 image ready. |
| 4 | USB host, PD, DP output | `pm8150b_typec`, `pm8150b_vbus`, `mdss_dp` | Unfinished on 6.12: PD attach timing was unsolved. Corrected 2026-12-23: the charger driver does not touch the Type-C (0x1500), PD (0x1700) or OTG registers, so both can run together. |

State on 2026-12-23 (image `all2`, patches 0018 to 0020):

| Device | State |
|---|---|
| CDSP, SLPI | Running. No client software uses them yet, so the sensors do not work. |
| Type-C attach | Works at boot, with 0019. |
| USB 3, device mode | Bound, but links at high speed. Try a known USB 3 cable, then the R226 PHY tables. |
| USB host | Enabled, **not tested**: the user has no OTG adapter. |
| DisplayPort | Connector `DP-1` exists and the internal panel still works. **Output not tested**: the user has no display. |
| PD | Requests 5 V only. |

## Graphics and CPU performance

Measure first, on the desktop image, then change one thing at a time.

1. **GPU top frequency.** The DT offers 670 MHz only to some speed bins (`opp-supported-hw`). Read the bin and the `available_frequencies`. Stock Android was seen running the GPU at up to 683 MHz.
2. **CPU boost.** `qcom-cpufreq-hw` marks the prime core's last frequency as a boost frequency, which stays off unless `cpufreq/boost` is on. Check whether that is what limits CPU 7.
3. **Debug overhead in the normal image.** The hang is fixed, so these can go: `irqchip.gicv3_pseudo_nmi=1`, `ignore_loglevel`, and `CONFIG_FTRACE` (on in the test build, off in `configs/tb371fc_defconfig`).
4. **Power.** `clk_ignore_unused`, `pd_ignore_unused` and `regulator_ignore_unused` keep unused hardware powered. That costs heat, and so sustained speed. Remove them one at a time.
5. **Settings made while hunting the hang.** Review each one again: CX and MMCX pinned at TURBO, and any frequency or bandwidth cap.
6. **Frame pacing** at 120 and 144 Hz, with `planestorm` and a scrolling browser. Resolution and refresh changes must not flash.

## Boot menu

The screen stayed dark, so nothing could be chosen. `/init` loaded msm under the menu for touch. That removes the bootloader's lit framebuffer about 0.2 s after the first frame, the panel is cured about 8 s later, and the countdown ran on in the dark. Unattended tests never showed it, because `bootmenu.once` skips the menu.

- Fixed in `boot/init` (msm loads after the choice) and in `tb-bootmenu` (only visible seconds count): TB371FC-6.12 PR 177 (merged). **Seen working on the tablet on 2026-12-23:** the menu is lit and the volume keys move the selection.
- The menu needs the volume and power keys for now. To bring touch back without a dark phase, msm has to take over the lit display, or the reason the first modeset leaves the panel black has to be fixed in the panel or DSI driver.

## QEMU

Facts measured on the tablet go into the `qemu-tb371fc` model, so that kernel bugs show up there first. Memory given away with `qcom_scm_assign_mem()` is done in PR 253 (option `scm-mem-assign-reference=on`, off by default): with it, the 7.3.4–7.3.9 heap bug shows up as an Oops in 3 of 3 runs, and the `no-map` heap is clean in 3 of 3. Next: accesses to the reserved GPIOs 28–31, which hang the tablet.

## UniXNU

XNU on the tablet starts through kexec from this kernel, so it depends on a stable 7.3.10. The first goal on hardware is one line of XNU output on the screen. In QEMU the loader is past the Image4 stop and waits for a root device (UniXNU-tb371fc PR 169, merged 2026-12-22). For the first try on the tablet, use the smaller image from before that change: it already writes to the panel in QEMU, and it is private.
