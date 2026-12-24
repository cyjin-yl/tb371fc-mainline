// SPDX-License-Identifier: AGPL-3.0-only
//! The same graph in software, with integers.

use crate::graph::{Graph, Op, Shape, Weights};
use crate::network::{factors, steps};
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

fn output(sum: i64, o: &Output, r: Rounding, most: i64) -> i64 {
    let x = shift(sum, o.e1, r.first).clamp(-32768, 32767);
    (shift(x * i64::from(o.m), o.e2, r.second) + i64::from(o.zo)).clamp(0, most)
}

/// The output stage of a layer.
enum Stage {
    One(Output),
    /// To 16 bits, then to 8 bits: the form for few channels.
    Two(Output, Output),
}

impl Stage {
    fn apply(&self, sum: i64, r: Rounding) -> u8 {
        match self {
            Stage::One(o) => output(sum, o, r, 255) as u8,
            Stage::Two(a, b) => {
                let middle = output(sum, a, r, 65535) - i64::from(b.zi);
                output(middle, b, r, 255) as u8
            }
        }
    }
}

/// Run the graph on NHWC bytes. For the form for few channels see [`run_plans`].
pub fn run(graph: &Graph, input: &[u8], rounding: Rounding) -> Result<Vec<u8>> {
    run_plans(graph, &[], input, rounding)
}

/// The same for the plans of a compiled network. Only the form for few channels
/// changes the result: it rounds twice.
pub fn run_plans(
    graph: &Graph,
    plans: &[LayerPlan],
    input: &[u8],
    rounding: Rounding,
) -> Result<Vec<u8>> {
    let shapes = graph.shapes()?;
    let (mut from, outs) = factors(graph)?;
    let (h, w, d) = graph.input;
    if input.len() != h as usize * w as usize * d as usize {
        fail!("the input has {} bytes, expected {h}x{w}x{d}", input.len());
    }
    let mut data = input.to_vec();
    for (i, ((l, s), o)) in graph.layers.iter().zip(&shapes).zip(&outs).enumerate() {
        data = match &l.op {
            Op::Conv { weights, out, .. } | Op::Depthwise { weights, out } => {
                let bias = quant::bias(&weights.bias, from, weights.range.quant()?)?;
                from = out.quant()?;
                let depthwise = matches!(l.op, Op::Depthwise { .. });
                let two = plans.get(i).map_or(Ok(None), |p| steps(graph, i, p))?;
                let stage = two.map_or(Stage::One(*o), |(a, b)| Stage::Two(a, b));
                let one = |sum| stage.apply(sum, rounding);
                weighted(&data, s, weights, &bias, o, depthwise, &one)
            }
            Op::MaxPool => max_pool(&data, s),
        };
    }
    Ok(data)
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
    data: &[u8],
    s: &Shape,
    weights: &Weights,
    bias: &[i32],
    o: &Output,
    depthwise: bool,
    finish: &dyn Fn(i64) -> u8,
) -> Vec<u8> {
    let (d, oc) = (s.d as usize, s.o as usize);
    let weights = &weights.data;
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

fn max_pool(data: &[u8], s: &Shape) -> Vec<u8> {
    let d = s.d as usize;
    let mut out = vec![0u8; (s.oh * s.ow) as usize * d];
    for y in 0..s.oh {
        for x in 0..s.ow {
            let at = (y * s.ow + x) as usize * d;
            let best = &mut out[at..at + d];
            window(s, y, x, |_, p| {
                for (b, &v) in best.iter_mut().zip(&data[p * d..(p + 1) * d]) {
                    *b = (*b).max(v);
                }
            });
        }
    }
    out
}
