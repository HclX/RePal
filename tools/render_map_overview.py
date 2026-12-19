#!/usr/bin/env python3
"""Deterministic stitched-overview & visual-QA renderer for RePal HD maps.

Generates:
  - `backup`:   full-resolution stitched PNG (+ bbox JSON sidecar) of current `maps_hd/map_XXX/`.
  - `triptych`: 3-panel stitched comparison (Original 1x DOS | Old HD | New Native-4x)
                plus optional full-resolution stitched PNG of the current baked map.
  - `crops`:    1:1 pixel-resolution detail & cross-tile seam inspection sheet.
  - `sbs`:      side-by-side live in-game BEFORE vs AFTER comparison sheet.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from PIL import Image, ImageDraw

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import track_b_pipeline as tb  # noqa: E402


def get_rooms_bbox_1x(map_dir: Path) -> tuple[int, int, int, int]:
    meta = json.loads((map_dir / "meta.json").read_text(encoding="utf-8"))
    rooms = meta.get("rooms") or []
    if not rooms:
        raise RuntimeError(f"No rooms found in {map_dir / 'meta.json'}")
    bx0 = min(int(r["x"]) for r in rooms)
    by0 = min(int(r["y"]) for r in rooms)
    bx1 = max(int(r["x"]) + int(r["w"]) for r in rooms)
    by1 = max(int(r["y"]) + int(r["h"]) for r in rooms)
    return (bx0, by0, bx1, by1)


def composite_chunks_4x(map_dir: Path, bbox_1x: tuple[int, int, int, int]) -> Image.Image:
    bx0, by0, bx1, by1 = bbox_1x
    meta = json.loads((map_dir / "meta.json").read_text(encoding="utf-8"))
    canvas = Image.new("RGBA", ((bx1 - bx0) * 4, (by1 - by0) * 4), (0, 0, 0, 255))
    for r in meta.get("rooms") or []:
        rx, ry, rw, rh = int(r["x"]), int(r["y"]), int(r["w"]), int(r["h"])
        ox0, oy0 = max(bx0, rx), max(by0, ry)
        ox1, oy1 = min(bx1, rx + rw), min(by1, ry + rh)
        if ox1 <= ox0 or oy1 <= oy0:
            continue
        im = Image.open(map_dir / r["file"]).convert("RGBA")
        sub = im.crop(((ox0 - rx) * 4, (oy0 - ry) * 4, (ox1 - rx) * 4, (oy1 - ry) * 4))
        canvas.paste(sub, ((ox0 - bx0) * 4, (oy0 - by0) * 4), sub)
    return canvas.convert("RGB")


def _load_old_aligned_4x(old_png: Path, target_bbox_1x: tuple[int, int, int, int]) -> Image.Image:
    """Place a backed-up old stitched PNG onto `target_bbox_1x` without aspect-ratio distortion."""
    im_old = Image.open(old_png).convert("RGB")
    tx0, ty0, tx1, ty1 = target_bbox_1x
    tw, th = (tx1 - tx0) * 4, (ty1 - ty0) * 4

    sidecar = old_png.with_suffix(old_png.suffix + ".bbox.json")
    if sidecar.is_file():
        ob = json.loads(sidecar.read_text(encoding="utf-8")).get("bbox_1x")
        if ob and len(ob) == 4:
            ox0, oy0, ox1, oy1 = [int(v) for v in ob]
            canvas = Image.new("RGB", (tw, th), (0, 0, 0))
            ix0, iy0 = max(tx0, ox0), max(ty0, oy0)
            ix1, iy1 = min(tx1, ox1), min(ty1, oy1)
            if ix1 > ix0 and iy1 > iy0:
                sub = im_old.crop(((ix0 - ox0) * 4, (iy0 - oy0) * 4, (ix1 - ox0) * 4, (iy1 - oy0) * 4))
                canvas.paste(sub, ((ix0 - tx0) * 4, (iy0 - ty0) * 4))
            return canvas

    # Fallback when no sidecar exists: top-left align at 1:1 4x pixels (crop/pad, never stretch!)
    if im_old.size == (tw, th):
        return im_old
    canvas = Image.new("RGB", (tw, th), (0, 0, 0))
    cw, ch = min(im_old.width, tw), min(im_old.height, th)
    canvas.paste(im_old.crop((0, 0, cw, ch)), (0, 0))
    return canvas


def backup_map_stitched(map_id: int, out_png: Path, maps_hd_root: Path | None = None) -> tuple[int, int, int, int]:
    mdir = (maps_hd_root or (tb.GFX / "maps_hd")) / f"map_{map_id:03d}"
    bbox = get_rooms_bbox_1x(mdir)
    im = composite_chunks_4x(mdir, bbox)
    out_png.parent.mkdir(parents=True, exist_ok=True)
    im.save(out_png)
    sidecar = out_png.with_suffix(out_png.suffix + ".bbox.json")
    sidecar.write_text(json.dumps({"map_id": map_id, "bbox_1x": list(bbox)}, indent=2), encoding="utf-8")
    print(f"Backed up map_{map_id:03d} bbox_1x={bbox} -> {out_png} {im.size}")
    return bbox


def build_stitched_triptych(
    map_id: int,
    out_triptych_png: Path,
    *,
    old_stitched_png: Path | None = None,
    out_new_full_png: Path | None = None,
    title: str = "",
    panel_max_w: int = 900,
    maps_hd_root: Path | None = None,
) -> tuple[int, int]:
    mdir = (maps_hd_root or (tb.GFX / "maps_hd")) / f"map_{map_id:03d}"
    bx0, by0, bx1, by1 = get_rooms_bbox_1x(mdir)
    full_1x = tb.render_map_1x_and_sort_y(map_id)[0]
    im_1x = Image.fromarray(full_1x[by0:by1, bx0:bx1, :3], "RGB")
    im_new = composite_chunks_4x(mdir, (bx0, by0, bx1, by1))
    if out_new_full_png is not None:
        out_new_full_png.parent.mkdir(parents=True, exist_ok=True)
        im_new.save(out_new_full_png)
        sidecar = out_new_full_png.with_suffix(out_new_full_png.suffix + ".bbox.json")
        sidecar.write_text(
            json.dumps({"map_id": map_id, "bbox_1x": [bx0, by0, bx1, by1]}, indent=2),
            encoding="utf-8",
        )

    w_nat, h_nat = im_new.size
    scale = min(1.0, panel_max_w / float(w_nat))
    pw, ph = max(1, int(round(w_nat * scale))), max(1, int(round(h_nat * scale)))

    panels: list[tuple[str, Image.Image, tuple[int, int, int]]] = [
        ("1. Original 1995 DOS (1x)", im_1x.resize((pw, ph), Image.Resampling.NEAREST), (200, 220, 255)),
    ]
    if old_stitched_png is not None and old_stitched_png.is_file():
        im_old = _load_old_aligned_4x(old_stitched_png, (bx0, by0, bx1, by1))
        panels.append(
            ("2. Old Baked HD (1K -> 4x)", im_old.resize((pw, ph), Image.Resampling.LANCZOS), (255, 155, 140))
        )
        new_lbl = "3. NEW Native-4x Style D+ (344x192 -> 1376x768)"
    else:
        new_lbl = "2. NEW Native-4x Style D+ (344x192 -> 1376x768)"
    panels.append((new_lbl, im_new.resize((pw, ph), Image.Resampling.LANCZOS), (125, 245, 160)))

    pad, hdr_h, cap_h = 12, 38, 24
    canvas = Image.new("RGB", (len(panels) * pw + (len(panels) + 1) * pad, hdr_h + cap_h + ph + pad), (20, 20, 24))
    draw = ImageDraw.Draw(canvas)
    draw.text(
        (14, 10),
        title or f"map_{map_id:03d} Full Stitched Overview -- Original 1x vs Old HD vs New Native-4x",
        fill=(242, 242, 246),
    )
    for idx, (lbl, pim, col) in enumerate(panels):
        x0 = pad + idx * (pw + pad)
        draw.text((x0 + 4, hdr_h + 4), lbl, fill=col)
        canvas.paste(pim, (x0, hdr_h + cap_h))

    out_triptych_png.parent.mkdir(parents=True, exist_ok=True)
    canvas.save(out_triptych_png)
    print(f"Saved stitched overview -> {out_triptych_png} {canvas.size} (native 4x={im_new.size})")
    return canvas.size


def _auto_seam_regions(new_size: tuple[int, int], count: int = 3, cw: int = 760, ch: int = 460) -> list[tuple[str, int, int, int, int]]:
    w, h = new_size
    cw, ch = min(cw, w), min(ch, h)
    fracs = [(0.35, 0.30, "Upper-Center Seam Zone"), (0.52, 0.52, "Center Interior Seam Zone"), (0.30, 0.68, "Lower-Left Seam Zone")]
    out = []
    for fx, fy, lbl in fracs[:count]:
        x0 = max(0, min(w - cw, int(round(w * fx - cw / 2))))
        y0 = max(0, min(h - ch, int(round(h * fy - ch / 2))))
        out.append((lbl, x0, y0, cw, ch))
    return out


def make_1to1_crops(
    new_full: Path,
    out_p: Path,
    *,
    old_full: Path | None = None,
    regions: list[tuple[str, int, int, int, int]] | None = None,
    title: str = "",
) -> tuple[int, int]:
    im_new = Image.open(new_full).convert("RGB")
    has_old = old_full is not None and old_full.is_file()
    if has_old:
        sidecar = new_full.with_suffix(new_full.suffix + ".bbox.json")
        if sidecar.is_file():
            tbbox = tuple(int(v) for v in json.loads(sidecar.read_text(encoding="utf-8"))["bbox_1x"])
            im_old = _load_old_aligned_4x(old_full, tbbox)
        else:
            im_old = _load_old_aligned_4x(old_full, (0, 0, im_new.width // 4, im_new.height // 4))
    else:
        im_old = None

    regs = regions or _auto_seam_regions(im_new.size)
    pad, hdr, cap = 12, 36, 24
    row_h = max(r[4] for r in regs)
    row_w = max(r[3] for r in regs)
    cols = 2 if has_old else 1
    canvas = Image.new("RGB", (cols * row_w + (cols + 1) * pad, hdr + len(regs) * (cap + row_h + pad) + pad), (20, 20, 24))
    draw = ImageDraw.Draw(canvas)
    draw.text((14, 10), title or "1:1 Pixel-Resolution Detail & Cross-Tile Seam Inspection", fill=(242, 242, 246))

    y = hdr
    for lbl, x0, y0, rw, rh in regs:
        x1 = min(im_new.width, x0 + rw)
        y1 = min(im_new.height, y0 + rh)
        x0 = max(0, x1 - rw)
        y0 = max(0, y1 - rh)
        cn = im_new.crop((x0, y0, x1, y1))
        if has_old and im_old is not None:
            co = im_old.crop((x0, y0, x1, y1))
            draw.text((pad + 4, y + 4), f"{lbl} -- OLD HD (1:1 px)", fill=(255, 160, 145))
            draw.text((2 * pad + row_w + 4, y + 4), f"{lbl} -- NEW Native-4x (1:1 px)", fill=(125, 245, 165))
            canvas.paste(co, (pad, y + cap))
            canvas.paste(cn, (2 * pad + row_w, y + cap))
        else:
            draw.text((pad + 4, y + 4), f"{lbl} -- NEW Native-4x (1:1 px)", fill=(125, 245, 165))
            canvas.paste(cn, (pad, y + cap))
        y += cap + row_h + pad

    out_p.parent.mkdir(parents=True, exist_ok=True)
    canvas.save(out_p)
    print(f"Saved 1:1 crops -> {out_p} {canvas.size}")
    return canvas.size


def make_ingame_sbs(before_p: Path, after_p: Path, out_p: Path, title: str = "", panel_max_w: int = 960) -> tuple[int, int]:
    b = Image.open(before_p).convert("RGB")
    a = Image.open(after_p).convert("RGB")
    w, h = b.size
    if a.size != (w, h):
        a = a.resize((w, h), Image.Resampling.LANCZOS)
    pw = min(panel_max_w, w)
    ph = int(round(h * (pw / float(w))))
    b2 = b.resize((pw, ph), Image.Resampling.LANCZOS)
    a2 = a.resize((pw, ph), Image.Resampling.LANCZOS)
    pad, hdr, cap = 12, 36, 24
    canvas = Image.new("RGB", (2 * pw + 3 * pad, hdr + cap + ph + pad), (20, 20, 24))
    draw = ImageDraw.Draw(canvas)
    draw.text((14, 10), title or "Live In-Game BEFORE vs AFTER Native-4x", fill=(242, 242, 246))
    draw.text((pad + 4, hdr + 4), "BEFORE (Old 1K -> 4x)", fill=(255, 160, 145))
    draw.text((2 * pad + pw + 4, hdr + 4), "AFTER (NEW Native-4x Style D+)", fill=(125, 245, 165))
    canvas.paste(b2, (pad, hdr + cap))
    canvas.paste(a2, (2 * pad + pw, hdr + cap))
    out_p.parent.mkdir(parents=True, exist_ok=True)
    canvas.save(out_p)
    print(f"Saved in-game SBS -> {out_p} {canvas.size}")
    return canvas.size


def main() -> None:
    ap = argparse.ArgumentParser(description="Render stitched map overviews and 1:1 seam crops for RePal.")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_bak = sub.add_parser("backup", help="Stitch and save current maps_hd/map_XXX/ before re-baking")
    p_bak.add_argument("--map", type=int, required=True)
    p_bak.add_argument("--out", type=Path, required=True)

    p_tri = sub.add_parser("triptych", help="Render 3-panel stitched overview (Original 1x | Old HD | New Native-4x)")
    p_tri.add_argument("--map", type=int, required=True)
    p_tri.add_argument("--out", type=Path, required=True)
    p_tri.add_argument("--old", type=Path, default=None, help="Optional backed-up old stitched PNG")
    p_tri.add_argument("--out-full", type=Path, default=None, help="Optional full-resolution stitched PNG of new map")
    p_tri.add_argument("--panel-max-w", type=int, default=900)
    p_tri.add_argument("--title", type=str, default="")

    p_crp = sub.add_parser("crops", help="Render 1:1 pixel-resolution seam & detail comparison crops")
    p_crp.add_argument("--new", type=Path, required=True)
    p_crp.add_argument("--out", type=Path, required=True)
    p_crp.add_argument("--old", type=Path, default=None)
    p_crp.add_argument("--regions-json", type=str, default="", help='JSON list of [label, x0, y0, w, h] in 4x px')
    p_crp.add_argument("--auto-seams", type=int, default=3)
    p_crp.add_argument("--title", type=str, default="")

    p_sbs = sub.add_parser("sbs", help="Render side-by-side live in-game BEFORE vs AFTER comparison")
    p_sbs.add_argument("--before", type=Path, required=True)
    p_sbs.add_argument("--after", type=Path, required=True)
    p_sbs.add_argument("--out", type=Path, required=True)
    p_sbs.add_argument("--title", type=str, default="")

    args = ap.parse_args()
    if args.cmd == "backup":
        backup_map_stitched(args.map, args.out)
    elif args.cmd == "triptych":
        build_stitched_triptych(
            args.map,
            args.out,
            old_stitched_png=args.old,
            out_new_full_png=args.out_full,
            title=args.title,
            panel_max_w=args.panel_max_w,
        )
    elif args.cmd == "crops":
        regs = [tuple(r) for r in json.loads(args.regions_json)] if args.regions_json else None
        make_1to1_crops(args.new, args.out, old_full=args.old, regions=regs, title=args.title)
    elif args.cmd == "sbs":
        make_ingame_sbs(args.before, args.after, args.out, title=args.title)


if __name__ == "__main__":
    main()
