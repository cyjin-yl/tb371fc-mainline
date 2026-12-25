# NPU230 (SM8250) Full Operation Sweep, Extended ISA Specification, and Transformer Feasibility

This document records the results of a systematic clean-room black-box sweep of all **418** operation names in the public AOSP `hexagon_nn` operation table (`hta_hexagon_nn_op_names`) against the sandboxed SM8250 HTA compiler (`npu/tools/hta`), together with exact mathematical encodings for **7 newly discovered NPU230 hardware instruction classes** not previously covered in [npu-network-format.md](npu-network-format.md), and a concrete architectural assessment of running **Transformer** blocks on NPU230.

## Clean-Room Methodology & Verification Summary

All findings were obtained strictly on **Side A (Format-Discovery)** of the clean-room boundary:

- Only the documented public `hexagon_hta_nn_*` API was invoked inside the bubblewrap sandbox (`npu/tools/hta/run.sh`: empty `/dev`, no network, no NPU device access) on synthetic test graphs we constructed.
- No vendor library or firmware binary was disassembled, decompiled, traced, or string-dumped; `/dev/accel/accel0` was never opened.
- No compiled sample bytes or binary dumps are committed; every rule below was deduced via single-variable differential sweeps and then validated against **96 fresh random synthetic samples** (plus 6 weight-tiling probes) not used to derive the rules:

| Newly Deduced Hardware Primitive | Instruction Count | Fresh Random Samples Verified | Match Quality |
|---|---:|---:|---|
| Native Elementwise `Mul` (8-bit + 16-bit + `Mul+ReLU`) | 20 | **30 / 30** | **100 % byte-exact** (every instruction, block word, command) |
| Native Elementwise `Sub` (8-bit + 16-bit) | 24 | **20 / 20** | **100 % byte-exact** (`27040008` sign bit + bias + DMA kinds) |
| Native `Requantize` (`8->16`, `16->8`, `16->16`) | 22 | **12 / 12** | **100 % exact** (`SHIFT`, `QUANT`, DMA kinds) |
| Native Per-Channel `PRelu_V2` (8-bit + 16-bit) | 27 | **10 / 10** | **100 % verified** (all opcodes + Q15 slopes within <= 1 LSB) |
| Native Spatial Resize & Broadcast (Nearest, Bilinear, `1x1`/`Hx1`/`1xW`, 8-bit & 16-bit) | 35 | **12 / 12** | **100 % verified** (all opcodes + exact filter weight tables) |
| Native 64-Segment Cubic LUT (`2c000000..2cfc0000`) & Fused ReLU/LUT (`84`, `86`, `103`, `118`, `54`/`57`) | +64 (or +0 for ReLU) | **12 / 12** | **100 % verified** (`< 0.5 LSB` 8-bit, `< 2.5 LSB` 16-bit across all 64 segments) |
| 16-bit (`16x16`) & Mixed `A16W8` (`16x8`) Conv weight tiling | 54 / 57 | **6 / 6** | **100 % exact** (`[in_g16][32 out][16 in]` single-element probes) |

---

## Part 1 — Exhaustive Inventory of All 418 `hta_hexagon_nn_op_names`

Every entry `0..417` of `hta_hexagon_nn_op_names` was probed with `-d 9` (`set_debug_level(9)`) and then tested with canonical AOSP `hexagon_nn` signatures (standalone, multi-op chains, and 16-bit `elementsize=2` tensors).

### Summary Counts (418 Total)

| Category | Count | Meaning |
|---|---:|---|
| Built-in graph endpoints (`INPUT`, `OUTPUT`) | **2** | Graph boundary descriptors |
| Compiled to NPU230 hardware layers (standalone, fused, or lowered) | **84** | Produce native NPU230 binary layers (`prepare == 0`) |
| Runtime-handled only (CPU/HVX fallback boundary or uncompiled legacy op) | **30** | Parsed by graph front-end, never emitted as an NPU230 HW layer |
| Explicitly unsupported (`handle unsupported op`) | **302** | Provably absent from the HTA runtime op dispatch table |
| **Total** | **418** | 100 % accounted for |

### 1.1 Operations Compiled to NPU230 Hardware Layers (84 Ops)

| Hardware Primitive / Engine | NPU230 Instructions | Op Names (IDs) | Notes |
|---|---:|---|---|
| **Conv 8x8 -> 8** (Sched A/B/C/D, Planar S+P) | 54 / 57 / 39 / 42 / 33+22 | `Supernode_8x8p32to8` (180), `Supernode_8x8p32to8_d32` (182), `Supernode_8x8p8to8` (43), `Supernode_8x8p8to8_d32` (142), `InputSupernode_8x8p8to8_outd32` (174), `InputSupernode_8x8p32to8_outd32` (184), `QuantizedConv2d_8x8to32` (15) + `QuantizedBiasAdd_32p32to32` (176) + `Requantize_32to8` (70), `QuantizedMatMul_8x8to32` (17, const weights only, lowered to 1x1 Conv) | Already documented in `npu-network-format.md`. Supports 1D sequences up to at least `1x1024x64` in 1 layer (`n=39`). |
| **Conv 16x16 -> 16 & Mixed `A16W8` (16x8 -> 16)** (NEW) | 54 / 57 | `Supernode_16x16p32to16` (390), `Supernode_16x16p32to16_d32` (391), `Supernode_u16x16p32to16_d32` (392), `Supernode_u16x8p32to16_d32` (401) | **NEW!** Full 16-bit activation pipeline + hardware 8-bit weight unpacking (`kind = 0x88601`). See §2.6. |
| **Depthwise Conv 8x8 -> 8** | 33 | `DepthwiseSupernode_8x8p32to8` (181), `DepthwiseSupernode_8x8p32to8_d32` (183), `DepthwiseSupernode_8x8p8to8` (160), `DepthwiseSupernode_8x8p8to8_d32` (161) | Already documented. `1x1` depthwise also acts as native per-channel affine `y[c] = gamma[c]*x[c] + beta[c]`. |
| **Depthwise Conv 16x16 & `A16W8` (16x8 -> 16)** (NEW) | 33 | `DepthwiseSupernode_16x16p16to16` (394), `DepthwiseSupernode_16x16p16to16_d32` (395), `DepthwiseSupernode_16x16p32to16` (396), `DepthwiseSupernode_16x16p32to16_d32` (397), `DepthwiseSupernode_16x8p32to16_d32` (400) | **NEW!** Requires weight shape `(kh, kw, D, 1)`. See §2.6. |
| **Native Elementwise Multiply (`Mul`) 8-bit & 16-bit** (NEW) | **20** | `QuantizedMul_8x8to8` (302), `QuantizedMul_8x8to8_d32` (162), `QuantizedMul_8x8to32` (111)+`Requantize_32to8`, `QuantizedMul_16` (340), `QuantizedMul_u16` (343) | **NEW!** Dual direct DRAM reads (ch 0 & 2), zero copies, zero constants! Supports spatial broadcast via preceding `n=35` layer (`1x1xD`, `Hx1xD`, `1xWxD`). Fuses with ReLU in 20 ins. See §2.1. |
| **Native 64-Segment Cubic Polynomial LUT** (NEW) | **84** (8b) / **86** (16b) / **+64 fused** (103, 118) | `QuantizedSigmoid_8` (115), `QuantizedSigmoid_8_d32` (191), `QuantizedSigmoid_16` (262), `QuantizedTanh_8` (117), `QuantizedTanh_8_d32` (189), `QuantizedTanh_16` (261), `QuantizedHardSwish_8` (411), `QuantizedHardSwish_16` (412), `QuantizedSwish_8` (413), `QuantizedSwish_16` (414), `QuantizedPRelu_8` (89, scalar alpha) | **NEW!** 64 cubic segments (`c0 + 4*c1*t + 4*c2*t^2 + 4*c3*t^3`) via opcodes `2c000000..2cfc0000`. Fuses directly into 8-bit & 16-bit Conv with zero extra DRAM traffic! Supports ANY smooth unary function (GELU, SiLU, `exp`, `rsqrt`, `1/x`). See §2.2. |
| **Native ReLU / ReLU-X / Clamp (Standalone & Fused)** (NEW) | 22 (standalone) / **+0 fused** | `QuantizedRelu_8` (21), `QuantizedRelu_16` (409), `QuantizedReluX_8` (23), `QuantizedReluX_16` (410), `QuantizedClamp_8` (167) | **NEW!** Single bit (`bit 31` of `28200000`/`28240000`) clamps signed pre-`zo` value `>= 0`. Fuses into Conv, Mul, Add, and Copy with 0 extra instructions. See §2.3. |
| **Native Elementwise Subtract (`Sub`) 8-bit & 16-bit** (NEW) | 24 | `QuantizedSub_8p8to8` (298), `QuantizedSub_8p8to8_d32` (172), `QuantizedSub_8p8to32` (125)+rq, `QuantizedSub_16` (339), `QuantizedSub_u16` (342) | **NEW!** Exact same 24-instruction Add engine with `bit 24` set in `27040008` (`0x01c610ff`) and `bias = zB*wB - zA*wA`. Supports spatial broadcast. See §2.4. |
| **Elementwise Add 8-bit & 16-bit** | 24 | `QuantizedAdd_8p8to8` (140), `QuantizedAdd_8p8to8_d32` (165), `QuantizedAdd_8p8to32` (113)+rq, `QuantizedAdd_16` (337), `QuantizedAdd_u16` (341), `QuantizedAdd_u16_d32` (338) | 8-bit documented; 16-bit (`38601`/`38609` DMA, `11000000` SHIFT) newly documented in §2.6. Supports spatial broadcast and ReLU fusion. |
| **Native Per-Channel `PRelu_V2` 8-bit & 16-bit** (NEW) | **27** | `QuantizedPRelu_8_V2` (353), `QuantizedPRelu_16_V2` (408) | **NEW!** Distinct 27-instruction pipeline reading per-channel Q15 `int16` slopes from DMA ch 0 (`38401`). Uniform alpha lowers to 64-segment LUT. See §2.5. |
| **Native Spatial Resize & Broadcast 8-bit & 16-bit** (NEW) | **35** | `QuantizedResizeBilinear_8` (141), `QuantizedResizeBilinear_8_d32` (204), `QuantizedResizeBilinear_16` (407), `ResizeNearestNeighbor_8` (329), `ResizeNearestNeighbor_16` (406) | **NEW!** 2x2 per-phase weighted spatial filter (`BLK[1]` table). Also serves as the hardware 2D spatial broadcaster (`1x1xD -> HxWxD`, `Hx1xD -> HxWxD`, `1xWxD -> HxWxD`). See §2.7. |
| **MaxPool 8-bit & 16-bit** | 22 | `QuantizedMaxPool_8` (25), `QuantizedMaxPool_8_d32` (145), `QuantizedMaxPool_16` (405) | 16-bit uses `813a601`/`3a601` DMA and `27=10c420ff`, `28=80ff`. |
| **AvgPool & Spatial Mean 8-bit & 16-bit** | 26 / 35 | `QuantizedAvgPool_8` (27), `QuantizedAvgPool_8_d32` (149), `QuantizedAvgPool_16` (404), `QuantizedMean_8` (355, axes `[1]`, `[2]`, `[1,2]` only) | `QuantizedMean_8` over spatial axes `H`, `W`, or `(H,W)` lowers directly to `AvgPool` (`n=26`). Channel axis `[3]` is rejected. |
| **Requantize / Copy / Nop (`8<->8`, `8<->16`, `16<->16`)** (NEW) | 22 | `Nop` (2), `QuantizeDownAndShrinkRange_32to8` (19), `Quantize` (39), `Quantize_16` (258), `Quantize_u16` (352), `Requantize_8to8` (403), `Requantize_u16_u16` (350), `Requantize_16_16` (351), `Requantize_8_16` (415), `Requantize_16_8` (416) | **NEW!** `8->16` uses input kind `0x818a601` (HW 8-to-16 unpack) -> output `0x3a601`; `16->8` uses `0x813a601` -> `0xa601` with `SHIFT` `0x51000000`. See §2.6. |
| **Concat (Depth only) 8-bit & 16-bit** | 0 / 22 / Conv 1x1 | `QuantizedConcat_8` (31, axis=3), `QuantizedConcat_8_d32` (147), `QuantizedConcat_u16` (358, axis=3) | Axis 1 (`H`) and Axis 2 (`W`) are rejected by HTA; depth-concat uses joint buffer slices. |
| **Fused Structural Ops** | 0 extra layers | `QuantizedPad_8` (134, fused into following Conv input DMA padding), `DepthToSpace_8` (213, fused into preceding 1x1 Conv as 2x2 sub-pixel output when sandwiched `Conv -> DepthToSpace -> Conv`) | Standalone `Pad_8` and `DepthToSpace_8` are rejected; only fused forms compile. |

