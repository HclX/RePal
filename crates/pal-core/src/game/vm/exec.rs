//! VM execution engine: frame runner, party/NPC walking, target resolution, and auto-script ticking.

use super::*;

impl Game {
    /// One iteration of SDLPAL `PAL_PartyWalkTo` / `PAL_PartyRideEventObject`.
    /// Moves up to `(speed * 2, speed)` px per `FRAME_TIME` (100 ms) step; returns `true` on arrival.
    pub(super) fn walk_party_iteration(
        &mut self,
        gx: i32,
        gy: i32,
        speed: i32,
        ride: u16,
        guard: &mut u32,
    ) -> bool {
        *guard += 1;
        if *guard > 1024 {
            for m in &mut self.world.party {
                m.frame = 0;
            }
            return true;
        }
        let lead = self.world.leader().clone();
        let dx = gx - lead.x;
        let dy = gy - lead.y;
        let s = speed.max(1);
        let (max_dx, max_dy) = (s * 2, s);
        if dx.abs() <= max_dx && dy.abs() <= max_dy {
            if dx == 0 && dy == 0 {
                // Authentic SDLPAL `PAL_PartyWalkTo` / `PAL_PartyRideEventObject`: zero-distance
                // walk returns immediately without pushing `rgTrail` or moving followers.
                return true;
            }
            if ride > 0 {
                let step_dx = gx - lead.x;
                let step_dy = gy - lead.y;
                // Authentic SDLPAL `PAL_PartyRideEventObject` (`script.c:282-290`): update
                // `rgTrail` on each step so followers never snap back after dismounting.
                self.world.trail.push_front((gx, gy, lead.dir));
                if self.world.trail.len() > 24 {
                    self.world.trail.pop_back();
                }
                for m in &mut self.world.party {
                    m.x += step_dx;
                    m.y += step_dy;
                    // Authentic SDLPAL `PAL_PartyRideEventObject` (`script.c:252-302`): updates
                    // `wPartyDirection` without overwriting `rgParty[i].wFrame`. Freeze the raw
                    // `dir * 3 + frame` encoding so direction changes mid-ride match SDLPAL.
                    if m.frame < 3 {
                        m.frame = (m.dir & 3) * 3 + m.frame;
                    }
                    m.dir = lead.dir;
                }
                if let Some(e) = self.world.event_mut(ride) {
                    e.x += step_dx;
                    e.y += step_dy;
                }
            } else {
                let grid = &self.grid;
                self.world.step_party_to_checked(gx, gy, lead.dir, |fx, fy| {
                    let (tx, ty, th) = crate::isometric::world_to_half_tile(fx, fy);
                    grid.is_party_blocked(tx, ty, th)
                });
                for m in &mut self.world.party {
                    m.frame = 0;
                }
            }
            return true;
        }
        let dir = direction_between(lead.x, lead.y, gx, gy);
        let step_dx = dx.signum() * dx.abs().min(max_dx);
        let step_dy = dy.signum() * dy.abs().min(max_dy);
        let sx = lead.x + step_dx;
        let sy = lead.y + step_dy;
        if ride > 0 {
            self.world.trail.push_front((sx, sy, dir));
            if self.world.trail.len() > 24 {
                self.world.trail.pop_back();
            }
            for m in &mut self.world.party {
                m.x += step_dx;
                m.y += step_dy;
                // Authentic SDLPAL `PAL_PartyRideEventObject` (`script.c:252-302`): preserve
                // `rgParty[i].wFrame` across direction changes during the ride.
                if m.frame < 3 {
                    m.frame = (m.dir & 3) * 3 + m.frame;
                }
                m.dir = dir;
            }
            if let Some(e) = self.world.event_mut(ride) {
                e.x += step_dx;
                e.y += step_dy;
            }
        } else {
            let old_dir = lead.dir;
            let grid = &self.grid;
            self.world.step_party_to_checked(sx, sy, dir, |fx, fy| {
                let (tx, ty, th) = crate::isometric::world_to_half_tile(fx, fy);
                grid.is_party_blocked(tx, ty, th)
            });
            // Authentic SDLPAL `PAL_PartyWalkTo` (`script.c:151-162`): `rgTrail[0].wDirection`
            // records the OLD `wPartyDirection` before updating facing to `dir`.
            if let Some(t0) = self.world.trail.front_mut() {
                t0.2 = old_dir;
            }
        }
        false
    }

