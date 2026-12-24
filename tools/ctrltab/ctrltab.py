#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
"""ctrltab: hold Ctrl and tap Tab through a uinput keyboard, to automate the
"hold Ctrl+Tab in Firefox" display-hang repro without a person.

Usage: ctrltab.py [seconds=120] [interval_ms=25]
The compositor sees an ordinary keyboard; whichever window has focus gets the
keys, so put Firefox (with many tabs) in front first.
"""
import fcntl, os, struct, sys, time

UI_SET_EVBIT, UI_SET_KEYBIT = 0x40045564, 0x40045565
UI_DEV_CREATE, UI_DEV_DESTROY = 0x5501, 0x5502
EV_SYN, EV_KEY = 0, 1
KEY_TAB, KEY_LEFTCTRL = 15, 29

def ev(fd, typ, code, val):
    os.write(fd, struct.pack("llHHi", 0, 0, typ, code, val))

def key(fd, code, val):
    ev(fd, EV_KEY, code, val)
    ev(fd, EV_SYN, 0, 0)

secs = float(sys.argv[1]) if len(sys.argv) > 1 else 120
gap = (float(sys.argv[2]) if len(sys.argv) > 2 else 25) / 1000

fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
fcntl.ioctl(fd, UI_SET_EVBIT, EV_KEY)
for k in (KEY_TAB, KEY_LEFTCTRL):
    fcntl.ioctl(fd, UI_SET_KEYBIT, k)
# struct uinput_user_dev: name[80], input_id (4 x u16), ff_effects_max,
# then absmax/absmin/absfuzz/absflat[64] each.
os.write(fd, struct.pack("80sHHHHi", b"tb-ctrltab", 3, 1, 1, 1, 0) + bytes(4 * 64 * 4))
fcntl.ioctl(fd, UI_DEV_CREATE)
time.sleep(1.0)  # let the compositor pick the device up
n, end = 0, time.monotonic() + secs
try:
    key(fd, KEY_LEFTCTRL, 1)
    while time.monotonic() < end:
        key(fd, KEY_TAB, 1)
        time.sleep(gap / 2)
        key(fd, KEY_TAB, 0)
        time.sleep(gap / 2)
        n += 1
finally:
    key(fd, KEY_LEFTCTRL, 0)
    time.sleep(0.1)
    fcntl.ioctl(fd, UI_DEV_DESTROY)
    print(f"ctrltab: {n} tabs in {secs:.0f}s", flush=True)
