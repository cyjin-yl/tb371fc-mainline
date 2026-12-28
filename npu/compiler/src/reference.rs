// SPDX-License-Identifier: AGPL-3.0-only
//! The same graph in software, with integers.

use crate::emit::Factors;
use crate::graph::{Graph, Kind, Range, Shape};
use crate::lower::{Lowered, lower};
use crate::lut;
use crate::network::{add_weights, at_step, factors};
use crate::plan::LayerPlan;
use crate::quant::{self, Output};
use crate::{Result, fail};

/// How the two right shifts of the output stage round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rounding {
    /// add half before `>> e1`
    pub first: bool,
    /// add half before `>> e2`
    pub second: bool,
}

impl Default for Rounding {
    fn default() -> Self {
        Rounding { first: true, second: true }
    }
}

fn shift(x: i64, by: u32, round: bool) -> i64 {
    if round && by > 0 { (x + (1 << (by - 1))) >> by } else { x >> by }
}

fn output(sum: i64, o: &Output, r: Rounding, most: i64, relu: bool) -> i64 {
    let x = shift(sum, o.e1, r.first).clamp(-32768, 32767);
    let mut y = shift(x * i64::from(o.m), o.e2, r.second);
    if relu && y < 0 {
        y = 0;
    }
    (y + i64::from(o.zo)).clamp(0, most)
}

/// Run the graph on NHWC bytes. For the choices that change results see [`run_plans`].
pub fn run(graph: &Graph, inputs: &[Vec<u8>], rounding: Rounding) -> Result<Vec<u8>> {
    run_plans(&lower(graph)?, &[], inputs, rounding)
}

/// The same for the plans of a compiled network. Two of them change the result: the form
/// for few channels has 16 bit values in between, and an add has its own factors.
pub fn run_plans(
    l: &Lowered,
    plans: &[LayerPlan],
    inputs: &[Vec<u8>],
    rounding: Rounding,
) -> Result<Vec<u8>> {
    Ok(run_layers(l, plans, inputs, rounding)?.pop().unwrap_or_default())
}

/// The same, with the result of every layer of the graph. It is empty where the plan
/// keeps 16 bit values.
pub fn run_layers(
    l: &Lowered,
    plans: &[LayerPlan],
    inputs: &[Vec<u8>],
    rounding: Rounding,
) -> Result<Vec<Vec<u8>>> {
    let (data, bytes) = run_tensors(l, plans, inputs, rounding)?;
    let mut layers: Vec<Vec<u8>> = Vec::new();
    for s in &l.steps {
        layers.resize(s.layer + 1, vec![]);
        if bytes[s.to] == 1 {
            layers[s.layer] = data[s.to].iter().map(|&x| x as u8).collect();
        } else if s.shape.bytes == 2 {
            layers[s.layer] = data[s.to].iter().flat_map(|x| x.to_le_bytes()).collect();
        }
    }
    Ok(layers)
}

