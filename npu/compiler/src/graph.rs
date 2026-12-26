// SPDX-License-Identifier: AGPL-3.0-only
//! The input of the compiler: layers on 8 bit NHWC tensors.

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
    /// Explicit zero-point padding on each side, e.g. from fusing a TFLite PAD into a VALID op.
    Explicit { top: u32, bottom: u32, left: u32, right: u32 },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Bias {
    /// Real numbers.
    Real(Vec<f64>),
    /// Integers in steps of input scale times weight scale.
    Raw(Vec<i32>),
    /// 32 bit integers; the full integer range stands for `range`.
    Scaled { values: Vec<i32>, range: Range },
}

impl Bias {
    pub fn len(&self) -> usize {
        match self {
            Bias::Real(v) => v.len(),
            Bias::Raw(v) => v.len(),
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

/// One segment of the NPU230 64-segment piecewise-cubic polynomial LUT (`2c000000..2cfc0000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LutSegment {
    /// 18-bit signed constant term (`-131072..=131071`).
    pub c0: i32,
    /// 16-bit signed linear term (`-32768..=32767`).
    pub c1: i32,
    /// 15-bit signed quadratic term (`-16384..=16383`).
    pub c2: i32,
    /// 15-bit signed cubic term (`-16384..=16383`).
    pub c3: i32,
}

/// Unary function evaluated by the hardware 64-segment cubic polynomial LUT.
#[derive(Debug, Clone, PartialEq)]
pub enum LutFunc {
    Sigmoid,
    Tanh,
    Gelu,
    Silu,
    HardSwish,
    Exp,
    Rsqrt { eps: f32 },
    /// Computes `scale / x` (clamped for `x <= 1e-6`).
    Recip { scale: f32 },
    Square,
    Custom(Box<[LutSegment; 64]>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Any kernel, 1x1 included.
    Conv { channels: u32, weights: Weights, out: Range },
    /// Convolution with fused 64-segment cubic polynomial LUT in the output stage (`+64` ins).
    /// `pre` is the expected pre-activation range used to size the LUT input shift `e1`.
    ConvLut { channels: u32, weights: Weights, pre: Range, func: LutFunc, out: Range },
    Depthwise { weights: Weights, out: Range },
    /// Keeps the range of its input.
    MaxPool,
    /// Mean of the real values in the window; keeps the range of its input.
    AvgPool,
    /// The same values, in another range if there is one.
    Copy { out: Option<Range> },
    /// Native ReLU / ReLU-X (`bit 31` of SHIFT clamps pre-`zo` value `>= 0`).
    /// Fuses into a single-reader producer with 0 extra instructions when safe.
    Relu { out: Range },
    /// Sum of two tensors of the same size.
    Add { out: Range },
    /// Native elementwise difference `A - B` of two tensors of the same size (24 ins).
    Sub { out: Range, relu: bool },
    /// Native elementwise product `A * B` of two tensors of the same size (20 ins).
    Mul { out: Range, relu: bool },
    /// Standalone 8-bit 64-segment cubic polynomial LUT (84 ins).
    Lut { func: LutFunc, out: Range },
    /// Spatial broadcast of `(1,1,C)`, `(H,1,C)`, or `(1,W,C)` to `(oh, ow, C)`.
    Broadcast { oh: u32, ow: u32 },
    /// Zero-copy spatial reshape `(h, w, d) -> (oh, ow, d)` when `h * w == oh * ow` and `d <= 32`.
    Reshape { oh: u32, ow: u32 },
    /// Tensors next to each other in depth. The range includes those of all inputs.
    Concat,
    /// Select or permute channels of a tensor: output channel `i` is input `channels[i]`.
    Select { channels: Vec<u32> },
    /// Spatial interleave of `sy * sx` phase tensors into `(oh, ow, C)`.
    /// Input `py * sx + px` supplies output coordinates `(y * sy + py, x * sx + px)`.
    Interleave { sy: u32, sx: u32, oh: u32, ow: u32 },
}

/// Kernel, stride and padding have no meaning for copy, add and concat.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub op: Op,
    /// The tensors it reads: first the inputs of the graph have numbers, then
    /// the results of the layers.
    pub from: Vec<usize>,
    /// height, width
    pub kernel: (u32, u32),
    pub stride: (u32, u32),
    pub padding: Padding,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Input {
    /// height, width, channels
    pub size: (u32, u32, u32),
    pub range: Range,
}

/// The last layer makes the output.
#[derive(Debug, Clone, PartialEq)]
pub struct Graph {
    pub inputs: Vec<Input>,
    pub layers: Vec<Layer>,
}

/// What a layer of the file does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Conv,
    Depthwise,
    /// Also a copy / standalone ReLU, which is a window of one value.
    Max,
    /// Without padding.
    Average,
    /// With padding: every output place has its own weight.
    AveragePadded,
    Add,
    /// Native elementwise subtract (24 ins, bit 24 of `27040008`).
    Sub,
    /// Native elementwise multiply (20 ins, dual DRAM reads ch 0 & 2).
    Mul,
    /// Standalone 8-bit 64-segment cubic LUT (84 ins).
    Lut,
}

/// Sizes of one layer, without any choice of the compiler except how its input
/// lies in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    pub kind: Kind,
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
    /// Columns of the input in memory; more than `w` after extra columns.
    pub stride: u32,
    /// Bytes of one input value: 2 after a convolution that keeps its 16 bit results.
    pub bytes: u32,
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
pub(crate) const MAX_SIDE: u32 = 4096;

fn axis(n: u32, k: u32, s: u32, padding: Padding, vertical: bool) -> Result<(u32, u32)> {
    match padding {
        Padding::Same => {
            let o = up(n, s);
            Ok((o, ((o - 1) * s + k).saturating_sub(n) / 2))
        }
        Padding::Valid if k <= n => Ok(((n - k) / s + 1, 0)),
        Padding::Valid => fail!("the kernel ({k}) is larger than the input ({n})"),
        Padding::Explicit { top, bottom, left, right } => {
            let (before, after) = if vertical { (top, bottom) } else { (left, right) };
            let Some(total) = n.checked_add(before).and_then(|x| x.checked_add(after)) else {
                fail!("padding overflow");
            };
            if k > total {
                fail!("the kernel ({k}) is larger than the padded input ({total})");
            }
            Ok(((total - k) / s + 1, before))
        }
    }
}

impl Graph {
    /// Layers that read the results of each other in order.
    pub fn chain(size: (u32, u32, u32), range: Range, mut layers: Vec<Layer>) -> Graph {
        for (i, l) in layers.iter_mut().enumerate() {
            l.from = vec![i];
        }
        Graph { inputs: vec![Input { size, range }], layers }
    }

    /// Whether cutting a part `[from..end)` exports at most its final tensor `end - 1`
    /// to later layers `end..`. Older tensors (`< inputs.len() + from`) are already
    /// available in host memory as earlier part outputs or original graph inputs.
    pub(crate) fn can_cut_from(&self, from: usize, end: usize) -> bool {
        let start_t = self.inputs.len() + from;
        let last_t = self.inputs.len() + end - 1;
        self.layers[end..].iter().flat_map(|l| &l.from).all(|&t| t < start_t || t >= last_t)
    }

    /// Layers `from..to` as a standalone graph, plus the original tensor indices that feed it.
    pub(crate) fn part_with(&self, from: usize, to: usize, sizes: &[Input]) -> (Graph, Vec<usize>) {
        let start_t = self.inputs.len() + from;
        let mut ext: Vec<usize> = self.layers[from..to]
            .iter()
            .flat_map(|l| l.from.iter().copied())
            .filter(|&t| t < start_t)
            .collect();
        ext.sort_unstable();
        ext.dedup();
        if from == 0 && ext.len() == self.inputs.len() {
            ext = (0..self.inputs.len()).collect();
        }
        let inputs: Vec<Input> = ext.iter().map(|&t| sizes[t]).collect();
        let mut layers = self.layers[from..to].to_vec();
        for l in &mut layers {
            for t in &mut l.from {
                if *t < start_t {
                    *t = ext.iter().position(|&x| x == *t).expect("external input present");
                } else {
                    *t = ext.len() + (*t - start_t);
                }
            }
        }
        (Graph { inputs, layers }, ext)
    }
}

impl Op {
    pub(crate) fn weights(&self) -> Option<&Weights> {
        match self {
            Op::Conv { weights, .. }
            | Op::ConvLut { weights, .. }
            | Op::Depthwise { weights, .. } => Some(weights),
            _ => None,
        }
    }
}

impl Layer {
    pub fn new(op: Op, kernel: (u32, u32), stride: (u32, u32), padding: Padding) -> Layer {
        Layer { op, from: vec![], kernel, stride, padding }
    }

    /// Sizes for an input of `h`, `w`, `d`. Not for concat.
    pub(crate) fn shape(&self, (h, w, d): (u32, u32, u32)) -> Result<Shape> {
        let point = matches!(
            self.op,
            Op::Copy { .. } | Op::Relu { .. } | Op::Add { .. } | Op::Sub { .. } | Op::Mul { .. } | Op::Lut { .. }
        );
        let ((kh, kw), (sh, sw)) = if point { ((1, 1), (1, 1)) } else { (self.kernel, self.stride) };
        let o = match &self.op {
            Op::Conv { channels, .. } | Op::ConvLut { channels, .. } => *channels,
            _ => d,
        };
        for n in [h, w, d, o, kh, kw, sh, sw] {
            if n == 0 || n > MAX_SIDE {
                fail!("size {n} is not in 1 to {MAX_SIDE}");
            }
        }
        // The largest window in any sample.
        if kh * kw > 315 {
            fail!("kernel {kh}x{kw}: more than 315 values are not supported");
        }
        let (oh, top) = axis(h, kh, sh, self.padding, true)?;
        let (ow, left) = axis(w, kw, sw, self.padding, false)?;
        let kind = match self.op {
            Op::Conv { .. } | Op::ConvLut { .. } => Kind::Conv,
            Op::Depthwise { .. } => Kind::Depthwise,
            Op::MaxPool | Op::Copy { .. } | Op::Relu { .. } => Kind::Max,
            Op::AvgPool
                if top > 0
                    || left > 0
                    || (oh - 1) * sh + kh > top + h
                    || (ow - 1) * sw + kw > left + w =>
            {
                Kind::AveragePadded
            }
            Op::AvgPool => Kind::Average,
            Op::Add { .. } => Kind::Add,
            Op::Sub { .. } => Kind::Sub,
            Op::Mul { .. } => Kind::Mul,
            Op::Lut { .. } => Kind::Lut,
            Op::Broadcast { .. } => fail!("broadcast is not a layer of the file"),
            Op::Reshape { .. } => fail!("reshape is not a layer of the file"),
            Op::Concat => fail!("concat is not a layer of the file"),
            Op::Select { .. } => fail!("select is not a layer of the file"),
            Op::Interleave { .. } => fail!("interleave is not a layer of the file"),
        };
        let s = Shape { kind, h, w, d, oh, ow, o, kh, kw, sh, sw, top, left, stride: w, bytes: 1 };
        let Some(weights) = self.op.weights() else { return Ok(s) };
        let count = (s.k() * d) as usize * if kind == Kind::Conv { o as usize } else { 1 };
        if weights.data.len() != count {
            fail!("{} weights, expected {count}", weights.data.len());
        }
        if weights.bias.len() != o as usize {
            fail!("{} biases, expected {o}", weights.bias.len());
        }
        Ok(s)
    }
}
