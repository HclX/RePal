"""Unified deterministic QC engine and deterministic MGO repair pipeline.

Covers all Track-B HD asset categories: `mgo`, `f`, `abc`, `fire`, `fbp`, and `maps_hd`.

Enforces the original 4 sprite checks (silhouette IoU, RGB Bhattacharyya
similarity, chroma fringe leak, border-box leak) PLUS 6 new hard gates:
  1. `a0_bright_pct` (`a == 0` pixels with `luma > 180` <= 0.5%, target 0.0%)
  2. Static-pixel temporal L1 flicker across 1x-unchanged pixels (`static_l1_mean`, `static_l1_max`)
  3. Cross-frame normalized scale ratio (`scale_ratio_max`) & foot-baseline jitter (`baseline_jitter_px`)
  4. JSON metadata parity (`hdTrackB`, `shadowStripped` accuracy, `maskOnly`, occluder page <= 2048x2048)
  5. Map seam-line gradient discontinuity (`audit_map_seams`)
  6. Map cutscene/camera-pan envelope coverage (`audit_map_camera_bounds`)
"""

from __future__ import annotations

import argparse
from collections import Counter, deque
import json
import math
import os
from pathlib import Path
import sys
import tempfile
from typing import Any, Sequence

import numpy as np
from PIL import Image
from scipy.ndimage import distance_transform_edt
import yaml

from .align import is_rigid_vertical_bob_pair, lock_static_pixels
from .matting import despill_chroma_fringe, voronoi_alpha_bleed
from .metadata import detect_shadow_stripped, update_atlas_metadata
from .packing import (
    detect_atlas_scale,
    extract_logical_frame,
    get_frame_rect,
    write_logical_frame_to_atlas,
)

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ASSETS_ROOT = REPO_ROOT / "site" / "assets"


def _default_assets(assets_root: Path | str | None) -> Path:
    return Path(assets_root) if assets_root is not None else DEFAULT_ASSETS_ROOT


def compute_a0_bright_pct(im: Image.Image | np.ndarray, bleed_radius: int = 2) -> float:
    """Percentage of far transparent (`a == 0`, beyond `bleed_radius` of visible pixels) with bright stale RGB (`luma > 180`).

    Excludes the intentional Voronoi alpha-bleed ring within Euclidean distance
    `<= bleed_radius` of any visible (`a > 0`) pixel so clean bright/white-robe
    sprites bled with `voronoi_alpha_bleed(radius=2)` score 0.0%.
    """
    arr = np.array(im.convert("RGBA"), dtype=np.uint8) if isinstance(im, Image.Image) else np.asarray(im, dtype=np.uint8)
    a0 = arr[:, :, 3] == 0
    a0_tot = int(a0.sum())
    if a0_tot == 0:
        return 0.0

    if bleed_radius > 0 and (~a0).any():
        dist = distance_transform_edt(a0)
        far_a0 = a0 & (dist > float(bleed_radius))
    else:
        far_a0 = a0

    far_tot = int(far_a0.sum())
    if far_tot == 0:
        return 0.0

    luma = (
        0.299 * arr[:, :, 0].astype(np.float32)
        + 0.587 * arr[:, :, 1].astype(np.float32)
        + 0.114 * arr[:, :, 2].astype(np.float32)
    )
    a0_bright = int((far_a0 & (luma > 180.0)).sum())
    return (a0_bright * 100.0) / float(far_tot)


_EVENTS_SPRITE_FRAMES_CACHE: dict[Path, dict[int, int]] = {}


def _lookup_mgo_sprite_frames(asset_id: int, assets_root: Path) -> int | None:
    """Look up `EventObject.sprite_frames` for an MGO sprite from `data/events.yaml` (cached per `assets_root`)."""
    ev_path = (assets_root / "data" / "events.yaml").resolve()
    if not ev_path.is_file():
        return None
    table = _EVENTS_SPRITE_FRAMES_CACHE.get(ev_path)
    if table is None:
        raw = yaml.safe_load(ev_path.read_text(encoding="utf-8"))
        events = raw.get("events", raw) if isinstance(raw, dict) else raw
        per_mid: dict[int, list[int]] = {}
        for ev in events or []:
            if not isinstance(ev, dict):
                continue
            mid = int(ev.get("sprite_id") or 0)
            if mid > 0:
                per_mid.setdefault(mid, []).append(int(ev.get("sprite_frames") or 0))
        table = {}
        for mid, vals in per_mid.items():
            pos = [v for v in vals if v > 0]
            if pos:
                cnt = Counter(pos)
                table[mid] = max(cnt.items(), key=lambda kv: (kv[1], kv[0]))[0]
            else:
                table[mid] = 0
        _EVENTS_SPRITE_FRAMES_CACHE[ev_path] = table
    return table.get(int(asset_id))


def infer_mgo_frame_groups(
    logical_1x: Sequence[np.ndarray | None],
    *,
    category: str = "mgo",
    sprite_frames: int | None = None,
) -> list[list[int]]:
    """Partition sprite frame indices into same-direction temporal groups.

    Prevents cross-direction boundaries (e.g., 4-dir standing NPCs `4f`, `8f` 4x2,
    `12f` 4x3, `16f` 4x4) from being compared in `static_l1` or locked together,
    while keeping non-directional animated props comparing consecutive frames.
    """
    n = len(logical_1x)
    if n == 0:
        return []
    if category != "mgo" or n < 2:
        return [list(range(n))]

    if sprite_frames is not None:
        sf = int(sprite_frames)
        if sf <= 0:
            return [list(range(n))]
        if n >= 4 * sf:
            groups = [list(range(d * sf, (d + 1) * sf)) for d in range(4)]
            if n > 4 * sf:
                groups.append(list(range(4 * sf, n)))
            return groups

    def _pair_overlap(i: int, j: int) -> float | None:
        a, b = logical_1x[i], logical_1x[j]
        if a is None or b is None or a.size == 0 or b.size == 0 or a.shape != b.shape:
            return None
        oa = ~_is_1x_shadow_mask(a)
        ob = ~_is_1x_shadow_mask(b)
        mf = min(int(oa.sum()), int(ob.sum()))
        if mf < 16:
            return 0.0
        d1 = np.abs(a[:, :, :3].astype(np.int16) - b[:, :, :3].astype(np.int16)).max(axis=2)
        return float((oa & ob & (d1 <= 12)).sum()) / float(mf)

    # Canonical 4x3 walking character sheet (12 frames)
    if n == 12:
        return [list(range(d * 3, (d + 1) * 3)) for d in range(4)]

    # 8f (4x2) or 16f (4x4): split into 4 directions when cross-dir boundaries drop sharply
    if n in (8, 16):
        gsize = n // 4
        intra_ovs: list[float] = []
        cross_ovs: list[float] = []
        for i in range(n - 1):
            ov = _pair_overlap(i, i + 1)
            ov_val = 0.0 if ov is None else ov
            if (i + 1) % gsize == 0:
                cross_ovs.append(ov_val)
            else:
                intra_ovs.append(ov_val)
        intra_mean = (sum(intra_ovs) / len(intra_ovs)) if intra_ovs else 0.0
        cross_mean = (sum(cross_ovs) / len(cross_ovs)) if cross_ovs else 0.0
        if cross_mean < 0.35 or intra_mean >= cross_mean + 0.10:
            return [list(range(d * gsize, (d + 1) * gsize)) for d in range(4)]

    # 4f standing 4-dir NPC vs 4f animated prop when `events.yaml` isn't available:
    # 4-dir standing NPCs have low inter-frame 1x overlap (<0.45) & tall character aspect
    # (or per-direction shape differences), whereas animated static-body props have high overlap.
    if n == 4:
        adj_ovs: list[float] = []
        any_diff_shape = False
        aspects: list[float] = []
        for idx in range(4):
            im = logical_1x[idx]
            if im is not None and im.size > 0 and im.shape[1] > 0:
                aspects.append(im.shape[0] / float(im.shape[1]))
        for i in range(3):
            ov = _pair_overlap(i, i + 1)
            if ov is None:
                any_diff_shape = True
                adj_ovs.append(0.0)
            else:
                adj_ovs.append(ov)
        mean_adj = sum(adj_ovs) / float(len(adj_ovs))
        med_aspect = float(np.median(aspects)) if aspects else 1.0
        if mean_adj < 0.45 and (any_diff_shape or med_aspect >= 1.35):
            return [[0], [1], [2], [3]]

    return [list(range(n))]


