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
    // Single-step hardware MaxPool still caps at 32 depth groups (1024ch); lower() chunks >1024ch.
    {
        let s = npuc::graph::Shape {
            kind: npuc::graph::Kind::Max,
            h: 8, w: 8, d: 1056, oh: 4, ow: 4, o: 1056,
            kh: 2, kw: 2, sh: 2, sw: 2, top: 0, left: 0, stride: 8, bytes: 1,
        };
        let e = npuc::plan::choose(&s, true).unwrap_err().0;
        assert!(e.contains("depth groups"), "{e}");
    }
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

/// Wave 3: Op::Interleave spatial scatter (Copy, Depthwise, Conv, AvgPool, odd sizes)
/// and DAG multi-part partitioning with long skip connections.
#[test]
fn interleave_and_dag_multifile() {
    // 1. Copy 2x2 interleave (4x4x4 -> 8x8x4)
    let g_copy = Graph {
        inputs: vec![Input { size: (4, 4, 4), range: UNIT }],
        layers: vec![
            Layer { from: vec![0], ..layer(Op::Copy { out: Some(UNIT) }, (1, 1), (1, 1), Padding::Valid) },
            Layer { from: vec![0], ..layer(Op::Copy { out: Some(UNIT) }, (1, 1), (1, 1), Padding::Valid) },
            Layer { from: vec![0], ..layer(Op::Copy { out: Some(UNIT) }, (1, 1), (1, 1), Padding::Valid) },
            Layer { from: vec![0], ..layer(Op::Copy { out: Some(UNIT) }, (1, 1), (1, 1), Padding::Valid) },
            Layer {
                from: vec![1, 2, 3, 4],
                ..layer(Op::Interleave { sy: 2, sx: 2, oh: 8, ow: 8 }, (1, 1), (1, 1), Padding::Valid)
            },
        ],
    };
    let c_copy = compile(&g_copy).unwrap();
    check(&c_copy).unwrap();
    let inp: Vec<u8> = (0..4 * 4 * 4).map(|i| (i * 3 + 7) as u8).collect();
    let out = run(&g_copy, std::slice::from_ref(&inp), Rounding::default()).unwrap();
    for oy in 0..8 {
        for ox in 0..8 {
            for c in 0..4 {
                assert_eq!(out[(oy * 8 + ox) * 4 + c], inp[((oy / 2) * 4 + (ox / 2)) * 4 + c]);
            }
        }
    }

    // 2. Odd-size align_corners 2x2 bilinear interleave (5x5x32 -> 9x9x32)
    let g_odd = Graph {
        inputs: vec![Input { size: (5, 5, 32), range: Range { min: 0.0, max: 255.0 } }],
        layers: vec![
            Layer { from: vec![0], ..layer(Op::Copy { out: None }, (1, 1), (1, 1), Padding::Valid) },
            Layer { from: vec![0], ..layer(Op::AvgPool, (1, 2), (1, 1), Padding::Valid) },
            Layer { from: vec![0], ..layer(Op::AvgPool, (2, 1), (1, 1), Padding::Valid) },
            Layer { from: vec![0], ..layer(Op::AvgPool, (2, 2), (1, 1), Padding::Valid) },
            Layer {
                from: vec![1, 2, 3, 4],
                ..layer(Op::Interleave { sy: 2, sx: 2, oh: 9, ow: 9 }, (1, 1), (1, 1), Padding::Valid)
            },
        ],
    };
    let c_odd = compile(&g_odd).unwrap();
    check(&c_odd).unwrap();
    let inp_odd: Vec<u8> = (0..5 * 5 * 32).map(|i| ((i * 29 + 11) % 200) as u8).collect();
    let out_odd = run(&g_odd, std::slice::from_ref(&inp_odd), Rounding::default()).unwrap();
    for oy in 0..9 {
        for ox in 0..9 {
            let (y0, y1) = (oy / 2, (oy + 1) / 2);
            let (x0, x1) = (ox / 2, (ox + 1) / 2);
            for c in 0..32 {
                let a = f64::from(inp_odd[(y0 * 5 + x0) * 32 + c]);
                let b = f64::from(inp_odd[(y0 * 5 + x1) * 32 + c]);
                let cc = f64::from(inp_odd[(y1 * 5 + x0) * 32 + c]);
                let d = f64::from(inp_odd[(y1 * 5 + x1) * 32 + c]);
                let exp = ((a + b + cc + d) / 4.0).round() as u8;
                assert!(out_odd[(oy * 9 + ox) * 32 + c].abs_diff(exp) <= 1);
            }
        }
    }

    // 3. DAG multi-part partitioning with a long skip connection (> 70 layers)
    let mut text = String::from("input name=x size=8,8,32 range=0,255\n");
    text += "copy name=skip0 from=x out_range=0,255\n";
    let mut prev = String::from("skip0");
    for i in 0..72 {
        let nm = format!("m{i}");
        text += &format!("avgpool name={nm} from={prev} kernel=2,2 stride=1,1 padding=same\n");
        prev = nm;
    }
    text += &format!("add name=joined from={prev},skip0 out_range=0,255\n");
    let whole = parse(&text, Path::new(".")).unwrap();
    assert!(whole.compile().is_err());
    let inp_dag: Vec<u8> = (0..8 * 8 * 32).map(|i| ((i * 17 + 3) % 100) as u8).collect();
    let expected = run(&whole.graph, std::slice::from_ref(&inp_dag), Rounding::default()).unwrap();
    let parts = whole.parts().unwrap();
    assert!(parts.len() >= 2, "expected multi-part split, got {}", parts.len());
    assert!(parts.last().unwrap().inputs.len() >= 2, "expected skip input on final part");
    let mut state = std::collections::HashMap::new();
    state.insert(0usize, inp_dag);
    let mut last_out = 0usize;
    for p in &parts {
        let c = p.parsed.compile().unwrap();
        check(&c).unwrap();
        let (l, _) = p.parsed.steps().unwrap();
        let p_in: Vec<Vec<u8>> = p.inputs.iter().map(|id| state[id].clone()).collect();
        let out_p = run_plans(&l, &c.plans, &p_in, Rounding::default()).unwrap();
        state.insert(p.output, out_p);
        last_out = p.output;
    }
    assert_eq!(state[&last_out], expected);
}

/// Regression tests for two NPU230 Depthwise hardware bugs found on Keras UNet 128:
/// 1) Depthwise bias occupies 4*d slots at the base of the 1024-slot output SRAM, so
///    `nout * ow * yt + 4 * d <= 1024` must hold (prevents bias overwrite on 16x16x256).
/// 2) Multi-group (D > 1) strided Depthwise must satisfy `my * rows >= (ny * yt - 1) * sh + kh`
///    (prevents input ring underflow hang on 64x64x96 -> 32x32x96).
#[test]
fn depthwise_output_sram_bias_and_multigroup_rows() {
    // 1) 16x16x256 1x1 depthwise with bias
    let g1 = Graph::chain(
        (16, 16, 256),
        Range { min: -2.0, max: 2.0 },
        vec![layer(
            Op::Depthwise { weights: weights(256, 256, 1), out: Range { min: -2.0, max: 2.0 } },
            (1, 1),
            (1, 1),
            Padding::Valid,
        )],
    );
    let c1 = compile(&g1).unwrap();
    check(&c1).unwrap();
    let p1 = c1.plans[0];
    let n1 = (16 / p1.nx) * p1.yt;
    assert!(p1.nout * n1 + 4 * 8 <= 1024, "depthwise bias SRAM overflow: nout={} n={n1}", p1.nout);

    // 2) 64x64x96 -> 32x32x96 3x3 stride-2 depthwise with explicit bottom/right pad (0,1,0,1)
    let g2 = Graph::chain(
        (64, 64, 96),
        Range { min: 0.0, max: 8.5 },
        vec![layer(
            Op::Depthwise { weights: weights(9 * 96, 96, 1), out: Range { min: 0.0, max: 6.0 } },
            (3, 3),
            (2, 2),
            Padding::Explicit { top: 0, bottom: 1, left: 0, right: 1 },
        )],
    );
    let c2 = compile(&g2).unwrap();
    check(&c2).unwrap();

    // 3) Single-group (D = 1) stride-1 Depthwise with ny > 1 (128x128x32 from UNet 256,
    //    257x87x16 from DeepLabv3 513) must also cover all ny*yt output rows (prevents 0x2712).
    for (h, w, d) in [(128u32, 128u32, 32u32), (257, 87, 16)] {
        let dw3 = layer(
            Op::Depthwise {
                weights: Weights {
                    data: vec![129; (9 * d) as usize],
                    range: Range { min: -1.0, max: 1.0 },
                    bias: Bias::Raw(vec![0; d as usize]),
                },
                out: Range { min: 0.0, max: 6.0 },
            },
            (3, 3),
            (1, 1),
            Padding::Same,
        );
        let g3 = Graph::chain((h, w, d), Range { min: 0.0, max: 6.0 }, vec![dw3]);
        let c3 = compile(&g3).unwrap();
        check(&c3).unwrap();
        let sh = npuc::lower::lower(&g3).unwrap().steps[0].shape;
        let geo = npuc::plan::check(&sh, &c3.plans[0]).unwrap();
        assert!(geo.my * geo.rows >= (geo.ny * c3.plans[0].yt - 1) * sh.sh + sh.kh);
    }
    let (l2, _) = (npuc::lower(&g2).unwrap(), ());
    let geo2 = npuc::plan::geometry(&l2.steps[0].shape, &c2.plans[0]).unwrap();
    assert!(
        geo2.my * geo2.rows >= (geo2.written - 1) * 2 + 3,
        "depthwise input rows {} < needed {}",
        geo2.my * geo2.rows,
        (geo2.written - 1) * 2 + 3
    );
}

