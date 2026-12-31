# RePal Autonomous Playtest Replay Corpus (`test_data/replays/`)

Self-contained segmented `.repal.gz` (`.tar.gz`) replay archives recorded during an autonomous `--obs fair` full-game playthrough of RePal on `v0.6.19` (`engine_version: "0.5.0"`, `tainted_by_debug: false`), covering Yuhang Inn through the Nanzhao finale.

Each `.repal.gz` contains `manifest.json` (carrying `engine_version`, `tainted_by_debug`, and `debug_mode`) + standalone per-segment `save.json`, `events.json`, and optional `annotations.json` (AI thought commentary subtitles exportable via `repal --replay-export-srt`). Archives are directly playable in `repal` (drag & drop or `F8`), Web Replay Theater, and verifiable headlessly via the unified `pal_runtime::replay_player::ReplayPlayer`:

```bash
# Verify the v0.6.19 replay corpus:
REPAL_VERIFY_DIR=test_data/replays/v0.6.19 cargo test --release -p pal-runtime --features disk --test verify_repal -- --nocapture

# Or recursively verify all version directories:
REPAL_VERIFY_DIR=test_data/replays cargo test --release -p pal-runtime --features disk --test verify_repal -- --nocapture
```

## Replay Index

### `v0.6.19/` (`engine_version: "0.5.0"`, `--obs fair`, `tainted_by_debug: false`)

| File | Size | Segments | Ticks / Events | Story Coverage |
| :--- | :---: | :---: | :---: | :--- |
| `v0.6.19/01_ch1_yuhang_opening.repal.gz` | 2.4 KiB | 1 | 9,946 / 543 | Ch1: Yuhang Inn opening → Fairy Island Pier (`sc1 -> sc15`) |
| `v0.6.19/02_ch1_fairy_island.repal.gz` | 14.6 KiB | 1 | 70,616 / 3,421 | Ch1: Fairy Island (`sc15`) |
| `v0.6.19/03_ch2_suzhou_lin_manor.repal.gz` | 36.7 KiB | 2 | 342,115 / 8,124 | Ch2: Suzhou & Lin Manor (`sc22 -> sc38`) |
| `v0.6.19/04_ch2_yinlong_cave.repal.gz` | 84.3 KiB | 3 | 1,066,291 / 14,392 | Ch2: Suzhou West & Hidden Dragon Cave (`sc39 -> sc41 -> sc47`) |
| `v0.6.19/05_ch3_baihe_tomb_guiyin.repal.gz` | 265.0 KiB | 3 | 1,511,464 / 74,847 | Ch3: Baihe, General's Tomb & Guiyin (`sc49 -> sc53 -> sc69`) |
| `v0.6.19/06_ch4_yangzhou_toad_cave.repal.gz` | 157.6 KiB | 3 | 403,998 / 35,986 | Ch4: Yangzhou, Well & Toad Cave (`sc80 -> sc92 -> sc109`) |
| `v0.6.19/07_ch5_capital_manor.repal.gz` | 140.9 KiB | 2 | 139,086 / 35,734 | Ch5: Capital & Minister Manor (`sc112 -> sc118`) |
| `v0.6.19/08_ch5_shushan_demon_tower.repal.gz` | 110.5 KiB | 2 | 505,723 / 17,931 | Ch5: Shushan & Demon Lock Tower (`sc155 -> sc152`) |
| `v0.6.19/09_ch6_shenggu_house.repal.gz` | 41.0 KiB | 1 | 45,560 / 1,442 | Ch6: Shenggu House (`sc174`) |
| `v0.6.19/10_ch6_past_waterway.repal.gz` | 78.1 KiB | 1 | 1,314,027 / 10,778 | Ch6: Ten Years Ago Waterway (`sc231`) |
| `v0.6.19/11_ch7_nanzhao_undersea_1.repal.gz` | 168.4 KiB | 1 | 2,224,737 / 34,558 | Ch7: Nanzhao Undersea Passage (`sc291`) |
| `v0.6.19/12_ch7_nanzhao_undersea_2.repal.gz` | 245.1 KiB | 1 | 4,261,785 / 54,607 | Ch7: Nanzhao Undersea Hub (`sc293`) |
| `v0.6.19/13_ch7_nanzhao_finale.repal.gz` | 122.4 KiB | 2 | 839,813 / 10,986 | Ch7: Nanzhao Finale & Ending (`sc288 -> sc278`) |

## Verification Summary (`verify_repal` on `origin/main` `aa801bdc`)

- **13/13** archives loaded and replayed cleanly (total **303,349** events; **1.43 MiB** compressed / **12.90 MiB** uncompressed).
- **9/10** inter-segment boundaries matched bit-for-bit (`sceneId`, `(x, y)`, `cash`, `rng`).
- **1 known drift**: `v0.6.19/05_ch3_baihe_tomb_guiyin.repal.gz` segment 01 → 02 (`got sc#73 (928,1072) cash=19961 rng=2670911811` vs `exp sc#69 (560,1848) cash=20111 rng=658066193`); segments 00 → 01 and 02 finish cleanly.
