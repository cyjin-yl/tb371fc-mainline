// SPDX-License-Identifier: AGPL-3.0-only
//! Command line of the compiler and runner. See README.md.

use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use npuc::reference::{Rounding, run_layers, run_plans, run_tensors};
use npuc::text::{Parsed, Part, form_texts, parse, plan_texts};
use npuc::{Compiled, Error, Lowered, Range, Result, drm, fail};

const USAGE: &str = "\
npuc import MODEL.tflite OUT-DIR    write graph.txt and the weights of a quantised model
npuc compile GRAPH OUT-DIR          write network, constants, patch list and bounds of all blocks;
                                    a long network gives several files in part0, part1, ...
npuc reference GRAPH INPUT OUTPUT [LAYERS-DIR]
                                    run in software; several inputs: names with commas;
                                    with the result of each layer in LAYERS-DIR
npuc run GRAPH INPUT OUTPUT HASH    run on the NPU if the network has this hash; several
                                    parts: hashes with commas
npuc trace GRAPH HASH INPUT         run on the NPU and compare the tensors between layers that are
                                    still in memory, and the output
npuc check GRAPH HASH [INPUT...]    run on the NPU with these or five other test inputs, compare
                                    with software; fails if a byte differs by more than 1";

fn load(path: &str) -> Result<Parsed> {
    let path = Path::new(path);
    let text = std::fs::read_to_string(path).map_err(|e| Error(format!("{e}")))?;
    parse(&text, path.parent().unwrap_or(Path::new(".")))
}

fn read(path: &str) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| Error(format!("{path}: {e}")))
}

/// One file for each input of the graph.
fn read_all(paths: &str) -> Result<Vec<Vec<u8>>> {
    paths.split(',').map(read).collect()
}

fn write(path: impl AsRef<Path>, data: &[u8]) -> Result<()> {
    let path = path.as_ref();
    std::fs::write(path, data).map_err(|e| Error(format!("{}: {e}", path.display())))
}

fn device(c: &Compiled, hash: &str) -> Result<drm::Loaded> {
    if format!("{:016x}", c.hash()) != hash {
        fail!("the network has the hash {:016x}, not {hash}; it was not started", c.hash());
    }
    drm::Device::open(Path::new("/dev/accel/accel0"))?.load(c)
}

/// Bytes that look random but are always the same.
fn noise(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        (x >> 11) as u8
    };
    (0..n).map(|_| next()).collect()
}

/// The three largest values and their channels.
fn best(data: &[u8]) -> String {
    let mut order: Vec<usize> = (0..data.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(data[i]));
    order.iter().take(3).map(|&i| format!(" {i} ({})", data[i])).collect()
}

