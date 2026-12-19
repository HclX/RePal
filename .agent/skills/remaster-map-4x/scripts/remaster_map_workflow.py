"""Portable `run_workflow` script for RePal two-stage native-4x map remastering.

Uses only public Antigravity `generate_image` (via `image-generator` subagent)
and deterministic `RePal/tools/track_b_pipeline.py` + `render_map_overview.py`
CLI commands. Contains zero hardcoded user paths or external API dependencies.

Versioned Raw-Store Layout (default when `work_dir` is omitted or `raw_store` is set):
    <raw_store>/maps/map_<NNN>/
      inputs/                   # 1x / prepared input patches, manifest_todo.json, old_stitched.png
      iterations/
        iter_001/
          recipe.json           # full provenance (scene, style, prompt_hint, parent_iter, timestamps, QC)
          ai_outputs.json       # portable relative filenames inside iter_001
          *_ai.jpg              # generated Stage-1 & Stage-2 AI outputs
          overview/             # stitched triptych + 1:1 zoom crops for this iteration
      latest.json               # plain JSON pointer (Google Drive / rclone safe)

Supports both single-map mode (`map_id` in `args`) and multi-map batch mode
(`maps: [{map_id, scene_id, ...}, ...]`).
"""

import asyncio
from datetime import datetime, timezone
import json
import os
import re
import shutil
import subprocess
import time
from pathlib import Path

try:
    import yaml
except ImportError:
    yaml = None


def _resolve_repal_root() -> Path:
    cwd = Path.cwd().resolve()
    cands = [cwd, cwd / "RePal"]
    for w in (WORKSPACES or ()):
        wp = Path(w).resolve()
        cands.extend([wp, wp / "RePal"])
    for cand in cands:
        if (cand / "tools" / "track_b_pipeline.py").is_file():
            return cand
    raise RuntimeError(f"Could not locate RePal/tools/track_b_pipeline.py from cwd={cwd}")


REPAL_ROOT = _resolve_repal_root()
PIPELINE_PY = REPAL_ROOT / "tools" / "track_b_pipeline.py"
OVERVIEW_PY = REPAL_ROOT / "tools" / "render_map_overview.py"
DEFAULT_RECIPE = REPAL_ROOT / "tools" / "map_remaster_recipes.yaml"
_ITER_RE = re.compile(r"^iter_(\d+)$")

RESULT_SCHEMA = {
    "type": "object",
    "properties": {
        "saved_path": {"type": "string"},
        "status": {"type": "string"},
    },
    "required": ["saved_path", "status"],
}


def _resolve_raw_store(cfg: dict) -> Path:
    raw_arg = cfg.get("raw_store") or args.get("raw_store")
    if raw_arg:
        return Path(str(raw_arg)).expanduser().resolve()
    env_dir = os.environ.get("REPAL_RAW_DIR", "").strip()
    if env_dir:
        return Path(env_dir).expanduser().resolve()
    sibling = REPAL_ROOT.parent / "RePal_Raw"
    if sibling.is_dir():
        return sibling
    return REPAL_ROOT / ".raw_store"


def _list_iterations(map_base: Path) -> list[str]:
    iters_root = map_base / "iterations"
    if not iters_root.is_dir():
        return []
    found: list[tuple[int, str]] = []
    for child in iters_root.iterdir():
        if child.is_dir():
            m = _ITER_RE.match(child.name)
            if m:
                found.append((int(m.group(1)), child.name))
    found.sort(key=lambda x: x[0])
    return [name for _, name in found]


def _next_iteration_name(map_base: Path) -> str:
    existing = _list_iterations(map_base)
    if not existing:
        return "iter_001"
    last_num = int(_ITER_RE.match(existing[-1]).group(1))
    return f"iter_{last_num + 1:03d}"


def _read_latest_iteration(map_base: Path) -> str | None:
    lp = map_base / "latest.json"
    if lp.is_file():
        try:
            it = str(json.loads(lp.read_text(encoding="utf-8")).get("iteration") or "").strip()
            if it and (map_base / "iterations" / it).is_dir():
                return it
        except Exception:
            pass
    existing = _list_iterations(map_base)
    return existing[-1] if existing else None


