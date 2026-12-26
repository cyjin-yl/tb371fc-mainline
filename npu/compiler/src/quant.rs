// SPDX-License-Identifier: AGPL-3.0-only
//! Scales, zero points and the integer factors of the output stage.

use crate::graph::{Bias, Range, Shape};
use crate::{Result, fail};

/// floor(x + 0.5)
pub fn rnd(x: f64) -> f64 {
    (x + 0.5).floor()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quant {
    pub scale: f32,
    pub zero: i32,
}

impl Range {
    pub fn quant(&self) -> Result<Quant> {
        let (min, max) = (self.min, self.max);
        if !(min.is_finite() && max.is_finite() && min < max) {
            fail!("bad range {min} to {max}");
        }
        let scale = (max - min) / 255.0;
        if !scale.is_normal() {
            fail!("range {min} to {max} is too small or too large");
        }
        let zero = rnd((-f64::from(min) / f64::from(scale)) as f32 as f64);
        if zero.abs() > 32767.0 {
            fail!("range {min} to {max}: the zero point {zero} needs more than 16 bits");
        }
        Ok(Quant { scale, zero: zero as i32 })
    }
}

/// out = zo + ((sum >> e1) * m >> e2)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    pub zi: i32,
    pub zw: i32,
    pub zo: i32,
    pub e1: u32,
    pub e2: u32,
    pub m: u32,
}

impl Output {
    /// For sums in units of `unit`. `o` is the quantisation of the range `out`.
    pub fn new(unit: f64, zi: i32, zw: i32, out: Range, o: Quant) -> Result<Output> {
        let largest = f64::from(out.min.abs().max(out.max.abs())) / unit;
        let mut e1 = 0;
        while (largest / f64::from(1u32 << e1)).floor() > 32767.0 {
            e1 += 1;
            if e1 > 26 {
                fail!("the output range is too large for the input and weight ranges");
            }
        }
        let factor = unit / f64::from(o.scale) * f64::from(1u32 << e1);
        let mut e2 = 15;
        while factor * f64::from(1u32 << e2) >= 32767.5 {
            if e2 == 0 {
                fail!("the output range is too small for the input and weight ranges");
            }
            e2 -= 1;
        }
        let m = rnd(factor * f64::from(1u32 << e2)) as u32;
        if m == 0 {
            fail!("the output range is too large for the input and weight ranges");
        }
        Ok(Output { zi, zw, zo: o.zero, e1, e2, m }.halved())
    }

    /// The smallest factor with the same meaning.
    fn halved(mut self) -> Output {
        while self.m & 1 == 0 && self.e2 > 1 {
            self.m /= 2;
            self.e2 -= 1;
        }
        self
    }

    /// For native `Mul` (`SH0 = 0x11000000`/`0x91000000`: hardware ignores `e1` and multiplies
    /// the signed 16-bit product directly by `m >> e2`).
    pub fn new_mul(unit: f64, zi: i32, zw: i32, o: Quant) -> Result<Output> {
        let factor = unit / f64::from(o.scale);
        let mut e2 = 15;
        while factor * f64::from(1u32 << e2) >= 32767.5 {
            if e2 == 0 {
                fail!("the output range is too small for the mul input ranges");
            }
            e2 -= 1;
        }
        let m = rnd(factor * f64::from(1u32 << e2)) as u32;
        if m == 0 {
            fail!("the output range is too large for the mul input ranges");
        }
        Ok(Output { zi, zw, zo: o.zero, e1: 0, e2, m }.halved())
    }

    /// For values that keep their range.
    pub fn same(q: Quant) -> Output {
        Output { zi: q.zero, zw: 0, zo: q.zero, e1: 0, e2: 1, m: 2 }
    }
}

impl Range {
    pub(crate) fn activation(self, bytes: u32) -> Result<Quant> {
        if bytes == 2 { self.quant16() } else { self.quant() }
    }

