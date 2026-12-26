// SPDX-License-Identifier: AGPL-3.0-only
//! Reads a finished network file again and finds out which bytes its transfer
//! blocks touch. Every address must stay inside the tensor or the constants that
//! the block is for.
//!
//! This does not use the plans or the code that wrote the blocks: only the words
//! in the file, and the regions that follow from the shapes. It relies on the
//! meaning of the words as the format description tells it (section "Transfer
//! blocks"): counts, strides and padding. It says nothing about the instructions,
//! which move data only inside the local memory.

use std::collections::HashMap;

use crate::network::{Buffer, Compiled};
use crate::{Result, fail};

/// What a block may touch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub what: Use,
    /// First byte, relative to the buffer, and bytes. For the output of a layer this is the
    /// whole tensor with the room that is reserved after it.
    pub start: u32,
    pub size: u32,
    /// An add reads a second tensor of the same size here.
    pub second: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Read,
    Constant,
    /// The number of the tensor between layers, none for the output. The parts of a
    /// concat write the same one. `real` is the size in bytes without extra trailing rows.
    Write { tensor: Option<usize>, real: u32 },
}

/// Bytes that a block touches, relative to its buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Touched {
    /// number of the layer in the file, and channel of the block
    pub layer: usize,
    pub channel: u32,
    pub what: Use,
    pub buffer: Buffer,
    pub from: u64,
    pub to: u64,
    pub region: (u64, u64),
}

impl std::fmt::Display for Touched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let what = match self.what {
            Use::Read => "reads",
            Use::Constant => "constants",
            Use::Write { .. } => "writes",
        };
        write!(
            f,
            "layer {} channel {} {what} {:?} {:#x}..{:#x}, allowed {:#x}..{:#x}",
            self.layer, self.channel, self.buffer, self.from, self.to, self.region.0, self.region.1
        )
    }
}

/// Words of the chunk.
struct Chunk<'a>(&'a [u8]);

impl Chunk<'_> {
    fn word(&self, at: u32) -> Result<u32> {
        let at = at as usize;
        match self.0.get(at..at + 4) {
            Some(b) if at.is_multiple_of(4) => Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            _ => fail!("check: an offset points outside the chunk"),
        }
    }
}

/// A block as 64 bit numbers, so that nothing can overflow.
struct Block(Vec<u64>);

impl Block {
    /// A count that is stored less one, 16 bits twice.
    fn pair(&self, i: usize) -> Result<u64> {
        let x = self.0[i];
        if x & 0xffff != x >> 16 {
            fail!("check: the halves of word {i} differ");
        }
        Ok((x & 0xffff) + 1)
    }

    /// Slots in one dimension that is cut into parts: `count` parts of `size`, less the padding.
    /// The first part is `first` long, the others `step`. Gives the end of the last
    /// one, in units of `stride`, and checks each one against `limit`.
    fn parts(
        &self,
        (count, size): (u64, u64),
        (first, step): (u64, u64),
        pads: (u64, u64),
        (stride, limit): (u64, u64),
    ) -> Result<u64> {
        if stride == 0 || !first.is_multiple_of(stride) || !step.is_multiple_of(stride) {
            fail!("check: a step is not a whole number of rows or columns");
        }
        let mut end = 0;
        for i in 0..count {
            let start = if i == 0 { 0 } else { first + (i - 1) * step } / stride;
            let mut length = size;
            for pad in [(i == 0).then_some(pads.0), (i + 1 == count).then_some(pads.1)] {
                // No sample has a part that is only padding, and what the hardware would read is not known.
                let Some(rest) = length.checked_sub(pad.unwrap_or(0)).filter(|&n| n > 0) else {
                    fail!("check: part {i} of {count} is only padding");
                };
                length = rest;
            }
            end = end.max(start + length);
        }
        if end > limit {
            fail!("check: {end} rows or columns, there are {limit}");
        }
        Ok(end)
    }

