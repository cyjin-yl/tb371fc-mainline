// SPDX-License-Identifier: AGPL-3.0-only
//! A small text format for graphs. See README.md.

use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;

use crate::few::{self, Few};
use crate::graph::{Bias, Graph, Input, Layer, LutFunc, Op, Padding, Range, Weights};
use crate::lower::Lowered;
use crate::plan::{Add, LayerPlan, ONE, Schedule};
use crate::{Error, Result, fail};

/// What a line says about the free choices.
#[derive(Clone)]
enum Choice {
    Own,
    /// The form for few channels; the next operation reads the 16 bit values or not.
    Few { raw: bool },
    /// One plan for each step of the layer.
    Plans(Vec<LayerPlan>),
}

/// Output element type of a trailing CPU argmax over the channel axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgMaxType {
    I32,
    I64,
    U8,
}

/// A graph, and what the text says about the plans of its layers.
pub struct Parsed {
    a16: bool,
    pub graph: Graph,
    choices: Vec<Choice>,
    /// Places of the tensors between layers, else our own.
    places: Option<Vec<usize>>,
    /// Factor of a softmax after the network. It runs on the CPU.
    pub softmax: Option<f32>,
    /// Output type of a channel-axis argmax after the network. It runs on the CPU.
    pub argmax: Option<ArgMaxType>,
}

/// One file (or vertical X-strip set for wide layers) for the NPU: some layers of the graph.
pub struct Part {
    /// number of the first layer in the whole graph
    pub first: usize,
    /// whole-graph tensor indices feeding this part (0..graph.inputs.len() are graph inputs;
    /// graph.inputs.len() + k is the output of layer k)
    pub inputs: Vec<usize>,
    /// whole-graph tensor index produced by this part
    pub output: usize,
    /// full NHWC size `(h, w, d)` of this part's output tensor
    pub out_size: (u32, u32, u32),
    pub parsed: Parsed,
    /// When present, this wide part (`width > 224`) executes as disjoint vertical X-strips.
    pub strips: Option<Vec<crate::tile::Strip>>,
}

impl Part {
    /// Number of compiled NPU binaries (and hashes) in this part.
    pub fn unit_count(&self) -> usize {
        self.strips.as_ref().map_or(1, Vec::len)
    }
}

impl Parsed {
    pub fn element_bytes(&self) -> usize {
        if self.a16 { 2 } else { 1 }
    }

    /// Wrap a graph with default compiler plan choices.
    pub fn from_graph(graph: Graph) -> Self {
        let choices = vec![Choice::Own; graph.layers.len()];
        Parsed { graph, choices, a16: false, places: None, softmax: None, argmax: None }
    }

