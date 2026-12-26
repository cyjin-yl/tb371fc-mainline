# Network format of the NPU230 (SM8250)

This page describes the file that the NPU firmware loads as a network, and the buffer with the
constants that goes with it. It is enough to write a compiler for convolution, 1x1 convolution,
depthwise convolution, max pooling, average pooling, copy, add, concat in depth, and networks with branches made of
these, for images up to 224 columns (some up to 500) and from 1 channel up.

## How this was found, and how sure it is

We compiled small networks of our own with the stock compiler (see `npu/tools/hta/README.md`),
changed one thing at a time and compared the outputs. Nobody looked into the vendor library or the
firmware. So the numbers below are facts about the files. **The names and the explanations are our
reading of them.** No vendor text or tool was used.

`npu/tools/hta/ntformat.py` writes networks with these rules. `npu/tools/hta/ntcheck.py` compares
them with samples, byte for byte. The rules were committed first, then tested with new random
networks that were not used to find them. Mistakes were fixed, and the test was repeated with other
new networks:

| New samples | Exact, of those covered | Bytes right |
|---|---|---|
| Round 1: conv | 113 of 113 | 100 % |
| Round 1: conv 1x1 | 7 of 9 | 99.986 % |
| Round 1: depthwise | 62 of 77 | 99.959 % |
| Round 1: max pool | 56 of 68 | 99.956 % |
| Round 1: chains of 2 to 5 | 26 of 48 | 97.894 % |
| Round 2: conv | 43 of 44 | 99.996 % |
| Round 2: conv 1x1 | 90 of 91 | 99.997 % |
| Round 2: depthwise | 66 of 68 | 99.998 % |
| Round 2: max pool | 76 of 77 | 99.999 % |
| Round 2: chains of 2 to 5 | 78 of 78 | 100 % |
| Round 3: conv | 62 of 62 | 100 % |
| Round 3: conv 1x1 | 52 of 52 | 100 % |
| Round 3: depthwise | 76 of 76 | 100 % |
| Round 3: max pool | 68 of 68 | 100 % |
| Round 3: chains of 2 to 5 | 40 of 40 | 100 % |
| Round 4: 64 to 224 columns, all kinds | 114 of 115 | |
| Round 5: 64 to 224 columns, more rows and depth | 142 of 142 | 100 % |
| Round 6: conv and 1x1, many with 1 to 15 channels | 153 of 155 | |
| Round 7: the same, other networks | 135 of 135 | 100 % |
| Round 7: chains that start with 1 or 3 channels | 4 of 16 | |
| Round 8: conv and 1x1, 1 to 224 columns, 1 to 32 channels | 60 of 60 | 100 % |
| Round 8: chains that start with 1 or 3 channels | 36 of 36 | 100 % |
| Round 9: average pooling | 40 of 40 | 100 % |
| Round 9: add | 0 of 20 | |
| Round 9: concat | 23 of 23 | 100 % |
| Round 9: networks with branches | 19 of 28 | |
| Round 10: average pooling | 69 of 70 | |
| Round 10: add | 30 of 30 | 100 % |
| Round 10: concat | 30 of 30 | 100 % |
| Round 10: networks with branches | 36 of 36 | 100 % |
| Round 11: starts with 16 bit values between two layers | 64 of 64 | 100 % |
| Round 11: networks for the questions of the compiler side, large kernels, up to 500 columns | 158 of 219 | |
| Round 12: 16 bit starts | 20 of 20 | 100 % |
| Round 12: conv, 1x1, depthwise, max pool: large kernels, 129 to 224 columns, schedule D, few channels | 204 of 204 | 100 % |
| Round 13: MobileNet v1 0.25 (21 layers alone, three times each) | 63 of 63 | 100 % |
| Round 13: the same network in three chains, in one file, and other pieces | 10 of 10 | 100 % |
| Round 13: samples for questions: zero points outside 0 to 255, 256 to 1024 channels, padding, add | 199 of 212 | |
| Round 14: long networks, result ranges without 0, global average pooling | 126 of 150 | |
| Round 15: conv, 1x1, depthwise, pooling alone, 40 % with ranges without 0 | 45 of 45 | 100 % |
| Round 15: tables of average pooling | 19 of 19 | 100 % |
| Round 15: networks of 18 to 64 layers | 12 of 18 | |
| Round 15: MobileNet v1 0.25 in one file, other weights and ranges | 3 of 3 | 100 % |
| Round 15: add | 40 of 40 | 100 % |
| Round 15: global average pooling, 16 to 2048 channels | 99 of 104 | |
| Round 16: the kinds of round 15 without the global pooling, other networks | 82 of 82 | 100 % |

The constants were exact in all samples of rounds 1 to 8. Round 3 made 328 networks: 298 are covered
and 30 used forms that were not described then.

Rounds 4 and 5 tested parts next to each other in x. The rules came from 127 samples of the earlier sweeps. In
round 4, 67 of the 115 networks have such parts, in round 5 79 of 142. The one mistake of round 4 was in a depthwise
layer: two columns at once do not fit large windows.

Rounds 6 to 8 tested the form for few channels and schedule D. The mistakes of round 6: the padding on the left for a
large kernel with a stride, and more padding rows than one part has. After round 6, 96 samples were made only to find the rule
for the padding on the left; they are not in the table. The mistakes of round 7: extra columns between the layers (11 chains),
and schedule D with nout = 2 (1 chain). Round 8 came after the last fix. Not covered, and not counted in the table: 12 networks
of round 6, 4 chains of round 7 and 14 of round 8, all because the stock compiler passes 16 bit values to the next operation.

Rounds 9 and 10 tested average pooling, add, concat and branches. The mistakes of round 9: one wrong bit field and "8 slots at
once" in add (this hit all 20), and the joint range of a concat that a convolution writes directly. 27 more concats of round 9 had gaps between
the channels, which was not described then; round 10 has such ones. The mistake of round 10: the order of the weight
tables of average pooling with parts in x and y. (Networks right, constants wrong.)

Round 11 was made to answer questions, so it is far away from the usual sizes. Its mistakes: strides above their field (few channels
with more than 256 columns, average pooling), unused columns in "Few channels", loop counts above 16 bits, the number of weight buffers of
a depthwise convolution with a large kernel, and 3 average poolings that are still not covered. Round 12 came after the last fix.

Rounds 13 to 16. MobileNet: every layer form was right at the first try. Not covered at first, so not counted in the table: files with
more than one chunk (3 samples in round 13, 14 in round 14), and 4 chains whose padding check was wrong in our encoder only (4x4 average pooling
of a 4x4 image with stride 2 has no padding). The mistakes of rounds 13 and 14: bits of the zero points outside 0 to 255, ties in the weight
table of average pooling, and the first count of three global average poolings. The mistakes of round 15 were free decisions of the stock compiler
that the checker did not read: how many layers a chunk has (3), one column at once in a depthwise layer (3), and again the global average
pooling (5). Round 16 came after the last fix.

With all fixes the encoder gives every covered sample exactly: 2399 old ones and 2804 new ones. These are
all samples: those of the rounds and those used to find rules.

What this test does **not** show:

* The checker reads the free decisions of the compiler from the sample: schedule, number of parts,
  number of buffers, extra columns, order of the relocation records, place of the tensors between
  layers. The rule by which the stock compiler decides is not known, and a compiler does not need it.
  With its own decisions the encoder gives the same file for about half of the small samples, and for few of the large ones.
* A file with other decisions uses the same formulas, but no sample proves that one file.
* Nothing made by `ntformat.py` has run on the NPU yet. 17 networks of the open compiler, which was written from this page, have run with every byte
  right (reported by that side). Ten networks of `npuc`, which are equal to
  samples, have (see [npu.md](npu.md), "The open compiler on the tablet").

Words used for how sure a field is: **tested** = predicted exactly in the rounds above;
**constant** = always this value in the samples, meaning unknown; **guess** = our reading only.
All formulas are tested. All unnamed values are constants. All names of units are guesses.

## Conventions

* All numbers are little endian. `u32[k]` is the 32 bit word with index k. Unlisted words are 0.
* `up(a,b)` = a/b rounded up. `rnd(x)` = floor(x + 0.5). `/` is exact division. `f32()` = round to float.
* A **slot** is 32 bytes. All sizes and strides in the instructions count slots.
* `pair(x)` = (x & 0xffff) * 0x10001: the same 16 bits twice.
* `hl(a,b)` = ((a<<4) & 0xffff) << 16 | ((b<<4) & 0xffff): two 12 bit numbers.
* Input h, w, d. Kernel kh, kw. Strides sh, sw. Output oh, ow, o. D = up(d,32), O = up(o,32), K = kh*kw.

Padding "same": oh = up(h,sh), total padding = max((oh-1)*sh + kh - h, 0), top = total/2 rounded
down, bottom = the rest. "valid": oh = (h-kh)/sh + 1 rounded down, no padding. The same in x with
left and right. The kind `na` of our sample tool is not a third padding: it is number 0 of the library's argument ("not applicable", for add and concat). A convolution or
pooling with it gives the same file as "valid" (24 samples). H = (oh-1)*sh + kh and W = (ow-1)*sw + kw are the size of the **window**: all rows
and columns the operation reads, padding included. H can be smaller than h.

### Parts next to each other (nx)

Each operation can be cut in x into **nx** parts of equal width. nx = 1 is the simple case. For
nx > 1:

* Choose nx. xt = up(ow, nx) = output columns of one part. ox = nx*xt = output columns in memory. If ow is
  not a multiple of nx, the last part computes ox - ow columns too many, from padding on the right.
* **From here on `ow` in all formulas means xt, and W = (xt-1)*sw + kw is the window of one part.** Only
  where the text says ox, all columns count.
* left stays the padding of the whole image. right = max((ox-1)*sw + kw - left - w, 0).
* Each part loads its own columns; columns that two parts share are loaded twice.
* If ox > ow, the next layer sees a tensor that is ox wide in memory, see "Chains and branches", "Extra columns".
* **The last layer of a file never has ox > ow** in the samples (more than 300 last layers with nx > 1): the stock compiler takes an nx that divides ow there.
  So the format does not tell how an output tensor with extra columns looks to the driver. Take a divisor of ow (nx = ow
  always is one), or add a copy layer.
* **A part is not smaller than the padding before it**: xt*sw >= left for nx > 1, and yt*sh >= top for ny > 1 (convolution). Equality
  occurs (18 and 6 samples; the words [12] and [14] of the input block are 0 then), a smaller part never, also not in more than 100 networks
  made to provoke it (kernels up to 21 wide or high). What the format would need then is unknown: do not make such parts.
  Only "Few channels" has a way for top > yt*sh, see there.
