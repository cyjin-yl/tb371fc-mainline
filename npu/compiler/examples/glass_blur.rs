// SPDX-License-Identifier: AGPL-3.0-only
//! NPU230 candidate for a premultiplied RGBA8 backdrop.
//! cargo run --release --example glass_blur
//! Compiles two depthwise passes and checks their integer software results.
//! A device run requires an explicit --strip HASH. No macOS binding or FP16 equivalence.

use npuc::graph::Weights;
use npuc::reference::{Rounding, run_layers};
use npuc::{Bias, Graph, Layer, Op, Padding, Range, check, compile, lower};

const UNIT: Range = Range { min: 0., max: 1. };
const SIDE: usize = 64;
const PADDED: usize = SIDE + 2;

fn blur(kernel: (u32, u32), channels: usize) -> Layer {
    // One weight LSB is 1/128. Keep the same scale for RGBA in both passes.
    let weights = Weights {
        data: [32, 64, 32]
            .into_iter()
            .flat_map(|v| std::iter::repeat_n(v, channels))
            .collect(),
        range: Range {
            min: 0.,
            max: 255. / 128.,
        },
        bias: Bias::Raw(vec![0; channels]),
    };
    Layer::new(
        Op::Depthwise { weights, out: UNIT },
        kernel,
        (1, 1),
        Padding::Valid,
    )
}

fn filter(a: u8, b: u8, c: u8) -> u8 {
    ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) / 4) as u8
}

type Sample = fn(usize, usize) -> [u8; 4];

fn pack(tiles: usize, sample: Sample) -> Vec<u8> {
    let channels = 4 * tiles;
    let width = tiles * SIDE;
    // Clamp only at the strip boundary. Inside the strip, use real neighbours
    // across each tile seam. Input layout is [row][column][tile][RGBA].
    let mut data = Vec::with_capacity(PADDED * PADDED * channels);
    for y in 0..PADDED {
        for x in 0..PADDED {
            for tile in 0..tiles {
                let sx = (tile * SIDE + x).clamp(1, width) - 1;
                data.extend(sample(sx, y.clamp(1, SIDE) - 1));
            }
        }
    }
    data
}

fn compare(name: &str, sample: Sample, tiles: usize, results: &[Vec<u8>]) {
    let channels = 4 * tiles;
    let width = tiles * SIDE;
    assert_eq!(results.len(), 2);
    // Scalar oracle in full-strip coordinates. Round to a byte after each pass.
    for (pass, rows) in [PADDED, SIDE].into_iter().enumerate() {
        assert_eq!(results[pass].len(), rows * width * 4);
        for y in 0..rows {
            for x in 0..width {
                for ch in 0..4 {
                    let horizontal = |row| {
                        filter(
                            sample(x.saturating_sub(1), row)[ch],
                            sample(x, row)[ch],
                            sample((x + 1).min(width - 1), row)[ch],
                        )
                    };
                    let expected = if pass == 0 {
                        horizontal(y.saturating_sub(1).min(SIDE - 1))
                    } else {
                        filter(
                            horizontal(y.saturating_sub(1)),
                            horizontal(y),
                            horizontal((y + 1).min(SIDE - 1)),
                        )
                    };
                    let i = (y * SIDE + x % SIDE) * channels + (x / SIDE) * 4 + ch;
                    assert_eq!(
                        results[pass][i], expected,
                        "{name} pass {pass} ({x},{y}) channel {ch}"
                    );
                }
            }
        }
    }
}

fn graph(tiles: usize) -> Graph {
    // A single group has 32 lanes. Fill them with up to eight adjacent RGBA tiles.
    let channels = 4 * tiles;
    let shape = (PADDED as u32, PADDED as u32, channels as u32);
    Graph::chain(
        shape,
        UNIT,
        vec![blur((1, 3), channels), blur((3, 1), channels)],
    )
}

