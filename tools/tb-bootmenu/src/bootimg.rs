// SPDX-License-Identifier: AGPL-3.0-only
//! Android boot images (`boot.img`, `recovery.img`, header v0 to v4) and the
//! arm64 kernels inside them, so any recovery image dropped on the card can be
//! started with kexec, the way Ventoy starts any ISO.
//!
//! Layout (AOSP `bootimg.h`): v0 to v2 have a page-sized header, then kernel,
//! ramdisk, second stage, (v1+) recovery DTBO, (v2) DTB, each padded to a
//! page. v3 and v4 use 4 KiB pages and carry only kernel and ramdisk; their
//! device tree lives in `vendor_boot`, so they need an entry's `devicetree`
//! or the running tree.
//!
//! Kernels come as a raw `Image`, `Image.gz` or `Image.lz4` (legacy frame),
//! optionally followed by concatenated DTBs (`Image.gz-dtb`, as Qualcomm
//! downstream kernels ship). `unpack_kernel` returns the raw Image and the DTBs.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use super::{bad, fdt};

pub const MAGIC: &[u8; 8] = b"ANDROID!";

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn cstr(b: &[u8]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..n]).into_owned()
}

fn up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

/// What the header says, without reading the payload.
pub struct Header {
    pub version: u32,
    page: u64,
    kernel: u32,
    ramdisk: u32,
    second: u32,
    dtbo: u32,
    dtb: u32,
    pub cmdline: String,
    /// "Android 11 · 2023-05", when the header records it.
    pub os: Option<String>,
}

fn os_version(v: u32) -> Option<String> {
    if v == 0 {
        return None;
    }
    let (a, b) = (v >> 25, (v >> 18) & 0x7f);
    let (y, m) = (((v >> 4) & 0x7f) + 2000, v & 0xf);
    let ver = if b == 0 { format!("{a}") } else { format!("{a}.{b}") };
    Some(if m == 0 { format!("Android {ver}") } else { format!("Android {ver} · {y}-{m:02}") })
}

pub fn header(path: &Path) -> io::Result<Header> {
    let mut h = vec![0u8; 1664];
    let mut f = File::open(path)?;
    f.read_exact(&mut h)?;
    if &h[..8] != MAGIC {
        return Err(bad("not an Android boot image"));
    }
    let version = le32(&h, 40);
    Ok(if version >= 3 {
        Header {
            version,
            page: 4096,
            kernel: le32(&h, 8),
            ramdisk: le32(&h, 12),
            second: 0,
            dtbo: 0,
            dtb: 0,
            cmdline: cstr(&h[44..44 + 1536]),
            os: os_version(le32(&h, 16)),
        }
    } else {
        let page = le32(&h, 36) as u64;
        if !page.is_power_of_two() || !(2048..=65536).contains(&page) {
            return Err(bad("boot image page size"));
        }
        Header {
            version,
            page,
            kernel: le32(&h, 8),
            ramdisk: le32(&h, 16),
            second: le32(&h, 24),
            dtbo: if version >= 1 { le32(&h, 1632) } else { 0 },
            dtb: if version >= 2 { le32(&h, 1648) } else { 0 },
            // mkbootimg splits a long command line at 512 bytes, without a space
            cmdline: cstr(&h[64..576]) + &cstr(&h[608..1632]),
            os: os_version(le32(&h, 44)),
        }
    })
}

pub struct BootImg {
    pub header: Header,
    pub kernel: Vec<u8>,
    pub ramdisk: Vec<u8>,
    /// The v2 DTB section (one or more concatenated DTBs), else empty.
    pub dtb: Vec<u8>,
}

/// Reads the sections the header names; padding and signatures after them are never read.
pub fn read(path: &Path) -> io::Result<BootImg> {
    let header = header(path)?;
    let mut f = File::open(path)?;
    let p = header.page;
    let mut at = p;
    let mut section = |len: u32| -> io::Result<Vec<u8>> {
        let mut v = vec![0u8; len as usize];
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut v)?;
        at += up(len as u64, p);
        Ok(v)
    };
    let kernel = section(header.kernel)?;
    let ramdisk = section(header.ramdisk)?;
    let (second, dtbo) = (header.second, header.dtbo);
    section(second)?;
    section(dtbo)?;
    let dtb = section(header.dtb)?;
    Ok(BootImg { header, kernel, ramdisk, dtb })
}