def _write_latest_iteration(map_base: Path, iter_name: str) -> None:
    lp = map_base / "latest.json"
    lp.write_text(
        json.dumps(
            {"iteration": iter_name, "updated_at": datetime.now(timezone.utc).isoformat()},
            ensure_ascii=False,
            indent=2,
        ) + "\n",
        encoding="utf-8",
    )


def _candidate_search_dirs() -> list[Path]:
    dirs: list[Path] = []
    for raw in args.get("search_dirs") or []:
        p = Path(raw).expanduser()
        if p.is_dir():
            dirs.append(p)
    for root in (
        Path.home() / ".gemini" / "jetski" / "brain",
        Path.home() / ".gemini" / "antigravity" / "brain",
        Path.home() / ".gemini" / "antigravity-cli" / "brain",
        Path(os.environ["ANTIGRAVITY_BRAIN_DIR"]) if os.environ.get("ANTIGRAVITY_BRAIN_DIR") else None,
    ):
        if root is not None and root.is_dir():
            if CONVERSATION_ID and (root / CONVERSATION_ID).is_dir():
                dirs.append(root / CONVERSATION_ID)
            for child in root.iterdir():
                if child.is_dir():
                    dirs.append(child)
    return dirs


def find_generated_file(returned_path: str, image_name: str, since_ts: float) -> Path | None:
    if returned_path:
        p = Path(returned_path.strip()).expanduser()
        if p.is_file():
            return p
        for d in _candidate_search_dirs():
            p2 = d / p.name
            if p2.is_file():
                return p2
    prefix = image_name.lower()
    cands: list[tuple[float, Path]] = []
    for base in _candidate_search_dirs():
        for pat in (f"{prefix}_*.jpg", f"{prefix}_*.png", f"{prefix}.jpg", f"{prefix}.png"):
            for f in base.glob(pat):
                try:
                    mt = f.stat().st_mtime
                    if mt >= since_ts - 5.0:
                        cands.append((mt, f))
                except OSError:
                    pass
    if cands:
        cands.sort(key=lambda x: x[0], reverse=True)
        return cands[0][1]
    return None


def load_recipe(map_id: int, recipe_path: Path) -> dict:
    rec: dict = {}
    if yaml is not None and recipe_path.is_file():
        raw = yaml.safe_load(recipe_path.read_text(encoding="utf-8")) or {}
        rec.update(raw.get("defaults") or {})
        maps_tbl = raw.get("maps") or {}
        entry = maps_tbl.get(map_id) or maps_tbl.get(str(map_id)) or maps_tbl.get(f"map_{map_id:03d}") or {}
        if isinstance(entry, dict):
            rec.update(entry)
    return rec


