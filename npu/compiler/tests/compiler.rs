// SPDX-License-Identifier: AGPL-3.0-only
//! Files that are equal to the stock compiler's are tested by examples/compare.rs.
//! Here: the parts that need no samples.

use std::path::Path;

use npuc::check::{Use, check};
use npuc::graph::Weights;
use npuc::network::Buffer;
use npuc::quant::Quant;
use npuc::reference::{Rounding, run, run_plans};
use npuc::tensor::Form;
use npuc::text::parse;
use npuc::tflite::import;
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

/// With one column at once the sums have 5 (8 bit) or 4 (16 bit) bits more, and so has the bias.
/// Both factors were confirmed on the NPU.
#[test]
fn bias_of_depthwise() {
    for (stride, factor) in [(1, 1), (2, 32)] {
        let mut w = weights(9 * 8, 8, 1);
        w.bias = Bias::Raw(vec![-207; 8]);
        let op = Op::Depthwise { weights: w, out: UNIT };
        let layers = vec![layer(op, (3, 3), (stride, stride), Padding::Same)];
        let c = compile(&Graph::chain((16, 16, 8), UNIT, layers)).unwrap();
        assert_eq!(c.constants[..4], (-207i32 * factor).to_le_bytes());
    }
    // 16 bit input from few16: e = 2 (stride 1, even width) uses factor 1; e = 1 (stride 2, or
    // stride 1 with odd width) uses factor 16. Raw biases also scale by 257 for 16 bit inputs.
    for (input, stride, factor) in [((32, 32, 3), 1, 1), ((32, 32, 3), 2, 16), ((14, 14, 3), 1, 16)] {
        let conv = Op::Conv { channels: 8, weights: weights(9 * 3 * 8, 8, 1), out: UNIT };
        let mut dw = weights(9 * 8, 8, 1);
        dw.bias = Bias::Raw(vec![-13; 8]);
        let layers = vec![
            layer(conv, (3, 3), (2, 2), Padding::Same),
            layer(Op::Depthwise { weights: dw, out: UNIT }, (3, 3), (stride, stride), Padding::Same),
        ];
        let g = Graph::chain(input, UNIT, layers);
        let l = lower(&g).unwrap();
        let first = npuc::few::choose(&l.steps[0].shape, true).unwrap();
        let plans = npuc::network::plans(&l, |i, _| Ok((i == 0).then_some(first))).unwrap();
        let c = compile_with(&l, &plans).unwrap();
        // Depthwise constants start after layer 0 (aligned to 256 bytes); bias is first.
        let blocks = check(&c).unwrap();
        let dw_bias = blocks.iter().filter(|t| t.layer == 1 && t.buffer == Buffer::Constants).min_by_key(|t| t.from).unwrap();
        let at = dw_bias.from as usize;
        assert_eq!(c.constants[at..at + 4], (-13i32 * 257 * factor).to_le_bytes());
    }
    // Overflow past 28 bits for 16 bit depthwise e = 1 is refused.
    let conv = Op::Conv { channels: 8, weights: weights(9 * 3 * 8, 8, 1), out: UNIT };
    let mut dw = weights(9 * 8, 8, 1);
    dw.bias = Bias::Raw(vec![1_000_000; 8]);
    let layers = vec![
        layer(conv, (3, 3), (2, 2), Padding::Same),
        layer(Op::Depthwise { weights: dw, out: UNIT }, (3, 3), (2, 2), Padding::Same),
    ];
    let g = Graph::chain((32, 32, 3), UNIT, layers);
    let l = lower(&g).unwrap();
    let first = npuc::few::choose(&l.steps[0].shape, true).unwrap();
    let plans = npuc::network::plans(&l, |i, _| Ok((i == 0).then_some(first))).unwrap();
    let err = compile_with(&l, &plans).unwrap_err().0;
    assert!(err.contains("28 bits"), "{err}");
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
    refused((8, 8, 1056), vec![layer(Op::MaxPool, (2, 2), (2, 2), same)], "depth groups");
    refused((1, 1, 32), vec![layer(Op::MaxPool, (2, 2), (1, 1), Padding::Valid)], "larger than the");
    // Without 0 in the range the zero point does not fit into the byte for the padding.
    let g = Graph::chain((8, 8, 32), Range { min: 1.0, max: 2.0 }, vec![layer(conv(32, 32, 1), (1, 1), (1, 1), same)]);
    assert!(compile(&g).unwrap_err().0.contains("must include 0"));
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
            assert!(r.place + 4 <= c.chunks[0].1);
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
    // Biases in steps of 8 bit inputs mean the same for a layer that reads 16 bit values.
    let (byte, scale) = (Quant { scale: 0.02, zero: 0 }, Quant { scale: 0.01, zero: 3 });
    let wide = Quant { scale: 0.02 / 257.0, zero: 0 };
    let raw = npuc::quant::bias(&Bias::Raw(vec![500, -70]), wide, scale, 2).unwrap();
    assert_eq!(raw, [500 * 257, -70 * 257]);
    assert_eq!(npuc::quant::bias(&Bias::Real(vec![0.1, -0.014]), wide, scale, 2).unwrap(), raw);
    assert_eq!(npuc::quant::bias(&Bias::Raw(vec![500]), byte, scale, 1).unwrap(), [500]);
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
    // An add of a tensor with itself inserts a copy and compiles cleanly.
    let mut self_add = Graph::chain(
        (6, 6, 32),
        UNIT,
        vec![at(conv(32), &[0]), at(Op::Add { out: Range { min: 0.0, max: 2.0 } }, &[1, 1])],
    );
    self_add.layers[1].from = vec![1, 1];
    check(&compile(&self_add).unwrap()).unwrap();
    // A result that nobody reads, a tensor from below.
    g.layers[2].from = vec![1, 5];
    assert!(compile(&g).unwrap_err().0.contains("made later"));
    g.layers[2].from = vec![1, 0];
    assert!(compile(&g).unwrap_err().0.contains("nobody reads"));
}

/// Just enough of a flatbuffer writer: each part is written after the one that points to it.
enum Value<'a> {
    Byte(u8),
    Int(i32),
    /// raw elements of `.0` bytes
    List(usize, Vec<u8>),
    Table(&'a [(usize, Value<'a>)]),
    Tables(Vec<&'a [(usize, Value<'a>)]>),
}

fn point(b: &mut [u8], at: usize, to: usize) {
    b[at..at + 4].copy_from_slice(&((to - at) as u32).to_le_bytes());
}

fn table(b: &mut Vec<u8>, fields: &[(usize, Value)]) -> usize {
    let slots = fields.iter().map(|f| f.0 + 1).max().unwrap_or(0);
    let start = b.len();
    b.resize(start + (4 + 2 * slots).next_multiple_of(4), 0);
    b[start..start + 2].copy_from_slice(&(4 + 2 * slots as u16).to_le_bytes());
    let at = b.len();
    b.extend(((at - start) as i32).to_le_bytes());
    b.resize(at + 4 + 4 * fields.len(), 0);
    for (i, (slot, value)) in fields.iter().enumerate() {
        let here = 4 + 4 * i;
        b[start + 4 + 2 * slot..][..2].copy_from_slice(&(here as u16).to_le_bytes());
        let here = at + here;
        let end = b.len();
        match value {
            Value::Byte(x) => b[here] = *x,
            Value::Int(x) => b[here..here + 4].copy_from_slice(&x.to_le_bytes()),
            Value::List(size, data) => {
                point(b, here, end);
                b.extend(((data.len() / size) as u32).to_le_bytes());
                b.extend(data);
                b.resize(b.len().next_multiple_of(4), 0);
            }
            Value::Table(t) => {
                let to = table(b, t);
                point(b, here, to);
            }
            Value::Tables(all) => {
                point(b, here, end);
                b.extend((all.len() as u32).to_le_bytes());
                b.resize(end + 4 + 4 * all.len(), 0);
                for (k, t) in all.iter().enumerate() {
                    let to = table(b, t);
                    point(b, end + 4 + 4 * k, to);
                }
            }
        }
    }
    at
}

fn ints(v: &[i32]) -> Value<'static> {
    Value::List(4, v.iter().flat_map(|x| x.to_le_bytes()).collect())
}

