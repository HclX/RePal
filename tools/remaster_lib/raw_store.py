"""Lossless raw AI output archive and recipe provenance (`raw_store`).

Supports both:
  1. **Versioned iteration layout** (recommended for Google Drive / `rclone` sync):
       <raw_root>/
         maps/map_<NNN>/
           inputs/                 # 1x / prepared inputs + old_stitched backup
           iterations/
             iter_001/
               recipe.json         # full provenance (scene, style, prompt_hint, parent_iter, ...)
               ai_outputs.json     # portable relative filenames inside iter_001
               *_ai.jpg            # generated AI outputs
               overview/           # stitched triptych & 1:1 zoom crops
           latest.json             # {"iteration": "iter_001", "updated_at": "..."} (no symlinks!)
         sprites/<category>/<asset_id>/
           inputs/                 # archived 1x / packed input sheet
           iterations/
             iter_001/
               recipe.json
               raw_ai.png
           latest.json
  2. **Legacy flat layout** (`<store_root>/<category>/<asset_id>/{raw_ai.png,recipe.json}`),
     preserved for backward compatibility when `iteration=None`.

Root resolution order (`default_raw_store_root`):
  1. `$REPAL_RAW_DIR` environment variable (if set)
  2. Sibling `<repo>/../RePal_Raw` (if directory exists)
  3. Fallback `<repo>/.raw_store`
"""

from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import tempfile
from typing import Any

from PIL import Image

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_STORE_DIRNAME = ".raw_store"
SIBLING_RAW_DIRNAME = "RePal_Raw"
_ITER_RE = re.compile(r"^iter_(\d+)$")


def default_raw_store_root(repo_root: Path | None = None) -> Path:
    """Resolve raw archive root (`$REPAL_RAW_DIR` -> `../RePal_Raw` -> `<repo>/.raw_store`)."""
    env_dir = os.environ.get("REPAL_RAW_DIR", "").strip()
    if env_dir:
        return Path(env_dir).expanduser().resolve()
    base = Path(repo_root).resolve() if repo_root is not None else REPO_ROOT
    sibling = base.parent / SIBLING_RAW_DIRNAME
    if sibling.is_dir():
        return sibling
    return base / DEFAULT_STORE_DIRNAME


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with Path(path).open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def prompt_sha256(prompt: str) -> str:
    return sha256_bytes(prompt.encode("utf-8"))


def normalize_asset_id(asset_id: str | int) -> str:
    if isinstance(asset_id, int):
        return f"{asset_id:03d}"
    return str(asset_id)


def asset_dir(
    category: str,
    asset_id: str | int,
    store_root: Path | None = None,
) -> Path:
    root = default_raw_store_root() if store_root is None else Path(store_root)
    return root / str(category) / normalize_asset_id(asset_id)


def list_iterations(base_dir: Path) -> list[str]:
    """Return sorted `iter_NNN` directory names under `<base_dir>/iterations/`."""
    iters_root = Path(base_dir) / "iterations"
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


def next_iteration_name(base_dir: Path) -> str:
    """Return the next sequential iteration name (`iter_001`, `iter_002`, ...)."""
    existing = list_iterations(base_dir)
    if not existing:
        return "iter_001"
    last_num = int(_ITER_RE.match(existing[-1]).group(1))
    return f"iter_{last_num + 1:03d}"


def read_latest_iteration(base_dir: Path) -> str | None:
    """Read `latest.json` pointer (falls back to highest `iter_NNN`)."""
    lp = Path(base_dir) / "latest.json"
    if lp.is_file():
        try:
            data = json.loads(lp.read_text(encoding="utf-8"))
            it = str(data.get("iteration") or "").strip()
            if it and (Path(base_dir) / "iterations" / it).is_dir():
                return it
        except Exception:
            pass
    existing = list_iterations(base_dir)
    return existing[-1] if existing else None


