# `tools/camera-af`: Pure-statistics autofocus & VCM calibration CLI

On-demand, non-intrusive CLI for characterizing the TB371FC rear camera VCM
(`gt9772`, `V4L2_CID_FOCUS_ABSOLUTE`) and verifying contrast-based autofocus
without installing a background daemon or ever saving/displaying an image.

For the native `libcamera` / GNOME Snapshot integration, see
[userspace/libcamera-tb371fc](../../userspace/libcamera-tb371fc/README.md) and
[docs/camera-af.md](../../docs/camera-af.md).

## Privacy invariant

Frames read by `camera_af.py` exist only transiently in RAM for scalar
gradient/Laplacian accumulation over the centre 50% ROI and are immediately
discarded. There is no code path to write, display, encode, or print pixels;
stdout reports only `focus_pos` and scalar statistics (`sharpness_score`,
`mean_luma`, `samples`).

## Usage

```sh
# Offline simulation (no hardware required)
python3 tools/camera-af/camera_af.py --simulate --simulate-pixels --true-focus 620

# Discover GT9772 VCM bounds on the tablet (read-only)
python3 tools/camera-af/camera_af.py --list-vcm

# Scalar-only focus sweep on the tablet (restores initial VCM position on exit)
python3 tools/camera-af/camera_af.py --sweep --video /dev/video2 --pixelformat pgAA

# One-shot coarse-to-fine focus lock on the tablet
python3 tools/camera-af/camera_af.py --focus --video /dev/video2 --pixelformat pgAA
```

Stop PipeWire / WirePlumber briefly if `/dev/video2` is held busy, or prefer
the native `libcamera` integration for normal desktop use.

## Unit tests

```sh
pytest -v tools/camera-af/test_camera_af.py
```

## Licence

`AGPL-3.0-only`.
