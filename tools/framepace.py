#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Measure desktop frame pacing from the presentation times of page flips.

Opens and closes the GNOME overview over D-Bus and compares settings by the
1 % low. It takes no modeset lock and reads no debugfs file. docs/frame-timing.md
explains the method and its limits.

  framepace.py                                      only the current state
  sudo framepace.py --set gpu-10ms /sys/class/devfreq/3d00000.gpu/polling_interval=10
  framepace.py --set no-dock-blur \\
      gsettings:org.gnome.shell.extensions.blur-my-shell.dash-to-dock:blur=false

Every --set is compared with "as-is", in random order, and all values are put
back at the end, on Ctrl-C and on SIGTERM. SIGKILL or a crash leaves the last
setting active.
"""
import argparse
import collections
import contextlib
import glob
import json
import math
import os
import pwd
import random
import re
import signal
import struct
import subprocess
import sys
import tempfile
import time

ANIM_MS = 250          # Overview.ANIMATION_TIME in gnome-shell
WINDOW_MS = 230        # count intervals that start this long after a request
FILES = {              # the only sysfs files this tool writes
    "scaling_min_freq", "scaling_max_freq", "scaling_governor", "rate_limit_us",
    "min_freq", "max_freq", "governor", "polling_interval", "autosuspend_delay_ms",
    "cpu.uclamp.min", "cpu.uclamp.max", "cpu.weight", "cpuset.cpus",
}


def now_us():
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC) // 1000


# ---------------------------------------------------------------- session

def find_session():
    """uid of the logged-in user who runs gnome-shell (not the greeter)."""
    for d in glob.glob("/proc/[0-9]*"):
        try:
            with open(d + "/comm") as f:
                uid = os.stat(d).st_uid
                if f.read().strip() == "gnome-shell" and uid >= 1000 and \
                        os.path.exists(f"/run/user/{uid}/bus"):
                    return uid
        except (FileNotFoundError, ProcessLookupError):
            pass
    sys.exit("no gnome-shell with a user session found")


@contextlib.contextmanager
def root():
    if os.getuid() != 0:
        yield
        return
    old = os.geteuid()
    os.seteuid(0)
    try:
        yield
    finally:
        os.seteuid(old)


class Shell:
    def __init__(self, uid):
        import gi
        gi.require_version("Gio", "2.0")
        from gi.repository import Gio, GLib
        self.Gio, self.GLib, self.uid = Gio, GLib, uid
        self.bus = Gio.DBusConnection.new_for_address_sync(
            f"unix:path=/run/user/{uid}/bus",
            Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
            Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)

    def call(self, dest, path, iface, method, args=None, fds=None):
        r = self.bus.call_with_unix_fd_list_sync(
            dest, path, iface, method, args, None,
            self.Gio.DBusCallFlags.NONE, 5000, fds, None)
        return r[0].unpack()

    def overview(self):
        return self.call("org.gnome.Shell", "/org/gnome/Shell",
                         "org.freedesktop.DBus.Properties", "Get",
                         self.GLib.Variant("(ss)", ("org.gnome.Shell", "OverviewActive")))[0]

    def set_overview(self, on):
        """Ask without waiting for the answer; returns the time of the request."""
        v = self.GLib.Variant("(ssv)", ("org.gnome.Shell", "OverviewActive",
                                        self.GLib.Variant("b", on)))
        t = now_us()
        self.bus.call("org.gnome.Shell", "/org/gnome/Shell",
                      "org.freedesktop.DBus.Properties", "Set", v, None,
                      self.Gio.DBusCallFlags.NONE, 5000, None, None)
        self.bus.flush_sync(None)
        return t

    def locked(self):
        try:
            return self.call("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver",
                             "org.gnome.ScreenSaver", "GetActive")[0]
        except self.GLib.Error:
            return False

    def gsettings(self, *args):
        env = dict(os.environ, HOME=pwd.getpwuid(self.uid).pw_dir,
                   XDG_RUNTIME_DIR=f"/run/user/{self.uid}",
                   DBUS_SESSION_BUS_ADDRESS=f"unix:path=/run/user/{self.uid}/bus")
        env.pop("XDG_CONFIG_HOME", None)
        kw = {}
        if os.getuid() == 0:
            kw = dict(user=self.uid, group=pwd.getpwuid(self.uid).pw_gid, extra_groups=[])
        dirs = glob.glob(env["HOME"] + "/.local/share/gnome-shell/extensions/*/schemas")
        dirs += glob.glob("/usr/share/gnome-shell/extensions/*/schemas")
        err = ""
        with root():
            for d in [None] + dirs:         # extensions carry their own schemas
                cmd = ["gsettings"] + (["--schemadir", d] if d else []) + list(args)
                r = subprocess.run(cmd, env=env, capture_output=True, text=True, **kw)
                if r.returncode == 0:
                    return r.stdout.strip()
                err = err or r.stderr.strip()
        raise RuntimeError(f"gsettings {' '.join(args)}: {err}")


# --------------------------------------------------------------- settings

class Knob:
    """One value that can be changed and put back."""

    def __init__(self, item, shell):
        self.shell = shell
        self.name, sep, _ = item.partition("=")
        if not sep:
            sys.exit(f"{item}: expected NAME=VALUE")
        self.gs = self.name.startswith("gsettings:")
        if self.gs:
            self.schema, self.key = self.name[10:].rsplit(":", 1)
        else:
            self.path = os.path.realpath(self.name)
            if not self.path.startswith("/sys/") or os.path.basename(self.path) not in FILES:
                sys.exit(f"{self.name}: not a file this tool may write")
        self.old = self.snapshot()

    def read(self):
        if self.gs:
            return self.shell.gsettings("get", self.schema, self.key)
        with root(), open(self.path) as f:
            return f.read().strip()

    def snapshot(self):
        # min_freq and max_freq show the effective limit. It includes short
        # GPU boosts and thermal limits, which must not become permanent.
        base = "" if self.gs else os.path.basename(self.path)
        if not base.endswith(("min_freq", "max_freq")):
            return self.read()
        seen = []
        for _ in range(8):
            seen.append(int(self.read()))
            time.sleep(0.1)
        return str(min(seen) if base.endswith("min_freq") else max(seen))

    def write(self, value):
        if self.gs:
            self.shell.gsettings("set", self.schema, self.key, value)
            return
        with root():
            fd = os.open(self.path, os.O_WRONLY)
            try:
                os.write(fd, (value + "\n").encode())
            finally:
                os.close(fd)


class Settings:
    def __init__(self, sets, shell):
        self.knobs, self.sets, self.dirty = {}, {"as-is": {}}, []
        for name, *items in sets or []:
            if name in self.sets or not items:
                sys.exit(f"--set {name}: name used twice, or nothing to set")
            self.sets[name] = {}
            for i in items:
                k = i.partition("=")[0]
                if k not in self.knobs:
                    self.knobs[k] = Knob(i, shell)
                self.sets[name][k] = i.partition("=")[2]

    def apply(self, name):
        want = self.sets[name]
        for k in [k for k in self.dirty if k not in want]:
            self.knobs[k].write(self.knobs[k].old)
            self.dirty.remove(k)
        for k, v in want.items():
            if k not in self.dirty:
                self.dirty.append(k)
            self.knobs[k].write(v)

    def restore(self):
        for k in list(self.dirty):
            try:
                self.knobs[k].write(self.knobs[k].old)
                self.dirty.remove(k)
            except (OSError, RuntimeError) as e:
                print(f"NOT RESTORED: {k} was {self.knobs[k].old!r}: {e}", file=sys.stderr)


# ---------------------------------------------------------------- sources

PRESENTED = "Clutter::FrameClock::presented()"
AGO = re.compile(r"presentation (?:was|will be) (\d+)\D+?(earlier|later)")


def parse_syscap(buf, flips, spans):
    """Take whole frames from a sysprof capture; returns the unused bytes."""
    pos = 0
    if buf[:4] == struct.pack("<I", 0xFDCA975E):
        if len(buf) < 256:
            return buf
        pos = 256
    while pos + 24 <= len(buf):
        size, _cpu, _pid, begin, kind = struct.unpack_from("<HhiqI", buf, pos)
        if size < 24:
            raise ValueError("damaged capture")
        if pos + size > len(buf):
            break
        if kind & 0xFF == 10 and size >= 96:
            dur, group, name = struct.unpack_from("<q24s40s", buf, pos + 24)
            name = name.split(b"\0")[0].decode("utf-8", "replace")
            group = group.split(b"\0")[0].decode("utf-8", "replace")
            if name == PRESENTED:
                text = buf[pos + 96:pos + size].split(b"\0")[0].decode("utf-8", "replace")
                m = AGO.search(text)
                if m:
                    d = int(m[1])
                    flips.append(begin // 1000 + (d if m[2] == "later" else -d))
            elif dur > 0:
                spans.append((begin // 1000, dur // 1000, group, name))
        pos += size
    return buf[pos:]


class MutterSource:
    """mutter's own profiler: needs nothing from the kernel."""

    def __init__(self, shell):
        self.shell, self.flips, self.spans, self.rest, self.pos = shell, [], [], b"", 0
        self.file = tempfile.TemporaryFile(dir=f"/run/user/{shell.uid}")
        fds = shell.Gio.UnixFDList.new()
        h = fds.append(self.file.fileno())
        self._call("Start", shell.GLib.Variant("(a{sv}h)", ({}, h)), fds)

    def _call(self, method, args=None, fds=None):
        self.shell.call("org.gnome.Shell", "/org/gnome/Sysprof3/Profiler",
                        "org.gnome.Sysprof3.Profiler", method, args, fds)

    def poll(self):
        # pread: the file offset is shared with gnome-shell
        while chunk := os.pread(self.file.fileno(), 1 << 20, self.pos):
            self.pos += len(chunk)
            self.rest = parse_syscap(self.rest + chunk, self.flips, self.spans)

    def stop(self):
        self._call("Stop")
        time.sleep(0.3)
        self.poll()


