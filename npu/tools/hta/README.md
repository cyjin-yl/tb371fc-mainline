# Compiled networks as samples, without Android and without the NPU

`htagen` lets the stock `libhta_hexagon_runtime.so` compile a network that we describe, on Fedora on the tablet, and saves everything the library would have sent to the NPU driver. It is for work on an open compiler: change one thing in the network, look at what changes in the output.

Clean room: the library is only called through its exported functions. Nobody disassembles, traces or decompiles it. The library, `linker64` and the bionic files are the owner's private copies. They and the recordings never go into git. Neither does compiled output, only the descriptions (`specs.py`).

| File | What it does |
|---|---|
| `htagen.c` | bionic program: reads `net.txt` and `data.bin`, calls the library, plays `/dev/ion` and `/dev/msm_npu` itself |
| `stubs.c` | `liblog.so` that writes to stderr, and `libcdsprpc.so` that refuses everything |
| `build.sh` | builds both with the tablet's own gcc, no NDK |
| `run.sh` | runs `htagen` in a sandbox (bubblewrap): empty `/dev`, no network, nothing of the root file system |
| `htasample.py` | one sample or a corpus from JSON descriptions |
| `specs.py` | the descriptions of the corpus |
| `ntformat.py` | our own encoder: writes conv, depthwise, max and average pooling, add, concat and networks of these in the format of [npu-network-format.md](../../../docs/npu-network-format.md). Needs no vendor file. Its output has not run on the NPU yet |
| `ntcheck.py` | compares `ntformat.py` with a corpus, byte for byte: `./ntcheck.py CORPUSDIR [-v]` |
| `recorded.py` | the check against the recordings from stock Android |

## One sample

On the tablet, as the normal user, in this directory (first once `./build.sh`):

```
./htasample.py OUTDIR '{"inputs": [[8,8,32]], "layers": [{"op": "conv", "k": [3,3], "out": 32}]}'
```

It takes about 0.1 s and prints the result as JSON. Exit status 0: compiled. A third argument `9` puts the library's detailed log into `OUTDIR/log.txt`. `HTA_LIB` names the directory with the private files, default `~/npu-replay/hta/hta-lib`.

Keys of the description:

| Key | Values | Default |
|---|---|---|
| `inputs` | list of `[height, width, depth]` | |
| `in_range`, `in_ranges` | `[min, max]` for all inputs; `{"0": [min, max], ...}` by input | `[0, 1]` |
| `layers` | list of layers; tensors are numbered: inputs first, then one per layer | |
| `op` | `conv`, `dwconv`, `maxpool`, `avgpool`, `add`, `concat`, or a name from `./run.sh -l` | |
| `from` | input tensors of the layer, by number | the layer before |
| `k`, `stride` | `[height, width]` | `[3,3]`, `[1,1]`; pools `[2,2]`, `[2,2]` |
| `pad` | `same`, `valid`, `na`, `mirror_reflect`, `mirror_symmetric`, `same_caffe` | `same`; add and concat `na`. `na` is number 0 of the library ("not applicable"); for the other operations it gives the same as `valid` |
| `out`, `mult` | output depth of `conv`; depth multiplier of `dwconv` | input depth, 1 |
| `weights`, `bias` | contents, see below. Weights are bytes, order height, width, input depth, output depth. Bias is int32. | `random:5`, `random:6` |
| `w_range`, `b_range`, `out_range` | `[min, max]`. The zero point follows from the range. `add` without `out_range` leaves the range to the library. | `[-1,1]`, `[-1,1]`, `[-4,4]` |
| `axis` | of `concat`: 1 height, 2 width, 3 depth | 3 |
| `args`, `shape` | only for operations by name: the inputs in the library's order and the output `[h,w,d]`, see `specs.py` | |
| `runs` | `false`: compile only | `true` |

Contents: `random:SEED`, `all:VALUE`, `one:INDEX:VALUE:OTHERS`, `count:SHIFT` (byte `index >> SHIFT`), or a JSON list that is repeated.

Files of a sample:

| File | Content |
|---|---|
| `network.bin` | the network buffer up to the size given at load |
| `result.json` | return codes; `buffers` mapped before the load (NPU address, size, number of the `blob`); `load` with `iova`, `size`, `first` (first_block_size), `flags`, `layers`; `load_patches` with `value`, `chunk` (chunk_id), `isize` (instruction_size), `vbits` (variable_size), `shift`, `loc` (loc_offset); `exec` with the patches of each run |
| `blob-1-N.bin` | contents of a buffer. In `exec`, the first number in `blobs` is the buffer before the run, the last one after it. |
| `trace-1.txt` | everything in the order it happened, format of [`npucap`](../capture/README.md). `npucap-check` reads it. |
| `net.txt`, `data.bin` | the input of `htagen` |
| `out-N.bin` | what the library returned for run N |

Three runs show the tensor layout: in run N byte i of the input tensor is `(i >> 8N) & 255`, and our NPU writes `(i >> 8N) & 255` to byte i of the output buffer. The three bytes together are the index. In the samples looked at so far (8x8x32, 8x5x32, 8x8x1, two inputs) both sides are plain height, width, depth.

NPU addresses are given out from the top, as the stock driver does after a boot, so equal descriptions give equal files. To see which words are addresses, put lines `iova ADDRESS` into `net.txt`, one per buffer in the order of `mapbuf`, and start `./run.sh OUTDIR`.

## A corpus

```
./specs.py > SPECS.jsonl
./htasample.py -c SPECS.jsonl CORPUSDIR
```

Any file with one description per line works; each needs a `name`. `CORPUSDIR/index.jsonl` has name, description and result of every sample. The corpus of `specs.py` has 378 samples in groups; `vary` and `value` say what differs from the first sample of the group, or from `base-001` for the convolutions.

## Checked (2026-12-23)

- **Same output as on Android.** `./recorded.py ~/npu-replay/npucap-hta WORKDIR` generates the four recorded networks (three convolutions, a chain of four layers) with the buffers at the recorded addresses. The networks, constants, input buffers, load and run arguments and patches are equal to the recordings, byte for byte. Not compared: a scratch buffer that the real NPU had written in an earlier run.
- **Repeatable.** Two passes over the first 345 samples gave the same bytes in every file.
- 354 of 378 samples compile.

Not checked: whether the samples give right results. None of them ran on the NPU.

## What the library refuses

| What | Result |
|---|---|
| `conv` with padding `mirror_reflect`, `mirror_symmetric` | -16, "create graph error" |
| `dwconv` with depth multiplier 2 | -16 |
| `concat` on height or width | -16. Depth works. |
| `QuantizedL2Pool_8`, `QuantizedLRN_8`, `QuantizedMaximum_8`, `QuantizedMinimum_8`, `SpaceToDepth_8`, `QuantizedFlatten`, `QuantizedSlice_8`, `Transpose_8`, `QuantizedChannelShuffle_8`, `QuantizedGroupedConv2d_8x8p32to8`, `QuantizedDilatedConv2d_8x8p32to8`, `SuperFC_8x8p32to8`, `Supernode_8x8p32to8_ref` | -16, the log says "unsupported op" |
| `QuantizedSoftmax_8`, `DepthToSpace_8`, `QuantizedReshape`, `QuantizedPad_8`, `QuantizedTransposeConv2d_8x8p32to8` | -16 without "unsupported op". Tried once, alone in a network, with arguments from memory: they may work with other arguments or next to other layers. |
| `QuantizedConv2d_8x8to32` | the library crashes; the output description was for 8 bits, so the fault may be ours |

Compiled: convolution, depthwise convolution, max and average pool, add, sub, mul, concat (depth), `QuantizedRelu_8`, `QuantizedReluX_8`, `QuantizedClamp_8`, `QuantizedSigmoid_8`, `QuantizedTanh_8`, `QuantizedHardSwish_8`, `QuantizedSwish_8`, `QuantizedPRelu_8`, `Requantize_8to8`, `QuantizedResizeBilinear_8`, `ResizeNearestNeighbor_8`, `Supernode_8x8p8to8`. The other names in the table of the library were not tried.

## What cost time

- The library looks up `remote_mmap64`, `remote_munmap64`, `remote_handle_control` and `remote_session_control` in `libcdsprpc.so` and does not start without them. It does not call them for these networks.
- All input tensors are outputs of **one** `INPUT` node. With two `INPUT` nodes it compiles, and the run complains about the number of inputs.
- `teardown` waited for ever once in some hundred runs, so `htagen` leaves without it.
- The warning about `/linkerconfig/ld.config.txt` is harmless.
