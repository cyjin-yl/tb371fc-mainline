// SPDX-License-Identifier: AGPL-3.0-only
//! A two-head, two-token sliding attention window. Each invocation consumes one
//! embedding and the previous K/V per layer, then returns y and the updated K/V.
//! Use npuc check --feedback to pass these bytes to the next invocation.
use npuc::Range;
use npuc::reference::{Rounding, run_plans};
use npuc::text::parse;
use std::{fmt::Write, fs, path::Path};

const D: usize = 32;
const HEAD: usize = 16;
type Vector = [f32; D];
const STATE: Range = Range { min: -2., max: 2. };

// Fixed, independently seeded projections shared between both precision runs.
fn weight(id: usize, i: usize, j: usize) -> f32 {
    let mut x = (id * 1024 + i * D + j + 1) as u32;
    x = (x ^ (x >> 16)).wrapping_mul(0x7feb352d);
    x = (x ^ (x >> 15)).wrapping_mul(0x846ca68b);
    ((x >> 24) as f32 - 128.) / 1024.
}

fn project(x: &Vector, id: usize) -> Vector {
    std::array::from_fn(|j| (0..D).map(|i| x[i] * weight(id, i, j)).sum())
}

// Independent FP32 reference. None of these operations run during NPU decode.
fn block(x: Vector, id: usize, past: Option<(Vector, Vector)>) -> (Vector, Vector, Vector) {
    let rms = (x.iter().map(|x| x * x).sum::<f32>() / D as f32 + 0.25).sqrt();
    let norm = x.map(|v| v / rms);
    let q = project(&norm, id);
    let k = project(&norm, id + 1);
    let v = project(&norm, id + 2);
    let mut context = v;
    if let Some((pk, pv)) = past {
        for h in (0..D).step_by(HEAD) {
            let score = |key: &Vector| {
                (h..h + HEAD).map(|i| q[i] * key[i]).sum::<f32>() / (HEAD as f32).sqrt()
            };
            let (a, b) = (score(&k).exp(), score(&pk).exp());
            for i in h..h + HEAD {
                context[i] = (a * v[i] + b * pv[i]) / (a + b);
            }
        }
    }
    let attention = project(&context, id + 3);
    let res = std::array::from_fn(|i| x[i] + attention[i]);
    let act = project(&res, id + 4).map(|v| v / (1. + (-v).exp()));
    let ff = project(&act, id + 5);
    (std::array::from_fn(|i| res[i] + ff[i]), k, v)
}

