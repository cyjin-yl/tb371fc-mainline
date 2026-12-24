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

- **Opening `/dev/tb371fc-fp`** (root only, one user at a time) switches the supply on and releases the reset. Closing it switches the sensor off. The program is loaded when the driver starts, and since patch 0077 again for every next user. For that the driver keeps the image: with it, it holds about 15 MB of memory.
- **`poll()` and `read()`** report the sensor's interrupts, an ioctl resets the sensor, another passes one request to the program and returns its answer.
- **Services that the program asks for:** since patch 0076 user space can answer the two file services, 10 and 0x7000. The driver passes the question on and continues the request with the answer. All others are refused, and the number of the first one is returned. **RPMB (0x2000) is never offered.**
- **Firmware:** `goodixfp.mdt` and `goodixfp.b00` to `.b07` from the directory `image` of the tablet's modem partition, in `/usr/lib/firmware/lenovo/tb371fc/`.
- [`fingerprint/fp-open-test.py`](../fingerprint/fp-open-test.py) opens and closes the device and counts interrupts. It sends no request.

## Protocol

Learned on 2026-12-24 from the inputs and outputs of the stock library, with [`fingerprint/trace/`](../fingerprint/trace/): the library runs in a sandbox on Fedora, without Android, and our own `libQSEEComAPI.so`, `libion.so` and preloaded shim stand between it and the device. Without the real program (`go.sh`) the tools answer everything with zeros. With it (`real.py COMMANDS ...`) only the listed commands get through.

**The sensor answers** (image `audit2`): it is found, its factory data is read over the secure world's own bus, its interrupts are processed, and the requests to authenticate and to enrol are accepted.

- **Request:** 128 bytes. Words 0 and 1: physical address of the shared buffer (the driver fills it in). Word 2: a counter from 1. Word 3: 1, for command 109 2, for 1101 3. Word 4: a time. Word 8: the command. Word 9: length of its data. **Answer:** 64 bytes, zero so far. The results are in the shared buffer, 1,597,440 bytes; the data of a command starts there at byte 0.
- **The meaning in this table is our reading** of when the library sends the command:

| Command | Data | When |
|---|---|---|
| 109 | 0x100 | at the start: hands over the key that signs Android's authentication tokens, wrapped by `keymaster64`. We refuse it; the rest works without it so far |
| 1000 | 0x220 | first one: finds the sensor, returns its parameters |
| 1001 | 0x158 | start of the sensor, returns its factory data (**a unique number, do not publish**) |
| 1005 | 0x64 | end of the start |
| 1111 | 0xc3568 | parameters of the matching algorithm, from the library; the same in every session |
| 1109 | 0xb4 | last one of the start |
| 1002 | 0x60 | before the program is unloaded |
| 1014 | 0x64 | choose the group; loads the stored fingers |
| 1006, 1007 | 0x68, 0xb0 | before enrolment: returns a challenge; enrol, with the authentication token |
| 1008 | 0x60 | end of an enrolment |
| 1009 | 0x64 | cancel |
| 1012 | 0x6c | after the last sample of an enrolment, with the number of the finger at 0x64: stores it |
| 1013 | 0xc0 | remove the finger with the number at 0x64 |
| 1015 | 0xb4 | list: count at 0x60, numbers of the fingers from 0x8c |
| 1010 | 0x78 | authenticate |
| 1016 | 0x4ffa8 | after every interrupt of the sensor: returns its reason at 0x60: 2 finger down, 4 finger up. After "down" the library sends the answer back as it is, and the program takes and uses the image (0x80) |
| 1101 | 0xc87c | about 0.1 s after a request has started |

- **Data:** a header of 0x60 bytes, then the contents. Word 3 of the header is the error number in the answer. For the image: 0 sample accepted or finger recognised, 1045 same place as before, 1064 no match but try once more, 1006 no match, 1094 finger lifted too early.
- **Number of an enrolled finger:** in the name of the file `asp_template_features_0_NUMBER.so`, which the program writes with the last sample.
- **Kernel interface of the vendor's driver** (GPL, `gf_spi.c`): 0x6702 reset, 0x6703 and 0x6704 interrupt on and off, 0x40046705 and 0x6706 SPI clock on and off. Interrupts arrive as netlink messages with a first byte of 1. Our driver needs no clock call: the program works without it.
- **`NOTIFY 1` with 1001 is not an error.** Type 1 is "acquired", and 1001 comes also when every answer is faked as success. We take it for "waiting for the finger".

