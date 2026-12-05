#!/usr/bin/env python3
"""Offline static audit for narrow MAP.MKF wall/void leaks across all scenes.

Finds small vertex min-cuts (1 <= cut <= max_cut) separating playable areas
(scene entry positions and event surroundings) from large unblocked void
components (btm_spr == 0, >= min_void_tiles), and renders annotated PNGs
with a red sample path and yellow crosshairs on the cut tiles.

Usage:
    python3 tools/audit_map_leaks.py --assets ../RePal_Assets/assets --out /tmp/map_leak_audit
"""

import argparse
import glob
import json
import os
import re
from collections import defaultdict, deque

import yaml
from PIL import Image, ImageDraw

# Existing patches from crates/pal-core/src/game/mod.rs (`apply_known_map_wall_patches`)
KNOWN_PATCHES = {
    39: {(17, 90, 1)},
    45: {
        (17, 104, 1), (18, 104, 1), (19, 105, 0), (19, 105, 1), (20, 106, 0), (20, 106, 1),
        (29, 100, 1), (29, 99, 1), (26, 95, 1), (26, 96, 1), (27, 96, 0),
        (18, 88, 1), (18, 89, 0), (63, 87, 0),
    },
    60: {(47, 96, 0), (47, 97, 0), (63, 87, 0)},
    61: {
        (10, 87, 1),
        (28, 17, 1), (29, 18, 0), (29, 18, 1), (30, 19, 0),
        (30, 19, 1), (31, 20, 0), (31, 20, 1), (32, 21, 0),
    },
    70: {(47, 95, 1)},
    116: {(35, 40, 0), (35, 41, 0), (35, 42, 0), (34, 40, 0)},
    119: {(24, 11, 1), (33, 43, 0)},
    125: {(59, 126, 0), (59, 127, 0)},
    137: {(37, 34, 0), (37, 35, 0), (37, 36, 0)},
    193: {(0, 49, 1), (5, 78, 0)},
    199: {(17, 23, 0), (18, 23, 0)},
    212: {(21, 39, 0)},
}


def ht_to_world(tx, ty, h):
    return (tx * 32 + h * 16, ty * 16 + h * 8)


def world_to_ht(px, py):
    x0 = (px + 16) // 32
    y0 = (py + 8) // 16
    d0 = abs(px - x0 * 32) + abs(py - y0 * 16) * 2
    x1 = px // 32
    y1 = py // 16
    d1 = abs(px - (x1 * 32 + 16)) + abs(py - (y1 * 16 + 8)) * 2
    return (x1, y1, 1) if d1 < d0 else (x0, y0, 0)


def step_ht(x, y, h, d):
    px, py = ht_to_world(x, y, h)
    dx, dy = [(-16, 8), (-16, -8), (16, -8), (16, 8)][d]
    return world_to_ht(px + dx, py + dy)


def load_scene_entries(assets_dir):
    """Extract party_set_pos (x, y) per scene_id from scripts_*.yaml."""
    entries = defaultdict(set)
    for path in sorted(glob.glob(os.path.join(assets_dir, "data/scripts/scripts_*.yaml"))):
        with open(path) as f:
            txt = f.read()
        lines = txt.splitlines()
        cur_scene = None
        for i, line in enumerate(lines):
            m = re.match(r"^\s*scene_id:\s*(\d+)", line)
            if m:
                cur_scene = int(m.group(1))
            elif cur_scene is not None and "op: party_set_pos" in line:
                px = py = None
                for j in range(i + 1, min(i + 5, len(lines))):
                    mx = re.match(r"^\s*x:\s*(\d+)", lines[j])
                    my = re.match(r"^\s*y:\s*(\d+)", lines[j])
                    if mx:
                        px = int(mx.group(1))
                    if my:
                        py = int(my.group(1))
                if px is not None and py is not None:
                    entries[cur_scene].add((px * 32, py * 16))
                    entries[cur_scene].add((px * 32 + 16, py * 16 + 8))
                cur_scene = None
            elif re.match(r"^\s*-\s*op:", line) and "scene_change" not in line and "party_set_pos" not in line:
                if "screen_fade" not in line:
                    cur_scene = None
    return entries