    /// One SDLPAL `PAL_NPCWalkTo` step (`0x0010`/`0x0011`/`0x007C`/`0x0082`).
    /// Returns legacy status (`0 moved, 1 done`).
    pub(super) fn npc_walk_step(&mut self, ev_id: u16, gx: i32, gy: i32, spd: i32) -> i32 {
        let Some(ev) = self.world.event(ev_id) else { return 1 };
        let dx = gx - ev.x;
        let dy = gy - ev.y;
        // Authentic SDLPAL `PAL_NPCWalkTo` (`script.c:72-79`): always assigns facing direction
        // (including `kDirEast = 3` when already at the target `dx == 0 && dy == 0`).
        let done_dir = if dy < 0 {
            if dx < 0 { 1 } else { 2 }
        } else if dx < 0 {
            0
        } else {
            3
        };
        let out = npc_walk_to_step(ev.x, ev.y, gx, gy, spd);
        let ev = self.world.event_mut(ev_id).unwrap();
        match out {
            NpcWalkOutcome::Done { x, y } => {
                ev.direction = done_dir;
                ev.x = x;
                ev.y = y;
                ev.current_frame = 0;
                1
            }
            NpcWalkOutcome::Moved { x, y, dir } => {
                ev.direction = dir as i32;
                ev.x = x;
                ev.y = y;
                ev.advance_frame(3);
                0
            }
            NpcWalkOutcome::Stalled { dir } => {
                ev.direction = dir as i32;
                ev.advance_frame(3);
                2
            }
        }
    }

    // =====================================================================================
    // Chain execution
    // =====================================================================================

    pub(super) fn update_caller(&mut self, caller: Caller, pos: ScriptPos) {
        match caller {
            Caller::None => {}
            Caller::Trigger(id) => {
                if let Some(e) = self.world.event_mut(id) {
                    e.trigger = pos;
                }
            }
            Caller::Auto(id) => {
                if let Some(e) = self.world.event_mut(id) {
                    e.auto = pos;
                }
            }
            Caller::SceneEnter(sid) => {
                if let Some(s) = self.world.scenes.get_mut(&sid) {
                    s.enter = pos;
                    self.world.mark_scenes_dirty();
                }
            }
            Caller::EnemyPreTurn(idx) => {
                if let Some(e) = self.battle.as_mut().and_then(|b| b.enemies.get_mut(idx)) {
                    e.script_pre_turn = pos;
                }
            }
            Caller::EnemyInTurn(idx) => {
                if let Some(e) = self.battle.as_mut().and_then(|b| b.enemies.get_mut(idx)) {
                    e.script_in_turn = pos;
                }
            }
            Caller::MagicSuccess(magic_id) => {
                self.world.magic_script_pos.insert(magic_id, pos);
            }
            Caller::HeroPoison(role_id, poison_id) => {
                self.world.hero_poison_pos.insert((role_id, poison_id), pos);
            }
            Caller::EnemyPoison(idx, poison_id) => {
                if let Some(e) = self.battle.as_mut().and_then(|b| b.enemies.get_mut(idx)) {
                    e.poison_pos.insert(poison_id, pos);
                }
            }
        }
    }

    pub(super) fn persist_auto_ip(&mut self, fr: &Frame) {
        if fr.auto && fr.pos != fr.start {
            self.update_caller(fr.caller, fr.pos);
        }
    }

