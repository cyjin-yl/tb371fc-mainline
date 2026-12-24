#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
"""rumble.py [MILLISECONDS [STRENGTH_PERCENT]]: run the vibration motor once."""
import fcntl
import glob
import os
import struct
import sys
import time

ms = int(sys.argv[1]) if len(sys.argv) > 1 else 200
percent = int(sys.argv[2]) if len(sys.argv) > 2 else 100
for name in glob.glob("/sys/class/input/event*/device/name"):
    if open(name).read().strip() == "PM8150B haptics":
        break
else:
    sys.exit("no vibration motor")
fd = os.open("/dev/input/" + name.split("/")[4], os.O_RDWR)
# struct ff_effect: type FF_RUMBLE, id -1, direction, trigger, replay, strong and weak magnitude
effect = bytearray(struct.pack("HhHHHHH2xHH", 0x50, -1, 0, 0, 0, ms, 0, 0xffff * percent // 100, 0))
effect += bytes(48 - len(effect))
fcntl.ioctl(fd, 0x40304580, effect)  # EVIOCSFF
number = struct.unpack_from("h", effect, 2)[0]
os.write(fd, struct.pack("qqHHi", 0, 0, 0x15, number, 1))  # EV_FF
time.sleep(ms / 1000 + 0.1)
