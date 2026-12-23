<!-- Copied from TB371FC-6.12 docs/MAINLINE_7_3_EVALUATION.md (2026-12-18); maintained here from now on. -->

# Moving the TB371FC port from 6.12 to 7.3 (evaluated 2026-12-18)

## Which kernel is the next LTS

kernel.org on 2026-12-18 lists:

- stable **7.3.9** (released 2026-12-14);
- mainline **7.4-rc7** (2026-12-13);
- longterm 6.18, 6.12, 6.6 and 6.1.

The yearly LTS is normally the last release of the calendar year. If 7.4 is released before the end of December, it will most likely be the 2026 LTS. If it slips into January, 7.3 is the candidate.

Port to **7.3.y now** and rebase onto 7.4 when the LTS is announced. One release is a small step, and the work below is the same for both.

## What 7.3 already has that 6.12 lacked

| Area | 7.3 upstream | Effect on our port |
|---|---|---|
| Video decode/encode | `iris` driver supports `qcom,sm8250-venus` (HFI gen1, decoder and encoder caps) | Replaces our venus patch (`vdec clocks follow input rate`). Test iris against venus for 4K and 2x playback. |
| Inline crypto | `qcom ice` supports hardware-wrapped keys (HWKM, `use_wrapped_keys`) | First step toward the TEE-backed keyring: probe whether kona's TZ offers the wrapped-key calls (see TB371FC-6.12 `docs/research/sd-adopted-storage-and-tee-keys-20261218.md`). |
| NPU model | `drivers/accel` gained `rocket` (Rockchip NPU) and `ethosu`, both small DRM-accel drivers for fixed-function NPUs | These are the templates for the SM8250 NPU driver in [npu.md](npu.md). |
| Panel | `panel-novatek-nt36523` gained the Xiaomi elish BOE and CSOT variants (as well as Lenovo J606F) | Our NT36532/Tianma code becomes one more variant in the upstream driver, instead of a replacement file. |
| Boards | `sm8250-xiaomi-pipa`, `sm8250-xiaomi-elish-*`, `sm8250-samsung-r8q/x1q` | Pipa is the closest sibling (same NT36523 family, pen and keyboard), and its DT is the reference. |
| Fuel gauge | `mm8013` upstream (already in 6.12) | Only our charge-state patch remains. |
| Charger | `qcom_smbx` handles pmi8998/pm660 only | pm8150b still needs our `qcom_pm8150b_charger`. |
| Audio amp | `tfa989x` handles 9890/9895/9897 | TFA9894 (quad, TDM, DSP) still needs our downstream-based codec. |
| Touch | only `novatek-nvt-ts` (I2C) | Our SPI NT36523 touch and pen driver stays ours. |
| Type-C redriver | no PS5169 (`ps883x` is a different part) | Ours stays. |
| Cameras | no S5K4H7, HI1339 or GT9772 | Ours stay; camss sm8250 is upstream. |
| NPU clocks/driver | still no `npucc-sm8250` and no NPU driver | New work, done directly on 7.3. |

## Treatment of each 6.12 change

From the prepared 6.12.114 tree: 42 patches, 9 copied files and 21 locally modified files.

| Group | 6.12 items | On 7.3 |
|---|---|---|
| Panel | nt36523 TB371FC variant, Tianma 144 Hz `0xb3` selector, stock refresh timings, off sequence, DSC PPS, reset sequence, helper selects | Rebase as a variant of the upstream driver. Drop the logging and probe-gate debug patches. |
| DPU/DSI | dual-DSI DSC fixes (initial lines, intf width, per-CTL ownership, bonded intf count), linewidth quirk, DSI PHY lane config, seamless refresh plus pen-rate lock, headless GPU node | Check each against the 7.3 DPU (bonded DSC handling changed). Keep only what still fails, and write each kept fix in upstreamable form. |
| Backlight | dual KTZ8866 with shared HWEN | Move to the upstream `ktz8866` with a second instance and a shared enable GPIO. Keep a separate driver only if that cannot work. |
| Touch/pen | NT36523 SPI driver plus about 14 fixes (pen protocol, tilt, battery, ESD, firmware reload as panel follower, control state) | Carry as one clean driver series. |
| Keyboard cover | i2c-hid optional wake GPIO | Rebase (small). |
| Audio | TFA98xx downstream codec plus 6.12 compatibility, sm8250 primary TDM RX, diagnostic gates | Rebase the codec and TDM. Drop the diagnostic gates. |
| Power | pm8150b charger, mm8013 plug IRQ and steady status | Rebase. |
| USB-C | PS5169 plus LFPS and soft-reset tuning | Rebase. |
| Wireless pen charger | CTN730 WLC state machine | Replaced by a new driver (patches 0042 to 0044): the 6.12 one never enabled charging. See [debugging.md](debugging.md#the-pen-does-not-charge). |
| Cameras | S5K4H7, HI1339 streaming, GT9772 VCM | Rebase against 7.3's V4L2 subdev and CCI helpers. |
| Video | venus clock patch | Drop for iris. Keep it only if iris is worse. |
| Interconnect | bcm init atomic, propagate RPMh commit error | Check whether 7.3 already has them, then rebase or drop. |
| SD card | sdhci-msm 1.8 V pads at probe, redriver power GPIO | Rebase. They are needed for the SD-installed Fedora. |
| Serial | serial core: report a port after its initial power-up | Check upstream, then rebase or drop. |
| Early boot debug | arm64 framebuffer markers, early page-table pool, memblock page tables, MMU-stage traces | **Drop.** They were bring-up instruments. The board boots through ABL with a normal DT now. |
| DT | `sm8250-lenovo-tb371fc.dts` plus round fixups | Rewrite as one clean board DT that includes `sm8250.dtsi`, with pipa as the style reference. |

## New on 7.3 (not in 6.12 at all)

1. NPU: `npucc-sm8250`, PAS 23 remoteproc and the `drivers/accel` driver ([npu.md](npu.md)).
2. Hardware-wrapped keys for fscrypt and dm through ICE, if kona's TZ supports them.
3. Sensors: the ambient light, proximity and hall sensors that are reachable without the ADSP sensor stack (see the peripherals bring-up notes). The ADSP-hosted SSC sensors need a separate study.
4. CPU and GPU: compare cpufreq, LMh, thermal and Adreno 650 devfreq between 6.12 and 7.3 on the device. These parts are upstream code, so the work there is verification, not porting.

## The new repository

The new repository `tb371fc-mainline` holds:

- the patch series against the chosen LTS;
- the board DT;
- the configs;
- the boot tooling (`tb-bootmenu`, devboot init, pack);
- the userland overlays;
- the hardware documentation.

`TB371FC-6.12` stays as the 6.12 history and reference. Nothing is deleted there.
