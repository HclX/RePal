//! `pal-runtime`: Shared platform-neutral PalRemake runtime wiring together
//! `pal-core` (deterministic game VM + audio synth), `pal-render` (software framebuffer +
//! Track-B HD compositor), and `pal-ui` (1995 DOS UI state machine).
//!
//! Used by all three frontends:
//! - `pal-wasm` (browser static site / GitHub Pages)
//! - `pal-desktop` (native desktop app)
//! - `pal-headless` (browserless visual E2E & CLI replay runner)

pub mod crypto;
#[cfg(feature = "disk")]
pub mod disk;
#[cfg(feature = "disk")]
pub mod pack_vfs;
#[cfg(feature = "disk")]
pub mod profile;
#[cfg(feature = "disk")]
pub mod repal_archive;
pub mod replay_player;
pub mod rpk;
pub mod rpk_manifest;

use pal_core::game::data::GameData;
use pal_core::game::{BattleCmd, Game, HostCmd, HostReply, TickInput, Wait};
use pal_core::state::GameState;
use pal_core::synth::DualSynth;
use pal_render::framebuffer::Color;
use pal_render::world::{
    BattleEffectVisual, BattleEnemyVisual, BattleFloatText, BattleHeroVisual, WorldRenderState,
};
use pal_render::PalCompositor;
use pal_ui::{draw_ui, PointerEvent, ShopEntry, UiAction, UiKey, UiState, UiView};
use std::collections::VecDeque;

/// Structured gameplay notice (toast, scene change, battle event, RNG movie) queued for Text Mode (#218).
#[derive(Clone, Debug)]
pub struct TextNotice {
    pub seq: u64,
    pub tick: u64,
    pub kind: String,
    pub text: String,
}

pub struct PalRuntime {
    pub data: GameData,
    pub game: Option<Game>,
    /// Render/UI projection of the core's world (filled by `project()`).
    pub state: GameState,
    pub world: WorldRenderState,
    pub ui: UiState,
    pub compositor: PalCompositor,
    pub synth: DualSynth,
    /// Host commands left for the platform shell (audio, RNG playback, scene asset load, title).
    pub out_cmds: VecDeque<HostCmd>,
    /// Bounded ring buffer of gameplay notices delivered to Text Mode clients (#218).
    pub text_events: VecDeque<TextNotice>,
    next_notice_seq: u64,
    pub toast_ticks: u32,
    /// Pre-battle UI delay matching SDLPAL `battle.c:702` (`UTIL_Delay(200)`) in `classic_strict` mode.
    battle_intro_ticks: u16,
    pending_battle_role: Option<usize>,
    pub shop_open: bool,
    pub victory_open: bool,
    pub render_dirty: bool,
    /// Inputs of the last rendered frame, for [`PalRuntime::frame_unchanged`].
    last_render_key: Option<Box<RenderKey>>,
    /// 10 Hz wave steps elapsed while `screen_wave` is active (models SDLPAL `static int index` in `scene.c:385`).
    wave_phase_ticks: u64,
    /// Sub-frame 50 Hz tick accumulator for `PAL_MakeScene()` running at 10 Hz inside `ItemGrid` / `MagicGrid`.
    wave_menu_sub_ticks: u8,
    /// True once exiting a blocking `ItemGrid`/`MagicGrid`/`StatusFbp000` modal snaps SDLPAL's
    /// `dwTime` from its post-`PAL_FadeIn` `+10 ms` phase to an exact `100 ms` boundary.
    wave_menu_phase_snapped: bool,
    /// Pending SDLPAL `PAL_CLASSIC` round-wide hotkey (`fight.c:1772-1800`: `F`/`R`/`Q`) to apply
    /// to all remaining heroes awaiting commands in the current round.
    classic_battle_round_key: Option<UiKey>,
    /// Deterministic 64-bit key of the battle HUD last rasterized into `compositor.ui_layer`.
    last_battle_hud_key: Option<u64>,
    /// Scene ID when the current AI thought was set, so scene transitions clear only older thoughts.
    pub ai_thought_scene_id: Option<u16>,
    /// Monotonic counter bumped whenever `set_ai_thought` changes the active thought (for host 12s auto-dim).
    pub ai_thought_gen: u64,
}

fn is_menu_view(v: &UiView) -> bool {
    !matches!(
        v,
        UiView::None
            | UiView::Title
            | UiView::Dialog
            | UiView::Shop
            | UiView::PawnshopSell
            | UiView::BattleHud(_)
            | UiView::BattleVictory
    )
}

fn rgb(c: [u8; 3]) -> Color {
    Color::rgba(c[0], c[1], c[2], 255)
}

impl PalRuntime {
    pub fn new(hd_mode: bool) -> Self {
        let mut world_render = WorldRenderState::default();
        world_render.fbp_override = Some(60);
        let mut ui = UiState::new();
        ui.hd_mode = hd_mode;
        let mut synth = DualSynth::new(44100);
        synth.hd_mode = hd_mode;
        Self {
            data: GameData::default(),
            game: None,
            state: GameState::new(),
            world: world_render,
            ui,
            compositor: PalCompositor::new(hd_mode),
            synth,
            out_cmds: VecDeque::new(),
            text_events: VecDeque::new(),
            next_notice_seq: 0,
            toast_ticks: 0,
            battle_intro_ticks: 0,
            pending_battle_role: None,
            shop_open: false,
            victory_open: false,
            render_dirty: false,
            last_render_key: None,
            wave_phase_ticks: 0,
            wave_menu_sub_ticks: 0,
            wave_menu_phase_snapped: false,
            classic_battle_round_key: None,
            last_battle_hud_key: None,
            ai_thought_scene_id: None,
            ai_thought_gen: 0,
        }
    }

    pub fn active(&self) -> bool {
        self.game.is_some()
    }

    /// Construct the `Game` from the tables loaded into `self.data`, register UI catalog, and
    /// enter title mode.
    pub fn init_game(&mut self) {
        let data = std::mem::take(&mut self.data);
        let mut g = Game::new(data);
        g.in_title = true;
        g.world.set_lang(self.ui.lang);
        self.compositor.fonts.set_prefer_latin(self.ui.lang.is_en());
        self.game = Some(g);
        self.register_catalog();
        self.project();
    }

    /// Resolve a localized scene name from loaded game data (`i18n_en.scenes` for English,
    /// `data.scenes` for Chinese), working both before and after `self.game` starts.
    pub fn lookup_scene_name_for_lang(
        &self,
        sid: u16,
        lang: pal_core::Language,
    ) -> Option<String> {
        let data = self.game.as_ref().map(|g| &g.data).unwrap_or(&self.data);
        if lang.is_en() {
            return data.i18n_en.scene_name(sid).map(|en| en.to_string());
        }
        data.scenes
            .get(&sid)
            .map(|s| s.name.trim())
            .filter(|n| !n.is_empty())
            .map(|n| n.to_string())
    }

    /// Format a user save-slot detail line (`"<scene> Lv.<n>"`) using loaded game data first,
    /// falling back to the save JSON's `sceneName` (non-English) or `"Scene #<id>"`.
    pub fn resolve_save_slot_detail(
        &self,
        scene_id: u16,
        level: u64,
        json_scene_name: Option<&str>,
    ) -> String {
        let lang = self.ui.lang;
        let data_name = self.lookup_scene_name_for_lang(scene_id, lang);
        format_save_slot_detail(lang, scene_id, level, data_name.as_deref(), json_scene_name)
    }

    /// Format an original DOS save-slot detail line using loaded game data when available,
    /// falling back to the manifest's `detail_zh` / `detail_en`.
    pub fn resolve_orig_save_detail(
        &self,
        scene_id: u16,
        lv_part: &str,
        fallback_zh: &str,
        fallback_en: &str,
    ) -> String {
        let lang = self.ui.lang;
        let data_name = self.lookup_scene_name_for_lang(scene_id, lang);
        format_orig_save_detail(
            lang,
            lv_part,
            data_name.as_deref(),
            fallback_zh,
            fallback_en,
        )
    }

    /// Merge an English i18n JSON overlay (`tables.json`, `scripts_*.json`).
    pub fn load_i18n_en(&mut self, doc: &serde_json::Value) {
        if let Some(g) = self.game.as_mut() {
            g.load_i18n_en(doc);
            self.register_catalog();
            self.last_battle_hud_key = None;
            self.compositor.mark_ui_dirty();
        } else {
            self.data.load_i18n_en(doc);
        }
    }

    /// Populate item / magic / role names, icons, descriptions, and equip slots into `ui.catalog`.
    pub fn register_catalog(&mut self) {
        let Some(g) = self.game.as_ref() else { return };
        let w = &g.world;
        let cat = &mut self.ui.catalog;
        cat.item_equip_slot.clear();
        cat.item_equip_mask.clear();
        for it in g.data.items.values() {
            let name = g.item_display_name(it.id);
            if !name.is_empty() {
                cat.item_names.insert(it.id, name);
            }
            if it.price > 0 {
                cat.item_prices.insert(it.id, it.price as u32);
            }
            cat.item_icons.insert(it.id, it.icon_id);
            cat.item_usable.insert(it.id, it.usable);
            cat.item_consumable.insert(it.id, it.consumable);
            cat.item_throwable.insert(it.id, it.throwable);
            cat.item_target_all.insert(it.id, it.target_all);
            if let Some(slot) = g.item_slot(it.id) {
                cat.item_equip_slot.insert(it.id, slot as u8);
                cat.item_equip_mask
                    .insert(it.id, ((it.flags >> 6) & 0x3f) as u8);
            }
            let desc = g.item_display_desc(it.id);
            if !desc.is_empty() {
                cat.item_descs.insert(it.id, desc);
            }
        }
        for m in g.data.magics.values() {
            let name = g.magic_display_name(m.obj_id);
            if !name.is_empty() {
                cat.magic_names.insert(m.obj_id, name);
            }
            let desc = g.magic_display_desc(m.obj_id);
            if !desc.is_empty() {
                cat.magic_descs.insert(m.obj_id, desc);
            }
            cat.magic_mp_cost
                .insert(m.obj_id, m.cost_mp.clamp(0, u16::MAX as i32) as u16);
            cat.magic_target_enemy.insert(m.obj_id, m.target_enemy);
            cat.magic_target_all.insert(m.obj_id, m.target_all);
            cat.magic_usable_outside
                .insert(m.obj_id, m.usable_outside_battle);
            cat.magic_usable_in_battle
                .insert(m.obj_id, m.usable_in_battle);
        }
        for p in g.data.poisons.values() {
            cat.poison_levels.insert(p.id, p.poison_level);
        }
        cat.levelup_exp = g.data.levelup_exp.clone();
        for (i, _r) in w.roles.iter().take(6).enumerate() {
            cat.role_names[i] = g.role_display_name(i);
        }
    }

