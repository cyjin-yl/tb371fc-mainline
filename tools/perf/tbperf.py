#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""tbperf: a performance check of about one minute for the TB371FC (docs/performance.md).

    tbperf.py run [-o OUT.json] [--label TEXT] [--only cpu,mem,sd,gpu,pacing]
    tbperf.py compare BEFORE.json AFTER.json
    tbperf.py sustain [MINUTES=10] [-o OUT.json]     CPU and GPU load, for heat

It needs Python and tbperf-load (static program; built with gcc if missing).
Run it as the desktop user, on the desktop. With sudo, the frame-pacing part is
skipped, and the SD test with short CPU idle latency is added.
The JSON holds no host name, serial number, address or full command line.
It reads named sysfs files only: no fuses, /dev/mem or register debugfs.
"""
import argparse, ctypes as C, glob, gzip, hashlib, json, os, re, shutil, struct, subprocess, sys
import threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
CPUFREQ = '/sys/devices/system/cpu/cpufreq'
GPU = '/sys/class/devfreq/3d00000.gpu'
W, H = 2944, 1840
# The heat run ends here. The kernel slows the CPUs from 90 C and powers off at 110 C.
STOP_C = {'cpu': 100, 'gpu': 95, 'other': 95, 'battery': 45}


def rd(path, default=None):
    try:
        with open(path) as f:
            return f.read().strip()
    except (OSError, UnicodeDecodeError):
        return default


def num(path):
    try:
        return int(rd(path, ''))
    except ValueError:
        return None


# ---- the load program -------------------------------------------------------

def loader():
    exe = os.path.join(HERE, 'tbperf-load')
    if os.access(exe, os.X_OK):
        return exe
    cc = shutil.which('gcc') or shutil.which('clang')
    if not cc:
        sys.exit('no tbperf-load next to this script and no gcc.\nBuild it on a PC: '
                 'aarch64-linux-gnu-gcc -O3 -mcpu=cortex-a76 -static -pthread tbperf-load.c -o tbperf-load')
    exe = os.path.join(cache_dir(), 'tbperf-load')
    mcpu = ['-mcpu=cortex-a76'] if os.uname().machine == 'aarch64' else []
    subprocess.run([cc, '-O3', *mcpu, '-pthread', os.path.join(HERE, 'tbperf-load.c'), '-o', exe], check=True)
    return exe


def cache_dir():
    d = os.path.join(os.environ.get('XDG_CACHE_HOME') or os.path.expanduser('~/.cache'), 'tbperf')
    os.makedirs(d, exist_ok=True)
    return d


def load(exe, *args):
    p = subprocess.run([exe, *map(str, args)], capture_output=True, text=True)
    if p.returncode:
        raise RuntimeError(p.stderr.strip().splitlines()[-1] if p.stderr.strip() else 'tbperf-load failed')
    return {k: float(v) for k, v in (l.split() for l in p.stdout.splitlines())}


# ---- state of the system ----------------------------------------------------

def temps():
    out = {}
    for z in glob.glob('/sys/class/thermal/thermal_zone*'):
        t, v = rd(z + '/type'), num(z + '/temp')
        if t and v is not None and -20000 < v < 150000:
            out[t] = max(out.get(t, -99), v / 1000)
    return out


def hottest(t):
    """The sensors by group; unknown names count as 'other'."""
    g = {}
    for name, v in t.items():
        k = 'cpu' if name.startswith('cpu') else 'gpu' if name.startswith('gpu') else 'other'
        g[k] = max(g.get(k, -99), v)
    return g


def battery_w():
    """Watts out of the battery (negative: charging), or None."""
    for d in glob.glob('/sys/class/power_supply/*'):
        if rd(d + '/type') != 'Battery' or rd(d + '/scope') == 'Device':    # not the pen or the cover
            continue
        i, v = num(d + '/current_now'), num(d + '/voltage_now')
        if i is not None and v:
            return -i * v / 1e12    # this driver: positive while charging
    return None


def battery_c():
    """Battery temperature in C, or None."""
    for d in glob.glob('/sys/class/power_supply/*'):
        if rd(d + '/type') == 'Battery' and rd(d + '/scope') != 'Device':
            t = num(d + '/temp')    # tenths of a degree
            if t is not None:
                return t / 10
    return None


class Sampler(threading.Thread):
    """Once a second: temperatures and battery power."""
    def __init__(self):
        super().__init__(daemon=True)
        self.max, self.watts, self.stop = {}, [], threading.Event()

    def run(self):
        while not self.stop.wait(1):
            for k, v in hottest(temps()).items():
                self.max[k] = max(self.max.get(k, -99), v)
            w = battery_w()
            if w is not None:
                self.watts.append(w)

    def finish(self):
        self.stop.set()
        self.join()
        return {'max_c': {k: round(v, 1) for k, v in self.max.items()},
                'battery_w': round(sum(self.watts) / len(self.watts), 2) if self.watts else None}


def temps_all():
    """hottest() with the battery."""
    t, b = hottest(temps()), battery_c()
    if b is not None:
        t['battery'] = b
    return t


def cpu_residency():
    out = {}
    for p in sorted(glob.glob(CPUFREQ + '/policy*')):
        s = rd(p + '/stats/time_in_state')
        if s:
            out[os.path.basename(p)] = {int(f) // 1000: int(t) * 10 for f, t in (l.split() for l in s.splitlines())}
    return out


def gpu_residency():
    out = {'transitions': 0, 'ms': {}}
    for l in (rd(GPU + '/trans_stat') or '').splitlines():
        m = re.match(r'\s*\*?\s*(\d+):.*?(\d+)$', l)
        if m:
            out['ms'][int(m[1]) // 100000 / 10] = int(m[2])
        m = re.match(r'Total transition\s*:\s*(\d+)', l)
        if m:
            out['transitions'] = int(m[1])
    return out


def delta(a, b):
    """Share of the time in %, for the entries above 0.5 %."""
    d = {k: b[k] - a.get(k, 0) for k in b}
    tot = sum(d.values())
    return {str(k): round(100 * v / tot, 1) for k, v in sorted(d.items()) if tot > 0 and v / tot > 0.005}


def settings():
    s = {'kernel': os.uname().release}
    cfg = ''
    try:
        with gzip.open('/proc/config.gz', 'rt') as f:
            cfg = f.read()
    except OSError:
        pass
    for o in ('HZ', 'LRU_GEN', 'UCLAMP_TASK', 'IOMMU_DEFAULT_DMA_STRICT'):
        m = re.search(r'^CONFIG_%s=(.*)$' % o, cfg, re.M)
        s[o] = m[1] if m else ('n' if cfg else '?')
    # Only the flags that matter here: the rest of the line can hold serial numbers
    words = (rd('/proc/cmdline') or '').split()
    s['flags'] = sorted({w for w in words if w in (
        'clk_ignore_unused', 'pd_ignore_unused', 'regulator_ignore_unused', 'ignore_loglevel',
        'irqchip.gicv3_pseudo_nmi=1', 'tb.ufs_hold=0')})
    for p in sorted(glob.glob(CPUFREQ + '/policy*')):
        n = os.path.basename(p)
        s[n] = '%s max %s' % (rd(p + '/scaling_governor'), rd(p + '/cpuinfo_max_freq'))
    first = sorted(glob.glob('/sys/devices/system/cpu/cpu[0-9]*/cpu_capacity'))
    s['capacity'] = [num(p) for p in first]
    for k, p in {
            'boost': CPUFREQ + '/boost',
            'gpu_poll_ms': GPU + '/polling_interval', 'gpu_max': GPU + '/max_freq', 'gpu_min': GPU + '/min_freq',
            'rt_clamp': '/proc/sys/kernel/sched_util_clamp_min_rt_default',
            'dirty_bytes': '/proc/sys/vm/dirty_bytes', 'lru_gen': '/sys/kernel/mm/lru_gen/enabled',
            'thp64k': '/sys/kernel/mm/transparent_hugepage/hugepages-64kB/enabled',
            'sd_iommu': '/sys/bus/platform/devices/8804000.mmc/iommu_group/type',
            'ufs_pm': '/sys/bus/platform/devices/1d84000.ufshc/power/runtime_status'}.items():
        s[k] = rd(p)
    s['on_charger'] = any(rd(d + '/online') == '1' for d in glob.glob('/sys/class/power_supply/*'))
    return s


# ---- tests ------------------------------------------------------------------

class Report:
    def __init__(self):
        self.r, self.notes = {}, []

    def add(self, key, value, unit, better='higher', digits=0):
        self.r[key] = {'value': round(value, digits) if digits else round(value), 'unit': unit, 'better': better}
        print('  %-34s %10s %s' % (key, self.r[key]['value'], unit), flush=True)

    def note(self, text):
        text = text.replace(os.path.expanduser('~'), '~')     # no user name in the JSON
        self.notes.append(text)
        print('  note: ' + text, flush=True)


def clusters():
    out = []
    for p in sorted(glob.glob(CPUFREQ + '/policy*'), key=lambda p: int(p.rsplit('policy', 1)[1])):
        c = rd(p + '/related_cpus', '').split()
        if c:
            out.append((c[0], ','.join(c), num(p + '/cpuinfo_max_freq')))
    if not out:
        out = [('0', '0-%d' % (os.cpu_count() - 1), None)]
    return out


def t_cpu(rep, exe):
    cl = clusters()
    for first, _, _ in cl:
        rep.add('cpu%s int' % first, load(exe, 'run', 'int', first, 500)['rate'], 'Mop/s')
        rep.add('cpu%s fp' % first, load(exe, 'run', 'fp', first, 400)['rate'], 'Mflop/s')
        clk = load(exe, 'run', 'chain', first, 300)
        # rate: one addition per cycle, so it is the clock even without a counter
        rep.add('cpu%s clock, add chain' % first, clk['rate'], 'MHz')
        if clk['mhz']:
            rep.add('cpu%s clock, cycle counter' % first, clk['mhz'], 'MHz')
    for first, cpus, _ in cl:
        if ',' in cpus:
            rep.add('cpu%s-%s int' % (first, cpus.split(',')[-1]), load(exe, 'run', 'int', cpus, 500)['rate'], 'Mop/s')
    n = os.cpu_count()
    r = load(exe, 'run', 'int', '0-%d' % (n - 1), 800)
    rep.add('all CPUs int', r['rate'], 'Mop/s')
    rep.add('all CPUs fp', load(exe, 'run', 'fp', '0-%d' % (n - 1), 800)['rate'], 'Mflop/s')


def t_mem(rep, exe):
    cl = clusters()
    for k in ('read', 'write', 'copy'):
        for first, _, _ in cl:
            rep.add('cpu%s memory %s' % (first, k), load(exe, 'run', k, first, 300)['rate'], 'MB/s')
        rep.add('all CPUs memory %s' % k, load(exe, 'run', k, '0-%d' % (os.cpu_count() - 1), 400)['rate'], 'MB/s')
    for first, _, _ in cl:
        rep.add('cpu%s latency 2 MiB' % first, load(exe, 'lat', first, 2048, 150)['ns'], 'ns', 'lower', 1)
        rep.add('cpu%s latency 64 MiB' % first, load(exe, 'lat', first, 65536, 300)['ns'], 'ns', 'lower', 1)


def t_sd(rep, exe, mib):
    f = os.path.join(cache_dir(), 'testfile')
    dev = subprocess.run(['findmnt', '-no', 'SOURCE', '-T', cache_dir()], capture_output=True, text=True).stdout
    if 'mmcblk' not in dev:
        rep.note('the test file is not on an SD card')
    if not os.path.exists(f) or os.path.getsize(f) != mib << 20:
        if shutil.disk_usage(cache_dir()).free < (mib << 20) * 4:
            return rep.note('SD test skipped: little free space')
        print('  (first run: writing a %d MiB test file)' % mib, flush=True)
        load(exe, 'mkfile', f, mib)
        time.sleep(2)

    def rand(tag):
        r = load(exe, 'io', f, 'rand', 4, 1, 2500)
        rep.add('SD random 4k QD1' + tag, r['iops'], 'IOPS')
        rep.add('SD random 4k QD1 p99' + tag, r['p99us'], 'us', 'lower')
    rand('')
    try:    # as the vendor kernel does for the SD controller: 44 us
        q = open('/dev/cpu_dma_latency', 'wb', buffering=0)
    except OSError:
        rep.note('without root: no SD test with short CPU idle latency')
    else:
        with q:
            q.write(struct.pack('i', 44))
            rand(', 44 us')
    r = load(exe, 'io', f, 'rand', 4, 8, 2500)
    rep.add('SD random 4k QD8', r['iops'], 'IOPS')
    rep.add('SD sequential 1M', load(exe, 'io', f, 'seq', 1024, 1, 3000)['mbs'], 'MB/s', digits=1)


VS = b"""#version 300 es
out vec2 uv;
void main() {
    vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    uv = p;
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}"""
FS_NOISE = b"""#version 300 es
precision highp float; precision highp int;
uniform float t; out vec4 c;
void main() {
    uvec2 p = uvec2(gl_FragCoord.xy); uint s = p.x * 73856093u ^ p.y * 19349663u ^ uint(t);
    s ^= s << 13; s ^= s >> 17; s ^= s << 5; s *= 1597334677u;
    c = vec4(uvec4(s, s >> 8, s >> 16, s >> 24) & 255u) / 255.0;
}"""
# little arithmetic, four full-size textures: limited by memory
FS_MEM = b"""#version 300 es
precision mediump float; in highp vec2 uv; out vec4 c;
uniform sampler2D a0, a1, a2, a3; uniform highp float t;
void main() {
    c = (texture(a0, uv) + texture(a1, uv) + texture(a2, uv) + texture(a3, uv)) * 0.25 + vec4(t * 1e-6);
}"""
# no textures: limited by the GPU core clock
FS_ALU = b"""#version 300 es
precision highp float; in vec2 uv; out vec4 c; uniform float t;
void main() {
    vec4 v = vec4(uv, uv.yx) + t * 1e-3;
    for (int i = 0; i < 48; i++) v = v * v.wxyz + v.yzwx * 0.37 + 0.11;
    c = fract(v);
}"""


class Gl:
    """GLES 3 without a window (EGL surfaceless), by hand: no header or binding needed."""
    def __init__(self):
        e = self.e = C.CDLL('libEGL.so.1')
        g = self.g = C.CDLL('libGLESv2.so.2')
        for f in ('eglGetPlatformDisplay', 'eglCreateContext'):
            getattr(e, f).restype = C.c_void_p
        d = e.eglGetPlatformDisplay(0x31DD, None, None)     # EGL_PLATFORM_SURFACELESS_MESA
        self.d = C.c_void_p(d)
        if not d or not e.eglInitialize(self.d, None, None):
            raise RuntimeError('no surfaceless EGL display')
        e.eglBindAPI(0x30A0)
        cfg, n = C.c_void_p(), C.c_int()
        e.eglChooseConfig(self.d, (C.c_int * 5)(0x3033, 0, 0x3040, 0x40, 0x3038), C.byref(cfg), 1, C.byref(n))
        ctx = e.eglCreateContext(self.d, cfg if n.value else None, None, (C.c_int * 3)(0x3098, 3, 0x3038))
        if not ctx or not e.eglMakeCurrent(self.d, None, None, C.c_void_p(ctx)):
            raise RuntimeError('no GLES 3 context')
        g.glGetString.restype = C.c_char_p
        g.glFenceSync.restype = C.c_void_p
        g.glClientWaitSync.argtypes = [C.c_void_p, C.c_uint, C.c_uint64]
        g.glDeleteSync.argtypes = [C.c_void_p]
        g.glUniform1f.argtypes = [C.c_int, C.c_float]
        self.renderer = g.glGetString(0x1F01).decode()
        v = C.c_uint()
        g.glGenVertexArrays(1, C.byref(v))
        g.glBindVertexArray(v)
        g.glViewport(0, 0, W, H)

    def program(self, fs):
        g, p = self.g, self.g.glCreateProgram()
        for kind, src in ((0x8B31, VS), (0x8B30, fs)):
            s = g.glCreateShader(kind)
            g.glShaderSource(s, 1, C.byref(C.c_char_p(src)), None)
            g.glCompileShader(s)
            g.glAttachShader(p, s)
        g.glLinkProgram(p)
        ok = C.c_int()
        g.glGetProgramiv(p, 0x8B82, C.byref(ok))
        if not ok.value:
            raise RuntimeError('shader does not link')
        g.glUseProgram(p)
        return p, g.glGetUniformLocation(p, b't')

    def target(self):
        g, t, f = self.g, C.c_uint(), C.c_uint()
        g.glGenTextures(1, C.byref(t))
        g.glBindTexture(0x0DE1, t)
        g.glTexStorage2D(0x0DE1, 1, 0x8058, W, H)   # RGBA8
        for k in (0x2800, 0x2801):
            g.glTexParameteri(0x0DE1, k, 0x2600)
        g.glGenFramebuffers(1, C.byref(f))
        g.glBindFramebuffer(0x8D40, f)
        g.glFramebufferTexture2D(0x8D40, 0x8CE0, 0x0DE1, t, 0)
        if g.glCheckFramebufferStatus(0x8D40) != 0x8CD5:
            raise RuntimeError('framebuffer incomplete')
        return t, f

    def frames(self, fs, secs, texs=()):
        """Draw full-screen frames with two in flight; return frames per second."""
        g = self.g
        p, loc = self.program(fs)
        for i, t in enumerate(texs):
            g.glActiveTexture(0x84C0 + i)
            g.glBindTexture(0x0DE1, t)
            g.glUniform1i(g.glGetUniformLocation(p, b'a%d' % i), i)
        q, n, start, t0 = [], 0, 0, time.monotonic()
        while True:
            g.glUniform1f(loc, float(n % 1000))
            g.glInvalidateFramebuffer(0x8D40, 1, C.byref(C.c_uint(0x8CE0)))
            g.glDrawArrays(4, 0, 3)
            q.append(g.glFenceSync(0x9117, 0))
            g.glFlush()
            if len(q) > 2:
                s = q.pop(0)
                if g.glClientWaitSync(s, 1, 10 ** 10) in (0x911B, 0x911D):
                    raise RuntimeError('the GPU did not finish a frame')
                g.glDeleteSync(s)
            n += 1
            now = time.monotonic()
            if not start and now - t0 > 0.7:    # clocks are up by now
                start, t0 = n, now
            elif start and now - t0 > secs:
                break
        for s in q:
            g.glClientWaitSync(s, 1, 10 ** 10)
            g.glDeleteSync(s)
        if g.glGetError():
            raise RuntimeError('GL error')
        return (n - start) / (now - t0)


def gpu_votes():
    """The GPU's bandwidth request (root). A software list of requests, not registers."""
    s = rd('/sys/kernel/debug/interconnect/interconnect_summary') or ''
    v = [int(l.split()[-1]) for l in s.splitlines() if '3d00000.gpu' in l and l.split()[-1].isdigit()]
    return max(v) if v else None


