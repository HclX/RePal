"""Portable `run_workflow` script for RePal two-stage native-4x map remastering.

Uses only public Antigravity `generate_image` (via `image-generator` subagent)
and deterministic `RePal/tools/track_b_pipeline.py` CLI commands. Contains zero
hardcoded user paths or external API dependencies.

Expected `args` (JSON object):
  scene_id      (int, optional if present in recipe)
  map_id        (int, required)
  work_dir      (str, required): checkpoint/work directory (outside git repo)
  recipe_path   (str, optional): defaults to `tools/map_remaster_recipes.yaml`
  style         (str, optional): overrides recipe style (default `hybrid`)
  prompt_hint   (str, optional): extra scene material/biome hint
  pause_s       (float, optional): delay between image calls (default 3.0)
  global_keys   (list[str], optional): subset/order of Stage-1 anchors to run
  patch_keys    (list[str], optional): subset/order of Stage-2 tiles to run
  auto_prepare  (bool, optional): run `track_b_pipeline.py prepare --from-recipe`
  auto_bake     (bool, optional): run `track_b_pipeline.py bake --strict-qc`
  search_dirs   (list[str], optional): extra dirs to scan if tool path differs
"""

import asyncio
import json
import os
import re
import shutil
import subprocess
import time
from pathlib import Path

import yaml


def _resolve_repal_root() -> Path:
    cwd = Path.cwd().resolve()
    for cand in (cwd, cwd / "RePal", *(Path(w).resolve() for w in (WORKSPACES or ())), *(Path(w).resolve() / "RePal" for w in (WORKSPACES or ()))):
        if (cand / "tools" / "track_b_pipeline.py").is_file():
            return cand
    raise RuntimeError(f"Could not locate RePal/tools/track_b_pipeline.py from cwd={cwd} or WORKSPACES={WORKSPACES}")


REPAL_ROOT = _resolve_repal_root()
PIPELINE_PY = REPAL_ROOT / "tools" / "track_b_pipeline.py"
DEFAULT_RECIPE = REPAL_ROOT / "tools" / "map_remaster_recipes.yaml"

map_id = int(args["map_id"])
work_dir = Path(args["work_dir"]).expanduser().resolve()
work_dir.mkdir(parents=True, exist_ok=True)

# Load declarative defaults + per-map recipe (if present)
recipe_path = Path(args["recipe_path"]).expanduser().resolve() if args.get("recipe_path") else DEFAULT_RECIPE
recipe = {}
if recipe_path.is_file():
    raw_rec = yaml.safe_load(recipe_path.read_text(encoding="utf-8")) or {}
    recipe.update(raw_rec.get("defaults") or {})
    maps_tbl = raw_rec.get("maps") or {}
    entry = maps_tbl.get(map_id) or maps_tbl.get(str(map_id)) or maps_tbl.get(f"map_{map_id:03d}") or {}
    if isinstance(entry, dict):
        recipe.update(entry)

scene_id = int(args.get("scene_id") or recipe.get("scene_id") or 0)
style = str(args.get("style") or recipe.get("style") or "hybrid")
prompt_hint = str(args.get("prompt_hint") if "prompt_hint" in args else (recipe.get("prompt_hint") or "")).strip()
pause_s = float(args.get("pause_s", recipe.get("pause_s", 3.0)))
only_globals = list(args.get("global_keys") or [])
only_patches = list(args.get("patch_keys") or [])
auto_prepare = bool(args.get("auto_prepare", False))
auto_bake = bool(args.get("auto_bake", False))

manifest_p = work_dir / "manifest_todo.json"
if auto_prepare and not manifest_p.is_file():
    if scene_id <= 0:
        raise RuntimeError("auto_prepare=True requires `scene_id` in args or recipe")
    cmd = [
        "python3",
        str(PIPELINE_PY),
        "prepare",
        "--scene",
        str(scene_id),
        "--work-dir",
        str(work_dir),
        "--native-4x",
        "--chained",
        "--force-map",
        "--style",
        style,
    ]
    if prompt_hint:
        cmd.extend(["--prompt-hint", prompt_hint])
    cp = subprocess.run(cmd, cwd=str(REPAL_ROOT), capture_output=True, text=True)
    if cp.returncode != 0:
        raise RuntimeError(f"prepare failed:\n{cp.stdout}\n{cp.stderr}")
    log(f"[PREPARE] prepared scene {scene_id} / map {map_id:03d} -> {work_dir}")

manifest = json.loads(manifest_p.read_text(encoding="utf-8")) if manifest_p.is_file() else {"items": []}
ai_out_p = work_dir / "ai_outputs.json"
ai_outputs = json.loads(ai_out_p.read_text(encoding="utf-8")) if ai_out_p.is_file() else {}

RESULT_SCHEMA = {
    "type": "object",
    "properties": {
        "saved_path": {"type": "string"},
        "status": {"type": "string"},
    },
    "required": ["saved_path", "status"],
}


