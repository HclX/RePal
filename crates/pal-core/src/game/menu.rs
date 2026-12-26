//! Field-menu actions: equip, field magic, shops. Ports of the legacy `GameState` helpers
//! (`equipItemOnRole`, `castFieldMagic`) and the HUD's buy/sell handlers.

use super::{Game, HostCmd};

/// Equip row (`11..=16`, as used by `equip_item` / `role_set_attr_equip`) → slot index.
fn row_to_slot(row: i32) -> Option<usize> {
    (11..=16).contains(&row).then(|| (row - 11) as usize)
}

impl Game {
    /// Equipment slot for an item (legacy `getItemSlot`).
    pub fn item_slot(&self, item_id: u16) -> Option<usize> {
        let it = self.data.items.get(&item_id).filter(|i| i.equipable)?;
        let lbl = self.prog.label_id(&it.script_equip).unwrap_or(0);
        if let Some(block) = self.prog.block(lbl) {
            if let Some(s) = block.iter().find(|s| s.op == 0x0018).and_then(|s| row_to_slot(s.a[0])) {
                return Some(s);
            }
        }
        Some(match item_id {
            163..=195 => 3,
            196..=207 => 0,
            208..=224 => 2,
            225..=234 => 1,
            235..=247 => 4,
            _ => 5,
        })
    }

    /// Role equip permission from item flag bits 6..11 (SDLPAL `uigame.c:1931`).
    pub fn can_role_equip(&self, role: usize, item_id: u16) -> bool {
        if role >= 6 {
            return false;
        }
        let Some(it) = self.data.items.get(&item_id).filter(|i| i.equipable) else { return false };
        let mask = (it.flags >> 6) & 0x3f;
        mask & (1 << role) != 0
    }

    /// Stat bonuses `[attack, magic_power, defense, dexterity, flee]` granted by an item.
    pub fn item_stat_bonuses(&self, item_id: u16) -> [i32; 5] {
        let mut b = [0; 5];
        let Some(it) = self.data.items.get(&item_id).filter(|i| i.equipable) else { return b };
        let lbl = self.prog.label_id(&it.script_equip).unwrap_or(0);
        if let Some(block) = self.prog.block(lbl).filter(|bl| !bl.is_empty()) {
            for s in block.iter().filter(|s| s.op == 0x0017) {
                if (17..=21).contains(&s.a[1]) {
                    b[(s.a[1] - 17) as usize] += s.s16(2);
                }
            }
            return b;
        }
        // Legacy fallback: parse "武术+N" style numbers out of the description (review B10).
        for (i, key) in ["武术", "灵力", "防御", "身法", "吉运"].iter().enumerate() {
            if let Some(pos) = it.desc.find(key) {
                let rest = &it.desc[pos + key.len()..];
                let num: String = rest.chars().take_while(|c| *c == '+' || *c == '-' || c.is_ascii_digit()).collect();
                b[i] = num.parse().unwrap_or(0);
            }
        }
        b
    }

    /// Merge an English i18n JSON overlay into `self.data.i18n_en`.
    pub fn load_i18n_en(&mut self, doc: &serde_json::Value) {
        self.data.load_i18n_en(doc);
    }

    pub fn role_display_name(&self, role_id: usize) -> String {
        if self.world.lang.is_en() {
            if let Some(en) = self.data.i18n_en.role_name(role_id as u16) {
                return en.to_string();
            }
        }
        self.world
            .roles
            .get(role_id)
            .map(|r| self.world.t(&r.name, &r.name_hant).to_string())
            .unwrap_or_default()
    }

    pub fn item_display_name(&self, item_id: u16) -> String {
        if self.world.lang.is_en() {
            if let Some(en) = self.data.i18n_en.item_name(item_id) {
                return en.to_string();
            }
        }
        self.data
            .items
            .get(&item_id)
            .map(|it| self.world.t(&it.name, &it.name_hant).to_string())
            .unwrap_or_default()
    }

