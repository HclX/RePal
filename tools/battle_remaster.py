#!/usr/bin/env python3
"""Unified 1x-to-4x Track-B HD remaster tool for RePal Battle Assets:
  - f/    (19 player battle sprite sheets)
  - abc/  (153 enemy battle sprite sheets)
  - fire/ (55 spell VFX sprite sheets — additive black `#000000` keying!)
  - fbp/  (72 battle backgrounds & cutscene CGs — native 43:24 `1376x768` padded!)

Backed by shared `tools/remaster_lib/`:
  - Upscales 1x sprite inputs 4x before packing onto native `1376x768` (43:24) sheets.
  - Selects adaptive background key (`#FF00FF` magenta / `#00E050` green / `#000000`
    black additive for `fire/` VFX).
  - Applies unified global scale `s_global` + direct 1x global-anchor registration
    (eliminating per-frame height bounce such as `fire_007` 13.78x / `abc_115` 1.82x).
  - Applies Voronoi 2px alpha-bleed (`a0_bright -> 0`) and atomic JSON metadata sync.
  - Pads FBP 320x200 inputs to native `1376x768` (43:24) and unpads back to `1280x800`.

Usage:
  python3 tools/battle_remaster.py status
  python3 tools/battle_remaster.py prepare f 0 1 2
  python3 tools/battle_remaster.py bake f 0 /path/to/ai_out.jpg
  python3 tools/battle_remaster.py prepare fbp 1 2 3
  python3 tools/battle_remaster.py bake fbp 1 /path/to/ai_out.jpg
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import sys
import tempfile

import numpy as np
from PIL import Image

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from remaster_lib.align import align_frames_global
from remaster_lib.matting import (
    choose_chroma_bg,
    chroma_key_cell,
    key_additive_black,
    voronoi_alpha_bleed,
)
from remaster_lib.metadata import update_atlas_metadata
from remaster_lib.packing import (
    NATIVE_H,
    NATIVE_W,
    find_best_grid_offset,
    get_frame_rect,
    pack_native_sheet,
    pad_to_native_aspect,
    unpad_from_native_aspect,
    write_logical_frame_to_atlas,
)
from remaster_lib.raw_store import save_raw_output

ROOT = TOOLS_DIR.parent
GRAPHICS = ROOT / "site" / "assets" / "graphics"
TMP_ROOT = ROOT / ".tmp" / "hd_battle"


def _frame_rect(f) -> tuple[int, int, int, int]:
    if isinstance(f, dict):
        return int(f["x"]), int(f["y"]), int(f["w"]), int(f["h"])
    return int(f[0]), int(f[1]), int(f[2]), int(f[3])


def _atomic_save_webp(path: Path, im: Image.Image, *, lossless: bool = True, quality: int = 92) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(dir=str(path.parent), prefix=f".{path.name}.", suffix=".webp")
    os.close(fd)
    try:
        if lossless:
            im.save(tmp_name, format="WEBP", lossless=True, exact=True, method=4)
        else:
            im.save(tmp_name, format="WEBP", quality=quality, method=4)
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def cmd_status() -> None:
    for kind in ("f", "abc", "fire", "fbp"):
        d = GRAPHICS / kind
        if not d.is_dir():
            continue
        metas = sorted(d.glob("*.json"))
        if kind == "fbp":
            p1s = sorted(d.glob("*_1x.webp"))
            hd = 0
            for p1 in p1s:
                mp = d / (p1.name.replace("_1x.webp", ".json"))
                if mp.exists() and json.loads(mp.read_text()).get("hdTrackB"):
                    hd += 1
            print(f"  {kind:6s}: {hd:3d} / {len(p1s):3d} AI HD")
        else:
            hd = sum(1 for mp in metas if json.loads(mp.read_text()).get("hdTrackB"))
            print(f"  {kind:6s}: {hd:3d} / {len(metas):3d} AI HD")


def prepare_sprite(kind: str, idx: int) -> Path:
    d = GRAPHICS / kind
    stem = f"{kind}_{idx:03d}"
    im1 = Image.open(d / f"{stem}_1x.webp").convert("RGBA")
    meta = json.loads((d / f"{stem}.json").read_text(encoding="utf-8"))
    frames = meta.get("frames") or []
    n = len(frames)
    if n == 0:
        raise ValueError(f"{stem} has 0 frames")

    bg_rgb, bg_hex = choose_chroma_bg(im1, [list(_frame_rect(f)) for f in frames], category=kind)
    crops_1x = []
    for f in frames:
        x, y, w, h = _frame_rect(f)
        crops_1x.append(im1.crop((x, y, x + w, y + h)) if (w > 0 and h > 0) else Image.new("RGBA", (1, 1), (0, 0, 0, 0)))

    # Upscale 1x sprite inputs 4x and pack onto native 43:24 (1376x768) canvas
    sheet, pack_layout = pack_native_sheet(
        crops_1x,
        bg_rgb=bg_rgb,
        target_size=(NATIVE_W, NATIVE_H),
        upscale_1x=4,
        fit_to_target=True,
        pad=12,
    )

    out_dir = TMP_ROOT / kind
    out_dir.mkdir(parents=True, exist_ok=True)
    out_png = out_dir / f"{stem}_in.png"
    sheet.save(out_png, format="PNG")
    layout = {
        "kind": kind,
        "id": idx,
        "stem": stem,
        "n": n,
        "cols": pack_layout["cols"],
        "rows": pack_layout["rows"],
        "cw": pack_layout["cell_w"],
        "ch": pack_layout["cell_h"],
        "canvas_w": pack_layout["canvas_w"],
        "canvas_h": pack_layout["canvas_h"],
        "scale": pack_layout["scale"],
        "bg_rgb": list(bg_rgb),
        "bg_hex": bg_hex,
        "cells": pack_layout["cells"],
    }
    (out_dir / f"{stem}_layout.json").write_text(json.dumps(layout, indent=2))
    print(
        f"Prepared {out_png} ({sheet.width}x{sheet.height}, {n}f, "
        f"{layout['cols']}x{layout['rows']}, scale={layout['scale']}x, bg={bg_hex})"
    )
    return out_png


def bake_sprite(kind: str, idx: int, ai_path: Path, archive_raw: bool = True) -> Path:
    d = GRAPHICS / kind
    stem = f"{kind}_{idx:03d}"
    layout = json.loads((TMP_ROOT / kind / f"{stem}_layout.json").read_text(encoding="utf-8"))
    meta_p = d / f"{stem}.json"
    meta = json.loads(meta_p.read_text(encoding="utf-8"))
    frames = meta.get("frames") or []
    p1 = d / f"{stem}_1x.webp"
    im1 = Image.open(p1).convert("RGBA")
    ai = Image.open(ai_path).convert("RGBA")

    cols, rows = int(layout["cols"]), int(layout["rows"])
    bg_rgb_raw = layout.get("bg_rgb")
    if isinstance(bg_rgb_raw, list) and len(bg_rgb_raw) >= 3:
        bg_rgb = (int(bg_rgb_raw[0]), int(bg_rgb_raw[1]), int(bg_rgb_raw[2]))
    else:
        bg_rgb = (0, 0, 0) if kind == "fire" else (255, 0, 255)
    bg_hex = str(layout.get("bg_hex") or f"#{bg_rgb[0]:02X}{bg_rgb[1]:02X}{bg_rgb[2]:02X}")

    if archive_raw:
        save_raw_output(
            kind,
            stem,
            ai,
            input_1x_path=p1,
            grid={"cols": cols, "rows": rows, "canvas_w": layout.get("canvas_w"), "canvas_h": layout.get("canvas_h")},
            chroma_bg=bg_hex,
            model=f"track_b_{kind}",
        )

    ref_1x_crops: list[Image.Image] = []
    cell_boxes_ai: list[tuple[int, int, int, int]] = []
    ref_masks_ai: list[np.ndarray] = []
    layout_cells = layout.get("cells") or []
    sx_ai = ai.width / float(max(1, int(layout.get("canvas_w") or ai.width)))
    sy_ai = ai.height / float(max(1, int(layout.get("canvas_h") or ai.height)))

    for i, f in enumerate(frames):
        fx, fy, fw, fh = _frame_rect(f)
        crop1 = im1.crop((fx, fy, fx + fw, fy + fh)) if (fw > 0 and fh > 0) else Image.new("RGBA", (0, 0), (0, 0, 0, 0))
        ref_1x_crops.append(crop1)
        if i < len(layout_cells) and "paste_box" in layout_cells[i]:
            ox, oy, pw, ph = layout_cells[i]["paste_box"]
            cell_boxes_ai.append((
                int(round(ox * sx_ai)),
                int(round(oy * sy_ai)),
                max(1, int(round(pw * sx_ai))),
                max(1, int(round(ph * sy_ai))),
            ))
        else:
            r, c = divmod(i, cols)
            cw_f = ai.width / float(cols)
            ch_f = ai.height / float(rows)
            cell_boxes_ai.append((int(round(c * cw_f)), int(round(r * ch_f)), max(1, int(round(cw_f))), max(1, int(round(ch_f)))))
        sil = np.array(crop1, dtype=np.uint8)[:, :, 3] >= 64 if (crop1.width > 0 and crop1.height > 0) else np.zeros((1, 1), dtype=bool)
        ref_masks_ai.append(sil)

    grid_dx, grid_dy = find_best_grid_offset(ai, cell_boxes_ai, ref_masks_ai, bg_rgb=bg_rgb, max_shift=16, step=2)
    if grid_dx != 0 or grid_dy != 0:
        print(f"  [grid-shift] {stem}: dx={grid_dx:+d}, dy={grid_dy:+d}")

    cell_w = ai.width / float(cols)
    cell_h = ai.height / float(rows)
    keyed_cells: list[Image.Image | None] = []
    for i, crop1 in enumerate(ref_1x_crops):
        if crop1.width <= 0 or crop1.height <= 0:
            keyed_cells.append(None)
            continue
        r, c = divmod(i, cols)
        x0 = max(0, min(ai.width - 1, int(round(c * cell_w)) + grid_dx))
        y0 = max(0, min(ai.height - 1, int(round(r * cell_h)) + grid_dy))
        x1 = max(x0 + 1, min(ai.width, int(round((c + 1) * cell_w)) + grid_dx))
        y1 = max(y0 + 1, min(ai.height, int(round((r + 1) * cell_h)) + grid_dy))
        sub = ai.crop((x0, y0, x1, y1))
        ox_ai, oy_ai, bw_ai, bh_ai = cell_boxes_ai[i]
        ref_paste_box = (ox_ai + grid_dx - x0, oy_ai + grid_dy - y0, bw_ai, bh_ai)
        if kind == "fire" or max(bg_rgb) < 20:
            cell = key_additive_black(
                sub, ref_1x=crop1, ref_paste_box=ref_paste_box, bleed_radius=2
            )
        else:
            cell = chroma_key_cell(
                sub, bg_rgb=bg_rgb, ref_1x=crop1, ref_paste_box=ref_paste_box, bleed_radius=2
            )
        keyed_cells.append(cell)

    # Unified global scale `s_global` + direct 1x global-anchor registration (eliminates height bounce!)
    anchor_mode = "center" if kind == "fire" else "foot_centroid"
    aligned_4x, align_info = align_frames_global(
        keyed_cells,
        ref_1x_crops,
        scale_factor=4,
        anchor_mode=anchor_mode,
        iou_refine=True,
        alpha_thresh=24 if kind == "fire" else 64,
    )

    out = Image.new("RGBA", (im1.width * 4, im1.height * 4), (0, 0, 0, 0))
    for i, slot_4x in enumerate(aligned_4x):
        fx, fy, fw, fh = get_frame_rect(meta, i)
        if fw <= 0 or fh <= 0:
            continue
        write_logical_frame_to_atlas(out, voronoi_alpha_bleed(slot_4x, radius=2), meta, i, scale=4)

    out_p = d / f"{stem}_4x.webp"
    _atomic_save_webp(out_p, out, lossless=True)
    update_atlas_metadata(meta_p, hd_track_b=True)
    print(f"Baked {out_p} ({out.width}x{out.height}, {len(frames)}f, s_global={align_info['s_global']:.4f})")
    return out_p


def prepare_fbp(idx: int) -> Path:
    d = GRAPHICS / "fbp"
    stem = f"fbp_{idx:03d}"
    im1 = Image.open(d / f"{stem}_1x.webp").convert("RGB")
    out_dir = TMP_ROOT / "fbp"
    out_dir.mkdir(parents=True, exist_ok=True)
    out_png = out_dir / f"{stem}_in.png"
    # Pad to native 43:24 (1376x768) to prevent model aspect-ratio stretch/cropping
    padded, content_box = pad_to_native_aspect(
        im1,
        target_size=(NATIVE_W, NATIVE_H),
        bg_rgb=(0, 0, 0),
        resample=Image.Resampling.NEAREST,
    )
    padded.save(out_png, format="PNG")
    layout = {
        "kind": "fbp",
        "id": idx,
        "stem": stem,
        "canvas_size": [NATIVE_W, NATIVE_H],
        "content_box": list(content_box),
        "out_size": [im1.width * 4, im1.height * 4],
    }
    (out_dir / f"{stem}_layout.json").write_text(json.dumps(layout, indent=2))
    print(f"Prepared {out_png} ({NATIVE_W}x{NATIVE_H} 43:24 padded, content_box={content_box})")
    return out_png


def bake_fbp(idx: int, ai_path: Path, archive_raw: bool = True) -> Path:
    d = GRAPHICS / "fbp"
    stem = f"fbp_{idx:03d}"
    p1 = d / f"{stem}_1x.webp"
    ai_raw = Image.open(ai_path).convert("RGB")
    layout_p = TMP_ROOT / "fbp" / f"{stem}_layout.json"

    if archive_raw:
        save_raw_output(
            "fbp",
            stem,
            ai_raw,
            input_1x_path=p1 if p1.is_file() else None,
            grid={"canvas_w": NATIVE_W, "canvas_h": NATIVE_H},
            chroma_bg="#000000",
            model="track_b_fbp",
        )

    if layout_p.is_file():
        layout = json.loads(layout_p.read_text(encoding="utf-8"))
        cbox = tuple(int(v) for v in layout["content_box"])
        csize = tuple(int(v) for v in layout.get("canvas_size", [NATIVE_W, NATIVE_H]))
        osize = tuple(int(v) for v in layout.get("out_size", [1280, 800]))
        ai = unpad_from_native_aspect(ai_raw, cbox, out_size=osize, src_canvas_size=csize)
    else:
        ai = ai_raw.resize((1280, 800), Image.Resampling.LANCZOS)

    out_p = d / f"{stem}_4x.webp"
    _atomic_save_webp(out_p, ai, lossless=False, quality=92)
    update_atlas_metadata(d / f"{stem}.json", hd_track_b=True)
    print(f"Baked {out_p} ({ai.width}x{ai.height})")
    return out_p


def main() -> None:
    ap = argparse.ArgumentParser(description="Track-B 4x HD Battle Asset Remasterer")
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("status")

    pp = sub.add_parser("prepare")
    pp.add_argument("kind", choices=["f", "abc", "fire", "fbp"])
    pp.add_argument("ids", type=int, nargs="+")

    pb = sub.add_parser("bake")
    pb.add_argument("kind", choices=["f", "abc", "fire", "fbp"])
    pb.add_argument("id", type=int)
    pb.add_argument("ai_image", type=Path)

    args = ap.parse_args()
    if args.cmd == "status":
        cmd_status()
    elif args.cmd == "prepare":
        for i in args.ids:
            if args.kind == "fbp":
                prepare_fbp(i)
            else:
                prepare_sprite(args.kind, i)
    elif args.cmd == "bake":
        if args.kind == "fbp":
            bake_fbp(args.id, args.ai_image)
        else:
            bake_sprite(args.kind, args.id, args.ai_image)


if __name__ == "__main__":
    main()
