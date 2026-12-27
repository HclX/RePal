//! Hero combat actions: attack, defend, items, cooperative skills, and magic casting.

use super::*;

impl Game {
    /// SDLPAL `PAL_BattlePlayerValidateAction` (`fight.c:3305-3446`):
    /// validates a queued hero command right before execution and applies authentic fallbacks:
    /// - Silenced / out-of-MP offensive magic -> Attack; defensive/healing magic -> Defend
    /// - Out-of-stock throwable item -> Attack; out-of-stock usable item -> Defend
    /// - Invalid/unhealthy Coop -> Attack
    /// For summon spells (`magic_type == 9`), SDLPAL `fight.c:3098-3106` treats `wEffect`
    /// (`m.fire_effect_id`) as a `magic_data_idx` pointing to the sub-effect magic (e.g.
    /// 劍神 `89` -> `御剑伏魔1` -> `fire_052`).
    fn resolve_fire_effect_id(&self, m: &crate::game::data::MagicDef) -> i32 {
        if m.magic_type == 9 && m.fire_effect_id >= 0 {
            if let Some(sub) = self
                .data
                .magics
                .values()
                .find(|s| s.magic_data_idx == m.fire_effect_id && s.obj_id != m.obj_id)
            {
                return sub.fire_effect_id;
            }
        }
        m.fire_effect_id
    }

    pub(super) fn validate_hero_cmd(&self, h: usize, role: usize, cmd: BattleCmd) -> BattleCmd {
        match cmd {
            BattleCmd::Magic { magic, target } => {
                let Some(m) = self.data.magics.get(&magic) else {
                    return BattleCmd::Defend;
                };
                let Some(r) = self.world.roles.get(role) else {
                    return BattleCmd::Defend;
                };
                let silenced = r.statuses.get(&STATUS_SILENCE).copied().unwrap_or(0) > 0;
                if silenced || r.mp < m.cost_mp {
                    if m.target_enemy {
                        BattleCmd::Attack { target }
                    } else {
                        BattleCmd::Defend
                    }
                } else {
                    cmd
                }
            }
            BattleCmd::Item { item } => {
                let Some(it) = self.data.items.get(&item) else {
                    return BattleCmd::Defend;
                };
                let is_throw = it.throwable && !it.usable;
                let in_stock = if it.consumable || is_throw {
                    self.world.inventory.get(&item).copied().unwrap_or(0) > 0
                } else {
                    self.world.item_count(item) > 0
                };
                if !in_stock {
                    if is_throw {
                        BattleCmd::Attack { target: 0 }
                    } else {
                        BattleCmd::Defend
                    }
                } else {
                    cmd
                }
            }
            BattleCmd::ItemTarget { item, target } => {
                let Some(it) = self.data.items.get(&item) else {
                    return BattleCmd::Defend;
                };
                let (force_throw, real_target) = decode_throw_target(target);
                let is_throw = it.throwable && (force_throw || !it.usable);
                let in_stock = if it.consumable || is_throw {
                    self.world.inventory.get(&item).copied().unwrap_or(0) > 0
                } else {
                    self.world.item_count(item) > 0
                };
                if !in_stock {
                    if is_throw {
                        BattleCmd::Attack { target: real_target }
                    } else {
                        BattleCmd::Defend
                    }
                } else {
                    cmd
                }
            }
            BattleCmd::Coop { target } => {
                let coop_id = self.world.roles.get(role).map(|r| r.coop_magic).unwrap_or(0);
                let contributors = self.battle_coop_contributors();
                if contributors.len() < 2
                    || !contributors.contains(&h)
                    || coop_id == 0
                    || !self.data.magics.contains_key(&coop_id)
                {
                    BattleCmd::Attack { target }
                } else {
                    cmd
                }
            }
            _ => cmd,
        }
    }