/// `given`: inputs for a network with one input. Works for both single-file and multi-file networks.
fn check_parts(graph_inputs: &[(u32, u32, u32)], parts: Vec<(Part, String)>, given: &[&str]) -> Result<()> {
    let mut compiled = Vec::with_capacity(parts.len());
    for (p, hash) in &parts {
        let c = p.parsed.compile()?;
        if format!("{:016x}", c.hash()) != *hash {
            fail!("the network has the hash {:016x}, not {hash}; it was not started", c.hash());
        }
        compiled.push(c);
    }
    // Five times the data for all inputs of the graph.
    let own = if given.is_empty() { 5 } else { 0 };
    let mut inputs: Vec<Vec<Vec<u8>>> = (0..own as u32)
        .map(|kind| {
            let one = |(at, &(h, w, d)): (u32, &(u32, u32, u32))| {
                let (n, d) = ((h * w * d) as usize, d as usize);
                match kind {
                    3 => (0..n).map(|i| (i / d + i % d * 7) as u8).collect(),
                    4 => vec![128; n],
                    _ => noise(n, 1 + kind + 10 * at),
                }
            };
            (0..).zip(graph_inputs).map(one).collect()
        })
        .collect();
    for path in given {
        inputs.push(vec![read(path)?]);
    }
    let last_out = parts.last().map_or(0, |(p, _)| p.output);
    let run_soft = |input: &[Vec<u8>], rounding: Rounding| -> Result<Vec<u8>> {
        let mut tensors: HashMap<usize, Vec<u8>> = input.iter().cloned().enumerate().collect();
        for ((p, _), c) in parts.iter().zip(&compiled) {
            let (l, _) = p.parsed.steps()?;
            let p_in: Vec<Vec<u8>> = p.inputs.iter().map(|id| tensors[id].clone()).collect();
            let out = run_plans(&l, &c.plans, &p_in, rounding)?;
            tensors.insert(p.output, out);
        }
        Ok(tensors.remove(&last_out).unwrap_or_default())
    };
    let mut states: Vec<HashMap<usize, Vec<u8>>> =
        inputs.iter().map(|inp| inp.iter().cloned().enumerate().collect()).collect();
    let mut total_ms = 0.0;
    for (idx, ((p, hash), c)) in parts.iter().zip(&compiled).enumerate() {
        let (l, _) = p.parsed.steps()?;
        let mut npu = device(c, hash)?;
        for state in &mut states {
            let p_in: Vec<Vec<u8>> = p.inputs.iter().map(|id| state[id].clone()).collect();
            // Filled with other bytes, to notice places that are not written.
            let expected = run_plans(&l, &c.plans, &p_in, Rounding::default())?;
            npu.fill_output(!expected[0]);
            let out = npu.run(&p_in)?;
            if parts.len() > 1 {
                let diff = out.iter().zip(&expected).filter(|(a, b)| a != b).count();
                let worst = out.iter().zip(&expected).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                if diff > 0 {
                    eprintln!("  part {idx} mismatch: {diff} of {} differ, worst {worst}", out.len());
                }
            }
            state.insert(p.output, out);
        }
        let start = Instant::now();
        for _ in 0..20 {
            npu.start()?;
        }
        let ms = start.elapsed().as_secs_f64() * 1000.0 / 20.0;
        if parts.len() > 1 {
            println!("part {idx} (from layer {}): {ms:.3} ms for one run", p.first);
        }
        total_ms += ms;
    }
    let results: Vec<Vec<u8>> =
        states.into_iter().map(|mut s| s.remove(&last_out).unwrap_or_default()).collect();
    for (i, (input, got)) in inputs.iter().zip(&results).enumerate() {
        if let Some(path) = given.get(i) {
            let expected = run_soft(input, Rounding::default())?;
            let n = got.iter().zip(&expected).filter(|(a, b)| a != b).count();
            println!("{path}: {n} of {} bytes differ, best on the NPU{}, in software{}", got.len(), best(got), best(&expected));
        }
    }
    // Largest difference and number of unequal bytes with the rounding that fits best.
    let mut best_diff = (u8::MAX, usize::MAX);
    for (first, second) in [(true, true), (true, false), (false, true), (false, false)] {
        let (mut equal, mut one, mut worst, mut all) = (0, 0, 0u8, 0);
        for (input, got) in inputs.iter().zip(&results) {
            for (a, b) in run_soft(input, Rounding { first, second })?.iter().zip(got) {
                let diff = a.abs_diff(*b);
                equal += usize::from(diff == 0);
                one += usize::from(diff == 1);
                worst = worst.max(diff);
                all += 1;
            }
        }
        println!("first={first} second={second}: {equal} of {all} equal, {one} by 1, worst {worst}");
        best_diff = best_diff.min((worst, all - equal));
    }
    let clipped = results.iter().flatten().filter(|&&b| b == 0 || b == 255).count();
    println!("{clipped} bytes are 0 or 255");
    match best_diff {
        (0, _) => println!("result: equal"),
        (1, n) => println!("result: {n} bytes differ by 1"),
        (worst, n) => fail!("result: {n} bytes differ, by up to {worst}"),
    }
    println!("{total_ms:.3} ms for one run");
    Ok(())
}

/// Compare the tensors that a run leaves behind with the software.
fn trace(l: &Lowered, c: &Compiled, hash: &str, input: Vec<Vec<u8>>) -> Result<()> {
    let (want, bytes) = run_tensors(l, &c.plans, &input, Rounding::default())?;
    let mut npu = device(c, hash)?;
    let output = npu.run(&input)?;
    let memory = npu.intermediate(c.intermediate_size);
    let show = |i: usize, got: Vec<u16>| {
        let want = &want[l.steps[i].to];
        let pairs = || got.iter().zip(want);
        let differ = pairs().filter(|(a, b)| a != b).count();
        let worst = pairs().map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        println!("step {i}: {differ} of {} differ, by up to {worst}", want.len());
        for (k, (a, b)) in pairs().enumerate().filter(|(_, (a, b))| a != b).take(6) {
            println!("    value {k}: NPU {a}, software {b}");
        }
    };
    for &(i, at) in &c.left {
        let (h, w, d) = l.tensors[l.steps[i].to].size;
        // A tensor with extra columns in memory looks different here.
        let ow = w as usize;
        let slot = 32 * bytes[l.steps[i].to] as usize;
        let mut got = Vec::new();
        for (y, x, k) in (0..h).flat_map(|y| (0..w).flat_map(move |x| (0..d).map(move |k| (y, x, k)))) {
            let (y, x, k) = (y as usize, x as usize, k as usize);
            let groups = d.div_ceil(32) as usize;
            if slot == 64 {
                // [y][x][group][32]
                let p = at + ((y * ow + x) * groups + k / 32) * 64 + k % 32 * 2;
                got.push(u16::from_le_bytes([memory[p], memory[p + 1]]));
            } else {
                got.push(memory[at + ((y * groups + k / 32) * ow + x) * 32 + k % 32].into());
            }
        }
        show(i, got);
    }
    show(l.steps.len() - 1, output.iter().map(|&x| x.into()).collect());
    Ok(())
}

