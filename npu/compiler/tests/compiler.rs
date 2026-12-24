// SPDX-License-Identifier: AGPL-3.0-only
//! Files that are equal to the stock compiler's are tested by examples/compare.rs.
//! Here: the parts that need no samples.

use npuc::graph::Weights;
use npuc::reference::{Rounding, run, run_plans};
use npuc::tensor::Form;
use npuc::{Bias, Graph, Input, Layer, Op, Padding, Range, Schedule};
use npuc::{compile, compile_with, lower, tensor};

const UNIT: Range = Range { min: 0.0, max: 255.0 };

fn weights(n: u32, o: u32, value: u8) -> Weights {
    Weights { data: vec![value; n as usize], range: UNIT, bias: Bias::Real(vec![0.0; o as usize]) }
}

fn layer(op: Op, kernel: (u32, u32), stride: (u32, u32), padding: Padding) -> Layer {
    Layer::new(op, kernel, stride, padding)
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
    assert_eq!(tensor::to_nhwc(&npu, h, w, d), nhwc);
}

#[test]
fn reference_by_hand() {
    // Sum of a 2x2 window, 3x3 input, padding only at the bottom and right.
    let sum = Op::Depthwise { weights: weights(4, 1, 1), out: UNIT };
    let sum = layer(sum, (2, 2), (1, 1), Padding::Same);
    let g = Graph::chain((3, 3, 1), UNIT, vec![sum.clone()]);
    let input = [vec![1, 2, 3, 4, 5, 6, 7, 8, 200]];
    let sums = [12, 16, 9, 24, 219, 206, 15, 208, 200];
    assert_eq!(run(&g, &input, Rounding::default()).unwrap(), sums);
    let pool = layer(Op::MaxPool, (2, 2), (2, 2), Padding::Valid);
    let g = Graph::chain((3, 3, 1), UNIT, vec![sum, pool]);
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
        let e = compile(&Graph::chain(input, UNIT, l)).unwrap_err().0;
        assert!(e.contains(why), "{e}");
    };
    let same = Padding::Same;
    refused((8, 8, 32), vec![], "0 layers");
    refused((8, 8, 32), vec![layer(conv(32, 32, 324), (18, 18), (1, 1), same)], "more than 315");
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
    for _ in 0..600 {
        let (d, k) = (pick(&depths), (pick(&[1, 2, 3, 5, 7, 49]), pick(&[1, 2, 3, 7])));
        let (n, o) = (k.0 * k.1, pick(&depths));
        let op = match pick(&[0, 1, 2, 3]) {
            0 => Op::Conv { channels: o, weights: weights(n * d * o, o, 1), out: UNIT },
            1 => Op::Depthwise { weights: weights(n * d, d, 1), out: UNIT },
            2 => Op::AvgPool,
            _ => Op::MaxPool,
        };
        let stride = (pick(&[1, 2, 5, 4096]), pick(&[1, 2, 5, 4096]));
        let padding = if pick(&[0, 1]) == 0 { Padding::Same } else { Padding::Valid };
        let input = (pick(&sides), pick(&sides), d);
        let g = Graph::chain(input, UNIT, vec![layer(op, k, stride, padding)]);
        let Ok(c) = compile(&g) else { continue };
        good += 1;
        assert_eq!(c.first_block_size() % 32, 0);
        for r in &c.relocations {
            assert!(r.place + 4 <= c.chunk_size);
            assert!(r.value == 0 || (r.value as usize) < c.constants.len());
        }
        let (oh, ow, o) = c.output;
        assert!(c.output_size >= tensor::size(oh, ow, o));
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
        let c = compile(&Graph::chain(input, UNIT, vec![l])).unwrap();
        let (h, w, o) = c.output;
        assert_eq!(c.output_size % tensor::size(1, w, o), 0);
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
    let unit = Range { min: 0.0, max: 1.0 };
    let layers = vec![
        layer(op, (5, 5), (2, 2), Padding::Same),
        layer(Op::MaxPool, (2, 2), (2, 2), Padding::Valid),
    ];
    let g = Graph::chain((60, 70, 3), unit, layers);
    let l = lower(&g).unwrap();
    let normal = compile(&g).unwrap();
    assert_eq!((normal.layers, normal.input_forms[0]), (2, Form::Groups));
    let input = [(0..60 * 70 * 3u32).map(|i| (i * i % 251) as u8).collect()];
    let a = run(&g, &input, Rounding::default()).unwrap();
    assert!(a.iter().any(|x| *x != a[0]));
    let want = Form::Planes { rows: 60, slots: 5, top: 0, left: 1, fill: 0 };
    // Two layers for the convolution, or one if the pooling reads the 16 bit values.
    for (raw, layers) in [(false, 3), (true, 2)] {
        let first = npuc::few::choose(&l.steps[0].shape, raw).unwrap();
        let plans = npuc::network::plans(&l, |i, _| Ok((i == 0).then_some(first))).unwrap();
        let few = compile_with(&l, &plans).unwrap();
        assert_eq!((few.layers, few.plans[0].nx), (layers, 2));
        // 35 output columns are two parts of 32. They need 131 columns: 5 slots.
        assert_eq!(few.input_forms[0], want);
        assert!(compile_with(&l, &[plans[1], plans[0]]).is_err());
        let b = run_plans(&l, &plans, &input, Rounding::default()).unwrap();
        assert!(a.iter().zip(&b).all(|(x, y)| x.abs_diff(*y) <= 1));
    }
}