/// Splits concatenated DTBs; None unless the chain ends exactly at the end.
pub fn split_dtbs(b: &[u8]) -> Option<Vec<&[u8]>> {
    let mut v = Vec::new();
    let mut o = 0;
    while o < b.len() {
        let rest = &b[o..];
        if rest.len() < 40 || rest[..4] != [0xd0, 0x0d, 0xfe, 0xed] {
            return None;
        }
        let n = u32::from_be_bytes(rest[4..8].try_into().unwrap()) as usize;
        if n < 40 || n > rest.len() {
            return None;
        }
        v.push(&rest[..n]);
        o += n;
    }
    Some(v)
}

fn gunzip(b: &[u8]) -> io::Result<(Vec<u8>, usize)> {
    use miniz_oxide::inflate::TINFLStatus;
    use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};
    // RFC 1952 header: fixed 10 bytes, then optional fields
    if b.len() < 18 || b[2] != 8 {
        return Err(bad("gzip header"));
    }
    let flg = b[3];
    let mut o = 10;
    if flg & 4 != 0 {
        o += 2 + u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    }
    for bit in [8, 16] {
        if flg & bit != 0 {
            o += b.get(o..).and_then(|s| s.iter().position(|&c| c == 0)).ok_or_else(|| bad("gzip header"))? + 1;
        }
    }
    if flg & 2 != 0 {
        o += 2;
    }
    let mut d = DecompressorOxide::new();
    let mut out = vec![0u8; (b.len() * 3).max(1 << 20)];
    let (mut inp, mut outp) = (o, 0);
    loop {
        let (st, ni, no) = decompress(
            &mut d,
            b.get(inp..).ok_or_else(|| bad("gzip truncated"))?,
            &mut out,
            outp,
            inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
        );
        inp += ni;
        outp += no;
        match st {
            TINFLStatus::Done => break,
            TINFLStatus::HasMoreOutput => out.resize(out.len() * 2, 0),
            _ => return Err(bad("gzip stream is corrupt")),
        }
    }
    out.truncate(outp);
    Ok((out, inp + 8)) // CRC32 and ISIZE follow the stream
}

/// One LZ4 block (no frame), appended to `out`.
fn lz4_block(mut s: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
    let e = || bad("lz4 block is corrupt");
    let len = |s: &mut &[u8], mut n: usize| -> io::Result<usize> {
        if n == 15 {
            loop {
                let (&c, r) = s.split_first().ok_or_else(e)?;
                *s = r;
                n += c as usize;
                if c != 255 {
                    break;
                }
            }
        }
        Ok(n)
    };
    loop {
        let (&tok, r) = s.split_first().ok_or_else(e)?;
        s = r;
        let lit = len(&mut s, (tok >> 4) as usize)?;
        out.extend_from_slice(s.get(..lit).ok_or_else(e)?);
        s = &s[lit..];
        if s.is_empty() {
            return Ok(()); // the last sequence has literals only
        }
        let off = u16::from_le_bytes([s[0], *s.get(1).ok_or_else(e)?]) as usize;
        s = &s[2..];
        let n = len(&mut s, (tok & 15) as usize)? + 4;
        if off == 0 || off > out.len() {
            return Err(e());
        }
        let from = out.len() - off;
        for i in 0..n {
            let c = out[from + i]; // may overlap what this copy writes
            out.push(c);
        }
    }
}

/// The legacy LZ4 frame `lz4 -l` writes (what the kernel's Image.lz4 uses):
/// magic, then blocks of (u32 size, data). Returns the data and the bytes consumed.
fn unlz4_legacy(b: &[u8]) -> io::Result<(Vec<u8>, usize)> {
    let mut out = Vec::with_capacity(b.len() * 3);
    let mut o = 4;
    while b.len() >= o + 4 {
        let n = le32(b, o) as usize;
        if n == 0x184c_2102 {
            o += 4; // a second frame, concatenated
            continue;
        }
        if n > b.len() - o - 4 || b[o..o + 4] == [0xd0, 0x0d, 0xfe, 0xed] {
            break; // appended DTBs (or padding) follow the last block
        }
        lz4_block(&b[o + 4..o + 4 + n], &mut out)?;
        o += 4 + n;
    }
    Ok((out, o))
}

