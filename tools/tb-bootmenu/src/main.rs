// SPDX-License-Identifier: AGPL-3.0-only
//! tb-bootmenu: the TB371FC pre-boot menu, run by the recovery_a initramfs.
//!
//! ```text
//! tb-bootmenu menu [--card DIR]          choose; prints shell assignments (TB_ACTION=…)
//! tb-bootmenu debug on|off|status        serial shell during the next menu
//! tb-bootmenu render OUT.ppm W H [--card DIR] [--theme light|dark] [--settings] [--focus N]
//! tb-bootmenu reboot [REASON]            e.g. REASON=bootloader
//! tb-bootmenu poweroff
//! tb-bootmenu kexec FILE DTB|- INITRD|- CMDLINE_FILE|-          load and jump
//! tb-bootmenu kexec-plan FILE DTB|- INITRD|- CMDLINE_FILE|- OUT  same, write the DTB, stop before loading
//! ```
//!
//! FILE is an arm64 kernel (raw, .gz or .lz4, DTBs may be appended) or an
//! Android boot image; for a boot image `-` means its own ramdisk and command
//! line, for a kernel no initrd and an empty command line. `TB_FDT=FILE`
//! stands in for the running tree when planning off the device.
//!
//! ```text
//! ```
//!
//! The card (`DIR`, the card's `tb371fc-linux` folder) offers systems through
//! `entries/*.conf` (see `entries`); the tablet keeps its own settings in
//! recovery_a (see `state`). `DIR/bootmenu.once` names an entry id, or
//! `image:REL` for an image without an entry, to start once without asking.
//!
//! Screens are SVG documents (see `ui`) rendered with resvg straight onto
//! /dev/fb0, the simplefb framebuffer the bootloader left lit. tty0 goes to
//! KD_GRAPHICS so fbcon and kernel messages cannot draw over it. Input is every
//! evdev node that has volume, power or arrow keys.
//!
//! `menu` performs kexec itself. For every other choice it prints, for /init
//! to eval: `TB_ACTION` (root android fastboot shell poweroff) and for root
//! `TB_ROOT` (a device, PARTLABEL=…, or image:PATH), `TB_ROOTFS`, `TB_ROOTFLAGS`, `TB_OPTIONS`.

mod bcb;
mod bootimg;
mod drm;
mod entries;
mod fdt;
mod kexec;
mod state;
mod ui;

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use entries::{Action, Entry};
use state::{State, Theme};

struct Fb {
    name: String,
    map: *mut u8,
    len: usize,
    w: usize,
    h: usize,
    stride: usize,
}

fn sysfs(path: &str) -> io::Result<String> {
    Ok(fs::read_to_string(path)?.trim().to_owned())
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_owned())
}

impl Fb {
    fn open() -> io::Result<Fb> {
        let size = sysfs("/sys/class/graphics/fb0/virtual_size")?;
        let (w, h) = size.split_once(',').ok_or_else(|| bad("virtual_size"))?;
        let (w, h): (usize, usize) = (w.parse().map_err(|_| bad("w"))?, h.parse().map_err(|_| bad("h"))?);
        let stride: usize = sysfs("/sys/class/graphics/fb0/stride")?.parse().map_err(|_| bad("stride"))?;
        if sysfs("/sys/class/graphics/fb0/bits_per_pixel")? != "32" {
            return Err(bad("framebuffer is not 32 bpp"));
        }
        let f = OpenOptions::new().read(true).write(true).open("/dev/fb0")?;
        let len = stride * h;
        // SAFETY: mapping a device node we opened read-write; checked below.
        let map = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, f.as_raw_fd(), 0)
        };
        if map == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let name = sysfs("/sys/class/graphics/fb0/name").unwrap_or_default();
        Ok(Fb { name, map: map.cast(), len, w, h, stride })
    }

    /// Whether fb0 is now another driver's (simplefb gives way to the DRM fbdev).
    fn stale(&self) -> bool {
        sysfs("/sys/class/graphics/fb0/name").map_or(true, |n| n != self.name)
    }

    fn row(&mut self, y: usize, w: usize) -> &mut [u32] {
        assert!(y < self.h && w <= self.w);
        // SAFETY: row y < self.h; w * 4 bytes <= stride.
        unsafe { std::slice::from_raw_parts_mut(self.map.add(y * self.stride) as *mut u32, w) }
    }
}

