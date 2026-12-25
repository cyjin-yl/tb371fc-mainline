# Clean-room analysis and patch plan for issues #16 and #17

Prepared on 2026-12-25 on Crater CPU devbox `sg-jincy26-261225-44a87` for [issue #16](https://github.com/cyjin-yl/tb371fc-mainline/issues/16) and [issue #17](https://github.com/cyjin-yl/tb371fc-mainline/issues/17).

All register layouts, bit fields and control paths below come strictly from public GPL kernel sources (LineageOS `android_kernel_xiaomi_sm8250` `a04dba0`, mainline Linux `v7.3.10` / `next-20261221`, public Lenovo `OSPURCET-780`/`OSPURCET-1235` GPL `i2c-hid` code) and our own clean-room repositories (`tb371fc-mainline`, `TB371FC-6.12`, `qemu-tb371fc` `8fc90e42`). No proprietary binary was disassembled or inspected.

## 1. Issue #16 — Charger watchdog recovery (PM8150B / SMB5)

### Hardware registers and stock setup
From `drivers/power/supply/qcom/smb5-reg.h`, `smb5-lib.c`, `qpnp-smb5.c` (LineageOS SM8250 GPL `a04dba0`) and mainline `drivers/power/supply/qcom_smbx.c`:

| Register (offset from `0x1000` CHGR base) | Bits / meaning | Stock setting |
|---|---|---|
| `CHGR_CHARGING_ENABLE_CMD` (`0x042`) | bit 0: `CHARGING_ENABLE_CMD_BIT` | `1` when charging enabled |
| `CHGR_CFG2` (`0x051`) | bit 7: `CHG_EN_SRC_BIT` (`0` = SW command, `1` = HW pin) | `0` (SW command control) |
| `MISC_BARK_BITE_WDOG_PET` (`0x643`) | bit 0: write `1` to pet/reset timer | Written in `wdog-bark` IRQ |
| `MISC_WD_CFG` (`0x651`) | bit 7: `WATCHDOG_TRIGGER_AFP_EN_BIT` (**must be 0**; `1` forces AFP power-off on bite); bit 6: `BARK_WDOG_INT_EN_BIT`; bit 1: `WDOG_TIMER_EN_ON_PLUGIN_BIT` | `0x42` (`BARK_INT | EN_ON_PLUGIN`, AFP explicitly `0`) |
| `MISC_SNARL_BARK_BITE_WD_CFG` (`0x653`) | bit 7: `BITE_WDOG_DISABLE_CHARGING_CFG_BIT`; bits 6:4 snarl; bits 3:2 bark (`16 << val` s: 16/32/64/128 s); bits 1:0 bite (`1 << val` s: 1/2/4/8 s) | `0x80` (disable charging on bite) + 64 s bark (`128 s` when full) + 8 s bite (`0x3`) |
| `wdog-bark` IRQ | SPMI `<0x2 0x16 0x1 IRQ_TYPE_EDGE_RISING>` | Calls `BARK_BITE_WDOG_PET = 1` |

### Post-bite state and recovery path
When the watchdog is armed with `WATCHDOG_TRIGGER_AFP_EN_BIT = 0` and `BITE_WDOG_DISABLE_CHARGING_CFG_BIT = 1` and is not petted within `bark + bite` seconds (e.g. 72 s):

1. Hardware clears `CHARGING_ENABLE_CMD_BIT` (`0x1042` bit 0) and halts the charge loop (`CHGR_STATUS_1 & 0x7 == 7`, `DISABLE_CHARGE`).
2. **Recovery conditions** (explicitly documented in mainline `drivers/power/supply/qcom_smbx.c:836-842` and confirmed against `smb5-lib.c` and QEMU's `hw/misc/qcom-pm8150-usb.c`):
   - `CHGR_CFG2` (`0x1051`) bit 7 `CHG_EN_SRC_BIT` **must** be `0` (software command control). If `CHG_EN_SRC_BIT` is left in hardware-pin mode, re-writing `CHARGING_ENABLE_CMD` does not recover a charger disabled by watchdog bite. Our `qcom_pm8150b_charger.c` does not currently read or clear `CHGR_CFG2` bit 7.
   - Write `BARK_BITE_WDOG_PET` (`0x1643`) = `0x01` to reset the snarl/bark/bite stage counter.
   - Re-assert `CHARGING_ENABLE_CMD_BIT` (`0x1042` = `0x01`, toggling `0 -> 1` if hardware latches the edge) and verify `CHGR_STATUS_1` leaves `DISABLE_CHARGE`.

### Safe enablement preconditions (not armed in this PR)
1. **Never set `WATCHDOG_TRIGGER_AFP_EN_BIT` (bit 7 of `0x1651`)**: mask-write only bits 7, 6, 1 and assert bit 7 is `0`.
2. **Disarm on suspend/remove/shutdown (`pm8150b_stop`)**: our driver already disables charging during suspend (`pm8150b_suspend()` -> `pm8150b_stop()`). Leaving `MISC_WD_CFG` armed across suspend or reboot would either wake the tablet every 64 s via `wdog-bark` or leave an armed watchdog for Android/bootmenu. Restore `MISC_WD_CFG` to its boot value (`0x00`) in `pm8150b_stop()` and re-arm on `probe`/`resume`.
3. **Wire `wdog-bark` IRQ (`<0x2 0x16 0x1 IRQ_TYPE_EDGE_RISING>`)** in DT and `qcom_pm8150b_charger.c`, and also pet in `pm8150b_monitor()` (10 s poll < 64 s bark).
4. **Pre-test in `qemu-tb371fc` first**: `hw/misc/qcom-pm8150-usb.c` already models `P_MISC[0x43/0x51/0x53]` and `P_CHGR[0x42]` virtual-time snarl/bark/bite expiry. Then run one controlled hardware test with 16 s bark + 1 s bite (skip petting once, verify `CHGR_STATUS_1 == 7`, then verify `PET` + `CHARGING_ENABLE_CMD` restores charging without replugging the cable).

## 2. Issue #16 — 9 V USB PD enablement plan

Per [charging.md](charging.md), step 2 (verifying the 42 °C thermal current reduction and full-battery creep cut-off from patches `0070` and `0072` on hardware) must complete before enabling higher input power. This section specifies the exact driver and DTS changes ready for that step (not enabled in DTS yet).

### Required PM8150B register handling (`qcom_pm8150b_charger.c`)
From `smb5-lib.c:1152-1270` and `qpnp-smb5.c:4324-4330` (LineageOS SM8250 GPL `a04dba0`):

1. **Allow 9 V at USBIN before advertising a 9 V PDO (critical OVP guard):**
   - `USBIN_ADAPTER_ALLOW_CFG` (`0x1360`, mask `0x0f`): program `USBIN_ADAPTER_ALLOW_5V_OR_9V_TO_12V` (`0x07`) during `pm8150b_probe()` (save/restore boot value on `pm8150b_stop()`).
   - **Why at probe before PD negotiation:** In mainline `drivers/usb/typec/tcpm/tcpm.c:8648-8680`, `pm8150b_typec` updates `POWER_SUPPLY_PROP_VOLTAGE_NOW` (`port->supply_voltage * 1000`) and calls `power_supply_changed()` during the PD sink transition. If `USBIN_ADAPTER_ALLOW_CFG` is still 5 V-only when the source steps VBUS from 5 V to 9 V, the ~6.2 V USBIN OVP comparator trips before `pm8150b_monitor()` runs.
2. **Follow contracted voltage (`POWER_SUPPLY_PROP_VOLTAGE_NOW`) via `USBIN_ADAPTER_ALLOW_OVERRIDE` (`0x1344`):**
   - `5000000` uV -> `FORCE_5V` (`BIT(0)` = `0x01`)
   - `9000000` uV -> `FORCE_9V` (`BIT(1)` = `0x02`)
   - No PD contract / unplugged -> `FORCE_NULL` (`0x00`)
   - (Only if PPS/continuous range is ever added: write `CONTINUOUS` = `BIT(3)` and set `USBIN_CONT_AICL_THRESHOLD` `0x1384` using the two-range encoding: `<5600 mV` base 4000 mV step 100 mV; `>=5600 mV` offset 16, base 5600 mV step 200 mV, e.g. 8000 mV = `0x1c`.)
3. **Update buck switching frequency (`DCDC_FSW_SEL`, `0x1150`):**
   - Follow `smblib_set_usb_pd_fsw()` to switch between the 5 V and 9 V buck frequency settings so PM8150B efficiency and die heating remain within spec at 9 V.
4. **Keep battery current & thermal bounds conservative:**
   - Keep `constant-charge-current-max-microamp = <3000000>` (3 A) and `constant-charge-voltage-max-microvolt = <4400000>` (4.40 V) until an Android measurement confirms whether stock permits >3 A under PD.
   - Expand `chg-skin-thermal` in `sm8250-lenovo-tb371fc.dts` from a single 42 °C trip to staged passive trips matching `charging.md` (e.g. 38 / 40 / 42 / 44 / 46 °C) before raising input power from 15 W to 27 W.
5. **DTS `sink-pdos` addition (only after steps 1–4 are in place and thermal cutback is verified):**
   ```dts
   sink-pdos = <PDO_FIXED(5000, 3000,
                          PDO_FIXED_DUAL_ROLE |
                          PDO_FIXED_USB_COMM |
                          PDO_FIXED_DATA_SWAP)
                PDO_FIXED(9000, 3000,
                          PDO_FIXED_DUAL_ROLE |
                          PDO_FIXED_USB_COMM |
                          PDO_FIXED_DATA_SWAP)>;
   ```

## 3. Issue #16 — USB 3 host/PHY and DisplayPort + audio link against `qemu-tb371fc`

Checked against `cyjin-yl/qemu-tb371fc` `HEAD` (`8fc90e42`).

| Subsystem | What `qemu-tb371fc` models | Verifiable in QEMU | Requires physical hardware |
|---|---|---|---|
| **USB 3 host / DWC3** (`usb-reference=on`, `spmi-profile=reference`) | DWC3 core + xHCI port state (`GDBGLTSSM`, `GPRTBIMAP*`, `GDBGFIFOSPACE`), PM8150B Type-C/VBUS/PD digital pins (`qcom-pm8150-usb.c`) | Host-mode role switch (`dr_mode = "otg"`), xHCI controller init, `pm8150b_vbus` toggle, synthetic PD packet exchange | Real OTG adapter/device enumeration, power draw, hotplug stability |
| **QMP combo PHY** (`usb-reference=on`) | PLL calibration recipe + 6 primary TX tuning words (`0x1214/0x1308/0x120c`, `0x1614/0x1708/0x160c`, 6-bit mask `0x3f`) + 3 secondary UNI TX words | PHY init ordering, clock/reset dependencies, register write/width acceptance for any board TX drive/pre-emphasis DT overrides | Analog eye diagram / signal integrity; why physical port fell back to High-Speed (needs known USB 3 cable first) |
| **PS5169 redriver** (`ps5169-reference=on`) | I2C device at `0x28` on SE9 (`0xa84000`): route `0x40`, EQ `0x50..0x78`, gain `0x5c`, LFPS `0x8d/0x90`, AUX/HPD `0x9f..0xa1`, ID `0xac..0xaf` | Orientation switch, USB3/DP route transitions, AUX polarity & HPD register writes over GENI I2C | Physical signal equalization & cable orientation link training |
| **DisplayPort host & PLL** (`dp-host-reference=on`) | AHB/AUX control windows (`0x0ae90000`, `0x0ae90200`: `SW_RESET`, `INTR_STATUS1/2`, `HPD_*`, `AUX_CTRL`) and 7nm DP PLL; **no** HPD source, AUX peer, DPCD/EDID, link training or pixel output | `mdss_dp` probe/reset/IRQ-mask/runtime-PM sequencing, MSM component binding with `ps5169` + `usb_1_qmpphy` | External DP monitor EDID/AUX/link training and `0001-04` DP TX drive levels |
| **DisplayPort audio** | Not modeled (no ADSP Q6AFE DP audio endpoint) | DTB compilation, `snd-sm8250` parsing of `displayport-rx-dai-link`, confirming `MultiMedia1`/`MultiMedia2` PCM indices stay unchanged | Actual DP audio playback over `DISPLAY_PORT_RX` |

**Implemented in this PR ([patch 0086](../patches/tb371fc/0086-arm64-dts-qcom-sm8250-lenovo-tb371fc-add-DisplayPort.patch)):** Adds `displayport-rx-dai-link` (`&q6afedai DISPLAY_PORT_RX` <-> `&q6routing` <-> `&mdss_dp`) at the end of `&sound` in `sm8250-lenovo-tb371fc.dts`. `sm8250.dtsi` already sets `#sound-dai-cells = <0>` on `mdss_dp`, and `sound/soc/qcom/sm8250.c` already calls `qcom_snd_dp_jack_setup()` for `DISPLAY_PORT_RX`. Adding a `DisplayPort` UCM section in `settings/audio/ucm2/Lenovo/tb371fc/HiFi.conf` can follow once an external display is tested.

## 4. Issue #17 — Remaining stock differences and `sel2` `mmc_erase -84`

### 4.1 SD card pins (16 mA + pull-ups) and 18× `mmc_erase: group start/end error -84`
- **Observed in `sel2` 8h+ log:** 18 warnings of `mmc_erase: group start/end error -84`.
- **Clean-room source diagnosis (`drivers/mmc/core/core.c:1648-1759`):**
  - `-84` is `-EILSEQ` (CMD CRC error) on `CMD32` (`SD_ERASE_WR_BLK_START`) or `CMD33` (`SD_ERASE_WR_BLK_END`) issued during periodic discard/fstrim on the microSD root card.
  - Unlike block reads/writes (which retry and trigger retuning), `mmc_do_erase()` calls `mmc_retune_hold(card->host)` and `mmc_wait_for_cmd(card->host, &cmd, 0)` with **`retries = 0`**, so any single transient CMD CRC error on the 150 MHz SDR104 link through the BayHub BH201 redriver immediately logs `mmc_erase: group start/end error -84` and aborts the discard with `-EIO`.
  - Meanwhile `&sdhc_2` in `sm8250-lenovo-tb371fc.dts` currently configures only `sd_cd_default` (GPIO 14) and `sd_redriver_default` (GPIO 75), leaving `sdc2_clk`, `sdc2_cmd`, and `sdc2_data` at bootloader defaults with no `sleep` pinctrl state. Stock `kona-pinctrl.dtsi` configures `sdc2_clk` (16 mA, `bias-disable`), `sdc2_cmd` (16 mA, `bias-pull-up`), and `sdc2_data` (16 mA, `bias-pull-up`), and 2 mA in `sdc2_sleep_state`.
- **Implemented in this PR ([patch 0085](../patches/tb371fc/0085-arm64-dts-qcom-sm8250-lenovo-tb371fc-configure-SD-ca.patch)):** Adds `sdc2_default` (16 mA + pull-ups on cmd/data, no pull on clk) and `pinctrl-1 = <&sdc2_sleep_state>, ...` (`pinctrl-names = "default", "sleep"`) to `&sdhc_2`.
- **Fallback if `-84` still recurs after 16 mA pins on hardware:** Check whether the BH201 SDR104 window at 150 MHz vs 100 MHz is marginal on this card, or test whether the card/redriver combination needs discard disabled (`no-sd-discard` / card quirk).

### 4.2 Hot DDR and low-battery (BCL) throttling
- **Hot DDR — implemented in this PR ([patch 0087](../patches/tb371fc/0087-arm64-dts-qcom-sm8250-lenovo-tb371fc-throttle-GPU-when.patch)):**
  - Stock `kona-thermal.dtsi` (`ddr-step`) monitors `&tsens1 3` with a 100 °C passive trip (5 °C hysteresis) to throttle GPU/CDSP/NPU.
  - Mainline `sm8250.dtsi` defines `mem-thermal` on `&tsens1 3` with only a 90 °C `hot` trip (notification only) and no `cooling-maps`, even though `&gpu` already exposes `#cooling-cells = <2>` (`CONFIG_DEVFREQ_THERMAL=y`).
  - Patch `0087` adds the 100 °C / 5 °C hysteresis passive trip and maps it to `&gpu`.
- **Low-battery (BCL) throttling — deferred (missing mainline driver):**
  - Stock uses `pm8150b_bcl: bcl@1d00` (`compatible = "qcom,bcl-v5"`, 3 hardware threshold interrupts `bcl-lvl0/1/2` for IBAT/VBAT) plus `qcom,msm-bcl-soc`.
  - Mainline Linux 7.3/7.4 (`drivers/thermal/qcom/`) has **no** `qcom,bcl-v5` SPMI BCL driver.
  - Clean-room options: (1) write an upstream-style `qcom-spmi-bcl-pmic5` thermal sensor driver from public CLO/LineageOS GPL `bcl_pmic5.c` and map `bcl-lvl0/1/2` to `&cpu4`/`&cpu7`/`&gpu`; or (2) use a lightweight userspace low-VBAT/low-SoC cap reading the MM8013 fuel gauge (`power_supply` sysfs) until a kernel driver exists.

### 4.3 Touch orientation sync (edge rejection)
- **Clean-room GPL protocol** (`LineageOS/android_kernel_xiaomi_sm8250`, `drivers/input/touchscreen/nt36523/nt36xxx.c:2183-2315`):
  - Writes a 2-byte command to `EVENT_MAP_HOST_CMD` (`0x50` on `EVENT_BUF_ADDR` page):
    - `0xBA, 0x00` — 0° portrait
    - `0xBC, 0x00` — 90° CCW
    - `0xBD, 0x00` — 180°
    - `0xBB, 0x00` — 270° CCW
    - `0x72, <0..3>` — edge filter level
- **Patch path (needs hardware verification before coding):** Our `nt36523` driver (`0001-23` + `0069`) already sends `EVENT_MAP_HOST_CMD` commands for charger status. Verify on hardware that TB371FC's Novatek firmware ACKs `0xBA..0xBD` (`0x50` clears to `0x00`) and confirm which code matches landscape upright vs rotated edges; then add a small sysfs control (re-applied on resume) driven by GNOME/Mutter orientation changes (or set the default landscape orientation on probe/resume).

### 4.4 Keyboard cover: screen-off notification and battery level
- **Screen-off notification:**
  - Public Lenovo GPL (`OSPURCET-780` & `OSPURCET-1235` in `drivers/hid/i2c-hid/i2c-hid-core.c:2048-2165`) sends a 6-byte HID `SET_REPORT` (Output report ID 2):
    - Screen off: `{0x07, 0x00, 0x04, 0x00, 0x00, 0x05}`, then deasserts `wake_gpio` (GPIO 108) and sends `I2C_HID_PWR_SLEEP`.
    - Screen on: asserts `wake_gpio`, sends `I2C_HID_PWR_ON`, then `{0x07, 0x00, 0x04, 0x00, 0x01, 0x05}`.
  - Clean-room mainline path: hook `i2c-hid-of` (or a dedicated `hid-lenovo-tb371fc` driver matching `17ef:6175`) into `drm_panel_follower` (same mechanism patch `0027` uses for `nt36523`), sending the screen-off/on report on panel unprepare/prepare. Verify on hardware that waking the tablet with a keypress or cover open still works cleanly when the screen is off (not suspended).
- **Cover battery level:**
  - The public `OSPURCET` `i2c-hid-core.c` GPL code does **not** expose a battery percentage parser (report `0x06` carries attach/hall flags in byte 1 and a 16-bit ADC reading in bytes 5–6; the HID report descriptor declares no Battery Strength usage). Before writing a `power_supply` reporter, verify on hardware (read-only raw input report inspection) whether the pogo cover reports a battery level at all or is bus-powered directly from the tablet.

### 4.5 Remaining hardware-only items in #17
These cannot be decided from source alone and stay open for hardware measurement:
- **Antenna switch supplies `L16A` and `L5C`:** compare Wi-Fi/BT RSSI with and without enabling both rails.
- **Speaker TDM sync mode (`0` vs `1` in `&q6afedai/dai@18`):** compare by ear on the tablet.
- **Panel ESD recovery and double-tap wake:** requires testing against NT36532 panel/touch power sequencing on hardware.