    /// Cut a network that is too long or too wide (`width > 224`) for one file. Supports
    /// skip connections across parts and vertical X-strip tiling for wide sub-graphs.
    pub fn parts(self) -> Result<Vec<Part>> {
        let n_in = self.graph.inputs.len();
        let count = self.graph.layers.len();
        let sizes = crate::lower::sizes(&self.graph)?;
        let whole = match self.compile() {
            Ok(_) => {
                let out_size = sizes[n_in + count - 1].size;
                return Ok(vec![Part {
                    first: 0,
                    inputs: (0..n_in).collect(),
                    output: n_in + count - 1,
                    out_size,
                    parsed: self,
                    strips: None,
                }]);
            }
            Err(e) => e,
        };
        let mut parts: Vec<Part> = Vec::new();
        let mut first = 0;
        while first < count {
            let cands: Vec<usize> =
                ((first + 1)..=count).filter(|&e| self.graph.can_cut_from(first, e)).collect();
            let make_part = |end: usize| {
                let (graph, ext) = self.graph.part_with(first, end, &sizes);
                let parsed = Parsed {
                    graph,
                    a16: self.a16,
                    choices: self.choices[first..end].to_vec(),
                    places: None,
                    softmax: None,
                    argmax: None,
                };
                (parsed, ext)
            };
            // Check shortest cut first; if it fails due to width > 224, use vertical strip tiling.
            let (first_p, first_ext) = make_part(cands[0]);
            if let Err(e) = first_p.compile() {
                let sub_sizes = crate::lower::sizes(&first_p.graph)?;
                if !self.a16 && crate::tile::has_wide_tensor(&sub_sizes) {
                    if let Ok(first_strips) = crate::tile::tile_part(&first_p.graph) {
                        let mut best = (cands[0], first_p, first_ext, first_strips);
                        // Fuse consecutive wide layers (e.g. 513->257->...->129 stem, or
                        // multi-bucket per-channel wide stem convs + concat + select) into one tiled part.
                        for &cand_end in &cands[1..] {
                            let out_wide = sizes[n_in + best.0 - 1].size.1 > crate::tile::MAX_WIDTH;
                            let next_reads_wide = self.graph.layers[best.0..cand_end]
                                .iter()
                                .flat_map(|l| &l.from)
                                .any(|&t| sizes[t].size.1 > crate::tile::MAX_WIDTH);
                            let next_is_recombine = self.graph.layers[best.0..cand_end]
                                .iter()
                                .all(|l| matches!(l.op, crate::graph::Op::Concat | crate::graph::Op::Select { .. }));
                            if !out_wide && !next_reads_wide && !next_is_recombine {
                                break;
                            }
                            if cand_end - first > 40 {
                                break;
                            }
                            let (p, ext) = make_part(cand_end);
                            if let Ok(st) = crate::tile::tile_part(&p.graph) {
                                if st.len() <= best.3.len() + 2 {
                                    best = (cand_end, p, ext, st);
                                    continue;
                                }
                            }
                            break;
                        }
                        let (end, parsed, ext, strips) = best;
                        let out_size = sizes[n_in + end - 1].size;
                        parts.push(Part {
                            first,
                            inputs: ext,
                            output: n_in + end - 1,
                            out_size,
                            parsed,
                            strips: Some(strips),
                        });
                        first = end;
                        continue;
                    }
                }
                if first == 0 && cands.len() == 1 {
                    return Err(whole);
                }
                fail!("layers {first} to {}, which cannot be cut: {e}", cands[0] - 1);
            }
            // Binary search for the longest prefix that compiles into one NPU file.
            let (mut lo, mut hi) = (0usize, cands.len() - 1);
            let mut best = (cands[0], first_p, first_ext);
            while lo < hi {
                let mid = (lo + hi + 1) / 2;
                let (p, ext) = make_part(cands[mid]);
                if p.compile().is_ok() {
                    lo = mid;
                    best = (cands[mid], p, ext);
                } else {
                    hi = mid - 1;
                }
            }
            let (end, parsed, ext) = best;
            let out_size = sizes[n_in + end - 1].size;
            parts.push(Part { first, inputs: ext, output: n_in + end - 1, out_size, parsed, strips: None });
            first = end;
        }
        Ok(parts)
    }

    pub fn compile(&self) -> Result<crate::Compiled> {
        let (l, plans) = self.steps()?;
        crate::network::compile_at(&l, &plans, self.places.as_deref())
    }

    /// The steps of the graph and their plans: those of the text, else our own choice.
    pub fn steps(&self) -> Result<(Lowered<'_>, Vec<LayerPlan>)> {
        crate::network::plan_precision(&self.graph, self.a16, |l, i, shape| {
            let layer = l.steps[i].layer;
            let same = |s: &&crate::lower::Step| s.layer == layer;
            let (before, steps) =
                (l.steps[..i].iter().filter(same).count(), l.steps.iter().filter(same).count());
            Ok(match &self.choices[layer] {
                Choice::Few { raw } if before == 0 => Some(few::choose(shape, *raw)?),
                Choice::Plans(p) if p.len() == steps => Some(p[before]),
                Choice::Plans(p) => fail!("{} plans for {steps} steps", p.len()),
                _ => None,
            })
        })
    }
}

struct Fields<'a>(HashMap<&'a str, &'a str>);

