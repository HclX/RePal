//! Battle state machine: tick loop, SDLPAL `PAL_CLASSIC` dexterity-sorted interleaved
//! `ActionQueue`, enemy AI, command acceptance, and round-end status/poison ticking (#255).

use super::*;

impl Game {
    /// Advance the battle by one tick. Returns `Some(outcome)` once the battle is over.
    pub(crate) fn battle_tick(&mut self) -> Option<BattleOutcome> {
        // Presentation timers.
        if let Some(b) = &mut self.battle {
            b.anim_tick = b.anim_tick.wrapping_add(1);
            b.float_texts.retain_mut(|t| {
                t.age += 1;
                t.age <= 34
            });
            if b.spell_banner_ticks > 0 {
                b.spell_banner_ticks -= 1;
                if b.spell_banner_ticks == 0 {
                    b.spell_banner = None;
                }
            }
            if b.shake_ticks > 0 {
                b.shake_ticks -= 1;
            }
            if b.enemy_fire_ticks > 0 {
                b.enemy_fire_ticks -= 1;
                if b.enemy_fire_ticks % 2 == 0 {
                    if let Some(f) = b.fire.as_mut() {
                        let n = fire_effect_frame_count(f.fire_id as i32).max(1) as u16;
                        f.frame = (f.frame.saturating_add(1)) % n;
                    }
                }
                if b.enemy_fire_ticks == 0 {
                    b.fire = None;
                    b.dim_bg = false;
                }
            }
            for e in &mut b.enemies {
                e.flash = (e.flash - 1).max(0);
                if e.pose_ticks > 0 {
                    e.pose_ticks -= 1;
                    if e.pose_ticks == 0 {
                        e.pose = EnemyPose::Idle;
                    }
                }
                if e.hp <= 0 && e.death_fade > 0 {
                    e.death_fade = e.death_fade.saturating_sub(18);
                }
            }
            let phase = b.phase;
            for (hidx, h) in b.heroes.iter_mut().enumerate() {
                h.flash = (h.flash - 1).max(0);
                h.color_shift_ticks = (h.color_shift_ticks - 1).max(0);
                if h.pose_ticks > 0 {
                    h.pose_ticks -= 1;
                    if h.pose_ticks == 0 {
                        h.pose = if h.defending { HeroPose::Defend } else { HeroPose::Idle };
                    }
                }
                // Live ATB readiness bar (purely visual, derived from current battle phase).
                let target_atb: u8 = match phase {
                    Phase::Command(cur) => {
                        if hidx <= cur { 100 } else { 80 }
                    }
                    Phase::ActQueue(qi, _) => {
                        let pos = b
                            .action_queue
                            .iter()
                            .position(|slot| matches!(slot.actor, ActionActor::Hero { idx, .. } if idx == hidx));
                        match pos {
                            Some(p) if p < qi => 12,
                            Some(p) if p == qi => 100,
                            _ => 88,
                        }
                    }
                    Phase::RoundStart | Phase::PreTurn(_) => 95,
                    _ => 100,
                };
                if h.atb_pct < target_atb {
                    h.atb_pct = (h.atb_pct + 4).min(target_atb);
                } else if h.atb_pct > target_atb {
                    h.atb_pct = h.atb_pct.saturating_sub(12).max(target_atb);
                }
            }
            if b.sleep > 0 {
                b.sleep -= 1;
                if b.sleep > 0 {
                    return None;
                }
            }
        }
        for _ in 0..64 {
            let Some(b) = self.battle.as_ref() else { return Some(BattleOutcome::Victory) };
            if b.script_request.is_some() || b.script_running || b.sleep > 0 || b.prompting.is_some() {
                return None;
            }
            if let Some(done) = self.battle_step() {
                return Some(done);
            }
        }
        None
    }

    pub(super) fn set_phase(&mut self, p: Phase) {
        self.battle.as_mut().unwrap().phase = p;
    }

    pub(super) fn sleep_ms(&mut self, ms: u32) {
        self.battle.as_mut().unwrap().sleep = ms_to_ticks(ms);
    }

    pub(super) fn request_script(&mut self, l: LabelId) -> bool {
        if l == NO_LABEL {
            return false;
        }
        self.request_script_pos(ScriptPos::new(l, 0), super::super::vm::Caller::None)
    }

    pub(super) fn request_script_pos(&mut self, pos: ScriptPos, caller: super::super::vm::Caller) -> bool {
        if pos.is_none() {
            return false;
        }
        self.battle.as_mut().unwrap().script_request = Some((pos, caller));
        true
    }

    fn hero_speed_kind(&self, cmd: BattleCmd) -> HeroSpeedKind {
        match cmd {
            BattleCmd::Coop { .. } => HeroSpeedKind::Coop,
            BattleCmd::Defend => HeroSpeedKind::Defend,
            BattleCmd::Flee => HeroSpeedKind::Flee,
            BattleCmd::Magic { magic, .. } => {
                let target_enemy = self
                    .data
                    .magics
                    .get(&magic)
                    .map(|m| m.target_enemy)
                    .unwrap_or(true);
                if !target_enemy {
                    HeroSpeedKind::DefensiveMagic
                } else {
                    HeroSpeedKind::Normal
                }
            }
            BattleCmd::Item { item } => {
                let is_throw = self
                    .data
                    .items
                    .get(&item)
                    .map(|it| it.throwable && !it.usable)
                    .unwrap_or(false);
                if is_throw {
                    HeroSpeedKind::Normal
                } else {
                    HeroSpeedKind::UseItem
                }
            }
            BattleCmd::ItemTarget { item, target } => {
                let (force_throw, _) = decode_throw_target(target);
                let is_throw = self
                    .data
                    .items
                    .get(&item)
                    .map(|it| it.throwable && (force_throw || !it.usable))
                    .unwrap_or(false);
                if is_throw {
                    HeroSpeedKind::Normal
                } else {
                    HeroSpeedKind::UseItem
                }
            }
            BattleCmd::Attack { .. } | BattleCmd::Auto => HeroSpeedKind::Normal,
        }
    }

