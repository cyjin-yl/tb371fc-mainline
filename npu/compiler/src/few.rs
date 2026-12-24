// SPDX-License-Identifier: AGPL-3.0-only
//! The form for a first convolution with 1 to 15 input channels: two layers in
//! the file. The first computes 16 bit results from planes, the second makes
//! 8 bit from them. Section "Few channels" of the format description.

use crate::emit::{self, Block, Code, Job, Loop, Piece, Role, X80, constant, hl, pair};
use crate::graph::{Kind, Shape};
use crate::plan::{self, Geometry, LayerPlan, ONE, Schedule};
use crate::tensor::Form;
use crate::{Result, fail, up};

/// The choices that only this form has. Parts in x and y, buffers of the first
/// layer and the extra column of the result are in [`LayerPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Few {
    /// output columns of one part of the first layer
    pub xt: u32,
    /// the input unit makes the padding at the sides; else it is in memory
    pub unit: bool,
    /// No second layer: the next operation reads the 16 bit values. The other
    /// choices for the second layer are 1 then.
    pub raw: bool,
    /// rows of one part, input and output buffers of the second layer
    pub yt: u32,
    pub nin: u32,
    pub nout: u32,
}

/// Sizes of both layers. The names are those of the format description.
#[derive(Debug, Clone, Copy)]
struct Sizes {
    few: Few,
    /// rows in memory and padding above and below, which is not in memory
    h: u32,
    top: u32,
    bottom: u32,
    /// rows of padding that are in memory
    above: u32,
    wm: u32,
    ox: u32,
    ny: u32,
    y: u32,
    xs: u32,
    part: u32,
    f: u32,
    size: u32,
    t: u32,
    /// columns that the unit adds on the left, and their code
    left: u32,
    code: u32,
}

/// Columns that the input unit adds on the left, for padding `left`.
fn unit_left(left: u32, sw: u32) -> Option<u32> {
    match (left, sw) {
        (0 | 2 | 4 | 5, 1..=3) => Some(left),
        (1, 1 | 2) => Some(5),
        (1, 3) => Some(4),
        (3, 1..=3) => Some(3 + sw),
        _ => None,
    }
}

fn limit(what: &str, value: u32, most: u32) -> Result<()> {
    if value > most {
        fail!("few channels: {what} is {value}, the limit is {most}");
    }
    Ok(())
}

fn sizes(s: &Shape, p: &LayerPlan) -> Result<Sizes> {
    let Some(few) = p.few else { fail!("the form for few channels needs its own plan") };
    if s.kind != Kind::Conv || s.d > 15 {
        fail!("the form for few channels is for a convolution with 1 to 15 input channels");
    }
    if (p.schedule, p.g, p.nt, p.q, p.r, p.nw, p.round) != (Schedule::Few, 1, 1, 1, 1, 1, false) {
        fail!("the form for few channels has no such choice");
    }
    // "Some up to 500": those are of this form.
    if s.w > 500 {
        fail!("the width of the input is {}, the largest known value is 500", s.w);
    }
    let (o, k) = (s.groups_out(), s.k());
    if few.xt == 0 || few.xt > 256 || p.nx == 0 || p.nx > 16 || p.yt == 0 || p.yt > s.oh {
        fail!("bad parts");
    }
    let ox = few.xt * p.nx;
    if ox < s.ow || p.nx > 1 && (!matches!(few.xt, 32 | 64 | 96) || ox - few.xt >= s.ow) {
        fail!("{} parts of {} columns for {} columns", p.nx, few.xt, s.ow);
    }
    if few.unit && (p.nx > 1 || ox != s.ow) {
        fail!("the input unit makes padding only for one part without extra columns");
    }
    let used = (ox - 1) * s.sw + s.kw;
    let right = used.saturating_sub(s.left + s.w);
    let (mut left, mut code) = (0, 0);
    if few.unit && s.left + right > 0 {
        let Some(f) = unit_left(s.left, s.sw) else {
            fail!("the input unit cannot make {} columns on the left", s.left);
        };
        left = f;
        code = match f {
            0 => 0x308,
            2 => 0x10f,
            4 => 0x10e,
            5 => 0x209,
            _ => 0x10d,
        };
    }
    let ny = up(s.oh, p.yt);
    let y = (p.yt - 1) * s.sh + s.kh;
    let (mut h, mut top, mut above) = (s.h, s.top, 0);
    let mut bottom = ((ny * p.yt - 1) * s.sh + s.kh).saturating_sub(top + h);
    if top > p.yt * s.sh {
        above = top;
        h += top + bottom;
        (top, bottom) = (0, 0);
    }
    if top > 63 || bottom > 63 {
        fail!("too much padding");
    }
    // The part before the last one would read behind the tensor. One sample does that; as long as
    // it is not known what the hardware reads then, we do not.
    if ny > 1 && bottom > p.yt * s.sh {
        fail!("the padding at the bottom reaches into two parts of {} rows", p.yt);
    }
    let wm = match few {
        Few { unit: true, .. } => up(s.w, 32),
        Few { xt, .. } if xt % 32 != 0 => up(used, 32).max(up(s.w, 32)),
        _ => up(used, 32),
    };
    let xs = up(few.xt, 32);
    let part = if few.unit { wm } else { up((few.xt - 1) * s.sw + s.kw, 32) };
    let f = 2 * (part + u32::from(few.unit));
    let size = f * y * s.d;
    limit("the number of input buffers", p.nin.wrapping_sub(1), 7)?;
    limit("the number of output buffers", p.nout.wrapping_sub(1), 3)?;
    limit("the input (slots)", p.nin * size, 2048)?;
    limit("the output", p.nout * p.yt * xs, 30)?;
    limit("the size of the weights (slots)", 2 * k * s.d * o, 980)?;

    Ok(Sizes {
        few,
        h,
        top,
        bottom,
        above,
        wm,
        ox,
        ny,
        y,
        xs,
        part,
        f,
        size,
        t: 8 * p.yt * p.nout * xs,
        left,
        code,
    })
}

