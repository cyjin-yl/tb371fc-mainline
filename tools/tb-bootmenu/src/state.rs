// SPDX-License-Identifier: AGPL-3.0-only
//! Menu settings, kept on the tablet itself rather than on the card. A card is
//! a cartridge: swapping it swaps the systems on offer, never the machine's
//! preferences.
//!
//! Storage is the second-to-last 4 KiB block of the `recovery_a` partition,
//! past the end of the boot image (about 20 MiB of a 100 MiB partition). The
//! last block belongs to AVB: `avbtool add_hash_footer` puts its 64-byte
//! footer at the very end, and on this tablet the stock image's footer is still
//! there (observed 2026-12-17). The bootloader reads only the sizes in the
//! image header, and reflashing writes only the image's bytes, so the block
//! survives updates. Rules:
//! - read: the block is empty (all 0x00 or all 0xFF) or ours (magic + CRC-32);
//! - write: only over an empty block or our own, never over unknown data, then
//!   read it back and compare.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::PathBuf;

const MAGIC: &[u8] = b"TBBM1\n";
const BLOCK: u64 = 4096;
const PART: &str = "recovery_a";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Theme {
    Auto,
    Light,
    Dark,
}

impl Theme {
    pub fn next(self) -> Theme {
        match self {
            Theme::Auto => Theme::Light,
            Theme::Light => Theme::Dark,
            Theme::Dark => Theme::Auto,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Theme::Auto => "auto",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Theme::Auto => "自动",
            Theme::Light => "白天",
            Theme::Dark => "黑夜",
        }
    }
}

/// Timeout choices, in the order the setting cycles; 0 waits for a key.
pub const TIMEOUTS: [u64; 5] = [3, 5, 10, 30, 0];

/// The default: the first system on whatever card is inserted, or one entry by id.
pub const DEFAULT_CARD: &str = "card";