def t_gpu(rep, exe, secs=4):
    gl = Gl()
    rep.gpu = gl.renderer
    if 'llvmpipe' in gl.renderer:
        rep.note('software rendering (llvmpipe): not a GPU result')
    texs = []
    for i in range(4):
        t, _ = gl.target()
        p, loc = gl.program(FS_NOISE)
        gl.g.glUniform1f(loc, float(i * 7919))
        gl.g.glDrawArrays(4, 0, 3)
        texs.append(t)
    gl.target()
    a = gpu_residency()
    rep.add('GPU memory-limited 2944x1840', gl.frames(FS_MEM, secs, texs), 'fps', digits=1)
    v = gpu_votes()
    b = gpu_residency()
    rep.add('GPU shader-limited 2944x1840', gl.frames(FS_ALU, secs), 'fps', digits=1)
    c = gpu_residency()
    rep.gpu_mhz = {'memory-limited': delta(a['ms'], b['ms']), 'shader-limited': delta(b['ms'], c['ms'])}
    if os.path.exists('/sys/kernel/debug/interconnect'):
        rep.note('GPU bandwidth request under load: %s kB/s' % v)


# ---- frame pacing: a GTK 4 window, timed by the compositor ---------------------

def pacing_window(secs):
    import gi
    for lib, ver in (('Gtk', '4.0'), ('Gdk', '4.0'), ('Graphene', '1.0')):
        gi.require_version(lib, ver)
    from gi.repository import Gdk, GLib, Graphene, Gtk
    stamps, state, main = {}, {'n': 0, 'refresh': 0}, GLib.MainLoop()

    class View(Gtk.Widget):
        def do_snapshot(self, s):
            w, h, n = self.get_width(), self.get_height(), state['n']
            r = Graphene.Rect()
            c = Gdk.RGBA()
            c.red, c.green, c.blue, c.alpha = 0.12, 0.12, 0.14, 1
            s.append_color(c, r.init(0, 0, w, h))
            s.push_blur(24)
            for i in range(32):     # a blurred strip, as under a panel
                c.red, c.green, c.blue = 0.2 + (i % 5) / 8, 0.3 + (i % 7) / 12, 0.6
                s.append_color(c, r.init((i % 16) * w / 16, (i // 16) * h / 12 + n % 40, w / 20, h / 14))
            s.pop()
            for i in range(160):    # a scrolling grid
                c.red, c.green, c.blue = 0.8, 0.5 + (i % 7) / 14, 0.3
                s.append_color(c, r.init((i % 16) * w / 16 + 12, ((i // 16) * h / 10 + n * 9) % h, w / 40, h / 28))

    def collect(clock):
        for k in range(clock.get_history_start(), clock.get_frame_counter()):
            t = clock.get_timings(k)
            if t and t.get_complete() and t.get_presentation_time():
                stamps[k] = t.get_presentation_time()
                state['refresh'] = t.get_refresh_interval() or state['refresh']

    def tick(view, clock):
        state['n'] += 1
        collect(clock)
        view.queue_draw()
        return True

    Gtk.init()
    win, view = Gtk.Window(title='tbperf'), View()
    win.set_child(view)
    win.maximize()      # not full screen: the compositor then really composes
    view.add_tick_callback(tick)
    win.present()
    GLib.timeout_add(int(secs * 1000) + 1000, main.quit)
    main.run()
    t = [stamps[k] for k in sorted(stamps)]
    t = [x for x in t if x - t[0] > 1000000] if t else t   # the first second: window opening
    print(json.dumps({'us': [b - a for a, b in zip(t, t[1:]) if b > a], 'refresh': state['refresh']}))


def t_pacing(rep, exe, secs=6):
    if os.geteuid() == 0 or not (os.environ.get('WAYLAND_DISPLAY') or os.environ.get('DISPLAY')):
        return rep.note('frame pacing skipped: run it as the desktop user in a desktop session')
    for tag, busy in (('', False), (' under CPU load', True)):
        bg = subprocess.Popen([exe, 'run', 'int', '0-%d' % (os.cpu_count() - 1), str((secs + 3) * 1000)],
                              stdout=subprocess.DEVNULL) if busy else None
        try:
            p = subprocess.run([sys.executable, os.path.abspath(__file__), '_pacing', str(secs)],
                               capture_output=True, text=True, timeout=secs + 20)
        except subprocess.TimeoutExpired:
            return rep.note('frame pacing skipped: the window did not finish')
        finally:
            if bg:
                bg.terminate()
                bg.wait()
        if p.returncode:
            return rep.note('frame pacing skipped: ' + (p.stderr.strip().splitlines() or ['no GTK 4'])[-1])
        d = json.loads(p.stdout.splitlines()[-1])
        us, ref = sorted(d['us']), d['refresh']
        if len(us) < 60 or not ref:
            return rep.note('frame pacing skipped: the compositor reported %d frames' % len(us))
        worst = us[-max(1, len(us) // 100):]
        rep.pacing_hz = round(1e6 / ref, 1)
        rep.add('frames average' + tag, 1e6 * len(us) / sum(us), 'fps', digits=1)
        rep.add('frames 1% low' + tag, 1e6 * len(worst) / sum(worst), 'fps', digits=1)
        rep.add('missed refreshes' + tag, 100 * sum(round(x / ref) - 1 for x in us if x > ref) / (sum(us) / ref),
                '%', 'lower', 2)
        rep.add('longest frame' + tag, us[-1] / 1000, 'ms', 'lower', 1)


# ---- commands ---------------------------------------------------------------

TESTS = {'cpu': t_cpu, 'mem': t_mem, 'sd': t_sd, 'gpu': t_gpu, 'pacing': t_pacing}


def save(path, doc):
    with open(path, 'w') as f:
        json.dump(doc, f, indent=1)
        f.write('\n')
    print('saved ' + path)


def run(a):
    want = a.only.split(',') if a.only else list(TESTS)
    bad = set(want) - set(TESTS)
    if bad:
        sys.exit('unknown test: ' + ', '.join(bad))
    exe, rep, t0 = loader(), Report(), time.monotonic()
    doc = {'format': 1, 'label': a.label, 'time_utc': time.strftime('%Y-%m-%dT%H:%MZ', time.gmtime()),
           'loader': hashlib.sha256(open(exe, 'rb').read()).hexdigest()[:12], 'settings': settings(),
           'start_c': {k: round(v, 1) for k, v in hottest(temps()).items()}, 'stages': {}}
    print('start: ' + (', '.join('%s %.0f C' % x for x in doc['start_c'].items()) or 'no temperatures'))
    for name in want:
        print(name)
        s, before = Sampler(), cpu_residency()
        s.start()
        try:
            TESTS[name](rep, exe, *([a.sd_mib] if name == 'sd' else []))
        except Exception as e:      # keep the results of the other parts
            rep.note('%s test failed: %s' % (name, e))
        st, after = s.finish(), cpu_residency()
        st['cpu_mhz_share'] = {p: delta(before.get(p, {}), v) for p, v in after.items()}
        doc['stages'][name] = st
        if st['max_c']:
            print('  %-34s %s' % ('hottest', ', '.join('%s %.0f C' % x for x in st['max_c'].items())))
    doc.update(results=rep.r, notes=rep.notes, seconds=round(time.monotonic() - t0), gpu=getattr(rep, 'gpu', None),
               gpu_mhz_share=getattr(rep, 'gpu_mhz', None), refresh_hz=getattr(rep, 'pacing_hz', None))
    for k, v in (doc['gpu_mhz_share'] or {}).items():
        print('GPU clock, %s: %s' % (k, ', '.join('%s MHz %s %%' % x for x in v.items()) or 'unknown'))
    print('%d s' % doc['seconds'])
    save(a.out or time.strftime('tbperf-%Y%m%d-%H%M%S.json'), doc)


def compare(a):
    x, y = (json.load(open(p)) for p in (a.before, a.after))
    print('%-34s %11s %11s %8s' % ('', x.get('label') or 'before', y.get('label') or 'after', 'change'))
    for k, v in {**x['results'], **y['results']}.items():
        p, q = (d['results'].get(k, {}).get('value') for d in (x, y))
        ch = ''
        if p is not None and q is not None and p:
            pc = 100 * (q - p) / p
            good = (pc > 0) == (v['better'] == 'higher')
            ch = '%+7.1f%%%s' % (pc, '' if abs(pc) < 3 else ' better' if good else ' WORSE')
        print('%-34s %11s %11s %s %s' % (k, '-' if p is None else p, '-' if q is None else q, ch, v['unit']))
    for k in sorted(set(x['settings']) | set(y['settings'])):
        p, q = x['settings'].get(k), y['settings'].get(k)
        if p != q:
            print('setting %s: %s -> %s' % (k, p, q))
    print('start temperature: %s -> %s' % (x['start_c'], y['start_c']))
    if x['loader'] != y['loader']:
        print('WARNING: different tbperf-load programs, the CPU and memory numbers do not compare')
    if x.get('refresh_hz') != y.get('refresh_hz'):
        print('WARNING: different refresh rates')
    print('Changes under about 3 % are noise. Compare three runs of each.')


def sustain(a):
    if 'cpu' not in temps_all():
        sys.exit('no CPU temperature: the heat run would have no limit')
    exe, rows, end, t0 = loader(), [], time.monotonic() + a.minutes * 60, time.monotonic()
    gpu = subprocess.Popen([sys.executable, os.path.abspath(__file__), '_gpuload', str(a.minutes * 60)])
    print('%6s %10s %8s %8s %6s %6s %6s %6s' % ('s', 'Mop/s', 'MHz cpu7', 'GPU MHz', 'cpu C', 'gpu C', 'batt C', 'W'))
    try:
        while time.monotonic() < end:
            n = os.cpu_count()
            r = load(exe, 'run', 'int', '0-%d' % (n - 1), 4000)['rate']
            clk = load(exe, 'run', 'chain', n - 1, 300)['rate']
            t, w = temps_all(), battery_w()
            row = {'s': round(time.monotonic() - t0), 'mops': round(r), 'mhz': round(clk),
                   'gpu_mhz': (num(GPU + '/cur_freq') or 0) // 1000000, 'c': {k: round(v, 1) for k, v in t.items()},
                   'w': None if w is None else round(w, 2)}
            rows.append(row)
            print('%6d %10d %8d %8d %6.1f %6.1f %6.1f %6s' % (
                row['s'], row['mops'], row['mhz'], row['gpu_mhz'], t.get('cpu', 0), t.get('gpu', 0),
                t.get('battery', 0), row['w']), flush=True)
            hot = ['%s %.0f C' % (k, v) for k, v in t.items() if v >= STOP_C[k]]
            if hot or 'cpu' not in t:
                print('stopped: ' + (', '.join(hot) or 'no CPU temperature'))
                break
            if gpu.poll() is not None and time.monotonic() < end:
                print('stopped: the GPU load ended early')
                break
    finally:
        gpu.terminate()
        gpu.wait()
    if a.out:
        save(a.out, {'format': 1, 'settings': settings(), 'sustain': rows})


def main():
    if sys.argv[1:2] == ['_pacing']:
        return pacing_window(float(sys.argv[2]))
    if sys.argv[1:2] == ['_gpuload']:
        gl = Gl()
        gl.target()
        return gl.frames(FS_ALU, float(sys.argv[2]))
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    s = p.add_subparsers(dest='cmd', required=True)
    r = s.add_parser('run')
    r.add_argument('-o', '--out')
    r.add_argument('--label', default='')
    r.add_argument('--only')
    r.add_argument('--sd-mib', type=int, default=256)
    r.set_defaults(fn=run)
    c = s.add_parser('compare')
    c.add_argument('before')
    c.add_argument('after')
    c.set_defaults(fn=compare)
    u = s.add_parser('sustain')
    u.add_argument('minutes', type=float, nargs='?', default=10)
    u.add_argument('-o', '--out')
    u.set_defaults(fn=sustain)
    a = p.parse_args()
    a.fn(a)


if __name__ == '__main__':
    main()