/// A convolution 1x1 from 2 to 2 channels with relu, and a softmax. `scales`: of the weights.
fn model(signed: bool, scales: &[f32]) -> Vec<u8> {
    use Value::{Byte, Int, List, Table, Tables};
    let kind = || Byte(if signed { 9 } else { 3 });
    let zero = if signed { -128i64 } else { 0 };
    let quant = |scales: &[f32], zero: i64| {
        let s = scales.iter().flat_map(|x| x.to_le_bytes()).collect();
        [(2, List(4, s)), (3, List(8, zero.to_le_bytes().repeat(scales.len())))]
    };
    let (qi, qw, qo) = (quant(&[1.0], zero), quant(scales, zero), quant(&[1.0], zero + 10));
    let flip = if signed { 0x80 } else { 0 };
    let w = vec![1 ^ flip, 2 ^ flip, 3 ^ flip, flip];
    let bias = [5i32, -7].iter().flat_map(|x| x.to_le_bytes()).collect();
    let (shape, flat) = ([1, 1, 2, 2], [1, 4]);
    let options = [(0, Byte(1)), (1, Int(1)), (2, Int(1)), (3, Byte(1))];
    let mut b = vec![0; 8];
    let root = table(
        &mut b,
        &[
            (0, Int(3)),
            (1, Tables(vec![&[(0, Byte(3)), (3, Int(3))], &[(0, Byte(25))], &[(0, Byte(22))]])),
            (2, Tables(vec![&[
                (0, Tables(vec![
                    &[(0, ints(&shape)), (1, kind()), (4, Table(&qi))],
                    &[(0, ints(&[2, 1, 1, 2])), (1, kind()), (2, Int(1)), (4, Table(&qw))],
                    &[(0, ints(&[2])), (1, Byte(2)), (2, Int(2))],
                    &[(0, ints(&shape)), (1, kind()), (4, Table(&qo))],
                    &[(0, ints(&flat)), (1, kind()), (4, Table(&qo))],
                    &[(0, ints(&flat)), (1, kind()), (4, Table(&qo))],
                ])),
                (1, ints(&[0])),
                (2, ints(&[5])),
                (3, Tables(vec![
                    &[(1, ints(&[0, 1, 2])), (2, ints(&[3])), (4, Table(&options))],
                    &[(0, Int(2)), (1, ints(&[3])), (2, ints(&[4]))],
                    &[(0, Int(1)), (1, ints(&[4])), (2, ints(&[5])), (4, Table(&[(0, Int(0x3f80_0000))]))],
                ])),
            ]])),
            (4, Tables(vec![&[], &[(0, List(1, w))], &[(0, List(1, bias))]])),
        ],
    );
    point(&mut b, 0, root);
    b[4..8].copy_from_slice(b"TFL3");
    b
}

/// Unsigned and signed bytes give the same network, and it computes what the model says.
/// Different scales for the channels are refused. Damaged files give an error, not a crash.
#[test]
fn tflite() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tflite");
    std::fs::create_dir_all(&dir).unwrap();
    let mut files = Vec::new();
    for signed in [false, true] {
        let m = import(&model(signed, &[1.0])).unwrap();
        m.write(&dir).unwrap();
        let parsed = parse(&m.text, &dir).unwrap();
        assert_eq!(parsed.softmax, Some(1.0));
        // Points (10, 20) and (0, 3): 1a + 2b + 5 and 3a - 7. The relu cuts off
        // the range below 0, so 255 stands for 245 instead of the 1.0 for each step in the model.
        let out = run(&parsed.graph, &[vec![10, 20, 0, 3]], Rounding::default()).unwrap();
        assert_eq!(out, [55, 23, 11, 0].map(|x| (f64::from(x) * 255.0 / 245.0).round() as u8));
        files.push(parsed.compile().unwrap().file);
    }
    assert_eq!(files[0], files[1]);
    // Per-channel weights [1.0, 2.0] now import cleanly and compute exact per-channel results.
    let pc_dir = dir.join("pc_ok");
    std::fs::create_dir_all(&pc_dir).unwrap();
    let m_pc = import(&model(true, &[1.0, 2.0])).unwrap();
    m_pc.write(&pc_dir).unwrap();
    let parsed_pc = parse(&m_pc.text, &pc_dir).unwrap();
    let compiled_pc = parsed_pc.compile().unwrap();
    check(&compiled_pc).unwrap();
    let out_pc = run(&parsed_pc.graph, &[vec![10, 20, 0, 3]], Rounding::default()).unwrap();
    // ch0 (scale 1.0): 1*10 + 2*20 + 5 = 55; 1*0 + 2*3 + 5 = 11
    // ch1 (scale 2.0): (3*10 - 7)*2 = 46; (3*0 - 7)*2 = -14 -> relu 0
    assert_eq!(out_pc, [55, 46, 11, 0].map(|x| (f64::from(x) * 255.0 / 245.0).round() as u8));

    let good = model(false, &[1.0]);
    for n in 0..good.len() {
        let _ = import(&good[..n]);
        for value in [0, 0x80, 0xff] {
            let mut bad = good.clone();
            bad[n] = value;
            if let Ok(m) = import(&bad) {
                let _ = m.write(&dir).and_then(|()| parse(&m.text, &dir)?.compile());
            }
        }
    }
}

/// The parts of a long network give the same result as all of it at once.
#[test]
fn long_networks() {
    let mut text = String::from("input size=8,8,32 range=0,255\n");
    for _ in 0..72 {
        text += "avgpool kernel=2,2 stride=1,1 padding=same\n";
    }
    let whole = parse(&text, Path::new(".")).unwrap();
    assert!(whole.compile().is_err());
    let input: Vec<u8> = (0..8 * 8 * 32u32).map(|i| ((i * i) >> 3) as u8).collect();
    let expected = run(&whole.graph, std::slice::from_ref(&input), Rounding::default()).unwrap();
    let parts = whole.parts().unwrap();
    assert_eq!(parts.iter().map(|p| p.first).collect::<Vec<_>>(), [0, 70]);
    // The first part has several chunks; compile has checked its blocks.
    let c = parts[0].parsed.compile().unwrap();
    assert!(c.chunks.len() > 1 && c.chunks.iter().all(|x| x.1 <= 30720), "{:?}", c.chunks);
    assert_eq!(c.chunks.windows(2).filter(|w| w[0].0 + w[0].1 != w[1].0).count(), 0);
    assert_eq!((c.input_patches[0].chunk, c.output_patch.chunk), (1, c.chunks.len() as u32));
    let data = parts.iter().fold(input, |x, p| {
        let (l, plans) = p.parsed.steps().unwrap();
        run_plans(&l, &plans, &[x], Rounding::default()).unwrap()
    });
    assert_eq!(data, expected);
}

/// The check of the finished file notices each address, count and step that is too large.
#[test]
fn bounds() {
    let conv = Op::Conv { channels: 64, weights: weights(9 * 32 * 64, 64, 1), out: UNIT };
    let layers = vec![
        layer(conv, (3, 3), (1, 1), Padding::Same),
        layer(Op::Depthwise { weights: weights(9 * 64, 64, 1), out: UNIT }, (3, 3), (2, 2), Padding::Same),
        layer(Op::MaxPool, (2, 2), (2, 2), Padding::Valid),
    ];
    let c = compile(&Graph::chain((64, 64, 32), UNIT, layers)).unwrap();
    let blocks = check(&c).unwrap();
    assert_eq!(blocks.len(), 10);
    for (r, region) in c.relocations.iter().zip(&c.regions) {
        let at = |word: usize| c.at(r.chunk, r.place) - 16 + 4 * word;
        // Counts, stored twice in a word or less one.
        let (pairs, counts): (&[usize], &[usize]) = match region.what {
            // Between layers there can be rows that nobody needs, so only the input of the network.
            Use::Read if matches!(r.buffer, Buffer::Input(_)) => (&[16, 19, 21], &[18, 20, 22]),
            Use::Read => (&[], &[]),
            Use::Constant => (&[16], &[]),
            Use::Write { .. } => (&[10, 13, 15], &[12, 14, 16]),
        };
        let more = pairs.iter().map(|&w| (w, 0x0001_0001)).chain(counts.iter().map(|&w| (w, 1)));
        for (word, add) in more {
            let mut bad = c.clone();
            let old = u32::from_le_bytes(bad.file[at(word)..][..4].try_into().unwrap());
            bad.file[at(word)..][..4].copy_from_slice(&(old + add).to_le_bytes());
            assert!(check(&bad).is_err(), "word {word} of {:?}", region.what);
        }
        // An address in the table that is one slot too far.
        let (mut bad, old) = (c.clone(), [r.place.to_le_bytes(), r.value.to_le_bytes()].concat());
        let entry = bad.file.windows(8).rposition(|w| w == old).unwrap();
        bad.file[entry + 4..][..4].copy_from_slice(&(r.value + 32).to_le_bytes());
        assert!(check(&bad).is_err());
    }
}