def _is_1x_shadow_mask(arr1: np.ndarray) -> np.ndarray:
    """Boolean mask of non-foreground pixels (transparent OR 1995 DOS ground shadow)."""
    h = arr1.shape[0]
    r = arr1[:, :, 0].astype(np.int16)
    g = arr1[:, :, 1].astype(np.int16)
    b = arr1[:, :, 2].astype(np.int16)
    a = arr1[:, :, 3]
    ys = np.arange(h)[:, None]
    mx = np.maximum(np.maximum(r, g), b)
    sh = (a < 128) | ((ys >= int(h * 0.65)) & (mx < 28)) | (
        (ys >= int(h * 0.60)) & (g >= r + 3) & (g >= b + 2) & (mx < 52)
    )
    return sh


def _bhattacharyya_64(rgb1: np.ndarray, rgb4: np.ndarray) -> float:
    """64-bin RGB Bhattacharyya coefficient in [0, 1]."""
    if rgb1.shape[0] == 0 or rgb4.shape[0] == 0:
        return 0.0
    idx1 = ((rgb1[:, 0].astype(np.int32) >> 6) << 4) | ((rgb1[:, 1].astype(np.int32) >> 6) << 2) | (rgb1[:, 2].astype(np.int32) >> 6)
    idx4 = ((rgb4[:, 0].astype(np.int32) >> 6) << 4) | ((rgb4[:, 1].astype(np.int32) >> 6) << 2) | (rgb4[:, 2].astype(np.int32) >> 6)
    h1 = np.bincount(idx1, minlength=64).astype(np.float64) / float(rgb1.shape[0])
    h4 = np.bincount(idx4, minlength=64).astype(np.float64) / float(rgb4.shape[0])
    return float(np.sqrt(h1 * h4).sum())


