#!/usr/bin/env python3
"""Audit cross-frame visual consistency across all `mgo_*_4x.webp` sprites,
and prepare/bake single-sheet unified 4x HD remasters for MGO sprite sheets.

Replaces `crates/pal-headless/examples/mgo_consistency.rs` to stay consistent
with the rest of `tools/*.py`, backed by shared `tools/remaster_lib/`.

Usage:
  python3 tools/mgo_consistency.py audit
  python3 tools/mgo_consistency.py prepare <mgo_id>
  python3 tools/mgo_consistency.py bake <mgo_id> <remastered_img>
  python3 tools/mgo_consistency.py preview <out_dir> <id1> [id2 ...]
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import tempfile
from typing import Any, List, Optional, Tuple

import numpy as np
from PIL import Image

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from remaster_lib.align import align_frames_global, lock_static_pixels
from remaster_lib.matting import choose_chroma_bg, chroma_key_cell, voronoi_alpha_bleed
from remaster_lib.metadata import (
    SHADOW_COLORS,
    SHADOW_SEEDS,
    detect_shadow_stripped,
    strip_dos_shadow_1x as _strip_dos_shadow_1x,
    update_atlas_metadata,
)
from remaster_lib.packing import (
    NATIVE_ASPECT,
    choose_grid as _lib_choose_grid,
    detect_atlas_scale,
    extract_logical_frame,
    find_best_grid_offset,
    write_logical_frame_to_atlas,
)
from remaster_lib.qc import _lookup_mgo_sprite_frames, infer_mgo_frame_groups
from remaster_lib.raw_store import save_raw_output

REPAL_ROOT = TOOLS_DIR.parent
MGO_DIR = REPAL_ROOT / "site" / "assets" / "graphics" / "mgo"
TMP_DIR = REPAL_ROOT / ".tmp"
TMP_HD = TMP_DIR / "hd_mgo"


def load_mgo_meta(path: Path) -> Optional[dict[str, Any]]:
    if not path.exists():
        return None
    try:
        v = json.loads(path.read_text(encoding="utf-8"))
        out: dict[str, Any] = {
            "id": int(v["id"]),
            "w": int(v["w"]),
            "h": int(v["h"]),
            "hdTrackB": bool(v.get("hdTrackB", False)),
            "shadowStripped": bool(v.get("shadowStripped", False)),
            "frames": [[int(c) for c in f[:4]] for f in v["frames"] if len(f) >= 4],
        }
        if isinstance(v.get("trim"), list):
            out["trim"] = [[int(c) for c in t[:4]] for t in v["trim"]]
        return out
    except Exception:
        return None


def frame_rgb_hist(img: Image.Image, x0: int, y0: int, w: int, h: int) -> Tuple[List[float], int]:
    crop = img.crop((x0, y0, min(img.width, x0 + w), min(img.height, y0 + h))).convert("RGBA")
    arr = np.array(crop, dtype=np.uint8)
    fg = arr[arr[:, :, 3] >= 128]
    cnt = int(fg.shape[0])
    if cnt == 0:
        return [0.0] * 64, 0
    bins = ((fg[:, 0].astype(np.int32) >> 6) << 4) | ((fg[:, 1].astype(np.int32) >> 6) << 2) | (fg[:, 2].astype(np.int32) >> 6)
    hist = (np.bincount(bins, minlength=64).astype(np.float64) / float(cnt)).tolist()
    return hist, cnt


def frame_mae_4x_vs_1x(img1: Image.Image, img4: Image.Image, rect: List[int], scale: int = 4) -> float:
    fx, fy, fw, fh = rect
    if fw == 0 or fh == 0:
        return 0.0
    c1 = np.array(img1.crop((fx, fy, fx + fw, fy + fh)).convert("RGBA"), dtype=np.float32)
    c4 = np.array(
        img4.crop((fx * scale, fy * scale, (fx + fw) * scale, (fy + fh) * scale))
        .convert("RGBA")
        .resize((fw, fh), Image.Resampling.BOX),
        dtype=np.float32,
    )
    m = (c1[:, :, 3] >= 128) & (c4[:, :, 3] >= 64)
    if not m.any():
        return 0.0
    return float(np.abs(c4[m, :3] - c1[m, :3]).mean())


def run_audit() -> None:
    entries = sorted(MGO_DIR.glob("*.json"))
    rows = []
    scanned = 0
    for jp in entries:
        meta = load_mgo_meta(jp)
        if not meta or len(meta["frames"]) < 2:
            continue
        mid = meta["id"]
        p1 = MGO_DIR / f"mgo_{mid:03d}_1x.webp"
        p4 = MGO_DIR / f"mgo_{mid:03d}_4x.webp"
        if not (p1.exists() and p4.exists()):
            continue
        img1 = Image.open(p1).convert("RGBA")
        img4 = Image.open(p4).convert("RGBA")
        scale = detect_atlas_scale(img4, meta)
        if img4.width != img1.width * scale or img4.height != img1.height * scale:
            continue
        scanned += 1
        n = len(meta["frames"])
        h1s, h4s, maes, cnts = [], [], [], []
        for r in meta["frames"]:
            h1, c1 = frame_rgb_hist(img1, r[0], r[1], r[2], r[3])
            h4, _ = frame_rgb_hist(img4, r[0] * scale, r[1] * scale, r[2] * scale, r[3] * scale)
            h1s.append(h1)
            h4s.append(h4)
            maes.append(frame_mae_4x_vs_1x(img1, img4, r, scale=scale))
            cnts.append(c1)

        max_pair_drift = 0.0
        worst_pair = [0, 0]
        max_adj_jump = 0.0
        worst_adj = [0, 0]
        for i in range(n):
            if cnts[i] < 40:
                continue
            for j in range(i + 1, n):
                if cnts[j] < 40:
                    continue
                d1 = sum(abs(a - b) for a, b in zip(h1s[i], h1s[j]))
                d4 = sum(abs(a - b) for a, b in zip(h4s[i], h4s[j]))
                drift = max(0.0, d4 - d1)
                if drift > max_pair_drift:
                    max_pair_drift = drift
                    worst_pair = [i, j]
                if j == i + 1 and drift > max_adj_jump:
                    max_adj_jump = drift
                    worst_adj = [i, j]

        valid_maes = [m for m, c in zip(maes, cnts) if c >= 40]
        min_mae = min(valid_maes) if valid_maes else 0.0
        max_mae = max(valid_maes) if valid_maes else 0.0
        mae_spread = max(0.0, max_mae - min_mae)
        score = max_pair_drift * 50.0 + max_adj_jump * 50.0 + mae_spread * 1.2
        rows.append(
            {
                "id": mid,
                "frames": n,
                "hdTrackB": meta["hdTrackB"],
                "score": round(score, 2),
                "pair_drift": round(max_pair_drift, 3),
                "worst_pair": worst_pair,
                "adj_jump": round(max_adj_jump, 3),
                "worst_adj": worst_adj,
                "min_mae": round(min_mae, 1),
                "max_mae": round(max_mae, 1),
                "mae_spread": round(mae_spread, 1),
            }
        )

    rows.sort(key=lambda r: r["score"], reverse=True)
    TMP_DIR.mkdir(parents=True, exist_ok=True)
    out_p = TMP_DIR / "mgo_consistency_audit.json"
    out_p.write_text(json.dumps(rows, indent=2))
    print(f"Scanned {scanned} multi-frame MGO sprites (report -> {out_p})")
    print(
        f"{'MGO_ID':>7} {'FRAMES':>6} {'TRACKB':>6} {'SCORE':>7} "
        f"{'PAIR_DRIFT':>10} {'ADJ_JUMP':>10} {'MAE_SPRD':>10} {'JUMP_AT':>10}"
    )
    for r in rows[:35]:
        a0, a1 = r["worst_adj"]
        tb = "yes" if r["hdTrackB"] else "no"
        print(
            f"mgo_{r['id']:03d} {r['frames']:>6} {tb:>6} {r['score']:>7.2f} "
            f"{r['pair_drift']:>10.3f} {r['adj_jump']:>10.3f} {r['mae_spread']:>10.1f}   {a0:>2}->{a1:<2}"
        )


def choose_grid(n: int, cell_w: int, cell_h: int) -> Tuple[int, int]:
    """Choose `(cols, rows)` enforcing `cols % 3 == 0` for 12-frame directional sprites."""
    return _lib_choose_grid(n, cell_w, cell_h, target_aspect=NATIVE_ASPECT)


def strip_dos_shadow_1x(crop: Image.Image) -> Tuple[Image.Image, bool]:
    out, stripped = _strip_dos_shadow_1x(crop, is_prop=False)
    return out, stripped


def pick_chroma_bg(img1: Image.Image, frames: List[List[int]]) -> Tuple[Tuple[int, int, int, int], str]:
    rgb, bg_hex = choose_chroma_bg(img1, frames, category="mgo")
    return (rgb[0], rgb[1], rgb[2], 255), bg_hex


def run_prepare(mid: int) -> None:
    meta = load_mgo_meta(MGO_DIR / f"mgo_{mid:03d}.json")
    if not meta:
        raise SystemExit(f"Failed to load metadata for mgo_{mid:03d}")
    img1 = Image.open(MGO_DIR / f"mgo_{mid:03d}_1x.webp").convert("RGBA")
    frames = meta["frames"]

    logical_crops: list[Image.Image] = []
    any_shadow = False
    for idx in range(len(frames)):
        raw_crop = extract_logical_frame(img1, meta, idx, scale=1)
        if raw_crop.width > 0 and raw_crop.height > 0:
            clean_crop, stripped = strip_dos_shadow_1x(raw_crop)
            if stripped:
                any_shadow = True
            logical_crops.append(clean_crop)
        else:
            logical_crops.append(raw_crop)

    max_fw = max((im.width for im in logical_crops), default=32)
    max_fh = max((im.height for im in logical_crops), default=32)
    pad = 24
    cell_w = max_fw * 4 + pad * 2
    cell_h = max_fh * 4 + pad * 2
    cols, rows = choose_grid(len(frames), cell_w, cell_h)
    canvas_w = cols * cell_w
    canvas_h = rows * cell_h

    bg, bg_hex = pick_chroma_bg(img1, frames)
    sheet = Image.new("RGBA", (canvas_w, canvas_h), bg)
    cells = []

    for idx, (fx, fy, fw, fh) in enumerate(frames):
        crop = logical_crops[idx]
        lw, lh = crop.size
        c = idx % cols
        r = idx // cols
        ox = c * cell_w + (cell_w - lw * 4) // 2
        oy = r * cell_h + (cell_h - lh * 4) // 2
        if lw > 0 and lh > 0:
            up = crop.resize((lw * 4, lh * 4), Image.Resampling.NEAREST)
            up_arr = np.array(up, dtype=np.uint8)
            sub_arr = np.array(sheet.crop((ox, oy, ox + lw * 4, oy + lh * 4)), dtype=np.uint8)
            op = up_arr[:, :, 3] >= 128
            sub_arr[op, :3] = up_arr[op, :3]
            sub_arr[op, 3] = 255
            sheet.paste(Image.fromarray(sub_arr, "RGBA"), (ox, oy))
        cells.append(
            {
                "frame": idx,
                "ox": ox,
                "oy": oy,
                "w": lw * 4,
                "h": lh * 4,
                "logical_1x": [lw, lh],
                "src_1x": [fx, fy, fw, fh],
            }
        )

    TMP_HD.mkdir(parents=True, exist_ok=True)
    png_path = TMP_HD / f"mgo_{mid:03d}_in.png"
    sheet.convert("RGB").save(png_path, "PNG")
    layout_path = TMP_HD / f"mgo_{mid:03d}_layout.json"
    layout = {
        "id": mid,
        "cols": cols,
        "rows": rows,
        "cell_w": cell_w,
        "cell_h": cell_h,
        "canvas_w": canvas_w,
        "canvas_h": canvas_h,
        "bg_hex": bg_hex,
        "bg_rgb": [bg[0], bg[1], bg[2]],
        "shadow_stripped": any_shadow,
        "has_trim": bool(meta.get("trim")),
        "cells": cells,
    }
    layout_path.write_text(json.dumps(layout, indent=2))
    print(
        f"Prepared {png_path} ({canvas_w}x{canvas_h}, {len(frames)} frames "
        f"in {cols}x{rows} grid, bg={bg_hex}, shadowStripped={any_shadow})"
    )


def _sample_global_bg(raw_ai: Image.Image) -> Tuple[int, int, int]:
    rw, rh = raw_ai.size
    ix = max(4, min(24, rw // 40))
    iy = max(4, min(24, rh // 40))
    pts = [
        (ix, iy),
        (rw - 1 - ix, iy),
        (ix, rh - 1 - iy),
        (rw - 1 - ix, rh - 1 - iy),
        (rw // 4, iy),
        (rw // 2, iy),
        (rw * 3 // 4, iy),
        (rw // 4, rh - 1 - iy),
        (rw // 2, rh - 1 - iy),
        (rw * 3 // 4, rh - 1 - iy),
        (ix, rh // 3),
        (ix, rh * 2 // 3),
        (rw - 1 - ix, rh // 3),
        (rw - 1 - ix, rh * 2 // 3),
    ]
    px = raw_ai.load()
    rs = sorted(px[x, y][0] for x, y in pts)
    gs = sorted(px[x, y][1] for x, y in pts)
    bs = sorted(px[x, y][2] for x, y in pts)
    m = len(rs) // 2
    return rs[m], gs[m], bs[m]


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


def resolve_eff_shadow_stripped(layout_shadow_stripped: bool, sh_det: dict[str, Any]) -> bool:
    """Resolve `shadowStripped` metadata flag honestly from 4x detection when 1x had shadows.

    When 1x actually contained bottom ground-shadow pixels (`shadow_px_1x > 0`), trust
    `sh_det["shadow_stripped"]` directly so if AI painted a shadow back we honestly
    write `shadowStripped: false` instead of falsely setting `true` and tripping Gate 4.
    """
    if int(sh_det.get("shadow_px_1x", 0)) > 0:
        return bool(sh_det["shadow_stripped"])
    return bool(layout_shadow_stripped)


def run_bake(mid: int, ai_path: str, archive_raw: bool = True) -> None:
    meta_p = MGO_DIR / f"mgo_{mid:03d}.json"
    meta = load_mgo_meta(meta_p)
    if not meta:
        raise SystemExit(f"Failed to load metadata for mgo_{mid:03d}")
    p1 = MGO_DIR / f"mgo_{mid:03d}_1x.webp"
    img1 = Image.open(p1).convert("RGBA")
    layout = json.loads((TMP_HD / f"mgo_{mid:03d}_layout.json").read_text(encoding="utf-8"))
    cols = int(layout["cols"])
    rows = int(layout["rows"])
    shadow_stripped = bool(layout.get("shadow_stripped", False))

    raw_ai = Image.open(ai_path).convert("RGBA")
    rw, rh = raw_ai.size

    bg_r, bg_g, bg_b = _sample_global_bg(raw_ai)
    is_magenta_bg = bg_r > 150 and bg_b > 150 and ((bg_r + bg_b) // 2) > bg_g + 35
    is_green_bg = bg_g > 150 and bg_g > bg_r + 45 and bg_g > bg_b + 35
    is_chroma_bg = is_magenta_bg or is_green_bg
    bg_rgb = (bg_r, bg_g, bg_b)

    if archive_raw:
        save_raw_output(
            "mgo",
            f"mgo_{mid:03d}",
            raw_ai,
            input_1x_path=p1,
            grid={"cols": cols, "rows": rows, "canvas_w": layout.get("canvas_w"), "canvas_h": layout.get("canvas_h")},
            chroma_bg=layout.get("bg_hex") or f"#{bg_r:02X}{bg_g:02X}{bg_b:02X}",
            model="track_b_mgo",
        )

    # Reconstruct shadow-stripped 1x logical frames (honoring `"trim"`!)
    ref_1x_crops: list[Image.Image] = []
    frame_indices: list[int] = []
    cell_boxes_ai: list[tuple[int, int, int, int]] = []
    ref_masks_ai: list[np.ndarray] = []

    sx_ai = rw / float(max(1, int(layout["canvas_w"])))
    sy_ai = rh / float(max(1, int(layout["canvas_h"])))

    for cell in layout["cells"]:
        frame_idx = int(cell["frame"])
        raw_log = extract_logical_frame(img1, meta, frame_idx, scale=1)
        crop_1x, _ = strip_dos_shadow_1x(raw_log) if shadow_stripped else (raw_log, False)
        ref_1x_crops.append(crop_1x)
        frame_indices.append(frame_idx)

        ox_ai = int(round(int(cell["ox"]) * sx_ai))
        oy_ai = int(round(int(cell["oy"]) * sy_ai))
        bw_ai = max(1, int(round(int(cell["w"]) * sx_ai)))
        bh_ai = max(1, int(round(int(cell["h"]) * sy_ai)))
        cell_boxes_ai.append((ox_ai, oy_ai, bw_ai, bh_ai))
        sil = np.array(crop_1x, dtype=np.uint8)[:, :, 3] >= 128 if (crop_1x.width > 0 and crop_1x.height > 0) else np.zeros((1, 1), dtype=bool)
        ref_masks_ai.append(sil)

    # Detect any global grid shift in the AI sheet before slicing
    grid_dx, grid_dy = find_best_grid_offset(raw_ai, cell_boxes_ai, ref_masks_ai, bg_rgb=bg_rgb, max_shift=16, step=2)
    if grid_dx != 0 or grid_dy != 0:
        print(f"  [grid-shift] Detected global sheet offset dx={grid_dx:+d}, dy={grid_dy:+d}")

    out_4x = Image.new("RGBA", (meta["w"] * 4, meta["h"] * 4), (0, 0, 0, 0))
    keyed_cells: list[Image.Image | None] = []

    for cell, crop_1x, (ox_ai, oy_ai, bw_ai, bh_ai) in zip(layout["cells"], ref_1x_crops, cell_boxes_ai):
        frame_idx = int(cell["frame"])
        lw, lh = crop_1x.size
        if lw <= 0 or lh <= 0:
            keyed_cells.append(None)
            continue

        c_idx = frame_idx % cols
        r_idx = frame_idx // cols
        raw_x0 = (c_idx * rw) // cols + grid_dx
        raw_x1 = ((c_idx + 1) * rw) // cols + grid_dx
        raw_y0 = (r_idx * rh) // rows + grid_dy
        raw_y1 = ((r_idx + 1) * rh) // rows + grid_dy
        trim_x = 8 if (cols > 1 and (raw_x1 - raw_x0) > 40) else 0
        trim_y = 8 if (rows > 1 and (raw_y1 - raw_y0) > 40) else 0
        cell_x0 = max(0, min(rw - 1, raw_x0 + (trim_x if c_idx > 0 else (3 if cols > 1 else 0))))
        cell_x1 = max(cell_x0 + 1, min(rw, raw_x1 - (trim_x if c_idx + 1 < cols else (3 if cols > 1 else 0))))
        cell_y0 = max(0, min(rh - 1, raw_y0 + (trim_y if r_idx > 0 else (3 if rows > 1 else 0))))
        cell_y1 = max(cell_y0 + 1, min(rh, raw_y1 - (trim_y if r_idx + 1 < rows else (3 if rows > 1 else 0))))

        sub = raw_ai.crop((cell_x0, cell_y0, cell_x1, cell_y1))
        ref_paste_box = (ox_ai + grid_dx - cell_x0, oy_ai + grid_dy - cell_y0, bw_ai, bh_ai)
        clean = chroma_key_cell(
            sub, bg_rgb=bg_rgb, ref_1x=crop_1x, ref_paste_box=ref_paste_box, bleed_radius=2
        )
        keyed_cells.append(clean)

    # Pass 2: ONE unified global scale `s_global` + direct 1x global-anchor registration (ZERO i->i-1 drift!)
    aligned_4x, align_info = align_frames_global(
        keyed_cells,
        ref_1x_crops,
        scale_factor=4,
        anchor_mode="foot_centroid",
        iou_refine=True,
    )
    print(f"  [unified bake] s_global={align_info['s_global']:.4f} ({len(aligned_4x)} frames)")

    # Pass 3: Deterministic 1x-Mask Static-Pixel Locking per same-direction, same-dimension subgroup
    # (never locks across different facing directions!)
    if len(ref_1x_crops) >= 2:
        arr1_list = [
            np.array(im, dtype=np.uint8) if (im.width > 0 and im.height > 0) else None
            for im in ref_1x_crops
        ]
        eff_sf = _lookup_mgo_sprite_frames(mid, REPAL_ROOT / "site" / "assets")
        frame_groups = infer_mgo_frame_groups(arr1_list, category="mgo", sprite_frames=eff_sf)
        locked_ratios: list[float] = []
        locked_b_l1s: list[float] = []
        locked_a_l1s: list[float] = []
        for grp in frame_groups:
            by_shape: dict[tuple[tuple[int, int], tuple[int, int]], list[int]] = {}
            for pos_i in grp:
                im1_f = ref_1x_crops[pos_i]
                im4_f = aligned_4x[pos_i]
                if im1_f.width <= 0 or im1_f.height <= 0:
                    continue
                by_shape.setdefault((im1_f.size, im4_f.size), []).append(pos_i)
            for sub_pos in by_shape.values():
                if len(sub_pos) < 2:
                    continue
                sub_1x = [ref_1x_crops[i] for i in sub_pos]
                sub_4x = [aligned_4x[i] for i in sub_pos]
                locked_4x, g_st = lock_static_pixels(sub_1x, sub_4x, tol=12, feather_px=2.0, min_static_ratio=0.25)
                if g_st.get("locked"):
                    for pos_i, locked_im in zip(sub_pos, locked_4x):
                        aligned_4x[pos_i] = locked_im
                    locked_ratios.append(float(g_st["static_ratio"]))
                    locked_b_l1s.append(float(g_st["before_static_l1"]))
                    locked_a_l1s.append(float(g_st["after_static_l1"]))
        if locked_ratios:
            print(
                f"  [static-lock] ratio={sum(locked_ratios)/len(locked_ratios):.2f}, "
                f"L1={sum(locked_b_l1s)/len(locked_b_l1s):.2f}->{sum(locked_a_l1s)/len(locked_a_l1s):.2f}"
            )

    # Per-frame Voronoi bleed only (NO whole-atlas bleed across 0px frame gutters!)
    for frame_idx, slot_4x, finfo in zip(frame_indices, aligned_4x, align_info["frames"]):
        bled_slot = voronoi_alpha_bleed(slot_4x, radius=2)
        write_logical_frame_to_atlas(out_4x, bled_slot, meta, frame_idx, scale=4)
        print(
            f"  frame {frame_idx:02d}: dst={finfo['dst_w']}x{finfo['dst_h']} "
            f"(scale={finfo['scale']:.3f}) placed=({finfo['dx']},{finfo['dy']}) iou={finfo['iou']:.3f}"
        )

    out_webp = MGO_DIR / f"mgo_{mid:03d}_4x.webp"
    _atomic_save_webp_lossless(out_webp, out_4x)

    # Atomically sync `hdTrackB` and `shadowStripped` in `mgo_XXX.json` (preserving `"trim"`!)
    sh_det = detect_shadow_stripped(img1, out_4x, meta["frames"], trim=meta.get("trim"))
    eff_shadow_stripped = resolve_eff_shadow_stripped(shadow_stripped, sh_det)
    update_atlas_metadata(
        meta_p,
        hd_track_b=True,
        shadow_stripped=eff_shadow_stripped,
    )
    print(
        f"Baked {out_webp} ({out_4x.width}x{out_4x.height}, "
        f"hdTrackB=True, shadowStripped={eff_shadow_stripped})"
    )


def run_preview(out_dir: str, ids: List[int]) -> None:
    dst = Path(out_dir)
    dst.mkdir(parents=True, exist_ok=True)
    for mid in ids:
        p4 = MGO_DIR / f"mgo_{mid:03d}_4x.webp"
        if not p4.exists():
            continue
        im = Image.open(p4).convert("RGBA")
        bg = Image.new("RGBA", im.size, (43, 48, 58, 255))
        bg.alpha_composite(im)
        bg.convert("RGB").save(dst / f"mgo_{mid:03d}_4x.png", "PNG")
    print(f"Exported {len(ids)} preview PNGs to {out_dir}")


def main() -> None:
    if len(sys.argv) < 2:
        print("Usage: mgo_consistency.py <audit | prepare <id> | bake <id> <img_path> | preview <dir> <ids...>>")
        sys.exit(2)
    cmd = sys.argv[1]
    if cmd == "audit":
        run_audit()
    elif cmd == "prepare":
        run_prepare(int(sys.argv[2]))
    elif cmd == "bake":
        run_bake(int(sys.argv[2]), sys.argv[3])
    elif cmd == "preview":
        run_preview(sys.argv[2], [int(x) for x in sys.argv[3:]])
    else:
        print(f"Unknown command: {cmd}")
        sys.exit(2)


if __name__ == "__main__":
    main()
