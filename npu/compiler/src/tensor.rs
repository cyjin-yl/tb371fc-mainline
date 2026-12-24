// SPDX-License-Identifier: AGPL-3.0-only
//! Conversion between NHWC bytes and the order the NPU uses:
//! `[y][group of 32 channels][x][32 channels]`.

/// Bytes of a tensor in the order of the NPU.
pub fn size(h: u32, w: u32, d: u32) -> usize {
    h as usize * d.div_ceil(32) as usize * w as usize * 32
}

/// `memory` is the width in memory.
fn each(h: u32, w: u32, memory: u32, d: u32, mut f: impl FnMut(usize, usize, usize)) {
    let (h, w, memory, d) = (h as usize, w as usize, memory as usize, d as usize);
    let groups = d.div_ceil(32);
    for y in 0..h {
        for x in 0..w {
            for g in 0..groups {
                let n = (d - g * 32).min(32);
                f((y * w + x) * d + g * 32, ((y * groups + g) * memory + x) * 32, n);
            }
        }
    }
}

/// Panics if `nhwc` has not `h * w * d` bytes.
pub fn from_nhwc(nhwc: &[u8], h: u32, w: u32, d: u32) -> Vec<u8> {
    assert_eq!(nhwc.len(), h as usize * w as usize * d as usize);
    let mut out = vec![0; size(h, w, d)];
    each(h, w, w, d, |a, b, n| out[b..b + n].copy_from_slice(&nhwc[a..a + n]));
    out
}

/// `memory` is the width in memory, `w` or more; the other columns are left out.
/// Panics if `npu` has fewer than `size(h, memory, d)` bytes.
pub fn to_nhwc(npu: &[u8], h: u32, w: u32, memory: u32, d: u32) -> Vec<u8> {
    let mut out = vec![0; h as usize * w as usize * d as usize];
    each(h, w, memory, d, |a, b, n| out[a..a + n].copy_from_slice(&npu[b..b + n]));
    out
}
