//! RPG & presentation VM opcodes: items, cash, roles, equipment, screen/FBP/RNG, shops, and battle scripts.

use super::*;

impl Game {
    #[allow(clippy::cognitive_complexity)]
    pub(super) fn step_rpg_opcode(&mut self, fr: &mut Frame, ins: &Instr, name: &str) -> Flow {
        let auto = fr.auto;
        let cur = fr.pos;
        let ev_id = fr.event_id;
        let caller = fr.caller;
        let goto = |l: LabelId| Flow::Goto(ScriptPos::new(l, 0));
        let a = ins.a;

        match name {
            "item_add" => {
                // SDLPAL 0x001F (`script.c:970-975`, `global.c:1094-1097`): `a[1] == 0` defaults
                // to 1, and `a[1]` is sign-extended as `i16` so negative counts remove items.
                if a[0] > 0 {
                    let raw = if ins.has & 2 != 0 { ins.s16(1) } else { 1 };
                    let count = if raw == 0 { 1 } else { raw };
                    self.world.add_item(a[0] as u16, count);
                }
                Flow::Next
            }
            "item_remove" => {
                // SDLPAL 0x0020: count defaults to 1 if 0; counts & removes from inventory first, then equipped slots.
                let item_id = a[0] as u16;
                let need = ins.arg_nz(1, 1).max(1);
                if self.world.item_count(item_id) < need {
                    if ins.lbl[2] != NO_LABEL {
                        return goto(ins.lbl[2]);
                    }
                    // When no else-jump is given, still remove whatever copies exist.
                    let avail = self.world.item_count(item_id);
                    if avail > 0 {
                        let unequipped = self.world.remove_item_including_equipped(item_id, avail);
                        for (rid, _eq_id) in unequipped {
                            self.recompute_equip_effects(rid);
                        }
                    }
                } else {
                    let unequipped = self.world.remove_item_including_equipped(item_id, need);
                    for (rid, _eq_id) in unequipped {
                        self.recompute_equip_effects(rid);
                    }
                }
                Flow::Next
            }
            "branch_if_item_less" => {
                // SDLPAL 0x0058 (`script.c:1859-1868`, `global.c:1174-1209`): counts inventory only (not equipped).
                let count = self.world.inventory.get(&(a[0] as u16)).copied().unwrap_or(0);
                if count < ins.arg_or(1, 1) && ins.lbl[2] != NO_LABEL {
                    return goto(ins.lbl[2]);
                }
                Flow::Next
            }
            "cash_add" => {
                let amt = ins.s16(0);
                if amt < 0 && (self.world.cash as i64 + amt as i64) < 0 {
                    if ins.lbl[1] != NO_LABEL {
                        return goto(ins.lbl[1]);
                    }
                    // SDLPAL 0x001E (`script.c:956-963`): `rgwOperand[1] == 0` jumps to 0 and ends the script.
                    return Flow::End(false);
                } else {
                    self.world.add_cash(amt);
                    if amt > 0 && !auto && self.battle.is_none() {
                        let s = if self.world.lang.is_en() {
                            format!("Obtained {amt} Wen")
                        } else {
                            format!("{}{amt} 文钱", self.world.t("获得金钱：", "獲得金錢："))
                        };
                        self.emit(HostCmd::Toast(s));
                    }
                }
                Flow::Next
            }
            "cash_halve" => {
                self.world.halve_cash();
                Flow::Next
            }
            "party_heal_hp" | "party_heal_mp" | "party_heal_hp_mp" => {
                let all = a[0] != 0 || (self.vmc.using_item && self.vmc.target_item_all);
                let hp = if ins.argc >= 2 { ins.s16(1) } else { (ins.arg_nz(0, 9999) as u16) as i16 as i32 };
                match name {
                    "party_heal_hp" => self.apply_role_heal(all, hp, 0),
                    "party_heal_mp" => self.apply_role_heal(all, 0, hp),
                    _ => {
                        let mp = if ins.argc >= 3 && a[2] != 0 { ins.s16(2) } else { hp };
                        self.apply_role_heal(all, hp, mp);
                    }
                }
                Flow::Next
            }
            "role_revive" => {
                let all = a[0] != 0 || (self.vmc.using_item && self.vmc.target_item_all);
                let tenths = ins.arg_nz(1, 10).clamp(1, 10);
                let ids = if all { self.world.party_role_ids() } else { vec![self.item_or_leader_role()] };
                let mut revived = false;
                for rid in ids {
                    let did_revive = self
                        .world
                        .roles
                        .get_mut(rid)
                        .map(|r| r.revive(tenths))
                        .unwrap_or(false);
                    if did_revive {
                        // SDLPAL `script.c:1071-1075, 1091-1095`: cure poisons <= level 3 and clear
                        // non-equipment statuses (<= 999) on revive.
                        self.world.cure_role_poisons_by_level(&self.data, rid, 3);
                        if let Some(r) = self.world.roles.get_mut(rid) {
                            r.clear_status(0xFFFF);
                        }
                        revived = true;
                    }
                }
                if self.vmc.using_item && !revived {
                    self.vmc.item_script_failed = true;
                }
                Flow::Next
            }
            "player_halve_hp" | "player_kill_instant" => {
                let rid = self.item_or_leader_role();
                if let Some(r) = self.world.roles.get_mut(rid) {
                    if name == "player_halve_hp" {
                        r.halve_hp();
                    } else {
                        r.hp = 0;
                    }
                }
                Flow::Next
            }
            "role_add_attr" | "role_set_attr" => {
                let rid = self.role_from_raw(a[2]);
                let val = ins.s16(1);
                if let Some(r) = self.world.roles.get_mut(rid) {
                    r.apply_attr(a[0], val, name == "role_set_attr");
                }
                Flow::Next
            }
            "role_learn_magic" => {
                // SDLPAL 0x0055 (`global.c:2126`): enforce `MAX_PLAYER_MAGICS` (32) cap.
                const MAX_PLAYER_MAGICS: usize = 32;
                let (mag, raw) = if a[0] >= 61 { (a[0], a[1]) } else { (a[1], a[0]) };
                let rid = self.role_from_raw(raw);
                let mag = mag as u16;
                let mut learned_name = None;
                if let Some(r) = self.world.roles.get_mut(rid) {
                    if mag > 0 && r.magics.len() < MAX_PLAYER_MAGICS && !r.magics.contains(&mag) {
                        r.magics.push(mag);
                        if let Some(m) = self.data.magics.get(&mag) {
                            if !auto && a[2] <= 0 {
                                learned_name = Some((r.name.clone(), r.name_hant.clone(), m.name.clone(), m.name_hant.clone()));
                            }
                        }
                    }
                }
                if let Some((rn, rnh, mn, mnh)) = learned_name {
                    let s = format!(
                        "{} {}「{}」！",
                        self.world.t(&rn, &rnh),
                        self.world.t3("领悟了仙术", "領悟了仙術", "learned"),
                        self.world.t(&mn, &mnh)
                    );
                    self.emit(HostCmd::Toast(s));
                }
                Flow::Next
            }
            "role_level_up" => {
                let rid = if ins.argc >= 2 {
                    if a[0] == 0 { self.world.leader_role() as usize } else { (a[0] - 1).max(0) as usize }
                } else {
                    self.item_or_leader_role()
                };
                let gain = if ins.argc >= 2 { ins.arg_nz(1, 1) } else { ins.arg_nz(0, 1) }.max(1);
                // SDLPAL 0x008D (`script.c:2593-2598`, `global.c:2347-2409`): `PAL_PlayerLevelUp`
                // does NOT refill HP/MP (unlike battle level-ups) and resets `exp = 0`.
                let saved_hp_mp = self.world.roles.get(rid).map(|r| (r.hp, r.mp));
                self.world.apply_level_up(&self.data, rid, gain, true);
                if let (Some(r), Some((hp, mp))) = (self.world.roles.get_mut(rid), saved_hp_mp) {
                    r.hp = hp.min(r.max_hp);
                    r.mp = mp.min(r.max_mp);
                    r.exp = 0;
                }
                Flow::Next
            }
            "screen_wave" => {
                let v = ins.s16(0);
                self.world.screen_wave = if v > 200 { 0 } else { v.max(0) };
                Flow::Next
            }
            "camera_shake" => {
                // SDLPAL 0x0035 (`script.c:1521-1535`): `a[0] == 0` stops screen shake.
                if a[0] == 0 {
                    self.world.view.shake_ticks = 0;
                    self.world.view.shake_level = 0;
                } else {
                    self.world.view.shake_ticks = a[0].clamp(1, 90);
                    self.world.view.shake_level = ins.arg_nz(1, 4).max(1);
                }
                Flow::Next
            }
            "camera_pan" => {
                // Exact 1995 DOS PAL `0x007F` (MoveViewport) semantics (#138):
                // - `(0, 0)` (no args): reset camera back onto the party.
                // - `a[2] == 0xFFFF`: snap directly to tile `(a[0], a[1])`.
                // - `a[2] == 0`: instant relative pixel offset `(s16(a0), s16(a1))`.
                // - `a[2] > 0`: smoothly pan by `(s16(a0), s16(a1))` per step for `a[2]` steps.
                let (dx, dy) = (ins.s16(0), ins.s16(1));
                let mode = a[2];
                if dx == 0 && dy == 0 {
                    self.world.view.cam_override = None;
                    Flow::Next
                } else if mode == 0xFFFF || mode < 0 {
                    let tx = (a[0] * 32 - 160).clamp(0, 2048 - 320);
                    let ty = (a[1] * 16 - 112).clamp(0, 2048 - 200);
                    self.world.view.cam_override = Some((tx, ty));
                    Flow::Next
                } else if mode == 0 || auto {
                    let steps = mode.max(1).min(256);
                    let lead = self.world.leader();
                    let (cx, cy) = self.world.view.cam_override.unwrap_or((lead.x - 160, lead.y - 112));
                    self.world.view.cam_override = Some((
                        (cx + dx * steps).clamp(0, 2048 - 320),
                        (cy + dy * steps).clamp(0, 2048 - 200),
                    ));
                    Flow::Next
                } else {
                    let steps = mode.clamp(1, 256);
                    // Authentic SDLPAL `0x007F` (`script.c:2331-2377`): `do { ... } while (++i < steps)`
                    // applies the first pan step + `PAL_GameUpdate(FALSE)` immediately before the first
                    // 100 ms `FRAME_TIME` delay.
                    let lead = self.world.leader();
                    let (cx, cy) = self.world.view.cam_override.unwrap_or((lead.x - 160, lead.y - 112));
                    self.world.view.cam_override = Some((
                        (cx + dx).clamp(0, 2048 - 320),
                        (cy + dy).clamp(0, 2048 - 200),
                    ));
                    self.tick_auto_scripts();
                    let mut q = VecDeque::new();
                    for _ in 1..steps {
                        q.push_back(Tl::Sleep(5));
                        q.push_back(Tl::CamPanStep(dx, dy));
                        q.push_back(Tl::AutoTick);
                    }
                    q.push_back(Tl::Sleep(5));
                    Flow::Wait(Wait::Timeline(q))
                }
            }
            "palette_time_of_day" => {
                // SDLPAL 0x0053 (`script.c:1802-1807`): unconditionally switch to day palette (`fNightPalette = FALSE`).
                self.world.night_palette = false;
                Flow::Next
            }
            "palette_toggle_day_night" => {
                self.world.night_palette = !self.world.night_palette;
                Flow::Next
            }
            "screen_fade_out" => {
                if auto {
                    return Flow::Next;
                }
                // SDLPAL `PAL_FadeOut(iDelay=1)` (`palette.c:160-189`): 600 ms (30 ticks at 20 ms/tick),
                // ramping `j` from 60 down to 0 with brightness `j / 64.0`, then snapping to black.
                let mut q = VecDeque::with_capacity(64);
                for k in 0..30 {
                    let j = (60 - k * 2) as f32;
                    q.push_back(Tl::Alpha(1.0 - j / 64.0));
                    q.push_back(Tl::Sleep(1));
                }
                q.push_back(Tl::Alpha(1.0));
                q.push_back(Tl::NeedFadeIn(true));
                Flow::Wait(Wait::Timeline(q))
            }
            "screen_fade_in" => {
                if auto {
                    return Flow::Next;
                }
                let mut q = VecDeque::from([Tl::NeedFadeIn(false)]);
                q.extend(fade_in_steps(self.vmc.fade_phase_snapped));
                Flow::Wait(Wait::Timeline(q))
            }
            "screen_fade_to_scene" => {
                // Authentic SDLPAL 0x0073 (`VIDEO_BackupScreen` + `PAL_MakeScene` + `VIDEO_FadeScreen`):
                // when the screen is visible, cross-fade smoothly from the backed-up pre-change frame
                // to the updated scene (e.g. smashing Asura statues in Scene #17 with 破天锤, #6);
                // when currently faded to black, fade in from black.
                if auto {
                    return Flow::Next;
                }
                let mut q = VecDeque::from([Tl::NeedFadeIn(false)]);
                if self.world.view.fade_alpha < 0.1 {
                    // SDLPAL `VIDEO_FadeScreen` (`video.c:1572-1586`): 12 * 6 * (wSpeed + 1) * 10 ms
                    // = 3 * (wSpeed + 1) ticks (at 20 ms/tick) per 1/12 alpha step.
                    let speed = ins.arg_or(0, 0).clamp(0, 8) as u32;
                    let ticks_per_step = ((speed + 1) * 3).clamp(1, 30);
                    q.push_back(Tl::CrossfadeStart);
                    for i in 1..=12 {
                        let alpha = (12 - i) as f32 / 12.0;
                        q.push_back(Tl::Sleep(ticks_per_step));
                        q.push_back(Tl::CrossfadeAlpha(alpha));
                    }
                } else {
                    q.extend(fade_in_steps(self.vmc.fade_phase_snapped));
                }
                Flow::Wait(Wait::Timeline(q))
            }
            "screen_fade_step" => {
                // SDLPAL `0x0093` -> `PAL_SceneFade(wNumPalette, fNightPalette, (SHORT)a[0])`
                // (`palette.c:265-386`).
                if auto {
                    return Flow::Next;
                }
                let mut step = ins.s16(0) as i32;
                if step == 0 {
                    step = 1;
                }
                let mut q = VecDeque::new();
                if step < 0 {
                    let mut i = 63i32;
                    while i >= 0 {
                        q.push_back(Tl::AutoTick);
                        q.push_back(Tl::Alpha(1.0 - (i as f32) / 64.0));
                        q.push_back(Tl::Sleep(5));
                        i += step;
                    }
                    q.push_back(Tl::Alpha(1.0));
                    q.push_back(Tl::NeedFadeIn(true));
                } else {
                    q.push_back(Tl::NeedFadeIn(false));
                    let mut i = 0i32;
                    while i < 64 {
                        q.push_back(Tl::AutoTick);
                        q.push_back(Tl::Alpha(1.0 - (i as f32) / 64.0));
                        q.push_back(Tl::Sleep(5));
                        i += step;
                    }
                    q.push_back(Tl::Alpha(0.0));
                }
                Flow::Wait(Wait::Timeline(q))
            }
            "screen_fade_red" => {
                if auto {
                    return Flow::Next;
                }
                Flow::Wait(Wait::Timeline(VecDeque::from([
                    Tl::Color([0x9b, 0x11, 0x1e]),
                    Tl::Alpha(0.65),
                    Tl::Sleep(ms_to_ticks(180)),
                    Tl::Alpha(0.0),
                    Tl::Color([0, 0, 0]),
                ])))
            }
            "fbp_fade_show" | "fbp_scroll" | "fbp_show_with_npc" => {
                let id = ins.arg_or(0, -1);
                if id == 0xFFFF || id < 0 {
                    self.world.view.active_fbp = -1;
                } else {
                    self.world.view.active_fbp = id;
                    self.world.view.fade_alpha = 0.0;
                    self.vmc.need_fade_in = false;
                }
                Flow::Next
            }
            "screen_restore" => {
                // Legacy renderer: restore the FBP picture captured by `screen_backup`.
                let v = &mut self.world.view;
                v.active_fbp = if v.screen_backed_up { v.backed_fbp } else { -1 };
                v.screen_backed_up = false;
                v.backed_fbp = -1;
                Flow::Next
            }
            "rng_set" => {
                self.world.view.rng_id = a[0];
                Flow::Next
            }
            "rng_play" => {
                if auto {
                    return Flow::Next;
                }
                self.world.view.fade_alpha = 0.0;
                self.vmc.need_fade_in = false;
                let id = self.world.view.rng_id;
                // SDLPAL 0x0037 (`script.c:1544-1552`): default speed is 16 fps when operand 2 is 0.
                self.emit(HostCmd::PlayRng { id, start: a[0], end: a[1], speed: ins.arg_nz(2, 16) });
                Flow::Wait(Wait::Host)
            }
            "shop_open" => {
                if auto {
                    return Flow::Next;
                }
                self.emit(HostCmd::OpenShop(a[0]));
                Flow::Wait(Wait::Modal)
            }
            "pawnshop_open" => {
                if auto {
                    return Flow::Next;
                }
                self.emit(HostCmd::OpenPawnshop);
                Flow::Wait(Wait::Modal)
            }
            "battle_start" => {
                if auto {
                    return Flow::Next;
                }
                let prev_music = self.world.music_track;
                self.battle_begin(a[0], ins.lbl[2] != NO_LABEL);
                Flow::Wait(Wait::Battle { on_defeat: ins.lbl[1], on_flee: ins.lbl[2], prev_music })
            }
            "branch_if_event_state_eq" => {
                let hit = self.resolve_event(a[0], ev_id).map(|id| self.world.event(id).unwrap().state == a[1]).unwrap_or(false);
                if hit {
                    if ins.lbl[2] != NO_LABEL {
                        goto(ins.lbl[2])
                    } else {
                        Flow::End(true)
                    }
                } else {
                    Flow::Next
                }
            }
            "branch_if_scene_eq" => {
                if self.world.scene_id as i32 == a[0] && ins.lbl[1] != NO_LABEL { goto(ins.lbl[1]) } else { Flow::Next }
            }
            "branch_if_role_in_party" => {
                // SDLPAL 0x0079: compares against DOS PLAYERROLES.rgwName WORD.DAT IDs.
                // Actual DATA.MKF #3 table is [36, 37, 38, 40, 39, 41] — A-Nu (39) is role 4
                // and Empress Wu (40) is role 3 (NOT strictly linear raw - 36).
                // Keep 1..=6 fallback for custom mods.
                let raw = a[0];
                let want = match raw {
                    36 => 0, // 李逍遥
                    37 => 1, // 赵灵儿
                    38 => 2, // 林月如
                    39 => 4, // 阿奴
                    40 => 3, // 巫后
                    41 => 5, // 盖罗娇
                    1..=6 => raw - 1,
                    _ => -1,
                };
                let present = want >= 0 && self.world.party.iter().any(|p| p.role_id as i32 == want);
                if present && ins.lbl[1] != NO_LABEL { goto(ins.lbl[1]) } else { Flow::Next }
            }
            "branch_if_not_full_hp" => {
                // SDLPAL 0x0074 (`script.c:2149-2162`): always checks the entire active party.
                let not_full = self
                    .world
                    .party_role_ids()
                    .into_iter()
                    .filter_map(|i| self.world.roles.get(i))
                    .any(|r| r.hp < r.max_hp);
                if not_full && ins.lbl[0] != NO_LABEL { goto(ins.lbl[0]) } else { Flow::Next }
            }
            "place_item_at_player" => {
                let id = a[0].clamp(0, u16::MAX as i32) as u16;
                let mut placed = false;
                if self.world.event(id).is_some() && self.world.is_event_in_current_scene(id) {
                    let lead = self.world.leader().clone();
                    let (dx, dy) = STEP_DELTAS[(lead.dir & 3) as usize];
                    self.sync_obstacles(0);
                    if !is_world_blocked(&self.grid, lead.x + dx, lead.y + dy) {
                        let e = self.world.event_mut(id).unwrap();
                        e.x = lead.x + dx;
                        e.y = lead.y + dy;
                        e.state = a[1];
                        self.sync_obstacles(0);
                        placed = true;
                    }
                }
                if !placed {
                    if ins.lbl[2] != NO_LABEL {
                        return goto(ins.lbl[2]);
                    }
                    self.vmc.item_script_failed = true;
                }
                Flow::Next
            }
            "branch_if_not_facing_event" => {
                let id = a[0].clamp(0, u16::MAX as i32) as u16;
                let extra = a[1];
                let mut matched = false;
                let active = self
                    .world
                    .event(id)
                    .map(|e| e.state > 0 && e.vanish_time <= 0)
                    .unwrap_or(false)
                    && self.world.is_event_in_current_scene(id);
                if active {
                    let lead = self.world.leader().clone();
                    let e = self.world.event(id).unwrap().clone();
                    let (dx, dy) = STEP_DELTAS[(lead.dir & 3) as usize];
                    let probe = (e.x - (lead.x + dx)).abs() + (e.y - (lead.y + dy)).abs() * 2;
                    if probe < extra * 32 + 16 {
                        matched = true;
                    } else if (e.x - lead.x).abs() + (e.y - lead.y).abs() * 2 <= (extra + 1) * 32 + 16 {
                        self.world.leader_mut().dir = direction_between(lead.x, lead.y, e.x, e.y);
                        matched = true;
                    }
                }
                if matched {
                    if extra > 0 {
                        self.vmc.pending_item_triggered_event = id;
                    }
                    Flow::Next
                } else {
                    // SDLPAL 0x0081 (`script.c`): on miss, sets sticky `g_fScriptSuccess = FALSE`
                    // and never resets it to TRUE on a later chained match. Keep this SDLPAL-faithful
                    // so consumable item semantics match DOS PAL (#234).
                    self.vmc.item_script_failed = true;
                    if ins.lbl[2] != NO_LABEL {
                        goto(ins.lbl[2])
                    } else {
                        Flow::Next
                    }
                }
            }
            "role_set_attr_equip" => {
                let val = ins.s16(2);
                for rid in self.target_roles(false, 0) {
                    self.world.roles[rid].equip_effects.insert((a[0], a[1]), val);
                }
                Flow::Next
            }
            "equip_item" => {
                let s = a[0] - 11;
                let slot = if (0..6).contains(&s) { s as usize } else { 5 };
                let new_item = a[1] as u16;
                let targets = self.target_roles(false, 0);
                for rid in targets {
                    let old = self.world.roles[rid].equipment[slot];
                    if old != new_item {
                        self.world.roles[rid].equipment[slot] = new_item;
                        if new_item > 0 {
                            self.world.remove_item(new_item, 1);
                        }
                        if old > 0 {
                            self.world.add_item(old, 1);
                        }
                    }
                    self.recompute_equip_effects(rid);
                }
                Flow::Next
            }
            "role_unequip" => {
                // SDLPAL 0x0023: a[0] is 0-based player role ID (0=Xiaoyao, 1=Ling'er, 2=Yueru, ...).
                let code = a[1];
                let slots: Vec<usize> = if code == 0 {
                    (0..6).collect()
                } else {
                    let s = if code >= 11 { code - 11 } else { code - 1 };
                    if (0..6).contains(&s) { vec![s as usize] } else { Vec::new() }
                };
                let rid = a[0].max(0) as usize;
                if rid < self.world.roles.len() {
                    for &s in &slots {
                        let prev = self.world.roles[rid].equipment[s];
                        if prev > 0 {
                            self.world.roles[rid].equipment[s] = 0;
                            self.world.add_item(prev, 1);
                        }
                    }
                    self.recompute_equip_effects(rid);
                }
                Flow::Next
            }
            "branch_if_not_equipped" => {
                let item = a[0] as u16;
                let min = ins.arg_nz(1, 1).max(1);
                let count = self
                    .world
                    .party
                    .iter()
                    .filter_map(|p| self.world.roles.get(p.role_id as usize))
                    .filter(|r| r.equipment.contains(&item))
                    .count() as i32;
                if count < min && ins.lbl[2] != NO_LABEL { goto(ins.lbl[2]) } else { Flow::Next }
            }
            "role_boost_attr_pct" => {
                // SDLPAL 0x0030 (`script.c:1406-1427`): respect `a[2]` role operand and write to
                // temporary `kBodyPartExtra` slot.
                let pct = ins.s16(1);
                let targets = if a[2] == 0 {
                    self.target_roles(false, 0)
                } else {
                    vec![(a[2] - 1).max(0) as usize]
                };
                for rid in targets {
                    if let Some(r) = self.world.roles.get_mut(rid) {
                        r.boost_attr_pct(a[0], pct);
                    }
                }
                Flow::Next
            }
            "role_forget_magic" => {
                // SDLPAL 0x0056 (`script.c:1832-1846`): honor `a[1]` role operand (0 = target/leader, >0 = 1-based role).
                for rid in self.target_roles(false, a[1]) {
                    self.world.roles[rid].magics.retain(|&m| m as i32 != a[0]);
                }
                Flow::Next
            }
            "role_apply_poison" | "role_cure_poison_id" => {
                let pid = a[1] as u16;
                let is_beneficial_lv99 = self
                    .data
                    .poisons
                    .get(&pid)
                    .map(|p| p.poison_level >= 99)
                    .unwrap_or_else(|| matches!(pid, 563 | 564));
                for rid in self.target_roles(a[0] != 0, 0) {
                    if name == "role_apply_poison" {
                        // SDLPAL 0x0029 (`script.c:1257-1285`): check `RandomLong(1, 100) > poison_resist`
                        // (bypassing only for level-99 beneficial equipment regen poisons like 寿葫芦).
                        let p_res = self.world.roles[rid].poison_resist();
                        let resists = !is_beneficial_lv99 && self.world.rng.random_long(1, 100) <= p_res;
                        if !resists {
                            let r = &mut self.world.roles[rid];
                            if pid > 0 && !r.poisons.contains(&pid) {
                                r.apply_poison(pid);
                                self.world.hero_poison_pos.remove(&(rid, pid));
                            }
                        }
                    } else {
                        let r = &mut self.world.roles[rid];
                        r.cure_poison(pid);
                        if pid == 0xFFFF {
                            self.world.hero_poison_pos.retain(|&(role, _), _| role != rid);
                        } else {
                            self.world.hero_poison_pos.remove(&(rid, pid));
                        }
                    }
                }
                Flow::Next
            }
            "role_cure_poison_level" => {
                let max_lv = a[1];
                for rid in self.target_roles(a[0] != 0, 0) {
                    let mut cured = Vec::new();
                    self.world.roles[rid].poisons.retain(|&pid| {
                        let lv = self.data.poisons.get(&pid).map(|p| p.poison_level).unwrap_or(1);
                        let keep = lv > max_lv;
                        if !keep {
                            cured.push(pid);
                        }
                        keep
                    });
                    for pid in cured {
                        self.world.hero_poison_pos.remove(&(rid, pid));
                    }
                }
                Flow::Next
            }
            "branch_if_not_poisoned" => {
                let has = self.target_roles(false, 0).iter().any(|&r| self.world.roles[r].poisons.contains(&(a[0] as u16)));
                if !has && ins.lbl[1] != NO_LABEL { goto(ins.lbl[1]) } else { Flow::Next }
            }
            "branch_if_no_poison_any" => {
                // SDLPAL 0x0061 (`script.c:1957-1965`, `global.c:1669-1675`): ignore level >= 99
                // beneficial equipment poisons (e.g. 寿葫芦 563/564).
                let has = self.target_roles(false, 0).iter().any(|&r| {
                    self.world.roles[r].poisons.iter().any(|&pid| {
                        let lv = self
                            .data
                            .poisons
                            .get(&pid)
                            .map(|p| p.poison_level)
                            .unwrap_or_else(|| if matches!(pid, 563 | 564) { 99 } else { 1 });
                        lv < 99
                    })
                });
                if !has && ins.lbl[0] != NO_LABEL { goto(ins.lbl[0]) } else { Flow::Next }
            }
            "role_set_status" => {
                let turns = ins.arg_nz(1, 1);
                let mut ok = true;
                for rid in self.target_roles(false, 0) {
                    ok &= self.world.roles[rid].set_status_sdlpal(a[0] as u16, turns);
                }
                if !ok {
                    self.vmc.item_script_failed = true;
                }
                Flow::Next
            }
            "role_clear_status" => {
                for rid in self.target_roles(false, 0) {
                    self.world.roles[rid].clear_status(a[0] as u16);
                }
                Flow::Next
            }
            "enemy_damage" => {
                let dmg = ins.s16(1).max(0);
                let t = self.target_enemies(a[0] != 0);
                if let Some(b) = &mut self.battle {
                    for i in t {
                        b.enemies[i].hp = (b.enemies[i].hp - dmg).max(0);
                    }
                }
                Flow::Next
            }
            "enemy_kill_instant" => {
                let t = self.target_enemies(false);
                if let Some(b) = &mut self.battle {
                    for i in t {
                        if !b.enemies[i].is_boss {
                            b.enemies[i].hp = 0;
                        }
                    }
                }
                Flow::Next
            }
            "enemy_halve_hp" => {
                // SDLPAL 0x005B: a[0] is max damage cap (`min(hp/2 + 1, cap)`), not a max_hp gate.
                let cap = if a[0] > 0 { a[0] } else { i32::MAX };
                let t = self.target_enemies(false);
                if let Some(b) = &mut self.battle {
                    for i in t {
                        let e = &mut b.enemies[i];
                        if e.hp > 0 && !e.is_boss {
                            let dmg = (e.hp / 2 + 1).min(cap);
                            e.hp = (e.hp - dmg).max(0);
                        }
                    }
                }
                Flow::Next
            }
            "drain_hp_from_enemy" => {
                // SDLPAL 0x0039 (`script.c:1573-1586`): deduct `dmg` from target enemy and heal
                // caster by the full `dmg` amount (not capped by enemy's remaining HP).
                let dmg = ins.s16(0).max(0);
                let t = self.target_enemies(false);
                if let Some(b) = &mut self.battle {
                    for i in t {
                        b.enemies[i].hp = (b.enemies[i].hp - dmg).max(0);
                    }
                }
                if dmg > 0 {
                    self.apply_role_heal(false, dmg, 0);
                }
                Flow::Next
            }
            "enemy_apply_poison" | "enemy_cure_poison" => {
                let t = self.target_enemies(a[0] != 0);
                let pid = a[1] as u16;
                if self.battle.is_some() {
                    for i in t {
                        if name == "enemy_apply_poison" {
                            // SDLPAL 0x0028 (`script.c:1193,1228`): `RandomLong(0, 9) >= wResistanceToSorcery`.
                            let res = self.battle.as_ref().unwrap().enemies[i].resist_sorcery;
                            if self.world.rng.random_long(0, 9) >= res {
                                let e = &mut self.battle.as_mut().unwrap().enemies[i];
                                if pid > 0 && !e.poisons.contains(&pid) {
                                    e.poisons.push(pid);
                                    e.poison_pos.remove(&pid);
                                }
                            }
                        } else {
                            let e = &mut self.battle.as_mut().unwrap().enemies[i];
                            e.poisons.retain(|&p| p != pid);
                            e.poison_pos.remove(&pid);
                        }
                    }
                }
                Flow::Next
            }
            "enemy_set_status" => {
                let t = self.target_enemies(false);
                let turns = ins.arg_nz(1, 1);
                let mut applied = false;
                if self.battle.is_some() {
                    for i in t {
                        // SDLPAL 0x002E (`script.c:1389`): `RandomLong(0, 9) > wResistanceToSorcery`.
                        let res = self.battle.as_ref().unwrap().enemies[i].resist_sorcery;
                        if self.world.rng.random_long(0, 9) > res {
                            self.battle.as_mut().unwrap().enemies[i]
                                .statuses
                                .insert(a[0] as u16, turns);
                            applied = true;
                        }
                    }
                }
                let fail_lbl = if ins.lbl[2] != NO_LABEL {
                    ins.lbl[2]
                } else if a[2] > 0 {
                    self.prog.label_id(&format!("s_{:04x}", a[2] as u16)).unwrap_or(NO_LABEL)
                } else {
                    NO_LABEL
                };
                if !applied && fail_lbl != NO_LABEL { goto(fail_lbl) } else { Flow::Next }
            }
            "branch_if_enemy_not_poisoned" => {
                let t = self.target_enemies(false);
                let has = self.battle.as_ref().map(|b| t.iter().any(|&i| b.enemies[i].poisons.contains(&(a[0] as u16)))).unwrap_or(false);
                if !has {
                    return if ins.lbl[1] != NO_LABEL { goto(ins.lbl[1]) } else { Flow::End(true) };
                }
                Flow::Next
            }
            "branch_if_enemy_hp_gt" => {
                let t = self.target_enemies(false);
                let hit = match (&self.battle, t.first()) {
                    (Some(b), Some(&i)) => b.enemies[i].hp as f64 > (b.enemies[i].max_hp as f64 * a[0] as f64) / 100.0,
                    _ => false,
                };
                if hit && ins.lbl[1] != NO_LABEL { goto(ins.lbl[1]) } else { Flow::Next }
            }
            "branch_if_enemy_not_alone" => {
                // SDLPAL 0x0091: jump only if acting enemy is NOT the first alive enemy of its enemy_id.
                let cur_idx = self.target_enemies(false).first().copied();
                let not_first = self
                    .battle
                    .as_ref()
                    .and_then(|b| {
                        let cur_idx = cur_idx?;
                        let cur_eid = b.enemies.get(cur_idx)?.enemy_id;
                        let first_same = b.enemies.iter().position(|e| e.hp > 0 && e.enemy_id == cur_eid)?;
                        Some(first_same != cur_idx)
                    })
                    .unwrap_or(false);
                if not_first {
                    return if ins.lbl[0] != NO_LABEL { goto(ins.lbl[0]) } else { Flow::End(true) };
                }
                Flow::Next
            }
            "branch_if_enemy_turn" => {
                let turn = self.battle.as_ref().map(|b| b.is_enemy_turn).unwrap_or(false);
                if turn {
                    if ins.lbl[0] != NO_LABEL {
                        goto(ins.lbl[0])
                    } else {
                        Flow::End(true)
                    }
                } else {
                    Flow::Next
                }
            }
            "enemy_set_magic" => {
                // SDLPAL 0x0067 (`script.c:2016-2023`): persist `magic_id` (keeping `0xFFFF` as
                // "do nothing") and `magic_rate` (`0 -> 10`).
                let t = self.target_enemies(false);
                if let (Some(b), Some(&i)) = (&mut self.battle, t.first()) {
                    b.enemies[i].magic_id = a[0] as u16;
                    b.enemies[i].magic_rate = if a[1] == 0 { 10 } else { a[1] };
                }
                Flow::Next
            }
            "enemy_summon" => {
                // SDLPAL 0x009E: a[0] == 0 or 0xFFFF summons self; a[1] is count (default 1).
                let self_idx = self.target_enemies(false).first().copied();
                let eid = if a[0] == 0 || a[0] == 0xFFFF {
                    self.battle
                        .as_ref()
                        .and_then(|b| b.enemies.get(self_idx?))
                        .map(|e| e.enemy_id)
                        .unwrap_or(0)
                } else {
                    self.data.resolve_enemy_id(a[0])
                };
                let count = ins.arg_nz(1, 1).clamp(1, 4);
                let mut summoned = 0;
                if eid > 0 {
                    for _ in 0..count {
                        if self.battle_summon_inner(eid, true).is_some() {
                            summoned += 1;
                        }
                    }
                }
                if summoned == 0 && ins.lbl[2] != NO_LABEL {
                    goto(ins.lbl[2])
                } else {
                    Flow::Next
                }
            }
            "enemy_clone" => {
                // SDLPAL 0x009C: requires alive == 1 && hp > 1, and splits HP between original and clones.
                let (alive, src_opt) = self
                    .battle
                    .as_ref()
                    .map(|b| {
                        let alive = b.enemies.iter().filter(|e| e.hp > 0).count();
                        let src = self.target_enemies(false).first().copied();
                        (alive, src)
                    })
                    .unwrap_or((0, None));
                let can_clone = alive == 1
                    && src_opt
                        .and_then(|i| self.battle.as_ref()?.enemies.get(i))
                        .map(|e| e.hp > 1)
                        .unwrap_or(false);
                let cloned = if can_clone {
                    src_opt.and_then(|i| {
                        let id = self.battle.as_ref()?.enemies.get(i)?.enemy_id.max(1);
                        self.battle_summon_inner(id, false).map(|slot| (i, slot))
                    })
                } else {
                    None
                };
                match cloned {
                    Some((i, slot)) => {
                        if let Some(b) = self.battle.as_mut() {
                            if i < b.enemies.len() && slot < b.enemies.len() {
                                let split_hp = ((b.enemies[i].hp + 1) / 2).max(1);
                                let max = b.enemies[i].max_hp;
                                b.enemies[i].hp = split_hp;
                                b.enemies[slot].hp = split_hp;
                                b.enemies[slot].max_hp = max;
                            }
                        }
                        Flow::Next
                    }
                    None if ins.lbl[1] != NO_LABEL => goto(ins.lbl[1]),
                    None if ins.lbl[0] != NO_LABEL => goto(ins.lbl[0]),
                    None => Flow::Next,
                }
            }
            "enemy_morph" => {
                // SDLPAL 0x009F (`script.c:2956-2981`): only morph when party not hidden and enemy
                // is not Sleep/Paralyzed/Confused; preserve `old.hp` verbatim.
                let t = self.target_enemies(false).first().copied();
                let eid = self.data.resolve_enemy_id(a[0]);
                let can_morph = self
                    .battle
                    .as_ref()
                    .and_then(|b| {
                        let i = t?;
                        let e = b.enemies.get(i)?;
                        let blocked = b.party_hidden_turns > 0
                            || e.statuses.get(&0).copied().unwrap_or(0) > 0
                            || e.statuses.get(&1).copied().unwrap_or(0) > 0
                            || e.statuses.get(&2).copied().unwrap_or(0) > 0;
                        Some(!blocked)
                    })
                    .unwrap_or(false);
                if let (Some(i), true, true) = (t, eid > 0, can_morph) {
                    if let Some((team_count, old)) = self
                        .battle
                        .as_ref()
                        .and_then(|b| Some((b.enemies.len(), b.enemies.get(i)?.clone())))
                    {
                        let mut n = self.battle_enemy_template_with_obj(eid, i, team_count, a[0]);
                        n.x = old.x;
                        n.y = old.y - old.y_offset + n.y_offset;
                        n.hp = old.hp;
                        n.spawn_gen = old.spawn_gen;
                        if let Some(slot) = self.battle.as_mut().and_then(|b| b.enemies.get_mut(i)) {
                            *slot = n;
                        }
                    }
                }
                Flow::Next
            }
            "simulate_magic_role" => {
                // SDLPAL 0x0042 (`script.c:1630-1640`): `PAL_BattleSimulateMagic(target, a[0], a[1])`.
                let target_override = if a[2] > 0 { Some((a[2] - 1) as usize) } else { None };
                self.battle_simulate_magic(a[0] as u16, a[1], target_override);
                Flow::Next
            }
            "throw_weapon_magic" => {
                // SDLPAL 0x0066 (`script.c:2007-2014`):
                // `w = a[1] * 5 + caster_base_attack * RandomLong(0, 3)` -> `PAL_BattleSimulateMagic`.
                let caster_role = self
                    .battle
                    .as_ref()
                    .and_then(|b| b.heroes.get(b.active_hero))
                    .map(|h| h.role)
                    .unwrap_or_else(|| self.world.leader_role() as usize);
                let base_atk = self
                    .world
                    .roles
                    .get(caster_role)
                    .map(|r| r.base_stats[0])
                    .unwrap_or(0);
                let w = a[1] * 5 + base_atk * self.world.rng.random_long(0, 3);
                self.battle_simulate_magic(a[0] as u16, w, None);
                Flow::Next
            }
            "magic_base_dmg_by_mp" => {
                // SDLPAL 0x0057 (`script.c:1848-1857`): `mult = (a[1] == 0 ? 8 : a[1])`, allow 0 MP.
                let mult = if a[1] == 0 { 8 } else { a[1] };
                let rid = self.target_roles(false, 0).first().copied();
                let used = match rid {
                    Some(r) => {
                        let used = self.world.roles[r].mp.max(0);
                        self.world.roles[r].mp = 0;
                        used
                    }
                    None => 0,
                };
                if let Some(b) = &mut self.battle {
                    b.base_magic_dmg_override = Some(used * mult);
                } else {
                    self.battle_simulate_magic(a[0] as u16, used * mult, None);
                }
                Flow::Next
            }
            "magic_dmg_by_cash" => {
                // SDLPAL 0x0088 (`script.c:2549-2557`): `spend = min(cash, 5000)`, `dmg = spend * 2 / 5`.
                let spend = self.world.cash.min(5000);
                self.world.cash -= spend;
                let dmg = (spend as i32) * 2 / 5;
                if let Some(b) = &mut self.battle {
                    b.base_magic_dmg_override = Some(dmg);
                } else {
                    self.battle_simulate_magic(a[0] as u16, dmg, None);
                }
                Flow::Next
            }
            "magic_cast_anim" => {
                if let Some(b) = &mut self.battle {
                    b.magic_cast_anim = a[0];
                }
                Flow::Next
            }
            "collect_enemy_gourd" => {
                // SDLPAL 0x0033 (`script.c:1437-1450`): check `enemy.collect_value != 0` and add to
                // `world.collect_value` (no fabricated 35% HP check, no self-kill; script follows with 0x0060).
                let t = self.target_enemies(false);
                let cv = self
                    .battle
                    .as_ref()
                    .and_then(|b| t.first().and_then(|&i| b.enemies.get(i)))
                    .map(|e| e.collect_value)
                    .unwrap_or(0);
                if cv != 0 {
                    self.world.collect_value = self.world.collect_value.saturating_add(cv.max(0) as u16);
                    Flow::Next
                } else if ins.lbl[0] != NO_LABEL {
                    goto(ins.lbl[0])
                } else {
                    Flow::Next
                }
            }
            "gourd_refine" => {
                // SDLPAL 0x0034 (`script.c:1452-1519`, `PAL_CLASSIC`):
                // draw `i = RandomLong(1, collect_value).min(9)`, subtract `i`, grant `shops[0].items[i - 1]`.
                if self.world.collect_value > 0 {
                    let draw = self
                        .world
                        .rng
                        .random_long(1, self.world.collect_value as i32)
                        .clamp(1, 9) as u16;
                    self.world.collect_value = self.world.collect_value.saturating_sub(draw);
                    let idx = (draw - 1) as usize;
                    let reward = self
                        .data
                        .shops
                        .get(&0)
                        .and_then(|s| s.items.get(idx))
                        .map(|e| e.item_id)
                        .unwrap_or(0);
                    if reward > 0 {
                        self.world.add_item(reward, 1);
                        let iname = self.item_display_name(reward);
                        if !iname.is_empty() && !auto {
                            let msg = if self.world.lang.is_en() {
                                format!("Refined {iname}!")
                            } else {
                                format!("{}「{iname}」", self.world.t("炼得", "煉得"))
                            };
                            self.emit(HostCmd::Toast(msg));
                        }
                    }
                    Flow::Next
                } else if ins.lbl[0] != NO_LABEL {
                    goto(ins.lbl[0])
                } else {
                    Flow::Next
                }
            }
            "battle_steal" => {
                // SDLPAL 0x006A (`fight.c:5253-5297`):
                // require `steal_count > 0 && (RandomLong(0, 10) <= a[0] || a[0] == 0)`.
                // If `steal_item == 0`, steal `c = steal_count / RandomLong(2, 3)` cash and decrement `steal_count -= c`.
                let steal_rate = a[0];
                let t = self.target_enemies(false);
                let mut gain: Option<(u16, i32)> = None;
                let mut pos = (112, 92);
                if let Some(&i) = t.first() {
                    let (can_try, e_pos) = self
                        .battle
                        .as_ref()
                        .and_then(|b| b.enemies.get(i))
                        .map(|e| (e.steal_count > 0, (e.x, e.y)))
                        .unwrap_or((false, pos));
                    pos = e_pos;
                    if let Some(b) = &mut self.battle {
                        if let Some(e) = b.enemies.get_mut(i) {
                            e.flash = 6;
                        }
                    }
                    if can_try && (self.world.rng.random_long(0, 10) <= steal_rate || steal_rate == 0) {
                        let (s_item, s_count) = self
                            .battle
                            .as_ref()
                            .map(|b| (b.enemies[i].steal_item, b.enemies[i].steal_count))
                            .unwrap_or((0, 0));
                        if s_item == 0 {
                            let div = self.world.rng.random_long(2, 3);
                            let c = s_count / div;
                            if let Some(b) = &mut self.battle {
                                b.enemies[i].steal_count -= c;
                            }
                            if c > 0 {
                                gain = Some((0, c));
                            }
                        } else {
                            if let Some(b) = &mut self.battle {
                                b.enemies[i].steal_count -= 1;
                            }
                            gain = Some((s_item, 0));
                        }
                    }
                }
                match gain {
                    Some((item, 0)) if item > 0 => {
                        self.world.add_item(item, 1);
                        let item_name = self.item_display_name(item);
                        let msg = if self.world.lang.is_en() {
                            format!("Stole {item_name}!")
                        } else {
                            format!("{}「{item_name}」", self.world.t("偷得", "偷得"))
                        };
                        if let Some(b) = &mut self.battle {
                            b.spell_banner = Some(msg.clone());
                            b.spell_banner_ticks = 30;
                            b.float(pos.0, pos.1 - 32, msg, [0xff, 0xd1, 0x66]);
                        }
                    }
                    Some((_, cash)) if cash > 0 => {
                        self.world.add_cash(cash);
                        let msg = if self.world.lang.is_en() {
                            format!("Stole {cash} Wen!")
                        } else {
                            format!("偷得 {cash} 文")
                        };
                        if let Some(b) = &mut self.battle {
                            b.spell_banner = Some(msg.clone());
                            b.spell_banner_ticks = 30;
                            b.float(pos.0, pos.1 - 32, msg, [0xff, 0xd1, 0x66]);
                        }
                    }
                    _ => {}
                }
                Flow::Next
            }
            "battle_blow_enemies" => {
                // SDLPAL 0x006B (`script.c:2053`): sets visual wind knockback `g_Battle.iBlow = (SHORT)a[0]`.
                if let Some(b) = &mut self.battle {
                    b.blow = a[0] as i16 as i32;
                }
                Flow::Next
            }
            "battle_enemies_escape" => {
                if let Some(b) = &mut self.battle {
                    b.outcome = Some(BattleOutcome::Victory);
                    b.active = false;
                }
                Flow::Next
            }
            "battle_flee_nonboss" => {
                // SDLPAL 0x006C (`script.c`): gated by `!g_Battle.fIsBoss` (`b.can_flee`).
                let can_flee = self.battle.as_ref().map(|b| b.can_flee).unwrap_or(false);
                if can_flee {
                    if let Some(b) = &mut self.battle {
                        b.outcome = Some(BattleOutcome::Flee);
                        b.active = false;
                    }
                    Flow::Next
                } else if ins.lbl[0] != NO_LABEL {
                    goto(ins.lbl[0])
                } else {
                    Flow::Next
                }
            }
            "battle_end_return" => {
                // SDLPAL 0x0078: no-op (`break;`), returns next instruction so 35 post-battle cutscenes continue!
                if let Some(b) = &mut self.battle {
                    b.active = false;
                }
                Flow::Next
            }
            "battle_set_result" => {
                // Authentic SDLPAL `0x0089` (`script.c:2559-2564`, `battle.h:31-40`):
                // 0 = kBattleResultTerminated (end immediately, no Victory rewards/recovery),
                // 1 = kBattleResultLost, 3 = kBattleResultWon, 0xFFFF = kBattleResultFleed.
                // Keep legacy operand 2 mapped to Flee as well.
                if let Some(b) = &mut self.battle {
                    b.outcome = Some(match a[0] {
                        1 => BattleOutcome::Defeat,
                        2 | 0xFFFF => BattleOutcome::Flee,
                        3 => BattleOutcome::Victory,
                        _ => BattleOutcome::Terminated,
                    });
                    b.script_result_pending = true;
                }
                Flow::Next
            }
            "battle_set_auto_next" => {
                // Authentic SDLPAL `0x008A` (`script.c:2566-2571, 3334`): enable Auto-Battle
                // (`gpGlobals->fAutoBattle`) for the upcoming battle (or current round if already in battle).
                self.vmc.pending_auto_battle = true;
                if let Some(b) = &mut self.battle {
                    b.auto_next = true;
                }
                Flow::Next
            }
            "battle_hide_role" => {
                // SDLPAL 0x008A: hides the party from enemy attacks for `a[0]` rounds (e.g. 隐蛊 = 3).
                if let Some(b) = &mut self.battle {
                    b.hidden_roles.push(a[0]);
                    b.party_hidden_turns = b.party_hidden_turns.max(a[0].max(1));
                }
                Flow::Next
            }
            "battle_change_sprite" => {
                // SDLPAL 0x0031 (`script.c:1429-1435`): temporary battle-only sprite in `kBodyPartExtra`.
                for rid in self.target_roles(false, 0) {
                    self.world.roles[rid].set_extra_battle_sprite(Some(a[0] as u16));
                }
                Flow::Next
            }
            "party_set_follower" => {
                self.world.follower_sprites = a.iter().take(ins.argc as usize).copied().filter(|&v| v > 0 && v != 65535).map(|v| v as u16).collect();
                Flow::Next
            }
            "object_set_script" => {
                // SDLPAL 0x0090 (`script.c:2607-2613`): `rgObject[a[0]].rgwData[2 + a[2]] = a[1]`.
                let lbl = if a[1] > 0 { self.prog.intern(&format!("s_{:04x}", a[1])) } else { NO_LABEL };
                let slot_off = a[2];
                let next_pos = if lbl != NO_LABEL { ScriptPos::new(lbl, 0) } else { ScriptPos::NONE };
                if slot_off == 0 {
                    self.world.object_scripts.insert(a[0], lbl);
                    if self.data.magics.contains_key(&(a[0] as u16)) {
                        if lbl != NO_LABEL {
                            self.world.magic_script_pos.insert(a[0] as u16, next_pos);
                        } else {
                            self.world.magic_script_pos.remove(&(a[0] as u16));
                        }
                    }
                } else if slot_off == 1 || slot_off == 2 {
                    self.world.object_script_slots.insert((a[0], slot_off), lbl);
                }
                // Update any live battle enemy sharing this object ID (#185).
                if let Some(b) = &mut self.battle {
                    for e in &mut b.enemies {
                        if e.obj_id == a[0] {
                            match slot_off {
                                0 => e.script_pre_turn = next_pos,
                                1 => e.script_post_battle = lbl,
                                2 => e.script_in_turn = next_pos,
                                _ => {}
                            }
                        }
                    }
                }
                Flow::Next
            }
            "branch_if_event_not_in_zone" => {
                // Exact SDLPAL 0x0083 semantics (`script.c:2448-2471`):
                // Measures diamond distance between calling event `ev_id` and target event `a[0]`,
                // requiring `a[0]` to be in the current scene, and jumps if `dist >= a[1] * 32 + 16`.
                let max = a[1].max(0) * 32 + 16;
                let target_id = self.resolve_event(a[0], ev_id);
                let in_zone = match (self.resolve_event(-1, ev_id), target_id) {
                    (Some(cur_id), Some(tid)) if self.world.is_event_in_current_scene(tid) => {
                        let c = self.world.event(cur_id).unwrap();
                        let t = self.world.event(tid).unwrap();
                        (c.x - t.x).abs() + (c.y - t.y).abs() * 2 < max
                    }
                    _ => false,
                };
                if !in_zone {
                    self.vmc.item_script_failed = true;
                    if ins.lbl[2] != NO_LABEL {
                        if auto {
                            self.update_caller(caller, ScriptPos::new(ins.lbl[2], 0));
                            return Flow::End(true);
                        }
                        return goto(ins.lbl[2]);
                    }
                }
                Flow::Next
            }
            "jump_random_next" => {
                let max = ins.arg_nz(0, 1).max(1) as u32;
                let delta = self.world.rng.below(max);
                let target_idx = cur.idx + 1 + delta;
                let len = self.prog.block(cur.label).map(|b| b.len()).unwrap_or(1) as u32;
                if target_idx < len {
                    Flow::Goto(ScriptPos::new(cur.label, target_idx))
                } else {
                    // Resolve sibling block `s_{base_addr + target_idx}` (e.g. s_a3c8, s_a3f1).
                    let name = self.prog.label_name(cur.label);
                    if let Some(base) = name
                        .strip_prefix("s_")
                        .and_then(|h| u32::from_str_radix(h, 16).ok())
                    {
                        let sibling = format!("s_{:04x}", base + target_idx);
                        if let Some(pos) = self.prog.resolve_entry(&sibling) {
                            return Flow::Goto(pos);
                        }
                    }
                    fr.pos.idx = len.saturating_sub(1);
                    Flow::Next
                }
            }
            "load_last_save" => {
                self.world.last_save_load_requested = true;
                if !auto {
                    if self.pre_battle_save.is_some() {
                        let prompt = self
                            .world
                            .t3(
                                "是否要回到战前重新挑战？",
                                "是否要回到戰前重新挑戰？",
                                "Retry from just before this battle?",
                            )
                            .to_string();
                        self.emit(HostCmd::ShowDialogue {
                            speaker: String::new(),
                            text: prompt,
                            side: 2,
                            portrait: 0,
                        });
                        self.emit(HostCmd::AskYesNo);
                        return Flow::Wait(Wait::DefeatRetryChoice);
                    }
                    self.emit(HostCmd::ReturnToTitle);
                    return Flow::End(true);
                }
                Flow::Next
            }
            "palette_set" => {
                self.world.palette_id = a[0];
                Flow::Next
            }
            "color_fade" => {
                // SDLPAL 0x008C (`script.c:2584-2591`): fades from/to a color index; must NOT
                // overwrite `world.palette_id`.
                self.world.view.fade_alpha = 0.0;
                self.vmc.need_fade_in = false;
                Flow::Next
            }
            "fbp_fade_current" => {
                // SDLPAL 0x009B: redraws current scene and fades in (`VIDEO_FadeScreen`), never displays FBP #a[0].
                self.world.view.active_fbp = -1;
                if auto {
                    self.world.view.fade_alpha = 0.0;
                    self.vmc.need_fade_in = false;
                    return Flow::Next;
                }
                let mut q = VecDeque::from([Tl::NeedFadeIn(false)]);
                q.extend(fade_in_steps(self.vmc.fade_phase_snapped));
                Flow::Wait(Wait::Timeline(q))
            }
            "screen_backup" => {
                self.world.view.screen_backed_up = true;
                self.world.view.backed_fbp = self.world.view.active_fbp;
                Flow::Next
            }
            "ending_animation" => {
                self.world.ending_triggered = true;
                if !auto {
                    self.toast("全剧终", "全劇終", "The End");
                }
                Flow::Next
            }
            "wait_any_key" => {
                if auto {
                    return Flow::Next;
                }
                self.emit(HostCmd::ShowDialogue { speaker: String::new(), text: "...".into(), side: 0, portrait: -1 });
                Flow::Wait(Wait::Dialogue)
            }
            "quit_game" => {
                // Authentic SDLPAL `0x00A0` (`script.c:2990-2998`): ending credits terminate the
                // session and never return control to explore mode. Clear any lingering ending
                // FBP/backup/fade state so the trailing `screen_fade_out` cannot trigger a
                // deferred fade-in over the credits card before returning to Title.
                self.world.game_quit = true;
                if !auto {
                    self.world.view.active_fbp = -1;
                    self.world.view.fade_alpha = 0.0;
                    self.world.view.screen_backed_up = false;
                    self.world.view.backed_fbp = -1;
                    self.vmc.need_fade_in = false;
                    self.vmc.ran_fade_in = false;
                    self.vmc.pending_load_scene = None;
                    self.vmc.pending_scene_enter = false;
                    self.emit(HostCmd::StopMusic);
                    self.emit(HostCmd::ReturnToTitle);
                }
                self.persist_auto_ip(fr);
                Flow::End(false)
            }
            _ => Flow::Next,
        }
    }

