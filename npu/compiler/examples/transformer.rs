// SPDX-License-Identifier: AGPL-3.0-only
//! Generates and verifies a 100% Pure-NPU Tiny Transformer Block for NPU230 (SM8250):
//!   S = 32 tokens, d_model = 64, n_heads = 2 (d_head = 32), d_ff = 128.
//!
//! Architecture (zero CPU layers):
//!   1. Pre-Norm 1 (RMSNorm): Mul(x, x) -> fused ConvLut(64->1, rsqrt) -> Conv(1->64) -> Mul -> DW(gamma, beta)
//!   2. Multi-Head Self-Attention (2 heads):
//!        Q/K/V 1x1 Convs -> zero-copy Reshape(K) -> Broadcast + Mul(Q, K) -> Conv(32->1)
//!        -> Pure-NPU Softmax (MaxPool -> Broadcast -> Sub -> Lut(exp) -> DW sum -> Lut(recip) -> Broadcast -> Mul)
//!        -> Conv(2->32) + zero-copy Reshape(V) + Broadcast + Mul + DW sum -> Concat -> W_o Conv -> Residual Add
//!   3. Pre-Norm 2 (RMSNorm)
//!   4. GELU FFN: fused ConvLut(64->128, gelu) -> Conv(128->64) -> Residual Add
//!
//! Usage:
//!   cargo run --release --example transformer -- <OUT_DIR>

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use npuc::lut::erf;
use npuc::reference::{Rounding, run_plans};
use npuc::text::parse;
use npuc::Range;

const S: usize = 32;
const D: usize = 64;
const H: usize = 2;
const DH: usize = 32;
const DFF: usize = 128;
const RMS_EPS: f64 = 1e-2;

struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0
    }
    fn uniform(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
    }
    fn normal(&mut self, std: f64) -> f64 {
        let u1 = self.uniform().max(1e-12);
        let u2 = self.uniform();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos() * std
    }
}

fn matmul_1x1(x: &[f64], n: usize, cin: usize, w: &[f64], b: &[f64], cout: usize) -> Vec<f64> {
    let mut y = vec![0.0; n * cout];
    for t in 0..n {
        for o in 0..cout {
            let mut acc = b[o];
            for i in 0..cin {
                acc += x[t * cin + i] * w[i * cout + o];
            }
            y[t * cout + o] = acc;
        }
    }
    y
}

fn rmsnorm_fp32(x: &[f64], gamma: &[f64], beta: &[f64]) -> (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>) {
    let mut xsq = vec![0.0; S * D];
    let mut mean_sq = vec![0.0; S];
    let mut inv_rms = vec![0.0; S];
    let mut out = vec![0.0; S * D];
    for t in 0..S {
        let mut s = 0.0;
        for c in 0..D {
            let sq = x[t * D + c] * x[t * D + c];
            xsq[t * D + c] = sq;
            s += sq;
        }
        let ms = s / D as f64;
        mean_sq[t] = ms;
        let ir = 1.0 / (ms + RMS_EPS).sqrt();
        inv_rms[t] = ir;
        for c in 0..D {
            out[t * D + c] = x[t * D + c] * ir * gamma[c] + beta[c];
        }
    }
    (xsq, mean_sq, inv_rms, out)
}

fn gelu(x: f64) -> f64 {
    0.5 * x * (1.0 + erf(x * std::f64::consts::FRAC_1_SQRT_2))
}

fn sym_range(v: &[f64], margin: f64, floor: f64) -> Range {
    let m = v.iter().map(|x| x.abs()).fold(0.0f64, f64::max) * margin;
    let m = m.max(floor) as f32;
    Range { min: -m, max: m }
}

fn pos_range(v: &[f64], margin: f64, floor: f64) -> Range {
    let m = v.iter().copied().fold(0.0f64, f64::max) * margin;
    Range { min: 0.0, max: m.max(floor) as f32 }
}

fn asym_range(v: &[f64], margin: f64) -> Range {
    let lo = v.iter().copied().fold(f64::INFINITY, f64::min).min(0.0);
    let hi = v.iter().copied().fold(f64::NEG_INFINITY, f64::max).max(0.0);
    let span = (hi - lo).max(1e-3);
    let lo = (lo - span * (margin - 1.0) * 0.5).min(0.0) as f32;
    let hi = (hi + span * (margin - 1.0) * 0.5).max(0.0) as f32;
    Range { min: lo, max: hi.max(lo + 1e-3) }
}

