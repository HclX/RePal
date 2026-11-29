#!/usr/bin/env python3
"""Issue #38 zero-quota asset memory optimizations:
  1. Split monolithic `ui/rgm` (114.5 MB decoded) and `ui/ball` (38.8 MB decoded)
     into per-frame WebPs (`graphics/ui/{name}/{name}_{idx:03}_{1x|4x}.webp`) with `"split": true`.
  2. Downsample full-screen effect atlases `mgo_635_4x` (96.8 MB) and `mgo_610_4x` (64.5 MB)
     to exact 2x (pal-render auto-detects `tex.width / meta.w == 2`, saving 121 MB RAM).
  3. Tightly trim-pack sparse MGO atlases `mgo_259` (80% empty) and `mgo_516` (94% empty)
     with `"trim": [[ox, oy, orig_w, orig_h], ...]` in 1x logical pixels, preserving 100%
     identical rendering & logical frame dimensions while saving ~44 MB RAM.
"""
from __future__ import annotations

import json
import math
import sys
from pathlib import Path
import numpy as np
from PIL import Image


def split_ui_atlas(gfx_dir: Path, name: str, remove_monolith: bool = True) -> None:
    ui_dir = gfx_dir / "ui"
    meta_p = ui_dir / f"{name}.json"
    p1 = ui_dir / f"{name}_1x.webp"
    p4 = ui_dir / f"{name}_4x.webp"
    meta = json.loads(meta_p.read_text())
    if meta.get("split") and not p4.exists():
        print(f"[ui/{name}] Already split; skipping.")
        return

    im1 = Image.open(p1).convert("RGBA")
    im4 = Image.open(p4).convert("RGBA")
    scale = max(1, im4.width // max(1, meta["w"]))
    out_dir = ui_dir / name
    out_dir.mkdir(parents=True, exist_ok=True)

    written = 0
    for idx, rect in enumerate(meta["frames"]):
        x, y, w, h = rect
        if w <= 0 or h <= 0:
            continue
        c1 = im1.crop((x, y, x + w, y + h))
        c4 = im4.crop((x * scale, y * scale, (x + w) * scale, (y + h) * scale))
        c1.save(out_dir / f"{name}_{idx:03d}_1x.webp", format="WEBP", lossless=True, exact=True, method=4)
        c4.save(out_dir / f"{name}_{idx:03d}_4x.webp", format="WEBP", lossless=True, exact=True, method=4)
        written += 1

    meta["split"] = True
    meta_p.write_text(json.dumps(meta, ensure_ascii=False))
    if remove_monolith:
        p1.unlink(missing_ok=True)
        p4.unlink(missing_ok=True)
    print(f"[ui/{name}] Split {written} frames into {out_dir} (removed monoliths={remove_monolith})")


def downsample_mgo_to_2x(gfx_dir: Path, mgo_id: int) -> None:
    mgo_dir = gfx_dir / "mgo"
    meta = json.loads((mgo_dir / f"mgo_{mgo_id:03d}.json").read_text())
    p4 = mgo_dir / f"mgo_{mgo_id:03d}_4x.webp"
    im = Image.open(p4).convert("RGBA")
    tw, th = int(meta["w"]) * 2, int(meta["h"]) * 2
    if im.size == (tw, th):
        print(f"[mgo_{mgo_id:03d}] Already 2x ({tw}x{th}); skipping.")
        return
    old_mb = im.width * im.height * 4 / (1024 * 1024)
    im2 = im.resize((tw, th), Image.LANCZOS)
    im2.save(p4, format="WEBP", lossless=True, exact=True, method=4)
    new_mb = tw * th * 4 / (1024 * 1024)
    print(f"[mgo_{mgo_id:03d}] Downsampled {im.width}x{im.height} ({old_mb:.1f} MB) -> {tw}x{th} ({new_mb:.1f} MB)")


def trim_pack_mgo(gfx_dir: Path, mgo_id: int) -> None:
    mgo_dir = gfx_dir / "mgo"
    meta_p = mgo_dir / f"mgo_{mgo_id:03d}.json"
    p1 = mgo_dir / f"mgo_{mgo_id:03d}_1x.webp"
    p4 = mgo_dir / f"mgo_{mgo_id:03d}_4x.webp"
    meta = json.loads(meta_p.read_text())
    if meta.get("trim"):
        print(f"[mgo_{mgo_id:03d}] Already trim-packed; skipping.")
        return

    im1 = Image.open(p1).convert("RGBA")
    im4 = Image.open(p4).convert("RGBA")
    arr1 = np.array(im1)
    arr4 = np.array(im4)
    scale = max(1, im4.width // max(1, meta["w"]))
    old_mb = im4.width * im4.height * 4 / (1024 * 1024)

    # Compute tight 1x-grid-aligned bounding box covering non-transparent pixels in BOTH 1x and 4x
    items = []
    for idx, (fx, fy, fw, fh) in enumerate(meta["frames"]):
        if fw <= 0 or fh <= 0:
            items.append((idx, None, [0, 0, 0, 0], None, None))
            continue
        sub1 = arr1[fy:fy + fh, fx:fx + fw, 3]
        sub4 = arr4[fy * scale:(fy + fh) * scale, fx * scale:(fx + fw) * scale, 3]
        # Downsample 4x alpha max into 1x grid so we never clip a single 4x pixel
        sub4_1x = sub4.reshape(fh, scale, fw, scale).max(axis=(1, 3))
        mask = (sub1 > 0) | (sub4_1x > 0)
        ys, xs = np.where(mask)
        if len(xs) == 0:
            # Keep 1x1 transparent placeholder at (0, 0)
            ox, oy, tw, th = 0, 0, 1, 1
        else:
            ox = int(xs.min())
            oy = int(ys.min())
            tw = int(xs.max()) - ox + 1
            th = int(ys.max()) - oy + 1
        c1 = im1.crop((fx + ox, fy + oy, fx + ox + tw, fy + oy + th))
        c4 = im4.crop(((fx + ox) * scale, (fy + oy) * scale, (fx + ox + tw) * scale, (fy + oy + th) * scale))
        items.append((idx, (tw, th), [ox, oy, fw, fh], c1, c4))

    # Shelf-pack sorted by height descending (with 2px padding in 1x)
    pad = 2
    valid_items = [it for it in items if it[1] is not None]
    total_area = sum((it[1][0] + pad) * (it[1][1] + pad) for it in valid_items)
    max_w = max(it[1][0] + pad * 2 for it in valid_items)
    target_w = max(max_w, int(math.ceil(math.sqrt(total_area * 1.15))))

    valid_sorted = sorted(valid_items, key=lambda it: (-it[1][1], -it[1][0]))
    placed = {}
    cx, cy, row_h = pad, pad, 0
    sheet_w = 0
    for idx, (tw, th), _trim, _c1, _c4 in valid_sorted:
        if cx + tw + pad > target_w and cx > pad:
            cx = pad
            cy += row_h + pad
            row_h = 0
        placed[idx] = (cx, cy, tw, th)
        cx += tw + pad
        sheet_w = max(sheet_w, cx)
        row_h = max(row_h, th)
    sheet_h = cy + row_h + pad

    out1 = Image.new("RGBA", (sheet_w, sheet_h), (0, 0, 0, 0))
    out4 = Image.new("RGBA", (sheet_w * scale, sheet_h * scale), (0, 0, 0, 0))
    new_frames = []
    new_trim = []
    for idx, size, tr, c1, c4 in items:
        if size is None:
            new_frames.append([0, 0, 0, 0])
            new_trim.append([0, 0, 0, 0])
        else:
            px, py, tw, th = placed[idx]
            out1.paste(c1, (px, py))
            out4.paste(c4, (px * scale, py * scale))
            new_frames.append([px, py, tw, th])
            new_trim.append(tr)

    out1.save(p1, format="WEBP", lossless=True, exact=True, method=4)
    out4.save(p4, format="WEBP", lossless=True, exact=True, method=4)
    meta["w"] = sheet_w
    meta["h"] = sheet_h
    meta["frames"] = new_frames
    meta["trim"] = new_trim
    meta_p.write_text(json.dumps(meta, ensure_ascii=False))
    new_mb = (sheet_w * scale) * (sheet_h * scale) * 4 / (1024 * 1024)
    print(f"[mgo_{mgo_id:03d}] Trim-packed {im4.width}x{im4.height} ({old_mb:.1f} MB) -> {sheet_w*scale}x{sheet_h*scale} ({new_mb:.1f} MB)")


def convert_maps_hd_occluders_to_mask_only(gfx_dir: Path) -> None:
    """Convert all Track-B HD map occluder pages to alpha-only lossless WebP masks (`maskOnly: true`)."""
    maps_root = gfx_dir / "maps_hd"
    if not maps_root.is_dir():
        return
    total_before = 0
    total_after = 0
    converted_maps = 0
    converted_pages = 0
    for meta_p in sorted(maps_root.glob("map_*/meta.json")):
        meta = json.loads(meta_p.read_text())
        occ = meta.get("occluders")
        if not isinstance(occ, dict):
            continue
        if occ.get("maskOnly"):
            continue
        pages = list(occ.get("pages") or [])
        if not pages and occ.get("file"):
            pages = [occ["file"]]
        if not pages:
            continue
        map_dir = meta_p.parent
        for pf in pages:
            pp = map_dir / pf
            if not pp.exists():
                continue
            total_before += pp.stat().st_size
            im = Image.open(pp).convert("RGBA")
            arr = np.array(im)
            # Zero RGB channels, keep alpha channel bit-for-bit identical
            arr[..., 0] = 0
            arr[..., 1] = 0
            arr[..., 2] = 0
            Image.fromarray(arr, "RGBA").save(pp, format="WEBP", lossless=True, exact=True, method=4)
            total_after += pp.stat().st_size
            converted_pages += 1
        occ["maskOnly"] = True
        meta_p.write_text(json.dumps(meta, ensure_ascii=False, separators=(",", ":")))
        converted_maps += 1
    if converted_maps:
        saved_mb = (total_before - total_after) / (1024 * 1024)
        pct = 100.0 * (total_before - total_after) / max(1, total_before)
        print(
            f"[maps_hd] Converted {converted_maps} maps ({converted_pages} occluder pages) to maskOnly: "
            f"{total_before/1024/1024:.2f} MiB -> {total_after/1024/1024:.2f} MiB "
            f"(-{saved_mb:.2f} MiB, -{pct:.1f}%)"
        )
    else:
        print("[maps_hd] All maps already maskOnly; skipping.")


def main() -> None:
    gfx_dir = Path(sys.argv[1]) if len(sys.argv) > 1 else Path("/home/xuan/Projects/pal/RePal_Assets/assets/graphics")
    split_ui_atlas(gfx_dir, "rgm")
    split_ui_atlas(gfx_dir, "ball")
    downsample_mgo_to_2x(gfx_dir, 635)
    downsample_mgo_to_2x(gfx_dir, 610)
    trim_pack_mgo(gfx_dir, 259)
    trim_pack_mgo(gfx_dir, 516)
    convert_maps_hd_occluders_to_mask_only(gfx_dir)


if __name__ == "__main__":
    main()
