//! Deterministic, host-agnostic game core.
//!
//! [`Game`] owns the authoritative [`World`] state, the assembled script [`Program`] and the
//! script VM. It advances only through [`Game::tick`] (one fixed logic step of [`TICK_MS`]) and
//! [`Game::reply`] (answers to [`HostCmd`]s such as "dialogue dismissed" or "scene assets
//! loaded"). It never reads clocks or platform randomness, so the same inputs always produce the
//! same state — this is what makes replays and native story tests possible.
//!
//! The host (browser JS, `pal-headless`, or a test) is responsible for loading assets, showing UI
//! and playing audio in response to drained [`HostCmd`]s.

pub mod battle;
pub mod data;
mod explore;
mod menu;
pub mod replay_rec;
mod save;
mod snapshot;
mod vm;
pub mod world;

use crate::isometric::{world_to_half_tile, CollisionGrid};
use crate::npc_ai::NpcWalkTracker;
use crate::script::{LabelId, Program};
use data::GameData;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU16, AtomicU64};
use world::{DialogueStyle, World};

pub use battle::{BattleCmd, BattleCtx, BattleEnemy};
pub use replay_rec::{
    ReplayAnchor, ReplayBundle, ReplayEntry, ReplayEvent, ReplayRecorder, ReplaySegment,
};
pub use vm::{FgKind, Wait};

/// Duration of one logic tick in milliseconds (50 Hz).
pub const TICK_MS: u32 = 20;
/// Authentic 1995 DOS PAL1 / SDLPAL overworld frame duration (`FRAME_TIME = 100 ms` = 10 Hz,
/// `game.h:27-28`), expressed in 50 Hz core ticks (`5 * 20 ms = 100 ms`).
pub const FRAME_TICKS: u32 = 5;
/// Player walking cadence: 1 half-tile step per SDLPAL `FRAME_TIME` (`100 ms` = 10 steps/sec).
pub const MOVE_TICKS: u32 = FRAME_TICKS;
/// Background NPC auto-script cadence (`PAL_GameUpdate`): once per SDLPAL `FRAME_TIME` (`100 ms`).
pub const AUTO_TICKS: u32 = FRAME_TICKS;

/// Convert a legacy millisecond delay into whole ticks (at least one).
pub const fn ms_to_ticks(ms: u32) -> u32 {
    let t = (ms + TICK_MS / 2) / TICK_MS;
    if t == 0 {
        1
    } else {
        t
    }
}

/// Requests from the core to the host. Drain them with [`Game::drain_cmds`] after every call.
#[derive(Clone, Debug, PartialEq)]
pub enum HostCmd {
    PlayMusic { track: i32, looped: bool },
    StopMusic,
    PlaySfx(i32),
    /// Show a dialogue box and reply [`HostReply::DialogueDone`] once dismissed.
    ShowDialogue { speaker: String, text: String, side: u8, portrait: i32 },
    HideDialogue,
    /// Ask a yes/no question and reply [`HostReply::Choice`].
    AskYesNo,
    /// Open a shop and reply [`HostReply::ModalDone`] when closed.
    OpenShop(i32),
    OpenPawnshop,
    /// A battle started / ended: switch the HUD into / out of battle mode.
    BattleStarted,
    BattleEnded,
    /// Ask the player for hero `hero`'s command; answer with [`Game::battle_command`].
    BattlePrompt { hero: usize },
    /// Show the victory screen and reply [`HostReply::ModalDone`] when dismissed.
    BattleVictory { exp: i32, cash: i32, level_ups: Vec<String> },
    /// Play an RNG cutscene and reply [`HostReply::Done`].
    PlayRng { id: i32, start: i32, end: i32, speed: i32 },
    Toast(String),
    /// Load the scene's collision map and sprite metadata, then reply [`HostReply::SceneLoaded`].
    LoadScene { scene_id: u16, map_id: u16 },
    /// Load a script chapter (via [`Game::load_chapter`]) and reply [`HostReply::Done`].
    LoadChapter(u32),
    ReturnToTitle,
    /// The party was defeated in a battle without a defeat branch.
    GameOver,
    SceneChanged(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BattleOutcome {
    Victory,
    Defeat,
    Flee,
    /// Terminated by script (`0x0089` with operand `0`, SDLPAL `kBattleResultTerminated`):
    /// exits battle immediately with no Victory rewards/recovery screen.
    Terminated,
}

/// Answers to blocking [`HostCmd`]s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostReply {
    DialogueDone,
    Choice(bool),
    ModalDone,
    SceneLoaded,
    Done,
}

/// Player input sampled for one tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TickInput {
    /// Held movement direction (`0=SW, 1=NW, 2=NE, 3=SE`; `4=W, 5=N, 6=E, 7=S` alternate the two
    /// adjacent diagonals, see `held_step`) or `-1`.
    pub held_dir: i8,
    /// Interact/confirm pressed this tick (Space/Enter in exploration).
    pub interact: bool,
    /// Clicked world position this tick (click-to-walk / click-to-talk).
    pub click: Option<(i32, i32)>,
    /// Press-and-move steering target (world position) while the pointer is held.
    pub steer: Option<(i32, i32)>,
}

impl TickInput {
    pub const IDLE: TickInput = TickInput { held_dir: -1, interact: false, click: None, steer: None };
}

/// Script-VM context flags shared by all foreground chains (legacy `ScriptVM` fields).
#[derive(Clone, Debug, Default)]
pub struct VmContext {
    pub dialogue: DialogueStyle,
    pub need_fade_in: bool,
    /// True when the current foreground `SceneEnter` ran a blocking `PAL_FadeIn` (600 ms), so
    /// `PAL_DelayUntil(dwTime)` returns immediately afterward instead of waiting `AUTO_TICKS`.
    pub ran_fade_in: bool,
    /// True when an `FgKind::Event` finished outside `game.tick()` (e.g. inside `fg_reply` on
    /// dialogue dismissal) so the next tick still runs the immediate `PAL_UpdateParty()` step.
    pub just_finished_event: bool,
    /// True when the active `FgKind::Event` was launched by `PAL_Search()` (`interact_in_front`),
    /// which appends `UTIL_Delay(50)` (`play.c:504`, 3 ticks on the 50 Hz clock) before returning
    /// to the 10 Hz `PAL_StartFrame()` loop.
    pub from_search: bool,
    /// True once exiting a blocking modal snaps SDLPAL's clock from its post-`PAL_FadeIn`
    /// `+10 ms` phase to an exact `100 ms` boundary, putting subsequent `PAL_FadeIn` steps on
    /// even `j` (`0, 2, ..., 60`) instead of odd `j` (`0, 1, 3, ..., 59`).
    pub fade_phase_snapped: bool,
    pub pending_scene_enter: bool,
    /// Deferred `(scene_id, map_id)` emitted when the foreground script finishes fading out,
    /// matching SDLPAL `script.c:1878` (`PAL_SetLoadFlags(kLoadScene)`).
    pub pending_load_scene: Option<(u16, u16)>,
    /// Set by `0x008A` (`battle_set_auto_next`, SDLPAL `gpGlobals->fAutoBattle`) before `battle_start`,
    /// consumed by `battle_begin()` and cleared when the battle ends or foreground aborts.
    pub pending_auto_battle: bool,
    pub current_target_role: usize,
    pub target_item_all: bool,
    pub pending_item_triggered_event: u16,
    pub item_script_failed: bool,
    pub using_item: bool,
    pub last_label: LabelId,
}

