// SPDX-License-Identifier: AGPL-3.0-only
//! Clean-room 64-segment piecewise-cubic polynomial LUT fitter and fixed-point evaluator
//! for the NPU230 output LUT engine (`2c000000..2cfc0000`), per `docs/npu-isa-sweep.md`.

use crate::graph::{LutFunc, LutSegment, Range};
use crate::{Result, fail};

/// Signed bit-width limits for the 64-bit packed segment word (`18 + 16 + 15 + 15 = 64` bits).
pub const C0_MIN: i32 = -(1 << 17); // -131072
pub const C0_MAX: i32 = (1 << 17) - 1; // 131071
pub const C1_MIN: i32 = -(1 << 15); // -32768
pub const C1_MAX: i32 = (1 << 15) - 1; // 32767
pub const C2_MIN: i32 = -(1 << 14); // -16384
pub const C2_MAX: i32 = (1 << 14) - 1; // 16383
pub const C3_MIN: i32 = -(1 << 14); // -16384
pub const C3_MAX: i32 = (1 << 14) - 1; // 16383

/// High-precision error function `erf(x)` (max abs error < 1.5e-7, Abramowitz & Stegun 7.1.26).
pub fn erf(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0
        - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t
            + 0.254829592)
            * t
            * (-ax * ax).exp();
    sign * y
}

/// Evaluate a named [`LutFunc`] at real input `x`.
pub fn eval_func(func: &LutFunc, x: f64) -> f64 {
    match func {
        LutFunc::Sigmoid => {
            if x >= 0.0 {
                1.0 / (1.0 + (-x).exp())
            } else {
                let e = x.exp();
                e / (1.0 + e)
            }
        }
        LutFunc::Tanh => x.tanh(),
        LutFunc::Gelu => 0.5 * x * (1.0 + erf(x * std::f64::consts::FRAC_1_SQRT_2)),
        LutFunc::Silu => {
            let s = if x >= 0.0 {
                1.0 / (1.0 + (-x).exp())
            } else {
                let e = x.exp();
                e / (1.0 + e)
            };
            x * s
        }
        LutFunc::HardSwish => x * (x + 3.0).clamp(0.0, 6.0) / 6.0,
        LutFunc::Exp => x.clamp(-80.0, 80.0).exp(),
        LutFunc::Rsqrt { eps } => 1.0 / (x.max(0.0) + f64::from(*eps)).sqrt(),
        LutFunc::Recip { scale } => f64::from(*scale) / x.max(1e-6),
        LutFunc::Square => x * x,
        LutFunc::Custom(_) => 0.0,
    }
}

/// Validate all 64 segments fit their hardware two's-complement bit widths.
pub fn validate(segments: &[LutSegment; 64]) -> Result<()> {
    for (k, s) in segments.iter().enumerate() {
        if !(C0_MIN..=C0_MAX).contains(&s.c0)
            || !(C1_MIN..=C1_MAX).contains(&s.c1)
            || !(C2_MIN..=C2_MAX).contains(&s.c2)
            || !(C3_MIN..=C3_MAX).contains(&s.c3)
        {
            fail!("lut segment {k} coefficients {:?} exceed hardware bit widths", s);
        }
    }
    Ok(())
}

/// Pack one segment into the 64-bit little-endian `(w0, w1)` word pair for opcode `0x2c000000 | (k << 18)`.
pub fn pack_segment(s: LutSegment) -> (u32, u32) {
    let val: u64 = (s.c0 as u64 & 0x3_ffff)
        | ((s.c1 as u64 & 0xffff) << 18)
        | ((s.c2 as u64 & 0x7fff) << 34)
        | ((s.c3 as u64 & 0x7fff) << 49);
    (val as u32, (val >> 32) as u32)
}

/// Unpack a `(w0, w1)` pair back into a [`LutSegment`] (for tests and check validation).
pub fn unpack_segment(w0: u32, w1: u32) -> LutSegment {
    let val = u64::from(w0) | (u64::from(w1) << 32);
    let sext = |bits: u64, width: u32| -> i32 {
        let shift = 64 - width;
        (((bits << shift) as i64) >> shift) as i32
    };
    LutSegment {
        c0: sext(val & 0x3_ffff, 18),
        c1: sext((val >> 18) & 0xffff, 16),
        c2: sext((val >> 34) & 0x7fff, 15),
        c3: sext((val >> 49) & 0x7fff, 15),
    }
}

