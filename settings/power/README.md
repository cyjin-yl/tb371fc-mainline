# Opt-in low-battery throttling helper (`tb-lowbatt-throttle`)

Complements the clean-room `qcom-spmi-bcl-pmic5` kernel driver (`patches/tb371fc/0095`–`0097`)
by covering stock `qcom,msm-bcl-soc` (low-SoC throttling) and providing a safe
userspace fallback grounded in the external MM8013 fuel gauge
(`/sys/class/power_supply/mm8013`).

- **Opt-in only:** Not enabled automatically; install with `./install.sh` only if desired.
- **Thresholds (discharging only):**
  - Stage 1: SoC <= 15% or VBAT <= 3.55 V (hysteresis clear at >= 18% and >= 3.65 V) — caps `policy4` (1.80 GHz), `policy7` (2.05 GHz), and Adreno 650 GPU (490 MHz).
  - Stage 2: SoC <= 5% or VBAT <= 3.40 V (hysteresis clear at >= 8% and >= 3.50 V) — caps `policy4` (1.38 GHz), `policy7` (1.48 GHz), and GPU (305 MHz).
- **Reversible:** Restores full hardware ceilings immediately when charging/AC is connected or when the service stops.
- **Dry-run test:** `settings/power/tb-lowbatt-throttle --dry-run --once`
