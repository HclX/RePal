//! Non-battle keyboard navigation for title, dialogue, menus, grids, save slots, and shops.

use super::*;

impl UiState {
    /// Number of Title Options rows: 8 fixed + optional host "download all assets" item (#18).
    pub(crate) fn title_options_count(&self) -> usize {
        8 + usize::from(self.download_all.is_some())
    }

    /// Process a keyboard event in the current UI view and return any resulting `UiAction`.
    pub fn on_key(&mut self, key: UiKey, state: &GameState, battle: Option<&mut BattleVisuals>) -> UiAction {
        self.dirty = true;
        // Allow Esc / Cancel to immediately stop Auto-Battle (围攻) at any time!
        if key == UiKey::Cancel
            && battle.as_ref().map(|b| b.active && b.auto_battle).unwrap_or(false)
        {
            return UiAction::BattleCancelAuto;
        }
        match self.view.clone() {
            UiView::None => {
                match key {
                    UiKey::MenuToggle | UiKey::Cancel => {
                        // Authentic SDLPAL (`iCurMainMenuItem`): preserve last RootMenu cursor (#274).
                        self.view = UiView::RootMenu;
                    }
                    // Authentic SDLPAL field hotkeys (`play.c:558-585`): E=UseItem, W=Equip, F=Magic, S=Status.
                    UiKey::BattleUseItem => {
                        self.opened_via_hotkey = true;
                        self.item_grid_equip_mode = false;
                        self.restore_field_item_cursor(state);
                        self.item_sub_cursor = 0;
                        self.view = UiView::ItemGrid;
                    }
                    UiKey::BattleThrowItem => {
                        self.opened_via_hotkey = true;
                        self.item_grid_equip_mode = true;
                        self.restore_field_item_cursor(state);
                        self.item_sub_cursor = 1;
                        self.view = UiView::ItemGrid;
                    }
                    UiKey::BattleForce => {
                        self.opened_via_hotkey = true;
                        if state.party.len() > 1 {
                            self.role_cursor = 0;
                            self.view = UiView::RoleSelect(RoleSelectTarget::Magic);
                        } else {
                            self.active_role_idx = 0;
                            self.restore_field_magic_cursor(state);
                            self.view = UiView::MagicGrid;
                        }
                    }
                    UiKey::BattleStatus => {
                        self.opened_via_hotkey = true;
                        self.status_from_battle = false;
                        // Authentic SDLPAL `PAL_PlayerStatus` (`uigame.c:1051`): open StatusFbp000
                        // directly on party leader; Left/Right cycles members.
                        self.active_role_idx = 0;
                        self.view = UiView::StatusFbp000;
                    }
                    _ => {}
                }
                UiAction::None
            }
            UiView::Title => match key {
                UiKey::Up | UiKey::Left => {
                    self.title_cursor = (self.title_cursor + 2) % 3;
                    UiAction::None
                }
                UiKey::Down | UiKey::Right => {
                    self.title_cursor = (self.title_cursor + 1) % 3;
                    UiAction::None
                }
                UiKey::MenuToggle | UiKey::Cancel => {
                    self.title_options_cursor = 0;
                    self.view = UiView::TitleOptions;
                    UiAction::None
                }
                UiKey::Confirm => match self.title_cursor {
                    0 => {
                        self.root_cursor = 0;
                        self.sys_sub_cursor = 0;
                        self.field_item_memory = 0;
                        self.inv_cursor_idx = 0;
                        self.field_item_target_cursor = 0;
                        self.view = UiView::None;
                        UiAction::NewGame
                    }
                    1 => {
                        self.save_slot_cursor = 0;
                        self.view = UiView::SaveLoadSlots(SaveSlotMode::LoadFromTitle);
                        UiAction::None
                    }
                    _ => {
                        self.title_options_cursor = 0;
                        self.view = UiView::TitleOptions;
                        UiAction::None
                    }
                },
                _ => UiAction::None,
            },
            UiView::TitleOptions => match key {
                UiKey::Up | UiKey::Left => {
                    let n = self.title_options_count();
                    self.title_options_cursor = (self.title_options_cursor + n - 1) % n;
                    UiAction::None
                }
                UiKey::Down | UiKey::Right => {
                    let n = self.title_options_count();
                    self.title_options_cursor = (self.title_options_cursor + 1) % n;
                    UiAction::None
                }
                UiKey::Cancel | UiKey::MenuToggle => {
                    self.view = UiView::Title;
                    UiAction::None
                }
                UiKey::Confirm => match self.title_options_cursor {
                    0 => UiAction::OpenReplay,
                    1 => {
                        self.hd_mode = !self.hd_mode;
                        UiAction::ToggleHdMode
                    }
                    2 => {
                        self.cycle_lang();
                        UiAction::ToggleLanguage
                    }
                    3 => {
                        self.music_on = !self.music_on;
                        UiAction::ToggleMusic
                    }
                    4 => {
                        self.sfx_on = !self.sfx_on;
                        UiAction::ToggleSfx
                    }
                    5 => {
                        self.fullscreen = !self.fullscreen;
                        UiAction::ToggleFullscreen
                    }
                    6 => {
                        self.agent_mode = (self.agent_mode + 1) % 3;
                        UiAction::ToggleAgentMode
                    }
                    7 => UiAction::CheckForUpdate,
                    _ if self.download_all.is_some() => UiAction::DownloadAllAssets,
                    _ => UiAction::CheckForUpdate,
                },
                _ => UiAction::None,
            },
            UiView::ReplayFinished => match key {
                UiKey::Up | UiKey::Left => {
                    self.replay_finished_cursor = (self.replay_finished_cursor + 3) % 4;
                    UiAction::None
                }
                UiKey::Down | UiKey::Right => {
                    self.replay_finished_cursor = (self.replay_finished_cursor + 1) % 4;
                    UiAction::None
                }
                UiKey::Cancel => {
                    self.view = UiView::RootMenu;
                    UiAction::None
                }
                UiKey::Confirm => match self.replay_finished_cursor {
                    0 => {
                        self.view = UiView::None;
                        UiAction::ReplayRestart
                    }
                    1 => {
                        self.view = UiView::None;
                        UiAction::ReplayTakeOver
                    }
                    2 => UiAction::OpenReplay,
                    _ => {
                        self.title_cursor = 0;
                        self.view = UiView::Title;
                        UiAction::ReturnToTitle
                    }
                },
                _ => UiAction::None,
            },
            UiView::Dialog => {
                // Authentic SDLPAL `text.c:1602-1608`: `kKeySearch | kKeyMenu` while typing skips
                // to the full page after the current `UTIL_Delay(delay_ms)` slice finishes.
                if self.classic_strict && self.dialog.classic_typewriter_chars.is_some() {
                    if matches!(key, UiKey::Confirm | UiKey::Cancel | UiKey::MenuToggle) {
                        self.dialog.classic_skip_pending = true;
                    }
                    return UiAction::None;
                }
                // Multi-page dialogue pagination: advance through pages before showing choices or dismissing.
                // Authentic SDLPAL `text.c:1433`: `PAL_DialogWaitForKey` breaks on any keypress (`dwKeyPress != 0`).
                if self.dialog.page + 1 < self.dialog.total_pages {
                    self.dialog.page += 1;
                    self.dialog.classic_typewriter_chars = Some(1);
                    self.dialog.classic_typewriter_ms = 16;
                    self.dialog.classic_wait_phase = None;
                    self.dialog.classic_skip_pending = false;
                    return UiAction::None;
                }
                if !self.dialog.choices.is_empty() {
                    let n = self.dialog.choices.len();
                    match key {
                        UiKey::Up | UiKey::Left => {
                            self.dialog.choice_cursor = (self.dialog.choice_cursor + n - 1) % n;
                            UiAction::None
                        }
                        UiKey::Down | UiKey::Right => {
                            self.dialog.choice_cursor = (self.dialog.choice_cursor + 1) % n;
                            UiAction::None
                        }
                        UiKey::Confirm => {
                            let idx = self.dialog.choice_cursor;
                            self.view = UiView::None;
                            UiAction::DialogPickChoice(idx)
                        }
                        UiKey::Cancel | UiKey::MenuToggle => {
                            self.view = UiView::None;
                            UiAction::DialogPickChoice(n.saturating_sub(1))
                        }
                        _ => UiAction::None,
                    }
                } else {
                    self.snapshot_prev_dialog();
                    self.view = UiView::None;
                    UiAction::DialogAdvance
                }
            }
            UiView::RootMenu => {
                let count = if self.replay_mode || self.classic_strict { 4 } else { 5 };
                if self.root_cursor >= count {
                    self.root_cursor = 0;
                }
                match key {
                    UiKey::Up | UiKey::Left => {
                        self.root_cursor = (self.root_cursor + count - 1) % count;
                        UiAction::None
                    }
                    UiKey::Down | UiKey::Right => {
                        self.root_cursor = (self.root_cursor + 1) % count;
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        self.view = UiView::None;
                        UiAction::None
                    }
                    UiKey::Confirm => self.enter_root_selection(state),
                    _ => UiAction::None,
                }
            }
            UiView::RoleSelect(target) => {
                let n = state.party.len().max(1);
                match key {
                    UiKey::Up | UiKey::Left => {
                        self.role_cursor = (self.role_cursor + n - 1) % n;
                        UiAction::None
                    }
                    UiKey::Down | UiKey::Right => {
                        self.role_cursor = (self.role_cursor + 1) % n;
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        // Authentic SDLPAL `uigame.c:1010-1025`: in `classic_strict` (or when opened
                        // via field hotkey), exit straight to the field; normal menu navigation returns to RootMenu.
                        if self.classic_strict || self.opened_via_hotkey {
                            self.opened_via_hotkey = false;
                            self.view = UiView::None;
                        } else {
                            self.view = UiView::RootMenu;
                        }
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        self.active_role_idx = self.role_cursor.min(n - 1);
                        self.grid_cursor = 0;
                        self.equip_slot_cursor = 0;
                        self.status_from_battle = false;
                        self.view = match target {
                            RoleSelectTarget::Status => UiView::StatusFbp000,
                            RoleSelectTarget::Magic => {
                                self.restore_field_magic_cursor(state);
                                UiView::MagicGrid
                            }
                            RoleSelectTarget::Equip => UiView::EquipFbp001,
                        };
                        UiAction::None
                    }
                    _ => UiAction::None,
                }
            }
            UiView::StatusFbp000 => {
                let n = state.party.len().max(1);
                if self.classic_strict && !self.status_from_battle {
                    // Authentic SDLPAL `PAL_PlayerStatus` (`uigame.c:1010-1011, 1269-1285`):
                    // Up/Left at first member, Down/Right/Confirm at last member, or Menu/Cancel
                    // exits straight back to the field (`goto out;`).
                    match key {
                        UiKey::Left | UiKey::Up | UiKey::PageUp => {
                            if self.active_role_idx == 0 {
                                self.opened_via_hotkey = false;
                                self.view = UiView::None;
                            } else {
                                self.active_role_idx -= 1;
                            }
                            return UiAction::None;
                        }
                        UiKey::Right | UiKey::Down | UiKey::PageDown | UiKey::Confirm => {
                            if self.active_role_idx + 1 >= n {
                                self.opened_via_hotkey = false;
                                self.view = UiView::None;
                            } else {
                                self.active_role_idx += 1;
                            }
                            return UiAction::None;
                        }
                        UiKey::Cancel | UiKey::MenuToggle => {
                            self.opened_via_hotkey = false;
                            self.view = UiView::None;
                            return UiAction::None;
                        }
                        _ => return UiAction::None,
                    }
                }
                match key {
                    UiKey::Left | UiKey::Up | UiKey::PageUp => {
                        self.active_role_idx = (self.active_role_idx + n - 1) % n;
                        UiAction::None
                    }
                    UiKey::Right | UiKey::Down | UiKey::PageDown => {
                        self.active_role_idx = (self.active_role_idx + 1) % n;
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle | UiKey::Confirm => {
                        if self.status_from_battle {
                            self.status_from_battle = false;
                            let ret = self.status_return_phase.clone();
                            self.status_return_phase = BattleSubPhase::CommandWheel;
                            self.view = UiView::BattleHud(ret);
                        } else if self.opened_via_hotkey {
                            self.opened_via_hotkey = false;
                            self.view = UiView::None;
                        } else {
                            self.view = UiView::RootMenu;
                        }
                        UiAction::None
                    }
                    _ => UiAction::None,
                }
            }
            UiView::EquipFbp001 => {
                match key {
                    UiKey::Up | UiKey::Left => {
                        self.equip_slot_cursor = (self.equip_slot_cursor + 5) % 6;
                        UiAction::None
                    }
                    UiKey::Down | UiKey::Right => {
                        self.equip_slot_cursor = (self.equip_slot_cursor + 1) % 6;
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        self.item_grid_equip_mode = false;
                        if self.opened_via_hotkey {
                            self.opened_via_hotkey = false;
                            self.view = UiView::None;
                        } else {
                            self.view = UiView::ItemSubmenu;
                        }
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        let role_id = state
                            .party
                            .get(self.active_role_idx)
                            .map(|p| p.role_id as usize)
                            .unwrap_or(0)
                            .min(5);
                        let target_slot = self.equip_slot_cursor as u8;
                        let current_eq = state
                            .roles
                            .get(role_id)
                            .map(|r| r.equipment[self.equip_slot_cursor])
                            .unwrap_or(0);
                        let mut candidates: Vec<u16> = state
                            .inventory
                            .iter()
                            .filter(|(_, &q)| q > 0)
                            .map(|(&id, _)| id)
                            .filter(|id| {
                                if self.catalog.item_equip_slot.is_empty() {
                                    true
                                } else {
                                    let slot_ok =
                                        self.catalog.item_equip_slot.get(id) == Some(&target_slot);
                                    let mask =
                                        self.catalog.item_equip_mask.get(id).copied().unwrap_or(0);
                                    let role_ok = mask == 0 || (mask & (1 << role_id)) != 0;
                                    slot_ok && role_ok
                                }
                            })
                            .collect();
                        candidates.sort_unstable();
                        // Cycle to the next equippable item strictly greater than current_eq,
                        // wrapping back to candidates[0] so 3rd+ items for a slot are reachable.
                        let item_id = candidates
                            .iter()
                            .copied()
                            .find(|&id| id > current_eq)
                            .or_else(|| candidates.first().copied())
                            .unwrap_or(0);
                        if item_id > 0 {
                            UiAction::EquipItem {
                                item_id,
                                slot: self.equip_slot_cursor,
                                role_idx: self.active_role_idx,
                            }
                        } else {
                            UiAction::None
                        }
                    }
                    _ => UiAction::None,
                }
            }
            UiView::ItemSubmenu => match key {
                UiKey::Up | UiKey::Down | UiKey::Left | UiKey::Right => {
                    self.item_sub_cursor = 1 - (self.item_sub_cursor % 2);
                    UiAction::None
                }
                UiKey::Cancel | UiKey::MenuToggle => {
                    // Authentic SDLPAL `uigame.c:1021-1025`: in `classic_strict` (or hotkey),
                    // exit straight to the field; normal menu navigation returns to RootMenu.
                    if self.classic_strict || self.opened_via_hotkey {
                        self.opened_via_hotkey = false;
                        self.view = UiView::None;
                    } else {
                        self.view = UiView::RootMenu;
                    }
                    UiAction::None
                }
                UiKey::Confirm => {
                    // Authentic SDLPAL `uigame.c:901-913`: Equip (0) is on top and opens the
                    // inventory grid in equip mode; Use (1) is below.
                    if self.item_sub_cursor == 1 {
                        self.item_grid_equip_mode = false;
                        self.restore_field_item_cursor(state);
                        self.view = UiView::ItemGrid;
                    } else {
                        self.item_grid_equip_mode = true;
                        self.restore_field_item_cursor(state);
                        self.view = UiView::ItemGrid;
                    }
                    UiAction::None
                }
                _ => UiAction::None,
            },
            UiView::ItemGrid => {
                let items = Self::ordered_inventory_ids(state);
                let count = items.len();
                if count == 0 {
                    self.grid_cursor = 0;
                } else if self.grid_cursor >= count {
                    self.grid_cursor = count - 1;
                }
                let cols = if self.lang.is_en() { 2 } else { 3 };
                let page_jump = cols * 7; // Authentic SDLPAL 7-row PgUp/PgDn paging (#274)
                match key {
                    UiKey::Cancel | UiKey::MenuToggle => {
                        // Authentic SDLPAL `itemmenu.c:30` (`iCurInvMenuItem`): persist last hovered item.
                        if let Some(&item_id) = items.get(self.grid_cursor) {
                            self.field_item_memory = item_id;
                        }
                        self.inv_cursor_idx = self.grid_cursor;
                        self.item_grid_equip_mode = false;
                        if self.classic_strict || self.opened_via_hotkey {
                            self.opened_via_hotkey = false;
                            self.view = UiView::None;
                        } else {
                            self.view = UiView::ItemSubmenu;
                        }
                        UiAction::None
                    }
                    UiKey::Left => {
                        // Authentic SDLPAL: clamp at index 0, never exit grid on Left (#274).
                        if count > 0 && self.grid_cursor > 0 {
                            self.grid_cursor -= 1;
                            self.inv_cursor_idx = self.grid_cursor;
                        }
                        UiAction::None
                    }
                    UiKey::Right => {
                        if count > 0 && self.grid_cursor + 1 < count {
                            self.grid_cursor += 1;
                            self.inv_cursor_idx = self.grid_cursor;
                        }
                        UiAction::None
                    }
                    UiKey::Up => {
                        // Authentic SDLPAL `itemmenu.c:107-108`: clamp `idx - cols` to `0`.
                        self.grid_cursor = self.grid_cursor.saturating_sub(cols);
                        self.inv_cursor_idx = self.grid_cursor;
                        UiAction::None
                    }
                    UiKey::Down => {
                        // Authentic SDLPAL `itemmenu.c:109-110`: clamp `idx + cols` to `count - 1`.
                        if count > 0 {
                            self.grid_cursor = (self.grid_cursor + cols).min(count - 1);
                            self.inv_cursor_idx = self.grid_cursor;
                        }
                        UiAction::None
                    }
                    UiKey::PageUp => {
                        if count > 0 {
                            self.grid_cursor = self.grid_cursor.saturating_sub(page_jump);
                            self.inv_cursor_idx = self.grid_cursor;
                        }
                        UiAction::None
                    }
                    UiKey::PageDown => {
                        if count > 0 {
                            self.grid_cursor = (self.grid_cursor + page_jump).min(count - 1);
                            self.inv_cursor_idx = self.grid_cursor;
                        }
                        UiAction::None
                    }
                    UiKey::Home => {
                        self.grid_cursor = 0;
                        self.inv_cursor_idx = 0;
                        UiAction::None
                    }
                    UiKey::End => {
                        if count > 0 {
                            self.grid_cursor = count - 1;
                            self.inv_cursor_idx = self.grid_cursor;
                        }
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        if let Some(&item_id) = items.get(self.grid_cursor) {
                            self.field_item_memory = item_id;
                            self.inv_cursor_idx = self.grid_cursor;
                            if self.item_grid_equip_mode {
                                // Authentic SDLPAL `play.c:350-358`, `itemmenu.c:285`, `uigame.c:1853`:
                                // any equippable item opens `PAL_EquipItemMenu(wItem)` defaulting to
                                // party slot 0, regardless of whether `active_role_idx` can equip it.
                                if !self.catalog.item_equip_slot.contains_key(&item_id) {
                                    return UiAction::None;
                                }
                                self.view = UiView::EquipItemTarget {
                                    item_id,
                                    target_idx: 0,
                                };
                                return UiAction::None;
                            }
                            let usable = self.catalog.item_usable.get(&item_id).copied().unwrap_or(false);
                            let consumable = self.catalog.item_consumable.get(&item_id).copied().unwrap_or(false);
                            let target_all = self.catalog.item_target_all.get(&item_id).copied().unwrap_or(false);
                            if usable && consumable && !target_all {
                                // In `classic_strict`, match SDLPAL static `sSelectedPlayer` (`uigame.c:1311,1320-1323`).
                                // In normal HD/Classic, default to the currently selected role.
                                let target_idx = if self.classic_strict {
                                    let idx = if self.field_item_target_cursor < state.party.len() {
                                        self.field_item_target_cursor
                                    } else {
                                        0
                                    };
                                    self.field_item_target_cursor = idx;
                                    idx
                                } else {
                                    self.active_role_idx.min(state.party.len().saturating_sub(1))
                                };
                                self.view = UiView::FieldItemTarget { item_id, target_idx };
                                UiAction::None
                            } else {
                                UiAction::UseItem {
                                    item_id,
                                    role_idx: self.active_role_idx,
                                }
                            }
                        } else {
                            UiAction::None
                        }
                    }
                    _ => UiAction::None,
                }
            }
            UiView::FieldItemTarget { item_id, mut target_idx } => {
                // Authentic SDLPAL `uigame.c:1467-1470`: once item count hits 0,
                // any keypress exits `PAL_ItemUseMenu` back to `ItemGrid`.
                if state.inventory.get(&item_id).copied().unwrap_or(0) == 0 {
                    self.view = UiView::ItemGrid;
                    return UiAction::None;
                }
                let n = state.party.len().max(1);
                target_idx = target_idx.min(n - 1);
                match key {
                    UiKey::Cancel | UiKey::MenuToggle => {
                        self.view = UiView::ItemGrid;
                        UiAction::None
                    }
                    UiKey::Left | UiKey::Up => {
                        // Authentic SDLPAL `uigame.c:1473-1480`: wrap around `0 -> max`.
                        let next_idx = (target_idx + n - 1) % n;
                        self.field_item_target_cursor = next_idx;
                        self.view = UiView::FieldItemTarget {
                            item_id,
                            target_idx: next_idx,
                        };
                        UiAction::None
                    }
                    UiKey::Right | UiKey::Down => {
                        // Authentic SDLPAL `uigame.c:1481-1488`: wrap around `max -> 0`.
                        let next_idx = (target_idx + 1) % n;
                        self.field_item_target_cursor = next_idx;
                        self.view = UiView::FieldItemTarget {
                            item_id,
                            target_idx: next_idx,
                        };
                        UiAction::None
                    }
                    UiKey::Confirm => UiAction::UseItem {
                        item_id,
                        role_idx: target_idx,
                    },
                    _ => UiAction::None,
                }
            }
            UiView::EquipItemTarget { item_id, mut target_idx } => {
                // Authentic SDLPAL `uigame.c:2009-2012`: when `wLastUnequippedItem == 0`,
                // any keypress exits `PAL_EquipItemMenu` back to `ItemGrid`.
                if item_id == 0 {
                    self.view = UiView::ItemGrid;
                    return UiAction::None;
                }
                let n = state.party.len().max(1);
                target_idx = target_idx.min(n - 1);
                match key {
                    UiKey::Cancel | UiKey::MenuToggle => {
                        self.view = UiView::ItemGrid;
                        UiAction::None
                    }
                    UiKey::Left | UiKey::Up => {
                        // Authentic SDLPAL `uigame.c:2014-2021`: wrap around `0 -> max`.
                        self.view = UiView::EquipItemTarget {
                            item_id,
                            target_idx: (target_idx + n - 1) % n,
                        };
                        UiAction::None
                    }
                    UiKey::Right | UiKey::Down => {
                        // Authentic SDLPAL `uigame.c:2022-2029`: wrap around `max -> 0`.
                        self.view = UiView::EquipItemTarget {
                            item_id,
                            target_idx: (target_idx + 1) % n,
                        };
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        let Some(&slot) = self.catalog.item_equip_slot.get(&item_id) else {
                            return UiAction::None;
                        };
                        let role_id = state
                            .party
                            .get(target_idx)
                            .map(|p| p.role_id as usize)
                            .unwrap_or(0);
                        let mask = self.catalog.item_equip_mask.get(&item_id).copied().unwrap_or(0);
                        if mask != 0 && (mask & (1 << role_id)) == 0 {
                            return UiAction::None;
                        }
                        UiAction::EquipItem {
                            item_id,
                            role_idx: target_idx,
                            slot: slot as usize,
                        }
                    }
                    _ => UiAction::None,
                }
            }
            UiView::MagicGrid => {
                let role_id = state
                    .party
                    .get(self.active_role_idx)
                    .map(|p| p.role_id as usize)
                    .unwrap_or(0)
                    .min(5);
                let count = state.roles[role_id].magics.len();
                if count == 0 {
                    self.grid_cursor = 0;
                } else if self.grid_cursor >= count {
                    self.grid_cursor = count - 1;
                }
                let cols = if self.lang.is_en() { 2 } else { 3 };
                let page_jump = cols * 7;
                match key {
                    UiKey::Cancel | UiKey::MenuToggle => {
                        if self.classic_strict || self.opened_via_hotkey {
                            self.opened_via_hotkey = false;
                            self.view = UiView::None;
                        } else if state.party.len() > 1 {
                            self.view = UiView::RoleSelect(RoleSelectTarget::Magic);
                        } else {
                            self.view = UiView::RootMenu;
                        }
                        UiAction::None
                    }
                    UiKey::Left => {
                        // Authentic SDLPAL: clamp at index 0, never exit grid on Left (#274).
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
                        // Authentic SDLPAL `magicmenu.c:111-112`: clamp `idx - cols` to `0`.
                        self.grid_cursor = self.grid_cursor.saturating_sub(cols);
                        UiAction::None
                    }
                    UiKey::Down => {
                        // Authentic SDLPAL `magicmenu.c:113-114`: clamp `idx + cols` to `count - 1`.
                        if count > 0 {
                            self.grid_cursor = (self.grid_cursor + cols).min(count - 1);
                        }
                        UiAction::None
                    }
                    UiKey::PageUp => {
                        if count > 0 {
                            self.grid_cursor = self.grid_cursor.saturating_sub(page_jump);
                        }
                        UiAction::None
                    }
                    UiKey::PageDown => {
                        if count > 0 {
                            self.grid_cursor = (self.grid_cursor + page_jump).min(count - 1);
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
                        if let Some(&magic_id) = state.roles[role_id].magics.get(self.grid_cursor) {
                            self.field_magic_memory[role_id] = magic_id;
                            let target_all = self.catalog.magic_target_all.get(&magic_id).copied().unwrap_or(false);
                            let mp_cost = self.catalog.magic_mp_cost.get(&magic_id).copied().unwrap_or(0);
                            if !target_all
                                && state.roles[role_id].mp >= mp_cost
                            {
                                // In `classic_strict`, match SDLPAL `uigame.c:766` (slot 0).
                                // In normal HD/Classic, default to lowest-HP% living party member.
                                let default_target = if self.classic_strict {
                                    0
                                } else {
                                    state
                                        .party
                                        .iter()
                                        .enumerate()
                                        .filter_map(|(idx, pm)| {
                                            let r = &state.roles[(pm.role_id as usize).min(5)];
                                            if r.hp > 0 && r.hp < r.max_hp {
                                                Some((idx, (r.hp as f64) / (r.max_hp.max(1) as f64)))
                                            } else {
                                                None
                                            }
                                        })
                                        .min_by(|a, b| a.1.total_cmp(&b.1))
                                        .map(|(idx, _)| idx)
                                        .unwrap_or_else(|| self.active_role_idx.min(state.party.len() - 1))
                                };
                                self.view = UiView::FieldMagicTarget {
                                    caster_idx: self.active_role_idx,
                                    magic_id,
                                    target_idx: default_target,
                                };
                                UiAction::None
                            } else {
                                UiAction::CastMagic {
                                    magic_id,
                                    role_idx: self.active_role_idx,
                                    target_idx: None,
                                }
                            }
                        } else {
                            UiAction::None
                        }
                    }
                    _ => UiAction::None,
                }
            }
            UiView::FieldMagicTarget {
                caster_idx,
                magic_id,
                mut target_idx,
            } => {
                let n = state.party.len().max(1);
                target_idx = target_idx.min(n - 1);
                match key {
                    UiKey::Cancel | UiKey::MenuToggle => {
                        self.view = UiView::MagicGrid;
                        UiAction::None
                    }
                    UiKey::Left | UiKey::Up => {
                        // Authentic SDLPAL uigame.c:841-848: clamp at 0
                        self.view = UiView::FieldMagicTarget {
                            caster_idx,
                            magic_id,
                            target_idx: target_idx.saturating_sub(1),
                        };
                        UiAction::None
                    }
                    UiKey::Right | UiKey::Down => {
                        // Authentic SDLPAL uigame.c:849-856: clamp at party.len() - 1
                        self.view = UiView::FieldMagicTarget {
                            caster_idx,
                            magic_id,
                            target_idx: (target_idx + 1).min(n - 1),
                        };
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        // Authentic SDLPAL uigame.c:828-835: stay in target select if caster still has MP after cast
                        let caster_role = state
                            .party
                            .get(caster_idx)
                            .map(|p| p.role_id as usize)
                            .unwrap_or(0)
                            .min(5);
                        let cost = self.catalog.magic_mp_cost.get(&magic_id).copied().unwrap_or(0);
                        if state.roles[caster_role].mp < cost.saturating_mul(2) {
                            self.view = UiView::MagicGrid;
                        }
                        UiAction::CastMagic {
                            magic_id,
                            role_idx: caster_idx,
                            target_idx: Some(target_idx),
                        }
                    }
                    _ => UiAction::None,
                }
            }
            UiView::SystemSubmenu => {
                let count = if self.replay_mode { 4 } else { 5 };
                if self.sys_sub_cursor >= count {
                    self.sys_sub_cursor = 0;
                }
                match key {
                    UiKey::Up | UiKey::Left => {
                        self.sys_sub_cursor = (self.sys_sub_cursor + count - 1) % count;
                        UiAction::None
                    }
                    UiKey::Down | UiKey::Right => {
                        self.sys_sub_cursor = (self.sys_sub_cursor + 1) % count;
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        // Authentic SDLPAL `uigame.c:1031-1035`: cancelling SystemMenu returns
                        // to RootMenu (does not `goto out;` straight to field).
                        if self.opened_via_hotkey {
                            self.opened_via_hotkey = false;
                            self.view = UiView::None;
                        } else {
                            self.view = UiView::RootMenu;
                        }
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        // In replay mode, index 0 (Save Game) is hidden, so shift by +1.
                        let idx = if self.replay_mode {
                            self.sys_sub_cursor + 1
                        } else {
                            self.sys_sub_cursor
                        };
                        match idx {
                            0 => {
                                self.save_slot_cursor = 0;
                                self.view = UiView::SaveLoadSlots(SaveSlotMode::SaveInGame);
                                UiAction::None
                            }
                            1 => {
                                self.save_slot_cursor = 0;
                                self.view = UiView::SaveLoadSlots(SaveSlotMode::LoadInGame);
                                UiAction::None
                            }
                            2 => {
                                self.music_on = !self.music_on;
                                UiAction::ToggleMusic
                            }
                            3 => {
                                self.sfx_on = !self.sfx_on;
                                UiAction::ToggleSfx
                            }
                            _ => {
                                self.title_cursor = 0;
                                self.view = UiView::Title;
                                UiAction::ReturnToTitle
                            }
                        }
                    }
                    _ => UiAction::None,
                }
            }
            UiView::RemakeSubmenu => {
                let count = if self.replay_mode {
                    5
                } else {
                    10 + usize::from(self.download_all.is_some())
                };
                if self.remake_sub_cursor >= count {
                    self.remake_sub_cursor = 0;
                }
                match key {
                    UiKey::Up | UiKey::Left => {
                        self.remake_sub_cursor = (self.remake_sub_cursor + count - 1) % count;
                        UiAction::None
                    }
                    UiKey::Down | UiKey::Right => {
                        self.remake_sub_cursor = (self.remake_sub_cursor + 1) % count;
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        if self.opened_via_hotkey {
                            self.opened_via_hotkey = false;
                            self.view = UiView::None;
                        } else {
                            self.view = UiView::RootMenu;
                        }
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        if self.replay_mode {
                            match self.remake_sub_cursor {
                                0 => {
                                    self.hd_mode = !self.hd_mode;
                                    UiAction::ToggleHdMode
                                }
                                1 => {
                                    self.cycle_lang();
                                    UiAction::ToggleLanguage
                                }
                                2 => {
                                    self.view = UiView::None;
                                    UiAction::OpenReplay
                                }
                                3 => UiAction::TakeScreenshot,
                                _ => {
                                    self.fullscreen = !self.fullscreen;
                                    UiAction::ToggleFullscreen
                                }
                            }
                        } else {
                            match self.remake_sub_cursor {
                                0 => UiAction::ExportSave,
                                1 => UiAction::ImportSave,
                                2 => {
                                    self.hd_mode = !self.hd_mode;
                                    UiAction::ToggleHdMode
                                }
                                3 => {
                                    self.cycle_lang();
                                    UiAction::ToggleLanguage
                                }
                                4 => UiAction::CopyReplayReport,
                                5 => UiAction::TakeScreenshot,
                                6 => {
                                    self.fullscreen = !self.fullscreen;
                                    UiAction::ToggleFullscreen
                                }
                                7 => {
                                    self.agent_mode = (self.agent_mode + 1) % 3;
                                    UiAction::ToggleAgentMode
                                }
                                8 => UiAction::RestartRecording,
                                9 => UiAction::ExportReplay,
                                _ => UiAction::DownloadAllAssets,
                            }
                        }
                    }
                    _ => UiAction::None,
                }
            }
            UiView::ReplayChapters => {
                let n = self.replay_chapters.len();
                let page_size = 5usize;
                if n > 0 && self.replay_chapter_cursor >= n {
                    self.replay_chapter_cursor = n - 1;
                }
                match key {
                    UiKey::Up => {
                        if n > 0 {
                            self.replay_chapter_cursor = (self.replay_chapter_cursor + n - 1) % n;
                        }
                        UiAction::None
                    }
                    UiKey::Down => {
                        if n > 0 {
                            self.replay_chapter_cursor = (self.replay_chapter_cursor + 1) % n;
                        }
                        UiAction::None
                    }
                    UiKey::Left | UiKey::PageUp => {
                        if n > 0 {
                            let step = page_size.min(n);
                            self.replay_chapter_cursor = (self.replay_chapter_cursor + n - step) % n;
                        }
                        UiAction::None
                    }
                    UiKey::Right | UiKey::PageDown => {
                        if n > 0 {
                            let step = page_size.min(n);
                            self.replay_chapter_cursor = (self.replay_chapter_cursor + step) % n;
                        }
                        UiAction::None
                    }
                    UiKey::Home => {
                        self.replay_chapter_cursor = 0;
                        UiAction::None
                    }
                    UiKey::End => {
                        if n > 0 {
                            self.replay_chapter_cursor = n - 1;
                        }
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        if self.opened_via_hotkey {
                            self.opened_via_hotkey = false;
                            self.view = UiView::None;
                        } else {
                            self.view = UiView::RootMenu;
                        }
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        if n > 0 {
                            let idx = self.replay_chapter_cursor;
                            self.view = UiView::None;
                            UiAction::ReplayJumpChapter(idx)
                        } else {
                            UiAction::None
                        }
                    }
                    _ => UiAction::None,
                }
            }
            UiView::SaveLoadSlots(mode) => {
                if mode == SaveSlotMode::SaveInGame {
                    self.save_tab = crate::state::SaveTab::User;
                }
                let list_len = self.active_save_list(mode).len();
                if list_len > 0 && self.save_slot_cursor >= list_len {
                    self.save_slot_cursor = 0;
                }
                let n = list_len.max(1);
                let page_size = 5usize;
                match key {
                    UiKey::Tab | UiKey::BattleUseItem if mode != SaveSlotMode::SaveInGame => {
                        self.save_tab = self.save_tab.next();
                        self.save_slot_cursor = 0;
                        UiAction::None
                    }
                    UiKey::BattleFlee if mode != SaveSlotMode::SaveInGame => {
                        self.save_tab = self.save_tab.prev();
                        self.save_slot_cursor = 0;
                        UiAction::None
                    }
                    UiKey::Up => {
                        self.save_slot_cursor = (self.save_slot_cursor + n - 1) % n;
                        UiAction::None
                    }
                    UiKey::Down => {
                        self.save_slot_cursor = (self.save_slot_cursor + 1) % n;
                        UiAction::None
                    }
                    UiKey::Left | UiKey::PageUp => {
                        let step = page_size.min(n);
                        self.save_slot_cursor = (self.save_slot_cursor + n - step) % n;
                        UiAction::None
                    }
                    UiKey::Right | UiKey::PageDown => {
                        let step = page_size.min(n);
                        self.save_slot_cursor = (self.save_slot_cursor + step) % n;
                        UiAction::None
                    }
                    UiKey::Home => {
                        self.save_slot_cursor = 0;
                        UiAction::None
                    }
                    UiKey::End => {
                        self.save_slot_cursor = n - 1;
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        self.view = match mode {
                            SaveSlotMode::LoadFromTitle => UiView::Title,
                            // Authentic SDLPAL `uigame.c:582-612,1031`: returning from
                            // `PAL_SaveSlotMenu()` inside `PAL_SystemMenu()` (even on cancel)
                            // returns TRUE to `PAL_InGameMenu()` and closes straight to field.
                            _ => UiView::None,
                        };
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        let slot = self.save_slot_cursor;
                        match mode {
                            SaveSlotMode::SaveInGame => {
                                self.view = UiView::None;
                                UiAction::SaveSlot(slot)
                            }
                            SaveSlotMode::LoadFromTitle | SaveSlotMode::LoadInGame => {
                                let exists = self
                                    .active_save_list(mode)
                                    .get(slot)
                                    .map(|s| s.exists)
                                    .unwrap_or(false);
                                if !exists {
                                    UiAction::None
                                } else {
                                    self.view = UiView::None;
                                    match self.save_tab {
                                        crate::state::SaveTab::User => UiAction::LoadSlot(slot),
                                        crate::state::SaveTab::Demo => UiAction::LoadDemoSave(slot),
                                        crate::state::SaveTab::Original => UiAction::LoadOrigSave(slot),
                                    }
                                }
                            }
                        }
                    }
                    _ => UiAction::None,
                }
            }
            UiView::Shop | UiView::PawnshopSell => {
                let is_sell = self.view == UiView::PawnshopSell;
                let n = self.shop_items.len();
                match key {
                    UiKey::Up | UiKey::Left => {
                        if n > 0 {
                            self.shop_cursor = (self.shop_cursor + n - 1) % n;
                        }
                        self.pawnshop_confirm_idx = None;
                        UiAction::None
                    }
                    UiKey::Down | UiKey::Right => {
                        if n > 0 {
                            self.shop_cursor = (self.shop_cursor + 1) % n;
                        }
                        self.pawnshop_confirm_idx = None;
                        UiAction::None
                    }
                    UiKey::PageUp => {
                        if n > 0 {
                            self.shop_cursor = self.shop_cursor.saturating_sub(6);
                        }
                        self.pawnshop_confirm_idx = None;
                        UiAction::None
                    }
                    UiKey::PageDown => {
                        if n > 0 {
                            self.shop_cursor = (self.shop_cursor + 6).min(n - 1);
                        }
                        self.pawnshop_confirm_idx = None;
                        UiAction::None
                    }
                    UiKey::Home => {
                        self.shop_cursor = 0;
                        self.pawnshop_confirm_idx = None;
                        UiAction::None
                    }
                    UiKey::End => {
                        if n > 0 {
                            self.shop_cursor = n - 1;
                        }
                        self.pawnshop_confirm_idx = None;
                        UiAction::None
                    }
                    UiKey::Cancel | UiKey::MenuToggle => {
                        if is_sell && self.pawnshop_confirm_idx.is_some() {
                            self.pawnshop_confirm_idx = None;
                            return UiAction::None;
                        }
                        self.pawnshop_confirm_idx = None;
                        self.view = UiView::None;
                        UiAction::None
                    }
                    UiKey::Confirm => {
                        if let Some(entry) = self.shop_items.get(self.shop_cursor) {
                            if is_sell {
                                // Require a 2nd confirm before selling to prevent accidental liquidation (#181).
                                if self.pawnshop_confirm_idx != Some(self.shop_cursor) {
                                    self.pawnshop_confirm_idx = Some(self.shop_cursor);
                                    UiAction::None
                                } else {
                                    self.pawnshop_confirm_idx = None;
                                    UiAction::SellItem {
                                        item_id: entry.item_id,
                                        price: entry.price,
                                    }
                                }
                            } else {
                                UiAction::BuyItem {
                                    item_id: entry.item_id,
                                    price: entry.price,
                                }
                            }
                        } else {
                            self.pawnshop_confirm_idx = None;
                            UiAction::None
                        }
                    }
                    _ => UiAction::None,
                }
            }
            UiView::BattleHud(phase) => self.on_battle_key(key, phase, state, battle),
            UiView::BattleVictory => match key {
                UiKey::Confirm | UiKey::Cancel | UiKey::MenuToggle => {
                    self.view = UiView::None;
                    UiAction::DialogAdvance
                }
                _ => UiAction::None,
            },
        }
    }

    fn enter_root_selection(&mut self, state: &GameState) -> UiAction {
        self.opened_via_hotkey = false;
        if self.replay_mode {
            match self.root_cursor {
                0 => {
                    self.view = UiView::ReplayChapters;
                    UiAction::None
                }
                1 => {
                    self.view = UiView::None;
                    UiAction::ReplayTakeOver
                }
                2 => {
                    // Authentic SDLPAL (`iCurSystemMenuItem`): remember cursor (#274).
                    self.view = UiView::SystemSubmenu;
                    UiAction::None
                }
                _ => {
                    self.remake_sub_cursor = 0;
                    self.view = UiView::RemakeSubmenu;
                    UiAction::None
                }
            }
        } else {
            match self.root_cursor {
                0 => {
                    self.status_from_battle = false;
                    // Authentic SDLPAL `uigame.c:1010` (`PAL_PlayerStatus`): open Status directly
                    // on party leader; Left/Right cycles members.
                    self.active_role_idx = 0;
                    self.view = UiView::StatusFbp000;
                }
                1 => {
                    if state.party.len() > 1 {
                        self.role_cursor = 0;
                        self.view = UiView::RoleSelect(RoleSelectTarget::Magic);
                    } else {
                        self.active_role_idx = 0;
                        self.restore_field_magic_cursor(state);
                        self.view = UiView::MagicGrid;
                    }
                }
                2 => {
                    self.item_sub_cursor = 0;
                    self.view = UiView::ItemSubmenu;
                }
                3 => {
                    // Authentic SDLPAL (`iCurSystemMenuItem`): remember cursor (#274).
                    self.view = UiView::SystemSubmenu;
                }
                _ => {
                    self.remake_sub_cursor = 0;
                    self.view = UiView::RemakeSubmenu;
                }
            }
            UiAction::None
        }
    }

}
