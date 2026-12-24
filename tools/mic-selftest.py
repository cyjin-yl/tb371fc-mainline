#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Plays four soft tones and measures what each microphone hears.

    mic-selftest.py [VOLUME]      0.35 if not given; needs numpy and PipeWire

The recording stays in memory and is thrown away. Volume and mute are put back.
Read the result like this: "tone" well above "floor", "2nd harm" far below "tone",
both channels alike, and a room near silence far below 0 dBFS."""
import subprocess
import sys
import threading
import time

import numpy as np

RATE = 48000
TONES = [300, 1000, 3000, 8000]
SINK = "@DEFAULT_AUDIO_SINK@"
RAW = ["--rate", str(RATE), "--channels", "2", "--format", "s16", "--raw", "-"]


def wpctl(*args):
    return subprocess.run(["wpctl", *args], capture_output=True, text=True).stdout


def db(v):
    return 20 * np.log10(v + 1e-9)


def record(volume):
    t = np.arange(int(.45 * RATE)) / RATE
    ramp = np.minimum(1, np.minimum(t, t[::-1]) / .02)
    tones = np.concatenate([.25 * np.sin(2 * np.pi * f * t) * ramp for f in TONES])
    play = (np.repeat(tones[:, None], 2, 1) * 32767).astype("<i2").tobytes()
    old = wpctl("get-volume", SINK)
    rec = subprocess.Popen(["pw-record", *RAW], stdout=subprocess.PIPE)
    data = []
    reader = threading.Thread(target=lambda: data.append(rec.stdout.read()))
    reader.start()
    try:
        time.sleep(1.5)
        wpctl("set-volume", SINK, volume)
        wpctl("set-mute", SINK, "0")
        subprocess.run(["pw-play", *RAW], input=play)
        time.sleep(.6)
    finally:
        wpctl("set-volume", SINK, old.split()[1])
        if "MUTED" in old:
            wpctl("set-mute", SINK, "1")
        rec.terminate()
        reader.join()
    d = np.frombuffer(data[0], "<i2")
    # The first 0.8 s are the start of the converters.
    return d[:len(d) // 2 * 2].reshape(-1, 2)[int(.8 * RATE):] / 32768


def main():
    d = record(sys.argv[1] if len(sys.argv) > 1 else "0.35")
    n = 2400
    window = np.hanning(n)
    for ch in range(2):
        y = d[:, ch]
        s = np.array([np.abs(np.fft.rfft(y[i:i + n] * window)) / (n / 4) for i in range(0, len(y) - n, n // 2)])
        print(f"microphone {ch}: peak {db(abs(y).max()):.1f} dBFS, room {db(y[:RATE // 2].std()):.1f} dBFS")
        for f in TONES:
            k = round(f * n / RATE)
            band = s[:, k - 1:k + 2].max(1)
            tone, floor = np.sort(band)[-6:].mean(), np.median(band[:18])
            print(f"  {f:5} Hz  tone {db(tone):6.1f}  floor {db(floor):6.1f}  2nd harm {db(s[band.argmax(), 2 * k - 1:2 * k + 2].max()):6.1f}")


main()