* **The bottom padding belongs to the last part only.** In A, B, C and D every other part ends inside the image: (ny-2)*yt*sh - top + Y <= h in all samples (more than
  400 with ny > 1 and kh > sh), the same in x. In depthwise and pooling the input is one stream in y, and there the padding is always shorter than the last input part. Only "Few channels" has
  samples where also the part before the last one reaches behind the image, see "Padding below two parts" there. Do not make such parts.

Order of the work, outside first: output depth (nt), y (ny), x (nx) for a convolution; depth, x, y for
depthwise and max pooling. nx multiplies loop counts and strides; the lists below contain it.

### Tensors in memory

Order `[y][depth group][x][32 channels]`, one byte per value. Missing channels of the last group are
0. Size h * D * w * 32. Tested with byte patterns, in both directions, for inputs and outputs.
For a first convolution with few channels (seen for 1 to 15) the stock compiler mostly uses another form with
another layout of the input, see "Few channels". It is not needed: the normal form also works with few
channels. Missing channels have weights equal to the zero point, so they add nothing. The stock compiler itself takes the normal
form for some networks with 1 to 4 channels and large kernels (5x5 and 7x7, 128 outputs or more), and all 53 of these samples match.

## The file

```
0x00                header, 64 bytes
0x40                chunk (one or more, each a multiple of 32 bytes): section list, code, transfer blocks, commands
0x40 + chunk sizes  relocation table (multiple of 32 bytes)
```

In the table below "chunk size" is the sum of all chunks, except where it says something else. Most files have one chunk.

### Header

| Offset | Value |
|---|---|
| 0x00 | 0x72417453 |
| 0x04 | 0x40 |
| 0x08 | 0x00020001 |
| 0x0c | 0x40 + chunk size + 130 * records + table size |
| 0x10 | number of chunks |
| 0x14, 0x18 | size of the first chunk; size of the largest chunk (in 5 samples that is a later one) |
| 0x1c | 0x40 + chunk size + table size = size of the file. The buffer after it holds leftovers |
| 0x20 | number of relocation records |
| 0x24 | 130 * records |
| 0x28 | 0x40 + chunk size = offset of the relocation table |
| 0x2c | number of relocation records |
| 0x30 | size of the relocation table with padding |
| 0x34 to 0x3c | 0 |

### Relocation table

One record for each buffer: every network input, output, tensors between layers, constants. The inputs come in their own order, input 0
first; the order of the rest varies. An input that several layers read has one record with several entries. Records follow each other without a gap (so they are not aligned),
then zeros up to a multiple of 32.

| Offset | Size | Value |
|---|---|---|
| 0 | 2 | size of the record: 10 + 18 * n |
| 2 | 2 | index of the record |
| 4 | 4 | 0 |
| 8 | 2 | n |
| 10 + 18*i | 4 | number of the chunk, from 1 |
| +4 | 2 | 4 (bytes) |
| +6 | 2 | 32 (bits) |
| +8 | 2 | 0 (shift) |
| +10 | 4 | place of the address word, relative to the chunk |
| +14 | 4 | value to add to the address of the buffer |

The compiler applies the records of the constants and of the tensors between layers itself: the
loaded file has buffer address + value in these words. Input and output words stay 0 and are set by
the driver. Whether the firmware reads this table is unknown. With several chunks the entries of a record stay in the order of the
layers: first those of chunk 1, then those of chunk 2, and so on. There is still one record for each buffer.

### Loading and running

Seen in every sample (`ntcheck.py` checks it):

* Flags 0x2c, priority 0, performance level 0. The flags matter: with 0 the firmware loads the network
  but refuses to run it. Our driver sends them. First block size = 0x40 + size of the **first** chunk. Number of
  layers = number of layers in the whole file.
* The network buffer is a whole number of 4096 byte pages, twice the load size. The second half
  often is a copy of the first.
* Load patches: one for each address word of a network input and one for the output word: number of the chunk with this word (from 1), 4 bytes, 32 bits, shift
  0, place relative to the chunk, value = a free number for the tensor (stock: input 1; output 2 for
  one pooling layer, 4 for one convolution, more in chains). The last patch has chunk = load size,
  value = device address of the network + load size, and 0 in all other fields.
* Running: pairs (tensor number, device address).

## Chunk

Offsets relative to the start of the chunk. A chunk with L layers has all parts of a kind together:
code of layer 1, code of layer 2, ..., then all transfer blocks, then all command lists.

| u32 | Value |
|---|---|
| 0 | number of this chunk, from 1 |
| 1 | offset of the next chunk **in the file**, 0 in the last chunk |
| 2 | 0x30000 (3 sections) + size of the next chunk, 0x30000 in the last chunk |
| 3, 4 | L << 16 \| 3, 0x40 = offset of the code |
| 5, 6 | (number of blocks) << 16 \| 2, offset of the blocks = 0x40 + size of all code |
| 7, 8 | (number of commands) << 16 \| 1, offset of the commands = end of the blocks, up to 32 |
| 9 to 15 | 0 |

The chunk ends with zeros up to a multiple of 32.

### Files with more layers than one chunk holds

The number of layers has no limit of its own: 42 max poolings stand in one chunk, 70 depthwise layers and 60 convolutions in 3 chunks. When a chunk is
full, the next layer starts a new one. Then:

* Each chunk is complete: its own section list, code, blocks and commands. All offsets in it (code of a layer in `C`, blocks in `B(ch)`, words in the
  relocation table) start again at 0 for the chunk.
* Chunks follow each other without a gap, the first at 0x40. A layer is never divided between chunks.
* Header, words 1 and 2 of the section list, chunk numbers in relocation records and load patches, first block size: as described above.
* Nothing else changes. The constants of all layers stay in one buffer, and so do the tensors between layers; a layer of chunk 2 reads a tensor that
  chunk 1 wrote, like any other. No command at the end or at the start of a chunk is different.

**Size.** The largest chunk seen has 30912 bytes. The smallest one that the stock compiler did not make (it started a new chunk instead) would have had 30784 bytes, the
next 30880. So the rule is not exactly known, but up to 30720 bytes no new chunk was started: use this as the limit (a guess of the reason: the firmware reads
a chunk into a buffer of its own). Smaller chunks are a free decision, but no sample proves a small first chunk.

Example: all 29 layers of MobileNet v1 0.25 for 128x128 in one file: chunk 1 has 24 layers and 0x7540 bytes, chunk 2 has 5 layers and 0x1a40 bytes. The file
(without leftovers) has 0x9800 bytes, 4 records with 1, 56, 57 and 1 entries. Section list of chunk 1: `1 7580 31a40 180003 40 600002 4000 1c80001 6c40`,
of chunk 2: `2 0 30000 50003 40 130002 fa0 5c0001 1860`. All 9 samples of this network, and 44 other files with 2 or 3 chunks, match. The network
as three files with 10, 10 and 9 layers has one chunk in each. None of these files has run on the NPU yet.

### Code of one layer

48 bytes: u32[0] = size of this layer's code with these 48 bytes, u32[8] = 1, the rest 0. Then
instructions of 16 bytes. If their number is odd (without this one), one more of all 0xff follows.
The tables below count this way: the last real instruction is `d 0 0 40000000`.

### Commands of one layer

A command is one u32. Two kinds have a second word, which does not count as a command: `ch<<16 | 0x803`
is followed by the offset of the transfer block for channel ch, relative to the first block of the
file, and `0x801` by the offset of this layer's code relative to the first code (0 for layer 1).

`B(ch)` is a 0x803 command, `C` the 0x801 command:

```
conv A, C  480 80409 B(2) B(1) B(0) B(5) 70409 C 10404 408 40404 20408 10408 50408 402 100404 80404 800404 20404
conv B, D  480 80409 B(2) B(0) B(1) B(5) 70409 C 10404 10408 80404 20408 408 50408 402 100404 40404 800404 20404
depthwise  480 80409 B(1) B(0) B(2) B(5) 70409 C 10404 20408 100404 10408 408 50408 402 80404 40404 800404 20404
max pool   480 80409 B(1) B(5) 70409 C 10404 10408 50408 402 80404 800404 20404
```

All values hexadecimal and constant. Blocks are stored in the order in which they are named here.
Input is channel 2 for conv and 1 otherwise, output always 5. In A and C the weights are channel 1
and the bias 0, in B and D weights 0 and bias 1; depthwise weights 0 and bias 2.

## Quantisation

Values are uint8. A range (min, max) gives

* scale = f32(f32(f32(max) - f32(min)) / 255)
* zero point = rnd(f32(-min / scale)). It can be outside 0 to 255 when the range does not include 0, see below.

With input scale si, weight scale sw, output scale so (index i, w, o for the zero points zi, zw, zo):

* V = max(|out min|, |out max|) / (si*sw). e1 = smallest e with floor(V / 2^e) <= 32767.
* M = si*sw/so. Start with e2 = 15 and lower it while M * 2^(e1+e2) >= 32767.5.
* m = rnd(M * 2^(e1+e2)). While m is even and e2 > 1: m = m/2, e2 = e2-1. (Not below 1. m = 0 never is a useful result.)

So the output is about (sum >> e1) * m >> e2, plus zo. In the instructions:

* `SHIFT(x)` = `51000000, 0x70000 | x<<10 | e2<<5, 0`
* `QUANT(k)` = `(-zi & 0xffff)<<16 | k, (zo<<18 & 0xffffffff) | ((-2*zw) & 0x3ffff) | (1 if zi > 0), 0x80000 | m<<3 | hi(zo), 2b000000`

Max pooling keeps the range: `QUANT` is `(-z & 0xffff)<<16 | 0x1001, z<<18 | (1 if z > 0), 80010 | hi(z), 2b000000`.

