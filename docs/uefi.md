# UEFI, Secure Boot and a TPM: plan

Idea of the user, 2026-12-24. Nothing here has been built or run on the tablet yet.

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

1. Find out where the UEFI keeps its variables. It must not write to RPMB, or to a partition outside `recovery_a`.
2. Compare the memory map with the one of our tablet and our kernel.
3. Run the open parts in QEMU.
4. Start it once from the boot menu, with `recovery_a` as the way back. Our kernel takes over a lit panel from the boot loader; whether it still can after the UEFI is open.