/// Optional VM execution coverage counter (Layer 4 testing; `None` in production for zero overhead).
#[derive(Clone, Debug, Default)]
pub struct ScriptCoverage {
    /// Count of executions per `(label_id, step_idx)`.
    pub steps: HashMap<(LabelId, u32), u64>,
    /// Count of executions per opcode (`u16`).
    pub opcodes: HashMap<u16, u64>,
    /// Number of times a frame hit its `max_ops` step guard.
    pub guard_trips: u64,
}

/// Interior-mutable projection cache so `Game::project_render_state(&self, &mut GameState)`
/// can perform scene-scoped incremental updates while keeping `&self` and `Send + Sync`.
#[derive(Default)]
pub(crate) struct ProjCache {
    pub(crate) last_gs_id: AtomicU64,
    pub(crate) world_gen: AtomicU64,
    pub(crate) scenes_gen: AtomicU64,
    pub(crate) scene_id: AtomicU16,
}

pub struct Game {
    pub data: GameData,
    pub prog: Program,
    pub world: World,
    base_grid: CollisionGrid,
    pub grid: CollisionGrid,
    /// Frame counts per MGO sprite id, reported by the host from `mgo_XXX.json`.
    pub sprite_frame_counts: HashMap<u16, i32>,
    /// Per-frame logical `(width, height)` per MGO sprite id from `mgo_XXX.json` (#234).
    pub sprite_frame_dims: HashMap<u16, Vec<(i32, i32)>>,
    /// Cached per-map GOP tile visual flags (black frame-0 void & opaque elevated tiles, #234).
    pub gop_visual_flags: HashMap<u16, crate::isometric::GopVisualFlags>,
    npc_walks: HashMap<u16, NpcWalkTracker>,
    fg: Option<vm::FgThread>,
    cmds: Vec<HostCmd>,
    pub vmc: VmContext,
    pub battle: Option<BattleCtx>,
    /// When true, skip RePal's surgical `MAP.MKF` wall-hole patches for exact 1995 DOS / SDLPAL parity.
    pub classic_strict: bool,
    pub tick_count: u64,
    pub in_title: bool,
    pub menu_open: bool,
    /// Set while the host is loading scene assets requested outside a foreground script.
    loading_scene: bool,
    move_cd: u32,
    auto_cd: u32,
    /// Monotonic 10 Hz overworld frame counter matching SDLPAL `gpGlobals->dwFrameNum`
    /// (used for odd/even frame gating on `0x0011` / `0x007C` NPC walks).
    pub(crate) auto_frame_num: u32,
    /// `auto_frame_num` on which `0x006E` (`party_walk_step`) last moved the party.
    pub party_walk_step_frame: Option<u32>,
    /// Per-character typewriter delay in ms (from YAML `typewriter_delay`) for the most recent `say`.
    pub last_say_typewriter_delay_ms: Option<u32>,
    /// Auto-wait duration (from YAML `auto_wait`) for the most recent `say`.
    pub last_say_auto_wait: Option<u32>,
    auto_walk: VecDeque<(i32, i32)>,
    pending_click_event: u16,
    suppressed: BTreeMap<u16, (i32, bool)>,
    just_changed_scene: bool,
    /// Deferred manual-save replay split waiting for the next clean idle overworld tick (#272).
    pending_manual_split: bool,
    /// Result of the most recent menu item use (`true` = used / consumed as applicable).
    pub last_item_result: Option<bool>,
    /// Heroes of the battle that just ended (for scripted-defeat revival).
    last_battle_heroes: Vec<usize>,
    /// Hidden pre-battle autosave snapshot (not accessible from the player's Save/Load menu).
    pre_battle_save: Option<serde_json::Value>,
    /// Unified engine-level deterministic input recorder (`RePal_CoreReplay_v2`).
    pub recorder: ReplayRecorder,
    /// Explicit session debug-mode gate (#235): when `false`, all `DebugAction` mutations are
    /// rejected / treated as no-ops (both live and during replay playback). When `true`, debug
    /// actions execute deterministically, record `ReplayEvent::Debug`, and render `DEBUG ENABLED`.
    pub debug_mode: bool,
    /// Deterministic god-mode flag (active only when `debug_mode == true`, #235).
    pub god_mode: bool,
    /// Ring buffer of the last foreground ops (`label[idx]:op`) for diagnostics.
    pub trace: VecDeque<String>,
    /// Optional VM execution coverage counter (enabled in tests only).
    pub coverage: Option<ScriptCoverage>,
    pub(crate) proj_cache: ProjCache,
}

impl Game {
    /// Create a core from fully loaded static tables. Scripts are added with [`Game::load_chapter`].
    pub fn new(data: GameData) -> Self {
        let mut prog = Program::new();
        let world = World::new_game(&data, &mut prog, crate::rng::GameRng::default().state);
        Self {
            data,
            prog,
            world,
            base_grid: CollisionGrid::empty(),
            grid: CollisionGrid::empty(),
            sprite_frame_counts: HashMap::new(),
            sprite_frame_dims: HashMap::new(),
            gop_visual_flags: HashMap::new(),
            npc_walks: HashMap::new(),
            fg: None,
            cmds: Vec::new(),
            vmc: VmContext::default(),
            battle: None,
            classic_strict: false,
            tick_count: 0,
            in_title: true,
            menu_open: false,
            loading_scene: false,
            move_cd: 0,
            auto_cd: 0,
            auto_frame_num: 0,
            party_walk_step_frame: None,
            last_say_typewriter_delay_ms: None,
            last_say_auto_wait: None,
            auto_walk: VecDeque::new(),
            pending_click_event: 0,
            suppressed: BTreeMap::new(),
            just_changed_scene: false,
            pending_manual_split: false,
            last_item_result: None,
            last_battle_heroes: Vec::new(),
            pre_battle_save: None,
            recorder: ReplayRecorder::default(),
            debug_mode: false,
            god_mode: false,
            trace: VecDeque::new(),
            coverage: None,
            proj_cache: ProjCache::default(),
        }
    }

    /// Assemble a chapter YAML document (as JSON) into the program.
    pub fn load_chapter(&mut self, ch: u32, doc: &serde_json::Value) -> Result<usize, String> {
        self.prog.load_chapter(ch, doc).map_err(|e| e.0)
    }

    pub fn drain_cmds(&mut self) -> Vec<HostCmd> {
        std::mem::take(&mut self.cmds)
    }

    pub(crate) fn emit(&mut self, cmd: HostCmd) {
        self.cmds.push(cmd);
    }

    pub fn is_busy(&self) -> bool {
        self.fg.is_some()
    }

    /// What the foreground script is currently waiting for, if anything.
    pub fn waiting_on(&self) -> Option<&Wait> {
        self.fg.as_ref().map(|t| &t.wait)
    }

