#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Liveness-checked hardware watchdog feeder (test rig only).

systemd feeds /dev/watchdog0 from PID 1, which keeps running during the
reclaim freeze, so the board never reset. This feeds the watchdog only after
a real liveness check: fork+exec, a fresh anonymous allocation and a small
write all complete within CHECK_S. If anything hangs, feeding stops and the
qcom watchdog resets the board after TIMEOUT_S.
It also stops feeding when the TB-BAT heartbeat in the kernel log goes stale
(HB_STALE_S) or a pty round trip fails: the 18:44 freeze left the kernel and
this process running while the heartbeat and the serial shell were dead.
The USB state is not a liveness sign: unplugging the PC is normal use.
Requires systemd's RuntimeWatchdogSec=0 (the device is single-open).
"""
import fcntl, glob, mmap, os, select, struct, subprocess, sys, time

TIMEOUT_S = 15
CHECK_S = 5
WDIOC_SETTIMEOUT = 0xC0045706
WDIOC_KEEPALIVE = 0x80045705
HB_STALE_S = 30


def udc_state():
    for p in glob.glob("/sys/class/udc/*/state"):
        with open(p) as f:
            return f.read().strip()
    return None


def dump(reason):
    path = time.strftime("/var/log/wdtd-dump-%Y%m%d-%H%M%S.txt")
    with open(path, "w") as f:
        f.write(f"reason: {reason}\nudc: {udc_state()}\n")
        f.flush()
        subprocess.run(["dmesg", "-T"], stdout=f, timeout=CHECK_S)
        for p in ("/proc/meminfo", "/proc/pressure/memory"):
            try:
                f.write(f"== {p}\n" + open(p).read())
            except OSError:
                pass
    os.sync()


class Heartbeat:
    """Tracks the last TB-BAT line in /dev/kmsg; armed once one is seen."""

    def __init__(self):
        self.fd = os.open("/dev/kmsg", os.O_RDONLY | os.O_NONBLOCK)
        os.lseek(self.fd, 0, os.SEEK_END)
        self.last = None

    def stale(self):
        while True:
            try:
                rec = os.read(self.fd, 8192)
            except BlockingIOError:
                break
            except OSError:  # EPIPE: records overwritten, keep reading
                continue
            if b"TB-BAT" in rec:
                self.last = time.monotonic()
        return self.last is not None and time.monotonic() - self.last > HB_STALE_S


def pty_roundtrip():
    m, s = os.openpty()
    try:
        os.write(m, b"x\n")
        r, _, _ = select.select([s], [], [], CHECK_S)
        return bool(r) and os.read(s, 8).startswith(b"x")
    finally:
        os.close(m)
        os.close(s)


def alive():
    t0 = time.monotonic()
    subprocess.run(["/bin/true"], timeout=CHECK_S, check=True)
    m = mmap.mmap(-1, 4 << 20)
    for off in range(0, 4 << 20, 4096):
        m[off] = 1
    m.close()
    if not pty_roundtrip():
        print("wdtd: pty round trip failed", flush=True)
        return False
    with open("/run/wdtd.stamp", "w") as f:
        f.write(f"{time.time():.0f}\n")
    return time.monotonic() - t0 < CHECK_S


def main():
    fd = os.open("/dev/watchdog0", os.O_WRONLY)
    fcntl.ioctl(fd, WDIOC_SETTIMEOUT, struct.pack("i", TIMEOUT_S))
    print(f"wdtd: armed, timeout {TIMEOUT_S}s", flush=True)
    hb = Heartbeat()
    dumped = False
    while True:
        try:
            ok = alive()
            reason = None
            if ok and hb.stale():
                reason = "heartbeat stale"
            if reason:
                print(f"wdtd: {reason}", flush=True)
                if not dumped:
                    dumped = True
                    dump(reason)
                ok = False
        except Exception as e:  # a failed check is a missed feed, never a crash
            print(f"wdtd: check failed: {e}", flush=True)
            ok = False
        if ok:
            fcntl.ioctl(fd, WDIOC_KEEPALIVE, struct.pack("i", 0))
        time.sleep(1)


if __name__ == "__main__":
    sys.exit(main())