    /// Execute one stage of a hero action; returns the next stage or `None` when finished.
    pub(super) fn battle_hero_action(&mut self, h: usize, cmd: BattleCmd, stage: u8) -> Option<u8> {
        let role = self.battle.as_ref().unwrap().heroes[h].role;
        let (hx, hy) = {
            let hero = &self.battle.as_ref().unwrap().heroes[h];
            (hero.x, hero.y)
        };
        match cmd {
            BattleCmd::Defend => {
                let b = self.battle.as_mut().unwrap();
                b.heroes[h].defending = true;
                b.heroes[h].pose = HeroPose::Defend;
                // SDLPAL `fight.c:4116`: Defend increments Defense hidden EXP count by 2.
                b.add_hidden_exp_count(role, 4, 2);
                let t = self.world.t3("防御", "防禦", "Defend").to_string();
                self.battle.as_mut().unwrap().float(hx, hy - 28, t, CYAN);
                self.sleep_ms(250);
                None
            }
            BattleCmd::Attack { target } if stage == 0 => {
                {
                    let b = self.battle.as_mut().unwrap();
                    let t_idx = if b.enemies.get(target).map(|e| e.hp > 0).unwrap_or(false) {
                        Some(target)
                    } else {
                        b.first_alive_enemy()
                    };
                    let lunge = if let Some(ti) = t_idx {
                        let (ex, ey) = (b.enemies[ti].x, b.enemies[ti].y);
                        ((ex - hx + 30).clamp(-140, -24), (ey - hy + 14).clamp(-76, -14))
                    } else {
                        (-24, -14)
                    };
                    b.heroes[h].lunge = lunge;
                    b.heroes[h].pose = HeroPose::AttackLunge;
                    b.heroes[h].pose_ticks = 9;
                }
                let sfx = self.world.roles[role].sfx.weapon;
                self.emit(HostCmd::PlaySfx(if sfx != 0 { sfx as i32 } else { 9 }));
                self.sleep_ms(160);
                Some(1)
            }
            BattleCmd::Attack { target } => {
                let confused = self.world.roles[role].statuses.get(&STATUS_CONFUSED).copied().unwrap_or(0) > 0;
                let bravery = self.world.roles[role].statuses.get(&STATUS_BRAVERY).copied().unwrap_or(0) > 0;
                let dual = self.world.roles[role].statuses.get(&STATUS_DUAL_ATTACK).copied().unwrap_or(0) > 0;
                let atk = self.world.roles[role].stats[0];

                if confused {
                    // SDLPAL (`fight.c:3760-3840`): Confused hero attacks a random OTHER alive party member.
                    {
                        let b = self.battle.as_mut().unwrap();
                        b.heroes[h].lunge = (0, 0);
                        b.heroes[h].pose = HeroPose::AttackSlash;
                        b.heroes[h].pose_ticks = 6;
                    }
                    let hero_roles: Vec<usize> = self.battle.as_ref().unwrap().heroes.iter().map(|hh| hh.role).collect();
                    let allies: Vec<usize> = (0..hero_roles.len())
                        .filter(|&i| i != h && self.role_alive(hero_roles[i]))
                        .collect();
                    if !allies.is_empty() {
                        let pick = allies[self.world.rng.below(allies.len() as u32) as usize];
                        let (t_role, tx, ty, defending) = {
                            let hh = &self.battle.as_ref().unwrap().heroes[pick];
                            (hh.role, hh.x, hh.y, hh.defending)
                        };
                        let protect = self.world.roles[t_role].statuses.get(&STATUS_PROTECT).copied().unwrap_or(0) > 0;
                        let def = self.world.roles[t_role].stats[2];
                        let dmg = sdlpal_hero_attack_mate(atk, def, defending, protect);
                        let rr = &mut self.world.roles[t_role];
                        rr.hp = (rr.hp - dmg).max(0);
                        let b = self.battle.as_mut().unwrap();
                        b.heroes[pick].flash = 6;
                        b.heroes[pick].pose = HeroPose::Hurt;
                        b.heroes[pick].pose_ticks = 10;
                        b.float(tx, (ty - 75).max(10), format!("{dmg}"), BLUE);
                    }
                    // Authentic SDLPAL `fight.c:3791-3852`: 21 frames * 40ms = 840ms total (stage 0 waited 160ms).
                    self.sleep_ms(680);
                    return None;
                }

                let attack_all = self.world.roles[role].attack_all;
                let hits = calc_hero_attack_hits(dual);
                let mut death_sfx = 0;
                if attack_all {
                    // Authentic SDLPAL `PAL_PlayerCanAttackAll` (`fight.c:3676-3749`):
                    // Hit alive enemies in slot order `[2, 1, 0, 4, 3]` with `division = 1, 2, 4, 8, 16`,
                    // single shared crit roll (`1/6` or Bravery `*= 3`, no Li Xiaoyao 2x bonus), compatible with DualAttack.
                    for hit_i in 0..hits {
                        {
                            let b = self.battle.as_mut().unwrap();
                            b.heroes[h].lunge = (0, 0);
                            b.heroes[h].pose = HeroPose::AttackSlash;
                            b.heroes[h].pose_ticks = 7;
                        }
                        let is_crit = self.world.rng.random_long(0, 5) == 0 || bravery;
                        let mut division = 1i32;
                        for t in ATTACK_ALL_ORDER {
                            let enemy_stats = {
                                let b = self.battle.as_ref().unwrap();
                                b.enemies
                                    .get(t)
                                    .filter(|e| e.hp > 0)
                                    .map(|e| (e.defense, e.resist_phys))
                            };
                            let Some((e_def, e_res_phys)) = enemy_stats else {
                                continue;
                            };
                            let dmg = sdlpal_hero_attack_all_hit(
                                atk,
                                e_def,
                                e_res_phys,
                                is_crit,
                                division,
                            );
                            let b = self.battle.as_mut().unwrap();
                            b.current_target_enemy = t;
                            let e = &mut b.enemies[t];
                            let was_alive = e.hp > 0;
                            e.hp = (e.hp - dmg).max(0);
                            e.flash = 6;
                            e.pose = EnemyPose::Hurt;
                            e.pose_ticks = 8;
                            if was_alive && e.hp == 0 && e.sfx_death > 0 {
                                death_sfx = e.sfx_death;
                            }
                            if is_crit {
                                b.shake_ticks = 6;
                                b.shake_level = 2;
                            }
                            let (ex, ey) = (e.x, e.y);
                            let color = if is_crit { GOLD } else { BLUE };
                            b.cur_actor = format!("hero#{h}");
                            b.cur_action = "attack".to_string();
                            b.cur_skill.clear();
                            b.float(ex, ey - 30 - hit_i * 12, format!("{dmg}"), color);
                            division *= 2;
                        }
                    }
                } else {
                    // Authentic SDLPAL `fight.c:3611, 3628-3674`: validate/lock `sTarget` ONCE
                    // before the DualAttack 2-hit loop so hit 2 never retargets another enemy.
                    let idx = {
                        let b = self.battle.as_mut().unwrap();
                        b.heroes[h].lunge = (0, 0);
                        b.heroes[h].pose = HeroPose::AttackSlash;
                        b.heroes[h].pose_ticks = 7;
                        if b.enemies.get(target).map(|e| e.hp > 0).unwrap_or(false) {
                            Some(target)
                        } else {
                            b.first_alive_enemy()
                        }
                    };
                    if let Some(t) = idx {
                        for hit_i in 0..hits {
                            let (e_def, e_res_phys) = {
                                let e = &self.battle.as_ref().unwrap().enemies[t];
                                (e.defense, e.resist_phys)
                            };
                            let (dmg, is_crit) = sdlpal_hero_physical_hit(
                                atk,
                                e_def,
                                e_res_phys,
                                role,
                                bravery,
                                &mut self.world.rng,
                            );
                            let b = self.battle.as_mut().unwrap();
                            b.current_target_enemy = t;
                            let e = &mut b.enemies[t];
                            let was_alive = e.hp > 0;
                            e.hp = (e.hp - dmg).max(0);
                            e.flash = 6;
                            e.pose = EnemyPose::Hurt;
                            e.pose_ticks = 8;
                            if was_alive && e.hp == 0 && e.sfx_death > 0 {
                                death_sfx = e.sfx_death;
                            }
                            if is_crit {
                                b.shake_ticks = 6;
                                b.shake_level = 2;
                            }
                            let (ex, ey) = (e.x, e.y);
                            let color = if is_crit { GOLD } else { BLUE };
                            b.cur_actor = format!("hero#{h}");
                            b.cur_action = "attack".to_string();
                            b.cur_skill.clear();
                            b.float(ex, ey - 30 - hit_i * 12, format!("{dmg}"), color);
                        }
                    }
                }
                // SDLPAL `fight.c:3756-3757`: Attack +1, Health +RandomLong(2, 3).
                let health_inc = self.world.rng.random_long(2, 3) as u32;
                if let Some(b) = self.battle.as_mut() {
                    b.add_hidden_exp_count(role, 2, 1);
                    b.add_hidden_exp_count(role, 0, health_inc);
                }
                if death_sfx > 0 {
                    self.emit(HostCmd::PlaySfx(death_sfx));
                }
                // Authentic SDLPAL `fight.c:3668-3754, 2097-2260` (`BATTLE_FRAME_TIME = 40ms`):
                // stage 0 already waited `PAL_BattleDelay(4)` = 160ms; each hit takes
                // `PAL_BattleShowPlayerAttackAnim` = 360ms (+ `PAL_BattleDelay(4)` = 160ms for attack-all),
                // plus `PAL_BattleDelay(3)` = 120ms after the loop.
                let per_hit_ms = if attack_all { 520 } else { 360 };
                self.sleep_ms(hits as u32 * per_hit_ms + 120);
                None
            }
            BattleCmd::Magic { magic, target } => self.battle_magic(h, role, magic, target, stage),
            BattleCmd::Coop { target } => self.battle_coop(h, role, target, stage),
            BattleCmd::Item { item } => self.battle_use_item(h, role, item, None, stage),
            BattleCmd::ItemTarget { item, target } => self.battle_use_item(h, role, item, Some(target), stage),
            BattleCmd::Flee | BattleCmd::Auto => None,
        }
    }

