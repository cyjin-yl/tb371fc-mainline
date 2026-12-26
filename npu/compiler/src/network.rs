// SPDX-License-Identifier: AGPL-3.0-only
//! Puts the layers together: network file, constants, patch list.

use crate::check::{Region, Use};
use crate::emit::{self, ADDRESS_WORD, Factors, GAP_WORD, Job, Piece, Role};
use crate::few;
use crate::graph::{Graph, Kind, Shape};
use crate::lower::{Lowered, Place, lower_precision};
use crate::lut;
use crate::plan::{self, Geometry, LayerPlan, Schedule};
use crate::quant::{self, Means, Output};
use crate::tensor::Form;
use crate::{Error, Result, check, fail, up};

const HEADER: u32 = 0x40;
/// Tensors above this size are refused. Keeps the arithmetic in 32 bits.
const MAX_TENSOR: u64 = 64 << 20;
/// The longest network in the samples.
const MAX_LAYERS: usize = 70;
/// The stock compiler starts a new chunk above this size. Its exact limit is not known.
const MAX_CHUNK: usize = 30720;

/// Which buffer a record of the relocation table is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Buffer {
    Input(usize),
    Output,
    Intermediate,
    Constants,
}

/// A place in the network that takes `address of the buffer + value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Relocation {
    pub buffer: Buffer,
    /// number of the chunk, from 1
    pub chunk: u32,
    /// relative to the chunk
    pub place: u32,
    pub value: u32,
    /// For the output of a layer between layers: the number of the tensor and the
    /// distance from its start.
    pub writes: Option<(usize, u32)>,
}

/// One entry of the patch list for the firmware, without the final one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Patch {
    pub tensor: u32,
    /// number of the chunk, from 1
    pub chunk: u32,
    /// relative to the chunk
    pub place: u32,
}

/// A compiled graph. Addresses are not filled in yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    /// Header, chunks and relocation table.
    pub file: Vec<u8>,
    /// Start and size of each chunk in the file.
    pub chunks: Vec<(u32, u32)>,
    pub constants: Vec<u8>,
    pub intermediate_size: usize,
    /// of the tensors between layers in that buffer, in the order in which they are written
    pub places: Vec<usize>,
    /// The tensors that are still in it after a run: step that wrote them, and place.
    pub left: Vec<(usize, usize)>,
    /// Bytes of the output buffer. Can be more than the tensor has.
    pub output_size: usize,
    pub inputs: Vec<(u32, u32, u32)>,
    pub input_forms: Vec<Form>,
    pub output: (u32, u32, u32),
    /// Layers in the file; the form for few channels has two for one operation.
    pub layers: u32,
    pub relocations: Vec<Relocation>,
    /// What the block of each relocation may touch, from the shapes of the tensors.
    pub regions: Vec<Region>,
    /// One for each layer that reads an input of the network. Input `i` has the number `1 + i`.
    pub input_patches: Vec<Patch>,
    pub output_patch: Patch,
    /// One for each step of [`lower`].
    pub plans: Vec<LayerPlan>,
    /// Retain historical file hashes without permitting a short DMA stream on device.
    pub(crate) short_stream: bool,
}

impl Compiled {
    /// Size of the header and the first chunk.
    pub fn first_block_size(&self) -> u32 {
        HEADER + self.chunks[0].1
    }

    /// Place in the file of a place in a chunk.
    pub fn at(&self, chunk: u32, place: u32) -> usize {
        (self.chunks[chunk as usize - 1].0 + place) as usize
    }

    /// The file with the addresses of the constants and of the buffer for the
    /// tensors between layers. Input and output stay 0 for the patches.
    pub fn place(&self, constants: u32, intermediate: u32) -> Vec<u8> {
        let mut file = self.file.clone();
        for r in &self.relocations {
            let base = match r.buffer {
                Buffer::Constants => constants,
                Buffer::Intermediate => intermediate,
                Buffer::Input(_) | Buffer::Output => continue,
            };
            let at = self.at(r.chunk, r.place);
            file[at..at + 4].copy_from_slice(&base.wrapping_add(r.value).to_le_bytes());
        }
        file
    }

    /// FNV-1a over file and constants, to recognise a network again.
    pub fn hash(&self) -> u64 {
        self.file.iter().chain(&self.constants).fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
    }
}

fn bytes(words: &[u32]) -> impl Iterator<Item = u8> + '_ {
    words.iter().flat_map(|w| w.to_le_bytes())
}

