#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
#
# On-demand, pure-statistics contrast autofocus and focus-curve tool for the
# Lenovo TB371FC rear camera (Samsung S5K4H7 + Giantec GT9772 VCM).
#
# Privacy invariant:
#   Image frames are processed strictly in transient memory to compute three
#   scalar numbers (sharpness_score, mean_luma, sample_count) and immediately
#   discarded. This tool has no option or code path to save, display, encode,
#   or print image pixels. Logs contain only focus_pos and scalar statistics.

from __future__ import annotations

import argparse
import ctypes
import dataclasses
import fcntl
import glob
import json
import math
import os
import signal
import subprocess
import sys
import time
from typing import Callable, List, Optional, Sequence, Tuple

# ---------------------------------------------------------------------------
# Pure-scalar sharpness evaluation (zero pixel retention)
# ---------------------------------------------------------------------------

LUMA_FLOOR = 8.0


@dataclasses.dataclass(frozen=True)
class SharpnessSample:
    """Pure scalar statistics extracted from a single frame."""

    focus_pos: int
    score: float
    mean_luma: float
    samples: int
    raw_contrast: float


def compute_sharpness_from_luma_plane(
    luma: Sequence[int] | bytes | bytearray | memoryview,
    width: int,
    height: int,
    stride: Optional[int] = None,
    roi_fraction: float = 0.5,
    step: int = 2,
) -> Tuple[float, float, int, float]:
    """Compute brightness-normalized Tenengrad + Laplacian contrast on a centre ROI.

    Returns (normalized_score, mean_luma, sample_count, raw_contrast_mean).
    Input pixels are read only in-place and never copied or persisted.
    """
    if width < 8 or height < 8:
        return 0.0, 0.0, 0, 0.0
    row_stride = width if stride is None else stride
    if row_stride < width or len(luma) < row_stride * height:
        raise ValueError("luma buffer smaller than width*height")

    step = max(1, int(step))
    frac = min(max(roi_fraction, 0.1), 1.0)
    margin_x = max(step, int(width * (1.0 - frac) * 0.5))
    margin_y = max(step, int(height * (1.0 - frac) * 0.5))
    x0, x1 = margin_x, width - margin_x
    y0, y1 = margin_y, height - margin_y
    if x1 - x0 < step * 2 or y1 - y0 < step * 2:
        return 0.0, 0.0, 0, 0.0

    contrast_sum = 0.0
    luma_sum = 0.0
    count = 0

    for y in range(y0, y1, step):
        row = y * row_stride
        row_up = (y - step) * row_stride
        row_dn = (y + step) * row_stride
        for x in range(x0, x1, step):
            c = luma[row + x]
            left = luma[row + x - step]
            right = luma[row + x + step]
            up = luma[row_up + x]
            dn = luma[row_dn + x]
            gx = right - left
            gy = dn - up
            # Modified Laplacian (|2c - left - right| + |2c - up - dn|) + gradient energy
            lap_x = abs(2 * c - left - right)
            lap_y = abs(2 * c - up - dn)
            contrast_sum += (gx * gx + gy * gy) * 0.25 + (lap_x * lap_x + lap_y * lap_y) * 0.125
            luma_sum += c
            count += 1

    if count == 0:
        return 0.0, 0.0, 0, 0.0

    mean_luma = luma_sum / count
    raw_contrast = contrast_sum / count
    denom = max(mean_luma, LUMA_FLOOR)
    normalized = raw_contrast / (denom * denom)
    return normalized, mean_luma, count, raw_contrast


