# 7.3 patches under test

Fixes found while hunting the display-path hang (see `docs/debugging.md`). Apply them after `patches/tb371fc/`, on v7.3.11 as pinned in [`KERNEL_BASE`](../../KERNEL_BASE).

- `0001` drm/msm/dpu: compute perf from the state being checked. Verified with `planestorm`: no stuck `-E2BIG`, and over-limit frames are rejected per frame. It does not cure the hang.
- `0002` rpmhpd: MX ≥ MMCX on SM8250, as Android does. Verified: `mx/sub_domains` lists `mmcx`, and MX = MMCX = 256 at the desktop. It does not cure the hang.
- `0003` drm/msm: fence deadline boost after the seqno rollover. Not part of the hang work; found by reading the code, compiled, not tested on the tablet. See [`docs/frame-timing.md`](../../docs/frame-timing.md#gpu-driver).

Config: the 7.3 `.config` now has `CONFIG_INPUT_UINPUT=m` (Fedora uses it for virtual input devices) and `CONFIG_UHID=m` (needed for Bluetooth HID).