/// Global average pooling with `no_again` (deep-074) and 9x9 padded average pooling (table-112..114).
#[test]
fn average_no_again_and_large_table() {
    let text = "input name=t0 size=7,7,512 range=0,1\navgpool name=t1 from=t0 kernel=7,7 stride=1,1 padding=valid\n";
    let parsed = parse(text, Path::new(".")).unwrap();
    let (l, own) = parsed.steps().unwrap();
    assert!(!own[0].no_again);
    let all = npuc::plan::all(&l.steps[0].shape, true);
    let alt = *all.iter().find(|p| p.no_again && p.nin == own[0].nin && p.nout == own[0].nout).unwrap();
    let c_own = compile_with(&l, &own).unwrap();
    let c_alt = compile_with(&l, &[alt]).unwrap();
    check(&c_own).unwrap();
    check(&c_alt).unwrap();
    assert_ne!(c_own.file, c_alt.file);
    // Plan text round-trip with the 12th field for no_again.
    let plan_str = npuc::text::plan_texts(&l, &[alt])[0].clone();
    assert!(plan_str.ends_with(",1,1"), "{plan_str}");
    let with_plan = format!(
        "input name=t0 size=7,7,512 range=0,1\navgpool name=t1 from=t0 kernel=7,7 stride=1,1 padding=valid plan={plan_str}\n"
    );
    let reparsed = parse(&with_plan, Path::new(".")).unwrap();
    assert_eq!(reparsed.compile().unwrap().file, c_alt.file);
    // no_again is refused on non-Average layers.
    let bad = format!(
        "input name=t0 size=7,7,32 range=0,1\nmaxpool name=t1 from=t0 kernel=7,7 stride=1,1 padding=valid plan={plan_str}\n"
    );
    assert!(parse(&bad, Path::new(".")).unwrap().compile().is_err());

    // 9x9 padded average pooling (LCM = 6,350,400 < 2^27) compiles and passes bounds check;
    // 15x15 padded average pooling (LCM >= 2^27) stays refused.
    let avg9 = Graph::chain((32, 32, 32), UNIT, vec![layer(Op::AvgPool, (9, 9), (1, 1), Padding::Same)]);
    check(&compile(&avg9).unwrap()).unwrap();
    let avg15 = Graph::chain((32, 32, 32), UNIT, vec![layer(Op::AvgPool, (15, 15), (1, 1), Padding::Same)]);
    assert!(compile(&avg15).unwrap_err().0.contains("too many different sizes"));
}

/// Explicit asymmetric padding (for fused PAD/PADV2) compiles, passes bounds check, and matches reference.
#[test]
fn explicit_padding() {
    let w = weights(9 * 32 * 32, 32, 1);
    let g = Graph::chain(
        (8, 8, 32),
        UNIT,
        vec![
            layer(Op::Conv { channels: 32, weights: w.clone(), out: Range { min: 0.0, max: 10.0 } }, (3, 3), (2, 2), Padding::Explicit { top: 1, bottom: 1, left: 1, right: 1 }),
            layer(Op::Depthwise { weights: weights(9 * 32, 32, 1), out: Range { min: 0.0, max: 10.0 } }, (3, 3), (1, 1), Padding::Explicit { top: 1, bottom: 0, left: 0, right: 1 }),
            layer(Op::MaxPool, (2, 2), (2, 2), Padding::Explicit { top: 0, bottom: 1, left: 0, right: 1 }),
        ],
    );
    let c = compile(&g).unwrap();
    check(&c).unwrap();
    assert_eq!(c.output, (2, 2, 32));
    // Text format round-trip with padding=top,bottom,left,right.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("explicit_pad");
    std::fs::create_dir_all(&dir).unwrap();
    let text = "\
input size=6,6,32 range=0,1
maxpool kernel=3,3 stride=2,2 padding=1,1,1,1
avgpool kernel=3,3 stride=1,1 padding=1,0,1,0
";
    let parsed = parse(text, &dir).unwrap();
    let c2 = parsed.compile().unwrap();
    check(&c2).unwrap();
    assert_eq!(c2.output, (2, 2, 32));
    // Padded avgpool with explicit top=1,left=1 on 3x3 (same output size) must use AveragePadded.
    let (l, _) = parsed.steps().unwrap();
    assert_eq!(l.steps[1].shape.kind, npuc::graph::Kind::AveragePadded);
    // Input with 1 at (0,0) and 0 elsewhere: explicit pad 1,1,1,1 with stride 2 puts (0,0) in output (0,0).
    let mut input = vec![0u8; 6 * 6 * 32];
    input[0] = 200;
    let out = run(&parsed.graph, &[input], Rounding::default()).unwrap();
    assert_eq!(out[0], 50); // avgpool 3x3 with top=1,left=1 covers 2x2=4 real pixels -> 200/4 = 50
}

/// Multi-branch concat where branches tile y with different extra trailing rows (Inception v1 pattern).
#[test]
fn concat_extra_rows_bounds() {
    let conv = |in_c: u32, out_c: u32, k: u32| Op::Conv {
        channels: out_c,
        weights: weights(k * k * in_c * out_c, out_c, 1),
        out: UNIT,
    };
    let at = |op, from: &[usize], k| Layer {
        from: from.to_vec(),
        ..layer(op, (k, k), (1, 1), Padding::Same)
    };
    // 14x14 with 4 branches including 208ch and 48ch (channel gaps + differing yt tiling).
    let g = Graph {
        inputs: vec![Input { size: (14, 14, 192), range: UNIT }],
        layers: vec![
            at(conv(192, 192, 1), &[0], 1),
            at(conv(192, 208, 3), &[0], 3),
            at(conv(192, 48, 3), &[0], 3),
            at(conv(192, 64, 1), &[0], 1),
            at(Op::Concat, &[1, 2, 3, 4], 1),
        ],
    };
    let c = compile(&g).unwrap();
    check(&c).unwrap();
    assert_eq!(c.output, (14, 14, 512));
}