/// The factors of step `i`. The plan matters for few channels and add; `bytes` is the
/// size of an input value.
pub(crate) fn factors(l: &Lowered, i: usize, plan: Option<&LayerPlan>, bytes: u32) -> Result<Factors> {
    let step = &l.steps[i];
    let from = l.tensors[step.from[0]].range;
    let to = l.tensors[step.to].range;
    let width = step.shape.bytes;
    let out = to.activation(width)?;
    let input = if bytes == 2 { from.quant16()? } else { from.quant()? };
    let si = f64::from(input.scale);
    let few = plan.and_then(|p| p.few);
    let mut f =
        Factors { input, out: Output::same(input), second: None, means: vec![], lut: None };
    if let Some(w) = &step.weights {
        let zw = w.range.quant()?;
        if !(0..=255).contains(&zw.zero) {
            fail!("the weight range must include 0");
        }
        let unit = si * f64::from(zw.scale);
        if let Some((func, Some(pre))) = &step.lut {
            if few.is_some() {
                fail!("fused conv+lut is not supported with form=few");
            }
            // 0x57800000 applies a 2x pre-scale (K = 0x800000 = 2 * 2^22), so u_lut = 2 * (sum >> e1)
            // and each LUT segment spans dx = 512 * 2^e1 * unit.
            let largest = f64::from(pre.min.abs().max(pre.max.abs())) / unit;
            let mut e1 = 1u32;
            while (largest / f64::from(1u32 << (e1 - 1))).floor() > 32767.0 {
                e1 += 1;
                if e1 > 26 {
                    fail!("conv+lut pre-activation range is too large for input and weight ranges");
                }
            }
            let dx = 512.0 * f64::from(1u32 << e1) * unit;
            f.lut = Some(Box::new(lut::fit_8bit(func, dx, to, None)?));
            f.out = Output { zi: input.zero, zw: zw.zero, zo: 128, e1, e2: 8, m: 1 };
        } else if let Some(few) = few {
            let middle = to.quant16()?;
            f.out = Output::new(unit, input.zero, zw.zero, to, middle)?;
            if !few.raw {
                f.second = Some(Output::new(middle.scale.into(), middle.zero, 0, to, out)?);
            }
        } else {
            f.out = Output::new(unit, input.zero, zw.zero, to, out)?;
        }
        return Ok(f);
    }
    match step.shape.kind {
        Kind::Average => f.out = Output::new(si / f64::from(step.shape.k()), input.zero, 0, to, out)?,
        Kind::AveragePadded => {
            let m = Means::new(&step.shape, input)?;
            (f.out, f.means) = (m.out, m.weights);
        }
        Kind::Add | Kind::Sub => {
            let scales = [input.scale, l.tensors[step.from[1]].range.activation(width)?.scale];
            let w = match plan.and_then(|p| p.add) {
                Some(a) => a.weights,
                None => add_weights(l, i)?,
            };
            // The factors must have the ratio of the scales, as far as whole numbers can.
            let [a, b] = [0, 1].map(|i| f64::from(scales[i]) * f64::from(w[1 - i]));
            if (a - b).abs() > f64::from(scales[0].max(scales[1])) {
                fail!("the factors {w:?} do not fit the ranges of the inputs");
            }
            let unit = f64::from(scales[0].max(scales[1])) / f64::from(w[0].max(w[1]));
            f.out = Output::new(unit, 0, 0, to, out)?;
        }
        Kind::Mul => {
            let qb = l.tensors[step.from[1]].range.activation(width)?;
            let unit = si * f64::from(qb.scale);
            f.out = if width == 2 {
                Output::new(unit, input.zero, qb.zero, to, out)?
            } else {
                Output::new_mul(unit, input.zero, qb.zero, out)?
            };
        }
        Kind::Lut => {
            let Some((func, None)) = &step.lut else { fail!("lut step missing function") };
            if width == 2 {
                let e1 = if input.zero == 32767 || input.zero == 32768 { 1 } else { 2 };
                f.lut = Some(Box::new(lut::fit_16bit(func, input, e1, to)?));
                f.out = Output { zi: input.zero, zw: 0, zo: 32768, e1, e2: 0, m: 1 };
                return Ok(f);
            }
            let dx = 8.0 * si;
            f.lut = Some(Box::new(lut::fit_8bit(func, dx, to, Some(input.zero))?));
            f.out = Output { zi: input.zero, zw: 0, zo: 128, e1: 0, e2: 8, m: 1 };
        }
        Kind::Max if width == 2 && from == to && !step.relu => {
            // The first shift saturates to signed 16 bits, even for Copy.
            f.out.zi = 32768;
            f.out.zo = 32768;
        }
        _ if bytes != width || from != to || (width == 2 && step.relu) => f.out = Output::new(si, input.zero, 0, to, out)?,
        _ => {}
    }
    Ok(f)
}

fn add_plan(l: &Lowered, i: usize) -> Result<LayerPlan> {
    let step = &l.steps[i];
    let [a, b] = [l.tensors[step.from[0]].range.activation(step.shape.bytes)?, l.tensors[step.from[1]].range.activation(step.shape.bytes)?];
    plan::choose_add(&step.shape, [a.scale, b.scale])
}

/// Factors of the two inputs of an add in our own plan.
pub(crate) fn add_weights(l: &Lowered, i: usize) -> Result<[u32; 2]> {
    let Some(a) = add_plan(l, i)?.add else { fail!("this step is not an add") };
    Ok(a.weights)
}

/// How the tensors lie in memory after some steps: columns and bytes of a value.
#[derive(Clone)]
pub struct Memory(Vec<Option<(u32, u32)>>);

impl Memory {
    pub fn new(l: &Lowered) -> Memory {
        let width = l.steps.first().map_or(1, |s| s.shape.bytes);
        let one = |t: &crate::lower::Tensor| {
            matches!(t.place, Place::Input(_)).then_some((t.size.1, width))
        };
        Memory(l.tensors.iter().map(one).collect())
    }

    fn entry(&self, l: &Lowered, t: usize) -> Result<(u32, u32)> {
        let root = l.resolve(t);
        let Some((stride, bytes)) = self.0[root] else { fail!("a tensor is read too early") };
        if root != t {
            if stride != l.tensors[root].size.1 {
                fail!("zero-copy spatial reshape requires exact-width source tensor");
            }
            Ok((l.tensors[t].size.1, bytes))
        } else {
            Ok((stride, bytes))
        }
    }

    /// The shape of step `i` with this memory.
    pub fn shape(&self, l: &Lowered, i: usize) -> Result<Shape> {
        let s = &l.steps[i];
        let first = self.entry(l, s.from[0])?;
        for &t in &s.from[1..] {
            if self.entry(l, t)? != first {
                fail!("the inputs of an elementwise op have rows of different length in memory");
            }
        }
        let (stride, bytes) = first;
        Ok(Shape { stride, bytes, ..s.shape })
    }

    fn write(&mut self, l: &Lowered, i: usize, p: &LayerPlan, z: &Geometry) -> Result<()> {
        let (s, bytes) = (&l.steps[i], if p.few.is_some_and(|f| f.raw) { 2 } else { l.steps[i].shape.bytes });
        let tensor = &l.tensors[s.to];
        if tensor.place == Place::Output && (z.ox > tensor.size.1 || p.few.is_some_and(|f| f.raw)) {
            fail!("the output of the network cannot have extra columns or 16 bit values");
        }
        if p.few.is_some_and(|f| f.raw) && up(tensor.size.2, 32) != s.shape.groups_out() {
            fail!("16 bit values cannot be a part of a concat");
        }
        let mem_w = match s.scatter {
            Some(sc) => {
                if sc.sx > 1 && z.ow != 1 {
                    fail!("spatial x-scatter requires ow = 1, got {}", z.ow);
                }
                if sc.sx == 1 && z.ox != sc.target_w {
                    fail!("spatial y-scatter output width {} differs from target {}", z.ox, sc.target_w);
                }
                sc.target_w
            }
            None => z.ox,
        };
        if self.0[s.to].replace((mem_w, bytes)).is_some_and(|x| x != (mem_w, bytes)) {
            fail!("the parts of a concat have rows of different length in memory");
        }
        Ok(())
    }
}