/// The values of every tensor, and how many bytes each value has.
pub fn run_tensors(
    l: &Lowered,
    plans: &[LayerPlan],
    inputs: &[Vec<u8>],
    rounding: Rounding,
) -> Result<(Vec<Vec<u16>>, Vec<u32>)> {
    // Tensors as `[y][x][channel]`; 16 bits hold every value there is.
    let mut data: Vec<Vec<u16>> = Vec::new();
    let width = l.steps.first().map_or(1, |s| s.shape.bytes);
    let mut bytes = vec![width; l.tensors.len()];
    for (i, t) in l.tensors.iter().enumerate() {
        let (h, w, d) = t.size;
        let n = h as usize * w as usize * d as usize;
        data.push(match inputs.get(i) {
            Some(x) if x.len() != n * width as usize => fail!("input {i} has {} bytes, expected {h}x{w}x{d}", x.len()),
            Some(x) if width == 2 => x.chunks_exact(2).map(|v| u16::from_le_bytes([v[0], v[1]])).collect(),
            Some(x) => x.iter().map(|&x| x.into()).collect(),
            None => vec![0; n],
        });
    }
    let expected = l
        .tensors
        .iter()
        .filter(|t| t.alias.is_none() && matches!(t.place, crate::lower::Place::Input(_)));
    if expected.clone().count() != inputs.len() {
        fail!("{} inputs, expected {}", inputs.len(), expected.count());
    }
    for (i, step) in l.steps.iter().enumerate() {
        let plan = plans.get(i);
        let src_bytes = bytes[l.resolve(step.from[0])];
        let f = factors(l, i, plan, src_bytes).map_err(|e| at_step(l, i, e))?;
        if raw(plan) {
            bytes[step.to] = 2;
        }
        let result = one(l, i, &f, plan, rounding, &data, src_bytes).map_err(|e| at_step(l, i, e))?;
        // A part of a concat is only some of the channels; scatter places pixels on a strided grid.
        let (o, all) = (step.shape.o as usize, l.tensors[step.to].size.2 as usize);
        let first = step.group as usize * 32;
        if let Some(sc) = step.scatter {
            let (sh, sw) = (step.shape.oh as usize, step.shape.ow as usize);
            let tw = sc.target_w as usize;
            let dst = &mut data[step.to];
            for y in 0..sh {
                let oy = y * sc.sy as usize + sc.py as usize;
                for x in 0..sw {
                    let ox = x * sc.sx as usize + sc.px as usize;
                    let src_at = (y * sw + x) * o;
                    let dst_at = (oy * tw + ox) * all + first;
                    dst[dst_at..dst_at + o].copy_from_slice(&result[src_at..src_at + o]);
                }
            }
        } else {
            for (to, from) in data[step.to].chunks_mut(all).zip(result.chunks(o)) {
                to[first..first + o].copy_from_slice(from);
            }
        }
    }
    Ok((data, bytes))
}

/// Channel-axis argmax of the bytes of a tensor in each point (first index wins ties).
pub fn argmax(data: &[u8], channels: u32) -> Result<Vec<u32>> {
    let c = channels as usize;
    if c == 0 || !data.len().is_multiple_of(c) {
        fail!("argmax: {} bytes is not a multiple of {c} channels", data.len());
    }
    Ok(data
        .chunks_exact(c)
        .map(|px| {
            let mut best_i = 0usize;
            let mut best_v = px[0];
            for (i, &v) in px.iter().enumerate().skip(1) {
                if v > best_v {
                    best_v = v;
                    best_i = i;
                }
            }
            best_i as u32
        })
        .collect())
}

/// Softmax of the bytes of a tensor in each point, as real numbers.
pub fn softmax(data: &[u8], channels: u32, range: Range, beta: f32) -> Result<Vec<f32>> {
    let scale = f64::from(range.quant()?.scale) * f64::from(beta);
    if channels == 0 {
        fail!("softmax: expected at least one channel");
    }
    let exp = |delta: u8| (-f64::from(delta) * scale).exp();
    // For binary masks the signed difference determines both probabilities.
    // Amortize 256 exponentials and 512 divisions over at least 512 pixels.
    // Divide both terms independently to preserve very small probabilities.
    if channels == 2 && data.len() >= 1024 && data.len().is_multiple_of(2) && scale.is_finite() {
        let mut pairs = [[0.0f32; 2]; 511];
        for delta in 0..=255 {
            let e = exp(delta as u8);
            let sum = 1.0 + e;
            let (hi, lo) = ((1.0 / sum) as f32, (e / sum) as f32);
            pairs[255 + delta] = [hi, lo];
            pairs[255 - delta] = [lo, hi];
        }
        let rows = data.as_chunks::<2>().0.iter()
            .map(|&[a, b]| pairs[255 + usize::from(a) - usize::from(b)]);
        return Ok(rows.collect::<Vec<_>>().into_flattened());
    }
    let mut out = Vec::with_capacity(data.len());
    let mut weights = [0.0; 256];
    // A byte differs from its row maximum by at most 255. Reuse those exact
    // exponentials across all points, keeping the original f64 reduction order.
    if data.len() >= weights.len() {
        for (delta, weight) in weights.iter_mut().enumerate() {
            *weight = exp(delta as u8);
        }
        for row in data.chunks(channels as usize) {
            let max = row.iter().copied().max().unwrap();
            // The maximum is from this row, so the subtraction cannot wrap.
            let terms = row.iter().map(|&v| weights[usize::from(max.wrapping_sub(v))]);
            let sum: f64 = terms.clone().sum();
            out.extend(terms.map(|v| (v / sum) as f32));
        }
    } else {
        // A small tensor fits in the scratch array. Compute only the terms used.
        for row in data.chunks(channels as usize) {
            let max = row.iter().copied().max().unwrap();
            let terms = &mut weights[..row.len()];
            for (term, &v) in terms.iter_mut().zip(row) {
                *term = exp(max - v);
            }
            let sum: f64 = terms.iter().sum();
            out.extend(terms.iter().map(|v| (v / sum) as f32));
        }
    }
    Ok(out)
}