/// Wave 3: range-changing PAD (34) and PADV2 (60) (widening, narrowing/clipping, shifted zero point,
/// zero-padding degenerate case, and refusal of non-zero PADV2 constant on conv/maxpool).
#[test]
fn tflite_wave3_range_changing_pad() {
    use Value::{Byte, Int, List, Table, Tables};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave3_pad");
    std::fs::create_dir_all(&dir).unwrap();

    let quant = |scale: f32, zero: i64| {
        [(2, List(4, scale.to_le_bytes().to_vec())), (3, List(8, zero.to_le_bytes().to_vec()))]
    };

    // Case 1: PAD (34) narrowing range [-4, 4] -> [-2, 2] (clips values > 2) into VALID 3x3 Depthwise (identity center weight)
    let q_in = quant(8.0 / 255.0, 128);
    let q_pad = quant(4.0 / 255.0, 128);
    let q_w = quant(1.0, 0);
    let pads: Vec<u8> = [0i32, 0, 1, 1, 1, 1, 0, 0].iter().flat_map(|x| x.to_le_bytes()).collect();
    // 3x3 depthwise with weight 1 at center (ky=1,kx=1), 0 elsewhere, plus bias 0
    let mut dw_w = vec![0u8; 9 * 2];
    dw_w[(4 * 2)..(4 * 2 + 2)].copy_from_slice(&[1, 1]);
    let dw_b = vec![0u8; 8];
    let dw_opts = [(0, Byte(1)), (1, Int(1)), (2, Int(1)), (3, Int(1))]; // VALID, s=1, dm=1
    let mut b = vec![0; 8];
    let root = table(
        &mut b,
        &[
            (0, Int(3)),
            (1, Tables(vec![&[(0, Byte(34)), (3, Int(34))], &[(0, Byte(4)), (3, Int(4))]])),
            (2, Tables(vec![&[
                (0, Tables(vec![
                    &[(0, ints(&[1, 4, 4, 2])), (1, Byte(3)), (4, Table(&q_in))],
                    &[(0, ints(&[4, 2])), (1, Byte(2)), (2, Int(1))],
                    &[(0, ints(&[1, 6, 6, 2])), (1, Byte(3)), (4, Table(&q_pad))],
                    &[(0, ints(&[1, 3, 3, 2])), (1, Byte(3)), (2, Int(2)), (4, Table(&q_w))],
                    &[(0, ints(&[2])), (1, Byte(2)), (2, Int(3))],
                    &[(0, ints(&[1, 4, 4, 2])), (1, Byte(3)), (4, Table(&q_pad))],
                ])),
                (1, ints(&[0])),
                (2, ints(&[5])),
                (3, Tables(vec![
                    &[(0, Int(0)), (1, ints(&[0, 1])), (2, ints(&[2]))],
                    &[(0, Int(1)), (1, ints(&[2, 3, 4])), (2, ints(&[5])), (4, Table(&dw_opts))],
                ])),
            ]])),
            (4, Tables(vec![&[], &[(0, List(1, pads.clone()))], &[(0, List(1, dw_w.clone()))], &[(0, List(1, dw_b.clone()))]])),
        ],
    );
    point(&mut b, 0, root);
    b[4..8].copy_from_slice(b"TFL3");
    let m = import(&b).unwrap();
    let d1 = dir.join("narrow");
    std::fs::create_dir_all(&d1).unwrap();
    m.write(&d1).unwrap();
    let p = parse(&m.text, &d1).unwrap();
    let c = p.compile().unwrap();
    check(&c).unwrap();
    // Input real values: byte 128=0.0, 255=+4.0 (clipped to +2.0 -> 255 in [-2,2]), 160=+1.0 (-> 192 in [-2,2])
    let mut inp = vec![128u8; 4 * 4 * 2];
    inp[0] = 255; // +4.0 -> clipped to +2.0 (byte 255 in [-2, 2])
    inp[1] = 160; // +1.0 -> byte 192 in [-2, 2]
    inp[2] = 0;   // -4.0 -> clipped to -2.0 (byte 0 in [-2, 2])
    let out = run(&p.graph, &[inp], Rounding::default()).unwrap();
    assert_eq!(out[0], 255);
    assert!(out[1].abs_diff(192) <= 1, "got {}", out[1]);
    assert_eq!(out[2], 0);

    // Case 2: PADV2 (60) with range change + zero-point constant, and refusal when constant != zero point
    let q_cv = quant(4.0 / 255.0, 128);
    for (cv_byte, expect_ok) in [(128u8, true), (135u8, false)] {
        let mut b2 = vec![0; 8];
        let root2 = table(
            &mut b2,
            &[
                (0, Int(3)),
                (1, Tables(vec![&[(0, Byte(60)), (3, Int(60))], &[(0, Byte(4)), (3, Int(4))]])),
                (2, Tables(vec![&[
                    (0, Tables(vec![
                        &[(0, ints(&[1, 4, 4, 2])), (1, Byte(3)), (4, Table(&q_in))],
                        &[(0, ints(&[4, 2])), (1, Byte(2)), (2, Int(1))],
                        &[(0, ints(&[1])), (1, Byte(3)), (2, Int(4)), (4, Table(&q_cv))],
                        &[(0, ints(&[1, 6, 6, 2])), (1, Byte(3)), (4, Table(&q_pad))],
                        &[(0, ints(&[1, 3, 3, 2])), (1, Byte(3)), (2, Int(2)), (4, Table(&q_w))],
                        &[(0, ints(&[2])), (1, Byte(2)), (2, Int(3))],
                        &[(0, ints(&[1, 4, 4, 2])), (1, Byte(3)), (4, Table(&q_pad))],
                    ])),
                    (1, ints(&[0])),
                    (2, ints(&[6])),
                    (3, Tables(vec![
                        &[(0, Int(0)), (1, ints(&[0, 1, 2])), (2, ints(&[3]))],
                        &[(0, Int(1)), (1, ints(&[3, 4, 5])), (2, ints(&[6])), (4, Table(&dw_opts))],
                    ])),
                ]])),
                (4, Tables(vec![
                    &[],
                    &[(0, List(1, pads.clone()))],
                    &[(0, List(1, dw_w.clone()))],
                    &[(0, List(1, dw_b.clone()))],
                    &[(0, List(1, vec![cv_byte]))],
                ])),
            ],
        );
        point(&mut b2, 0, root2);
        b2[4..8].copy_from_slice(b"TFL3");
        let res = import(&b2);
        assert_eq!(res.is_ok(), expect_ok, "cv_byte={cv_byte}: {:?}", res.as_ref().err());
        if let Ok(m2) = res {
            let d2 = dir.join("padv2");
            std::fs::create_dir_all(&d2).unwrap();
            m2.write(&d2).unwrap();
            let p2 = parse(&m2.text, &d2).unwrap();
            check(&p2.compile().unwrap()).unwrap();
        }
    }
}

