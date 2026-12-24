// SPDX-License-Identifier: AGPL-3.0-only
//! The free decisions of the compiler, their limits and a simple choice.
//!
//! The limits are those of the format description: the sizes of the local
//! memories (table "Limits"), and the largest window widths and numbers of parts
//! in samples. They are not known to be the limits of the hardware.

use crate::few::{self, Few};
use crate::graph::{Op, Shape};
use crate::{Result, fail, up};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    A,
    B,
    C,
    D,
    /// Two layers for a first convolution with few input channels.
    Few,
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
    /// parts in x
    pub nx: u32,
    /// schedule B: depth steps and kernel rows in one piece
    pub q: u32,
    pub r: u32,
    /// buffers for input, weights and output
    pub nin: u32,
    pub nw: u32,
    pub nout: u32,
    /// one more output column than needed; only with one part in x and not for
    /// the last layer
    pub wide: bool,
    /// one part, stride above kernel: round the input rows up to the stride
    pub round: bool,
    /// only for the form for few channels
    pub few: Option<Few>,
}

/// Sizes that follow from the shape and the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    /// output columns of one part
    pub ow: u32,
    /// output columns in memory: all parts. Can be more than the output has.
    pub ox: u32,
    /// output parts in y
    pub ny: u32,
    /// input parts in y, and rows of one
    pub my: u32,
    pub rows: u32,
    /// Rows that the layer writes. Can be more than the output has.
    pub written: u32,
    /// width of the window of one part
    pub window: u32,
    pub bottom: u32,
    pub right: u32,
    /// depthwise: columns at once
    pub e: u32,
}