/// Where frames go: the bootloader's simplefb until the msm display driver is
/// up, then KMS (see `drm`). Both are XRGB8888.
enum Out {
    Fb(Fb),
    Drm(drm::Drm),
}

impl Out {
    fn size(&self) -> (usize, usize) {
        match self {
            Out::Fb(f) => (f.w, f.h),
            Out::Drm(d) => (d.w, d.h),
        }
    }

    /// simplefb until msm takes fb0 over, then KMS once a display is connected.
    fn follow(out: Option<Out>) -> Option<Out> {
        if let Some(Out::Drm(_)) = out {
            return out;
        }
        // after /init has loaded msm, cured the panel and loaded touch
        if Path::new("/run/display.done").exists() {
            match drm::Drm::open() {
                Ok(d) => return Some(Out::Drm(d)),
                Err(e) => eprintln!("tb-bootmenu: drm not ready: {e}"),
            }
        }
        match out {
            Some(Out::Fb(f)) if !f.stale() => Some(Out::Fb(f)),
            // a DRM fbdev (msmdrmfb) can't be mmapped for drawing: wait for KMS instead
            _ => Fb::open().ok().filter(|f| !f.name.ends_with("drmfb")).map(Out::Fb),
        }
    }

    /// Copies a frame (premultiplied RGBA, opaque here) into the XRGB8888 buffer.
    fn blit(&mut self, pm: &resvg::tiny_skia::Pixmap) {
        let (ow, oh) = self.size();
        let (w, h) = (ow.min(pm.width() as usize), oh.min(pm.height() as usize));
        let src = pm.data();
        for y in 0..h {
            let s = &src[y * pm.width() as usize * 4..][..w * 4];
            let d = match self {
                Out::Fb(f) => f.row(y, w),
                Out::Drm(d) => d.row(y, w),
            };
            for (px, c) in d.iter_mut().zip(s.chunks_exact(4)) {
                *px = (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
            }
        }
        if let Out::Drm(d) = self {
            d.flush();
        }
    }

    fn draw(&mut self, ui: &ui::Renderer, f: &Frame) -> ui::Hits {
        let (w, h) = self.size();
        let (doc, hits) = f.svg(w as u32, h as u32, battery().as_ref());
        if let Some(pm) = ui.render(&doc, w as u32, h as u32) {
            self.blit(&pm);
        }
        hits
    }
}

impl Drop for Fb {
    fn drop(&mut self) {
        // SAFETY: unmapping exactly what open() mapped.
        unsafe { libc::munmap(self.map.cast(), self.len) };
    }
}

/// Puts tty0 in graphics mode for the life of the value, so fbcon stays off the framebuffer.
struct Graphics(Option<File>);

impl Graphics {
    const KDSETMODE: libc::c_ulong = 0x4B3A;
    fn enter() -> Graphics {
        let tty = File::options().write(true).open("/dev/tty0").ok();
        if let Some(t) = &tty {
            // SAFETY: KDSETMODE takes an integer argument.
            unsafe { libc::ioctl(t.as_raw_fd(), Self::KDSETMODE as _, 1) }; // KD_GRAPHICS
        }
        Graphics(tty)
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        if let Some(t) = &self.0 {
            // SAFETY: as above; KD_TEXT.
            unsafe { libc::ioctl(t.as_raw_fd(), Self::KDSETMODE as _, 0) };
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Key {
    Up,
    Down,
    PrevPage,
    NextPage,
    Select,
    /// A finger tap, in screen units (0 to 1 across, 0 to 1 down).
    Tap(f32, f32),
}

/// One multitouch panel: its axis ranges and the finger being tracked.
struct Touch {
    range: [(i32, i32); 2],
    at: [i32; 2],
    down: bool,
    start: Option<[i32; 2]>,
}

impl Touch {
    /// EVIOCGABS(ABS_MT_POSITION_X/Y): min and max.
    fn probe(f: &File) -> Option<Touch> {
        let mut range = [(0, 0); 2];
        for (i, code) in [0x35u64, 0x36].into_iter().enumerate() {
            let mut info = [0i32; 6];
            let req = (2u64 << 30) | (24u64 << 16) | ((b'E' as u64) << 8) | (0x40 + code);
            // SAFETY: struct input_absinfo is six i32s.
            if unsafe { libc::ioctl(f.as_raw_fd(), req as _, info.as_mut_ptr()) } < 0 || info[2] <= info[1] {
                return None;
            }
            range[i] = (info[1], info[2]);
        }
        Some(Touch { range, at: [0; 2], down: false, start: None })
    }

    /// Feeds one event; a finger lifted near where it landed is a tap.
    fn feed(&mut self, ty: u16, code: u16, value: i32) -> Option<Key> {
        match (ty, code) {
            (3, 0x35) => self.at[0] = value,
            (3, 0x36) => self.at[1] = value,
            (1, 0x14a) if value == 1 => (self.down, self.start) = (true, None), // BTN_TOUCH
            (0, 0) if self.down && self.start.is_none() => self.start = Some(self.at), // SYN_REPORT
            (1, 0x14a) if value == 0 && self.down => {
                self.down = false;
                let s = self.start.take().unwrap_or(self.at);
                let norm = |i: usize, v: i32| (v - self.range[i].0) as f32 / (self.range[i].1 - self.range[i].0) as f32;
                let (u, v) = (norm(0, s[0]), norm(1, s[1]));
                let moved = (norm(0, self.at[0]) - u).hypot(norm(1, self.at[1]) - v);
                if moved > 0.03 {
                    return None; // a swipe, not a tap
                }
                // The picture is landscape. Older kernels report the panel as its controller
                // counts, in portrait: X runs up the picture, Y to the right.
                let portrait = self.range[0].1 < self.range[1].1;
                return Some(if portrait { Key::Tap(v, 1.0 - u) } else { Key::Tap(u, v) });
            }
            _ => {}
        }
        None
    }
}

fn classify(code: u16, value: i32) -> Option<Key> {
    match (code, value) {
        (115 | 103, 1 | 2) => Some(Key::Up),        // VOLUMEUP, UP
        (114 | 108 | 15, 1 | 2) => Some(Key::Down), // VOLUMEDOWN, DOWN, TAB
        (105 | 104, 1 | 2) => Some(Key::PrevPage),
        (106 | 109, 1 | 2) => Some(Key::NextPage),
        (116 | 28 | 96, 1) => Some(Key::Select),    // POWER, ENTER, KPENTER
        _ => None,
    }
}

/// evdev nodes that report any key the menu uses, or a touch panel, opened non-blocking.
struct Inputs {
    files: Vec<(String, File, Option<Touch>)>,
}

impl Inputs {
    fn rescan(&mut self) {
        let Ok(dir) = fs::read_dir("/dev/input") else { return };
        for e in dir.flatten() {
            let path = e.path().to_string_lossy().into_owned();
            if !path.contains("/event") || self.files.iter().any(|(p, ..)| *p == path) {
                continue;
            }
            let Ok(f) = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&path) else { continue };
            let mut bits = [0u8; 96];
            // EVIOCGBIT(EV_KEY, 96) = _IOC(READ, 'E', 0x21, 96)
            let req = (2u64 << 30) | (96u64 << 16) | ((b'E' as u64) << 8) | 0x21;
            // SAFETY: the buffer is 96 bytes, as the request says.
            if unsafe { libc::ioctl(f.as_raw_fd(), req as _, bits.as_mut_ptr()) } < 0 {
                continue;
            }
            let has = |k: usize| bits[k / 8] >> (k % 8) & 1 == 1;
            // a finger panel (not the pen: that one has BTN_TOOL_PEN, 0x140)
            let touch = if has(0x14a) && !has(0x140) { Touch::probe(&f) } else { None };
            if touch.is_some() || [115, 114, 116, 103, 108, 28, 104, 105, 106, 109].into_iter().any(has) {
                self.files.push((path, f, touch));
            }
        }
    }

    /// Waits up to `t` for a key; None on timeout.
    fn wait(&mut self, t: Duration) -> Option<Key> {
        let deadline = Instant::now() + t;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let mut pfds: Vec<libc::pollfd> =
                self.files.iter().map(|(_, f, _)| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
            // SAFETY: pfds is a valid array of pfds.len() entries.
            let n = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, left.as_millis() as i32) };
            if n <= 0 {
                return None;
            }
            for (i, p) in pfds.iter().enumerate() {
                if p.revents & libc::POLLIN == 0 {
                    continue;
                }
                let mut buf = [0u8; 24 * 16];
                let (_, file, touch) = &mut self.files[i];
                let Ok(got) = (&*file).read(&mut buf) else { continue };
                for ev in buf[..got].chunks_exact(24) {
                    let ty = u16::from_ne_bytes([ev[16], ev[17]]);
                    let code = u16::from_ne_bytes([ev[18], ev[19]]);
                    let value = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
                    let k = match touch {
                        Some(t) => t.feed(ty, code, value),
                        None if ty == 1 => classify(code, value),
                        None => None,
                    };
                    if let Some(k) = k {
                        match k {
                            Key::Tap(u, v) => eprintln!("tb-bootmenu: tap {u:.3},{v:.3}"),
                            _ => eprintln!("tb-bootmenu: key {code}"),
                        }
                        return Some(k);
                    }
                }
            }
            if left.is_zero() {
                return None;
            }
        }
    }
}

fn battery() -> Option<ui::Battery> {
    // The stylus exposes another Battery, sometimes before the tablet gauge.
    let p = Path::new("/sys/class/power_supply/mm8013");
    let percent = fs::read_to_string(p.join("capacity")).ok()?.trim().parse().ok()?;
    let charging = fs::read_to_string(p.join("status")).is_ok_and(|s| s.trim() == "Charging");
    Some(ui::Battery { percent, charging })
}

fn opt_value(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned()
}

fn default_index(entries: &[Entry], st: &State) -> usize {
    let first_card = entries.iter().position(entries::on_card);
    let by_id = entries.iter().position(|e| e.id == st.default);
    let android = entries.iter().position(|e| e.id == "android").unwrap_or(0);
    match st.default.as_str() {
        state::DEFAULT_CARD => first_card.unwrap_or(android),
        _ => by_id.or(first_card).unwrap_or(android),
    }
}

/// The ids the "default" setting cycles through: the card, then every entry
/// that is a system (not fastboot or power off).
fn default_choices(entries: &[Entry]) -> Vec<String> {
    let mut v = vec![state::DEFAULT_CARD.to_owned()];
    v.extend(entries.iter().filter(|e| !matches!(e.action, Action::Fastboot | Action::PowerOff)).map(|e| e.id.clone()));
    v
}

fn default_label(entries: &[Entry], id: &str) -> String {
    if id == state::DEFAULT_CARD {
        return "SD 卡上的系统".into();
    }
    entries.iter().find(|e| e.id == id).map_or_else(|| format!("{id}（不在此卡）"), |e| e.title.clone())
}

fn settings_rows(entries: &[Entry], st: &State) -> Vec<(&'static str, String)> {
    vec![
        ("默认启动", default_label(entries, &st.default)),
        ("等待时间", if st.timeout == 0 { "一直等待".into() } else { format!("{} 秒", st.timeout) }),
        ("外观", st.theme.label().into()),
        ("USB 串口调试", if st.debug { "开启".into() } else { "关闭".into() }),
        ("完成", String::new()),
    ]
}

/// One frame of either screen, for the device or a preview file.
struct Frame<'a> {
    entries: &'a [Entry],
    st: &'a State,
    settings: Option<usize>,
    cur: usize,
    status: String,
}

