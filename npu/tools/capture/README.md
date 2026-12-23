# Recording one network from the stock NPU driver

Tools for the plan in [docs/npu.md](../../../docs/npu.md), "Getting a compiled network": on the owner's own tablet, under stock Android with root, let the vendor's NNAPI service compile one tiny network that we wrote, and record what it passes to `/dev/msm_npu`. Then run the recording on Linux.

Status: the recorder ran on the tablet on 2026-12-23, four complete recordings. **The NNAPI way below (`capture.sh session`, `nnprobe`) does not lead to the NPU on this tablet: there is no `qti-hta`.** Use the vendor library directly, see [docs/npu.md](../../../docs/npu.md) and the scripts in [`hta/`](hta/). `hta/record.sh` makes the recordings.

| File | What it does |
|---|---|
| `inventory.sh` | prints what the session needs to know. Read-only, no serials or identifiers. |
| `nnprobe.c` | NNAPI client: device list, table of supported operations, one tiny quantised convolution on `qti-hta` only, compared with an integer reference (`conv_ref.h`) |
| `npucap.c` | the recorder, an `LD_PRELOAD` library |
| `npucap-run.c` | starts our copy of the service with the user, groups, capabilities and environment of the original |
| `capture.sh` | runs the session and restores the service |
| `npucap-check.c` | is the recording complete? What moved between two recordings? |
| `npu-replay.c` | runs a recording on the Linux accel driver; needs the driver parameter `debug_map_at`, see below |

`npu-replay` and the tests need `qcom_npu_accel.h` and `qcom_npu_debug.h` of the accel driver. If they are not in `../..`, set `UAPI=` to their directory.

## Session on the tablet

Before: stock Android with root, battery above 50 %, 600 MiB free in `/data`, screen kept on, all apps closed, aeroplane mode on (no other program should use the service meanwhile). Everything runs from the Termux home directory in a root shell. Do not put the tools on `/sdcard`, it is `noexec`.

| Step | Command | Time |
|---|---|---|
| 1. Tools | copy this directory to the Termux home, unpack `prebuilt-android.tar.xz` in it. No compiler is needed on the tablet. To build them again: `build-android.sh WORKDIR` on a PC, or `make device CC=clang` in Termux | seconds |
| 2. Inventory | `su`, then `sh inventory.sh > inventory.txt`; read it | unknown, seconds expected |
| 3. Decide | go on if: `/dev/msm_npu` exists, the service is a 64-bit program, one service (else give its name), `Seccomp: 0` | reading time |
| 4. Session | `sh capture.sh session` or `sh capture.sh session SERVICE` | the script itself needs 20 s, or 34 s if it falls back to trap mode (measured on a PC with a toy service; most of it are deliberate waits); the vendor's compile and start times come on top and are unknown. Hard limit 15 minutes, then the original service comes back. |
| 5. Read the end | last line `RESULT: PASS, complete recording`: go on. Otherwise see the table below. | reading time |
| 6. Copy | the directory `/data/local/tmp/npucap-*`, to a private place. Not into git. | depends on the buffer sizes, limit 256 MiB per process |
| 7. Clean up | delete that directory on the tablet, reboot | one reboot |

What `session` does:
1. Preflight: loads the recorder into a harmless vendor program (`/vendor/bin/sh`). Stops here if that fails.
2. Stage 1, original service: device list, operation table, one run. Nothing has changed yet.
3. Stage 2: `ctl.stop` for the service, our copy of it with the recorder, arguments only. Waits 10 s and stops if anybody else loads a network. Tries larger networks if the small one does not reach the NPU. Falls back to trap mode.
4. Stage 3: recording `a` (inputs 1, 2, 1) and recording `b` (a second network first, so that the buffers move; inputs 1, 2), each in a fresh service.
5. Stage 4: check, then `ctl.start` for the original service.