/// Extended TFLite operators: PAD, PADV2, MEAN, SQUEEZE, FULLY_CONNECTED, MUL const, ADD const,
/// RELU_N1_TO_1, QUANTIZE, pooling with range/activation clipping, optional conv bias.
#[test]
fn tflite_extended_ops() {
    use Value::{Byte, Int, List, Table, Tables};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tflite_ext");
    std::fs::create_dir_all(&dir).unwrap();

    let quant = |scale: f32, zero: i64| {
        [(2, List(4, scale.to_le_bytes().to_vec())), (3, List(8, zero.to_le_bytes().to_vec()))]
    };
    // Build a complete model exercising:
    //   input [1,4,4,2] (u8, scale=1, zero=0)
    //   -> PAD [[0,0],[1,1],[1,1],[0,0]] -> [1,6,6,2]
    //   -> CONV_2D 3x3 stride 2 VALID (no bias!) -> [1,2,2,2]
    //   -> MUL by constant scalar 2 -> [1,2,2,2]
    //   -> ADD by per-channel constant [10, 20] -> [1,2,2,2]
    //   -> QUANTIZE (range change 0..255 -> 0..127.5, scale=0.5) -> [1,2,2,2]
    //   -> MEAN axes=[1,2] keep_dims=false -> [1,2]
    //   -> FULLY_CONNECTED 2->2 with bias & RELU6 -> [1,2]
    //   -> SOFTMAX -> [1,2]
    let q_u8 = quant(1.0, 0);
    let q_half = quant(0.5, 0);
    let q_fc_out = quant(1.0, 10); // range -10..245, RELU6 clips to 0..6
    let pads_data: Vec<u8> = [0i32, 0, 1, 1, 1, 1, 0, 0].iter().flat_map(|x| x.to_le_bytes()).collect();
    // Conv 3x3: identity on center pixel (ky=1, kx=1) for each channel, weight=1
    let mut conv_w = vec![0u8; 2 * 3 * 3 * 2];
    conv_w[0 * 18 + 4 * 2 + 0] = 1; // out=0 reads in=0 at center
    conv_w[1 * 18 + 4 * 2 + 1] = 1; // out=1 reads in=1 at center
    let mul_c = vec![2u8];
    let add_c = vec![10u8, 20u8];
    let mean_axes: Vec<u8> = [1i32, 2].iter().flat_map(|x| x.to_le_bytes()).collect();
    // FC 2->2: out0 = 1*x0 + 0*x1 - 50, out1 = 0*x0 + 1*x1 - 60
    let fc_w = vec![1u8, 0, 0, 1];
    let fc_b: Vec<u8> = [-50i32, -60].iter().flat_map(|x| x.to_le_bytes()).collect();

    let conv_opts = [(0, Byte(1)), (1, Int(2)), (2, Int(2)), (3, Byte(0))]; // VALID, stride 2
    let fc_opts = [(0, Byte(3))]; // RELU6
    let softmax_opts = [(0, Int(0x3f80_0000))]; // beta=1.0

    let mut b = vec![0; 8];
    let root = table(
        &mut b,
        &[
            (0, Int(3)),
            (1, Tables(vec![
                &[(0, Byte(34)), (3, Int(34))],   // 0: PAD
                &[(0, Byte(3)), (3, Int(3))],     // 1: CONV_2D
                &[(0, Byte(18)), (3, Int(18))],   // 2: MUL
                &[(0, Byte(0)), (3, Int(0))],     // 3: ADD
                &[(0, Byte(114)), (3, Int(114))], // 4: QUANTIZE
                &[(0, Byte(40)), (3, Int(40))],   // 5: MEAN
                &[(0, Byte(9)), (3, Int(9))],     // 6: FULLY_CONNECTED
                &[(0, Byte(25)), (3, Int(25))],   // 7: SOFTMAX
            ])),
            (2, Tables(vec![&[
                (0, Tables(vec![
                    &[(0, ints(&[1, 4, 4, 2])), (1, Byte(3)), (4, Table(&q_u8))],                 // 0: input
                    &[(0, ints(&[4, 2])), (1, Byte(2)), (2, Int(1))],                             // 1: pads
                    &[(0, ints(&[1, 6, 6, 2])), (1, Byte(3)), (4, Table(&q_u8))],                 // 2: padded
                    &[(0, ints(&[2, 3, 3, 2])), (1, Byte(3)), (2, Int(2)), (4, Table(&q_u8))],    // 3: conv_w
                    &[(0, ints(&[1, 2, 2, 2])), (1, Byte(3)), (4, Table(&q_u8))],                 // 4: conv_out
                    &[(0, ints(&[1])), (1, Byte(3)), (2, Int(3)), (4, Table(&q_u8))],             // 5: mul_c
                    &[(0, ints(&[1, 2, 2, 2])), (1, Byte(3)), (4, Table(&q_u8))],                 // 6: mul_out
                    &[(0, ints(&[2])), (1, Byte(3)), (2, Int(4)), (4, Table(&q_u8))],             // 7: add_c
                    &[(0, ints(&[1, 2, 2, 2])), (1, Byte(3)), (4, Table(&q_u8))],                 // 8: add_out
                    &[(0, ints(&[1, 2, 2, 2])), (1, Byte(3)), (4, Table(&q_half))],               // 9: quant_out
                    &[(0, ints(&[2])), (1, Byte(2)), (2, Int(5))],                                // 10: mean_axes
                    &[(0, ints(&[1, 2])), (1, Byte(3)), (4, Table(&q_half))],                     // 11: mean_out
                    &[(0, ints(&[2, 2])), (1, Byte(3)), (2, Int(6)), (4, Table(&q_u8))],          // 12: fc_w
                    &[(0, ints(&[2])), (1, Byte(2)), (2, Int(7))],                                // 13: fc_b
                    &[(0, ints(&[1, 2])), (1, Byte(3)), (4, Table(&q_fc_out))],                   // 14: fc_out
                    &[(0, ints(&[1, 2])), (1, Byte(3)), (4, Table(&q_fc_out))],                   // 15: softmax_out
                ])),
                (1, ints(&[0])),
                (2, ints(&[15])),
                (3, Tables(vec![
                    &[(0, Int(0)), (1, ints(&[0, 1])), (2, ints(&[2]))],
                    &[(0, Int(1)), (1, ints(&[2, 3])), (2, ints(&[4])), (4, Table(&conv_opts))],
                    &[(0, Int(2)), (1, ints(&[4, 5])), (2, ints(&[6]))],
                    &[(0, Int(3)), (1, ints(&[6, 7])), (2, ints(&[8]))],
                    &[(0, Int(4)), (1, ints(&[8])), (2, ints(&[9]))],
                    &[(0, Int(5)), (1, ints(&[9, 10])), (2, ints(&[11]))],
                    &[(0, Int(6)), (1, ints(&[11, 12, 13])), (2, ints(&[14])), (4, Table(&fc_opts))],
                    &[(0, Int(7)), (1, ints(&[14])), (2, ints(&[15])), (4, Table(&softmax_opts))],
                ])),
            ]])),
            (4, Tables(vec![
                &[],
                &[(0, List(1, pads_data))],
                &[(0, List(1, conv_w))],
                &[(0, List(1, mul_c))],
                &[(0, List(1, add_c))],
                &[(0, List(1, mean_axes))],
                &[(0, List(1, fc_w))],
                &[(0, List(1, fc_b))],
            ])),
        ],
    );
    point(&mut b, 0, root);
    b[4..8].copy_from_slice(b"TFL3");

    let m = import(&b).unwrap();
    m.write(&dir).unwrap();
    let parsed = parse(&m.text, &dir).unwrap();
    assert_eq!(parsed.softmax, Some(1.0));
    let compiled = parsed.compile().unwrap();
    check(&compiled).unwrap();
    // Input: constant [10, 15] everywhere.
    // PAD+Conv(center, stride 2) -> [10, 15]
    // MUL*2 -> [20, 30]
    // ADD+[10,20] -> [30, 50]
    // QUANTIZE(0..127.5) -> real [30, 50] (q=[60, 100])
    // MEAN -> real [30, 50] (q=[60, 100])
    // FC(scale_in=0.5, scale_w=1, bias_raw=[-50,-60] => real bias=[-25,-30]):
    //   out0 = 30 - 25 = 5.0 (in RELU6 [0..6] -> byte round(5/6*255) = 213)
    //   out1 = 50 - 30 = 20.0 (clipped by RELU6 to 6.0 -> byte 255)
    let input: Vec<u8> = (0..16).flat_map(|_| [10u8, 15u8]).collect();
    let out = run(&parsed.graph, &[input], Rounding::default()).unwrap();
    assert_eq!(out.len(), 2);
    assert!(out[0].abs_diff(213) <= 2, "out={out:?}");
    assert_eq!(out[1], 255, "out={out:?}");
}

/// Standalone `Op::Select` and `Concat + Select` fusion into a single gather 1x1 Conv.
#[test]
fn select_and_concat_select_fusion() {
    let conv = |in_c: u32, out_c: u32, v: u8| Op::Conv {
        channels: out_c,
        weights: weights(in_c * out_c, out_c, v),
        out: UNIT,
    };
    let at = |op, from: &[usize]| Layer {
        from: from.to_vec(),
        ..layer(op, (1, 1), (1, 1), Padding::Valid)
    };
    // Two branches (3ch + 5ch = 8ch) -> Concat -> Select (reorder & slice to 4ch).
    let g = Graph {
        inputs: vec![Input { size: (4, 4, 4), range: UNIT }],
        layers: vec![
            at(conv(4, 3, 1), &[0]),
            at(conv(4, 5, 2), &[0]),
            at(Op::Concat, &[1, 2]),
            at(Op::Select { channels: vec![7, 0, 4, 2] }, &[3]),
        ],
    };
    let l = npuc::lower(&g).unwrap();
    // Concat + Select must fuse into ONE gather step (total 3 steps: conv0, conv1, fused gather).
    assert_eq!(l.steps.len(), 3, "expected Concat+Select fusion to 3 steps, got {}", l.steps.len());
    let c = compile(&g).unwrap();
    check(&c).unwrap();
    assert_eq!(c.output, (4, 4, 4));
    let input = vec![10u8; 4 * 4 * 4]; // sum across 4 inputs = 40 -> branch0=40, branch1=80
    let out = run(&g, &[input], Rounding::default()).unwrap();
    assert_eq!(&out[..4], &[80, 40, 80, 40]);

    // Standalone Select via text format.
    let txt = "input name=x size=2,2,4 range=0,255\nselect name=y from=x channels=3,1,0\n";
    let parsed = parse(txt, Path::new(".")).unwrap();
    let c2 = parsed.compile().unwrap();
    check(&c2).unwrap();
    let inp: Vec<u8> = (0..16).map(|i| i as u8).collect();
    let out2 = run(&parsed.graph, &[inp], Rounding::default()).unwrap();
    assert_eq!(out2, vec![3, 1, 0, 7, 5, 4, 11, 9, 8, 15, 13, 12]);
}