impl Frame<'_> {
    fn svg(&self, w: u32, h: u32, battery: Option<&ui::Battery>) -> (String, ui::Hits) {
        let tiles: Vec<ui::Tile> = self.entries.iter().map(|e| ui::Tile { kind: e.kind, label: &e.title, sub: &e.sub }).collect();
        let rows = settings_rows(self.entries, self.st);
        let pal = if self.st.dark() { &ui::DARK } else { &ui::LIGHT };
        let screen = match self.settings {
            Some(cur) => ui::Screen::Settings { rows: &rows, cur, note: self.st.unsaved_reason },
            None => ui::Screen::Main {
                tiles: &tiles, cur: self.cur, status: &self.status, debug: self.st.debug,
                card: self.entries.iter().any(entries::on_card),
            },
        };
        ui::svg(&screen, battery, pal, w, h)
    }
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn read_opt(p: Option<&Path>) -> io::Result<Option<Vec<u8>>> {
    p.map(fs::read).transpose()
}

/// Reads what a kexec entry starts.
fn payload(a: &Action) -> io::Result<kexec::Payload> {
    match a {
        Action::Kexec { linux, initrd, dtb, options } => Ok(kexec::Payload {
            kernel: fs::read(linux)?,
            initrd: read_opt(initrd.as_deref())?,
            dtb: read_opt(dtb.as_deref())?,
            dtbs: Vec::new(),
            cmdline: options.clone(),
        }),
        Action::BootImg { img, dtb, options } => {
            let b = bootimg::read(img)?;
            let mut args: Vec<String> = b.header.cmdline.split_whitespace().filter(|a| !entries::is_mode_switch(a)).map(str::to_owned).collect();
            args.extend(options.split_whitespace().map(str::to_owned));
            for a in entries::bootloader_args() {
                if !args.contains(&a) {
                    args.push(a);
                }
            }
            Ok(kexec::Payload {
                kernel: b.kernel,
                initrd: (!b.ramdisk.is_empty()).then_some(b.ramdisk),
                dtb: read_opt(dtb.as_deref())?,
                dtbs: if b.dtb.is_empty() { Vec::new() } else { vec![b.dtb] },
                cmdline: args.join(" "),
            })
        }
        _ => Err(bad("not a kexec entry")),
    }
}

