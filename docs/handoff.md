# Handoff: current state

State of 2026-12-24, 15:50. Read this first when you take over. How each point was reached is in the log, [hang-history.md](hang-history.md); how to debug is in [debugging.md](debugging.md).

## On the tablet

- Image **`fp1`** in `recovery_a` (sha256 `bc4b1c6a…8a90a4f`): v7.3.10 with every patch up to 0064. Flashed and booted on 2026-12-24.
- Rollback: `~/tb-update/recovery_a-before-tb371fc-fp1.img` on the tablet (that is `qsee1`).
- After the boot: no failed unit, not tainted, five kernel lines at warning level or above, both cameras listed, sensor client, cover service and screen service running.
- **The memory-load hang is solved** since v7.3.10 ([the cause](hang-testing.md#the-cause)). No work is open on it. If a freeze ever comes back, first check that the DTB comes from the same build as the kernel.

## What works, and how it is known

| Area | State |
|---|---|
| Display | 144 Hz, automatic brightness (user) |
| Touch, pen, keyboard cover | Work |
| Pen charging | Driver runs since `pen1`; not rechecked on `quiet1` or `mode1` |
| Cameras | Both stream, colours right (user) |
| Speakers | Worked on earlier images; on `quiet1` only the devices were checked |
| Microphone | The user suspects a fault. Two differences from stock are known: [microphone](#microphone) |
| Wi-Fi, Bluetooth, SD card, UFS, 3 A charging, suspend | Work |
| NPU | Runs networks; the open compiler's 10 test networks give the reference bytes ([npu.md](npu.md)) |
| Sensors | Values arrive; the cover works as a lid switch; with the keyboard off the picture turns (user, `mode1`), without an animation ([sensors.md](sensors.md)) |

## Open, in this order

1. **Fingerprint reader.** The kernel driver runs: supply, reset, interrupt, start and stop of the secure program. Next: the messages that the program understands. Plan: [fingerprint.md](fingerprint.md).
2. **Hall sensor as a kernel driver** that reports the lid switch, in place of the `tb-cover` service. Then suspend on closing and wake on opening ([sensors.md](sensors.md)).
3. **Recheck** pen charging and sound by ear on the current image.
4. **Boot once with the keyboard off**, to see that the tablet-mode switch is right from the start.
5. **Not tested for lack of hardware:** USB host (no OTG adapter), DisplayPort output (no display). USB 3 links at high speed only.
6. **Performance variants** that have not been compared yet: [performance.md](performance.md).
7. **Send upstream:** 0051, 0052, 0053, 0056 to 0059, and the `hexagonrpcd` patches.

## Microphone

Found by comparing with the stock `mixer_paths_qrd.xml` on 2026-12-24. Nothing was recorded, so none of this is proven to be what the user hears.

| | Stock | Here |
|---|---|---|
| Microphones | two: AMIC1 on ADC1, AMIC5 on ADC4, both in the TX_3 stream | AMIC1 only; the second channel is silent |
| Analog gain (`ADC1 Volume`, 1.5 dB per step) | 6, that is 9 dB | 20, that is 30 dB |
| Digital gain (`TX_DEC0 Volume`, 84 is 0 dB) | 96, 12 dB | 96, 12 dB |

- **21 dB more gain than stock** can clip near or loud voices, and lifts the noise. It was raised on 6.12 because the level was low there.
- **The second microphone** needs its route in the device tree and in the sound profile. On 6.12 two active SoundWire ports corrupted the stream; not tried on 7.3.
- The WirePlumber rule that forces S16LE should not be needed any more: `sm8250_be_hw_params_fixup()` of 7.3 fixes the back end to S16LE. Not tried without it.
- The tablet still has the sound profile of 12-18, not the one from `settings/audio`.

## User-space helpers and what should replace them

| Helper | Verdict |
|---|---|
| `tb-bt-address` | Dead: the boot image puts the address into the device tree. Removed on 2026-12-24 |
| `tb-powerkey` | Not running; from 6.12. To be removed |
| `tb-cover`, `tb-cover-screen` | Move into a kernel driver that talks to the sensor DSP over QRTR and reports `SW_LID`; logind and GNOME then do the rest |
| Touch calibration matrix (udev) | Belongs in the touch driver or the device tree |
| `tb-zram` | Replace by Fedora's `zram-generator` |
| `tb-rtc-offset` | The kernel can do it with an nvmem cell, but that writes to the PMIC's memory; stays until a safe cell is known |
| `70-tb371fc-dma-heap.rules` | Needed: libcamera's own rule gives the `video` group, not the logged-in user |
| `hexagonrpcd`, `iio-sensor-proxy` | Stay: this is the standard way for sensors behind a Qualcomm DSP |
| `tb-wdtd`, `tb-netlog`, `tb-bootreport`, `tb-debug-*` | From the hang tests; see below |

## Questions that came up

- **No switch for automatic rotation:** GNOME shows it in the quick settings only while it manages the rotation, that is with the keyboard cover off ([sensors.md](sensors.md#rotation)).
- **"Device Security" says unavailable:** this comes from fwupd, not from the kernel. Fedora builds fwupd for aarch64 with `-Dhsi=disabled`, and fwupd itself answers `HSI:INVALID:arch` on everything but x86_64. A patched fwupd would have few checks that apply here, and the open boot loader would rightly count against the tablet.

## Rules worth knowing before you touch it

- Only `recovery_a` is written. Flash from Fedora with `tools/flash-from-fedora.sh IMAGE SHA256`; it saves the old image and verifies the new one.
- Do not restart the tablet while a package manager runs.
- `mlbuild.sh` on the workstation has a lock: a second build or pack ends at once, without a message.
- `npuc-2c` is a test build for an older driver; use `npuc`.
- **Do not use GDM automatic login.** GDM then never sees the password, so nothing unlocks the login keyring, and programs that store passwords in it fail. It was switched on for the unattended hang tests and was taken out on 2026-12-24. Remote access does not need it: the relay runs as a lingering user unit, tailscale as a system service, and the Wi-Fi password is stored for the system.

## Left over from the hang tests

Still installed on the tablet: the watchdog feeder (`tb-wdtd.service`), `tb-netlog.service`, the drop-ins `tb-wdt.conf` and `tb-debug-watchdog.conf`, `tb-debug-autotest.timer`, and the saved `monitors.xml`. The list of what to restore is in [hang-history.md](hang-history.md#restore-when-done). The feeder resets a frozen tablet by itself, so decide with the user before removing it.
