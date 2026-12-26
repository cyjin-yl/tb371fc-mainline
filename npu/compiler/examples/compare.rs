// SPDX-License-Identifier: AGPL-3.0-only
//! Compares our networks with samples of the stock compiler.
//!
//! usage: compare DIR...   (made by prepare.py)
//!        compare structure GRAPH DIR OUT-GRAPH   (see `structure`)
//!
//! The clean side may only learn whether files are equal, or where the first
//! difference is, so this program prints nothing else about a sample, only which
//! of our own choices gave the equal file. The stock
//! compiler picks one of many allowed plans; all of them are tried here. For an
//! equal network, the plans are written to DIR/checked.txt with the hash.

use std::fs::read;
use std::collections::BTreeMap;
use std::path::Path;

use npuc::few::{Few, firsts, seconds};
use npuc::graph::Kind;
use npuc::lower::Place;
use npuc::network::{Buffer, Compiled, Memory, Parts, Choices, code, compile_order, job, plan_graph, verify};
use npuc::plan::{Add, all, choose_add};
use npuc::text::{form_texts, parse, plan_texts};
use npuc::{Error, Graph, LayerPlan, Lowered, Op, Result, compile_with, fail, lower};

struct Sample {
    network: Vec<u8>,
    load: [u32; 4],
    patches: Vec<[u32; 6]>,
    buffers: Vec<(u32, Vec<u8>)>,
    /// For each layer of the file: its code, and its blocks as words.
    layers: Vec<Parts>,
    /// number of the layer after each chunk
    chunks: Vec<usize>,
}

/// Find the layers through the section lists. Stops where something is not as expected; the
/// comparison of the whole file finds out what.
fn find_layers(s: &mut Sample) {
    let f = &s.network;
    let mut chunk = 0x40;
    for _ in 0..word(f, 0x10).min(100) {
        let at = |i: usize| word(f, chunk + 4 * i) as usize;
        let (layers, blocks, commands) = (at(3) >> 16, at(6), at(8));
        let (mut code, mut block) = (0x40, blocks);
        let bytes = |from: usize, n: usize| f.get(chunk + from..chunk + from + n);
        for _ in 0..layers.min(1000) {
            let size = word(f, chunk + code) as usize;
            let Some(data) = bytes(code, size) else { return };
            s.layers.push((data.to_vec(), vec![]));
            code += size.max(4);
        }
        // Each layer has one block for the output, and it is the last one.
        let mut layer = s.chunks.last().copied().unwrap_or(0);
        while block < commands && layer < s.layers.len() {
            let size = word(f, chunk + block) as usize;
            let Some(data) = bytes(block, size).filter(|_| size >= 0x58) else { break };
            s.layers[layer].1.push(data.as_chunks().0.iter().map(|b| u32::from_le_bytes(*b)).collect());
            layer += usize::from(size == 0x58);
            block += size;
        }
        s.chunks.push(s.layers.len());
        chunk = at(1);
        if chunk == 0 {
            return;
        }
    }
}

fn numbers<const N: usize>(text: &str) -> [u32; N] {
    let v: Vec<u32> = text.split(' ').map(|x| x.parse().unwrap()).collect();
    v.try_into().unwrap()
}

fn sample(dir: &Path) -> Sample {
    let mut s = Sample {
        network: vec![],
        load: [0; 4],
        patches: vec![],
        buffers: vec![],
        layers: vec![],
        chunks: vec![],
    };
    for line in std::fs::read_to_string(dir.join("sample.txt")).unwrap().lines() {
        let (kind, rest) = line.split_once(' ').unwrap();
        match kind {
            "network" => s.network = read(rest).unwrap(),
            "load" => s.load = numbers(rest),
            "patch" => s.patches.push(numbers(rest)),
            _ => {
                let f: Vec<&str> = rest.splitn(3, ' ').collect();
                s.buffers.push((f[0].parse().unwrap(), read(f[2]).unwrap()));
            }
        }
    }
    find_layers(&mut s);
    s
}

fn first_difference(ours: &[u8], theirs: &[u8]) -> Option<usize> {
    let n = ours.len().min(theirs.len());
    ours.iter().zip(theirs).position(|(a, b)| a != b).or((n < ours.len()).then_some(n))
}

fn word(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}