/// Carries out a choice that this binary performs, or prints it for /init.
fn act(e: &Entry, card: Option<&Path>) -> io::Result<()> {
    let out = match &e.action {
        Action::Kexec { .. } | Action::BootImg { .. } => match payload(&e.action).and_then(|p| kexec::start(p, card, None)) {
            Ok(()) => unreachable!("kexec returned"),
            Err(err) => format!("TB_ACTION=shell\nTB_ERROR={}\n", sh_quote(&format!("kexec {}: {err}", e.id))),
        },
        Action::Root { root, fstype, flags, options } => format!(
            "TB_ACTION=root\nTB_ROOT={}\nTB_ROOTFS={}\nTB_ROOTFLAGS={}\nTB_OPTIONS={}\nTB_TITLE={}\n",
            sh_quote(root),
            sh_quote(fstype),
            sh_quote(flags),
            sh_quote(options),
            sh_quote(&e.title)
        ),
        Action::Android => "TB_ACTION=android\n".into(),
        Action::Fastboot => "TB_ACTION=fastboot\n".into(),
        Action::Shell => "TB_ACTION=shell\n".into(),
        Action::PowerOff => "TB_ACTION=poweroff\n".into(),
    };
    io::stdout().write_all(out.as_bytes())?;
    io::stdout().flush()
}

