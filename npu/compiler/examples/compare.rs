// SPDX-License-Identifier: MIT
//! Compares our networks with samples of the stock compiler.
//!
//! usage: compare DIR...   (made by prepare.py)
//!
//! The clean side may only learn whether files are equal, or where the first
//! difference is, so this program prints nothing else about a sample. The stock
//! compiler picks one of many allowed plans; all of them are tried here. For an
//! equal network, the plans are written to DIR/checked.txt with the hash.

use std::fs::read;
use std::path::Path;

use npuc::network::{Buffer, Compiled, compile_order, layer_code};
use npuc::plan::{all, check};
use npuc::text::{parse, plan_text};
use npuc::{Graph, LayerPlan, compile};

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
    let want = [
        [c.input_patch.tensor, 1, 4, 32, 0, c.input_patch.place],
        [c.output_patch.tensor, 1, 4, 32, 0, c.output_patch.place],
        [s.load[0] + size, size, 0, 0, 0, 0],
    ];
    if s.load[1] != size || s.patches[..] != want {
        return Some((usize::MAX, "load patches".into()));
    }
    None
}

const ORDERS: [[Buffer; 4]; 6] = {
    use Buffer::{Constants as C, Input as I, Intermediate as T, Output as O};
    [[I, O, T, C], [I, O, C, T], [I, C, O, T], [I, C, T, O], [I, T, O, C], [I, T, C, O]]
};

/// Plans for the layers from `i` on whose code is equal to the sample.
fn search(g: &Graph, s: &Sample, plans: &mut Vec<LayerPlan>, at: usize, best: &mut (usize, String), left: &mut u32) -> Option<Compiled> {
    let i = plans.len();
    if i == g.layers.len() {
        for order in &ORDERS {
            *left = left.saturating_sub(1);
            let c = match compile_order(g, plans, order) {
                Ok(c) => c,
                Err(e) => {
                    *best = (best.0.max(1), format!("refused: {e}"));
                    return None;
                }
            };
            match differs(&c, s) {
                None => return Some(c),
                Some(d) if d.0 > best.0 => *best = d,
                _ => {}
            }
        }
        return None;
    }
    let shape = g.shapes().unwrap()[i];
    for p in all(&shape, &g.layers[i].op, i + 1 == g.layers.len()) {
        debug_assert!(check(&shape, &g.layers[i].op, &p).is_ok());
        let Ok(code) = layer_code(g, i, p) else { continue };
        if let Some(d) = first_difference(&code, &s.network[at.min(s.network.len())..]) {
            if at + d > best.0 {
                *best = (at + d, format!("code of layer {i} at {d:#x}"));
            }
            continue;
        }
        if *left == 0 {
            return None;
        }
        plans.push(p);
        if let Some(c) = search(g, s, plans, at + code.len(), best, left) {
            return Some(c);
        }
        plans.pop();
    }
    None
}

fn main() {
    let (mut equal, mut own, mut different, mut refused) = (0, 0, 0, 0);
    for dir in std::env::args().skip(1) {
        let dir = Path::new(&dir);
        let name = dir.file_name().unwrap().to_string_lossy();
        let text = std::fs::read_to_string(dir.join("graph.txt")).unwrap();
        let g = match parse(&text, dir) {
            Ok(p) => p.graph,
            Err(e) => {
                println!("{name}: refused: {e}");
                refused += 1;
                continue;
            }
        };
        let ours = match compile(&g) {
            Ok(c) => c,
            Err(e) => {
                println!("{name}: refused: {e}");
                refused += 1;
                continue;
            }
        };
        let s = sample(dir);
        let (mut best, mut left) = ((0, String::from("no plan")), 3000);
        match search(&g, &s, &mut Vec::new(), 0x80, &mut best, &mut left) {
            Some(c) => {
                let same = ours.plans == c.plans;
                equal += 1;
                own += u32::from(same);
                let plans: Vec<String> = c.plans.iter().map(plan_text).collect();
                println!("{name}: equal, own choice {}", if same { "too" } else { "differs" });
                // The hash is of our usual order of records; the order has no effect.
                let hash = npuc::compile_with(&g, &c.plans).unwrap().hash();
                let exact = c.hash() == hash;
                std::fs::write(
                    dir.join("checked.txt"),
                    format!("hash {hash:016x}\nexact {exact}\nplans {}\n", plans.join(" ")),
                )
                .unwrap();
            }
            None => {
                different += 1;
                println!("{name}: different, {}", best.1);
            }
        }
    }
    println!("equal {equal} (own choice {own}), different {different}, refused {refused}");
}
