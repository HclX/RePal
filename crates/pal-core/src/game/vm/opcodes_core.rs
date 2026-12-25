//! Core VM opcodes: control flow, dialogue, audio, party/scene/event/NPC movement.

use super::*;

impl Game {
    // Instruction semantics
    // =====================================================================================

    #[allow(clippy::cognitive_complexity)]
    pub(super) fn step(&mut self, fr: &mut Frame, ins: &Instr) -> Flow {
        let auto = fr.auto;
        let cur = fr.pos;
        let ev_id = fr.event_id;
        let caller = fr.caller;
        let goto = |l: LabelId| Flow::Goto(ScriptPos::new(l, 0));
        let a = ins.a;
        let name = opcode_name(ins.op);

        match name {
            "end" => {
                self.persist_auto_ip(fr);
                Flow::End(true)
            }
            "script_fail" => {
                // Authentic SDLPAL 0x0041 (`script.c:1623-1628`): mark script failed and continue.
                self.vmc.item_script_failed = true;
                Flow::Next
            }
            "pause_yield" => {
                let len = self.prog.block(cur.label).map(|b| b.len()).unwrap_or(0) as u32;
                let next = if cur.idx + 1 < len { ScriptPos::new(cur.label, cur.idx + 1) } else { ScriptPos::NONE };
                self.update_caller(caller, next);
                Flow::End(true)
            }
            "replace_and_yield" => {
                let target = ScriptPos::new(ins.lbl[0], 0);
                let max = a[1];
                if max <= 0 {
                    self.update_caller(caller, target);
                    Flow::End(true)
                } else if auto {
                    // Authentic SDLPAL 0x0002 (`script.c:3536-3549`): uses per-event
                    // `wScriptIdleFrameCountAuto` (persisted in `.rpg` saves).
                    let next = ScriptPos::new(cur.label, cur.idx + 1);
                    if let Some(ev) = self.world.event_mut(ev_id) {
                        ev.idle_auto += 1;
                        if ev.idle_auto < max {
                            self.update_caller(caller, target);
                        } else {
                            ev.idle_auto = 0;
                            self.update_caller(caller, next);
                        }
                    } else {
                        self.update_caller(caller, next);
                    }
                    Flow::End(true)
                } else {
                    let key = CounterKey { wait: false, event_id: ev_id, pos: cur };
                    let c = self.world.script_counters.get(&key).copied().unwrap_or(0) + 1;
                    if c < max {
                        self.world.script_counters.insert(key, c);
                        self.update_caller(caller, target);
                        Flow::End(true)
                    } else {
                        self.world.script_counters.remove(&key);
                        // Authentic SDLPAL 0x0002 (`script.c:3231-3238`): once foreground repeat
                        // count reaches `a[1]`, reset counter and continue to next instruction.
                        Flow::Next
                    }
                }
            }
            "replace_next_tick" => {
                self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                Flow::Next
            }
            "jump" => {
                if ins.lbl[0] == NO_LABEL {
                    self.persist_auto_ip(fr);
                    Flow::End(true)
                } else if a[1] > 0 {
                    if auto {
                        // Authentic SDLPAL 0x0003 (`script.c:3551-3566`): uses per-event
                        // `wScriptIdleFrameCountAuto` (persisted in `.rpg` saves).
                        if let Some(ev) = self.world.event_mut(ev_id) {
                            ev.idle_auto += 1;
                            if ev.idle_auto < a[1] {
                                return goto(ins.lbl[0]);
                            }
                            ev.idle_auto = 0;
                        }
                        if ins.lbl[2] != NO_LABEL {
                            // SDLPAL 0x0003 (`script.c:3551-3566`): when `wScriptIdleFrameCountAuto`
                            // reaches `a[1]`, reset and yield so `else_jump` runs on the next frame.
                            self.update_caller(caller, ScriptPos::new(ins.lbl[2], 0));
                            Flow::End(true)
                        } else {
                            Flow::Next
                        }
                    } else {
                        let key = CounterKey { wait: false, event_id: ev_id, pos: cur };
                        let c = self.world.script_counters.get(&key).copied().unwrap_or(0) + 1;
                        if c < a[1] {
                            self.world.script_counters.insert(key, c);
                            goto(ins.lbl[0])
                        } else {
                            self.world.script_counters.remove(&key);
                            if ins.lbl[2] != NO_LABEL {
                                goto(ins.lbl[2])
                            } else {
                                Flow::Next
                            }
                        }
                    }
                } else {
                    goto(ins.lbl[0])
                }
            }
            "call_script" => {
                if ins.lbl[0] == NO_LABEL {
                    return Flow::Next;
                }
                let sub_ev = if a[1] != 0 { a[1] as u16 } else { ev_id };
                Flow::Call(Frame::new(ScriptPos::new(ins.lbl[0], 0), sub_ev, Caller::None, auto))
            }
            "branch_random" => {
                // SDLPAL 0x0006 (`script.c:3298-3306, 3577-3593`): jump if `RandomLong(1, 100) >= rgwOperand[0]`.
                // In auto scripts, `else` does `wScriptEntry++; break;` (yields 1 tick instead of chaining).
                let threshold = ins.arg_or(0, 0);
                if self.world.rng.random_long(1, 100) >= threshold {
                    if ins.lbl[1] != NO_LABEL {
                        goto(ins.lbl[1])
                    } else {
                        if auto {
                            self.update_caller(caller, cur);
                        }
                        Flow::End(true)
                    }
                } else if auto {
                    self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                    Flow::End(true)
                } else {
                    Flow::Next
                }
            }
            "dialogue_pos_center" | "dialogue_pos_box" => {
                self.vmc.dialogue = DialogueStyle { side: 0, portrait_id: 0, font_color: a[0], last_speaker: Default::default() };
                Flow::Next
            }
            "dialogue_pos_upper" => {
                self.vmc.dialogue = DialogueStyle { side: 1, portrait_id: a[0], font_color: a[1], last_speaker: Default::default() };
                Flow::Next
            }
            "dialogue_pos_lower" => {
                self.vmc.dialogue = DialogueStyle { side: 2, portrait_id: a[0], font_color: a[1], last_speaker: Default::default() };
                Flow::Next
            }
            "say" => {
                if auto {
                    return Flow::Next;
                }
                let s = self.prog.says[ins.text as usize].clone();
                let mut speaker = if self.world.lang.is_en() {
                    self.data
                        .i18n_en
                        .speaker(&s.speaker, &s.speaker_hant)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| self.world.t(&s.speaker, &s.speaker_hant).to_string())
                } else {
                    self.world.t(&s.speaker, &s.speaker_hant).to_string()
                };
                let text = if self.world.lang.is_en() {
                    self.data
                        .i18n_en
                        .dialogue(s.msg_id, &s.text)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| self.world.t(&s.text, &s.text_hant).to_string())
                } else {
                    self.world.t(&s.text, &s.text_hant).to_string()
                };
                if text.is_empty() {
                    return Flow::Next;
                }
                if self.vmc.using_item && Program::says_item_failed(&s) {
                    // An executed "无法使用 / 没有效果" line means the item was not consumed (review B9).
                    self.vmc.item_script_failed = true;
                }
                let is_bracket_notice = {
                    let tr = text.trim();
                    (tr.starts_with('『') && tr.ends_with('』'))
                        || (tr.starts_with('[') && tr.ends_with(']'))
                };
                if !s.speaker.is_empty() || !s.speaker_hant.is_empty() {
                    self.vmc.dialogue.last_speaker = (s.speaker.clone(), s.speaker_hant.clone());
                    // If an explicit speaker does not match the currently active portrait's owner
                    // (e.g. an unportraited NPC replying without a preceding `dialogue_pos_*` reset),
                    // clear the stale portrait so it neither lingers nor misattributes continuation
                    // lines (#216).
                    if self.vmc.dialogue.portrait_id > 0 {
                        if let Some((hans, hant, _)) = portrait_default_speaker(self.vmc.dialogue.portrait_id) {
                            let norm = |name: &str| {
                                name.chars()
                                    .filter(|c| !c.is_whitespace() && *c != '\u{3000}')
                                    .collect::<String>()
                            };
                            let sp_s = norm(&s.speaker);
                            let sp_t = norm(&s.speaker_hant);
                            let matches_alias = matches!(
                                (self.vmc.dialogue.portrait_id, sp_s.as_str(), sp_t.as_str()),
                                (37, "醉道士", _) | (37, _, "醉道士")
                                    | (73, "青儿", _) | (73, _, "青兒")
                                    | (82, "姥姥", _) | (82, _, "姥姥")
                            );
                            if sp_s != norm(hans) && sp_t != norm(hant) && !matches_alias {
                                self.vmc.dialogue.portrait_id = 0;
                            }
                        }
                    }
                }
                let d = self.vmc.dialogue.clone();
                // In DOS PAL, continuation lines after `pause_yield`/`screen_restore` often omit
                // the speaker prefix in M.MSG; infer from `portrait_id` (#120) or the preceding
                // speaker in the same dialogue block (#123), except for `『...』` system notices.
                if speaker.is_empty() && !is_bracket_notice && !self.classic_strict {
                    if d.portrait_id > 0 {
                        if let Some((hans, hant, en)) = portrait_default_speaker(d.portrait_id) {
                            speaker = self.world.t3(hans, hant, en).to_string();
                        }
                    }
                    if speaker.is_empty() && (!d.last_speaker.0.is_empty() || !d.last_speaker.1.is_empty()) {
                        speaker = if self.world.lang.is_en() {
                            self.data
                                .i18n_en
                                .speaker(&d.last_speaker.0, &d.last_speaker.1)
                                .map(|v| v.to_string())
                                .unwrap_or_else(|| self.world.t(&d.last_speaker.0, &d.last_speaker.1).to_string())
                        } else {
                            self.world.t(&d.last_speaker.0, &d.last_speaker.1).to_string()
                        };
                    }
                }
                if self.vmc.need_fade_in && !self.vmc.pending_scene_enter {
                    self.vmc.need_fade_in = false;
                    self.world.view.fade_alpha = 0.0;
                }
                self.last_say_typewriter_delay_ms = s.typewriter_delay_ms;
                self.last_say_auto_wait = s.auto_wait_ticks;
                self.emit(HostCmd::ShowDialogue { speaker, text, side: d.side, portrait: d.portrait_id });
                Flow::Wait(Wait::Dialogue)
            }
            "dialogue_item_desc" => Flow::Next,
            "op_0054" => {
                // SDLPAL 0x0054: switch to night palette (`fNightPalette = TRUE`).
                self.world.night_palette = true;
                Flow::Next
            }
            "confirm_choice" => {
                if auto {
                    self.persist_auto_ip(fr);
                    return Flow::End(true);
                }
                self.emit(HostCmd::AskYesNo);
                Flow::Wait(Wait::Choice { on_no: ins.lbl[0] })
            }
            "music_play" => {
                self.world.music_track = a[0];
                // Authentic SDLPAL 0x0043 (`script.c:1647`): only `a[1] == 1` is non-looping;
                // `a[1] == 0, 2, 3` (including fade-in) all loop.
                self.emit(HostCmd::PlayMusic { track: a[0], looped: a[1] != 1 });
                Flow::Next
            }
            "cd_or_midi_play" => {
                // Operand 0 = CD track, Operand 1 = fallback MIDI track (used in web/desktop).
                let track = if a[1] > 0 { a[1] } else { a[0] };
                self.world.music_track = track;
                self.emit(HostCmd::PlayMusic { track, looped: true });
                Flow::Next
            }
            "music_stop" => {
                self.world.music_track = 0;
                self.emit(HostCmd::StopMusic);
                Flow::Next
            }
            "battle_music_set" => {
                self.world.battle_music_track = ins.arg_nz(0, 4);
                Flow::Next
            }
            "battlefield_set" => {
                self.world.battlefield_id = a[0];
                Flow::Next
            }
            "sfx_play" => {
                self.emit(HostCmd::PlaySfx(a[0]));
                Flow::Next
            }
            "video_redraw" => {
                if auto {
                    return Flow::Next;
                }
                // Authentic SDLPAL 0x0005 (`script.c:3269-3296`): clear dialogue, optionally reset
                // party standing frames if `a[2] != 0`, redraw, and delay `(a[1] ? a[1] : 1) * 60 ms`.
                // `PAL_ClearDialog` (`text.c:1777-1783`) resets `kDialogCenter` back to `kDialogUpper`.
                if self.vmc.dialogue.side == 0 {
                    self.vmc.dialogue = DialogueStyle { side: 1, portrait_id: 0, font_color: 0, last_speaker: Default::default() };
                }
                self.emit(HostCmd::HideDialogue);
                if a[2] != 0 {
                    for m in &mut self.world.party {
                        m.frame = 0;
                    }
                }
                let delay_ms = (if a[1] > 0 { a[1] } else { 1 }).clamp(1, 50) as u32 * 60;
                Flow::Wait(Wait::Timeline(VecDeque::from([
                    Tl::FadeInIfNeeded,
                    Tl::Sleep(ms_to_ticks(delay_ms)),
                ])))
            }
            "delay" => {
                if auto {
                    return Flow::Next;
                }
                // SDLPAL 0x0085 (`script.c:2511-2516`): `rgwOperand[0] * 80` ms (`0 -> 0` ms).
                let ms = (a[0].max(0) as u32).saturating_mul(80).min(30_000);
                if ms == 0 {
                    return Flow::Next;
                }
                Flow::Wait(Wait::Timeline(VecDeque::from([Tl::Sleep(ms_to_ticks(ms))])))
            }
            "wait_ticks" => {
                if auto {
                    if a[2] != 0 {
                        if let Some(e) = self.resolve_event(-1, ev_id).and_then(|id| self.world.event_mut(id)) {
                            e.advance_frame(3);
                        }
                    }
                    let max = ins.arg_nz(0, 1).max(1);
                    let next = ScriptPos::new(cur.label, cur.idx + 1);
                    // Authentic SDLPAL 0x0009 (`script.c:3599-3606`): uses per-event
                    // `wScriptIdleFrameCountAuto` (persisted in `.rpg` saves).
                    if let Some(ev) = self.world.event_mut(ev_id) {
                        ev.idle_auto += 1;
                        if ev.idle_auto >= max {
                            ev.idle_auto = 0;
                            self.update_caller(caller, next);
                        } else {
                            self.update_caller(caller, cur);
                        }
                    } else {
                        self.update_caller(caller, next);
                    }
                    return Flow::End(true);
                }
                let ticks = ins.arg_nz(0, 1).clamp(1, 60);
                // Match SDLPAL `case 0x0009` (`script.c:3345-3373`): sleep FRAME_TIME, call
                // `PAL_GameUpdate()`, then render (running any deferred `PAL_FadeIn` on the
                // first iteration after `PAL_GameUpdate`).
                let mut q = VecDeque::new();
                for i in 0..ticks {
                    q.push_back(Tl::Sleep(FRAME_TICKS));
                    q.push_back(Tl::AutoTick);
                    if i == 0 {
                        q.push_back(Tl::FadeInIfNeeded);
                    }
                }
                Flow::Wait(Wait::Timeline(q))
            }
            "party_set_pos" => {
                self.world.set_party_tile_pos(a[0], a[1], a[2]);
                Flow::Next
            }
            "party_set_dir_frame" => {
                // Authentic SDLPAL 0x0015 (`script.c:732-739`): update party slot `a[2]` (default 0).
                let dir = (a[0] & 3) as u8;
                let frame = a[1] as u8;
                let slot = a[2].max(0) as usize;
                if let Some(m) = self.world.party.get_mut(slot) {
                    m.dir = dir;
                    m.frame = frame;
                }
                Flow::Next
            }
            "party_walk_step" => {
                // Authentic SDLPAL 0x006E (`script.c:2091-2113`): unconditionally set `wLayer` from
                // operand 2 and preserve party facing direction while stepping by `(dx, dy)`.
                self.world.party_layer = ins.s16(2);
                let (dx, dy) = (ins.s16(0), ins.s16(1));
                if dx != 0 || dy != 0 {
                    self.party_walk_step_frame = Some(self.auto_frame_num);
                    let lead = self.world.leader().clone();
                    let (nx, ny) = (lead.x + dx, lead.y + dy);
                    let grid = &self.grid;
                    self.world.step_party_to_checked(nx, ny, lead.dir, |fx, fy| {
                        let (tx, ty, th) = crate::isometric::world_to_half_tile(fx, fy);
                        grid.is_party_blocked(tx, ty, th)
                    });
                }
                Flow::Next
            }
            "party_walk_to" | "party_walk_to_fast" | "party_walk_to_fastest" | "ride_npc_to" | "ride_npc_to_normal"
            | "ride_npc_to_fast" => {
                if ins.has & 0b11 != 0b11 {
                    return Flow::Next;
                }
                let gx = a[0] * 32 + a[2] * 16;
                let gy = a[1] * 16 + a[2] * 8;
                // Authentic SDLPAL `PAL_PartyWalkTo` (0x0070/7A/7B -> iSpeed 2/4/8) &
                // `PAL_PartyRideEventObject` (0x003F/44/97 -> iSpeed 2/4/8), all at FRAME_TIME (100 ms).
                let speed = match name {
                    "party_walk_to" | "ride_npc_to" => 2,
                    "party_walk_to_fast" | "ride_npc_to_normal" => 4,
                    _ => 8,
                };
                let ride = if name.starts_with("ride_npc") { self.resolve_event(0, ev_id).unwrap_or(0) } else { 0 };
                let interval = FRAME_TICKS;
                if auto {
                    // Background chains cannot suspend: finish the walk immediately.
                    let mut guard = 0;
                    while !self.walk_party_iteration(gx, gy, speed, ride, &mut guard) {}
                    return Flow::Next;
                }
                Flow::Wait(Wait::WalkParty { gx, gy, speed, interval, cd: 0, guard: 0, ride })
            }
            "party_set_roles" => {
                let prev = self.world.party.first().cloned().unwrap_or_default();
                let mut np = Vec::new();
                for &r in a.iter().take(ins.argc as usize) {
                    if (1..=6).contains(&r) {
                        // Authentic SDLPAL 0x0075 (`script.c:2164-2197`) + 0x0046 (`script.c:1690-1700`):
                        // preserve existing `rgParty[i]` coordinates/dir/frame when updating roles in place;
                        // for newly-added slots, seed from `rgTrail[i]` (populated for all 6 slots by 0x0046).
                        let slot = np.len();
                        let existing = self.world.party.get(slot);
                        let trail_pos = self.world.trail.get(slot);
                        np.push(super::super::world::PartyMember {
                            role_id: (r - 1) as u16,
                            x: existing.map(|m| m.x).or_else(|| trail_pos.map(|t| t.0)).unwrap_or(prev.x),
                            y: existing.map(|m| m.y).or_else(|| trail_pos.map(|t| t.1)).unwrap_or(prev.y),
                            dir: existing.map(|m| m.dir).or_else(|| trail_pos.map(|t| t.2)).unwrap_or(prev.dir),
                            frame: existing.map(|m| m.frame).unwrap_or(0),
                        });
                    }
                }
                if !np.is_empty() {
                    self.world.party = np;
                    if self.world.trail.is_empty() {
                        self.world.trail.push_front((prev.x, prev.y, prev.dir));
                    }
                    // Authentic SDLPAL 0x0075 (`script.c:2195-2196`): clear poisons and refresh equipment.
                    for r in &mut self.world.roles {
                        r.poisons.clear();
                    }
                    self.world.hero_poison_pos.clear();
                    let rids: Vec<usize> = self.world.party.iter().map(|m| m.role_id as usize).collect();
                    for rid in rids {
                        self.recompute_equip_effects(rid);
                    }
                    self.sync_sprite_frames_auto();
                }
                Flow::Next
            }
            "role_set_sprite" => {
                let ri = ins.arg_or(0, 0);
                let spr = ins.arg_or(1, 2);
                if let Some(r) = self.world.roles.get_mut(ri.max(0) as usize) {
                    r.walk_sprite_mgo = spr as u16;
                }
                Flow::Next
            }
            "scene_change" => {
                let next = a[0];
                if next > 0 && next as u16 != self.world.scene_id {
                    if !auto {
                        self.flush_departing_exit_walks();
                    }
                    self.world.scene_id = next as u16;
                    self.world.party_layer = 0;
                    self.world.view.active_fbp = -1;
                    self.world.view.cam_override = None;
                    self.vmc.pending_scene_enter = true;
                    self.suppressed.clear();
                    self.just_changed_scene = true;
                    let map_id = self.world.current_scene().map(|s| s.map_id).unwrap_or(0);
                    if auto {
                        self.world.screen_wave = 0;
                        self.emit(HostCmd::LoadScene { scene_id: next as u16, map_id });
                        self.emit(HostCmd::SceneChanged(next as u16));
                        self.loading_scene = true;
                        return Flow::Next;
                    }
                    // Authentic SDLPAL `script.c:1878`: defer `kLoadScene` until the current
                    // trigger script finishes (so trailing `0x0050` `PAL_FadeOut` fades the OLD scene).
                    self.vmc.pending_load_scene = Some((next as u16, map_id));
                    return Flow::Next;
                }
                Flow::Next
            }
            "scene_set_scripts" => {
                // Exact SDLPAL 0x006D (`script.c:2065-2089`):
                // - `a[0] == 0` is a no-op.
                // - If a[1] != 0: update enter script.
                // - If a[2] != 0: update teleport script.
                // - If both == 0: clear both enter and teleport scripts.
                if a[0] > 0 {
                    let sid = a[0] as u16;
                    if let Some(sc) = self.world.scenes.get_mut(&sid) {
                        let has_enter = ins.lbl[1] != NO_LABEL;
                        let has_tele = ins.lbl[2] != NO_LABEL;
                        if !has_enter && !has_tele {
                            sc.enter = ScriptPos::new(NO_LABEL, 0);
                            sc.teleport = NO_LABEL;
                        } else {
                            if has_enter {
                                sc.enter = ScriptPos::new(ins.lbl[1], 0);
                            }
                            if has_tele {
                                sc.teleport = ins.lbl[2];
                            }
                        }
                        self.world.mark_scenes_dirty();
                    }
                }
                Flow::Next
            }
            "scene_set_map" => {
                let sid = if a[0] == 0xFFFF || a[0] == 0 { self.world.scene_id } else { a[0] as u16 };
                if a[1] != 0 {
                    if let Some(sc) = self.world.scenes.get_mut(&sid) {
                        let map_id = a[1] as u16;
                        sc.map_id = map_id;
                        self.world.mark_scenes_dirty();
                        if sid == self.world.scene_id {
                            self.emit(HostCmd::LoadScene { scene_id: sid, map_id });
                            if auto {
                                self.loading_scene = true;
                                return Flow::Next;
                            }
                            fr.pos.idx += 1;
                            return Flow::Wait(Wait::SceneAssets);
                        }
                    }
                }
                Flow::Next
            }
            "scene_teleport_out" => {
                let tele = self.world.current_scene().map(|s| s.teleport).unwrap_or(NO_LABEL);
                if tele != NO_LABEL && !auto {
                    let sub = Frame::new(ScriptPos::new(tele, 0), 0, Caller::None, false);
                    Flow::Call(sub)
                } else if ins.lbl[0] != NO_LABEL {
                    goto(ins.lbl[0])
                } else {
                    self.vmc.item_script_failed = true;
                    Flow::Next
                }
            }
            "party_gather_at_leader" => {
                let l = self.world.leader().clone();
                self.world.set_party_world_pos(l.x, l.y);
                Flow::Next
            }
            "event_set_state" => {
                // SDLPAL 0x0049: event_id == 0 is a no-op (only 0xFFFF/-1 targets current event).
                if a[0] != 0 {
                    if let Some(e) = self.resolve_event(a[0], ev_id).and_then(|id| self.world.event_mut(id)) {
                        e.state = a[1];
                    }
                    self.sync_obstacles(0);
                }
                Flow::Next
            }
            "event_set_state_range" => {
                for id in a[0]..=a[1] {
                    if let Some(e) = u16::try_from(id).ok().and_then(|id| self.world.event_mut(id)) {
                        e.state = a[2];
                    }
                }
                self.sync_obstacles(0);
                Flow::Next
            }
            "event_sync_state" => {
                let other = self.resolve_event(a[0], ev_id);
                let me = self.resolve_event(-1, ev_id);
                let want = ins.s16(1);
                if let (Some(o), Some(m)) = (other, me) {
                    if self.world.event(o).map(|e| e.state == want).unwrap_or(false) {
                        if let Some(me_ev) = self.world.event_mut(m) {
                            me_ev.state = want;
                        }
                        if !auto {
                            self.sync_obstacles(0);
                        }
                    }
                }
                Flow::Next
            }
            "event_set_trigger_mode" => {
                if a[0] != 0 {
                    if let Some(e) = self.resolve_event(a[0], ev_id).and_then(|id| self.world.event_mut(id)) {
                        e.trigger_mode = a[1];
                    }
                }
                Flow::Next
            }
            "event_set_auto_script" => {
                if a[0] != 0 {
                    if let Some(id) = self.resolve_event(a[0], ev_id) {
                        if let Some(ev) = self.world.event_mut(id) {
                            ev.auto = ScriptPos::new(ins.lbl[1], 0);
                        }
                        self.clear_walk_state(id);
                        self.world.script_counters.retain(|k, _| k.event_id != id);
                    }
                }
                Flow::Next
            }
            "event_set_trigger_script" => {
                if a[0] != 0 {
                    if let Some(e) = self.resolve_event(a[0], ev_id).and_then(|id| self.world.event_mut(id)) {
                        e.trigger = ScriptPos::new(ins.lbl[1], 0);
                    }
                }
                Flow::Next
            }
            "event_set_dir_frame" => {
                if a[0] != 0 {
                    if let Some(e) = self.resolve_event(a[0], ev_id).and_then(|id| self.world.event_mut(id)) {
                        e.direction = a[1] & 3;
                        e.current_frame = a[2];
                    }
                }
                if auto {
                    self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                    return Flow::End(true);
                }
                Flow::Next
            }
            "npc_set_dir_frame" => {
                if let Some(e) = self.resolve_event(-1, ev_id).and_then(|id| self.world.event_mut(id)) {
                    let d = ins.arg_or(0, 0);
                    let f = ins.arg_or(1, 0);
                    if d != 0xFFFF && d != -1 {
                        e.direction = d & 3;
                    }
                    if f != 0xFFFF && f != -1 {
                        e.current_frame = f;
                    }
                }
                if auto {
                    self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                    return Flow::End(true);
                }
                Flow::Next
            }
            "npc_set_frame" => {
                if let Some(e) = self.resolve_event(-1, ev_id).and_then(|id| self.world.event_mut(id)) {
                    e.current_frame = a[0];
                    // Authentic SDLPAL 0x0014 (`script.c:728-729`): reset direction to kDirSouth (0).
                    e.direction = 0;
                }
                if auto {
                    self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                    return Flow::End(true);
                }
                Flow::Next
            }
            "event_set_pos" | "event_set_pos_rel" | "event_move_pos" => {
                if let Some(id) = self.resolve_event(a[0], ev_id) {
                    let lead = self.world.leader().clone();
                    let (dx, dy) = (ins.s16(1), ins.s16(2));
                    let e = self.world.event_mut(id).unwrap();
                    match name {
                        "event_set_pos" => {
                            e.x = dx;
                            e.y = dy;
                        }
                        "event_set_pos_rel" => {
                            e.x = lead.x + dx;
                            e.y = lead.y + dy;
                        }
                        _ => {
                            e.x += dx;
                            e.y += dy;
                        }
                    }
                    self.clear_walk_state(id);
                }
                if auto {
                    self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                    return Flow::End(true);
                }
                Flow::Next
            }
            "event_set_layer" => {
                // SDLPAL 0x007E: unconditionally set `sLayer = rgwOperand[1]` (including 0).
                if let Some(e) = self.resolve_event(a[0], ev_id).and_then(|id| self.world.event_mut(id)) {
                    e.layer = ins.s16(1);
                }
                if auto {
                    self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                    return Flow::End(true);
                }
                Flow::Next
            }
            "npc_walk_dir_0" | "npc_walk_dir_1" | "npc_walk_dir_2" | "npc_walk_dir_3" => {
                let dir = (ins.op - 0x000B) as u8;
                if let Some(id) = self.resolve_event(-1, ev_id) {
                    let solid = self.world.event(id).unwrap().state >= 2;
                    if solid {
                        self.sync_obstacles(id);
                    }
                    let e = self.world.event(id).unwrap();
                    let (nx, ny) = npc_walk_dir(&self.grid, e.x, e.y, dir, solid);
                    let e = self.world.event_mut(id).unwrap();
                    e.direction = dir as i32;
                    e.x = nx;
                    e.y = ny;
                    e.advance_frame(3);
                }
                if auto {
                    self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                    return Flow::End(true);
                }
                Flow::Next
            }
            "npc_walk_step" => {
                if let Some(e) = self.resolve_event(a[0], ev_id).and_then(|id| self.world.event_mut(id)) {
                    e.x += ins.s16(1);
                    e.y += ins.s16(2);
                    e.advance_frame(3);
                }
                if auto {
                    self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                    return Flow::End(true);
                }
                Flow::Next
            }
            "npc_walk_to" | "npc_walk_to_slow" | "npc_walk_to_2" | "npc_walk_to_fast_2" => {
                let explicit = name.ends_with("_2") && ins.argc >= 4;
                let off = usize::from(explicit);
                let Some(id) = self.resolve_event(if explicit { a[0] } else { -1 }, ev_id) else { return Flow::Next };
                if ins.has & (0b11 << off) != (0b11 << off) {
                    return Flow::Next;
                }
                let (tx, ty, th) = (a[off], a[off + 1], a[off + 2]);
                let gx = tx * 32 + th * 16;
                let gy = ty * 16 + th * 8;
                // Authentic SDLPAL `script.c:31-98` (`PAL_NPCWalkTo`) + `scene.c:857-909`
                // (`PAL_NPCWalkOneStep`), stepping straight by `(±2*iSpeed, ±iSpeed)` with no
                // obstacle checks or A* detours (#84):
                // - 0x0011 (`npc_walk_to_slow`):   iSpeed=2, odd/even half-rate (200 ms)
                // - 0x0010 (`npc_walk_to`):        iSpeed=3, every frame (100 ms)
                // - 0x007C (`npc_walk_to_2`):      iSpeed=4, odd/even half-rate (200 ms)
                // - 0x0082 (`npc_walk_to_fast_2`): iSpeed=8, every frame (100 ms)
                let (spd, half_rate) = match name {
                    "npc_walk_to_slow" => (2, true),
                    "npc_walk_to" => (3, false),
                    "npc_walk_to_2" => (4, true),
                    _ => (8, false),
                };
                let key_str = format!("{}:{}:{gx},{gy}", self.prog.label_name(cur.label), cur.idx);
                let leg_key = fnv_leg_key(&key_str);
                if auto {
                    if half_rate && (((id as u32) & 1) ^ (self.auto_frame_num & 1)) == 0 {
                        self.update_caller(caller, cur);
                        return Flow::End(true);
                    }
                    let r = self.npc_walk_step(id, gx, gy, spd);
                    if r == 1 {
                        self.clear_walk_state(id);
                        // SDLPAL `script.c:677-704, 3645-3653`: always yields 1 tick even when already at target.
                        self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                        return Flow::End(true);
                    }
                    self.update_caller(caller, cur);
                    return Flow::End(true);
                }
                let interval = if half_rate { FRAME_TICKS * 2 } else { FRAME_TICKS };
                Flow::Wait(Wait::WalkNpc { ev: id, gx, gy, spd, interval, leg_key, iter: 0, stall_iters: 0, cd: 0 })
            }
            "npc_chase_stop_ticks" => {
                // Authentic SDLPAL 0x0062 (`script.c:1967-1973`): pause chasing and clear alert boost.
                self.world.chase_disabled_ticks = a[0].max(0);
                self.world.chase_alert_cycles = 0;
                self.world.chase_alert_range = 1;
                Flow::Next
            }
            "npc_chase_alert_range" => {
                // SDLPAL 0x0063: a[0] is duration in cycles (e.g. 600 for 十里香); chase range becomes 3 temporarily.
                self.world.chase_alert_cycles = ins.arg_nz(0, 600).max(1);
                self.world.chase_alert_range = 3;
                self.world.chase_disabled_ticks = 0;
                Flow::Next
            }
            "npc_chase_player" => {
                if let Some(id) = self.resolve_event(-1, ev_id) {
                    self.monster_chase_step(id, ins);
                }
                if auto {
                    self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                    return Flow::End(true);
                }
                Flow::Next
            }
            "npc_animate_in_place" => {
                if let Some(e) = self.resolve_event(-1, ev_id).and_then(|id| self.world.event_mut(id)) {
                    e.advance_frame(3);
                }
                if auto {
                    self.update_caller(caller, ScriptPos::new(cur.label, cur.idx + 1));
                    return Flow::End(true);
                }
                Flow::Next
            }
            "npc_vanish_short" => {
                // Authentic SDLPAL 0x004B (`script.c:1726-1731`): negative `sVanishTime = -15`
                // keeps the event visible & solid while suppressing auto-script and touch triggers.
                if let Some(e) = self.resolve_event(-1, ev_id).and_then(|id| self.world.event_mut(id)) {
                    e.vanish_time = -15;
                }
                Flow::Next
            }
            "npc_vanish_ticks" => {
                // Authentic SDLPAL 0x0052 (`script.c:1794-1800`): negate `sState` (hide) and set
                // positive `sVanishTime` (default 800); restored when `vanish_time == 0` and off-screen.
                if let Some(e) = self.resolve_event(-1, ev_id).and_then(|id| self.world.event_mut(id)) {
                    if e.state > 0 {
                        e.state = -e.state;
                    }
                    e.vanish_time = ins.arg_nz(0, 800);
                }
                self.sync_obstacles(0);
                Flow::Next
            }
            _ => self.step_rpg_opcode(fr, ins, name),
        }
    }
}

