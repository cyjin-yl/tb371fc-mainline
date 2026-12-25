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

### Implemented watchdog & recovery path (patches `0088`–`0090`, opt-in default-off)
- **[patch 0088](../patches/tb371fc/0088-dt-bindings-power-supply-qcom-pm8150b-charger-docume.patch):** Documents optional `usbin-plugin`, `usbin-src-change`, and `wdog-bark` interrupts in `qcom,pm8150b-charger.yaml`.
- **[patch 0089](../patches/tb371fc/0089-power-supply-pm8150b-charger-add-charger-watchdog-an.patch):** Implements charger watchdog arming and post-bite recovery in `qcom_pm8150b_charger.c`, gated behind `watchdog_enable=1` (default `false` until hardware verification completes):
  1. Forces `CHGR_CFG2` (`0x1051`) bit 7 `CHG_EN_SRC_BIT = 0` on probe, resume, arm, and recovery.
  2. Strictly masks `MISC_WD_CFG` (`0x1651`) bit 7 `WATCHDOG_TRIGGER_AFP_EN_BIT = 0`, clears it at probe if left set, and verifies bit 7 is `0` by readback after arming (disarming immediately on mismatch).
  3. Wires `wdog-bark` IRQ (`pm8150b_wdog_bark_irq`) and pets `MISC_BARK_BITE_WDOG_PET` (`0x1643 = 0x01`) in both the IRQ handler and the 10 s `pm8150b_monitor()` loop. Configurable via `watchdog_bark_s` (16/32/64/128, default 64) and `watchdog_bite_s` (1/2/4/8, default 8), plus a runtime `watchdog_hold_pet` knob (`0644`, default `false`) for controlled fault-injection testing.
  4. Disarms `MISC_WD_CFG` and restores `MISC_SNARL_BARK_BITE_WD_CFG` in `pm8150b_stop()` across suspend, remove, and shutdown, re-arming on resume when `watchdog_enable=1`.
  5. Detects post-bite hardware disable (`online && (CHGR_STATUS_1 == 0x07 || !(CHARGING_ENABLE_CMD & BIT(0)))`) in `pm8150b_update()` and recovers via `CHG_EN_SRC_BIT = 0`, `PET = 0x01`, a `0 -> 1` toggle of `CHARGING_ENABLE_CMD`, and readback verification.
- **[patch 0090](../patches/tb371fc/0090-arm64-dts-qcom-sm8250-lenovo-tb371fc-wire-charger-wd.patch):** Wires `<0x2 0x16 0x1 IRQ_TYPE_EDGE_RISING>` (`"wdog-bark"`) on `&charger` (`charger@1000`).

### QEMU end-to-end verification (`qemu-tb371fc` `8fc90e42`, `7.3.10-tb371fc+`)
Tested live under `qemu-system-aarch64` (`8fc90e42`, `spmi-profile=reference`, `qcom-pm8150-usb.test-pins=on`, `mm8013-reference` at 25.1 °C / 3.55 V):
1. **Default-off (`watchdog_enable=0`):** `cfg2 (0x1051) = 0x00`, `wd-cfg (0x1651) = 0x00`, `wd-timeout (0x1653) = 0x00`, `wdog-bark` IRQ registered cleanly.
2. **Armed + normal petting (`watchdog_enable=1 watchdog_bark_s=16 watchdog_bite_s=1`):** logged `charger watchdog armed (bark 16 s, bite 1 s, wd-cfg 0x42, timeout 0x80)` (`AFP` bit 7 = `0`); held for 21 s with 0 bark IRQs and 0 bites (10 s monitor pet kept the timer reset).
3. **Fault-injected bark -> bite -> recovery (`watchdog_hold_pet=1` for 19 s, then `0`):**
   - Virtual-time bark fired `wdog-bark` IRQ (`charger watchdog bark ignored (watchdog_hold_pet=1)`), followed by bite clearing `0x1042 = 0x00` and setting `0x1006 = 0x07` (`DISABLE_CHARGE`).
   - Re-enabling petting triggered recovery on the next monitor tick: `charger disabled in hardware (status1=0x07 enable=0x00), running watchdog recovery` -> `charger watchdog recovery succeeded (enable=0x01 status1=0x00)`.