    /// True while the foreground script is executing a fade-out timeline (`0x0050`/`0x0093`).
    pub fn is_fading_out(&self) -> bool {
        matches!(
            self.waiting_on(),
            Some(Wait::Timeline(q)) if q.iter().any(|t| matches!(t, vm::Tl::NeedFadeIn(true)))
        )
    }

    /// Ticks are no-ops while the host is loading assets or playing a cutscene.
    pub fn is_blocked_on_host(&self) -> bool {
        self.loading_scene || matches!(self.waiting_on(), Some(Wait::SceneAssets | Wait::Chapter(_) | Wait::Host))
    }

    pub fn is_loading_scene(&self) -> bool {
        self.loading_scene || matches!(self.waiting_on(), Some(Wait::SceneAssets))
    }

    pub fn is_auto_walking(&self) -> bool {
        !self.auto_walk.is_empty()
    }

    pub fn move_cooldown(&self) -> u32 {
        self.move_cd
    }

    // ---- Collision ------------------------------------------------------------------------

    /// Surgical 1-tile obstacle patches for verified 1995 DOS `MAP.MKF` diagonal wall gaps that
    /// leak thousands of exterior water/cliff/void tiles with zero events on the leaked side (#41, #42).
    fn apply_known_map_wall_patches(map_id: u16, grid: &mut CollisionGrid) {
        match map_id {
            // Scene #42 (隐龙窟·外山林): SW rock wall gap at (560, 1448) leaking 14,500+ water/cliff tiles (#42).
            39 => grid.set_blocked(17, 90, 1, true),
            // Scene #48 (白河村外·林间小道): seal Gap 1 (clearing north 560..656, 1672..1704),
            // Gap 2 (SE corner & branch 944,1592..1608 & 848..864,1528..1544),
            // Gap 3 (west branch bottleneck 576..592, 1416..1424) (#47, #48), and
            // east plank-bridge end void gap at (2016, 1392) (#49).
            45 => {
                for (tx, ty, h) in [
                    // Gap 1
                    (17, 104, 1), // (560, 1672)
                    (18, 104, 1), // (592, 1672)
                    (19, 105, 0), // (608, 1680)
                    (19, 105, 1), // (624, 1688)
                    (20, 106, 0), // (640, 1696)
                    (20, 106, 1), // (656, 1704)
                    // Gap 2
                    (29, 100, 1), // (944, 1608)
                    (29, 99, 1),  // (944, 1592)
                    (26, 95, 1),  // (848, 1528)
                    (26, 96, 1),  // (848, 1544)
                    (27, 96, 0),  // (864, 1536)
                    // Gap 3
                    (18, 88, 1),  // (592, 1416)
                    (18, 89, 0),  // (576, 1424)
                    // East bridge-end void leak (#49)
                    (63, 87, 0),  // (2016, 1392)
                ] {
                    grid.set_blocked(tx, ty, h, true);
                }
            }
            // Scene #54 (白河村东·岔路口): SW exit road far-west cap behind e926 (x=32..64)
            // preventing north-edge bypass of e926 into exterior forest/void.
            59 => {
                for (tx, ty, h) in [
                    (1, 83, 1),
                    (1, 84, 0),
                    (1, 84, 1),
                    (2, 85, 0),
                    (1, 85, 1),
                    (2, 86, 0),
                ] {
                    grid.set_blocked(tx, ty, h, true);
                }
            }
            // Scene #55 (鬼阴山·入口山道): cliff/bush corner gaps at (1504, 1536..1552) and east border (2016, 1392) (#49).
            60 => {
                for (tx, ty, h) in [(47, 96, 0), (47, 97, 0), (63, 87, 0)] {
                    grid.set_blocked(tx, ty, h, true);
                }
            }
            // Scene #68 (鬼阴山·外山路): SW cliff rim 1-tile hole at (336, 1400) leaking 14,015 cliff/edge/void tiles (#57),
            // and northern fenced-road NE open end (28,17,1)..(32,21,0) leaking the north pocket into exterior forest/void.
            61 => {
                for (tx, ty, h) in [
                    // Gap 1: SW cliff rim 1-tile hole (#57)
                    (10, 87, 1), // (336, 1400)
                    // Gap 2: Northern fenced road NE cap between (28,17,0) and (32,21,1)
                    (28, 17, 1),
                    (29, 18, 0),
                    (29, 18, 1),
                    (30, 19, 0),
                    (30, 19, 1),
                    (31, 20, 0),
                    (31, 20, 1),
                    (32, 21, 0),
                ] {
                    grid.set_blocked(tx, ty, h, true);
                }
            }
            // Scene #46 (隐龙窟·中层大厅):
            // - (47, 95, 1) = (1504, 1520): ev#764 corridor wall gap leaking 14,051 void tiles (#45).
            // - (42, 48, 1) = (1360, 776): NW void tile adjacent to blocked spawn wall (43, 49, 0) (#77).
            70 => {
                grid.set_blocked(47, 95, 1, true);
                grid.set_blocked(42, 48, 1, true);
            }
            // Scene #85 (扬州·城墙西段): s_43f6 lands on blocked boundary wall (28, 22, 0) = (896, 352);
            // block NW void neighbor (27, 21, 1) = (880, 344) so stepping NW cannot fall into the
            // 9,957-tile exterior void instead of stepping SE onto the inn balcony (912, 360) (#77).
            92 => grid.set_blocked(27, 21, 1, true),
            // Scene #116 (尚书府·后院外廊): NW bridge stone-railing 1-tile gap at (41, 113, 1) = (1328, 1816)
            // leaking 15,783 exterior lotus-pond and roof tiles (#97).
            107 => grid.set_blocked(41, 113, 1, true),
            // Scene #129 (京城·澡堂): SE counter-back floor edge missing wall boundary (#49).
            116 => {
                for (tx, ty, h) in [(35, 40, 0), (35, 41, 0), (35, 42, 0), (34, 40, 0)] {
                    grid.set_blocked(tx, ty, h, true);
                }
            }
            // Scene #14 (仙灵岛·灵池): NW shoreline gap at (784, 184) leaking 4,697 water tiles (#41),
            // and SE inner-pond stone-ring gap at (1056, 688) leaking 68 pond tiles (#44).
            119 => {
                grid.set_blocked(24, 11, 1, true);
                grid.set_blocked(33, 43, 0, true);
            }
            // Scene #57 (玉佛寺·遗址林间空地): SE border 2-tile void gap at (1888, 2016..2032) (#49).
            125 => {
                grid.set_blocked(59, 126, 0, true);
                grid.set_blocked(59, 127, 0, true);
            }
            // Scene #150/#161 (锁妖塔外·铁链桥一): NE snow-cliff edge leaking onto cloud void at (1184, 544..576) (#49),
            // 2nd snow-cliff 1-tile chasm gap at (36, 66, 0) = (1152, 1056), the 1-tile floating cloud-strip
            // mouth between the two east chains at (40, 62, 0) = (1280, 992) leading to the cliff foot (1472, 896) (#99),
            // and the 3-tile SW cliff-drop rim under the central short chain at (27, 73, 0), (26, 72, 1), (26, 72, 0)
            // sealing 457 leaked central cloud-basin tiles (including (592, 1384) and (432, 1320)) while keeping
            // the iron chain, NW snow terrace, and all 11 events (including exit ev#2792) walkable (#137).
            // Note: (21, 53, 1) = (688, 856), (28, 73, 0) = (896, 1168), and both east chains remain open.
            137 => {
                for (tx, ty, h) in [
                    (37, 34, 0),
                    (37, 35, 0),
                    (37, 36, 0),
                    (36, 66, 0),
                    (40, 62, 0),
                    (27, 73, 0),
                    (26, 72, 1),
                    (26, 72, 0),
                ] {
                    grid.set_blocked(tx, ty, h, true);
                }
            }
            // Scene #162 (锁妖塔外·铁链桥二): main iron chain SW-side 1-tile cloud gap at (33, 32, 0) = (1056, 512).
            // Chain tile (33, 31, 1) remains open.
            138 => grid.set_blocked(33, 32, 0, true),
            // Scene #148 (锁妖塔·五层 坛中妖怪): SE outer stone wall base 1-tile gap at (43, 48, 1) = (1392, 776)
            // leaking 11,641 exterior blood-sea tiles.
            146 => grid.set_blocked(43, 48, 1, true),
            // Scene #168 (锁妖塔·八层): central temple courtyard SE cliff-edge 1-tile gap at (40, 48, 0) = (1280, 768).
            // Chain tile (29, 54, 1) remains open.
            148 => grid.set_blocked(40, 48, 0, true),
            // Scene #175/#183 (桃源村): 3 peach-forest border 1-tile gaps at (720,1256), (896,1024), (1408,1696).
            158 => {
                for (tx, ty, h) in [(22, 78, 1), (28, 64, 0), (44, 106, 0)] {
                    grid.set_blocked(tx, ty, h, true);
                }
            }
            // Scene #209/#270 (大理城·当铺与装备铺): armor-shop back wall (928,1232) & pawnshop jar-side wall base (944,840).
            169 => {
                grid.set_blocked(29, 77, 0, true);
                grid.set_blocked(29, 52, 1, true);
            }
            // Scene #205/#267 (大理城·白苗族长殿外): wooden staircase left (5 tiles) and right (3 tiles) handrail gaps
            // leaking 15,337 exterior grass/under-balcony tiles while keeping the 2-tile stairs & top portal open.
            170 => {
                for (tx, ty, h) in [
                    (26, 78, 0),
                    (26, 77, 1),
                    (27, 77, 0),
                    (27, 76, 1),
                    (28, 76, 0),
                    (29, 77, 1),
                    (30, 77, 0),
                    (30, 76, 1),
                ] {
                    grid.set_blocked(tx, ty, h, true);
                }
            }
            // Scene #228/#234 (十年前·王宫内殿): locked prison cell iron-bar door 1-tile gap at (31, 60, 1) = (1008, 968).
            184 => grid.set_blocked(31, 60, 1, true),
            // Scene #231 (十年前·地下水道深处): east dead-end cliff-wall 3-tile gap at (1712,1208), (1728,1216), (1760,1248).
            // Corridor tile (53, 76, 0) remains open.
            188 => {
                for (tx, ty, h) in [(53, 75, 1), (54, 76, 0), (55, 78, 0)] {
                    grid.set_blocked(tx, ty, h, true);
                }
            }
            // Scene #292 (南诏王宫·海底通道二): SE cliff-wall 1-tile gap at (53, 88, 0) = (1696, 1408).
            // Floor tile (52, 88, 1) remains open.
            191 => grid.set_blocked(53, 88, 0, true),
            // Scene #235 (十年前·南诏水患城街): NW raised wall & roof-edge 1-tile void leaks (#49).
            193 => {
                grid.set_blocked(0, 49, 1, true);
                grid.set_blocked(5, 78, 0, true);
            }
            // Scene #253 (十年前·盛渔村王小虎家): NW interior wall 2-tile gap at (544..576, 368) (#49).
            199 => {
                grid.set_blocked(17, 23, 0, true);
                grid.set_blocked(18, 23, 0, true);
            }
            // Scene #214 (大理城外·郊野山路): cliff wall gap at (672, 624) leaking 2,212 exterior void tiles.
            212 => grid.set_blocked(21, 39, 0, true),
            // Scene #274: NW void tile (43, 107, 1) adjacent to blocked spawn wall (44, 108, 0) (#77).
            163 => grid.set_blocked(43, 107, 1, true),
            // Scene #219 (试炼窟·四层): west walkway SW cliff-rim 1-tile gap at (18, 64, 0) = (576, 1024).
            // Bridge tile (18, 63, 1) remains open.
            217 => grid.set_blocked(18, 64, 0, true),
            // Scene #221: NW void tile (6, 98, 1) adjacent to blocked spawn wall (7, 99, 0) (#77).
            219 => grid.set_blocked(6, 98, 1, true),
            _ => {}
        }
    }

