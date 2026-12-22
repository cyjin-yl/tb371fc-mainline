<!-- Copied from TB371FC-6.12 docs/NPU_PORT.md (2026-12-18); maintained here from now on. -->

# SM8250 NPU (NPU230) port

Status: **not working on Linux yet.** This page records what the stock system uses and where the downstream source lives. It also lays out the mainline-shaped port plan.
Firmware stays on the device: it is read from the tablet's `modem`/`firmware_mnt` partition at run time and is never committed.

## Port status

| Piece | State | Where |
|---|---|---|
| NPU clock controller (`npucc`) | Written for 7.3.9; builds (arm64 gcc, `W=1`, `-Werror`); binding and sm8250 DTBs pass `dt_binding_check` / `CHECK_DTBS`. **Probes on the tablet (2026-12-23, 7.3.10, image `clean4`)**: loaded by hand, no hang, all clocks registered, and the GDSC shows as off. PLL rates read back as 600 (PLL0), 1500 (PLL1) and 300 MHz (Q6SS). **Nothing has been switched on yet**: neither the GDSC nor a clock. | [`patches/npu/`](../patches/npu/) 0001–0003 |
| Remoteproc PAS 23 | not started. A plain PAS node is not enough: the host must power the block and write the IPC queue table and its address (`NPU_GPR1`/`NPU_GPR2`) around the firmware start, so this belongs in the NPU driver. | |
| IPC, buffers, network exec | not started | |

Notes on `npucc` (details in the patch commit messages):
- Per-clock `vdd_cx` voting is dropped. The controller sits on CX through `power-domains`/`required-opps`. CX levels per NPU power level belong in the consumer's OPP table.
- `CAL_HM1` follows `CAL_HM0` through the shared PLL0/CRC divider and does not use downstream's dependent RCG ops. Its branches hang off the `CAL_HM1` RCG; downstream put them under `CAL_HM0`. Check this on hardware.
- The `qdsp6ss` (0x9800000) and `qdsp6ss_pll` (0x9810000) regions sit inside the range of the stock PIL node. The future PAS node must not map them. They can be written with the NPU GDSC off: the driver configures the Q6SS PLL at probe, and that did not hang the tablet.
- The patches carry no `Signed-off-by`; the submitter adds their own.

## What stock Android has

| Piece | Stock |
|---|---|
| Firmware | `/vendor/firmware_mnt/image/npu.mdt` + `npu.b00`…`npu.b06`, loaded by TZ PIL. Peripheral auth id (PAS) **23**, carveout `npu_mem@86900000` (5 MiB). The PIL node is `qcom,pil-tz-generic` at `0x9800000` (size `0x800000`), with an smem force-stop state. |
| Driver | `qcom,msm_npu@9800000`, compatible `qcom,msm-npu`, char device `/dev/msm_npu` |
| Registers | `tcm` 0x9900000/0x20000, `core` 0x99f0000/0x10000, `cc` 0x9980000/0x10000, `apss_shared` 0x17c00000, `tcsr` 0x1f40000 |
| IRQs | error, wdg_bite, ipc, general (GIC SPI 0x16c, 0x16e, 0x170, 0x16d) |
| Mailboxes | IPCC: `ipcc-glink`, `ipcc-smp2p`, `ipcc-ping` |
| Clocks | 28 clocks from `qcom,npucc-kona-v2` (0x9980000: cc, qdsp6ss, qdsp6ss_pll) plus GCC NPU clocks |
| Power | `vdd` (NPU GDSC) and `vdd_cx` (RPMh CX level), five `npu-pwrlevels`, and bandwidth votes NPU→LLCC→DDR |
| IOMMU | apps_smmu SIDs 0x1081, 0x1082, 0x10a1, 0x10a2 |
| User space | `libnpu.so`, `libhta_hexagon_runtime.so` (Android, bionic) |

## Mainline 6.12

- The DT has the `npu_mem` reserved region, the `npu_noc` interconnect and the NPU thermal zones only.
- No NPU clock controller and no NPU driver. `drivers/accel` has qaic, ivpu and habanalabs, none of them for this block.

## Downstream source

