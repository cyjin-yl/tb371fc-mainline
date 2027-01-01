# npuc: open network compiler for the NPU230 (SM8250)

Turns a small graph of 8 bit layers into a network for the NPU firmware: the network file, the constants and the list of addresses to patch. It can also run the network through our driver (`/dev/accel/accel0`), and compute the same graph in software.

State: the files are equal to those of the stock compiler for all 1,018 samples across the four sample sets (48 of them we refuse to compile for a run on the NPU for safety), see "Results". The samples go up to 224 columns. 25 networks have run on the NPU (2026-12-24, `examples/on-device.sh`), with every output byte equal to the software reference: convolution, depthwise convolution, max and average pooling, add, concat, branches, and images wider than 128 columns. MobileNet v1 0.25 (128x128), MobileNet v1 1.0 (224x224), MobileNetV2 1.0 (224x224, 64 layers with 10 residual adds and 1280-channel global average pooling), and Inception v1 (224x224, 75 NPU layers across 2 files with 9 multi-branch concat modules) all ran on the NPU (2026-12-25) with every output byte equal to the software reference, along with standalone copy, schedule B/D real biases, explicit asymmetric padding, self-add, and extended TFLite operations. On 2026-12-26, Wave 2 added per-channel weight quantisation lowering, channel `select` (fused with `concat`), dilated/grouped convolutions, `depth_multiplier > 1`, `SUB`/`SPLIT`/`SLICE`/`STRIDED_SLICE`, 2,048-channel `copy`, and NPU piecewise-linear activations (`LEAKY_RELU`, `PRELU`, `LOGISTIC`, `TANH`, `HARD_SWISH`), running three modern TF2 per-channel INT8 PTQ 224x224 ImageNet networks (MobileNet v1 1.0, MobileNetV2 1.0, ResNet-50) bit-exact on the NPU. Wave 3 (2026-12-26) added strided spatial `interleave` scatter, DAG multi-file partitioning with skip connections, range-changing `PAD`/`PADV2`, `RESIZE_NEAREST_NEIGHBOR`, `RESIZE_BILINEAR`, `TRANSPOSE_CONV` (per-tensor and per-channel), and factored large-kernel global `AVERAGE_POOL_2D`, running unmodified Keras MobileNetV2 U-Net 128x128 segmentation (294 layers across 7 files, 16.10–16.71 ms, 91.39% pixel accuracy on Coral `dog_segmentation.bmp`) and 10 targeted Wave-3 micro-tests bit-exact on the NPU. Wave 4 (2026-12-26) added zero-copy `> 1,024`-channel (`D > 32`) `depthwise`/pooling group chunking, trailing CPU `ARG_MAX` (op 56), exact vertical X-strip tiling (`src/tile.rs`) for `width > 224` sub-graphs, and quarter-square PWL dynamic elementwise `MUL` (including `1x1xC` SE broadcast), running five newly unblocked public models (MobileNetV3-EdgeTPU 224x224, EfficientNet-EdgeTPU-S 224x224, EfficientNet-EdgeTPU-M 240x240, DeepLabv3 MobileNetV2 513x513 with `ARG_MAX`, and Keras MobileNetV2 U-Net 256x256) and 7 Wave-4 micro-tests 100% bit-exact on `/dev/accel/accel0`. It needs a driver that sends the load flags, see [`docs/npu.md`](../../docs/npu.md), "The open compiler on the tablet".

## Provenance: clean room

- One side compiled small networks of our own with the stock compiler, compared the outputs and wrote [`docs/npu-network-format.md`](../../docs/npu-network-format.md). Nobody disassembled, decompiled or traced the vendor library or the firmware, or searched them for text.
- The other side wrote this program from that page, our driver header `npu/qcom_npu_accel.h`, `docs/npu.md` and public documentation only. It did not look at samples or at the encoder of the first side (`npu/tools/hta/ntformat.py`).
- Samples were used only through `examples/compare.rs`. It says "equal", or the place of the first difference, and which of our own plans gave the equal file. It never shows a byte of a sample.
- No sample or other output of the stock compiler is in this repository.

## Build

Rust 2024 edition, no dependencies.

```
cargo build --release
RUSTFLAGS="-C linker=rust-lld" cargo build --release --target aarch64-unknown-linux-musl   # static, for the tablet
cargo test
```

## Use

```
npuc import MODEL.tflite OUT-DIR    write graph.txt and the weights of a quantised model
npuc compile GRAPH OUT-DIR          write network.bin, constants.bin, patches.txt, bounds.txt; print plans and hash
npuc reference GRAPH INPUT OUTPUT [LAYERS-DIR]
                                    run in software; several inputs: file names with commas
npuc run GRAPH INPUT OUTPUT HASH    run on the NPU
npuc trace GRAPH HASH INPUT         run on the NPU and compare the tensors that are still in memory; a tensor
                                    with extra rows or columns in memory shows differences that are none
npuc check GRAPH HASH [INPUT...]    compare each comma-separated input tuple, or five synthetic tuples
npuc check GRAPH HASH --feedback INPUT   check 20 consecutive steps of one recurrent file
```

Input and output files are NHWC bytes by default, or little-endian NHWC uint16 for `a16w8`. `run` and `check` want the hash of the network (from `compile`), so that nobody starts another network than the one that was checked. **Only run a network that `compare` found equal to a sample.** A wrong address in a network can write to a wrong place, and the driver cannot check it.

A graph is a text file, one line for each layer, `#` starts a comment:

```
input size=8,8,32 range=0,1
conv kernel=3,3 stride=1,1 padding=same channels=32 weights=w0 bias=b0 weight_range=-1,1 out_range=-4,4
depthwise kernel=3,3 stride=1,1 padding=same weights=w1 bias=b1 weight_range=-1,1 out_range=-4,4
maxpool kernel=2,2 stride=2,2 padding=valid
```

Each layer reads the result of the line above. For branches, tensors have names, and `from=` says what a layer reads:

```
input name=image size=8,8,32 range=0,1
conv name=a from=image kernel=1,1 stride=1,1 padding=same channels=32 weights=w0 bias=b0 weight_range=-1,1 out_range=-4,4
conv name=b from=a kernel=3,3 stride=1,1 padding=same channels=32 weights=w1 bias=b1 weight_range=-1,1 out_range=-4,4
add name=sum from=a,b out_range=-8,8
avgpool name=small from=sum kernel=3,3 stride=1,1 padding=same
concat from=sum,small
```

- `avgpool` takes the mean of the real values in the window, so padding does not count. `copy` has only an optional `out_range=`. `add` has two inputs of the same size and needs `out_range=`. `concat` has two or more, and its range includes those of all inputs. `select` takes `channels=i0,i1,...` to slice or permute channels via a 1x1 gather convolution (fusing with a preceding `concat` when it is the sole reader).
- There can be several `input` lines, before the layers. The last layer makes the output, and every other result must be read by somebody.

- `size` is height, width, channels. A range says which real numbers the bytes 0 and 255 stand for.
- Weight files are bytes: `[kh][kw][in][out]`, for depthwise `[kh][kw][channel]`. File names are relative to the graph.
- Bias files are little endian `f32`. With `bias_range=MIN,MAX` they are `i32`, and the full integer range stands for that range (as in the stock interface).
- With `bias_raw=1` they are `i32` in steps of input scale times weight scale, as in TFLite.
- `softmax beta=1` can be the last line. It runs on the CPU, and the output file has `f32` instead of bytes. For large tensors the CPU reuses exponentials indexed by the difference from each point's maximum. For two-channel masks with at least 512 pixels it reuses both probabilities for each signed difference.
- `form=few` on a first convolution with 1 to 15 input channels takes the form with planes as input, 3 bytes instead of 32 for each point of an RGB image. It rounds twice (16 bits, then 8 bits), so some results differ by 1 from the normal form; `reference` does the same. Without it the normal form is used.
- `form=few16` is the same with one layer less: the depthwise convolution or max pooling that follows reads the 16 bit values itself.
- `places at=N,...` fixes the places of the tensors between layers in the intermediate buffer, in the order in which they are written.
- `plan=...` fixes the free decisions of a layer (`compile` prints them; with `/` between them if the layer needs several steps, such as the copies of a concat). Without it the compiler takes the plan with the fewest parts.

As a library: `npuc::compile(&Graph)`, `npuc::lower` (graph to layers of the file), `npuc::reference::run`, `npuc::drm::Device`.

Run `cargo run --release --example softmax` in `npu/compiler` for median CPU post-processing times on deterministic byte tensors. Each row reports points × channels and microseconds per tensor, including table setup and output allocation. Model execution and file I/O are excluded.

### Backdrop filter on Linux

`cargo run --release --example glass_blur` compiles the graphs and checks both passes against an independent scalar filter. It prints the network hash before the results for each shape, without opening a device. Two depthwise layers apply `[1, 2, 1] / 4` horizontally and vertically to premultiplied RGBA8, rounding to a byte after each pass. Eight neighbouring 64×64 tiles fill one 32-channel group. Their one-pixel borders sample the adjacent tile at a seam and clamp at the outer edge of the strip.

For an end-to-end correctness check, use Python 3 with NumPy, PyOpenGL and a surfaceless EGL implementation supporting OpenGL ES 3.1. Run in this directory.

```sh
cargo test --release --locked --example glass_blur
cargo build --release --locked --example glass_blur
python3 examples/glass_gles.py target/release/examples/glass_blur
```

The first compute shader packs a 512×64 image into a 66×66×32 tensor. The executable reads that tensor on stdin and returns a 64×64×32 tensor on stdout. By default it runs the compiler's integer reference. On a Linux tablet with the matching driver, `--device HASH` on the **Python** command selects the NPU. Supply the reviewed eight-tile hash. The executable checks the graph, the input size and the hash before opening the accelerator. Incorrect hashes fail without falling back.

The second shader reads the tiled result as it applies a translucent tint, avoiding a separate 128 KiB untiled intermediate. The test checks all three buffers independently. GPU readback and the NPU fence wait are blocking. The reported cold times include shader compilation, starting a process and host copies. Check the printed renderer since Mesa can run these shaders in software. This probe has no macOS IOSurface integration and measures no display frames.

### Long networks

A file has up to 70 layers, in chunks of at most 30720 bytes, the largest values in the samples. A longer network becomes several files, `part0`, `part1`, ..., each as long as possible. Each part declares the upstream tensors it consumes as inputs, so cuts work cleanly across DAG skip connections (for example, Keras U-Net 128 splits into 7 files carrying 4 long encoder-to-decoder skip connections). `run` and `check` then take the hashes of all parts with commas. Multi-chunk files and multi-file networks up to 294 layers across 7 files have run bit-exact on the NPU.

### Check of all addresses

After every compile, `src/check.rs` reads the finished file again, without the plans, and follows each transfer block: address, counts, steps and padding. It fails if

- a block touches a byte outside of its tensor or its constants, or the constants are not used up exactly,
- a slot of a tensor is written by nobody, or twice (rows that run over in the form for few channels excepted, as the format page describes),
- the relocation table, the commands and the blocks do not belong together.

`compile` writes the bounds of every block to `bounds.txt`. **The limits of the check:** it relies on what the format page says the words mean. It does not look at the instructions, which move data in the local memory only as far as the page tells. So it finds mistakes of the compiler, not mistakes of the page.

It found one in our own choice at once: with a large kernel, the padding at the end could reach into two parts, and the part before the last one would read one or more rows behind the tensor (`nt-conv-025`, `wide-conv-10`; both still have equal files with the plan of the stock compiler). Such plans, and parts of nothing but padding, are now refused.

## Import of TFLite models

`import` reads models with one subgraph and 8 bit integers, `uint8` or `int8` (`int8` is moved by 128, which gives the same network). The reader is our own, `src/tflite.rs`. The model file is untrusted, so each read is checked against the size of the file.