    pub fn item_display_desc(&self, item_id: u16) -> String {
        if self.world.lang.is_en() {
            if let Some(en) = self.data.i18n_en.item_desc(item_id) {
                return en.to_string();
            }
        }
        self.data
            .items
            .get(&item_id)
            .map(|it| self.world.t(&it.desc, &it.desc_hant).to_string())
            .unwrap_or_default()
    }

    pub fn magic_display_name(&self, magic_id: u16) -> String {
        if self.world.lang.is_en() {
            if let Some(en) = self.data.i18n_en.magic_name(magic_id) {
                return en.to_string();
            }
        }
        self.data
            .magics
            .get(&magic_id)
            .map(|m| self.world.t(&m.name, &m.name_hant).to_string())
            .unwrap_or_default()
    }

    pub fn magic_display_desc(&self, magic_id: u16) -> String {
        if self.world.lang.is_en() {
            if let Some(en) = self.data.i18n_en.magic_desc(magic_id) {
                return en.replace('\r', "").replace('\n', " ");
            }
        }
        self.data
            .magics
            .get(&magic_id)
            .map(|m| {
                self.world
                    .t(&m.desc, &m.desc_hant)
                    .replace('\r', "")
                    .replace('\n', "")
            })
            .unwrap_or_default()
    }

    pub fn enemy_display_name(&self, enemy_id: u16, hans: &str, hant: &str) -> String {
        if self.world.lang.is_en() {
            if let Some(en) = self.data.i18n_en.enemy_name(enemy_id) {
                return en.to_string();
            }
        }
        self.world.t(hans, hant).to_string()
    }

    /// Equip `item_id` from the inventory onto `role` (legacy `equipItemOnRole`).
    pub fn equip_from_menu(&mut self, role: usize, item_id: u16) -> bool {
        self.recorder
            .push(self.tick_count, super::ReplayEvent::EquipItem { role, item_id });
        let msg = |g: &Game, hans: &str, hant: &str, en: &str| g.world.t3(hans, hant, en).to_string();
        let ok = matches!((self.world.roles.get(role), self.data.items.get(&item_id)), (Some(_), Some(it)) if it.equipable);
        let result: Result<String, String> = if !ok {
            Err(msg(self, "无法装备该物品", "無法裝備該物品", "Cannot equip this item"))
        } else if !self.can_role_equip(role, item_id) {
            Err(msg(self, "这项物品此人无法装备", "這項物品此人無法裝備", "This character cannot equip it"))
        } else if self.world.inventory.get(&item_id).copied().unwrap_or(0) <= 0 {
            Err(msg(self, "行囊中已无此装备", "行囊中已無此裝備", "Item not in inventory"))
        } else {
            let slot = self.item_slot(item_id).unwrap_or(5);
            let old = self.world.roles[role].equipment[slot];
            let prev_qty = self.world.inventory.get(&item_id).copied().unwrap_or(0);
            let old_qty = if old > 0 {
                self.world.inventory.get(&old).copied().unwrap_or(0)
            } else {
                0
            };
            self.world.remove_item(item_id, 1);
            if old > 0 {
                self.world.add_item(old, 1);
                // Authentic SDLPAL `script.c:785-797`: replace in place when swapping 1-for-1
                // and the previously equipped item wasn't already in inventory.
                if prev_qty == 1 && old_qty == 0 {
                    if let Some(pos) = self.world.inventory_order.iter().position(|&id| id == item_id) {
                        self.world.inventory_order[pos] = old;
                    }
                }
            }
            self.world.roles[role].equipment[slot] = item_id;
            self.recompute_equip_effects(role);
            let rname = self.role_display_name(role);
            let iname = self.item_display_name(item_id);
            if self.world.lang.is_en() {
                Ok(format!("{rname} equipped {iname}"))
            } else {
                Ok(if self.world.lang.is_en() {
                    format!("{rname} equipped [{iname}]")
                } else {
                    format!("{} {}「{}」", rname, self.world.t("已装备", "已裝備"), iname)
                })
            }
        };
        let (ok, text) = match result {
            Ok(t) => (true, t),
            Err(t) => (false, t),
        };
        self.emit(HostCmd::Toast(text));
        ok
    }

