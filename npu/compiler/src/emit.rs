// SPDX-License-Identifier: AGPL-3.0-only
//! Code, transfer blocks and commands of one layer.

use crate::few;
use crate::graph::{Kind, LutSegment, Shape, Weights};
use crate::lut;
use crate::lower::Scatter;
use crate::plan::{Geometry, LayerPlan, Schedule, add_slots};
use crate::quant::{Output, Quant};
use crate::{Result, fail};

/// The factors of the output stage of one layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Factors {
    /// quantisation of the (first) input
    pub input: Quant,
    pub out: Output,
    /// Form for few channels: `out` makes 16 bits, this makes 8 bits from them.
    pub second: Option<Output>,
    /// Average pooling with padding: one weight for each output place.
    pub means: Vec<u8>,
    /// Optional 64-segment cubic LUT table (standalone `Kind::Lut` or fused `ConvLut`).
    pub lut: Option<Box<[LutSegment; 64]>>,
}

/// Everything the emitter needs to know about a layer.
#[derive(Debug, Clone)]
pub struct Job<'a> {
    pub shape: Shape,
    pub output_bytes: u32,
    pub weights: Option<&'a Weights>,
    pub plan: LayerPlan,
    pub geo: Geometry,
    pub f: Factors,
    /// Depth groups of the input tensor (may exceed `shape.groups_in()` for sliced reads).
    pub in_groups: u32,
    /// Depth groups of the tensor that the output is a part of.
    pub groups: u32,
    /// Optional spatial scatter placement into the output tensor.
    pub scatter: Option<Scatter>,
    /// Hardware ReLU clamp (`bit 31` of final SHIFT instruction).
    pub relu: bool,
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
    /// Second direct DRAM input (DMA ch 2) for native elementwise `Mul`.
    Input2,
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
        self.shift_relu(x, e2, place, false);
    }

    pub fn shift_relu(&mut self, x: u32, e2: u32, place: u32, relu: bool) {
        let head = if relu { 0xd100_0000 } else { 0x5100_0000 };
        self.op(head, 0x7_0000 | x << 10 | e2 << 5, 0, place);
    }

    fn output_shift(&mut self, j: &Job, e1: u32, place: u32) {
        let pack = if j.output_bytes == 2 { 0x1100_0000 } else { 0x5100_0000 };
        self.op(pack | (u32::from(j.relu) << 31), 0x7_0000 | e1 << 10 | j.f.out.e2 << 5, 0, place);
    }

    pub fn lut_segments(&mut self, table: &[LutSegment; 64]) -> Result<()> {
        lut::validate(table)?;
        for (k, &seg) in table.iter().enumerate() {
            let (w0, w1) = lut::pack_segment(seg);
            self.op(w0, w1, 0, 0x2c00_0000 | ((k as u32) << 18));
        }
        Ok(())
    }

    pub fn quant(&mut self, o: &Output, k: u32) {
        self.op(
            // Zero points have 17 bits, that of the input with the other sign.
            (o.zi.wrapping_neg() as u32 & 0xffff) << 16 | k,
            (o.zo as u32) << 18
                | (o.zw.wrapping_mul(-2) as u32 & 0x3ffff)
                | (o.zi.wrapping_neg() >> 16) as u32 & 1,
            0x8_0000 | o.m << 3 | (o.zo as u32 & 0x1_ffff) >> 14,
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
    let half = matches!(j.plan.schedule, Schedule::B | Schedule::D);
    let (code, commands) = match j.shape.kind {
        Kind::Conv => (conv(j), if half { HALF } else { WHOLE }),
        Kind::Depthwise => (depthwise(j), DEPTHWISE),
        Kind::Max | Kind::Average => (pool(j), if j.shape.kind == Kind::Max { POOL } else { AVERAGE }),
        Kind::AveragePadded => (average_padded(j), AVERAGE_PADDED),
        Kind::Add | Kind::Sub => return Ok(vec![add(j)?]),
        Kind::Lut if j.output_bytes == 2 => (pool(j), POOL),
        Kind::Mul | Kind::Lut => return Ok(vec![mul_or_lut(j)?]),
    };
    let written = match j.scatter {
        Some(sc) => {
            let rows = (j.geo.written - 1) * sc.sy + sc.py + 1;
            crate::tensor::size(rows, sc.target_w, j.groups * 32)
        }
        None => crate::tensor::size(j.geo.written, j.geo.ox, j.groups * 32),
    };
    let written = written * j.output_bytes as usize;
    Ok(vec![Piece { code: code?, blocks: blocks(j)?, commands, written, room: written }])
}

fn conv(j: &Job) -> Result<Vec<u32>> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let (d, o, k) = (s.groups_in(), s.groups_out(), s.k());
    let d = d * s.bytes;
    let (kh, kw, sh, sw) = (s.kh, s.kw, s.sh, s.sw);
    let LayerPlan { schedule, g, nt, yt, nx, q, r, nin, nw, nout, .. } = *p;
    let (ow, ny, w) = (z.ow, z.ny, z.window);
    let (dn, t) = (d / g, o / nt);
    let out = j.output_bytes;
    let n = ow * yt;
    let step = s.bytes * g;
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
    // How often the sums are added up. A count has 16 bits: if it is too large, some
    // of the parts are counted one level further out.
    let (mut sums, mut outer, mut parts) = ((k * dn - 1) * nt * ny * nx, 1, nt * ny * nx);
    while sums > 65535 && parts > 1 {
        let f = (2..).find(|f| parts.is_multiple_of(*f)).unwrap_or(parts);
        (sums, outer, parts) = (sums / f, outer * f, parts / f);
    }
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
            s0: sw * step,
            s1: 1,
            p: [(sh * w * step) << 4, step << 4, X80],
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
            s0: w * kh * step,
            s1: 1,
            p: [hl(m(input), m(input)), m(input * nx) << 4, 0],
            ..Default::default()
        });
        c.level(0, 2, Loop {
            n: [kh, 1, 1, dn],
            e: 11,
            s0: w * step,
            s1: 1,
            p: [hl(step, step), (if s.bytes == 2 { 1 } else { points * g }) << 4, 0],
            ..Default::default()
        });
        c.level(0, 3, Loop {
            n: [ow, yt, t, kw],
            e: 9,
            tot: n * k * dn * t - 1,
            ctl: 0x40c0_0000 | (nin - 1) << 24,
            s0: sw * step,
            s1: 1,
            p: [(sh * w * step) << 4, step << 4, X80],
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
            s0: out,
            p: [hl(out * ow, out * ow * t), (out * n * t) << 4, X80],
            ..Default::default()
        });
    } else {
        let sums = |e| Loop {
            n: [ow, yt, t, sums],
            e,
            tag: o,
            tot: last,
            ctl: hold | top,
            s0: 4 * t,
            p: [hl(4, 4 * ow * t), 0, zz],
            ..Default::default()
        };
        let e = if b { 2 } else { 10 };
        let one = || Loop { n: [outer, 1, 1, 1], e, tag: o, ctl: top, ..Default::default() };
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
            s0: out,
            p: [hl(out * ow, out * ow * t), (out * n * t) << 4, X80],
            ..Default::default()
        });
    }

    let (f, mm) = if g == 2 { (0xc000, 0x3cc0_0000) } else { (0, 0x2d40_0000) };
    let mm = if j.output_bytes == 2 { mm & !(1 << 26) } else { mm };
    c.op(0x7a1, 0xffff_ff80, 0x10_1cff | f, 0x2400_0000);
    c.op(0x7a1, 0xffff_ff80, if b { 0x10_08ff } else { 0x10_04ff } | f, 0x2500_0000);
    c.op(0x2a82_8021, 0xd57d_7fa0, 0xa0df, 0x2600_0000);
    if !single {
        c.op(0x2a82_8061, 0xd57d_7fa0, if few { 0x10_a8df } else { 0xa8df }, 0x2604_0000);
    }
    c.op(0x8000_0029, 0x7fff_ff82, mm | 0x6_18fd, 0x2700_0028);
    c.op(0x8000_0069, 0x7fff_ff82, mm | 0x4_58fd, 0x2704_0018);
    if let Some(table) = j.f.lut.as_deref() {
        if single {
            c.op(0x5505_0021, 0xaafa_ffc0, 0x15_50bf, 0x2800_0000);
            c.op(0x5780_0000, 0x7_0000 | j.f.out.e1 << 10 | 8 << 5, 0, 0x2820_0000);
            c.op(0x0154_1400, 0xfeab_ebff, 0x4012, 0x2900_0000);
            c.op(0x5505_0069, 0xaafa_ffc0, 0xbf, 0x2a00_0000);
        } else {
            c.op(0x5505_0061, 0xaafa_ffc0, 0x10_11bf, 0x2800_0000);
            c.op(0x0800_0000, 0x0001_0000, 0, 0x2820_0000);
            c.op(0x5505_0029, 0xaafa_ffc0, 0x15_50bf, 0x2804_0000);
            c.op(0x5780_0000, 0x7_0000 | j.f.out.e1 << 10 | 8 << 5, 0, 0x2824_0000);
            c.op(0x0154_1401, 0xfeab_ebff, if few { 0x4012 } else { 0x12 }, 0x2900_0000);
            c.op(0x0154_1400, 0xfeab_ebff, 0x5036, 0x2904_0000);
        }
        c.lut_segments(table)?;
        let q_lut = Output { zo: 128, m: 1, ..j.f.out };
        c.quant(&q_lut, if schedule == Schedule::B { 0x1311 } else { 0x111 });
    } else {
        if single {
            c.op(0x5505_0021, 0xaafa_ffc0, 0x10_90bf, 0x2800_0000);
            c.output_shift(j, j.f.out.e1, 0x2820_0000);
            c.op(0x0154_1400, 0xfeab_ebff, 0x4012, 0x2900_0000);
            c.op(0x5505_0069, 0xaafa_ffc0, 0xbf, 0x2a00_0000);
        } else {
            c.op(0x5505_0061, 0xaafa_ffc0, 0x10_11bf, 0x2800_0000);
            c.op(0x0800_0000, 0x0001_0000, 0, 0x2820_0000);
            c.op(0x5505_0029, 0xaafa_ffc0, 0x14_90bf, 0x2804_0000);
            c.output_shift(j, j.f.out.e1, 0x2824_0000);
            c.op(0x0154_1401, 0xfeab_ebff, if few { 0x4012 } else { 0x12 }, 0x2900_0000);
            c.op(0x0154_1400, 0xfeab_ebff, 0x5036, 0x2904_0000);
        }
        c.quant(&j.f.out, if schedule == Schedule::B { 0x1311 } else { 0x111 });
    }
    c.op(u32::MAX, 0, 0, 0x2b08_0000);
    c.finish()
}

