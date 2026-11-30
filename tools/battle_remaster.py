#!/usr/bin/env python3
"""Unified 1x-to-4x Track-B HD remaster tool for RePal Battle Assets:
  - f/    (19 player battle sprite sheets)
  - abc/  (153 enemy battle sprite sheets)
  - fire/ (55 spell VFX sprite sheets)
  - fbp/  (72 battle backgrounds & cutscene CGs)

For multi-frame sprite sheets (f, abc, fire), packs all 1x frames onto a clean
solid `#FF00FF` chroma-key contact sheet (`prepare`), then chroma-keys, despills,
and places every 4x frame locked to its exact 1x bbox & foot-baseline (`bake`),
marking `"hdTrackB": true` in its `.json` metadata.

For full-screen 320x200 illustrations (fbp), prepares a crisp 1280x800 (or 1376x768)
reference input and bakes the AI output back to exact 1280x800 `fbp_XXX_4x.webp`.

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
import math
from pathlib import Path
import numpy as np
from PIL import Image
from scipy import ndimage

ROOT = Path(__file__).resolve().parent.parent
GRAPHICS = ROOT / "site" / "assets" / "graphics"
TMP_ROOT = ROOT / ".tmp" / "hd_battle"


def _frame_rect(f) -> tuple[int, int, int, int]:
    if isinstance(f, dict):
        return int(f["x"]), int(f["y"]), int(f["w"]), int(f["h"])
    return int(f[0]), int(f[1]), int(f[2]), int(f[3])


def _chroma_key_despill(im: Image.Image) -> Image.Image:
    """Chroma-key `#FF00FF` magenta background and strip purple fringe on 3px outer border.

    Uses connected background keying + 3-ring outer border despill across all brightness
    levels (including dark outlines where r, b <= 110) while leaving interior purple
    clothing untouched.
    """
    arr = np.array(im.convert("RGBA"), dtype=np.float32)
    r, g, b, a = arr[..., 0], arr[..., 1], arr[..., 2], arr[..., 3]
    m = np.minimum(r, b) - g

    # 1. Seed pure magenta background (exterior + enclosed magenta holes like between legs)
    strict_bg = (m > 55.0) & (r > 130.0) & (b > 130.0) & (g < 145.0)
    # Soft magenta candidate reachable from strict_bg (captures JPEG 4:2:0 halo without eating interior purple)
    soft_bg = (m > 34.0) & (r > 85.0) & (b > 85.0) & (g < 145.0) & (np.abs(r - b) < 55.0)
    bg = strict_bg | (ndimage.binary_dilation(strict_bg, iterations=2) & soft_bg)

    # Zero out background pixels completely
    out_r = r.copy()
    out_g = g.copy()
    out_b = b.copy()
    out_a = a.copy()
    out_r[bg] = 0.0
    out_g[bg] = 0.0
    out_b[bg] = 0.0
    out_a[bg] = 0.0

    # 2. 3px outer border rings adjacent to background: strip magenta spill at ALL brightness levels
    d1 = ndimage.binary_dilation(bg, iterations=1) & ~bg
    d2 = ndimage.binary_dilation(bg, iterations=2) & ~bg & ~d1
    d3 = ndimage.binary_dilation(bg, iterations=3) & ~bg & ~d1 & ~d2

    # Soft-feather translucent magenta rim pixels on ring 1 & ring 2
    rim1_soft = d1 & (m > 22.0) & (np.abs(r - b) < 55.0)
    t1 = np.clip((m - 18.0) / 72.0, 0.0, 1.0)
    out_a = np.where(rim1_soft, np.clip(out_a * (1.0 - t1), 0.0, 255.0), out_a)

    rim2_soft = d2 & (m > 42.0) & (np.abs(r - b) < 50.0)
    t2 = np.clip((m - 38.0) / 80.0, 0.0, 0.75)
    out_a = np.where(rim2_soft, np.clip(out_a * (1.0 - t2), 0.0, 255.0), out_a)

    # Despill R and B by subtracting magenta excess (min(R, B) - G) on rings 1-3
    for ring, strength in ((d1, 1.0), (d2, 0.95), (d3, 0.80)):
        spill = np.where(ring & (m > 4.0), m * strength, 0.0)
        out_r = np.clip(out_r - spill, 0.0, 255.0)
        out_b = np.clip(out_b - spill, 0.0, 255.0)

    # Zero RGB on effectively invisible pixels to avoid dark/colored bleed under linear filtering
    inv = out_a < 10.0
    out_r[inv] = 0.0
    out_g[inv] = 0.0
    out_b[inv] = 0.0
    out_a[inv] = 0.0

    res = np.stack([out_r, out_g, out_b, out_a], axis=-1)
    return Image.fromarray(np.clip(np.rint(res), 0, 255).astype(np.uint8), "RGBA")


def cmd_status() -> None:
    for kind in ("f", "abc", "fire", "fbp"):
        d = GRAPHICS / kind
        if not d.is_dir():
            continue
        metas = sorted(d.glob("*.json"))
        if kind == "fbp":
            p1s = sorted(d.glob("*_1x.webp"))
            # fbp may not have json; check metadata file if present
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
    meta = json.loads((d / f"{stem}.json").read_text())
    frames = meta.get("frames") or []
    n = len(frames)
    if n == 0:
        raise ValueError(f"{stem} has 0 frames")

    mw = max(_frame_rect(f)[2] for f in frames)
    mh = max(_frame_rect(f)[3] for f in frames)
    pad = max(6, int(round(max(mw, mh) * 0.08)))
    cw, ch = mw + pad * 2, mh + pad * 2

    # Choose compact grid close to 16:9 / 4:3
    best_cols = max(1, min(n, int(math.ceil(math.sqrt(n * (ch / max(1, cw)) * 1.45)))))
    rows = int(math.ceil(n / best_cols))

    sheet = Image.new("RGB", (best_cols * cw, rows * ch), (255, 0, 255))
    for i, f in enumerate(frames):
        x, y, w, h = _frame_rect(f)
        crop = im1.crop((x, y, x + w, y + h))
        r, c = divmod(i, best_cols)
        ox = c * cw + (cw - w) // 2
        oy = r * ch + (ch - h) // 2
        sheet.paste(crop, (ox, oy), crop)

    out_dir = TMP_ROOT / kind
    out_dir.mkdir(parents=True, exist_ok=True)
    out_png = out_dir / f"{stem}_in.png"
    sheet.save(out_png)
    layout = {
        "kind": kind,
        "id": idx,
        "stem": stem,
        "n": n,
        "cols": best_cols,
        "rows": rows,
        "cw": cw,
        "ch": ch,
    }
    (out_dir / f"{stem}_layout.json").write_text(json.dumps(layout, indent=2))
    print(f"Prepared {out_png} ({sheet.width}x{sheet.height}, {n}f, {best_cols}x{rows})")
    return out_png


def bake_sprite(kind: str, idx: int, ai_path: Path) -> Path:
    d = GRAPHICS / kind
    stem = f"{kind}_{idx:03d}"
    layout = json.loads((TMP_ROOT / kind / f"{stem}_layout.json").read_text())
    meta_p = d / f"{stem}.json"
    meta = json.loads(meta_p.read_text())
    frames = meta.get("frames") or []
    im1 = Image.open(d / f"{stem}_1x.webp").convert("RGBA")
    ai = Image.open(ai_path).convert("RGBA")

    cols, rows = int(layout["cols"]), int(layout["rows"])
    cell_w = ai.width / float(cols)
    cell_h = ai.height / float(rows)

    out = Image.new("RGBA", (im1.width * 4, im1.height * 4), (0, 0, 0, 0))
    for i, f in enumerate(frames):
        r, c = divmod(i, cols)
        x0 = int(round(c * cell_w))
        y0 = int(round(r * cell_h))
        x1 = int(round((c + 1) * cell_w))
        y1 = int(round((r + 1) * cell_h))
        cell = _chroma_key_despill(ai.crop((x0, y0, x1, y1)))
        b4 = cell.getbbox()

        fx, fy, fw, fh = _frame_rect(f)
        b1 = im1.crop((fx, fy, fx + fw, fy + fh)).getbbox()
        if b4 and b1:
            spr = cell.crop(b4)
            target_h = (b1[3] - b1[1]) * 4
            scale = target_h / max(1, spr.height)
            if spr.width * scale > fw * 4:
                scale = (fw * 4) / max(1, spr.width)
            nw = max(1, min(fw * 4, int(round(spr.width * scale))))
            nh = max(1, min(fh * 4, int(round(spr.height * scale))))
            spr_r = spr.resize((nw, nh), Image.LANCZOS)
            cx_1x = ((b1[0] + b1[2]) / 2.0) * 4
            dx = max(0, min(fw * 4 - nw, int(round(cx_1x - nw / 2.0))))
            dy = max(0, min(fh * 4 - nh, b1[3] * 4 - nh))
            out.paste(spr_r, (fx * 4 + dx, fy * 4 + dy), spr_r)

    out_p = d / f"{stem}_4x.webp"
    out.save(out_p, format="WEBP", lossless=True, exact=True, method=4)
    meta["hdTrackB"] = True
    meta_p.write_text(json.dumps(meta, ensure_ascii=False))
    print(f"Baked {out_p} ({out.width}x{out.height}, {len(frames)}f)")
    return out_p


def prepare_fbp(idx: int) -> Path:
    d = GRAPHICS / "fbp"
    stem = f"fbp_{idx:03d}"
    im1 = Image.open(d / f"{stem}_1x.webp").convert("RGB")
    out_dir = TMP_ROOT / "fbp"
    out_dir.mkdir(parents=True, exist_ok=True)
    out_png = out_dir / f"{stem}_in.png"
    im1.resize((1280, 800), Image.NEAREST).save(out_png)
    print(f"Prepared {out_png} (1280x800)")
    return out_png


def bake_fbp(idx: int, ai_path: Path) -> Path:
    d = GRAPHICS / "fbp"
    stem = f"fbp_{idx:03d}"
    ai = Image.open(ai_path).convert("RGB").resize((1280, 800), Image.LANCZOS)
    out_p = d / f"{stem}_4x.webp"
    ai.save(out_p, format="WEBP", quality=92, method=4)
    meta_p = d / f"{stem}.json"
    meta = json.loads(meta_p.read_text()) if meta_p.exists() else {}
    meta["hdTrackB"] = True
    meta_p.write_text(json.dumps(meta, ensure_ascii=False))
    print(f"Baked {out_p} (1280x800)")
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
