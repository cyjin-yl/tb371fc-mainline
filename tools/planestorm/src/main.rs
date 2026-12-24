// SPDX-License-Identifier: AGPL-3.0-only
//! planestorm: DRM atomic plane-churn stress for the TB371FC display hang hunt.
//!
//! Every frame it allocates fresh dumb buffers of random size, enables a random
//! subset of planes at random positions and sizes (some wider than one layer
//! mixer, some scaled), commits non-blocking with a flip event, waits for the
//! event and frees the previous frame's buffers. This mimics what rapid tab
//! switching in a browser does to the display pipeline, only harder.
//!
//! No dependencies: raw ioctls through the C library.
//! Usage: planestorm [seconds] [max_overlays]

use std::ffi::CString;
use std::mem::size_of;
use std::os::raw::{c_int, c_ulong, c_void};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn open(path: *const std::os::raw::c_char, flags: c_int, ...) -> c_int;
    fn ioctl(fd: c_int, req: c_ulong, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn __errno_location() -> *mut c_int;
}

const O_RDWR: c_int = 2;
const O_CLOEXEC: c_int = 0o2000000;
const PROT_RW: c_int = 3;
const MAP_SHARED: c_int = 1;

const fn iowr(nr: u32, size: usize) -> c_ulong {
    ((3u32 << 30) | ((size as u32) << 16) | ((b'd' as u32) << 8) | nr) as c_ulong
}
const fn iow(nr: u32, size: usize) -> c_ulong {
    ((1u32 << 30) | ((size as u32) << 16) | ((b'd' as u32) << 8) | nr) as c_ulong
}

