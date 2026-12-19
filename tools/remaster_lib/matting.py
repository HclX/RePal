"""Adaptive background keying, 1x-guided chroma despill, Voronoi alpha-bleed & additive VFX keying.

All operations are vectorized with `numpy` and `scipy.ndimage` (no `cv2` dependency).
"""

from __future__ import annotations

from typing import Sequence

import numpy as np
from PIL import Image
from scipy.ndimage import binary_dilation, binary_erosion, distance_transform_edt, label

from .packing import embed_ref_in_cell_canvas

CHROMA_MAGENTA = (255, 0, 255)
CHROMA_GREEN = (0, 224, 80)
CHROMA_BLACK = (0, 0, 0)


def _to_rgba_arr(im: Image.Image | np.ndarray) -> tuple[np.ndarray, bool]:
    if isinstance(im, Image.Image):
        return np.array(im.convert("RGBA"), dtype=np.uint8), True
    arr = np.asarray(im)
    if arr.ndim == 2:
        rgba = np.stack([arr, arr, arr, np.full_like(arr, 255)], axis=-1).astype(np.uint8)
        return rgba, False
    if arr.shape[2] == 3:
        rgba = np.concatenate([arr, np.full(arr.shape[:2] + (1,), 255, dtype=arr.dtype)], axis=-1).astype(np.uint8)
        return rgba, False
    return arr.astype(np.uint8, copy=True), False


def _from_rgba_arr(arr: np.ndarray, was_pil: bool) -> Image.Image | np.ndarray:
    u8 = np.clip(arr, 0, 255).astype(np.uint8)
    return Image.fromarray(u8, "RGBA") if was_pil else u8


def _align_ref_to_cell(
    ref_1x: Image.Image | np.ndarray,
    w: int,
    h: int,
    *,
    ref_paste_box: tuple[int, int, int, int] | None = None,
    resample: int = Image.Resampling.NEAREST,
) -> np.ndarray:
    """Align `ref_1x` into a `(h, w, 4)` uint8 RGBA array matching the target cell.

    When `ref_paste_box` is provided, embeds `ref_1x` into the exact sub-box inside the
    padded `(w, h)` cell canvas via `embed_ref_in_cell_canvas`; otherwise resizes `ref_1x`
    directly to `(w, h)`.
    """
    if ref_paste_box is not None:
        emb = embed_ref_in_cell_canvas(ref_1x, (w, h), ref_paste_box, resample=resample)
        return np.array(emb, dtype=np.uint8)
    r1_arr, _ = _to_rgba_arr(ref_1x)
    if r1_arr.shape[:2] == (h, w):
        return r1_arr
    return np.array(Image.fromarray(r1_arr, "RGBA").resize((w, h), resample), dtype=np.uint8)


def choose_chroma_bg(
    im1: Image.Image | np.ndarray,
    frames: Sequence[Sequence[int]] | None = None,
    *,
    category: str = "mgo",
) -> tuple[tuple[int, int, int], str]:
    """Select adaptive background key (`#FF00FF`, `#00E050`, or `#000000`) from 1x foreground colors.

    - `category == "fire"` (translucent/additive spell VFX): always uses pure black `#000000`.
    - Otherwise scans foreground (`alpha >= 128`) pixels across `frames` (or full image):
      defaults to `#FF00FF` magenta; falls back to `#00E050` green if 1x contains
      magenta/purple hues (unless bright neon green is even more prevalent).
    """
    if str(category).lower() == "fire":
        return CHROMA_BLACK, "#000000"

    arr, _ = _to_rgba_arr(im1)
    h, w = arr.shape[:2]
    if frames:
        chunks = []
        for rect in frames:
            fx, fy, fw, fh = int(rect[0]), int(rect[1]), int(rect[2]), int(rect[3])
            if fw <= 0 or fh <= 0:
                continue
            sub = arr[max(0, fy):min(h, fy + fh), max(0, fx):min(w, fx + fw)]
            if sub.size:
                chunks.append(sub.reshape(-1, 4))
        pixels = np.concatenate(chunks, axis=0) if chunks else arr.reshape(-1, 4)
    else:
        pixels = arr.reshape(-1, 4)

    fg = pixels[pixels[:, 3] >= 128]
    if fg.shape[0] == 0:
        return CHROMA_MAGENTA, "#FF00FF"

    r = fg[:, 0].astype(np.int16)
    g = fg[:, 1].astype(np.int16)
    b = fg[:, 2].astype(np.int16)

    # Detect magenta / purple hues that could collide with #FF00FF keying
    mag_mask = (r > 130) & (b > 130) & (g < 130) & ((np.minimum(r, b) - g) > 35)
    # Detect vibrant green hues that could collide with #00E050 keying
    grn_mask = (g > 130) & ((g - np.maximum(r, b)) > 35)

    mag_cnt = int(mag_mask.sum())
    grn_cnt = int(grn_mask.sum())
    mag_frac = mag_cnt / float(fg.shape[0])

    if mag_cnt < 3 and mag_frac < 0.005:
        return CHROMA_MAGENTA, "#FF00FF"
    if grn_cnt < mag_cnt:
        return CHROMA_GREEN, "#00E050"
    # Both magenta and green exist: pick the strictly less colliding key
    return (CHROMA_GREEN, "#00E050") if grn_cnt <= mag_cnt else (CHROMA_MAGENTA, "#FF00FF")


