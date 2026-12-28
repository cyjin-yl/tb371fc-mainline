// SPDX-FileCopyrightText: 2026 cyjin-yl
// SPDX-License-Identifier: AGPL-3.0-only
#include "ggml-alloc.h"
#include "ggml-backend.h"
#include "ggml-cpu.h"
#include "ggml.h"
#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <random>
#include <vector>

#define CHECK(c)                                                                                             \
    do {                                                                                                     \
        if (!(c)) {                                                                                          \
            std::fprintf(stderr, "line %d: %s\n", __LINE__, #c);                                             \
            std::exit(1);                                                                                    \
        }                                                                                                    \
    } while (0)
using Counter = uint64_t (*)(ggml_backend_t);
constexpr int k = 256, n = 64;
struct Metrics {
    double cosine, error;
};
Metrics compare(const float *a, const float *b, int len) {
    double ab = 0, aa = 0, bb = 0, err = 0;
    for (int i = 0; i < len; ++i) {
        ab += a[i] * b[i];
        aa += a[i] * a[i];
        bb += b[i] * b[i];
        err += (a[i] - b[i]) * (a[i] - b[i]);
    }
    return {ab / std::sqrt(aa * bb), std::sqrt(err / bb)};
}

// Run ggml-cpu with FP32 weights dequantized from the same GGUF blocks.
void exercise(ggml_backend_reg_t reg, ggml_backend_t npu, ggml_backend_t cpu, ggml_type fmt, int m,
              bool verify, bool block) {
    auto counter = [&](const char *key) {
        auto f = reinterpret_cast<Counter>(ggml_backend_reg_get_proc_address(reg, key));
        CHECK(f);
        return f(npu);
    };
    const auto before = counter("npuc_checked_bytes");
    ggml_context *ctx = ggml_init({4 << 20, nullptr, true});
    ggml_tensor *w = ggml_new_tensor_2d(ctx, fmt, k, n);
    ggml_tensor *x = ggml_new_tensor_2d(ctx, GGML_TYPE_F32, k, m);
    ggml_tensor *bias = ggml_new_tensor_2d(ctx, GGML_TYPE_F32, n, m);
    auto *buf = ggml_backend_alloc_ctx_tensors(ctx, cpu);
    CHECK(buf);
    ggml_backend_buffer_set_usage(buf, GGML_BACKEND_BUFFER_USAGE_WEIGHTS);
    std::mt19937 rng(371);
    auto sample = [&]() { return (int(rng() % 20001) - 10000) * 0.0001f; };
    std::vector<float> weights(k * n);
    for (int j = 0; j < n; ++j)
        for (int i = 0; i < k; ++i)
            weights[j * k + i] = sample() * std::ldexp(0.25f, -(j % 5));
    CHECK(ggml_quantize_chunk(fmt, weights.data(), w->data, 0, n, k, nullptr) == ggml_nbytes(w));
    for (int i = 0; i < k * m; ++i)
        static_cast<float *>(x->data)[i] = sample();
    for (int i = 0; i < n * m; ++i)
        static_cast<float *>(bias->data)[i] = 0.2f * sample();
    auto *mm = ggml_mul_mat(ctx, w, x);
    ggml_set_output(mm);
    auto *add = block ? ggml_add(ctx, mm, bias) : nullptr;
    auto *out = block ? ggml_gelu(ctx, add) : mm;
    auto *g = ggml_new_graph(ctx);
    ggml_build_forward_expand(g, out);
    ggml_backend_t streams[] = {npu, cpu};
    auto *sched = ggml_backend_sched_new(streams, nullptr, 2, GGML_DEFAULT_GRAPH_SIZE, false, true);
    CHECK(ggml_backend_sched_alloc_graph(sched, g));
    auto *want = m >= 16 && m <= 224 ? npu : cpu;
    CHECK(ggml_backend_sched_get_tensor_backend(sched, mm) == want);
    CHECK(ggml_backend_sched_get_tensor_backend(sched, out) == want);
    if (block)
        CHECK(ggml_backend_sched_get_tensor_backend(sched, add) == want);
    auto forward = [&]() { CHECK(ggml_backend_sched_graph_compute(sched, g) == GGML_STATUS_SUCCESS); };
    forward();
    const auto plans = counter("npuc_compilations");
    const int repeats = verify ? 1 : 10;
    auto start = std::chrono::steady_clock::now();
    for (int i = 0; i < repeats; ++i)
        forward();
    double ms =
        std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - start).count() / repeats;
    CHECK(counter("npuc_compilations") == plans);
    auto bytes = counter("npuc_checked_bytes") - before;
    CHECK(bytes == ((verify && want == npu) ? size_t(2 * m * n * (block ? 3 : 1)) : 0));

    auto *ref = ggml_init({4 << 20, nullptr, false});
    auto *rw = ggml_new_tensor_2d(ref, GGML_TYPE_F32, k, n);
    ggml_get_type_traits(fmt)->to_float(w->data, static_cast<float *>(rw->data), k * n);
    auto *rx = ggml_dup_tensor(ref, x), *rb = ggml_dup_tensor(ref, bias);
    std::memcpy(rx->data, x->data, ggml_nbytes(x));
    std::memcpy(rb->data, bias->data, ggml_nbytes(bias));
    auto *rmm = ggml_mul_mat(ref, rw, rx);
    auto *rout = block ? ggml_gelu(ref, ggml_add(ref, rmm, rb)) : rmm;
    auto *rg = ggml_new_graph(ref);
    ggml_build_forward_expand(rg, rout);
    CHECK(ggml_graph_compute_with_ctx(ref, rg, 1) == GGML_STATUS_SUCCESS);
    auto linear = compare(static_cast<float *>(mm->data), static_cast<float *>(rmm->data), m * n);
    auto final = compare(static_cast<float *>(out->data), static_cast<float *>(rout->data), m * n);
    std::printf("%s M=%d %s %s cos=%.7f linear=%.7f rel_l2=%.6f checked=%zu warm_ms=%.4f GMAC/s=%.4f\n",
                ggml_type_name(fmt), m, ggml_backend_name(want), block ? "linear+add+gelu" : "linear",
                final.cosine, linear.cosine, final.error, size_t(bytes), ms, 1e-6 * m * n * k / ms);
    CHECK(linear.cosine > 0.999 && final.cosine > 0.998 && final.error < 0.06);
    if (m == 32 && !block) {
        // Replace packed weights in place. Exercise one clipped channel per
        // 16 and all channels clipped, checking both recompiles and cache hits.
        std::fill_n(static_cast<float *>(x->data), k * m, 1.0f);
        for (int stride : {16, 1}) {
            std::fill(weights.begin(), weights.end(), 0.0f);
            for (int j = 0; j < n; j += stride)
                std::fill_n(weights.begin() + j * k, k, 1.0f);
            CHECK(ggml_quantize_chunk(fmt, weights.data(), w->data, 0, n, k, nullptr) == ggml_nbytes(w));
            forward();
            auto expected = plans + (stride == 1 ? 2 : 1);
            CHECK(counter("npuc_compilations") == expected);
            if (!verify) {
                start = std::chrono::steady_clock::now();
                for (int i = 0; i < repeats; ++i)
                    forward();
                ms = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - start)
                         .count() / repeats;
                CHECK(counter("npuc_compilations") == expected);
                std::printf("%s M=%d %s %s warm_ms=%.4f\n", ggml_type_name(fmt), m, ggml_backend_name(want),
                            stride == 1 ? "saturated" : "sparse", ms);
            }
            for (int i = 0; i < m * n; ++i) {
                float target = i % stride == 0 ? k : 0;
                CHECK(std::abs(static_cast<float *>(mm->data)[i] - target) < 0.01f * k);
            }
        }
    }
    ggml_free(ref);
    ggml_backend_sched_free(sched);
    ggml_backend_buffer_free(buf);
    ggml_free(ctx);
}