/// Rows computed again and the count that goes with it, for depthwise and pooling.
fn again(j: &Job, columns: u32) -> (u32, u32) {
    let (s, yt) = (&j.shape, j.plan.yt);
    if j.plan.no_again {
        return (yt, 0);
    }
    let (again, late) = if j.geo.ny == 1 {
        (s.oh <= s.kh, s.kh)
    } else {
        (s.sh < s.kh, (s.kh - 1) / s.sh)
    };
    if again { (yt + late, columns * s.k() * yt) } else { (yt, 0) }
}

fn depthwise(j: &Job) -> Result<Vec<u32>> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let out = j.output_bytes;
    let (d, k, e) = (s.groups_in(), s.k(), z.e);
    let (yt, w) = (p.yt, z.window);
    let x = z.ow / e;
    let wide = s.bytes == 2;
    // Slots from column to column: of the input, and with two columns at once of the weights too.
    let b = if wide { 2 } else { e };
    let points = z.my * z.rows * w * b;
    let (y2, nx) = (z.ny * yt, p.nx);
    let (rows, c2) = again(j, x);

    let mut c = Code::new();
    c.level(0, 0, Loop {
        n: [y2, nx, d, 1],
        e: 2,
        ctl: 0x8004_0000,
        s0: s.sh * w * b,
        p: [hl(points * nx % 2048, points % 2048), 0, 0],
        ..Default::default()
    });
    c.level(0, 1, Loop {
        n: [s.kw, s.kh, 1, x],
        e: 9,
        tot: x * k * rows - 1,
        ctl: 0xc080_0000 | (p.nin - 1) << 24,
        s0: b,
        p: [hl(b, w * b), (s.sw * e * b) << 4, X80],
        again: c2,
        ..Default::default()
    });
    c.level(1, 0, Loop {
        n: [y2, nx, d, 1],
        e: 2,
        p: [(k * b) << 20, 0, 0],
        ..Default::default()
    });
    c.level(1, 1, Loop {
        n: [s.kw, s.kh, 1, x],
        e: 9,
        tot: x * y2 * k * nx - 1,
        ctl: 0x4040_0000 | (p.nw - 1) << 24,
        s0: b,
        p: [hl(b, s.kw * b), 0, X80],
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
        p: [hl(z.ow * out, e * out), (z.ow * yt * out) << 4, X80],
        ..Default::default()
    });
    let two = e == 2;
    let either = |a, b| if two { a } else { b };
    // One column at once, of 16 or of 8 bit values.
    let one = |a, b| if wide { a } else { b };
    c.op(0x7a1, 0xffff_ff80, either(0x10_a4ff, one(0x10_54ff, 0x10_64ff)), 0x2400_0000);
    c.op(0x7a1, 0xffff_ff80, either(0x10_d4ff, one(0x10_54ff, 0x10_64ff)), 0x2500_0000);
    c.op(0x2_8021, 0xfffd_7f80, either(0xe0ff, 0xa0ff), 0x2600_0000);
    c.op(0x2_8021, 0xfffd_7f80, either(0x146_18ff, one(0x946_18ff, 0xd46_18ff)), 0x2700_0008);
    c.op(0x2_8061, 0xfffd_7f80, either(0xc6_10ff, one(0x8c6_10ff, 0xcc6_10ff)), 0x2704_0008);
    c.op(0x5_0021, 0xfffa_ff80, either(0x30_80ff, 0x10_80ff), 0x2800_0000);
    c.output_shift(j, j.f.out.e1 + either(0, one(4, 5)), 0x2820_0000);
    c.op(0x1400, 0xffff_ebfe, 0x4013, 0x2900_0000);
    c.op(0x5_0061, 0xfffa_ff80, 0xff, 0x2a00_0000);
    c.quant(&j.f.out, 0x1111);
    c.op(either(0xf, u32::MAX), 0, 0, 0x2b08_0000);
    c.finish()
}