#[cfg(test)]
mod batch_d2_core_tests {
    use super::*;
    use crate::game::data::{EventDef, GameData, RoleDef, SceneDef};
    use serde_json::json;

    fn test_game() -> Game {
        let mut data = GameData::default();
        data.roles.push(RoleDef {
            role_id: 0,
            name: "李逍遥".into(),
            level: 1,
            max_hp: 150,
            max_mp: 100,
            hp: 150,
            mp: 100,
            ..Default::default()
        });
        data.scenes.insert(
            1,
            SceneDef {
                id: 1,
                name: "S1".into(),
                map_id: 1,
                script_enter: "s_keep_enter".into(),
                script_teleport: "s_keep_tele".into(),
                event_start: 1,
                event_end: 1,
            },
        );
        data.events.insert(
            1,
            EventDef {
                id: 1,
                layer: 5,
                state: 1,
                ..Default::default()
            },
        );
        let mut g = Game::new(data);
        g.world = crate::game::World::new_game(&g.data, &mut g.prog, 12345);
        g
    }

    #[test]
    fn d2_delay_uses_80ms_per_unit_and_zero_is_immediate() {
        let mut g = test_game();
        let lbl = g.prog.intern("test_delay");
        let mut fr = Frame::new(ScriptPos::new(lbl, 0), 0, Caller::None, false);

        // a[0] = 0 -> immediate Flow::Next (0 ms)
        let ins0 = Instr { op: 0x0085, a: [0, 0, 0, 0], lbl: [NO_LABEL; 3], has: 1, argc: 1, text: 0, dos_span: 1 };
        assert!(matches!(g.step(&mut fr, &ins0), Flow::Next));

        // a[0] = 5 -> 5 * 80 = 400 ms
        let ins5 = Instr { op: 0x0085, a: [5, 0, 0, 0], lbl: [NO_LABEL; 3], has: 1, argc: 1, text: 0, dos_span: 1 };
        match g.step(&mut fr, &ins5) {
            Flow::Wait(Wait::Timeline(q)) => {
                assert_eq!(q.len(), 1);
                assert!(matches!(q[0], Tl::Sleep(t) if t == ms_to_ticks(400)));
            }
            _ => panic!("expected Timeline sleep(400ms)"),
        }

        // a[0] = 1000 -> capped at 30_000 ms
        let ins_big = Instr { op: 0x0085, a: [1000, 0, 0, 0], lbl: [NO_LABEL; 3], has: 1, argc: 1, text: 0, dos_span: 1 };
        match g.step(&mut fr, &ins_big) {
            Flow::Wait(Wait::Timeline(q)) => {
                assert!(matches!(q[0], Tl::Sleep(t) if t == ms_to_ticks(30_000)));
            }
            _ => panic!("expected capped Timeline sleep(30000ms)"),
        }
    }