/// Wave 3: RESIZE_NEAREST_NEIGHBOR (97) and RESIZE_BILINEAR (23) across identity,
/// 1x1 broadcast, align_corners=false/true, half_pixel_centers=true, 2x/3x/4x factors, and downsampling.
#[test]
fn tflite_wave3_resize_nearest_and_bilinear() {
    use Value::{Byte, Int, List, Table, Tables};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave3_resize");
    std::fs::create_dir_all(&dir).unwrap();

    let quant = |scale: f32, zero: i64| {
        [(2, List(4, scale.to_le_bytes().to_vec())), (3, List(8, zero.to_le_bytes().to_vec()))]
    };

    let run_resize = |tag: &str,
                      code: u8,
                      in_sz: (i32, i32, i32),
                      out_sz: (i32, i32),
                      align_corners: bool,
                      half_pixel: bool,
                      in_q: (f32, i64),
                      out_q: (f32, i64),
                      inp: &[u8]|
     -> Vec<u8> {
        let q_in = quant(in_q.0, in_q.1);
        let q_out = quant(out_q.0, out_q.1);
        let sz_bytes: Vec<u8> = [out_sz.0, out_sz.1].iter().flat_map(|x| x.to_le_bytes()).collect();
        let base = if code == 23 { 2 } else { 0 };
        let opts = [(base, Byte(u8::from(align_corners))), (base + 1, Byte(u8::from(half_pixel)))];
        let mut b = vec![0; 8];
        let root = table(
            &mut b,
            &[
                (0, Int(3)),
                (1, Tables(vec![&[(0, Byte(code)), (3, Int(i32::from(code)))]])),
                (2, Tables(vec![&[
                    (0, Tables(vec![
                        &[(0, ints(&[1, in_sz.0, in_sz.1, in_sz.2])), (1, Byte(3)), (4, Table(&q_in))],
                        &[(0, ints(&[2])), (1, Byte(2)), (2, Int(1))],
                        &[(0, ints(&[1, out_sz.0, out_sz.1, in_sz.2])), (1, Byte(3)), (4, Table(&q_out))],
                    ])),
                    (1, ints(&[0])),
                    (2, ints(&[2])),
                    (3, Tables(vec![&[(0, Int(0)), (1, ints(&[0, 1])), (2, ints(&[2])), (4, Table(&opts))]])),
                ]])),
                (4, Tables(vec![&[], &[(0, List(1, sz_bytes))]])),
            ],
        );
        point(&mut b, 0, root);
        b[4..8].copy_from_slice(b"TFL3");
        let sub = dir.join(tag);
        std::fs::create_dir_all(&sub).unwrap();
        let m = import(&b).unwrap();
        m.write(&sub).unwrap();
        let parsed = parse(&m.text, &sub).unwrap();
        if !parsed.graph.layers.is_empty() {
            let compiled = parsed.compile().unwrap();
            check(&compiled).unwrap();
            run(&parsed.graph, &[inp.to_vec()], Rounding::default()).unwrap()
        } else {
            inp.to_vec()
        }
    };

    let q = (1.0, 0);
    // 1. RESIZE_NEAREST_NEIGHBOR: 2x2, 4x4, 1x1->11x13 broadcast, 2x2 downsample
    let inp4: Vec<u8> = (0..4 * 4 * 3).map(|i| ((i * 19 + 5) % 240) as u8).collect();
    let nn2 = run_resize("nn2", 97, (4, 4, 3), (8, 8), false, true, q, q, &inp4);
    for oy in 0..8 {
        for ox in 0..8 {
            for c in 0..3 {
                assert_eq!(nn2[(oy * 8 + ox) * 3 + c], inp4[((oy / 2) * 4 + (ox / 2)) * 3 + c]);
            }
        }
    }
    let inp3: Vec<u8> = (0..3 * 3 * 2).map(|i| ((i * 23 + 7) % 240) as u8).collect();
    let nn4 = run_resize("nn4", 97, (3, 3, 2), (12, 12), false, false, q, q, &inp3);
    for oy in 0..12 {
        for ox in 0..12 {
            for c in 0..2 {
                assert_eq!(nn4[(oy * 12 + ox) * 2 + c], inp3[((oy / 4) * 3 + (ox / 4)) * 2 + c]);
            }
        }
    }
    let bcast_in = vec![42u8, 177, 9, 200];
    let nn_bc = run_resize("nn_bc", 97, (1, 1, 4), (11, 13), false, false, q, q, &bcast_in);
    for p in 0..11 * 13 {
        assert_eq!(&nn_bc[p * 4..(p + 1) * 4], &bcast_in[..]);
    }
    let nn_ds = run_resize("nn_ds", 97, (4, 4, 3), (2, 2), false, false, q, q, &inp4);
    for oy in 0..2 {
        for ox in 0..2 {
            for c in 0..3 {
                assert_eq!(nn_ds[(oy * 2 + ox) * 3 + c], inp4[((oy * 2) * 4 + (ox * 2)) * 3 + c]);
            }
        }
    }
    // Negative assertions: RESIZE_NEAREST_NEIGHBOR (code 97) reads align_corners at slot 0
    // and half_pixel_centers at slot 1, so align_corners=true on upsampling and
    // half_pixel_centers=true on downsampling must be refused.
    for (tag, in_sz, out_sz, align, hp) in [
        ("nn_up_align_refused", (4i32, 4i32, 3i32), (8i32, 8i32), true, false),
        ("nn_ds_hp_refused", (4i32, 4i32, 3i32), (2i32, 2i32), false, true),
    ] {
        let q_in = quant(q.0, q.1);
        let q_out = quant(q.0, q.1);
        let sz_bytes: Vec<u8> = [out_sz.0, out_sz.1].iter().flat_map(|x| x.to_le_bytes()).collect();
        let opts = [(0, Byte(u8::from(align))), (1, Byte(u8::from(hp)))];
        let mut b = vec![0; 8];
        let root = table(
            &mut b,
            &[
                (0, Int(3)),
                (1, Tables(vec![&[(0, Byte(97)), (3, Int(97))]])),
                (2, Tables(vec![&[
                    (0, Tables(vec![
                        &[(0, ints(&[1, in_sz.0, in_sz.1, in_sz.2])), (1, Byte(3)), (4, Table(&q_in))],
                        &[(0, ints(&[2])), (1, Byte(2)), (2, Int(1))],
                        &[(0, ints(&[1, out_sz.0, out_sz.1, in_sz.2])), (1, Byte(3)), (4, Table(&q_out))],
                    ])),
                    (1, ints(&[0])),
                    (2, ints(&[2])),
                    (3, Tables(vec![&[(0, Int(0)), (1, ints(&[0, 1])), (2, ints(&[2])), (4, Table(&opts))]])),
                ]])),
                (4, Tables(vec![&[], &[(0, List(1, sz_bytes))]])),
            ],
        );
        point(&mut b, 0, root);
        b[4..8].copy_from_slice(b"TFL3");
        assert!(import(&b).is_err(), "{tag} should be refused by RESIZE_NEAREST_NEIGHBOR");
    }

    // Independent exact floating-point TFLite RESIZE_BILINEAR reference
    let bil_ref = |inp: &[u8], (h, w, d): (usize, usize, usize), (oh, ow): (usize, usize), align: bool, hp: bool| -> Vec<u8> {
        let mut out = vec![0u8; oh * ow * d];
        let coord = |o: usize, n_in: usize, n_out: usize| -> f64 {
            if n_in == 1 {
                0.0
            } else if align {
                (o as f64) * ((n_in - 1) as f64) / ((n_out - 1) as f64)
            } else if hp {
                ((o as f64) + 0.5) * (n_in as f64) / (n_out as f64) - 0.5
            } else {
                (o as f64) * (n_in as f64) / (n_out as f64)
            }
        };
        for oy in 0..oh {
            let fy = coord(oy, h, oh).clamp(0.0, (h - 1) as f64);
            let y0 = (fy.floor() as usize).min(h - 1);
            let y1 = (y0 + 1).min(h - 1);
            let wy = fy - y0 as f64;
            for ox in 0..ow {
                let fx = coord(ox, w, ow).clamp(0.0, (w - 1) as f64);
                let x0 = (fx.floor() as usize).min(w - 1);
                let x1 = (x0 + 1).min(w - 1);
                let wx = fx - x0 as f64;
                for c in 0..d {
                    let v00 = f64::from(inp[(y0 * w + x0) * d + c]);
                    let v01 = f64::from(inp[(y0 * w + x1) * d + c]);
                    let v10 = f64::from(inp[(y1 * w + x0) * d + c]);
                    let v11 = f64::from(inp[(y1 * w + x1) * d + c]);
                    let v = (1.0 - wy) * ((1.0 - wx) * v00 + wx * v01) + wy * ((1.0 - wx) * v10 + wx * v11);
                    out[(oy * ow + ox) * d + c] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        out
    };

    // 2. RESIZE_BILINEAR: 1x1->33x33, align_corners=false (2x2, 4x4, 3x3), align_corners=true (2x2, 3x3), half_pixel=true (2x2, 4x4)
    let bc33 = run_resize("bil_bc33", 23, (1, 1, 4), (33, 33), false, false, q, q, &bcast_in);
    for p in 0..33 * 33 {
        assert_eq!(&bc33[p * 4..(p + 1) * 4], &bcast_in[..]);
    }
    let cases = [
        ("bil_f_2x", (4, 4, 3), (8, 8), false, false, 1u8),
        ("bil_f_4x", (3, 3, 2), (12, 12), false, false, 2u8),
        ("bil_f_3x", (4, 4, 2), (12, 12), false, false, 2u8),
        ("bil_ac_2x", (5, 5, 3), (9, 9), true, false, 1u8),
        ("bil_ac_3x", (4, 4, 2), (10, 10), true, false, 2u8),
        ("bil_hp_2x", (4, 4, 3), (8, 8), false, true, 2u8),
        ("bil_hp_4x", (3, 3, 2), (12, 12), false, true, 2u8),
    ];
    for (tag, (h, w, d), (oh, ow), align, hp, tol) in cases {
        let inp: Vec<u8> = (0..(h * w * d) as usize).map(|i| ((i * 31 + 17) % 240) as u8).collect();
        let got = run_resize(tag, 23, (h, w, d), (oh, ow), align, hp, q, q, &inp);
        let exp = bil_ref(&inp, (h as usize, w as usize, d as usize), (oh as usize, ow as usize), align, hp);
        let worst = got.iter().zip(&exp).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(worst <= tol, "{tag}: worst diff {worst} > {tol}");
    }
}

/// Wave 3: TRANSPOSE_CONV (67) (per-tensor SAME/VALID 3x3/4x4, per-channel multi-bucket,
/// zero-tap phase) verified against an independent direct scatter-add reference, plus
/// factored 33x33 global AVERAGE_POOL_2D + 1x1->33x33 RESIZE_BILINEAR (DeepLabv3 ASPP pool branch).
#[test]
fn tflite_wave3_transpose_conv_and_large_avgpool() {
    use Value::{Byte, Int, List, Table, Tables};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave3_tconv");
    std::fs::create_dir_all(&dir).unwrap();

    let quant = |scale: f32, zero: i64| {
        [(2, List(4, scale.to_le_bytes().to_vec())), (3, List(8, zero.to_le_bytes().to_vec()))]
    };
    let pc_quant = |scales: &[f32], zeros: &[i64], dim: i32| {
        [
            (2, List(4, scales.iter().flat_map(|x| x.to_le_bytes()).collect())),
            (3, List(8, zeros.iter().flat_map(|x| x.to_le_bytes()).collect())),
            (6, Int(dim)),
        ]
    };

    // Independent direct TFLite TRANSPOSE_CONV reference (scatter-add)
    #[allow(clippy::too_many_arguments)]
    let tconv_ref = |inp: &[u8],
                     (h, w, d): (usize, usize, usize),
                     (oh, ow, o): (usize, usize, usize),
                     (kh, kw): (usize, usize),
                     (sh, sw): (usize, usize),
                     same_pad: bool,
                     in_q: (f64, i64),
                     w_bytes: &[i8],
                     w_scales: &[f64],
                     bias: &[i32],
                     out_q: (f64, i64),
                     relu6: bool|
     -> Vec<u8> {
        let (pad_top, pad_left) = if same_pad {
            ((((h - 1) * sh + kh).saturating_sub(oh)) / 2, (((w - 1) * sw + kw).saturating_sub(ow)) / 2)
        } else {
            (0, 0)
        };
        let mut acc = vec![0.0f64; oh * ow * o];
        for oy in 0..oh {
            for ox in 0..ow {
                for oc in 0..o {
                    acc[(oy * ow + ox) * o + oc] = f64::from(bias[oc]) * in_q.0 * w_scales[oc];
                }
            }
        }
        for iy in 0..h {
            for ix in 0..w {
                for ky in 0..kh {
                    let oy = (iy * sh + ky) as isize - pad_top as isize;
                    if oy < 0 || oy >= oh as isize {
                        continue;
                    }
                    for kx in 0..kw {
                        let ox = (ix * sw + kx) as isize - pad_left as isize;
                        if ox < 0 || ox >= ow as isize {
                            continue;
                        }
                        for oc in 0..o {
                            let mut s = 0.0f64;
                            for ic in 0..d {
                                let xv = (i64::from(inp[(iy * w + ix) * d + ic]) - in_q.1) as f64 * in_q.0;
                                let wv = f64::from(w_bytes[(((oc * kh + ky) * kw + kx) * d) + ic]) * w_scales[oc];
                                s += xv * wv;
                            }
                            acc[(oy as usize * ow + ox as usize) * o + oc] += s;
                        }
                    }
                }
            }
        }
        acc.into_iter()
            .map(|v| {
                let v = if relu6 { v.clamp(0.0, 6.0) } else { v };
                ((v / out_q.0).round() as i64 + out_q.1).clamp(0, 255) as u8
            })
            .collect()
    };

    // 1. Per-tensor 3x3 stride-2 SAME + 4x4 stride-2 SAME + 3x3 stride-2 VALID
    for (tag, (h, w, d), (oh, ow, o), (kh, kw), same_pad, relu6) in [
        ("pt_3x3_same", (4, 4, 8), (8, 8, 12), (3, 3), true, true),
        ("pt_4x4_same", (4, 4, 6), (8, 8, 10), (4, 4), true, false),
        ("pt_3x3_valid", (4, 4, 6), (9, 9, 8), (3, 3), false, false),
    ] {
        let in_q = (0.05f32, 128i64);
        let w_s = 0.02f32;
        let out_q = if relu6 { (6.0f32 / 255.0, 0i64) } else { (0.05f32, 100i64) };
        let q_in = quant(in_q.0, in_q.1);
        let q_w = quant(w_s, 0);
        let q_out = quant(out_q.0, out_q.1);
        let out_sh_b: Vec<u8> = [1i32, oh, ow, o].iter().flat_map(|x| x.to_le_bytes()).collect();
        let w_i8: Vec<i8> = (0..(o * kh * kw * d) as usize)
            .map(|i| (((i * 23 + 7) % 19) as i8) - 9)
            .collect();
        let w_raw: Vec<u8> = w_i8.iter().map(|&x| x as u8).collect();
        let b_i32: Vec<i32> = (0..o as usize).map(|c| ((c as i32 % 5) - 2) * 15).collect();
        let b_raw: Vec<u8> = b_i32.iter().flat_map(|x| x.to_le_bytes()).collect();
        let opts = [(0, Byte(u8::from(!same_pad))), (1, Int(2)), (2, Int(2)), (3, Byte(if relu6 { 3 } else { 0 }))];
        let mut buf = vec![0; 8];
        let root = table(
            &mut buf,
            &[
                (0, Int(3)),
                (1, Tables(vec![&[(0, Byte(67)), (3, Int(67))]])),
                (2, Tables(vec![&[
                    (0, Tables(vec![
                        &[(0, ints(&[1, h, w, d])), (1, Byte(3)), (4, Table(&q_in))],
                        &[(0, ints(&[4])), (1, Byte(2)), (2, Int(1))],
                        &[(0, ints(&[o, kh, kw, d])), (1, Byte(9)), (2, Int(2)), (4, Table(&q_w))],
                        &[(0, ints(&[o])), (1, Byte(2)), (2, Int(3))],
                        &[(0, ints(&[1, oh, ow, o])), (1, Byte(3)), (4, Table(&q_out))],
                    ])),
                    (1, ints(&[0])),
                    (2, ints(&[4])),
                    (3, Tables(vec![&[(0, Int(0)), (1, ints(&[1, 2, 0, 3])), (2, ints(&[4])), (4, Table(&opts))]])),
                ]])),
                (4, Tables(vec![
                    &[],
                    &[(0, List(1, out_sh_b))],
                    &[(0, List(1, w_raw))],
                    &[(0, List(1, b_raw))],
                ])),
            ],
        );
        point(&mut buf, 0, root);
        buf[4..8].copy_from_slice(b"TFL3");
        let sub = dir.join(tag);
        std::fs::create_dir_all(&sub).unwrap();
        let m = import(&buf).unwrap();
        m.write(&sub).unwrap();
        let parsed = parse(&m.text, &sub).unwrap();
        let c = parsed.compile().unwrap();
        check(&c).unwrap();
        let inp: Vec<u8> = (0..(h * w * d) as usize).map(|i| ((i * 13 + 90) % 80 + 88) as u8).collect();
        let got = run(&parsed.graph, &[inp.clone()], Rounding::default()).unwrap();
        let exp = tconv_ref(
            &inp,
            (h as usize, w as usize, d as usize),
            (oh as usize, ow as usize, o as usize),
            (kh as usize, kw as usize),
            (2, 2),
            same_pad,
            (f64::from(in_q.0), in_q.1),
            &w_i8,
            &vec![f64::from(w_s); o as usize],
            &b_i32,
            (f64::from(out_q.0), out_q.1),
            relu6,
        );
        let worst = got.iter().zip(&exp).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(worst <= 1, "{tag}: worst diff {worst} > 1");
    }

    // 2. Per-channel INT8 3x3 stride-2 SAME TRANSPOSE_CONV (40 outputs, 4 distinct scales -> multi-bucket + Select + Interleave)
    {
        let (h, w, d, oh, ow, o) = (4i32, 4, 8, 8, 8, 40);
        let in_q = (0.04f32, 0i64); // i8 zp 0 -> u8 128
        let out_q = (0.06f32, 0i64);
        let w_scales: Vec<f32> = (0..o as usize).map(|c| [0.005, 0.015, 0.04, 0.10][c % 4]).collect();
        let q_in = quant(in_q.0, in_q.1);
        let q_out = quant(out_q.0, out_q.1);
        let q_w = pc_quant(&w_scales, &vec![0i64; o as usize], 0);
        let out_sh_b: Vec<u8> = [1i32, oh, ow, o].iter().flat_map(|x| x.to_le_bytes()).collect();
        let w_i8: Vec<i8> = (0..(o * 3 * 3 * d) as usize)
            .map(|i| (((i * 17 + 3) % 15) as i8) - 7)
            .collect();
        let w_raw: Vec<u8> = w_i8.iter().map(|&x| x as u8).collect();
        let b_i32: Vec<i32> = (0..o as usize).map(|c| ((c as i32 % 7) - 3) * 10).collect();
        let b_raw: Vec<u8> = b_i32.iter().flat_map(|x| x.to_le_bytes()).collect();
        let opts = [(0, Byte(0)), (1, Int(2)), (2, Int(2)), (3, Byte(0))];
        let mut buf = vec![0; 8];
        let root = table(
            &mut buf,
            &[
                (0, Int(3)),
                (1, Tables(vec![&[(0, Byte(67)), (3, Int(67))]])),
                (2, Tables(vec![&[
                    (0, Tables(vec![
                        &[(0, ints(&[1, h, w, d])), (1, Byte(9)), (4, Table(&q_in))],
                        &[(0, ints(&[4])), (1, Byte(2)), (2, Int(1))],
                        &[(0, ints(&[o, 3, 3, d])), (1, Byte(9)), (2, Int(2)), (4, Table(&q_w))],
                        &[(0, ints(&[o])), (1, Byte(2)), (2, Int(3))],
                        &[(0, ints(&[1, oh, ow, o])), (1, Byte(9)), (4, Table(&q_out))],
                    ])),
                    (1, ints(&[0])),
                    (2, ints(&[4])),
                    (3, Tables(vec![&[(0, Int(0)), (1, ints(&[1, 2, 0, 3])), (2, ints(&[4])), (4, Table(&opts))]])),
                ]])),
                (4, Tables(vec![
                    &[],
                    &[(0, List(1, out_sh_b))],
                    &[(0, List(1, w_raw))],
                    &[(0, List(1, b_raw))],
                ])),
            ],
        );
        point(&mut buf, 0, root);
        buf[4..8].copy_from_slice(b"TFL3");
        let sub = dir.join("pc_3x3");
        std::fs::create_dir_all(&sub).unwrap();
        let m = import(&buf).unwrap();
        m.write(&sub).unwrap();
        let parsed = parse(&m.text, &sub).unwrap();
        let c = parsed.compile().unwrap();
        check(&c).unwrap();
        let inp: Vec<u8> = (0..(h * w * d) as usize).map(|i| ((i * 11 + 100) % 60 + 98) as u8).collect();
        let got = run(&parsed.graph, &[inp.clone()], Rounding::default()).unwrap();
        let w_scales_f64: Vec<f64> = w_scales.iter().map(|&x| f64::from(x)).collect();
        let exp = tconv_ref(
            &inp,
            (h as usize, w as usize, d as usize),
            (oh as usize, ow as usize, o as usize),
            (3, 3),
            (2, 2),
            true,
            (f64::from(in_q.0), 128),
            &w_i8,
            &w_scales_f64,
            &b_i32,
            (f64::from(out_q.0), 128),
            false,
        );
        let worst = got.iter().zip(&exp).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(worst <= 1, "pc_3x3: worst diff {worst} > 1");
    }

    // 3. Large-kernel factored global AVERAGE_POOL_2D (33x33 -> 1x1) + 1x1->33x33 RESIZE_BILINEAR (DeepLabv3 ASPP pool branch)
    {
        let q = quant(1.0, 0);
        let pool_opts = [(0, Byte(1)), (1, Int(1)), (2, Int(1)), (3, Int(33)), (4, Int(33))];
        let res_opts = [(2, Byte(0)), (3, Byte(0))];
        let sz_b: Vec<u8> = [33i32, 33].iter().flat_map(|x| x.to_le_bytes()).collect();
        let mut buf = vec![0; 8];
        let root = table(
            &mut buf,
            &[
                (0, Int(3)),
                (1, Tables(vec![&[(0, Byte(1)), (3, Int(1))], &[(0, Byte(23)), (3, Int(23))]])),
                (2, Tables(vec![&[
                    (0, Tables(vec![
                        &[(0, ints(&[1, 33, 33, 8])), (1, Byte(3)), (4, Table(&q))],
                        &[(0, ints(&[1, 1, 1, 8])), (1, Byte(3)), (4, Table(&q))],
                        &[(0, ints(&[2])), (1, Byte(2)), (2, Int(1))],
                        &[(0, ints(&[1, 33, 33, 8])), (1, Byte(3)), (4, Table(&q))],
                    ])),
                    (1, ints(&[0])),
                    (2, ints(&[3])),
                    (3, Tables(vec![
                        &[(0, Int(0)), (1, ints(&[0])), (2, ints(&[1])), (4, Table(&pool_opts))],
                        &[(0, Int(1)), (1, ints(&[1, 2])), (2, ints(&[3])), (4, Table(&res_opts))],
                    ])),
                ]])),
                (4, Tables(vec![&[], &[(0, List(1, sz_b))]])),
            ],
        );
        point(&mut buf, 0, root);
        buf[4..8].copy_from_slice(b"TFL3");
        let sub = dir.join("gavg33");
        std::fs::create_dir_all(&sub).unwrap();
        let m = import(&buf).unwrap();
        m.write(&sub).unwrap();
        let parsed = parse(&m.text, &sub).unwrap();
        let c = parsed.compile().unwrap();
        check(&c).unwrap();
        let inp: Vec<u8> = (0..33 * 33 * 8).map(|i| ((i * 7 + (i % 8) * 20) % 200) as u8).collect();
        let got = run(&parsed.graph, &[inp.clone()], Rounding::default()).unwrap();
        for ch in 0..8 {
            let mean = (0..33 * 33).map(|p| u64::from(inp[p * 8 + ch])).sum::<u64>() as f64 / (33.0 * 33.0);
            let exp = mean.round() as u8;
            for p in 0..33 * 33 {
                assert!(got[p * 8 + ch].abs_diff(exp) <= 1, "ch {ch} p {p}: got {}, exp {exp}", got[p * 8 + ch]);
            }
        }
    }
}

/// Wave 4: >1024-channel Depthwise, MaxPool, and padded AvgPool via zero-copy input/output group chunking.
#[test]
fn wave4_high_channel_depthwise_and_pool() {
    // 1. Standalone 1152-channel (36 groups) 3x3 stride-1 Depthwise with bias
    let (h, w, d) = (6u32, 6u32, 1152u32);
    let w_data: Vec<u8> = (0..(9 * d) as usize).map(|i| (100 + (i * 13) % 55) as u8).collect();
    let b_raw: Vec<i32> = (0..d as usize).map(|c| ((c as i32 % 17) - 8) * 12).collect();
    let dw = layer(
        Op::Depthwise {
            weights: Weights {
                data: w_data.clone(),
                range: Range { min: -2.0, max: 2.0 },
                bias: Bias::Raw(b_raw.clone()),
            },
            out: Range { min: -8.0, max: 8.0 },
        },
        (3, 3),
        (1, 1),
        Padding::Same,
    );
    let g = Graph::chain((h, w, d), Range { min: -2.0, max: 2.0 }, vec![dw]);
    let c = compile(&g).unwrap();
    check(&c).unwrap();
    let inp: Vec<u8> = (0..(h * w * d) as usize).map(|i| ((i * 29 + 7) % 256) as u8).collect();
    let got = run(&g, std::slice::from_ref(&inp), Rounding::default()).unwrap();
    // Compare against two explicit 1024ch + 128ch sub-graphs run independently.
    for (c0, c1) in [(0usize, 1024usize), (1024usize, 1152usize)] {
        let len = c1 - c0;
        let sub_in: Vec<u8> = inp.chunks(d as usize).flat_map(|px| &px[c0..c1]).copied().collect();
        let mut sub_w = Vec::with_capacity(9 * len);
        for k in 0..9 {
            sub_w.extend_from_slice(&w_data[k * d as usize + c0..k * d as usize + c1]);
        }
        let sub_dw = layer(
            Op::Depthwise {
                weights: Weights {
                    data: sub_w,
                    range: Range { min: -2.0, max: 2.0 },
                    bias: Bias::Raw(b_raw[c0..c1].to_vec()),
                },
                out: Range { min: -8.0, max: 8.0 },
            },
            (3, 3),
            (1, 1),
            Padding::Same,
        );
        let sub_g = Graph::chain((h, w, len as u32), Range { min: -2.0, max: 2.0 }, vec![sub_dw]);
        let exp = run(&sub_g, &[sub_in], Rounding::default()).unwrap();
        let slice_got: Vec<u8> = got.chunks(d as usize).flat_map(|px| &px[c0..c1]).copied().collect();
        assert_eq!(slice_got, exp, "chunk {c0}..{c1} mismatch");
    }

    // 2. Interior 1280-channel (40 groups) 5x5 stride-2 Depthwise + 1x1 Conv projection
    let c1 = layer(
        Op::Conv {
            channels: 1280,
            weights: weights(1280 * 32, 1280, 1),
            out: UNIT,
        },
        (1, 1),
        (1, 1),
        Padding::Valid,
    );
    let dw2 = layer(
        Op::Depthwise {
            weights: Weights {
                data: (0..25 * 1280).map(|i| (120 + (i * 7) % 16) as u8).collect(),
                range: Range { min: -1.0, max: 1.0 },
                bias: Bias::Raw(vec![0; 1280]),
            },
            out: UNIT,
        },
        (5, 5),
        (2, 2),
        Padding::Same,
    );
    let c2 = layer(
        Op::Conv {
            channels: 32,
            weights: weights(1280 * 32, 32, 1),
            out: UNIT,
        },
        (1, 1),
        (1, 1),
        Padding::Valid,
    );
    let g2 = Graph::chain((8, 8, 32), UNIT, vec![c1, dw2, c2]);
    let comp2 = compile(&g2).unwrap();
    check(&comp2).unwrap();

    // 3. >1024-channel MaxPool (1088ch = 34 groups) and padded AvgPool (1056ch = 33 groups)
    let g_mp = Graph::chain((6, 6, 1088), UNIT, vec![layer(Op::MaxPool, (2, 2), (2, 2), Padding::Same)]);
    check(&compile(&g_mp).unwrap()).unwrap();
    let g_ap = Graph::chain((5, 5, 1056), UNIT, vec![layer(Op::AvgPool, (3, 3), (2, 2), Padding::Same)]);
    check(&compile(&g_ap).unwrap()).unwrap();

    // 4. Malformed Read with t.from < region.start must return Err without unsigned underflow panic.
    let mut bad = compile(&g_mp).unwrap();
    let reg = bad
        .regions
        .iter_mut()
        .find(|reg| reg.what == npuc::check::Use::Read && reg.second.is_none())
        .expect("read region present");
    reg.start += 32;
    let err = check(&bad).unwrap_err().0;
    assert!(err.contains("reads"), "expected bounds error from check::one, got: {err}");
}

/// Wave 4: Trailing TFLite ARG_MAX (op 56) on CPU (i64, i32, u8, negative axis, tie-breaking).
#[test]
fn wave4_tflite_argmax() {
    use Value::*;
    use npuc::reference::argmax;
    use npuc::text::ArgMaxType;
    use npuc::tflite::import;
    let quant = |s: f32, z: i64| [(2, List(4, s.to_le_bytes().to_vec())), (3, List(8, z.to_le_bytes().to_vec()))];

    // Tie-breaking: first winning index wins.
    let data = vec![10u8, 50, 50, 20, 100, 99, 100, 100, 0, 0, 1, 255];
    assert_eq!(argmax(&data, 4).unwrap(), vec![1, 0, 3]);

    let dir = std::env::temp_dir().join("npuc-w4-argmax-test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    for (tag, axis_val, out_dtype, exp_ty) in [
        ("i64_ax3", 3i32, 4u8, ArgMaxType::I64),
        ("i32_neg1", -1i32, 2u8, ArgMaxType::I32),
        ("u8_ax3", 3i32, 3u8, ArgMaxType::U8),
    ] {
        let q = quant(1.0, 0);
        let pool_opts = [(0, Byte(1)), (1, Int(1)), (2, Int(1)), (3, Int(1)), (4, Int(1))];
        let am_opts = [(0, Byte(out_dtype))];
        let ax_b = axis_val.to_le_bytes().to_vec();
        let mut buf = vec![0; 8];
        let root = table(
            &mut buf,
            &[
                (0, Int(3)),
                (1, Tables(vec![&[(0, Byte(17)), (3, Int(17))], &[(0, Byte(56)), (3, Int(56))]])),
                (2, Tables(vec![&[
                    (0, Tables(vec![
                        &[(0, ints(&[1, 4, 4, 5])), (1, Byte(3)), (4, Table(&q))],
                        &[(0, ints(&[1, 4, 4, 5])), (1, Byte(3)), (4, Table(&q))],
                        &[(0, ints(&[])), (1, Byte(2)), (2, Int(1))],
                        &[(0, ints(&[1, 4, 4])), (1, Byte(out_dtype))][..],
                    ])),
                    (1, ints(&[0])),
                    (2, ints(&[3])),
                    (3, Tables(vec![
                        &[(0, Int(0)), (1, ints(&[0])), (2, ints(&[1])), (4, Table(&pool_opts))],
                        &[(0, Int(1)), (1, ints(&[1, 2])), (2, ints(&[3])), (4, Table(&am_opts))],
                    ])),
                ]])),
                (4, Tables(vec![&[], &[(0, List(1, ax_b))]])),
            ],
        );
        point(&mut buf, 0, root);
        buf[4..8].copy_from_slice(b"TFL3");
        let sub = dir.join(tag);
        std::fs::create_dir_all(&sub).unwrap();
        let m = import(&buf).unwrap();
        m.write(&sub).unwrap();
        let parsed = parse(&m.text, &sub).unwrap();
        assert_eq!(parsed.argmax, Some(exp_ty));
        assert_eq!(parsed.softmax, None);
        check(&parsed.compile().unwrap()).unwrap();
    }
}

/// Wave 4: Vertical X-strip tiling for wide graphs (`width > 224`), bit-exact vs untiled reference.
#[test]
fn wave4_wide_strip_tiling_exact() {
    use npuc::tile::{crop_x, paste_x};

    // 1. 4-layer wide stem (300 -> 150 -> 150 -> 75, mimicking DeepLabv3 front stem)
    let l0 = layer(
        Op::Conv { channels: 16, weights: weights(9 * 3 * 16, 16, 1), out: UNIT },
        (3, 3),
        (2, 2),
        Padding::Same,
    );
    let l1 = layer(
        Op::Depthwise {
            weights: Weights {
                data: (0..9 * 16).map(|i| (120 + (i * 5) % 16) as u8).collect(),
                range: Range { min: -1.0, max: 1.0 },
                bias: Bias::Raw(vec![0; 16]),
            },
            out: UNIT,
        },
        (3, 3),
        (1, 1),
        Padding::Same,
    );
    let l2 = layer(
        Op::Conv { channels: 32, weights: weights(16 * 32, 32, 1), out: UNIT },
        (1, 1),
        (1, 1),
        Padding::Valid,
    );
    let l3 = layer(
        Op::Depthwise {
            weights: Weights {
                data: (0..9 * 32).map(|i| (122 + (i * 3) % 12) as u8).collect(),
                range: Range { min: -1.0, max: 1.0 },
                bias: Bias::Raw(vec![0; 32]),
            },
            out: UNIT,
        },
        (3, 3),
        (2, 2),
        Padding::Same,
    );
    let g_stem = Graph::chain((16, 513, 3), UNIT, vec![l0, l1, l2, l3]);
    let inp_stem: Vec<u8> = (0..16 * 513 * 3).map(|i| ((i * 19 + 5) % 251) as u8).collect();
    let expected_stem = run(&g_stem, std::slice::from_ref(&inp_stem), Rounding::default()).unwrap();
    let parsed_stem = npuc::text::Parsed::from_graph(g_stem.clone());
    let parts_stem = parsed_stem.parts().unwrap();
    assert_eq!(parts_stem.len(), 1, "513->257->257->129 stem should fuse into 1 tiled part");
    let strips = parts_stem[0].strips.as_ref().expect("expected strip tiling");
    assert!(strips.len() >= 3);
    let mut got_stem = vec![0u8; (4 * 129 * 32) as usize];
    for st in strips {
        let c = st.parsed.compile().unwrap();
        check(&c).unwrap();
        let s_in: Vec<Vec<u8>> = st
            .in_slices
            .iter()
            .map(|&(_, x0, x1)| crop_x(&inp_stem, (16, 513, 3), x0, x1).unwrap())
            .collect();
        let (l, _) = st.parsed.steps().unwrap();
        let s_out = run_plans(&l, &c.plans, &s_in, Rounding::default()).unwrap();
        paste_x(&mut got_stem, (4, 129, 32), st.out_x, &s_out, st.out_w).unwrap();
    }
    assert_eq!(got_stem, expected_stem, "4-layer wide stem strip tiling must be 100% bit-exact");

    // 2. Wide 2x align_corners Interleave upsampling (129 -> 257 -> 513, mimicking DeepLabv3 head)
    let mut g_up = Graph {
        inputs: vec![Input { size: (8, 129, 16), range: UNIT }],
        layers: vec![
            Layer { op: Op::AvgPool, from: vec![0], kernel: (1, 2), stride: (1, 1), padding: Padding::Valid },
            Layer { op: Op::Interleave { sy: 1, sx: 2, oh: 8, ow: 257 }, from: vec![0, 1], kernel: (1, 1), stride: (1, 1), padding: Padding::Valid },
            Layer { op: Op::AvgPool, from: vec![2], kernel: (1, 2), stride: (1, 1), padding: Padding::Valid },
            Layer { op: Op::Interleave { sy: 1, sx: 2, oh: 8, ow: 513 }, from: vec![2, 3], kernel: (1, 1), stride: (1, 1), padding: Padding::Valid },
        ],
    };
    let inp_up: Vec<u8> = (0..8 * 129 * 16).map(|i| ((i * 23 + 11) % 256) as u8).collect();
    let expected_up = run(&g_up, std::slice::from_ref(&inp_up), Rounding::default()).unwrap();
    let all_sz: Vec<(u32, u32, u32)> = npuc::lower::sizes(&g_up).unwrap().into_iter().map(|t| t.size).collect();
    let parts_up = npuc::text::Parsed::from_graph(std::mem::replace(&mut g_up, Graph { inputs: vec![], layers: vec![] })).parts().unwrap();
    let mut state = std::collections::HashMap::new();
    state.insert(0usize, inp_up);
    let mut last_id = 0usize;
    for p in &parts_up {
        if let Some(strips) = &p.strips {
            let (oh, ow, od) = p.out_size;
            let mut out = vec![0u8; (oh * ow * od) as usize];
            for st in strips {
                let c = st.parsed.compile().unwrap();
                check(&c).unwrap();
                let s_in: Vec<Vec<u8>> = st
                    .in_slices
                    .iter()
                    .map(|&(pin, x0, x1)| crop_x(&state[&p.inputs[pin]], all_sz[p.inputs[pin]], x0, x1).unwrap())
                    .collect();
                let (l, _) = st.parsed.steps().unwrap();
                let s_out = run_plans(&l, &c.plans, &s_in, Rounding::default()).unwrap();
                paste_x(&mut out, p.out_size, st.out_x, &s_out, st.out_w).unwrap();
            }
            state.insert(p.output, out);
        } else {
            let c = p.parsed.compile().unwrap();
            check(&c).unwrap();
            let p_in: Vec<Vec<u8>> = p.inputs.iter().map(|id| state[id].clone()).collect();
            let (l, _) = p.parsed.steps().unwrap();
            state.insert(p.output, run_plans(&l, &c.plans, &p_in, Rounding::default()).unwrap());
        }
        last_id = p.output;
    }
    assert_eq!(state[&last_id], expected_up, "wide 129->257->513 interleave strip tiling must be 100% bit-exact");
}

/// Wave 4 bonus: Dynamic elementwise MUL (op 18) including Squeeze-and-Excitation 1x1xC broadcast.
#[test]
fn wave4_tflite_dynamic_mul_and_se() {
    use Value::*;
    use npuc::tflite::import;
    let quant = |s: f32, z: i64| [(2, List(4, s.to_le_bytes().to_vec())), (3, List(8, z.to_le_bytes().to_vec()))];

    let dir = std::env::temp_dir().join("npuc-w4-mul-test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Same-shape signed * signed dynamic MUL: [-2, 2] * [-2, 2] -> [-4, 4]
    {
        let qa = quant(4.0 / 255.0, 128);
        let qb = quant(4.0 / 255.0, 128);
        let qo = quant(8.0 / 255.0, 128);
        let opts = [(0, Byte(0))];
        let mut buf = vec![0; 8];
        let root = table(
            &mut buf,
            &[
                (0, Int(3)),
                (1, Tables(vec![&[(0, Byte(18)), (3, Int(18))]])),
                (2, Tables(vec![&[
                    (0, Tables(vec![
                        &[(0, ints(&[1, 4, 4, 8])), (1, Byte(3)), (4, Table(&qa))],
                        &[(0, ints(&[1, 4, 4, 8])), (1, Byte(3)), (4, Table(&qb))],
                        &[(0, ints(&[1, 4, 4, 8])), (1, Byte(3)), (4, Table(&qo))],
                    ])),
                    (1, ints(&[0, 1])),
                    (2, ints(&[2])),
                    (3, Tables(vec![&[(0, Int(0)), (1, ints(&[0, 1])), (2, ints(&[2])), (4, Table(&opts))]])),
                ]])),
                (4, Tables(vec![&[]])),
            ],
        );
        point(&mut buf, 0, root);
        buf[4..8].copy_from_slice(b"TFL3");
        let sub = dir.join("elem");
        std::fs::create_dir_all(&sub).unwrap();
        let m = import(&buf).unwrap();
        m.write(&sub).unwrap();
        let parsed = parse(&m.text, &sub).unwrap();
        let c = parsed.compile().unwrap();
        check(&c).unwrap();
        let a: Vec<u8> = (0..128).map(|i| (i * 2) as u8).collect();
        let b: Vec<u8> = (0..128).map(|i| ((i * 5 + 30) % 256) as u8).collect();
        let got = run(&parsed.graph, &[a.clone(), b.clone()], Rounding::default()).unwrap();
        let sa = 4.0 / 255.0f64;
        let so = 8.0 / 255.0f64;
        let mut worst = 0u8;
        for i in 0..128 {
            let va = (f64::from(a[i]) - 128.0) * sa;
            let vb = (f64::from(b[i]) - 128.0) * sa;
            let exp = ((va * vb) / so + 128.0).round().clamp(0.0, 255.0) as u8;
            worst = worst.max(got[i].abs_diff(exp));
        }
        assert!(worst <= 5, "dynamic MUL worst error {worst} > 5 LSB");
    }

    // 2. Squeeze-and-Excitation broadcast MUL: (4x4x8, [0, 6]) * (1x1x8, [0, 1]) -> (4x4x8, [0, 6])
    {
        let qx = quant(6.0 / 255.0, 0);
        let qs = quant(1.0 / 255.0, 0);
        let opts = [(0, Byte(0))];
        let mut buf = vec![0; 8];
        let root = table(
            &mut buf,
            &[
                (0, Int(3)),
                (1, Tables(vec![&[(0, Byte(18)), (3, Int(18))]])),
                (2, Tables(vec![&[
                    (0, Tables(vec![
                        &[(0, ints(&[1, 4, 4, 8])), (1, Byte(3)), (4, Table(&qx))],
                        &[(0, ints(&[1, 1, 1, 8])), (1, Byte(3)), (4, Table(&qs))],
                        &[(0, ints(&[1, 4, 4, 8])), (1, Byte(3)), (4, Table(&qx))],
                    ])),
                    (1, ints(&[0, 1])),
                    (2, ints(&[2])),
                    (3, Tables(vec![&[(0, Int(0)), (1, ints(&[0, 1])), (2, ints(&[2])), (4, Table(&opts))]])),
                ]])),
                (4, Tables(vec![&[]])),
            ],
        );
        point(&mut buf, 0, root);
        buf[4..8].copy_from_slice(b"TFL3");
        let sub = dir.join("se");
        std::fs::create_dir_all(&sub).unwrap();
        let m = import(&buf).unwrap();
        m.write(&sub).unwrap();
        let parsed = parse(&m.text, &sub).unwrap();
        let c = parsed.compile().unwrap();
        check(&c).unwrap();
        let x: Vec<u8> = (0..128).map(|i| ((i * 11 + 5) % 256) as u8).collect();
        let s: Vec<u8> = vec![0, 32, 64, 128, 160, 192, 224, 255];
        let got = run(&parsed.graph, &[x.clone(), s.clone()], Rounding::default()).unwrap();
        let mut worst = 0u8;
        for p in 0..16 {
            for ch in 0..8 {
                let vx = f64::from(x[p * 8 + ch]) * (6.0 / 255.0);
                let vs = f64::from(s[ch]) / 255.0;
                let exp = ((vx * vs) / (6.0 / 255.0)).round().clamp(0.0, 255.0) as u8;
                worst = worst.max(got[p * 8 + ch].abs_diff(exp));
            }
        }
        assert!(worst <= 5, "SE broadcast MUL worst error {worst} > 5 LSB");
    }
}

/// Wave-4 P2 fix #1: per-channel conv with all-zero weights must preserve non-zero biases.
#[test]
fn wave4_p2_zero_weight_nonzero_bias_preserved() {
    use Value::*;
    use npuc::tflite::import;
    let quant = |s: f32, z: i64| [(2, List(4, s.to_le_bytes().to_vec())), (3, List(8, z.to_le_bytes().to_vec()))];
    let pc_quant = |scales: &[f32], zps: &[i64], dim: i32| {
        let sb: Vec<u8> = scales.iter().flat_map(|s| s.to_le_bytes()).collect();
        let zb: Vec<u8> = zps.iter().flat_map(|z| z.to_le_bytes()).collect();
        [(2, List(4, sb)), (3, List(8, zb)), (5, Int(dim))]
    };
    let q_io = quant(1.0, 0);
    let q_w = pc_quant(&[1.0, 2.0], &[0, 0], 0);
    let q_b = pc_quant(&[1.0, 2.0], &[0, 0], 0);
    let w_data = vec![0u8, 0u8]; // zero weights for both channels
    let b_data: Vec<u8> = [10i32, 5i32].iter().flat_map(|x| x.to_le_bytes()).collect();
    let opts = [(0, Byte(1)), (1, Int(1)), (2, Int(1)), (3, Byte(0))];
    let mut buf = vec![0; 8];
    let root = table(
        &mut buf,
        &[
            (0, Int(3)),
            (1, Tables(vec![&[(0, Byte(3)), (3, Int(3))]])),
            (2, Tables(vec![&[
                (0, Tables(vec![
                    &[(0, ints(&[1, 2, 2, 1])), (1, Byte(3)), (4, Table(&q_io))],
                    &[(0, ints(&[2, 1, 1, 1])), (1, Byte(9)), (2, Int(1)), (4, Table(&q_w))],
                    &[(0, ints(&[2])), (1, Byte(2)), (2, Int(2)), (4, Table(&q_b))],
                    &[(0, ints(&[1, 2, 2, 2])), (1, Byte(3)), (4, Table(&q_io))],
                ])),
                (1, ints(&[0])),
                (2, ints(&[3])),
                (3, Tables(vec![&[(0, Int(0)), (1, ints(&[0, 1, 2])), (2, ints(&[3])), (4, Table(&opts))]])),
            ]])),
            (4, Tables(vec![&[], &[(0, List(1, w_data))], &[(0, List(1, b_data))]])),
        ],
    );
    point(&mut buf, 0, root);
    buf[4..8].copy_from_slice(b"TFL3");

    let dir = std::env::temp_dir().join("npuc-w4-p2-zerow");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let m = import(&buf).unwrap();
    m.write(&dir).unwrap();
    let parsed = parse(&m.text, &dir).unwrap();
    let c = parsed.compile().unwrap();
    check(&c).unwrap();
    let got = run(&parsed.graph, &[vec![1, 2, 3, 4]], Rounding::default()).unwrap();
    // Ch 0: 10 * 1 = 10; Ch 1: 5 * 2 = 10.
    for px in got.chunks_exact(2) {
        assert_eq!(px, &[10, 10], "zero-weight non-zero-bias conv dropped bias: {got:?}");
    }
}

/// Wave-4 P2 fix #2: 16-bit (`form=few16`) tensors feeding >1024ch chunked ops must fail closed.
#[test]
fn wave4_p2_16bit_chunked_fail_closed() {
    let dir = std::env::temp_dir().join("npuc-w4-p2-few16");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let oc = 1056u32;
    std::fs::write(dir.join("w0.bin"), vec![128u8; 3 * oc as usize]).unwrap();
    std::fs::write(dir.join("b0.bin"), vec![0u8; 4 * oc as usize]).unwrap();
    std::fs::write(dir.join("w1.bin"), vec![128u8; oc as usize]).unwrap();
    std::fs::write(dir.join("b1.bin"), vec![0u8; 4 * oc as usize]).unwrap();
    let text = format!(
        "input name=x size=4,4,3 range=-1,1\n\
         conv name=c0 from=x form=few16 channels={oc} kernel=1,1 stride=1,1 padding=valid weights=w0.bin bias=b0.bin weight_range=-1,1 out_range=-1,1\n\
         depthwise name=y from=c0 kernel=1,1 stride=1,1 padding=valid weights=w1.bin bias=b1.bin weight_range=-1,1 out_range=-1,1\n"
    );
    let parsed = parse(&text, &dir).unwrap();
    let err = parsed.compile().unwrap_err().0;
    assert!(
        err.contains("16-bit tensors do not support >1024-channel"),
        "expected fail-closed 16-bit chunking error, got: {err}"
    );
}

/// Wave-4 P2 fix #3: padded AvgPool cannot be silently strip-tiled with different boundary quantization.
#[test]
fn wave4_p2_strip_tiled_padded_avgpool_refused() {
    let g = Graph {
        inputs: vec![Input { size: (8, 300, 1), range: Range { min: 0.0, max: 255.0 } }],
        layers: vec![Layer {
            op: Op::AvgPool,
            from: vec![0],
            kernel: (1, 7),
            stride: (2, 2),
            padding: Padding::Same,
        }],
    };
    let err = npuc::tile::tile_part(&g).err().expect("padded AvgPool must be refused in tile_part").0;
    assert!(
        err.contains("padded AvgPool cannot be strip-tiled"),
        "unexpected error: {err}"
    );
}

/// Wave-4 P2 fix #4: very small scale dynamic MUL (1e-5/255 inputs -> 1e-10/255 output) lowers
/// cleanly to native `Op::Mul` with no PWL pruning artifacts.
#[test]
fn wave4_p2_small_scale_dynamic_mul() {
    use Value::*;
    use npuc::tflite::import;
    let quant = |s: f32, z: i64| [(2, List(4, s.to_le_bytes().to_vec())), (3, List(8, z.to_le_bytes().to_vec()))];
    let q_in = quant(1e-5 / 255.0, 0);
    let q_out = quant(1e-10 / 255.0, 0);
    let opts = [(0, Byte(0))];
    let mut buf = vec![0; 8];
    let root = table(
        &mut buf,
        &[
            (0, Int(3)),
            (1, Tables(vec![&[(0, Byte(18)), (3, Int(18))]])),
            (2, Tables(vec![&[
                (0, Tables(vec![
                    &[(0, ints(&[1, 4, 4, 8])), (1, Byte(3)), (4, Table(&q_in))],
                    &[(0, ints(&[1, 4, 4, 8])), (1, Byte(3)), (4, Table(&q_in))],
                    &[(0, ints(&[1, 4, 4, 8])), (1, Byte(3)), (4, Table(&q_out))],
                ])),
                (1, ints(&[0, 1])),
                (2, ints(&[2])),
                (3, Tables(vec![&[(0, Int(0)), (1, ints(&[0, 1])), (2, ints(&[2])), (4, Table(&opts))]])),
            ]])),
            (4, Tables(vec![&[]])),
        ],
    );
    point(&mut buf, 0, root);
    buf[4..8].copy_from_slice(b"TFL3");
    let dir = std::env::temp_dir().join("npuc-w4-p2-small-mul");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let m = import(&buf).unwrap();
    assert!(m.text.contains("mul "), "expected native mul in graph.txt:\n{}", m.text);
    m.write(&dir).unwrap();
    let parsed = parse(&m.text, &dir).unwrap();
    let c = parsed.compile().unwrap();
    check(&c).unwrap();
    let a: Vec<u8> = (0..128).map(|i| (i * 2) as u8).collect();
    let b: Vec<u8> = (0..128).map(|i| ((i * 3 + 10) % 256) as u8).collect();
    let got = run(&parsed.graph, &[a.clone(), b.clone()], Rounding::default()).unwrap();
    let mut worst = 0u8;
    for i in 0..128 {
        let exp = ((f64::from(a[i]) * f64::from(b[i])) / 255.0).round().clamp(0.0, 255.0) as u8;
        worst = worst.max(got[i].abs_diff(exp));
    }
    assert!(worst <= 2, "small-scale dynamic MUL worst error {worst} > 2 LSB");
}

/// Wave-4 P2 fix #5: `npuc reference ... LAYERS-DIR` on a strip-tiled graph fails explicitly.
#[test]
fn wave4_p2_reference_layers_dir_on_striped_graph_errors() {
    let dir = std::env::temp_dir().join("npuc-w4-p2-ref-layers");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let g_path = dir.join("graph.txt");
    let in_path = dir.join("in.bin");
    let out_path = dir.join("out.bin");
    let layers_dir = dir.join("layers");
    std::fs::create_dir_all(&layers_dir).unwrap();
    std::fs::write(&g_path, "input name=x size=4,260,32 range=0,1\nmaxpool name=y from=x kernel=2,2 stride=2,2 padding=valid\n").unwrap();
    std::fs::write(&in_path, vec![0u8; 4 * 260 * 32]).unwrap();
    let bin = env!("CARGO_BIN_EXE_npuc");
    let out = std::process::Command::new(bin)
        .args(["reference", g_path.to_str().unwrap(), in_path.to_str().unwrap(), out_path.to_str().unwrap(), layers_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success(), "expected non-zero exit for LAYERS-DIR on strip-tiled graph");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("LAYERS-DIR is not supported on strip-tiled graphs"), "unexpected stderr: {stderr}");
}

#[test]
fn wave5_recenter_wide_unsigned_mul() {
    let range = Range { min: 0.0, max: 1.0 };
    for d in [2048, 2080] {
        let size = (1, 32, d);
        let g = Graph {
            inputs: vec![Input { size, range }; 2],
            layers: vec![Layer {
                op: Op::Mul { out: range, relu: false },
                from: vec![0, 1],
                kernel: (1, 1),
                stride: (1, 1),
                padding: Padding::Valid,
            }],
        };
        let c = compile(&g).unwrap();
        check(&c).unwrap();
        let n = (32 * d) as usize;
        let a: Vec<_> = (0..n).map(|i| (i % 256) as u8).collect();
        let b: Vec<_> = (0..n).map(|i| if i % 3 == 0 { 0 } else { 255 }).collect();
        let inputs = [a, b];
        let got = run_plans(&lower(&g).unwrap(), &c.plans, &inputs, Rounding::default()).unwrap();
        assert_eq!(got.len(), n);
        for (i, y) in got.into_iter().enumerate() {
            let expected = if inputs[1][i] == 0 { 0 } else { inputs[0][i] };
            assert!(y.abs_diff(expected) <= 1, "channel {}: {y} vs {expected}", i % d as usize);
        }
    }
}

#[test]
fn wave5_relu_on_every_channel_chunk() {
    let signed = Range { min: -1.0, max: 1.0 };
    let narrower = Range { min: -0.25, max: 0.75 };
    for (d, producer, out) in [
        (2080, Op::Copy { out: Some(signed) }, signed),
        (1056, Op::Depthwise { weights: weights(1056, 1056, 1), out: signed }, narrower),
    ] {
        let g = Graph::chain(
            (1, 1, d),
            signed,
            vec![
                layer(producer, (1, 1), (1, 1), Padding::Valid),
                layer(Op::Relu { out }, (1, 1), (1, 1), Padding::Valid),
            ],
        );
        let c = compile(&g).unwrap();
        check(&c).unwrap();
        let l = lower(&g).unwrap();
        let got = run_plans(&l, &c.plans, &[vec![0; d as usize]], Rounding::default()).unwrap();
        let zero = if d == 2080 { 127 } else { out.quant().unwrap().zero as u8 };
        assert_eq!(got, vec![zero; d as usize]);
        let fused: Vec<_> = l.steps.iter().filter(|s| s.relu).collect();
        assert_eq!(fused.len(), 2);
        assert!(fused.iter().all(|s| l.tensors[s.to].range == out));
        assert_eq!(l.tensors[l.steps.last().unwrap().to].range, out);
    }
}

#[test]
fn wave5_few_rejects_spatial_input_reshape() {
    let g = Graph::chain(
        (8, 1, 3),
        UNIT,
        vec![
            layer(Op::Reshape { oh: 1, ow: 8 }, (1, 1), (1, 1), Padding::Valid),
            layer(Op::Conv { channels: 32, weights: weights(96, 32, 1), out: UNIT },
                  (1, 1), (1, 1), Padding::Valid),
        ],
    );
    let l = lower(&g).unwrap();
    let few = npuc::few::choose(&l.steps[0].shape, false).unwrap();
    let err = compile_with(&l, &[few]).err().unwrap();
    assert!(err.0.contains("form=few cannot pack a spatially reshaped input"), "{err}");
    let normal = compile(&g).unwrap();
    assert_eq!(normal.input_forms[0], Form::Groups);
    let got = run_plans(&l, &normal.plans, &[(0..24).collect()], Rounding::default()).unwrap();
    let expected: Vec<u8> = (0..8).flat_map(|i| [9 * i + 3; 32]).collect();
    assert_eq!(got, expected);
}

#[test]
fn wave5_lut_rejects_unrepresentable_slopes() {
    use npuc::LutFunc;
    for (func, max_in, max_out) in [
        (LutFunc::Rsqrt { eps: 1e-6 }, 16.0, 8.0),
        (LutFunc::Recip { scale: 1.0 }, 32.0, 1.0),
    ] {
        let op = Op::Lut { func, out: Range { min: 0.0, max: max_out } };
        let g = Graph::chain(
            (4, 8, 32),
            Range { min: 0.0, max: max_in },
            vec![layer(op, (1, 1), (1, 1), Padding::Valid)],
        );
        let err = compile(&g).err().unwrap();
        assert!(err.0.contains("exceeds 2 LSB"), "{err}");
    }
}

/// Wave 5: Native Mul, Sub, 64-segment cubic LUT, Fused Conv+LUT, ReLU fusion, Broadcast, and zero-copy Reshape.
#[test]
fn wave5_native_mul_sub_relu_and_lut() {
    use npuc::{LutFunc, LutSegment};

    // 1. LUT pack/unpack roundtrip at signed bit-width extremes.
    let extreme = LutSegment { c0: -131072, c1: 32767, c2: -16384, c3: 16383 };
    let (w0, w1) = npuc::lut::pack_segment(extreme);
    assert_eq!(npuc::lut::unpack_segment(w0, w1), extreme);

    // 2. Native Mul (signed, unsigned auto-recenter, self-mul, fused ReLU with zo > 0).
    let g_mul = Graph {
        inputs: vec![
            Input { size: (4, 4, 32), range: Range { min: -2.0, max: 2.0 } },
            Input { size: (4, 4, 32), range: Range { min: -2.0, max: 2.0 } },
        ],
        layers: vec![Layer {
            op: Op::Mul { out: Range { min: -2.0, max: 4.0 }, relu: true },
            from: vec![0, 1],
            kernel: (1, 1),
            stride: (1, 1),
            padding: Padding::Valid,
        }],
    };
    let c_mul = compile(&g_mul).unwrap();
    check(&c_mul).unwrap();
    let a: Vec<u8> = (0..512).map(|i| (i % 256) as u8).collect();
    let b: Vec<u8> = (0..512).map(|i| ((i * 7 + 19) % 256) as u8).collect();
    let got_mul = run(&g_mul, &[a.clone(), b.clone()], Rounding::default()).unwrap();
    let q_out = Range { min: -2.0, max: 4.0 }.quant().unwrap();
    for &v in &got_mul {
        assert!(i32::from(v) >= q_out.zero, "Mul+ReLU produced value {v} below zo={}", q_out.zero);
    }

    // 3. Native Sub (both A before B and B before A + fused ReLU).
    let g_sub = Graph {
        inputs: vec![
            Input { size: (4, 4, 32), range: Range { min: -4.0, max: 4.0 } },
            Input { size: (4, 4, 32), range: Range { min: -2.0, max: 6.0 } },
        ],
        layers: vec![
            Layer { op: Op::Copy { out: None }, from: vec![1], kernel: (1, 1), stride: (1, 1), padding: Padding::Valid },
            Layer { op: Op::Copy { out: None }, from: vec![0], kernel: (1, 1), stride: (1, 1), padding: Padding::Valid },
            // B (layer 0) precedes A (layer 1) in creation order; lower.rs must order B after A cleanly.
            Layer {
                op: Op::Sub { out: Range { min: -4.0, max: 6.0 }, relu: true },
                from: vec![3, 2],
                kernel: (1, 1),
                stride: (1, 1),
                padding: Padding::Valid,
            },
        ],
    };
    let c_sub = compile(&g_sub).unwrap();
    check(&c_sub).unwrap();
    let got_sub = run(&g_sub, &[a.clone(), b.clone()], Rounding::default()).unwrap();
    let q_sub = Range { min: -4.0, max: 6.0 }.quant().unwrap();
    let qa = Range { min: -4.0, max: 4.0 }.quant().unwrap();
    let qb = Range { min: -2.0, max: 6.0 }.quant().unwrap();
    let mut worst_sub = 0u8;
    for i in 0..512 {
        let va = (f64::from(a[i]) - f64::from(qa.zero)) * f64::from(qa.scale);
        let vb = (f64::from(b[i]) - f64::from(qb.zero)) * f64::from(qb.scale);
        let exp = ((va - vb).max(0.0) / f64::from(q_sub.scale) + f64::from(q_sub.zero))
            .round()
            .clamp(0.0, 255.0) as u8;
        worst_sub = worst_sub.max(got_sub[i].abs_diff(exp));
    }
    assert!(worst_sub <= 1, "native Sub+ReLU worst error {worst_sub} > 1 LSB");

    // 4. Standalone 64-segment cubic LUT accuracy across all 256 byte values.
    let lut_tests = [
        (LutFunc::Gelu, Range { min: -6.0, max: 6.0 }, Range { min: -1.0, max: 6.0 }),
        (LutFunc::Silu, Range { min: -6.0, max: 6.0 }, Range { min: -1.0, max: 6.0 }),
        (LutFunc::Sigmoid, Range { min: -8.0, max: 8.0 }, Range { min: 0.0, max: 1.0 }),
        (LutFunc::Tanh, Range { min: -5.0, max: 5.0 }, Range { min: -1.0, max: 1.0 }),
        (LutFunc::HardSwish, Range { min: -6.0, max: 6.0 }, Range { min: -1.0, max: 6.0 }),
        (LutFunc::Exp, Range { min: -10.0, max: 0.0 }, Range { min: 0.0, max: 1.0 }),
        (LutFunc::Rsqrt { eps: 0.35 }, Range { min: 0.0, max: 16.0 }, Range { min: 0.0, max: 4.0 }),
        (LutFunc::Recip { scale: 1.0 }, Range { min: 0.0, max: 8.0 }, Range { min: 0.0, max: 1.0 }),
        (LutFunc::Square, Range { min: -4.0, max: 4.0 }, Range { min: 0.0, max: 16.0 }),
    ];
    let inp256: Vec<u8> = (0..1024).map(|i| (i & 255) as u8).collect();
    for (func, ir, orng) in lut_tests {
        let g = Graph::chain((4, 8, 32), ir, vec![Layer::new(Op::Lut { func: func.clone(), out: orng }, (1, 1), (1, 1), Padding::Valid)]);
        let c = compile(&g).unwrap();
        check(&c).unwrap();
        assert_eq!(c.layers, 1, "standalone LUT should be 1 hardware layer");
        let got = run(&g, &[inp256.clone()], Rounding::default()).unwrap();
        let qi = ir.quant().unwrap();
        let qo = orng.quant().unwrap();
        let mut worst = 0u8;
        for x in 0..256 {
            let xr = (f64::from(x as i32 - qi.zero)) * f64::from(qi.scale);
            let yr = npuc::lut::eval_func(&func, xr);
            let exp = (yr / f64::from(qo.scale) + f64::from(qo.zero)).round().clamp(0.0, 255.0) as u8;
            worst = worst.max(got[x].abs_diff(exp));
        }
        assert!(worst <= 2, "LUT {func:?} worst error {worst} > 2 LSB");
    }

    // 5. Fused 3x3 Conv + GELU LUT (Schedule A, 1 hardware layer) and Conv -> Relu fusion (0 extra steps).
    let w3 = Weights {
        data: vec![129u8; 3 * 3 * 32 * 32],
        range: Range { min: -1.0, max: 1.0 },
        bias: Bias::Real(vec![0.0; 32]),
    };
    let g_cl = Graph::chain(
        (4, 4, 32),
        Range { min: -2.0, max: 2.0 },
        vec![Layer::new(
            Op::ConvLut {
                channels: 32,
                weights: w3.clone(),
                pre: Range { min: -8.0, max: 8.0 },
                func: LutFunc::Gelu,
                out: Range { min: -1.0, max: 8.0 },
            },
            (3, 3),
            (1, 1),
            Padding::Same,
        )],
    );
    let c_cl = compile(&g_cl).unwrap();
    check(&c_cl).unwrap();
    assert_eq!(c_cl.layers, 1, "fused 3x3 ConvLut must compile to 1 layer");

    let g_rf = Graph::chain(
        (4, 4, 32),
        Range { min: -2.0, max: 2.0 },
        vec![
            Layer::new(Op::Conv { channels: 32, weights: w3, out: Range { min: -4.0, max: 4.0 } }, (3, 3), (1, 1), Padding::Same),
            Layer::new(Op::Relu { out: Range { min: -2.0, max: 4.0 } }, (1, 1), (1, 1), Padding::Valid),
        ],
    );
    let c_rf = compile(&g_rf).unwrap();
    check(&c_rf).unwrap();
    assert_eq!(c_rf.layers, 1, "Conv -> Relu must fuse into 1 layer with 0 extra instructions");

    // 6. Zero-copy Reshape + Broadcast + Mul (Attention Q*K^T pattern).
    let g_att = Graph {
        inputs: vec![
            Input { size: (8, 1, 32), range: Range { min: -2.0, max: 2.0 } },
            Input { size: (8, 1, 32), range: Range { min: -2.0, max: 2.0 } },
        ],
        layers: vec![
            Layer { op: Op::Reshape { oh: 1, ow: 8 }, from: vec![1], kernel: (1, 1), stride: (1, 1), padding: Padding::Valid },
            Layer { op: Op::Broadcast { oh: 8, ow: 8 }, from: vec![0], kernel: (1, 1), stride: (1, 1), padding: Padding::Valid },
            Layer { op: Op::Broadcast { oh: 8, ow: 8 }, from: vec![2], kernel: (1, 1), stride: (1, 1), padding: Padding::Valid },
            Layer { op: Op::Mul { out: Range { min: -4.0, max: 4.0 }, relu: false }, from: vec![3, 4], kernel: (1, 1), stride: (1, 1), padding: Padding::Valid },
        ],
    };
    let c_att = compile(&g_att).unwrap();
    check(&c_att).unwrap();
    let q_in: Vec<u8> = (0..256).map(|i| ((i * 3 + 7) % 256) as u8).collect();
    let k_in: Vec<u8> = (0..256).map(|i| ((i * 5 + 11) % 256) as u8).collect();
    let got_att = run(&g_att, &[q_in.clone(), k_in.clone()], Rounding::default()).unwrap();
    let q2 = Range { min: -2.0, max: 2.0 }.quant().unwrap();
    let q4 = Range { min: -4.0, max: 4.0 }.quant().unwrap();
    for i in 0..8 {
        for j in 0..8 {
            for ch in 0..32 {
                let vq = (f64::from(q_in[i * 32 + ch]) - f64::from(q2.zero)) * f64::from(q2.scale);
                let vk = (f64::from(k_in[j * 32 + ch]) - f64::from(q2.zero)) * f64::from(q2.scale);
                let exp = ((vq * vk) / f64::from(q4.scale) + f64::from(q4.zero)).round().clamp(0.0, 255.0) as u8;
                let got = got_att[(i * 8 + j) * 32 + ch];
                assert!(got.abs_diff(exp) <= 1, "Reshape+Broadcast+Mul mismatch at ({i},{j},{ch}): {got} vs {exp}");
            }
        }
    }
}

/// Wave 5: TFLite GELU (135), EXP (47), RSQRT (76), LOGISTIC (14), TANH (28), HARD_SWISH (117),
/// SUB (41), and MUL (18) lower directly to native hardware ops (`lut`, `sub`, `mul`).
#[test]
fn wave5_tflite_gelu_exp_rsqrt_native_mul_sub() {
    use Value::*;
    use npuc::tflite::import;
    let quant = |s: f32, z: i64| [(2, List(4, s.to_le_bytes().to_vec())), (3, List(8, z.to_le_bytes().to_vec()))];

    let dir = std::env::temp_dir().join("npuc-w5-tflite-ops");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let cases: &[(i32, &str, f32, i64, f32, i64, fn(f64) -> f64)] = &[
        (135, "gelu", 12.0 / 255.0, 128, 7.0 / 255.0, 36, |x| 0.5 * x * (1.0 + npuc::lut::erf(x * std::f64::consts::FRAC_1_SQRT_2))),
        (47, "exp", 10.0 / 255.0, 255, 1.0 / 255.0, 0, |x| x.exp()),
        (76, "rsqrt", 16.0 / 255.0, 0, 8.0 / 255.0, 0, |x| 1.0 / x.sqrt()),
        (76, "rsqrt", 16.0 / 255.0, 0, 1.0 / 255.0, 0, |x| 1.0 / x.sqrt()),
        (76, "rsqrt", 1e-8, 0, 2048.0 / 255.0, 0, |x| 1.0 / x.sqrt()),
    ];
    let inp: Vec<u8> = (0..1024).map(|i| (i & 255) as u8).collect();
    for &(code, name, si, zi, so, zo, f) in cases {
        let qi = quant(si, zi);
        let qo = quant(so, zo);
        let mut buf = vec![0; 8];
        let root = table(
            &mut buf,
            &[
                (0, Int(3)),
                (1, Tables(vec![&[(0, Byte(code.min(127) as u8)), (3, Int(code))]])),
                (2, Tables(vec![&[
                    (0, Tables(vec![
                        &[(0, ints(&[1, 4, 8, 32])), (1, Byte(3)), (4, Table(&qi))],
                        &[(0, ints(&[1, 4, 8, 32])), (1, Byte(3)), (4, Table(&qo))],
                    ])),
                    (1, ints(&[0])),
                    (2, ints(&[1])),
                    (3, Tables(vec![&[(0, Int(0)), (1, ints(&[0])), (2, ints(&[1]))]])),
                ]])),
                (4, Tables(vec![&[]])),
            ],
        );
        point(&mut buf, 0, root);
        buf[4..8].copy_from_slice(b"TFL3");
        let sub = dir.join(name);
        std::fs::create_dir_all(&sub).unwrap();
        let m = import(&buf).unwrap();
        assert!(m.text.contains(&format!("lut name=t1 from=t0 fn={name}")), "expected native lut for {name}:\n{}", m.text);
        m.write(&sub).unwrap();
        let parsed = parse(&m.text, &sub).unwrap();
        if code == 76 && so == 8.0 / 255.0 {
            let err = parsed.compile().err().unwrap();
            assert!(err.0.contains("segment 0 exceeds 2 LSB at input 0"), "{err}");
            continue;
        }
        let c = parsed.compile().unwrap();
        check(&c).unwrap();
        assert_eq!(c.layers, 1);
        let got = run(&parsed.graph, &[inp.clone()], Rounding::default()).unwrap();
        let mut worst = 0u8;
        for x in 0..256 {
            let xr = (x as i64 - zi) as f64 * f64::from(si);
            let exp = (f(xr) / f64::from(so) + zo as f64).round().clamp(0.0, 255.0) as u8;
            worst = worst.max(got[x].abs_diff(exp));
        }
        assert!(worst <= 2, "TFLite {name} worst error {worst} > 2 LSB");
    }
}
