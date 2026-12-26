// SPDX-License-Identifier: AGPL-3.0-only
//! From the layers of a graph to those of the file. Concat has no instructions
//! of its own: its inputs are written next to each other, see "Concat in depth"
//! in the format description. Copies are added where a tensor must move.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::graph::{Bias, Graph, Input, Kind, Layer, LutFunc, MAX_SIDE, Op, Padding, Range, Shape, Weights};
use crate::{Error, Result, fail, up};

/// Where a tensor is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Input(usize),
    /// in the buffer for tensors between layers
    Between,
    Output,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tensor {
    pub size: (u32, u32, u32),
    pub range: Range,
    pub place: Place,
    /// Zero-copy spatial reshape alias pointing to the underlying tensor (`d <= 32`).
    pub alias: Option<usize>,
}

/// Spatial scatter placement into a joint output tensor:
/// step pixel `(y, x)` lands at `(y * sy + py, x * sx + px)` in a tensor of width `target_w`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scatter {
    pub sy: u32,
    pub sx: u32,
    pub py: u32,
    pub px: u32,
    pub target_w: u32,
}

/// One operation of the file. The form for few channels makes two layers of it.
#[derive(Debug, Clone)]
pub struct Step<'a> {
    /// The layer of the graph that needs it.
    pub layer: usize,
    pub shape: Shape,
    pub weights: Option<Cow<'a, Weights>>,
    pub from: Vec<usize>,
    pub to: usize,
    /// First depth group read from `from[0]` (zero-copy input slice for >1024ch ops).
    pub in_group: u32,
    /// First depth group of the result in the tensor `to`.
    pub group: u32,
    /// Optional spatial scatter placement into `to`.
    pub scatter: Option<Scatter>,
    /// Optional 64-segment cubic LUT function (`None` pre-range for standalone `Lut`, `Some(pre)` for `ConvLut`).
    pub lut: Option<(LutFunc, Option<Range>)>,
    /// Hardware ReLU clamp (`bit 31` of final SHIFT instruction).
    pub relu: bool,
}

#[derive(Debug, Clone)]
pub struct Lowered<'a> {
    pub steps: Vec<Step<'a>>,
    pub tensors: Vec<Tensor>,
}

impl Lowered<'_> {
    /// Follow zero-copy reshape aliases to the underlying storage tensor.
    pub fn resolve(&self, mut tensor: usize) -> usize {
        while let Some(root) = self.tensors[tensor].alias {
            tensor = root;
        }
        tensor
    }

    pub fn readers(&self, tensor: usize) -> impl Iterator<Item = &Step<'_>> {
        self.steps.iter().filter(move |s| s.from.iter().any(|&t| self.resolve(t) == tensor))
    }

    /// The same with one more copy at the end. The layer before it can then have extra
    /// columns, which the output of a network cannot.
    pub fn with_copy(mut self) -> Result<Self> {
        let Some(last) = self.steps.last() else { fail!("there is no step") };
        let (layer, from, to) = (last.layer, last.to, self.tensors.len());
        let mut t = self.tensors[from];
        t.alias = None;
        self.tensors.push(t);
        self.tensors[from].place = Place::Between;
        let shape = copy().shape(self.tensors[from].size)?;
        self.steps.push(Step {
            layer,
            shape,
            weights: None,
            from: vec![from],
            to,
            in_group: 0,
            group: 0,
            scatter: None,
            lut: None,
            relu: false,
        });
        Ok(self)
    }
}

fn copy() -> Layer {
    Layer::new(Op::Copy { out: None }, (1, 1), (1, 1), Padding::Valid)
}

/// A concat: which tensors are written into the joint tensor at once.
struct Joint {
    range: Range,
    /// first depth group of each input, and all groups
    groups: Vec<u32>,
    all: u32,
    direct: Vec<bool>,
    /// number of the joint tensor, once there is one
    tensor: Option<usize>,
    size: (u32, u32),
}

impl Joint {
    fn new(graph: &Graph, l: &Layer, sizes: &[Input], readers: &[usize]) -> Result<Joint> {
        let (h, w, _) = sizes[l.from[0]].size;
        let mut range = sizes[l.from[0]].range;
        let (mut groups, mut all) = (Vec::new(), 0);
        for &t in &l.from {
            let s = &sizes[t];
            if (s.size.0, s.size.1) != (h, w) {
                fail!("the inputs of a concat must have the same height and width");
            }
            range = Range { min: range.min.min(s.range.min), max: range.max.max(s.range.max) };
            groups.push(all);
            all += up(s.size.2, 32);
        }
        let direct = l.from.iter().map(|&t| {
            let Some(from) = t.checked_sub(graph.inputs.len()) else { return false };
            readers[t] == 1
                && match graph.layers[from].op {
                    Op::Conv { .. } | Op::Depthwise { .. } | Op::Select { .. } => true,
                    Op::MaxPool | Op::AvgPool | Op::Copy { .. } => sizes[t].range == range,
                    // They do not write rows or have fixed/special output stages.
                    Op::Add { .. }
                    | Op::Sub { .. }
                    | Op::Mul { .. }
                    | Op::Lut { .. }
                    | Op::ConvLut { .. }
                    | Op::Relu { .. }
                    | Op::Broadcast { .. }
                    | Op::Reshape { .. }
                    | Op::Concat
                    | Op::Interleave { .. } => false,
                }
        });
        let direct = direct.collect();
        Ok(Joint { range, groups, all, direct, tensor: None, size: (h, w) })
    }