    /// Run a background chain to completion (legacy `execChain(..., isAutoTick=true)`).
    pub(super) const MAX_CALL_DEPTH: usize = 32;

    pub(crate) fn exec_chain_sync(&mut self, start: ScriptPos, event_id: u16, caller: Caller) -> bool {
        let mut fr = Frame::new(start, event_id, caller, true);
        loop {
            match self.run_frame(&mut fr) {
                FrameExit::End(r) => return r,
                FrameExit::Call(mut sub) => {
                    sub.auto = true;
                    sub.max_ops = 32;
                    let r = self.exec_sub_sync(sub, 1);
                    let _ = r; // background sub-chain results never abort the parent
                    fr.pos.idx += 1;
                }
                FrameExit::Wait(_) => return true,
            }
        }
    }

    /// Execute a round-end poison script (`auto = false` so `end` does not overwrite the
    /// resume IP, while `pause_yield` explicitly persists the next offset in `caller`).
    pub(crate) fn exec_poison_script_sync(&mut self, start: ScriptPos, caller: Caller) {
        let mut fr = Frame::new(start, 0, caller, false);
        fr.max_ops = 64;
        loop {
            match self.run_frame(&mut fr) {
                FrameExit::End(_) | FrameExit::Wait(_) => return,
                FrameExit::Call(sub) => {
                    let _ = self.exec_sub_sync(sub, 1);
                    fr.pos.idx += 1;
                }
            }
        }
    }

    fn exec_sub_sync(&mut self, mut fr: Frame, depth: usize) -> bool {
        if depth >= Self::MAX_CALL_DEPTH {
            return true;
        }
        loop {
            match self.run_frame(&mut fr) {
                FrameExit::End(r) => return r,
                FrameExit::Call(mut sub) => {
                    sub.auto = true;
                    sub.max_ops = 32;
                    self.exec_sub_sync(sub, depth + 1);
                    fr.pos.idx += 1;
                }
                FrameExit::Wait(_) => return true,
            }
        }
    }

    /// Execute instructions of one frame until it ends, calls a sub-chain or must wait.
    pub(super) fn run_frame(&mut self, fr: &mut Frame) -> FrameExit {
        loop {
            if fr.pos.label == NO_LABEL {
                break;
            }
            if fr.guard >= fr.max_ops {
                if let Some(cov) = self.coverage.as_mut() {
                    cov.guard_trips += 1;
                }
                break;
            }
            fr.guard += 1;
            if !self.prog.has_block(fr.pos.label) {
                let name = self.prog.label_name(fr.pos.label).to_string();
                match Program::chapter_for_label(&name) {
                    Some(ch) if !self.prog.is_chapter_loaded(ch) => {
                        self.emit(HostCmd::LoadChapter(ch));
                        if fr.auto {
                            return FrameExit::End(true);
                        }
                        fr.guard -= 1;
                        return FrameExit::Wait(Wait::Chapter(ch));
                    }
                    _ => {}
                }
                match self.prog.resolve_entry(&name) {
                    Some(p) => fr.pos = p,
                    None => break,
                }
            }
            let Some(ins) = self.prog.instr(fr.pos).cloned() else { break };
            if let Some(cov) = self.coverage.as_mut() {
                *cov.steps.entry((fr.pos.label, fr.pos.idx)).or_insert(0) += 1;
                *cov.opcodes.entry(ins.op).or_insert(0) += 1;
            }
            if !fr.auto {
                self.vmc.last_label = fr.pos.label;
                if self.trace.len() >= 35 {
                    self.trace.pop_front();
                }
                self.trace.push_back(format!("{}[{}]:{}", self.prog.label_name(fr.pos.label), fr.pos.idx, opcode_name(ins.op)));
            }
            match self.step(fr, &ins) {
                Flow::Next => {
                    fr.pos.idx += 1;
                    // Authentic SDLPAL `PAL_RunAutoScript` (`script.c:3515-3654`):
                    // interpret one instruction per frame (except jumping) and yield.
                    // Sub-calls (`0x0004` `call_script`, `Caller::None`) have no persistent IP
                    // and execute to completion inside the parent's auto frame (like `PAL_RunTriggerScript`).
                    if fr.auto && !matches!(fr.caller, Caller::None) {
                        self.persist_auto_ip(fr);
                        return FrameExit::End(true);
                    }
                }
                Flow::Goto(p) => fr.pos = p,
                Flow::End(r) => return FrameExit::End(r),
                Flow::Call(sub) => return FrameExit::Call(sub),
                Flow::Wait(w) => return FrameExit::Wait(w),
            }
        }
        self.persist_auto_ip(fr);
        FrameExit::End(true)
    }