/// Max pooling and average pooling without padding.
fn pool(j: &Job) -> Result<Vec<u32>> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let (d, k, ow, w, yt) = (s.groups_in(), s.k(), z.ow, z.window, p.yt);
    let b = s.bytes;
    let out = j.output_bytes;
    let pack = b > out;
    let wide = b == 2;
    let points = z.my * z.rows * w * b;
    let (y2, nx) = (z.ny * yt, p.nx);
    let (rows, c2) = again(j, ow * b);

    let mut c = Code::new();
    c.level(0, 0, Loop {
        n: [y2, nx, d, 1],
        e: 2,
        ctl: 0x8004_0000,
        s0: s.sh * w * b,
        p: [hl(points * nx % 2048, points % 2048), 0, 0],
        ..Default::default()
    });
    c.level(0, 1, Loop {
        n: [s.kw, s.kh, b, ow],
        e: 9,
        tot: ow * b * k * rows - 1,
        ctl: 0xc080_0000 | (p.nin - 1) << 24,
        s0: b,
        p: [hl(1, w * b), (s.sw * b) << 4, X80],
        again: c2,
        ..Default::default()
    });
    if s.kind == Kind::Average {
        // The total stands in the second place only.
        let c2 = k * d * nx * ow * y2 - 1;
        c.level(1, 0, Loop { n: [k, d * nx * ow, y2, 1], p: [0, 0, X80], ..Default::default() });
        let at = c.words.len() - 8;
        c.words[at..at + 4].copy_from_slice(&[0, c2 << 18, 0x4740_0000 | c2 >> 14, 0x2120_0000]);
    }
    c.level(3, 0, Loop { n: [d, 1, 1, 1], e: 2, s0: out * ow * y2 * nx % 1024, s1: 1, ..Default::default() });
    c.level(3, 1, Loop {
        n: [b, ow, y2, nx],
        e: 25,
        tot: b * ow * yt - 1,
        ctl: 0x4010_0000 | (p.nout - 1) << 24,
        s0: if pack { 0 } else { 1 },
        s1: if pack { 33 } else { 1 },
        p: [hl(out * ow, out), (out * ow * y2 % 1024) << 4, X80],
        ..Default::default()
    });
    if s.kind == Kind::Average {
        c.op(0x7a1, 0xffff_ff80, 0x10_64ff, 0x2400_0000);
        c.op(0x7a1, 0xffff_ff80, 0x10_10ff, 0x2500_0000);
        c.op(0x2_8021, 0xfffd_7f80, 0xc46_10ff, 0x2700_0008);
        c.op(0x2_8061, 0xfffd_7f80, 0xcc6_10ff, 0x2704_0008);
        c.op(0x5_0021, 0xfffa_ff80, 0x10_80ff, 0x2800_0000);
        c.shift(j.f.out.e1, j.f.out.e2, 0x2820_0000);
    } else {
        let either = |a, b| if wide { a } else { b };
        c.op(0x7a1, 0xffff_ff80, 0x10_14ff, 0x2400_0000);
        c.op(0x2_8021, 0xfffd_7f80, either(0x10c4_20ff, 0x14c4_20ff), 0x2700_0008);
        c.op(0x2_8061, 0xfffd_7f80, either(0x1044_20ff, 0x1444_20ff), 0x2704_0008);
        let lut = s.kind == Kind::Lut;
        c.op(0x5_0021, 0xfffa_ff80, if lut { 0x140ff } else { either(0x80ff, 0xc0ff) }, 0x2800_0000);
        let first = (if lut { 0x1780_0000 } else if wide && j.output_bytes == 1 { 0x5100_0000 } else { 0x1100_0000 }) | if j.relu { 0x8000_0000 } else { 0 };
        c.op(first, 0x7_0000 | j.f.out.e1 << 10 | j.f.out.e2 << 5, 0, 0x2820_0000);
    }
    c.op(0x1400, 0xffff_ebfe, 0x4013, 0x2900_0000);
    c.op(0x5_0061, 0xfffa_ff80, 0xff, 0x2a00_0000);
    if s.kind == Kind::Average {
        c.quant(&j.f.out, 0x1011);
        c.op(u32::MAX, 0, 0, 0x2b08_0000);
    } else {
        if let Some(table) = j.f.lut.as_deref() { c.lut_segments(table)?; }
        c.quant(&j.f.out, 0x1001);
        c.op(1, 0, 0, 0x2b08_0000);
    }
    c.finish()
}