    fn tensor(&mut self, tensors: &mut Vec<Tensor>) -> usize {
        *self.tensor.get_or_insert_with(|| {
            let (h, w) = self.size;
            let size = (h, w, self.all * 32);
            tensors.push(Tensor { size, range: self.range, place: Place::Between, alias: None });
            tensors.len() - 1
        })
    }
}

/// Spatial interleave: which phase tensors write directly into the joint tensor.
struct InterleaveJoint {
    range: Range,
    sy: u32,
    sx: u32,
    size: (u32, u32, u32),
    direct: Vec<bool>,
    tensor: Option<usize>,
}

impl InterleaveJoint {
    fn new(
        graph: &Graph,
        l: &Layer,
        sy: u32,
        sx: u32,
        oh: u32,
        ow: u32,
        sizes: &[Input],
        readers: &[usize],
    ) -> Result<InterleaveJoint> {
        let mut range = sizes[l.from[0]].range;
        let d = sizes[l.from[0]].size.2;
        for &t in &l.from {
            let s = &sizes[t];
            range = Range { min: range.min.min(s.range.min), max: range.max.max(s.range.max) };
        }
        let direct = l
            .from
            .iter()
            .map(|&t| {
                let Some(from) = t.checked_sub(graph.inputs.len()) else { return false };
                if readers[t] != 1 {
                    return false;
                }
                let src_layer = &graph.layers[from];
                let w_sub = sizes[t].size.1;
                match src_layer.op {
                    Op::Conv { .. } => {
                        if sx > 1 {
                            let in_d = up(sizes[src_layer.from[0]].size.2, 32);
                            let k_area = src_layer.kernel.0 * src_layer.kernel.1;
                            let small_only = k_area == 1 && in_d <= 2;
                            if (small_only && w_sub > 53) || w_sub > 151 {
                                return false;
                            }
                        }
                        true
                    }
                    Op::Depthwise { .. } => sx == 1 || w_sub <= 197,
                    Op::Select { .. } => {
                        let in_d = up(sizes[src_layer.from[0]].size.2, 32);
                        sx == 1 || (w_sub <= 53 || (in_d > 2 && w_sub <= 151))
                    }
                    Op::MaxPool | Op::AvgPool | Op::Copy { .. } => {
                        sizes[t].range == range && (sx == 1 || w_sub <= 193)
                    }
                    Op::Add { .. }
                    | Op::Sub { .. }
                    | Op::Mul { .. }
                    | Op::Lut { .. }
                    | Op::ConvLut { .. }
                    | Op::Relu { .. }
                    | Op::Broadcast { .. }
                    | Op::Reshape { .. }
                    | Op::Concat
                    | Op::Interleave { .. } => false,
                }
            })
            .collect();
        Ok(InterleaveJoint { range, sy, sx, size: (oh, ow, d), direct, tensor: None })
    }

    fn tensor(&mut self, tensors: &mut Vec<Tensor>) -> usize {
        *self.tensor.get_or_insert_with(|| {
            tensors.push(Tensor { size: self.size, range: self.range, place: Place::Between, alias: None });
            tensors.len() - 1
        })
    }

    fn scatter_for(&self, k: usize) -> Scatter {
        let py = (k as u32) / self.sx;
        let px = (k as u32) % self.sx;
        Scatter { sy: self.sy, sx: self.sx, py, px, target_w: self.size.1 }
    }
}

/// A 1x1 convolution that moves channels: output `i` is input `from[i]`.
fn gather(from: &[u32], inputs: u32, range: Range) -> Layer {
    let mut data = vec![0; inputs as usize * from.len()];
    for (o, &c) in from.iter().enumerate() {
        data[c as usize * from.len() + o] = 1;
    }
    let weights = Weights {
        data,
        range: Range { min: 0.0, max: 255.0 },
        bias: Bias::Real(vec![0.0; from.len()]),
    };
    let op = Op::Conv { channels: from.len() as u32, weights, out: range };
    Layer::new(op, (1, 1), (1, 1), Padding::Valid)
}