    // =====================================================================================
    // Helpers mirroring legacy ScriptVM methods
    // =====================================================================================

    /// Legacy `resolveEvent`: `0`, `-1` and `0xFFFF` mean "the current event".
    pub(super) fn resolve_event(&self, raw: i32, cur: u16) -> Option<u16> {
        let id = if raw == 0 || raw == -1 || raw == 0xFFFF { cur as i32 } else { raw };
        if id <= 0 || id > u16::MAX as i32 {
            return None;
        }
        self.world.event(id as u16).map(|e| e.id)
    }

    pub(super) fn battle_active(&self) -> bool {
        self.battle.as_ref().map(|b| b.active).unwrap_or(false)
    }

    /// Legacy `getTargetRoles(applyAll, rawRole)`.
    pub(super) fn target_roles(&self, apply_all: bool, raw_role: i32) -> Vec<usize> {
        if apply_all {
            return self.world.party_role_ids().into_iter().filter(|&r| r < self.world.roles.len()).collect();
        }
        let idx = if raw_role == 0 {
            if self.vmc.using_item || self.battle_active() {
                self.vmc.current_target_role as i64
            } else {
                self.world.leader_role() as i64
            }
        } else {
            raw_role as i64 - 1
        };
        if idx >= 0 && (idx as usize) < self.world.roles.len() {
            vec![idx as usize]
        } else {
            Vec::new()
        }
    }

    /// Role targeted by single-target item/field/battle-magic ops (`usingItem || battle ? target : leader`).
    pub(super) fn item_or_leader_role(&self) -> usize {
        if self.vmc.using_item || self.battle_active() {
            self.vmc.current_target_role
        } else {
            self.world.leader_role() as usize
        }
    }

    pub(super) fn role_from_raw(&self, raw_role: i32) -> usize {
        if raw_role == 0 {
            self.item_or_leader_role()
        } else {
            (raw_role - 1).max(0) as usize
        }
    }

    pub(super) fn target_enemies(&self, apply_all: bool) -> Vec<usize> {
        let Some(b) = &self.battle else { return Vec::new() };
        if apply_all {
            return (0..b.enemies.len()).filter(|&i| b.enemies[i].hp > 0).collect();
        }
        let idx = b.current_target_enemy;
        if b.enemies.get(idx).map(|e| e.hp > 0).unwrap_or(false) {
            vec![idx]
        } else {
            b.enemies.iter().position(|e| e.hp > 0).into_iter().collect()
        }
    }

    pub(crate) fn toast(&mut self, hans: &str, hant: &str, en: &str) {
        let s = self.world.t3(hans, hant, en).to_string();
        self.emit(HostCmd::Toast(s));
    }

