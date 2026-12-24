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
            [1, h, w, d] if [h, w, d].iter().all(|n| (1..=4096).contains(n)) => Ok((h, w, d)),
            _ => fail!("the shape {:?} is not one image", self.shape),
        }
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
        out: Imported { text: String::new(), files: vec![], sizes: vec![] },
        ended: None,
    };
    let inputs = graph.ints(1)?;
    for &i in &inputs {
        let t = w.tensor(i)?;
        let ((h, w_, d), range) = (t.image()?, t.range()?);
        writeln!(w.out.text, "input name=t{i} size={h},{w_},{d} range={},{}", range.min, range.max).unwrap();
        w.ranges.insert(i, range);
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
    if outputs.len() != 1 || w.last(outputs[0])? != outputs[0] {
        fail!("the model must have one output, and its last operator must make it");
    }
    Ok(w.out)
}

struct Writer<'a> {
    tensors: Vec<Tensor<'a>>,
    /// Ranges of the tensors that exist so far.
    ranges: HashMap<i32, Range>,
    out: Imported,
    /// After a reshape or softmax: the only tensor that can still be used.
    ended: Option<i32>,
}

impl<'a> Writer<'a> {
    fn tensor(&self, i: i32) -> Result<&Tensor<'a>> {
        match usize::try_from(i).ok().and_then(|i| self.tensors.get(i)) {
            Some(t) => Ok(t),
            None => fail!("there is no tensor {i}"),
        }
    }

    fn last(&self, i: i32) -> Result<i32> {
        match self.ended {
            Some(e) => Ok(e),
            None if self.ranges.contains_key(&i) => Ok(i),
            None => fail!("nobody makes tensor {i}"),
        }
    }

    fn operator(&mut self, code: i32, op: Table) -> Result<()> {
        let (inputs, outputs) = (op.ints(1)?, op.ints(2)?);
        let [out] = outputs[..] else { fail!("{} outputs", outputs.len()) };
        let options = op.table(4)?;
        let option = |n, default| options.map_or(Ok(default), |o| o.int(n, default));
        let padding = || {
            Ok(match options.map_or(Ok(0), |o| o.byte(0))? {
                0 => "same",
                1 => "valid",
                p => fail!("padding {p} is not supported"),
            })
        };
        // Enumerations have one byte.
        let activation = |n| options.map_or(Ok(0), |o| o.byte(n)).map(i32::from);
        let Some(&first) = inputs.first() else { fail!("no input") };

        if let Some(e) = self.ended {
            if code == 25 && e == first {
                return self.softmax(out, options);
            }
            fail!("only a softmax can follow a reshape or softmax");
        }
        // Inputs that are computed, not constant.
        let count = match code {
            2 => inputs.len(),
            0 => 2,
            _ => 1,
        };
        if inputs.len() < count {
            fail!("{} inputs", inputs.len());
        }
        let Some(ranges) =
            inputs[..count].iter().map(|i| self.ranges.get(i).copied()).collect::<Option<Vec<_>>>()
        else {
            fail!("it reads a constant or a tensor that is made later");
        };
        let from: Vec<String> = inputs[..count].iter().map(|i| format!("t{i}")).collect();
        let from = from.join(",");
        let made = |w: &Self| w.tensor(out)?.range();
        let write = |r: Range| format!("{},{}", r.min, r.max);

        let range = match code {
            // conv, depthwise
            3 | 4 => {
                let depthwise = code == 4;
                let a = if depthwise { 1 } else { 0 };
                if option(4 + a, 1)? != 1 || option(5 + a, 1)? != 1 {
                    fail!("dilation is not supported");
                }
                let (stride_w, stride_h) = (option(1, 0)?, option(2, 0)?);
                let [_, weights, bias] = inputs[..] else { fail!("weights and bias are missing") };
                let d = self.tensor(first)?.image()?.2;
                let o = self.tensor(out)?.image()?.2;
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
                let b = self.tensor(bias)?;
                if b.kind != Type::I32 || b.data.len() != 4 * o as usize {
                    fail!("the bias is not a list of {o} 32 bit integers");
                }
                // The bias counts in steps of input scale times weight scale.
                let (si, sw) = (ranges[0].quant()?.scale, weight_range.quant()?.scale);
                let unit = f64::from(self.tensor(first)?.quant[0].0) * f64::from(t.quant[0].0);
                let bias = b.data.to_vec();
                // After an activation that cut off a part of the range, the input has other steps here.
                let form = if (f64::from(si) * f64::from(sw) / unit - 1.0).abs() < 1e-6 {
                    "bias_raw=1".to_string()
                } else {
                    let end = (unit * f64::from(1u32 << 31)) as f32;
                    format!("bias_range={},{end}", -end)
                };
                let range = activated(made(self)?, activation(3 + a)?)?;
                let channels = if depthwise { String::new() } else { format!(" channels={o}") };
                writeln!(
                    self.out.text,
                    "{} name=t{out} from={from} kernel={kh},{kw} stride={stride_h},{stride_w} padding={}{channels} \
                     weights=w{out} bias=b{out} {form} weight_range={} out_range={}",
                    if depthwise { "depthwise" } else { "conv" },
                    padding()?,
                    write(weight_range),
                    write(range),
                )
                .unwrap();
                self.out.files.push((format!("w{out}"), data));
                self.out.files.push((format!("b{out}"), bias));
                range
            }
            // average pooling, max pooling
            1 | 17 => {
                let range = ranges[0];
                if !same(range, activated(range, activation(5)?)?) {
                    fail!("an activation that cuts off a part of the range is not supported here");
                }
                writeln!(
                    self.out.text,
                    "{} name=t{out} from={from} kernel={},{} stride={},{} padding={}",
                    if code == 1 { "avgpool" } else { "maxpool" },
                    option(4, 0)?,
                    option(3, 0)?,
                    option(2, 0)?,
                    option(1, 0)?,
                    padding()?
                )
                .unwrap();
                range
            }
            0 => {
                let range = activated(made(self)?, activation(0)?)?;
                writeln!(self.out.text, "add name=t{out} from={from} out_range={}", write(range)).unwrap();
                range
            }
            2 => {
                let rank = self.tensor(out)?.shape.len() as i32;
                if rank != 4 || !matches!(option(0, 0)?, 3 | -1) {
                    fail!("only a concat of images in depth is supported");
                }
                let range = activated(made(self)?, activation(1)?)?;
                let mut joint = ranges[0];
                for r in &ranges {
                    joint = Range { min: joint.min.min(r.min), max: joint.max.max(r.max) };
                }
                if same(joint, range) {
                    writeln!(self.out.text, "concat name=t{out} from={from}").unwrap();
                    joint
                } else {
                    writeln!(self.out.text, "concat name=c{out} from={from}").unwrap();
                    writeln!(self.out.text, "copy name=t{out} from=c{out} out_range={}", write(range)).unwrap();
                    range
                }
            }
            // relu, relu6
            19 | 21 => {
                let range = activated(made(self)?, if code == 19 { 1 } else { 3 })?;
                writeln!(self.out.text, "copy name=t{out} from={from} out_range={}", write(range)).unwrap();
                range
            }
            // reshape: the bytes stay as they are, so at the end there is nothing to do
            22 => {
                let count = |t: &Tensor| t.shape.iter().map(|&n| i64::from(n)).product::<i64>();
                if count(self.tensor(first)?) != count(self.tensor(out)?) {
                    fail!("a reshape that changes the number of values");
                }
                self.ended = Some(out);
                return Ok(());
            }
            25 => return self.softmax(out, options),
            _ => fail!("this operation is not supported"),
        };
        // What the graph computes must have the shape that the model says.
        let (h, w, d) = self.tensor(out)?.image()?;
        while self.out.sizes.len() < self.out.text.lines().filter(|l| !l.starts_with("input")).count() {
            self.out.sizes.push((h as u32, w as u32, d as u32));
        }
        if self.ranges.insert(out, range).is_some() {
            fail!("tensor {out} is made twice");
        }
        Ok(())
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
        Ok(())
    }
}
