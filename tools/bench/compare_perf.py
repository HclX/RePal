#!/usr/bin/env python3
"""Compare BEFORE vs AFTER benchmark metrics and pilot-level QC results."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any


def _fmt_speedup(before: float, after: float, higher_is_better: bool = False) -> str:
    if before <= 0 or after <= 0:
        return "—"
    ratio = (after / before) if higher_is_better else (before / after)
    if ratio >= 1.05:
        return f"**{ratio:.2f}× faster**"
    if ratio <= 0.95:
        return f"{1.0 / ratio:.2f}× slower"
    return "~1.00×"


def _fmt_delta(before: float, after: float, unit: str = "") -> str:
    diff = after - before
    sign = "+" if diff > 0 else ""
    if isinstance(before, int) and isinstance(after, int):
        return f"{sign}{diff}{unit}"
    return f"{sign}{diff:.2f}{unit}"


def build_report(before_dir: Path, after_dir: Path, metrics_after_name: str = "metrics.json") -> str:
    mb = json.loads((before_dir / "metrics.json").read_text())
    ma = json.loads((after_dir / metrics_after_name).read_text())

    lines: list[str] = []
    lines.append("# RePal Side-by-Side Performance & Pilot Remaster Comparison\n")

    # 1. Replay Benchmarks (B1, B2, B2b)
    lines.append("## 1. Replay Frame-Loop Performance (B1 / B2 / B2b, 320 MB LRU Budget)\n")
    lines.append("| Workload | Metric | BEFORE | AFTER | Delta / Speedup |")
    lines.append("|---|---|---:|---:|---|")
    for key, label in [
        ("b1_opening_village", "B1 Opening Village (3,890 ticks)"),
        ("b2_ch1_battle", "B2 Ch1 Battle Replay (11,159 ticks)"),
        ("b2b_ch2_suzhou", "B2b Ch2 Suzhou Heavy (6,000 ticks)"),
    ]:
        if key not in mb or key not in ma:
            continue
        b, a = mb[key], ma[key]
        lines.append(f"| {label} | Total Wall Time | {b['wall_ms']:.1f} ms | {a['wall_ms']:.1f} ms | {_fmt_speedup(b['wall_ms'], a['wall_ms'])} |")
        lines.append(f"| {label} | Avg / P50 Frame | {b['avg_frame_ms']:.3f} / {b['p50_frame_ms']:.3f} ms | {a['avg_frame_ms']:.3f} / {a['p50_frame_ms']:.3f} ms | {_fmt_speedup(b['avg_frame_ms'], a['avg_frame_ms'])} avg / {_fmt_speedup(b['p50_frame_ms'], a['p50_frame_ms'])} P50 |")
        lines.append(f"| {label} | P95 / P99 Frame | {b['p95_frame_ms']:.3f} / {b['p99_frame_ms']:.3f} ms | {a['p95_frame_ms']:.3f} / {a['p99_frame_ms']:.3f} ms | {_fmt_speedup(b['p99_frame_ms'], a['p99_frame_ms'])} P99 |")
        if b.get("battle_ticks", 0) > 0:
            lines.append(f"| {label} | Battle UI Dirty Ticks | {b['battle_ui_dirty_ticks']}/{b['battle_ticks']} | {a['battle_ui_dirty_ticks']}/{a['battle_ticks']} | {_fmt_delta(b['battle_ui_dirty_ticks'], a['battle_ui_dirty_ticks'])} |")
            lines.append(f"| {label} | Battle Frames Drawn | {b['battle_drawn']}/{b['battle_ticks']} | {a['battle_drawn']}/{a['battle_ticks']} | {_fmt_delta(b['battle_drawn'], a['battle_drawn'])} |")
        lines.append(f"| {label} | Cache Resident / Evictions | {b['resident_mb']} MB / {b['cache_evictions']} evict | {a['resident_mb']} MB / {a['cache_evictions']} evict | {_fmt_delta(b['resident_mb'], a['resident_mb'], ' MB')} |")

    # 2. Heavy Map Sweeps (B3)
    lines.append("\n## 2. Heavy Map Camera Sweeps (B3, 49 Viewport Positions @ 320 MB Budget)\n")
    lines.append("| Map | Metric | BEFORE | AFTER | Delta / Speedup |")
    lines.append("|---|---|---:|---:|---|")
    for mkey, label in [
        ("map_001", "Scene 4: 盛渔村 (map_001, 1,774 strips)"),
        ("map_002", "Scene 5: 码头 (map_002, 383 strips)"),
        ("map_057", "Scene 65: 将军冢二层 (map_057, 5,868 strips)"),
    ]:
        b = mb["b3_map_sweeps"][mkey]
        a = ma["b3_map_sweeps"][mkey]
        lines.append(f"| {label} | Cold Load + Sweep | {b['cold_sweep_ms']:.1f} ms | {a['cold_sweep_ms']:.1f} ms | {_fmt_speedup(b['cold_sweep_ms'], a['cold_sweep_ms'])} |")
        lines.append(f"| {label} | Warm Avg / P95 Frame | {b['warm_avg_ms']:.3f} / {b['warm_p95_ms']:.3f} ms | {a['warm_avg_ms']:.3f} / {a['warm_p95_ms']:.3f} ms | {_fmt_speedup(b['warm_avg_ms'], a['warm_avg_ms'])} avg / {_fmt_speedup(b['warm_p95_ms'], a['warm_p95_ms'])} P95 |")
        lines.append(f"| {label} | `gop_4x` Loaded / Resident RAM | `{b['gop_4x_loaded']}` / {b['resident_mb']} MB | `{a['gop_4x_loaded']}` / {a['resident_mb']} MB | {_fmt_delta(b['resident_mb'], a['resident_mb'], ' MB')} |")

    # 3. Crypto & WebP Microbenchmarks (B5)
    lines.append("\n## 3. Crypto & WebP Decode Microbenchmarks (B5)\n")
    lines.append("| Operation | BEFORE | AFTER | Speedup |")
    lines.append("|---|---:|---:|---|")
    cb, ca = mb["b5_crypto_and_webp"], ma["b5_crypto_and_webp"]
    lines.append(f"| CRC-32 IEEE (8 MiB) | {cb['crc32_mb_s']:.1f} MB/s ({cb['crc32_ms']:.2f} ms) | {ca['crc32_mb_s']:.1f} MB/s ({ca['crc32_ms']:.2f} ms) | {_fmt_speedup(cb['crc32_mb_s'], ca['crc32_mb_s'], True)} |")
    lines.append(f"| SHA-256 (8 MiB) | {cb['sha256_mb_s']:.1f} MB/s ({cb['sha256_ms']:.2f} ms) | {ca['sha256_mb_s']:.1f} MB/s ({ca['sha256_ms']:.2f} ms) | {_fmt_speedup(cb['sha256_mb_s'], ca['sha256_mb_s'], True)} |")
    lines.append(f"| AES-256-GCM Decrypt (8 MiB) | {cb['aes256_gcm_decrypt_mb_s']:.1f} MB/s ({cb['aes256_gcm_decrypt_ms']:.2f} ms) | {ca['aes256_gcm_decrypt_mb_s']:.1f} MB/s ({ca['aes256_gcm_decrypt_ms']:.2f} ms) | {_fmt_speedup(cb['aes256_gcm_decrypt_mb_s'], ca['aes256_gcm_decrypt_mb_s'], True)} |")
    lines.append(f"| 4× HD `2048×2048` WebP Chunks | {cb['webp_4_chunks_ms']:.1f} ms ({cb['webp_per_chunk_ms']:.1f} ms/chunk) | {ca['webp_4_chunks_ms']:.1f} ms ({ca['webp_per_chunk_ms']:.1f} ms/chunk) | {_fmt_speedup(cb['webp_4_chunks_ms'], ca['webp_4_chunks_ms'])} |")

    # 4. Pilot Assets Summary if present
    pilot_sum = after_dir / "pilot_summary.json"
    if pilot_sum.is_file():
        ps: dict[str, Any] = json.loads(pilot_sum.read_text())
        lines.append("\n## 4. Pilot Level Asset Quality Summary (Opening Village: Scene 4 `map_001` + Scene 5 `map_002`)\n")
        lines.append("```json")
        lines.append(json.dumps(ps, indent=2, ensure_ascii=False))
        lines.append("```")

    return "\n".join(lines) + "\n"


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--before", type=Path, required=True)
    ap.add_argument("--after", type=Path, required=True)
    ap.add_argument("--after-metrics", default="metrics.json")
    ap.add_argument("--out", type=Path, default=None)
    args = ap.parse_args()
    md = build_report(args.before, args.after, args.after_metrics)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(md, encoding="utf-8")
        print(f"Wrote {args.out}")
    else:
        print(md)


if __name__ == "__main__":
    main()
