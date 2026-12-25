# UEFI, Secure Boot and a TPM

Idea of the user, 2026-12-24. **State (2026-12-25): the tablet's own kernel starts through it on QEMU with Secure Boot on. Nothing has been started on the tablet.** What a first start needs is [below](#a-first-start-on-the-tablet).

## What exists

The [Renegade Project](https://github.com/edk2-porting/edk2-msm) (EDK2 for Snapdragon, BSD-2-Clause) has a target for this tablet, `Platform/Lenovo/sm8250/tb371fc.dsc`. It makes an Android boot image that the boot loader starts in place of a kernel. As it is, its memory map does not fit this tablet, and it contains about 30 drivers taken from vendor firmware.

[`uefi/`](../uefi/) has our changes to it, as patches on a fixed revision:

| File | Content |
|---|---|
| `0001-*.patch` | The memory map of the 8 GB tablet |
| `0002-*.patch` | `tb371fc-min`, a small image for a first start, from source only |
| `0003-*.patch` | A library without which no target builds with Secure Boot |
| `build.sh` | Gets the sources, builds the small image, makes test keys and the disk |
| `check-map.py` | Checks the map against the memory of the tablet. `build.sh` stops if it fails |

```sh
uefi/build.sh keys KEYS                     # test keys; keep them out of git
uefi/build.sh build --keys KEYS             # uefi-work/out/uefi.kernel.gz; without --keys: no Secure Boot
uefi/build.sh disk LINUX.efi uefi.disk KEYS # the "ramdisk", with the signed kernel
tools/pack.py pack --kernel uefi-work/out/uefi.kernel.gz --ramdisk uefi.disk --dtb BOARD.dtb --output uefi.img
```

## What it would give

| Use | Value |
|---|---|
| Boot menu, and any system with a standard EFI loader | Real, but not with the small image: it has no driver for storage, keys or USB |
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

Only source code. No driver for UFS, SD card, USB, keys, PMIC, SCM or TrustZone; one kind of call into the secure world, PSCI for the restart. **It has no code that could write to UFS or RPMB.** It starts `EFI/BOOT/BOOTAA64.EFI` from the ramdisk of the boot image, which it can only read.

- Variables live in memory. With `--keys`, PK, KEK and db are therefore enrolled at every start. If that fails, nothing is started.
- With Secure Boot the command line of the boot image is dropped, since it is not signed. The kernel needs a built-in one. The device tree is not signed either.
- If nothing can be started, it restarts after 20 s.
- There is no ACPI, so it is for Linux with our device tree, not for Windows.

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

**QEMU can not show:** whether a range is really locked by the hypervisor or the secure world, how the real boot loader leaves caches, watchdog and panel, reading ahead by the CPU, and anything the binary drivers do.

## A first start on the tablet

Needs:

1. **A kernel with EFI.** Done: the kernel of image `sel2` has `CONFIG_EFI` and `CONFIG_EFI_STUB` and runs on the tablet the normal way. A copy with command line and ramdisk built in passes on QEMU (above). They have to be built in, because with Secure Boot the UEFI drops the command line of the boot image, and the ramdisk slot holds the FAT disk.
2. The debug image without Secure Boot, then with it.
3. One of two ways in. **kexec** from our running Linux writes to no partition, but the device tree and ramdisk have to be placed inside `0xa0000000`–`0xafffffff`, and the panel and the DSPs are then not in the state the boot loader leaves. Or `recovery_a` with a backup, as for our kernels: the state is the real one, at the price of one write to UFS by the flashing tool. `fastboot boot` is refused by this boot loader.
4. A person at the tablet who can hold the power button, and the user's word for that start.

Risk: it stops with a black or frozen screen. The recovery entry is used once, so a forced restart leads back to Android. Do not count on the watchdog: it has not reset the tablet in earlier hangs. Damage to UFS or RPMB is not expected, since there is no code for it. Open: whether the panel is still lit when the UEFI writes to it, and whether our kernel takes it over afterwards.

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