    /// Scale and zero point of 16 bit values.
    pub fn quant16(&self) -> Result<Quant> {
        self.quant()?;
        let scale = (self.max - self.min) / 65535.0;
        let zero = rnd((-f64::from(self.min) / f64::from(scale)) as f32 as f64);
        if !scale.is_normal() || !(0.0..=65535.0).contains(&zero) {
            fail!("16-bit activation range must include 0");
        }
        Ok(Quant { scale, zero: zero as i32 })
    }
}

/// Weights of an average pooling with padding: one for each output place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Means {
    pub out: Output,
    /// `[oh][ow]`
    pub weights: Vec<u8>,
}

impl Means {
    pub fn new(s: &Shape, q: Quant) -> Result<Means> {
        // Rows or columns of the image in each window.
        let real = |n: u32, o: u32, k: u32, step: u32, before: u32| {
            (0..o)
                .map(|i| (i * step + k).min(before + n) - (i * step).max(before))
                .collect::<Vec<u32>>()
        };
        let rows = real(s.h, s.oh, s.kh, s.sh, s.top);
        let columns = real(s.w, s.ow, s.kw, s.sw, s.left);
        let counts: Vec<u32> = rows.iter().flat_map(|r| columns.iter().map(move |c| r * c)).collect();
        let (least, most) = (*counts.iter().min().unwrap_or(&1), *counts.iter().max().unwrap_or(&1));
        let mut common = 1u64;
        for &c in &counts {
            let (mut a, mut b) = (common, u64::from(c));
            while b != 0 {
                (a, b) = (b, a % b);
            }
            common = common / a * u64::from(c);
            // Above 2^27 the stock compiler overflows its own LCM and writes m = 0.
            if common >= 1 << 27 {
                fail!("average pooling with padding: the windows have too many different sizes");
            }
        }
        let whole = common / u64::from(least) <= 255;
        let (unit, zw) = if whole {
            (common as f64, 0)
        } else {
            (255.0 / (1.0 / f64::from(least) - 1.0 / f64::from(most)), 0)
        };
        // Single precision matters: some values end in exactly one half.
        let one = |c: u32| 1.0 / c as f32;
        let step = ((f64::from(one(least)) - f64::from(one(most))) / 255.0) as f32;
        let zw = if whole { zw } else { -rnd(f64::from(one(most) / step)) as i32 };
        let weight = |&c: &u32| {
            let w = if whole { rnd(unit / f64::from(c)) } else { rnd(f64::from(one(c) / step)) };
            (w as i32 + zw) as u8
        };
        let weights = counts.iter().map(weight).collect();
        let m = rnd(32768.0 / unit) as u32;
        let out = Output { zi: q.zero, zw, zo: q.zero, e1: 0, e2: 15, m }.halved();
        Ok(Means { out, weights })
    }
}

/// The biases in units of input scale * weight scale. `bytes` is the size of an input value: raw
/// biases count in steps of 8 bit values, and 16 bit values have 257 steps for each of these.
pub fn bias(b: &Bias, input: Quant, weights: Quant, bytes: u32) -> Result<Vec<i32>> {
    let unit = f64::from(input.scale) * f64::from(weights.scale);
    let one = |x: f64| {
        let r = rnd(x);
        if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&r) {
            fail!("a bias does not fit into 32 bits");
        }
        Ok(r as i32)
    };
    match b {
        Bias::Real(v) => v.iter().map(|x| one(x / unit)).collect(),
        Bias::Raw(v) => {
            let steps = if bytes == 2 { 257.0 } else { 1.0 };
            v.iter().map(|&x| one(f64::from(x) * steps)).collect()
        }
        Bias::Scaled { values, range } => {
            let step = (f64::from(range.max) - f64::from(range.min)) / 4294967296.0 / unit;
            values.iter().map(|&v| one(f64::from(v) * step)).collect()
        }
    }
}