/// The arm64 Image inside `k` and any DTBs appended after it.
pub fn unpack_kernel(k: &[u8]) -> io::Result<(Vec<u8>, Vec<Vec<u8>>)> {
    let (image, tail): (Vec<u8>, &[u8]) = if k.starts_with(&[0x1f, 0x8b]) {
        let (img, used) = gunzip(k)?;
        (img, k.get(used..).unwrap_or(&[]))
    } else if k.starts_with(&[0x02, 0x21, 0x4c, 0x18]) {
        let (img, used) = unlz4_legacy(k)?;
        (img, &k[used..])
    } else {
        // a raw Image-dtb: the DTB chain is the one that ends exactly at the end
        let magic = [0xd0, 0x0d, 0xfe, 0xed];
        let at = (64..k.len().saturating_sub(40)).find(|&i| k[i..i + 4] == magic && split_dtbs(&k[i..]).is_some());
        match at {
            Some(i) => (k[..i].to_vec(), &k[i..]),
            None => (k.to_vec(), &[][..]),
        }
    };
    if image.len() < 64 || &image[56..60] != b"ARM\x64" {
        return Err(bad("kernel is not an arm64 Image (after decompression)"));
    }
    let dtbs = split_dtbs(tail).unwrap_or_default().into_iter().map(<[u8]>::to_vec).collect();
    Ok((image, dtbs))
}

/// Of several DTBs (as the bootloader would see them), the one for this
/// board: the running tree's `qcom,msm-id`, then also `qcom,board-id`; else
/// the first. Downstream images carry one DTB per hardware revision.
pub fn pick_dtb(dtbs: &[Vec<u8>], running: &[u8]) -> Option<usize> {
    let id = |b: &[u8], p: &str| fdt::root_prop(b, p).ok().flatten();
    let (msm, board) = (id(running, "qcom,msm-id"), id(running, "qcom,board-id"));
    // a candidate lists one or more 8-byte tuples; the running tree's first must be among them
    let has = |list: Option<Vec<u8>>, want: &Option<Vec<u8>>| match (list, want) {
        (Some(l), Some(w)) if w.len() >= 8 => l.chunks_exact(8).any(|c| c == &w[..8]),
        _ => false,
    };
    let score = |b: &Vec<u8>| has(id(b, "qcom,msm-id"), &msm) as u8 * 2 + has(id(b, "qcom,board-id"), &board) as u8;
    (0..dtbs.len()).max_by_key(|&i| (score(&dtbs[i]), std::cmp::Reverse(i)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernels_and_headers() {
        // a fake Image with the arm64 magic, then two DTBs
        let mut img = vec![0u8; 4096];
        img[56..60].copy_from_slice(b"ARM\x64");
        let dtb = |tag: u8| {
            let mut d = vec![0u8; 48];
            d[..4].copy_from_slice(&[0xd0, 0x0d, 0xfe, 0xed]);
            d[4..8].copy_from_slice(&48u32.to_be_bytes());
            d[47] = tag;
            d
        };
        let tail = [dtb(1), dtb(2)].concat();

        let raw = [img.clone(), tail.clone()].concat();
        let (k, d) = unpack_kernel(&raw).unwrap();
        assert_eq!((k, d.len(), d[1][47]), (img.clone(), 2, 2));

        // lz4 legacy: one block holding the whole Image as literals
        let mut blk = vec![0xf0];
        blk.extend(std::iter::repeat_n(0xff, (4096 - 15) / 255));
        blk.push(((4096 - 15) % 255) as u8);
        blk.extend_from_slice(&img);
        let lz = [&[0x02, 0x21, 0x4c, 0x18][..], &(blk.len() as u32).to_le_bytes(), &blk, &tail].concat();
        let (k, d) = unpack_kernel(&lz).unwrap();
        assert_eq!((k, d.len()), (img.clone(), 2));

        // v2 boot image header
        let mut h = vec![0u8; 4096 * 3];
        h[..8].copy_from_slice(MAGIC);
        h[8..12].copy_from_slice(&4096u32.to_le_bytes());
        h[36..40].copy_from_slice(&4096u32.to_le_bytes());
        h[40..44].copy_from_slice(&2u32.to_le_bytes());
        h[44..48].copy_from_slice(&((11 << 25) | (23 << 4) | 5u32).to_le_bytes());
        h[64..73].copy_from_slice(b"console=a");
        h[608..611].copy_from_slice(b"bcd");
        h[4096..8192].copy_from_slice(&img);
        let p = std::env::temp_dir().join(format!("tb-bootimg-{}.img", std::process::id()));
        std::fs::write(&p, &h).unwrap();
        let b = read(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!((b.header.cmdline.as_str(), b.header.os.as_deref(), b.kernel.len()), ("console=abcd", Some("Android 11 · 2023-05"), 4096));
    }
}