impl<'a> Fields<'a> {
    fn new(words: impl Iterator<Item = &'a str>) -> Result<Self> {
        let mut m = HashMap::new();
        for w in words {
            let Some((k, v)) = w.split_once('=') else { fail!("\"{w}\" is not name=value") };
            if m.insert(k, v).is_some() {
                fail!("{k} is given twice");
            }
        }
        Ok(Fields(m))
    }

    fn take(&mut self, name: &str) -> Result<&'a str> {
        self.0.remove(name).ok_or_else(|| Error(format!("{name}= is missing")))
    }

    fn list<T: FromStr>(&mut self, name: &str, n: usize) -> Result<Vec<T>> {
        let text = self.take(name)?;
        let v: Vec<T> = text.split(',').filter_map(|x| x.parse().ok()).collect();
        if v.len() != n || text.split(',').count() != n {
            fail!("{name}={text}: expected {n} numbers with commas");
        }
        Ok(v)
    }

    fn range(&mut self, name: &str) -> Result<Range> {
        let v = self.list(name, 2)?;
        Ok(Range { min: v[0], max: v[1] })
    }

    fn done(&self) -> Result<()> {
        match self.0.keys().next() {
            Some(k) => fail!("unknown field {k}"),
            None => Ok(()),
        }
    }
}

fn read(dir: &Path, name: &str) -> Result<Vec<u8>> {
    std::fs::read(dir.join(name)).map_err(|e| Error(format!("{name}: {e}")))
}

fn plan(text: &str) -> Result<LayerPlan> {
    let mut w = text.split(',');
    let schedule = match w.next() {
        Some("A") => Schedule::A,
        Some("B") => Schedule::B,
        Some("C") => Schedule::C,
        Some("D") => Schedule::D,
        Some("few") => Schedule::Few,
        Some("few16") => Schedule::Few,
        Some("add") => Schedule::Add,
        Some("mul") => Schedule::Mul,
        Some("single") => Schedule::Single,
        _ => fail!("plan={text}: must start with A, B, C, D, few, few16, add, mul or single"),
    };
    let n: Vec<u32> = w.filter_map(|x| x.parse().ok()).collect();
    if schedule == Schedule::Mul {
        if !n.is_empty() {
            fail!("plan={text}: mul takes no numbers");
        }
        return Ok(LayerPlan { schedule, ..ONE });
    }
    if schedule == Schedule::Add {
        let [a, e, nin, nout, w0, w1] = n[..] else {
            fail!("plan={text}: expected 6 numbers after add");
        };
        let add = Some(Add { a, e, weights: [w0, w1] });
        return Ok(LayerPlan { schedule, nin, nout, add, ..ONE });
    }
    if schedule == Schedule::Few {
        let raw = text.starts_with("few16");
        let [nx, xt, yt, nin, nout, unit @ 0..=1, wide @ 0..=1, yt2, nin2, nout2] = n[..] else {
            fail!("plan={text}: expected 10 numbers after few");
        };
        let few = Some(Few { xt, unit: unit == 1, raw, yt: yt2, nin: nin2, nout: nout2 });
        return Ok(LayerPlan { schedule, nx, yt, nin, nout, wide: wide == 1, few, ..ONE });
    }
    // The parts in x and no_again came later; without them they are 1 and 0.
    let (n, nx, no_again) = match n[..] {
        [ref n @ .., nx, no_again @ 0..=1] if n.len() == 10 => (n, nx, no_again == 1),
        [ref n @ .., nx] if n.len() == 10 => (n, nx, false),
        _ => (&n[..], 1, false),
    };
    let [g, nt, yt, q, r, nin, nw, nout, wide @ 0..=1, round @ 0..=1] = *n else {
        fail!("plan={text}: expected 10 to 12 numbers after the schedule");
    };
    let (wide, round) = (wide == 1, round == 1);
    Ok(LayerPlan { schedule, g, nt, yt, nx, q, r, nin, nw, nout, wide, round, no_again, ..ONE })
}