fn compile_part(part: &Parsed, out: &Path) -> Result<()> {
    std::fs::create_dir_all(out).map_err(|e| Error(format!("{}: {e}", out.display())))?;
    let (l, _) = part.steps()?;
    let c = part.compile()?;
    write(out.join("network.bin"), &c.file)?;
    write(out.join("constants.bin"), &c.constants)?;
    let mut text = format!(
        "first_block_size {}\nlayers {}\nintermediate_size {}\noutput_size {}\n",
        c.first_block_size(),
        c.layers,
        c.intermediate_size,
        c.output_size
    );
    for r in &c.relocations {
        text += &format!("{:?} chunk {} place {:#x} value {:#x}\n", r.buffer, r.chunk, r.place, r.value);
    }
    write(out.join("patches.txt"), text.as_bytes())?;
    let bounds = npuc::check::check(&c)?;
    let lines: String = bounds.iter().map(|b| format!("{b}\n")).collect();
    write(out.join("bounds.txt"), lines.as_bytes())?;
    for p in plan_texts(&l, &c.plans) {
        println!("plan={p}");
    }
    for f in form_texts(&l, &c.plans)? {
        println!("form {f}");
    }
    println!("{} layers, {} blocks, all inside their tensors", c.layers, bounds.len());
    println!("hash {:016x}", c.hash());
    Ok(())
}

/// Write the real numbers of the softmax if there is one, else the bytes.
fn finish(softmax: Option<(f32, u32, Range)>, output: &str, data: &[u8]) -> Result<()> {
    let Some((beta, channels, range)) = softmax else { return write(output, data) };
    let v = npuc::reference::softmax(data, channels, range, beta)?;
    write(output, &v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>())
}

/// Factor, channels and range for [`finish`].
fn softmax(parsed: &Parsed) -> Result<Option<(f32, u32, Range)>> {
    let Some(beta) = parsed.softmax else { return Ok(None) };
    let Some(last) = npuc::lower::sizes(&parsed.graph)?.pop() else { return Ok(None) };
    Ok(Some((beta, last.size.2, last.range)))
}

/// The parts of the network, each with its hash.
fn with_hashes(parsed: Parsed, hashes: &str) -> Result<Vec<(Part, String)>> {
    let parts = parsed.parts()?;
    if hashes.split(',').count() != parts.len() {
        fail!("the network has {} parts, each needs a hash", parts.len());
    }
    Ok(parts.into_iter().zip(hashes.split(',').map(String::from)).collect())
}

fn main_() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["import", model, out] => {
            let out = Path::new(out);
            std::fs::create_dir_all(out).map_err(|e| Error(format!("{}: {e}", out.display())))?;
            npuc::tflite::import(&read(model)?)?.write(out)?;
        }
        ["compile", graph, out] => {
            let parts = load(graph)?.parts()?;
            let several = parts.len() > 1;
            for (i, p) in parts.iter().enumerate() {
                let mut dir = Path::new(out).to_path_buf();
                if several {
                    dir = dir.join(format!("part{i}"));
                    println!("part {i}: from layer {}", p.first);
                }
                compile_part(&p.parsed, &dir)?;
            }
        }
        ["reference", graph, input, output, ref layers @ ..] if layers.len() < 2 => {
            let parsed = load(graph)?;
            let softmax = softmax(&parsed)?;
            let mut tensors: HashMap<usize, Vec<u8>> = read_all(input)?.into_iter().enumerate().collect();
            let mut last_out = 0;
            for p in parsed.parts()? {
                let (l, plans) = p.parsed.steps()?;
                let p_in: Vec<Vec<u8>> = p.inputs.iter().map(|id| tensors[id].clone()).collect();
                let all = run_layers(&l, &plans, &p_in, Rounding::default())?;
                if let [dir] = layers {
                    for (i, x) in all.iter().enumerate() {
                        write(Path::new(dir).join(format!("layer{}", p.first + i)), x)?;
                    }
                }
                let out = all.into_iter().next_back().unwrap_or_default();
                tensors.insert(p.output, out);
                last_out = p.output;
            }
            finish(softmax, output, &tensors[&last_out])?;
        }
        ["run", graph, input, output, hashes] => {
            let parsed = load(graph)?;
            let softmax = softmax(&parsed)?;
            let mut tensors: HashMap<usize, Vec<u8>> = read_all(input)?.into_iter().enumerate().collect();
            let mut last_out = 0;
            for (p, hash) in with_hashes(parsed, hashes)? {
                let p_in: Vec<Vec<u8>> = p.inputs.iter().map(|id| tensors[id].clone()).collect();
                let out = device(&p.parsed.compile()?, &hash)?.run(&p_in)?;
                tensors.insert(p.output, out);
                last_out = p.output;
            }
            finish(softmax, output, &tensors[&last_out])?;
        }
        ["check", graph, hashes, ref inputs @ ..] => {
            let parsed = load(graph)?;
            let graph_inputs: Vec<(u32, u32, u32)> = parsed.graph.inputs.iter().map(|i| i.size).collect();
            check_parts(&graph_inputs, with_hashes(parsed, hashes)?, inputs)?;
        }
        ["trace", graph, hash, input] => {
            for (p, hash) in with_hashes(load(graph)?, hash)?.into_iter().take(1) {
                let (l, _) = p.parsed.steps()?;
                trace(&l, &p.parsed.compile()?, &hash, read_all(input)?)?;
            }
        }
        _ => fail!("{USAGE}"),
    }
    Ok(())
}

fn main() -> ExitCode {
    match main_() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