    /// Recompute equipment-granted stat bonuses, passive effects (`role_set_attr_equip` resistances),
    /// `role_set_attr` overrides (`coop_magic`, `attack_all`, `equip_battle_sprite`), permanent
    /// `STATUS_DUAL_ATTACK`, and level-99 beneficial ornament poisons (寿葫芦) from the currently
    /// equipped items' `script_equip` blocks without clobbering `base_stats` or script-assigned
    /// `base_coop_magic` (#214, #253, #264).
    pub(crate) fn recompute_equip_effects(&mut self, role: usize) {
        let Some(equip_ids) = self.world.roles.get(role).map(|r| r.equipment) else {
            return;
        };
        let mut effects = std::collections::BTreeMap::new();
        let mut stat_bonuses = [0i32; 5];
        let mut coop_override = None;
        let mut attack_all = false;
        let mut equip_battle_sprite = None;
        let mut equip_dual_attack: Option<i32> = None;
        let mut equip_poisons: Vec<u16> = Vec::new();

        for &item_id in &equip_ids {
            if item_id == 0 {
                continue;
            }
            let b = self.item_stat_bonuses(item_id);
            for k in 0..5 {
                stat_bonuses[k] += b[k];
            }
            let Some(script_name) = self
                .data
                .items
                .get(&item_id)
                .map(|it| it.script_equip.clone())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let lbl = self.prog.intern(&script_name);
            let Some(blk) = self.prog.block(lbl) else {
                continue;
            };
            for ins in blk {
                match crate::script::opcode_name(ins.op) {
                    "role_set_attr_equip" => {
                        effects.insert((ins.a[0], ins.a[1]), ins.s16(2));
                    }
                    "role_set_attr" if ins.a[0] == 65 && ins.a[1] > 0 => {
                        coop_override = Some(ins.a[1] as u16);
                    }
                    "role_set_attr" if ins.a[0] == 4 => {
                        if ins.a[1] != 0 {
                            attack_all = true;
                        }
                    }
                    "role_set_attr" if ins.a[0] == 1 && ins.a[1] > 0 => {
                        equip_battle_sprite = Some(ins.a[1] as u16);
                    }
                    "role_set_status" if ins.a[0] == 8 => {
                        let turns = ins.arg_nz(1, 32760);
                        equip_dual_attack = Some(equip_dual_attack.map_or(turns, |cur| cur.max(turns)));
                    }
                    "role_apply_poison" => {
                        let pid = ins.a[1] as u16;
                        if pid > 0 && !equip_poisons.contains(&pid) {
                            equip_poisons.push(pid);
                        }
                    }
                    "end" => break,
                    _ => {}
                }
            }
        }

        let mut stripped_poisons = Vec::new();
        if let Some(r) = self.world.roles.get_mut(role) {
            r.equip_effects = effects;
            r.equip_stat_bonuses = stat_bonuses;
            r.equip_coop_override = coop_override;
            r.attack_all = attack_all;
            r.equip_battle_sprite = equip_battle_sprite;
            // Permanent weapon DualAttack (`> 999`) is granted while equipped and cleared on weapon unequip.
            if let Some(turns) = equip_dual_attack {
                let cur = r.statuses.get(&8).copied().unwrap_or(0);
                if cur < turns {
                    r.statuses.insert(8, turns);
                }
            } else if r.statuses.get(&8).copied().unwrap_or(0) > 999 {
                r.statuses.remove(&8);
            }
            // Strip level-99 beneficial ornament poisons (寿葫芦 563/564) when no longer granted,
            // then apply any active ornament poisons.
            r.poisons.retain(|&pid| {
                let lv = self
                    .data
                    .poisons
                    .get(&pid)
                    .map(|p| p.poison_level)
                    .unwrap_or_else(|| if matches!(pid, 563 | 564) { 99 } else { 1 });
                if lv >= 99 && !equip_poisons.contains(&pid) {
                    stripped_poisons.push(pid);
                    false
                } else {
                    true
                }
            });
            for pid in equip_poisons {
                r.apply_poison(pid);
            }
            r.recompute_effective_stats();
        }
        for pid in stripped_poisons {
            self.world.hero_poison_pos.remove(&(role, pid));
        }
    }