fn graph(dir: &Path, layers: usize, wide: bool) -> String {
    let mut g = String::new();
    if wide {
        g.push_str("a16w8\n");
    }
    let mut names = vec!["x".to_string()];
    for i in 0..layers {
        names.extend([format!("pk{i}"), format!("pv{i}")]);
    }
    for name in &names {
        writeln!(g, "input name={name} size=1,1,{D} range=-2,2").unwrap();
    }
    fs::write(dir.join("zero"), [0u8; 4 * D]).unwrap();
    let mut last = String::from("x");
    let mut cache = Vec::new();
    for i in 0..layers {
        let dense = |g: &mut String, dst: &str, src: &str, proj: usize, range: &str| {
            let mut data = Vec::with_capacity(D * D);
            for a in 0..D {
                for b in 0..D {
                    data.push(match proj {
                        6 => 1,                              // broadcast mean square
                        7 => u8::from(a / HEAD == b / HEAD), // per-head reduction and broadcast
                        _ => (weight(6 * i + proj, a, b) * 1024. + 128.) as u8,
                    });
                }
            }
            let wr = match proj {
                6 => "0,7.96875",
                7 => "0,63.75",
                _ => "-0.125,0.1240234375",
            };
            fs::write(dir.join(dst), data).unwrap();
            writeln!(g,"conv from={src} name={dst} kernel=1,1 stride=1,1 padding=valid channels={D} weights={dst} bias=zero weight_range={wr} out_range={range}").unwrap();
        };
        writeln!(g, "mul from={last},{last} name=sq{i} out_range=0,4").unwrap();
        dense(&mut g, &format!("mean{i}"), &format!("sq{i}"), 6, "0,4");
        writeln!(
            g,
            "lut from=mean{i} name=inv{i} fn=rsqrt eps=0.25 out_range=0,2"
        )
        .unwrap();
        writeln!(g, "mul from={last},inv{i} name=norm{i} out_range=-2,2").unwrap();
        for (p, name) in ["q", "k", "v"].iter().enumerate() {
            dense(
                &mut g,
                &format!("{name}{i}"),
                &format!("norm{i}"),
                p,
                "-2,2",
            );
        }
        // softmax([a,b])[0] = sigmoid(a-b). No score matrix or cache re-projection.
        writeln!(g, "sub from=k{i},pk{i} name=dk{i} out_range=-2,2").unwrap();
        writeln!(g, "mul from=q{i},dk{i} name=dot{i} out_range=-2,2").unwrap();
        dense(&mut g, &format!("score{i}"), &format!("dot{i}"), 7, "-2,2");
        writeln!(g, "lut from=score{i} name=p{i} fn=sigmoid out_range=0,1").unwrap();
        writeln!(g, "sub from=v{i},pv{i} name=dv{i} out_range=-2,2").unwrap();
        writeln!(g, "mul from=dv{i},p{i} name=att{i} out_range=-2,2").unwrap();
        writeln!(g, "add from=att{i},pv{i} name=ctx{i} out_range=-2,2").unwrap();
        dense(&mut g, &format!("o{i}"), &format!("ctx{i}"), 3, "-2,2");
        writeln!(g, "add from={last},o{i} name=res{i} out_range=-2,2").unwrap();
        dense(&mut g, &format!("hidden{i}"), &format!("res{i}"), 4, "-2,2");
        writeln!(g, "lut from=hidden{i} name=act{i} fn=silu out_range=-2,2").unwrap();
        dense(&mut g, &format!("ff{i}"), &format!("act{i}"), 5, "-2,2");
        writeln!(g, "add from=res{i},ff{i} name=y{i} out_range=-2,2").unwrap();
        last = format!("y{i}");
        cache.extend([format!("k{i}"), format!("v{i}")]);
    }
    writeln!(g, "concat from={last},{}", cache.join(",")).unwrap();
    g
}

fn main() {
    let root = std::env::args().nth(1).expect("transformer_kv OUT-DIR");
    for layers in [1, 2] {
        let mut previous = std::array::from_fn(|i| (i as f32 * 0.72).sin());
        let mut x = std::array::from_fn(|i| (i as f32 * 0.43).cos());
        let mut inputs = vec![x];
        for i in 0..layers {
            let (y, k, v) = block(previous, 6 * i, None);
            previous = y;
            inputs.extend([k, v]);
            x = block(x, 6 * i, Some((k, v))).0;
        }
        for wide in [false, true] {
            let tag = format!("kv{layers}_{}", if wide { 16 } else { 8 });
            let dir = Path::new(&root).join(&tag);
            fs::create_dir_all(&dir).unwrap();
            let g = graph(&dir, layers, wide);
            fs::write(dir.join("graph.txt"), &g).unwrap();
            let parsed = parse(&g, &dir).unwrap();
            let c = parsed.compile().unwrap();
            let q = if wide { STATE.quant16() } else { STATE.quant() }.unwrap();
            let mut data = Vec::new();
            for (i, vector) in inputs.iter().enumerate() {
                let mut raw = Vec::new();
                for &v in vector {
                    let code = (v / q.scale).round() as i32 + q.zero;
                    if wide {
                        raw.extend((code.clamp(0, 65535) as u16).to_le_bytes());
                    } else {
                        raw.push(code.clamp(0, 255) as u8);
                    }
                }
                fs::write(dir.join(format!("in{i}")), &raw).unwrap();
                data.push(raw);
            }
            let (l, plans) = parsed.steps().unwrap();
            let out = run_plans(&l, &plans, &data, Rounding::default()).unwrap();
            let (mut dot, mut aa, mut bb, mut max) = (0., 0., 0., 0f32);
            for (i, &a) in x.iter().enumerate() {
                let code = if wide {
                    u16::from_le_bytes([out[2 * i], out[2 * i + 1]]) as i32
                } else {
                    out[i] as i32
                };
                let b = (code - q.zero) as f32 * q.scale;
                dot += a * b;
                aa += a * a;
                bb += b * b;
                max = max.max((a - b).abs());
            }
            println!(
                "{tag} {:016x} {} layers cosine={:.9} max_abs={max:.9}",
                c.hash(),
                c.layers,
                dot / (aa * bb).sqrt()
            );
        }
    }
}