4. **Unbind/stop disarm (`rmmod` + re-probe with `watchdog_enable=0`):** confirmed `pm8150b_stop()` restored `enable (0x1042) = 0x00`, `wd-cfg (0x1651) = 0x00`, `wd-timeout (0x1653) = 0x00`.
5. **Next hardware step:** Run one controlled tablet test with `qcom_pm8150b_charger.watchdog_enable=1 watchdog_bark_s=16 watchdog_bite_s=1`, toggle `watchdog_hold_pet=1` briefly to confirm `CHGR_STATUS_1 == 7` -> automatic recovery without replugging, then decide whether to flip `watchdog_enable` default to `true`.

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

### QEMU runtime verification results (`qemu-tb371fc` `8fc90e42`, `7.3.10-tb371fc+`)
Booted `7.3.10-tb371fc+` with `usb-reference=on,spmi-profile=reference,ps5169-reference=on,dp-host-reference=on` (QEMU-only DTB copy enabling `uart12` for serial console; production `sm8250-lenovo-tb371fc.dtb` untouched):

1. **Type-C retimer bug discovered & fixed ([patch 0091](../patches/tb371fc/0091-usb-typec-propagate-mode-changes-to-port-retimer.patch)):**
   - During the initial QEMU host-attach run, `ps5169` (`9-0028`) remained stuck at `0x40 = 0x80` (`BASE` only; USB 3 disabled, reverse bit `0`, LFPS `0x8d`/`0x90` = `0x00`) on both CC1 and CC2 attach.
   - Root cause: `drivers/usb/typec/class.c` `typec_set_mode()` only called `typec_mux_set(port->mux, &state)` (`fsa4480` on TB371FC) and never called `typec_retimer_set(port->retimer, &retimer_state)`. Because `ps5169` is wired as `retimer-switch` (and cascades its downstream `mode-switch` to `usb_1_qmpphy`), `TYPEC_STATE_USB` never reached `ps5169_retimer_set()` or `usb_1_qmpphy`. This directly explains why physical USB 3 on TB371FC fell back to USB 2.0 High-Speed.
   - Patch `0091` calls `typec_retimer_set(port->retimer, &retimer_state)` in `typec_set_mode()` before `typec_mux_set()` (ignoring `-EOPNOTSUPP`, and `-EINVAL` for accessory modes `>= TYPEC_STATE_MODAL`, so `TYPEC_MODE_AUDIO` still reaches `fsa4480`).
   - Re-verified live in QEMU:
     - Disconnected: `0x40 = 0x80`, `0x8d = 0x00`, `0x90 = 0x00` (`register-writes: 8`).
     - CC1 Sink peer attach (`typec` = `[host]`/`[source]`/`normal`, `usb_vbus` = `enabled`, `dwc3_role` = `host`, `xhci-hcd` registered USB bus 1 USB 2.0 + bus 2 `Host supports USB 3.0 SuperSpeed`): **`0x40 = 0xc0`** (`BASE | USB3_ENABLE`), **`0x8d = 0x01`**, **`0x90 = 0x01`** (`register-writes: 12`).
     - CC2 flip (`orientation = reverse`, xHCI torn down and re-registered cleanly): **`0x40 = 0xd0`** (`BASE | USB3_ENABLE | REVERSE`), **`0x8d = 0x01`**, **`0x90 = 0x01`** (`register-writes: 20`).
     - Detach (`usb_vbus` = `disabled`, `dwc3_role` = `device`, both xHCI buses deregistered): **`0x40 = 0x80`**, **`0x8d = 0x00`**, **`0x90 = 0x00`** (`register-writes: 24`).
2. **QMP combo PHY (`88e8000.phy`) & TX tuning evaluation:**
   - `qcom-qmp-combo-phy` probed cleanly; QTest readback of all 6 primary TX tuning words (`0x1214/0x1308/0x120c`, `0x1614/0x1708/0x160c`) stayed `0x00000000`. Mainline `phy-qcom-qmp-combo.c` has no SM8250 USB 3 TX override DT properties and writes none in USB 3 mode, and stock Lenovo GPL carries no board-specific USB 3 TX overrides. Re-test physical USB 3 with patch `0091` before considering any QMP USB 3 TX tuning patch.