    /// Derive `base_stats` from current effective `r.stats` minus equipped item bonuses
    /// (used at new game start, legacy JSON saves without `baseStats`, and DOS `.rpg` loads) (#253).
    pub(crate) fn sync_base_stats_from_effective(&mut self, role: usize) {
        let Some(equip_ids) = self.world.roles.get(role).map(|r| r.equipment) else {
            return;
        };
        let mut stat_bonuses = [0i32; 5];
        for &item_id in &equip_ids {
            if item_id > 0 {
                let b = self.item_stat_bonuses(item_id);
                for k in 0..5 {
                    stat_bonuses[k] += b[k];
                }
            }
        }
        if let Some(r) = self.world.roles.get_mut(role) {
            for k in 0..5 {
                r.base_stats[k] = r.stats[k] - stat_bonuses[k];
            }
            r.equip_stat_bonuses = stat_bonuses;
        }
    }

    pub(crate) fn recompute_all_equip_effects(&mut self) {
        let count = self.world.roles.len();
        for rid in 0..count {
            self.recompute_equip_effects(rid);
        }
    }

    /// Cast a field magic from the menu. When `target` is `None` the most injured living party
    /// member is chosen (legacy HUD `CastMagic` handler, #95).
    /// Records `ReplayEvent::CastFieldMagic` only after validation succeeds (#234).
    pub fn cast_field_magic(&mut self, caster: usize, magic_id: u16, target: Option<usize>) -> bool {
        let resolved_target = target.unwrap_or_else(|| {
            let mut injured: Vec<usize> = self
                .world
                .party_role_ids()
                .into_iter()
                .filter(|&r| self.world.roles.get(r).map(|x| x.hp > 0 && x.hp < x.max_hp).unwrap_or(false))
                .collect();
            injured.sort_by(|&a, &b| {
                let fa = self.world.roles[a].hp as f64 / self.world.roles[a].max_hp.max(1) as f64;
                let fb = self.world.roles[b].hp as f64 / self.world.roles[b].max_hp.max(1) as f64;
                fa.total_cmp(&fb)
            });
            injured.first().copied().unwrap_or(caster)
        });
        let res = self.cast_field_magic_inner(caster, magic_id, resolved_target);
        match res {
            Ok((sfx, text)) => {
                self.recorder.push(
                    self.tick_count,
                    super::ReplayEvent::CastFieldMagic {
                        caster,
                        magic_id,
                        target,
                    },
                );
                self.emit(HostCmd::PlaySfx(sfx));
                self.emit(HostCmd::Toast(text));
                true
            }
            Err(text) => {
                self.emit(HostCmd::Toast(text));
                false
            }
        }
    }