    /// Build and sort the round's interleaved `PAL_CLASSIC` `ActionQueue` (`fight.c:1458-1590`).
    fn build_action_queue(&mut self) {
        let (enemy_info, hero_actions, hero_roles): (
            Vec<(usize, i32, i32, i32)>,
            Vec<(usize, BattleCmd)>,
            Vec<usize>,
        ) = {
            let b = self.battle.as_ref().unwrap();
            let ei = b
                .enemies
                .iter()
                .enumerate()
                .filter(|(_, e)| e.hp > 0)
                .map(|(i, e)| (i, e.level, e.raw_dexterity, e.dual_move))
                .collect();
            let hr = b.heroes.iter().map(|h| h.role).collect();
            (ei, b.actions.clone(), hr)
        };

        let mut queue: Vec<ActionSlot> = Vec::with_capacity(enemy_info.len() * 2 + hero_actions.len());

        // 1. Enemies (plus optional dual-move second slot, `fight.c:1463-1493`).
        for (i, level, raw_dex, dual_move) in enemy_info {
            let base_dex = sdlpal_enemy_dexterity(level, raw_dex);
            let dex1 = sdlpal_enemy_action_dexterity(base_dex, &mut self.world.rng);
            if dual_move > 0 {
                let dex2 = sdlpal_enemy_action_dexterity(base_dex, &mut self.world.rng);
                if dex2 <= dex1 {
                    queue.push(ActionSlot {
                        actor: ActionActor::Enemy { idx: i, is_second: false },
                        dex: dex1,
                    });
                    queue.push(ActionSlot {
                        actor: ActionActor::Enemy { idx: i, is_second: true },
                        dex: dex2,
                    });
                } else {
                    queue.push(ActionSlot {
                        actor: ActionActor::Enemy { idx: i, is_second: true },
                        dex: dex1,
                    });
                    queue.push(ActionSlot {
                        actor: ActionActor::Enemy { idx: i, is_second: false },
                        dex: dex2,
                    });
                }
            } else {
                queue.push(ActionSlot {
                    actor: ActionActor::Enemy { idx: i, is_second: false },
                    dex: dex1,
                });
            }
        }

        // 2. Heroes (`fight.c:1498-1569`).
        for (h, cmd) in hero_actions {
            let Some(&role) = hero_roles.get(h) else {
                continue;
            };
            let (hp, max_hp, dex_stat, haste, incap) = self
                .world
                .roles
                .get(role)
                .map(|r| {
                    (
                        r.hp,
                        r.max_hp,
                        r.stats[3],
                        r.statuses.get(&STATUS_HASTE).copied().unwrap_or(0) > 0,
                        r.statuses.get(&STATUS_SLEEP).copied().unwrap_or(0) > 0
                            || r.statuses.get(&STATUS_PARALYZED).copied().unwrap_or(0) > 0,
                    )
                })
                .unwrap_or((0, 1, 0, false, true));
            let q_dex = if hp <= 0 || incap {
                0
            } else {
                let kind = self.hero_speed_kind(cmd);
                let dying = sdlpal_is_player_dying(hp, max_hp);
                sdlpal_hero_action_dexterity(dex_stat, haste, kind, dying, &mut self.world.rng)
            };
            queue.push(ActionSlot {
                actor: ActionActor::Hero { idx: h, cmd },
                dex: q_dex,
            });
        }

        sdlpal_sort_action_queue(&mut queue);

        let b = self.battle.as_mut().unwrap();
        b.round_enemy_gen = [0; 5];
        for (i, e) in b.enemies.iter().enumerate().take(5) {
            b.round_enemy_gen[i] = e.spawn_gen;
        }
        b.action_queue = queue;
        b.this_turn_coop = false;
    }

    /// End-of-round cleanup (`fight.c:1602-1708`): reset manual Defend, run player & enemy
    /// poison scripts (`script_player` / `script_enemy`), tick status timers, decrement party
    /// hiding timer, and check victory/defeat.
    fn finish_round(&mut self) {
        let hero_slots: Vec<(usize, usize)> = {
            let b = self.battle.as_mut().unwrap();
            b.is_enemy_turn = false;
            b.this_turn_coop = false;
            for h in &mut b.heroes {
                h.defending = false;
            }
            b.heroes.iter().enumerate().map(|(i, h)| (i, h.role)).collect()
        };

        // Run hero poison scripts and tick status timers at round end (SDLPAL `fight.c:1616-1639`).
        for (hidx, rid) in &hero_slots {
            let (alive, poisons) = match self.world.roles.get(*rid) {
                Some(r) => (r.hp > 0, r.poisons.clone()),
                None => continue,
            };
            if alive {
                for pid in poisons {
                    let prev_hp = self.world.roles[*rid].hp;
                    if let Some(pdef) = self.data.poisons.get(&pid).cloned() {
                        if !pdef.script_player.is_empty() {
                            let pos = self
                                .world
                                .hero_poison_pos
                                .get(&(*rid, pid))
                                .copied()
                                .or_else(|| {
                                    self.prog
                                        .label_id(&pdef.script_player)
                                        .map(|l| crate::script::ScriptPos::new(l, 0))
                                });
                            if let Some(pos) = pos.filter(|p| p.label != crate::script::NO_LABEL) {
                                self.vmc.current_target_role = *rid;
                                self.exec_poison_script_sync(
                                    pos,
                                    super::super::vm::Caller::HeroPoison(*rid, pid),
                                );
                            }
                        }
                    } else if self.data.poisons.is_empty() && !matches!(pid, 563 | 564) {
                        let r = &mut self.world.roles[*rid];
                        let dmg = (r.max_hp / 20).max(5);
                        r.hp = (r.hp - dmg).max(0);
                    }
                    let new_hp = self.world.roles[*rid].hp;
                    if new_hp < prev_hp {
                        let dmg = prev_hp - new_hp;
                        if let Some(b) = self.battle.as_mut() {
                            if let Some(h) = b.heroes.get_mut(*hidx) {
                                h.flash = 4;
                                let (hx, hy) = (h.x, h.y);
                                b.float(hx, (hy - 75).max(10), format!("{dmg}"), BLUE);
                            }
                        }
                    }
                }
            }
            if let Some(r) = self.world.roles.get_mut(*rid) {
                r.statuses.retain(|_, turns| {
                    if *turns > 999 {
                        return true;
                    }
                    *turns -= 1;
                    *turns > 0
                });
            }
        }

        // Run enemy poison scripts and tick status timers at round end (SDLPAL `fight.c:1641-1660`).
        let enemy_count = self.battle.as_ref().unwrap().enemies.len();
        for i in 0..enemy_count {
            let (alive, poisons) = {
                let b = self.battle.as_ref().unwrap();
                let e = &b.enemies[i];
                (e.hp > 0, e.poisons.clone())
            };
            if !alive {
                continue;
            }
            for pid in poisons {
                let prev_hp = self.battle.as_ref().unwrap().enemies[i].hp;
                if prev_hp <= 0 {
                    break;
                }
                if let Some(pdef) = self.data.poisons.get(&pid).cloned() {
                    if !pdef.script_enemy.is_empty() {
                        let pos = self
                            .battle
                            .as_ref()
                            .unwrap()
                            .enemies[i]
                            .poison_pos
                            .get(&pid)
                            .copied()
                            .or_else(|| {
                                self.prog
                                    .label_id(&pdef.script_enemy)
                                    .map(|l| crate::script::ScriptPos::new(l, 0))
                            });
                        if let Some(pos) = pos.filter(|p| p.label != crate::script::NO_LABEL) {
                            self.battle.as_mut().unwrap().current_target_enemy = i;
                            self.exec_poison_script_sync(
                                pos,
                                super::super::vm::Caller::EnemyPoison(i, pid),
                            );
                        }
                    }
                } else if self.data.poisons.is_empty() {
                    let b = self.battle.as_mut().unwrap();
                    let e = &mut b.enemies[i];
                    let dmg = (e.max_hp / 20).max(5);
                    e.hp = (e.hp - dmg).max(0);
                }
                let death_sfx = {
                    let b = self.battle.as_mut().unwrap();
                    let new_hp = b.enemies[i].hp;
                    if new_hp < prev_hp {
                        let dmg = prev_hp - new_hp;
                        b.enemies[i].flash = 4;
                        let (ex, ey) = (b.enemies[i].x, b.enemies[i].y);
                        b.float(ex, (ey - 115).max(10), format!("{dmg}"), BLUE);
                    }
                    // Authentic SDLPAL (`fight.c:1664 -> 756`): emit enemy death SFX on poison KO.
                    if prev_hp > 0 && new_hp == 0 && b.enemies[i].sfx_death > 0 {
                        b.enemies[i].sfx_death
                    } else {
                        0
                    }
                };
                if death_sfx > 0 {
                    self.emit(HostCmd::PlaySfx(death_sfx));
                }
            }
            let b = self.battle.as_mut().unwrap();
            b.enemies[i].statuses.retain(|_, turns| {
                *turns -= 1;
                *turns > 0
            });
        }

        let b = self.battle.as_mut().unwrap();
        b.collect_dead_enemy_rewards();
        if self.check_script_battle_result() {
            return;
        }
        let b = self.battle.as_mut().unwrap();
        let unhid_party = if b.party_hidden_turns > 0 {
            b.party_hidden_turns -= 1;
            b.party_hidden_turns == 0
        } else {
            false
        };

        let all_enemies_dead = b.all_enemies_dead();
        let all_heroes_dead = hero_slots.iter().all(|(_, rid)| !self.role_alive(*rid));
        let b = self.battle.as_mut().unwrap();
        if all_enemies_dead {
            b.outcome = Some(BattleOutcome::Victory);
            self.set_phase(Phase::Rewards);
            // Authentic SDLPAL `fight.c:889-894` -> `battle.c:636-641`:
            // `PAL_BattleFadeScene()` (`12 * 6 * 16 = 1152 ms`) runs after enemy death
            // before `PAL_BattleWon()` adds EXP/cash and opens the victory box.
            self.sleep_ms(1152);
        } else if all_heroes_dead {
            b.outcome = Some(BattleOutcome::Defeat);
            self.set_phase(Phase::Finish);
        } else {
            if unhid_party {
                // Authentic SDLPAL `fight.c:1670-1678` -> `battle.c:636-641`:
                // `PAL_BattleFadeScene()` (`1152 ms`) runs when `iHidingTime` reaches 0.
                self.sleep_ms(1152);
            }
            self.set_phase(Phase::RoundStart);
        }
    }

