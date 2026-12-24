// SPDX-License-Identifier: AGPL-3.0-only
//! Puts the layers together: network file, constants, patch list.

use crate::emit::{self, ADDRESS_WORD, Job, Role};
use crate::few;
use crate::graph::{Graph, Op, Shape};
use crate::plan::{self, LayerPlan, Schedule};
use crate::quant::{self, Output, Quant};
use crate::tensor::Form;
use crate::{Result, fail, up};

const HEADER: u32 = 0x40;
/// Tensors above this size are refused. Keeps the arithmetic in 32 bits.
const MAX_TENSOR: u64 = 64 << 20;

/// Which buffer a record of the relocation table is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Buffer {
    Input,
    Output,
    Intermediate,
    Constants,
}

/// A place in the network that takes `address of the buffer + value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Relocation {
    pub buffer: Buffer,
    /// relative to the chunk
    pub place: u32,
    pub value: u32,
}

/// One entry of the patch list for the firmware, without the final one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Patch {
    pub tensor: u32,
    /// relative to the chunk
    pub place: u32,
}

/// A compiled graph. Addresses are not filled in yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    /// Header, chunk and relocation table.
    pub file: Vec<u8>,
    pub chunk_size: u32,
    pub constants: Vec<u8>,
    pub intermediate_size: usize,
    /// Bytes of the output buffer. Can be more than the tensor has.
    pub output_size: usize,
    pub input: (u32, u32, u32),
    pub input_form: Form,
    pub output: (u32, u32, u32),
    /// Columns of the output in memory. Can be more than the output has.
    pub output_width: u32,
    /// Layers in the file; the form for few channels has two for one operation.
    pub layers: u32,
    pub relocations: Vec<Relocation>,
    pub input_patch: Patch,
    pub output_patch: Patch,
    pub plans: Vec<LayerPlan>,
}

impl Compiled {
    /// Size of the header and the chunk.
    pub fn first_block_size(&self) -> u32 {
        HEADER + self.chunk_size
    }

    /// The file with the addresses of the constants and of the buffer for the
    /// tensors between layers. Input and output stay 0 for the patches.
    pub fn place(&self, constants: u32, intermediate: u32) -> Vec<u8> {
        let mut file = self.file.clone();
        for r in &self.relocations {
            let base = match r.buffer {
                Buffer::Constants => constants,
                Buffer::Intermediate => intermediate,
                Buffer::Input | Buffer::Output => continue,
            };
            let at = (HEADER + r.place) as usize;
            file[at..at + 4].copy_from_slice(&base.wrapping_add(r.value).to_le_bytes());
        }
        file
    }

    /// FNV-1a over file and constants, to recognise a network again.
    pub fn hash(&self) -> u64 {
        self.file.iter().chain(&self.constants).fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
    }
}

fn bytes(words: &[u32]) -> impl Iterator<Item = u8> + '_ {
    words.iter().flat_map(|w| w.to_le_bytes())
}

/// Quantisation of the input, then of the output of every layer, and the factors.
pub fn factors(graph: &Graph) -> Result<(Quant, Vec<Output>)> {
    let first = graph.range.quant()?;
    let mut range = graph.range;
    let mut all = Vec::new();
    for (i, l) in graph.layers.iter().enumerate() {
        let at = |e: crate::Error| crate::Error(format!("layer {i}: {e}"));
        let q = range.quant().map_err(at)?;
        all.push(match &l.op {
            Op::Conv { weights, out, .. } | Op::Depthwise { weights, out } => {
                let zw = weights.range.quant().map_err(at)?;
                if !(0..=255).contains(&zw.zero) {
                    fail!("layer {i}: the weight range must include 0");
                }
                range = *out;
                Output::new(q, zw, *out).map_err(at)?
            }
            Op::MaxPool => Output { zi: q.zero, zw: 0, zo: q.zero, e1: 0, e2: 0, m: 1 },
        });
    }
    Ok((first, all))
}

/// Factors of the two steps, if the first layer has the form for few channels.
pub fn steps(graph: &Graph, i: usize, plan: &LayerPlan) -> Result<Option<(Output, Output)>> {
    let (Schedule::Few, Op::Conv { weights, out, .. }) = (plan.schedule, &graph.layers[i].op) else {
        return Ok(None);
    };
    if i > 0 {
        fail!("the form for few channels is only for the first layer");
    }
    Output::steps(graph.range.quant()?, weights.range.quant()?, *out).map(Some)
}