def voronoi_alpha_bleed(im: Image.Image | np.ndarray, radius: int = 2) -> Image.Image | np.ndarray:
    """Fast vectorized Voronoi alpha-bleed using `scipy.ndimage.distance_transform_edt`.

    - Propagates nearest visible (`a > 0`) pixel RGB into transparent (`a == 0`)
      pixels within Euclidean distance `<= radius` (preventing both white and
      black halos under straight-alpha bilinear filtering).
    - Zeroes all transparent (`a == 0`) pixels beyond `radius` to `(0, 0, 0, 0)`
      so stale bright canvas RGB (`a0_bright`) is eliminated and lossless WebP
      compression stays compact.
    - Visible (`a > 0`) pixels are never altered.
    """
    arr, was_pil = _to_rgba_arr(im)
    a = arr[:, :, 3]
    vis = a > 0
    if not vis.any():
        return _from_rgba_arr(np.zeros_like(arr), was_pil)
    if vis.all():
        return _from_rgba_arr(arr.copy(), was_pil)

    out = arr.copy()
    if radius <= 0:
        out[~vis] = 0
        return _from_rgba_arr(out, was_pil)

    dist, indices = distance_transform_edt(~vis, return_distances=True, return_indices=True)
    ring = (~vis) & (dist <= float(radius))
    far = (~vis) & (dist > float(radius))
    if ring.any():
        out[ring, :3] = arr[indices[0][ring], indices[1][ring], :3]
        out[ring, 3] = 0
    if far.any():
        out[far] = 0
    return _from_rgba_arr(out, was_pil)


