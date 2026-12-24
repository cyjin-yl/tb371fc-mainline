# Network format of the NPU230 (SM8250)

This page describes the file that the NPU firmware loads as a network, and the buffer with the
constants that goes with it. It is enough to write a compiler for convolution, 1x1 convolution,
depthwise convolution, max pooling and chains of these, for images up to 224 columns and from 1 channel up.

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

The constants were exact in every one of these samples. Round 3 made 328 networks: 298 are covered
and 30 used forms that were not described then.

Rounds 4 and 5 tested parts next to each other in x. The rules came from 127 samples of the earlier sweeps. In
round 4, 67 of the 115 networks have such parts, in round 5 79 of 142. The one mistake of round 4 was in a depthwise
layer: two columns at once do not fit large windows.

Rounds 6 to 8 tested the form for few channels and schedule D. The mistakes of round 6: the padding on the left for a
large kernel with a stride, and more padding rows than one part has. After round 6, 96 samples were made only to find the rule
for the padding on the left; they are not in the table. The mistakes of round 7: extra columns between the layers (11 chains),
and schedule D with nout = 2 (1 chain). Round 8 came after the last fix. Not covered, and not counted in the table: 12 networks
of round 6, 4 chains of round 7 and 14 of round 8, all because the stock compiler passes 16 bit values to the next operation.

With all fixes the encoder gives every covered sample exactly: 2334 old ones and 1006 new ones.

What this test does **not** show:

* The checker reads the free decisions of the compiler from the sample: schedule, number of parts,
  number of buffers, extra columns, order of the relocation records, place of the tensors between
  layers. The rule by which the stock compiler decides is not known, and a compiler does not need it.
  With its own decisions the encoder gives the same file for about half of the samples.