/// Slots of the weights of one part of an average pooling with padding.
pub(crate) fn mean_slots(s: &Shape, p: &LayerPlan, z: &Geometry) -> u32 {
    (z.ow * p.yt * s.k()).div_ceil(32)
}

/// Average pooling with padding: a depthwise convolution with other weights for each output place.
fn average_padded(j: &Job) -> Result<Vec<u32>> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let (d, k, ow, w, yt) = (s.groups_in(), s.k(), z.ow, z.window, p.yt);
    let points = z.my * z.rows * w;
    let (nx, ny, y2, part) = (p.nx, z.ny, z.ny * yt, ow * yt);
    let size = mean_slots(s, p, z);
    let more = ny > 1 && s.sh < s.kh;
    let rows = yt + if more { (s.kh - 1) / s.sh } else { 0 };
    let again = if more { part * k } else { 0 };
    // Strides of the weights count bytes: four numbers of 16 bits from bit 1 on of s0 and s1.
    let bytes = |n: [u32; 4]| {
        let x = n.iter().rev().fold(0u128, |x, &n| x << 16 | u128::from(n)) << 1;
        ((x as u32 & 0x3ffff) >> 6, x as u32 & 0x3f, (x >> 18) as u32, (x >> 50) as u32)
    };
    if ow * k > 0xffff || 32 * size > 0xffff {
        fail!("the table of weights is too large");
    }

    let mut c = Code::new();
    c.level(0, 0, Loop {
        n: [nx, d, 1, 1],
        e: 2,
        s0: points % 1024,
        p: [hl(0, points * nx % 1024), 0, 0],
        ..Default::default()
    });
    c.level(0, 1, Loop {
        n: [ow, 1, yt, ny],
        e: 11,
        ctl: 0x20_0000,
        s0: s.sw,
        p: [hl(w * s.sh, 0), (w * s.sh * yt) << 4, 0],
        ..Default::default()
    });
    c.level(0, 2, Loop {
        n: [s.kw, s.kh, 1, 1],
        e: 9,
        tot: ow * k * rows - 1,
        ctl: 0x4040_0000 | (p.nin - 1) << 24,
        s0: 1,
        p: [hl(1, w), 0, X80],
        again,
        ..Default::default()
    });
    c.level(1, 0, Loop {
        n: [nx, d, 1, 1],
        e: 2,
        ctl: 0x8000_0000,
        s0: size * ny % 2048,
        p: [hl(0, size * ny * nx % 2048), 0, 0],
        ..Default::default()
    });
    let (s0, s1, p0, p1) = bytes([k, ow * k, ow * k, 32 * size]);
    c.level(1, 1, Loop {
        n: [ow, 1, yt, ny],
        e: 11,
        ctl: 0x8010_0000,
        s0,
        s1,
        p: [p0, p1, 0],
        ..Default::default()
    });
    let (s0, s1, p0, p1) = bytes([1, s.kw, 0, k]);
    c.level(1, 2, Loop {
        n: [s.kw, s.kh, 1, 1],
        e: 9,
        tot: part * k - 1,
        ctl: 0xc180_0000,
        s0,
        s1,
        p: [p0, p1, X80],
        again,
        ..Default::default()
    });
    c.level(3, 0, Loop { n: [d, 1, 1, 1], e: 2, s0: ow * y2 * nx % 1024, s1: 1, ..Default::default() });
    c.level(3, 1, Loop {
        n: [1, ow, y2, nx],
        e: 25,
        tot: part - 1,
        ctl: 0x4010_0000 | (p.nout - 1) << 24,
        s0: 1,
        s1: 1,
        p: [hl(ow, 1), (ow * y2 % 1024) << 4, X80],
        ..Default::default()
    });
    c.op(0x7a1, 0xffff_ff80, 0x10_18ff, 0x2400_0000);
    c.op(0x7a1, 0xffff_ff80, 0x10_68ff, 0x2500_0000);
    c.op(0x280_0021, 0xfd7f_ff80, 0x446_10ff, 0x2700_0008);
    c.op(0x280_0061, 0xfd7f_ff80, 0x4c6_10ff, 0x2704_0008);
    c.op(0x500_0021, 0xfaff_ff80, 0xc0ff, 0x2800_0000);
    c.op(0x1100_0000, 0x7_0000 | j.f.out.e2 << 5, 0, 0x2820_0000);
    c.op(0x14_0000, 0xffeb_fffe, 0x4013, 0x2900_0000);
    c.op(0x500_0061, 0xfaff_ff80, 0xff, 0x2a00_0000);
    c.quant(&j.f.out, 0x1011);
    c.op(1, 0, 0, 0x2b08_0000);
    c.finish()
}