def despill_chroma_fringe(
    im4: Image.Image | np.ndarray,
    ref_1x: Image.Image | np.ndarray | None = None,
    *,
    mode: str = "auto",
    ring_width: int = 3,
    bleed_radius: int | None = None,
    ref_paste_box: tuple[int, int, int, int] | None = None,
) -> Image.Image | np.ndarray:
    """1x-silhouette-gated chroma despill for magenta (`#FF00FF`) and green (`#00E050`).

    Cleans exterior neon magenta/green fringe and stray chroma pixels outside the
    1x silhouette core WITHOUT damaging legitimate interior purple/green clothing.
    """
    arr, was_pil = _to_rgba_arr(im4)
    h, w = arr.shape[:2]
    r = arr[:, :, 0].astype(np.float32)
    g = arr[:, :, 1].astype(np.float32)
    b = arr[:, :, 2].astype(np.float32)
    a = arr[:, :, 3].astype(np.float32)

    vis = a > 0
    if not vis.any():
        return _from_rgba_arr(np.zeros_like(arr), was_pil)

    # Transition ring adjacent to transparent pixels
    trans = a < 128.0
    ring1 = vis & binary_dilation(trans, iterations=1)
    ring2 = vis & binary_dilation(trans, iterations=2) & ~ring1
    ring3 = vis & binary_dilation(trans, iterations=max(2, int(ring_width))) & ~ring1 & ~ring2
    any_ring = ring1 | ring2 | ring3

    # Build 1x-guided interior protection masks (if ref_1x is available)
    protect_mag = np.zeros((h, w), dtype=bool)
    protect_grn = np.zeros((h, w), dtype=bool)
    outside_ref = np.zeros((h, w), dtype=bool)
    if ref_1x is not None:
        r1_up = _align_ref_to_cell(
            ref_1x, w, h, ref_paste_box=ref_paste_box, resample=Image.Resampling.NEAREST
        ).astype(np.int16)
        sil_1x = r1_up[:, :, 3] >= 128
        if sil_1x.any():
            inner_1x = binary_erosion(sil_1x, iterations=2)
            outside_ref = ~binary_dilation(sil_1x, iterations=4)
            r1, g1, b1 = r1_up[:, :, 0], r1_up[:, :, 1], r1_up[:, :, 2]
            # Protect interior pixels where 1x genuinely contains purple/magenta or green
            ref_has_mag = inner_1x & (((r1 + b1) * 0.5 - g1) > 18) & (r1 > 60) & (b1 > 60)
            ref_has_grn = inner_1x & ((g1 - np.maximum(r1, b1)) > 18) & (g1 > 60)
            protect_mag = binary_dilation(ref_has_mag, iterations=2) & inner_1x
            protect_grn = binary_dilation(ref_has_grn, iterations=2) & inner_1x

    do_mag = mode in ("auto", "magenta", "both")
    do_grn = mode in ("auto", "green", "both")

    out_r, out_g, out_b, out_a = r.copy(), g.copy(), b.copy(), a.copy()

    if do_mag:
        mag_dom = np.minimum(out_r, out_b) - out_g
        mag_avg_dom = 0.5 * (out_r + out_b) - out_g
        # 1. Remove unmistakable neon chroma-key magenta pixels on rim or outside 1x core
        neon_mag = (
            (mag_avg_dom > 65.0)
            & (out_r > 160.0)
            & (out_b > 160.0)
            & (out_g < 130.0)
            & (~protect_mag)
            & (any_ring | outside_ref)
        )
        out_a[neon_mag] = 0.0

        # 2. Soft alpha feather on ring1 / ring2 for pink-magenta spill
        rim1_m = ring1 & (~protect_mag) & (mag_dom > 24.0) & (np.abs(out_r - out_b) < 60.0)
        t1 = np.clip((mag_dom - 20.0) / 70.0, 0.0, 1.0)
        out_a = np.where(rim1_m, np.clip(out_a * (1.0 - t1), 0.0, 255.0), out_a)

        rim2_m = ring2 & (~protect_mag) & (mag_dom > 42.0) & (np.abs(out_r - out_b) < 55.0)
        t2 = np.clip((mag_dom - 38.0) / 75.0, 0.0, 0.75)
        out_a = np.where(rim2_m, np.clip(out_a * (1.0 - t2), 0.0, 255.0), out_a)

        # 3. Subtract magenta spill from R and B on border rings (never boost G)
        for ring, strength in ((ring1, 1.0), (ring2, 0.90), (ring3, 0.70)):
            m_excess = np.minimum(out_r, out_b) - out_g
            target = ring & (~protect_mag) & (m_excess > 8.0) & (np.abs(out_r - out_b) < 85.0)
            spill = np.where(target, m_excess * strength, 0.0)
            out_r = np.clip(out_r - spill, 0.0, 255.0)
            out_b = np.clip(out_b - spill, 0.0, 255.0)

    if do_grn:
        grn_dom = out_g - np.maximum(out_r, out_b)
        neon_grn = (
            (grn_dom > 65.0)
            & (out_g > 160.0)
            & (~protect_grn)
            & (any_ring | outside_ref)
        )
        out_a[neon_grn] = 0.0

        rim1_g = ring1 & (~protect_grn) & (grn_dom > 28.0) & (out_g > 110.0)
        t1g = np.clip((grn_dom - 24.0) / 70.0, 0.0, 1.0)
        out_a = np.where(rim1_g, np.clip(out_a * (1.0 - t1g), 0.0, 255.0), out_a)

        for ring, strength in ((ring1, 1.0), (ring2, 0.90), (ring3, 0.70)):
            g_excess = out_g - np.maximum(out_r, out_b)
            target = ring & (~protect_grn) & (g_excess > 10.0) & (out_g > 90.0)
            spill = np.where(target, g_excess * strength, 0.0)
            out_g = np.clip(out_g - spill, 0.0, 255.0)

    inv = out_a < 10.0
    out_r[inv] = 0.0
    out_g[inv] = 0.0
    out_b[inv] = 0.0
    out_a[inv] = 0.0

    res = np.stack([out_r, out_g, out_b, out_a], axis=-1)
    u8 = np.clip(np.rint(res), 0, 255).astype(np.uint8)
    if bleed_radius is not None:
        u8 = voronoi_alpha_bleed(u8, radius=bleed_radius)
    return _from_rgba_arr(u8, was_pil)