    pub(super) fn apply_role_heal(&mut self, apply_all: bool, hp: i32, mp: i32) {
        let targets: Vec<usize> = if apply_all {
            self.world.party_role_ids()
        } else {
            vec![self.item_or_leader_role()]
        };
        let (mut changed, mut hp_gain, mut mp_gain) = (false, 0, 0);
        for rid in targets {
            let Some(r) = self.world.roles.get_mut(rid) else { continue };
            // Authentic SDLPAL `PAL_IncreaseHPMP` (`global.c:1287-1327`): only alive roles, and
            // always clamp both HP and MP to `[0, max_*]` even when `sHP == 0` or `sMP == 0`.
            if r.hp <= 0 {
                continue;
            }
            let (prev_hp, prev_mp) = (r.hp, r.mp);
            r.hp = (r.hp + hp).clamp(0, r.max_hp);
            r.mp = (r.mp + mp).clamp(0, r.max_mp);
            if r.hp != prev_hp || r.mp != prev_mp {
                changed = true;
                let hp_d = r.hp - prev_hp;
                if hp_d != 0 {
                    hp_gain += hp_d;
                    if hp_d > 0 {
                        if let Some(b) = self.battle.as_mut() {
                            if let Some((hx, hy)) = b.heroes.iter().find(|x| x.role == rid).map(|x| (x.x, x.y)) {
                                b.float(hx, hy - 30, format!("+{hp_d}"), [110, 240, 120]);
                            }
                        }
                    }
                }
                let mp_d = r.mp - prev_mp;
                if mp_d != 0 {
                    mp_gain += mp_d;
                }
            }
        }
        if self.vmc.using_item && (hp > 0 || mp > 0) {
            if !changed {
                self.vmc.item_script_failed = true;
                self.toast("体力真气已满，无需使用", "體力真氣已滿，無需使用", "HP and MP are already full");
            } else {
                self.emit(HostCmd::PlaySfx(138));
                let mut parts = Vec::new();
                if hp_gain > 0 {
                    parts.push(format!("{} +{hp_gain}", self.world.t3("体力", "體力", "HP")));
                }
                if mp_gain > 0 {
                    parts.push(format!("{} +{mp_gain}", self.world.t3("真气", "真氣", "MP")));
                }
                if !parts.is_empty() {
                    self.emit(HostCmd::Toast(parts.join("  ")));
                }
            }
        }
    }

    // =====================================================================================

    /// SDLPAL `0x004C` (`PAL_MonsterChasePlayer`): a[0]=chase range (0 -> default 8),
    /// a[1]=speed (0 -> default 4), a[2]=floating.
    pub(super) fn monster_chase_step(&mut self, id: u16, ins: &Instr) {
        self.sync_obstacles(id);
        let a = ins.a;
        let lead = self.world.leader().clone();
        let range = if a[0] > 0 { a[0] } else { 8 };
        let speed = if a[1] > 0 { a[1] } else { 4 };
        let floating = a[2] != 0;
        let mult = if self.world.chase_alert_cycles > 0 {
            self.world.chase_alert_range.max(1)
        } else {
            1
        };
        let eff = range.saturating_mul(mult).min(128);
        let disabled = self.world.chase_disabled_ticks > 0;
        let frame_num = self.auto_frame_num;
        let (ex, ey, ed) = {
            let Some(e) = self.world.event(id) else { return };
            (e.x, e.y, e.direction)
        };
        // SDLPAL `script.c:346-354`: `PAL_MonsterChasePlayer` draws `RandomLong(0, 1) ? -1 : 1`
        // strictly when `dx == 0` or `dy == 0`.
        let lead_x = if lead.x == ex {
            ex + if self.world.rng.random_long(0, 1) != 0 { -1 } else { 1 }
        } else {
            lead.x
        };
        let lead_y = if lead.y == ey {
            ey + if self.world.rng.random_long(0, 1) != 0 { -1 } else { 1 }
        } else {
            lead.y
        };
        let base_grid = &self.base_grid;
        let scene_events = &self.world.events;
        let ev_range = self.world.scene_event_range(self.world.scene_id);
        let probe_blocked = |px: i32, py: i32| -> bool {
            if crate::npc_ai::is_world_blocked(base_grid, px, py) {
                return true;
            }
            // Exact SDLPAL `scene.c:625-630`: strict Manhattan diamond distance `< 16`.
            for eid in ev_range.clone() {
                if eid == id {
                    continue;
                }
                if let Some(ev) = scene_events.get(eid as usize - 1) {
                    if ev.state >= 2 && (ev.x - px).abs() + (ev.y - py).abs() * 2 < 16 {
                        return true;
                    }
                }
            }
            false
        };
        let nudge_blocked = |px: i32, py: i32| crate::npc_ai::is_world_blocked(base_grid, px, py);
        let res = crate::npc_ai::npc_monster_step_with(
            probe_blocked,
            nudge_blocked,
            ex,
            ey,
            ed as u8,
            true,
            lead_x,
            lead_y,
            eff * 32,
            speed,
            disabled,
            floating,
            frame_num,
            0,
        );
        if let Some(e) = self.world.event_mut(id) {
            e.direction = res.dir as i32;
            e.x = res.x;
            e.y = res.y;
            if res.animate {
                e.advance_frame(2);
            }
        }
    }

