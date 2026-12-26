# tb371fc-mainline

This repository ports the Lenovo **TB371FC** (Xiaoxin Pad Pro 12.7, 2023; SM8250 / Snapdragon 870) to the current mainline **LTS** kernel. It is the successor to [TB371FC-6.12](https://github.com/cyjin-yl/TB371FC-6.12).
Shared hardware facts, the toolchain, device-testing rules and pitfalls are in [tb371fc-index](https://github.com/cyjin-yl/tb371fc-index).

## Base

The kernel base is pinned in [`KERNEL_BASE`](KERNEL_BASE). It is now **v7.3.11**. Keep v7.3.10 as the minimum: 7.3.4 to 7.3.9 freeze under memory load ([why](docs/hang-testing.md#the-cause)). On 2026-12-18, 7.4 is at rc7, and the 2026 LTS is most likely 7.4, so the series will be rebased to whichever release is announced as LTS. The reasons are in [docs/migration-from-6.12.md](docs/migration-from-6.12.md).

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
| [`patches/tb371fc/`](patches/tb371fc/) | The series: every TB371FC driver and change, then the board DT. Applies with `git am` to `KERNEL_BASE`. It needs nothing from the 6.12 repository. `0001-01` to `0001-23` are the import from 6.12, [split by function](docs/import-log.md#the-import-as-23-patches). |
| [`patches/mainline-7.3/`](patches/mainline-7.3/) | Two fixes for mainline code, applied after the series. |
| [`patches/perf/`](patches/perf/), [`configs/perf/`](configs/perf/), [`settings/perf/`](settings/perf/) | Performance variants, off unless named in `PERF=`, and Fedora settings to try ([docs/performance.md](docs/performance.md)). |
| [`patches/hexagonrpc/`](patches/hexagonrpc/) | Patches for `hexagonrpcd` 0.5.0, the file server of the sensor DSP (GPL-3.0-or-later). |
| [`settings/sensors/`](settings/sensors/), [`tools/tb-sensors/`](tools/tb-sensors/) | Motion, light and compass sensors and the cover switch on Fedora ([docs/sensors.md](docs/sensors.md)). |
| [`patches/npu/`](patches/npu/) | NPU clock controller and device tree node. Both work on hardware. Applied only with `NPU=1`. |
| [`npu/`](npu/) | The NPU driver, built into the kernel by [`into-kernel.sh`](npu/into-kernel.sh), and the open compiler. |
| [`configs/tb371fc_defconfig`](configs/tb371fc_defconfig) | Kernel configuration (`savedefconfig` form). Only the Qualcomm platform is enabled. |
| [`configs/cmdline.txt`](configs/cmdline.txt) | Kernel command line built into the boot image. |
| [`boot/`](boot/) | Ramdisk contents: `init`, the late module list, and the [firmware manifest](boot/firmware.txt), which gives the source of every file. |
| [`tools/`](tools/) | Build, ramdisk, image and porting tools. [`tools/migration/`](tools/migration/) keeps the one-shot generator of the first board DT from the 6.12 sources. The DT itself now lives in the series and is edited there. |
| [`tools/tb-bootmenu/`](tools/tb-bootmenu/) | The boot menu in `recovery_a`. Developed here since 2026-12-25. |
| [`docs/`](docs/) | [SELinux and the way back when a system does not start](docs/selinux.md), [Speech recognition on GPU and NPU](docs/asr-gpu.md), the import log (each 6.12 change and what became of it), the migration plan, the NPU work, [debugging](docs/debugging.md) (USB kernel console, camera user space), [how to hunt a hard freeze](docs/hang-testing.md). [Which parts are still proprietary](docs/proprietary-parts.md), and what can be opened. Start with the [handoff](docs/handoff.md); see [upstream-audit.md](docs/upstream-audit.md) for the `linux-next` and userspace upstream audit. |

## Build

You need:
- an aarch64 cross GCC and the usual kernel build dependencies;
- a static aarch64 busybox;
- Rust with the target `aarch64-unknown-linux-musl`, for the [boot menu](tools/tb-bootmenu/README.md);
- linux-firmware;
- a rooted tablet for its own vendor firmware.

```sh
git clone --depth=1 --branch $(cat KERNEL_BASE) https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git linux
tools/build.sh linux out                                  # series + config + Image, modules, DTB
tools/extract-firmware.sh /path/to/linux-firmware fw      # adb, rooted tablet; never commit fw/
(cd tools/tb-bootmenu && cargo build --release --target aarch64-unknown-linux-musl)
BUSYBOX=busybox BOOTMENU=tools/tb-bootmenu/target/aarch64-unknown-linux-musl/release/tb-bootmenu FIRMWARE=fw tools/mkramdisk.sh out ramdisk.cpio.gz
tools/mkimage.sh out ramdisk.cpio.gz tb371fc-recovery.img # under 99 MiB, for recovery_a
```

- **Without a kernel build:** the [releases](https://github.com/cyjin-yl/tb371fc-mainline/releases) have the kernel with its modules, the boot menu and the changed Fedora packages. Unpack the kernel to `out` and go on with `extract-firmware.sh`. A complete boot image cannot be offered, because it holds the firmware of a tablet.
- **Flashing** goes only to `recovery_a`, following [device-testing](https://github.com/cyjin-yl/tb371fc-index/blob/main/docs/device-testing.md). That means a backup first, then a read-back with sha256.
- **The boot menu** then starts a system from the microSD card. That system gets this build's modules and firmware read-only.

Before rebasing the series onto a new upstream release, run [`tools/syncheck.sh`](tools/syncheck.sh), [`tools/hunkcheck.py`](tools/hunkcheck.py) and [`tools/bitcheck.py`](tools/bitcheck.py). The reasons are in [docs/import-log.md](docs/import-log.md#static-checks-before-the-build).

## Status

2026-12-24, on the tablet with Fedora 45 and GNOME 51. Details, open work and rollback: **[docs/handoff.md](docs/handoff.md)**.

| Area | State |
|---|---|
| Display (up to 144 Hz), touch, pen, keyboard cover | Work |
| Speakers, microphones, Wi-Fi, Bluetooth, SD card, UFS | Work |
| Cameras | Both work, colours right |
| Charging, suspend | 3 A; suspend works with the root on the SD card |
| Sensors | Motion, light (automatic brightness), compass; the cover as a lid switch; rotation with the keyboard off. Waking still to be tested |
| Vibration | `qcom-pm8150b-haptics`, new driver with the standard force feedback interface; `feedbackd` for applications: [haptics](docs/haptics.md) |
| Device security page | Works with a rebuilt fwupd; shows level 0: [why](docs/device-security.md) |
| UEFI, Secure Boot, TPM | A small UEFI image checks the signature of the tablet's own kernel and starts it on QEMU, up to `/init`; not started on the tablet: [state and what is missing](docs/uefi.md) |
| NPU | Runs networks from the stock compiler and from [our open one](npu/compiler/) with the expected bytes |
| Boot menu | Lit, volume and power keys; no touch yet |
| Stability | The memory-load freeze of 7.3.4 to 7.3.9 is gone; five kernel warnings per boot |
| Pen charging | Driver runs; needs a recheck on the current image |
| USB 3, USB host, DisplayPort | Enabled. USB 3 links at high speed only; the other two are untested |
| Fingerprint reader | Works with `fprintd` through our `libfprint` driver, without vendor code in user space: the enrolled finger is recognised, another one refused. Switched on for login and lock screen, not yet tried there: [state](docs/fingerprint.md#desktop) |

## Licence

Our own work (tools, settings, documentation, the NPU compiler) is **AGPL-3.0-only**, see [LICENSE](LICENSE). Kernel code is not:

- **Kernel patches, drivers, device trees and the kernel configuration** (`patches/`, `npu/*.c`, `npu/*.h`, `npu/tools/capture/`, `configs/tb371fc_defconfig`) keep the licence that each file names, and GPL-2.0-only where none is named. Where the imported drivers come from is in [docs/import-log.md](docs/import-log.md#where-the-code-comes-from).
- **The `hexagonrpcd` patches** (`patches/hexagonrpc/`) are GPL-3.0-or-later, like the program.
- **The ioctl definitions** of the NPU driver (`npu/qcom_npu_accel.h`, `npu/compiler/src/uapi.rs`) are MIT, so any program can use them.
- **The `libfprint` driver** (`userspace/libfprint-tb371fc/`) is LGPL-2.1-or-later, like `libfprint`.
- **The keyword spotter** in `tools/asr/npu/` is from Alibaba, Apache-2.0 ([NOTICE](tools/asr/npu/NOTICE)).

An SPDX line in a file always wins; [REUSE.toml](REUSE.toml) covers the files without one, and the texts are in [LICENSES](LICENSES). Firmware and tables read from the tablet belong to their makers and are not in this repository.
