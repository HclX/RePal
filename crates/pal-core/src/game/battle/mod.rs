//! Turn-based battle flow (port of the legacy `site/js/battle/battle-engine.js`).
//!
//! A battle runs inside the foreground script thread (`Wait::Battle`). [`Game::battle_tick`]
//! advances it one logic tick at a time; it pauses for player commands (`HostCmd::BattlePrompt`
//! answered with [`Game::battle_command`]), for battle scripts (run as nested foreground frames)
//! and for the victory screen (`HostCmd::BattleVictory` answered with `HostReply::ModalDone`).
//! Damage formulas come from `pal_core::battle` (shared with the legacy runtime).

mod actions;
mod flow;
mod formulas;

use super::{ms_to_ticks, BattleOutcome, Game, HostCmd};
use crate::script::{LabelId, ScriptPos, NO_LABEL};
use formulas::{
    calc_hero_attack_hits, sdlpal_calc_magic_damage, sdlpal_confused_enemy_hit,
    sdlpal_coop_magic_damage, sdlpal_enemy_action_dexterity, sdlpal_enemy_dexterity,
    sdlpal_enemy_flee_def, sdlpal_enemy_magic_hit, sdlpal_enemy_physical_damage, sdlpal_flee_check,
    sdlpal_hero_action_dexterity, sdlpal_hero_attack_all_hit, sdlpal_hero_attack_mate,
    sdlpal_hero_physical_hit, sdlpal_is_player_dying, sdlpal_is_player_healthy,
    sdlpal_sort_action_queue, ActionActor, ActionSlot, HeroSpeedKind, ATTACK_ALL_ORDER,
};
use std::collections::BTreeMap;

// SDLPAL 9 battle status indices (`palcommon.h` STATUS enum)
const STATUS_CONFUSED: u16 = 0;
const STATUS_PARALYZED: u16 = 1;
const STATUS_SLEEP: u16 = 2;
const STATUS_SILENCE: u16 = 3;
const STATUS_PUPPET: u16 = 4;
const STATUS_BRAVERY: u16 = 5;
const STATUS_PROTECT: u16 = 6;
#[allow(dead_code)]
const STATUS_HASTE: u16 = 7;
const STATUS_DUAL_ATTACK: u16 = 8;

/// Exact frame counts for all 55 1995 DOS PAL1 `FIRE.MKF` effects (`graphics/fire/fire_000..054.json`).
pub(super) const fn fire_effect_frame_count(fire_id: i32) -> i32 {
    match fire_id {
        0 => 8, 1 => 7, 2 => 16, 3 => 8, 4 => 5, 5 => 26, 6 => 12, 7 => 16, 8 => 13, 9 => 6,
        10 => 10, 11 => 14, 12 => 15, 13 => 8, 14 => 8, 15 => 16, 16 => 8, 17 => 13, 18 => 12,
        19 => 3, 20 => 6, 21 => 33, 22 => 11, 23 => 22, 24 => 7, 25 => 20, 26 => 31, 27 => 20,
        28 => 24, 29 => 24, 30 => 36, 31 => 8, 32 => 16, 33 => 38, 34 => 11, 35 => 15, 36 => 20,
        37 => 25, 38 => 9, 39 => 40, 40 => 17, 41 => 24, 42 => 38, 43 => 6, 44 => 16, 45 => 7,
        46 => 10, 47 => 10, 48 => 9, 49 => 8, 50 => 7, 51 => 6, 52 => 8, 53 => 16, 54 => 15,
        _ => 0,
    }
}

/// Authentic 1995 DOS PAL1 `DATA.MKF` chunk 13 (`ENEMYPOS[slot][count - 1]`).
pub const ENEMY_POS: [[(i32, i32); 5]; 5] = [
    [(100, 110), (70, 130), (70, 140), (70, 140), (70, 140)],
    [(0, 0), (140, 106), (100, 110), (100, 110), (100, 110)],
    [(0, 0), (0, 0), (160, 100), (160, 100), (160, 100)],
    [(0, 0), (0, 0), (0, 0), (50, 100), (30, 110)],
    [(0, 0), (0, 0), (0, 0), (0, 0), (90, 80)],
];

pub(crate) fn enemy_slot_pos(count: usize, slot: usize) -> (i32, i32) {
    ENEMY_POS[slot.min(4)][count.clamp(1, 5) - 1]
}

/// Authentic SDLPAL `g_rgPlayerPos[3][3][2]` (`battle.c:27-31`):
/// indexed by `[count - 1][slot]`.
const HERO_POS: [[(i32, i32); 3]; 3] = [
    [(240, 170), (240, 170), (240, 170)], // 1 player
    [(200, 176), (256, 152), (256, 152)], // 2 players
    [(180, 180), (234, 170), (270, 146)], // 3 players
];

pub(crate) fn hero_slot_pos(count: usize, slot: usize) -> (i32, i32) {
    HERO_POS[count.clamp(1, 3) - 1][slot.min(2)]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EnemyPose {
    #[default]
    Idle,
    Attack,
    Magic,
    Hurt,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeroPose {
    #[default]
    Idle,
    Defend,
    Hurt,
    CastPrep,
    CastRelease,
    AttackPrep,
    AttackLunge,
    AttackSlash,
}

#[derive(Clone, Debug, Default)]
pub struct BattleEnemy {
    pub enemy_id: u16,
    pub obj_id: i32,
    pub sprite_id: u16,
    pub idle_frames: i32,
    pub magic_frames: i32,
    pub attack_frames: i32,
    pub idle_anim_speed: i32,
    pub act_wait_frames: i32,
    pub name: String,
    pub name_hant: String,
    pub hp: i32,
    pub max_hp: i32,
    pub level: i32,
    pub raw_dexterity: i32,
    pub attack: i32,
    pub magic_power: i32,
    pub defense: i32,
    pub resist_phys: i32,
    pub resist_elem: [i32; 5],
    pub resist_poison: i32,
    pub resist_sorcery: i32,
    pub collect_value: i32,
    pub magic_id: u16,
    pub magic_rate: i32,
    pub dual_move: i32,
    pub attack_equiv_item: u16,
    pub attack_equiv_rate: i32,
    pub exp: i32,
    pub cash: i32,
    pub is_boss: bool,
    pub steal_item: u16,
    pub steal_count: i32,
    pub sfx_attack: i32,
    pub sfx_magic: i32,
    pub sfx_death: i32,
    pub script_pre_turn: ScriptPos,
    pub script_in_turn: ScriptPos,
    pub script_post_battle: LabelId,
    pub poisons: Vec<u16>,
    pub poison_pos: BTreeMap<u16, ScriptPos>,
    pub statuses: BTreeMap<u16, i32>,
    pub selected_magic: u16,
    pub x: i32,
    pub y: i32,
    /// Authentic DOS `ENEMY.wYPosOffset` applied downward to `base_y` so tall bosses fit cleanly.
    pub y_offset: i32,
    /// Monotonic spawn generation so mid-round summons never inherit a dead slot's pending turn.
    pub spawn_gen: u32,
    pub lunge: (i32, i32),
    pub flash: i32,
    pub pose: EnemyPose,
    pub pose_ticks: u16,
    pub death_fade: u8,
    /// Whether this enemy's EXP/cash has already been banked into `BattleCtx` on KO (`fight.c:753-754`).
    pub reward_collected: bool,
}

#[derive(Clone, Debug, Default)]
pub struct BattleHero {
    pub role: usize,
    pub defending: bool,
    pub x: i32,
    pub y: i32,
    pub lunge: (i32, i32),
    pub flash: i32,
    /// Remaining 50 Hz ticks of SDLPAL `iColorShift = 1..=10` summon cast-prep brighten (`fight.c:3120-3128`).
    pub color_shift_ticks: i32,
    pub pose: HeroPose,
    pub pose_ticks: u16,
    pub atb_pct: u8,
}

/// Bit flag OR'd into `BattleCmd::ItemTarget::target` to force throwing a dual-flag
/// (`usable && throwable`) item at an enemy target (`fight.c:4390-4400`).
pub const THROW_TARGET_FLAG: usize = 0x10000;

/// Encode an enemy target index as an explicit Throw action for dual-flag items.
pub const fn encode_throw_target(target: usize) -> usize {
    target | THROW_TARGET_FLAG
}

pub(super) const fn decode_throw_target(target: usize) -> (bool, usize) {
    ((target & THROW_TARGET_FLAG) != 0, target & !THROW_TARGET_FLAG)
}

/// Player battle command (from the battle HUD).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BattleCmd {
    Attack { target: usize },
    Magic { magic: u16, target: usize },
    Coop { target: usize },
    Item { item: u16 },
    ItemTarget { item: u16, target: usize },
    Defend,
    Flee,
    Auto,
}

/// Localized status name for SDLPAL battle status IDs (0..=8) and poison sentinel (99).
pub fn status_display_name(status_id: u16, lang: crate::Language) -> &'static str {
    match (status_id, lang) {
        (0, crate::Language::En) => "confused",
        (0, crate::Language::ZhHant) => "混亂",
        (0, _) => "混乱",
        (1, crate::Language::En) => "paralyzed",
        (1, crate::Language::ZhHant) => "定身",
        (1, _) => "定身",
        (2, crate::Language::En) => "sleep",
        (2, crate::Language::ZhHant) => "昏睡",
        (2, _) => "昏睡",
        (3, crate::Language::En) => "silence",
        (3, crate::Language::ZhHant) => "封魔",
        (3, _) => "封魔",
        (4, crate::Language::En) => "puppet",
        (4, crate::Language::ZhHant) => "傀儡",
        (4, _) => "傀儡",
        (5, crate::Language::En) => "bravery",
        (5, crate::Language::ZhHant) => "天罡",
        (5, _) => "天罡",
        (6, crate::Language::En) => "protect",
        (6, crate::Language::ZhHant) => "金剛",
        (6, _) => "金刚",
        (7, crate::Language::En) => "haste",
        (7, crate::Language::ZhHant) => "仙風",
        (7, _) => "仙风",
        (8, crate::Language::En) => "dual_attack",
        (8, crate::Language::ZhHant) => "醉仙",
        (8, _) => "醉仙",
        (99, crate::Language::En) => "poison",
        (99, _) => "中毒",
        _ => "status",
    }
}