def key_additive_black(
    im: Image.Image | np.ndarray,
    *,
    black_floor: float = 12.0,
    gamma: float = 0.85,
    ref_1x: Image.Image | np.ndarray | None = None,
    bleed_radius: int = 2,
    ref_paste_box: tuple[int, int, int, int] | None = None,
) -> Image.Image | np.ndarray:
    """Black-background luminance-to-alpha keying for translucent `fire/` spell VFX.

    Uses peak RGB intensity `max(R, G, B)` so saturated red/blue/gold flames stay
    vivid instead of losing alpha, un-premultiplies RGB from black so translucent
    glows don't darken under straight-alpha compositing, and finishes with
    `voronoi_alpha_bleed`.
    """
    arr, was_pil = _to_rgba_arr(im)
    h, w = arr.shape[:2]
    rgb = arr[:, :, :3].astype(np.float32)

    peak = rgb.max(axis=2)
    denom = max(1.0, 255.0 - float(black_floor))
    alpha_f = np.clip((peak - float(black_floor)) / denom, 0.0, 1.0)
    if gamma != 1.0:
        alpha_f = np.power(alpha_f, float(gamma))

    # Optional gentle suppression of faint background haze far outside 1x VFX silhouette
    if ref_1x is not None:
        r1_up = _align_ref_to_cell(
            ref_1x, w, h, ref_paste_box=ref_paste_box, resample=Image.Resampling.NEAREST
        )
        sil_1x = r1_up[:, :, 3] >= 32
        if sil_1x.any():
            far_bg = ~binary_dilation(sil_1x, iterations=14)
            # Only suppress faint noise far outside the effect; preserve bright legitimate sparks
            faint_far = far_bg & (peak < 48.0)
            alpha_f[faint_far] = 0.0

    # Un-premultiply RGB from black background (clamped safe divisor)
    a_safe = np.maximum(alpha_f, 0.15)[:, :, None]
    rgb_clean = np.clip(rgb / a_safe, 0.0, 255.0)
    alpha_u8 = np.clip(np.rint(alpha_f * 255.0), 0, 255)
    inv = alpha_u8 < 4
    rgb_clean[inv] = 0.0
    alpha_u8[inv] = 0

    out = np.zeros((h, w, 4), dtype=np.uint8)
    out[:, :, :3] = np.clip(np.rint(rgb_clean), 0, 255).astype(np.uint8)
    out[:, :, 3] = alpha_u8.astype(np.uint8)
    out = voronoi_alpha_bleed(out, radius=bleed_radius)
    return _from_rgba_arr(out, was_pil)


