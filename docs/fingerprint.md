# Fingerprint reader

Study of 2026-12-24. Only file names, sizes, plain-text configuration, the device tree and the kernel log were read; no vendor program was taken apart.

## What is known

- **Stock device tree:** `goodix,fingerprint`, interrupt GPIO 23, reset GPIO 85, supply PM8150A L11. No data bus is described.
- **Stock programs:** a signed program `goodixfp` for the secure world in the modem partition, and on the vendor partition a fingerprint service (HIDL 2.1), `libgf_hal.so`, `libgf_ca.so`, `libQSEEComAPI.so` and the daemon `qseecomd`.
- **Our kernel on the tablet:** `qseecom: found qseecom with version 0x1402000`, then `untested machine, skipping`. So the secure world answers the interface that mainline's QSEECOM driver speaks, and only the machine list keeps the driver off.
- **Mainline's driver** can look up a secure program that is already loaded and send it requests. It cannot load one, and it has no listener services.

From this it follows, but is not shown: the sensor's data bus belongs to the secure world, `goodixfp` reads and matches there, and Linux only gets results.

## State

**The secure program loads on our kernel** (2026-12-24, image `qsee1`, sha256 `4f04fb62…d69db6`). `goodixfp` starts in 70 ms, gets ID 5, and unloads again without an error. It asked for no listener service during start and unload. No request was sent to it, so the sensor itself has not answered yet.

- Patch 0061 adds the calls to load and unload a secure program and to serve its listeners, from the interface in the GPL vendor kernel (`qseecom.c`, `qseecomi.h`, msm-4.19).
- [`fingerprint/qsee-app-test.c`](../fingerprint/) loads `goodixfp`, logs the services that it asks for, refuses them, and unloads it.
- The boot loader has left `keymaster64` in the secure world, so the memory region for secure programs is set up when Linux starts.

### What went wrong on the way

| Seen | Cause |
|---|---|
| Start refused at once: -2, second value -47. The same for three programs of 91 KB, 7.6 MB and 10.8 MB | The memory shared with the secure world (SHM bridge) ended with the page of the last byte of the image. With 2 to 4 MB more in the bridge the start works. The vendor kernel shares its whole heap, so it never meets this. That the secure world rounds the length up is our reading; the two results are measured |
| `fingerpr` and `featenabler` still refused: -2, second value -1 | Not studied. They are not needed: `fingerpr` is for another sensor |
| The tablet hung (RCU stall), and the hang watch restarted it into Android | The test's own fault. It made a secure call with `arm_smccc_smc()` directly. Such a call can return 1, "interrupted", and then has to be resumed; the test dropped it and made another one. **Always go through `qcom_scm`**, which resumes the call |

## Plan

1. **Kernel driver** for supply, reset and interrupt.
2. **Secure world channel:** loading works. Next: a driver that owns the program and passes requests to it, and the listener services.
3. **Matching:** the program's own protocol is not known. The way that keeps the vendor files untouched is to run the stock service in a small Android container against our kernel interface, as the Android ROMs do. An open client would need the protocol, learned from inputs and outputs as for the NPU.
4. **fprintd:** a backend, so that GNOME can enrol and log in.

## Open questions

- Which listener services `goodixfp` needs once it gets requests; for the start it needs none. If it stores the templates through them, `qseecomd` or a replacement has to run. RPMB must not be written in a test.
- Whether templates enrolled in Android could be touched by a test. **Settle this before the first enrolment.**
- Unlocking the login keyring needs the password, so after a fingerprint login the keyring stays locked until the password is typed once.

`goodixfp` and the vendor libraries stay on the tablet and are never committed.