    /// Honour `0x0089` (`battle_set_result`) immediately after any battle script runs
    /// (SDLPAL `battle.c:731, 758, 1790`).
    fn check_script_battle_result(&mut self) -> bool {
        let pending = self.battle.as_mut().and_then(|b| {
            if b.script_result_pending {
                b.script_result_pending = false;
                b.outcome
            } else {
                None
            }
        });
        let Some(outcome) = pending else { return false };
        match outcome {
            BattleOutcome::Victory => {
                self.set_phase(Phase::Rewards);
                self.sleep_ms(1152);
            }
            BattleOutcome::Terminated | BattleOutcome::Defeat | BattleOutcome::Flee => {
                self.set_phase(Phase::Finish);
            }
        }
        true
    }

    /// One state-machine transition. Returns the outcome when the battle has fully finished.
    pub(super) fn battle_step(&mut self) -> Option<BattleOutcome> {
        if self.check_script_battle_result() {
            return None;
        }
        let phase = self.battle.as_ref().unwrap().phase;
        match phase {
            Phase::RoundStart => {
                {
                    let b = self.battle.as_mut().unwrap();
                    b.is_enemy_turn = false;
                    b.collect_dead_enemy_rewards();
                }
                let b = self.battle.as_ref().unwrap();
                if !b.active {
                    self.set_phase(Phase::Finish);
                } else if b.all_enemies_dead() {
                    self.battle.as_mut().unwrap().outcome = Some(BattleOutcome::Victory);
                    self.set_phase(Phase::Rewards);
                } else if b.heroes.iter().all(|h| !self.role_alive(h.role)) {
                    self.battle.as_mut().unwrap().outcome = Some(BattleOutcome::Defeat);
                    self.set_phase(Phase::Finish);
                } else {
                    let b = self.battle.as_mut().unwrap();
                    b.actions.clear();
                    b.action_queue.clear();
                    b.this_turn_coop = false;
                    b.auto_next = false;
                    self.set_phase(Phase::PreTurn(0));
                }
            }
            Phase::PreTurn(i) => {
                let b = self.battle.as_ref().unwrap();
                if !b.active {
                    self.set_phase(Phase::Finish);
                } else if b.party_hidden_turns > 0 || i >= b.enemies.len() {
                    self.set_phase(Phase::Command(0));
                } else {
                    let (alive, pos) = (b.enemies[i].hp > 0, b.enemies[i].script_pre_turn);
                    self.battle.as_mut().unwrap().current_target_enemy = i;
                    self.set_phase(Phase::PreTurn(i + 1));
                    if alive && !pos.is_none() {
                        // Persist resume offset via `Caller::EnemyPreTurn(i)` so multi-turn boss
                        // scripts (`pause_yield` / `replace_and_yield`, #212) advance cleanly.
                        self.request_script_pos(pos, super::super::vm::Caller::EnemyPreTurn(i));
                    }
                }
            }
            Phase::Command(h) => {
                let b = self.battle.as_ref().unwrap();
                if h >= b.heroes.len() {
                    self.build_action_queue();
                    self.set_phase(Phase::ActQueue(0, 0));
                    return None;
                }
                let role = b.heroes[h].role;
                if let Some(cmd) = self.battle.as_mut().unwrap().pending_cmd.take() {
                    return self.battle_accept_cmd(h, cmd);
                }
                let b = self.battle.as_mut().unwrap();
                b.active_hero = h;
                b.heroes[h].defending = false;
                let (hp, has_puppet, incapacitated, confused) = self
                    .world
                    .roles
                    .get(role)
                    .map(|r| {
                        (
                            r.hp,
                            r.statuses.get(&STATUS_PUPPET).copied().unwrap_or(0) > 0,
                            r.statuses.get(&STATUS_SLEEP).copied().unwrap_or(0) > 0
                                || r.statuses.get(&STATUS_PARALYZED).copied().unwrap_or(0) > 0,
                            r.statuses.get(&STATUS_CONFUSED).copied().unwrap_or(0) > 0,
                        )
                    })
                    .unwrap_or((0, false, false, false));
                if (hp <= 0 && !has_puppet) || incapacitated {
                    // Authentic SDLPAL (`fight.c:1505-1517`): queue incapacitated/dead heroes
                    // with dex=0 and Attack so they can act if revived/cured earlier in the round.
                    let t = b.first_alive_enemy().unwrap_or(0);
                    b.actions.push((h, BattleCmd::Attack { target: t }));
                    self.set_phase(Phase::Command(h + 1));
                } else if (hp <= 0 && has_puppet) || confused {
                    let t = b.first_alive_enemy().unwrap_or(0);
                    b.actions.push((h, BattleCmd::Attack { target: t }));
                    self.set_phase(Phase::Command(h + 1));
                } else if b.scripted_auto_battle {
                    // Authentic SDLPAL `gpGlobals->fAutoBattle` (`uibattle.c:839-875`):
                    // pick the strongest affordable spell via `PAL_BattleUIPickAutoMagic(role, 9999)`,
                    // falling back to Attack when none is available.
                    let t = b.first_alive_enemy().unwrap_or(0);
                    let cmd = match self.pick_auto_magic(role, 9999) {
                        Some(magic) => BattleCmd::Magic { magic, target: t },
                        None => BattleCmd::Attack { target: t },
                    };
                    self.battle.as_mut().unwrap().actions.push((h, cmd));
                    self.set_phase(Phase::Command(h + 1));
                } else if b.auto_repeat || b.auto_next {
                    let t = b.first_alive_enemy().unwrap_or(0);
                    b.actions.push((h, BattleCmd::Attack { target: t }));
                    self.set_phase(Phase::Command(h + 1));
                } else {
                    b.prompting = Some(h);
                    self.emit(HostCmd::BattlePrompt { hero: h });
                }
            }
            Phase::ActQueue(qi, stage) => {
                let any_died = self.battle.as_mut().unwrap().collect_dead_enemy_rewards();
                let b = self.battle.as_ref().unwrap();
                if !b.active {
                    self.set_phase(Phase::Finish);
                    return None;
                }
                if any_died && !b.all_enemies_dead() {
                    // Authentic SDLPAL `PAL_BattlePostActionCheck` (`fight.c:748-764, 888-894`):
                    // mid-round enemy KO plays `PAL_BattleFadeScene()` (1152 ms) before the next
                    // actor acts. Full-clear victory fades in the `all_enemies_dead()` branch below.
                    self.sleep_ms(1152);
                    return None;
                }
                if b.all_enemies_dead() {
                    if let Some(b) = self.battle.as_mut() {
                        // Authentic SDLPAL `fight.c:899-912`: clear any remaining summon sprite
                        // and `sBackgroundColorShift` and run its 1152 ms `PAL_BattleFadeScene()`
                        // before `PAL_BattleWon()`. Non-summon `b.fire` must not trigger an extra fade.
                        if b.fire.as_ref().map(|f| f.is_summon).unwrap_or(false) || b.bg_color_shift != 0 {
                            b.fire = None;
                            b.bg_color_shift = 0;
                            b.sleep = ms_to_ticks(1152);
                            return None;
                        }
                        b.fire = None;
                        b.outcome = Some(BattleOutcome::Victory);
                    }
                    self.set_phase(Phase::Rewards);
                    // Authentic SDLPAL `fight.c:889-894` -> `battle.c:636-641`:
                    // wait for `PAL_BattleFadeScene()` before `PAL_BattleWon()`.
                    self.sleep_ms(1152);
                    return None;
                }
                // Authentic SDLPAL (`fight.c:1129-1152`): battle is Lost whenever all party
                // members have `hp <= 0`, consistent across ActQueue, finish_round, and RoundStart.
                if b.heroes.iter().all(|h| !self.role_alive(h.role)) {
                    self.battle.as_mut().unwrap().outcome = Some(BattleOutcome::Defeat);
                    self.set_phase(Phase::Finish);
                    return None;
                }
                if qi >= b.action_queue.len() {
                    self.finish_round();
                    return None;
                }
                let actor = b.action_queue[qi].actor;
                match actor {
                    ActionActor::Hero { idx: h, cmd } => {
                        self.battle.as_mut().unwrap().is_enemy_turn = false;
                        let this_turn_coop = self.battle.as_ref().unwrap().this_turn_coop;
                        if this_turn_coop && !matches!(cmd, BattleCmd::Coop { .. }) {
                            self.set_phase(Phase::ActQueue(qi + 1, 0));
                            return None;
                        }
                        let role = self.battle.as_ref().unwrap().heroes[h].role;
                        let cmd = if stage == 0 {
                            let (alive, puppet, incap) = self
                                .world
                                .roles
                                .get(role)
                                .map(|r| {
                                    (
                                        r.hp > 0,
                                        r.statuses.get(&STATUS_PUPPET).copied().unwrap_or(0) > 0,
                                        r.statuses.get(&STATUS_SLEEP).copied().unwrap_or(0) > 0
                                            || r.statuses.get(&STATUS_PARALYZED).copied().unwrap_or(0) > 0,
                                    )
                                })
                                .unwrap_or((false, false, true));
                            if (!alive && !puppet) || incap {
                                self.set_phase(Phase::ActQueue(qi + 1, 0));
                                return None;
                            }
                            let validated = self.validate_hero_cmd(h, role, cmd);
                            if validated != cmd {
                                self.battle.as_mut().unwrap().action_queue[qi].actor =
                                    ActionActor::Hero { idx: h, cmd: validated };
                            }
                            if matches!(validated, BattleCmd::Flee) {
                                self.emit(HostCmd::PlaySfx(45));
                                let flee_rate = self.world.roles.get(role).map(|r| r.stats[4]).unwrap_or(0);
                                let (can_flee, enemy_flee_defs) = {
                                    let b = self.battle.as_ref().unwrap();
                                    let defs: Vec<i32> = b
                                        .enemies
                                        .iter()
                                        .filter(|e| e.hp > 0)
                                        .map(|e| sdlpal_enemy_flee_def(e.level, e.raw_dexterity))
                                        .collect();
                                    (b.can_flee, defs)
                                };
                                // Authentic SDLPAL (`fight.c:4143`): flee is gated by `!g_Battle.fIsBoss` (`can_flee`),
                                // never by heuristic enemy HP/dual_move.
                                if sdlpal_flee_check(
                                    flee_rate,
                                    &enemy_flee_defs,
                                    can_flee,
                                    false,
                                    &mut self.world.rng,
                                ) {
                                    let b = self.battle.as_mut().unwrap();
                                    b.outcome = Some(BattleOutcome::Flee);
                                    b.active = false;
                                    self.toast("成功脱离战场！", "成功脫離戰場！", "Escaped successfully!");
                                    self.sleep_ms(450);
                                    self.set_phase(Phase::Finish);
                                    return None;
                                }
                                // SDLPAL `fight.c:4170`: failed flee increments Flee hidden EXP count by 2.
                                self.battle.as_mut().unwrap().add_hidden_exp_count(role, 6, 2);
                                self.toast("逃跑失败！", "逃跑失敗！", "Couldn't escape!");
                                self.sleep_ms(400);
                                self.set_phase(Phase::ActQueue(qi + 1, 0));
                                return None;
                            }
                            validated
                        } else {
                            cmd
                        };
                        let next = self.battle_hero_action(h, cmd, stage);
                        self.set_phase(match next {
                            Some(s) => Phase::ActQueue(qi, s),
                            None => Phase::ActQueue(qi + 1, 0),
                        });
                    }
                    ActionActor::Enemy { idx: i, is_second } => {
                        self.step_enemy_action(qi, i, is_second, stage);
                    }
                }
            }
            Phase::PostBattle(i) => {
                let b = self.battle.as_ref().unwrap();
                if i >= b.enemies.len() {
                    self.set_phase(Phase::Finish);
                } else {
                    let l = b.enemies[i].script_post_battle;
                    self.set_phase(Phase::PostBattle(i + 1));
                    self.request_script(l);
                }
            }
            Phase::Rewards => {
                // Authentic SDLPAL `PAL_BattleWon` (`battle.c:1050-1321`):
                // Award incrementally-banked EXP/cash, level-ups, and 7-stat hidden EXP BEFORE
                // running `PostBattle` (`wScriptOnBattleEnd`).
                let (total_exp, total_cash, heroes, hidden_counts) = {
                    let b = self.battle.as_mut().unwrap();
                    b.collect_dead_enemy_rewards();
                    (
                        b.exp_gained,
                        b.cash_gained,
                        b.heroes.iter().map(|h| h.role).collect::<Vec<usize>>(),
                        b.hidden_exp_counts.clone(),
                    )
                };
                self.world.cash = self.world.cash.saturating_add(total_cash.max(0) as u32);
                let mut level_ups = Vec::new();
                for role in heroes {
                    if !self.role_alive(role) {
                        continue;
                    }
                    self.world.roles[role].exp += total_exp;
                    let mut gained = 0;
                    let mut learned = Vec::new();
                    let magics_before = self.world.roles[role].magics.len();
                    loop {
                        let lv = self.world.roles[role].level;
                        let need = self
                            .data
                            .levelup_exp
                            .get(lv.max(0) as usize)
                            .copied()
                            .filter(|&v| v > 0)
                            .unwrap_or(lv * 45 + 25);
                        if lv >= 99 || self.world.roles[role].exp < need {
                            break;
                        }
                        self.world.roles[role].exp -= need;
                        learned.extend(self.world.apply_level_up(&self.data, role, 1, true));
                        gained += 1;
                    }
                    // Authentic SDLPAL 7-stat Hidden EXP (`battle.c:1208-1277`):
                    // Order: 0=Health(MaxHP), 1=Magic(MaxMP), 2=Attack, 3=MagicPower, 4=Defense, 5=Dexterity, 6=Flee.
                    let counts = hidden_counts.get(&role).copied().unwrap_or([0; 7]);
                    let total_count: u32 = counts.iter().sum();
                    if total_count > 0 && total_exp > 0 {
                        let mut any_stat_gain = false;
                        for k in 0..7 {
                            let mut dw_exp = ((total_exp as u64 * counts[k] as u64
                                / total_count as u64)
                                * 2) as u32;
                            dw_exp = dw_exp.saturating_add(self.world.roles[role].hidden_exp[k]);
                            if self.world.roles[role].hidden_exp_level[k] > 99 {
                                self.world.roles[role].hidden_exp_level[k] = 99;
                            }
                            loop {
                                let hlv = self.world.roles[role].hidden_exp_level[k]
                                    .clamp(1, 99) as usize;
                                let need = self
                                    .data
                                    .levelup_exp
                                    .get(hlv)
                                    .copied()
                                    .filter(|&v| v > 0)
                                    .unwrap_or((hlv as i32) * 45 + 25)
                                    as u32;
                                if dw_exp < need {
                                    break;
                                }
                                dw_exp -= need;
                                let inc = self.world.rng.random_long(1, 2);
                                let r = &mut self.world.roles[role];
                                // Authentic SDLPAL `battle.c:1239-1265`: hidden stat EXP gains are
                                // NOT capped at 999 (preserving >999 DOS save stats like `5.rpg`/`8.rpg`).
                                let cap = u16::MAX as i32;
                                match k {
                                    0 => r.max_hp = (r.max_hp + inc).min(cap),
                                    1 => r.max_mp = (r.max_mp + inc).min(cap),
                                    2 => r.base_stats[0] = (r.base_stats[0] + inc).min(cap),
                                    3 => r.base_stats[1] = (r.base_stats[1] + inc).min(cap),
                                    4 => r.base_stats[2] = (r.base_stats[2] + inc).min(cap),
                                    5 => r.base_stats[3] = (r.base_stats[3] + inc).min(cap),
                                    6 => r.base_stats[4] = (r.base_stats[4] + inc).min(cap),
                                    _ => {}
                                }
                                if r.hidden_exp_level[k] < 99 {
                                    r.hidden_exp_level[k] += 1;
                                }
                                any_stat_gain = true;
                            }
                            self.world.roles[role].hidden_exp[k] = dw_exp;
                        }
                        if any_stat_gain {
                            self.world.roles[role].recompute_effective_stats();
                        }
                        if gained > 0 {
                            let r = &mut self.world.roles[role];
                            r.hp = r.max_hp;
                            r.mp = r.max_mp;
                        }
                    }
                    if gained > 0 {
                        let _ = &learned;
                        let nm = self.role_display_name(role);
                        let new_magics: Vec<u16> = self.world.roles[role]
                            .magics
                            .get(magics_before..)
                            .map(|m| m.to_vec())
                            .unwrap_or_default();
                        let names: Vec<String> =
                            new_magics.iter().map(|&m| self.magic_display_name(m)).collect();
                        let suffix = if names.is_empty() {
                            String::new()
                        } else if self.world.lang.is_en() {
                            format!(" — learned {}", names.join(", "))
                        } else {
                            format!(" {}{}", self.world.t("习得", "習得"), names.join("、"))
                        };
                        level_ups.push(format!("{nm} Lv.{}{suffix}", self.world.roles[role].level));
                    }
                }
                self.emit(HostCmd::BattleVictory { exp: total_exp, cash: total_cash, level_ups });
                self.set_phase(Phase::AwaitVictoryAck);
            }
            Phase::AwaitVictoryAck => {
                if std::mem::take(&mut self.battle.as_mut().unwrap().victory_ack) {
                    self.set_phase(Phase::PostBattle(0));
                } else {
                    self.battle.as_mut().unwrap().sleep = 1;
                }
            }
            Phase::Finish => {
                let b = self.battle.take().unwrap();
                let outcome = b.outcome.unwrap_or(BattleOutcome::Victory);
                for h in &b.heroes {
                    if let Some(r) = self.world.roles.get_mut(h.role) {
                        // SDLPAL `PAL_BattleWon` (`battle.c:1331-1334`): recover 50% of missing HP & MP on Victory.
                        if matches!(outcome, BattleOutcome::Victory) {
                            r.hp += (r.max_hp - r.hp).max(0) / 2;
                            r.mp += (r.max_mp - r.mp).max(0) / 2;
                            if r.hp <= 0 {
                                r.hp = 1;
                            }
                        } else if matches!(outcome, BattleOutcome::Flee) && r.hp <= 0 {
                            r.hp = 1;
                        }
                        // SDLPAL `battle.c:1809-1814`: preserve permanent equipment statuses (> 999),
                        // clear temporary `kBodyPartExtra` boosts/sprites, and cure poisons <= level 3.
                        r.clear_status(0xFFFF);
                        r.clear_extra_equip();
                    }
                    self.world.cure_role_poisons_by_level(&self.data, h.role, 3);
                }
                self.last_battle_heroes = b.heroes.iter().map(|h| h.role).collect();
                self.emit(HostCmd::BattleEnded);
                return Some(outcome);
            }
        }
        None
    }

