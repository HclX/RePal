---
name: remaster-map-4x
description: >-
  Deterministic two-stage native-4x map remastering pipeline for RePal using
  public Antigravity built-in `generate_image` (1K 16:9, zero API keys, zero
  external services). Covers recipe-driven prepare, Stage-1 palette-chained
  global coherence masters, Stage-2 chained native-4x tiles, strict-QC baking,
  mandatory stitched-overview visual QA, and surgical tile re-rolls.
---

# RePal Native-4× Map Remastering Workflow (`remaster-map-4x`)

This skill defines the **exact reproducible process** for remastering any RePal
(`1995 Chinese Paladin`) map at **true native `4×` pixel density** with zero
cross-tile seams, using only public Antigravity built-in `generate_image`
(`16:9` `1K`, up to 3 reference images) and open-source Python tools in `tools/`.

- **No `GEMINI_API_KEY` or cloud billing required.**
- **No per-map custom scripts:** per-map biome hints and defaults live
  declaratively in [`tools/map_remaster_recipes.yaml`](../../../tools/map_remaster_recipes.yaml).
- **Versioned raw-store archiving (Google Drive / `rclone` ready):** inputs, per-iteration AI outputs, `recipe.json`, and overviews are stored directly under `$REPAL_RAW_DIR` (or sibling `../RePal_Raw` if present, fallback `.raw_store`) with zero symlinks:
  ```text
  RePal_Raw/
    maps/map_<NNN>/
      inputs/                  # 1x prepared patches, manifest_todo.json, old_stitched.png
      iterations/
        iter_001/
          recipe.json          # full provenance (scene, style, prompt_hint, parent_iteration, QC)
          ai_outputs.json      # portable relative filenames
          *_ai.jpg             # generated Stage-1 & Stage-2 outputs
          overview/            # stitched triptych & 1:1 zoom crops
      latest.json              # active iteration pointer
  ```
- **100% checkpointed:** every generated image is saved immediately into `iterations/iter_NNN/ai_outputs.json` so runs can resume cleanly after rate limits or branch into `iter_002` (`iteration="new"`, `from_iteration="iter_001"`) for surgical tile re-rolls.

## Prerequisites

- Repo workspace containing `RePal/` and sibling `RePal_Assets/`
- Python 3.10+ with `numpy`, `pillow`, `scipy`, `pyyaml`
- An Antigravity agent session with built-in `generate_image` (`AspectRatio: "16:9"`)
- Scratch work directory outside git-tracked folders (e.g. `.tmp/work_map<NNN>`)

## Deterministic 6-Step Pipeline

### Step 1 — Back Up Current Map & Capture BEFORE Screenshots

Before overwriting `RePal_Assets/assets/graphics/maps_hd/map_<NNN>/`, save a
full-resolution stitched backup (plus its `1×` bounding-box sidecar) so the
final stitched triptych shows **Original `1×` | Old HD | New Native-`4×`** with
zero aspect-ratio distortion:

```bash
python3 tools/render_map_overview.py backup \
  --map <MAP_ID> \
  --out .tmp/work_map<NNN>/old_stitched.png
```

Optionally capture BEFORE `1280×800` live in-game screenshots using `repal --text`
at the coordinates listed under `live_shots` in `tools/map_remaster_recipes.yaml`:

```bash
./target/release/repal --text --new \
  -c "continue; /tp <SCENE_ID> <X> <Y>; wait 5; shot .tmp/work_map<NNN>/before.png; quit"
```

### Step 2 — Prepare Stage-1 Globals & Stage-2 Native-`4×` Chained Manifest

```bash
python3 tools/track_b_pipeline.py prepare \
  --scene <SCENE_ID> \
  --work-dir .tmp/work_map<NNN> \
  --from-recipe
```

This loads defaults and any map-specific `prompt_hint` from
`tools/map_remaster_recipes.yaml` (equivalent to passing
`--native-4x --style hybrid --chained --force-map [--prompt-hint "..."]`).

It writes:
- `<work_dir>/manifest_todo.json` — ordered Stage-1 `map_global_anchor` items
  (`1376×768` at `1×`) followed by Stage-2 `map_patch` items (`344×192` `1×`
  upscaled nearest-neighbor to `1376×768` `4×`, 48px/40px overlap).
- `<work_dir>/map_<NNN>_islands.json` — island bounding boxes and tile layout.

### Step 3 — Generate Stage-1 Globals & Stage-2 Chained Native-`4×` Tiles

Run sequentially with a **`3 s` pause** between calls (parallel bursts of 6+
calls trigger transient HTTP 429/503 rate limits; sequential 3 s pacing achieves
near-zero retries).

#### Option A — Automated Workflow Script (when `run_workflow` is available)

Execute [`scripts/remaster_map_workflow.py`](scripts/remaster_map_workflow.py)
with `run_workflow`:

```json
{
  "scene_id": 5,
  "map_id": 2,
  "work_dir": "/abs/path/to/.tmp/work_map002",
  "pause_s": 3.0
}
```

Optional args:
- `maps`: list of per-map spec dicts (`{map_id, scene_id, work_dir, old_stitched?}`) to process an entire level in one single approval/run
- `recipe_path`: custom recipe YAML (defaults to `tools/map_remaster_recipes.yaml`)
- `prompt_hint`: extra biome/material instruction appended to prompts
- `global_keys`: list of specific Stage-1 keys to generate
- `patch_keys`: list of specific Stage-2 tile keys in exact generation order (for surgical re-rolls)
- `auto_prepare`: `true` to run Step 2 automatically if `manifest_todo.json` is absent
- `auto_bake`: `true` to run Step 4 (`bake --strict-qc`) automatically right after generation
- `auto_overview`: `true` (with optional `overview_dir`) to automatically render Step 5's stitched 3-panel overview (`triptych`) and 1:1 seam crops (`crops`) after each map bakes