/// Hardware-matching fixed-point evaluator for an 8-bit 64-segment cubic LUT (`e2 = 8`, `z_mid = 128`).
///
/// Takes signed 16-bit LUT input `u`:
/// - `k = (u >> 10) & 63` selects segment `k` (`0..31` non-negative, `32..63` negative two's complement)
/// - `t = (u & 1023) / 1024`
/// - `p_k(t) = c0 + 4*c1*t + 4*c2*t^2 + 4*c3*t^3`
/// - output `= clamp(round(p_k(t) / 1024) + 128, 0, 255)`
/// Hardware-matching fixed-point evaluator taking a Q22-scaled LUT input `u_q22 = u * K`
/// (where `K = 0x3fff80` for standalone 8-bit LUT, `K = 0x800000` for fused Conv+LUT).
/// Segment index is `(u_q22 >> 32) & 63` (since `1024 * 2^22 = 2^32`) and `t = (u_q22 & 0xffffffff) / 2^32`.
pub fn eval_fixed_8_q22(segments: &[LutSegment; 64], u_q22: i64) -> u8 {
    let p = polynomial(segments, u_q22);
    (((p + 1024) >> 11) + 128).clamp(0, 255) as u8
}

pub(crate) fn eval_fixed_16(segments: &[LutSegment; 64], u: i64) -> u16 {
    let q22 = (u << 22).clamp(-(1 << 37), (1 << 37) - 1);
    ((polynomial(segments, q22) >> 3) + 32768).clamp(0, 65535) as u16
}

fn polynomial(segments: &[LutSegment; 64], u_q22: i64) -> i64 {
    // Silicon keeps t and t² in Q16 and truncates c3*t before adding c2.
    // Retain one fractional bit in both parallel products until the final shift.
    let s = segments[((u_q22 >> 32) & 63) as usize];
    let t = (u_q22 >> 16) & 65535;
    let square = (t * t) >> 16;
    let quadratic = i64::from(s.c2) + ((i64::from(s.c3) * t) >> 16);
    2 * i64::from(s.c0) + ((i64::from(s.c1) * t) >> 13) + ((quadratic * square) >> 13)
}

pub fn eval_fixed_8(segments: &[LutSegment; 64], u: i16) -> u8 {
    eval_fixed_8_q22(segments, i64::from(u) << 22)
}

/// Standalone LUT (0x173fff80). The multiplier is slightly below unity,
/// so positive multiples of eight land at the end of the preceding segment.
pub(crate) fn standalone_q22(offset: i64) -> i64 {
    offset * 128 * 0x003f_ff80
}

/// Solve an `n x n` (`n <= 4`) symmetric positive-definite linear system `A x = b` via Gaussian elimination.
fn solve_linear<const N: usize>(mut a: [[f64; N]; N], mut b: [f64; N]) -> Option<[f64; N]> {
    for col in 0..N {
        let mut piv = col;
        let mut best = a[col][col].abs();
        for row in col + 1..N {
            let v = a[row][col].abs();
            if v > best {
                best = v;
                piv = row;
            }
        }
        if best < 1e-18 {
            return None;
        }
        if piv != col {
            a.swap(col, piv);
            b.swap(col, piv);
        }
        let diag = a[col][col];
        for row in col + 1..N {
            let f = a[row][col] / diag;
            a[row][col] = 0.0;
            for k in col + 1..N {
                a[row][k] -= f * a[col][k];
            }
            b[row] -= f * b[col];
        }
    }
    let mut x = [0.0; N];
    for i in (0..N).rev() {
        let mut sum = b[i];
        for k in i + 1..N {
            sum -= a[i][k] * x[k];
        }
        x[i] = sum / a[i][i];
    }
    Some(x)
}

