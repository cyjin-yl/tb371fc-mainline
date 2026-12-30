// SPDX-License-Identifier: AGPL-3.0-only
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
//! root        LABEL=fedora-root          or UUID=…, PARTLABEL=…, /dev/VG/LV, or…
//! image       images/debian.img          …an ext4 image file, relative to the card folder
//! rootfstype  btrfs
//! rootflags   subvol=root
//! options     enforcing=0                optional; no kernel options, the kernel already runs:
//!                                        systemd reads them, and `/init` knows enforcing=0 and selinux=0
//!
//! # B: kexec another arm64 payload (a kernel, U-Boot for UEFI, a XNU loader)
//! linux       unixnu/loader.bin          arm64 Image, raw or .gz/.lz4, DTBs may be appended
//! initrd      stock-recovery/initrd      optional
//! devicetree  stock-recovery/dtb         optional; default: the running tree
//! options     console=tty0 …             kernel command line (or `options-file`)
//!
//! # C: an Android boot or recovery image (header v0 to v4), started with kexec
//! bootimg     images/twrp.img
//! devicetree  …                          optional; default: the image's own DTB
//!                                        (its /memory from the bootloader), else the running tree
//! options     …                          appended to the image's own command line
//! ```
//!
//! Like Ventoy, the card needs no entry file for a boot image: every
//! `images/*.img` that starts with the Android boot magic is offered as is,
//! titled by its file name (id: the file name). ext4 images there are not
//! listed; start one with `bootmenu.once` = `image:images/NAME.img`.
//!
//! Paths are relative to the card folder. The entry id is the file name without
//! `.conf`; the built-ins are `android`, `recovery`, `fastboot`, `shell` and
//! `poweroff`.
//!
//! The card carries systems, the tablet carries itself: the stock recovery is
//! bundled into this initramfs (`/stock-recovery/recovery.img` and the tree
//! stock Android booted with, see pack.sh), because it belongs to the device
//! whatever card is inserted.

use std::fs;
use std::path::{Path, PathBuf};

use crate::bootimg;
use crate::ui::Kind;

#[derive(Clone, Debug)]
pub enum Action {
    Root { root: String, fstype: String, flags: String, options: String },
    Kexec { linux: PathBuf, initrd: Option<PathBuf>, dtb: Option<PathBuf>, options: String },
    BootImg { img: PathBuf, dtb: Option<PathBuf>, options: String },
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

/// Arguments for a boot image that only Android's bootloader knows: what it
/// appended to our own command line (`androidboot.*`, the panel selection),
/// minus the switches that would turn a recovery boot into a normal one. No
/// device-specific argument is ever stored in a file this way.
pub fn bootloader_args() -> Vec<String> {
    let ours = fs::read_to_string("/etc/tb-image-cmdline").unwrap_or_default();
    let ours: Vec<&str> = ours.split_whitespace().collect();
    let running = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    running.split_whitespace().filter(|a| !ours.contains(a) && !is_mode_switch(a)).map(str::to_owned).collect()
}

pub fn is_mode_switch(a: &str) -> bool {
    a == "skip_initramfs" || a.starts_with("androidboot.force_normal_boot=")
}

/// The stock recovery, if this image bundles it, with the device tree stock
/// Android booted with (the bootloader's fixups and the merged DTBO included).
fn stock_recovery() -> Option<Entry> {
    let d = Path::new("/stock-recovery");
    d.join("recovery.img").exists().then(|| Entry {
        id: "recovery".into(),
        kind: Kind::Recovery,
        title: "原厂 Recovery".into(),
        sub: "实验性 · kexec".into(),
        sort: "75".into(),
        action: Action::BootImg { img: d.join("recovery.img"), dtb: Some(d.join("fdt")).filter(|p| p.exists()), options: String::new() },
    })
}

/// A boot image on the card without an entry file.
fn boot_image(p: &Path) -> Option<Entry> {
    let h = bootimg::header(p).ok()?;
    let name = p.file_name()?.to_str()?.to_owned();
    Some(Entry {
        id: name.clone(),
        kind: Kind::Recovery,
        title: p.file_stem()?.to_str()?.to_owned(),
        sub: h.os.unwrap_or_else(|| format!("boot v{}", h.version)),
        sort: "60".into(),
        action: Action::BootImg { img: p.to_owned(), dtb: None, options: String::new() },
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
    let options = match path("options-file") {
        Some(f) => fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?.trim().to_owned(),
        None => get("options"),
    };
    let action = if let Some(img) = path("bootimg") {
        Action::BootImg { img, dtb: path("devicetree"), options }
    } else if let Some(linux) = path("linux") {
        Action::Kexec { linux, initrd: path("initrd"), dtb: path("devicetree"), options }
    } else if let Some(img) = path("image") {
        Action::Root { root: format!("image:{}", img.display()), fstype: "ext4".into(), flags: get("rootflags"), options }
    } else if kv.contains_key("root") {
        Action::Root {
            root: get("root"),
            fstype: kv.get("rootfstype").cloned().unwrap_or_else(|| "ext4".into()),
            flags: get("rootflags"),
            options,
        }
    } else {
        return Err(format!("{id}: needs bootimg, linux, image or root"));
    };
    let kind = Kind::parse(&get("kind")).unwrap_or(match action {
        Action::Kexec { .. } => Kind::Firmware,
        Action::BootImg { .. } => Kind::Recovery,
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

/// All entries: built-ins, `card/entries/*.conf`, then boot images in
/// `card/images` that no entry already starts; sorted. Bad files are skipped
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
    if let Some(Ok(dir)) = card.map(|c| fs::read_dir(c.join("images"))) {
        let mut found: Vec<_> = dir.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("img"))).collect();
        found.sort();
        for p in found {
            let taken = v.iter().any(|e| matches!(&e.action, Action::BootImg { img, .. } if *img == p) || e.id == p.file_name().unwrap_or_default().to_string_lossy());
            if !taken {
                v.extend(boot_image(&p));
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
        action: Action::Root { root: format!("image:{}", card.join(rel).display()), fstype: "ext4".into(), flags: String::new(), options: String::new() },
    })
}
