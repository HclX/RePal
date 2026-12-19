"""Atomic JSON metadata synchronization and deterministic shadow-stripping detection."""

from __future__ import annotations

import json
import os
from pathlib import Path
import tempfile
from typing import Any, Sequence

import numpy as np
from PIL import Image

from .packing import detect_atlas_scale, extract_logical_frame

SHADOW_SEEDS = {(0, 36, 0), (0, 32, 20), (0, 28, 0)}
SHADOW_COLORS = SHADOW_SEEDS | {
    (48, 28, 16),
    (28, 20, 12),
    (48, 20, 8),
    (52, 0, 0),
    (36, 20, 12),
    (20, 16, 8),
}


def atomic_write_json(
    path: Path,
    data: dict[str, Any],
    *,
    compact: bool = False,
    indent: int | None = None,
) -> None:
    """Atomically serialize `data` as JSON via temp file + `os.replace`."""
    p = Path(path)
    p.parent.mkdir(parents=True, exist_ok=True)
    if compact:
        text = json.dumps(data, ensure_ascii=False, separators=(",", ":"))
    elif indent is not None:
        text = json.dumps(data, ensure_ascii=False, indent=indent) + "\n"
    else:
        text = json.dumps(data, ensure_ascii=False)

    fd, tmp_name = tempfile.mkstemp(dir=str(p.parent), prefix=f".{p.name}.", suffix=".tmp.json")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(text)
        os.replace(tmp_name, p)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def strip_dos_shadow_1x(
    crop: Image.Image | np.ndarray,
    *,
    is_prop: bool = False,
) -> tuple[Image.Image | np.ndarray, bool]:
    """Strip 1995 DOS 1-bit checkerboard dark-green/brown isometric foot shadows from a 1x crop."""
    was_pil = isinstance(crop, Image.Image)
    arr = np.array(crop.convert("RGBA"), dtype=np.uint8) if was_pil else np.asarray(crop, dtype=np.uint8).copy()
    if is_prop or arr.size == 0:
        return (Image.fromarray(arr, "RGBA") if was_pil else arr), False

    h, w = arr.shape[:2]
    y0 = int(h * 0.30)
    r = arr[y0:, :, 0]
    g = arr[y0:, :, 1]
    b = arr[y0:, :, 2]
    a = arr[y0:, :, 3]
    seed_mask = (a > 0) & (
        ((r == 0) & (g == 36) & (b == 0))
        | ((r == 0) & (g == 32) & (b == 20))
        | ((r == 0) & (g == 28) & (b == 0))
    )
    sy_arr, sx_arr = np.where(seed_mask)
    if len(sy_arr) < 3:
        return (Image.fromarray(arr, "RGBA") if was_pil else arr), False

    rm = np.zeros((h, w), dtype=bool)
    stack = [(int(sy) + y0, int(sx)) for sy, sx in zip(sy_arr, sx_arr)]
    for cy, cx in stack:
        rm[cy, cx] = True
    while stack:
        cy, cx = stack.pop()
        for dy in (-1, 0, 1):
            ny = cy + dy
            if ny < y0 or ny >= h:
                continue
            for dx in (-1, 0, 1):
                nx = cx + dx
                if 0 <= nx < w and not rm[ny, nx] and arr[ny, nx, 3] > 0:
                    c = (int(arr[ny, nx, 0]), int(arr[ny, nx, 1]), int(arr[ny, nx, 2]))
                    if c in SHADOW_COLORS:
                        rm[ny, nx] = True
                        stack.append((ny, nx))
    arr[rm] = 0
    return (Image.fromarray(arr, "RGBA") if was_pil else arr), True