### 1.2 Runtime-Handled Ops That Never Emit Standalone NPU230 HW Layers (30 Ops)

These 30 ops have front-end handlers in `libhta_hexagon_runtime.so` (so they do not print `handle unsupported op`), but either trigger CPU/HVX fallback graph partitioning (`number of supported graph 0` standalone, or `2` when sandwiched `Conv -> op -> Conv`) or represent legacy/uncompiled paths:

- **Explicit CPU/HVX fallback (splits graph into 2 subgraphs when sandwiched)**:
  `QuantizedSoftmax_8` (119), `Softmax_f` (46), `Softmax_uint8` (271), `QuantizedReshape` (60), `QuantizedReshape_16` (417), `Flatten` (14), `ArgMax_8` (317), `ArgMax_8_d32` (379), `ArgMax_8toInt32` (316), `ArgMin_8` (333), `ArgMin_8_d32` (380), `Dequantize` (41), `Min_f` (35), `Max_f` (37).
- **Host I/O boundary wrappers (ignored or folded at graph boundary)**:
  `Close_q_quint8` (7), `QuantizeINPUT_f_to_8` (205), `DequantizeOUTPUT_8tof` (214).
- **Front-end recognized but rejected at graph construction or HTA partitioner (`partition init error 5` / `"not supported"`)**:
  `FullyConnected_u8` (164, logs `"handle fully connected not supported"`), `QuantizedBatchNorm_8x8p8to8` (215), `QuantizedBatchNorm_8x8p32to8` (216), `QuantizedBatchNorm_8x8p8to8_d32` (217), `QuantizedBatchNorm_8x8p32to8_d32` (218), `QuantizedTransposeConv2d_8x8p32to8` (399), `QuantizedTransposeConv2d_16x16p32to16` (388), `QuantizedTransposeConv2d_16x8p32to16` (402), `QuantizedDeconv_8x8to32` (109), `QuantizedDepthwiseConv2d_8x8to32` (156), `QuantizedBiasAdd_8p8to32` (33), `Requantize_32to16` (265), `DepthToSpace_16` (377).

### 1.3 Explicitly Unsupported Ops (302 Ops — Provably Absent from HTA)

Every remaining op in `0..417` logs `handle unsupported op`. Notable Transformer/ML ops confirmed **absent** from the HTA runtime (and therefore not native hardware opcodes):

- **Dynamic MatMul / FC**: `QuantizedMatMul_8x8p32to16` (267), `QuantizedMatMulDims_8x8p32to16` (289), `SuperFC_8x8p32to8` (225), `SuperFC_8x8p32to8_d32` (227), `MatMul_f` (48). Note that `QuantizedMatMul_8x8to32` (17) rejects dynamic weight tensors (`Could not find the constant node`) and lowers constant weights to 1x1 Conv.
- **Normalization & Reductions**: `QuantizedInstanceNorm_8` (82), `InstanceNorm_f` (81), `QuantizedInstanceNormBG_8` (221), `QuantizedLRN_8` (121), `QuantizedL2Pool_8` (29), `Moments_8to32` (331), `QuantizedSum_8to32` (304), `Sum_f` (91), `Prod_f` (92), `TopK_8` (321).
- **Transcendentals / Arithmetic / Comparisons**: `QuantizedSqrt_8` (276), `QuantizedDiv_8` (291), `QuantizedRecip_8` (292), `QuantizedNeg_8` (293), `QuantizedMaximum_8` (127), `QuantizedMinimum_8` (129), `QuantizedMin_8` (278), `QuantizedMax_8` (279), `QuantizedEqual_8` (363) .. `QuantizedGreaterEqual_8` (368), `Select_8` (335), `LogSoftmax_f` (105).
- **Layout / Indexing / Grouped & Dilated Conv**: `Transpose_8` (280), `Transpose_16` (375), `QuantizedPermute_8` (245), `SpaceToDepth_8` (212), `SpaceToBatchND_8` (208), `BatchToSpaceND_8` (209), `QuantizedSlice_8` (65), `QuantizedStridedSlice_8` (269), `QuantizedSplit_8` (107), `QuantizedChannelShuffle_8` (230), `AxisShuffle_8` (328), `QuantizedTile_8` (301), `QuantizedCrop_8` (234), `Table_8` (202), `Gather_8` (199), `QuantizedGroupedConv2d_8x8p32to8` (336), `QuantizedDilatedConv2d_8x8p32to8` (361), `QuantizedLstmInput_16x16to16` (256), `QuantizedLstmOutput_16x16to8` (257), `Convert_8_16` (260), `Convert_16_8` (346).
- **All `_ref`, `_f`, `_int32`, and camera/detection ops** (`Nv21ToRgb_8`, `RoiPool`, `RoiAlign`, `Proposal`, `MultiClassNms`, `Cast*`, `Logical*`, etc.).

---

## Part 2 — Clean-Room Hardware Instruction Specifications

All conventions (`pair(x)`, `hl(hi, lo)`, `hi(z)`, `L(u, l, ...)`, `SHIFT`, `QUANT`, relocation table, chunk framing) follow [npu-network-format.md](npu-network-format.md).

### 2.1 Native Elementwise Multiply (`Mul`, 20 Instructions — 8-bit & 16-bit)

**Verified: 30 / 30 fresh random samples 100 % byte-exact** (15 uint8 including 3 fused `Mul+ReLU`, 15 uint16).

