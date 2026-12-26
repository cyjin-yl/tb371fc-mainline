// SPDX-License-Identifier: AGPL-3.0-only
//! Command line of the compiler and runner. See README.md.

use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use npuc::reference::{Rounding, run_layers, run_plans, run_tensors};
use npuc::text::{ArgMaxType, Parsed, Part, form_texts, parse, plan_texts};
use npuc::tile::{crop_x, paste_x};
use npuc::{Compiled, Error, Lowered, Range, Result, drm, fail};

const USAGE: &str = "\
npuc import MODEL.tflite OUT-DIR    write graph.txt and the weights of a quantised model
npuc compile GRAPH OUT-DIR          write network, constants, patch list and bounds of all blocks;
                                    a long or wide network gives several files in part0, part1, ...
npuc reference GRAPH INPUT OUTPUT [LAYERS-DIR]
                                    run in software; several inputs: names with commas;
                                    with the result of each layer in LAYERS-DIR
npuc run GRAPH INPUT OUTPUT HASH    run on the NPU if the network has this hash; several
                                    parts/strips: hashes with commas
npuc trace GRAPH HASH INPUT         run on the NPU and compare the tensors between layers that are
                                    still in memory, and the output
npuc check GRAPH HASH --feedback INPUT   20 checked recurrent steps, output concatenates the next inputs
npuc check GRAPH HASH [INPUT...]    run on the NPU with comma-separated tuples or five synthetic inputs, compare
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

fn strip_inputs(
    p: &Part,
    in_slices: &[(usize, u32, u32)],
    all_sizes: &[(u32, u32, u32)],
    tensors: &HashMap<usize, Vec<u8>>,
) -> Result<Vec<Vec<u8>>> {
    in_slices
        .iter()
        .map(|&(parent_in, x0, x1)| {
            let tid = p.inputs[parent_in];
            crop_x(&tensors[&tid], all_sizes[tid], x0, x1)
        })
        .collect()
}

fn case(paths: &str, shapes: &[(u32, u32, u32)], bytes: usize) -> Result<Vec<Vec<u8>>> {
    let files = read_all(paths)?;
    if files.len() != shapes.len() {
        fail!("{} inputs, expected {} (one comma-separated list per case)", files.len(), shapes.len());
    }
    for (i, (data, &(h, w, d))) in files.iter().zip(shapes).enumerate() {
        let n = h as usize * w as usize * d as usize * bytes;
        if data.len() != n {
            fail!("input {i} has {} bytes, expected {n}", data.len());
        }
    }
    Ok(files)
}

fn supplied(parsed: &Parsed, paths: &str) -> Result<Vec<Vec<u8>>> {
    let shapes: Vec<_> = parsed.graph.inputs.iter().map(|x| x.size).collect();
    case(paths, &shapes, parsed.element_bytes())
}

/// A single-file recurrent graph returns the next input tuple concatenated in order.
/// Time packing, submission, readback and state transfer, excluding software verification.
fn feedback(p: &Part, c: &Compiled, hash: &str, mut state: Vec<Vec<u8>>) -> Result<()> {
    let (l, _) = p.parsed.steps()?;
    let (h, w, d) = p.out_size;
    let n = h as usize * w as usize * d as usize * p.parsed.element_bytes();
    if state.iter().map(Vec::len).sum::<usize>() != n {
        fail!("feedback: output must match the concatenated input sizes");
    }
    let mut npu = device(c, hash)?;
    let mut elapsed = std::time::Duration::ZERO;
    for step in 0..20 {
        let expected = run_plans(&l, &c.plans, &state, Rounding::default())?;
        npu.fill_output(!expected[0]);
        let start = Instant::now();
        let got = npu.run(&state)?;
        let mut rest = got.as_slice();
        for input in &mut state {
            let (src, tail) = rest.split_at(input.len());
            input.copy_from_slice(src);
            rest = tail;
        }
        elapsed += start.elapsed();
        if got != expected {
            let i = got.iter().zip(&expected).position(|(a, b)| a != b).unwrap_or(n);
            fail!("feedback step {step} differs at byte {i}: NPU {:?}, reference {:?}", got.get(i), expected.get(i));
        }
    }
    let seconds = elapsed.as_secs_f64();
    println!("feedback: 20 steps, {} bytes equal, {:.6} ms/step, {:.3} steps/s", 20*n, seconds*50.0, 20.0/seconds);
    Ok(())
}

