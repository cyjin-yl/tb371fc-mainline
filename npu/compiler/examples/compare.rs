// SPDX-License-Identifier: AGPL-3.0-only
//! Compares our networks with samples of the stock compiler.
//!
//! usage: compare DIR...   (made by prepare.py)
//!
//! The clean side may only learn whether files are equal, or where the first
//! difference is, so this program prints nothing else about a sample, only which
//! of our own choices gave the equal file. The stock
//! compiler picks one of many allowed plans; all of them are tried here. For an
//! equal network, the plans are written to DIR/checked.txt with the hash.

use std::fs::read;
use std::path::Path;

use npuc::few::{Few, firsts, seconds};
use npuc::graph::Kind;
use npuc::lower::Place;
use npuc::network::{Buffer, Compiled, Memory, code, compile_order, job, plan_graph};
use npuc::plan::{Add, all, choose_add};
use npuc::text::{form_texts, parse, plan_texts};
use npuc::{Graph, LayerPlan, Lowered, Op, compile_with};

struct Sample {
    network: Vec<u8>,
    load: [u32; 4],
    patches: Vec<[u32; 6]>,
    buffers: Vec<(u32, Vec<u8>)>,
}

fn numbers<const N: usize>(text: &str) -> [u32; N] {
    let v: Vec<u32> = text.split(' ').map(|x| x.parse().unwrap()).collect();
    v.try_into().unwrap()
}

fn sample(dir: &Path) -> Sample {
    let mut s = Sample { network: vec![], load: [0; 4], patches: vec![], buffers: vec![] };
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
        Some((tensor, word(&s.network, (0x40 + r.place) as usize).wrapping_sub(slice)))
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

/// None if equal, or what differs first. The bigger the number, the later.
fn differs(c: &Compiled, s: &Sample) -> Option<(usize, String)> {
    let base = |b: Buffer| {
        let r = c.relocations.iter().find(|r| r.buffer == b)?;
        Some(word(&s.network, (0x40 + r.place) as usize).wrapping_sub(r.value))
    };
    let constants = base(Buffer::Constants);
    let between = base(Buffer::Intermediate);
    let file = c.place(constants.unwrap_or(0), between.unwrap_or(0));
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
    if s.load[2..] != [c.first_block_size(), c.layers] {
        return Some((usize::MAX, "load arguments".into()));
    }
    let size = npuc::network::network_buffer_size(c) as u32 / 2;
    // The numbers of the tensors are free, but each tensor needs one of its own.
    let Some((last, patches)) = s.patches.split_last() else {
        return Some((usize::MAX, "load patches".into()));
    };
    let mut patches = patches.to_vec();
    let mut ours: Vec<_> = c.input_patches.iter().chain([&c.output_patch]).collect();
    patches.sort_by_key(|p| p[5]);
    ours.sort_by_key(|p| p.place);
    let same = patches.len() == ours.len()
        && patches.iter().zip(&ours).all(|(p, o)| p[1..] == [1, 4, 32, 0, o.place])
        && (0..ours.len()).all(|i| {
            (0..i).all(|k| (patches[i][0] == patches[k][0]) == (ours[i].tensor == ours[k].tensor))
        });
    if s.load[1] != size || *last != [s.load[0] + size, size, 0, 0, 0, 0] || !same {
        return Some((usize::MAX, "load patches".into()));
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

    /// Plans for the steps from `plans.len()` on whose code is equal to the sample. `at` is the
    /// place of the next code in the sample.
    fn run(&mut self, plans: &mut Vec<LayerPlan>, memory: &Memory, at: usize) -> Option<Compiled> {
        let (l, s, i) = (self.l, self.s, plans.len());
        if i == l.steps.len() {
            return self.whole(plans);
        }
        let Ok(shape) = memory.shape(l, i) else { return None };
        let theirs = &s.network[at.min(s.network.len())..];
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
                let first = word(&ours, 0) as usize;
                match first_difference(&ours[..first], theirs) {
                    None => {
                        here.extend(seconds(&shape, &p));
                        let reads = |k| matches!(k, Kind::Depthwise | Kind::Max);
                        if !p.wide && l.readers(to).all(|r| reads(r.shape.kind)) {
                            let few = p.few.map(|f| Few { raw: true, ..f });
                            here.push(LayerPlan { few, ..p });
                        }
                    }
                    Some(d) => {
                        self.differs_at(at + d, || format!("code of step {i}, few channels, at {d:#x}"));
                    }
                }
            }
        }
        for p in here {
            let mut memory = memory.clone();
            let Ok(j) = job(l, &mut memory, i, p) else { continue };
            let Ok(ours) = code(&j) else { continue };
            if let Some(d) = first_difference(&ours, theirs) {
                self.differs_at(at + d, || format!("code of step {i}, {:?}, at {d:#x}", shape.kind));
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
            let c = match compile_order(self.l, plans, order, None) {
                Ok(c) => c,
                Err(e) => {
                    self.differs_at(1, || format!("refused: {e}"));
                    return None;
                }
            };
            // First with our own places, then with those of the sample.
            let other = places(&c, self.s).map(|p| compile_order(self.l, plans, order, Some(&p)));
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
            Op::Conv { .. } => usize::from(l.kernel == (1, 1)),
            Op::Depthwise { .. } => 2,
            Op::MaxPool => 3,
            Op::AvgPool => 4,
            Op::Copy { .. } => 5,
            Op::Add { .. } => 6,
            Op::Concat => 7,
        },
        all if g.inputs.len() == 1 && all.iter().enumerate().all(|(i, l)| l.from == [i]) => 8,
        _ => 9,
    }
}

fn main() {
    // For each kind: equal, own choice equal, different, refused.
    let mut table = [[0; 4]; KINDS.len()];
    let (mut equal, mut own, mut different, mut refused) = (0, 0, 0, 0);
    let (mut strict, mut moved, mut reordered, mut numbered) = (0, 0, 0, 0);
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
        let ours = plan_graph(g, |_, _, _| Ok(None)).and_then(|(l, plans)| {
            compile_with(&l, &plans)?;
            Ok((l, plans))
        });
        let (l, own_plans) = match ours {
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
            let c = search.run(&mut Vec::new(), &Memory::new(l), 0x80);
            best = search.best;
            Some((l, c?))
        });
        match found {
            Some((l, c)) => {
                let same = own_plans == c.plans;
                equal += 1;
                own += u32::from(same);
                table[kind(g)][0] += 1;
                table[kind(g)][1] += u32::from(same);
                let plans = plan_texts(l, &c.plans);
                // What our compiler makes of the same plans must be the equal
                // file too, not one with other places, numbers or order.
                let normal = compile_with(l, &c.plans).unwrap();
                let mut note = String::new();
                if c.relocations != normal.relocations {
                    note += ", other places between layers";
                    moved += 1;
                } else if c.file != normal.file {
                    let same = |o: &&[Buffer; 3]| {
                        compile_order(l, &c.plans, **o, None).is_ok_and(|x| x.file == c.file)
                    };
                    let order = ORDERS.iter().find(same);
                    note += &format!(", other order of records {order:?}");
                    reordered += 1;
                }
                // The numbers of the tensors are not in the file, so they do not count here.
                let exact = note.is_empty();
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
                        "exact {exact}\nhash {:016x}\nplans {}\nform {}\n",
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
        "of the equal ones: strictly {strict}, other places {moved}, order {reordered}, number {numbered}"
    );
    println!("equal {equal} (own choice {own}), different {different}, refused {refused}");
}