/// The result is 16 bit values.
fn raw(plan: Option<&LayerPlan>) -> bool {
    plan.is_some_and(|p| p.few.is_some_and(|f| f.raw))
}

fn one(
    l: &Lowered,
    i: usize,
    f: &Factors,
    plan: Option<&LayerPlan>,
    r: Rounding,
    all: &[Vec<u16>],
    bytes: u32,
) -> Result<Vec<u16>> {
    let step = &l.steps[i];
    let s = step.shape;
    let src0 = l.resolve(step.from[0]);
    let in_d = l.tensors[step.from[0]].size.2 as usize;
    let sliced: Vec<u16>;
    let data: &[u16] = if step.in_group != 0 || s.d as usize != in_d {
        let first = step.in_group as usize * 32;
        let take = s.d as usize;
        sliced = all[src0]
            .chunks(in_d)
            .flat_map(|px| &px[first..first + take])
            .copied()
            .collect();
        &sliced
    } else {
        &all[src0][..]
    };
    let most = if s.bytes == 2 || raw(plan) || f.second.is_some() { 65535 } else { 255 };
    let relu = step.relu;
    let finish = |sum: i64| -> u16 {
        if let Some(table) = f.lut.as_deref() {
            // Fused Conv+LUT (0x57800000): K = 2, so u_lut = 2 * (sum >> e1).
            let u = (shift(sum, f.out.e1, r.first) * 2).clamp(-32768, 32767) as i16;
            return u16::from(lut::eval_fixed_8(table, u));
        }
        let first = output(sum, &f.out, r, most, relu);
        f.second.map_or(first, |b| output(first - i64::from(b.zi), &b, r, 255, false)) as u16
    };
    let zi = i64::from(f.out.zi);
    if let Some(w) = &step.weights {
        let bias = quant::bias(&w.bias, f.input, w.range.quant()?, bytes)?;
        return Ok(weighted(data, &s, &w.data, &bias, &f.out, &finish));
    }
    let d = s.d as usize;
    Ok(match s.kind {
        Kind::Add | Kind::Sub => {
            let weights = plan.and_then(|p| p.add).map_or_else(|| add_weights(l, i), |a| Ok(a.weights))?;
            let signs = if s.kind == Kind::Sub { [1i64, -1i64] } else { [1i64, 1i64] };
            let mut sums = vec![0i64; data.len()];
            for ((&t, w), sign) in step.from.iter().zip(weights).zip(signs) {
                let zero = l.tensors[t].range.activation(s.bytes)?.zero;
                let rt = l.resolve(t);
                for (sum, &x) in sums.iter_mut().zip(&all[rt]) {
                    *sum += sign * (i64::from(x) - i64::from(zero)) * i64::from(w);
                }
            }
            sums.into_iter().map(finish).collect()
        }
        Kind::Mul => {
            let src1 = l.resolve(step.from[1]);
            let zw = i64::from(f.out.zw);
            data.iter()
                .zip(&all[src1])
                .map(|(&a, &b)| finish((i64::from(a) - zi) * (i64::from(b) - zw)))
                .collect()
        }
        Kind::Lut => {
            let Some(table) = f.lut.as_deref() else { fail!("lut step missing table") };
            let z_in = i64::from(f.input.zero);
            data.iter()
                .map(|&x| {
                    if s.bytes == 2 {
                        let u = shift(i64::from(x) - z_in, f.out.e1, r.first) * 2;
                        return lut::eval_fixed_16(table, u);
                    }
                    let u_q22 = lut::standalone_q22(i64::from(x) - z_in);
                    u16::from(lut::eval_fixed_8_q22(table, u_q22))
                })
                .collect()
        }
        Kind::Max => {
            let best = |y, x, c| {
                let mut best = 0;
                window(&s, y, x, |_, p| best = best.max(data[p * d + c]));
                i64::from(best)
            };
            // The same range without ReLU: the values stay as they are.
            let same = !relu && f.out == Output::same(f.input);
            points(&s, |y, x, c| {
                let v = best(y, x, c);
                if same { v as u16 } else { finish(v - zi) }
            })
        }
        _ => points(&s, |y, x, c| {
            let weight = f.means.get((y * s.ow + x) as usize);
            let weight = weight.map_or(1, |&w| i64::from(w) - i64::from(f.out.zw));
            let mut sum = 0;
            window(&s, y, x, |_, p| sum += (i64::from(data[p * d + c]) - zi) * weight);
            finish(sum)
        }),
    })
}