void pointwise(ggml_backend_t npu, ggml_backend_t cpu) {
    constexpr int m = 32;
    auto *ctx = ggml_init({4 << 20, nullptr, true});
    auto *x = ggml_new_tensor_2d(ctx, GGML_TYPE_F32, n, m);
    auto *y = ggml_dup_tensor(ctx, x);
    auto *buf = ggml_backend_alloc_ctx_tensors(ctx, cpu);
    CHECK(buf);
    ggml_backend_buffer_set_usage(buf, GGML_BACKEND_BUFFER_USAGE_WEIGHTS);
    auto *a = static_cast<float *>(x->data);
    auto *b = static_cast<float *>(y->data);
    for (int i = 0; i < m * n; ++i) {
        a[i] = (i % 53 - 26) / 16.0f;
        b[i] = (i % 17 - 8) / 8.0f;
    }
    ggml_tensor *ops[] = {ggml_sub(ctx, x, y), ggml_mul(ctx, x, y), ggml_relu(ctx, x), ggml_silu(ctx, x)};
    auto *g = ggml_new_graph(ctx);
    for (auto *t : ops) {
        ggml_set_output(t);
        ggml_build_forward_expand(g, t);
    }
    ggml_backend_t streams[] = {npu, cpu};
    auto *sched = ggml_backend_sched_new(streams, nullptr, 2, GGML_DEFAULT_GRAPH_SIZE, false, true);
    CHECK(ggml_backend_sched_alloc_graph(sched, g));
    CHECK(ggml_backend_sched_graph_compute(sched, g) == GGML_STATUS_SUCCESS);
    for (auto *t : ops)
        CHECK(ggml_backend_sched_get_tensor_backend(sched, t) == npu);
    for (int i = 0; i < m * n; ++i) {
        float expected[] = {a[i] - b[i], a[i] * b[i], std::max(0.0f, a[i]), a[i] / (1 + std::exp(-a[i]))};
        for (int j = 0; j < 4; ++j)
            CHECK(std::abs(static_cast<float *>(ops[j]->data)[i] - expected[j]) < 0.04f);
    }
    std::puts("SUB MUL RELU SILU passed");
    ggml_backend_sched_free(sched);
    ggml_backend_buffer_free(buf);
    ggml_free(ctx);
}