fn menu(args: &[String]) -> io::Result<()> {
    let card = opt_value(args, "--card").map(PathBuf::from).filter(|p| p.is_dir());
    let mut st = State::load();
    let (mut entries, problems) = entries::load(card.as_deref());
    for p in &problems {
        eprintln!("tb-bootmenu: skipped entry {p}");
    }
    let once = card.as_deref().and_then(|c| {
        let f = c.join("bootmenu.once");
        let v = fs::read_to_string(&f).ok()?.trim().to_owned();
        if let Err(err) = fs::remove_file(&f) {
            eprintln!("tb-bootmenu: cannot consume bootmenu.once: {err}");
            return None;
        }
        // SAFETY: plain syscall.
        unsafe { libc::sync() };
        Some(v)
    });
    if let Some(once) = once {
        let pick = entries.iter().position(|e| e.id == once).or_else(|| {
            entries::adhoc(&once, card.as_deref()?).map(|e| {
                entries.push(e);
                entries.len() - 1
            })
        });
        if let Some(i) = pick {
            show_starting(&mut Out::follow(None), &entries, &st, i);
            return act(&entries[i], card.as_deref());
        }
        eprintln!("tb-bootmenu: bootmenu.once names no entry: {once}");
    }

    let default = default_index(&entries, &st);
    let mut cur = default;
    let mut settings: Option<usize> = None;
    let mut inputs = Inputs { files: Vec::new() };
    inputs.rescan();
    let gfx = Graphics::enter();
    let mut out = Out::follow(None);
    let ui = ui::Renderer::new();
    let debug_session = st.debug;
    let has_card_entry = entries.iter().any(entries::on_card);
    let mut left = (st.timeout > 0 && (!debug_session || has_card_entry)).then_some(st.timeout);
    let n_main = entries.len() + 1; // tiles + the settings button
    let n_settings = settings_rows(&entries, &st).len();
    let mut hits = ui::Hits::new();
    let (mut fw, mut fh) = (1.0f32, 1.0f32);
    let chosen = loop {
        // A serial operator can hold this boot and choose a loaded entry
        // without rebooting or writing to a missing/read-only SD card.
        if debug_session {
            if Path::new("/run/stay").exists() {
                left = None;
            }
            let request = Path::new("/run/bootmenu.once");
            if let Ok(id) = fs::read_to_string(request) {
                fs::remove_file(request)?;
                if let Some(i) = entries.iter().position(|e| e.id == id.trim()) {
                    break i;
                }
                eprintln!("tb-bootmenu: unknown serial choice");
            }
        }
        // simplefb, or KMS if /init loaded the display driver under the menu
        out = Out::follow(out);
        inputs.rescan();
        let drawn = out.is_some();
        if let Some(o) = out.as_mut() {
            let status = left.map(|s| format!("{s} 秒后启动 {}", entries[default].title)).unwrap_or_default();
            let f = Frame { entries: &entries, st: &st, settings, cur, status };
            hits = o.draw(&ui, &f);
            let (w, h) = o.size();
            (fw, fh) = (w as f32, h as f32);
        }
        let k = match inputs.wait(Duration::from_secs(1)) {
            // a tap focuses what it hits and selects it, like the power key
            Some(Key::Tap(u, v)) => {
                let (x, y) = (u * fw, v * fh);
                match hits.iter().find(|h| h.contains(x, y)).map(|h| h.target) {
                    Some(ui::Target::Prev) => Some(Key::PrevPage),
                    Some(ui::Target::Next) => Some(Key::NextPage),
                    Some(ui::Target::Item(i)) => {
                        match settings.as_mut() {
                            Some(r) => *r = i,
                            None => cur = i,
                        }
                        Some(Key::Select)
                    }
                    None => continue,
                }
            }
            k => k,
        };
        let Some(k) = k else {
            inputs.rescan();
            // count only seconds the menu was on the screen: nobody can choose from a dark one
            if let (Some(s), true) = (left.as_mut(), drawn) {
                *s -= 1;
                if *s == 0 {
                    break default;
                }
            }
            continue;
        };
        left = None;
        match (settings, k) {
            (None, Key::Up) => cur = (cur + n_main - 1) % n_main,
            (None, Key::Down) => cur = (cur + 1) % n_main,
            (None, Key::Select) if cur == entries.len() => settings = Some(0),
            (None, Key::Select) => break cur,
            (None, Key::PrevPage | Key::NextPage) => {
                let page = ui::page_size(fw, fh);
                let item = cur.min(entries.len() - 1);
                cur = if k == Key::PrevPage { item.saturating_sub(page) } else { (item + page).min(entries.len() - 1) };
            }
            (Some(r), Key::Up | Key::PrevPage) => settings = Some((r + n_settings - 1) % n_settings),
            (Some(r), Key::Down | Key::NextPage) => settings = Some((r + 1) % n_settings),
            (_, Key::Tap(..)) => unreachable!("taps become selects"),
            (Some(r), Key::Select) => {
                match r {
                    0 => {
                        let ch = default_choices(&entries);
                        let i = ch.iter().position(|c| *c == st.default).map_or(0, |i| (i + 1) % ch.len());
                        st.default = ch[i].clone();
                    }
                    1 => {
                        let i = state::TIMEOUTS.iter().position(|&t| t == st.timeout).map_or(0, |i| (i + 1) % state::TIMEOUTS.len());
                        st.timeout = state::TIMEOUTS[i];
                    }
                    2 => st.theme = st.theme.next(),
                    3 => st.debug = !st.debug,
                    _ => {
                        settings = None;
                        continue;
                    }
                }
                st.save(r == 3);
            }
        }
    };
    show_starting(&mut out, &entries, &st, chosen);
    drop(out);
    if matches!(entries[chosen].action, Action::Kexec { .. } | Action::BootImg { .. }) {
        // The console comes back: the kernel's last lines are all there is to see if the start fails.
        drop(gfx);
        return act(&entries[chosen], card.as_deref());
    }
    act(&entries[chosen], card.as_deref())
}

