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
from scipy.ndimage import binary_dilation, binary_erosion, distance_transform_edt, label as nd_label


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

    # Use median ratio + median max_fit so a single outlier frame never shrinks the entire sheet;
    # `align_frame_to_anchor` already clamps each individual frame to fit its own slot.
    s_global = float(np.median(ratios))
    med_fit = float(np.median(max_fits))
    if s_global > med_fit * 1.04:
        s_global = med_fit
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


def _is_1x_shadow_pixel(arr1: np.ndarray) -> np.ndarray:
    """Boolean mask of 1995 DOS ground-shadow pixels in a 1x RGBA frame."""
    h = arr1.shape[0]
    r = arr1[:, :, 0].astype(np.int16)
    g = arr1[:, :, 1].astype(np.int16)
    b = arr1[:, :, 2].astype(np.int16)
    a = arr1[:, :, 3]
    ys = np.arange(h)[:, None]
    mx = np.maximum(np.maximum(r, g), b)
    return (a >= 128) & (
        ((ys >= int(h * 0.65)) & (mx < 28))
        | ((ys >= int(h * 0.60)) & (g >= r + 3) & (g >= b + 2) & (mx < 52))
    )


def is_rigid_vertical_bob_pair(
    arr1_a: np.ndarray,
    arr1_b: np.ndarray,
    *,
    tol: int = 12,
    max_dy: int = 2,
    min_shifted_match: float = 0.72,
    min_gain: float = 0.18,
) -> bool:
    """Return True if two 1x frames are virtually identical up to a rigid 1..`max_dy` px vertical bob (e.g. `mgo_196` boat)."""
    if arr1_a.shape != arr1_b.shape or arr1_a.ndim != 3 or arr1_a.shape[2] < 4:
        return False
    h, w = arr1_a.shape[:2]
    if h <= max_dy * 2 + 2 or w < 2:
        return False

    def _match_ratio(a: np.ndarray, b: np.ndarray) -> float:
        oa = a[:, :, 3] >= 128
        ob = b[:, :, 3] >= 128
        union = oa | ob
        u_cnt = int(union.sum())
        if u_cnt < 16:
            return 0.0
        rgb_ok = np.abs(a[:, :, :3].astype(np.int16) - b[:, :, :3].astype(np.int16)).max(axis=2) <= int(tol)
        same = (oa == ob) & ((~union) | rgb_ok)
        return float(same[union].mean())

    m0 = _match_ratio(arr1_a, arr1_b)
    best_shifted = 0.0
    for dy in range(-max_dy, max_dy + 1):
        if dy == 0:
            continue
        if dy > 0:
            m_dy = _match_ratio(arr1_a[:-dy], arr1_b[dy:])
        else:
            m_dy = _match_ratio(arr1_a[-dy:], arr1_b[:dy])
        if m_dy > best_shifted:
            best_shifted = m_dy
    return best_shifted >= float(min_shifted_match) and (best_shifted - m0) >= float(min_gain)


def _compute_static_l1(f4_stack: np.ndarray, static_4x: np.ndarray) -> float:
    """Mean adjacent-frame per-channel RGBA L1 diff inside `static_4x`."""
    if f4_stack.shape[0] < 2 or not static_4x.any():
        return 0.0
    vals = []
    for i in range(f4_stack.shape[0] - 1):
        diff = np.abs(f4_stack[i + 1, static_4x, :3] - f4_stack[i, static_4x, :3])
        vals.append(float(diff.mean()))
    return float(sum(vals) / len(vals)) if vals else 0.0


def _shift_rgba_u8(arr: np.ndarray, dx: int, dy: int = 0) -> np.ndarray:
    """Shift an `(H, W, 4)` RGBA array by integer `(dx, dy)` with transparent zero-fill."""
    if dx == 0 and dy == 0:
        return arr.copy()
    out = np.zeros_like(arr)
    h, w = arr.shape[:2]
    sx0, sx1 = max(0, -dx), min(w, w - dx)
    sy0, sy1 = max(0, -dy), min(h, h - dy)
    if sx1 > sx0 and sy1 > sy0:
        out[sy0 + dy : sy1 + dy, sx0 + dx : sx1 + dx] = arr[sy0:sy1, sx0:sx1]
    return out


