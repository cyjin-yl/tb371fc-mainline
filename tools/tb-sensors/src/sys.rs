// SPDX-License-Identifier: AGPL-3.0-only
//! The few system calls std does not have: QRTR sockets, poll and uinput.

use std::ffi::{c_int, c_ulong, c_void};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

const AF_QIPCRTR: u16 = 42;
const SOCK_DGRAM: c_int = 2;
const SOCK_CLOEXEC: c_int = 0o2000000;
const POLLIN: i16 = 1;
const PORT_CTRL: u32 = 0xffff_fffe;
const CTRL_NEW_SERVER: u32 = 4;
const CTRL_DEL_SERVER: u32 = 5;
const CTRL_NEW_LOOKUP: u32 = 10;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Addr {
    family: u16,
    pub node: u32,
    pub port: u32,
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn getsockname(fd: c_int, addr: *mut Addr, len: *mut u32) -> c_int;
    fn sendto(fd: c_int, buf: *const c_void, len: usize, flags: c_int, to: *const Addr, tolen: u32) -> isize;
    fn recvfrom(fd: c_int, buf: *mut c_void, len: usize, flags: c_int, from: *mut Addr, fromlen: *mut u32) -> isize;
    fn poll(fds: *mut PollFd, n: c_ulong, timeout_ms: c_int) -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
}

fn check(r: isize) -> io::Result<usize> {
    usize::try_from(r).map_err(|_| io::Error::last_os_error())
}

pub enum Packet<'a> {
    ServerUp(Addr),
    ServerDown(Addr),
    Data(Addr, &'a [u8]),
    Timeout,
}

/// A QRTR socket that is told when one service comes and goes.
pub struct Qrtr {
    fd: OwnedFd,
    buf: Box<[u8; 16384]>,
}

impl Qrtr {
    pub fn watch(service: u32) -> io::Result<Qrtr> {
        let fd = check(unsafe { socket(AF_QIPCRTR.into(), SOCK_DGRAM | SOCK_CLOEXEC, 0) } as isize)?;
        let q = Qrtr { fd: unsafe { OwnedFd::from_raw_fd(fd as c_int) }, buf: Box::new([0; 16384]) };
        let mut own = Addr::default();
        let mut len = size_of::<Addr>() as u32;
        check(unsafe { getsockname(q.fd.as_raw_fd(), &mut own, &mut len) } as isize)?;
        let mut pkt = [0; 20];
        pkt[..4].copy_from_slice(&CTRL_NEW_LOOKUP.to_le_bytes());
        pkt[4..8].copy_from_slice(&service.to_le_bytes());
        q.send(Addr { port: PORT_CTRL, ..own }, &pkt)?;
        Ok(q)
    }

    pub fn send(&self, to: Addr, data: &[u8]) -> io::Result<()> {
        let (ptr, len) = (data.as_ptr().cast(), size_of::<Addr>() as u32);
        check(unsafe { sendto(self.fd.as_raw_fd(), ptr, data.len(), 0, &to, len) })?;
        Ok(())
    }

    /// Sleeps until a packet arrives, or for at most `limit`.
    pub fn next(&mut self, limit: Option<Duration>) -> io::Result<Packet<'_>> {
        let ms = limit.map_or(-1, |d| d.as_millis().min(i32::MAX as u128) as c_int);
        let mut p = PollFd { fd: self.fd.as_raw_fd(), events: POLLIN, revents: 0 };
        loop {
            match check(unsafe { poll(&mut p, 1, ms) } as isize) {
                Ok(0) => return Ok(Packet::Timeout),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
            let mut from = Addr::default();
            let mut len = size_of::<Addr>() as u32;
            let (ptr, cap) = (self.buf.as_mut_ptr().cast(), self.buf.len());
            let n = check(unsafe { recvfrom(self.fd.as_raw_fd(), ptr, cap, 0, &mut from, &mut len) })?;
            if from.port != PORT_CTRL {
                return Ok(Packet::Data(from, &self.buf[..n]));
            }
            if n < 20 {
                continue;
            }
            let word = |i: usize| u32::from_le_bytes(self.buf[i * 4..i * 4 + 4].try_into().unwrap());
            let server = Addr { family: AF_QIPCRTR, node: word(3), port: word(4) };
            match word(0) {
                // All zero marks the end of the initial list.
                CTRL_NEW_SERVER if word(1) != 0 => return Ok(Packet::ServerUp(server)),
                CTRL_DEL_SERVER => return Ok(Packet::ServerDown(server)),
                _ => {}
            }
        }
    }
}

const EV_SYN: u16 = 0;
const EV_SW: u16 = 5;
const SW_LID: u16 = 0;
const UI_SET_EVBIT: c_ulong = 0x4004_5564;
const UI_SET_SWBIT: c_ulong = 0x4004_556d;
const UI_DEV_SETUP: c_ulong = 0x405c_5503;
const UI_DEV_CREATE: c_ulong = 0x5501;
const BUS_HOST: u16 = 0x19;

/// An input device with a lid switch. It disappears with this value (or this process),
/// so a stopped daemon never leaves the lid "closed".
pub struct LidSwitch(File);

impl LidSwitch {
    pub fn new() -> io::Result<LidSwitch> {
        let f = File::options().write(true).open("/dev/uinput")?;
        let fd = f.as_raw_fd();
        // struct uinput_setup: input_id, name[80], ff_effects_max
        let mut setup = [0u8; 92];
        setup[..2].copy_from_slice(&BUS_HOST.to_ne_bytes());
        let name = b"TB371FC cover switch";
        setup[8..8 + name.len()].copy_from_slice(name);
        unsafe {
            check(ioctl(fd, UI_SET_EVBIT, c_int::from(EV_SW)) as isize)?;
            check(ioctl(fd, UI_SET_SWBIT, c_int::from(SW_LID)) as isize)?;
            check(ioctl(fd, UI_DEV_SETUP, setup.as_ptr()) as isize)?;
            check(ioctl(fd, UI_DEV_CREATE) as isize)?;
        }
        Ok(LidSwitch(f))
    }

    pub fn set(&mut self, closed: bool) -> io::Result<()> {
        // struct input_event: the kernel fills in the 16 bytes of time.
        let mut ev = [0u8; 48];
        ev[16..18].copy_from_slice(&EV_SW.to_ne_bytes());
        ev[18..20].copy_from_slice(&SW_LID.to_ne_bytes());
        ev[20..24].copy_from_slice(&i32::from(closed).to_ne_bytes());
        ev[40..42].copy_from_slice(&EV_SYN.to_ne_bytes());
        self.0.write_all(&ev)
    }
}
