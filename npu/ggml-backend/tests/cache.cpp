// SPDX-FileCopyrightText: 2026 cyjin-yl
// SPDX-License-Identifier: AGPL-3.0-only
#include "ggml.h"
#include "npuc_ggml_ffi.h"
#include <algorithm>
#include <array>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <random>
#include <vector>

static void check(bool ok, int line) {
    if (!ok) {
        std::fprintf(stderr, "cache check failed at line %d\n", line);
        std::exit(1);
    }
}
#define CHECK(c) check((c), __LINE__)

static void bench(ggml_type type, npuc_format format, int k, int n) {
    constexpr int m = 32;
    auto *cache = npuc_cache_new(NPUC_A8W8);
    CHECK(cache);
    std::mt19937 rng(371);
    std::vector<float> data(k * n);
    for (float &v : data)
        v = (int(rng() % 20001) - 10000) * 0.0001f;

    const size_t bytes = ggml_row_size(type, k) * n;
    std::vector<uint16_t> packed(bytes / 2);
    CHECK(ggml_quantize_chunk(type, data.data(), packed.data(), 0, n, k, nullptr) == bytes);
    auto decode = ggml_get_type_traits(type)->to_float;
    auto lookup = [&](const void *p) {
        CHECK(npuc_compile_linear_q8(cache, m, k, n, format, p, bytes, decode));
    };
    lookup(packed.data());
    auto other = packed;
    lookup(other.data());
    CHECK(npuc_compile_count(cache) == 1);
    // Change just the last payload byte, then just a half-precision scale.
    auto *p = reinterpret_cast<unsigned char *>(packed.data());
    for (size_t i : {bytes - 1, size_t(0)}) {
        p[i] ^= 1;
        lookup(packed.data());
        p[i] ^= 1;
        lookup(packed.data());
    }
    CHECK(npuc_compile_count(cache) == 3);

    const size_t reps = std::max<size_t>(16, (4 << 20) / bytes);
    std::array<double, 11> ns;
    for (double &sample : ns) {
        auto start = std::chrono::steady_clock::now();
        for (size_t i = 0; i < reps; ++i)
            lookup(packed.data());
        auto elapsed = std::chrono::steady_clock::now() - start;
        sample = std::chrono::duration<double, std::nano>(elapsed).count() / reps;
    }
    CHECK(npuc_compile_count(cache) == 3);
    std::sort(ns.begin(), ns.end());
    std::printf("%s K=%d N=%d bytes=%zu hit_ns=%.1f\n", ggml_type_name(type), k, n, bytes, ns[5]);
    npuc_cache_free(cache);
}

int main() {
    for (int k : {256, 1024}) {
        const int n = k / 4;
        bench(GGML_TYPE_Q8_0, NPUC_Q8_0, k, n);
        bench(GGML_TYPE_Q4_0, NPUC_Q4_0, k, n);
        bench(GGML_TYPE_Q4_K, NPUC_Q4_K, k, n);
    }
}