pub fn geometry(s: &Shape, op: &Op, p: &LayerPlan) -> Result<Geometry> {
    if p.yt == 0 || p.yt > s.oh {
        fail!("{} output rows in one part, the output has {}", p.yt, s.oh);
    }
    if p.nx == 0 || p.nx > s.ow {
        fail!("{} parts in x, the output has {} columns", p.nx, s.ow);
    }
    if p.wide && p.nx > 1 {
        fail!("an extra column needs one part in x");
    }
    let ow = up(s.ow + u32::from(p.wide), p.nx);
    let ox = ow * p.nx;
    if ox - s.ow >= ow && p.nx > 1 {
        fail!("{} parts of {ow} columns: the last one has nothing to do", p.nx);
    }
    let window = (ow - 1) * s.sw + s.kw;
    let right = ((ox - 1) * s.sw + s.kw).saturating_sub(s.left + s.w);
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
        let two = ow.is_multiple_of(2) && s.sw == 1 && rows * window * 2 <= 1024;
        if two && matches!(op, Op::Depthwise { .. }) {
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
    // The same in x.
    if p.nx > 1 && (s.left > ow * s.sw || s.left >= window || right >= window) {
        fail!("too much padding at the side for parts of {ow} columns");
    }
    Ok(Geometry { ow, ox, ny, my, rows, written: ny * p.yt, window, bottom, right, e })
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
    within("the width of the input", s.w, 224)?;
    if p.schedule == Schedule::Few {
        return few::check(s, op, p);
    }
    if p.few.is_some() {
        fail!("this schedule is not the form for few channels");
    }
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
            let small = matches!(p.schedule, Schedule::C | Schedule::D);
            if small != (k * dn == 1) {
                fail!("schedules C and D are for one step of kernel and depth, A and B for more");
            }
            // Input of one part, one piece of weights, room for weights, and what
            // has to fit beside or instead of the other half of the weights.
            let kept = 5 * n * t + 4 * o;
            let (inputs, chunk, slots, (sums, most), most_w, most_nx) = match p.schedule {
                Schedule::A => (input * d, ws, 2048, (kept, 1024), 179, 107),
                Schedule::C => (input * d, ws, 2048, (n * t + o, 1024), 217, 22),
                Schedule::B => {
                    if p.q == 0 || p.r == 0 || !dn.is_multiple_of(p.q) || !s.kh.is_multiple_of(p.r) {
                        fail!("q = {} and r = {} do not divide {dn} and {}", p.q, p.r, s.kh);
                    }
                    let chunk = 32 * p.g * t * s.kw * p.r * p.q;
                    (input * p.g * p.q, chunk, 1024, (kept, 2048), 203, 103)
                }
                Schedule::D => {
                    if n * t < 64 {
                        fail!("schedule D needs parts of 64 points or more");
                    }
                    (input * d, ws, 1024, (n * t + o, 2048), 161, 4)
                }
                _ => fail!("a convolution needs schedule A, B, C or D"),
            };
            if p.schedule != Schedule::B && (p.q, p.r) != (1, 1) {
                fail!("q and r are only for schedule B");
            }
            within("the window width", z.window, most_w)?;
            within("the number of parts in x", p.nx, most_nx)?;
            within("the input of one part (slots)", inputs, 1024)?;
            within("one piece of weights (slots)", chunk, slots)?;
            within("sums and output of one part (slots)", sums, most)?;
            buffers("input", p.nin, 8, 1024 / inputs)?;
            buffers("weight", p.nw, 8, slots / chunk)?;
            let fit = match p.schedule {
                Schedule::C => 1024 / (n * t + o),
                Schedule::D => ((2048 - o) / (n * t)).min(2),
                _ => 1,
            };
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
            let (inputs, room, most_w, most_nx) =
                if depthwise { (input * z.e, 495, 201, 197) } else { (input, 504, 225, 89) };
            within("the number of depth groups", d, 8)?;
            within("the window width", z.window, most_w)?;
            within("the number of parts in x", p.nx, most_nx)?;
            within("the input of one part (slots)", inputs, 1024)?;
            within("the output of one part (slots)", n, room)?;
            buffers("input", p.nin, 16, 2048 / inputs)?;
            if depthwise {
                buffers("weight", p.nw, 8, 2048 / (k * z.e))?;
                buffers("output", p.nout, 16, 1024 / n)?;
                if (d * z.ny * p.nx) % p.nout != 0 {
                    fail!("{} output buffers for {} parts", p.nout, d * z.ny * p.nx);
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

pub(crate) const ONE: LayerPlan = LayerPlan {
    schedule: Schedule::Single,
    g: 1,
    nt: 1,
    yt: 1,
    nx: 1,
    q: 1,
    r: 1,
    nin: 1,
    nw: 1,
    nout: 1,
    wide: false,
    round: false,
    few: None,
};

/// Call `f` for every allowed plan of a layer with one buffer of each kind.
fn shapes(s: &Shape, op: &Op, last: bool, f: &mut dyn FnMut(LayerPlan, Geometry)) {
    let (d, o) = (s.groups_in(), s.groups_out());
    let mut one = |p: LayerPlan| {
        if let Ok(z) = check(s, op, &p) {
            f(p, z);
        }
    };
    for yt in 1..=s.oh {
        // Two values that give the same number of parts differ only in rows
        // nobody needs, but the stock compiler can choose any of them.
        for (nx, wide) in (1..=s.ow).map(|nx| (nx, false)).chain((!last).then_some((1, true))) {
            let p = LayerPlan { yt, nx, wide, ..ONE };
            if geometry(s, op, &p).is_err() {
                continue;
            }
            if !matches!(op, Op::Conv { .. }) {
                one(p);
                one(LayerPlan { round: true, ..p });
                continue;
            }
            for g in [1, 2].into_iter().filter(|g| d % g == 0) {
                for nt in divisors(o) {
                    let p = LayerPlan { g, nt, ..p };
                    for schedule in [Schedule::C, Schedule::D, Schedule::A] {
                        one(LayerPlan { schedule, ..p });
                    }
                    for q in divisors(d / g) {
                        for r in divisors(s.kh) {
                            one(LayerPlan { schedule: Schedule::B, q, r, ..p });
                        }
                    }
                }
            }
        }
    }
}

/// The largest numbers of buffers for input, weights and output.
fn most_buffers(s: &Shape, op: &Op, p: &LayerPlan) -> (u32, u32, u32) {
    let most = |set: &dyn Fn(u32) -> LayerPlan| {
        (1..=16).rev().find(|&n| check(s, op, &set(n)).is_ok()).unwrap_or(1)
    };
    (
        most(&|nin| LayerPlan { nin, ..*p }),
        most(&|nw| LayerPlan { nw, ..*p }),
        most(&|nout| LayerPlan { nout, ..*p }),
    )
}

/// Every plan that [`check`] accepts, without the form for few channels. For tests: there can be many.
pub fn all(s: &Shape, op: &Op, last: bool) -> Vec<LayerPlan> {
    let mut v = Vec::new();
    shapes(s, op, last, &mut |p, _| {
        let (a, b, c) = most_buffers(s, op, &p);
        for nin in 1..=a {
            for nw in 1..=b {
                for nout in 1..=c {
                    let p = LayerPlan { nin, nw, nout, ..p };
                    if check(s, op, &p).is_ok() {
                        v.push(p);
                    }
                }
            }
        }
    });
    v
}

/// The plan with the fewest parts; then the one that can load ahead. Parts in x
/// are taken if they save much input that is loaded twice.
pub fn choose(s: &Shape, op: &Op) -> Result<LayerPlan> {
    let conv = matches!(op, Op::Conv { .. });
    // The best plan with one part in x, and with more: (work, cost, plan).
    let mut best: [Option<(u64, u64, LayerPlan)>; 2] = [None; 2];
    shapes(s, op, true, &mut |p, z| {
        let parts = u64::from(p.nt * p.nx * z.ny.max(z.my));
        let loaded = u64::from(p.nt * p.nx * z.my) * u64::from(z.rows * z.window);
        let work = 1000 * parts + 8 * loaded;
        let best = &mut best[usize::from(p.nx > 1)];
        // Nothing below makes a plan cheaper than this.
        let least = if p.nx > 1 { work } else { 1000 * parts };
        if best.is_some_and(|(_, c, _)| least >= c) {
            return;
        }
        let (nin, nw, nout) = most_buffers(s, op, &p);
        // Most samples have no more than 8 output buffers for depthwise.
        let most = if matches!(op, Op::Depthwise { .. }) { nout.min(8) } else { nout };
        let p = LayerPlan { nin, nw, ..p };
        let fits = |nout: &u32| check(s, op, &LayerPlan { nout: *nout, ..p }).is_ok();
        let Some(nout) = (1..=most).rev().find(fits) else { return };
        let p = LayerPlan { nout, ..p };
        let u = |b: bool| u64::from(b);
        let slow = 300 * u(p.schedule == Schedule::B)
            + 200 * (u(nin < 2) + u(nw < 2 && !matches!(op, Op::MaxPool)))
            + 100 * u((p.g == 2) != (s.groups_in() == 2 && conv));
        // Same number of parts: take equal ones, not a small last one.
        let rest = u64::from(z.written - s.oh.min(z.written) + (z.ox - s.ow)) + u(p.round);
        let cost = u64::from(p.q * p.r) + rest + least + if p.nx > 1 { slow * parts } else { slow };
        if best.is_none_or(|(_, c, _)| cost < c) {
            *best = Some((work, cost, p));
        }
    });
    match best {
        [Some((one, _, p)), Some((more, _, q))] => Ok(if 5 * more < 4 * one { q } else { p }),
        [Some((_, _, p)), None] | [None, Some((_, _, p))] => Ok(p),
        [None, None] => {
            // Say why with the smallest parts.
            let single = s.k() * s.groups_in() == 1;
            let p = LayerPlan {
                schedule: match (conv, single) {
                    (false, _) => Schedule::Single,
                    (true, true) => Schedule::C,
                    (true, false) => Schedule::B,
                },
                nt: if conv { s.groups_out() } else { 1 },
                ..ONE
            };
            check(s, op, &p)?;
            fail!("no plan inside the known limits")
        }
    }
}
