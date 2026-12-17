//! kexec into another arm64 kernel with a device tree of our choosing.
//!
//! `kexec_file_load` reuses the running kernel's own device tree on arm64,
//! which is wrong for a vendor kernel. So this uses `kexec_load` with explicit
//! segments: kernel Image, DTB, initrd, plus a 32-byte purgatory. The purgatory
//! sets x0 to the DTB address, zeroes x1 to x3 and branches to the kernel, which
//! is the arm64 boot protocol (Documentation/arch/arm64/booting.rst).
//!
//! Placement: every segment goes into one System RAM range from /proc/iomem,
//! inside one 1 GiB-aligned window (the initrd rule), clear of every range the
//! *target* device tree reserves. The kernel sits at a 2 MiB-aligned base plus its
//! `text_offset`, and the DTB on a 2 MiB boundary of its own.

use std::fs;
use std::io;
use std::path::Path;

use super::{bad, bootimg, fdt};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const PAGE: u64 = 4096;

fn up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

fn system_ram() -> io::Result<Vec<(u64, u64)>> {
    let mut v = Vec::new();
    for l in fs::read_to_string("/proc/iomem")?.lines() {
        // top-level lines only ("start-end : System RAM")
        if l.starts_with(' ') || !l.ends_with(": System RAM") {
            continue;
        }
        let range = l.split(" : ").next().unwrap_or("");
        let (a, b) = range.split_once('-').ok_or_else(|| bad("iomem"))?;
        let (a, b) = (u64::from_str_radix(a, 16).map_err(|_| bad("iomem"))?, u64::from_str_radix(b, 16).map_err(|_| bad("iomem"))?);
        if a == 0 && b == 0 {
            return Err(bad("/proc/iomem shows zero addresses; need CAP_SYS_ADMIN"));
        }
        v.push((a, b + 1));
    }
    Ok(v)
}

fn purgatory(dtb: u64, entry: u64) -> Vec<u8> {
    let mut p = Vec::with_capacity(40);
    for insn in [
        0x5800_00C0u32, // ldr x0, #24  (dtb)
        0x5800_00E4,    // ldr x4, #28  (entry)
        0xAA1F_03E1,    // mov x1, xzr
        0xAA1F_03E2,    // mov x2, xzr
        0xAA1F_03E3,    // mov x3, xzr
        0xD61F_0080,    // br  x4
    ] {
        p.extend_from_slice(&insn.to_le_bytes());
    }
    p.extend_from_slice(&dtb.to_le_bytes());
    p.extend_from_slice(&entry.to_le_bytes());
    p
}

#[repr(C)]
struct Segment {
    buf: *const libc::c_void,
    bufsz: usize,
    mem: u64,
    memsz: usize,
}

/// What to start: a kernel in any form `bootimg::unpack_kernel` takes, and
/// where its device tree comes from.
pub struct Payload {
    pub kernel: Vec<u8>,
    pub initrd: Option<Vec<u8>>,
    /// An explicit tree (an entry's `devicetree`), used as is.
    pub dtb: Option<Vec<u8>>,
    /// Trees that came with the payload (a v2 boot image's DTB section);
    /// DTBs appended to the kernel join them.
    pub dtbs: Vec<Vec<u8>>,
    pub cmdline: String,
}

/// The tree the bootloader handed us. `TB_FDT` overrides it for planning off the device.
pub fn running_fdt() -> io::Result<Vec<u8>> {
    fs::read(std::env::var_os("TB_FDT").unwrap_or_else(|| "/sys/firmware/fdt".into()))
}

/// Picks the device tree and loads. A tree the payload brought is the
/// kernel's own description of the board but lacks what the bootloader fills
/// in, so it gets the running tree's `/memory` (the RAM map ABL measured).
/// With no tree at all, the running one is used: right for any kernel built
/// from this port's sources (a mainline TWRP, Linux on another card).
pub fn start(p: Payload, dry_dtb: Option<&Path>) -> io::Result<()> {
    let (image, appended) = bootimg::unpack_kernel(&p.kernel)?;
    let running = running_fdt()?;
    let dtb = match p.dtb {
        Some(d) => d,
        None => {
            let mut all = p.dtbs.iter().flat_map(|d| bootimg::split_dtbs(d).unwrap_or_default()).map(<[u8]>::to_vec).collect::<Vec<_>>();
            all.extend(appended);
            match bootimg::pick_dtb(&all, &running) {
                None => running,
                Some(i) => match fdt::prop(&running, "memory", "reg")? {
                    Some(reg) => fdt::set_node(&all[i], "memory", &[("device_type", b"memory\0".to_vec()), ("reg", reg)], &[])?,
                    None => all.swap_remove(i),
                },
            }
        }
    };
    load(&image, &dtb, p.initrd.as_deref(), &p.cmdline, dry_dtb)
}

