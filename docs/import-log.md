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

### Where the code comes from

Checked on 2026-12-24 by comparing file contents, not names. All of it is GPL-2.0; the exact form is in each file.

| Code in the series | Source, commit | How close |
|---|---|---|
| `sound/soc/codecs/tfa98xx-downstream/` | [sdm845-mainline](https://gitlab.com/sdm845-mainline/linux) `121d75c9b5d8` (David Heidelberg, Joel Selvaraj), which imported [j0sh1x/tfa98xx](https://github.com/j0sh1x/tfa98xx), NXP/Goodix driver v6.7.14 | the 6.12 import is the same patch, byte for byte. Only `tfa98xx.c` and `tfa_dsp.c` were changed since. `tfa.h` and `tfa_service.h` had lost their notice; it is back, copied from j0sh1x `e4f2622dc07f` |
| `drivers/input/touchscreen/nt36523/` | [sm8150-mainline](https://gitlab.com/sm8150-mainline/linux) `5181e1358ddd` (branch `sm8150/6.14.11`): driver by Jianhua Lu (`79a31e1cc235`), pen by map220v (`b892ed042889`), Nicola Guerrera, tx0. Before that: Xiaomi's nabu kernel, [MiCode](https://github.com/MiCode/Xiaomi_Kernel_OpenSource) `71b6effd2dfa`, from Novatek | about 90 % of the lines. The NT36532 memory maps are from Novatek's GPL driver in [Lenovo's TB371FC kernel](https://github.com/tem423/android_kernel_lenovo_tb371fc) `786e75cf661a`, `drivers/input/touchscreen/nt36532/`: all values are the same (`FW_HISTORY_ADDR` is `MMAP_HISTORY_EVENT0` there, `CASCADE_ENABLE_*` is `ENB_CASC_REG`) |
| `drivers/media/i2c/s5k4h7.c`, register tables | MediaTek, 2019, in [Hadenix' kernel](https://github.com/Hadenix/kernel_umidigi_f2_mt6771_4.14) `e494bc66f92d` | the same values. The stock tables differ in eight registers and are not in the source |
| `drivers/media/i2c/gt9772.c`, address, unlock write, DAC registers | MediaTek, 2016, `GT9772AF.c` in the same tree | the rest is ours. The stock settings of the lens are not in the source |
| `drivers/media/i2c/hi1339.c` | ours; no register table in it | compared with MediaTek ([OnePlus' kernel](https://github.com/OnePlusOSS/android_kernel_5.10_oneplus_mt6983) `ff51a39c66a8`: 47 of 90 mode registers the same) and Samsung ([A137f](https://github.com/physwizz/A137f) `2d8ab40ed57d`: 62 of 90) |
| `drivers/usb/typec/mux/ps5169.c` | Esteban Urrutia, 2026 | changed for this board |
| `drivers/power/supply/qcom_pm8150b_charger.c` | ours, written after The Linux Foundation's `smb5` driver in [LineageOS' sm8250 kernel](https://github.com/LineageOS/android_kernel_xiaomi_sm8250) `a04dba03999b` | register names, bits and scales |
| `drivers/gpu/drm/panel/panel-novatek-nt36523.c`, TB371FC part; the values of the board DT | the stock device tree of the tablet | the start sequences as they are there. 62 of the 82 different panel writes are in no public driver we found (compared with [this tree](https://github.com/tb371fc-desktop/linux-android-msm-lenovo-p12) `6d53db15dd8c`) |
| `drivers/video/backlight/tb371fc-ktz8866.c` | ours | - |

**Why the camera tables are loaded from files.** Register numbers that only the closed camera files have come without a licence. For the front camera no public table is equal to the stock one, and ten registers are in none of them, so a mix would be a table that nobody has tested. Its modes therefore come from the tablet itself, like its start table before. For the back camera the public table is complete, so it is the default, and the stock one replaces it as a whole when the file is there. `tools/camx-init.py` has the SHA-256 of every table that was tested, and says if the one it cut is the same.

## Result on 7.3.9

The series is two patches on top of v7.3.9, in [`patches/tb371fc/`](../patches/tb371fc/). (Since 2026-12-22 the base is v7.3.10: every patch applied unchanged. Patches 0003 onwards came after this import.) The fixups found by the static checks are folded in.

1. `tb371fc: import the 6.12 TB371FC series onto 7.3.9`. It covers:
   - every new driver file;
   - 47 of the 61 modified files;
   - Kconfig and Makefile hooks.
2. `arm64: dts: qcom: sm8250: add Lenovo TB371FC`. This is the board DT.

### Modified files, by outcome

| Outcome | Files | Why |
|---|---|---|
| Applied | 42 | Upstream did not touch the surrounding code, or `patch` placed the hunk with fuzz. Five fuzzy placements were wrong; see [Static checks](#static-checks-before-the-build). |
| Already upstream | `dpu_hw_ctl.h` `intf_master`; DSC width rounding in `dpu_encoder_phys_vid.c` | 7.3 has the same change. |
| Replaced by an upstream mechanism | DSC slice-per-packet in `dsi_host.c` (3 hunks) | 7.3 has `MIPI_DSI_MODE_DSC_ALL_SLICES_IN_PKT`. The panel sets this flag instead of patching the DSI host. |
| Merged by hand | `dpu_encoder_phys_vid.c` (seamless porch update, CTL flush), `dpu_encoder.c`, `panel-novatek-nt36523.c` | See below. |
| Dropped | arm64 `head.S`, `setup.c`, `mmu.c`, `pi/map_range.c`, `Kconfig.debug`, `init/main.c` | Early framebuffer markers and MMU-stage traces, used only for bring-up. The board boots through ABL with a normal DT now. |
| Dropped | `adreno_device.c`, `msm_drv.c` | The headless-GPU path existed only while the display ran on simplefb. |
| Dropped | `interconnect/core.c`, `i2c-qcom-geni.c`, `q6asm-dai.c` | Diagnostics: the L3 bandwidth snapshot, the keyboard-cover timeout trace, and the mic-diagnostic DAI. |
| Dropped | `net/socket.c` | This was the 6.12.114 L2CAP `getsockopt_iter` shim, a stable-backport gap. 7.3 is consistent there. |
| Dropped | `serial_core.c` | It only reordered the port report. |
| Dropped | `dpu_rm.c` (one CTL when the CTL has `DPU_CTL_ACTIVE_CFG`) | 7.3 already uses a single CTL on DPU 5.0 and later (`!rm->has_legacy_ctls`). |
| Dropped (to be tested) | `venus/*` (vdec clock follows input rate) | `iris` covers sm8250 on 7.3. Both are built (`VIDEO_QCOM_VENUS=m`, `VIDEO_QCOM_IRIS=m`), and iris is compared against venus for 4K at 2x playback. |

### Hand merges

- **`dpu_encoder_phys_vid.c`**
  - The `update_porch` op (seamless refresh-rate change) went in unchanged.
  - The single-flush test used `DPU_CTL_ACTIVE_CFG`. 7.3 removed that feature bit in favour of `mdss_ver->core_major_ver >= 5`, so the test now uses the version.
  - `setup_timing_gen()` lost its `mdss_ver` argument.
- **`dpu_encoder.c`**
  - The refresh-lock and porch-only code applied, but `patch` put the whole block inside `dpu_encoder_helper_split_config()`. It now sits before `dpu_encoder_update_topology()`.
  - 7.3 renamed `struct drm_atomic_state` to `struct drm_atomic_commit` (`drm_atomic_commit_alloc`, `drm_atomic_commit_put`), and the DSI hosts moved from `priv->dsi` to `priv->kms->dsi`.
  - 7.3 has no encoder `atomic_check`. The decision to keep a porch-only refresh change as a non-modeset commit is now `dpu_encoder_is_seamless_refresh()`, which `dpu_crtc_atomic_check()` calls before it reassigns resources. That is still before `drm_atomic_check_only()` tests `needs_modeset`, so such commits keep working without `ALLOW_MODESET`, as on 6.12.
  - The per-CTL ownership hunks were not taken. 7.3 assigns one active CTL to both interfaces (`num_ctl == 1`) and already counts the interfaces for the DSC topology, which is what those hunks did for 6.12.
- **`dpu_crtc.c`**: the refresh apply in `dpu_crtc_atomic_flush()` had landed in `_dpu_crtc_setup_cp_blocks()`, where it would have run only on colour-management changes. It was moved back.
- **`panel-novatek-nt36523.c`**
  - The TB371FC driver as it ran on 6.12 is the base.
  - Upstream's 7.3 versions of the elish BOE, elish CSOT and J606F init sequences replace ours.
  - The 7.3 helpers are used: `devm_drm_panel_alloc`, `drm_of_get_panel_orientation`, and `mipi_dsi_dual*`, which are now in `drm_mipi_dsi.h`, so our local copies were deleted.

- **`drm_panel.c` / `drm_panel.h`**: the refresh-lock API had landed inside `drm_panel_enable()`, and its prototypes inside `struct drm_panel`. Both were moved out.
- **`sm8250.c`** (sound): 7.3 dropped the SoundWire `hw_params` op from the machine driver. The primary-TDM slot and channel-map setup is now its own `sm8250_snd_hw_params()`.
- **`qcom_pm8150b_charger.c`**: `devm_power_supply_get_by_phandle()` is now `devm_power_supply_get_by_reference()`, `power_supply_config.of_node` is now `.fwnode`, and `platform_driver.remove_new` is now `.remove`.
- **`sdhci-msm.c`**: `sdhci_pltfm_init()` is device-managed in 7.3, so the error path returns instead of jumping to `pltfm_free`.
- **`tfa98xx.c`**: `snd_soc_component_get_dapm()` is now `snd_soc_component_to_dapm()`.

## The import as 23 patches

Until 2026-12-24 the import was one patch of 45,000 lines, `0001`. It is now `0001-01` to `0001-23` ([issue #2](https://github.com/cyjin-yl/tb371fc-mainline/issues/2)). Bindings come first, and each patch comes after those that it needs. "Applied" includes small changes for the API of 7.3.

| Patch | Content | From the 6.12 series |
|---|---|---|
| 01 | DT bindings | applied |
| 02 | 150 MHz for SDCC2 | applied |
| 03 | SD card: switched redriver, 1.8 V pads | applied |
| 04 | DP drive level of the v4 PHY | applied |
| 05 | PS5169 redriver | applied |
| 06 | MM8013: status from the charger | applied |
| 07 | PM8150B charger | applied |
| 08 | Dual KTZ8866 backlight | applied |
| 09 | CTN730 stub, replaced by `0043` | applied |
| 10, 11, 12 | GT9772, Hi-1339, S5K4H7 | tables moved to files |
| 13 | TFA98xx codec | applied |
| 14 | Primary TDM back end | applied |
| 15 | i2c-hid wake GPIO | applied |
| 16 | `drm_panel`: agree on a frame rate | hunks placed by hand |
| 17 | DSI PHY profile of the board | applied; its bit is fixed by `0003` |
| 18 | Stop the bootloader's timing engines | applied |
| 19 | DPU catalog entry | rebuilt on 7.3's catalog |
| 20 | Dual DSI with DSC on one CTL | merged by hand |
| 21 | Frame rate change without a modeset | merged by hand |
| 22 | The two panels | merged by hand |
| 23 | NT36523 touch and pen | applied |

- **Numbers from `0002` on did not change.** Commits, documents and logs name patches by these numbers.
- **`0003` is not folded into 17,** and `0043` not into 09, so the split changes no code. For a bisect on the tablet this means: there is no board before `0002`, and the panel needs `0003` and `0004`.
- **Checked:** `git am` of `patches/tb371fc`, `patches/mainline-7.3` and `patches/npu` on v7.3.10 gives the same tree with the old and the new files (`600b7c7f75df`).
- **Built after every patch** (2026-12-24, `Image` and all modules, the configuration of the tablet): all 23 steps build. 22 of them without a compiler warning; `0001-13` has 40, all in the imported TFA98xx driver (18 missing prototypes and 10 enum conversions among them), the same code as before the split. Only the state after the whole series has run on the tablet.

## Static checks before the build

A full build takes tens of minutes. It also stops at the first failing directory, so each run shows only a few errors. Two static checks find a whole porting round's problems in about two minutes instead.

1. **[`tools/syncheck.sh`](../tools/syncheck.sh)**: compiles every imported or changed `.c` file with `-fsyntax-only`.
   - It uses the kernel's own compiler command, taken from any module's `.cmd` file once the build has started.
   - It runs the files in parallel in the build container and writes nothing into the build dir.
   - It catches renamed or removed APIs and changed struct members.
   - Directories whose Makefile adds include paths (msm's generated register headers, `dsi.h`) get them from a small table in the script.
2. **[`tools/hunkcheck.py`](../tools/hunkcheck.py)**: checks hunk placement without a compiler.
   - It splits the old vanilla file, the old ported file and the new ported file into top-level items (functions, structs, tables, exports).
   - It checks that every line the series adds to an item is in the same item of the new file.
   - It finds fuzzy hunks that landed in the wrong function. Those can compile cleanly and still be wrong: the `dpu_crtc.c` case above would have built if it had not used a local variable.

The first run on this import:

| Check | Files | Found |
|---|---|---|
| `syncheck.sh` | 32 | 18 failing files from 7 root causes. Two misplaced `drm_panel` hunks broke every user of `drm_panel.h`. |
| `hunkcheck.py` | 47 | 3 misplaced code blocks (`dpu_crtc`, `dpu_encoder` ×2) and a redundant `dpu_rm` hunk. Every MISSING line was read and is an intentional 7.3 adaptation (listed above). |

The first full build still found one more: `dpu_6_0_sm8250.h`. The series copies the SM8250 display catalog into `dpu_tb371fc_cfg`. On 7.3 that copy no longer matched the struct (one `vbif` pointer, `dpu_cdm_5_x`), and `patch` had put it inside the upstream table.
- **Why syncheck missed it:** no file the series edits includes that header; only upstream's `dpu_hw_catalog.c` does.
- **Check change:** `syncheck.sh` now also compiles every `.c` file that includes a header the series touches. With that, the import is 81 files.
- **Code change:** the board table is now built from 7.3's own `dpu_sm8250_cfg` with only `.caps` swapped, and the upstream table is left untouched. It cannot drift from upstream again.

Both now report clean: 0 failing files, and nothing misplaced except the porch-only test that was deliberately moved into `dpu_encoder_is_seamless_refresh()`.

Both checks passed, and the first 7.3 image still showed nothing: backlight on, panel black. The series had moved a board flag onto a bit that upstream had since taken.
- **What happened:** the 6.12 board patch defines `DSI_PHY_7NM_QUIRK_TB371FC_CLK_CFG0` as `BIT(5)`. 7.3 added `DSI_PHY_7NM_QUIRK_V7_2` on the same bit, so every `quirks & DSI_PHY_7NM_QUIRK_V7_2` test was true for the TB371FC PHY. SM8250 was programmed as a V7.2 (3 nm) PHY.
- **How it was found:** a debugfs register dump (`/sys/kernel/debug/dri/0/kms`) taken on 6.12 and on 7.3, both at the text console, compared register by register. The DSI PHY blocks differed in `VREG_CTRL_0/1` (0x53/0x5c → 0x56/0x19), `CMN_CTRL_4` (0 → 0x04), `GLBL_RESCODE_OFFSET_TOP/BOT` (3d/39 → 3c/38) and the clock-lane configuration. Those are exactly the values in the driver's V7.2 branch. The clock rates were identical, so this was not a timing problem.
- **Code change:** [`patches/tb371fc/0003`](../patches/tb371fc/) moves the board flag to `BIT(31)`, away from upstream's version bits.
- **Check added:** **[`tools/bitcheck.py`](../tools/bitcheck.py)** lists every `#define … BIT(n)` that a series patch adds and that shares its bit with a sibling flag of the same prefix. It reports this collision, and nothing on the tree with the fix. It only reports macros the series adds, because upstream has unrelated register fields with the same names and bits.

With the bit fixed, the PHY's analog settings and the whole DSI controller matched 6.12, and the panel still only flickered. The dump showed two more differences from 6.12 and the stock kernel, both fixed in [`patches/tb371fc/0004`](../patches/tb371fc/):
- **PLL `SYSTEM_MUXES` stayed 0 instead of 0xc0.** 7.3 counts PLL-bias users. `vco_set_rate()` turns the bias on and off, leaving the register 0. `dsi_7nm_phy_enable()` then sets the count to 1 and writes `CMN_CTRL_0` only, and `vco_prepare()` sees a non-zero count and writes nothing. The board quirk now makes `phy_enable` write 0xc0 too.
- **pclk came from bit/1 ÷ 6 instead of bit/2 ÷ 3** (`CLK_CFG0` 0x61 / `CLK_CFG1` 0x30 instead of 0x31 / 0x31). Same rate, different path. The board quirk pins the pclk mux to bit/2.

With both, 7.3 shows GNOME (ml4). [`patches/tb371fc/0005`](../patches/tb371fc/) drops `rotation = <270>` from the panel node: the native 2944x1840 mode is upright landscape, and the property made GNOME and fbcon start in portrait.

## Parity with 6.12

With a picture on screen, 7.3 still lost Bluetooth, audio, video decode, the charger and the 144 Hz mode. None of them were kernel regressions in the drivers themselves; each was a 6.12-era workaround that did not survive the move, or a new 7.3 check. They are fixed at the source instead of being carried over again.

| Lost on 7.3 | Root cause | Fix |
|---|---|---|
| Bluetooth | `Unknown symbol crypto_alloc_kpp`: the initramfs loaded modules from a hand-kept `insmod` list, and its order no longer matched 7.3's dependencies | No list. [`boot/init`](../boot/init) loads by modalias (`coldplug()`), so `modprobe` resolves dependencies from `modules.dep`; the root fs's udev does the same after the switch |
| Audio (all of it) | the LPASS pinctrl, codec macros, SoundWire and the card sat in `devices_deferred` on `va_macro: unable to get macro clock`. The clock comes from the ADSP, and the ADSP had no firmware (`adsp.mbn` -2) | The boot image carries the DSP firmware (`boot/firmware.txt`, `device-pil`): `tools/extract-firmware.sh` joins the split `.mdt/.bNN` images into one `.mbn` each |
| Speakers | the tfa98xx container was picked by a 6.12 symlink script | [`patches/tb371fc/0008`](../patches/tb371fc/): the driver reads `firmware-name` from DT; the DT names `lenovo/tb371fc/tfa98xx.cnt`, and the extraction tool picks QS or YC from what stock Android chose |
| Video decode | 7.3 binds `qcom-iris` to the SM8250 video block, and its firmware was a runtime symlink into the mounted modem partition (`ELOOP`) | Iris only (`VIDEO_QCOM_VENUS` off); [`0007`](../patches/tb371fc/) names one squashed `venus.mbn` |
| Charger status | an overlay file still blacklisted `qcom_pm8150b_charger` from the first hardware test | removed from the overlay (TB371FC-6.12) |
| 144 Hz | 7.3's new `dpu_crtc_mode_valid()` estimated the core clock from `mode->clock` (htotal-based): 501 MHz against SM8250's 460 MHz. The perf code, which sets the clock, uses `hdisplay x vtotal x fps`: 456 MHz | [`0006`](../patches/tb371fc/): `mode_valid` uses the perf code's own estimate, so the two cannot disagree |
| Keyboard cover | `i2c_hid_of 13-0060` failed with -EINVAL. The cameras, new on 7.3, enabled both CCIs, and the SoC's default CCI state muxes both I2C buses of each. CCI1 bus 1 is GPIO107/108, and GPIO108 is the cover's wake line | [`0009`](../patches/tb371fc/): each CCI claims only the pins of bus 0 (the one with a camera); the unused buses are disabled |
| Bluetooth (after the module order fix) | `qcom_geni_serial 998000.serial: Invalid line -19`: no `hsuart` alias, so uart6 and its serdev child never existed | [`0010`](../patches/tb371fc/): `hsuart0 = &uart6` |
| Bluetooth address | on 6.12 a user-space service set the factory address from a hand-typed file in the root fs; the new root had none, so the controller stayed unconfigured | [`0011`](../patches/tb371fc/): a `local-bd-address` placeholder in the DT, which btqca uses when the controller reports its NVM default. `tools/extract-firmware.sh` reads the address from Android (`DEST.bd-address`), and `tools/mkimage.sh` with `BDADDR=` writes it into the image's DTB copy (`tools/dtb-set-bdaddr.py`). The kernel sets it on any distribution |
| Cameras | both sensors probed and `cam -l` listed them, but neither streamed usefully: the front HI-1339 had no `hi1339/tb371fc-init.bin` (the 6.12 root carried it by hand), libcamera had no IPA (`No IPA found`), the back S5K4H7 had no `get_selection`, and camss got dummy regulators for its CSI PHY | the manifest's new `device-camx:0x0790` source cuts the init table from the CamX module (`tools/camx-init.py`); [`0013`](../patches/tb371fc/): S5K4H7 reports its 3280x2464 array and per-mode crops; [`0014`](../patches/tb371fc/): `vdda-phy`/`vdda-pll` supplies (L5A, L9A); the root installs `libcamera-ipa`. ml9: 8 frames from each (front 4200x3120, back 3256x2448) |
| hwrng | `QCOM_RNG` was renamed `HW_RANDOM_QCOM`, so `olddefconfig` dropped it | `HW_RANDOM_QCOM=m`. `CRYPTO_DEV_QCE` stays off: upstream marks it `BROKEN` in 7.3 |

Two static checks find this class of loss before a boot:

```sh
DTC=out/scripts/dtc/dtc tools/compatcheck.py NEW.dtb NEW/lib/modules/REL OLD.dtb OLD/lib/modules/OLDREL
```

[`tools/compatcheck.py`](../tools/compatcheck.py) maps every enabled DT node's `compatible` to a module alias or a built-in driver, and lists the nodes the old build drove and the new one cannot. On the first 7.3 build it reported `qcom_rng`, `qcrypto` and the two venus subnodes (iris drives the parent). On the device, `/sys/kernel/debug/devices_deferred` lists every driver waiting on a supplier, with the reason; empty is the goal. It does not show a probe that failed outright: also read `dmesg | grep 'probe with driver'` and `/sys/kernel/debug/pinctrl/*/pinmux-pins` (who owns each pin).

Run all three after every rebase onto a new upstream release, before the build:

```sh
tools/syncheck.sh files.txt                      # files.txt: the series' .c files
tools/hunkcheck.py linux-6.12.114 linux-6.12.114-tb371fc linux-7.3.9 $(cat files.txt)
tools/bitcheck.py linux-7.3.9 v7.3.9             # flags our patches add that share a bit
```

## Board DT

[`tools/migration/mkboard-dts.py`](../tools/migration/mkboard-dts.py) built the first `sm8250-lenovo-tb371fc.dts` from the 6.12 source DT plus each change in the device's running DT (r50). The running DT had moved on through decompiled edits. tb371fc-index `tools/dtbdiff.py` listed those changes, and each one is written as source. That was a one-time step. The DT is now part of the series (`patches/tb371fc/0002`) and is edited there; the generator is kept only as a record.

Compared with r50, the new DT differs in four ways:

- **7.3 upstream SoC DT changes**: PCIe global IRQ, DP stream 1 clock, the timer flags, and the venus subnodes.
- **One r50 debug item, not carried**: a diagnostic model string. The `hsuart0` alias was first dropped as a second one; that was wrong. `qcom_geni_serial` numbers every non-console UART from it, and without it the Bluetooth UART never registers. [`0010`](../patches/tb371fc/) restores it.
- **Restored PON restart reasons**: 7.3's `pm8150.dtsi` no longer sets them. The stock ABL needs them for `reboot recovery` and `reboot bootloader`.
- **The cleaned-up pin states for the camera MCLK**, which merge with the upstream nodes of the same name.

## Build

`mlbuild.sh` uses:

- the same pinned container as the 6.12 builds;
- GCC 14.2 and binutils;
- the shared ccache;
- all cores (`-j$(nproc)`) at the lowest CPU and I/O priority (`nice -n 19 ionice -c 3`). A fixed cap such as `-j12` leaves cores idle whenever the host's other work is quiet. At lowest priority the build takes only idle time, and the host owner's jobs still win the moment they need a core. The niceness is inherited into the container (checked: `nice` inside prints 19).

The config is r51's, put through `olddefconfig`. These settings differ from it:

- `LOCALVERSION=-tb371fc`;
- `IPV6=y` (7.3 made it boolean);
- `VIDEO_QCOM_IRIS=m`, with `VIDEO_QCOM_VENUS` off (one driver per block);
- `HW_RANDOM_QCOM=m` (the renamed `QCOM_RNG`).

The 7.3 config also switches off every SoC platform except `ARCH_QCOM`. That is 41 `ARCH_*` symbols: Apple, Rockchip, Tegra, Renesas and the rest. r51 inherited them from the arm64 defconfig.
- Their drivers can never bind on the tablet.
- They made up roughly half of the build's objects.
- The tablet's own drivers are unaffected: generic subsystems do not depend on the platform symbols.
