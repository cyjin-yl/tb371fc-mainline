# SELinux, and the way back when a system does not start

State: 2026-12-25. The kernel has SELinux from image `sel1` on. The tablet runs *enforcing* since that day. A root decides for itself: with `SELINUX=disabled` nothing changes.

## Switch it on

On a root that was set up without SELinux ([`settings/selinux/install.sh`](../settings/selinux/install.sh), as root, on the tablet):

1. `install.sh label` writes the labels. It takes some minutes and works on an old kernel too.
2. `install.sh on` sets *permissive* and installs the start counter. Restart.
   `on` also loads the policy module `tb371fc` (below).
   If the next start shows text about *Relabeling*, wait: Fedora labels the whole root again without network or desktop, and restarts by itself. Every start with SELinux off asks for this with the file `/.autorelabel`. `on` removes it, because the labels are fresh; a later start with SELinux off brings it back.
3. Use the tablet: sound, cameras, fingerprint, suspend, containers. *Permissive* refuses nothing, it only writes down what it would refuse. `install.sh check` lists that.
4. `install.sh enforce` when the list is empty. It refuses if not.

`install.sh -r` goes back to *permissive*.

## When a system does not start

In this order, the mildest first:

| What | How | What it changes |
|---|---|---|
| Nothing, wait | Two starts in a row that did not get as far as the login screen for a minute: the third one is *permissive* by itself. After four, SELinux is off | only this start |
| Relax SELinux by hand | On the card, in `tb371fc-linux/entries/fedora.conf`: `options enforcing=0`, or `options selinux=0` | every start while the line is there |
| Kernel options for systemd | The same line, for example `options systemd.unit=multi-user.target` | the same |
| Repair from outside | Card in another computer, or "Shell" in the boot menu and the USB console; edit `/etc/selinux/config` on the root | the root |
| Another kernel image | Write the image before the last one to `recovery_a` from Android ([device testing](https://github.com/cyjin-yl/tb371fc-index/blob/main/docs/device-testing.md)) | kernel, modules, boot menu |

A frozen kernel is a different case: the watchdog restarts the tablet after 30 s, and that counts as a start that failed.

## Measured on the tablet

First start with `sel1` (2026-12-25), permissive:

- Fedora labelled the whole root again (2 min 33 s, black text screen) because of `/.autorelabel`, and restarted by itself. The boot menu's stored default was Android, so nobody saw Fedora come back. The drop-in `50-tb371fc-relabel.conf` now asks the boot menu for Fedora once, before that restart.
- After it: no failed unit, modules and firmware in RAM have the right labels, `boot-tries` is gone one minute after the start.
- Nine refusals, all from two programs, both peculiar to this tablet:

| Who | What | Why | Now |
|---|---|---|---|
| `iio-sensor-proxy` | read `passwd`, send to the journal, pass a directory it does not own | It is the version for the sensor hub: it opens more than the policy for the usual one knows | allowed in `tb371fc.cil`; no refusal after a restart of the service |
| `alsactl`, started by udev | its lock files in `/run/lock`, and the directory itself, had LVM's type | We have no systemd in the initramfs. LVM's service was the first to need `/run/lock` and made it, with its own label | `boot/init` makes the directory, as an initrd of Fedora does (image `sel2`); no rule needed |
| `systemd-oomd` | send to the journal | not peculiar to us: Fedora's policy lacks the rule | allowed in `tb371fc.cil` |

The last one was seen only in the journal. `check` used `ausearch -ts boot`, which goes by the time; the clock of this tablet is wrong until the RTC offset or the network sets it, so everything from the first seconds was missing. `check` reads the journal of the present boot now.

Then *enforcing* (2026-12-25), first with `setenforce 1`, later from the start with `sel1` and `sel2`:

- No failed unit, no refusal. Modules, firmware, network, containers (Podman, Docker), the fingerprint service, sensors and suspend work. A login, the desktop, the sound devices and both cameras (as listed by libcamera) work too. Not tried yet: a day of use.
- One refusal shows only when enforcing: `iio-sensor-proxy` asks for `dac_override` once `dac_read_search` is refused. *Permissive* cannot show such a second attempt. So use `setenforce 1` for a while, with a timer that runs `setenforce 0`, before `install.sh enforce`.
- The way back: with `2` in `boot-tries` the next start was *permissive* by itself, said so in the kernel log (`SELinux permissive for this boot (tries: 2)`), and the one after it was *enforcing* again.

## How it works

- **The kernel's command line is fixed,** because the boot menu runs on the same kernel as the system. So `options` of a root entry go to systemd through `SYSTEMD_PROC_CMDLINE`. libselinux does not read that. For `enforcing=0` and `selinux=0`, `boot/init` mounts a changed copy of `/etc/selinux/config` over the file. The copy is in RAM. It never switches SELinux on in a root that has it off.
- **The counter** is `tb371fc-linux/boot-tries` on the card. `boot/init` adds one, `tb-boot-ok.timer` deletes the file one minute after the start if the display manager runs. A root without that timer is not counted.
- **Modules and firmware in RAM.** The boot image lends them to the root as a tmpfs. The policy lets no program load a module from a file with a tmpfs label (looked up in Fedora's policy 45.34), so with *enforcing* no driver would load. `boot/init` therefore puts both trees on systemd's own list, `/run/systemd/relabel-extra.d`, and leaves them writable for that.