/// Every output value of an operation that keeps the channels.
fn points(s: &Shape, f: impl Fn(u32, u32, usize) -> u16) -> Vec<u16> {
    let mut out = Vec::with_capacity((s.oh * s.ow * s.d) as usize);
    for y in 0..s.oh {
        for x in 0..s.ow {
            out.extend((0..s.d as usize).map(|c| f(y, x, c)));
        }
    }
    out
}

/// Calls `f` with the index of the kernel value and of the input point.
fn window(s: &Shape, y: u32, x: u32, mut f: impl FnMut(usize, usize)) {
    for ky in 0..s.kh {
        for kx in 0..s.kw {
            let (iy, ix) = (y * s.sh + ky, x * s.sw + kx);
            if iy >= s.top && ix >= s.left && iy - s.top < s.h && ix - s.left < s.w {
                f((ky * s.kw + kx) as usize, ((iy - s.top) * s.w + ix - s.left) as usize);
            }
        }
    }
}

fn weighted(
    data: &[u16],
    s: &Shape,
    weights: &[u8],
    bias: &[i32],
    o: &Output,
    finish: &dyn Fn(i64) -> u16,
) -> Vec<u16> {
    let (d, oc) = (s.d as usize, s.o as usize);
    // Accumulate across contiguous output channels. With byte inputs and
    // zero points, 32768 * 255 * 255 < i32::MAX even for all equal signs.
    // A preceding layer can leave 16-bit values, so check the actual data.
    // Keep the possibly full-range bias out of this bound until widening.
    if s.kind != Kind::Conv
        || d == 0
        || oc == 0
        || bias.len() != oc
        || u64::from(s.kh) * u64::from(s.kw) > 32768 / u64::from(s.d)
        || !(0..=255).contains(&o.zi)
        || !(0..=255).contains(&o.zw)
        || !data.iter().all(|&v| v <= 255)
    {
        return weighted_wide(data, s, weights, bias, o, finish);
    }

    let mut out = Vec::with_capacity((s.oh * s.ow) as usize * oc);
    let mut sums = vec![0i32; oc];
    for y in 0..s.oh {
        for x in 0..s.ow {
            sums.fill(0);
            window(s, y, x, |k, p| {
                let row = &data[p * d..(p + 1) * d];
                let w = &weights[k * d * oc..(k + 1) * d * oc];
                for (&v, channel) in row.iter().zip(w.chunks_exact(oc)) {
                    let v = i32::from(v) - o.zi;
                    for (a, &b) in sums.iter_mut().zip(channel) {
                        let w = i32::from(b).wrapping_sub(o.zw);
                        *a = a.wrapping_add(v.wrapping_mul(w));
                    }
                }
            });
            out.extend(sums.iter().zip(bias).map(|(&v, &b)| finish(i64::from(v) + i64::from(b))));
        }
    }
    out
}

