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

## Plan

`CONFIG_UCLAMP_TASK` and `CONFIG_UCLAMP_TASK_GROUP` are not set. With a minimum utilisation clamp on the shell's control group, the scheduler gives its threads a big core and a high clock while they run, and nothing while they sleep. The policy then stays in the kernel; user space only names the group once.