    /// Authentic SDLPAL `PAL_BattleSimulateMagic` (`fight.c:5301-5400`) used by `0x0066`
    /// (`throw_weapon_magic`) and `0x0042` (`simulate_magic_role`).
    fn battle_simulate_magic(
        &mut self,
        magic_id: u16,
        base_strength: i32,
        target_override: Option<usize>,
    ) {
        let Some(b_check) = self.battle.as_ref() else {
            return;
        };
        if !b_check.active {
            return;
        }
        let m = self.data.magics.get(&magic_id).cloned();
        let (base_dmg, elem_id, target_all) = m
            .as_ref()
            .map(|m| (m.base_damage, m.elemental, m.target_all))
            .unwrap_or((0, 0, false));
        if base_dmg <= 0 && base_strength <= 0 {
            return;
        }
        let targets: Vec<usize> = {
            let b = self.battle.as_ref().unwrap();
            if target_all {
                (0..b.enemies.len()).filter(|&i| b.enemies[i].hp > 0).collect()
            } else {
                let pick = target_override
                    .filter(|&ti| b.enemies.get(ti).map(|e| e.hp > 0).unwrap_or(false))
                    .or_else(|| {
                        let cur = b.current_target_enemy;
                        b.enemies.get(cur).filter(|e| e.hp > 0).map(|_| cur)
                    })
                    .or_else(|| b.enemies.iter().position(|e| e.hp > 0));
                pick.into_iter().collect()
            }
        };
        let elem_idx = if (1..=5).contains(&elem_id) {
            Some((elem_id - 1) as usize)
        } else {
            None
        };
        let field_eff = self
            .data
            .battlefields
            .get(&(self.world.battlefield_id.max(0) as u16))
            .and_then(|bf| bf.get("elem_effect"))
            .and_then(|v| v.as_array())
            .and_then(|arr| elem_idx.and_then(|ei| arr.get(ei)))
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32;
        let mut death_sfx = 0;
        for i in targets {
            let (e_def, e_elem_res, e_poison_res) = {
                let e = &self.battle.as_ref().unwrap().enemies[i];
                (
                    e.defense,
                    elem_idx.map(|ei| e.resist_elem[ei]).unwrap_or(0),
                    e.resist_poison,
                )
            };
            let dmg = crate::battle::sdlpal_calc_magic_damage(
                base_dmg,
                base_strength,
                e_def,
                elem_id,
                e_elem_res,
                e_poison_res,
                1,
                field_eff,
                &mut self.world.rng,
            )
            .max(0);
            let b = self.battle.as_mut().unwrap();
            let e = &mut b.enemies[i];
            let was_alive = e.hp > 0;
            e.hp = (e.hp - dmg).max(0);
            e.flash = 6;
            e.pose = super::super::battle::EnemyPose::Hurt;
            e.pose_ticks = 8;
            if was_alive && e.hp == 0 && e.sfx_death > 0 {
                death_sfx = e.sfx_death;
            }
            let (ex, ey) = (e.x, e.y);
            b.float(ex, ey - 30, format!("-{dmg}"), [0xff, 0xd1, 0x66]);
        }
        if death_sfx > 0 {
            self.emit(HostCmd::PlaySfx(death_sfx));
        }
    }
}

