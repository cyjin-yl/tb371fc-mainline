# GGUF execution on the TB371FC NPU230

[The plugin](../npu/ggml-backend/) and [the Vulkan patch series](../upstream-patches/ggml/) are independent. The plugin uses ggml's native GGUF block decoders, the public Rust API of [npuc](../npu/compiler/), and the Linux accel driver. No proprietary inference runtime or Mesa replacement is involved.

## Build and load

Use the same ggml source and build configuration as the application. The plugin includes the internal backend ABI header. The tested revision is ggml-org/ggml `1b7fc2e968acd728a254926a97e673ce375e0942` (backend API 3). A vendored copy in llama.cpp or transcribe-cpp may differ. Rebuild against that copy. A host needs a loadable ggml backend interface and a matching shared ggml-base.

~~~sh
export GGML_SRC=/absolute/path/to/ggml
cd npu/ggml-backend
cargo test --manifest-path npuc-ffi/Cargo.toml --offline --locked
./build.sh host
(cd build-host/bin && GGML_QCOM_NPU_REFERENCE=1 ./ggml-npu-test ./libggml-qcom-npu.so verify)
rustup target add aarch64-unknown-linux-gnu
./build.sh aarch64
~~~

Use CMake 3.22+, Ninja, a C++17 compiler, Rust with edition 2024 support, and GNU AArch64 cross compilers for the tablet. The AArch64 build targets Armv8.2-A with dot product and FP16. Use the executable, plugin and matching `libggml{,-base,-cpu}.so.1` from the same bin directory. In that directory on the tablet run

~~~sh
timeout 30 ./ggml-npu-test ./libggml-qcom-npu.so verify
timeout 30 ./ggml-npu-test ./libggml-qcom-npu.so
~~~

For an application calling `ggml_backend_load_all()`, set `GGML_BACKEND_PATH` to the absolute plugin filename. An embedding can call `ggml_backend_load(path)` directly, initialize the registered accelerator and pass it before CPU to `ggml_backend_sched_new`. Shared CPU buffers keep the original weights available for decode. A host that enumerates only GPUs will not select this ACCEL device. The test explicitly checks the scheduler's assigned backend for each node. The environment switch above is opt-in software execution for development. Without it the plugin needs a readable and writable `/dev/accel/accel0` and reports execution errors to ggml.

## Data path and limits

- Contiguous two-dimensional F32 activations use M rows. M from 16 through 224 is eligible. Larger batches stay on CPU because the compiler limits convolution input width to 224. K and N must be multiples of 32 in 32..1024, with K divisible by 256 for Q4_K. Explicit matrix scales, broadcast arithmetic, unsupported types, strides and other sizes stay on CPU. These limits keep a single 1×1 convolution within the selected shape family. M=1 goes to ggml-cpu on Kryo 585. The CPU chooses its own kernel and precision. There is no forced W4A16 implementation.
- The first use of a weight/shape pair decodes each GGUF row once with ggml's `to_float` callback. A row is one output channel. The plugin divides by that channel's absolute maximum over 127, rounds and adds 128, and transposes to [1,1,K,N]. It treats the M input tokens as spatial positions [1,M,K] and quantizes each with its own step. After the convolution it restores the channel and token steps. An output at either byte rail may have clipped. The CPU checks 16 adjacent channels at a time. For an isolated rail value it recomputes one dot from the integer codes. With multiple rail values in a block, it recomputes the block using contiguous weight reads, replacing only the clipped candidates. The integration test reports separate sparse and dense saturation timings.
- Native ADD and SUB share an input scale spanning the sum of the two absolute peaks. MUL uses separate input scales. Binary scale sums and products use F64 through rescaling to avoid intermediate overflow. GELU and SiLU use the 64-segment cubic LUT with a quarter-octave input range and an asymmetric output range. ReLU uses the native clamp. Each operation returns F32 to ggml. Conversion and submission costs matter for small matrices. If an activation tensor has a non-finite input or an absolute value above 65536, the plugin computes that unary operation in F32 on the host. This decision happens after scheduling and leaves other nodes eligible for the accelerator.
- Each stream keeps eight recently used plans. The key includes operation, shape, GGUF format and the LUT range where applicable. The cache compares all packed bytes, including scales, directly against the matching candidates. It retains an owned copy so that an in-place weight change cannot reuse a stale plan. The compiler checks transfer bounds. The plugin checks the compiled network and constants hash before the first device load. Plans share the driver's single open device and retain loaded buffers until eviction. No compilation occurs in the repeated identical forward passes tested here. A different shape, a range change, replaced weights or eviction can cause a miss.
- A8W8 is implemented. The C precision enum reserves A16W8 and rejects that request. Wave 6 adds wider operations to npuc. Enabling them here also requires 16-bit input and output packing, corresponding reference checks and precision-specific cached plans.

