// SPDX-License-Identifier: AGPL-3.0-only
//! The input of the compiler: a chain of layers on 8 bit NHWC data.

use crate::{Result, fail, up};

/// Real numbers that the bytes 0 and 255 stand for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range {
    pub min: f32,
    pub max: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Padding {
    Same,
    Valid,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Bias {
    /// Real numbers.
    Real(Vec<f64>),
    /// 32 bit integers; the full integer range stands for `range`.
    Scaled { values: Vec<i32>, range: Range },
}

impl Bias {
    pub fn len(&self) -> usize {
        match self {
            Bias::Real(v) => v.len(),
            Bias::Scaled { values, .. } => values.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Weights of a convolution: bytes in the order `[kh][kw][in][out]`; of a
/// depthwise convolution `[kh][kw][channel]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Weights {
    pub data: Vec<u8>,
    pub range: Range,
    pub bias: Bias,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Any kernel, 1x1 included.
    Conv { channels: u32, weights: Weights, out: Range },
    Depthwise { weights: Weights, out: Range },
    /// Keeps the range of its input.
    MaxPool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub op: Op,
    /// height, width
    pub kernel: (u32, u32),
    pub stride: (u32, u32),
    pub padding: Padding,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Graph {
    /// height, width, channels
    pub input: (u32, u32, u32),
    pub range: Range,
    pub layers: Vec<Layer>,
}

/// Sizes of one layer, without any choice of the compiler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    pub h: u32,
    pub w: u32,
    pub d: u32,
    pub oh: u32,
    pub ow: u32,
    pub o: u32,
    pub kh: u32,
    pub kw: u32,
    pub sh: u32,
    pub sw: u32,
    pub top: u32,
    pub left: u32,
}

impl Shape {
    pub fn groups_in(&self) -> u32 {
        up(self.d, 32)
    }
    pub fn groups_out(&self) -> u32 {
        up(self.o, 32)
    }
    pub fn k(&self) -> u32 {
        self.kh * self.kw
    }
}

/// Largest size of one side of a tensor. Keeps all products inside 32 bits.
const MAX_SIDE: u32 = 4096;

fn axis(n: u32, k: u32, s: u32, padding: Padding) -> Result<(u32, u32)> {
    match padding {
        Padding::Same => {
            let o = up(n, s);
            Ok((o, ((o - 1) * s + k).saturating_sub(n) / 2))
        }
        Padding::Valid if k <= n => Ok(((n - k) / s + 1, 0)),
        Padding::Valid => fail!("the kernel ({k}) is larger than the input ({n})"),
    }
}

impl Graph {
    /// Check the graph and compute the sizes of all layers.
    pub fn shapes(&self) -> Result<Vec<Shape>> {
        if self.layers.is_empty() || self.layers.len() > 5 {
            fail!("{} layers; 1 to 5 are supported", self.layers.len());
        }
        let (mut h, mut w, mut d) = self.input;
        let mut shapes = Vec::new();
        for (i, l) in self.layers.iter().enumerate() {
            let s = l.shape(h, w, d).map_err(|e| crate::Error(format!("layer {i}: {e}")))?;
            (h, w, d) = (s.oh, s.ow, s.o);
            shapes.push(s);
        }
        Ok(shapes)
    }

    /// height, width, channels of the result
    pub fn output(&self) -> Result<(u32, u32, u32)> {
        let shapes = self.shapes()?;
        let s = shapes[shapes.len() - 1];
        Ok((s.oh, s.ow, s.o))
    }
}

impl Layer {
    fn shape(&self, h: u32, w: u32, d: u32) -> Result<Shape> {
        let ((kh, kw), (sh, sw)) = (self.kernel, self.stride);
        let o = match &self.op {
            Op::Conv { channels, .. } => *channels,
            _ => d,
        };
        for n in [h, w, d, o, kh, kw, sh, sw] {
            if n == 0 || n > MAX_SIDE {
                fail!("size {n} is not in 1 to {MAX_SIDE}");
            }
        }
        if kh * kw > 49 {
            fail!("kernel {kh}x{kw}: more than 49 values are not supported");
        }
        let (oh, top) = axis(h, kh, sh, self.padding)?;
        let (ow, left) = axis(w, kw, sw, self.padding)?;
        let s = Shape { h, w, d, oh, ow, o, kh, kw, sh, sw, top, left };
        let (weights, count) = match &self.op {
            Op::Conv { weights, .. } => (weights, (s.k() * d) as usize * o as usize),
            Op::Depthwise { weights, .. } => (weights, (s.k() * d) as usize),
            Op::MaxPool => return Ok(s),
        };
        if weights.data.len() != count {
            fail!("{} weights, expected {count}", weights.data.len());
        }
        if weights.bias.len() != o as usize {
            fail!("{} biases, expected {o}", weights.bias.len());
        }
        Ok(s)
    }
}