| Taken | Refused |
|---|---|
| `CONV_2D` (optional bias, dilation, grouped convs), `DEPTHWISE_CONV_2D` (optional bias, dilation, `depth_multiplier >= 1`), `FULLY_CONNECTED` (1x1 or HxW valid conv, `H*W <= 315`), `AVERAGE_POOL_2D` (including factored large-kernel global pooling `kh*kw > 168`, e.g. 33x33), `MAX_POOL_2D`, spatial `MEAN` over `[1,2]` | non-integer / fractional resize ratios, non-spatial `MEAN`, `GATHER` / `BATCH_MATMUL` / `DEQUANTIZE` |
| **Per-channel weight quantisation** on `CONV_2D`, `DEPTHWISE_CONV_2D`, `TRANSPOSE_CONV`, and `FULLY_CONNECTED`: partitions channels into `1..=4` scale buckets (target ratio 4x, exact when `<= 4` distinct scales; dead zero-scale channels supported; `CONV_2D`/`TRANSPOSE_CONV`/`FC` reassembled via fused `Concat+Select`, `DEPTHWISE_CONV_2D` via masked `Add` tree) | per-channel activation tensors, sparse or float tensors, `batch > 1` |
| **Spatial upsampling, wide tiling & high-channel ops**: `RESIZE_NEAREST_NEIGHBOR` (identity, 1x1 broadcast, integer upsampling/downsampling), `RESIZE_BILINEAR` (identity, 1x1 broadcast, fast 2D 2x `align_corners=false/true`, general separable integer `align_corners=false/true` and `half_pixel_centers=true`), `TRANSPOSE_CONV` (exact `sh*sw` phase `Conv` decomposition + strided `interleave`, SAME/VALID, per-tensor and per-channel), **`> 1,024ch` (`D > 32`) `DEPTHWISE_CONV_2D` / `MAX_POOL_2D` / `AVERAGE_POOL_2D`** (zero-copy depth-group chunking), and **`width > 224` vertical X-strip tiling** (exact halo overlap) | fractional non-integer `RESIZE_*` ratios, wide sub-graphs with conflicting multi-consumer internal strip intervals |
| `ADD` (dynamic or constant broadcast), `SUB` (dynamic via 1x1 depthwise negate + `Add`, or constant broadcast either side), `MUL` (constant broadcast via 1x1 depthwise, or **dynamic elementwise / `1x1xC` SE broadcast** via 6-segment quarter-square PWL on NPU), `CONCATENATION` (depth), `SPLIT` (channel), `SLICE` (channel), `STRIDED_SLICE` (channel slice and/or spatial stride from `(0,0)` via 1x1 maxpool) | non-depth `CONCAT`/`SPLIT`/`SLICE`, non-zero-start or partial-stop spatial `STRIDED_SLICE`, `TRANSPOSE`, general non-`1x1xC` dynamic `MUL` broadcasting |
| `PAD` and `PADV2` (spatial zero-point `uint8`/`int8` padding fused into following `VALID` conv/depthwise or `VALID` maxpool, including **range-changing** `PAD`/`PADV2` via inserted requantize `copy` before fusion) | non-spatial pad, non-zero-point pad, unfused pad |
| Exact activations: `RELU`, `RELU6`, `RELU_N1_TO_1`, `LEAKY_RELU` (exact 2-branch PWL), `PRELU` (exact per-channel 2-branch PWL), `QUANTIZE` (8-bit requantize via `copy`, alias if unchanged, or trailing `QUANTIZE` after `SOFTMAX`); pooling with activation or range change | `GELU`, `SWISH`/`SILU`, other unsupported activations |
| Documented PWL activation approximations on NPU: `LOGISTIC`/sigmoid (4-ramp symmetric PWL, max abs error `<= 0.02`), `TANH` (4-ramp symmetric PWL, max abs error `<= 0.035`), `HARD_SWISH` (5-ramp exact-knot PWL, max abs error `<= 0.08` on `[-3,3]`, `<= 0.05` outside) | exact LUT activations (hardware has no LUT instruction) |
| `RESHAPE` and `SQUEEZE` (mid-graph before `FULLY_CONNECTED` or trailing before `SOFTMAX`/`ARG_MAX`); trailing `SOFTMAX` (optionally followed by `QUANTIZE`) and trailing channel-axis **`ARG_MAX`** (`i64`/`i32`/`u8`) run on the CPU | spatial reshapes feeding spatial ops, mid-graph `SOFTMAX`/`ARG_MAX`, non-channel `ARG_MAX` |

If an activation cuts off a part of the range that the model has for a tensor, our tensor gets the smaller range, and its bytes stand for other numbers than in the model. `graph.txt` shows the range.

### A complete network: MobileNet v1 0.25, 128x128