/// Sizes and ranges of all tensors: the inputs, then the results of the layers.
pub fn sizes(graph: &Graph) -> Result<Vec<Input>> {
    if graph.inputs.is_empty() || graph.layers.is_empty() {
        fail!("the graph has {} inputs and {} layers", graph.inputs.len(), graph.layers.len());
    }
    let mut all = graph.inputs.clone();
    for (i, l) in graph.layers.iter().enumerate() {
        let one = || -> Result<Input> {
            let count = match l.op {
                Op::Add { .. } | Op::Sub { .. } | Op::Mul { .. } => 2..=2,
                Op::Concat => 2..=usize::MAX,
                Op::Interleave { sy, sx, .. } => {
                    let n = (sy as usize).saturating_mul(sx as usize);
                    n..=n
                }
                _ => 1..=1,
            };
            if !count.contains(&l.from.len()) {
                fail!("it cannot have {} inputs", l.from.len());
            }
            if l.from.iter().any(|&t| t >= all.len()) {
                fail!("it reads a tensor that is made later");
            }
            let first = all[l.from[0]];
            let (h, w, d) = first.size;
            let mut size = (h, w, l.from.iter().map(|&t| all[t].size.2).sum());
            let mut range = first.range;
            match &l.op {
                Op::Concat => {
                    for &t in &l.from {
                        range.min = range.min.min(all[t].range.min);
                        range.max = range.max.max(all[t].range.max);
                    }
                    return Ok(Input { size, range });
                }
                Op::Add { .. } | Op::Sub { .. } | Op::Mul { .. }
                    if all[l.from[1]].size != (h, w, d) =>
                {
                    fail!("the inputs of an elementwise op must have the same size");
                }
                Op::Conv { out, .. }
                | Op::ConvLut { out, .. }
                | Op::Depthwise { out, .. }
                | Op::Add { out }
                | Op::Sub { out, .. }
                | Op::Mul { out, .. }
                | Op::Lut { out, .. }
                | Op::Relu { out } => range = *out,
                Op::Copy { out } => range = out.unwrap_or(range),
                Op::Broadcast { oh, ow } => {
                    let (oh, ow) = (*oh, *ow);
                    if oh == 0 || ow == 0 || oh > MAX_SIDE || ow > MAX_SIDE {
                        fail!("broadcast size {oh}x{ow} is not in 1 to {MAX_SIDE}");
                    }
                    if (h != 1 && h != oh) || (w != 1 && w != ow) || oh < h || ow < w {
                        fail!("broadcast ({h},{w}) -> ({oh},{ow}) is not supported");
                    }
                    return Ok(Input { size: (oh, ow, d), range });
                }
                Op::Reshape { oh, ow } => {
                    let (oh, ow) = (*oh, *ow);
                    if oh == 0 || ow == 0 || oh > MAX_SIDE || ow > MAX_SIDE {
                        fail!("reshape size {oh}x{ow} is not in 1 to {MAX_SIDE}");
                    }
                    if u64::from(h) * u64::from(w) != u64::from(oh) * u64::from(ow) {
                        fail!("reshape ({h},{w}) -> ({oh},{ow}) changes element count");
                    }
                    if up(d, 32) != 1 {
                        fail!("zero-copy spatial reshape requires <= 32 channels, got {d}");
                    }
                    return Ok(Input { size: (oh, ow, d), range });
                }
                Op::Select { channels } => {
                    if channels.is_empty() || channels.len() > MAX_SIDE as usize {
                        fail!("select needs 1 to {MAX_SIDE} channels");
                    }
                    if let Some(&c) = channels.iter().find(|&&c| c >= d) {
                        fail!("select channel {c} is out of range for {d} channels");
                    }
                    return Ok(Input { size: (h, w, channels.len() as u32), range });
                }
                Op::Interleave { sy, sx, oh, ow } => {
                    let (sy, sx, oh, ow) = (*sy, *sx, *oh, *ow);
                    if sy == 0 || sx == 0 || oh < sy || ow < sx || oh > MAX_SIDE || ow > MAX_SIDE {
                        fail!("interleave bad stride {sy},{sx} or size {oh},{ow}");
                    }
                    for py in 0..sy {
                        for px in 0..sx {
                            let idx = (py * sx + px) as usize;
                            let t = all[l.from[idx]];
                            let exp_h = up(oh - py, sy);
                            let exp_w = up(ow - px, sx);
                            if t.size != (exp_h, exp_w, d) {
                                fail!(
                                    "interleave phase ({py},{px}) has size {:?}, expected ({exp_h},{exp_w},{d})",
                                    t.size
                                );
                            }
                            range.min = range.min.min(t.range.min);
                            range.max = range.max.max(t.range.max);
                        }
                    }
                    return Ok(Input { size: (oh, ow, d), range });
                }
                Op::MaxPool | Op::AvgPool => {}
            }
            let s = l.shape(first.size)?;
            size = (s.oh, s.ow, s.o);
            Ok(Input { size, range })
        };
        let tensor = one().map_err(|e| Error(format!("layer {i}: {e}")))?;
        all.push(tensor);
    }
    Ok(all)
}

