// SPDX-License-Identifier: AGPL-3.0-only
//! Reads a quantised TFLite model and writes it as a graph text with files for
//! the weights. Written from the public schema of TensorFlow Lite (schema.fbs).
//!
//! A model file is untrusted: every read is checked against the file, and all
//! sizes are checked before memory is reserved. Everything unknown is refused.

use std::collections::HashMap;
use std::fmt::Write;
use std::path::Path;

use crate::graph::Range;
use crate::lower::sizes;
use crate::quant::rnd;
use crate::text::parse;
use crate::{Error, Result, fail};

/// Largest number of entries in a list of tensors, operators or buffers.
const MAX_ITEMS: usize = 10_000;
const MAX_SIDE: i32 = 4096;
/// Maximum scale buckets for per-channel weight quantization lowering.
const MAX_PC_BUCKETS: usize = 4;
/// Target within-bucket scale ratio (keeps >= 6-8 bits of per-channel precision).
const TARGET_PC_RATIO: f64 = 4.0;

/// The file, with checked little endian reads.
#[derive(Clone, Copy)]
struct File<'a>(&'a [u8]);

impl<'a> File<'a> {
    fn bytes(self, at: usize, n: usize) -> Result<&'a [u8]> {
        let end = at.checked_add(n);
        end.and_then(|end| self.0.get(at..end))
            .ok_or_else(|| Error("the model file is cut off or damaged".into()))
    }

    fn array<const N: usize>(self, at: usize) -> Result<[u8; N]> {
        let mut a = [0; N];
        a.copy_from_slice(self.bytes(at, N)?);
        Ok(a)
    }

    fn u16(self, at: usize) -> Result<usize> {
        Ok(u16::from_le_bytes(self.array(at)?).into())
    }

    fn u32(self, at: usize) -> Result<usize> {
        Ok(u32::from_le_bytes(self.array(at)?) as usize)
    }

    /// Follow an offset that counts from its own place.
    fn follow(self, at: usize) -> Result<usize> {
        let to = self.u32(at)?;
        match at.checked_add(to) {
            Some(x) if to > 0 && x < self.0.len() => Ok(x),
            _ => fail!("the model file has a bad offset"),
        }
    }

    fn table(self, at: usize) -> Result<Table<'a>> {
        let back = i64::from(i32::from_le_bytes(self.array(at)?));
        let Some(fields) = usize::try_from(at as i64 - back).ok() else {
            fail!("the model file has a bad table");
        };
        let size = self.u16(fields)?;
        self.bytes(fields, size)?;
        Ok(Table { file: self, at, fields, size })
    }
}

#[derive(Clone, Copy)]
struct Table<'a> {
    file: File<'a>,
    at: usize,
    fields: usize,
    size: usize,
}

impl<'a> Table<'a> {
    /// Place of field `n`, if it is there.
    fn field(self, n: usize) -> Result<Option<usize>> {
        let slot = 4 + 2 * n;
        if slot + 2 > self.size {
            return Ok(None);
        }
        let offset = self.file.u16(self.fields + slot)?;
        Ok((offset != 0).then_some(self.at + offset))
    }

    fn byte(self, n: usize) -> Result<u8> {
        Ok(match self.field(n)? {
            Some(at) => self.file.array::<1>(at)?[0],
            None => 0,
        })
    }

    fn int(self, n: usize, default: i32) -> Result<i32> {
        Ok(match self.field(n)? {
            Some(at) => i32::from_le_bytes(self.file.array(at)?),
            None => default,
        })
    }

    fn float(self, n: usize, default: f32) -> Result<f32> {
        Ok(match self.field(n)? {
            Some(at) => f32::from_le_bytes(self.file.array(at)?),
            None => default,
        })
    }

    fn table(self, n: usize) -> Result<Option<Table<'a>>> {
        self.field(n)?.map(|at| self.file.table(self.file.follow(at)?)).transpose()
    }

    /// The bytes of a list with elements of `size` bytes.
    fn list(self, n: usize, size: usize) -> Result<&'a [u8]> {
        let Some(at) = self.field(n)? else { return Ok(&[]) };
        let at = self.file.follow(at)?;
        let Some(bytes) = self.file.u32(at)?.checked_mul(size) else {
            fail!("the model file has a list that is too long");
        };
        self.file.bytes(at + 4, bytes)
    }

    fn ints(self, n: usize) -> Result<Vec<i32>> {
        Ok(self.list(n, 4)?.as_chunks().0.iter().map(|b| i32::from_le_bytes(*b)).collect())
    }

    fn tables(self, n: usize) -> Result<Vec<Table<'a>>> {
        let count = self.list(n, 4)?.len() / 4;
        if count > MAX_ITEMS {
            fail!("the model file has a list with {count} entries");
        }
        let Some(at) = self.field(n)? else { return Ok(vec![]) };
        let first = self.file.follow(at)? + 4;
        (0..count).map(|i| self.file.table(self.file.follow(first + 4 * i)?)).collect()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Type {
    U8,
    /// As bytes with the sign bit turned over, zero points 128 higher.
    I8,
    I32,
    Other(u8),
}

struct Tensor<'a> {
    shape: Vec<i32>,
    kind: Type,
    /// contents, empty if they are computed
    data: &'a [u8],
    /// scale and zero point as unsigned bytes, one for each channel or for all
    quant: Vec<(f32, i64)>,
    /// quantized_dimension from QuantizationParameters (default 0)
    quant_dim: i32,
}

fn quant_to_range(scale: f32, zero: i64) -> Result<Range> {
    if !scale.is_normal() || scale < 0.0 || !(0..=255).contains(&zero) {
        fail!("bad quantisation: scale {scale}, zero point {zero}");
    }
    let at = |q: i64| (f64::from(scale) * (q - zero) as f64) as f32;
    let range = Range { min: at(0), max: at(255) };
    if i64::from(range.quant()?.zero) != zero {
        fail!("the zero point {zero} cannot be written as a range");
    }
    Ok(range)
}

impl<'a> Tensor<'a> {
    fn new(t: Table<'a>, buffers: &[Table<'a>]) -> Result<Tensor<'a>> {
        let kind = match t.byte(1)? {
            3 => Type::U8,
            9 => Type::I8,
            2 => Type::I32,
            n => Type::Other(n),
        };
        let Some(buffer) = buffers.get(t.int(2, 0)? as u32 as usize) else {
            fail!("a tensor has contents that do not exist");
        };
        if buffer.field(1)?.is_some() {
            fail!("contents outside the flatbuffer are not supported");
        }
        let mut quant = Vec::new();
        let mut quant_dim = 0;
        if let Some(q) = t.table(4)? {
            let scales = q.list(2, 4)?.as_chunks().0;
            let zeros = q.list(3, 8)?.as_chunks().0;
            quant_dim = q.int(6, 0)?;
            for (i, s) in scales.iter().enumerate() {
                let zero = zeros.get(i).or_else(|| zeros.first()).map_or(0, |z| i64::from_le_bytes(*z));
                let shift = if kind == Type::I8 { 128 } else { 0 };
                quant.push((f32::from_le_bytes(*s), zero.saturating_add(shift)));
            }
        }
        if t.table(6)?.is_some() {
            fail!("sparse tensors are not supported");
        }
        Ok(Tensor { shape: t.ints(0)?, kind, data: buffer.list(0, 1)?, quant, quant_dim })
    }

    /// height, width, channels; the batch must be 1
    fn image(&self) -> Result<(i32, i32, i32)> {
        match self.shape[..] {
            [1, h, w, d] if [h, w, d].iter().all(|n| (1..=MAX_SIDE).contains(n)) => Ok((h, w, d)),
            _ => fail!("the shape {:?} is not one image", self.shape),
        }
    }

    fn count(&self) -> Result<i64> {
        let mut n = 1i64;
        for &d in &self.shape {
            if d <= 0 {
                fail!("bad tensor shape {:?}", self.shape);
            }
            n = n.checked_mul(i64::from(d)).ok_or_else(|| Error("tensor size overflow".into()))?;
        }
        Ok(n)
    }

    fn is_per_channel(&self) -> bool {
        self.quant.len() > 1 && self.quant.iter().any(|q| *q != self.quant[0])
    }

    /// The range of the bytes 0 to 255, for one scale and zero point for all channels.
    fn range(&self) -> Result<Range> {
        if !matches!(self.kind, Type::U8 | Type::I8) {
            fail!("only tensors of 8 bit integers are supported");
        }
        let Some(&(scale, zero)) = self.quant.first() else { fail!("a tensor has no quantisation") };
        if self.quant.iter().any(|q| *q != (scale, zero)) {
            fail!("different scales for the channels are not possible here");
        }
        quant_to_range(scale, zero)
    }

    /// Per-channel `(scale, zero)` of an 8-bit weight tensor along `expected_dim`.
    fn per_channel_quant(&self, expected_o: usize, expected_dim: i32) -> Result<Vec<(f32, i64)>> {
        if !matches!(self.kind, Type::U8 | Type::I8) {
            fail!("only tensors of 8 bit integers are supported");
        }
        if self.quant.is_empty() {
            fail!("a tensor has no quantisation");
        }
        if self.quant.len() == 1 {
            let (scale, zero) = self.quant[0];
            if !scale.is_finite() || scale < 0.0 || !(0..=255).contains(&zero) {
                fail!("bad quantisation: scale {scale}, zero point {zero}");
            }
            return Ok(vec![(scale, zero); expected_o]);
        }
        if self.quant.len() != expected_o || self.quant_dim != expected_dim {
            fail!(
                "per-channel quantisation has {} scales on axis {}, expected {expected_o} on axis {expected_dim}",
                self.quant.len(),
                self.quant_dim
            );
        }
        for &(scale, zero) in &self.quant {
            if !scale.is_finite() || scale < 0.0 || !(0..=255).contains(&zero) {
                fail!("bad per-channel quantisation: scale {scale}, zero point {zero}");
            }
        }
        Ok(self.quant.clone())
    }

    /// Constant bytes as unsigned ones.
    fn bytes(&self, count: usize) -> Result<Vec<u8>> {
        if self.data.len() != count {
            fail!("{} bytes of weights, expected {count}", self.data.len());
        }
        let turn = if self.kind == Type::I8 { 0x80 } else { 0 };
        Ok(self.data.iter().map(|b| b ^ turn).collect())
    }

    /// Constant i32 vector.
    fn i32s(&self) -> Result<Vec<i32>> {
        if self.kind != Type::I32 || !self.data.len().is_multiple_of(4) || self.data.len() / 4 > MAX_ITEMS {
            fail!("expected a small constant i32 tensor");
        }
        Ok(self.data.as_chunks().0.iter().map(|b| i32::from_le_bytes(*b)).collect())
    }

    /// Constant scalar or per-channel 8-bit tensor broadcast to `channels` unsigned bytes.
    fn broadcast_bytes(&self, channels: i32) -> Result<Vec<u8>> {
        if !matches!(self.kind, Type::U8 | Type::I8) {
            fail!("only 8 bit constant operands are supported");
        }
        match self.shape[..] {
            [] | [1] | [1, 1] | [1, 1, 1] | [1, 1, 1, 1] => Ok(vec![self.bytes(1)?[0]; channels as usize]),
            [d] | [1, d] | [1, 1, d] | [1, 1, 1, d] if d == channels => self.bytes(channels as usize),
            _ => fail!("constant shape {:?} cannot broadcast to {channels} channels", self.shape),
        }
    }
}