* A file with other decisions uses the same formulas, but no sample proves that one file.
* Nothing made by `ntformat.py` has run on the NPU yet. Ten networks of `npuc`, which are equal to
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
left and right. H = (oh-1)*sh + kh and W = (ow-1)*sw + kw are the size of the **window**: all rows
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
* If ox > ow, the next layer sees a tensor that is ox wide in memory, see "Chains", "Extra columns".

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
0x40                chunk (one, multiple of 32 bytes): section list, code, transfer blocks, commands
0x40 + chunk size   relocation table (multiple of 32 bytes)
```

### Header

| Offset | Value |
|---|---|
| 0x00 | 0x72417453 |
| 0x04 | 0x40 |
| 0x08 | 0x00020001 |
| 0x0c | 0x40 + chunk size + 130 * records + table size |
| 0x10 | 1 |
| 0x14, 0x18 | chunk size, twice |
| 0x1c | 0x40 + chunk size + table size = size of the file. The buffer after it holds leftovers |
| 0x20 | number of relocation records |
| 0x24 | 130 * records |
| 0x28 | 0x40 + chunk size = offset of the relocation table |
| 0x2c | number of relocation records |
| 0x30 | size of the relocation table with padding |
| 0x34 to 0x3c | 0 |

### Relocation table

One record for each buffer: input, output, tensors between layers, constants. The input is first.
The order of the others varies. Records follow each other without a gap (so they are not aligned),
then zeros up to a multiple of 32.

| Offset | Size | Value |
|---|---|---|
| 0 | 2 | size of the record: 10 + 18 * n |
| 2 | 2 | index of the record |
| 4 | 4 | 0 |
| 8 | 2 | n |
| 10 + 18*i | 4 | 1 (chunk number) |
| +4 | 2 | 4 (bytes) |
| +6 | 2 | 32 (bits) |
| +8 | 2 | 0 (shift) |
| +10 | 4 | place of the address word, relative to the chunk |
| +14 | 4 | value to add to the address of the buffer |

The compiler applies the records of the constants and of the tensors between layers itself: the
loaded file has buffer address + value in these words. Input and output words stay 0 and are set by
the driver. Whether the firmware reads this table is unknown.

### Loading and running

Seen in every sample (`ntcheck.py` checks it):

* Flags 0x2c, priority 0, performance level 0. The flags matter: with 0 the firmware loads the network
  but refuses to run it. Our driver sends them. First block size = 0x40 + chunk size. Number of
  layers = number of layers in the file.
* The network buffer is a whole number of 4096 byte pages, twice the load size. The second half
  often is a copy of the first.
* Load patches: one for the input word and one for the output word: chunk 1, 4 bytes, 32 bits, shift
  0, place relative to the chunk, value = a free number for the tensor (stock: input 1; output 2 for
  one pooling layer, 4 for one convolution, more in chains). The last patch has chunk = load size,
  value = device address of the network + load size, and 0 in all other fields.
* Running: pairs (tensor number, device address).

## Chunk

Offsets relative to the start of the chunk. A file with L layers has all parts of a kind together:
code of layer 1, code of layer 2, ..., then all transfer blocks, then all command lists.

| u32 | Value |
|---|---|
| 0 | 1 |
| 1 | 0 |
| 2 | 0x30000 (3 sections) |
| 3, 4 | L << 16 \| 3, 0x40 = offset of the code |
| 5, 6 | (number of blocks) << 16 \| 2, offset of the blocks = 0x40 + size of all code |
| 7, 8 | (number of commands) << 16 \| 1, offset of the commands = end of the blocks, up to 32 |
| 9 to 15 | 0 |

The chunk ends with zeros up to a multiple of 32.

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
* zero point = rnd(f32(-min / scale)). It can be outside 0 to 255 when the range does not include 0.

With input scale si, weight scale sw, output scale so (index i, w, o for the zero points zi, zw, zo):

* V = max(|out min|, |out max|) / (si*sw). e1 = smallest e with floor(V / 2^e) <= 32767.
* M = si*sw/so. Start with e2 = 15 and lower it while M * 2^(e1+e2) >= 32767.5.
* m = rnd(M * 2^(e1+e2)). While m is even and e2 > 0: m = m/2, e2 = e2-1.

So the output is about (sum >> e1) * m >> e2, plus zo. In the instructions:

* `SHIFT(x)` = `51000000, 0x70000 | x<<10 | e2<<5, 0`
* `QUANT(k)` = `(-zi & 0xffff)<<16 | k, zo<<18 | ((-2*zw) & 0x3ffff) | (1 if zi > 0), 0x80000 | m<<3, 2b000000`

Max pooling keeps the range: `QUANT` is `(-z & 0xffff)<<16 | 0x1001, z<<18 | (1 if z > 0), 80010, 2b000000`.

## Constants

One buffer for the file. For each layer with weights: bias, then weights. Each layer starts at a
multiple of 256. The buffer is rounded up to 4096.

**Bias**: one int32 for each output channel, then 0 up to up(O*128, 256) bytes. A bias b as real
number is rnd(b / (si*sw)). The stock compiler takes int32 biases with a range (bmin, bmax) and uses
rnd(value * ((f32(bmax)-f32(bmin)) / 2^32 / (si*sw))).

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
| 31 | (zi \| zi<<8) & 0xffff: byte for the padding. 0 for max pool |
| 32, 33 | w * (depth groups loaded together: D for A and C, q*g for B, 1 for depthwise and max pool) |
| 34 | pair(W - 1) |
| 35, 36 | pair(max(left-1,0)), pair(max(right-1,0)); only in the long form |

Here w is the width of the tensor **in memory** (see "Chains").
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

The first four rows were true in all 1613 convolution layers of the samples, and there are samples at or just below each
of them. So they look like the sizes of the local memories (guess): 1024 slots of input; 2048 slots that weights
use alone in A and C, and share half and half with sums and outputs in B and D; 1024 slots for sums and output in A and C.

| | A | B | C | D |
|---|---|---|---|---|
| input slots of one part, times nin: H*W*D (B: H*W*g*q) | 1024 | 1024 | 1024 | 1024 |
| weight chunk ch, times nw | 2048 | 1024 | 2048 | 1024 |
| sums and output: 5*n*T + 4*O | 1024 | 2048 | - | - |
| output: nout*n*T + O | - | - | 1024 | 2048 |
| largest window width W seen | 179 | 203 | 217 | 161 |
| largest nx seen | 107 | 103 | 22 | 4 |
| largest K seen | 49 | 49 | 1 | 1 |

(5 slots for each point: 4 for the sum of 32 channels with 32 bits, 1 for the output. Also 4 slots of bias for
each group.) Input is 1024/P for each buffer in B and D. Prefer at least 2 buffers of input.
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
level of unit 2. nout = 1 to 4, not more than 1024/(n*T+O).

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
nout = 1 in all samples but one, which has 2.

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

P = my*Y*W*e, y2 = ny*yt, nin = min(16, 2048/(Y*W*e)), nw = min(8, 2048/(K*e)), nout = a divisor
of D*ny*nx with nout*ow*yt <= 1024 (a power of two up to 8 in most samples).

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

Limits seen: Y*W*e = 1017 (limit probably 1024), ow*yt = 495, W = 201, nx = 197, K = 49, D = 8. A depth multiplier is not covered.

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

Limits seen: Y*W = 1024, ow*yt = 504, W = 225, nx = 89, K = 49, D = 8. The rings hold whole images in y, so pooling and depthwise
need parts in x only if a few rows of the full width do not fit.

## Few channels (33 + 22 instructions)

An optional form for a convolution whose input has 1 to 15 channels, such as an image with three. It is
**two layers** in the file. Layer S computes from planes and stores 16 bit results in the intermediate buffer.
Layer P makes 8 bit from them and stores the usual layout. All 582 samples of this form match.

d = input channels (not rounded), O = up(o,32), G = 2*O (groups of 16 outputs), K = kh*kw.

**Input in memory**: `[d planes][h rows][wm slots]`, one byte for each value, 32 columns in a slot. There are two ways:

* *Padding in memory* (simplest, most samples): each row is `left` bytes zi, the w values, then zi up to wm slots.
  wm = up((ox-1)*sw + kw, 32).
* *Padding made by the input unit*: each row is the w values, then filled up. wm = up(w,32). The stock compiler uses it only when
  nx = 1 and ox = ow. F = columns that the unit adds on the left: 0, 2, 4, 5 or 6 columns are possible. F >= left, and
  F - left is a multiple of sw. Seen: F = left for left = 0, 2, 4, 5; left = 1: F = 5 (sw = 1, 2) or 4 (sw = 3);
  left = 3: F = 4, 5, 6 for sw = 1, 2, 3. sw = 4 was not seen with it.

The missing rows at the top and bottom are never in memory, with one exception: if top > yt*sh, they are there (as zi), and
then h = h + top + bottom and top = 0 in all formulas below.

**Parts**: nx parts in x, xt = columns of one part, ox = nx*xt >= ow. If nx > 1, xt = 32 in all samples; also for nx = 1 the stock
compiler often takes ox = 32 or 64. Extra columns come from padding. yt rows in one part, ny = up(oh,yt), Y = (yt-1)*sh + kh.

```
xs   = up(xt,32)
part = up((xt-1)*sw + kw, 32)  slots of a row in one part; wm if the unit makes the padding
f    = 2*part                  2*(part+1) if the unit makes the padding
size = f*Y*d                   nin*size <= 2048,  nin = 1 to 8
nout = 1 to 4, nout*yt*xs <= 30 (largest value seen)
2*K*d*O <= 1024 (largest value seen: 980)
```

### Layer S

```
L(0,0, xs,G,nx,ny,2;        ctl=80000000, s0=2*sw, p0=hl(size,0), p1=size*nx<<4)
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