fn crc32(d: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in d {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

/// The settings block on recovery_a.
pub struct Store {
    dev: PathBuf,
    off: u64,
}

impl Store {
    pub fn find() -> Option<Store> {
        for e in fs::read_dir("/sys/class/block").ok()?.flatten() {
            let ue = fs::read_to_string(e.path().join("uevent")).unwrap_or_default();
            if !ue.lines().any(|l| l == format!("PARTNAME={PART}")) {
                continue;
            }
            let name = ue.lines().find_map(|l| l.strip_prefix("DEVNAME="))?.to_owned();
            let sectors: u64 = fs::read_to_string(e.path().join("size")).ok()?.trim().parse().ok()?;
            let size = sectors * 512;
            if size != 100 << 20 || !name.starts_with("sd") {
                return None; // not the partition we know (100 MiB); touch nothing
            }
            return Some(Store { dev: PathBuf::from("/dev").join(name), off: size - 2 * BLOCK });
        }
        None
    }

    fn raw(&self) -> io::Result<Vec<u8>> {
        let mut b = vec![0u8; BLOCK as usize];
        File::open(&self.dev)?.read_exact_at(&mut b, self.off)?;
        Ok(b)
    }

    /// Ok(None): empty block. Err: unreadable or not ours (and so never written).
    pub fn read(&self) -> io::Result<Option<BTreeMap<String, String>>> {
        parse(&self.raw()?)
    }

    fn update(&self, changes: &[(&str, String)]) -> io::Result<()> {
        let f = OpenOptions::new().read(true).write(true).custom_flags(libc::O_SYNC).open(&self.dev)?;
        f.lock()?;
        let mut kv = self.read()?.unwrap_or_default();
        for (key, value) in changes {
            kv.insert((*key).to_owned(), value.clone());
        }
        let blk = encode(&kv)?;
        f.write_all_at(&blk, self.off)?;
        f.sync_all()?;
        if self.raw()? != blk {
            return Err(io::Error::other("settings block read back differs"));
        }
        Ok(())
    }
}

fn parse(b: &[u8]) -> io::Result<Option<BTreeMap<String, String>>> {
    if b.iter().all(|&x| x == 0) || b.iter().all(|&x| x == 0xff) {
        return Ok(None);
    }
    let foreign = || io::Error::new(io::ErrorKind::InvalidData, "settings block holds data that is not ours");
    if !b.starts_with(MAGIC) {
        return Err(foreign());
    }
    let len = u32::from_le_bytes(b[MAGIC.len()..MAGIC.len() + 4].try_into().unwrap()) as usize;
    let body = b.get(MAGIC.len() + 8..MAGIC.len() + 8 + len).ok_or_else(foreign)?;
    let crc = u32::from_le_bytes(b[MAGIC.len() + 4..MAGIC.len() + 8].try_into().unwrap());
    if crc32(body) != crc {
        return Err(foreign());
    }
    let text = std::str::from_utf8(body).map_err(|_| foreign())?;
    Ok(Some(text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect()))
}

fn encode(kv: &BTreeMap<String, String>) -> io::Result<Vec<u8>> {
    let body: String = kv.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    let mut b = Vec::with_capacity(BLOCK as usize);
    b.extend_from_slice(MAGIC);
    b.extend_from_slice(&(body.len() as u32).to_le_bytes());
    b.extend_from_slice(&crc32(body.as_bytes()).to_le_bytes());
    b.extend_from_slice(body.as_bytes());
    if b.len() > BLOCK as usize {
        return Err(io::Error::other("settings too large"));
    }
    b.resize(BLOCK as usize, 0);
    Ok(b)
}

pub struct State {
    store: Option<Store>,
    /// Why settings cannot be saved, if they cannot.
    pub unsaved_reason: Option<&'static str>,
    pub default: String,
    pub timeout: u64,
    pub theme: Theme,
    pub debug: bool,
    /// Local time offset from UTC in minutes, for the automatic theme.
    pub tz_min: i64,
}

impl State {
    pub fn load() -> State {
        let store = Store::find();
        let (kv, reason) = match store.as_ref().map(Store::read) {
            None => (BTreeMap::new(), Some("未找到 recovery_a，设置不会保存")),
            Some(Ok(kv)) => (kv.unwrap_or_default(), None),
            Some(Err(_)) => (BTreeMap::new(), Some("recovery_a 末尾有未知数据，设置不会保存")),
        };
        State::from_kv(&kv, if reason.is_some() { None } else { store }, reason)
    }

    fn from_kv(kv: &BTreeMap<String, String>, store: Option<Store>, unsaved_reason: Option<&'static str>) -> State {
        State {
            store,
            unsaved_reason,
            default: kv.get("default").cloned().unwrap_or_else(|| DEFAULT_CARD.into()),
            timeout: kv.get("timeout").and_then(|s| s.parse().ok()).unwrap_or(5),
            debug: kv.get("debug").is_some_and(|v| v == "1"),
            theme: match kv.get("theme").map(String::as_str) {
                Some("light") => Theme::Light,
                Some("dark") => Theme::Dark,
                _ => Theme::Auto,
            },
            tz_min: kv.get("tz").and_then(|s| s.parse().ok()).unwrap_or(0),
        }
    }

    /// For design previews: no storage at all.
    pub fn preview(theme: Theme) -> State {
        let mut s = State::from_kv(&BTreeMap::new(), None, None);
        s.theme = theme;
        s
    }

    pub fn debug_command(action: &str) -> io::Result<bool> {
        let store = Store::find().ok_or_else(|| io::Error::other("recovery_a unavailable"))?;
        match action {
            "on" => store.update(&[("debug", "1".into())])?,
            "off" => store.update(&[("debug", "0".into())])?,
            "status" => {}
            _ => return Err(io::Error::other("usage: tb-bootmenu debug on|off|status")),
        }
        let kv = store.read()?.unwrap_or_default();
        Ok(Self::from_kv(&kv, None, None).debug)
    }

    pub fn save(&mut self, debug_changed: bool) {
        let Some(store) = &self.store else { return };
        let mut changes = vec![
            ("default", self.default.clone()),
            ("timeout", self.timeout.to_string()),
            ("theme", self.theme.name().to_owned()),
            ("tz", self.tz_min.to_string()),
        ];
        if debug_changed {
            changes.push(("debug", u8::from(self.debug).to_string()));
        }
        if store.update(&changes).is_err() {
            self.unsaved_reason = Some("写入 recovery_a 失败，设置未保存");
            self.store = None;
        }
    }

    /// Dark between 19:00 and 07:00 local time by the RTC; a clock that was
    /// clearly never set (before 2025) gives dark.
    pub fn dark(&self) -> bool {
        match self.theme {
            Theme::Light => false,
            Theme::Dark => true,
            Theme::Auto => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                if now < 1_735_689_600 {
                    return true;
                }
                let hour = (now + self.tz_min * 60).rem_euclid(86_400) / 3600;
                !(7..19).contains(&hour)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_round_trip_and_foreign_data() {
        let kv: BTreeMap<String, String> = [("default".to_owned(), "android".to_owned())].into();
        let b = encode(&kv).unwrap();
        assert_eq!(parse(&b).unwrap(), Some(kv));
        assert_eq!(parse(&[0u8; 4096]).unwrap(), None);
        let mut junk = vec![0u8; 4096];
        junk[100] = 7;
        assert!(parse(&junk).is_err());
        let mut bad = b.clone();
        bad[MAGIC.len() + 9] ^= 1;
        assert!(parse(&bad).is_err());
    }

    #[test]
    fn debug_is_opt_in_and_preserves_legacy_settings_and_footer() {
        let path = std::env::temp_dir().join(format!("tb-menu-{}.img", std::process::id()));
        let file = File::create_new(&path).unwrap();
        let old = BTreeMap::from([("default".into(), "android".into()), ("future".into(), "keep".into())]);
        file.write_all_at(&encode(&old).unwrap(), BLOCK).unwrap();
        file.write_all_at(&[0xa5; BLOCK as usize], 2 * BLOCK).unwrap();
        let store = Store { dev: path.clone(), off: BLOCK };
        assert!(!State::from_kv(&old, None, None).debug);
        for value in ["1", "0"] {
            store.update(&[("debug", value.into())]).unwrap();
            let mut kv = store.read().unwrap().unwrap();
            assert_eq!(State::from_kv(&kv, None, None).debug, value == "1");
            kv.remove("debug");
            assert_eq!(kv, old);
        }
        file.write_all_at(b"foreign", BLOCK).unwrap();
        let before = fs::read(&path).unwrap();
        assert!(store.update(&[("debug", "1".into())]).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(before[2 * BLOCK as usize..].iter().all(|&b| b == 0xa5));
        fs::remove_file(path).unwrap();
    }
}
