# Asset Pack Architecture, Completeness Gate & Loading UX

This document summarizes the `v0.6.0`–`v0.6.2` overhaul of RePal's `.rpk` asset packaging and loading pipeline (`#18`), why the earlier fine-grained layout failed, and the invariants enforced by CI.

---

## 1. Postmortem: Why Sprites & Title Backdrop Went Missing (`v0.5.5` / `packs-v4`)

In the earlier fine-grained pack layout (`boot`, `shared`, per-region, per-map `map-hd-XXX`, `rng-XX`, plus an on-demand `extra` fallback):
1. **Schema mismatch in `tools/build_asset_packs.py`**: Battle team rosters in `enemies.yaml` use `members: [{enemy_id}]`, but the builder read a non-existent `enemies` key. As a result, **100% of enemy battle sprites (`graphics/abc/*`, 459 files)** fell into `extra-*.rpk`.
2. **Missing engine-drawn & script-indirect assets**:
   - Title screen backdrop `FBP #60` (`fbp_override = Some(60)`) was omitted from `boot`, landing in `extra-1.rpk` (18.9 MB) — causing black title screens until `extra-1` finished downloading (or permanently on Desktop).
   - `role_set_sprite` (`0x0065`), `battlefield_set` (`0x004A`), and `battle_start` / `fbp_show` inside branched/called sub-scripts were not attributed to `shared` or region packs.
3. **Desktop `OverlayVfs` did not download `extra` packs on demand**, causing missing assets to be permanently blacklisted for the session.

---

## 2. New Architecture: `base` + Per-Chapter Layout (`59ef051b`, `68e0333e`)

To eliminate on-demand pack-miss failures by construction:
- **`base` shards** (`manifest.boot`): Contains core data, scripts, fonts, UI, all engine-drawn FBPs (`ENGINE_FBP_IDS`, including `FBP #60`), `shared` runtime/save-dependent assets (`graphics/f/`, `graphics/fire/`, `audio/sfx/`, `role_set_sprite` MGOs, `battlefield_set` FBPs), and any multi-chapter HD maps/RNG cutscenes.
- **Per-chapter shards** (`manifest.scenes[scene_id]`): Each chapter pack bundles its region's maps, GOPs, MGOs, enemy ABCs, FBPs, exclusive HD maps, and exclusive RNG cutscenes (attributed via recursive script label propagation).
- **Zero on-demand misses**: `manifest.shared`, `manifest.maps`, `manifest.rng`, and `manifest.prefetch` are empty in the new layout — entering a scene only ever requires `base` + that scene's single chapter package.
- **Deterministic keys & category-stable shards** (`4ed86469`, `8f099c23`):
  - Content keys are derived deterministically and wrapped with a human-friendly **passphrase** (`PBKDF2`) instead of a raw 64-hex key.
  - Shards are grouped by asset category so updating one asset class (e.g., HD maps) does not churn unrelated shards.
- **CDN ordering** (`cc0fd4f9`): Packs serve from `raw.githubusercontent.com` first with `jsDelivr` as fallback.

---

## 3. CI Completeness Gate

`tools/build_asset_packs.py` includes an independent verifier (`check_layout`) that derives per-scene requirements directly from `scenes.yaml`, `events.yaml`, `enemies.yaml`, and reachable script graphs, and **refuses to emit packs** if any required asset falls outside `base + chapter`.

Wired into `.github/workflows/ci.yml`:
```bash
python3 tools/build_asset_packs.py check --assets site/assets
```

---

## 4. Async Loading Overlay, Cache Verification & Download-All

| Feature | Commits | Behavior |
|---|---|---|
| **Async chapter download + loading overlay** | `ca9b8e84`, `f31f96a2`, `0ec23e47` | On Desktop `LoadScene`, missing chapter packs download on a background thread while withholding `HostReply::SceneLoaded` (keeping simulation & `.repal` replay 100% deterministic). A dedicated loading panel with progress bar (`12.3 / 29.9 MB · 41%`) appears after a 300 ms debounce so cached transitions never flash. Failed downloads auto-retry every 3 s. |
| **Session-memoized SHA-256 verification** | `ca9b8e84`, `6f09ffe1` | `PackFetcher` records verified stamps (persisted across launches until file size/mtime changes) instead of re-hashing ~80–100 MB of cached packs on every scene change or startup. |
| **Download All for Offline** | `ca9b8e84`, `0ec23e47`, `6f09ffe1` | Available in Title Options and In-Game System menu on both Desktop and Web, downloading all remaining chapter packs in the background with live progress. |
| **Legacy cache GC & Web version pinning** | `852f30c8` | Automatically cleans up obsolete legacy tarball hash caches and pins Web packs strictly to `assets-lock.json`. |
| **Offline manifest caching & fallback** | `#111` | **Desktop**: `PackFetcher::fetch_manifest_from_urls()` reuses `<cache>/packs/pack-manifest.json` immediately when its SHA-256 matches `assets-lock.json` (zero network wait), tries all `manifest_urls` mirrors in order on miss, and falls back to a valid cached manifest when unpinned URLs fail offline (fail-closed when a pinned SHA mismatches). **Web**: `PackManager` persists `pack-manifest.json` inside `PackStorage` (OPFS/IndexedDB `meta`) keyed by `manifestUrl` and falls back to it on offline fetch failure (including during passphrase unlock in `main.js`). |
| **Embedded lock & headless pack sync** | `fix/embedded-lock-pack-sync` | Desktop GUI, headless `--text`, and `--replay-export-video` always use the compiled-in `EMBEDDED_LOCK` (ignoring any stale sidecar `exe_dir/assets-lock.json`; `updater.rs` logs copy warnings instead of swallowing them). Auto-detected `<cache>/packs` must match the embedded lock's SHA-256 (`resolve_cached_packs_dir`), and `--text` / `--replay-export-video` share `assets_bootstrap::sync_packs_from_target()` to refresh stale manifests, GC old `.rpk` files, and update `boot` packs (printing a notice to `stderr` if optional chapter packs are not yet cached). Explicit `--packs-dir`, `--assets`, local loose `assets/`, and `--assets-url` / `REPAL_ASSETS_URL` overrides are preserved. |
