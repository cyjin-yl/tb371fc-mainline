# Sensors and the cover switch

State on 2026-12-24: **the sensor DSP finds all sensors and delivers values** ([measured](#measured-on-2026-12-24)). It runs since the images `sens1` and `quiet1`, which have [patches 0051 and 0052](#dsp-crashes-damaged-the-kernels-memory): all sensors found, no DSP crash, all 2048 pages of the no-map region still reserved (checked on `sens1`). The hall sensor tells closed from open (*closed* is `near`), and the accelerometer reports turns. logind sees the cover close and open in daily use. The user says that automatic brightness works. Waking is untested. The remaining tests are at the [end](#tests-on-the-tablet).

All sensors of the tablet hang on the sensor DSP (SLPI), not on the application CPUs: the motion sensor on the DSP's SPI bus, the magnetometer and the light sensor on its I2C bus, and the hall sensor on GPIO 175, which the DSP owns. Linux asks the DSP, as stock Android does.

## Stock and Linux

Stock was read on 2026-12-24 from `dumpsys sensorservice`, the hub's registry and `/vendor/etc/sensors`.

| Sensor | Part | On stock | On Linux |
|---|---|---|---|
| Hall, cover | ROHM BU52053NVX, GPIO 175 of the DSP | Wake-up sensor. Closing the cover puts the tablet to sleep, opening it wakes it | The kernel driver `qcom-ssc-lid` (patch 0081) reports a lid switch. Closed: locked, screen off. Open: screen on. No suspend for now. **Not run on the tablet yet**, only [in QEMU](../tools/ssc-lid/run.sh) |
| Accelerometer | TDK ICM-4x6xx, SPI, 1–400 Hz | Automatic rotation | iio-sensor-proxy, GNOME rotates the screen, [with one limit](#rotation) |
| Gyroscope | same part | Games, camera, rotation vectors | Readable with `ssccli`. GNOME has no use for it |
| Magnetometer | QST QMC630x, I2C, 1–100 Hz | Compass | Compass in iio-sensor-proxy, only for GeoClue |
| Ambient light | ams TCS3408, I2C. There is only one | Automatic brightness | iio-sensor-proxy, GNOME's automatic brightness |
| Colour (RGB) | same part | Vendor display colour | Not used: libssc has no client for it |
| Proximity | **not fitted** | Not in the sensor list | – |
| Step counter, significant motion, tilt, gravity, rotation vectors, device orientation | computed in the DSP | App interfaces | Not used: nothing on the desktop asks for them |
| Raise to wake (`wake_gesture`) | computed in the DSP | Turns the screen on | Not done |
| Second hall sensor | iSentek OCH8801 at I2C 0x18, GPIO 158 | In the stock device tree, but the stock driver answers "not supported" | Not fitted, so no driver |

## How it works

| Part | From | Task |
|---|---|---|
| `slpi` node, FastRPC, QRTR, `qcom_pd_mapper` | mainline, enabled by patch 0018 and the defconfig | Run the DSP. **No device tree or config change was needed.** Seen on the tablet: the DSP is running, `/dev/fastrpc-sdsp` exists, and the sensor service (QMI 400) is announced |
| `hexagonrpcd` 0.5.0 with [three patches](../patches/hexagonrpc/) | this repository, [as a package](../userspace/hexagonrpc-tb371fc/build.sh) on top of Fedora Mobility's | Serves the DSP its files. Without a registry that it can write the DSP knows no sensors |
| `libssc` 0.4.4 | Fedora Mobility | Client for accelerometer, gyroscope, magnetometer and light; brings `ssccli` for tests |
| `iio-sensor-proxy` 3.9 with SSC | Fedora Mobility | D-Bus service that GNOME uses |
| [`tools/tb-sensors`](../tools/tb-sensors/) | this repository | `wait`: until the hub has its sensors. `lid --print`: shows the hall sensor. The rest of `lid`, and `screen`, are replaced and go once the driver has run on the tablet |
| [`settings/sensors`](../settings/sensors/) | this repository | Installer, udev rules, units, logind setting |

### Files of the tablet

[`tools/extract-sensors.sh`](../tools/extract-sensors.sh) copies them over adb. They are vendor material with this unit's factory calibration, so **they are never committed**. `install.sh files` puts them where `hexagonrpcd` looks, `/usr/share/qcom/sm8250/Lenovo/tb371fc/`:

| Target | Stock path |
|---|---|
| `sensors/config/`, `sensors/sns_reg.conf` | `/vendor/etc/sensors/config/`, `sns_reg_config` |
| `sensors/registry/` | `/mnt/vendor/persist/sensors/registry/registry/` |
| `dsp/sdsp/` | `/vendor/dsp/sdsp/` |
| `socinfo/` | `/sys/devices/soc0/` |

The modification times must survive the copy: the registry records those of the configuration files.

Two libraries of `dsp/sdsp/` are left out, [because one hangs the DSP](#why-the-dsp-crashed): `sns_bring_to_ear.so` and `wigig_sensing.so`.

The DSP writes to a copy of the registry in `/var/lib/tb371fc-sensors`, never to the originals. To start again from the factory state, stop `hexagonrpcd-sdsp`, move that directory away and run `install.sh hub` again.

## Measured on 2026-12-24

The tablet lay flat and untouched.

| What | Result |
|---|---|
| `tb-sensors wait 40 hall accel gyro mag ambient_light` | All five present |
| Accelerometer | About 1.2, 0.35 and 9.8 m/s². The matrix and the rotation are untested |
| Magnetometer | About -416, 108 and 733 µT, so mostly a constant offset. The compass showed 74°, not compared with anything |
| Light | 0.9, then 0 lux. The light in the room was not noted |
| Gyroscope | Present on the hub. `ssccli` has no option for it, so no values were read |
| Proximity | Not available, as expected |
| Hall | Cover closed: "magnet near". Open: "magnet far". Status 3 both times (closed and opened by the user, 09:45) |
| Registry copy after the DSP had rewritten it | Same contents as the originals |

## Why the DSP crashed

The first start with Fedora's `hexagonrpcd` found no sensors, and the DSP crashed again and again. It recovered each time. There were two causes and one trap:

1. **The registry was read-only.** The DSP writes every entry again at every start: 334 writes and 283 renames. Stock does the same; there, 280 of 340 files had the time of the last boot. `hexagonrpcd` refuses writes and does not know the rename call. The DSP tries each entry ten times, 20 ms apart, and then its own watchdog stops it (`SEE Sensor exceeded processing time limit`). The patches add a writable copy of the registry (`-w`), the rename, and the file `sns_reg_version`.
2. **`sns_bring_to_ear.so` hangs the DSP while loading.** The DSP reads its first 4096 bytes, then nothing more happens until the watchdog stops it, about every 25 s. Stock lists no such sensor. Without the file there was no further crash in the 3 minutes that were watched.
3. **Trap: do not restart `hexagonrpcd-sdsp` without need.** The DSP keeps its file handles, gets errors for them and crashes once (`sns_registry_sensor.c:94`). It recovers by itself. The installer restarts the service only if it has changed.

When the DSP goes away, `iio-sensor-proxy` can crash too: libssc 0.4.4 uses an error in `sensor_close_ready()` after it has handed it over. The unit starts it again.

### DSP crashes damaged the kernel's memory

After 8 crashes in one boot the kernel hit an Oops: `kcompactd` touched page `0xffe68`, which lies in a no-map region. The cause is a bug in mainline's fastrpc driver:

1. When the DSP crashes, the driver removes its `compute-cb` devices. That also removes their IOMMU setup.
2. `hexagonrpcd` still owns buffers of these devices. They are freed afterwards.
3. `dma_free_coherent()` finds no IOMMU and takes the buffer's IOVA (just below 4 GiB) for a physical address. It frees the pages there, whoever uses them, without a warning.

**Every crash of a DSP with an open fastrpc client can therefore corrupt memory.** 0051 releases the buffers before the devices go. 0052 fixes a second bug: the driver registers its node before it is ready for users, and `hexagonrpcd` opens it as soon as it comes back.

[`tools/fastrpc-crash`](../tools/fastrpc-crash/run.sh) reproduces this in QEMU with KASAN and an SMMUv3:

| Driver | Result |
|---|---|
| 7.3.10 | Use after free from the first crash on, and free pages in the no-map region |
| with 0051 | The first 6 crashes clean. Then, with clients that come and go, the bug that 0052 fixes |
| with 0051 and 0052 | 156 crashes, no report, no freed page |

One cost remains: a buffer that a client has exported as a dma-buf is leaked in a crash, with a warning, because others may still use it. `hexagonrpcd` exports none when it serves the sensors.

## Decisions

- **Hall through the DSP, not `gpio-keys`.** GPIO 175 belongs to the DSP, and it has no entry in the SM8250 table of GPIOs that can wake the CPUs. A `gpio-keys` node would take the pin from the DSP and still not wake the tablet. The 6.12 work saw no change on this pin either.
- **A lid switch (`SW_LID`), not a private signal.** logind, UPower and GNOME know it, and libinput switches the cover's touchpad off while the cover is closed.
- **On battery the cover suspends, with a charger it only locks** (since 2026-12-25). Stock always sleeps, but our charger driver stops charging during suspend, because nothing would supervise the battery. The power key wakes the tablet in every case.
- **The lid counts as open whenever it is unknown.** The switch reads "open" until the first valid reading and while the DSP is away. The power key works in every case.
- **The switch is a kernel driver.** Nothing upstream reports the hall sensor: the kernel has no client for this hub, and libssc has none for this sensor. Posted, not merged: "QRTR bus and Qualcomm Sensor Manager IIO drivers" (v2, July 2025), for the older hub with another protocol; our driver needs no DT node once that bus exists. Until then it follows `pmic-glink`: a node without address for a function behind a DSP's firmware, and the kernel's QMI helpers.
- **With a charger: `HandleLidSwitchExternalPower=lock`, no own screen helper.** Read in logind 262, GNOME Shell, Mutter and gnome-settings-daemon 51, not tried: logind sends `Lock`; the shell shows the lock screen; gnome-settings-daemon then switches the screen off. On opening Mutter resets the idle time, and that switches it on. **This locks even with GNOME's automatic screen lock switched off.** With an external display connected logind does nothing, and Mutter moves everything there.
- **Own tool in Rust without dependencies.** libssc has no hall sensor. The binary is static, 400 kB, sleeps until a message arrives and polls nothing.
- **Packages from Fedora Mobility, except the `hexagonrpcd` program.** Fedora 45 builds iio-sensor-proxy without SSC and lacks the other two. Their signatures were checked. The libssc and hexagonrpc sources are the same as in Debian; iio-sensor-proxy is 3.9 plus one patch that keeps it running without sensors. The repository file is limited to the three packages.

### Waking up (patch 0050)

In suspend-to-idle the DSP's message arrives, because the GLINK interrupt stays on. But nothing reports a wakeup, so the tablet goes back to sleep and reads the message later. The driver of the switch reports one, for opening only. Patch 0050 makes the whole message channel a wakeup source, off by default; it should not be needed any more, and the udev rule no longer turns it on. If the cover does not wake the tablet, try that.

Measured on 2026-12-25 with image `std1`, `systemctl suspend` and an RTC alarm after 25 s as the safety net:

| Who may wake | DSP sends | Result |
|---|---|---|
| cover driver only | nothing | slept 23 s, until the alarm. Nothing else woke it |
| every DSP message (0050) | nothing | slept 23 s, until the alarm |
| every DSP message (0050) | accelerometer all the time | did not fall asleep: 0.1 s |
| every DSP message (0050) | one batch after 10 s | **woke after about 6.5 s, when the batch came** |

So the interrupt reaches the CPUs in suspend, and an idle hub does not wake the tablet. [`tools/ssc-stream.py`](../tools/ssc-stream.py) makes the messages. **Not tested: the cover itself,** it needs a hand: the driver reports the wakeup from the same message.

### Rotation

The panel is landscape, the sensors use Android's portrait axes. The matrix in the [udev rule](../settings/sensors/udev/81-tb371fc-sensors.rules) was worked out from the touch calibration and iio-sensor-proxy's source, not measured. If the picture is upside down, use `0, -1, 0; 1, 0, 0; 0, 0, 1`.

GNOME rotates only while no pointer device exists, or while a tablet-mode switch is on (Mutter, `update_touch_mode()`). The cover's controller stays on the bus when the cover is taken off, so its touchpad never goes away, and the picture did not turn. Patch 0060 makes the kernel report `SW_TABLET_MODE`: on with the cover off, off with the cover on. **The user confirms on `mode1` that the picture now turns** (2026-12-24); it turns without an animation. With the cover on GNOME does not rotate; stock does.

How the signal was found: taking the cover off gave one interrupt and no report in `/dev/hidraw*`. A test build of `i2c-hid` that prints only what the HID core drops (never reports 1 to 5, which are keys and touches) showed report 6: `06 00` for off, `06 03` for on, again after each reset. Report 7 (`07 01`) follows an attach; its meaning is not known.

## Build

`tb-sensors`:

```sh
rustup target add aarch64-unknown-linux-musl
cd tools/tb-sensors
cargo test
cargo build --release --target aarch64-unknown-linux-musl
```

`hexagonrpcd`: [`build.sh`](../userspace/hexagonrpc-tb371fc/build.sh) builds the package in a container on the tablet. Upstream (November 2026) has our second patch in another form (`78e2a94`, after 0.5.0), but no writable registry and no `sns_reg_version`. Without a container: the source is release 0.5.0 (Debian's `hexagonrpc_0.5.0.orig.tar`, sha256 `07c9b660b4351821ea88f704a50be0f97f2f63c4e1006d165e12af28193880ee`), licence GPL-3.0-or-later. The patches are written so that they can go upstream:

```sh
for p in REPO/patches/hexagonrpc/*.patch; do patch -p1 < $p; done
cc -O2 -Wall -D_GNU_SOURCE -Iinclude -o hexagonrpcd hexagonrpcd/*.c libhexagonrpc/*.c
```

## Tests on the tablet

**Only with 0051 and the probe ordering fix (0052 or v7.3.11 and later) in the running kernel.** Then undo the mask that protects the tablet until that time: `sudo systemctl unmask hexagonrpcd-sdsp iio-sensor-proxy`.

`D` is the directory from `extract-sensors.sh`, `B` is the built `tb-sensors`, `H` our hexagonrpc package. Stop at the first step that fails. Steps 1 to 5 change nothing about the lid or power. Steps 1 and 2 have worked on the tablet; repeat step 2 with the new kernel.

1. **Files and packages:** `sudo settings/sensors/install.sh files D`, then `sudo settings/sensors/install.sh packages`.
2. **Hub:** `sudo settings/sensors/install.sh hub B H`. It ends with "the sensor hub has all sensors". If not: `journalctl -u hexagonrpcd-sdsp`, and `journalctl -k | grep -i 5c00000` for crashes of the DSP. More than one crash: stop the service.
3. **Raw values:** `sudo ssccli --help` lists the sensors. Flat on the table the accelerometer shows about 9.8 on z. Then turn the tablet for the gyroscope and cover the light sensor.
4. **Proxy:** `monitor-sensor`. Upright in landscape it must say `normal`. Turn the tablet a quarter each way and compare with the picture.
5. **Hall, print only:** `sudo tb-sensors lid --print`. Close and open the cover with a hand on the power key, and note whether *closed* is `near` or `far`. On this tablet it is `near`. Start the recording before the cover moves: nothing else logs it.
6. **Cover switch, with 0081 and 0082 in the kernel:** `sudo settings/sensors/install.sh cover`, then the `systemctl --user` commands that it prints. `libinput list-devices` shows one lid switch. Close: the screen goes off. Open: the lock screen. With a charger `journalctl -b -u systemd-logind` must not show a suspend.
7. **GNOME:** automatic brightness in the power settings. Rotation after a boot without the cover.
8. **Restart:** reboot, repeat 4 and 6.
9. **Waking, last:** `cat /sys/devices/platform/cover-switch/power/wakeup` says `enabled`. `systemctl suspend`, leave it for a minute, and check that it stayed asleep. Close and open the cover: it must wake. If it wakes by itself, write `disabled` to that file.

Undo: `sudo settings/sensors/install.sh -r`.