    /// Execute an item (consumable heal/revive on chosen ally, or throwable weapon on chosen enemy).
    ///
    /// Authentic SDLPAL 2-stage timing (`BATTLE_FRAME_TIME = 40ms`):
    /// - `kBattleActionUseItem` (`fight.c:2292-2338, 4378-4407`):
    ///   - stage 0: `PAL_BattleDelay(4)` + lunge `(-15, -7)` + sfx 28 + color shift `0..6..0` (`13` frames) = `680ms`
    ///   - stage 1: run script, consume if `consumable`, post delay `PAL_BattleDelay(8)` = `320ms`
    /// - `kBattleActionThrowItem` (`fight.c:4332-4376`):
    ///   - stage 0: lunge `4` frames + show item `2` + pose 5 `8` + pose 6 `2` = `640ms`
    ///   - stage 1: run script, always consume 1, post delay `4 + 4 = 8` frames = `320ms`
    fn battle_use_item(
        &mut self,
        h: usize,
        role: usize,
        item: u16,
        target: Option<usize>,
        stage: u8,
    ) -> Option<u8> {
        let it = self.data.items.get(&item).cloned()?;
        // Reject non-usable / non-throwable items (e.g. weapons/armor) in battle.
        if !it.usable && !it.throwable {
            return None;
        }
        let (force_throw, target) = match target {
            Some(t) => {
                let (ft, rt) = decode_throw_target(t);
                (ft, Some(rt))
            }
            None => (false, None),
        };
        let is_throw = it.throwable && (force_throw || !it.usable);
        let target_hero_idx = if !is_throw {
            target.filter(|&ti| ti < self.battle.as_ref().unwrap().heroes.len()).unwrap_or(h)
        } else {
            h
        };
        if stage == 0 {
            if self.world.item_count(item) <= 0 {
                return None;
            }
            let item_name = self.item_display_name(item);
            let actor_name = self.role_display_name(role);
            let (sfx, windup_ms, windup_ticks) = if is_throw {
                (10, 640u32, 32u16)
            } else {
                (28, 680u32, 34u16)
            };
            self.emit(HostCmd::PlaySfx(sfx));
            if let Some(b) = self.battle.as_mut() {
                b.set_banner(format!("hero#{h}:{actor_name}"), "item", item_name, windup_ticks);
                if is_throw {
                    b.heroes[h].lunge = (-10, -5);
                    b.heroes[h].pose = HeroPose::AttackSlash;
                    b.heroes[h].pose_ticks = windup_ticks;
                } else {
                    b.heroes[h].lunge = (-15, -7);
                    b.heroes[h].pose = HeroPose::CastRelease;
                    b.heroes[h].pose_ticks = windup_ticks;
                    if it.target_all {
                        for hh in &mut b.heroes {
                            hh.color_shift_ticks = 26;
                        }
                    } else if let Some(th) = b.heroes.get_mut(target_hero_idx) {
                        th.color_shift_ticks = 26;
                    }
                }
            }
            self.sleep_ms(windup_ms);
            return Some(1);
        }

        if let Some(b) = self.battle.as_mut() {
            b.heroes[h].lunge = (0, 0);
        }
        if self.world.item_count(item) <= 0 {
            return None;
        }
        // Authentic SDLPAL (`fight.c:4367,4397-4400`): throwing ALWAYS consumes 1 from inventory
        // regardless of `it.consumable`; using only consumes when `it.consumable` is true
        // (protecting reusable key items like 紫金葫芦 #270).
        if (is_throw || it.consumable) && !self.world.remove_item(item, 1) {
            return None;
        }
        let hx = self.battle.as_ref().map(|b| b.heroes[h].x).unwrap_or(0);
        let hy = self.battle.as_ref().map(|b| b.heroes[h].y).unwrap_or(0);
        let use_lbl = if !it.script_use.is_empty() {
            self.prog.intern(&it.script_use)
        } else {
            NO_LABEL
        };
        let throw_lbl = if !it.script_throw.is_empty() {
            self.prog.intern(&it.script_throw)
        } else {
            NO_LABEL
        };
        let script_lbl = if is_throw && throw_lbl != NO_LABEL {
            throw_lbl
        } else if use_lbl != NO_LABEL {
            use_lbl
        } else {
            throw_lbl
        };

        let target_role = self
            .battle
            .as_ref()
            .and_then(|b| b.heroes.get(target_hero_idx))
            .map(|hh| hh.role)
            .unwrap_or(role);

        if script_lbl != NO_LABEL {
            self.vmc.using_item = true;
            self.vmc.current_target_role = target_role;
            self.vmc.target_item_all = it.target_all;
            if let Some(b) = self.battle.as_mut() {
                let enemy_t = if is_throw {
                    target
                        .filter(|&ti| b.enemies.get(ti).map(|e| e.hp > 0).unwrap_or(false))
                        .or_else(|| b.first_alive_enemy())
                        .unwrap_or(0)
                } else {
                    b.first_alive_enemy().unwrap_or(0)
                };
                b.current_target_enemy = enemy_t;
            }
            self.sleep_ms(320);
            self.request_script(script_lbl);
            return None;
        }

        if is_throw {
            let mut death_sfx = 0;
            {
                let b = self.battle.as_mut().unwrap();
                b.heroes[h].lunge = (0, 0);
                let targets: Vec<usize> = if it.target_all {
                    (0..b.enemies.len()).filter(|&i| b.enemies[i].hp > 0).collect()
                } else {
                    target
                        .filter(|&ti| b.enemies.get(ti).map(|e| e.hp > 0).unwrap_or(false))
                        .or_else(|| b.first_alive_enemy())
                        .into_iter()
                        .collect()
                };
                let dmg = ((it.price / 4).clamp(45, 350)).max(45);
                for ti in targets {
                    let e = &mut b.enemies[ti];
                    let was_alive = e.hp > 0;
                    e.hp = (e.hp - dmg).max(0);
                    e.flash = 6;
                    e.pose = EnemyPose::Hurt;
                    e.pose_ticks = 8;
                    if was_alive && e.hp == 0 && e.sfx_death > 0 {
                        death_sfx = e.sfx_death;
                    }
                    let (ex, ey) = (e.x, e.y);
                    b.float(ex, (ey - 115).max(10), format!("{dmg}"), BLUE);
                }
            }
            if death_sfx > 0 {
                self.emit(HostCmd::PlaySfx(death_sfx));
            }
            self.sleep_ms(280);
            return None;
        }

        let mp_item = ["鼠儿果", "还神丹", "灵山仙芝", "雪莲", "茶", "酒", "露"]
            .iter()
            .any(|k| it.name.contains(k))
            && !["止血", "金创", "行军"].iter().any(|k| it.name.contains(k));
        let (tx, ty) = self
            .battle
            .as_ref()
            .and_then(|b| b.heroes.get(target_hero_idx))
            .map(|hh| (hh.x, hh.y))
            .unwrap_or((hx, hy));
        let r = &mut self.world.roles[target_role];
        let (text, color) = if mp_item {
            r.mp = (r.mp + 80).min(r.max_mp);
            ("+80 MP".to_string(), BLUE)
        } else if r.hp > 0 {
            r.hp = (r.hp + 150).min(r.max_hp);
            ("+150 HP".to_string(), GREEN)
        } else {
            return None;
        };
        self.battle.as_mut().unwrap().float(tx, ty - 30, text, color);
        self.sleep_ms(300);
        None
    }

