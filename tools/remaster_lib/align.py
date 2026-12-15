"""Unified global-scale alignment, global-anchor registration & 1x-mask static-pixel locking.

Solves three systematic multi-frame sprite defects:
1. Per-frame height/scale bounce (`fire_007` 13.78x, `abc_115` 1.82x) -> ONE
   unified `s_global` computed across all frames of an atlas.
2. Cumulative random-walk drift across 24-27 frame sheets caused by sequential
   `i -> i-1` registration -> direct global-anchor registration of every frame
   to its canonical `1x` centroid / foot baseline.
3. Temporal texture boiling on stationary bodies/props across animation frames ->
   deterministic `1x`-Mask Static-Pixel Locking (`lock_static_pixels`), which
   composites a canonical `4x` median reference onto all `1x`-unchanged pixels
   with a smooth 2px distance feather into moving regions.
"""

from __future__ import annotations

from typing import Any, Sequence

import numpy as np
from PIL import Image
from scipy.ndimage import distance_transform_edt


def _to_rgba_u8(im: Image.Image | np.ndarray) -> np.ndarray:
    if isinstance(im, Image.Image):
        return np.array(im.convert("RGBA"), dtype=np.uint8)
    arr = np.asarray(im)
    if arr.ndim != 3 or arr.shape[2] != 4:
        raise ValueError(f"Expected (H, W, 4) RGBA array, got shape {arr.shape}")
    return arr.astype(np.uint8, copy=True)


