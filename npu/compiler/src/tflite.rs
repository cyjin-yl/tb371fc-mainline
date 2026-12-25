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
use crate::text::parse;
use crate::{Error, Result, fail};

/// Largest number of entries in a list of tensors, operators or buffers.
const MAX_ITEMS: usize = 10_000;
const MAX_SIDE: i32 = 4096;

/// The file, with checked little endian reads.
#[derive(Clone, Copy)]
struct File<'a>(&'a [u8]);

impl<'a> File<'a> {
    fn bytes(self, at: usize, n: usize) -> Result<&'a [u8]> {
        let end = at.checked_add(n);
        end.and_then(|end| self.0.get(at..end)).ok_or_else(|| Error("the model file is cut off or damaged".into()))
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
        if let Some(q) = t.table(4)? {
            let scales = q.list(2, 4)?.as_chunks().0;
            let zeros = q.list(3, 8)?.as_chunks().0;
            for (i, s) in scales.iter().enumerate() {
                let zero = zeros.get(i).map_or(0, |z| i64::from_le_bytes(*z));
                let shift = if kind == Type::I8 { 128 } else { 0 };
                quant.push((f32::from_le_bytes(*s), zero.saturating_add(shift)));
            }
        }
        if t.table(6)?.is_some() {
            fail!("sparse tensors are not supported");
        }
        Ok(Tensor { shape: t.ints(0)?, kind, data: buffer.list(0, 1)?, quant })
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

    /// The range of the bytes 0 to 255, for one scale and zero point for all channels.
    fn range(&self) -> Result<Range> {
        if !matches!(self.kind, Type::U8 | Type::I8) {
            fail!("only tensors of 8 bit integers are supported");
        }
        let Some(&(scale, zero)) = self.quant.first() else { fail!("a tensor has no quantisation") };
        if self.quant.iter().any(|q| *q != (scale, zero)) {
            // The output stage has one factor for the whole layer.
            fail!("different scales for the channels are not possible, the NPU has one factor for each layer");
        }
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
            [] | [1] | [1, 1] | [1, 1, 1, 1] => Ok(vec![self.bytes(1)?[0]; channels as usize]),
            [d] | [1, d] | [1, 1, 1, d] if d == channels => self.bytes(channels as usize),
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
    // Like TFLite: the limits are rounded to steps of the output.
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
            // Old files have only the first field, which is one byte.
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
    /// Ranges of the tensors that exist so far.
    ranges: HashMap<i32, Range>,
    /// Graph tensor name for each TFLite tensor id (aliases follow reshape/squeeze/noop quantize).
    names: HashMap<i32, String>,
    /// Logical `(h, w, d)` of each computed tensor.
    shapes: HashMap<i32, ShapeKind>,
    /// PAD/PADV2 outputs waiting to fuse into a following VALID conv/depthwise/maxpool.
    pending_pad: HashMap<i32, PendingPad>,
    out: Imported,
    /// After a softmax: nothing else can follow.
    ended: Option<i32>,
    /// Output tensor id of the most recent operator.
    last_out: Option<i32>,
}

impl<'a> Writer<'a> {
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

    fn push_sizes(&mut self, (h, w, d): (i32, i32, i32)) {
        while self.out.sizes.len() < self.out.text.lines().filter(|l| !l.starts_with("input") && !l.starts_with("softmax")).count() {
            self.out.sizes.push((h as u32, w as u32, d as u32));
        }
    }

    fn bias_args(&self, bias_id: Option<i32>, o: i32, first: i32, in_range: Range, weight_t: &Tensor, weight_range: Range) -> Result<(Vec<u8>, String)> {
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
        // After an activation that cut off a part of the range, the input has other steps here.
        let form = if (f64::from(si) * f64::from(sw) / unit - 1.0).abs() < 1e-6 {
            "bias_raw=1".to_string()
        } else {
            let end = (unit * f64::from(1u32 << 31)) as f32;
            format!("bias_range={},{end}", -end)
        };
        Ok((bias, form))
    }