/// Mean of the real values, sum and concat, with numbers to check by hand.
#[test]
fn reference_of_new_operations() {
    let average = |padding, kernel| {
        let l = layer(Op::AvgPool, kernel, (1, 1), padding);
        let g = Graph::chain((3, 3, 1), UNIT, vec![l]);
        compile(&g).unwrap();
        run(&g, &[vec![1, 2, 3, 4, 5, 6, 7, 8, 90]], Rounding::default()).unwrap()
    };
    assert_eq!(average(Padding::Valid, (3, 3)), [14]);
    // Windows of 4, 2 and 1 real values.
    assert_eq!(average(Padding::Same, (2, 2)), [3, 4, 5, 6, 27, 48, 8, 49, 90]);

    // Two inputs with ranges of 0 to 1 and 0 to 2, 40 and 8 channels.
    let range = |max| Range { min: 0.0, max };
    let input = |d, max| Input { size: (1, 2, d), range: range(max) };
    let at = |op, from: &[usize]| Layer {
        from: from.to_vec(),
        ..layer(op, (1, 1), (1, 1), Padding::Valid)
    };
    let graph = |other, l| Graph { inputs: vec![input(40, 1.0), input(other, 2.0)], layers: vec![l] };
    let add = graph(40, at(Op::Add { out: range(4.0) }, &[0, 1]));
    let sum = run(&add, &[vec![40; 80], vec![80; 80]], Rounding::default()).unwrap();
    assert_eq!(sum, vec![50; 80]);
    let c = compile(&add).unwrap();
    // Two copies and the sum.
    assert_eq!((c.layers, c.input_patches.len()), (3, 2));

    // Bytes of the first input count half in the joint range. 40 channels leave a gap in the
    // joint tensor, so a convolution follows the two copies.
    let concat = graph(8, at(Op::Concat, &[0, 1]));
    let both = run(&concat, &[(0..80).collect(), (100..116).collect()], Rounding::default()).unwrap();
    assert_eq!((both.len(), both[2], both[40], both[48 + 2], both[95]), (96, 1, 100, 21, 115));
    assert_eq!(compile(&concat).unwrap().layers, 3);
}

/// Each tensor between layers has its own place as long as somebody reads it.
#[test]
fn branches() {
    let conv = |o: u32| Op::Conv { channels: o, weights: weights(32 * o, o, 1), out: UNIT };
    let at = |op, from: &[usize]| Layer {
        from: from.to_vec(),
        ..layer(op, (1, 1), (1, 1), Padding::Same)
    };
    let mut g = Graph {
        inputs: vec![Input { size: (6, 6, 32), range: UNIT }],
        layers: vec![
            at(conv(32), &[0]),
            at(conv(32), &[1]),
            at(Op::Add { out: UNIT }, &[1, 2]),
            at(conv(64), &[3]),
            at(Op::Concat, &[4, 1, 3]),
            at(Op::MaxPool, &[5]),
        ],
    };
    let c = compile(&g).unwrap();
    // The add has its inputs where they are. Of the concat, one input is written at once.
    assert_eq!(c.layers, 7);
    let written: Vec<_> = c.relocations.iter().filter_map(|r| r.writes).collect();
    let joint = written[3].0;
    let slices: Vec<u32> = written.iter().filter(|w| w.0 == joint).map(|w| w.1).collect();
    assert_eq!(slices, [0, 2 * 6 * 32, 3 * 6 * 32]);
    let first = c.relocations.iter().find(|r| r.writes == Some((0, 0))).unwrap().value;
    assert!(c.relocations.iter().filter_map(|r| r.writes.map(|w| (w.0, r.value))).skip(1).all(
        |(_, at)| at.abs_diff(first) >= 6 * 6 * 32
    ));
    let input = [(0..6 * 6 * 32).map(|i| (i % 7) as u8).collect()];
    let l = lower(&g).unwrap();
    let out = run_plans(&l, &c.plans, &input, Rounding::default()).unwrap();
    assert_eq!(out.len(), 6 * 6 * 128);
    // A result that nobody reads, a tensor from below, and an add of different sizes.
    g.layers[2].from = vec![2, 2];
    assert!(compile(&g).unwrap_err().0.contains("with itself"));
    g.layers[2].from = vec![1, 5];
    assert!(compile(&g).unwrap_err().0.contains("made later"));
    g.layers[2].from = vec![1, 0];
    assert!(compile(&g).unwrap_err().0.contains("nobody reads"));
}
