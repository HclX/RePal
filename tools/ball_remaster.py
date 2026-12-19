#!/usr/bin/env python3
"""End-to-end 1x -> 4x HD remaster pipeline for Chinese Paladin item icons (`ui/ball`).

Supports split per-icon WebPs (`graphics/ui/ball/ball_XXX_{1x,4x}.webp`, `"split": true`)
as well as legacy monolithic `ball_{1x,4x}.webp`, backed by shared `tools/remaster_lib/`.

Pipeline:
  1. prepare : Extract all non-empty 48x47 icons from split `ui/ball/ball_XXX_1x.webp`
               into 4x3 grids (12 icons/sheet) on adaptive chroma-key bg (`#FF00FF` or
               `#00E050`) with item names from `items.yaml`.
  2. bake    : Slice 4x3 AI output -> adaptive chroma-key & 1x-guided despill ->
               Voronoi 2px alpha-bleed (`a0_bright -> 0`) -> align to 1x bbox inside
               192x188 slot -> save per-icon RGBA PNG & archive raw AI PNG.
  3. assemble: Write all baked per-icon PNGs into split `ui/ball/ball_XXX_4x.webp`
               (or legacy `ui/ball_4x.webp` when not split).
  4. qc      : Deterministic Auto-QC across all icons (IoU, RGB correlation, chroma leak,
               a0_bright, edge_bright, empty check) -> `.tmp/hd_ball/qc_report.json`.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import pathlib
import sys
from typing import Dict, List

import numpy as np
import yaml
from PIL import Image, ImageFilter

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from remaster_lib.matting import choose_chroma_bg, chroma_key_cell, voronoi_alpha_bleed
from remaster_lib.packing import is_split_atlas, load_ui_frame, save_ui_frame, save_ui_frames
from remaster_lib.qc import compute_a0_bright_pct
from remaster_lib.raw_store import save_raw_output

REPAL = TOOLS_DIR.parent
ASSETS = pathlib.Path(os.environ.get("REPAL_ASSETS_DIR", str(REPAL / "site" / "assets")))
UI_DIR = ASSETS / "graphics" / "ui"
BALL_JSON = UI_DIR / "ball.json"
ITEMS_YAML = ASSETS / "data" / "items.yaml"

WORK_DIR = REPAL / ".tmp" / "hd_ball"
SHEETS_DIR = WORK_DIR / "sheets"
BAKED_DIR = WORK_DIR / "baked"
MANIFEST_PATH = WORK_DIR / "manifest.json"
QC_PATH = WORK_DIR / "qc_report.json"

COLS = 4
ROWS = 3
PER_SHEET = COLS * ROWS
PAD = 24  # 24px chroma margin around 192x188 icon -> 240x236 cell


def load_icon_names() -> Dict[int, str]:
    raw = yaml.safe_load(ITEMS_YAML.read_text(encoding="utf-8"))
    items = raw["items"] if isinstance(raw, dict) else raw
    by_icon: Dict[int, List[str]] = {}
    for it in items:
        if not isinstance(it, dict):
            continue
        iid = it.get("icon_id")
        if iid is None:
            iid = it.get("bitmap")
        if iid is not None:
            name = (it.get("name") or "").strip()
            if name and name not in by_icon.setdefault(int(iid), []):
                by_icon[int(iid)].append(name)
    return {k: "/".join(v[:2]) for k, v in by_icon.items()}


def cmd_prepare() -> None:
    meta = json.loads(BALL_JSON.read_text(encoding="utf-8"))
    names = load_icon_names()

    SHEETS_DIR.mkdir(parents=True, exist_ok=True)
    BAKED_DIR.mkdir(parents=True, exist_ok=True)

    non_empty = []
    for idx, (x, y, w, h) in enumerate(meta["frames"]):
        crop = load_ui_frame(UI_DIR, "ball", idx, tier="1x", meta=meta)
        if crop is not None and crop.getbbox() is not None:
            non_empty.append((idx, x, y, crop.width, crop.height, crop))

    if not non_empty:
        raise SystemExit(f"No non-empty ball icons found under {UI_DIR}")

    max_w = max(r[3] for r in non_empty)
    max_h = max(r[4] for r in non_empty)
    cell_w = max_w * 4 + PAD * 2
    cell_h = max_h * 4 + PAD * 2

    sheets = []
    for s_idx in range(0, len(non_empty), PER_SHEET):
        chunk = non_empty[s_idx : s_idx + PER_SHEET]
        sheet_num = s_idx // PER_SHEET

        # Pick adaptive chroma bg across this sheet's 1x icons (`#FF00FF` vs `#00E050`)
        strip_w = sum(it[3] for it in chunk)
        strip_h = max(it[4] for it in chunk)
        probe = Image.new("RGBA", (max(1, strip_w), max(1, strip_h)), (0, 0, 0, 0))
        px_off = 0
        for it in chunk:
            probe.paste(it[5], (px_off, 0))
            px_off += it[3]
        bg_rgb, bg_hex = choose_chroma_bg(probe, category="ball")

        canvas = Image.new("RGBA", (COLS * cell_w, ROWS * cell_h), (*bg_rgb, 255))
        cells_meta = []
        for pos, (icon_id, fx, fy, fw, fh, crop) in enumerate(chunk):
            c = pos % COLS
            r = pos // COLS
            up = crop.resize((fw * 4, fh * 4), Image.Resampling.NEAREST)
            ox = c * cell_w + (cell_w - up.width) // 2
            oy = r * cell_h + (cell_h - up.height) // 2
            up_arr = np.array(up, dtype=np.uint8)
            sub_arr = np.array(canvas.crop((ox, oy, ox + up.width, oy + up.height)), dtype=np.uint8)
            op = up_arr[:, :, 3] >= 128
            sub_arr[op, :3] = up_arr[op, :3]
            sub_arr[op, 3] = 255
            canvas.paste(Image.fromarray(sub_arr, "RGBA"), (ox, oy))
            cells_meta.append(
                {
                    "pos": pos,
                    "icon_id": icon_id,
                    "name": names.get(icon_id, f"item_{icon_id}"),
                    "rect_1x": [fx, fy, fw, fh],
                    "paste_box": [ox, oy, up.width, up.height],
                }
            )
        out_p = SHEETS_DIR / f"sheet_{sheet_num:02d}_in.png"
        canvas.convert("RGB").save(out_p, "PNG")
        sheets.append(
            {
                "sheet": sheet_num,
                "input_path": str(out_p),
                "cols": COLS,
                "rows": ROWS,
                "cell_w": cell_w,
                "cell_h": cell_h,
                "bg_rgb": list(bg_rgb),
                "bg_hex": bg_hex,
                "count": len(chunk),
                "cells": cells_meta,
            }
        )

    MANIFEST_PATH.write_text(
        json.dumps(
            {"total_non_empty": len(non_empty), "split": is_split_atlas(UI_DIR, "ball", meta=meta), "sheets": sheets},
            ensure_ascii=False,
            indent=2,
        )
    )
    print(
        f"Prepared {len(sheets)} sheets ({len(non_empty)} non-empty icons, "
        f"{COLS}x{ROWS} grid, {COLS*cell_w}x{ROWS*cell_h}px) -> {MANIFEST_PATH}"
    )


def cmd_bake(sheet_num: int, hd_path: str, archive_raw: bool = True) -> None:
    manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    smeta = manifest["sheets"][sheet_num]
    meta = json.loads(BALL_JSON.read_text(encoding="utf-8"))
    raw_ai = Image.open(hd_path).convert("RGBA")
    rw, rh = raw_ai.size

    cols, rows = int(smeta["cols"]), int(smeta["rows"])
    cell_w_in = int(smeta["cell_w"])
    cell_h_in = int(smeta["cell_h"])
    sx_ai = rw / float(max(1, cols * cell_w_in))
    sy_ai = rh / float(max(1, rows * cell_h_in))
    bg_raw = smeta.get("bg_rgb", [255, 0, 255])
    bg_rgb = (int(bg_raw[0]), int(bg_raw[1]), int(bg_raw[2]))
    bg_hex = str(smeta.get("bg_hex", f"#{bg_rgb[0]:02X}{bg_rgb[1]:02X}{bg_rgb[2]:02X}"))
    BAKED_DIR.mkdir(parents=True, exist_ok=True)

    if archive_raw:
        save_raw_output(
            "ball",
            f"sheet_{sheet_num:02d}",
            raw_ai,
            grid={"cols": cols, "rows": rows, "cell_w": smeta["cell_w"], "cell_h": smeta["cell_h"]},
            chroma_bg=bg_hex,
            model="track_b_ball",
        )

    for cell in smeta["cells"]:
        pos = int(cell["pos"])
        icon_id = int(cell["icon_id"])
        fx, fy, fw, fh = [int(v) for v in cell["rect_1x"]]
        c_idx = pos % cols
        r_idx = pos // cols

        raw_x0 = (c_idx * rw) // cols
        raw_x1 = ((c_idx + 1) * rw) // cols
        raw_y0 = (r_idx * rh) // rows
        raw_y1 = ((r_idx + 1) * rh) // rows

        trim_x = 8 if (raw_x1 - raw_x0) > 40 else 0
        trim_y = 8 if (raw_y1 - raw_y0) > 40 else 0
        x0 = raw_x0 + (trim_x if c_idx > 0 else 3)
        x1 = raw_x1 - (trim_x if c_idx + 1 < cols else 3)
        y0 = raw_y0 + (trim_y if r_idx > 0 else 3)
        y1 = raw_y1 - (trim_y if r_idx + 1 < rows else 3)

        ref_1x = load_ui_frame(UI_DIR, "ball", icon_id, tier="1x", meta=meta)
        sub = raw_ai.crop((x0, y0, x1, y1))
        if "paste_box" in cell:
            pb_ox, pb_oy, pb_w, pb_h = [int(v) for v in cell["paste_box"]]
        else:
            pb_w, pb_h = fw * 4, fh * 4
            pb_ox = c_idx * cell_w_in + (cell_w_in - pb_w) // 2
            pb_oy = r_idx * cell_h_in + (cell_h_in - pb_h) // 2
        ref_paste_box = (
            int(round(pb_ox * sx_ai)) - x0,
            int(round(pb_oy * sy_ai)) - y0,
            max(1, int(round(pb_w * sx_ai))),
            max(1, int(round(pb_h * sy_ai))),
        )
        clean = chroma_key_cell(
            sub, bg_rgb=bg_rgb, ref_1x=ref_1x, ref_paste_box=ref_paste_box, bleed_radius=2
        )

        tw, th = fw * 4, fh * 4
        slot = Image.new("RGBA", (tw, th), (0, 0, 0, 0))
        bb_ai = clean.getbbox()
        bb_1x = ref_1x.getbbox() if ref_1x is not None else None
        if bb_ai and bb_1x:
            ai_crop = clean.crop(bb_ai)
            b1_w = (bb_1x[2] - bb_1x[0]) * 4
            b1_h = (bb_1x[3] - bb_1x[1]) * 4
            # Special case: icon 95 (披风) was hard-cropped in 1x; center nicely with 12px margin
            if icon_id == 95:
                b1_w, b1_h = tw - 24, th - 24
                cx1, cy1 = tw / 2.0, th / 2.0
            else:
                cx1 = (bb_1x[0] + bb_1x[2]) * 2.0
                cy1 = (bb_1x[1] + bb_1x[3]) * 2.0
            scale = min(b1_w / max(1, ai_crop.width), b1_h / max(1, ai_crop.height))
            nw = max(1, min(tw, round(ai_crop.width * scale)))
            nh = max(1, min(th, round(ai_crop.height * scale)))
            resized = ai_crop.resize((nw, nh), Image.Resampling.LANCZOS)
            px0 = max(0, min(tw - nw, round(cx1 - nw / 2.0)))
            py0 = max(0, min(th - nh, round(cy1 - nh / 2.0)))
            slot.alpha_composite(resized, (px0, py0))

        slot = voronoi_alpha_bleed(slot, radius=2)
        slot.save(BAKED_DIR / f"icon_{icon_id:03d}.png", "PNG")

    print(f"Baked sheet {sheet_num:02d} ({smeta['count']} icons, bg={bg_hex}) from {hd_path}")


def cmd_assemble() -> None:
    meta = json.loads(BALL_JSON.read_text(encoding="utf-8"))
    split_mode = is_split_atlas(UI_DIR, "ball", meta=meta)
    placed = 0
    if split_mode:
        for idx in range(len(meta["frames"])):
            p = BAKED_DIR / f"icon_{idx:03d}.png"
            if p.exists():
                with Image.open(p) as raw_ic:
                    ic = voronoi_alpha_bleed(raw_ic.convert("RGBA"), radius=2)
                save_ui_frame(UI_DIR, "ball", idx, ic, tier="4x", meta=meta, lossless=True)
                placed += 1
    else:
        pending_icons: list[tuple[int, Image.Image]] = []
        for idx in range(len(meta["frames"])):
            p = BAKED_DIR / f"icon_{idx:03d}.png"
            if p.exists():
                with Image.open(p) as raw_ic:
                    ic = voronoi_alpha_bleed(raw_ic.convert("RGBA"), radius=2)
                pending_icons.append((idx, ic))
                placed += 1
        if pending_icons:
            save_ui_frames(UI_DIR, "ball", pending_icons, tier="4x", meta=meta, lossless=True)
    target_desc = str(UI_DIR / "ball" / "ball_XXX_4x.webp") if split_mode else str(UI_DIR / "ball_4x.webp")
    print(f"Assembled {placed} icons into {target_desc} (lossless RGBA, split={split_mode})")


def cmd_qc() -> None:
    meta = json.loads(BALL_JSON.read_text(encoding="utf-8"))
    names = load_icon_names()

    results = []
    counts = {"pass": 0, "warn": 0, "fail": 0}
    tot_a0_b = tot_a0 = tot_edge_b = tot_edge = 0

    for idx in range(len(meta["frames"])):
        c1 = load_ui_frame(UI_DIR, "ball", idx, tier="1x", meta=meta)
        if c1 is None or c1.getbbox() is None:
            continue
        c4 = load_ui_frame(UI_DIR, "ball", idx, tier="4x", meta=meta)
        if c4 is None:
            counts["fail"] += 1
            results.append({"icon_id": idx, "name": names.get(idx, ""), "status": "fail", "reasons": ["missing_4x"]})
            continue

        fw, fh = c1.size
        c4_ds = c4.resize((fw, fh), Image.Resampling.BILINEAR)
        arr1 = np.array(c1, dtype=np.uint8)
        arr4_ds = np.array(c4_ds, dtype=np.uint8)
        a1 = arr1[:, :, 3] >= 128
        a4 = arr4_ds[:, :, 3] >= 128
        inter = int((a1 & a4).sum())
        union = int((a1 | a4).sum())
        iou = inter / max(1, union)

        h1 = np.zeros(24, dtype=np.float64)
        h4 = np.zeros(24, dtype=np.float64)
        if a1.any():
            rgb1 = arr1[a1, :3]
            h1[0:8] = np.bincount(rgb1[:, 0] // 32, minlength=8)
            h1[8:16] = np.bincount(rgb1[:, 1] // 32, minlength=8)
            h1[16:24] = np.bincount(rgb1[:, 2] // 32, minlength=8)
        if a4.any():
            rgb4 = arr4_ds[a4, :3]
            h4[0:8] = np.bincount(rgb4[:, 0] // 32, minlength=8)
            h4[8:16] = np.bincount(rgb4[:, 1] // 32, minlength=8)
            h4[16:24] = np.bincount(rgb4[:, 2] // 32, minlength=8)
        col = float(np.dot(h1, h4) / max(1e-6, math.sqrt(float(np.dot(h1, h1))) * math.sqrt(float(np.dot(h4, h4)))))

        # Full-res matting checks (chroma leak, a0_bright, edge_bright)
        arr4 = np.array(c4, dtype=np.uint8)
        r4 = arr4[:, :, 0].astype(np.float32)
        g4 = arr4[:, :, 1].astype(np.float32)
        b4 = arr4[:, :, 2].astype(np.float32)
        a4_full = arr4[:, :, 3]
        luma = 0.299 * r4 + 0.587 * g4 + 0.114 * b4

        a0_mask = a4_full == 0
        a0_t = int(a0_mask.sum())
        a0_b = int((a0_mask & (luma > 180.0)).sum())
        a0_bright_pct = compute_a0_bright_pct(arr4)

        fg_mask = ~a0_mask
        fg_cnt = int(fg_mask.sum())
        mag_leak = fg_mask & (r4 > 170) & (b4 > 170) & (g4 < 110) & ((r4 - g4) > 75) & ((b4 - g4) > 75)
        grn_leak = fg_mask & (g4 > 170) & ((g4 - np.maximum(r4, b4)) > 75)
        leak = int((mag_leak | grn_leak).sum())

        adj_a0 = np.array(
            Image.fromarray(a0_mask.astype(np.uint8) * 255, "L").filter(ImageFilter.MaxFilter(3))
        ) > 0
        edge_mask = (a4_full >= 240) & adj_a0
        edge_t = int(edge_mask.sum())
        edge_b = int((edge_mask & (luma > 190.0)).sum())

        tot_a0_b += a0_b
        tot_a0 += a0_t
        tot_edge_b += edge_b
        tot_edge += edge_t
        leak_pct = leak * 100.0 / max(1, fg_cnt)

        reasons = []
        if fg_cnt < 100:
            reasons.append("empty")
        if iou < 0.45 and idx != 95:
            reasons.append(f"low_iou:{iou:.2f}")
        if col < 0.65:
            reasons.append(f"low_col:{col:.2f}")
        if leak_pct > 0.5:
            reasons.append(f"chroma_leak:{leak_pct:.2f}%")
        if a0_bright_pct > 0.5:
            reasons.append(f"a0_bright:{a0_bright_pct:.2f}%")

        if "empty" in reasons or (iou < 0.30 and idx != 95) or leak_pct > 2.0:
            status = "fail"
        elif reasons:
            status = "warn"
        else:
            status = "pass"
        counts[status] += 1
        results.append(
            {
                "icon_id": idx,
                "name": names.get(idx, ""),
                "status": status,
                "iou": round(iou, 3),
                "col": round(col, 3),
                "leak_pct": round(leak_pct, 3),
                "a0_bright": a0_b,
                "a0_bright_pct": round(a0_bright_pct, 3),
                "reasons": reasons,
            }
        )

    WORK_DIR.mkdir(parents=True, exist_ok=True)
    QC_PATH.write_text(json.dumps({"counts": counts, "icons": results}, ensure_ascii=False, indent=2))
    print(
        f"Ball Auto-QC ({len(results)} icons): pass={counts['pass']} warn={counts['warn']} fail={counts['fail']} | "
        f"global a0_bright={tot_a0_b*100/max(1,tot_a0):.2f}% edge_bright={tot_edge_b*100/max(1,tot_edge):.2f}%"
    )
    for r in results:
        if r["status"] != "pass":
            print(
                f"  icon_{r['icon_id']:03d} [{r['status'].upper():4s}] {r['name']:12s} "
                f"iou={r.get('iou',0):.2f} col={r.get('col',0):.2f} leak={r.get('leak_pct',0):.2f}% "
                f"{' '.join(r['reasons'])}"
            )


def main() -> None:
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("prepare")
    p_bake = sub.add_parser("bake")
    p_bake.add_argument("sheet", type=int)
    p_bake.add_argument("hd_path", type=str)
    sub.add_parser("assemble")
    sub.add_parser("qc")
    args = ap.parse_args()
    if args.cmd == "prepare":
        cmd_prepare()
    elif args.cmd == "bake":
        cmd_bake(args.sheet, args.hd_path)
    elif args.cmd == "assemble":
        cmd_assemble()
    elif args.cmd == "qc":
        cmd_qc()


if __name__ == "__main__":
    main()