/// Places that the sample uses for the tensors between layers.
fn places(c: &Compiled, s: &Sample) -> Option<Vec<usize>> {
    let writes = c.relocations.iter().filter_map(|r| {
        let (tensor, slice) = r.writes?;
        Some((tensor, word(&s.network, c.at(r.chunk, r.place)).wrapping_sub(slice)))
    });
    let words: Vec<(usize, u32)> = writes.collect();
    let low = words.iter().map(|w| w.1).min()?;
    let base = s.buffers.iter().find(|b| b.0 <= low && low - b.0 < b.1.len() as u32)?.0;
    let mut places = vec![None; words.iter().map(|w| w.0).max()? + 1];
    for (tensor, at) in words {
        // The parts of a concat must agree.
        if places[tensor].replace(at - base).is_some_and(|x| x != at - base) {
            return None;
        }
    }
    places.into_iter().map(|p| p.map(|p| p as usize)).collect()
}

/// The two factors of an add are free, so they are taken from the sample: 32 times the
/// same bias, then twice 32 times the same 16 bit number.
fn add_factors(s: &Sample) -> Vec<[u32; 2]> {
    let mut v = Vec::new();
    for (_, data) in &s.buffers {
        for at in (0..data.len().saturating_sub(320)).step_by(256) {
            let same = |from: usize, n: usize, size: usize| {
                (0..n).all(|i| data[from + i] == data[from + i % size])
            };
            if same(at, 128, 4) && same(at + 256, 64, 2) && same(at + 320, 64, 2) {
                let one = |at| u32::from(u16::from_le_bytes([data[at], data[at + 1]]));
                let (a, b) = (one(at + 256), one(at + 320));
                for w in [[a, b], [b, a]] {
                    if a > 0 && b > 0 && !v.contains(&w) {
                        v.push(w);
                    }
                }
            }
        }
    }
    v
}

fn add_plans(shape: &npuc::graph::Shape, s: &Sample) -> Vec<LayerPlan> {
    let Ok(own) = choose_add(shape, [1.0, 1.0]) else { return vec![] };
    let mut v = Vec::new();
    for weights in add_factors(s) {
        for e in [2, 4, 8, 16] {
            for a in (e..=256).step_by(e as usize) {
                for nin in 1..=(512 / a).min(8) {
                    for nout in 1..=(1008 / a).min(8) {
                        v.push(LayerPlan { nin, nout, add: Some(Add { a, e, weights }), ..own });
                    }
                }
            }
        }
    }
    v
}

/// Address of the constants of the sample, and our file with the addresses of the sample.
fn placed(c: &Compiled, s: &Sample) -> (Option<u32>, Vec<u8>) {
    let base = |b: Buffer| {
        let r = c.relocations.iter().find(|r| r.buffer == b)?;
        Some(word(&s.network, c.at(r.chunk, r.place)).wrapping_sub(r.value))
    };
    let constants = base(Buffer::Constants);
    let between = base(Buffer::Intermediate);
    (constants, c.place(constants.unwrap_or(0), between.unwrap_or(0)))
}

/// None if equal, or what differs first. The bigger the number, the later.
fn differs(c: &Compiled, s: &Sample) -> Option<(usize, String)> {
    let (constants, file) = placed(c, s);
    if let Some(at) = first_difference(&file, &s.network) {
        return Some((at, format!("network at {at:#x}")));
    }
    let end = file.len();
    if let Some(a) = constants {
        let Some((_, data)) = s.buffers.iter().find(|b| b.0 == a) else {
            return Some((end, "address of the constants".into()));
        };
        if let Some(at) = first_difference(&c.constants, data) {
            return Some((end + at, format!("constants at {at:#x}")));
        }
        if c.constants.len() != data.len() {
            return Some((end + data.len(), "size of the constants".into()));
        }
    }
    load_differs(c, s).map(|what| (usize::MAX, what.into()))
}

/// The same for the arguments of the load call.
fn load_differs(c: &Compiled, s: &Sample) -> Option<&'static str> {
    if s.load[2..] != [c.first_block_size(), c.layers] {
        return Some("load arguments");
    }
    let size = npuc::network::network_buffer_size(c) as u32 / 2;
    // The numbers of the tensors are free, but each tensor needs one of its own.
    let Some((last, patches)) = s.patches.split_last() else {
        return Some("load patches");
    };
    let mut patches = patches.to_vec();
    let mut ours: Vec<_> = c.input_patches.iter().chain([&c.output_patch]).collect();
    patches.sort_by_key(|p| (p[1], p[5]));
    ours.sort_by_key(|p| (p.chunk, p.place));
    let same = patches.len() == ours.len()
        && patches.iter().zip(&ours).all(|(p, o)| p[1..] == [o.chunk, 4, 32, 0, o.place])
        && (0..ours.len()).all(|i| {
            (0..i).all(|k| (patches[i][0] == patches[k][0]) == (ours[i].tensor == ours[k].tensor))
        });
    if s.load[1] != size || *last != [s.load[0] + size, size, 0, 0, 0, 0] || !same {
        return Some("load patches");
    }
    None
}