fn weighted_wide(
    data: &[u16],
    s: &Shape,
    weights: &[u8],
    bias: &[i32],
    o: &Output,
    finish: &dyn Fn(i64) -> u16,
) -> Vec<u16> {
    let (d, oc) = (s.d as usize, s.o as usize);
    let depthwise = s.kind == Kind::Depthwise;
    let mut out = Vec::with_capacity((s.oh * s.ow) as usize * oc);
    let mut sums = vec![0i64; oc];
    let (zi, zw) = (i64::from(o.zi), i64::from(o.zw));
    for y in 0..s.oh {
        for x in 0..s.ow {
            for (a, b) in sums.iter_mut().zip(bias) {
                *a = i64::from(*b);
            }
            window(s, y, x, |k, p| {
                let row = &data[p * d..(p + 1) * d];
                if depthwise {
                    for c in 0..d {
                        sums[c] += (i64::from(row[c]) - zi) * (i64::from(weights[k * d + c]) - zw);
                    }
                    return;
                }
                for (c, &v) in row.iter().enumerate() {
                    let v = i64::from(v) - zi;
                    let at = (k * d + c) * oc;
                    for (a, &w) in sums.iter_mut().zip(&weights[at..at + oc]) {
                        *a += v * (i64::from(w) - zw);
                    }
                }
            });
            out.extend(sums.iter().map(|&a| finish(a)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn softmax_matches_scalar_bits() {
        let range = Range { min: -8.0, max: 8.0 };
        let check = |data: &[u8], channels: u32, beta: f32| {
            let scale = f64::from(range.quant().unwrap().scale) * f64::from(beta);
            let result = softmax(data, channels, range, beta).unwrap();
            assert_eq!(result.len(), data.len());
            let channels = channels as usize;
            for (row, got) in data.chunks(channels).zip(result.chunks(channels)) {
                let max = row.iter().copied().max().unwrap();
                let exp = |&v: &u8| (-f64::from(max - v) * scale).exp();
                let sum: f64 = row.iter().map(exp).sum();
                for (v, &p) in row.iter().zip(got) {
                    let want = (exp(v) / sum) as f32;
                    assert_eq!(p.to_bits(), want.to_bits());
                }
            }
        };
        // Include every binary pair, ties and probabilities rounding very close to zero.
        let pairs: Vec<_> = (0..=u16::MAX).flat_map(u16::to_le_bytes).collect();
        for beta in [0.125, 1.0, 4.0, 128.0] {
            check(&pairs, 2, beta);
        }
        for n in [0, 1, 255, 256, 1023, 1024, 1025, 10_010] {
            for channels in [1, 2, 3, 21, 1001] {
                check(&pairs[..n], channels, 1.75);
            }
        }
        assert!(softmax(&pairs, 0, range, 1.0).is_err());
    }

    #[test]
    fn byte_conv_matches_wide_before_scaling() {
        let mut s = Shape {
            kind: Kind::Conv, h: 5, w: 8, d: 7, oh: 3, ow: 4, o: 33,
            kh: 3, kw: 3, sh: 2, sw: 2, top: 1, left: 1, stride: 8, bytes: 1,
        };
        let check = |s: &Shape, input: &[u16], weights: &[u8], zi, zw| {
            let o = Output { zi, zw, zo: 0, e1: 1, e2: 1, m: 1 };
            let bias: Vec<_> = (0..s.o).map(|i| if i % 2 == 0 { i32::MIN } else { i32::MAX }).collect();
            let sums = RefCell::new(Vec::new());
            let capture = |v| {
                sums.borrow_mut().push(v);
                0
            };
            weighted_wide(input, s, weights, &bias, &o, &capture);
            let expected = sums.take();
            weighted(input, s, weights, &bias, &o, &capture);
            assert_eq!(sums.take(), expected);
        };
        let mut input: Vec<_> = (0..s.h * s.w * s.d).map(|i| (71 * i % 256) as u16).collect();
        let weights: Vec<_> = (0..s.k() * s.d * s.o).map(|i| (59 * i) as u8).collect();
        check(&s, &input, &weights, 128, 137);
        check(&s, &input, &weights, -1, 127);
        input[5] = u16::MAX;
        check(&s, &input, &weights, 0, 0);

        // Exactly at the accumulator bound, then one channel beyond.
        for depth in [32768, 32769] {
            s = Shape { h: 1, w: 1, d: depth, oh: 1, ow: 1, o: 2, kh: 1, kw: 1,
                        sh: 1, sw: 1, top: 0, left: 0, stride: 1, ..s };
            let input = vec![255; depth as usize];
            let weights = vec![255; 2 * depth as usize];
            check(&s, &input, &weights, 0, 0);
            check(&s, &input, &vec![0; 2 * depth as usize], 0, 255);
        }
    }
}
