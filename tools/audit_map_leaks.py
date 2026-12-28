#!/usr/bin/env python3
"""Offline static audit for narrow MAP.MKF wall/void leaks across all scenes.

Scans every scene individually with optional portal-aware blocking for active
`scene_change` and pure stair-walk touch triggers, groups entry positions by
walkable connected component, and runs vertex min-cut against each large void
component (`btm_spr == 0`) meeting `--min-void-tiles` and `--min-edge-tiles`.
Renders annotated PNGs with a red sample path and yellow crosshairs on the cut
tiles.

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
    59: {(1, 83, 1), (1, 84, 0), (1, 84, 1), (2, 85, 0), (1, 85, 1), (2, 86, 0)},
    60: {(47, 96, 0), (47, 97, 0), (63, 87, 0)},
    61: {
        (10, 87, 1),
        (28, 17, 1), (29, 18, 0), (29, 18, 1), (30, 19, 0),
        (30, 19, 1), (31, 20, 0), (31, 20, 1), (32, 21, 0),
    },
    70: {(47, 95, 1), (42, 48, 1)},
    92: {(27, 21, 1)},
    107: {(41, 113, 1)},
    116: {(35, 40, 0), (35, 41, 0), (35, 42, 0), (34, 40, 0)},
    119: {(24, 11, 1), (33, 43, 0)},
    125: {(59, 126, 0), (59, 127, 0)},
    137: {
        (37, 34, 0), (37, 35, 0), (37, 36, 0), (36, 66, 0), (40, 62, 0),
        (27, 73, 0), (26, 72, 1), (26, 72, 0),
    },
    138: {(33, 32, 0)},
    146: {(43, 48, 1)},
    148: {(40, 48, 0)},
    158: {(22, 78, 1), (28, 64, 0), (44, 106, 0)},
    169: {(29, 77, 0), (29, 52, 1)},
    170: {
        (26, 78, 0), (26, 77, 1), (27, 77, 0), (27, 76, 1), (28, 76, 0),
        (29, 77, 1), (30, 77, 0), (30, 76, 1),
    },
    184: {(31, 60, 1)},
    188: {(53, 75, 1), (54, 76, 0), (55, 78, 0)},
    191: {(53, 88, 0)},
    193: {(0, 49, 1), (5, 78, 0)},
    199: {(17, 23, 0), (18, 23, 0)},
    212: {(21, 39, 0)},
    217: {(18, 64, 0)},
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


def load_portal_labels(assets_dir):
    """Find script labels whose prefix performs `scene_change` or pure stair-walking."""
    scripts = {}
    for path in sorted(glob.glob(os.path.join(assets_dir, "data/scripts/scripts_*.yaml"))):
        with open(path) as f:
            data = yaml.safe_load(f)
        if not isinstance(data, dict):
            continue
        doc = data.get("scripts", data)
        if isinstance(doc, dict):
            scripts.update(doc)

    stair_ops = {"party_walk_step", "party_set_dir_frame", "wait_ticks", "call_script", "jump", "end"}

    def is_pure_stair_walk(start_lbl):
        seen = set()
        stack = [start_lbl]
        saw_walk = False
        while stack:
            cur = stack.pop()
            if cur in seen:
                continue
            seen.add(cur)
            body = scripts.get(cur)
            if not isinstance(body, list):
                return False
            for ins in body:
                if not isinstance(ins, dict):
                    return False
                op = ins.get("op", "")
                if op not in stair_ops:
                    return False
                if op == "party_walk_step":
                    saw_walk = True
                elif op in ("call_script", "jump"):
                    tgt = ins.get("target")
                    if isinstance(tgt, str) and tgt:
                        stack.append(tgt)
                    if op == "jump":
                        break
                elif op == "end":
                    break
        return saw_walk

    labels = set()
    for lbl, body in scripts.items():
        if not isinstance(body, list):
            continue
        has_scene_change = False
        for ins in body:
            if not isinstance(ins, dict):
                continue
            op = ins.get("op", "")
            if op == "scene_change":
                has_scene_change = True
                break
            if op in ("end", "pause_yield", "replace_and_yield"):
                break
        if has_scene_change or is_pure_stair_walk(lbl):
            labels.add(lbl)
    return labels


def collect_portal_tiles(sc, ev_by_id, portal_labels):
    """Collect active `scene_change` / stair-walk proximity tiles matching explore.rs radius."""
    portal_tiles = set()
    portal_centers = {}
    for eid in range(sc["event_start"], sc["event_end"] + 1):
        ev = ev_by_id.get(eid)
        if not ev:
            continue
        tm = ev.get("trigger_mode", 0)
        st = ev.get("state", 0)
        trig = ev.get("script_trigger", "")
        if st > 0 and tm >= 4 and trig in portal_labels:
            radius = (tm - 4) * 32 + 16
            ex, ey = ev["x"], ev["y"]
            min_x = max(0, ex - radius)
            max_x = min(2047, ex + radius)
            min_y = max(0, ey - radius // 2)
            max_y = min(2047, ey + radius // 2)
            y0 = min_y - (min_y % 8)
            x0 = min_x - (min_x % 16)
            for ty_w in range(y0, max_y + 1, 8):
                for tx_w in range(x0, max_x + 1, 16):
                    if abs(ex - tx_w) + abs(ey - ty_w) * 2 < radius:
                        ht = world_to_ht(tx_w, ty_w)
                        if 0 <= ht[0] < 64 and 0 <= ht[1] < 128:
                            portal_tiles.add(ht)
                            prev_c = portal_centers.get(ht)
                            if prev_c is None:
                                portal_centers[ht] = (ex, ey)
                            else:
                                hx, hy = ht_to_world(*ht)
                                d_new = abs(ex - hx) + abs(ey - hy) * 2
                                d_old = abs(prev_c[0] - hx) + abs(prev_c[1] - hy) * 2
                                if d_new < d_old:
                                    portal_centers[ht] = (ex, ey)
    return portal_tiles, portal_centers


def build_room_seeds(scene_entries, blocked, btm_spr, portal_tiles, portal_centers):
    """Derive walkable room-side seeds from scene entry coordinates only."""
    seeds = set()
    for (px, py) in scene_entries:
        ht = world_to_ht(px, py)
        if not (0 <= ht[0] < 64 and 0 <= ht[1] < 128):
            continue
        if blocked[ht[1]][ht[0]][ht[2]] or btm_spr[ht[1]][ht[0]][ht[2]] == 0:
            continue
        if ht not in portal_tiles:
            seeds.add(ht)
            continue

        wx, wy = ht_to_world(*ht)
        ex, ey = portal_centers[ht]
        q = deque([ht])
        seen = {ht}
        while q:
            cur = q.popleft()
            for d in range(4):
                nx, ny, nh = step_ht(*cur, d)
                if not (0 <= nx < 64 and 0 <= ny < 128):
                    continue
                nht = (nx, ny, nh)
                if nht in seen or blocked[ny][nx][nh] or btm_spr[ny][nx][nh] == 0:
                    continue
                hx, hy = ht_to_world(nx, ny, nh)
                if (hx, hy) != (ex, ey):
                    if (wx - ex) * (hx - ex) + (wy - ey) * (hy - ey) < 0:
                        continue
                seen.add(nht)
                if nht in portal_tiles:
                    q.append(nht)
                else:
                    seeds.add(nht)
    return seeds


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


def get_void_components(blocked, btm_spr, min_void_tiles=32, min_edge_tiles=10):
    """Find connected btm_spr==0 void components meeting tile & map-edge thresholds."""
    comps = []
    seen = set()
    for ty in range(128):
        for tx in range(64):
            for h in range(2):
                if not blocked[ty][tx][h] and btm_spr[ty][tx][h] == 0 and (tx, ty, h) not in seen:
                    comp = set()
                    q = deque([(tx, ty, h)])
                    seen.add((tx, ty, h))
                    edge_cnt = 0
                    while q:
                        cx, cy, ch = q.popleft()
                        comp.add((cx, cy, ch))
                        if cx in (0, 63) or cy in (0, 127):
                            edge_cnt += 1
                        for d in range(4):
                            nx, ny, nh = step_ht(cx, cy, ch, d)
                            if 0 <= nx < 64 and 0 <= ny < 128 and (nx, ny, nh) not in seen:
                                if not blocked[ny][nx][nh] and btm_spr[ny][nx][nh] == 0:
                                    seen.add((nx, ny, nh))
                                    q.append((nx, ny, nh))
                    if len(comp) >= min_void_tiles and edge_cnt >= min_edge_tiles:
                        comps.append((comp, edge_cnt))
    return comps


def min_cut_to_void_comp(blocked, sources, void_comp, max_cut=8):
    """Exact unit vertex min-cut from an entry component to a specific void component."""
    if not void_comp or not sources:
        return None

    q = deque(sources)
    vis_all = set(sources)
    touches_void = False
    while q:
        cx, cy, ch = q.popleft()
        if (cx, cy, ch) in void_comp:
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

    src_set = {idx(*s) for s in sources if s not in void_comp}
    sink_set = {idx(*v) for v in void_comp if v in vis_all}
    if not src_set or not sink_set:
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

    if flow == 0:
        return None
    if flow > max_cut:
        return ("wide", flow, len(sink_set))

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
            if cur in void_comp:
                end_void = cur
                if len(prev2) > 40:
                    break
            for d in range(4):
                nx, ny, nh = step_ht(*cur, d)
                if (nx, ny, nh) in vis_all and (nx, ny, nh) not in prev2 and (not vis[2 * idx(nx, ny, nh)] or (nx, ny, nh) in void_comp):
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

    return ("cut", flow, cuts, sample_path, len(sink_set))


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
    parser.add_argument("--min-edge-tiles", type=int, default=10, help="Minimum map-border tiles in void component")
    parser.add_argument(
        "--no-portal-aware",
        action="store_true",
        help="Disable active scene_change exit-radius blocking and room-side seed stepping",
    )
    args = parser.parse_args()

    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.assets, "data/scenes.yaml")) as f:
        scenes = yaml.safe_load(f)["scenes"]
    with open(os.path.join(args.assets, "data/events.yaml")) as f:
        events = yaml.safe_load(f)["events"]
    ev_by_id = {ev["id"]: ev for ev in events}
    entries = load_scene_entries(args.assets)
    portal_labels = set() if args.no_portal_aware else load_portal_labels(args.assets)

    scanned_maps = set()
    scanned_scenes = 0
    dedup_cuts = {}
    wide_leaks = {}

    for sc in scenes:
        sid = sc["id"]
        mid = sc["map_id"]
        parsed = parse_map(args.assets, mid)
        if parsed is None:
            continue
        scanned_maps.add(mid)
        scanned_scenes += 1
        blocked, btm_spr, top_spr = parsed

        if args.no_portal_aware:
            portal_tiles, portal_centers = set(), {}
        else:
            portal_tiles, portal_centers = collect_portal_tiles(sc, ev_by_id, portal_labels)

        seeds = build_room_seeds(entries.get(sid, ()), blocked, btm_spr, portal_tiles, portal_centers)
        if not seeds:
            continue

        for (tx, ty, hh) in portal_tiles:
            blocked[ty][tx][hh] = True

        # Group seeds by walkable connected component so isolated pockets cannot mask each other.
        ent_comps = []
        seen_s = set()
        for s in sorted(seeds):
            if s in seen_s:
                continue
            vis = {s}
            q = deque([s])
            while q:
                cx, cy, ch = q.popleft()
                for d in range(4):
                    nx, ny, nh = step_ht(cx, cy, ch, d)
                    if 0 <= nx < 64 and 0 <= ny < 128 and (nx, ny, nh) not in vis and not blocked[ny][nx][nh]:
                        vis.add((nx, ny, nh))
                        q.append((nx, ny, nh))
            grp = [x for x in seeds if x in vis]
            seen_s.update(grp)
            ent_comps.append((grp, vis))

        void_comps = get_void_components(
            blocked,
            btm_spr,
            min_void_tiles=args.min_void_tiles,
            min_edge_tiles=args.min_edge_tiles,
        )
        if not void_comps:
            continue

        for grp, comp_vis in ent_comps:
            for vc, edge_cnt in void_comps:
                if not (comp_vis & vc):
                    continue
                res = min_cut_to_void_comp(blocked, grp, vc, max_cut=args.max_cut)
                if res is None:
                    continue
                if res[0] == "wide":
                    _, flow, sink_sz = res
                    prev_w = wide_leaks.get(mid)
                    if prev_w is None or edge_cnt > prev_w[5]:
                        wide_leaks[mid] = (sid, mid, sc["name"], flow, sink_sz, edge_cnt)
                else:
                    _, flow, cuts, sample_path, sink_sz = res
                    ckey = (mid, tuple(sorted(cuts)))
                    prev_c = dedup_cuts.get(ckey)
                    if prev_c is None or edge_cnt > prev_c[5]:
                        dedup_cuts[ckey] = (
                            sid, mid, sc, flow, cuts, edge_cnt, sink_sz, sample_path, blocked, btm_spr, top_spr,
                        )

    findings = []
    for (_, _), item in sorted(dedup_cuts.items(), key=lambda kv: (kv[1][3], -kv[1][5], kv[1][1])):
        sid, mid, sc, flow, cuts, edge_cnt, sink_sz, sample_path, blocked, btm_spr, top_spr = item
        out_png = os.path.join(args.out, f"s{sid:03d}_m{mid:03d}_c{len(findings)+1:02d}.png")
        render_candidate(args.assets, sc, mid, blocked, btm_spr, top_spr, cuts, sample_path, out_png)
        findings.append((sid, mid, sc["name"], flow, cuts, sink_sz, edge_cnt, out_png))

    print(
        f"Scanned {scanned_scenes} scenes across {len(scanned_maps)} unique maps "
        f"(portal_aware={not args.no_portal_aware}). Found {len(findings)} candidates "
        f"with 1 <= min_cut <= {args.max_cut} to void (>={args.min_void_tiles} tiles, edge>={args.min_edge_tiles}):"
    )
    for sid, mid, name, flow, cuts, vsz, edge_cnt, png in findings:
        cut_str = ", ".join(f"({tx},{ty},{hh})={ht_to_world(tx,ty,hh)}" for tx, ty, hh in cuts)
        print(f"  S#{sid:3d} map={mid:3d} ({name}): cut={flow} void={vsz} edge={edge_cnt} -> {cut_str} | {png}")

    w_list = sorted(wide_leaks.values(), key=lambda r: (-r[5], r[1]))
    print(f"Found {len(w_list)} wide leaks (cut > {args.max_cut}):")
    for sid, mid, name, flow, vsz, edge_cnt in w_list:
        print(f"  S#{sid:3d} map={mid:3d} ({name}): cut>{args.max_cut} (flow={flow}) void={vsz} edge={edge_cnt}")


if __name__ == "__main__":
    main()
