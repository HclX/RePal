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
     - **Map 45** (Scene #48 白河村外·林间小道, `#47`, `#48`, `#49`): sealed Gap 1 (`(17,104,1)..(20,106,1)` = `(560..656, 1672..1704)`, cave-mouth clearing north bamboo/cliff leak), Gap 2 (`(29,100,1)`, `(29,99,1)`, `(26,95,1)`, `(26,96,1)`, `(27,96,0)` = SE corner & `spr=218` branch), Gap 3 (`(18,88,1)`, `(18,89,0)` = `(576..592, 1416..1424)`, west-edge branch), and the east plank-bridge end void gap (`(63,87,0)` = `(2016, 1392)`).
     - **Map 59** (Scene #54 白河村东·岔路口): `(1,83,1)`, `(1,84,0)`, `(1,84,1)`, `(2,85,0)`, `(1,85,1)`, `(2,86,0)` — SW exit road far-west cap behind `e926` (`x=32..64`), preventing north-edge bypass of `e926` into exterior forest/void.
     - **Map 60** (Scene #55 鬼阴山·入口山道, `#49`): `(47,96,0)`, `(47,97,0)` = `(1504, 1536..1552)` and east border `(63,87,0)` = `(2016, 1392)` — sealed cliff/bush corner void leak.
     - **Map 61** (Scene #68 鬼阴山·外山路, `#57`): Gap 1 `(10, 87, 1)` = `(336, 1400)` SW cliff-rim 1-tile hole leaking 14,015 cliff/edge/void tiles (`(2032, 1768)` off-map, `(2016, 2032)`, `(624, 1544)`), and Gap 2 `(28,17,1)..(32,21,0)` northern fenced-road NE cap sealing the `s69` entry pocket (`void=0, edge=0`).
     - **Map 116** (Scene #129 京城·澡堂, `#49`): `(35,40,0)`, `(35,41,0)`, `(35,42,0)`, `(34,40,0)` = `(1088..1120, 640..672)` — sealed SE counter-back floor edge void leak.
     - **Map 119** (Scene #14 仙灵岛·灵池, `#41`, `#44`):
       - `(24, 11, 1)` = `(784, 184)` — sealed 4,697 leaked exterior water tiles (`#41`).
       - `(33, 43, 0)` = `(1056, 688)` — sealed 68 leaked interior pond tiles (`#44`, SE stone-ring gap allowing walking onto `(896, 656)`).
     - **Map 125** (Scene #57 玉佛寺·遗址林间空地, `#49`): `(59,126,0)`, `(59,127,0)` = `(1888, 2016..2032)` — sealed SE border 2-tile void leak.
     - **Map 137** (Scene #150/#161 锁妖塔外·铁链桥一, `#49`): `(37,34,0)`, `(37,35,0)`, `(37,36,0)` = `(1184, 544..576)` (NE snow-cliff cloud void leak) and `(36,66,0)` = `(1152, 1056)` (2nd snow-cliff 1-tile chasm gap), while preserving the legitimate iron chain bridge `(21,53,1)` = `(688, 856)`.
     - **Map 138** (Scene #162 锁妖塔外·铁链桥二): `(33,32,0)` = `(1056, 512)` — sealed main iron chain SW-side 1-tile cloud gap while preserving chain tile `(33,31,1)`.
     - **Map 148** (Scene #168 锁妖塔·八层): `(40,48,0)` = `(1280, 768)` — sealed central temple courtyard SE cliff-edge 1-tile gap while preserving chain tile `(29,54,1)`.
     - **Map 158** (Scene #175/#183 桃源村): `(22,78,1)` = `(720, 1256)`, `(28,64,0)` = `(896, 1024)`, `(44,106,0)` = `(1408, 1696)` — sealed 3 peach-forest border 1-tile gaps.
     - **Map 169** (Scene #209/#270 大理城·当铺与装备铺): `(29,77,0)` = `(928, 1232)` (armor-shop back wall) and `(29,52,1)` = `(944, 840)` (pawnshop jar-side wall base).
     - **Map 184** (Scene #228/#234 十年前·王宫内殿): `(31,60,1)` = `(1008, 968)` — sealed locked prison cell iron-bar door 1-tile gap.
     - **Map 188** (Scene #231 十年前·地下水道深处): `(53,75,1)` = `(1712, 1208)`, `(54,76,0)` = `(1728, 1216)`, `(55,78,0)` = `(1760, 1248)` — sealed east dead-end cliff-wall 3-tile gap while keeping corridor `(53,76,0)` walkable.
     - **Map 191** (Scene #292 南诏王宫·海底通道二): `(53,88,0)` = `(1696, 1408)` — sealed SE cliff-wall 1-tile gap while keeping walkway `(52,88,1)` open.
     - **Map 193** (Scene #235 十年前·南诏水患城街, `#49`): `(0,49,1)` = `(16, 792)`, `(5,78,0)` = `(160, 1248)` — sealed NW raised wall & roof-edge 1-tile void leaks.
     - **Map 199** (Scene #253 十年前·盛渔村王小虎家, `#49`): `(17,23,0)`, `(18,23,0)` = `(544..576, 368)` — sealed NW interior room wall 2-tile void leak.
     - **Map 70** (Scene #46 隐龙窟·中层大厅, `#45`): `(47, 95, 1)` = `(1504, 1520)` — sealed 14,051 leaked exterior void tiles near `ev#764`.
     - **Map 212** (Scene #214 大理城外·郊野山路): `(21, 39, 0)` = `(672, 624)` — sealed 2,212 leaked void tiles.
     - **Map 217** (Scene #219 试炼窟·四层): `(18, 64, 0)` = `(576, 1024)` — sealed west walkway SW cliff-rim 1-tile gap while keeping bridge `(18,63,1)` open.
   - Offline static min-cut audit tool: `tools/audit_map_leaks.py` (`--assets ../RePal_Assets/assets --out ...`) scans every scene individually with portal-aware blocking (`scene_change` and pure stair-walk proximity radii matching `explore.rs`), room-side entry seeds (avoiding decorative wall-outside events), per-connected-entry-component BFS, and per-void-component vertex min-cut (plus `wide` leak reporting) so multi-pocket maps cannot mask leaks, and renders annotated PNGs.
   - Patched centrally in `Game::apply_known_map_wall_patches()` (`crates/pal-core/src/game/mod.rs`) inside both `set_map_collision` and `set_map_collision_with_visuals`, applying identically across Desktop, Web, Headless, and Replays.
2. **Hidden cave entrance `ev#692` in `--obs fair` (`#42`)**:
   - `ev#692` (隐龙窟入口, `(400, 696)`, `sprite_id=0`, `trigger_mode=5`, `state=1`) runs `s_34ea`, which plays 11 lines of unconditional pre-entry banter (31 ops) before `0x0059` (`scene_change(44)`).
   - `is_exit_or_stair_event()` (`crates/pal-headless/src/text_mode/response/mod.rs`) previously stopped at 16 ops and broke on `op.text > 0`, hiding `ev#692` completely in `--obs fair`.
   - Updated to allow branch-free linear dialogue (up to 64 ops, aborting on any branch/jump/battle) before unconditional `0x0059` on initially-active touch triggers (`def.state > 0 && trigger_mode >= 4`), plus visible-landing check when the trigger tile itself is occluded inside a cave arch.
   - Full 11-chapter audit verified this surfaces exactly **4** genuine main-story exits (`S#18 ev#266`, `S#42 ev#692`, `S#100 ev#1895`, `S#145 ev#2475`) with **zero** secret-passage leaks.
- **Regression tests**: `text_mode_issue_41_42_wall_hole_patches_and_cave_exit`, `text_mode_issue_57_map_61_cliff_and_north_fence_patches`, and `text_mode_portal_aware_10_map_wall_hole_patches` in `crates/pal-headless/tests/text_mode_tests.rs`.

---

## 2. Authentic SDLPAL Animation & Screen Effects

| Mechanism | Commit | Authentic 1995 / SDLPAL Rule | Key Files |
|---|---|---|---|
| **3-frame NPC walk cycle (`#5`)** | `cb6dbc78` | SDLPAL `PAL_SceneDrawSprites` uses a **4-phase cycle** (`frame % 4`) mapped to 3 sprite frames: `0 → 0 (stand)`, `1 → 1 (left)`, `2 → 0 (stand)`, `3 → 2 (right)`. Blocked `npc_walk_dir` resets to standing frame `0`. | `crates/pal-core/src/game/world.rs`, `crates/pal-render/src/world.rs` |
| **Party & follower walk stride** | `053cf74f` | Matches SDLPAL `PAL_UpdatePartyGestures`: leader cycles `0 → 1 → 0 → 2`, while odd followers alternate feet (`0 → 2 → 0 → 1`) for natural staggered marching. | `crates/pal-core/src/game/world.rs` |
| **`0x0073` `VIDEO_FadeScreen` (`#6`)** | `cb6dbc78` | Authentic 12-step framebuffer cross-fade (`VIDEO_BackupScreen` snapshot blended into new frame over 12 steps), never an invented white flash. | `crates/pal-core/src/game/vm/opcodes_rpg.rs`, `crates/pal-render/src/lib.rs` |
| **Item quantity clamp** | `deb80b9a` | Matches SDLPAL `PAL_AddItemToInventory`: clamps inventory item counts at `99` instead of overflowing or exceeding DOS bounds. | `crates/pal-core/src/game/menu.rs`, `crates/pal-core/src/game/vm/opcodes_rpg.rs` |
| **Battle target & party status UI parity** | — | Aligns with SDLPAL `uibattle.c` & `uigame.c`: (1) `SelectEnemy*` flashes the selected enemy sprite (`target_blink`) instead of drawing a floating arrow; (2) `SelectAlly*` uses alternating `SPR_CURSOR_UP`/`SPR_CURSOR_YELLOW_UP` at `(x-8, y-67)`; (3) `PLAYERINFOBOX` tints poisoned portraits (`poison_level <= 3`) green, colors ATB bars for Haste/Slow (and zeroes on Sleep/Confused/Puppet), and draws `0..=3` status glyphs (`乱/定/眠/封`) at SDLPAL's in-box offsets instead of `y=155` pills; (4) single-target field magic & consumable items open bottom `PLAYERINFOBOX` + `SPR_CURSOR_UP` (`FieldMagicTarget` / `FieldItemTarget`) when `party.len() > 1`. | `crates/pal-render/src/world.rs`, `crates/pal-ui/src/draw/{mod,battle,menus}.rs`, `crates/pal-ui/src/state/{mod,keys,pointer}.rs`, `crates/pal-runtime/src/lib.rs` |
| **SDLPAL `poisons.yaml` round-end scripts & cure-level parity** | — | Loads `data/poisons.yaml` (`551..=564`, `PoisonDef` with `poison_level`, `color`, `script_player`, `script_enemy`); runs both hero `script_player` and enemy `script_enemy` at round end (`finish_round`, with `Caller::HeroPoison` / `Caller::EnemyPoison` supporting `pause_yield` multi-turn poisons like 三尸蛊毒 `s_9bd6`), and enforces `role_cure_poison_level` `poison_level <= max_lv` so curing normal poisons preserves 寿葫芦 (`563`/`564`, `poison_level: 99`). | `crates/pal-core/src/game/data.rs`, `crates/pal-core/src/game/battle/flow.rs`, `crates/pal-core/src/game/vm/{mod,exec,opcodes_rpg}.rs`, `crates/pal-runtime/src/disk.rs` |

---

## 3. Vision, Reachability & Input Improvements

| Feature / Fix | Commit | Summary | Key Files |
|---|---|---|---|
| **Unified VFS & Dir GOP occlusion threshold** | `7689fca9` | Unified `compute_gop_visual_flags` across loose-dir and `.rpk` VFS paths using `230 * tex_scale^2` opaque-pixel threshold (previously VFS used hardcoded `32 px`, falsely occluding partial door lintels/railings in pack mode). | `crates/pal-runtime/src/disk.rs` |
| **On-foot reachability (`~`) & lotus-pad hints (`#17`, `#25`)** | `d1b87f84` | Flood-fills from party over unblocked half-tiles while treating displacement touch-trigger zones as terminal, separating walkable `.` from unreachable water/void `~` on the Text Mode minimap, listing `reachable_hops` on unreachable `goto`, and adding `shot --small` (640×400). | `crates/pal-headless/src/text_mode/reach.rs`, `crates/pal-headless/src/text_mode/response/envelope.rs` |
| **8-way walking for touch D-pad & gamepad (`#27`)** | `18a03eaa`, `80fd51bf` | `held_step(4..=7)` alternates the two adjacent PAL diagonals using `x.div_euclid(16) & 1` parity (zero extra state, 100% replay-deterministic) and slides along walls when one diagonal is blocked. | `crates/pal-core/src/game/explore.rs`, `site/js/host/gamepad.js` |
| **Persistent LAN Agent token + native clipboard** | `a52b50c2`, `ff3e9bac` | Persists Desktop LAN auth token in `<user_dir>/agent_lan_token.txt` (`0600` on Unix) until explicitly rotated via bottom-bar `[Refresh]`, with `[Copy]` + auto-copy via native Linux `arboard` (X11/Wayland) and OS CLI fallbacks. | `crates/pal-desktop/src/session_io.rs`, `crates/pal-ui/src/draw/overlays.rs` |
| **Strict paused whitelist & `--listen` loop hardening (`#53`, `#54`)** | `7372f762` | When `rt.is_paused()` is true, `TextEngine::submit_from` strictly allows only `resume`, `save`, `replay-export`, and `think`, immediately rejecting all other commands with `error_code: "paused"` without spawning an `ActiveTask`; Desktop `app_sim` / `app_events` service channel commands through `poll_channel_while_paused`, continue `poll_pending_scene_load()`, and keep polling even when redraws are throttled. | `crates/pal-headless/src/text_mode/engine/submit_nav.rs`, `crates/pal-desktop/src/{main,app_sim,app_events}.rs` |
| **SDLPAL 10 Hz (`FRAME_TIME = 100 ms`) sprite, movement & monster AI parity** | — | Aligned overworld movement, script timing, and dungeon monster AI with 1995 DOS PAL1 / SDLPAL (`FRAME_TICKS = 5` at 50 Hz = `100 ms`): `MOVE_TICKS = 5`, `AUTO_TICKS = 5` + `auto_frame_num` odd/even frame gating for `0x0011`/`0x007C`, `wait_ticks`/`delay` at `100 ms`/frame, `party_walk_to*`/`ride_npc_to*` at `100 ms` with `iSpeed = 2/4/8`, foreground `Wait::WalkNpc` at `100 ms`/`200 ms`, `npc_walk_dir_0..3` (`0x000B..0x000E`) at `(±4, ±2)`, and `npc_chase_player` (`0x004C` `PAL_MonsterChasePlayer`) honoring `a[0]` (`0→8`), `a[1]` (`0→4`, `(±2*speed, ±speed)`), stay-in-place idle outside alert range, Exorcism Fragrance clockwise spin every 2 frames, wall snap + 4-way `(±4, ±2)` anti-snag nudge, and continuous `advance_frame(2)`. Bumped `pal-core` `ENGINE_VERSION` and `MIN_COMPAT_REPLAY_VERSION` (Desktop + Web) to `0.5.0`. | `crates/pal-core/src/{npc_ai,game/mod,game/replay_rec}.rs`, `crates/pal-core/src/game/vm/{mod,exec,opcodes_core}.rs`, `site/js/host/replay-theater.js` |