/// Per-channel quantization for CONV_2D, DEPTHWISE_CONV_2D (both zero-inclusive and zero-exclusive
/// output ranges), FULLY_CONNECTED, dead zero-scale channels, multi-bucket (>4 scales),
/// asymmetric i8 PAD fusion, and trailing QUANTIZE after SOFTMAX.
#[test]
fn per_channel_conv_depthwise_fc_edge_cases() {
    use Value::{Byte, Int, List, Table, Tables};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pc_edge");
    std::fs::create_dir_all(&dir).unwrap();

    let pc_quant = |scales: &[f32], zeros: &[i64], dim: i32| {
        let s = scales.iter().flat_map(|x| x.to_le_bytes()).collect();
        let z = zeros.iter().flat_map(|x| x.to_le_bytes()).collect();
        vec![(2, List(4, s)), (3, List(8, z)), (6, Int(dim))]
    };
    let q1 = |scale: f32, zero: i64| pc_quant(&[scale], &[zero], 0);

    // 1) Exact 4-channel CONV_2D with 3 distinct scales + 1 dead zero-scale channel + negative/zero/pos bias
    //    + asymmetric i8 PAD (zp=-10 -> u8 118) -> VALID 3x3 CONV_2D -> per-channel DEPTHWISE (dim=3)
    //    -> per-channel FC (dim=0) -> SOFTMAX -> trailing QUANTIZE (int8 -> uint8).
    let q_in_u8 = q1(1.0, 118); // u8 range -118..137 (real 0 at 118)
    let q_in_i8 = q1(1.0, -10); // i8 equivalent (-10 + 128 = 118)
    let q_conv_w = pc_quant(&[0.5, 1.0, 2.0, 0.0], &[0, 0, 0, 0], 0);
    let q_mid = q1(1.0, 0); // i8 zero=0 -> u8 128, range -128..127
    let q_dw_w = pc_quant(&[0.5, 1.5, 0.25, 1.0], &[0, 0, 0, 0], 3);
    let q_fc_w = pc_quant(&[0.5, 2.0], &[0, 0], 0);
    let q_sm_i8 = q1(1.0 / 256.0, -128);
    let q_sm_u8 = q1(1.0 / 256.0, 0);

    let pads_data: Vec<u8> = [0i32, 0, 1, 1, 1, 1, 0, 0].iter().flat_map(|x| x.to_le_bytes()).collect();
    // Conv 3x3, in=1, out=4, center weight [2, 3, 4, 5] (ch3 has scale 0 -> 0 output!)
    let mut conv_w = vec![0u8; 4 * 3 * 3 * 1];
    conv_w[0 * 9 + 4] = 2u8;
    conv_w[1 * 9 + 4] = 3u8;
    conv_w[2 * 9 + 4] = 4u8;
    conv_w[3 * 9 + 4] = 5u8;
    // Biases in raw units of (1.0 * scale[c]): real biases = [10*0.5=5, -4*1=-4, 0, 0]
    let conv_b: Vec<u8> = [10i32, -4, 0, 0].iter().flat_map(|x| x.to_le_bytes()).collect();
    // Depthwise 1x1, 4ch, weights [2, 2, 4, 1], biases [0, 0, 20, 0] (real [0,0,5,0])
    let dw_w = vec![2u8, 2, 4, 1];
    let dw_b: Vec<u8> = [0i32, 0, 20, 0].iter().flat_map(|x| x.to_le_bytes()).collect();
    // FC: 2x2x4=16 inputs -> 2 outputs; out0 reads pixel0 ch0..3 with w=1; out1 reads pixel0 ch0..3 with w=1
    let mut fc_w = vec![0u8; 2 * 16];
    fc_w[0..4].copy_from_slice(&[1, 1, 1, 1]);
    fc_w[16..20].copy_from_slice(&[1, 1, 1, 1]);
    let fc_b: Vec<u8> = [0i32, -10].iter().flat_map(|x| x.to_le_bytes()).collect();

    let conv_opts = [(0, Byte(1)), (1, Int(1)), (2, Int(1)), (3, Byte(0))];
    let dw_opts = [(0, Byte(1)), (1, Int(1)), (2, Int(1)), (3, Int(1)), (4, Byte(0))];
    let sm_opts = [(0, Int(0x3f80_0000))];

    let mut b = vec![0; 8];
    let root = table(
        &mut b,
        &[
            (0, Int(3)),
            (1, Tables(vec![
                &[(0, Byte(114)), (3, Int(114))], // 0: QUANTIZE
                &[(0, Byte(34)), (3, Int(34))],   // 1: PAD
                &[(0, Byte(3)), (3, Int(3))],     // 2: CONV_2D
                &[(0, Byte(4)), (3, Int(4))],     // 3: DEPTHWISE_CONV_2D
                &[(0, Byte(22)), (3, Int(22))],   // 4: RESHAPE
                &[(0, Byte(9)), (3, Int(9))],     // 5: FULLY_CONNECTED
                &[(0, Byte(25)), (3, Int(25))],   // 6: SOFTMAX
            ])),
            (2, Tables(vec![&[
                (0, Tables(vec![
                    &[(0, ints(&[1, 2, 2, 1])), (1, Byte(3)), (4, Table(&q_in_u8))],              // 0: in u8
                    &[(0, ints(&[1, 2, 2, 1])), (1, Byte(9)), (4, Table(&q_in_i8))],              // 1: in i8
                    &[(0, ints(&[4, 2])), (1, Byte(2)), (2, Int(1))],                             // 2: pads
                    &[(0, ints(&[1, 4, 4, 1])), (1, Byte(9)), (4, Table(&q_in_i8))],              // 3: padded
                    &[(0, ints(&[4, 3, 3, 1])), (1, Byte(9)), (2, Int(2)), (4, Table(&q_conv_w))],// 4: conv_w
                    &[(0, ints(&[4])), (1, Byte(2)), (2, Int(3))],                                // 5: conv_b
                    &[(0, ints(&[1, 2, 2, 4])), (1, Byte(9)), (4, Table(&q_mid))],                // 6: conv_out
                    &[(0, ints(&[1, 1, 1, 4])), (1, Byte(9)), (2, Int(4)), (4, Table(&q_dw_w))],  // 7: dw_w
                    &[(0, ints(&[4])), (1, Byte(2)), (2, Int(5))],                                // 8: dw_b
                    &[(0, ints(&[1, 2, 2, 4])), (1, Byte(9)), (4, Table(&q_mid))],                // 9: dw_out
                    &[(0, ints(&[1, 16])), (1, Byte(9)), (4, Table(&q_mid))],                     // 10: flat
                    &[(0, ints(&[2, 16])), (1, Byte(9)), (2, Int(6)), (4, Table(&q_fc_w))],       // 11: fc_w
                    &[(0, ints(&[2])), (1, Byte(2)), (2, Int(7))],                                // 12: fc_b
                    &[(0, ints(&[1, 2])), (1, Byte(9)), (4, Table(&q_mid))],                      // 13: fc_out
                    &[(0, ints(&[1, 2])), (1, Byte(9)), (4, Table(&q_sm_i8))],                    // 14: sm_i8
                    &[(0, ints(&[1, 2])), (1, Byte(3)), (4, Table(&q_sm_u8))],                    // 15: sm_u8
                ])),
                (1, ints(&[0])),
                (2, ints(&[15])),
                (3, Tables(vec![
                    &[(0, Int(0)), (1, ints(&[0])), (2, ints(&[1]))],
                    &[(0, Int(1)), (1, ints(&[1, 2])), (2, ints(&[3]))],
                    &[(0, Int(2)), (1, ints(&[3, 4, 5])), (2, ints(&[6])), (4, Table(&conv_opts))],
                    &[(0, Int(3)), (1, ints(&[6, 7, 8])), (2, ints(&[9])), (4, Table(&dw_opts))],
                    &[(0, Int(4)), (1, ints(&[9])), (2, ints(&[10]))],
                    &[(0, Int(5)), (1, ints(&[10, 11, 12])), (2, ints(&[13]))],
                    &[(0, Int(6)), (1, ints(&[13])), (2, ints(&[14])), (4, Table(&sm_opts))],
                    &[(0, Int(0)), (1, ints(&[14])), (2, ints(&[15]))],
                ])),
            ]])),
            (4, Tables(vec![
                &[],
                &[(0, List(1, pads_data))],
                &[(0, List(1, conv_w))],
                &[(0, List(1, conv_b))],
                &[(0, List(1, dw_w))],
                &[(0, List(1, dw_b))],
                &[(0, List(1, fc_w))],
                &[(0, List(1, fc_b))],
            ])),
        ],
    );
    point(&mut b, 0, root);
    b[4..8].copy_from_slice(b"TFL3");

    let m = import(&b).unwrap();
    m.write(&dir).unwrap();
    let parsed = parse(&m.text, &dir).unwrap();
    assert_eq!(parsed.softmax, Some(1.0));
    let compiled = parsed.compile().unwrap();
    check(&compiled).unwrap();
    // Input pixel = 122 (real = 122 - 118 = +4.0):
    //   conv: ch0 = 4*2*0.5 + 5 = 9.0, ch1 = 4*3*1.0 - 4 = 8.0, ch2 = 4*4*2.0 = 32.0, ch3 = 0.0
    //   dw:   ch0 = 9*2*0.5 = 9.0, ch1 = 8*2*1.5 = 24.0, ch2 = 32*4*0.25 + 5 = 37.0, ch3 = 0.0
    //   sum of dw ch0..3 = 9 + 24 + 37 + 0 = 70.0
    //   fc:   out0 = 70 * 0.5 = 35.0 (-> u8 128 + 35 = 163)
    //         out1 = 70 * 2.0 - 20.0 = 120.0 (-> u8 128 + 120 = 248)
    let out = run(&parsed.graph, &[vec![122u8; 4]], Rounding::default()).unwrap();
    assert_eq!(out, vec![163, 248]);

    // 2) Multi-bucket (>4 distinct scales, 100x range) CONV_2D + zero-exclusive DEPTHWISE_CONV_2D fallback.
    let dir2 = dir.join("multi");
    std::fs::create_dir_all(&dir2).unwrap();
    let scales8 = [0.005f32, 0.01, 0.02, 0.04, 0.08, 0.16, 0.32, 0.50];
    let q_w8 = pc_quant(&scales8, &[0; 8], 0);
    let q_dw8 = pc_quant(&scales8, &[0; 8], 3);
    let q_x = q1(1.0, 0);
    let q_y = q1(1.0, 0); // u8 0..255
    let q_dw_no0 = q1(1.0, 0);
    // 8ch 1x1 conv with weight w[c] = round(10.0 / scales8[c]) clamped <= 100 so real weight = scales8[c] * w[c]
    let w8: Vec<u8> = scales8.iter().map(|&s| ((10.0 / s).round().min(100.0) as i8) as u8).collect();
    let dw8: Vec<u8> = scales8.iter().map(|&s| ((2.0 / s).round().min(100.0) as i8) as u8).collect();
    let mut b2 = vec![0; 8];
    let root2 = table(
        &mut b2,
        &[
            (0, Int(3)),
            (1, Tables(vec![&[(0, Byte(3)), (3, Int(3))], &[(0, Byte(4)), (3, Int(4))]])),
            (2, Tables(vec![&[
                (0, Tables(vec![
                    &[(0, ints(&[1, 2, 2, 1])), (1, Byte(3)), (4, Table(&q_x))],
                    &[(0, ints(&[8, 1, 1, 1])), (1, Byte(9)), (2, Int(1)), (4, Table(&q_w8))],
                    &[(0, ints(&[1, 2, 2, 8])), (1, Byte(3)), (4, Table(&q_y))],
                    &[(0, ints(&[1, 1, 1, 8])), (1, Byte(9)), (2, Int(2)), (4, Table(&q_dw8))],
                    &[(0, ints(&[1, 2, 2, 8])), (1, Byte(3)), (4, Table(&q_dw_no0))],
                ])),
                (1, ints(&[0])),
                (2, ints(&[4])),
                (3, Tables(vec![
                    &[(0, Int(0)), (1, ints(&[0, 1])), (2, ints(&[2])), (4, Table(&conv_opts))],
                    &[(0, Int(1)), (1, ints(&[2, 3])), (2, ints(&[4])), (4, Table(&dw_opts))],
                ])),
            ]])),
            (4, Tables(vec![&[], &[(0, List(1, w8))], &[(0, List(1, dw8))]])),
        ],
    );
    point(&mut b2, 0, root2);
    b2[4..8].copy_from_slice(b"TFL3");
    let m2 = import(&b2).unwrap();
    m2.write(&dir2).unwrap();
    let p2 = parse(&m2.text, &dir2).unwrap();
    let c2 = p2.compile().unwrap();
    check(&c2).unwrap();
    // Input = 2 -> conv real = 2 * min(10, 100*s), dw real = conv * min(2, 100*s)
    let out2 = run(&p2.graph, &[vec![2u8; 4]], Rounding::default()).unwrap();
    for (c, &s) in scales8.iter().enumerate() {
        let wc = (10.0 / s).round().min(100.0) * s;
        let dc = (2.0 / s).round().min(100.0) * s;
        let expected = (2.0 * wc * dc).round().clamp(0.0, 255.0) as u8;
        assert!(out2[c].abs_diff(expected) <= 2, "ch {c}: got {}, expected {expected}", out2[c]);
    }
}