VBL = re.compile(r"drm_vblank_event: crtc=(\d+), seq=(\d+), time=(\d+)")
DLV = re.compile(r"(\d+\.\d+): drm_vblank_event_delivered: file=\S+, crtc=(\d+), seq=(\d+)")


class TraceSource:
    """drm tracepoints: needs CONFIG_ENABLE_DEFAULT_TRACERS and root."""

    DIR = "/sys/kernel/tracing/instances/framepace"

    def __init__(self, _shell):
        self.flips, self.spans, self.times, self.rest = [], [], {}, ""
        self.last = None
        with root():
            if not os.path.isdir("/sys/kernel/tracing/events/drm"):
                raise RuntimeError("no drm tracepoints in this kernel, or not root")
            os.makedirs(self.DIR, exist_ok=True)
            for f, v in (("tracing_on", "0"), ("trace", ""), ("trace_clock", "mono"),
                         ("events/drm/drm_vblank_event/enable", "1"),
                         ("events/drm/drm_vblank_event_delivered/enable", "1"),
                         ("tracing_on", "1")):
                with open(f"{self.DIR}/{f}", "w") as h:
                    h.write(v)
            self.fd = os.open(self.DIR + "/trace_pipe", os.O_RDONLY | os.O_NONBLOCK)

    def feed(self, text):
        *lines, self.rest = (self.rest + text).split("\n")
        for line in lines:
            if m := VBL.search(line):
                self.times[m[1], m[2]] = int(m[3]) // 1000
            elif m := DLV.search(line):
                if (m[2], m[3]) != self.last:
                    self.last = (m[2], m[3])
                    self.flips.append(self.times.get(self.last, int(float(m[1]) * 1e6)))

    def poll(self):
        with contextlib.suppress(BlockingIOError), root():
            while chunk := os.read(self.fd, 1 << 16):
                self.feed(chunk.decode("ascii", "replace"))

    def stop(self):
        self.poll()
        os.close(self.fd)
        with root():
            os.rmdir(self.DIR)


