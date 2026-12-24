// SPDX-License-Identifier: AGPL-3.0-only
//! Just enough flattened-device-tree handling for kexec: read a property,
//! set the properties of a top-level node (`/chosen`, `/memory`), and list the
//! physical ranges the target tree reserves.

use std::io;

const MAGIC: u32 = 0xd00d_feed;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;

fn be32(b: &[u8], o: usize) -> io::Result<u32> {
    b.get(o..o + 4).map(|s| u32::from_be_bytes(s.try_into().unwrap())).ok_or_else(|| super::bad("fdt truncated"))
}

fn be64(b: &[u8], o: usize) -> io::Result<u64> {
    b.get(o..o + 8).map(|s| u64::from_be_bytes(s.try_into().unwrap())).ok_or_else(|| super::bad("fdt truncated"))
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn cstr(b: &[u8], o: usize) -> io::Result<&[u8]> {
    let s = b.get(o..).ok_or_else(|| super::bad("fdt string"))?;
    let n = s.iter().position(|&c| c == 0).ok_or_else(|| super::bad("fdt string"))?;
    Ok(&s[..n])
}

struct Header {
    off_struct: usize,
    off_strings: usize,
    off_rsv: usize,
    size_strings: usize,
    size_struct: usize,
    boot_cpu: u32,
}

fn header(b: &[u8]) -> io::Result<Header> {
    if be32(b, 0)? != MAGIC {
        return Err(super::bad("not a flattened device tree"));
    }
    if be32(b, 4)? as usize > b.len() {
        return Err(super::bad("fdt totalsize beyond file"));
    }
    Ok(Header {
        off_struct: be32(b, 8)? as usize,
        off_strings: be32(b, 12)? as usize,
        off_rsv: be32(b, 16)? as usize,
        boot_cpu: be32(b, 28)?,
        size_strings: be32(b, 32)? as usize,
        size_struct: be32(b, 36)? as usize,
    })
}

/// One token of the structure block.
enum Tok<'a> {
    Begin(&'a [u8]),
    End,
    Prop(&'a [u8], &'a [u8]),
}

/// Walks the structure block, calling `f(depth, token)`; depth counts the
/// nodes open around the token (the root's own properties are at depth 1).
fn walk<'a>(b: &'a [u8], h: &Header, mut f: impl FnMut(usize, Tok<'a>) -> io::Result<()>) -> io::Result<()> {
    let mut o = h.off_struct;
    let end = h.off_struct + h.size_struct;
    let mut depth = 0usize;
    while o < end {
        let t = be32(b, o)?;
        o += 4;
        match t {
            BEGIN_NODE => {
                let name = cstr(b, o)?;
                o += align4(name.len() + 1);
                f(depth, Tok::Begin(name))?;
                depth += 1;
            }
            END_NODE => {
                f(depth, Tok::End)?;
                depth = depth.checked_sub(1).ok_or_else(|| super::bad("fdt unbalanced"))?;
            }
            PROP => {
                let len = be32(b, o)? as usize;
                let name = cstr(b, h.off_strings + be32(b, o + 4)? as usize)?;
                let data = b.get(o + 8..o + 8 + len).ok_or_else(|| super::bad("fdt prop"))?;
                o += 8 + align4(len);
                f(depth, Tok::Prop(name, data))?;
            }
            NOP => {}
            END => return Ok(()),
            _ => return Err(super::bad("fdt bad token")),
        }
    }
    Err(super::bad("fdt has no END token"))
}

/// Whether a top-level node called `name` is `node`, with or without a unit address.
fn is_node(name: &[u8], node: &str) -> bool {
    name == node.as_bytes() || name.strip_prefix(node.as_bytes()).is_some_and(|r| r.first() == Some(&b'@'))
}

/// A property of a top-level node (`node` "" is the root itself).
pub fn prop(b: &[u8], node: &str, want: &str) -> io::Result<Option<Vec<u8>>> {
    let h = header(b)?;
    let (mut found, mut inside) = (None, node.is_empty());
    walk(b, &h, |depth, t| {
        match t {
            Tok::Begin(name) if depth == 1 && !node.is_empty() => inside = is_node(name, node),
            Tok::End if depth == 2 && !node.is_empty() => inside = false,
            Tok::Prop(name, data) if inside && found.is_none() && name == want.as_bytes() && depth == 1 + !node.is_empty() as usize => {
                found = Some(data.to_vec())
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(found)
}

pub fn root_prop(b: &[u8], want: &str) -> io::Result<Option<Vec<u8>>> {
    prop(b, "", want)
}

/// `set_node` for `/chosen`.
pub fn set_chosen(b: &[u8], props: &[(&str, Vec<u8>)], remove: &[&str]) -> io::Result<Vec<u8>> {
    set_node(b, "chosen", props, remove)
}

/// Returns a copy of `b` whose first top-level `node` (`chosen`, or `memory`
/// matching `memory@…` too) has `props` (replacing any of the same name) and
/// lacks the properties named in `remove`. A missing node is created.
pub fn set_node(b: &[u8], node: &str, props: &[(&str, Vec<u8>)], remove: &[&str]) -> io::Result<Vec<u8>> {
    let h = header(b)?;
    let mut strings = b[h.off_strings..h.off_strings + h.size_strings].to_vec();
    let name_off = |n: &[u8], strings: &mut Vec<u8>| -> u32 {
        let mut i = 0;
        while i < strings.len() {
            let e = i + strings[i..].iter().position(|&c| c == 0).unwrap_or(strings.len() - i);
            if &strings[i..e] == n {
                return i as u32;
            }
            i = e + 1;
        }
        let at = strings.len() as u32;
        strings.extend_from_slice(n);
        strings.push(0);
        at
    };
    let mut out = Vec::with_capacity(h.size_struct + 4096);
    let emit_prop = |out: &mut Vec<u8>, off: u32, data: &[u8]| {
        out.extend_from_slice(&PROP.to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(&off.to_be_bytes());
        out.extend_from_slice(data);
        out.resize(align4(out.len()), 0);
    };
    let offs: Vec<u32> = props.iter().map(|(n, _)| name_off(n.as_bytes(), &mut strings)).collect();
    let emit_all = |out: &mut Vec<u8>| {
        for ((_, d), off) in props.iter().zip(&offs) {
            emit_prop(out, *off, d);
        }
    };
    let mut in_node = false;
    let mut seen_node = false;
    let mut emitted = false;
    walk(b, &h, |depth, t| {
        match t {
            Tok::Begin(name) => {
                // properties must precede subnodes (libfdt stops at the first child)
                if in_node && depth == 2 && !emitted {
                    emit_all(&mut out);
                    emitted = true;
                }
                out.extend_from_slice(&BEGIN_NODE.to_be_bytes());
                out.extend_from_slice(name);
                out.push(0);
                out.resize(align4(out.len()), 0);
                if depth == 1 && !seen_node && is_node(name, node) {
                    in_node = true;
                    seen_node = true;
                }
            }
            Tok::Prop(name, data) => {
                let replaced = in_node
                    && depth == 2
                    && (props.iter().any(|(n, _)| n.as_bytes() == name) || remove.iter().any(|n| n.as_bytes() == name));
                if !replaced {
                    let off = name_off(name, &mut strings);
                    emit_prop(&mut out, off, data);
                }
            }
            Tok::End => {
                if in_node && depth == 2 {
                    if !emitted {
                        emit_all(&mut out);
                        emitted = true;
                    }
                    in_node = false;
                } else if depth == 1 && !seen_node {
                    out.extend_from_slice(&BEGIN_NODE.to_be_bytes());
                    out.extend_from_slice(node.as_bytes());
                    out.push(0);
                    out.resize(align4(out.len()), 0);
                    emit_all(&mut out);
                    out.extend_from_slice(&END_NODE.to_be_bytes());
                }
                out.extend_from_slice(&END_NODE.to_be_bytes());
            }
        }
        Ok(())
    })?;
    out.extend_from_slice(&END.to_be_bytes());

    // header (40) | memory reservation map | struct | strings
    let rsv = {
        let mut o = h.off_rsv;
        loop {
            let (a, s) = (be64(b, o)?, be64(b, o + 8)?);
            o += 16;
            if a == 0 && s == 0 {
                break b[h.off_rsv..o].to_vec();
            }
        }
    };
    let off_rsv = 40;
    let off_struct = align4(off_rsv + rsv.len());
    let off_strings = off_struct + out.len();
    let total = off_strings + strings.len();
    let mut f = Vec::with_capacity(total);
    for v in [MAGIC, total as u32, off_struct as u32, off_strings as u32, off_rsv as u32, 17, 16, h.boot_cpu, strings.len() as u32, out.len() as u32] {
        f.extend_from_slice(&v.to_be_bytes());
    }
    f.extend_from_slice(&rsv);
    f.resize(off_struct, 0);
    f.extend_from_slice(&out);
    f.extend_from_slice(&strings);
    Ok(f)
}

/// Physical ranges the tree keeps from the kernel: /memreserve/ entries and
/// every `reg` under /reserved-memory (2 address and 2 size cells, as on SM8250).
pub fn reserved(b: &[u8]) -> io::Result<Vec<(u64, u64)>> {
    let h = header(b)?;
    let mut r = Vec::new();
    let mut o = h.off_rsv;
    loop {
        let (a, s) = (be64(b, o)?, be64(b, o + 8)?);
        o += 16;
        if a == 0 && s == 0 {
            break;
        }
        r.push((a, s));
    }
    let mut in_rsv = false;
    walk(b, &h, |depth, t| {
        match t {
            Tok::Begin(name) if depth == 1 => in_rsv = name == b"reserved-memory",
            Tok::End if depth == 2 => in_rsv = false,
            Tok::Prop(b"reg", data) if in_rsv && depth == 3 => {
                for c in data.chunks_exact(16) {
                    r.push((u64::from_be_bytes(c[..8].try_into().unwrap()), u64::from_be_bytes(c[8..].try_into().unwrap())));
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(r)
}