/// Fit one segment `g(t) ≈ a0 + a1*t + a2*t^2 + a3*t^3` over sample points `(t_i, y_i)`.
fn fit_segment(samples: &[(f64, f64)]) -> LutSegment {
    // Try cubic least squares first.
    let mut ata = [[0.0f64; 4]; 4];
    let mut atb = [0.0f64; 4];
    for &(t, y) in samples {
        let p = [1.0, t, t * t, t * t * t];
        for r in 0..4 {
            atb[r] += p[r] * y;
            for c in 0..4 {
                ata[r][c] += p[r] * p[c];
            }
        }
    }
    if let Some([a0, a1, a2, a3]) = solve_linear(ata, atb) {
        let c0 = a0.round();
        let c1 = (a1 / 4.0).round();
        let c2 = (a2 / 4.0).round();
        let c3 = (a3 / 4.0).round();
        if c0 >= f64::from(C0_MIN)
            && c0 <= f64::from(C0_MAX)
            && c1 >= f64::from(C1_MIN)
            && c1 <= f64::from(C1_MAX)
            && c2 >= f64::from(C2_MIN)
            && c2 <= f64::from(C2_MAX)
            && c3 >= f64::from(C3_MIN)
            && c3 <= f64::from(C3_MAX)
        {
            return LutSegment { c0: c0 as i32, c1: c1 as i32, c2: c2 as i32, c3: c3 as i32 };
        }
    }
    // Fallback to quadratic least squares before linear (handles steep-but-smooth curves).
    let mut ata3 = [[0.0f64; 3]; 3];
    let mut atb3 = [0.0f64; 3];
    for &(t, y) in samples {
        let p = [1.0, t, t * t];
        for r in 0..3 {
            atb3[r] += p[r] * y;
            for c in 0..3 {
                ata3[r][c] += p[r] * p[c];
            }
        }
    }
    if let Some([a0, a1, a2]) = solve_linear(ata3, atb3) {
        let c0 = a0.round();
        let c1 = (a1 / 4.0).round();
        let c2 = (a2 / 4.0).round();
        if c0 >= f64::from(C0_MIN)
            && c0 <= f64::from(C0_MAX)
            && c1 >= f64::from(C1_MIN)
            && c1 <= f64::from(C1_MAX)
            && c2 >= f64::from(C2_MIN)
            && c2 <= f64::from(C2_MAX)
        {
            return LutSegment { c0: c0 as i32, c1: c1 as i32, c2: c2 as i32, c3: 0 };
        }
    }
    // Fallback to linear least squares (handles cliff/saturation segments cleanly).
    let mut ata2 = [[0.0f64; 2]; 2];
    let mut atb2 = [0.0f64; 2];
    for &(t, y) in samples {
        let p = [1.0, t];
        for r in 0..2 {
            atb2[r] += p[r] * y;
            for c in 0..2 {
                ata2[r][c] += p[r] * p[c];
            }
        }
    }
    let [a0, a1] = solve_linear(ata2, atb2).unwrap_or([samples[0].1, 0.0]);
    let c1 = (a1 / 4.0).round().clamp(f64::from(C1_MIN), f64::from(C1_MAX)) as i32;
    // Recenter c0 to minimize mean error if c1 was clamped.
    let mean_t: f64 = samples.iter().map(|&(t, _)| t).sum::<f64>() / samples.len() as f64;
    let mean_y: f64 = samples.iter().map(|&(_, y)| y).sum::<f64>() / samples.len() as f64;
    let c0_f = if (a1 / 4.0).round() as i32 != c1 { mean_y - 4.0 * f64::from(c1) * mean_t } else { a0 };
    let c0 = c0_f.round().clamp(f64::from(C0_MIN), f64::from(C0_MAX)) as i32;
    LutSegment { c0, c1, c2: 0, c3: 0 }
}

