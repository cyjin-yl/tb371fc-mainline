//! A KMS output for the menu once the msm display driver is up: a dumb
//! buffer scanned out on the connected connector's CRTC.
//!
//! The touch panel is a DRM panel follower, so touch exists only after msm
//! takes the display over from simplefb. msm's fbdev can't be mmapped for
//! drawing ("Framebuffer is not in virtual address space"), so the menu talks
//! to KMS directly with the legacy ioctls (no libdrm): GETRESOURCES,
//! GETCONNECTOR, GETENCODER, GETCRTC, CREATE_DUMB, ADDFB, MAP_DUMB, SETCRTC
//! and DIRTYFB (for command-mode panels; a no-op otherwise).
//!
//! The first modeset after msm probes leaves this panel black although the
//! connector reads enabled (docs/research/direct-abl-boot-20261216.md, r30).
//! One disable/enable cycle cures it; the menu does it once when it takes
//! over, and leaves `/run/display.primed` so /init skips its fbdev cycle.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::time::Duration;

use super::bad;

const fn iowr(nr: u64, size: usize) -> u64 {
    (3 << 30) | ((size as u64) << 16) | (0x64 << 8) | nr
}

#[repr(C)]
#[derive(Default)]
struct CardRes {
    fbs: u64,
    crtcs: u64,
    connectors: u64,
    encoders: u64,
    n_fbs: u32,
    n_crtcs: u32,
    n_connectors: u32,
    n_encoders: u32,
    min_w: u32,
    max_w: u32,
    min_h: u32,
    max_h: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ModeInfo {
    clock: u32,
    h: [u16; 5],
    v: [u16; 5],
    vrefresh: u32,
    flags: u32,
    ty: u32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
struct GetConnector {
    encoders: u64,
    modes: u64,
    props: u64,
    prop_values: u64,
    n_modes: u32,
    n_props: u32,
    n_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_w: u32,
    mm_h: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct GetEncoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Default)]
struct Crtc {
    set_connectors: u64,
    n_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: ModeInfo,
}

#[repr(C)]
#[derive(Default)]
struct CreateDumb {
    h: u32,
    w: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
#[derive(Default)]
struct FbCmd {
    fb_id: u32,
    w: u32,
    h: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

#[repr(C)]
#[derive(Default)]
struct MapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

#[repr(C)]
#[derive(Default)]
struct Dirty {
    fb_id: u32,
    flags: u32,
    color: u32,
    n_clips: u32,
    clips: u64,
}

const GETRESOURCES: u64 = iowr(0xA0, size_of::<CardRes>());
const GETCRTC: u64 = iowr(0xA1, size_of::<Crtc>());
const SETCRTC: u64 = iowr(0xA2, size_of::<Crtc>());
const GETENCODER: u64 = iowr(0xA6, size_of::<GetEncoder>());
const GETCONNECTOR: u64 = iowr(0xA7, size_of::<GetConnector>());
const ADDFB: u64 = iowr(0xAE, size_of::<FbCmd>());
const DIRTYFB: u64 = iowr(0xB1, size_of::<Dirty>());
const CREATE_DUMB: u64 = iowr(0xB2, size_of::<CreateDumb>());
const MAP_DUMB: u64 = iowr(0xB3, size_of::<MapDumb>());
const SET_MASTER: u64 = 0x641e; // _IO('d', 0x1e)
const MODE_TYPE_PREFERRED: u32 = 1 << 3;

fn ioctl<T>(f: &File, req: u64, arg: &mut T) -> io::Result<()> {
    loop {
        // SAFETY: each request number above is built from the size of the
        // #[repr(C)] struct passed with it, matching include/uapi/drm.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), req as _, arg as *mut T) };
        if r == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) {
            return Err(e);
        }
    }
}

pub struct Drm {
    file: File,
    map: *mut u8,
    len: usize,
    pub w: usize,
    pub h: usize,
    pub stride: usize,
    fb_id: u32,
}

impl Drm {
    /// Takes over the display: false-y errors mean "not ready yet" (no card,
    /// no connected connector), so the caller simply tries again later.
    pub fn open() -> io::Result<Drm> {
        let file = OpenOptions::new().read(true).write(true).open("/dev/dri/card0")?;
        // the first opener is master already; this only fails if someone else is
        let mut nothing = 0u32;
        let _ = ioctl(&file, SET_MASTER, &mut nothing);

        let mut res = CardRes::default();
        ioctl(&file, GETRESOURCES, &mut res)?;
        let mut conns = vec![0u32; res.n_connectors as usize];
        let mut crtcs = vec![0u32; res.n_crtcs as usize];
        let mut res2 = CardRes {
            connectors: conns.as_mut_ptr() as u64,
            crtcs: crtcs.as_mut_ptr() as u64,
            n_connectors: res.n_connectors,
            n_crtcs: res.n_crtcs,
            ..Default::default()
        };
        ioctl(&file, GETRESOURCES, &mut res2)?;

        for &id in &conns {
            let mut c = GetConnector { connector_id: id, ..Default::default() };
            ioctl(&file, GETCONNECTOR, &mut c)?;
            if c.connection != 1 || c.n_modes == 0 {
                continue;
            }
            let mut modes = vec![ModeInfo::default(); c.n_modes as usize];
            let mut encs = vec![0u32; c.n_encoders as usize];
            let mut c2 = GetConnector {
                connector_id: id,
                modes: modes.as_mut_ptr() as u64,
                n_modes: c.n_modes,
                encoders: encs.as_mut_ptr() as u64,
                n_encoders: c.n_encoders,
                ..Default::default()
            };
            ioctl(&file, GETCONNECTOR, &mut c2)?;
            modes.truncate(c2.n_modes.min(c.n_modes) as usize);

            // the CRTC: the encoder's current one, else the first it can drive
            let enc_id = if c2.encoder_id != 0 { c2.encoder_id } else { *encs.first().ok_or_else(|| bad("connector without encoder"))? };
            let mut e = GetEncoder { encoder_id: enc_id, ..Default::default() };
            ioctl(&file, GETENCODER, &mut e)?;
            let crtc_id = if e.crtc_id != 0 {
                e.crtc_id
            } else {
                *crtcs.iter().enumerate().find(|(i, _)| e.possible_crtcs >> i & 1 == 1).map(|(_, c)| c).ok_or_else(|| bad("no CRTC"))?
            };

            // keep the running mode (no refresh-rate switch), else the preferred one
            let mut cur = Crtc { crtc_id, ..Default::default() };
            ioctl(&file, GETCRTC, &mut cur)?;
            let mode = if cur.mode_valid == 1 {
                cur.mode
            } else {
                *modes.iter().find(|m| m.ty & MODE_TYPE_PREFERRED != 0).or(modes.first()).ok_or_else(|| bad("no mode"))?
            };
            let (w, h) = (mode.h[0] as u32, mode.v[0] as u32);

            let mut dumb = CreateDumb { w, h, bpp: 32, ..Default::default() };
            ioctl(&file, CREATE_DUMB, &mut dumb)?;
            let mut fb = FbCmd { w, h, pitch: dumb.pitch, bpp: 32, depth: 24, handle: dumb.handle, ..Default::default() };
            ioctl(&file, ADDFB, &mut fb)?;
            let mut md = MapDumb { handle: dumb.handle, ..Default::default() };
            ioctl(&file, MAP_DUMB, &mut md)?;
            let len = dumb.size as usize;
            // SAFETY: mapping the dumb buffer at the offset MAP_DUMB returned.
            let map = unsafe {
                libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, file.as_raw_fd(), md.offset as libc::off_t)
            };
            if map == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            // start dark rather than with whatever the buffer held
            // SAFETY: len bytes were just mapped.
            unsafe { std::ptr::write_bytes(map as *mut u8, 0, len) };

            let mut conn_id = id;
            let mut set = |fb_id: u32| {
                let mut s = Crtc {
                    set_connectors: &mut conn_id as *mut u32 as u64,
                    n_connectors: (fb_id != 0) as u32,
                    crtc_id,
                    fb_id,
                    mode_valid: (fb_id != 0) as u32,
                    mode,
                    ..Default::default()
                };
                ioctl(&file, SETCRTC, &mut s)
            };
            let primed = std::path::Path::new("/run/display.primed");
            if !primed.exists() {
                // the r30 cure: one full disable/enable of the panel
                set(0)?;
                std::thread::sleep(Duration::from_millis(500));
                let _ = File::create(primed);
            }
            set(fb.fb_id)?;
            eprintln!("tb-bootmenu drm: connector {id}, crtc {crtc_id}, {w}x{h}@{}, pitch {}", mode.vrefresh, dumb.pitch);
            return Ok(Drm { file, map: map.cast(), len, w: w as usize, h: h as usize, stride: dumb.pitch as usize, fb_id: fb.fb_id });
        }
        Err(bad("no connected display"))
    }

    /// The frame is in the buffer; tell a command-mode panel to fetch it.
    pub fn flush(&self) {
        let mut d = Dirty { fb_id: self.fb_id, ..Default::default() };
        let _ = ioctl(&self.file, DIRTYFB, &mut d);
    }

    pub fn row(&mut self, y: usize, w: usize) -> &mut [u32] {
        assert!(y < self.h && w <= self.w);
        // SAFETY: row y lies within the mapped buffer (stride * h <= len).
        unsafe { std::slice::from_raw_parts_mut(self.map.add(y * self.stride) as *mut u32, w) }
    }
}

impl Drop for Drm {
    fn drop(&mut self) {
        // SAFETY: unmapping what open() mapped; closing the card then drops
        // master, and the fbdev console (or the next system) takes over.
        unsafe { libc::munmap(self.map.cast(), self.len) };
    }
}