    /// Clear transient host/render modal & battle state across session transitions.
    pub fn reset_session(&mut self) {
        self.shop_open = false;
        self.victory_open = false;
        self.out_cmds.clear();
        self.world.active_rng = None;
        self.world.fbp_override = None;
        self.world.battle.active = false;
        self.world.battle.active_effect = None;
        self.world.battle.float_texts.clear();
        self.ui.ai_thought = None;
        self.ui.ai_thought_dimmed = false;
        self.ai_thought_scene_id = None;
        self.ai_thought_gen = self.ai_thought_gen.wrapping_add(1);
        self.last_battle_hud_key = None;
        self.compositor.mark_ui_dirty();
    }

    /// Record a structured gameplay notice in `text_events` (bounded to 128 entries, #218).
    pub fn push_notice(&mut self, kind: &str, text: impl Into<String>) {
        self.next_notice_seq += 1;
        let tick = self.game.as_ref().map(|g| g.tick_count).unwrap_or(0);
        self.text_events.push_back(TextNotice {
            seq: self.next_notice_seq,
            tick,
            kind: kind.to_string(),
            text: text.into(),
        });
        while self.text_events.len() > 128 {
            self.text_events.pop_front();
        }
    }

    /// Return all notices emitted strictly after `after_seq`, along with the latest sequence number (#218).
    pub fn notices_since(&self, after_seq: u64) -> (Vec<TextNotice>, u64) {
        let items = self
            .text_events
            .iter()
            .filter(|n| n.seq > after_seq)
            .cloned()
            .collect();
        (items, self.next_notice_seq)
    }

    pub fn latest_notice_seq(&self) -> u64 {
        self.next_notice_seq
    }

    pub fn set_lang(&mut self, lang: pal_core::Language) {
        self.ui.set_lang(lang);
        self.compositor.fonts.set_prefer_latin(lang.is_en());
        if let Some(g) = self.game.as_mut() {
            g.world.set_lang(lang);
        }
        self.register_catalog();
        // Refresh active Shop / Pawnshop item labels & Dialog Yes/No choices immediately (#176).
        for entry in &mut self.ui.shop_items {
            entry.name = self.ui.catalog.item_name(entry.item_id);
        }
        if !self.ui.dialog.choices.is_empty() && self.ui.dialog.choices.len() == 2 {
            let is_yn = matches!(
                (self.ui.dialog.choices[0].as_str(), self.ui.dialog.choices[1].as_str()),
                ("是", "否") | ("Yes", "No")
            );
            if is_yn {
                self.ui.dialog.choices = if lang.is_en() {
                    vec!["Yes".into(), "No".into()]
                } else {
                    vec!["是".into(), "否".into()]
                };
            }
        }
        self.ui.sync_dialog_layout(&mut self.compositor.fonts, self.ui.hd_mode);
        self.last_battle_hud_key = None;
        self.project();
        self.compositor.mark_ui_dirty();
    }

    pub fn set_hd_mode(&mut self, hd: bool) {
        self.ui.hd_mode = hd;
        self.synth.hd_mode = hd;
        self.compositor.set_hd_mode(hd);
        self.last_battle_hud_key = None;
        self.ui.sync_dialog_layout(&mut self.compositor.fonts, self.ui.hd_mode);
    }

    pub fn set_in_title(&mut self, in_title: bool) {
        if in_title {
            self.reset_session();
            self.world.fbp_override = Some(60);
            self.ui.set_view(UiView::Title);
            self.ui.debug_mode = false;
        }
        if let Some(g) = self.game.as_mut() {
            g.in_title = in_title;
            if in_title {
                g.abort_foreground();
                g.debug_mode = false;
                g.god_mode = false;
                g.recorder.debug_mode = false;
                g.recorder.tainted_by_debug = false;
            }
        }
    }

    /// Single source of truth for whether the runtime is currently on the Title screen flow.
    pub fn is_in_title(&self) -> bool {
        self.game.as_ref().is_some_and(|g| g.in_title)
            || matches!(
                self.ui.view,
                UiView::Title
                    | UiView::TitleOptions
                    | UiView::SaveLoadSlots(pal_ui::SaveSlotMode::LoadFromTitle)
            )
    }

    /// Refresh the Pawnshop sell inventory list after programmatic sells.
    pub fn refresh_pawnshop(&mut self) {
        if self.game.is_some() {
            self.fill_pawnshop();
            self.compositor.mark_ui_dirty();
        }
    }

    pub fn new_game(&mut self, seed: u32) {
        self.reset_session();
        let lang = self.ui.lang;
        let Some(g) = self.game.as_mut() else { return };
        g.start_new_game(seed);
        g.world.set_lang(lang);
        self.ui.set_view(UiView::None);
        self.route_cmds();
        self.project();
    }

    pub fn load_save_json_str(&mut self, text: &str) -> bool {
        let lang = self.ui.lang;
        let Some(g) = self.game.as_mut() else { return false };
        let ok = serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .map(|v| g.load_save_json(&v).is_ok())
            .unwrap_or(false);
        if ok {
            g.world.set_lang(lang);
            self.reset_session();
            self.ui.set_view(UiView::None);
            self.route_cmds();
            self.project();
        }
        ok
    }

    pub fn load_dos_rpg(&mut self, bytes: &[u8]) -> bool {
        let lang = self.ui.lang;
        let Some(g) = self.game.as_mut() else { return false };
        let ok = g.load_dos_rpg(bytes).is_ok();
        if ok {
            g.world.set_lang(lang);
            self.reset_session();
            self.ui.set_view(UiView::None);
            self.route_cmds();
            self.project();
        }
        ok
    }

    pub fn save_json_str(&self, note: &str, ts: &str) -> Option<String> {
        let g = self.game.as_ref()?;
        Some(g.save_json(note, ts).to_string())
    }