    /// Execute one enemy slot from the interleaved `ActionQueue` (`fight.c:4551-5149`).
    pub(super) fn step_enemy_action(&mut self, qi: usize, i: usize, is_second: bool, stage: u8) {
        self.battle.as_mut().unwrap().is_enemy_turn = true;
        let b = self.battle.as_ref().unwrap();
        if i >= b.enemies.len()
            || b.enemies[i].hp <= 0
            || (i < 5
                && b.round_enemy_gen[i] != 0
                && b.enemies[i].spawn_gen != b.round_enemy_gen[i])
        {
            self.set_phase(Phase::ActQueue(qi + 1, 0));
            return;
        }
        let e_incap = b.enemies[i].statuses.get(&STATUS_SLEEP).copied().unwrap_or(0) > 0
            || b.enemies[i].statuses.get(&STATUS_PARALYZED).copied().unwrap_or(0) > 0;
        if e_incap {
            self.set_phase(Phase::ActQueue(qi + 1, 0));
            return;
        }

        match stage {
            0 => {
                if b.party_hidden_turns > 0 {
                    // Authentic SDLPAL (`fight.c:1716, 4584`): skip silently while party is hidden.
                    self.set_phase(Phase::ActQueue(qi + 1, 0));
                    return;
                }
                let pos = b.enemies[i].script_in_turn;
                self.battle.as_mut().unwrap().current_target_enemy = i;
                self.set_phase(Phase::ActQueue(qi, 1));
                // Authentic SDLPAL (`fight.c:1719-1724`): run `wScriptOnReady` (`script_in_turn`)
                // before EVERY enemy action slot, including `dual_move` 2nd actions.
                let _ = is_second;
                if !pos.is_none() {
                    self.request_script_pos(pos, super::super::vm::Caller::EnemyInTurn(i));
                }
            }
            1 => {
                let e_confused = b.enemies[i]
                    .statuses
                    .get(&STATUS_CONFUSED)
                    .copied()
                    .unwrap_or(0)
                    > 0;
                if e_confused {
                    // Authentic SDLPAL (`fight.c:4591-4655`): confused enemy attacks a random alive enemy;
                    // if it picks itself, it does nothing.
                    let alive_enemies: Vec<usize> = (0..b.enemies.len())
                        .filter(|&ei| b.enemies[ei].hp > 0)
                        .collect();
                    if !alive_enemies.is_empty() {
                        let target_e =
                            alive_enemies[self.world.rng.below(alive_enemies.len() as u32) as usize];
                        if target_e != i {
                            let (atk, t_def, t_res_phys, sfx_atk) = {
                                let b = self.battle.as_ref().unwrap();
                                (
                                    b.enemies[i].attack,
                                    b.enemies[target_e].defense,
                                    b.enemies[target_e].resist_phys,
                                    b.enemies[i].sfx_attack,
                                )
                            };
                            let dmg = sdlpal_confused_enemy_hit(atk, t_def, t_res_phys);
                            let mut death_sfx = 0;
                            {
                                let b = self.battle.as_mut().unwrap();
                                b.enemies[i].pose = EnemyPose::Attack;
                                b.enemies[i].pose_ticks = 10;
                                let actor_name = b.enemies[i].name.clone();
                                let te = &mut b.enemies[target_e];
                                let was_alive = te.hp > 0;
                                te.hp = (te.hp - dmg).max(0);
                                te.flash = 6;
                                te.pose = EnemyPose::Hurt;
                                te.pose_ticks = 10;
                                if was_alive && te.hp == 0 && te.sfx_death > 0 {
                                    death_sfx = te.sfx_death;
                                }
                                let (tx, ty) = (te.x, te.y);
                                b.cur_actor = format!("enemy#{i}:{actor_name}");
                                b.cur_action = "attack".to_string();
                                b.cur_skill.clear();
                                b.float(tx, ty - 30, format!("{dmg}"), BLUE);
                            }
                            self.emit(HostCmd::PlaySfx(if sfx_atk > 0 { sfx_atk } else { 9 }));
                            if death_sfx > 0 {
                                self.emit(HostCmd::PlaySfx(death_sfx));
                            }
                            self.sleep_ms(260);
                        }
                    }
                    self.set_phase(Phase::ActQueue(qi + 1, 0));
                    return;
                }
                if b.party_hidden_turns > 0 {
                    // Authentic SDLPAL (`fight.c:1716, 4584`): skip silently while party is hidden.
                    self.set_phase(Phase::ActQueue(qi + 1, 0));
                    return;
                }
                let alive: Vec<usize> = (0..b.heroes.len())
                    .filter(|&h| self.role_alive(b.heroes[h].role))
                    .collect();
                if alive.is_empty() {
                    self.set_phase(Phase::ActQueue(qi + 1, 0));
                    return;
                }
                let pick = alive[self.world.rng.below(alive.len() as u32) as usize];
                let b = self.battle.as_mut().unwrap();
                b.current_target_enemy = i;
                let (ex, ey) = (b.enemies[i].x, b.enemies[i].y);
                let (hx, hy) = (b.heroes[pick].x, b.heroes[pick].y);
                b.enemies[i].lunge = (((hx - ex) / 4).clamp(16, 42), ((hy - ey) / 4).clamp(8, 24));
                b.enemies[i].pose = EnemyPose::Attack;
                b.enemies[i].pose_ticks = 14;
                b.enemy_target = pick;
                let sfx = if b.enemies[i].sfx_attack > 0 { b.enemies[i].sfx_attack } else { 9 };
                // Authentic SDLPAL `fight.c:4987-5005` (`BATTLE_FRAME_TIME = 40ms`).
                let mf = b.enemies[i].magic_frames.max(0);
                let windup_frames = mf * 2 + (3 - mf).max(0) + 1;
                self.emit(HostCmd::PlaySfx(sfx));
                self.sleep_ms((windup_frames * 40) as u32);
                self.set_phase(Phase::ActQueue(qi, 2));
            }
            2 => {
                let silenced = self.battle.as_ref().unwrap().enemies[i]
                    .statuses
                    .get(&STATUS_SILENCE)
                    .copied()
                    .unwrap_or(0)
                    > 0;
                let (magic_id, magic_rate, atk, equiv_item, equiv_rate) = {
                    let e = &mut self.battle.as_mut().unwrap().enemies[i];
                    e.lunge = (0, 0);
                    (
                        e.magic_id,
                        e.magic_rate,
                        e.attack,
                        e.attack_equiv_item,
                        e.attack_equiv_rate,
                    )
                };
                // Authentic SDLPAL (`fight.c:4656-4669`): `magic_id` and `magic_rate` persist across turns
                // (updated by `0x0067` `enemy_set_magic`). `0xFFFF` means "do nothing".
                let use_magic = !silenced
                    && magic_id != 0
                    && magic_rate > 0
                    && self.world.rng.random_long(0, 9) < magic_rate;
                if use_magic && magic_id == 0xFFFF {
                    self.set_phase(Phase::ActQueue(qi + 1, 0));
                    return;
                }
                let pick = self.battle.as_ref().unwrap().enemy_target;
                let pick = if self
                    .battle
                    .as_ref()
                    .unwrap()
                    .heroes
                    .get(pick)
                    .map(|hh| self.role_alive(hh.role))
                    .unwrap_or(false)
                {
                    Some(pick)
                } else {
                    (0..self.battle.as_ref().unwrap().heroes.len())
                        .find(|&h| self.role_alive(self.battle.as_ref().unwrap().heroes[h].role))
                };

                if let Some(pick) = pick {
                    if use_magic {
                        if let Some(m) = self.data.magics.get(&magic_id).cloned() {
                            let pick_role = self.battle.as_ref().unwrap().heroes[pick].role;
                            {
                                let b = self.battle.as_mut().unwrap();
                                b.current_target_enemy = i;
                                b.enemy_target = pick;
                                b.enemy_casting_magic = Some(magic_id);
                            }
                            self.vmc.current_target_role = pick_role;
                            self.vmc.item_script_failed = false;
                            self.vmc.target_item_all = m.target_all;
                            let use_l = self.prog.intern(&m.script_use);
                            self.set_phase(Phase::ActQueue(qi, 3));
                            if use_l != NO_LABEL {
                                self.request_script(use_l);
                            }
                            return;
                        }
                    }
                    // Verbatim SDLPAL enemy physical attack (`fight.c:4917-5147`):
                    // Ally cover (`rgwCoveredBy`), Defend doubles DEF, Protect halves post-calc damage, auto-defend evades.
                    let (role, hx, hy, defending) = {
                        let hh = &self.battle.as_ref().unwrap().heroes[pick];
                        (hh.role, hh.x, hh.y, hh.defending)
                    };
                    let (hero_def, protect, incap, dying, covered_by) = {
                        let r = &self.world.roles[role];
                        (
                            r.stats[2],
                            r.statuses.get(&STATUS_PROTECT).copied().unwrap_or(0) > 0,
                            r.statuses.get(&STATUS_SLEEP).copied().unwrap_or(0) > 0
                                || r.statuses.get(&STATUS_PARALYZED).copied().unwrap_or(0) > 0
                                || r.statuses.get(&STATUS_CONFUSED).copied().unwrap_or(0) > 0,
                            sdlpal_is_player_dying(r.hp, r.max_hp),
                            r.covered_by,
                        )
                    };
                    let mut auto_defend = self.world.rng.random_long(0, 16) >= 10;
                    let mut cover_idx: Option<usize> = None;
                    if (dying || incap) && auto_defend {
                        if let Some(cover_role) = covered_by {
                            let cr = cover_role as usize;
                            if cr != role {
                                let found = self
                                    .battle
                                    .as_ref()
                                    .unwrap()
                                    .heroes
                                    .iter()
                                    .position(|hh| hh.role == cr);
                                if let Some(ci) = found {
                                    if let Some(pr) = self.world.roles.get(cr) {
                                        let p_bad = pr.statuses.get(&STATUS_CONFUSED).copied().unwrap_or(0) > 0
                                            || pr.statuses.get(&STATUS_SLEEP).copied().unwrap_or(0) > 0
                                            || pr.statuses.get(&STATUS_PARALYZED).copied().unwrap_or(0) > 0
                                            || pr.statuses.get(&STATUS_PUPPET).copied().unwrap_or(0) > 0;
                                        if pr.hp > 0 && !sdlpal_is_player_dying(pr.hp, pr.max_hp) && !p_bad {
                                            cover_idx = Some(ci);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if cover_idx.is_none() && incap {
                        auto_defend = false;
                    }
                    if let Some(ci) = cover_idx {
                        let label = self.world.t3("援护", "援護", "Cover").to_string();
                        let b = self.battle.as_mut().unwrap();
                        b.heroes[ci].pose = HeroPose::Defend;
                        b.heroes[ci].pose_ticks = 10;
                        b.cur_actor = format!("enemy#{i}:{}", b.enemies[i].name);
                        b.cur_action = "attack".to_string();
                        b.cur_skill.clear();
                        b.float(hx, hy - 30, label, GOLD);
                    } else if auto_defend {
                        let label = self.world.t3("格挡", "格擋", "Block").to_string();
                        let b = self.battle.as_mut().unwrap();
                        b.heroes[pick].pose = HeroPose::Defend;
                        b.heroes[pick].pose_ticks = 10;
                        b.cur_actor = format!("enemy#{i}:{}", b.enemies[i].name);
                        b.cur_action = "attack".to_string();
                        b.cur_skill.clear();
                        b.float(hx, hy - 30, label, CYAN);
                    } else {
                        let dmg = sdlpal_enemy_physical_damage(
                            atk,
                            hero_def,
                            defending,
                            protect,
                            &mut self.world.rng,
                        );
                        let p_res = {
                            let r = &mut self.world.roles[role];
                            r.hp = (r.hp - dmg).max(0);
                            r.poison_resist()
                        };
                        // Verbatim SDLPAL `fight.c:5140-5141`:
                        // `wAttackEquivItemRate >= RandomLong(1, 10) && poison_resist < RandomLong(1, 100)`
                        // -> `PAL_AddPoisonForObj`: run `items[equiv_item].script_use` on `role`.
                        if equiv_item > 0
                            && equiv_rate > 0
                            && equiv_rate >= self.world.rng.random_long(1, 10)
                            && p_res < self.world.rng.random_long(1, 100)
                        {
                            let lbl = self
                                .data
                                .items
                                .get(&equiv_item)
                                .filter(|it| !it.script_use.is_empty())
                                .map(|it| self.prog.intern(&it.script_use))
                                .unwrap_or(NO_LABEL);
                            if lbl != NO_LABEL {
                                self.vmc.current_target_role = role;
                                self.vmc.target_item_all = false;
                                self.request_script(lbl);
                            }
                        }
                        let b = self.battle.as_mut().unwrap();
                        b.heroes[pick].flash = 6;
                        b.heroes[pick].pose = HeroPose::Hurt;
                        b.heroes[pick].pose_ticks = 10;
                        b.cur_actor = format!("enemy#{i}:{}", b.enemies[i].name);
                        b.cur_action = "attack".to_string();
                        b.cur_skill.clear();
                        b.float(hx, (hy - 75).max(10), format!("{dmg}"), BLUE);
                    }
                }
                // Authentic SDLPAL `fight.c:5030-5135` (`BATTLE_FRAME_TIME = 40ms`):
                // attack frames + 11 post frames (hit, knockback, 3 recoil, reset enemy, reset player, 4 post).
                let (af, aw) = {
                    let e = &self.battle.as_ref().unwrap().enemies[i];
                    (e.attack_frames.max(0), e.act_wait_frames.max(0))
                };
                let atk_frames = if af == 0 { 2 } else { (af + 1) * aw };
                self.sleep_ms(((atk_frames + 11) * 40) as u32);
                self.set_phase(Phase::ActQueue(qi + 1, 0));
            }
            3 => {
                // Enemy magic post-`script_use` (`fight.c:4764-4770`): run anim + `script_success`.
                let (magic_id, pick) = {
                    let b = self.battle.as_ref().unwrap();
                    (b.enemy_casting_magic, b.enemy_target)
                };
                if let Some(m) = magic_id.and_then(|id| self.data.magics.get(&id).cloned()) {
                    if !self.vmc.item_script_failed {
                        let sfx = if m.sfx_id != 0 {
                            m.sfx_id as i32
                        } else {
                            self.battle.as_ref().unwrap().enemies[i].sfx_magic.max(12)
                        };
                        self.emit(HostCmd::PlaySfx(sfx));
                        let (eid, ename_hans, ename_hant) = {
                            let e = &self.battle.as_ref().unwrap().enemies[i];
                            (e.enemy_id, e.name.clone(), e.name_hant.clone())
                        };
                        let ename = self.enemy_display_name(eid, &ename_hans, &ename_hant);
                        let mname = self.magic_display_name(m.obj_id);
                        let (mf, af, aw) = {
                            let e = &self.battle.as_ref().unwrap().enemies[i];
                            (e.magic_frames.max(0), e.attack_frames.max(0), e.act_wait_frames.max(0))
                        };
                        // Authentic SDLPAL `fight.c:4695-4720, 2885-2960`:
                        // windup frames + `PAL_BattleShowEnemyMagicAnim` duration (`l * (speed + 5) * 10 ms`).
                        let windup_frames = 1
                            + mf * aw
                            + if mf == 0 { 1 } else { 0 }
                            + if m.sfx_delay == 0 { (af + 1) * aw } else { 0 };
                        let n_fire = fire_effect_frame_count(m.fire_effect_id);
                        let et = m.total_frames as i16 as i32;
                        let d = m.sfx_delay.max(0).min((n_fire - 1).max(0));
                        let sh = m.shake.max(0);
                        let anim_frames = if m.fire_effect_id > 0 && n_fire > 0 {
                            ((n_fire - d) * et + n_fire + sh).clamp(1, 120)
                        } else {
                            0
                        };
                        let frame_ms = ((m.speed + 5) * 10).max(16) as u32;
                        let total_ms = (windup_frames * 40) as u32 + anim_frames as u32 * frame_ms;
                        {
                            let b = self.battle.as_mut().unwrap();
                            b.enemies[i].pose = EnemyPose::Magic;
                            b.enemies[i].pose_ticks = ms_to_ticks(total_ms).max(12) as u16;
                            // SDLPAL `fight.c:4759` comments out the enemy magic name banner;
                            // keep it as an enhancement in normal HD/Classic and hide only in `classic_strict`.
                            if !self.classic_strict {
                                b.set_banner(format!("enemy#{i}:{ename}"), "magic", mname, ms_to_ticks(total_ms).max(48) as u16);
                            }
                            if m.fire_effect_id > 0 {
                                let (fx, fy) = if m.target_all {
                                    (240, 146)
                                } else {
                                    b.heroes
                                        .get(pick)
                                        .map(|hh| (hh.x, hh.y))
                                        .unwrap_or((240, 146))
                                };
                                b.fire = Some(FireAnim {
                                    fire_id: m.fire_effect_id as u16,
                                    frame: 0,
                                    x: fx,
                                    y: fy,
                                    target_all: m.target_all,
                                    target_enemy: false,
                                    is_summon: m.magic_type == 9,
                                    summon_sprite: (m.magic_type == 9 && m.summon_effect >= 0)
                                        .then_some((m.summon_effect + 10) as u16),
                                    summon_x_offset: m.x_offset,
                                    summon_y_offset: m.y_offset,
                                });
                                b.enemy_fire_ticks = ms_to_ticks(total_ms).max(10) as u16;
                                b.dim_bg = true;
                            }
                        }
                        self.sleep_ms(total_ms);
                        let succ_l = self.prog.intern(&m.script_success);
                        let pick_role = self
                            .battle
                            .as_ref()
                            .and_then(|b| b.heroes.get(pick))
                            .map(|hh| hh.role)
                            .unwrap_or(0);
                        self.vmc.current_target_role = pick_role;
                        self.vmc.target_item_all = m.target_all;
                        self.set_phase(Phase::ActQueue(qi, 4));
                        if succ_l != NO_LABEL {
                            self.request_script(succ_l);
                        }
                        return;
                    }
                    self.vmc.item_script_failed = false;
                }
                self.set_phase(Phase::ActQueue(qi, 4));
            }
            _ => {
                // Enemy magic damage resolution (`fight.c:4772-4854`): ONLY deal damage when `base_damage > 0`.
                let (magic_id, pick, field_elem, mag_pow) = {
                    let b = self.battle.as_mut().unwrap();
                    (
                        b.enemy_casting_magic.take(),
                        b.enemy_target,
                        b.field_elem,
                        b.enemies[i].magic_power,
                    )
                };
                if let Some(m) = magic_id.and_then(|id| self.data.magics.get(&id).cloned()) {
                    if m.base_damage > 0 {
                        let field_eff = if (1..=5).contains(&m.elemental) {
                            field_elem[(m.elemental - 1) as usize]
                        } else {
                            0
                        };
                        let hero_targets: Vec<usize> = if m.target_all {
                            let b = self.battle.as_ref().unwrap();
                            (0..b.heroes.len())
                                .filter(|&h| self.role_alive(b.heroes[h].role))
                                .collect()
                        } else if self
                            .battle
                            .as_ref()
                            .and_then(|b| b.heroes.get(pick))
                            .map(|hh| self.role_alive(hh.role))
                            .unwrap_or(false)
                        {
                            vec![pick]
                        } else {
                            Vec::new()
                        };
                        for hidx in hero_targets {
                            let (role, hx, hy, defending) = {
                                let hh = &self.battle.as_ref().unwrap().heroes[hidx];
                                (hh.role, hh.x, hh.y, hh.defending)
                            };
                            let r = &self.world.roles[role];
                            let protect = r.statuses.get(&STATUS_PROTECT).copied().unwrap_or(0) > 0;
                            let incap = r.statuses.get(&STATUS_SLEEP).copied().unwrap_or(0) > 0
                                || r.statuses.get(&STATUS_PARALYZED).copied().unwrap_or(0) > 0
                                || r.statuses.get(&STATUS_CONFUSED).copied().unwrap_or(0) > 0;
                            let hero_def = r.stats[2];
                            let elem_resist = if (1..=5).contains(&m.elemental) {
                                r.elem_resist((m.elemental - 1) as usize)
                            } else {
                                0
                            };
                            let poison_resist = r.poison_resist();
                            // SDLPAL `fight.c:4734/4753`: 1/3 chance to auto-defend enemy magic.
                            let auto_defend = !incap && self.world.rng.random_long(0, 2) == 0;
                            let dmg = sdlpal_enemy_magic_hit(
                                mag_pow,
                                m.base_damage,
                                m.elemental,
                                hero_def,
                                elem_resist,
                                poison_resist,
                                field_eff,
                                defending,
                                protect,
                                auto_defend,
                                &mut self.world.rng,
                            );
                            let r = &mut self.world.roles[role];
                            r.hp = (r.hp - dmg).max(0);
                            let b = self.battle.as_mut().unwrap();
                            b.heroes[hidx].flash = 6;
                            b.heroes[hidx].pose = if auto_defend { HeroPose::Defend } else { HeroPose::Hurt };
                            b.heroes[hidx].pose_ticks = 10;
                            b.float(hx, (hy - 75).max(10), format!("{dmg}"), BLUE);
                        }
                    }
                }
                self.sleep_ms(260);
                self.set_phase(Phase::ActQueue(qi + 1, 0));
            }
        }
    }

    /// Authentic SDLPAL `PAL_BattleUIPickAutoMagic` (`uibattle.c:722-775`):
    /// Skips silenced casters, ultimate moves (`cost_mp == 1`), unaffordable spells
    /// (`cost_mp > mp`), and non-damaging spells (`base_damage <= 0`), then picks
    /// the magic with the highest `base_damage + RandomLong(0, random_range)`.
    pub fn pick_auto_magic(&mut self, role: usize, random_range: i32) -> Option<u16> {
        let r = self.world.roles.get(role)?;
        if r.statuses.get(&STATUS_SILENCE).copied().unwrap_or(0) > 0 {
            return None;
        }
        let mp = r.mp;
        let magics = r.magics.clone();
        let mut best: Option<u16> = None;
        let mut max_power: i32 = 0;
        for &mid in &magics {
            if mid == 0 {
                continue;
            }
            let Some(m) = self.data.magics.get(&mid) else {
                continue;
            };
            let base_dmg = m.base_damage as i16 as i32;
            if m.cost_mp == 1 || m.cost_mp > mp || base_dmg <= 0 {
                continue;
            }
            let power = base_dmg + self.world.rng.random_long(0, random_range);
            if power > max_power {
                max_power = power;
                best = Some(mid);
            }
        }
        best
    }

    fn battle_accept_cmd(&mut self, h: usize, cmd: BattleCmd) -> Option<BattleOutcome> {
        let b = self.battle.as_mut().unwrap();
        match cmd {
            BattleCmd::Auto => {
                b.auto_repeat = true;
                let t = b.first_alive_enemy().unwrap_or(0);
                b.actions.push((h, BattleCmd::Attack { target: t }));
            }
            BattleCmd::Flee => {
                // Authentic SDLPAL (`fight.c:1976-1979`, `fight.c:1546-1548`):
                // Choosing Flee queues Flee for this hero and all remaining alive,
                // non-incapacitated, non-confused heroes, then immediately advances
                // to action resolution (`wDexterity /= 2`).
                b.actions.push((h, BattleCmd::Flee));
                let hero_roles: Vec<usize> = b.heroes.iter().map(|hh| hh.role).collect();
                let first_enemy = b.first_alive_enemy().unwrap_or(0);
                for k in (h + 1)..hero_roles.len() {
                    let role_k = hero_roles[k];
                    let can_flee_k = self.hero_can_prompt(role_k);
                    let b = self.battle.as_mut().unwrap();
                    b.heroes[k].defending = false;
                    if can_flee_k {
                        b.actions.push((k, BattleCmd::Flee));
                    } else {
                        b.actions.push((k, BattleCmd::Attack { target: first_enemy }));
                    }
                }
                self.build_action_queue();
                self.set_phase(Phase::ActQueue(0, 0));
                return None;
            }
            BattleCmd::Coop { target } => {
                // Authentic SDLPAL (`fight.c:3364-3379`): coop costs party HP (not MP) and requires
                // a healthy initiator plus at least 2 healthy party members.
                let role = b.heroes[h].role;
                let coop_id = self.world.roles.get(role).map(|r| r.coop_magic).unwrap_or(0);
                let contributors = self.battle_coop_contributors();
                if contributors.len() >= 2
                    && contributors.contains(&h)
                    && coop_id != 0
                    && self.data.magics.contains_key(&coop_id)
                {
                    let b = self.battle.as_mut().unwrap();
                    b.actions.push((h, BattleCmd::Coop { target }));
                    self.build_action_queue();
                    self.set_phase(Phase::ActQueue(0, 0));
                    return None;
                }
                let b = self.battle.as_mut().unwrap();
                b.actions.push((h, BattleCmd::Attack { target }));
            }
            c => b.actions.push((h, c)),
        }
        self.set_phase(Phase::Command(h + 1));
        None
    }
}