## Measurements on 2026-12-26

Crater x86_64 used Rust 1.91.1. Rust tests cover eviction, range identity, overflow of normalization factors and invalid buffer lengths. The integration test uses deterministic ggml-quantized weights, M=32, K=256, N=64, with a 16× spread of channel amplitudes. The FP32 comparison uses ggml-cpu on the same dequantized weights. The block is linear, same-shape ADD, then GELU. Linear and block cosine limits are 0.999 and 0.998 respectively, with relative L2 below 0.06. The software run compares graph evaluation with npuc's planned reference. Its linear/block cosines were 0.9998955/0.9996001 (Q8_0), 0.9998806/0.9995383 (Q4_0) and 0.9998970/0.9995577 (Q4_K).

On the physical Lenovo TB371FC, Linux 7.3.10-tb371fc, SELinux Enforcing, verify mode compared raw accelerator bytes to the planned npuc reference before dequantization. In the original M=32 and pointwise cases, all 63,488 bytes matched, including an in-place weight replacement with all-ones inputs and weights, SUB, MUL, ReLU and SiLU. The first two runs of each linear and block case account for 49,152 bytes, the three replacement runs for 6,144 and four pointwise outputs for 8,192. M=1 scheduled entirely on CPU. Kernel journal deltas showed zero error-priority entries, zero SMMU faults and zero new SELinux denials. The temporary test directory was removed immediately after execution.

| GGUF | Linear cosine | Block cosine | Block relative L2 | Linear ms | Linear GMAC/s | Block ms | M=1 CPU block ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| Q8_0 | 0.9998955 | 0.9996001 | 0.028286 | 0.3922 | 1.3368 | 0.9159 | 0.0047 |
| Q4_0 | 0.9998806 | 0.9995383 | 0.030397 | 0.3048 | 1.7199 | 0.7942 | 0.0062 |
| Q4_K | 0.9998971 | 0.9995567 | 0.029802 | 0.2562 | 2.0466 | 0.7680 | 0.0060 |

Times are arithmetic means of ten warm scheduler calls after one warm-up, with verification disabled. Linear GMAC/s counts M×K×N multiply-accumulates per call and includes host conversion. The small synthetic graphs exercise dispatch and correctness. They establish neither a full-model speedup nor a desktop frame-time guarantee. Keeping this workload off Vulkan avoids the GPU contention observed in [ASR tests](asr-gpu.md). GNOME frame pacing, llama.cpp and transcribe-cpp end-to-end performance were not measured here.

A second run against the Wave 6 compiler at `ef70f4719e10` exercised the A8W8 backend after the range and width fixes. M=224 added 28,672 verified Q8_0 bytes (92,160 total, zero differences). M=225, 255 and 256 ran on CPU. The in-place ReLU, GELU and SiLU cases above 65536 passed. Warm M=32 linear times were 0.5261, 0.3482 and 0.4402 ms (0.9966, 1.5058 and 1.1911 GMAC/s) for Q8_0, Q4_0 and Q4_K respectively. Block times were 1.0428, 0.8919 and 1.0643 ms. The table above records the earlier run. CPU scheduling and system load vary between runs.

The [ggml Vulkan series](../upstream-patches/ggml/README.md) implements packed 16-bit row reads, conservative feature-based scheduling and the A6xx Turnip shared reduction choice. See its README for the pinned checks and the provenance of the earlier 99 to 54 ms/token measurement.

## Repeating a packed weight lookup

After the host build, run `cmake --build build-host --target ggml-npu-cache-bench` and `build-host/bin/ggml-npu-cache-bench` from `npu/ggml-backend`. This optional target links the same Rust cache and ggml quantizers as the plugin and needs no accelerator. For each format and shape, it reuses an identical buffer at another address, modifies the last payload byte and then a scale byte in place, and checks the compilation count after restoring the original bytes. It reports the median warm lookup time across 11 batches. These timings exclude cold compilation, input conversion and graph execution. Run `ggml-npu-test` separately for end-to-end scheduler measurements.