/// For each layer of the graph the text of its plans, as [`parse`] reads it.
pub fn plan_texts(l: &Lowered, plans: &[LayerPlan]) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for (i, (s, p)) in l.steps.iter().zip(plans).enumerate() {
        match all.last_mut() {
            Some(text) if i > 0 && l.steps[i - 1].layer == s.layer => *text += &format!("/{}", plan_text(p)),
            _ => all.push(plan_text(p)),
        }
    }
    all
}

/// Everything about each step that its code and blocks depend on, but not its numbers (weights
/// and factors): the same text means the same instructions apart from factors.
pub fn form_texts(l: &Lowered, plans: &[LayerPlan]) -> Result<Vec<String>> {
    let mut memory = crate::network::Memory::new(l);
    let one = |(i, p): (usize, &LayerPlan)| {
        let j = crate::network::job(l, &mut memory, i, *p)?;
        let s = &j.shape;
        // Channels count in groups of 32, but not in the form for few.
        let (d, o) = if p.few.is_some() { (s.d, s.o) } else { (s.groups_in(), s.groups_out()) };
        Ok(format!(
            "{:?} in={}x{}x{d} out={}x{}x{o} kernel={},{} stride={},{} pad={},{} memory={},{},{} plan={}",
            s.kind, s.h, s.w, s.oh, s.ow, s.kh, s.kw, s.sh, s.sw, s.top, s.left, s.stride, s.bytes, j.groups,
            plan_text(p)
        ))
    };
    plans.iter().enumerate().map(one).collect()
}

fn plan_text(p: &LayerPlan) -> String {
    let s = match p.schedule {
        Schedule::A => "A",
        Schedule::B => "B",
        Schedule::C => "C",
        Schedule::D => "D",
        Schedule::Few => "few",
        Schedule::Add => "add",
        Schedule::Mul => "mul",
        Schedule::Single => "single",
    };
    if p.schedule == Schedule::Mul {
        return s.to_string();
    }
    let LayerPlan { g, nt, yt, nx, q, r, nin, nw, nout, .. } = p;
    let (wide, round) = (u32::from(p.wide), u32::from(p.round));
    if let Some(Add { a, e, weights: [w0, w1] }) = p.add {
        return format!("{s},{a},{e},{nin},{nout},{w0},{w1}");
    }
    if let Some(f) = &p.few {
        let s = if f.raw { "few16" } else { "few" };
        let unit = u32::from(f.unit);
        return format!(
            "{s},{nx},{},{yt},{nin},{nout},{unit},{wide},{},{},{}",
            f.xt, f.yt, f.nin, f.nout
        );
    }
    let extra = if p.no_again { ",1" } else { "" };
    format!("{s},{g},{nt},{yt},{q},{r},{nin},{nw},{nout},{wide},{round},{nx}{extra}")
}

fn weights(f: &mut Fields, dir: &Path) -> Result<Weights> {
    let data = read(dir, f.take("weights")?)?;
    let raw = read(dir, f.take("bias")?)?;
    let (words, rest) = raw.as_chunks::<4>();
    if !rest.is_empty() {
        fail!("the bias file is not a list of 32 bit numbers");
    }
    let bias = if f.0.contains_key("bias_raw") {
        f.list::<u32>("bias_raw", 1)?;
        Bias::Raw(words.iter().map(|b| i32::from_le_bytes(*b)).collect())
    } else if f.0.contains_key("bias_range") {
        let values = words.iter().map(|b| i32::from_le_bytes(*b)).collect();
        Bias::Scaled { values, range: f.range("bias_range")? }
    } else {
        Bias::Real(words.iter().map(|b| f32::from_le_bytes(*b).into()).collect())
    };
    Ok(Weights { data, range: f.range("weight_range")?, bias })
}

