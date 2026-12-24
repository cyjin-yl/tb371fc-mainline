// SPDX-License-Identifier: AGPL-3.0-only
//! The recovery request in Android's `misc` partition.
//!
//! "Restart to recovery" from Android or fastboot stores the command
//! `boot-recovery` at the start of `misc`. The bootloader then starts
//! recovery_a on every restart until the recovery system clears it. This menu
//! is that recovery system, so it has to: otherwise choosing Android comes
//! straight back here (seen on 2026-12-23).
//!
//! Only a bare request is cleared. One with a status or arguments (an update,
//! a data wipe) is somebody else's job and stays.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// `struct bootloader_message`: command[32], status[32], recovery[768], ...
const COMMAND: usize = 32;
const MESSAGE: usize = 32 + 32 + 768;
const REQUEST: &[u8] = b"boot-recovery";
/// The size of `misc` on this tablet. Anything else is not the partition we know.
const SIZE: u64 = 1 << 20;

#[derive(PartialEq, Debug)]
enum Request {
    None,
    Bare,
    Other,
}

fn parse(m: &[u8]) -> Request {
    if m.iter().all(|&b| b == 0) {
        return Request::None;
    }
    let bare = m.starts_with(REQUEST) && m[REQUEST.len()..].iter().all(|&b| b == 0);
    if bare { Request::Bare } else { Request::Other }
}

/// `misc` on the internal UFS storage; a partition of that name on a card does not count.
fn find() -> Option<PathBuf> {
    for e in fs::read_dir("/sys/class/block").ok()?.flatten() {
        let ue = fs::read_to_string(e.path().join("uevent")).unwrap_or_default();
        if !ue.lines().any(|l| l == "PARTNAME=misc") {
            continue;
        }
        let name = ue.lines().find_map(|l| l.strip_prefix("DEVNAME="))?.to_owned();
        let sectors: u64 = fs::read_to_string(e.path().join("size")).ok()?.trim().parse().ok()?;
        if name.starts_with("sd") && sectors * 512 == SIZE {
            return Some(PathBuf::from("/dev").join(name));
        }
    }
    None
}

fn clear_at(dev: &Path) -> io::Result<Request> {
    let mut m = [0u8; MESSAGE];
    File::open(dev)?.read_exact_at(&mut m, 0)?;
    let r = parse(&m);
    if r == Request::Bare {
        let f = OpenOptions::new().write(true).custom_flags(libc::O_SYNC).open(dev)?;
        f.write_all_at(&[0; COMMAND], 0)?;
        f.sync_all()?;
        File::open(dev)?.read_exact_at(&mut m, 0)?;
        if parse(&m) != Request::None {
            return Err(io::Error::other("read back differs"));
        }
    }
    Ok(r)
}

/// Before a normal restart. A failure is reported and does not stop the restart.
pub fn clear() {
    let Some(dev) = find() else {
        eprintln!("tb-bootmenu: no misc partition, recovery request not checked");
        return;
    };
    match clear_at(&dev) {
        Ok(Request::None) => {}
        Ok(Request::Bare) => eprintln!("tb-bootmenu: cleared the recovery request"),
        Ok(Request::Other) => eprintln!("tb-bootmenu: misc holds a request that is not ours; left alone"),
        Err(e) => eprintln!("tb-bootmenu: recovery request: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(command: &[u8], args: &[u8]) -> (Request, Vec<u8>, Vec<u8>) {
        let mut d = vec![0u8; 40960];
        d[..command.len()].copy_from_slice(command);
        d[64..64 + args.len()].copy_from_slice(args);
        d[0x8000..0x8005].copy_from_slice(&[2, 0xb0, 0x0a, 0x74, 0x56]); // vendor data, as on the tablet
        let p = std::env::temp_dir().join(format!("bcb-{}-{}", std::process::id(), command.len() + args.len()));
        fs::write(&p, &d).unwrap();
        let r = clear_at(&p).unwrap();
        let after = fs::read(&p).unwrap();
        fs::remove_file(&p).unwrap();
        (r, d, after)
    }

    #[test]
    fn clears_only_a_bare_request() {
        let (r, before, after) = run(b"boot-recovery", b"");
        assert_eq!(r, Request::Bare);
        assert!(after[..32].iter().all(|&b| b == 0));
        assert_eq!(before[32..], after[32..]);
        for (c, a, want) in [
            (&b""[..], &b""[..], Request::None),
            (b"boot-recovery", b"recovery\n--wipe_data\n", Request::Other),
            (b"boot-fastboot", b"", Request::Other),
        ] {
            let (r, before, after) = run(c, a);
            assert_eq!(r, want);
            assert_eq!(before, after);
        }
    }
}