def _candidate_search_dirs() -> list[Path]:
    dirs: list[Path] = []
    for raw in args.get("search_dirs") or []:
        p = Path(raw).expanduser()
        if p.is_dir():
            dirs.append(p)
    # Portable fallback: scan standard Antigravity/Jetski artifact roots under $HOME if present
    for root in (
        Path.home() / ".gemini" / "jetski" / "brain",
        Path.home() / ".gemini" / "antigravity" / "brain",
        Path(os.environ.get("ANTIGRAVITY_BRAIN_DIR", "")) if os.environ.get("ANTIGRAVITY_BRAIN_DIR") else None,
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
        # Check same filename inside known artifact dirs if subagent reported its own UUID dir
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


async def generate_one(key: str, image_paths: list[str], prompt_text: str, role_label: str) -> Path:
    dst = work_dir / f"{key}_ai.jpg"
    if key in ai_outputs and Path(ai_outputs[key]).is_file():
        log(f"[SKIP] {key} already generated -> {ai_outputs[key]}")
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
            ai_outputs[key] = str(dst)
            ai_out_p.write_text(json.dumps(ai_outputs, indent=2), encoding="utf-8")
            log(f"[OK] {key} -> {dst.name} ({dst.stat().st_size // 1024} KB)")
            return dst
        last_err = f"attempt {attempt}: status={status_str!r}, saved={saved_str!r}"
        log(f"[WARN] {key} {last_err}")
        if any(tok in status_str.lower() for tok in ("quota", "429", "503", "unavailable")):
            await asyncio.sleep(10.0 * attempt)
        else:
            await asyncio.sleep(5.0)
    raise RuntimeError(f"Failed to generate {key} after 4 attempts: {last_err}")


items = manifest.get("items", [])
by_key = {it["key"]: it for it in items}
stage1_items = [it for it in items if it.get("kind") == "map_global_anchor"]
stage2_items = [it for it in items if it.get("kind") == "map_patch"]

if only_globals:
    stage1_items = [by_key[k] for k in only_globals if k in by_key]
elif only_patches:
    # Selective tile re-roll mode: skip Stage-1 unless explicitly requested
    stage1_items = []

if only_patches:
    # Support both manifest items and newly appended patches in islands.json
    isl_all = json.loads((work_dir / f"map_{map_id:03d}_islands.json").read_text(encoding="utf-8"))
    p_by_k = {p["key"]: p for isl in isl_all for p in (isl.get("patches") or [])}
    default_p_prompt = stage2_items[0]["prompt"] if stage2_items else ""
    sel_stage2 = []
    for k in only_patches:
        if k in by_key:
            sel_stage2.append(by_key[k])
        elif k in p_by_k:
            sel_stage2.append({"key": k, "kind": "map_patch", "input_path": p_by_k[k]["input_path"], "prompt": default_p_prompt})
    stage2_items = sel_stage2


def _append_hint(prompt_txt: str) -> str:
    if prompt_hint and prompt_hint not in prompt_txt:
        return f"{prompt_txt} SCENE MATERIAL HINT: {prompt_hint}"
    return prompt_txt


if stage1_items:
    phase(f"Map {map_id:03d} Stage 1 Global Anchors ({len(stage1_items)})")
    first_global_dst: Path | None = None
    for idx, it in enumerate(stage1_items, 1):
        key = it["key"]
        g_imgs = [it["input_path"]]
        g_prompt = _append_hint(it["prompt"])
        if idx > 1 and first_global_dst is not None and first_global_dst.is_file():
            g_imgs.append(str(first_global_dst))
            g_prompt += (
                " GLOBAL QUADRANT PALETTE CONTINUITY WITH IMAGE 2: Image 1 is the EXACT target geometry to paint "
                "(follow Image 1's layout, coastlines, buildings, trees, and roads 1:1 — do NOT shift or copy Image 2's framing!). "
                "Image 2 is the finalized adjacent global master section of this exact same map — strictly match Image 2's exact "
                "sunlight temperature, foliage green, water hue, roof tiles, stone tone, shadow depth, and art finish!"
            )
        dst = await generate_one(key, g_imgs, g_prompt, f"Map {map_id:03d} Global {idx}/{len(stage1_items)}")
        if first_global_dst is None:
            first_global_dst = dst
        if idx < len(stage1_items) or stage2_items:
            await asyncio.sleep(pause_s)

if stage2_items:
    phase(f"Map {map_id:03d} Stage 2 Chained Native-4x Tiles ({len(stage2_items)})")
    for idx, it in enumerate(stage2_items, 1):
        key = it["key"]
        if key in ai_outputs and Path(ai_outputs[key]).is_file():
            log(f"[SKIP] {key} already complete ({idx}/{len(stage2_items)})")
            continue
        cp = subprocess.run(
            [
                "python3",
                str(PIPELINE_PY),
                "prepare-chained-patch",
                "--map",
                str(map_id),
                "--patch",
                key,
                "--work-dir",
                str(work_dir),
            ],
            cwd=str(REPAL_ROOT),
            capture_output=True,
            text=True,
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

if auto_bake:
    if scene_id <= 0:
        raise RuntimeError("auto_bake=True requires `scene_id` in args or recipe")
    phase(f"Map {map_id:03d} Strict-QC Bake")
    cp = subprocess.run(
        ["python3", str(PIPELINE_PY), "bake", "--scene", str(scene_id), "--work-dir", str(work_dir), "--strict-qc"],
        cwd=str(REPAL_ROOT),
        capture_output=True,
        text=True,
    )
    log(cp.stdout)
    if cp.returncode != 0:
        raise RuntimeError(f"bake --strict-qc failed:\n{cp.stdout}\n{cp.stderr}")

log(f"COMPLETED map_{map_id:03d}: {len(ai_outputs)} total outputs saved in {ai_out_p}")
print(json.dumps({"map_id": map_id, "scene_id": scene_id, "generated": len(ai_outputs), "ai_outputs": str(ai_out_p)}))
