# Upstream-Ready Patch Packages (Issues #19 & #15)

Rebased, subsystem-split, build- and `checkpatch.pl --strict`-verified patch
packages prepared from [docs/upstream-audit.md](../docs/upstream-audit.md)
(tracking [issue #19](https://github.com/cyjin-yl/tb371fc-mainline/issues/19)
and [issue #15](https://github.com/cyjin-yl/tb371fc-mainline/issues/15)).

Active TB371FC patches under `patches/tb371fc/`, `patches/hexagonrpc/`,
`patches/libssc/`, and `settings/selinux/` are **untouched**. No external
emails, issues, or PRs have been sent, and **Mesa is intentionally excluded**
(per [docs/mesa-upstream.md](../docs/mesa-upstream.md)).

## Verified upstream baselines

- **Kernel (`linux-next`):** `next-20261221` — `742bc5bf1c12d4ca86de3d45fc3347781332dd54` (v7.4.0; TUNA mirror verified byte-for-byte identical to `git.kernel.org` via `git ls-remote`)
- **`hexagonrpc`:** `https://github.com/linux-msm/hexagonrpc` — `3702396f3ef64a9e56af3aabc4d926f7007dd7ea`
- **`libssc`:** `https://codeberg.org/DylanVanAssche/libssc` — `61d3f4676e2bc88f2b1465bba8c411abd96d6764`
- **`fedora-selinux/selinux-policy` (`rawhide`):** `https://github.com/fedora-selinux/selinux-policy` — `1a2ab6c2c579be33a0cea304109e4f882c7af00d`

## Dropped patches (already upstream)

- Kernel `0052` (`fastrpc` probe init ordering) — upstream in `367972113065`
- Kernel `0059` (`lpass-rx-macro` sort register defaults) — upstream in `next-20261221`
- Kernel `0057` `drivers/hid/hid-multitouch.c` hunk — upstream in `next-20261221`
- `hexagonrpc` `0002` (listener method IDs > 31) — upstream in `78e2a94` + `interp4`

## Package inventory & verification matrix

### Kernel (`linux-next` `742bc5bf1c12`, arm64 cross-compile + `checkpatch.pl --strict`)

| Directory | Patch(es) | Origin | `git apply` | arm64 compile / `dt_binding_check` | `checkpatch.pl --strict` (code/binding)* |
|---|---|---|---|---|---|
| [`kernel/clk/`](kernel/clk/) | `0001-clk-do-not-enable-parents-when-an-orphan-gets-its-pa.patch` | `0053` | CLEAN | `drivers/clk/clk.o` OK (0 warnings) | 0 code issues |
| [`kernel/sound/`](kernel/sound/) | `0001-ASoC-codecs-lpass-tx-macro-keep-track-of-every-activ.patch` | `0065` | CLEAN | `sound/soc/codecs/lpass-tx-macro.o` OK (0 warnings) | 0 code issues |
| [`kernel/fastrpc/`](kernel/fastrpc/) | `0001-misc-fastrpc-do-not-interrupt-waiting-calls-for-susp.patch` | `0083` | CLEAN | `drivers/misc/fastrpc.o` OK (0 warnings) | 0 code issues |
| [`kernel/fastrpc/`](kernel/fastrpc/) | `0002-misc-fastrpc-set-the-DMA-mask-before-the-reserved-me.patch` | `0058` (rebased) | CLEAN | `drivers/misc/fastrpc.o` OK (0 warnings) | 0 code issues |
| [`kernel/fastrpc/`](kernel/fastrpc/) | `0003-misc-fastrpc-hold-references-to-compute-cb-session-d.patch` | `0051` (1/3) | CLEAN | `drivers/misc/fastrpc.o` OK (0 warnings) | 0 code issues |
| [`kernel/fastrpc/`](kernel/fastrpc/) | `0004-misc-fastrpc-drop-the-DSP-context-reference-only-aft.patch` | `0051` (2/3) | CLEAN | `drivers/misc/fastrpc.o` OK (0 warnings) | 0 code issues |
| [`kernel/fastrpc/`](kernel/fastrpc/) | `0005-misc-fastrpc-release-DMA-buffers-before-destroying-c.patch` | `0051` (3/3) | CLEAN | `drivers/misc/fastrpc.o` OK (0 warnings) | 0 code issues |
| [`kernel/input-pm8150b-haptics/`](kernel/input-pm8150b-haptics/) | `0001-dt-bindings-input-add-the-haptics-module-of-the-PM81.patch` | `0073` (1/2) | CLEAN | `dt_binding_check` (`qcom,pm8150b-haptics.yaml` & `qcom,spmi-pmic.yaml`) 0 errors | 0 code/binding/SPDX/MAINTAINERS issues |
| [`kernel/input-pm8150b-haptics/`](kernel/input-pm8150b-haptics/) | `0002-Input-add-driver-for-the-haptics-module-of-the-PM815.patch` | `0074` (2/2) | CLEAN | `drivers/input/misc/qcom-pm8150b-haptics.o` OK (0 warnings) | 0 code/binding/SPDX/MAINTAINERS issues |
| [`kernel/logging-cleanup/`](kernel/logging-cleanup/) | `0001-Bluetooth-hci_qca-do-not-log-error-for-late-HCI_IBS_.patch` | `0057` (1/3) | CLEAN | `drivers/bluetooth/hci_qca.o` OK (0 warnings) | 0 code issues |
| [`kernel/logging-cleanup/`](kernel/logging-cleanup/) | `0002-usb-typec-qcom-pmic-typec-demote-normal-SIG_TX-IRQ-l.patch` | `0057` (2/3) | CLEAN | `drivers/usb/typec/tcpm/qcom/qcom_pmic_typec_pdphy.o` OK (0 warnings) | 0 code issues |
| [`kernel/logging-cleanup/`](kernel/logging-cleanup/) | `0003-drm-msm-dsi-use-dev_err_probe-for-deferred-PHY-looku.patch` | `0057` (3/3, rebased) | CLEAN | `drivers/gpu/drm/msm/dsi/dsi.o` OK (0 warnings) | 0 code issues |
| [`kernel/optional-supplies/`](kernel/optional-supplies/) | `0001-drm-msm-treat-GPU-vdd-and-vddcx-regulators-as-option.patch` | `0056` (1/3) | CLEAN | `drivers/gpu/drm/msm/msm_gpu.o` OK (0 warnings) | 0 code issues |
| [`kernel/optional-supplies/`](kernel/optional-supplies/) | `0002-PCI-qcom-only-request-vdda-and-vddpe-3v3-supplies-wh.patch` | `0056` (2/3) | CLEAN | `drivers/pci/controller/dwc/pcie-qcom.o` OK (0 warnings) | 0 code issues |
| [`kernel/optional-supplies/`](kernel/optional-supplies/) | `0003-HID-i2c-hid-of-only-request-vdd-and-vddl-supplies-wh.patch` | `0056` (3/3, rebased) | CLEAN | `drivers/hid/i2c-hid/i2c-hid-of.o` OK (0 warnings) | 0 code issues |
| [`kernel/usb-typec/`](kernel/usb-typec/) | `0001-usb-typec-propagate-mode-changes-to-port-retimer.patch` | `0091` (`Fixes: f31a8702cd36`; QEMU-verified, optional physical USB 3 check before mailing) | CLEAN | `drivers/usb/typec/class.o` (`W=1`) OK (0 warnings) | 0 code issues |

\* Every kernel patch intentionally omits `Signed-off-by:` (marked with `# TODO(owner): add Signed-off-by:` below `---`), so `checkpatch.pl --strict` reports only `ERROR: Missing Signed-off-by: line(s)`, `WARNING: Non-standard signature: Co-authored-by:` (owner may switch to `Assisted-by:` per subsystem convention), and `WARNING: Unknown commit id` in shallow `--depth 1` checkouts for `Fixes:` tags (all `Fixes:` SHAs and subjects were verified against `torvalds/linux`). All internal `Claude-Session:` trailers have been stripped.

### Userspace

| Directory | Patch(es) | Base SHA | `git apply` | Build & Test |
|---|---|---|---|---|
| [`hexagonrpc/`](hexagonrpc/) | `0001-hexagonrpcd-serve-sns_reg_version.patch`<br>`0002-hexagonrpcd-optionally-serve-a-writable-sensor-regis.patch` (ported to `interp4`) | `3702396f3ef6` | CLEAN (sequential) | `meson` + `ninja` 0 warnings in touched files (default & `-Dhexagonrpcd_verbose=true`); `meson test` **3/3 OK** (`iobuffer`, `hexagonfs` incl. `test_mapped_rw`, `hexagonrpc`) |
| [`libssc/`](libssc/) | `0001-sensor-use-the-error-before-giving-it-away.patch` | `61d3f4676e2b` | CLEAN | `meson` + `ninja` **119/119 targets OK** (0 warnings); `meson test` 7/7 `SKIP` (`exit 77`, expected without kernel `AF_QIPCRTR` module in container) |

### Fedora `selinux-policy` (`rawhide` `1a2ab6c2c579`, Issue #15)

| Directory | Patch(es) | Base SHA | `git apply` | Scope & Notes |
|---|---|---|---|---|
| [`fedora-selinux/`](fedora-selinux/) | `0001-Allow-systemd-oomd-sendto-to-syslogd.patch`<br>`0002-Allow-iio-sensor-proxy-sendto-to-syslogd.patch` | `1a2ab6c2c579` | CLEAN (single & sequential) | General-use `logging_dgram_send()` rules for `systemd_oomd_t` and `iiosensorproxy_t` (`syslogd_t:unix_dgram_socket sendto`). `libssc`-specific `iiosensorproxy_t` rules (`passwd_file_t` + `dontaudit dac_read_search/dac_override`) stay local in `settings/selinux/tb371fc.cil`; see [`fedora-selinux/PR-TEMPLATE.md`](fedora-selinux/PR-TEMPLATE.md). |

## Shortest owner workflow to sign off and send

### Kernel patches (via `git am -s` + `git send-email`)
```sh
# Inside your linux-next checkout:
git checkout -b submit-<group> origin/master
git am -s /path/to/tb371fc-mainline/upstream-patches/kernel/<group>/000*.patch
# Review commits (and adjust From:/MAINTAINERS/Assisted-by: if desired), then re-export:
git format-patch -o /tmp/send-<group> origin/master..HEAD
# Send using the exact To:/Cc: command in upstream-patches/kernel/<group>/COVER-LETTER.txt
```

### Userspace & Fedora SELinux PRs (`hexagonrpc` / `libssc` / `fedora-selinux`)
```sh
# Apply with your Signed-off-by:, push to your fork, and paste the PR text from COVER-LETTER.txt / PR-TEMPLATE.md:
git am -s /path/to/tb371fc-mainline/upstream-patches/<project>/000*.patch
```