    #[test]
    fn d2_branch_random_matches_sdlpal_1_to_100_ge_boundary() {
        let mut g = test_game();
        let tgt = g.prog.intern("jump_target");
        let lbl = g.prog.intern("test_rnd");
        let mut fr = Frame::new(ScriptPos::new(lbl, 0), 0, Caller::None, false);

        // a[0] = 0 (or omitted): RandomLong(1, 100) >= 0 is always true -> always jumps.
        let ins_zero = Instr { op: 0x0006, a: [0, 0, 0, 0], lbl: [NO_LABEL, tgt, NO_LABEL], has: 0, argc: 2, text: 0, dos_span: 1 };
        for _ in 0..50 {
            assert!(matches!(g.step(&mut fr, &ins_zero), Flow::Goto(p) if p.label == tgt));
        }

        // a[0] = 1: RandomLong(1, 100) >= 1 is always true -> always jumps.
        let ins_one = Instr { op: 0x0006, a: [1, 0, 0, 0], lbl: [NO_LABEL, tgt, NO_LABEL], has: 1, argc: 2, text: 0, dos_span: 1 };
        for _ in 0..50 {
            assert!(matches!(g.step(&mut fr, &ins_one), Flow::Goto(p) if p.label == tgt));
        }

        // a[0] = 101: RandomLong(1, 100) >= 101 is always false -> never jumps.
        let ins_101 = Instr { op: 0x0006, a: [101, 0, 0, 0], lbl: [NO_LABEL, tgt, NO_LABEL], has: 1, argc: 2, text: 0, dos_span: 1 };
        for _ in 0..50 {
            assert!(matches!(g.step(&mut fr, &ins_101), Flow::Next));
        }

        // a[0] = 100: RandomLong(1, 100) >= 100 jumps ~1% of the time (exact boundary).
        let ins_100 = Instr { op: 0x0006, a: [100, 0, 0, 0], lbl: [NO_LABEL, tgt, NO_LABEL], has: 1, argc: 2, text: 0, dos_span: 1 };
        let mut jumps = 0;
        for _ in 0..2000 {
            if matches!(g.step(&mut fr, &ins_100), Flow::Goto(p) if p.label == tgt) {
                jumps += 1;
            }
        }
        assert!(jumps > 0 && jumps < 100, "expected ~1% jumps for a[0]=100, got {jumps}/2000");
    }

    #[test]
    fn d2_scene_set_scripts_zero_is_noop_and_event_set_layer_sets_zero() {
        let mut g = test_game();
        let orig_enter = g.world.scenes[&1].enter;
        let orig_tele = g.world.scenes[&1].teleport;
        assert_ne!(orig_enter.label, NO_LABEL);
        assert_ne!(orig_tele, NO_LABEL);

        g.prog
            .load_block(
                "d2_ops",
                &json!([
                    {"op": "scene_set_scripts", "args": [0, 0, 0]},
                    {"op": "event_set_layer", "args": [1]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        assert!(g.run_script("d2_ops", 1));
        g.tick(&crate::game::TickInput::IDLE);

        // 0x006D(0, 0, 0) must be a no-op and preserve scene 1's scripts.
        assert_eq!(g.world.scenes[&1].enter, orig_enter);
        assert_eq!(g.world.scenes[&1].teleport, orig_tele);
        // 0x007E(1) (with omitted/0 layer operand) must unconditionally set layer = 0.
        assert_eq!(g.world.event(1).unwrap().layer, 0);
    }
}
