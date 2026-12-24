# "Device security" in GNOME's settings

GNOME asks `fwupd` for its host security checks (HSI). Fedora builds fwupd for ARM without them, because upstream allows them on x86 only (`meson.build`). So the page says that it is not available, on every ARM machine. The kernel is not the cause.

[`tools/fwupd/build-fwupd-hsi.sh`](../tools/fwupd/build-fwupd-hsi.sh) rebuilds Fedora's own package with the checks switched on:

```sh
mkdir -p ~/fwupd-hsi && cp tools/fwupd/build-fwupd-hsi.sh ~/fwupd-hsi/build.sh
podman run --rm --network=host -v ~/fwupd-hsi:/out:z registry.fedoraproject.org/fedora:45 bash /out/build.sh
sudo dnf -C install ~/fwupd-hsi/fwupd-*.hsi1.aarch64.rpm
fwupdmgr security
```

It takes about 20 minutes on the tablet, half of them for downloads. A newer fwupd from Fedora replaces the package and switches the page off again; then build once more.

## Result on 2026-12-24 (fwupd 2.1.10)

**HSI:0, and that is the truth.** The checks are made for PCs: there is no UEFI Secure Boot, no TPM, and fwupd does not know the processor. The boot loader is unlocked. Do not patch the checks to look better.

| Check | Shown | Can we change it |
|---|---|---|
| UEFI Secure Boot, TPM 2.0, supported CPU | not found, unknown | No. The tablet has none of them; its secure world is not visible to fwupd. With [our UEFI](uefi.md) Secure Boot would show as on. It would check the kernel, but nobody checks the UEFI |
| Kernel lockdown | unknown | Yes, with the lockdown module in the kernel. It would also take away `/dev/mem` and parts of debugfs, which we need for debugging |
| Kernel tainted | tainted | It was: a kernel warning of a fingerprint test in that boot. A fresh boot is clean |
| Swap, fwupd plugins | fine | |
