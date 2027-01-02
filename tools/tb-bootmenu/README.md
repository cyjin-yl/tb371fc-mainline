# tb-bootmenu: the TB371FC pre-boot menu

`recovery_a` holds our kernel and an initramfs. With this tool it is the tablet's real recovery: a boot menu that starts the systems on the microSD card or the tablet's own targets. It is one static aarch64 binary of about 2.2 MB in the initramfs: Rust, resvg, and fonts subset to the glyphs it uses.

![dark](docs/bootmenu-dark.png)

## Model: the card is a cartridge

Swapping the microSD card swaps the systems on offer, like a game cartridge. The tablet's own state never lives on the card:

| Where | What |
|---|---|
| **Card** `tb371fc-linux/entries/*.conf` | The systems the card offers, one file each |
| **Card** `tb371fc-linux/images/*.img` | Any Android boot or recovery image, offered as is, with no entry file needed (like Ventoy's ISOs) |
| **Card** `tb371fc-linux/bootmenu.once` | A one-shot choice (an entry id, or `image:REL` for an image with no entry; the id of a file in `images/` is its name). Read and deleted at the next boot; used by test automation |
| **Tablet** the 4 KiB before the last in `recovery_a` (the last is AVB's footer) | Settings: default entry, timeout, theme, time-zone offset, USB serial debug |
| **Tablet** the first 32 bytes of `misc` | Android's "restart to recovery" request. The menu clears it before it restarts into Android, or the bootloader would come back to the menu each time. Only a bare `boot-recovery` is cleared; a request with arguments stays (`src/bcb.rs`) |
| **Tablet** initramfs `/stock-recovery` | The stock recovery image and the device tree stock Android booted with, bundled at pack time |

The settings block sits past the end of the boot image. The image is about 20 MiB of a 100 MiB partition, the bootloader reads only the sizes in the image header, and flashing writes only the image's own bytes, so settings survive reflashing. The menu writes the block only when it is all zeros, all 0xFF, or already ours (magic `TBBM1` plus CRC-32), and reads every write back. It never overwrites data it doesn't recognize. When it can't save, the settings screen says why.

The default is either "the system on the card" (the first entry of whatever card is inserted, which is the default setting), Android, or one entry id. If that entry isn't on the current card, the menu falls back to the card's first system.

## Debugging from the menu

Choose **启动设置 → USB 串口调试** or run `tb-bootmenu debug on` in the
diagnostic terminal. `debug status` reads the saved value and `debug off`
disables it for the next boot. Older settings default to off. The switch
persists in `recovery_a` as `debug=1`, independently of the card. It
exposes a root shell to the connected USB host during the menu.

On the next recovery start the first ACM interface (`ttyGS0`) opens a
shell before mounting the card. The second (`ttyGS1`) streams kernel
records. The menu keeps simplefb available for UniXNU. With debug on,
an empty card list suspends the countdown. Otherwise `touch /run/stay`
holds the current menu. To choose an entry from that shell, write its
ID to `/run/bootmenu.once`, for example `echo macos > /run/bootmenu.once`.
The ID must already be in the menu. The card's own `bootmenu.once` still
has priority. Choosing the diagnostic terminal starts msm and keeps a
single shell. Reboot to the menu for a subsequent UniXNU start.

Volume keys move across page boundaries. Arrow left/right and Page Up/Down
jump by a page. The selected entry's full label appears above the grid
when it fits. The gauge uses `mm8013` to avoid reporting the pen's battery.
For an offline preview, add `--debug` to the `render` command.

## Entries

The format is a subset of the [Boot Loader Spec](https://uapi-group.org/specifications/specs/boot_loader_specification/) type #1 (the files Fedora keeps in `/boot/loader/entries`). See `src/entries.rs`.

```text
title       Fedora Linux 45
sub         SD 卡 · btrfs
kind        sd                 # icon: sd img android recovery fastboot shell power xnu windows firmware
sort-key    10

# A: switch_root into a root filesystem with this kernel and its signed modules
root        LABEL=fedora-root          # or UUID=…, PARTLABEL=…, /dev/VG/LV: a partition or an LVM volume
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

## The card's layout is found, not assumed

- **The card partition** is the exFAT one that holds `tb371fc-linux/`, whatever its number and size. Without that folder, the first exFAT partition is used.
- **A root** is looked for among the partitions first. If none fits, the menu's `/init` starts the card's LVM volume groups with the real `lvm` program and looks again. So an entry with `LABEL=` or `UUID=` does not care which of the two it is.
- LVM sees only the card's partitions, never the internal storage, and the start writes nothing to them.
- Linear, striped and mirrored volumes and snapshots can start. Thin pools, caches and RAID need modules and check programs that are not in the ramdisk: do not put a root on them.

Tested on QEMU on 2026-12-30 with the 7.3.11 release kernel: a card with an unrelated exFAT partition first, the card partition second and Fedora 45 on `tb371fc/fedora` third, and a decoy volume group on another disk. The menu took the second partition, only `tb371fc` was started, and Fedora mounted the volume by its label and grew btrfs from 450 MiB to the volume's 3 GiB. **Not yet in the image on the tablet.**

With LVM a system can grow while it runs, and a new one gets its own volume without new partitions. It is the recommended layout for builders of root file systems: [tb371fc-index, rootfs/](https://github.com/cyjin-yl/tb371fc-index/tree/main/rootfs).

## Any recovery image, Ventoy style

Copy a `boot.img` or `recovery.img` into `tb371fc-linux/images/`. The menu lists it under its file name, with the Android version and patch month from its header. It is started like this (`src/bootimg.rs`, `src/kexec.rs`):

1. Header v0 to v4. Only the sections the header names are read, so a full-partition dump with padding and an AVB footer works as is.
2. Kernel: raw `Image`, `Image.gz` or `Image.lz4` (legacy frame, as Qualcomm builds use), each possibly followed by concatenated DTBs (`Image.gz-dtb`).
3. Device tree, in this order:
   - the entry's `devicetree`;
   - else the image's DTBs: the v2 section plus any appended ones. Of these, it picks the one whose `qcom,msm-id` (then `qcom,board-id`) matches the running tree, as ABL would, and gives it the running tree's `/memory`, the RAM map ABL measured;
   - else the running tree.
4. Command line: the image's own, the entry's `options`, then what the bootloader appended to ours (`androidboot.*`, the panel choice). The switches that would turn a recovery boot into a normal one (`skip_initramfs`, `androidboot.force_normal_boot=`) are dropped.

Every start with kexec, from `images/` or from a `linux` entry, ends the same way (`handover` in `src/kexec.rs`), so that a failure ends by itself and leaves a trace:

- The menu gives the panel back to the kernel console. The last lines stay readable: the addresses, each CPU that stops, `Bye!`.
- `/dev/watchdog0` is opened with 30 s and fed once. A driver that hangs in its shutdown then ends in a reset. Without this the kernel feeds the watchdog that the bootloader left running, for ever. The next kernel must take the watchdog over within these 30 s; `qcom_wdt` does.
- `panic_on_oops` is set, so a crash on the way out reboots after 10 s (`panic=10`) and does not leave a shell on half a machine.
- The CPU frequency governor is `performance`: on 6.12, CPU7 would not go offline with `schedutil`.
- The addresses go to `tb371fc-linux/logs/last-kexec.txt`, and the card is made read-only before the jump.

If the kernel refuses the jump, the watchdog, `panic_on_oops` and the card go back to what they were.

**UniXNU images** (UniXNU-tb371fc, first light) are boot images too. The menu recognises their loader and keeps the place that it copies XNU to, and its RAM log, free. XNU draws on the bootloader's framebuffer. With msm loaded (the diagnostic shell, an installed system) the start is refused: msm turns the panel off on the way out.

Tested on QEMU with Linux 7.3.10: the start with the keys and with `bootmenu.once`, a hang in `device_shutdown` (reset after 30 s; without the watchdog step none within 75 s) and an oops while the CPUs stop (reboot after 10 s). **Not yet run on the tablet**, and only `simple` is accepted as the framebuffer's name.

**Recoveries built for this port** (a TWRP or an OrangeFox on our 6.12 kernel) are the target case. Such an image carries no DTB of its own and runs on the running tree, which is exactly its kernel's tree. Downstream vendor images (Lenovo's 4.19) are best effort: they also expect fixups ABL makes beyond `/memory`. The bundled stock recovery therefore uses the full tree captured on Android.

**Planned: TWRP for the TB371FC.** Build it from our kernel and DT with the `twrp_device` tree. Then drop `twrp.img` into `images/`, or bundle it in place of the stock recovery. TWRP's touch, display and storage come from the same drivers and the same calibration (below).

- **Fedora 45 on the card (planned):** btrfs root partitions with `root` entries. Our kernel stays in recovery_a, and its modules go into a read-only tmpfs over the root's `/usr/lib/modules/<rel>`. `dnf system-upgrade` therefore works for the whole userspace, and the root needs no kernel package. To ship kernel updates through dnf later, a package can install a `linux` entry whose kernel the menu starts with kexec.
- **UniXNU, Windows on ARM (Project Niubi):** `linux` entries. The purgatory hands over the arm64 Linux boot protocol (x0 = DTB). UniXNU's loader takes that directly. Windows needs UEFI, so its entry starts U-Boot built with `CONFIG_LINUX_KERNEL_IMAGE_HEADER` (or an edk2 port), which then offers UEFI.
- **Recovery:** the bundled stock recovery and any recovery image on the card, through kexec (see below). Whether Lenovo's 4.19 kernel survives a kexec from ours is untested. A TWRP built for this port can go on the card or replace the bundled stock one.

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

- **Touch:** the kernel reports the panel in landscape (patches 0078 and 0079, properties in the device tree), so the menu and libinput use the axes as they are. Portrait axes tell an older kernel, and only then the menu turns them. The pen device is ignored. The touch panel is a DRM panel follower, so it needs the msm display driver. msm replaces simplefb's fb0 with a DRM fbdev that can't be mmapped for drawing: on 2026-12-18 that left the screen black. So the menu draws on simplefb until msm is up, then switches to KMS (`src/drm.rs`): a dumb buffer on the connected connector's CRTC, keeping the running mode. It takes over only after `/init` has run the panel's fbdev blank cycle (the r30 cure for the black first modeset) and loaded touch (`/run/display.done`). A SETCRTC off/on 0.5 s apart in place of that cycle left the panel black on 2026-12-18.
- **Keys:** the PON keys (`qcom-pon`) and the gpio Vol+ come from the same DT and modules as the systems.
- **Kernel and modules:** card systems run this very kernel, with its signed modules overlaid read-only.

**2026-12-22: the menu stayed dark again, so `/init` loads msm only after the choice.** Loading it under the menu took the screen away about 0.2 s after the first frame, until the panel cure and touch were done about 8 s later. The countdown ran on in the dark. Now the menu stays on the bootloader's lit framebuffer, and the countdown only counts seconds in which a frame was shown. The cost is touch: the menu is used with the volume keys and the power key. Touch can return once msm takes over the lit display without blanking it.

Still open on the device: whether a vendor kernel started with kexec copes with a display that msm already drove (the menu leaves msm unloaded, so this only matters once touch arrives).

## On the device

2026-12-18, r49 kernel plus this menu (`r49m`: a second cpio appended to the r49 ramdisk):

- First try: `/init` loaded msm under the menu. msm took fb0 at 2.9 s and its fbdev refused the mmap, so the screen stayed black. Fixed by loading msm only after the choice.
- Second try:
  - The menu draws on simplefb and the volume and power keys work. The settings block was written: `default=card`, `theme=light`, `timeout=30`, read back as `TBBM1` with the AVB footer in the last block untouched.
  - The menu's log and the initramfs dmesg land in `tb371fc-linux/logs/` on the card, whatever is chosen. The dmesg copy holds the bootloader's command line (device identifiers): keep it on the card.

## Building

```sh
cargo build --release --target aarch64-unknown-linux-musl   # linker: rust-lld (.cargo/config.toml)
cargo test --release
```

`BOOTMENU=<binary> tools/mkramdisk.sh` puts the binary and [`boot/init`](../../boot/init) into the ramdisk. An image that bundles the stock recovery (from `prepare-stock-recovery.py`) contains the device's own device tree, which carries its serial number, so it is device-local: never commit or publish it.

The menu was developed in [TB371FC-6.12](https://github.com/cyjin-yl/TB371FC-6.12) until 2026-12-25. Its history came along; this is the only place where it is changed now.