/// One complete input tuple per case, validated before opening the device.
fn check_parts(
    all_sizes: &[(u32, u32, u32)],
    graph_inputs: &[(u32, u32, u32)],
    parts: Vec<(Part, Vec<String>)>,
    given: &[&str],
) -> Result<()> {
    let Some((first, _)) = parts.first() else { fail!("no parts to check") };
    let bytes = first.parsed.element_bytes();
    let total_units: usize = parts.iter().map(|(p, _)| p.unit_count()).sum();
    let mut compiled: Vec<Vec<Compiled>> = Vec::with_capacity(parts.len());
    for (p, hashes) in &parts {
        let mut units = Vec::with_capacity(hashes.len());
        if let Some(strips) = &p.strips {
            for (st, hash) in strips.iter().zip(hashes) {
                let c = st.parsed.compile()?;
                if format!("{:016x}", c.hash()) != *hash {
                    fail!("the network has the hash {:016x}, not {hash}; it was not started", c.hash());
                }
                units.push(c);
            }
        } else {
            let c = p.parsed.compile()?;
            if format!("{:016x}", c.hash()) != hashes[0] {
                fail!("the network has the hash {:016x}, not {}; it was not started", c.hash(), hashes[0]);
            }
            units.push(c);
        }
        compiled.push(units);
    }
    if let ["--feedback", paths] = given {
        if total_units != 1 || parts[0].0.strips.is_some() {
            fail!("feedback needs a single untiled file");
        }
        return feedback(&parts[0].0, &compiled[0][0], &parts[0].1[0], case(paths, graph_inputs, bytes)?);
    }
    // Five times the data for all inputs of the graph.
    let own = if given.is_empty() { 5 } else { 0 };
    let mut inputs: Vec<Vec<Vec<u8>>> = (0..own as u32)
        .map(|kind| {
            let one = |(at, &(h, w, d)): (u32, &(u32, u32, u32))| {
                let (n, d) = (h as usize * w as usize * d as usize * bytes, d as usize * bytes);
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
        inputs.push(case(path, graph_inputs, bytes)?);
    }
    let last_out = parts.last().map_or(0, |(p, _)| p.output);
    let run_soft = |input: &[Vec<u8>], rounding: Rounding| -> Result<Vec<u8>> {
        let mut tensors: HashMap<usize, Vec<u8>> = input.iter().cloned().enumerate().collect();
        for ((p, _), units) in parts.iter().zip(&compiled) {
            if let Some(strips) = &p.strips {
                let (oh, ow, od) = p.out_size;
                let mut out = vec![0u8; oh as usize * ow as usize * od as usize];
                for (st, c) in strips.iter().zip(units) {
                    let (l, _) = st.parsed.steps()?;
                    let s_in = strip_inputs(p, &st.in_slices, all_sizes, &tensors)?;
                    let s_out = run_plans(&l, &c.plans, &s_in, rounding)?;
                    paste_x(&mut out, p.out_size, st.out_x, &s_out, st.out_w)?;
                }
                tensors.insert(p.output, out);
            } else {
                let (l, _) = p.parsed.steps()?;
                let p_in: Vec<Vec<u8>> = p.inputs.iter().map(|id| tensors[id].clone()).collect();
                let out = run_plans(&l, &units[0].plans, &p_in, rounding)?;
                tensors.insert(p.output, out);
            }
        }
        Ok(tensors.remove(&last_out).unwrap_or_default())
    };
    let mut states: Vec<HashMap<usize, Vec<u8>>> =
        inputs.iter().map(|inp| inp.iter().cloned().enumerate().collect()).collect();
    let mut total_ms = 0.0;
    for (idx, ((p, hashes), units)) in parts.iter().zip(&compiled).enumerate() {
        if let Some(strips) = &p.strips {
            let (oh, ow, od) = p.out_size;
            let mut assembled: Vec<Vec<u8>> =
                (0..states.len()).map(|_| vec![0u8; oh as usize * ow as usize * od as usize]).collect();
            for (sidx, ((st, hash), c)) in strips.iter().zip(hashes).zip(units).enumerate() {
                let (l, _) = st.parsed.steps()?;
                let mut npu = device(c, hash)?;
                for (state, dst) in states.iter().zip(&mut assembled) {
                    let s_in = strip_inputs(p, &st.in_slices, all_sizes, state)?;
                    let expected = run_plans(&l, &c.plans, &s_in, Rounding::default())?;
                    npu.fill_output(!expected[0]);
                    let s_out = npu.run(&s_in)?;
                    let diff = s_out.iter().zip(&expected).filter(|(a, b)| a != b).count();
                    let worst = s_out.iter().zip(&expected).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                    if diff > 0 {
                        eprintln!(
                            "  part {idx} strip {sidx} mismatch: {diff} of {} differ, worst {worst}",
                            s_out.len()
                        );
                    }
                    paste_x(dst, p.out_size, st.out_x, &s_out, st.out_w)?;
                }
                let start = Instant::now();
                for _ in 0..20 {
                    npu.start()?;
                }
                let ms = start.elapsed().as_secs_f64() * 1000.0 / 20.0;
                println!(
                    "part {idx} strip {sidx} (from layer {}, x={}..{}): {ms:.3} ms for one run",
                    p.first,
                    st.out_x,
                    st.out_x + st.out_w
                );
                total_ms += ms;
            }
            for (state, out) in states.iter_mut().zip(assembled) {
                state.insert(p.output, out);
            }
        } else {
            let (l, _) = p.parsed.steps()?;
            let mut npu = device(&units[0], &hashes[0])?;
            for state in &mut states {
                let p_in: Vec<Vec<u8>> = p.inputs.iter().map(|id| state[id].clone()).collect();
                // Filled with other bytes, to notice places that are not written.
                let expected = run_plans(&l, &units[0].plans, &p_in, Rounding::default())?;
                npu.fill_output(!expected[0]);
                let out = npu.run(&p_in)?;
                if total_units > 1 {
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
            if total_units > 1 {
                println!("part {idx} (from layer {}): {ms:.3} ms for one run", p.first);
            }
            total_ms += ms;
        }
    }
    let results: Vec<Vec<u8>> =
        states.into_iter().map(|mut s| s.remove(&last_out).unwrap_or_default()).collect();
    if bytes == 2 || graph_inputs.len() > 1 {
        for (i, (input, got)) in inputs.iter().zip(&results).enumerate() {
            let expected = run_soft(input, Rounding::default())?;
            let n = got.iter().zip(&expected).filter(|(a, b)| a != b).count();
            if n != 0 || got.len() != expected.len() {
                if let Some(at) = got.iter().zip(&expected).position(|(a, b)| a != b) {
                    let end = (at + 32).min(got.len()).min(expected.len());
                    eprintln!("at byte {at}: NPU {:02x?}, reference {:02x?}", &got[at..end], &expected[at..end]);
                }
                fail!("case {i}: {n} bytes differ, got {} bytes, expected {}", got.len(), expected.len());
            }
            println!("case {i}: {} of {} equal", got.len(), expected.len());
        }
        println!("result: equal\n{total_ms:.3} ms for one run");
        return Ok(());
    }
    for (i, (input, got)) in inputs.iter().zip(&results).enumerate() {
        if let Some(path) = given.get(i) {
            let expected = run_soft(input, Rounding::default())?;
            let n = got.iter().zip(&expected).filter(|(a, b)| a != b).count();
            println!(
                "{path}: {n} of {} bytes differ, best on the NPU{}, in software{}",
                got.len(),
                best(got),
                best(&expected)
            );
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

fn trace_values(output: &[u8], width: u32, count: usize) -> Result<Vec<u16>> {
    if output.len() != count * width as usize {
        fail!("trace output has {} bytes, expected {count} values of width {width}", output.len());
    }
    Ok(if width == 2 {
        output.chunks_exact(2).map(|v| u16::from_le_bytes([v[0], v[1]])).collect()
    } else {
        output.iter().map(|&x| x.into()).collect()
    })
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
                let point = if l.steps[i].shape.bytes == 2 {
                    (y * groups + k / 32) * ow + x
                } else {
                    (y * ow + x) * groups + k / 32 // legacy few16
                };
                let p = at + point * 64 + k % 32 * 2;
                got.push(u16::from_le_bytes([memory[p], memory[p + 1]]));
            } else {
                got.push(memory[at + ((y * groups + k / 32) * ow + x) * 32 + k % 32].into());
            }
        }
        show(i, got);
    }
    let last = l.steps.len() - 1;
    let to = l.steps[last].to;
    show(last, trace_values(&output, bytes[to], want[to].len())?);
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

enum PostOp {
    None,
    Softmax(f32, u32, Range),
    ArgMax(ArgMaxType, u32),
}

/// Write the CPU post-op output (softmax f32 or argmax i32/i64/u8), else raw bytes.
fn finish(post: PostOp, output: &str, data: &[u8]) -> Result<()> {
    match post {
        PostOp::None => write(output, data),
        PostOp::Softmax(beta, channels, range) => {
            let v = npuc::reference::softmax(data, channels, range, beta)?;
            write(output, &v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>())
        }
        PostOp::ArgMax(ty, channels) => {
            let idx = npuc::reference::argmax(data, channels)?;
            let bytes: Vec<u8> = match ty {
                ArgMaxType::I32 => idx.iter().flat_map(|&v| (v as i32).to_le_bytes()).collect(),
                ArgMaxType::I64 => idx.iter().flat_map(|&v| i64::from(v).to_le_bytes()).collect(),
                ArgMaxType::U8 => {
                    if channels > 256 {
                        fail!("argmax u8 cannot represent {channels} channels");
                    }
                    idx.iter().map(|&v| v as u8).collect()
                }
            };
            write(output, &bytes)
        }
    }
}

fn post_op(parsed: &Parsed) -> Result<PostOp> {
    if let Some(beta) = parsed.softmax {
        let Some(last) = npuc::lower::sizes(&parsed.graph)?.pop() else { return Ok(PostOp::None) };
        return Ok(PostOp::Softmax(beta, last.size.2, last.range));
    }
    if let Some(ty) = parsed.argmax {
        let Some(last) = npuc::lower::sizes(&parsed.graph)?.pop() else { return Ok(PostOp::None) };
        return Ok(PostOp::ArgMax(ty, last.size.2));
    }
    Ok(PostOp::None)
}

/// The parts of the network, each with the hash(es) for its compiled unit(s).
fn with_hashes(parsed: Parsed, hashes: &str) -> Result<Vec<(Part, Vec<String>)>> {
    let parts = parsed.parts()?;
    let need: usize = parts.iter().map(Part::unit_count).sum();
    let list: Vec<String> = hashes.split(',').map(String::from).collect();
    if list.len() != need {
        fail!("the network has {need} compiled units, each needs a hash");
    }
    let mut iter = list.into_iter();
    let mut out = Vec::with_capacity(parts.len());
    for p in parts {
        let k = p.unit_count();
        let h: Vec<String> = iter.by_ref().take(k).collect();
        out.push((p, h));
    }
    Ok(out)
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
            let several = parts.len() > 1 || parts.iter().any(|p| p.strips.is_some());
            for (i, p) in parts.iter().enumerate() {
                if let Some(strips) = &p.strips {
                    for (s, st) in strips.iter().enumerate() {
                        let dir = Path::new(out).join(format!("part{i}_strip{s}"));
                        println!(
                            "part {i} strip {s}: from layer {}, x={}..{}",
                            p.first,
                            st.out_x,
                            st.out_x + st.out_w
                        );
                        compile_part(&st.parsed, &dir)?;
                    }
                } else {
                    let mut dir = Path::new(out).to_path_buf();
                    if several {
                        dir = dir.join(format!("part{i}"));
                        println!("part {i}: from layer {}", p.first);
                    }
                    compile_part(&p.parsed, &dir)?;
                }
            }
        }
        ["reference", graph, input, output, ref layers @ ..] if layers.len() < 2 => {
            let parsed = load(graph)?;
            let post = post_op(&parsed)?;
            let all_sizes: Vec<(u32, u32, u32)> =
                npuc::lower::sizes(&parsed.graph)?.into_iter().map(|t| t.size).collect();
            let mut tensors: HashMap<usize, Vec<u8>> = supplied(&parsed, input)?.into_iter().enumerate().collect();
            let mut last_out = 0;
            for p in parsed.parts()? {
                if let Some(strips) = &p.strips {
                    if !layers.is_empty() {
                        fail!("reference: LAYERS-DIR is not supported on strip-tiled graphs");
                    }
                    let (oh, ow, od) = p.out_size;
                    let mut out = vec![0u8; oh as usize * ow as usize * od as usize];
                    for st in strips {
                        let (l, plans) = st.parsed.steps()?;
                        let s_in = strip_inputs(&p, &st.in_slices, &all_sizes, &tensors)?;
                        let s_out = run_plans(&l, &plans, &s_in, Rounding::default())?;
                        paste_x(&mut out, p.out_size, st.out_x, &s_out, st.out_w)?;
                    }
                    tensors.insert(p.output, out);
                } else {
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
                }
                last_out = p.output;
            }
            finish(post, output, &tensors[&last_out])?;
        }
        ["run", graph, input, output, hashes] => {
            let parsed = load(graph)?;
            let post = post_op(&parsed)?;
            let all_sizes: Vec<(u32, u32, u32)> =
                npuc::lower::sizes(&parsed.graph)?.into_iter().map(|t| t.size).collect();
            let mut tensors: HashMap<usize, Vec<u8>> = supplied(&parsed, input)?.into_iter().enumerate().collect();
            let mut last_out = 0;
            for (p, p_hashes) in with_hashes(parsed, hashes)? {
                if let Some(strips) = &p.strips {
                    let (oh, ow, od) = p.out_size;
                    let mut out = vec![0u8; oh as usize * ow as usize * od as usize];
                    for (st, hash) in strips.iter().zip(&p_hashes) {
                        let s_in = strip_inputs(&p, &st.in_slices, &all_sizes, &tensors)?;
                        let s_out = device(&st.parsed.compile()?, hash)?.run(&s_in)?;
                        paste_x(&mut out, p.out_size, st.out_x, &s_out, st.out_w)?;
                    }
                    tensors.insert(p.output, out);
                } else {
                    let p_in: Vec<Vec<u8>> = p.inputs.iter().map(|id| tensors[id].clone()).collect();
                    let out = device(&p.parsed.compile()?, &p_hashes[0])?.run(&p_in)?;
                    tensors.insert(p.output, out);
                }
                last_out = p.output;
            }
            finish(post, output, &tensors[&last_out])?;
        }
        ["check", graph, hashes, ref inputs @ ..] => {
            let parsed = load(graph)?;
            let all_sizes: Vec<(u32, u32, u32)> =
                npuc::lower::sizes(&parsed.graph)?.into_iter().map(|t| t.size).collect();
            let graph_inputs: Vec<(u32, u32, u32)> = parsed.graph.inputs.iter().map(|i| i.size).collect();
            check_parts(&all_sizes, &graph_inputs, with_hashes(parsed, hashes)?, inputs)?;
        }
        ["trace", graph, hash, input] => {
            for (p, p_hashes) in with_hashes(load(graph)?, hash)?.into_iter().take(1) {
                if p.strips.is_some() {
                    fail!("trace does not support strip-tiled parts");
                }
                let (l, _) = p.parsed.steps()?;
                trace(&l, &p.parsed.compile()?, &p_hashes[0], supplied(&p.parsed, input)?)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplied_tuple_preserves_sub_operand_order_and_checks_size() {
        let graph = parse("input name=a size=1,1,2 range=0,255\ninput name=b size=1,1,2 range=0,255\nsub from=a,b out_range=0,255", Path::new(".")).unwrap();
        let dir = std::env::temp_dir().join(format!("npuc-inputs-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let a = dir.join("a");
        let b = dir.join("b");
        std::fs::write(&a, [43, 23]).unwrap();
        std::fs::write(&b, [10, 12]).unwrap();
        let paths = format!("{},{}", a.display(), b.display());
        let inputs = supplied(&graph, &paths).unwrap();
        assert!(supplied(&graph, a.to_str().unwrap()).is_err());
        std::fs::write(&b, [1]).unwrap();
        assert!(supplied(&graph, &paths).is_err());
        std::fs::remove_dir_all(dir).unwrap();
        let (l, plans) = graph.steps().unwrap();
        assert_eq!(run_plans(&l, &plans, &inputs, Rounding::default()).unwrap(), [33, 11]);
    }

    #[test]
    fn strided_single_group_depthwise_covers_the_rounded_output() {
        let s = npuc::graph::Shape {
            kind: npuc::graph::Kind::Depthwise, h: 64, w: 64, d: 16, oh: 32, ow: 32, o: 16,
            kh: 3, kw: 3, sh: 2, sw: 2, top: 0, left: 0, stride: 64, bytes: 1,
        };
        let p = npuc::plan::choose(&s, true).unwrap();
        let z = npuc::plan::geometry(&s, &p).unwrap();
        assert!(z.my * z.rows >= (z.written - 1) * s.sh + s.kh);
    }

    #[test]
    fn wide_maxpool_padding_cannot_win_over_a_negative_input() {
        let g = parse("a16w8\ninput size=1,1,1 range=-1,1\nmaxpool kernel=3,3 stride=1,1 padding=same", Path::new(".")).unwrap();
        let (l, plans) = g.steps().unwrap();
        let input = 10000u16.to_le_bytes();
        let got = run_plans(&l, &plans, &[input.to_vec()], Rounding::default()).unwrap();
        assert_eq!(got, input);
        let c = g.compile().unwrap();
        let r = c.relocations.iter().find(|r| matches!(r.buffer, npuc::network::Buffer::Input(_))).unwrap();
        // Word 31 of the input block is the device padding code.
        let pad = c.at(r.chunk, r.place) + (31 - 4) * 4;
        assert_eq!(&c.file[pad..pad + 4], &0u32.to_le_bytes());
    }

    #[test]
    fn wide_relu_preserves_nonnegative_codes_and_clips_negative_values() {
        for (range, expected) in [("0,1", [0, 1, 32768, 65535]), ("-1,3", [16384, 16384, 32768, 65535])] {
            let text = format!("a16w8\ninput size=1,1,4 range={range}\nrelu out_range={range}");
            let g = parse(&text, Path::new(".")).unwrap();
            let (l, plans) = g.steps().unwrap();
            let input = [0u16, 1, 32768, 65535].into_iter().flat_map(u16::to_le_bytes).collect();
            let got = run_plans(&l, &plans, &[input], Rounding::default()).unwrap();
            assert_eq!(trace_values(&got, 2, 4).unwrap(), expected);
            assert!(trace_values(&got[..7], 2, 4).is_err());
        }
    }

    #[test]
    fn wide_lut_rejects_a_clamped_fit_at_a_steep_transition() {
        let text = "a16w8\ninput size=1,1,5 range=-1000,1000\nlut fn=tanh out_range=-1,1";
        let g = parse(text, Path::new(".")).unwrap();
        assert!(g.compile().unwrap_err().to_string().contains("LUT error exceeds"));
    }

    #[test]
    fn wide_lut_handles_negative_curvature_and_upper_endpoint() {
        let g = parse("a16w8\ninput size=1,1,3 range=-1,1\nlut fn=tanh out_range=-1,1", Path::new(".")).unwrap();
        let (l, plans) = g.steps().unwrap();
        let input: Vec<_> = [43009u16, 43010, 65535].into_iter().flat_map(u16::to_le_bytes).collect();
        let got = run_plans(&l, &plans, &[input], Rounding::default()).unwrap();
        // Measured on the device. Early truncation of t² loses one code at 43009.
        assert_eq!(got, [42689u16, 42689, 57723].into_iter().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
        let mut c = g.compile().unwrap();
        let r = c.relocations.iter().find(|r| matches!(r.buffer, npuc::network::Buffer::Input(_))).unwrap();
        let row = c.at(r.chunk, r.place) + (34 - 4) * 4;
        c.file[row..row+4].fill(0);
        assert!(npuc::check::check(&c).is_err());
    }

    #[test]
    fn wide_product_uses_both_bytes_and_checks_sub_chunk_inputs() {
        let g = parse("a16w8\ninput name=a size=1,1,2 range=-32768,32767\ninput name=b size=1,1,2 range=-32768,32767\nmul from=a,b out_range=-1073741824,1073709056", Path::new(".")).unwrap();
        let c = g.compile().unwrap();
        let (l, _) = g.steps().unwrap();
        let input = vec![vec![0, 192, 0, 64], vec![0, 192, 0, 192]];
        let got = run_plans(&l, &c.plans, &input, Rounding::default()).unwrap();
        assert_eq!(got, [0, 160, 0, 96]);
    }
}