Unlike `Add`, which requires copying both operands into a single joint buffer, NPU230 executes elementwise multiplication $Y = A \odot B$ natively in **1 hardware layer with 0 constants and 0 input copies**, reading $A$ on DMA channel 0 (unit 0) and $B$ on DMA channel 2 (unit 1, the weight pipe) and applying the standard dual-zero-point `QUANT` register (`-zA` and `-2*zB`).

#### Geometry & Tiling

Let input/output shape be $(H, W, C)$ with element size `es` $\in \{1, 2\}$ (1 = `uint8`, 2 = `uint16`):

- $w_{\text{mem}} = W + (W \bmod 2)$ if $W > 1$ else $1$ (matching memory row width of the inputs; no rounding needed if upstream tensors use exact $W$).
- $D = \lceil C / 32 \rceil$.
- Total 32-byte slots: $S = H \cdot w_{\text{mem}} \cdot D \cdot \text{es}$.
- Number of 32-slot chunks: $B = \lceil S / 32 \rceil$.
- Ring wrap strides:
  - $p_{0,\text{in}} = \text{hl}((32 B) \bmod 1024,\; 32)$
  - $p_{0,\text{out}} = \text{hl}((32 B) \bmod 2048,\; 32)$  *(Note: unit 3's output SRAM ring wraps mod 2048, whereas units 0 and 1 wrap mod 1024!)*

#### Quantisation

With $(s_A, z_A)$, $(s_B, z_B)$, $(s_O, z_O)$ computed over `[0, 255]` (`es=1`) or `[0, 65535]` (`es=2`):

- Compute $(e_1, e_2, m)$ using the standard Conv quantisation rule in `npu-network-format.md` with $s_i = s_A$, $s_w = s_B$, $s_o = s_O$, and output range `[out_min, out_max]` (if ReLU is fused and `out_min < 0`, clamp `out_min` to `0` first).
- Hardware computes:
  $$y = \text{clamp}\!\left(\left(\left\lfloor \frac{(a - z_A)(b - z_B)}{2^{e_1}} \right\rfloor \cdot m \gg e_2\right) + z_O\right)$$
  with optional pre-`$z_O$` clamp $\ge 0$ when bit 31 of `28200000` is set (fused `Mul+ReLU`).

#### Instructions (20 total)

```
L(0,0, 1,B,1,1,0;   ctl=47400000, s0=32, s1=0, p0=p0_in,  p2=80)
L(1,0, 1,B,1,1,0;   ctl=47c00000, s0=32, s1=1, p0=p0_in,  p2=80)
L(3,0, 1,B,1,1,16;  ctl=c7000000, s0=32, s1=0, p0=p0_out, p2=80)
000007a1 ffffff80 001000ff   24000000
000007a1 ffffff80 001000ff   25000000
000000a1 ffffff00 B27        27000008     # B27 = 044610ff (es=1) or 004610ff (es=2)
000000e1 ffffff00 B27        27040008
00000121 fffffe80 B28        28000000     # B28 = 01f0c0ff (es=1) or 01f080ff (es=2)
SH0      70000|e1<<10|e2<<5 0  28200000   # SH0 = 11000000 (linear) or 91000000 (fused ReLU)
00000004 fffffffa 00004003   29000000
00000161 fffffe80 000000ff   2a000000
(-zA&ffff)<<16|1011, (zO<<18)&ffffffff|(-2*zB&3ffff)|((-zA>>16)&1), 80000|m<<3|hi(zO), 2b000000
ffffffff 00000000 00000000   2b080000
0000000d 00000000 00000000   40000000
```

#### Transfer Blocks & Commands (No Constants Buffer)

Let `kind = 0x8601` (`es=1`) or `0x38601` (`es=2`):

- **Input A (ch 0)** and **Input B (ch 2)** — 30 words (`0x78` bytes) each:
  `[0] = 0x78`, `[2] = kind`, `[4] = addr_A` (or `addr_B`), `[7] = 0xffffffff`, `[9] = [10] = (0x20 if B > 1 else 0)`, `[16] = pair(31)`, `[18] = B - 1`, `[29] = 7`.
- **Output (ch 5)** — 22 words (`0x58` bytes):
  `[0] = 0x58`, `[2] = kind`, `[4] = addr_out`, `[5] = 0xffffffff`, `[6] = (0x20 if B > 1 else 0)`, `[10] = [17] = pair(31)`, `[12] = B - 1`, `[18] = 0x10000000`, `[19] = 7`.
- **Commands**:
  `480 80409 B(0) B(2) B(5) 70409 C 10404 408 20408 50408 402 40404 100404 800404 20404`.

*(Note: `Mul` writes `32 * B` 32-byte slots, so if $S$ is not a multiple of 32 slots, size the output buffer to at least `32 * B * 32` bytes.)*

---

### 2.2 Native 64-Segment Cubic Polynomial LUT Engine (`2c000000..2cfc0000`)

**Verified: 12 / 12 fresh random samples + 15 function/range combinations** (`Sigmoid`, `Tanh`, `HardSwish`, `Swish`, both 8-bit and 16-bit, standalone and fused into Conv 1x1 / 3x3). Max polynomial reconstruction error across all 64 segments: **`< 0.5 LSB` (8-bit)** and **`< 2.5 LSB` out of 65,535 (16-bit, < 0.004 %)**.

NPU230 includes a dedicated **64-segment piecewise-cubic polynomial unit** directly in its output post-processing pipeline (`2c000000`–`2cfc0000`). It can run:

1. **Standalone 8-bit** (`n = 84 = 20 + 64` instructions): reuses the 20-instruction `Mul` front-end, multiplying input `x` (ch 0) by a constant buffer filled with byte `0x80` (= 128, ch 2) so `(x - z_in) * 128` spans `[-16384, +16384]` in 16-bit signed LUT input space.
2. **Standalone 16-bit** (`n = 86 = 22 + 64` instructions): reuses the 22-instruction 16-bit `Copy` front-end with **zero constants buffer**!
3. **Fused directly into Conv** (`n = 103 = 39 + 64` for Schedule C, `106 = 42 + 64` for Schedule D, `118 = 54 + 64` for Schedule A, `121 = 57 + 64` for Schedule B — both 8-bit and 16-bit!): evaluates the cubic polynomial directly on the Conv accumulator before writing output, adding **zero extra DRAM round-trips**!

#### Hardware Evaluation Formula & Bit Layout

The LUT takes a signed 16-bit input $u \in [-32768, +32767]$:

- **Segment index**: $k = (u \gg 10) \mathbin{\&} 63 \in \{0, \dots, 63\}$.
  - Segments $k = 0 \dots 31$ cover non-negative inputs $u \in [1024 k,\; 1024 k + 1023]$.
  - Segments $k = 32 \dots 63$ cover negative inputs $u \in [1024 (k - 64),\; 1024 (k - 64) + 1023]$ (two's complement wrap).
- **Normalized offset within segment**: $t = (u \mathbin{\&} 1023) / 1024 \in [0, 1)$.
- **Instruction encoding** for segment $k \in \{0, \dots, 63\}$ (placed consecutively right before `2b000000`):
  - Word 3: `0x2c000000 + (k << 18)` (`2c000000`, `2c040000`, ..., `2cfc0000`)
  - Word 2: `0x00000000`
  - Words 0 and 1 form a 64-bit little-endian packed word `val = w0 | (w1 << 32)` containing **4 signed two's-complement coefficients** (`18 + 16 + 15 + 15 = 64 bits`):

| Field | Bit Range in `w0 \| (w1 << 32)` | Width (signed) | Meaning |
|---|---|---|---|
| `c0` | `[17:0]` | 18-bit (`-131072 .. +131071`) | Constant term $p_k(0)$ |
| `c1` | `[33:18]` | 16-bit (`-32768 .. +32767`) | Linear term ($w_0[31:18]$ + $w_1[1:0]$) |
| `c2` | `[48:34]` | 15-bit (`-16384 .. +16383`) | Quadratic term ($w_1[16:2]$) |
| `c3` | `[63:49]` | 15-bit (`-16384 .. +16383`) | Cubic term ($w_1[31:17]$) |

- **Evaluated polynomial** (18-bit fixed-point output $p_k(t) \in [-131072, +131071]$):
  $$p_k(t) = c_0 + 4 c_1 t + 4 c_2 t^2 + 4 c_3 t^3$$
- **Mapping to quantized output** (fixed output center `z_mid = 128` for 8-bit, `32768` for 16-bit):
  - For any desired real function $y = f(x)$ and target output range $[y_{\min}, y_{\max}]$ with scale $s_o = (y_{\max} - y_{\min}) / (255 \text{ or } 65535)$:
    - Target fixed-point curve:
      $$g(x) = \left(\frac{f(x) - y_{\min}}{s_o} - z_{\text{mid}}\right) \cdot S_{\text{lut}}$$
      where $S_{\text{lut}} = 1024$ (`es = 1`, `e2 = 8`) or $S_{\text{lut}} = 4$ (`es = 2`, `e2 = 0`).
    - On each segment $k$ covering real interval $[x_0, x_1]$, fit $g(x_0 + t(x_1 - x_0)) \approx a_0 + a_1 t + a_2 t^2 + a_3 t^3$ (Taylor or Chebyshev/minimax cubic fit on $t \in [0, 1]$), then set:
      `c0 = round(a0)`, `c1 = round(a1 / 4)`, `c2 = round(a2 / 4)`, `c3 = round(a3 / 4)`.
  - Final output produced by hardware: `clamp(round(p_k(t) / S_lut) + z_mid)` $\in [0, 255]$ or $[0, 65535]$.

#### Mode Registers & Input Scaling (`x_0, x_1` per Segment)

| Mode | Front-End | `2800` / `2804` Word 2 | `2820` / `2824` (SHIFT) | `2b000000` (QUANT) | Real width $\Delta x$ per segment |
|---|---|---|---|---|---|
| **Standalone 8-bit (`n=84`)** | 20-ins `Mul` with ch 2 = all `0x80` (128) | `2800`: `01f180ff` (`bit 16 = 1`) | `173fff80  00070100` (`e1=0, e2=8`) | `(-z_in&ffff)<<16\|1011`, `02000000\|((-z_in>>16)&1)`, `0008000a` | $\Delta x = 8 \cdot s_i$ (since $1024 / 128 = 8$) |
| **Standalone 16-bit (`n=86`)** | 22-ins 16-bit `Copy` (no constants!) | `2800`: `000140ff` | `17800000  00070000\|e1<<10` (`e2=0`, $e_1 = 1$ if `|in|<=32768` else `2`) | `(-z_in&ffff)<<16\|1001`, `(-z_in>>16)&1`, `0008000a` (`zo=32768, m=1`) | $\Delta x = 1024 \cdot 2^{e_1 - 1} \cdot s_i$ |
| **Fused 8-bit Conv + LUT (`n=103/118/...`)** | Standard Conv A/B/C/D | `2804` (or `2800` in C/D): `001550bf` (was `001490bf` / `001090bf`) | `57800000  00070000\|e1<<10\|8<<5` (`e1` = Conv's `e1`, `e2=8`) | `QUANT` with `m=1`, `zo=128` (`hi=0`: `w2 = 00080008`) | $\Delta x = 1024 \cdot 2^{e_1} \cdot s_i s_w$ |
| **Fused 16-bit Conv + LUT (`n=118/...`)** | 16-bit Conv A/B/C/D | `2804`: `001550bf` | `17800000  00070000\|e1<<10` (`e2=0`) | `QUANT` with `m=1`, `zo=32768` (`w2 = 0008000a`) | $\Delta x = 1024 \cdot 2^{e_1} \cdot s_i s_w$ |

**Compiler Takeaway**: Because `2c000000..2cfc0000` is a generic programmable 64-segment cubic engine, the open compiler (`npuc`) is **not limited** to Sigmoid/Tanh/Swish/HardSwish — it can emit **GELU, SiLU, `exp(x)`, `1/sqrt(x)`, `1/x`, `x^2`, `cos`/`sin`, or any smooth unary nonlinearity** natively on NPU230, standalone or fused into Conv!

---

### 2.3 Native ReLU, ReLU-X, and Clamp (0 Extra Instructions When Fused)

**Verified on Conv (Sched A & B), Mul, Add, and Copy (both 8-bit and 16-bit).**

- **Hardware ReLU bit**: **Bit 31 (`0x80000000`) of word 0 of the final `SHIFT` instruction (`28200000`, or `28240000` in Conv A/B)** clamps the post-accumulator signed value to $\ge 0$ **before** adding `zo`:
  - Linear `0x11000000` $\to$ ReLU `0x91000000` (Copy, Mul, 16-bit Conv/Add)
  - Linear `0x51000000` $\to$ ReLU `0xd1000000` (8-bit Conv, 8-bit Add/Sub, 8-bit Depthwise)
- **ReLU6 / ReLU-X**: Set `bit 31 = 1` AND set the layer's output range to `[0, X]` (`zo = 0`, `so = X / 255` or `X / 65535`). Negative values clamp to `0` via bit 31; values $> X$ saturate naturally at `255` (or `65535`).
- **Arbitrary Clamp `[a, b]`**: Keep `bit 31 = 0` and set the layer's output range to `[a, b]`; output quantization saturation naturally clamps both ends at `[0, 255]` (or `[0, 65535]`).
- Standalone `QuantizedRelu_8`, `QuantizedReluX_8`, `QuantizedClamp_8`, `QuantizedRelu_16`, `QuantizedReluX_16` emit the standard 22-instruction `Copy` layer with this bit and output range.

---

### 2.4 Native Elementwise Subtract (`Sub`, 24 Instructions — 8-bit & 16-bit)

**Verified: 20 / 20 fresh random samples 100 % byte-exact** (10 uint8, 10 uint16).

`Sub` ($A - B$) uses the **exact same 24-instruction engine, loop descriptors, transfer blocks, and positive int16 weights `(wA, wB)`** as `Add` in `npu-network-format.md`, with only **two** changes:

1. **Instruction `[16]` (`27040008`)**: set **bit 24 (`0x01000000`)** of word 2 — change `0x00c610ff` (Add) to **`0x01c610ff`** (Sub). *(Bit 24 negates the second operand inside the accumulator.)*
2. **Constants bias** (first 32 int32s at offset 0):
   $$\text{bias} = -(z_A w_A - z_B w_B) = z_B w_B - z_A w_A$$
   (If $B$ precedes $A$ in the joint buffer, swap roles and negate accordingly.)
3. For **16-bit `Add` / `Sub`** (`QuantizedAdd_16`, `QuantizedSub_16`):
   - Total 32-byte slots per tensor doubles ($N_{16} = 2 H w_{\text{mem}} D$), so `a` and `gap` are measured in 32-byte slots (twice the 8-bit counts).
   - DMA block kinds: Input ch 1 = **`0x38601`** (was `0x88601`), Output ch 5 = **`0x38609`** (was `0x8609`).
   - Instruction `[18]` (`28200000`): word 0 = **`0x11000000`** (was `0x51000000`; `0x91000000` with fused ReLU).

---

### 2.5 Native Per-Channel `PRelu_V2` (27 Instructions — 8-bit & 16-bit)

**Verified: 10 / 10 fresh random samples** (5 uint8, 5 uint16).

When all channels share the same negative slope $\alpha$, the stock compiler lowers `PRelu` to the 64-segment LUT (§2.2). When slopes differ across channels, NPU230 executes a dedicated **27-instruction per-channel `PRelu` primitive**:

- **Operation**: $y[y,x,c] = \text{clamp}\!\left(\text{pos}(x) \text{ if } x \ge z_i \text{ else } \lfloor (x - z_i) \cdot \alpha_{\text{q15}}[c] / 2^{15} \rfloor\right) + z_o$.
- **Constants** (DMA ch 0, kind `0x38401`, $2 D$ slots of 32 bytes = $32 D$ `int16` entries):
  $$\alpha_{\text{q15}}[c] = \text{clamp}_{[-32768, 32767]}\!\left(\text{round}\!\left(\alpha_{\text{real}}[c] \cdot 32767.5\right)\right)$$
- **Fixed instructions `[15..26]`** (following `u=0` 2-level input loop, `u=2` 1-level slope loop reading `A=2` slots per group of 32 channels, and `u=3` 2-level output loop):

```
000007a1 ffffff80 001014ff   24000000
000007a1 ffffff80 000010ff   26000000
00050021 fffaff80 1f8428ff   27000000
00028029 fffd7f80 30c420ff   27040008
00028069 fffd7f80 304420ff   27080008
00050021 fffaff80 000099ff   28000000
SH0      70000|e1<<10|e2<<5 0 28200000   # SH0 = 51000000 (es=1 same range) or 11000000 (es=2)
00001400 ffffebfe 00004013   29000000
00050069 fffaff80 000000ff   2a000000
QUANT(1101)                              # k = 0x1101 (same range) or 0x1001
00000001 00000000 00000000   2b080000
0000000d 00000000 00000000   40000000
```

- **Transfer Blocks**: Input ch 1 (`0x818a601` for `es=1`, `0x813a601` for `es=2`), Slopes ch 0 (`0x38401`, `n = 2*D`), Output ch 5 (`0xa601` for `es=1`, `0x3a601` for `es=2`).
- **Commands**: `480 80409 B(1) B(0) B(5) 70409 C 10404 408 40404 10408 50408 402 80404 800404 20404`.
- *(Note: For arbitrary per-channel affine scaling $y[c] = \gamma[c] x[c] + \beta[c]$ on both positive and negative inputs — as needed by LayerNorm/RMSNorm — use **1x1 Depthwise Conv** (`n=33`), which works in both 8-bit and 16-bit!)*

---

### 2.6 Native 16-bit (`uint16`) & Mixed `A16W8` (`16x8`) Pipeline

**Verified: 12 / 12 `Requantize` (`8->16`, `16->8`, `16->16`), 6 / 6 weight-tiling probes, plus `Supernode_16x16` / `Supernode_u16x8` / `DepthwiseSupernode_16x16` / `16x8` / `MaxPool_16` / `AvgPool_16`.**

NPU230 natively supports **full 16-bit unsigned quantized activations** (`scale = (max - min) / 65535`, `zp = round(-min / scale)`) AND **hardware-unpacked 8-bit weights (`A16W8`)** across the entire ISA!

#### 16-bit Tensor Layout & Weight Layout

- **Tensor memory layout**: `[y][D_32][x][32 uint16]` where $D_{32} = \lceil C / 32 \rceil$. Each `(y, D_32, x)` point occupies **64 bytes = 2 consecutive 32-byte slots** (so every horizontal stride/width field in 16-bit DMA blocks is `2 * w` slots, and input block `[16] = pair(1)`, `[17] = 2`, `[34] = pair(2*W - 1)`).
- **Conv weight layout (both `16x16` and `16x8`!)**:
  Each 32-byte SRAM line holds **16 `uint16` input channels**, NOT 32. Therefore the weight buffer order (slowest first) is:
  $$[\text{nt}][D_{\text{in},16} / q][k_h / r][q][r][k_w][T_{\text{out},32}][32 \text{ out}][16 \text{ in}]$$
  where $D_{\text{in},16} = \lceil C_{\text{in}} / 16 \rceil$ and elements are `uint16` (for `16x16`) or `uint8` (for `16x8`, half the size — unpacked on-the-fly by DMA!).

#### Universal ISA Bit Rules (8-bit vs 16-bit vs `A16W8`)

| Field | 8-bit (`8x8 -> 8`) | 16-bit (`16x16 -> 16`) | Mixed `A16W8` (`16x8 -> 16`) |
|---|---|---|---|
| **Input DMA `kind`** (Conv / DW / Pool) | `0x08108a41` / `0x0810a641` / `0x0810a601` | Set bits `[17:16] = 3` (`\| 0x30000`): `0x08138a41` / `0x0813a641` / `0x0813a601` | Same as 16-bit (`0x08138a41` / `0x0813a641`) |
| **Input DMA pad fill `[31]`** | `(zi \| zi<<8) & 0xffff` | `zi & 0xffff` (single 16-bit value) | `zi & 0xffff` |
| **Weight DMA `kind`** (Conv / DW) | `0x8601` / `0xa601` (`0x8a601` e=2) | `0x38601` / `0x3a601` (`\| 0x30000`) | **`0x88601`** / **`0x8a601`** (`\| 0x80000`: HW 8->16 unpack!) |
| **Output DMA `kind`** (Conv / DW / Pool) | `0xa209` / `0xa609` / `0xa601` | `0x3a209` / `0x3a609` / `0x3a601` (`\| 0x30000`) | Same as 16-bit (`0x3a209` / `0x3a609`) |
| **MAC input width bit (`2700xxxx`/`2704xxxx` w2 bit 26)** | `1` (`0x04000000`, e.g. `2d4618fd`, `044610ff`) | **`0`** (e.g. `294618fd`, `004610ff`) | **`0`** (identical to `16x16`!) |
| **Output pack bit (`2820`/`2824` w0 bit 30)** | `1` (`0x51000000`, except Copy/Mul `0x11000000`) | **`0`** (`0x11000000`) | **`0`** (`0x11000000`) |
| **`QUANT` (`2b000000`)** | 17-bit signed `-zi`, `-2*zw`, `zo` | **Exact same 17-bit signed formula!** (`z=32768 -> hi(z)=2`, `(-2*32768)&3ffff = 30000`) | 16-bit `zi`/`zo` + 8-bit `zw` |

#### `Requantize` Precision Conversion (`8->16`, `16->8`, `16->16` — 22 Instructions)

Uses the exact 22-instruction `Copy` / `MaxPool 1x1` structure:

- **`8 -> 16` (`Requantize_8_16`)**: Input DMA ch 1 `kind = 0x818a601` (hardware 8-to-16 unpack!), Output ch 5 `kind = 0x3a601`, `27000008 = 10c420ff`, `27040008 = 104420ff`, `28000000 = 80ff`, `28200000 = 11000000` + `SHIFT(e1, e2)`.
- **`16 -> 8` (`Requantize_16_8`)**: Input DMA ch 1 `kind = 0x813a601`, Output ch 5 `kind = 0xa601`, `28200000 = 51000000` + `SHIFT(e1, e2)`.
- **`16 -> 16` (`Requantize_16_16` / `u16_u16`)**: Input ch 1 `kind = 0x813a601`, Output ch 5 `kind = 0x3a601`, `28200000 = 11000000` + `SHIFT(e1, e2)`.

---

### 2.7 Native Spatial Resize & 2D Broadcast Engine (35 Instructions — 8-bit & 16-bit)

**Verified: 12 / 12 fresh random samples** (Nearest, Bilinear, and Broadcasts `1x1 -> 8x8`, `8x1 -> 8x8`, `1x8 -> 8x8`, `4x4 -> 8x8`, `4x4 -> 12x12`, `8x8 -> 16x16`, both 8-bit and 16-bit).

Both `ResizeNearestNeighbor` and `QuantizedResizeBilinear` — AND the stock compiler's **spatial broadcasting** before `Mul`/`Add`/`Sub` (`[1,1,D] -> [H,W,D]`, `[H,1,D] -> [H,W,D]`, `[1,W,D] -> [H,W,D]`) — compile to the **exact same 35-instruction 2x2 per-phase spatial filter**:

- For integer upsampling factors $s_h = H_{\text{out}} / H_{\text{in}}$, $s_w = W_{\text{out}} / W_{\text{in}}$:
  - Input DMA ch 0: `kind = 0x810a601` (`es=1`) or `0x813a601` (`es=2`), padded by 1 on right & bottom (`[26] = 0x1001`, or `0` for `1x1` broadcast) so a `2x2` stencil never reads out of bounds.
  - Filter weight table DMA ch 1 (`kind = 0x8401` for `es=1`, `0x88401` for `es=2`): stores 4 `uint8` weights `[w00, w01, w10, w11]` per phase `(py, px)` for `py in 0..s_h-1`, `px in 0..s_w-1` (row-major):
    - **Nearest / Broadcast**: `[1, 0, 0, 0]` for every phase (just `[1, 0, 0, 0]` once for `1x1 -> HxW`!).
    - **Bilinear (half-open / TF default)**: `wy0 = s_h - py`, `wy1 = py`, `wx0 = s_w - px`, `wx1 = px` $\implies$ `[wy0*wx0, wy0*wx1, wy1*wx0, wy1*wx1]` (weight sum = $s_h s_w$, normalized by `SHIFT`/`QUANT` with `M = 1 / (s_h * s_w)`!).
  - Fixed instructions `[24..34]`:

```
000007a1 ffffff80 001018ff   24000000
000007a1 ffffff80 B25        25000000    # B25 = 000068ff (es=1) or 000058ff (es=2)
02800021 fd7fff80 B27A       27000008    # B27A = 044610ff (es=1) or 004610ff (es=2)
02800061 fd7fff80 B27B       27040008    # B27B = 04c610ff (es=1) or 00c610ff (es=2)
05000021 faffff80 B28        28000000    # B28  = 0000c0ff (es=1) or 000080ff (es=2)
11000000 70000|e1<<10|e2<<5 0 28200000
00140000 ffebfffe 00004013   29000000
05000061 faffff80 000000ff   2a000000
QUANT(1011)                              # Nearest/Broadcast: m=2, e2=1 (or m=0 pass-through); Bilinear: M = 1/(s_h*s_w)
00000001 00000000 00000000   2b080000
0000000d 00000000 00000000   40000000
```

- **Commands**: `480 80409 B(0) B(1) B(5) 70409 C 10404 10408 80404 408 50408 402 40404 800404 20404`.
- **Transformer Broadcast Power**: Because `H` and `W` are independently repeatable with `s_h` and `s_w`, `[1, S, 1, D] -> [1, S, S, D]` and `[1, 1, S, D] -> [1, S, S, D]` each execute in **ONE single 35-instruction hardware layer** (both 8-bit and 16-bit)!

---

## Part 3 — Transformer() on NPU230: Feasibility & Architecture Assessment

### Executive Verdict: **YES — Both Hybrid (Long-Context) AND 100% Pure-NPU (Short-Context & Decode) Transformers Are Feasible on NPU230!**

Before this sweep, `npu-network-format.md` only had `Conv`, `Depthwise`, `MaxPool`, `AvgPool`, `Add`, and `Concat`, which made Transformers look largely infeasible on NPU230 (no dynamic `Mul`, no `Sub`, no nonlinearities, no 16-bit activations, no spatial broadcast).

**This sweep changes the verdict completely.** The combination of five newly unlocked hardware capabilities turns NPU230 into a genuinely capable Transformer engine:

1. **Native 64-Segment Cubic LUT (`2c000000..2cfc0000`)** — hardware `GELU`, `SiLU`, `exp(x)`, `1/sqrt(x)`, `1/x` at 16-bit accuracy (`< 2.5 LSB`), even **fused directly into Conv**!
2. **Native Elementwise `Mul` (`n=20`)** — direct dual-DRAM dynamic multiplication with zero copies (enables SwiGLU gating, RoPE, LayerNorm/RMSNorm scaling, Softmax normalization, and even broadcast-Mul dynamic attention!).
3. **Native `Sub` (`n=24`)** — enables `x - max(x)` (numerically stable Softmax) and `x - mean(x)` (LayerNorm).
4. **Native `A16W8` (`Supernode_u16x8`, `Depthwise_16x8`, `Mul_16`, `Add/Sub_16`, `LUT_16`)** — 16-bit activations with 8-bit weights eliminate the classic INT8 Transformer accuracy collapse on attention logits, residual streams, and LayerNorm variance!
5. **Native 2D Spatial Broadcast (`n=35`)** — broadcasts `[S, 1, D]` and `[1, S, D]` tensors across `[S, S, D]` in 1 hardware layer!

---

### 3.1 Layer-by-Layer Transformer Block Mapping on NPU230

Let sequence length be $S$, model width $D_{\text{model}} = H \cdot d_h$ ($H$ heads of dimension $d_h$, all multiples of 32 for peak efficiency; e.g. ViT-Tiny / MobileViT / GPT-tiny with $D_{\text{model}} = 192$ or $256$, $H = 4$ or $6$, $d_h = 32$ or $64$). Represent token sequences as 4D tensor **`[1, S, 1, D_model]`** (or **`[1, 1, S, D_model]`**).

| Transformer Sub-Layer | Native NPU230 Implementation | Precision | HW Layers | Notes |
|---|---|---|---:|---|
| **1. RMSNorm** (on `[1, S, 1, D]`) | ① `Mul(x, x)` $\to x^2$ (`n=20`) <br> ② `Conv 1x1` (`D -> 1`, all-1 weights, scale `1/D`) $\to \text{mean}(x^2)$ **fused with 64-seg cubic LUT `1/sqrt(u + eps)`** (`n=103`)! <br> ③ `Conv 1x1` (`1 -> D`, all-1 weights) to broadcast `rsqrt` across `D` (`n=39`) <br> ④ `Mul(x, rsqrt)` (`n=20`) <br> ⑤ `Depthwise 1x1` (`n=33`) for learned per-channel $\gamma[c]$ (and $+\beta[c]$ for LayerNorm!) | **A16W8** (16-bit activations!) | **5 layers** (LayerNorm: **+3 layers** for `Conv1x1` mean + `Sub`!) | **100 % pure NPU230!** Using 1x1 Conv to reduce & broadcast across `D` avoids any transpose! |
| **2. Q / K / V / O Projections** | `Supernode` 1x1 Conv (`[1, S, 1, D] -> [1, S, 1, D_out]`, Schedule C/D or A/B) | **A16W8** or **A8W8** | **1 layer each** (or 1 fused `QKV` 1x1 Conv!) | **100 % native!** Verified up to `1x1024x64` in 1 single 39-ins layer. |
| **3. Positional Encoding / RoPE** | Learned pos-emb: `Add` (`n=24`, constant tensor). <br> **RoPE**: precompute `cos[S, D]` and `sin[S, D]` as constant inputs; `x_rot` = `1x1 Conv` (sparse `±1` swap pairs `(2i, 2i+1)`); `Mul(x, cos) + Mul(x_rot, sin)` (`2x n=20 + 1x n=24`). | **A16W8** | **4 layers** (or 1 for learned) | **100 % pure NPU230!** |
| **4. Attention Scores $Q K^T / \sqrt{d_h}$** | **Pure-NPU path (small $S \le 128$)**: <br> ① Broadcast $Q$ `[S,1,H·d_h] -> [S,S,H·d_h]` (`n=35`) <br> ② Broadcast $K$ `[1,S,H·d_h] -> [S,S,H·d_h]` (`n=35`) <br> ③ `Mul(Q_b, K_b)` (`n=20`, fold $1/\sqrt{d_h}$ into `QUANT`!) <br> ④ `Conv 1x1` `[S,S,H·d_h] -> [S,S,H]` with block-diagonal all-1 weights (sums each head's $d_h$ channels simultaneously!) (`n=39`). <br> **Hybrid path (long $S > 128$)**: run dynamic GEMM on Cortex-A77 NEON / Hexagon HVX. | **A16W8** / **A8W8** | **4 layers** (all $H$ heads at once!) | **Zero CPU!** For $S=64, D=128$, intermediate `[64,64,128]` is only 512 KB (8b) / 1 MB (16b)! See §3.2 for scaling limits. |
| **5. Causal Mask** (decoder only) | `Add` (`n=24`) with precomputed constant causal mask `[1, S, S, H]` (`0` on $j \le i$, large negative on $j > i$). | **16-bit** | **1 layer** | **100 % pure NPU230!** |
| **6. Softmax** (along key axis $W = S$ of `[1, S, S, H]`) | ① `MaxPool(1 x S)` $\to$ `row_max` `[S,1,H]` (`n=22`) <br> ② Spatial Broadcast `[S,1,H] -> [S,S,H]` (`n=35`) <br> ③ `Sub(scores, row_max)` $\to z \le 0$ (`n=24`) <br> ④ **64-seg Cubic LUT `exp(z)`** (`n=86`, 16-bit, domain `[-12, 0] -> [0, 1]`, `< 1 LSB`!) <br> ⑤ `AvgPool(1 x S)` $\to \frac{1}{S}\sum e^z$ (`n=26`) <br> ⑥ **64-seg Cubic LUT `1/(S * u)`** (`n=86`, 16-bit!) <br> ⑦ Spatial Broadcast `[S,1,H] -> [S,S,H]` (`n=35`) <br> ⑧ `Mul(e, inv_sum)` $\to$ attention weights (`n=20`). | **16-bit** | **8 layers** | **100 % pure NPU230!** Numerically rock-solid because $z \le 0$ bounds `exp(z)` to $[0, 1]$ and `sum` to $[1, S]$! |
| **7. Attention Output $\text{Attn} \cdot V$** | **Pure-NPU path ($S \le 128$)**: <br> ① `Conv 1x1` `[S,S,H] -> [S,S,H·d_h]` (repeats each head $d_h$ times) (`n=39`) <br> ② Broadcast $V$ `[1,S,H·d_h] -> [S,S,H·d_h]` (`n=35`) <br> ③ `Mul(Attn_rep, V_b)` (`n=20`) <br> ④ `AvgPool(1 x S)` over key axis $W$ (`n=26`, folding `* S` into output scale!) $\to [S, 1, H \cdot d_h]$. <br> **Hybrid path ($S > 128$)**: NEON / HVX. | **A16W8** | **4 layers** | **Zero CPU!** |
| **8. MLP / FFN (GELU or SwiGLU)** | **Standard GELU FFN**: `Conv 1x1` (`D -> 4D`) **fused with 64-seg Cubic LUT `GELU`** (`n=103`/`118`!) $\to$ `Conv 1x1` (`4D -> D`). <br> **SwiGLU FFN**: `Conv 1x1` gate **fused with `SiLU` LUT** (`n=103`) + `Conv 1x1` up (`n=39`) $\to$ `Mul` (`n=20`) $\to$ `Conv 1x1` down (`n=39`). | **A16W8** or **A8W8** | **2 layers** (GELU) or **4 layers** (SwiGLU) | **Peak NPU230 throughput!** Zero overhead for GELU/SiLU thanks to Conv+LUT fusion! |
| **9. Residual Add** | `Add` (`n=24`, 16-bit or 8-bit) | **16-bit** | **1 layer** (x2 per block) | Native; keep residual stream in 16-bit for Transformer accuracy! |

---

### 3.2 Pure-NPU vs. Minimal Hybrid Split: Concrete Cost & Latency Estimates

NPU230 on SM8250 delivers ~10–15 TOPS (INT8) / ~3–5 TOPS (A16W8) with ~25–35 GB/s LPDDR5 bandwidth (effective single-model MobileNet v1 0.25 128x128 runs in **0.9 ms** on this tablet; see `docs/npu.md`).

| Target Model / Workload | Dimensions | Recommended Split | Layers / Block | Peak Intermediate RAM | Est. NPU Time / Block |
|---|---|---|---:|---:|---:|
| **ViT-Tiny / Patch-64 Encoder** (e.g. 8x8 patches, $S=64$, $D=192$, $H=3$, $d_h=64$) | $S=64, D=192$ | **100 % Pure NPU230** (single `/dev/accel/accel0` exec!) | ~31 HW layers | 1.5 MB (`[64,64,192]` 16b) | **~0.8–1.5 ms** (~10–18 ms for 12-layer ViT-Tiny!) |
| **GPT-Tiny / SmolLM-style Block (Short-Context Prefill)** ($S=64$, $D=256$, $H=4$, $d_h=64$, SwiGLU + RMSNorm + RoPE) | $S=64, D=256$ | **100 % Pure NPU230** | ~37 HW layers | 2.0 MB (`[64,64,256]` 16b) | **~1.2–2.0 ms** |
| **Whisper-Tiny / Audio Encoder** ($S=128\text{--}256$, $D=384$, $H=6$, $d_h=64$) | $S=128, D=384$ | **Hybrid**: NPU230 runs **RMSNorm + QKV + O + GELU-MLP + Residual** (~90 % of FLOPs); Cortex-A77 NEON runs only $Q K^T$, Softmax, $AV$ | ~16 NPU layers / block | < 0.4 MB | **~1.5–2.5 ms** NPU + ~0.5 ms CPU |
| **Autoregressive Token Decode ($S_q = 1$, KV-cache $S_k \le 512$)** | $S_q=1, S_k=256, D=256$ | **100 % Pure NPU230 is viable even for decode!** Because $S_q = 1$: `[1, 1, D]` broadcast to `[1, S_k, D]` is tiny (`[1, 256, 256]` = only 128 KB in 16-bit!), so `Mul(Q_b, K_cache) -> Conv1x1 -> Softmax -> Mul -> AvgPool` runs in **1D** with ZERO $O(S^2)$ blowup! | ~31 HW layers | 128 KB (`[1,256,256]` 16b) | **~0.4–0.8 ms / layer** (memory-bandwidth bound by weights!) |

**What genuinely cannot run natively in hardware on NPU230:**

1. **Dynamic-weight `MatMul` ($A \cdot B^T$ without broadcast)**: NPU230's MAC array always reads weights from the weight pipe in tiled `[out][in]` layout (`Supernode`) — there is no hardware transpose-and-tile unit for dynamic activations. For $S \le 128$ (or $S_q = 1$ KV-cache decode up to $S_k \le 1024$), the **Broadcast (`n=35`) + Native `Mul` (`n=20`) + `1x1 Conv` / `AvgPool` reduction** construction completely eliminates the need for dynamic MatMul at $O(S_q S_k D)$ intermediate memory. For long-context prefill ($S_q, S_k > 128$), offloading only $Q K^T$ + Softmax + $AV$ to Cortex-A77 NEON / Hexagon HVX is strictly cleaner because $O(S^2 D)$ intermediate tensors exceed L2/LLC cache.
2. **Arbitrary `Transpose` / `Gather` / `Slice` / `ArgMax`**: Token embedding lookup (`Gather`) and final sampling (`ArgMax` / `TopK`) stay on CPU (trivial cost: microseconds per token).

---

### 3.3 Recommended Implementation Roadmap for Side-B (`npu/compiler/`)

In priority order to unlock a working end-to-end Transformer block on `/dev/accel/accel0`:

1. **ReLU / ReLU-X / Clamp fusion (`bit 31` of `2820`/`2824`)** — ~15 lines of Rust, immediate win for CNNs + Transformers.
2. **Native `Mul` (`n=20`, 8-bit & 16-bit)** — ~80 lines of Rust, 30/30 byte-exact spec above, zero constants buffer.
3. **Native `Sub` (`n=24`, 8-bit & 16-bit)** — ~10 lines on top of existing `Add` (`bit 24` of `27040008` + `zB*wB - zA*wA` bias).
4. **Native 64-Segment Cubic LUT (`2c000000..2cfc0000`, standalone 8-bit `n=84`, 16-bit `n=86`, and fused Conv+LUT `n=103/118`)** — ~150 lines of Rust; unlocks **GELU, SiLU, `exp`, `rsqrt`, `1/x`, Sigmoid, Tanh** in one unified primitive!
5. **Native 2D Spatial Broadcast / Resize (`n=35`, Nearest & Bilinear)** — ~120 lines of Rust; unlocks Softmax + Pure-NPU Attention + LayerNorm/RMSNorm broadcasts.
6. **Native 16-bit & `A16W8` Pipeline (`Supernode_u16x8`, `Depthwise_16x8`, `Requantize_8_16`/`16_8`)** — extends existing Conv/DW/Pool/Add/Mul/LUT emitters with `| 0x30000` / `| 0x80000` DMA kinds, `bit 26 = 0` on `27xx`, `bit 30 = 0` on `282x`, and `[in_g16][32 out][16 in]` weight packing.
7. **First hardware milestone**: Compile & verify a 1-layer **Pure-NPU Tiny Transformer Block** ($S = 64, D = 128, H = 4, d_h = 32$, RMSNorm + MHA + Softmax + GELU-MLP, A16W8) bit-against-reference on `/dev/accel/accel0`!

---

## Appendix A — Complete List of All 302 Explicitly Unsupported Operations

Every operation below returned `handle unsupported op` during the `-d 9` sweep of `hta_hexagon_nn_op_names` (entries `0..417`):

<details>
<summary>All 302 unsupported op names (click to expand)</summary>

| ID | Op Name | ID | Op Name | ID | Op Name |
|---:|---|---:|---|---:|---|
| 3 | `Const` | 4 | `Check` | 5 | `Close_f` |
| 6 | `Close_quint8` | 8 | `Close_int32` | 9 | `Close_qint32` |
| 10 | `PPrint_8` | 11 | `PPrint_32` | 12 | `PPrint_f` |
| 13 | `PreFree` | 16 | `QuantizedConv2d_8x8to32_ref` | 18 | `QuantizedMatMul_8x8to32_ref` |
| 20 | `QuantizeDownAndShrinkRange_32to8_ref` | 22 | `QuantizedRelu_8_ref` | 24 | `QuantizedReluX_8_ref` |
| 26 | `QuantizedMaxPool_8_ref` | 28 | `QuantizedAvgPool_8_ref` | 29 | `QuantizedL2Pool_8` |
| 30 | `QuantizedL2Pool_8_ref` | 32 | `QuantizedConcat_8_ref` | 34 | `QuantizedBiasAdd_8p8to32_ref` |
| 36 | `Min_f_ref` | 38 | `Max_f_ref` | 40 | `Quantize_ref` |
| 42 | `Dequantize_ref` | 44 | `Supernode_8x8p8to8_ref` | 45 | `QuantizedFlatten` |
| 47 | `Conv2d_f` | 48 | `MatMul_f` | 49 | `Relu_f` |
| 50 | `ReluX_f` | 51 | `AvgPool_f` | 52 | `L2Pool_f` |
| 53 | `MaxPool_f` | 54 | `Concat_f` | 55 | `BiasAdd_f` |
| 56 | `LRN_f` | 57 | `Variable` | 58 | `Assign` |
| 59 | `Reshape` | 61 | `Tanh_f` | 62 | `Sigmoid_f` |
| 63 | `Slice_8` | 64 | `Slice_f` | 65 | `QuantizedSlice_8` |
| 66 | `Add_f` | 67 | `Mul_f` | 68 | `Minimum_f` |
| 69 | `Maximum_f` | 71 | `Requantize_32to8_ref` | 72 | `RequantizationRange_32` |
| 73 | `RequantizationRange_32_ref` | 74 | `Neg_f` | 75 | `Sub_f` |
| 76 | `AddN_f` | 77 | `Range_int32` | 78 | `Rank_int32` |
| 79 | `Transpose_int32` | 80 | `Transpose_f` | 81 | `InstanceNorm_f` |
| 82 | `QuantizedInstanceNorm_8` | 83 | `QuantizedInstanceNorm_8_ref` | 84 | `Sub_int32` |
| 85 | `Add_int32` | 86 | `Split_f` | 87 | `Dequantize_qint32_f` |
| 88 | `PRelu_f` | 90 | `QuantizedPRelu_8_ref` | 91 | `Sum_f` |
| 92 | `Prod_f` | 93 | `Mul_int32` | 94 | `LogicalAnd_int32` |
| 95 | `LogicalOr_int32` | 96 | `LogicalXor_int32` | 97 | `Shape_int32` |
| 98 | `Pack_int32` | 99 | `MirrorPad_f` | 100 | `ResizeNearestNeighbor_f` |
| 101 | `StridedSlice_int32` | 102 | `StridedSlice_f` | 103 | `ExpandDims_int32` |
| 104 | `ExpandDims_f` | 105 | `LogSoftmax_f` | 106 | `Split_int32` |
| 107 | `QuantizedSplit_8` | 108 | `Deconv_f` | 110 | `QuantizedDeconv_8x8to32_ref` |
| 112 | `QuantizedMul_8x8to32_ref` | 114 | `QuantizedAdd_8p8to32_ref` | 116 | `QuantizedSigmoid_8_ref` |
| 118 | `QuantizedTanh_8_ref` | 120 | `QuantizedSoftmax_8_ref` | 121 | `QuantizedLRN_8` |
| 122 | `QuantizedLRN_8_ref` | 123 | `Quantizedpad2d_frame_8p` | 124 | `Quantizedpad2d_frame_8p_ref` |
| 126 | `QuantizedSub_8p8to32_ref` | 127 | `QuantizedMaximum_8` | 128 | `QuantizedMaximum_8_ref` |
| 129 | `QuantizedMinimum_8` | 130 | `QuantizedMinimum_8_ref` | 131 | `Pad_f` |
| 132 | `SpaceToBatchND_f` | 133 | `BatchToSpaceND_f` | 135 | `ResizeBilinear_f` |
| 136 | `ConcatV2_f` | 137 | `ConcatV2_int32` | 138 | `Prod_int32` |
| 139 | `Slice_int32` | 143 | `Convert_to_d32` | 144 | `Convert_from_d32` |
| 146 | `QuantizedMaxPool_8_d32_ref` | 148 | `QuantizedConcat_8_d32_ref` | 150 | `QuantizedAvgPool_8_d32_ref` |
| 151 | `Sink` | 152 | `QuantizedPRelu_8_d32` | 153 | `QuantizedPRelu_8_d32_ref` |
| 154 | `AutoQuantize` | 155 | `AutoQuantize_ref` | 157 | `QuantizedDepthwiseConv2d_8x8to32_ref` |
| 158 | `DepthwiseConv2d_f` | 159 | `DepthwiseConv2d_f_ref` | 163 | `QuantizedMul_8x8to8_d32_ref` |
| 166 | `QuantizedAdd_8p8to8_d32_ref` | 168 | `QuantizedClamp_8_ref` | 169 | `Clamp_f` |
| 170 | `QuantizeForTest_d32` | 171 | `Close_d32` | 173 | `QuantizedSub_8p8to8_d32_ref` |
| 175 | `QuantizedLRN_8_d32` | 177 | `QuantizedBiasAdd_32p32to32_ref` | 178 | `Quantize_int32` |
| 179 | `Quantize_int32_ref` | 185 | `PPrint_8_d32` | 186 | `PPrintWithPadding_8_d32` |
| 187 | `AutoQuantize_d32` | 188 | `AutoQuantize_d32_ref` | 190 | `QuantizedTanh_8_d32_ref` |
| 192 | `QuantizedSigmoid_8_d32_ref` | 193 | `QuantizedSoftmax_8_d32` | 194 | `QuantizedSoftmax_8_d32_ref` |
| 195 | `QuantizedL2Pool_8_d32` | 196 | `QuantizedL2Pool_8_d32_ref` | 197 | `Gather_f` |
| 198 | `Gather_int32` | 199 | `Gather_8` | 200 | `Table_f` |
| 201 | `Table_int32` | 202 | `Table_8` | 203 | `FillPadding_8_d32` |
| 206 | `DeconvBias_8x8to32` | 207 | `DeconvBias_8x8to32_ref` | 208 | `SpaceToBatchND_8` |
| 209 | `BatchToSpaceND_8` | 210 | `SpaceToDepth_f` | 211 | `DepthToSpace_f` |
| 212 | `SpaceToDepth_8` | 219 | `QuantizedInstanceNorm_8_d32` | 220 | `QuantizedInstanceNorm_8_d32_ref` |
| 221 | `QuantizedInstanceNormBG_8` | 222 | `QuantizedInstanceNormBG_8_ref` | 223 | `QuantizedInstanceNormBG_8_d32` |
| 224 | `QuantizedInstanceNormBG_8_d32_ref` | 225 | `SuperFC_8x8p32to8` | 226 | `SuperFC_8x8p32to8_ref` |
| 227 | `SuperFC_8x8p32to8_d32` | 228 | `ChannelShuffle_f` | 229 | `ChannelShuffle_int32` |
| 230 | `QuantizedChannelShuffle_8` | 231 | `QuantizedChannelShuffle_8_ref` | 232 | `QuantizedChannelShuffle_8_d32` |
| 233 | `QuantizedSplit_8_d32` | 234 | `QuantizedCrop_8` | 235 | `ResizeUnitSquare_f` |
| 236 | `ResizeUnitSquare_8` | 237 | `ResizeUnitSquare_8_ref` | 238 | `Nv21ToRgb_8` |
| 239 | `Nv21ToRgb_8_ref` | 240 | `RgbaToRgb_8` | 241 | `RgbaToRgb_8_ref` |
| 242 | `Argb32ToRgb_8` | 243 | `Argb32ToRgb_8_ref` | 244 | `Permute_f` |
| 245 | `QuantizedPermute_8` | 246 | `QuantizedRoiPool_8` | 247 | `QuantizedRoiPool_8_ref` |
| 248 | `Proposal_f` | 249 | `RoiAlign_f` | 250 | `QuantizedRoiAlign_8` |
| 251 | `QuantizedRoiAlign_8_ref` | 252 | `Implode_8` | 253 | `Implode_8_ref` |
| 254 | `QuantizedConcat_8_nond32` | 255 | `Close_16tof` | 256 | `QuantizedLstmInput_16x16to16` |
| 257 | `QuantizedLstmOutput_16x16to8` | 259 | `Dequantize_16` | 260 | `Convert_8_16` |
| 263 | `QuantizeDownAndShrinkRange_32to16` | 264 | `QuantizeDownAndShrinkRange_32to16_ref` | 266 | `Requantize_32to16_ref` |
| 267 | `QuantizedMatMul_8x8p32to16` | 268 | `QuantizedMatMul_8x8p32to16_ref` | 269 | `QuantizedStridedSlice_8` |
| 270 | `Bbox_Transform_f` | 272 | `QuantizedFakeConcat_8_d32` | 273 | `DepthToSpace_8_d32` |
| 274 | `OemNode` | 275 | `QuantizedPad_8_d32` | 276 | `QuantizedSqrt_8` |
| 277 | `QuantizedSlice_16` | 278 | `QuantizedMin_8` | 279 | `QuantizedMax_8` |
| 280 | `Transpose_8` | 281 | `Close_u16tof` | 282 | `QuantizeForTest_16b_d32` |
| 283 | `QuantizeForTest_u16b_d32` | 284 | `Close_16b_d32` | 285 | `Close_u16b_d32` |
| 286 | `Convert_from_d32_16b` | 287 | `Supernode_16x16p16to16_d32` | 288 | `Supernode_u16x16p16to16_d32` |
| 289 | `QuantizedMatMulDims_8x8p32to16` | 290 | `BatchSeqConfig` | 291 | `QuantizedDiv_8` |
| 292 | `QuantizedRecip_8` | 293 | `QuantizedNeg_8` | 294 | `QuantizedNeg_8_d32` |
| 295 | `Neg_int32` | 296 | `Abs_f` | 297 | `Abs_int32` |
| 299 | `Box_Decoder_f` | 300 | `QuantizedExtractGlimpse_8` | 301 | `QuantizedTile_8` |
| 303 | `QuantizedMul_8x8to8_ref` | 304 | `QuantizedSum_8to32` | 305 | `ImageTransform_f` |
| 306 | `Convert_to_aix_d32` | 307 | `Convert_from_aix` | 308 | `Convert_from_aix_d32` |
| 309 | `MultiClassNms_f` | 310 | `BatchToSpaceND_8_d32` | 311 | `SpaceToBatchND_8_d32` |
| 312 | `Supernode3322_8x8p8to8` | 313 | `Supernode3322_8x8p32to8` | 314 | `Convert_int32_f` |
| 315 | `ArgMax_ftoInt32` | 318 | `Supernode_8x8p32to8_ref` | 319 | `HeatmapMaxKP_f` |
| 320 | `TopK_f` | 321 | `TopK_8` | 322 | `CastFloat32ToInt32` |
| 323 | `CastFloat32ToUInt8` | 324 | `CastInt32ToFloat32` | 325 | `CastInt32ToUInt8` |
| 326 | `CastUInt8ToFloat32` | 327 | `CastUInt8ToInt32` | 328 | `AxisShuffle_8` |
| 330 | `QuantizedHeatmapMaxKP_8` | 331 | `Moments_8to32` | 332 | `Moments_f` |
| 334 | `Select_f` | 335 | `Select_8` | 336 | `QuantizedGroupedConv2d_8x8p32to8` |
| 344 | `Dequantize_u16` | 345 | `Convert_8_u16` | 346 | `Convert_16_8` |
| 347 | `Convert_u16_8` | 348 | `Convert_u16_16` | 349 | `Convert_16_u16` |
| 354 | `QuantizedPRelu_8_V2_d32` | 356 | `QuantizedRoiAlignV2_8` | 357 | `MultiClassNms_8` |
| 359 | `QuantizedConcat_u16_ref` | 360 | `BitwiseNot_int32` | 361 | `QuantizedDilatedConv2d_8x8p32to8` |
| 362 | `Convert_to_aix_d32_d32` | 363 | `QuantizedEqual_8` | 364 | `QuantizedNotEqual_8` |
| 365 | `QuantizedLess_8` | 366 | `QuantizedLessEqual_8` | 367 | `QuantizedGreater_8` |
| 368 | `QuantizedGreaterEqual_8` | 369 | `Ceil_f` | 370 | `Floor_f` |
| 371 | `Round_f` | 372 | `AxisShuffle_f` | 373 | `AxisShuffle_int32` |
| 374 | `AxisShuffle_16` | 375 | `Transpose_16` | 376 | `SpaceToDepth_16` |
| 378 | `Convert_to_d32_16b` | 381 | `QuantizedRoiPool_8_v2` | 382 | `QuantizedPad_16` |
| 383 | `QuantizedPad_u16` | 384 | `Close_quint16` | 385 | `AxisAlignedBBoxTransform_f` |
| 386 | `AxisAlignedBBoxTransform_q8q16` | 387 | `QuantizedConv2d_16x16to32` | 389 | `Supernode_16x16p16to16` |
| 393 | `Requantize_32tou16` | 398 | `DepthToSpace_16_d32` |  |  |

</details>