# --------------------------------------------------------------- analysis

def transitions(requests, flips):
    """[(setting, opening, first frame latency, [(start, interval), ...])] in us.

    An interval counts if it starts less than WINDOW_MS after the request. The
    animation starts after the request and lasts ANIM_MS, so another frame is
    still due then, and a long interval is counted in full.
    """
    flips = sorted(set(flips))
    out, i = [], 0
    for t, name, opening in requests:
        while i < len(flips) and flips[i] < t:
            i += 1
        if i == len(flips):
            break
        j, iv = i, []
        while j + 1 < len(flips) and flips[j] < t + WINDOW_MS * 1000:
            iv.append((flips[j], flips[j + 1] - flips[j]))
            j += 1
        out.append((name, opening, flips[i] - t, iv))
    return out


def low(iv, pct):
    """1000 / mean of the slowest pct % of the intervals, in fps."""
    k = max(1, math.ceil(len(iv) * pct / 100))
    return 1e6 * k / sum(sorted(iv)[-k:])


def boot(trs, pct, rnd, n=1000):
    """1 % lows of n resamples of whole transitions."""
    out = []
    for _ in range(n):
        iv = [d for t in rnd.choices(trs, k=len(trs)) for d in t]
        out.append(low(iv, pct) if iv else 0)
    return out


