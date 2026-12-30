# tb371fc-mainline

Mainline Linux **LTS**, open-source **NPU230**, and pure-source **UEFI** port for the **Lenovo TB371FC** (Xiaoxin Pad Pro 12.7, 2023; **Qualcomm SM8250-AC / Snapdragon 870**). This repository is the active successor to [`cyjin-yl/TB371FC-6.12`](https://github.com/cyjin-yl/TB371FC-6.12).

Shared board facts, cross-toolchain setup, real-device flashing rules, Fedora 45 rootfs builders, and cross-OS pitfalls live in [`cyjin-yl/tb371fc-index`](https://github.com/cyjin-yl/tb371fc-index).

## Kernel Base

The upstream Linux tag is pinned in [`KERNEL_BASE`](KERNEL_BASE) (currently **`v7.3.11`**, tracking 7.3.y point releases and ready to rebase onto the 2026 LTS once named). Do **not** go below `v7.3.10`: kernels `7.3.4`–`7.3.9` freeze under memory load ([root cause](docs/hang-testing.md#the-cause)). Migration rationale from 6.12 is documented in [docs/migration-from-6.12.md](docs/migration-from-6.12.md).

## Goals & Engineering Rules

- **Full tablet bring-up on mainline Linux:** 144 Hz dual-DSI DSC display, backlight, touch and pen, keyboard cover, pen charger, 4 speakers + dual microphones, 3 A charging/gauge/BCL/watchdog, USB-C (USB 3.0 + DisplayPort), Wi-Fi & Bluetooth, microSD & UFS, both cameras + SoftISP autofocus, flash, video encode/decode, sensor hub, vibration, fingerprint unlock, SELinux Enforcing, and `tb-bootmenu`.
- **Clean-room open NPU230 stack:** DRM accel kernel driver (`/dev/accel/accel0`) + standalone zero-blob Rust compiler (`npu/compiler/`) written strictly from black-box I/O specifications ([docs/npu-network-format.md](docs/npu-network-format.md), [docs/npu-isa-sweep.md](docs/npu-isa-sweep.md)).
- **Pure-source UEFI & Secure Boot:** minimal EDK2 image (`uefi/`) with zero proprietary blobs and clean-room SM8250 SDCC2 microSD storage.
- **Upstreamability & privacy:** every new driver/patch is kept `checkpatch`-clean in upstream form (submission-ready packages in [`upstream-patches/`](upstream-patches/)). Device-unique material (firmware blobs, serial numbers, Bluetooth MACs, stock partition dumps) is never committed.

## Status (2026-12-26)

Verified on the physical Lenovo TB371FC running **Fedora 45 / GNOME 51 with SELinux Enforcing (0 denials)** unless explicitly marked *QEMU-verified* or *opt-in pending hardware check*. Full details, open work, and rollback steps: **[docs/handoff.md](docs/handoff.md)** and [Issues #14–#20](https://github.com/cyjin-yl/tb371fc-mainline/issues).

| Subsystem | State (2026-12-26) | Evidence / Notes |
| --- | --- | --- |
| **Display, touch, pen, cover** | Working on tablet | Up to 144 Hz dual-DSI DSC without flicker; opt-in orientation/edge-filter sysfs (`0092`) and cover screen-off notify (`0093`–`0094`) merged pending hardware wake check. |
| **Audio (speakers & mics)** | Working on tablet | 4× TFA9894 speakers; dual internal microphones matching stock `mixer_paths_qrd.xml` gains (self-tested up to 3 kHz). |
| **Wi-Fi, Bluetooth, SD, UFS** | Working on tablet | QCA6390 `ath11k`/BT, UHS microSD, UFS storage. |
| **Cameras & autofocus** | Cameras working; AF host-tested | Both cameras work with correct colours; native `libcamera` 0.7.2 SoftISP contrast-AF patches (`userspace/libcamera-tb371fc/`) and zero-image-retention CLI (`tools/camera-af/`) merged (8/8 C++ IPA tests; pending live tablet lens sweep). |
| **Charging, BCL, suspend** | Working on tablet | 3 A charging, thermal throttling, suspend with SD root; opt-in charger watchdog bite recovery (`0088`–`0090`, QEMU-verified) and PM8150B SPMI BCL thermal zones (`0095`–`0097`) + low-battery helper (`settings/power/`) merged. |
| **USB 3 & DisplayPort** | QEMU-verified; hardware pending | Fixed real upstream `typec_set_mode()` missing `typec_retimer_set()` bug (`0091`, QEMU-verified PS5169 CC1/CC2 flip + xHCI SuperSpeed + DP Alt Mode + DP audio on `qemu-tb371fc#272`). Physical OTG/DP monitor untested for lack of adapter/display. |
| **Sensors & vibration** | Working on tablet | Motion, auto-brightness, compass, cover lid switch, rotation without keyboard (`hexagonrpcd` + `libssc`); `qcom-pm8150b-haptics` + `feedbackd` ([docs/haptics.md](docs/haptics.md)). |
| **Fingerprint & SELinux** | Working on tablet | Custom `libfprint` driver (`userspace/libfprint-tb371fc/`) unlocks GNOME lock screen with zero vendor userspace blobs ([docs/fingerprint.md](docs/fingerprint.md)). **SELinux Enforcing** runs with 0 AVC denials ([docs/selinux.md](docs/selinux.md)). |
| **Performance & security** | Working on tablet | CPU 7 reaches 3.19 GHz; GNOME shell frame-pacing clamp doubles 1% low (12 → 25 fps, [docs/frame-pacing.md](docs/frame-pacing.md)); rebuilt `fwupd` security page works ([docs/device-security.md](docs/device-security.md)). |
| **NPU230 (`/dev/accel/accel0`)** | **Working on tablet (Waves 1–5 merged)** | Power levels 1–4 (730 MHz, 0 errors / 10,000 runs). Clean-room Rust compiler matches stock output on **1,018/1,018** samples; runs MobileNet v1 0.25 (`1.7 ms`), MobileNetV3-EdgeTPU (`15.3 ms`), EfficientNet-EdgeTPU-S/M (`25.1 / 44.4 ms`), DeepLabv3 513 + `ARG_MAX` (`25.9 ms`), Keras U-Net 256 (`38.6 ms`), and a **100% Pure-NPU Tiny Transformer Block** (`4.629 ms`, **0/2,048 bytes diff**) bit-exact on `/dev/accel/accel0` ([docs/npu.md](docs/npu.md), [docs/npu-isa-sweep.md](docs/npu-isa-sweep.md)). |
| **Pure-source UEFI & Secure Boot** | QEMU-verified (EL2 & EL1) | `uefi/` builds pure-source `BSD-2-Clause-Patent` SM8250 SDCC2 microSD driver (`SdhciMsmDxe` + EDK2 `SdMmcPciHcDxe`/`SdDxe`), booting signed GPT FAT32 kernels to `/init` and refusing unsigned/tampered/wrong-key images on QEMU ([docs/uefi.md](docs/uefi.md)). Not yet run on physical tablet. |
| **Upstream patch packages** | Ready for owner sign-off | Audited against `linux-next` and `fedora-selinux` rawhide (`upstream-patches/`, [docs/upstream-audit.md](docs/upstream-audit.md)); zero external emails/PRs sent yet. |

## Repository Layout

| Path | Contents |
| --- | --- |
| [`KERNEL_BASE`](KERNEL_BASE) | Upstream Linux release tag the patch series applies to. |
| [`patches/tb371fc/`](patches/tb371fc/) | Board drivers, fixes, and device tree (`0001-01`..`0097`), applied via `git am` directly onto `KERNEL_BASE`. |
| [`patches/mainline-7.3/`](patches/mainline-7.3/) | Mainline 7.3 backports/fixes (3 patches) applied after `patches/tb371fc/`. |
| [`patches/perf/`](patches/perf/), [`configs/perf/`](configs/perf/), [`settings/perf/`](settings/perf/) | Opt-in performance variants enabled via `PERF=` ([docs/performance.md](docs/performance.md)). |
| [`patches/npu/`](patches/npu/), [`npu/`](npu/) | NPU clock controller/DT (`NPU=1`), DRM accel kernel driver ([`npu/into-kernel.sh`](npu/into-kernel.sh)), and clean-room Rust compiler ([`npu/compiler/`](npu/compiler/)). |
| [`uefi/`](uefi/) | Pure-source EDK2 `tb371fc-min` patches (memory map, Secure Boot, `SdhciMsmDxe` SDCC2 storage) and QEMU build/check scripts ([docs/uefi.md](docs/uefi.md)). |
| [`userspace/`](userspace/) | Rebuilt userspace packages: `libfprint-tb371fc`, `libcamera-tb371fc` (SoftISP AF), and `hexagonrpc-tb371fc`. |
| [`patches/hexagonrpc/`](patches/hexagonrpc/), [`patches/libssc/`](patches/libssc/) | Sensor DSP file server (`hexagonrpcd`, GPL-3.0-or-later) and `libssc` patches. |
| [`settings/`](settings/) | Fedora system profiles: `audio`, `haptics`, `pacing`, `perf`, `power`, `selinux`, `sensors`, `touch`. |
| [`upstream-patches/`](upstream-patches/) | Clean, submission-ready `linux-next` kernel patches (including `usb/typec` `0091`) and `fedora-selinux` / `hexagonrpc` / `libssc` patch packages. |
| [`configs/`](configs/), [`boot/`](boot/) | `tb371fc_defconfig`, kernel cmdline, ramdisk `init`, and [`boot/firmware.txt`](boot/firmware.txt) manifest. |
| [`tools/`](tools/) | Kernel/ramdisk/image builders (`build.sh`, `mkramdisk.sh`, `mkimage.sh`, `flash-from-fedora.sh`, `tb-boot-next.sh`, `tb-android-return.sh`), `tb-bootmenu`, `tb-sensors`, `camera-af`, `asr`, and static rebase checks. |
| [`docs/`](docs/) | Start at [handoff.md](docs/handoff.md); see also [npu.md](docs/npu.md), [npu-isa-sweep.md](docs/npu-isa-sweep.md), [npu-network-format.md](docs/npu-network-format.md), [uefi.md](docs/uefi.md), [selinux.md](docs/selinux.md), [camera-af.md](docs/camera-af.md), [charging-usb-stock-plan.md](docs/charging-usb-stock-plan.md), [upstream-audit.md](docs/upstream-audit.md), [debugging.md](docs/debugging.md). |

## Build

Prerequisites: `aarch64` cross-GCC and standard kernel build tools, a static `aarch64` BusyBox, Rust with `aarch64-unknown-linux-musl` (for [`tools/tb-bootmenu`](tools/tb-bootmenu/README.md)), `linux-firmware`, and a rooted TB371FC for extracting its own vendor firmware.

```sh
git clone --depth=1 --branch $(cat KERNEL_BASE) https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git linux
tools/build.sh linux out                                  # patches + defconfig + Image, modules, DTB (add NPU=1 for NPU)
tools/extract-firmware.sh /path/to/linux-firmware fw      # from rooted tablet via adb; never commit fw/
(cd tools/tb-bootmenu && cargo build --release --target aarch64-unknown-linux-musl)
BUSYBOX=busybox BOOTMENU=tools/tb-bootmenu/target/aarch64-unknown-linux-musl/release/tb-bootmenu FIRMWARE=fw LVM=lvm.static \
  tools/mkramdisk.sh out ramdisk.cpio.gz
tools/mkimage.sh out ramdisk.cpio.gz tb371fc-recovery.img # < 99 MiB, for recovery_a
```

- **`LVM=`** is a static aarch64 `lvm`, for systems on logical volumes, the recommended layout ([rootfs](https://github.com/cyjin-yl/tb371fc-index/tree/main/rootfs#recommended-layout-lvm)). Alpine's `lvm2-static` package has it as `/usr/sbin/lvm.static`. It adds about 1 MB.
- **Prebuilt kernels & packages:** unpack a release tarball from [Releases](https://github.com/cyjin-yl/tb371fc-mainline/releases) into `out` and continue from `extract-firmware.sh`.
- **Flashing:** write **only** to `recovery_a` following [device-testing.md](https://github.com/cyjin-yl/tb371fc-index/blob/main/docs/device-testing.md) (or `tools/flash-from-fedora.sh` on a running Fedora tablet, which backs up `recovery_a`, verifies SHA-256 + AVB footer, and rolls back on mismatch).
- **Pre-rebase static checks:** run [`tools/syncheck.sh`](tools/syncheck.sh), [`tools/hunkcheck.py`](tools/hunkcheck.py), [`tools/compatcheck.py`](tools/compatcheck.py), and [`tools/bitcheck.py`](tools/bitcheck.py) before rebasing onto a new upstream tag.

## Licence

Original tools, settings, documentation, and the open NPU compiler are **AGPL-3.0-only** ([LICENSE](LICENSE)). Component-specific exceptions:

- **Kernel patches, drivers, device trees, and defconfig** (`patches/`, `npu/*.c`, `npu/*.h`, `npu/tools/capture/`, `configs/tb371fc_defconfig`): per-file SPDX licence (`GPL-2.0-only` where omitted; provenance in [docs/import-log.md](docs/import-log.md#where-the-code-comes-from)).
- **UEFI pure-source code** (`uefi/`): `BSD-2-Clause-Patent`.
- **`hexagonrpcd` patches** (`patches/hexagonrpc/`): `GPL-3.0-or-later`.
- **NPU ioctl UAPI** (`npu/qcom_npu_accel.h`, `npu/compiler/src/uapi.rs`): `MIT`.
- **`libfprint` / `libcamera` userspace packages** (`userspace/libfprint-tb371fc/`, `userspace/libcamera-tb371fc/`): `LGPL-2.1-or-later`.
- **Keyword spotter** (`tools/asr/npu/`): Alibaba `Apache-2.0` ([NOTICE](tools/asr/npu/NOTICE)).

An SPDX header in a file always takes precedence; [REUSE.toml](REUSE.toml) covers files without one and full texts live in [LICENSES/](LICENSES/). Vendor firmware and device tables are never included.