/// Word of the first block of an add: slots from the first input to the second.
pub(crate) const GAP_WORD: usize = 15;

/// Sum of two tensors. The address of the input is that of the tensor that is
/// first in memory, and [`GAP_WORD`] is still 0.
fn add(j: &Job) -> Result<Piece> {
    let (p, out) = (&j.plan, &j.f.out);
    let Some(choice) = &p.add else { fail!("an add needs its own plan") };
    let width = j.output_bytes;
    let (a, e) = (choice.a, choice.e / width);
    let slots = add_slots(&j.shape, choice);
    let (m, x, t) = (slots / a, a / choice.e, p.nout * a / 4);

    let mut c = Code::new();
    c.level(0, 0, Loop {
        n: [2, x, m, 1],
        tot: 2 * x - 1,
        ctl: 0xc080_0000 | (p.nin - 1) << 24,
        s0: 2 * a / width,
        p: [hl(4 * a / width, 2 * e), (4 * a / width * m % 2048) << 4, X80],
        ..Default::default()
    });
    c.level(1, 0, Loop { n: [2, x, m, 1], s0: 2, ..Default::default() });
    c.level(2, 0, Loop { n: [1, x, m, 1], tag: t, s1: 1, ..Default::default() });
    c.level(3, 0, Loop {
        n: [x, p.nout, m.div_ceil(p.nout), 1],
        e: 24,
        tot: x - 1,
        ctl: 0x4000_0000 | (p.nout - 1) << 24,
        s0: choice.e,
        s1: 1,
        p: [hl(0, a), 0, X80],
        ..Default::default()
    });
    c.op(0x7a1, 0xffff_ff80, if e == 2 { 0x10_a0ff } else { 0x10_00ff }, 0x2400_0000);
    c.op(0x7a1, 0xffff_ff80, 0x10ff, 0x2500_0000);
    c.op(0xa1, 0xffff_ff00, 0xd0ff, 0x2600_0000);
    c.op(0xa1, 0xffff_ff00, 0x146_18ff, 0x2700_0008);
    let sub_bit = if j.shape.kind == Kind::Sub { 0x0100_0000 } else { 0 };
    c.op(0xe1, 0xffff_ff00, 0xc6_10ff | sub_bit, 0x2704_0008);
    c.op(0x121, 0xffff_fe80, (2 * e - 1) << 20 | 0x80ff, 0x2800_0000);
    c.output_shift(j, out.e1, 0x2820_0000);
    c.op(4, 0xffff_fffa, 0x4003, 0x2900_0000);
    c.op(0x161, 0xffff_fe80, 0xff, 0x2a00_0000);
    c.quant(out, 0x111);
    c.op(((1u64 << (2 * e)) - 1) as u32, 0, 0, 0x2b08_0000);

    let mut i = constant(if j.output_bytes == 2 { 0x38601 } else { 0x88601 }, a, p.nin);
    if m == 1 {
        (i[9], i[10]) = (0, 0);
    }
    i[17] = a;
    i[18] = m - 1;
    i[21] = pair(1);
    let mut bias = constant(0x38401, 4, 1);
    bias[28] = t * 128;
    let mut u = vec![0u32; 22];
    u[0] = 0x58;
    u[2] = if j.output_bytes == 2 { 0x38609 } else { 0x8609 };
    u[5] = u32::MAX;
    (u[6], u[11]) = (a, a);
    u[7] = slots;
    (u[10], u[17]) = (pair(a - 1), pair(a - 1));
    u[12] = m - 1;
    u[18] = 0x2000_0000;
    u[19] = p.nout - 1;
    let room = slots as usize * 32;
    Ok(Piece {
        code: c.finish()?,
        blocks: vec![
            Block { role: Role::Input, channel: 1, words: i },
            Block { role: Role::Bias, channel: 2, words: bias },
            Block { role: Role::Weights, channel: 0, words: constant(0x38401, 4, 1) },
            Block { role: Role::Output, channel: 5, words: u },
        ],
        commands: ADD,
        written: room,
        room,
    })
}