| Message | Meaning |
|---|---|
| `the recorder does not load` | linker or root problem, see `pre/log`. Nothing was changed. |
| `there is no qti-hta` | see the printed names; `DEVICE=name sh capture.sh session` |
| `init started the original service again` | A client asked for the service while it was down, and init answered with the original. The script stops it and tries once more by itself. If it still ends with this: close all apps, repeat. |
| `the time limit is over` | the 15 minutes were not enough, the original service is back; repeat with `LIMIT=1800` |
| `another program uses the NPU` | close it, repeat |
| `our copy of the service does not offer qti-hta` | `hal.log`, and `logcat -d` for SELinux denials. The root shell's domain is probably not permissive. |
| `ran without LOAD_V2 and EXECUTE_V2` | **stop rule of docs/npu.md.** With `buffers were mapped`: the compute DSP drives the NPU. Keep `inventory.txt` and `meta*/`. |
| `FAIL: not enough for a replay` | `check.txt` says which part is missing |
| shell or cable lost | the service comes back by itself; or `sh capture.sh restore DIRECTORY`; or reboot |

## Why a preloaded library and not ptrace

| | `LD_PRELOAD` (chosen) | ptrace |
|---|---|---|
| Buffer contents | own read-only mapping of the dma-buf, in the same process | The tracer cannot read them: ION maps with `VM_PFNMAP`, which `process_vm_readv` and `/proc/PID/mem` refuse. `pidfd_getfd` is newer than 4.19. It would have to inject system calls. |
| Linker namespaces | The vendor namespace is isolated, but bionic skips that check for files on **tmpfs**, and adds preloaded libraries to every namespace. So the library goes on a private tmpfs. | not affected |
| SELinux | `init` starts the service with a domain change. The kernel then sets `AT_SECURE` and bionic drops `LD_PRELOAD`. So `init` cannot start it for us; we start it from the root shell, whose domain does not change. No policy is loaded or changed, `setenforce` is not used. Needs a permissive root domain, as Magisk has. | attach needs the same root domain, and the service, still in its own domain, could not write our files |
| Calls that do not go through libc | missed, therefore **trap mode**: a seccomp filter that traps the eight NPU ioctl numbers, wherever they come from | seen |
| Test off the device | the same file under glibc and bionic: it uses no C library | arm64 only in a full VM |

Two points come from reading the Android 13 sources of bionic and linkerconfig (`linker.cpp`: `TMPFS_MAGIC`, `is_ld_preload`; `vendordefault.cc`). The Android version of the tablet may differ; the preflight tests both facts there.

Seccomp: a service started from a root shell has no filter from Android. Trap mode sets `no_new_privs` and adds one of ours, which only that process has.

## What is recorded, and what is not

- Only ioctls on the device number of `/dev/msm_npu`, and only the dma-bufs that go to `MAP_BUF`. Mappings of a dma-buf are noted only for those.
- The network addresses of all clients of the driver are one space, so buffers that the service mapped through another open of the node are recorded too.
- Contents only while the file `arm` exists, only of buffers mapped and networks loaded while it existed. `capture.sh` creates it for stage 3 only. **Limit:** if another app ran a network on the NPU in these seconds, its data would be in the recording. That is why apps are closed and stage 2 listens first; `npucap-check` prints every load, and a run without our input in it is suspicious.
- The output is in a directory that only root and the service's user can read.
- The recorder never changes a result. It costs time, and three things are different for the service: NPU calls are serialised, buffers stay allocated until `UNMAP_BUF`, and before a run the CPU cache of all NPU buffers is written back (`DMA_BUF_IOCTL_SYNC`, always in START/END pairs because ION may count them), so that the invalidate after the run loses nothing.

Format: `trace-PID.txt` has one record per line, `kind key=value`, hex. `load`/`lpatch` and `exec`/`epatch` are the ioctl structures, `mapbuf` gives buffer number, size and NPU address, `snap` says which `blob-PID-N.bin` holds a buffer before (`post=0`) and after (`post=1`) a call. Unchanged contents are not written again. `trace.h` reads it.

