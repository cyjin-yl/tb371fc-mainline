// SPDX-License-Identifier: AGPL-3.0-only
//! Conversion between NHWC bytes and the order the NPU uses:
//! `[y][group of 32 channels][x][32 channels]`.

/// How the input of a network lies in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// `[y][group of 32 channels][x][32 channels]`
    Groups,
    /// Same group order with two little-endian bytes per channel.
    Groups16,
    /// `[channel][rows][slots * 32 columns]` for few channels. Everything that is
    /// not the image has the value `fill`; the image starts at `top` and `left`.
    Planes { rows: u32, slots: u32, top: u32, left: u32, fill: u8 },
}

impl Form {
    pub(crate) fn bytes(self) -> usize {
        if self == Form::Groups16 { 2 } else { 1 }
    }

    pub fn size(&self, h: u32, w: u32, d: u32) -> usize {
        match *self {
            Form::Groups | Form::Groups16 => size(h, w, d) * self.bytes(),
            Form::Planes { rows, slots, .. } => d as usize * rows as usize * slots as usize * 32,
        }
    }

    /// Panics if `nhwc` has not `h * w * d` bytes.
    pub fn from_nhwc(&self, nhwc: &[u8], h: u32, w: u32, d: u32) -> Vec<u8> {
        let Form::Planes { rows, slots, top, left, fill } = *self else {
            return grouped(nhwc, h, w, d, self.bytes());
        };
        assert_eq!(nhwc.len(), h as usize * w as usize * d as usize);
        let mut out = vec![fill; self.size(h, w, d)];
        let width = slots as usize * 32;
        // A large stride or "valid" can leave out the last columns.
        let columns = (w as usize).min(width - left as usize);
        for c in 0..d as usize {
            for y in 0..h as usize {
                let to = (c * rows as usize + top as usize + y) * width + left as usize;
                for x in 0..columns {
                    out[to + x] = nhwc[(y * w as usize + x) * d as usize + c];
                }
            }
        }
        out
    }
}

/// Bytes of a tensor in the order of the NPU.
pub fn size(h: u32, w: u32, d: u32) -> usize {
    h as usize * d.div_ceil(32) as usize * w as usize * 32
}

fn each(h: u32, w: u32, d: u32, mut f: impl FnMut(usize, usize, usize)) {
    let (h, w, d) = (h as usize, w as usize, d as usize);
    let groups = d.div_ceil(32);
    for y in 0..h {
        for x in 0..w {
            for g in 0..groups {
                let n = (d - g * 32).min(32);
                f((y * w + x) * d + g * 32, ((y * groups + g) * w + x) * 32, n);
            }
        }
    }
}

/// Panics if `nhwc` has not `h * w * d` bytes.
pub fn from_nhwc(nhwc: &[u8], h: u32, w: u32, d: u32) -> Vec<u8> {
    grouped(nhwc, h, w, d, 1)
}

fn grouped(nhwc: &[u8], h: u32, w: u32, d: u32, bytes: usize) -> Vec<u8> {
    assert_eq!(nhwc.len(), h as usize * w as usize * d as usize * bytes);
    let mut out = vec![0; size(h, w, d) * bytes];
    each(h, w, d, |a, b, n| out[b * bytes..(b + n) * bytes].copy_from_slice(&nhwc[a * bytes..(a + n) * bytes]));
    out
}

/// Panics if `npu` has fewer than `size(h, w, d)` bytes.
pub fn to_nhwc(npu: &[u8], h: u32, w: u32, d: u32) -> Vec<u8> {
    unpack(npu, h, w, d, 1)
}

pub(crate) fn unpack(npu: &[u8], h: u32, w: u32, d: u32, bytes: usize) -> Vec<u8> {
    let mut out = vec![0; h as usize * w as usize * d as usize * bytes];
    each(h, w, d, |a, b, n| out[a * bytes..(a + n) * bytes].copy_from_slice(&npu[b * bytes..(b + n) * bytes]));
    out
}
