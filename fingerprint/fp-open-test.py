#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Open /dev/tb371fc-fp a few times and count the sensor's interrupts. Sends no request."""
import fcntl, os, select, struct, sys, time

RESET = 0x4670  # _IO('F', 0x70)

seconds = float(sys.argv[1]) if len(sys.argv) > 1 else 3
for turn in range(3):
    t = time.monotonic()
    fd = os.open("/dev/tb371fc-fp", os.O_RDWR | os.O_NONBLOCK)
    print(f"open {turn}: {(time.monotonic() - t) * 1000:.0f} ms", end="")
    try:
        os.close(os.open("/dev/tb371fc-fp", os.O_RDWR))
        print(", SECOND OPEN WORKED", end="")
    except OSError as e:
        print(f", second open: {e.strerror}", end="")
    fcntl.ioctl(fd, RESET)
    irqs, end = 0, time.monotonic() + seconds
    while (left := end - time.monotonic()) > 0:
        if select.select([fd], [], [], left)[0]:
            irqs += struct.unpack("I", os.read(fd, 4))[0]
            time.sleep(0.01)
    t = time.monotonic()
    os.close(fd)
    print(f", {irqs} interrupts in {seconds:g} s, close: {(time.monotonic() - t) * 1000:.0f} ms")
