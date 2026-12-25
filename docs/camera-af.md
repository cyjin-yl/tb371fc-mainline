# Rear camera autofocus (S5K4H7 + GT9772)

Pure-statistics contrast autofocus design and implementation for the Lenovo
TB371FC rear camera ([Issue #16](https://github.com/cyjin-yl/tb371fc-mainline/issues/16)).

## Current stack diagnosis (Fedora 45, `libcamera-0.7.2-6`)

Read-only inspection on the tablet confirmed that the kernel side is already
complete; only user-space `libcamera` software ISP support is missing:

| Layer | Observed state on TB371FC |
|---|---|
| Device tree | `camera@10` (`samsung,s5k4h7`) has `lens-focus` pointing to `camera-lens@c` (`giantec,gt9772`, patch `0072`) |
| VCM driver | `gt9772 21-000c` (`/dev/v4l-subdev26`, patches `0001-10` and `0071`) exposes `V4L2_CID_FOCUS_ABSOLUTE` (`min=0`, `max=1023`, `step=1`, `default=350`) |
| Media graph | `/dev/media0` has the immutable ancillary link `s5k4h7 21-0010` → `gt9772 21-000c` (`MEDIA_LNK_FL_ANCILLARY_LINK \| ENABLED \| IMMUTABLE`, `0x20000003`) |
| `libcamera` sensor discovery | `CameraSensorLegacy` already attaches `CameraLens` (`gt9772 21-000c: Control: Focus, Absolute (0x009a090a)`) |
| `libcamera` simple pipeline & IPA | `SimplePipeline` never queries `sensor_->focusLens()` or calls `setFocusPosition()`; `SwIspStats` holds only RGB sums and a 64-bin Y histogram; `ipa_soft_simple.so` ships only `BlackLevel`, `Awb`, `Ccm`, `Adjust`, and `Agc` (`cam -c 2 --list-controls` shows no `AfMode` / `LensPosition`) |

Because `lens-focus` and the media ancillary link are already in place, **no
kernel or DTS change is required**.

## Privacy boundary

Both implementations below obey a strict scalar-only boundary:

- Frame buffers are consumed solely in transient memory to accumulate scalar
  contrast gradients and luminance sums over the central 50% × 50% ROI and are
  never written to disk, encoded, displayed, or printed.
- Telemetry and logs emit only `focus_pos` and scalar numeric metrics
  (`sharpness_score` / `FocusFoM`, `mean_luma`, `samples`, `AfState`).

## Path A (recommended): native `libcamera` SoftISP autofocus

Following the rule in [handoff.md](handoff.md) (use standard Linux / GNOME
interfaces, avoid extra background daemons),
[`userspace/libcamera-tb371fc/`](../userspace/libcamera-tb371fc/README.md) adds
contrast autofocus directly into `libcamera 0.7.2` so GNOME Snapshot, PipeWire
(`pipewire-plugin-libcamera`), and `cam` gain autofocus transparently:

1. **Scalar focus statistics (`SwStatsCpu` / `SwIspStats`, patch 0001):**
   During existing Bayer row scanning (both `DebayerCpu` multi-threaded lines
   and `DebayerEGL` via `processFrame()`), accumulates three scalar totals in
   the centre 50% × 50% ROI from pixels already loaded for AWB/AGC:
   - `focusContrast`: sum of squared horizontal luma gradients (`dh²`) plus
     1-pixel green diagonal contrast (`dg²`), normalized to an 8-bit scale
     across 8/10/12-bit unpacked and CSI2-packed (`SGRBG10_CSI2P`) formats;
   - `focusLumaSum`: sum of centre-ROI luma values;
   - `focusSamples`: number of accumulated gradient samples.
2. **Lens control plumbing (`SimplePipeline` / `SoftwareIsp` / `soft.mojom`, patch 0002):**
   Forwards `sensor_->focusLens()->controls()` into `IPASoftSimple::init()` and
   `configure()`, and emits `setLensControls` events back to
   `SimpleCameraData::setLensControls()` → `focusLens->setFocusPosition()`.
   Fixed-focus sensors without an ancillary lens (such as the front `hi1339`)
   pass an empty `ControlInfoMap` and remain unaffected.
3. **Contrast AF algorithm (`ipa::soft::algorithms::Af`, patch 0003):**
   - Registers standard libcamera controls (`AfMode`, `AfTrigger`,
     `LensPosition`) only when a `CameraLens` is present, and reports
     `AfMode`, `AfState`, `LensPosition`, and `FocusFoM` metadata per frame.
   - Computes brightness-normalized sharpness
     `score = (focusContrast / focusSamples) / max(meanLuma, 8.0)²` so AGC
     exposure/gain changes mid-scan do not bias the focus curve.
   - Runs a full-range **coarse sweep** (`coarseStep=80`, 14 steps across
     `0..1023`) to find the global peak without getting trapped in secondary
     local extrema, followed by a **fine sweep** (`fineStep=16`) bracketing the
     coarse winner and **3-point parabolic sub-step refinement**.
   - **Settling:** `SwStatsCpu` samples every 4th frame (~133 ms at 30 fps),
     giving the GT9772 VCM (`16`-step / `1 ms` ramp) ample time to settle;
     jumps larger than `largeJumpThreshold` (default `256` DAC units) skip one
     additional stats cycle (~266 ms) before sampling.
   - **Flat / dark scene safety:** when `maxLuma < minLuma` (`6.0`),
     `maxScore < minScore` (`0.0005`), or relative peak prominence
     `(maxScore - minScore) / maxScore < flatContrastRatio` (`0.08`), reports
     `AfStateFailed` and parks safely at the VCM driver default (`350`) instead
     of hunting or slamming to endpoints.
   - **Continuous mode (`AfModeContinuous`, default):** monitors normalized
     contrast with hysteresis and re-triggers a scan only when relative change
     exceeds `retriggerDelta` (`0.25`) for `retriggerFrames` (`3`) consecutive
     stats cycles.

### Tuning file configuration

Add `- Af:` to `/etc/libcamera/ipa/simple/s5k4h7.yaml` on the tablet (all
parameters are optional and default to the values shown):

```yaml
  - Adjust:
  - Agc:
  - Af:
      coarseStep: 80
      fineStep: 16
      largeJumpThreshold: 256
      minLuma: 6.0
      minScore: 0.0005
      flatContrastRatio: 0.08
      retriggerDelta: 0.25
      retriggerFrames: 3
```

`uncalibrated.yaml` also enables `- Af:` by default; fixed-focus cameras remain
no-ops because `Af` activates only when `lens.present` is true.

## Path B: standalone on-demand calibration & selftest tool

[`tools/camera-af/camera_af.py`](../tools/camera-af/README.md) provides a
zero-dependency, on-demand CLI for pure-scalar VCM sweeps and one-shot focus
locks before or alongside the rebuilt `libcamera` RPM:

- Auto-discovers `/dev/v4l-subdev*` exposing `V4L2_CID_FOCUS_ABSOLUTE`
  (`gt9772`) and strictly clamps commands to hardware `[min, max]`.
- Supports `SGRBG10_CSI2P` (`pgAA`, exact `s5k4h7` packed format), unpacked
  `SGRBG10`, `UYVY`, 8-bit luma, and `--simulate` offline synthetic mode.
- Always restores the initial VCM position on errors, `SIGINT`/`SIGTERM`,
  sweeps, or flat/dark scenes.

## Offline verification (Crater CPU devbox)

All builds and tests were executed on a dedicated Crater CPU devbox against
upstream `libcamera v0.7.2` and synthetic optically-defocused `SGRBG10_CSI2P`
frames:

1. **`libcamera` C++ build & `meson test --suite ipa` (8/8 PASS):**
   - `soft_af` (patch 0004) tests real `SwStatsCpu` + `ipa::soft::algorithms::Af`:
     - Monotonic contrast decay under Gaussian defocus and 2× brightness
       invariance (`relErr = 0.027`).
     - Unimodal convergence across full range (`true=140 -> 137`, `420 -> 423`,
       `785 -> 775`, `975 -> 985`; error `0–10` DAC units out of `1023`,
       `26–28` stats cycles).
     - Mid-scan ~2× AGC brightness jump (`true=512 -> 512`, error `0`).
     - Bimodal local-extremum escape (false peak `220`, true peak `680 -> 680`,
       error `0`).
     - Flat wall and dark/covered lens scenes (`AfStateFailed`, parked at `350`).
     - Manual `LensPosition` clamping (`-5.0 -> 0`, `99.0 -> 1023`), `AfModeAuto`
       trigger/idle semantics, continuous re-trigger (`300 -> 760`), and
       fixed-focus no-op (`0` controls advertised).
   - Existing `ipa` suite (`fixedpoint`, `histogram`, `interpolator`,
     `quantized`, `pwl`, `ipa_module_test`, `ipa_interface_test`) all pass.
2. **Standalone CLI unit suite (`pytest tools/camera-af/test_camera_af.py`, 14/14 PASS):**
   - Covers unimodal accuracy across `[65, 240, 512, 790, 975]`, full
     synthetic `SGRBG10_CSI2P` pipeline, bimodal escape, flat/dark restoration,
     exposure jump invariance, VCM hardware bound clamping, error &
     `KeyboardInterrupt` restoration, multi-format scorer monotonicity, and
     zero-file / scalar-only output privacy checks.

## Next steps on hardware

1. Build and install the patched `libcamera` RPM on the tablet using
   [`userspace/libcamera-tb371fc/build.sh`](../userspace/libcamera-tb371fc/build.sh)
   and add `- Af:` to `/etc/libcamera/ipa/simple/s5k4h7.yaml`.
2. Confirm `cam -c 2 --list-controls` lists `AfMode`, `AfTrigger`, and
   `LensPosition` on the back camera (and not on the front camera).
3. Run a pure-scalar focus sweep against a static high-contrast target (e.g. a
   printed page or wall chart, without saving images):
   `python3 tools/camera-af/camera_af.py --sweep --video /dev/video2 --pixelformat pgAA`
   to verify real `gt9772` settling time and peak DAC range, then tune
   `coarseStep`/`fineStep` in `s5k4h7.yaml` if needed.
4. Upstream follow-up: `CameraSensorHelper` entries for `s5k4h7` and `hi1339`
   (noted in [debugging.md](debugging.md)) remain a separate upstream libcamera
   improvement; AF works independently of them.
