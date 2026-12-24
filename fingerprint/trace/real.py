#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
"""real.py COMMANDS ARGS...: go.sh with the real program behind it. Run with sudo.

COMMANDS is a list such as 1000,1001. All other commands are refused before they
leave the sandbox. With STORE=DIRECTORY the program's file services keep files
there (files.h); without it they are refused. RPMB is refused by the kernel driver
in any case. With REC=DIRECTORY every command is recorded there: keep that private, the
answer to 1001 holds a unique number. The stock library runs as the calling
user and gets only the open device.
"""
import os
import sys

fd = os.open("/dev/tb371fc-fp", os.O_RDWR)
os.set_inheritable(fd, True)
uid, gid = int(os.environ["SUDO_UID"]), int(os.environ["SUDO_GID"])
os.setgroups([]); os.setgid(gid); os.setuid(uid)
env = {"PATH": "/usr/bin", "FP_FD": str(fd), "FP_ALLOW": "," + sys.argv[1] + ","}
if os.environ.get("STORE"):
    env["STORE"] = os.path.realpath(os.environ["STORE"])
if os.environ.get("REC"):
    env["REC"] = os.path.realpath(os.environ["REC"])
go = os.path.join(os.path.dirname(os.path.realpath(__file__)), "go.sh")
os.execve("/bin/sh", ["sh", go] + sys.argv[2:], env)