fn jobs<'a>(graph: &'a Graph, shapes: &[Shape], plans: &[LayerPlan]) -> Result<Vec<Job<'a>>> {
    if plans.len() != shapes.len() {
        fail!("{} plans for {} layers", plans.len(), shapes.len());
    }
    let (_, outs) = factors(graph)?;
    let mut stride = graph.input.1;
    let mut jobs = Vec::new();
    for (i, l) in graph.layers.iter().enumerate() {
        let (shape, plan, out) = (shapes[i], plans[i], outs[i]);
        if plan.wide && i + 1 == shapes.len() {
            fail!("the last layer cannot have an extra column");
        }
        let geo = plan::check(&shape, &l.op, &plan)
            .map_err(|e| crate::Error(format!("layer {i}: {e}")))?;
        let steps = steps(graph, i, &plan)?;
        let padded = steps.is_some()
            || shape.top + shape.left + geo.bottom + geo.right > 0;
        if padded && !matches!(l.op, Op::MaxPool) && !(0..=255).contains(&out.zi) {
            fail!("layer {i}: with padding the input range must include 0");
        }
        let groups = u64::from(shape.groups_in()).max(shape.groups_out().into());
        for (h, w) in [(shape.h, stride), (geo.written, geo.ox)] {
            if u64::from(h) * u64::from(w) * groups * 32 > MAX_TENSOR {
                fail!("layer {i}: a tensor is larger than {} MiB", MAX_TENSOR >> 20);
            }
        }
        jobs.push(Job { shape, op: &l.op, plan, geo, out, stride, steps });
        stride = geo.ox;
    }
    Ok(jobs)
}

/// The code of one layer. For tests of a single choice.
pub fn layer_code(graph: &Graph, i: usize, plan: LayerPlan) -> Result<Vec<u8>> {
    let shapes = graph.shapes()?;
    let Some(&shape) = shapes.get(i) else { fail!("there is no layer {i}") };
    let op = &graph.layers[i].op;
    let geo = plan::check(&shape, op, &plan)?;
    let out = factors(graph)?.1[i];
    let steps = steps(graph, i, &plan)?;
    let pieces = emit::pieces(&Job { shape, op, plan, geo, out, stride: shape.w, steps })?;
    Ok(pieces.iter().flat_map(|p| bytes(&p.code)).collect())
}