def parse_map(assets_dir, map_id):
    path = os.path.join(assets_dir, f"maps/map_{map_id:03d}.bin")
    if not os.path.exists(path):
        return None
    with open(path, "rb") as f:
        b = f.read()
    patched = KNOWN_PATCHES.get(map_id, set())
    blocked = [[[False, False] for _ in range(64)] for _ in range(128)]
    btm_spr = [[[0, 0] for _ in range(64)] for _ in range(128)]
    top_spr = [[[0, 0] for _ in range(64)] for _ in range(128)]
    for ty in range(128):
        for tx in range(64):
            for h in range(2):
                off = ((ty * 64 + tx) * 2 + h) * 4
                b0, b1, b2, b3 = b[off:off + 4]
                blk = bool(b1 & 0x20) or ((tx, ty, h) in patched)
                blocked[ty][tx][h] = blk
                btm_spr[ty][tx][h] = b0 | ((b1 & 0x10) << 4)
                rt = b2 | ((b3 & 0x10) << 4)
                top_spr[ty][tx][h] = rt - 1 if rt > 0 else -1
    return blocked, btm_spr, top_spr


def min_cut_to_void(blocked, btm_spr, sources, max_cut=8, min_void_tiles=32):
    void_comp_tiles = set()
    seen = set()
    for ty in range(128):
        for tx in range(64):
            for h in range(2):
                if not blocked[ty][tx][h] and btm_spr[ty][tx][h] == 0 and (tx, ty, h) not in seen:
                    comp = []
                    q = deque([(tx, ty, h)])
                    seen.add((tx, ty, h))
                    while q:
                        cx, cy, ch = q.popleft()
                        comp.append((cx, cy, ch))
                        for d in range(4):
                            nx, ny, nh = step_ht(cx, cy, ch, d)
                            if 0 <= nx < 64 and 0 <= ny < 128 and (nx, ny, nh) not in seen:
                                if not blocked[ny][nx][nh] and btm_spr[ny][nx][nh] == 0:
                                    seen.add((nx, ny, nh))
                                    q.append((nx, ny, nh))
                    if len(comp) >= min_void_tiles:
                        void_comp_tiles.update(comp)

    if not void_comp_tiles or not sources:
        return None

    q = deque(sources)
    vis_all = set(sources)
    touches_void = False
    while q:
        cx, cy, ch = q.popleft()
        if (cx, cy, ch) in void_comp_tiles:
            touches_void = True
        for d in range(4):
            nx, ny, nh = step_ht(cx, cy, ch, d)
            if 0 <= nx < 64 and 0 <= ny < 128 and (nx, ny, nh) not in vis_all and not blocked[ny][nx][nh]:
                vis_all.add((nx, ny, nh))
                q.append((nx, ny, nh))
    if not touches_void:
        return None

    def idx(x, y, h):
        return (y * 64 + x) * 2 + h

    src_set = {idx(*s) for s in sources if s not in void_comp_tiles}
    sink_set = {idx(*v) for v in void_comp_tiles}
    if not src_set:
        return None

    S = 32768
    T = 32769
    adj = [[] for _ in range(32770)]

    def add_edge(u, v, c):
        adj[u].append([v, c, len(adj[v])])
        adj[v].append([u, 0, len(adj[u]) - 1])

    for (tx, ty, h) in vis_all:
        u = idx(tx, ty, h)
        cap = 10000 if (u in src_set or u in sink_set) else 1
        add_edge(2 * u, 2 * u + 1, cap)
        if u in src_set:
            add_edge(S, 2 * u, 10000)
        if u in sink_set:
            add_edge(2 * u + 1, T, 10000)
        for d in range(4):
            nx, ny, nh = step_ht(tx, ty, h, d)
            if (nx, ny, nh) in vis_all:
                v = idx(nx, ny, nh)
                add_edge(2 * u + 1, 2 * v, 10000)

    flow = 0
    while flow <= max_cut:
        parent = [-1] * 32770
        pedge = [-1] * 32770
        q = deque([S])
        parent[S] = S
        while q and parent[T] == -1:
            u = q.popleft()
            for ei, (v, c, _) in enumerate(adj[u]):
                if c > 0 and parent[v] == -1:
                    parent[v] = u
                    pedge[v] = ei
                    q.append(v)
        if parent[T] == -1:
            break
        flow += 1
        v = T
        while v != S:
            u = parent[v]
            ei = pedge[v]
            rev = adj[u][ei][2]
            adj[u][ei][1] -= 1
            adj[v][rev][1] += 1
            v = u

    if flow == 0 or flow > max_cut:
        return None

    vis = [False] * 32770
    q = deque([S])
    vis[S] = True
    while q:
        u = q.popleft()
        for v, c, _ in adj[u]:
            if c > 0 and not vis[v]:
                vis[v] = True
                q.append(v)

    cuts = []
    for (tx, ty, h) in vis_all:
        u = idx(tx, ty, h)
        if vis[2 * u] and not vis[2 * u + 1]:
            cuts.append((tx, ty, h))

    sample_path = []
    if cuts:
        target_cut = cuts[0]
        q = deque(sources)
        prev = {s: None for s in sources}
        while q:
            cur = q.popleft()
            if cur == target_cut:
                break
            for d in range(4):
                nx, ny, nh = step_ht(*cur, d)
                if (nx, ny, nh) in vis_all and (nx, ny, nh) not in prev:
                    prev[(nx, ny, nh)] = cur
                    q.append((nx, ny, nh))
        if target_cut in prev:
            p = target_cut
            while p is not None:
                sample_path.append(p)
                p = prev[p]
            sample_path.reverse()
        q2 = deque([target_cut])
        prev2 = {target_cut: None}
        end_void = None
        while q2:
            cur = q2.popleft()
            if cur in void_comp_tiles:
                end_void = cur
                if len(prev2) > 40:
                    break
            for d in range(4):
                nx, ny, nh = step_ht(*cur, d)
                if (nx, ny, nh) in vis_all and (nx, ny, nh) not in prev2 and (not vis[2 * idx(nx, ny, nh)] or (nx, ny, nh) in void_comp_tiles):
                    prev2[(nx, ny, nh)] = cur
                    q2.append((nx, ny, nh))
        if end_void is not None:
            ext = []
            p = end_void
            while p is not None and p != target_cut:
                ext.append(p)
                p = prev2[p]
            ext.reverse()
            sample_path.extend(ext[:20])

    return flow, cuts, sample_path, len(void_comp_tiles)


