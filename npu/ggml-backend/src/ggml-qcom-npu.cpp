// SPDX-FileCopyrightText: 2026 cyjin-yl
// SPDX-License-Identifier: AGPL-3.0-only
#include "ggml-backend-impl.h"

#include "npuc_ggml_ffi.h"

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <new>
#include <unistd.h>
#include <vector>

namespace {
struct Stream {
    NpucCache *cache;
    bool reference;
    bool verify;
    uint64_t checked = 0;
    ~Stream() { npuc_cache_free(cache); }
};

bool reference_mode() {
    const char *mode = std::getenv("GGML_QCOM_NPU_REFERENCE");
    return mode && !std::strcmp(mode, "1");
}

bool matrix(const ggml_tensor *t) {
    return t && ggml_is_matrix(t) && ggml_is_contiguous(t) && t->ne[0] >= 32 && t->ne[0] <= 1024 &&
           t->ne[0] % 32 == 0;
}

bool metadata(ggml_op op) {
    return op == GGML_OP_NONE || op == GGML_OP_VIEW || op == GGML_OP_RESHAPE || op == GGML_OP_TRANSPOSE ||
           op == GGML_OP_PERMUTE;
}

bool supports(ggml_backend_dev_t, const ggml_tensor *t) {
    if (metadata(t->op))
        return true;
    const auto *a = t->src[0], *b = t->src[1];
    if (!matrix(t) || !matrix(a) || t->type != GGML_TYPE_F32 || t->ne[1] < 16 || t->ne[1] > 256)
        return false;
    if (t->op == GGML_OP_MUL_MAT) {
        if (t->src[2] || t->src[3])
            return false; // ggml_mul_mat_ext with explicit input scales
        return matrix(b) && b->type == GGML_TYPE_F32 && a->ne[0] == b->ne[0] && a->ne[1] == t->ne[0] &&
               b->ne[1] == t->ne[1] &&
               (a->type == GGML_TYPE_Q4_0 || a->type == GGML_TYPE_Q8_0 ||
                (a->type == GGML_TYPE_Q4_K && a->ne[0] % 256 == 0));
    }
    if (a->type != GGML_TYPE_F32 || !ggml_are_same_shape(a, t))
        return false;
    if (t->op == GGML_OP_UNARY) {
        const auto op = ggml_get_unary_op(t);
        return op == GGML_UNARY_OP_GELU || op == GGML_UNARY_OP_SILU || op == GGML_UNARY_OP_RELU;
    }
    return (t->op == GGML_OP_ADD || t->op == GGML_OP_SUB || t->op == GGML_OP_MUL) && matrix(b) &&
           b->type == GGML_TYPE_F32 && ggml_are_same_shape(b, t);
}

// The scheduler sees the shape before it knows the input values. Preserve
// the whole row distribution in F32 when a tensor exceeds the compiler range.
void host_activation(ggml_unary_op op, const float *x, float *out, size_t count) {
    for (size_t i = 0; i < count; ++i) {
        const float v = x[i];
        if (op == GGML_UNARY_OP_RELU)
            out[i] = std::max(v, 0.0f);
        else if (op == GGML_UNARY_OP_SILU)
            out[i] = v / (1.0f + std::exp(-v));
        else
            out[i] = 0.5f * v * (1.0f + std::tanh(0.79788456f * v * (1.0f + 0.044715f * v * v)));
    }
}

bool execute(Stream &s, ggml_tensor *t) {
    const auto *a = t->src[0], *b = t->src[1];
    const uint32_t m = t->ne[1], n = t->ne[0];
    const float *x = static_cast<const float *>(a->data), *y = nullptr;
    size_t nx = m * n, ny = 0;
    NpucPlan *plan;
    if (t->op == GGML_OP_MUL_MAT) {
        const uint32_t k = a->ne[0];
        const auto fmt = a->type == GGML_TYPE_Q8_0   ? NPUC_Q8_0
                         : a->type == GGML_TYPE_Q4_K ? NPUC_Q4_K
                                                     : NPUC_Q4_0;
        plan = npuc_compile_linear_q8(s.cache, m, k, n, fmt, a->data, ggml_nbytes(a),
                                      ggml_get_type_traits(a->type)->to_float);
        x = static_cast<const float *>(b->data);
        nx = m * k;
    } else if (t->op == GGML_OP_UNARY) {
        const auto op = ggml_get_unary_op(t);
        const auto kind = op == GGML_UNARY_OP_GELU   ? NPUC_GELU
                          : op == GGML_UNARY_OP_SILU ? NPUC_SILU
                                                     : NPUC_RELU;
        float peak = 0.125f;
        for (size_t i = 0; i < nx; ++i) {
            if (!std::isfinite(x[i]) || std::abs(x[i]) > 65536.0f) {
                host_activation(op, x, static_cast<float *>(t->data), nx);
                return true;
            }
            peak = std::max(peak, std::abs(x[i]));
        }
        // Roundoff in log2 can otherwise put a peak just above a bucket outside its range.
        const float radius = std::max(peak, std::exp2(std::ceil(std::log2(peak) * 4) / 4));
        plan = npuc_compile_lut_activation(s.cache, kind, m, n, radius);
    } else {
        const auto op = t->op == GGML_OP_ADD ? NPUC_ADD : t->op == GGML_OP_SUB ? NPUC_SUB : NPUC_MUL;
        plan = npuc_compile_elemwise_op(s.cache, op, m, n);
        y = static_cast<const float *>(b->data);
        ny = nx;
    }
    if (!plan)
        return false;
    auto *out = static_cast<float *>(t->data);
    const size_t count = m * n;
    auto *run = s.reference ? npuc_run_graph : npuc_run_accel0;
    if (!s.verify)
        return run(plan, x, nx, y, ny, out, count, nullptr, 0) == 0;

    // Compare before writing an in-place destination. Never substitute the reference result.
    std::vector<float> tmp(count);
    std::vector<uint8_t> expected(count), actual(count);
    if (npuc_run_reference(plan, x, nx, y, ny, tmp.data(), count, expected.data(), count) ||
        run(plan, x, nx, y, ny, out, count, actual.data(), count))
        return false;
    if (expected != actual) {
        const auto mismatch = std::mismatch(expected.begin(), expected.end(), actual.begin());
        std::fprintf(stderr, "%s byte %zu expected %u got %u\n", ggml_op_desc(t),
                     size_t(mismatch.first - expected.begin()), *mismatch.first, *mismatch.second);
        return false;
    }
    s.checked += count;
    return true;
}

ggml_status compute(ggml_backend_t backend, ggml_cgraph *graph) {
    auto &s = *static_cast<Stream *>(backend->context);
    try {
        for (int i = 0; i < ggml_graph_n_nodes(graph); ++i) {
            auto *node = ggml_graph_node(graph, i);
            if (metadata(node->op) || !(node->flags & GGML_TENSOR_FLAG_COMPUTE))
                continue;
            if (!supports(backend->device, node) || !execute(s, node))
                return GGML_STATUS_FAILED;
        }
    } catch (const std::bad_alloc &) {
        return GGML_STATUS_ALLOC_FAILED;
    }
    return GGML_STATUS_SUCCESS;
}

const char *name(ggml_backend_dev_t) { return "QCOM-NPU"; }
const char *description(ggml_backend_dev_t) { return "Qualcomm NPU230 (npuc)"; }
void memory(ggml_backend_dev_t, size_t *available, size_t *total) { *available = *total = 0; }
enum ggml_backend_dev_type type(ggml_backend_dev_t) { return GGML_BACKEND_DEVICE_TYPE_ACCEL; }
void props(ggml_backend_dev_t dev, ggml_backend_dev_props *p) {
    *p = {};
    p->name = name(dev);
    p->description = description(dev);
    p->type = type(dev);
}

ggml_backend_t init(ggml_backend_dev_t dev, const char *params) {
    const bool ref = reference_mode();
    if ((!ref && access("/dev/accel/accel0", R_OK | W_OK) != 0) ||
        (params && *params && std::strcmp(params, "verify")))
        return nullptr;
    auto *s = new (std::nothrow) Stream{npuc_cache_new(NPUC_A8W8), ref, params && *params};
    if (!s || !s->cache) {
        delete s;
        return nullptr;
    }
    static ggml_guid guid = {0x45, 0xee, 0x27, 0xdc, 0xb7, 0x03, 0x47, 0xf9,
                             0x8b, 0x22, 0xb6, 0x8c, 0xb1, 0x29, 0xc8, 0xdf};
    ggml_backend_i iface{};
    iface.get_name = [](ggml_backend_t b) { return name(b->device); };
    iface.free = [](ggml_backend_t b) {
        delete static_cast<Stream *>(b->context);
        delete b;
    };
    iface.graph_compute = compute;
    auto *backend = new (std::nothrow) ggml_backend{&guid, iface, dev, s};
    if (!backend)
        delete s;
    return backend;
}

ggml_backend_dev_t device(ggml_backend_reg_t reg, size_t index) {
    static struct ggml_backend_device dev = [](ggml_backend_reg_t r) {
        ggml_backend_device_i i{};
        i.get_name = name;
        i.get_description = description;
        i.get_memory = memory;
        i.get_type = type;
        i.get_props = props;
        i.init_backend = init;
        // Shared host tensors retain ggml's native layout for CPU decode.
        i.get_buffer_type = [](ggml_backend_dev_t) { return ggml_backend_cpu_buffer_type(); };
        i.supports_op = supports;
        i.supports_buft = [](ggml_backend_dev_t, ggml_backend_buffer_type_t t) {
            return ggml_backend_buft_is_host(t);
        };
        i.offload_op = supports;
        return ggml_backend_device{i, r, nullptr};
    }(reg);
    return index == 0 ? &dev : nullptr;
}

uint64_t compilations(ggml_backend_t b) {
    return npuc_compile_count(static_cast<Stream *>(b->context)->cache);
}
uint64_t checked(ggml_backend_t b) { return static_cast<Stream *>(b->context)->checked; }
void *lookup(ggml_backend_reg_t, const char *symbol) {
    if (!std::strcmp(symbol, "npuc_compilations"))
        return reinterpret_cast<void *>(compilations);
    if (!std::strcmp(symbol, "npuc_checked_bytes"))
        return reinterpret_cast<void *>(checked);
    return nullptr;
}

ggml_backend_reg_t registry() {
    static struct ggml_backend_reg reg = {
        GGML_BACKEND_API_VERSION,
        {[](ggml_backend_reg_t) { return name(nullptr); },
         [](ggml_backend_reg_t) -> size_t {
             return reference_mode() || access("/dev/accel/accel0", R_OK | W_OK) == 0 ? 1 : 0;
         },
         device, lookup},
        nullptr};
    return &reg;
}
} // namespace
GGML_BACKEND_DL_IMPL(registry)