/// Native 8-bit elementwise multiply (20 ins) or standalone 8-bit 64-segment cubic LUT (84 ins).
fn mul_or_lut(j: &Job) -> Result<Piece> {
    let s = &j.shape;
    let is_lut = s.kind == Kind::Lut;
    let slots = crate::plan::mul_slots(s);
    let b = slots / 32;
    let p0_in = hl((32 * b) % 1024, 32);
    let p0_out = hl((32 * b) % 2048, 32);

    let mut c = Code::new();
    c.level(0, 0, Loop {
        n: [1, b, 1, 1],
        e: 0,
        ctl: 0x4740_0000,
        s0: 32,
        s1: 0,
        p: [p0_in, 0, X80],
        ..Default::default()
    });
    c.level(1, 0, Loop {
        n: [1, b, 1, 1],
        e: 0,
        ctl: 0x47c0_0000,
        s0: 32,
        s1: 1,
        p: [p0_in, 0, X80],
        ..Default::default()
    });
    c.level(3, 0, Loop {
        n: [1, b, 1, 1],
        e: 16,
        ctl: 0xc700_0000,
        s0: 32,
        s1: 0,
        p: [p0_out, 0, X80],
        ..Default::default()
    });
    c.op(0x7a1, 0xffff_ff80, 0x10_00ff, 0x2400_0000);
    c.op(0x7a1, 0xffff_ff80, 0x10_00ff, 0x2500_0000);
    let wide = s.bytes == 2;
    let mac = if wide { 0x0046_10ff } else { 0x0446_10ff };
    let kind = if wide { 0x38601 } else { 0x8601 };
    c.op(0xa1, 0xffff_ff00, mac, 0x2700_0008);
    c.op(0xe1, 0xffff_ff00, mac, 0x2704_0008);
    if is_lut {
        let Some(table) = j.f.lut.as_deref() else { fail!("lut step missing 64-segment table") };
        c.op(0x121, 0xffff_fe80, 0x01f1_80ff, 0x2800_0000);
        c.op(0x173f_ff80, 0x0007_0100, 0, 0x2820_0000);
        c.op(4, 0xffff_fffa, 0x4003, 0x2900_0000);
        c.op(0x161, 0xffff_fe80, 0xff, 0x2a00_0000);
        c.lut_segments(table)?;
        let zi = j.f.input.zero;
        c.op(
            (zi.wrapping_neg() as u32 & 0xffff) << 16 | 0x1011,
            0x0200_0000 | ((zi.wrapping_neg() >> 16) as u32 & 1),
            0x0008_000a,
            0x2b00_0000,
        );
    } else {
        c.op(0x121, 0xffff_fe80, if wide { 0x01f0_80ff } else { 0x01f0_c0ff }, 0x2800_0000);
        let sh0 = if j.relu { 0x9100_0000 } else { 0x1100_0000 };
        c.op(sh0, 0x7_0000 | j.f.out.e1 << 10 | j.f.out.e2 << 5, 0, 0x2820_0000);
        c.op(4, 0xffff_fffa, 0x4003, 0x2900_0000);
        c.op(0x161, 0xffff_fe80, 0xff, 0x2a00_0000);
        c.quant(&j.f.out, 0x1011);
    }
    c.op(u32::MAX, 0, 0, 0x2b08_0000);

    let make_in = |step_chunks: bool| {
        let mut blk = vec![0u32; 30];
        blk[0] = 0x78;
        blk[2] = kind;
        blk[7] = u32::MAX;
        if step_chunks && b > 1 {
            (blk[9], blk[10]) = (0x20, 0x20);
        }
        blk[16] = pair(31);
        blk[18] = b - 1;
        blk[29] = 7;
        blk
    };
    let in_a = make_in(true);
    let in_b = if is_lut {
        // Standalone 8-bit LUT multiplies by constant 0x80 (1024 bytes = 32 slots, repeated b times).
        make_in(false)
    } else {
        make_in(true)
    };
    let mut u = vec![0u32; 22];
    u[0] = 0x58;
    u[2] = kind;
    u[5] = u32::MAX;
    if b > 1 {
        u[6] = 0x20;
    }
    (u[10], u[17]) = (pair(31), pair(31));
    u[12] = b - 1;
    u[18] = 0x1000_0000;
    u[19] = 7;
    let room = slots as usize * 32;
    let second = if is_lut {
        Block { role: Role::Weights, channel: 2, words: in_b }
    } else {
        Block { role: Role::Input2, channel: 2, words: in_b }
    };
    Ok(Piece {
        code: c.finish()?,
        blocks: vec![
            Block { role: Role::Input, channel: 0, words: in_a },
            second,
            Block { role: Role::Output, channel: 5, words: u },
        ],
        commands: MUL,
        written: room,
        room,
    })
}

