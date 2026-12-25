# Charging: vendor limits and ours

The vendor values were read on 2026-12-23 from `dtbo_a` on the tablet, entry 2 (kona QRD, board-id 11), the only entry looked at that has the MM8013 gauge at 0x55. Only the numbers are kept here, not the DTB.

| Item | Vendor DT property | Vendor | Ours |
| --- | --- | --- | --- |
| Battery current, 0-50 °C | `qcom,jeita-fcc-ranges` | **3.0 A** in all three ranges (0-15, 15-45, 45-50 °C) | 3.0 A, 0-45 °C (patch 0025; 2.0 A before) |
| Absolute battery current | `qcom,fcc-max-ua`, `qcom,fastchg-current-ma` | 6.0 A | - |
| Float voltage | `qcom,jeita-fv-ranges` | 4.45 V | 4.40 V |
| Absolute float voltage | `qcom,fv-max-uv` | 4.49 V | - |
| Recharge below | `qcom,auto-recharge-vbat-mv` | 4.38 V | firmware default |
| PD sink capabilities | `qcom,default-sink-caps` | 5 V 3 A, 9 V 3 A, 12 V 2.25 A | 5 V 3 A |
| QC 2.0 input | `qcom,hvdcp2-max-icl-ua` | 2.0 A | not supported |
| Current steps when hot | `qcom,pd-thermal-mitigation` | 6.0 A down to 2.1 A, 16 levels | none |
| | `qcom,thermal-mitigation` | 4.0 A down to 0.5 A, 16 levels | none |
| Trip points for those steps | `chg-skin-therm-usr` | 36, 38, 40, 42, 44, 46, 50 °C | none |
| Charge pump | `qcom,smb1390-charger-psy` | disabled: PM8150B charges alone | - |

What is not known: whether the vendor driver applies the 3 A JEITA limit with a PD charger too. The DT allows 6 A and has PD steps above 3 A, so it may not. The vendor driver source for this tablet was not read. Take 3 A as the limit until a measurement in Android says otherwise.

The battery has 597 cycles and a full capacity of 7.92 Ah of 10.0 Ah, so 3 A is 0.38 C.

What limits the rate now: at 5 V 3 A the input is 15 W and the system takes part of it, so 3 A into the battery (about 12 W) is out of reach at 5 V. It takes 9 V. The order is:

1. battery limit 2 A to 3 A, float voltage kept at 4.40 V (patch 0025, **done**: on `clean4` the charge current register reads 0x3c = 3.0 A. At 38 % the battery still takes 1.98 A, because the 15 W of the 5 V input are now the limit);
2. current steps by temperature, before more input power;
3. 9 V: allow 9 V on USBIN (`USBIN_ADAPTER_ALLOW_OVERRIDE`), set the AICL threshold, then offer the 9 V PDO.

Detailed clean-room register analysis for charger watchdog recovery and 9 V PD enablement is in [charging-usb-stock-plan.md](charging-usb-stock-plan.md).
