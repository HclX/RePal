# Gameplay Fixes & 1995 DOS PAL1 / SDLPAL Parity Reference

This document records verified root causes and authentic 1995 DOS PAL1 / SDLPAL parity fixes so future work does not re-introduce regressions or invent unauthentic behavior.

---

## 1. Original 1995 `MAP.MKF` 1-Tile Wall Leaks & `--obs fair` Dialogue-Prefix Exits (`f7e23d15`, `#41`, `#42`)

### Root Cause
1. **Wall leaks (`#41`, `#42`)**:
   - Original 1995 Softstar maps only paint a 1-tile-thick `#` (`b[1] & 0x20`) boundary ring around walkable roads/islands; exterior water, cliffs, and tree canopies are left unblocked (`0`).
   - Verified against SDLPAL `scene.c` (`PAL_UpdateParty` → `PAL_CheckObstacleWithRange`), original PAL1 only checks the single destination half-tile. Where the 1995 map artist missed a single diagonal `#` tile, an AI agent hugging walls walks right through onto open water/cliffs.
   - A full scan of all 200+ maps confirmed **3 genuine exterior leak holes** (each leaking 2,200–14,500 exterior tiles with **zero** events on the leaked side), while intentionally preserving legitimate 1-tile narrow bridges/doorways (e.g., Lock Demon Tower chain bridges, Yuhang Village, Ghost Yin Mountain):
     - **Map 39** (Scene #42 隐龙窟·外山林, `#42`): `(17, 90, 1)` = `(560, 1448)` — sealed 14,494 leaked water/cliff tiles.
     - **Map 45** (Scene #48 白河村外·林间小道, `#47`, `#48`): sealed Gap 1 (`(17,104,1)..(20,106,1)` = `(560..656, 1672..1704)`, cave-mouth clearing north bamboo/cliff leak), Gap 2 (`(29,100,1)`, `(29,99,1)`, `(26,95,1)`, `(26,96,1)`, `(27,96,0)` = SE corner & `spr=218` branch), and Gap 3 (`(18,88,1)`, `(18,89,0)` = `(576..592, 1416..1424)`, west-edge branch).
     - **Map 119** (Scene #14 仙灵岛·灵池, `#41`, `#44`):
       - `(24, 11, 1)` = `(784, 184)` — sealed 4,697 leaked exterior water tiles (`#41`).
       - `(33, 43, 0)` = `(1056, 688)` — sealed 68 leaked interior pond tiles (`#44`, SE stone-ring gap allowing walking onto `(896, 656)`).
     - **Map 70** (Scene #46 隐龙窟·中层大厅, `#45`): `(47, 95, 1)` = `(1504, 1520)` — sealed 14,051 leaked exterior void tiles near `ev#764`.
     - **Map 212** (Scene #214 大理城外·郊野山路): `(21, 39, 0)` = `(672, 624)` — sealed 2,212 leaked void tiles.
   - Patched centrally in `Game::apply_known_map_wall_patches()` (`crates/pal-core/src/game/mod.rs`) inside both `set_map_collision` and `set_map_collision_with_visuals`, applying identically across Desktop, Web, Headless, and Replays.
2. **Hidden cave entrance `ev#692` in `--obs fair` (`#42`)**:
   - `ev#692` (隐龙窟入口, `(400, 696)`, `sprite_id=0`, `trigger_mode=5`, `state=1`) runs `s_34ea`, which plays 11 lines of unconditional pre-entry banter (31 ops) before `0x0059` (`scene_change(44)`).
   - `is_exit_or_stair_event()` (`crates/pal-headless/src/text_mode/response/mod.rs`) previously stopped at 16 ops and broke on `op.text > 0`, hiding `ev#692` completely in `--obs fair`.
   - Updated to allow branch-free linear dialogue (up to 64 ops, aborting on any branch/jump/battle) before unconditional `0x0059` on initially-active touch triggers (`def.state > 0 && trigger_mode >= 4`), plus visible-landing check when the trigger tile itself is occluded inside a cave arch.
   - Full 11-chapter audit verified this surfaces exactly **4** genuine main-story exits (`S#18 ev#266`, `S#42 ev#692`, `S#100 ev#1895`, `S#145 ev#2475`) with **zero** secret-passage leaks.
- **Regression test**: `text_mode_issue_41_42_wall_hole_patches_and_cave_exit` in `crates/pal-headless/tests/text_mode_tests.rs`.

---

## 2. Authentic SDLPAL Animation & Screen Effects

| Mechanism | Commit | Authentic 1995 / SDLPAL Rule | Key Files |
|---|---|---|---|
| **3-frame NPC walk cycle (`#5`)** | `cb6dbc78` | SDLPAL `PAL_SceneDrawSprites` uses a **4-phase cycle** (`frame % 4`) mapped to 3 sprite frames: `0 → 0 (stand)`, `1 → 1 (left)`, `2 → 0 (stand)`, `3 → 2 (right)`. Blocked `npc_walk_dir` resets to standing frame `0`. | `crates/pal-core/src/game/world.rs`, `crates/pal-render/src/world.rs` |
| **Party & follower walk stride** | `053cf74f` | Matches SDLPAL `PAL_UpdatePartyGestures`: leader cycles `0 → 1 → 0 → 2`, while odd followers alternate feet (`0 → 2 → 0 → 1`) for natural staggered marching. | `crates/pal-core/src/game/world.rs` |
| **`0x0073` `VIDEO_FadeScreen` (`#6`)** | `cb6dbc78` | Authentic 12-step framebuffer cross-fade (`VIDEO_BackupScreen` snapshot blended into new frame over 12 steps), never an invented white flash. | `crates/pal-core/src/game/vm/opcodes_rpg.rs`, `crates/pal-render/src/lib.rs` |
| **Item quantity clamp** | `deb80b9a` | Matches SDLPAL `PAL_AddItemToInventory`: clamps inventory item counts at `99` instead of overflowing or exceeding DOS bounds. | `crates/pal-core/src/game/menu.rs`, `crates/pal-core/src/game/vm/opcodes_rpg.rs` |

---

## 3. Vision, Reachability & Input Improvements

| Feature / Fix | Commit | Summary | Key Files |
|---|---|---|---|
| **Unified VFS & Dir GOP occlusion threshold** | `7689fca9` | Unified `compute_gop_visual_flags` across loose-dir and `.rpk` VFS paths using `230 * tex_scale^2` opaque-pixel threshold (previously VFS used hardcoded `32 px`, falsely occluding partial door lintels/railings in pack mode). | `crates/pal-runtime/src/disk.rs` |
| **On-foot reachability (`~`) & lotus-pad hints (`#17`, `#25`)** | `d1b87f84` | Flood-fills from party over unblocked half-tiles while treating displacement touch-trigger zones as terminal, separating walkable `.` from unreachable water/void `~` on the Text Mode minimap, listing `reachable_hops` on unreachable `goto`, and adding `shot --small` (640×400). | `crates/pal-headless/src/text_mode/reach.rs`, `crates/pal-headless/src/text_mode/response/envelope.rs` |
| **8-way walking for touch D-pad & gamepad (`#27`)** | `18a03eaa`, `80fd51bf` | `held_step(4..=7)` alternates the two adjacent PAL diagonals using `x.div_euclid(16) & 1` parity (zero extra state, 100% replay-deterministic) and slides along walls when one diagonal is blocked. | `crates/pal-core/src/game/explore.rs`, `site/js/host/gamepad.js` |
| **Persistent LAN Agent token + native clipboard** | `a52b50c2`, `ff3e9bac` | Persists Desktop LAN auth token in `<user_dir>/agent_lan_token.txt` (`0600` on Unix) until explicitly rotated via bottom-bar `[Refresh]`, with `[Copy]` + auto-copy via native Linux `arboard` (X11/Wayland) and OS CLI fallbacks. | `crates/pal-desktop/src/session_io.rs`, `crates/pal-ui/src/draw/overlays.rs` |
