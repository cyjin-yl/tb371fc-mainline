# Vulkan on Turnip, Adreno 650

Apply in filename order to [ggml 1b7fc2e968ac](https://github.com/ggml-org/ggml/commit/1b7fc2e968acd728a254926a97e673ce375e0942). Both changes are for ggml. No change to Mesa or the system Vulkan loader is needed to apply them. Neither patch has been sent upstream.

1. The Vulkan 1.2 feature `storageBuffer8BitAccess` controls byte storage independently of integer arithmetic. The lazy pipeline loader lets the scheduler decline byte tensors and quantized operations before creating an illegal shader. The exception is `GET_ROWS` on Q4_0, Q8_0 and Q4_K. Their existing packed 16-bit block views preserve each scale, signed byte and nibble. A dword-only array would need special handling for the 18- and 34-byte strides. Disable the internal integer dot and cooperative matrix 2 paths that can introduce byte buffers. Other quantized matrix products and conversions fall back to another backend on these devices. This conservative policy can cost throughput.
2. Select shared-memory reductions through ggml's existing subgroup flag only for Mesa Turnip with a generation-6 device ID. The existing proprietary-driver workaround is independent. [The tablet ASR experiment](../../docs/asr-gpu.md) measured 99 and 54 ms/token by masking the feature in the driver. Those numbers predate these patches. The register-pressure hang and integer-dot miscompile are separate [Mesa issues](../../docs/mesa-upstream.md).

## Reproduce in a clean checkout

~~~sh
series=/absolute/path/to/upstream-patches/ggml
git apply --check "$series"/*.patch
git am "$series"/*.patch
cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release -DGGML_VULKAN=ON -DGGML_NATIVE=OFF
CMAKE_BUILD_PARALLEL_LEVEL=3 cmake --build build --target vulkan-shaders-gen ggml-vulkan
cd src/ggml-vulkan/vulkan-shaders
set -e
for q in Q4_0 Q8_0 Q4_K; do
    for d in float float16_t; do
        f="/tmp/$q-$d.spv"
        glslc --target-env=vulkan1.2 -O -DDATA_A_$q=1 -DB_TYPE=int -DD_TYPE=$d -DFLOAT_TYPE=float get_rows_quant.comp -o "$f"
        spirv-val --target-env vulkan1.2 "$f"
        spirv-dis "$f" -o "$f.txt"
        if grep -E '8BitAccess|SPV_KHR_8bit_storage' "$f.txt"; then exit 1; fi
    done
done
~~~

Crater x86_64 passed the patch application check and all six compile, validation and capability checks. The F32 variants declare only Shader and StorageBuffer16BitAccess. The pinned upstream uses runtime Shaderc compilation. Building the metadata generator alone does not validate SPIR-V.

Crater built both x86_64 targets, including the pinned Shaderc dependency. An additional Vulkan GET_ROWS check read indices 4, 1, 0 and 3 from five rows and compared F32 output with the ggml CPU decoder. Maximum absolute error was zero for Q4_0 and Q8_0 (K=96, deliberately odd block counts) and Q4_K (K=512). This used Mesa Lavapipe with LLVM 20.1.2 under qemu-x86_64 -cpu max. Native Lavapipe on the Xeon E5-2650 aborted in LLVM instruction selection for a half load. The SPIR-V checks above ran natively. No patched Vulkan driver or GPU workload ran on the tablet.
