//! Battle HUD keyboard navigation (command wheel, misc menu, magic/item/target selectors).

use super::*;

impl UiState {
    pub(super) fn on_battle_key(
        &mut self,
        key: UiKey,
        phase: BattleSubPhase,
        state: &GameState,
        mut battle: Option<&mut BattleVisuals>,
    ) -> UiAction {
        let hero_idx = battle.as_ref().map(|b| b.active_hero).unwrap_or(0);
        let role_id = state
            .party
            .get(hero_idx)
            .map(|p| p.role_id as usize)
            .unwrap_or(hero_idx)
            .min(5);
        if key == UiKey::BattleAuto {
            // Authentic SDLPAL `uibattle.c:882-886`: `kKeyAuto` ('A') works from ANY
            // battle sub-menu, resets `MenuState` to `kBattleMenuMain` (`CommandWheel`),
            // and toggles auto-attack (`圍攻`).
            let was_auto = battle.as_ref().is_some_and(|b| b.auto_battle);
            if let Some(b) = battle.as_deref_mut() {
                b.selected_enemy = None;
                b.selected_ally = None;
            }
            self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
            self.battle_memory[role_id].cmd_cursor = 3;
            self.battle_memory[role_id].misc_cursor = 0;
            return if was_auto {
                UiAction::BattleCancelAuto
            } else {
                UiAction::BattleAuto
            };
        }
        if key == UiKey::BattleStatus {
            // Do not open `PAL_PlayerStatus` mid-effect when a summon/magic/cast-prep animation
            // is playing (SDLPAL `PAL_BattleDelay` / `PAL_BattleFadeScene` do not call
            // `PAL_BattleUIUpdate()`).
            if battle.as_ref().is_some_and(|b| {
                b.active_effect.is_some()
                    || b.heroes.iter().any(|h| h.color_shift > 0 || h.flash)
                    || !b.prompting
            }) {
                return UiAction::None;
            }
            // Authentic SDLPAL `uibattle.c:930-934` -> `uigame.c:1090`: `PAL_PlayerStatus()`
            // always opens on party slot 0 (`iCurrent = 0`), regardless of active battle hero.
            self.active_role_idx = 0;
            self.status_from_battle = true;
            self.status_return_phase = phase;
            self.view = UiView::StatusFbp000;
            return UiAction::None;
        }
        match phase {
            BattleSubPhase::CommandWheel => match key {
                // Authentic 1995 DOS 4-way Bagua diamond cross:
                // Up = Attack (0), Left = Magic (1), Right = Coop (2), Down = Misc (3)
                UiKey::Up => {
                    self.battle_cmd_cursor = 0;
                    UiAction::None
                }
                UiKey::Left => {
                    self.battle_cmd_cursor = 1;
                    UiAction::None
                }
                UiKey::Right => {
                    if state.party.len() > 1 {
                        self.battle_cmd_cursor = 2;
                    }
                    UiAction::None
                }
                UiKey::Down => {
                    self.battle_cmd_cursor = 3;
                    UiAction::None
                }
                UiKey::Confirm => match self.battle_cmd_cursor {
                    0 => {
                        let remembered = self.battle_memory[role_id].enemy_cursor;
                        if let Some(b) = battle.as_deref_mut() {
                            let alive_count = b.enemies.iter().filter(|e| e.alive).count();
                            let target = b
                                .enemies
                                .get(remembered)
                                .filter(|e| e.alive)
                                .map(|_| remembered)
                                .or_else(|| b.enemies.iter().position(|e| e.alive));
                            if let Some(idx) = target {
                                self.battle_enemy_cursor = idx;
                                if alive_count <= 1 {
                                    // Authentic SDLPAL `uibattle.c:1463`: skip target prompt
                                    // when only 1 enemy remains; commit attack immediately.
                                    self.battle_memory[role_id].cmd_cursor = 0;
                                    self.battle_memory[role_id].enemy_cursor = idx;
                                    b.selected_enemy = None;
                                    self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                                    return UiAction::BattleAttack { enemy_idx: idx };
                                }
                                b.selected_enemy = Some(idx);
                            }
                        }
                        self.view = UiView::BattleHud(BattleSubPhase::SelectEnemyForAttack);
                        UiAction::None
                    }
                    1 => {
                        let magics: Vec<u16> = state
                            .roles
                            .get(role_id)
                            .map(|r| r.magics.iter().copied().filter(|&m| m > 0).collect())
                            .unwrap_or_default();
                        let last_mid = self.battle_memory[role_id].last_magic_id;
                        self.grid_cursor = magics
                            .iter()
                            .position(|&m| m == last_mid)
                            .unwrap_or(0);
                        self.view = UiView::BattleHud(BattleSubPhase::SelectMagic);
                        UiAction::None
                    }
                    2 => {
                        // Authentic SDLPAL Coop magic (when >= 2 alive heroes in party)
                        let alive_heroes = battle
                            .as_ref()
                            .map(|b| b.heroes.iter().filter(|h| h.hp > 0).count())
                            .unwrap_or(state.party.len());
                        if alive_heroes > 1 {
                            let remembered = self.battle_memory[role_id].enemy_cursor;
                            if let Some(b) = battle.as_deref_mut() {
                                let alive_count = b.enemies.iter().filter(|e| e.alive).count();
                                let target = b
                                    .enemies
                                    .get(remembered)
                                    .filter(|e| e.alive)
                                    .map(|_| remembered)
                                    .or_else(|| b.enemies.iter().position(|e| e.alive));
                                if let Some(idx) = target {
                                    self.battle_enemy_cursor = idx;
                                    if alive_count <= 1 {
                                        // Authentic SDLPAL `uibattle.c:1120-1140`: skip target
                                        // prompt for single-enemy Coop magic; commit immediately.
                                        self.battle_memory[role_id].cmd_cursor = 2;
                                        self.battle_memory[role_id].enemy_cursor = idx;
                                        b.selected_enemy = None;
                                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                                        return UiAction::BattleCoop { enemy_idx: idx };
                                    }
                                    b.selected_enemy = Some(idx);
                                }
                            }
                            self.view = UiView::BattleHud(BattleSubPhase::SelectEnemyForCoop);
                        }
                        UiAction::None
                    }
                    _ => {
                        self.battle_misc_cursor = self.battle_memory[role_id].misc_cursor % 5;
                        self.view = UiView::BattleHud(BattleSubPhase::MiscMenu);
                        UiAction::None
                    }
                },
                UiKey::BattleRepeat => {
                    // Authentic SDLPAL 'R' key: repeat last action for active hero (#274)
                    let mem = self.battle_memory[role_id];
                    let target = battle
                        .as_ref()
                        .and_then(|b| {
                            b.enemies
                                .get(mem.enemy_cursor)
                                .filter(|e| e.alive)
                                .map(|_| mem.enemy_cursor)
                                .or_else(|| b.enemies.iter().position(|e| e.alive))
                        })
                        .unwrap_or(0);
                    let party_len = battle
                        .as_ref()
                        .map(|b| b.heroes.len())
                        .unwrap_or(state.party.len())
                        .max(1);
                    let alive_heroes = battle
                        .as_ref()
                        .map(|b| b.heroes.iter().filter(|h| h.hp > 0).count())
                        .unwrap_or(state.party.len());
                    match mem.cmd_cursor {
                        1 if mem.last_magic_id > 0 => {
                            let target_enemy = self
                                .catalog
                                .magic_target_enemy
                                .get(&mem.last_magic_id)
                                .copied();
                            let eff_target = if target_enemy == Some(false) {
                                self.battle_ally_cursor.min(party_len - 1)
                            } else {
                                target
                            };
                            UiAction::BattleCastMagic {
                                magic_id: mem.last_magic_id,
                                enemy_idx: eff_target,
                            }
                        }
                        2 if state.party.len() > 1 && alive_heroes > 1 => {
                            UiAction::BattleCoop { enemy_idx: target }
                        }
                        3 if mem.misc_cursor == 1
                            && mem.last_item_id > 0
                            && state.inventory.get(&mem.last_item_id).copied().unwrap_or(0) > 0 =>
                        {
                            let usable = self.catalog.item_usable.get(&mem.last_item_id).copied();
                            let throwable = self.catalog.item_throwable.get(&mem.last_item_id).copied();
                            if throwable == Some(true) && usable != Some(true) {
                                UiAction::BattleUseItemTarget {
                                    item_id: mem.last_item_id,
                                    target,
                                }
                            } else {
                                UiAction::BattleUseItem {
                                    item_id: mem.last_item_id,
                                }
                            }
                        }
                        3 if mem.misc_cursor == 2 => UiAction::BattleDefend,
                        _ => UiAction::BattleAttack { enemy_idx: target },
                    }
                }
                UiKey::BattleDefend => {
                    // Authentic SDLPAL 'D' key: Defend (防御, #274)
                    self.battle_memory[role_id].cmd_cursor = 3;
                    self.battle_memory[role_id].misc_cursor = 2;
                    UiAction::BattleDefend
                }
                UiKey::BattleUseItem => {
                    // Authentic SDLPAL 'E' key: open battle Use Item picker (#274)
                    self.battle_item_filter = BattleItemFilter::UseOnly;
                    if !self.lang.is_en() {
                        let ids = Self::ordered_inventory_ids(state);
                        self.grid_cursor = if self.classic_strict {
                            if ids.is_empty() { 0 } else { self.inv_cursor_idx.min(ids.len() - 1) }
                        } else {
                            let last_iid = self.battle_memory[role_id].last_item_id;
                            ids.iter().position(|&id| id == last_iid).unwrap_or(0)
                        };
                    } else {
                        let items = self.battle_usable_items(state);
                        let last_iid = self.battle_memory[role_id].last_item_id;
                        self.grid_cursor = items.iter().position(|&(id, _)| id == last_iid).unwrap_or(0);
                    }
                    self.view = UiView::BattleHud(BattleSubPhase::SelectItem);
                    UiAction::None
                }
                UiKey::BattleThrowItem => {
                    // Authentic SDLPAL 'W' key: open battle Throw Item picker (#274)
                    self.battle_item_filter = BattleItemFilter::ThrowOnly;
                    if !self.lang.is_en() {
                        let ids = Self::ordered_inventory_ids(state);
                        self.grid_cursor = if self.classic_strict {
                            if ids.is_empty() { 0 } else { self.inv_cursor_idx.min(ids.len() - 1) }
                        } else {
                            let last_iid = self.battle_memory[role_id].last_item_id;
                            ids.iter().position(|&id| id == last_iid).unwrap_or(0)
                        };
                    } else {
                        let items = self.battle_usable_items(state);
                        let last_iid = self.battle_memory[role_id].last_item_id;
                        self.grid_cursor = items.iter().position(|&(id, _)| id == last_iid).unwrap_or(0);
                    }
                    self.view = UiView::BattleHud(BattleSubPhase::SelectItem);
                    UiAction::None
                }
                UiKey::BattleFlee => {
                    // Authentic SDLPAL 'Q' key: Flee (逃跑, #274)
                    self.battle_memory[role_id].cmd_cursor = 3;
                    self.battle_memory[role_id].misc_cursor = 3;
                    UiAction::BattleFlee
                }
                UiKey::BattleForce => {
                    // Authentic SDLPAL 'F' key (`uibattle.c:1110-1155`): cast strongest affordable
                    // offensive magic, falling back to physical Attack if none is available (#274).
                    let target = battle
                        .as_ref()
                        .and_then(|b| b.enemies.iter().position(|e| e.alive))
                        .unwrap_or(0);
                    let best_magic = state.roles.get(role_id).and_then(|r| {
                        let silenced = r.statuses.get(&3).copied().unwrap_or(0) > 0;
                        if silenced {
                            return None;
                        }
                        r.magics
                            .iter()
                            .copied()
                            .filter(|&mid| {
                                mid > 0
                                    && self.catalog.magic_target_enemy.get(&mid) == Some(&true)
                            })
                            .filter_map(|mid| {
                                let cost = self.catalog.magic_mp_cost.get(&mid).copied().unwrap_or(0);
                                if cost > 0 && cost <= r.mp {
                                    Some((cost, mid))
                                } else {
                                    None
                                }
                            })
                            .max()
                            .map(|(_, mid)| mid)
                    });
                    if let Some(magic_id) = best_magic {
                        self.battle_memory[role_id].cmd_cursor = 1;
                        self.battle_memory[role_id].last_magic_id = magic_id;
                        self.battle_memory[role_id].enemy_cursor = target;
                        UiAction::BattleCastMagic {
                            magic_id,
                            enemy_idx: target,
                        }
                    } else {
                        self.battle_memory[role_id].cmd_cursor = 0;
                        self.battle_memory[role_id].enemy_cursor = target;
                        UiAction::BattleAttack { enemy_idx: target }
                    }
                }
                UiKey::Cancel => {
                    // Authentic SDLPAL `Esc` (`uibattle.c:1171-1265`): undo back to the previous
                    // alive, non-incapacitated, non-confused hero when `hero_idx > first_active_hero`.
                    let first_active_hero = battle
                        .as_ref()
                        .and_then(|b| {
                            b.heroes.iter().enumerate().position(|(i, h)| {
                                let rid = state
                                    .party
                                    .get(i)
                                    .map(|p| p.role_id as usize)
                                    .unwrap_or(h.role_id as usize);
                                let incap_or_confused = state
                                    .roles
                                    .get(rid)
                                    .map(|r| {
                                        r.statuses.get(&0).copied().unwrap_or(0) > 0
                                            || r.statuses.get(&1).copied().unwrap_or(0) > 0
                                            || r.statuses.get(&2).copied().unwrap_or(0) > 0
                                    })
                                    .unwrap_or(false);
                                h.hp > 0 && !incap_or_confused
                            })
                        })
                        .unwrap_or(0);
                    if hero_idx > first_active_hero {
                        UiAction::BattleCancelAuto
                    } else {
                        // Authentic SDLPAL `uibattle.c:606,1225-1275`: `kKeyMenu` on the first
                        // active hero sets `kBattleUIWait`, and `PAL_BattleUIPlayerReady()`
                        // re-initializes `wSelectedAction = 0`.
                        self.battle_cmd_cursor = 0;
                        UiAction::None
                    }
                }
                UiKey::MenuToggle => {
                    // Authentic SDLPAL `uibattle.c:606,1225-1275`: `kKeyMenu` (Alt/Esc) on the
                    // command wheel resets via `kBattleUIWait` -> `PAL_BattleUIPlayerReady()`.
                    self.battle_cmd_cursor = 0;
                    UiAction::None
                }
                _ => UiAction::None,
            },
            BattleSubPhase::MiscMenu => {
                let n_misc = 5;
                match key {
                    UiKey::Up | UiKey::Left => {
                        self.battle_misc_cursor = (self.battle_misc_cursor + n_misc - 1) % n_misc;
                        UiAction::None
                    }
                    UiKey::Down | UiKey::Right => {
                        self.battle_misc_cursor = (self.battle_misc_cursor + 1) % n_misc;
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        UiAction::None
                    }
                    UiKey::Confirm => match self.battle_misc_cursor {
                        0 => {
                            self.battle_memory[role_id].cmd_cursor = 3;
                            self.battle_memory[role_id].misc_cursor = 0;
                            self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                            UiAction::BattleAuto
                        }
                        1 => {
                            self.battle_memory[role_id].misc_cursor = 1;
                            self.battle_item_filter = BattleItemFilter::All;
                            if !self.lang.is_en() {
                                let ids = Self::ordered_inventory_ids(state);
                                self.grid_cursor = if self.classic_strict {
                                    if ids.is_empty() { 0 } else { self.inv_cursor_idx.min(ids.len() - 1) }
                                } else {
                                    let last_iid = self.battle_memory[role_id].last_item_id;
                                    ids.iter().position(|&id| id == last_iid).unwrap_or(0)
                                };
                            } else {
                                let items = self.battle_usable_items(state);
                                let last_iid = self.battle_memory[role_id].last_item_id;
                                self.grid_cursor = items
                                    .iter()
                                    .position(|&(id, _)| id == last_iid)
                                    .unwrap_or(0);
                            }
                            self.view = UiView::BattleHud(BattleSubPhase::SelectItem);
                            UiAction::None
                        }
                        2 => {
                            self.battle_memory[role_id].cmd_cursor = 3;
                            self.battle_memory[role_id].misc_cursor = 2;
                            self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                            UiAction::BattleDefend
                        }
                        3 => {
                            self.battle_memory[role_id].cmd_cursor = 3;
                            self.battle_memory[role_id].misc_cursor = 3;
                            self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                            UiAction::BattleFlee
                        }
                        _ => {
                            self.battle_memory[role_id].misc_cursor = 4;
                            self.active_role_idx = hero_idx.min(state.party.len().saturating_sub(1));
                            self.status_from_battle = true;
                            self.view = UiView::StatusFbp000;
                            UiAction::None
                        }
                    },
                    _ => UiAction::None,
                }
            }
            BattleSubPhase::SelectEnemyForAttack | BattleSubPhase::SelectEnemyForCoop => {
                let is_coop = matches!(phase, BattleSubPhase::SelectEnemyForCoop);
                let alive_indices: Vec<usize> = battle
                    .as_ref()
                    .map(|b| {
                        b.enemies
                            .iter()
                            .enumerate()
                            .filter(|(_, e)| e.alive)
                            .map(|(i, _)| i)
                            .collect()
                    })
                    .unwrap_or_default();
                match key {
                    UiKey::Left | UiKey::Up | UiKey::Right | UiKey::Down => {
                        if !alive_indices.is_empty() {
                            let pos = alive_indices
                                .iter()
                                .position(|&i| i == self.battle_enemy_cursor)
                                .unwrap_or(0);
                            let next = if matches!(key, UiKey::Left | UiKey::Up) {
                                (pos + alive_indices.len() - 1) % alive_indices.len()
                            } else {
                                (pos + 1) % alive_indices.len()
                            };
                            self.battle_enemy_cursor = alive_indices[next];
                            if let Some(b) = battle.as_deref_mut() {
                                b.selected_enemy = Some(self.battle_enemy_cursor);
                            }
                        }
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_enemy = None;
                        }
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        let target = self.battle_enemy_cursor;
                        self.battle_memory[role_id].cmd_cursor = if is_coop { 2 } else { 0 };
                        self.battle_memory[role_id].enemy_cursor = target;
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_enemy = None;
                        }
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        if is_coop {
                            UiAction::BattleCoop { enemy_idx: target }
                        } else {
                            UiAction::BattleAttack { enemy_idx: target }
                        }
                    }
                    _ => UiAction::None,
                }
            }
            BattleSubPhase::SelectMagic => {
                let classic_3col = !self.lang.is_en();
                let mut magics: Vec<u16> = state
                    .roles
                    .get(role_id)
                    .map(|r| r.magics.iter().copied().filter(|&m| m > 0).collect())
                    .unwrap_or_default();
                if classic_3col {
                    magics.sort_unstable();
                }
                let cols = if classic_3col { 3 } else { 2 };
                let per_page = if classic_3col { 15 } else { 14 };
                let count = magics.len();
                if count > 0 && self.grid_cursor >= count {
                    self.grid_cursor = count - 1;
                }
                match key {
                    UiKey::Cancel | UiKey::MenuToggle => {
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        UiAction::None
                    }
                    UiKey::Left => {
                        if count > 0 && self.grid_cursor > 0 {
                            self.grid_cursor -= 1;
                        }
                        UiAction::None
                    }
                    UiKey::Right => {
                        if count > 0 && self.grid_cursor + 1 < count {
                            self.grid_cursor += 1;
                        }
                        UiAction::None
                    }
                    UiKey::Up => {
                        // Authentic SDLPAL `itemmenu.c:107-108` / `magicmenu.c:111-112`: clamp to 0.
                        self.grid_cursor = self.grid_cursor.saturating_sub(cols);
                        UiAction::None
                    }
                    UiKey::Down => {
                        // Authentic SDLPAL `itemmenu.c:109-110` / `magicmenu.c:113-114`: clamp to count - 1.
                        if count > 0 {
                            self.grid_cursor = (self.grid_cursor + cols).min(count - 1);
                        }
                        UiAction::None
                    }
                    UiKey::PageUp => {
                        if count > 0 {
                            self.grid_cursor = self.grid_cursor.saturating_sub(per_page);
                        }
                        UiAction::None
                    }
                    UiKey::PageDown => {
                        if count > 0 {
                            self.grid_cursor = (self.grid_cursor + per_page).min(count - 1);
                        }
                        UiAction::None
                    }
                    UiKey::Home => {
                        self.grid_cursor = 0;
                        UiAction::None
                    }
                    UiKey::End => {
                        if count > 0 {
                            self.grid_cursor = count - 1;
                        }
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        if let Some(&magic_id) = magics.get(self.grid_cursor) {
                            let target_enemy = self.catalog.magic_target_enemy.get(&magic_id).copied();
                            let target_all = self.catalog.magic_target_all.get(&magic_id).copied().unwrap_or(false);
                            self.battle_memory[role_id].cmd_cursor = 1;
                            self.battle_memory[role_id].last_magic_id = magic_id;

                            // Single-target ally spell when party has >1 member -> let player pick ally!
                            if target_enemy == Some(false) && !target_all {
                                let party_len = battle
                                    .as_ref()
                                    .map(|b| b.heroes.len())
                                    .unwrap_or(state.party.len());
                                if party_len > 1 {
                                    // In `classic_strict`, match SDLPAL `uibattle.c:661,1340` (slot 0).
                                    // In normal HD/Classic, default to lowest HP% ally (great UX for 观音咒 / 还魂咒!).
                                    let best_ally = if self.classic_strict {
                                        0
                                    } else {
                                        battle
                                            .as_ref()
                                            .and_then(|b| {
                                                b.heroes
                                                    .iter()
                                                    .enumerate()
                                                    .min_by_key(|(_, h)| {
                                                        (h.hp as u32 * 1000) / (h.max_hp.max(1) as u32)
                                                    })
                                                    .map(|(i, _)| i)
                                            })
                                            .unwrap_or(hero_idx)
                                    };
                                    self.battle_ally_cursor = best_ally;
                                    if let Some(b) = battle.as_deref_mut() {
                                        b.selected_enemy = None;
                                        b.selected_ally = Some(best_ally);
                                    }
                                    self.view = UiView::BattleHud(BattleSubPhase::SelectAllyForMagic(magic_id));
                                    return UiAction::None;
                                }
                                self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                                return UiAction::BattleCastMagic {
                                    magic_id,
                                    enemy_idx: hero_idx,
                                };
                            }

                            let remembered = self.battle_memory[role_id].enemy_cursor;
                            let alive_count = battle
                                .as_ref()
                                .map(|b| b.enemies.iter().filter(|e| e.alive).count())
                                .unwrap_or(0);
                            let target = battle
                                .as_ref()
                                .and_then(|b| {
                                    b.enemies
                                        .get(remembered)
                                        .filter(|e| e.alive)
                                        .map(|_| remembered)
                                        .or_else(|| b.enemies.iter().position(|e| e.alive))
                                })
                                .unwrap_or(0);

                            // Single-target enemy spell when >1 enemies alive -> let player pick enemy!
                            if target_enemy == Some(true) && !target_all && alive_count > 1 {
                                self.battle_enemy_cursor = target;
                                if let Some(b) = battle.as_deref_mut() {
                                    b.selected_ally = None;
                                    b.selected_enemy = Some(target);
                                }
                                self.view = UiView::BattleHud(BattleSubPhase::SelectEnemyForMagic(magic_id));
                                return UiAction::None;
                            }

                            self.battle_memory[role_id].enemy_cursor = target;
                            self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                            UiAction::BattleCastMagic {
                                magic_id,
                                enemy_idx: target,
                            }
                        } else {
                            self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                            UiAction::None
                        }
                    }
                    _ => UiAction::None,
                }
            }
            BattleSubPhase::SelectEnemyForMagic(magic_id) => {
                let alive_indices: Vec<usize> = battle
                    .as_ref()
                    .map(|b| {
                        b.enemies
                            .iter()
                            .enumerate()
                            .filter(|(_, e)| e.alive)
                            .map(|(i, _)| i)
                            .collect()
                    })
                    .unwrap_or_default();
                match key {
                    UiKey::Left | UiKey::Up | UiKey::Right | UiKey::Down => {
                        if !alive_indices.is_empty() {
                            let pos = alive_indices
                                .iter()
                                .position(|&i| i == self.battle_enemy_cursor)
                                .unwrap_or(0);
                            let next = if matches!(key, UiKey::Left | UiKey::Up) {
                                (pos + alive_indices.len() - 1) % alive_indices.len()
                            } else {
                                (pos + 1) % alive_indices.len()
                            };
                            self.battle_enemy_cursor = alive_indices[next];
                            if let Some(b) = battle.as_deref_mut() {
                                b.selected_enemy = Some(self.battle_enemy_cursor);
                            }
                        }
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_enemy = None;
                        }
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        let target = self.battle_enemy_cursor;
                        self.battle_memory[role_id].enemy_cursor = target;
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_enemy = None;
                        }
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        UiAction::BattleCastMagic {
                            magic_id,
                            enemy_idx: target,
                        }
                    }
                    _ => UiAction::None,
                }
            }
            BattleSubPhase::SelectAllyForMagic(magic_id) => {
                let party_len = battle
                    .as_ref()
                    .map(|b| b.heroes.len())
                    .unwrap_or(state.party.len())
                    .max(1);
                match key {
                    UiKey::Left | UiKey::Up => {
                        self.battle_ally_cursor = (self.battle_ally_cursor + party_len - 1) % party_len;
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_ally = Some(self.battle_ally_cursor);
                        }
                        UiAction::None
                    }
                    UiKey::Right | UiKey::Down => {
                        self.battle_ally_cursor = (self.battle_ally_cursor + 1) % party_len;
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_ally = Some(self.battle_ally_cursor);
                        }
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_ally = None;
                        }
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        let target = self.battle_ally_cursor;
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_ally = None;
                        }
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        UiAction::BattleCastMagic {
                            magic_id,
                            enemy_idx: target,
                        }
                    }
                    _ => UiAction::None,
                }
            }
            BattleSubPhase::SelectItem => {
                let classic_grid = !self.lang.is_en();
                let cols = if classic_grid { 3usize } else { 2usize };
                let page_stride = if classic_grid { 21usize } else { 14usize };
                let items = self.battle_usable_items(state);
                let count = if classic_grid {
                    state.inventory.values().filter(|&&q| q > 0).count()
                } else {
                    items.len()
                };
                if count > 0 && self.grid_cursor >= count {
                    self.grid_cursor = count - 1;
                }
                match key {
                    UiKey::Cancel | UiKey::MenuToggle => {
                        if classic_grid {
                            self.inv_cursor_idx = self.grid_cursor;
                        }
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        UiAction::None
                    }
                    UiKey::Left => {
                        if count > 0 && self.grid_cursor > 0 {
                            self.grid_cursor -= 1;
                            if classic_grid {
                                self.inv_cursor_idx = self.grid_cursor;
                            }
                        }
                        UiAction::None
                    }
                    UiKey::Right => {
                        if count > 0 && self.grid_cursor + 1 < count {
                            self.grid_cursor += 1;
                            if classic_grid {
                                self.inv_cursor_idx = self.grid_cursor;
                            }
                        }
                        UiAction::None
                    }
                    UiKey::Up => {
                        // Authentic SDLPAL `itemmenu.c:107-108` / `magicmenu.c:111-112`: clamp to 0.
                        self.grid_cursor = self.grid_cursor.saturating_sub(cols);
                        if classic_grid {
                            self.inv_cursor_idx = self.grid_cursor;
                        }
                        UiAction::None
                    }
                    UiKey::Down => {
                        // Authentic SDLPAL `itemmenu.c:109-110` / `magicmenu.c:113-114`: clamp to count - 1.
                        if count > 0 {
                            self.grid_cursor = (self.grid_cursor + cols).min(count - 1);
                            if classic_grid {
                                self.inv_cursor_idx = self.grid_cursor;
                            }
                        }
                        UiAction::None
                    }
                    UiKey::PageUp => {
                        if count > 0 {
                            self.grid_cursor = self.grid_cursor.saturating_sub(page_stride);
                            if classic_grid {
                                self.inv_cursor_idx = self.grid_cursor;
                            }
                        }
                        UiAction::None
                    }
                    UiKey::PageDown => {
                        if count > 0 {
                            self.grid_cursor = (self.grid_cursor + page_stride).min(count - 1);
                            if classic_grid {
                                self.inv_cursor_idx = self.grid_cursor;
                            }
                        }
                        UiAction::None
                    }
                    UiKey::Home => {
                        self.grid_cursor = 0;
                        if classic_grid {
                            self.inv_cursor_idx = 0;
                        }
                        UiAction::None
                    }
                    UiKey::End => {
                        if count > 0 {
                            self.grid_cursor = count - 1;
                            if classic_grid {
                                self.inv_cursor_idx = self.grid_cursor;
                            }
                        }
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        if classic_grid {
                            self.inv_cursor_idx = self.grid_cursor;
                        }
                        let selected_id = if classic_grid {
                            Self::ordered_inventory_ids(state).get(self.grid_cursor).copied()
                        } else {
                            items.get(self.grid_cursor).map(|&(id, _)| id)
                        };
                        if let Some(item_id) = selected_id {
                            let usable = self.catalog.item_usable.get(&item_id).copied();
                            let throwable = self.catalog.item_throwable.get(&item_id).copied();
                            let has_flags = !self.catalog.item_usable.is_empty()
                                || !self.catalog.item_throwable.is_empty();
                            if classic_grid && has_flags {
                                let u = usable.unwrap_or(false);
                                let t = throwable.unwrap_or(false);
                                let allowed = match self.battle_item_filter {
                                    BattleItemFilter::All => u || t,
                                    BattleItemFilter::UseOnly => u,
                                    BattleItemFilter::ThrowOnly => t,
                                };
                                if !allowed {
                                    return UiAction::None;
                                }
                            }
                            self.battle_memory[role_id].cmd_cursor = 3;
                            self.battle_memory[role_id].misc_cursor = 1;
                            self.battle_memory[role_id].last_item_id = item_id;
                            let target_all = self.catalog.item_target_all.get(&item_id).copied().unwrap_or(false);

                            let force_throw = self.battle_item_filter == BattleItemFilter::ThrowOnly;
                            let is_throw = throwable == Some(true)
                                && (force_throw || usable != Some(true));

                            // Throwable weapon/item (or dual-flag item chosen via Throw menu):
                            if is_throw {
                                let remembered = self.battle_memory[role_id].enemy_cursor;
                                let target = battle
                                    .as_ref()
                                    .and_then(|b| {
                                        b.enemies
                                            .get(remembered)
                                            .filter(|e| e.alive)
                                            .map(|_| remembered)
                                            .or_else(|| b.enemies.iter().position(|e| e.alive))
                                    })
                                    .unwrap_or(0);
                                let alive_count = battle
                                    .as_ref()
                                    .map(|b| b.enemies.iter().filter(|e| e.alive).count())
                                    .unwrap_or(0);
                                if !target_all && alive_count > 1 {
                                    self.battle_enemy_cursor = target;
                                    if let Some(b) = battle.as_deref_mut() {
                                        b.selected_ally = None;
                                        b.selected_enemy = Some(target);
                                    }
                                    self.view = UiView::BattleHud(BattleSubPhase::SelectEnemyForItem(item_id));
                                    return UiAction::None;
                                }
                                self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                                if force_throw && usable == Some(true) {
                                    return UiAction::BattleUseItemTarget {
                                        item_id,
                                        target: pal_core::game::battle::encode_throw_target(target),
                                    };
                                }
                                return UiAction::BattleUseItem { item_id };
                            }

                            // Single-target usable item (heal/revive/MP) with >1 party members -> select ally!
                            if usable == Some(true) && !target_all {
                                let party_len = battle
                                    .as_ref()
                                    .map(|b| b.heroes.len())
                                    .unwrap_or(state.party.len());
                                if party_len > 1 {
                                    // In `classic_strict`, match SDLPAL `uibattle.c:661,1340` (slot 0).
                                    // In normal HD/Classic, default to lowest HP% ally.
                                    let best_ally = if self.classic_strict {
                                        0
                                    } else {
                                        battle
                                            .as_ref()
                                            .and_then(|b| {
                                                b.heroes
                                                    .iter()
                                                    .enumerate()
                                                    .min_by_key(|(_, h)| {
                                                        (h.hp as u32 * 1000) / (h.max_hp.max(1) as u32)
                                                    })
                                                    .map(|(i, _)| i)
                                            })
                                            .unwrap_or(hero_idx)
                                    };
                                    self.battle_ally_cursor = best_ally;
                                    if let Some(b) = battle.as_deref_mut() {
                                        b.selected_enemy = None;
                                        b.selected_ally = Some(best_ally);
                                    }
                                    self.view = UiView::BattleHud(BattleSubPhase::SelectAllyForItem(item_id));
                                    return UiAction::None;
                                }
                            }

                            self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                            UiAction::BattleUseItem { item_id }
                        } else {
                            self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                            UiAction::None
                        }
                    }
                    _ => UiAction::None,
                }
            }
            BattleSubPhase::SelectEnemyForItem(item_id) => {
                let alive_indices: Vec<usize> = battle
                    .as_ref()
                    .map(|b| {
                        b.enemies
                            .iter()
                            .enumerate()
                            .filter(|(_, e)| e.alive)
                            .map(|(i, _)| i)
                            .collect()
                    })
                    .unwrap_or_default();
                match key {
                    UiKey::Left | UiKey::Up | UiKey::Right | UiKey::Down => {
                        if !alive_indices.is_empty() {
                            let pos = alive_indices
                                .iter()
                                .position(|&i| i == self.battle_enemy_cursor)
                                .unwrap_or(0);
                            let next = if matches!(key, UiKey::Left | UiKey::Up) {
                                (pos + alive_indices.len() - 1) % alive_indices.len()
                            } else {
                                (pos + 1) % alive_indices.len()
                            };
                            self.battle_enemy_cursor = alive_indices[next];
                            if let Some(b) = battle.as_deref_mut() {
                                b.selected_enemy = Some(self.battle_enemy_cursor);
                            }
                        }
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_enemy = None;
                        }
                        // Authentic SDLPAL `uibattle.c:695-720,1577`: `kBattleMenuThrowItemSelect`
                        // stays set when entering enemy target selection, so Cancel returns to SelectItem.
                        self.view = UiView::BattleHud(BattleSubPhase::SelectItem);
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        let target = self.battle_enemy_cursor;
                        self.battle_memory[role_id].enemy_cursor = target;
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_enemy = None;
                        }
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        let usable = self.catalog.item_usable.get(&item_id).copied();
                        let encoded_target = if self.battle_item_filter == BattleItemFilter::ThrowOnly
                            && usable == Some(true)
                        {
                            pal_core::game::battle::encode_throw_target(target)
                        } else {
                            target
                        };
                        UiAction::BattleUseItemTarget {
                            item_id,
                            target: encoded_target,
                        }
                    }
                    _ => UiAction::None,
                }
            }
            BattleSubPhase::SelectAllyForItem(item_id) => {
                let party_len = battle
                    .as_ref()
                    .map(|b| b.heroes.len())
                    .unwrap_or(state.party.len())
                    .max(1);
                match key {
                    UiKey::Left | UiKey::Up => {
                        self.battle_ally_cursor = (self.battle_ally_cursor + party_len - 1) % party_len;
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_ally = Some(self.battle_ally_cursor);
                        }
                        UiAction::None
                    }
                    UiKey::Right | UiKey::Down => {
                        self.battle_ally_cursor = (self.battle_ally_cursor + 1) % party_len;
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_ally = Some(self.battle_ally_cursor);
                        }
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_ally = None;
                        }
                        // Authentic SDLPAL `uibattle.c:648-670,1577`: `kBattleMenuUseItemSelect`
                        // stays set when entering ally target selection, so Cancel returns to SelectItem.
                        self.view = UiView::BattleHud(BattleSubPhase::SelectItem);
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        let target = self.battle_ally_cursor;
                        if let Some(b) = battle.as_deref_mut() {
                            b.selected_ally = None;
                        }
                        self.view = UiView::BattleHud(BattleSubPhase::CommandWheel);
                        UiAction::BattleUseItemTarget { item_id, target }
                    }
                    _ => UiAction::None,
                }
            }
        }
    }
}