    /// Slots from the address on that an input block reads.
    fn input(&self, joint: bool) -> Result<u64> {
        let u = &self.0;
        let kind = u[2] as u32;
        if joint {
            if !matches!(kind, 0x88601 | 0x38601) || self.pair(16)? != u[17] {
                fail!("check: invalid joint input block");
            }
            // Add/Sub: `m` parts of `a` slots; the second tensor is checked by the caller.
            return Ok(u[18] * u[17] + self.pair(16)?);
        }
        if matches!(kind, 0x8601 | 0x38601) {
            // Mul/Lut: `B` chunks of 32 slots stepping by `u[9]` (0x20 when B > 1, 0 when B == 1).
            return Ok(u[18] * u[9] + self.pair(16)?);
        }
        if kind == 0x886c1 {
            // Planes: columns in slots of 32, rows, channels.
            let columns =
                self.parts((u[18] + 1, self.pair(16)?), (u[9], u[9]), (0, 0), (1, u[17]))?;
            let pads = (u[26] >> 6 & 63, u[26] & 63);
            let limit = u[15] / u[17].max(1);
            let rows = self.parts((u[20] + 1, self.pair(19)?), (u[12], u[11]), pads, (u[17], limit))?;
            return Ok((self.pair(21)? - 1) * u[15] + (rows - 1) * u[17] + columns);
        }
        let convolution = kind & 0xffff == 0x8a41 || kind & 0xffff == 0x8641;
        if !convolution && !matches!(kind, 0x818_a641 | 0x810_a641 | 0x810_a601 | 0x813_a601 | 0x3a601 | 0x813_a641 | 0x3a641) {
            fail!("check: unknown kind of input block {kind:#x}");
        }
        let pads = u[26];
        let (right, left, bottom, top) = (pads & 63, pads >> 6 & 63, pads >> 12 & 255, pads >> 20);
        let (point, slots, groups) = (u[17], self.pair(16)?, u[18] + 1);
        if groups > 1 && u[9] == 0 {
            fail!("check: several depth groups without a step");
        }
        // Where the last group of a point ends, and what is left of a row for the columns.
        let depth = (groups - 1) * u[9] + slots;
        let wide = kind & 0x30000 == 0x30000;
        if wide && (slots != 2 || point < 2 || !point.is_multiple_of(2)) {
            fail!("check: 16-bit input needs two slots per point");
        }
        if wide && u.len() >= 35 && self.pair(34)? != 2 * self.pair(19)? {
            fail!("check: 16-bit input row disagrees with its window");
        }
        let width = if groups > 1 && (point == 1 || wide && point == 2) {
            u[9] / point
        } else { u[15] / point.max(1) };
        let columns =
            self.parts((u[20] + 1, self.pair(19)?), (u[12], u[11]), (left, right), (point, width))?;
        // The rows are limited by the size of the tensor only.
        let rows = self.parts((u[22] + 1, self.pair(21)?), (u[14], u[13]), (top, bottom), (u[15], u64::MAX))?;
        Ok((rows - 1) * u[15] + depth + (columns - 1) * point)
    }

    fn constants(&self) -> Result<u64> {
        if !matches!(self.0[2] as u32, 0x38401 | 0x88601 | 0x8601 | 0x8a601 | 0xa601 | 0x8401 | 0x88401) {
            fail!("check: unknown kind of constant block {:#x}", self.0[2]);
        }
        Ok(self.0[22] * self.0[13] + self.0[18] * self.0[9] + self.pair(16)?)
    }

    /// Number of each slot from the address on that is written, as count and step of loops.
    fn output(&self) -> Result<[(u64, u64); 6]> {
        let u = &self.0;
        if !matches!(u[2] as u32, 0x3a209 | 0x3a609 | 0x3a601 | 0xa209 | 0x9a09 | 0xa609 | 0xa601 | 0x38609 | 0x8609 | 0x8601 | 0x38601) {
            fail!("check: unknown kind of output block {:#x}", u[2]);
        }
        if matches!(u[2], 0x3a209 | 0x3a609 | 0x3a601) {
            let row = self.pair(10)?;
            if !row.is_multiple_of(2) || self.pair(17)? != row * self.pair(13)? * self.pair(15)? {
                fail!("check: inconsistent 16-bit output tile");
            }
        }
        // Count and step of each loop. The columns of a part are next to each other.
        Ok([
            (self.pair(10)?, 1),
            (self.pair(13)?, u[11]),
            (u[12] + 1, u[6]),
            (u[14] + 1, u[7]),
            (self.pair(15)?, u[9]),
            (u[16] + 1, u[8]),
        ])
    }
}