#[repr(C)]
#[derive(Default)]
struct ClientCap { cap: u64, val: u64 }
#[repr(C)]
#[derive(Default)]
struct CardRes {
    fb_ptr: u64, crtc_ptr: u64, conn_ptr: u64, enc_ptr: u64,
    n_fbs: u32, n_crtcs: u32, n_conns: u32, n_encs: u32,
    min_w: u32, max_w: u32, min_h: u32, max_h: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ModeInfo {
    clock: u32,
    hd: u16, hss: u16, hse: u16, ht: u16, hskew: u16,
    vd: u16, vss: u16, vse: u16, vt: u16, vscan: u16,
    vrefresh: u32, flags: u32, typ: u32, name: [u8; 32],
}
#[repr(C)]
#[derive(Default)]
struct GetConnector {
    enc_ptr: u64, modes_ptr: u64, props_ptr: u64, vals_ptr: u64,
    n_modes: u32, n_props: u32, n_encs: u32,
    enc_id: u32, conn_id: u32, conn_type: u32, conn_type_id: u32,
    connection: u32, mm_w: u32, mm_h: u32, subpixel: u32, pad: u32,
}
#[repr(C)]
#[derive(Default)]
struct PlaneRes { ptr: u64, n: u32 }
#[repr(C)]
#[derive(Default)]
struct GetPlane { id: u32, crtc: u32, fb: u32, possible_crtcs: u32, gamma: u32, n_fmts: u32, fmt_ptr: u64 }
#[repr(C)]
#[derive(Default)]
struct ObjProps { props_ptr: u64, vals_ptr: u64, n: u32, obj: u32, typ: u32 }
#[repr(C)]
#[derive(Default)]
struct GetProp { vals_ptr: u64, enum_ptr: u64, id: u32, flags: u32, name: [u8; 32], n_vals: u32, n_enums: u32 }
#[repr(C)]
#[derive(Default)]
struct CreateBlob { data: u64, len: u32, id: u32 }
#[repr(C)]
#[derive(Default)]
struct CreateDumb { h: u32, w: u32, bpp: u32, flags: u32, handle: u32, pitch: u32, size: u64 }
#[repr(C)]
#[derive(Default)]
struct MapDumb { handle: u32, pad: u32, off: u64 }
#[repr(C)]
#[derive(Default)]
struct FbCmd2 { id: u32, w: u32, h: u32, fmt: u32, flags: u32, handles: [u32; 4], pitches: [u32; 4], offs: [u32; 4], mods: [u64; 4] }
#[repr(C)]
#[derive(Default)]
struct Atomic { flags: u32, n_objs: u32, objs: u64, n_props: u64, props: u64, vals: u64, reserved: u64, user: u64 }

const SET_CLIENT_CAP: c_ulong = iow(0x0d, size_of::<ClientCap>());
const GETRESOURCES: c_ulong = iowr(0xa0, size_of::<CardRes>());
const GETCONNECTOR: c_ulong = iowr(0xa7, size_of::<GetConnector>());
const GETPROPERTY: c_ulong = iowr(0xaa, size_of::<GetProp>());
const RMFB: c_ulong = iowr(0xaf, size_of::<u32>());
const CREATE_DUMB: c_ulong = iowr(0xb2, size_of::<CreateDumb>());
const MAP_DUMB: c_ulong = iowr(0xb3, size_of::<MapDumb>());
const DESTROY_DUMB: c_ulong = iowr(0xb4, size_of::<u32>());
const GETPLANERES: c_ulong = iowr(0xb5, size_of::<PlaneRes>());
const GETPLANE: c_ulong = iowr(0xb6, size_of::<GetPlane>());
const ADDFB2: c_ulong = iowr(0xb8, size_of::<FbCmd2>());
const OBJ_GETPROPS: c_ulong = iowr(0xb9, size_of::<ObjProps>());
const ATOMIC: c_ulong = iowr(0xbc, size_of::<Atomic>());
const CREATEBLOB: c_ulong = iowr(0xbd, size_of::<CreateBlob>());

const OBJ_CRTC: u32 = 0xcccc_cccc;
const OBJ_CONNECTOR: u32 = 0xc0c0_c0c0;
const OBJ_PLANE: u32 = 0xeeee_eeee;
const FLIP_EVENT: u32 = 0x01;
const NONBLOCK: u32 = 0x0200;
const ALLOW_MODESET: u32 = 0x0400;
const XR24: u32 = 0x3432_5258;
const AR24: u32 = 0x3432_5241;

fn errno() -> i32 { unsafe { *__errno_location() } }

fn io<T>(fd: c_int, req: c_ulong, arg: &mut T) -> Result<(), i32> {
    let r = unsafe { ioctl(fd, req, arg as *mut T) };
    if r == 0 { Ok(()) } else { Err(errno()) }
}

fn props(fd: c_int, obj: u32, typ: u32) -> Vec<(String, u32, u64)> {
    let mut op = ObjProps { obj, typ, ..Default::default() };
    io(fd, OBJ_GETPROPS, &mut op).expect("obj props");
    let mut ids = vec![0u32; op.n as usize];
    let mut vals = vec![0u64; op.n as usize];
    op.props_ptr = ids.as_mut_ptr() as u64;
    op.vals_ptr = vals.as_mut_ptr() as u64;
    io(fd, OBJ_GETPROPS, &mut op).expect("obj props 2");
    ids.iter().zip(vals.iter()).map(|(&id, &v)| {
        let mut gp = GetProp { id, ..Default::default() };
        io(fd, GETPROPERTY, &mut gp).expect("get property");
        let end = gp.name.iter().position(|&c| c == 0).unwrap_or(32);
        (String::from_utf8_lossy(&gp.name[..end]).into_owned(), id, v)
    }).collect()
}

fn pid(p: &[(String, u32, u64)], name: &str) -> u32 {
    p.iter().find(|x| x.0 == name).map(|x| x.1).unwrap_or_else(|| panic!("no property {name}"))
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 }
    fn range(&mut self, lo: u32, hi: u32) -> u32 { lo + (self.next() % (hi - lo + 1) as u64) as u32 }
}

struct Buf { handle: u32, fb: u32 }

fn new_buf(fd: c_int, w: u32, h: u32, fmt: u32, fill: u32) -> Option<Buf> {
    let mut cd = CreateDumb { w, h, bpp: 32, ..Default::default() };
    io(fd, CREATE_DUMB, &mut cd).ok()?;
    let mut md = MapDumb { handle: cd.handle, ..Default::default() };
    if io(fd, MAP_DUMB, &mut md).is_ok() {
        let p = unsafe { mmap(std::ptr::null_mut(), cd.size as usize, PROT_RW, MAP_SHARED, fd, md.off as i64) };
        if p as isize != -1 {
            let px = unsafe { std::slice::from_raw_parts_mut(p as *mut u32, cd.size as usize / 4) };
            for (i, v) in px.iter_mut().enumerate() { *v = fill ^ (i as u32 & 0xff); }
            unsafe { munmap(p, cd.size as usize) };
        }
    }
    let mut fc = FbCmd2 { w, h, fmt, ..Default::default() };
    fc.handles[0] = cd.handle;
    fc.pitches[0] = cd.pitch;
    if io(fd, ADDFB2, &mut fc).is_err() {
        let mut hd = cd.handle;
        let _ = io(fd, DESTROY_DUMB, &mut hd);
        return None;
    }
    Some(Buf { handle: cd.handle, fb: fc.id })
}

