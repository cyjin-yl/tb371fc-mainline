// SPDX-License-Identifier: AGPL-3.0-only
//! Code, transfer blocks and commands of one layer.

use crate::few;
use crate::graph::{Op, Shape};
use crate::plan::{Geometry, LayerPlan, Schedule};
use crate::quant::Output;
use crate::{Result, fail};

/// Everything the emitter needs to know about a layer.
#[derive(Debug, Clone, Copy)]
pub struct Job<'a> {
    pub shape: Shape,
    pub op: &'a Op,
    pub plan: LayerPlan,
    pub geo: Geometry,
    /// Factors of the output stage; for pooling only `zi` is used.
    pub out: Output,
    /// Width of the input in memory; larger than `shape.w` after an extra column.
    pub stride: u32,
    /// Factors of the two steps of the form for few channels.
    pub steps: Option<(Output, Output)>,
}

/// One layer of the file. The form for few channels has two for one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub code: Vec<u32>,
    /// in the order of the file, addresses 0
    pub blocks: Vec<Block>,
    /// commands after the one for the code
    pub commands: &'static [u32],
    /// bytes of the output, and bytes the hardware may write
    pub written: usize,
    pub room: usize,
}

/// What a transfer block moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Input,
    Weights,
    Bias,
    Output,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub role: Role,
    pub channel: u32,
    pub words: Vec<u32>,
}

/// Word of a transfer block that takes the address.
pub const ADDRESS_WORD: usize = 4;

/// Two 12 bit numbers.
pub(crate) fn hl(a: u32, b: u32) -> u32 {
    ((a << 4) & 0xffff) << 16 | ((b << 4) & 0xffff)
}

/// The same 16 bits twice.
pub(crate) fn pair(x: u32) -> u32 {
    (x & 0xffff) * 0x10001
}

/// One loop level: three instructions.
#[derive(Default)]
pub(crate) struct Loop {
    pub n: [u32; 4],
    pub e: u32,
    pub tag: u32,
    pub tot: u32,
    pub ctl: u32,
    pub s0: u32,
    pub s1: u32,
    pub p: [u32; 3],
    /// bits 4 to 17 of the last word of the first instruction, the rest in the second
    pub again: u32,
}

pub(crate) struct Code {
    pub words: Vec<u32>,
    bad: Option<String>,
}

impl Code {
    pub fn new() -> Self {
        Code { words: vec![0; 12], bad: None }
    }

    pub fn op(&mut self, a: u32, b: u32, c: u32, d: u32) {
        self.words.extend([a, b, c, d]);
    }

    pub fn level(&mut self, unit: u32, l: u32, x: Loop) {
        let fits = x.n.iter().all(|&n| n > 0 && n < 1 << 16)
            && x.e < 1 << 7
            && x.tag < 1 << 11
            && x.s0 < 1 << 12
            && x.s1 < 1 << 6
            && x.again < 1 << 28;
        if !fits && self.bad.is_none() {
            self.bad = Some(format!("loop {l} of unit {unit} does not fit its fields"));
        }
        let place = unit << 24 | l << 18;
        let first = u128::from(0x61 + 8 * l)
            | u128::from(x.tag) << 14
            | u128::from(x.n[0]) << 25
            | u128::from(x.n[1]) << 41
            | u128::from(x.n[2]) << 57
            | u128::from(x.n[3]) << 73
            | u128::from(x.e) << 89;
        self.op(
            first as u32,
            (first >> 32) as u32,
            (first >> 64) as u32,
            0x2000_0000 | place | (x.again & 0x3fff) << 4,
        );
        self.op(
            x.tot << 18 | x.again >> 14,
            x.tot.rotate_right(14),
            x.ctl | x.tot >> 14,
            0x2020_0000 + place + (x.s0 << 6) + x.s1,
        );
        self.op(x.p[0], x.p[1], x.p[2], 0x2040_0000 | place);
    }

    pub fn shift(&mut self, x: u32, e2: u32, place: u32) {
        self.op(0x5100_0000, 0x7_0000 | x << 10 | e2 << 5, 0, place);
    }

