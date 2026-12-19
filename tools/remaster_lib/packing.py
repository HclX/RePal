"""Native-aspect sheet packing, grid-shift detection, trim & split-atlas helpers.

Canonical invariants:
- Native landscape sheet aspect is `43:24` (`1376x768`, half-box `688x384`).
- 12-frame directional character sprites ALWAYS enforce `cols % 3 == 0` so no
  3-frame directional triplet `[3d, 3d+1, 3d+2]` ever splits across rows
  (prevents back-of-head face/headband bleed, `docs/HD_REMASTER_METHODOLOGY.md` §6.2).
- Full `"trim": [[ox, oy, orig_w, orig_h], ...]` logical coordinate support for
  trim-packed sparse atlases (`mgo_259`, `mgo_516`, etc.).
- Transparent split-atlas helpers for `ui/rgm/rgm_XXX_*.webp` and
  `ui/ball/ball_XXX_*.webp`.
"""

from __future__ import annotations

import json
import math
import os
from pathlib import Path
import tempfile
from typing import Any, Sequence

import numpy as np
from PIL import Image, ImageDraw

NATIVE_W = 1376
NATIVE_H = 768
BOX_W = 688
BOX_H = 384
NATIVE_ASPECT = NATIVE_W / float(NATIVE_H)  # 43 / 24 = 1.791666...