    fn operator(&mut self, code: i32, op: Table) -> Result<()> {
        let (inputs, outputs) = (op.ints(1)?, op.ints(2)?);
        let [out] = outputs[..] else { fail!("{} outputs", outputs.len()) };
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
        // Enumerations have one byte.
        let activation = |n| options.map_or(Ok(0), |o| o.byte(n)).map(i32::from);
        let Some(&first) = inputs.first() else { fail!("no input") };

        if self.ended.is_some() {
            fail!("no operator can follow a softmax");
        }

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
            } else if self.tensor(first)?.kind == Type::I8 {
                128
            } else {
                0
            };
            if self.ranges.contains_key(&out) || self.pending_pad.insert(out, PendingPad {
                src: first,
                top: top as u32,
                bottom: bottom as u32,
                left: left as u32,
                right: right as u32,
                value,
            }).is_some() {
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

        let write_range = |r: Range| format!("{},{}", r.min, r.max);
        let made = |w: &Self| w.tensor(out)?.range();

        match code {
            // CONV_2D (3), DEPTHWISE_CONV_2D (4)
            3 | 4 => {
                let Some(&in_range) = self.ranges.get(&first) else {
                    fail!("it reads a constant or a tensor that is made later");
                };
                let (_, _, d) = self.shapes[&first].image()?;
                let depthwise = code == 4;
                let a = if depthwise { 1 } else { 0 };
                if option(4 + a, 1)? != 1 || option(5 + a, 1)? != 1 {
                    fail!("dilation is not supported");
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
                let expected = if depthwise { (1, d) } else { (o, d) };
                if (n, last) != expected || depthwise && o != d {
                    fail!("groups and depth multipliers are not supported");
                }
                if !(1..=315).contains(&kh) || !(1..=315).contains(&kw) {
                    fail!("kernel {kh}x{kw}");
                }
                let points = (kh * kw * d) as usize;
                let bytes = t.bytes(points * if depthwise { 1 } else { o as usize })?;
                // From [out][kh][kw][in] to [kh][kw][in][out].
                let data = if depthwise {
                    bytes
                } else {
                    (0..points).flat_map(|p| bytes[p..].iter().step_by(points).copied()).collect()
                };
                let weight_range = t.range()?;
                let (bias, form) = self.bias_args(bias_id, o, first, in_range, t, weight_range)?;
                let range = activated(made(self)?, activation(3 + a)?)?;
                let pad = match fused_pad {
                    Some(p) => format!("{},{},{},{}", p.top, p.bottom, p.left, p.right),
                    None => padding_str(pad_byte()?)?,
                };
                let channels = if depthwise { String::new() } else { format!(" channels={o}") };
                let from = self.name(first)?.to_string();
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
                self.push_sizes((oh, ow, o));
                self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
            }
            // FULLY_CONNECTED (9) -> lowered to Conv (1x1 or HxW valid)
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
                let data: Vec<u8> = (0..points).flat_map(|p| bytes[p..].iter().step_by(points).copied()).collect();
                let weight_range = weights_t.range()?;
                let (bias, form) = self.bias_args(inputs.get(2).copied(), o, first, in_range, weights_t, weight_range)?;
                let range = activated(made(self)?, activation(0)?)?;
                let from = self.name(first)?.to_string();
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
                self.push_sizes((1, 1, o));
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
                    self.push_sizes((oh, ow, o));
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
                    self.push_sizes((oh, ow, o));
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
                    writeln!(self.out.text, "avgpool name=t{out} from={from} kernel={h},{w} stride=1,1 padding=valid").unwrap();
                    self.push_sizes((1, 1, d));
                    self.record(out, format!("t{out}"), in_range, ShapeKind::Image(1, 1, d))
                } else {
                    writeln!(self.out.text, "avgpool name=m{out} from={from} kernel={h},{w} stride=1,1 padding=valid").unwrap();
                    writeln!(self.out.text, "copy name=t{out} from=m{out} out_range={}", write_range(target)).unwrap();
                    self.push_sizes((1, 1, d));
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
                        self.push_sizes((oh, ow, o));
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
                        self.push_sizes((oh, ow, o));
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
                self.push_sizes((oh, ow, o));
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
                self.push_sizes((oh, ow, o));
                self.record(out, format!("t{out}"), final_range, ShapeKind::Image(oh, ow, o))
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
                self.push_sizes((oh, ow, o));
                self.record(out, format!("t{out}"), range, ShapeKind::Image(oh, ow, o))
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
                    self.push_sizes((h, w, d));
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
