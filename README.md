# tb371fc-mainline

This repository ports the Lenovo **TB371FC** (Xiaoxin Pad Pro 12.7, 2023; SM8250 / Snapdragon 870) to the current mainline **LTS** kernel. It is the successor to [TB371FC-6.12](https://github.com/cyjin-yl/TB371FC-6.12).
Shared hardware facts, the toolchain, device-testing rules and pitfalls are in [tb371fc-index](https://github.com/cyjin-yl/tb371fc-index).

## Base

The kernel base is pinned in [`KERNEL_BASE`](KERNEL_BASE). It is now **v7.3.10**, which fixes the memory-pressure hang of 7.3.4–7.3.9 ([the cause](docs/hang-testing.md#the-cause)); do not go back to those releases. On 2026-12-18, 7.4 is at rc7, and the 2026 LTS is most likely 7.4, so the series will be rebased to whichever release is announced as LTS. The reasons are in [docs/migration-from-6.12.md](docs/migration-from-6.12.md).

## Goal

Everything the 6.12 line does, on the LTS:

- display (dual-DSI DSC, every refresh rate without flashing), backlight, touch and pen, keyboard cover, pen charger;
- speakers and microphones, charger and gauge, USB-C, Wi-Fi and Bluetooth, microSD and UFS;
- cameras and flash, video decode and encode;
- the boot menu and boot tooling.

On top of that:

- the **NPU** ([docs/npu.md](docs/npu.md));
- the sensors (IMU, light/proximity, hall);
- hardware-wrapped storage keys where kona's TZ allows them;
- verified CPU and GPU power and performance against stock Android.

## Rules for the series

- Every 6.12 change is either dropped, rebased, or replaced by what upstream now has. Each decision is recorded in the migration table. Bring-up debug instruments are not carried.
- New drivers are written in upstream form (bindings, `checkpatch`-clean, no downstream frameworks), so they can be sent upstream.
- Device-local material is never committed: firmware, anything containing the serial number, and images built from stock partitions.

## Layout

| Path | What it is |
|---|---|
| [`KERNEL_BASE`](KERNEL_BASE) | The upstream tag the series applies to. |
| [`patches/tb371fc/`](patches/tb371fc/) | The series: every TB371FC driver and change, then the board DT. Applies with `git am` to `KERNEL_BASE`. It needs nothing from the 6.12 repository. |
| [`patches/mainline-7.3/`](patches/mainline-7.3/) | Two fixes for mainline code, applied after the series. |
| [`patches/perf/`](patches/perf/), [`configs/perf/`](configs/perf/), [`settings/perf/`](settings/perf/) | Performance variants, off unless named in `PERF=`, and Fedora settings to try ([docs/performance.md](docs/performance.md)). |
| [`patches/hexagonrpc/`](patches/hexagonrpc/) | Patches for `hexagonrpcd` 0.5.0, the file server of the sensor DSP (GPL-3.0-or-later). |
| [`settings/sensors/`](settings/sensors/), [`tools/tb-sensors/`](tools/tb-sensors/) | Motion, light and compass sensors and the cover switch on Fedora ([docs/sensors.md](docs/sensors.md)). |
| [`patches/npu/`](patches/npu/) | NPU clock controller and device tree node. Both work on hardware. Applied only with `NPU=1`. |
| [`npu/`](npu/) | The NPU driver, out of tree until it is complete. |
| [`configs/tb371fc_defconfig`](configs/tb371fc_defconfig) | Kernel configuration (`savedefconfig` form). Only the Qualcomm platform is enabled. |
| [`configs/cmdline.txt`](configs/cmdline.txt) | Kernel command line built into the boot image. |
| [`boot/`](boot/) | Ramdisk contents: `init`, the late module list, and the [firmware manifest](boot/firmware.txt), which gives the source of every file. |
| [`tools/`](tools/) | Build, ramdisk, image and porting tools. [`tools/migration/`](tools/migration/) keeps the one-shot generator of the first board DT from the 6.12 sources. The DT itself now lives in the series and is edited there. |
| [`docs/`](docs/) | The import log (each 6.12 change and what became of it), the migration plan, the NPU work, [debugging](docs/debugging.md) (USB kernel console, open hangs, camera user space), and [how to test the hang](docs/hang-testing.md). |

## Build

You need:
- an aarch64 cross GCC and the usual kernel build dependencies;
- a static aarch64 busybox;
- [`tb-bootmenu`](https://github.com/cyjin-yl/tb371fc-index/blob/main/docs/toolchain.md#boot-menu);
- linux-firmware;
- a rooted tablet for its own vendor firmware.

```sh
git clone --depth=1 --branch $(cat KERNEL_BASE) https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git linux
tools/build.sh linux out                                  # series + config + Image, modules, DTB
tools/extract-firmware.sh /path/to/linux-firmware fw      # adb, rooted tablet; never commit fw/
BUSYBOX=busybox BOOTMENU=tb-bootmenu FIRMWARE=fw tools/mkramdisk.sh out ramdisk.cpio.gz
tools/mkimage.sh out ramdisk.cpio.gz tb371fc-recovery.img # under 99 MiB, for recovery_a
```

- **Flashing** goes only to `recovery_a`, following [device-testing](https://github.com/cyjin-yl/tb371fc-index/blob/main/docs/device-testing.md). That means a backup first, then a read-back with sha256.
- **The boot menu** then starts a system from the microSD card. That system gets this build's modules and firmware read-only.

Before rebasing the series onto a new upstream release, run [`tools/syncheck.sh`](tools/syncheck.sh), [`tools/hunkcheck.py`](tools/hunkcheck.py) and [`tools/bitcheck.py`](tools/bitcheck.py). The reasons are in [docs/import-log.md](docs/import-log.md#static-checks-before-the-build).

## Status

- **2026-12-18**: the series is imported onto 7.3.9 and the board DT is written.
- **Static checks**: every imported file passes the syntax check, and nothing in the series is misplaced.
- **Build**: the first full build with the trimmed config is running.
- **Device**: Fedora/GNOME runs on 7.3 (display, 144 Hz, touch, pen, cover, audio, Bluetooth, Wi-Fi, charger, both cameras). Open: a check of the camera colours by eye ([docs/debugging.md](docs/debugging.md)), the NPU ([docs/npu.md](docs/npu.md)).
- **2026-12-22**: the series moved to 7.3.10. **The hangs under memory load are solved**: 7.3.4–7.3.9 gave the ADSP memory that Linux was still using, and 7.3.10 carries the upstream fix. It passed the reproducer 6 of 6 times ([the cause](docs/hang-testing.md#the-cause)).
- **2026-12-23**: 3 A charging. **The NPU runs networks**: recordings from stock Android give the same bytes on Linux ([docs/npu.md](docs/npu.md)). Suspend works, with the root on the SD card too ([docs/debugging.md](docs/debugging.md)). Current state, next step and how to debug: the end of [docs/hang-handoff.md](docs/hang-handoff.md).
- **2026-12-24**: the sensor DSP finds all its sensors, and its client runs since patches 0051 and 0052 are in the image. The cover works as a lid switch and, with 0060, as a tablet-mode switch; waking is untested ([docs/sensors.md](docs/sensors.md)). Both cameras are right (0046, 0047). A boot gives 6 kernel warnings instead of 1178 ([docs/debugging.md](docs/debugging.md#coloured-messages-at-boot)).
- **Next**: the devices still switched off, then graphics performance, in the order of [docs/next-steps.md](docs/next-steps.md).

## Licence

Our own work (tools, settings, documentation, the NPU compiler) is **AGPL-3.0-only**, see [LICENSE](LICENSE). Kernel code is not:

- **Kernel patches, drivers, device trees and the kernel configuration** (`patches/`, `npu/*.c`, `npu/*.h`, `npu/tools/capture/`, `configs/tb371fc_defconfig`) keep the licence that each file names, and GPL-2.0-only where none is named. Where the imported drivers come from is in [docs/import-log.md](docs/import-log.md#where-the-code-comes-from).
- **The `hexagonrpcd` patches** (`patches/hexagonrpc/`) are GPL-3.0-or-later, like the program.
- **The ioctl definitions** of the NPU driver (`npu/qcom_npu_accel.h`, `npu/compiler/src/uapi.rs`) are MIT, so any program can use them.
- **The keyword spotter** in `tools/asr/npu/` is from Alibaba, Apache-2.0 ([NOTICE](tools/asr/npu/NOTICE)).

An SPDX line in a file always wins; [REUSE.toml](REUSE.toml) covers the files without one, and the texts are in [LICENSES](LICENSES). Firmware and tables read from the tablet belong to their makers and are not in this repository.
