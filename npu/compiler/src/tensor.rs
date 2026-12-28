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

fn padded(h: u32, w: u32, d: u32, bytes: usize, mut f: impl FnMut(usize, usize, usize)) {
    let (h, w, d) = (h as usize, w as usize, d as usize);
    let groups = d.div_ceil(32);
    let pixel = d * bytes;
    let block = 32 * bytes;
    for y in 0..h {
        for g in 0..groups {
            let n = (pixel - g * block).min(block);
            let a = y * w * pixel + g * block;
            let b = (y * groups + g) * w * block;
            for x in 0..w {
                f(a + x * pixel, b + x * block, n);
            }
        }
    }
}

/// Panics if `nhwc` has not `h * w * d` bytes.
pub fn from_nhwc(nhwc: &[u8], h: u32, w: u32, d: u32) -> Vec<u8> {
    grouped(nhwc, h, w, d, 1)
}

// Without a tail, packing and unpacking both transpose a matrix of full
// 32-channel blocks per image row. Drive the copy in destination order.
fn transpose<const N: usize>(src: &[u8], h: u32, rows: u32, cols: u32) -> Vec<u8> {
    let (rows, cols) = (rows as usize, cols as usize);
    let len = h as usize * rows * cols * N;
    let src = &src[..len];
    if len == 0 || rows == 1 || cols == 1 {
        return src.to_vec();
    }
    let mut out = vec![0; len];
    let src = src.as_chunks::<N>().0;
    let dst = out.as_chunks_mut::<N>().0;
    let plane = rows * cols;
    for (s, t) in src.chunks_exact(plane).zip(dst.chunks_exact_mut(plane)) {
        for (c, col) in t.chunks_exact_mut(rows).enumerate() {
            for (out, row) in col.iter_mut().zip(s.chunks_exact(cols)) {
                *out = row[c];
            }
        }
    }
    out
}

fn full_groups(src: &[u8], h: u32, rows: u32, cols: u32, bytes: usize) -> Vec<u8> {
    match bytes {
        1 => transpose::<32>(src, h, rows, cols),
        2 => transpose::<64>(src, h, rows, cols),
        _ => unreachable!(),
    }
}

fn grouped(nhwc: &[u8], h: u32, w: u32, d: u32, bytes: usize) -> Vec<u8> {
    assert_eq!(nhwc.len(), h as usize * w as usize * d as usize * bytes);
    if d.is_multiple_of(32) {
        return full_groups(nhwc, h, w, d / 32, bytes);
    }
    let mut out = vec![0; size(h, w, d) * bytes];
    padded(h, w, d, bytes, |a, b, n| out[b..b + n].copy_from_slice(&nhwc[a..a + n]));
    out
}

/// Panics if `npu` has fewer than `size(h, w, d)` bytes.
pub fn to_nhwc(npu: &[u8], h: u32, w: u32, d: u32) -> Vec<u8> {
    unpack(npu, h, w, d, 1)
}

pub(crate) fn unpack(npu: &[u8], h: u32, w: u32, d: u32, bytes: usize) -> Vec<u8> {
    if d.is_multiple_of(32) {
        return full_groups(npu, h, d / 32, w, bytes);
    }
    let mut out = vec![0; h as usize * w as usize * d as usize * bytes];
    padded(h, w, d, bytes, |a, b, n| out[a..a + n].copy_from_slice(&npu[b..b + n]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_layout_matches_channel_offsets() {
        for form in [Form::Groups, Form::Groups16] {
            let bytes = form.bytes();
            for w in [1u32, 2, 3, 32, 224] {
                for d in [1u32, 31, 32, 33, 63, 64, 96, 256, 1024] {
                    let (h, groups) = (2, d.div_ceil(32));
                    let n = (h * w * d) as usize * bytes;
                    let src: Vec<_> = (0..n).map(|i| (i % 251) as u8).collect();
                    let mut expected = vec![0; form.size(h, w, d)];
                    for y in 0..h {
                        for x in 0..w {
                            for c in 0..d {
                                let from = (y * w + x) * d + c;
                                let to = ((y * groups + c / 32) * w + x) * 32 + c % 32;
                                let (a, b) = (from as usize * bytes, to as usize * bytes);
                                expected[b..b + bytes].copy_from_slice(&src[a..a + bytes]);
                            }
                        }
                    }
                    assert_eq!(form.from_nhwc(&src, h, w, d), expected);
                    // The firmware may have allocated extra room at the end.
                    expected.extend([0xa5; 64]);
                    assert_eq!(unpack(&expected, h, w, d, bytes), src);
                }
            }
        }
    }
}