fn parse_lut_func(f: &mut Fields) -> Result<LutFunc> {
    match f.take("fn")? {
        "sigmoid" | "logistic" => Ok(LutFunc::Sigmoid),
        "tanh" => Ok(LutFunc::Tanh),
        "gelu" => Ok(LutFunc::Gelu),
        "silu" | "swish" => Ok(LutFunc::Silu),
        "hard_swish" | "hswish" => Ok(LutFunc::HardSwish),
        "exp" => Ok(LutFunc::Exp),
        "rsqrt" => {
            let eps = if f.0.contains_key("eps") { f.list::<f32>("eps", 1)?[0] } else { 1e-6 };
            Ok(LutFunc::Rsqrt { eps })
        }
        "recip" => {
            let scale = if f.0.contains_key("scale") { f.list::<f32>("scale", 1)?[0] } else { 1.0 };
            Ok(LutFunc::Recip { scale })
        }
        "square" => Ok(LutFunc::Square),
        other => fail!("unknown lut fn={other}"),
    }
}

fn opt_relu(f: &mut Fields) -> Result<bool> {
    if f.0.contains_key("relu") {
        let v = f.list::<u32>("relu", 1)?[0];
        if v > 1 {
            fail!("relu={v}: expected 0 or 1");
        }
        Ok(v == 1)
    } else {
        Ok(false)
    }
}

fn layer(kind: &str, from: Vec<usize>, f: &mut Fields, dir: &Path) -> Result<Layer> {
    let op = match kind {
        "conv" => Op::Conv {
            channels: f.list("channels", 1)?[0],
            weights: weights(f, dir)?,
            out: f.range("out_range")?,
        },
        "conv_lut" => Op::ConvLut {
            channels: f.list("channels", 1)?[0],
            weights: weights(f, dir)?,
            pre: f.range("pre_range")?,
            func: parse_lut_func(f)?,
            out: f.range("out_range")?,
        },
        "depthwise" => Op::Depthwise { weights: weights(f, dir)?, out: f.range("out_range")? },
        "maxpool" => Op::MaxPool,
        "avgpool" => Op::AvgPool,
        "copy" if f.0.contains_key("out_range") => Op::Copy { out: Some(f.range("out_range")?) },
        "copy" => Op::Copy { out: None },
        "relu" => Op::Relu { out: f.range("out_range")? },
        "add" => Op::Add { out: f.range("out_range")? },
        "sub" => Op::Sub { out: f.range("out_range")?, relu: opt_relu(f)? },
        "mul" => Op::Mul { out: f.range("out_range")?, relu: opt_relu(f)? },
        "lut" => Op::Lut { func: parse_lut_func(f)?, out: f.range("out_range")? },
        "broadcast" => {
            let sz = f.list("size", 2)?;
            Op::Broadcast { oh: sz[0], ow: sz[1] }
        }
        "reshape" => {
            let sz = f.list("size", 2)?;
            Op::Reshape { oh: sz[0], ow: sz[1] }
        }
        "concat" => Op::Concat,
        "select" => {
            let text = f.take("channels")?;
            let channels: Vec<u32> = text.split(',').filter_map(|x| x.parse().ok()).collect();
            if channels.is_empty() || channels.len() != text.split(',').count() {
                fail!("channels={text}: expected a non-empty list of channel indices");
            }
            Op::Select { channels }
        }
        "interleave" => {
            let s = f.list("stride", 2)?;
            let sz = f.list("size", 2)?;
            Op::Interleave { sy: s[0], sx: s[1], oh: sz[0], ow: sz[1] }
        }
        _ => fail!("unknown operation {kind}"),
    };
    if matches!(
        op,
        Op::Copy { .. }
            | Op::Relu { .. }
            | Op::Add { .. }
            | Op::Sub { .. }
            | Op::Mul { .. }
            | Op::Lut { .. }
            | Op::Broadcast { .. }
            | Op::Reshape { .. }
            | Op::Concat
            | Op::Select { .. }
            | Op::Interleave { .. }
    ) {
        return Ok(Layer { from, ..Layer::new(op, (1, 1), (1, 1), Padding::Valid) });
    }
    let (k, s) = (f.list("kernel", 2)?, f.list("stride", 2)?);
    let padding = match f.take("padding")? {
        "same" => Padding::Same,
        "valid" => Padding::Valid,
        p => {
            let v: Vec<u32> = p.split(',').filter_map(|x| x.parse().ok()).collect();
            if v.len() != 4 || p.split(',').count() != 4 {
                fail!("padding={p}: must be same, valid, or top,bottom,left,right");
            }
            Padding::Explicit { top: v[0], bottom: v[1], left: v[2], right: v[3] }
        }
    };
    Ok(Layer { op, from, kernel: (k[0], k[1]), stride: (s[0], s[1]), padding })
}

