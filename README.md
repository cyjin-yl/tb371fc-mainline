# tb371fc-mainline

This repository ports the Lenovo **TB371FC** (Xiaoxin Pad Pro 2021, SM8250 / Snapdragon 870) to the current mainline **LTS** kernel. It is the successor to [TB371FC-6.12](https://github.com/cyjin-yl/TB371FC-6.12).
Shared hardware facts, the toolchain, device-testing rules and pitfalls are in [tb371fc-index](https://github.com/cyjin-yl/tb371fc-index).

## Base

The kernel base is pinned in [`KERNEL_BASE`](KERNEL_BASE). It is now **v7.3.9**. On 2026-12-18, 7.4 is at rc7, and the 2026 LTS is most likely 7.4, so the series will be rebased to whichever release is announced as LTS. The reasons are in [docs/migration-from-6.12.md](docs/migration-from-6.12.md).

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

## Status

Repository created on 2026-12-18. The first steps are:

1. Import the series.
2. Write the board DT.
3. Build 7.3.9.
4. Boot it on the device through the boot menu.