def compute_global_scale(
    frame_items: Sequence[dict[str, Any]],
    *,
    axis_threshold: float = 1.4,
    clamp_range: tuple[float, float] = (0.20, 2.50),
) -> float:
    """Compute ONE unified scale `s_global` across all frames of an atlas.

    Each entry in `frame_items` must provide:
      - `ai_w`, `ai_h`: tight foreground bbox dimensions of the keyed AI sprite
      - `t_w`, `t_h`: target foreground bbox dimensions from 1x (scaled to 4x)
      - `slot_w`, `slot_h`: available destination frame slot dimensions in 4x
    """
    ratios: list[float] = []
    max_fits: list[float] = []
    lo, hi = float(clamp_range[0]), float(clamp_range[1])

    for it in frame_items:
        ai_w = int(it.get("ai_w", 0))
        ai_h = int(it.get("ai_h", 0))
        t_w = int(it.get("t_w", 0))
        t_h = int(it.get("t_h", 0))
        slot_w = int(it.get("slot_w", 0))
        slot_h = int(it.get("slot_h", 0))
        if ai_w <= 0 or ai_h <= 0 or t_w <= 0 or t_h <= 0 or slot_w <= 0 or slot_h <= 0:
            continue
        if t_w > t_h * axis_threshold:
            r = t_w / float(ai_w)
        else:
            r = t_h / float(ai_h)
        ratios.append(max(lo, min(hi, r)))
        max_fits.append(min(slot_w / float(ai_w), slot_h / float(ai_h)))

    if not ratios:
        return 1.0

    ratios.sort()
    s_global = float(ratios[len(ratios) // 2])
    max_fit = min(max_fits)
    if s_global > max_fit * 1.04:
        s_global = float(max_fit)
    return s_global


def align_frame_to_anchor(
    cropped_ai: Image.Image,
    target_mask_4x: np.ndarray,
    s_global: float,
    *,
    slot_w: int,
    slot_h: int,
    anchor_mode: str = "foot_centroid",
    iou_refine: bool = True,
    max_refine_shift: int = 12,
) -> tuple[Image.Image, dict[str, Any]]:
    """Scale `cropped_ai` with `s_global` and register directly to its 1x anchor.

    - `anchor_mode == "foot_centroid"`: aligns horizontal centroid to 1x centroid
      and bottom edge (`max_y`) to 1x foot baseline.
    - `anchor_mode == "center"`: aligns both horizontal & vertical center to 1x
      center (ideal for floating/spell VFX like `fire/`).
    """
    ai_w, ai_h = cropped_ai.size
    if ai_w <= 0 or ai_h <= 0 or slot_w <= 0 or slot_h <= 0:
        return Image.new("RGBA", (max(0, slot_w), max(0, slot_h)), (0, 0, 0, 0)), {
            "dx": 0,
            "dy": 0,
            "dst_w": 0,
            "dst_h": 0,
            "scale": s_global,
            "iou": 0.0,
        }

    scale = min(float(s_global), slot_w / float(ai_w), slot_h / float(ai_h))
    dst_w = max(1, min(slot_w, int(round(ai_w * scale))))
    dst_h = max(1, min(slot_h, int(round(ai_h * scale))))
    scaled = (
        cropped_ai.resize((dst_w, dst_h), Image.Resampling.LANCZOS)
        if (dst_w != ai_w or dst_h != ai_h)
        else cropped_ai.copy()
    )

    m_arr = np.asarray(target_mask_4x, dtype=bool)
    if m_arr.shape != (slot_h, slot_w):
        m_img = Image.fromarray((m_arr.astype(np.uint8) * 255), "L").resize((slot_w, slot_h), Image.Resampling.NEAREST)
        m_arr = np.array(m_img) >= 128

    tys, txs = np.where(m_arr)
    if len(txs):
        t_cx = float(txs.mean())
        t_cy = float(tys.mean())
        t_bot = int(tys.max())
    else:
        t_cx = (slot_w - 1) * 0.5
        t_cy = (slot_h - 1) * 0.5
        t_bot = slot_h - 1

    max_x0 = max(0, slot_w - dst_w)
    max_y0 = max(0, slot_h - dst_h)
    init_x = max(0, min(max_x0, int(round(t_cx - dst_w * 0.5))))
    if anchor_mode == "center":
        init_y = max(0, min(max_y0, int(round(t_cy - dst_h * 0.5))))
    else:
        init_y = max(0, min(max_y0, t_bot + 1 - dst_h))

    s_arr = np.array(scaled, dtype=np.uint8)[:, :, 3] >= 64
    s_area = int(s_arr.sum())
    m_area = int(m_arr.sum())

    def _eval_pos(px: int, py: int) -> tuple[float, float]:
        inter = int((m_arr[py:py + dst_h, px:px + dst_w] & s_arr).sum())
        union = m_area + s_area - inter
        iou = inter / float(union) if union > 0 else 0.0
        # Gentle tie-breaker toward canonical 1x anchor so flat IoU plateaus never jitter feet
        if anchor_mode == "center":
            anchor_pen = 0.0015 * (abs(px + dst_w * 0.5 - t_cx) + abs(py + dst_h * 0.5 - t_cy))
        else:
            anchor_pen = 0.0025 * abs((py + dst_h - 1) - t_bot) + 0.001 * abs(px + dst_w * 0.5 - t_cx)
        return iou - anchor_pen, iou

    best_score, best_iou = _eval_pos(init_x, init_y)
    best_x, best_y = init_x, init_y

    if iou_refine and m_area > 0 and s_area > 0:
        x_lo = max(0, init_x - max_refine_shift)
        x_hi = min(max_x0, init_x + max_refine_shift)
        y_lo = max(0, init_y - max_refine_shift)
        y_hi = min(max_y0, init_y + max_refine_shift)
        for py in range(y_lo, y_hi + 1, 2):
            for px in range(x_lo, x_hi + 1, 2):
                sc, iou = _eval_pos(px, py)
                if sc > best_score:
                    best_score, best_iou, best_x, best_y = sc, iou, px, py
        cx0, cy0 = best_x, best_y
        for py in range(max(y_lo, cy0 - 2), min(y_hi, cy0 + 2) + 1):
            for px in range(max(x_lo, cx0 - 2), min(x_hi, cx0 + 2) + 1):
                sc, iou = _eval_pos(px, py)
                if sc > best_score:
                    best_score, best_iou, best_x, best_y = sc, iou, px, py

    slot = Image.new("RGBA", (slot_w, slot_h), (0, 0, 0, 0))
    slot.alpha_composite(scaled, (best_x, best_y))
    return slot, {
        "dx": best_x,
        "dy": best_y,
        "dst_w": dst_w,
        "dst_h": dst_h,
        "scale": round(scale, 4),
        "iou": round(best_iou, 4),
    }


def align_frames_global(
    frames_ai: Sequence[Image.Image | None],
    ref_1x_crops: Sequence[Image.Image],
    *,
    scale_factor: int = 4,
    anchor_mode: str = "foot_centroid",
    iou_refine: bool = True,
    alpha_thresh: int = 64,
) -> tuple[list[Image.Image], dict[str, Any]]:
    """Batch-align keyed AI frames using one unified `s_global` and direct 1x anchor registration."""
    pending: list[dict[str, Any] | None] = []
    scale_inputs: list[dict[str, Any]] = []

    for idx, (ai_im, ref1) in enumerate(zip(frames_ai, ref_1x_crops)):
        fw, fh = ref1.size
        slot_w, slot_h = fw * scale_factor, fh * scale_factor
        if ai_im is None or fw <= 0 or fh <= 0:
            pending.append(None)
            continue

        ai_rgba = ai_im.convert("RGBA")
        ai_arr = np.array(ai_rgba, dtype=np.uint8)
        ays, axs = np.where(ai_arr[:, :, 3] >= alpha_thresh)
        if len(axs) == 0:
            pending.append(None)
            continue
        ax0, ax1 = int(axs.min()), int(axs.max())
        ay0, ay1 = int(ays.min()), int(ays.max())
        cropped = ai_rgba.crop((ax0, ay0, ax1 + 1, ay1 + 1))

        ref_up = ref1.convert("RGBA").resize((slot_w, slot_h), Image.Resampling.BICUBIC)
        m_arr = np.array(ref_up, dtype=np.uint8)[:, :, 3] >= 128
        tys, txs = np.where(m_arr)
        if len(txs):
            t_w = int(txs.max()) - int(txs.min()) + 1
            t_h = int(tys.max()) - int(tys.min()) + 1
        else:
            t_w, t_h = slot_w, slot_h

        rec = {
            "frame": idx,
            "cropped": cropped,
            "m_arr": m_arr,
            "ai_w": cropped.width,
            "ai_h": cropped.height,
            "t_w": t_w,
            "t_h": t_h,
            "slot_w": slot_w,
            "slot_h": slot_h,
        }
        pending.append(rec)
        scale_inputs.append(rec)

    s_global = compute_global_scale(scale_inputs)
    aligned: list[Image.Image] = []
    per_frame_info: list[dict[str, Any]] = []
    for rec, ref1 in zip(pending, ref_1x_crops):
        slot_w, slot_h = ref1.width * scale_factor, ref1.height * scale_factor
        if rec is None:
            aligned.append(Image.new("RGBA", (slot_w, slot_h), (0, 0, 0, 0)))
            per_frame_info.append({"dx": 0, "dy": 0, "dst_w": 0, "dst_h": 0, "scale": s_global, "iou": 0.0})
            continue
        slot, info = align_frame_to_anchor(
            rec["cropped"],
            rec["m_arr"],
            s_global,
            slot_w=slot_w,
            slot_h=slot_h,
            anchor_mode=anchor_mode,
            iou_refine=iou_refine,
        )
        aligned.append(slot)
        per_frame_info.append(info)

    return aligned, {"s_global": round(s_global, 4), "frames": per_frame_info}


def _compute_static_l1(f4_stack: np.ndarray, static_4x: np.ndarray) -> float:
    """Mean adjacent-frame per-channel RGBA L1 diff inside `static_4x`."""
    if f4_stack.shape[0] < 2 or not static_4x.any():
        return 0.0
    vals = []
    for i in range(f4_stack.shape[0] - 1):
        diff = np.abs(f4_stack[i + 1, static_4x, :3] - f4_stack[i, static_4x, :3])
        vals.append(float(diff.mean()))
    return float(sum(vals) / len(vals)) if vals else 0.0


def _lock_group(
    f1_list: list[np.ndarray],
    f4_list: list[np.ndarray],
    *,
    tol: int,
    feather_px: float,
    min_static_ratio: float,
    agg: str,
) -> tuple[list[np.ndarray], dict[str, Any]]:
    n = len(f1_list)
    if n < 2:
        return [a.copy() for a in f4_list], {
            "locked": False,
            "static_ratio": 0.0,
            "static_px_1x": 0,
            "before_static_l1": 0.0,
            "after_static_l1": 0.0,
        }

    h1, w1 = f1_list[0].shape[:2]
    h4, w4 = f4_list[0].shape[:2]
    if any(a.shape[:2] != (h1, w1) for a in f1_list) or any(a.shape[:2] != (h4, w4) for a in f4_list):
        return [a.copy() for a in f4_list], {
            "locked": False,
            "static_ratio": 0.0,
            "static_px_1x": 0,
            "before_static_l1": 0.0,
            "after_static_l1": 0.0,
        }

    f1 = np.stack(f1_list, axis=0).astype(np.int16)  # (N, H1, W1, 4)
    op = f1[:, :, :, 3] >= 128
    all_op = op.all(axis=0)
    any_op = op.any(axis=0)
    rgb_span = f1[:, :, :, :3].max(axis=0) - f1[:, :, :, :3].min(axis=0)
    max_diff = rgb_span.max(axis=2)
    static_1x = all_op & (max_diff <= int(tol))

    fg_counts = op.sum(axis=(1, 2))
    mean_fg = float(fg_counts.mean()) if fg_counts.size else 0.0
    static_px_1x = int(static_1x.sum())
    static_ratio = static_px_1x / max(1.0, mean_fg)

    if static_px_1x < 8 or static_ratio < float(min_static_ratio):
        return [a.copy() for a in f4_list], {
            "locked": False,
            "static_ratio": round(static_ratio, 4),
            "static_px_1x": static_px_1x,
            "before_static_l1": 0.0,
            "after_static_l1": 0.0,
        }

    # Upscale static_1x & moving_1x masks to 4x (exact repeat when integer multiple, else nearest)
    moving_1x = any_op & (~static_1x)
    if h4 % h1 == 0 and w4 % w1 == 0:
        sy, sx = h4 // h1, w4 // w1
        static_4x = np.repeat(np.repeat(static_1x, sy, axis=0), sx, axis=1)
        moving_4x = np.repeat(np.repeat(moving_1x, sy, axis=0), sx, axis=1)
    else:
        static_4x = np.array(
            Image.fromarray(static_1x.astype(np.uint8) * 255, "L").resize((w4, h4), Image.Resampling.NEAREST)
        ) >= 128
        moving_4x = np.array(
            Image.fromarray(moving_1x.astype(np.uint8) * 255, "L").resize((w4, h4), Image.Resampling.NEAREST)
        ) >= 128

    # Soft distance feather ONLY into moving regions (outer silhouette edge stays 100% locked!)
    if moving_4x.any() and feather_px > 0.0:
        dist_to_moving = distance_transform_edt(~moving_4x)
        w_static = np.where(static_4x, np.clip(dist_to_moving / float(feather_px), 0.0, 1.0), 0.0).astype(np.float32)
    else:
        w_static = static_4x.astype(np.float32)

    f4 = np.stack(f4_list, axis=0).astype(np.float32)  # (N, H4, W4, 4)
    before_l1 = _compute_static_l1(f4, static_4x)

    if agg == "mean":
        canon_4x = f4.mean(axis=0)
    elif agg == "first":
        canon_4x = f4[0]
    else:
        canon_4x = np.median(f4, axis=0)

    w_exp = w_static[:, :, None]
    out_stack = np.clip(np.rint(w_exp * canon_4x[None, :, :, :] + (1.0 - w_exp) * f4), 0.0, 255.0).astype(np.uint8)
    after_l1 = _compute_static_l1(out_stack.astype(np.float32), static_4x)

    return [out_stack[i] for i in range(n)], {
        "locked": True,
        "static_ratio": round(static_ratio, 4),
        "static_px_1x": static_px_1x,
        "before_static_l1": round(before_l1, 3),
        "after_static_l1": round(after_l1, 3),
    }


def lock_static_pixels(
    frames_1x: Sequence[Image.Image | np.ndarray],
    frames_4x: Sequence[Image.Image | np.ndarray],
    *,
    tol: int = 12,
    feather_px: float = 2.0,
    min_static_ratio: float = 0.25,
    group_size: int | None = None,
    agg: str = "median",
) -> tuple[list[Image.Image] | list[np.ndarray], dict[str, Any]]:
    """Deterministic `1x`-Mask Static-Pixel Locking.

    Computes per-pixel static mask where `1x` frames agree (`max_diff <= tol`),
    builds a canonical `4x` median reference for those static pixels, and
    composites the exact same static `4x` pixels into every frame with a soft
    `feather_px` distance feather into moving regions.

    Returns `(locked_frames, stats)` preserving PIL Image vs ndarray element type.
    """
    if len(frames_1x) != len(frames_4x):
        raise ValueError(f"Frame count mismatch: {len(frames_1x)} vs {len(frames_4x)}")
    if not frames_4x:
        return [], {
            "locked": False,
            "static_ratio": 0.0,
            "static_px_1x": 0,
            "before_static_l1": 0.0,
            "after_static_l1": 0.0,
        }

    return_pil = isinstance(frames_4x[0], Image.Image)
    arr1 = [_to_rgba_u8(im) for im in frames_1x]
    arr4 = [_to_rgba_u8(im) for im in frames_4x]

    if group_size is not None and group_size >= 2 and len(arr1) >= group_size:
        out_all: list[np.ndarray] = []
        any_locked = False
        ratios, px_tot, b_l1s, a_l1s = [], 0, [], []
        for start in range(0, len(arr1), group_size):
            g_out, g_st = _lock_group(
                arr1[start:start + group_size],
                arr4[start:start + group_size],
                tol=tol,
                feather_px=feather_px,
                min_static_ratio=min_static_ratio,
                agg=agg,
            )
            out_all.extend(g_out)
            if g_st["locked"]:
                any_locked = True
                ratios.append(g_st["static_ratio"])
                px_tot += g_st["static_px_1x"]
                b_l1s.append(g_st["before_static_l1"])
                a_l1s.append(g_st["after_static_l1"])
        stats = {
            "locked": any_locked,
            "static_ratio": round(sum(ratios) / len(ratios), 4) if ratios else 0.0,
            "static_px_1x": px_tot,
            "before_static_l1": round(sum(b_l1s) / len(b_l1s), 3) if b_l1s else 0.0,
            "after_static_l1": round(sum(a_l1s) / len(a_l1s), 3) if a_l1s else 0.0,
        }
    else:
        out_all, stats = _lock_group(
            arr1,
            arr4,
            tol=tol,
            feather_px=feather_px,
            min_static_ratio=min_static_ratio,
            agg=agg,
        )

    if return_pil:
        return [Image.fromarray(a, "RGBA") for a in out_all], stats
    return out_all, stats
