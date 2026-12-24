// SPDX-License-Identifier: AGPL-3.0-only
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
//! `text_offset`, and the DTB on a 2 MiB boundary of its own. A UniXNU loader
//! also names the place it copies XNU to, and nothing is put there.
//!
//! What `handover` does before the jump is there to make a failed start end by
//! itself and leave a trace: the tablet has no serial port.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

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

/// The descriptor of a UniXNU hardware loader (UniXNU-tb371fc,
/// scripts/route_a_tb371fc_hw_loader): little-endian words 2 MiB into the Image.
#[derive(Debug, PartialEq)]
struct UniXnu {
    /// Ranges the loader writes before XNU runs: XNU's own place and the RAM log.
    writes: Vec<(u64, u64)>,
    /// It shows its progress on the bootloader's framebuffer and drives no display.
    draws: bool,
}

fn unixnu(image: &[u8]) -> Option<UniXnu> {
    const AT: usize = 2 << 20;
    const LOG_BYTES: u64 = 0x4_0000;
    let d = image.get(AT..AT + 120)?;
    let word = |i: usize| u64::from_le_bytes(d[i * 8..i * 8 + 8].try_into().unwrap());
    if &d[..8] != b"TBHWLDR1" {
        return None;
    }
    let mut writes = vec![(word(1), word(2))];
    if word(14) != 0 {
        writes.push((word(14), LOG_BYTES));
    }
    Some(UniXnu { writes, draws: word(8) != 0 })
}

/// Logs to our own log and to the kernel's, which the console shows on the panel.
fn say(line: &str) {
    eprintln!("tb-bootmenu {line}");
    if let Ok(mut k) = OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = k.write_all(format!("<5>tb-bootmenu {line}").as_bytes());
    }
}

/// What to put back if the kernel refuses the jump.
struct Handover {
    oops: Option<String>,
    card: Option<PathBuf>,
    watchdog: Option<File>,
}

const OOPS: &str = "/proc/sys/kernel/panic_on_oops";
/// Seconds for Linux to shut down and for the next kernel to take the watchdog over.
const WATCHDOG_SECONDS: libc::c_int = 30;

/// The mount point that holds `path`.
fn mount_of(path: &Path) -> Option<PathBuf> {
    let path = fs::canonicalize(path).ok()?;
    let mounts = fs::read_to_string("/proc/self/mounts").ok()?;
    let points = mounts.lines().filter_map(|l| l.split(' ').nth(1)).map(PathBuf::from);
    points.filter(|m| path.starts_with(m)).max_by_key(|m| m.as_os_str().len()).filter(|m| m != Path::new("/"))
}

