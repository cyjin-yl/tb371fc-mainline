# Desktop frame pacing

Measured on 2026-12-23, image `sd1` (7.3.10), GNOME 51, 2944x1840 at 144 Hz, Dash to Dock and Blur my Shell on. The user reports that the desktop stutters and asked to judge it by the **1 % low**, not by the average.

## Method

The GNOME overview is opened and closed over D-Bus. A real-time sampler reads the framebuffer id of the primary plane every 1.5 ms and records the time between changes, during the first 220 ms of the animation only. Settings are interleaved in random order over 3 or 4 rounds. "x % low" is 1000 divided by the mean of the slowest x % of the intervals.

Limits: 260 to 510 frames per setting, so the 1 % low rests on 3 to 5 frames; read it together with the 5 % low. The debugfs file takes the modeset locks, so the sampler itself waits for commits, and disturbs them, in most runs. Compare rows, do not quote them as absolute frame rates. Earlier runs that included the time after the animation were misleading and are not listed.

## Result

| Run 1 | avg | 5 % low | 1 % low | worst |
| --- | --- | --- | --- | --- |
| as shipped | 63 | 19 | 13 | 104 ms |
| GPU polling 10 ms, threshold 30 % | 65 | 19 | 13 | 100 ms |
| GPU fixed at 670 MHz | 64 | 17 | 13 | 84 ms |
| CPU minimum 1171/1478/1402 MHz | 73 | 24 | 15 | 83 ms |
| CPU minimum and GPU polling 10 ms | 75 | 22 | 13 | 101 ms |
| CPU and GPU at maximum | 95 | 39 | 24 | 57 ms |

| Run 2 | avg | 5 % low | 1 % low | worst |
| --- | --- | --- | --- | --- |
| as shipped | 64 | 20 | 14 | 76 ms |
| gnome-shell on CPUs 4 to 7 | 75 | 21 | 15 | 70 ms |
| energy-aware scheduling off | 69 | 20 | 13 | 84 ms |
| CPUs 4 to 7 and CPU minimum | 84 | 28 | 16 | 75 ms |
| CPUs 4 to 7, CPU and GPU at maximum | 102 | 51 | 33 | 41 ms |

## Cause

- **The CPU limits, not the GPU.** Pinning the GPU alone changes nothing.
- **The main thread of gnome-shell does nearly all the work** (4.2 s of CPU time in 9 s; the driver thread 0.9 s, the KMS thread 0.3 s) and **spent about 53 % of its samples on the little cores**, which have 28 % of the prime core's capacity. Between frames it sleeps, so its tracked utilisation stays low; energy-aware scheduling then places it on a little core and schedutil keeps the clock low.
- The time is spread over the JavaScript engine, GObject, Clutter and the Mesa driver. No single function stands out (the largest is below 2 %).
- Even at maximum clocks the 1 % low is 33. The rest is long frames in the shell itself.

## Fix

`CONFIG_UCLAMP_TASK` and `CONFIG_UCLAMP_TASK_GROUP` are on since image `perf1`. `settings/pacing/install.sh` gives the control group of gnome-shell a minimum clamp of 75 %. The scheduler then puts its threads on CPUs 4 to 7 and asks for a high clock while they run. When they sleep, the clamp is gone. The policy runs in the kernel; user space only names the group at login, because systemd has no setting for it.

- **Why 75 %.** Above 28 % the little cores no longer fit. With the 3187 MHz level, the mid cores have a capacity of 777 of 1024, so more than 75.8 % would leave only CPU 7. Fall back to 60 % if heat or battery suffers.
- **Why the parents too.** A group cannot have a higher effective minimum than its parents, and the default is 0. **Every** level counts: `user.slice`, `user-UID.slice`, `user@UID.service`, `session.slice`. The first version left out `session.slice` and did nothing, although `cpu.uclamp.min` of the shell read 75.
- **Check the thread, not the group file.** With the clamp active this prints 768; 0 means that a parent caps it: `grep 'effective uclamp.min' /proc/$(pgrep -xo gnome-shell)/sched`
- **Why the real-time default clamp.** The first clamp turns the mechanism on for all tasks. Real-time tasks, threaded interrupts among them, would then all prefer CPU 7. `kernel.sched_util_clamp_min_rt_default = 128` prevents that.
- **The KMS thread** runs as SCHED_OTHER by design: mutter defaults to a high priority instead of real-time since version 48.

## Better measurement

`tools/framepace.py` uses the presentation times of mutter's own profiler, without the modeset locks. Baseline on image `sd1`, on the charger, with the user's normal applications open (so the machine was busy): 1082 frames, average 45, 5 % low 15, **1 % low 11.6** (90 % range 9.7 to 13.7), worst 167 ms. A shorter run just before gave a 1 % low of 5.7 with 311 frames.

### Result on image `perf1` (2026-12-23)

On the charger, applications open. Both settings are interleaved in random order within one run; "off" sets the clamp of the shell's group to 0.

| Run | Clamp | frames | avg | 5 % low | 1 % low (90 % range) | worst |
| --- | --- | --- | --- | --- | --- | --- |
| `session.slice` at 0 (clamp not effective) | on | 1531 | 44 | 15 | 10.2 (8.9 to 11.9) | 150 ms |
| | off | 1560 | 45 | 15 | 11.4 (10.4 to 12.8) | 150 ms |
| `session.slice` at 75 | **on** | 1880 | **57** | **31** | **25.3** (22.8 to 27.9) | 67 ms |
| | off | 1521 | 46 | 16 | 12.3 (10.8 to 13.9) | 150 ms |

- **The clamp doubles the 1 % low**: 13.0 fps better, 90 % range 10.2 to 16.2.
- **`perf1` alone, with its 3187 MHz level, does not**: without an effective clamp it is where `sd1` was.
- The overview still misses 53 % of the vblanks at 144 Hz (64 % without the clamp).
- Do not measure in the first minutes after boot. A run at 2 minutes of uptime contained a single frame of 6.3 s, with applications still starting.
- Not measured: battery use and heat with the clamp.
- The tool warns that the intervals are not multiples of the refresh period. Unexplained; it applies to all rows, so compare rows only.
