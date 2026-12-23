// SPDX-License-Identifier: AGPL-3.0-only
//! The free decisions of the compiler, their limits and a simple choice.
//!
//! The limits are the largest values in the table "Limits seen in samples" of the
//! format description. They are not known to be the limits of the hardware.

use crate::graph::{Op, Shape};
use crate::{Result, fail, up};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    A,
    B,
    C,
    /// Depthwise convolution and max pooling have only one.
    Single,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerPlan {
    pub schedule: Schedule,
    /// depth groups taken at once: 1 or 2
    pub g: u32,
    /// parts in output depth
    pub nt: u32,
    /// output rows of one part
    pub yt: u32,
    /// schedule B: depth steps and kernel rows in one piece
    pub q: u32,
    pub r: u32,
    /// buffers for input, weights and output
    pub nin: u32,
    pub nw: u32,
    pub nout: u32,
    /// one more output column than needed; not for the last layer
    pub wide: bool,
    /// one part, stride above kernel: round the input rows up to the stride
    pub round: bool,
}

/// Sizes that follow from the shape and the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    /// output width with the extra column
    pub ow: u32,
    /// output parts in y
    pub ny: u32,
    /// input parts in y, and rows of one
    pub my: u32,
    pub rows: u32,
    /// width of the window
    pub window: u32,
    pub bottom: u32,
    pub right: u32,
    /// depthwise: columns at once
    pub e: u32,
}

impl Geometry {
    /// Rows that the layer writes. Can be more than the output has.
    pub fn written(&self, p: &LayerPlan) -> u32 {
        self.ny * p.yt
    }
}

pub fn geometry(s: &Shape, op: &Op, p: &LayerPlan) -> Result<Geometry> {
    if p.yt == 0 || p.yt > s.oh {
        fail!("{} output rows in one part, the output has {}", p.yt, s.oh);
    }
    let ow = s.ow + u32::from(p.wide);
    let window = (ow - 1) * s.sw + s.kw;
    let right = (window - s.left.min(window)).saturating_sub(s.w);
    let full = (s.oh - 1) * s.sh + s.kh;
    let mut ny = up(s.oh, p.yt);
    let mut rows = if ny == 1 { full } else { (p.yt - 1) * s.sh + s.kh };
    let mut e = 1;
    let my;
    let read;
    if matches!(op, Op::Conv { .. }) {
        my = ny;
        read = (ny * p.yt - 1) * s.sh + s.kh;
    } else {
        if ny > 1 || p.round {
            rows = up(rows, s.sh) * s.sh;
        }
        my = up(full, rows);
        ny = ny.max(((my * rows - s.kh) / s.sh + 1) / p.yt);
        read = my * rows;
        if matches!(op, Op::Depthwise { .. }) && ow.is_multiple_of(2) && s.sw == 1 {
            e = 2;
        }
    }
    let bottom = read.saturating_sub(s.top + s.h);
    if right > 63 || s.left > 63 || bottom > 255 || s.top > 255 {
        fail!("too much padding");
    }
    // Rows from the first part to the second one, without the padding at the top.
    if my > 1 {
        let step = if matches!(op, Op::Conv { .. }) { p.yt * s.sh } else { rows };
        if s.top > step || s.top >= rows {
            fail!("too much padding at the top for parts of {} rows", p.yt);
        }
    }
    Ok(Geometry { ow, ny, my, rows, window, bottom, right, e })
}

fn within(what: &str, value: u32, limit: u32) -> Result<()> {
    if value > limit {
        fail!("{what} is {value}, the largest known value is {limit}");
    }
    Ok(())
}

fn buffers(what: &str, n: u32, most: u32, fit: u32) -> Result<()> {
    if n == 0 || n > most.min(fit) {
        fail!("{n} {what} buffers, possible are 1 to {}", most.min(fit));
    }
    Ok(())
}