## Replay on Linux

`npu-replay DIR`. For each recorded run it opens the node anew, puts every buffer at its recorded NPU address with its recorded contents, loads the network, runs it and compares every byte. Before the run, each byte that the recorded run changed in an input or output buffer is set to the **complement** of its expected value. If the NPU writes nothing, all of them are wrong, whatever the expected data are. Differences in other buffers (scratch memory, counters) are reported and do not fail the run. A buffer that nobody changed between load and run on Android is not written after our load either, so what the firmware put there stays.

After wrong data the next run starts. After any other failure (load, run, timeout) the program stops: read `dmesg` first. The last line printed says which step was started.

```
npucap-check DIR                       # prints the N to use, and the numbers of the runs
rmmod qcom_npu; modprobe qcom_npu debug_map_at=N
npu-replay -n DIR                      # as root: places the buffers, does not start the NPU
npu-replay -r RUN DIR                  # one run
npu-replay DIR                         # all runs
npu-replay -r RUN -b 200 DIR           # speed: 200 timed runs of one
rmmod qcom_npu; modprobe qcom_npu      # back to normal
```

`-b N` loads the network once and runs it once with the full comparison, then N times with the clock running, then once more with the full comparison. It prints minimum, median, 95th percentile, maximum and mean of the time from the submit call to the return of the wait call. In the timed runs only up to 4096 of the changed bytes are inverted and compared, spread evenly, so that the NPU does not go idle between runs. The time has no format conversion in it; the times measured on Android with `execute_new` do.

### What the driver does for it

The network contains NPU addresses, and there is no public description of where. So the buffers must be where they were. The driver parameter `debug_map_at=N` (24 to 31, off by default, cannot be changed while the driver is loaded, taints the kernel) allows two things to root (`CAP_SYS_RAWIO`). They are described in [`qcom_npu_debug.h`](../../qcom_npu_debug.h) and are not part of the user interface.

1. **`DRM_IOCTL_QCOM_NPU_DEBUG_MAP_AT`** `{ handle, pad, iova }` maps the pages of a buffer a second time, at the chosen address. LOAD, SUBMIT and BO_INFO use that address from then on. The first mapping stays.
2. **`flags` of LOAD and SUBMIT** go into the command header, as the stock driver does it. `npucap-check` prints the recorded ones.

With the parameter the driver's own addresses are below 2^N, and only addresses from 2^N to 4 GiB can be chosen, so the two never collide. **Limit:** all recorded addresses must be at 16 MiB or above, and the driver's own addresses for the same buffers must fit below 2^N. `npucap-check` says if that is so. How this works: [docs/npu.md](../../../docs/npu.md), "Buffers at chosen addresses".

Not needed: priority and perf mode (the stock driver keeps them for itself) and the statistics buffer. Offsets: the stock driver refuses addresses that are not the start of a buffer. Not done: properties that the service set (`setprop` in the trace); `npucap-check` prints a note.

## Tests

`make check` or `test/run.sh`, as root, on a PC:
```
UAPI=.../npu ARM64_CC=aarch64-linux-gnu-gcc QEMU=qemu-aarch64-static test/run.sh
test/vm.sh KERNEL_SOURCE KERNEL_BUILD WORKDIR
```
A toy service, a mock `libneuralnetworks.so` and a toy NPU with an invented network format stand for the vendor's parts. `run.sh` (7 tests, 6 without an arm64 compiler; `TEST_SH=mksh` runs `capture.sh` in Android's kind of shell) plays the devices in user space. `vm.sh` (3 tests) boots an arm64 kernel with a module that provides `/dev/msm_npu`, real dma-bufs and seccomp. They show that our parts fit together. They say nothing about the vendor's service, bionic, SELinux or the NPU.