    pub fn quant(&mut self, o: &Output, k: u32) {
        self.op(
            (o.zi.wrapping_neg() as u32 & 0xffff) << 16 | k,
            (o.zo as u32) << 18 | (o.zw.wrapping_mul(-2) as u32 & 0x3ffff) | u32::from(o.zi > 0),
            0x8_0000 | o.m << 3,
            0x2b00_0000,
        );
    }

    /// The last instruction and the header of the layer.
    pub fn finish(mut self) -> Result<Vec<u32>> {
        if let Some(e) = self.bad {
            return Err(crate::Error(e));
        }
        self.op(0xd, 0, 0, 0x4000_0000);
        // The code ends at a multiple of 32 bytes.
        if !self.words.len().is_multiple_of(8) {
            self.words.extend([u32::MAX; 4]);
        }
        self.words[0] = self.words.len() as u32 * 4;
        self.words[8] = 1;
        Ok(self.words)
    }
}

pub(crate) const X80: u32 = 0x80;

/// The layers of the file for one operation.
pub fn pieces(j: &Job) -> Result<Vec<Piece>> {
    if j.plan.schedule == Schedule::Few {
        return few::pieces(j);
    }
    let code = match j.op {
        Op::Conv { .. } => conv(j),
        Op::Depthwise { .. } => depthwise(j),
        Op::MaxPool => pool(j),
    }?;
    let commands = match j.op {
        Op::Conv { .. } if matches!(j.plan.schedule, Schedule::B | Schedule::D) => HALF,
        Op::Conv { .. } => WHOLE,
        Op::Depthwise { .. } => DEPTHWISE,
        Op::MaxPool => POOL,
    };
    let written = crate::tensor::size(j.geo.written, j.geo.ox, j.shape.o);
    Ok(vec![Piece { code, blocks: blocks(j)?, commands, written, room: written }])
}

