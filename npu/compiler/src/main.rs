// SPDX-License-Identifier: AGPL-3.0-only
//! Command line of the compiler and runner. See README.md.

use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use npuc::reference::{Rounding, run_plans};
use npuc::text::{Parsed, parse, plan_texts};
use npuc::{Compiled, Error, Lowered, Result, compile_with, drm, fail};

const USAGE: &str = "\
npuc compile GRAPH OUT-DIR          write network, constants and patch list
npuc reference GRAPH INPUT OUTPUT   run in software; several inputs: names with commas
npuc run GRAPH INPUT OUTPUT HASH    run on the NPU if the network has this hash
npuc check GRAPH HASH               run on the NPU with test inputs, compare with software;
                                    fails if a byte differs by more than 1";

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

fn check(l: &Lowered, c: &Compiled, hash: &str) -> Result<()> {
    let mut npu = device(c, hash)?;
    // Five times the data for all inputs.
    let inputs: Vec<Vec<Vec<u8>>> = (0..5u32)
        .map(|kind| {
            let one = |(at, &(h, w, d)): (u32, &(u32, u32, u32))| {
                let (n, d) = ((h * w * d) as usize, d as usize);
                match kind {
                    3 => (0..n).map(|i| (i / d + i % d * 7) as u8).collect(),
                    4 => vec![128; n],
                    _ => noise(n, 1 + kind + 10 * at),
                }
            };
            (0..).zip(&c.inputs).map(one).collect()
        })
        .collect();
    let mut results = Vec::new();
    for input in &inputs {
        // Filled with other bytes, to notice places that are not written.
        npu.fill_output(!run_plans(l, &c.plans, input, Rounding::default())?[0]);
        results.push(npu.run(input)?);
    }
    // Largest difference and number of unequal bytes with the rounding that fits best.
    let mut best = (u8::MAX, usize::MAX);
    for (first, second) in [(true, true), (true, false), (false, true), (false, false)] {
        let (mut equal, mut one, mut worst, mut all) = (0, 0, 0u8, 0);
        for (input, got) in inputs.iter().zip(&results) {
            for (a, b) in run_plans(l, &c.plans, input, Rounding { first, second })?.iter().zip(got) {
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
            let parsed = load(graph)?;
            let (l, plans) = parsed.steps()?;
            let c = compile_with(&l, &plans)?;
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
            for p in plan_texts(&l, &c.plans) {
                println!("plan={p}");
            }
            println!("hash {:016x}", c.hash());
        }
        ["reference", graph, input, output] => {
            let parsed = load(graph)?;
            let (l, plans) = parsed.steps()?;
            write(output, &run_plans(&l, &plans, &read_all(input)?, Rounding::default())?)?;
        }
        ["run", graph, input, output, hash] => {
            let parsed = load(graph)?;
            let (l, plans) = parsed.steps()?;
            let c = compile_with(&l, &plans)?;
            write(output, &device(&c, hash)?.run(&read_all(input)?)?)?;
        }
        ["check", graph, hash] => {
            let parsed = load(graph)?;
            let (l, plans) = parsed.steps()?;
            check(&l, &compile_with(&l, &plans)?, hash)?;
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