#[cfg(test)]
mod batch_c2_tests {
    use super::super::super::battle::{BattleCtx, BattleEnemy};
    use super::super::super::data::{GameData, PoisonDef};
    use super::super::super::world::{PartyMember, Role};
    use super::super::super::{Game, TickInput};
    use serde_json::json;

    fn test_game() -> Game {
        let mut g = Game::new(GameData::default());
        g.in_title = false;
        g.world.roles = vec![
            Role {
                role_id: 0,
                level: 5,
                exp: 123,
                hp: 40,
                max_hp: 100,
                mp: 15,
                max_mp: 60,
                ..Default::default()
            },
            Role {
                role_id: 1,
                level: 5,
                exp: 50,
                hp: 80,
                max_hp: 100,
                mp: 30,
                max_mp: 60,
                ..Default::default()
            },
        ];
        g.world.party = vec![
            PartyMember { role_id: 0, x: 320, y: 160, dir: 2, frame: 0 },
            PartyMember { role_id: 1, x: 304, y: 168, dir: 2, frame: 0 },
        ];
        g
    }

    fn run_script(g: &mut Game, name: &str) {
        assert!(g.run_script(name, 0), "failed to start script {name}");
        for _ in 0..100 {
            if g.fg.is_none() {
                break;
            }
            g.tick(&TickInput::IDLE);
        }
        assert!(g.fg.is_none(), "script {name} did not settle");
    }