fn conv(j: &Job) -> Result<Vec<u32>> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let (d, o, k) = (s.groups_in(), s.groups_out(), s.k());
    let (kh, kw, sh, sw) = (s.kh, s.kw, s.sh, s.sw);
    let LayerPlan { schedule, g, nt, yt, nx, q, r, nin, nw, nout, .. } = *p;
    let (ow, ny, w) = (z.ow, z.ny, z.window);
    let (dn, t) = (d / g, o / nt);
    let n = ow * yt;
    let points = z.rows * w;
    let input = points * d;
    let ws = k * d * t * 32;
    let line = 32 * g * t;
    let few = n * t < 64;
    let hold = if few { 1 << 30 | (n * t - 1) << 24 } else { 0 };
    let last = if few { n * t - 1 } else { 0 };
    let zz = if few { 0x100 } else { 0 };
    let m = |x: u32| x % 1024;
    // B and D keep the weights in one half of their memory, C and D have no sums.
    let b = matches!(schedule, Schedule::B | Schedule::D);
    let single = matches!(schedule, Schedule::C | Schedule::D);
    // Top bit of ctl for units 2 and 3.
    let top = if b { 1 << 31 } else { 0 };

    let mut c = Code::new();
    c.level(0, 0, Loop { n: [nt, 1, 1, 1], e: 2, s0: m(input * nx * ny), s1: 1, ..Default::default() });
    if b {
        let ch = line * kw * r * q;
        c.level(0, 1, Loop {
            n: [kh / r, dn / q, nx, ny],
            e: 11,
            s0: w * g * r,
            s1: 1,
            p: [hl(m(input), m(points * g * q)), m(input * nx) << 4, 0],
            ..Default::default()
        });
        c.level(0, 2, Loop {
            n: [r, 1, q, 1],
            e: 11,
            s0: w * g,
            s1: 1,
            p: [hl(points * g, g), (kw * g) << 4, 0],
            ..Default::default()
        });
        c.level(0, 3, Loop {
            n: [ow, yt, t, kw],
            e: 9,
            tot: n * k * q * t - 1,
            ctl: 0x40c0_0000 | (nin - 1) << 24,
            s0: sw * g,
            s1: 1,
            p: [(sh * w * g) << 4, g << 4, X80],
            ..Default::default()
        });
        c.level(1, 0, Loop {
            n: [ny, nt, 1, 1],
            e: 2,
            s0: m(ws * nx),
            p: [m(ws * nx * ny) << 4, 0, 0],
            ..Default::default()
        });
        c.level(1, 1, Loop {
            n: [1, kh / r, dn / q, nx],
            e: 11,
            s0: m(ch),
            p: [hl(m(ch * (kh / r)), m(ch)), m(ws) << 4, 0],
            ..Default::default()
        });
        c.level(1, 2, Loop {
            n: [t, kw, r, q],
            e: 9,
            tot: t * kw * r * q - 1,
            ctl: 0x4040_0000 | (nw - 1) << 24,
            s0: 32 * g,
            p: [hl(line * kw, line), (line * kw * r) << 4, X80],
            ..Default::default()
        });
    } else {
        c.level(0, 1, Loop {
            n: [1, 1, nx, ny],
            e: 11,
            s0: w * kh * g,
            s1: 1,
            p: [hl(m(input), m(input)), m(input * nx) << 4, 0],
            ..Default::default()
        });
        c.level(0, 2, Loop {
            n: [kh, 1, 1, dn],
            e: 11,
            s0: w * g,
            s1: 1,
            p: [hl(g, g), (points * g) << 4, 0],
            ..Default::default()
        });
        c.level(0, 3, Loop {
            n: [ow, yt, t, kw],
            e: 9,
            tot: n * k * dn * t - 1,
            ctl: 0x40c0_0000 | (nin - 1) << 24,
            s0: sw * g,
            s1: 1,
            p: [(sh * w * g) << 4, g << 4, X80],
            ..Default::default()
        });
        c.level(1, 0, Loop {
            n: [nx, ny, nt, 1],
            e: 2,
            ctl: 0x8000_0000,
            p: [(ws % 2048) << 20, 0, 0],
            ..Default::default()
        });
        c.level(1, 1, Loop {
            n: [t, kw, kh, dn],
            e: 9,
            tot: t * k * dn * ny * nx - 1,
            ctl: 0xc080_0000 | (nw - 1) << 24,
            s0: 32 * g,
            p: [hl(line * kw, line), (line * k % 2048) << 4, X80],
            ..Default::default()
        });
    }
    c.level(2, 0, Loop {
        n: [n, t, ny * nx, nt],
        ctl: top,
        p: [0x40, (4 * t) << 4, 0],
        ..Default::default()
    });

    if single {
        let parts = (nt * ny * nx).div_ceil(nout);
        c.level(3, 0, Loop { n: [parts, 1, 1, 1], e: 10, tag: o, ctl: top, ..Default::default() });
        c.level(3, 1, Loop {
            n: [ow, yt, t, nout],
            e: 25,
            tag: o,
            tot: n * t - 1,
            ctl: 0x4000_0000 | top | (nout - 1) << 24,
            s0: 1,
            p: [hl(ow, ow * t), (n * t) << 4, X80],
            ..Default::default()
        });
    } else {
        let sums = |e| Loop {
            n: [ow, yt, t, (k * dn - 1) * nt * ny * nx],
            e,
            tag: o,
            tot: last,
            ctl: hold | top,
            s0: 4 * t,
            p: [hl(4, 4 * ow * t), 0, zz],
            ..Default::default()
        };
        let e = if b { 2 } else { 10 };
        let one = || Loop { n: [1; 4], e, tag: o, ctl: top, ..Default::default() };
        c.level(2, 1, one());
        c.level(2, 2, sums(9));
        c.level(3, 0, one());
        c.level(3, 1, sums(25));
        c.level(3, 2, Loop {
            n: [nt * ny * nx, 1, 1, 1],
            e: 10,
            tag: n * t + o,
            ctl: top,
            ..Default::default()
        });
        c.level(3, 3, Loop {
            n: [ow, yt, t, 1],
            e: 25,
            tag: n * t + o,
            tot: n * t - 1,
            ctl: 0x4000_0000 | top,
            s0: 1,
            p: [hl(ow, ow * t), (n * t) << 4, X80],
            ..Default::default()
        });
    }

    let (f, mm) = if g == 2 { (0xc000, 0x3cc0_0000) } else { (0, 0x2d40_0000) };
    c.op(0x7a1, 0xffff_ff80, 0x10_1cff | f, 0x2400_0000);
    c.op(0x7a1, 0xffff_ff80, if b { 0x10_08ff } else { 0x10_04ff } | f, 0x2500_0000);
    c.op(0x2a82_8021, 0xd57d_7fa0, 0xa0df, 0x2600_0000);
    if !single {
        c.op(0x2a82_8061, 0xd57d_7fa0, if few { 0x10_a8df } else { 0xa8df }, 0x2604_0000);
    }
    c.op(0x8000_0029, 0x7fff_ff82, mm | 0x6_18fd, 0x2700_0028);
    c.op(0x8000_0069, 0x7fff_ff82, mm | 0x4_58fd, 0x2704_0018);
    if single {
        c.op(0x5505_0021, 0xaafa_ffc0, 0x10_90bf, 0x2800_0000);
        c.shift(j.out.e1, j.out.e2, 0x2820_0000);
        c.op(0x0154_1400, 0xfeab_ebff, 0x4012, 0x2900_0000);
        c.op(0x5505_0069, 0xaafa_ffc0, 0xbf, 0x2a00_0000);
    } else {
        c.op(0x5505_0061, 0xaafa_ffc0, 0x10_11bf, 0x2800_0000);
        c.op(0x0800_0000, 0x0001_0000, 0, 0x2820_0000);
        c.op(0x5505_0029, 0xaafa_ffc0, 0x14_90bf, 0x2804_0000);
        c.shift(j.out.e1, j.out.e2, 0x2824_0000);
        c.op(0x0154_1401, 0xfeab_ebff, if few { 0x4012 } else { 0x12 }, 0x2900_0000);
        c.op(0x0154_1400, 0xfeab_ebff, 0x5036, 0x2904_0000);
    }
    c.quant(&j.out, if schedule == Schedule::B { 0x1311 } else { 0x111 });
    c.op(u32::MAX, 0, 0, 0x2b08_0000);
    c.finish()
}

