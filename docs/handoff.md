# Handoff: current state

The build base is [v7.3.11](../KERNEL_BASE). Stable commit `74eb0b0d4` replaces patch 0052 (FastRPC probe ordering). The image versions below describe the tablet.

State of 2026-12-25, 13:00 (UTC+8). Read this first when you take over. How each point was reached is in the log, [hang-history.md](hang-history.md); how to debug is in [debugging.md](debugging.md).

## Who can take what

Each issue has the goal, what to read, a checklist and the rules. Tick a point there when it is done, and write the reason into the page of its area.

| Area | Issue |
|---|---|
| Checks on the tablet: suspend, cover, on-screen keyboard | [#14](https://github.com/cyjin-yl/tb371fc-mainline/issues/14) |
| SELinux to enforcing | [#15](https://github.com/cyjin-yl/tb371fc-mainline/issues/15) |
| Charging, USB 3, DisplayPort, autofocus | [#16](https://github.com/cyjin-yl/tb371fc-mainline/issues/16) |
| Differences to the stock system | [#17](https://github.com/cyjin-yl/tb371fc-mainline/issues/17) |
| Open NPU compiler | [#18](https://github.com/cyjin-yl/tb371fc-mainline/issues/18) |
| Upstream and clean-up | [#19](https://github.com/cyjin-yl/tb371fc-mainline/issues/19) |
| macOS login screen in QEMU | [tb371fc-index #1](https://github.com/cyjin-yl/tb371fc-index/issues/1) |

**The tablet has been off the network since about 04:00 (UTC+8) on 2026-12-25**, so nothing below was checked after that.

## On the tablet

- Image **`sel2`** in `recovery_a` (sha256 `71491be4…cdb48`): v7.3.10 with every patch up to 0084, SELinux built in, and the boot menu from [`tools/tb-bootmenu`](../tools/tb-bootmenu/). Flashed and booted on 2026-12-25. SELinux runs *enforcing* ([selinux.md](selinux.md)). The one before it is `sel1` (patches to 0083).
- Rollback: `~/tb-update/recovery_a-before-tb371fc-sel1.img` on the tablet (that is `std1`, sha256 `508d4ffd…aef795a7`, patches to 0082, no SELinux).
- **Before a test that may hang, arm the way back.** The watchdog ends a hang, but the boot loader then starts Android, and there nobody can reach a tablet whose screen is locked or whose Wi-Fi is off (2026-12-31: the XNU test was reset 50 s after its panic, then the tablet sat in Android). `tools/tb-android-return.sh install` once in Android as root; then `tb-android-return.sh arm fedora` before each test. Android starts Fedora again after 7 minutes, once, unless `tb-android-return.sh cancel` is run or somebody is using the unlocked tablet. Tested only on a PC with a stand-in card so far, not yet on the tablet. **First real use, 2026-12-31:** after a 26 minute test the script took the request at the set time and wrote the menu choice, but the tablet did not restart. Magisk runs `service.d` with its own BusyBox, whose applet `svc` hides Android's. `tb-boot-next.sh` now calls `/system/bin/svc`. The corrected copy on the card has not been through an unattended return yet. **The whole way back ran unattended on 2026-12-31:** XNU test ended, Android started, Fedora again after about 9 minutes, nobody at the tablet. It cannot help when Fedora itself stops while shutting down: that happened at 04:42 the same day (USB gone, no boot menu for more than 20 minutes), and the watchdog did not end it.
- The boot menu's stored default is Android with 30 s: after a restart without `tb-boot-next fedora` and without a key press the tablet is in Android. Tools use `sudo tb-boot-next fedora` first.
- Suspend with patch 0083 on `sel1` (2026-12-25): 25 s and 10 min, both woken by the RTC alarm on time, no crash of the sensor service, network back a few seconds after. A tablet that is not reachable over the network after 15 minutes at the login screen is asleep, not frozen: GDM suspends it, and only the cover, the power key or an alarm wake it.
- After the boot: no failed unit, not tainted, five kernel lines at warning level or above, all of them expected. A sixth, `qcom_smd_qrtr ... invalid ipcrouter packet`, was no bad packet: `tb-sensors wait` had its answer and was gone when the sensor service sent one more message. Patch 0084 drops a message to a closed port without calling it invalid.
- Automatic login is off since 2026-12-25 (user): with it the keyring stayed locked and Chrome asked for the password. The relay, `sshd` and Wi-Fi start without a login (user lingering, a system connection), so remote work goes on after a reboot.
- Tried by the user on `std1`: touch in the corners, the cover (locks, screen off and on), unlocking the lock screen with the finger.
- **The memory-load hang is solved** since v7.3.10 ([the cause](hang-testing.md#the-cause)). No work is open on it. If a freeze ever comes back, first check that the DTB comes from the same build as the kernel.

## What works, and how it is known

| Area | State |
|---|---|
| Display | 144 Hz, automatic brightness (user) |
| Touch, pen, keyboard cover | Work |
| Pen charging | Driver runs since `pen1`; not rechecked on `quiet1` or `mode1` |
| Cameras | Both stream, colours right (user). The focus motor of the rear camera moves since `audit2`; autofocus was not tried |
| Speakers | Worked on earlier images; on `quiet1` only the devices were checked |
| Microphone | As stock since `audit2`: two microphones, stock gains, both checked with test tones on 2026-12-25: [microphone](#microphone) |
| Vibration | Driver since `hap2`; feedbackd drives it with the right pattern, seen at the supply switch ([haptics.md](haptics.md)) |
| Wi-Fi, Bluetooth, SD card, UFS, 3 A charging, suspend | Work |
| NPU | Runs networks; **A complete MobileNet v1 (0.25, 128x128, 29 layers in one file) with its real weights runs on the NPU: 1.7 ms, every output byte equal to the software reference** (four test images, [npu.md](npu.md)). Cohere Transcribe was tried on GPU and NPU ([asr-gpu.md](asr-gpu.md)): the GPU needs Mesa MR 45517 (not in 26.3), is no faster than the CPU and makes the desktop stutter; the NPU shows no clear win. Next: compare the older samples again |
| Sensors | Values arrive; the cover works as a lid switch; with the keyboard off the picture turns (user, `mode1`), without an animation ([sensors.md](sensors.md)) |

## Open, in this order

1. **Fingerprint reader.** Our `libfprint` driver ([`userspace/libfprint-tb371fc`](../userspace/libfprint-tb371fc/)) is installed. With the enrolled finger `fprintd-verify` gave no match, then a match; another finger gave no match. The login by finger is switched on (`authselect`, `/etc/dconf/db/local.d/50-tb371fc-fingerprint`; the old state is in `~/tb-update/authselect-before-fp`). Unlocking the lock screen works (user, 2026-12-24). Next: count refusals, enrol through GNOME. Protocol and plan: [fingerprint.md](fingerprint.md).
2. **Cover:** close it on battery, wait a minute, open it: it must wake ([sensors.md](sensors.md)).
3. **Recheck** pen charging and sound by ear on the current image.
4. **Boot once with the keyboard off**, to see that the tablet-mode switch is right from the start.
5. **Not tested for lack of hardware:** USB host (no OTG adapter), DisplayPort output (no display). USB 3 links at high speed only.
6. **Performance variants** that have not been compared yet: [performance.md](performance.md).
7. **Send upstream:** 0051, 0053, 0056 to 0059, and the `hexagonrpcd` patches.

## Microphone

Set up as in the stock `mixer_paths_qrd.xml` on 2026-12-24 (patches 0065 and 0066, `settings/audio`): AMIC1 on ADC1 and AMIC5 on ADC4, 9 dB analog and 12 dB digital gain. Before, only AMIC1 ran, with 30 dB analog.

- **Heard by a self-test on 2026-12-25** ([`tools/mic-selftest.py`](../tools/mic-selftest.py): soft tones from the speakers, recorded in memory only): both microphones give the same level within 5 dB up to 3 kHz, tones 30 to 60 dB above the noise, second harmonic 35 dB or more below up to 3 kHz. The room was at -59 dBFS. If speech is too quiet, raise `ADC1 Volume` and `ADC4 Volume` together (1.5 dB per step).
- **Before that the first channel was full-scale noise.** ADC1 and ADC2 share SoundWire port 1 on lane 0, where column 0 is the bus control word, so its slot (interval 2, offset 1) holds one channel. `ADC2 Switch` was on as well, left from an earlier setting and restored by ALSA at every boot, so both drove the same bits. The profile now switches ADC2 off for the internal microphones and ADC1 off for the headset. ADC3 and ADC4 are on lane 1 and have room for two.
- The WirePlumber rule that declared the second channel silent is gone.
- The rule that forces S16LE should not be needed any more: `sm8250_be_hw_params_fixup()` of 7.3 fixes the back end to S16LE. Not tried without it.

## Comparison with the stock kernel

On 2026-12-24 every driver and the device tree were compared with the stock source and the stock device tree.

**Fixed** (0067 to 0072): damaged touch reports are dropped; the touch firmware learns about the charger; only bit 0 says that the cover is attached; the lens and its supplies; at most 1.5 A out of the USB port; USB 2 PHY tuning; the charger takes its input away when a full battery's voltage creeps up; it charges slower when the case is above 42 °C. Of these, only the lens, the temperature readings and normal charging were seen to work; the others have no test that would show them.

**Different, and still open:**

| What | Stock | Here |
|---|---|---|
| Charger watchdog | armed | off (`wd-cfg` 0x00). First find out how charging comes back after it has fired |
| Speaker TDM sync mode | 0 | 1. Sound comes out; compare by ear |
| Cover while the screen is off | is told so | opt-in via `i2c_hid.screen_off_notify=1` (0093, 0094); pending hardware wake check |
| Battery level of the cover | from its report | HID descriptor has no battery usage (checked 2026-12-26); downstream reads `inbuf[9]` of report `0x06` — verify cover report length before adding a supply |
| Touches at the edge | firmware knows the orientation | opt-in sysfs `orientation` and `edge_filter` on `spi14.0` (0092); pending hardware ACK check |
| Antenna switch supplies L16A and L5C | requested | not requested. Compare the signal strength |
| SD card pins | 16 mA, pull-ups | as the boot loader leaves them |
| Low battery, hot DDR | throttle | hot DDR GPU cooling (0087); opt-in PM8150B BCL driver/zones `monitor_enable=1` (0095–0097) + `settings/power/` MM8013 helper |
| USB 3 PHY | board tuning | mainline values |
| Sound over USB-C display | yes | no link in the device tree |
| Panel | restarts after a static discharge, wakes on double tap | neither |

## User-space helpers and what should replace them

The user's rule (2026-12-24): follow Linux best practice and GNOME's own behaviour, add no helper of our own where a standard one exists.

**Replaced on the tablet on 2026-12-24.** The old files are in `~/tb-update/retired-stubs/`.

| Was | Now |
|---|---|
| `tb-zram` | Fedora's `zram-generator-defaults`. Our own `dnf.conf` had excluded it |
| `tb-wdtd` (own watchdog feeder) | `RuntimeWatchdogSec=30s` in `/etc/systemd/system.conf.d/50-watchdog.conf`: systemd feeds the hardware watchdog. The old feeder is removed. It also noticed a frozen user space; systemd notices only its own |
| `70-tb371fc-npu.rules` | systemd's own rule for `accel` devices |
| `tb-powerkey`, `tb-bt-address`, `tb-bootreport`, `tb-netlog`, `tb-debug-*` | gone |

**Still ours**

| Helper | Verdict |
|---|---|
| `tb-cover`, `tb-cover-screen` | Replaced by the driver `qcom-ssc-lid` (0080 to 0082) and logind; passes in QEMU, confirmed on the tablet by the user on 2026-12-24. Since 2026-12-25 it suspends on battery and locks with a charger. A message from the sensor DSP wakes the tablet (measured); the cover itself needs a hand to test |
| Touch calibration matrix (udev) | Replaced by standard properties in the device tree (0078, 0079); the user finds touch exact (2026-12-24). The [new rule](../settings/touch/90-tb371fc-touch.rules) acts on older kernels only. The boot menu needs [its patch](../tools/tb-bootmenu/) in the same image |
| `hexagonrpcd` in `/usr/local` | Becomes [a package](../userspace/hexagonrpc-tb371fc/build.sh); not installed yet |
| `tb-rtc-offset` | The kernel can do it with an nvmem cell, but that writes to the PMIC's memory; stays until a safe cell is known |
| `70-tb371fc-dma-heap.rules` | Needed: libcamera's own rule gives the `video` group, not the logged-in user |
| `72-tb371fc-haptics.rules` | Needed: feedbackd takes only devices that a rule names. Send it upstream |
| `uclamp` drop-ins in `settings/pacing` | systemd has no setting for uclamp, so they write to the cgroup |
| `tb-boot-next` | Our boot menu's own function, nothing standard fits a `recovery` image |

**Kernel options that Fedora expects** were off in our configuration, and `journalctl` complained about Landlock. Since 2026-12-24 Landlock, Yama, MGLRU, `fq_codel`, dm-crypt, EFI and the usual hardening are on, and this kernel runs on the tablet (image `std1`, patches to 0082). SELinux stays off for now: it needs every file on the card labelled first.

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
