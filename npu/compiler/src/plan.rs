// SPDX-License-Identifier: AGPL-3.0-only
//! The free decisions of the compiler, their limits and a simple choice.
//!
//! The limits are those of the format description: the sizes of the local
//! memories (table "Limits"), and the largest kernels, window widths and numbers of
//! parts in samples: those of the description, or of samples that compare.rs found equal. They are not known to be the limits of the hardware.

use crate::few::{self, Few};
use crate::graph::{Kind, Shape};
use crate::{Result, fail, up};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    A,
    B,
    C,
    D,
    /// Two layers for a first convolution with few input channels.
    Few,
    /// Add and Sub work on a list of slots.
    Add,
    /// Mul and standalone 8-bit Lut work on 32-slot chunks.
    Mul,
    /// The other operations have only one.
    Single,
}

/// The choices that only an add has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Add {
    /// slots of one part, and slots at once
    pub a: u32,
    pub e: u32,
    /// factors of the two inputs, in the ratio of their scales
    pub weights: [u32; 2],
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
    /// the output of the network
    pub wide: bool,
    /// one part, stride above kernel: round the input rows up to the stride
    pub round: bool,
    /// global average pooling without the extra rows of `again`
    pub no_again: bool,
    /// only for the form for few channels
    pub few: Option<Few>,
    pub add: Option<Add>,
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

impl Geometry {
    /// For layers that do not cut the image into parts.
    pub(crate) fn whole(columns: u32, rows: u32) -> Geometry {
        Geometry {
            ow: columns,
            ox: columns,
            ny: 1,
            my: 1,
            rows,
            written: rows,
            window: columns,
            bottom: 0,
            right: 0,
            e: 1,
        }
    }
}