/// Wave 2 exact ops: dynamic SUB, constant SUB(x,c)/SUB(c,x), dilated CONV/DEPTHWISE,
/// grouped CONV, depth_multiplier>1 DEPTHWISE, SPLIT, SLICE, and STRIDED_SLICE.
#[test]
fn tflite_wave2_ops_exact() {
    use Value::{Byte, Int, List, Table, Tables};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave2_exact");
    std::fs::create_dir_all(&dir).unwrap();

    let quant = |scale: f32, zero: i64| {
        [(2, List(4, scale.to_le_bytes().to_vec())), (3, List(8, zero.to_le_bytes().to_vec()))]
    };
    let q_u8 = quant(1.0, 0);
    let q_signed = quant(1.0, 100); // range -100..155
    let q_c = quant(1.0, 0);

    // Graph:
    //   in [1,6,6,4] (u8, 0..255)
    //   -> SPLIT axis=3 into 2x [1,6,6,2]: a, b
    //   -> SUB dynamic (a - b) -> [1,6,6,2] (range -100..155)
    //   -> SUB const (x - [1,1,2] = [2, 3]) -> [1,6,6,2] (range -100..155)
    //   -> SUB const ([10, 20] - x) -> [1,6,6,2] (range -100..155)
    //   -> Dilated DEPTHWISE 2x2 dilation=(2,2) VALID -> [1,4,4,2] (depth_multiplier=2 -> [1,4,4,4]!)
    //   -> Grouped CONV 1x1 groups=2 -> [1,4,4,4]
    //   -> STRIDED_SLICE spatial stride 2,2 + channel 0..2 -> [1,2,2,2]
    let axis3: Vec<u8> = 3i32.to_le_bytes().to_vec();
    let sub_c1 = vec![2u8, 3u8];
    let sub_c2 = vec![10u8, 20u8];
    // Depthwise 2x2, depth_mult=2 (in=2, out=4), weights [1,2,2,4]: all 1 for (0,0) and (1,1), 0 elsewhere
    let mut dw_w = vec![0u8; 4 * 4];
    for c in 0..4 {
        dw_w[0 * 4 + c] = 1; // (0,0)
        dw_w[3 * 4 + c] = 1; // (1,1) -> at dilation (2,2), samples (y,x) and (y+2,x+2)
    }
    // Grouped Conv 1x1, in=4 (in_g=2), out=4 (o_g=2), groups=2: identity inside each group
    let grp_w: Vec<u8> = vec![
        1, 0, // out0 = in0
        0, 1, // out1 = in1
        1, 0, // out2 = in2
        0, 1, // out3 = in3
    ];
    let ss_begin: Vec<u8> = [0i32, 0, 0, 0].iter().flat_map(|x| x.to_le_bytes()).collect();
    let ss_end: Vec<u8> = [1i32, 4, 4, 2].iter().flat_map(|x| x.to_le_bytes()).collect();
    let ss_strides: Vec<u8> = [1i32, 2, 2, 1].iter().flat_map(|x| x.to_le_bytes()).collect();

    let dw_opts = [(0, Byte(1)), (1, Int(1)), (2, Int(1)), (3, Int(2)), (4, Byte(0)), (5, Int(2)), (6, Int(2))];
    let conv_opts = [(0, Byte(1)), (1, Int(1)), (2, Int(1)), (3, Byte(0))];

    let mut b = vec![0; 8];
    let root = table(
        &mut b,
        &[
            (0, Int(3)),
            (1, Tables(vec![
                &[(0, Byte(49)), (3, Int(49))], // 0: SPLIT
                &[(0, Byte(41)), (3, Int(41))], // 1: SUB
                &[(0, Byte(4)), (3, Int(4))],   // 2: DEPTHWISE_CONV_2D
                &[(0, Byte(3)), (3, Int(3))],   // 3: CONV_2D
                &[(0, Byte(45)), (3, Int(45))], // 4: STRIDED_SLICE
            ])),
            (2, Tables(vec![&[
                (0, Tables(vec![
                    &[(0, ints(&[1, 6, 6, 4])), (1, Byte(3)), (4, Table(&q_u8))],              // 0: in
                    &[(0, ints(&[])), (1, Byte(2)), (2, Int(1))],                              // 1: axis=3
                    &[(0, ints(&[1, 6, 6, 2])), (1, Byte(3)), (4, Table(&q_u8))],              // 2: split0
                    &[(0, ints(&[1, 6, 6, 2])), (1, Byte(3)), (4, Table(&q_u8))],              // 3: split1
                    &[(0, ints(&[1, 6, 6, 2])), (1, Byte(3)), (4, Table(&q_signed))],          // 4: dyn_sub
                    &[(0, ints(&[1, 1, 2])), (1, Byte(3)), (2, Int(2)), (4, Table(&q_c))],     // 5: sub_c1
                    &[(0, ints(&[1, 6, 6, 2])), (1, Byte(3)), (4, Table(&q_signed))],          // 6: x - c1
                    &[(0, ints(&[2])), (1, Byte(3)), (2, Int(3)), (4, Table(&q_c))],           // 7: sub_c2
                    &[(0, ints(&[1, 6, 6, 2])), (1, Byte(3)), (4, Table(&q_signed))],          // 8: c2 - x
                    &[(0, ints(&[1, 2, 2, 4])), (1, Byte(3)), (2, Int(4)), (4, Table(&q_u8))], // 9: dw_w
                    &[(0, ints(&[1, 4, 4, 4])), (1, Byte(3)), (4, Table(&q_signed))],          // 10: dw_out
                    &[(0, ints(&[4, 1, 1, 2])), (1, Byte(3)), (2, Int(5)), (4, Table(&q_u8))], // 11: grp_w
                    &[(0, ints(&[1, 4, 4, 4])), (1, Byte(3)), (4, Table(&q_signed))],          // 12: grp_out
                    &[(0, ints(&[4])), (1, Byte(2)), (2, Int(6))],                             // 13: ss_begin
                    &[(0, ints(&[4])), (1, Byte(2)), (2, Int(7))],                             // 14: ss_end
                    &[(0, ints(&[4])), (1, Byte(2)), (2, Int(8))],                             // 15: ss_strides
                    &[(0, ints(&[1, 2, 2, 2])), (1, Byte(3)), (4, Table(&q_signed))],          // 16: out
                ])),
                (1, ints(&[0])),
                (2, ints(&[16])),
                (3, Tables(vec![
                    &[(0, Int(0)), (1, ints(&[1, 0])), (2, ints(&[2, 3]))],
                    &[(0, Int(1)), (1, ints(&[2, 3])), (2, ints(&[4]))],
                    &[(0, Int(1)), (1, ints(&[4, 5])), (2, ints(&[6]))],
                    &[(0, Int(1)), (1, ints(&[7, 6])), (2, ints(&[8]))],
                    &[(0, Int(2)), (1, ints(&[8, 9])), (2, ints(&[10])), (4, Table(&dw_opts))],
                    &[(0, Int(3)), (1, ints(&[10, 11])), (2, ints(&[12])), (4, Table(&conv_opts))],
                    &[(0, Int(4)), (1, ints(&[12, 13, 14, 15])), (2, ints(&[16]))],
                ])),
            ]])),
            (4, Tables(vec![
                &[],
                &[(0, List(1, axis3))],
                &[(0, List(1, sub_c1))],
                &[(0, List(1, sub_c2))],
                &[(0, List(1, dw_w))],
                &[(0, List(1, grp_w))],
                &[(0, List(1, ss_begin))],
                &[(0, List(1, ss_end))],
                &[(0, List(1, ss_strides))],
            ])),
        ],
    );
    point(&mut b, 0, root);
    b[4..8].copy_from_slice(b"TFL3");

    let m = import(&b).unwrap();
    m.write(&dir).unwrap();
    let parsed = parse(&m.text, &dir).unwrap();
    let compiled = parsed.compile().unwrap();
    check(&compiled).unwrap();
    // Constant pixel [20, 30, 15, 22]:
    //   split: a=[20,30], b=[15,22]
    //   a - b = [5, 8]
    //   - [2, 3] = [3, 5]
    //   [10, 20] - x = [7, 15]
    //   dilated dw 2x2 (1+1=2x): in0 -> ch0,ch1 = 14,14; in1 -> ch2,ch3 = 30,30
    //   grouped conv identity: [14, 14, 30, 30]
    //   strided slice ch 0..2: [14, 14] -> byte 100 + 14 = 114
    let input: Vec<u8> = (0..36).flat_map(|_| [20u8, 30, 15, 22]).collect();
    let out = run(&parsed.graph, &[input], Rounding::default()).unwrap();
    assert_eq!(out, vec![114u8; 8]);
}

