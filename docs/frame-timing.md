# Frame timing: GPU driver, shell and a better measurement

Follows [frame-pacing.md](frame-pacing.md), which shows that the CPU limits the desktop. This page covers the GPU driver, what the shell does in its long frames, and [`tools/framepace.py`](../tools/framepace.py). Sources read: the kernel of [`KERNEL_BASE`](../KERNEL_BASE), mutter and gnome-shell 51.0, and the current Blur my Shell. Nothing here has run on the tablet yet.

Marks: **[source]** follows from the code, **[inferred]** is a conclusion from it, **[measure]** needs the tablet.

## GPU driver

Leave the devfreq tuning as it is.

- **A burst after idle already starts fast.** If the GPU was idle for more than 50 ms, `msm_devfreq_active()` asks for at least twice the last frequency before the first submit reaches the ring, and holds it for 50 ms. From 305 MHz that is 610 MHz, so the next level up: 670 MHz. [source]
- **Do not shorten the 50 ms idle threshold.** 24 and 30 fps video leaves gaps of up to 42 and 33 ms. With a shorter threshold every video frame would renew a 50 ms boost, and the GPU would stay at the top level. [inferred]
- **`polling_interval` changes three things**: the sampling period, the length of the boost and the idle threshold use the same field. The run with 10 ms polling therefore also had a 10 ms boost. [source] It showed no gain, so 50 ms stays.
- **The deadline boost does not act on GNOME Shell's own frames.** The kernel sets a deadline when a commit has to wait for a fence. mutter waits for the GPU itself, on a sync file, and commits afterwards with implicit sync off, and it never sets a deadline on that file. The "3 ms before the deadline" lead is therefore not a problem at 144 Hz, and changing it has no effect on the shell. [source] Direct scanout of a full-screen client still uses it. [inferred]
- **The deadline boost has a bug**, fixed by [`mainline-7.3/0003`](../patches/mainline-7.3/0003-drm-msm-fix-the-fence-deadline-boost-after-the-seqno.patch). Fence numbers wrap after 256 fences, and an unsigned `max()` then keeps the old number. If a deadline came before the wrap, the ring never boosts again. [source] Whether this happens on the tablet is not known. [measure] The fix is correct for upstream, but do not expect it to change the overview.
- **Teaching mutter to set the deadline is not worth it now.** With the fix, each frame that is late by the 3 ms rule would hold double the frequency for 50 ms, about 7 frames, so animations would run at the top GPU level. The measurements show no gain from that level.

One knob is worth a test: the GPU powers down after 66 ms without work, and the next submit waits until it is up again. The time this takes is not known. [measure] Compare with `--period 1`, so that the GPU does power down between two requests:

```sh
sudo tools/framepace.py --period 1 --set gpu-awake \
    /sys/bus/platform/devices/3d00000.gpu/power/autosuspend_delay_ms=1000
```

If the first frame does not get faster, drop it: a longer delay keeps the GPU powered after every small update.

## Long frames in the shell

- **Opening the overview rebuilds it.** `_updateWorkspacesViews()` destroys the workspace views and creates them again, with every window preview, before the first frame of the animation. [source] The cost should grow with the number of windows and workspaces. [measure] No setting avoids this. A faster CPU for this thread, as in the plan of frame-pacing.md, helps directly.
- **Shader compilation is not the usual cause.** Mesa keeps compiled shaders on disk, and the test opens the overview dozens of times, so only the first opening could compile anything. [inferred] Do not disable or clear `~/.cache/mesa_shader_cache`.
- **Blur my Shell**: static blur draws the blurred wallpaper once and reuses it; dynamic blur draws it again whenever something behind it changes. [source] Static is the default for the panel and the dock. Keep it, and test the parts one at a time.
- **mutter 51 already has** triple buffering, chosen per frame, and the frame scheduling work of 51.beta and 51.rc. [source] No setting for these is left to turn on. The 51.1 and 51.2 notes list no fix for overview frames. `CLUTTER_*` and `MUTTER_DEBUG_*` variables are for debugging, not tuning.

Candidates, most useful first. Each can be measured without a reboot:

```sh
B=gsettings:org.gnome.shell.extensions.blur-my-shell
tools/framepace.py --set no-overview-blur $B.overview:blur=false \
                   --set no-dock-blur $B.dash-to-dock:blur=false \
                   --set no-folder-blur $B.appfolder:blur=false
```

Then compare with both extensions off, by hand in two runs, because loading an extension disturbs the frames that follow.

## Measurement

`tools/framepace.py` opens and closes the overview over D-Bus and takes the time of each page flip from one of two sources. Neither takes a modeset lock.

| Source | Needs | Gives |
| --- | --- | --- |
| `mutter` | Nothing new. mutter's profiler on D-Bus; Fedora's spec builds mutter with it | The kernel's vblank time of each presented frame, and what the shell did in between |
| `trace` | root, and the two options below | The vblank number and time of each flip, from `drm_vblank_event` and `drm_vblank_event_delivered` |

```
CONFIG_FTRACE=y
CONFIG_ENABLE_DEFAULT_TRACERS=y
```

`olddefconfig` keeps them and leaves the function tracer off. They also turn on uprobes and BPF trace events. Unused tracepoints are patched out to no-ops; the growth of the image has not been measured. **Start with `mutter`**: it needs no new kernel, and it names the work in the longest frames. Its marks cost some CPU time in every setting alike, so compare settings, not absolute numbers. `trace` is the check that this cost does not change the ranking.

How it counts:

- Settings run in random order in blocks of 8 requests, until each has 1000 frames. That takes about 40 s per setting, so about 80 s for one setting against `as-is`. [inferred from 65 fps]
- An interval counts if it starts within 230 ms of the request. The animation lasts 250 ms from a later moment, so another frame is still due: a long interval counts in full, and the pause after the animation never does.
- "x % low" is 1000 divided by the mean of the slowest x % of the intervals, in ms, as in frame-pacing.md. 1000 frames give 10 for the 1 % low.
- The 90 % range comes from resampling whole transitions. **Call a setting better only if the range of the difference excludes zero**; the script says so.
- The time to the first frame is listed separately, as are opening and closing.

Values are read before the run and put back at the end, after an error, on Ctrl-C and on SIGTERM. SIGKILL leaves the last setting active. The script writes only a fixed list of sysfs files (CPU and GPU frequency limits, control group clamps, the GPU's power-down delay) and GSettings keys. It reads `min_freq` several times, because that file also shows short GPU boosts.

For the plan in frame-pacing.md, once the kernel has utilisation clamps, find the group of the shell in `/proc/PID/cgroup` and run:

```sh
sudo tools/framepace.py --set clamp /sys/fs/cgroup/GROUP/cpu.uclamp.min=60
```

Checked off the tablet: both parsers against made-up data, and a full run against a stand-in for the shell on a private bus, with restore after a normal end and after SIGTERM. Not checked: the real profiler output, the real tracepoints and the control group files.
