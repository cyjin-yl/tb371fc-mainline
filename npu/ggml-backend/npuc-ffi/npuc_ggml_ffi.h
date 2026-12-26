// SPDX-FileCopyrightText: 2026 cyjin-yl
// SPDX-License-Identifier: AGPL-3.0-only
#pragma once
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

typedef struct NpucCache NpucCache;
typedef struct NpucPlan NpucPlan;
enum npuc_precision { NPUC_A8W8, NPUC_A16W8 };
enum npuc_format { NPUC_Q8_0, NPUC_Q4_0, NPUC_Q4_K };
enum npuc_op { NPUC_ADD, NPUC_SUB, NPUC_MUL, NPUC_GELU, NPUC_SILU, NPUC_RELU };
typedef void (*npuc_decode_row)(const void *, float *, int64_t);

// One exclusive cache per stream. Plans are borrowed until the next compile
// or destruction. All array lengths below are element counts. Compile returns
// NULL on error. Pass the ggml to_float callback for exactly the given format.
NpucCache *npuc_cache_new(uint32_t precision);
void npuc_cache_free(NpucCache *);
uint64_t npuc_compile_count(const NpucCache *);
NpucPlan *npuc_compile_linear_q8(NpucCache *, uint32_t m, uint32_t k, uint32_t n, uint32_t format,
                                 const void *weights, size_t bytes, npuc_decode_row decode);
NpucPlan *npuc_compile_elemwise_op(NpucCache *, uint32_t op, uint32_t m, uint32_t n);
NpucPlan *npuc_compile_lut_activation(NpucCache *, uint32_t op, uint32_t m, uint32_t n, float radius);

// x and optional y are contiguous float matrices. Output may alias either input.
// Optional raw receives the same output before dequantization. Return 0 on success.
typedef int npuc_runner(NpucPlan *, const float *x, size_t nx, const float *y, size_t ny, float *out,
                        size_t count, uint8_t *raw, size_t raw_count);
npuc_runner npuc_run_accel0;
npuc_runner npuc_run_reference; // with compiled layer plans
npuc_runner npuc_run_graph;     // standalone software graph
#ifdef __cplusplus
}
#endif