fn show_starting(out: &mut Option<Out>, entries: &[Entry], st: &State, i: usize) {
    if let Some(o) = out.as_mut() {
        let f = Frame { entries, st, settings: None, cur: i, status: format!("正在启动 {}", entries[i].title) };
        o.draw(&ui::Renderer::new(), &f);
    }
}

fn render_file(args: &[String]) -> io::Result<()> {
    let [out, w, h, rest @ ..] = args else { return Err(bad("render OUT.ppm W H [options]")) };
    let (w, h): (u32, u32) = (w.parse().map_err(|_| bad("W"))?, h.parse().map_err(|_| bad("H"))?);
    let card = opt_value(rest, "--card").map(PathBuf::from);
    let theme = if opt_value(rest, "--theme").as_deref() == Some("light") { Theme::Light } else { Theme::Dark };
    let mut st = State::preview(theme);
    st.debug = rest.iter().any(|a| a == "--debug");
    let (entries, problems) = entries::load(card.as_deref());
    if !problems.is_empty() {
        return Err(bad(&problems.join("; ")));
    }
    let focus = opt_value(rest, "--focus").and_then(|v| v.parse().ok());
    let settings = rest.iter().any(|a| a == "--settings").then(|| focus.unwrap_or(0));
    let cur = focus.unwrap_or_else(|| default_index(&entries, &st));
    let status = if focus.is_some() || (st.debug && !entries.iter().any(entries::on_card)) {
        String::new()
    } else {
        format!("{} 秒后启动 {}", st.timeout, entries[default_index(&entries, &st)].title)
    };
    let f = Frame { entries: &entries, st: &st, settings, cur, status };
    let pm = ui::Renderer::new()
        .render(&f.svg(w, h, Some(&ui::Battery { percent: 78, charging: true })).0, w, h)
        .ok_or_else(|| bad("render failed"))?;
    let mut file = File::create(out)?;
    write!(file, "P6\n{w} {h}\n255\n")?;
    let rgb: Vec<u8> = pm.data().chunks_exact(4).flat_map(|c| [c[0], c[1], c[2]]).collect();
    file.write_all(&rgb)
}