fn numbers_differ(c: &Compiled, s: &Sample) -> bool {
    let ours = c.input_patches.iter().chain([&c.output_patch]).map(|p| p.tensor);
    !ours.eq(s.patches[..s.patches.len() - 1].iter().map(|p| p[0]))
}

/// Orders of the records after those of the inputs.
const ORDERS: [[Buffer; 3]; 6] = {
    use Buffer::{Constants as C, Intermediate as T, Output as O};
    [[O, T, C], [O, C, T], [C, O, T], [C, T, O], [T, O, C], [T, C, O]]
};

/// What differs first between our layers and those of the sample from `at` on: how far it is, and
/// its name. The address and the distance of the two inputs of an add come later.
fn layers_differ(ours: &[Parts], theirs: &[Parts], at: usize) -> Option<(usize, String)> {
    for (i, a) in ours.iter().enumerate() {
        let Some(b) = theirs.get(at + i) else { return Some((0, "the sample has fewer layers".into())) };
        if let Some(d) = first_difference(&a.0, &b.0) {
            return Some((d, format!("code at {d:#x}")));
        }
        let add = a.1.len() == 4 && a.1[0][2] == 0x88601;
        for (k, (x, y)) in a.1.iter().zip(&b.1).enumerate() {
            let free = |w: usize| w == 4 || add && k == 0 && w == 15;
            let differs = |w: &usize| !free(*w) && x.get(*w) != y.get(*w);
            if let Some(w) = (0..x.len().max(y.len())).find(differs) {
                return Some((0x800 + 64 * k + w, format!("block {k} word {w}")));
            }
        }
        if a.1.len() != b.1.len() {
            return Some((0xfff, "number of blocks".into()));
        }
    }
    None
}

struct Search<'a> {
    l: &'a Lowered<'a>,
    s: &'a Sample,
    /// How far the best plans came, and what differs there.
    best: (usize, String),
    /// Whole files that may still be made.
    left: u32,
}

impl Search<'_> {
    fn differs_at(&mut self, at: usize, what: impl FnOnce() -> String) {
        if at > self.best.0 {
            self.best = (at, what());
        }
    }

    /// Plans for the steps from `plans.len()` on whose code and blocks are equal to the sample.
    /// `at` is the number of the next layer in the sample.
    fn run(&mut self, plans: &mut Vec<LayerPlan>, memory: &Memory, at: usize) -> Option<Compiled> {
        let (l, s, i) = (self.l, self.s, plans.len());
        if i == l.steps.len() {
            return self.whole(plans);
        }
        let Ok(shape) = memory.shape(l, i) else { return None };
        let to = l.steps[i].to;
        let exact = l.tensors[to].place == Place::Output;
        let mut here = match shape.kind {
            Kind::Add => add_plans(&shape, s),
            _ => all(&shape, exact),
        };
        // The form for few channels: first the plans for its first layer alone.
        if shape.kind == Kind::Conv && shape.d < 16 {
            for p in firsts(&shape, exact) {
                let Ok(j) = job(l, &mut memory.clone(), i, p) else { continue };
                let Ok(ours) = code(&j) else { continue };
                match layers_differ(&ours[..1], &s.layers, at) {
                    None => {
                        here.extend(seconds(&shape, &p));
                        let reads = |k| matches!(k, Kind::Depthwise | Kind::Max);
                        if !p.wide && l.readers(to).all(|r| reads(r.shape.kind)) {
                            let few = p.few.map(|f| Few { raw: true, ..f });
                            here.push(LayerPlan { few, ..p });
                        }
                    }
                    Some(d) => {
                        self.differs_at(at * 0x1000 + d.0, || format!("step {i}, few channels, {}", d.1));
                    }
                }
            }
        }
        for p in here {
            let mut memory = memory.clone();
            let Ok(j) = job(l, &mut memory, i, p) else { continue };
            let Ok(ours) = code(&j) else { continue };
            if let Some(d) = layers_differ(&ours, &s.layers, at) {
                self.differs_at(at * 0x1000 + d.0, || format!("step {i}, {:?}, {}", shape.kind, d.1));
                continue;
            }
            if self.left == 0 {
                return None;
            }
            plans.push(p);
            if let Some(c) = self.run(plans, &memory, at + ours.len()) {
                return Some(c);
            }
            plans.pop();
        }
        None
    }

    fn whole(&mut self, plans: &[LayerPlan]) -> Option<Compiled> {
        for order in ORDERS {
            self.left = self.left.saturating_sub(1);
            let chunks = Some(&self.s.chunks[..]);
            let c = match compile_order(self.l, plans, &Choices { order, places: None, chunks }) {
                Ok(c) => c,
                Err(e) => {
                    self.differs_at(usize::MAX - 1, || format!("refused: {e}"));
                    return None;
                }
            };
            // First with our own places, then with those of the sample.
            let other = places(&c, self.s).map(|p| compile_order(self.l, plans, &Choices { order, places: Some(&p), chunks }));
            if let Some(Err(e)) = &other {
                self.differs_at(2, || format!("places of the sample: {e}"));
            }
            for c in [Some(c), other.and_then(Result::ok)].into_iter().flatten() {
                match differs(&c, self.s) {
                    None => return Some(c),
                    Some((at, what)) => self.differs_at(at, || what),
                }
            }
        }
        None
    }
}