async def run_one_map(cfg: dict) -> dict:
    map_id = int(cfg["map_id"])
    rpath = Path(cfg["recipe_path"]).expanduser().resolve() if cfg.get("recipe_path") else DEFAULT_RECIPE
    recipe = load_recipe(map_id, rpath)
    scene_id = int(cfg.get("scene_id") or recipe.get("scene_id") or 0)
    style = str(cfg.get("style") or recipe.get("style") or "hybrid")
    prompt_hint = str(cfg["prompt_hint"] if "prompt_hint" in cfg else (recipe.get("prompt_hint") or "")).strip()
    pause_s = float(cfg.get("pause_s", args.get("pause_s", recipe.get("pause_s", 3.0))))
    only_globals = list(cfg.get("global_keys") or [])
    only_patches = list(cfg.get("patch_keys") or [])
    auto_prepare = bool(cfg.get("auto_prepare", args.get("auto_prepare", True)))
    auto_bake = bool(cfg.get("auto_bake", args.get("auto_bake", False)))
    auto_overview = bool(cfg.get("auto_overview", args.get("auto_overview", False)))
    auto_backup = bool(cfg.get("auto_backup", args.get("auto_backup", True)))

    # Resolve storage layout: versioned raw_store (default) vs legacy flat work_dir
    use_versioned = bool(cfg.get("raw_store") or args.get("raw_store") or not cfg.get("work_dir"))
    iter_name: str | None = None
    parent_iter = str(cfg.get("from_iteration") or args.get("from_iteration") or "").strip() or None

    if use_versioned:
        raw_root = _resolve_raw_store(cfg)
        map_base = raw_root / "maps" / f"map_{map_id:03d}"
        work_dir = map_base / "inputs"
        iter_spec = str(cfg.get("iteration") or args.get("iteration") or "latest").strip()
        if iter_spec in ("new", "auto"):
            iter_name = _next_iteration_name(map_base)
        elif iter_spec == "latest":
            iter_name = _read_latest_iteration(map_base) or "iter_001"
        else:
            iter_name = iter_spec
        out_dir = map_base / "iterations" / iter_name
        overview_dir = Path(cfg.get("overview_dir") or args.get("overview_dir") or (out_dir / "overview")).expanduser().resolve()
        work_dir.mkdir(parents=True, exist_ok=True)
        out_dir.mkdir(parents=True, exist_ok=True)
        _write_latest_iteration(map_base, iter_name)
    else:
        map_base = None
        work_dir = Path(cfg["work_dir"]).expanduser().resolve()
        out_dir = work_dir
        overview_dir = Path(cfg.get("overview_dir") or args.get("overview_dir") or work_dir).expanduser().resolve()
        work_dir.mkdir(parents=True, exist_ok=True)

    # Optional BEFORE backup saved directly into inputs/old_stitched.png
    old_stitched_p = Path(cfg["old_stitched"]).expanduser().resolve() if cfg.get("old_stitched") else (work_dir / "old_stitched.png")
    if auto_backup and not old_stitched_p.is_file():
        cp_b = subprocess.run(
            ["python3", str(OVERVIEW_PY), "backup", "--map", str(map_id), "--out", str(old_stitched_p)],
            cwd=str(REPAL_ROOT), capture_output=True, text=True,
        )
        if cp_b.returncode == 0:
            log(f"[BACKUP] Saved {old_stitched_p}")
        else:
            log(f"[WARN] backup map_{map_id:03d} skipped: {cp_b.stderr.strip()}")

    # Prepare Stage-1 / Stage-2 inputs directly inside inputs/
    manifest_p = work_dir / "manifest_todo.json"
    if auto_prepare and not manifest_p.is_file():
        if scene_id <= 0:
            raise RuntimeError(f"map_{map_id:03d}: auto_prepare=True requires scene_id")
        cmd = [
            "python3", str(PIPELINE_PY), "prepare",
            "--scene", str(scene_id), "--work-dir", str(work_dir),
            "--native-4x", "--chained", "--force-map", "--style", style,
        ]
        if prompt_hint:
            cmd.extend(["--prompt-hint", prompt_hint])
        cp = subprocess.run(cmd, cwd=str(REPAL_ROOT), capture_output=True, text=True)
        if cp.returncode != 0:
            raise RuntimeError(f"prepare map_{map_id:03d} failed:\n{cp.stdout}\n{cp.stderr}")

    manifest = json.loads(manifest_p.read_text(encoding="utf-8")) if manifest_p.is_file() else {"items": []}

    # Load (or seed from parent_iter) iteration outputs; keep portable ai_outputs.json in out_dir
    # and active runtime ai_outputs.json (with resolved paths) in work_dir for track_b_pipeline.py
    iter_ai_out_p = out_dir / "ai_outputs.json"
    work_ai_out_p = work_dir / "ai_outputs.json"

    def _load_portable_ai(p: Path, base: Path) -> dict[str, str]:
        if not p.is_file():
            return {}
        raw_map = json.loads(p.read_text(encoding="utf-8"))
        resolved: dict[str, str] = {}
        for k, v in raw_map.items():
            vp = Path(v)
            if not vp.is_absolute():
                vp = base / vp
            if vp.is_file():
                resolved[k] = str(vp.resolve())
        return resolved

    ai_outputs = _load_portable_ai(iter_ai_out_p, out_dir)
    if use_versioned and parent_iter and map_base is not None:
        parent_dir = map_base / "iterations" / parent_iter
        parent_ai = _load_portable_ai(parent_dir / "ai_outputs.json", parent_dir)
        reroll_set = set(only_globals) | set(only_patches)
        inherited = 0
        for k, src_str in parent_ai.items():
            if k in reroll_set or k in ai_outputs:
                continue
            src_p = Path(src_str)
            dst_p = out_dir / src_p.name
            if not dst_p.is_file():
                shutil.copy2(src_p, dst_p)
            ai_outputs[k] = str(dst_p.resolve())
            inherited += 1
        if inherited:
            log(f"[INHERIT] Copied {inherited} unchanged tiles from {parent_iter} -> {iter_name}")

    def _sync_ai_outputs() -> None:
        portable = {k: Path(v).name for k, v in ai_outputs.items()}
        iter_ai_out_p.write_text(json.dumps(portable, indent=2) + "\n", encoding="utf-8")
        if work_ai_out_p != iter_ai_out_p:
            work_ai_out_p.write_text(json.dumps(ai_outputs, indent=2) + "\n", encoding="utf-8")

    _sync_ai_outputs()

    # Save / update iteration recipe.json
    recipe_record = {
        "map_id": map_id,
        "scene_id": scene_id,
        "iteration": iter_name or "flat",
        "parent_iteration": parent_iter,
        "style": style,
        "native_4x": True,
        "chained": True,
        "prompt_hint": prompt_hint,
        "pause_s": pause_s,
        "only_globals": only_globals,
        "only_patches": only_patches,
        "inputs_dir": "../inputs" if use_versioned else ".",
        "created_at": datetime.now(timezone.utc).isoformat(),
    }
    iter_recipe_p = out_dir / "recipe.json"
    if iter_recipe_p.is_file():
        try:
            prev_rec = json.loads(iter_recipe_p.read_text(encoding="utf-8"))
            if prev_rec.get("created_at"):
                recipe_record["created_at"] = prev_rec["created_at"]
        except Exception:
            pass
    iter_recipe_p.write_text(json.dumps(recipe_record, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    async def generate_one(key: str, image_paths: list[str], prompt_text: str, role_label: str) -> Path:
        dst = out_dir / f"{key}_ai.jpg"
        if key in ai_outputs and Path(ai_outputs[key]).is_file():
            log(f"[SKIP] {key} already generated")
            return Path(ai_outputs[key])
        img_name = re.sub(r"[^a-zA-Z0-9_]", "_", key).lower()
        paths_bullet = "\n".join(f"{i + 1}. `{p}`" for i, p in enumerate(image_paths))
        agent_prompt = (
            f"Generate ONE 16:9 image using `generate_image` with:\n"
            f"- `AspectRatio`: \"16:9\"\n"
            f"- `ImageName`: \"{img_name}\"\n"
            f"- `ImagePaths` (in this exact order):\n{paths_bullet}\n"
            f"- `Prompt` (verbatim):\n\"{prompt_text}\"\n\n"
            f"After `generate_image` succeeds, immediately call `finish` with "
            f"`saved_path` set to the exact saved file path and `status` set to \"ok\". "
            f"If `generate_image` fails with a rate limit / quota / capacity error, do NOT retry inside this turn — "
            f"immediately call `finish` with `saved_path: \"\"` and `status: \"error: <message>\"`."
        )
        last_err = ""
        for attempt in range(1, 5):
            t0 = time.time()
            res = await agent(
                prompt=agent_prompt,
                schema=RESULT_SCHEMA,
                role=f"{role_label} (try {attempt})" if attempt > 1 else role_label,
                type_name="image-generator",
            )
            saved_str = (res or {}).get("saved_path", "")
            status_str = (res or {}).get("status", "")
            found = find_generated_file(saved_str, img_name, t0)
            if found is not None and found.stat().st_size > 4096:
                shutil.copy2(found, dst)
                ai_outputs[key] = str(dst.resolve())
                _sync_ai_outputs()
                log(f"[OK] {key} -> {dst.name} ({dst.stat().st_size // 1024} KB)")
                return dst
            last_err = f"attempt {attempt}: status={status_str!r}, saved={saved_str!r}"
            log(f"[WARN] {key} {last_err}")
            if any(tok in status_str.lower() for tok in ("quota", "429", "503", "unavailable")):
                await asyncio.sleep(10.0 * attempt)
            else:
                await asyncio.sleep(5.0)
        raise RuntimeError(f"Failed to generate {key} after 4 attempts: {last_err}")

    def _append_hint(txt: str) -> str:
        if prompt_hint and prompt_hint not in txt:
            return f"{txt} SCENE MATERIAL HINT: {prompt_hint}"
        return txt

    items = manifest.get("items", [])
    by_key = {it["key"]: it for it in items}
    stage1_items = [it for it in items if it.get("kind") == "map_global_anchor"]
    stage2_items = [it for it in items if it.get("kind") == "map_patch"]

    if only_globals:
        stage1_items = [by_key[k] for k in only_globals if k in by_key]
    elif only_patches:
        stage1_items = []

    if only_patches:
        isl_all = json.loads((work_dir / f"map_{map_id:03d}_islands.json").read_text(encoding="utf-8"))
        p_by_k = {p["key"]: p for isl in isl_all for p in (isl.get("patches") or [])}
        default_p = stage2_items[0]["prompt"] if stage2_items else ""
        stage2_items = [
            by_key[k] if k in by_key else {"key": k, "kind": "map_patch", "input_path": p_by_k[k]["input_path"], "prompt": default_p}
            for k in only_patches if (k in by_key or k in p_by_k)
        ]

    if stage1_items:
        phase(f"Map {map_id:03d} ({iter_name or 'flat'}) Stage 1 Global Anchors ({len(stage1_items)})")
        first_global_dst: Path | None = None
        for idx, it in enumerate(stage1_items, 1):
            key = it["key"]
            g_imgs = [it["input_path"]]
            g_prompt = _append_hint(it["prompt"])
            if idx > 1 and first_global_dst is not None and first_global_dst.is_file():
                g_imgs.append(str(first_global_dst))
                g_prompt += (
                    " GLOBAL QUADRANT PALETTE CONTINUITY WITH IMAGE 2: Image 1 is the EXACT target geometry to paint "
                    "(follow Image 1's layout, framing, rooms, buildings, trees, and local surface colors 1:1 — do NOT shift "
                    "or copy Image 2's layout!). Image 2 is the finalized adjacent global master section of this exact same map — "
                    "strictly match Image 2's lighting temperature, shadow depth, brushstroke scale, and lineless Style D+ finish!"
                )
            dst = await generate_one(key, g_imgs, g_prompt, f"Map {map_id:03d} Global {idx}/{len(stage1_items)}")
            if first_global_dst is None:
                first_global_dst = dst
            if idx < len(stage1_items) or stage2_items:
                await asyncio.sleep(pause_s)

    if stage2_items:
        phase(f"Map {map_id:03d} ({iter_name or 'flat'}) Stage 2 Chained Native-4x Tiles ({len(stage2_items)})")
        for idx, it in enumerate(stage2_items, 1):
            key = it["key"]
            if key in ai_outputs and Path(ai_outputs[key]).is_file():
                log(f"[SKIP] {key} already complete ({idx}/{len(stage2_items)})")
                continue
            cp = subprocess.run(
                ["python3", str(PIPELINE_PY), "prepare-chained-patch", "--map", str(map_id), "--patch", key, "--work-dir", str(work_dir)],
                cwd=str(REPAL_ROOT), capture_output=True, text=True,
            )
            if cp.returncode != 0:
                raise RuntimeError(f"prepare-chained-patch failed for {key}:\n{cp.stdout}\n{cp.stderr}")

            islands = json.loads((work_dir / f"map_{map_id:03d}_islands.json").read_text(encoding="utf-8"))
            pinfo = next((p for isl in islands for p in (isl.get("patches") or []) if p.get("key") == key), None)
            img_paths = [(pinfo or {}).get("input_path") or it["input_path"]]
            ga_path = (pinfo or {}).get("global_anchor_path")
            if ga_path and Path(ga_path).is_file():
                img_paths.append(ga_path)
            has_ov = bool((pinfo or {}).get("chained_overlap"))
            prompt_txt = _append_hint(it["prompt"])
            if has_ov and "already-painted HD overlap border" not in prompt_txt:
                prompt_txt += (
                    " CRITICAL CHAINED OUTPAINTING CONTINUITY: Any already-painted HD overlap border band in Image 1 is "
                    "finalized from adjacent tiles — preserve those overlap pixels faithfully and seamlessly continue their "
                    "exact lighting, material finish, brushwork, and surface scale across the pixelated remainder with ZERO seam!"
                )
            await generate_one(key, img_paths, prompt_txt, f"Map {map_id:03d} Tile {idx}/{len(stage2_items)} ({key})")
            if idx < len(stage2_items):
                await asyncio.sleep(pause_s)

    bake_ok = None
    bake_msg = ""
    if auto_bake:
        if scene_id <= 0:
            raise RuntimeError(f"map_{map_id:03d}: auto_bake=True requires scene_id")
        phase(f"Map {map_id:03d} Strict-QC Bake")
        cp = subprocess.run(
            ["python3", str(PIPELINE_PY), "bake", "--scene", str(scene_id), "--work-dir", str(work_dir), "--strict-qc"],
            cwd=str(REPAL_ROOT), capture_output=True, text=True,
        )
        bake_ok = cp.returncode == 0
        bake_msg = (cp.stdout + "\n" + cp.stderr).strip()
        for line in bake_msg.splitlines()[-6:]:
            log(f"  {line}")

    overview_path = ""
    if auto_overview:
        phase(f"Map {map_id:03d} Stitched Overview")
        overview_dir.mkdir(parents=True, exist_ok=True)
        out_tri = overview_dir / f"map{map_id:03d}_stitched_overview.png"
        out_full = overview_dir / f"map{map_id:03d}_new_stitched_full.png"
        out_crops = overview_dir / f"map{map_id:03d}_zoom_crops.png"
        cmd_t = ["python3", str(OVERVIEW_PY), "triptych", "--map", str(map_id), "--out", str(out_tri), "--out-full", str(out_full)]
        if old_stitched_p.is_file():
            cmd_t.extend(["--old", str(old_stitched_p)])
        cp_t = subprocess.run(cmd_t, cwd=str(REPAL_ROOT), capture_output=True, text=True)
        if cp_t.returncode == 0:
            overview_path = str(out_tri)
            cmd_c = ["python3", str(OVERVIEW_PY), "crops", "--new", str(out_full), "--out", str(out_crops)]
            if old_stitched_p.is_file():
                cmd_c.extend(["--old", str(old_stitched_p)])
            subprocess.run(cmd_c, cwd=str(REPAL_ROOT), capture_output=True, text=True)
            log(f"[OVERVIEW] {out_tri.name}")
        else:
            log(f"[WARN] overview map_{map_id:03d} failed: {cp_t.stderr.strip()}")

    recipe_record.update({
        "updated_at": datetime.now(timezone.utc).isoformat(),
        "generated_count": len(ai_outputs),
        "bake_ok": bake_ok,
        "overview_dir": "overview" if overview_path else "",
    })
    iter_recipe_p.write_text(json.dumps(recipe_record, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    return {
        "map_id": map_id,
        "scene_id": scene_id,
        "iteration": iter_name or "flat",
        "inputs_dir": str(work_dir),
        "iter_dir": str(out_dir),
        "recipe_path": str(iter_recipe_p),
        "generated": len(ai_outputs),
        "bake_ok": bake_ok,
        "overview": overview_path,
        "ai_outputs": str(iter_ai_out_p),
        "bake_tail": bake_msg.splitlines()[-3:] if bake_msg else [],
    }


batch_specs = list(args["maps"]) if args.get("maps") else [args]
results = []
for spec in batch_specs:
    try:
        res = await run_one_map(spec)
        results.append(res)
    except Exception as exc:
        log(f"[ERROR] map_{spec.get('map_id')} failed: {exc}")
        results.append({"map_id": spec.get("map_id"), "error": str(exc)})

print(json.dumps({"maps_completed": len(results), "results": results}, indent=2))