struct Lower<'a> {
    out: Lowered<'a>,
    layer: usize,
}

impl<'a> Lower<'a> {
    fn tensor(&mut self, t: Input, last: bool) -> usize {
        let place = if last { Place::Output } else { Place::Between };
        self.out.tensors.push(Tensor { size: t.size, range: t.range, place, alias: None });
        self.out.tensors.len() - 1
    }

    fn step(
        &mut self,
        l: Cow<'a, Layer>,
        from: Vec<usize>,
        to: usize,
        group: u32,
        scatter: Option<Scatter>,
    ) -> Result<()> {
        self.step_slice(l, from, to, 0, None, group, scatter)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_slice(
        &mut self,
        l: Cow<'a, Layer>,
        from: Vec<usize>,
        to: usize,
        in_group: u32,
        chunk_d: Option<u32>,
        group: u32,
        scatter: Option<Scatter>,
    ) -> Result<()> {
        let mut sz = self.out.tensors[from[0]].size;
        if let Some(d) = chunk_d {
            sz.2 = d;
        }
        let shape = l.shape(sz)?;
        let (lut, relu) = match &l.op {
            Op::Lut { func, .. } => (Some((func.clone(), None)), false),
            Op::ConvLut { func, pre, .. } => (Some((func.clone(), Some(*pre))), false),
            Op::Relu { .. } => (None, true),
            Op::Sub { relu, .. } | Op::Mul { relu, .. } => (None, *relu),
            _ => (None, false),
        };
        let weights = match l {
            Cow::Borrowed(l) => l.op.weights().map(Cow::Borrowed),
            Cow::Owned(l) => match l.op {
                Op::Conv { weights, .. }
                | Op::ConvLut { weights, .. }
                | Op::Depthwise { weights, .. } => Some(Cow::Owned(weights)),
                _ => None,
            },
        };
        self.out.steps.push(Step {
            layer: self.layer,
            shape,
            weights,
            from,
            to,
            in_group,
            group,
            scatter,
            lut,
            relu,
        });
        Ok(())
    }

    fn copy(&mut self, from: usize, to: usize, group: u32, scatter: Option<Scatter>) -> Result<()> {
        self.step(Cow::Owned(copy()), vec![from], to, group, scatter)
    }

    /// Broadcast a 1-wide or 1-high tensor to `target` along one axis using verified `Copy` + `Scatter`.
    fn broadcast_1d(&mut self, src: usize, target: u32, vertical: bool) -> Result<usize> {
        let range = self.out.tensors[src].range;
        let (h, w, d) = self.out.tensors[src].size;
        if target == 1 {
            return Ok(src);
        }
        let mut cache: HashMap<u32, usize> = HashMap::new();
        cache.insert(1, src);
        fn build(
            this: &mut Lower<'_>,
            cache: &mut HashMap<u32, usize>,
            base: (u32, u32, u32),
            range: Range,
            n: u32,
            vertical: bool,
        ) -> Result<usize> {
            if let Some(&t) = cache.get(&n) {
                return Ok(t);
            }
            let (bh, bw, bd) = base;
            let (parts, stride) = if n.is_multiple_of(2) {
                let a = build(this, cache, base, range, n / 2, vertical)?;
                (vec![a, a], 2)
            } else if n.is_multiple_of(3) {
                let a = build(this, cache, base, range, n / 3, vertical)?;
                (vec![a, a, a], 3)
            } else {
                let a = build(this, cache, base, range, n.div_ceil(2), vertical)?;
                let b = build(this, cache, base, range, n / 2, vertical)?;
                (vec![a, b], 2)
            };
            let (sy, sx, oh, ow) = if vertical { (stride, 1, n, bw) } else { (1, stride, bh, n) };
            let to = this.tensor(Input { size: (oh, ow, bd), range }, false);
            for (k, p) in parts.into_iter().enumerate() {
                let py = (k as u32) / sx;
                let px = (k as u32) % sx;
                let sc = Scatter { sy, sx, py, px, target_w: ow };
                this.copy(p, to, 0, Some(sc))?;
            }
            cache.insert(n, to);
            Ok(to)
        }
        build(self, &mut cache, (h, w, d), range, target, vertical)
    }
}

/// Maximum hardware depth groups per step for channel-preserving ops that must be chunked.
fn max_depth_groups(l: &Layer, in_size: (u32, u32, u32)) -> Result<Option<u32>> {
    Ok(match &l.op {
        Op::Depthwise { .. } => Some(32),
        Op::MaxPool => Some(if l.kernel == (1, 1) { 64 } else { 32 }),
        Op::AvgPool => {
            let sh = l.shape(in_size)?;
            Some(if sh.kind == Kind::Average { 64 } else { 32 })
        }
        Op::Copy { .. } | Op::Relu { .. } => Some(64),
        _ => None,
    })
}

/// Slice a channel-preserving layer (Depthwise, MaxPool, AvgPool, Copy) to channels `[c0..c1)`.
fn slice_layer_channels(l: &Layer, c0: usize, c1: usize, total_d: usize) -> Layer {
    let op = match &l.op {
        Op::Depthwise { weights, out } => {
            let k = (l.kernel.0 * l.kernel.1) as usize;
            let len = c1 - c0;
            let mut data = Vec::with_capacity(k * len);
            for p in 0..k {
                data.extend_from_slice(&weights.data[p * total_d + c0..p * total_d + c1]);
            }
            let bias = match &weights.bias {
                Bias::Real(v) => Bias::Real(v[c0..c1].to_vec()),
                Bias::Raw(v) => Bias::Raw(v[c0..c1].to_vec()),
                Bias::Scaled { values, range } => {
                    Bias::Scaled { values: values[c0..c1].to_vec(), range: *range }
                }
            };
            Op::Depthwise { weights: Weights { data, range: weights.range, bias }, out: *out }
        }
        Op::MaxPool => Op::MaxPool,
        Op::AvgPool => Op::AvgPool,
        Op::Copy { out } => Op::Copy { out: *out },
        Op::Relu { out } => Op::Relu { out: *out },
        _ => unreachable!("only channel-preserving ops are chunked"),
    };
    Layer { op, from: vec![], kernel: l.kernel, stride: l.stride, padding: l.padding }
}

pub fn lower(graph: &Graph) -> Result<Lowered<'_>> {
    let sizes = sizes(graph)?;
    let first = graph.inputs.len();
    let mut readers = vec![0; sizes.len()];
    for t in graph.layers.iter().flat_map(|l| &l.from) {
        readers[*t] += 1;
    }
    if let Some(t) = readers[..sizes.len() - 1].iter().position(|&n| n == 0) {
        match t.checked_sub(first) {
            Some(i) => fail!("layer {i}: nobody reads the result"),
            None => fail!("nobody reads input {t}"),
        }
    }
    let mut joints: Vec<Option<Joint>> = Vec::new();
    let mut ileaves: Vec<Option<InterleaveJoint>> = Vec::new();
    #[derive(Clone, Copy)]
    enum Into {
        Concat(usize, usize),
        Interleave(usize, usize),
    }
    let mut into: Vec<Option<Into>> = vec![None; sizes.len()];
    for (i, l) in graph.layers.iter().enumerate() {
        joints.push(None);
        ileaves.push(None);
        if l.op == Op::Concat {
            let j = Joint::new(graph, l, &sizes, &readers)
                .map_err(|e| Error(format!("layer {i}: {e}")))?;
            for (k, &t) in l.from.iter().enumerate().filter(|(k, _)| j.direct[*k]) {
                into[t] = Some(Into::Concat(i, k));
            }
            joints[i] = Some(j);
        } else if let Op::Interleave { sy, sx, oh, ow } = l.op {
            let ij = InterleaveJoint::new(graph, l, sy, sx, oh, ow, &sizes, &readers)
                .map_err(|e| Error(format!("layer {i}: {e}")))?;
            for (k, &t) in l.from.iter().enumerate().filter(|(k, _)| ij.direct[*k]) {
                into[t] = Some(Into::Interleave(i, k));
            }
            ileaves[i] = Some(ij);
        }
    }

