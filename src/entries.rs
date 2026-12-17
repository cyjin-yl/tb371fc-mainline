//! Boot entries: the built-ins plus one `entries/*.conf` file per custom entry
//! on the card. The format is a subset of the Boot Loader Spec type #1 (the
//! files Fedora keeps in /boot/loader/entries), with three keys of our own.
//!
//! ```text
//! title       Fedora Linux 45            shown under the icon
//! sub         SD 卡 · btrfs               second line (optional)
//! kind        sd                          icon: sd img android recovery fastboot shell power xnu windows firmware
//! sort-key    10                          order (default 50; built-ins: android 70, recovery 75, fastboot 80, shell 90, power 99)
//!
//! # A: switch_root into a root filesystem, keeping this kernel and its modules
//! root        /dev/mmcblk0p2             or PARTLABEL=…, or…
//! image       images/debian.img          …an ext4 image file, relative to the card folder
//! rootfstype  btrfs
//! rootflags   subvol=root
//!
//! # B: kexec another arm64 payload (a kernel, U-Boot for UEFI, a XNU loader)
//! linux       stock-recovery/Image       must carry the arm64 Image header
//! initrd      stock-recovery/initrd      optional
//! devicetree  stock-recovery/dtb         optional; default: the running tree
//! options     console=tty0 …             kernel command line (or `options-file`)
//! ```
//!
//! Paths are relative to the card folder. The entry id is the file name without
//! `.conf`; the built-ins are `android`, `recovery`, `fastboot`, `shell` and
//! `poweroff`.
//!
//! The card carries systems, the tablet carries itself: the stock recovery is
//! bundled into this initramfs (`/stock-recovery`, see pack.sh), because it
//! belongs to the device whatever card is inserted.

use std::fs;
use std::path::{Path, PathBuf};

use crate::ui::Kind;

#[derive(Clone, Debug)]
pub enum Action {
    Root { root: String, fstype: String, flags: String },
    Kexec { linux: PathBuf, initrd: Option<PathBuf>, dtb: Option<PathBuf>, options: String },
    Android,
    Fastboot,
    Shell,
    PowerOff,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub kind: Kind,
    pub title: String,
    pub sub: String,
    pub sort: String,
    pub action: Action,
}

fn builtin(id: &str, kind: Kind, title: &str, sub: &str, sort: &str, action: Action) -> Entry {
    Entry { id: id.into(), kind, title: title.into(), sub: sub.into(), sort: sort.into(), action }
}

/// The stock recovery, if this image bundles it: kernel, ramdisk and the device
/// tree stock Android booted with. Its command line is the stock image's own
/// plus everything the bootloader appended to ours (`androidboot.*`, the panel
/// selection and so on), so no device-specific argument is ever stored.
fn stock_recovery() -> Option<Entry> {
    let d = Path::new("/stock-recovery");
    let header = fs::read_to_string(d.join("cmdline")).ok()?;
    let ours = fs::read_to_string("/etc/tb-image-cmdline").unwrap_or_default();
    let ours: Vec<&str> = ours.split_whitespace().collect();
    let running = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let mut args: Vec<String> = header.split_whitespace().map(str::to_owned).collect();
    for a in running.split_whitespace() {
        if !ours.contains(&a) && !args.iter().any(|x| x == a) {
            args.push(a.to_owned());
        }
    }
    d.join("Image").exists().then(|| Entry {
        id: "recovery".into(),
        kind: Kind::Recovery,
        title: "原厂 Recovery".into(),
        sub: "实验性 · kexec".into(),
        sort: "75".into(),
        action: Action::Kexec {
            linux: d.join("Image"),
            initrd: Some(d.join("initrd")),
            dtb: Some(d.join("dtb")),
            options: args.join(" "),
        },
    })
}

pub fn builtins() -> Vec<Entry> {
    let mut v = vec![
        builtin("android", Kind::Android, "Android", "内置存储", "70", Action::Android),
        builtin("fastboot", Kind::Fastboot, "Fastboot", "引导加载程序", "80", Action::Fastboot),
        builtin("shell", Kind::Shell, "诊断终端", "USB 串口", "90", Action::Shell),
        builtin("poweroff", Kind::Power, "关机", "", "99", Action::PowerOff),
    ];
    v.extend(stock_recovery());
    v
}

/// Parses one entry file; None (with a reason) if it names no usable action.
pub fn parse(id: &str, text: &str, card: &Path) -> Result<Entry, String> {
    let mut kv = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        kv.insert(k.to_owned(), v.trim().to_owned());
    }
    let get = |k: &str| kv.get(k).cloned().unwrap_or_default();
    let path = |k: &str| kv.get(k).map(|v| card.join(v.trim_start_matches('/')));
    let action = if let Some(linux) = path("linux") {
        let options = match path("options-file") {
            Some(f) => fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?.trim().to_owned(),
            None => get("options"),
        };
        Action::Kexec { linux, initrd: path("initrd"), dtb: path("devicetree"), options }
    } else if let Some(img) = path("image") {
        Action::Root { root: format!("image:{}", img.display()), fstype: "ext4".into(), flags: get("rootflags") }
    } else if kv.contains_key("root") {
        Action::Root {
            root: get("root"),
            fstype: kv.get("rootfstype").cloned().unwrap_or_else(|| "ext4".into()),
            flags: get("rootflags"),
        }
    } else {
        return Err(format!("{id}: needs linux, image or root"));
    };
    let kind = Kind::parse(&get("kind")).unwrap_or(match action {
        Action::Kexec { .. } => Kind::Firmware,
        _ => Kind::Sd,
    });
    Ok(Entry {
        id: id.into(),
        kind,
        title: kv.get("title").cloned().unwrap_or_else(|| id.into()),
        sub: get("sub"),
        sort: kv.get("sort-key").cloned().unwrap_or_else(|| "50".into()),
        action,
    })
}

/// Whether an entry comes from the card (as opposed to the tablet).
pub fn on_card(e: &Entry) -> bool {
    !matches!(e.id.as_str(), "android" | "recovery" | "fastboot" | "shell" | "poweroff")
}

/// All entries, custom ones from `card/entries`, sorted. Bad files are skipped
/// and reported in the returned list of problems.
pub fn load(card: Option<&Path>) -> (Vec<Entry>, Vec<String>) {
    let mut v = builtins();
    let mut problems = Vec::new();
    if let Some(Ok(dir)) = card.map(|c| fs::read_dir(c.join("entries"))) {
        let card = card.unwrap();
        for e in dir.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("conf") {
                continue;
            }
            let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_owned();
            match fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|t| parse(&id, &t, card)) {
                Ok(en) => v.push(en),
                Err(e) => problems.push(e),
            }
        }
    }
    v.sort_by(|a, b| a.sort.cmp(&b.sort).then(a.title.cmp(&b.title)));
    (v, problems)
}

/// `image:REL` names an ext4 image on the card without an entry file
/// (for test images that should not sit in the daily menu).
pub fn adhoc(spec: &str, card: &Path) -> Option<Entry> {
    let rel = spec.strip_prefix("image:")?;
    Some(Entry {
        id: spec.into(),
        kind: Kind::Img,
        title: rel.into(),
        sub: String::new(),
        sort: String::new(),
        action: Action::Root { root: format!("image:{}", card.join(rel).display()), fstype: "ext4".into(), flags: String::new() },
    })
}
