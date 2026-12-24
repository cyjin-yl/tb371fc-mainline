// SPDX-License-Identifier: AGPL-3.0-only
//! Files that are equal to the stock compiler's are tested by examples/compare.rs.
//! Here: the parts that need no samples.

use npuc::graph::Weights;
use npuc::reference::{Rounding, run, run_plans};
use npuc::tensor::Form;
use npuc::{Bias, Graph, Layer, Op, Padding, Range, Schedule, compile, compile_with, tensor};

const UNIT: Range = Range { min: 0.0, max: 255.0 };

fn weights(n: u32, o: u32, value: u8) -> Weights {
    Weights { data: vec![value; n as usize], range: UNIT, bias: Bias::Real(vec![0.0; o as usize]) }
}

fn layer(op: Op, kernel: (u32, u32), stride: (u32, u32), padding: Padding) -> Layer {
    Layer { op, kernel, stride, padding }
}

#[test]
fn layout() {
    let (h, w, d) = (2, 3, 40);
    let nhwc: Vec<u8> = (0..h * w * d).map(|i| i as u8).collect();
    let npu = tensor::from_nhwc(&nhwc, h, w, d);
    assert_eq!(npu.len(), 2 * 2 * 3 * 32);
    // y = 1, x = 2, channel 33: second group, value 1 * 120 + 2 * 40 + 33
    assert_eq!(npu[((2 + 1) * 3 + 2) * 32 + 1], 233);
    // A missing channel.
    assert_eq!(npu[(3 + 2) * 32 + 8], 0);
    assert_eq!(tensor::to_nhwc(&npu, h, w, w, d), nhwc);
}

#[test]
fn reference_by_hand() {
    // Sum of a 2x2 window, 3x3 input, padding only at the bottom and right.
    let sum = Op::Depthwise { weights: weights(4, 1, 1), out: UNIT };
    let mut g = Graph {
        input: (3, 3, 1),
        range: UNIT,
        layers: vec![layer(sum, (2, 2), (1, 1), Padding::Same)],
    };
    let input = [1, 2, 3, 4, 5, 6, 7, 8, 200];
    let sums = [12, 16, 9, 24, 219, 206, 15, 208, 200];
    assert_eq!(run(&g, &input, Rounding::default()).unwrap(), sums);
    g.layers.push(layer(Op::MaxPool, (2, 2), (2, 2), Padding::Valid));
    assert_eq!(run(&g, &input, Rounding::default()).unwrap(), [219]);
}

#[test]
fn refuses_what_is_not_covered() {
    let conv = |d: u32, o: u32, k: u32| Op::Conv {
        channels: o,
        weights: weights(k * d * o, o, 1),
        out: UNIT,
    };
    let refused = |input: (u32, u32, u32), l: Vec<Layer>, why: &str| {
        let e = compile(&Graph { input, range: UNIT, layers: l }).unwrap_err().0;
        assert!(e.contains(why), "{e}");
    };
    let same = Padding::Same;
    refused((8, 8, 32), vec![], "1 to 5 are supported");
    refused((8, 8, 32), vec![layer(conv(32, 32, 64), (8, 8), (1, 1), same)], "more than 49");
    refused((8, 225, 32), vec![layer(conv(32, 32, 9), (3, 3), (1, 1), same)], "width of the input");
    refused((8, 8, 32), vec![layer(conv(16, 32, 9), (3, 3), (1, 1), same)], "weights, expected");
    refused((8, 8, 32), vec![layer(Op::MaxPool, (2, 2), (0, 1), same)], "is not in 1 to");
    refused((8, 8, 288), vec![layer(Op::MaxPool, (2, 2), (2, 2), same)], "depth groups");
    refused((1, 1, 32), vec![layer(Op::MaxPool, (2, 2), (1, 1), Padding::Valid)], "larger than the");
}

/// Any shape gives a file or an error, never an overflow, and the addresses
/// stay inside the file and the constants.
#[test]
fn any_shape() {
    let mut seed = 1u32;
    let mut pick = |list: &[u32]| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        list[(seed >> 16) as usize % list.len()]
    };
    let (sides, depths) = ([1, 2, 7, 8, 40, 129, 224, 4096], [1, 3, 8, 32, 33, 64, 200]);
    let mut good = 0;
    for _ in 0..400 {
        let (d, k) = (pick(&depths), (pick(&[1, 2, 3, 5, 7, 49]), pick(&[1, 2, 3, 7])));
        let (n, o) = (k.0 * k.1, pick(&depths));
        let op = match pick(&[0, 1, 2]) {
            0 => Op::Conv { channels: o, weights: weights(n * d * o, o, 1), out: UNIT },
            1 => Op::Depthwise { weights: weights(n * d, d, 1), out: UNIT },
            _ => Op::MaxPool,
        };
        let stride = (pick(&[1, 2, 5, 4096]), pick(&[1, 2, 5, 4096]));
        let padding = if pick(&[0, 1]) == 0 { Padding::Same } else { Padding::Valid };
        let input = (pick(&sides), pick(&sides), d);
        let g = Graph { input, range: UNIT, layers: vec![layer(op, k, stride, padding)] };
        let Ok(c) = compile(&g) else { continue };
        good += 1;
        assert_eq!(c.first_block_size() % 32, 0);
        for r in &c.relocations {
            assert!(r.place + 4 <= c.chunk_size);
            assert!(r.value == 0 || (r.value as usize) < c.constants.len());
        }
        let (oh, ow, o) = c.output;
        assert!(c.output_width >= ow);
        assert!(c.output_size >= tensor::size(oh, c.output_width, o));
    }
    assert!(good > 50, "only {good} shapes compiled");
}