    /// Authentic SDLPAL Coop Magic (`kBattleActionCoopMagic`, `fight.c:3364-3379, 3954-4043`):
    /// requires healthy initiator & >=2 healthy allies, deducts `m.cost_mp` from each contributor's
    /// HP (clamped `>= 1`, 0 MP cost), and downgrades to normal attack before setting `this_turn_coop`.
    pub(super) fn battle_coop(&mut self, h: usize, role: usize, target: usize, stage: u8) -> Option<u8> {
        let coop_id = self.world.roles.get(role).map(|r| r.coop_magic).unwrap_or(0);
        let m = self.data.magics.get(&coop_id).cloned();
        if stage == 0 {
            let contributors = self.battle_coop_contributors();
            if contributors.len() < 2 || !contributors.contains(&h) || coop_id == 0 || m.is_none() {
                // Fallback to normal physical attack without setting `this_turn_coop = true`.
                return self.battle_hero_action(h, BattleCmd::Attack { target }, stage);
            }
            let b = self.battle.as_mut().unwrap();
            b.this_turn_coop = true;
            b.coop_contributors = contributors;
        }
        let Some(m) = m else {
            return None;
        };
        let contributors = self.battle.as_ref().unwrap().coop_contributors.clone();
        match stage {
            0 => {
                let spell_name = self.magic_display_name(coop_id);
                let actor_name = self.role_display_name(role);
                {
                    let label = if spell_name.is_empty() {
                        self.world.t3("合体技", "合體技", "Co-op").to_string()
                    } else {
                        spell_name
                    };
                    let b = self.battle.as_mut().unwrap();
                    b.set_banner(format!("hero#{h}:{actor_name}"), "coop", label, 40);
                    b.dim_bg = true;
                    for &hi in &contributors {
                        b.heroes[hi].lunge = (-14, -8);
                        b.heroes[hi].pose = HeroPose::CastPrep;
                        b.heroes[hi].pose_ticks = 18;
                    }
                }
                let sfx = if m.sfx_id != 0 {
                    m.sfx_id as i32
                } else if self.world.roles[role].sfx.magic != 0 {
                    self.world.roles[role].sfx.magic as i32
                } else {
                    19
                };
                self.emit(HostCmd::PlaySfx(sfx));
                // Authentic SDLPAL `fight.c:3875-3952` (`BATTLE_FRAME_TIME = 40ms`):
                // gather animation takes 6 + 3*(contributors-1) + 5 + 3 frames before the magic effect.
                if m.magic_type != 9 {
                    let gather_frames = 14 + 3 * contributors.len().saturating_sub(1);
                    self.sleep_ms((gather_frames * 40) as u32);
                }
                Some(if m.fire_effect_id >= 0 && m.fire_effect_id < 0xFFFF { 1 } else { 15 })
            }
            1..=14 | 16..=79 => {
                let step = if stage < 15 { stage } else { stage - 1 };
                let frame = (step - 1) as u16;
                let fire_id = self.resolve_fire_effect_id(&m);
                let n_fire: i32 = match fire_id {
                    10 => 10, // 弦月斬1
                    12 => 15, // 爆炸
                    18 => 12, // 天女散花
                    37 => 25, // 爆炸蠱
                    50 => 7,  // 合體氣功
                    _ => 14,
                };
                let et = m.total_frames as i16 as i32;
                let d = m.sfx_delay.max(0).min(n_fire - 1);
                let sh = m.shake.max(0);
                // Authentic SDLPAL `fight.c:2660-2663`: `l = (n - delay) * effect_times + n + shake`.
                let total_steps = if m.magic_type == 9 {
                    14
                } else {
                    ((n_fire - d) * et + n_fire + sh).clamp(1, 64) as u8
                };
                let b = self.battle.as_mut().unwrap();
                for &hi in &contributors {
                    b.heroes[hi].pose = if step >= 6 {
                        HeroPose::CastRelease
                    } else {
                        HeroPose::CastPrep
                    };
                    b.heroes[hi].pose_ticks = 14;
                }
                let t = b
                    .enemies
                    .get(target)
                    .filter(|e| e.hp > 0)
                    .map(|_| target)
                    .or_else(|| b.first_alive_enemy());
                let (x, y) = t.map(|i| (b.enemies[i].x, b.enemies[i].y)).unwrap_or((110, 95));
                let summon_sprite = (m.magic_type == 9 && m.summon_effect >= 0)
                    .then_some((m.summon_effect + 10) as u16);
                b.fire = Some(FireAnim {
                    fire_id: fire_id.max(0) as u16,
                    frame: (frame as i32 % n_fire.max(1)) as u16,
                    x,
                    y,
                    target_all: m.target_all,
                    target_enemy: true,
                    is_summon: m.magic_type == 9,
                    summon_sprite,
                    summon_x_offset: m.x_offset,
                    summon_y_offset: m.y_offset,
                });
                // Authentic SDLPAL `fight.c:2729-2730`: `(wSpeed + 5) * 10 ms` per frame for non-summon coop.
                let off_ms = if m.magic_type == 9 {
                    120
                } else {
                    ((m.speed.max(0) + 5) * 10).max(40) as u32
                };
                self.sleep_ms(off_ms);
                Some(if step >= total_steps {
                    15
                } else if step == 14 {
                    16
                } else {
                    stage + 1
                })
            }
            15 => {
                // SDLPAL `fight.c:3954-3968`: deduct `m.cost_mp` from HP (clamped >= 1) of each
                // healthy contributor (0 MP cost).
                let hp_cost = m.cost_mp.max(0);
                for &hi in &contributors {
                    let rid = self.battle.as_ref().unwrap().heroes[hi].role;
                    if let Some(r) = self.world.roles.get_mut(rid) {
                        r.hp = (r.hp - hp_cost).max(1);
                    }
                }
                // Combined party power: sum of (attack + magic_power) across healthy contributors
                let combined_power: i32 = contributors
                    .iter()
                    .filter_map(|&hi| {
                        let rid = self.battle.as_ref().unwrap().heroes[hi].role;
                        self.world.roles.get(rid).map(|r| r.stats[0] + r.stats[1])
                    })
                    .sum();
                let elem = if (1..=5).contains(&m.elemental) {
                    Some((m.elemental - 1) as usize)
                } else {
                    None
                };
                let base = if m.base_damage != 0 { m.base_damage } else { 90 };
                let mut death_sfx = 0;
                let (field_eff, targets): (i32, Vec<usize>) = {
                    let b = self.battle.as_mut().unwrap();
                    b.fire = None;
                    b.dim_bg = false;
                    b.shake_ticks = 12;
                    b.shake_level = 3;
                    for &hi in &contributors {
                        b.heroes[hi].lunge = (0, 0);
                        b.heroes[hi].pose = HeroPose::AttackSlash;
                        b.heroes[hi].pose_ticks = 8;
                    }
                    let fe = elem.map(|e| b.field_elem[e]).unwrap_or(0);
                    let targets: Vec<usize> = if m.target_all {
                        (0..b.enemies.len()).filter(|&i| b.enemies[i].hp > 0).collect()
                    } else {
                        b.enemies
                            .get(target)
                            .filter(|e| e.hp > 0)
                            .map(|_| target)
                            .or_else(|| b.first_alive_enemy())
                            .into_iter()
                            .collect()
                    };
                    if let Some(&first) = targets.first() {
                        b.current_target_enemy = first;
                    }
                    (fe, targets)
                };
                for i in targets {
                    let (e_def, resist, poison_res) = {
                        let e = &self.battle.as_ref().unwrap().enemies[i];
                        (e.defense, elem.map(|x| e.resist_elem[x]).unwrap_or(0), e.resist_poison)
                    };
                    let dmg = sdlpal_coop_magic_damage(
                        combined_power,
                        base,
                        m.elemental,
                        e_def,
                        resist,
                        poison_res,
                        field_eff,
                        &mut self.world.rng,
                    );
                    let b = self.battle.as_mut().unwrap();
                    let e = &mut b.enemies[i];
                    let was_alive = e.hp > 0;
                    e.hp = (e.hp - dmg).max(0);
                    e.flash = 8;
                    e.pose = EnemyPose::Hurt;
                    e.pose_ticks = 10;
                    if was_alive && e.hp == 0 && e.sfx_death > 0 {
                        death_sfx = e.sfx_death;
                    }
                    let (x, y) = (e.x, e.y);
                    b.float(x, (y - 115).max(10), format!("{dmg}"), BLUE);
                }
                if death_sfx > 0 {
                    self.emit(HostCmd::PlaySfx(death_sfx));
                }
                self.sleep_ms(320);
                None
            }
            _ => None,
        }
    }