def _frame_1x_iou(arr1: np.ndarray, arr4: np.ndarray, *, exclude_1x_shadow: bool = True) -> float:
    """Silhouette IoU of a 4x RGBA array against its 1x reference."""
    op1 = arr1[:, :, 3] >= 128
    if exclude_1x_shadow:
        op1 = op1 & (~_is_1x_shadow_pixel(arr1))
    h1, w1 = op1.shape
    h4, w4 = arr4.shape[:2]
    if h4 % h1 == 0 and w4 % w1 == 0:
        m1 = np.repeat(np.repeat(op1, h4 // h1, axis=0), w4 // w1, axis=1)
    else:
        m1 = np.array(
            Image.fromarray(op1.astype(np.uint8) * 255, "L").resize((w4, h4), Image.Resampling.NEAREST)
        ) >= 128
    m4 = arr4[:, :, 3] >= 64
    union = int((m1 | m4).sum())
    if union == 0:
        return 1.0
    return float((m1 & m4).sum()) / float(union)


def register_static_group_frames(
    f1_list: list[np.ndarray],
    f4_list: list[np.ndarray],
    static_4x: np.ndarray,
    *,
    max_dx: int = 6,
    min_gain_ratio: float = 0.20,
    max_iou_drop: float = 0.03,
    exclude_1x_shadow: bool = True,
) -> tuple[list[np.ndarray], list[int]]:
    """Rigidly register horizontal AI placement drift (`dx`, preserving `dy=0` walk-bob)
    across a same-direction static subgroup BEFORE any pixel locking.

    Picks the best 1x-IoU frame in the subgroup as the horizontal anchor so shifted
    frames snap back onto the canonical DOS position rather than drifting away.
    """
    n = len(f4_list)
    if n < 2 or max_dx <= 0 or not static_4x.any():
        return [a.copy() for a in f4_list], [0] * n

    ious = [_frame_1x_iou(f1_list[i], f4_list[i], exclude_1x_shadow=exclude_1x_shadow) for i in range(n)]
    # Pick anchor with best 1x IoU (ties favor index 0 for determinism)
    anchor_idx = max(range(n), key=lambda i: (round(ious[i], 4), -i))
    ref = f4_list[anchor_idx].astype(np.float32)
    ref_op = ref[:, :, 3] >= 64.0

    out = [a.copy() for a in f4_list]
    shifts = [0] * n
    for i in range(n):
        if i == anchor_idx:
            continue
        cur = f4_list[i]
        cur_f = cur.astype(np.float32)
        m0 = static_4x & (ref_op | (cur_f[:, :, 3] >= 64.0))
        if int(m0.sum()) < 64:
            continue
        err0 = float(np.abs(ref[m0] - cur_f[m0]).mean())
        if err0 < 6.0:
            continue
        best_err = err0
        best_dx = 0
        best_arr = cur
        for dx in range(-int(max_dx), int(max_dx) + 1):
            if dx == 0:
                continue
            cand = _shift_rgba_u8(cur, dx, 0)
            cand_f = cand.astype(np.float32)
            mc = static_4x & (ref_op | (cand_f[:, :, 3] >= 64.0))
            if int(mc.sum()) < 64:
                continue
            err = float(np.abs(ref[mc] - cand_f[mc]).mean())
            if err < best_err:
                best_err = err
                best_dx = dx
                best_arr = cand
        if best_dx != 0 and best_err <= err0 * (1.0 - float(min_gain_ratio)):
            new_iou = _frame_1x_iou(f1_list[i], best_arr, exclude_1x_shadow=exclude_1x_shadow)
            if new_iou >= ious[i] - float(max_iou_drop):
                out[i] = best_arr
                shifts[i] = best_dx
    return out, shifts


def _boundary_grad_mean(arr_f32: np.ndarray, ring_mask: np.ndarray) -> float:
    """Mean spatial RGB gradient magnitude over pixels in `ring_mask`."""
    if not ring_mask.any():
        return 0.0
    rgb = arr_f32[:, :, :3]
    gx = np.zeros(rgb.shape[:2], dtype=np.float32)
    gy = np.zeros(rgb.shape[:2], dtype=np.float32)
    gx[:, :-1] = np.abs(rgb[:, 1:] - rgb[:, :-1]).mean(axis=2)
    gy[:-1, :] = np.abs(rgb[1:, :] - rgb[:-1, :]).mean(axis=2)
    g = np.maximum(gx, gy)
    return float(g[ring_mask].mean())


def _lock_group(
    f1_list: list[np.ndarray],
    f4_list: list[np.ndarray],
    *,
    tol: int,
    feather_px: float,
    min_static_ratio: float,
    agg: str,
    exclude_1x_shadow: bool = True,
    skip_rigid_bob: bool = True,
    alpha_gate: int = 64,
    pre_register: bool = True,
    max_reg_dx: int = 6,
    edge_margin_px: int = 3,
    splice_guard: bool = True,
    min_lock_l1: float = 0.0,
) -> tuple[list[np.ndarray], dict[str, Any]]:
    n = len(f1_list)
    if n < 2:
        return [a.copy() for a in f4_list], {
            "locked": False,
            "registered": False,
            "shifts": [0] * n,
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
            "registered": False,
            "shifts": [0] * n,
            "static_ratio": 0.0,
            "static_px_1x": 0,
            "before_static_l1": 0.0,
            "after_static_l1": 0.0,
        }

    # Skip rigid-body vertical translation (e.g. bobbing boat `mgo_196` shifted 1-2px vertically)
    if skip_rigid_bob:
        for i in range(n - 1):
            if is_rigid_vertical_bob_pair(f1_list[i], f1_list[i + 1], tol=tol):
                return [a.copy() for a in f4_list], {
                    "locked": False,
                    "registered": False,
                    "shifts": [0] * n,
                    "skipped_reason": "rigid_vertical_translation",
                    "static_ratio": 0.0,
                    "static_px_1x": 0,
                    "before_static_l1": 0.0,
                    "after_static_l1": 0.0,
                }

    f1 = np.stack(f1_list, axis=0).astype(np.int16)  # (N, H1, W1, 4)
    op = f1[:, :, :, 3] >= 128
    if exclude_1x_shadow:
        sh = np.stack([_is_1x_shadow_pixel(a) for a in f1_list], axis=0)
        op_fg = op & (~sh)
    else:
        op_fg = op

    all_op = op_fg.all(axis=0)
    any_op = op_fg.any(axis=0)
    rgb_span = f1[:, :, :, :3].max(axis=0) - f1[:, :, :, :3].min(axis=0)
    max_diff = rgb_span.max(axis=2)
    static_1x = all_op & (max_diff <= int(tol))
    # Prune tiny isolated 1x static islands (<12 px) embedded inside moving regions
    # (e.g. a few overlapping skin-tone pixels inside a tilting/moving face like mgo_048/197)
    # so small moving features never get polka-dot splices stamped onto them.
    if static_1x.any() and (any_op & (~static_1x)).any():
        s_lbl, s_ncc = nd_label(static_1x, structure=np.ones((3, 3), dtype=int))
        if s_ncc > 0:
            s_counts = np.bincount(s_lbl.ravel())
            s_counts[0] = 0
            static_1x = s_counts[s_lbl] >= 12

    fg_counts = op_fg.sum(axis=(1, 2))
    mean_fg = float(fg_counts.mean()) if fg_counts.size else 0.0
    static_px_1x = int(static_1x.sum())
    static_ratio = static_px_1x / max(1.0, mean_fg)

    if static_px_1x < 8 or static_ratio < float(min_static_ratio):
        return [a.copy() for a in f4_list], {
            "locked": False,
            "registered": False,
            "shifts": [0] * n,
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

    raw_f4 = np.stack(f4_list, axis=0).astype(np.float32)
    raw_all_op = (raw_f4[:, :, :, 3] >= float(alpha_gate)).all(axis=0)
    before_l1_raw = _compute_static_l1(raw_f4, static_4x & raw_all_op) if (static_4x & raw_all_op).any() else 0.0
    if float(min_lock_l1) > 0.0 and before_l1_raw < float(min_lock_l1):
        return [a.copy() for a in f4_list], {
            "locked": False,
            "registered": False,
            "shifts": [0] * n,
            "skipped_reason": "already_stable",
            "static_ratio": round(static_ratio, 4),
            "static_px_1x": static_px_1x,
            "before_static_l1": round(before_l1_raw, 3),
            "after_static_l1": round(before_l1_raw, 3),
        }

    # Step 1: Rigidly pre-register horizontal AI placement drift BEFORE any pixel locking!
    if pre_register:
        reg_list, shifts = register_static_group_frames(
            f1_list,
            f4_list,
            static_4x,
            max_dx=max_reg_dx,
            exclude_1x_shadow=exclude_1x_shadow,
        )
    else:
        reg_list, shifts = [a.copy() for a in f4_list], [0] * n
    any_registered = any(dx != 0 for dx in shifts)

    f4 = np.stack(reg_list, axis=0).astype(np.float32)  # (N, H4, W4, 4)

    # Gate static lock on 4x alpha intersection (`alpha >= alpha_gate` across ALL frames in group)
    f4_op = f4[:, :, :, 3] >= float(alpha_gate)
    f4_all_op = f4_op.all(axis=0)
    f4_any_op = f4_op.any(axis=0)
    eff_static_4x = static_4x & f4_all_op
    if not eff_static_4x.any():
        return reg_list, {
            "locked": False,
            "registered": any_registered,
            "shifts": shifts,
            "static_ratio": round(static_ratio, 4),
            "static_px_1x": static_px_1x,
            "before_static_l1": round(before_l1_raw, 3),
            "after_static_l1": round(before_l1_raw, 3),
        }

    # Protect structural 4x silhouette-mismatch rims (e.g. hanging hair strand / cheek contour
    # where frames genuinely differ in outer silhouette, ignoring isolated 1-3px despill speckles)
    # so coarse 1x blocks never overwrite dark outer rims with shifted interior skin.
    has_outer_bg = bool((~f4_all_op).any())
    sil_diff_raw = (f4_any_op & (~f4_all_op)) & (~moving_4x)
    sil_diff = np.zeros_like(sil_diff_raw)
    if sil_diff_raw.any():
        lbl, n_cc = nd_label(sil_diff_raw, structure=np.ones((3, 3), dtype=int))
        if n_cc > 0:
            counts = np.bincount(lbl.ravel())
            counts[0] = 0
            sil_diff = counts[lbl] >= 6
    outer_rim = np.zeros_like(f4_all_op)
    if edge_margin_px > 0 and sil_diff.any():
        outer_rim = f4_all_op & binary_dilation(sil_diff, iterations=int(edge_margin_px))
        if (static_4x & f4_all_op & (~outer_rim)).sum() < max(16, int(eff_static_4x.sum() * 0.20)):
            outer_rim = np.zeros_like(f4_all_op)

    lock_core = eff_static_4x & (~outer_rim)
    if not lock_core.any():
        lock_core = eff_static_4x

    # Soft distance feather into moving regions, structural 4x silhouette-diff zones, AND outer rim
    feather_target = moving_4x | sil_diff | outer_rim
    if feather_target.any() and feather_px > 0.0:
        dist_to_moving = distance_transform_edt(~feather_target)
        w_static = np.where(
            lock_core,
            np.clip(dist_to_moving / float(feather_px), 0.0, 1.0),
            0.0,
        ).astype(np.float32)
    else:
        w_static = lock_core.astype(np.float32)

    before_l1 = before_l1_raw if before_l1_raw > 0.0 else _compute_static_l1(f4, lock_core)

    if agg == "mean":
        canon_4x = f4.mean(axis=0)
    elif agg == "first":
        canon_4x = f4[0]
    elif agg == "medoid" or (n % 2 == 0):
        # For even N (especially N=2 or N=4), NEVER average two frames via np.median!
        # Pick the best 1x-IoU frame for N==2 (or frame 0 on tie); L1 medoid for N>=4.
        if n == 2:
            ious = [_frame_1x_iou(f1_list[i], reg_list[i], exclude_1x_shadow=exclude_1x_shadow) for i in range(2)]
            best_idx = 0 if ious[0] >= ious[1] - 0.01 else 1
            canon_4x = f4[best_idx]
        else:
            pts = f4[:, lock_core, :3]  # (N, K, 3)
            best_idx = 0
            best_cost = float("inf")
            for i in range(n):
                cost = float(np.abs(pts - pts[i : i + 1]).mean())
                if cost < best_cost:
                    best_cost = cost
                    best_idx = i
            canon_4x = f4[best_idx]
    else:
        canon_4x = np.median(f4, axis=0)

    # Premultiplied RGBA feather blending so semi-transparent edges never darken!
    # When `splice_guard` is active on sprites with moving/outer boundaries, smoothly
    # attenuate per-pixel lock weight across extreme luma mismatches (>55..85 luma) so
    # an eyebrow/outline/hand pixel can never stamp a polka-dot onto smooth skin/cloth.
    w_per_frame = np.broadcast_to(w_static[None, :, :], (n, h4, w4)).copy()
    if splice_guard and feather_target.any():
        c_luma = 0.299 * canon_4x[:, :, 0] + 0.587 * canon_4x[:, :, 1] + 0.114 * canon_4x[:, :, 2]
        f_luma = 0.299 * f4[:, :, :, 0] + 0.587 * f4[:, :, :, 1] + 0.114 * f4[:, :, :, 2]
        dl = np.abs(f_luma - c_luma[None, :, :])
        feature_w = np.clip((85.0 - dl) / 30.0, 0.0, 1.0).astype(np.float32)
        w_per_frame *= feature_w

    w_exp = w_per_frame[:, :, :, None]
    a_c = canon_4x[None, :, :, 3:4] * (1.0 / 255.0)
    a_f = f4[:, :, :, 3:4] * (1.0 / 255.0)
    p_c = canon_4x[None, :, :, :3] * a_c
    p_f = f4[:, :, :, :3] * a_f

    a_out = w_exp * a_c + (1.0 - w_exp) * a_f
    p_out = w_exp * p_c + (1.0 - w_exp) * p_f
    rgb_out = np.where(a_out > 1e-4, p_out / np.maximum(a_out, 1e-4), 0.0)
    blended = np.concatenate([rgb_out, a_out * 255.0], axis=-1)
    merged = np.where(w_exp > 0.0, blended, f4)

    # Splice-tear guard: when locking against moving/outer boundaries on real sprites,
    # reject any per-frame splice that creates a sharp seam gradient jump OR flips dark
    # outline/hair pixels (<70 luma) into bright interior skin (>130 luma) near the edge.
    ring_mask = (w_static > 0.05) & (w_static < 0.95)
    near_edge = f4_all_op & (~binary_erosion(f4_all_op, iterations=max(2, int(edge_margin_px) + 2))) if has_outer_bg else np.zeros_like(f4_all_op)
    out_frames: list[np.ndarray] = []
    spliced_any = False
    splice_rejected = 0
    for i in range(n):
        cand_f = merged[i]
        reject = False
        if splice_guard and feather_target.any():
            # 1. Seam-tear gradient jump across feather boundary
            if ring_mask.any():
                g_before = _boundary_grad_mean(f4[i], ring_mask)
                g_after = _boundary_grad_mean(cand_f, ring_mask)
                if g_after > max(g_before * 1.45, g_before + 22.0):
                    reject = True
            # 2. High-contrast dark-outline/hair overwritten by bright skin near outer edge
            if not reject and (lock_core & near_edge).any():
                m_rim = lock_core & near_edge
                l_b = 0.299 * f4[i, m_rim, 0] + 0.587 * f4[i, m_rim, 1] + 0.114 * f4[i, m_rim, 2]
                l_a = 0.299 * canon_4x[m_rim, 0] + 0.587 * canon_4x[m_rim, 1] + 0.114 * canon_4x[m_rim, 2]
                flipped = ((l_b < 70.0) & (l_a > 130.0)) | ((l_b > 130.0) & (l_a < 70.0))
                if float(flipped.mean()) > 0.06 and int(flipped.sum()) >= 8:
                    reject = True
            # 3. Structural non-rigid pose/head warp disagreement even AFTER rigid registration
            # (e.g. head rotated/shifted relative to torso where >9% of static core jumps >60 luma)
            if not reject and lock_core.any():
                lc_b = 0.299 * f4[i, lock_core, 0] + 0.587 * f4[i, lock_core, 1] + 0.114 * f4[i, lock_core, 2]
                lc_a = 0.299 * canon_4x[lock_core, 0] + 0.587 * canon_4x[lock_core, 1] + 0.114 * canon_4x[lock_core, 2]
                big_jump = np.abs(lc_b - lc_a) > 60.0
                if float(big_jump.mean()) > 0.09 and int(big_jump.sum()) >= 32:
                    reject = True
        if reject:
            splice_rejected += 1
            out_frames.append(reg_list[i].copy())
        else:
            if not np.array_equal(np.clip(np.rint(cand_f), 0, 255).astype(np.uint8), reg_list[i]):
                spliced_any = True
            out_frames.append(np.clip(np.rint(cand_f), 0.0, 255.0).astype(np.uint8))

    out_stack = np.stack(out_frames, axis=0).astype(np.float32)
    after_l1 = _compute_static_l1(out_stack, lock_core)

    return out_frames, {
        "locked": bool(spliced_any or any_registered or (splice_rejected == 0)),
        "registered": any_registered,
        "shifts": shifts,
        "splice_rejected": splice_rejected,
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
    exclude_1x_shadow: bool = True,
    skip_rigid_bob: bool = True,
    alpha_gate: int = 64,
    pre_register: bool = True,
    max_reg_dx: int = 6,
    edge_margin_px: int = 3,
    splice_guard: bool = True,
    min_lock_l1: float = 0.0,
) -> tuple[list[Image.Image] | list[np.ndarray], dict[str, Any]]:
    """Deterministic `1x`-Mask Static-Pixel Locking with pre-registration & splice-tear guard.

    1. Rigidly pre-registers horizontal AI placement drift (`dx`, keeping `dy=0` walk-bob)
       against the best 1x-IoU anchor in the subgroup before any pixel blending.
    2. Protects outer `4x` silhouette rims (`edge_margin_px`) so coarse `1x` block boundaries
       cannot overwrite dark outer outlines or hair strands with shifted interior skin.
    3. Guards every per-frame splice against boundary seam gradient jumps and high-contrast
       rim flips (falling back cleanly to the rigidly registered frame when unsafe).

    Returns `(locked_frames, stats)` preserving PIL Image vs ndarray element type.
    """
    if len(frames_1x) != len(frames_4x):
        raise ValueError(f"Frame count mismatch: {len(frames_1x)} vs {len(frames_4x)}")
    if not frames_4x:
        return [], {
            "locked": False,
            "registered": False,
            "shifts": [],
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
        any_reg = False
        all_shifts: list[int] = []
        ratios, px_tot, b_l1s, a_l1s = [], 0, [], []
        for start in range(0, len(arr1), group_size):
            g_out, g_st = _lock_group(
                arr1[start:start + group_size],
                arr4[start:start + group_size],
                tol=tol,
                feather_px=feather_px,
                min_static_ratio=min_static_ratio,
                agg=agg,
                exclude_1x_shadow=exclude_1x_shadow,
                skip_rigid_bob=skip_rigid_bob,
                alpha_gate=alpha_gate,
                pre_register=pre_register,
                max_reg_dx=max_reg_dx,
                edge_margin_px=edge_margin_px,
                splice_guard=splice_guard,
                min_lock_l1=min_lock_l1,
            )
            out_all.extend(g_out)
            all_shifts.extend(g_st.get("shifts", [0] * len(g_out)))
            if g_st.get("registered"):
                any_reg = True
            if g_st["locked"]:
                any_locked = True
                ratios.append(g_st["static_ratio"])
                px_tot += g_st["static_px_1x"]
                b_l1s.append(g_st["before_static_l1"])
                a_l1s.append(g_st["after_static_l1"])
        stats = {
            "locked": any_locked,
            "registered": any_reg,
            "shifts": all_shifts,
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
            exclude_1x_shadow=exclude_1x_shadow,
            skip_rigid_bob=skip_rigid_bob,
            alpha_gate=alpha_gate,
            pre_register=pre_register,
            max_reg_dx=max_reg_dx,
            edge_margin_px=edge_margin_px,
            splice_guard=splice_guard,
            min_lock_l1=min_lock_l1,
        )

    if return_pil:
        return [Image.fromarray(a, "RGBA") for a in out_all], stats
    return out_all, stats
