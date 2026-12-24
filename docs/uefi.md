# UEFI, Secure Boot and a TPM: plan

Idea of the user, 2026-12-24. Nothing here has been built or run on the tablet yet. **Do not start the target as it is: its memory map does not fit this tablet, see below.**

## What exists

The [Renegade Project](https://github.com/edk2-porting/edk2-msm) (EDK2 for Snapdragon, BSD-2-Clause) **already has a target for this tablet**: `Platform/Lenovo/sm8250/tb371fc.dsc`, with its own memory map, ACPI tables and device tree. It makes an Android boot image that the boot loader starts in place of a kernel. Read on 2026-12-24, source only:

- `SECURE_BOOT_ENABLE` exists as a build switch for the SM8250.
- There is a TPM table for some other chips (for example SM8150), none for the SM8250.
- Drivers for storage, buttons and so on come as binaries from `edk2-msm-binary`. Their licence is not checked.

## What it would give

| Use | Value |
|---|---|
| Boot menu, and any system with a standard EFI loader | Real. One boot image, and kernels are updated as files |
| Secure Boot | Real check of the kernel's signature with our own keys. **Weak root:** the boot loader is unlocked, so the UEFI image itself can be replaced |
| TPM 2.0 | Only a software TPM. Whoever controls Linux or the image controls it. Fine for virtual machines (Windows on ARM needs one), no protection for the tablet itself |
| UniXNU | Perhaps the EFI environment for the loader. macOS does not use a TPM |

fwupd may show a higher level with these. That would say that the parts exist, not that the tablet resists an attacker; [the page on device security](device-security.md) has to say so too.

## Before a first start on the tablet

1. **Variables: answered, from the source.** They live in memory only (`PcdEmuVariableNvModeEnable|TRUE` in `QcomCommonDsc.inc`), so this part writes to no partition and not to RPMB. The price: every variable is gone after a restart. Keys for Secure Boot have to be built into the image (`SecureBootDefaultKeysDxe` is there for that), and the boot order cannot be saved. What the binary drivers `TzDxe`, `ScmDxe` and `UFSDxe` write by themselves is not known.
2. **Memory map: correct it,** see the table.
3. Run the open parts in QEMU.
4. Start it once from the boot menu, with `recovery_a` as the way back. Our kernel takes over a lit panel from the boot loader; whether it still can after the UEFI is open.

## Memory map against the tablet

`PlatformMemoryMapLib.c` of the target, against `/proc/iomem` of our kernel (2026-12-24, 8 GB model):

| Range | The target | Our kernel |
|---|---|---|
| `0x8bf00000` to `0x904fffff` | free memory | reserved |
| `0xb0400000` to `0xb04fffff` | twice: end of `PSTORE` and start of `HLOS 7` | normal memory |
| `0xbbb00000` to `0xbcbfffff` | free memory (end of `HLOS 7`) | not in the memory the boot loader hands over |
| `0xff800000` to `0xffffffff` | free memory | reserved |
| `0x200000000` to `0x27fffffff` | missing: the map ends at 6 GB | normal memory |

A UEFI that uses memory which the secure world or the hypervisor has locked stops with an abort, at a place that depends on what it puts there. Since the comment in the source speaks of the OnePlus 8 Pro, the map may come from there; we have not checked.