def audit_sprite_images(
    category: str,
    asset_id: int,
    im1: Image.Image,
    im4: Image.Image,
    meta: dict[str, Any],
    *,
    a0_bright_limit: float = 0.5,
    static_l1_warn: float = 15.0,
    static_l1_fail: float = 32.0,
    scale_ratio_warn: float = 1.25,
    scale_ratio_fail: float = 1.50,
    baseline_jitter_warn: int = 12,
    baseline_jitter_fail: int = 24,
    sprite_frames: int | None = None,
) -> dict[str, Any]:
    """Run full unified sprite QC directly on in-memory `(im1, im4, meta)`."""
    frames = meta.get("frames") or []
    scale = detect_atlas_scale(im4, meta)
    arr4_full = np.array(im4.convert("RGBA"), dtype=np.uint8)
    a0_bright_pct = compute_a0_bright_pct(arr4_full)
    a0_mask = arr4_full[:, :, 3] == 0
    a0_tot = int(a0_mask.sum())
    a0_nonzero_pct = (
        float((a0_mask & (arr4_full[:, :, :3].max(axis=2) > 0)).sum()) * 100.0 / float(a0_tot)
        if a0_tot > 0
        else 0.0
    )

    ious: list[float] = []
    color_sims: list[float] = []
    chroma_leaks: list[float] = []
    border_hits = 0
    empty_4x_frames = 0
    worst_frames: list[tuple[int, float, float]] = []

    norm_scales: list[float] = []
    foot_errors: list[int] = []
    logical_1x: list[np.ndarray | None] = []
    logical_4x: list[np.ndarray | None] = []

    for fi in range(len(frames)):
        fx, fy, fw, fh = get_frame_rect(meta, fi)
        if fw <= 0 or fh <= 0:
            logical_1x.append(None)
            logical_4x.append(None)
            continue

        f1_log = extract_logical_frame(im1, meta, fi, scale=1)
        f4_log = extract_logical_frame(im4, meta, fi, scale=scale)
        a1_log = np.array(f1_log, dtype=np.uint8)
        a4_log = np.array(f4_log, dtype=np.uint8)
        logical_1x.append(a1_log)
        logical_4x.append(a4_log)

        # Packed slot crops for direct frame IoU / color / border / chroma checks
        f1 = im1.crop((fx, fy, fx + fw, fy + fh)).convert("RGBA")
        f4 = im4.crop((fx * scale, fy * scale, (fx + fw) * scale, (fy + fh) * scale)).convert("RGBA")
        f4_ds = f4.resize((fw, fh), Image.Resampling.LANCZOS)

        arr1 = np.array(f1, dtype=np.uint8)
        arr4_ds = np.array(f4_ds, dtype=np.uint8)
        arr4 = np.array(f4, dtype=np.uint8)

        m1 = ~_is_1x_shadow_mask(arr1)
        m4 = arr4_ds[:, :, 3] >= 48
        fg1 = int(m1.sum())
        fg4 = int(m4.sum())

        # Full-res chroma leak check runs even when 1x frame has <8 fg pixels
        op4 = arr4[:, :, 3] >= 48
        opaque4 = int(op4.sum())
        if opaque4 > 0:
            r4 = arr4[:, :, 0].astype(np.int16)
            g4 = arr4[:, :, 1].astype(np.int16)
            b4 = arr4[:, :, 2].astype(np.int16)
            mag_bad = (((r4 + b4) // 2 - g4) > 65) & (r4 > 165) & (b4 > 165)
            grn_bad = ((g4 - np.maximum(r4, b4)) > 65) & (g4 > 165)
            chroma_bad = int((op4 & (mag_bad | grn_bad)).sum())
            chroma_leaks.append(chroma_bad / float(opaque4))
        elif fg1 >= 8:
            chroma_leaks.append(0.0)

        if fg1 < 8:
            continue
        if fg4 < 4:
            empty_4x_frames += 1
            ious.append(0.0)
            color_sims.append(0.0)
            worst_frames.append((fi, 0.0, 0.0))
            continue

        inter = int((m1 & m4).sum())
        union = int((m1 | m4).sum())
        iou = inter / float(max(1, union))
        ious.append(iou)

        bc = _bhattacharyya_64(arr1[m1, :3], arr4_ds[m4, :3])
        color_sims.append(bc)
        worst_frames.append((fi, iou, bc))

        w4, h4 = f4.size
        e1_top = float((arr1[0, :, 3] >= 128).mean())
        e1_bot = float((arr1[-1, :, 3] >= 128).mean())
        e1_left = float((arr1[:, 0, 3] >= 128).mean())
        e1_right = float((arr1[:, -1, 3] >= 128).mean())
        e4_top = float(op4[0, :].mean())
        e4_bot = float(op4[-1, :].mean())
        e4_left = float(op4[:, 0].mean())
        e4_right = float(op4[:, -1].mean())
        if (
            (e4_top > 0.55 and e1_top < 0.20)
            or (e4_bot > 0.55 and e1_bot < 0.20)
            or (e4_left > 0.55 and e1_left < 0.20)
            or (e4_right > 0.55 and e1_right < 0.20)
        ):
            border_hits += 1

        # Cross-frame scale ratio & foot-baseline residual (in logical coords so trim works!)
        m1_log = ~_is_1x_shadow_mask(a1_log)
        m4_log = a4_log[:, :, 3] >= 64
        y1s, x1s = np.where(m1_log)
        y4s, x4s = np.where(m4_log)
        if len(y1s) >= 8 and len(y4s) >= 16:
            w1_bb = int(x1s.max()) - int(x1s.min()) + 1
            h1_bb = int(y1s.max()) - int(y1s.min()) + 1
            w4_bb = int(x4s.max()) - int(x4s.min()) + 1
            h4_bb = int(y4s.max()) - int(y4s.min()) + 1
            if max(w1_bb, h1_bb) >= 6:
                if w1_bb > h1_bb * 1.4:
                    norm_scales.append(w4_bb / float(w1_bb * scale))
                else:
                    norm_scales.append(h4_bb / float(h1_bb * scale))
                bot1_px = int(y1s.max()) * scale + (scale - 1)
                bot4_px = int(y4s.max())
                foot_errors.append(bot4_px - bot1_px)

    # Gate 2: Static-pixel temporal L1 flicker across 1x-unchanged pixels
    # Only compare consecutive frames within the SAME directional group (never across
    # facing directions on 4-dir NPCs), and skip rigid 1-2px vertical bobbing (e.g. `mgo_196`).
    pair_l1s: list[float] = []
    pair_overlaps: list[float] = []
    frame_groups = infer_mgo_frame_groups(logical_1x, category=category, sprite_frames=sprite_frames)
    for grp in frame_groups:
        for k in range(len(grp) - 1):
            ia, ib = grp[k], grp[k + 1]
            c1a, c1b = logical_1x[ia], logical_1x[ib]
            c4a, c4b = logical_4x[ia], logical_4x[ib]
            if c1a is None or c1b is None or c4a is None or c4b is None:
                continue
            if c1a.shape != c1b.shape or c4a.shape != c4b.shape:
                continue
            if is_rigid_vertical_bob_pair(c1a, c1b, tol=12):
                continue
            op_a = ~_is_1x_shadow_mask(c1a)
            op_b = ~_is_1x_shadow_mask(c1b)
            min_fg = min(int(op_a.sum()), int(op_b.sum()))
            if min_fg < 16:
                continue
            diff1 = np.abs(c1a[:, :, :3].astype(np.int16) - c1b[:, :, :3].astype(np.int16)).max(axis=2)
            static_1x = op_a & op_b & (diff1 <= 12)
            st_cnt = int(static_1x.sum())
            overlap = st_cnt / float(min_fg)
            if st_cnt >= 16 and overlap >= 0.15:
                h1, w1 = static_1x.shape
                h4, w4 = c4a.shape[:2]
                if h4 % h1 == 0 and w4 % w1 == 0:
                    static_4x = np.repeat(np.repeat(static_1x, h4 // h1, axis=0), w4 // w1, axis=1)
                else:
                    static_4x = np.array(
                        Image.fromarray(static_1x.astype(np.uint8) * 255, "L").resize((w4, h4), Image.Resampling.NEAREST)
                    ) >= 128
                diff4 = np.abs(c4a[static_4x, :3].astype(np.float32) - c4b[static_4x, :3].astype(np.float32))
                pair_l1s.append(float(diff4.mean()))
                pair_overlaps.append(overlap)

    static_l1_mean = float(sum(pair_l1s) / len(pair_l1s)) if pair_l1s else 0.0
    static_l1_max = float(max(pair_l1s)) if pair_l1s else 0.0
    static_overlap_pct = (float(sum(pair_overlaps) / len(pair_overlaps)) * 100.0) if pair_overlaps else 0.0

    # Gate 3: Cross-frame scale ratio & foot baseline jitter
    if len(norm_scales) >= 2 and min(norm_scales) > 1e-6:
        scale_ratio_max = max(norm_scales) / min(norm_scales)
    else:
        scale_ratio_max = 1.0
    baseline_jitter_px = (max(foot_errors) - min(foot_errors)) if len(foot_errors) >= 2 else 0

    # Gate 4: Metadata parity
    hd_track_b = bool(meta.get("hdTrackB", False))
    meta_shadow = bool(meta.get("shadowStripped", False))
    shadow_info = detect_shadow_stripped(im1, im4, frames, trim=meta.get("trim")) if category == "mgo" else {
        "has_1x_shadow": False,
        "shadow_stripped": False,
        "shadow_px_1x": 0,
        "dark_kept_ratio": 0.0,
    }
    meta_issues: list[str] = []
    if not hd_track_b:
        meta_issues.append("missing_hdTrackB")
    if category == "mgo" and len(frames) >= 2 and shadow_info["has_1x_shadow"]:
        if shadow_info["shadow_stripped"] and not meta_shadow:
            meta_issues.append("shadowStripped_false_but_stripped")
        elif (not shadow_info["shadow_stripped"]) and meta_shadow and shadow_info["dark_kept_ratio"] > 0.55:
            meta_issues.append("shadowStripped_true_but_shadow_present")

    # Fallback full-atlas chroma leak check when no per-frame opaque pixels were recorded
    if not chroma_leaks:
        op4_full = arr4_full[:, :, 3] >= 48
        opaque_full = int(op4_full.sum())
        if opaque_full > 0:
            r4 = arr4_full[:, :, 0].astype(np.int16)
            g4 = arr4_full[:, :, 1].astype(np.int16)
            b4 = arr4_full[:, :, 2].astype(np.int16)
            mag_bad = (((r4 + b4) // 2 - g4) > 65) & (r4 > 165) & (b4 > 165)
            grn_bad = ((g4 - np.maximum(r4, b4)) > 65) & (g4 > 165)
            chroma_leaks.append(int((op4_full & (mag_bad | grn_bad)).sum()) / float(opaque_full))

    # Never shortcut to pass/100 when `ious` is empty: `a0_bright`, `chroma_leak`,
    # and `metadata_parity` gates MUST still be evaluated!
    if ious:
        mean_iou = sum(ious) / len(ious)
        min_iou = min(ious)
        mean_col = sum(color_sims) / len(color_sims)
        min_col = min(color_sims)
    else:
        mean_iou = 1.0
        min_iou = 1.0
        mean_col = 1.0
        min_col = 1.0
    max_leak = max(chroma_leaks) if chroma_leaks else 0.0

    reasons: list[str] = []
    if empty_4x_frames > 0:
        reasons.append(f"empty_frames:{empty_4x_frames}")
    if mean_iou < 0.42:
        reasons.append(f"low_iou:{mean_iou:.2f}")
    elif min_iou < 0.25:
        bad_f = min(worst_frames, key=lambda t: t[1])[0]
        reasons.append(f"frame_{bad_f+1}_shift_iou:{min_iou:.2f}")
    if mean_col < 0.68:
        reasons.append(f"color_mismatch:{mean_col:.2f}")
    elif min_col < 0.52:
        bad_f = min(worst_frames, key=lambda t: t[2])[0]
        reasons.append(f"frame_{bad_f+1}_color:{min_col:.2f}")
    if max_leak > 0.012:
        reasons.append(f"chroma_leak:{max_leak*100:.1f}%")
    if border_hits > 0:
        reasons.append(f"border_box:{border_hits}f")

    # New hard-gate reasons
    gate_a0 = a0_bright_pct <= a0_bright_limit
    if not gate_a0:
        reasons.append(f"a0_bright:{a0_bright_pct:.2f}%")

    gate_static = static_l1_mean <= static_l1_warn
    if static_l1_mean > static_l1_warn:
        reasons.append(f"static_flicker:{static_l1_mean:.1f}")

    gate_scale = scale_ratio_max <= scale_ratio_warn
    if scale_ratio_max > scale_ratio_warn:
        reasons.append(f"scale_bounce:{scale_ratio_max:.2f}x")

    grounded = category in ("mgo", "f", "abc")
    gate_baseline = (not grounded) or (baseline_jitter_px <= baseline_jitter_warn)
    if grounded and baseline_jitter_px > baseline_jitter_warn:
        reasons.append(f"baseline_jitter:{baseline_jitter_px}px")

    gate_meta = len(meta_issues) == 0
    for mi in meta_issues:
        reasons.append(f"meta:{mi}")

    iou_pts = min(1.0, mean_iou / 0.65) * 45.0
    col_pts = min(1.0, mean_col / 0.85) * 40.0
    clean_pts = max(0.0, 1.0 - max_leak / 0.03) * 15.0
    penalty = (
        border_hits * 8
        + empty_4x_frames * 20
        + (8 if a0_bright_pct > 5.0 else (3 if not gate_a0 else 0))
        + (8 if static_l1_mean > static_l1_fail else (3 if not gate_static else 0))
        + (10 if scale_ratio_max > scale_ratio_fail else (4 if not gate_scale else 0))
        + (6 if (grounded and baseline_jitter_px > baseline_jitter_fail) else (2 if not gate_baseline else 0))
        + (3 * len(meta_issues))
    )
    score = max(0, min(100, round(iou_pts + col_pts + clean_pts - penalty)))

    hard_fail = (
        empty_4x_frames > 0
        or mean_iou < 0.35
        or mean_col < 0.58
        or score < 58
        or scale_ratio_max > scale_ratio_fail
        or static_l1_mean > static_l1_fail
        or (grounded and baseline_jitter_px > baseline_jitter_fail)
    )
    if hard_fail:
        status = "fail"
    elif reasons or score < 76:
        status = "warn"
    else:
        status = "pass"

    return {
        "id": asset_id,
        "category": category,
        "n_frames": len(frames),
        "scale": scale,
        "status": status,
        "score": score,
        "mean_iou": round(mean_iou, 3),
        "min_iou": round(min_iou, 3),
        "mean_col": round(mean_col, 3),
        "max_leak": round(max_leak, 4),
        "border_hits": border_hits,
        "a0_bright_pct": round(a0_bright_pct, 3),
        "a0_nonzero_pct": round(a0_nonzero_pct, 3),
        "static_l1_mean": round(static_l1_mean, 3),
        "static_l1_max": round(static_l1_max, 3),
        "static_overlap_pct": round(static_overlap_pct, 1),
        "scale_ratio_max": round(scale_ratio_max, 3),
        "baseline_jitter_px": int(baseline_jitter_px),
        "hdTrackB": hd_track_b,
        "shadowStripped": meta_shadow,
        "shadow_detected": shadow_info,
        "meta_issues": meta_issues,
        "reasons": reasons,
        "gates": {
            "a0_bright": gate_a0,
            "static_flicker": gate_static,
            "scale_stability": gate_scale,
            "baseline_stability": gate_baseline,
            "metadata_parity": gate_meta,
        },
    }


def audit_sprite_atlas(
    category: str,
    asset_id: int,
    assets_root: Path | str | None = None,
) -> dict[str, Any]:
    """Audit a sprite atlas (`mgo`, `f`, `abc`, `fire`) on disk."""
    gfx = _default_assets(assets_root) / "graphics" / category
    stem = f"{category}_{asset_id:03d}"
    meta_p = gfx / f"{stem}.json"
    p1 = gfx / f"{stem}_1x.webp"
    p4 = gfx / f"{stem}_4x.webp"
    if not (meta_p.is_file() and p1.is_file() and p4.is_file()):
        return {
            "id": asset_id,
            "category": category,
            "status": "fail",
            "score": 0,
            "reasons": ["missing_files"],
        }
    meta = json.loads(meta_p.read_text(encoding="utf-8"))
    with Image.open(p1) as im1_f, Image.open(p4) as im4_f:
        im1 = im1_f.convert("RGBA")
        im4 = im4_f.convert("RGBA")
    aroot = _default_assets(assets_root)
    sf = _lookup_mgo_sprite_frames(asset_id, aroot) if category == "mgo" else None
    return audit_sprite_images(category, asset_id, im1, im4, meta, sprite_frames=sf)


def audit_mgo(mid: int, assets_root: Path | str | None = None) -> dict[str, Any]:
    return audit_sprite_atlas("mgo", mid, assets_root=assets_root)


def audit_fbp(fbp_id: int, assets_root: Path | str | None = None) -> dict[str, Any]:
    """Audit a full-screen 320x200 -> 1280x800 battle/cutscene FBP illustration."""
    gfx = _default_assets(assets_root) / "graphics" / "fbp"
    stem = f"fbp_{fbp_id:03d}"
    p1 = gfx / f"{stem}_1x.webp"
    p4 = gfx / f"{stem}_4x.webp"
    meta_p = gfx / f"{stem}.json"
    if not (p1.is_file() and p4.is_file()):
        return {"id": fbp_id, "category": "fbp", "status": "fail", "score": 0, "reasons": ["missing_files"]}

    with Image.open(p1) as i1, Image.open(p4) as i4:
        im1 = i1.convert("RGB")
        im4 = i4.convert("RGB")

    arr1 = np.array(im1, dtype=np.uint8)
    arr4_ds = np.array(im4.resize(im1.size, Image.Resampling.LANCZOS), dtype=np.uint8)
    mae = float(np.abs(arr4_ds.astype(np.float32) - arr1.astype(np.float32)).mean())
    col = _bhattacharyya_64(arr1.reshape(-1, 3), arr4_ds.reshape(-1, 3))
    meta = json.loads(meta_p.read_text(encoding="utf-8")) if meta_p.is_file() else {}
    hd_track_b = bool(meta.get("hdTrackB", False))

    reasons: list[str] = []
    if im4.size != (im1.width * 4, im1.height * 4):
        reasons.append(f"size_mismatch:{im4.width}x{im4.height}")
    if mae > 42.0:
        reasons.append(f"high_mae:{mae:.1f}")
    if col < 0.70:
        reasons.append(f"color_mismatch:{col:.2f}")
    if not hd_track_b:
        reasons.append("meta:missing_hdTrackB")

    score = max(0, min(100, round(col * 55.0 + max(0.0, 1.0 - mae / 60.0) * 45.0)))
    status = "fail" if (mae > 50.0 or col < 0.58) else ("warn" if reasons else "pass")
    return {
        "id": fbp_id,
        "category": "fbp",
        "status": status,
        "score": score,
        "size_4x": list(im4.size),
        "mae": round(mae, 2),
        "mean_col": round(col, 3),
        "hdTrackB": hd_track_b,
        "reasons": reasons,
    }


# ---------------------------------------------------------------------------
# Map Hard Gates: Metadata Parity, Seam-Line Gradient Discontinuity & Camera Envelope
# ---------------------------------------------------------------------------

def audit_map_metadata(
    map_id: int,
    assets_root: Path | str | None = None,
    *,
    map_dir: Path | None = None,
) -> dict[str, Any]:
    """Gate 4 (maps_hd): check `maskOnly`, room file presence, and occluder page <= 2048x2048."""
    mdir = Path(map_dir) if map_dir is not None else (_default_assets(assets_root) / "graphics" / "maps_hd" / f"map_{map_id:03d}")
    meta_p = mdir / "meta.json"
    if not meta_p.is_file():
        return {"map_id": map_id, "passed": False, "issues": ["missing_meta_json"]}

    meta = json.loads(meta_p.read_text(encoding="utf-8"))
    occ = meta.get("occluders") or {}
    issues: list[str] = []
    mask_only = bool(occ.get("maskOnly", False))
    if not mask_only:
        issues.append("occluders.maskOnly_not_true")

    pages = occ.get("pages")
    max_page_dim = 0
    if not isinstance(pages, list):
        issues.append("occluders.pages_missing")
    else:
        for pf in pages:
            pp = mdir / pf
            if not pp.is_file():
                issues.append(f"missing_occ_page:{pf}")
                continue
            with Image.open(pp) as im:
                md = max(im.width, im.height)
                max_page_dim = max(max_page_dim, md)
                if im.width > 2048 or im.height > 2048:
                    issues.append(f"occ_page_oversized:{pf}:{im.width}x{im.height}")

    for rm in meta.get("rooms") or []:
        rf = rm.get("file", "")
        if not (mdir / rf).is_file():
            issues.append(f"missing_room:{rf}")

    return {
        "map_id": map_id,
        "maskOnly": mask_only,
        "num_rooms": len(meta.get("rooms") or []),
        "num_occ_pages": len(pages) if isinstance(pages, list) else 0,
        "max_occ_page_dim": max_page_dim,
        "issues": issues,
        "passed": len(issues) == 0,
    }


def audit_map_seams(
    map_id: int,
    assets_root: Path | str | None = None,
    *,
    map_dir: Path | None = None,
    ratio_threshold: float = 3.0,
    excess_threshold: float = 10.0,
    min_shared_px: int = 32,
) -> dict[str, Any]:
    """Gate 5: Map seam-line gradient discontinuity across room chunk boundaries.

    Compares edge gradient directly across every shared vertical/horizontal chunk
    seam against the adjacent interior gradient baseline (2px inside each chunk).
    A boundary is flagged when BOTH `seam_ratio > ratio_threshold` AND
    `seam_excess > excess_threshold`.
    """
    mdir = Path(map_dir) if map_dir is not None else (_default_assets(assets_root) / "graphics" / "maps_hd" / f"map_{map_id:03d}")
    meta_p = mdir / "meta.json"
    if not meta_p.is_file():
        return {"map_id": map_id, "passed": False, "boundaries_checked": 0, "issues": ["missing_meta_json"]}

    meta = json.loads(meta_p.read_text(encoding="utf-8"))
    scale = max(1, int(meta.get("scale", 4)))
    rooms = meta.get("rooms") or []

    cache: dict[str, np.ndarray] = {}

    def _load(fname: str) -> np.ndarray | None:
        if fname not in cache:
            p = mdir / fname
            if not p.is_file():
                return None
            with Image.open(p) as im:
                cache[fname] = np.array(im.convert("RGBA"), dtype=np.uint8)
        return cache[fname]

    def _luma(rgb: np.ndarray) -> np.ndarray:
        return (
            0.299 * rgb[..., 0].astype(np.float32)
            + 0.587 * rgb[..., 1].astype(np.float32)
            + 0.114 * rgb[..., 2].astype(np.float32)
        )

    boundaries_checked = 0
    max_ratio = 0.0
    max_excess = 0.0
    worst_boundary: dict[str, Any] | None = None
    seam_warnings: list[dict[str, Any]] = []

    for i in range(len(rooms)):
        ra = rooms[i]
        ax0, ay0, aw, ah = int(ra["x"]), int(ra["y"]), int(ra["w"]), int(ra["h"])
        ax1, ay1 = ax0 + aw, ay0 + ah
        for j in range(len(rooms)):
            if i == j:
                continue
            rb = rooms[j]
            bx0, by0, bw, bh = int(rb["x"]), int(rb["y"]), int(rb["w"]), int(rb["h"])
            bx1, by1 = bx0 + bw, by0 + bh

            # Vertical shared boundary: A immediately left of B
            if ax1 == bx0:
                oy0, oy1 = max(ay0, by0), min(ay1, by1)
                if oy1 - oy0 > 0:
                    im_a = _load(ra["file"])
                    im_b = _load(rb["file"])
                    if im_a is None or im_b is None or im_a.shape[1] < 3 or im_b.shape[1] < 3:
                        continue
                    ya0, ya1 = (oy0 - ay0) * scale, (oy1 - ay0) * scale
                    yb0, yb1 = (oy0 - by0) * scale, (oy1 - by0) * scale
                    span = min(ya1 - ya0, yb1 - yb0, im_a.shape[0] - ya0, im_b.shape[0] - yb0)
                    if span < min_shared_px:
                        continue
                    sa = im_a[ya0:ya0 + span, -3:, :]
                    sb = im_b[yb0:yb0 + span, :3, :]
                    valid = (
                        (sa[:, -1, 3] >= 200) & (sa[:, -2, 3] >= 200)
                        & (sb[:, 0, 3] >= 200) & (sb[:, 1, 3] >= 200)
                        & (sa[:, -1, :3].max(axis=1) > 8) & (sb[:, 0, :3].max(axis=1) > 8)
                    )
                    if int(valid.sum()) < min_shared_px:
                        continue
                    la = _luma(sa[valid, :, :3])
                    lb = _luma(sb[valid, :, :3])
                    g_seam = float(np.abs(la[:, -1] - lb[:, 0]).mean())
                    g_int = float(0.5 * (np.abs(la[:, -2] - la[:, -1]).mean() + np.abs(lb[:, 0] - lb[:, 1]).mean()))
                    ratio = g_seam / max(1.0, g_int)
                    excess = g_seam - g_int
                    boundaries_checked += 1
                    rec = {
                        "axis": "vertical",
                        "rooms": [ra.get("name", ra["file"]), rb.get("name", rb["file"])],
                        "coord_1x": ax1,
                        "span_px": int(valid.sum()),
                        "g_seam": round(g_seam, 2),
                        "g_interior": round(g_int, 2),
                        "ratio": round(ratio, 2),
                        "excess": round(excess, 2),
                    }
                    if ratio > max_ratio:
                        max_ratio = ratio
                        worst_boundary = rec
                    if excess > max_excess:
                        max_excess = excess
                    if ratio > ratio_threshold and excess > excess_threshold:
                        seam_warnings.append(rec)

            # Horizontal shared boundary: A immediately above B
            if ay1 == by0:
                ox0, ox1 = max(ax0, bx0), min(ax1, bx1)
                if ox1 - ox0 > 0:
                    im_a = _load(ra["file"])
                    im_b = _load(rb["file"])
                    if im_a is None or im_b is None or im_a.shape[0] < 3 or im_b.shape[0] < 3:
                        continue
                    xa0, xa1 = (ox0 - ax0) * scale, (ox1 - ax0) * scale
                    xb0, xb1 = (ox0 - bx0) * scale, (ox1 - bx0) * scale
                    span = min(xa1 - xa0, xb1 - xb0, im_a.shape[1] - xa0, im_b.shape[1] - xb0)
                    if span < min_shared_px:
                        continue
                    sa = im_a[-3:, xa0:xa0 + span, :]
                    sb = im_b[:3, xb0:xb0 + span, :]
                    valid = (
                        (sa[-1, :, 3] >= 200) & (sa[-2, :, 3] >= 200)
                        & (sb[0, :, 3] >= 200) & (sb[1, :, 3] >= 200)
                        & (sa[-1, :, :3].max(axis=1) > 8) & (sb[0, :, :3].max(axis=1) > 8)
                    )
                    if int(valid.sum()) < min_shared_px:
                        continue
                    la = _luma(sa[:, valid, :3])
                    lb = _luma(sb[:, valid, :3])
                    g_seam = float(np.abs(la[-1, :] - lb[0, :]).mean())
                    g_int = float(0.5 * (np.abs(la[-2, :] - la[-1, :]).mean() + np.abs(lb[0, :] - lb[1, :]).mean()))
                    ratio = g_seam / max(1.0, g_int)
                    excess = g_seam - g_int
                    boundaries_checked += 1
                    rec = {
                        "axis": "horizontal",
                        "rooms": [ra.get("name", ra["file"]), rb.get("name", rb["file"])],
                        "coord_1x": ay1,
                        "span_px": int(valid.sum()),
                        "g_seam": round(g_seam, 2),
                        "g_interior": round(g_int, 2),
                        "ratio": round(ratio, 2),
                        "excess": round(excess, 2),
                    }
                    if ratio > max_ratio:
                        max_ratio = ratio
                        worst_boundary = rec
                    if excess > max_excess:
                        max_excess = excess
                    if ratio > ratio_threshold and excess > excess_threshold:
                        seam_warnings.append(rec)

    return {
        "map_id": map_id,
        "boundaries_checked": boundaries_checked,
        "max_seam_ratio": round(max_ratio, 2),
        "max_seam_excess": round(max_excess, 2),
        "worst_boundary": worst_boundary,
        "seam_warnings": seam_warnings,
        "passed": len(seam_warnings) == 0,
    }


def _s16(v: int) -> int:
    val = int(v) & 0xFFFF
    return val - 0x10000 if val >= 0x8000 else val


def _load_game_data(assets_root: Path) -> tuple[list[dict], list[dict], dict[str, list[dict]]]:
    data_dir = assets_root / "data"
    scenes_raw = yaml.safe_load((data_dir / "scenes.yaml").read_text(encoding="utf-8"))
    scenes = scenes_raw.get("scenes", scenes_raw) if isinstance(scenes_raw, dict) else scenes_raw
    events_raw = yaml.safe_load((data_dir / "events.yaml").read_text(encoding="utf-8"))
    events = events_raw.get("events", events_raw) if isinstance(events_raw, dict) else events_raw
    all_scripts: dict[str, list[dict]] = {}
    sdir = data_dir / "scripts"
    if sdir.is_dir():
        for p in sorted(sdir.glob("scripts_*.yaml")):
            d = yaml.safe_load(p.read_text(encoding="utf-8"))
            if isinstance(d, dict):
                all_scripts.update(d.get("scripts", d))
    return scenes or [], events or [], all_scripts


def _trace_scripts(seed_labels: Sequence[str], all_scripts: dict[str, list[dict]], max_hops: int = 4) -> set[str]:
    visited: set[str] = set()
    q = deque((lbl, 0) for lbl in seed_labels if lbl and lbl in all_scripts)
    while q:
        lbl, depth = q.popleft()
        if lbl in visited:
            continue
        visited.add(lbl)
        if depth >= max_hops:
            continue
        for st in all_scripts.get(lbl, []):
            if not isinstance(st, dict):
                continue
            op = st.get("op", "")
            if op == "scene_change":
                break
            # Do not follow script-assignment ops (they often arm events in other scenes!)
            if op in ("event_set_trigger_script", "event_set_auto_script"):
                continue
            for key in ("target", "on_no", "else_jump", "jump_if_less", "on_defeat", "on_flee"):
                v = st.get(key)
                if isinstance(v, str) and v in all_scripts and v not in visited:
                    q.append((v, depth + 1))
    return visited


def _compute_map_tile_occ_1x(map_id: int, assets_root: Path) -> np.ndarray | None:
    """Fast 2048x2048 boolean mask of occupied 1x tiles from `map_XXX.bin` + `gop_XXX`."""
    map_bin = assets_root / "maps" / f"map_{map_id:03d}.bin"
    gop_json = assets_root / "graphics" / "gop" / f"gop_{map_id:03d}.json"
    gop_1x = assets_root / "graphics" / "gop" / f"gop_{map_id:03d}_1x.webp"
    if not (map_bin.is_file() and gop_json.is_file() and gop_1x.is_file()):
        return None
    mbytes = map_bin.read_bytes()
    if len(mbytes) != 128 * 64 * 2 * 4:
        return None
    arr = np.frombuffer(mbytes, dtype=np.uint8).reshape(128, 64, 2, 4)
    meta = json.loads(gop_json.read_text(encoding="utf-8"))
    frames = meta.get("frames") or []
    with Image.open(gop_1x) as g_im:
        g_arr = np.array(g_im.convert("RGBA"), dtype=np.uint8)
    tile_masks: list[np.ndarray | None] = []
    for fx, fy, fw, fh in frames:
        if fw <= 0 or fh <= 0:
            tile_masks.append(None)
        else:
            sub = g_arr[fy:fy + fh, fx:fx + fw]
            m = (sub[:, :, 3] >= 128) & (sub[:, :, :3].max(axis=2) > 4)
            tile_masks.append(m if m.any() else None)

    occ = np.zeros((2048, 2048), dtype=bool)
    n_t = len(tile_masks)
    for ty in range(128):
        for tx in range(64):
            for h in range(2):
                b0, b1, b2, b3 = int(arr[ty, tx, h, 0]), int(arr[ty, tx, h, 1]), int(arr[ty, tx, h, 2]), int(arr[ty, tx, h, 3])
                bs = b0 | ((b1 & 0x10) << 4)
                ts_raw = b2 | ((b3 & 0x10) << 4)
                dx = tx * 32 + h * 16 - 16
                dy = ty * 16 + h * 8 - 8
                for idx in (bs, ts_raw - 1 if ts_raw > 0 else -1):
                    if 0 <= idx < n_t and tile_masks[idx] is not None:
                        m = tile_masks[idx]
                        mh, mw = m.shape
                        x0, y0 = max(0, dx), max(0, dy)
                        x1, y1 = min(2048, dx + mw), min(2048, dy + mh)
                        if x1 > x0 and y1 > y0:
                            occ[y0:y1, x0:x1] |= m[y0 - dy:y1 - dy, x0 - dx:x1 - dx]
    return occ


def audit_map_camera_bounds(
    map_id: int,
    assets_root: Path | str | None = None,
    *,
    map_dir: Path | None = None,
    scenes: list[dict] | None = None,
    events: list[dict] | None = None,
    all_scripts: dict[str, list[dict]] | None = None,
    max_uncovered_px: int = 512,
) -> dict[str, Any]:
    """Gate 6: Map cutscene/camera-pan envelope coverage check.

    Scans `data/scripts/scripts_*.yaml` for `ride_npc_to*`, `camera_pan`, and
    `party_set_pos` on scenes using `map_id` to detect viewport rectangles
    (`[cx..cx+320, cy..cy+200]`) extending outside HD room bounds onto occupied
    1x map tiles.
    """
    aroot = _default_assets(assets_root)
    mdir = Path(map_dir) if map_dir is not None else (aroot / "graphics" / "maps_hd" / f"map_{map_id:03d}")
    meta_p = mdir / "meta.json"
    if not meta_p.is_file():
        return {"map_id": map_id, "passed": False, "viewports_checked": 0, "issues": ["missing_meta_json"]}

    meta = json.loads(meta_p.read_text(encoding="utf-8"))
    rooms = meta.get("rooms") or []
    hd_cov = np.zeros((2048, 2048), dtype=bool)
    for rm in rooms:
        rx, ry, rw, rh = int(rm["x"]), int(rm["y"]), int(rm["w"]), int(rm["h"])
        x0, y0 = max(0, rx), max(0, ry)
        x1, y1 = min(2048, rx + rw), min(2048, ry + rh)
        if x1 > x0 and y1 > y0:
            hd_cov[y0:y1, x0:x1] = True

    if scenes is None or events is None or all_scripts is None:
        scenes, events, all_scripts = _load_game_data(aroot)

    map_scenes = [s for s in scenes if int(s.get("map_id", -1)) == map_id]
    map_scene_ids = {int(s["id"]) for s in map_scenes}
    ev_by_id = {int(e["id"]): e for e in events if isinstance(e, dict) and "id" in e}

    # Collect camera viewport rectangles: list of (cx, cy, source_tag)
    viewports: list[tuple[int, int, str]] = []

    def _pt_to_cam(px: int, py: int) -> tuple[int, int]:
        return max(0, min(2048 - 320, px - 160)), max(0, min(2048 - 200, py - 112))

    # 1. Incoming `scene_change -> scene_id` + adjacent `party_set_pos`
    entry_cams: list[tuple[int, int]] = []
    for lbl, steps in all_scripts.items():
        if not isinstance(steps, list):
            continue
        for i, st in enumerate(steps):
            if not isinstance(st, dict) or st.get("op") != "scene_change":
                continue
            sid = st.get("scene_id")
            if sid is None:
                args = st.get("args") or []
                sid = args[0] if args else -1
            if int(sid) in map_scene_ids:
                for j in range(max(0, i - 5), min(len(steps), i + 6)):
                    s2 = steps[j]
                    if isinstance(s2, dict) and s2.get("op") == "party_set_pos":
                        args = s2.get("args") or []
                        tx = int(s2["x"]) if "x" in s2 else (int(args[0]) if len(args) > 0 else 0)
                        ty = int(s2["y"]) if "y" in s2 else (int(args[1]) if len(args) > 1 else 0)
                        th = int(s2["h"]) if "h" in s2 else (int(args[2]) if len(args) > 2 else 0)
                        cam = _pt_to_cam(tx * 32 + th * 16, ty * 16 + th * 8)
                        entry_cams.append(cam)
                        viewports.append((cam[0], cam[1], f"{lbl}:entry_party_set_pos({tx},{ty},{th})"))

    default_cam = entry_cams[0] if entry_cams else (0, 0)
    ride_ops = {"ride_npc_to", "ride_npc_to_normal", "ride_npc_to_fast", "party_walk_to", "party_walk_to_fast"}

    # 2. Scene-reachable scripts (`ride_npc_to*`, `camera_pan`, `party_set_pos`)
    # Also collect dynamically armed scripts (`event_set_trigger_script` / `event_set_auto_script`)
    # targeting any event belonging to a scene on `map_id` (e.g., boat rides armed from another scene!).
    scene_event_ranges = [
        (int(s.get("event_start", 0)), int(s.get("event_end", -1))) for s in map_scenes
    ]
    armed_by_eid: dict[int, list[str]] = {}
    for steps in all_scripts.values():
        if not isinstance(steps, list):
            continue
        for st in steps:
            if not isinstance(st, dict):
                continue
            if st.get("op") in ("event_set_trigger_script", "event_set_auto_script"):
                eid_raw = st.get("event_id")
                tgt = st.get("target")
                if eid_raw is not None and isinstance(tgt, str) and tgt in all_scripts:
                    eid_i = int(eid_raw)
                    if any(lo <= eid_i <= hi for lo, hi in scene_event_ranges):
                        armed_by_eid.setdefault(eid_i, []).append(tgt)

    for s in map_scenes:
        roots: list[tuple[str, tuple[int, int]]] = []
        if s.get("script_enter"):
            roots.append((s["script_enter"], default_cam))
        if s.get("script_teleport"):
            roots.append((s["script_teleport"], default_cam))
        for eid in range(int(s.get("event_start", 0)), int(s.get("event_end", -1)) + 1):
            e = ev_by_id.get(eid)
            if not e:
                continue
            ecam = _pt_to_cam(int(e.get("x", 0)), int(e.get("y", 0))) if (e.get("x") or e.get("y")) else default_cam
            if e.get("script_trigger"):
                roots.append((e["script_trigger"], ecam))
            if e.get("script_auto"):
                roots.append((e["script_auto"], ecam))
            for armed_lbl in armed_by_eid.get(eid, ()):
                roots.append((armed_lbl, ecam))

        seen_lbls: set[str] = set()
        for root_lbl, start_cam in roots:
            for lbl in _trace_scripts([root_lbl], all_scripts, max_hops=3):
                if lbl in seen_lbls:
                    continue
                seen_lbls.add(lbl)
                cur_cam = start_cam
                steps = all_scripts.get(lbl, [])
                for idx_st, st in enumerate(steps):
                    if not isinstance(st, dict):
                        continue
                    op = st.get("op", "")
                    if op == "scene_change":
                        break
                    args = st.get("args") or []
                    if op == "party_set_pos":
                        # In DOS PAL, doorway scripts emit `party_set_pos(dst)` immediately
                        # before `scene_change(other_scene)` with no redraw in between.
                        # Skip those outgoing destination coords so they aren't attributed here!
                        is_outgoing_teleport = False
                        for nxt in steps[idx_st + 1:idx_st + 4]:
                            if not isinstance(nxt, dict):
                                continue
                            nop = nxt.get("op", "")
                            if nop == "scene_change":
                                nsid = nxt.get("scene_id")
                                if nsid is None:
                                    nargs = nxt.get("args") or []
                                    nsid = nargs[0] if nargs else -1
                                if int(nsid) not in map_scene_ids:
                                    is_outgoing_teleport = True
                                break
                            if nop in ("video_redraw", "wait_ticks", "say", "camera_pan") or nop in ride_ops:
                                break
                        if is_outgoing_teleport:
                            continue
                        tx = int(st["x"]) if "x" in st else (int(args[0]) if len(args) > 0 else 0)
                        ty = int(st["y"]) if "y" in st else (int(args[1]) if len(args) > 1 else 0)
                        th = int(st["h"]) if "h" in st else (int(args[2]) if len(args) > 2 else 0)
                        cur_cam = _pt_to_cam(tx * 32 + th * 16, ty * 16 + th * 8)
                        viewports.append((cur_cam[0], cur_cam[1], f"{lbl}:party_set_pos({tx},{ty},{th})"))
                    elif op in ride_ops:
                        tx = int(st["x"]) if "x" in st else (int(args[0]) if len(args) > 0 else 0)
                        ty = int(st["y"]) if "y" in st else (int(args[1]) if len(args) > 1 else 0)
                        th = int(st["h"]) if "h" in st else (int(args[2]) if len(args) > 2 else 0)
                        if 0 <= tx < 64 and 0 <= ty < 128 and (tx > 0 or ty > 0):
                            end_cam = _pt_to_cam(tx * 32 + th * 16, ty * 16 + th * 8)
                            viewports.append((end_cam[0], end_cam[1], f"{lbl}:{op}({tx},{ty},{th})"))
                            cur_cam = end_cam
                    elif op == "camera_pan":
                        a0 = int(st["x"]) if "x" in st else (int(args[0]) if len(args) > 0 else 0)
                        a1 = int(st["y"]) if "y" in st else (int(args[1]) if len(args) > 1 else 0)
                        a2 = int(st["steps"]) if "steps" in st else (int(args[2]) if len(args) > 2 else 0)
                        if a0 == 0 and a1 == 0:
                            cur_cam = start_cam
                        elif a2 == 0xFFFF or a2 < 0:
                            cur_cam = _pt_to_cam(a0 * 32, a1 * 16)
                            viewports.append((cur_cam[0], cur_cam[1], f"{lbl}:camera_pan_abs({a0},{a1})"))
                        else:
                            dx = _s16(a0)
                            dy = _s16(a1)
                            steps_n = max(1, int(a2)) if a2 > 0 else 1
                            nx = max(0, min(2048 - 320, cur_cam[0] + dx * steps_n))
                            ny = max(0, min(2048 - 200, cur_cam[1] + dy * steps_n))
                            cur_cam = (nx, ny)
                            viewports.append((cur_cam[0], cur_cam[1], f"{lbl}:camera_pan_rel({dx},{dy}x{steps_n})"))

    # Deduplicate exact viewport coordinates while keeping first source tag
    dedup: dict[tuple[int, int], str] = {}
    for cx, cy, tag in viewports:
        dedup.setdefault((cx, cy), tag)

    tile_occ = _compute_map_tile_occ_1x(map_id, aroot)
    oob_events: list[dict[str, Any]] = []
    max_uncovered = 0

    for (cx, cy), tag in dedup.items():
        vp_hd = hd_cov[cy:cy + 200, cx:cx + 320]
        if tile_occ is not None:
            vp_occ = tile_occ[cy:cy + 200, cx:cx + 320]
            uncovered = int((vp_occ & (~vp_hd)).sum())
            denom = max(1, int(vp_occ.sum()))
        else:
            uncovered = int((~vp_hd).sum())
            denom = 320 * 200
        if uncovered > max_uncovered:
            max_uncovered = uncovered
        if uncovered > max_uncovered_px:
            oob_events.append({
                "source": tag,
                "viewport": [cx, cy, 320, 200],
                "uncovered_px": uncovered,
                "uncovered_pct": round(uncovered * 100.0 / float(denom), 2),
            })

    oob_events.sort(key=lambda d: d["uncovered_px"], reverse=True)
    return {
        "map_id": map_id,
        "scenes": sorted(map_scene_ids),
        "viewports_checked": len(dedup),
        "max_uncovered_px": max_uncovered,
        "out_of_bounds_events": oob_events,
        "passed": len(oob_events) == 0,
    }


def scene_mgo_ids(
    scene_id: int,
    assets_root: Path | str | None = None,
    *,
    scenes: list[dict] | None = None,
    events: list[dict] | None = None,
    all_scripts: dict[str, list[dict]] | None = None,
) -> list[int]:
    """Return sorted MGO sprite IDs referenced by `scene_id` (events + reachable `role_set_sprite`)."""
    aroot = _default_assets(assets_root)
    if scenes is None or events is None or all_scripts is None:
        scenes, events, all_scripts = _load_game_data(aroot)
    sc = next((s for s in scenes if int(s["id"]) == int(scene_id)), None)
    if sc is None:
        raise ValueError(f"Unknown scene_id: {scene_id}")
    ev_by_id = {int(e["id"]): e for e in events if isinstance(e, dict) and "id" in e}

    mgo_ids: set[int] = set()
    seed_scripts = [sc.get("script_enter", ""), sc.get("script_teleport", "")]
    for eid in range(int(sc.get("event_start", 0)), int(sc.get("event_end", -1)) + 1):
        ev = ev_by_id.get(eid)
        if not ev:
            continue
        seed_scripts.append(ev.get("script_trigger", ""))
        seed_scripts.append(ev.get("script_auto", ""))
        mid = int(ev.get("sprite_id") or 0)
        if mid > 0:
            mgo_ids.add(mid)

    for lbl in _trace_scripts(seed_scripts, all_scripts, max_hops=4):
        for st in all_scripts.get(lbl, []):
            if isinstance(st, dict) and st.get("op") == "role_set_sprite":
                args = st.get("args") or []
                if len(args) >= 2 and int(args[1] or 0) > 0:
                    mgo_ids.add(int(args[1]))
    return sorted(mgo_ids)


# ---------------------------------------------------------------------------
# Deterministic MGO Repair (`repair_mgo_deterministic`)
# ---------------------------------------------------------------------------

def _atomic_save_webp_lossless(path: Path, im: Image.Image) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(dir=str(path.parent), prefix=f".{path.name}.", suffix=".webp")
    os.close(fd)
    try:
        im.save(tmp_name, format="WEBP", lossless=True, exact=True, method=4)
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def repair_mgo_deterministic(
    mid: int,
    assets_root: Path | str | None = None,
    *,
    dry_run: bool = False,
    bleed_radius: int = 2,
    min_static_ratio: float = 0.25,
    static_tol: int = 12,
    static_feather_px: float = 2.0,
    sprite_frames: int | None = None,
) -> dict[str, Any]:
    """Deterministically repair an existing 4x MGO atlas without any AI calls.

    Applies in order:
      1. 1x-guided chroma despill (`despill_chroma_fringe`) per frame.
      2. 1x-mask static-pixel locking (`lock_static_pixels`) on same-direction,
         same-dimension subgroups where static overlap >= `min_static_ratio` (25%),
         never locking across different facing directions.
      3. Per-frame Voronoi 2px alpha-bleed (`voronoi_alpha_bleed`, `a0_bright -> 0`)
         without whole-atlas bleeding across 0px frame gutters.
      4. Atomic `hdTrackB` + `shadowStripped` JSON metadata sync (preserving `trim`).

    Returns structured BEFORE vs AFTER QC metrics (computes AFTER in-memory even
    when `dry_run=True`!).
    """
    aroot = _default_assets(assets_root)
    mgo_dir = aroot / "graphics" / "mgo"
    meta_p = mgo_dir / f"mgo_{mid:03d}.json"
    p1 = mgo_dir / f"mgo_{mid:03d}_1x.webp"
    p4 = mgo_dir / f"mgo_{mid:03d}_4x.webp"
    if not (meta_p.is_file() and p1.is_file() and p4.is_file()):
        return {"id": mid, "dry_run": dry_run, "changed": False, "error": "missing_files"}

    meta = json.loads(meta_p.read_text(encoding="utf-8"))
    with Image.open(p1) as i1, Image.open(p4) as i4:
        im1 = i1.convert("RGBA")
        im4_orig = i4.convert("RGBA")

    eff_sf = _lookup_mgo_sprite_frames(mid, aroot) if sprite_frames is None else sprite_frames
    before_qc = audit_sprite_images("mgo", mid, im1, im4_orig, meta, sprite_frames=eff_sf)
    scale = detect_atlas_scale(im4_orig, meta)
    frames = meta.get("frames") or []
    actions: list[str] = []

    # Work on a clean transparent atlas copy so unused/gutter pixels stay strictly (0, 0, 0, 0)
    repaired_atlas = Image.new("RGBA", im4_orig.size, (0, 0, 0, 0))
    logical_1x_all: list[Image.Image | None] = []
    logical_1x_arrs: list[np.ndarray | None] = []
    logical_4x_all: list[Image.Image | None] = []

    # Step 1: 1x-guided chroma despill per frame
    for fi in range(len(frames)):
        fx, fy, fw, fh = get_frame_rect(meta, fi)
        if fw <= 0 or fh <= 0:
            logical_1x_all.append(None)
            logical_1x_arrs.append(None)
            logical_4x_all.append(None)
            continue
        f1_log = extract_logical_frame(im1, meta, fi, scale=1)
        f4_log = extract_logical_frame(im4_orig, meta, fi, scale=scale)
        f4_despilled = despill_chroma_fringe(f4_log, ref_1x=f1_log, mode="auto", ring_width=3)
        logical_1x_all.append(f1_log)
        logical_1x_arrs.append(np.array(f1_log, dtype=np.uint8))
        logical_4x_all.append(f4_despilled)
    actions.append("despill_chroma_fringe")

    # Step 2 (before per-frame Voronoi bleed): 1x-mask static-pixel locking per directional
    # same-dimension subgroup (never locks across different facing directions!)
    lock_stats: dict[str, Any] = {"locked": False, "static_ratio": 0.0}
    frame_groups = infer_mgo_frame_groups(logical_1x_arrs, category="mgo", sprite_frames=eff_sf)
    locked_ratios: list[float] = []
    locked_b_l1s: list[float] = []
    locked_a_l1s: list[float] = []
    locked_px_tot = 0
    for grp in frame_groups:
        # On 3-frame walk groups `[stand, step_l, step_r]` where `stand` has an authentic
        # 1px vertical walk-bob vs the equal-height step pair `[step_l, step_r]`, only lock
        # the equal-height step pair so standing head bob is never spliced onto walking frames.
        sub_groups: list[list[int]] = [grp]
        if len(grp) == 3:
            a0, a1, a2 = logical_1x_arrs[grp[0]], logical_1x_arrs[grp[1]], logical_1x_arrs[grp[2]]
            if (
                a0 is not None
                and a1 is not None
                and a2 is not None
                and a0.shape == a1.shape == a2.shape
                and a0.size > 0
            ):
                y0s = np.where(~_is_1x_shadow_mask(a0))[0]
                y1s = np.where(~_is_1x_shadow_mask(a1))[0]
                y2s = np.where(~_is_1x_shadow_mask(a2))[0]
                if y0s.size and y1s.size and y2s.size:
                    top0, top1, top2 = int(y0s.min()), int(y1s.min()), int(y2s.min())
                    if top1 == top2 and top0 != top1:
                        sub_groups = [[grp[1], grp[2]]]

        for sgrp in sub_groups:
            # Partition indices in this same-direction group by exact (1x_size, 4x_size)
            by_shape: dict[tuple[tuple[int, int], tuple[int, int]], list[int]] = {}
            for fi in sgrp:
                im1_f = logical_1x_all[fi]
                im4_f = logical_4x_all[fi]
                if im1_f is None or im4_f is None:
                    continue
                by_shape.setdefault((im1_f.size, im4_f.size), []).append(fi)
            for sub_idx in by_shape.values():
                if len(sub_idx) < 2:
                    continue
                sub_1x = [logical_1x_all[fi] for fi in sub_idx]
                sub_4x = [logical_4x_all[fi] for fi in sub_idx]
                g_locked, g_st = lock_static_pixels(
                    sub_1x,
                    sub_4x,
                    tol=static_tol,
                    feather_px=static_feather_px,
                    min_static_ratio=min_static_ratio,
                    min_lock_l1=10.0,
                )
                if g_st.get("locked") or g_st.get("registered"):
                    for fi, locked_im in zip(sub_idx, g_locked):
                        logical_4x_all[fi] = locked_im
                    locked_ratios.append(float(g_st["static_ratio"]))
                    locked_b_l1s.append(float(g_st["before_static_l1"]))
                    locked_a_l1s.append(float(g_st["after_static_l1"]))
                    locked_px_tot += int(g_st["static_px_1x"])

    if locked_ratios:
        lock_stats = {
            "locked": True,
            "static_ratio": round(sum(locked_ratios) / len(locked_ratios), 4),
            "static_px_1x": locked_px_tot,
            "before_static_l1": round(sum(locked_b_l1s) / len(locked_b_l1s), 3),
            "after_static_l1": round(sum(locked_a_l1s) / len(locked_a_l1s), 3),
        }
        actions.append(
            f"lock_static_pixels(ratio={lock_stats['static_ratio']:.2f},"
            f"l1:{lock_stats['before_static_l1']:.1f}->{lock_stats['after_static_l1']:.1f})"
        )

    # Step 3: Re-write each frame with per-frame Voronoi 2px alpha-bleed into the clean atlas.
    # Deliberately NO whole-atlas bleed so adjacent 0px-gutter frames never bleed RGB into each other!
    for fi, f4_im in enumerate(logical_4x_all):
        if f4_im is None:
            continue
        f4_bled = voronoi_alpha_bleed(f4_im, radius=bleed_radius)
        write_logical_frame_to_atlas(repaired_atlas, f4_bled, meta, fi, scale=scale)
    actions.append(f"voronoi_alpha_bleed(r={bleed_radius})")

    # Step 4: Detect shadowStripped & prepare updated metadata
    shadow_det = detect_shadow_stripped(im1, repaired_atlas, frames, trim=meta.get("trim"))
    new_meta = dict(meta)
    new_meta["hdTrackB"] = True
    if shadow_det["has_1x_shadow"]:
        new_meta["shadowStripped"] = bool(shadow_det["shadow_stripped"])
    elif "shadowStripped" not in new_meta:
        new_meta["shadowStripped"] = False

    meta_changed = (
        new_meta.get("hdTrackB") != meta.get("hdTrackB")
        or new_meta.get("shadowStripped") != meta.get("shadowStripped")
    )
    if meta_changed:
        actions.append(
            f"sync_meta(hdTrackB={new_meta['hdTrackB']},shadowStripped={new_meta['shadowStripped']})"
        )

    img_changed = not np.array_equal(np.array(im4_orig, dtype=np.uint8), np.array(repaired_atlas, dtype=np.uint8))
    changed = img_changed or meta_changed

    if not dry_run and changed:
        if img_changed:
            _atomic_save_webp_lossless(p4, repaired_atlas)
        if meta_changed:
            update_atlas_metadata(
                meta_p,
                hd_track_b=new_meta["hdTrackB"],
                shadow_stripped=new_meta["shadowStripped"],
            )

    after_qc = audit_sprite_images("mgo", mid, im1, repaired_atlas, new_meta, sprite_frames=eff_sf)
    return {
        "id": mid,
        "dry_run": dry_run,
        "changed": changed,
        "img_changed": img_changed,
        "meta_changed": meta_changed,
        "actions": actions,
        "lock_stats": lock_stats,
        "before": before_qc,
        "after": after_qc,
    }


def _cli(argv: Sequence[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="RePal unified Track-B QC & deterministic repair CLI")
    ap.add_argument("--assets-root", type=Path, default=DEFAULT_ASSETS_ROOT)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_mgo = sub.add_parser("audit-mgo")
    p_mgo.add_argument("ids", type=int, nargs="+")

    p_map = sub.add_parser("audit-map")
    p_map.add_argument("--map", type=int, required=True)

    p_rep = sub.add_parser("repair-mgo")
    p_rep.add_argument("ids", type=int, nargs="+")
    p_rep.add_argument("--dry-run", action="store_true")

    args = ap.parse_args(argv)
    if args.cmd == "audit-mgo":
        out = [audit_mgo(mid, assets_root=args.assets_root) for mid in args.ids]
        print(json.dumps(out, ensure_ascii=False, indent=2))
        return 1 if any(r["status"] == "fail" for r in out) else 0
    if args.cmd == "audit-map":
        res = {
            "metadata": audit_map_metadata(args.map, assets_root=args.assets_root),
            "seams": audit_map_seams(args.map, assets_root=args.assets_root),
            "camera_bounds": audit_map_camera_bounds(args.map, assets_root=args.assets_root),
        }
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return 0 if (res["metadata"]["passed"] and res["seams"]["passed"] and res["camera_bounds"]["passed"]) else 1
    if args.cmd == "repair-mgo":
        out = [repair_mgo_deterministic(mid, assets_root=args.assets_root, dry_run=args.dry_run) for mid in args.ids]
        print(json.dumps(out, ensure_ascii=False, indent=2))
        return 0
    return 0


if __name__ == "__main__":
    sys.exit(_cli())
