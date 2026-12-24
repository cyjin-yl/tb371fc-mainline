// SPDX-License-Identifier: AGPL-3.0-only
//! Command line of the compiler and runner. See README.md.

use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use npuc::plan::choose;
use npuc::reference::{Rounding, run_plans};
use npuc::text::{parse, plan_text};
use npuc::{Compiled, Error, Graph, Result, compile_with, drm, fail};

const USAGE: &str = "\
npuc compile GRAPH OUT-DIR          write network, constants and patch list
npuc reference GRAPH INPUT OUTPUT   run in software
npuc run GRAPH INPUT OUTPUT HASH    run on the NPU if the network has this hash
npuc check GRAPH HASH               run on the NPU with test inputs, compare with software;
                                    fails if a byte differs by more than 1";

fn load(path: &str) -> Result<(Graph, Compiled)> {
    let path = Path::new(path);
    let text = std::fs::read_to_string(path).map_err(|e| Error(format!("{e}")))?;
    let p = parse(&text, path.parent().unwrap_or(Path::new(".")))?;
    let shapes = p.graph.shapes()?;
    let mut plans = Vec::new();
    for (i, plan) in p.plans.iter().enumerate() {
        plans.push(match plan {
            Some(p) => *p,
            None => choose(&shapes[i], &p.graph.layers[i].op)
                .map_err(|e| Error(format!("layer {i}: {e}")))?,
        });
    }
    let c = compile_with(&p.graph, &plans)?;
    Ok((p.graph, c))
}

fn read(path: &str) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| Error(format!("{path}: {e}")))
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

fn check(graph: &Graph, c: &Compiled, hash: &str) -> Result<()> {
    let mut npu = device(c, hash)?;
    let (h, w, d) = c.input;
    let n = (h * w * d) as usize;
    let smooth = (0..n).map(|i| (i / d as usize + i % d as usize * 7) as u8).collect();
    let inputs = [noise(n, 1), noise(n, 2), noise(n, 3), smooth, vec![128; n]];
    let mut results = Vec::new();
    for input in &inputs {
        // Filled with other bytes, to notice places that are not written.
        npu.fill_output(!run_plans(graph, &c.plans, input, Rounding::default())?[0]);
        results.push(npu.run(input)?);
    }
    // Largest difference and number of unequal bytes with the rounding that fits best.
    let mut best = (u8::MAX, usize::MAX);
    for (first, second) in [(true, true), (true, false), (false, true), (false, false)] {
        let (mut equal, mut one, mut worst, mut all) = (0, 0, 0u8, 0);
        for (input, got) in inputs.iter().zip(&results) {
            for (a, b) in run_plans(graph, &c.plans, input, Rounding { first, second })?.iter().zip(got) {
                let diff = a.abs_diff(*b);
                equal += usize::from(diff == 0);
                one += usize::from(diff == 1);
                worst = worst.max(diff);
                all += 1;
            }
        }
        println!("first={first} second={second}: {equal} of {all} equal, {one} by 1, worst {worst}");
        best = best.min((worst, all - equal));
    }
    let clipped = results.iter().flatten().filter(|&&b| b == 0 || b == 255).count();
    println!("{clipped} bytes are 0 or 255");
    match best {
        (0, _) => println!("result: equal"),
        (1, n) => println!("result: {n} bytes differ by 1"),
        (worst, n) => fail!("result: {n} bytes differ, by up to {worst}"),
    }
    let start = Instant::now();
    for _ in 0..20 {
        npu.start()?;
    }
    println!("{:.3} ms for one run", start.elapsed().as_secs_f64() * 1000.0 / 20.0);
    Ok(())
}

fn main_() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["compile", graph, out] => {
            let (_, c) = load(graph)?;
            let out = Path::new(out);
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
                text += &format!("{:?} place {:#x} value {:#x}\n", r.buffer, r.place, r.value);
            }
            write(out.join("patches.txt"), text.as_bytes())?;
            for p in &c.plans {
                println!("plan={}", plan_text(p));
            }
            println!("hash {:016x}", c.hash());
        }
        ["reference", graph, input, output] => {
            let (g, c) = load(graph)?;
            write(output, &run_plans(&g, &c.plans, &read(input)?, Rounding::default())?)?;
        }
        ["run", graph, input, output, hash] => {
            let (_, c) = load(graph)?;
            write(output, &device(&c, hash)?.run(&read(input)?)?)?;
        }
        ["check", graph, hash] => {
            let (g, c) = load(graph)?;
            check(&g, &c, hash)?;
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