/// Rows computed again and the count that goes with it, for depthwise and pooling.
fn again(j: &Job, columns: u32) -> (u32, u32) {
    let (s, yt) = (&j.shape, j.plan.yt);
    let (again, late) = if j.geo.ny == 1 {
        (s.oh <= s.kh, s.kh)
    } else {
        (s.sh < s.kh, (s.kh - 1) / s.sh)
    };
    if again { (yt + late, columns * s.k() * yt) } else { (yt, 0) }
}

fn depthwise(j: &Job) -> Result<Vec<u32>> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let (d, k, e) = (s.groups_in(), s.k(), z.e);
    let (yt, w) = (p.yt, z.window);
    let x = z.ow / e;
    let points = z.my * z.rows * w * e;
    let (y2, nx) = (z.ny * yt, p.nx);
    let (rows, c2) = again(j, x);

    let mut c = Code::new();
    c.level(0, 0, Loop {
        n: [y2, nx, d, 1],
        e: 2,
        ctl: 0x8004_0000,
        s0: s.sh * w * e,
        p: [hl(points * nx % 2048, points % 2048), 0, 0],
        ..Default::default()
    });
    c.level(0, 1, Loop {
        n: [s.kw, s.kh, 1, x],
        e: 9,
        tot: x * k * rows - 1,
        ctl: 0xc080_0000 | (p.nin - 1) << 24,
        s0: e,
        p: [hl(e, w * e), (s.sw * e * e) << 4, X80],
        again: c2,
        ..Default::default()
    });
    c.level(1, 0, Loop {
        n: [y2, nx, d, 1],
        e: 2,
        p: [(k * e) << 20, 0, 0],
        ..Default::default()
    });
    c.level(1, 1, Loop {
        n: [s.kw, s.kh, 1, x],
        e: 9,
        tot: x * y2 * k * nx - 1,
        ctl: 0x4040_0000 | (p.nw - 1) << 24,
        s0: e,
        p: [hl(e, s.kw * e), 0, X80],
        ..Default::default()
    });
    c.level(2, 0, Loop {
        n: [1, x * nx, y2, d],
        s0: 4,
        s1: 1,
        p: [0, 4 << 4, 0],
        ..Default::default()
    });
    c.level(3, 0, Loop {
        n: [d * z.ny * nx / p.nout, 1, 1, 1],
        e: 2,
        tag: d,
        s1: 1,
        ..Default::default()
    });
    c.level(3, 1, Loop {
        n: [1, x, yt, p.nout],
        e: 25,
        tag: d,
        tot: x * yt - 1,
        ctl: 0x4000_0000 | (p.nout - 1) << 24,
        s0: 1,
        s1: 1,
        p: [hl(z.ow, e), (z.ow * yt) << 4, X80],
        ..Default::default()
    });
    let two = e == 2;
    let either = |a, b| if two { a } else { b };
    c.op(0x7a1, 0xffff_ff80, either(0x10_a4ff, 0x10_64ff), 0x2400_0000);
    c.op(0x7a1, 0xffff_ff80, either(0x10_d4ff, 0x10_64ff), 0x2500_0000);
    c.op(0x2_8021, 0xfffd_7f80, either(0xe0ff, 0xa0ff), 0x2600_0000);
    c.op(0x2_8021, 0xfffd_7f80, either(0x146_18ff, 0xd46_18ff), 0x2700_0008);
    c.op(0x2_8061, 0xfffd_7f80, either(0xc6_10ff, 0xcc6_10ff), 0x2704_0008);
    c.op(0x5_0021, 0xfffa_ff80, either(0x30_80ff, 0x10_80ff), 0x2800_0000);
    c.shift(j.out.e1 + either(0, 5), j.out.e2, 0x2820_0000);
    c.op(0x1400, 0xffff_ebfe, 0x4013, 0x2900_0000);
    c.op(0x5_0061, 0xfffa_ff80, 0xff, 0x2a00_0000);
    c.quant(&j.out, 0x1111);
    c.op(either(0xf, u32::MAX), 0, 0, 0x2b08_0000);
    c.finish()
}

