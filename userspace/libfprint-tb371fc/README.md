# Fingerprint reader for the desktop

A driver for `libfprint`, so that `fprintd`, GNOME's settings and the login screen see the reader of the TB371FC as an ordinary one. What works and what is untested: [docs/fingerprint.md](../../docs/fingerprint.md#desktop).

| Path | What |
|---|---|
| `driver/tbfp.c` | The protocol of the secure program, plain C |
| `driver/tb371fc_fp.c` | The `libfprint` device |
| `libfprint-misc-device.patch` | Lets `libfprint` find a device in the misc subsystem |
| `fprintd-tb371fc.conf` | Addition to the unit of `fprintd`: access to the device, and the directory `/var/lib/tb371fc-fp` |
| `tools/tb371fc-fp-adopt.c` | Gives a user a finger that was enrolled without `fprintd` |
| `tools/tbfp-test.c` | The protocol without `libfprint` |
| `tests/run.sh` | Test against a simulated sensor, runs on any computer |

## Install

Needs kernel patches 0061 to 0064, 0076 and 0077, and `goodixfp.*` as described in the documentation. On the tablet:

```sh
mkdir -p ~/out
podman run --rm --network=host -v "$PWD:/src:z" -v ~/out:/out:z \
  registry.fedoraproject.org/fedora:45 bash /src/build.sh
sudo dnf5 install ~/out/libfprint-1*.rpm
sudo install -D -m 0644 fprintd-tb371fc.conf /usr/lib/systemd/system/fprintd.service.d/tb371fc.conf
sudo install -m 0755 ~/out/tb371fc-fp-adopt /usr/local/sbin/
sudo systemctl daemon-reload
fprintd-list "$USER"
```

A newer `libfprint` from Fedora replaces the package, and the reader is gone until it is built again (`LIBFPRINT=VERSION-RELEASE` for `build.sh`).

## Parameters of the matching algorithm

The stock library sends 800 KB of parameters at every start (command 1111). They come from the vendor's library, so they are not in this repository. The sensor starts, waits and enrols without them, but whether it recognises fingers as well is not known, so better have them. Record a start with the [trace tools](../../fingerprint/trace/) and cut the header of 0x60 bytes off:

```sh
mkdir rec store
sudo STORE=store REC=rec python3 ../../fingerprint/trace/real.py 1000,1001,1005,1109,1111
tail -c +97 rec/*-1111-in > goodixfp-params.bin
sudo install -m 0600 goodixfp-params.bin /usr/lib/firmware/lenovo/tb371fc/
```

`rec` holds a unique number of the sensor: do not publish it. Delete it afterwards.

## Licence

LGPL-2.1-or-later, like `libfprint`.
