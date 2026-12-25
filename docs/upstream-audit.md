# Upstream candidate audit against `linux-next` and userspace upstreams

Audited on 2026-12-25 for [issue #19](https://github.com/cyjin-yl/tb371fc-mainline/issues/19).

> **Upstream-ready patch packages:** Rebased, subsystem-split, and compile/`checkpatch.pl --strict`/`dt_binding_check`-verified patch series awaiting owner `Signed-off-by:` sign-off are ready in [`upstream-patches/README.md`](../upstream-patches/README.md).

- **Kernel target:** `linux-next` tag `next-20261221` (`742bc5bf1c12`, v7.4.0). `git.kernel.org` stalled at ~840 KB from the cloud builder, so the tree was cloned from the TUNA mirror (`mirrors.tuna.tsinghua.edu.cn/git/linux-next.git`) after confirming via `git ls-remote` that `HEAD` and `refs/tags/next-20261221` match `git.kernel.org` byte-for-byte.
- **Userspace targets:**
  - `hexagonrpc`: `https://github.com/linux-msm/hexagonrpc` `HEAD` `3702396` (20 commits after `v0.5.0`).
  - `libssc`: `https://codeberg.org/DylanVanAssche/libssc` `HEAD` `61d3f46` (12 commits after `v0.4.4`).
- **Fedora SELinux policy target (audited 2026-12-26 for [issue #15](https://github.com/cyjin-yl/tb371fc-mainline/issues/15)):**
  - `fedora-selinux/selinux-policy` (`rawhide`): `HEAD` `1a2ab6c2c579` (`Remove smartmon module`).
- **Mesa:** Not touched here. Per [mesa-upstream.md](mesa-upstream.md) and Mesa policy, Mesa issues and merge requests must be written and sent by a person.
- **External submissions:** None sent. Every kernel and userspace submission requires human sign-off (`Signed-off-by:`) and review follow-up.

## Kernel candidates (11 patches)

### Summary

| Patch | Issue #19 group / actual subsystem | `linux-next` (`next-20261221`) | `checkpatch.pl --strict` (code/binding issues)* | Action |
|---|---|---|---|---|
| [0051](../patches/tb371fc/0051-misc-fastrpc-release-the-DMA-buffers-before-the-chan.patch) | fastrpc / `misc: fastrpc` | **CONFLICT** (10/32 hunks; core bug still present) | 0 code issues | Rebase onto `fastrpc_cb_devices_destroy()` and drop already-upstream sub-fixes |
| [0052](../patches/tb371fc/0052-misc-fastrpc-initialise-the-channel-before-registeri.patch) | fastrpc / `misc: fastrpc` | **ALREADY UPSTREAM** | 1 warning (`idr_init` deprecated; moved line) | **Drop** for upstream and 7.4 rebase |
| [0053](../patches/tb371fc/0053-clk-do-not-enable-parents-when-an-orphan-gets-its-pa.patch) | listed under fastrpc / actually `clk` (`drivers/clk/clk.c`) | **CLEAN** | 0 code issues (1 paren alignment CHECK fixed in this PR) | Ready after human sign-off + `Fixes:`/`Cc: stable` |
| [0056](../patches/tb371fc/0056-PCI-qcom-HID-i2c-hid-of-drm-msm-treat-optional-suppl.patch) | general / `drm/msm`, `HID: i2c-hid-of`, `PCI: qcom` | **CONFLICT** (`i2c-hid-of.c` only; `msm_gpu.c` & `pcie-qcom.c` clean) | 0 code issues | **Split into 3 patches**; rebase `i2c-hid-of.c` off local `wake_gpio` |
| [0057](../patches/tb371fc/0057-usb-drm-msm-HID-Bluetooth-do-not-report-normal-event.patch) | general / `Bluetooth`, `drm/msm/dsi`, `HID`, `usb/typec` | **PARTIALLY UPSTREAM + CONFLICT** (`hid-multitouch.c` upstream; `dsi.c` conflicts; `hci_qca.c` & `qcom_pmic_typec_pdphy.c` clean) | 0 code issues | **Drop `hid-multitouch.c`**, **split remaining 3**; rebase `dsi.c` |
| [0058](../patches/tb371fc/0058-misc-fastrpc-set-the-DMA-mask-before-the-reserved-me.patch) | general / `misc: fastrpc` | **CONFLICT** (bug still present) | 0 code issues | Rebase onto `devm_of_reserved_mem_device_init()` |
| [0059](../patches/tb371fc/0059-ASoC-codecs-lpass-rx-macro-sort-the-register-default.patch) | general / `ASoC: lpass-rx-macro` | **ALREADY UPSTREAM** | 0 code issues | **Drop** for upstream and 7.4 rebase |
| [0065](../patches/tb371fc/0065-ASoC-codecs-lpass-tx-macro-keep-track-of-every-activ.patch) | sound / `ASoC: lpass-tx-macro` | **CLEAN** | 0 code issues | Ready after human sign-off + `Fixes:`/`Cc: stable` |
| [0073](../patches/tb371fc/0073-dt-bindings-input-add-the-haptics-module-of-the-PM81.patch) | listed under sound / actually `dt-bindings: input` + `mfd` | **CLEAN** | `MAINTAINERS` warning; `From: x <x@x>`; binding `maintainers:` | Fix metadata + binding `maintainers:`; send as `[PATCH 1/2]` with `0074` |
| [0074](../patches/tb371fc/0074-Input-add-driver-for-the-haptics-module-of-the-PM815.patch) | listed under sound / actually `Input: misc` | **CLEAN** | `MAINTAINERS` warning; `From: x <x@x>`; compatible warning clears when paired with `0073` | Fix metadata + add `MAINTAINERS` entry; send as `[PATCH 2/2]` with `0073` |
| [0083](../patches/tb371fc/0083-misc-fastrpc-do-not-interrupt-waiting-calls-for-suspen.patch) | fastrpc / `misc: fastrpc` | **CLEAN** | 0 code issues | Ready after human sign-off + `Cc: stable@vger.kernel.org` |

\* Every patch currently triggers three repo-wide metadata items in `checkpatch.pl --strict`: `ERROR: Missing Signed-off-by: line(s)`, `WARNING: Non-standard signature: Co-Authored-By:` (kernel style uses `Co-authored-by:` or subsystem-specific LLM disclosure), and the internal `Claude-Session:` trailer which should be stripped before mailing. In shallow `--depth 1` `linux-next`, `checkpatch.pl` also emits `WARNING: Unknown commit id` for valid `Fixes:` tags because full history is absent.

### Detailed notes per patch

#### `0051` — `misc: fastrpc: release the DMA buffers before the channel's devices go`
- **Status:** **CONFLICT** (10 of 32 hunks fail in `drivers/misc/fastrpc.c`), **core bug still unfixed** in `next-20261221`.
- **What is still broken in `linux-next`:** `fastrpc_rpmsg_remove()` (`drivers/misc/fastrpc.c:2996-3020`) calls `fastrpc_cb_devices_destroy(rpdev)` while user handles and aborted invocations can still hold `fastrpc_buf` and `fastrpc_map` objects allocated against those CB devices. Later `fastrpc_buf_free()` (`drivers/misc/fastrpc.c:484-492`) calls `dma_free_coherent(buf->dev, ...)` after the CB device's IOMMU setup is torn down and dereferences `buf->fl->cctx` without a `cctx` reference. `fastrpc_map_attach()` (`drivers/misc/fastrpc.c:980-1052`) also still jumps to `get_err:` (which calls `fastrpc_map_put()`) when `dma_buf_get()` returns an `ERR_PTR` or when `len > map->size` / `qcom_scm_assign_mem()` fails after `map->table` is set, causing double/invalid `dma_buf_put()` or missing unwind.
- **Exact conflicts against `next-20261221`:**
  1. Line 17: `#include <linux/of_device.h>` was added upstream.
  2. `struct fastrpc_invoke_ctx` (lines 286–299): upstream added `atomic_t put_work_scheduled;` and `fastrpc_context_schedule_put_work()` (lines 672–676). That already addresses `0051`'s "drop the DSP reference at most once" sub-fix (`atomic_t dsp_ref`) — verify whether any unqueued abort path still leaks/double-puts before carrying `dsp_ref`.
  3. `struct fastrpc_channel_ctx` (lines 316–346): upstream removed `invoke_interrupted_mmaps` completely (that sub-fix of `0051` is obsolete) and added `audio_init_mem`, `remote_heap_addr`, `remote_heap_size`, `use_iommu_map`.
  4. Compute-CB lifecycle (lines 2467–2578, 2996–3020): upstream replaced the separate `fastrpc_cb_probe()`/`fastrpc_cb_remove()` platform driver and `of_platform_populate()`/`depopulate()` with `fastrpc_cb_init()`, `fastrpc_cb_devices_create()`, and `fastrpc_cb_devices_destroy()`. Session device `get_device()`/`put_device()` hooks must move into `fastrpc_cb_init()`/`fastrpc_channel_ctx_free()`, and live buffer/map teardown must run in `fastrpc_rpmsg_remove()` right before `fastrpc_cb_devices_destroy(rpdev)`.
- **Split/merge advice:** Split into 2–3 focused patches when rebasing onto `linux-next`: (1) `fastrpc_map_attach()` error-path fix, (2) `fastrpc_buf` holds `cctx` ref + teardown before `fastrpc_cb_devices_destroy()`, (3) session device refcounting across remove.
- **Suggested tags & recipients:**
  - `Fixes: c68cfb718c8f ("misc: fastrpc: Add support for context Invoke method")`
  - `Cc: stable@vger.kernel.org`
  - Maintainers: Srinivas Kandagatla `<srini@kernel.org>`, Ekansh Gupta `<ekansh.gupta@oss.qualcomm.com>`, Arnd Bergmann `<arnd@arndb.de>`, Greg Kroah-Hartman `<gregkh@linuxfoundation.org>`
  - Lists: `linux-arm-msm@vger.kernel.org`, `dri-devel@lists.freedesktop.org`

#### `0052` — `misc: fastrpc: initialise the channel before registering its nodes`
- **Status:** **ALREADY UPSTREAM** in `next-20261221`.
- **Evidence:** `fastrpc_rpmsg_probe()` (`drivers/misc/fastrpc.c:2906-2947`) now runs `kref_init(&data->refcount)`, `atomic_set(&data->ctx_seq, 0)`, `dma_set_mask_and_coherent()`, `INIT_LIST_HEAD(&data->users)`, `spin_lock_init(&data->lock)`, `idr_init(&data->ctx_idr)`, `data->domain_id`, `data->rpdev`, `dev_set_drvdata()`, and `fastrpc_cb_devices_create(rpdev)` **before** calling `fastrpc_device_register()`. Error unwind (`err_depopulate:`, lines 2973–2988) also drops the channel via `fastrpc_channel_ctx_put(data)`.
- **Action:** Drop for upstream submission (and drop when rebasing `tb371fc-mainline` to 7.4 LTS).

#### `0053` — `clk: do not enable parents when an orphan gets its parent`
- **Status:** **CLEAN** (`git apply --check` succeeds cleanly on `next-20261221`). Note Issue #19 listed `0053` under fastrpc/PD, but it is a Common Clock Framework fix (`drivers/clk/clk.c`).
- **Evidence:** `clk_core_reparent_orphans_nolock()` (`drivers/clk/clk.c:3958-3963`) still calls `__clk_set_parent_before()`/`__clk_set_parent_after()`, which still call `clk_core_prepare_enable(old_parent)` and `clk_core_prepare_enable(parent)` when `CLK_OPS_PARENT_ENABLE` is set (lines 2192–2195).
- **`checkpatch.pl --strict`:** Fixed the 1 parenthesis-alignment `CHECK` on `__clk_set_parent_before()` in this PR; 0 code issues remain.
- **Suggested tags & recipients:**
  - `Fixes:` verify the commit that introduced `CLK_OPS_PARENT_ENABLE` handling in `__clk_set_parent_before()` against full history and add `Cc: stable@vger.kernel.org`.
  - Maintainers: Stephen Boyd `<sboyd@kernel.org>`, Brian Masney `<bmasney+clk@redhat.com>`, Jerome Brunet `<jbrunet+clk@baylibre.com>`
  - List: `linux-clk@vger.kernel.org`

#### `0056` — `PCI: qcom, HID: i2c-hid-of, drm/msm: treat optional supplies as optional`
- **Status:** **CONFLICT** in 1 of 3 files; **must be split into 3 per-subsystem patches**.
  1. `drivers/gpu/drm/msm/msm_gpu.c` — **CLEAN** (offset +43 lines, lines 1002–1010 still use `devm_regulator_get()`).
     - Maintainers: Rob Clark `<robin.clark@oss.qualcomm.com>`, Sean Paul `<sean@poorly.run>`, Konrad Dybcio `<konradybcio@kernel.org>`, Akhil P Oommen `<akhilpo@oss.qualcomm.com>`, `linux-arm-msm@vger.kernel.org`, `dri-devel@lists.freedesktop.org`, `freedreno@lists.freedesktop.org`.
  2. `drivers/pci/controller/dwc/pcie-qcom.c` — **CLEAN** (5 hunks, offsets +21 to +59 lines; `qcom_pcie_get_resources_2_7_0()` still unconditionally requests `vdda` and `vddpe-3v3`).
     - Maintainers: Manivannan Sadhasivam `<mani@kernel.org>`, Lorenzo Pieralisi `<lpieralisi@kernel.org>`, Krzysztof Wilczyński `<kwilczynski@kernel.org>`, Bjorn Helgaas `<bhelgaas@google.com>`, `linux-pci@vger.kernel.org`, `linux-arm-msm@vger.kernel.org`.
  3. `drivers/hid/i2c-hid/i2c-hid-of.c` — **CONFLICT** at `struct i2c_hid_of` (line 39) and `i2c_hid_of_power_down()` / `i2c_hid_of_probe()` solely because local patch `0001-15` added `struct gpio_desc *wake_gpio;` in `tb371fc-mainline`. Upstream `linux-next` (lines 35–43) has no `wake_gpio` and still calls `devm_regulator_bulk_get()` unconditionally for `vdd` and `vddl`. Trivial context rebase.
     - Maintainers: Jiri Kosina `<jikos@kernel.org>`, Benjamin Tissoires `<bentiss@kernel.org>`, `linux-input@vger.kernel.org`.
- **Review caveat:** Regulator maintainers (Liam Girdwood, Mark Brown) generally prefer `regulator_get()` (with dummy fallback or an explicit fixed regulator in DT) when a supply pin physically exists on the chip and is merely wired always-on, reserving `regulator_get_optional()` for supplies that may truly be unpopulated. Expect review discussion on each split patch, especially `i2c-hid-of` and `pcie-qcom`.

#### `0057` — `usb, drm/msm, HID, Bluetooth: do not report normal events as errors`
- **Status:** **PARTIALLY ALREADY UPSTREAM (1/4) + CONFLICT (1/4) + CLEAN (2/4)**; **drop `hid-multitouch.c` and split remaining 3 per subsystem**.
  1. `drivers/hid/hid-multitouch.c` — **ALREADY UPSTREAM** in `next-20261221` (lines 553–554: `else if (ret == 0) { hid_dbg(hdev, "empty feature report %d\n", report->id); }`). **Drop.**
  2. `drivers/gpu/drm/msm/dsi/dsi.c` — **CONFLICT** (trivial): upstream collapsed the two `if (!phy_pdev)` and `if (!msm_dsi->phy)` branches into a single check at lines 47–50, which still logs `DRM_DEV_ERROR(&pdev->dev, "%s: phy driver is not ready\n", __func__);` before returning `-EPROBE_DEFER`. Rebase onto line 48 (prefer `return dev_err_probe(&pdev->dev, -EPROBE_DEFER, "phy driver is not ready\n");`, which silences deferred-probe noise and records the reason in `devices_deferred`).
     - Maintainers: Rob Clark, Dmitry Baryshkov `<lumag@kernel.org>`, Abhinav Kumar `<abhinav.kumar@linux.dev>`, `linux-arm-msm@vger.kernel.org`, `dri-devel@lists.freedesktop.org`, `freedreno@lists.freedesktop.org`.
  3. `drivers/bluetooth/hci_qca.c` — **CLEAN** (offset -2 lines, lines 863–887 still log `BT_ERR` on `HCI_IBS_TX_ASLEEP`).
     - Maintainers: Bartosz Golaszewski `<brgl@kernel.org>`, Marcel Holtmann `<marcel@holtmann.org>`, Luiz Augusto von Dentz `<luiz.dentz@gmail.com>`, `linux-bluetooth@vger.kernel.org`, `linux-arm-msm@vger.kernel.org`.
  4. `drivers/usb/typec/tcpm/qcom/qcom_pmic_typec_pdphy.c` — **CLEAN** (line 382 still logs `dev_err(dev, "isr: tx_sig\n")` on `PMIC_PDPHY_SIG_TX_IRQ`).
     - Maintainers: Bryan O'Donoghue `<bryan.odonoghue@linaro.org>`, Heikki Krogerus `<heikki.krogerus@linux.intel.com>`, Greg Kroah-Hartman `<gregkh@linuxfoundation.org>`, `linux-usb@vger.kernel.org`, `linux-arm-msm@vger.kernel.org`.

#### `0058` — `misc: fastrpc: set the DMA mask before the reserved memory`
- **Status:** **CONFLICT** (bug still present in `next-20261221`).
- **Exact conflict & root cause:** In `fastrpc_rpmsg_probe()` (`drivers/misc/fastrpc.c:2874-2910`), `devm_of_reserved_mem_device_init(rdev)` is still called at line 2874 — **before** `data = kzalloc_obj(*data)` (line 2884) and **before** `rdev->dma_mask = &data->dma_mask; dma_set_mask_and_coherent(rdev, DMA_BIT_MASK(32));` (lines 2909–2910). `0058` failed to apply because upstream switched `of_reserved_mem_device_init_by_idx()`/`dev_info()` to `devm_of_reserved_mem_device_init()`/`dev_dbg()` and removed `invoke_interrupted_mmaps` (plus `0058`'s hunk context assumed `0051` was already applied).
- **Rebase plan:** Move `rdev->dma_mask = &data->dma_mask; dma_set_mask_and_coherent(rdev, DMA_BIT_MASK(32));` and `devm_of_reserved_mem_device_init(rdev)` together right after `data = kzalloc_obj(*data)` and before `fastrpc_init_reserved_mem(data, rdev, domain_id)`.
- **Suggested tags & recipients:** Add `Fixes:` (verify commit introducing `of_reserved_mem_device_init` / `devm_of_reserved_mem_device_init` in `fastrpc_rpmsg_probe`), `Cc: stable@vger.kernel.org`; same `misc: fastrpc` maintainers as `0051`.

#### `0059` — `ASoC: codecs: lpass-rx-macro: sort the register defaults`
- **Status:** **ALREADY UPSTREAM** in `next-20261221`.
- **Evidence:** `rx_macro_probe()` (`sound/soc/codecs/lpass-rx-macro.c:3929`) now calls `regcache_sort_defaults(reg_defaults, def_count);` right after concatenating the common and version-specific tables.
- **Action:** Drop for upstream submission (and drop when rebasing `tb371fc-mainline` to 7.4 LTS).

#### `0065` — `ASoC: codecs: lpass-tx-macro: keep track of every active decimator`
- **Status:** **CLEAN** (`git apply --check` succeeds cleanly on `next-20261221`; 0 code-style issues in `checkpatch.pl --strict`).
- **Evidence:** `struct tx_macro` (`sound/soc/codecs/lpass-tx-macro.c:297`) still keeps a single scalar `int active_decimator[TX_MACRO_MAX_DAIS]` instead of iterating `active_ch_mask[dai->id]` in `tx_macro_digital_mute()`.
- **Suggested tags & recipients:**
  - Add `Fixes:` (verify commit introducing `active_decimator` in `sound/soc/codecs/lpass-tx-macro.c`) and `Cc: stable@vger.kernel.org`.
  - Maintainers: Srinivas Kandagatla `<srini@kernel.org>`, Liam Girdwood `<lgirdwood@gmail.com>`, Mark Brown `<broonie@kernel.org>`, Jaroslav Kysela `<perex@perex.cz>`, Takashi Iwai `<tiwai@suse.com>`
  - Lists: `linux-sound@vger.kernel.org`, `linux-arm-msm@vger.kernel.org`

#### `0073` & `0074` — PM8150B haptics DT binding and input driver
- **Status:** Both **CLEAN** (`git apply --check` succeeds cleanly on `next-20261221`; SPDX check passes with 0 errors). Note Issue #19 grouped them under "sound", but they belong to `dt-bindings: input`/`mfd` and `Input: misc`.
- **Upstream context:** Mainline has `Documentation/devicetree/bindings/input/qcom,spmi-haptics.yaml` (for the newer PMIH0108 / HAP530_HV) and no PM8150B haptics driver (`drivers/input/misc/pm8xxx-vibrator.c` covers older PM8xxx vibrators).
- **Pre-submission fixes needed:**
  1. Send `0073` and `0074` together as a 2-patch series (`[PATCH 1/2]` binding + `[PATCH 2/2]` driver); this also clears `0074`'s standalone checkpatch warning that `qcom,pm8150b-haptics` is undocumented.
  2. Replace placeholder `From: x <x@x>` with a real author name and email.
  3. In `Documentation/devicetree/bindings/input/qcom,pm8150b-haptics.yaml`, replace `maintainers: Dmitry Torokhov` with the actual submitter/hardware maintainer (DT binding `maintainers:` names the binding owner, not the input subsystem maintainer).
  4. Add a `MAINTAINERS` entry covering the new binding and driver (clears the `MAINTAINERS` checkpatch warning on both patches).
  5. Run `make dt_binding_check DT_SCHEMA_FILES="input/qcom,pm8150b-haptics.yaml mfd/qcom,spmi-pmic.yaml"` with `dtschema` before mailing.
- **Recipients:**
  - `0073`: Dmitry Torokhov `<dmitry.torokhov@gmail.com>`, Rob Herring `<robh@kernel.org>`, Krzysztof Kozlowski `<krzk+dt@kernel.org>`, Conor Dooley `<conor+dt@kernel.org>`, Lee Jones `<lee@kernel.org>`, Stephen Boyd `<sboyd@kernel.org>`, `linux-input@vger.kernel.org`, `devicetree@vger.kernel.org`, `mfd@lists.linux.dev`, `linux-arm-msm@vger.kernel.org`, `linux-kernel@vger.kernel.org`.
  - `0074`: Dmitry Torokhov, `linux-input@vger.kernel.org`, `linux-arm-msm@vger.kernel.org`, `linux-kernel@vger.kernel.org`.

#### `0083` — `misc: fastrpc: do not interrupt waiting calls for suspend`
- **Status:** **CLEAN** (`git apply --check` succeeds cleanly on `next-20261221`, offset -31 lines; 0 code-style issues in `checkpatch.pl --strict`).
- **Evidence:** `fastrpc_wait_for_response()` (`drivers/misc/fastrpc.c:1431`) still uses `wait_for_completion_interruptible(&ctx->work)`.
- **Suggested tags & recipients:**
  - Keep `Fixes: c68cfb718c8f ("misc: fastrpc: Add support for context Invoke method")`; add `Cc: stable@vger.kernel.org`.
  - Same `misc: fastrpc` maintainers and lists as `0051`.

### Newly merged kernel patches (`0085`–`0091`, audited 2026-12-26 against `next-20261221`)

| Patch | Subsystem / target file | `linux-next` (`next-20261221`) | Hardware validation status | Action |
|---|---|---|---|---|
| [0085](../patches/tb371fc/0085-arm64-dts-qcom-sm8250-lenovo-tb371fc-configure-SD-ca.patch) | `arm64: dts: qcom` (`sm8250-lenovo-tb371fc.dts`) | **NOT APPLICABLE YET** (board DTS not upstream) | QEMU DT/pinctrl verified; awaits physical SD card discard `-84` verification | Keep in board DTS series; upstream together with `sm8250-lenovo-tb371fc.dts` after hardware verification |
| [0086](../patches/tb371fc/0086-arm64-dts-qcom-sm8250-lenovo-tb371fc-add-DisplayPort.patch) | `arm64: dts: qcom` (`sm8250-lenovo-tb371fc.dts`) | **NOT APPLICABLE YET** (board DTS not upstream) | QEMU `snd-soc-sm8250` DT verified; awaits physical external DP monitor + `DISPLAY_PORT_RX` audio verification | Keep in board DTS series; upstream together with `sm8250-lenovo-tb371fc.dts` after hardware verification |
| [0087](../patches/tb371fc/0087-arm64-dts-qcom-sm8250-lenovo-tb371fc-throttle-GPU-wh.patch) | `arm64: dts: qcom` (`sm8250-lenovo-tb371fc.dts`) | **NOT APPLICABLE YET** (board DTS not upstream) | QEMU thermal zone verified; awaits physical DDR thermal GPU throttling verification | Keep in board DTS series; upstream together with `sm8250-lenovo-tb371fc.dts` after hardware verification |
| [0088](../patches/tb371fc/0088-dt-bindings-power-supply-qcom-pm8150b-charger-docume.patch), [0089](../patches/tb371fc/0089-power-supply-pm8150b-charger-add-charger-watchdog-an.patch), [0090](../patches/tb371fc/0090-arm64-dts-qcom-sm8250-lenovo-tb371fc-wire-charger-wd.patch) | `dt-bindings: power: supply` / `power: supply: pm8150b-charger` / board DTS | **NOT APPLICABLE YET** (`qcom,pm8150b-charger.yaml` & `qcom_pm8150b_charger.c` are local TB371FC patches, not in `linux-next`) | QEMU bark/bite/recovery verified (`watchdog_enable=0` default); **awaits physical hardware watchdog test** on tablet | Hold until physical hardware watchdog recovery is validated and base `qcom_pm8150b_charger` binding + driver are prepared for upstream |
| [0091](../patches/tb371fc/0091-usb-typec-propagate-mode-changes-to-port-retimer.patch) | `usb: typec` (`drivers/usb/typec/class.c`) | **CLEAN** (bug still present in `next-20261221` `742bc5bf1c12`) | **QEMU-verified** (`qemu-tb371fc` `8fc90e42` PS5169 + QMP combo PHY + xHCI USB 3.0); optional physical USB 3 confirmation on TB371FC recommended before mailing | **Packaged** in [`upstream-patches/kernel/usb-typec/`](../upstream-patches/kernel/usb-typec/) (`Fixes: f31a8702cd36`, `Cc: stable@vger.kernel.org`, `checkpatch.pl --strict --no-signoff` 0 issues, arm64 `W=1` `class.o` 0 warnings) |

#### `0091` — `usb: typec: propagate mode changes to port retimer`
- **Status:** **CLEAN** (`git apply --check` succeeds cleanly on `next-20261221` `742bc5bf1c12`; `checkpatch.pl --strict --no-signoff` 0 errors/warnings/checks; arm64 `W=1 drivers/usb/typec/class.o` 0 warnings).
- **Evidence:** Commit `f31a8702cd36` (*"usb: typec: Add retimer handle to port"*) added `port->retimer = typec_retimer_get(&port->dev)` to `typec_register_port()` (`drivers/usb/typec/class.c:2865`) and `typec_retimer_put(port->retimer)` to `typec_release()` (line 2192), but `typec_set_mode()` (lines 2502–2509) still only calls `typec_mux_set(port->mux, &state)` and never calls `typec_retimer_set(port->retimer, ...)`. All four mainline retimer drivers (`nb7vpq904m`, `ptn36502`, `ps883x`, `cros_typec_switch`) handle `TYPEC_STATE_SAFE` and `TYPEC_STATE_USB`; for accessory modes `>= TYPEC_STATE_MODAL`, `nb7vpq904m`/`ptn36502` return `-EINVAL` and `ps883x`/`cros_typec_switch` return `-EOPNOTSUPP`, both of which are ignored so `port->mux` (e.g., `fsa4480`) still receives accessory mode transitions.
- **Hardware validation note:** Verified end-to-end on QEMU (`qemu-tb371fc` `8fc90e42`, `usb-reference=on,ps5169-reference=on`); optionally confirm physical USB 3 SuperSpeed enumeration on the tablet before mailing so physical test results can be included in the submission.
- **Suggested tags & recipients:**
  - `Fixes: f31a8702cd36 ("usb: typec: Add retimer handle to port")`, `Cc: stable@vger.kernel.org`
  - Maintainers: Heikki Krogerus `<heikki.krogerus@linux.intel.com>`, Greg Kroah-Hartman `<gregkh@linuxfoundation.org>`
  - Blamed-fixes Cc: Prashant Malani `<pmalani@chromium.org>`
  - Lists: `linux-usb@vger.kernel.org`, `linux-kernel@vger.kernel.org`

## Userspace candidates

### `hexagonrpc` (`https://github.com/linux-msm/hexagonrpc`, `HEAD` `3702396`)

Our patches in [`patches/hexagonrpc/`](../patches/hexagonrpc/) target Fedora Mobility's `v0.5.0` tarball. Upstream has moved 20 commits ahead of `v0.5.0` (including the interp4 interface rewrite and removal of legacy interp2 APIs):

| Patch | Upstream status (`3702396`) | Details & action |
|---|---|---|
| [0001-hexagonrpcd-serve-sns_reg_version.patch](../patches/hexagonrpc/0001-hexagonrpcd-serve-sns_reg_version.patch) | **CONFLICT** (trivial) | `README.md` and `hexagonrpcd/hexagonrpcd.1` apply (`hexagonrpcd.1` offset +5). `hexagonrpcd/rpcd_builder.c:111` conflicts with upstream `3702396` ("Add paths to rpcd_builder for sdm845-lg-judyln"), which added `sns_dir`. Notably `3702396`'s commit message mentions `sns_reg_version` but did not map it. Easy rebase onto `3702396` (optionally expose `sns_reg_version` under `sns_dir` too). |
| [0002-hexagonrpcd-listener-support-method-numbers-above-31.patch](../patches/hexagonrpc/0002-hexagonrpcd-listener-support-method-numbers-above-31.patch) | **ALREADY UPSTREAM** | Superseded by upstream `78e2a94` ("fastrpc: hexagonrpcd: listener: support more than 31 methods") and the subsequent interp4 migration (`ea3e58d`..`4210f6d`). **Drop** for upstream (keep only while packaging `v0.5.0`). |
| [0003-hexagonrpcd-optionally-serve-a-writable-sensor-regis.patch](../patches/hexagonrpc/0003-hexagonrpcd-optionally-serve-a-writable-sensor-regis.patch) | **CONFLICT** (major rebase) | `hexagonrpcd/hexagonfs.{c,h}`, `hexagonfs_mapped.c`, and `rpcd_builder.h` apply cleanly. Conflicts in `README.md`, `hexagonrpcd.1`, `apps_std.c`, `listener.c`, `rpcd.c`, `rpcd_builder.c`, and `tests/test_hexagonfs.c`, and `hexagonrpcd/interfaces/apps_std.def` no longer exists: upstream migrated `apps_std` to interp4 (`2469c21`), moved definitions to `hexagonrpcd/interface/`, removed interp2 (`4210f6d`) and legacy APIs (`ab26a83`), and updated CLI option parsing (`da7a374`). Needs porting to interp4 + `3702396` before opening an upstream PR. |

### `libssc` (`https://codeberg.org/DylanVanAssche/libssc`, `HEAD` `61d3f46`)

| Patch | Upstream status (`61d3f46`) | Details & action |
|---|---|---|
| [0001-sensor-use-the-error-before-giving-it-away.patch](../patches/libssc/0001-sensor-use-the-error-before-giving-it-away.patch) | **CLEAN** | Applies cleanly to `HEAD` (`61d3f46`). Upstream commits `f54187c` and `f6dfbfa` fixed `GError` propagation and `g_autoptr(GTask)` in the per-sensor subclasses, but `src/libssc-sensor.c` still reads `error->message` after `g_task_return_error(task, error); g_clear_object(&task);` in both `sensor_close_ready()` (lines 113–118) and `sensor_open_ready()` (lines 175–180). All other `g_task_return_error()` call sites in `src/` were checked and do not dereference `error` afterwards. Ready to submit upstream as-is. |

### Fedora `selinux-policy` (`https://github.com/fedora-selinux/selinux-policy`, `rawhide` `1a2ab6c2c579`, Issue #15)

Audited [`settings/selinux/tb371fc.cil`](../settings/selinux/tb371fc.cil) against upstream `rawhide` `HEAD` (`1a2ab6c2c579be33a0cea304109e4f882c7af00d`):

| Rule in `tb371fc.cil` | Upstream status (`rawhide` `1a2ab6c2c579`) | Scope & action |
|---|---|---|
| `(allow systemd_oomd_t syslogd_t (unix_dgram_socket (sendto)))` | **STILL MISSING** (`policy/modules/system/systemd.te:2097-2126` only has `kernel_dgram_send(systemd_oomd_t)`; 7 other `systemd_*` domains already have `logging_dgram_send(...)`) | **General use — packaged** as [`upstream-patches/fedora-selinux/0001-Allow-systemd-oomd-sendto-to-syslogd.patch`](../upstream-patches/fedora-selinux/0001-Allow-systemd-oomd-sendto-to-syslogd.patch) (`git apply --check` CLEAN) |
| `(allow iiosensorproxy_t syslogd_t (unix_dgram_socket (sendto)))` | **STILL MISSING** (`policy/modules/contrib/iiosensorproxy.te` has `kernel_dgram_send(iiosensorproxy_t)` from `08afef5715ac` and `logging_stream_connect_syslog(iiosensorproxy_t)` from `e7b4fd3e61ef`, but lacks `logging_dgram_send(iiosensorproxy_t)`) | **General use — packaged** as [`upstream-patches/fedora-selinux/0002-Allow-iio-sensor-proxy-sendto-to-syslogd.patch`](../upstream-patches/fedora-selinux/0002-Allow-iio-sensor-proxy-sendto-to-syslogd.patch) (`git apply --check` CLEAN) |
| `(allow iiosensorproxy_t passwd_file_t (file (read open getattr map)))` & `(dontaudit iiosensorproxy_t self (capability (dac_read_search dac_override)))` | **NOT UPSTREAM** (note: `qipcrtr_socket` for Qualcomm ADSP / `libssc` **is already upstream** via commit `0c927127c0d3` / `fedora-selinux/selinux-policy#3514`) | **`libssc`-scoped — kept local** in `settings/selinux/tb371fc.cil` (triggered by GLib user/home lookup in Fedora Mobility's SSC-enabled build, not stock Fedora 45). Scope note and conditional refpolicy macros (`auth_read_passwd_file`, `auth_map_passwd`, `dontaudit`) are documented in [`upstream-patches/fedora-selinux/PR-TEMPLATE.md`](../upstream-patches/fedora-selinux/PR-TEMPLATE.md). |

## Recommended submission order (once signed off by the owner)

1. **Immediate (no rebase needed, high value):**
   - `libssc` `0001` (use-after-free fix, applies cleanly to `61d3f46`).
   - Kernel `0083` (`misc: fastrpc` freezable wait, clean on `linux-next`).
   - Kernel `0065` (`lpass-tx-macro` active decimator mask, clean on `linux-next`).
   - Kernel `0053` (`clk` orphan reparenting, clean on `linux-next`, checkpatch clean after this PR).
   - Kernel `0057` split parts that are clean (`Bluetooth: hci_qca` and `usb: typec: qcom-pmic-typec`).
   - Kernel `0091` (`usb: typec` port retimer mode propagation, clean on `linux-next`; optionally confirm physical USB 3 on TB371FC first).
   - Fedora `selinux-policy` `0001`–`0002` (`systemd_oomd_t` and `iiosensorproxy_t` `logging_dgram_send`, clean on `rawhide` `1a2ab6c2c579`).
2. **Short rebase (15–30 min each):**
   - `hexagonrpc` `0001` (`sns_reg_version` onto `3702396`).
   - Kernel `0058` (`fastrpc` DMA mask before `devm_of_reserved_mem_device_init`).
   - Kernel `0057` `drm/msm/dsi` hunk (onto consolidated `if (!phy_pdev || !msm_dsi->phy)` using `dev_err_probe()`).
   - Kernel `0073` + `0074` as a 2-patch series (fix `From:`, binding `maintainers:`, add `MAINTAINERS` entry, run `dt_binding_check`).
3. **Larger rebases / review-sensitive:**
   - Kernel `0051` (rebase onto `fastrpc_cb_devices_destroy()`, drop obsolete `invoke_interrupted_mmaps` hunk, verify overlap with upstream `put_work_scheduled`, split into 2–3 commits).
   - `hexagonrpc` `0003` (port `apps_std` writable registry to interp4).
   - Kernel `0056` (split into 3 patches, rebase `i2c-hid-of.c` off local `wake_gpio`, prepare rationale for regulator maintainers).
4. **Drop (already upstream):**
   - Kernel `0052`, kernel `0059`, `0057`'s `hid-multitouch.c` hunk, and `hexagonrpc` `0002`.
