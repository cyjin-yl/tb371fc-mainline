# npuc: open network compiler for the NPU230 (SM8250)

Turns a small chain of 8 bit layers into a network for the NPU firmware: the network file, the constants and the list of addresses to patch. It can also run the network through our driver (`/dev/accel/accel0`), and compute the same graph in software.

State: the files are equal to those of the stock compiler for 514 of 520 samples, the other 6 are refused, see "Results". No sample is wider than 128 columns, so larger images rest on the format page alone. Ten of these networks have run on the NPU (2026-12-24, `examples/on-device.sh`), with every output byte equal to the software reference. It needs a driver that sends the load flags, see [`docs/npu.md`](../../docs/npu.md), "The open compiler on the tablet".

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
npuc compile GRAPH OUT-DIR          write network.bin, constants.bin, patches.txt; print plans and hash
npuc reference GRAPH INPUT OUTPUT   run in software
npuc run GRAPH INPUT OUTPUT HASH    run on the NPU
npuc check GRAPH HASH               run on the NPU with five test inputs and compare with software
```

Input and output files are NHWC bytes. `run` and `check` want the hash of the network (from `compile`), so that nobody starts another network than the one that was checked. **Only run a network that `compare` found equal to a sample.** A wrong address in a network can write to a wrong place, and the driver cannot check it.

A graph is a text file, one line for each layer, `#` starts a comment:

```
input size=8,8,32 range=0,1
conv kernel=3,3 stride=1,1 padding=same channels=32 weights=w0 bias=b0 weight_range=-1,1 out_range=-4,4
depthwise kernel=3,3 stride=1,1 padding=same weights=w1 bias=b1 weight_range=-1,1 out_range=-4,4
maxpool kernel=2,2 stride=2,2 padding=valid
```

- `size` is height, width, channels. A range says which real numbers the bytes 0 and 255 stand for.
- Weight files are bytes: `[kh][kw][in][out]`, for depthwise `[kh][kw][channel]`. File names are relative to the graph.
- Bias files are little endian `f32`. With `bias_range=MIN,MAX` they are `i32`, and the full integer range stands for that range (as in the stock interface).
- `form=few` on a first convolution with 1 to 15 input channels takes the form with planes as input, 3 bytes instead of 32 for each point of an RGB image. It rounds twice (16 bits, then 8 bits), so some results differ by 1 from the normal form; `reference` does the same. Without it the normal form is used.
- `plan=...` fixes the free decisions of a layer (`compile` prints them). Without it the compiler takes the plan with the fewest parts.

As a library: `npuc::compile(&Graph)`, `npuc::reference::run`, `npuc::drm::Device`.

## Supported

| | |
|---|---|
| Operations | convolution, 1x1 convolution, depthwise convolution, max pooling; chains of 1 to 5 of them |
| Padding | `same`, `valid` |
| Kernel | up to 49 values (7x7) |
| Width of the input | up to 224, cut into parts next to each other in x where needed |
| Input channels | 1 or more; 1 to 15 also as planes (`form=few`) |
| Schedules | A, B, C, and D for 1x1 with many outputs |
| Channels | depthwise and max pooling up to 256 |

Everything else stops with a message that names the layer and the reason: other operations or fields, larger kernels, wrong sizes of the weight or bias files, padding when the input range does not include 0, a range that needs factors that do not fit. The limits are the sizes of the local memories and the largest values in the format page, not known limits of the hardware. The full list is in `src/plan.rs` and `src/few.rs`.

If the output width is not a multiple of the number of parts, the last part computes a few columns too many. They are in the output buffer (`output_width` in `Compiled`) and are left out when the result is read.

Not supported: average pooling, add, concat, groups, dilation, depth multiplier, batches, 16 bit values, compressed weights.

## Results

`examples/prepare.py` turns the sample directories of `npu/tools/hta/htasample.py` into graphs. `compare` compiles them and compares network, constants, load arguments and load patches byte for byte. Addresses are taken from the sample, because they differ in every run.

```
examples/prepare.py CORPUS OUT
cargo run --release --example compare OUT/*
```

2026-12-24, 520 different samples: 263 of the first series and 257 random networks.

| | equal | of these with our own plan | different | refused |
|---|---|---|---|---|
| conv | 230 | 177 | 0 | 4 |
| conv 1x1 | 60 | 31 | 0 | 0 |
| depthwise | 84 | 10 | 0 | 0 |
| max pool | 64 | 50 | 0 | 1 |
| chains | 76 | 12 | 0 | 1 |
| all | **514** | 280 | 0 | 6 |

What the equal samples cover of the newer parts:

| | samples | largest |
|---|---|---|
| parts in x, all operations | 22 | 128 columns, 8 parts |
| schedule D | 2 | one part in x |
| few channels as planes | 12 | 8x8 input, one part in x |
| 1 to 15 channels in the normal form | 3 | |

- **Not covered by any sample here:** images wider than 128 columns, the form for few channels with more than one part in x, and the plan that `form=few` chooses (whole slots of 32 columns, padding in memory). The samples of the format page for these cases no longer exist. Compare them before a run on the NPU.
- **Own plan.** The stock compiler picks one of many allowed plans and its rule is not known. `compare` tries all plans that our limits allow. For 280 samples our first choice is the same one. For the others another plan gives the equal file, and what we compile by default is not proven by a sample.
- **Strictly equal: 462.** In 30 samples the stock compiler puts the tensors between the layers in other places, and in 22 samples the relocation records have another order. `compare` takes both from a list of possibilities or from the addresses in the sample; these do not count as exact for the device test.
- **Refused, 6:** four kernels above 49 values, one input range without 0 together with padding, one chain of 6 layers.
- The first run had 4 more differences, all in depthwise layers. The place of the difference showed that the limit of 8 output buffers was ours and not from the page. It is 16 now.
- The samples were also used to find the format. So this is no test with new samples.

Checked with a stand-in for the driver, a library that takes the place of `ioctl` and is not in the repository: all fields of `LOAD` and `SUBMIT`, every address word, and the conversion between NHWC and the order of the NPU. It answered with results of the software reference. The runs on the tablet came later.

The NPU rounds in both steps: this fits every byte of the ten networks, and it is the default of the reference. `npuc check` compares with four kinds of rounding and prints all. It fails if a byte differs by more than 1 from the best one.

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

It runs only networks that are exactly equal to a sample, each with five inputs, and stops at a wrong result, a time above 30 s, or a new kernel message about the SMMU or the NPU.

## Licence

AGPL-3.0-only, see [LICENSE](LICENSE). `src/uapi.rs` has the ioctl definitions of `npu/qcom_npu_accel.h` and stays under MIT, like that header.