/// Check a compiled network. The result has one entry for each block.
pub fn check(c: &Compiled) -> Result<Vec<Touched>> {
    let file = Chunk(&c.file);
    let (count, table_at, records) = (file.word(0x10)?, file.word(0x28)?, file.word(0x20)?);
    // Follow the list of chunks. They must lie one after the other.
    let (mut chunks, mut next, mut size) = (Vec::new(), 0x40u32, file.word(0x14)?);
    let largest = file.word(0x18)?;
    while chunks.len() < count as usize {
        let (at, end) = (next, next.checked_add(size));
        let Some(end) = end.filter(|&e| size >= 0x40 && e <= table_at && table_at as usize <= c.file.len()) else {
            fail!("check: a chunk outside the file");
        };
        let data = Chunk(&c.file[at as usize..end as usize]);
        chunks.push((at, size));
        let after = data.word(8)?.checked_sub(0x30000);
        let last = chunks.len() == count as usize;
        let link = if last { (0, 0) } else { (end, after.unwrap_or(0)) };
        if data.word(0)? != chunks.len() as u32 || (data.word(4)?, after) != (link.0, Some(link.1)) || size > largest {
            fail!("check: the list of the chunks is wrong");
        }
        (next, size) = link;
    }
    let end = chunks.last().map(|c| c.0 + c.1);
    if chunks != c.chunks || end != Some(table_at) || file.word(0x1c)? as usize != c.file.len() {
        fail!("check: the header does not fit the file");
    }

    // The addresses that the relocation table fills in: exactly those that we know.
    let mut table = Vec::new();
    let mut at = table_at as usize;
    let half = |at: usize| match c.file.get(at..at + 2) {
        Some(b) => Ok(u16::from_le_bytes([b[0], b[1]])),
        None => fail!("check: the relocation table is cut off"),
    };
    let long = |at: usize| Ok::<u32, crate::Error>(u32::from(half(at)?) | u32::from(half(at + 2)?) << 16);
    for _ in 0..records {
        for i in 0..usize::from(half(at + 8)?) {
            table.push((long(at + 10 + 18 * i)?, long(at + 20 + 18 * i)?, long(at + 24 + 18 * i)?));
        }
        at += usize::from(half(at)?);
    }
    let mut ours: Vec<_> = c.relocations.iter().map(|r| (r.chunk, r.place, r.value)).collect();
    table.sort_unstable();
    ours.sort_unstable();
    if table != ours || c.regions.len() != ours.len() {
        fail!("check: the relocation table has other places than the blocks");
    }

    // For each tensor: slots written so far, real slot count, and number of writer blocks.
    let mut written: HashMap<Option<usize>, (Vec<bool>, usize, usize)> = HashMap::new();
    let mut all = Vec::new();
    let mut layer = 0;
    for (number, &(at, size)) in (1..).zip(&chunks) {
        let chunk = Chunk(&c.file[at as usize..(at + size) as usize]);
        let sections = [3, 5, 7].map(|i| Ok((chunk.word(4 * i)? >> 16, chunk.word(4 * i + 4)?)));
        let [layers, blocks, commands] = sections;
        let ((layers, code_at), (n_blocks, blocks_at), (n_commands, commands_at)) = (layers?, blocks?, commands?);
        if !(code_at <= blocks_at && blocks_at <= commands_at && commands_at <= chunk.0.len() as u32) {
            fail!("check: the sections do not fit");
        }
        // Follow the commands of each layer to its blocks.
        let mut at = commands_at;
        let (first, mut seen, mut next) = (layer, 0, blocks_at);
        for _ in 0..n_commands {
            let command = chunk.word(at)?;
            at += 4;
            match command {
                0x480 => layer += 1,
                0x801 => {
                    let start = code_at + chunk.word(at)?;
                    at += 4;
                    if start + chunk.word(start)? > blocks_at {
                        fail!("check: code outside its section");
                    }
                }
                x if x & 0xffff == 0x803 => {
                    let start = blocks_at + chunk.word(at)?;
                    at += 4;
                    let size = chunk.word(start)?;
                    if start != next || start + size > commands_at || size < 0x58 {
                        fail!("check: a block is not where the one before it ends");
                    }
                    next = start + size;
                    seen += 1;
                    let words = (0..size / 4).map(|i| Ok(u64::from(chunk.word(start + 4 * i)?)));
                    let block = Block(words.collect::<Result<_>>()?);
                    all.push(one(c, layer - 1, x >> 16, (number, start + 16), &block, &mut written)?);
                }
                _ => {}
            }
        }
        if seen != n_blocks || layer - first != layers as usize {
            fail!("check: {seen} blocks in {} layers, expected {n_blocks} in {layers}", layer - first);
        }
    }
    // Each tensor is full: every real slot must be written. For a single writer, also check up
    // to the last written slot; branches of a concat may tile y with different extra dead rows
    // beyond `oh`, which stay inside `room` and are never read.
    for (tensor, (slots, real, writers)) in &written {
        let end = if *writers > 1 {
            *real
        } else {
            slots.iter().rposition(|&w| w).map_or(0, |i| i + 1).max(*real)
        };
        let gaps = slots[..end].iter().filter(|&&w| !w).count();
        if gaps > 0 {
            fail!("check: nobody writes {gaps} slots of the tensor {tensor:?}");
        }
    }
    if layer != c.layers as usize || all.len() != c.regions.len() {
        fail!("check: {layer} layers and {} blocks, expected {} and {}", all.len(), c.layers, c.regions.len());
    }
    Ok(all)
}