def write_latest_iteration(base_dir: Path, iteration: str) -> Path:
    """Atomically update `<base_dir>/latest.json` (plain JSON, cloud-sync safe)."""
    lp = Path(base_dir) / "latest.json"
    payload = {
        "iteration": str(iteration),
        "updated_at": datetime.now(timezone.utc).isoformat(),
    }
    _atomic_write_text(lp, json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
    return lp


def map_store_paths(
    map_id: int,
    *,
    iteration: str = "auto",
    store_root: Path | None = None,
) -> dict[str, Any]:
    """Resolve versioned raw-store directories for `map_<NNN>`.

    `iteration`:
      - `"auto"` / `"new"`: allocates the next `iter_NNN` directory
      - `"latest"`: reuses `latest.json` (or allocates `iter_001` if none exists)
      - explicit `"iter_001"` / `"v2"` etc.: uses that exact directory under `iterations/`
    """
    root = default_raw_store_root() if store_root is None else Path(store_root)
    map_base = root / "maps" / f"map_{int(map_id):03d}"
    inputs_dir = map_base / "inputs"
    if iteration in ("auto", "new"):
        iter_name = next_iteration_name(map_base)
    elif iteration == "latest":
        iter_name = read_latest_iteration(map_base) or "iter_001"
    else:
        iter_name = str(iteration).strip()
    iter_dir = map_base / "iterations" / iter_name
    return {
        "store_root": root,
        "map_base": map_base,
        "inputs_dir": inputs_dir,
        "iteration": iter_name,
        "iter_dir": iter_dir,
        "overview_dir": iter_dir / "overview",
        "recipe_path": iter_dir / "recipe.json",
        "ai_outputs_path": iter_dir / "ai_outputs.json",
    }


def _atomic_write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(dir=str(path.parent), prefix=f".{path.name}.", suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(text)
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def _atomic_save_png(path: Path, img: Image.Image) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(dir=str(path.parent), prefix=f".{path.name}.", suffix=".tmp.png")
    os.close(fd)
    try:
        img.save(tmp_name, format="PNG")
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def save_raw_output(
    category: str,
    asset_id: str | int,
    image: Image.Image | Path | str,
    *,
    input_1x_path: Path | str | None = None,
    input_1x_sha256: str | None = None,
    grid: Any = None,
    chroma_bg: str = "#FF00FF",
    model: str = "unknown",
    prompt: str = "",
    prompt_hash: str | None = None,
    filename: str = "raw_ai.png",
    store_root: Path | None = None,
    created_at: str | None = None,
    extra: dict[str, Any] | None = None,
    iteration: str | None = None,
    save_input_copy: bool = False,
) -> tuple[Path, Path]:
    """Archive a raw lossless PNG AI output and its `recipe.json` atomically.

    When `iteration` is provided (`"auto"`, `"latest"`, or `"iter_NNN"`), writes into
    `<asset_dir>/iterations/<iter_name>/` and updates `<asset_dir>/latest.json`.
    When `save_input_copy=True` and `input_1x_path` exists, copies the input image into
    `<asset_dir>/inputs/`.

    Returns `(png_path, recipe_path)`.
    """
    base_dir = asset_dir(category, asset_id, store_root=store_root)
    iter_name: str | None = None
    if iteration is not None:
        if iteration in ("auto", "new"):
            iter_name = next_iteration_name(base_dir)
        elif iteration == "latest":
            iter_name = read_latest_iteration(base_dir) or "iter_001"
        else:
            iter_name = str(iteration).strip()
        dst_dir = base_dir / "iterations" / iter_name
    else:
        dst_dir = base_dir
    dst_dir.mkdir(parents=True, exist_ok=True)

    if isinstance(image, (Path, str)):
        with Image.open(image) as src:
            img = src.copy()
    else:
        img = image

    archived_input_rel = ""
    if input_1x_path is not None:
        p1 = Path(input_1x_path)
        if p1.is_file():
            if input_1x_sha256 is None:
                input_1x_sha256 = sha256_file(p1)
            if save_input_copy:
                in_dir = base_dir / "inputs"
                in_dir.mkdir(parents=True, exist_ok=True)
                in_dst = in_dir / p1.name
                if not in_dst.is_file() or sha256_file(in_dst) != input_1x_sha256:
                    shutil.copy2(p1, in_dst)
                archived_input_rel = f"inputs/{p1.name}"
    if input_1x_sha256 is None:
        input_1x_sha256 = ""

    if prompt_hash is None:
        prompt_hash = prompt_sha256(prompt) if prompt else ""

    if created_at is None:
        created_at = datetime.now(timezone.utc).isoformat()

    png_path = dst_dir / filename
    _atomic_save_png(png_path, img)

    recipe: dict[str, Any] = {
        "category": str(category),
        "asset_id": normalize_asset_id(asset_id),
        "raw_file": filename,
        "input_1x_sha256": input_1x_sha256,
        "grid": grid,
        "chroma_bg": str(chroma_bg),
        "model": str(model),
        "prompt_hash": prompt_hash,
        "created_at": created_at,
    }
    if iter_name is not None:
        recipe["iteration"] = iter_name
    if archived_input_rel:
        recipe["input_file"] = archived_input_rel
    if extra:
        for k, v in extra.items():
            if k not in recipe:
                recipe[k] = v

    recipe_path = dst_dir / "recipe.json"
    _atomic_write_text(recipe_path, json.dumps(recipe, ensure_ascii=False, indent=2) + "\n")
    if iter_name is not None:
        write_latest_iteration(base_dir, iter_name)
    return png_path, recipe_path


def _resolve_read_dir(
    category: str,
    asset_id: str | int,
    *,
    store_root: Path | None = None,
    iteration: str | None = None,
) -> Path:
    base_dir = asset_dir(category, asset_id, store_root=store_root)
    if iteration is not None:
        if iteration == "latest":
            it = read_latest_iteration(base_dir)
            if it is not None:
                return base_dir / "iterations" / it
            return base_dir
        return base_dir / "iterations" / str(iteration).strip()
    if (base_dir / "recipe.json").is_file():
        return base_dir
    it = read_latest_iteration(base_dir)
    if it is not None:
        return base_dir / "iterations" / it
    return base_dir


def load_recipe(
    category: str,
    asset_id: str | int,
    *,
    store_root: Path | None = None,
    iteration: str | None = None,
) -> dict[str, Any] | None:
    rp = _resolve_read_dir(category, asset_id, store_root=store_root, iteration=iteration) / "recipe.json"
    if not rp.is_file():
        return None
    return json.loads(rp.read_text(encoding="utf-8"))


def has_raw_output(
    category: str,
    asset_id: str | int,
    *,
    filename: str | None = None,
    store_root: Path | None = None,
    iteration: str | None = None,
) -> bool:
    d = _resolve_read_dir(category, asset_id, store_root=store_root, iteration=iteration)
    rp = d / "recipe.json"
    if not rp.is_file():
        return False
    recipe = json.loads(rp.read_text(encoding="utf-8"))
    fname = filename or str(recipe.get("raw_file") or "raw_ai.png")
    return (d / fname).is_file()


def load_raw_output(
    category: str,
    asset_id: str | int,
    *,
    filename: str | None = None,
    store_root: Path | None = None,
    iteration: str | None = None,
) -> tuple[Image.Image, dict[str, Any]]:
    """Load archived lossless PNG and its `recipe.json`."""
    d = _resolve_read_dir(category, asset_id, store_root=store_root, iteration=iteration)
    recipe_path = d / "recipe.json"
    if not recipe_path.is_file():
        raise FileNotFoundError(f"Missing raw_store recipe: {recipe_path}")
    recipe = json.loads(recipe_path.read_text(encoding="utf-8"))
    fname = filename or str(recipe.get("raw_file") or "raw_ai.png")
    png_path = d / fname
    if not png_path.is_file():
        raise FileNotFoundError(f"Missing raw_store PNG: {png_path}")
    with Image.open(png_path) as im:
        loaded = im.copy()
    return loaded, recipe


def verify_recipe_input(recipe: dict[str, Any], input_1x_path: Path | str) -> bool:
    """Return True if `input_1x_path` matches `recipe['input_1x_sha256']`."""
    expected = str(recipe.get("input_1x_sha256") or "")
    if not expected:
        return False
    p = Path(input_1x_path)
    if not p.is_file():
        return False
    return sha256_file(p) == expected