/// The range that is left of `range` after an activation function. The same one if it cuts nothing off.
fn activated(range: Range, function: i32) -> Result<Range> {
    let (low, high) = match function {
        0 => return Ok(range),
        1 => (0.0, f64::INFINITY),
        2 => (-1.0, 1.0),
        3 => (0.0, 6.0),
        n => fail!("activation function {n} is not supported"),
    };
    let q = range.quant()?;
    let step = |x: f64| (x / f64::from(q.scale)).round() + f64::from(q.zero);
    let (from, to) = (step(low).max(0.0), step(high).min(255.0));
    if (from, to) == (0.0, 255.0) {
        return Ok(range);
    }
    let real = |x: f64| ((x - f64::from(q.zero)) * f64::from(q.scale)) as f32;
    Ok(Range { min: real(from), max: real(to) })
}

fn same(a: Range, b: Range) -> bool {
    let step = (a.max - a.min).min(b.max - b.min) / 255.0 / 1000.0;
    (a.min - b.min).abs() <= step && (a.max - b.max).abs() <= step
}

fn write_range(r: Range) -> String {
    format!("{},{}", r.min, r.max)
}

fn join_u32(v: &[u32]) -> String {
    let mut s = String::new();
    for (i, x) in v.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        write!(s, "{x}").unwrap();
    }
    s
}

/// One bucket of output channels sharing a single hardware weight range.
struct WeightBucket {
    /// Original output channel indices belonging to this bucket.
    channels: Vec<usize>,
    /// Hardware weight range for this bucket.
    range: Range,
    /// Weights in `[points][bucket_channels]` layout.
    weights: Vec<u8>,
    /// Raw i32 biases in units of `si * bucket_scale`, one per bucket channel.
    bias: Vec<i32>,
}

/// Greedy interval cover for sorted positive values with max ratio `ratio`.
fn cover_buckets(sorted: &[(usize, f64)], ratio: f64) -> Vec<Vec<usize>> {
    let mut buckets = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        let lo = sorted[i].1;
        let limit = lo * ratio;
        let mut bk = vec![sorted[i].0];
        i += 1;
        while i < sorted.len() && sorted[i].1 <= limit {
            bk.push(sorted[i].0);
            i += 1;
        }
        buckets.push(bk);
    }
    buckets
}