fn pool(j: &Job) -> Result<Vec<u32>> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let (d, k, ow, w, yt) = (s.groups_in(), s.k(), z.ow, z.window, p.yt);
    let points = z.my * z.rows * w;
    let (y2, nx) = (z.ny * yt, p.nx);
    let step = (ow * y2) % 1024;
    let (rows, c2) = again(j, ow);

    let mut c = Code::new();
    c.level(0, 0, Loop {
        n: [y2, nx, d, 1],
        e: 2,
        ctl: 0x8004_0000,
        s0: s.sh * w,
        p: [hl(points * nx % 2048, points % 2048), 0, 0],
        ..Default::default()
    });
    c.level(0, 1, Loop {
        n: [s.kw, s.kh, 1, ow],
        e: 9,
        tot: ow * k * rows - 1,
        ctl: 0xc080_0000 | (p.nin - 1) << 24,
        s0: 1,
        p: [hl(1, w), s.sw << 4, X80],
        again: c2,
        ..Default::default()
    });
    c.level(3, 0, Loop { n: [d, 1, 1, 1], e: 2, s0: ow * y2 * nx % 1024, s1: 1, ..Default::default() });
    c.level(3, 1, Loop {
        n: [1, ow, y2, nx],
        e: 25,
        tot: ow * yt - 1,
        ctl: 0x4010_0000 | (p.nout - 1) << 24,
        s0: 1,
        s1: 1,
        p: [hl(ow, 1), step << 4, X80],
        ..Default::default()
    });
    c.op(0x7a1, 0xffff_ff80, 0x10_14ff, 0x2400_0000);
    c.op(0x2_8021, 0xfffd_7f80, 0x14c4_20ff, 0x2700_0008);
    c.op(0x2_8061, 0xfffd_7f80, 0x1444_20ff, 0x2704_0008);
    c.op(0x5_0021, 0xfffa_ff80, 0xc0ff, 0x2800_0000);
    c.op(0x1100_0000, 0x7_0020, 0, 0x2820_0000);
    c.op(0x1400, 0xffff_ebfe, 0x4013, 0x2900_0000);
    c.op(0x5_0061, 0xfffa_ff80, 0xff, 0x2a00_0000);
    let zero = j.out.zi;
    c.op(
        (zero.wrapping_neg() as u32 & 0xffff) << 16 | 0x1001,
        (zero as u32) << 18 | u32::from(zero > 0),
        0x8_0010,
        0x2b00_0000,
    );
    c.op(1, 0, 0, 0x2b08_0000);
    c.finish()
}

