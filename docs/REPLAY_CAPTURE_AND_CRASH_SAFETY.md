# Replays, Crash-Safe Auto-Archiving & Audio-Muxed Video Export

This document covers the `.repal.gz` archive format, crash-safe live auto-archiving (`#37`), and tick-exact stereo audio-muxed video export (`#11`).

---

## 1. Unified `.repal.gz` Archive Format (`2dd9e425`, `019c9a72`, `3cb3a292`, `9ab3cbb1`, `c2152f9f`)

- Every replay archive (auto-archive, manual export, bug reports, shipped recordings) uses `.repal.gz` (gzip-compressed USTAR `.tar` containing `manifest.json`, per-segment `anchor.json`/`events.json`/`annotations.json`/`thumb.png`, optional `end_screenshot.png` and `state.json`).
- Using `.repal.gz` ensures GitHub issue attachments accept drag-and-drop uploads directly; `read_repal_file` / `repal-loader.js` remain backward-compatible with legacy `.repal` and `.json`.
- **Bug reports** (`9ab3cbb1`, `c2152f9f`) automatically trim the exported bundle to the **last 3 checkpoints** (each segment carries its own full save anchor and replays standalone), keeping bug-report archives small and fast to upload.

---

## 2. Crash-Safe Auto-Archiving & Signal Handling (`4248c381`, `#37`)

### Root Cause of `#37`
Previously, `finished_archive` was only populated on session boundaries (New Game / Load Save / Return to Title) and `archive_active_replay_on_exit()` only ran on `WindowEvent::CloseRequested`. A long `--listen` GUI+Text session terminated by external `SIGTERM` (or `Ctrl+C` / crash) lost the entire in-memory recording.

### Implemented Safeguards
1. **Shared `AutoReplayArchiver` & `ProfilePaths`** (`crates/pal-runtime/src/repal_archive.rs`, `profile.rs`, `#37`, `#78`):
   - Reused identically by **GUI**, **GUI+Text (`--gui --text` / `--gui --listen`)**, and **headless `--text` (`--listen`, stdio, and batch)** — no mode-specific drift.
   - `maybe_checkpoint()` spawns a background gzip writer thread (at most 1 in-flight at a time; skips PNG encoding on background ticks so main-thread overhead is <1 ms) whenever:
     - A new replay segment is split (scene change / battle end / save) and ≥ 60 s elapsed since the last flush, **or**
     - ≥ 180 s (3 minutes) elapsed with new recorded events.
   - Each session allocates **one** rolling file in `<user_dir>/replays/v<version>/` and atomically updates it via `.tmp` → `fs::rename`.
   - On `NewGame` / `LoadSave`, `ReturnToTitle` / `GameOver` (including declining defeat retry), or clean exit (`quit`, EOF, `SIGTERM`/`SIGINT`), the archiver finalizes that same path synchronously (clearing segments on `ReturnToTitle`/`GameOver` so subsequent starts never double-write).
2. **Graceful `SIGTERM` / `SIGINT` Flush** (`crates/pal-desktop/src/main.rs`, `app_events.rs`, `pal-headless/src/text_mode/mod.rs`):
   - Unix installs a lightweight signal handler setting a global `AtomicBool` (`SIGNAL_EXIT`), polled by both `DesktopApp::about_to_wait` and `run_text_mode`'s `--listen`/stdio loops. Receiving `SIGTERM` or `SIGINT` synchronously flushes the active replay up to the last tick and exits cleanly.
3. **Human-Readable Timestamps & Mixed-Format Rotation** (`crates/pal-runtime/src/repal_archive.rs`):
   - Filenames use `<prefix>_<YYYY-MM-DD_HH-MM-SS>_<seq:04>_sc<S>.repal.gz` (local wall-clock time on Unix, UTC fallback elsewhere).
   - `auto_replay_sort_key()` parses human-readable timestamps as well as legacy `unix_ms` and `unix_secs` filenames so `rotate_auto_replays()` sorts all generations chronologically.
4. **Visibility**: `--listen` logs `[repal] Replay auto-archive dir: <dir>` on startup and `[repal] Live replay checkpoint: <path>` on first checkpoint flush.

---

## 3. Tick-Exact Audio-Muxed Video Capture & Export (`43b9626b`, `fbf1af1b`, `#11`)

Both Text Mode live capture (`capture start <out.mp4|out.gif|dir> [--stride N] [--with-thought]`) and offline CLI export (`repal --replay-export-video <in.repal.gz> <out.mp4|out.gif|dir>`) share `FrameRecorder` (`crates/pal-headless/src/capture.rs`) and `OfflineAudioMixer` (`crates/pal-headless/src/offline_audio.rs`):

- **Zero extra Rust codec crates**: Video streams raw RGBA framebuffers to `ffmpeg -f rawvideo` via `stdin`; PNG directory targets work even without `ffmpeg`.
- **Zero-drift stereo audio**: Renders exact 20 ms chunks (`882` stereo frames/tick at `44,100 Hz` — `44100 / 50 == 882` exact) on **every** simulation tick regardless of video `stride`, mixing:
  - HD BGM (`audio/bgm_hd/mus_XXX.{mp3,ogg}`, decoded via `ffmpeg` and LRU-cached),
  - 1995 OPL3 / MIDI BGM (`pal_core::synth::DualSynth`, used in Retro mode or when HD BGM is absent),
  - Up to 16 concurrent PCM WAV SFX voices (`audio/sfx/sfx_XXX.wav`).
- **Deadlock-free fast mux**: Audio PCM writes to a sibling temp `.f32le` file during capture; `finish()` runs a millisecond `-c:v copy -c:a aac/libopus -movflags +faststart -shortest` mux (no video re-encode) and cleans up temp files (also guarded in `Drop`).
- **Pre-roll & opt-out**: `--start-tick N` pre-rolls audio events during `0..N` so BGM is already playing at frame 0; `--no-audio` produces a silent video; `.gif` and PNG directories automatically skip audio muxing.
- **Asset settling & cached-pack auto-detection (`#63`)**:
  - `export_repal_video` synchronously settles render assets via `HeadlessApp::render_settled_frame()` on captured ticks (guarded by `FrameRecorder::will_capture_next_tick()` so high `--stride` exports skip rendering discarded frames) and services same-tick `LoadScene`/`LoadChapter`/`PlayRng` host commands inside `step_one_tick`'s `on_after_event` callback.
  - Both `--replay-export-video` and `--text` fall back to `<user_dir>/assets_cache/packs` (`pack-manifest.json` + `<user_dir>/pack.key` via `load_pack_key_for_packs` / `REPAL_PACK_KEY`) when no explicit `--packs-dir` or loose `--assets` directory is supplied, and `--replay-export-video` fails fast if no valid assets or packs are found.

### Example Commands
```bash
# Export a .repal.gz replay to 25fps HD MP4 with synchronized BGM + SFX + AI thought subtitles
repal --replay-export-video session.repal.gz demo.mp4 --with-thought --assets /path/to/assets

# Export a specific tick slice at 50fps in 1995 Retro mode (OPL3 MIDI audio)
repal --replay-export-video session.repal.gz clip.mp4 --retro --stride 1 --start-tick 1000 --end-tick 2500
```
