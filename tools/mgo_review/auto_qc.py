#!/usr/bin/env python3
"""Zero-cost deterministic Auto-QC gate for 4x HD MGO sprites vs 1x originals.

Powered by shared `tools/remaster_lib/qc.py`:
  1. Silhouette IoU (shadow-stripped 1x vs 4x) -> catches grid shift, double rows, missing chars, wrong poses
  2. Foreground RGB histogram similarity -> catches wrong character/outfit colors
  3. Chroma fringe leak (neon magenta/green pixels) -> catches unkeyed halos & green-spot bugs
  4. Leaked grid border lines -> catches black/white rectangular frame boxes
  5. `a0_bright_pct` -> catches stale bright RGB left inside `alpha == 0` pixels
  6. Static-pixel temporal L1 flicker (`static_l1_mean`, `static_l1_max`) -> catches boiling static bodies/props
  7. Cross-frame scale ratio (`scale_ratio_max`) & foot-baseline jitter (`baseline_jitter_px`)
  8. JSON metadata parity (`hdTrackB`, `shadowStripped` accuracy)

Usage:
  python3 tools/mgo_review/auto_qc.py --all-done
  python3 tools/mgo_review/auto_qc.py 240 521 632
  python3 tools/mgo_review/auto_qc.py --scene 4 --scene 5 --json-out .tmp/bench/before/pilot_qc_v2.json
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys

import yaml

TOOLS_DIR = Path(__file__).resolve().parent.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from remaster_lib import qc as _qc

REPAL = TOOLS_DIR.parent
ASSETS_ROOT = REPAL / "site" / "assets"
MGO_DIR = ASSETS_ROOT / "graphics" / "mgo"
CATALOG = TOOLS_DIR / "mgo_catalog.yaml"
REPORT_PATH = Path(__file__).resolve().parent / "qc_report.json"


def is_1x_shadow(r: int, g: int, b: int, a: int, y: int, fh: int) -> bool:
    if a < 128:
        return True
    if y >= int(fh * 0.65) and max(r, g, b) < 28:
        return True
    if y >= int(fh * 0.60) and g >= r + 3 and g >= b + 2 and max(r, g, b) < 52:
        return True
    return False


def audit_mgo(mid: int, assets_root: Path | None = None) -> dict:
    return _qc.audit_mgo(mid, assets_root=assets_root or ASSETS_ROOT)


def main() -> None:
    ap = argparse.ArgumentParser(description="Deterministic Auto-QC for 4x HD MGO sprites")
    ap.add_argument("ids", nargs="*", type=int, help="Specific MGO IDs to audit")
    ap.add_argument("--all-done", action="store_true", help="Audit all done_v2 MGOs in catalog")
    ap.add_argument(
        "--scene",
        type=int,
        action="append",
        dest="scenes",
        default=[],
        help="Audit all MGOs referenced by scene N (may be passed multiple times)",
    )
    ap.add_argument("--write", action="store_true", help="Write tools/mgo_review/qc_report.json")
    ap.add_argument("--json-out", type=Path, default=None, help="Write structured QC JSON report to this path")
    ap.add_argument("--assets-root", type=Path, default=ASSETS_ROOT, help="Override assets root directory")
    args = ap.parse_args()

    mids_set: set[int] = set(args.ids)
    scene_map: dict[str, list[int]] = {}

    if args.scenes:
        scenes_tbl, events_tbl, scripts_tbl = _qc._load_game_data(args.assets_root)
        for sid in args.scenes:
            s_mids = _qc.scene_mgo_ids(
                sid,
                assets_root=args.assets_root,
                scenes=scenes_tbl,
                events=events_tbl,
                all_scripts=scripts_tbl,
            )
            scene_map[str(sid)] = s_mids
            mids_set.update(s_mids)

    if args.all_done:
        cat = yaml.safe_load(CATALOG.read_text(encoding="utf-8"))
        for s in cat["sprites"]:
            if s.get("status") == "done_v2":
                mids_set.add(int(s["id"]))

    if not mids_set:
        ap.print_help()
        sys.exit(2)

    mids = sorted(mids_set)
    results: dict[str, dict] = {}
    counts = {"pass": 0, "warn": 0, "fail": 0}
    for mid in mids:
        res = audit_mgo(mid, assets_root=args.assets_root)
        results[str(mid)] = res
        counts[res["status"]] += 1

    if args.write or args.all_done:
        REPORT_PATH.write_text(json.dumps(results, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(
            f"Wrote {REPORT_PATH} ({len(results)} MGOs: "
            f"pass={counts['pass']} warn={counts['warn']} fail={counts['fail']})"
        )

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "counts": counts,
            "total": len(results),
            "scenes": scene_map,
            "mgos": results,
        }
        args.json_out.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(
            f"Wrote {args.json_out} ({len(results)} MGOs: "
            f"pass={counts['pass']} warn={counts['warn']} fail={counts['fail']})"
        )

    for mid in mids:
        r = results[str(mid)]
        if not args.all_done or r["status"] != "pass":
            print(
                f"  mgo_{mid:03d} [{r['status'].upper():4s}] score={r['score']:3d} "
                f"iou={r.get('mean_iou', 0):.2f} (min {r.get('min_iou', 0):.2f}) "
                f"col={r.get('mean_col', 0):.2f} leak={r.get('max_leak', 0)*100:.2f}% "
                f"a0b={r.get('a0_bright_pct', 0):.2f}% stL1={r.get('static_l1_mean', 0):.1f} "
                f"scR={r.get('scale_ratio_max', 1.0):.2f}x jit={r.get('baseline_jitter_px', 0)}px "
                f"{' '.join(r.get('reasons', []))}"
            )

    if args.ids and not args.scenes and not args.all_done and counts["fail"] > 0:
        sys.exit(1)


if __name__ == "__main__":
    main()