/// Non-linear activations: LEAKY_RELU, PRELU, LOGISTIC, TANH, HARD_SWISH.
#[test]
fn tflite_wave2_activations() {
    use Value::{Byte, Int, List, Table, Tables};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave2_acts");
    std::fs::create_dir_all(&dir).unwrap();

    let quant = |scale: f32, zero: i64| {
        [(2, List(4, scale.to_le_bytes().to_vec())), (3, List(8, zero.to_le_bytes().to_vec()))]
    };
    let run_act = |name: &str, code: i32, opts: &[(usize, Value)], in_q: (f32, i64), out_q: (f32, i64), extra_c: Option<(Vec<u8>, (f32, i64))>| -> Vec<f64> {
        let qi = quant(in_q.0, in_q.1);
        let qo = quant(out_q.0, out_q.1);
        let qc = extra_c.as_ref().map(|(_, q)| quant(q.0, q.1));
        let mut b = vec![0; 8];
        let root = if let Some((ref cdata, _)) = extra_c {
            let qc_ref = qc.as_ref().unwrap();
            table(
                &mut b,
                &[
                    (0, Int(3)),
                    (1, Tables(vec![&[(0, Byte(code as u8)), (3, Int(code))]])),
                    (2, Tables(vec![&[
                        (0, Tables(vec![
                            &[(0, ints(&[1, 1, 17, 2])), (1, Byte(3)), (4, Table(&qi))],
                            &[(0, ints(&[2])), (1, Byte(3)), (2, Int(1)), (4, Table(qc_ref))],
                            &[(0, ints(&[1, 1, 17, 2])), (1, Byte(3)), (4, Table(&qo))],
                        ])),
                        (1, ints(&[0])),
                        (2, ints(&[2])),
                        (3, Tables(vec![&[(0, Int(0)), (1, ints(&[0, 1])), (2, ints(&[2])), (4, Table(opts))]])),
                    ]])),
                    (4, Tables(vec![&[], &[(0, List(1, cdata.clone()))]])),
                ],
            )
        } else {
            table(
                &mut b,
                &[
                    (0, Int(3)),
                    (1, Tables(vec![&[(0, Byte(code as u8)), (3, Int(code))]])),
                    (2, Tables(vec![&[
                        (0, Tables(vec![
                            &[(0, ints(&[1, 1, 17, 2])), (1, Byte(3)), (4, Table(&qi))],
                            &[(0, ints(&[1, 1, 17, 2])), (1, Byte(3)), (4, Table(&qo))],
                        ])),
                        (1, ints(&[0])),
                        (2, ints(&[1])),
                        (3, Tables(vec![&[(0, Int(0)), (1, ints(&[0])), (2, ints(&[1])), (4, Table(opts))]])),
                    ]])),
                    (4, Tables(vec![&[]])),
                ],
            )
        };
        point(&mut b, 0, root);
        b[4..8].copy_from_slice(b"TFL3");
        let sub = dir.join(name);
        std::fs::create_dir_all(&sub).unwrap();
        let m = import(&b).unwrap();
        m.write(&sub).unwrap();
        let parsed = parse(&m.text, &sub).unwrap();
        let compiled = parsed.compile().unwrap();
        check(&compiled).unwrap();
        // 17 points linearly spanning [-6.0, +6.0] (steps of 0.75)
        let mut inp = Vec::with_capacity(34);
        for i in 0..17 {
            let x = -6.0 + 0.75 * i as f64;
            let q = ((x / f64::from(in_q.0)).round() as i64 + in_q.1).clamp(0, 255) as u8;
            inp.push(q);
            inp.push(q);
        }
        let out = run(&parsed.graph, &[inp], Rounding::default()).unwrap();
        out.iter().map(|&v| (i64::from(v) - out_q.1) as f64 * f64::from(out_q.0)).collect()
    };

    let in_q = (12.0 / 255.0, 128);
    let xs: Vec<f64> = (0..17).map(|i| {
        let x = -6.0 + 0.75 * i as f64;
        let q = ((x / f64::from(in_q.0)).round() as i64 + in_q.1).clamp(0, 255);
        (q - in_q.1) as f64 * f64::from(in_q.0)
    }).collect();

    // LEAKY_RELU (alpha = 0.2)
    let lr = run_act("leaky", 98, &[(0, Int(0.2f32.to_bits() as i32))], in_q, (10.0 / 255.0, 64), None);
    for (i, &x) in xs.iter().enumerate() {
        let exp = if x >= 0.0 { x } else { 0.2 * x };
        assert!((lr[2 * i] - exp).abs() <= 0.06, "leaky x={x}: got {}, exp {exp}", lr[2 * i]);
    }

    // PRELU (alpha = [0.1, 0.25])
    let pr = run_act("prelu", 54, &[], in_q, (10.0 / 255.0, 64), Some((vec![10, 25], (0.01, 0))));
    for (i, &x) in xs.iter().enumerate() {
        let exp0 = if x >= 0.0 { x } else { 0.10 * x };
        let exp1 = if x >= 0.0 { x } else { 0.25 * x };
        assert!((pr[2 * i] - exp0).abs() <= 0.08, "prelu0 x={x}: got {}, exp {exp0}", pr[2 * i]);
        assert!((pr[2 * i + 1] - exp1).abs() <= 0.08, "prelu1 x={x}: got {}, exp {exp1}", pr[2 * i + 1]);
    }

    // LOGISTIC (Sigmoid)
    let sg = run_act("sigmoid", 14, &[], in_q, (1.0 / 255.0, 0), None);
    for (i, &x) in xs.iter().enumerate() {
        let exp = 1.0 / (1.0 + (-x).exp());
        assert!((sg[2 * i] - exp).abs() <= 0.02, "sigmoid x={x}: got {}, exp {exp}", sg[2 * i]);
    }

    // TANH
    let th = run_act("tanh", 28, &[], in_q, (2.0 / 255.0, 128), None);
    for (i, &x) in xs.iter().enumerate() {
        let exp = x.tanh();
        assert!((th[2 * i] - exp).abs() <= 0.035, "tanh x={x}: got {}, exp {exp}", th[2 * i]);
    }

    // HARD_SWISH
    let hs = run_act("hswish", 117, &[], in_q, (7.0 / 255.0, 20), None);
    for (i, &x) in xs.iter().enumerate() {
        let exp = if x <= -3.0 { 0.0 } else if x >= 3.0 { x } else { x * (x + 3.0) / 6.0 };
        let tol = if (-3.0..=3.0).contains(&x) { 0.08 } else { 0.05 };
        assert!((hs[2 * i] - exp).abs() <= tol, "hswish x={x}: got {}, exp {exp}", hs[2 * i]);
    }
}

