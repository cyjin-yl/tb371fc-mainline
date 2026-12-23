# Sensors and the cover switch

State on 2026-12-24: written, built and checked against sources. **Nothing here has run on the tablet yet.** The tests are at the [end](#tests-on-the-tablet).

All sensors of the tablet hang on the sensor DSP (SLPI), not on the application CPUs: the motion sensor on the DSP's SPI bus, the magnetometer and the light sensor on its I2C bus, and the hall sensor on GPIO 175, which the DSP owns. Linux asks the DSP, as stock Android does.

## Stock and Linux

Stock was read on 2026-12-24 from `dumpsys sensorservice`, the hub's registry and `/vendor/etc/sensors`.

| Sensor | Part | On stock | On Linux |
|---|---|---|---|
| Hall, cover | ROHM BU52053NVX, GPIO 175 of the DSP | Wake-up sensor. Closing the cover puts the tablet to sleep, opening it wakes it | `tb-cover` makes it a lid switch. Closed: screen off, and locked if the lock screen is on. Open: screen on. No suspend for now. Waking from suspend needs patch 0050 |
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
| `hexagonrpcd` 0.5.0 | Fedora Mobility | Serves the DSP its files. Without the registry the DSP knows no sensors |
| `libssc` 0.4.4 | Fedora Mobility | Client for accelerometer, gyroscope, magnetometer and light; brings `ssccli` for tests |
| `iio-sensor-proxy` 3.9 with SSC | Fedora Mobility | D-Bus service that GNOME uses |
| [`tools/tb-sensors`](../tools/tb-sensors/) | this repository | `lid`: hall sensor to lid switch. `screen`: screen off and on. `wait`: until the hub has its sensors |
| [`settings/sensors`](../settings/sensors/) | this repository | Installer, udev rules, units, logind setting |

### Files of the tablet

[`tools/extract-sensors.sh`](../tools/extract-sensors.sh) copies them over adb. They are vendor material with this unit's factory calibration, so **they are never committed**. `install.sh files` puts them where `hexagonrpcd` looks, `/usr/share/qcom/sm8250/Lenovo/tb371fc/`:

| Target | Stock path |
|---|---|
| `sensors/config/`, `sensors/sns_reg.conf` | `/vendor/etc/sensors/config/`, `sns_reg_config` |
| `sensors/registry/` | `/mnt/vendor/persist/sensors/registry/registry/` |
| `dsp/sdsp/` | `/vendor/dsp/sdsp/` |
| `socinfo/` | `/sys/devices/soc0/` |

The modification times must survive the copy: the registry records those of the configuration files, and the DSP rebuilds entries that differ. `hexagonrpcd` refuses writes, so the DSP cannot save new calibration values. The factory ones stay in use; stock refines them over time.

## Decisions

- **Hall through the DSP, not `gpio-keys`.** GPIO 175 belongs to the DSP, and it has no entry in the SM8250 table of GPIOs that can wake the CPUs. A `gpio-keys` node would take the pin from the DSP and still not wake the tablet. The 6.12 work saw no change on this pin either.
- **A lid switch (`SW_LID`), not a private signal.** logind, UPower and GNOME know it, and libinput switches the cover's touchpad off while the cover is closed.
- **No suspend when the cover closes.** logind would suspend by default, so the installer changes that first and checks it. Stock does sleep. That needs opening the cover to wake the tablet, so it stays off until patch 0050 has been tested. Then set both lines in `/etc/systemd/logind.conf.d/50-tb371fc-cover.conf` to `suspend`.
- **The lid counts as open whenever it is unknown.** The switch appears with the first valid reading, reads "open" when the DSP stops, and disappears with the daemon. The power key works in every case.
- **Own tool in Rust without dependencies.** libssc has no hall sensor. The binary is static, 400 kB, sleeps until a message arrives and polls nothing.
- **Packages from Fedora Mobility.** Fedora 45 builds iio-sensor-proxy without SSC and lacks the other two. Their signatures were checked. The libssc and hexagonrpc sources are the same as in Debian; iio-sensor-proxy is 3.9 plus one patch that keeps it running without sensors. The repository file is limited to the three packages.

### Waking up (patch 0050)

In suspend-to-idle the DSP's message arrives, because the GLINK interrupt stays on. But nothing reports a wakeup, so the tablet goes back to sleep and reads the message later. Patch 0050 makes the message channel a wakeup source, off by default. The udev rule turns it on for the sensor DSP only.

Two things are open. Does the interrupt reach the CPUs in the deepest idle state? And does something else keep the DSP talking during suspend, and wake the tablet over and over? GNOME releases the accelerometer when the screen goes off, and the light sensor when the session goes idle or suspends.

### Rotation

The panel is landscape, the sensors use Android's portrait axes. The matrix in the [udev rule](../settings/sensors/udev/81-tb371fc-sensors.rules) was worked out from the touch calibration and iio-sensor-proxy's source, not measured. If the picture is upside down, use `0, -1, 0; 1, 0, 0; 0, 0, 1`.

**Limit:** GNOME rotates only while no pointer device exists (Mutter, `update_touch_mode()`). With the cover attached its touchpad counts, and so does a Bluetooth mouse. Stock also rotates with the cover on. The driver keeps the touchpad until the next boot, so taking the cover off later is probably not enough. A tablet-mode switch would solve it, but nothing reports yet that the cover was taken off.

## Build `tb-sensors`

```sh
rustup target add aarch64-unknown-linux-musl
cd tools/tb-sensors
cargo test
cargo build --release --target aarch64-unknown-linux-musl
```

## Tests on the tablet

`D` is the directory from `extract-sensors.sh`, `B` the built program. Stop at the first step that fails. Steps 1 to 5 change nothing about the lid or power.

1. **Files and packages:** `sudo settings/sensors/install.sh files D`, then `sudo settings/sensors/install.sh packages`.
2. **Hub:** `sudo settings/sensors/install.sh hub B`. It ends with "the sensor hub has all sensors". If not: `journalctl -u hexagonrpcd-sdsp`. After changing files, the DSP may need a reboot.
3. **Raw values:** `sudo ssccli --help` lists the sensors. Flat on the table the accelerometer shows about 9.8 on z. Then turn the tablet for the gyroscope and cover the light sensor.
4. **Proxy:** `monitor-sensor`. Upright in landscape it must say `normal`. Turn the tablet a quarter each way and compare with the picture.
5. **Hall, print only:** `sudo tb-sensors lid --print`. Close and open the cover with a hand on the power key, and note whether *closed* is `near` or `far`. The stock documentation suggests `near`, but stock itself reports 1 for *open*.
6. **Cover switch:** `sudo settings/sensors/install.sh cover near` (or `far`), then the two `systemctl --user` commands that it prints. Close: the screen goes off. Open: it comes on. `journalctl -b -u systemd-logind` must not show a suspend.
7. **GNOME:** automatic brightness in the power settings. Rotation after a boot without the cover.
8. **Restart:** reboot, repeat 4 and 6.
9. **Waking, last, with patch 0050 in the kernel:** `cat /sys/bus/rpmsg/devices/5c00000*IPCRTR*/power/wakeup` says `enabled`. `systemctl suspend`, leave it for a minute, and check that it stayed asleep. Close and open the cover: it must wake. If it wakes by itself, write `disabled` to that file and keep the rule out.

Undo: `sudo settings/sensors/install.sh -r`.