def detect_shadow_stripped(
    im1: Image.Image | np.ndarray,
    im4: Image.Image | np.ndarray,
    frames: Sequence[Sequence[int]],
    *,
    trim: Sequence[Sequence[int]] | None = None,
    dark_kept_threshold: float = 0.35,
    min_shadow_px: int = 6,
) -> dict[str, Any]:
    """Deterministically detect whether 1x isometric ground shadows are stripped in 4x.

    Checks the bottom 45% of each 1x frame for classic DOS PAL dark-green/black
    isometric ground-shadow pixels, then measures how many of those shadow
    locations remain BOTH opaque (`alpha >= 96`) AND dark (`luma < 65`) in `im4`.

    Returns dict with:
      - `has_1x_shadow`: bool (True if >= `min_shadow_px` 1x ground shadow pixels exist)
      - `shadow_stripped`: bool (True iff `has_1x_shadow` and `dark_kept_ratio <= dark_kept_threshold`)
      - `shadow_px_1x`: int
      - `opaque_kept_px`: int
      - `dark_kept_px`: int
      - `dark_kept_ratio`: float
    """
    pil1 = im1.convert("RGBA") if isinstance(im1, Image.Image) else Image.fromarray(np.asarray(im1, dtype=np.uint8), "RGBA")
    pil4 = im4.convert("RGBA") if isinstance(im4, Image.Image) else Image.fromarray(np.asarray(im4, dtype=np.uint8), "RGBA")
    meta_stub: dict[str, Any] = {
        "w": pil1.width,
        "h": pil1.height,
        "frames": [list(f[:4]) for f in frames],
    }
    if trim is not None:
        meta_stub["trim"] = [list(t[:4]) for t in trim]

    scale = detect_atlas_scale(pil4, meta_stub)
    tot_shadow = 0
    opaque_kept = 0
    dark_kept = 0

    for fi in range(len(meta_stub["frames"])):
        _, _, fw, fh = meta_stub["frames"][fi]
        if fw <= 0 or fh <= 0:
            continue
        c1_im = extract_logical_frame(pil1, meta_stub, fi, scale=1)
        c4_im = extract_logical_frame(pil4, meta_stub, fi, scale=scale)
        c1 = np.array(c1_im, dtype=np.uint8)
        c4 = np.array(c4_im, dtype=np.uint8)
        lh, lw = c1.shape[:2]
        if lh < 4 or lw < 4 or c4.shape[0] != lh * scale or c4.shape[1] != lw * scale:
            continue

        y0 = int(lh * 0.55)
        sub1 = c1[y0:]
        r = sub1[:, :, 0].astype(np.int16)
        g = sub1[:, :, 1].astype(np.int16)
        b = sub1[:, :, 2].astype(np.int16)
        a = sub1[:, :, 3]
        # DOS PAL dark-green isometric ground shadows + bottom-35% pitch-black checker shadows
        sm = (a >= 128) & (
            ((r == 0) & (g == 36) & (b == 0))
            | ((r == 0) & (g == 32) & (b == 20))
            | ((r == 0) & (g == 28) & (b == 0))
            | ((g >= r + 3) & (g >= b + 2) & (np.maximum(np.maximum(r, g), b) < 52))
        )
        cnt = int(sm.sum())
        if cnt < 2:
            continue

        sub4 = c4[y0 * scale:lh * scale]
        a1 = sub4[:, :, 3].astype(np.float32).reshape(lh - y0, scale, lw, scale).mean(axis=(1, 3))
        luma4 = (
            0.299 * sub4[:, :, 0].astype(np.float32)
            + 0.587 * sub4[:, :, 1].astype(np.float32)
            + 0.114 * sub4[:, :, 2].astype(np.float32)
        )
        l1 = luma4.reshape(lh - y0, scale, lw, scale).mean(axis=(1, 3))

        tot_shadow += cnt
        opaque_kept += int((a1[sm] >= 96.0).sum())
        dark_kept += int(((a1[sm] >= 96.0) & (l1[sm] < 65.0)).sum())

    has_shadow = tot_shadow >= int(min_shadow_px)
    dark_ratio = (dark_kept / float(tot_shadow)) if tot_shadow > 0 else 0.0
    stripped = has_shadow and (dark_ratio <= float(dark_kept_threshold))

    return {
        "has_1x_shadow": has_shadow,
        "shadow_stripped": stripped,
        "shadow_px_1x": tot_shadow,
        "opaque_kept_px": opaque_kept,
        "dark_kept_px": dark_kept,
        "dark_kept_ratio": round(dark_ratio, 4),
    }


def update_atlas_metadata(
    meta_path: Path | str,
    *,
    hd_track_b: bool | None = True,
    shadow_stripped: bool | None = None,
    split: bool | None = None,
    mask_only: bool | None = None,
    extra: dict[str, Any] | None = None,
    compact: bool = False,
) -> dict[str, Any]:
    """Atomically update sprite/UI/map JSON metadata while preserving `trim`, `split`, and `frames`."""
    p = Path(meta_path)
    meta: dict[str, Any] = json.loads(p.read_text(encoding="utf-8")) if p.is_file() else {}

    # Explicitly preserve trim & split unless overridden
    if hd_track_b is not None:
        meta["hdTrackB"] = bool(hd_track_b)
    if shadow_stripped is not None:
        meta["shadowStripped"] = bool(shadow_stripped)
    if split is not None:
        meta["split"] = bool(split)
    if mask_only is not None:
        occ = meta.get("occluders")
        if not isinstance(occ, dict):
            occ = {}
            meta["occluders"] = occ
        if mask_only:
            occ["maskOnly"] = True
        else:
            occ.pop("maskOnly", None)
    if extra:
        for k, v in extra.items():
            meta[k] = v

    atomic_write_json(p, meta, compact=compact)
    return meta