## Enrolment

**Enrolling and recognising work on Fedora** (2026-12-24, image `hap3`), with the stock library in the sandbox, without Android and without a signed token:

| Test | Result |
|---|---|
| Enrol | 20 samples; command 1012 then stores `finger_0_0.so` |
| Same finger, new session | Recognised, with the number from the enrolment |
| Another finger, new session (the user's test) | Refused 5 times out of 5; then the enrolled finger was recognised at the first touch |

After a restart of the tablet the finger is still recognised. How often it is refused is not measured.

Two mistakes of our tools cost one round each. `files.h` refused names with a minus sign, and the finger's number in a name can be negative (error 1035, `GF_ERROR_WRITE_SECURE_OBJECT_FAILED`, on the last sample). And `real.py` was not told to let command 1012 through.

The secure world does not even ask for a service that nobody has registered, so the driver reported none. With the services registered it asks for files, and [`files.h`](../fingerprint/trace/files.h) answers. With that the program reads back what it stored in the session before (shown for factory data, calibration and module information).

Question: word 0 is the command, then 256 bytes of path, offset at 0x104, length at 0x108, contents at 0x110.

| Service | Command | Meaning | Answer |
|---|---|---|---|
| 10 | 0x202 | open; Linux's open flags at 0x104 | command, number or -1 |
| 10 | 0x209 | close | command, 0 |
| 10 | 0x21c | after a failed open: error number, we think | command, 2 |
| 0x7000 | 0 | read | command, 0 or -1, count, contents |
| 0x7000 | 1 | write a whole file | command, 0, count |
| 0x7000 | 2 | remove | command, 0 |

- **How the answer to "read" was found:** the program first reads the 4 bytes with the inner length, then the whole file, which is 0x34 bytes longer. So a second question shows that an answer was understood. We filled the buffer with the length everywhere and tried what comes before it.
- **Files:** `/data/vendor_de/0/fpdata/*.so`: factory data, calibration, `finger_0_N.so` for the fingers. The contents look random, so we take them for sealed by the program. We keep them in a directory of our own, by name only.

### Loading the program needs luck, unless done at boot

| Seen | Cause |
|---|---|
| Loading refused in about half of the tries: -22, code -1 | The image did not start at a multiple of 2 MB, and the secure world seems to map blocks of 2 MB: the start of the first block was not shared with it. Since patch 0076 whole blocks are shared; 8 loads in a row worked |
| `Cannot allocate memory` while a large build ran | 10 MB of contiguous memory were not to be had. The program is now loaded when the driver starts and stays loaded; opening the device only powers the sensor |

## Desktop

A driver for `libfprint` and what belongs to it are in [`userspace/libfprint-tb371fc/`](../userspace/libfprint-tb371fc/). It speaks the protocol itself: no vendor library runs. For `libfprint` this is a reader with storage of its own that matches by itself; a record of `fprintd` holds only the number that the program gave the finger.

State of 2026-12-24, on the tablet:

| Test | Result |
|---|---|
| **Real sensor, with a finger** (image `hap4`) | |
| `fprintd-verify` with the finger that the stock library had enrolled | first touch `verify-no-match`, second `verify-match` |
| Another finger | `verify-no-match` |
| **Real sensor, no finger** | |
| `fprintd` finds the reader, inside the sandbox of its unit | works |
| 20 sessions through `fprintd`: 10 times start and cancel enrolling, 10 times comparing | 20 good, no error |
| Finger that was enrolled with the stock library | the program lists it, `tb371fc-fp-adopt` makes a record, `fprintd-list` shows it |
| `fprintd-delete`, on a copy | the program removes its file and lists no finger any more |
| Empty directory | the program calibrates itself and starts |
| **Simulated sensor** (`tests/fake-sensor.c` in place of the device) | |
| Enrol through `fprintd`: 20 samples and one refused | `enroll-completed` |
| Same finger, other finger, touch too short | `verify-match`, `verify-no-match`, `verify-swipe-too-short` |

The simulation answers as we understand the program, so it shows only that our side is consistent.

**Not tested:**

- Enrolling through this driver with a finger, and whether the whole answer of 1016 goes back unchanged for the image. This is seen for the first 192 bytes only.
- Recognition without the parameters of 1111.
- How often the right finger is refused and a wrong one accepted. Three touches say nothing about that.
- Suspend while the reader waits, and GNOME's own dialogs.

### To switch it on

Done on this tablet on 2026-12-24. Unlocking on the lock screen and the login screen has not been tried yet.

1. **Kernel with patch 0077.** Image `hap3` has 0076. There the program fails after about 15 starts of the sensor, until the module is loaded again.
2. **Take over the enrolled finger** instead of enrolling again. `fprintd` wants a name for it, and only its owner knows which one it is:

   ```sh
   sudo systemctl stop fprintd
   sudo tb371fc-fp-adopt USER right-index-finger   # or left-thumb, right-middle-finger, ...
   ```
3. **Try it:** `fprintd-verify`, first with this finger, then with another one.
4. **Login, lock screen and `sudo`:** the password goes on working beside the finger.

   ```sh
   sudo authselect enable-feature with-fingerprint
   printf '%s\n' '[org/gnome/login-screen]' 'enable-fingerprint-authentication=true' |
       sudo tee /etc/dconf/db/local.d/50-tb371fc-fingerprint
   sudo dconf update
   ```

   The setting is off by default in Fedora 45. In `local.d` it holds for the login screen and for the user's lock screen.

To switch it off: `sudo authselect disable-feature with-fingerprint`, remove the file, `sudo dconf update`.

### The keyring, and when the password is needed

The login keyring (`oo7-daemon` in Fedora 45) is encrypted with the login password. A finger gives a yes or no, not a password, so after a login by finger the keyring stays locked.

A phone has the same limit and hides it: after a boot it always wants the PIN or password, and again after some time (72 hours in Android). [`settings/fingerprint/`](../settings/fingerprint/) does the same for GDM:

| When | What works |
|---|---|
| First login after a boot | password only; it also opens the keyring |
| Lock screen after that | finger or password; the keyring is still open |
| 72 hours after the last password | password only, once |

`sudo settings/fingerprint/install.sh` copies the two PAM files of the `gdm` package to `/etc/pam.d` and adds a step to each. `gdm-password` notes the time since boot in `/run`, `gdm-fingerprint` looks at it and otherwise answers "not available". `install.sh --remove` takes it back. After an update of `gdm` that changes its PAM files, run it again. `sudo` and other prompts are not covered by the 72 hours.

Tested on the tablet on 2026-12-24 with stand-ins for the password and the finger: refused before the first password, accepted after it, refused after 72 hours and with a damaged note. **Not installed yet, and not tried with GDM itself.**

**Could the secure world keep the key instead,** so that a finger alone opens the keyring? Studied on paper only:

- The parts exist. `keymaster64` can bind a key to a fingerprint, and `goodixfp` can sign the proof that a finger matched. For that it needs the signing key from `keymaster64` (command 109), which our driver refuses today.
- It would need a clean-room driver for `keymaster64`, a `keymaster64` that accepts this system with an unlocked boot loader, and a user service that hands the key to the keyring. Whether it writes to RPMB on the way is unknown, and RPMB must not be written in a test.
- The gain is small. Only the first login after a boot would change, and there a password is safer: a finger can be pressed on the reader while its owner sleeps.

So the rule above comes first. A keyring with an empty password is no alternative: everything in it could be read from the SD card.

### The program loses memory

| Seen | Cause |
|---|---|
| After 14 or 15 starts, 1007 returns `EINVAL`, and then every command | With every start sequence the program seems to lose memory: 40 times enrol and cancel after a single start work, 14 rounds with a start each do not. Loading the program again helps. Patch 0077 does that whenever the device is opened after use, which takes about 0.1 s |

## Can a test touch the fingerprints enrolled in Android?

No, as far as we can see. The stock library keeps its files below `/data`, which is encrypted and not mounted here, and in the sandbox `/data` is an empty memory file system. The program itself can store something only through a service in Linux. The driver never offers RPMB, and the files of the other services go to a directory of our own.

## Plan

1. Try the lock screen and the login screen, then the rest of the list under [Desktop](#desktop).
2. **Test after a restart,** and count false refusals.
3. The kernel driver goes on refusing RPMB. No Android container (the user's decision, 2026-12-24: too heavy).

## Open questions

- A key in the secure world that a finger releases: see [the keyring](#the-keyring-and-when-the-password-is-needed).

`goodixfp` and the vendor libraries stay on the tablet and are never committed.
