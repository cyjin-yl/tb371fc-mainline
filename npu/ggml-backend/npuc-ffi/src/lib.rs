// SPDX-FileCopyrightText: 2026 cyjin-yl
// SPDX-License-Identifier: AGPL-3.0-only
//! Single-owner C ABI. No references into the caller's graph survive a call.
use npuc::{
    Bias, Compiled, Graph, Input, Layer, LutFunc, Op, Padding, Range, Result, drm, fail,
    graph::Weights, reference,
};
use std::{
    collections::VecDeque,
    ffi::c_void,
    hash::{DefaultHasher, Hash, Hasher},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    ptr, slice,
};

const UNIT: Range = Range {
    min: -128.0,
    max: 127.0,
};
const CAPACITY: usize = 8;
const LINEAR: u32 = 6;

#[derive(Clone, Copy, PartialEq)]
struct Key {
    op: u32,
    m: u32,
    k: u32,
    n: u32,
    format: u32,
    weight_hash: u64,
    scale_hash: u64,
}

pub struct NpucPlan {
    key: Key,
    source: Vec<u8>,
    graph: Graph,
    compiled: Compiled,
    checksum: u64,
    channel_steps: Vec<f32>,
    out: Range,
    loaded: Option<(drm::Loaded, std::sync::Arc<drm::Device>)>,
}

#[derive(Default)]
pub struct NpucCache {
    plans: VecDeque<NpucPlan>,
    compilations: u64,
}