    pub fn scene_sprite_ids(&self) -> Vec<u16> {
        let Some(g) = self.game.as_ref() else {
            return Vec::new();
        };
        let mut ids: Vec<u16> = g
            .world
            .current_event_ids()
            .iter()
            .filter_map(|&id| g.world.event(id))
            .map(|e| e.sprite_id)
            .filter(|&s| s > 0)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    pub fn show_toast(&mut self, text: impl Into<String>, ticks: u32) {
        let msg = text.into();
        self.push_notice("toast", msg.clone());
        self.ui.toast_text = Some(msg);
        self.toast_ticks = ticks;
        self.compositor.mark_ui_dirty();
    }

    pub fn is_paused(&self) -> bool {
        self.ui.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        if self.ui.paused != paused {
            self.ui.paused = paused;
            self.compositor.mark_ui_dirty();
        }
    }

    /// Update or clear the persistent HD-only AI thought/commentary subtitle (`think <text>`).
    pub fn set_ai_thought(&mut self, text: Option<String>) {
        let next = text.filter(|t| !t.is_empty());
        self.ui.ai_thought = next;
        self.ui.ai_thought_dimmed = false;
        self.ai_thought_scene_id = if self.ui.ai_thought.is_some() {
            self.game.as_ref().map(|g| g.world.scene_id)
        } else {
            None
        };
        self.ai_thought_gen = self.ai_thought_gen.wrapping_add(1);
    }

    /// Returns `true` when the present-time HD AI thought overlay would draw visible pixels.
    pub fn has_visible_ai_thought_overlay(&self) -> bool {
        let battle_ref = if self.world.battle.active {
            Some(&self.world.battle)
        } else {
            None
        };
        pal_ui::should_draw_ai_thought_overlay(&self.ui, battle_ref, self.compositor.hd_mode)
    }

    /// Composite the HD-only AI thought subtitle bar onto `fb` at present time (or `shot --with-thought`),
    /// then redraw the `DEBUG ENABLED` watermark last if active so cosmetic overlays can never hide it (#245).
    /// Never called inside `render_frame()`, keeping `self.compositor.fb` structurally thought-free.
    pub fn draw_ai_thought_overlay_onto(&mut self, fb: &mut pal_render::framebuffer::Framebuffer) {
        let battle_ref = if self.world.battle.active {
            Some(&self.world.battle)
        } else {
            None
        };
        pal_ui::draw_ai_thought_overlay(
            fb,
            &mut self.compositor.fonts,
            &self.ui,
            battle_ref,
            self.compositor.hd_mode,
        );
        if self.ui.debug_mode {
            let s = if self.compositor.hd_mode { 4 } else { 1 };
            pal_ui::draw_debug_watermark(fb, &mut self.compositor.fonts, s);
        }
    }

    /// Presentation-only toast decay for host loops that pause `tick()` (RNG cutscene,
    /// paused `.repal` replay, replay menu, #205).
    pub fn decay_toast_presentation(&mut self, ticks: u32) {
        if self.toast_ticks > 0 {
            self.toast_ticks = self.toast_ticks.saturating_sub(ticks);
            if self.toast_ticks == 0 {
                self.ui.toast_text = None;
                self.compositor.mark_ui_dirty();
            }
        }
    }

    /// Advance the game core by one fixed 20 ms tick.
    pub fn tick(&mut self, input: TickInput) {
        if self.toast_ticks > 0 {
            self.toast_ticks -= 1;
            if self.toast_ticks == 0 {
                self.ui.toast_text = None;
                self.compositor.mark_ui_dirty();
            }
        }
        if self.ui.step_save_marquee() {
            self.compositor.mark_ui_dirty();
        }
        if self.ui.step_dialog_typewriter(20) {
            self.compositor.mark_ui_dirty();
        }
        let mut intro_just_ended = false;
        if self.battle_intro_ticks > 0 {
            self.battle_intro_ticks -= 1;
            if self.battle_intro_ticks == 0 && self.world.battle.active {
                intro_just_ended = true;
                let role_id = self.pending_battle_role.take().unwrap_or(0);
                self.ui.open_battle_for_role(role_id);
                // SDLPAL `battle.c:746,766,776`: first `PAL_BattleStartFrame()` runs immediately
                // after the intro transition without waiting another `BATTLE_FRAME_TIME` (40 ms).
                if let Some(g) = self.game.as_ref() {
                    if g.world.screen_wave > 0 && g.world.screen_wave < 256 {
                        self.wave_phase_ticks += 1;
                        self.wave_menu_sub_ticks = 0;
                    }
                }
                self.compositor.mark_ui_dirty();
            }
        }
        let Some(g) = self.game.as_mut() else { return };
        let prev_auto_frame = g.auto_frame_num();
        let prev_fade_alpha = g.world.view.fade_alpha;
        g.menu_open = is_menu_view(&self.ui.view);
        g.vmc.fade_phase_snapped = self.wave_menu_phase_snapped;
        g.tick(&input);
        if g.world.screen_wave > 0 && g.world.screen_wave < 256 {
            let cur_auto_frame = g.auto_frame_num();
            let fade_in_ended = prev_fade_alpha > 0.0
                && prev_fade_alpha < 1.0
                && g.world.view.fade_alpha == 0.0;
            if fade_in_ended {
                // SDLPAL `scene.c:511` + `PAL_GameMain` after `PAL_FadeIn` returns:
                // reset the 100 ms menu-exit phase snap and advance `PAL_ApplyWave` by 1 in
                // addition to any `cur_auto_frame` tick that fires on the same exit frame.
                self.wave_phase_ticks += 1;
                self.wave_menu_sub_ticks = 0;
                self.wave_menu_phase_snapped = false;
            }
            if cur_auto_frame > prev_auto_frame {
                self.wave_phase_ticks += (cur_auto_frame - prev_auto_frame) as u64;
                self.wave_menu_sub_ticks = 0;
            } else if fade_in_ended {
                self.wave_phase_ticks += 1;
            } else if self.world.battle.active
                && self.battle_intro_ticks == 0
                && !intro_just_ended
                && matches!(self.ui.view, UiView::None | UiView::BattleHud(_))
            {
                // Authentic SDLPAL `battle.c:85,586,771`: `PAL_BattleMakeScene()` calls
                // `PAL_ApplyWave(g_Battle.lpSceneBuf)` every `BATTLE_FRAME_TIME` (40 ms = 2 ticks).
                self.wave_menu_sub_ticks += 1;
                if self.wave_menu_sub_ticks >= 2 {
                    self.wave_menu_sub_ticks = 0;
                    self.wave_phase_ticks += 1;
                    self.render_dirty = true;
                }
            } else if matches!(self.ui.view, UiView::ItemGrid | UiView::MagicGrid) {
                // Authentic SDLPAL `itemmenu.c:423` / `magicmenu.c:448`: these two menus call
                // `PAL_MakeScene()` every 100 ms (`FRAME_TIME`), advancing `PAL_ApplyWave` while open.
                self.wave_menu_sub_ticks += 1;
                if self.wave_menu_sub_ticks >= 5 {
                    self.wave_menu_sub_ticks = 0;
                    self.wave_phase_ticks += 1;
                    self.render_dirty = true;
                }
            }
        }
        self.route_cmds();
        // Authentic SDLPAL `PAL_CLASSIC` `fight.c:1772-1800`: propagate `F`/`R`/`Q` to every
        // remaining hero awaiting a command in the same round, then clear once execution begins.
        if let Some(rk) = self.classic_battle_round_key {
            self.flush_projection();
            let selecting = self
                .game
                .as_ref()
                .is_some_and(|g| g.battle_selecting_actions());
            if !self.world.battle.active || !selecting {
                self.classic_battle_round_key = None;
            } else if self.world.battle.prompting
                && matches!(self.ui.view, UiView::BattleHud(pal_ui::BattleSubPhase::CommandWheel))
            {
                let next_action = if rk == UiKey::BattleForce {
                    self.classic_battle_force_action().unwrap_or(UiAction::None)
                } else {
                    self.ui.on_key(rk, &self.state, Some(&mut self.world.battle))
                };
                if next_action == UiAction::None || !self.consume_ui_action(&next_action) {
                    self.classic_battle_round_key = None;
                }
            }
        }
        self.render_dirty = true;
    }

    fn classic_battle_force_action(&mut self) -> Option<UiAction> {
        if !self.world.battle.prompting {
            return None;
        }
        let hero_idx = self.world.battle.active_hero;
        let role_id = self.world.battle.heroes.get(hero_idx).map(|h| h.role_id as usize)?;
        let target = self
            .world
            .battle
            .enemies
            .iter()
            .position(|e| e.alive)
            .unwrap_or(0);
        let picked = self.game.as_mut().and_then(|g| g.pick_auto_magic(role_id, 60));
        if let Some(mem) = self.ui.battle_memory.get_mut(role_id) {
            mem.enemy_cursor = target;
            if let Some(magic_id) = picked {
                mem.cmd_cursor = 1;
                mem.last_magic_id = magic_id;
            } else {
                mem.cmd_cursor = 0;
            }
        }
        Some(if let Some(magic_id) = picked {
            UiAction::BattleCastMagic {
                magic_id,
                enemy_idx: target,
            }
        } else {
            UiAction::BattleAttack { enemy_idx: target }
        })
    }

    pub fn reply(&mut self, r: HostReply) {
        let Some(g) = self.game.as_mut() else { return };
        g.reply(r);
        self.route_cmds();
        self.project();
    }

    /// Handle a UI key event. Returns `Some(action)` when the platform host must execute it
    /// (e.g. `NewGame`, `SaveSlot`, `LoadSlot`, `ToggleHdMode`, `ToggleMusic`, `ToggleSfx`,
    /// `ToggleLanguage`, `ReturnToTitle`).
    pub fn on_key(&mut self, key: UiKey) -> Option<UiAction> {
        self.flush_projection();
        let prev_view = self.ui.view.clone();
        let action = {
            let battle_opt = if self.world.battle.active {
                Some(&mut self.world.battle)
            } else {
                None
            };
            self.ui.on_key(key, &self.state, battle_opt)
        };
        // Authentic SDLPAL `itemmenu.c:417-442` / `magicmenu.c:444-480`:
        // `dwTime = SDL_GetTicks()` before the loop causes entry to call `PAL_MakeScene()` twice
        // immediately (+2), and any key press inside the menu breaks `SDL_Delay` (+1).
        let is_wave_menu = |v: &UiView| matches!(v, UiView::ItemGrid | UiView::MagicGrid);
        let exited_wave_menu = is_wave_menu(&prev_view) && matches!(self.ui.view, UiView::None);
        let battle_status_edge = self.world.battle.active
            && ((matches!(prev_view, UiView::BattleHud(_)) && matches!(self.ui.view, UiView::StatusFbp000))
                || (matches!(prev_view, UiView::StatusFbp000) && matches!(self.ui.view, UiView::BattleHud(_))));
        if self.world.screen_wave > 0 && self.world.screen_wave < 256 {
            let entered = !is_wave_menu(&prev_view) && is_wave_menu(&self.ui.view);
            let navigated = is_wave_menu(&prev_view)
                && is_wave_menu(&self.ui.view)
                && matches!(key, UiKey::Up | UiKey::Down | UiKey::Left | UiKey::Right);
            if entered {
                self.wave_phase_ticks += 2;
                self.wave_menu_sub_ticks = 0;
            } else if navigated || exited_wave_menu || battle_status_edge {
                // When SDLPAL's `dwTime` is snapped to an exact 100 ms boundary (after exiting
                // `ItemGrid`/`MagicGrid`/`StatusFbp000`), exiting a wave menu at `sub_ticks >= 4`
                // finishes `SDL_TICKS_PASSED` and runs one extra `PAL_MakeScene()` before returning.
                let extra = if exited_wave_menu
                    && self.wave_menu_sub_ticks >= 4
                    && self.wave_menu_phase_snapped
                {
                    1
                } else {
                    0
                };
                self.wave_phase_ticks += 1 + extra;
                self.wave_menu_sub_ticks = 0;
            }
        }
        if matches!(
            prev_view,
            UiView::ItemGrid
                | UiView::MagicGrid
                | UiView::StatusFbp000
                | UiView::EquipFbp001
                | UiView::EquipItemTarget { .. }
        ) && matches!(self.ui.view, UiView::None)
        {
            self.wave_menu_phase_snapped = true;
        }
        // Authentic SDLPAL `uibattle.c:722-775,1171-1180`: `F` (`BattleForce`) selects magic via
        // `PAL_BattleUIPickAutoMagic(role, 60)` (skipping `cost_mp == 1`, checking `base_damage > 0`,
        // and scoring `base_damage + RandomLong(0, 60)` so RNG stays aligned with SDLPAL).
        let mut action = action;
        if self.world.battle.active
            && matches!(prev_view, UiView::BattleHud(pal_ui::BattleSubPhase::CommandWheel))
            && key == UiKey::BattleForce
        {
            if let Some(forced) = self.classic_battle_force_action() {
                action = forced;
            }
        }
        self.apply_internal_ui_action(&action);
        // Authentic SDLPAL `itemmenu.c:432-445` vs `magicmenu.c:464-467`:
        // `PAL_ItemSelectMenu` checks `w != 0xFFFF` *after* waiting one `FRAME_TIME` (100 ms),
        // whereas `PAL_MagicSelectionMenu` returns immediately before the wait loop.
        if matches!(prev_view, UiView::ItemGrid) && matches!(self.ui.view, UiView::None) {
            if let Some(g) = self.game.as_mut() {
                g.set_auto_cd(pal_core::game::AUTO_TICKS + 1);
            }
        }
        self.compositor.mark_ui_dirty();
        if self.active() && self.consume_ui_action(&action) {
            // Authentic SDLPAL `PAL_CLASSIC` `fight.c:1772-1800`: `F` (Force), `R` (Repeat),
            // and `Q` (Flee) from `CommandWheel` apply to all remaining heroes in the round.
            if self.world.battle.active
                && matches!(prev_view, UiView::BattleHud(pal_ui::BattleSubPhase::CommandWheel))
                && matches!(key, UiKey::BattleForce | UiKey::BattleRepeat | UiKey::BattleFlee)
            {
                self.classic_battle_round_key = Some(key);
            }
            return None;
        }
        if action == UiAction::None {
            None
        } else {
            Some(action)
        }
    }

    /// Handle a UI pointer event in logical `320x200` coordinates.
    pub fn on_pointer(&mut self, ev: PointerEvent) -> Option<UiAction> {
        self.flush_projection();
        self.ui.dirty = false;
        let action = {
            let battle_opt = if self.world.battle.active {
                Some(&mut self.world.battle)
            } else {
                None
            };
            self.ui.on_pointer(ev, &self.state, battle_opt)
        };
        self.apply_internal_ui_action(&action);
        if self.ui.dirty || action != UiAction::None {
            self.compositor.mark_ui_dirty();
            if self.active() && self.consume_ui_action(&action) {
                return None;
            }
        }
        if action == UiAction::None {
            None
        } else {
            Some(action)
        }
    }

    fn apply_internal_ui_action(&mut self, action: &UiAction) {
        match action {
            UiAction::ToggleHdMode => {
                self.compositor.set_hd_mode(self.ui.hd_mode);
                self.last_battle_hud_key = None;
            }
            UiAction::ReturnToTitle => {
                self.world.battle.active = false;
                self.world.fbp_override = Some(60);
                self.last_battle_hud_key = None;
            }
            UiAction::NewGame => {
                self.world.fbp_override = None;
            }
            _ => {}
        }
    }

    /// Handle commands emitted by `pal_core::game::Game`: UI-facing ones directly here,
    /// platform-facing ones queued in `self.out_cmds`.
    pub fn route_cmds(&mut self) {
        let Some(g) = self.game.as_mut() else { return };
        let cmds = g.drain_cmds();
        let mut ui_changed = false;
        for c in cmds {
            match c {
                HostCmd::ShowDialogue {
                    speaker,
                    text,
                    side,
                    portrait,
                } => {
                    let p = if portrait > 0 { Some(portrait as u16) } else { None };
                    // SDLPAL `text.c:888,1320`: both `kDialogUpper` (`1`) and `kDialogCenter` (`0`)
                    // render in the upper portion of the screen; only `kDialogLower` (`2`) is bottom (#120).
                    self.ui.open_dialog(speaker, text, p, side != 2);
                    self.ui.dialog.centered = side == 0;
                    self.ui.dialog.classic_delay_ms_override = self.game.as_ref().and_then(|g| g.last_say_typewriter_delay_ms);
                    self.ui.sync_dialog_layout(&mut self.compositor.fonts, self.ui.hd_mode);
                    ui_changed = true;
                }
                HostCmd::HideDialogue => {
                    self.ui.dialog.choices.clear();
                    self.ui.dialog.choice_cursor = 0;
                    if matches!(self.ui.view, UiView::Dialog) {
                        self.ui.set_view(UiView::None);
                    }
                    ui_changed = true;
                }
                HostCmd::AskYesNo => {
                    self.ui.dialog.choices = if self.ui.lang.is_en() {
                        vec!["Yes".into(), "No".into()]
                    } else {
                        vec!["是".into(), "否".into()]
                    };
                    self.ui.dialog.choice_cursor = 0;
                    self.ui.set_view(UiView::Dialog);
                    ui_changed = true;
                }
                HostCmd::OpenShop(id) => {
                    let g = self.game.as_ref().unwrap();
                    self.ui.shop_items.clear();
                    self.ui.shop_cursor = 0;
                    if let Some(shop) = g.data.shops.get(&(id.max(0) as u16)) {
                        for e in shop.items.iter().filter(|e| e.item_id > 0) {
                            let it = g.data.items.get(&e.item_id);
                            let name = {
                                let n = g.item_display_name(e.item_id);
                                if n.is_empty() { format!("Item #{}", e.item_id) } else { n }
                            };
                            let price = it
                                .map(|i| i.price)
                                .filter(|&p| p != 0)
                                .unwrap_or(100)
                                .max(10) as u32;
                            self.ui.shop_items.push(ShopEntry {
                                item_id: e.item_id,
                                name,
                                price,
                                count: 1,
                            });
                        }
                    }
                    self.ui.set_view(UiView::Shop);
                    self.shop_open = true;
                    ui_changed = true;
                }
                HostCmd::OpenPawnshop => {
                    self.fill_pawnshop();
                    self.ui.set_view(UiView::PawnshopSell);
                    self.shop_open = true;
                    ui_changed = true;
                }
                HostCmd::Toast(t) => {
                    self.push_notice("toast", t.clone());
                    self.ui.toast_text = Some(t);
                    self.toast_ticks = 90;
                    ui_changed = true;
                }
                HostCmd::BattleStarted => {
                    self.push_notice("battle_started", "battle started");
                    self.world.battle.active = true;
                    self.world.fbp_override = None;
                    // Clear any stale overworld toast so it never hides the battle Spell Name Banner.
                    self.ui.toast_text = None;
                    self.toast_ticks = 0;
                    // SDLPAL `battle.c:695`: `PAL_BattleMakeScene()` runs once before the intro delay.
                    // Read `g.world.screen_wave` directly since `route_cmds()` runs before `flush_projection()`.
                    let sw = self
                        .game
                        .as_ref()
                        .map(|g| g.world.screen_wave)
                        .unwrap_or(self.world.screen_wave as i32);
                    if sw > 0 && sw < 256 {
                        self.wave_phase_ticks += 1;
                        self.wave_menu_sub_ticks = 0;
                    }
                    // SDLPAL `battle.c:702,707`: `UTIL_Delay(200)` + `VIDEO_SwitchScreen(5)`
                    // (`6 * (5 + 1) * 10 = 360 ms`) = 560 ms (28 ticks) before command UI.
                    self.battle_intro_ticks = 28;
                    ui_changed = true;
                }
                HostCmd::BattleEnded => {
                    self.push_notice("battle_ended", "battle ended");
                    self.world.battle.active = false;
                    self.battle_intro_ticks = 0;
                    self.pending_battle_role = None;
                    self.world.battle.active_effect = None;
                    self.world.battle.spell_banner = None;
                    self.world.battle.dim_bg = false;
                    self.world.battle.bg_color_shift = 0;
                    self.world.battle.prompting = false;
                    self.world.battle.float_texts.clear();
                    if matches!(self.ui.view, UiView::BattleHud(_) | UiView::BattleVictory) {
                        self.ui.set_view(UiView::None);
                    }
                    self.last_battle_hud_key = None;
                    ui_changed = true;
                }
                HostCmd::BattlePrompt { hero } => {
                    self.world.battle.active_hero = hero;
                    let role_id = self
                        .game
                        .as_ref()
                        .and_then(|g| g.world.party.get(hero))
                        .map(|m| m.role_id as usize)
                        .unwrap_or(0);
                    if self.battle_intro_ticks > 0 {
                        self.pending_battle_role = Some(role_id);
                    } else {
                        self.ui.open_battle_for_role(role_id);
                        ui_changed = true;
                    }
                }
                HostCmd::BattleVictory {
                    exp,
                    cash,
                    level_ups,
                } => {
                    let lv_summary = if level_ups.is_empty() {
                        format!("EXP +{exp}, Wen +{cash}")
                    } else {
                        format!("EXP +{exp}, Wen +{cash}; {}", level_ups.join("; "))
                    };
                    self.push_notice("battle_victory", lv_summary);
                    self.ui.battle_victory = pal_ui::BattleVictoryInfo {
                        exp,
                        cash,
                        level_ups,
                    };
                    self.ui.set_view(UiView::BattleVictory);
                    self.victory_open = true;
                    ui_changed = true;
                }
                other => {
                    match &other {
                        HostCmd::LoadScene { scene_id, .. } => {
                            let sname = self
                                .game
                                .as_ref()
                                .and_then(|g| g.data.scenes.get(scene_id))
                                .map(|s| s.name.clone())
                                .unwrap_or_else(|| format!("Scene #{scene_id}"));
                            self.push_notice("scene_changed", format!("#{scene_id} {sname}"));
                            // Clear any transient toast from the previous room/battle on scene transition.
                            self.ui.toast_text = None;
                            self.toast_ticks = 0;
                            // Clear an older AI thought when entering a different scene (only if it predates scene entry).
                            if self.ui.ai_thought.is_some() && self.ai_thought_scene_id != Some(*scene_id) {
                                self.ui.ai_thought = None;
                                self.ui.ai_thought_dimmed = false;
                                self.ai_thought_scene_id = None;
                                self.ai_thought_gen = self.ai_thought_gen.wrapping_add(1);
                            }
                            ui_changed = true;
                        }
                        HostCmd::PlayRng { id, .. } => {
                            self.push_notice("rng", format!("RNG #{id}"));
                        }
                        HostCmd::GameOver => {
                            self.push_notice("game_over", "game over");
                        }
                        HostCmd::ReturnToTitle => {
                            self.push_notice("return_to_title", "return to title");
                        }
                        _ => {}
                    }
                    self.out_cmds.push_back(other);
                }
            }
        }
        if ui_changed {
            self.compositor.mark_ui_dirty();
        }
    }

    fn fill_pawnshop(&mut self) {
        let g = self.game.as_ref().unwrap();
        self.ui.shop_items.clear();
        for (&id, &n) in g.world.inventory.iter().filter(|(_, &n)| n > 0) {
            let Some(it) = g.data.items.get(&id) else { continue };
            // Protect unsellable quest/key items and zero-price story items.
            if !it.sellable || it.price <= 0 {
                continue;
            }
            let name = g.item_display_name(id);
            let price = (it.price / 2).max(1) as u32;
            self.ui.shop_items.push(ShopEntry {
                item_id: id,
                name,
                price,
                count: n.clamp(0, u16::MAX as i32) as u16,
            });
        }
        if self.ui.shop_items.is_empty() {
            self.ui.shop_cursor = 0;
        } else if self.ui.shop_cursor >= self.ui.shop_items.len() {
            self.ui.shop_cursor = self.ui.shop_items.len() - 1;
        }
    }

    pub fn consume_ui_action(&mut self, action: &UiAction) -> bool {
        let Some(g) = self.game.as_mut() else { return false };
        let party_role = |g: &Game, idx: usize| {
            g.world
                .party
                .get(idx)
                .map(|m| m.role_id as usize)
                .unwrap_or(g.world.leader_role() as usize)
        };
        let handled = match *action {
            UiAction::DialogAdvance => {
                if std::mem::take(&mut self.victory_open) {
                    g.reply(HostReply::ModalDone);
                    if matches!(self.ui.view, UiView::Dialog) {
                        self.ui.set_view(UiView::None);
                    }
                } else if matches!(g.waiting_on(), Some(Wait::Dialogue)) {
                    g.reply(HostReply::DialogueDone);
                    // Preserve `prev_dialog` across consecutive lines in the same conversation
                    // when the VM immediately queues the next `ShowDialogue` (#120 / SDLPAL dual-speaker).
                    if !matches!(g.waiting_on(), Some(Wait::Dialogue)) {
                        if matches!(self.ui.view, UiView::Dialog) {
                            self.ui.set_view(UiView::None);
                        }
                        let entering_fade_out = g.is_fading_out();
                        if entering_fade_out {
                            self.ui.classic_fade_dialog = true;
                            self.compositor.mark_ui_dirty();
                        } else {
                            self.ui.prev_dialog = None;
                            self.ui.classic_fade_dialog = false;
                        }
                    }
                } else if matches!(self.ui.view, UiView::Dialog) {
                    self.ui.set_view(UiView::None);
                }
                true
            }
            UiAction::DialogPickChoice(idx) => {
                self.ui.dialog.choices.clear();
                if matches!(self.ui.view, UiView::Dialog) {
                    self.ui.set_view(UiView::None);
                }
                g.reply(HostReply::Choice(idx == 0));
                true
            }
            UiAction::UseItem { item_id, role_idx } => {
                let in_target = matches!(self.ui.view, UiView::FieldItemTarget { .. });
                let r = party_role(g, role_idx);
                if !in_target {
                    self.ui.set_view(UiView::None);
                    g.menu_open = false;
                }
                g.use_item(item_id, Some(r));
                true
            }
            UiAction::EquipItem {
                item_id,
                role_idx,
                slot,
            } => {
                let equip_target = match self.ui.view {
                    UiView::EquipItemTarget { target_idx, .. } => Some(target_idx),
                    _ => None,
                };
                let r = party_role(g, role_idx);
                let prev_equipped = g
                    .world
                    .roles
                    .get(r)
                    .and_then(|role| role.equipment.get(slot))
                    .copied()
                    .unwrap_or(0);
                let ok = g.equip_from_menu(r, item_id);
                // Authentic SDLPAL `uigame.c:1859,2042-2045` & `script.c:809`:
                // `PAL_EquipItemMenu` stays open holding `wLastUnequippedItem` (0 exits on next key).
                if let (true, Some(target_idx)) = (ok, equip_target) {
                    self.ui.set_view(UiView::EquipItemTarget {
                        item_id: prev_equipped,
                        target_idx,
                    });
                }
                true
            }
            UiAction::CastMagic {
                magic_id,
                role_idx,
                target_idx,
            } => {
                let r = party_role(g, role_idx);
                let t = target_idx.map(|ti| party_role(g, ti));
                g.cast_field_magic(r, magic_id, t);
                true
            }
            UiAction::BuyItem { item_id, price } => {
                g.buy_item(item_id, price);
                true
            }
            UiAction::SellItem { item_id, price } => {
                g.sell_item(item_id, price);
                self.fill_pawnshop();
                true
            }
            UiAction::BattleAttack { enemy_idx } => {
                g.battle_command(BattleCmd::Attack { target: enemy_idx })
            }
            UiAction::BattleCastMagic {
                magic_id,
                enemy_idx,
            } => g.battle_command(BattleCmd::Magic {
                magic: magic_id,
                target: enemy_idx,
            }),
            UiAction::BattleCoop { enemy_idx } => {
                g.battle_command(BattleCmd::Coop { target: enemy_idx })
            }
            UiAction::BattleUseItem { item_id } => {
                g.battle_command(BattleCmd::Item { item: item_id })
            }
            UiAction::BattleUseItemTarget { item_id, target } => {
                g.battle_command(BattleCmd::ItemTarget {
                    item: item_id,
                    target,
                })
            }
            UiAction::BattleDefend => g.battle_command(BattleCmd::Defend),
            UiAction::BattleFlee => {
                let ok = g.battle_command(BattleCmd::Flee);
                if ok && matches!(self.ui.view, UiView::BattleHud(_)) {
                    self.ui.set_view(UiView::None);
                }
                ok
            }
            UiAction::BattleAuto => g.battle_command(BattleCmd::Auto),
            UiAction::BattleCancelAuto => {
                if g.battle_cancel_auto() {
                    true
                } else {
                    g.battle_cancel_prev_hero()
                }
            }
            _ => false,
        };
        self.after_ui();
        handled
    }

    pub fn after_ui(&mut self) {
        let Some(g) = self.game.as_mut() else { return };
        if self.shop_open && !matches!(self.ui.view, UiView::Shop | UiView::PawnshopSell) {
            self.shop_open = false;
            g.reply(HostReply::ModalDone);
        }
        g.menu_open = is_menu_view(&self.ui.view);
        self.route_cmds();
        self.project();
    }

    pub fn flush_projection(&mut self) {
        if std::mem::take(&mut self.render_dirty) {
            self.project();
        }
    }

    pub fn project(&mut self) {
        self.render_dirty = false;
        let Some(g) = self.game.as_ref() else { return };
        let w = &g.world;
        let v = &w.view;
        // Authentic SDLPAL `script.c:1878`: while a deferred `0x0059` scene change is still
        // fading out via `0x0050` (`PAL_FadeOut`), keep projecting the OLD scene and only update
        // fade parameters so the old map fades to black before the new map loads.
        if g.vmc.pending_load_scene.is_some() {
            let wr = &mut self.world;
            wr.fade_alpha = v.fade_alpha.clamp(0.0, 1.0);
            wr.fade_color = Color::rgba(v.fade_color[0], v.fade_color[1], v.fade_color[2], 255);
            return;
        }
        g.project_render_state(&mut self.state);
        let new_dbg = g.debug_mode || g.recorder.tainted_by_debug;
        if self.ui.debug_mode != new_dbg {
            self.ui.debug_mode = new_dbg;
            self.compositor.mark_ui_dirty();
        }
        let wr = &mut self.world;
        if let Some(sc) = w.scenes.get(&w.scene_id) {
            wr.map_id_override = (sc.map_id > 0).then_some(sc.map_id);
            wr.ev_start = sc.event_start;
            wr.ev_end = sc.event_end;
        }
        if matches!(
            self.ui.view,
            UiView::Title
                | UiView::TitleOptions
                | UiView::SaveLoadSlots(pal_ui::SaveSlotMode::LoadFromTitle)
        ) {
            wr.fbp_override = Some(60);
        } else {
            wr.fbp_override = (v.active_fbp >= 0).then_some(v.active_fbp as u16);
        }
        wr.cam_override = v.cam_override;
        wr.fade_alpha = v.fade_alpha.clamp(0.0, 1.0);
        wr.fade_color = Color::rgba(v.fade_color[0], v.fade_color[1], v.fade_color[2], 255);
        wr.crossfade_alpha = v.crossfade_alpha.clamp(0.0, 1.0);
        wr.crossfade_seq = v.crossfade_seq;
        wr.night_palette = w.night_palette;
        wr.screen_wave = w.screen_wave.clamp(0, 255) as u16;
        wr.wave_index = Some(self.wave_phase_ticks.saturating_sub(1) as usize % 32);
        wr.wave_amplitude = if w.screen_wave > 0 {
            (w.screen_wave as f32 * 1.8).min(16.0)
        } else {
            0.0
        };
        if v.shake_ticks > 0 {
            let t = g.tick_count as f32 * 20.0;
            let lvl = v.shake_level as f32;
            wr.shake_offset = (
                ((t * 0.09).sin() * (lvl * 2.0 + 2.0)).round() as i32,
                ((t * 0.12).cos() * (lvl * 2.0 + 1.0)).round() as i32,
            );
        } else {
            wr.shake_offset = (0, 0);
        }
        self.project_battle();
        self.sync_battle_hud_dirty();
    }

    fn project_battle(&mut self) {
        use pal_core::game::battle::{EnemyPose, HeroPose};
        let Some(g) = self.game.as_ref() else { return };
        let Some(b) = g.battle.as_ref() else {
            if !matches!(self.ui.view, UiView::BattleHud(_)) {
                let bv = &mut self.world.battle;
                bv.active = false;
                bv.prompting = false;
                bv.dim_bg = false;
                bv.bg_color_shift = 0;
                bv.spell_banner = None;
                bv.shake_offset = (0, 0);
                bv.active_effect = None;
                bv.float_texts.clear();
            }
            return;
        };
        let bv = &mut self.world.battle;
        bv.active = true;
        bv.battlefield_fbp = g.world.battlefield_id.max(0) as u16;
        bv.active_hero = b.active_hero;
        bv.prompting = b.prompting.is_some();
        bv.auto_battle = b.is_auto_repeat();
        bv.dim_bg = b.dim_bg;
        bv.bg_color_shift = b.bg_color_shift;
        bv.spell_banner = b.spell_banner.clone();
        // Clear target cursor whenever not actively choosing an enemy/ally target (#172).
        if !matches!(
            self.ui.view,
            UiView::BattleHud(
                pal_ui::BattleSubPhase::SelectEnemyForAttack
                    | pal_ui::BattleSubPhase::SelectEnemyForCoop
                    | pal_ui::BattleSubPhase::SelectEnemyForMagic(_)
                    | pal_ui::BattleSubPhase::SelectEnemyForItem(_)
            )
        ) {
            bv.selected_enemy = None;
        }
        if !matches!(
            self.ui.view,
            UiView::BattleHud(
                pal_ui::BattleSubPhase::SelectAllyForMagic(_)
                    | pal_ui::BattleSubPhase::SelectAllyForItem(_)
            )
        ) {
            bv.selected_ally = None;
        }
        if b.shake_ticks > 0 {
            let t = b.anim_tick as f32 * 1.4;
            let amp = (b.shake_level as f32).max(1.0) * 1.6;
            bv.shake_offset = (
                (t.sin() * amp).round() as i32,
                ((t * 1.3).cos() * amp * 0.7).round() as i32,
            );
        } else {
            bv.shake_offset = (0, 0);
        }
        let u16c = |v: i32| v.clamp(0, u16::MAX as i32) as u16;
        bv.target_blink = (g.tick_count / 2) & 1 == 1;
        bv.enemies = b
            .enemies
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let idle_n = e.idle_frames.max(1) as u32;
                let speed = (e.idle_anim_speed.max(1) as u32).saturating_mul(2).max(6);
                let frame = match e.pose {
                    EnemyPose::Idle => ((b.anim_tick / speed) % idle_n) as usize,
                    EnemyPose::Attack => {
                        let atk_n = e.attack_frames.max(1) as u32;
                        let step = ((14u32.saturating_sub(e.pose_ticks as u32)) / 4) % atk_n;
                        (idle_n + step) as usize
                    }
                    EnemyPose::Magic => {
                        let mag_n = e.magic_frames.max(e.attack_frames).max(1) as u32;
                        let step = ((12u32.saturating_sub(e.pose_ticks as u32)) / 4) % mag_n;
                        (idle_n + step) as usize
                    }
                    EnemyPose::Hurt => 0,
                };
                let mut statuses: Vec<u16> = e
                    .statuses
                    .iter()
                    .filter(|(_, &turns)| turns > 0)
                    .map(|(&st, _)| st)
                    .collect();
                if !e.poisons.is_empty() {
                    statuses.push(99);
                }
                let recoil = if e.pose == EnemyPose::Hurt && e.flash > 0 { (-4, -2) } else { (0, 0) };
                BattleEnemyVisual {
                    slot: i,
                    sprite_id: e.sprite_id,
                    frame,
                    x: e.x + e.lunge.0 + recoil.0,
                    y: e.y + e.lunge.1 + recoil.1,
                    hp: u16c(e.hp),
                    max_hp: u16c(e.max_hp.max(1)),
                    alive: e.hp > 0,
                    flash: e.flash > 0,
                    name: g.enemy_display_name(e.enemy_id, &e.name, &e.name_hant),
                    fade_out: if e.hp <= 0 { e.death_fade } else { 0 },
                    statuses,
                }
            })
            .collect();
        bv.heroes = b
            .heroes
            .iter()
            .filter_map(|h| {
                let r = g.world.roles.get(h.role)?;
                // Authentic 1995 DOS PAL `F.MKF` frame indices:
                // 0=Idle, 1=LowHP(<20%), 2=KO/Dead, 3=Defend, 4=Hurt,
                // 5=CastPrep, 6=CastRelease, 7=AtkPrep, 8=AtkLunge, 9=AtkSlash.
                let frame = if r.hp <= 0 {
                    2
                } else {
                    match h.pose {
                        HeroPose::Hurt => 4,
                        HeroPose::AttackPrep => 7,
                        HeroPose::AttackLunge => 8,
                        HeroPose::AttackSlash => 9,
                        HeroPose::CastPrep => 5,
                        HeroPose::CastRelease => 6,
                        HeroPose::Defend => 3,
                        HeroPose::Idle => {
                            if h.defending {
                                3
                            } else if r.hp * 5 < r.max_hp.max(1) {
                                1
                            } else {
                                0
                            }
                        }
                    }
                };
                let mut statuses: Vec<u16> = r
                    .statuses
                    .iter()
                    .filter(|(_, &turns)| turns > 0)
                    .map(|(&st, _)| st)
                    .collect();
                let has_visible_poison = r.poisons.iter().any(|pid| {
                    g.data
                        .poisons
                        .get(pid)
                        .map(|p| p.poison_level <= 3)
                        .unwrap_or(!matches!(pid, 561..=564))
                });
                if has_visible_poison {
                    statuses.push(99);
                }
                let recoil = if h.pose == HeroPose::Hurt && h.flash > 0 { (4, 2) } else { (0, 0) };
                Some(BattleHeroVisual {
                    role_id: h.role as u16,
                    sprite_id: r.battle_sprite_f,
                    frame,
                    x: h.x + h.lunge.0 + recoil.0,
                    y: h.y + h.lunge.1 + recoil.1,
                    hp: u16c(r.hp),
                    max_hp: u16c(r.max_hp.max(1)),
                    mp: u16c(r.mp),
                    max_mp: u16c(r.max_mp.max(1)),
                    flash: h.flash > 0,
                    color_shift: if h.color_shift_ticks > 0 {
                        ((20 - h.color_shift_ticks) / 2 + 1).clamp(1, 10)
                    } else {
                        0
                    },
                    name: g.role_display_name(h.role),
                    avatar_rgm: r.avatar_rgm,
                    atb_pct: h.atb_pct,
                    defending: h.defending,
                    statuses,
                })
            })
            .collect();
        bv.active_effect = b.fire.map(|f| BattleEffectVisual {
            fire_id: f.fire_id,
            frame: f.frame as usize,
            x: f.x,
            y: f.y,
            alpha: 255,
            target_all: f.target_all,
            target_enemy: f.target_enemy,
            is_summon: f.is_summon,
            summon_sprite: f.summon_sprite,
            summon_x_offset: f.summon_x_offset,
            summon_y_offset: f.summon_y_offset,
        });
        bv.float_texts = b
            .float_texts
            .iter()
            .map(|ft| BattleFloatText {
                x: ft.x,
                y: ft.y - ft.age / 2,
                text: ft.text.clone(),
                color: rgb(ft.color),
            })
            .collect();
    }

    #[inline]
    fn in_battle_hud(&self) -> bool {
        self.world.battle.active || matches!(self.ui.view, UiView::BattleHud(_))
    }

    /// Compute a deterministic 64-bit fingerprint of every input read by `pal_ui::draw_ui`
    /// while a battle (or `UiView::BattleHud`) is active, so `compositor.ui_layer` is only
    /// re-rasterized when visible battle HUD state actually changes instead of unconditionally
    /// at 50 Hz.
    fn compute_battle_hud_key(&self) -> u64 {
        let mut h = Fnv64::new();
        h.bool(self.compositor.hd_mode);
        h.u64(self.compositor.cache.generation);
        h.u8(match self.ui.lang {
            pal_core::Language::ZhHans => 0,
            pal_core::Language::ZhHant => 1,
            pal_core::Language::En => 2,
        });
        h.bool(self.ui.dirty);
        h.bool(self.ui.paused);
        h.bool(self.ui.debug_mode);
        h.opt_str(self.ui.toast_text.as_deref());

        hash_ui_view(&mut h, &self.ui.view);

        let b = &self.world.battle;
        h.bool(b.active);
        h.bool(b.prompting);
        h.usize(b.active_hero);
        h.bool(b.auto_battle);
        h.opt_str(b.spell_banner.as_deref());
        h.opt_usize(b.selected_enemy);
        h.opt_usize(b.selected_ally);

        // `target_blink` drives ally targeting and the blinking active-hero arrow (`uibattle.c:997-1000`).
        if b.prompting {
            h.bool(b.target_blink);
        }

        // Party strip (PLAYERINFOBOX), co-op availability, active arrow, ally hitboxes/banner.
        h.usize(b.heroes.len());
        for hero in &b.heroes {
            h.u16(hero.role_id);
            h.u16(hero.avatar_rgm);
            h.u16(hero.hp);
            h.u16(hero.max_hp);
            h.u16(hero.mp);
            h.u16(hero.max_mp);
            h.u8(hero.atb_pct);
            if let Some(r) = self.state.roles.get(hero.role_id as usize) {
                h.u16(r.level);
            }
            h.usize(hero.statuses.len());
            for &st in &hero.statuses {
                h.u16(st);
            }
            if b.prompting {
                h.i32(hero.x);
                h.i32(hero.y);
                h.str(&hero.name);
            }
        }

        // Enemy alive state & prompting hitboxes / target banner.
        h.usize(b.enemies.len());
        for enemy in &b.enemies {
            h.bool(enemy.alive);
            if b.prompting {
                h.i32(enemy.x);
                h.i32(enemy.y);
                h.str(&enemy.name);
            }
        }

        // Battle menu cursors and active sub-view payload.
        h.usize(self.ui.battle_cmd_cursor);
        h.usize(self.ui.battle_misc_cursor);
        h.usize(self.ui.battle_enemy_cursor);
        h.usize(self.ui.battle_ally_cursor);
        h.u8(match self.ui.battle_item_filter {
            pal_ui::state::BattleItemFilter::All => 0,
            pal_ui::state::BattleItemFilter::UseOnly => 1,
            pal_ui::state::BattleItemFilter::ThrowOnly => 2,
        });
        h.usize(self.ui.grid_cursor);
        h.usize(self.ui.active_role_idx);

        match self.ui.view {
            UiView::BattleHud(pal_ui::BattleSubPhase::SelectMagic) => {
                let role_id = self
                    .state
                    .party
                    .get(b.active_hero)
                    .map(|p| p.role_id as usize)
                    .unwrap_or(b.active_hero);
                h.usize(role_id);
                if let Some(r) = self.state.roles.get(role_id) {
                    h.usize(r.magics.len());
                    for &mid in &r.magics {
                        h.u16(mid);
                    }
                }
            }
            UiView::BattleHud(pal_ui::BattleSubPhase::SelectItem) => {
                h.usize(self.state.inventory.len());
                for (&id, &qty) in &self.state.inventory {
                    if qty > 0 {
                        h.u16(id);
                        h.u16(qty);
                    }
                }
            }
            UiView::BattleVictory => {
                h.i32(self.ui.battle_victory.exp);
                h.i32(self.ui.battle_victory.cash);
                h.usize(self.ui.battle_victory.level_ups.len());
                for lv in &self.ui.battle_victory.level_ups {
                    h.str(lv);
                }
            }
            UiView::Dialog => {
                let d = &self.ui.dialog;
                h.bool(d.at_top);
                h.str(&d.speaker);
                h.str(&d.text);
                h.opt_u16(d.portrait_rgm);
                h.usize(d.page);
                h.usize(d.total_pages);
                h.usize(d.choice_cursor);
                h.usize(d.choices.len());
                for c in &d.choices {
                    h.str(c);
                }
                if let Some(p) = &self.ui.prev_dialog {
                    h.u8(1);
                    h.bool(p.at_top);
                    h.str(&p.speaker);
                    h.opt_u16(p.portrait_rgm);
                    h.usize(p.lines.len());
                    for l in &p.lines {
                        h.str(l);
                    }
                } else {
                    h.u8(0);
                }
            }
            UiView::StatusFbp000 => {
                h.usize(self.state.party.len());
                for pm in &self.state.party {
                    h.u16(pm.role_id);
                }
                for r in &self.state.roles {
                    h.u16(r.avatar_rgm);
                    h.u16(r.level);
                    h.u32(r.exp);
                    h.u16(r.hp);
                    h.u16(r.max_hp);
                    h.u16(r.mp);
                    h.u16(r.max_mp);
                    for &s in &r.stats {
                        h.u16(s);
                    }
                    for &e in &r.equipment {
                        h.u16(e);
                    }
                    h.usize(r.poisons.len());
                    for &p in &r.poisons {
                        h.u16(p);
                    }
                    h.usize(r.statuses.len());
                    for (&st, &t) in &r.statuses {
                        h.u16(st);
                        h.u16(t);
                    }
                }
            }
            _ => {}
        }

        h.0
    }

    fn sync_battle_hud_dirty(&mut self) {
        if self.in_battle_hud() {
            let key = self.compute_battle_hud_key();
            if self.last_battle_hud_key != Some(key) {
                self.compositor.mark_ui_dirty();
            }
        } else if self.last_battle_hud_key.is_some() {
            self.last_battle_hud_key = None;
            self.compositor.mark_ui_dirty();
        }
    }

    /// `true` when rendering now would reproduce the last rendered frame exactly, so a host may skip
    /// drawing and presenting. Compares everything the compositor reads: the `GameState` /
    /// `WorldRenderState` projections (the tick-driven `frame_count` only while the screen wave
    /// uses it), HD/retro mode, the asset cache generation (pop-in) and the UI dirty flags.
    /// Host-side overlays drawn outside the compositor are the host's responsibility.
    pub fn frame_unchanged(&mut self) -> bool {
        self.flush_projection();
        self.sync_battle_hud_dirty();
        if self.ui.classic_fade_dialog {
            let still_fading = self.ui.view == UiView::None
                && self.world.fade_alpha < 0.999
                && matches!(
                    self.game.as_ref().and_then(|g| g.waiting_on()),
                    Some(Wait::Timeline(_))
                );
            if !still_fading {
                self.ui.classic_fade_dialog = false;
                self.ui.prev_dialog = None;
                self.compositor.mark_ui_dirty();
            }
        }
        if self.ui.dirty || self.compositor.ui_dirty {
            return false;
        }
        self.last_render_key
            .as_deref()
            .is_some_and(|k| k.matches(&self.state, &self.world, self.compositor.hd_mode, &self.compositor.cache))
    }

    /// Render the current world + UI frame into `self.compositor.fb`.
    pub fn render_frame(&mut self) {
        self.render_frame_inner();
        // Generation is read after rendering: requests issued by this render that fail/arrive
        // later bump it and force the next frame.
        self.last_render_key = Some(Box::new(RenderKey::new(
            &self.state,
            &self.world,
            self.compositor.hd_mode,
            &self.compositor.cache,
        )));
    }

    fn render_frame_inner(&mut self) {
        self.flush_projection();
        self.sync_battle_hud_dirty();
        if self.ui.classic_fade_dialog {
            let still_fading = self.ui.view == UiView::None
                && self.world.fade_alpha < 0.999
                && matches!(
                    self.game.as_ref().and_then(|g| g.waiting_on()),
                    Some(Wait::Timeline(_))
                );
            if !still_fading {
                self.ui.classic_fade_dialog = false;
                self.ui.prev_dialog = None;
                self.compositor.mark_ui_dirty();
            }
        }
        // Animation clock for render-only effects (screen wave): follow the 50 Hz game tick so
        // effects keep their speed whatever the host's draw rate (desktop/web cap drawing at 15 fps).
        self.world.frame_count = match self.game.as_ref() {
            Some(g) => g.tick_count,
            None => self.world.frame_count + 1,
        };
        let classic_wor16 = !self.compositor.hd_mode && self.compositor.fonts.has_wor16_bitmap();
        let use_exact_night = classic_wor16
            && self.world.night_palette
            && self.compositor.has_classic_night_lut();
        let classic_black_fade = classic_wor16
            && self.world.fade_alpha > 0.001
            && self.world.fade_color == Color::BLACK;
        let fade_after_ui = self.ui.classic_fade_dialog || classic_black_fade;
        let saved_night = self.world.night_palette;
        let saved_fade = self.world.fade_alpha;
        if use_exact_night {
            self.world.night_palette = false;
            self.world.fade_alpha = 0.0;
        } else if fade_after_ui {
            self.world.fade_alpha = 0.0;
        }
        let world_ref = &self.world;
        let battle_ref = if world_ref.battle.active {
            Some(&world_ref.battle)
        } else {
            None
        };
        let state = &self.state;
        let ui = &mut self.ui;
        self.compositor
            .render_frame(state, world_ref, |fb, cache, fonts, hd| {
                draw_ui(fb, cache, fonts, ui, state, battle_ref, hd);
                // Authentic SDLPAL hardware VGA 256-color palette: night tint applies to Classic UI too.
                if !hd && saved_night && !use_exact_night && fonts.has_wor16_bitmap() {
                    for px in fb.pixels.chunks_exact_mut(4) {
                        if px[3] > 0 {
                            px[0] = ((px[0] as u32 * 46 + 50) / 100).min(255) as u8;
                            px[1] = ((px[1] as u32 * 90 + 50) / 100).min(255) as u8;
                            px[2] = ((px[2] as u32 * 114 + 50) / 100).min(255) as u8;
                        }
                    }
                }
            });
        if use_exact_night {
            self.world.night_palette = saved_night;
            self.compositor.apply_classic_night_lut();
        }
        if fade_after_ui || use_exact_night {
            self.world.fade_alpha = saved_fade;
        }
        // Classic 320x200 WOR16 mode: quantize RGB channels to exact 6-bit VGA (`v << 2`, `& 0xFC`),
        // reversibly recovering SDLPAL's exact palette bytes from RePal's `(v<<2)|(v>>4)` assets.
        if classic_wor16 {
            for px in self.compositor.fb.pixels.chunks_exact_mut(4) {
                px[0] &= 0xFC;
                px[1] &= 0xFC;
                px[2] &= 0xFC;
            }
        }
        // Apply Classic black fade AFTER 6-bit VGA quantization using SDLPAL's exact
        // integer shift `(palette[i] * j) >> 6` (`palette.c:177-179, 250-252`).
        if classic_black_fade {
            let j = ((1.0 - saved_fade.clamp(0.0, 1.0)) * 64.0).round() as u32;
            for px in self.compositor.fb.pixels.chunks_exact_mut(4) {
                px[0] = ((px[0] as u32 * j) >> 6) as u8;
                px[1] = ((px[1] as u32 * j) >> 6) as u8;
                px[2] = ((px[2] as u32 * j) >> 6) as u8;
            }
        } else if (fade_after_ui || use_exact_night) && saved_fade > 0.001 {
            self.compositor.fb.apply_fade(self.world.fade_color, saved_fade);
        }
        self.last_battle_hud_key = if self.in_battle_hud() {
            Some(self.compute_battle_hud_key())
        } else {
            None
        };
    }
}