fn reboot(reason: Option<&str>) -> io::Result<()> {
    if reason.is_none() {
        bcb::clear(); // or the bootloader brings us back here
    }
    // SAFETY: plain syscalls; reboot() does not return on success.
    unsafe {
        libc::sync();
        match reason {
            Some(r) => {
                let r = CString::new(r).map_err(|_| bad("reason"))?;
                libc::syscall(
                    libc::SYS_reboot,
                    libc::LINUX_REBOOT_MAGIC1,
                    libc::LINUX_REBOOT_MAGIC2,
                    libc::LINUX_REBOOT_CMD_RESTART2,
                    r.as_ptr(),
                );
            }
            None => {
                libc::reboot(libc::LINUX_REBOOT_CMD_RESTART);
            }
        }
    }
    Err(io::Error::last_os_error())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("menu") => menu(&args[1..]),
        Some("debug") if args.len() == 2 => State::debug_command(&args[1]).map(|on| println!("{}", if on { "on" } else { "off" })),
        Some("render") => render_file(&args[1..]),
        Some("reboot") => reboot(args.get(1).map(String::as_str)),
        Some("poweroff") => {
            // SAFETY: as in reboot().
            unsafe {
                libc::sync();
                libc::reboot(libc::LINUX_REBOOT_CMD_POWER_OFF);
            }
            Err(io::Error::last_os_error())
        }
        Some(c @ ("kexec" | "kexec-plan")) if args.len() == if c == "kexec" { 5 } else { 6 } => {
            let opt = |a: &String| (a != "-").then(|| PathBuf::from(a));
            let (dtb, initrd, cmd) = (opt(&args[2]), opt(&args[3]), opt(&args[4]));
            let is_bootimg = File::open(&args[1]).and_then(|mut f| {
                let mut m = [0u8; 8];
                f.read_exact(&mut m).map(|()| &m == bootimg::MAGIC)
            });
            let options = cmd.map(fs::read_to_string).transpose().map(|c| c.unwrap_or_default().trim().to_owned());
            is_bootimg
                .and_then(|is| {
                    let options = options?;
                    if is {
                        let mut p = payload(&Action::BootImg { img: PathBuf::from(&args[1]), dtb, options })?;
                        if let Some(i) = initrd {
                            p.initrd = Some(fs::read(i)?);
                        }
                        Ok(p)
                    } else {
                        payload(&Action::Kexec { linux: PathBuf::from(&args[1]), initrd, dtb, options })
                    }
                })
                .and_then(|p| kexec::start(p, None, args.get(5).map(Path::new)))
        }
        _ => Err(bad("usage: tb-bootmenu menu|debug|render|reboot|poweroff|kexec ... (see source header)")),
    };
    if let Err(e) = r {
        eprintln!("tb-bootmenu: {e}");
        std::process::exit(1);
    }
}