### Layer P

It is like max pooling with a 1x1 window on 16 bit values. Here **ow is the width of the result in memory** ("Extra columns" in
"Chains"), oc the needed columns (oc = ow without extra columns; ow can be 1 more than ox). yt = rows of one part (its own choice, 2*ow*yt <= 1024),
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

Output block and commands: those of max pooling with nx = 1 and D = O.

## Chains

Put the code, the blocks and the commands of the layers one after the other as described for the
chunk. Block offsets count from the first block of the file. Layers do not change in any other way,
with two rules:

* The output range of a layer is the input range of the next. Max pooling passes its range on.
* The output block of a layer and the input block of the next get addresses in one **intermediate
  buffer**. It gets its own relocation record with the offsets as values. The stock compiler starts
  each tensor at a multiple of 1024 and uses a place again when its tensor is no longer needed.
  Separate places are always possible.

**Extra columns.** The stock compiler often makes an odd width even: the layer computes one more column than
needed. Then use the larger ow in all formulas of this layer, so W and the padding on the right
grow. The next layer uses this width as w **in the blocks** (its width in memory), but the
real width to compute its padding. This is not necessary.

## Writing a compiler: suggested order

1. Schedule A, one part, g = nt = 1, inside the simplest class. Then C. Then g = 2 for D = 2.
2. Max pooling and depthwise, one part. Then chains.
3. nt > 1, schedule B with q = r = 1, several parts in y.
4. Parts in x (nx > 1). Schedule D for 1x1 with many outputs.
5. "Few channels" is optional. For 3 channels the normal form loads 32 bytes for each point, this form 3.
6. Compare every step with `ntcheck.py` or with `ntformat.py` before anything goes to the NPU.

Send only checked files to the NPU: a wrong address in a block can write to a wrong place.

## Not covered

* 16 bit values between two operations. The stock compiler leaves out the second layer of "Few channels" when a depthwise
  convolution or some max poolings follow; these then read the 16 bit values themselves. A compiler can always write
  the second layer.
* The second layer of "Few channels" with parts in x (1 sample has it).
* Average pooling, add, concat and all other operations.
* Mirrored padding, dilation, groups, depth multiplier, batches, 16 bit values, compressed weights.