pub(crate) fn fit_16bit(
    func: &LutFunc, input: crate::quant::Quant, e1: u32, out: Range,
) -> Result<[LutSegment; 64]> {
    if let LutFunc::Custom(segs) = func {
        validate(segs)?;
        return Ok(**segs);
    }
    let dx = 1024.0 * f64::from(1 << (e1 - 1)) * f64::from(input.scale);
    let q = out.quant16()?;
    let mut table = [LutSegment { c0: 0, c1: 0, c2: 0, c3: 0 }; 64];
    for (k, slot) in table.iter_mut().enumerate() {
        let base = if k < 32 { k as i32 } else { k as i32 - 64 };
        let mut samples = [(0.0, 0.0); 17];
        for (i, point) in samples.iter_mut().enumerate() {
            let t = i as f64 / 16.0;
            let y = eval_func(func, (f64::from(base) + t) * dx);
            let code = (y / f64::from(q.scale) + f64::from(q.zero)).clamp(0.0, 65535.0);
            if !code.is_finite() { fail!("nonfinite LUT value in segment {k}"); }
            *point = (t, (code - 32768.0) * 4.0);
        }
        *slot = fit_segment(&samples);
    }
    validate(&table)?;
    // Include the rounding of the input shift, saturation and coefficient
    // truncation. Bound the total error to 1/1024 of the output range.
    for code in 0..=65535 {
        let offset = code - input.zero;
        let x = f64::from(offset) * f64::from(input.scale);
        let ideal = (eval_func(func, x) / f64::from(q.scale) + f64::from(q.zero)).round().clamp(0.0, 65535.0);
        let u = ((i64::from(offset) + (1 << (e1 - 1))) >> e1) * 2;
        let got = eval_fixed_16(&table, u);
        if !ideal.is_finite() || got.abs_diff(ideal as u16) > 64 {
            fail!("A16W8 LUT error exceeds 64 codes at input {code}: got {got}, expected {ideal}");
        }
    }
    Ok(table)
}

/// Fit a 64-segment cubic polynomial LUT for `func` onto 8-bit output range `out`.
///
/// - `dx`: real input width of one segment (`8 * s_i` for standalone 8-bit LUT,
///   `512 * 2^e1 * s_i * s_w` for fused 8-bit Conv + LUT).
/// - `input_zero`: standalone byte zero point, or `None` for the signed Conv accumulator.
pub fn fit_8bit(func: &LutFunc, dx: f64, out: Range, input_zero: Option<i32>) -> Result<[LutSegment; 64]> {
    if let LutFunc::Custom(segs) = func {
        validate(segs)?;
        return Ok(**segs);
    }
    if !(dx.is_finite() && dx > 0.0) {
        fail!("lut: invalid segment width {dx}");
    }
    let qo = out.quant()?;
    let so = f64::from(qo.scale);
    let zo = f64::from(qo.zero);
    let mut table = [LutSegment { c0: 0, c1: 0, c2: 0, c3: 0 }; 64];
    let mut samples = Vec::with_capacity(17);
    for (k, slot) in table.iter_mut().enumerate() {
        let s_k = if k < 32 { k as i32 } else { k as i32 - 64 };
        let x0 = f64::from(s_k) * dx;
        samples.clear();
        if input_zero.is_some() {
            // Include t = 1.0 (9 points) so segment k-1 matches segment k cleanly at boundary u_hw = u - 1.
            for j in 0..=8 {
                let t = f64::from(j) / 8.0;
                let y = eval_func(func, x0 + t * dx);
                let q_ideal = (y / so + zo).clamp(0.0, 255.0);
                samples.push((t, (q_ideal - 128.0) * 1024.0));
            }
        } else {
            for j in 0..=16 {
                let t = f64::from(j) / 16.0;
                let y = eval_func(func, x0 + t * dx);
                let q_ideal = (y / so + zo).clamp(0.0, 255.0);
                samples.push((t, (q_ideal - 128.0) * 1024.0));
            }
        }
        *slot = fit_segment(&samples);
    }
    validate(&table)?;
    // Check the actual quantized domain after coefficient rounding and clamping.
    // A legal packed word alone gives no error bound near saturation or a pole.
    let check = |input: i32, x: f64, q22: i64| -> Result<()> {
        let ideal = (eval_func(func, x) / so + zo).round().clamp(0.0, 255.0);
        let got = eval_fixed_8_q22(&table, q22);
        if !ideal.is_finite() || got.abs_diff(ideal as u8) > 2 {
            let segment = (q22 >> 32) & 63;
            fail!("lut: {func:?} segment {segment} exceeds 2 LSB at input {input}: got {got}, expected {ideal}");
        }
        Ok(())
    };
    if let Some(zero) = input_zero {
        for byte in 0..=255 {
            let offset = i64::from(byte) - i64::from(zero);
            check(byte, offset as f64 * (dx / 8.0), standalone_q22(offset))?;
        }
    } else {
        // Fused Conv doubles the shifted accumulator and saturates to signed 16 bits.
        for u in (-32768..=32766).step_by(2).chain([32767]) {
            check(u, f64::from(u) * (dx / 1024.0), i64::from(u) << 22)?;
        }
    }
    Ok(table)
}