3. **DisplayPort host & Patch `0086` (`displayport-rx-dai-link`):**
   - `qemu-tb371fc` `tb371fc/tests/test_dp_host_reference.py` passed 21/21 checks against `8fc90e42` (verifying `qcom-sm8250-dp-host` reset, IRQ-mask, HPD/AUX control, and runtime-PM power gating).
   - Full Linux `msm.ko` probe under `8fc90e42` stops at an explicit QEMU model boundary: `qcom-sm8250-mdss-ubwc.c` maps only `0x010`/`0x144`/`0x150`/`0x154` and intentionally omits `0x0ae00000` (`REG_MDSS_HW_VERSION`), so `mdss_runtime_resume() -> msm_mdss_enable()` triggers a synchronous external abort before `of_platform_populate()` can bind `mdss_dp` (`0x0ae90000`). Full `msm`/`mdss_dp` + `ps5169` DP AltMode (`0xa0`/`0xa1`) runtime testing therefore remains a hardware check (or requires adding `REG_MDSS_HW_VERSION` to `qemu-tb371fc`).
   - Patch `0086` verified in guest + DTB: `/proc/device-tree/sound/displayport-rx-dai-link/link-name = "DisplayPort Playback"`, `snd-soc-sm8250` loads with zero DT parsing errors and defers cleanly only on `MultiMedia1: error getting cpu dai name` (no ADSP/Q6ASM in QEMU); `mm1-dai-link` and `mm2-dai-link` remain links 0 and 1 ahead of `displayport-rx-dai-link`.
4. **Regression checks for Patches `0085` & `0087`:**
   - `0085` (`&sdhc_2` 16 mA + sleep pinctrl): `pinctrl-names = "default", "sleep"` present and `sdhci_msm 8804000.mmc: Got CD GPIO` with zero pinctrl/DT warnings (`-110` afterwards is only the unmodeled `gpll9` in QEMU).
   - `0087` (`mem-thermal` hot DDR GPU throttle): `thermal_zone19` (`mem-thermal`) exposes `trip0` `hot` `90000` (hyst `2000`) and `trip1` `passive` `100000` (hyst `5000`) with zero thermal/DT warnings.
5. **Non-fatal `qemu-tb371fc` `8fc90e42` model gaps observed:**
   - `qcom-pm8150-usb.c` omits read-only `TYPEC_SM_STATUS_REG` (`0x150a`), causing a non-fatal SPMI `transaction failed (0x3)` WARN + `vbus vsafe5v/0v fail` in `qcom_pmic_typec_port_set_vbus()` (returns `0`; VBUS and xHCI toggle normally).
   - `arm-smmu` logs a non-fatal `Unhandled context fault: fsr=0x402, iova=0xf00000000, SID=0x0` during xHCI bring-up.
   - `qcom-sm8250-mdss-ubwc.c` omits `0x0ae00000` (`REG_MDSS_HW_VERSION`), preventing full Linux `msm.ko` probe from reaching `mdss_dp`.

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
- **Low-battery (BCL) throttling — implemented opt-in (patches `0095`–`0097` + `settings/power/`):**
  - Stock uses `pm8150b_bcl: bcl@1d00` (`compatible = "qcom,bcl-v5"`, 3 hardware threshold interrupts `bcl-lvl0/1/2` for IBAT/VBAT) plus `qcom,msm-bcl-soc`.
  - Register map verified directly from public CLO/LineageOS/Lenovo GPL `drivers/thermal/qcom/bcl_pmic5.c`: `BCL_IRQ_STATUS` (`0x08`, bits 0..2), `BCL_MONITOR_EN` (`0x46`, bit 7), pre-programmed VBAT thresholds `0x48`/`0x49`/`0x4a`, `BCL_IADC_BF_DGL_CTL` (`0x59`, `0x0e` = 16 ms), `BCL_VBAT_READ` (`0x76`), `BCL_IBAT_READ` (`0x86`), and SPMI IRQs `<0x2 0x1d 0..2>`.
  - **[patch 0095](../patches/tb371fc/0095-dt-bindings-thermal-add-Qualcomm-SPMI-PMIC5-BCL.patch) & [patch 0096](../patches/tb371fc/0096-thermal-qcom-add-SPMI-PMIC5-BCL-driver.patch):** Clean-room mainline thermal sensor driver `qcom-spmi-bcl-pmic5` (`CONFIG_QCOM_SPMI_BCL_PMIC5=m`). Defaults to **read-only (`monitor_enable=0`)** so boards with an external fuel gauge (MM8013) cannot suffer false throttling before hardware verification; exposes read-only sysfs diagnostics (`vbat_mv`, `ibat_ma`, `vbat_thresholds_mv`, `irq_status`, `monitor_enabled`) and restores original `BCL_MONITOR_EN`/`BCL_IADC_BF_DGL_CTL` on unbind/shutdown when `monitor_enable=1`.
  - **[patch 0097](../patches/tb371fc/0097-arm64-dts-qcom-sm8250-lenovo-tb371fc-add-PM8150B-BCL.patch):** Wires `pm8150b_bcl: bcl@1d00` under `pmic@2` and maps `pm8150b-bcl-lvl0/1/2` passive thermal zones (`polling-delay-passive = <1000>`) to `&cpu4`, `&cpu7`, and `&gpu` (mirroring stock `kona-thermal-overlay.dtsi`).
  - **Opt-in userspace low-SoC / low-VBAT companion ([`settings/power/`](../settings/power/README.md)):** Covers stock `qcom,msm-bcl-soc` (low-SoC throttling) and provides an immediate MM8013 `power_supply` fallback (`tb-lowbatt-throttle --dry-run --once`).
  - **Owner hardware verification steps:**
    ```sh
    # 1. Read-only check (default monitor_enable=0; zero throttling):
    DEV=/sys/bus/platform/devices/c440000.spmi:pmic@2:bcl@1d00
    grep . "$DEV"/{vbat_mv,ibat_ma,vbat_thresholds_mv,irq_status,monitor_enabled}
    # 2. If vbat_mv and vbat_thresholds_mv are sane (and irq_status is 0x00 at normal VBAT),
    #    test arming live:
    sudo modprobe -r qcom_spmi_bcl_pmic5 && sudo modprobe qcom_spmi_bcl_pmic5 monitor_enable=1
    cat "$DEV"/monitor_enabled "$DEV"/irq_status
    # 3. Optional MM8013 low-SoC dry-run check:
    settings/power/tb-lowbatt-throttle --dry-run --once
    ```