/// The second layer: like max pooling with a window of one 16 bit value.
fn second(s: &Shape, p: &LayerPlan, z: &Sizes) -> Result<(Shape, LayerPlan, Geometry)> {
    if s.ow + u32::from(p.wide) > z.ox + 1 {
        fail!("an extra column needs {} columns of the first layer", s.ow);
    }
    let shape = Shape {
        kind: Kind::Max,
        h: s.oh,
        w: s.ow,
        d: s.o,
        kh: 1,
        kw: 1,
        sh: 1,
        sw: 1,
        top: 0,
        left: 0,
        stride: z.ox,
        bytes: 2,
        ..*s
    };
    let Few { yt, nin, nout, .. } = z.few;
    let p = LayerPlan { yt, nin, nout, wide: p.wide, ..ONE };
    if yt == 0 || yt > s.oh {
        fail!("bad parts of the second layer");
    }
    let geo = plan::geometry(&shape, &p)?;
    let points = geo.ow * yt;
    limit("the input of the second layer (slots)", 2 * points, 1024)?;
    limit("the number of input buffers", nin.wrapping_sub(1), 15.min(2048 / (2 * points) - 1))?;
    limit("the number of output buffers", nout.wrapping_sub(1), 15.min(1024 / points - 1))?;
    Ok((shape, p, geo))
}

/// Refuse a plan that is not covered. The result is about the last layer of the form.
pub(crate) fn check(s: &Shape, p: &LayerPlan) -> Result<Geometry> {
    let z = sizes(s, p)?;
    if !z.few.raw {
        return Ok(second(s, p, &z)?.2);
    }
    if p.wide || (z.few.yt, z.few.nin, z.few.nout) != (1, 1, 1) {
        fail!("there is no second layer that could have choices");
    }
    let yt = p.yt;
    Ok(Geometry { ny: z.ny, written: z.ny * yt, rows: yt, ..Geometry::whole(z.ox, yt) })
}

/// How the input has to be in memory.
pub(crate) fn form(j: &Job) -> Result<Form> {
    let z = sizes(&j.shape, &j.plan)?;
    Ok(Form::Planes {
        rows: z.h,
        slots: z.wm,
        top: z.above,
        left: if z.few.unit { 0 } else { j.shape.left },
        fill: j.f.out.zi as u8,
    })
}

/// Weights in the order of the first layer.
pub(crate) fn weights(s: &Shape, data: &[u8], zero: u8) -> Vec<u8> {
    let mut w = Vec::with_capacity((32 * s.k() * s.d * s.groups_out()) as usize);
    for group in 0..2 * s.groups_out() {
        for c in 0..s.d {
            for k in 0..s.k() {
                for o in group * 16..group * 16 + 16 {
                    let at = (k * s.d + c) as usize * s.o as usize + o as usize;
                    w.push(if o < s.o { data[at] } else { zero });
                }
            }
        }
    }
    w
}