    /// Install the 64 KiB `MAP.MKF` tile buffer of the current scene's map.
    pub fn set_map_collision(&mut self, raw_map: &[u8]) -> bool {
        let map_id = self.world.current_scene().map(|s| s.map_id).unwrap_or(0);
        match CollisionGrid::from_raw_map64k(raw_map) {
            Some(mut g) => {
                if !self.classic_strict {
                    Self::apply_known_map_wall_patches(map_id, &mut g);
                }
                self.base_grid = g.clone();
                self.grid = g;
                true
            }
            None => false,
        }
    }

    /// Install the 64 KiB `MAP.MKF` tile buffer along with per-map GOP visual flags
    /// (black exterior void tiles & genuinely opaque elevated roofs, #234).
    pub fn set_map_collision_with_visuals(
        &mut self,
        raw_map: &[u8],
        frame0_is_void: bool,
        opaque_frames: &[bool],
    ) -> bool {
        let map_id = self.world.current_scene().map(|s| s.map_id).unwrap_or(0);
        match CollisionGrid::from_raw_map64k_with_visuals(raw_map, frame0_is_void, opaque_frames) {
            Some(mut g) => {
                if !self.classic_strict {
                    Self::apply_known_map_wall_patches(map_id, &mut g);
                }
                self.base_grid = g.clone();
                self.grid = g;
                true
            }
            None => false,
        }
    }

    /// Read-only access to the map-tile-only collision & occluder grid (without solid events, #234).
    pub fn base_grid(&self) -> &CollisionGrid {
        &self.base_grid
    }

    /// Returns `true` if `ev`'s auto script block contains `0x0083 branch_if_event_not_in_zone`
    /// targeting `target` (broadened across the full auto block, not just the current IP, #200).
    fn is_zone_sensor_for(&self, ev: &world::Event, target: u16) -> bool {
        if ev.auto.is_none() {
            return false;
        }
        self.prog
            .block(ev.auto.label)
            .is_some_and(|blk| blk.iter().any(|ins| ins.op == 0x0083 && ins.a[0] == target as i32))
    }

