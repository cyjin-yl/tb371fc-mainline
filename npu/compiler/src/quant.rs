// SPDX-License-Identifier: AGPL-3.0-only
//! Scales, zero points and the integer factors of the output stage.

use crate::graph::{Bias, Range};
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
    pub fn new(input: Quant, weights: Quant, out: Range) -> Result<Output> {
        Output::to(input, weights, out, out.quant()?)
    }

    /// The two steps of the form for few channels: to 16 bits, then to 8 bits.
    pub fn steps(input: Quant, weights: Quant, out: Range) -> Result<(Output, Output)> {
        let last = out.quant()?;
        let scale = (out.max - out.min) / 65535.0;
        let zero = rnd((-f64::from(out.min) / f64::from(scale)) as f32 as f64);
        if !scale.is_normal() || !(0.0..=65535.0).contains(&zero) {
            fail!("few channels: the output range must include 0");
        }
        let middle = Quant { scale, zero: zero as i32 };
        let none = Quant { scale: 1.0, zero: 0 };
        Ok((Output::to(input, weights, out, middle)?, Output::to(middle, none, out, last)?))
    }

    fn to(input: Quant, weights: Quant, out: Range, o: Quant) -> Result<Output> {
        let unit = f64::from(input.scale) * f64::from(weights.scale);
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
        let mut m = rnd(factor * f64::from(1u32 << e2)) as u32;
        if m == 0 {
            fail!("the output range is too large for the input and weight ranges");
        }
        while m & 1 == 0 && e2 > 0 {
            m /= 2;
            e2 -= 1;
        }
        Ok(Output { zi: input.zero, zw: weights.zero, zo: o.zero, e1, e2, m })
    }
}

/// The biases in units of input scale * weight scale.
pub fn bias(b: &Bias, input: Quant, weights: Quant) -> Result<Vec<i32>> {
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
        Bias::Scaled { values, range } => {
            let step = (f64::from(range.max) - f64::from(range.min)) / 4294967296.0 / unit;
            values.iter().map(|&v| one(f64::from(v) * step)).collect()
        }
    }
}