/// Returns true when a scene name is blank or a numeric placeholder (`"场景 #28"`, `"Scene #28"`).
pub fn is_generic_scene_name(name: &str) -> bool {
    let t = name.trim();
    t.is_empty()
        || t.starts_with("场景 #")
        || t.starts_with("场景#")
        || t.starts_with("場景 #")
        || t.starts_with("場景#")
        || t.starts_with("Scene #")
}

/// Format a save-slot detail line (`"<scene> Lv.<n>"`), shared by Desktop, Headless, and Web.
pub fn format_save_slot_detail(
    lang: pal_core::Language,
    scene_id: u16,
    level: u64,
    data_scene_name: Option<&str>,
    json_scene_name: Option<&str>,
) -> String {
    let name = data_scene_name
        .map(str::trim)
        .filter(|s| !is_generic_scene_name(s))
        .or_else(|| {
            if lang.is_en() {
                None
            } else {
                json_scene_name
                    .map(str::trim)
                    .filter(|s| !is_generic_scene_name(s))
            }
        });
    let base = match name {
        Some(n) => n.to_string(),
        None => match lang {
            pal_core::Language::En => format!("Scene #{scene_id}"),
            pal_core::Language::ZhHans => format!("场景#{scene_id}"),
            pal_core::Language::ZhHant => format!("場景#{scene_id}"),
        },
    };
    if level > 0 {
        format!("{base} Lv.{level}")
    } else {
        base
    }
}

