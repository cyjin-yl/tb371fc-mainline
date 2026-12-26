// SPDX-License-Identifier: AGPL-3.0-only
//! Vertical strip tiling along the X axis for graphs wider than 224 columns.
//!
//! Splits a wide sub-graph into disjoint output X-strips `[out_x .. out_x + out_w)`
//! and propagates exact receptive-field intervals and explicit left/right padding
//! backward through every layer so each strip has all tensor widths `<= 224` and
//! produces bit-identical output to the untiled graph.

use std::collections::HashMap;

use crate::graph::{Graph, Input, Layer, Op, Padding};
use crate::lower::sizes;
use crate::text::Parsed;
use crate::{Result, fail};

/// Hardware column limit of NPU230 transfer blocks.
pub const MAX_WIDTH: u32 = 224;

/// One vertical X-strip of a wide part.
pub struct Strip {
    /// Starting output X column in the parent part output tensor.
    pub out_x: u32,
    /// Output width of this strip.
    pub out_w: u32,
    /// For each input of `parsed.graph`: `(parent_input_idx, x_start, x_end)` to crop
    /// from the parent part input tensor.
    pub in_slices: Vec<(usize, u32, u32)>,
    /// Cropped sub-graph for this strip (all tensor widths `<= 224`).
    pub parsed: Parsed,
}

/// Whether any input or layer output in `sizes` exceeds [`MAX_WIDTH`].
pub fn has_wide_tensor(sizes: &[Input]) -> bool {
    sizes.iter().any(|t| t.size.1 > MAX_WIDTH)
}

/// Crop an NHWC tensor `(h, w, d)` to columns `[x0 .. x1)`.
pub fn crop_x(data: &[u8], (h, w, d): (u32, u32, u32), x0: u32, x1: u32) -> Result<Vec<u8>> {
    let expected = h as usize * w as usize * d as usize;
    if data.len() != expected || x0 >= x1 || x1 > w {
        fail!("crop_x: bad slice {x0}..{x1} for {h}x{w}x{d} ({} bytes)", data.len());
    }
    let sw = (x1 - x0) as usize;
    let row_in = w as usize * d as usize;
    let row_out = sw * d as usize;
    let off = x0 as usize * d as usize;
    let mut out = Vec::with_capacity(h as usize * row_out);
    for y in 0..h as usize {
        let base = y * row_in + off;
        out.extend_from_slice(&data[base..base + row_out]);
    }
    Ok(out)
}