def analyse(trs, period_us, rnd):
    res = collections.OrderedDict()
    for name in dict.fromkeys(t[0] for t in trs):
        mine = [t for t in trs if t[0] == name and len(t[3]) >= 2]
        if not mine:
            continue
        per = [[d for _, d in t[3]] for t in mine]
        iv = [d for p in per for d in p]
        slots = [max(1, round(d / period_us)) for d in iv]
        first = sorted(t[2] / 1000 for t in mine)
        b = boot(per, 1, rnd)
        s = sorted(b)
        res[name] = {
            "frames": len(iv), "transitions": len(mine),
            "avg": len(iv) * 1e6 / sum(iv), "low5": low(iv, 5), "low1": low(iv, 1),
            "low1_90": (s[50], s[949]), "worst_ms": max(iv) / 1000,
            "missed": sum(slots) - len(slots), "slots": sum(slots),
            "missed_pct": 100 * (sum(slots) - len(slots)) / sum(slots),
            "first_ms": first[len(first) // 2], "first_worst_ms": first[-1],
            "low1_open": low([d for t in mine if t[1] for _, d in t[3]] or [1e9], 1),
            "low1_close": low([d for t in mine if not t[1] for _, d in t[3]] or [1e9], 1),
            "offgrid_pct": 100 * sum(abs(d / period_us - k) > 0.15
                                     for d, k in zip(iv, slots)) / len(iv),
            "_boot": b,
        }
    return res


def report(res):
    print("| setting | frames | avg | 5 % low | 1 % low | 90 % range | worst | missed vblanks "
          "| first frame, median / worst | 1 % low open / close |")
    print("| --- " * 10 + "|")
    for n, r in res.items():
        print(f"| {n} | {r['frames']} | {r['avg']:.0f} | {r['low5']:.0f} | {r['low1']:.1f} "
              f"| {r['low1_90'][0]:.1f} to {r['low1_90'][1]:.1f} | {r['worst_ms']:.0f} ms "
              f"| {r['missed']} of {r['slots']} ({r['missed_pct']:.0f} %) "
              f"| {r['first_ms']:.0f} / {r['first_worst_ms']:.0f} ms "
              f"| {r['low1_open']:.0f} / {r['low1_close']:.0f} |")
    base = res.get("as-is")
    for n, r in res.items():
        if base and n != "as-is":
            d = sorted(a - b for a, b in zip(r["_boot"], base["_boot"]))
            word = "too few frames to judge" if min(r["frames"], base["frames"]) < 500 \
                else "better" if d[50] > 0 else "worse" if d[949] < 0 else "no proven difference"
            print(f"{n}: 1 % low {r['low1'] - base['low1']:+.1f} fps, "
                  f"90 % range {d[50]:+.1f} to {d[949]:+.1f}: {word}")
    for n, r in res.items():
        if r["offgrid_pct"] > 5:
            print(f"warning: {n}: {r['offgrid_pct']:.0f} % of the intervals are not a multiple "
                  "of the refresh period; check --refresh and that only one display is on")


def explain(trs, spans, count):
    """What the shell did during the longest intervals (spans are nested)."""
    worst = sorted(((d, a, n, o) for n, o, _, iv in trs for a, d in iv), reverse=True)[:count]
    for d, a, n, o in worst:
        c = collections.Counter()
        for t, dur, group, name in spans:
            ov = min(t + dur, a + d) - max(t, a)
            if ov > 0:
                c[f"{group}: {name}"] += ov
        print(f"{d / 1000:.0f} ms, {n}, {'open' if o else 'close'}: " +
              "; ".join(f"{k} {v / 1000:.1f}" for k, v in c.most_common(8)))


# -------------------------------------------------------------------- run

def interrupted(*_):
    raise KeyboardInterrupt


def main():
    p = argparse.ArgumentParser(description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--set", action="append", nargs="+", metavar=("NAME", "ITEM"),
                   help="a setting: /sys/FILE=VALUE or gsettings:SCHEMA:KEY=VALUE")
    p.add_argument("--frames", type=int, default=1000, help="per setting (default 1000)")
    p.add_argument("--max-time", type=float, default=300, help="stop after this many seconds")
    p.add_argument("--period", type=float, default=0.4,
                   help="seconds between requests; 1 lets the GPU power down in between")
    p.add_argument("--settle", type=float, default=0.3, help="pause after a change")
    p.add_argument("--refresh", type=float, default=144.0)
    p.add_argument("--source", choices=("auto", "mutter", "trace"), default="auto",
                   help="auto: trace if the kernel has it and we are root, else mutter")
    p.add_argument("--explain", type=int, default=5, metavar="N",
                   help="show the work in the N longest intervals (mutter source)")
    p.add_argument("--json", metavar="FILE")
    p.add_argument("--seed", type=int, default=None)
    a = p.parse_args()
    if a.period * 1000 < ANIM_MS + 50:
        p.error("--period is too short for the animation")
    rnd = random.Random(a.seed)

    uid = find_session()
    if os.getuid() == 0:
        os.setegid(pwd.getpwuid(uid).pw_gid)
        os.seteuid(uid)
    elif os.getuid() != uid:
        sys.exit("run this as the desktop user or as root")
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGHUP, interrupted)

    shell = Shell(uid)
    if shell.locked():
        sys.exit("the screen is locked")
    if shell.gsettings("get", "org.gnome.desktop.interface", "enable-animations") != "true":
        sys.exit("animations are off")
    settings = Settings(a.set, shell)
    before = shell.overview()
    kind = a.source
    if kind == "auto":
        with root():
            kind = "trace" if os.path.isdir("/sys/kernel/tracing/events/drm") else "mutter"
    src = {"mutter": MutterSource, "trace": TraceSource}[kind](shell)
    print(f"source {kind}; {len(settings.sets)} settings", file=sys.stderr)

    requests, state, start, trs, note = [], before, time.monotonic(), [], ""
    try:
        while True:
            for name in rnd.sample(list(settings.sets), len(settings.sets)):
                settings.apply(name)
                time.sleep(a.settle)
                for _ in range(8):
                    state = not state
                    requests.append((shell.set_overview(state), name, state))
                    time.sleep(a.period)
            src.poll()
            trs = transitions(requests, src.flips)
            n = collections.Counter()
            for t in trs:
                n[t[0]] += len(t[3])
            if not src.flips:
                note = "no page flips seen: is the display on?"
                break
            if min(n[s] for s in settings.sets) >= a.frames:
                break
            if time.monotonic() - start > a.max_time:
                note = "time limit reached before --frames; the 1 % low is less certain"
                break
    except KeyboardInterrupt:
        note = "interrupted"
    finally:
        # a second signal must not stop the restore
        for s in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            signal.signal(s, signal.SIG_IGN)
        settings.restore()
        for step in (lambda: shell.set_overview(before), src.stop):
            try:
                step()
            except Exception as e:  # keep going: every step must be tried
                print(f"cleanup: {e}", file=sys.stderr)

    trs = transitions(requests, src.flips)
    res = analyse(trs, 1e6 / a.refresh, rnd)
    print(f"{time.monotonic() - start:.0f} s, source {kind}. {note}")
    report(res)
    if src.spans and a.explain:
        explain(trs, src.spans, a.explain)
    if a.json:
        for r in res.values():
            r.pop("_boot")
        with open(a.json, "w") as f:
            json.dump({"source": kind, "refresh": a.refresh, "period": a.period,
                       "result": res, "transitions": trs}, f)
    return 1 if note or not res or settings.dirty else 0


if __name__ == "__main__":
    sys.exit(main())