def choose_grid(
    n: int,
    cell_w: int,
    cell_h: int,
    *,
    target_aspect: float = NATIVE_ASPECT,
    directional_12: bool | None = None,
    require_cols_mult: int | None = None,
) -> tuple[int, int]:
    """Choose `(cols, rows)` minimizing aspect error against `target_aspect`.

    When `directional_12` is True — or automatically when `directional_12 is None`
    and `n == 12` — enforces `cols % 3 == 0` so each 3-frame directional walk
    triplet sits contiguously on the same row.
    """
    n = max(1, int(n))
    cw = max(1, int(cell_w))
    ch = max(1, int(cell_h))

    mult = require_cols_mult
    if mult is None and (directional_12 is True or (directional_12 is None and n == 12)):
        mult = 3

    candidates = list(range(1, n + 1))
    if mult is not None and mult > 1:
        filtered = [c for c in candidates if c % mult == 0]
        if filtered:
            candidates = filtered

    best = (candidates[-1], (n + candidates[-1] - 1) // candidates[-1])
    best_cost = math.inf
    for cols in candidates:
        rows = (n + cols - 1) // cols
        ar = (cols * cw) / float(rows * ch)
        # Log-aspect error is symmetric between too-wide and too-tall; mild empty-slot penalty
        ar_err = abs(math.log(max(1e-6, ar) / max(1e-6, target_aspect)))
        waste = (cols * rows - n) / float(cols * rows)
        cost = ar_err + 0.12 * waste
        if cost < best_cost:
            best_cost = cost
            best = (cols, rows)
    return best


def rgb_to_hex(rgb: Sequence[int]) -> str:
    return f"#{int(rgb[0]):02X}{int(rgb[1]):02X}{int(rgb[2]):02X}"


def pack_native_sheet(
    frames: Sequence[Image.Image],
    *,
    bg_rgb: tuple[int, int, int] = (255, 0, 255),
    target_size: tuple[int, int] = (NATIVE_W, NATIVE_H),
    directional_12: bool | None = None,
    require_cols_mult: int | None = None,
    pad: int = 16,
    upscale_1x: int = 4,
    fit_to_target: bool = True,
    draw_dividers: bool = False,
    divider_rgb: tuple[int, int, int] | None = None,
) -> tuple[Image.Image, dict[str, Any]]:
    """Pack `frames` onto a canonical native-aspect (`1376x768`) sheet.

    Every frame is upscaled uniformly (nearest-neighbor) so relative frame sizes
    and proportions stay exact across the sheet. When `fit_to_target=True`, the
    output canvas is exact `target_size` (`1376x768`, 43:24) with uniform cells.
    """
    n = len(frames)
    if n == 0:
        raise ValueError("Cannot pack an empty frame list")

    max_fw = max((max(1, im.width) for im in frames), default=1)
    max_fh = max((max(1, im.height) for im in frames), default=1)
    est_cw = max_fw * upscale_1x + pad * 2
    est_ch = max_fh * upscale_1x + pad * 2

    tw, th = int(target_size[0]), int(target_size[1])
    target_ar = tw / float(max(1, th))
    cols, rows = choose_grid(
        n,
        est_cw,
        est_ch,
        target_aspect=target_ar,
        directional_12=directional_12,
        require_cols_mult=require_cols_mult,
    )

    if fit_to_target:
        canvas_w, canvas_h = tw, th
        cell_w = canvas_w // cols
        cell_h = canvas_h // rows
        eff_pad = min(pad, max(4, min(cell_w, cell_h) // 10))
        avail_w = max(1, cell_w - eff_pad * 2)
        avail_h = max(1, cell_h - eff_pad * 2)
        scale = min(float(upscale_1x), avail_w / float(max_fw), avail_h / float(max_fh))
        # Prefer integer scale >= 1 when it uses >= 60% of available space
        if scale >= 1.0 and int(scale) >= 1 and (int(scale) / scale) >= 0.72:
            scale = float(int(scale))
    else:
        scale = float(upscale_1x)
        cell_w = int(round(max_fw * scale)) + pad * 2
        cell_h = int(round(max_fh * scale)) + pad * 2
        canvas_w = cols * cell_w
        canvas_h = rows * cell_h

    sheet = Image.new("RGBA", (canvas_w, canvas_h), (int(bg_rgb[0]), int(bg_rgb[1]), int(bg_rgb[2]), 255))
    if draw_dividers:
        dcol = divider_rgb if divider_rgb is not None else (
            max(0, bg_rgb[0] - 12),
            max(0, bg_rgb[1] - 16),
            max(0, bg_rgb[2] - 18),
        )
        draw = ImageDraw.Draw(sheet)
        for c in range(1, cols):
            draw.line([(c * cell_w, 0), (c * cell_w, canvas_h)], fill=(*dcol, 255), width=2)
        for r in range(1, rows):
            draw.line([(0, r * cell_h), (canvas_w, r * cell_h)], fill=(*dcol, 255), width=2)

    cells: list[dict[str, Any]] = []
    for idx, im in enumerate(frames):
        col = idx % cols
        row = idx // cols
        cx0 = col * cell_w
        cy0 = row * cell_h
        fw, fh = im.width, im.height
        pw = max(1, min(cell_w - 2, int(round(fw * scale))))
        ph = max(1, min(cell_h - 2, int(round(fh * scale))))
        ox = cx0 + (cell_w - pw) // 2
        oy = cy0 + (cell_h - ph) // 2

        rgba = im.convert("RGBA")
        up = rgba.resize((pw, ph), Image.Resampling.NEAREST)
        # Hard-composite opaque pixels onto solid chroma bg so 1x semi-alpha never fringes
        up_arr = np.array(up, dtype=np.uint8)
        sheet_arr = np.array(sheet.crop((ox, oy, ox + pw, oy + ph)), dtype=np.uint8)
        op = up_arr[:, :, 3] >= 128
        sheet_arr[op, :3] = up_arr[op, :3]
        sheet_arr[op, 3] = 255
        sheet.paste(Image.fromarray(sheet_arr, "RGBA"), (ox, oy))

        cells.append({
            "frame": idx,
            "col": col,
            "row": row,
            "cell_box": [cx0, cy0, cell_w, cell_h],
            "paste_box": [ox, oy, pw, ph],
            "src_size": [fw, fh],
        })

    layout = {
        "cols": cols,
        "rows": rows,
        "cell_w": cell_w,
        "cell_h": cell_h,
        "canvas_w": canvas_w,
        "canvas_h": canvas_h,
        "scale": round(scale, 4),
        "bg_rgb": [int(bg_rgb[0]), int(bg_rgb[1]), int(bg_rgb[2])],
        "bg_hex": rgb_to_hex(bg_rgb),
        "cells": cells,
    }
    return sheet.convert("RGB"), layout


def pad_to_native_aspect(
    im: Image.Image,
    target_size: tuple[int, int] = (NATIVE_W, NATIVE_H),
    bg_rgb: tuple[int, int, int] = (0, 0, 0),
    resample: int = Image.Resampling.NEAREST,
) -> tuple[Image.Image, tuple[int, int, int, int]]:
    """Aspect-preserving scale & center-pad `im` into native `1376x768` (43:24).

    Returns `(padded_rgb_image, content_box)` where `content_box = (ox, oy, tw, th)`.
    """
    cw, ch = int(target_size[0]), int(target_size[1])
    src = im.convert("RGB")
    scale = min(cw / float(max(1, src.width)), ch / float(max(1, src.height)))
    tw = max(1, min(cw, int(round(src.width * scale))))
    th = max(1, min(ch, int(round(src.height * scale))))
    resized = src.resize((tw, th), resample)
    canvas = Image.new("RGB", (cw, ch), bg_rgb)
    ox = (cw - tw) // 2
    oy = (ch - th) // 2
    canvas.paste(resized, (ox, oy))
    return canvas, (ox, oy, tw, th)


def unpad_from_native_aspect(
    ai_im: Image.Image,
    content_box: tuple[int, int, int, int],
    out_size: tuple[int, int] = (1280, 800),
    src_canvas_size: tuple[int, int] = (NATIVE_W, NATIVE_H),
) -> Image.Image:
    """Inverse of `pad_to_native_aspect`: crop `content_box` and Lanczos-resize to `out_size`."""
    rgb = ai_im.convert("RGB")
    sx = rgb.width / float(max(1, src_canvas_size[0]))
    sy = rgb.height / float(max(1, src_canvas_size[1]))
    ox, oy, tw, th = content_box
    x0 = max(0, min(rgb.width - 1, int(round(ox * sx))))
    y0 = max(0, min(rgb.height - 1, int(round(oy * sy))))
    x1 = max(x0 + 1, min(rgb.width, int(round((ox + tw) * sx))))
    y1 = max(y0 + 1, min(rgb.height, int(round((oy + th) * sy))))
    cropped = rgb.crop((x0, y0, x1, y1))
    return cropped.resize((int(out_size[0]), int(out_size[1])), Image.Resampling.LANCZOS)


def embed_ref_in_cell_canvas(
    ref_1x: Image.Image | np.ndarray,
    cell_size: tuple[int, int],
    paste_box: tuple[int, int, int, int],
    *,
    resample: int = Image.Resampling.NEAREST,
) -> Image.Image:
    """Embed a tight `ref_1x` crop into a transparent `cell_size=(w, h)` canvas at `paste_box=(px, py, pw, ph)`.

    Prevents tight 1x crops from stretching across padded grid cells during matting,
    while clamping/clipping cleanly when `paste_box` partially overhangs cell borders.
    """
    cw = max(1, int(cell_size[0]))
    ch = max(1, int(cell_size[1]))
    px, py, pw, ph = int(paste_box[0]), int(paste_box[1]), int(paste_box[2]), int(paste_box[3])
    canvas = Image.new("RGBA", (cw, ch), (0, 0, 0, 0))
    if pw <= 0 or ph <= 0:
        return canvas

    if isinstance(ref_1x, Image.Image):
        src = ref_1x.convert("RGBA")
    else:
        arr = np.asarray(ref_1x)
        if arr.ndim == 2:
            rgba = np.stack([arr, arr, arr, np.full_like(arr, 255)], axis=-1).astype(np.uint8)
        elif arr.ndim == 3 and arr.shape[2] == 3:
            rgba = np.concatenate([arr, np.full(arr.shape[:2] + (1,), 255, dtype=arr.dtype)], axis=-1).astype(np.uint8)
        else:
            rgba = arr.astype(np.uint8, copy=False)
        src = Image.fromarray(rgba, "RGBA")

    if src.width <= 0 or src.height <= 0:
        return canvas

    resized = src if src.size == (pw, ph) else src.resize((pw, ph), resample)
    dx0 = max(0, px)
    dy0 = max(0, py)
    dx1 = min(cw, px + pw)
    dy1 = min(ch, py + ph)
    if dx1 <= dx0 or dy1 <= dy0:
        return canvas

    sx0 = dx0 - px
    sy0 = dy0 - py
    sx1 = sx0 + (dx1 - dx0)
    sy1 = sy0 + (dy1 - dy0)
    canvas.paste(resized.crop((sx0, sy0, sx1, sy1)), (dx0, dy0))
    return canvas


def find_best_grid_offset(
    ai_sheet: Image.Image | np.ndarray,
    cell_boxes: Sequence[tuple[int, int, int, int]],
    ref_masks: Sequence[np.ndarray],
    *,
    bg_rgb: tuple[int, int, int] = (255, 0, 255),
    max_shift: int = 16,
    step: int = 2,
    min_gain: float = 0.015,
) -> tuple[int, int]:
    """Detect global `(dx, dy)` grid shift of `ai_sheet` against 1x silhouettes.

    For each cell `i`, `cell_boxes[i] = (ox, oy, w, h)` is the expected paste box
    of `ref_masks[i]` (boolean `(h, w)` foreground mask upscaled from 1x).
    A positive returned `(dx, dy)` means AI content shifted right/down by `(dx, dy)`,
    so slicing should read from `(ox + dx, oy + dy)`.
    """
    arr = np.array(ai_sheet.convert("RGB"), dtype=np.float32) if isinstance(ai_sheet, Image.Image) else np.asarray(ai_sheet, dtype=np.float32)[..., :3]
    sh, sw = arr.shape[:2]
    bg = np.array(bg_rgb, dtype=np.float32)

    # Foreground mask of AI sheet via Euclidean distance from background key
    dist = np.linalg.norm(arr - bg[None, None, :], axis=2)
    is_black = max(bg_rgb) < 20
    ai_fg = (arr.max(axis=2) > 22.0) if is_black else (dist > 42.0)

    # Build expected sheet-level reference mask
    ref_canvas = np.zeros((sh, sw), dtype=bool)
    for (ox, oy, bw, bh), mask in zip(cell_boxes, ref_masks):
        if bw <= 0 or bh <= 0 or mask is None:
            continue
        m_bool = np.asarray(mask, dtype=bool)
        if m_bool.shape != (bh, bw):
            m_img = Image.fromarray((m_bool.astype(np.uint8) * 255), "L").resize((bw, bh), Image.Resampling.NEAREST)
            m_bool = np.array(m_img) >= 128
        x0, y0 = max(0, int(ox)), max(0, int(oy))
        x1, y1 = min(sw, int(ox + bw)), min(sh, int(oy + bh))
        if x1 > x0 and y1 > y0:
            ref_canvas[y0:y1, x0:x1] |= m_bool[y0 - int(oy):y1 - int(oy), x0 - int(ox):x1 - int(ox)]

    ref_area = int(ref_canvas.sum())
    if ref_area < 16 or int(ai_fg.sum()) < 16:
        return 0, 0

    def _eval(dx: int, dy: int) -> float:
        # Compare ref_canvas[y, x] with ai_fg[y + dy, x + dx]
        ry0, ry1 = max(0, -dy), min(sh, sh - dy)
        rx0, rx1 = max(0, -dx), min(sw, sw - dx)
        ay0, ay1 = ry0 + dy, ry1 + dy
        ax0, ax1 = rx0 + dx, rx1 + dx
        if ry1 <= ry0 or rx1 <= rx0:
            return 0.0
        r_sub = ref_canvas[ry0:ry1, rx0:rx1]
        a_sub = ai_fg[ay0:ay1, ax0:ax1]
        inter = int((r_sub & a_sub).sum())
        union = int((r_sub | a_sub).sum())
        return inter / float(max(1, union))

    zero_iou = _eval(0, 0)
    best_iou = zero_iou
    best_dx, best_dy = 0, 0
    step_i = max(1, int(step))
    for dy in range(-max_shift, max_shift + 1, step_i):
        for dx in range(-max_shift, max_shift + 1, step_i):
            iou = _eval(dx, dy)
            if iou > best_iou:
                best_iou, best_dx, best_dy = iou, dx, dy

    if step_i > 1:
        cx, cy = best_dx, best_dy
        for dy in range(max(-max_shift, cy - step_i), min(max_shift, cy + step_i) + 1):
            for dx in range(max(-max_shift, cx - step_i), min(max_shift, cx + step_i) + 1):
                iou = _eval(dx, dy)
                if iou > best_iou:
                    best_iou, best_dx, best_dy = iou, dx, dy

    if best_iou - zero_iou < min_gain:
        return 0, 0
    return best_dx, best_dy


# ---------------------------------------------------------------------------
# Atlas Scale & `"trim": [[ox, oy, orig_w, orig_h], ...]` Helpers
# ---------------------------------------------------------------------------

def detect_atlas_scale(img: Image.Image | np.ndarray, meta: dict[str, Any]) -> int:
    """Auto-detect integer atlas scale factor (e.g. 1, 2, or 4) from image vs `meta['w']`."""
    iw = img.width if isinstance(img, Image.Image) else int(img.shape[1])
    mw = max(1, int(meta.get("w") or iw))
    return max(1, int(round(iw / float(mw))))


def get_frame_rect(meta: dict[str, Any], frame_idx: int) -> tuple[int, int, int, int]:
    f = meta["frames"][frame_idx]
    if isinstance(f, dict):
        return int(f["x"]), int(f["y"]), int(f["w"]), int(f["h"])
    return int(f[0]), int(f[1]), int(f[2]), int(f[3])


def get_frame_trim(meta: dict[str, Any], frame_idx: int) -> tuple[int, int, int, int]:
    """Return `(ox, oy, orig_w, orig_h)` in 1x logical pixels for `frame_idx`.

    Falls back to `(0, 0, fw, fh)` when the atlas does not use `"trim"`.
    """
    _, _, fw, fh = get_frame_rect(meta, frame_idx)
    trims = meta.get("trim")
    if isinstance(trims, list) and 0 <= frame_idx < len(trims):
        t = trims[frame_idx]
        if isinstance(t, (list, tuple)) and len(t) >= 4:
            return int(t[0]), int(t[1]), int(t[2]), int(t[3])
    return 0, 0, fw, fh


def extract_logical_frame(
    img: Image.Image,
    meta: dict[str, Any],
    frame_idx: int,
    scale: int | None = None,
) -> Image.Image:
    """Extract frame `frame_idx` reconstructed into its full logical `(orig_w*s, orig_h*s)` RGBA canvas.

    Automatically honors `"trim": [[ox, oy, orig_w, orig_h], ...]` when present.
    """
    s = detect_atlas_scale(img, meta) if scale is None else int(scale)
    fx, fy, fw, fh = get_frame_rect(meta, frame_idx)
    ox, oy, ow, oh = get_frame_trim(meta, frame_idx)
    if ow <= 0 or oh <= 0:
        return Image.new("RGBA", (0, 0), (0, 0, 0, 0))
    rgba = img.convert("RGBA") if img.mode != "RGBA" else img
    if fw <= 0 or fh <= 0:
        return Image.new("RGBA", (ow * s, oh * s), (0, 0, 0, 0))
    crop = rgba.crop((fx * s, fy * s, (fx + fw) * s, (fy + fh) * s))
    if ox == 0 and oy == 0 and ow == fw and oh == fh:
        return crop
    canvas = Image.new("RGBA", (ow * s, oh * s), (0, 0, 0, 0))
    canvas.paste(crop, (ox * s, oy * s))
    return canvas


def extract_all_logical_frames(
    img: Image.Image,
    meta: dict[str, Any],
    scale: int | None = None,
) -> list[Image.Image]:
    s = detect_atlas_scale(img, meta) if scale is None else int(scale)
    return [extract_logical_frame(img, meta, i, scale=s) for i in range(len(meta.get("frames") or []))]


def write_logical_frame_to_atlas(
    atlas: Image.Image,
    frame_img: Image.Image,
    meta: dict[str, Any],
    frame_idx: int,
    scale: int | None = None,
) -> None:
    """Write a logical-coordinate frame image back into its packed slot in `atlas`.

    If `"trim"` is present, slices the `(ox*s, oy*s, (ox+fw)*s, (oy+fh)*s)` region
    from `frame_img` and pastes it cleanly into `(fx*s, fy*s)` of `atlas`.
    """
    s = detect_atlas_scale(atlas, meta) if scale is None else int(scale)
    fx, fy, fw, fh = get_frame_rect(meta, frame_idx)
    if fw <= 0 or fh <= 0:
        return
    ox, oy, ow, oh = get_frame_trim(meta, frame_idx)
    rgba = frame_img.convert("RGBA") if frame_img.mode != "RGBA" else frame_img
    if ox == 0 and oy == 0 and ow == fw and oh == fh:
        sub = rgba if rgba.size == (fw * s, fh * s) else rgba.resize((fw * s, fh * s), Image.Resampling.LANCZOS)
    else:
        if rgba.size != (ow * s, oh * s):
            rgba = rgba.resize((ow * s, oh * s), Image.Resampling.LANCZOS)
        sub = rgba.crop((ox * s, oy * s, (ox + fw) * s, (oy + fh) * s))
    atlas.paste(sub, (fx * s, fy * s))


# ---------------------------------------------------------------------------
# Split UI Atlas Helpers (`ui/rgm/rgm_XXX_*.webp`, `ui/ball/ball_XXX_*.webp`)
# ---------------------------------------------------------------------------

def is_split_atlas(ui_dir: Path, name: str, meta: dict[str, Any] | None = None) -> bool:
    if meta is None:
        mp = ui_dir / f"{name}.json"
        if mp.is_file():
            meta = json.loads(mp.read_text(encoding="utf-8"))
        else:
            meta = {}
    if meta.get("split"):
        return True
    return (ui_dir / name).is_dir() and not (ui_dir / f"{name}_1x.webp").is_file()


def split_frame_path(ui_dir: Path, name: str, idx: int, tier: str = "1x") -> Path:
    return ui_dir / name / f"{name}_{idx:03d}_{tier}.webp"


def load_ui_frame(
    ui_dir: Path,
    name: str,
    idx: int,
    tier: str = "1x",
    meta: dict[str, Any] | None = None,
) -> Image.Image | None:
    """Load a single UI atlas frame (`rgm` or `ball`), supporting both split & legacy monolithic formats."""
    if meta is None:
        mp = ui_dir / f"{name}.json"
        meta = json.loads(mp.read_text(encoding="utf-8")) if mp.is_file() else {}
    if is_split_atlas(ui_dir, name, meta=meta):
        fp = split_frame_path(ui_dir, name, idx, tier=tier)
        if not fp.is_file():
            return None
        with Image.open(fp) as im:
            return im.convert("RGBA")
    mono = ui_dir / f"{name}_{tier}.webp"
    if not mono.is_file():
        return None
    frames = meta.get("frames") or []
    if not (0 <= idx < len(frames)):
        return None
    fx, fy, fw, fh = [int(v) for v in frames[idx][:4]]
    if fw <= 0 or fh <= 0:
        return None
    with Image.open(mono) as full:
        rgba = full.convert("RGBA")
        scale = 1 if tier == "1x" else detect_atlas_scale(rgba, meta)
        return rgba.crop((fx * scale, fy * scale, (fx + fw) * scale, (fy + fh) * scale))


def save_ui_frame(
    ui_dir: Path,
    name: str,
    idx: int,
    img: Image.Image,
    tier: str = "4x",
    meta: dict[str, Any] | None = None,
    *,
    lossless: bool = True,
    quality: int = 94,
) -> Path:
    """Atomically save a single UI atlas frame (`rgm` or `ball`), supporting split & monolithic formats."""
    if meta is None:
        mp = ui_dir / f"{name}.json"
        meta = json.loads(mp.read_text(encoding="utf-8")) if mp.is_file() else {}
    rgba = img.convert("RGBA")
    if is_split_atlas(ui_dir, name, meta=meta):
        out_path = split_frame_path(ui_dir, name, idx, tier=tier)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        fd, tmp_name = tempfile.mkstemp(dir=str(out_path.parent), prefix=f".{out_path.name}.", suffix=".webp")
        os.close(fd)
        try:
            if lossless:
                rgba.save(tmp_name, format="WEBP", lossless=True, exact=True, method=4)
            else:
                rgba.save(tmp_name, format="WEBP", quality=quality, alpha_quality=100, exact=True, method=4)
            os.replace(tmp_name, out_path)
        except Exception:
            try:
                os.unlink(tmp_name)
            except OSError:
                pass
            raise
        return out_path

    # Legacy monolithic fallback
    mono = ui_dir / f"{name}_{tier}.webp"
    frames = meta.get("frames") or []
    fx, fy, fw, fh = [int(v) for v in frames[idx][:4]]
    scale = 1 if tier == "1x" else max(1, int(round(rgba.width / float(max(1, fw)))))
    if mono.is_file():
        with Image.open(mono) as full:
            atlas = full.convert("RGBA")
    else:
        atlas = Image.new("RGBA", (int(meta["w"]) * scale, int(meta["h"]) * scale), (0, 0, 0, 0))
    atlas.paste(rgba, (fx * scale, fy * scale))
    fd, tmp_name = tempfile.mkstemp(dir=str(mono.parent), prefix=f".{mono.name}.", suffix=".webp")
    os.close(fd)
    try:
        if lossless:
            atlas.save(tmp_name, format="WEBP", lossless=True, exact=True, method=4)
        else:
            atlas.save(tmp_name, format="WEBP", quality=quality, alpha_quality=100, exact=True, method=4)
        os.replace(tmp_name, mono)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise
    return mono


def save_ui_frames(
    ui_dir: Path,
    name: str,
    frames_by_idx: dict[int, Image.Image] | Sequence[tuple[int, Image.Image]],
    tier: str = "4x",
    meta: dict[str, Any] | None = None,
    *,
    lossless: bool = True,
    quality: int = 94,
) -> list[Path]:
    """Atomically save a batch of UI atlas frames (`rgm` or `ball`).

    In split mode, writes each frame to `<name>/<name>_XXX_<tier>.webp`.
    In legacy monolithic mode (`split=False`), loads `<name>_<tier>.webp` ONCE,
    composites all frames in memory, and saves the monolithic WebP ONCE — preventing
    O(N^2) I/O and N-generation lossy WebP re-encoding.
    """
    items = list(frames_by_idx.items()) if isinstance(frames_by_idx, dict) else list(frames_by_idx)
    if not items:
        return []
    if meta is None:
        mp = ui_dir / f"{name}.json"
        meta = json.loads(mp.read_text(encoding="utf-8")) if mp.is_file() else {}

    if is_split_atlas(ui_dir, name, meta=meta):
        return [
            save_ui_frame(ui_dir, name, idx, im, tier=tier, meta=meta, lossless=lossless, quality=quality)
            for idx, im in items
        ]

    # Legacy monolithic mode: compose all frames onto one in-memory atlas and save ONCE
    mono = ui_dir / f"{name}_{tier}.webp"
    frames = meta.get("frames") or []
    if mono.is_file():
        with Image.open(mono) as full:
            atlas = full.convert("RGBA")
        scale = 1 if tier == "1x" else detect_atlas_scale(atlas, meta)
    else:
        scale = 1
        if tier != "1x":
            for idx, im in items:
                if 0 <= idx < len(frames):
                    fw = int(frames[idx][2])
                    if fw > 0:
                        scale = max(1, int(round(im.width / float(fw))))
                        break
        atlas = Image.new("RGBA", (int(meta["w"]) * scale, int(meta["h"]) * scale), (0, 0, 0, 0))

    for idx, im in items:
        if not (0 <= idx < len(frames)):
            continue
        fx, fy, fw, fh = [int(v) for v in frames[idx][:4]]
        if fw <= 0 or fh <= 0:
            continue
        rgba = im.convert("RGBA")
        atlas.paste(rgba, (fx * scale, fy * scale))

    mono.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(dir=str(mono.parent), prefix=f".{mono.name}.", suffix=".webp")
    os.close(fd)
    try:
        if lossless:
            atlas.save(tmp_name, format="WEBP", lossless=True, exact=True, method=4)
        else:
            atlas.save(tmp_name, format="WEBP", quality=quality, alpha_quality=100, exact=True, method=4)
        os.replace(tmp_name, mono)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise
    return [mono]