    /// Whether the battle is waiting for the victory screen to be dismissed.
    fn battle_magic(&mut self, h: usize, role: usize, magic_id: u16, target: usize, stage: u8) -> Option<u8> {
        let m = self.data.magics.get(&magic_id).cloned()?;
        let use_l = self.prog.intern(&m.script_use);
        let succ_l = self.prog.intern(&m.script_success);
        match stage {
            0 => {
                let silenced = self.world.roles[role].statuses.get(&STATUS_SILENCE).copied().unwrap_or(0) > 0;
                if silenced || self.world.roles[role].mp < m.cost_mp {
                    return None;
                }
                if let Some(b) = self.battle.as_mut() {
                    b.active_hero = h;
                    b.heroes[h].pose = HeroPose::CastPrep;
                    b.heroes[h].pose_ticks = 32;
                }
                // Authentic SDLPAL `fight.c:2360-2445, 4184-4194`: `PAL_BattleShowPlayerPreMagicAnim`
                // plays (4+2+1 = 7 frames = 280 ms) for summon spells (`fSummon`, `magic_type == 9`)
                // and adds the 10-frame aura loop (9*40 = 360 ms -> 640 ms total; `i=0` hits 0 ms
                // because `dwTime` is captured at function entry) for non-summons.
                let pre_ms = if m.magic_type == 9 { 280 } else { 640 };
                self.sleep_ms(pre_ms);
                Some(18)
            }
            18 => {
                let silenced = self.world.roles[role].statuses.get(&STATUS_SILENCE).copied().unwrap_or(0) > 0;
                if silenced || self.world.roles[role].mp < m.cost_mp {
                    return None;
                }
                // Authentic SDLPAL (`fight.c:4187-4194`): deduct MP BEFORE running `script_use`
                // (skipped during scripted `fAutoBattle` from `0x008A`).
                let free_auto = self
                    .battle
                    .as_ref()
                    .is_some_and(|b| b.scripted_auto_battle);
                if !free_auto {
                    self.world.roles[role].mp = (self.world.roles[role].mp - m.cost_mp).max(0);
                }
                self.vmc.current_target_role = role;
                self.vmc.item_script_failed = false;
                if let Some(b) = self.battle.as_mut() {
                    b.active_hero = h;
                    b.base_magic_dmg_override = None;
                    if m.target_enemy {
                        let t = b
                            .enemies
                            .get(target)
                            .filter(|e| e.hp > 0)
                            .map(|_| target)
                            .or_else(|| b.first_alive_enemy())
                            .unwrap_or(0);
                        b.current_target_enemy = t;
                    }
                }
                // Run pre-cast `script_use` first (SDLPAL: item/cash checks, 酒神 MP-to-dmg, 乾坤一掷, 金蝉脱壳, #213).
                if use_l != NO_LABEL {
                    self.request_script(use_l);
                    return Some(16);
                }
                Some(16)
            }
            16 => {
                let b_active = self.battle.as_ref().map(|b| b.active).unwrap_or(false);
                if self.vmc.item_script_failed || !b_active {
                    self.vmc.item_script_failed = false;
                    if let Some(b) = self.battle.as_mut() {
                        b.base_magic_dmg_override = None;
                    }
                    return None;
                }
                let spell_name = self.magic_display_name(magic_id);
                let actor_name = self.role_display_name(role);
                {
                    let b = self.battle.as_mut().unwrap();
                    b.set_banner(format!("hero#{h}:{actor_name}"), "magic", spell_name, 38);
                    // Authentic SDLPAL `fight.c:3120-3146`: summon spells (`magic_type == 9`) keep the
                    // battlefield bright during the initial color-shift loop instead of instantly dimming it.
                    b.dim_bg = m.magic_type != 9;
                    b.heroes[h].pose = HeroPose::CastPrep;
                    b.heroes[h].pose_ticks = 14;
                }
                let sfx = if m.sfx_id != 0 {
                    m.sfx_id as i32
                } else if self.world.roles[role].sfx.magic != 0 {
                    self.world.roles[role].sfx.magic as i32
                } else {
                    19
                };
                self.emit(HostCmd::PlaySfx(sfx));
                if m.magic_type == 9 {
                    // Authentic SDLPAL `fight.c:3120-3128`: 10-frame player brighten (`400 ms`).
                    if let Some(b) = self.battle.as_mut() {
                        for hero in &mut b.heroes {
                            hero.color_shift_ticks = 20;
                        }
                    }
                    self.sleep_ms(400);
                    return Some(20);
                }
                Some(if m.fire_effect_id >= 0 && m.fire_effect_id < 0xFFFF {
                    1
                } else {
                    15
                })
            }
            1..=14 | 20..=98 => {
                let is_summon = m.magic_type == 9;
                if is_summon {
                    // Authentic SDLPAL `fight.c:3140-3186`: play summon god sprite (`f[summon_effect+10]`)
                    // through all `n_frames - 1` frames at `(wSpeed + 5) * 10 ms` per frame, then
                    // chain into `OffMagicAnim` (`sub_fire_id`).
                    // Stages 20.. keep non-summon stage numbers (1..=14, 15, 17) completely unchanged.
                    let s_step = stage.saturating_sub(19); // 1 = PAL_BattleFadeScene, 2.. = f_XXX frames
                    let summon_n_frames: u8 = match m.summon_effect {
                        0 => 4,  // 武神 f_010
                        1 => 13, // 天劍 f_011
                        2 => 2,  // 雪妖 f_012
                        3 => 6,  // 山神 f_013
                        4 => 2,  // 風神 f_014
                        5 => 5,  // 酒神 f_015
                        6 => 3,  // 雷神 f_016
                        7 => 5,  // 劍神 f_017
                        8 => 7,  // 火神 f_018
                        _ => 5,
                    };
                    let last_summon_step = summon_n_frames.max(2);
                    let sub_magic = self
                        .data
                        .magics
                        .values()
                        .find(|s| s.magic_data_idx == m.fire_effect_id && s.obj_id != m.obj_id);
                    let sub_speed = sub_magic.map(|s| s.speed).unwrap_or(m.speed);
                    let sub_total = sub_magic.map(|s| {
                        let fid = s.fire_effect_id;
                        let n: i32 = match fid {
                            12 => 15, // 煉獄真火
                            13 => 8,  // 斬魔刀
                            14 => 8,  // 心劍合一
                            15 => 16, // 風雪冰天
                            17 => 13, // 泰山壓頂
                            34 => 11, // 氣吞天下
                            44 => 16, // 風捲殘雲
                            46 => 10, // 狂雷
                            52 => 8,  // 御劍伏魔1
                            _ => 9,
                        };
                        let et = s.total_frames as i16 as i32;
                        let d = s.sfx_delay.max(0).min(n - 1);
                        let sh = s.shake.max(0);
                        ((n - d) * et + n + sh).clamp(1, 64) as u8
                    }).unwrap_or(9);
                    let fire_end_step = last_summon_step + sub_total;
                    let sub_fire_id = self.resolve_fire_effect_id(&m);
                    let summon_sprite = (m.summon_effect >= 0).then_some((m.summon_effect + 10) as u16);
                    let b = self.battle.as_mut().unwrap();
                    let t = b
                        .enemies
                        .get(target)
                        .filter(|e| e.hp > 0)
                        .map(|_| target)
                        .or_else(|| b.first_alive_enemy());
                    let (x, y) = t.map(|i| (b.enemies[i].x, b.enemies[i].y)).unwrap_or((110, 95));
                    if s_step <= last_summon_step {
                        // Authentic SDLPAL `fight.c:3145`: `g_Battle.sBackgroundColorShift = wEffectTimes`.
                        b.bg_color_shift = m.total_frames as i16 as i32;
                        b.heroes[h].pose = HeroPose::CastPrep;
                        b.heroes[h].pose_ticks = 14;
                        b.fire = Some(FireAnim {
                            fire_id: 0xFFFF,
                            frame: (s_step - 1) as u16,
                            x: 160,
                            y: 100,
                            target_all: m.target_all,
                            target_enemy: m.target_enemy,
                            is_summon: true,
                            summon_sprite,
                            summon_x_offset: m.x_offset,
                            summon_y_offset: m.y_offset,
                        });
                        let ms = if s_step == 1 {
                            // Authentic SDLPAL `fight.c:3152` -> `battle.c:636-641`:
                            // `PAL_BattleFadeScene()` (`12 * 6 * 16 = 1152 ms`).
                            1152
                        } else {
                            ((m.speed.max(0) + 5) * 10).max(40) as u32
                        };
                        self.sleep_ms(ms);
                        return Some(stage + 1);
                    }
                    b.heroes[h].pose = HeroPose::CastRelease;
                    b.heroes[h].pose_ticks = 14;
                    let fi = (s_step - last_summon_step - 1) as i32;
                    let (n_fire, d_fire) = match sub_fire_id {
                        12 => (15, 0),
                        13 => (8, 0),
                        14 => (8, 0),
                        15 => (16, 8),
                        17 => (13, 0),
                        34 => (11, 0),
                        44 => (16, 0),
                        46 => (10, 0),
                        52 => (8, 0),
                        _ => (9, 0),
                    };
                    let fire_frame = if fi < n_fire {
                        fi
                    } else {
                        ((fi - d_fire) % (n_fire - d_fire).max(1)) + d_fire
                    } as u16;
                    let blow_val = b.blow;
                    if blow_val != 0 {
                        let blow = if blow_val > 0 {
                            self.world.rng.random_long(0, blow_val)
                        } else {
                            self.world.rng.random_long(blow_val, 0)
                        };
                        for e in &mut b.enemies {
                            if e.hp > 0 {
                                e.x += blow;
                                e.y += blow / 2;
                            }
                        }
                    }
                    b.fire = Some(FireAnim {
                        fire_id: sub_fire_id.max(0) as u16,
                        frame: fire_frame,
                        x: if m.target_all { 160 } else { x },
                        y: if m.target_all { 100 } else { y },
                        target_all: m.target_all,
                        target_enemy: m.target_enemy,
                        is_summon: true,
                        summon_sprite,
                        summon_x_offset: m.x_offset,
                        summon_y_offset: m.y_offset,
                    });
                    let off_ms = ((sub_speed + 5) * 10).max(40) as u32;
                    self.sleep_ms(off_ms);
                    return Some(if s_step >= fire_end_step { 15 } else { stage + 1 });
                }
                let frame = (stage - 1) as u16;
                let fire_id = self.resolve_fire_effect_id(&m);
                let b = self.battle.as_mut().unwrap();
                let blow_val = b.blow;
                if blow_val != 0 {
                    let blow = if blow_val > 0 {
                        self.world.rng.random_long(0, blow_val)
                    } else {
                        self.world.rng.random_long(blow_val, 0)
                    };
                    for e in &mut b.enemies {
                        if e.hp > 0 {
                            e.x += blow;
                            e.y += blow / 2;
                        }
                    }
                }
                if stage >= 6 {
                    b.heroes[h].pose = HeroPose::CastRelease;
                    b.heroes[h].pose_ticks = 14;
                } else {
                    b.heroes[h].pose = HeroPose::CastPrep;
                    b.heroes[h].pose_ticks = 10;
                }
                let t = b.enemies.get(target).filter(|e| e.hp > 0).map(|_| target).or_else(|| b.first_alive_enemy());
                let (x, y) = if m.target_enemy {
                    t.map(|i| (b.enemies[i].x, b.enemies[i].y)).unwrap_or((110, 95))
                } else {
                    let hh = b.heroes.get(target).unwrap_or(&b.heroes[h]);
                    (hh.x, hh.y)
                };
                let summon_sprite = None;
                b.fire = Some(FireAnim {
                    fire_id: fire_id.max(0) as u16,
                    frame,
                    x,
                    y,
                    target_all: m.target_all,
                    target_enemy: m.target_enemy,
                    is_summon: false,
                    summon_sprite,
                    summon_x_offset: 0,
                    summon_y_offset: 0,
                });
                // Authentic SDLPAL `fight.c:2729-2730`: `(wSpeed + 5) * 10 ms` per frame.
                let off_ms = ((m.speed.max(0) + 5) * 10).max(40) as u32;
                self.sleep_ms(off_ms);
                Some(stage + 1)
            }
            15 => {
                let b = self.battle.as_mut().unwrap();
                if m.magic_type == 9 {
                    if let Some(f) = b.fire.as_mut() {
                        f.fire_id = 0xFFFF;
                    }
                } else {
                    b.fire = None;
                    b.bg_color_shift = 0;
                }
                b.dim_bg = false;
                if self.world.roles[role].hp <= 0 {
                    b.fire = None;
                    b.bg_color_shift = 0;
                    return None;
                }
                if !m.target_enemy {
                    // Authentic SDLPAL (`fight.c:4196-4244`): defensive/healing/revive spells
                    // execute exclusively via `script_use` / `script_success`. Only fall back when
                    // a synthetic spell has neither script attached.
                    let dmg_override = b.base_magic_dmg_override.take();
                    if use_l == NO_LABEL && succ_l == NO_LABEL && m.base_damage != 0 {
                        let heal = dmg_override.unwrap_or(m.base_damage).abs().max(1);
                        let b = self.battle.as_ref().unwrap();
                        let heroes: Vec<(usize, i32, i32)> = if m.target_all {
                            b.heroes.iter().map(|x| (x.role, x.x, x.y)).collect()
                        } else {
                            let hh = b.heroes.get(target).unwrap_or(&b.heroes[h]);
                            vec![(hh.role, hh.x, hh.y)]
                        };
                        for (r, x, y) in heroes {
                            let rr = &mut self.world.roles[r];
                            if rr.hp <= 0 {
                                continue;
                            }
                            rr.hp = (rr.hp + heal).min(rr.max_hp);
                            self.battle.as_mut().unwrap().float(x, y - 30, format!("+{heal}"), GREEN);
                        }
                    }
                    // SDLPAL `fight.c:4328-4329`: Magic +RandomLong(2, 3), MagicPower +1.
                    let magic_inc = self.world.rng.random_long(2, 3) as u32;
                    if let Some(b) = self.battle.as_mut() {
                        b.add_hidden_exp_count(role, 1, magic_inc);
                        b.add_hidden_exp_count(role, 3, 1);
                    }
                    // Ensure ally-targeted heal/buff scripts (e.g. 观音咒/气疗术/金刚咒) target the chosen ally (#157).
                    let target_role = self
                        .battle
                        .as_ref()
                        .and_then(|b| b.heroes.get(target))
                        .map(|x| x.role)
                        .unwrap_or(role);
                    self.vmc.current_target_role = target_role;
                    if m.magic_type == 8 {
                        if succ_l != NO_LABEL {
                            let pos = self
                                .world
                                .magic_script_pos
                                .get(&magic_id)
                                .copied()
                                .unwrap_or_else(|| ScriptPos::new(succ_l, 0));
                            self.request_script_pos(pos, super::super::vm::Caller::MagicSuccess(magic_id));
                        }
                        return Some(99);
                    }
                    self.sleep_ms(300);
                    if succ_l != NO_LABEL {
                        let pos = self
                            .world
                            .magic_script_pos
                            .get(&magic_id)
                            .copied()
                            .unwrap_or_else(|| ScriptPos::new(succ_l, 0));
                        self.request_script_pos(pos, super::super::vm::Caller::MagicSuccess(magic_id));
                    }
                    return None;
                }
                // Authentic SDLPAL (`fight.c:4264-4318`): for offensive magic, run `script_success`
                // BEFORE dealing `base_damage > 0` (Stage 17), with caster as `current_target_role`
                // (e.g. 酒神 `role_forget_magic`) and target enemy set in `current_target_enemy`.
                {
                    let b = self.battle.as_mut().unwrap();
                    let first_t = if m.target_all {
                        b.first_alive_enemy()
                    } else {
                        b.enemies
                            .get(target)
                            .filter(|e| e.hp > 0)
                            .map(|_| target)
                            .or_else(|| b.first_alive_enemy())
                    };
                    if let Some(first) = first_t {
                        b.current_target_enemy = first;
                    }
                }
                self.vmc.current_target_role = role;
                if succ_l != NO_LABEL {
                    let pos = self
                        .world
                        .magic_script_pos
                        .get(&magic_id)
                        .copied()
                        .unwrap_or_else(|| ScriptPos::new(succ_l, 0));
                    self.request_script_pos(pos, super::super::vm::Caller::MagicSuccess(magic_id));
                }
                Some(17)
            }
            17 => {
                // Offensive magic damage resolution after `script_success` (`fight.c:4276-4329`).
                if !self.battle.as_ref().map(|b| b.active).unwrap_or(false)
                    || self.world.roles[role].hp <= 0
                {
                    return None;
                }
                let elem = if (1..=5).contains(&m.elemental) {
                    Some((m.elemental - 1) as usize)
                } else {
                    None
                };
                let dmg_override = self.battle.as_mut().unwrap().base_magic_dmg_override.take();
                let base = dmg_override.unwrap_or(m.base_damage);
                let mag_pow = self.world.roles[role].stats[1];
                let mut death_sfx = 0;
                if base > 0 {
                    let (field_eff, targets): (i32, Vec<usize>) = {
                        let b = self.battle.as_mut().unwrap();
                        let fe = elem.map(|e| b.field_elem[e]).unwrap_or(0);
                        let targets: Vec<usize> = if m.target_all {
                            (0..b.enemies.len()).filter(|&i| b.enemies[i].hp > 0).collect()
                        } else {
                            b.enemies
                                .get(target)
                                .filter(|e| e.hp > 0)
                                .map(|_| target)
                                .or_else(|| b.first_alive_enemy())
                                .into_iter()
                                .collect()
                        };
                        if let Some(&first) = targets.first() {
                            b.current_target_enemy = first;
                        }
                        b.shake_ticks = if m.magic_type == 9 { 14 } else { 9 };
                        b.shake_level = if m.magic_type == 9 {
                            4
                        } else if m.target_all {
                            3
                        } else {
                            2
                        };
                        (fe, targets)
                    };
                    for i in targets {
                        let (e_def, resist, poison_res) = {
                            let e = &self.battle.as_ref().unwrap().enemies[i];
                            (e.defense, elem.map(|x| e.resist_elem[x]).unwrap_or(0), e.resist_poison)
                        };
                        let dmg = sdlpal_calc_magic_damage(
                            base,
                            mag_pow,
                            e_def,
                            m.elemental,
                            resist,
                            poison_res,
                            1,
                            field_eff,
                            &mut self.world.rng,
                        )
                        .max(1);
                        let b = self.battle.as_mut().unwrap();
                        let e = &mut b.enemies[i];
                        let was_alive = e.hp > 0;
                        e.hp = (e.hp - dmg).max(0);
                        e.flash = 6;
                        e.pose = EnemyPose::Hurt;
                        e.pose_ticks = 8;
                        if was_alive && e.hp == 0 && e.sfx_death > 0 {
                            death_sfx = e.sfx_death;
                        }
                        let (x, y) = (e.x, e.y);
                        b.float(x, (y - 115).max(10), format!("{dmg}"), BLUE);
                    }
                }
                if death_sfx > 0 {
                    self.emit(HostCmd::PlaySfx(death_sfx));
                }
                // SDLPAL `fight.c:4328-4329`: Magic +RandomLong(2, 3), MagicPower +1.
                let magic_inc = self.world.rng.random_long(2, 3) as u32;
                if let Some(b) = self.battle.as_mut() {
                    b.blow = 0;
                    b.add_hidden_exp_count(role, 1, magic_inc);
                    b.add_hidden_exp_count(role, 3, 1);
                }
                if m.magic_type == 9 {
                    // Authentic SDLPAL `fight.c:759,889-912,4321-4322` -> `battle.c:636-641`:
                    // `fFade` (`1152 ms`) only runs when an enemy was KO'ed; when all enemies
                    // survive, only wait `PostMagicAnim (160) + Delay(5) (200) + Delay(1) (40) = 400 ms`
                    // before clearing the summoned god and running its single `1152 ms` fade-out.
                    let enemy_ko = self
                        .battle
                        .as_ref()
                        .map(|b| b.enemies.iter().any(|e| e.hp <= 0 && !e.reward_collected))
                        .unwrap_or(false);
                    self.sleep_ms(if enemy_ko { 1192 } else { 400 });
                    return Some(101);
                }
                self.sleep_ms(300);
                None
            }
            101 => {
                let victory = if let Some(b) = self.battle.as_mut() {
                    b.fire = None;
                    b.bg_color_shift = 0;
                    b.all_enemies_dead()
                } else {
                    false
                };
                // On victory, `flow.rs` `ActQueue` immediately runs the final `1152 ms`
                // `PAL_BattleFadeScene()` before `Phase::Rewards`, so only sleep here when
                // enemies remain alive.
                if !victory {
                    self.sleep_ms(1152);
                }
                None
            }
            99 => {
                // Authentic SDLPAL `fight.c:4226-4232`: `kMagicTypeTrance` (e.g. 夢蛇) runs
                // 6× `PAL_BattleDelay(1, 0, TRUE)` (`240 ms`) brightening the caster after
                // `script_success`, followed by `PAL_BattleFadeScene()` (`1152 ms`, stage 100).
                if !self.battle.as_ref().map(|b| b.active).unwrap_or(false)
                    || self.vmc.item_script_failed
                {
                    self.vmc.item_script_failed = false;
                    return None;
                }
                if let Some(b) = self.battle.as_mut() {
                    if let Some(hero) = b.heroes.get_mut(h) {
                        hero.color_shift_ticks = 12;
                    }
                }
                self.sleep_ms(240);
                Some(100)
            }
            100 => {
                if let Some(b) = self.battle.as_mut() {
                    if let Some(hero) = b.heroes.get_mut(h) {
                        hero.color_shift_ticks = 0;
                    }
                }
                self.sleep_ms(1152);
                None
            }
            _ => None,
        }
    }
}
