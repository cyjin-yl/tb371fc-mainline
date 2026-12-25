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
    I64,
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
            4 => Type::I64,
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

    /// Constant scalar axis (i32 or i64).
    fn scalar_axis(&self) -> Result<i32> {
        if !matches!(self.shape[..], [] | [1]) {
            fail!("expected a scalar axis tensor, got shape {:?}", self.shape);
        }
        match self.kind {
            Type::I32 if self.data.len() == 4 => Ok(i32::from_le_bytes(self.data[..4].try_into().unwrap())),
            Type::I64 if self.data.len() == 8 => {
                let v = i64::from_le_bytes(self.data[..8].try_into().unwrap());
                i32::try_from(v).map_err(|_| Error(format!("axis {v} out of range")))
            }
            _ => fail!("expected a constant i32/i64 axis"),
        }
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
    so: f64,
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
        let s_val = (max_abs / 127.0).max(b_floor);
        // Ignore dead/near-zero filters whose scale would underflow the NPU 31-bit output shift.
        let shift_floor = (so / si.max(1e-30)) * 2.0f64.powi(-26);
        eff_s[c] = if s_val < shift_floor { 0.0 } else { s_val };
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

#[derive(Clone)]
struct PendingPad {
    src: i32,
    scale_tensor: i32,
    src_name: Option<String>,
    src_range: Range,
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
            .filter(|l| !l.starts_with("input") && !l.starts_with("softmax") && !l.starts_with("argmax"))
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

    /// Broadcast a 1-wide or 1-high axis to length `target` using exact Copy + Interleave.
    fn emit_broadcast_1d(
        &mut self,
        src: &str,
        dims: (i32, i32, i32),
        target: i32,
        vertical: bool,
    ) -> Result<String> {
        if target == 1 {
            return Ok(src.to_string());
        }
        let mut cache: HashMap<i32, String> = HashMap::new();
        cache.insert(1, src.to_string());
        fn build(
            w: &mut Writer,
            cache: &mut HashMap<i32, String>,
            dims: (i32, i32, i32),
            n: i32,
            vertical: bool,
        ) -> Result<String> {
            if let Some(name) = cache.get(&n) {
                return Ok(name.clone());
            }
            let (h, wid, d) = dims;
            let (parts, stride) = if n % 2 == 0 {
                let a = build(w, cache, dims, n / 2, vertical)?;
                (vec![a.clone(), a], 2)
            } else if n % 3 == 0 {
                let a = build(w, cache, dims, n / 3, vertical)?;
                (vec![a.clone(), a.clone(), a], 3)
            } else {
                let a = build(w, cache, dims, (n + 1) / 2, vertical)?;
                let b = build(w, cache, dims, n / 2, vertical)?;
                (vec![a, b], 2)
            };
            let name = w.fresh("bcast");
            let (sy, sx, oh, ow) = if vertical { (stride, 1, n, wid) } else { (1, stride, h, n) };
            writeln!(
                w.out.text,
                "interleave name={name} from={} stride={sy},{sx} size={oh},{ow}",
                parts.join(","),
            )
            .unwrap();
            w.push_size((oh, ow, d));
            cache.insert(n, name.clone());
            Ok(name)
        }
        build(self, &mut cache, dims, target, vertical)
    }

    /// 1D bilinear upsampling along one axis (`vertical` = H axis, else W axis) for integer factor `s >= 2`.
    #[allow(clippy::too_many_arguments)]
    fn emit_bilinear_1d(
        &mut self,
        src: &str,
        dims: (i32, i32, i32),
        in_range: Range,
        factor: i32,
        vertical: bool,
        align_corners: bool,
        half_pixel: bool,
    ) -> Result<(String, (i32, i32, i32))> {
        let (h, wid, d) = dims;
        let n = if vertical { h } else { wid };
        if factor == 1 {
            return Ok((src.to_string(), dims));
        }
        let make_dims = |new_n: i32| if vertical { (new_n, wid, d) } else { (h, new_n, d) };
        let k_str = if vertical { "2,1" } else { "1,2" };
        let (sy, sx) = if vertical { (factor, 1) } else { (1, factor) };

        if align_corners {
            let mut cur_name = src.to_string();
            let mut cur_n = n;
            let mut rem = factor;
            while rem % 2 == 0 {
                let next_n = 2 * cur_n - 1;
                let mid = self.fresh("bil_m");
                writeln!(
                    self.out.text,
                    "avgpool name={mid} from={cur_name} kernel={k_str} stride=1,1 padding=valid"
                )
                .unwrap();
                self.push_size(make_dims(cur_n - 1));
                let out_name = self.fresh("bil");
                let (oh, ow, _) = make_dims(next_n);
                let (s_y, s_x) = if vertical { (2, 1) } else { (1, 2) };
                writeln!(
                    self.out.text,
                    "interleave name={out_name} from={cur_name},{mid} stride={s_y},{s_x} size={oh},{ow}"
                )
                .unwrap();
                self.push_size((oh, ow, d));
                cur_name = out_name;
                cur_n = next_n;
                rem /= 2;
            }
            if rem > 1 {
                let next_n = rem * (cur_n - 1) + 1;
                let mut phases = Vec::with_capacity(rem as usize);
                phases.push(cur_name.clone());
                let w_range = Range { min: 0.0, max: 255.0 / rem as f32 };
                for p in 1..rem {
                    let pname = self.fresh("bil_p");
                    let wf = self.fresh("w");
                    let bf = self.fresh("b");
                    let mut wdata = Vec::with_capacity(2 * d as usize);
                    wdata.extend(std::iter::repeat_n((rem - p) as u8, d as usize));
                    wdata.extend(std::iter::repeat_n(p as u8, d as usize));
                    writeln!(
                        self.out.text,
                        "depthwise name={pname} from={cur_name} kernel={k_str} stride=1,1 padding=valid                          weights={wf} bias={bf} bias_raw=1 weight_range={} out_range={}",
                        write_range(w_range),
                        write_range(in_range),
                    )
                    .unwrap();
                    self.out.files.push((wf, wdata));
                    self.out.files.push((bf, vec![0u8; 4 * d as usize]));
                    self.push_size(make_dims(cur_n - 1));
                    phases.push(pname);
                }
                let out_name = self.fresh("bil");
                let (oh, ow, _) = make_dims(next_n);
                let (s_y, s_x) = if vertical { (rem, 1) } else { (1, rem) };
                writeln!(
                    self.out.text,
                    "interleave name={out_name} from={} stride={s_y},{s_x} size={oh},{ow}",
                    phases.join(","),
                )
                .unwrap();
                self.push_size((oh, ow, d));
                cur_name = out_name;
                cur_n = next_n;
            }
            return Ok((cur_name, make_dims(cur_n)));
        }

        if !half_pixel {
            let pad_next = if vertical { "0,1,0,0" } else { "0,0,0,1" };
            let mut cur_name = src.to_string();
            let mut cur_n = n;
            let mut rem = factor;
            while rem % 2 == 0 {
                let next_n = 2 * cur_n;
                let mid = self.fresh("bil_m");
                writeln!(
                    self.out.text,
                    "avgpool name={mid} from={cur_name} kernel={k_str} stride=1,1 padding={pad_next}"
                )
                .unwrap();
                self.push_size(make_dims(cur_n));
                let out_name = self.fresh("bil");
                let (oh, ow, _) = make_dims(next_n);
                let (s_y, s_x) = if vertical { (2, 1) } else { (1, 2) };
                writeln!(
                    self.out.text,
                    "interleave name={out_name} from={cur_name},{mid} stride={s_y},{s_x} size={oh},{ow}"
                )
                .unwrap();
                self.push_size((oh, ow, d));
                cur_name = out_name;
                cur_n = next_n;
                rem /= 2;
            }
            if rem > 1 {
                let next_n = rem * cur_n;
                let cur_dims = make_dims(cur_n);
                let y_next = self.fresh("bil_yn");
                writeln!(
                    self.out.text,
                    "avgpool name={y_next} from={cur_name} kernel={k_str} stride=1,1 padding={pad_next}"
                )
                .unwrap();
                self.push_size(cur_dims);
                let mut phases = Vec::with_capacity(rem as usize);
                phases.push(cur_name.clone());
                for p in 1..rem {
                    let alpha = f64::from(p) / f64::from(rem);
                    let w_self = 1.0 - 2.0 * alpha;
                    let w_nbr = 2.0 * alpha;
                    let r_self = if w_self >= 0.0 {
                        Range { min: (f64::from(in_range.min) * w_self) as f32, max: (f64::from(in_range.max) * w_self) as f32 }
                    } else {
                        Range { min: (f64::from(in_range.max) * w_self) as f32, max: (f64::from(in_range.min) * w_self) as f32 }
                    };
                    let r_nbr = Range {
                        min: (f64::from(in_range.min) * w_nbr) as f32,
                        max: (f64::from(in_range.max) * w_nbr) as f32,
                    };
                    let t1 = self.fresh("bil_s");
                    let t2 = self.fresh("bil_n");
                    self.emit_dw_ramp(&t1, &cur_name, cur_dims, w_self, 0.0, r_self)?;
                    self.emit_dw_ramp(&t2, &y_next, cur_dims, w_nbr, 0.0, r_nbr)?;
                    let pname = self.fresh("bil_p");
                    writeln!(
                        self.out.text,
                        "add name={pname} from={t1},{t2} out_range={}",
                        write_range(in_range),
                    )
                    .unwrap();
                    self.push_size(cur_dims);
                    phases.push(pname);
                }
                let out_name = self.fresh("bil");
                let (oh, ow, _) = make_dims(next_n);
                let (s_y, s_x) = if vertical { (rem, 1) } else { (1, rem) };
                writeln!(
                    self.out.text,
                    "interleave name={out_name} from={} stride={s_y},{s_x} size={oh},{ow}",
                    phases.join(","),
                )
                .unwrap();
                self.push_size((oh, ow, d));
                cur_name = out_name;
                cur_n = next_n;
            }
            return Ok((cur_name, make_dims(cur_n)));
        }

        // half_pixel_centers=true, align_corners=false: exact for ANY integer factor s >= 2.
        let pad_prev = if vertical { "1,0,0,0" } else { "0,0,1,0" };
        let pad_next = if vertical { "0,1,0,0" } else { "0,0,0,1" };
        let y_prev = self.fresh("bil_hp_p");
        let y_next = self.fresh("bil_hp_n");
        writeln!(self.out.text, "avgpool name={y_prev} from={src} kernel={k_str} stride=1,1 padding={pad_prev}").unwrap();
        self.push_size(dims);
        writeln!(self.out.text, "avgpool name={y_next} from={src} kernel={k_str} stride=1,1 padding={pad_next}").unwrap();
        self.push_size(dims);
        let mut phases = Vec::with_capacity(factor as usize);
        for p in 0..factor {
            let offset = (f64::from(p) + 0.5) / f64::from(factor) - 0.5;
            if offset.abs() < 1e-9 {
                phases.push(src.to_string());
                continue;
            }
            let (alpha, nbr) = if offset < 0.0 { (-offset, &y_prev) } else { (offset, &y_next) };
            let w_self = 1.0 - 2.0 * alpha;
            let w_nbr = 2.0 * alpha;
            let r_self = Range {
                min: (f64::from(in_range.min) * w_self) as f32,
                max: (f64::from(in_range.max) * w_self) as f32,
            };
            let r_nbr = Range {
                min: (f64::from(in_range.min) * w_nbr) as f32,
                max: (f64::from(in_range.max) * w_nbr) as f32,
            };
            let t1 = self.fresh("bil_hs");
            let t2 = self.fresh("bil_hn");
            self.emit_dw_ramp(&t1, src, dims, w_self, 0.0, r_self)?;
            self.emit_dw_ramp(&t2, nbr, dims, w_nbr, 0.0, r_nbr)?;
            let pname = self.fresh("bil_hp");
            writeln!(
                self.out.text,
                "add name={pname} from={t1},{t2} out_range={}",
                write_range(in_range),
            )
            .unwrap();
            self.push_size(dims);
            phases.push(pname);
        }
        let next_n = factor * n;
        let out_name = self.fresh("bil");
        let (oh, ow, _) = make_dims(next_n);
        writeln!(
            self.out.text,
            "interleave name={out_name} from={} stride={sy},{sx} size={oh},{ow}",
            phases.join(","),
        )
        .unwrap();
        self.push_size((oh, ow, d));
        Ok((out_name, (oh, ow, d)))
    }

    /// Factor a large VALID global average pool `(h, w)` with `h * w > 168` into two steps if possible.
    fn emit_global_avgpool(
        &mut self,
        name: &str,
        from: &str,
        (h, w, d): (i32, i32, i32),
    ) -> Result<()> {
        if h * w <= 168 {
            writeln!(self.out.text, "avgpool name={name} from={from} kernel={h},{w} stride=1,1 padding=valid").unwrap();
            self.push_size((1, 1, d));
            return Ok(());
        }
        let mut best: Option<(i32, i32)> = None;
        for fh in 1..=h {
            if h % fh != 0 {
                continue;
            }
            for fw in 1..=w {
                if w % fw != 0 {
                    continue;
                }
                let (k1, k2) = (fh * fw, (h / fh) * (w / fw));
                if k1 > 1 && k2 > 1 && k1 <= 168 && k2 <= 168 {
                    best = Some((fh, fw));
                    break;
                }
            }
            if best.is_some() {
                break;
            }
        }
        let Some((fh, fw)) = best else {
            fail!("global average pool {h}x{w} exceeds 168 values and cannot be factored");
        };
        let mid = self.fresh("gavg");
        writeln!(
            self.out.text,
            "avgpool name={mid} from={from} kernel={fh},{fw} stride={fh},{fw} padding=valid"
        )
        .unwrap();
        self.push_size((h / fh, w / fw, d));
        writeln!(
            self.out.text,
            "avgpool name={name} from={mid} kernel={},{} stride=1,1 padding=valid",
            h / fh,
            w / fw,
        )
        .unwrap();
        self.push_size((1, 1, d));
        Ok(())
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
        // If input and output quantisation ranges differ, insert a Copy (requantize) to `out_range`
        // before fusion so zero-point padding semantics are preserved exactly.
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
            let out_range = out_t.range()?;
            let out_q = out_range.quant()?;
            if top == 0 && bottom == 0 && left == 0 && right == 0 {
                if same(src_range, out_range) {
                    let name = self.name(first)?.to_string();
                    return self.record(out, name, src_range, ShapeKind::Image(oh, ow, od));
                }
                let from = self.name(first)?.to_string();
                writeln!(self.out.text, "copy name=t{out} from={from} out_range={}", write_range(out_range)).unwrap();
                self.push_size((oh, ow, od));
                return self.record(out, format!("t{out}"), out_range, ShapeKind::Image(oh, ow, od));
            }
            let value = if code == 60 {
                let cv = self.tensor(inputs[2])?;
                if !matches!(cv.kind, Type::U8 | Type::I8) || cv.count()? != 1 {
                    fail!("PADV2 constant value must be a single 8 bit integer");
                }
                let raw = cv.bytes(1)?[0];
                if !cv.quant.is_empty() {
                    let cq = cv.range()?.quant()?;
                    let real = (i32::from(raw) - cq.zero) as f64 * f64::from(cq.scale);
                    let qv = rnd(real / f64::from(out_q.scale)) as i32 + out_q.zero;
                    if !(0..=255).contains(&qv) {
                        fail!("PADV2 constant value {real} does not fit in output quantisation range");
                    }
                    qv as u8
                } else {
                    if cv.kind != out_t.kind {
                        fail!("PADV2 unquantised constant dtype does not match output dtype");
                    }
                    raw
                }
            } else {
                if !(0..=255).contains(&out_q.zero) {
                    fail!("PAD output zero point {} is outside 0..=255", out_q.zero);
                }
                out_q.zero as u8
            };
            let (src_name, eff_range, scale_tensor) = if same(src_range, out_range) {
                (None, src_range, first)
            } else {
                let req = self.fresh("padreq");
                let from = self.name(first)?.to_string();
                writeln!(self.out.text, "copy name={req} from={from} out_range={}", write_range(out_range)).unwrap();
                self.push_size((h, w, d));
                (Some(req), out_range, out)
            };
            if self.ranges.contains_key(&out)
                || self
                    .pending_pad
                    .insert(
                        out,
                        PendingPad {
                            src: first,
                            scale_tensor,
                            src_name,
                            src_range: eff_range,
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
            if let Some(pad) = self.pending_pad.get(&first).cloned() {
                if pad_byte()? != 1 {
                    fail!("PAD can only fuse into a VALID convolution or maxpool");
                }
                if code == 17 {
                    if pad.value != 0 {
                        fail!("maxpool only supports zero-byte padding");
                    }
                } else if i32::from(pad.value) != pad.src_range.quant()?.zero {
                    fail!(
                        "PAD constant byte {} differs from input zero point {}",
                        pad.value,
                        pad.src_range.quant()?.zero
                    );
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
                let in_range = match &fused_pad {
                    Some(p) => p.src_range,
                    None => match self.ranges.get(&first) {
                        Some(&r) => r,
                        None => fail!("it reads a constant or a tensor that is made later"),
                    },
                };
                let scale_first = fused_pad.as_ref().map_or(first, |p| p.scale_tensor);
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
                let pad = match &fused_pad {
                    Some(p) => format!("{},{},{},{}", p.top, p.bottom, p.left, p.right),
                    None => padding_str(pad_byte()?)?,
                };
                let from = match fused_pad.as_ref().and_then(|p| p.src_name.as_deref()) {
                    Some(n) => n.to_string(),
                    None => self.name(first)?.to_string(),
                };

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
                    let (bias, form) = self.bias_args(bias_id, o, scale_first, in_range, t, weight_range)?;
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
                let (b_i32, b_scales) = self.read_pc_bias(bias_id, o as usize, scale_first, &w_quant)?;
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
                            bucket_per_channel(o as usize, &w_dil, k_e, &w_quant, &b_i32, &b_scales, si, f64::from(range.quant()?.scale), true)?;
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
                                bucket_per_channel(du, &sub_w, k_e, &sub_q, &sub_b, &sub_bs, si, f64::from(range.quant()?.scale), true)?;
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
                            o as usize, &w_dil, pts_e, &w_quant, &b_i32, &b_scales, si, f64::from(range.quant()?.scale), false,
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
                                f64::from(range.quant()?.scale),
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
                        bucket_per_channel(o as usize, &bytes, points, &w_quant, &b_i32, &b_scales, si, f64::from(range.quant()?.scale), false)?;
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
                let in_range = match &fused_pad {
                    Some(p) => p.src_range,
                    None => match self.ranges.get(&first) {
                        Some(&r) => r,
                        None => fail!("it reads a constant or a tensor that is made later"),
                    },
                };
                let (ih, iw, id) = self.shapes[&first].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                let act = activation(5)?;
                let target = activated(made(self)?, act)?;
                let (kh, kw, sh, sw) = (option(4, 0)?, option(3, 0)?, option(2, 0)?, option(1, 0)?);
                let pad = match &fused_pad {
                    Some(p) => format!("{},{},{},{}", p.top, p.bottom, p.left, p.right),
                    None => padding_str(pad_byte()?)?,
                };
                let from = match fused_pad.as_ref().and_then(|p| p.src_name.as_deref()) {
                    Some(n) => n.to_string(),
                    None => self.name(first)?.to_string(),
                };
                let kind_name = if code == 1 { "avgpool" } else { "maxpool" };
                let is_large_global_avg = code == 1
                    && fused_pad.is_none()
                    && pad == "valid"
                    && kh == ih
                    && kw == iw
                    && oh == 1
                    && ow == 1
                    && kh * kw > 168;
                if is_large_global_avg {
                    if same(in_range, target) {
                        self.emit_global_avgpool(&format!("t{out}"), &from, (ih, iw, id))?;
                        self.record(out, format!("t{out}"), in_range, ShapeKind::Image(1, 1, o))
                    } else {
                        let mname = format!("p{out}");
                        self.emit_global_avgpool(&mname, &from, (ih, iw, id))?;
                        writeln!(self.out.text, "copy name=t{out} from={mname} out_range={}", write_range(target))
                            .unwrap();
                        self.push_size((1, 1, o));
                        self.record(out, format!("t{out}"), target, ShapeKind::Image(1, 1, o))
                    }
                } else if same(in_range, target) {
                    writeln!(
                        self.out.text,
                        "{kind_name} name=t{out} from={from} kernel={kh},{kw} stride={sh},{sw} padding={pad}",
                    )
                    .unwrap();
                    self.sync_sizes((oh, ow, o));
                    self.record(out, format!("t{out}"), in_range, ShapeKind::Image(oh, ow, o))
                } else {
                    writeln!(
                        self.out.text,
                        "{kind_name} name=p{out} from={from} kernel={kh},{kw} stride={sh},{sw} padding={pad}",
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
                    self.emit_global_avgpool(&format!("t{out}"), &from, (h, w, d))?;
                    self.record(out, format!("t{out}"), in_range, ShapeKind::Image(1, 1, d))
                } else {
                    let mname = format!("m{out}");
                    self.emit_global_avgpool(&mname, &from, (h, w, d))?;
                    writeln!(self.out.text, "copy name=t{out} from={mname} out_range={}", write_range(target)).unwrap();
                    self.push_size((1, 1, d));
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
            // MUL (18): computed * constant -> 1x1 Depthwise; dynamic * dynamic (same shape or 1x1xC SE broadcast) -> quarter-square PWL
            18 => {
                if inputs.len() != 2 {
                    fail!("{} inputs", inputs.len());
                }
                let (a, b) = (inputs[0], inputs[1]);
                let range = activated(made(self)?, activation(0)?)?;
                match (self.ranges.contains_key(&a), self.ranges.contains_key(&b)) {
                    (true, false) | (false, true) => {
                        let (src, cst) = if self.ranges.contains_key(&a) { (a, b) } else { (b, a) };
                        let (h, w, d) = self.shapes[&src].image()?;
                        let (oh, ow, o) = self.tensor(out)?.image()?;
                        if (h, w, d) != (oh, ow, o) {
                            fail!("MUL with constant cannot change image shape");
                        }
                        let ct = self.tensor(cst)?;
                        let weight_range = ct.range()?;
                        let weights = ct.broadcast_bytes(d)?;
                        let bias = vec![0u8; 4 * d as usize];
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
                    (true, true) => {
                        let (ha, wa, da) = self.shapes[&a].image()?;
                        let (hb, wb, db) = self.shapes[&b].image()?;
                        let (oh, ow, o) = self.tensor(out)?.image()?;
                        if da != o || db != o {
                            fail!("dynamic MUL requires matching channel counts ({da}, {db} -> {o})");
                        }
                        let mut na = self.name(a)?.to_string();
                        let mut nb = self.name(b)?.to_string();
                        if (ha, wa) == (1, 1) && (hb, wb) == (oh, ow) {
                            let mut cur_dims = (1, 1, o);
                            if ow > 1 {
                                na = self.emit_broadcast_1d(&na, cur_dims, ow, false)?;
                                cur_dims.1 = ow;
                            }
                            if oh > 1 {
                                na = self.emit_broadcast_1d(&na, cur_dims, oh, true)?;
                            }
                        } else if (hb, wb) == (1, 1) && (ha, wa) == (oh, ow) {
                            let mut cur_dims = (1, 1, o);
                            if ow > 1 {
                                nb = self.emit_broadcast_1d(&nb, cur_dims, ow, false)?;
                                cur_dims.1 = ow;
                            }
                            if oh > 1 {
                                nb = self.emit_broadcast_1d(&nb, cur_dims, oh, true)?;
                            }
                        } else if (ha, wa) != (oh, ow) || (hb, wb) != (oh, ow) {
                            fail!("dynamic MUL shapes ({ha}x{wa}x{da}) * ({hb}x{wb}x{db}) -> ({oh}x{ow}x{o}) are not supported");
                        }
                        let ra = self.ranges[&a];
                        let rb = self.ranges[&b];
                        let dims = (oh, ow, o);
                        let ma = f64::from(ra.min.abs().max(ra.max.abs())).max(1e-6);
                        let mb = f64::from(rb.min.abs().max(rb.max.abs())).max(1e-6);
                        let an_min = (f64::from(ra.min) / ma).min(0.0);
                        let an_max = (f64::from(ra.max) / ma).max(0.0);
                        let bn_min = (f64::from(rb.min) / mb).min(0.0);
                        let bn_max = (f64::from(rb.max) / mb).max(0.0);
                        let ran = Range { min: an_min as f32, max: (an_max.max(an_min + 1e-6)) as f32 };
                        let rbn = Range { min: bn_min as f32, max: (bn_max.max(bn_min + 1e-6)) as f32 };
                        let rnbn = Range { min: (-bn_max) as f32, max: ((-bn_min).max(-bn_max + 1e-6)) as f32 };
                        let an_name = self.fresh("mul_an");
                        let bn_name = self.fresh("mul_bn");
                        let nbn_name = self.fresh("mul_nbn");
                        self.emit_dw_ramp(&an_name, &na, dims, 1.0 / ma, 0.0, ran)?;
                        self.emit_dw_ramp(&bn_name, &nb, dims, 1.0 / mb, 0.0, rbn)?;
                        self.emit_dw_ramp(&nbn_name, &nb, dims, -1.0 / mb, 0.0, rnbn)?;
                        let u_min = (an_min + bn_min).min(0.0);
                        let u_max = (an_max + bn_max).max(0.0);
                        let v_min = (an_min - bn_max).min(0.0);
                        let v_max = (an_max - bn_min).max(0.0);
                        let ru = Range { min: u_min as f32, max: (u_max.max(u_min + 1e-6)) as f32 };
                        let rv = Range { min: v_min as f32, max: (v_max.max(v_min + 1e-6)) as f32 };
                        let u_name = self.fresh("mul_u");
                        let v_name = self.fresh("mul_v");
                        writeln!(self.out.text, "add name={u_name} from={an_name},{bn_name} out_range={}", write_range(ru)).unwrap();
                        self.push_size(dims);
                        writeln!(self.out.text, "add name={v_name} from={an_name},{nbn_name} out_range={}", write_range(rv)).unwrap();
                        self.push_size(dims);

                        // Quarter-square PWL: a*b = (ma*mb/4) * (P_N(u) - P_N(v)), N=6 segments on [0, T].
                        let scale = 0.25 * ma * mb;
                        let mut terms: Vec<(String, Range)> = Vec::new();
                        let n_seg = 6usize;
                        let mut add_sq = |src_name: &str, t_min: f64, t_max: f64, sign: f64, this: &mut Self| -> Result<()> {
                            let tmax = t_min.abs().max(t_max.abs()).max(1e-6);
                            let h_step = tmax / n_seg as f64;
                            let emit_half = |pos: bool, bound: f64, this: &mut Self, terms: &mut Vec<(String, Range)>| -> Result<()> {
                                if bound <= 1e-9 {
                                    return Ok(());
                                }
                                let dir = if pos { 1.0 } else { -1.0 };
                                for j in 0..n_seg {
                                    let knot = j as f64 * h_step;
                                    if knot >= bound - 1e-9 {
                                        break;
                                    }
                                    let mag = if j == 0 { h_step } else { 2.0 * h_step };
                                    let span = bound - knot;
                                    let peak = scale * mag * span;
                                    if peak < 1e-9 {
                                        continue;
                                    }
                                    let slope = sign * scale * mag * dir;
                                    let bias = -sign * scale * mag * knot;
                                    let r = if sign > 0.0 {
                                        Range { min: 0.0, max: peak as f32 }
                                    } else {
                                        Range { min: -(peak as f32), max: 0.0 }
                                    };
                                    let tname = this.fresh("mul_sq");
                                    this.emit_dw_ramp(&tname, src_name, dims, slope, bias, r)?;
                                    terms.push((tname, r));
                                }
                                Ok(())
                            };
                            emit_half(true, t_max, this, &mut terms)?;
                            emit_half(false, -t_min, this, &mut terms)?;
                            Ok(())
                        };
                        add_sq(&u_name, u_min, u_max, 1.0, self)?;
                        add_sq(&v_name, v_min, v_max, -1.0, self)?;
                        if terms.is_empty() {
                            self.emit_dw_ramp(&format!("t{out}"), &na, dims, 0.0, 0.0, range)?;
                        } else {
                            self.emit_add_tree(terms, &format!("t{out}"), range, dims)?;
                        }
                        self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
                    }
                    (false, false) => fail!("it reads a constant or a tensor that is made later"),
                }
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
            // RESIZE_NEAREST_NEIGHBOR (97): exact NPU lowering via Copy + Interleave (or 1x1 MaxPool for downsampling)
            97 => {
                if inputs.len() != 2 {
                    fail!("RESIZE_NEAREST_NEIGHBOR expects 2 inputs");
                }
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let (h, w, d) = self.shapes[&first].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                if o != d {
                    fail!("RESIZE_NEAREST_NEIGHBOR cannot change channels ({d} -> {o})");
                }
                let new_sz = self.tensor(inputs[1])?.i32s()?;
                if new_sz != [oh, ow] {
                    fail!("RESIZE_NEAREST_NEIGHBOR size {new_sz:?} does not match output ({oh},{ow})");
                }
                // ResizeNearestNeighborOptions: slot 0 is align_corners, slot 1 is half_pixel_centers.
                let align_corners = options.map_or(Ok(0), |o| o.byte(0))? != 0;
                let half_pixel = options.map_or(Ok(0), |o| o.byte(1))? != 0;
                let target = made(self)?;
                let mut cur = self.name(first)?.to_string();
                let mut cur_dims = (h, w, d);
                if (oh, ow) == (h, w) {
                    // Identity
                } else if h == 1 && w == 1 {
                    if ow > 1 {
                        cur = self.emit_broadcast_1d(&cur, cur_dims, ow, false)?;
                        cur_dims.1 = ow;
                    }
                    if oh > 1 {
                        cur = self.emit_broadcast_1d(&cur, cur_dims, oh, true)?;
                        cur_dims.0 = oh;
                    }
                } else if !align_corners && oh % h == 0 && ow % w == 0 {
                    let (mut sy, mut sx) = (oh / h, ow / w);
                    if sy * sx <= 4 {
                        let n = (sy * sx) as usize;
                        let froms = vec![cur.as_str(); n].join(",");
                        let name = if same(in_range, target) { format!("t{out}") } else { self.fresh("rnn") };
                        writeln!(
                            self.out.text,
                            "interleave name={name} from={froms} stride={sy},{sx} size={oh},{ow}"
                        )
                        .unwrap();
                        self.push_size((oh, ow, d));
                        cur = name;
                        cur_dims = (oh, ow, d);
                    } else {
                        while sy > 1 {
                            let step = if sy % 2 == 0 { 2 } else if sy % 3 == 0 { 3 } else { sy };
                            let next_h = cur_dims.0 * step;
                            let froms = vec![cur.as_str(); step as usize].join(",");
                            let name = self.fresh("rnn_y");
                            writeln!(
                                self.out.text,
                                "interleave name={name} from={froms} stride={step},1 size={next_h},{}",
                                cur_dims.1,
                            )
                            .unwrap();
                            cur_dims.0 = next_h;
                            self.push_size(cur_dims);
                            cur = name;
                            sy /= step;
                        }
                        while sx > 1 {
                            let step = if sx % 2 == 0 { 2 } else if sx % 3 == 0 { 3 } else { sx };
                            let next_w = cur_dims.1 * step;
                            let froms = vec![cur.as_str(); step as usize].join(",");
                            let name = self.fresh("rnn_x");
                            writeln!(
                                self.out.text,
                                "interleave name={name} from={froms} stride=1,{step} size={},{}",
                                cur_dims.0, next_w,
                            )
                            .unwrap();
                            cur_dims.1 = next_w;
                            self.push_size(cur_dims);
                            cur = name;
                            sx /= step;
                        }
                    }
                } else if !align_corners && !half_pixel && h % oh == 0 && w % ow == 0 {
                    let (sy, sx) = (h / oh, w / ow);
                    let name = if same(in_range, target) { format!("t{out}") } else { self.fresh("rnn_d") };
                    writeln!(
                        self.out.text,
                        "maxpool name={name} from={cur} kernel=1,1 stride={sy},{sx} padding=valid"
                    )
                    .unwrap();
                    cur_dims = (oh, ow, d);
                    self.push_size(cur_dims);
                    cur = name;
                } else {
                    fail!(
                        "RESIZE_NEAREST_NEIGHBOR ({h},{w})->({oh},{ow}) align_corners={align_corners} half_pixel={half_pixel} is not supported"
                    );
                }
                let _ = cur_dims;
                if !same(in_range, target) {
                    writeln!(self.out.text, "copy name=t{out} from={cur} out_range={}", write_range(target)).unwrap();
                    self.push_size((oh, ow, o));
                    self.record(out, format!("t{out}"), target, ShapeKind::Image(oh, ow, o))
                } else {
                    self.record(out, cur, in_range, ShapeKind::Image(oh, ow, o))
                }
            }
            // RESIZE_BILINEAR (23): exact NPU lowering via Copy/AvgPool/Depthwise/Add + Interleave
            23 => {
                if inputs.len() != 2 {
                    fail!("RESIZE_BILINEAR expects 2 inputs");
                }
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let (h, w, d) = self.shapes[&first].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                if o != d {
                    fail!("RESIZE_BILINEAR cannot change channels ({d} -> {o})");
                }
                let new_sz = self.tensor(inputs[1])?.i32s()?;
                if new_sz != [oh, ow] {
                    fail!("RESIZE_BILINEAR size {new_sz:?} does not match output ({oh},{ow})");
                }
                // ResizeBilinearOptions: slots 0..1 are deprecated new_height/new_width;
                // slot 2 is align_corners, slot 3 is half_pixel_centers.
                let align_corners = options.map_or(Ok(0), |o| o.byte(2))? != 0;
                let half_pixel = options.map_or(Ok(0), |o| o.byte(3))? != 0;
                let target = made(self)?;
                let mut cur = self.name(first)?.to_string();
                let mut cur_dims = (h, w, d);
                if (oh, ow) == (h, w) {
                    // Identity
                } else if h == 1 && w == 1 {
                    if ow > 1 {
                        cur = self.emit_broadcast_1d(&cur, cur_dims, ow, false)?;
                        cur_dims.1 = ow;
                    }
                    if oh > 1 {
                        cur = self.emit_broadcast_1d(&cur, cur_dims, oh, true)?;
                    }
                } else if !align_corners && !half_pixel && oh == 2 * h && ow == 2 * w {
                    let p01 = self.fresh("bil01");
                    let p10 = self.fresh("bil10");
                    let p11 = self.fresh("bil11");
                    writeln!(self.out.text, "avgpool name={p01} from={cur} kernel=1,2 stride=1,1 padding=0,0,0,1").unwrap();
                    self.push_size((h, w, d));
                    writeln!(self.out.text, "avgpool name={p10} from={cur} kernel=2,1 stride=1,1 padding=0,1,0,0").unwrap();
                    self.push_size((h, w, d));
                    writeln!(self.out.text, "avgpool name={p11} from={cur} kernel=2,2 stride=1,1 padding=0,1,0,1").unwrap();
                    self.push_size((h, w, d));
                    let name = if same(in_range, target) { format!("t{out}") } else { self.fresh("bil2d") };
                    writeln!(
                        self.out.text,
                        "interleave name={name} from={cur},{p01},{p10},{p11} stride=2,2 size={oh},{ow}"
                    )
                    .unwrap();
                    self.push_size((oh, ow, d));
                    cur = name;
                } else if align_corners && h > 1 && w > 1 && oh == 2 * h - 1 && ow == 2 * w - 1 {
                    let p01 = self.fresh("bil01");
                    let p10 = self.fresh("bil10");
                    let p11 = self.fresh("bil11");
                    writeln!(self.out.text, "avgpool name={p01} from={cur} kernel=1,2 stride=1,1 padding=valid").unwrap();
                    self.push_size((h, w - 1, d));
                    writeln!(self.out.text, "avgpool name={p10} from={cur} kernel=2,1 stride=1,1 padding=valid").unwrap();
                    self.push_size((h - 1, w, d));
                    writeln!(self.out.text, "avgpool name={p11} from={cur} kernel=2,2 stride=1,1 padding=valid").unwrap();
                    self.push_size((h - 1, w - 1, d));
                    let name = if same(in_range, target) { format!("t{out}") } else { self.fresh("bil2d") };
                    writeln!(
                        self.out.text,
                        "interleave name={name} from={cur},{p01},{p10},{p11} stride=2,2 size={oh},{ow}"
                    )
                    .unwrap();
                    self.push_size((oh, ow, d));
                    cur = name;
                } else {
                    if oh != h {
                        if h == 1 {
                            cur = self.emit_broadcast_1d(&cur, cur_dims, oh, true)?;
                            cur_dims.0 = oh;
                        } else if align_corners && h > 1 && oh > h && (oh - 1) % (h - 1) == 0 {
                            let sy = (oh - 1) / (h - 1);
                            (cur, cur_dims) =
                                self.emit_bilinear_1d(&cur, cur_dims, in_range, sy, true, true, false)?;
                        } else if !align_corners && oh % h == 0 {
                            let sy = oh / h;
                            (cur, cur_dims) =
                                self.emit_bilinear_1d(&cur, cur_dims, in_range, sy, true, false, half_pixel)?;
                        } else {
                            fail!(
                                "RESIZE_BILINEAR ({h},{w})->({oh},{ow}) align_corners={align_corners} half_pixel={half_pixel} is not supported"
                            );
                        }
                    }
                    if ow != w {
                        if w == 1 {
                            cur = self.emit_broadcast_1d(&cur, cur_dims, ow, false)?;
                            cur_dims.1 = ow;
                        } else if align_corners && w > 1 && ow > w && (ow - 1) % (w - 1) == 0 {
                            let sx = (ow - 1) / (w - 1);
                            (cur, cur_dims) =
                                self.emit_bilinear_1d(&cur, cur_dims, in_range, sx, false, true, false)?;
                        } else if !align_corners && ow % w == 0 {
                            let sx = ow / w;
                            (cur, cur_dims) =
                                self.emit_bilinear_1d(&cur, cur_dims, in_range, sx, false, false, half_pixel)?;
                        } else {
                            fail!(
                                "RESIZE_BILINEAR ({h},{w})->({oh},{ow}) align_corners={align_corners} half_pixel={half_pixel} is not supported"
                            );
                        }
                    }
                    let _ = cur_dims;
                }
                if !same(in_range, target) {
                    writeln!(self.out.text, "copy name=t{out} from={cur} out_range={}", write_range(target)).unwrap();
                    self.push_size((oh, ow, o));
                    self.record(out, format!("t{out}"), target, ShapeKind::Image(oh, ow, o))
                } else {
                    self.record(out, cur, in_range, ShapeKind::Image(oh, ow, o))
                }
            }
            // TRANSPOSE_CONV (67): exact sh*sw phase Conv decomposition + Interleave, per-tensor or per-channel
            67 => {
                if !(3..=4).contains(&inputs.len()) {
                    fail!("TRANSPOSE_CONV expects 3 or 4 inputs, got {}", inputs.len());
                }
                let out_shape = self.tensor(inputs[0])?.i32s()?;
                let weights_id = inputs[1];
                let src = inputs[2];
                let bias_id = inputs.get(3).copied();
                let Some(&in_range) = self.ranges.get(&src) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let (h, w, d) = self.shapes[&src].image()?;
                let (oh, ow, o) = self.tensor(out)?.image()?;
                if out_shape != [1, oh, ow, o] {
                    fail!("TRANSPOSE_CONV output_shape {out_shape:?} does not match [1,{oh},{ow},{o}]");
                }
                let pad_kind = pad_byte()?;
                let stride_w = option(1, 0)?;
                let stride_h = option(2, 0)?;
                if stride_h <= 0 || stride_w <= 0 {
                    fail!("TRANSPOSE_CONV bad stride {stride_h}x{stride_w}");
                }
                let act = activation(3)?;
                let range = activated(made(self)?, act)?;
                let wt = self.tensor(weights_id)?;
                let [wo, kh, kw, wd] = wt.shape[..] else {
                    fail!("TRANSPOSE_CONV weights must be 4D, got {:?}", wt.shape);
                };
                if wo != o || wd != d || !(1..=315).contains(&kh) || !(1..=315).contains(&kw) {
                    fail!("TRANSPOSE_CONV weight shape {:?} does not match ({o},*,*,{d})", wt.shape);
                }
                let (pad_top, pad_left) = match pad_kind {
                    0 => {
                        let ph = ((h - 1) * stride_h + kh - oh).max(0);
                        let pw = ((w - 1) * stride_w + kw - ow).max(0);
                        (ph / 2, pw / 2)
                    }
                    1 => (0, 0),
                    _ => fail!("TRANSPOSE_CONV unknown padding {pad_kind}"),
                };
                let total_w = (o as usize) * (kh as usize) * (kw as usize) * (d as usize);
                let raw_w = wt.bytes(total_w)?;
                let from = self.name(src)?.to_string();
                let is_pc = wt.is_per_channel();
                let w_quant = if is_pc {
                    Some(wt.per_channel_quant(o as usize, 0)?)
                } else {
                    None
                };
                let pt_info = if !is_pc {
                    let wr = wt.range()?;
                    let (bias, form) = self.bias_args(bias_id, o, src, in_range, wt, wr)?;
                    Some((wr, bias, form))
                } else {
                    None
                };
                let pc_bias = if let Some(ref wq) = w_quant {
                    Some(self.read_pc_bias(bias_id, o as usize, src, wq)?)
                } else {
                    None
                };
                let si = f64::from(in_range.quant()?.scale);

                let mut phase_names = Vec::with_capacity((stride_h * stride_w) as usize);
                for py in 0..stride_h {
                    let h_sub = (oh - py + stride_h - 1) / stride_h;
                    let ky0 = (py + pad_top) % stride_h;
                    let offset_y = (py + pad_top - ky0) / stride_h;
                    for px in 0..stride_w {
                        let w_sub = (ow - px + stride_w - 1) / stride_w;
                        let kx0 = (px + pad_left) % stride_w;
                        let offset_x = (px + pad_left - kx0) / stride_w;
                        let pname = if stride_h == 1 && stride_w == 1 {
                            format!("t{out}")
                        } else {
                            self.fresh(&format!("tc_{py}_{px}"))
                        };
                        if ky0 >= kh || kx0 >= kw {
                            let top_s = 0i32;
                            let bot_s = h_sub - h;
                            let left_s = 0i32;
                            let right_s = w_sub - w;
                            if bot_s < 0 || right_s < 0 {
                                fail!("TRANSPOSE_CONV zero-tap phase requires cropping");
                            }
                            let pad_s = format!("{top_s},{bot_s},{left_s},{right_s}");
                            if let (Some(wq), Some((b_i32, b_scales))) = (&w_quant, &pc_bias) {
                                let mut zbytes = vec![0u8; o as usize * d as usize];
                                for oc in 0..o as usize {
                                    let zp = wq[oc].1.clamp(0, 255) as u8;
                                    for ic in 0..d as usize {
                                        zbytes[oc * d as usize + ic] = zp;
                                    }
                                }
                                let buckets = bucket_per_channel(o as usize, &zbytes, d as usize, wq, b_i32, b_scales, si, f64::from(range.quant()?.scale), false)?;
                                self.emit_pc_conv(&pname, &from, 1, 1, 1, 1, &pad_s, h_sub, w_sub, o as usize, buckets, range)?;
                            } else if let Some((wr, bias, form)) = &pt_info {
                                let zp = wr.quant()?.zero.clamp(0, 255) as u8;
                                let wf = self.fresh("w");
                                let bf = self.fresh("b");
                                writeln!(
                                    self.out.text,
                                    "conv name={pname} from={from} kernel=1,1 stride=1,1 padding={pad_s} channels={o}                                      weights={wf} bias={bf} {form} weight_range={} out_range={}",
                                    write_range(*wr),
                                    write_range(range),
                                )
                                .unwrap();
                                self.out.files.push((wf, vec![zp; d as usize * o as usize]));
                                self.out.files.push((bf, bias.clone()));
                                self.push_size((h_sub, w_sub, o));
                            }
                            phase_names.push(pname);
                            continue;
                        }
                        let kh_sub = (kh - 1 - ky0) / stride_h + 1;
                        let kw_sub = (kw - 1 - kx0) / stride_w + 1;
                        let top_sub = (kh_sub - 1) - offset_y;
                        let bottom_sub = h_sub + kh_sub - 1 - h - top_sub;
                        let left_sub = (kw_sub - 1) - offset_x;
                        let right_sub = w_sub + kw_sub - 1 - w - left_sub;
                        if top_sub < 0 || bottom_sub < 0 || left_sub < 0 || right_sub < 0 {
                            fail!(
                                "TRANSPOSE_CONV phase ({py},{px}) needs negative padding ({top_sub},{bottom_sub},{left_sub},{right_sub})"
                            );
                        }
                        let pad_s = format!("{top_sub},{bottom_sub},{left_sub},{right_sub}");
                        let pts = (kh_sub * kw_sub * d) as usize;
                        let mut sub_w = vec![0u8; o as usize * pts];
                        for oc in 0..o as usize {
                            for r in 0..kh_sub as usize {
                                let ky = ky0 as usize + (kh_sub as usize - 1 - r) * stride_h as usize;
                                for c in 0..kw_sub as usize {
                                    let kx = kx0 as usize + (kw_sub as usize - 1 - c) * stride_w as usize;
                                    let src_base = (((oc * kh as usize + ky) * kw as usize) + kx) * d as usize;
                                    let dst_base = (((oc * kh_sub as usize + r) * kw_sub as usize) + c) * d as usize;
                                    sub_w[dst_base..dst_base + d as usize]
                                        .copy_from_slice(&raw_w[src_base..src_base + d as usize]);
                                }
                            }
                        }
                        if let (Some(wq), Some((b_i32, b_scales))) = (&w_quant, &pc_bias) {
                            let buckets = bucket_per_channel(
                                o as usize,
                                &sub_w,
                                pts,
                                wq,
                                b_i32,
                                b_scales,
                                si,
                                f64::from(range.quant()?.scale),
                                false,
                            )?;
                            self.emit_pc_conv(
                                &pname,
                                &from,
                                kh_sub as usize,
                                kw_sub as usize,
                                1,
                                1,
                                &pad_s,
                                h_sub,
                                w_sub,
                                o as usize,
                                buckets,
                                range,
                            )?;
                        } else if let Some((wr, bias, form)) = &pt_info {
                            let data: Vec<u8> = (0..pts)
                                .flat_map(|pt| sub_w[pt..].iter().step_by(pts).copied())
                                .collect();
                            let wf = self.fresh("w");
                            let bf = self.fresh("b");
                            writeln!(
                                self.out.text,
                                "conv name={pname} from={from} kernel={kh_sub},{kw_sub} stride=1,1 padding={pad_s} channels={o}                                  weights={wf} bias={bf} {form} weight_range={} out_range={}",
                                write_range(*wr),
                                write_range(range),
                            )
                            .unwrap();
                            self.out.files.push((wf, data));
                            self.out.files.push((bf, bias.clone()));
                            self.push_size((h_sub, w_sub, o));
                        }
                        phase_names.push(pname);
                    }
                }
                if stride_h > 1 || stride_w > 1 {
                    writeln!(
                        self.out.text,
                        "interleave name=t{out} from={} stride={stride_h},{stride_w} size={oh},{ow}",
                        phase_names.join(","),
                    )
                    .unwrap();
                    self.push_size((oh, ow, o));
                }
                self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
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
            // ARG_MAX (56): channel-axis argmax on the CPU after the NPU graph
            56 => {
                if inputs.len() != 2 {
                    fail!("ARG_MAX expects 2 inputs");
                }
                if !self.ranges.contains_key(&first) {
                    fail!("it reads a constant or a tensor that is made later");
                }
                if self.last_out.is_some() && self.last_out != Some(first) {
                    fail!("argmax must read the last layer");
                }
                let in_shape = self.tensor(first)?.shape.clone();
                let rank = in_shape.len() as i32;
                let mut axis = self.tensor(inputs[1])?.scalar_axis()?;
                if axis < 0 {
                    axis += rank;
                }
                let (h, w, _d) = self.shapes[&first].dims();
                if rank == 0 || axis != rank - 1 {
                    fail!("ARG_MAX is only supported on the channel axis (got axis {axis} for shape {in_shape:?})");
                }
                let out_t = self.tensor(out)?;
                let valid_out = match (self.shapes[&first], &out_t.shape[..]) {
                    (ShapeKind::Image(..), [1, oh, ow]) | (ShapeKind::Image(..), [1, oh, ow, 1]) => {
                        *oh == h && *ow == w
                    }
                    (ShapeKind::Flat(1, 1, _), [1]) | (ShapeKind::Flat(1, 1, _), [1, 1]) => true,
                    _ => false,
                };
                if !valid_out {
                    fail!("ARG_MAX output shape {:?} does not match input ({h}x{w})", out_t.shape);
                }
                let ty = match out_t.kind {
                    Type::I32 => "i32",
                    Type::I64 => "i64",
                    Type::U8 => "u8",
                    _ => fail!("ARG_MAX output type is not supported"),
                };
                if self.out.text.contains("\nsoftmax") || self.out.text.contains("\nargmax") {
                    fail!("a second trailing softmax/argmax");
                }
                writeln!(self.out.text, "argmax type={ty}   # on the CPU").unwrap();
                self.ended = Some(out);
                self.last_out = Some(out);
                Ok(())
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
