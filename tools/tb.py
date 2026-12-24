#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""tb: fast access to the tablet's USB-serial root shell (DEBUG ONLY).

  tb sh  'command' [timeout]      run a command, print its output
  tb run script.sh [timeout]     run a local shell script there (no quoting)
  tb push LOCAL REMOTE [mode]    copy a file in one transfer, verify sha256

Each call opens the ACM port once, retries once if the shell did not answer
(the first command after boot is often eaten), and sends files as one
gzip+base64 here-document instead of per-chunk round trips.
"""
import base64, gzip, hashlib, os, re, select, sys, termios, time, uuid

DEV = os.environ.get("ACM", "/dev/ttyACM0")
ANSI = re.compile(r"\x1b(\][^\x07\x1b]*(\x07|\x1b\\)|\[[0-9;?!]*[A-Za-z]|P[^\x1b]*\x1b\\|.)")

def open_port():
    fd = os.open(DEV, os.O_RDWR | os.O_NOCTTY)
    a = termios.tcgetattr(fd); a[0] = a[1] = a[3] = 0; a[2] |= termios.CREAD | termios.CLOCAL
    a[6][termios.VMIN] = 0; a[6][termios.VTIME] = 0
    termios.tcsetattr(fd, termios.TCSANOW, a)
    return fd

def once(fd, cmd, tmo):
    tag = uuid.uuid4().hex[:8]
    # cmd may span lines (here-documents); the closing brace goes on its own line
    os.write(fd, f"\r\nstty -echo 2>/dev/null; echo B{tag}; {{ {cmd}\n}} 2>&1; echo E{tag}\r\n".encode())
    buf, end = b"", time.time() + tmo
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.2)
        if r:
            buf += os.read(fd, 65536)
            if f"\nE{tag}".encode() in buf.replace(b"\r", b""):
                break
    t = ANSI.sub("", buf.replace(b"\r", b"").decode(errors="replace"))
    i, j = t.rfind(f"B{tag}\n"), t.rfind(f"E{tag}")
    return t[i + len(tag) + 2:j] if 0 <= i < j else None

def sh(cmd, tmo=20.0):
    fd = open_port()
    try:
        out = once(fd, cmd, tmo)
        if out is None:                 # eaten or a stale prompt: interrupt and retry once
            os.write(fd, b"\x03\r\n"); time.sleep(0.3)
            out = once(fd, cmd, tmo)
        if out is None:
            sys.exit("tb: no answer from the tablet shell")
        return out
    finally:
        os.close(fd)

def main():
    a = sys.argv[1:]
    if not a:
        sys.exit(__doc__)
    if a[0] == "sh":
        sys.stdout.write(sh(a[1], float(a[2]) if len(a) > 2 else 20))
    elif a[0] == "run":
        body = open(a[1]).read()
        b64 = base64.encodebytes(gzip.compress(body.encode())).decode()
        cmd = f"base64 -d <<'TBEOF' | gunzip > /run/tb-run.sh\n{b64}TBEOF\nbash /run/tb-run.sh"
        sys.stdout.write(sh(cmd, float(a[2]) if len(a) > 2 else 60))
    elif a[0] == "push":
        data = open(a[1], "rb").read(); dst = a[2]; mode = a[3] if len(a) > 3 else "644"
        b64 = base64.encodebytes(gzip.compress(data, 9)).decode()
        want = hashlib.sha256(data).hexdigest()
        cmd = (f"base64 -d <<'TBEOF' | gunzip > {dst}.tbpart\n{b64}TBEOF\n"
               f"[ \"$(sha256sum < {dst}.tbpart | cut -c1-64)\" = {want} ] && chmod {mode} {dst}.tbpart && command mv -f {dst}.tbpart {dst} && echo PUSHED {want[:16]}")
        out = sh(cmd, 30 + len(b64) / 20000)
        sys.stdout.write(out)
        if "PUSHED" not in out:
            sys.exit(1)
    else:
        sys.exit(__doc__)

main()
