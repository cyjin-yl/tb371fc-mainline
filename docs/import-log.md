# Importing the 6.12 series onto 7.3.9 (2026-12-18)

This records what was done with each 6.12 change, and why. The plan is in [migration-from-6.12.md](migration-from-6.12.md); this file records the outcome.

## Source of the 6.12 delta

The 6.12 kernel the device runs (r51) is built from a prepared tree: vanilla 6.12.114 plus the series, plus later edits in the working tree. That tree is the ground truth, not the patch files in TB371FC-6.12, which lag it.

`diff -r` of vanilla 6.12.114 against that tree gives:

- **56 new files**:
  - drivers: NT36523 SPI touch/pen, TFA98xx codec, pm8150b charger, PS5169, CTN730, S5K4H7, HI1339, GT9772, dual KTZ8866;
  - their bindings;
  - an outdated copy of the board DT.
- **61 modified files**.

## Result on 7.3.9

The series is two commits on top of v7.3.9. They go into `patches/tb371fc/` once the first build passes.

1. `tb371fc: import the 6.12 TB371FC series onto 7.3.9`. It covers:
   - every new driver file;
   - 47 of the 61 modified files;
   - Kconfig and Makefile hooks.
2. `arm64: dts: qcom: sm8250: add Lenovo TB371FC`. This is the board DT.

### Modified files, by outcome

| Outcome | Files | Why |
|---|---|---|
| Applied cleanly | 42 | Upstream did not touch the surrounding code. |
| Already upstream | `dpu_hw_ctl.h` `intf_master`; DSC width rounding in `dpu_encoder_phys_vid.c` | 7.3 has the same change. |
| Replaced by an upstream mechanism | DSC slice-per-packet in `dsi_host.c` (3 hunks) | 7.3 has `MIPI_DSI_MODE_DSC_ALL_SLICES_IN_PKT`. The panel sets this flag instead of patching the DSI host. |
| Merged by hand | `dpu_encoder_phys_vid.c` (seamless porch update, CTL flush), `dpu_encoder.c`, `panel-novatek-nt36523.c` | See below. |
| Dropped | arm64 `head.S`, `setup.c`, `mmu.c`, `pi/map_range.c`, `Kconfig.debug`, `init/main.c` | Early framebuffer markers and MMU-stage traces, used only for bring-up. The board boots through ABL with a normal DT now. |
| Dropped | `adreno_device.c`, `msm_drv.c` | The headless-GPU path existed only while the display ran on simplefb. |
| Dropped | `interconnect/core.c`, `i2c-qcom-geni.c`, `q6asm-dai.c` | Diagnostics: the L3 bandwidth snapshot, the keyboard-cover timeout trace, and the mic-diagnostic DAI. |
| Dropped | `net/socket.c` | This was the 6.12.114 L2CAP `getsockopt_iter` shim, a stable-backport gap. 7.3 is consistent there. |
| Dropped | `serial_core.c` | It only reordered the port report. |
| Dropped (to be tested) | `venus/*` (vdec clock follows input rate) | `iris` covers sm8250 on 7.3. Both are built (`VIDEO_QCOM_VENUS=m`, `VIDEO_QCOM_IRIS=m`), and iris is compared against venus for 4K at 2x playback. |

### Hand merges

- **`dpu_encoder_phys_vid.c`**
  - The `update_porch` op (seamless refresh-rate change) went in unchanged.
  - The single-flush test used `DPU_CTL_ACTIVE_CFG`. 7.3 removed that feature bit in favour of `mdss_ver->core_major_ver >= 5`, so the test now uses the version.
  - `setup_timing_gen()` lost its `mdss_ver` argument.
- **`dpu_encoder.c`**
  - The refresh-lock and porch-only code applied.
  - The per-CTL ownership hunks were not taken. 7.3 assigns one active CTL to both interfaces (`num_ctl == 1`) and already counts the interfaces for the DSC topology, which is what those hunks did for 6.12.
  - A fuzzy hunk landed in the wrong function. It was removed.
- **`panel-novatek-nt36523.c`**
  - The TB371FC driver as it ran on 6.12 is the base.
  - Upstream's 7.3 versions of the elish BOE, elish CSOT and J606F init sequences replace ours.
  - The 7.3 helpers are used: `devm_drm_panel_alloc`, `drm_of_get_panel_orientation`, and `mipi_dsi_dual*`, which are now in `drm_mipi_dsi.h`, so our local copies were deleted.

## Board DT

[`tools/mkboard-dts.py`](../tools/mkboard-dts.py) builds `sm8250-lenovo-tb371fc.dts` from the 6.12 source DT plus each change in the device's running DT (r50). The running DT had moved on through decompiled edits. tb371fc-index `tools/dtbdiff.py` listed those changes, and each one is written as source.

Compared with r50, the new DT differs in four ways:

- **7.3 upstream SoC DT changes**: PCIe global IRQ, DP stream 1 clock, the timer flags, and the venus subnodes.
- **Two r50 debug items, not carried**: a diagnostic model string and an `hsuart0` alias.
- **Restored PON restart reasons**: 7.3's `pm8150.dtsi` no longer sets them. The stock ABL needs them for `reboot recovery` and `reboot bootloader`.
- **The cleaned-up pin states for the camera MCLK**, which merge with the upstream nodes of the same name.

## Build

`mlbuild.sh` uses:

- the same pinned container as the 6.12 builds;
- GCC 14.2 and binutils;
- the shared ccache.

The config is r51's, put through `olddefconfig`. Three settings differ from it:

- `LOCALVERSION=-tb371fc`;
- `IPV6=y` (7.3 made it boolean);
- `VIDEO_QCOM_IRIS=m`.