def sample_corner_bg(
    arr: np.ndarray,
    expected_bg: tuple[int, int, int],
) -> tuple[int, int, int]:
    """Estimate actual cell background RGB from border corners matching `expected_bg`."""
    h, w = arr.shape[:2]
    ix = max(0, min(2, w // 8))
    iy = max(0, min(2, h // 8))
    pts = [
        arr[iy, ix, :3],
        arr[iy, max(0, w - 1 - ix), :3],
        arr[max(0, h - 1 - iy), ix, :3],
        arr[max(0, h - 1 - iy), max(0, w - 1 - ix), :3],
    ]
    exp = np.array(expected_bg, dtype=np.float32)
    good = [p for p in pts if float(np.linalg.norm(p.astype(np.float32) - exp)) < 95.0]
    if not good:
        return int(expected_bg[0]), int(expected_bg[1]), int(expected_bg[2])
    med = np.median(np.stack(good, axis=0), axis=0)
    return int(round(med[0])), int(round(med[1])), int(round(med[2]))


def chroma_key_cell(
    cell_im: Image.Image | np.ndarray,
    bg_rgb: tuple[int, int, int] = CHROMA_MAGENTA,
    ref_1x: Image.Image | np.ndarray | None = None,
    *,
    bleed_radius: int = 2,
    ref_paste_box: tuple[int, int, int, int] | None = None,
) -> Image.Image:
    """Vectorized chroma-key + 1x-guided despill + Voronoi alpha-bleed for a single AI cell.

    Supports `#FF00FF` magenta, `#00E050` green, and `#000000` black additive VFX.
    When `ref_paste_box=(px, py, pw, ph)` is provided, embeds `ref_1x` into the cell
    canvas at that exact sub-box instead of stretching it across the padded cell.
    """
    arr, _ = _to_rgba_arr(cell_im)
    h, w = arr.shape[:2]

    # Additive black VFX path
    if max(bg_rgb) < 20:
        keyed = key_additive_black(
            arr, ref_1x=ref_1x, bleed_radius=bleed_radius, ref_paste_box=ref_paste_box
        )
        return Image.fromarray(keyed, "RGBA")

    cbg_r, cbg_g, cbg_b = sample_corner_bg(arr, bg_rgb)
    is_magenta = cbg_r > 150 and cbg_b > 150 and ((cbg_r + cbg_b) // 2) > cbg_g + 35
    is_green = cbg_g > 150 and cbg_g > cbg_r + 45 and cbg_g > cbg_b + 35

    r = arr[:, :, 0].astype(np.float32)
    g = arr[:, :, 1].astype(np.float32)
    b = arr[:, :, 2].astype(np.float32)

    if is_magenta or is_green:
        l1 = np.abs(r - cbg_r) + np.abs(g - cbg_g) + np.abs(b - cbg_b)
        dom = (0.5 * (r + b) - g) if is_magenta else (g - np.maximum(r, b))
        ext_cand = ((l1 < 150.0) & (dom > 25.0)) | ((dom > 45.0) & (l1 < 240.0))

        # Keep only background components connected to cell perimeter
        lbl, n_cc = label(ext_cand)
        is_bg = np.zeros((h, w), dtype=bool)
        if n_cc > 0:
            border_ids = set(np.unique(lbl[0, :])) | set(np.unique(lbl[-1, :])) | set(np.unique(lbl[:, 0])) | set(np.unique(lbl[:, -1]))
            border_ids.discard(0)
            if border_ids:
                is_bg = np.isin(lbl, list(border_ids))

        # Enclosed interior chroma gaps (e.g. between arms/legs), protected by 1x core if given
        if is_magenta:
            strict_hole = (r > g + 50.0) & (b > g + 50.0) & (dom > 60.0) & (l1 < 140.0)
        else:
            strict_hole = (l1 < 110.0) & (dom > 90.0)
        if ref_1x is not None:
            r1_up = _align_ref_to_cell(
                ref_1x, w, h, ref_paste_box=ref_paste_box, resample=Image.Resampling.NEAREST
            )
            sil_1x = r1_up[:, :, 3] >= 128
            # Don't punch holes inside 1x opaque interior that actually has matching hue
            strict_hole &= ~binary_erosion(sil_1x, iterations=2)
        is_bg |= strict_hole

        out_r, out_g, out_b = r.copy(), g.copy(), b.copy()
        out_a = np.where(is_bg, 0.0, 255.0).astype(np.float32)

        # 2px transition ring un-premultiply against actual sampled cell bg
        adj_bg = (~is_bg) & binary_dilation(is_bg, iterations=2)
        if adj_bg.any():
            kill = adj_bg & (dom > 32.0) & (l1 < 240.0)
            out_a[kill] = 0.0
            rem = adj_bg & (~kill)
            a_f = np.clip((l1 - 135.0) / 135.0, 0.0, 1.0)
            low = rem & (a_f < 0.10)
            out_a[low] = 0.0
            blend = rem & (a_f >= 0.10)
            if blend.any():
                af = a_f[blend]
                or_r, or_g, or_b = r[blend], g[blend], b[blend]
                nr = np.clip((or_r - (1.0 - af) * cbg_r) / af, 0.0, 255.0)
                ng = np.clip((or_g - (1.0 - af) * cbg_g) / af, 0.0, 255.0)
                nb = np.clip((or_b - (1.0 - af) * cbg_b) / af, 0.0, 255.0)
                if is_magenta:
                    ng = np.minimum(ng, or_g)
                    cap = np.minimum(255.0, ng + 10.0)
                    over = (nr > cap) & (nb > cap)
                    spill = np.where(over, 0.5 * (nr + nb) - cap, 0.0)
                    nr = np.maximum(0.0, nr - spill)
                    nb = np.maximum(0.0, nb - spill)
                else:
                    nr = np.minimum(nr, or_r)
                    nb = np.minimum(nb, or_b)
                    cap = np.minimum(255.0, np.maximum(nr, nb) + 10.0)
                    ng = np.minimum(ng, cap)
                out_r[blend] = nr
                out_g[blend] = ng
                out_b[blend] = nb
                out_a[blend] = np.clip(np.rint(af * 255.0), 0.0, 255.0)

        out = np.stack([out_r, out_g, out_b, out_a], axis=-1)
        u8 = np.clip(np.rint(out), 0, 255).astype(np.uint8)
        mode = "magenta" if is_magenta else "green"
        u8 = despill_chroma_fringe(
            u8,
            ref_1x=ref_1x,
            mode=mode,
            ring_width=3,
            bleed_radius=bleed_radius,
            ref_paste_box=ref_paste_box,
        )
        return Image.fromarray(u8, "RGBA")

    # Generic slate / non-chroma background fallback
    dist = np.sqrt((r - cbg_r) ** 2 + (g - cbg_g) ** 2 + (b - cbg_b) ** 2)
    raw_a = np.clip((dist - 13.0) / 20.0, 0.0, 1.0)
    if ref_1x is not None:
        r1_arr, _ = _to_rgba_arr(ref_1x)
        r1_bin = np.zeros_like(r1_arr)
        r1_bin[:, :, 3] = np.where(r1_arr[:, :, 3] >= 128, 255, 0).astype(np.uint8)
        r1_up = _align_ref_to_cell(
            r1_bin, w, h, ref_paste_box=ref_paste_box, resample=Image.Resampling.BILINEAR
        )
        sil_4x = r1_up[:, :, 3] > 96
        if sil_4x.any():
            raw_a[~binary_dilation(sil_4x, iterations=6)] = 0.0
            raw_a[binary_erosion(sil_4x, iterations=2)] = 1.0
    rgb_clean = arr[:, :, :3].astype(np.float32)
    edge = (raw_a > 0.08) & (raw_a < 0.95)
    if edge.any():
        bg_vec = np.array([cbg_r, cbg_g, cbg_b], dtype=np.float32)
        a_safe = np.maximum(0.25, raw_a[edge])[:, None]
        rgb_clean[edge] = np.clip((rgb_clean[edge] - (1.0 - a_safe) * bg_vec[None, :]) / a_safe, 0.0, 255.0)
    out = np.zeros((h, w, 4), dtype=np.uint8)
    out[:, :, :3] = np.clip(np.rint(rgb_clean), 0, 255).astype(np.uint8)
    out[:, :, 3] = np.clip(np.rint(raw_a * 255.0), 0, 255).astype(np.uint8)
    out = voronoi_alpha_bleed(out, radius=bleed_radius)
    return Image.fromarray(out, "RGBA")