/// Block for bias and weights: `n` slots at once.
pub(crate) fn constant(kind: u32, n: u32, buffers: u32) -> Vec<u32> {
    let mut c = vec![0u32; 30];
    c[0] = 0x78;
    c[2] = kind;
    c[7] = u32::MAX;
    (c[9], c[10]) = (n, n);
    c[16] = pair(n - 1);
    c[29] = buffers - 1;
    c
}

/// Input block for 16 bit values, which have two slots for each point.
fn input16(j: &Job) -> Vec<u32> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let (d, depthwise) = (s.groups_in(), s.kind == Kind::Depthwise);
    let (g, row) = (2 * d, 2 * d * s.stride);
    let padded = s.left != 0 || z.right != 0;
    let mut i = vec![0u32; if d > 1 { 32 } else if padded { 37 } else { 35 }];
    i[0] = i.len() as u32 * 4;
    i[2] = if d > 1 { 0x3a601 } else { 0x813_a601 } | if depthwise { 0x40 } else { 0 };
    i[7] = u32::MAX;
    if d > 1 {
        (i[9], i[10]) = (2, 2);
    }
    if p.nx > 1 {
        i[11] = z.ow * s.sw * g;
        i[12] = (z.ow * s.sw - s.left) * g;
        i[20] = p.nx - 1;
    }
    if z.my > 1 {
        i[13] = z.rows * row;
        i[14] = (z.rows - s.top) * row;
        i[22] = z.my - 1;
    }
    i[15] = row;
    i[16] = pair(1);
    i[17] = g;
    i[18] = d - 1;
    i[19] = pair(z.window - 1);
    i[21] = pair(z.rows - 1);
    i[26] = z.right | s.left << 6 | z.bottom << 12 | s.top << 20;
    i[29] = p.nin - 1;
    if depthwise {
        i[31] = j.f.out.zi as u32 & 0xffff;
    }
    if d == 1 {
        (i[32], i[33]) = (row, row);
        i[34] = pair(2 * z.window - 1);
        if padded {
            i[35] = pair((2 * s.left).saturating_sub(1));
            i[36] = pair((2 * z.right).saturating_sub(1));
        }
    }
    i
}