    let tensors: Vec<Tensor> = graph
        .inputs
        .iter()
        .enumerate()
        .map(|(i, t)| Tensor { size: t.size, range: t.range, place: Place::Input(i), alias: None })
        .collect();
    // Detect Concat whose sole reader is a Select so both fuse into one gather 1x1 Conv.
    let mut concat_to_select = vec![false; graph.layers.len()];
    for l in &graph.layers {
        if matches!(l.op, Op::Select { .. }) {
            let src = l.from[0];
            if let Some(ci) = src.checked_sub(first) {
                if graph.layers[ci].op == Op::Concat && readers[src] == 1 {
                    concat_to_select[ci] = true;
                }
            }
        }
    }
    let mut fused_concat: HashMap<usize, (usize, u32, Range, Vec<u32>)> = HashMap::new();

    // Detect single-reader producer -> Op::Relu that can fuse via hardware SHIFT bit 31 (0 extra ins).
    let mut fused_relu_of: Vec<Option<usize>> = vec![None; graph.layers.len()];
    let mut skip_relu: Vec<bool> = vec![false; graph.layers.len()];
    for (ri, rl) in graph.layers.iter().enumerate() {
        let Op::Relu { out: r_out } = rl.op else { continue };
        let src = rl.from[0];
        let Some(pi) = src.checked_sub(first) else { continue };
        if readers[src] != 1 || into[src].is_some() {
            continue;
        }
        let pl = &graph.layers[pi];
        let can_fuse = match pl.op {
            Op::Conv { .. } => {
                // Avoid disturbing `form=few` on a first conv with <16 input channels.
                !(pl.from[0] < first && sizes[pl.from[0]].size.2 < 16)
            }
            Op::Depthwise { .. }
            | Op::Add { .. }
            | Op::Sub { .. }
            | Op::Mul { .. }
            | Op::Copy { .. } => true,
            _ => false,
        };
        if can_fuse && r_out.max <= sizes[src].range.max + 1e-6 {
            fused_relu_of[pi] = Some(ri);
            skip_relu[ri] = true;
        }
    }