/// Refuse a plan that is not covered by the format description.
pub fn check(s: &Shape, op: &Op, p: &LayerPlan) -> Result<Geometry> {
    let z = geometry(s, op, p)?;
    let (d, o, k) = (s.groups_in(), s.groups_out(), s.k());
    let (n, input) = (z.ow * p.yt, z.rows * z.window);
    match op {
        Op::Conv { .. } => {
            let dn = d / p.g.max(1);
            if !(p.g == 1 || p.g == 2 && d % 2 == 0) {
                fail!("g = {} with {d} depth groups", p.g);
            }
            if p.nt == 0 || o % p.nt != 0 {
                fail!("{} parts of {o} output groups", p.nt);
            }
            if p.round {
                fail!("rounded input rows are not for convolution");
            }
            let t = o / p.nt;
            let ws = k * d * t * 32;
            let (inputs, chunk, slots, most_w, lim) = match p.schedule {
                Schedule::C if k * dn != 1 || p.nt != 1 => {
                    fail!("schedule C needs a 1x1 kernel, one depth step and one part in depth")
                }
                Schedule::A if k * dn == 1 => fail!("schedule A needs at least two steps"),
                Schedule::A => (input * d, ws, 2048, 64, (1024, 1920, 205)),
                Schedule::C => (input * d, ws, 2048, 59, (510, 352, 982)),
                Schedule::B => {
                    if k * dn == 1 {
                        fail!("schedule B needs at least two steps");
                    }
                    if p.q == 0 || p.r == 0 || !dn.is_multiple_of(p.q) || !s.kh.is_multiple_of(p.r) {
                        fail!("q = {} and r = {} do not divide {dn} and {}", p.q, p.r, s.kh);
                    }
                    let chunk = 32 * p.g * t * s.kw * p.r * p.q;
                    (input * p.g * p.q, chunk, 1024, 59, (980, 960, 409))
                }
                Schedule::Single => fail!("a convolution needs schedule A, B or C"),
            };
            if p.schedule != Schedule::B && (p.q, p.r) != (1, 1) {
                fail!("q and r are only for schedule B");
            }
            within("the window width", z.window, most_w)?;
            within("the input of one part (slots)", inputs, lim.0)?;
            within("one piece of weights (slots)", chunk, lim.1)?;
            within("the output of one part with the bias (slots)", n * t + o, lim.2)?;
            buffers("input", p.nin, 8, 1024 / inputs)?;
            buffers("weight", p.nw, 8, slots / chunk)?;
            let fit = if p.schedule == Schedule::C { 1024 / (n * t + o) } else { 1 };
            buffers("output", p.nout, 4, fit)?;
        }
        _ => {
            if (p.schedule, p.g, p.nt, p.q, p.r) != (Schedule::Single, 1, 1, 1, 1) {
                fail!("this operation has no schedules or parts in depth");
            }
            if p.round && !(z.ny == 1 && s.kh < s.sh && z.rows < s.h) {
                fail!("rounded input rows need one part and a stride above the kernel");
            }
            let depthwise = matches!(op, Op::Depthwise { .. });
            let (inputs, most, room) =
                if depthwise { (input * z.e, 966, 495) } else { (input, 1024, 504) };
            within("the number of depth groups", d, 8)?;
            within("the window width", z.window, 85)?;
            within("the input of one part (slots)", inputs, most)?;
            within("the output of one part (slots)", n, room)?;
            buffers("input", p.nin, 16, 2048 / inputs)?;
            if depthwise {
                buffers("weight", p.nw, 8, 2048 / (k * z.e))?;
                buffers("output", p.nout, 8, 1024 / n)?;
                if (d * z.ny) % p.nout != 0 {
                    fail!("{} output buffers for {} parts", p.nout, d * z.ny);
                }
            } else {
                buffers("output", p.nout, 16, 1024 / n)?;
                if p.nw != 1 {
                    fail!("pooling has no weights");
                }
            }
        }
    }
    Ok(z)
}

fn divisors(n: u32) -> impl Iterator<Item = u32> {
    (1..=n).filter(move |x| n.is_multiple_of(*x))
}