#### Option B — Direct Turn-by-Turn Agent Execution (works in every Antigravity client)

1. **Stage 1 (`kind == "map_global_anchor"`):**
   - For `global01`: call `generate_image(AspectRatio="16:9", ImagePaths=[item["input_path"]], Prompt=item["prompt"])`.
   - For `global02..N`: pass `ImagePaths=[item["input_path"], global01_saved_path]` and append:
     > *"GLOBAL QUADRANT PALETTE CONTINUITY WITH IMAGE 2: Follow Image 1's exact layout/framing 1:1 — do NOT shift to Image 2's framing. Match Image 2's exact sunlight temperature, water hue, foliage green, roof tile tone, and Style D+ finish."*
   - Copy each generated image to `<work_dir>/<key>_ai.jpg` and record `<key>: <path>` in `<work_dir>/ai_outputs.json`.
   - **Visually inspect Stage-1 global anchor(s) before starting Stage 2!** Catching semantic misreads here (e.g., murky brown DOS water read as dry dirt) saves an entire Stage-2 pass.

2. **Stage 2 (`kind == "map_patch"`):**
   For each tile in order (skipping keys already present in `ai_outputs.json`):
   - Refresh its `4×` neighbor overlap band + Stage-1 global anchor crop:
     ```bash
     python3 tools/track_b_pipeline.py prepare-chained-patch \
       --map <MAP_ID> \
       --patch <PATCH_KEY> \
       --work-dir .tmp/work_map<NNN>
     ```
   - Reload `<work_dir>/map_<NNN>_islands.json` to get `input_path` (Image 1, now containing finalized `4×` neighbor overlap pixels) and `global_anchor_path` (Image 2, the `1376×768` Stage-1 crop for this exact tile).
   - Call `generate_image(AspectRatio="16:9", ImagePaths=[input_path, global_anchor_path], Prompt=item["prompt"])`.
   - Copy result to `<work_dir>/<key>_ai.jpg` and checkpoint immediately into `<work_dir>/ai_outputs.json`.

### Step 4 — Bake with `--strict-qc`

```bash
python3 tools/track_b_pipeline.py bake \
  --scene <SCENE_ID> \
  --work-dir .tmp/work_map<NNN> \
  --strict-qc
```

Confirm exit code `0` and verify printed telemetry:
- `shift_4x` within a few pixels across patches
- `k_detail: 1.0` (`preserve_native_detail=True`, preserving full native-`4×` sharpness)
- `0 holes`, `max_FN <= 16`, `max_FP <= 16`
- `seams=PASS`, `camera=PASS`

For coastal maps with wide featureless open-ocean borders (e.g., `map_002` where
offshore pure-water tiles contain zero piers/boats/coastlines), run the
deterministic offshore water cleanup/extension pass and re-verify:

```bash
python3 tools/extend_map_water.py --map <MAP_ID>
python3 tools/track_b_pipeline.py verify-map --map <MAP_ID> --strict-qc
```

This uses `map_<NNN>.bin` tile IDs (with a `>= 36` logical-px protected safety
margin around every land/pier/boat/tree tile) to seamlessly feather the map's
own calibrated Native-`4×` calm harbor water across strictly offshore pure-water
pixels, eliminating diffusion mudflat hallucinations and open-sea voids with
zero extra image-generation calls.

### Step 5 — Mandatory Stitched Overview & Visual QA

**Never commit a map based solely on numeric QC.** Always render and visually
inspect the full stitched map and 1:1 seam crops:

```bash
python3 tools/render_map_overview.py triptych \
  --map <MAP_ID> \
  --old .tmp/work_map<NNN>/old_stitched.png \
  --out .tmp/work_map<NNN>/stitched_overview.png \
  --out-full .tmp/work_map<NNN>/new_stitched_full.png

python3 tools/render_map_overview.py crops \
  --old .tmp/work_map<NNN>/old_stitched.png \
  --new .tmp/work_map<NNN>/new_stitched_full.png \
  --out .tmp/work_map<NNN>/zoom_crops.png
```

Also capture AFTER `1280×800` live screenshots with `repal --text` and build
side-by-side comparisons (`tools/render_map_overview.py sbs`). Check for:
- Cross-tile brightness/hue/texture seams
- Material misreads (e.g., water painted as dirt, wooden piers warped)
- Hallucinated props not present in Original `1×` DOS
- Sprite-to-ground harmony and occluder sorting in live screenshots

### Step 6 — Surgical Tile Re-Roll (If Visual QA Finds Local Defects)

Do **not** discard clean tiles when only a localized subset has an issue:

1. Add or refine `prompt_hint` for that map in `tools/map_remaster_recipes.yaml`.
2. Delete **only** the affected patch keys (and any bad Stage-1 global anchor)
   from `<work_dir>/ai_outputs.json`.
3. Re-generate affected keys **outward from already-clean neighbors** (pass the
   ordered list via `patch_keys` in `remaster_map_workflow.py`, or run Step 3B
   in outward order).
4. Re-run Step 4 (`bake --strict-qc`) and Step 5 (`render_map_overview.py`) until
   both numeric QC and visual inspection pass cleanly.

## Hygiene Rules

- Never commit `<work_dir>` or `.tmp/` scratch files to git.
- Never modify `*_1x.webp` retro assets.
- Keep `tools/map_remaster_recipes.yaml` free of machine-local paths or secrets.