/// Transfer blocks in the order of the file, addresses 0.
fn blocks(j: &Job) -> Result<Vec<Block>> {
    let (s, p, z) = (&j.shape, &j.plan, &j.geo);
    let (d, o, k) = (s.groups_in(), s.groups_out(), s.k());
    let (w, t) = (s.stride, o / p.nt);
    let is_conv = s.kind == Kind::Conv;
    let block = |role, channel, words| Block { role, channel, words };

    // Input
    let padded = s.left != 0 || z.right != 0;
    let mut i = vec![0u32; if padded { 37 } else { 35 }];
    i[0] = i.len() as u32 * 4;
    let together = match p.schedule {
        Schedule::A | Schedule::C | Schedule::D => d,
        Schedule::B => p.q * p.g,
        _ => 1,
    };
    i[2] = match s.kind {
        Kind::Conv => {
            if 2 * together - 1 > 0xff {
                fail!("{together} depth groups loaded together do not fit");
            }
            let kind = if p.nx > 1 { 0x0800_8641 } else { 0x0800_8a41 };
            kind | (2 * together - 1) << 20 | if p.g == 2 { 0x2000_0000 } else { 0 }
        }
        Kind::Depthwise if z.e == 2 => 0x0818_a641,
        Kind::Max => 0x0810_a601,
        _ => 0x0810_a641,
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
        i[13] = step * w * j.in_groups;
        i[14] = (step - s.top) * w * j.in_groups;
        i[22] = z.my - 1;
    }
    i[15] = w * j.in_groups;
    i[17] = 1;
    i[18] = d - 1;
    i[19] = pair(z.window - 1);
    i[21] = pair(z.rows - 1);
    i[26] = z.right | s.left << 6 | z.bottom << 12 | s.top << 20;
    i[29] = p.nin - 1;
    if s.kind != Kind::Max {
        let zi = j.f.out.zi as u32;
        i[31] = if j.output_bytes == 2 { zi & 0xffff } else { (zi | zi << 8) & 0xffff };
    }
    (i[32], i[33]) = (w * together, w * together);
    i[34] = pair(z.window - 1);
    if padded {
        i[35] = pair(s.left.saturating_sub(1));
        i[36] = pair(z.right.saturating_sub(1));
    }
    if j.output_bytes == 2 {
        i[2] = (i[2] & !0x80000) | 0x30000;
        for k in 9..=15 { i[k] *= 2; }
        i[16] = pair(1);
        i[17] = 2;
        i[32] *= 2;
        i[33] *= 2;
        i[34] = pair(2 * z.window - 1);
        if padded {
            i[35] = pair((2 * s.left).saturating_sub(1));
            i[36] = pair((2 * z.right).saturating_sub(1));
        }
    } else if s.bytes == 2 {
        i = input16(j);
    }

    // Output
    let (ow, ox, yt, ny) = (z.ow, z.ox, p.yt, z.ny);
    let (out_w, x_step, y_step) = match j.scatter {
        Some(sc) => {
            if sc.sx > 1 && ow != 1 {
                fail!("spatial x-scatter requires ow = 1, got {ow}");
            }
            (sc.target_w, if sc.sx > 1 { sc.sx } else { ow }, sc.sy)
        }
        None => (ox, ow, 1),
    };
    let mut u = vec![0u32; 22];
    u[0] = 0x58;
    u[2] = 0xa601;
    u[5] = u32::MAX;
    u[6] = out_w;
    u[7] = x_step;
    u[8] = out_w * yt * y_step * j.groups;
    u[9] = out_w * y_step * j.groups;
    u[10] = pair(ow - 1);
    u[11] = out_w;
    u[12] = d - 1;
    u[14] = p.nx - 1;
    u[15] = pair(yt - 1);
    u[16] = ny - 1;
    u[17] = pair(ow * yt - 1);
    u[18] = 0x2000_0000;
    u[19] = p.nout - 1;
    if is_conv {
        u[2] = if p.nx > 1 { 0x9a09 } else { 0xa209 };
        u[6] = out_w * t;
        u[12] = p.nt - 1;
        u[13] = pair(t - 1);
        u[17] = pair(ow * yt * t - 1);
        u[18] = match p.schedule {
            Schedule::C => o << 7,
            Schedule::D => o << 7 | 0x1000_0000,
            Schedule::B => (ow * yt * t + o) << 7 | 0x1000_0000,
            _ => (ow * yt * t + o) << 7,
        };
    } else if s.kind == Kind::Depthwise {
        u[2] = 0xa609;
        u[18] |= d << 7;
    }
    if j.output_bytes == 2 {
        u[2] |= 0x30000;
        for k in [6, 7, 8, 9, 11] { u[k] *= 2; }
        u[10] = pair(2 * ow - 1);
        u[17] = pair(2 * ow * yt * if is_conv { t } else { 1 } - 1);
    }
    let output = block(Role::Output, 5, u);

    Ok(match s.kind {
        Kind::Conv => {
            let ws = k * d * t * 32;
            let b = matches!(p.schedule, Schedule::B | Schedule::D);
            let ch = if b { 32 * p.g * t * s.kw * p.r * p.q } else { ws };
            let mut c = constant(if j.output_bytes == 2 { 0x88601 } else { 0x8601 }, ch, p.nw);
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
        Kind::Depthwise => {
            let mut c = constant(if z.e == 2 || s.bytes == 2 { 0x8a601 } else { 0xa601 }, k, p.nw);
            (c[15], c[17]) = (k * d, k * d);
            c[18] = d - 1;
            vec![
                block(Role::Input, 1, i),
                block(Role::Weights, 0, c),
                block(Role::Bias, 2, constant(0x38401, 4 * d, 1)),
                output,
            ]
        }
        Kind::Average => {
            vec![block(Role::Input, 1, i), block(Role::Weights, 0, constant(0x8401, 1, 8)), output]
        }
        Kind::AveragePadded => {
            let (size, parts) = (mean_slots(s, p, z), p.nx * ny);
            let mut c = constant(0xa601, size, 2);
            (c[9], c[10]) = (0, 0);
            if parts > 1 {
                (c[13], c[14]) = (size, size);
            }
            (c[15], c[17]) = (size, size);
            c[18] = d - 1;
            c[22] = parts - 1;
            vec![block(Role::Input, 0, i), block(Role::Weights, 1, c), output]
        }
        Kind::Max | Kind::Add | Kind::Sub | Kind::Mul | Kind::Lut => vec![block(Role::Input, 1, i), output],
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
const POOL: &[u32] = &[0x10404, 0x10408, 0x50408, 0x402, 0x80404, 0x800404, 0x20404];
const AVERAGE: &[u32] = &[
    0x10404, 0x10408, 0x408, 0x50408, 0x402, 0x80404, 0x40404, 0x800404, 0x20404,
];
const AVERAGE_PADDED: &[u32] = &[
    0x10404, 0x408, 0x10408, 0x50408, 0x402, 0x40404, 0x80404, 0x800404, 0x20404,
];
/// Also for the first layer of the form for few channels.
pub(crate) const ADD: &[u32] = &[
    0x10404, 0x20408, 0x100404, 0x408, 0x40404, 0x10408, 0x50408, 0x402, 0x80404, 0x800404, 0x20404,
];
/// Native elementwise Mul and standalone 8-bit cubic LUT (`B(0) B(2) B(5)`).
const MUL: &[u32] = &[
    0x10404, 0x408, 0x20408, 0x50408, 0x402, 0x40404, 0x100404, 0x800404, 0x20404,
];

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