/// Regression: residual Add where one operand has extra tiled rows and the second sits at the end
/// of the intermediate buffer, plus 1x1 Copy at 40 (1280ch) and 64 (2048ch) depth groups.
#[test]
fn add_mismatched_room_and_copy_64_groups() {
    for ch in [1280u32, 2048] {
        let g = Graph::chain(
            (1, 1, ch),
            Range { min: 0.0, max: 6.0 },
            vec![layer(Op::Copy { out: Some(Range { min: 0.0, max: 3.0 }) }, (1, 1), (1, 1), Padding::Valid)],
        );
        let c = compile(&g).unwrap();
        check(&c).unwrap();
        let inp: Vec<u8> = (0..ch as usize).map(|i| (i % 100) as u8).collect();
        let out = run(&g, &[inp.clone()], Rounding::default()).unwrap();
        assert_eq!(out[10], 20);
    }

    // Two consecutive 28x28x512 residual blocks where Conv tiles extra rows while Add does not.
    let conv1 = |d: u32, o: u32| Op::Conv {
        channels: o,
        weights: weights(d * o, o, 1),
        out: UNIT,
    };
    let at = |op, from: &[usize]| Layer {
        from: from.to_vec(),
        ..layer(op, (1, 1), (1, 1), Padding::Valid)
    };
    let g = Graph {
        inputs: vec![Input { size: (28, 28, 512), range: UNIT }],
        layers: vec![
            at(conv1(512, 128), &[0]),
            at(conv1(128, 512), &[1]),
            at(Op::Add { out: UNIT }, &[2, 0]),
            at(conv1(512, 128), &[3]),
            at(conv1(128, 512), &[4]),
            at(Op::Add { out: UNIT }, &[5, 3]),
        ],
    };
    let c = compile(&g).unwrap();
    check(&c).unwrap();
}

/// Regression: Add output ring tag `t = nout * a / 4` must be an exact integer.
/// On 56x56x5 (15680 slots), `a = 254` with `nout = 3` gives `762 / 4` (truncated to 190) and
/// corrupts output from slot 760 onward on real NPU230 hardware.
#[test]
fn add_nout_times_a_multiple_of_4() {
    let g = Graph {
        inputs: vec![
            Input { size: (56, 56, 144), range: UNIT },
            Input { size: (56, 56, 144), range: UNIT },
        ],
        layers: vec![Layer {
            from: vec![0, 1],
            ..layer(Op::Add { out: UNIT }, (1, 1), (1, 1), Padding::Valid)
        }],
    };
    let c = compile(&g).unwrap();
    check(&c).unwrap();
    let add_plan = c.plans.iter().find(|p| p.add.is_some()).expect("add plan");
    let a = add_plan.add.unwrap().a;
    assert_eq!((add_plan.nout * a) % 4, 0, "nout={} a={}", add_plan.nout, a);

    // Explicitly verify check_add refuses odd nout with a % 4 == 2.
    let bad_text = "input name=a size=56,56,144 range=0,1\ninput name=b size=56,56,144 range=0,1\nadd from=a,b out_range=0,1 plan=add,254,2,2,3,1,1\n";
    let parsed = parse(bad_text, Path::new(".")).unwrap();
    assert!(parsed.compile().is_err());
}
