# tb-bootmenu: the TB371FC pre-boot menu

`recovery_a` holds our Linux 6.12 kernel and an initramfs. With this tool it is the tablet's real recovery: a boot menu that starts the systems on the microSD card or the tablet's own targets. It is one static aarch64 binary of about 2.2 MB in the initramfs: Rust, resvg, and fonts subset to the glyphs it uses.

![dark](docs/bootmenu-dark.png)

## Model: the card is a cartridge

Swapping the microSD card swaps the systems on offer, like a game cartridge. The tablet's own state never lives on the card:

| Where | What |
|---|---|
| **Card** `tb371fc-linux/entries/*.conf` | The systems the card offers, one file each |
| **Card** `tb371fc-linux/images/*.img` | Any Android boot or recovery image, offered as is, with no entry file needed (like Ventoy's ISOs) |
| **Card** `tb371fc-linux/bootmenu.once` | A one-shot choice (an entry id, or `image:REL` for an image with no entry). Read and deleted at the next boot; used by test automation |
| **Tablet** the 4 KiB before the last in `recovery_a` (the last is AVB's footer) | Settings: default entry, timeout, theme, time-zone offset |
| **Tablet** initramfs `/stock-recovery` | The stock recovery image and the device tree stock Android booted with, bundled at pack time |

The settings block sits past the end of the boot image. The image is about 20 MiB of a 100 MiB partition, the bootloader reads only the sizes in the image header, and flashing writes only the image's own bytes, so settings survive reflashing. The menu writes the block only when it is all zeros, all 0xFF, or already ours (magic `TBBM1` plus CRC-32), and reads every write back. It never overwrites data it doesn't recognize. When it can't save, the settings screen says why.

The default is either "the system on the card" (the first entry of whatever card is inserted, which is the default setting), Android, or one entry id. If that entry isn't on the current card, the menu falls back to the card's first system.

## Entries

The format is a subset of the [Boot Loader Spec](https://uapi-group.org/specifications/specs/boot_loader_specification/) type #1 (the files Fedora keeps in `/boot/loader/entries`). See `src/entries.rs`.

```text
title       Fedora Linux 45
sub         SD 卡 · btrfs
kind        sd                 # icon: sd img android recovery fastboot shell power xnu windows firmware
sort-key    10

# A: switch_root into a root filesystem with this kernel and its signed modules
root        PARTLABEL=fedora-root      # or UUID=…, LABEL=…, /dev/…
rootfstype  btrfs
rootflags   subvol=root
# (or: image images/test.img — an ext4 image file on the card)

# B: kexec another arm64 payload
linux       unixnu/loader.bin          # arm64 Image: raw, .gz or .lz4, DTBs may be appended
initrd      …                          # optional
devicetree  …                          # optional; default: appended DTB, else the running tree
options     …                          # or options-file

# C: an Android boot/recovery image (header v0 to v4), started with kexec
bootimg     images/twrp.img
devicetree  …                          # optional
options     …                          # appended to the image's own command line
```

## Any recovery image, Ventoy style

Copy a `boot.img` or `recovery.img` into `tb371fc-linux/images/`. The menu lists it under its file name, with the Android version and patch month from its header. It is started like this (`src/bootimg.rs`, `src/kexec.rs`):

1. Header v0 to v4. Only the sections the header names are read, so a full-partition dump with padding and an AVB footer works as is.
2. Kernel: raw `Image`, `Image.gz` or `Image.lz4` (legacy frame, as Qualcomm builds use), each possibly followed by concatenated DTBs (`Image.gz-dtb`).
3. Device tree, in this order:
   - the entry's `devicetree`;
   - else the image's DTBs: the v2 section plus any appended ones. Of these, it picks the one whose `qcom,msm-id` (then `qcom,board-id`) matches the running tree, as ABL would, and gives it the running tree's `/memory`, the RAM map ABL measured;
   - else the running tree.
4. Command line: the image's own, the entry's `options`, then what the bootloader appended to ours (`androidboot.*`, the panel choice). The switches that would turn a recovery boot into a normal one (`skip_initramfs`, `androidboot.force_normal_boot=`) are dropped.

**Recoveries built for this port** (a TWRP or an OrangeFox on our 6.12 kernel) are the target case. Such an image carries no DTB of its own and runs on the running tree, which is exactly its kernel's tree. Downstream vendor images (Lenovo's 4.19) are best effort: they also expect fixups ABL makes beyond `/memory`. The bundled stock recovery therefore uses the full tree captured on Android.

**Planned: TWRP for the TB371FC.** Build it from our kernel and DT with the `twrp_device` tree. Then drop `twrp.img` into `images/`, or bundle it in place of the stock recovery. TWRP's touch, display and storage come from the same drivers and the same calibration (below).

- **Fedora 45 on the card (planned):** btrfs root partitions with `root` entries. Our kernel stays in recovery_a, and its modules go into a read-only tmpfs over the root's `/usr/lib/modules/<rel>`. `dnf system-upgrade` therefore works for the whole userspace, and the root needs no kernel package. To ship kernel updates through dnf later, a package can install a `linux` entry whose kernel the menu starts with kexec.
- **UniXNU, Windows on ARM (Project Niubi):** `linux` entries. The purgatory hands over the arm64 Linux boot protocol (x0 = DTB). UniXNU's loader takes that directly. Windows needs UEFI, so its entry starts U-Boot built with `CONFIG_LINUX_KERNEL_IMAGE_HEADER` (or an edk2 port), which then offers UEFI.
- **Recovery:** the bundled stock recovery and any recovery image on the card, through kexec (see below). Whether Lenovo's 4.19 kernel survives a kexec from 6.12 is untested. A TWRP built for this port can go on the card or replace the bundled stock one.

## Built-ins

| id | Action |
|---|---|
| `android` | Plain reboot. The bootloader starts `boot_a`. |
| `recovery` | kexec the bundled stock recovery: the boot-image path above, with the tree captured on Android (`prepare-stock-recovery.py RECOVERY_IMG ANDROID_FDT OUTDIR`) |
| `fastboot` | Reboot with reason `bootloader` (PM8150 PON reboot mode) |
| `shell` | Stay in the initramfs: USB CDC-ACM root shell, display and Wi-Fi |
| `poweroff` | Power off |

## Design

The design brief is "native feel, kill AI slop": it should read like device firmware, not a web page. Each screen is an SVG document generated in `src/ui.rs` and rendered with resvg onto the bootloader's simplefb framebuffer; tty0 is switched to `KD_GRAPHICS` so kernel messages can't draw over it.

- Flat field, one row of large line icons, a label under each. No gradients, glow, glass, shadows or emoji.
- One accent: the focused item gets a raised plate and full-contrast ink; everything else recedes.
- Day and night palettes. "Auto" goes by the RTC (night from 19:00 to 07:00 local) and falls back to night when the clock was never set.
- A string with any CJK in it is set entirely in Source Han Sans, whose Latin shares the CJK baseline. A pure-Latin string is set in Inter. The separator dot always comes from Inter, because Source Han's is full-width.
- Centring is optical: the block sits at 46 % of the height, and each icon is drawn so its visual weight centres on a 24-unit grid. The icons are original.
- Volume keys move, the power key selects. A keyboard cover's arrows and Enter work too. A finger tap selects what it hits.
- Rows fill evenly: 8 tiles are laid out 4 + 4, not 7 + 1. Long file names are shortened with an ellipsis.

## Hardware knowledge is shared, not copied

The menu runs on the same drivers and settings as every installed system, so a fix lands once:

- **Touch:** the panel needs the msm display driver (it is a DRM panel follower), so `/init` loads display and touch while the menu is up and the menu follows fb0 from simplefb to the DRM fbdev. Taps go through the calibration matrix in `rootfs/peripherals-overlay/etc/udev/rules.d/90-tb371fc-touch.rules`: the build reads that file (`include_str!`), so libinput on Fedora or GNOME and the menu can't disagree. The pen device is ignored.
- **Keys:** the PON keys (`qcom-pon`) and the gpio Vol+ come from the same DT and modules as the systems.
- **Kernel and modules:** card systems run this very kernel, with its signed modules overlaid read-only.

Still open on the device:
- whether a vendor kernel started with kexec copes with a display that msm already drove;
- whether r38's blank cycle on display start is still needed (it blanks the menu for about 2 s).

`tb-bootmenu render OUT.ppm 2944 1840 --card DIR [--theme light] [--settings] [--focus N]` renders a frame off the device, for design review.

## Fonts

| File | Source | Licence |
|---|---|---|
| `fonts/Inter-*-latin.otf` | Inter, Latin subset | OFL-1.1 |
| `fonts/SourceHanSansCN-Regular-ui.otf` | Source Han Sans CN; ASCII plus the CJK in `fonts/charset.py` | OFL-1.1 |

When you add Chinese text to the sources, cut the subset again:

```sh
pyftsubset SourceHanSansCN-Regular.otf --text="$(python3 fonts/charset.py)" --unicodes=U+0020-007E \
  --layout-features='' --no-hinting --desubroutinize --name-IDs='*' --output-file=fonts/SourceHanSansCN-Regular-ui.otf
```

## TPM and keyring: plan and hardware facts

- **TPM:** the SM8250 has no discrete TPM, and there is none on this board. A firmware TPM would have to run as a trusted application in Qualcomm's secure world, and on a retail unit only OEM-signed trusted applications load there. So no hardware root of trust is available to us, and nothing here should claim attestation. What we can do honestly:
  - A measurement log. The menu takes the SHA-256 of each kernel, initrd, DTB and cmdline it starts, and hands the log to the next system: `/chosen/tb,boot-log` for kexec, and `/run` for switch_root.
  - Sealing secrets to that log is still impossible: there is nothing to seal into.
- **Keyring:** recovery_a will carry a keyring of Ed25519 public keys. Entries and their payloads can be signed (detached `.sig`); the menu verifies them and shows unsigned ones as unsigned. A setting will restrict booting to signed entries. The kernel keeps its own module-signing keyring: the modules in the initramfs are signed, and switch_root roots get exactly those.

## Building

```sh
cargo build --release --target aarch64-unknown-linux-musl   # linker: rust-lld (.cargo/config.toml)
cargo test --release
```

`tools/tb371fc-devboot/pack.sh` puts the binary and `/init` into the ramdisk. Pass `STOCK_RECOVERY=DIR` (from `prepare-stock-recovery.py`) to bundle the stock recovery. An image built that way contains the device's own device tree, which carries its serial number, so it is device-local: never commit or publish it.