/// Parse a graph. Files with weights are searched in `dir`.
pub fn parse(text: &str, dir: &Path) -> Result<Parsed> {
    let mut graph = Graph { inputs: vec![], layers: vec![] };
    let mut choices = Vec::new();
    let mut softmax = None;
    let mut argmax = None;
    let mut a16 = false;
    let mut places = None;
    // Names of the inputs and of the results of the layers.
    let mut names: Vec<Option<&str>> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("");
        let mut words = line.split_whitespace();
        let Some(kind) = words.next() else { continue };
        let mut one = || -> Result<()> {
            let mut f = Fields::new(words.by_ref())?;
            if kind == "a16w8" {
                if a16 || !names.is_empty() { fail!("a16w8 must precede all inputs"); }
                a16 = true;
                return f.done();
            }
            if a16 && matches!(kind, "argmax" | "softmax") {
                fail!("CPU post-ops require 8-bit data");
            }
            if kind == "places" {
                let v = f.take("at")?.split(',').map(str::parse).collect::<std::result::Result<Vec<_>, _>>();
                let Ok(v) = v else { fail!("places at= needs numbers with commas") };
                if places.replace(v).is_some() {
                    fail!("a second line with places");
                }
                return f.done();
            }
            if softmax.is_some() || argmax.is_some() {
                fail!("softmax/argmax must be the last line");
            }
            if kind == "softmax" {
                let beta = f.list::<f32>("beta", 1)?[0];
                if !(beta.is_finite() && beta > 0.0) || graph.layers.is_empty() {
                    fail!("softmax needs a layer before it and a factor above 0");
                }
                softmax = Some(beta);
                return f.done();
            }
            if kind == "argmax" {
                if graph.layers.is_empty() {
                    fail!("argmax needs a layer before it");
                }
                let ty = match f.take("type")? {
                    "i32" => ArgMaxType::I32,
                    "i64" => ArgMaxType::I64,
                    "u8" => ArgMaxType::U8,
                    t => fail!("argmax type={t}: expected i32, i64 or u8"),
                };
                argmax = Some(ty);
                return f.done();
            }
            let name = f.0.remove("name");
            if name.is_some() && names.contains(&name) {
                fail!("a second tensor with this name");
            }
            if kind == "input" {
                if !graph.layers.is_empty() {
                    fail!("the inputs must come before the layers");
                }
                let s = f.list("size", 3)?;
                graph.inputs.push(Input { size: (s[0], s[1], s[2]), range: f.range("range")? });
            } else {
                let from = match f.0.remove("from") {
                    Some(list) => list
                        .split(',')
                        .map(|x| {
                            let at = names.iter().position(|n| *n == Some(x));
                            at.ok_or_else(|| Error(format!("from={x}: no such tensor above")))
                        })
                        .collect::<Result<_>>()?,
                    None if names.is_empty() => fail!("there is no input line"),
                    None if matches!(kind, "add" | "sub" | "mul" | "concat" | "interleave") => fail!("from= is missing"),
                    None => vec![names.len() - 1],
                };
                choices.push(match (f.0.remove("plan"), f.0.remove("form")) {
                    (Some(p), None) => Choice::Plans(p.split('/').map(plan).collect::<Result<_>>()?),
                    (None, None | Some("normal")) => Choice::Own,
                    (None, Some("few")) => Choice::Few { raw: false },
                    (None, Some("few16")) => Choice::Few { raw: true },
                    _ => fail!("form= must be normal, few or few16, and not together with plan="),
                });
                graph.layers.push(layer(kind, from, &mut f, dir)?);
            }
            names.push(name);
            f.done()
        };
        one().map_err(|e| Error(format!("line {}: {e}", n + 1)))?;
    }
    Ok(Parsed { graph, choices, a16, places, softmax, argmax })
}