/// Bias and weights of a layer in the order of its schedule.
fn constants(j: &Job, input: Quant) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
    let (s, p) = (&j.shape, &j.plan);
    let (weights, conv) = match j.op {
        Op::Conv { weights, .. } => (weights, true),
        Op::Depthwise { weights, .. } => (weights, false),
        Op::MaxPool => return Ok(None),
    };
    let zw = j.out.zw as u8;
    let (d, o) = (s.groups_in(), s.groups_out());
    let mut bias: Vec<u8> = quant::bias(&weights.bias, input, weights.range.quant()?)?
        .iter()
        .flat_map(|b| b.to_le_bytes())
        .collect();
    bias.resize((o as usize * 128).next_multiple_of(256), 0);

    if p.schedule == Schedule::Few {
        return Ok(Some((bias, few::weights(s, &weights.data, zw))));
    }
    let mut w = Vec::with_capacity((s.k() * d * 32) as usize * if conv { o as usize * 32 } else { 1 });
    if !conv {
        for g in 0..d {
            for k in 0..s.k() {
                for c in g * 32..g * 32 + 32 {
                    w.push(if c < s.d { weights.data[(k * s.d + c) as usize] } else { zw });
                }
            }
        }
        return Ok(Some((bias, w)));
    }
    let (q, r) = if p.schedule == Schedule::B { (p.q, p.r) } else { (d / p.g, s.kh) };
    let (steps, t) = (d / p.g, o / p.nt);
    // One row of 32 * g input channels for output channel `out`.
    let mut row = |y: u32, x: u32, step: u32, out: u32| {
        for c in step * 32 * p.g..(step + 1) * 32 * p.g {
            w.push(if c < s.d && out < s.o {
                let at = (y * s.kw + x) as usize * s.d as usize + c as usize;
                weights.data[at * s.o as usize + out as usize]
            } else {
                zw
            });
        }
    };
    for part in 0..p.nt {
        for dq in 0..steps / q {
            for yr in 0..s.kh / r {
                for qi in 0..q {
                    for ri in 0..r {
                        for x in 0..s.kw {
                            for out in part * t * 32..(part + 1) * t * 32 {
                                row(yr * r + ri, x, dq * q + qi, out);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(Some((bias, w)))
}

/// Places for the tensors between layers. A tensor lives from the layer that
/// writes it to the next one, so only neighbours must not overlap.
fn intermediate(sizes: &[usize]) -> (Vec<u32>, usize) {
    let mut places: Vec<u32> = Vec::new();
    let mut total = 0;
    for (i, &size) in sizes.iter().enumerate() {
        let at = match i.checked_sub(1) {
            Some(p) if (places[p] as usize) < size => {
                (places[p] as usize + sizes[p]).next_multiple_of(1024)
            }
            _ => 0,
        };
        places.push(at as u32);
        total = total.max(at + size);
    }
    (places, total.next_multiple_of(4096))
}

fn given_places(places: &[u32], sizes: &[usize]) -> Result<(Vec<u32>, usize)> {
    let end = |i: usize| places[i] as usize + sizes[i];
    if places.len() != sizes.len() || sizes.iter().enumerate().any(|(i, _)| end(i) > 1 << 31) {
        fail!("bad places for the tensors between layers");
    }
    for i in 1..sizes.len() {
        if (places[i] as usize) < end(i - 1) && (places[i - 1] as usize) < end(i) {
            fail!("the output of layer {i} would overwrite its input");
        }
    }
    let total = (0..sizes.len()).map(end).max().unwrap_or(0);
    Ok((places.to_vec(), total.next_multiple_of(4096)))
}

/// Compile with the choices of [`plan::choose`].
pub fn compile(graph: &Graph) -> Result<Compiled> {
    let shapes = graph.shapes()?;
    let mut plans = Vec::new();
    for (i, (s, l)) in shapes.iter().zip(&graph.layers).enumerate() {
        plans.push(plan::choose(s, &l.op).map_err(|e| crate::Error(format!("layer {i}: {e}")))?);
    }
    compile_with(graph, &plans)
}

/// Compile with given choices.
pub fn compile_with(graph: &Graph, plans: &[LayerPlan]) -> Result<Compiled> {
    use Buffer::{Constants, Input, Intermediate};
    // The order has no known meaning; this is the one of the stock compiler.
    let order = match plans {
        [p] if p.schedule != Schedule::Few => [Input, Buffer::Output, Constants, Intermediate],
        _ => [Input, Intermediate, Constants, Buffer::Output],
    };
    compile_order(graph, plans, &order, None)
}

/// The same with another order of the relocation records, and with given places
/// for the tensors between layers.
pub fn compile_order(
    graph: &Graph,
    plans: &[LayerPlan],
    order: &[Buffer],
    places: Option<&[u32]>,
) -> Result<Compiled> {
    let shapes = graph.shapes()?;
    let jobs = jobs(graph, &shapes, plans)?;
    // Layer of the graph and layer of the file.
    let mut pieces = Vec::new();
    for (i, j) in jobs.iter().enumerate() {
        for piece in emit::pieces(j).map_err(|e| crate::Error(format!("layer {i}: {e}")))? {
            pieces.push((i, piece));
        }
    }
    let count = pieces.len();
    let between = &pieces[..count - 1];
    let (places, intermediate_size) = match places {
        None => intermediate(&between.iter().map(|p| p.1.room).collect::<Vec<_>>()),
        Some(p) => given_places(p, &between.iter().map(|p| p.1.written).collect::<Vec<_>>())?,
    };

    let mut code = Vec::new();
    let mut code_at = Vec::new();
    for (_, p) in &pieces {
        code_at.push(code.len() as u32 * 4);
        code.extend(&p.code);
    }
    let mut data = Vec::new();
    let mut data_at = Vec::new();
    let mut range = graph.range;
    for j in &jobs {
        let mut at = (0, 0);
        if let Some((bias, weights)) = constants(j, range.quant()?)? {
            data.resize(data.len().next_multiple_of(256), 0);
            at.0 = data.len() as u32;
            data.extend(bias);
            at.1 = data.len() as u32;
            data.extend(weights);
        }
        data_at.push(at);
        if let Op::Conv { out, .. } | Op::Depthwise { out, .. } = j.op {
            range = *out;
        }
    }
    data.resize(data.len().next_multiple_of(4096), 0);

    // Chunk: section list, code, blocks, commands.
    let code_size = code.len() as u32 * 4;
    let blocks_at = 0x40 + code_size;
    let mut relocations = Vec::new();
    let mut block_words = Vec::new();
    let mut command_words = Vec::new();
    let (mut n_blocks, mut n_commands) = (0, 0);
    for (i, (layer, piece)) in pieces.iter().enumerate() {
        let mut offsets = Vec::new();
        for b in &piece.blocks {
            let offset = block_words.len() as u32 * 4;
            offsets.push((b.channel, offset));
            let (buffer, value) = match b.role {
                Role::Input if i == 0 => (Buffer::Input, 0),
                Role::Input => (Buffer::Intermediate, places[i - 1]),
                Role::Output if i + 1 == count => (Buffer::Output, 0),
                Role::Output => (Buffer::Intermediate, places[i]),
                Role::Bias => (Buffer::Constants, data_at[*layer].0),
                Role::Weights => (Buffer::Constants, data_at[*layer].1),
            };
            let place = blocks_at + offset + ADDRESS_WORD as u32 * 4;
            relocations.push(Relocation { buffer, place, value });
            block_words.extend(&b.words);
        }
        n_blocks += piece.blocks.len() as u32;
        let (words, n) = emit::commands(piece.commands, &offsets, code_at[i]);
        command_words.extend(words);
        n_commands += n;
    }
    let commands_at = (blocks_at + block_words.len() as u32 * 4).next_multiple_of(32);
    let mut chunk = vec![0u32; 16];
    chunk[0] = 1;
    chunk[2] = 0x30000;
    chunk[3] = (count as u32) << 16 | 3;
    chunk[4] = 0x40;
    chunk[5] = n_blocks << 16 | 2;
    chunk[6] = blocks_at;
    chunk[7] = n_commands << 16 | 1;
    chunk[8] = commands_at;
    chunk.extend(&code);
    chunk.extend(&block_words);
    chunk.resize(commands_at as usize / 4, 0);
    chunk.extend(&command_words);
    chunk.resize(chunk.len().next_multiple_of(8), 0);
    let chunk_size = chunk.len() as u32 * 4;

    // Relocation table.
    let mut table: Vec<u8> = Vec::new();
    let mut records = 0u32;
    for buffer in order {
        let entries: Vec<_> = relocations.iter().filter(|r| r.buffer == *buffer).collect();
        if entries.is_empty() {
            continue;
        }
        table.extend((10 + 18 * entries.len() as u16).to_le_bytes());
        table.extend((records as u16).to_le_bytes());
        table.extend(0u32.to_le_bytes());
        table.extend((entries.len() as u16).to_le_bytes());
        for r in entries {
            table.extend(1u32.to_le_bytes());
            table.extend(4u16.to_le_bytes());
            table.extend(32u16.to_le_bytes());
            table.extend(0u16.to_le_bytes());
            table.extend(r.place.to_le_bytes());
            table.extend(r.value.to_le_bytes());
        }
        records += 1;
    }
    table.resize(table.len().next_multiple_of(32), 0);

    let table_size = table.len() as u32;
    let mut header = [0u32; 16];
    header[0] = 0x7241_7453;
    header[1] = 0x40;
    header[2] = 0x0002_0001;
    header[3] = HEADER + chunk_size + 130 * records + table_size;
    header[4] = 1;
    header[5] = chunk_size;
    header[6] = chunk_size;
    header[7] = HEADER + chunk_size + table_size;
    header[8] = records;
    header[9] = 130 * records;
    header[10] = HEADER + chunk_size;
    header[11] = records;
    header[12] = table_size;

    // Tensor numbers count the inputs, constants and outputs of the graph.
    let numbers: u32 = graph.layers.iter().map(|l| if l.op == Op::MaxPool { 1 } else { 3 }).sum();
    let find = |buffer, tensor| {
        let r = relocations.iter().find(|r| r.buffer == buffer);
        Patch { tensor, place: r.map_or(0, |r| r.place) }
    };
    let last = &jobs[jobs.len() - 1];
    Ok(Compiled {
        file: bytes(&header).chain(bytes(&chunk)).chain(table).collect(),
        chunk_size,
        constants: data,
        intermediate_size,
        output_size: pieces[count - 1].1.room,
        input: graph.input,
        input_form: match jobs[0].steps {
            Some(_) => few::form(&jobs[0])?,
            None => Form::Groups,
        },
        output: graph.output()?,
        output_width: last.geo.ox,
        layers: count as u32,
        input_patch: find(Buffer::Input, 1),
        output_patch: find(Buffer::Output, 1 + numbers),
        relocations,
        plans: plans.to_vec(),
    })
}

/// Bytes the network buffer needs: twice the load size, which is the size in
/// word 3 of the header (the file and 130 bytes for each record) in whole pages.
pub fn network_buffer_size(c: &Compiled) -> usize {
    let size = u32::from_le_bytes([c.file[12], c.file[13], c.file[14], c.file[15]]);
    up(size, 4096) as usize * 2 * 4096
}