/// Output block of depthwise convolution and pooling: `ow` columns in one part, `ox` in memory.
pub(crate) fn pool_output(ow: u32, ox: u32, nx: u32, yt: u32, ny: u32, d: u32, nout: u32) -> Block {
    let mut u = vec![0u32; 22];
    u[0] = 0x58;
    u[2] = 0xa601;
    u[5] = u32::MAX;
    u[6] = ox;
    u[7] = ow;
    u[8] = ox * yt * d;
    u[9] = ox * d;
    u[10] = pair(ow - 1);
    u[11] = ox;
    u[12] = d - 1;
    u[14] = nx - 1;
    u[15] = pair(yt - 1);
    u[16] = ny - 1;
    u[17] = pair(ow * yt - 1);
    u[18] = 0x2000_0000;
    u[19] = nout - 1;
    Block { role: Role::Output, channel: 5, words: u }
}

/// Transfer blocks in the order of the file, addresses 0.
fn blocks(j: &Job) -> Result<Vec<Block>> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let (d, o, k) = (s.groups_in(), s.groups_out(), s.k());
    let (w, t) = (j.stride, o / p.nt);
    let is_conv = matches!(j.op, Op::Conv { .. });
    let block = |role, channel, words| Block { role, channel, words };

    // Input
    let padded = s.left != 0 || z.right != 0;
    let mut i = vec![0u32; if padded { 37 } else { 35 }];
    i[0] = i.len() as u32 * 4;
    let together = match p.schedule {
        Schedule::A | Schedule::C | Schedule::D => d,
        Schedule::B => p.q * p.g,
        Schedule::Single | Schedule::Few => 1,
    };
    i[2] = match j.op {
        Op::Conv { .. } => {
            if 2 * together - 1 > 0xff {
                fail!("{together} depth groups loaded together do not fit");
            }
            let kind = if p.nx > 1 { 0x0800_8641 } else { 0x0800_8a41 };
            kind | (2 * together - 1) << 20 | if p.g == 2 { 0x2000_0000 } else { 0 }
        }
        Op::Depthwise { .. } if z.e == 2 => 0x0818_a641,
        Op::Depthwise { .. } => 0x0810_a641,
        Op::MaxPool => 0x0810_a601,
    };
    i[3] = p.nt - 1;
    i[7] = u32::MAX;
    if d > 1 {
        (i[9], i[10]) = (w, w);
    }
    if p.nx > 1 {
        i[11] = z.ow * s.sw;
        i[12] = z.ow * s.sw - s.left;
        i[20] = p.nx - 1;
    }
    if z.my > 1 {
        let step = if is_conv { p.yt * s.sh } else { z.rows };
        i[13] = step * w * d;
        i[14] = (step - s.top) * w * d;
        i[22] = z.my - 1;
    }
    i[15] = w * d;
    i[17] = 1;
    i[18] = d - 1;
    i[19] = pair(z.window - 1);
    i[21] = pair(z.rows - 1);
    i[26] = z.right | s.left << 6 | z.bottom << 12 | s.top << 20;
    i[29] = p.nin - 1;
    if !matches!(j.op, Op::MaxPool) {
        let zi = j.out.zi as u32;
        i[31] = (zi | zi << 8) & 0xffff;
    }
    (i[32], i[33]) = (w * together, w * together);
    i[34] = pair(z.window - 1);
    if padded {
        i[35] = pair(s.left.saturating_sub(1));
        i[36] = pair(z.right.saturating_sub(1));
    }

    let constant = |kind: u32, n: u32, buffers: u32| {
        let mut c = vec![0u32; 30];
        c[0] = 0x78;
        c[2] = kind;
        c[7] = u32::MAX;
        (c[9], c[10]) = (n, n);
        c[16] = pair(n - 1);
        c[29] = buffers - 1;
        c
    };

    // Output
    let (ow, ox, yt, ny) = (z.ow, z.ox, p.yt, z.ny);
    let mut output = pool_output(ow, ox, p.nx, yt, ny, o, p.nout);
    let u = &mut output.words;
    if is_conv {
        u[2] = if p.nx > 1 { 0x9a09 } else { 0xa209 };
        u[6] = ox * t;
        u[12] = p.nt - 1;
        u[13] = pair(t - 1);
        u[17] = pair(ow * yt * t - 1);
        u[18] = match p.schedule {
            Schedule::C => o << 7,
            Schedule::D => o << 7 | 0x1000_0000,
            Schedule::B => (ow * yt * t + o) << 7 | 0x1000_0000,
            _ => (ow * yt * t + o) << 7,
        };
    } else if matches!(j.op, Op::Depthwise { .. }) {
        u[2] = 0xa609;
        u[18] |= d << 7;
    }

    Ok(match j.op {
        Op::Conv { .. } => {
            let ws = k * d * t * 32;
            let b = matches!(p.schedule, Schedule::B | Schedule::D);
            let ch = if b { 32 * p.g * t * s.kw * p.r * p.q } else { ws };
            let mut c = constant(0x8601, ch, p.nw);
            c[18] = ws / ch - 1;
            c[22] = p.nt - 1;
            if p.nt > 1 {
                (c[13], c[14]) = (ws, ws);
            }
            if b {
                c[20] = ny * p.nx - 1;
            }
            let bias = constant(0x38401, 4 * o, 1);
            let input = block(Role::Input, 2, i);
            if b {
                vec![input, block(Role::Weights, 0, c), block(Role::Bias, 1, bias), output]
            } else {
                vec![input, block(Role::Weights, 1, c), block(Role::Bias, 0, bias), output]
            }
        }
        Op::Depthwise { .. } => {
            let mut c = constant(if z.e == 2 { 0x8a601 } else { 0xa601 }, k, p.nw);
            (c[15], c[17]) = (k * d, k * d);
            c[18] = d - 1;
            vec![
                block(Role::Input, 1, i),
                block(Role::Weights, 0, c),
                block(Role::Bias, 2, constant(0x38401, 4 * d, 1)),
                output,
            ]
        }
        Op::MaxPool => vec![block(Role::Input, 1, i), output],
    })
}

