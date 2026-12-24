# Fingerprint reader

Study of 2026-12-24. Only file names, sizes, plain-text configuration, the device tree and the kernel log were read; no vendor program was taken apart.

## What is known

- **Stock device tree:** `goodix,fingerprint`, interrupt GPIO 23, reset GPIO 85, supply PM8150A L11. No data bus is described.
- **Stock programs:** a signed program `goodixfp` for the secure world in the modem partition, and on the vendor partition a fingerprint service (HIDL 2.1), `libgf_hal.so`, `libgf_ca.so`, `libQSEEComAPI.so` and the daemon `qseecomd`.
- **Our kernel on the tablet:** `qseecom: found qseecom with version 0x1402000`, then `untested machine, skipping`. So the secure world answers the interface that mainline's QSEECOM driver speaks, and only the machine list keeps the driver off.
- **Mainline's driver** can look up a secure program that is already loaded and send it requests. It cannot load one, and it has no listener services.

From this it follows, but is not shown: the sensor's data bus belongs to the secure world, `goodixfp` reads and matches there, and Linux only gets results.

## State

- Patch 0061 adds the calls to load and unload a secure program and to serve its listeners, from the interface in the GPL vendor kernel (`qseecom.c`, `qseecomi.h`, msm-4.19). It builds without warnings. The image `qsee1` with it (sha256 `4f04fb62…d69db6`) is on the tablet as a file, **not flashed**.
- [`fingerprint/qsee-app-test.c`](../fingerprint/) loads `goodixfp`, logs the services that it asks for, refuses them, and unloads it. **Not run yet.**

## Plan

1. **Kernel driver** for supply, reset and interrupt.
2. **Secure world channel:** allow this machine in the QSEECOM driver, then add loading a program and the listener services. The interface is in the GPL source of the vendor kernel. Loading `goodixfp` and getting an answer is the first real test.
3. **Matching:** the program's own protocol is not known. The way that keeps the vendor files untouched is to run the stock service in a small Android container against our kernel interface, as the Android ROMs do. An open client would need the protocol, learned from inputs and outputs as for the NPU.
4. **fprintd:** a backend, so that GNOME can enrol and log in.

## Open questions

- Which listener services `goodixfp` needs. If it stores the templates through them, `qseecomd` or a replacement has to run. RPMB must not be written in a test.
- Whether templates enrolled in Android could be touched by a test. **Settle this before the first enrolment.**
- Unlocking the login keyring needs the password, so after a fingerprint login the keyring stays locked until the password is typed once.

`goodixfp` and the vendor libraries stay on the tablet and are never committed.