fn ffi<T: Default>(f: impl FnOnce() -> Result<T>) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            eprintln!("npuc: {e}");
            T::default()
        }
        Err(_) => {
            eprintln!("npuc: execution panicked");
            T::default()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn npuc_cache_new(precision: u32) -> *mut NpucCache {
    if precision != 0 {
        return ptr::null_mut();
    }
    Box::into_raw(Box::default())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn npuc_cache_free(cache: *mut NpucCache) {
    if !cache.is_null() {
        drop(unsafe { Box::from_raw(cache) });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn npuc_compile_count(cache: *const NpucCache) -> u64 {
    unsafe { cache.as_ref() }.map_or(0, |c| c.compilations)
}

fn shape(m: u32, n: u32) -> Result<()> {
    if !(16..=224).contains(&m) || !(32..=1024).contains(&n) || n % 32 != 0 {
        fail!("unsupported matrix {m} by {n}");
    }
    Ok(())
}

impl NpucCache {
    fn plan(
        &mut self,
        key: Key,
        source: &[u8],
        make: impl FnOnce() -> Result<(Op, Range, Range, Vec<f32>)>,
    ) -> Result<*mut NpucPlan> {
        // Verify packed bytes on hash matches, including an in-place model update.
        if let Some(i) = self
            .plans
            .iter()
            .position(|p| p.key == key && p.source == source)
        {
            if i != 0 {
                let hit = self.plans.remove(i).unwrap();
                self.plans.push_front(hit);
            }
        } else {
            let (op, range, out, channel_steps) = make()?;
            let count = if key.op <= 2 { 2 } else { 1 };
            let graph = Graph {
                inputs: vec![
                    Input {
                        size: (1, key.m, key.k),
                        range
                    };
                    count
                ],
                layers: vec![Layer {
                    op,
                    from: (0..count).collect(),
                    kernel: (1, 1),
                    stride: (1, 1),
                    padding: Padding::Valid,
                }],
            };
            // compile() verifies every transfer against its tensor or constant region.
            let compiled = npuc::compile(&graph)?;
            let checksum = compiled.hash();
            if self.plans.len() == CAPACITY {
                self.plans.pop_back();
            }
            self.plans.push_front(NpucPlan {
                key,
                graph,
                compiled,
                checksum,
                source: source.to_vec(),
                channel_steps,
                out,
                loaded: None,
            });
            self.compilations += 1;
        }
        Ok(&mut self.plans[0])
    }
}

type Decode = unsafe extern "C" fn(*const c_void, *mut f32, i64);

#[unsafe(no_mangle)]
pub unsafe extern "C" fn npuc_compile_linear_q8(
    cache: *mut NpucCache,
    m: u32,
    k: u32,
    n: u32,
    format: u32,
    weights: *const c_void,
    bytes: usize,
    decode: Option<Decode>,
) -> *mut NpucPlan {
    ffi(|| {
        shape(m, n)?;
        shape(m, k)?;
        let (block, width, scale_bytes) = match format {
            0 => (32, 34, 2),
            1 => (32, 18, 2),
            2 => (256, 144, 16),
            _ => fail!("unknown weight format"),
        };
        let Some(decode) = decode else {
            fail!("missing row decoder")
        };
        let row_size = k as usize / block * width;
        if cache.is_null()
            || weights.is_null()
            || (weights as usize) % 2 != 0
            || k as usize % block != 0
            || bytes != row_size * n as usize
        {
            fail!("bad weight buffer")
        }
        let source = unsafe { slice::from_raw_parts(weights.cast::<u8>(), bytes) };
        let mut h = DefaultHasher::new();
        source.hash(&mut h);
        let mut scales = DefaultHasher::new();
        for b in source.chunks_exact(width) {
            scales.write(&b[..scale_bytes]);
        }
        let key = Key {
            op: LINEAR,
            m,
            k,
            n,
            format,
            weight_hash: h.finish(),
            scale_hash: scales.finish(),
        };
        unsafe { &mut *cache }.plan(key, source, || {
            let mut data = vec![0; k as usize * n as usize];
            let mut row = vec![0.0; k as usize];
            let mut steps = Vec::with_capacity(n as usize);
            for (c, packed) in source.chunks_exact(row_size).enumerate() {
                unsafe { decode(packed.as_ptr().cast(), row.as_mut_ptr(), i64::from(k)) };
                let step = step(&row)?;
                steps.push(step);
                for (i, &w) in row.iter().enumerate() {
                    data[i * n as usize + c] = quant(w, step);
                }
            }
            let weights = Weights {
                data,
                range: UNIT,
                bias: Bias::Raw(vec![0; n as usize]),
            };
            // All channels use integer codes. Restore the individual weight and
            // token steps after the convolution. Reserve headroom for summation.
            let gain = 2.0 * (k as f32).sqrt() * 127.0;
            let out = scaled(gain);
            Ok((
                Op::Conv {
                    channels: n,
                    weights,
                    out,
                },
                UNIT,
                out,
                steps,
            ))
        })
    })
}

fn scaled(step: f32) -> Range {
    Range {
        min: -128.0 * step,
        max: 127.0 * step,
    }
}

fn pointwise(cache: *mut NpucCache, op: u32, m: u32, n: u32, radius: f32) -> Result<*mut NpucPlan> {
    shape(m, n)?;
    if cache.is_null() || !radius.is_finite() || !(0.125..=65536.0).contains(&radius) {
        fail!("bad pointwise parameters");
    }
    let key = Key {
        op,
        m,
        k: n,
        n,
        format: 0,
        weight_hash: 0,
        scale_hash: radius.to_bits().into(),
    };
    unsafe { &mut *cache }.plan(key, &[], || {
        let range = scaled(radius / 127.0);
        // GELU and SiLU bottom out above -0.28. Spend most codes on the positive side.
        let out = if op == 3 || op == 4 {
            Range {
                min: -0.3,
                max: radius,
            }
        } else {
            range
        };
        let kind = match op {
            0 => Op::Add { out },
            1 => Op::Sub { out, relu: false },
            2 => Op::Mul { out, relu: false },
            3 => Op::Lut {
                func: LutFunc::Gelu,
                out,
            },
            4 => Op::Lut {
                func: LutFunc::Silu,
                out,
            },
            5 => Op::Relu { out },
            _ => fail!("unknown pointwise operation"),
        };
        Ok((kind, range, out, Vec::new()))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn npuc_compile_elemwise_op(
    cache: *mut NpucCache,
    op: u32,
    m: u32,
    n: u32,
) -> *mut NpucPlan {
    ffi(|| {
        if op > 2 {
            fail!("expected binary operation")
        }
        pointwise(cache, op, m, n, 1.0)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn npuc_compile_lut_activation(
    cache: *mut NpucCache,
    op: u32,
    m: u32,
    n: u32,
    radius: f32,
) -> *mut NpucPlan {
    ffi(|| {
        if !(3..=5).contains(&op) {
            fail!("expected activation")
        }
        pointwise(cache, op, m, n, radius)
    })
}

fn peak(data: &[f32]) -> Result<f32> {
    let mut max = 0.0_f32;
    for &v in data {
        if !v.is_finite() {
            fail!("nonfinite tensor")
        }
        max = max.max(v.abs());
    }
    Ok(max)
}
fn step(data: &[f32]) -> Result<f32> {
    Ok((peak(data)? / 127.0).max(f32::MIN_POSITIVE))
}
fn quant(v: f32, s: f32) -> u8 {
    (128.0 + (v / s).round()) as u8
}

// The DRM driver permits one open file. Share it across all active plans and
// streams, and release it with the last plan. Do not cache a failed open.
fn device() -> Result<std::sync::Arc<drm::Device>> {
    use std::sync::{Arc, Mutex, Weak};
    static DEVICE: Mutex<Weak<drm::Device>> = Mutex::new(Weak::new());
    let mut guard = DEVICE
        .lock()
        .map_err(|_| npuc::Error("device lock poisoned".into()))?;
    if let Some(dev) = guard.upgrade() {
        return Ok(dev);
    }
    let dev = Arc::new(drm::Device::open(Path::new("/dev/accel/accel0"))?);
    *guard = Arc::downgrade(&dev);
    Ok(dev)
}

enum Engine {
    Hardware,
    Planned,
    Graph,
}

impl NpucPlan {
    // Typical dots fit the calibrated range. For strongly correlated inputs,
    // recover only rail values from the original integer codes before scaling.
    // The raw buffer always remains the actual accelerator output.
    fn dot(&self, codes: &[u8], i: usize) -> f32 {
        let (n, k) = (self.key.n as usize, self.key.k as usize);
        let Op::Conv { weights, .. } = &self.graph.layers[0].op else {
            unreachable!()
        };
        let row = i / n * k;
        codes[row..row + k]
            .iter()
            .zip(weights.data[i % n..].iter().step_by(n))
            .map(|(&a, &b)| (i32::from(a) - 128) * (i32::from(b) - 128))
            .sum::<i32>() as f32
    }

    fn run(
        &mut self,
        x: &[f32],
        y: &[f32],
        engine: Engine,
    ) -> Result<(Vec<u8>, Vec<f64>, Vec<u8>)> {
        let mut input = Vec::with_capacity(x.len());
        let mut factors = Vec::with_capacity(self.key.m as usize);
        let mut inputs = Vec::with_capacity(2);
        if self.key.op == LINEAR {
            for row in x.chunks_exact(self.key.k as usize) {
                let s = step(row)?;
                factors.push(f64::from(s));
                input.extend(row.iter().map(|&v| quant(v, s)));
            }
        } else if !y.is_empty() {
            // Peaks are finite f32 values but their sum or product can exceed f32::MAX.
            // Keep the scale wide through dequantization, including zero output codes.
            let a = f64::from(peak(x)?);
            let b = f64::from(peak(y)?);
            let (sx, sy, factor) = if self.key.op == 2 {
                (a, b, a * b)
            } else {
                // A shared step spanning the sum of the two peaks bounds both A+B and A-B.
                let r = a + b;
                (r, r, r)
            };
            factors.push(factor);
            let dx = ((sx / 127.0) as f32).max(f32::MIN_POSITIVE);
            let dy = ((sy / 127.0) as f32).max(f32::MIN_POSITIVE);
            input.extend(x.iter().map(|&v| quant(v, dx)));
            inputs.push(y.iter().map(|&v| quant(v, dy)).collect());
        } else {
            let s = self.graph.inputs[0].range.quant()?.scale;
            if peak(x)? > self.graph.inputs[0].range.max {
                fail!("activation exceeds calibrated range")
            }
            factors.push(1.0);
            input.extend(x.iter().map(|&v| quant(v, s)));
        }
        inputs.insert(0, input);
        let raw = match engine {
            Engine::Hardware => {
                if self.loaded.is_none() {
                    if self.compiled.hash() != self.checksum {
                        fail!("network checksum mismatch")
                    }
                    let dev = device()?;
                    self.loaded = Some((dev.load(&self.compiled)?, dev));
                }
                self.loaded.as_mut().unwrap().0.run(&inputs)?
            }
            Engine::Graph => reference::run(&self.graph, &inputs, Default::default())?,
            Engine::Planned => reference::run_plans(
                &npuc::lower(&self.graph)?,
                &self.compiled.plans,
                &inputs,
                Default::default(),
            )?,
        };
        Ok((raw, factors, inputs.swap_remove(0)))
    }
}

macro_rules! runner {
    ($name:ident,$engine:expr) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(
            plan: *mut NpucPlan,
            x: *const f32,
            nx: usize,
            y: *const f32,
            ny: usize,
            out: *mut f32,
            count: usize,
            raw: *mut u8,
            raw_count: usize,
        ) -> i32 {
            let success = ffi(|| {
                let Some(p) = (unsafe { plan.as_mut() }) else {
                    fail!("no plan")
                };
                let key = p.key;
                if nx != (key.m * key.k) as usize
                    || ny != if key.op <= 2 { nx } else { 0 }
                    || count != (key.m * key.n) as usize
                    || x.is_null()
                    || !x.is_aligned()
                    || (ny != 0 && (y.is_null() || !y.is_aligned()))
                    || out.is_null()
                    || !out.is_aligned()
                    || raw_count != if raw.is_null() { 0 } else { count }
                {
                    fail!("bad tensor buffer")
                }
                let xs = unsafe { slice::from_raw_parts(x, nx) };
                let ys = if ny == 0 {
                    &[]
                } else {
                    unsafe { slice::from_raw_parts(y, ny) }
                };
                let (bytes, factors, codes) = p.run(xs, ys, $engine)?;
                if bytes.len() != count {
                    fail!("wrong output size")
                }
                let q = p.out.quant()?;
                let dst = unsafe { slice::from_raw_parts_mut(out, count) };
                for (i, (&v, d)) in bytes.iter().zip(dst).enumerate() {
                    let factor = if key.op == LINEAR {
                        factors[i / key.n as usize] * f64::from(p.channel_steps[i % key.n as usize])
                    } else {
                        factors[0]
                    };
                    let value = if key.op == LINEAR && (v == 0 || v == 255) {
                        p.dot(&codes, i)
                    } else {
                        (i32::from(v) - q.zero) as f32 * q.scale
                    };
                    *d = (f64::from(value) * factor) as f32;
                }
                if !raw.is_null() {
                    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), raw, count) }
                }
                Ok(true)
            });
            if success { 0 } else { -1 }
        }
    };
}
runner!(npuc_run_accel0, Engine::Hardware);
runner!(npuc_run_reference, Engine::Planned);
runner!(npuc_run_graph, Engine::Graph);

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finite_binary_results_with_peaks_above_f32_scale() {
        let mut c = NpucCache::default();
        for (op, a, b) in [(0, 3e38, -3e38), (1, 3e38, 3e38), (2, 1e20, 1e20)] {
            let p = pointwise(&mut c, op, 16, 32, 1.0).unwrap();
            let mut x = [a; 512];
            let mut y = [b; 512];
            if op == 2 {
                x[0] = 0.0;
                y[1..].fill(0.0);
            }
            let mut dst = [f32::NAN; 512];
            let rc = unsafe {
                npuc_run_reference(
                    p,
                    x.as_ptr(),
                    512,
                    y.as_ptr(),
                    512,
                    dst.as_mut_ptr(),
                    512,
                    ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(rc, 0);
            assert_eq!(dst, [0.0; 512]);
        }
    }

    #[test]
    fn lru_refresh_and_scale_change() {
        let mut c = NpucCache::default();
        for i in 0..CAPACITY {
            pointwise(&mut c, 3, 32, 32, 2.0_f32.powi(i as i32)).unwrap();
        }
        pointwise(&mut c, 3, 32, 32, 1.0).unwrap();
        pointwise(&mut c, 4, 32, 32, 1.0).unwrap();
        pointwise(&mut c, 3, 32, 32, 1.0).unwrap();
        assert_eq!(c.compilations, CAPACITY as u64 + 1);
        pointwise(&mut c, 3, 32, 32, 2.0).unwrap();
        assert_eq!(c.compilations, CAPACITY as u64 + 2);
    }
    #[test]
    fn bad_lengths_leave_destination_untouched() {
        let mut c = NpucCache::default();
        let p = pointwise(&mut c, 1, 16, 32, 1.0).unwrap();
        let mut dst = [42.0; 512];
        let x = [0.0; 512];
        let rc = unsafe {
            npuc_run_reference(
                p,
                x.as_ptr(),
                512,
                x.as_ptr(),
                511,
                dst.as_mut_ptr(),
                512,
                ptr::null_mut(),
                0,
            )
        };
        assert_ne!(rc, 0);
        assert_eq!(dst, [42.0; 512]);
        assert!(npuc_cache_new(1).is_null());
    }
}
