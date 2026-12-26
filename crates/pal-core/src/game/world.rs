//! Authoritative mutable game state (`World`).
//!
//! This is the single source of truth for everything that persists in a save or affects game
//! logic. Rendering and UI read a projection of it (see `Game::project_render_state`), and hosts
//! never mutate it directly — they feed inputs to `Game::tick`.

use super::data::{GameData, RoleSfx};
use crate::rng::GameRng;
use crate::script::{LabelId, Program, ScriptPos, NO_LABEL};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_WORLD_GEN: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PartyMember {
    pub role_id: u16,
    pub x: i32,
    pub y: i32,
    pub dir: u8,
    pub frame: u8,
}

/// Equipment slot order used everywhere in the core.
pub const EQUIP_SLOTS: [&str; 6] = ["hat", "cloak", "armor", "weapon", "boots", "ornament"];
/// Stat order used everywhere in the core.
pub const STAT_KEYS: [&str; 5] = ["attack", "magic_power", "defense", "dexterity", "flee"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Role {
    pub role_id: u16,
    pub name: String,
    pub name_hant: String,
    pub avatar_rgm: u16,
    /// Effective battle sprite (`extra_battle_sprite.or(equip_battle_sprite).unwrap_or(base_battle_sprite_f)`).
    pub battle_sprite_f: u16,
    /// Permanent base battle sprite (excluding equipment/temporary `0x0031` overrides).
    pub base_battle_sprite_f: u16,
    /// Weapon-granted battle sprite override (e.g. Lin Yueru whip=6, A-Nu blade=7).
    pub equip_battle_sprite: Option<u16>,
    /// Whether an equipped weapon grants attack-all (`rgwAttackAll`, e.g. whips/sabers/staves).
    pub attack_all: bool,
    pub walk_sprite_mgo: u16,
    pub level: i32,
    pub exp: i32,
    pub max_hp: i32,
    pub max_mp: i32,
    pub hp: i32,
    pub mp: i32,
    /// `[hat, cloak, armor, weapon, boots, ornament]`
    pub equipment: [u16; 6],
    /// Effective `[attack, magic_power, defense, dexterity, flee]` = `(base_stats + equip_stat_bonuses + extra_stat_bonuses).clamp(1, u16::MAX)`.
    pub stats: [i32; 5],
    /// Base `[attack, magic_power, defense, dexterity, flee]` excluding equipment bonuses (#253).
    pub base_stats: [i32; 5],
    /// Cached sum of equipped item stat bonuses `[atk, mag, def, dex, flee]` (#253).
    pub equip_stat_bonuses: [i32; 5],
    /// Battle-only temporary stat bonuses (`rgEquipmentEffect[kBodyPartExtra]` from `0x0030`), cleared at battle end.
    pub extra_stat_bonuses: [i32; 5],
    /// Battle-only temporary battle sprite (`rgEquipmentEffect[kBodyPartExtra]` from `0x0031`), cleared at battle end.
    pub extra_battle_sprite: Option<u16>,
    pub magics: Vec<u16>,
    /// Effective co-op magic (`equip_coop_override.unwrap_or(base_coop_magic)`).
    pub coop_magic: u16,
    /// Base/script-assigned co-op magic preserved across equipment recomputation (#264).
    pub base_coop_magic: u16,
    /// Optional co-op magic override granted by an equipped item (e.g. Five Spirit Pearls).
    pub equip_coop_override: Option<u16>,
    pub sfx: RoleSfx,
    pub statuses: BTreeMap<u16, i32>,
    pub poisons: Vec<u16>,
    /// `role_set_attr_equip` effects: `(slot, attribute) -> value`.
    pub equip_effects: BTreeMap<(i32, i32), i32>,
    /// Innate elemental resistances (`PlayerRoles` rows 23..=27: Wind/Thunder/Water/Fire/Earth;
    /// classic 1995 DOS PAL1 `DATA.MKF` defaults are `[0; 5]`).
    pub innate_elem_resist: [i32; 5],
    /// Innate poison resistance (`PlayerRoles` row 22; classic 1995 DOS PAL1 `DATA.MKF` default is `0`).
    pub innate_poison_resist: i32,
    /// SDLPAL `rgwCoveredBy`: role ID of the ally who covers this hero when dying/incapacitated.
    pub covered_by: Option<u8>,
    /// SDLPAL 7-stat hidden EXP accumulators:
    /// `[0=Health(MaxHP), 1=Magic(MaxMP), 2=Attack, 3=MagicPower, 4=Defense, 5=Dexterity, 6=Flee]`.
    pub hidden_exp: [u32; 7],
    /// SDLPAL 7-stat hidden EXP levels (indexed into `levelup_exp`).
    pub hidden_exp_level: [u16; 7],
}

impl Role {
    /// Classic 1995 DOS PAL1 `rgwCoveredBy` defaults (`DATA.MKF` `PlayerRoles` row 31).
    pub fn default_covered_by(role_id: u16) -> Option<u8> {
        match role_id {
            0 => Some(2), // 李逍遥 <- 林月如
            1 => Some(0), // 赵灵儿 <- 李逍遥
            2 => Some(0), // 林月如 <- 李逍遥
            3 => Some(0), // 巫后 <- 李逍遥
            4 => Some(0), // 阿奴 <- 李逍遥
            5 => Some(4), // 盖罗娇 <- 阿奴
            _ => None,
        }
    }

    fn clamp16(v: i32) -> i32 {
        v.clamp(0, u16::MAX as i32)
    }

    /// Recompute derived effective `stats`, `coop_magic`, and `battle_sprite_f` from base +
    /// equipment + temporary `kBodyPartExtra` bonuses (#253, #264).
    pub fn recompute_effective_stats(&mut self) {
        for k in 0..5 {
            self.stats[k] = (self.base_stats[k]
                + self.equip_stat_bonuses[k]
                + self.extra_stat_bonuses[k])
                .clamp(1, u16::MAX as i32);
        }
        self.coop_magic = self.equip_coop_override.unwrap_or(self.base_coop_magic);
        self.battle_sprite_f = self
            .extra_battle_sprite
            .or(self.equip_battle_sprite)
            .unwrap_or(self.base_battle_sprite_f);
    }

    /// Legacy `GameState::apply_role_attr` (`role_add_attr` / `role_set_attr`).
    pub fn apply_attr(&mut self, attr_idx: i32, val: i32, is_set: bool) {
        let upd = |cur: i32| Self::clamp16(if is_set { val } else { cur + val });
        match attr_idx {
            0 => self.avatar_rgm = upd(self.avatar_rgm as i32) as u16,
            1 => {
                self.base_battle_sprite_f = upd(self.base_battle_sprite_f as i32) as u16;
                self.recompute_effective_stats();
            }
            2 => self.walk_sprite_mgo = upd(self.walk_sprite_mgo as i32) as u16,
            6 => self.level = upd(self.level).max(1),
            7 => {
                // SDLPAL 0x001A (`script.c:838-843`) does NOT cap MaxHP at 999 (only `PAL_PlayerLevelUp`
                // caps at 999), so high-HP DOS saves (e.g. `8.rpg` at 8738) and fruit items preserve u16 MaxHP.
                self.max_hp = upd(self.max_hp).max(1);
                if self.hp > self.max_hp {
                    self.hp = self.max_hp;
                }
            }
            8 => {
                self.max_mp = upd(self.max_mp);
                if self.mp > self.max_mp {
                    self.mp = self.max_mp;
                }
            }
            9 => self.hp = upd(self.hp).min(self.max_hp),
            10 => self.mp = upd(self.mp).min(self.max_mp),
            17..=21 => {
                let i = (attr_idx - 17) as usize;
                self.base_stats[i] = if is_set {
                    Self::clamp16(val)
                } else {
                    (self.base_stats[i] + val).clamp(-32768, u16::MAX as i32)
                };
                self.recompute_effective_stats();
            }
            22 => self.innate_poison_resist = upd(self.innate_poison_resist),
            23..=27 => {
                let i = (attr_idx - 23) as usize;
                self.innate_elem_resist[i] = upd(self.innate_elem_resist[i]);
            }
            31 => {
                let v = upd(self.covered_by.map(i32::from).unwrap_or(0));
                self.covered_by = if (0..6).contains(&v) { Some(v as u8) } else { None };
            }
            65 => {
                self.base_coop_magic = upd(self.base_coop_magic as i32) as u16;
                self.recompute_effective_stats();
            }
            _ => {}
        }
    }

    /// SDLPAL `0x0030` (`script.c:1406-1427`): store `base_stat * pct / 100` in the battle-only
    /// `kBodyPartExtra` slot without mutating `base_stats`.
    pub fn boost_attr_pct(&mut self, attr_idx: i32, pct: i32) {
        if (17..=21).contains(&attr_idx) {
            let i = (attr_idx - 17) as usize;
            self.extra_stat_bonuses[i] = (self.base_stats[i] * pct) / 100;
            self.recompute_effective_stats();
        }
    }

    /// SDLPAL `0x0031` (`script.c:1429-1435`): temporarily override battle sprite in `kBodyPartExtra`.
    pub fn set_extra_battle_sprite(&mut self, sprite: Option<u16>) {
        self.extra_battle_sprite = sprite.filter(|&s| s > 0);
        self.recompute_effective_stats();
    }

    /// Clear battle-only `kBodyPartExtra` stat boosts and temporary sprite override (`battle.c:1813`).
    pub fn clear_extra_equip(&mut self) {
        self.extra_stat_bonuses = [0; 5];
        self.extra_battle_sprite = None;
        self.recompute_effective_stats();
    }

    /// SDLPAL `PAL_SetPlayerStatus` (`global.c:2172-2277`).
    /// Returns `false` when `STATUS_PUPPET` (4) is attempted on a living hero (`hp != 0`).
    pub fn set_status_sdlpal(&mut self, status_id: u16, turns: i32) -> bool {
        let cur = self.statuses.get(&status_id).copied().unwrap_or(0);
        match status_id {
            // Debuffs (Confused/Paralyzed/Sleep/Silence): do not refresh an active debuff.
            0 | 1 | 2 | 3 => {
                if cur == 0 && turns > 0 {
                    self.statuses.insert(status_id, turns);
                }
                true
            }
            // Puppet: only valid on KO'd players (`hp == 0`), extends only if `turns > cur`.
            4 => {
                if self.hp == 0 {
                    if cur < turns {
                        self.statuses.insert(status_id, turns);
                    }
                    true
                } else {
                    false
                }
            }
            // Buffs (Bravery/Protect/Haste/DualAttack): only on living players (`hp != 0`), extends if `turns > cur`.
            5 | 6 | 7 | 8 => {
                if self.hp != 0 && cur < turns {
                    self.statuses.insert(status_id, turns);
                }
                true
            }
            _ => {
                if turns > 0 {
                    self.statuses.insert(status_id, turns);
                }
                true
            }
        }
    }

    pub fn revive(&mut self, tenths: i32) -> bool {
        if self.hp == 0 {
            let t = tenths.clamp(1, 10);
            self.hp = ((self.max_hp * t) / 10).max(1);
            return true;
        }
        false
    }

    /// SDLPAL `0x005A` (`script.c:1887-1893`): halve HP (allowing `1 / 2 = 0`).
    pub fn halve_hp(&mut self) {
        self.hp = (self.hp / 2).max(0);
    }

    pub fn apply_poison(&mut self, poison_id: u16) {
        if poison_id > 0 && !self.poisons.contains(&poison_id) {
            self.poisons.push(poison_id);
        }
    }

    pub fn cure_poison(&mut self, poison_id: u16) {
        if poison_id == 0xFFFF {
            self.poisons.clear();
        } else {
            self.poisons.retain(|&p| p != poison_id);
        }
    }

    /// SDLPAL `PAL_RemovePlayerStatus` / `PAL_ClearAllPlayerStatus` (`global.c:2280-2344`):
    /// preserves permanent equipment statuses (`> 999`, e.g. `kStatusDualAttack = 32760`).
    pub fn clear_status(&mut self, status_id: u16) {
        if status_id == 0xFFFF {
            self.statuses.retain(|_, turns| *turns > 999);
        } else if self.statuses.get(&status_id).copied().unwrap_or(0) <= 999 {
            self.statuses.remove(&status_id);
        }
    }

    /// Total elemental resistance (0..=100%) = innate (`PlayerRoles` rows 23..=27) + equipped items
    /// (`role_set_attr_equip` attrs 23..=27: 0=Wind, 1=Thunder, 2=Water, 3=Fire, 4=Earth;
    /// matches SDLPAL `global.c:1900-1940`).
    pub fn elem_resist(&self, elem_idx: usize) -> i32 {
        if elem_idx >= 5 {
            return 0;
        }
        let attr = 23 + elem_idx as i32;
        let equip: i32 = self
            .equip_effects
            .iter()
            .filter(|(&(_, a), _)| a == attr)
            .map(|(_, &v)| v)
            .sum();
        (self.innate_elem_resist[elem_idx] + equip).clamp(0, 100)
    }

    /// Total poison resistance (0..=100%) = innate (`PlayerRoles` row 22) + equipped items
    /// (`role_set_attr_equip` attr 22, e.g. 五毒珠=100; matches SDLPAL `global.c:1942-1975`).
    pub fn poison_resist(&self) -> i32 {
        let equip: i32 = self
            .equip_effects
            .iter()
            .filter(|(&(_, a), _)| a == 22)
            .map(|(_, &v)| v)
            .sum();
        (self.innate_poison_resist + equip).clamp(0, 100)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scene {
    pub id: u16,
    pub map_id: u16,
    /// Enter script; `idx` is the resume offset (legacy `enterOffset`).
    pub enter: ScriptPos,
    pub teleport: LabelId,
    pub event_start: u16,
    pub event_end: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Event {
    pub id: u16,
    pub vanish_time: i32,
    pub x: i32,
    pub y: i32,
    pub layer: i32,
    /// Trigger script and resume offset (legacy `script_trigger` + `triggerOffset`).
    pub trigger: ScriptPos,
    /// Auto script and resume offset (legacy `script_auto` + `autoOffset`).
    pub auto: ScriptPos,
    pub state: i32,
    pub trigger_mode: i32,
    pub sprite_id: u16,
    pub sprite_frames: i32,
    pub direction: i32,
    pub current_frame: i32,
    /// Frame count discovered from the sprite atlas metadata (`mgo_XXX.json`).
    pub sprite_frames_auto: i32,
    /// Persistent per-event auto-script idle counter (`wScriptIdleFrameCountAuto`).
    pub idle_auto: i32,
    pub interact_anchor: Vec<i32>,
    /// Spawn position remembered by the monster chase AI.
    pub spawn: Option<(i32, i32)>,
}

impl Event {
    pub fn anim_frames(&self, fallback: i32) -> i32 {
        let f = if self.sprite_frames != 0 { self.sprite_frames } else { self.sprite_frames_auto };
        if f != 0 { f.max(1) } else { fallback.max(1) }
    }

    pub fn advance_frame(&mut self, fallback: i32) {
        let total = self.anim_frames(fallback);
        // Authentic SDLPAL PAL_NPCWalkOneStep: 3-frame directional walk sprites (0=stand, 1=left, 2=right)
        // cycle through a 4-phase stride (0 -> 1 -> 2 -> 3 -> 0) where phase 2 renders as stand (0)
        // and phase 3 renders as frame 2, so even-step walks (e.g. s_135d count=8) end standing (#5).
        let period = if self.sprite_frames == 3 { 4 } else { total };
        self.current_frame = (self.current_frame + 1).rem_euclid(period);
    }
}

/// Key for `replace_and_yield` / `wait_ticks` counters (legacy `state.scriptCounters`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CounterKey {
    pub wait: bool,
    pub event_id: u16,
    pub pos: ScriptPos,
}

/// Presentation state driven by scripts (fades, camera, full-screen pictures).
#[derive(Clone, Debug, PartialEq)]
pub struct ViewState {
    pub fade_alpha: f32,
    pub fade_color: [u8; 3],
    /// Active `0x0073` (`VIDEO_FadeScreen`) cross-fade weight: `1.0` = backed-up pre-change frame, `0.0` = new frame.
    pub crossfade_alpha: f32,
    /// Monotonic counter bumped each time `0x0073` starts a cross-fade so the renderer snapshots `fb` once.
    pub crossfade_seq: u32,
    pub active_fbp: i32,
    pub cam_override: Option<(i32, i32)>,
    pub shake_ticks: i32,
    pub shake_level: i32,
    pub rng_id: i32,
    pub screen_backed_up: bool,
    pub backed_fbp: i32,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            fade_alpha: 0.0,
            fade_color: [0, 0, 0],
            crossfade_alpha: 0.0,
            crossfade_seq: 0,
            active_fbp: -1,
            cam_override: None,
            shake_ticks: 0,
            shake_level: 0,
            rng_id: 0,
            screen_backed_up: false,
            backed_fbp: -1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogueStyle {
    /// `0 = center`, `1 = left (upper)`, `2 = right (lower)`.
    pub side: u8,
    pub portrait_id: i32,
    pub font_color: i32,
    /// Last explicit speaker `(zh_cn, zh_tw)` in the current dialogue position block (#123).
    pub last_speaker: (String, String),
}

impl Default for DialogueStyle {
    fn default() -> Self {
        // Authentic SDLPAL `text.c:888,1782,1814`: `g_TextLib.bDialogPosition` defaults to `kDialogUpper` (1).
        Self {
            side: 1,
            portrait_id: 0,
            font_color: 0,
            last_speaker: (String::new(), String::new()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct World {
    pub scene_id: u16,
    pub music_track: i32,
    pub battle_music_track: i32,
    pub battlefield_id: i32,
    pub cash: u32,
    pub party: Vec<PartyMember>,
    /// Authentic SDLPAL `s_iThisStepFrame` 4-phase party walk cycle (`0..4`).
    pub party_step_phase: u8,
    /// Party vertical Z-sort layer (`gpGlobals->wLayer`, set by 3-arg `party_walk_step`, #186).
    pub party_layer: i32,
    pub trail: VecDeque<(i32, i32, u8)>,
    pub follower_sprites: Vec<u16>,
    pub roles: Vec<Role>,
    pub inventory: BTreeMap<u16, i32>,
    /// Authentic DOS `.rpg` `rgInventory` display order (`itemmenu.c`).
    pub inventory_order: Vec<u16>,
    pub scenes: BTreeMap<u16, Scene>,
    /// Indexed by `id - 1`.
    pub events: Vec<Event>,
    pub script_counters: HashMap<CounterKey, i32>,
    pub object_scripts: BTreeMap<i32, LabelId>,
    /// Additional modified `rgObject` script slots (`(obj_id, slot_off) -> LabelId`), where
    /// `slot_off == 1` is `wScriptOnBattleEnd` and `slot_off == 2` is `wScriptOnReady`.
    pub object_script_slots: BTreeMap<(i32, i32), LabelId>,
    /// Persistent `script_success` resume position for stateful magics (e.g. 酒神 #370 9-use limit).
    pub magic_script_pos: HashMap<u16, ScriptPos>,
    /// Persistent `script_player` resume position per `(role_id, poison_id)` for `pause_yield` poisons.
    pub hero_poison_pos: HashMap<(usize, u16), ScriptPos>,
    pub gourd_essences: Vec<u16>,
    /// Authentic SDLPAL `gpGlobals->wCollectValue` (紫金葫芦灵葫值).
    pub collect_value: u16,
    pub night_palette: bool,
    pub palette_id: i32,
    pub screen_wave: i32,
    pub chase_alert_range: i32,
    pub chase_alert_cycles: i32,
    pub chase_disabled_ticks: i32,
    pub rng: GameRng,
    pub hant: bool,
    pub lang: crate::Language,
    pub view: ViewState,
    pub ending_triggered: bool,
    pub game_quit: bool,
    pub last_save_load_requested: bool,
    /// Monotonic revision bumped when the whole `World` is created/reset (for incremental projection).
    pub(crate) world_gen: u64,
    /// Monotonic revision bumped whenever `scenes` metadata changes (for incremental projection).
    pub(crate) scenes_gen: u64,
}

impl World {
    pub fn empty() -> Self {
        let mut gen = NEXT_WORLD_GEN.fetch_add(1, Ordering::Relaxed);
        if gen == 0 {
            gen = NEXT_WORLD_GEN.fetch_add(1, Ordering::Relaxed);
        }
        Self {
            scene_id: 1,
            music_track: 0,
            battle_music_track: 4,
            battlefield_id: 0,
            cash: 0,
            party: vec![PartyMember { role_id: 0, x: 1312, y: 288, dir: 0, frame: 0 }],
            party_step_phase: 0,
            party_layer: 0,
            trail: VecDeque::new(),
            follower_sprites: Vec::new(),
            roles: Vec::new(),
            inventory: BTreeMap::new(),
            inventory_order: Vec::new(),
            scenes: BTreeMap::new(),
            events: Vec::new(),
            script_counters: HashMap::new(),
            object_scripts: BTreeMap::new(),
            object_script_slots: BTreeMap::new(),
            magic_script_pos: HashMap::new(),
            hero_poison_pos: HashMap::new(),
            gourd_essences: Vec::new(),
            collect_value: 0,
            night_palette: false,
            palette_id: 0,
            screen_wave: 0,
            chase_alert_range: 3,
            chase_alert_cycles: 0,
            chase_disabled_ticks: 0,
            rng: GameRng::default(),
            hant: false,
            lang: crate::Language::ZhHans,
            view: ViewState::default(),
            ending_triggered: false,
            game_quit: false,
            last_save_load_requested: false,
            world_gen: gen,
            scenes_gen: gen,
        }
    }

    #[inline]
    pub(crate) fn mark_scenes_dirty(&mut self) {
        self.scenes_gen = self.scenes_gen.wrapping_add(1);
        if self.scenes_gen == 0 {
            self.scenes_gen = 1;
        }
    }

    /// Fresh new-game state from the static tables (legacy `GameState.resetNewGame`).
    pub fn new_game(data: &GameData, prog: &mut Program, seed: u32) -> Self {
        let mut w = Self::empty();
        w.rng = GameRng::new(seed);
        w.music_track = 31;
        w.battle_music_track = 37;
        w.party = vec![PartyMember { role_id: 0, x: 41 * 32, y: 18 * 16, dir: 0, frame: 0 }];
        w.roles = data
            .roles
            .iter()
            .map(|r| Role {
                role_id: r.role_id,
                name: r.name.clone(),
                name_hant: r.name_hant.clone(),
                avatar_rgm: r.avatar_rgm,
                battle_sprite_f: r.battle_sprite_f,
                base_battle_sprite_f: r.battle_sprite_f,
                walk_sprite_mgo: r.walk_sprite_mgo,
                level: r.level,
                exp: 0,
                max_hp: r.max_hp,
                max_mp: r.max_mp,
                hp: r.hp,
                mp: r.mp,
                equipment: r.equipment.to_array(),
                stats: r.stats.to_array(),
                base_stats: r.stats.to_array(),
                equip_stat_bonuses: [0; 5],
                magics: r.initial_magics.clone(),
                coop_magic: r.coop_magic,
                base_coop_magic: r.coop_magic,
                equip_coop_override: None,
                sfx: r.sfx.clone(),
                covered_by: Role::default_covered_by(r.role_id),
                hidden_exp: [0; 7],
                hidden_exp_level: [r.level.clamp(1, 99) as u16; 7],
                ..Default::default()
            })
            .collect();
        for sc in data.scenes.values() {
            w.scenes.insert(
                sc.id,
                Scene {
                    id: sc.id,
                    map_id: sc.map_id,
                    enter: ScriptPos::new(prog.intern(&sc.script_enter), 0),
                    teleport: prog.intern(&sc.script_teleport),
                    event_start: sc.event_start,
                    event_end: sc.event_end,
                },
            );
        }
        let max_id = data.events.keys().next_back().copied().unwrap_or(0) as usize;
        w.events = (1..=max_id as u16)
            .map(|id| match data.events.get(&id) {
                Some(e) => Event {
                    id,
                    vanish_time: e.vanish_time,
                    x: e.x,
                    y: e.y,
                    layer: e.layer,
                    trigger: ScriptPos::new(prog.intern(&e.script_trigger), 0),
                    auto: ScriptPos::new(prog.intern(&e.script_auto), 0),
                    state: e.state,
                    trigger_mode: e.trigger_mode,
                    sprite_id: e.sprite_id,
                    sprite_frames: e.sprite_frames,
                    direction: e.direction,
                    current_frame: e.current_frame,
                    sprite_frames_auto: 0,
                    idle_auto: 0,
                    interact_anchor: e.interact_anchor.clone(),
                    spawn: None,
                },
                None => Event { id, ..Default::default() },
            })
            .collect();
        w
    }

    pub fn set_lang(&mut self, lang: crate::Language) {
        self.lang = lang;
        self.hant = lang.is_hant();
    }

    pub fn t<'a>(&self, hans: &'a str, hant: &'a str) -> &'a str {
        if self.hant {
            if hant.is_empty() { hans } else { hant }
        } else if hans.is_empty() {
            hant
        } else {
            hans
        }
    }

    pub fn t3<'a>(&self, hans: &'a str, hant: &'a str, en: &'a str) -> &'a str {
        match self.lang {
            crate::Language::En => {
                if en.is_empty() {
                    self.t(hans, hant)
                } else {
                    en
                }
            }
            crate::Language::ZhHant => {
                if hant.is_empty() { hans } else { hant }
            }
            crate::Language::ZhHans => {
                if hans.is_empty() { hant } else { hans }
            }
        }
    }

    pub fn leader(&self) -> &PartyMember {
        &self.party[0]
    }

    pub fn leader_mut(&mut self) -> &mut PartyMember {
        &mut self.party[0]
    }

    pub fn leader_role(&self) -> u16 {
        self.party.first().map(|p| p.role_id).unwrap_or(0)
    }

    pub fn event(&self, id: u16) -> Option<&Event> {
        if id == 0 { None } else { self.events.get(id as usize - 1) }
    }

    pub fn event_mut(&mut self, id: u16) -> Option<&mut Event> {
        if id == 0 { None } else { self.events.get_mut(id as usize - 1) }
    }

    pub fn current_scene(&self) -> Option<&Scene> {
        self.scenes.get(&self.scene_id)
    }

    /// Inclusive event id range of `scene_id` (empty when unknown).
    pub fn scene_event_range(&self, scene_id: u16) -> std::ops::RangeInclusive<u16> {
        match self.scenes.get(&scene_id) {
            Some(s) if s.event_start > 0 && s.event_end >= s.event_start => s.event_start..=s.event_end,
            #[allow(clippy::reversed_empty_ranges)]
            _ => 1..=0,
        }
    }

    pub fn current_event_ids(&self) -> Vec<u16> {
        self.scene_event_range(self.scene_id)
            .filter(|&id| self.event(id).is_some())
            .collect()
    }

    pub fn is_event_in_current_scene(&self, id: u16) -> bool {
        self.scene_event_range(self.scene_id).contains(&id)
    }

    // ---- Party movement -------------------------------------------------------------------

    pub fn set_party_tile_pos(&mut self, tx: i32, ty: i32, h: i32) {
        self.set_party_world_pos(tx * 32 + h * 16, ty * 16 + h * 8);
    }

    pub fn set_party_world_pos(&mut self, px: i32, py: i32) {
        if let (Some(lead), Some((cx, cy))) = (self.party.first(), self.view.cam_override) {
            let dx = px - lead.x;
            let dy = py - lead.y;
            self.view.cam_override = Some((
                (cx + dx).clamp(0, 2048 - 320),
                (cy + dy).clamp(0, 2048 - 200),
            ));
        }
        let lead_dir = self.party.first().map(|m| m.dir).unwrap_or(0);
        // Authentic SDLPAL 0x0046 (`script.c:1672-1700`): stagger `rgParty[i]` and `rgTrail[i]`
        // backwards from the leader along `lead_dir`.
        let ox = if lead_dir == 1 || lead_dir == 0 { 16 } else { -16 };
        let oy = if lead_dir == 1 || lead_dir == 2 { 8 } else { -8 };
        self.trail.clear();
        for i in 0..5 {
            self.trail.push_back((px + i * ox, py + i * oy, lead_dir));
        }
        for (i, m) in self.party.iter_mut().enumerate() {
            m.x = px + (i as i32) * ox;
            m.y = py + (i as i32) * oy;
            m.frame = 0;
        }
    }

    /// Move the leader one step and let followers trail behind (SDLPAL `scene.c:669-749, 829-836`).
    pub fn step_party_to(&mut self, nx: i32, ny: i32, dir: u8) {
        self.step_party_to_checked(nx, ny, dir, |_, _| false);
    }

    /// Move the leader one step with authentic SDLPAL `PAL_UpdatePartyGestures` (`scene.c:696-723`)
    /// follower offset & obstacle fallback check (`PAL_CheckObstacleWithRange(..., TRUE, 0, TRUE)`).
    pub fn step_party_to_checked<F: Fn(i32, i32) -> bool>(
        &mut self,
        nx: i32,
        ny: i32,
        dir: u8,
        is_blocked: F,
    ) {
        let lead = self.party[0].clone();
        // Authentic SDLPAL `viewport + partyoffset` invariant (#75):
        // When `0x007F` (`camera_pan`) has offset the camera, `0x006E` (`party_walk_step`)
        // and `PAL_PartyWalkTo` (`0x0070`/`0x007A`/`0x007B`) shift `viewport` by the same
        // leader delta while keeping `partyoffset` constant.
        if let Some((cx, cy)) = self.view.cam_override {
            let dx = nx - lead.x;
            let dy = ny - lead.y;
            self.view.cam_override = Some((
                (cx + dx).clamp(0, 2048 - 320),
                (cy + dy).clamp(0, 2048 - 200),
            ));
        }
        let new_dir = dir & 3;
        // SDLPAL `scene.c:834-836`: store the NEW movement direction in `rgTrail[0]`.
        self.trail.push_front((lead.x, lead.y, new_dir));
        if self.trail.len() > 24 {
            self.trail.pop_back();
        }
        // Authentic SDLPAL PAL_UpdatePartyGestures (`scene.c:669-735`):
        // 4-phase walk cycle (0->1->0->2) in unison across all party heroes.
        self.party_step_phase = (self.party_step_phase + 1) % 4;
        let leader_frame = if self.party_step_phase & 1 != 0 {
            (self.party_step_phase + 1) / 2
        } else {
            0
        };
        let l = &mut self.party[0];
        l.x = nx;
        l.y = ny;
        l.dir = new_dir;
        l.frame = leader_frame;

        let use_formation = self.party.len() >= 2 && self.trail.len() >= 2;

        if use_formation {
            // Classic SDLPAL party formation (`scene.c:696-723`, applies to ALL party.len() >= 2):
            // position members 1 & 2 at offsets from `rgTrail[1]`, facing `rgTrail[2]`,
            // falling back to `rgTrail[1]` if the offset tile is blocked.
            let (base_x, base_y, t1_dir) = self.trail[1];
            let face_dir = self.trail.get(2).map(|t| t.2).unwrap_or(t1_dir);
            for i in 1..self.party.len() {
                let (dx, dy) = if i == 2 {
                    let ox = if t1_dir == 3 || t1_dir == 1 { -16 } else { 16 };
                    (ox, 8)
                } else {
                    let ox = if t1_dir == 1 || t1_dir == 0 { 16 } else { -16 };
                    let oy = if t1_dir == 1 || t1_dir == 2 { 8 } else { -8 };
                    (ox, oy)
                };
                let (tx, ty) = if is_blocked(base_x + dx, base_y + dy) {
                    (base_x, base_y)
                } else {
                    (base_x + dx, base_y + dy)
                };
                let m = &mut self.party[i];
                m.x = tx;
                m.y = ty;
                m.dir = face_dir;
                m.frame = leader_frame;
            }
            return;
        }

        for i in 1..self.party.len() {
            let target_k = (i * 2 - 1).min(self.trail.len().saturating_sub(1));
            // If a follower loaded from a DOS `.rpg` save starts further back along `rgTrail`
            // (e.g. `45.rpg` doorway), advance smoothly 1 trail slot per step instead of
            // teleporting across intervening walls (#170).
            let cur_k = self
                .trail
                .iter()
                .enumerate()
                .skip(target_k)
                .find(|(_, &(tx, ty, _))| tx == self.party[i].x && ty == self.party[i].y)
                .map(|(idx, _)| idx);
            let k = match cur_k {
                Some(idx) if idx > target_k => idx - 1,
                _ => target_k,
            };
            if let Some(&(x, y, d)) = self.trail.get(k) {
                let m = &mut self.party[i];
                m.x = x;
                m.y = y;
                m.dir = d;
                m.frame = leader_frame;
            }
        }
    }

    // ---- Cash & inventory -----------------------------------------------------------------

    pub fn add_cash(&mut self, delta: i32) {
        self.cash = if delta >= 0 {
            self.cash.saturating_add(delta as u32)
        } else {
            self.cash.saturating_sub(delta.unsigned_abs())
        };
    }

    pub fn halve_cash(&mut self) {
        self.cash /= 2;
    }

    /// Add (or with a negative `count`, take) items. Gains clamp at 99 per item, like SDLPAL's
    /// `PAL_AddItemToInventory` (found by fuzzing 44.rpg: repeated 傀儡虫 gains reached 100).
    pub fn add_item(&mut self, item_id: u16, count: i32) {
        let prev = self.inventory.get(&item_id).copied().unwrap_or(0);
        let mut next = prev.saturating_add(count).max(0);
        if count > 0 {
            next = next.min(99);
        }
        if next == 0 {
            self.inventory.remove(&item_id);
        } else {
            self.inventory.insert(item_id, next);
        }
    }

    /// Inventory count plus copies equipped by party members (legacy `getItemCount`).
    pub fn item_count(&self, item_id: u16) -> i32 {
        let mut n = self.inventory.get(&item_id).copied().unwrap_or(0);
        for p in &self.party {
            if let Some(r) = self.roles.get(p.role_id as usize) {
                n += r.equipment.iter().filter(|&&e| e == item_id).count() as i32;
            }
        }
        n
    }

    pub fn remove_item(&mut self, item_id: u16, count: i32) -> bool {
        if count <= 0 {
            return false;
        }
        let have = self.inventory.get(&item_id).copied().unwrap_or(0);
        if have < count {
            return false;
        }
        if have - count <= 0 {
            self.inventory.remove(&item_id);
        } else {
            self.inventory.insert(item_id, have - count);
        }
        true
    }

    /// Remove `count` copies of `item_id` from inventory first, then unequip remaining copies from
    /// party members (exact SDLPAL `0x0020` `item_remove` semantics).
    pub fn remove_item_including_equipped(&mut self, item_id: u16, count: i32) -> Vec<(usize, u16)> {
        if count <= 0 || self.item_count(item_id) < count {
            return Vec::new();
        }
        let mut need = count;
        let inv = self.inventory.get(&item_id).copied().unwrap_or(0);
        let take_inv = inv.min(need);
        if take_inv > 0 {
            if inv - take_inv <= 0 {
                self.inventory.remove(&item_id);
            } else {
                self.inventory.insert(item_id, inv - take_inv);
            }
            need -= take_inv;
        }
        let mut unequipped = Vec::new();
        if need > 0 {
            let pids = self.party_role_ids();
            for rid in pids {
                if need <= 0 {
                    break;
                }
                if let Some(r) = self.roles.get_mut(rid) {
                    for slot in 0..r.equipment.len() {
                        if need <= 0 {
                            break;
                        }
                        if r.equipment[slot] == item_id {
                            r.equipment[slot] = 0;
                            unequipped.push((rid, item_id));
                            need -= 1;
                        }
                    }
                }
            }
        }
        unequipped
    }

    // ---- Roles ----------------------------------------------------------------------------

    pub fn party_role_ids(&self) -> Vec<usize> {
        self.party.iter().map(|m| m.role_id as usize).collect()
    }

    /// SDLPAL `PAL_CurePoisonByLevel`: remove all poisons with `poison_level <= max_level`
    /// on `role_id` (preserving level-99 beneficial equipment poisons like 寿葫芦).
    pub fn cure_role_poisons_by_level(&mut self, data: &GameData, role_id: usize, max_level: i32) {
        let Some(r) = self.roles.get_mut(role_id) else {
            return;
        };
        let mut cured = Vec::new();
        r.poisons.retain(|&pid| {
            let lv = data
                .poisons
                .get(&pid)
                .map(|p| p.poison_level)
                .unwrap_or_else(|| if matches!(pid, 563 | 564) { 99 } else { 1 });
            let keep = lv > max_level;
            if !keep {
                cured.push(pid);
            }
            keep
        });
        for pid in cured {
            self.hero_poison_pos.remove(&(role_id, pid));
        }
    }

    /// Verbatim SDLPAL `PAL_PlayerLevelUp` (`global.c:2347-2409`): randomized stat growth
    /// (capped at 999) plus `levelup_magic` learning. Returns newly learned magic names.
    pub fn apply_level_up(&mut self, data: &GameData, role_idx: usize, gain: i32, learn: bool) -> Vec<String> {
        if role_idx >= self.roles.len() {
            return Vec::new();
        }
        let g = gain.max(1);
        let prev = self.roles[role_idx].level;
        let new_level = (prev + g).min(99);
        let steps = (new_level - prev).max(0);
        let mut hp_add = 0;
        let mut mp_add = 0;
        let mut stat_add = [0i32; 5];
        for _ in 0..steps {
            hp_add += 10 + self.rng.random_long(0, 7);
            mp_add += 8 + self.rng.random_long(0, 5);
            stat_add[0] += 4 + self.rng.random_long(0, 1); // attack
            stat_add[1] += 4 + self.rng.random_long(0, 1); // magic
            stat_add[2] += 2 + self.rng.random_long(0, 1); // defense
            stat_add[3] += 2 + self.rng.random_long(0, 1); // dexterity
            stat_add[4] += 2; // flee_rate
        }
        let r = &mut self.roles[role_idx];
        r.level = new_level;
        r.max_hp = (r.max_hp + hp_add).min(999);
        r.max_mp = (r.max_mp + mp_add).min(999);
        r.hp = r.max_hp;
        r.mp = r.max_mp;
        for (b, inc) in r.base_stats.iter_mut().zip(stat_add) {
            *b = (*b + inc).min(999);
        }
        r.recompute_effective_stats();
        let mut learned = Vec::new();
        if learn {
            if let Some(key) = super::data::ROLE_KEYS.get(role_idx) {
                for row in &data.levelup_magic {
                    if let Some(e) = row.get(*key) {
                        if e.level > prev && e.level <= r.level && e.magic_id > 0 && !r.magics.contains(&e.magic_id) {
                            r.magics.push(e.magic_id);
                            learned.push(e.magic_name.clone());
                        }
                    }
                }
            }
        }
        learned
    }

    pub fn object_script(&self, obj_id: i32) -> LabelId {
        self.object_scripts.get(&obj_id).copied().unwrap_or(NO_LABEL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdlpal_party_walk_uses_4_phase_stride_and_alternating_follower_feet() {
        let mut w = World::empty();
        w.party.push(PartyMember { role_id: 1, x: 1312, y: 288, dir: 0, frame: 0 });
        let mut leader_seq = Vec::new();
        let mut follower_seq = Vec::new();
        for i in 1..=8 {
            w.step_party_to(1312 - i * 16, 288 + i * 8, 0);
            leader_seq.push(w.party[0].frame);
            follower_seq.push(w.party[1].frame);
        }
        assert_eq!(leader_seq, vec![1, 0, 2, 0, 1, 0, 2, 0]);
        assert_eq!(follower_seq, vec![1, 0, 2, 0, 1, 0, 2, 0]);
    }

    #[test]
    fn sdlpal_3_hero_v_formation_and_trail_new_dir() {
        let mut w = World::empty();
        w.party = vec![
            PartyMember { role_id: 0, x: 320, y: 200, dir: 0, frame: 0 },
            PartyMember { role_id: 1, x: 320, y: 200, dir: 0, frame: 0 },
            PartyMember { role_id: 2, x: 320, y: 200, dir: 0, frame: 0 },
        ];
        // Step 1 North (dir=2, +16, -8): trail[0] stores NEW dir=2
        w.step_party_to(336, 192, 2);
        assert_eq!(w.trail[0], (320, 200, 2));
        // Step 2 North: trail = [(336, 192, 2), (320, 200, 2)]
        // V-formation around trail[1]=(320, 200) facing dir=2:
        // member 1: (-16, +8) -> (304, 208)
        // member 2: (+16, +8) -> (336, 208)
        w.step_party_to(352, 184, 2);
        assert_eq!((w.party[1].x, w.party[1].y), (304, 208));
        assert_eq!((w.party[2].x, w.party[2].y), (336, 208));
        assert_eq!(w.party[1].dir, 2);
        assert_eq!(w.party[2].dir, 2);
        assert_eq!(w.party[1].frame, w.party[0].frame);
        assert_eq!(w.party[2].frame, w.party[0].frame);
    }

    #[test]
    fn issue113_2_hero_formation_offset_and_obstacle_fallback() {
        let mut w = World::empty();
        w.party = vec![
            PartyMember { role_id: 0, x: 320, y: 200, dir: 3, frame: 0 },
            PartyMember { role_id: 1, x: 304, y: 192, dir: 3, frame: 0 },
        ];
        w.trail.push_front((304, 192, 3));
        // Step East (dir=3, +16, +8): trail[0]=(320,200,3), trail[1]=(304,192,3).
        // Member 1 offset for dir=3 is (-16, -8) -> (288, 184).
        w.step_party_to_checked(336, 208, 3, |_, _| false);
        assert_eq!((w.party[1].x, w.party[1].y), (288, 184));

        // When the offset tile is blocked, SDLPAL falls back to trail[1].
        w.step_party_to_checked(352, 216, 3, |x, y| x == 304 && y == 192);
        assert_eq!((w.party[1].x, w.party[1].y), (320, 200));
    }

    #[test]
    fn d2_innate_resistances_combine_with_equipment_and_clamp() {
        let mut r = Role::default();
        assert_eq!(r.innate_elem_resist, [0; 5]);
        assert_eq!(r.innate_poison_resist, 0);
        r.innate_elem_resist = [25, 60, 0, 80, 10];
        r.innate_poison_resist = 40;
        r.equip_effects.insert((1, 23), 30); // Wind +30 -> 55
        r.equip_effects.insert((2, 26), 50); // Fire +50 -> 130 clamped to 100
        r.equip_effects.insert((5, 22), 75); // Poison +75 -> 115 clamped to 100
        assert_eq!(r.elem_resist(0), 55);
        assert_eq!(r.elem_resist(1), 60);
        assert_eq!(r.elem_resist(3), 100);
        assert_eq!(r.poison_resist(), 100);
        r.equip_effects.clear();
        assert_eq!(r.poison_resist(), 40);
    }

    #[test]
    fn d2_apply_attr_preserves_u16_max_hp_mp_and_halve_hp_allows_zero() {
        let mut r = Role { max_hp: 8738, max_mp: 960, hp: 8738, mp: 960, ..Default::default() };
        r.apply_attr(7, 100, false); // +100 max_hp -> preserves >999 (DOS 8.rpg / fruit items)
        r.apply_attr(8, 100, false); // +100 max_mp -> preserves >999
        assert_eq!(r.max_hp, 8838);
        assert_eq!(r.max_mp, 1060);
        // Reducing max_hp/max_mp below current hp/mp must clamp hp/mp down to maintain invariant.
        r.apply_attr(7, 500, true);
        r.apply_attr(8, 400, true);
        assert_eq!((r.max_hp, r.hp), (500, 500));
        assert_eq!((r.max_mp, r.mp), (400, 400));

        // 0x005A halve_hp: 5 -> 2 -> 1 -> 0
        r.hp = 5;
        r.halve_hp();
        assert_eq!(r.hp, 2);
        r.halve_hp();
        assert_eq!(r.hp, 1);
        r.halve_hp();
        assert_eq!(r.hp, 0, "0x005A must allow 1 / 2 = 0");
    }
}
