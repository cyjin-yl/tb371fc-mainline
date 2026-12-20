#!/usr/bin/env python3
"""Liveness-checked hardware watchdog feeder (test rig only).

systemd feeds /dev/watchdog0 from PID 1, which keeps running during the
reclaim freeze, so the board never reset. This feeds the watchdog only after
a real liveness check: fork+exec, a fresh anonymous allocation and a small
write all complete within CHECK_S. If anything hangs, feeding stops and the
qcom watchdog resets the board after TIMEOUT_S.
Requires systemd's RuntimeWatchdogSec=0 (the device is single-open).
"""
import fcntl, mmap, os, struct, subprocess, sys, time

TIMEOUT_S = 15
CHECK_S = 5
WDIOC_SETTIMEOUT = 0xC0045706
WDIOC_KEEPALIVE = 0x80045705


def alive():
    t0 = time.monotonic()
    subprocess.run(["/bin/true"], timeout=CHECK_S, check=True)
    m = mmap.mmap(-1, 4 << 20)
    for off in range(0, 4 << 20, 4096):
        m[off] = 1
    m.close()
    with open("/run/wdtd.stamp", "w") as f:
        f.write(f"{time.time():.0f}\n")
    return time.monotonic() - t0 < CHECK_S


def main():
    fd = os.open("/dev/watchdog0", os.O_WRONLY)
    fcntl.ioctl(fd, WDIOC_SETTIMEOUT, struct.pack("i", TIMEOUT_S))
    print(f"wdtd: armed, timeout {TIMEOUT_S}s", flush=True)
    while True:
        try:
            ok = alive()
        except Exception as e:  # a failed check is a missed feed, never a crash
            print(f"wdtd: check failed: {e}", flush=True)
            ok = False
        if ok:
            fcntl.ioctl(fd, WDIOC_KEEPALIVE, struct.pack("i", 0))
        time.sleep(1)


if __name__ == "__main__":
    sys.exit(main())