/// Commands after the one for the code. Schedules A and C keep whole parts of
/// the weights, B and D use one half of the memory for them.
const WHOLE: &[u32] = &[
    0x10404, 0x408, 0x40404, 0x20408, 0x10408, 0x50408, 0x402, 0x100404, 0x80404, 0x800404, 0x20404,
];
const HALF: &[u32] = &[
    0x10404, 0x10408, 0x80404, 0x20408, 0x408, 0x50408, 0x402, 0x100404, 0x40404, 0x800404, 0x20404,
];
const DEPTHWISE: &[u32] = &[
    0x10404, 0x20408, 0x100404, 0x10408, 0x408, 0x50408, 0x402, 0x80404, 0x40404, 0x800404, 0x20404,
];
pub(crate) const POOL: &[u32] = &[0x10404, 0x10408, 0x50408, 0x402, 0x80404, 0x800404, 0x20404];

/// Commands of a layer as words, and how many commands they are.
/// `blocks` are channel and place of the transfer blocks, `after` see [`Piece`].
pub fn commands(after: &[u32], blocks: &[(u32, u32)], code: u32) -> (Vec<u32>, u32) {
    let mut w = vec![0x480, 0x80409];
    for &(channel, offset) in blocks {
        w.extend([channel << 16 | 0x803, offset]);
    }
    w.extend([0x70409, 0x801, code]);
    w.extend(after);
    let count = w.len() - blocks.len() - 1;
    (w, count as u32)
}