/// Structured battle feedback entry emitted alongside floating damage/heal numbers and spell banners (#219).
#[derive(Clone, Debug)]
pub struct BattleFeedEntry {
    pub tick: u32,
    pub actor: String,
    pub action: String,
    pub name: String,
    pub target: String,
    pub value: Option<i32>,
    pub kind: String,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct FloatText {
    pub x: i32,
    pub y: i32,
    pub text: String,
    pub color: [u8; 3],
    pub age: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct FireAnim {
    pub fire_id: u16,
    pub frame: u16,
    pub x: i32,
    pub y: i32,
    pub target_all: bool,
    pub target_enemy: bool,
    pub is_summon: bool,
    pub summon_sprite: Option<u16>,
    pub summon_x_offset: i32,
    pub summon_y_offset: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    RoundStart,
    PreTurn(usize),
    Command(usize),
    /// Unified dexterity-sorted `PAL_CLASSIC` interleaved hero/enemy action queue (#255).
    ActQueue(usize, u8),
    PostBattle(usize),
    Rewards,
    AwaitVictoryAck,
    Finish,
}

#[derive(Clone, Debug)]
pub struct BattleCtx {
    pub enemies: Vec<BattleEnemy>,
    pub heroes: Vec<BattleHero>,
    pub current_target_enemy: usize,
    pub is_enemy_turn: bool,
    pub active: bool,
    pub can_flee: bool,
    pub outcome: Option<BattleOutcome>,
    /// True when `0x0089` (`battle_set_result`) requested immediate battle termination.
    pub script_result_pending: bool,
    pub auto_next: bool,
    /// Authentic SDLPAL `gpGlobals->fAutoBattle` set by `0x008A` before `battle_start`.
    /// Runs the entire battle automatically (auto-magic/attack, 0 MP cost, non-cancellable).
    pub scripted_auto_battle: bool,
    pub hidden_roles: Vec<i32>,
    /// Remaining rounds the party is hidden from enemy attacks (SDLPAL `battle_hide_role` / 隐蛊, #215).
    pub party_hidden_turns: i32,
    pub magic_cast_anim: i32,
    pub base_magic_dmg_override: Option<i32>,
    pub fbp_id: i32,
    /// Saved `world.screen_wave` before entering battle (`SDLPAL battle.c:1543,1839`).
    pub prev_screen_wave: i32,
    pub active_hero: usize,
    pub float_texts: Vec<FloatText>,
    /// Bounded structured battle action/damage/heal/miss/steal feed for Text Mode (#219).
    pub feed: Vec<BattleFeedEntry>,
    pub feed_total: u64,
    pub(crate) cur_actor: String,
    pub(crate) cur_action: String,
    pub(crate) cur_skill: String,
    pub fire: Option<FireAnim>,
    pub anim_tick: u32,
    /// Hero index currently being asked for a command (`None` when not prompting).
    pub prompting: Option<usize>,
    /// Active spell/skill name banner shown at top-center (authentic SDLPAL battle scroll banner).
    pub spell_banner: Option<String>,
    pub spell_banner_ticks: u16,
    /// Subtle backdrop dimming during spell casting.
    pub dim_bg: bool,
    /// Transient battle screen-shake ticks & intensity (purely visual).
    pub shake_ticks: u16,
    pub shake_level: u8,
    /// Visual wind knockback parameter set by opcode `0x006B` (`g_Battle.iBlow`).
    pub blow: i32,
    /// Battle background low-nibble palette shift (`g_Battle.sBackgroundColorShift`, `battle.c:59-77`).
    pub bg_color_shift: i32,
    enemy_fire_ticks: u16,
    field_elem: [i32; 5],
    phase: Phase,
    actions: Vec<(usize, BattleCmd)>,
    action_queue: Vec<ActionSlot>,
    this_turn_coop: bool,
    pub(super) coop_contributors: Vec<usize>,
    pub(super) enemy_casting_magic: Option<u16>,
    /// Incrementally accumulated EXP/cash as enemies die (`fight.c:753-754`), preserved across summons.
    pub exp_gained: i32,
    pub cash_gained: i32,
    /// Per-role 7-stat hidden EXP action counts accumulated during this battle (`battle.c:1208-1277`).
    /// Order: `[0=Health, 1=Magic, 2=Attack, 3=MagicPower, 4=Defense, 5=Dexterity, 6=Flee]`.
    pub(super) hidden_exp_counts: BTreeMap<usize, [u32; 7]>,
    pending_cmd: Option<BattleCmd>,
    auto_repeat: bool,
    sleep: u32,
    victory_ack: bool,
    enemy_target: usize,
    /// True for DOS `ENEMYTEAM` slots encoded as `-1` (`0xFFFF`): unavailable to `enemy_summon` (`0x009E`).
    pub slot_locked: [bool; 5],
    /// Monotonic counter assigned to newly spawned/summoned enemies.
    next_spawn_gen: u32,
    /// Snapshot of each enemy slot's `spawn_gen` taken at `build_action_queue`.
    round_enemy_gen: [u32; 5],
    /// Script requested by the battle flow; the foreground runner executes it as a nested frame.
    pub(crate) script_request: Option<(ScriptPos, super::vm::Caller)>,
    pub(crate) script_running: bool,
}

impl Default for BattleCtx {
    fn default() -> Self {
        Self {
            enemies: Vec::new(),
            heroes: Vec::new(),
            current_target_enemy: 0,
            is_enemy_turn: false,
            active: false,
            can_flee: true,
            outcome: None,
            script_result_pending: false,
            auto_next: false,
            scripted_auto_battle: false,
            hidden_roles: Vec::new(),
            party_hidden_turns: 0,
            magic_cast_anim: 0,
            base_magic_dmg_override: None,
            fbp_id: 0,
            prev_screen_wave: 0,
            active_hero: 0,
            float_texts: Vec::new(),
            feed: Vec::new(),
            feed_total: 0,
            cur_actor: String::new(),
            cur_action: String::new(),
            cur_skill: String::new(),
            fire: None,
            anim_tick: 0,
            prompting: None,
            spell_banner: None,
            spell_banner_ticks: 0,
            dim_bg: false,
            shake_ticks: 0,
            shake_level: 0,
            blow: 0,
            bg_color_shift: 0,
            enemy_fire_ticks: 0,
            field_elem: [0; 5],
            phase: Phase::RoundStart,
            actions: Vec::new(),
            action_queue: Vec::new(),
            this_turn_coop: false,
            coop_contributors: Vec::new(),
            enemy_casting_magic: None,
            exp_gained: 0,
            cash_gained: 0,
            hidden_exp_counts: BTreeMap::new(),
            pending_cmd: None,
            auto_repeat: false,
            sleep: 0,
            victory_ack: false,
            enemy_target: 0,
            slot_locked: [false; 5],
            next_spawn_gen: 0,
            round_enemy_gen: [0; 5],
            script_request: None,
            script_running: false,
        }
    }
}

impl BattleCtx {
    fn first_alive_enemy(&self) -> Option<usize> {
        self.enemies.iter().position(|e| e.hp > 0)
    }

    fn all_enemies_dead(&self) -> bool {
        self.enemies.iter().all(|e| e.hp <= 0)
    }

    /// SDLPAL `fight.c:753-754`: bank EXP & cash from any newly KO'd enemies immediately so
    /// summoned enemies overwriting dead slots never lose rewards. Returns `true` if at least one
    /// newly KO'd enemy was collected (used to trigger `PAL_BattleFadeScene()` per `fight.c:888-894`).
    pub(crate) fn collect_dead_enemy_rewards(&mut self) -> bool {
        let mut any = false;
        for e in &mut self.enemies {
            if e.hp <= 0 && !e.reward_collected {
                e.reward_collected = true;
                self.exp_gained = self.exp_gained.saturating_add(e.exp.max(0));
                self.cash_gained = self.cash_gained.saturating_add(e.cash.max(0));
                any = true;
            }
        }
        any
    }

    pub(super) fn add_hidden_exp_count(&mut self, role: usize, stat_idx: usize, delta: u32) {
        if stat_idx < 7 && delta > 0 {
            let entry = self.hidden_exp_counts.entry(role).or_insert([0; 7]);
            entry[stat_idx] = entry[stat_idx].saturating_add(delta);
        }
    }

    pub(crate) fn push_feed(
        &mut self,
        actor: impl Into<String>,
        action: impl Into<String>,
        name: impl Into<String>,
        target: impl Into<String>,
        value: Option<i32>,
        kind: impl Into<String>,
        text: impl Into<String>,
    ) {
        self.feed_total += 1;
        self.feed.push(BattleFeedEntry {
            tick: self.anim_tick,
            actor: actor.into(),
            action: action.into(),
            name: name.into(),
            target: target.into(),
            value,
            kind: kind.into(),
            text: text.into(),
        });
        if self.feed.len() > 128 {
            let drop_n = self.feed.len() - 128;
            self.feed.drain(0..drop_n);
        }
    }

    pub(crate) fn set_banner(&mut self, actor: impl Into<String>, action: &str, name: impl Into<String>, ticks: u16) {
        let actor_s = actor.into();
        let name_s = name.into();
        self.cur_actor = actor_s.clone();
        self.cur_action = action.to_string();
        self.cur_skill = name_s.clone();
        if !name_s.is_empty() {
            self.spell_banner = Some(name_s.clone());
            self.spell_banner_ticks = ticks;
            self.push_feed(actor_s, action, name_s.clone(), "", None, "cast", name_s);
        }
    }

    pub(crate) fn float(&mut self, x: i32, y: i32, text: String, color: [u8; 3]) {
        // Infer structured kind/value/target from the floating text for Battle Feed parity (#219).
        let (kind, value) = if let Some(rest) = text.strip_prefix('-') {
            if let Ok(v) = rest.trim().parse::<i32>() {
                ("dmg", Some(v))
            } else {
                ("info", None)
            }
        } else if let Some(rest) = text.strip_prefix('+') {
            if let Ok(v) = rest.trim().parse::<i32>() {
                ("heal", Some(v))
            } else {
                ("info", None)
            }
        } else if text.contains("MISS")
            || text.contains("闪避")
            || text.contains("閃避")
            || text.contains("未发现")
            || text.contains("未發現")
            || text == "Hidden"
        {
            ("miss", None)
        } else if text.contains("偷") || text.contains("Steal") || text.contains("Stole") {
            ("steal", None)
        } else if text == "防御" || text == "防禦" || text == "Defend" {
            ("defend", None)
        } else {
            ("info", None)
        };
        let target = self
            .enemies
            .iter()
            .enumerate()
            .map(|(i, e)| ((e.x - x).abs() + (e.y - 30 - y).abs(), format!("enemy#{i}:{}", e.name)))
            .chain(self.heroes.iter().enumerate().map(|(i, h)| {
                ((h.x - x).abs() + (h.y - 30 - y).abs(), format!("hero#{i}"))
            }))
            .min_by_key(|(d, _)| *d)
            .filter(|(d, _)| *d <= 48)
            .map(|(_, label)| label)
            .unwrap_or_default();
        let actor = self.cur_actor.clone();
        let action = if self.cur_action.is_empty() {
            kind.to_string()
        } else {
            self.cur_action.clone()
        };
        let skill = self.cur_skill.clone();
        self.push_feed(actor, action, skill, target, value, kind, text.clone());
        self.float_texts.push(FloatText { x, y, text, color, age: 0 });
    }

    /// Whether auto-battle (围攻) is currently enabled.
    pub fn is_auto_repeat(&self) -> bool {
        self.auto_repeat || self.scripted_auto_battle
    }
}

const GOLD: [u8; 3] = [0xff, 0xd1, 0x66];
const GREEN: [u8; 3] = [0x69, 0xf0, 0xae];
const CYAN: [u8; 3] = [0x8b, 0xe9, 0xfd];
const BLUE: [u8; 3] = [0x70, 0xd6, 0xff];

impl Game {
    #[cfg(test)]
    pub(crate) fn battle_enemy_template(&mut self, enemy_id: u16, slot: usize) -> BattleEnemy {
        self.battle_enemy_template_with_obj(enemy_id, slot, 5, 0)
    }

    pub(crate) fn battle_enemy_template_with_obj(
        &mut self,
        enemy_id: u16,
        slot: usize,
        team_count: usize,
        obj_id: i32,
    ) -> BattleEnemy {
        let (x, base_y) = enemy_slot_pos(team_count, slot);
        let d = self.data.enemies.get(&enemy_id).cloned();
        let mut e = BattleEnemy {
            enemy_id,
            obj_id,
            sprite_id: enemy_id,
            x,
            y: base_y,
            y_offset: 0,
            resist_elem: [5; 5],
            death_fade: 255,
            ..Default::default()
        };
        match d {
            Some(d) => {
                let hp = if d.hp != 0 { d.hp } else { 50 };
                e.sprite_id = d.abc_sprite_id;
                e.y_offset = d.y_offset;
                e.y = base_y + d.y_offset;
                e.idle_frames = d.idle_frames;
                e.magic_frames = d.magic_frames;
                e.attack_frames = d.attack_frames;
                e.idle_anim_speed = d.idle_anim_speed;
                e.act_wait_frames = d.act_wait_frames;
                e.name = d.name.clone();
                e.name_hant = d.name_hant.clone();
                e.max_hp = hp.max(12);
                e.hp = e.max_hp;
                e.level = d.level;
                e.raw_dexterity = d.dexterity;
                e.attack = d.effective(d.attack, 1);
                e.magic_power = d.effective(d.magic_power, 0);
                e.defense = d.effective_defense();
                e.resist_phys = d.resist_phys;
                e.resist_poison = d.resist_poison;
                e.resist_sorcery = d.sorcery_resist();
                e.collect_value = d.collect_value;
                e.magic_id = d.magic_id;
                e.magic_rate = d.magic_rate;
                e.dual_move = d.dual_move;
                e.attack_equiv_item = d.attack_equiv_item;
                e.attack_equiv_rate = d.attack_equiv_rate;
                for (dst, &v) in e.resist_elem.iter_mut().zip(&d.resist_elem) {
                    *dst = v;
                }
                e.exp = d.exp;
                e.cash = d.cash;
                e.is_boss = d.is_boss();
                e.steal_item = d.steal_item;
                e.steal_count = d.steal_count;
                e.sfx_attack = d.sfx_attack;
                e.sfx_magic = d.sfx_magic;
                e.sfx_death = d.sfx_death;
                // Respect runtime `object_set_script` overrides for this enemy object (#185).
                let pre_lbl = if obj_id > 0 {
                    if let Some(&ov) = self.world.object_scripts.get(&obj_id) {
                        ov
                    } else {
                        self.prog.intern(&d.script_pre_turn)
                    }
                } else {
                    self.prog.intern(&d.script_pre_turn)
                };
                e.script_pre_turn = if pre_lbl != NO_LABEL { ScriptPos::new(pre_lbl, 0) } else { ScriptPos::NONE };
                let in_lbl = self.prog.intern(&d.script_in_turn);
                e.script_in_turn = if in_lbl != NO_LABEL { ScriptPos::new(in_lbl, 0) } else { ScriptPos::NONE };
                e.script_post_battle = self.prog.intern(&d.script_post_battle);
            }
            None => {
                e.name = "妖怪".into();
                e.max_hp = 60;
                e.hp = 60;
                e.attack = 24;
                e.defense = 14;
                e.exp = 18;
                e.cash = 35;
                e.resist_phys = 2;
            }
        }
        e
    }

    /// Set up a battle against enemy team `team` (legacy `BattleEngine.runBattle` prologue).
    pub(crate) fn battle_begin(&mut self, team: i32, can_flee: bool) {
        // Hidden pre-battle autosave slot (never exposed in the player's Save/Load menu).
        // Preserve the clean pre-event snapshot if already captured before a scripted boss event.
        if self.pre_battle_save.is_none()
            || matches!(
                self.fg.as_ref().map(|t| t.kind),
                Some(super::vm::FgKind::Battle(_))
            )
        {
            self.pre_battle_save = Some(self.save_json("pre_battle_autosave", "auto"));
        }
        self.record_auto_checkpoint("battle", false);
        let team_doc = self.data.teams.get(&(team.max(0) as u16)).cloned();
        let slots_raw: Option<[i32; 5]> = team_doc
            .as_ref()
            .and_then(|t| t.get("slots_raw"))
            .and_then(|v| v.as_array())
            .filter(|a| a.len() >= 5)
            .map(|a| {
                let mut arr = [-1i32; 5];
                for i in 0..5 {
                    arr[i] = a[i].as_i64().unwrap_or(-1) as i32;
                }
                arr
            });
        let members: Vec<(i32, u16)> = team_doc
            .as_ref()
            .and_then(|t| t.get("members"))
            .and_then(|m| m.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        let eid = m.get("enemy_id").and_then(|v| v.as_u64())? as u16;
                        let oid = m.get("obj_id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                        Some((oid, eid))
                    })
                    .collect()
            })
            .filter(|v: &Vec<(i32, u16)>| !v.is_empty())
            .unwrap_or_else(|| vec![(0, 1)]);
        let bf = self.data.battlefields.get(&(self.world.battlefield_id.max(0) as u16)).cloned();
        let prev_screen_wave = self.world.screen_wave;
        self.world.screen_wave = bf
            .as_ref()
            .and_then(|b| b.get("screen_wave"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32;
        let scripted_auto_battle = std::mem::take(&mut self.vmc.pending_auto_battle);
        let mut ctx = BattleCtx {
            fbp_id: bf.as_ref().and_then(|b| b.get("fbp_id")).and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            prev_screen_wave,
            active: true,
            can_flee,
            scripted_auto_battle,
            ..Default::default()
        };
        if let Some(fe) = bf.as_ref().and_then(|b| b.get("elem_effect")).and_then(|v| v.as_array()) {
            for (dst, v) in ctx.field_elem.iter_mut().zip(fe) {
                *dst = v.as_i64().unwrap_or(0) as i32;
            }
        }
        // Authentic 1995 DOS PAL1 `ENEMYTEAM` semantics:
        //   slot > 0  -> active enemy object at exact slot index
        //   slot == 0 -> empty slot reserved for mid-battle `enemy_summon` (`0x009E`)
        //   slot < 0  -> locked/non-existent slot (`0xFFFF`); sets `wMaxEnemyIndex`
        if let Some(raw) = slots_raw.filter(|r| r.iter().any(|&v| v > 0)) {
            let max_idx = raw.iter().rposition(|&v| v >= 0).unwrap_or(0);
            let team_count = max_idx + 1;
            for i in 0..5 {
                ctx.slot_locked[i] = raw[i] < 0;
            }
            for slot in 0..=max_idx {
                let oid = raw[slot];
                if oid > 0 {
                    let eid = self.data.resolve_enemy_id(oid);
                    let mut e = self.battle_enemy_template_with_obj(eid, slot, team_count, oid);
                    ctx.next_spawn_gen += 1;
                    e.spawn_gen = ctx.next_spawn_gen;
                    ctx.enemies.push(e);
                } else {
                    let (x, y) = enemy_slot_pos(team_count, slot);
                    ctx.enemies.push(BattleEnemy {
                        x,
                        y,
                        hp: 0,
                        death_fade: 0,
                        reward_collected: true,
                        ..Default::default()
                    });
                }
            }
        } else {
            let team_count = members.len().clamp(1, 5);
            for (slot, (oid, id)) in members.into_iter().take(5).enumerate() {
                let mut e = self.battle_enemy_template_with_obj(id, slot, team_count, oid);
                ctx.next_spawn_gen += 1;
                e.spawn_gen = ctx.next_spawn_gen;
                ctx.enemies.push(e);
            }
        }
        let party_count = self.world.party.len().clamp(1, 3);
        for (idx, m) in self.world.party.iter().take(3).enumerate() {
            let rid = m.role_id as usize;
            // Authentic SDLPAL `PAL_StartBattle` (`battle.c:1553-1561`):
            // revive any 0-HP party member to 1 HP and clear `STATUS_PUPPET`.
            if let Some(r) = self.world.roles.get_mut(rid) {
                if r.hp <= 0 {
                    r.hp = 1;
                    r.statuses.remove(&STATUS_PUPPET);
                }
            }
            let (x, y) = hero_slot_pos(party_count, idx);
            ctx.heroes.push(BattleHero { role: rid, x, y, ..Default::default() });
        }
        let track = if self.world.battle_music_track != 0 { self.world.battle_music_track } else { 4 };
        self.emit(HostCmd::PlayMusic { track, looped: true });
        self.emit(HostCmd::BattleStarted);
        self.battle = Some(ctx);
    }

    /// Feed the player's command for the hero currently being prompted.
    pub fn battle_command(&mut self, cmd: BattleCmd) -> bool {
        match &mut self.battle {
            Some(b) if b.prompting.is_some() => {
                b.pending_cmd = Some(cmd);
                b.prompting = None;
                self.recorder
                    .push(self.tick_count, super::ReplayEvent::from_battle_cmd(cmd));
                true
            }
            _ => false,
        }
    }

    /// True while the battle is in command selection (`PreTurn` / `Command`) for the current round.
    pub fn battle_selecting_actions(&self) -> bool {
        self.battle
            .as_ref()
            .is_some_and(|b| matches!(b.phase, Phase::PreTurn(_) | Phase::Command(_)))
    }

    pub(crate) fn battle_victory_ack(&mut self) {
        if let Some(b) = &mut self.battle {
            b.victory_ack = true;
        }
    }

    /// Cancel auto-battle (围攻) so the player regains manual control on the next prompt.
    /// Scripted `fAutoBattle` (`0x008A`, e.g. Stone Elder) cannot be cancelled.
    pub fn battle_cancel_auto(&mut self) -> bool {
        if let Some(b) = &mut self.battle {
            if b.scripted_auto_battle {
                return false;
            }
            if b.auto_repeat {
                b.auto_repeat = false;
                self.recorder
                    .push(self.tick_count, super::ReplayEvent::BattleCancelAuto);
                return true;
            }
        }
        false
    }

    /// Classic SDLPAL `Esc` undo (`uibattle.c:1171-1265`): while prompting hero `h > 0`,
    /// revert to the previous alive, non-incapacitated, non-confused hero to re-select their command.
    pub fn battle_cancel_prev_hero(&mut self) -> bool {
        let prev_h = {
            let Some(b) = self.battle.as_ref() else {
                return false;
            };
            let Some(cur_h) = b.prompting else {
                return false;
            };
            (0..cur_h)
                .rev()
                .find(|&hi| self.hero_can_prompt(b.heroes[hi].role))
        };
        let Some(prev_h) = prev_h else {
            return false;
        };
        {
            let b = self.battle.as_mut().unwrap();
            b.actions.retain(|(hi, _)| *hi < prev_h);
            b.pending_cmd = None;
            b.active_hero = prev_h;
            b.prompting = Some(prev_h);
            b.phase = Phase::Command(prev_h);
        }
        self.emit(HostCmd::BattlePrompt { hero: prev_h });
        true
    }

    pub(super) fn hero_can_prompt(&self, role: usize) -> bool {
        self.world
            .roles
            .get(role)
            .map(|r| {
                let incap = r.statuses.get(&STATUS_SLEEP).copied().unwrap_or(0) > 0
                    || r.statuses.get(&STATUS_PARALYZED).copied().unwrap_or(0) > 0;
                let confused = r.statuses.get(&STATUS_CONFUSED).copied().unwrap_or(0) > 0;
                r.hp > 0 && !incap && !confused
            })
            .unwrap_or(false)
    }

    /// Spawn an enemy mid-battle (`enemy_summon`, respecting DOS `-1` locked slots).
    #[allow(dead_code)]
    pub(crate) fn battle_summon(&mut self, enemy_id: u16) -> Option<usize> {
        self.battle_summon_inner(enemy_id, true)
    }

    /// Spawn an enemy mid-battle (`0x009E` `enemy_summon` passes `respect_locks = true`;
    /// `0x009C` `enemy_clone` passes `respect_locks = false` so solo slimes with `-1` slots can split).
    pub(crate) fn battle_summon_inner(&mut self, enemy_id: u16, respect_locks: bool) -> Option<usize> {
        if let Some(b) = self.battle.as_mut() {
            b.collect_dead_enemy_rewards();
        }
        let (slot, new_count) = {
            let b = self.battle.as_ref()?;
            let empty_idx = b
                .enemies
                .iter()
                .enumerate()
                .position(|(i, e)| {
                    e.hp <= 0 && e.death_fade == 0 && (!respect_locks || !b.slot_locked[i])
                })
                .or_else(|| {
                    b.enemies.iter().enumerate().position(|(i, e)| {
                        e.hp <= 0 && (!respect_locks || !b.slot_locked[i])
                    })
                });
            // Preserve authentic DOS behavior: if all unlocked existing slots are occupied,
            // only expand into a new index when allowed (fallback teams or `enemy_clone`).
            let slot = if let Some(s) = empty_idx {
                s
            } else if b.enemies.len() < 5 && (!respect_locks || !b.slot_locked[b.enemies.len()]) {
                b.enemies.len()
            } else {
                return None;
            };
            let new_count = (slot + 1).max(b.enemies.len());
            (slot, new_count)
        };
        let mut e = self.battle_enemy_template_with_obj(enemy_id, slot, new_count, 0);
        let b = self.battle.as_mut().unwrap();
        b.next_spawn_gen += 1;
        e.spawn_gen = b.next_spawn_gen;
        let grew = slot >= b.enemies.len();
        if grew {
            while b.enemies.len() < slot {
                let idx = b.enemies.len();
                let (x, y) = enemy_slot_pos(new_count, idx);
                b.enemies.push(BattleEnemy {
                    x,
                    y,
                    hp: 0,
                    death_fade: 0,
                    reward_collected: true,
                    ..Default::default()
                });
            }
            b.enemies.push(e);
            // Re-seat existing enemies to the expanded `ENEMYPOS[slot][new_count - 1]` layout.
            for (idx, existing) in b.enemies.iter_mut().enumerate() {
                let (x, by) = enemy_slot_pos(new_count, idx);
                existing.x = x;
                existing.y = by + existing.y_offset;
            }
        } else {
            b.enemies[slot] = e;
        }
        Some(slot)
    }

    fn role_alive(&self, role: usize) -> bool {
        self.world.roles.get(role).map(|r| r.hp > 0).unwrap_or(false)
    }

    pub(super) fn role_healthy(&self, role: usize) -> bool {
        self.world
            .roles
            .get(role)
            .map(|r| {
                let bad = r.statuses.get(&STATUS_SLEEP).copied().unwrap_or(0) > 0
                    || r.statuses.get(&STATUS_CONFUSED).copied().unwrap_or(0) > 0
                    || r.statuses.get(&STATUS_SILENCE).copied().unwrap_or(0) > 0
                    || r.statuses.get(&STATUS_PARALYZED).copied().unwrap_or(0) > 0
                    || r.statuses.get(&STATUS_PUPPET).copied().unwrap_or(0) > 0;
                sdlpal_is_player_healthy(r.hp, r.max_hp, bad)
            })
            .unwrap_or(false)
    }

    pub(super) fn battle_coop_contributors(&self) -> Vec<usize> {
        let Some(b) = self.battle.as_ref() else {
            return Vec::new();
        };
        (0..b.heroes.len())
            .filter(|&i| self.role_healthy(b.heroes[i].role))
            .collect()
    }


    pub fn battle_awaiting_ack(&self) -> bool {
        self.battle.as_ref().map(|b| b.phase == Phase::AwaitVictoryAck).unwrap_or(false)
    }
}

#[cfg(test)]
mod batch_a_parity_tests {
    use super::*;
    use crate::game::data::{EnemyDef, GameData, ItemDef, MagicDef, PoisonDef, RoleDef, ShopDef, ShopEntry, StatBlock};
    use crate::game::world::PartyMember;
    use crate::game::TickInput;
    use serde_json::json;

    fn make_game() -> Game {
        let mut data = GameData::default();
        data.roles = vec![
            RoleDef {
                role_id: 0,
                name: "李逍遥".into(),
                battle_sprite_f: 0,
                level: 10,
                max_hp: 200,
                max_mp: 100,
                hp: 200,
                mp: 100,
                stats: StatBlock { attack: 100, magic_power: 80, defense: 40, dexterity: 50, flee: 40 },
                coop_magic: 400,
                ..Default::default()
            },
            RoleDef {
                role_id: 1,
                name: "赵灵儿".into(),
                battle_sprite_f: 1,
                level: 10,
                max_hp: 180,
                max_mp: 150,
                hp: 180,
                mp: 150,
                stats: StatBlock { attack: 60, magic_power: 120, defense: 35, dexterity: 45, flee: 30 },
                coop_magic: 400,
                ..Default::default()
            },
        ];
        data.poisons.insert(551, PoisonDef { id: 551, name: "赤毒".into(), poison_level: 1, ..Default::default() });
        data.poisons.insert(563, PoisonDef { id: 563, name: "HP回补".into(), poison_level: 99, ..Default::default() });
        data.poisons.insert(564, PoisonDef { id: 564, name: "MP回补".into(), poison_level: 99, ..Default::default() });
        data.shops.insert(
            0,
            ShopDef {
                shop_id: 0,
                items: (1..=9).map(|i| ShopEntry { item_id: 100 + i }).collect(),
            },
        );
        let mut g = Game::new(data);
        g.start_new_game(42);
        g.abort_foreground();
        g.world.party = vec![
            PartyMember { role_id: 0, ..Default::default() },
            PartyMember { role_id: 1, ..Default::default() },
        ];
        g
    }

    fn load_scripts(g: &mut Game, scripts: serde_json::Value) {
        for (k, v) in scripts.as_object().unwrap() {
            g.prog.load_block(k, v).unwrap();
        }
    }

    fn run_script_sync(g: &mut Game, label: &str) {
        assert!(g.run_script(label, 0), "run_script({label}) must start");
        let inp = TickInput::default();
        for _ in 0..64 {
            if g.fg.is_none() {
                break;
            }
            g.tick(&inp);
        }
    }

    #[test]
    fn p0_1_equip_effects_attack_all_dual_attack_sprite_and_gourd_ornament() {
        let mut g = make_game();
        load_scripts(
            &mut g,
            json!({
                "eq_whip": [
                    { "op": "equip_item", "args": [14, 163] },
                    { "op": "role_set_attr_equip", "args": [14, 17, 20] },
                    { "op": "role_set_attr", "args": [4, 1] },
                    { "op": "role_set_attr", "args": [1, 6] },
                    { "op": "role_set_status", "args": [8, 32760] },
                    { "op": "end" }
                ],
                "eq_gourd": [
                    { "op": "equip_item", "args": [16, 269] },
                    { "op": "role_apply_poison", "args": [0, 563] },
                    { "op": "role_apply_poison", "args": [0, 564] },
                    { "op": "end" }
                ]
            }),
        );
        g.data.items.insert(163, ItemDef { id: 163, name: "长鞭".into(), equipable: true, script_equip: "eq_whip".into(), ..Default::default() });
        g.data.items.insert(269, ItemDef { id: 269, name: "寿葫芦".into(), equipable: true, script_equip: "eq_gourd".into(), ..Default::default() });

        g.world.roles[0].equipment[3] = 163;
        g.world.roles[0].equipment[5] = 269;
        g.recompute_equip_effects(0);

        let r = &g.world.roles[0];
        assert!(r.attack_all, "whip must enable attack_all");
        assert_eq!(r.battle_sprite_f, 6, "whip must override battle sprite");
        assert_eq!(r.base_battle_sprite_f, 0, "base sprite must stay intact");
        assert_eq!(r.statuses.get(&STATUS_DUAL_ATTACK), Some(&32760));
        assert!(r.poisons.contains(&563) && r.poisons.contains(&564));

        // Permanent DualAttack (>999) survives clear_status(0xFFFF)
        g.world.roles[0].statuses.insert(STATUS_BRAVERY, 5);
        g.world.roles[0].clear_status(0xFFFF);
        assert_eq!(g.world.roles[0].statuses.get(&STATUS_DUAL_ATTACK), Some(&32760));
        assert!(!g.world.roles[0].statuses.contains_key(&STATUS_BRAVERY));

        // Unequipping weapon & ornament clears permanent DualAttack, sprite, attack_all, and lv-99 poisons
        g.world.roles[0].equipment[3] = 0;
        g.world.roles[0].equipment[5] = 0;
        g.recompute_equip_effects(0);
        let r = &g.world.roles[0];
        assert!(!r.attack_all);
        assert_eq!(r.battle_sprite_f, 0);
        assert!(!r.statuses.contains_key(&STATUS_DUAL_ATTACK));
        assert!(!r.poisons.contains(&563) && !r.poisons.contains(&564));
    }

    #[test]
    fn p0_1_attack_all_hits_in_sdlpal_slot_order_with_halving_division() {
        let d1 = sdlpal_hero_attack_all_hit(100, 20, 1, false, 1);
        let d2 = sdlpal_hero_attack_all_hit(100, 20, 1, false, 2);
        let d4 = sdlpal_hero_attack_all_hit(100, 20, 1, false, 4);
        assert_eq!(d2, d1 / 2);
        assert_eq!(d4, d1 / 4);
        assert_eq!(ATTACK_ALL_ORDER, [2, 1, 0, 4, 3]);
    }

    #[test]
    fn p0_2_temp_buffs_0030_and_0031_use_extra_slot_and_clear_after_battle() {
        let mut g = make_game();
        load_scripts(
            &mut g,
            json!({
                "buff": [
                    { "op": "role_boost_attr_pct", "args": [17, 50, 2] },
                    { "op": "battle_change_sprite", "args": [9] },
                    { "op": "end" }
                ]
            }),
        );
        g.battle_begin(0, true);
        g.vmc.current_target_role = 1;
        run_script_sync(&mut g, "buff");

        // Role 1 base attack = 60 -> +50% in extra slot = +30 -> effective 90, base unchanged
        assert_eq!(g.world.roles[1].base_stats[0], 60);
        assert_eq!(g.world.roles[1].extra_stat_bonuses[0], 30);
        assert_eq!(g.world.roles[1].stats[0], 90);
        assert_eq!(g.world.roles[1].battle_sprite_f, 9);
        assert_eq!(g.world.roles[1].base_battle_sprite_f, 1);

        // End battle -> Phase::Finish clears kBodyPartExtra
        g.battle.as_mut().unwrap().outcome = Some(BattleOutcome::Victory);
        g.set_phase(Phase::Finish);
        let _ = g.battle_step();
        assert_eq!(g.world.roles[1].stats[0], 60);
        assert_eq!(g.world.roles[1].extra_stat_bonuses[0], 0);
        assert_eq!(g.world.roles[1].battle_sprite_f, 1);
    }

    #[test]
    fn p0_3_throw_weapon_and_simulate_magic_use_calc_magic_damage_and_resist() {
        let mut g = make_game();
        g.data.magics.insert(
            310,
            MagicDef {
                obj_id: 310,
                name: "雷火珠".into(),
                base_damage: 100,
                elemental: 4, // Fire (index 3)
                target_enemy: true,
                ..Default::default()
            },
        );
        g.data.enemies.insert(
            1,
            EnemyDef {
                enemy_id: 1,
                hp: 500,
                defense: 0,
                resist_elem: vec![0, 0, 0, 10, 0], // 10 = immune to Fire
                ..Default::default()
            },
        );
        g.data.enemies.insert(
            2,
            EnemyDef {
                enemy_id: 2,
                hp: 500,
                defense: 0,
                resist_elem: vec![0, 0, 0, 0, 0], // 0 = full damage
                ..Default::default()
            },
        );
        load_scripts(
            &mut g,
            json!({
                "throw_fire": [
                    { "op": "throw_weapon_magic", "args": [310, 20] },
                    { "op": "end" }
                ]
            }),
        );
        g.battle_begin(0, true);
        {
            let e0 = g.battle_enemy_template(1, 0);
            let e1 = g.battle_enemy_template(2, 1);
            g.battle.as_mut().unwrap().enemies = vec![e0, e1];
        }
        // Against fire-immune enemy (slot 0): 0 damage
        g.battle.as_mut().unwrap().current_target_enemy = 0;
        run_script_sync(&mut g, "throw_fire");
        assert_eq!(g.battle.as_ref().unwrap().enemies[0].hp, 500);

        // Against non-resistant enemy (slot 1): takes damage
        g.battle.as_mut().unwrap().current_target_enemy = 1;
        run_script_sync(&mut g, "throw_fire");
        assert!(g.battle.as_ref().unwrap().enemies[1].hp < 500);
    }

    #[test]
    fn p0_4_steal_respects_steal_count_and_never_falls_back_to_enemy_cash() {
        let mut g = make_game();
        g.data.enemies.insert(
            1,
            EnemyDef {
                enemy_id: 1,
                hp: 200,
                cash: 999,
                steal_item: 0,
                steal_count: 100,
                ..Default::default()
            },
        );
        load_scripts(
            &mut g,
            json!({
                "steal": [
                    { "op": "battle_steal", "args": [0] }, // rate=0 always succeeds when steal_count > 0
                    { "op": "end" }
                ]
            }),
        );
        g.battle_begin(0, true);
        let e = g.battle_enemy_template(1, 0);
        g.battle.as_mut().unwrap().enemies = vec![e];
        run_script_sync(&mut g, "steal");
        let stolen = g.world.cash as i32;
        assert!(stolen == 50 || stolen == 33, "expected 100/2 or 100/3, got {stolen}");
        assert_eq!(g.battle.as_ref().unwrap().enemies[0].steal_count, 100 - stolen);

        // Once steal_count == 0, stealing yields 0 (never falls back to e.cash=999)
        g.battle.as_mut().unwrap().enemies[0].steal_count = 0;
        let cash_before = g.world.cash;
        run_script_sync(&mut g, "steal");
        assert_eq!(g.world.cash, cash_before);
    }

    #[test]
    fn p0_5_gourd_collect_and_refine_use_collect_value_and_shop0() {
        let mut g = make_game();
        g.data.enemies.insert(1, EnemyDef { enemy_id: 1, hp: 500, collect_value: 5, ..Default::default() });
        load_scripts(
            &mut g,
            json!({
                "collect": [
                    { "op": "collect_enemy_gourd", "args": [] },
                    { "op": "end" }
                ],
                "refine": [
                    { "op": "gourd_refine", "args": [] },
                    { "op": "end" }
                ]
            }),
        );
        g.battle_begin(0, true);
        let e = g.battle_enemy_template(1, 0);
        g.battle.as_mut().unwrap().enemies = vec![e];

        // Collect at full HP (no 35% gate, no self-kill)
        run_script_sync(&mut g, "collect");
        assert_eq!(g.world.collect_value, 5);
        assert_eq!(g.battle.as_ref().unwrap().enemies[0].hp, 500);

        // Refine draws 1..=5 from collect_value and grants shops[0].items[draw - 1]
        run_script_sync(&mut g, "refine");
        assert!(g.world.collect_value < 5);
        let draw = 5 - g.world.collect_value;
        assert_eq!(g.world.inventory.get(&(100 + draw)), Some(&1));
    }

    #[test]
    fn p0_6_and_p0_10_enemy_magic_scripts_zero_dmg_and_0067_persist_and_ffff() {
        let mut g = make_game();
        load_scripts(
            &mut g,
            json!({
                "sleep_spell": [
                    { "op": "role_set_status", "args": [2, 3] },
                    { "op": "end" }
                ],
                "set_idle": [
                    { "op": "enemy_set_magic", "args": [65535, 0] },
                    { "op": "end" }
                ]
            }),
        );
        g.data.magics.insert(
            350,
            MagicDef {
                obj_id: 350,
                name: "梦魇".into(),
                base_damage: 0,
                script_success: "sleep_spell".into(),
                ..Default::default()
            },
        );
        g.data.enemies.insert(
            1,
            EnemyDef {
                enemy_id: 1,
                hp: 100,
                magic_id: 350,
                magic_rate: 10,
                ..Default::default()
            },
        );
        g.battle_begin(0, true);
        let e = g.battle_enemy_template(1, 0);
        g.battle.as_mut().unwrap().enemies = vec![e];

        // Run enemy magic stage 2 -> 3 (script_success) -> 4 (0 damage!)
        let hp_before = g.world.roles[0].hp;
        g.battle.as_mut().unwrap().enemy_target = 0;
        g.step_enemy_action(0, 0, false, 2);
        // Advance through stage 3 (requests sleep_spell)
        g.step_enemy_action(0, 0, false, 3);
        let req = g.battle.as_mut().unwrap().script_request.take();
        assert!(req.is_some(), "enemy magic must request script_success");
        let (pos, _) = req.unwrap();
        let lbl_name = g.prog.label_name(pos.label).to_string();
        run_script_sync(&mut g, &lbl_name);
        // Stage 4: base_damage == 0 -> NO fabricated 35 damage
        g.step_enemy_action(0, 0, false, 4);
        assert_eq!(g.world.roles[0].hp, hp_before, "0-damage enemy spell must not deal fabricated 35 dmg");
        assert_eq!(g.world.roles[0].statuses.get(&STATUS_SLEEP), Some(&3));

        // 0x0067(0xFFFF, 0) sets magic_id=0xFFFF, magic_rate=10 (do nothing, persists)
        run_script_sync(&mut g, "set_idle");
        assert_eq!(g.battle.as_ref().unwrap().enemies[0].magic_id, 0xFFFF);
        assert_eq!(g.battle.as_ref().unwrap().enemies[0].magic_rate, 10);
    }

    #[test]
    fn p0_7_poison_resist_five_poison_pearl_and_enemy_sorcery_resist() {
        let mut g = make_game();
        g.world.roles[0].equip_effects.insert((16, 22), 100); // 五毒珠: 100% poison resist
        load_scripts(
            &mut g,
            json!({
                "poison_hero": [
                    { "op": "role_apply_poison", "args": [0, 551] },
                    { "op": "role_apply_poison", "args": [0, 563] },
                    { "op": "end" }
                ],
                "debuff_enemy": [
                    { "op": "enemy_apply_poison", "args": [0, 551] },
                    { "op": "enemy_set_status", "args": [2, 3] },
                    { "op": "end" }
                ]
            }),
        );
        g.vmc.current_target_role = 0;
        run_script_sync(&mut g, "poison_hero");
        assert!(!g.world.roles[0].poisons.contains(&551), "五毒珠 must block harmful poison");
        assert!(g.world.roles[0].poisons.contains(&563), "level-99 beneficial poison must still apply");

        // Enemy with resist_sorcery = 10 resists 0x0028 and 0x002E
        g.data.enemies.insert(1, EnemyDef { enemy_id: 1, hp: 200, resist_sorcery: Some(10), ..Default::default() });
        g.battle_begin(0, true);
        let e = g.battle_enemy_template(1, 0);
        g.battle.as_mut().unwrap().enemies = vec![e];
        run_script_sync(&mut g, "debuff_enemy");
        assert!(g.battle.as_ref().unwrap().enemies[0].poisons.is_empty());
        assert!(g.battle.as_ref().unwrap().enemies[0].statuses.is_empty());
    }

    #[test]
    fn p0_8_coop_costs_party_hp_and_requires_healthy_allies() {
        let mut g = make_game();
        g.data.magics.insert(
            400,
            MagicDef {
                obj_id: 400,
                name: "合体技".into(),
                cost_mp: 25,
                base_damage: 100,
                target_enemy: true,
                fire_effect_id: 0xFFFF,
                ..Default::default()
            },
        );
        g.battle_begin(0, true);
        g.battle.as_mut().unwrap().enemies = vec![g.battle_enemy_template(1, 0)];
        let mp0_before = g.world.roles[0].mp;
        let hp0_before = g.world.roles[0].hp;
        let hp1_before = g.world.roles[1].hp;

        // Stage 0 -> 15 -> None
        let next = g.battle_coop(0, 0, 0, 0);
        assert_eq!(next, Some(15));
        assert!(g.battle.as_ref().unwrap().this_turn_coop);
        let done = g.battle_coop(0, 0, 0, 15);
        assert_eq!(done, None);
        assert_eq!(g.world.roles[0].mp, mp0_before, "coop must not cost MP");
        assert_eq!(g.world.roles[0].hp, hp0_before - 25);
        assert_eq!(g.world.roles[1].hp, hp1_before - 25);

        // If ally is silenced -> <2 healthy -> falls back to Attack WITHOUT setting this_turn_coop
        g.battle.as_mut().unwrap().this_turn_coop = false;
        g.world.roles[1].statuses.insert(STATUS_SILENCE, 3);
        let _ = g.battle_coop(0, 0, 0, 0);
        assert!(!g.battle.as_ref().unwrap().this_turn_coop, "fallback must not set this_turn_coop");
    }

    #[test]
    fn p0_9_and_p0_15_revive_cures_poisons_and_field_magic_saves_mp_on_noop() {
        let mut g = make_game();
        load_scripts(
            &mut g,
            json!({
                "heal_scr": [{ "op": "party_heal_hp", "args": [0, 50] }, { "op": "end" }],
                "rev_scr": [{ "op": "role_revive", "args": [0, 5] }, { "op": "end" }]
            }),
        );
        g.data.magics.insert(
            300,
            MagicDef {
                obj_id: 300,
                name: "气疗术".into(),
                cost_mp: 10,
                usable_outside_battle: true,
                script_success: "heal_scr".into(),
                ..Default::default()
            },
        );
        g.data.magics.insert(
            301,
            MagicDef {
                obj_id: 301,
                name: "还魂咒".into(),
                cost_mp: 20,
                usable_outside_battle: true,
                script_success: "rev_scr".into(),
                ..Default::default()
            },
        );
        g.world.roles[0].magics = vec![300, 301];

        // Full HP target: field heal fails and does NOT burn MP
        assert!(!g.cast_field_magic(0, 300, Some(1)));
        assert_eq!(g.world.roles[0].mp, 100);

        // KO'd target with lv-1 poison & lv-99 poison: field revive restores integer max_hp*5/10,
        // cures lv-1 poison, keeps lv-99 poison, and deducts MP
        g.world.roles[1].max_hp = 185;
        g.world.roles[1].hp = 0;
        g.world.roles[1].poisons = vec![551, 563];
        g.world.roles[1].statuses.insert(STATUS_SILENCE, 3);
        g.world.roles[1].statuses.insert(STATUS_DUAL_ATTACK, 32760);
        assert!(g.cast_field_magic(0, 301, Some(1)));
        assert_eq!(g.world.roles[0].mp, 80);
        assert_eq!(g.world.roles[1].hp, 92, "185 * 5 / 10 integer truncation = 92");
        assert!(!g.world.roles[1].poisons.contains(&551));
        assert!(g.world.roles[1].poisons.contains(&563));
        assert!(!g.world.roles[1].statuses.contains_key(&STATUS_SILENCE));
        assert_eq!(g.world.roles[1].statuses.get(&STATUS_DUAL_ATTACK), Some(&32760));
    }

    #[test]
    fn p0_11_post_victory_50pct_recovery_and_poison_cure() {
        let mut g = make_game();
        g.battle_begin(0, true);
        g.world.roles[0].hp = 100; // max 200 -> +50 = 150
        g.world.roles[0].mp = 20;  // max 100 -> +40 = 60
        g.world.roles[0].poisons = vec![551, 563];
        g.world.roles[0].statuses.insert(STATUS_SLEEP, 2);
        g.world.roles[0].statuses.insert(STATUS_DUAL_ATTACK, 32760);

        g.battle.as_mut().unwrap().outcome = Some(BattleOutcome::Victory);
        g.set_phase(Phase::Finish);
        let _ = g.battle_step();

        let r = &g.world.roles[0];
        assert_eq!(r.hp, 150);
        assert_eq!(r.mp, 60);
        assert!(!r.poisons.contains(&551));
        assert!(r.poisons.contains(&563));
        assert!(!r.statuses.contains_key(&STATUS_SLEEP));
        assert_eq!(r.statuses.get(&STATUS_DUAL_ATTACK), Some(&32760));
    }

    #[test]
    fn p1_status_rules_and_opcodes_35_57_88_8c_9f() {
        let mut g = make_game();
        // PAL_SetPlayerStatus: Puppet only on hp==0; debuffs don't refresh; buffs only on hp>0 & longer
        assert!(!g.world.roles[0].set_status_sdlpal(STATUS_PUPPET, 3));
        g.world.roles[0].hp = 0;
        assert!(g.world.roles[0].set_status_sdlpal(STATUS_PUPPET, 3));
        g.world.roles[0].hp = 100;
        assert!(g.world.roles[0].set_status_sdlpal(STATUS_SLEEP, 2));
        assert!(g.world.roles[0].set_status_sdlpal(STATUS_SLEEP, 5));
        assert_eq!(g.world.roles[0].statuses.get(&STATUS_SLEEP), Some(&2));

        // 0x0035(0) stops shake, 0x008C does not clobber palette_id, 0x0057/0x0088 exact math
        load_scripts(
            &mut g,
            json!({
                "ops": [
                    { "op": "camera_shake", "args": [12, 3] },
                    { "op": "camera_shake", "args": [0, 0] },
                    { "op": "color_fade", "args": [7, 1, 0] },
                    { "op": "magic_dmg_by_cash", "args": [370] },
                    { "op": "end" }
                ]
            }),
        );
        g.world.palette_id = 3;
        g.world.cash = 10; // 10 * 2 / 5 = 4 (no .max(50) floor!)
        g.battle_begin(0, true);
        run_script_sync(&mut g, "ops");
        assert_eq!(g.world.view.shake_ticks, 0);
        assert_eq!(g.world.palette_id, 3, "0x008C must not overwrite palette_id");
        assert_eq!(g.battle.as_ref().unwrap().base_magic_dmg_override, Some(4));
    }
}

#[cfg(test)]
mod batch_c1_parity_tests {
    use super::*;
    use crate::game::data::{EnemyDef, GameData, ItemDef, MagicDef, RoleDef, StatBlock};
    use crate::game::world::PartyMember;
    use crate::rng::GameRng;
    use serde_json::json;

    fn make_c1_game() -> Game {
        let mut data = GameData::default();
        data.roles = vec![
            RoleDef {
                role_id: 0,
                name: "李逍遥".into(),
                level: 1,
                max_hp: 200,
                max_mp: 100,
                hp: 200,
                mp: 100,
                stats: StatBlock { attack: 100, magic_power: 80, defense: 40, dexterity: 80, flee: 20 },
                ..Default::default()
            },
            RoleDef {
                role_id: 1,
                name: "赵灵儿".into(),
                level: 1,
                max_hp: 180,
                max_mp: 150,
                hp: 180,
                mp: 150,
                stats: StatBlock { attack: 60, magic_power: 120, defense: 35, dexterity: 40, flee: 15 },
                ..Default::default()
            },
        ];
        data.levelup_exp = vec![0, 15, 40, 90, 165, 265, 390, 540, 715, 915];
        data.enemies.insert(
            1,
            EnemyDef {
                enemy_id: 1,
                name: "苗人".into(),
                hp: 500,
                level: 2,
                attack: 80,
                defense: 10,
                dexterity: 10,
                exp: 60,
                cash: 30,
                ..Default::default()
            },
        );
        data.enemies.insert(
            2,
            EnemyDef {
                enemy_id: 2,
                name: "召唤怪".into(),
                hp: 500,
                level: 2,
                attack: 80,
                defense: 10,
                dexterity: 10,
                exp: 90,
                cash: 45,
                ..Default::default()
            },
        );
        data.teams.insert(
            1,
            json!({ "members": [{ "enemy_id": 1, "obj_id": 0 }] }),
        );
        data.teams.insert(
            2,
            json!({ "members": [{ "enemy_id": 1, "obj_id": 0 }, { "enemy_id": 2, "obj_id": 0 }] }),
        );
        let mut g = Game::new(data);
        g.start_new_game(42);
        g.abort_foreground();
        g.world.party = vec![
            PartyMember { role_id: 0, ..Default::default() },
            PartyMember { role_id: 1, ..Default::default() },
        ];
        g
    }

    #[test]
    fn c1_ally_cover_protects_dying_or_incap_ally_and_skips_equiv_item() {
        let mut g = make_c1_game();
        g.data.items.insert(
            501,
            ItemDef { id: 501, name: "毒刺".into(), script_use: "poison_on_hit".into(), ..Default::default() },
        );
        g.prog
            .load_block("poison_on_hit", &json!([{ "op": "role_apply_poison", "args": [0, 551] }, { "op": "end" }]))
            .unwrap();
        g.battle_begin(1, true);
        // Role 1 (赵灵儿) is covered_by role 0 (李逍遥) by default
        assert_eq!(g.world.roles[1].covered_by, Some(0));
        // Make Zhao Ling'er dying & sleeping; Li Xiaoyao healthy
        g.world.roles[1].hp = 10;
        g.world.roles[1].statuses.insert(STATUS_SLEEP, 3);
        // Set enemy target to hero 1 with guaranteed attack_equiv_item
        {
            let b = g.battle.as_mut().unwrap();
            b.enemy_target = 1;
            b.enemies[0].attack_equiv_item = 501;
            b.enemies[0].attack_equiv_rate = 10;
        }
        // Seed where RandomLong(0, 16) >= 10
        let cover_seed = (1u32..500)
            .find(|&s| GameRng::new(s).random_long(0, 16) >= 10)
            .unwrap();
        g.world.rng = GameRng::new(cover_seed);
        g.step_enemy_action(0, 0, false, 2);

        assert_eq!(g.world.roles[1].hp, 10, "protector must block all physical damage");
        assert!(
            g.battle.as_ref().unwrap().script_request.is_none(),
            "covered hit must skip attack_equiv_item"
        );
        assert_eq!(g.battle.as_ref().unwrap().heroes[0].pose, HeroPose::Defend);
        assert!(
            g.battle
                .as_ref()
                .unwrap()
                .float_texts
                .iter()
                .any(|f| f.text.contains("援护") || f.text.contains("Cover")),
            "cover float text must be emitted"
        );

        // Now make protector dying too: cover fails, sleeping target cannot auto-defend -> takes damage
        g.world.roles[0].hp = 5;
        g.world.rng = GameRng::new(cover_seed);
        g.step_enemy_action(0, 0, false, 2);
        assert!(g.world.roles[1].hp < 10, "dying protector cannot cover");
    }

    #[test]
    fn c1_hidden_stat_exp_distributes_and_grants_stat_gains() {
        let mut g = make_c1_game();
        g.world.roles[0].level = 5; // high enough primary level to isolate hidden exp gains
        g.world.roles[0].hidden_exp_level = [1; 7]; // need=15 for hidden level 1 -> 2
        g.battle_begin(1, true);
        let init_hp = g.world.roles[0].max_hp;
        let init_atk = g.world.roles[0].base_stats[0];
        let init_def = g.world.roles[0].base_stats[2];

        // Perform Attack (Health +2..3, Attack +1) and Defend (Defense +2)
        let _ = g.battle_hero_action(0, BattleCmd::Attack { target: 0 }, 1);
        let _ = g.battle_hero_action(0, BattleCmd::Defend, 0);
        let counts = g.battle.as_ref().unwrap().hidden_exp_counts.get(&0).copied().unwrap();
        assert!(counts[0] >= 2 && counts[2] == 1 && counts[4] == 2);

        // Kill enemy with 200 EXP and run Rewards
        {
            let b = g.battle.as_mut().unwrap();
            b.enemies[0].exp = 200;
            b.enemies[0].hp = 0;
            b.collect_dead_enemy_rewards();
        }
        g.set_phase(Phase::Rewards);
        let _ = g.battle_step();

        let r = &g.world.roles[0];
        assert!(r.max_hp > init_hp, "Health hidden EXP must increase max_hp");
        assert!(r.base_stats[0] > init_atk, "Attack hidden EXP must increase base attack");
        assert!(r.base_stats[2] > init_def, "Defense hidden EXP must increase base defense");
        assert!(r.hidden_exp_level[0] > 1);
        assert!(r.hidden_exp_level[2] > 1);
        assert!(r.hidden_exp_level[4] > 1);
    }

    #[test]
    fn c1_start_battle_revives_dead_hero_and_puppet_defeat_is_consistent() {
        let mut g = make_c1_game();
        g.world.roles[1].hp = 0;
        g.world.roles[1].statuses.insert(STATUS_PUPPET, 5);
        g.battle_begin(1, true);
        assert_eq!(g.world.roles[1].hp, 1, "PAL_StartBattle must revive 0-HP hero to 1 HP");
        assert!(
            !g.world.roles[1].statuses.contains_key(&STATUS_PUPPET),
            "PAL_StartBattle must clear STATUS_PUPPET"
        );

        // Consistent defeat check: all party hp <= 0 -> Defeat in ActQueue even with STATUS_PUPPET
        g.world.roles[0].hp = 0;
        g.world.roles[1].hp = 0;
        g.world.roles[1].statuses.insert(STATUS_PUPPET, 3);
        g.set_phase(Phase::ActQueue(0, 0));
        let _ = g.battle_step();
        assert_eq!(g.battle.as_ref().unwrap().outcome, Some(BattleOutcome::Defeat));
        assert_eq!(g.battle.as_ref().unwrap().phase, Phase::Finish);
    }

    #[test]
    fn c1_dual_move_second_action_runs_script_in_turn_and_dual_attack_locks_target() {
        let mut g = make_c1_game();
        g.prog.load_block("in_turn", &json!([{ "op": "end" }])).unwrap();
        let in_lbl = g.prog.intern("in_turn");
        g.battle_begin(2, true);
        {
            let b = g.battle.as_mut().unwrap();
            b.enemies[0].dual_move = 1;
            b.enemies[0].script_in_turn = ScriptPos::new(in_lbl, 0);
        }
        g.step_enemy_action(0, 0, true, 0);
        assert!(
            g.battle.as_ref().unwrap().script_request.is_some(),
            "dual_move 2nd action must still run script_in_turn"
        );
        g.battle.as_mut().unwrap().script_request = None;

        // DualAttack target lock: enemy 0 dies on hit 1 -> hit 2 must NOT retarget enemy 1
        g.world.roles[0].statuses.insert(STATUS_DUAL_ATTACK, 32760);
        g.battle.as_mut().unwrap().enemies[0].hp = 1;
        let enemy1_hp_before = g.battle.as_ref().unwrap().enemies[1].hp;
        let _ = g.battle_hero_action(0, BattleCmd::Attack { target: 0 }, 1);
        assert_eq!(g.battle.as_ref().unwrap().enemies[0].hp, 0);
        assert_eq!(
            g.battle.as_ref().unwrap().enemies[1].hp,
            enemy1_hp_before,
            "DualAttack hit 2 must stay locked on original target and not retarget enemy 1"
        );
    }

    #[test]
    fn c1_silenced_oom_and_out_of_stock_fallbacks() {
        let mut g = make_c1_game();
        g.data.magics.insert(
            301,
            MagicDef { obj_id: 301, name: "御剑术".into(), target_enemy: true, cost_mp: 20, base_damage: 80, ..Default::default() },
        );
        g.data.magics.insert(
            302,
            MagicDef { obj_id: 302, name: "气疗术".into(), target_enemy: false, cost_mp: 20, ..Default::default() },
        );
        g.data.items.insert(
            401,
            ItemDef { id: 401, name: "飞镖".into(), throwable: true, usable: false, consumable: true, ..Default::default() },
        );
        g.data.items.insert(
            402,
            ItemDef { id: 402, name: "止血草".into(), throwable: false, usable: true, consumable: true, ..Default::default() },
        );
        g.battle_begin(1, true);

        // Silenced offensive magic -> Attack; silenced defensive magic -> Defend
        g.world.roles[0].statuses.insert(STATUS_SILENCE, 2);
        assert_eq!(
            g.validate_hero_cmd(0, 0, BattleCmd::Magic { magic: 301, target: 0 }),
            BattleCmd::Attack { target: 0 }
        );
        assert_eq!(
            g.validate_hero_cmd(0, 0, BattleCmd::Magic { magic: 302, target: 0 }),
            BattleCmd::Defend
        );

        // Out-of-MP offensive magic -> Attack; out-of-MP defensive magic -> Defend
        g.world.roles[0].statuses.clear();
        g.world.roles[0].mp = 5;
        assert_eq!(
            g.validate_hero_cmd(0, 0, BattleCmd::Magic { magic: 301, target: 0 }),
            BattleCmd::Attack { target: 0 }
        );
        assert_eq!(
            g.validate_hero_cmd(0, 0, BattleCmd::Magic { magic: 302, target: 0 }),
            BattleCmd::Defend
        );

        // Out-of-stock throwable -> Attack; out-of-stock usable -> Defend
        assert_eq!(
            g.validate_hero_cmd(0, 0, BattleCmd::ItemTarget { item: 401, target: 0 }),
            BattleCmd::Attack { target: 0 }
        );
        assert_eq!(
            g.validate_hero_cmd(0, 0, BattleCmd::Item { item: 402 }),
            BattleCmd::Defend
        );
    }

    #[test]
    fn c1_incremental_exp_cash_across_summon_and_rewards_before_post_battle() {
        let mut g = make_c1_game();
        g.prog.load_block("post_b", &json!([{ "op": "end" }])).unwrap();
        let post_lbl = g.prog.intern("post_b");
        g.battle_begin(1, true);
        // Fill all 5 slots with enemy 1 (exp=60, cash=30 each)
        for _ in 1..5 {
            g.battle_summon(1);
        }
        assert_eq!(g.battle.as_ref().unwrap().enemies.len(), 5);
        // Kill slot 0, then summon enemy 2 (exp=90, cash=45) overwriting slot 0
        g.battle.as_mut().unwrap().enemies[0].hp = 0;
        let summoned_slot = g.battle_summon(2);
        assert_eq!(summoned_slot, Some(0));
        assert_eq!(g.battle.as_ref().unwrap().exp_gained, 60);
        assert_eq!(g.battle.as_ref().unwrap().cash_gained, 30);

        // Kill all remaining 5 enemies (4x enemy1 + 1x enemy2) and attach post_battle script
        {
            let b = g.battle.as_mut().unwrap();
            for e in &mut b.enemies {
                e.hp = 0;
            }
            b.enemies[0].script_post_battle = post_lbl;
        }
        g.cmds.clear();
        g.set_phase(Phase::ActQueue(0, 0));
        // Step 1: ActQueue detects all enemies dead -> transitions to Rewards (BEFORE PostBattle)
        let _ = g.battle_step();
        assert_eq!(g.battle.as_ref().unwrap().phase, Phase::Rewards);
        // Step 2: Rewards awards 60 + 4*60 + 90 = 390 EXP and 30 + 4*30 + 45 = 195 Cash
        let _ = g.battle_step();
        assert_eq!(g.battle.as_ref().unwrap().phase, Phase::AwaitVictoryAck);
        assert!(g.cmds.iter().any(|c| matches!(c, HostCmd::BattleVictory { exp: 390, cash: 195, .. })));
        assert!(g.battle.as_ref().unwrap().script_request.is_none());
        // Step 3: Ack victory -> runs PostBattle(0)
        g.battle_victory_ack();
        let _ = g.battle_step();
        assert_eq!(g.battle.as_ref().unwrap().phase, Phase::PostBattle(0));
        let _ = g.battle_step();
        assert!(g.battle.as_ref().unwrap().script_request.is_some());
    }

    #[test]
    fn c1_incapacitated_hero_queued_with_dex_zero_acts_if_cured_mid_round() {
        let mut g = make_c1_game();
        g.battle_begin(1, true);
        // Hero 1 starts asleep
        g.world.roles[1].statuses.insert(STATUS_SLEEP, 2);
        // Advance Command(0) -> accept Defend for hero 0 -> Command(1) auto-queues sleeping hero 1 -> Command(2) builds queue
        g.set_phase(Phase::Command(0));
        let _ = g.battle_step(); // prompts hero 0
        assert!(g.battle_command(BattleCmd::Defend));
        let _ = g.battle_step(); // accepts hero 0 -> Command(1)
        let _ = g.battle_step(); // queues sleeping hero 1 -> Command(2)
        let _ = g.battle_step(); // builds ActionQueue -> ActQueue(0, 0)

        let b = g.battle.as_ref().unwrap();
        let h1_slot = b
            .action_queue
            .iter()
            .find(|s| matches!(s.actor, ActionActor::Hero { idx: 1, .. }))
            .expect("sleeping hero must be present in ActionQueue");
        assert_eq!(h1_slot.dex, 0, "incapacitated hero must have dex=0");
        assert!(matches!(
            h1_slot.actor,
            ActionActor::Hero { idx: 1, cmd: BattleCmd::Attack { .. } }
        ));
    }
}

#[cfg(test)]
mod batch_d1_parity_tests {
    use super::*;
    use crate::game::data::{EnemyDef, GameData, ItemDef, MagicDef, RoleDef, StatBlock};
    use crate::game::world::PartyMember;
    use serde_json::json;

    fn make_d1_game() -> Game {
        let mut data = GameData::default();
        data.roles = vec![
            RoleDef {
                role_id: 0,
                name: "李逍遥".into(),
                level: 10,
                max_hp: 200,
                max_mp: 100,
                hp: 200,
                mp: 100,
                stats: StatBlock { attack: 100, magic_power: 80, defense: 40, dexterity: 80, flee: 30 },
                ..Default::default()
            },
            RoleDef {
                role_id: 1,
                name: "赵灵儿".into(),
                level: 10,
                max_hp: 180,
                max_mp: 150,
                hp: 180,
                mp: 150,
                stats: StatBlock { attack: 60, magic_power: 120, defense: 35, dexterity: 60, flee: 25 },
                ..Default::default()
            },
            RoleDef {
                role_id: 2,
                name: "林月如".into(),
                level: 10,
                max_hp: 190,
                max_mp: 110,
                hp: 190,
                mp: 110,
                stats: StatBlock { attack: 95, magic_power: 75, defense: 38, dexterity: 70, flee: 28 },
                ..Default::default()
            },
        ];
        data.enemies.insert(
            1,
            EnemyDef {
                enemy_id: 1,
                name: "苗人".into(),
                hp: 300,
                level: 5,
                attack: 50,
                defense: 10,
                dexterity: 20,
                sfx_death: 77,
                exp: 40,
                cash: 20,
                ..Default::default()
            },
        );
        data.teams.insert(
            1,
            json!({ "members": [{ "enemy_id": 1, "obj_id": 0 }] }),
        );
        let mut g = Game::new(data);
        g.start_new_game(42);
        g.abort_foreground();
        g.world.party = vec![
            PartyMember { role_id: 0, ..Default::default() },
            PartyMember { role_id: 1, ..Default::default() },
            PartyMember { role_id: 2, ..Default::default() },
        ];
        g
    }

    #[test]
    fn d1_party_wide_flee_queues_remaining_active_heroes_and_resolves_immediately() {
        let mut g = make_d1_game();
        g.battle_begin(1, true);
        // Hero 2 is asleep (incapacitated)
        g.world.roles[2].statuses.insert(STATUS_SLEEP, 2);
        g.set_phase(Phase::Command(0));
        let _ = g.battle_step(); // prompt hero 0
        assert_eq!(g.battle.as_ref().unwrap().prompting, Some(0));

        assert!(g.battle_command(BattleCmd::Flee));
        let _ = g.battle_step(); // accepts Flee -> queues hero 0 & 1 Flee, hero 2 Attack, jumps to ActQueue(0, 0)

        let b = g.battle.as_ref().unwrap();
        assert_eq!(b.phase, Phase::ActQueue(0, 0));
        assert!(b.action_queue.iter().any(|s| matches!(
            s.actor,
            ActionActor::Hero { idx: 0, cmd: BattleCmd::Flee }
        )));
        assert!(b.action_queue.iter().any(|s| matches!(
            s.actor,
            ActionActor::Hero { idx: 1, cmd: BattleCmd::Flee }
        )));
        assert!(b.action_queue.iter().any(|s| matches!(
            s.actor,
            ActionActor::Hero { idx: 2, cmd: BattleCmd::Attack { .. } }
        ) && s.dex == 0));
    }

    #[test]
    fn d1_cancel_prev_hero_reverts_to_previous_active_hero_and_skips_incap() {
        let mut g = make_d1_game();
        g.battle_begin(1, true);
        // Hero 1 is asleep; hero 0 and hero 2 are active.
        g.world.roles[1].statuses.insert(STATUS_SLEEP, 2);
        g.set_phase(Phase::Command(0));
        let _ = g.battle_step(); // prompt hero 0
        assert!(g.battle_command(BattleCmd::Defend));
        let _ = g.battle_step(); // accept hero 0 -> Command(1)
        let _ = g.battle_step(); // auto-queue sleeping hero 1 -> Command(2)
        let _ = g.battle_step(); // prompt hero 2
        assert_eq!(g.battle.as_ref().unwrap().prompting, Some(2));

        g.cmds.clear();
        assert!(g.battle_cancel_prev_hero());
        let b = g.battle.as_ref().unwrap();
        assert_eq!(b.prompting, Some(0));
        assert_eq!(b.active_hero, 0);
        assert_eq!(b.phase, Phase::Command(0));
        assert!(b.actions.is_empty());
        assert!(g.cmds.iter().any(|c| matches!(c, HostCmd::BattlePrompt { hero: 0 })));

        // Cannot undo past the first active hero
        assert!(!g.battle_cancel_prev_hero());
    }

    #[test]
    fn d1_poison_kill_emits_enemy_death_sfx() {
        let mut g = make_d1_game();
        g.battle_begin(1, true);
        {
            let b = g.battle.as_mut().unwrap();
            b.enemies[0].hp = 10;
            b.enemies[0].max_hp = 300; // fallback poison dmg = (300/20).max(5) = 15 >= 10
            b.enemies[0].sfx_death = 77;
            b.enemies[0].poisons.push(551);
        }
        g.cmds.clear();
        g.set_phase(Phase::ActQueue(0, 0)); // empty action_queue -> calls finish_round()
        let _ = g.battle_step();

        assert_eq!(g.battle.as_ref().unwrap().enemies[0].hp, 0);
        assert!(
            g.cmds.iter().any(|c| matches!(c, HostCmd::PlaySfx(77))),
            "poison kill must emit enemy sfx_death"
        );
    }

    #[test]
    fn d1_hidden_party_skips_enemy_turn_silently_without_float_text() {
        let mut g = make_d1_game();
        g.battle_begin(1, true);
        g.battle.as_mut().unwrap().party_hidden_turns = 2;

        g.step_enemy_action(0, 0, false, 0);
        {
            let b = g.battle.as_ref().unwrap();
            assert_eq!(b.phase, Phase::ActQueue(1, 0));
            assert!(b.float_texts.is_empty(), "hidden skip stage 0 must be silent");
        }

        g.step_enemy_action(0, 0, false, 1);
        {
            let b = g.battle.as_ref().unwrap();
            assert_eq!(b.phase, Phase::ActQueue(1, 0));
            assert!(b.float_texts.is_empty(), "hidden skip stage 1 must be silent");
        }
    }

    #[test]
    fn d1_dual_flag_item_throw_and_always_consumes_inventory() {
        let mut g = make_d1_game();
        g.data.items.insert(
            450,
            ItemDef {
                id: 450,
                name: "双用暗器".into(),
                price: 200,
                usable: true,
                throwable: true,
                consumable: false,
                ..Default::default()
            },
        );
        g.world.inventory.insert(450, 2);
        g.battle_begin(1, true);
        let hp_before = g.battle.as_ref().unwrap().enemies[0].hp;
        g.cmds.clear();

        // Explicit throw via encode_throw_target(0) throws even though `usable == true`:
        // stage 0 plays the 640ms windup (`fight.c:4332-4360`) before running/consuming.
        let next = g.battle_hero_action(
            0,
            BattleCmd::ItemTarget {
                item: 450,
                target: encode_throw_target(0),
            },
            0,
        );
        assert_eq!(next, Some(1));
        assert_eq!(g.world.inventory.get(&450), Some(&2));
        assert!(g.cmds.iter().any(|c| matches!(c, HostCmd::PlaySfx(10))));
        // Stage 1 deals damage and decrements inventory even though `consumable == false` (`fight.c:4367`).
        let done = g.battle_hero_action(
            0,
            BattleCmd::ItemTarget {
                item: 450,
                target: encode_throw_target(0),
            },
            1,
        );
        assert_eq!(done, None);
        assert!(g.battle.as_ref().unwrap().enemies[0].hp < hp_before);
        assert_eq!(g.world.inventory.get(&450), Some(&1));
    }

    #[test]
    fn d1_offensive_magic_mp_before_script_use_and_script_success_before_damage_no_35_fallback() {
        let mut g = make_d1_game();
        g.prog.load_block("m_use", &json!([{ "op": "end" }])).unwrap();
        g.prog.load_block("m_succ", &json!([{ "op": "end" }])).unwrap();
        g.data.magics.insert(
            360,
            MagicDef {
                obj_id: 360,
                name: "无伤咒".into(),
                cost_mp: 15,
                base_damage: 0,
                target_enemy: true,
                fire_effect_id: 0xFFFF,
                script_use: "m_use".into(),
                script_success: "m_succ".into(),
                ..Default::default()
            },
        );
        g.data.magics.insert(
            361,
            MagicDef {
                obj_id: 361,
                name: "御剑术".into(),
                cost_mp: 10,
                base_damage: 60,
                target_enemy: true,
                fire_effect_id: 0xFFFF,
                script_success: "m_succ".into(),
                ..Default::default()
            },
        );
        g.battle_begin(1, true);

        // 1. Pre-magic anim plays in stage 0 (640 ms, MP untouched); stage 18 deducts MP BEFORE
        // script_use runs; stage 15 requests script_success -> stage 17 deals 0 damage.
        let mp_before = g.world.roles[0].mp;
        let hp_before = g.battle.as_ref().unwrap().enemies[0].hp;
        assert_eq!(g.battle_hero_action(0, BattleCmd::Magic { magic: 360, target: 0 }, 0), Some(18));
        assert_eq!(g.world.roles[0].mp, mp_before, "MP must not be deducted until after pre-magic anim");
        assert_eq!(g.battle_hero_action(0, BattleCmd::Magic { magic: 360, target: 0 }, 18), Some(16));
        assert_eq!(g.world.roles[0].mp, mp_before - 15, "MP must be deducted before script_use");
        assert!(g.battle.as_mut().unwrap().script_request.take().is_some());

        assert_eq!(g.battle_hero_action(0, BattleCmd::Magic { magic: 360, target: 0 }, 16), Some(15));
        assert_eq!(g.battle_hero_action(0, BattleCmd::Magic { magic: 360, target: 0 }, 15), Some(17));
        assert!(
            g.battle.as_mut().unwrap().script_request.take().is_some(),
            "stage 15 must request script_success before stage 17 damage"
        );
        assert_eq!(g.battle_hero_action(0, BattleCmd::Magic { magic: 360, target: 0 }, 17), None);
        assert_eq!(
            g.battle.as_ref().unwrap().enemies[0].hp,
            hp_before,
            "base_damage == 0 offensive magic must not deal fabricated 35 damage"
        );
        assert_eq!(g.world.roles[0].mp, mp_before - 15, "MP must not be deducted twice");

        // 2. base_damage > 0 offensive magic runs script_success in stage 15, then deals damage in stage 17.
        assert_eq!(g.battle_hero_action(0, BattleCmd::Magic { magic: 361, target: 0 }, 0), Some(18));
        assert_eq!(g.battle_hero_action(0, BattleCmd::Magic { magic: 361, target: 0 }, 18), Some(16));
        assert_eq!(g.battle_hero_action(0, BattleCmd::Magic { magic: 361, target: 0 }, 16), Some(15));
        assert_eq!(g.battle_hero_action(0, BattleCmd::Magic { magic: 361, target: 0 }, 15), Some(17));
        assert_eq!(g.battle.as_ref().unwrap().enemies[0].hp, hp_before, "damage happens in stage 17 after script_success");
        assert!(g.battle.as_mut().unwrap().script_request.take().is_some());
        assert_eq!(g.battle_hero_action(0, BattleCmd::Magic { magic: 361, target: 0 }, 17), None);
        assert!(g.battle.as_ref().unwrap().enemies[0].hp < hp_before);
    }

    #[test]
    fn issue102_summon_respects_slots_raw_locks_enemypos_yoffset_and_obj_id_lookup() {
        let mut g = make_d1_game();
        g.data.enemies.insert(
            76,
            EnemyDef {
                enemy_id: 76,
                name: "赤鬼王".into(),
                hp: 1000,
                y_offset: 22,
                ..Default::default()
            },
        );
        g.data.enemies.insert(
            22,
            EnemyDef {
                enemy_id: 22,
                name: "僵尸".into(),
                hp: 350,
                ..Default::default()
            },
        );
        g.data.enemies.insert(
            94,
            EnemyDef {
                enemy_id: 94,
                name: "五毒蜈蚣".into(),
                hp: 600,
                ..Default::default()
            },
        );
        g.data.enemy_obj_to_id.insert(473, 76);
        g.data.enemy_obj_to_id.insert(492, 94);
        assert_eq!(g.data.resolve_enemy_id(492), 94);
        assert_eq!(g.data.resolve_enemy_id(442), 45);

        // DOS Team 27: slots_raw=[0, 473, 0, -1, -1] -> boss at slot 1, max 3 enemies total
        g.data.teams.insert(
            27,
            json!({
                "team_id": 27,
                "slots_raw": [0, 473, 0, -1, -1],
                "members": [{ "obj_id": 473, "enemy_id": 76, "name": "赤鬼王" }]
            }),
        );
        g.battle_begin(27, false);
        {
            let b = g.battle.as_ref().unwrap();
            assert_eq!(b.enemies.len(), 3);
            assert_eq!(b.slot_locked, [false, false, false, true, true]);
            assert_eq!(b.enemies[0].hp, 0);
            assert_eq!(b.enemies[1].enemy_id, 76);
            assert_eq!((b.enemies[1].x, b.enemies[1].y), (100, 110 + 22));
            assert_eq!(b.enemies[2].hp, 0);
        }

        // Summoning respects `-1` locks -> only slots 0 and 2 fill, capped at 3
        assert_eq!(g.battle_summon_inner(22, true), Some(0));
        assert_eq!(g.battle_summon_inner(22, true), Some(2));
        assert_eq!(g.battle_summon_inner(22, true), None);
        {
            let b = g.battle.as_ref().unwrap();
            assert_eq!(b.enemies.len(), 3);
            assert_eq!((b.enemies[0].x, b.enemies[0].y), (70, 140));
            assert_eq!((b.enemies[2].x, b.enemies[2].y), (160, 100));
        }

        // Mid-round spawn_gen guard prevents inheriting a dead slot's pending turn
        {
            let b = g.battle.as_mut().unwrap();
            b.round_enemy_gen[0] = b.enemies[0].spawn_gen;
            b.enemies[0].hp = 0;
            b.enemies[0].death_fade = 0;
        }
        assert_eq!(g.battle_summon_inner(94, true), Some(0));
        {
            let b = g.battle.as_ref().unwrap();
            assert_ne!(b.enemies[0].spawn_gen, b.round_enemy_gen[0]);
        }
        g.set_phase(Phase::ActQueue(0, 0));
        g.battle.as_mut().unwrap().action_queue = vec![ActionSlot {
            actor: ActionActor::Enemy { idx: 0, is_second: false },
            dex: 100,
        }];
        g.step_enemy_action(0, 0, false, 0);
        assert_eq!(g.battle.as_ref().unwrap().phase, Phase::ActQueue(1, 0));
    }
}