fn quantize_sym(w: &[f64]) -> (Vec<u8>, Range) {
    let max_abs = w.iter().map(|x| x.abs()).fold(0.0f64, f64::max).max(1e-4);
    let scale = max_abs / 127.0;
    let r = Range { min: (-128.0 * scale) as f32, max: (127.0 * scale) as f32 };
    let q = r.quant().unwrap();
    let bytes: Vec<u8> = w
        .iter()
        .map(|&v| ((v / f64::from(q.scale)).round() + f64::from(q.zero)).clamp(0.0, 255.0) as u8)
        .collect();
    (bytes, r)
}

fn write_f32s(path: &Path, v: &[f64]) {
    let bytes: Vec<u8> = v.iter().flat_map(|&x| (x as f32).to_le_bytes()).collect();
    fs::write(path, bytes).unwrap();
}

fn wr(r: Range) -> String {
    format!("{},{}", r.min, r.max)
}

fn main() {
    let out_dir = std::env::args().nth(1).unwrap_or_else(|| "/tmp/w5_transformer".into());
    let dir = Path::new(&out_dir);
    fs::create_dir_all(dir).unwrap();

    let mut rng = Rng(20261226);

    // Random normal input tokens x [S, D] and Xavier-scaled Transformer weights.
    let x_fp32: Vec<f64> = (0..S * D).map(|_| rng.normal(1.0).clamp(-3.0, 3.0)).collect();
    let gamma1: Vec<f64> = (0..D).map(|_| 1.0 + rng.normal(0.1)).collect();
    let beta1: Vec<f64> = (0..D).map(|_| rng.normal(0.05)).collect();
    let gamma2: Vec<f64> = (0..D).map(|_| 1.0 + rng.normal(0.1)).collect();
    let beta2: Vec<f64> = (0..D).map(|_| rng.normal(0.05)).collect();

    let std_d = (1.0 / D as f64).sqrt();
    let std_ff = (1.0 / DFF as f64).sqrt();
    let mut wq = Vec::new();
    let mut wk = Vec::new();
    let mut wv = Vec::new();
    let mut bq = Vec::new();
    let mut bk = Vec::new();
    let mut bv = Vec::new();
    for _ in 0..H {
        wq.push((0..D * DH).map(|_| rng.normal(std_d)).collect::<Vec<_>>());
        wk.push((0..D * DH).map(|_| rng.normal(std_d)).collect::<Vec<_>>());
        wv.push((0..D * DH).map(|_| rng.normal(std_d)).collect::<Vec<_>>());
        bq.push((0..DH).map(|_| rng.normal(0.05)).collect::<Vec<_>>());
        bk.push((0..DH).map(|_| rng.normal(0.05)).collect::<Vec<_>>());
        bv.push((0..DH).map(|_| rng.normal(0.05)).collect::<Vec<_>>());
    }
    let wo: Vec<f64> = (0..D * D).map(|_| rng.normal(std_d)).collect();
    let bo: Vec<f64> = (0..D).map(|_| rng.normal(0.05)).collect();
    let w1: Vec<f64> = (0..D * DFF).map(|_| rng.normal(std_d)).collect();
    let b1: Vec<f64> = (0..DFF).map(|_| rng.normal(0.05)).collect();
    let w2: Vec<f64> = (0..DFF * D).map(|_| rng.normal(std_ff)).collect();
    let b2: Vec<f64> = (0..D).map(|_| rng.normal(0.05)).collect();

    // --- FP32 Golden Reference Forward Pass (also calibrates static PTQ ranges) ---
    let (xsq1, msq1, irms1, norm1) = rmsnorm_fp32(&x_fp32, &gamma1, &beta1);
    let mut q_all = Vec::new();
    let mut k_all = Vec::new();
    let mut v_all = Vec::new();
    let mut qk_prod_all = Vec::new();
    let mut scores_h = vec![0.0; S * S * H];
    let inv_sqrt_dh = 1.0 / (DH as f64).sqrt();
    for h in 0..H {
        let qh = matmul_1x1(&norm1, S, D, &wq[h], &bq[h], DH);
        let kh = matmul_1x1(&norm1, S, D, &wk[h], &bk[h], DH);
        let vh = matmul_1x1(&norm1, S, D, &wv[h], &bv[h], DH);
        let mut prods = Vec::with_capacity(S * S * DH);
        for i in 0..S {
            for j in 0..S {
                let mut dot = 0.0;
                for c in 0..DH {
                    let p = qh[i * DH + c] * kh[j * DH + c];
                    prods.push(p);
                    dot += p;
                }
                scores_h[(i * S + j) * H + h] = dot * inv_sqrt_dh;
            }
        }
        q_all.push(qh);
        k_all.push(kh);
        v_all.push(vh);
        qk_prod_all.push(prods);
    }

    // Softmax along key axis W=S
    let mut z_all = vec![0.0; S * S * H];
    let mut e_all = vec![0.0; S * S * H];
    let mut sum_e_all = vec![0.0; S * H];
    let mut attn_all = vec![0.0; S * S * H];
    for i in 0..S {
        for h in 0..H {
            let mut mx = f64::NEG_INFINITY;
            for j in 0..S {
                mx = mx.max(scores_h[(i * S + j) * H + h]);
            }
            let mut se = 0.0;
            for j in 0..S {
                let z = scores_h[(i * S + j) * H + h] - mx;
                let e = z.exp();
                z_all[(i * S + j) * H + h] = z;
                e_all[(i * S + j) * H + h] = e;
                se += e;
            }
            sum_e_all[i * H + h] = se;
            for j in 0..S {
                attn_all[(i * S + j) * H + h] = e_all[(i * S + j) * H + h] / se;
            }
        }
    }

    // Attention * V
    let mut av_prod_all = Vec::new();
    let mut ctx_all = vec![0.0; S * D];
    for h in 0..H {
        let mut prods = Vec::with_capacity(S * S * DH);
        for i in 0..S {
            for c in 0..DH {
                let mut acc = 0.0;
                for j in 0..S {
                    let p = attn_all[(i * S + j) * H + h] * v_all[h][j * DH + c];
                    prods.push(p);
                    acc += p;
                }
                ctx_all[i * D + h * DH + c] = acc;
            }
        }
        av_prod_all.push(prods);
    }
    let attn_out = matmul_1x1(&ctx_all, S, D, &wo, &bo, D);
    let h1_fp32: Vec<f64> = x_fp32.iter().zip(&attn_out).map(|(a, b)| a + b).collect();

    let (xsq2, msq2, irms2, norm2) = rmsnorm_fp32(&h1_fp32, &gamma2, &beta2);
    let ffn_pre = matmul_1x1(&norm2, S, D, &w1, &b1, DFF);
    let ffn_act: Vec<f64> = ffn_pre.iter().map(|&v| gelu(v)).collect();
    let ffn_out = matmul_1x1(&ffn_act, S, DFF, &w2, &b2, D);
    let y_fp32: Vec<f64> = h1_fp32.iter().zip(&ffn_out).map(|(a, b)| a + b).collect();

    // --- Emit 100% Pure-NPU graph.txt + weight/bias binaries ---
    let mut g = String::new();
    let r_x = sym_range(&x_fp32, 1.05, 1.0);
    writeln!(g, "input name=x size={S},1,{D} range={}", wr(r_x)).unwrap();

    // Helper: emit RMSNorm block
    #[allow(clippy::too_many_arguments)]
    fn emit_rmsnorm(
        g: &mut String,
        dir: &Path,
        tag: &str,
        src: &str,
        x_vals: &[f64],
        xsq_vals: &[f64],
        msq_vals: &[f64],
        irms_vals: &[f64],
        gamma: &[f64],
        beta: &[f64],
        out_vals: &[f64],
        out_name: &str,
    ) {
        let r_xsq = pos_range(xsq_vals, 1.05, 0.5);
        let r_msq = pos_range(msq_vals, 1.05, 0.25);
        let r_irms = pos_range(irms_vals, 1.10, 0.5);
        let r_norm_raw = sym_range(
            &x_vals
                .chunks(D)
                .zip(irms_vals)
                .flat_map(|(row, &ir)| row.iter().map(move |&v| v * ir))
                .collect::<Vec<_>>(),
            1.05,
            1.0,
        );
        let r_out = sym_range(out_vals, 1.05, 1.0);

        writeln!(g, "mul name={tag}_sq from={src},{src} out_range={}", wr(r_xsq)).unwrap();
        // Mean of x^2 across D=64 channels fused directly with cubic LUT rsqrt(u + eps)!
        let w_mean_f = format!("{tag}_wmean.bin");
        let b_mean_f = format!("{tag}_bmean.bin");
        fs::write(dir.join(&w_mean_f), vec![1u8; D]).unwrap();
        write_f32s(&dir.join(&b_mean_f), &[0.0]);
        let w_mean_range = Range { min: 0.0, max: (255.0 / D as f64) as f32 };
        writeln!(
            g,
            "conv name={tag}_msq from={tag}_sq channels=1 kernel=1,1 stride=1,1 padding=valid \
             weights={w_mean_f} bias={b_mean_f} weight_range={} out_range={}",
            wr(w_mean_range),
            wr(r_msq),
        )
        .unwrap();
        writeln!(
            g,
            "lut name={tag}_irms from={tag}_msq fn=rsqrt eps={RMS_EPS} out_range={}",
            wr(r_irms),
        )
        .unwrap();
        // Broadcast 1 -> 64 channels via 1x1 Conv with all-1 weights
        let w_bc_f = format!("{tag}_wbc.bin");
        let b_bc_f = format!("{tag}_bbc.bin");
        fs::write(dir.join(&w_bc_f), vec![1u8; D]).unwrap();
        write_f32s(&dir.join(&b_bc_f), &vec![0.0; D]);
        writeln!(
            g,
            "conv name={tag}_irms64 from={tag}_irms channels={D} kernel=1,1 stride=1,1 padding=valid \
             weights={w_bc_f} bias={b_bc_f} weight_range=0,255 out_range={}",
            wr(r_irms),
        )
        .unwrap();
        // x * inv_rms (x is symmetric -> |x-z|<=128, so 128*255<=32767: 0 extra copies!)
        writeln!(g, "mul name={tag}_scaled from={src},{tag}_irms64 out_range={}", wr(r_norm_raw)).unwrap();
        // Per-channel affine gamma[c] * x + beta[c] via 1x1 Depthwise
        let (wg, r_wg) = quantize_sym(gamma);
        let wg_f = format!("{tag}_wg.bin");
        let bg_f = format!("{tag}_bg.bin");
        fs::write(dir.join(&wg_f), wg).unwrap();
        write_f32s(&dir.join(&bg_f), beta);
        writeln!(
            g,
            "depthwise name={out_name} from={tag}_scaled kernel=1,1 stride=1,1 padding=valid \
             weights={wg_f} bias={bg_f} weight_range={} out_range={}",
            wr(r_wg),
            wr(r_out),
        )
        .unwrap();
    }

    emit_rmsnorm(&mut g, dir, "rn1", "x", &x_fp32, &xsq1, &msq1, &irms1, &gamma1, &beta1, &norm1, "norm1");

    // --- Multi-Head Self-Attention ---
    let r_scores = sym_range(&scores_h, 1.05, 1.0);
    let mut score_names = Vec::new();
    for h in 0..H {
        let r_q = sym_range(&q_all[h], 1.05, 1.0);
        let r_k = sym_range(&k_all[h], 1.05, 1.0);
        let r_v = sym_range(&v_all[h], 1.05, 1.0);
        let r_qk = sym_range(&qk_prod_all[h], 1.05, 1.0);
        let _ = r_v;
        for (tag, wm, bm, rout) in [
            (format!("q{h}"), &wq[h], &bq[h], r_q),
            (format!("k{h}"), &wk[h], &bk[h], r_k),
        ] {
            let (wb, rw) = quantize_sym(wm);
            let wf = format!("{tag}_w.bin");
            let bf = format!("{tag}_b.bin");
            fs::write(dir.join(&wf), wb).unwrap();
            write_f32s(&dir.join(&bf), bm);
            writeln!(
                g,
                "conv name={tag} from=norm1 channels={DH} kernel=1,1 stride=1,1 padding=valid \
                 weights={wf} bias={bf} weight_range={} out_range={}",
                wr(rw),
                wr(rout),
            )
            .unwrap();
        }
        // Zero-copy transpose K_h [S,1,32] -> [1,S,32], broadcast Q & K to [S,S,32], native Mul, 1x1 Conv sum with 1/sqrt(32)!
        writeln!(g, "reshape name=kt{h} from=k{h} size=1,{S}").unwrap();
        writeln!(g, "broadcast name=qb{h} from=q{h} size={S},{S}").unwrap();
        writeln!(g, "broadcast name=kb{h} from=kt{h} size={S},{S}").unwrap();
        writeln!(g, "mul name=qk{h} from=qb{h},kb{h} out_range={}", wr(r_qk)).unwrap();
        let ws_f = format!("wsum_{h}.bin");
        let bs_f = format!("bsum_{h}.bin");
        fs::write(dir.join(&ws_f), vec![1u8; DH]).unwrap();
        write_f32s(&dir.join(&bs_f), &[0.0]);
        let r_wsum = Range { min: 0.0, max: (255.0 * inv_sqrt_dh) as f32 };
        writeln!(
            g,
            "conv name=sc{h} from=qk{h} channels=1 kernel=1,1 stride=1,1 padding=valid \
             weights={ws_f} bias={bs_f} weight_range={} out_range={}",
            wr(r_wsum),
            wr(r_scores),
        )
        .unwrap();
        score_names.push(format!("sc{h}"));
    }
    writeln!(g, "concat name=scores from={}", score_names.join(",")).unwrap();

    // --- 100% Pure-NPU Softmax across key axis W=S ---
    let r_z = Range { min: (z_all.iter().copied().fold(0.0f64, f64::min) * 1.05).min(-4.0) as f32, max: 0.0 };
    let r_e = Range { min: 0.0, max: 1.0 };
    let r_se = pos_range(&sum_e_all, 1.05, 4.0);
    // Use symmetric [-1, 1] for inv_sum (or tight symmetric around max(1/sum_e)) so Mul(e, inv_sum) has max_a*max_b <= 32767!
    let max_inv_sum = sum_e_all.iter().map(|&s| 1.0 / s.max(1e-6)).fold(0.0f64, f64::max) * 1.15;
    let r_inv_sum = Range { min: -(max_inv_sum as f32), max: max_inv_sum as f32 };
    let r_attn = pos_range(&attn_all, 1.10, 0.1);

    writeln!(g, "maxpool name=row_max from=scores kernel=1,{S} stride=1,1 padding=valid").unwrap();
    writeln!(g, "broadcast name=row_max_b from=row_max size={S},{S}").unwrap();
    writeln!(g, "sub name=z from=scores,row_max_b out_range={}", wr(r_z)).unwrap();
    writeln!(g, "lut name=e from=z fn=exp out_range={}", wr(r_e)).unwrap();
    // Exact unscaled sum over key axis W=S via Depthwise(1xS) with all-1 weights
    fs::write(dir.join("dw_sum_h.bin"), vec![1u8; S * H]).unwrap();
    write_f32s(&dir.join("dw_sum_hb.bin"), &[0.0; H]);
    writeln!(
        g,
        "depthwise name=sum_e from=e kernel=1,{S} stride=1,1 padding=valid \
         weights=dw_sum_h.bin bias=dw_sum_hb.bin weight_range=0,255 out_range={}",
        wr(r_se),
    )
    .unwrap();
    writeln!(g, "lut name=inv_sum from=sum_e fn=recip scale=1.0 out_range={}", wr(r_inv_sum)).unwrap();
    writeln!(g, "broadcast name=inv_sum_b from=inv_sum size={S},{S}").unwrap();
    writeln!(g, "mul name=attn from=e,inv_sum_b out_range={}", wr(r_attn)).unwrap();

    // --- Attention * V ---
    let r_ctx = sym_range(&ctx_all, 1.05, 1.0);
    let mut ctx_names = Vec::new();
    fs::write(dir.join("dw_sum_dh.bin"), vec![1u8; S * DH]).unwrap();
    write_f32s(&dir.join("dw_sum_dhb.bin"), &[0.0; DH]);
    for h in 0..H {
        let mut w_rep = vec![0u8; H * DH];
        for c in 0..DH {
            w_rep[h * DH + c] = 1;
        }
        let wr_f = format!("wrep_{h}.bin");
        let br_f = format!("brep_{h}.bin");
        fs::write(dir.join(&wr_f), w_rep).unwrap();
        write_f32s(&dir.join(&br_f), &[0.0; DH]);
        writeln!(
            g,
            "conv name=ah{h} from=attn channels={DH} kernel=1,1 stride=1,1 padding=valid \
             weights={wr_f} bias={br_f} weight_range=0,255 out_range={}",
            wr(r_attn),
        )
        .unwrap();
        let r_v = sym_range(&v_all[h], 1.05, 1.0);
        let (wb, rw) = quantize_sym(&wv[h]);
        let wf = format!("v{h}_w.bin");
        let bf = format!("v{h}_b.bin");
        fs::write(dir.join(&wf), wb).unwrap();
        write_f32s(&dir.join(&bf), &bv[h]);
        writeln!(
            g,
            "conv name=v{h} from=norm1 channels={DH} kernel=1,1 stride=1,1 padding=valid \
             weights={wf} bias={bf} weight_range={} out_range={}",
            wr(rw),
            wr(r_v),
        )
        .unwrap();
        writeln!(g, "reshape name=vt{h} from=v{h} size=1,{S}").unwrap();
        writeln!(g, "broadcast name=vb{h} from=vt{h} size={S},{S}").unwrap();
        let r_av = sym_range(&av_prod_all[h], 1.05, 0.25);
        writeln!(g, "mul name=av{h} from=ah{h},vb{h} out_range={}", wr(r_av)).unwrap();
        writeln!(
            g,
            "depthwise name=ctx{h} from=av{h} kernel=1,{S} stride=1,1 padding=valid \
             weights=dw_sum_dh.bin bias=dw_sum_dhb.bin weight_range=0,255 out_range={}",
            wr(r_ctx),
        )
        .unwrap();
        ctx_names.push(format!("ctx{h}"));
    }
    writeln!(g, "concat name=ctx from={}", ctx_names.join(",")).unwrap();

    // W_o + Residual Add 1
    let (wob, r_wo) = quantize_sym(&wo);
    fs::write(dir.join("wo_w.bin"), wob).unwrap();
    write_f32s(&dir.join("wo_b.bin"), &bo);
    let r_attn_out = sym_range(&attn_out, 1.05, 1.0);
    let r_h1 = sym_range(&h1_fp32, 1.05, 1.0);
    writeln!(
        g,
        "conv name=attn_out from=ctx channels={D} kernel=1,1 stride=1,1 padding=valid \
         weights=wo_w.bin bias=wo_b.bin weight_range={} out_range={}",
        wr(r_wo),
        wr(r_attn_out),
    )
    .unwrap();
    writeln!(g, "add name=h1 from=x,attn_out out_range={}", wr(r_h1)).unwrap();

    // --- Pre-Norm 2 (RMSNorm) ---
    emit_rmsnorm(&mut g, dir, "rn2", "h1", &h1_fp32, &xsq2, &msq2, &irms2, &gamma2, &beta2, &norm2, "norm2");

    // --- GELU FFN (Fused ConvLut 64->128 + Conv 128->64 + Residual Add 2) ---
    let (w1b, r_w1) = quantize_sym(&w1);
    fs::write(dir.join("w1_w.bin"), w1b).unwrap();
    write_f32s(&dir.join("w1_b.bin"), &b1);
    let r_ffn_pre = sym_range(&ffn_pre, 1.10, 1.0);
    let r_ffn_act = asym_range(&ffn_act, 1.10);
    writeln!(
        g,
        "conv name=ffn_pre from=norm2 channels={DFF} kernel=1,1 stride=1,1 padding=valid \
         weights=w1_w.bin bias=w1_b.bin weight_range={} out_range={}",
        wr(r_w1),
        wr(r_ffn_pre),
    )
    .unwrap();
    writeln!(
        g,
        "lut name=ffn_mid from=ffn_pre fn=gelu out_range={}",
        wr(r_ffn_act),
    )
    .unwrap();

    let (w2b, r_w2) = quantize_sym(&w2);
    fs::write(dir.join("w2_w.bin"), w2b).unwrap();
    write_f32s(&dir.join("w2_b.bin"), &b2);
    let r_ffn_out = sym_range(&ffn_out, 1.05, 1.0);
    let r_y = sym_range(&y_fp32, 1.05, 1.0);
    writeln!(
        g,
        "conv name=ffn_out from=ffn_mid channels={D} kernel=1,1 stride=1,1 padding=valid \
         weights=w2_w.bin bias=w2_b.bin weight_range={} out_range={}",
        wr(r_w2),
        wr(r_ffn_out),
    )
    .unwrap();
    writeln!(g, "add name=y from=h1,ffn_out out_range={}", wr(r_y)).unwrap();

    fs::write(dir.join("graph.txt"), &g).unwrap();

    // Quantize input x -> in0.bin and save FP32 golden output
    let qx = r_x.quant().unwrap();
    let x_u8: Vec<u8> = x_fp32
        .iter()
        .map(|&v| ((v / f64::from(qx.scale)).round() + f64::from(qx.zero)).clamp(0.0, 255.0) as u8)
        .collect();
    fs::write(dir.join("in0.bin"), &x_u8).unwrap();
    write_f32s(&dir.join("fp32_ref.bin"), &y_fp32);

    // Compile + bounds check + software reference accuracy vs FP32!
    let parsed = parse(&g, dir).expect("parse transformer graph");
    let parts = parsed.parts().expect("compile transformer parts");
    let mut hashes = Vec::new();
    let mut total_layers = 0u32;
    let mut total_blocks = 0usize;
    let mut tensors: std::collections::HashMap<usize, Vec<u8>> = std::collections::HashMap::new();
    tensors.insert(0, x_u8);
    let mut last_out = 0;
    for (pi, p) in parts.iter().enumerate() {
        assert!(p.strips.is_none(), "transformer part {pi} unexpectedly strip-tiled");
        let c = p.parsed.compile().expect("compile part");
        hashes.push(format!("{:016x}", c.hash()));
        total_layers += c.layers;
        total_blocks += c.regions.len();
        let (l, plans) = p.parsed.steps().unwrap();
        let p_in: Vec<Vec<u8>> = p.inputs.iter().map(|id| tensors[id].clone()).collect();
        let out = run_plans(&l, &plans, &p_in, Rounding::default()).unwrap();
        tensors.insert(p.output, out);
        last_out = p.output;
    }
    let y_u8 = &tensors[&last_out];
    let qy = r_y.quant().unwrap();
    let y_deq: Vec<f64> = y_u8.iter().map(|&b| (f64::from(b) - f64::from(qy.zero)) * f64::from(qy.scale)).collect();

    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    let mut max_err = 0.0f64;
    let mut sum_err = 0.0f64;
    for (&a, &b) in y_deq.iter().zip(&y_fp32) {
        dot += a * b;
        na += a * a;
        nb += b * b;
        let e = (a - b).abs();
        max_err = max_err.max(e);
        sum_err += e;
    }
    let cos = dot / (na.sqrt() * nb.sqrt());
    let mae = sum_err / y_fp32.len() as f64;
    let hash_str = hashes.join(",");
    fs::write(dir.join("hash"), &hash_str).unwrap();
    println!("Pure-NPU Tiny Transformer Block (S={S}, D={D}, H={H}, d_h={DH}, d_ff={DFF}):");
    println!("  parts:        {}", parts.len());
    println!("  NPU layers:   {total_layers}");
    println!("  DMA blocks:   {total_blocks}");
    println!("  hashes:       {hash_str}");
    println!("  out_range:    [{}, {}] (scale={:.6}, zero={})", r_y.min, r_y.max, qy.scale, qy.zero);
    println!("  vs FP32:      cosine={cos:.6}, MAE={mae:.5}, max_abs_err={max_err:.5}");
}