/// Format an original DOS save-slot detail line (`"<short scene> Lv.<n>"`), shared by Desktop and Web.
pub fn format_orig_save_detail(
    lang: pal_core::Language,
    lv_part: &str,
    data_scene_name: Option<&str>,
    fallback_zh: &str,
    fallback_en: &str,
) -> String {
    if let Some(dn) = data_scene_name
        .map(str::trim)
        .filter(|s| !is_generic_scene_name(s))
    {
        let short = if lang.is_en() {
            dn.split(" - ").last().unwrap_or(dn).trim()
        } else if is_generic_scene_name(fallback_zh) {
            dn.split('·').last().unwrap_or(dn).trim()
        } else {
            fallback_zh.split(" Lv.").next().unwrap_or(fallback_zh).trim()
        };
        if lv_part.is_empty() {
            short.to_string()
        } else {
            format!("{short} {lv_part}")
        }
    } else if lang.is_en() {
        fallback_en.to_string()
    } else {
        fallback_zh.to_string()
    }
}

struct Fnv64(u64);

impl Fnv64 {
    #[inline]
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    #[inline]
    fn bytes(&mut self, data: &[u8]) {
        for &b in data {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    #[inline]
    fn u8(&mut self, v: u8) {
        self.bytes(&[v]);
    }
    #[inline]
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    #[inline]
    fn u16(&mut self, v: u16) {
        self.bytes(&v.to_le_bytes());
    }
    #[inline]
    fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }
    #[inline]
    fn i32(&mut self, v: i32) {
        self.bytes(&v.to_le_bytes());
    }
    #[inline]
    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
    #[inline]
    fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }
    #[inline]
    fn str(&mut self, s: &str) {
        self.usize(s.len());
        self.bytes(s.as_bytes());
    }
    #[inline]
    fn opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(t) => {
                self.u8(1);
                self.str(t);
            }
            None => self.u8(0),
        }
    }
    #[inline]
    fn opt_u16(&mut self, v: Option<u16>) {
        match v {
            Some(x) => {
                self.u8(1);
                self.u16(x);
            }
            None => self.u8(0),
        }
    }
    #[inline]
    fn opt_usize(&mut self, v: Option<usize>) {
        match v {
            Some(x) => {
                self.u8(1);
                self.usize(x);
            }
            None => self.u8(0),
        }
    }
}