[mobilenet_v1_0.25_128_quant.tgz](https://storage.googleapis.com/download.tensorflow.org/models/mobilenet_v1_2018_08_02/mobilenet_v1_0.25_128_quant.tgz), listed in `research/slim/nets/mobilenet_v1.md` of [tensorflow/models](https://github.com/tensorflow/models). That repository is under Apache 2.0, but the archive has no licence text of its own, so the weights are not in our repository. SHA-256 of the `.tflite` file: `3799e7cdb3ec44beacaf47ef5c884111c919e51bb50b34ac836244b08d4b953b`. The larger one, 1.0 with 224x224, has not been tried again since depthwise layers may have more than 256 channels.

`examples/tflite.py` compares our **software reference** with LiteRT 2.5.0. Three photos, noise and a grey image, 29 layers:

- **Each layer alone**, with the input that LiteRT had there: no byte differs by more than **1**. Unequal are 0 % (average pooling) to 10.3 % (first layer) of the bytes, 3 % in most layers. The cause is the factor of the output stage. It has only 8 to 12 bits here, TFLite has 31. That alone moves a result by up to 0.35 steps, for a whole layer in the same direction. The NPU also rounds twice.
- **The whole chain**: the differences add up. The largest is **140 of 255** (layer 5), the mean is below 2 in all layers, 5 and 0.75 in the last one before the softmax.
- This model is that sensitive: the two kernel sets of LiteRT itself, reference and default, differ by up to 85 in the same layer, and by up to 5 in the last one, with 0.13 % unequal bytes, all by 1, in the first layer.
- **Best class**: equal for 4 of 5 inputs. In the fifth, LiteRT gives two classes exactly the same value (0.246) and we the second of them (0.295 against 0.227). The largest difference of a probability is 0.068. Whether the accuracy on many images changes has not been measured.

The network is one file with 29 layers, 2 chunks and 115 transfer blocks, all inside their buffers. The stock compiler was given the same layers with other weights (`whole-0` to `whole-2`), and our files for these are equal byte for byte. With the real weights and the plans and places of such a sample,

```
compare structure GRAPH SAMPLE-DIR OUT-GRAPH
```

says whether every word outside of the weights and biases (which it does not check) is the same, except the shifts, the factor m and the zero points. It prints yes or no and the kinds of words that differ. SAMPLE-DIR must have `exact true` in the `checked.txt` that a run of `compare` wrote. The answer for this network is **yes**.

`examples/run-model.sh` prepares and runs it with photos: model checksum, structure, bounds, hash, then the NPU, every byte against `npuc reference`, the time of each run, and the kernel messages after it. **It ran on the NPU on 2026-12-24 with every byte equal, 1.70 ms for one run**; see [`docs/npu.md`](../../docs/npu.md), "A complete network".

### Full 224x224 ImageNet networks on the NPU (2026-12-25)

Three larger official Apache-2.0 quantised TFLite models (from `google-coral/test_data`, per-tensor `uint8`) import, compile, pass `check()`, and run bit-exact on `/dev/accel/accel0` (level 4, `debug_map_at=0`, SELinux Enforcing, 0 kernel errors, 0 SELinux denials) on a 224x224 photo (`resized_cat.bmp`), noise, and gradient inputs:

| Model (224x224) | SHA-256 prefix | NPU layout | NPU vs software | Latency (mean of 20) | Top-1 on cat photo |
|---|---|---|---|---|---|
| MobileNet v1 1.0 | `2d0ebfa2` | 29 layers, 1 file (2 chunks), 115 blocks | 0 diff (3 inputs + 5 synthetic) | **3.48 ms** | Egyptian cat (0.804) |
| MobileNetV2 1.0 | `7aad0c74` | 64 layers, 1 file (3 chunks), 255 blocks, 10 residual adds, 1280ch global avgpool | 0 diff (3 inputs) | **4.16 ms** | Egyptian cat (0.789) |
| Inception v1 | `ab998b9b` | 75 NPU layers, **2 files** (`part0` 66 + `part1` 9), 271 blocks, 9 multi-branch concats | 0 diff (3 inputs) | **9.51 ms** (7.96 + 1.55) | tabby / Egyptian cat (0.364) |

### Modern per-channel PTQ 224x224 ImageNet networks on the NPU (2026-12-26)

Three modern TensorFlow 2 per-channel INT8 PTQ models (`int8`/`uint8` weights with per-output-channel scales) import, compile via multi-bucket lowering and binary-search multi-file partitioning, pass `check()`, and run **100% bit-exact** against `npuc reference` on `/dev/accel/accel0` (level 4, `debug_map_at=0`, SELinux Enforcing, 0 kernel errors, 0 SMMU faults, 0 SELinux denials) on `cat224.in`, `grad224.in`, and `noise224.in`:

| Model (224x224, per-channel PTQ) | SHA-256 prefix | NPU layout | NPU vs software | Latency (mean of 20) | Top-1 on cat photo |
|---|---|---|---|---|---|
| TF2 MobileNet v1 1.0 PTQ | `e4b7ecf7` | 122 NPU layers, **2 files** (`69+53`), 485 blocks | **0 diff** (3/3 inputs, 3,003/3,003 bytes) | **10.83–11.41 ms** | Egyptian cat (class 286, logit 203) |
| TF2 MobileNetV2 1.0 PTQ | `5d313724` | 210 NPU layers, **4 files** (`59+70+65+16`), 833 blocks | **0 diff** (3/3 inputs, 3,003/3,003 bytes) | **15.19–16.20 ms** | Egyptian cat (class 286, logit 222) |
| TFHub TF2 ResNet-50 PTQ | `26e94334` | 217 NPU layers, **4 files** (`62+66+64+25`), 857 blocks, 2,048ch global avgpool/copy | **0 diff** (3/3 inputs, 12,012/12,012 bytes `f32`) | **33.27–34.01 ms** | Egyptian cat (0-idx class 285, p=0.549) |

Ten targeted Wave-2 feature tests (`w2_select_fusion`, `w2_copy_2048`, `w2_pc_exact`, `w2_pc_multi`, `w2_ops_exact`, `w2_leaky`, `w2_prelu`, `w2_sigmoid`, `w2_tanh`, `w2_hswish`) also passed 100% bit-exact on `/dev/accel/accel0` (5 inputs each, 0.24–0.76 ms per run). MobileNet v1 0.25 128x128 remains bit-identical to baseline (`hash 2378003a666164a9`).

### Wave 3: upsampling, deconvolution, and real-hardware segmentation (2026-12-26)

Wave 3 lowers `RESIZE_NEAREST_NEIGHBOR`, `RESIZE_BILINEAR`, `TRANSPOSE_CONV` (per-tensor and per-channel), range-changing `PAD`/`PADV2`, and factored large-kernel global `AVERAGE_POOL_2D` onto documented NPU230 primitives using a zero-extra-copy strided spatial scatter (`interleave`) and DAG multi-file partitioning. All networks passed `check()` bounds verification and ran **100% bit-exact** against `npuc reference` on `/dev/accel/accel0` (level 4, `debug_map_at=0`, SELinux Enforcing, 0 kernel errors, 0 SMMU faults, 0 SELinux denials):

| Model / test | NPU layout | NPU vs software | Latency (mean of 20) | Notes |
|---|---|---|---|---|
| **Keras MobileNetV2 U-Net 128x128** (`keras_post_training_unet_mv2_128_quant.tflite`, unmodified) | 294 NPU layers, **7 DAG files** (4 skip connections, 5 range-changing `PAD`s, 5 per-channel `TRANSPOSE_CONV`s) | **0 diff** (`49,152/49,152` bytes on both `dog128.bin` & `in0.bin`) | **16.10–16.71 ms** (`1.96 + 1.89 + 1.76 + 2.59 + 1.66 + 2.49 + 4.37` ms) | **91.39% pixel acc / 77.17% mIoU** on Coral `dog_segmentation.bmp` vs GT mask (pet 89.67%, bg 89.84%, border 52.00%) |
| `w3_deeplab_aspp` (DeepLabv3 ASPP head pattern) | 39 layers, 89 blocks (factored 33x33 global avgpool + 1x1→33x33 bilinear broadcast + concat + 33→66 bilinear) | **0 diff** (`457,380/457,380` bytes, 5 inputs) | **1.494 ms** | Mirrors `deeplabv3_mnv2_dm05_pascal_quant.tflite` ops 61–69 + 2x upsample |
| `w3_tconv_pt` / `w3_tconv_pc` (`TRANSPOSE_CONV` per-tensor & per-channel) | 9 layers (34 blocks) / 25 layers (98 blocks) | **0 diff** (`122,880` / `87,120` bytes, 5 inputs each) | **0.464 ms** / **0.920 ms** | 3x3/4x4 stride-2 SAME+RELU6 and per-channel INT8 SAME/VALID |
| `w3_resize_nn` (`RESIZE_NEAREST_NEIGHBOR` 2x→4x) | 13 layers, 26 blocks | **0 diff** (`655,360/655,360` bytes, 5 inputs) | **0.549 ms** | `8x8 -> 16x16 -> 64x64x32` |
| `w3_resize_bil_{2x,4x,ac2,ac3,hp2}` (`RESIZE_BILINEAR` 5 modes) | 5–21 layers, 13–70 blocks | **0 diff** (all 5 modes, 5 inputs each) | **0.212–0.756 ms** | `align_corners=false/true` (2x/3x/4x) and `half_pixel_centers=true` |
| `w3_pad_range` (range-changing `PAD` + `PADV2`) | 4 layers, 12 blocks | **0 diff** (`40,960/40,960` bytes, 5 inputs) | **0.371 ms** | Requantize `copy` inserted before fusion into VALID depthwise/conv |

Hardware verification of Keras U-Net 128 also uncovered and fixed two NPU230 Depthwise constraints in `src/plan.rs`: reserving `4*D` bias slots from output SRAM (`nout * ow * yt + 4 * D <= 1024`) and requiring `my * Y >= (ny * yt - 1) * sh + kh` for multi-group (`D > 1`) or `nx > 1` strided Depthwise. MobileNet v1 0.25 128x128 remains bit-identical to baseline (`hash 2378003a666164a9`).

### Wave-4 real-hardware verification (2026-12-26)

All 7 targeted Wave-4 micro-tests (`w4_dw_1152`, `w4_dw_1280_s2`, `w4_mp_1088`, `w4_wide_stem`, `w4_wide_up`, `w4_dyn_mul`, `w4_se_mul`) and 5 newly unblocked unmodified public TFLite models ran **100% bit-exact** against software reference on `/dev/accel/accel0` (Lenovo TB371FC, Linux 7.3.10, SELinux Enforcing, 0 kernel errors, 0 SMMU faults, 0 SELinux denials):

| Model / micro-test | Parts / NPU units / layers | NPU vs software | Latency (mean of 20) | Notes |
|---|---|---|---|---|
| **MobileNetV3-EdgeTPU 1.0 224x224** (`tf2_mobilenet_v3_edgetpu_1.0_224_ptq.tflite`) | 4 parts / 266 layers (1,280ch Depthwise) | **0 / 1,001** raw (`0 / 4,004` softmax) | **15.291 ms** | Top-1 `military uniform` (0.548 vs LiteRT 0.523) |
| **EfficientNet-EdgeTPU-S 224x224** (`efficientnet-edgetpu-S_quant.tflite`) | 4 parts / 234 layers (1,152 & 1,536ch Depthwise) | **0 / 1,001** raw (`0 / 4,004` softmax) | **25.057 ms** | Matches LiteRT top-3 on `grace_hopper.bmp` |
| **EfficientNet-EdgeTPU-M 240x240** (`efficientnet-edgetpu-M_quant.tflite`) | 6 parts / 7 NPU units (2-strip 240x240 stem + 1,152/1,536ch DW) / 297 layers | **0 / 4,004** softmax bytes | **44.424 ms** | Top-1 `military uniform` (0.728 vs LiteRT 0.711), all top-3 match |
| **DeepLabv3 MobileNetV2 513x513** (`deeplabv3_mnv2_dm05_pascal_quant.tflite`, all 72/72 ops + CPU `ARG_MAX`) | 6 parts / 11 NPU units (3-strip 513→129 stem + 2+3-strip 129→513 bilinear) / 98 NPU layers | **0 / 5,526,549** raw (**0 / 2,105,352** `i64` `ARG_MAX` bytes on `dog` & `bird`) | **25.903 ms** | **98.57%** (`dog`) & **99.34%** (`bird`) pixel agreement vs LiteRT |
| **Keras MobileNetV2 U-Net 256x256** (`keras_post_training_unet_mv2_256_quant.tflite`) | 13 parts / 15 NPU units (2-strip 256→128 stem + 2-strip 128→256 interleave) / 344 layers | **0 / 196,608** bytes (`dog256.bin`) | **38.546 ms** | Bit-exact vs untiled full-width software reference |
| `w4_dw_1152`, `w4_dw_1280_s2`, `w4_mp_1088` | 1 NPU unit each (1,152/1,280ch DW `e=2`/`e=1`, 1,088ch MaxPool) | **0 diff** (5 inputs each) | **0.253–0.269 ms** | Zero-copy `in_group` input slicing + output `group` slicing |
| `w4_wide_stem`, `w4_wide_up` | 3 & 6 NPU units (513w Conv+DW stem & 129→257→513 `interleave`) | **0 diff** (5 inputs each) | **0.794 ms** / **1.434 ms** | Exact vertical X-strip tiling with halo padding |
| `w4_dyn_mul`, `w4_se_mul` | 1 NPU unit each (signed elementwise & `1x1xC` SE broadcast `MUL`) | **0 diff** (5 inputs each) | **1.737 ms** / **1.563 ms** | 6-segment quarter-square PWL on NPU |

Hardware bring-up of U-Net 256 and DeepLabv3 513 also extended the Depthwise input-row coverage constraint in `src/plan.rs` to single-group (`D = 1`) stride-1 `ny > 1` layers (`my * Y >= (ny * yt - 1) * sh + kh`, preventing firmware `status 0x2712`). MobileNet v1 0.25 128x128 remains bit-identical to baseline (`hash 2378003a666164a9`).

### Wave 5: output-LUT engine, native MUL/SUB/ReLU, and a pure-NPU transformer block (2026-12-26)

Wave 5 adds a clean-room piecewise-cubic output-LUT subsystem (`src/lut.rs`): per-channel fitters and evaluators for up to 64 cubic segments, targeting the NPU230 LUT engine (`2c000000..2cfc0000`, `docs/npu-isa-sweep.md` §2.2). Each segment is packed into a 64-bit word (`18 + 16 + 15 + 15` bits): `C0` in [-131072, 131071], `C1` in [-32768, 32767], `C2` and `C3` in [-16384, 16383]. TFLite `GELU` is lowered through the documented EXP-minus-RSQRT decomposition, and native elementwise `MUL`/`SUB` with fused ReLU land through `src/plan.rs` (sweep §2.1, §2.3, §2.4). In `src/network.rs`, `choose()` (:509) routes `Kind::Lut` to `plan::choose_mul` (`src/plan.rs:365`) and LUT+Conv fusions to `plan::choose_conv_ab` (`src/plan.rs:520`). `examples/transformer.rs` demonstrates a pure-NPU transformer block that works around the missing `BATCH_MATMUL` with per-head 1x1 `CONV_2D` + `MUL`.

All 12 single-input Wave-5 tests ran bit-exact on `/dev/accel/accel0` via `check` with the hash gate; the 7 two-input tests ran bit-exact via `run` + `reference` + `cmp -l` (historical workaround before Wave 6). Single-input times are in-run `check` milliseconds; two-input times are wall-clock **upper bounds** (best of three 20-run loops; standalone `run` walls ≈51.2 / 7.4 / 8.7 / 11.4 / 12.1 / 6.5 / 10.6 ms in the same order), not in-run NPU latencies:

| Wave-5 test (single input, `check`) | Hash | Bytes verified vs software | Time for one run |
|---|---|---|---|
| `w5_conv_lut_1x1` (Conv + output LUT) | `e87a13e584828f66` | **0 of 2,048** differ, `result: equal` | **0.350 ms** |
| `w5_conv_lut_3x3` | `23c6275a93899ce6` | **0 of 2,048** differ | **0.224 ms** |
| `w5_lut_exp` | `8e54c50115bf53ee` | **0 of 2,048** differ | **0.265 ms** |
| `w5_lut_gelu` (EXP-minus-RSQRT) | `a57c74e4c65d2552` | **0 of 8,192** differ | **0.257 ms** (0.365 ms standalone) |
| `w5_lut_hswish` | `78094ef4554760d7` | **0 of 2,048** differ | **0.268 ms** |
| `w5_lut_recip` | `412f040d9589bab4` | **0 of 2,048** differ | **0.289 ms** |
| `w5_lut_rsqrt` | `cbbd46541268b980` | **0 of 2,048** differ | **0.214 ms** |
| `w5_lut_sigmoid` | `84edd180d7cd4d2a` | **0 of 2,048** differ | **0.212 ms** |
| `w5_lut_silu` | `ee96cb50b17490f9` | **0 of 512** differ | **0.280 ms** |
| `w5_lut_tanh` | `0807b3f169f7d753` | **0 of 2,048** differ | **0.226 ms** |
| `w5_mul_self` (native `MUL`) | `6da515c085461efa` | **0 of 4,096** differ | **0.264 ms** |
| `w5_relu_fusion` | `303fd9376e68bd0d` | **0 of 2,048** differ | **0.271 ms** |

| Wave-5 test (two inputs, `run` vs `reference`) | Hash | Bytes differ (`cmp -l`) | Wall-clock upper bound per run |
|---|---|---|---|
| `w5_bcast_reshape` (2D broadcast + reshape) | `61e58bebde8695bd` | **0** | **≈13.5 ms** |
| `w5_mul_large` (large elementwise `MUL`) | `3a7bea039b9f11db` | **0** | **≈8.5 ms** |
| `w5_mul_relu` (`MUL` + fused ReLU) | `855e4d2ab3f2f68c` | **0** | **≈5.0 ms** |
| `w5_mul_se` (Squeeze-and-Excitation `MUL`) | `ae2efcf856ef73e0` | **0** | **≈8.0 ms** |
| `w5_mul_small` | `65466e0dc98e2690` | **0** | **≈5.0 ms** |
| `w5_sub` (native `SUB`) | `a2b3cc6559b0970c` | **0** | **≈6.0 ms** |
| `w5_sub_relu` (`SUB` + fused ReLU) | `4ac68677e986a040` | **0** | **≈8.5 ms** |

The pure-NPU transformer block ran **0 of 2,048** bytes differ against software across its three parts (hashes `a8e8b2ba14f4cbbb`, `284bbb556649af3d`, `75ff899c6d0bc7fa`); part times 0.827 / 2.032 / 1.771 ms, **4.629 ms** total. The SE-style GELU test (`w5_tflite_se_gelu`, unpinned, hash `922188fa1621b186`) passed `check` with 24 of 2,048 bytes off by one, within tolerance.

### Wave 6 — checked input tuples, A16W8 and recurrent attention

The old automatic plan for MobileNet v1 0.25 (128×128) still encodes as `2378003a666164a9` when forced. The earlier sample plan was `7affb555f9d28d63`. The corrected automatic plan `aa462e5c01a7e3bd` ran in 1.974 ms on an all-zero input with 0 of 1,001 raw bytes different and no firmware stall. For the 64×64×16, stride-2, 3×3 depthwise layer the old `yt=6` produces six output parts. The last row needs `(36-1)*2+3 = 73` rows but the five 14-row DMA parts supply 70. The single-group, single-strip exception let this pass. Automatic planning now requires `my*Y >= (ny*yt-1)*sh+kh` for every depthwise candidate. With `yt=5`, six 12-row parts supply 72 rows and 35 output rows require 71. Forced short plans can be compiled offline for comparison. The device loader refuses them.

Each argument after the hash is one case, e.g. `npuc check graph.txt HASH a.bin,b.bin c.bin,d.bin`. Counts and exact byte lengths are checked before loading. Multi-input and 16-bit checks require exact equality at the default rounding. The 8-bit single-input diagnostic still reports all four rounding modes.

Put `a16w8` on a line before all inputs to use unsigned 16-bit activations throughout a text graph. Weights stay uint8. Automatic LUT fits must stay within 64 output codes of the rounded ideal over all 65,536 inputs, including the hardware input shift. Conv uses schedule A with one horizontal strip, up to 32 input channels per spatial tile, or a single-point tile for more channels. Depthwise, Copy/Max, Add, Sub, Mul, concat of complete groups and standalone 64-segment LUT are available. Conv+LUT lowers to separate operations. Wide strip tiling, spatial scatter, average pooling, few-channel plans, sliced depth groups and trailing CPU post-ops are unavailable in this mode. Native `PRelu_V2` remains disabled. ISA sweep §2.5 omits the full loop descriptors for units 0, 2 and 3 and does not specify the general scaling rule for the positive branch.

Generate the graphs, weights and inputs on the build host with `cargo run --release --example transformer_kv -- OUT`. Copy the selected graph directory with its inputs and weights to the device. For example, from `kv2_16` run `timeout 15 npuc check graph.txt 5c66708a0a7de948 --feedback in0,in1,in2,in3,in4`. Feedback requires a single untiled file whose output is the concatenation of the next input buffers in order. Here the tuple is embedding, K0, V0, K1, V1. One FP32 prefix token seeds the quantized cache. The graph includes RMS normalization, two 16-channel heads, attention, residuals and a SiLU feed-forward layer. For two keys the current attention weight is `sigmoid(Q·(K-current − K-past)/4)`.

| Blocks | Activation | File hash | First-step cosine | Max abs error | Bytes checked over 20 steps | ms/step | tokens/s |
|---:|---|---|---:|---:|---:|---:|---:|
| 1 | A8W8 | `d2b0d89ff7f8e34d` | 0.999902308 | 0.022271752 | 1,920 | 1.290352 | 774.982 |
| 1 | A16W8 | `3f02402f45d59560` | 1.000000000 | 0.000093699 | 3,840 | 1.981525 | 504.662 |
| 2 | A8W8 | `f469dae5dba70f51` | 0.999894679 | 0.022452176 | 3,200 | 2.239510 | 446.526 |
| 2 | A16W8 | `5c66708a0a7de948` | 0.999999881 | 0.000120461 | 6,400 | 2.612186 | 382.821 |

Each step runs one file (31 or 56 NPU layers). Latency includes NHWC packing, submission, wait, readback and state transfer. It excludes compilation, loading, output poisoning and reference evaluation. The host feeds the 32-channel result back as the next embedding and replaces each block's cached K and V. All bytes including the cache matched the software NPU reference. Accuracy compares the first output embedding against independent FP32 arithmetic with the same deterministic projections. The cosine rounds to nine decimal places. This measures a two-token sliding window with synthetic embeddings and no vocabulary projection or sampling.
Remaining gaps for object detection / transformer models: fractional non-integer `RESIZE_*` ratios, `TRANSPOSE` / `GATHER` / `BATCH_MATMUL` / `DEQUANTIZE`, multi-output detection heads (e.g. SSD / EfficientDet post-processing), and non-depth `CONCAT`.

## Supported

| | |
|---|---|
| Operations | convolution, 1x1 convolution, depthwise convolution, max pooling, average pooling with and without padding, copy with another range, add, concat in depth, channel `select` (fused with preceding `concat` when sole reader), strided spatial `interleave` (fused into phase output transfer blocks when sole reader) |
| Networks | chains and branches (including multi-input DAG skip connections), up to 70 layers in a file; longer ones split via binary search into several files |
| Padding | `same`, `valid`, explicit `top,bottom,left,right` |
| Kernel | up to 49 values (7x7); max pooling 64, average pooling without padding 168, convolution with schedule B 315 |
| Width of the input | up to 224 per NPU file (500 with `form=few`); wider graphs (`width > 224`, e.g. 240/256/513) are automatically split into exact vertical X-strips with halo overlap (`src/tile.rs`) |
| Input channels | 1 or more; 1 to 15 also as planes (`form=few`, `form=few16`) |
| Schedules | A, B, C, and D for 1x1 with many outputs |
| Channels | arbitrary depth (up to `MAX_SIDE = 4096`): `depthwise`, `maxpool`, and padded `avgpool` above 1,024ch (and `copy`/unpadded `avgpool` above 2,048ch) automatically chunk via zero-copy input/output depth-group slicing |

Everything else stops with a message that names the layer and the reason: other operations or fields, larger kernels, wrong sizes of the weight or bias files, padding when the input range does not include 0, a range that needs factors that do not fit. The limits are the sizes of the local memories and the largest values in the format page, not known limits of the hardware. The full list is in `src/plan.rs` and `src/few.rs`.

Between layers a tensor can have a few extra columns, if the width is not a multiple of the number of parts. The output of the network, the inputs of an add and the parts of a concat never have them. If the last layer cannot do without (223 columns, 3x3), one more copy follows it.

`reference` computes the layers of the file, with the copies and the ranges that the compiler adds. So it shows the rounding of these, but a mistake in `src/lower.rs` would be in both. The tests check small examples by hand.

Not supported: non-integer / fractional `RESIZE_*` ratios, mid-graph `SOFTMAX`/`ARG_MAX`, non-depth `CONCAT`/`TRANSPOSE`/`GATHER`/`BATCH_MATMUL`, multi-output graphs, batches > 1, 16-bit TFLite import, compressed weights, and what the format page lists under "Not covered".

## Results

`examples/prepare.py` turns the sample directories of `npu/tools/hta/htasample.py` into graphs. `compare` compiles them and compares network, constants, load arguments and load patches byte for byte. Addresses are taken from the sample, because they differ in every run.

```
examples/prepare.py CORPUS OUT
cargo run --release --example compare OUT/*
```

**2026-12-25, all four sample sets re-compared (1,018 samples total):**

| Sample set | samples | equal | own choice | different | refused | we refuse for a run | strictly equal (`exact true`) |
|---|---|---|---|---|---|---|---|
| `hta-corpus` (first series) | 330 | **330** | 232 | 0 | 0 | 1 (`inrange-011`) | 319 |
| `ntcompiler-samples` (random networks) | 257 | **257** | 92 | 0 | 0 | 0 | 226 |
| `samples3` (129 to 224 columns) | 139 | **139** | 15 | 0 | 0 | 1 (`few-conv-10`) | 138 |
| `samples4` (29-layer networks, zero points outside 0..255, global avgpool, 9x9 tables) | 292 | **292** | 45 | 0 | 0 | 46 | 235 |
| all | **1,018** | **1,018** | 384 | 0 | 0 | 48 | 918 |

The last four differences in `samples4` were fixed on 2026-12-25: `deep-074` (7x7x512 global average pooling where the stock compiler omits `again`, handled via `no_again` while keeping the normal form as our own choice; both forms verified bit-exact on the NPU) and `table-112`..`table-114` (9x9 padded average pooling with count LCM 6,350,400 < 2^27; `table-112` verified bit-exact on the NPU). The 48 files we still refuse for a device run are 43 with a zero point outside 0 to 255 together with padding (`inrange-011` and 42 in `samples4`) and 5 with bottom padding reaching into two parts (`few-conv-10` and 4 in `samples4`).

Earlier per-operation breakdown (2026-12-24, before the `samples4` changes):

2026-12-24, 723 different samples: 327 of the first series, 257 random networks, and 139 single layers with 129 to 224 columns.

| | equal | of these with our own plan | different | refused |
|---|---|---|---|---|
| conv | 286 | 181 | 0 | 2 |
| conv 1x1 | 115 | 34 | 0 | 0 |
| depthwise | 99 | 12 | 0 | 0 |
| max pool | 80 | 60 | 0 | 0 |
| average pool | 25 | 25 | 0 | 0 |
| add | 13 | 0 | 0 | 0 |
| concat | 11 | 2 | 0 | 0 |
| chains | 86 | 17 | 0 | 0 |
| branches | 6 | 1 | 0 | 0 |
| all | **721** | 332 | 0 | 2 |

- **First run** of the new version: 702 equal, 18 different, 3 refused. All samples of the new operations that were not refused were equal at once. The 18 were wide images, where our plans had limits from the largest values on the format page: the samples have up to 220 columns in the window of schedule D, 223 in C, 217 in depthwise and 226 in pooling, 53 (C) and 107 (max pooling) parts in x, and parts of 96 columns with few channels. The two other refusals were pooling with 8x8 windows.
- **Not covered by any sample here:** 16 bit values between two layers (`form=few16`), copy as an operation of its own (inside concat there are samples, with a new range too), average pooling with padding and more than one part, and images of more than 224 columns. They rest on the format page alone. Compare them before a run on the NPU.
- **Own plan.** The stock compiler picks one of many allowed plans and its rule is not known. `compare` tries all plans that our limits allow, and one more copy at the end. If another plan than ours gives the equal file, what we compile by default is not proven by a sample.
- **Taken from the sample:** the addresses, the places of the tensors between layers, and the two factors of an add, which are free. `compare` finds the factors by their form in the constants and does not print them; `checked.txt` has them in the plan. None of the 13 adds has our own factors.
- **Strictly equal: 675.** 31 samples have the tensors between the layers in other places, and 15 have the relocation records in another order. These do not count as exact for the device test. The numbers of the tensors in the patch list are free and not in the file, so they do not matter here.
- **Refused, 2:** an input range without 0 together with padding (`inrange-011`), and `few-conv-10`, which was equal before the check of all addresses: its padding at the bottom reaches into two parts, so as the page describes the block, the part before the last one reads one row more than the image has. Whether the hardware does that is not known. `compare` calls this one "different", because it finds no plan.
- `prepare.py` leaves out 27 more samples of the first series: 9 adds without a range, 15 with other operations, 3 with a kind of padding that the page does not describe, and those that the stock compiler refused.
- The samples were also used to find the format. So this is no test with new samples.

Checked with a stand-in for the driver, a library that takes the place of `ioctl` and is not in the repository: all fields of `LOAD` and `SUBMIT`, every address word, and the conversion between NHWC and the order of the NPU. It answered with results of the software reference. The runs on the tablet came later.

The NPU rounds in both steps: this fits every byte of the 25 networks, and it is the default of the reference. `npuc check` compares with four kinds of rounding and prints all. It fails if a byte differs by more than 1 from the best one.

## On the tablet

```
examples/on-device.sh pack OUT target/aarch64-unknown-linux-musl/release/npuc ntc.tar.gz
```

Copy `ntc.tar.gz` to the tablet, then there:

```
tar xzf ntc.tar.gz && cd ntc
./on-device.sh dry     # compile and compare the hashes, does not touch the NPU
./on-device.sh         # ten networks, stops at the first error
```

`CASES="addr-001 concat-001"` in the environment of both calls takes other networks. It runs only networks that are exactly equal to a sample, each with five inputs, and stops at a wrong result, a time above 30 s, or a new kernel message about the SMMU or the NPU.

## Licence

AGPL-3.0-only, see [LICENSE](LICENSE). `src/uapi.rs` has the ioctl definitions of `npu/qcom_npu_accel.h` and stays under MIT, like that header.