/// Paste a strip NHWC tensor `(h, out_w, d)` into `dst` `(h, w, d)` at column `out_x`.
pub fn paste_x(
    dst: &mut [u8],
    (h, w, d): (u32, u32, u32),
    out_x: u32,
    src: &[u8],
    out_w: u32,
) -> Result<()> {
    let expected_dst = h as usize * w as usize * d as usize;
    let expected_src = h as usize * out_w as usize * d as usize;
    if dst.len() != expected_dst || src.len() != expected_src || out_x + out_w > w {
        fail!("paste_x: bad paste at {out_x}+{out_w} into {h}x{w}x{d}");
    }
    let row_dst = w as usize * d as usize;
    let row_src = out_w as usize * d as usize;
    let off = out_x as usize * d as usize;
    for y in 0..h as usize {
        let d_base = y * row_dst + off;
        let s_base = y * row_src;
        dst[d_base..d_base + row_src].copy_from_slice(&src[s_base..s_base + row_src]);
    }
    Ok(())
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn lcm(a: u32, b: u32) -> u32 {
    if a == 0 || b == 0 { 1 } else { a / gcd(a, b) * b }
}

/// Output X-boundary alignment required so every `Interleave` receives aligned strip starts.
fn output_x_align(graph: &Graph) -> u32 {
    let n_in = graph.inputs.len();
    let mut align = vec![1u32; n_in + graph.layers.len()];
    for (i, l) in graph.layers.iter().enumerate() {
        let in_a = l.from.iter().fold(1u32, |acc, &t| lcm(acc, align[t]));
        align[n_in + i] = match l.op {
            Op::Interleave { sx, .. } => in_a.saturating_mul(sx).max(1),
            Op::Copy { .. } | Op::Relu { .. } | Op::Add { .. } | Op::Sub { .. } | Op::Mul { .. } | Op::Lut { .. } | Op::Concat | Op::Select { .. } => in_a,
            _ => 1,
        };
    }
    *align.last().unwrap_or(&1)
}

/// Build one cropped strip sub-graph covering output columns `[out_l .. out_r)`.
fn build_strip(graph: &Graph, all_sizes: &[Input], out_l: u32, out_r: u32) -> Result<Strip> {
    let n_in = graph.inputs.len();
    let n_layers = graph.layers.len();
    let out_w = out_r - out_l;
    if out_w == 0 || out_w > MAX_WIDTH {
        fail!("strip output width {out_w} is outside 1..={MAX_WIDTH}");
    }

    let mut need: Vec<Option<(u32, u32)>> = vec![None; n_in + n_layers];
    need[n_in + n_layers - 1] = Some((out_l, out_r));

    // Per-layer cropped op/padding and per-input required slice `(orig_tensor, in_l, in_r)`.
    let mut cropped_ops: Vec<Option<(Op, Padding)>> = vec![None; n_layers];
    let mut layer_reqs: Vec<Vec<(usize, u32, u32)>> = vec![Vec::new(); n_layers];

    for i in (0..n_layers).rev() {
        let Some((ox_l, ox_r)) = need[n_in + i] else {
            fail!("layer {i} is unused in strip");
        };
        if ox_r - ox_l > MAX_WIDTH {
            fail!("strip internal width {} exceeds {MAX_WIDTH}", ox_r - ox_l);
        }
        let l = &graph.layers[i];
        let mut reqs: Vec<(usize, u32, u32)> = Vec::with_capacity(l.from.len());
        let (new_op, new_pad) = match &l.op {
            Op::Copy { .. }
            | Op::Relu { .. }
            | Op::Add { .. }
            | Op::Sub { .. }
            | Op::Mul { .. }
            | Op::Lut { .. }
            | Op::Concat
            | Op::Select { .. } => {
                for &t in &l.from {
                    reqs.push((t, ox_l, ox_r));
                }
                (l.op.clone(), l.padding)
            }
            Op::Broadcast { oh, .. } => {
                let t = l.from[0];
                let (_, w_in, _) = all_sizes[t].size;
                if w_in == 1 {
                    reqs.push((t, 0, 1));
                } else {
                    reqs.push((t, ox_l, ox_r));
                }
                (Op::Broadcast { oh: *oh, ow: ox_r - ox_l }, l.padding)
            }
            Op::Reshape { .. } => {
                fail!("spatial reshape cannot be strip-tiled");
            }
            Op::Conv { .. } | Op::ConvLut { .. } | Op::Depthwise { .. } | Op::MaxPool | Op::AvgPool => {
                let t = l.from[0];
                let (h, w_in, d) = all_sizes[t].size;
                let sh = l.shape((h, w_in, d))?;
                if sh.kind == crate::graph::Kind::AveragePadded {
                    fail!("padded AvgPool cannot be strip-tiled because boundary window counts change quantization");
                }
                let (top, bottom) = match l.padding {
                    Padding::Explicit { top, bottom, .. } => (top, bottom),
                    Padding::Same => {
                        let top = sh.top;
                        let bottom = ((sh.oh - 1) * sh.sh + sh.kh).saturating_sub(top + h);
                        (top, bottom)
                    }
                    Padding::Valid => (0, 0),
                };
                let raw_l = i64::from(ox_l) * i64::from(sh.sw) - i64::from(sh.left);
                let raw_r = i64::from(ox_r - 1) * i64::from(sh.sw) + i64::from(sh.kw) - i64::from(sh.left);
                let in_l = raw_l.max(0) as u32;
                let in_r = raw_r.min(i64::from(w_in)) as u32;
                if in_l >= in_r || in_r - in_l > MAX_WIDTH {
                    fail!("strip input slice {in_l}..{in_r} is invalid or exceeds {MAX_WIDTH}");
                }
                let strip_left = (-raw_l).max(0) as u32;
                let strip_right = (raw_r - i64::from(w_in)).max(0) as u32;
                reqs.push((t, in_l, in_r));
                (l.op.clone(), Padding::Explicit { top, bottom, left: strip_left, right: strip_right })
            }
            Op::Interleave { sy, sx, oh, .. } => {
                if !ox_l.is_multiple_of(*sx) {
                    fail!("strip boundary {ox_l} is not a multiple of interleave sx={sx}");
                }
                let strip_ow = ox_r - ox_l;
                for (k, &t) in l.from.iter().enumerate() {
                    let px = (k as u32) % sx;
                    let count = if strip_ow > px { (strip_ow - px).div_ceil(*sx) } else { 0 };
                    if count == 0 {
                        fail!("interleave strip width {strip_ow} is too small for sx={sx}");
                    }
                    let in_l = ox_l / sx;
                    let in_r = in_l + count;
                    if in_r > all_sizes[t].size.1 || in_r - in_l > MAX_WIDTH {
                        fail!("interleave phase input slice {in_l}..{in_r} exceeds bounds");
                    }
                    reqs.push((t, in_l, in_r));
                }
                (Op::Interleave { sy: *sy, sx: *sx, oh: *oh, ow: strip_ow }, l.padding)
            }
        };

        for &(t, in_l, in_r) in &reqs {
            if t >= n_in {
                match need[t] {
                    None => need[t] = Some((in_l, in_r)),
                    Some(prev) if prev == (in_l, in_r) => {}
                    Some(prev) => {
                        fail!("tensor {t} has conflicting strip slices {prev:?} vs ({in_l}, {in_r})")
                    }
                }
            }
        }
        cropped_ops[i] = Some((new_op, new_pad));
        layer_reqs[i] = reqs;
    }

    // Collect distinct external input slices in deterministic order.
    let mut ext_map: HashMap<(usize, u32, u32), usize> = HashMap::new();
    let mut in_slices: Vec<(usize, u32, u32)> = Vec::new();
    let mut inputs: Vec<Input> = Vec::new();
    for reqs in &layer_reqs {
        for &(t, in_l, in_r) in reqs {
            if t < n_in && !ext_map.contains_key(&(t, in_l, in_r)) {
                let idx = in_slices.len();
                ext_map.insert((t, in_l, in_r), idx);
                in_slices.push((t, in_l, in_r));
                let orig = all_sizes[t];
                inputs.push(Input { size: (orig.size.0, in_r - in_l, orig.size.2), range: orig.range });
            }
        }
    }

    let mut layers = Vec::with_capacity(n_layers);
    for (i, l) in graph.layers.iter().enumerate() {
        let (op, padding) = cropped_ops[i].take().expect("cropped op present");
        let from: Vec<usize> = layer_reqs[i]
            .iter()
            .map(|&(t, in_l, in_r)| {
                if t < n_in {
                    ext_map[&(t, in_l, in_r)]
                } else {
                    in_slices.len() + (t - n_in)
                }
            })
            .collect();
        layers.push(Layer { op, from, kernel: l.kernel, stride: l.stride, padding });
    }

    let strip_graph = Graph { inputs, layers };
    let strip_sizes = sizes(&strip_graph)?;
    if has_wide_tensor(&strip_sizes) {
        fail!("strip still contains a tensor wider than {MAX_WIDTH}");
    }
    let parsed = Parsed::from_graph(strip_graph);
    parsed.compile()?;
    Ok(Strip { out_x: out_l, out_w, in_slices, parsed })
}

/// Partition a wide sub-graph into the fewest vertical X-strips that each compile cleanly.
pub fn tile_part(graph: &Graph) -> Result<Vec<Strip>> {
    let all_sizes = sizes(graph)?;
    let out_w = all_sizes.last().map_or(0, |t| t.size.1);
    let max_w = all_sizes.iter().map(|t| t.size.1).max().unwrap_or(0);
    if out_w == 0 || max_w <= MAX_WIDTH {
        fail!("graph does not need strip tiling");
    }
    let align = output_x_align(graph).max(1);
    let min_strips = max_w.div_ceil(MAX_WIDTH).max(2);
    let max_strips = (out_w / align).clamp(min_strips, 32);

    let mut last_err = None;
    for n in min_strips..=max_strips {
        let mut bounds = Vec::with_capacity(n as usize + 1);
        bounds.push(0u32);
        let mut valid = true;
        for s in 1..n {
            let raw = (out_w * s).div_ceil(n);
            let aligned = raw.div_ceil(align) * align;
            let prev = *bounds.last().unwrap();
            if aligned <= prev || aligned >= out_w {
                valid = false;
                break;
            }
            bounds.push(aligned);
        }
        if !valid {
            continue;
        }
        bounds.push(out_w);

        let mut strips = Vec::with_capacity(n as usize);
        let mut ok = true;
        for w in bounds.windows(2) {
            match build_strip(graph, &all_sizes, w[0], w[1]) {
                Ok(st) => strips.push(st),
                Err(e) => {
                    last_err = Some(e);
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Ok(strips);
        }
    }
    Err(last_err.unwrap_or_else(|| crate::Error("could not tile wide part into <=224-column strips".into())))
}