/// Step `i` with one plan; `memory` is that after the steps before it.
pub fn job<'a>(l: &'a Lowered, memory: &mut Memory, i: usize, plan: LayerPlan) -> Result<Job<'a>> {
    let step = &l.steps[i];
    let shape = memory.shape(l, i)?;
    if step.shape.bytes == 2 && (plan.schedule == Schedule::Few || step.scatter.is_some()
        || matches!(shape.kind, Kind::Average | Kind::AveragePadded)) {
        fail!("unsupported A16W8 schedule, scatter or averaging");
    }
    if shape.bytes != step.shape.bytes && !matches!(shape.kind, Kind::Depthwise | Kind::Max) {
        fail!("only depthwise and max can consume legacy few16 results");
    }
    let geo = plan::check_output(&shape, &plan, step.shape.bytes)?;
    if plan.schedule == Schedule::Few {
        if step.scatter.is_some() {
            fail!("the form for few channels cannot write a scattered output");
        }
        if step.relu || step.lut.is_some() {
            fail!("the form for few channels does not support fused relu or lut");
        }
        let t = l.resolve(step.from[0]);
        // The runner packs planes using the original network input dimensions.
        if l.tensors[t].size != l.tensors[step.from[0]].size {
            fail!("form=few cannot pack a spatially reshaped input");
        }
        if !matches!(l.tensors[t].place, Place::Input(_)) || l.readers(t).count() > 1 {
            fail!("the form for few channels must be the only one that reads an input of the network");
        }
    }
    let in_groups = up(l.tensors[step.from[0]].size.2, 32);
    // Wave-4 P2 fix #2: fail closed on 16-bit depth-group slicing until 16-bit chunking is verified.
    if shape.bytes == 2 && (step.in_group != 0 || in_groups > shape.groups_in()) {
        fail!("16-bit tensors do not support >1024-channel depth-group slicing");
    }
    memory.write(l, i, &plan, &geo)?;
    let f = factors(l, i, Some(&plan), shape.bytes)?;
    let groups = up(l.tensors[step.to].size.2, 32);
    let (out_h, out_w) = match step.scatter {
        Some(sc) => ((geo.written - 1) * sc.sy + sc.py + 1, sc.target_w),
        None => (geo.written, geo.ox),
    };
    for (h, w, g) in [(shape.h, shape.stride, in_groups), (out_h, out_w, groups)] {
        if u64::from(h) * u64::from(w) * u64::from(g) * 32 * u64::from(shape.bytes) > MAX_TENSOR {
            fail!("a tensor is larger than {} MiB", MAX_TENSOR >> 20);
        }
    }
    Ok(Job { shape, output_bytes: step.shape.bytes, weights: step.weights.as_deref(), plan, geo, f, in_groups, groups, scatter: step.scatter, relu: step.relu })
}

/// Code and transfer blocks of a layer.
pub type Parts = (Vec<u8>, Vec<Vec<u32>>);

/// The code of each layer of a step and its transfer blocks, as they are in the file. For tests
/// of a single choice.
pub fn code(j: &Job) -> Result<Vec<Parts>> {
    let one = |p: Piece| (bytes(&p.code).collect(), p.blocks.into_iter().map(|b| b.words).collect());
    Ok(emit::pieces(j)?.into_iter().map(one).collect())
}

/// Constants of the two inputs of an add or sub; `swap`: the second one is first in memory.
fn add_constants(l: &Lowered, i: usize, weights: [u32; 2], swap: bool) -> Result<(Vec<u8>, Vec<u8>)> {
    let step = &l.steps[i];
    let za = i64::from(l.tensors[step.from[0]].range.activation(step.shape.bytes)?.zero);
    let zb = i64::from(l.tensors[step.from[1]].range.activation(step.shape.bytes)?.zero);
    let zero = if step.shape.kind == Kind::Sub {
        if swap {
            fail!("native sub requires first operand to precede second operand in memory");
        }
        zb * i64::from(weights[1]) - za * i64::from(weights[0])
    } else {
        -(za * i64::from(weights[0]) + zb * i64::from(weights[1]))
    };
    let Ok(zero) = i32::try_from(zero) else { fail!("the zero points are too large") };
    let mut bias = zero.to_le_bytes().repeat(32);
    bias.resize(256, 0);
    let order = if swap { [weights[1], weights[0]] } else { weights };
    Ok((bias, order.iter().flat_map(|&w| (w as i16).to_le_bytes().repeat(32)).collect()))
}

/// Weights of an average pooling with padding: `[nx][ny][yt][xt][K]`, each part in whole slots.
fn mean_table(j: &Job) -> Vec<u8> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let mut w = Vec::new();
    for px in 0..p.nx {
        for py in 0..z.ny {
            for y in py * p.yt..(py + 1) * p.yt {
                for x in px * z.ow..(px + 1) * z.ow {
                    let real = y < s.oh && x < s.ow;
                    let v = if real { j.f.means[(y * s.ow + x) as usize] } else { j.f.out.zw as u8 };
                    w.extend(std::iter::repeat_n(v, s.k() as usize));
                }
            }
            w.resize(w.len().next_multiple_of(32), 0);
        }
    }
    w
}