def render_candidate(assets_dir, scene, map_id, blocked, btm_spr, top_spr, cuts, sample_path, out_path):
    gop_json = os.path.join(assets_dir, f"graphics/gop/gop_{map_id:03d}.json")
    gop_webp = os.path.join(assets_dir, f"graphics/gop/gop_{map_id:03d}_1x.webp")
    if not os.path.exists(gop_json) or not os.path.exists(gop_webp):
        return False
    with open(gop_json) as f:
        frames = json.load(f)["frames"]
    atlas = Image.open(gop_webp).convert("RGBA")

    pts = [ht_to_world(*t) for t in (cuts + sample_path)]
    min_x = max(0, min(p[0] for p in pts) - 200)
    max_x = min(2048, max(p[0] for p in pts) + 200)
    min_y = max(0, min(p[1] for p in pts) - 150)
    max_y = min(2048, max(p[1] for p in pts) + 150)
    w = max(320, max_x - min_x)
    h = max(240, max_y - min_y)

    canvas = Image.new("RGBA", (w, h), (0, 0, 0, 255))
    ty0 = max(0, (min_y - 16) // 16)
    ty1 = min(128, (max_y + 24) // 16)
    tx0 = max(0, (min_x - 32) // 32)
    tx1 = min(64, (max_x + 32) // 32)

    for ty in range(ty0, ty1):
        for tx in range(tx0, tx1):
            for hh in range(2):
                dx = tx * 32 + hh * 16 - 16 - min_x
                dy = ty * 16 + hh * 8 - 8 - min_y
                bs = btm_spr[ty][tx][hh]
                if 0 < bs < len(frames):
                    fx, fy, fw, fh = frames[bs]
                    canvas.alpha_composite(atlas.crop((fx, fy, fx + fw, fy + fh)), (dx, dy))
                ts = top_spr[ty][tx][hh]
                if 0 <= ts < len(frames):
                    fx, fy, fw, fh = frames[ts]
                    canvas.alpha_composite(atlas.crop((fx, fy, fx + fw, fy + fh)), (dx, dy))

    scale = 2
    img = canvas.resize((w * scale, h * scale), Image.NEAREST)
    draw = ImageDraw.Draw(img)

    for ty in range(ty0, ty1):
        for tx in range(tx0, tx1):
            for hh in range(2):
                if blocked[ty][tx][hh]:
                    wx, wy = ht_to_world(tx, ty, hh)
                    px, py = (wx - min_x) * scale, (wy - min_y) * scale
                    draw.rectangle([px - 2, py - 2, px + 2, py + 2], fill=(60, 140, 255, 180))

    if len(sample_path) >= 2:
        coords = [((ht_to_world(*t)[0] - min_x) * scale, (ht_to_world(*t)[1] - min_y) * scale) for t in sample_path]
        draw.line(coords, fill=(255, 40, 40, 255), width=4)

    for (tx, ty, hh) in cuts:
        wx, wy = ht_to_world(tx, ty, hh)
        px, py = (wx - min_x) * scale, (wy - min_y) * scale
        draw.ellipse([px - 10, py - 10, px + 10, py + 10], outline=(255, 230, 0, 255), width=3)
        draw.line([px - 14, py, px + 14, py], fill=(255, 230, 0, 255), width=2)
        draw.line([px, py - 14, px, py + 14], fill=(255, 230, 0, 255), width=2)

    cut_desc = ", ".join(f"({tx},{ty},{hh})=({ht_to_world(tx,ty,hh)[0]},{ht_to_world(tx,ty,hh)[1]})" for tx, ty, hh in cuts[:3])
    label = f"S#{scene['id']} {scene['name']} (map {map_id}) | cut={len(cuts)}: {cut_desc}"
    draw.rectangle([0, 0, w * scale, 24], fill=(0, 0, 0, 200))
    draw.text((6, 6), label, fill=(255, 255, 120, 255))
    img.convert("RGB").save(out_path)
    return True


def main():
    parser = argparse.ArgumentParser(description="Static audit for narrow MAP.MKF wall/void leaks.")
    parser.add_argument("--assets", default="../RePal_Assets/assets", help="Path to RePal assets directory")
    parser.add_argument("--out", default="map_leak_audit", help="Output directory for annotated PNGs")
    parser.add_argument("--max-cut", type=int, default=8, help="Maximum vertex min-cut width to report")
    parser.add_argument("--min-void-tiles", type=int, default=32, help="Minimum connected btm_spr==0 void size")
    args = parser.parse_args()

    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.assets, "data/scenes.yaml")) as f:
        scenes = yaml.safe_load(f)["scenes"]
    with open(os.path.join(args.assets, "data/events.yaml")) as f:
        events = yaml.safe_load(f)["events"]
    entries = load_scene_entries(args.assets)

    checked_maps = set()
    findings = []
    for sc in scenes:
        sid = sc["id"]
        mid = sc["map_id"]
        if mid in checked_maps:
            continue
        parsed = parse_map(args.assets, mid)
        if parsed is None:
            continue
        checked_maps.add(mid)
        blocked, btm_spr, top_spr = parsed

        sources = set()
        for (px, py) in entries.get(sid, ()):
            ht = world_to_ht(px, py)
            if 0 <= ht[0] < 64 and 0 <= ht[1] < 128 and not blocked[ht[1]][ht[0]][ht[2]] and btm_spr[ht[1]][ht[0]][ht[2]] != 0:
                sources.add(ht)
        for ev in events:
            if sc["event_start"] <= ev["id"] <= sc["event_end"]:
                ht = world_to_ht(ev["x"], ev["y"])
                if 0 <= ht[0] < 64 and 0 <= ht[1] < 128:
                    if not blocked[ht[1]][ht[0]][ht[2]] and btm_spr[ht[1]][ht[0]][ht[2]] != 0:
                        sources.add(ht)
                    for d in range(4):
                        nx, ny, nh = step_ht(*ht, d)
                        if 0 <= nx < 64 and 0 <= ny < 128 and not blocked[ny][nx][nh] and btm_spr[ny][nx][nh] != 0:
                            sources.add((nx, ny, nh))

        res = min_cut_to_void(blocked, btm_spr, list(sources), max_cut=args.max_cut, min_void_tiles=args.min_void_tiles)
        if res is not None:
            flow, cuts, sample_path, void_sz = res
            out_png = os.path.join(args.out, f"s{sid:03d}_m{mid:03d}.png")
            render_candidate(args.assets, sc, mid, blocked, btm_spr, top_spr, cuts, sample_path, out_png)
            findings.append((sid, mid, sc["name"], flow, cuts, void_sz, out_png))

    print(f"Scanned {len(checked_maps)} unique maps. Found {len(findings)} candidates with 1 <= min_cut <= {args.max_cut} to void (>={args.min_void_tiles} tiles):")
    for sid, mid, name, flow, cuts, vsz, png in findings:
        cut_str = ", ".join(f"({tx},{ty},{hh})={ht_to_world(tx,ty,hh)}" for tx, ty, hh in cuts)
        print(f"  S#{sid:3d} map={mid:3d} ({name}): cut={flow} void={vsz} -> {cut_str} | {png}")


if __name__ == "__main__":
    main()
