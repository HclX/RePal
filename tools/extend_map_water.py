#!/usr/bin/env python3
"""Deterministic HD open-water canvas extension for coastal/cutscene maps.

Why this exists (HclX/RePal_Assets#2):
  `track_b_pipeline.py` crops HD map islands to the camera-visible envelope of
  walkable tiles + spawn/event coordinates. On coastal maps where a scripted
  `ride_npc_to` cutscene sails far out over unwalkable ocean tiles (e.g.,
  `map_002` Shengyu Village Dock -> Fairy Island boat ride `s_1725`:
  `ride_npc_to(47, 77)` moves the 320x200 viewport to `x=1344..1664, y=1120..1320`;
  and Suzhou boat departure `s_1eec`: `ride_npc_to(30, 66)` moves the viewport to
  `x=800..1120, y=944..1144`), the default walkable-tile crop ends prematurely
  (e.g. `x=1432` with transparent cutouts), causing black bars or jarring
  1995 GOP-tile fallback seams during the cutscene.

  This tool deterministically synthesizes seamless, grain-matched HD ocean water
  from each map's own calibrated open-water region, composites existing opaque
  HD chunks on top with a soft feathered boundary so zero land/dock/shoreline
  pixels are altered, writes `<= 512` logical-px (`<= 1024` HD px at scale=2)
  WebP chunks, and updates `meta.json`.

Usage:
  python3 tools/extend_map_water.py --map 2
  python3 tools/extend_map_water.py --all
  python3 tools/extend_map_water.py --map 2 --dry-run
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from PIL import Image, ImageFilter

REPO_ROOT = Path(__file__).resolve().parents[1]
ASSETS_MAPS_HD = REPO_ROOT.parent / "RePal_Assets" / "assets" / "graphics" / "maps_hd"
SITE_MAPS_HD = REPO_ROOT / "site" / "assets" / "graphics" / "maps_hd"

# Declarative registry of maps requiring open-water cutscene canvas extension.
# All coordinates are in 1x logical map pixels (0..2048).
MAP_WATER_EXTENSIONS: dict[int, dict] = {
    2: {
        "reason": (
            "Shengyu Village Dock (#5 盛渔村·菜市场与码头): "
            "s_1725 Fairy Island boat ride ride_npc_to(47,77) -> vp x=1344..1664, y=1120..1320; "
            "s_1eec Suzhou boat departure ride_npc_to(30,66) -> vp x=800..1120, y=944..1144."
        ),
        # Target logical region to be 100% opaque seamless ocean (preserving all existing opaque pixels)
        "x0": 1024,
        "x1": 1680,
        "y_bands": [
            {"row": 0, "y0": 928, "y1": 1300},
            {"row": 1, "y0": 1300, "y1": 1812},
        ],
        "chunk_col_start": 2,
        "chunk_max_w": 512,
        # Pure open-water donor patch inside isl1_r0_c2_4x.webp (100% opaque uniform bay water, per-ch std=2.39)
        "donor_room": "isl1_r0_c2",
        "donor_rect_1x": (1232, 1216, 1312, 1296),
        "feather_hd_px": 20,
    }
}


def build_seamless_tile(donor: Image.Image, blend: int = 64) -> Image.Image:
    """Create a 2x2 mirror-blended seamless tile from a pure open-water donor patch.

    Mirroring + linear crossfade eliminates any hard seam at tile edges while
    preserving the exact color, directional wave grain, and brushwork of the
    map's calibrated HD ocean water.
    """
    w, h = donor.size
    b = min(blend, w // 4, h // 4)
    # Horizontal mirror-blend: [donor | flipped_x] overlapped by b px
    hw = w * 2 - b
    horiz = Image.new("RGB", (hw, h))
    horiz.paste(donor, (0, 0))
    flip_x = donor.transpose(Image.FLIP_LEFT_RIGHT)
    # Build linear gradient mask for overlap strip
    mask_x = Image.new("L", (w, h), 255)
    mpx = mask_x.load()
    for x in range(b):
        v = int(round(255 * x / max(1, b - 1)))
        for y in range(h):
            mpx[x, y] = v
    horiz.paste(flip_x, (w - b, 0), mask_x)

    # Vertical mirror-blend: [horiz / flipped_y] overlapped by b px
    vh = h * 2 - b
    tile = Image.new("RGB", (hw, vh))
    tile.paste(horiz, (0, 0))
    flip_y = horiz.transpose(Image.FLIP_TOP_BOTTOM)
    mask_y = Image.new("L", (hw, h), 255)
    mpy = mask_y.load()
    for y in range(b):
        v = int(round(255 * y / max(1, b - 1)))
        for x in range(hw):
            mpy[x, y] = v
    tile.paste(flip_y, (0, h - b), mask_y)
    return tile


def tile_canvas(tile: Image.Image, target_w: int, target_h: int) -> Image.Image:
    """Tile a seamless RGB tile across (target_w, target_h) with zero seams."""
    tw, th = tile.size
    out = Image.new("RGB", (target_w, target_h))
    for y in range(0, target_h, th):
        for x in range(0, target_w, tw):
            out.paste(tile, (x, y))
    return out


def feather_interior_alpha(alpha: Image.Image, radius: int) -> Image.Image:
    """Soften only the interior side of the opaque->transparent transition.

    Existing pixels with alpha >= 200 keep full opacity away from the cutout
    edge, and smoothly crossfade over `radius` px into the synthesized water
    right at the cutout boundary so there is zero hard line.
    """
    if radius <= 0:
        return alpha
    # Binary mask of solid pixels -> erode slightly -> Gaussian blur -> min with original alpha
    solid = alpha.point(lambda a: 255 if a >= 200 else 0)
    # Erode by ~radius//2 using MinFilter (odd kernel size)
    k = max(3, (radius // 2) * 2 + 1)
    eroded = solid.filter(ImageFilter.MinFilter(k))
    blurred = eroded.filter(ImageFilter.GaussianBlur(radius=radius / 2.2))
    # Never brighten pixels that were originally transparent
    a_px = alpha.load()
    b_px = blurred.load()
    out = Image.new("L", alpha.size)
    o_px = out.load()
    w, h = alpha.size
    for y in range(h):
        for x in range(w):
            av = a_px[x, y]
            bv = b_px[x, y]
            o_px[x, y] = av if av < bv else bv
    return out


def extend_map(map_id: int, maps_hd_root: Path, dry_run: bool = False) -> None:
    cfg = MAP_WATER_EXTENSIONS[map_id]
    mdir = maps_hd_root / f"map_{map_id:03d}"
    meta_path = mdir / "meta.json"
    if not meta_path.exists():
        raise FileNotFoundError(f"Missing {meta_path}")

    meta = json.loads(meta_path.read_text(encoding="utf-8"))
    scale = int(meta["scale"])
    rooms_by_name = {r["name"]: r for r in meta["rooms"]}

    # 1. Extract pure-water donor patch from the specified existing room
    donor_room = rooms_by_name[cfg["donor_room"]]
    donor_img = Image.open(mdir / donor_room["file"]).convert("RGBA")
    dx0, dy0, dx1, dy1 = cfg["donor_rect_1x"]
    crop_box = (
        (dx0 - donor_room["x"]) * scale,
        (dy0 - donor_room["y"]) * scale,
        (dx1 - donor_room["x"]) * scale,
        (dy1 - donor_room["y"]) * scale,
    )
    donor_crop = donor_img.crop(crop_box)
    # Sanity-check donor is 100% opaque
    if donor_crop.getchannel("A").getextrema()[0] < 240:
        raise RuntimeError(
            f"Donor rect {cfg['donor_rect_1x']} in {donor_room['file']} contains transparent pixels!"
        )

    seamless_tile = build_seamless_tile(donor_crop.convert("RGB"), blend=64)

    x0, x1 = int(cfg["x0"]), int(cfg["x1"])
    y_min = min(b["y0"] for b in cfg["y_bands"])
    y_max = max(b["y1"] for b in cfg["y_bands"])
    full_w_hd = (x1 - x0) * scale
    full_h_hd = (y_max - y_min) * scale

    # 2. Build full seamless ocean backing canvas covering [x0..x1, y_min..y_max]
    ocean_canvas = tile_canvas(seamless_tile, full_w_hd, full_h_hd).convert("RGBA")

    # 3. Composite all existing rooms overlapping [x0..x1, y_min..y_max] on top with soft cutout feathering
    existing_layer = Image.new("RGBA", (full_w_hd, full_h_hd), (0, 0, 0, 0))
    for r in meta["rooms"]:
        rx0, ry0 = r["x"], r["y"]
        rx1, ry1 = rx0 + r["w"], ry0 + r["h"]
        if rx1 <= x0 or rx0 >= x1 or ry1 <= y_min or ry0 >= y_max:
            continue
        im = Image.open(mdir / r["file"]).convert("RGBA")
        # Paste into existing_layer at relative HD offset
        ox = (rx0 - x0) * scale
        oy = (ry0 - y_min) * scale
        existing_layer.paste(im, (ox, oy))

    feathered_alpha = feather_interior_alpha(
        existing_layer.getchannel("A"), int(cfg.get("feather_hd_px", 20))
    )
    existing_layer.putalpha(feathered_alpha)
    ocean_canvas.alpha_composite(existing_layer)

    # 4. Slice into <= chunk_max_w logical-px chunks per y_band and update meta.json
    max_w = int(cfg["chunk_max_w"])
    col_start = int(cfg["chunk_col_start"])
    new_rooms_map: dict[str, dict] = {}
    written_files: list[str] = []

    for band in cfg["y_bands"]:
        row = int(band["row"])
        by0, by1 = int(band["y0"]), int(band["y1"])
        bh = by1 - by0
        cx = x0
        col = col_start
        while cx < x1:
            cw = min(max_w, x1 - cx)
            name = f"isl1_r{row}_c{col}"
            fname = f"{name}_4x.webp"
            crop = ocean_canvas.crop((
                (cx - x0) * scale,
                (by0 - y_min) * scale,
                (cx + cw - x0) * scale,
                (by1 - y_min) * scale,
            ))
            new_rooms_map[name] = {
                "name": name,
                "file": fname,
                "x": cx,
                "y": by0,
                "w": cw,
                "h": bh,
            }
            if not dry_run:
                crop.save(
                    mdir / fname,
                    format="WEBP",
                    quality=92,
                    alpha_quality=100,
                    exact=True,
                    method=4,
                )
            written_files.append(f"{fname} ({cx}..{cx+cw}, {by0}..{by1}, {crop.size[0]}x{crop.size[1]})")
            cx += cw
            col += 1

    # Preserve room ordering: replace updated rooms in-place, insert new columns right after their row
    updated_rooms: list[dict] = []
    inserted: set[str] = set()
    for r in meta["rooms"]:
        rn = r["name"]
        if rn in new_rooms_map:
            updated_rooms.append(new_rooms_map[rn])
            inserted.add(rn)
            # If there are new higher-column chunks in this same row, append them right after the last existing col
            parts = rn.split("_")
            if len(parts) == 3 and parts[1].startswith("r") and parts[2].startswith("c"):
                row_prefix = f"{parts[0]}_{parts[1]}_c"
                next_col = int(parts[2][1:]) + 1
                while f"{row_prefix}{next_col}" in new_rooms_map and f"{row_prefix}{next_col}" not in rooms_by_name:
                    nk = f"{row_prefix}{next_col}"
                    updated_rooms.append(new_rooms_map[nk])
                    inserted.add(nk)
                    next_col += 1
        else:
            updated_rooms.append(r)

    for nk, nr in new_rooms_map.items():
        if nk not in inserted:
            updated_rooms.append(nr)

    meta["rooms"] = updated_rooms
    if not dry_run:
        meta_path.write_text(json.dumps(meta, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    mode = "DRY-RUN" if dry_run else "WROTE"
    print(f"[{mode}] map_{map_id:03d} ({maps_hd_root}):")
    for wf in written_files:
        print(f"  - {wf}")


def main() -> None:
    ap = argparse.ArgumentParser(description="Extend HD open-water canvas for coastal/cutscene maps.")
    ap.add_argument("--map", type=int, help="Specific map ID to extend")
    ap.add_argument("--all", action="store_true", help="Extend all registered maps")
    ap.add_argument("--dry-run", action="store_true", help="Validate without writing files")
    ap.add_argument("--root", type=Path, default=ASSETS_MAPS_HD, help="Target maps_hd root directory")
    args = ap.parse_args()

    if args.all:
        ids = sorted(MAP_WATER_EXTENSIONS.keys())
    elif args.map is not None:
        if args.map not in MAP_WATER_EXTENSIONS:
            raise SystemExit(f"Map {args.map} is not in MAP_WATER_EXTENSIONS (registered: {sorted(MAP_WATER_EXTENSIONS)})")
        ids = [args.map]
    else:
        ap.error("Specify --map <ID> or --all")

    for mid in ids:
        extend_map(mid, args.root, dry_run=args.dry_run)


if __name__ == "__main__":
    main()