fn one(
    c: &Compiled,
    layer: usize,
    channel: u32,
    (chunk, place): (u32, u32),
    block: &Block,
    written: &mut HashMap<Option<usize>, (Vec<bool>, usize, usize)>,
) -> Result<Touched> {
    let known = c.relocations.iter().zip(&c.regions).find(|(r, _)| (r.chunk, r.place) == (chunk, place));
    let Some((r, region)) = known else { fail!("check: a block without a relocation record") };
    if block.0[4] != 0 && block.0[4] != u64::from(r.value) {
        fail!("check: an address is not the one of its record");
    }
    let mut starts = vec![region.start];
    let slots = match (region.what, block.0.len()) {
        (Use::Write { tensor, real }, 22) => {
            let loops = block.output()?;
            let end = loops.iter().map(|(n, step)| (n - 1) * step).sum::<u64>() + 1;
            let first = u64::from(r.value.wrapping_sub(region.start));
            if !first.is_multiple_of(32) || first + end * 32 > region.size.into() {
                fail!("check: layer {layer} writes behind its output: {first:#x} + {:#x} of {:#x}", end * 32, region.size);
            }
            // The format for few channels describes whole slots of 32 columns: a row can run into the
            // next one, which is written later, and the last one into the room after the tensor.
            let runs_over = block.0[2] == 0x38609 && loops[1].0 > 1 && loops[1].0 * loops[1].1 > loops[4].1;
            let most = u64::from(region.size / 32) * if runs_over { 32 } else { 1 };
            // Go through all of them: each slot must be written once.
            let (map, real_slots, writers) = written
                .entry(tensor)
                .or_insert_with(|| (vec![false; region.size as usize / 32], real as usize / 32, 0));
            *real_slots = (*real_slots).max(real as usize / 32);
            *writers += 1;
            let mut slots = vec![first / 32];
            for (n, step) in loops.into_iter().filter(|l| l.0 > 1) {
                if n * slots.len() as u64 > most {
                    fail!("check: layer {layer} writes a slot twice");
                }
                slots = (0..n).flat_map(|i| slots.iter().map(move |s| s + i * step)).collect();
            }
            for s in slots {
                if std::mem::replace(&mut map[s as usize], true) && !runs_over {
                    fail!("check: layer {layer} writes a slot twice");
                }
            }
            end
        }
        (Use::Constant, 30) => block.constants()?,
        (Use::Read, 30 | 32 | 35 | 37) => {
            if let Some(second) = region.second {
                let gap = block.0[15] * 32;
                if region.start as u64 + gap != u64::from(second) || block.pair(21)? != 2 {
                    fail!("check: the second input of an add is at another place");
                }
                starts.push(second);
            }
            block.input(region.second.is_some())?
        }
        (what, n) => fail!("check: a block of {n} words for {what:?}"),
    };
    let from = u64::from(r.value);
    let t = Touched {
        layer,
        channel,
        what: region.what,
        buffer: r.buffer,
        from,
        to: from + slots * 32,
        region: (region.start.into(), u64::from(region.start) + u64::from(region.size)),
    };
    let size = match r.buffer {
        Buffer::Constants => c.constants.len(),
        Buffer::Intermediate => c.intermediate_size,
        Buffer::Output => c.output_size,
        Buffer::Input(i) => {
            let (h, w, d) = c.inputs[i];
            c.input_forms[i].size(h, w, d)
        }
    } as u64;
    let last = starts.iter().map(|&s| u64::from(s) + u64::from(region.size)).max().unwrap_or(0);
    // All constants must be used, or the layer has other ones than we think.
    let exact = region.what != Use::Constant || t.to == t.region.1;
    let start = matches!(region.what, Use::Write { .. }) || (region.what == Use::Read && region.second.is_none() && t.from.checked_sub(t.region.0).is_some_and(|d| d.is_multiple_of(32))) || t.from == t.region.0;
    if !start || t.from < t.region.0 || t.to > t.region.1 || last > size || !exact {
        fail!("check: {t}, buffer {size:#x}");
    }
    Ok(t)
}