/// Images that need parts next to each other, and 1x1 with many outputs.
#[test]
fn wide_images() {
    let plan = |input: (u32, u32, u32), o: u32, k: u32, s: u32, op: u32| {
        let (d, n) = (input.2, k * k);
        let op = match op {
            0 => Op::Conv { channels: o, weights: weights(n * d * o, o, 1), out: UNIT },
            1 => Op::Depthwise { weights: weights(n * d, d, 1), out: UNIT },
            _ => Op::MaxPool,
        };
        let l = layer(op, (k, k), (s, s), Padding::Same);
        let c = compile(&Graph { input, range: UNIT, layers: vec![l] }).unwrap();
        let (h, w, o) = c.output;
        assert_eq!(c.output_size % tensor::size(1, c.output_width, o), 0);
        assert!(c.output_size >= tensor::size(h, w, o));
        c.plans[0]
    };
    // The example of the format page has 16 x 16 parts. This may not be worse.
    let p = plan((224, 224, 32), 32, 3, 1, 0);
    assert!(p.nx * 224u32.div_ceil(p.yt) <= 256, "{p:?}");
    assert!(plan((224, 224, 3), 32, 7, 2, 0).nx > 1);
    assert!(plan((224, 224, 32), 32, 3, 1, 1).nx >= 1);
    plan((224, 224, 64), 64, 3, 2, 2);
    plan((223, 223, 32), 32, 3, 1, 0);
    // 1024 outputs: their weights are half of the memory of schedule C.
    assert_eq!(plan((8, 8, 32), 1024, 1, 1, 0).schedule, Schedule::D);
}

/// An image with three channels, in both forms.
#[test]
fn few_channels() {
    let image = Form::Planes { rows: 4, slots: 1, top: 1, left: 2, fill: 7 };
    let nhwc: Vec<u8> = (10..10 + 2 * 3 * 2).collect();
    let planes = image.from_nhwc(&nhwc, 2, 3, 2);
    assert_eq!(planes.len(), 2 * 4 * 32);
    // Channel 1, y = 1, x = 2 is the last value; the row above it is y = 0.
    assert_eq!(planes[4 * 32 + 2 * 32 + 1..][..5], [7, 17, 19, 21, 7]);
    assert_eq!(planes[..32], [7; 32]);

    let data = (0..5 * 5 * 3 * 40u32).map(|i| (i * 37 % 61 + 97) as u8).collect();
    let weights = Weights {
        data,
        range: Range { min: -1.0, max: 1.0 },
        bias: Bias::Real((0..40).map(|i| f64::from(i) * 0.05 - 1.0).collect()),
    };
    let op = Op::Conv { channels: 40, weights, out: Range { min: -5.0, max: 7.0 } };
    let layers = vec![
        layer(op, (5, 5), (2, 2), Padding::Same),
        layer(Op::MaxPool, (2, 2), (2, 2), Padding::Valid),
    ];
    let g = Graph { input: (60, 70, 3), range: Range { min: 0.0, max: 1.0 }, layers };
    let normal = compile(&g).unwrap();
    assert_eq!((normal.layers, normal.input_form), (2, Form::Groups));
    let mut plans = normal.plans.clone();
    plans[0] = npuc::few::choose(&g.shapes().unwrap()[0], &g.layers[0].op).unwrap();
    let few = compile_with(&g, &plans).unwrap();
    // 35 output columns are two parts of 32; the input is 2 + 70 columns and fill.
    assert_eq!((few.layers, few.plans[0].nx), (3, 2));
    let want = Form::Planes { rows: 60, slots: 5, top: 0, left: 1, fill: 0 };
    assert_eq!(few.input_form, want);
    assert!(compile_with(&g, &[plans[1], plans[0]]).is_err());

    let input: Vec<u8> = (0..60 * 70 * 3u32).map(|i| (i * i % 251) as u8).collect();
    let a = run(&g, &input, Rounding::default()).unwrap();
    let b = run_plans(&g, &plans, &input, Rounding::default()).unwrap();
    assert!(a.iter().any(|x| *x != a[0]));
    assert!(a.iter().zip(&b).all(|(x, y)| x.abs_diff(*y) <= 1));
}
