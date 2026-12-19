"""Shared deterministic library for RePal's offline AI HD remastering pipeline.

Provides canonical primitives reused across `track_b_pipeline.py`,
`mgo_consistency.py`, `battle_remaster.py`, `ball_remaster.py`, and
`mgo_review/auto_qc.py`:

- `raw_store`: Lossless PNG raw AI output archive + `recipe.json` provenance.
- `packing`: Native 43:24 (1376x768) sheet packing, `cols % 3 == 0` directional
  grid enforcement, grid-shift detection, `"trim"` coords & split UI atlases.
- `matting`: Adaptive `#FF00FF`/`#00E050`/`#000000` background selection,
  1x-silhouette-gated chroma despill, vectorized Voronoi alpha-bleed, and
  additive black-background luminance keying for `fire/` VFX.
- `align`: Unified global scale `s_global`, global-anchor registration, and
  deterministic 1x-mask static-pixel locking to eliminate temporal boiling.
- `metadata`: Atomic JSON metadata updater & deterministic `shadowStripped`
  detection.
- `qc`: Unified QC engine (MGO, f, abc, fire, fbp, maps_hd) with 6 new hard
  gates plus deterministic MGO repair (`repair_mgo_deterministic`).
"""

from __future__ import annotations

from . import align, matting, metadata, packing, qc, raw_store
from .packing import BOX_H, BOX_W, NATIVE_ASPECT, NATIVE_H, NATIVE_W

__all__ = [
    "BOX_W",
    "BOX_H",
    "NATIVE_W",
    "NATIVE_H",
    "NATIVE_ASPECT",
    "raw_store",
    "packing",
    "matting",
    "align",
    "metadata",
    "qc",
]
