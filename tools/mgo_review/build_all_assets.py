#!/usr/bin/env python3
"""Build maps_data.json (with cached 1x/4x map previews + adjacent map transitions)
and battle_data.json (abc, f, fbp, fire) for the unified RePal Asset Review UI.
"""
from __future__ import annotations

import glob
import hashlib
import json
import os
import sys
from pathlib import Path
from PIL import Image
import yaml

ROOT = Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(ROOT / "tools"))

ASSETS = ROOT / "site" / "assets"
DATA = ASSETS / "data"
MAPS_HD = ASSETS / "graphics" / "maps_hd"
REVIEW_DIR = Path(__file__).resolve().parent
PREV_MAPS_DIR = REVIEW_DIR / "previews" / "maps"
PREV_MAPS_DIR.mkdir(parents=True, exist_ok=True)


def file_sha1_short(p: Path) -> str:
    return hashlib.sha1(p.read_bytes()).hexdigest()[:10] if p.exists() else ""


def build_maps_and_transitions() -> dict:
    import track_b_pipeline as tb

    scenes_raw = yaml.safe_load((DATA / "scenes.yaml").read_text())
    scenes = scenes_raw.get("scenes", scenes_raw)
    events_raw = yaml.safe_load((DATA / "events.yaml").read_text())
    events = events_raw.get("events", events_raw)
    ev_by_id = {e["id"]: e for e in events}
    scene_by_id = {s["id"]: s for s in scenes}

    # Load all scripts
    all_scripts: dict = {}
    for p in sorted((DATA / "scripts").glob("*.yaml")):
        d = yaml.safe_load(p.read_text())
        if isinstance(d, dict):
            all_scripts.update(d["scripts"] if "scripts" in d and isinstance(d["scripts"], dict) else d)

    # Map ID -> scene names
    map_scenes: dict[int, list[dict]] = {}
    for s in scenes:
        map_scenes.setdefault(int(s["map_id"]), []).append(s)

    hd_dirs = sorted(MAPS_HD.glob("map_*"))
    hd_ids: set[int] = set()
    maps_list = []

    for mdir in hd_dirs:
        meta_p = mdir / "meta.json"
        if not meta_p.exists():
            continue
        mid = int(mdir.name.split("_")[1])
        hd_ids.add(mid)
        meta = json.loads(meta_p.read_text())
        rooms = meta.get("rooms", [])
        if not rooms:
            continue
        meta_hash = file_sha1_short(meta_p)
        p1_out = PREV_MAPS_DIR / f"map_{mid:03d}_1x.webp"
        p4_out = PREV_MAPS_DIR / f"map_{mid:03d}_4x.webp"
        stamp_p = PREV_MAPS_DIR / f"map_{mid:03d}.hash"

        if not (p1_out.exists() and p4_out.exists() and stamp_p.exists() and stamp_p.read_text().strip() == meta_hash):
            x0 = min(r["x"] for r in rooms)
            y0 = min(r["y"] for r in rooms)
            x1 = max(r["x"] + r["w"] for r in rooms)
            y1 = max(r["y"] + r["h"] for r in rooms)
            w, h = max(1, x1 - x0), max(1, y1 - y0)

            full_1x_arr, _, _ = tb.render_map_1x_and_sort_y(mid)
            im1 = Image.fromarray(full_1x_arr, "RGBA").crop((x0, y0, x1, y1))

            # Composite 4x (stored at meta['scale']) at 1x or up to 1200px wide for crisp review
            target_w = min(1200, w * int(meta.get("scale", 2)))
            s4 = target_w / float(w)
            tw, th = max(1, int(round(w * s4))), max(1, int(round(h * s4)))
            im4 = Image.new("RGBA", (tw, th), (0, 0, 0, 255))
            for r in rooms:
                ch = Image.open(mdir / r["file"]).convert("RGBA")
                dx = int(round((r["x"] - x0) * s4))
                dy = int(round((r["y"] - y0) * s4))
                dx1 = int(round((r["x"] + r["w"] - x0) * s4))
                dy1 = int(round((r["y"] + r["h"] - y0) * s4))
                cw = max(1, dx1 - dx)
                ch_h = max(1, dy1 - dy)
                im4.alpha_composite(ch.resize((cw, ch_h), Image.LANCZOS), (dx, dy))

            bg1 = Image.new("RGBA", im1.size, (0, 0, 0, 255))
            bg1.alpha_composite(im1)
            bg1.convert("RGB").resize((tw, th), Image.NEAREST).save(p1_out, "WEBP", quality=88, method=4)
            im4.convert("RGB").save(p4_out, "WEBP", quality=88, method=4)
            stamp_p.write_text(meta_hash)

        snames = [s.get("name", f"Scene #{s['id']}") for s in map_scenes.get(mid, [])]
        sids = [int(s["id"]) for s in map_scenes.get(mid, [])]
        maps_list.append({
            "id": mid,
            "key": f"map_{mid:03d}",
            "name": " / ".join(snames) if snames else f"Map {mid:03d}",
            "scenes": sids,
            "chunks": len(rooms),
            "occluders": len(meta.get("occluders", {}).get("strips", [])),
            "img_1x": f"/tools/mgo_review/previews/maps/map_{mid:03d}_1x.webp?v={meta_hash}",
            "img_4x": f"/tools/mgo_review/previews/maps/map_{mid:03d}_4x.webp?v={meta_hash}",
            "hash_4x": meta_hash,
        })

    # Discover adjacent map transitions via scene_change in event trigger/enter scripts
    def find_scene_changes(roots: list[str], max_hops: int = 3) -> set[int]:
        seen: set[str] = set()
        frontier = {r for r in roots if r and r in all_scripts}
        targets: set[int] = set()
        for _ in range(max_hops):
            nxt: set[str] = set()
            for lbl in frontier:
                if lbl in seen:
                    continue
                seen.add(lbl)
                for st in all_scripts.get(lbl, []) or []:
                    if not isinstance(st, dict):
                        continue
                    if st.get("op") == "scene_change":
                        sid = st.get("scene_id") or (st.get("args") or [0])[0]
                        if sid:
                            targets.add(int(sid))
                    for k in ("target", "on_no", "else_jump", "script", "script_id"):
                        v = st.get(k)
                        if isinstance(v, str) and v in all_scripts and v not in seen:
                            nxt.add(v)
            frontier = nxt
        return targets

    by_map = {m["id"]: m for m in maps_list}
    edges: set[tuple[int, int]] = set()
    for mid in sorted(hd_ids):
        roots = []
        for s in map_scenes.get(mid, []):
            if s.get("script_enter"):
                roots.append(s["script_enter"])
            for eid in range(s["event_start"], s["event_end"] + 1):
                e = ev_by_id.get(eid)
                if e and e.get("script_trigger"):
                    roots.append(e["script_trigger"])
        for tsid in find_scene_changes(roots):
            ts = scene_by_id.get(tsid)
            if not ts:
                continue
            tmid = int(ts["map_id"])
            if tmid != mid and tmid in hd_ids:
                a, b = (mid, tmid) if mid < tmid else (tmid, mid)
                edges.add((a, b))

    def _palette_hist(img_path: Path):
        import numpy as np
        arr = np.array(Image.open(img_path).convert("RGB"), dtype=np.float32)
        mask = arr.max(axis=2) > 12
        px = arr[mask] if mask.any() else np.zeros((1, 3), dtype=np.float32)
        hist = np.concatenate([
            np.histogram(px[:, c], bins=8, range=(0, 256))[0] for c in range(3)
        ]).astype(np.float32)
        hist /= max(1.0, float(hist.sum()))
        return hist

    hist_1x: dict[int, object] = {}
    hist_4x: dict[int, object] = {}
    prev_maps = REVIEW_DIR / "previews" / "maps"
    for mid in hd_ids:
        p1 = prev_maps / f"map_{mid:03d}_1x.webp"
        p4 = prev_maps / f"map_{mid:03d}_4x.webp"
        if p1.exists():
            hist_1x[mid] = _palette_hist(p1)
        if p4.exists():
            hist_4x[mid] = _palette_hist(p4)

    transitions = []
    for a, b in sorted(edges):
        ma, mb = by_map[a], by_map[b]
        import numpy as np
        sim_1x = float(np.minimum(hist_1x[a], hist_1x[b]).sum()) if (a in hist_1x and b in hist_1x) else 0.0
        sim_4x = float(np.minimum(hist_4x[a], hist_4x[b]).sum()) if (a in hist_4x and b in hist_4x) else 0.0
        drift_4x = max(0.0, sim_1x - sim_4x)
        transitions.append({
            "key": f"trans_{a:03d}_{b:03d}",
            "map_a": a,
            "map_b": b,
            "name_a": ma["name"],
            "name_b": mb["name"],
            "img_a": ma["img_4x"],
            "img_b": mb["img_4x"],
            "hash_4x": f"{ma['hash_4x']}_{mb['hash_4x']}",
            "sim_1x": round(sim_1x, 3),
            "sim_4x": round(sim_4x, 3),
            "drift_4x": round(drift_4x, 3),
            "continuous": sim_1x >= 0.78,
        })

    out = {"maps": maps_list, "transitions": transitions}
    (REVIEW_DIR / "maps_data.json").write_text(json.dumps(out, ensure_ascii=False))
    print(f"Wrote maps_data.json: {len(maps_list)} HD maps, {len(transitions)} adjacent transitions")
    return out