    /// Rebuild `grid` = map tiles + solid scene events (legacy `syncSceneObstacles`).
    pub(crate) fn sync_obstacles(&mut self, exclude: u16) {
        self.grid.blocked.copy_from_slice(&self.base_grid.blocked);
        for id in self.world.scene_event_range(self.world.scene_id) {
            if id == exclude {
                continue;
            }
            if let Some(ev) = self.world.event(id) {
                if ev.state >= 2 && ev.vanish_time <= 0 {
                    if exclude > 0 && self.is_zone_sensor_for(ev, exclude) {
                        continue;
                    }
                    let (x, y, h) = world_to_half_tile(ev.x, ev.y);
                    self.grid.set_blocked(x, y, h, true);
                }
            }
        }
    }

    /// Run one background auto-script pass immediately (tests and scripted tools).
    pub fn run_auto_tick(&mut self) {
        self.tick_auto_scripts();
    }

    /// Evaluate proximity triggers immediately at the leader's current tile (tests and scripted tools).
    pub fn check_proximity_triggers_now(&mut self) {
        self.check_proximity_triggers();
    }

    /// Public wrapper of the obstacle rebuild (map tiles + solid events) for hosts and tests.
    pub fn sync_scene_obstacles(&mut self) {
        self.sync_obstacles(0);
    }

    /// Obstacle rebuild that leaves out event `exclude` (e.g. to test where that NPC stands).
    pub fn sync_scene_obstacles_excluding(&mut self, exclude: u16) {
        self.sync_obstacles(exclude);
    }

    pub fn set_sprite_frame_count(&mut self, sprite_id: u16, frames: i32) {
        self.sprite_frame_counts.insert(sprite_id, frames);
    }

    /// Record per-frame logical `(w, h)` from `mgo_XXX.json` (also updates `sprite_frame_counts`, #234).
    pub fn set_sprite_frame_dims(&mut self, sprite_id: u16, dims: Vec<(i32, i32)>) {
        if !dims.is_empty() {
            self.sprite_frame_counts.insert(sprite_id, dims.len() as i32);
            self.sprite_frame_dims.insert(sprite_id, dims);
        }
    }