### 4.3 Touch orientation sync (edge rejection)
- **Clean-room GPL protocol** (`LineageOS/android_kernel_xiaomi_sm8250`, `drivers/input/touchscreen/nt36523/nt36xxx.c:2183-2315`):
  - Writes a 2-byte command to `EVENT_MAP_HOST_CMD` (`0x50` on `EVENT_BUF_ADDR` page):
    - `0xBA, 0x00` — 0° portrait
    - `0xBC, 0x00` — 90° CCW
    - `0xBD, 0x00` — 180°
    - `0xBB, 0x00` — 270° CCW
    - `0x72, <0..3>` — edge filter level
- **Implemented opt-in ([patch 0092](../patches/tb371fc/0092-Input-nt36523-add-sysfs-orientation-and-edge-filter-.patch)):**
  - Confirmed the exact `0xBA` (0°), `0xBB` (270°), `0xBC` (90°), `0xBD` (180°) commands and the `EVENT_MAP_HOST_CMD` (`0x50`) zero-clear ACK poll against public Lenovo TB371FC GPL `drivers/input/touchscreen/nt36532/nt36xxx_ext_proc.c` (`nvt_edge_reject_set` / `nvt_cmd_store` / `nvt_host_cmd_ack_locked`) as well as LineageOS SM8250 `nt36523/nt36xxx.c` (`0x72 <0..3>`).
  - Adds read/write `orientation` (`0|90|180|270|unset`) and `edge_filter` (`0..3|unset`) sysfs attributes on `spi14.0` alongside `pen_mode`. Both default to `unset` at probe (zero behaviour change until written), verify firmware ACK (`0x50 == 0x00`) with bounded retries, and re-apply configured values across resume and ESD/WDT fault recovery.
  - **Owner hardware ACK verification steps:**
    ```sh
    TS=/sys/bus/spi/devices/spi14.0
    cat "$TS/orientation" "$TS/edge_filter"      # expect: unset / unset
    echo 90  | sudo tee "$TS/orientation"        # returns 0 if 0xBC ACKed (0x50 -> 0x00), else -ETIMEDOUT
    echo 270 | sudo tee "$TS/orientation"        # test 0xBB and compare rejected edge with finger
    echo 1   | sudo tee "$TS/edge_filter"        # test 0x72 0x01 ACK
    echo unset | sudo tee "$TS/orientation" "$TS/edge_filter"  # clear override if desired
    ```

