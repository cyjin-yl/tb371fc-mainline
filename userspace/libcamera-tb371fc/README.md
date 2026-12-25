# Autofocus for the simple software ISP (`libcamera`)

Patches for Fedora 45 `libcamera` (`0.7.2`) adding pure-statistics contrast
autofocus to `SimplePipeline` + `SoftwareIsp` + `ipa/simple`, so standard
Linux camera applications (GNOME Snapshot, PipeWire `pipewire-plugin-libcamera`,
`cam`) drive the TB371FC rear camera VCM (`gt9772`) without any extra daemon.

Background, tablet diagnosis, and standalone calibration tool:
[docs/camera-af.md](../../docs/camera-af.md).

| Path | What |
|---|---|
| `patches/0001-software_isp-compute-scalar-focus-contrast-statistic.patch` | Accumulates scalar focus contrast (`focusContrast`, `focusLumaSum`, `focusSamples`) in `SwStatsCpu` over the central 50% window with zero pixel retention |
| `patches/0002-pipeline-simple-wire-CameraLens-controls-through-Sof.patch` | Plumbs `CameraLens` (`V4L2_CID_FOCUS_ABSOLUTE`) from `SimplePipeline` through `SoftwareIsp` and `soft.mojom` to `IPASoftSimple` |
| `patches/0003-ipa-simple-add-pure-statistics-contrast-autofocus-al.patch` | Adds `ipa::soft::algorithms::Af` (brightness-normalized coarse-to-fine + parabolic fit, flat/dark scene parking, manual/auto/continuous modes; no-op on lens-less sensors) |
| `patches/0004-test-ipa-add-end-to-end-SwStatsCpu-and-simple-Af-uni.patch` | End-to-end C++ `meson test` (`soft_af`) against synthetic defocused `SGRBG10_CSI2P` frames |
| `build.sh` | Rebuilds Fedora 45 `libcamera` RPMs with the patch series |

## Install on the tablet

The kernel already wires `s5k4h7 21-0010` to `gt9772 21-000c` via
`lens-focus` (patch `0072`) and powers the VCM I/O supply (patch `0071`).

1. Build the patched `libcamera` RPMs on arm64:

```sh
mkdir -p ~/out
cd userspace/libcamera-tb371fc
podman run --rm --network=host -v "$PWD:/src:ro,z" -v ~/out:/out:z \
  registry.fedoraproject.org/fedora:45 bash /src/build.sh
sudo dnf5 install ~/out/libcamera-*.rpm
```

2. Enable `- Af:` in `/etc/libcamera/ipa/simple/s5k4h7.yaml` (your device-local
   tuning file generated on the tablet):

```yaml
  - Adjust:
  - Agc:
  - Af:
```

   Optional tuning overrides under `- Af:` (`coarseStep`, `fineStep`, `minLuma`,
   `minScore`, `flatContrastRatio`, `retriggerDelta`, `retriggerFrames`,
   `largeJumpThreshold`) are documented in [docs/camera-af.md](../../docs/camera-af.md).

3. Verify `AfMode`, `AfTrigger`, and `LensPosition` appear on the back camera
   (and remain absent on the fixed-focus front camera):

```sh
cam -c 2 --list-controls
```

A newer `libcamera` package from Fedora replaces these RPMs until rebuilt
(`LIBCAMERA=VERSION-RELEASE ./build.sh`) or until the patches land upstream.

## Licence

`LGPL-2.1-or-later`, matching `libcamera` (the unit test file in patch 0004 is
`GPL-2.0-or-later`, matching `test/ipa/`).