    /// Fill `sprite_frames_auto` for current-scene events from known atlas metadata.
    pub(crate) fn sync_sprite_frames_auto(&mut self) {
        for id in self.world.current_event_ids() {
            let counts = &self.sprite_frame_counts;
            if let Some(ev) = self.world.event_mut(id) {
                if ev.sprite_id > 0 {
                    if let Some(&total) = counts.get(&ev.sprite_id) {
                        if total > 0 {
                            ev.sprite_frames_auto = if ev.sprite_frames > 0 { ev.sprite_frames } else { total };
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn clear_walk_state(&mut self, ev_id: u16) {
        self.npc_walks.remove(&ev_id);
    }

    // ---- Lifecycle ------------------------------------------------------------------------

    /// Human-readable scene label for replay chapters/segments.
    pub fn scene_label(&self, scene_id: u16) -> String {
        let name = self
            .data
            .scenes
            .get(&scene_id)
            .map(|s| s.name.as_str())
            .unwrap_or("");
        if name.is_empty() {
            format!("Scene #{scene_id}")
        } else {
            name.to_string()
        }
    }

    /// Start a new game with an explicit RNG seed and run scene 1's enter script.
    pub fn start_new_game(&mut self, seed: u32) {
        self.abort_foreground();
        let prev_tick = self.tick_count;
        let prev_lang = self.world.lang;
        self.debug_mode = false;
        self.god_mode = false;
        self.world = World::new_game(&self.data, &mut self.prog, seed);
        self.world.set_lang(prev_lang);
        // SDLPAL `PAL_UpdateEquipments`: `roles.yaml` stores base stats; add equipped gear on top (#271).
        self.recompute_all_equip_effects();
        self.reset_runtime();
        let label = self.scene_label(1);
        self.recorder.reset_with_anchor(
            prev_tick,
            1,
            label,
            replay_rec::ReplayAnchor::NewGame { seed },
        );
        self.recorder.seg_start_abs_tick = 0;
        self.enter_scene(1, true);
    }

    /// Export the current segmented deterministic replay (`RePal_CoreReplay_v3`).
    pub fn export_replay_bundle(&self) -> replay_rec::ReplayBundle {
        self.recorder.export_bundle(self.tick_count)
    }

    /// Export the current deterministic replay as JSON (for Web WASM / legacy consumers).
    pub fn export_replay_json(&self) -> serde_json::Value {
        self.recorder.export_json(self.tick_count)
    }

    /// Manually archive the previous recording (if any) and start a fresh recording anchored here.
    /// Preserves `debug_mode`/`tainted_by_debug` if this session was already debug-tainted so
    /// restarting a recording cannot launder a cheated state into an untainted replay (#241).
    pub fn restart_recording_here(&mut self) -> Option<replay_rec::ReplayBundle> {
        let was_debug = self.debug_mode;
        let was_tainted = self.debug_mode || self.recorder.tainted_by_debug;
        let sid = self.world.scene_id;
        let label = self.scene_label(sid);
        let snap = self.save_json(&label, "anchor");
        self.pending_manual_split = false;
        self.recorder.reset_with_anchor(
            self.tick_count,
            sid,
            label,
            replay_rec::ReplayAnchor::SaveJson(snap),
        );
        self.recorder.debug_mode = was_debug;
        self.recorder.tainted_by_debug = was_tainted;
        self.recorder.finished_archive.take()
    }

    /// Transition cleanly from replay playback into live Take Over gameplay (#241):
    /// disables active `debug_mode`/`god_mode` so replay cheats don't leak into live play,
    /// re-enables recording anchored here, and retains `tainted_by_debug` if the replay was tainted.
    pub fn take_over_from_replay(&mut self, was_tainted: bool) {
        self.debug_mode = false;
        self.god_mode = false;
        self.recorder.enabled = true;
        self.recorder.debug_mode = false;
        self.recorder.tainted_by_debug = was_tainted;
        let _ = self.restart_recording_here();
        if was_tainted {
            self.recorder.tainted_by_debug = true;
        }
    }

    /// Re-anchor segment 0 at the current world state after a CLI launch option like `--scene`
    /// without tainting the session with `debug_mode` (#252).
    pub fn reanchor_segment_zero(&mut self) {
        let was_debug = self.debug_mode;
        let was_tainted = self.recorder.tainted_by_debug;
        let sid = self.world.scene_id;
        let label = self.scene_label(sid);
        let snap = self.save_json(&label, "scene_anchor");
        self.pending_manual_split = false;
        self.recorder.segments.clear();
        self.recorder.seg_start_abs_tick = self.tick_count;
        self.recorder.cumulative_ticks = 0;
        self.recorder.total_events = 0;
        self.recorder.last_held_dir = -1;
        self.recorder.last_steer = None;
        self.recorder.pending_split_hint = false;
        self.recorder.debug_mode = was_debug;
        self.recorder.tainted_by_debug = was_tainted;
        self.recorder.segments.push(replay_rec::ReplaySegment {
            index: 0,
            start_tick: 0,
            duration_ticks: 0,
            scene_id: sid,
            label,
            anchor: replay_rec::ReplayAnchor::SaveJson(snap),
            events: Vec::new(),
            annotations: Vec::new(),
            thumb_png: None,
        });
    }

    /// Record a purely cosmetic AI thought/commentary subtitle into the active replay segment's
    /// separate `annotations` track. Does not affect RNG, game state, `total_events`, or `tainted_by_debug`.
    pub fn record_ai_thought(&mut self, text: String) -> replay_rec::AnnotationRecordResult {
        self.recorder.push_annotation(self.tick_count, text)
    }

    /// Take any finished recording waiting to be auto-archived by the host (`RePal/replays/`).
    pub fn take_archived_replay(&mut self) -> Option<replay_rec::ReplayBundle> {
        self.recorder.finished_archive.take()
    }

    /// Finalize and clear the active recording on session end (Return to Title / Game Over) so
    /// leaving gameplay archives immediately without double-writing on the next New Game / Load.
    pub fn finish_recording(&mut self) -> Option<replay_rec::ReplayBundle> {
        let mut out = self.recorder.finished_archive.take();
        if self.recorder.is_active()
            && !self.recorder.segments.is_empty()
            && self.recorder.total_events >= replay_rec::MIN_EVENTS_FOR_ARCHIVE
        {
            out = Some(self.recorder.export_bundle(self.tick_count));
        }
        self.recorder.clear_active_segments();
        out
    }

    /// Hint to the recorder that a scene transition or battle occurred.
    pub(crate) fn record_auto_checkpoint(&mut self, _reason: &str, _force: bool) {
        if self.recorder.is_active() && !self.in_title {
            self.recorder.pending_split_hint = true;
        }
    }

    /// Returns `true` when the overworld is completely at rest so a `save_json` replay segment
    /// anchor captures 100% of live continuation state with zero unsaved transient drift (#272).
    pub(crate) fn can_split_segment_cleanly(&self, input: &TickInput) -> bool {
        self.recorder.is_active()
            && !self.in_title
            && !self.menu_open
            && self.fg.is_none()
            && self.battle.is_none()
            && !self.loading_scene
            && self.auto_walk.is_empty()
            && self.pending_click_event == 0
            && self.move_cd == 0
            && self.suppressed.is_empty()
            && !self.just_changed_scene
            && input.held_dir < 0
            && input.steer.is_none()
    }

    fn perform_segment_split(&mut self, note: &str) {
        self.pending_manual_split = false;
        self.auto_cd = 0;
        self.auto_frame_num = 0;
        self.party_walk_step_frame = None;
        self.vmc.just_finished_event = false;
        self.vmc.from_search = false;
        self.npc_walks.clear();
        let sid = self.world.scene_id;
        let label = self.scene_label(sid);
        let snap = self.save_json(&label, note);
        self.recorder
            .split_segment(self.tick_count, sid, label, snap);
    }

    /// Manually split a new replay segment (called when the player performs a manual Save).
    /// If transient movement/suppression state is active, defers the split until the next
    /// tick satisfying [`Game::can_split_segment_cleanly`] so playback never diverges (#272).
    pub fn split_segment_on_manual_save(&mut self) {
        if !self.recorder.is_active() || self.in_title || self.fg.is_some() || self.battle.is_some()
        {
            return;
        }
        if self.recorder.seg_rel_tick(self.tick_count) == 0 {
            return;
        }
        if self.can_split_segment_cleanly(&TickInput::IDLE)
            && self.recorder.last_held_dir < 0
            && self.recorder.last_steer.is_none()
        {
            self.perform_segment_split("manual_save_segment");
        } else {
            self.pending_manual_split = true;
        }
    }

    /// Enable or disable explicit session `debug_mode` (#235).
    /// Once enabled during a recording session, `recorder.debug_mode` and `recorder.tainted_by_debug`
    /// remain set so exported `.repal` archives faithfully carry the flag and watermark.
    pub fn set_debug_mode(&mut self, enabled: bool) {
        self.debug_mode = enabled;
        if enabled {
            self.recorder.debug_mode = true;
            self.recorder.tainted_by_debug = true;
        } else {
            self.god_mode = false;
        }
    }

    /// Validate a [`replay_rec::DebugAction`] without mutating state or interning labels (#246).
    pub fn validate_debug_action(&self, action: &replay_rec::DebugAction) -> Result<(), String> {
        use replay_rec::DebugAction;
        match action {
            DebugAction::Tp { scene_id, .. } => {
                if !self.data.scenes.contains_key(scene_id) {
                    return Err(format!("scene #{scene_id} not found"));
                }
            }
            DebugAction::EventState { event_id, .. } => {
                if self.world.event(*event_id).is_none() {
                    return Err(format!("event #{event_id} not found"));
                }
            }
            DebugAction::Battle(gid) => {
                if self.is_busy() {
                    return Err("cannot start battle right now (foreground busy)".to_string());
                }
                if !self.data.teams.contains_key(gid) {
                    return Err(format!("enemy group #{gid} not found"));
                }
            }
            DebugAction::Script(lbl) => {
                if self.is_busy() {
                    return Err(format!("cannot run script '{lbl}' (foreground busy)"));
                }
                let exists = self
                    .prog
                    .label_id(lbl)
                    .is_some_and(|id| self.prog.block(id).is_some());
                if !exists {
                    return Err(format!("script label '{lbl}' not found"));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Execute a deterministic [`replay_rec::DebugAction`] gated by `self.debug_mode` (#235).
    /// Returns `Err` without mutating world state when `self.debug_mode == false`.
    pub fn apply_debug_action(&mut self, action: &replay_rec::DebugAction) -> Result<String, String> {
        use replay_rec::DebugAction;
        if !self.debug_mode {
            return Err("debug_mode is disabled".to_string());
        }
        // Validate fallible actions BEFORE recording so rejected debug ops never pollute the log (#246).
        self.validate_debug_action(action)?;

        self.recorder.debug_mode = true;
        self.recorder.tainted_by_debug = true;
        self.recorder
            .push(self.tick_count, ReplayEvent::Debug(action.clone()));

        match action {
            DebugAction::Tp { scene_id, coords } => {
                self.in_title = false;
                self.abort_foreground();
                if let Some(prev) = self.battle.as_ref().map(|b| b.prev_screen_wave) {
                    self.world.screen_wave = prev;
                }
                self.battle = None;
                self.enter_scene(*scene_id, false);
                if let Some((x, y)) = *coords {
                    self.world.set_party_world_pos(x, y);
                }
                if self.god_mode {
                    for r in &mut self.world.roles {
                        r.hp = r.max_hp.max(1);
                        r.mp = r.max_mp.max(1);
                        r.poisons.clear();
                    }
                }
                Ok(format!("[/tp] scene #{scene_id}"))
            }
            DebugAction::Heal => {
                for r in &mut self.world.roles {
                    r.hp = r.max_hp.max(1);
                    r.mp = r.max_mp.max(1);
                    r.poisons.clear();
                }
                Ok("[/heal] party restored".to_string())
            }
            DebugAction::God(on) => {
                self.god_mode = *on;
                if *on {
                    for r in &mut self.world.roles {
                        r.hp = r.max_hp.max(1);
                        r.mp = r.max_mp.max(1);
                        r.poisons.clear();
                    }
                }
                Ok(format!("[/god] {}", if *on { "ON" } else { "OFF" }))
            }
            DebugAction::Cash(n) => {
                let sum = (self.world.cash as i64).saturating_add(*n as i64);
                self.world.cash = sum.clamp(0, u32::MAX as i64) as u32;
                Ok(format!("[/cash] {n:+}"))
            }
            DebugAction::Item { item_id, qty } => {
                let cur = self.world.inventory.get(item_id).copied().unwrap_or(0);
                let next = cur.saturating_add(*qty).clamp(0, 99);
                if next == 0 {
                    self.world.inventory.remove(item_id);
                } else {
                    self.world.inventory.insert(*item_id, next);
                }
                Ok(format!("[/item] #{item_id} {qty:+}"))
            }
            DebugAction::EventState { event_id, state } => {
                if let Some(ev) = self.world.event_mut(*event_id) {
                    ev.state = *state;
                }
                self.sync_obstacles(0);
                Ok(format!("[/event] #{event_id}.state = {state}"))
            }
            DebugAction::Battle(gid) => {
                if !self.start_test_battle(*gid as i32) {
                    return Err("cannot start battle right now (foreground busy)".to_string());
                }
                Ok(format!("[/battle] group #{gid}"))
            }
            DebugAction::Script(lbl) => {
                if !self.run_script(lbl, 0) {
                    return Err(format!("cannot run script '{lbl}' (busy or missing)"));
                }
                Ok(format!("[/script] ran {lbl}"))
            }
        }
    }

    /// Reset per-session runtime state (tick clock, movement cadence, walk queues). Called on new
    /// game and on load so recorded inputs replay against the same logical timeline.
    pub(crate) fn reset_runtime(&mut self) {
        self.in_title = false;
        self.tick_count = 0;
        self.move_cd = 0;
        self.auto_cd = 0;
        self.auto_frame_num = 0;
        self.party_walk_step_frame = None;
        self.auto_walk.clear();
        self.pending_click_event = 0;
        self.suppressed.clear();
        self.npc_walks.clear();
        self.pending_manual_split = false;
        if let Some(prev) = self.battle.as_ref().map(|b| b.prev_screen_wave) {
            self.world.screen_wave = prev;
        }
        self.battle = None;
    }

    /// Drop any running foreground script (legacy `abortActiveScript`).
    pub fn abort_foreground(&mut self) {
        self.fg = None;
        self.vmc.pending_scene_enter = false;
        self.vmc.pending_load_scene = None;
        self.vmc.pending_auto_battle = false;
        self.vmc.pending_item_triggered_event = 0;
        self.vmc.using_item = false;
        self.vmc.item_script_failed = false;
        self.vmc.need_fade_in = false;
        self.vmc.ran_fade_in = false;
        self.vmc.just_finished_event = false;
        self.vmc.from_search = false;
    }

    /// Switch to `scene_id`, ask the host for its assets and optionally run its enter script.
    pub fn enter_scene(&mut self, scene_id: u16, run_enter_script: bool) {
        if scene_id != self.world.scene_id {
            self.world.party_layer = 0;
        }
        self.world.scene_id = scene_id;
        if self.world.chase_alert_range == 0 {
            self.world.chase_alert_range = 3;
        }
        self.world.view.active_fbp = -1;
        self.world.view.cam_override = None;
        for id in self.world.current_event_ids() {
            self.clear_walk_state(id);
        }
        self.suppressed.clear();
        self.just_changed_scene = true;
        self.record_auto_checkpoint("scene", false);
        let map_id = self.world.current_scene().map(|s| s.map_id).unwrap_or(0);
        self.emit(HostCmd::LoadScene { scene_id, map_id });
        self.emit(HostCmd::SceneChanged(scene_id));
        if run_enter_script {
            self.start_foreground(FgKind::SceneEnter(scene_id));
            if let Some(t) = &mut self.fg {
                t.wait = Wait::SceneAssets;
            }
        } else {
            self.loading_scene = true;
        }
    }

    /// Answer a blocking host command.
    pub fn reply(&mut self, r: HostReply) {
        if r == HostReply::SceneLoaded && self.loading_scene {
            self.loading_scene = false;
            self.after_scene_loaded();
            if self.fg.is_none() && std::mem::take(&mut self.vmc.pending_scene_enter) {
                let sid = self.world.scene_id;
                self.start_foreground(FgKind::SceneEnter(sid));
                self.run_foreground_tick();
            }
            if self.fg.is_none() {
                self.vmc.from_search = false;
            }
            return;
        }
        match r {
            HostReply::DialogueDone => self.recorder.push(self.tick_count, ReplayEvent::DialogueDone),
            HostReply::Choice(yes) => self.recorder.push(self.tick_count, ReplayEvent::Choice(yes)),
            HostReply::ModalDone => self.recorder.push(self.tick_count, ReplayEvent::ModalDone),
            _ => {}
        }
        self.fg_reply(r);
    }

    pub(crate) fn after_scene_loaded(&mut self) {
        self.sync_sprite_frames_auto();
        self.sync_obstacles(0);
    }

    /// Advance the game by one fixed logic tick.
    pub fn tick(&mut self, input: &TickInput) {
        // Waiting on asset loads or real-time host playback does not consume logic time, so
        // replays stay frame-exact regardless of network speed.
        if self.is_blocked_on_host() {
            return;
        }
        // Clean idle-overworld segment split (shared by automatic gaps and deferred manual saves, #272).
        if self.can_split_segment_cleanly(input) {
            let seg_ticks = self.recorder.seg_rel_tick(self.tick_count);
            let manual = self.pending_manual_split && seg_ticks > 0;
            if manual || seg_ticks >= replay_rec::SEGMENT_MIN_GAP_TICKS {
                self.perform_segment_split(if manual { "manual_save_segment" } else { "segment" });
            }
        }
        self.recorder.record_tick_input(
            self.tick_count,
            input.held_dir,
            input.interact,
            input.click,
            input.steer,
        );
        self.tick_count += 1;
        if self.debug_mode && self.god_mode {
            for r in &mut self.world.roles {
                r.hp = r.max_hp.max(1);
                r.mp = r.max_mp.max(1);
                r.poisons.clear();
            }
        }
        if self.world.view.shake_ticks > 0 {
            self.world.view.shake_ticks -= 1;
        }
        let was_event_reply = std::mem::take(&mut self.vmc.just_finished_event);
        if self.fg.is_some() {
            let was_event = matches!(self.fg.as_ref().map(|t| &t.kind), Some(FgKind::Event(_)));
            let was_fade_in = self.vmc.ran_fade_in;
            self.run_foreground_tick();
            self.vmc.just_finished_event = false;
            if was_fade_in && self.fg.is_none() && !self.in_title && !self.menu_open {
                // SDLPAL `game.c:75-85` + `scene.c:509-514`: `PAL_FadeIn` blocked ~600 ms
                // inside `PAL_MakeScene()`, so `dwTime` is already past and the next
                // `PAL_StartFrame()` runs immediately upon exit (no extra 100 ms delay).
                self.auto_cd = 0;
                self.explore_tick(input);
                if self.fg.is_none() {
                    self.auto_cd = 0;
                }
            } else if was_event && self.fg.is_none() && !self.in_title && !self.menu_open && input.held_dir >= 0 {
                let was_from_search = std::mem::take(&mut self.vmc.from_search);
                if was_from_search {
                    // Authentic SDLPAL `play.c:504`: `PAL_Search()` ends with `UTIL_Delay(50)`
                    // (3 ticks = 60 ms on the 50 Hz clock) before returning to `PAL_StartFrame()`.
                    self.auto_cd = 3;
                    self.move_cd = 3;
                    self.auto_walk.clear();
                    self.pending_click_event = 0;
                } else {
                    // SDLPAL `play.c:534-543`: when a non-search (e.g. touch) event trigger
                    // finishes on a `FRAME_TIME` tick, `PAL_UpdateParty()` runs immediately.
                    self.auto_cd = AUTO_TICKS;
                    self.auto_walk.clear();
                    self.pending_click_event = 0;
                    self.held_step(input.held_dir as u8);
                    self.check_proximity_triggers();
                    self.move_cd = MOVE_TICKS;
                }
            }
            if self.fg.is_none() && !self.vmc.just_finished_event {
                self.vmc.from_search = false;
            }
            return;
        }
        if was_event_reply && !self.in_title && !self.menu_open && input.held_dir >= 0 {
            let was_from_search = std::mem::take(&mut self.vmc.from_search);
            if was_from_search {
                // Authentic SDLPAL `play.c:504`: `PAL_Search()` ends with `UTIL_Delay(50)`
                // (3 ticks = 60 ms on the 50 Hz clock) before returning to `PAL_StartFrame()`.
                // `was_event_reply` runs on the tick *after* `fg_reply`, so 1 tick has already
                // elapsed; `auto_cd = 2` yields the same total 3-tick (60 ms) delay as above.
                self.auto_cd = 2;
                self.move_cd = 2;
                self.auto_walk.clear();
                self.pending_click_event = 0;
            } else {
                self.auto_cd = if self.party_walk_step_frame == Some(self.auto_frame_num) {
                    1
                } else {
                    AUTO_TICKS
                };
                self.auto_walk.clear();
                self.pending_click_event = 0;
                self.held_step(input.held_dir as u8);
                self.check_proximity_triggers();
                self.move_cd = MOVE_TICKS;
            }
            return;
        }
        if self.in_title || self.menu_open {
            // Returning from a blocking SDLPAL modal (`PAL_InGameMenu`, `PAL_PlayerStatus`, etc.)
            // immediately enters the next `PAL_StartFrame()` -> `PAL_GameUpdate(TRUE)`, so don't
            // carry a stale sub-100ms `auto_cd` remainder across menus.
            self.auto_cd = 0;
            return;
        }
        self.explore_tick(input);
    }

    /// Monotonic 10 Hz overworld frame counter matching SDLPAL `gpGlobals->dwFrameNum`.
    pub fn auto_frame_num(&self) -> u32 {
        self.auto_frame_num
    }

    /// Override the 10 Hz `auto_scripts` countdown (used when exiting `ItemGrid`/`MagicGrid`,
    /// which wait one `FRAME_TIME` in `itemmenu.c:442` / `magicmenu.c:480` before returning).
    pub fn set_auto_cd(&mut self, ticks: u32) {
        self.auto_cd = ticks;
    }

    /// Start a stand-alone battle outside any script (debug "quick battle").
    pub fn start_test_battle(&mut self, team: i32) -> bool {
        if self.fg.is_some() {
            return false;
        }
        self.in_title = false;
        self.start_foreground(FgKind::Battle(team));
        self.run_foreground_tick();
        true
    }

    /// Run block `label` in the foreground as event `event_id`. Returns `false` if busy or missing (#246).
    pub fn run_script(&mut self, label: &str, event_id: u16) -> bool {
        if self.fg.is_some() {
            return false;
        }
        let Some(l) = self.prog.label_id(label) else {
            return false;
        };
        if self.prog.block(l).is_none() {
            return false;
        }
        self.start_foreground(FgKind::Script(l, event_id));
        self.run_foreground_tick();
        true
    }

    /// Request a foreground use of an item from the menu (legacy `ScriptVM.useItem`).
    /// Returns `false` if the item cannot be used right now.
    pub fn use_item(&mut self, item_id: u16, target_role: Option<usize>) -> bool {
        let Some(it) = self.data.items.get(&item_id) else {
            return false;
        };
        if !it.usable || self.world.item_count(item_id) <= 0 || self.fg.is_some() {
            return false;
        }
        self.recorder
            .push(self.tick_count, ReplayEvent::UseItem { item_id, role: target_role });
        let target = target_role.unwrap_or(self.world.leader_role() as usize);
        self.vmc.current_target_role = target;
        self.vmc.target_item_all = it.target_all;
        self.vmc.pending_item_triggered_event = 0;
        self.vmc.item_script_failed = false;
        self.vmc.using_item = true;
        self.last_item_result = None;
        self.start_foreground(FgKind::UseItem(item_id));
        self.run_foreground_tick();
        true
    }
}

#[cfg(test)]
mod timing_tests {
    use super::*;

    #[test]
    fn sdlpal_10hz_frame_time_and_replay_compat_constants() {
        assert_eq!(TICK_MS * FRAME_TICKS, 100, "SDLPAL FRAME_TIME must be 100 ms (10 Hz)");
        assert_eq!(MOVE_TICKS, FRAME_TICKS);
        assert_eq!(AUTO_TICKS, FRAME_TICKS);
        assert_eq!(replay_rec::ENGINE_VERSION, "0.5.0");
        assert_eq!(replay_rec::MIN_COMPAT_REPLAY_VERSION, "0.5.0");
        assert!(!replay_rec::is_replay_engine_compatible("0.4.0"));
        assert!(replay_rec::is_replay_engine_compatible("0.5.0"));
    }

    #[test]
    fn held_walk_and_auto_scripts_step_at_exact_10hz_cadence() {
        let mut g = Game::new(GameData::default());
        g.in_title = false;
        g.world.party = vec![world::PartyMember {
            role_id: 0,
            x: 320,
            y: 320,
            dir: 3,
            frame: 0,
        }];
        let mut input = TickInput::IDLE;
        input.held_dir = 3; // SE (+16, +8) per half-tile step

        // 10 ticks = 200 ms -> steps at ticks 0 and 5 (exactly 2 steps at 10 Hz, not 3).
        for _ in 0..10 {
            g.tick(&input);
        }
        assert_eq!((g.world.leader().x, g.world.leader().y), (352, 336));
        assert_eq!(g.auto_frame_num, 2, "auto_scripts must run at 10 Hz (ticks 0 and 5)");
    }
}