fn first(j: &Job, z: &Sizes) -> Result<Piece> {
    let (s, p) = (&j.shape, &j.plan);
    let (d, k, o) = (s.d, s.k(), s.groups_out());
    let (g, xs, yt, ny, nx, t) = (2 * o, z.xs, p.yt, z.ny, p.nx, z.t);
    let out = &j.f.out;

    let mut c = Code::new();
    let more = if z.code != 0 { (z.left - s.left) << 8 } else { 0 };
    let start = c.words.len();
    c.level(0, 0, Loop {
        n: [xs, g, nx, ny],
        e: 2,
        ctl: 0x8000_0000,
        s0: 2 * s.sw,
        p: [hl(z.size, 0), (z.size * nx % 2048) << 4, 0],
        ..Default::default()
    });
    c.words[start] += more;
    let start = c.words.len();
    c.level(0, 1, Loop {
        n: [s.kw, s.kh, d, yt],
        e: 9,
        tot: k * d * yt * xs * g - 1,
        ctl: 0xc080_0000 | (p.nin - 1) << 24,
        s1: 4,
        p: [hl(z.f * z.y, z.f), (z.f * s.sh) << 4, X80],
        ..Default::default()
    });
    c.words[start] += more;
    c.level(1, 0, Loop {
        n: [xs, g, nx, ny],
        e: 2,
        s1: 1,
        p: [hl(0, k * d), 0, 0],
        ..Default::default()
    });
    c.level(1, 1, Loop {
        n: [s.kw, s.kh, d, yt],
        e: 9,
        s0: 1,
        s1: 1,
        p: [hl(k, s.kw), 0, 0],
        ..Default::default()
    });
    c.level(2, 0, Loop { n: [ny, 1, 1, 1], e: 2, tag: t, ..Default::default() });
    c.level(2, 1, Loop {
        n: [yt, xs, g, nx],
        e: 9,
        tag: t,
        p: [hl(2, 0), 0, 0],
        ..Default::default()
    });
    c.level(3, 0, Loop {
        n: [yt, xs, p.nout, (g * nx * ny).div_ceil(p.nout)],
        e: 24,
        tot: yt * xs - 1,
        ctl: 0x4000_0000 | (p.nout - 1) << 24,
        s0: 32 * xs,
        p: [hl(32 * yt * xs, 32), 0, X80],
        ..Default::default()
    });
    c.op(0x7a1, 0xffff_ff80, 0x10_74ff + ((s.sw - 1) << 8), 0x2400_0000);
    c.op(0x7a1, 0xffff_ff80, 0x14ff, 0x2500_0000);
    c.op(0xa_8021, 0xfff5_7f80, 0xd4ff, 0x2600_0000);
    c.op(0xa_8021, 0xfff5_7f80, 0x146_18ff, 0x2700_0008);
    c.op(0xa_8061, 0xfff5_7f80, 0xc6_10ff, 0x2704_0008);
    c.op(0x15_0021, 0xffea_ff80, 0x1f0_80ff, 0x2800_0000);
    c.op(0x1100_0000, 0x7_0000 | out.e1 << 10 | out.e2 << 5, 0, 0x2820_0000);
    c.op(0x5400, 0xffff_abfe, 0x4003, 0x2900_0000);
    c.op(0x15_0061, 0xffea_ff80, 0xff, 0x2a00_0000);
    c.quant(out, 0x111);
    // The zero point has 16 bits here and does not fit into one word.
    let at = c.words.len() - 2;
    c.words[at] |= (out.zo as u32 & 0xffff) >> 14;
    c.op(u32::MAX, 0, 0, 0x2b08_0000);

    let mut i = vec![0u32; 32];
    i[0] = 0x80;
    i[2] = 0x886c1;
    i[7] = u32::MAX;
    let step = if z.few.xt.is_multiple_of(32) { xs * s.sw } else { z.wm };
    (i[9], i[10]) = (step, step);
    i[11] = yt * s.sh * z.wm;
    i[12] = (yt * s.sh - z.top) * z.wm;
    (i[13], i[14]) = (z.h * z.wm * d, z.h * z.wm * d);
    i[15] = z.h * z.wm;
    i[16] = pair(z.part - 1);
    i[17] = z.wm;
    i[18] = nx - 1;
    i[19] = pair(z.y - 1);
    i[20] = ny - 1;
    i[21] = pair(d - 1);
    (i[24], i[25]) = (z.left, z.code);
    i[26] = z.top << 6 | z.bottom;
    i[29] = (z.size - 1) << 16 | (p.nin - 1);
    let zi = out.zi as u32;
    i[31] = (zi | zi << 8) & 0xffff;

    let mut bias = constant(0x38401, 4 * o, 1);
    (bias[9], bias[10]) = (0, 0);
    bias[28] = t * 128;

    let mut u = vec![0u32; 22];
    u[0] = 0x58;
    u[2] = 0x38609;
    u[5] = u32::MAX;
    u[6] = 1;
    u[7] = 64 * xs * o;
    u[8] = z.ox * g * yt;
    u[9] = z.ox * g;
    u[11] = g;
    u[12] = g - 1;
    u[13] = pair(32 * xs - 1);
    u[14] = nx - 1;
    u[15] = pair(yt - 1);
    u[16] = ny - 1;
    u[17] = pair(32 * xs * yt - 1);
    u[19] = p.nout - 1;

    // The unit writes whole slots of 32 columns, so rows can go beyond the tensor:
    // reserve one more output part, as the stock compiler does.
    let tensor = (ny * yt * z.ox * g * 32) as usize;
    let more = if z.few.xt.is_multiple_of(32) { 0 } else { yt * 32 * xs * nx * g * 32 };
    Ok(Piece {
        code: c.finish()?,
        blocks: vec![
            Block { role: Role::Input, channel: 1, words: i },
            Block { role: Role::Weights, channel: 2, words: constant(0x88401, k * d * o, 1) },
            Block { role: Role::Bias, channel: 0, words: bias },
            Block { role: Role::Output, channel: 5, words: u },
        ],
        commands: emit::ADD,
        written: tensor,
        room: tensor + more as usize,
    })
}

