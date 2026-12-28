// SPDX-License-Identifier: AGPL-3.0-only
//! Time the CPU post-op used by both npuc run and npuc reference.
//! cargo run --release --example softmax

use npuc::{Range, reference::softmax};
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let range = Range {
        min: -8.0,
        max: 8.0,
    };
    let mut seed = 371u32;
    for (points, channels) in [
        (1, 10),
        (1, 256),
        (1, 1001),
        (224, 1001),
        (112 * 112, 2),
        (224 * 224, 2),
        (128 * 128, 3),
        (56 * 56, 21),
        (224 * 224, 21),
    ] {
        let n = points * channels;
        let data: Vec<_> = (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            })
            .collect();
        let run = || softmax(black_box(&data), channels, range, 1.0).unwrap();
        let output = run();
        assert_eq!(output.len(), n as usize);
        for row in output.chunks_exact(channels as usize) {
            let sum = row.iter().map(|&x| f64::from(x)).sum::<f64>();
            assert!((sum - 1.0).abs() < 1e-6);
        }
        let repeats = (250_000 / n).clamp(1, 1000);
        let mut samples = [0.0; 7];
        for time in &mut samples {
            let start = Instant::now();
            for _ in 0..repeats {
                black_box(run());
            }
            *time = start.elapsed().as_secs_f64() * 1e6 / f64::from(repeats);
        }
        samples.sort_by(f64::total_cmp);
        println!("{points}x{channels} {:.3} us", samples[3]);
    }
}