fn verify(tiles: usize) -> npuc::Result<[usize; 3]> {
    let g = graph(tiles);
    let channels = 4 * tiles;
    let c = compile(&g)?;
    check::check(&c)?;
    let l = lower(&g)?;
    assert_eq!(c.output, (SIDE as u32, SIDE as u32, channels as u32));

    let cases: [(&str, Sample); 3] = [
        ("impulse", |x, y| {
            if (x, y) == (SIDE - 1, SIDE / 2) {
                [255, 0, 0, 255]
            } else {
                [0; 4]
            }
        }),
        ("ramp", |x, y| {
            [x as u8, (4 * y) as u8, (x + 3 * y) as u8, 255]
        }),
        ("edge", |x, y| {
            if x == 0 || y == SIDE - 1 {
                [8, 127, 64, 128]
            } else {
                [0; 4]
            }
        }),
    ];
    for (name, sample) in cases {
        let data = pack(tiles, sample);
        let results = run_layers(&l, &c.plans, &[data], Rounding::default())?;
        compare(name, sample, tiles, &results);
    }
    println!("  network hash {:016x}", c.hash());
    let (h, w, d) = c.inputs[0];
    let input = c.input_forms[0].size(h, w, d);
    println!(
        "{tiles} tile(s): both passes exact on impulse, ramp and edge; {} layers, {} B network, {} B constants",
        c.layers,
        c.file.len(),
        c.constants.len()
    );
    println!(
        "  allocations (B): input {input}, scratch {}, output {}",
        c.intermediate_size, c.output_size
    );
    println!(
        "  logical MACs: horizontal {}, vertical {}",
        PADDED * SIDE * channels * 3,
        SIDE * SIDE * channels * 3
    );
    Ok([input, c.intermediate_size, c.output_size])
}

fn self_test() -> npuc::Result<()> {
    let single = verify(1)?;
    let packed = verify(8)?;
    assert_eq!(single, packed, "one group should fit both shapes");
    Ok(())
}

#[test]
fn packed_tiles_match_strip() -> npuc::Result<()> {
    self_test()
}

// One pre-packed strip. Validate the full graph, size and requested network
// before opening the device. Keep stdout exclusively for the result.
fn strip(backend: &str, data: Vec<u8>) -> npuc::Result<Vec<u8>> {
    if data.len() != PADDED * PADDED * 32 {
        npuc::fail!("expected exactly one 66 by 66 by 32 input");
    }
    let g = graph(8);
    let c = compile(&g)?;
    check::check(&c)?;
    if backend == "reference" {
        return npuc::reference::run_plans(&lower(&g)?, &c.plans, &[data], Rounding::default());
    }
    if backend != format!("{:016x}", c.hash()) {
        npuc::fail!("network hash mismatch, no device opened");
    }
    let dev = npuc::drm::Device::open(std::path::Path::new("/dev/accel/accel0"))?;
    dev.load(&c)?.run(&[data])
}

fn main() -> npuc::Result<()> {
    use std::io::{Read, Write};
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => self_test(),
        [flag, backend] if flag == "--strip" => {
            let mut data = Vec::new();
            std::io::stdin()
                .take((PADDED * PADDED * 32 + 1) as u64)
                .read_to_end(&mut data)
                .map_err(|e| npuc::Error(e.to_string()))?;
            let out = strip(backend, data)?;
            std::io::stdout()
                .write_all(&out)
                .map_err(|e| npuc::Error(e.to_string()))
        }
        _ => npuc::fail!("usage: glass_blur [--strip reference|HASH]"),
    }
}

#[test]
fn strip_checks_bounds_and_backend() {
    let input = vec![117; PADDED * PADDED * 32];
    assert!(strip("reference", vec![]).is_err());
    assert!(strip("reference", vec![0; input.len() + 1]).is_err());
    assert!(
        strip("wrong", input.clone())
            .unwrap_err()
            .0
            .contains("hash mismatch")
    );
    assert_eq!(
        strip("reference", input).unwrap(),
        vec![117; SIDE * SIDE * 32]
    );
}