const KINDS: [&str; 10] = [
    "conv", "conv 1x1", "depthwise", "max pool", "average pool", "copy", "add", "concat", "chains",
    "branches",
];

fn kind(g: &Graph) -> usize {
    match &g.layers[..] {
        [l] => match l.op {
            Op::Conv { .. } | Op::ConvLut { .. } => usize::from(l.kernel == (1, 1)),
            Op::Depthwise { .. } => 2,
            Op::MaxPool => 3,
            Op::AvgPool => 4,
            Op::Copy { .. } | Op::Relu { .. } | Op::Lut { .. } | Op::Reshape { .. } => 5,
            Op::Add { .. } | Op::Sub { .. } | Op::Mul { .. } => 6,
            Op::Concat | Op::Broadcast { .. } | Op::Interleave { .. } => 7,
            Op::Select { .. } => 1,
        },
        all if g.inputs.len() == 1 && all.iter().enumerate().all(|(i, l)| l.from == [i]) => 8,
        _ => 9,
    }
}

/// Whether the network GRAPH, compiled with the plans of an equal sample, has the same structure:
/// only words may differ whose values the format page explains with weights, biases and ranges.
/// Writes GRAPH with these plans to OUT, which must be in the same directory.
fn structure(graph: &str, dir: &Path, out: &str) -> Result<bool> {
    let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| Error(format!("{}: {e}", p.display())));
    let checked = read(&dir.join("checked.txt"))?;
    let field = |name: &str| checked.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' '));
    if field("exact") != Some("true") {
        fail!("the sample is not exactly equal to our file");
    }
    let mut plans = field("plans").unwrap_or("").split(' ');
    let mut with_plans = |text: &str| -> String {
        let mut add = |line: &str| match line.split(' ').next() {
            Some("input" | "softmax" | "") | None => format!("{line}\n"),
            _ => format!("{line} plan={}\n", plans.next().unwrap_or("missing")),
        };
        text.lines().map(&mut add).collect()
    };
    let graph = Path::new(graph);
    let text = with_plans(&read(graph)?);
    if plans.next().is_some() {
        fail!("the sample has more layers");
    }
    let places = field("places").map_or(String::new(), |p| format!("places at={p}\n"));
    let text = text + &places;
    std::fs::write(out, &text).map_err(|e| Error(format!("{out}: {e}")))?;
    let c = parse(&text, graph.parent().unwrap_or(Path::new(".")))?.compile()?;
    let s = sample(dir);
    let (constants, ours) = placed(&c, &s);
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    let mut other: Vec<String> = Vec::new();
    let (mut layer, mut words) = (0, 0);
    // The header has the size of the file. The buffer of the sample is longer.
    if ours.len() > s.network.len() || c.constants.is_empty() {
        other.push("size of the file".into());
    }
    let mut differs = |at: usize, fields: &[(&'static str, u32)], what: &dyn Fn() -> String| {
        let mut x = word(&ours, at) ^ word(&s.network, at);
        words += 1;
        for (name, mask) in fields {
            if x & mask != 0 {
                *kinds.entry(name).or_default() += 1;
                x &= !mask;
            }
        }
        if x != 0 {
            other.push(what());
        }
    };
    let mut seen = 0x40;
    (0..0x40).step_by(4).for_each(|at| differs(at, &[], &|| format!("header at {at:#x}")));
    for &(start, size) in &c.chunks {
        let start = start as usize;
        let at = |i: usize| word(&ours, start + 4 * i) as usize;
        let (layers, mut code, blocks, commands) = (at(3) >> 16, 0x40, at(6), at(8));
        (0..0x40).step_by(4).for_each(|i| differs(start + i, &[], &|| format!("section list at {i:#x}")));
        let first = layer;
        for _ in 0..layers {
            let size = word(&ours, start + code) as usize;
            for i in (0..size).step_by(4) {
                // From the third row of 16 bytes on there is one instruction in each.
                let row = start + code + (i & !15);
                // SHIFT has one of two places, and one of two first words.
                let tag = match (word(&ours, row), word(&ours, row + 12)) {
                    (0x5100_0000 | 0x1100_0000, 0x2820_0000 | 0x2824_0000) => 0x2820_0000,
                    (_, 0x2820_0000) => 0,
                    (_, tag) => tag,
                };
                let fields: &[(&str, u32)] = match (i >= 48, tag, i % 16) {
                    (true, 0x2820_0000, 4) => &[("shifts e1, e2", 0x7fe0)],
                    (true, 0x2b00_0000, 0) => &[("zero point of the input", 0xffff_0000)],
                    (true, 0x2b00_0000, 4) => &[
                        ("zero point of the output", 0xfffc_0000),
                        ("zero point of the weights", 0x3_fffe),
                        ("zero point of the input", 1),
                    ],
                    (true, 0x2b00_0000, 8) => &[("factor m", 0x7_fff8), ("zero point of the output", 7)],
                    _ => &[],
                };
                differs(start + code + i, fields, &|| format!("code of layer {layer} at {i:#x}"));
            }
            code += size;
            layer += 1;
        }
        let (mut block, mut n) = (blocks, first);
        while block < commands && word(&ours, start + block) >= 0x58 {
            let size = word(&ours, start + block) as usize;
            for i in 0..size / 4 {
                let fields: &[(&str, u32)] =
                    if size > 0x78 && i == 31 { &[("padding byte (zero point)", 0xffff)] } else { &[] };
                differs(start + block + 4 * i, fields, &|| format!("block of layer {n}, {size:#x} bytes, word {i}"));
            }
            n += usize::from(size == 0x58);
            block += size;
        }
        for i in (block..size as usize).step_by(4) {
            differs(start + i, &[], &|| format!("commands at {i:#x}"));
        }
        seen = start + size as usize;
    }
    (seen..ours.len()).step_by(4).for_each(|at| differs(at, &[], &|| format!("relocation table at {at:#x}")));
    if words * 4 != ours.len() {
        other.push("not every word was compared".into());
    }
    if !s.buffers.iter().any(|b| Some(b.0) == constants && b.1.len() == c.constants.len()) {
        other.push("size of the constants".into());
    }
    other.extend(load_differs(&c, &s).map(String::from));
    println!("{words} words, {} layers, {} chunks, hash {:016x}", c.layers, c.chunks.len(), c.hash());
    for (name, n) in &kinds {
        println!("differs, allowed: {name}, {n} words");
    }
    other.iter().take(20).for_each(|o| println!("differs, NOT allowed: {o}"));
    println!("same structure: {}", if other.is_empty() { "yes" } else { "no" });
    Ok(other.is_empty())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let [_, mode, graph, dir, out] = &args[..]
        && mode == "structure"
    {
        let result = structure(graph, Path::new(dir), out);
        if let Err(e) = &result {
            println!("same structure: no, {e}");
        }
        std::process::exit(i32::from(!result.unwrap_or(false)));
    }
    // For each kind: equal, own choice equal, different, refused.
    let mut table = [[0; 4]; KINDS.len()];
    let (mut equal, mut own, mut different, mut refused) = (0, 0, 0, 0);
    let (mut strict, mut unsafe_, mut moved, mut reordered, mut numbered) = (0, 0, 0, 0, 0);
    for dir in std::env::args().skip(1) {
        let dir = Path::new(&dir);
        if !dir.join("graph.txt").exists() {
            println!("{}: no graph.txt, skipped", dir.display());
            continue;
        }
        let name = dir.file_name().unwrap().to_string_lossy();
        let text = std::fs::read_to_string(dir.join("graph.txt")).unwrap();
        let parsed = match parse(&text, dir) {
            Ok(p) => p,
            Err(e) => {
                println!("{name}: refused: {e}");
                refused += 1;
                continue;
            }
        };
        let g = &parsed.graph;
        // Our own choice. It can be refused where the sample has something that we do not want.
        let ours = plan_graph(g, |_, _, _| Ok(None)).and_then(|(l, plans)| {
            compile_with(&l, &plans)?;
            Ok(plans)
        });
        let l = match lower(g) {
            Ok(c) => c,
            Err(e) => {
                println!("{name}: refused: {e}");
                refused += 1;
                table[kind(g)][3] += 1;
                continue;
            }
        };
        let s = sample(dir);
        // The sample may have one more copy at the end.
        let mut all = vec![l.clone()];
        all.extend(l.with_copy());
        let mut best = (0, String::from("no plan"));
        let found = all.iter().find_map(|l| {
            let mut search = Search { l, s: &s, best: best.clone(), left: 3000 };
            let c = search.run(&mut Vec::new(), &Memory::new(l), 0);
            best = search.best;
            Some((l, c?))
        });
        match found {
            Some((l, c)) => {
                let same = ours.as_ref().is_ok_and(|p| *p == c.plans);
                equal += 1;
                own += u32::from(same);
                table[kind(g)][0] += 1;
                table[kind(g)][1] += u32::from(same);
                let plans = plan_texts(l, &c.plans);
                // What our compiler makes of the same plans must be the equal
                // file too, not one with other places, numbers or order.
                let order = if l.steps[l.steps.len() - 1].layer == 0 { ORDERS[0] } else { ORDERS[5] };
                let mut choices = Choices { order, places: None, chunks: None };
                let mut normal = compile_order(l, &c.plans, &choices).unwrap();
                let mut note = String::new();
                if let Err(e) = verify(l, &normal) {
                    note += &format!(", we refuse this file: {e}");
                    unsafe_ += 1;
                } else if let Err(e) = &ours {
                    note += &format!(", own choice refused: {e}");
                }
                if c.chunks != normal.chunks {
                    note += ", other chunks";
                    moved += 1;
                } else if c.relocations != normal.relocations {
                    note += ", other places between layers";
                    moved += 1;
                } else if c.file != normal.file {
                    let same = |o: &&[Buffer; 3]| {
                        compile_order(l, &c.plans, &Choices { order: **o, places: None, chunks: None }).is_ok_and(|x| x.file == c.file)
                    };
                    let order = ORDERS.iter().find(same);
                    note += &format!(", other order of records {order:?}");
                    reordered += 1;
                }
                // The numbers of the tensors are not in the file, so they do not count here.
                // The graph text can give other places, so they do not count either.
                let mut places = String::new();
                if c.places != normal.places {
                    choices.places = Some(&c.places);
                    normal = compile_order(l, &c.plans, &choices).unwrap();
                    let list: Vec<String> = c.places.iter().map(usize::to_string).collect();
                    places = format!("places {}\n", list.join(","));
                }
                let exact = normal.file == c.file && verify(l, &normal).is_ok();
                if numbers_differ(&c, &s) {
                    note += ", other numbers of the tensors";
                    numbered += 1;
                }
                let choice = if same { "too" } else { "differs" };
                println!("{name}: equal, own choice {choice}{note}");
                strict += u32::from(exact);
                std::fs::write(
                    dir.join("checked.txt"),
                    format!(
                        "exact {exact}\nhash {:016x}\n{places}plans {}\nform {}\n",
                        normal.hash(),
                        plans.join(" "),
                        form_texts(l, &c.plans).unwrap().join("\nform ")
                    ),
                )
                .unwrap();
            }
            None => {
                different += 1;
                table[kind(g)][2] += 1;
                println!("{name}: different, {}", best.1);
            }
        }
    }
    for (name, [equal, own, different, refused]) in KINDS.iter().zip(table) {
        println!("{name}: equal {equal} (own choice {own}), different {different}, refused {refused}");
    }
    println!(
        "of the equal ones: strictly {strict}, refused by us {unsafe_}, other places or chunks {moved} (exact with them), order {reordered}, number {numbered}"
    );
    println!("equal {equal} (own choice {own}), different {different}, refused {refused}");
}