    /// Finalize any pure exit-walk-and-hide auto scripts (`npc_walk_to*` -> `event_set_state(-1, 0)`
    /// -> `end`) in the current scene right before a foreground `scene_change` leaves it (#179).
    /// This guarantees cutscene NPCs (e.g. Scene #3 `s_1cb2` Auntie Li `ev#57` & Ling'er `ev#69`)
    /// never remain visible mid-corridor with active proximity triggers on return.
    pub(super) fn flush_departing_exit_walks(&mut self) {
        let ids = self.world.current_event_ids();
        let mut to_hide = Vec::new();
        for id in ids {
            let Some(ev) = self.world.event(id) else { continue };
            if ev.state <= 0 || ev.auto.is_none() {
                continue;
            }
            let Some(blk) = self.prog.block(ev.auto.label) else { continue };
            let start = ev.auto.idx as usize;
            if start >= blk.len() {
                continue;
            }
            let mut saw_walk = false;
            let mut hides_self = false;
            let mut pure_exit = true;
            for ins in &blk[start..] {
                match opcode_name(ins.op) {
                    "npc_walk_to" | "npc_walk_to_slow" | "npc_walk_to_2" | "npc_walk_to_fast_2" => {
                        saw_walk = true;
                    }
                    "npc_set_dir_frame" | "event_set_dir_frame" | "wait_ticks" | "video_redraw" => {}
                    "event_set_state" if (ins.a[0] == -1 || ins.a[0] == 65535 || ins.a[0] == id as i32) && ins.a[1] == 0 => {
                        hides_self = true;
                    }
                    "end" => break,
                    _ => {
                        pure_exit = false;
                        break;
                    }
                }
            }
            if pure_exit && saw_walk && hides_self {
                to_hide.push(id);
            }
        }
        for id in to_hide {
            if let Some(ev) = self.world.event_mut(id) {
                ev.state = 0;
                ev.auto = ScriptPos::NONE;
            }
            self.clear_walk_state(id);
        }
    }

    /// Run every current-scene auto script once (SDLPAL `PAL_GameUpdate(TRUE)`, 10 Hz / `100 ms`).
    pub(crate) fn tick_auto_scripts(&mut self) {
        self.tick_auto_scripts_inner(true);
    }

    /// Run auto-scripts without updating `sVanishTime` / off-screen `sState` restores
    /// (SDLPAL `PAL_GameUpdate(FALSE)` during cutscene `wait_ticks` / `PAL_Delay`, `play.c:49-168`).
    pub(crate) fn tick_auto_scripts_no_trigger(&mut self) {
        self.tick_auto_scripts_inner(false);
    }

