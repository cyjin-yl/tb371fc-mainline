# Sound profile (ALSA UCM)

`ucm2/Lenovo/tb371fc/` has the devices of the sound card: speakers, internal microphone, USB-C headphones and USB-C headset microphone. Install it only together with a kernel that has patches 0034 to 0041. Older kernels have no headphone path and report a headset that is not there, so the sound server would choose it.

```sh
sudo install -D -m 644 -t /usr/share/alsa/ucm2/Lenovo/tb371fc ucm2/Lenovo/tb371fc/*.conf
sudo ln -sfn ../../Lenovo/tb371fc/tb371fc.conf /usr/share/alsa/ucm2/conf.d/sm8250/TB371FC.conf
```

Then log in again. **Not tested yet:** the file is read without errors by `alsaucm`, but nothing has been played through a USB-C headset. Start at a low volume. Why it is needed: [docs/debugging.md](../../docs/debugging.md#audio-errors-at-boot).