// Shape-based scheduling cannot see the activation range. Reuse a graph with
// in-place output so the fallback must preserve unread inputs.
void wide_activations(ggml_backend_t npu, ggml_backend_t cpu) {
    constexpr int m = 32;
    for (auto unary : {ggml_relu_inplace, ggml_gelu_inplace, ggml_silu_inplace}) {
        auto *ctx = ggml_init({4 << 20, nullptr, true});
        auto *x = ggml_new_tensor_2d(ctx, GGML_TYPE_F32, n, m);
        auto *out = unary(ctx, x);
        auto *g = ggml_new_graph(ctx);
        ggml_build_forward_expand(g, out);
        auto *buf = ggml_backend_alloc_ctx_tensors(ctx, cpu);
        CHECK(buf && x->data == out->data && ggml_backend_supports_op(npu, out));
        auto *p = static_cast<float *>(x->data);
        for (float peak : {70000.0f, std::nextafter(65536.0f, 70000.0f)}) {
            std::fill_n(p, m * n, -1.0f);
            p[0] = peak;
            p[m * n - 1] = -peak;
            CHECK(ggml_backend_graph_compute(npu, g) == GGML_STATUS_SUCCESS);
            CHECK(p[0] == peak && p[m * n - 1] == 0.0f);
            const float expected = unary == ggml_relu_inplace   ? 0.0f
                                   : unary == ggml_gelu_inplace ? -0.158808f
                                                                : -0.268941f;
            CHECK(std::abs(p[1] - expected) < 1e-5f);
        }
        ggml_backend_buffer_free(buf);
        ggml_free(ctx);
    }
    std::puts("wide in-place RELU GELU SILU passed");
}

int main(int argc, char **argv) {
    CHECK(argc == 2 || (argc == 3 && !std::strcmp(argv[2], "verify")));
    const bool verify = argc == 3;
    auto *reg = ggml_backend_load(argv[1]);
    CHECK(reg && ggml_backend_reg_dev_count(reg) == 1);
    auto *dev = ggml_backend_reg_dev_get(reg, 0);
    auto *npu = ggml_backend_dev_init(dev, verify ? "verify" : nullptr);
    auto *cpu = ggml_backend_cpu_init();
    CHECK(npu && cpu);
    ggml_backend_cpu_set_n_threads(cpu, 1);
    for (auto fmt : {GGML_TYPE_Q8_0, GGML_TYPE_Q4_0, GGML_TYPE_Q4_K}) {
        exercise(reg, npu, cpu, fmt, 32, verify, false);
        exercise(reg, npu, cpu, fmt, 32, verify, true);
        exercise(reg, npu, cpu, fmt, 1, verify, true);
    }
    for (int m : {224, 225, 255, 256})
        exercise(reg, npu, cpu, GGML_TYPE_Q8_0, m, verify, false);
    pointwise(npu, cpu);
    wide_activations(npu, cpu);
    ggml_backend_free(npu);
    ggml_backend_free(cpu);
    ggml_backend_unload(reg);
}