/// Partition per-channel weights `[o][points]` into 1..=MAX_PC_BUCKETS hardware weight buckets.
#[allow(clippy::too_many_arguments)]
fn bucket_per_channel(
    o: usize,
    w_by_out: &[u8],
    points: usize,
    q: &[(f32, i64)],
    b_i32: &[i32],
    b_scales: &[f64],
    si: f64,
    depthwise: bool,
) -> Result<Vec<WeightBucket>> {
    // Keep depthwise biases safely inside the 27-bit e=1 limit (|b * 32| < 2^31).
    let bias_limit = if depthwise { 60_000_000.0 } else { 1_800_000_000.0 };
    let mut eff_s = vec![0.0f64; o];
    let mut b_real = vec![0.0f64; o];
    for c in 0..o {
        let (sc, zp) = q[c];
        let mut max_abs = 0.0f64;
        if sc > 0.0 {
            for &b in &w_by_out[c * points..(c + 1) * points] {
                let v = (i64::from(b) - zp).abs() as f64 * f64::from(sc);
                if v > max_abs {
                    max_abs = v;
                }
            }
        }
        b_real[c] = f64::from(b_i32[c]) * b_scales[c];
        let b_floor = b_real[c].abs() / (si * bias_limit);
        eff_s[c] = (max_abs / 127.0).max(b_floor);
    }

    let mut nz: Vec<(usize, f64)> = (0..o).filter(|&c| eff_s[c] > 0.0).map(|c| (c, eff_s[c])).collect();
    let zeros: Vec<usize> = (0..o).filter(|&c| eff_s[c] == 0.0).collect();

    if nz.is_empty() {
        return Ok(vec![WeightBucket {
            channels: (0..o).collect(),
            range: Range { min: -128.0, max: 127.0 },
            weights: vec![128u8; points * o],
            bias: vec![0i32; o],
        }]);
    }

    // Group exact distinct (scale, zero) pairs if there are <= MAX_PC_BUCKETS of them:
    // this makes synthetic/small per-channel tests 100% bit-exact.
    let mut exact_groups: Vec<((u32, i64), Vec<usize>)> = Vec::new();
    for &(c, _) in &nz {
        let key = (q[c].0.to_bits(), q[c].1);
        if let Some((_, list)) = exact_groups.iter_mut().find(|(k, _)| *k == key) {
            list.push(c);
        } else {
            exact_groups.push((key, vec![c]));
        }
    }

    let mut groups: Vec<Vec<usize>> = if exact_groups.len() <= MAX_PC_BUCKETS {
        exact_groups.sort_by(|a, b| {
            f32::from_bits(b.0.0)
                .partial_cmp(&f32::from_bits(a.0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        exact_groups.into_iter().map(|(_, chs)| chs).collect()
    } else {
        nz.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let max_ratio = (nz.last().unwrap().1 / nz.first().unwrap().1).max(1.0);
        let target_k = (1..=MAX_PC_BUCKETS)
            .find(|&k| cover_buckets(&nz, TARGET_PC_RATIO).len() <= k)
            .unwrap_or(MAX_PC_BUCKETS);
        let (mut lo, mut hi) = if cover_buckets(&nz, TARGET_PC_RATIO).len() <= target_k {
            (1.0, TARGET_PC_RATIO)
        } else {
            (TARGET_PC_RATIO, max_ratio * 1.0001)
        };
        for _ in 0..40 {
            let mid = (lo * hi).sqrt();
            if cover_buckets(&nz, mid).len() <= target_k {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let mut g = cover_buckets(&nz, hi * 1.00001);
        while g.len() > MAX_PC_BUCKETS {
            let last = g.pop().unwrap();
            g.last_mut().unwrap().extend(last);
        }
        g
    };

    // Place zero-weight channels in the bucket with the largest scale so biases cannot blow up.
    if !zeros.is_empty() {
        let best = groups
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| {
                let ma = a.iter().map(|&c| eff_s[c]).fold(0.0f64, f64::max);
                let mb = b.iter().map(|&c| eff_s[c]).fold(0.0f64, f64::max);
                ma.partial_cmp(&mb).unwrap_or(std::cmp::Ordering::Equal)
            })
            .map_or(0, |(idx, _)| idx);
        groups[best].extend(zeros);
    }

    for g in &mut groups {
        g.sort_unstable();
    }

    let mut out = Vec::with_capacity(groups.len());
    for channels in groups {
        let bk_o = channels.len();
        let first_nz = channels.iter().copied().find(|&c| eff_s[c] > 0.0);
        let exact_q = first_nz.and_then(|c0| {
            let q0 = q[c0];
            if q0.0 > 0.0
                && channels.iter().all(|&c| eff_s[c] == 0.0 || q[c] == q0)
                && quant_to_range(q0.0, q0.1).is_ok()
                && channels.iter().all(|&c| (b_real[c] / (si * f64::from(q0.0))).abs() <= bias_limit)
            {
                Some(q0)
            } else {
                None
            }
        });

        let (range, bucket_scale, bucket_zero, is_exact) = if let Some((sc, zp)) = exact_q {
            let r = quant_to_range(sc, zp)?;
            let rq = r.quant()?;
            (r, f64::from(rq.scale), i64::from(rq.zero), true)
        } else {
            let max_s = channels.iter().map(|&c| eff_s[c]).fold(0.0f64, f64::max);
            let s_g = (max_s as f32).max(1e-30);
            let r = Range { min: -128.0 * s_g, max: 127.0 * s_g };
            let rq = r.quant()?;
            (r, f64::from(rq.scale), i64::from(rq.zero), false)
        };

        let mut weights = vec![bucket_zero as u8; points * bk_o];
        let mut bias = Vec::with_capacity(bk_o);
        for (bi, &c) in channels.iter().enumerate() {
            let (sc, zp) = q[c];
            if is_exact {
                if eff_s[c] > 0.0 {
                    for p in 0..points {
                        weights[p * bk_o + bi] = w_by_out[c * points + p];
                    }
                }
            } else if sc > 0.0 {
                let ratio = f64::from(sc) / bucket_scale;
                for p in 0..points {
                    let v = (i64::from(w_by_out[c * points + p]) - zp) as f64 * ratio;
                    let qv = (rnd(v) as i64 + bucket_zero).clamp(0, 255) as u8;
                    weights[p * bk_o + bi] = qv;
                }
            }
            let b_val = rnd(b_real[c] / (si * bucket_scale));
            if b_val.abs() > f64::from(i32::MAX - 1) {
                fail!("per-channel bias overflow on channel {c}");
            }
            bias.push(b_val as i32);
        }

        out.push(WeightBucket { channels, range, weights, bias });
    }
    Ok(out)
}

/// Expand a `[o][kh][kw][in_c]` weight tensor with dilation `(dh, dw)` into `[o][kh_eff][kw_eff][in_c]`,
/// filling dilated holes with each output channel's zero point `q[c].1`.
#[allow(clippy::too_many_arguments)]
fn dilate_weights(
    w_by_out: &[u8],
    o: usize,
    kh: usize,
    kw: usize,
    in_c: usize,
    dh: usize,
    dw: usize,
    q: &[(f32, i64)],
) -> Result<(usize, usize, Vec<u8>)> {
    if dh == 1 && dw == 1 {
        return Ok((kh, kw, w_by_out.to_vec()));
    }
    let kh_eff = (kh - 1)
        .checked_mul(dh)
        .and_then(|x| x.checked_add(1))
        .ok_or_else(|| Error("dilation overflow".into()))?;
    let kw_eff = (kw - 1)
        .checked_mul(dw)
        .and_then(|x| x.checked_add(1))
        .ok_or_else(|| Error("dilation overflow".into()))?;
    if kh_eff * kw_eff > 315 {
        fail!("dilated kernel {kh_eff}x{kw_eff} exceeds 315 values");
    }
    let old_pts = kh * kw * in_c;
    let new_pts = kh_eff * kw_eff * in_c;
    let mut out = vec![0u8; o * new_pts];
    for c in 0..o {
        let zp = q[c].1 as u8;
        let dst = &mut out[c * new_pts..(c + 1) * new_pts];
        dst.fill(zp);
        let src = &w_by_out[c * old_pts..(c + 1) * old_pts];
        for ky in 0..kh {
            for kx in 0..kw {
                let s_off = (ky * kw + kx) * in_c;
                let d_off = ((ky * dh) * kw_eff + (kx * dw)) * in_c;
                dst[d_off..d_off + in_c].copy_from_slice(&src[s_off..s_off + in_c]);
            }
        }
    }
    Ok((kh_eff, kw_eff, out))
}

/// The graph text and the files that it names.
pub struct Imported {
    pub text: String,
    pub files: Vec<(String, Vec<u8>)>,
    /// Height, width and channels of each layer in the model, to compare with ours.
    pub sizes: Vec<(u32, u32, u32)>,
}

impl Imported {
    /// Write the files, read them again and check that all sizes are those of the model.
    pub fn write(&self, dir: &Path) -> Result<()> {
        let one = |name: &str, data: &[u8]| {
            std::fs::write(dir.join(name), data).map_err(|e| Error(format!("{name}: {e}")))
        };
        for (name, data) in &self.files {
            one(name, data)?;
        }
        one("graph.txt", self.text.as_bytes())?;
        let graph = parse(&self.text, dir)?.graph;
        let ours = sizes(&graph)?;
        for (i, (a, b)) in ours[graph.inputs.len()..].iter().zip(&self.sizes).enumerate() {
            if a.size != *b {
                fail!("layer {i} has the size {:?}, in the model {b:?}", a.size);
            }
        }
        Ok(())
    }
}

/// Convert a model with one subgraph.
pub fn import(data: &[u8]) -> Result<Imported> {
    let file = File(data);
    if data.get(4..8) != Some(b"TFL3") {
        fail!("this is not a TFLite model");
    }
    let model = file.table(file.follow(0)?)?;
    let codes = model.tables(1)?;
    let buffers = model.tables(4)?;
    let [graph] = model.tables(2)?[..] else { fail!("the model must have one subgraph") };
    let tensors =
        graph.tables(0)?.into_iter().map(|t| Tensor::new(t, &buffers)).collect::<Result<Vec<_>>>()?;
    let mut w = Writer {
        tensors,
        ranges: HashMap::new(),
        names: HashMap::new(),
        shapes: HashMap::new(),
        pending_pad: HashMap::new(),
        out: Imported { text: String::new(), files: vec![], sizes: vec![] },
        ended: None,
        last_out: None,
        tmp_id: 0,
    };
    let inputs = graph.ints(1)?;
    for &i in &inputs {
        let t = w.tensor(i)?;
        let ((h, w_, d), range) = (t.image()?, t.range()?);
        writeln!(w.out.text, "input name=t{i} size={h},{w_},{d} range={},{}", range.min, range.max).unwrap();
        w.ranges.insert(i, range);
        w.names.insert(i, format!("t{i}"));
        w.shapes.insert(i, ShapeKind::Image(h, w_, d));
    }
    for (n, op) in graph.tables(3)?.into_iter().enumerate() {
        let one = || -> Result<i32> {
            let Some(code) = codes.get(op.int(0, 0)? as u32 as usize) else { fail!("unknown code") };
            Ok(code.int(3, 0)?.max(i32::from(code.byte(0)? as i8)))
        };
        let code = one()?;
        w.operator(code, op).map_err(|e| Error(format!("operator {n} (code {code}): {e}")))?;
    }
    let outputs = graph.ints(2)?;
    if outputs.len() != 1 || w.last_out != Some(outputs[0]) || w.pending_pad.contains_key(&outputs[0]) {
        fail!("the model must have one output, and its last operator must make it");
    }
    Ok(w.out)
}

#[derive(Clone, Copy)]
enum ShapeKind {
    Image(i32, i32, i32),
    /// Flattened (e.g. `[1, h*w*d]`) with original spatial layout for FULLY_CONNECTED or end output.
    Flat(i32, i32, i32),
}

impl ShapeKind {
    fn dims(self) -> (i32, i32, i32) {
        match self {
            ShapeKind::Image(h, w, d) | ShapeKind::Flat(h, w, d) => (h, w, d),
        }
    }

    fn image(self) -> Result<(i32, i32, i32)> {
        match self {
            ShapeKind::Image(h, w, d) => Ok((h, w, d)),
            ShapeKind::Flat(1, 1, d) => Ok((1, 1, d)),
            ShapeKind::Flat(h, w, d) => fail!("flattened tensor ({h}x{w}x{d}) cannot feed this spatial operation"),
        }
    }
}

#[derive(Clone, Copy)]
struct PendingPad {
    src: i32,
    top: u32,
    bottom: u32,
    left: u32,
    right: u32,
    value: u8,
}

struct Writer<'a> {
    tensors: Vec<Tensor<'a>>,
    ranges: HashMap<i32, Range>,
    names: HashMap<i32, String>,
    shapes: HashMap<i32, ShapeKind>,
    pending_pad: HashMap<i32, PendingPad>,
    out: Imported,
    ended: Option<i32>,
    last_out: Option<i32>,
    tmp_id: usize,
}

impl<'a> Writer<'a> {
    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.tmp_id;
        self.tmp_id += 1;
        format!("{prefix}_{id}")
    }

    fn tensor(&self, i: i32) -> Result<&Tensor<'a>> {
        match usize::try_from(i).ok().and_then(|i| self.tensors.get(i)) {
            Some(t) => Ok(t),
            None => fail!("there is no tensor {i}"),
        }
    }

    fn name(&self, i: i32) -> Result<&str> {
        self.names.get(&i).map(String::as_str).ok_or_else(|| Error(format!("nobody makes tensor {i}")))
    }

    fn record(&mut self, out: i32, name: String, range: Range, shape: ShapeKind) -> Result<()> {
        if self.ranges.insert(out, range).is_some() || self.pending_pad.contains_key(&out) {
            fail!("tensor {out} is made twice");
        }
        self.names.insert(out, name);
        self.shapes.insert(out, shape);
        self.last_out = Some(out);
        Ok(())
    }

    fn push_size(&mut self, (h, w, d): (i32, i32, i32)) {
        self.out.sizes.push((h as u32, w as u32, d as u32));
    }

    fn sync_sizes(&mut self, (h, w, d): (i32, i32, i32)) {
        let count = self
            .out
            .text
            .lines()
            .filter(|l| !l.starts_with("input") && !l.starts_with("softmax"))
            .count();
        while self.out.sizes.len() < count {
            self.out.sizes.push((h as u32, w as u32, d as u32));
        }
    }

    fn bias_args(
        &self,
        bias_id: Option<i32>,
        o: i32,
        first: i32,
        in_range: Range,
        weight_t: &Tensor,
        weight_range: Range,
    ) -> Result<(Vec<u8>, String)> {
        let Some(bias_id) = bias_id.filter(|&id| id >= 0) else {
            return Ok((vec![0u8; 4 * o as usize], "bias_raw=1".to_string()));
        };
        let b = self.tensor(bias_id)?;
        if b.kind != Type::I32 || b.data.len() != 4 * o as usize {
            fail!("the bias is not a list of {o} 32 bit integers");
        }
        let (si, sw) = (in_range.quant()?.scale, weight_range.quant()?.scale);
        let first_scale = self.tensor(first)?.quant.first().ok_or_else(|| Error("missing input scale".into()))?.0;
        let weight_scale = weight_t.quant.first().ok_or_else(|| Error("missing weight scale".into()))?.0;
        let unit = f64::from(first_scale) * f64::from(weight_scale);
        let bias = b.data.to_vec();
        let form = if (f64::from(si) * f64::from(sw) / unit - 1.0).abs() < 1e-6 {
            "bias_raw=1".to_string()
        } else {
            let end = (unit * f64::from(1u32 << 31)) as f32;
            format!("bias_range={},{end}", -end)
        };
        Ok((bias, form))
    }

    fn read_pc_bias(
        &self,
        bias_id: Option<i32>,
        o: usize,
        first: i32,
        w_quant: &[(f32, i64)],
    ) -> Result<(Vec<i32>, Vec<f64>)> {
        let first_scale = f64::from(
            self.tensor(first)?.quant.first().ok_or_else(|| Error("missing input scale".into()))?.0,
        );
        let Some(bias_id) = bias_id.filter(|&id| id >= 0) else {
            return Ok((vec![0i32; o], vec![0.0f64; o]));
        };
        let b = self.tensor(bias_id)?;
        if b.kind != Type::I32 || b.data.len() != 4 * o {
            fail!("the bias is not a list of {o} 32 bit integers");
        }
        let vals: Vec<i32> = b.data.as_chunks().0.iter().map(|x| i32::from_le_bytes(*x)).collect();
        let scales: Vec<f64> = (0..o)
            .map(|c| {
                let bs = b
                    .quant
                    .get(c)
                    .or_else(|| b.quant.first())
                    .map_or(0.0, |&(s, _)| f64::from(s));
                if bs > 0.0 { bs } else { first_scale * f64::from(w_quant[c].0) }
            })
            .collect();
        Ok((vals, scales))
    }

    fn emit_add_tree(
        &mut self,
        terms: Vec<(String, Range)>,
        final_name: &str,
        final_range: Range,
        dims: (i32, i32, i32),
    ) -> Result<()> {
        if terms.is_empty() {
            fail!("empty add tree");
        }
        let mut cur = terms;
        while cur.len() > 1 {
            let mut next = Vec::with_capacity(cur.len().div_ceil(2));
            let mut idx = 0;
            while idx < cur.len() {
                if idx + 1 == cur.len() {
                    next.push(cur[idx].clone());
                    idx += 1;
                } else {
                    let is_final = cur.len() == 2;
                    let (ref a_name, a_r) = cur[idx];
                    let (ref b_name, b_r) = cur[idx + 1];
                    let name = if is_final { final_name.to_string() } else { self.fresh("add") };
                    let r = if is_final {
                        final_range
                    } else {
                        Range { min: a_r.min + b_r.min, max: a_r.max + b_r.max }
                    };
                    writeln!(
                        self.out.text,
                        "add name={name} from={a_name},{b_name} out_range={}",
                        write_range(r)
                    )
                    .unwrap();
                    self.push_size(dims);
                    next.push((name, r));
                    idx += 2;
                }
            }
            cur = next;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_dw_ramp(
        &mut self,
        name: &str,
        from: &str,
        dims: (i32, i32, i32),
        slope: f64,
        bias: f64,
        out_range: Range,
    ) -> Result<()> {
        let d = dims.2 as usize;
        let (weights, w_range) = if slope >= 0.0 {
            let s = (slope as f32).max(1e-30);
            (vec![1u8; d], Range { min: 0.0, max: 255.0 * s })
        } else {
            let s = ((-slope) as f32).max(1e-30);
            (vec![127u8; d], Range { min: -128.0 * s, max: 127.0 * s })
        };
        let bias_bytes: Vec<u8> = std::iter::repeat_n((bias as f32).to_le_bytes(), d).flatten().collect();
        let wf = self.fresh("w");
        let bf = self.fresh("b");
        writeln!(
            self.out.text,
            "depthwise name={name} from={from} kernel=1,1 stride=1,1 padding=valid \
             weights={wf} bias={bf} weight_range={} out_range={}",
            write_range(w_range),
            write_range(out_range),
        )
        .unwrap();
        self.out.files.push((wf, weights));
        self.out.files.push((bf, bias_bytes));
        self.push_size(dims);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_pc_conv(
        &mut self,
        target_name: &str,
        from: &str,
        kh: usize,
        kw: usize,
        sh: i32,
        sw: i32,
        pad: &str,
        oh: i32,
        ow: i32,
        o: usize,
        buckets: Vec<WeightBucket>,
        out_range: Range,
    ) -> Result<()> {
        if buckets.len() == 1 {
            let bk = &buckets[0];
            let wf = self.fresh("w");
            let bf = self.fresh("b");
            let bias_bytes: Vec<u8> = bk.bias.iter().flat_map(|b| b.to_le_bytes()).collect();
            writeln!(
                self.out.text,
                "conv name={target_name} from={from} kernel={kh},{kw} stride={sh},{sw} padding={pad} channels={o} \
                 weights={wf} bias={bf} bias_raw=1 weight_range={} out_range={}",
                write_range(bk.range),
                write_range(out_range),
            )
            .unwrap();
            self.out.files.push((wf, bk.weights.clone()));
            self.out.files.push((bf, bias_bytes));
            self.push_size((oh, ow, o as i32));
            return Ok(());
        }

        let mut part_names = Vec::with_capacity(buckets.len());
        let mut concat_order = Vec::with_capacity(o);
        for bk in &buckets {
            let bname = self.fresh("pcb");
            let wf = self.fresh("w");
            let bf = self.fresh("b");
            let bk_o = bk.channels.len();
            let bias_bytes: Vec<u8> = bk.bias.iter().flat_map(|b| b.to_le_bytes()).collect();
            writeln!(
                self.out.text,
                "conv name={bname} from={from} kernel={kh},{kw} stride={sh},{sw} padding={pad} channels={bk_o} \
                 weights={wf} bias={bf} bias_raw=1 weight_range={} out_range={}",
                write_range(bk.range),
                write_range(out_range),
            )
            .unwrap();
            self.out.files.push((wf, bk.weights.clone()));
            self.out.files.push((bf, bias_bytes));
            self.push_size((oh, ow, bk_o as i32));
            part_names.push(bname);
            concat_order.extend_from_slice(&bk.channels);
        }

        let mut inv = vec![0u32; o];
        for (pos, &orig_c) in concat_order.iter().enumerate() {
            inv[orig_c] = pos as u32;
        }
        let is_identity = inv.iter().enumerate().all(|(i, &p)| p as usize == i);
        let joined = part_names.join(",");
        if is_identity {
            writeln!(self.out.text, "concat name={target_name} from={joined}").unwrap();
            self.push_size((oh, ow, o as i32));
        } else {
            let cname = self.fresh("pcc");
            writeln!(self.out.text, "concat name={cname} from={joined}").unwrap();
            self.push_size((oh, ow, o as i32));
            writeln!(self.out.text, "select name={target_name} from={cname} channels={}", join_u32(&inv)).unwrap();
            self.push_size((oh, ow, o as i32));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_pc_depthwise(
        &mut self,
        target_name: &str,
        from: &str,
        in_dims: (i32, i32, i32),
        kh: usize,
        kw: usize,
        sh: i32,
        sw: i32,
        pad: &str,
        oh: i32,
        ow: i32,
        d: usize,
        buckets: Vec<WeightBucket>,
        out_range: Range,
    ) -> Result<()> {
        if buckets.len() == 1 {
            let bk = &buckets[0];
            let wf = self.fresh("w");
            let bf = self.fresh("b");
            let bias_bytes: Vec<u8> = bk.bias.iter().flat_map(|b| b.to_le_bytes()).collect();
            writeln!(
                self.out.text,
                "depthwise name={target_name} from={from} kernel={kh},{kw} stride={sh},{sw} padding={pad} \
                 weights={wf} bias={bf} bias_raw=1 weight_range={} out_range={}",
                write_range(bk.range),
                write_range(out_range),
            )
            .unwrap();
            self.out.files.push((wf, bk.weights.clone()));
            self.out.files.push((bf, bias_bytes));
            self.push_size((oh, ow, d as i32));
            return Ok(());
        }

        let k = kh * kw;
        let out_has_zero =
            out_range.min <= 0.0 && out_range.max >= 0.0 && (0..=255).contains(&out_range.quant()?.zero);

        if out_has_zero {
            let mut terms = Vec::with_capacity(buckets.len());
            for bk in &buckets {
                let bname = self.fresh("pcdw");
                let wf = self.fresh("w");
                let bf = self.fresh("b");
                let zp = bk.range.quant()?.zero as u8;
                let bk_o = bk.channels.len();
                let mut full_w = vec![zp; k * d];
                let mut full_b = vec![0i32; d];
                for (bi, &c) in bk.channels.iter().enumerate() {
                    for p in 0..k {
                        full_w[p * d + c] = bk.weights[p * bk_o + bi];
                    }
                    full_b[c] = bk.bias[bi];
                }
                let bias_bytes: Vec<u8> = full_b.iter().flat_map(|b| b.to_le_bytes()).collect();
                writeln!(
                    self.out.text,
                    "depthwise name={bname} from={from} kernel={kh},{kw} stride={sh},{sw} padding={pad} \
                     weights={wf} bias={bf} bias_raw=1 weight_range={} out_range={}",
                    write_range(bk.range),
                    write_range(out_range),
                )
                .unwrap();
                self.out.files.push((wf, full_w));
                self.out.files.push((bf, bias_bytes));
                self.push_size((oh, ow, d as i32));
                terms.push((bname, out_range));
            }
            let mut cur: Vec<String> = terms.into_iter().map(|(n, _)| n).collect();
            while cur.len() > 1 {
                let mut next = Vec::with_capacity(cur.len().div_ceil(2));
                let mut idx = 0;
                while idx < cur.len() {
                    if idx + 1 == cur.len() {
                        next.push(cur[idx].clone());
                        idx += 1;
                    } else {
                        let is_final = cur.len() == 2;
                        let name = if is_final { target_name.to_string() } else { self.fresh("pcdwa") };
                        writeln!(
                            self.out.text,
                            "add name={name} from={},{} out_range={}",
                            cur[idx],
                            cur[idx + 1],
                            write_range(out_range),
                        )
                        .unwrap();
                        self.push_size((oh, ow, d as i32));
                        next.push(name);
                        idx += 2;
                    }
                }
                cur = next;
            }
            return Ok(());
        }

        let mut part_names = Vec::with_capacity(buckets.len());
        let mut concat_order = Vec::with_capacity(d);
        for bk in &buckets {
            let sname = self.fresh("pcdws");
            let bname = self.fresh("pcdwb");
            let wf = self.fresh("w");
            let bf = self.fresh("b");
            let bk_o = bk.channels.len();
            let ch_u32: Vec<u32> = bk.channels.iter().map(|&c| c as u32).collect();
            writeln!(self.out.text, "select name={sname} from={from} channels={}", join_u32(&ch_u32)).unwrap();
            self.push_size((in_dims.0, in_dims.1, bk_o as i32));
            let bias_bytes: Vec<u8> = bk.bias.iter().flat_map(|b| b.to_le_bytes()).collect();
            writeln!(
                self.out.text,
                "depthwise name={bname} from={sname} kernel={kh},{kw} stride={sh},{sw} padding={pad} \
                 weights={wf} bias={bf} bias_raw=1 weight_range={} out_range={}",
                write_range(bk.range),
                write_range(out_range),
            )
            .unwrap();
            self.out.files.push((wf, bk.weights.clone()));
            self.out.files.push((bf, bias_bytes));
            self.push_size((oh, ow, bk_o as i32));
            part_names.push(bname);
            concat_order.extend_from_slice(&bk.channels);
        }
        let mut inv = vec![0u32; d];
        for (pos, &orig_c) in concat_order.iter().enumerate() {
            inv[orig_c] = pos as u32;
        }
        let joined = part_names.join(",");
        if inv.iter().enumerate().all(|(i, &p)| p as usize == i) {
            writeln!(self.out.text, "concat name={target_name} from={joined}").unwrap();
            self.push_size((oh, ow, d as i32));
        } else {
            let cname = self.fresh("pcdwc");
            writeln!(self.out.text, "concat name={cname} from={joined}").unwrap();
            self.push_size((oh, ow, d as i32));
            writeln!(self.out.text, "select name={target_name} from={cname} channels={}", join_u32(&inv)).unwrap();
            self.push_size((oh, ow, d as i32));
        }
        Ok(())
    }

    fn operator(&mut self, code: i32, op: Table) -> Result<()> {
        let (inputs, outputs) = (op.ints(1)?, op.ints(2)?);
        let options = op.table(4)?;
        let option = |n, default| options.map_or(Ok(default), |o| o.int(n, default));
        let pad_byte = || options.map_or(Ok(0), |o| o.byte(0));
        let padding_str = |p: u8| -> Result<String> {
            Ok(match p {
                0 => "same".into(),
                1 => "valid".into(),
                p => fail!("padding {p} is not supported"),
            })
        };
        let activation = |n| options.map_or(Ok(0), |o| o.byte(n)).map(i32::from);

        if let Some(ended_id) = self.ended {
            if matches!(code, 114 | 22 | 43) {
                let [out] = outputs[..] else { fail!("{} outputs", outputs.len()) };
                let Some(&first) = inputs.first() else { fail!("no input") };
                if first != ended_id {
                    fail!("no operator can follow a softmax");
                }
                if code == 114 {
                    let r_in = self.tensor(first)?.range()?;
                    let r_out = self.tensor(out)?.range()?;
                    if !same(r_in, r_out) {
                        fail!("trailing QUANTIZE after softmax cannot change quantisation range");
                    }
                } else if self.tensor(first)?.count()? != self.tensor(out)?.count()? {
                    fail!("a reshape after softmax that changes the number of values");
                }
                self.ended = Some(out);
                self.last_out = Some(out);
                return Ok(());
            }
            fail!("no operator can follow a softmax");
        }

        // SPLIT (49): multi-output split along channel axis -> one Select per output.
        if code == 49 {
            if inputs.len() != 2 || outputs.is_empty() {
                fail!("SPLIT expects 2 inputs and at least 1 output");
            }
            let axis_v = self.tensor(inputs[0])?.i32s()?;
            if axis_v.len() != 1 || !matches!(axis_v[0], 3 | -1) {
                fail!("only channel-axis SPLIT (axis 3 or -1) is supported, got {axis_v:?}");
            }
            let src = inputs[1];
            let Some(&in_range) = self.ranges.get(&src) else {
                fail!("it reads a constant or a tensor that is made later");
            };
            let (h, w, d) = self.shapes[&src].image()?;
            let k = outputs.len() as i32;
            if d % k != 0 {
                fail!("SPLIT channels {d} not divisible by {k}");
            }
            let chunk = d / k;
            let src_name = self.name(src)?.to_string();
            for (oi, &out_id) in outputs.iter().enumerate() {
                let (oh, ow, od) = self.tensor(out_id)?.image()?;
                if (oh, ow, od) != (h, w, chunk) {
                    fail!("SPLIT output {oi} has shape ({oh},{ow},{od}), expected ({h},{w},{chunk})");
                }
                let target = self.tensor(out_id)?.range()?;
                let chs: Vec<u32> = ((oi as u32 * chunk as u32)..((oi as u32 + 1) * chunk as u32)).collect();
                if same(in_range, target) {
                    writeln!(self.out.text, "select name=t{out_id} from={src_name} channels={}", join_u32(&chs))
                        .unwrap();
                    self.push_size((oh, ow, od));
                    self.record(out_id, format!("t{out_id}"), in_range, ShapeKind::Image(oh, ow, od))?;
                } else {
                    let sname = self.fresh("spl");
                    writeln!(self.out.text, "select name={sname} from={src_name} channels={}", join_u32(&chs))
                        .unwrap();
                    self.push_size((oh, ow, od));
                    writeln!(
                        self.out.text,
                        "copy name=t{out_id} from={sname} out_range={}",
                        write_range(target)
                    )
                    .unwrap();
                    self.push_size((oh, ow, od));
                    self.record(out_id, format!("t{out_id}"), target, ShapeKind::Image(oh, ow, od))?;
                }
            }
            return Ok(());
        }

        let [out] = outputs[..] else { fail!("{} outputs", outputs.len()) };
        let Some(&first) = inputs.first() else { fail!("no input") };

        // PAD (34) and PADV2 (60): deferred until fused into a following VALID conv/depthwise/maxpool.
        if matches!(code, 34 | 60) {
            let expected_in = if code == 60 { 3 } else { 2 };
            if inputs.len() != expected_in {
                fail!("{} inputs", inputs.len());
            }
            let Some(&src_range) = self.ranges.get(&first) else {
                fail!("it reads a constant or a tensor that is made later");
            };
            let (h, w, d) = self.shapes[&first].image()?;
            let pads_t = self.tensor(inputs[1])?;
            if pads_t.shape != [4, 2] {
                fail!("only 4D padding [[0,0],[top,bottom],[left,right],[0,0]] is supported");
            }
            let pv = pads_t.i32s()?;
            if pv.len() != 8 || pv[0] != 0 || pv[1] != 0 || pv[6] != 0 || pv[7] != 0 {
                fail!("only spatial (height/width) padding is supported");
            }
            let [top, bottom, left, right] = [pv[2], pv[3], pv[4], pv[5]];
            if [top, bottom, left, right].iter().any(|&v| !(0..=255).contains(&v)) {
                fail!("padding values {top},{bottom},{left},{right} out of range");
            }
            let out_t = self.tensor(out)?;
            let (oh, ow, od) = out_t.image()?;
            if (oh, ow, od) != (h + top + bottom, w + left + right, d) {
                fail!("PAD output shape does not match paddings");
            }
            if !same(src_range, out_t.range()?) {
                fail!("PAD that changes quantisation range is not supported");
            }
            let value = if code == 60 {
                let cv = self.tensor(inputs[2])?;
                if cv.kind != self.tensor(first)?.kind || cv.count()? != 1 {
                    fail!("PADV2 constant value must be a single matching 8 bit integer");
                }
                cv.bytes(1)?[0]
            } else {
                let z = src_range.quant()?.zero;
                if !(0..=255).contains(&z) {
                    fail!("PAD input zero point {z} is outside 0..=255");
                }
                z as u8
            };
            if self.ranges.contains_key(&out)
                || self
                    .pending_pad
                    .insert(
                        out,
                        PendingPad {
                            src: first,
                            top: top as u32,
                            bottom: bottom as u32,
                            left: left as u32,
                            right: right as u32,
                            value,
                        },
                    )
                    .is_some()
            {
                fail!("tensor {out} is made twice");
            }
            self.last_out = Some(out);
            return Ok(());
        }

        // Unwrap fused PAD/PADV2 for VALID conv, depthwise, maxpool.
        let (first, fused_pad) = if matches!(code, 3 | 4 | 17) {
            if let Some(&pad) = self.pending_pad.get(&first) {
                if pad_byte()? != 1 {
                    fail!("PAD can only fuse into a VALID convolution or maxpool");
                }
                let src_range = self.ranges[&pad.src];
                if code == 17 {
                    if pad.value != 0 {
                        fail!("maxpool only supports zero-byte padding");
                    }
                } else if i32::from(pad.value) != src_range.quant()?.zero {
                    fail!("PAD constant byte {} differs from input zero point {}", pad.value, src_range.quant()?.zero);
                }
                (pad.src, Some(pad))
            } else {
                (first, None)
            }
        } else {
            (first, None)
        };

        let made = |w: &Self| w.tensor(out)?.range();

        match code {
            // CONV_2D (3), DEPTHWISE_CONV_2D (4)
            3 | 4 => {
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let in_dims @ (_, _, d) = self.shapes[&first].image()?;
                let depthwise = code == 4;
                let a = if depthwise { 1 } else { 0 };
                let dilation_w = option(4 + a, 1)?;
                let dilation_h = option(5 + a, 1)?;
                if dilation_h < 1 || dilation_w < 1 {
                    fail!("invalid dilation {dilation_h}x{dilation_w}");
                }
                let (stride_w, stride_h) = (option(1, 0)?, option(2, 0)?);
                if !(2..=3).contains(&inputs.len()) {
                    fail!("weights are missing");
                }
                let weights = inputs[1];
                let bias_id = inputs.get(2).copied();
                let (oh, ow, o) = self.tensor(out)?.image()?;
                let t = self.tensor(weights)?;
                let [n, kh, kw, last] = t.shape[..] else { fail!("the weights have no 4 dimensions") };
                if !(1..=315).contains(&kh) || !(1..=315).contains(&kw) {
                    fail!("kernel {kh}x{kw}");
                }
                let range = activated(made(self)?, activation(3 + a)?)?;
                let pad = match fused_pad {
                    Some(p) => format!("{},{},{},{}", p.top, p.bottom, p.left, p.right),
                    None => padding_str(pad_byte()?)?,
                };
                let from = self.name(first)?.to_string();

                let is_grouped_conv =
                    !depthwise && n == o && last > 0 && last < d && d % last == 0 && o % (d / last) == 0;
                let is_depth_mult = depthwise && n == 1 && last == o && o > d && o % d == 0;
                if !is_grouped_conv && !is_depth_mult {
                    let expected = if depthwise { (1, d) } else { (o, d) };
                    if (n, last) != expected || depthwise && o != d {
                        fail!("unsupported conv/depthwise weight shape {:?}", t.shape);
                    }
                }

                // Exact legacy fast path for per-tensor, non-dilated, non-grouped, depth_mult=1.
                if !t.is_per_channel() && dilation_h == 1 && dilation_w == 1 && !is_grouped_conv && !is_depth_mult {
                    let points = (kh * kw * d) as usize;
                    let bytes = t.bytes(points * if depthwise { 1 } else { o as usize })?;
                    let data = if depthwise {
                        bytes
                    } else {
                        (0..points).flat_map(|p| bytes[p..].iter().step_by(points).copied()).collect()
                    };
                    let weight_range = t.range()?;
                    let (bias, form) = self.bias_args(bias_id, o, first, in_range, t, weight_range)?;
                    let channels = if depthwise { String::new() } else { format!(" channels={o}") };
                    writeln!(
                        self.out.text,
                        "{} name=t{out} from={from} kernel={kh},{kw} stride={stride_h},{stride_w} padding={pad}{channels} \
                         weights=w{out} bias=b{out} {form} weight_range={} out_range={}",
                        if depthwise { "depthwise" } else { "conv" },
                        write_range(weight_range),
                        write_range(range),
                    )
                    .unwrap();
                    self.out.files.push((format!("w{out}"), data));
                    self.out.files.push((format!("b{out}"), bias));
                    self.sync_sizes((oh, ow, o));
                    return self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o));
                }

                // General path: per-channel quantization, dilation, grouped Conv, and depth_multiplier > 1.
                let expected_dim = if depthwise { 3 } else { 0 };
                let w_quant = t.per_channel_quant(o as usize, expected_dim)?;
                let (b_i32, b_scales) = self.read_pc_bias(bias_id, o as usize, first, &w_quant)?;
                let si = f64::from(in_range.quant()?.scale);

                if depthwise {
                    let k = (kh * kw) as usize;
                    let raw = t.bytes(k * o as usize)?;
                    let mut by_out = vec![0u8; o as usize * k];
                    for p in 0..k {
                        for c in 0..o as usize {
                            by_out[c * k + p] = raw[p * o as usize + c];
                        }
                    }
                    let (kh_e, kw_e, w_dil) = dilate_weights(
                        &by_out,
                        o as usize,
                        kh as usize,
                        kw as usize,
                        1,
                        dilation_h as usize,
                        dilation_w as usize,
                        &w_quant,
                    )?;
                    let k_e = kh_e * kw_e;
                    if !is_depth_mult {
                        let buckets =
                            bucket_per_channel(o as usize, &w_dil, k_e, &w_quant, &b_i32, &b_scales, si, true)?;
                        self.emit_pc_depthwise(
                            &format!("t{out}"),
                            &from,
                            in_dims,
                            kh_e,
                            kw_e,
                            stride_h,
                            stride_w,
                            &pad,
                            oh,
                            ow,
                            d as usize,
                            buckets,
                            range,
                        )?;
                    } else {
                        let mult = (o / d) as usize;
                        let du = d as usize;
                        let mut m_names = Vec::with_capacity(mult);
                        for m in 0..mult {
                            let mut sub_w = vec![0u8; du * k_e];
                            let mut sub_q = Vec::with_capacity(du);
                            let mut sub_b = Vec::with_capacity(du);
                            let mut sub_bs = Vec::with_capacity(du);
                            for ic in 0..du {
                                let oc = ic * mult + m;
                                sub_w[ic * k_e..(ic + 1) * k_e].copy_from_slice(&w_dil[oc * k_e..(oc + 1) * k_e]);
                                sub_q.push(w_quant[oc]);
                                sub_b.push(b_i32[oc]);
                                sub_bs.push(b_scales[oc]);
                            }
                            let buckets =
                                bucket_per_channel(du, &sub_w, k_e, &sub_q, &sub_b, &sub_bs, si, true)?;
                            let mname = self.fresh("dwm");
                            self.emit_pc_depthwise(
                                &mname,
                                &from,
                                in_dims,
                                kh_e,
                                kw_e,
                                stride_h,
                                stride_w,
                                &pad,
                                oh,
                                ow,
                                du,
                                buckets,
                                range,
                            )?;
                            m_names.push(mname);
                        }
                        let cname = self.fresh("dwmc");
                        writeln!(self.out.text, "concat name={cname} from={}", m_names.join(",")).unwrap();
                        self.push_size((oh, ow, o));
                        let mut interleave = Vec::with_capacity(o as usize);
                        for ic in 0..du {
                            for m in 0..mult {
                                interleave.push((m * du + ic) as u32);
                            }
                        }
                        writeln!(
                            self.out.text,
                            "select name=t{out} from={cname} channels={}",
                            join_u32(&interleave)
                        )
                        .unwrap();
                        self.push_size((oh, ow, o));
                    }
                    self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
                } else {
                    let in_g = last as usize;
                    let groups = (d / last) as usize;
                    let o_g = (o as usize) / groups;
                    let pts_g = kh as usize * kw as usize * in_g;
                    let raw = t.bytes(o as usize * pts_g)?;
                    let (kh_e, kw_e, w_dil) = dilate_weights(
                        &raw,
                        o as usize,
                        kh as usize,
                        kw as usize,
                        in_g,
                        dilation_h as usize,
                        dilation_w as usize,
                        &w_quant,
                    )?;
                    let pts_e = kh_e * kw_e * in_g;
                    if groups == 1 {
                        let buckets = bucket_per_channel(
                            o as usize, &w_dil, pts_e, &w_quant, &b_i32, &b_scales, si, false,
                        )?;
                        self.emit_pc_conv(
                            &format!("t{out}"),
                            &from,
                            kh_e,
                            kw_e,
                            stride_h,
                            stride_w,
                            &pad,
                            oh,
                            ow,
                            o as usize,
                            buckets,
                            range,
                        )?;
                    } else {
                        let mut g_names = Vec::with_capacity(groups);
                        for g in 0..groups {
                            let sname = self.fresh("grps");
                            let chs: Vec<u32> = ((g * in_g) as u32..((g + 1) * in_g) as u32).collect();
                            writeln!(self.out.text, "select name={sname} from={from} channels={}", join_u32(&chs))
                                .unwrap();
                            self.push_size((in_dims.0, in_dims.1, in_g as i32));
                            let oc0 = g * o_g;
                            let oc1 = oc0 + o_g;
                            let buckets = bucket_per_channel(
                                o_g,
                                &w_dil[oc0 * pts_e..oc1 * pts_e],
                                pts_e,
                                &w_quant[oc0..oc1],
                                &b_i32[oc0..oc1],
                                &b_scales[oc0..oc1],
                                si,
                                false,
                            )?;
                            let gname = self.fresh("grpc");
                            self.emit_pc_conv(
                                &gname,
                                &sname,
                                kh_e,
                                kw_e,
                                stride_h,
                                stride_w,
                                &pad,
                                oh,
                                ow,
                                o_g,
                                buckets,
                                range,
                            )?;
                            g_names.push(gname);
                        }
                        writeln!(self.out.text, "concat name=t{out} from={}", g_names.join(",")).unwrap();
                        self.push_size((oh, ow, o));
                    }
                    self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
                }
            }
            // FULLY_CONNECTED (9) -> lowered to Conv (1x1 or HxW valid), per-tensor or per-channel
            9 => {
                if options.map_or(Ok(0), |o| o.byte(1))? != 0 {
                    fail!("fully connected weights format is not supported");
                }
                if options.map_or(Ok(0), |o| o.byte(3))? != 0 {
                    fail!("fully connected asymmetric_quantize_inputs is not supported");
                }
                if !(2..=3).contains(&inputs.len()) {
                    fail!("fully connected expects 2 or 3 inputs");
                }
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let (h, w, d) = self.shapes[&first].dims();
                if h * w > 315 {
                    fail!("fully connected input spatial size {h}x{w} exceeds 315");
                }
                let weights_t = self.tensor(inputs[1])?;
                let [o, in_dim] = weights_t.shape[..] else {
                    fail!("fully connected weights must be 2D, got {:?}", weights_t.shape);
                };
                let Some(expected_in) = h.checked_mul(w).and_then(|hw| hw.checked_mul(d)) else {
                    fail!("fully connected input size overflow");
                };
                if !(1..=MAX_SIDE).contains(&o) || in_dim != expected_in {
                    fail!("fully connected weights shape {:?} does not match input {h}x{w}x{d}", weights_t.shape);
                }
                let out_shape = &self.tensor(out)?.shape[..];
                if !matches!(out_shape, [1, co] | [1, 1, 1, co] | [co] if *co == o) {
                    fail!("fully connected output shape {out_shape:?} does not match {o} outputs");
                }
                let points = expected_in as usize;
                let bytes = weights_t.bytes(points * o as usize)?;
                let range = activated(made(self)?, activation(0)?)?;
                let from = self.name(first)?.to_string();

                if !weights_t.is_per_channel() {
                    let data: Vec<u8> = (0..points).flat_map(|p| bytes[p..].iter().step_by(points).copied()).collect();
                    let weight_range = weights_t.range()?;
                    let (bias, form) =
                        self.bias_args(inputs.get(2).copied(), o, first, in_range, weights_t, weight_range)?;
                    writeln!(
                        self.out.text,
                        "conv name=t{out} from={from} kernel={h},{w} stride=1,1 padding=valid channels={o} \
                         weights=w{out} bias=b{out} {form} weight_range={} out_range={}",
                        write_range(weight_range),
                        write_range(range),
                    )
                    .unwrap();
                    self.out.files.push((format!("w{out}"), data));
                    self.out.files.push((format!("b{out}"), bias));
                    self.sync_sizes((1, 1, o));
                } else {
                    let w_quant = weights_t.per_channel_quant(o as usize, 0)?;
                    let (b_i32, b_scales) = self.read_pc_bias(inputs.get(2).copied(), o as usize, first, &w_quant)?;
                    let si = f64::from(in_range.quant()?.scale);
                    let buckets =
                        bucket_per_channel(o as usize, &bytes, points, &w_quant, &b_i32, &b_scales, si, false)?;
                    self.emit_pc_conv(
                        &format!("t{out}"),
                        &from,
                        h as usize,
                        w as usize,
                        1,
                        1,
                        "valid",
                        1,
                        1,
                        o as usize,
                        buckets,
                        range,
                    )?;
                }
                self.record(out, format!("t{out}"), range, ShapeKind::Image(1, 1, o))
            }
            // AVERAGE_POOL_2D (1), MAX_POOL_2D (17)
            1 | 17 => {
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                self.shapes[&first].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                let act = activation(5)?;
                let target = activated(made(self)?, act)?;
                let pad = match fused_pad {
                    Some(p) => format!("{},{},{},{}", p.top, p.bottom, p.left, p.right),
                    None => padding_str(pad_byte()?)?,
                };
                let from = self.name(first)?.to_string();
                let kind_name = if code == 1 { "avgpool" } else { "maxpool" };
                if same(in_range, target) {
                    writeln!(
                        self.out.text,
                        "{kind_name} name=t{out} from={from} kernel={},{} stride={},{} padding={pad}",
                        option(4, 0)?,
                        option(3, 0)?,
                        option(2, 0)?,
                        option(1, 0)?,
                    )
                    .unwrap();
                    self.sync_sizes((oh, ow, o));
                    self.record(out, format!("t{out}"), in_range, ShapeKind::Image(oh, ow, o))
                } else {
                    writeln!(
                        self.out.text,
                        "{kind_name} name=p{out} from={from} kernel={},{} stride={},{} padding={pad}",
                        option(4, 0)?,
                        option(3, 0)?,
                        option(2, 0)?,
                        option(1, 0)?,
                    )
                    .unwrap();
                    writeln!(self.out.text, "copy name=t{out} from=p{out} out_range={}", write_range(target)).unwrap();
                    self.sync_sizes((oh, ow, o));
                    self.record(out, format!("t{out}"), target, ShapeKind::Image(oh, ow, o))
                }
            }
            // MEAN (40): spatial global average pooling over axes [1, 2]
            40 => {
                if inputs.len() != 2 {
                    fail!("MEAN expects 2 inputs");
                }
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let (h, w, d) = self.shapes[&first].image()?;
                let axes = self.tensor(inputs[1])?.i32s()?;
                if axes != [1, 2] && axes != [2, 1] {
                    fail!("only spatial MEAN over axes [1, 2] is supported, got {axes:?}");
                }
                let out_shape = &self.tensor(out)?.shape[..];
                if !matches!(out_shape, [1, 1, 1, c] | [1, c] if *c == d) {
                    fail!("MEAN output shape {out_shape:?} does not match {d} channels");
                }
                let target = made(self)?;
                let from = self.name(first)?.to_string();
                if same(in_range, target) {
                    writeln!(self.out.text, "avgpool name=t{out} from={from} kernel={h},{w} stride=1,1 padding=valid")
                        .unwrap();
                    self.sync_sizes((1, 1, d));
                    self.record(out, format!("t{out}"), in_range, ShapeKind::Image(1, 1, d))
                } else {
                    writeln!(self.out.text, "avgpool name=m{out} from={from} kernel={h},{w} stride=1,1 padding=valid")
                        .unwrap();
                    writeln!(self.out.text, "copy name=t{out} from=m{out} out_range={}", write_range(target)).unwrap();
                    self.sync_sizes((1, 1, d));
                    self.record(out, format!("t{out}"), target, ShapeKind::Image(1, 1, d))
                }
            }
            // ADD (0): two computed tensors, or computed tensor + constant scalar/per-channel bias
            0 => {
                if inputs.len() != 2 {
                    fail!("{} inputs", inputs.len());
                }
                let range = activated(made(self)?, activation(0)?)?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                let (a, b) = (inputs[0], inputs[1]);
                match (self.ranges.contains_key(&a), self.ranges.contains_key(&b)) {
                    (true, true) => {
                        self.shapes[&a].image()?;
                        self.shapes[&b].image()?;
                        let from = format!("{},{}", self.name(a)?, self.name(b)?);
                        writeln!(self.out.text, "add name=t{out} from={from} out_range={}", write_range(range)).unwrap();
                        self.sync_sizes((oh, ow, o));
                        self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
                    }
                    (true, false) | (false, true) => {
                        let (src, cst) = if self.ranges.contains_key(&a) { (a, b) } else { (b, a) };
                        let (h, w, d) = self.shapes[&src].image()?;
                        if (h, w, d) != (oh, ow, o) {
                            fail!("ADD with constant cannot change image shape");
                        }
                        let ct = self.tensor(cst)?;
                        let cq = ct.range()?.quant()?;
                        let cbytes = ct.broadcast_bytes(d)?;
                        let bias: Vec<u8> = cbytes
                            .iter()
                            .flat_map(|&v| ((i32::from(v) - cq.zero) as f32 * cq.scale).to_le_bytes())
                            .collect();
                        let weights = vec![1u8; d as usize];
                        let from = self.name(src)?.to_string();
                        writeln!(
                            self.out.text,
                            "depthwise name=t{out} from={from} kernel=1,1 stride=1,1 padding=valid \
                             weights=w{out} bias=b{out} weight_range=0,255 out_range={}",
                            write_range(range),
                        )
                        .unwrap();
                        self.out.files.push((format!("w{out}"), weights));
                        self.out.files.push((format!("b{out}"), bias));
                        self.sync_sizes((oh, ow, o));
                        self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
                    }
                    (false, false) => fail!("it reads a constant or a tensor that is made later"),
                }
            }
            // SUB (41): dynamic SUB(A, B) -> exact 1x1 Depthwise negate(B) + Add(A, -B);
            // constant SUB(x, c) / SUB(c, x) -> exact 1x1 Depthwise.
            41 => {
                if inputs.len() != 2 {
                    fail!("{} inputs", inputs.len());
                }
                let range = activated(made(self)?, activation(0)?)?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                let (a, b) = (inputs[0], inputs[1]);
                match (self.ranges.contains_key(&a), self.ranges.contains_key(&b)) {
                    (true, true) => {
                        let da = self.shapes[&a].image()?;
                        let db = self.shapes[&b].image()?;
                        if da != (oh, ow, o) || db != (oh, ow, o) {
                            fail!("dynamic SUB inputs must match output image shape");
                        }
                        let rb = self.ranges[&b];
                        let neg_range = Range { min: -rb.max, max: -rb.min };
                        let neg_name = self.fresh("neg");
                        let wf = self.fresh("w");
                        let bf = self.fresh("b");
                        let b_name = self.name(b)?.to_string();
                        let a_name = self.name(a)?.to_string();
                        writeln!(
                            self.out.text,
                            "depthwise name={neg_name} from={b_name} kernel=1,1 stride=1,1 padding=valid \
                             weights={wf} bias={bf} bias_raw=1 weight_range=-128,127 out_range={}",
                            write_range(neg_range),
                        )
                        .unwrap();
                        self.out.files.push((wf, vec![127u8; o as usize]));
                        self.out.files.push((bf, vec![0u8; 4 * o as usize]));
                        self.push_size((oh, ow, o));
                        writeln!(
                            self.out.text,
                            "add name=t{out} from={a_name},{neg_name} out_range={}",
                            write_range(range),
                        )
                        .unwrap();
                        self.push_size((oh, ow, o));
                        self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
                    }
                    (true, false) => {
                        let (h, w, d) = self.shapes[&a].image()?;
                        if (h, w, d) != (oh, ow, o) {
                            fail!("SUB with constant cannot change image shape");
                        }
                        let ct = self.tensor(b)?;
                        let cq = ct.range()?.quant()?;
                        let cbytes = ct.broadcast_bytes(d)?;
                        let bias: Vec<u8> = cbytes
                            .iter()
                            .flat_map(|&v| (-((i32::from(v) - cq.zero) as f32 * cq.scale)).to_le_bytes())
                            .collect();
                        let wf = self.fresh("w");
                        let bf = self.fresh("b");
                        let from = self.name(a)?.to_string();
                        writeln!(
                            self.out.text,
                            "depthwise name=t{out} from={from} kernel=1,1 stride=1,1 padding=valid \
                             weights={wf} bias={bf} weight_range=0,255 out_range={}",
                            write_range(range),
                        )
                        .unwrap();
                        self.out.files.push((wf, vec![1u8; d as usize]));
                        self.out.files.push((bf, bias));
                        self.push_size((oh, ow, o));
                        self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
                    }
                    (false, true) => {
                        let (h, w, d) = self.shapes[&b].image()?;
                        if (h, w, d) != (oh, ow, o) {
                            fail!("SUB with constant cannot change image shape");
                        }
                        let ct = self.tensor(a)?;
                        let cq = ct.range()?.quant()?;
                        let cbytes = ct.broadcast_bytes(d)?;
                        let bias: Vec<u8> = cbytes
                            .iter()
                            .flat_map(|&v| ((i32::from(v) - cq.zero) as f32 * cq.scale).to_le_bytes())
                            .collect();
                        let wf = self.fresh("w");
                        let bf = self.fresh("b");
                        let from = self.name(b)?.to_string();
                        writeln!(
                            self.out.text,
                            "depthwise name=t{out} from={from} kernel=1,1 stride=1,1 padding=valid \
                             weights={wf} bias={bf} weight_range=-128,127 out_range={}",
                            write_range(range),
                        )
                        .unwrap();
                        self.out.files.push((wf, vec![127u8; d as usize]));
                        self.out.files.push((bf, bias));
                        self.push_size((oh, ow, o));
                        self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
                    }
                    (false, false) => fail!("it reads a constant or a tensor that is made later"),
                }
            }
            // MUL (18): computed tensor * constant scalar/per-channel tensor -> 1x1 Depthwise
            18 => {
                if inputs.len() != 2 {
                    fail!("{} inputs", inputs.len());
                }
                let (a, b) = (inputs[0], inputs[1]);
                let (src, cst) = match (self.ranges.contains_key(&a), self.ranges.contains_key(&b)) {
                    (true, false) => (a, b),
                    (false, true) => (b, a),
                    (true, true) => fail!("elementwise MUL of two dynamic tensors is not supported"),
                    (false, false) => fail!("it reads a constant or a tensor that is made later"),
                };
                let (h, w, d) = self.shapes[&src].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                if (h, w, d) != (oh, ow, o) {
                    fail!("MUL with constant cannot change image shape");
                }
                let ct = self.tensor(cst)?;
                let weight_range = ct.range()?;
                let weights = ct.broadcast_bytes(d)?;
                let bias = vec![0u8; 4 * d as usize];
                let range = activated(made(self)?, activation(0)?)?;
                let from = self.name(src)?.to_string();
                writeln!(
                    self.out.text,
                    "depthwise name=t{out} from={from} kernel=1,1 stride=1,1 padding=valid \
                     weights=w{out} bias=b{out} bias_raw=1 weight_range={} out_range={}",
                    write_range(weight_range),
                    write_range(range),
                )
                .unwrap();
                self.out.files.push((format!("w{out}"), weights));
                self.out.files.push((format!("b{out}"), bias));
                self.sync_sizes((oh, ow, o));
                self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
            }
            // CONCATENATION (2)
            2 => {
                if inputs.is_empty() {
                    fail!("0 inputs");
                }
                let Some(ranges) =
                    inputs.iter().map(|i| self.ranges.get(i).copied()).collect::<Option<Vec<_>>>()
                else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                for &i in &inputs {
                    self.shapes[&i].image()?;
                }
                let rank = self.tensor(out)?.shape.len() as i32;
                if rank != 4 || !matches!(option(0, 0)?, 3 | -1) {
                    fail!("only a concat of images in depth is supported");
                }
                let (oh, ow, o) = self.tensor(out)?.image()?;
                let range = activated(made(self)?, activation(1)?)?;
                let mut joint = ranges[0];
                for r in &ranges {
                    joint = Range { min: joint.min.min(r.min), max: joint.max.max(r.max) };
                }
                let from: Vec<&str> = inputs.iter().map(|i| self.name(*i)).collect::<Result<_>>()?;
                let from = from.join(",");
                let final_range = if same(joint, range) {
                    writeln!(self.out.text, "concat name=t{out} from={from}").unwrap();
                    joint
                } else {
                    writeln!(self.out.text, "concat name=c{out} from={from}").unwrap();
                    writeln!(self.out.text, "copy name=t{out} from=c{out} out_range={}", write_range(range)).unwrap();
                    range
                };
                self.sync_sizes((oh, ow, o));
                self.record(out, format!("t{out}"), final_range, ShapeKind::Image(oh, ow, o))
            }
            // SLICE (42): channel slice -> Select
            42 => {
                if inputs.len() != 3 {
                    fail!("SLICE expects 3 inputs");
                }
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let (h, w, d) = self.shapes[&first].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                let begin = self.tensor(inputs[1])?.i32s()?;
                let size = self.tensor(inputs[2])?.i32s()?;
                if begin.len() != 4 || size.len() != 4 {
                    fail!("only 4D SLICE is supported");
                }
                let s_len = |b: i32, sz: i32, dim: i32| if sz == -1 { dim - b } else { sz };
                if begin[0] != 0
                    || begin[1] != 0
                    || begin[2] != 0
                    || s_len(begin[0], size[0], 1) != 1
                    || s_len(begin[1], size[1], h) != h
                    || s_len(begin[2], size[2], w) != w
                {
                    fail!("only channel-axis SLICE is supported");
                }
                let c0 = begin[3];
                let cl = s_len(c0, size[3], d);
                if c0 < 0 || cl <= 0 || c0 + cl > d || (oh, ow, o) != (h, w, cl) {
                    fail!("bad SLICE channel range {c0}..+({cl}) for {d} channels");
                }
                let chs: Vec<u32> = (c0 as u32..(c0 + cl) as u32).collect();
                let target = made(self)?;
                let from = self.name(first)?.to_string();
                if same(in_range, target) {
                    writeln!(self.out.text, "select name=t{out} from={from} channels={}", join_u32(&chs)).unwrap();
                    self.push_size((oh, ow, o));
                    self.record(out, format!("t{out}"), in_range, ShapeKind::Image(oh, ow, o))
                } else {
                    let sname = self.fresh("slc");
                    writeln!(self.out.text, "select name={sname} from={from} channels={}", join_u32(&chs)).unwrap();
                    self.push_size((oh, ow, o));
                    writeln!(self.out.text, "copy name=t{out} from={sname} out_range={}", write_range(target)).unwrap();
                    self.push_size((oh, ow, o));
                    self.record(out, format!("t{out}"), target, ShapeKind::Image(oh, ow, o))
                }
            }
            // STRIDED_SLICE (45): channel slice -> Select, spatial stride from (0,0) -> 1x1 MaxPool
            45 => {
                if inputs.len() != 4 {
                    fail!("STRIDED_SLICE expects 4 inputs");
                }
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let (h, w, d) = self.shapes[&first].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                let begin_mask = option(0, 0)?;
                let end_mask = option(1, 0)?;
                let ellipsis_mask = option(2, 0)?;
                let new_axis_mask = option(3, 0)?;
                let shrink_axis_mask = option(4, 0)?;
                if ellipsis_mask != 0 || new_axis_mask != 0 || shrink_axis_mask != 0 {
                    fail!("STRIDED_SLICE ellipsis/new_axis/shrink masks are not supported");
                }
                let begin = self.tensor(inputs[1])?.i32s()?;
                let end = self.tensor(inputs[2])?.i32s()?;
                let strides = self.tensor(inputs[3])?.i32s()?;
                if begin.len() != 4 || end.len() != 4 || strides.len() != 4 {
                    fail!("only 4D STRIDED_SLICE is supported");
                }
                let dims = [1, h, w, d];
                let mut starts = [0i32; 4];
                let mut stops = [0i32; 4];
                for k in 0..4 {
                    if strides[k] <= 0 {
                        fail!("STRIDED_SLICE requires positive strides");
                    }
                    let mut st = if (begin_mask & (1 << k)) != 0 { 0 } else { begin[k] };
                    let mut en = if (end_mask & (1 << k)) != 0 { dims[k] } else { end[k] };
                    if st < 0 {
                        st += dims[k];
                    }
                    if en < 0 {
                        en += dims[k];
                    }
                    starts[k] = st.clamp(0, dims[k]);
                    stops[k] = en.clamp(0, dims[k]);
                }
                if starts[0] != 0 || stops[0] != 1 || starts[1] != 0 || starts[2] != 0 {
                    fail!("STRIDED_SLICE spatial crop with non-zero start is not supported");
                }
                let (sh, sw) = (strides[1], strides[2]);
                let expected_oh = if stops[1] > 0 { (stops[1] - 1) / sh + 1 } else { 0 };
                let expected_ow = if stops[2] > 0 { (stops[2] - 1) / sw + 1 } else { 0 };
                let chs: Vec<u32> = (starts[3]..stops[3]).step_by(strides[3] as usize).map(|c| c as u32).collect();
                if (expected_oh, expected_ow, chs.len() as i32) != (oh, ow, o) || stops[1] != h || stops[2] != w {
                    fail!("STRIDED_SLICE partial spatial stop is not supported");
                }
                let target = made(self)?;
                let mut cur_name = self.name(first)?.to_string();
                let mut emitted = false;
                if sh > 1 || sw > 1 {
                    let pname = if chs.len() as i32 == d && strides[3] == 1 && starts[3] == 0 && same(in_range, target) {
                        format!("t{out}")
                    } else {
                        self.fresh("ssl_p")
                    };
                    writeln!(
                        self.out.text,
                        "maxpool name={pname} from={cur_name} kernel=1,1 stride={sh},{sw} padding=valid"
                    )
                    .unwrap();
                    self.push_size((oh, ow, d));
                    cur_name = pname;
                    emitted = true;
                }
                if !(chs.len() as i32 == d && strides[3] == 1 && starts[3] == 0) {
                    let sname = if same(in_range, target) { format!("t{out}") } else { self.fresh("ssl_c") };
                    writeln!(self.out.text, "select name={sname} from={cur_name} channels={}", join_u32(&chs)).unwrap();
                    self.push_size((oh, ow, o));
                    cur_name = sname;
                    emitted = true;
                }
                let final_range = if !same(in_range, target) || !emitted {
                    writeln!(self.out.text, "copy name=t{out} from={cur_name} out_range={}", write_range(target)).unwrap();
                    self.push_size((oh, ow, o));
                    cur_name = format!("t{out}");
                    target
                } else {
                    in_range
                };
                self.record(out, cur_name, final_range, ShapeKind::Image(oh, ow, o))
            }
            // RELU (19), RELU_N1_TO_1 (20), RELU6 (21)
            19 | 20 | 21 => {
                if !self.ranges.contains_key(&first) {
                    fail!("it reads a constant or a tensor that is made later");
                }
                self.shapes[&first].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                let act = match code {
                    19 => 1,
                    20 => 2,
                    _ => 3,
                };
                let range = activated(made(self)?, act)?;
                let from = self.name(first)?.to_string();
                writeln!(self.out.text, "copy name=t{out} from={from} out_range={}", write_range(range)).unwrap();
                self.sync_sizes((oh, ow, o));
                self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
            }
            // LEAKY_RELU (98) and PRELU (54): exact piecewise linear on NPU
            98 | 54 => {
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let dims @ (_, _, d) = self.shapes[&first].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                if (oh, ow, o) != dims {
                    fail!("LEAKY_RELU/PRELU cannot change image shape");
                }
                let target = made(self)?;
                let from = self.name(first)?.to_string();
                if code == 98 {
                    let alpha = options.map_or(Ok(0.01f32), |o| o.float(0, 0.01))?;
                    if !alpha.is_finite() {
                        fail!("bad LEAKY_RELU alpha {alpha}");
                    }
                    if in_range.min >= 0.0 {
                        writeln!(self.out.text, "copy name=t{out} from={from} out_range={}", write_range(target))
                            .unwrap();
                        self.push_size(dims);
                    } else if in_range.max <= 0.0 {
                        self.emit_dw_ramp(&format!("t{out}"), &from, dims, f64::from(alpha), 0.0, target)?;
                    } else if alpha == 0.0 {
                        let r = activated(target, 1)?;
                        writeln!(self.out.text, "copy name=t{out} from={from} out_range={}", write_range(r)).unwrap();
                        self.push_size(dims);
                        return self.record(out, format!("t{out}"), r, ShapeKind::Image(oh, ow, o));
                    } else {
                        let pos_name = self.fresh("lrp");
                        let neg_name = self.fresh("lrn");
                        let pos_range = Range { min: 0.0, max: in_range.max };
                        let neg_end = alpha * in_range.min;
                        let neg_range = if neg_end < 0.0 {
                            Range { min: neg_end, max: 0.0 }
                        } else {
                            Range { min: 0.0, max: neg_end.max(1e-6) }
                        };
                        writeln!(
                            self.out.text,
                            "copy name={pos_name} from={from} out_range={}",
                            write_range(pos_range)
                        )
                        .unwrap();
                        self.push_size(dims);
                        self.emit_dw_ramp(&neg_name, &from, dims, f64::from(alpha), 0.0, neg_range)?;
                        writeln!(
                            self.out.text,
                            "add name=t{out} from={pos_name},{neg_name} out_range={}",
                            write_range(target)
                        )
                        .unwrap();
                        self.push_size(dims);
                    }
                } else {
                    if inputs.len() != 2 {
                        fail!("PRELU expects 2 inputs");
                    }
                    let at = self.tensor(inputs[1])?;
                    let a_range = at.range()?;
                    let aq = a_range.quant()?;
                    let abytes = at.broadcast_bytes(d)?;
                    let mut min_neg = 0.0f32;
                    let mut max_neg = 0.0f32;
                    for &v in &abytes {
                        let al = (i32::from(v) - aq.zero) as f32 * aq.scale;
                        let end = al * in_range.min.min(0.0);
                        min_neg = min_neg.min(end);
                        max_neg = max_neg.max(end);
                    }
                    let pos_name = self.fresh("prp");
                    let neg_name = self.fresh("prn");
                    let neg_clip = self.fresh("prc");
                    let pos_range = Range { min: 0.0, max: in_range.max.max(1e-6) };
                    let in_neg_range = Range { min: in_range.min.min(-1e-6), max: 0.0 };
                    let out_neg_range = Range { min: min_neg.min(-1e-6), max: max_neg.max(0.0) };
                    writeln!(
                        self.out.text,
                        "copy name={pos_name} from={from} out_range={}",
                        write_range(pos_range)
                    )
                    .unwrap();
                    self.push_size(dims);
                    writeln!(
                        self.out.text,
                        "copy name={neg_clip} from={from} out_range={}",
                        write_range(in_neg_range)
                    )
                    .unwrap();
                    self.push_size(dims);
                    let wf = self.fresh("w");
                    let bf = self.fresh("b");
                    writeln!(
                        self.out.text,
                        "depthwise name={neg_name} from={neg_clip} kernel=1,1 stride=1,1 padding=valid \
                         weights={wf} bias={bf} bias_raw=1 weight_range={} out_range={}",
                        write_range(a_range),
                        write_range(out_neg_range),
                    )
                    .unwrap();
                    self.out.files.push((wf, abytes));
                    self.out.files.push((bf, vec![0u8; 4 * d as usize]));
                    self.push_size(dims);
                    writeln!(
                        self.out.text,
                        "add name=t{out} from={pos_name},{neg_name} out_range={}",
                        write_range(target)
                    )
                    .unwrap();
                    self.push_size(dims);
                }
                self.record(out, format!("t{out}"), target, ShapeKind::Image(oh, ow, o))
            }
            // LOGISTIC (14) and TANH (28): 4-ramp symmetric PWL on NPU
            14 | 28 => {
                if !self.ranges.contains_key(&first) {
                    fail!("it reads a constant or a tensor that is made later");
                }
                let dims = self.shapes[&first].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                if (oh, ow, o) != dims {
                    fail!("LOGISTIC/TANH cannot change image shape");
                }
                let target = made(self)?;
                let from = self.name(first)?.to_string();
                let ramps: [(f64, f64); 4] = if code == 14 {
                    [(0.100461, 1.05), (0.088315, 2.25), (0.042989, 3.75), (0.005259, 5.80)]
                } else {
                    [(0.401843, 0.525), (0.353260, 1.125), (0.171866, 1.875), (0.021127, 2.90)]
                };
                let mut terms = Vec::with_capacity(4);
                let mut sum_half = 0.0f64;
                for &(a, t) in &ramps {
                    let half = a * t;
                    sum_half += half;
                    let r = Range { min: -(half as f32), max: half as f32 };
                    let rname = self.fresh("pwl");
                    self.emit_dw_ramp(&rname, &from, dims, a, 0.0, r)?;
                    terms.push((rname, r));
                }
                if code == 28 {
                    self.emit_add_tree(terms, &format!("t{out}"), target, dims)?;
                } else {
                    let sname = self.fresh("sigsum");
                    let srange = Range { min: -(sum_half as f32), max: sum_half as f32 };
                    self.emit_add_tree(terms, &sname, srange, dims)?;
                    self.emit_dw_ramp(&format!("t{out}"), &sname, dims, 1.0, 0.5, target)?;
                }
                self.record(out, format!("t{out}"), target, ShapeKind::Image(oh, ow, o))
            }
            // HARD_SWISH (117): 5-ramp exact-knot PWL on NPU
            117 => {
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let dims = self.shapes[&first].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                if (oh, ow, o) != dims {
                    fail!("HARD_SWISH cannot change image shape");
                }
                let target = made(self)?;
                let from = self.name(first)?.to_string();
                let tail_max = (f64::from(in_range.max) - 1.0).max(1.0);
                let pieces: [(f64, f64, f64, f64); 5] = [
                    (-1.0 / 3.0, -1.0, -1.0 / 3.0, 0.0),
                    (1.0 / 3.0, 1.0 / 3.0, 0.0, 1.0 / 3.0),
                    (2.0 / 3.0, 0.0, 0.0, 2.0 / 3.0),
                    (1.0, -1.0, 0.0, tail_max),
                    (1.0 / 3.0, -2.0 / 3.0, 0.0, 1.0 / 3.0),
                ];
                let mut terms = Vec::with_capacity(5);
                for &(slope, bias, rmin, rmax) in &pieces {
                    let r = Range { min: rmin as f32, max: rmax as f32 };
                    let rname = self.fresh("hsw");
                    self.emit_dw_ramp(&rname, &from, dims, slope, bias, r)?;
                    terms.push((rname, r));
                }
                self.emit_add_tree(terms, &format!("t{out}"), target, dims)?;
                self.record(out, format!("t{out}"), target, ShapeKind::Image(oh, ow, o))
            }
            // QUANTIZE (114): 8-bit requantize -> copy with out_range (or alias if identical)
            114 => {
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let shape = self.shapes[&first];
                let target = made(self)?;
                if same(in_range, target) {
                    let name = self.name(first)?.to_string();
                    self.record(out, name, in_range, shape)
                } else {
                    let (h, w, d) = shape.image()?;
                    let from = self.name(first)?.to_string();
                    writeln!(self.out.text, "copy name=t{out} from={from} out_range={}", write_range(target)).unwrap();
                    self.sync_sizes((h, w, d));
                    self.record(out, format!("t{out}"), target, ShapeKind::Image(h, w, d))
                }
            }
            // RESHAPE (22), SQUEEZE (43): alias tensor without changing bytes
            22 | 43 => {
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                if self.tensor(first)?.count()? != self.tensor(out)?.count()? {
                    fail!("a reshape that changes the number of values");
                }
                let (h, w, d) = self.shapes[&first].dims();
                let out_shape = &self.tensor(out)?.shape[..];
                let next_shape = match out_shape {
                    [1, oh, ow, od] if (*oh, *ow, *od) == (h, w, d) => ShapeKind::Image(h, w, d),
                    [1, o] | [o] if h == 1 && w == 1 && *o == d => ShapeKind::Image(1, 1, d),
                    _ => ShapeKind::Flat(h, w, d),
                };
                let name = self.name(first)?.to_string();
                self.record(out, name, in_range, next_shape)
            }
            // SOFTMAX (25): runs on the CPU after the NPU graph
            25 => {
                if !self.ranges.contains_key(&first) {
                    fail!("it reads a constant or a tensor that is made later");
                }
                if self.last_out.is_some() && self.last_out != Some(first) {
                    fail!("softmax must read the last layer");
                }
                self.softmax(out, options)
            }
            _ => fail!("this operation is not supported"),
        }
    }

    fn softmax(&mut self, out: i32, options: Option<Table>) -> Result<()> {
        let beta = match options.map(|o| o.field(0)).transpose()?.flatten() {
            Some(at) => f32::from_le_bytes(options.map_or(Ok([0; 4]), |o| o.file.array(at))?),
            None => 0.0,
        };
        if !(beta.is_finite() && beta > 0.0) || self.out.text.contains("\nsoftmax") {
            fail!("softmax with beta {beta}, or a second one");
        }
        writeln!(self.out.text, "softmax beta={beta}   # on the CPU").unwrap();
        self.ended = Some(out);
        self.last_out = Some(out);
        Ok(())
    }
}
