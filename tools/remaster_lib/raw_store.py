"""Lossless raw AI output archive and recipe provenance (`raw_store`).

Default archive layout:
    <repo>/.raw_store/<category>/<asset_id>/
        raw_ai.png      (lossless raw AI generation output)
        recipe.json     (input_1x_sha256, grid, chroma_bg, model, prompt_hash, created_at)

Keeping raw lossless AI PNGs alongside their exact recipe guarantees that
every downstream re-bake (matting, alignment, Voronoi alpha-bleed, metadata
sync) is 100% reproducible without destructive re-edits on baked `.webp`s.
"""

from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import tempfile
from typing import Any

from PIL import Image

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_STORE_DIRNAME = ".raw_store"


def default_raw_store_root(repo_root: Path | None = None) -> Path:
    """Return `<repo>/.raw_store` (created lazily on write)."""
    base = Path(repo_root) if repo_root is not None else REPO_ROOT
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
) -> tuple[Path, Path]:
    """Archive a raw lossless PNG AI output and its `recipe.json` atomically.

    Returns `(png_path, recipe_path)`.
    """
    dst_dir = asset_dir(category, asset_id, store_root=store_root)
    dst_dir.mkdir(parents=True, exist_ok=True)

    if isinstance(image, (Path, str)):
        with Image.open(image) as src:
            img = src.copy()
    else:
        img = image

    if input_1x_sha256 is None and input_1x_path is not None:
        p1 = Path(input_1x_path)
        if p1.is_file():
            input_1x_sha256 = sha256_file(p1)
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
    if extra:
        for k, v in extra.items():
            if k not in recipe:
                recipe[k] = v

    recipe_path = dst_dir / "recipe.json"
    _atomic_write_text(recipe_path, json.dumps(recipe, ensure_ascii=False, indent=2) + "\n")
    return png_path, recipe_path


def load_recipe(
    category: str,
    asset_id: str | int,
    *,
    store_root: Path | None = None,
) -> dict[str, Any] | None:
    rp = asset_dir(category, asset_id, store_root=store_root) / "recipe.json"
    if not rp.is_file():
        return None
    return json.loads(rp.read_text(encoding="utf-8"))


def has_raw_output(
    category: str,
    asset_id: str | int,
    *,
    filename: str | None = None,
    store_root: Path | None = None,
) -> bool:
    recipe = load_recipe(category, asset_id, store_root=store_root)
    if not recipe:
        return False
    fname = filename or str(recipe.get("raw_file") or "raw_ai.png")
    return (asset_dir(category, asset_id, store_root=store_root) / fname).is_file()


def load_raw_output(
    category: str,
    asset_id: str | int,
    *,
    filename: str | None = None,
    store_root: Path | None = None,
) -> tuple[Image.Image, dict[str, Any]]:
    """Load archived lossless PNG and its `recipe.json`."""
    d = asset_dir(category, asset_id, store_root=store_root)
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