fn hash_ui_view(h: &mut Fnv64, view: &UiView) {
    use pal_ui::{BattleSubPhase, RoleSelectTarget, SaveSlotMode};
    match *view {
        UiView::None => h.u8(0),
        UiView::Title => h.u8(1),
        UiView::TitleOptions => h.u8(2),
        UiView::Dialog => h.u8(3),
        UiView::RootMenu => h.u8(4),
        UiView::RoleSelect(t) => {
            h.u8(5);
            h.u8(match t {
                RoleSelectTarget::Status => 0,
                RoleSelectTarget::Magic => 1,
                RoleSelectTarget::Equip => 2,
            });
        }
        UiView::StatusFbp000 => h.u8(6),
        UiView::EquipFbp001 => h.u8(7),
        UiView::EquipItemTarget {
            item_id,
            target_idx,
        } => {
            h.u8(27);
            h.u16(item_id);
            h.usize(target_idx);
        }
        UiView::MagicGrid => h.u8(8),
        UiView::FieldMagicTarget {
            caster_idx,
            magic_id,
            target_idx,
        } => {
            h.u8(9);
            h.usize(caster_idx);
            h.u16(magic_id);
            h.usize(target_idx);
        }
        UiView::ItemSubmenu => h.u8(10),
        UiView::ItemGrid => h.u8(11),
        UiView::FieldItemTarget {
            item_id,
            target_idx,
        } => {
            h.u8(12);
            h.u16(item_id);
            h.usize(target_idx);
        }
        UiView::SystemSubmenu => h.u8(13),
        UiView::RemakeSubmenu => h.u8(14),
        UiView::SaveLoadSlots(m) => {
            h.u8(15);
            h.u8(match m {
                SaveSlotMode::LoadFromTitle => 0,
                SaveSlotMode::LoadInGame => 1,
                SaveSlotMode::SaveInGame => 2,
            });
        }
        UiView::ReplayChapters => h.u8(16),
        UiView::ReplayFinished => h.u8(17),
        UiView::Shop => h.u8(18),
        UiView::PawnshopSell => h.u8(19),
        UiView::BattleHud(phase) => {
            h.u8(20);
            match phase {
                BattleSubPhase::CommandWheel => h.u8(0),
                BattleSubPhase::MiscMenu => h.u8(1),
                BattleSubPhase::SelectEnemyForAttack => h.u8(2),
                BattleSubPhase::SelectEnemyForCoop => h.u8(3),
                BattleSubPhase::SelectMagic => h.u8(4),
                BattleSubPhase::SelectEnemyForMagic(id) => {
                    h.u8(5);
                    h.u16(id);
                }
                BattleSubPhase::SelectAllyForMagic(id) => {
                    h.u8(6);
                    h.u16(id);
                }
                BattleSubPhase::SelectItem => h.u8(7),
                BattleSubPhase::SelectEnemyForItem(id) => {
                    h.u8(8);
                    h.u16(id);
                }
                BattleSubPhase::SelectAllyForItem(id) => {
                    h.u8(9);
                    h.u16(id);
                }
            }
        }
        UiView::BattleVictory => h.u8(21),
    }
}