pub(crate) fn pieces(j: &Job) -> Result<Vec<Piece>> {
    let z = sizes(&j.shape, &j.plan)?;
    let mut all = vec![first(j, &z)?];
    if !z.few.raw {
        let Some(out) = j.f.second else { fail!("the factors of the 8 bit step are missing") };
        let (shape, plan, geo) = second(&j.shape, &j.plan, &z)?;
        let f = emit::Factors { out, second: None, ..j.f.clone() };
        all.extend(emit::pieces(&Job { shape, plan, geo, f, ..j.clone() })?);
    }
    Ok(all)
}

const NONE: Few = Few { xt: 1, unit: false, raw: false, yt: 1, nin: 1, nout: 1 };

/// Plans that differ in the first layer; the second one has one row in a part.
pub fn firsts(s: &Shape, exact: bool) -> Vec<LayerPlan> {
    let mut v = Vec::new();
    let whole = up(s.ow, 32) * 32;
    let mut widths = vec![(1, s.ow), (1, s.ow + 1), (1, 32), (1, 64), (1, whole), (up(s.ow, 32), 32), (up(s.ow, 64), 64), (up(s.ow, 96), 96)];
    widths.sort_unstable();
    widths.dedup();
    for (nx, xt) in widths {
        for unit in [false, true] {
            for yt in 1..=s.oh.min(30) {
                for nin in 1..=8 {
                    for nout in 1..=4 {
                        for wide in [false, true] {
                            let few = Some(Few { xt, unit, ..NONE });
                            let p = LayerPlan { schedule: Schedule::Few, nx, yt, nin, nout, wide, few, ..ONE };
                            if !(wide && exact) && check(s, &p).is_ok() {
                                v.push(p);
                            }
                        }
                    }
                }
            }
        }
    }
    v
}

/// The same first layer with every choice for the second.
pub fn seconds(s: &Shape, p: &LayerPlan) -> Vec<LayerPlan> {
    let mut v = Vec::new();
    let Some(few) = p.few else { return v };
    for yt in 1..=s.oh {
        for nin in 1..=16 {
            for nout in 1..=16 {
                let p = LayerPlan { few: Some(Few { yt, nin, nout, ..few }), ..*p };
                if check(s, &p).is_ok() {
                    v.push(p);
                }
            }
        }
    }
    v
}

/// The plan with the fewest parts, then with the most buffers. The padding is in
/// memory, and the first layer computes whole slots of 32 columns. With `raw` the
/// next operation reads the 16 bit values.
pub fn choose(s: &Shape, raw: bool) -> Result<LayerPlan> {
    let nx = up(s.ow, 32);
    let few = Some(Few { xt: 32, raw, ..NONE });
    let one = LayerPlan { schedule: Schedule::Few, nx, few, ..ONE };
    check(s, &one)?;
    let ok = |p: LayerPlan| check(s, &p).is_ok().then_some(p);
    let rank = |yt: u32, nin: u32, nout: u32| (up(s.oh, yt), nin < 2, nout < 2, yt, 32 - nin - nout);
    let first = (1..=s.oh.min(30))
        .flat_map(|yt| (1..=8).flat_map(move |nin| (1..=4).map(move |nout| (yt, nin, nout))))
        .filter_map(|(yt, nin, nout)| ok(LayerPlan { yt, nin, nout, ..one }))
        .min_by_key(|p| rank(p.yt, p.nin, p.nout));
    let best = first.and_then(|p| {
        if raw {
            return Some(p);
        }
        seconds(s, &p).into_iter().min_by_key(|p| p.few.map(|f| rank(f.yt, f.nin, f.nout)))
    });
    let Some(best) = best else { fail!("few channels: no plan inside the known limits") };
    Ok(best)
}
