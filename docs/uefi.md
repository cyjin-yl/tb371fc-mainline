# UEFI, Secure Boot and a TPM

Idea of the user, 2026-12-24. **State (2026-12-26): the tablet's own kernel starts through it on QEMU with Secure Boot on (from boot-image ramdisk or from a GPT microSD image via our source-only SDCC2 driver). [It runs on the tablet too](#on-the-tablet-2026-12-30), with and without Secure Boot, up to the Fedora desktop (2026-12-30, started from the card with kexec).** What a first start needs is [below](#a-first-start-on-the-tablet).

## What exists

The [Renegade Project](https://github.com/edk2-porting/edk2-msm) (EDK2 for Snapdragon, BSD-2-Clause) has a target for this tablet, `Platform/Lenovo/sm8250/tb371fc.dsc`. It makes an Android boot image that the boot loader starts in place of a kernel. As it is, its memory map does not fit this tablet, and it contains about 30 drivers taken from vendor firmware.

[`uefi/`](../uefi/) has our changes to it, as patches on a fixed revision:

| File | Content |
|---|---|
| `0001-*.patch` | The memory map of the 8 GB tablet |
| `0002-*.patch` | `tb371fc-min`, a small image for a first start, from source only |
| `0003-*.patch` | A library without which no target builds with Secure Boot |
| `0004-*.patch` | Source-only SM8250 SDCC2 (microSD) storage driver (`SdhciMsmDxe` + EDK2 `SdMmcPciHcDxe`/`SdDxe`) and GCC MMIO map |
| `0005-*.patch` | Restrict GOP cache maintenance to the written rectangle |
| `edk2-patches/0001-*.patch` | Upstream EDK2 fix: preserve OCR across inquiry/init `ACMD41` in `SdCardIdentification` |
| `edk2-patches/0002-*.patch` | Fix reverse video moves and copy contiguous scan lines in one call |
| `build.sh` | Gets the sources, builds the small image, makes test keys, ramdisk FAT images and GPT SD card images |
| `check-map.py` | Checks the map against the memory of the tablet. `build.sh` stops if it fails |

```sh
uefi/build.sh keys KEYS                        # test keys; keep them out of git
uefi/build.sh build --keys KEYS                # uefi-work/out/uefi.kernel.gz; without --keys: no Secure Boot
uefi/build.sh disk LINUX.efi uefi.disk KEYS    # the "ramdisk", with the signed kernel
uefi/build.sh sdcard LINUX.efi sd.img KEYS     # GPT SD card image (FAT32 ESP) with the signed kernel
tools/pack.py pack --kernel uefi-work/out/uefi.kernel.gz --ramdisk uefi.disk --dtb BOARD.dtb --output uefi.img
```

## Check the firmware display path

Use a **fresh** `WORK` directory after a patch change. The builder reuses trees marked
`.patched`. Apply both patch sets together. The pinned EDK2 code started reverse
video moves one row too late, so its writes did not match the GOP destination.

The following x86-64 Linux check runs the patched SimpleFbDxe, FrameBufferBltLib
and BaseMemoryLib copy loop on a 2944 × 1840 memory buffer. It checks whole-frame
contents against a snapshot, readback, overlap in both directions, full-width
scrolls, boundaries and invalid calls. It records cache ranges through a test
hook. No firmware binary, guest, display or physical cache is involved.

```sh
work=${WORK:-uefi-work}
cc -std=gnu11 -Wall -Werror -Wno-unused-but-set-variable -O2 -fno-strict-aliasing -fshort-wchar -DMDEPKG_NDEBUG \
  -I"$work/edk2/MdePkg/Include" -I"$work/edk2/MdePkg/Include/X64" \
  -I"$work/edk2/MdeModulePkg/Include" -I"$work/msm/Silicon/Qualcomm/QcomPkg/Drivers/SimpleFbDxe" \
  -I"$work/edk2/MdePkg/Library/BaseMemoryLib" "$work/edk2/MdePkg/Library/BaseMemoryLib/CopyMem.c" \
  uefi/test-simplefb.c "$work/edk2/MdeModulePkg/Library/FrameBufferBltLib/FrameBufferBltLib.c" \
  -o "$work/test-simplefb"
"$work/test-simplefb"
```

With 64-byte lines the previous full-frame flush covered 338,560 lines on each
call. The aligned 8 × 19 update now covers 19, readback covers zero and full
screen fills still cover 338,560. A full-width 1,839-row scroll uses one
overlap-safe copy. These are operation counts. Per-row barriers, cache state
and panel timing still affect elapsed time.

## What it would give

| Use | Value |
|---|---|
| Boot menu, and any system with a standard EFI loader | microSD (SDCC2) storage works from source on QEMU; still no driver for UFS, keys, touch or USB, so no interactive menu yet |
| Secure Boot | Real check of the kernel's signature with our own keys. **Weak root:** the boot loader is unlocked, so the UEFI image itself, with the keys in it, can be replaced |
| TPM 2.0 | [For virtual machines only](#a-software-tpm). No protection for the tablet |
| UniXNU | Perhaps the EFI environment for the loader. macOS does not use a TPM |

`SecureBoot` = 1 under Linux, and a higher level in fwupd, would only say that this UEFI checked the kernel. It does not say that the tablet resists an attacker. The image prints both facts on the screen, and `TPM: none`.

## Memory map

`PlatformMemoryMapLib.c`, compared with `/proc/iomem` of Android and of our kernel, our device tree, `sm8250.dtsi`, and the public source of the boot loader:

| Range | Was | Now | Why |
|---|---|---|---|
| `0x80000000`–`0x805fffff`, `0x80b00000`–`0x85dfffff`, `0x86200000`–`0x8befffff` | reserved, but mapped | reserved, not mapped | Hypervisor, secure world, DSP firmware. The CPU may read ahead in a mapped range, and a locked range answers with an abort |
| `0x85e00000`–`0x861fffff` | reserved | free | Android and Linux use it as normal memory |
| `0x8bf00000`–`0x904fffff` | **free** | reserved, not mapped | Secure heap of the CDSP |
| `0xa0000000`–`0xafffffff` | free | in use until the system runs | The boot loader puts the image, the device tree and the ramdisk here |
| `0xb0000000`–`0xb04fffff` | reserved, last 1 MiB twice | reserved | Android needs only the first 512 KiB. The rest is caution taken over from the old map |
| `0xb0500000`–`0xbbafffff` | free, up to `0xbcbfffff` | free | The memory ends at `0xbbafffff` |
| `0x200000000`–`0x27fffffff` | missing | free | The last 2 GB |

- **`0xff800000`–`0xffffffff` was a wrong entry in this page.** Linux chooses that range itself (`adsp-rpc-remote-heap`); it is normal memory.
- Left as they were, and right: panel memory `0x9c000000` (splash and panel timing, 36 MiB reserved), stack `0x9ff90000`, UEFI heap `0xc0000000` (224 MiB), UEFI image `0xce000000` (7 MiB). None touches a reserved range.
- The small image also compares the map with the `/memory` that the boot loader reports. If it does not fit (another model, less memory), it stops with a message and restarts.

## What the boot loader hands over

From the public ABL source, and from addresses seen on this tablet:

- It unpacks a gzip kernel, wants an arm64 image header, and ignores the load addresses in the boot image header. The image goes to `0xa0080000`, the ramdisk to the end of the window below `0xb0000000`, the device tree 2 MiB below the ramdisk. The formula for the ramdisk gives exactly the address that Android shows (`0xafec2000`).
- It starts the image at EL1 with the MMU off and the device tree in `x0`.
- The target packs a version 1 image with the device tree behind the kernel. That form is not tested on this tablet. **Use `tools/pack.py` (version 2, our device tree); that one is known to start.**
- The first bytes of the small image (`shim.S`) are such a header. They copy the UEFI to `0xce000000` and start it.

## The binary drivers

`UFSDxe`, `TzDxe`, `ScmDxe`, `ShmBridgeDxe` and the others come from [`edk2-msm-binary`](https://github.com/edk2-porting/edk2-msm-binary). **That repository has no licence, so neither the files nor an image that contains them may go into a repository or a release of ours.** We did not disassemble them.

| | Source |
|---|---|
| `ScmDxe` and `TzDxe` start as soon as there is any disk, also a RAM disk. `ShmBridgeDxe` always starts. `UFSDxe` starts after `SmemDxe` | their dependency sections |
| The SCM interface can load secure apps, provision or **erase the RPMB key**, blow software fuses and move the rollback version. The UFS interface can write, and can switch the boot LUN | public Qualcomm headers, ABL source |
| At the end of the boot stage ABL tells the secure world so ("milestone"), so some services may be closed by the time these drivers run | ABL source |
| **Unknown:** which of these calls the drivers make by themselves, at start or when the system takes over | |

So the full target can not be called safe for UFS and RPMB, and a first start should not use it.

## The small image

Only source code. Includes a source-only SM8250 SDCC2 (microSD) driver, and still no driver for UFS, USB, keys, PMIC, SCM or TrustZone; one kind of call into the secure world, PSCI for the restart. **It has no code that could touch UFS or RPMB.** It connects SDCC2 (when present) and the boot-image ramdisk, then starts `EFI/BOOT/BOOTAA64.EFI` from any discovered FAT file system (GPT/MBR ESP on microSD, or the read-only boot-image ramdisk).

- Variables live in memory. With `--keys`, PK, KEK and db are therefore enrolled at every start. If that fails, nothing is started.
- With Secure Boot the command line of the boot image is dropped, since it is not signed. The kernel needs a built-in one. The device tree is not signed either.
- If nothing can be started, it restarts after 20 s.
- There is no ACPI, so it is for Linux with our device tree, not for Windows.

## Storage driver from source (SDCC2 / microSD)

Issue #20 requires storage support built strictly from source, without the unlicensed binary drivers from `edk2-msm-binary` and without touching RPMB. Because Fedora's root file system and kernel live on the microSD card and SDHCI is an open specification with no RPMB partition, `tb371fc-min` implements **SM8250 SDCC2 (`sdhc_2`, `0x08804000`)** first and intentionally leaves UFS (`0x01d84000`) untouched.

### Architecture (BSD-2-Clause-Patent, pure source)

- **`SdhciMsmDxe`** (`Platform/Lenovo/sm8250/tb371fc-min/SdhciMsmDxe/`, original source):
  - Maps SM8250 GCC (`0x00100000`, 2 MiB) in `PlatformMemoryMapLib.c` (no change to RAM ranges; `check-map.py` stays at 29 ranges, 0 faults).
  - Enables `gcc_sdcc2_ahb_clk` (`0x00114008`) and `gcc_sdcc2_apps_clk` (`0x00114004`) using XO 19.2 MHz (`0x00114010` = `0x1`, `0x0011400c` update). If `gcc_sdcc2_ahb_clk` `CLK_OFF` does not clear (e.g. QEMU without `sdcc2-reference=on`), the driver skips registration cleanly without touching `0x08804000`.
  - Verifies `SDHC_HOST_VERSION` (`0x0fe`) and `CORE_MCI_VERSION` (`0x318`), programs MSM v5 `CORE_VENDOR_SPEC` (`0x20c` = `0xa1c`) and `CORE_PWRCTL_MASK` (`0x244` = `0xf`), and handles the MSM `PWRCTL` handshake (`0x240`/`0x248`/`0x24c`) on reset, power-on, and `ExitBootServices`.
  - Switches TLMM GPIO 75 (`0x0f54b000`, BayHub BH201 microSD redriver power enable, active high) on `BUS_ON`/`BUS_OFF` with the 100 ms post-power-on delay (`post-power-on-delay-ms`), and reads TLMM GPIO 14 (`0x0f90e004`, card detect, active high) as fallback when internal `PRESENT_STATE[16]` is unwired.
  - Installs `EDKII_SD_MMC_OVERRIDE_PROTOCOL` to keep the bus strictly in 3.3 V 4-bit DS/HS mode at the 19.2 MHz XO clock (no 1.8 V signaling switch and no analog DLL tuning) and registers `0x08804000` (`0x1000` bytes) via `NonDiscoverableDeviceRegistrationLib`.
  - On `ExitBootServices`, stops SD clock/bus power, acknowledges `BUS_OFF`, and lowers GPIO 75 so Linux takes over from a clean 3.3 V quiescent state.
- **EDK2 upstream drivers**: `NonDiscoverablePciDeviceDxe`, `SdMmcPciHcDxe`, and `SdDxe`, feeding the existing `DiskIoDxe`, `PartitionDxe`, and `FatDxe`.
- **EDK2 `SdDevice.c` fix** (`uefi/edk2-patches/0001-*.patch`): removes a redundant `Ocr = 0` before the `ACMD41` initialization loop in pinned EDK2 `e7aac7fc` so step 5 sends the voltage window returned by step 4 (required by SD Physical Layer Spec 3.01 and QEMU's `sd-card`).

### Hardware initialization boundary (real tablet vs. QEMU)

| Resource | Handled by `SdhciMsmDxe` | Notes for real tablet first start |
|---|---|---|
| GCC SDCC2 clocks (`0x00114000`–`0x00114010`) | Yes (XO 19.2 MHz, bypass /1) | Matches `gcc-sm8250.c`; no PLL reprogramming needed for 3.3 V DS/HS |
| SDCC2 standard + MSM v5 registers (`0x08804000`) | Yes (`PWRCTL`, `VENDOR_SPEC`, SDHCI v3) | Stays at 3.3 V 4-bit DS/HS; no 1.8 V switch or DLL tuning |
| TLMM GPIO 14 (CD, `0x0f90e000`) & GPIO 75 (BH201 power, `0x0f54b000`) | Yes | Active high per `sm8250-lenovo-tb371fc.dts` |
| PMIC rails `vreg_l9c_2p7` (`vmmc`) & `vreg_l6c_2p9` (`vqmmc`) | **No** (no RPMh/SPMI driver) | Depends on ABL leaving the rails on, or a future source-only RPMh/VRM driver. Not yet tested on physical hardware |
| `sdc2` pad pinctrl (`SDC2_CTL` at `0x0f9b7000`) | **No** (left as ABL configured) | Drive strength / pull-ups on clk/cmd/data depend on ABL state until verified on hardware |
| UFS (`0x01d84000`) & RPMB | **Never touched** | Zero UFS, SCM, or TrustZone calls in `tb371fc-min` |

## Tested in QEMU (2026-12-24)

Kernel: 7.3.10, very small configuration with EFI. Keys: made for the test. "Board" is [our model of the tablet](https://github.com/cyjin-yl/qemu-tb371fc) with the image loaded at `0xa0080000`; "virt" is QEMU's own machine with AAVMF from the same EDK2 revision.

| Test | Board, small image | virt, AAVMF |
|---|---|---|
| Kernel signed with our key | starts, `SecureBoot` = 1 | starts, `SecureBoot` = 1 |
| Kernel without a signature | refused | refused |
| Kernel signed with another key | refused | refused |
| Memory map in Linux | as in the table above, 8 GB | – |
| Ramdisk without a file system | message, restart | – |
| Text on the panel | readable, screenshot checked | – |
| Software TPM | none, and says so | found, see below |

The real boot loader hands over at EL1, and the board model at EL2. So the small image was also started at EL1, through a few instructions in front of it: it starts the kernel, refuses the unsigned one and restarts there too. The kernel then ran on one CPU only, because the model starts the other CPUs at EL2.

AAVMF of this revision needed one line to start here: `ArmMmuPeiLib` for all PEI modules. Otherwise it writes to its own flash and stops.

The **full target** builds with patches 1 and 3 (debug, and debug with Secure Boot), on our machine only. It was not run. In it Secure Boot stays off even in that build: nothing enrols the built-in keys.

### The tablet's own kernel (2026-12-25)

The kernel, modules and ramdisk of image `sel2`, with the ramdisk and `configs/cmdline.txt` built into the kernel, signed, on the board model with 8 GB:

| Test | Result |
|---|---|
| Signed | Verified and started; `/init` of our ramdisk runs ("USERSPACE UP" after 4 s) and looks for the SD card, which the model run did not have |
| The same kernel, not signed | "Refused: BOOTAA64.EFI is not signed with a key of this image", restart after 20 s |
| Signed, with the tablet's full device tree | Runs until `qcom_pdc_probe`, then an external abort: the model has no PDC at `0x0b230000`. A limit of the model, so the run above used the model's own device tree |

The kernel is 66 MB, the FAT disk 68 MB, the UEFI 0.5 MB: a boot image of these stays under the 99 MiB of `recovery_a`. How to build it: [`uefi/kernel.sh`](../uefi/kernel.sh). (Run as it is on 2026-12-25; the kernel that it built, signed with `uefi/build.sh disk`, started under Secure Boot on QEMU and reached `/init`.)

If the kernel prints nothing: `console=tty0` is the panel. Add `console=ttyMSM0,115200 earlycon` for QEMU, or read the log from the memory: the monitor's `memsave` on the address in `log_buf` (from `System.map`) also works after a panic.


### SDCC2 microSD storage driver in QEMU (2026-12-26)

Tested on `cyjin-yl/qemu-tb371fc@8fc90e42` (CI run `51803503709`) with `-M tb371fc,sdcc2-reference=on` (8 GB RAM, `-d guest_errors`, zero `qcom-sm8250-sdhci` guest errors), using a minimal arm64 Linux 6.12.10 EFI kernel with built-in `/init` reading `efivarfs`:

| Test | Command / Setup | Result |
|---|---|---|
| Signed kernel on GPT FAT32 SD card (EL2) | `uefi/build.sh sdcard ... KEYS`, no `-initrd`, `-device sd-card,drive=sd0` | SDCC2 detected (`host=0x2402 mci=0x10000071`), GPT ESP mounted (`SD(0x0)/HD(1,GPT,...)`), Secure Boot verified, `ExitBootServices` quiesced SDCC2, `/init` reached (`USERSPACE UP`, `SecureBoot efivar=1`) |
| Signed kernel on GPT FAT32 SD card (EL1) | Same with `boot-el=1` (matching ABL handoff) | Verified and started; `/init` reached (`USERSPACE UP`, `SecureBoot efivar=1`) |
| Unsigned kernel on GPT SD card | `uefi/build.sh sdcard` without keys | Refused (`Access Denied`), restart after 20 s; kernel not started |
| Tampered kernel on GPT SD card | Signed image with 1 byte flipped | Refused (`Access Denied`), restart after 20 s; kernel not started |
| Wrong-key signed kernel on GPT SD card | Signed with a separate test key not in `db` | Refused (`Access Denied`), restart after 20 s; kernel not started |
| Regression: ramdisk without `sdcc2-reference` | `-M tb371fc -initrd uefi.disk` | `SdhciMsmDxe` skips cleanly on gated `gcc_sdcc2_ahb_clk`; ramdisk kernel verified and reached `/init` (`SecureBoot efivar=1`) |
| Regression: empty SD slot + ramdisk | `-M tb371fc,sdcc2-reference=on -initrd uefi.disk` | `GPIO14=0 PRESENT_STATE=0`, falls back to ramdisk; reached `/init` (`SecureBoot efivar=1`) |
| Regression: `uefi/kernel.sh` + `sdcard` | Kernel built via `uefi/kernel.sh`, signed into GPT SD card | Verified and reached `/init` (`SecureBoot efivar=1`) |

**Not yet verified on the physical tablet:** whether ABL leaves `vreg_l9c_2p7`/`vreg_l6c_2p9` powered and `sdc2` pins configured at 3.3 V before handing over to UEFI, how the physical BayHub BH201 redriver behaves on cold boot vs. kexec, and real-silicon SDCC2 timing/card-detect electrical behavior.

**QEMU can not show:** whether a range is really locked by the hypervisor or the secure world, how the real boot loader leaves caches, watchdog and panel, reading ahead by the CPU, and anything the binary drivers do.

## A first start on the tablet

Needs:

1. **A kernel with EFI.** Done: the kernel of image `sel2` has `CONFIG_EFI` and `CONFIG_EFI_STUB` and runs on the tablet the normal way. A copy with command line and ramdisk built in passes on QEMU (above). They have to be built in, because with Secure Boot the UEFI drops the command line of the boot image, and the ramdisk slot holds the FAT disk.
2. The debug image without Secure Boot, then with it.
3. One of two ways in. **kexec** from our running Linux writes to no partition, but the device tree and ramdisk have to be placed inside `0xa0000000`–`0xafffffff`, and the panel and the DSPs are then not in the state the boot loader leaves. Or `recovery_a` with a backup, as for our kernels: the state is the real one, at the price of one write to UFS by the flashing tool. `fastboot boot` is refused by this boot loader.
4. A person at the tablet who can hold the power button, and the user's word for that start.

Risk: it stops with a black or frozen screen. The recovery entry is used once, so a forced restart leads back to Android. Do not count on the watchdog: it has not reset the tablet in earlier hangs. Damage to UFS or RPMB is not expected, since there is no code for it. Open: whether the panel is still lit when the UEFI writes to it, and whether our kernel takes it over afterwards.

## First try (2026-12-30)

**The UEFI did not start.** An earlier version of this section said that it did. That came from what was seen on the panel, before the log was read, and was wrong. The log: `boot menu: root images/uefi-first.img`, then `root image mount failed`. The menu took the image for a root file system and stopped in its diagnostic shell. The white text was the log of our normal kernel (7.3.11), and "failed to init core: -517" is `ath11k_pci`, which waits there for a part that this shell does not start.

No partition was written.

<a id="on-the-tablet-2026-12-30"></a>

## Third try (2026-12-30): it runs

**The UEFI starts on the tablet, and our kernel starts from it.** Read over the USB serial shell of that kernel:

- `efi: EFI v2.7 by TB371FC, unlocked boot loader`, `/sys/firmware/efi/efivars` is filled, `efi_pstore` registered.
- The kernel is the 7.3.10 from the disk inside the UEFI image, not the tablet's 7.3.11.
- `simplefb` has the panel, then `msm` takes it over without an error in the log.
- There is no `SecureBoot` variable: this is the image without Secure Boot.
- From the hand-over by the first kernel to USB of the second one: 2 s.

The second try, a quarter of an hour earlier, was the same start without a way to read the log.

**The SD card fails in the second kernel, cause found:** `mmc0: tuning execution failed: -5`. `sdc2_clk`, `sdc2_cmd` and `sdc2_data` are at 2 mA instead of 16 mA. Our 7.3.11 kernel has patch 0085, which puts them to sleep at 2 mA when the slot is idle. The device tree in this UEFI image was from before 0085 and has no active state for these pins, so they stay as the last kernel left them. Unbinding and binding `sdhci_msm` does not help. **Rule: give the UEFI image a device tree with 0085.** **Tested the same day:** the same image with the device tree of the 7.3.11 image finds the card (SDR104) and starts Fedora from it up to the desktop, with no failed unit. `fwupdmgr security` then says "UEFI bootservice variables: Locked", still HSI:0.

How the log was read without anybody at the keys: the menu's default was set to `shell` (settings block in `recovery_a`), so the second menu opened the USB serial shell by itself. Afterwards the old default has to be put back. A kernel built with `tb.shell` on its command line does the same without touching the setting.

## With Secure Boot (2026-12-30)

Same recipe with `build.sh build --keys` and the kernel signed with the test key `db`. On QEMU first: "Secure Boot: on", and a disk with an unsigned program is refused. Then on the tablet, Fedora from the card:

- efivars: `SecureBoot` = 1, `SetupMode` = 0, `PK`, `KEK` and `db` are there.
- `fwupdmgr security`: UEFI secure boot **Enabled**, UEFI platform key **Valid**, UEFI bootservice variables **Locked**.
- Still HSI:0. Missing for level 1: a TPM, firmware updates over fwupd, a known CPU. Lockdown is "Unknown", because the kernel does not have that LSM.
- **`efivarfs` was not mounted**, and then fwupd says "secure boot: Not found". systemd mounts it at the start, and it was a module. Now `CONFIG_EFIVAR_FS=y`, not tested yet; until such a kernel runs: `modprobe efivarfs`, mount it, restart fwupd.

**This gives no real protection.** The keys are test keys, the boot loader is unlocked and checks nobody, and the image is started by a menu that anybody can change.

Not tested: a start by the boot loader itself instead of kexec, and the refusal of an unsigned kernel on the tablet itself.

What was prepared:

1. `uefi/build.sh build`, then `uefi/build.sh disk LINUX.efi uefi.disk` with a kernel from `uefi/kernel.sh`.
2. **The device tree needs two more entries in its memory reservation block**: `0x90500000`+`0xbb00000` and `0x9e300000`+`0x1d00000`. The menu puts everything into the lowest free window, about `0x90600000`, but this UEFI accepts the device tree and the disk only in `0xa0000000`-`0xafffffff`. With the entries the kernel lands at `0xa2480000`. Entries of that block, unlike nodes in `/reserved-memory`, are dropped by the EFI stub, so Linux loses no memory.
3. Pack it with `tools/pack.py`, copy it to `images/` on the card, and check the plan first, from Fedora: `tb-bootmenu kexec-plan KERNEL DTB DISK CMDLINE OUT` prints the addresses and loads nothing.
4. `tb-boot-next NAME.img`, the bare file name. `image:images/NAME.img` is for root file systems; with it the first try failed. The menu forgets the choice as it reads it, so the next start is the normal one. It also arms the watchdog with 30 s, which UEFI and kernel have to beat.

The image holds firmware of the tablet. Do not publish it.

## A software TPM

**For a virtual machine: works.** `swtpm` runs as a process on the host, and its state directory is the chip. Windows 11 on ARM asks for this together with Secure Boot.

```sh
mkdir tpm
swtpm socket --tpm2 --tpmstate dir=tpm --ctrl type=unixio,path=tpm/sock --daemon --terminate
qemu-system-aarch64 -M virt ... \
  -drive if=pflash,format=raw,readonly=on,file=AAVMF_CODE.fd \
  -drive if=pflash,format=raw,file=VARS.fd \
  -chardev socket,id=c,path=tpm/sock -tpmdev emulator,id=t,chardev=c \
  -device tpm-tis-device,tpmdev=t
```

- AAVMF has to be built with `TPM2_ENABLE` and `SECURE_BOOT_ENABLE`. `VARS.fd` is one file per machine. `virt-fw-vars` puts the keys in; Windows needs Microsoft's.
- Tested once with TCG: the firmware finds the TPM and measures the Secure Boot variables, Linux finds `tpm0` and reads PCR 7. That was with a device tree (`acpi=off`). With ACPI the firmware also uses it, but our very small kernel did not find it; we did not look into why. **Windows itself is not tested.**
- It protects the guest from itself only. Whoever controls the host reads and changes `tpm/`. Encrypt that directory with the host's disk, and back it up together with the machine: without it BitLocker asks for the recovery key.

**For the tablet: no.** A TPM is of use because the system it watches can not change it. A software TPM inside this UEFI or inside Linux would be memory that the same system controls, its state would have to be stored by that system, and the first measurement would come from an image that anyone can replace. So we do not add one, not even to satisfy a check. The tablet has a real secure world, but we have no TPM program for it that it would accept.