    fn cast_field_magic_inner(&mut self, caster: usize, magic_id: u16, target: usize) -> Result<(i32, String), String> {
        let t = |g: &Game, a: &str, b: &str, c: &str| g.world.t3(a, b, c).to_string();
        let (Some(c), Some(m)) = (self.world.roles.get(caster), self.data.magics.get(&magic_id).cloned()) else {
            return Err(t(self, "无法施展该仙术", "無法施展該仙術", "Cannot cast this spell"));
        };
        if c.hp <= 0 {
            return Err(t(self, "已昏厥，无法施展仙术", "已昏厥，無法施展仙術", "Fallen character cannot cast"));
        }
        if !c.magics.contains(&magic_id) {
            return Err(t(self, "尚未习得此仙术", "尚未習得此仙術", "Spell not learned"));
        }
        if !m.usable_outside_battle {
            return Err(t(self, "此仙术仅可在战斗中施展", "此仙術僅可在戰鬥中施展", "Battle-only spell"));
        }
        if c.mp < m.cost_mp {
            return Err(t(self, "真气不足", "真氣不足", "Not enough MP"));
        }
        let target = if self.world.roles.get(target).is_some() { target } else { caster };
        let targets: Vec<usize> = if m.target_all { self.world.party_role_ids() } else { vec![target] };
        let lbl = self.prog.label_id(&m.script_success).unwrap_or(0);
        let steps = self.prog.block(lbl).map(|b| b.to_vec()).unwrap_or_default();
        let is_revive = steps.iter().any(|s| s.op == 0x0022) || magic_id == 301 || magic_id == 302;
        if is_revive && !m.target_all && self.world.roles[target].hp > 0 {
            return Err(t(self, "目标并未昏厥，无需施展", "目標並未昏厥，無需施展", "Target is not fallen"));
        }
        // Authentic SDLPAL (`uigame.c:750,820`): only deduct `m.cost_mp` if the spell succeeds.
        let mut succeeded = false;
        if !steps.is_empty() {
            for s in &steps {
                match s.op {
                    0x001B => {
                        let all = s.a[0] != 0 || m.target_all;
                        let delta = if s.has & 2 != 0 {
                            s.s16(1)
                        } else if s.has & 1 != 0 {
                            s.s16(0)
                        } else {
                            75
                        };
                        let ids = if all { self.world.party_role_ids() } else { targets.clone() };
                        for id in ids {
                            if let Some(r) = self.world.roles.get_mut(id) {
                                // Authentic SDLPAL `PAL_IncreaseHPMP` (`global.c:1287-1327`):
                                // only alive roles; always clamp both HP and MP even when sMP == 0.
                                if r.hp <= 0 {
                                    continue;
                                }
                                let (prev_hp, prev_mp) = (r.hp, r.mp);
                                r.hp = (r.hp + delta).clamp(0, r.max_hp);
                                r.mp = r.mp.clamp(0, r.max_mp);
                                if r.hp != prev_hp || r.mp != prev_mp {
                                    succeeded = true;
                                }
                            }
                        }
                    }
                    0x001C => {
                        let all = s.a[0] != 0 || m.target_all;
                        let delta = if s.has & 2 != 0 { s.s16(1) } else { s.s16(0) };
                        let ids = if all { self.world.party_role_ids() } else { targets.clone() };
                        for id in ids {
                            if let Some(r) = self.world.roles.get_mut(id) {
                                // Authentic SDLPAL `PAL_IncreaseHPMP` (`global.c:1287-1327`):
                                // only alive roles; always clamp both HP and MP even when sHP == 0.
                                if r.hp <= 0 {
                                    continue;
                                }
                                let (prev_hp, prev_mp) = (r.hp, r.mp);
                                r.hp = r.hp.clamp(0, r.max_hp);
                                r.mp = (r.mp + delta).clamp(0, r.max_mp);
                                if r.hp != prev_hp || r.mp != prev_mp {
                                    succeeded = true;
                                }
                            }
                        }
                    }
                    0x001D => {
                        let all = s.a[0] != 0 || m.target_all;
                        let hp_d = if s.has & 2 != 0 { s.s16(1) } else { s.s16(0) };
                        let mp_d = if s.has & 4 != 0 && s.a[2] != 0 { s.s16(2) } else { hp_d };
                        let ids = if all { self.world.party_role_ids() } else { targets.clone() };
                        for id in ids {
                            if let Some(r) = self.world.roles.get_mut(id) {
                                if r.hp <= 0 {
                                    continue;
                                }
                                let (ph, pm) = (r.hp, r.mp);
                                r.hp = (r.hp + hp_d).max(0).min(r.max_hp);
                                r.mp = (r.mp + mp_d).max(0).min(r.max_mp);
                                if r.hp != ph || r.mp != pm {
                                    succeeded = true;
                                }
                            }
                        }
                    }
                    0x0022 => {
                        let tenths = s.arg_nz(1, 1).clamp(1, 10);
                        for &id in &targets {
                            if self.world.roles.get(id).map(|r| r.hp <= 0).unwrap_or(false) {
                                // SDLPAL `script.c:1069/1089`: integer truncation `max_hp * tenths / 10`.
                                let r = &mut self.world.roles[id];
                                r.hp = ((r.max_hp * tenths) / 10).max(1).min(r.max_hp.max(1));
                                r.clear_status(0xFFFF);
                                self.world.cure_role_poisons_by_level(&self.data, id, 3);
                                succeeded = true;
                            }
                        }
                    }
                    0x002B => {
                        let all = s.a[0] != 0 || m.target_all;
                        let pid = s.a[1] as u16;
                        let ids = if all { self.world.party_role_ids() } else { targets.clone() };
                        for id in ids {
                            if let Some(r) = self.world.roles.get_mut(id) {
                                let before = r.poisons.len();
                                r.cure_poison(pid);
                                if pid == 0xFFFF {
                                    self.world.hero_poison_pos.retain(|&(role, _), _| role != id);
                                } else {
                                    self.world.hero_poison_pos.remove(&(id, pid));
                                }
                                if r.poisons.len() < before {
                                    succeeded = true;
                                }
                            }
                        }
                    }
                    0x002C => {
                        let all = s.a[0] != 0 || m.target_all;
                        let max_lv = s.a[1];
                        let ids = if all { self.world.party_role_ids() } else { targets.clone() };
                        for id in ids {
                            let before = self.world.roles.get(id).map(|r| r.poisons.len()).unwrap_or(0);
                            self.world.cure_role_poisons_by_level(&self.data, id, max_lv);
                            let after = self.world.roles.get(id).map(|r| r.poisons.len()).unwrap_or(0);
                            if after < before {
                                succeeded = true;
                            }
                        }
                    }
                    0x002F => {
                        let sid = s.a[0] as u16;
                        for &id in &targets {
                            if let Some(r) = self.world.roles.get_mut(id) {
                                let before = r.statuses.len();
                                r.clear_status(sid);
                                if r.statuses.len() < before {
                                    succeeded = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        } else {
            // Legacy fallback: heal amount from "HP+N" in the description, else 75.
            let upper = m.desc.to_ascii_uppercase();
            let heal = upper
                .find("HP+")
                .map(|p| upper[p + 3..].chars().take_while(char::is_ascii_digit).collect::<String>())
                .and_then(|n| n.parse().ok())
                .unwrap_or(75);
            for &id in &targets {
                let was_dead = self.world.roles[id].hp <= 0;
                if heal > 0 && was_dead && !is_revive {
                    continue;
                }
                if is_revive && !was_dead {
                    continue;
                }
                let r = &mut self.world.roles[id];
                let prev = r.hp;
                let prev_mp = r.mp;
                r.hp = (r.hp + heal).min(r.max_hp);
                // Authentic SDLPAL `PAL_IncreaseHPMP` (`global.c:1314-1319`): always clamp MP to
                // `[0, max_mp]` even when `sMP == 0` (fixes 1000/999 -> 999 before cost deduction).
                r.mp = r.mp.clamp(0, r.max_mp);
                if r.hp != prev || r.mp != prev_mp {
                    if was_dead && is_revive {
                        r.clear_status(0xFFFF);
                        self.world.cure_role_poisons_by_level(&self.data, id, 3);
                    }
                    succeeded = true;
                }
            }
        }
        if !succeeded {
            return Err(t(self, "无需施展此仙术", "無需施展此仙術", "No effect"));
        }
        let r = &mut self.world.roles[caster];
        r.mp = (r.mp - m.cost_mp).max(0);
        let cn = self.role_display_name(caster);
        let tn = if m.target_all {
            t(self, "全队", "全隊", "Party")
        } else {
            self.role_display_name(target)
        };
        let mn = self.magic_display_name(magic_id);
        let text = if self.world.lang.is_en() {
            format!("{cn} cast {mn} -> {tn}")
        } else {
            if self.world.lang.is_en() {
                format!("{cn} casts [{mn}] → {tn}")
            } else {
                format!("{} {}「{}」→ {}", cn, self.world.t("施展", "施展"), mn, tn)
            }
        };
        Ok((if m.sfx_id != 0 { m.sfx_id as i32 } else { 138 }, text))
    }

    /// Shop purchase (SDLPAL `uigame.c:1683-1693`), charging exact canonical `it.price` (#268).
    pub fn buy_item(&mut self, item_id: u16, _price: u32) -> bool {
        let Some(it) = self.data.items.get(&item_id) else {
            return false;
        };
        let canonical = it.price.max(0) as u32;
        if self.world.cash >= canonical {
            self.recorder
                .push(self.tick_count, super::ReplayEvent::BuyItem { item_id, price: canonical });
            self.world.cash = self.world.cash.saturating_sub(canonical);
            self.world.add_item(item_id, 1);
            self.emit(HostCmd::Toast(self.world.t3("购买成功！", "購買成功！", "Purchased!").into()));
            true
        } else {
            self.emit(HostCmd::Toast(self.world.t3("金钱不足！", "金錢不足！", "Not enough money!").into()));
            false
        }
    }

    /// Pawnshop sale (SDLPAL `uigame.c:1787`), validating sellable flag and paying exact `it.price / 2` (#268).
    pub fn sell_item(&mut self, item_id: u16, _price: u32) -> bool {
        let Some(it) = self.data.items.get(&item_id) else {
            return false;
        };
        if !it.sellable || it.price <= 0 {
            return false;
        }
        let canonical = (it.price / 2) as u32;
        if self.world.remove_item(item_id, 1) {
            self.recorder
                .push(self.tick_count, super::ReplayEvent::SellItem { item_id, price: canonical });
            self.world.cash = self.world.cash.saturating_add(canonical);
            let msg = if self.world.lang.is_en() {
                format!("Sold for {canonical} Wen!")
            } else {
                if self.world.lang.is_en() {
                    format!("Sold for {canonical} Wen!")
                } else {
                    format!("{}{canonical}{}", self.world.t("售出获得 ", "售出獲得 "), self.world.t(" 文！", " 文！"))
                }
            };
            self.emit(HostCmd::Toast(msg));
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod batch_c2_menu_tests {
    use super::super::data::{GameData, ItemDef};
    use super::Game;

    fn test_game_with_items() -> Game {
        let mut data = GameData::default();
        // Item with price 0 (exact 0 Wen in SDLPAL, no fabricated 100/10 floor)
        data.items.insert(
            1,
            ItemDef { id: 1, price: 0, sellable: true, ..Default::default() },
        );
        // Item with price 5 (exact 5 Wen buy, 5/2 = 2 Wen sell)
        data.items.insert(
            2,
            ItemDef { id: 2, price: 5, sellable: true, ..Default::default() },
        );
        // Item with price 1 (1/2 = 0 Wen sell, no fabricated .max(1))
        data.items.insert(
            3,
            ItemDef { id: 3, price: 1, sellable: true, ..Default::default() },
        );
        // Equipable item with role-mask bits 6..11 == 0 -> forbidden for all roles
        data.items.insert(
            4,
            ItemDef { id: 4, equipable: true, flags: 0x0002, ..Default::default() },
        );
        // Equipable item with role 0 bit (bit 6) set
        data.items.insert(
            5,
            ItemDef { id: 5, equipable: true, flags: 0x0042, ..Default::default() },
        );
        Game::new(data)
    }

    #[test]
    fn buy_and_sell_use_exact_sdlpal_prices() {
        let mut g = test_game_with_items();
        g.world.cash = 10;
        assert!(g.buy_item(1, 999));
        assert_eq!(g.world.cash, 10, "price-0 item must cost 0 Wen");
        assert!(g.buy_item(2, 0));
        assert_eq!(g.world.cash, 5, "price-5 item must cost exact 5 Wen (no .max(10) floor)");

        g.world.add_item(3, 1);
        assert!(g.sell_item(3, 999));
        assert_eq!(g.world.cash, 5, "price-1 item must sell for 1/2 = 0 Wen (no .max(1) floor)");
        assert!(g.sell_item(2, 999));
        assert_eq!(g.world.cash, 7, "price-5 item must sell for 5/2 = 2 Wen");
    }

    #[test]
    fn can_role_equip_forbids_zero_role_mask() {
        let g = test_game_with_items();
        for role in 0..6 {
            assert!(!g.can_role_equip(role, 4), "zero role mask must forbid role {role}");
        }
        assert!(g.can_role_equip(0, 5));
        assert!(!g.can_role_equip(1, 5));
    }
}
