// SPDX-License-Identifier: AGPL-3.0-only
//! A small text format for graphs. See README.md.

use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;

use crate::graph::{Bias, Graph, Layer, Op, Padding, Range, Weights};
use crate::few::{self, Few};
use crate::plan::{LayerPlan, ONE, Schedule};
use crate::{Error, Result, fail};

/// A graph, and a plan for every layer that names one.
pub struct Parsed {
    pub graph: Graph,
    pub plans: Vec<Option<LayerPlan>>,
}

struct Fields<'a>(HashMap<&'a str, &'a str>);

impl<'a> Fields<'a> {
    fn new(words: impl Iterator<Item = &'a str>) -> Result<Self> {
        let mut m = HashMap::new();
        for w in words {
            let Some((k, v)) = w.split_once('=') else { fail!("\"{w}\" is not name=value") };
            if m.insert(k, v).is_some() {
                fail!("{k} is given twice");
            }
        }
        Ok(Fields(m))
    }

    fn take(&mut self, name: &str) -> Result<&'a str> {
        self.0.remove(name).ok_or_else(|| Error(format!("{name}= is missing")))
    }

    fn list<T: FromStr>(&mut self, name: &str, n: usize) -> Result<Vec<T>> {
        let text = self.take(name)?;
        let v: Vec<T> = text.split(',').filter_map(|x| x.parse().ok()).collect();
        if v.len() != n || text.split(',').count() != n {
            fail!("{name}={text}: expected {n} numbers with commas");
        }
        Ok(v)
    }

    fn range(&mut self, name: &str) -> Result<Range> {
        let v = self.list(name, 2)?;
        Ok(Range { min: v[0], max: v[1] })
    }

    fn done(&self) -> Result<()> {
        match self.0.keys().next() {
            Some(k) => fail!("unknown field {k}"),
            None => Ok(()),
        }
    }
}

fn read(dir: &Path, name: &str) -> Result<Vec<u8>> {
    std::fs::read(dir.join(name)).map_err(|e| Error(format!("{name}: {e}")))
}

fn plan(text: &str) -> Result<LayerPlan> {
    let mut w = text.split(',');
    let schedule = match w.next() {
        Some("A") => Schedule::A,
        Some("B") => Schedule::B,
        Some("C") => Schedule::C,
        Some("D") => Schedule::D,
        Some("few") => Schedule::Few,
        Some("single") => Schedule::Single,
        _ => fail!("plan={text}: must start with A, B, C, D, few or single"),
    };
    let n: Vec<u32> = w.filter_map(|x| x.parse().ok()).collect();
    if schedule == Schedule::Few {
        let [nx, xt, yt, nin, nout, unit @ 0..=1, wide @ 0..=1, yt2, nin2, nout2] = n[..] else {
            fail!("plan={text}: expected 10 numbers after few");
        };
        let few = Some(Few { xt, unit: unit == 1, yt: yt2, nin: nin2, nout: nout2 });
        return Ok(LayerPlan { schedule, nx, yt, nin, nout, wide: wide == 1, few, ..ONE });
    }
    // The parts in x came later; without them it is one.
    let (n, nx) = match n[..] {
        [ref n @ .., nx] if n.len() == 10 => (n, nx),
        _ => (&n[..], 1),
    };
    let [g, nt, yt, q, r, nin, nw, nout, wide @ 0..=1, round @ 0..=1] = *n else {
        fail!("plan={text}: expected 10 or 11 numbers after the schedule");
    };
    let (wide, round) = (wide == 1, round == 1);
    Ok(LayerPlan { schedule, g, nt, yt, nx, q, r, nin, nw, nout, wide, round, few: None })
}

/// The text of a plan, as [`parse`] reads it.
pub fn plan_text(p: &LayerPlan) -> String {
    let s = match p.schedule {
        Schedule::A => "A",
        Schedule::B => "B",
        Schedule::C => "C",
        Schedule::D => "D",
        Schedule::Few => "few",
        Schedule::Single => "single",
    };
    let LayerPlan { g, nt, yt, nx, q, r, nin, nw, nout, .. } = p;
    let (wide, round) = (u32::from(p.wide), u32::from(p.round));
    if let Some(f) = &p.few {
        let unit = u32::from(f.unit);
        return format!(
            "{s},{nx},{},{yt},{nin},{nout},{unit},{wide},{},{},{}",
            f.xt, f.yt, f.nin, f.nout
        );
    }
    format!("{s},{g},{nt},{yt},{q},{r},{nin},{nw},{nout},{wide},{round},{nx}")
}

fn weights(f: &mut Fields, dir: &Path) -> Result<Weights> {
    let data = read(dir, f.take("weights")?)?;
    let raw = read(dir, f.take("bias")?)?;
    let (words, rest) = raw.as_chunks::<4>();
    if !rest.is_empty() {
        fail!("the bias file is not a list of 32 bit numbers");
    }
    let bias = if f.0.contains_key("bias_range") {
        let values = words.iter().map(|b| i32::from_le_bytes(*b)).collect();
        Bias::Scaled { values, range: f.range("bias_range")? }
    } else {
        Bias::Real(words.iter().map(|b| f32::from_le_bytes(*b).into()).collect())
    };
    Ok(Weights { data, range: f.range("weight_range")?, bias })
}

fn layer(kind: &str, f: &mut Fields, dir: &Path) -> Result<Layer> {
    let op = match kind {
        "conv" => Op::Conv {
            channels: f.list("channels", 1)?[0],
            weights: weights(f, dir)?,
            out: f.range("out_range")?,
        },
        "depthwise" => Op::Depthwise { weights: weights(f, dir)?, out: f.range("out_range")? },
        "maxpool" => Op::MaxPool,
        _ => fail!("unknown operation {kind}"),
    };
    let (k, s) = (f.list("kernel", 2)?, f.list("stride", 2)?);
    let padding = match f.take("padding")? {
        "same" => Padding::Same,
        "valid" => Padding::Valid,
        p => fail!("padding={p}: must be same or valid"),
    };
    Ok(Layer { op, kernel: (k[0], k[1]), stride: (s[0], s[1]), padding })
}

/// Parse a graph. Files with weights are searched in `dir`.
pub fn parse(text: &str, dir: &Path) -> Result<Parsed> {
    let mut input = None;
    let mut few = false;
    let (mut layers, mut plans) = (Vec::new(), Vec::new());
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("");
        let mut words = line.split_whitespace();
        let Some(kind) = words.next() else { continue };
        let mut one = || -> Result<()> {
            let mut f = Fields::new(words.by_ref())?;
            if kind == "input" {
                if input.is_some() {
                    fail!("a second input");
                }
                let s = f.list("size", 3)?;
                input = Some(((s[0], s[1], s[2]), f.range("range")?));
            } else {
                let p = f.0.remove("plan").map(plan).transpose()?;
                match f.0.remove("form") {
                    None | Some("normal") => {}
                    Some("few") if plans.is_empty() && p.is_none() => few = true,
                    _ => fail!("form= must be normal, or few for the first layer without plan="),
                }
                plans.push(p);
                layers.push(layer(kind, &mut f, dir)?);
            }
            f.done()
        };
        one().map_err(|e| Error(format!("line {}: {e}", n + 1)))?;
    }
    let Some((input, range)) = input else { fail!("there is no input line") };
    let graph = Graph { input, range, layers };
    if few {
        plans[0] = Some(few::choose(&graph.shapes()?[0], &graph.layers[0].op)?);
    }
    Ok(Parsed { graph, plans })
}
