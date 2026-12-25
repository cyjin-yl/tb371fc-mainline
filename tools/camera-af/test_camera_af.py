# SPDX-License-Identifier: AGPL-3.0-only
"""Offline unit tests for pure-statistics contrast autofocus (camera_af.py)."""

from __future__ import annotations

import json
import re
import struct
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import camera_af as af


def _make_unpacked_sgrbg10(width: int, height: int, blur_sigma: float, scale: float = 1.0) -> bytes:
    """Convert synthetic 8-bit SGRBG10P test frame into 10-bit unpacked uint16 LE."""
    packed = af.make_synthetic_sgrbg10p_frame(width, height, blur_sigma, brightness_scale=scale)
    stride_p = (width * 5) // 4
    out = bytearray(width * height * 2)
    for y in range(height):
        for x in range(0, width, 4):
            b = y * stride_p + (x // 4) * 5
            for i in range(4):
                val10 = packed[b + i] << 2
                struct.pack_into("<H", out, (y * width + x + i) * 2, val10)
    return bytes(out)


def _make_uyvy_from_sgrbg10p(width: int, height: int, blur_sigma: float) -> bytes:
    packed = af.make_synthetic_sgrbg10p_frame(width, height, blur_sigma)
    stride_p = (width * 5) // 4
    out = bytearray(width * height * 2)
    for y in range(height):
        for x in range(0, width, 4):
            b = y * stride_p + (x // 4) * 5
            for i in range(4):
                dst = (y * width + x + i) * 2
                out[dst] = 128
                out[dst + 1] = packed[b + i]
    return bytes(out)


@pytest.mark.parametrize("true_focus", [65, 240, 512, 790, 975])
def test_unimodal_convergence_accuracy_and_steps(true_focus: int) -> None:
    backend = af.SyntheticFocusBackend(true_focus=true_focus, initial_pos=350)
    ctrl = af.AutofocusController(
        backend,
        config=af.AfConfig(settle_ms=0.0, large_jump_settle_ms=0.0),
        sleep_fn=lambda _s: None,
    )
    res = ctrl.run_oneshot()
    assert res.state == "focused"
    assert abs(res.best_pos - true_focus) <= 6
    assert res.steps_taken <= 30
    assert backend.get_focus() == res.best_pos


def test_unimodal_convergence_full_synthetic_sgrbg10p_pipeline() -> None:
    backend = af.SyntheticFocusBackend(true_focus=610, initial_pos=350, use_pixel_pipeline=True)
    ctrl = af.AutofocusController(
        backend,
        config=af.AfConfig(settle_ms=0.0, large_jump_settle_ms=0.0),
        sleep_fn=lambda _s: None,
    )
    res = ctrl.run_oneshot()
    assert res.state == "focused"
    assert abs(res.best_pos - 610) <= 10


def test_bimodal_local_extremum_escape() -> None:
    # Secondary false peak at 220 (60% of main peak), global optimum at 735
    backend = af.SyntheticFocusBackend(
        true_focus=735,
        initial_pos=180,
        secondary_peak=(220, 0.055),
    )
    ctrl = af.AutofocusController(
        backend,
        config=af.AfConfig(settle_ms=0.0, large_jump_settle_ms=0.0),
        sleep_fn=lambda _s: None,
    )
    res = ctrl.run_oneshot()
    assert res.state == "focused"
    assert abs(res.best_pos - 735) <= 6


def test_low_contrast_flat_scene_restores_initial_position() -> None:
    backend = af.SyntheticFocusBackend(true_focus=500, initial_pos=350, flat_scene=True)
    ctrl = af.AutofocusController(
        backend,
        config=af.AfConfig(settle_ms=0.0, large_jump_settle_ms=0.0),
        sleep_fn=lambda _s: None,
    )
    res = ctrl.run_oneshot(restore_on_flat=True)
    assert res.state == "flat_scene"
    assert res.best_pos == 350
    assert backend.get_focus() == 350


def test_dark_covered_lens_restores_initial_position() -> None:
    backend = af.SyntheticFocusBackend(true_focus=500, initial_pos=410, dark_scene=True)
    ctrl = af.AutofocusController(
        backend,
        config=af.AfConfig(settle_ms=0.0, large_jump_settle_ms=0.0),
        sleep_fn=lambda _s: None,
    )
    res = ctrl.run_oneshot(restore_on_flat=True)
    assert res.state == "dark_scene"
    assert res.best_pos == 410
    assert backend.get_focus() == 410


def test_exposure_gain_jump_invariance() -> None:
    # Brightness doubles mid-scan; normalized sharpness must remain invariant
    backend = af.SyntheticFocusBackend(
        true_focus=640,
        initial_pos=350,
        use_pixel_pipeline=True,
        brightness_fn=lambda call: 1.25 if call >= 7 else 0.65,
    )
    ctrl = af.AutofocusController(
        backend,
        config=af.AfConfig(settle_ms=0.0, large_jump_settle_ms=0.0),
        sleep_fn=lambda _s: None,
    )
    res = ctrl.run_oneshot()
    assert res.state == "focused"
    assert abs(res.best_pos - 640) <= 10


def test_vcm_boundary_clamping() -> None:
    backend = af.SyntheticFocusBackend(true_focus=900, min_pos=50, max_pos=950, initial_pos=350)
    # Request wider software bounds; controller must strictly intersect hardware limits
    cfg = af.AfConfig(min_pos=-100, max_pos=2000, default_pos=5000, settle_ms=0.0, large_jump_settle_ms=0.0)
    ctrl = af.AutofocusController(backend, config=cfg, sleep_fn=lambda _s: None)
    res = ctrl.run_oneshot()
    assert res.state == "focused"
    assert all(50 <= p <= 950 for p in backend.history)
    assert abs(res.best_pos - 900) <= 6


def test_error_and_interrupt_restore_initial_focus() -> None:
    backend = af.SyntheticFocusBackend(true_focus=700, initial_pos=333, fail_on_call=5)
    ctrl = af.AutofocusController(
        backend,
        config=af.AfConfig(settle_ms=0.0, large_jump_settle_ms=0.0),
        sleep_fn=lambda _s: None,
    )
    with pytest.raises(RuntimeError, match="simulated sensor timeout"):
        ctrl.run_oneshot()
    assert backend.get_focus() == 333

    # Also verify KeyboardInterrupt restores initial focus
    class InterruptBackend(af.SyntheticFocusBackend):
        def sample_sharpness(self, focus_pos: int) -> af.SharpnessSample:
            self.calls += 1
            if self.calls == 3:
                raise KeyboardInterrupt("user cancelled")
            return super().sample_sharpness(focus_pos)

    ib = InterruptBackend(true_focus=700, initial_pos=444)
    ctrl2 = af.AutofocusController(
        ib,
        config=af.AfConfig(settle_ms=0.0, large_jump_settle_ms=0.0),
        sleep_fn=lambda _s: None,
    )
    with pytest.raises(KeyboardInterrupt):
        ctrl2.run_oneshot()
    assert ib.get_focus() == 444


def test_pixel_scorers_monotonic_under_defocus() -> None:
    w, h = 160, 120
    sigmas = [0.0, 1.5, 3.5, 7.0]

    p_scores = [af.compute_sharpness_sgrbg10p(af.make_synthetic_sgrbg10p_frame(w, h, s), w, h)[0] for s in sigmas]
    u_scores = [af.compute_sharpness_sgrbg10_unpacked(_make_unpacked_sgrbg10(w, h, s), w, h)[0] for s in sigmas]
    y_scores = [af.compute_sharpness_uyvy(_make_uyvy_from_sgrbg10p(w, h, s), w, h)[0] for s in sigmas]

    for series in (p_scores, u_scores, y_scores):
        assert series[0] > series[1] > series[2] > series[3] > 0.0


def test_cli_privacy_invariant_no_files_and_scalar_only_output(tmp_path: Path, monkeypatch, capsys) -> None:
    monkeypatch.chdir(tmp_path)
    rc = af.main(["--simulate", "--simulate-pixels", "--true-focus", "620", "--json"])
    assert rc == 0
    # Zero files created on disk
    assert list(tmp_path.iterdir()) == []
    payload = json.loads(capsys.readouterr().out)
    assert set(payload.keys()) == {
        "mode",
        "state",
        "best_pos",
        "best_score",
        "best_luma",
        "initial_pos",
        "steps_taken",
        "prominence",
    }
    assert payload["state"] == "focused"
    assert abs(payload["best_pos"] - 620) <= 10

    # Plain-text telemetry mode emits only scalar key=value lines
    rc2 = af.main(["--simulate", "--true-focus", "480"])
    assert rc2 == 0
    lines = capsys.readouterr().out.strip().splitlines()
    assert len(lines) >= 15
    for line in lines[:-1]:
        assert re.match(
            r"^focus_pos=\s*\d+ sharpness_score=\d+\.\d+ mean_luma=\s*\d+\.\d+ samples=\d+$",
            line,
        )
    assert lines[-1].startswith("result state=focused ")