/// Loads and jumps (no return on success). `kernel` is a raw arm64 Image.
/// With `dry_dtb` it writes the rewritten DTB there and stops before kexec_load.
fn load(kernel: &[u8], dtb_src: &[u8], initrd: Option<&[u8]>, cmd: &str, dry_dtb: Option<&Path>) -> io::Result<()> {
    if kernel.len() < 64 || &kernel[56..60] != b"ARM\x64" {
        return Err(bad("not an uncompressed arm64 Image (no ARM\\x64 magic)"));
    }
    let le = |o: usize| u64::from_le_bytes(kernel[o..o + 8].try_into().unwrap());
    let (text_offset, image_size) = (le(8), le(16));
    let image_size = if image_size == 0 { kernel.len() as u64 } else { image_size.max(kernel.len() as u64) };
    let rd = initrd.unwrap_or(&[]);
    let reserved = fdt::reserved(dtb_src)?;

    // Sizes; the DTB grows a little when /chosen is rewritten.
    let k_sz = up(text_offset + image_size, 2 * MIB);
    let d_sz = 2 * MIB;
    let r_sz = up(rd.len() as u64, PAGE).max(PAGE);
    let p_sz = PAGE;
    let total = k_sz + d_sz + r_sz + p_sz;

    let clear = |a: u64, b: u64| reserved.iter().all(|&(s, l)| b <= s || a >= s.saturating_add(l));
    let mut base = None;
    'ranges: for (s, e) in system_ram()? {
        let mut b = up(s, 2 * MIB);
        while b + total <= e {
            let same_gib = b / GIB == (b + total - 1) / GIB;
            if same_gib && clear(b, b + total) {
                base = Some(b);
                break 'ranges;
            }
            b += if same_gib { 64 * MIB } else { up(b + 1, GIB) - b };
        }
    }
    let base = base.ok_or_else(|| bad("no System RAM window clear of the target's reserved memory"))?;
    let (k_at, d_at, r_at, p_at) = (base, base + k_sz, base + k_sz + d_sz, base + k_sz + d_sz + r_sz);

    let mut cmd_z = cmd.trim().as_bytes().to_vec();
    cmd_z.push(0);
    let mut props = vec![("bootargs", cmd_z)];
    if initrd.is_some() {
        props.push(("linux,initrd-start", r_at.to_be_bytes().to_vec()));
        props.push(("linux,initrd-end", (r_at + rd.len() as u64).to_be_bytes().to_vec()));
    }
    // without an initrd, the running tree's initrd properties must go
    let dtb_out = fdt::set_chosen(dtb_src, &props, &["linux,initrd-start", "linux,initrd-end"])?;
    if dtb_out.len() as u64 > d_sz {
        return Err(bad("device tree larger than 2 MiB"));
    }
    let purg = purgatory(d_at, k_at + text_offset);

    let seg = |buf: &[u8], mem: u64, memsz: u64| Segment { buf: buf.as_ptr().cast(), bufsz: buf.len(), mem, memsz: memsz as usize };
    let mut segs = vec![seg(kernel, k_at + text_offset, up(image_size, PAGE)), seg(&dtb_out, d_at, up(dtb_out.len() as u64, PAGE))];
    if !rd.is_empty() {
        segs.push(seg(rd, r_at, r_sz));
    }
    segs.push(seg(&purg, p_at, p_sz));
    eprintln!(
        "tb-bootmenu kexec: kernel {:#x} (text_offset {:#x}), dtb {:#x}, initrd {:#x}+{:#x}, entry {:#x}",
        k_at + text_offset,
        text_offset,
        d_at,
        r_at,
        rd.len(),
        p_at
    );
    if let Some(out) = dry_dtb {
        return fs::write(out, &dtb_out);
    }
    // SAFETY: segments point at live buffers; KEXEC_ARCH_DEFAULT = 0.
    let r = unsafe { libc::syscall(libc::SYS_kexec_load, p_at, segs.len(), segs.as_ptr(), 0usize) };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: jumps into the loaded image; returns only on failure.
    unsafe {
        libc::sync();
        libc::reboot(libc::LINUX_REBOOT_CMD_KEXEC);
    }
    Err(io::Error::last_os_error())
}
