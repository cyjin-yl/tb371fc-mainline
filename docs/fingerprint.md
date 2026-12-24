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

## Driver

**Runs on the tablet** (2026-12-24, image `fp1`, sha256 `bc4b1c6a…8a90a4f`). Opened and closed three times: 140 to 240 ms to open, 27 ms to close, a second user gets "busy", the supply is off afterwards, nothing in the kernel log. With the sensor powered and reset, its line gives about 51 interrupts per second. Why is not known: nothing has told the sensor what to do yet. No request was sent.

Patches 0062 to 0064, `drivers/misc/tb371fc-fp.c`, interface in `include/uapi/linux/tb371fc-fp.h`.

- **Opening `/dev/tb371fc-fp`** (root only, one user at a time) switches the supply on, starts `goodixfp` and releases the reset. Closing it stops all of that. So nothing runs and no memory is held while nobody waits for a finger.
- **`poll()` and `read()`** report the sensor's interrupts, an ioctl resets the sensor, another passes one request to the program and returns its answer.
- **Services that the program asks for are refused,** and the number of the first one is returned. So the program can store nothing, also not in RPMB. This changes only on purpose.
- **Firmware:** `goodixfp.mdt` and `goodixfp.b00` to `.b07` from the directory `image` of the tablet's modem partition, in `/usr/lib/firmware/lenovo/tb371fc/`.
- [`fingerprint/fp-open-test.py`](../fingerprint/fp-open-test.py) opens and closes the device and counts interrupts. It sends no request.

## Plan

1. **Protocol of `goodixfp`.** It is not known. Everything that runs every day stays in the kernel driver and a small fprintd backend; there will be no Android container for that (the user's decision, 2026-12-24: too heavy). If the messages have to be learned from inputs and outputs, as for the NPU, the stock service runs once for that purpose only.
2. **Listener services,** as far as the program needs them.
3. **fprintd:** a backend, so that GNOME can enrol and log in.

## Open questions

- Which listener services `goodixfp` needs once it gets requests; for the start it needs none. If it stores the templates through them, `qseecomd` or a replacement has to run. RPMB must not be written in a test.
- Whether templates enrolled in Android could be touched by a test. **Settle this before the first enrolment.**
- Unlocking the login keyring needs the password, so after a fingerprint login the keyring stays locked until the password is typed once.

`goodixfp` and the vendor libraries stay on the tablet and are never committed.