/// Bias and weights of a layer in the order of its schedule. Not for add.
fn constants(j: &Job) -> Result<(Vec<u8>, Vec<u8>)> {
    let (s, p) = (&j.shape, &j.plan);
    let Some(weights) = j.weights else {
        let mut one = vec![0; 32];
        one[0] = 1;
        return Ok((vec![], match s.kind {
            Kind::Average => one,
            Kind::AveragePadded => mean_table(j),
            Kind::Lut if s.bytes == 1 => vec![0x80u8; 1024],
            _ => vec![],
        }));
    };
    let conv = s.kind == Kind::Conv;
    let zw = j.f.out.zw as u8;
    let (d, o) = (s.groups_in(), s.groups_out());
    let mut bias = quant::bias(&weights.bias, j.f.input, weights.range.quant()?, s.bytes)?;
    // One column at once: the sums have 5 (8 bit) or 4 (16 bit) bits more, which the extra shift
    // takes away. The samples do not show it, their depthwise layers have no bias; it was found on the NPU.
    if s.kind == Kind::Depthwise && j.geo.e == 1 && bias.iter().any(|&b| b != 0) {
        let factor = if s.bytes == 2 { 16 } else { 32 };
        let bits = if s.bytes == 2 { 28 } else { 27 };
        for b in &mut bias {
            let Some(more) = b.checked_mul(factor) else {
                fail!("a bias needs more than {bits} bits");
            };
            *b = more;
        }
    }
    let mut bias: Vec<u8> = bias.iter().flat_map(|b| b.to_le_bytes()).collect();
    bias.resize((o as usize * 128).next_multiple_of(256), 0);

    if p.schedule == Schedule::Few {
        return Ok((bias, few::weights(s, &weights.data, zw)));
    }
    let mut w = Vec::with_capacity((s.k() * d * 32) as usize * if conv { o as usize * 32 } else { 1 });
    if !conv {
        for g in 0..d {
            for k in 0..s.k() {
                for c in g * 32..g * 32 + 32 {
                    w.push(if c < s.d { weights.data[(k * s.d + c) as usize] } else { zw });
                }
            }
        }
        return Ok((bias, w));
    }
    let lanes = 32 / s.bytes;
    let d = d * s.bytes;
    let (q, r) = if p.schedule == Schedule::B { (p.q, p.r) } else { (d / p.g, s.kh) };
    let (steps, t) = (d / p.g, o / p.nt);
    // One row of 32 * g bytes or 16 * g halfwords for output channel `out`.
    let mut row = |y: u32, x: u32, step: u32, out: u32| {
        for c in step * lanes * p.g..(step + 1) * lanes * p.g {
            w.push(if c < s.d && out < s.o {
                let at = (y * s.kw + x) as usize * s.d as usize + c as usize;
                weights.data[at * s.o as usize + out as usize]
            } else {
                zw
            });
        }
    };
    for part in 0..p.nt {
        for dq in 0..steps / q {
            for yr in 0..s.kh / r {
                for qi in 0..q {
                    for ri in 0..r {
                        for x in 0..s.kw {
                            for out in part * t * 32..(part + 1) * t * 32 {
                                row(yr * r + ri, x, dq * q + qi, out);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok((bias, w))
}

/// A tensor in the buffer for tensors between layers.
#[derive(Debug, Clone, Copy)]
struct Between {
    /// bytes to reserve, bytes written (with any extra tiled rows), and real tensor bytes
    room: usize,
    written: usize,
    real: usize,
    /// first and last layer of the file that uses it
    from: usize,
    to: usize,
}

impl Between {
    fn meets(&self, other: &Between) -> bool {
        self.from <= other.to && other.from <= self.to
    }
}

/// The lowest free place for each tensor, in the order in which they are written.
/// `after` holds `(a, b)` pairs with `a < b` that require `places[b] >= places[a] + room[a]` (for `Sub`).
fn find_places(tensors: &[Between], after: &[(usize, usize)]) -> Vec<usize> {
    let mut places: Vec<usize> = Vec::new();
    for (i, t) in tensors.iter().enumerate() {
        let mut used: Vec<(usize, usize)> = (0..i)
            .filter(|&k| tensors[k].meets(t))
            .map(|k| (places[k], places[k] + tensors[k].room))
            .collect();
        used.sort_unstable();
        let mut at = after
            .iter()
            .filter(|&&(_, b)| b == i)
            .map(|&(a, _)| (places[a] + tensors[a].room).next_multiple_of(1024))
            .max()
            .unwrap_or(0);
        for (from, to) in used {
            if at + t.room > from {
                at = at.max(to.next_multiple_of(1024));
            }
        }
        places.push(at);
    }
    places
}

fn check_places(places: &[usize], tensors: &[Between]) -> Result<()> {
    let end = |i: usize| places[i] + tensors[i].written;
    if places.len() != tensors.len() || (0..places.len()).any(|i| end(i) > 1 << 31) {
        fail!("bad places for the tensors between layers");
    }
    for i in 1..tensors.len() {
        for k in 0..i {
            if tensors[i].meets(&tensors[k]) && places[i] < end(k) && places[k] < end(i) {
                fail!("two tensors between layers overlap");
            }
        }
    }
    Ok(())
}

/// The plan that [`compile`] takes for step `i`.
pub fn choose(l: &Lowered, memory: &Memory, i: usize) -> Result<LayerPlan> {
    let shape = memory.shape(l, i)?;
    if matches!(shape.kind, Kind::Add | Kind::Sub) {
        return add_plan(l, i);
    }
    if shape.kind == Kind::Mul || (shape.kind == Kind::Lut && shape.bytes == 1) {
        return plan::choose_mul(&shape);
    }
    // Only the operations that read rows know what to do with extra columns.
    let to = l.steps[i].to;
    let scatter = l.steps[i].scatter;
    let exact = scatter.is_some()
        || l.tensors[to].place == Place::Output
        || l.steps.iter().filter(|s| s.to == to).count() > 1
        || l.tensors.iter().any(|t| t.alias == Some(to))
        || l.readers(to).any(|s| matches!(s.shape.kind, Kind::Add | Kind::Sub | Kind::Mul | Kind::Lut));
    let single_col = scatter.is_some_and(|sc| sc.sx > 1);
    if l.steps[i].lut.is_some() && shape.kind == Kind::Conv {
        // Fused Conv+LUT uses verified 2804 (0x1550bf) in Schedule A/B; avoid Schedule C/D (k*dn == 1).
        plan::choose_conv_ab(&shape, exact, single_col)
    } else {
        plan::choose_with(&shape, exact, single_col)
    }
}

/// Compile with the choices of [`choose`].
pub fn compile(graph: &Graph) -> Result<Compiled> {
    let (l, plans) = plan_graph(graph, |_, _, _| Ok(None))?;
    compile_with(&l, &plans)
}

/// The steps of a graph and a plan for each one. If the last layer cannot do without extra
/// columns, there is one more copy after it.
pub fn plan_graph(
    graph: &Graph,
    given: impl Fn(&Lowered, usize, &Shape) -> Result<Option<LayerPlan>>,
) -> Result<(Lowered<'_>, Vec<LayerPlan>)> {
    plan_precision(graph, false, given)
}

pub(crate) fn plan_precision(
    graph: &Graph,
    a16: bool,
    given: impl Fn(&Lowered, usize, &Shape) -> Result<Option<LayerPlan>>,
) -> Result<(Lowered<'_>, Vec<LayerPlan>)> {
    let l = lower_precision(graph, a16)?;
    if a16 {
        for t in &l.tensors {
            let (h, w, d) = t.size;
            if u64::from(h) * u64::from(w) * u64::from(up(d, 32)) * 64 > MAX_TENSOR {
                fail!("A16W8 tensor exceeds {} MiB", MAX_TENSOR >> 20);
            }
        }
    }
    let first = match plans(&l, |i, s| given(&l, i, s)) {
        Ok(p) => return Ok((l, p)),
        Err(e) => e,
    };
    if a16 { return Err(first); }
    let l = l.with_copy()?;
    let p = plans(&l, |i, s| given(&l, i, s)).map_err(|_| first)?;
    Ok((l, p))
}

/// A plan for every step: the one that `given` has, or our own choice.
pub fn plans(
    l: &Lowered,
    given: impl Fn(usize, &Shape) -> Result<Option<LayerPlan>>,
) -> Result<Vec<LayerPlan>> {
    let mut memory = Memory::new(l);
    let mut plans = Vec::new();
    for i in 0..l.steps.len() {
        let mut one = || -> Result<LayerPlan> {
            let p = match given(i, &memory.shape(l, i)?)? {
                Some(p) => p,
                None => choose(l, &memory, i)?,
            };
            job(l, &mut memory, i, p)?;
            Ok(p)
        };
        plans.push(one().map_err(|e| at_step(l, i, e))?);
    }
    Ok(plans)
}

pub(crate) fn at_step(l: &Lowered, i: usize, e: Error) -> Error {
    Error(format!("layer {}: {e}", l.steps[i].layer))
}

/// Compile with given choices.
pub fn compile_with(l: &Lowered, plans: &[LayerPlan]) -> Result<Compiled> {
    compile_at(l, plans, None)
}

/// The same with given places for the tensors between layers.
pub fn compile_at(l: &Lowered, plans: &[LayerPlan], places: Option<&[usize]>) -> Result<Compiled> {
    use Buffer::{Constants, Intermediate, Output};
    // The order has no known meaning; this is the one that the stock compiler uses most: for one
    // layer of the graph, and for several.
    let order = match l.steps.last() {
        Some(s) if s.layer == 0 => [Output, Intermediate, Constants],
        _ => [Intermediate, Constants, Output],
    };
    let c = compile_order(l, plans, &Choices { order, places, chunks: None })?;
    verify(l, &c)?;
    Ok(c)
}

/// What must hold for a file that may run: zero points that fit into a byte, and all
/// blocks inside their tensors.
pub fn verify(l: &Lowered, c: &Compiled) -> Result<()> {
    for (i, s) in l.steps.iter().enumerate() {
        for &t in s.from.iter().chain([&s.to]) {
            let zero = l.tensors[t].range.quant()?.zero;
            if !(0..=255).contains(&zero) {
                return Err(at_step(l, i, Error(format!("the zero point is {zero}, the range must include 0"))));
            }
        }
    }
    check::check(c).map(|_| ())
}

/// What the format leaves open besides the plans.
pub struct Choices<'a> {
    /// Order of the relocation records after those of the inputs.
    pub order: [Buffer; 3],
    /// places of the tensors between layers
    pub places: Option<&'a [usize]>,
    /// Number of the layer of the file after each chunk.
    pub chunks: Option<&'a [usize]>,
}

/// As many layers in a chunk as fit.
fn chunk_ends(pieces: &[(usize, Piece)]) -> Result<Vec<usize>> {
    let mut ends = Vec::new();
    let (mut code, mut blocks, mut commands) = (0, 0, 0);
    for (i, (_, p)) in pieces.iter().enumerate() {
        let offsets: Vec<_> = p.blocks.iter().map(|b| (b.channel, 0)).collect();
        let one = (
            p.code.len() * 4,
            p.blocks.iter().map(|b| b.words.len() * 4).sum::<usize>(),
            emit::commands(p.commands, &offsets, 0).0.len() * 4,
        );
        let size = |(a, b, c): (usize, usize, usize)| {
            (0x40usize + a + b).next_multiple_of(32) + c.next_multiple_of(32)
        };
        if size(one) > MAX_CHUNK {
            fail!("one layer is too large for a chunk");
        }
        if size((code + one.0, blocks + one.1, commands + one.2)) > MAX_CHUNK {
            ends.push(i);
            (code, blocks, commands) = (0, 0, 0);
        }
        (code, blocks, commands) = (code + one.0, blocks + one.1, commands + one.2);
    }
    ends.push(pieces.len());
    Ok(ends)
}

/// The same with other choices, and without the last checks: samples of the stock compiler can
/// have things that [`compile_with`] refuses. Do not run such a file on the NPU.
pub fn compile_order(
    l: &Lowered,
    plans: &[LayerPlan],
    choices: &Choices,
) -> Result<Compiled> {
    if plans.len() != l.steps.len() {
        fail!("{} plans for {} steps", plans.len(), l.steps.len());
    }
    let mut memory = Memory::new(l);
    let mut jobs = Vec::new();
    // Step and layer of the file.
    let mut pieces: Vec<(usize, Piece)> = Vec::new();
    // Tensors between layers, those that the form for few channels has inside, and
    // for each layer of the file the ones that it reads and writes.
    let mut between: Vec<Between> = Vec::new();
    let mut number: Vec<Option<usize>> = vec![None; l.tensors.len()];
    let mut uses: Vec<(Option<usize>, Option<usize>, Option<usize>)> = Vec::new();
    let mut sub_order: Vec<(usize, usize)> = Vec::new();
    for (i, step) in l.steps.iter().enumerate() {
        let mut one = || -> Result<()> {
            let j = job(l, &mut memory, i, plans[i])?;
            let new = emit::pieces(&j)?;
            let count = new.len();
            let mut from = number[l.resolve(step.from[0])];
            let from2 = step.from.get(1).and_then(|&t| number[l.resolve(t)]);
            if step.shape.kind == Kind::Sub {
                if let (Some(a), Some(b)) = (from, from2) {
                    if a < b {
                        sub_order.push((a, b));
                    }
                }
            }
            for (k, piece) in new.into_iter().enumerate() {
                let at = pieces.len();
                if k == 0 {
                    for n in step.from.iter().filter_map(|&t| number[l.resolve(t)]) {
                        between[n].to = at;
                        if let Some(a) = &j.plan.add {
                            let read = plan::add_slots(&j.shape, a) as usize * 32;
                            between[n].room = between[n].room.max(read);
                        } else if matches!(j.shape.kind, Kind::Mul | Kind::Lut) {
                            let read = plan::mul_slots(&j.shape) as usize * 32;
                            between[n].room = between[n].room.max(read);
                        }
                    }
                } else if let Some(n) = from {
                    between[n].to = at;
                }
                let flat_out = matches!(j.shape.kind, Kind::Add | Kind::Sub | Kind::Mul | Kind::Lut);
                let real = if k + 1 < count || flat_out {
                    piece.written
                } else if let Some(sc) = step.scatter {
                    let b = if j.plan.few.is_some_and(|f| f.raw) { 2 } else { j.output_bytes };
                    (l.tensors[step.to].size.0 * sc.target_w * j.groups * 32 * b) as usize
                } else {
                    let b = if j.plan.few.is_some_and(|f| f.raw) { 2 } else { j.output_bytes };
                    (j.shape.oh * j.geo.ox * j.groups * 32 * b) as usize
                };
                let size = Between { room: piece.room, written: piece.written, real, from: at, to: at };
                let to = if k + 1 < count {
                    between.push(size);
                    Some(between.len() - 1)
                } else if l.tensors[step.to].place == Place::Output {
                    None
                } else if let Some(n) = number[step.to] {
                    let b = &mut between[n];
                    (b.room, b.to) = (b.room.max(size.room), at);
                    b.written = b.written.max(size.written);
                    b.real = b.real.max(size.real);
                    Some(n)
                } else {
                    between.push(size);
                    number[step.to] = Some(between.len() - 1);
                    number[step.to]
                };
                uses.push((from, if k == 0 { from2 } else { None }, to));
                from = to;
                pieces.push((i, piece));
            }
            jobs.push(j);
            Ok(())
        };
        one().map_err(|e| at_step(l, i, e))?;
    }
    let count = pieces.len();
    if count > MAX_LAYERS {
        fail!("{count} layers in the file, the largest known number is {MAX_LAYERS}");
    }
    let places = match choices.places {
        None => find_places(&between, &sub_order),
        Some(p) => p.to_vec(),
    };
    check_places(&places, &between)?;
    let ends = places.iter().zip(&between).map(|(p, b)| p + b.room);
    let left = (0..between.len()).filter(|&n| {
        // Written over by nobody later.
        let (at, b) = (places[n], &between[n]);
        (0..between.len()).all(|k| {
            let c = &between[k];
            c.from <= b.from || places[k] >= at + b.written || places[k] + c.room <= at
        })
    });
    let left = left.filter_map(|n| {
        let t = number.iter().position(|&x| x == Some(n))?;
        Some((l.steps.iter().rposition(|s| s.to == t)?, places[n]))
    });
    let left = left.collect();
    let intermediate_size = ends.max().unwrap_or(0).next_multiple_of(4096);

    // Add and Sub read both tensors from the address of the first one in memory.
    let mut swapped = vec![false; l.steps.len()];
    for (at, (i, piece)) in pieces.iter_mut().enumerate() {
        let step = &l.steps[*i];
        if !matches!(step.shape.kind, Kind::Add | Kind::Sub) {
            continue;
        }
        let (Some(a), Some(b)) = (number[l.resolve(step.from[0])], number[l.resolve(step.from[1])]) else {
            fail!("the inputs of an add/sub must be tensors between layers");
        };
        let gap = places[a].abs_diff(places[b]);
        if gap < piece.room || gap % 32 != 0 {
            fail!("the inputs of an add/sub are too close to each other in memory");
        }
        piece.blocks[0].words[GAP_WORD] = gap as u32 / 32;
        swapped[*i] = places[b] < places[a];
        if step.shape.kind == Kind::Sub && swapped[*i] {
            fail!("native sub requires first operand to precede second operand in memory");
        }
        uses[at].0 = Some(if swapped[*i] { b } else { a });
    }

    let mut data = Vec::new();
    let mut data_at = Vec::new();
    for (i, j) in jobs.iter().enumerate() {
        let (bias, weights) = match j.plan.add {
            Some(a) => add_constants(l, i, a.weights, swapped[i]),
            None => constants(j),
        }
        .map_err(|e| at_step(l, i, e))?;
        if !weights.is_empty() {
            data.resize(data.len().next_multiple_of(256), 0);
        }
        // Start and size, the bias without the filling after it.
        let used = match (bias.len(), &j.plan.add) {
            (0, _) => 0,
            (_, Some(_)) => 128,
            _ => j.shape.groups_out() * 128,
        };
        let at = data.len() as u32;
        data_at.push([(at, used), (at + bias.len() as u32, weights.len() as u32)]);
        data.extend(bias);
        data.extend(weights);
    }
    data.resize(data.len().next_multiple_of(4096), 0);

    let input_count = l
        .tensors
        .iter()
        .filter(|t| t.alias.is_none() && matches!(t.place, Place::Input(_)))
        .count();
    let mut input_forms = vec![if jobs[0].output_bytes == 2 { Form::Groups16 } else { Form::Groups }; input_count];
    for (s, j) in l.steps.iter().zip(&jobs) {
        if let (Place::Input(i), Schedule::Few) = (l.tensors[l.resolve(s.from[0])].place, j.plan.schedule) {
            input_forms[i] = few::form(j)?;
        }
    }
    let output_size = pieces[count - 1].1.room;
    let last_job = &jobs[pieces[count - 1].0];
    let output_real = if matches!(last_job.shape.kind, Kind::Add | Kind::Sub | Kind::Mul | Kind::Lut) {
        pieces[count - 1].1.written
    } else {
        (last_job.shape.oh * last_job.geo.ox * last_job.groups * 32 * last_job.output_bytes) as usize
    };

    // Chunks: section list, code, blocks, commands.
    let ends = match choices.chunks {
        Some(v) if v.last() == Some(&count) && v.is_sorted_by(|a, b| a < b) && v[0] > 0 => v.to_vec(),
        Some(_) => fail!("bad ends of the chunks"),
        None => chunk_ends(&pieces)?,
    };
    let mut relocations = Vec::new();
    let mut regions = Vec::new();
    let mut chunks: Vec<Vec<u32>> = Vec::new();
    let mut from = 0;
    for &end in &ends {
        let number_of_chunk = chunks.len() as u32 + 1;
        let here = from..end;
        let mut code: Vec<u32> = Vec::new();
        let mut code_at = Vec::new();
        for (_, p) in &pieces[here.clone()] {
            code_at.push(code.len() as u32 * 4);
            code.extend(&p.code);
        }
        let blocks_at = 0x40 + code.len() as u32 * 4;
        let mut block_words = Vec::new();
        let mut command_words = Vec::new();
        let (mut n_blocks, mut n_commands) = (0, 0);
        for i in here {
            let (step, piece) = &pieces[i];
            let s = &l.steps[*step];
            // Only a whole step writes a part of a tensor.
            let slice = match s.scatter {
                Some(sc) => ((sc.py * jobs[*step].groups + s.group) * sc.target_w + sc.px) * 32,
                None => s.group * jobs[*step].geo.ox * 32 * jobs[*step].output_bytes,
            };
            let mut offsets = Vec::new();
            for b in &piece.blocks {
                let offset = block_words.len() as u32 * 4;
                offsets.push((b.channel, offset));
                let mut writes = None;
                let (buffer, value) = match (b.role, uses[i]) {
                    (Role::Input, (Some(n), _, _)) => {
                        let in_slice = if number[l.resolve(s.from[0])] == Some(n) {
                            s.in_group * jobs[*step].shape.stride * 32
                        } else {
                            0
                        };
                        (Buffer::Intermediate, places[n] as u32 + in_slice)
                    }
                    (Role::Input, _) => match l.tensors[l.resolve(s.from[0])].place {
                        Place::Input(n) => (Buffer::Input(n), 0),
                        _ => fail!("a tensor is read too early"),
                    },
                    (Role::Input2, (_, Some(n), _)) => (Buffer::Intermediate, places[n] as u32),
                    (Role::Input2, _) => match l.tensors[l.resolve(s.from[1])].place {
                        Place::Input(n) => (Buffer::Input(n), 0),
                        _ => fail!("a tensor is read too early"),
                    },
                    (Role::Output, (_, _, None)) => (Buffer::Output, 0),
                    (Role::Output, (_, _, Some(n))) => {
                        let slice = if number[s.to] == Some(n) { slice } else { 0 };
                        writes = Some((n, slice));
                        (Buffer::Intermediate, places[n] as u32 + slice)
                    }
                    (Role::Bias, _) => (Buffer::Constants, data_at[*step][0].0),
                    (Role::Weights, _) => (Buffer::Constants, data_at[*step][1].0),
                };
                let place = blocks_at + offset + ADDRESS_WORD as u32 * 4;
                relocations.push(Relocation { buffer, chunk: number_of_chunk, place, value, writes });
                let (what, start, size) = match b.role {
                    // Add/Sub/Mul/Lut read whole chunks; there is room for them after the tensor.
                    Role::Input => match uses[i].0 {
                        Some(n) if matches!(s.shape.kind, Kind::Add | Kind::Sub) => {
                            let room = s.from.iter().filter_map(|&t| number[l.resolve(t)]).map(|k| between[k].room as u32).min().unwrap_or(between[n].room as u32);
                            (Use::Read, value, room)
                        }
                        Some(n) if matches!(s.shape.kind, Kind::Mul | Kind::Lut) => {
                            (Use::Read, places[n] as u32, between[n].room as u32)
                        }
                        Some(n) => (Use::Read, places[n] as u32, between[n].written as u32),
                        None => {
                            let root = l.resolve(s.from[0]);
                            let (h, w, d) = l.tensors[root].size;
                            let Place::Input(idx) = l.tensors[root].place else { fail!("expected input") };
                            (Use::Read, 0, input_forms[idx].size(h, w, d) as u32)
                        }
                    },
                    Role::Input2 => match uses[i].1 {
                        Some(n) => (Use::Read, places[n] as u32, between[n].room as u32),
                        None => {
                            let root = l.resolve(s.from[1]);
                            let (h, w, d) = l.tensors[root].size;
                            let Place::Input(idx) = l.tensors[root].place else { fail!("expected input") };
                            (Use::Read, 0, input_forms[idx].size(h, w, d) as u32)
                        }
                    },
                    Role::Output => {
                        let n = writes.map(|w| w.0);
                        let (at, room, real) = n
                            .map_or((0, output_size, output_real), |n| (places[n], between[n].room, between[n].real));
                        (Use::Write { tensor: n, real: real as u32 }, at as u32, room as u32)
                    }
                    Role::Bias => (Use::Constant, data_at[*step][0].0, data_at[*step][0].1),
                    Role::Weights => (Use::Constant, data_at[*step][1].0, data_at[*step][1].1),
                };
                let second = (b.role == Role::Input && matches!(s.shape.kind, Kind::Add | Kind::Sub))
                    .then(|| s.from.iter().filter_map(|&t| number[l.resolve(t)]).map(|n| places[n] as u32).max())
                    .flatten();
                regions.push(Region { what, start, size, second });
                block_words.extend(&b.words);
            }
            n_blocks += piece.blocks.len() as u32;
            let (words, n) = emit::commands(piece.commands, &offsets, code_at[i - from]);
            command_words.extend(words);
            n_commands += n;
        }
        let commands_at = (blocks_at + block_words.len() as u32 * 4).next_multiple_of(32);
        let mut chunk = vec![0u32; 16];
        chunk[0] = number_of_chunk;
        chunk[2] = 0x30000;
        chunk[3] = ((end - from) as u32) << 16 | 3;
        chunk[4] = 0x40;
        chunk[5] = n_blocks << 16 | 2;
        chunk[6] = blocks_at;
        chunk[7] = n_commands << 16 | 1;
        chunk[8] = commands_at;
        chunk.extend(&code);
        chunk.extend(&block_words);
        chunk.resize(commands_at as usize / 4, 0);
        chunk.extend(&command_words);
        chunk.resize(chunk.len().next_multiple_of(8), 0);
        chunks.push(chunk);
        from = end;
    }
    let sizes: Vec<u32> = chunks.iter().map(|c| c.len() as u32 * 4).collect();
    let mut at = HEADER;
    let mut chunk_places = Vec::new();
    for size in &sizes {
        chunk_places.push(at);
        at += size;
    }
    // Each chunk knows where the next one is.
    for i in 1..chunks.len() {
        chunks[i - 1][1] = chunk_places[i];
        chunks[i - 1][2] += sizes[i];
    }
    let chunk_size: u32 = sizes.iter().sum();

    // Relocation table.
    let mut table: Vec<u8> = Vec::new();
    let mut records = 0u32;
    let inputs = l.tensors.iter().filter_map(|t| match t.place {
        Place::Input(i) if t.alias.is_none() => Some(Buffer::Input(i)),
        _ => None,
    });
    let inputs: Vec<Buffer> = inputs.collect();
    for &buffer in inputs.iter().chain(&choices.order) {
        let entries: Vec<_> = relocations.iter().filter(|r| r.buffer == buffer).collect();
        if entries.is_empty() {
            continue;
        }
        table.extend((10 + 18 * entries.len() as u16).to_le_bytes());
        table.extend((records as u16).to_le_bytes());
        table.extend(0u32.to_le_bytes());
        table.extend((entries.len() as u16).to_le_bytes());
        for r in entries {
            table.extend(r.chunk.to_le_bytes());
            table.extend(4u16.to_le_bytes());
            table.extend(32u16.to_le_bytes());
            table.extend(0u16.to_le_bytes());
            table.extend(r.place.to_le_bytes());
            table.extend(r.value.to_le_bytes());
        }
        records += 1;
    }
    table.resize(table.len().next_multiple_of(32), 0);

    let table_size = table.len() as u32;
    let mut header = [0u32; 16];
    header[0] = 0x7241_7453;
    header[1] = 0x40;
    header[2] = 0x0002_0001;
    header[3] = HEADER + chunk_size + 130 * records + table_size;
    header[4] = chunks.len() as u32;
    header[5] = sizes[0];
    header[6] = sizes.iter().copied().max().unwrap_or(0);
    header[7] = HEADER + chunk_size + table_size;
    header[8] = records;
    header[9] = 130 * records;
    header[10] = HEADER + chunk_size;
    header[11] = records;
    header[12] = table_size;

    // Tensor numbers count the inputs, then constants and outputs of the steps.
    let numbers: usize = l.steps.iter().map(|s| if s.weights.is_some() { 3 } else { 1 }).sum();
    let patches = |all: &[Relocation], buffer, tensor| -> Vec<Patch> {
        let one = |r: &Relocation| Patch { tensor, chunk: r.chunk, place: r.place };
        all.iter().filter(|r| r.buffer == buffer).map(one).collect()
    };
    let mut input_patches = Vec::new();
    for i in 0..inputs.len() {
        input_patches.extend(patches(&relocations, Buffer::Input(i), 1 + i as u32));
    }
    let number = (inputs.len() + numbers) as u32;
    let [output_patch] = patches(&relocations, Buffer::Output, number)[..] else {
        fail!("the output must be written by one layer");
    };
    let c = Compiled {
        file: bytes(&header).chain(chunks.iter().flat_map(|c| bytes(c))).chain(table).collect(),
        chunks: chunk_places.into_iter().zip(sizes).collect(),
        constants: data,
        intermediate_size,
        left,
        places,
        output_size,
        inputs: l.tensors[..inputs.len()].iter().map(|t| t.size).collect(),
        input_forms,
        output: l.tensors[l.steps[l.steps.len() - 1].to].size,
        layers: count as u32,
        input_patches,
        output_patch,
        relocations,
        regions,
        plans: plans.to_vec(),
        short_stream: jobs.iter().any(|j| plan::short_stream(&j.shape, &j.geo)),
    };
    Ok(c)
}

/// Bytes the network buffer needs: twice the load size, which is the size in
/// word 3 of the header (the file and 130 bytes for each record) in whole pages.
pub fn network_buffer_size(c: &Compiled) -> usize {
    let size = u32::from_le_bytes([c.file[12], c.file[13], c.file[14], c.file[15]]);
    up(size, 4096) as usize * 2 * 4096
}