pub fn geometry(s: &Shape, p: &LayerPlan) -> Result<Geometry> {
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
    if s.kind == Kind::Conv {
        my = ny;
        read = (ny * p.yt - 1) * s.sh + s.kh;
    } else {
        if ny > 1 || p.round {
            rows = up(rows, s.sh) * s.sh;
        }
        my = up(full, rows);
        ny = ny.max(((my * rows - s.kh) / s.sh + 1) / p.yt);
        read = my * rows;
        if (s.groups_in() > 1 || p.nx > 1 || (ny > 1 && s.sh == 1))
            && read < (ny * p.yt - 1) * s.sh + s.kh
        {
            fail!("{read} input rows do not cover {} output rows", ny * p.yt);
        }
        // 16 bit values take the room of the second column anyway.
        let two = ow.is_multiple_of(2) && s.sw == 1 && (s.bytes == 2 || rows * window * 2 <= 1024);
        if two && s.kind == Kind::Depthwise {
            e = 2;
        }
    }
    let bottom = read.saturating_sub(s.top + s.h);
    if right > 63 || s.left > 63 || bottom > 255 || s.top > 255 {
        fail!("too much padding");
    }
    // Rows from the first part to the second one, without the padding at the top.
    if my > 1 {
        let step = if s.kind == Kind::Conv { p.yt * s.sh } else { rows };
        if s.top > step || s.top >= rows {
            fail!("too much padding at the top for parts of {} rows", p.yt);
        }
        // Only the last part knows about the padding at the end, so the one before it would
        // read behind the tensor. No sample does that in this form, or
        // has a part that is only padding.
        if bottom > step || bottom >= rows {
            fail!("the padding at the bottom reaches into two parts of {} rows", p.yt);
        }
    }
    // The same in x.
    if p.nx > 1 && (s.left > ow * s.sw || s.left >= window || right >= window) {
        fail!("too much padding at the side for parts of {ow} columns");
    }
    if p.nx > 1 && right > ow * s.sw {
        fail!("the padding on the right reaches into two parts of {ow} columns");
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
pub fn check(s: &Shape, p: &LayerPlan) -> Result<Geometry> {
    check_output(s, p, s.bytes)
}

// Legacy few16 consumes two input slots but packs its output into one.
pub(crate) fn check_output(s: &Shape, p: &LayerPlan, output_bytes: u32) -> Result<Geometry> {
    if !matches!(s.bytes, 1 | 2) { fail!("invalid element width"); }
    if p.schedule == Schedule::Few {
        return few::check(s, p);
    }
    let is_add_sub = matches!(s.kind, Kind::Add | Kind::Sub);
    let is_mul_lut = s.kind == Kind::Mul || (s.kind == Kind::Lut && s.bytes == 1);
    if p.few.is_some() || p.add.is_some() != is_add_sub || (p.schedule == Schedule::Mul) != is_mul_lut {
        fail!("the plan is for another operation");
    }
    if let Some(a) = &p.add {
        return check_add(s, p, a);
    }
    if is_mul_lut {
        return check_mul(s, p);
    }
    within("the width of the input", s.w, 224)?;
    let z = geometry(s, p)?;
    let (d, o, k) = (s.groups_in(), s.groups_out(), s.k());
    let (n, input) = (z.ow * p.yt, z.rows * z.window);
    if s.bytes == 2 && s.kind == Kind::Conv && (p.g != 1 || p.nx != 1 || p.schedule != Schedule::A || (s.d > 32 && z.window * z.rows != 1)) {
        fail!("A16W8 convolution needs unstriped schedule A and one input group or a one-point tile");
    }
    match s.kind {
        Kind::Conv => {
            let d = d * s.bytes;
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
            if p.no_again {
                fail!("`no_again` is only for one-part average pooling");
            }
            let t = o / p.nt;
            let ws = k * d * t * 32;
            let small = matches!(p.schedule, Schedule::C | Schedule::D);
            if small != (k * dn == 1) {
                fail!("schedules C and D are for one step of kernel and depth, A and B for more");
            }
            // Input of one part, one piece of weights, room for weights, and what
            // has to fit beside or instead of the other half of the weights.
            let kept = (4 + s.bytes) * n * t + 4 * o;
            let (inputs, chunk, slots, (sums, most), most_w, most_nx) = match p.schedule {
                Schedule::A => (input * d, ws, 2048, (kept, 1024), 179, 151),
                Schedule::C => (input * d, ws, 2048, (n * t + o, 1024), 223, 53),
                Schedule::B => {
                    if p.q == 0 || p.r == 0 || !dn.is_multiple_of(p.q) || !s.kh.is_multiple_of(p.r) {
                        fail!("q = {} and r = {} do not divide {dn} and {}", p.q, p.r, s.kh);
                    }
                    let chunk = 32 * p.g * t * s.kw * p.r * p.q;
                    (input * p.g * p.q, chunk, 1024, (kept, 2048), 204, 191)
                }
                Schedule::D => {
                    if n * t < 64 {
                        fail!("schedule D needs parts of 64 points or more");
                    }
                    (input * d, ws, 1024, (n * t + o, 2048), 220, 47)
                }
                _ => fail!("a convolution needs schedule A, B, C or D"),
            };
            if p.schedule != Schedule::B && (p.q, p.r) != (1, 1) {
                fail!("q and r are only for schedule B");
            }
            within("the kernel", k, if p.schedule == Schedule::B { 315 } else { 64 })?;
            within("the window width", z.window, most_w)?;
            within("the number of parts in x", p.nx, most_nx)?;
            within("the input of one part (slots)", inputs, 1024)?;
            within("one piece of weights (slots)", chunk, slots)?;
            within("sums and output of one part (slots)", sums, most)?;
            buffers("input", p.nin, 8, 1024 / inputs)?;
            buffers("weight", p.nw, 8, slots / chunk)?;
            let fit = match p.schedule {
                Schedule::C => 1024 / (n * t + o),
                Schedule::D => (2048 / (n * t + o)).min(2),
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
            if p.no_again && !(s.kind == Kind::Average && z.ny == 1 && s.oh <= s.kh) {
                fail!("`no_again` is only for one-part average pooling");
            }
            let depthwise = s.kind == Kind::Depthwise;
            let (room, most_w, most_nx) = if depthwise { (501, 223, 197) } else { (512, 226, 193) };
            within("the kernel", k, match s.kind {
                Kind::Average => 168,
                Kind::Depthwise => 117,
                _ => 225,
            })?;
            within("the number of depth groups", d, if s.kind == Kind::Average || (s.kind == Kind::Max && k == 1) { 64 } else { 32 })?;
            within("the window width", z.window, most_w)?;
            within("the number of parts in x", p.nx, most_nx)?;
            let inputs = input * if s.bytes == 2 { 2 } else { z.e };
            within("the input of one part (slots)", inputs, 1024)?;
            within("the output of one part (slots)", n * output_bytes, room)?;
            let ring = if s.kind == Kind::AveragePadded { 1024 } else { 2048 };
            buffers("input", p.nin, 16, ring / inputs)?;
            let out_sram = if depthwise { 1024u32.saturating_sub(4 * d) } else { 1024 };
            buffers("output", p.nout, 16, out_sram / (n * output_bytes))?;
            if depthwise {
                buffers("weight", p.nw, 8, 1024 / (k * z.e.max(s.bytes)))?;
                if !(d * z.ny * p.nx).is_multiple_of(p.nout) {
                    fail!("{} output buffers for {} parts", p.nout, d * z.ny * p.nx);
                }
            } else if p.nw != 1 {
                fail!("pooling has no buffers for weights");
            }
            if s.kind == Kind::AveragePadded {
                // Two buffers in the memory of 2048 slots that the other operations use for weights.
                within("the table of weights of one part (slots)", up(n * k, 32), 512)?;
            }
        }
    }
    Ok(z)
}

fn check_add(s: &Shape, p: &LayerPlan, add: &Add) -> Result<Geometry> {
    let one = LayerPlan { nin: 1, nout: 1, ..*p };
    if one != (LayerPlan { schedule: Schedule::Add, add: Some(*add), ..ONE }) {
        fail!("an add has no such choice");
    }
    let &Add { a, e, weights } = add;
    if !matches!(e, 2 | 4 | 8 | 16) || e < 2 * s.bytes || a == 0 || !a.is_multiple_of(e) {
        fail!("parts of {a} slots, {e} at once");
    }
    within("one part (slots)", a, 256)?;
    buffers("input", p.nin, 8, 512 / a)?;
    buffers("output", p.nout, 8, 1008 / a)?;
    if !(p.nout * a).is_multiple_of(4) {
        fail!("nout * a = {} * {a} must be a multiple of 4 (t = nout * a / 4)", p.nout);
    }
    if weights.iter().any(|&w| w == 0 || w > 32767) {
        fail!("the factors {weights:?} do not fit: the ranges of the inputs differ too much");
    }
    Ok(Geometry::whole(s.stride, s.h))
}

fn check_mul(s: &Shape, p: &LayerPlan) -> Result<Geometry> {
    if *p != (LayerPlan { schedule: Schedule::Mul, ..ONE }) {
        fail!("a mul/lut has no such choice");
    }
    let slots = s.h * s.groups_in() * s.stride * s.bytes;
    let chunks = up(slots, 32);
    if chunks == 0 || chunks >= 1 << 16 {
        fail!("mul/lut needs {chunks} 32-slot chunks, expected 1 to 65535");
    }
    Ok(Geometry::whole(s.stride, s.h))
}

/// Slots that a mul or standalone 8-bit lut reads and writes (multiple of 32 slots).
pub(crate) fn mul_slots(s: &Shape) -> u32 {
    (s.h * s.groups_in() * s.stride * s.bytes).next_multiple_of(32)
}

/// Choose the fixed plan for native elementwise Mul or standalone 8-bit Lut.
pub fn choose_mul(s: &Shape) -> Result<LayerPlan> {
    let p = LayerPlan { schedule: Schedule::Mul, ..ONE };
    check(s, &p)?;
    Ok(p)
}

/// Slots that an add or sub writes, and reads of each input. Can be more than the tensor has.
pub(crate) fn add_slots(s: &Shape, a: &Add) -> u32 {
    (s.h * s.groups_in() * s.stride * s.bytes).next_multiple_of(a.a)
}

/// The best fraction for the ratio of the scales, as the stock compiler takes it.
fn add_factors(scales: [f32; 2]) -> [u32; 2] {
    let [a, b] = scales;
    if a == b {
        return [1, 1];
    }
    let r = a.min(b) / a.max(b);
    let mut top = 65535u32;
    while f64::from(top) * (1.0 + f64::from(r)) >= 16384.0 {
        top = top * 7 / 8;
    }
    let small = |m: u32| crate::quant::rnd(f64::from((f64::from(m) * f64::from(r)) as f32)) as u32;
    let error = |m: u32| ((f64::from(small(m)) / f64::from(m)) as f32 - r).abs();
    // On a tie the largest one.
    let best = (1..=top).rev().min_by(|&m, &n| error(m).total_cmp(&error(n))).unwrap_or(1);
    if a > b { [best, small(best)] } else { [small(best), best] }
}

/// The largest parts, and factors for inputs with these scales.
pub fn choose_add(s: &Shape, scales: [f32; 2]) -> Result<LayerPlan> {
    let n = s.h * s.groups_in() * s.stride * s.bytes;
    // Few parts, then little room after the tensor.
    let parts = (1..=128 / s.bytes).map(|half| 2 * s.bytes * half);
    let a = parts.min_by_key(|&a| (up(n, a), a)).unwrap_or(2);
    let weights = add_factors(scales);
    let add = Some(Add { a, e: 2 * s.bytes, weights });
    let nin = (512 / a).min(8);
    let mut nout = (1008 / a).min(8);
    if !(nout * a).is_multiple_of(4) {
        nout -= 1;
    }
    let p = LayerPlan { schedule: Schedule::Add, nin, nout, add, ..ONE };
    check(s, &p)?;
    Ok(p)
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
    no_again: false,
    few: None,
    add: None,
};

/// Call `f` for every allowed plan of a layer with one buffer of each kind. With
/// `exact` the result has no extra columns.
fn shapes(s: &Shape, exact: bool, single_col: bool, f: &mut dyn FnMut(LayerPlan, Geometry)) {
    let (d, o) = (s.groups_in(), s.groups_out());
    let mut one = |p: LayerPlan| {
        if let Ok(z) = check(s, &p) {
            f(p, z);
        }
    };
    for yt in 1..=s.oh {
        // Two values that give the same number of parts differ only in rows
        // nobody needs, but the stock compiler can choose any of them.
        let x_choices: Vec<(u32, bool)> = if single_col {
            vec![(s.ow, false)]
        } else {
            (1..=s.ow).map(|nx| (nx, false)).chain([(1, true)]).collect()
        };
        for (nx, wide) in x_choices {
            let p = LayerPlan { yt, nx, wide, ..ONE };
            if geometry(s, &p).map_or(true, |z| exact && z.ox > s.ow) {
                continue;
            }
            if s.kind != Kind::Conv {
                one(p);
                one(LayerPlan { round: true, ..p });
                if s.kind == Kind::Average {
                    one(LayerPlan { no_again: true, ..p });
                }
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
fn most_buffers(s: &Shape, p: &LayerPlan) -> (u32, u32, u32) {
    let most = |set: &dyn Fn(u32) -> LayerPlan| {
        (1..=16).rev().find(|&n| check(s, &set(n)).is_ok()).unwrap_or(1)
    };
    (
        most(&|nin| LayerPlan { nin, ..*p }),
        most(&|nw| LayerPlan { nw, ..*p }),
        most(&|nout| LayerPlan { nout, ..*p }),
    )
}

/// Every plan that [`check`] accepts, without the form for few channels and add. For tests: there can be many.
pub fn all(s: &Shape, exact: bool) -> Vec<LayerPlan> {
    let mut v = Vec::new();
    shapes(s, exact, false, &mut |p, _| {
        let (a, b, c) = most_buffers(s, &p);
        for nin in 1..=a {
            for nw in 1..=b {
                for nout in 1..=c {
                    let p = LayerPlan { nin, nw, nout, ..p };
                    if check(s, &p).is_ok() {
                        v.push(p);
                    }
                }
            }
        }
    });
    v
}

/// The plan with the fewest parts; then the one that can load ahead. Parts in x
/// are taken if they save much input that is loaded twice. With `exact` the result
/// has no extra columns. Not for add.
pub fn choose(s: &Shape, exact: bool) -> Result<LayerPlan> {
    choose_with(s, exact, false)
}

/// Choose a Schedule A or B plan for fused Conv+LUT (which uses 2804 = 0x1550bf).
pub fn choose_conv_ab(s: &Shape, exact: bool, single_col: bool) -> Result<LayerPlan> {
    choose_filtered(s, exact, single_col, true)
}

/// Like [`choose`], optionally forcing `ow = 1` (`nx = s.ow`) for strided x-scatter output blocks.
pub fn choose_with(s: &Shape, exact: bool, single_col: bool) -> Result<LayerPlan> {
    choose_filtered(s, exact, single_col, false)
}

pub(crate) fn short_stream(s: &Shape, z: &Geometry) -> bool {
    s.kind == Kind::Depthwise && z.my * z.rows < (z.written - 1) * s.sh + s.kh
}

fn choose_filtered(s: &Shape, exact: bool, single_col: bool, ab_only: bool) -> Result<LayerPlan> {
    let conv = s.kind == Kind::Conv;
    // The best plan with one part in x, and with more: (work, cost, plan).
    let mut best: [Option<(u64, u64, LayerPlan)>; 2] = [None; 2];
    shapes(s, exact, single_col, &mut |p, z| {
        // A single-group strided layer also consumes every row in the rounded last tile.
        // Retain forced plan encoding, but never auto-select a short DMA stream.
        if short_stream(s, &z) {
            return;
        }
        if ab_only && !matches!(p.schedule, Schedule::A | Schedule::B) {
            return;
        }
        // All 29 samples with one group of channels on both sides have schedule C.
        if p.schedule == Schedule::D && s.groups_out() == 1 {
            return;
        }
        let parts = u64::from(p.nt * p.nx * z.ny.max(z.my));
        let loaded = u64::from(p.nt * p.nx * z.my) * u64::from(z.rows * z.window);
        let work = 1000 * parts + 8 * loaded;
        let best = &mut best[usize::from(p.nx > 1)];
        // Nothing below makes a plan cheaper than this.
        let least = if p.nx > 1 { work } else { 1000 * parts };
        if best.is_some_and(|(_, c, _)| least >= c) {
            return;
        }
        let (nin, nw, nout) = most_buffers(s, &p);
        // Most samples have no more than 8 output buffers for depthwise.
        let most = if s.kind == Kind::Depthwise { nout.min(8) } else { nout };
        let p = LayerPlan { nin, nw, ..p };
        let fits = |nout: &u32| check(s, &LayerPlan { nout: *nout, ..p }).is_ok();
        let Some(nout) = (1..=most).rev().find(fits) else { return };
        let p = LayerPlan { nout, ..p };
        let u = |b: bool| u64::from(b);
        let slow = 300 * u(p.schedule == Schedule::B)
            + 200 * (u(nin < 2) + u(nw < 2 && (conv || s.kind == Kind::Depthwise)))
            + 100 * u((p.g == 2) != (s.groups_in() == 2 && conv));
        // Same number of parts: take equal ones, not a small last one.
        let rest =
            u64::from(z.written - s.oh.min(z.written) + (z.ox - s.ow)) + u(p.round) + u(p.no_again);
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
            check(s, &p)?;
            fail!("no plan inside the known limits")
        }
    }
}