/// Snapshot of the compositor's inputs for [`PalRuntime::frame_unchanged`]. Only what is on screen
/// counts: in the field view, the map, the view origin and the viewport-culled sprite list (the
/// same selection `render_world` draws) instead of the whole `GameState`, so off-screen NPC
/// animation, scripts or cash changes don't force a redraw. Battles, RNG cutscenes and full-screen
/// FBPs only read `WorldRenderState`.
struct RenderKey {
    field: Option<pal_render::world::FieldFrameKey>,
    world: WorldRenderState,
    hd: bool,
    cache_gen: u64,
}

impl RenderKey {
    fn field_key(
        state: &GameState,
        world: &WorldRenderState,
        cache: &pal_render::cache::AssetCache,
    ) -> Option<pal_render::world::FieldFrameKey> {
        let field_view = world.active_rng.is_none() && world.fbp_override.is_none() && !world.battle.active;
        field_view.then(|| pal_render::world::FieldFrameKey::new(state, world, cache))
    }

    /// `frame_count` advances every tick but only feeds the screen-wave effect.
    fn normalized_world(world: &WorldRenderState) -> WorldRenderState {
        let mut w = world.clone();
        if w.wave_amplitude <= 0.01 {
            w.frame_count = 0;
        }
        w
    }

    fn new(state: &GameState, world: &WorldRenderState, hd: bool, cache: &pal_render::cache::AssetCache) -> Self {
        Self {
            field: Self::field_key(state, world, cache),
            world: Self::normalized_world(world),
            hd,
            cache_gen: cache.generation,
        }
    }