### 4.4 Keyboard cover: screen-off notification and battery level
- **Screen-off notification — implemented opt-in ([patch 0093](../patches/tb371fc/0093-HID-i2c-hid-add-opt-in-screen-off-notification-for-T.patch) + [patch 0094](../patches/tb371fc/0094-arm64-dts-qcom-sm8250-lenovo-tb371fc-link-keyboard-c.patch)):**
  - Verified the exact I2C wire framing in public Lenovo TB371FC GPL `drivers/hid/i2c-hid/i2c-hid-core.c:1633-1731` (`OSPURCET-780` & `OSPURCET-1235`): `wCommandRegister` + `SET_REPORT` (`0x03`) with `reportTypeID = 0x22` (Output report ID 2) + 6-byte payload `{0x07, 0x00, 0x04, 0x00, 0x00/0x01, 0x05}`, paired with deasserting/asserting `wake-gpios` (GPIO 108) and `I2C_HID_PWR_SLEEP`/`I2C_HID_PWR_ON`.
  - Patch `0093` hooks the TB371FC cover into `drm_panel_follower` while keeping it off the generic touchscreen panel-follower path (so boot probe and wakeup capability are preserved). Gated behind runtime module parameter `i2c_hid.screen_off_notify` (default `false`/`0`) so wake-on-keypress cannot regress before hardware testing; if disabled while the screen is off, the next `panel_prepared` still wakes the cover cleanly.
  - Patch `0094` adds `panel = <&display_panel>;` to `keyboard-cover@60` in `sm8250-lenovo-tb371fc.dts`.
  - **Owner hardware verification steps:**
    ```sh
    # Enable live without rebooting (0 = default inert, 1 = send screen-off/on):
    echo 1 | sudo tee /sys/module/i2c_hid/parameters/screen_off_notify
    # Blank the display (idle timeout or lock screen), wait 5 s, then test:
    #   1) waking with a keyboard press (if screen-off only, not deep suspend),
    #   2) waking with the power key / cover open and confirming typing + touchpad recover immediately.
    # Revert immediately if wake-on-keypress regresses:
    echo 0 | sudo tee /sys/module/i2c_hid/parameters/screen_off_notify
    ```
- **Cover battery level — read-only hardware check completed (2026-12-26):**
  - Read-only sysfs inspection on the live TB371FC (`7.3.10-tb371fc`, cover attached at `i2c-13/13-0060`, `0018:17EF:6175.0001`, bound to `hid-multitouch`):
    - The 604-byte HID `report_descriptor` declares three Application collections: (1) Digitizers TouchPad (`0x0d/0x05`, Input ID 3 + 1-byte Feature ID 2 for Contact Count Max/Pad Type), (2) Keyboard (`0x01/0x06`, Input ID 4 + LED Output ID 4), and (3) Consumer Control (`0x0c/0x01`, Input ID 5 + Vendor-Defined `0xff00` usage `0xc5` 4-byte Feature ID 6). It contains **no** Battery System (`0x84`/`0x85`) or Generic Device Battery Strength (`0x06`/`0x20`) usage.
    - `/sys/class/power_supply/` exposes only `ctn730-stylus`, `mm8013`, `nt36523-stylus-battery`, `pm8150b-charger`, and `tcpm-source-psy-...` — no keyboard cover battery supply.
  - Cross-checking public Lenovo TB371FC GPL `drivers/hid/i2c-hid/i2c-hid-core.c:585-665` shows that Lenovo's downstream driver *does* parse an undeclared Input Report `0x06` for both `17ef:6127` (Bluetooth-detachable keyboard cover) and `17ef:6175`, emitting `kb_batt_level=%d` from `inbuf[9]` (`data[7]` after the 2-byte I2C-HID length header) whenever `inbuf[3] & 0x01` (`kb_connect`) is set (alongside MCU/KB/TP versions in `inbuf[4..6]` and optional BT MAC in `inbuf[10..15]`).
  - However, patch `0060` previously observed detach/attach packets on the TB371FC pogo cover as 2 bytes (`06 00` / `06 03`). No `power_supply` driver was added blindly to avoid exposing a bogus `0%` battery for a bus-powered pogo cover. To confirm whether this cover sends a longer report `0x06` carrying a real percentage in `data[7]`, enable dynamic debug briefly during one physical detach/re-attach:
    ```sh
    echo "func i2c_hid_get_input +p" | sudo tee /sys/kernel/debug/dynamic_debug/control
    # Detach and re-attach the keyboard cover, then inspect only the report 06 length and byte 9 (avoid sharing bytes 10..15 if BT MAC present):
    sudo dmesg | grep "input:" | tail -n 10
    echo "func i2c_hid_get_input -p" | sudo tee /sys/kernel/debug/dynamic_debug/control
    ```

### 4.5 Remaining hardware-only items in #17
These cannot be decided from source alone and stay open for hardware measurement:
- **Antenna switch supplies `L16A` and `L5C`:** compare Wi-Fi/BT RSSI with and without enabling both rails.
- **Speaker TDM sync mode (`0` vs `1` in `&q6afedai/dai@18`):** compare by ear on the tablet.
- **Panel ESD recovery and double-tap wake:** requires testing against NT36532 panel/touch power sequencing on hardware.
