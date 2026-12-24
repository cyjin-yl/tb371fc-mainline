# npuc: open network compiler for the NPU230 (SM8250)

Turns a small graph of 8 bit layers into a network for the NPU firmware: the network file, the constants and the list of addresses to patch. It can also run the network through our driver (`/dev/accel/accel0`), and compute the same graph in software.

State: the files are equal to those of the stock compiler for 722 of 723 samples, the other one is refused, see "Results". The samples go up to 224 columns. 25 networks have run on the NPU (2026-12-24, `examples/on-device.sh`), with every output byte equal to the software reference: convolution, depthwise convolution, max and average pooling, add, concat, branches, and images wider than 128 columns. **16 bit values between two layers and copy as an operation of its own have not run on the NPU yet.** It needs a driver that sends the load flags, see [`docs/npu.md`](../../docs/npu.md), "The open compiler on the tablet".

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
npuc reference GRAPH INPUT OUTPUT   run in software; several inputs: file names with commas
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

Each layer reads the result of the line above. For branches, tensors have names, and `from=` says what a layer reads:

```
input name=image size=8,8,32 range=0,1
conv name=a from=image kernel=1,1 stride=1,1 padding=same channels=32 weights=w0 bias=b0 weight_range=-1,1 out_range=-4,4
conv name=b from=a kernel=3,3 stride=1,1 padding=same channels=32 weights=w1 bias=b1 weight_range=-1,1 out_range=-4,4
add name=sum from=a,b out_range=-8,8
avgpool name=small from=sum kernel=3,3 stride=1,1 padding=same
concat from=sum,small
```

- `avgpool` takes the mean of the real values in the window, so padding does not count. `copy` has only an optional `out_range=`. `add` has two inputs of the same size and needs `out_range=`. `concat` has two or more, and its range includes those of all inputs.
- There can be several `input` lines, before the layers. The last layer makes the output, and every other result must be read by somebody.

- `size` is height, width, channels. A range says which real numbers the bytes 0 and 255 stand for.
- Weight files are bytes: `[kh][kw][in][out]`, for depthwise `[kh][kw][channel]`. File names are relative to the graph.
- Bias files are little endian `f32`. With `bias_range=MIN,MAX` they are `i32`, and the full integer range stands for that range (as in the stock interface).
- `form=few` on a first convolution with 1 to 15 input channels takes the form with planes as input, 3 bytes instead of 32 for each point of an RGB image. It rounds twice (16 bits, then 8 bits), so some results differ by 1 from the normal form; `reference` does the same. Without it the normal form is used.
- `form=few16` is the same with one layer less: the depthwise convolution or max pooling that follows reads the 16 bit values itself.
- `plan=...` fixes the free decisions of a layer (`compile` prints them; with `/` between them if the layer needs several steps, such as the copies of a concat). Without it the compiler takes the plan with the fewest parts.

As a library: `npuc::compile(&Graph)`, `npuc::lower` (graph to layers of the file), `npuc::reference::run`, `npuc::drm::Device`.

## Supported

| | |
|---|---|
| Operations | convolution, 1x1 convolution, depthwise convolution, max pooling, average pooling with and without padding, copy with another range, add, concat in depth |
| Networks | chains and branches, up to 10 layers in the file |
| Padding | `same`, `valid` |
| Kernel | up to 49 values (7x7); max pooling 64, average pooling without padding 168, convolution with schedule B 315 |
| Width of the input | up to 224 (500 with `form=few`), cut into parts next to each other in x where needed |
| Input channels | 1 or more; 1 to 15 also as planes (`form=few`, `form=few16`) |
| Schedules | A, B, C, and D for 1x1 with many outputs |
| Channels | depthwise, pooling and copy up to 256 |

Everything else stops with a message that names the layer and the reason: other operations or fields, larger kernels, wrong sizes of the weight or bias files, padding when the input range does not include 0, a range that needs factors that do not fit. The limits are the sizes of the local memories and the largest values in the format page, not known limits of the hardware. The full list is in `src/plan.rs` and `src/few.rs`.

Between layers a tensor can have a few extra columns, if the width is not a multiple of the number of parts. The output of the network, the inputs of an add and the parts of a concat never have them. If the last layer cannot do without (223 columns, 3x3), one more copy follows it.

`reference` computes the layers of the file, with the copies and the ranges that the compiler adds. So it shows the rounding of these, but a mistake in `src/lower.rs` would be in both. The tests check small examples by hand.

Not supported: an add of the result of a layer with itself (of an input of the network it works), groups, dilation, depth multiplier, batches, 16 bit inputs and outputs, compressed weights, and what the format page lists under "Not covered".

## Results

`examples/prepare.py` turns the sample directories of `npu/tools/hta/htasample.py` into graphs. `compare` compiles them and compares network, constants, load arguments and load patches byte for byte. Addresses are taken from the sample, because they differ in every run.

```
examples/prepare.py CORPUS OUT
cargo run --release --example compare OUT/*
```

2026-12-24, 723 different samples: 327 of the first series, 257 random networks, and 139 single layers with 129 to 224 columns.

| | equal | of these with our own plan | different | refused |
|---|---|---|---|---|
| conv | 287 | 181 | 0 | 1 |
| conv 1x1 | 115 | 34 | 0 | 0 |
| depthwise | 99 | 12 | 0 | 0 |
| max pool | 80 | 59 | 0 | 0 |
| average pool | 25 | 25 | 0 | 0 |
| add | 13 | 0 | 0 | 0 |
| concat | 11 | 2 | 0 | 0 |
| chains | 86 | 17 | 0 | 0 |
| branches | 6 | 1 | 0 | 0 |
| all | **722** | 331 | 0 | 1 |

- **First run** of the new version: 702 equal, 18 different, 3 refused. All samples of the new operations that were not refused were equal at once. The 18 were wide images, where our plans had limits from the largest values on the format page: the samples have up to 220 columns in the window of schedule D, 223 in C, 217 in depthwise and 226 in pooling, 53 (C) and 107 (max pooling) parts in x, and parts of 96 columns with few channels. The two other refusals were pooling with 8x8 windows.
- **Not covered by any sample here:** 16 bit values between two layers (`form=few16`), copy as an operation of its own (inside concat there are samples, with a new range too), average pooling with padding and more than one part, and images of more than 224 columns. They rest on the format page alone. Compare them before a run on the NPU.
- **Own plan.** The stock compiler picks one of many allowed plans and its rule is not known. `compare` tries all plans that our limits allow, and one more copy at the end. If another plan than ours gives the equal file, what we compile by default is not proven by a sample.
- **Taken from the sample:** the addresses, the places of the tensors between layers, and the two factors of an add, which are free. `compare` finds the factors by their form in the constants and does not print them; `checked.txt` has them in the plan. None of the 13 adds has our own factors.
- **Strictly equal: 676.** 31 samples have the tensors between the layers in other places, and 15 have the relocation records in another order. These do not count as exact for the device test. The numbers of the tensors in the patch list are free and not in the file, so they do not matter here.
- **Refused, 1:** an input range without 0 together with padding.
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