    fn matches(&self, state: &GameState, world: &WorldRenderState, hd: bool, cache: &pal_render::cache::AssetCache) -> bool {
        self.hd == hd
            && self.cache_gen == cache.generation
            && Self::normalized_world(world) == self.world
            && Self::field_key(state, world, cache) == self.field
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_lang_and_hd_sync() {
        let mut rt = PalRuntime::new(true);
        rt.init_game();
        rt.set_lang(pal_core::Language::ZhHans);
        assert!(!rt.ui.traditional_chinese);
        assert_eq!(rt.ui.lang, pal_core::Language::ZhHans);
        assert!(!rt.game.as_ref().unwrap().world.hant);
        rt.set_lang(pal_core::Language::En);
        assert_eq!(rt.ui.lang, pal_core::Language::En);
        assert_eq!(rt.game.as_ref().unwrap().world.lang, pal_core::Language::En);
        rt.set_hd_mode(false);
        assert!(!rt.ui.hd_mode);
        assert!(!rt.synth.hd_mode);
        assert_eq!(rt.compositor.fb.width, 320);
        assert_eq!(rt.compositor.fb.height, 200);
    }

    #[test]
    fn battle_hud_dirty_gating_avoids_redundant_redraws_and_catches_all_hud_changes() {
        let mut rt = PalRuntime::new(false);
        rt.world.battle.active = true;
        rt.world.battle.prompting = true;
        rt.world.battle.active_hero = 0;
        rt.world.battle.heroes = vec![BattleHeroVisual {
            role_id: 0,
            hp: 120,
            max_hp: 150,
            mp: 50,
            max_mp: 100,
            atb_pct: 40,
            x: 200,
            y: 160,
            name: "Hero".into(),
            ..Default::default()
        }];
        rt.world.battle.enemies = vec![BattleEnemyVisual {
            slot: 0,
            hp: 80,
            max_hp: 80,
            alive: true,
            x: 100,
            y: 100,
            name: "Slime".into(),
            ..Default::default()
        }];
        rt.ui.set_view(UiView::BattleHud(pal_ui::BattleSubPhase::CommandWheel));
        rt.ui.dirty = false;

        // First render draws the battle HUD and records `last_battle_hud_key`.
        rt.render_frame();
        assert!(!rt.compositor.ui_dirty);
        assert!(rt.last_battle_hud_key.is_some());

        // `target_blink` drives the blinking active-hero arrow on CommandWheel (`uibattle.c:997-1000`).
        rt.world.battle.target_blink = !rt.world.battle.target_blink;
        rt.sync_battle_hud_dirty();
        assert!(rt.compositor.ui_dirty, "CommandWheel must dirty UI on target_blink");
        rt.render_frame();
        assert!(!rt.compositor.ui_dirty);

        // Mid-turn HP change -> marks UI dirty.
        rt.world.battle.heroes[0].hp = 100;
        rt.sync_battle_hud_dirty();
        assert!(rt.compositor.ui_dirty, "HP drop must dirty battle HUD");
        rt.render_frame();
        assert!(!rt.compositor.ui_dirty);

        // ATB tick -> marks UI dirty.
        rt.world.battle.heroes[0].atb_pct = 44;
        rt.sync_battle_hud_dirty();
        assert!(rt.compositor.ui_dirty, "ATB progress must dirty battle HUD");
        rt.render_frame();
        assert!(!rt.compositor.ui_dirty);

        // Spell banner -> marks UI dirty.
        rt.world.battle.spell_banner = Some("御剑术".into());
        rt.sync_battle_hud_dirty();
        assert!(rt.compositor.ui_dirty, "spell banner must dirty battle HUD");
        rt.render_frame();
        assert!(!rt.compositor.ui_dirty);

        // Target blink during SelectAllyForMagic -> marks UI dirty.
        rt.ui.set_view(UiView::BattleHud(pal_ui::BattleSubPhase::SelectAllyForMagic(1)));
        rt.ui.dirty = false;
        rt.world.battle.selected_ally = Some(0);
        rt.render_frame();
        assert!(!rt.compositor.ui_dirty);
        rt.world.battle.target_blink = !rt.world.battle.target_blink;
        rt.sync_battle_hud_dirty();
        assert!(rt.compositor.ui_dirty, "SelectAlly target_blink must dirty battle HUD");
        rt.render_frame();
        assert!(!rt.compositor.ui_dirty);

        // Leaving battle clears `last_battle_hud_key` and marks UI dirty.
        rt.world.battle.active = false;
        rt.ui.set_view(UiView::None);
        rt.ui.dirty = false;
        rt.sync_battle_hud_dirty();
        assert!(rt.last_battle_hud_key.is_none());
        assert!(rt.compositor.ui_dirty);
    }
}
