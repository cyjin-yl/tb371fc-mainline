# Cohere Transcribe 2.0 on the GPU and the NPU

Measured 2026-12-24/25 on the tablet (image `std1`, Fedora 45, Mesa 26.3.2, `transcribe-cpp` 0.6.0 with ggml Vulkan).

**Result.** The model runs on the GPU and makes no more errors there than on the CPU, but only with a patched Mesa. For the 2B model the GPU is no faster overall than four CPU cores, and the desktop stutters meanwhile. So `tools/asr` offers the 2B model on the CPU only. The NPU does not win clearly either.

## Why the GPU hung

The first run with Fedora's Mesa hung the GPU (one hangcheck; the desktop recovered). It was not a long job that needs a longer time limit, and neither the kernel nor ggml is at fault. Three things go wrong, two of them in Mesa's shader compiler:

| Problem | Effect | Fix |
|---|---|---|
| Register limit twice too high at double thread size | GPU hang (as Mesa issues 15881 and 16214) | [0001](../tools/asr/mesa/0001-ir3-register-limit.patch); merged upstream as MR 45517, not in 26.3 |
| Integer dot product reads its accumulator wrongly | garbage | Mesa issue 17155, open. `GGML_VK_DISABLE_INTEGER_DOT_PRODUCT=1` avoids it at no cost in speed; the runs below used the workaround patch from that issue |
| Byte loads from storage buffers, which the GPU cannot do. **Not a Mesa bug:** the driver does not offer `storageBuffer8BitAccess`, ggml's shaders use it anyway | wrong token embeddings | [0002](../tools/asr/mesa/0002-8-bit-ssbo-loads.patch), ours, for tests only; the fix belongs in ggml |

Since the first fix: about 16 runs, no new fault, GNOME Shell kept running. The patched driver was used only through `VK_DRIVER_FILES`; the system's Mesa is unchanged. The proper way is MR 45517 in Mesa 26.3 or Fedora. What to send where: [mesa-upstream.md](mesa-upstream.md).

## Speed on the tablet

RTF is time divided by length of the audio; below 1 is faster than real time. Nine runs over eight clips (4 of ours in chat style, 4 of the samples).

| Model | Where | RTF | Errors on the 4 samples | Memory |
|---|---|---|---|---|
| nano Q8_0 | CPU, 4 threads | 0.134 (4.7 s clip) | 81/354 | |
| nano Q8_0 | GPU | 0.51 (4.7 s clip) | 81/354 | 0.5 GB on the GPU |
| 2B Q4_K_M | CPU, 4 threads | 0.784 | 43/354 | 1.6 GB peak |
| 2B Q4_K_M | CPU, 2 threads | 1.051 | 43/354 | 1.6 GB peak |
| 2B Q4_K_M | GPU | 0.757 | 43/354 | 0.16 GB, plus 1.4 GB on the GPU |

- 2B, 22.8 s clip: encoder 13.9 s on the CPU and 9.9 s on the GPU; decoder 0.8 s on the CPU and 3.9 s on the GPU. Encoder on the GPU and decoder on the CPU would be best, about 0.5; `transcribe-cpp` has no switch for that.
- The decoder is slow on the GPU because `subgroupAdd` is a loop there. Without it ([0003](../tools/asr/mesa/0003-subgroup-arithmetic-switch.patch), used in the GPU rows) it needs 54 instead of 99 ms per token (nano).
- Nano encoder, 478 ms: 74 % are the 8-bit matrix products, at about 60 G multiply-adds per second.
- **Desktop.** A small OpenGL client that draws all the time waits 1.3 ms (median) when idle and 29 ms during a run, at worst 280 ms with `GGML_VK_MAX_NODES_PER_SUBMIT=10` and 1280 ms with the default. More than half of its frames missed 8.3 ms.

## Quality

125 clips from public test sets, 1008 s, computed on a server CPU. Errors in characters (Chinese) or words (English):

| Model | FLEURS Chinese (50) | FLEURS English (25) | ASCEND, Chinese mixed with English (50) |
|---|---|---|---|
| X-ASR offline (now the first choice) | 7.1 % | 9.1 % | 10.9 % |
| Cohere nano Q8_0 | 5.6 % | 5.2 % | 16.1 % |
| **Cohere 2B Q4_K_M** | **3.6 %** | **3.9 %** | **9.2 %** |
| X-ASR, only clips without digits or `[UNK]` | 4.3 % | 6.3 % | 9.5 % |
| Cohere 2B, the same clips | 3.7 % | 3.4 % | 8.0 % |

X-ASR writes numbers as Chinese words, which counts as errors in the upper rows; the lower rows are the fair comparison. There the gain in Chinese is small, in English clear. Nano is not good enough for mixed speech and once repeated a character without end.

**As a second pass** behind the live captions (`listen.sh --cohere`, fed with the noisy sample at real speed): it kept up and corrected most of the first sentence. On the short noisy pieces it was not reliable: one became a sentence nobody said, one ended in an error. The captions therefore keep both versions. Give it whole recordings (`bench.sh cohere`) for the best text.

## Would the NPU pay for the encoder?

**No clear win, so no hybrid.**

- *Speed.* The largest 1x1 convolution that is byte-equal to a sample (102x214x96 to 128, 268 M multiply-adds) takes 1.93 ms per job, about 139 G/s, 2.3 times the GPU's rate. A 1024 to 256 layer on 4x4 takes 0.42 ms, nearly all of it overhead. Nano has about 193 such products, 1.8 ms each on the GPU. If all ran at the NPU's rate, the encoder would take about 0.3 instead of 0.48 s, before the conversion between float and 8 bit and the change of layout on both sides. That is an estimate. No sample matches the real layer sizes, so these were not run.
- *Precision of the weights.* Nano with one scale per weight tensor in the encoder (290 tensors, computed on a CPU): 5.8 %, 5.4 % and 17.8 % errors, and one clip without a result, against 5.6 %, 5.2 % and 16.1 %. One scale per output channel costs nothing (5.6 %, 5.2 %, 16.2 %).
- *Precision of the inputs.* The inputs also need one range per tensor. Their signal-to-noise ratio falls from 40-47 dB to 16-39 dB, worst in the feed-forward layers. The effect on the text was not measured.
- Sharing buffers between GPU and NPU works in the driver, so the copy itself is not the obstacle.