fn remount(at: &Path, flags: libc::c_ulong) -> io::Result<()> {
    let at = std::ffi::CString::new(at.as_os_str().as_encoded_bytes()).map_err(|_| bad("mount point"))?;
    // SAFETY: a remount takes only the target and flags; the string outlives the call.
    match unsafe { libc::mount(std::ptr::null(), at.as_ptr(), std::ptr::null(), libc::MS_REMOUNT | flags, std::ptr::null()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Opens the watchdog and feeds it once. From then on only we may feed it, so a
/// driver that hangs in its shutdown, or a CPU that dies, ends in a reset; until
/// then the kernel feeds a watchdog that the bootloader left running, for ever.
fn arm_watchdog() -> io::Result<File> {
    const SETTIMEOUT: libc::c_ulong = 0xC004_5706; // _IOWR('W', 6, int)
    const KEEPALIVE: libc::c_ulong = 0x8004_5705; // _IOR('W', 5, int)
    let f = OpenOptions::new().write(true).open("/dev/watchdog0")?;
    let mut seconds = WATCHDOG_SECONDS;
    // SAFETY: both requests take a pointer to an int, or ignore it.
    let ok = unsafe { libc::ioctl(f.as_raw_fd(), SETTIMEOUT as _, &mut seconds) == 0 && libc::ioctl(f.as_raw_fd(), KEEPALIVE as _, &mut seconds) == 0 };
    if ok {
        Ok(f)
    } else {
        let e = io::Error::last_os_error();
        let _ = (&f).write_all(b"V");
        Err(e)
    }
}

/// The last steps in Linux. Each is best effort: none of them is worth refusing a start.
fn handover(plan: &str, card: Option<&Path>) -> Handover {
    let mut notes = vec![plan.to_owned()];
    // An oops while the CPUs or the drivers go down must reboot (panic=10), not
    // leave the menu's shell on half a machine.
    let oops = fs::read_to_string(OOPS).ok();
    if let Err(e) = fs::write(OOPS, "1") {
        notes.push(format!("kexec: panic_on_oops: {e}"));
    }
    // schedutil's deadline threads once kept CPU7 from going offline (6.12), and
    // the next kernel keeps the clock it is given.
    for p in fs::read_dir("/sys/devices/system/cpu/cpufreq").into_iter().flatten().flatten() {
        if !p.file_name().as_encoded_bytes().starts_with(b"policy") {
            continue; // cpufreq/boost
        }
        if let Err(e) = fs::write(p.path().join("scaling_governor"), "performance") {
            notes.push(format!("kexec: {}: {e}", p.file_name().to_string_lossy()));
        }
    }
    let watchdog = arm_watchdog();
    notes.push(match &watchdog {
        Ok(_) => format!("kexec: a hang from here on resets the tablet within {WATCHDOG_SECONDS} s"),
        Err(e) => format!("kexec: watchdog: {e}; a hang needs the power key"),
    });
    notes.iter().for_each(|n| say(n));
    let mut mounted = None;
    if let Some(card) = card {
        // /init copies the logs to the card every 3 s until this file exists.
        let _ = File::create("/run/menu.done");
        let logs = card.join("logs");
        let text = notes.join("\n") + "\n";
        if let Err(e) = fs::create_dir_all(&logs).and_then(|()| fs::write(logs.join("last-kexec.txt"), text)) {
            say(&format!("kexec: card log: {e}"));
        }
        mounted = mount_of(card).filter(|m| {
            // A copy that is under way keeps the card busy for a moment.
            let done = (0..20).any(|i| {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(100));
                }
                remount(m, libc::MS_RDONLY).is_ok()
            });
            if !done {
                say("kexec: the card stays writable");
            }
            done
        });
    }
    if let Ok(f) = &watchdog {
        let _ = (&*f).write_all(b"."); // the card may have taken seconds
    }
    Handover { oops, card: mounted, watchdog: watchdog.ok() }
}

impl Handover {
    fn undo(self) {
        if let Some(v) = self.oops {
            let _ = fs::write(OOPS, v.trim());
        }
        if let Some(m) = self.card {
            let _ = remount(&m, 0);
        }
        if let Some(mut f) = self.watchdog {
            let _ = f.write_all(b"V"); // magic close: stop, nobody would feed it
        }
    }
}

/// Picks the device tree and loads. A tree the payload brought is the
/// kernel's own description of the board but lacks what the bootloader fills
/// in, so it gets the running tree's `/memory` (the RAM map ABL measured).
/// With no tree at all, the running one is used: right for any kernel built
/// from this port's sources (a mainline TWRP, Linux on another card).
/// `card` is the card's folder: it gets a note of the plan and is then made read-only.
pub fn start(p: Payload, card: Option<&Path>, dry_dtb: Option<&Path>) -> io::Result<()> {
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
    load(&image, &dtb, p.initrd.as_deref(), &p.cmdline, card, dry_dtb)
}

/// The lowest free place for `total` bytes: in one RAM range, in one GiB, clear of `reserved`.
fn place(total: u64, ram: &[(u64, u64)], reserved: &[(u64, u64)]) -> Option<u64> {
    let clear = |a: u64, b: u64| reserved.iter().all(|&(s, l)| b <= s || a >= s.saturating_add(l));
    for &(s, e) in ram {
        let mut b = up(s, 2 * MIB);
        while b + total <= e {
            let same_gib = b / GIB == (b + total - 1) / GIB;
            if same_gib && clear(b, b + total) {
                return Some(b);
            }
            b += if same_gib { 64 * MIB } else { up(b + 1, GIB) - b };
        }
    }
    None
}

/// Loads and jumps (no return on success). `kernel` is a raw arm64 Image.
/// With `dry_dtb` it writes the rewritten DTB there and stops before kexec_load.
fn load(kernel: &[u8], dtb_src: &[u8], initrd: Option<&[u8]>, cmd: &str, card: Option<&Path>, dry_dtb: Option<&Path>) -> io::Result<()> {
    if kernel.len() < 64 || &kernel[56..60] != b"ARM\x64" {
        return Err(bad("not an uncompressed arm64 Image (no ARM\\x64 magic)"));
    }
    let le = |o: usize| u64::from_le_bytes(kernel[o..o + 8].try_into().unwrap());
    let (text_offset, image_size) = (le(8), le(16));
    let image_size = if image_size == 0 { kernel.len() as u64 } else { image_size.max(kernel.len() as u64) };
    let rd = initrd.unwrap_or(&[]);
    let mut reserved = fdt::reserved(dtb_src)?;
    if let Some(x) = unixnu(kernel) {
        reserved.extend(&x.writes);
        // msm turns the panel off when Linux shuts down, and XNU could not show anything.
        let fb = super::sysfs("/sys/class/graphics/fb0/name").unwrap_or_default();
        if x.draws && dry_dtb.is_none() && fb != "simple" {
            return Err(bad("UniXNU needs the picture the bootloader left; reboot into recovery and start it from the menu"));
        }
    }

    // Sizes; the DTB grows a little when /chosen is rewritten.
    let k_sz = up(text_offset + image_size, 2 * MIB);
    let d_sz = 2 * MIB;
    let r_sz = up(rd.len() as u64, PAGE).max(PAGE);
    let p_sz = PAGE;
    let total = k_sz + d_sz + r_sz + p_sz;

    let base = place(total, &system_ram()?, &reserved).ok_or_else(|| bad("no System RAM window clear of the target's reserved memory"))?;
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
    let plan = format!(
        "kexec: kernel {:#x} (text_offset {:#x}), dtb {:#x}, initrd {:#x}+{:#x}, entry {:#x}",
        k_at + text_offset,
        text_offset,
        d_at,
        r_at,
        rd.len(),
        p_at
    );
    if let Some(out) = dry_dtb {
        eprintln!("tb-bootmenu {plan}");
        return fs::write(out, &dtb_out);
    }
    // SAFETY: segments point at live buffers; KEXEC_ARCH_DEFAULT = 0.
    let r = unsafe { libc::syscall(libc::SYS_kexec_load, p_at, segs.len(), segs.as_ptr(), 0usize) };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    let before = handover(&plan, card);
    // SAFETY: jumps into the loaded image; returns only on failure.
    unsafe {
        libc::sync();
        libc::reboot(libc::LINUX_REBOOT_CMD_KEXEC);
    }
    let e = io::Error::last_os_error();
    before.undo();
    Err(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unixnu_loader_is_never_put_where_it_copies_xnu() {
        let mut image = vec![0u8; (2 << 20) + 4096];
        assert_eq!(unixnu(&image), None);
        image[2 << 20..][..8].copy_from_slice(b"TBHWLDR1");
        for (i, v) in [(1usize, 0xc000_4000u64), (2, 0x180_0000), (8, 0x9c00_0000), (14, 0x1_f900_0000)] {
            image[(2 << 20) + i * 8..][..8].copy_from_slice(&v.to_le_bytes());
        }
        let x = unixnu(&image).unwrap();
        assert_eq!(x, UniXnu { writes: vec![(0xc000_4000, 0x180_0000), (0x1_f900_0000, 0x4_0000)], draws: true });
        // the search goes on behind the copy
        assert_eq!(place(0x200_0000, &[(0xc000_0000, 0xe000_0000)], &x.writes), Some(0xc400_0000));
        assert_eq!(place(0x200_0000, &[(0xc000_0000, 0xc200_0000)], &x.writes), None);
    }
}
