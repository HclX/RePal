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
import numpy as np
from PIL import Image, ImageFilter
from scipy.ndimage import binary_dilation, gaussian_filter

REPO_ROOT = Path(__file__).resolve().parents[1]
ASSETS_MAPS_HD = REPO_ROOT.parent / "RePal_Assets" / "assets" / "graphics" / "maps_hd"
ASSETS_MAPS_BIN = (
    REPO_ROOT.parent / "RePal_Assets" / "assets" / "maps"
    if (REPO_ROOT.parent / "RePal_Assets" / "assets" / "maps").is_dir()
    else REPO_ROOT / "site" / "assets" / "maps"
)
SITE_MAPS_HD = REPO_ROOT / "site" / "assets" / "graphics" / "maps_hd"

# Declarative registry of maps requiring open-water cutscene canvas extension / offshore cleanup.
# All coordinates are in 1x logical map pixels (0..2048).
MAP_WATER_EXTENSIONS: dict[int, dict] = {
    2: {
        "reason": (
            "Shengyu Village Dock (#5 盛渔村·菜市场与码头): "
            "s_1725 Fairy Island boat ride ride_npc_to(47,77) -> vp x=1344..1664, y=1120..1320; "
            "s_1eec Suzhou boat departure ride_npc_to(30,66) -> vp x=800..1120, y=944..1144; "
            "plus deterministic cleanup of offshore pure-open-water tiles (19, 8) to eliminate "
            "diffusion mudflat hallucinations far from any shoreline/pier/boat."
        ),
        # Target logical region covering the harbor & eastern boat-ride ocean
        "x0": 0,
        "x1": 1688,
        "y_bands": [
            {"row": 0, "y0": 792, "y1": 1304},
            {"row": 1, "y0": 1304, "y1": 1816},
            {"row": 2, "y0": 1816, "y1": 1984},
        ],
        "chunk_col_start": 0,
        "chunk_max_w": 512,
        # Pure open-water donor patch (100% opaque uniform Style D+ bay water, std ~2.0)
        "donor_rect_1x": (1220, 1200, 1360, 1340),
        # DOS map_002.bin lower/upper tile IDs that are strictly flat open water (+ water wave glints)
        "pure_water_tiles": [19, 8, 9, 6],
        "pure_water_hi_tiles": [0, 49, 50, 115],
        # Protect >= 24 logical px (96 px at 4x) around EVERY non-water tile (piers, boats, cliffs, trees)
        "safe_margin_1x": 24,
        # Only fill transparent ocean holes inside x >= fill_void_x0 (leaves outer forest void untouched!)
        "fill_void_x0": 512,
        "feather_hd_px": 48,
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


def _build_offshore_pure_water_mask_1x(
    map_id: int,
    pure_water_tiles: list[int],
    safe_margin_1x: int,
    pure_water_hi_tiles: list[int] | None = None,
    maps_bin_root: Path | None = None,
) -> np.ndarray:
    """Return 2048x2048 bool mask of strictly offshore open-water 1x pixels.

    Marks every pixel covered by a non-water tile (or upper-layer prop/pier/boat/tree)
    and dilates that protected land/prop mask by `safe_margin_1x` so zero shoreline,
    pier, boat, or tree pixels are ever modified.
    """
    mbin = (maps_bin_root or ASSETS_MAPS_BIN) / f"map_{map_id:03d}.bin"
    arr = np.frombuffer(mbin.read_bytes(), dtype=np.uint8).reshape(128, 64, 2, 4)
    low = arr[:, :, :, 0].astype(np.int32) | ((arr[:, :, :, 1].astype(np.int32) & 0x10) << 4)
    hi = arr[:, :, :, 2].astype(np.int32) | ((arr[:, :, :, 3].astype(np.int32) & 0x10) << 4)

    water_set = [int(t) for t in pure_water_tiles]
    hi_set = [int(t) for t in (pure_water_hi_tiles if pure_water_hi_tiles is not None else [0])]
    is_water_cell = np.isin(low, water_set) & np.isin(hi, hi_set)
    non_water_mask = np.zeros((2048, 2048), dtype=bool)
    water_mask = np.zeros((2048, 2048), dtype=bool)

    tys, txs, hs = np.where(is_water_cell)
    for ty, tx, h in zip(tys.tolist(), txs.tolist(), hs.tolist()):
        px, py = tx * 32 + h * 16, ty * 16 + h * 8
        y0, y1 = max(0, py - 8), min(2048, py + 8)
        x0, x1 = max(0, px - 16), min(2048, px + 16)
        water_mask[y0:y1, x0:x1] = True

    ntys, ntxs, nhs = np.where(~is_water_cell)
    for ty, tx, h in zip(ntys.tolist(), ntxs.tolist(), nhs.tolist()):
        px, py = tx * 32 + h * 16, ty * 16 + h * 8
        # Tall upper-layer props (trees, roofs, piers) can extend upward from their base tile
        y0, y1 = max(0, py - 24), min(2048, py + 12)
        x0, x1 = max(0, px - 20), min(2048, px + 20)
        non_water_mask[y0:y1, x0:x1] = True

    if safe_margin_1x > 0:
        # Downsample 4x for fast circular-ish dilation, then upsample cleanly
        ds = 4
        nw_small = non_water_mask.reshape(512, ds, 512, ds).any(axis=(1, 3))
        iters = max(1, int(round(safe_margin_1x / float(ds))))
        nw_dil = binary_dilation(nw_small, iterations=iters)
        non_water_mask = np.repeat(np.repeat(nw_dil, ds, axis=0), ds, axis=1)

    return water_mask & (~non_water_mask)


def extend_map(map_id: int, maps_hd_root: Path, dry_run: bool = False) -> None:
    cfg = MAP_WATER_EXTENSIONS[map_id]
    mdir = maps_hd_root / f"map_{map_id:03d}"
    meta_path = mdir / "meta.json"
    if not meta_path.exists():
        raise FileNotFoundError(f"Missing {meta_path}")

    meta = json.loads(meta_path.read_text(encoding="utf-8"))
    scale = int(meta["scale"])
    rooms_by_name = {r["name"]: r for r in meta["rooms"]}

    x0, x1 = int(cfg["x0"]), int(cfg["x1"])
    y_min = min(b["y0"] for b in cfg["y_bands"])
    y_max = max(b["y1"] for b in cfg["y_bands"])
    full_w_hd = (x1 - x0) * scale
    full_h_hd = (y_max - y_min) * scale

    # 1. Composite all existing rooms overlapping [x0..x1, y_min..y_max]
    existing_layer = Image.new("RGBA", (full_w_hd, full_h_hd), (0, 0, 0, 0))
    for r in meta["rooms"]:
        rx0, ry0 = r["x"], r["y"]
        rx1, ry1 = rx0 + r["w"], ry0 + r["h"]
        if rx1 <= x0 or rx0 >= x1 or ry1 <= y_min or ry0 >= y_max:
            continue
        im = Image.open(mdir / r["file"]).convert("RGBA")
        ox = (rx0 - x0) * scale
        oy = (ry0 - y_min) * scale
        existing_layer.paste(im, (ox, oy))

    # 2. Extract pure-water donor patch directly from the composited map (works regardless of room splits)
    dx0, dy0, dx1, dy1 = cfg["donor_rect_1x"]
    donor_crop = existing_layer.crop((
        (dx0 - x0) * scale,
        (dy0 - y_min) * scale,
        (dx1 - x0) * scale,
        (dy1 - y_min) * scale,
    ))
    if donor_crop.getchannel("A").getextrema()[0] < 240:
        raise RuntimeError(
            f"Donor rect {cfg['donor_rect_1x']} on map_{map_id:03d} contains transparent pixels!"
        )

    blend_px = max(32, min(96, donor_crop.width // 4))
    seamless_tile = build_seamless_tile(donor_crop.convert("RGB"), blend=blend_px)
    ocean_rgb = np.array(tile_canvas(seamless_tile, full_w_hd, full_h_hd), dtype=np.float32)

    ex_rgba = np.array(existing_layer, dtype=np.uint8)
    ex_rgb = ex_rgba[:, :, :3].astype(np.float32)
    ex_a = ex_rgba[:, :, 3]

    # 3. Build offshore pure-water replacement weight `w_ocean` in [0, 1]
    pure_tiles = cfg.get("pure_water_tiles") or []
    feather_hd = int(cfg.get("feather_hd_px", 20))
    if pure_tiles:
        offshore_1x = _build_offshore_pure_water_mask_1x(
            map_id,
            pure_tiles,
            int(cfg.get("safe_margin_1x", 36)),
            pure_water_hi_tiles=cfg.get("pure_water_hi_tiles"),
        )
        sub_off_1x = offshore_1x[y_min:y_max, x0:x1]
        # Only fill transparent ocean void inside pure-water offshore region (and x >= fill_void_x0)
        fill_x0 = int(cfg.get("fill_void_x0", x0))
        sub_fill_1x = sub_off_1x.copy()
        if fill_x0 > x0:
            sub_fill_1x[:, : max(0, fill_x0 - x0)] = False

        # Smooth feather mask computed at 1x then upsampled to `scale`x (fast & artifact-free!)
        sigma_1x = max(1.5, feather_hd / (2.5 * scale))
        w_off_1x = gaussian_filter(sub_off_1x.astype(np.float32), sigma=sigma_1x)
        # Keep 0% replacement outside the un-eroded water mask near land
        w_off_hd = np.array(
            Image.fromarray(np.clip(w_off_1x * 255.0, 0, 255).astype(np.uint8)).resize(
                (full_w_hd, full_h_hd), Image.Resampling.BILINEAR
            ),
            dtype=np.float32,
        ) / 255.0
        fill_hd = np.repeat(np.repeat(sub_fill_1x, scale, axis=0), scale, axis=1)

        # Blend RGB where offshore pure-water mask is active OR where existing alpha is low inside fill_hd
        void_hd = (ex_a < 200) & fill_hd
        w_blend = np.where(void_hd, 1.0, w_off_hd)
        out_rgb = np.clip(ex_rgb * (1.0 - w_blend[:, :, None]) + ocean_rgb * w_blend[:, :, None], 0, 255).astype(np.uint8)
        out_a = np.where(fill_hd, 255, ex_a).astype(np.uint8)
        # Keep non-void existing pixels opaque; keep outer forest void transparent
        ocean_canvas = Image.fromarray(np.dstack([out_rgb, out_a]), "RGBA")
    else:
        ocean_canvas = Image.fromarray(ocean_rgb.astype(np.uint8), "RGB").convert("RGBA")
        feathered_alpha = feather_interior_alpha(existing_layer.getchannel("A"), feather_hd)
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