    #[test]
    fn role_level_up_preserves_hp_mp_and_resets_exp() {
        let mut g = test_game();
        g.world.roles[0].hp = 0; // dead role must NOT be revived by 金蚕王
        g.world.roles[0].mp = 7;
        g.world.roles[0].exp = 456;
        g.prog
            .load_block(
                "lvlup",
                &json!([
                    {"op": "role_level_up", "args": [1]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        run_script(&mut g, "lvlup");
        let r = &g.world.roles[0];
        assert_eq!(r.level, 6);
        assert!(r.max_hp > 100);
        assert!(r.max_mp > 60);
        assert_eq!(r.hp, 0, "0x008D must not refill/revive HP");
        assert_eq!(r.mp, 7, "0x008D must not refill MP");
        assert_eq!(r.exp, 0, "0x008D must reset exp to 0");
    }

    #[test]
    fn role_forget_magic_honors_role_operand() {
        let mut g = test_game();
        g.world.roles[0].magics = vec![301, 302];
        g.world.roles[1].magics = vec![301, 303];
        g.prog
            .load_block(
                "forget",
                &json!([
                    {"op": "role_forget_magic", "args": [301, 2]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        run_script(&mut g, "forget");
        assert_eq!(g.world.roles[0].magics, vec![301, 302], "role 0 should keep 301");
        assert_eq!(g.world.roles[1].magics, vec![303], "role 1 (1-based arg 2) should forget 301");
    }

    #[test]
    fn branch_if_item_less_counts_inventory_only() {
        let mut g = test_game();
        // Item 170 is equipped on role 0, NOT in inventory.
        g.world.roles[0].equipment[3] = 170;
        g.prog
            .load_block(
                "jumped",
                &json!([
                    {"op": "cash_add", "args": [77]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        g.prog
            .load_block(
                "check",
                &json!([
                    {"op": "branch_if_item_less", "args": [170, 1, "jumped"]},
                    {"op": "cash_add", "args": [999]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        run_script(&mut g, "check");
        assert_eq!(g.world.cash, 77, "equipped copy must not count toward 0x0058 inventory check");
    }

    #[test]
    fn branch_if_no_poison_any_ignores_lv99_equip_poisons() {
        let mut g = test_game();
        g.data.poisons.insert(
            563,
            PoisonDef { id: 563, poison_level: 99, ..Default::default() },
        );
        g.world.roles[0].poisons.push(563);
        g.prog
            .load_block(
                "clean",
                &json!([
                    {"op": "cash_add", "args": [42]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        g.prog
            .load_block(
                "check",
                &json!([
                    {"op": "branch_if_no_poison_any", "args": ["clean"]},
                    {"op": "cash_add", "args": [999]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        run_script(&mut g, "check");
        assert_eq!(g.world.cash, 42, "level-99 beneficial poison must be ignored by 0x0061");
    }

    #[test]
    fn item_add_zero_defaults_to_one_and_negative_removes() {
        let mut g = test_game();
        g.prog
            .load_block(
                "items",
                &json!([
                    {"op": "item_add", "args": [62, 0]},
                    {"op": "item_add", "args": [62, 3]},
                    {"op": "item_add", "args": [62, 65534]}, // i16 = -2
                    {"op": "end"}
                ]),
            )
            .unwrap();
        run_script(&mut g, "items");
        assert_eq!(g.world.inventory.get(&62).copied().unwrap_or(0), 2);
    }

    #[test]
    fn cash_add_insufficient_without_label_ends_script() {
        let mut g = test_game();
        g.world.cash = 10;
        g.prog
            .load_block(
                "pay",
                &json!([
                    {"op": "cash_add", "args": [65486]}, // -50, no label
                    {"op": "item_add", "args": [62, 1]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        run_script(&mut g, "pay");
        assert_eq!(g.world.cash, 10);
        assert_eq!(g.world.inventory.get(&62).copied().unwrap_or(0), 0, "script must end when cash_add fails with NO_LABEL");
    }

    #[test]
    fn drain_hp_from_enemy_heals_full_amount() {
        let mut g = test_game();
        g.world.roles[0].hp = 10;
        g.world.roles[0].max_hp = 100;
        g.vmc.current_target_role = 0;
        let mut bs = BattleCtx::default();
        bs.active = true;
        bs.enemies.push(BattleEnemy {
            hp: 15,
            max_hp: 50,
            ..Default::default()
        });
        g.battle = Some(bs);
        g.prog
            .load_block(
                "drain",
                &json!([
                    {"op": "drain_hp_from_enemy", "args": [60]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        run_script(&mut g, "drain");
        assert_eq!(g.battle.as_ref().unwrap().enemies[0].hp, 0);
        assert_eq!(g.world.roles[0].hp, 70, "0x0039 heals full operand amount even if enemy had less HP");
    }

    #[test]
    fn role_learn_magic_enforces_32_cap() {
        let mut g = test_game();
        g.world.roles[0].magics = (100..132).collect();
        assert_eq!(g.world.roles[0].magics.len(), 32);
        g.prog
            .load_block(
                "learn",
                &json!([
                    {"op": "role_learn_magic", "args": [200, 1]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        run_script(&mut g, "learn");
        assert_eq!(g.world.roles[0].magics.len(), 32);
        assert!(!g.world.roles[0].magics.contains(&200));
    }

    #[test]
    fn branch_if_not_full_hp_always_checks_whole_party() {
        let mut g = test_game();
        g.world.roles[0].hp = 100;
        g.world.roles[0].max_hp = 100;
        g.world.roles[1].hp = 50;
        g.world.roles[1].max_hp = 100;
        // Even while using a single-target item on full-HP role 0, 0x0074 checks the whole party.
        g.vmc.using_item = true;
        g.vmc.target_item_all = false;
        g.vmc.current_target_role = 0;
        g.prog
            .load_block(
                "injured",
                &json!([
                    {"op": "cash_add", "args": [88]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        g.prog
            .load_block(
                "check",
                &json!([
                    {"op": "branch_if_not_full_hp", "args": ["injured"]},
                    {"op": "cash_add", "args": [999]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        run_script(&mut g, "check");
        assert_eq!(g.world.cash, 88, "0x0074 must inspect all active party members");
    }

    #[test]
    fn d2_rng_play_defaults_to_16fps_and_palette_0053_sets_day() {
        let mut g = test_game();
        g.world.night_palette = true;
        g.world.view.rng_id = 3;
        g.prog
            .load_block(
                "d2_rpg",
                &json!([
                    {"op": "palette_time_of_day", "args": [1]},
                    {"op": "rng_play", "args": [0, 10, 0]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        g.run_script("d2_rpg", 0);
        g.tick(&TickInput::IDLE);
        assert!(!g.world.night_palette, "0x0053 must unconditionally clear night_palette");
        let cmds = g.drain_cmds();
        assert!(
            cmds.iter().any(|c| matches!(c, crate::game::HostCmd::PlayRng { id: 3, start: 0, end: 10, speed: 16 })),
            "0x0037 must default speed to 16 fps, got {cmds:?}"
        );
    }
}
