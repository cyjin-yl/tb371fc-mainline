# Vibration motor

Works since image `hap2` (2026-12-24, patches 0073 to 0075).

- **Hardware:** a linear resonant actuator (LRA) at the haptics module of the PM8150B, SPMI address 3, register 0xc000. Its supply is a boost converter that GPIO 5 of the PM8150B switches on. Highest voltage 1.697 V and period 5.88 ms (170 Hz) are the values of the stock device tree.
- **Kernel:** `qcom-pm8150b-haptics`, a new driver. Mainline has none for this module; its binding `qcom,spmi-haptics` is for the newer PMIH0108. Registers and settings come from the GPL driver `qti-haptics.c` of the vendor kernel. The module follows the resonance by itself. The boost converter is on only while the motor runs. A short circuit that stays switches the motor off until the next boot.
- **Interface:** the standard one, force feedback of the input layer (`FF_RUMBLE`), device name `PM8150B haptics`.
- **Desktop:** `feedbackd` gives applications a D-Bus interface (`org.sigxcpu.Feedback`). It takes only devices that a udev rule names, so install [`72-tb371fc-haptics.rules`](../settings/haptics/udev/) into `/etc/udev/rules.d/`. GNOME Shell itself does not call feedbackd; applications that use libfeedback do.

## Test

```sh
sudo python3 tools/rumble.py 200        # 200 ms, without feedbackd
busctl --user call org.sigxcpu.Feedback /org/sigxcpu/Feedback \
  org.sigxcpu.Feedback.Haptic Vibrate 'sa(du)' test 3 1.0 400 0.0 200 1.0 400
fbcli -E message-new-instant
```

`/sys/kernel/debug/regulator/vdd_hap_boost/use_count` is 1 while the motor is driven. With the pattern above it followed 400 ms on, 200 ms off, 400 ms on.

**Not done:** the waveform buffer of the module, which the stock system uses for clicks shorter than 20 ms.
