// SPDX-License-Identifier: AGPL-3.0-only
//! Host-only A8 packing + unpacking, including Vec allocations.
//! Run with cargo run --release --example layout in npu/compiler.

use npuc::tensor::{from_nhwc, to_nhwc};
use std::hint::black_box;
use std::time::Instant;

fn main() {
    for (h, w, d) in [
        (1, 32, 256), (1, 224, 1024), (1, 32, 64), (1, 224, 32),
        (1, 1, 1024), (32, 32, 256), (4, 33, 40),
    ] {
        let src: Vec<_> = (0..h * w * d).map(|i| (i % 251) as u8).collect();
        let roundtrip = || {
            let packed = from_nhwc(black_box(&src), h, w, d);
            to_nhwc(black_box(&packed), h, w, d)
        };
        assert_eq!(roundtrip(), src);
        let count = 16_777_216 / src.len();
        let mut samples = [0; 11];
        for ns in &mut samples {
            let start = Instant::now();
            for _ in 0..count {
                black_box(roundtrip());
            }
            *ns = start.elapsed().as_nanos() / count as u128;
        }
        samples.sort_unstable();
        println!("{h}x{w}x{d}   {} ns/roundtrip (median of 11 x {count})", samples[5]);
    }
}
