# Handoff: current state

State of 2026-12-24, 15:00. Read this first when you take over. How each point was reached is in the log, [hang-history.md](hang-history.md); how to debug is in [debugging.md](debugging.md).

## On the tablet

- Image **`mode1`** in `recovery_a` (sha256 `8bb501cb…09483d`): v7.3.10 with every patch up to 0060. Flashed and booted on 2026-12-24.
- Rollback: `~/tb-update/recovery_a-before-tb371fc-mode1.img` on the tablet (that is `quiet1`).
- After the boot: no failed unit, not tainted, five kernel lines at warning level or above, both cameras listed, sensor client, cover service and screen service running.
- **The memory-load hang is solved** since v7.3.10 ([the cause](hang-testing.md#the-cause)). No work is open on it. If a freeze ever comes back, first check that the DTB comes from the same build as the kernel.

## What works, and how it is known

| Area | State |
|---|---|
| Display | 144 Hz, automatic brightness (user) |
| Touch, pen, keyboard cover | Work |
| Pen charging | Driver runs since `pen1`; not rechecked on `quiet1` or `mode1` |
| Cameras | Both stream, colours right (user) |
| Speakers, microphones | Worked on earlier images; on `quiet1` only the devices were checked |
| Wi-Fi, Bluetooth, SD card, UFS, 3 A charging, suspend | Work |
| NPU | Runs networks; the open compiler's 10 test networks give the reference bytes ([npu.md](npu.md)) |
| Sensors | Values arrive; the cover works as a lid switch; with the keyboard off the picture turns (user, `mode1`), without an animation ([sensors.md](sensors.md)) |

## Open, in this order

1. **Fingerprint reader.** Not started. The stock device tree has a `goodix,fingerprint` node with an interrupt (GPIO 23), a reset line (GPIO 85) and a supply, and no data bus. So the image data most likely goes straight to the secure world, where a signed program of the vendor does the matching. Plan: power, reset and interrupt in a kernel driver; a channel to the secure world (check whether mainline's QSEECOM or QCOMTEE driver works on this firmware); a backend for fprintd. Not known: the protocol of the program.
2. **Hall sensor as a kernel driver** that reports the lid switch, in place of the `tb-cover` service. Then suspend on closing and wake on opening ([sensors.md](sensors.md)).
3. **Recheck** pen charging and sound by ear on the current image.
4. **Boot once with the keyboard off**, to see that the tablet-mode switch is right from the start.
5. **Not tested for lack of hardware:** USB host (no OTG adapter), DisplayPort output (no display). USB 3 links at high speed only.
6. **Performance variants** that have not been compared yet: [performance.md](performance.md).
7. **Send upstream:** 0051, 0052, 0053, 0056 to 0059, and the `hexagonrpcd` patches.

## Rules worth knowing before you touch it

- Only `recovery_a` is written. Flash from Fedora with `tools/flash-from-fedora.sh IMAGE SHA256`; it saves the old image and verifies the new one.
- Do not restart the tablet while a package manager runs.
- `mlbuild.sh` on the workstation has a lock: a second build or pack ends at once, without a message.
- `npuc-2c` is a test build for an older driver; use `npuc`.
- **Do not use GDM automatic login.** GDM then never sees the password, so nothing unlocks the login keyring, and programs that store passwords in it fail. It was switched on for the unattended hang tests and was taken out on 2026-12-24. Remote access does not need it: the relay runs as a lingering user unit, tailscale as a system service, and the Wi-Fi password is stored for the system.

## Left over from the hang tests

Still installed on the tablet: the watchdog feeder (`tb-wdtd.service`), `tb-netlog.service`, the drop-ins `tb-wdt.conf` and `tb-debug-watchdog.conf`, `tb-debug-autotest.timer`, and the saved `monitors.xml`. The list of what to restore is in [hang-history.md](hang-history.md#restore-when-done). The feeder resets a frozen tablet by itself, so decide with the user before removing it.
