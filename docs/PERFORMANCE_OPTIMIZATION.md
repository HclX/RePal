# Performance & Memory Optimization Reference

This document records the major CPU and memory optimizations implemented in RePal (`v0.6.5`–`v0.6.6`), their measured impact, tunable environment/URL knobs, and the regression tests that guard them.

---

## 1. CPU & Rendering Optimizations

| Optimization | Commit | Impact | Key Files |
|---|---|---|---|
| **Eliminate idle PNG encoding on event-loop wake** | `3359ad4f` | Saved ~50% of a CPU core while idle in 4× HD mode (`flush_archived_replays` previously PNG-encoded the 1280×800 framebuffer unconditionally on every `about_to_wait`, even when no replay was archived). | `crates/pal-desktop/src/session_io.rs` |
| **Background / occluded window throttling** | `8ae151bc` | Throttles unfocused idle windows to ~10 fps and hidden/occluded windows to 0 fps while keeping simulation at 50 Hz. Stays at foreground rate when watched (active replay, RNG cutscene, attached Text Mode/LAN server, or boot splash). | `crates/pal-desktop/src/app_sim.rs`, `crates/pal-desktop/src/app_events.rs` |
| **Dirty-present foreground draw cap (`50 fps`) + skip-safe timer** | `c322b52f`, `19b3e613` | Originally capped software rendering at 15 fps before `RenderKey` frame-skipping landed. Updated to default `50 fps` dirty-present and only advance `last_present` on actual draws (never on skipped frames), eliminating the 15 fps / 10 Hz walking beat-frequency hitch (`#72`) and 60–80 ms keypress-to-display lag while keeping idle at ~0–1 fps and 10 Hz overworld walking at ~10 fps via `RenderKey` skipping. | `crates/pal-desktop/src/app_sim.rs`, `crates/pal-desktop/src/app_events.rs`, `site/js/host/core-host.js`, `site/js/host/wasm-runtime.js` |
| **Run-based 1:1 blending & cached 2×→4× HD chunk upscaling** | `79ba758b` | `blend_row_over` copies opaque runs with `memcpy` and skips transparent runs. HD map chunks (stored at 2×) are bilinear-upscaled once instead of every frame (~1M pixels/frame saved). HD frame time (Scene #34, 1280×800): **9.4 ms → 4.2 ms**. | `crates/pal-render/src/framebuffer.rs`, `crates/pal-render/src/cache.rs`, `crates/pal-render/src/world.rs` |
| **Viewport-scoped frame skipping (`RenderKey`)** | `f3d6f0c9`, `558b698f` | `PalRuntime::frame_unchanged()` skips redraw+present when all on-screen inputs (map, camera origin, viewport-culled visible sprites, `WorldRenderState`, HD mode, `AssetCache::generation`, UI dirty flags) are unchanged, with a 1 s safety net. Off-screen NPCs no longer trigger redraws. Idle HD CPU: **11.6% → 3.7%** (title screen **~3%**). | `crates/pal-runtime/src/lib.rs`, `crates/pal-render/src/world.rs`, `crates/pal-wasm/src/lib.rs`, `site/js/host/wasm-presenter.js` |

### Byte-Exact Equivalence Guard
- `crates/pal-runtime/tests/frame_skip_equivalence.rs` replays real `.repal.gz` archives tick-by-tick and asserts that **every** frame where `frame_unchanged()` returns `true` is byte-for-byte identical to a fresh render.
- `RenderKey` shares the exact same `visible_field_sprites()` selection function as `render_world()` so the skip predicate and renderer cannot drift.

---

## 2. Memory Optimizations

| Optimization | Commit | Impact | Key Files |
|---|---|---|---|
| **Lazy `ab_glyph` TTF rasterizer replacing `fontdue`** | `08e45f4a` | **−125 MB RAM at boot** (from ~129 MB down to ~5 MB). `fontdue::Font::from_bytes` eagerly pre-parsed all ~49k glyph outlines in `pal-cjk.ttf`; `ab_glyph` parses outlines on demand. Also shrinks headless Text Mode and Web WASM heap. | `crates/pal-render/Cargo.toml`, `crates/pal-render/src/font.rs` |
| **In-place 2×→4× HD chunk upscaling & 320 MB desktop budget** | `7504110a` | Replaced separate `#up2x` cached copies (which kept 2× source next to 4× upscale, +25% RAM) with in-place upscaling on upload. Halved LRU re-decodes at the same budget and reduced desktop default texture cache from 512 MB → **320 MB** (Web remains 256 MB). | `crates/pal-render/src/cache.rs`, `crates/pal-render/src/world.rs`, `crates/pal-desktop/src/main.rs` |
| **16-bit PCM HD BGM & 2-track LRU cache** | `d01060cb` | Decoded MP3/OGG HD BGM is now stored as stereo `i16` PCM (half the size of `f32`, matching 16-bit source precision) with an LRU cap of **2 tracks** instead of 6 (current track + previous track for back-and-forth room transitions). Cuts decoded audio RAM from ~85–200 MB down to ~20–30 MB. | `crates/pal-desktop/src/audio.rs` |
| **`A8` alpha-only `maskOnly` occluder storage & MaxRects + hollow-split packing** | — | `AssetCache` compacts `maskOnly: true` HD occluder pages (100% of maps with occluders) from 4-byte `RGBA` to 1-byte `A8` on upload (**−75% RAM**, e.g. 16 MB → 4 MB per full `2048×2048` page; `blit_masked_from_ground` reads `A8` directly on both 1:1 and 2×→4× paths). `track_b_pipeline.py` also replaces next-fit shelf packing with transparent-border trimming, recursive hollow-strip splitting, `pad=1`, multi-order adaptive-width MaxRects packing (**−23% to −35%** decoded pixels on showcase maps), and `method=6` lossless WebP while preserving `maskOnly` on repack. Guarded by `test_mask_only_occluders_compact_to_a8`, `blit_masked_from_ground_a8_matches_rgba_byte_for_byte`, and `test_skyline_occluder_packing_roundtrip_and_mask_only`. | `crates/pal-render/src/cache.rs`, `crates/pal-render/src/framebuffer.rs`, `tools/track_b_pipeline.py` |

---

## 3. Profiling & Runtime Knobs

### Environment Variables & Query Params
- `REPAL_MAX_FPS=<1..=50>`: Override Desktop foreground draw cap (default `50` dirty-present; `RenderKey` skips unchanged ticks).
- `?fps=<1..=60>`: Override Web foreground draw cap (default `50` dirty-present).
- `REPAL_TEXTURE_CACHE_MB=<N>`: Override Desktop texture cache budget in MiB (default `320`).
- `REPAL_PERF=1`: Print 5-second main-thread timing breakdown (`sim`, `render`, `blit_present`, `wait`, `skipped/s`), texture bytes per asset family, cache uploads/evictions/re-decodes, and process RSS to `stderr`.

### CPU Flamegraph Harness (`pprof`, Unix-only dev-dependency)
Run the desktop-equivalent HD replay profiling loop (no Linux `perf` permissions required):
```bash
RUSTFLAGS="-C force-frame-pointers=yes" CARGO_TARGET_DIR=target/profile \
CARGO_PROFILE_RELEASE_DEBUG=true CARGO_PROFILE_RELEASE_STRIP=false \
cargo test --release -p pal-runtime --features disk \
  --test profile_render -- --ignored --nocapture
```
Outputs `.tmp/profile/flamegraph.svg` plus self/inclusive CPU tables (`PAL_PROFILE_REPLAY` / `PAL_PROFILE_TICKS` override the replay and tick count).