def build_battle_assets() -> dict:
    cats = [
        ("abc", "abc", "敌人战斗精灵 (ABC)", "abc_"),
        ("f", "f", "我方战斗角色 (F)", "f_"),
        ("fbp", "fbp", "战斗背景 / 剧情图 (FBP)", "fbp_"),
        ("fire", "fire", "法术特效 (FIRE)", "fire_"),
        ("ball", "ui/ball", "物品图标 (BALL)", "ball_"),
        ("rgm", "ui/rgm", "角色头像 (RGM)", "rgm_"),
    ]
    items = []
    for cat_id, sub, label, _prefix in cats:
        d = ASSETS / "graphics" / sub
        if not d.is_dir():
            continue
        for p1 in sorted(d.glob("*_1x.webp")):
            stem = p1.name.replace("_1x.webp", "")
            p4 = d / f"{stem}_4x.webp"
            meta_p = d / f"{stem}.json"
            frames = 1
            frames_rect = None
            hd_track_b = False
            if meta_p.exists():
                try:
                    m = json.loads(meta_p.read_text())
                    fl = m.get("frames")
                    if isinstance(fl, list):
                        frames = len(fl)
                        frames_rect = fl
                    elif isinstance(fl, int):
                        frames = fl
                    hd_track_b = bool(m.get("hdTrackB", False))
                except Exception:
                    pass
            elif cat_id in ("ball", "rgm"):
                hd_track_b = p4.exists()
            h4 = file_sha1_short(p4)
            entry = {
                "key": stem,
                "category": cat_id,
                "category_label": label,
                "name": stem.upper(),
                "frames": frames,
                "hdTrackB": hd_track_b,
                "img_1x": f"/site/assets/graphics/{sub}/{p1.name}",
                "img_4x": f"/site/assets/graphics/{sub}/{p4.name}?v={h4}" if p4.exists() else "",
                "hash_4x": h4,
            }
            if frames_rect:
                entry["frames_rect"] = frames_rect
            items.append(entry)
    out = {"items": items, "categories": {c[0]: c[2] for c in cats}}
    (REVIEW_DIR / "battle_data.json").write_text(json.dumps(out, ensure_ascii=False))
    print(f"Wrote battle_data.json: {len(items)} battle/sprite assets")
    return out


if __name__ == "__main__":
    import sys
    if "--battle-only" in sys.argv:
        build_battle_assets()
    elif "--maps-only" in sys.argv:
        build_maps_and_transitions()
    else:
        build_maps_and_transitions()
        build_battle_assets()