The source used is the public GPL-2.0 tree `LineageOS/android_kernel_xiaomi_sm8250` (branch `lineage-22.2`), from these paths:

- `drivers/media/platform/msm/npu/`: `npu_dev.c` (2713 lines: probe, power, ioctl), `npu_mgr.c` (3057: firmware state machine, network load/exec), `npu_host_ipc.c` (475: command/message queues in TCM), `npu_hw_access.c` (432)
- `drivers/clk/qcom/npucc-kona.c` (1315 lines, 42 clocks, `qcom,npucc-kona{,-v2}`)
- `include/uapi/linux/msm_npu.h` (ioctls `GET_INFO`, `MAP_BUF`, `UNMAP_BUF`, `LOAD_NETWORK{,_V2}`, `UNLOAD_NETWORK`, `EXEC_NETWORK{,_V2}`, `RECEIVE_EVENT`, `SET_PROP`, `GET_PROP`)
- `arch/arm64/boot/dts/vendor/qcom/kona-npu.dtsi`

How it works:
1. `subsystem_get("npu")` asks TZ to authenticate and start the firmware.
2. The driver turns on the "post-PIL" clocks.
3. It polls `REG_NPU_FW_CTRL_STATUS` in TCM for `MAIN_THREAD_READY`.
4. Commands go through ring queues in TCM. Each doorbell is an IPCC signal, and replies arrive on the `ipc` IRQ.
5. Networks are buffers that user space has already compiled. The driver only maps them (dma-buf through the SMMU) and passes their IOVAs to the firmware.

## Port plan (mainline-shaped, no downstream frameworks)

| Downstream | Replacement |
|---|---|
| `npucc-kona.c` (msm clk framework) | new `drivers/clk/qcom/npucc-sm8250.c` using mainline `clk-alpha-pll`, `clk-rcg2`, `clk-branch` and `gdsc`. Same register offsets, with a `qcom,sm8250-npucc` binding. |
| `subsystem_get("npu")` / PIL | `qcom_q6v5_pas`-style remoteproc entry: `qcom,sm8250-npu-pas`, `pas_id = 23`, `firmware = "qcom/sm8250/<board>/npu.mdt"`, `npu_mem` carveout, smem stop state |
| `msm-bus` / `devfreq_devbw` votes | `icc_set_bw()` through the mainline sm8250 interconnect provider (`npu_noc` is already in the DT; check the exact path endpoints against the downstream `src-dst-ports`) |
| `msm_dma_iommu_mapping` | `dma_buf_attach` + `dma_buf_map_attachment` against the NPU device's IOMMU domain |
| IPCC bridge mailbox | mainline `qcom-ipcc` mailbox client |
| char device `/dev/msm_npu` | `drivers/accel/qcom_npu/` (DRM accel node `/dev/accel/accelN`). Keep the `msm_npu.h` ioctl semantics as driver-private ioctls, so that networks compiled for stock libnpu stay usable. |

Order of work:
1. **Clock controller:** ported (`patches/npu/`, probes on the device). On the tablet `/etc/modprobe.d/tb-npucc.conf` keeps it from loading by itself; use `modprobe npucc-sm8250`. Next, check against stock that the NPU GDSC turns on and that `npu_core_clk` runs. Do the read-only checks first.
2. **Remoteproc PAS 23:** boot the firmware and read `FW_CTRL_STATUS` in TCM for `MAIN_THREAD_READY`. This is the first proof the block is alive.
3. **IPC:** port the queues and the `GET_INFO` round trip.
4. **Buffer mapping and network load/exec**, then the thermal and power levels.

## User space: the open part

The firmware runs networks that the Qualcomm toolchain has already compiled: SNPE/QNN, whose x86 host tools emit the NPU binary. The on-device runtime `libnpu.so` is an Android (bionic) library.

On Linux the choices are:
- (a) run the stock `libnpu.so` through a bionic loader (libhybris-style) on top of the new driver;
- (b) write a small native runtime that submits networks already compiled on the host, through the same ioctls.

Whichever is chosen, the driver's ioctl behaviour stays compatible with stock. Quantisation is done offline and does not depend on this choice.