    // The tensor of the file for each one of the graph.
    let mut now: Vec<usize> = (0..first).collect();
    let mut w = Lower { out: Lowered { steps: vec![], tensors }, layer: 0 };
    for (i, l) in graph.layers.iter().enumerate() {
        let last = i + 1 == graph.layers.len()
            || fused_relu_of[i].is_some_and(|ri| ri + 1 == graph.layers.len());
        w.layer = i;
        let mut one = || -> Result<usize> {
            if skip_relu[i] {
                return Ok(now[l.from[0]]);
            }
            if let Op::ConvLut { channels, ref weights, pre, ref func, out } = l.op {
                let (h, wid, d) = w.out.tensors[now[l.from[0]]].size;
                if l.kernel == (1, 1) && up(d, 32) == 1 {
                    // Schedule C/D (k*dn == 1) has no stage-1 2804 instruction; lower cleanly to Conv + Lut.
                    let conv_layer = Layer {
                        op: Op::Conv { channels, weights: weights.clone(), out: pre },
                        from: vec![],
                        kernel: l.kernel,
                        stride: l.stride,
                        padding: l.padding,
                    };
                    let mid_sh = conv_layer.shape((h, wid, d))?;
                    let mid = w.tensor(Input { size: (mid_sh.oh, mid_sh.ow, channels), range: pre }, false);
                    w.step(Cow::Owned(conv_layer), vec![now[l.from[0]]], mid, 0, None)?;
                    let lut_layer = Layer::new(Op::Lut { func: func.clone(), out }, (1, 1), (1, 1), Padding::Valid);
                    let to = w.tensor(sizes[first + i], last);
                    w.step(Cow::Owned(lut_layer), vec![mid], to, 0, None)?;
                    return Ok(to);
                }
            }
            if let Op::Reshape { oh, ow } = l.op {
                let root = w.out.resolve(now[l.from[0]]);
                let d = w.out.tensors[root].size.2;
                let range = w.out.tensors[root].range;
                let place = w.out.tensors[root].place;
                let alias_t = w.out.tensors.len();
                w.out.tensors.push(Tensor { size: (oh, ow, d), range, place, alias: Some(root) });
                if last {
                    let out_t = w.tensor(sizes[first + i], true);
                    w.copy(alias_t, out_t, 0, None)?;
                    return Ok(out_t);
                }
                return Ok(alias_t);
            }
            if let Op::Broadcast { oh, ow } = l.op {
                let mut cur = now[l.from[0]];
                let (h, wid, _) = w.out.tensors[cur].size;
                if wid == 1 && ow > 1 {
                    cur = w.broadcast_1d(cur, ow, false)?;
                }
                if h == 1 && oh > 1 {
                    cur = w.broadcast_1d(cur, oh, true)?;
                }
                if cur == now[l.from[0]] || last {
                    let out_t = w.tensor(sizes[first + i], last);
                    w.copy(cur, out_t, 0, None)?;
                    return Ok(out_t);
                }
                return Ok(cur);
            }
            if let Some(j) = &mut joints[i] {
                let joint = j.tensor(&mut w.out.tensors);
                for (k, &t) in l.from.iter().enumerate() {
                    if !j.direct[k] {
                        w.copy(now[t], joint, j.groups[k], None)?;
                    }
                }
                let depths = l.from.iter().map(|&t| sizes[t].size.2);
                if concat_to_select[i] {
                    let slot_map: Vec<u32> = depths
                        .zip(&j.groups)
                        .flat_map(|(d, g)| (0..d).map(move |c| g * 32 + c))
                        .collect();
                    fused_concat.insert(first + i, (joint, j.all * 32, j.range, slot_map));
                    return Ok(joint);
                }
                // Channels that do not fill a group leave a gap in front of the next input.
                if depths.clone().rev().skip(1).any(|d| d % 32 != 0) {
                    let from: Vec<u32> = depths
                        .zip(&j.groups)
                        .flat_map(|(d, g)| (0..d).map(move |c| g * 32 + c))
                        .collect();
                    let to = w.tensor(sizes[first + i], last);
                    let close = gather(&from, j.all * 32, j.range);
                    w.step(Cow::Owned(close), vec![joint], to, 0, None)?;
                    return Ok(to);
                }
                w.out.tensors[joint].size.2 = sizes[first + i].size.2;
                if !last {
                    return Ok(joint);
                }
                let to = w.tensor(sizes[first + i], true);
                w.copy(joint, to, 0, None)?;
                return Ok(to);
            }
            if let Some(ij) = &mut ileaves[i] {
                let joint = ij.tensor(&mut w.out.tensors);
                for (k, &t) in l.from.iter().enumerate() {
                    if !ij.direct[k] {
                        w.copy(now[t], joint, 0, Some(ij.scatter_for(k)))?;
                    }
                }
                if !last {
                    return Ok(joint);
                }
                let to = w.tensor(sizes[first + i], true);
                w.copy(joint, to, 0, None)?;
                return Ok(to);
            }
            if let Op::Select { channels } = &l.op {
                let (to, group, scatter) = match into[first + i] {
                    None => (w.tensor(sizes[first + i], last), 0, None),
                    Some(Into::Concat(c, k)) => {
                        let Some(j): &mut Option<Joint> = &mut joints[c] else { fail!("no concat") };
                        (j.tensor(&mut w.out.tensors), j.groups[k], None)
                    }
                    Some(Into::Interleave(c, k)) => {
                        let Some(ij): &mut Option<InterleaveJoint> = &mut ileaves[c] else { fail!("no interleave") };
                        (ij.tensor(&mut w.out.tensors), 0, Some(ij.scatter_for(k)))
                    }
                };
                let (src_tensor, src_inputs, range, mapped) = if let Some((joint, all_c, jrange, slot_map)) =
                    fused_concat.remove(&l.from[0])
                {
                    let mapped: Vec<u32> = channels.iter().map(|&c| slot_map[c as usize]).collect();
                    (joint, all_c, jrange, mapped)
                } else {
                    let src = now[l.from[0]];
                    (src, w.out.tensors[src].size.2, sizes[l.from[0]].range, channels.clone())
                };
                let out_range = match into[first + i] {
                    Some(Into::Concat(c, _)) => joints[c].as_ref().map_or(range, |j| j.range),
                    Some(Into::Interleave(c, _)) => ileaves[c].as_ref().map_or(range, |j| j.range),
                    None => range,
                };
                let mut g_layer = gather(&mapped, src_inputs, out_range);
                if let Op::Conv { out, .. } = &mut g_layer.op {
                    *out = out_range;
                }
                w.step(Cow::Owned(g_layer), vec![src_tensor], to, group, scatter)?;
                return Ok(to);
            }
            let mut from: Vec<usize> = l.from.iter().map(|&t| now[t]).collect();
            if matches!(l.op, Op::Add { .. } | Op::Sub { .. }) {
                // Both must be in the buffer for tensors between layers.
                for (t, &g) in from.iter_mut().zip(&l.from) {
                    if matches!(w.out.tensors[*t].place, Place::Input(_)) {
                        let to = w.tensor(sizes[g], false);
                        w.copy(*t, to, 0, None)?;
                        *t = to;
                    }
                }
                // Self-add/sub needs two distinct places in memory; Sub also needs B allocated after A
                // so hardware bit 24 negates the second operand (B) rather than A.
                let need_copy_b = w.out.resolve(from[0]) == w.out.resolve(from[1])
                    || (matches!(l.op, Op::Sub { .. }) && w.out.resolve(from[1]) < w.out.resolve(from[0]));
                if need_copy_b {
                    let to = w.tensor(sizes[l.from[1]], false);
                    w.copy(from[1], to, 0, None)?;
                    from[1] = to;
                }
            } else if matches!(l.op, Op::Mul { .. } | Op::Lut { .. }) {
                // Native Mul computes `(a - zA) * (b - zB)` in a signed 16-bit lane ([-32768, 32767])
                // without an `e1` pre-shift. If both operands are asymmetric such that max_a * max_b > 32767
                // (e.g. unsigned [0, 4] * [0, 4]), re-center the wider-offset operand to symmetric [-M, M]
                // (`max_offset <= 128`, guaranteeing `128 * 255 = 32640 <= 32767`).
                if matches!(l.op, Op::Mul { .. }) {
                    let max_off = |r: Range| -> Result<i64> {
                        let z = r.quant()?.zero;
                        Ok(i64::from(z.abs().max((255 - z).abs())))
                    };
                    let ma = max_off(w.out.tensors[from[0]].range)?;
                    let mb = max_off(w.out.tensors[from[1]].range)?;
                    if ma * mb > 32767 {
                        let idx = if mb >= ma { 1 } else { 0 };
                        let r = w.out.tensors[from[idx]].range;
                        let m = r.min.abs().max(r.max.abs());
                        let sym = Range { min: -m, max: m };
                        let to = w.tensor(Input { size: w.out.tensors[from[idx]].size, range: sym }, false);
                        let cp = Layer::new(Op::Copy { out: Some(sym) }, (1, 1), (1, 1), Padding::Valid);
                        w.step(Cow::Owned(cp), vec![from[idx]], to, 0, None)?;
                        from[idx] = to;
                    }
                }
                // Mul and standalone 8-bit Lut read 32-slot chunks; if an input is a network input whose
                // slot count is not a multiple of 32, copy it to intermediate memory (which reserves room).
                for (t, &g) in from.iter_mut().zip(&l.from) {
                    if matches!(w.out.tensors[*t].place, Place::Input(_)) {
                        let (h, wid, d) = w.out.tensors[*t].size;
                        let slots = h * wid * up(d, 32);
                        if !slots.is_multiple_of(32) {
                            let to = w.tensor(sizes[g], false);
                            w.copy(*t, to, 0, None)?;
                            *t = to;
                        }
                    }
                }
            }
            let in_size = w.out.tensors[from[0]].size;
            if let Some(limit) = max_depth_groups(l, in_size)? {
                let d = in_size.2;
                if up(d, 32) > limit {
                    // Zero-copy input group slicing requires the source tensor in Intermediate memory.
                    if matches!(w.out.tensors[from[0]].place, Place::Input(_)) {
                        if up(d, 32) <= 64 {
                            let mid = w.tensor(sizes[l.from[0]], false);
                            w.copy(from[0], mid, 0, None)?;
                            from[0] = mid;
                        } else {
                            let all_c: Vec<u32> = (0..d).collect();
                            let mid = w.tensor(sizes[l.from[0]], false);
                            let g_layer = gather(&all_c, d, sizes[l.from[0]].range);
                            w.step(Cow::Owned(g_layer), vec![from[0]], mid, 0, None)?;
                            from[0] = mid;
                        }
                    }
                    let (target_to, base_group, scatter, need_final) = match into[first + i] {
                        None if last => (w.tensor(sizes[first + i], false), 0, None, true),
                        None => (w.tensor(sizes[first + i], false), 0, None, false),
                        Some(Into::Concat(c, k)) => {
                            let Some(j): &mut Option<Joint> = &mut joints[c] else { fail!("no concat") };
                            (j.tensor(&mut w.out.tensors), j.groups[k], None, false)
                        }
                        Some(Into::Interleave(c, k)) => {
                            let Some(ij): &mut Option<InterleaveJoint> = &mut ileaves[c] else { fail!("no interleave") };
                            (ij.tensor(&mut w.out.tensors), 0, Some(ij.scatter_for(k)), false)
                        }
                    };
                    let step_c = limit * 32;
                    let mut c0 = 0u32;
                    while c0 < d {
                        let c1 = (c0 + step_c).min(d);
                        let in_g = c0 / 32;
                        let chunk = slice_layer_channels(l, c0 as usize, c1 as usize, d as usize);
                        w.step_slice(
                            Cow::Owned(chunk),
                            vec![from[0]],
                            target_to,
                            in_g,
                            Some(c1 - c0),
                            base_group + in_g,
                            scatter,
                        )?;
                        c0 = c1;
                    }
                    if need_final {
                        let out_t = w.tensor(sizes[first + i], true);
                        if up(d, 32) <= 64 {
                            w.copy(target_to, out_t, 0, None)?;
                        } else {
                            let all_c: Vec<u32> = (0..d).collect();
                            let g_layer = gather(&all_c, d, sizes[first + i].range);
                            w.step(Cow::Owned(g_layer), vec![target_to], out_t, 0, None)?;
                        }
                        return Ok(out_t);
                    }
                    return Ok(target_to);
                }
            }
            let target_idx = fused_relu_of[i].map_or(first + i, |ri| first + ri);
            let (to, group, scatter) = match into[target_idx] {
                None => (w.tensor(sizes[target_idx], last), 0, None),
                Some(Into::Concat(c, k)) => {
                    let Some(j): &mut Option<Joint> = &mut joints[c] else { fail!("no concat") };
                    (j.tensor(&mut w.out.tensors), j.groups[k], None)
                }
                Some(Into::Interleave(c, k)) => {
                    let Some(ij): &mut Option<InterleaveJoint> = &mut ileaves[c] else { fail!("no interleave") };
                    (ij.tensor(&mut w.out.tensors), 0, Some(ij.scatter_for(k)))
                }
            };
            w.step(Cow::Borrowed(l), from, to, group, scatter)?;
            if fused_relu_of[i].is_some() {
                if let Some(last_step) = w.out.steps.last_mut() {
                    last_step.relu = true;
                }
            }
            Ok(to)
        };
        now.push(one().map_err(|e| Error(format!("layer {i}: {e}")))?);
    }
    debug_assert!(w.out.steps.iter().all(|s| !matches!(s.shape.kind, Kind::Add | Kind::Sub | Kind::Mul) || s.from.len() == 2));
    Ok(w.out)
}