fn free_buf(fd: c_int, b: Buf) {
    let mut id = b.fb;
    let _ = io(fd, RMFB, &mut id);
    let mut h = b.handle;
    let _ = io(fd, DESTROY_DUMB, &mut h);
}

#[derive(Default)]
struct Req { objs: Vec<u32>, counts: Vec<u32>, props: Vec<u32>, vals: Vec<u64> }
impl Req {
    fn obj(&mut self, id: u32, pv: &[(u32, u64)]) {
        self.objs.push(id);
        self.counts.push(pv.len() as u32);
        for &(p, v) in pv { self.props.push(p); self.vals.push(v); }
    }
    fn commit(&self, fd: c_int, flags: u32) -> Result<(), i32> {
        let mut a = Atomic {
            flags, n_objs: self.objs.len() as u32,
            objs: self.objs.as_ptr() as u64, n_props: self.counts.as_ptr() as u64,
            props: self.props.as_ptr() as u64, vals: self.vals.as_ptr() as u64, ..Default::default()
        };
        io(fd, ATOMIC, &mut a)
    }
}

struct PlaneP { id: u32, primary: bool, fb: u32, crtc: u32, sx: u32, sy: u32, sw: u32, sh: u32, cx: u32, cy: u32, cw: u32, ch: u32 }

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(300);
    let max_ov: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(6);

    let path = CString::new("/dev/dri/card0").unwrap();
    let fd = unsafe { open(path.as_ptr(), O_RDWR | O_CLOEXEC) };
    assert!(fd >= 0, "open card0: errno {}", errno());
    io(fd, SET_CLIENT_CAP, &mut ClientCap { cap: 2, val: 1 }).expect("universal planes");
    io(fd, SET_CLIENT_CAP, &mut ClientCap { cap: 3, val: 1 }).expect("atomic");

    let mut res = CardRes::default();
    io(fd, GETRESOURCES, &mut res).expect("resources");
    let mut crtcs = vec![0u32; res.n_crtcs as usize];
    let mut conns = vec![0u32; res.n_conns as usize];
    res.crtc_ptr = crtcs.as_mut_ptr() as u64;
    res.conn_ptr = conns.as_mut_ptr() as u64;
    res.n_fbs = 0;
    res.n_encs = 0;
    io(fd, GETRESOURCES, &mut res).expect("resources 2");

    // First connected connector with modes (the DSI panel); its preferred mode.
    let (conn, mode) = conns.iter().find_map(|&c| {
        let mut gc = GetConnector { conn_id: c, ..Default::default() };
        io(fd, GETCONNECTOR, &mut gc).ok()?;
        if gc.connection != 1 || gc.n_modes == 0 { return None; }
        let mut modes = vec![ModeInfo::default(); gc.n_modes as usize];
        let mut gc2 = GetConnector { conn_id: c, n_modes: gc.n_modes, modes_ptr: modes.as_mut_ptr() as u64, ..Default::default() };
        io(fd, GETCONNECTOR, &mut gc2).ok()?;
        Some((c, modes[0]))
    }).expect("no connected connector");
    let crtc = crtcs[0];
    let (w, h) = (mode.hd as u32, mode.vd as u32);
    eprintln!("planestorm: connector {conn} crtc {crtc} mode {w}x{h}@{} for {secs}s, up to {max_ov} overlays", mode.vrefresh);

    let mut blob = CreateBlob { data: &mode as *const ModeInfo as u64, len: size_of::<ModeInfo>() as u32, id: 0 };
    io(fd, CREATEBLOB, &mut blob).expect("mode blob");

    let cp = props(fd, crtc, OBJ_CRTC);
    let kp = props(fd, conn, OBJ_CONNECTOR);

    let mut pr = PlaneRes::default();
    io(fd, GETPLANERES, &mut pr).expect("plane res");
    let mut pids = vec![0u32; pr.n as usize];
    pr.ptr = pids.as_mut_ptr() as u64;
    io(fd, GETPLANERES, &mut pr).expect("plane res 2");
    let crtc_idx = crtcs.iter().position(|&c| c == crtc).unwrap() as u32;
    let mut planes: Vec<PlaneP> = pids.iter().filter_map(|&p| {
        let mut gp = GetPlane { id: p, ..Default::default() };
        io(fd, GETPLANE, &mut gp).ok()?;
        if gp.possible_crtcs & (1 << crtc_idx) == 0 { return None; }
        let pp = props(fd, p, OBJ_PLANE);
        let typ = pp.iter().find(|x| x.0 == "type").map(|x| x.2).unwrap_or(0);
        Some(PlaneP {
            id: p, primary: typ == 1,
            fb: pid(&pp, "FB_ID"), crtc: pid(&pp, "CRTC_ID"),
            sx: pid(&pp, "SRC_X"), sy: pid(&pp, "SRC_Y"), sw: pid(&pp, "SRC_W"), sh: pid(&pp, "SRC_H"),
            cx: pid(&pp, "CRTC_X"), cy: pid(&pp, "CRTC_Y"), cw: pid(&pp, "CRTC_W"), ch: pid(&pp, "CRTC_H"),
        })
    }).collect();
    planes.sort_by_key(|p| !p.primary);
    assert!(planes.first().map(|p| p.primary).unwrap_or(false), "no primary plane");
    eprintln!("planestorm: {} planes usable ({} overlays)", planes.len(), planes.len() - 1);

    let set = |r: &mut Req, p: &PlaneP, fb: u32, bw: u32, bh: u32, x: i32, y: i32, cw: u32, ch: u32| {
        r.obj(p.id, &[
            (p.fb, fb as u64), (p.crtc, crtc as u64),
            (p.sx, 0), (p.sy, 0), (p.sw, (bw as u64) << 16), (p.sh, (bh as u64) << 16),
            (p.cx, x as i64 as u64), (p.cy, y as i64 as u64), (p.cw, cw as u64), (p.ch, ch as u64),
        ]);
    };
    let off = |r: &mut Req, p: &PlaneP| r.obj(p.id, &[(p.fb, 0), (p.crtc, 0)]);

    // Modeset with a full-screen primary.
    let first = new_buf(fd, w, h, XR24, 0x0020_4060).expect("first buffer");
    let mut r = Req::default();
    r.obj(conn, &[(pid(&kp, "CRTC_ID"), crtc as u64)]);
    r.obj(crtc, &[(pid(&cp, "MODE_ID"), blob.id as u64), (pid(&cp, "ACTIVE"), 1)]);
    set(&mut r, &planes[0], first.fb, w, h, 0, 0, w, h);
    for p in &planes[1..] { off(&mut r, p); }
    r.commit(fd, ALLOW_MODESET).expect("modeset");

    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    let mut rng = Rng(seed | 1);
    let mut live: Vec<Buf> = vec![first];
    let start = Instant::now();
    let (mut frames, mut rejected) = (0u64, 0u64);
    let mut last_report = Instant::now();
    let mut ev = [0u8; 256];
    while start.elapsed() < Duration::from_secs(secs) {
        let mut next: Vec<Buf> = Vec::new();
        let mut r = Req::default();
        let pfill = 0x0020_2020u32;
        let Some(prim) = new_buf(fd, w, h, XR24, pfill) else { continue };
        set(&mut r, &planes[0], prim.fb, w, h, 0, 0, w, h);
        next.push(prim);
        let n = rng.range(0, max_ov.min(planes.len() - 1) as u32) as usize;
        for (i, p) in planes[1..].iter().enumerate() {
            if i >= n { off(&mut r, p); continue; }
            // Sizes from small tiles up to wider than one mixer (2560).
            let bw = rng.range(64, w);
            let bh = rng.range(64, h);
            let fmt = if rng.next() & 1 == 0 { XR24 } else { AR24 };
            let Some(b) = new_buf(fd, bw, bh, fmt, 0x0028_2828) else { off(&mut r, p); continue };
            // Mostly 1:1, sometimes scaled within 1/2..2x.
            let (cw, ch) = match rng.next() % 4 {
                0 => ((bw / 2).max(32), (bh / 2).max(32)),
                1 => ((bw * 2).min(w), (bh * 2).min(h)),
                _ => (bw, bh),
            };
            let x = rng.range(0, w - cw) as i32;
            let y = rng.range(0, h - ch) as i32;
            set(&mut r, p, b.fb, bw, bh, x, y, cw, ch);
            next.push(b);
        }
        match r.commit(fd, NONBLOCK | FLIP_EVENT) {
            Ok(()) => {
                unsafe { read(fd, ev.as_mut_ptr() as *mut c_void, ev.len()) };
                for b in live.drain(..) { free_buf(fd, b); }
                live = next;
                frames += 1;
            }
            Err(_) => {
                rejected += 1;
                for b in next { free_buf(fd, b); }
            }
        }
        if last_report.elapsed() >= Duration::from_secs(10) {
            last_report = Instant::now();
            eprintln!("planestorm: {:.0}s frames {frames} rejected {rejected}", start.elapsed().as_secs_f64());
        }
    }
    eprintln!("planestorm: done, frames {frames} rejected {rejected}");
    for b in live { free_buf(fd, b); }
}