**Zero points outside 0 to 255.** Zero points are numbers with 17 bits and a sign here (two's complement). This is true for all operations,
also where a table below shows only the simple form:

* The zero point of the **result** (zo, or z, or z16 of layer S) is in bits 18 to 31 of the 2nd word, and its upper 3 bits are in the lowest 3 bits of the 3rd word: **hi(z) = (z & 0x1ffff) >> 14**.
  For 0 to 16383 this is 0, for -1 to -16384 it is 7.
* The zero point of the **input** is there with the other sign: -zi. Its lower 16 bits are in the 1st word, bit 16 is the lowest bit of the 2nd word. So "1 if zi > 0"
  exactly is **(-zi >> 16) & 1**. The difference counts only for 16 bit values (`z16` above 65535 or below -65535).
* The bias uses the full numbers.

The zero point does not fit into the byte that fills the padding, see "Transfer blocks", word 31. **Better: make each range include 0** (min <= 0 <= max) before
the zero point is computed; then it is always in 0 to 255 and all of this is not needed.

## Constants

One buffer for the file. For each layer with weights: bias, then weights. Each layer starts at a
multiple of 256. The buffer is rounded up to 4096.

**Bias**: one int32 for each output channel, then 0 up to up(O*128, 256) bytes. A bias b as real
number is rnd(b / (si*sw)). The stock compiler takes int32 biases with a range (bmin, bmax) and uses
rnd(value * ((f32(bmax)-f32(bmin)) / 2^32 / (si*sw))).
**Depthwise convolution with e = 1 (8 bit input): 32 times this number**, because its sums have 5 more bits (SHIFT(e1 + 5)). This comes from runs on the NPU
(2026-12-24, 6 layers of MobileNet, then the whole network with every byte equal), not from samples: all their depthwise layers have the bias 0. **For 16 bit input with
e = 1 (SHIFT(e1 + 4)): 16 times this number**, confirmed on the NPU (2026-12-25, stride 2 and odd width with raw and real biases, every output byte equal). Convolution schedules B and D use unscaled biases (1x), confirmed bit-exact on the NPU (2026-12-25, 163,840 output bytes each plus MobileNet v1 1.0, MobileNetV2 1.0, and Inception v1).

**Weights**: raw bytes without compression (the log of the compiler says that compression is off).
Missing input and output channels are the zero point zw. Order, slowest first:

* conv: `[nt][Dn/q][kh/r][q][r][kw][T][32 output channels][32*g input channels]`. The names are
  explained with the schedules. With nt = g = 1 and A or C, this is `[D][kh][kw][O][32 out][32 in]`.
* depthwise: `[D][kh][kw][32]`. Size D*K*32 bytes.

## Transfer blocks

They move data between memory and local memory. Local memory is used as rings: with several
**buffers** the next part is loaded while the current one is used.

**Input**, 37 words (0x94 bytes), or 35 words (0x8c) if left = right = 0:

| u32 | Value |
|---|---|
| 0 | size in bytes |
| 2 | kind, see below |
| 3 | nt - 1 (conv only: how often the whole input is read again) |
| 4 | address |
| 7 | 0xffffffff |
| 9, 10 | w if D > 1 |
| 11 | xt*sw if nx > 1: columns from part to part |
| 12 | xt*sw - left if nx > 1: the same for the first part, without its padding |
| 13, 14 | only with several input parts: slots from part to part; the same for the first part (without its top padding) |
| 15 | w * D |
| 17 | 1 |
| 18 | D - 1 |
| 19 | pair(W - 1) |
| 20 | nx - 1 |
| 21 | pair(rows of one part - 1) |
| 22 | number of input parts - 1 |
| 26 | right \| left<<6 \| bottom<<12 \| top<<20 |
| 29 | nin - 1 (number of buffers) |
| 31 | (zi \| zi<<8) & 0xffff: byte for the padding, twice. 0 for max pool. If zi is outside 0 to 255 the two bytes differ (zi = -255: 0xff01). 183 layers have such a word and match. **Which of the bytes the hardware takes is unknown**, and neither is the right value |
| 32, 33 | w * (depth groups loaded together: D for A and C, q*g for B, 1 for depthwise and max pool) |
| 34 | pair(W - 1) |
| 35, 36 | pair(max(left-1,0)), pair(max(right-1,0)); only in the long form |

Here w is the width of the tensor **in memory** (see "Chains and branches").
Kind: conv (0x08008a41 if nx = 1, 0x08008641 if nx > 1) | (2*groups loaded together - 1)<<20 | (0x20000000 if g = 2); depthwise
0x0818a641 (e = 2) or 0x0810a641 (e = 1); max pool 0x0810a601.

**Weights and bias**, 30 words (0x78 bytes): [0] = 0x78, [2] = kind, [4] = address, [7] = 0xffffffff,
[9] = [10] = n, [16] = pair(n-1), [29] = buffers - 1.

* Bias: kind 0x38401, n = 4*O (D instead of O for depthwise), 1 buffer.
* Conv weights: kind 0x8601, n = slots in one chunk (see schedules), nw buffers, [18] = chunks in
  one output part - 1, [22] = nt - 1; if nt > 1: [13] = [14] = slots in one output part. Schedules B, D:
  [20] = ny*nx - 1.
* Depthwise weights: kind 0x8a601 (e = 2) or 0xa601 (e = 1), n = K, nw buffers, [15] = [17] = K*D, [18] = D-1.

**Output**, 22 words (0x58 bytes). ow = columns of one part, ox = ow*nx = columns in memory, yt = rows in one output part, ny = number of these parts, T = depth groups
in one part:

| u32 | conv | depthwise, max pool |
|---|---|---|
| 0 | 0x58 | 0x58 |
| 2 | 0xa209 if nx = 1, 0x9a09 if nx > 1 | 0xa609, max pool 0xa601 |
| 4 | address | address |
| 5 | 0xffffffff | 0xffffffff |
| 6 | ox*T | ox |
| 7 | ow | ow |
| 8 | ox*yt*O | ox*yt*D |
| 9 | ox*O | ox*D |
| 10 | pair(ow-1) | pair(ow-1) |
| 11 | ox | ox |
| 12 | nt - 1 | D - 1 |
| 13 | pair(T-1) | 0 |
| 14 | nx - 1 | nx - 1 |
| 15 | pair(yt-1) | pair(yt-1) |
| 16 | ny - 1 | ny - 1 |
| 17 | pair(ow*yt*T - 1) | pair(ow*yt - 1) |
| 18 | first slot << 7, see below | 0x20000000 \| D<<7, max pool 0x20000000 |
| 19 | nout - 1 | nout - 1 |

First slot: ow*yt*T + O in A and B, O in C and D (B and D also set 0x10000000). The slots before it hold the
bias (4 slots of 32 bytes for each group, but counted as one row: O rows) and, in A and B, the sums.

**Strided spatial scatter (hardware-verified, 2026-12-26).** An output transfer block can write a sub-grid
`(h_sub, w_sub)` directly into a larger joint tensor of width `target_w` at spatial stride `(sy, sx)` and
phase `(py, px)` with no extra instruction or copy: set `u[4] = base + ((py * G + g0) * target_w + px) * 32`
(for output group `g0`), `u[6] = target_w * T` (conv) or `target_w` (other), `u[7] = sx` (forcing `ow = 1`,
`nx = w_sub` whenever `sx > 1`), `u[8] = target_w * yt * sy * G`, `u[9] = target_w * sy * G`, and
`u[11] = target_w`. Verified bit-exact on `/dev/accel/accel0` for `copy`, `depthwise`, `avgpool`, and `conv`
(schedules A, B, and C).

## Instructions: loops

Four units step through local memory: 0 = input, 1 = weights, 2 = reader of sums (bias first),
3 = writer. Each unit has up to 4 loop levels, level 0 outside. A level is 3 instructions.

`L(u, l, A, B, C, D, E; tag, tot, ctl, s0, s1, p0, p1, p2)`:

```
1st: bits 0-6    0x61 + 8*l        (for l=0..3: 61, 69, 71, 79)
     bits 14-24  tag
     bits 25-40  A     bits 41-56  B     bits 57-72  C     bits 73-88  D     bits 89-95  E
     bits 96-127 0x20000000 + (u<<24) + (l<<18)
2nd: bits 18-49  tot               (one number that crosses the word border)
     bits 50-    tot again         (added to ctl with "or")
     bits 64-95  ctl
     bits 96-127 0x20200000 + (u<<24) + (l<<18) + (s0<<6) + s1
3rd: p0, p1, p2, 0x20400000 + (u<<24) + (l<<18)
```

In words of the 2nd: `tot<<18, tot<<18 | tot>>14, ctl | tot>>14, ...`. A is the inner loop. s0 is the
step of A, the two halves of p0 (hl) belong to B and C and p1 (number << 4) to D (guess, it fits all
formulas). E, tag and s1 are constants in the tables. Fields left out of the lists below are 0.

## Convolution

### Free decisions

* **g**: 1, or 2 = pairs of depth groups (64 inputs at once). The stock compiler uses 2 when D = 2.
  Needs even D. Dn = D/g.
* **nt**: parts in output depth, a divisor of O. T = O/nt.
* **yt**: output rows of one part, ny = up(oh, yt). If ny = 1, everything below uses H. If ny > 1 replace
  H by Y = (yt-1)*sh + kh. Each part loads its own rows; shared rows are loaded twice.
  Input block: [13] = yt*sh*w*D, [14] = (yt*sh - top)*w*D, [22] = ny-1, bottom = (ny*yt-1)*sh + kh - top - h,
  not below 0.
* **Schedule**:
  * **C**: only if K*Dn = 1. No sums are kept.
  * **A**: the weights of one output part are loaded as one chunk. The whole depth of the input is
    in local memory. q = Dn, r = kh.
  * **D**: only if K*Dn = 1. Like C, but the weights use one half of their memory (as in B) and the other half
    makes room for more outputs: n*T + O up to 2048. The stock compiler takes it for 1x1 with many outputs.
  * **B**: input and weights come in small pieces: q depth steps (divisor of Dn) and r kernel rows (divisor of
    kh). Simplest and most used: q = r = 1.

n = ow*yt (points in one part). P = H*W. in = P*D. ws = K*D*T*32 (weight slots of one output part).
Chunk: ch = ws in A and C, ch = 32*g*T*kw*r*q in B, 32*g*T in D. line = 32*g*T.
nin = 1 to 8, not more than 1024/in in A and C, 1024/(P*g*q) in B, 1024/(P*g) in D. nw = 1 to 8, not more than 2048/ch (B, D: 1024/ch).
The largest is a safe choice; the stock compiler sometimes takes less.
few = (n*T < 64). hold = 1<<30 | (n*T-1)<<24 if few (cut to 32 bits), else 0. last = n*T-1 if few, else 0. z = 0x100 if few, else 0.
R(x) = x mod 1024.

### Limits

The first four rows were true in all 3309 convolution layers of the samples, and there are samples at or just below each
of them. So they look like the sizes of the local memories (guess): 1024 slots of input; 2048 slots that weights
use alone in A and C, and share half and half with sums and outputs in B and D; 1024 slots for sums and output in A and C.

| | A | B | C | D |
|---|---|---|---|---|
| input slots of one part, times nin: H*W*D (B: H*W*g*q) | 1024 | 1024 | 1024 | 1024 |
| weight chunk ch, times nw | 2048 | 1024 | 2048 | 1024 |
| sums and output: 5*n*T + 4*O | 1024 | 2048 | - | - |
| output: nout*(n*T + O) | - | - | 1024 | 2048 |
| largest window width W seen | 179 | 204 | 223 | 220 |
| largest nx seen | 151 | 191 | 53 | 47 |
| largest K seen | 49 (64 with 8x8) | 315 | 1 | 1 |
| largest input depth seen, channels | 352 | 1024 | 64 | 64 |

**Which of these are limits?** Only the first four rows: they are full (the value itself occurs) and never exceeded, so they are limits of the stock compiler and very likely sizes of memories.
W, nx, K and the depth are **only the largest values that we happened to try**. Each new set of samples moved them, and no larger value was ever refused because of them. Their real bounds
are the four rows and the width of the fields: 16 bits for counts and `pair`, 12 bits for strides, 6 bits for left and right. The same is true for the "Limits seen" of the other operations.
Whether the hardware would accept more than the stock compiler uses, no sample can show.

(5 slots for each point: 4 for the sum of 32 channels with 32 bits, 1 for the output. Also 4 slots of bias for
each group.) Input is 1024/P for each buffer in B and D. Prefer at least 2 buffers of input.
**nout*(n*T + O)**, not nout*n*T + O: in 4 samples the two rules give different numbers (n*T = 336, O = 16 and n*T = 320, O = 32, both 1x1),
and all 4 have nout = 2 = 1024/(n*T + O) and not 3. The largest value seen is 1024 in C and 2024 in D.
The loop counts have 16 bits, the strides s0, p0 and p1 have 12 bits, sizes in `pair` 16 bits, left and right 6 bits.
**Simplest class**: one part, H*W*D <= 512, K*D*O*32 <= 1024, 5*n*O + 4*O <= 1024, then schedule A
(or C) with nt = 1, yt = oh.

**Wide images.** Take the smallest number of input slots, nx*ny*H*W with H and W of one part, among the pairs (nx, yt)
that fit the table. Wide and flat parts, such as 3 rows, read their shared rows often. Square parts are better for
large kernels. Example: 224 x 224 x 32, kernel 3x3, stride 1, "same", 32 outputs, schedule A: n*1*5 + 4 <= 1024 gives
n <= 204 and H*W <= 512 (2 buffers). nx = 16, xt = 14, yt = 14 gives W = H = 16, 256 slots, 16*16 parts.

### Schedule A (54 instructions)

```
L(0,0, nt,1,1,1,2;            s0=R(in*nx*ny), s1=1)
L(0,1, 1,1,nx,ny,11;          s0=W*kh*g, s1=1, p0=hl(R(in),R(in)), p1=R(in*nx)<<4)
L(0,2, kh,1,1,Dn,11;          s0=W*g, s1=1, p0=hl(g,g), p1=P*g<<4)
L(0,3, ow,yt,T,kw,9;          tot=n*K*Dn*T-1, ctl=40c00000|(nin-1)<<24, s0=sw*g, s1=1, p0=sh*W*g<<4, p1=g<<4, p2=80)
L(1,0, nx,ny,nt,1,2;          ctl=80000000, p0=(ws mod 2048)<<20)
L(1,1, T,kw,kh,Dn,9;          tot=T*K*Dn*ny*nx-1, ctl=c0800000|(nw-1)<<24, s0=32*g, p0=hl(line*kw,line), p1=(line*K mod 2048)<<4, p2=80)
L(2,0, n,T,ny*nx,nt,0;        p0=40, p1=4*T<<4)
L(2,1, 1,1,1,1,10;            tag=O)
L(2,2, ow,yt,T,(K*Dn-1)*nt*ny*nx,9;   tag=O, tot=last, ctl=hold, s0=4*T, p0=hl(4,4*ow*T), p2=z)
L(3,0, 1,1,1,1,10;            tag=O)
L(3,1, ow,yt,T,(K*Dn-1)*nt*ny*nx,25;  tag=O, tot=last, ctl=hold, s0=4*T, p0=hl(4,4*ow*T), p2=z)
L(3,2, nt*ny*nx,1,1,1,10;     tag=n*T+O)
L(3,3, ow,yt,T,1,25;          tag=n*T+O, tot=n*T-1, ctl=40000000, s0=1, p0=hl(ow,ow*T), p1=n*T<<4, p2=80)
```

**Large counts.** The count N = (K*Dn-1)*nt*ny*nx of L(2,2) and L(3,1) has 16 bits. If N > 65535, a factor f of nt*ny*nx moves to the level
outside: N/f stands in L(2,2) and L(3,1), and f is the first count of L(2,1) and L(3,0), which else is 1. To find f: start with f = 1 and
c = nt*ny*nx; while N/f > 65535, take the smallest prime factor of c, multiply f by it and divide c by it. The same in schedule B. (27 samples of round 11, more
in round 12. The largest N in one count was 65390.)

E is decimal in all lists; ctl, p2 and `p0=40` are hexadecimal. Then these instructions (hexadecimal;
`few` changes three values, F = c000 if g = 2 else 0, MM = 3cc00000 if g = 2 else 2d400000):

```
000007a1 ffffff80 101cff|F     24000000
000007a1 ffffff80 1004ff|F     25000000
2a828021 d57d7fa0 a0df         26000000
2a828061 d57d7fa0 a8df (few: 10a8df)  26040000
80000029 7fffff82 MM|618fd     27000028
80000069 7fffff82 MM|458fd     27040018
55050061 aafaffc0 1011bf       28000000
08000000 00010000 0            28200000
55050029 aafaffc0 1490bf       28040000
SHIFT(e1)                      28240000
01541401 feabebff 12 (few: 4012)  29000000
01541400 feabebff 5036         29040000
QUANT(111)
ffffffff 0 0                   2b080000
0000000d 0 0                   40000000
```

### Schedule C (39 instructions)

The levels of units 0 and 1 are as in A (K = kh = kw = Dn = 1), and `L(2,0, ...)` is the same. No other
level of unit 2. nout = 1 to 4, not more than 1024/(n*T+O) (rounded down).

```
L(3,0, up(nt*ny*nx,nout),1,1,1,10;  tag=O)
L(3,1, ow,yt,T,nout,25;       tag=O, tot=n*T-1, ctl=40000000|(nout-1)<<24, s0=1, p0=hl(ow,ow*T), p1=n*T<<4, p2=80)
```

Then:

```
000007a1 ffffff80 101cff|F     24000000
000007a1 ffffff80 1004ff|F     25000000
2a828021 d57d7fa0 a0df         26000000
80000029 7fffff82 MM|618fd     27000028
80000069 7fffff82 MM|458fd     27040018
55050021 aafaffc0 1090bf       28000000
SHIFT(e1)                      28200000
01541400 feabebff 4012         29000000
55050069 aafaffc0 bf           2a000000
QUANT(111), then the last two lines of A
```

### Schedule B (57 instructions)

Addresses in the input and weight rings are taken modulo 1024.

```
L(0,0, nt,1,1,1,2;            s0=R(in*nx*ny), s1=1)
L(0,1, kh/r,Dn/q,nx,ny,11;    s0=W*g*r, s1=1, p0=hl(R(in),R(P*g*q)), p1=R(in*nx)<<4)
L(0,2, r,1,q,1,11;            s0=W*g, s1=1, p0=hl(P*g,g), p1=kw*g<<4)
L(0,3, ow,yt,T,kw,9;          tot=n*K*q*T-1, ctl=40c00000|(nin-1)<<24, s0=sw*g, s1=1, p0=sh*W*g<<4, p1=g<<4, p2=80)
L(1,0, ny,nt,1,1,2;           s0=R(ws*nx), p0=R(ws*nx*ny)<<4)
L(1,1, 1,kh/r,Dn/q,nx,11;     s0=R(ch), p0=hl(R(ch*kh/r),R(ch)), p1=R(ws)<<4)
L(1,2, T,kw,r,q,9;            tot=T*kw*r*q-1, ctl=40400000|(nw-1)<<24, s0=32*g, p0=hl(line*kw,line), p1=line*kw*r<<4, p2=80)
L(2,0, n,T,ny*nx,nt,0;        ctl=80000000, p0=40, p1=4*T<<4)
L(2,1, 1,1,1,1,2;             tag=O, ctl=80000000)
L(2,2, as in A;               ctl=hold|80000000)
L(3,0, 1,1,1,1,2;             tag=O, ctl=80000000)
L(3,1, as in A;               ctl=hold|80000000)
L(3,2, nt*ny*nx,1,1,1,10;     tag=n*T+O, ctl=80000000)
L(3,3, as in A;               ctl=c0000000)
```

The fixed instructions are those of A, with 1008ff instead of 1004ff in the second one and
QUANT(1311) instead of QUANT(111).

### Schedule D (42 instructions)

Units 0 and 1 and `L(2,0, ...)` are those of B with q = r = kh = kw = 1 and Dn = 1. No other level of unit 2.
nout = 1 in almost all samples, 2 in a few.

```
L(3,0, up(nt*ny*nx,nout),1,1,1,10;     tag=O, ctl=80000000)
L(3,1, ow,yt,T,nout,25;       tag=O, tot=n*T-1, ctl=c0000000|(nout-1)<<24, s0=1, p0=hl(ow,ow*T), p1=n*T<<4, p2=80)
```

Then the fixed instructions of C, with 1008ff instead of 1004ff in the second one. QUANT(111) as in C.
In all samples n*T >= 64; small parts are untested.

The `tot` of L(0,3) in B was only seen with r = q = 1, r = kh and q = 2; for other values it is a guess.

## Depthwise convolution (33 instructions)

e = 2 if ow is even, sw = 1 and Y*W*2 <= 1024 (two columns at once), else 1. X = ow/e. (Y is below. Use the Y that belongs
to e = 2 for this test.)

yt and ny as for conv, but the input parts are different: rows are **not** loaded twice. The input is
one stream of parts of Y rows, and the ring keeps the old rows.

* Y = (yt-1)*sh + kh. If ny > 1, round Y up to a multiple of sh. (With ny = 1 the stock compiler also does this if
  kh < sh and the rounded value is below h.)
* my = up(H, Y) input parts. ny = max(ny, ((my*Y - kh)/sh + 1)/yt), both divisions rounded down.
* bottom = max(my*Y - top - h, 0). If my > 1, input block: [13] = Y*w*D, [14] = (Y-top)*w*D, [22] = my-1.

P = my*Y*W*e, y2 = ny*yt, nin = min(16, 2048/(Y*W*e)), nw = min(8, 1024/(K*e)), nout = a divisor
of D*ny*nx with nout*ow*yt + 4*D <= 1024 (a power of two up to 8 in most samples; hardware testing on
`16x16x256` with `D = 8, nout = 4` confirmed that the `4*D` bias slots at the base of output SRAM collide
with the ring if `nout*ow*yt` reaches 1024). Additionally, for `D > 1`, `nx > 1`, or stride-1 multi-part (`ny > 1` and `sh = 1`), `my*Y` must be at least
`(y2 - 1)*sh + kh` (otherwise depthwise layers such as `64x64x96 -> 32x32x96` 3x3 stride-2, `128x128x32` 3x3
stride-1, or `257x87x16` 3x3 stride-1 underflow their input stream and stall firmware with status `0x2712`).

**Depthwise stream coverage (Wave 6).** For the 64×64×16, stride-2, 3×3 depthwise layer the old `yt=6` produces six output parts. The last row needs `(36-1)*2+3 = 73` rows but the five 14-row DMA parts supply 70. The single-group, single-strip exception let this pass. Automatic planning now requires `my*Y >= (ny*yt-1)*sh+kh` for every depthwise candidate. With `yt=5`, six 12-row parts supply 72 rows and 35 output rows require 71. Forced short plans can be compiled offline for comparison. The device loader refuses them.

The old automatic plan for MobileNet v1 0.25 (128×128) still encodes as `2378003a666164a9` when forced. The earlier sample plan was `7affb555f9d28d63`. The corrected automatic plan `aa462e5c01a7e3bd` ran in 1.974 ms on an all-zero input with 0 of 1,001 raw bytes different and no firmware stall.
**Input depth-group slicing (for `D > 32` / `> 1,024` channels).** For a chunk reading `d <= 32` depth groups
starting at `in_group` out of an intermediate tensor with `in_groups` total depth groups, setting the input
transfer block address offset to `in_group * w * 32` bytes, `u[15] = w * in_groups` (and `u[13] = step * w * in_groups`,
`u[14] = (step - top) * w * in_groups` when `my > 1`), while keeping `u[9] = u[10] = w` and `u[18] = d - 1`, reads
that contiguous group slice in place with zero extra copies. Paired with standard output group slicing (`Concat`
output offset `group * ox * 32` and `u[8]/u[9]` strided by `groups`), this handles `> 1,024`-channel depthwise
and pooling layers bit-exact on `/dev/accel/accel0` (hardware-verified for `e = 1` and `e = 2`, 1,088–1,536 channels).

If ny = 1: again = (oh <= kh), late = kh. If ny > 1: again = (sh < kh), late = (kh-1)/sh rounded down.
rows = yt + late if again, else yt.

```
L(0,0, y2,nx,D,1,2;      ctl=80040000, s0=sh*W*e, p0=hl(P*nx mod 2048, P mod 2048))
L(0,1, kw,kh,1,X,9;      tot=X*K*rows-1, ctl=c0800000|(nin-1)<<24, s0=e, p0=hl(e,W*e), p1=sw*e*e<<4, p2=80)
L(1,0, y2,nx,D,1,2;      p0=K*e<<20)
L(1,1, kw,kh,1,X,9;      tot=X*y2*K*nx-1, ctl=40400000|(nw-1)<<24, s0=e, p0=hl(e,kw*e), p2=80)
L(2,0, 1,X*nx,y2,D,0;    s0=4, s1=1, p1=4<<4)
L(3,0, D*ny*nx/nout,1,1,1,2; tag=D, s1=1)
L(3,1, 1,X,yt,nout,25;   tag=D, tot=X*yt-1, ctl=40000000|(nout-1)<<24, s0=1, s1=1, p0=hl(ow,e), p1=ow*yt<<4, p2=80)
```

If `again`: c = X*K*yt goes into the **first** instruction of L(0,1): its low 14 bits at bits 100 to 113, and the rest
(c >> 14) into the lowest bits of the next instruction.

| e = 2 | e = 1 | |
|---|---|---|
| 7a1 ffffff80 10a4ff | 7a1 ffffff80 1064ff | 24000000 |
| 7a1 ffffff80 10d4ff | 7a1 ffffff80 1064ff | 25000000 |
| 28021 fffd7f80 e0ff | 28021 fffd7f80 a0ff | 26000000 |
| 28021 fffd7f80 14618ff | 28021 fffd7f80 d4618ff | 27000008 |
| 28061 fffd7f80 c610ff | 28061 fffd7f80 cc610ff | 27040008 |
| 50021 fffaff80 3080ff | 50021 fffaff80 1080ff | 28000000 |
| SHIFT(e1) | SHIFT(e1 + 5) | 28200000 |
| 1400 ffffebfe 4013 | same | 29000000 |
| 50061 fffaff80 ff | same | 2a000000 |
| QUANT(1111) | same | |
| f 0 0 | ffffffff 0 0 | 2b080000 |
| d 0 0 | same | 40000000 |

Limits: Y*W*e = 1024 (largest seen 1017). Largest values seen, not limits: ow*yt = 501, W = 223, nx = 197, K = 117 (31x3 too), D = 32.
**256 channels are not a limit**: 288, 320, 384, 512, 768 and 1024 channels (30 samples, 4 to 14 rows) follow the same rules. A depth multiplier is not covered.

e = 1 is also allowed when e = 2 would fit: 4 depthwise layers of the samples have it (all 3x3, stride 1, D = 1, nx = 4, xt = 4, yt = 12). Why is unknown.

## Max pooling (22 instructions)

Y, my, ny, again, late and rows as for depthwise. P = my*Y*W, y2 = ny*yt, nin = min(16, 2048/(Y*W)),
nout = min(16, 1024/(ow*yt)). No constants.

```
L(0,0, y2,nx,D,1,2;      ctl=80040000, s0=sh*W, p0=hl(P*nx mod 2048, P mod 2048))
L(0,1, kw,kh,1,ow,9;     tot=ow*K*rows-1, ctl=c0800000|(nin-1)<<24, s0=1, p0=hl(1,W), p1=sw<<4, p2=80)     again: c = ow*yt*K
L(3,0, D,1,1,1,2;        s0=R(ow*y2*nx), s1=1)
L(3,1, 1,ow,y2,nx,25;     tot=ow*yt-1, ctl=40100000|(nout-1)<<24, s0=1, s1=1, p0=hl(ow,1), p1=R(ow*y2)<<4, p2=80)
7a1 ffffff80 1014ff         24000000
28021 fffd7f80 14c420ff     27000008
28061 fffd7f80 144420ff     27040008
50021 fffaff80 c0ff         28000000
11000000 70020 0            28200000
1400 ffffebfe 4013          29000000
50061 fffaff80 ff           2a000000
QUANT for max pooling
1 0 0                       2b080000
d 0 0                       40000000
```

Limits: Y*W = 1024, ow*yt = 512 (both occur). Largest values seen, not limits: W = 226, nx = 193, K = 225, D = 32 (and D = 64 for 1x1 `Copy`, i.e. 2,048 channels, verified bit-exact on NPU230 hardware on 2026-12-26). The rings hold whole images in y, so pooling and depthwise
need parts in x only if a few rows of the full width do not fit.

## Copy

There is no copy operation. A copy is a max pooling with a 1x1 window and stride 1. The stock compiler uses it in front of add and concat and for
a concat at the end of a network. A copy **can also change the range**: take e1, e2, m from "Quantisation" with si = scale of
the input, 1 in the place of sw, and the new range as output range; zi of the input, zo of the new range. Then the instruction 28200000 is
`11000000 70000|e1<<10|e2<<5 0`, and QUANT is `(-zi & 0xffff)<<16 | 0x1001, zo<<18 | (1 if zi > 0), 0x80000 | m<<3, 2b000000`. With the same
range this gives the constants of "Max pooling".

## Average pooling without padding (26 instructions)

For "valid", and for "same" when all four paddings are 0. The range stays. Like max pooling, with these differences:

* The input rows Y are rounded up to a multiple of sh only if ny > 1.
* A third block, between input and output: channel 0, kind 0x8401, a "Weights and bias" block with n = 1 and 8 buffers. It points to 32 bytes in the
  constants: one byte 1, then 31 zeros. (A bias has the first place in the constants of a layer, here these 32 bytes are all.)
* Input block: kind 0x0810a641, [31] = (z | z<<8) & 0xffff.
* e1, e2, m from "Quantisation" with si = scale/K, 1 in the place of sw and the same range as output.

L(0,0), L(0,1) with `again`, L(3,0) and L(3,1) are those of max pooling. Between L(0,1) and L(3,0) stands one more level, whose total c = K*D*nx*ow*y2 - 1 is written in the
second place only: its three instructions are the first and third of `L(1,0, K,D*nx*ow,y2,1,0; p2=80)`, and between them

```
0  c<<18 (32 bits)  47400000|c>>14  21200000
```

Then:

```
7a1 ffffff80 1064ff         24000000
7a1 ffffff80 1010ff         25000000
28021 fffd7f80 c4610ff      27000008
28061 fffd7f80 cc610ff      27040008
50021 fffaff80 1080ff       28000000
SHIFT(e1)                   28200000
1400 ffffebfe 4013          29000000
50061 fffaff80 ff           2a000000
(-z&ffff)<<16|1011, z<<18 | (1 if z > 0), 80000|m<<3, 2b000000
ffffffff 0 0                2b080000
d 0 0                       40000000
```

Commands: `480 80409 B(1) B(0) B(5) 70409 C 10404 10408 408 50408 402 80404 40404 800404 20404`.

Global average pooling is the case kh = h, kw = w, "valid" (more than 200 samples, K up to 168, up to 2048 channels).

For a few of them the stock compiler writes `again` = no although yt <= kh (then rows = yt, c = 0): 4x4 with D = 32, 7x7 with D = 16 and 64, 8x8 with D = 16 and 48. These sizes always
have it, the neighbours (D = 15, 17, 24, 31, 33 and so on) never, and 4x4 with D = 8 or 7x7 with D = 8 and 32 do not. We found no rule. Both forms describe the same work, so take the normal one.

## Average pooling with padding (35 instructions)

The mean is taken over the **real** values in the window, so the number of values differs near the border. The stock compiler makes a depthwise
convolution with a weight of its own for each output place. It has no bias.

**Weights.** cnt(y,x) = rows of the image in the window of (y,x) times columns of the image in it. Take all cnt of the output.
L = their least common multiple.

* If L / min(cnt) <= 255: weight = L/cnt, zw = 0.
* Else lo = f32(1/max(cnt)), step = f32((f32(1/min(cnt)) - lo) / 255), L = 1/step, zw = -rnd(f32(lo/step)), weight = (rnd(f32(f32(1/cnt)/step)) + zw) & 255.
  The single precision matters: windows such as 3x9, 5x9 and 8x3 have values that end in exactly .5, and double precision rounds some of them the other way. (For m use L = 255/(1/min - 1/max) in double.)
* Places outside the output (extra rows and columns): weight = zw & 255.
* m = rnd(32768/L), e2 = 15, e1 = 0; while m is even and e2 > 1: m = m/2, e2 = e2-1.

The constants of the layer are the table `[nx][ny][yt][xt][K]`, one byte each; all K bytes of an output place are equal. Each part `[yt][xt][K]` is filled with zeros up to
whole slots: size = up(xt*yt*K, 32) slots.

**Largest table of one part**: 2*size <= 1024 (the weight block always has 2 buffers). The largest size seen is 507 slots, and nothing between 508 and 512 or above. So 512 is
probably the limit of the stock compiler; whether one buffer with up to 1024 slots works is unknown.

**Parts.** Y, my, ny, again as for average pooling without padding, here with a ring of 1024: Y*W <= 1024, nin = min(16, 1024/(Y*W)).
nout = min(16, 1024/(ow*yt)). part = ow*yt, P = my*Y*W, y2 = ny*yt. more = (ny > 1 and sh < kh); rows = yt + (kh-1)/sh (rounded down) if more, else yt.

```
L(0,0, nx,D,1,1,2;       s0=R(P), p0=hl(0,R(P*nx)))
L(0,1, ow,1,yt,ny,11;    ctl=200000, s0=sw, p0=hl(W*sh,0), p1=W*sh*yt<<4)
L(0,2, kw,kh,1,1,9;      tot=ow*K*rows-1, ctl=40400000|(nin-1)<<24, s0=1, p0=hl(1,W), p2=80)
L(1,0, nx,D,1,1,2;       ctl=80000000, s0=size*ny mod 2048, p0=hl(0,size*ny*nx mod 2048))
L(1,1, ow,1,yt,ny,11;    ctl=80100000, *)
L(1,2, kw,kh,1,1,9;      tot=part*K-1, ctl=c1800000, *, p2=80)
L(3,0, D,1,1,1,2;        s0=R(ow*y2*nx), s1=1)
L(3,1, 1,ow,y2,nx,25;    tot=part-1, ctl=40100000|(nout-1)<<24, s0=1, s1=1, p0=hl(ow,1), p1=R(ow*y2)<<4, p2=80)
7a1 ffffff80 1018ff            24000000
7a1 ffffff80 1068ff            25000000
2800021 fd7fff80 44610ff       27000008
2800061 fd7fff80 4c610ff       27040008
5000021 faffff80 c0ff          28000000
11000000 70000|e2<<5 0         28200000
140000 ffebfffe 4013           29000000
5000061 faffff80 ff            2a000000
(-z&ffff)<<16|1011, z<<18 | ((-2*zw)&3ffff) | (1 if z > 0), 80000|m<<3, 2b000000
1 0 0                          2b080000
d 0 0                          40000000
```

\* The strides of the weights count bytes here. They are four 16 bit numbers in a row, from bit 1 of the 18 bits `s0<<6 | s1` on: the lowest 18 bits of the 4th word of the
2nd instruction of the level (call them s), then p0 and p1 of the 3rd. For A, B, C, D the numbers are

| | A (s, bits 1 to 16) | B (s bit 17, p0 bits 0 to 14) | C (p0 bits 15 to 30) | D (p0 bit 31, p1 from bit 0) |
|---|---|---|---|---|
| L(1,1) | K | ow*K | ow*K | 32*size |
| L(1,2) | 1 | kw | 0 | K |

So for L(1,1): s = 2*K | (ow*K & 1)<<17, p0 = ow*K>>1 | (ow*K & 1)<<15 | (ow*K>>1)<<16, p1 = size<<4; for L(1,2): s = 2 | (kw & 1)<<17, p0 = kw>>1 | (K & 1)<<31, p1 = K>>1.

If more: `again` with c = part*K for the two levels L(0,2) and L(1,2) (c in the first instruction of the level, as for depthwise).

**Blocks.** Input, channel **0**: as for average pooling without padding ([31] with z). Weights, channel **1**: 30 words, [0] = 0x78, [2] = 0xa601, [7] = 0xffffffff,
[9] = [10] = 0, [13] = [14] = size if nx*ny > 1, [15] = [17] = size, [16] = pair(size-1), [18] = D-1, [22] = nx*ny-1, [29] = 1.
Output, channel 5: as for max pooling. Commands: `480 80409 B(0) B(1) B(5) 70409 C 10404 408 10408 50408 402 40404 80404 800404 20404`.

A compiler can also use a depthwise convolution when the padding counts as part of the mean; then no table is needed.

## Add (24 instructions)

The sum of two tensors A and B of the same shape, with a new range. **The range of the result is needed**; without it the stock compiler writes m = 0.
The operation does not know rows or columns: a tensor is a list of N = h*D*w slots (w = row length in memory).

* a = slots of one part, m = up(N,a) parts. a is a multiple of e. Largest a seen 256.
* Both tensors are in one buffer. The second starts `gap` slots after the first; gap >= a*m (free). Either of the two can be the first:
  A below is the one that is first in memory.
* e = slots at once: 2, 4, 8 or 16. With e = 2 always correct (159 samples), 4 (6), 8 (10), 16 (29).
* X = a/e. nin = 1 to 8, nin*a <= 512. nout = 1 to 8, nout*a <= 1008. t = nout*a/4, which **must be an exact integer** (`nout*a` divisible by 4; verified on NPU230 hardware on 2026-12-26 where `a = 254, nout = 3` truncates `t` to 190 and corrupts output from slot 760 onward).
* **Weights** wA and wB: two positive 16 bit numbers with wA : wB = sA : sB (the scales). Any good pair should do. The stock compiler takes
  this one in 39 of 40 fresh samples (213 of 222 in total; the others are exact ties, where it takes the same fraction with a slightly smaller factor, for example 4092 : 9207 and not 4488 : 10098):
  both 1 if the scales are equal. Else r = f32(small scale / big scale). top = 65535; while top*(1+r) >= 16384: top = top*7/8 rounded down. For each big weight M from 1
  to top take N = rnd(f32(M*r)) and the error |f32(N/M) - r|. The smallest error wins, on a tie the largest M. So wA + wB always stays below 16384.
* u = max(sA,sB)/max(wA,wB) (double precision). e1, e2, m from "Quantisation" with si = u, 1 in the place of sw, and the range of the result.

```
L(0,0, 2,X,m,1,0;        tot=2*X-1, ctl=c0800000|(nin-1)<<24, s0=2*a, p0=hl(4*a,2*e), p1=(4*a*m mod 2048)<<4, p2=80)
L(1,0, 2,X,m,1,0;        s0=2)
L(2,0, 1,X,m,1,0;        tag=t, s1=1)
L(3,0, X,nout,up(m,nout),1,24;   tot=X-1, ctl=40000000|(nout-1)<<24, s0=e, s1=1, p0=hl(0,a), p2=80)
7a1 ffffff80 1000ff (10a0ff if e = 2)   24000000
7a1 ffffff80 10ff              25000000
a1 ffffff00 d0ff               26000000
a1 ffffff00 14618ff            27000008
e1 ffffff00 c610ff             27040008
121 fffffe80 (2*e-1)<<20|80ff  28000000
SHIFT(e1)                      28200000
4 fffffffa 4003                29000000
161 fffffe80 ff                2a000000
111, zo<<18, 80000|m<<3, 2b000000
(1<<2*e)-1 0 0                 2b080000
d 0 0                          40000000
```

**Constants**: bias = 32 times the int32 -(zA*wA + zB*wB), then zeros up to 256 bytes; then 32 times wA and 32 times wB as int16.

**Blocks**, in this order. Input, channel 1, 30 words: [0] = 0x78, [2] = 0x88601, [4] = address of A, [7] = 0xffffffff, [9] = [10] = a if m > 1, [15] = gap, [16] = pair(a-1), [17] = a,
[18] = m-1, [21] = pair(1), [29] = nin-1. Bias, channel 2: kind 0x38401, n = 4, [28] = t*128. Weights, channel 0: kind 0x38401, n = 4. Output, channel 5, 22 words:
[0] = 0x58, [2] = 0x8609, [4] = address, [5] = 0xffffffff, [6] = [11] = a, [7] = a*m, [10] = [17] = pair(a-1), [12] = m-1, [18] = 0x20000000, [19] = nout-1.
Commands: `480 80409 B(1) B(2) B(0) B(5) 70409 C 10404 20408 100404 408 40404 10408 50408 402 80404 800404 20404`.

The output takes a*m slots, which can be more than N. If a*m > N, make the buffer that large.

**Where the inputs come from.** A network input is always copied first (one "Copy" layer each, the range stays), because both tensors must be in one
buffer. The result of another layer needs no copy if it already lies at the right distance and in the right order: then `gap` is
just the distance of the two tensors. Both must have the same row length in memory (extra columns).

## Concat in depth

No instructions of its own. The inputs are written next to each other in depth: a **joint tensor** `[y][depth group][x][32]` with DJ = sum of all D groups.

* **Range**: the joint range is (smallest min, largest max) of all inputs.
* Each input is written into its slice: by a "Copy" layer to the joint range; or directly by the convolution (or depthwise convolution) before it, if nothing else reads its result. This one
  then uses the joint range as its output range. A result of max pooling or another layer can only be used directly if its range is the joint range.
* The layer that writes a slice has its usual output block, but [8] = ox*yt*DJ and [9] = ox*DJ (instead of O or D), and its address is
  (groups before it)*ox*32 bytes higher. [6], [7], [12], [18] do not change.
* All slices must have the same ox.
* If the concat is the last operation, one more copy layer moves the joint tensor to the network output. The output is always written by one layer.
* **Channels that do not fill a group.** If an input other than the last has d mod 32 != 0, its slice still starts at a whole group, so the joint tensor has gaps. A
  1x1 convolution closes them: 32*DJ input channels, sum(d) outputs, weights 1 for (place of the channel in the joint tensor -> its new number) and 0 else, with weight range (0,255), so scale 1 and zero
  point 0, bias 0, input and output range = joint range. Its result is the result of the concat (also as network output, without another copy).

## Few channels (33 + 22 instructions)

An optional form for a convolution whose input has 1 to 15 channels, such as an image with three. It is
**two layers** in the file. Layer S computes from planes and stores 16 bit results in the intermediate buffer.
Layer P makes 8 bit from them and stores the usual layout. All 582 samples of this form match.

d = input channels (not rounded), O = up(o,32), G = 2*O (groups of 16 outputs), K = kh*kw.

**Input in memory**: `[d planes][h rows][wm slots]`, one byte for each value, 32 columns in a slot. There are two ways:

* *Padding in memory* (simplest, most samples): each row is `left` bytes zi, the w values, then zi up to wm slots.
  wm = up((ox-1)*sw + kw, 32), and if xt is not a multiple of 32 also not less than up(w,32). **wm can be smaller than the image**
  ("valid" or a stride drops columns): then the last columns of the image are not in memory. Example: w = 65, 2x2, stride 2,
  "valid", ox = 32 gives wm = 2 (64 columns). If xt is not a multiple of 32, unused columns stay: w = 33 with ox = 16 gives wm = 2, not 1.
* *Padding made by the input unit*: each row is the w values, then filled up. wm = up(w,32). The stock compiler uses it only when
  nx = 1 and ox = ow. F = columns that the unit adds on the left: 0, 2, 4, 5 or 6 columns are possible. F >= left, and
  F - left is a multiple of sw. Seen: F = left for left = 0, 2, 4, 5; left = 1: F = 5 (sw = 1, 2) or 4 (sw = 3);
  left = 3: F = 4, 5, 6 for sw = 1, 2, 3. sw = 4 was not seen with it.

The missing rows at the top and bottom are never in memory, with one exception: if top > yt*sh, they are there (as zi), and
then h = h + top + bottom and top = 0 in all formulas below.

**Padding below two parts.** With small yt the part before the last one can also reach behind the image: (ny-2)*yt*sh - top + Y > h. The stock compiler makes this in 8 of 542 samples
with several parts in y, by 1 or 2 rows (148x158x4, 5x5, yt = 3: the last part starts at row 145 and has 4 rows of padding, the one before starts at 142 and ends one row behind the image). **No word of the block, the code or the commands
is different for this**: [26] holds the bottom padding of the last part only, and with the rules below all 8 match byte for byte. The block has the size of the image in [13], [14] (h*wm*d) and [15] (h*wm), so
the input unit could cut the part off there, but whether it does that, repeats the zero point, or reads the row behind the image, is unknown. To be safe choose yt so that
(ny-2)*yt*sh - top + Y <= h (a yt always exists: ny = 1, or a larger yt with more parts in x), or put the rows into memory as in the exception above. The normal form (A, B) never does it.

**Parts**: nx parts in x, xt = columns of one part, ox = nx*xt >= ow. If nx > 1, xt = 32 or 64 in all samples; also for nx = 1 the stock
compiler often takes ox = 32 or 64. Extra columns come from padding. yt rows in one part, ny = up(oh,yt), Y = (yt-1)*sh + kh.

```
xs   = up(xt,32)
part = up((xt-1)*sw + kw, 32)  slots of a row in one part; wm if the unit makes the padding or nx = 1
f    = 2*part                  2*(part+1) if the unit makes the padding
size = f*Y*d                   nin*size <= 2048,  nin = 1 to 8
nout = 1 to 4, nout*yt*xs <= 30 (largest value seen)
2*K*d*O <= 1024 (largest value seen: 980)
```

### Layer S

```
L(0,0, xs,G,nx,ny,2;        ctl=80000000, s0=2*sw, p0=hl(size,0), p1=(size*nx mod 2048)<<4)
L(0,1, kw,kh,d,yt,9;        tot=K*d*yt*xs*G-1, ctl=c0800000|(nin-1)<<24, s1=4, p0=hl(f*Y,f), p1=f*sh<<4, p2=80)
L(1,0, xs,G,nx,ny,2;        s1=1, p0=hl(0,K*d))
L(1,1, kw,kh,d,yt,9;        s0=1, s1=1, p0=hl(K,kw))
L(2,0, ny,1,1,1,2;          tag=t)
L(2,1, yt,xs,G,nx,9;        tag=t, p0=hl(2,0))
L(3,0, yt,xs,nout,up(G*nx*ny,nout),24;   tot=yt*xs-1, ctl=40000000|(nout-1)<<24, s0=32*xs, p0=hl(32*yt*xs,32), p2=80)
7a1 ffffff80 1074ff+((sw-1)<<8)   24000000
7a1 ffffff80 14ff                 25000000
a8021 fff57f80 d4ff               26000000
a8021 fff57f80 14618ff            27000008
a8061 fff57f80 c610ff             27040008
150021 ffeaff80 1f080ff           28000000
11000000 70000|e1<<10|e2<<5 0     28200000
5400 ffffabfe 4003                29000000
150061 ffeaff80 ff                2a000000
(-zi&ffff)<<16|111, z16<<18 | ((-2*zw)&3ffff) | (1 if zi > 0), 80000 | m<<3 | (z16&ffff)>>14, 2b000000
ffffffff 0 0                      2b080000
d 0 0                             40000000
```

size*nx is taken modulo 2048 (the ring): seen up to size*nx = 9984, for images up to 500 columns.

t = 8*yt*nout*xs. If the unit makes the padding, add (F-left)<<8 to the first word of L(0,0) and to the first word of L(0,1).

The 16 bit results have s16 = f32(f32(f32(out max) - f32(out min)) / 65535) and z16 = rnd(f32(-f32(out min) / s16)). e1, e2, m come from
"Quantisation" with so = s16 (V does not change).

Input block, 32 words, channel 1: [0] = 0x80, [2] = 0x886c1, [4] = address, [7] = 0xffffffff, [9] = [10] = step, [11] = yt*sh*wm,
[12] = (yt*sh-top)*wm, [13] = [14] = h*wm*d, [15] = h*wm, [16] = pair(part-1), [17] = wm, [18] = nx-1, [19] = pair(Y-1), [20] = ny-1,
[21] = pair(d-1), [24] = F, [25] = code of F, [26] = top<<6 | bottom, [29] = (size-1)<<16 | (nin-1), [31] = (zi | zi<<8) & 0xffff.

* step = xs*sw if xt is a multiple of 32, else wm. bottom = max((ny*yt-1)*sh + kh - top - h, 0).
* Code of F: 0x308 for 0, 0x10f for 2, 0x10e for 4, 0x209 for 5, 0x10d for 6. [24] and [25] are 0 if the padding is in memory or if there
  is none on both sides. F = 0 with its code was seen once, with padding on the right only.

Weights, channel 2: like "Weights and bias" with kind 0x88401, n = K*d*O, 1 buffer. Bias, channel 0: kind 0x38401, [9] = [10] = 0,
[16] = pair(4*O-1), [28] = t*128.

Output block, 22 words, channel 5: [0] = 0x58, [2] = 0x38609, [4] = address, [5] = 0xffffffff, [6] = 1, [7] = 64*xs*O, [8] = ox*G*yt, [9] = ox*G,
[11] = G, [12] = G-1, [13] = pair(32*xs-1), [14] = nx-1, [15] = pair(yt-1), [16] = ny-1, [17] = pair(32*xs*yt-1), [19] = nout-1.

Commands: `480 80409 B(1) B(2) B(0) B(5) 70409 C 10404 20408 100404 408 40404 10408 50408 402 80404 800404 20404`.

Constants: bias as usual. Weights `[G][d][kh][kw][16 output channels]`, one byte each, missing outputs zw: 32*K*d*O bytes.

Tensor between the layers: ny*yt*ox*G slots, a row is ox*G slots, a point G slots (guess of the order: `[y][x][O][32 channels]`, 16 bit).

**If xt is not a multiple of 32**, the output block describes 32*xs columns, but a row has only ox. The stock compiler then makes the
intermediate buffer larger: ny*yt*ox*G + yt*32*xs*nx*G slots, that is the tensor and one whole output part more. This was so in all 249 samples of
one convolution (all have nx = 1); with xt a multiple of 32 it is the tensor alone. So the compiler expects writes after the end (each row runs into the
next one, which is written later; the last row runs over the end by at most (32*xs-xt)*G slots). Whether the hardware really writes there, no sample can show. Reserve the same
room, and do not put a tensor there that is still needed. Or take xt = 32: then there is no such question.

### Layer P

It is like max pooling with a 1x1 window on 16 bit values. Here **ow is the width of the result in memory** ("Extra columns" in
"Chains and branches"), oc the needed columns (oc = ow without extra columns; ow can be 1 more than ox). yt = rows of one part (its own choice, 2*ow*yt <= 1024),
ny = up(oh,yt), y2 = ny*yt, part = 2*ow*yt, nin = min(16, 2048/part), nout = min(16, 1024/(ow*yt)).

```
L(0,0, y2,1,O,1,2;        ctl=80040000, s0=2*ow, p0=hl(2*ow*y2 mod 2048, 2*ow*y2 mod 2048))
L(0,1, 1,1,2,ow,9;        tot=part-1, ctl=c0800000|(nin-1)<<24, s0=2, p0=hl(1,2*ow), p1=2<<4, p2=80)
L(3,0, O,1,1,1,2;         s0=R(ow*y2), s1=1)
L(3,1, 2,ow,y2,1,25;      tot=part-1, ctl=40100000|(nout-1)<<24, s1=33, p0=hl(ow,1), p1=R(ow*y2)<<4, p2=80)
7a1 ffffff80 1014ff         24000000
28021 fffd7f80 10c420ff     27000008
28061 fffd7f80 104420ff     27040008
50021 fffaff80 80ff         28000000
SHIFT(e1)                   28200000
1400 ffffebfe 4013          29000000
50061 fffaff80 ff           2a000000
(-z16&ffff)<<16|1001, zo<<18 | (1 if z16 > 0), 80000|m<<3, 2b000000
1 0 0                       2b080000
d 0 0                       40000000
```

If oh = 1, tot of L(0,1) is 2*part-1 and `again` with c = part (see "Depthwise convolution"). e1, e2, m come from "Quantisation" with s16
in the place of si and 1 in the place of sw. s0 = 0 and s1 = 33 in L(3,1) are not a mistake.

Input block, channel 1. Kind 0x813a601 with 35 words if O = 1, kind 0x3a601 with 32 words if O > 1. [0] = size in bytes, [4] = address,
[7] = 0xffffffff, [15] = ox*G, [16] = pair(1), [17] = G, [18] = O-1, [19] = pair(ow-1), [21] = pair(yt-1), [22] = ny-1, [26] = (y2-oh)<<12 | (ow-oc),
[29] = nin-1. If ny > 1: [13] = [14] = yt*ox*G. If O > 1: [9] = [10] = 2. If O = 1: [32] = [33] = 2*ox, [34] = pair(2*ow-1). If O = 1 and ow > oc,
two words more: [35] = 0, [36] = pair(2*(ow-oc)-1).

Output block and commands: those of max pooling with nx = 1 and D = O. Parts in x are possible (1 sample): this layer is the
1x1 case of "Max pooling of 16 bit values".

## 16 bit values between two operations

When a depthwise convolution or a max pooling follows a convolution in the form for few channels, the stock compiler leaves layer P out. The next
operation reads the 16 bit values itself. **This is optional**: writing layer P always is correct. All 84 fresh samples match.
s16, z16, G = 2*O and ox are those of layer S. D = O.

Both operations are the 8 bit ones with these changes. A column has two slots, so all addresses of the input double.
Y, my, ny, again, late, rows, y2 as there, but the test for the ring is 2*Y*W <= 1024. P = 2*my*Y*W. nin = min(16, 2048/(2*Y*W)).

**Input block**, channel 1. 35 words if D = 1 (37 if left or right is not 0), 32 words if D > 1. [0] = size in bytes, [2] = kind, [4] = address, [7] = 0xffffffff, [15] = row = ox*G,
[16] = pair(1), [17] = G, [18] = D-1, [19] = pair(W-1), [21] = pair(Y-1), [26] = right | left<<6 | bottom<<12 | top<<20, [29] = nin-1,
[31] = z16 & 0xffff for depthwise, 0 for max pooling.

* nx > 1: [11] = xt*sw*G, [12] = (xt*sw - left)*G, [20] = nx-1.
* my > 1: [13] = Y*row, [14] = (Y-top)*row, [22] = my-1.
* D > 1: [9] = [10] = 2. D = 1: [32] = [33] = row, [34] = pair(2*W-1), and in the long form [35] = pair(max(2*left-1,0)), [36] = pair(max(2*right-1,0)).
* Kind: max pooling 0x813a601 (D = 1) or 0x3a601 (D > 1); depthwise 0x813a641 or 0x3a641.

### Max pooling of 16 bit values (22 instructions)

nout = min(16, 1024/(ow*yt)). The result has 8 bits and the output range of layer S. e1, e2, m from "Quantisation" with s16 in the place of
si, 1 in the place of sw. Output block and commands of max pooling.

```
L(0,0, y2,nx,D,1,2;       ctl=80040000, s0=2*sh*W, p0=hl(P*nx mod 2048, P mod 2048))
L(0,1, kw,kh,2,ow,9;      tot=2*ow*K*rows-1, ctl=c0800000|(nin-1)<<24, s0=2, p0=hl(1,2*W), p1=2*sw<<4, p2=80)    again: c = 2*ow*yt*K
L(3,0, D,1,1,1,2;         s0=R(ow*y2*nx), s1=1)
L(3,1, 2,ow,y2,nx,25;     tot=2*ow*yt-1, ctl=40100000|(nout-1)<<24, s1=33, p0=hl(ow,1), p1=R(ow*y2)<<4, p2=80)
then the fixed instructions of layer P
```

### Depthwise convolution of 16 bit values (33 instructions)

e = 2 if ow is even and sw = 1, else 1; X = ow/e. nw = min(8, 1024/(2*K)). nout as for 8 bits. The weights, the bias, the output block and the commands are those of
the 8 bit form, but the kind of the weight block is 0x8a601 for both e. Quantisation with si = s16, zi = z16.

```
L(0,0, y2,nx,D,1,2;      ctl=80040000, s0=2*sh*W, p0=hl(P*nx mod 2048, P mod 2048))
L(0,1, kw,kh,1,X,9;      tot=X*K*rows-1, ctl=c0800000|(nin-1)<<24, s0=2, p0=hl(2,2*W), p1=2*e*sw<<4, p2=80)    again: c = X*K*yt
L(1,0, y2,nx,D,1,2;      p0=2*K<<20)
L(1,1, kw,kh,1,X,9;      tot=X*y2*K*nx-1, ctl=40400000|(nw-1)<<24, s0=2, p0=hl(2,2*kw), p2=80)
L(2,0), L(3,0), L(3,1) and the fixed instructions of the 8 bit form
```

For e = 2 the fixed instructions are those of the 8 bit form. For e = 1 some differ: 1054ff instead of 1064ff (both), 94618ff instead of
d4618ff, 8c610ff instead of cc610ff, and SHIFT(e1 + 4) instead of SHIFT(e1 + 5).

## A16W8 graphs (Wave 6)

See the ISA sweep §§2.1, 2.2, 2.4 and 2.6. A point of a depth group uses two 32-byte slots in [y][group][x][32 little-endian u16]. Input and output row lengths and horizontal steps count slots. The checker distinguishes joint Add/Sub reads from direct Mul reads even though both use kind 0x38601. It verifies both operands, padded whole chunks, two-slot input windows and output tile extents. A 16-bit Copy writes both halves consecutively. The older few16 path packs back to 8 bits.

In schedule A each physical group supplies two consecutive 16-lane input lines. A spatial step advances two slots, a depth half-step advances one. Weights store 16 bytes per output lane in each half-group. The unpacking DMA reads half the SRAM byte count. Spatial tiles spanning multiple points and multiple depth groups are refused. Depthwise writes two slots per group and reserves 4*D bias slots. Add/Sub skips byte unpacking, so a part of a slots consumes a input SRAM slots per operand. The output stride is in 32-byte slots.

The LUT input is signed Q22. Take the upper 16 bits of its within-segment fraction as t, then square = (t*t)>>16, q = c2 + ((c3*t)>>16). The parallel products give p = 2*c0 + ((c1*t)>>13) + ((q*square)>>13). Shift p right by 3 and add 32768 for uint16. For uint8 add 1024 before shifting by 11 and adding 128. Clamp to the output domain. Tanh and GELU each matched all 65,536 input codes on the tablet. Native `PRelu_V2` remains disabled. ISA sweep §2.5 omits the full loop descriptors for units 0, 2 and 3 and does not specify the general scaling rule for the positive branch.

### Recurrent Transformer on TB371FC

| Blocks | Activation | File hash | First-step cosine | Max abs error | Bytes checked over 20 steps | ms/step | tokens/s |
|---:|---|---|---:|---:|---:|---:|---:|
| 1 | A8W8 | `d2b0d89ff7f8e34d` | 0.999902308 | 0.022271752 | 1,920 | 1.290352 | 774.982 |
| 1 | A16W8 | `3f02402f45d59560` | 1.000000000 | 0.000093699 | 3,840 | 1.981525 | 504.662 |
| 2 | A8W8 | `f469dae5dba70f51` | 0.999894679 | 0.022452176 | 3,200 | 2.239510 | 446.526 |
| 2 | A16W8 | `5c66708a0a7de948` | 0.999999881 | 0.000120461 | 6,400 | 2.612186 | 382.821 |

Each step runs one file (31 or 56 NPU layers). Latency includes NHWC packing, submission, wait, readback and state transfer. It excludes compilation, loading, output poisoning and reference evaluation. The host feeds the 32-channel result back as the next embedding and replaces each block's cached K and V. All bytes including the cache matched the software NPU reference. Accuracy compares the first output embedding against independent FP32 arithmetic with the same deterministic projections. The cosine rounds to nine decimal places. This measures a two-token sliding window with synthetic embeddings and no vocabulary projection or sampling.

## Chains and branches

Put the code, the blocks and the commands of the layers one after the other as described for the
chunk. Block offsets count from the first block of the file. Layers do not change in any other way,
with two rules:

* The output range of a layer is the input range of the next. Max pooling and average pooling pass their range on.
* The output block of a layer and the input block of the next get addresses in one **intermediate
  buffer**. It gets its own relocation record with the offsets as values. The stock compiler starts
  each tensor at a multiple of 1024 and uses a place again when its tensor is no longer needed.
  Separate places are always possible.

**Branches.** A tensor can be read by several layers; nothing changes for them. The layers stand in an order in which each tensor is written before it
is read. All tensors between layers are in the one intermediate buffer, also the joint tensors of add and concat (one place for both
inputs). The stock compiler puts a copy layer directly before the operation that needs it. Networks with residual blocks and with branches of 1x1, 3x3 and
pooling followed by concat were tested, up to 10 layers in the file, all with one network input. Networks without branches were tested up to 70 layers. Several network inputs were tested with a single add or concat.

**Extra columns.** The stock compiler often makes an odd width even: the layer computes one more column than
needed. Then use the larger ow in all formulas of this layer, so W and the padding on the right
grow. The next layer uses this width as w **in the blocks** (its width in memory), but the
real width to compute its padding. This is not necessary.

## Writing a compiler: suggested order

1. Schedule A, one part, g = nt = 1, inside the simplest class. Then C. Then g = 2 for D = 2.
2. Max pooling and depthwise, one part. Then chains.
3. nt > 1, schedule B with q = r = 1, several parts in y.
4. Parts in x (nx > 1). Schedule D for 1x1 with many outputs.
5. Copy, average pooling without padding, add, concat. Then average pooling with padding.
6. "Few channels" is optional, and 16 bit values between layers are a later improvement of it. For 3 channels the normal form loads 32 bytes for each point, this form 3.
7. Compare every step with `ntcheck.py` or with `ntformat.py` before anything goes to the NPU.

Send only checked files to the NPU: a wrong address in a block can write to a wrong place.

## Not covered

Several of these operations are now lowered natively by later waves of `npuc`; see `docs/npu-isa-sweep.md` §2.1–§2.5 and `npu/compiler/README.md` for current coverage (the list below reflects the original sample-derived page).

* All other operations: resize, multiply, activation functions, concat in another direction.
* Average pooling with padding and very large windows: 7x15, 15x15 and 31x3. The least common multiple of the counts is above 2^27 there,
  and the stock compiler writes the factor m = 0, which looks like an overflow of its own. With up to 6.35 million (9x9) all samples match.
* Add of tensors with different ranges of channels or sizes (broadcast), and an add without a range of the result.
* Average pooling with padding that reads the 16 bit values of "Few channels" directly (3 samples of the long networks). Write layer P first; that is always correct.
* Mirrored padding, native dilation/groups/depth-multiplier/per-channel-scale instructions (all lowered in software by `npuc` onto documented primitives, see `npu/compiler/README.md`), batches, compressed weights.