/// Call `f` for every allowed plan of a layer with the given buffer numbers;
/// `None` asks for the largest ones only.
fn visit(s: &Shape, op: &Op, last: bool, all_buffers: bool, f: &mut dyn FnMut(LayerPlan, Geometry)) {
    let mut shapes = Vec::new();
    let base = LayerPlan {
        schedule: Schedule::Single,
        g: 1,
        nt: 1,
        yt: 1,
        q: 1,
        r: 1,
        nin: 1,
        nw: 1,
        nout: 1,
        wide: false,
        round: false,
    };
    let (d, o) = (s.groups_in(), s.groups_out());
    for yt in 1..=s.oh {
        // Two values that give the same number of parts differ only in rows
        // nobody needs, but the stock compiler can choose any of them.
        for wide in [false, true] {
            if wide && last {
                continue;
            }
            let p = LayerPlan { yt, wide, ..base };
            if !matches!(op, Op::Conv { .. }) {
                shapes.push(p);
                shapes.push(LayerPlan { round: true, ..p });
                continue;
            }
            for g in [1, 2].into_iter().filter(|g| d % g == 0) {
                for nt in divisors(o) {
                    let p = LayerPlan { g, nt, ..p };
                    shapes.push(LayerPlan { schedule: Schedule::C, ..p });
                    shapes.push(LayerPlan { schedule: Schedule::A, ..p });
                    for q in divisors(d / g) {
                        for r in divisors(s.kh) {
                            shapes.push(LayerPlan { schedule: Schedule::B, q, r, ..p });
                        }
                    }
                }
            }
        }
    }
    for p in shapes {
        if check(s, op, &p).is_err() {
            continue;
        }
        let most = |set: &dyn Fn(u32) -> LayerPlan| {
            (1..=16).rev().find(|&n| check(s, op, &set(n)).is_ok()).unwrap_or(1)
        };
        let nin = most(&|nin| LayerPlan { nin, ..p });
        let nw = most(&|nw| LayerPlan { nw, ..p });
        let nout = most(&|nout| LayerPlan { nout, ..p });
        let from = |n| if all_buffers { 1 } else { n };
        for nin in from(nin)..=nin {
            for nw in from(nw)..=nw {
                for nout in from(nout)..=nout {
                    let p = LayerPlan { nin, nw, nout, ..p };
                    if let Ok(z) = check(s, op, &p) {
                        f(p, z);
                    }
                }
            }
        }
    }
}

/// Every plan that [`check`] accepts. For tests: there can be many.
pub fn all(s: &Shape, op: &Op, last: bool) -> Vec<LayerPlan> {
    let mut v = Vec::new();
    visit(s, op, last, true, &mut |p, _| v.push(p));
    v
}

/// The plan with the fewest parts; then the one that can load ahead.
pub fn choose(s: &Shape, op: &Op) -> Result<LayerPlan> {
    let mut best: Option<(u32, LayerPlan)> = None;
    visit(s, op, true, false, &mut |p, z| {
        let mut cost = 1000 * p.nt * z.ny.max(z.my) + p.q * p.r;
        cost += 300 * u32::from(p.schedule == Schedule::B);
        cost += 200 * (u32::from(p.nin < 2) + u32::from(p.nw < 2 && !matches!(op, Op::MaxPool)));
        cost += 100 * u32::from((p.g == 2) != (s.groups_in() == 2 && matches!(op, Op::Conv { .. })));
        // Same number of parts: take equal ones, not a small last one.
        cost += p.yt * z.ny - s.oh.min(p.yt * z.ny) + u32::from(p.round);
        if best.is_none_or(|(c, _)| cost < c) {
            best = Some((cost, p));
        }
    });
    match best {
        Some((_, p)) => Ok(p),
        None => {
            // Say why with the smallest parts.
            let o = s.groups_out();
            let conv = matches!(op, Op::Conv { .. });
            let p = LayerPlan {
                schedule: if !conv {
                    Schedule::Single
                } else if s.k() * s.groups_in() == 1 {
                    Schedule::C
                } else {
                    Schedule::B
                },
                g: 1,
                nt: if conv && s.k() * s.groups_in() > 1 { o } else { 1 },
                yt: 1,
                q: 1,
                r: 1,
                nin: 1,
                nw: 1,
                nout: 1,
                wide: false,
                round: false,
            };
            match check(s, op, &p) {
                Err(e) => Err(e),
                Ok(_) => fail!("no plan inside the known limits"),
            }
        }
    }
}