    fn tick_auto_scripts_inner(&mut self, run_triggers: bool) {
        if run_triggers {
            if self.world.chase_disabled_ticks > 0 {
                self.world.chase_disabled_ticks -= 1;
            }
            if self.world.chase_alert_cycles > 0 {
                self.world.chase_alert_cycles -= 1;
                if self.world.chase_alert_cycles == 0 {
                    self.world.chase_alert_range = 1;
                }
            }
        }
        let lead = self.world.leader().clone();
        let cam = crate::render::compute_camera(lead.x, lead.y, 320, 200);
        for id in self.world.current_event_ids() {
            let Some(ev) = self.world.event(id) else { continue };
            if run_triggers {
                let off_screen = ev.x < cam.cam_x
                    || ev.x > cam.cam_x + 320
                    || ev.y < cam.cam_y
                    || ev.y > cam.cam_y + 320;
                if ev.vanish_time < 0 {
                    // Authentic SDLPAL `play.c:87-94`: negative `sVanishTime` (`0x004B`) increments
                    // unconditionally toward 0 even on-screen, skipping auto-script and triggers.
                    if let Some(ev) = self.world.event_mut(id) {
                        ev.vanish_time += 1;
                    }
                    continue;
                }
                if ev.vanish_time > 0 {
                    if let Some(ev) = self.world.event_mut(id) {
                        if ev.state < 0 {
                            // Authentic SDLPAL `play.c:92`: decrement toward 0; respawn happens
                            // once `vanish_time == 0` AND off-screen below.
                            ev.vanish_time -= 1;
                        } else if ev.vanish_time > 1 || off_screen {
                            // Legacy compatibility when `vanish_time > 0` without negated `state`.
                            ev.vanish_time -= 1;
                        }
                    }
                    continue;
                }
                if ev.state < 0 {
                    // Authentic SDLPAL `play.c:96-106`: hidden event (`0x0052`) restores once off-screen.
                    if off_screen {
                        if let Some(ev) = self.world.event_mut(id) {
                            ev.state = ev.state.abs();
                            ev.current_frame = 0;
                        }
                    }
                    continue;
                }
            } else if ev.vanish_time != 0 || ev.state <= 0 {
                // SDLPAL `play.c:178`: `PAL_GameUpdate(FALSE)` skips vanish/state updates and only
                // runs auto-scripts for visible events with `sVanishTime == 0`.
                continue;
            }
            if ev.state > 0 && !ev.auto.is_none() {
                let start = ev.auto;
                self.exec_chain_sync(start, id, Caller::Auto(id));
                if self.loading_scene {
                    return;
                }
            }
            // Authentic SDLPAL `play.c:197-232`: if a solid visible NPC ends its step overlapping
            // the player (`|dx| + |dy|*2 <= 12`), nudge the player 1 half-tile in the first
            // unblocked direction starting from `(ev.direction + 1) % 4`.
            if self.fg.is_none() && !self.battle_active() {
                let lead_now = self.world.leader().clone();
                if let Some((ev_x, ev_y, ev_dir)) = self.world.event(id).and_then(|ev| {
                    if ev.state >= 2 && ev.vanish_time <= 0 && ev.sprite_id != 0 {
                        Some((ev.x, ev.y, ev.direction))
                    } else {
                        None
                    }
                }) {
                    if (ev_x - lead_now.x).abs() + (ev_y - lead_now.y).abs() * 2 <= 12 {
                        self.sync_obstacles(0);
                        let mut w_dir = (ev_dir + 1).rem_euclid(4) as u8;
                        for _ in 0..4 {
                            let (dx, dy) = STEP_DELTAS[w_dir as usize];
                            let (nx, ny) = (lead_now.x + dx, lead_now.y + dy);
                            let (hx, hy, hh) = crate::isometric::world_to_half_tile(nx, ny);
                            if nx >= 0 && ny >= 0 && !self.grid.is_party_blocked(hx, hy, hh) {
                                self.world.step_party_to(nx, ny, lead_now.dir);
                                for m in &mut self.world.party {
                                    m.frame = 0;
                                }
                                break;
                            }
                            w_dir = (w_dir + 1) & 3;
                        }
                    }
                }
            }
        }
        self.auto_frame_num = self.auto_frame_num.wrapping_add(1);
        self.sync_obstacles(0);
    }
}