def compute_sharpness_sgrbg10p(
    buf: bytes | bytearray | memoryview,
    width: int,
    height: int,
    stride: Optional[int] = None,
    roi_fraction: float = 0.5,
) -> Tuple[float, float, int, float]:
    """Compute scalar sharpness directly on CSI2-packed 10-bit Bayer (SGRBG10_CSI2P / pgAA).

    Matches SwStatsCpu::statsBGGR10PLine0: every 5 bytes carry 4 8-bit MSBs
    followed by 1 LSB byte. Uses only transient scalar accumulators.
    """
    if width < 16 or height < 16:
        return 0.0, 0.0, 0, 0.0
    width_bytes = (width * 5) // 4
    row_stride = width_bytes if stride is None else stride
    if row_stride < width_bytes or len(buf) < row_stride * height:
        raise ValueError("SGRBG10P buffer smaller than expected stride*height")

    frac = min(max(roi_fraction, 0.1), 1.0)
    y0 = max(0, int(height * (1.0 - frac) * 0.5)) & ~1
    y1 = min(height - 2, int(height * (1.0 + frac) * 0.5)) & ~1
    xb0 = (max(0, int(width_bytes * (1.0 - frac) * 0.5)) // 5) * 5
    xb1 = (min(width_bytes - 5, int(width_bytes * (1.0 + frac) * 0.5)) // 5) * 5
    if y1 <= y0 or xb1 <= xb0 + 5:
        return 0.0, 0.0, 0, 0.0

    mv = memoryview(buf)
    contrast_sum = 0.0
    luma_sum = 0.0
    count = 0

    for y in range(y0, y1, 4):
        r0 = y * row_stride
        r1 = (y + 1) * row_stride
        prev_y = -1
        for xb in range(xb0, xb1, 5):
            # SGRBG10P: row0=[G0, R, ...], row1=[B, G1, ...]
            g0 = mv[r0 + xb]
            r = mv[r0 + xb + 1]
            b = mv[r1 + xb]
            g1 = mv[r1 + xb + 1]
            dg = g0 - g1
            g = (g0 + g1) >> 1
            y8 = (77 * r + 150 * g + 29 * b) >> 8
            if prev_y >= 0:
                dh = y8 - prev_y
                contrast_sum += dh * dh + dg * dg
                luma_sum += y8
                count += 1
            prev_y = y8

    if count == 0:
        return 0.0, 0.0, 0, 0.0
    mean_luma = luma_sum / count
    raw_contrast = contrast_sum / count
    denom = max(mean_luma, LUMA_FLOOR)
    return raw_contrast / (denom * denom), mean_luma, count, raw_contrast


def compute_sharpness_sgrbg10_unpacked(
    buf: bytes | bytearray | memoryview,
    width: int,
    height: int,
    stride: Optional[int] = None,
    roi_fraction: float = 0.5,
) -> Tuple[float, float, int, float]:
    """Compute scalar sharpness directly on unpacked 10-bit Bayer (uint16 LE per pixel)."""
    if width < 16 or height < 16:
        return 0.0, 0.0, 0, 0.0
    row_stride = width * 2 if stride is None else stride
    if row_stride < width * 2 or len(buf) < row_stride * height:
        raise ValueError("SGRBG10 buffer smaller than expected stride*height")

    frac = min(max(roi_fraction, 0.1), 1.0)
    y0 = max(0, int(height * (1.0 - frac) * 0.5)) & ~1
    y1 = min(height - 2, int(height * (1.0 + frac) * 0.5)) & ~1
    x0 = max(0, int(width * (1.0 - frac) * 0.5)) & ~3
    x1 = min(width - 4, int(width * (1.0 + frac) * 0.5)) & ~3
    if y1 <= y0 or x1 <= x0 + 4:
        return 0.0, 0.0, 0, 0.0

    mv = memoryview(buf)
    contrast_sum = 0.0
    luma_sum = 0.0
    count = 0

    for y in range(y0, y1, 4):
        r0 = y * row_stride
        r1 = (y + 1) * row_stride
        prev_y = -1
        for x in range(x0, x1, 4):
            off0 = r0 + x * 2
            off1 = r1 + x * 2
            g0 = (mv[off0] | (mv[off0 + 1] << 8)) >> 2
            r = (mv[off0 + 2] | (mv[off0 + 3] << 8)) >> 2
            b = (mv[off1] | (mv[off1 + 1] << 8)) >> 2
            g1 = (mv[off1 + 2] | (mv[off1 + 3] << 8)) >> 2
            dg = g0 - g1
            g = (g0 + g1) >> 1
            y8 = (77 * r + 150 * g + 29 * b) >> 8
            if prev_y >= 0:
                dh = y8 - prev_y
                contrast_sum += dh * dh + dg * dg
                luma_sum += y8
                count += 1
            prev_y = y8

    if count == 0:
        return 0.0, 0.0, 0, 0.0
    mean_luma = luma_sum / count
    raw_contrast = contrast_sum / count
    denom = max(mean_luma, LUMA_FLOOR)
    return raw_contrast / (denom * denom), mean_luma, count, raw_contrast


def compute_sharpness_uyvy(
    buf: bytes | bytearray | memoryview,
    width: int,
    height: int,
    stride: Optional[int] = None,
    roi_fraction: float = 0.5,
) -> Tuple[float, float, int, float]:
    """Compute scalar sharpness on UYVY (Y samples at odd byte offsets) without retaining pixels."""
    row_stride = width * 2 if stride is None else stride
    if len(buf) < row_stride * height:
        raise ValueError("UYVY buffer smaller than expected stride*height")
    mv = memoryview(buf)
    # Extract Y channel strictly into a transient local bytearray, compute, and drop.
    y_plane = bytearray(width * height)
    for y in range(height):
        src_row = y * row_stride
        dst_row = y * width
        y_plane[dst_row : dst_row + width] = mv[src_row + 1 : src_row + width * 2 : 2]
    return compute_sharpness_from_luma_plane(
        y_plane, width, height, stride=width, roi_fraction=roi_fraction, step=2
    )


# ---------------------------------------------------------------------------
# Pure-statistics autofocus controller (coarse-to-fine + parabolic fit)
# ---------------------------------------------------------------------------


@dataclasses.dataclass
class AfConfig:
    min_pos: int = 0
    max_pos: int = 1023
    default_pos: int = 350
    coarse_step: int = 80
    fine_step: int = 16
    min_luma: float = 6.0
    min_score: float = 0.0005
    flat_contrast_ratio: float = 0.08
    retrigger_delta: float = 0.25
    retrigger_frames: int = 3
    settle_ms: float = 35.0
    large_jump_threshold: int = 256
    large_jump_settle_ms: float = 75.0


@dataclasses.dataclass
class AfResult:
    state: str  # "focused", "flat_scene", "dark_scene", "restored_on_error"
    best_pos: int
    best_score: float
    best_luma: float
    initial_pos: int
    steps_taken: int
    prominence: float
    trace: List[SharpnessSample]


class FocusBackend:
    """Abstract interface separating VCM + scalar frame metric from AF search logic."""

    def get_bounds(self) -> Tuple[int, int, int]:
        raise NotImplementedError

    def get_focus(self) -> int:
        raise NotImplementedError

    def set_focus(self, pos: int) -> int:
        raise NotImplementedError

    def sample_sharpness(self, focus_pos: int) -> SharpnessSample:
        raise NotImplementedError


def clamp_focus(pos: int, min_pos: int, max_pos: int) -> int:
    return max(min_pos, min(max_pos, int(pos)))


def build_grid(start: int, end: int, step: int) -> List[int]:
    step = max(1, int(step))
    if end < start:
        start, end = end, start
    pts = list(range(start, end, step))
    if not pts or pts[-1] != end:
        pts.append(end)
    return pts


def parabolic_refine(positions: Sequence[int], scores: Sequence[float], best_idx: int) -> int:
    if best_idx <= 0 or best_idx + 1 >= len(positions):
        return positions[best_idx]
    h_left = positions[best_idx] - positions[best_idx - 1]
    h_right = positions[best_idx + 1] - positions[best_idx]
    if h_left <= 0 or h_left != h_right:
        return positions[best_idx]
    s_l = scores[best_idx - 1]
    s_m = scores[best_idx]
    s_r = scores[best_idx + 1]
    denom = s_l - 2.0 * s_m + s_r
    if denom >= -1e-12:
        return positions[best_idx]
    offset = max(-0.5, min(0.5, 0.5 * (s_l - s_r) / denom))
    return int(round(positions[best_idx] + offset * h_left))


class AutofocusController:
    """Pure-statistics coarse-to-fine autofocus with safe error/flat restoration."""

    def __init__(
        self,
        backend: FocusBackend,
        config: Optional[AfConfig] = None,
        sleep_fn: Callable[[float], None] = time.sleep,
        log_fn: Optional[Callable[[SharpnessSample], None]] = None,
    ) -> None:
        self.backend = backend
        b_min, b_max, b_def = backend.get_bounds()
        self.cfg = config or AfConfig(min_pos=b_min, max_pos=b_max, default_pos=b_def)
        # Always intersect requested bounds with actual hardware limits.
        self.cfg.min_pos = max(b_min, self.cfg.min_pos)
        self.cfg.max_pos = min(b_max, self.cfg.max_pos)
        self.cfg.default_pos = clamp_focus(self.cfg.default_pos, self.cfg.min_pos, self.cfg.max_pos)
        self.sleep_fn = sleep_fn
        self.log_fn = log_fn
        self._current_pos = clamp_focus(backend.get_focus(), self.cfg.min_pos, self.cfg.max_pos)

    def _move_and_settle(self, target: int) -> int:
        clamped = clamp_focus(target, self.cfg.min_pos, self.cfg.max_pos)
        jump = abs(clamped - self._current_pos)
        actual = self.backend.set_focus(clamped)
        self._current_pos = actual
        delay_ms = (
            self.cfg.large_jump_settle_ms
            if jump > self.cfg.large_jump_threshold
            else self.cfg.settle_ms
        )
        if delay_ms > 0:
            self.sleep_fn(delay_ms / 1000.0)
        return actual

    def _measure_at(self, pos: int, trace: List[SharpnessSample]) -> SharpnessSample:
        actual = self._move_and_settle(pos)
        sample = self.backend.sample_sharpness(actual)
        trace.append(sample)
        if self.log_fn is not None:
            self.log_fn(sample)
        return sample

    def sweep(self, step: Optional[int] = None) -> List[SharpnessSample]:
        """Sweep across [min_pos, max_pos] recording only scalar focus statistics."""
        initial_pos = self._current_pos
        trace: List[SharpnessSample] = []
        grid = build_grid(self.cfg.min_pos, self.cfg.max_pos, step or self.cfg.coarse_step)
        try:
            for pos in grid:
                self._measure_at(pos, trace)
        finally:
            self._move_and_settle(initial_pos)
        return trace

    def run_oneshot(self, restore_on_flat: bool = True) -> AfResult:
        """Run a full coarse-to-fine focus lock; restores initial position on any error."""
        initial_pos = self._current_pos
        trace: List[SharpnessSample] = []

        try:
            # Stage 1: Global coarse sweep across full VCM range (escapes local extrema)
            coarse_grid = build_grid(self.cfg.min_pos, self.cfg.max_pos, self.cfg.coarse_step)
            coarse_samples = [self._measure_at(pos, trace) for pos in coarse_grid]

            scores = [s.score for s in coarse_samples]
            lumas = [s.mean_luma for s in coarse_samples]
            best_idx = max(range(len(scores)), key=lambda i: scores[i])
            max_score = scores[best_idx]
            min_score = min(scores)
            max_luma = max(lumas)
            prominence = (max_score - min_score) / max_score if max_score > 1e-12 else 0.0

            if max_luma < self.cfg.min_luma:
                park = initial_pos if restore_on_flat else self.cfg.default_pos
                park = self._move_and_settle(park)
                return AfResult(
                    state="dark_scene",
                    best_pos=park,
                    best_score=max_score,
                    best_luma=max_luma,
                    initial_pos=initial_pos,
                    steps_taken=len(trace),
                    prominence=prominence,
                    trace=trace,
                )

            if max_score < self.cfg.min_score or prominence < self.cfg.flat_contrast_ratio:
                park = initial_pos if restore_on_flat else self.cfg.default_pos
                park = self._move_and_settle(park)
                return AfResult(
                    state="flat_scene",
                    best_pos=park,
                    best_score=max_score,
                    best_luma=max_luma,
                    initial_pos=initial_pos,
                    steps_taken=len(trace),
                    prominence=prominence,
                    trace=trace,
                )

            # Stage 2: Fine sweep bracketing the global coarse winner
            best_coarse_pos = coarse_samples[best_idx].focus_pos
            fine_start = clamp_focus(
                best_coarse_pos - self.cfg.coarse_step, self.cfg.min_pos, self.cfg.max_pos
            )
            fine_end = clamp_focus(
                best_coarse_pos + self.cfg.coarse_step, self.cfg.min_pos, self.cfg.max_pos
            )
            fine_grid = build_grid(fine_start, fine_end, self.cfg.fine_step)
            fine_samples = [self._measure_at(pos, trace) for pos in fine_grid]

            fine_positions = [s.focus_pos for s in fine_samples]
            fine_scores = [s.score for s in fine_samples]
            fine_best_idx = max(range(len(fine_scores)), key=lambda i: fine_scores[i])
            refined_pos = clamp_focus(
                parabolic_refine(fine_positions, fine_scores, fine_best_idx),
                self.cfg.min_pos,
                self.cfg.max_pos,
            )

            # Move to refined peak and confirm scalar reading
            final_sample = self._measure_at(refined_pos, trace)
            if final_sample.score < fine_scores[fine_best_idx] * 0.92:
                # Parabolic estimate dipped on asymmetric PSF; fall back to best measured fine point
                final_sample = self._measure_at(fine_positions[fine_best_idx], trace)

            return AfResult(
                state="focused",
                best_pos=final_sample.focus_pos,
                best_score=final_sample.score,
                best_luma=final_sample.mean_luma,
                initial_pos=initial_pos,
                steps_taken=len(trace),
                prominence=prominence,
                trace=trace,
            )
        except BaseException:
            # Guarantee VCM position restoration on error or SIGINT/SIGTERM
            try:
                self._move_and_settle(initial_pos)
            except Exception:
                pass
            raise


# ---------------------------------------------------------------------------
# Synthetic optical defocus backend (offline verification & unit tests)
# ---------------------------------------------------------------------------


def make_synthetic_sgrbg10p_frame(
    width: int,
    height: int,
    blur_sigma: float,
    brightness_scale: float = 1.0,
    flat: bool = False,
    base_luma: float = 95.0,
) -> bytes:
    """Generate an in-memory synthetic SGRBG10_CSI2P frame for unit tests only."""
    # 1D separable pattern: high-contrast vertical/horizontal bars in centre ROI
    row_base = [base_luma] * width
    if not flat:
        x0, x1 = width // 5, (4 * width) // 5
        for x in range(x0, x1):
            row_base[x] = 190.0 if ((x // 8) % 2 == 0) else 35.0
        if blur_sigma > 0.25:
            radius = min(16, int(math.ceil(blur_sigma * 2.5)))
            kernel = [
                math.exp(-0.5 * (k * k) / (blur_sigma * blur_sigma))
                for k in range(-radius, radius + 1)
            ]
            ksum = sum(kernel)
            kernel = [v / ksum for v in kernel]
            blurred = [0.0] * width
            for x in range(width):
                acc = 0.0
                for idx, k in enumerate(range(-radius, radius + 1)):
                    sx = max(0, min(width - 1, x + k))
                    acc += row_base[sx] * kernel[idx]
                blurred[x] = acc
            row_base = blurred

    stride = (width * 5) // 4
    out = bytearray(stride * height)
    y0, y1 = height // 5, (4 * height) // 5
    scaled_row = [max(0, min(255, int(round(v * brightness_scale)))) for v in row_base]
    flat_val = max(0, min(255, int(round(base_luma * brightness_scale))))

    packed_active = bytearray(stride)
    packed_flat = bytearray(stride)
    for x in range(0, width, 4):
        b = (x // 4) * 5
        packed_active[b : b + 4] = bytes(scaled_row[x : x + 4])
        packed_flat[b : b + 4] = bytes((flat_val, flat_val, flat_val, flat_val))

    for y in range(height):
        off = y * stride
        if not flat and y0 <= y < y1:
            out[off : off + stride] = packed_active
        else:
            out[off : off + stride] = packed_flat
    return bytes(out)


class SyntheticFocusBackend(FocusBackend):
    """Offline synthetic optical defocus model for deterministic AF verification."""

    def __init__(
        self,
        true_focus: int = 580,
        min_pos: int = 0,
        max_pos: int = 1023,
        initial_pos: int = 350,
        sigma_scale: float = 45.0,
        secondary_peak: Optional[Tuple[int, float]] = None,
        flat_scene: bool = False,
        dark_scene: bool = False,
        brightness_fn: Optional[Callable[[int], float]] = None,
        fail_on_call: Optional[int] = None,
        use_pixel_pipeline: bool = False,
    ) -> None:
        self.true_focus = true_focus
        self.min_pos = min_pos
        self.max_pos = max_pos
        self.default_pos = initial_pos
        self.pos = clamp_focus(initial_pos, min_pos, max_pos)
        self.sigma_scale = sigma_scale
        self.secondary_peak = secondary_peak
        self.flat_scene = flat_scene
        self.dark_scene = dark_scene
        self.brightness_fn = brightness_fn or (lambda _call: 1.0)
        self.fail_on_call = fail_on_call
        self.use_pixel_pipeline = use_pixel_pipeline
        self.calls = 0
        self.history: List[int] = []

    def get_bounds(self) -> Tuple[int, int, int]:
        return self.min_pos, self.max_pos, self.default_pos

    def get_focus(self) -> int:
        return self.pos

    def set_focus(self, pos: int) -> int:
        self.pos = clamp_focus(pos, self.min_pos, self.max_pos)
        self.history.append(self.pos)
        return self.pos

    def sample_sharpness(self, focus_pos: int) -> SharpnessSample:
        self.calls += 1
        if self.fail_on_call is not None and self.calls == self.fail_on_call:
            raise RuntimeError("simulated sensor timeout")

        bscale = self.brightness_fn(self.calls)
        if self.use_pixel_pipeline:
            sigma = abs(focus_pos - self.true_focus) / self.sigma_scale
            base = 2.0 if self.dark_scene else 95.0
            frame = make_synthetic_sgrbg10p_frame(
                160, 120, sigma, brightness_scale=bscale, flat=(self.flat_scene or self.dark_scene), base_luma=base
            )
            score, mean_luma, count, raw_c = compute_sharpness_sgrbg10p(frame, 160, 120)
            del frame  # explicitly discard transient synthetic buffer
            return SharpnessSample(focus_pos, score, mean_luma, count, raw_c)

        mean_luma = (2.0 if self.dark_scene else 100.0) * bscale
        if self.dark_scene or self.flat_scene:
            score = 0.0001
        else:
            d = (focus_pos - self.true_focus) / self.sigma_scale
            score = 0.004 + 0.092 * math.exp(-0.5 * d * d)
            if self.secondary_peak is not None:
                p2, h2 = self.secondary_peak
                d2 = (focus_pos - p2) / self.sigma_scale
                score += h2 * math.exp(-0.5 * d2 * d2)
        raw_c = score * max(mean_luma, LUMA_FLOOR) ** 2
        return SharpnessSample(focus_pos, score, mean_luma, 4096, raw_c)


# ---------------------------------------------------------------------------
# Live V4L2 backend (Linux / TB371FC hardware; zero image retention)
# ---------------------------------------------------------------------------

V4L2_CID_FOCUS_ABSOLUTE = 0x009A090A

VIDIOC_G_CTRL = 0xC008561B
VIDIOC_S_CTRL = 0xC008561C
VIDIOC_QUERYCTRL = 0xC0445624


class _V4l2Control(ctypes.Structure):
    _fields_ = [("id", ctypes.c_uint32), ("value", ctypes.c_int32)]


class _V4l2QueryCtrl(ctypes.Structure):
    _fields_ = [
        ("id", ctypes.c_uint32),
        ("type", ctypes.c_uint32),
        ("name", ctypes.c_char * 32),
        ("minimum", ctypes.c_int32),
        ("maximum", ctypes.c_int32),
        ("step", ctypes.c_int32),
        ("default_value", ctypes.c_int32),
        ("flags", ctypes.c_uint32),
        ("reserved", ctypes.c_uint32 * 2),
    ]


def discover_vcm_subdev(name_hint: str = "gt9772") -> Optional[str]:
    """Find a /dev/v4l-subdev* exposing V4L2_CID_FOCUS_ABSOLUTE (preferring name_hint)."""
    fallback = None
    for path in sorted(glob.glob("/dev/v4l-subdev*")):
        sys_name_path = f"/sys/class/video4linux/{os.path.basename(path)}/name"
        dev_name = ""
        try:
            with open(sys_name_path, "r", encoding="utf-8") as fh:
                dev_name = fh.read().strip()
        except OSError:
            pass
        try:
            fd = os.open(path, os.O_RDWR)
        except OSError:
            continue
        try:
            qc = _V4l2QueryCtrl(id=V4L2_CID_FOCUS_ABSOLUTE)
            fcntl.ioctl(fd, VIDIOC_QUERYCTRL, qc)
            if name_hint and name_hint.lower() in dev_name.lower():
                return path
            if fallback is None:
                fallback = path
        except OSError:
            pass
        finally:
            os.close(fd)
    return fallback


class V4l2FocusBackend(FocusBackend):
    """Controls V4L2_CID_FOCUS_ABSOLUTE and computes scalar sharpness from transient raw frames."""

    def __init__(
        self,
        vcm_device: str,
        video_device: str,
        width: int = 3264,
        height: int = 2448,
        pixel_format: str = "pgAA",
        skip_frames: int = 2,
    ) -> None:
        self.vcm_device = vcm_device
        self.video_device = video_device
        self.width = width
        self.height = height
        self.pixel_format = pixel_format
        self.skip_frames = max(0, skip_frames)
        self._vcm_fd = os.open(vcm_device, os.O_RDWR)
        qc = _V4l2QueryCtrl(id=V4L2_CID_FOCUS_ABSOLUTE)
        fcntl.ioctl(self._vcm_fd, VIDIOC_QUERYCTRL, qc)
        self._min_pos = int(qc.minimum)
        self._max_pos = int(qc.maximum)
        self._default_pos = int(qc.default_value)

    def close(self) -> None:
        if getattr(self, "_vcm_fd", -1) >= 0:
            os.close(self._vcm_fd)
            self._vcm_fd = -1

    def __enter__(self) -> "V4l2FocusBackend":
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()

    def get_bounds(self) -> Tuple[int, int, int]:
        return self._min_pos, self._max_pos, self._default_pos

    def get_focus(self) -> int:
        ctrl = _V4l2Control(id=V4L2_CID_FOCUS_ABSOLUTE)
        fcntl.ioctl(self._vcm_fd, VIDIOC_G_CTRL, ctrl)
        return int(ctrl.value)

    def set_focus(self, pos: int) -> int:
        clamped = clamp_focus(pos, self._min_pos, self._max_pos)
        ctrl = _V4l2Control(id=V4L2_CID_FOCUS_ABSOLUTE, value=clamped)
        fcntl.ioctl(self._vcm_fd, VIDIOC_S_CTRL, ctrl)
        return clamped

    def sample_sharpness(self, focus_pos: int) -> SharpnessSample:
        """Read one transient raw frame via v4l2-ctl stdout pipe in memory and discard immediately."""
        cmd = [
            "v4l2-ctl",
            "-d",
            self.video_device,
            f"--set-fmt-video=width={self.width},height={self.height},pixelformat={self.pixel_format}",
            "--stream-mmap=3",
            f"--stream-skip={self.skip_frames}",
            "--stream-count=1",
            "--stream-to=-",
        ]
        proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False, timeout=10)
        if proc.returncode != 0 or not proc.stdout:
            raise RuntimeError(
                f"v4l2-ctl frame read failed (rc={proc.returncode}): {proc.stderr.decode(errors=replace).strip()}"
            )
        raw = proc.stdout
        try:
            fmt = self.pixel_format.upper()
            if fmt in ("PGAA", "SGRBG10P", "BA10P"):
                score, luma, count, raw_c = compute_sharpness_sgrbg10p(raw, self.width, self.height)
            elif fmt in ("BA10", "SGRBG10"):
                score, luma, count, raw_c = compute_sharpness_sgrbg10_unpacked(raw, self.width, self.height)
            elif fmt == "UYVY":
                score, luma, count, raw_c = compute_sharpness_uyvy(raw, self.width, self.height)
            else:
                score, luma, count, raw_c = compute_sharpness_from_luma_plane(raw, self.width, self.height)
        finally:
            # Never retain or expose pixel buffer beyond scalar computation
            del raw
        return SharpnessSample(focus_pos, score, luma, count, raw_c)


# ---------------------------------------------------------------------------
# CLI entrypoint (prints ONLY numeric focus_pos & scalar statistics)
# ---------------------------------------------------------------------------


def format_sample_line(sample: SharpnessSample) -> str:
    return (
        f"focus_pos={sample.focus_pos:4d} "
        f"sharpness_score={sample.score:.6f} "
        f"mean_luma={sample.mean_luma:6.2f} "
        f"samples={sample.samples}"
    )


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Pure-statistics contrast autofocus tool (never saves or displays images)."
    )
    mode = p.add_mutually_exclusive_group()
    mode.add_argument("--focus", action="store_true", help="Run one-shot coarse-to-fine focus lock (default)")
    mode.add_argument("--sweep", action="store_true", help="Sweep full range and print scalar curve, then restore")
    mode.add_argument("--list-vcm", action="store_true", help="Discover GT9772 VCM subdev and print bounds only")

    p.add_argument("--simulate", action="store_true", help="Run against built-in synthetic defocus model (no hardware)")
    p.add_argument("--true-focus", type=int, default=580, help="Simulated true focus DAC position (default: 580)")
    p.add_argument("--simulate-pixels", action="store_true", help="In --simulate mode, run full synthetic SGRBG10P scorer")
    p.add_argument("--vcm", default=None, help="VCM subdev path (default: auto-discover gt9772)")
    p.add_argument("--video", default="/dev/video2", help="V4L2 capture node for raw frames (default: /dev/video2)")
    p.add_argument("--width", type=int, default=3264, help="Capture width (default: 3264)")
    p.add_argument("--height", type=int, default=2448, help="Capture height (default: 2448)")
    p.add_argument("--pixelformat", default="pgAA", help="V4L2 FourCC (default: pgAA / SGRBG10P)")
    p.add_argument("--coarse-step", type=int, default=80, help="Coarse sweep DAC step (default: 80)")
    p.add_argument("--fine-step", type=int, default=16, help="Fine sweep DAC step (default: 16)")
    p.add_argument("--settle-ms", type=float, default=35.0, help="Lens settle delay in ms (default: 35)")
    p.add_argument("--json", action="store_true", dest="as_json", help="Emit summary as JSON (scalar numbers only)")
    return p.parse_args(argv)


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = parse_args(argv)

    if args.list_vcm:
        dev = args.vcm or discover_vcm_subdev("gt9772")
        if not dev:
            print("vcm_device=none", file=sys.stderr)
            return 1
        fd = os.open(dev, os.O_RDWR)
        try:
            qc = _V4l2QueryCtrl(id=V4L2_CID_FOCUS_ABSOLUTE)
            fcntl.ioctl(fd, VIDIOC_QUERYCTRL, qc)
            ctrl = _V4l2Control(id=V4L2_CID_FOCUS_ABSOLUTE)
            fcntl.ioctl(fd, VIDIOC_G_CTRL, ctrl)
            print(
                f"vcm_device={dev} min={qc.minimum} max={qc.maximum} "
                f"default={qc.default_value} current={ctrl.value}"
            )
            return 0
        finally:
            os.close(fd)

    # Convert SIGTERM into KeyboardInterrupt so finally-blocks restore VCM cleanly
    def _handle_term(_signum: int, _frame: object) -> None:
        raise KeyboardInterrupt("terminated")

    signal.signal(signal.SIGTERM, _handle_term)

    def _log(sample: SharpnessSample) -> None:
        if not args.as_json:
            print(format_sample_line(sample), flush=True)

    if args.simulate:
        backend: FocusBackend = SyntheticFocusBackend(
            true_focus=args.true_focus,
            use_pixel_pipeline=args.simulate_pixels,
        )
        cfg = AfConfig(
            coarse_step=args.coarse_step,
            fine_step=args.fine_step,
            settle_ms=0.0,
            large_jump_settle_ms=0.0,
        )
        ctrl = AutofocusController(backend, config=cfg, sleep_fn=lambda _s: None, log_fn=_log)
        return _run_controller(ctrl, args)

    vcm_dev = args.vcm or discover_vcm_subdev("gt9772")
    if not vcm_dev:
        print("error=no_vcm_subdev_found", file=sys.stderr)
        return 1

    with V4l2FocusBackend(
        vcm_device=vcm_dev,
        video_device=args.video,
        width=args.width,
        height=args.height,
        pixel_format=args.pixelformat,
    ) as live_backend:
        b_min, b_max, b_def = live_backend.get_bounds()
        cfg = AfConfig(
            min_pos=b_min,
            max_pos=b_max,
            default_pos=b_def,
            coarse_step=args.coarse_step,
            fine_step=args.fine_step,
            settle_ms=args.settle_ms,
        )
        ctrl = AutofocusController(live_backend, config=cfg, log_fn=_log)
        return _run_controller(ctrl, args)


def _run_controller(ctrl: AutofocusController, args: argparse.Namespace) -> int:
    if args.sweep:
        trace = ctrl.sweep()
        if args.as_json:
            print(
                json.dumps(
                    {
                        "mode": "sweep",
                        "samples": [dataclasses.asdict(s) for s in trace],
                    }
                )
            )
        return 0

    res = ctrl.run_oneshot()
    if args.as_json:
        print(
            json.dumps(
                {
                    "mode": "focus",
                    "state": res.state,
                    "best_pos": res.best_pos,
                    "best_score": round(res.best_score, 6),
                    "best_luma": round(res.best_luma, 3),
                    "initial_pos": res.initial_pos,
                    "steps_taken": res.steps_taken,
                    "prominence": round(res.prominence, 4),
                }
            )
        )
    else:
        print(
            f"result state={res.state} best_pos={res.best_pos} "
            f"best_score={res.best_score:.6f} steps={res.steps_taken} "
            f"prominence={res.prominence:.3f}"
        )
    return 0 if res.state == "focused" else 2


if __name__ == "__main__":
    raise SystemExit(main())
