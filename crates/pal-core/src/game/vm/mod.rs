//! Script VM: executes assembled [`Instr`]s against the [`World`](super::world::World).
//!
//! Semantics are a faithful port of the legacy `site/js/vm/script-vm.js` (`execChain`), with every
//! `await`/`setTimeout` replaced by an explicit [`Wait`] state that is advanced by fixed logic
//! ticks or resolved by a [`HostReply`]. Background ("auto") chains never wait; they run
//! synchronously inside [`Game::tick_auto_scripts`].

mod exec;
mod opcodes_core;
mod opcodes_rpg;

use super::world::{CounterKey, DialogueStyle};
use super::{ms_to_ticks, BattleOutcome, Game, HostCmd, HostReply, FRAME_TICKS};
use crate::isometric::direction_between;
use crate::npc_ai::{is_world_blocked, npc_walk_dir, npc_walk_to_step, NpcWalkOutcome};
use crate::script::{opcode_name, Instr, LabelId, Program, ScriptPos, NO_LABEL};
use std::collections::VecDeque;

/// Where a chain persists its resume position (legacy `updateCaller`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    None,
    Trigger(u16),
    Auto(u16),
    SceneEnter(u16),
    EnemyPreTurn(usize),
    EnemyInTurn(usize),
    MagicSuccess(u16),
    HeroPoison(usize, u16),
    EnemyPoison(usize, u16),
}

/// What started a foreground script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FgKind {
    SceneEnter(u16),
    Event(u16),
    UseItem(u16),
    Battle(i32),
    /// Run an arbitrary block as event `.1` (tools, tests, debug consoles).
    Script(LabelId, u16),
}

/// One step of a timed presentation sequence (fades, delays, wait ticks).
#[derive(Clone, Debug, PartialEq)]
pub enum Tl {
    Alpha(f32),
    Color([u8; 3]),
    CrossfadeStart,
    CrossfadeAlpha(f32),
    Sleep(u32),
    AutoTick,
    FadeInIfNeeded,
    NeedFadeIn(bool),
    CamPanStep(i32, i32),
}

/// Why the foreground script is suspended.
#[derive(Clone, Debug, PartialEq)]
pub enum Wait {
    None,
    /// Host is loading scene assets (`HostCmd::LoadScene` → `HostReply::SceneLoaded`).
    SceneAssets,
    /// Host must load a script chapter (`HostCmd::LoadChapter` → `HostReply::Done`).
    Chapter(u32),
    /// Generic host acknowledgement (RNG cutscene, return to title).
    Host,
    Dialogue,
    Choice { on_no: LabelId },
    DefeatNotice,
    DefeatRetryChoice,
    Modal,
    Battle { on_defeat: LabelId, on_flee: LabelId, prev_music: i32 },
    Timeline(VecDeque<Tl>),
    WalkParty { gx: i32, gy: i32, speed: i32, interval: u32, cd: u32, guard: u32, ride: u16 },
    WalkNpc { ev: u16, gx: i32, gy: i32, spd: i32, interval: u32, leg_key: u64, iter: u32, stall_iters: u32, cd: u32 },
}

#[derive(Clone, Debug)]
pub(crate) struct Frame {
    pos: ScriptPos,
    start: ScriptPos,
    event_id: u16,
    caller: Caller,
    guard: u32,
    max_ops: u32,
    auto: bool,
    /// Frame runs a battle script requested by the battle flow.
    battle_script: bool,
}

impl Frame {
    fn new(pos: ScriptPos, event_id: u16, caller: Caller, auto: bool) -> Self {
        Self { pos, start: pos, event_id, caller, guard: 0, max_ops: if auto { 32 } else { 4000 }, auto, battle_script: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Main,
    ItemTrig { prev_using: bool },
    SceneEnter,
}

pub(crate) struct FgThread {
    pub kind: FgKind,
    stack: Vec<Frame>,
    pub wait: Wait,
    phase: Phase,
    /// Result of the main chain (legacy `runForegroundScript` return value).
    result: bool,
    /// Result of the most recently finished chain in the current phase.
    chain_result: bool,
    /// Battle wait stashed while a battle script frame runs.
    battle_wait: Option<Wait>,
}

/// Control flow produced by one instruction.
enum Flow {
    Next,
    Goto(ScriptPos),
    End(bool),
    Call(Frame),
    Wait(Wait),
}

enum FrameExit {
    End(bool),
    Call(Frame),
    Wait(Wait),
}

const STEP_DELTAS: [(i32, i32); 4] = [(-16, 8), (-16, -8), (16, -8), (16, 8)];

fn fnv_leg_key(s: &str) -> u64 {
    let mut lo: u32 = 0x811c_9dc5;
    let mut hi: u32 = 0x9e37_79b9;
    for (i, c) in s.encode_utf16().enumerate() {
        let c = c as u32;
        lo = (lo ^ c).wrapping_mul(0x0100_0193);
        hi = (hi ^ c.wrapping_add(i as u32)).wrapping_mul(0x85eb_ca6b);
    }
    ((hi as u64) << 32) | lo as u64
}

impl Game {
    // =====================================================================================
    // Foreground thread management
    // =====================================================================================

    pub(crate) fn start_foreground(&mut self, kind: FgKind) {
        if self.fg.is_none()
            && !self.in_title
            && matches!(kind, FgKind::Event(_) | FgKind::Script(_, _))
        {
            // Snapshot clean idle-overworld state BEFORE an event script can mutate events/party
            // and trigger a scripted boss fight (prevents post-defeat soft-locks if retried).
            self.pre_battle_save = Some(self.save_json("pre_event_autosave", "auto"));
        }
        self.vmc.dialogue = DialogueStyle::default();
        self.vmc.item_script_failed = false;
        let mut t = FgThread { kind, stack: Vec::new(), wait: Wait::None, phase: Phase::Main, result: true, chain_result: true, battle_wait: None };
        match kind {
            FgKind::SceneEnter(sid) => {
                if let Some(sc) = self.world.scenes.get(&sid) {
                    if !sc.enter.is_none() {
                        t.stack.push(Frame::new(sc.enter, 0, Caller::SceneEnter(sid), false));
                    }
                }
            }
            FgKind::Event(id) => {
                if let Some(ev) = self.world.event(id) {
                    if ev.interact_anchor.len() >= 2 {
                        let a = ev.interact_anchor.clone();
                        self.world.set_party_tile_pos(a[0], a[1], a.get(2).copied().unwrap_or(0));
                    }
                    let pos = self.world.event(id).map(|e| e.trigger).unwrap_or_default();
                    t.stack.push(Frame::new(pos, id, Caller::Trigger(id), false));
                }
            }
            FgKind::Script(l, ev) => {
                t.stack.push(Frame::new(ScriptPos::new(l, 0), ev, Caller::None, false));
            }
            FgKind::Battle(team) => {
                self.battle_begin(team, true);
                t.wait = Wait::Battle { on_defeat: NO_LABEL, on_flee: NO_LABEL, prev_music: self.world.music_track };
                t.result = true;
                self.fg = Some(t);
                return;
            }
            FgKind::UseItem(item) => {
                let lbl = self.data.items.get(&item).map(|i| i.script_use.clone()).unwrap_or_default();
                let id = self.prog.intern(&lbl);
                if id != NO_LABEL {
                    t.stack.push(Frame::new(ScriptPos::new(id, 0), 0, Caller::None, false));
                }
            }
        }
        self.fg = Some(t);
    }

    /// Start an event's trigger script if nothing else is running (legacy `triggerEvent`).
    pub fn trigger_event(&mut self, id: u16) -> bool {
        if self.fg.is_some() {
            return false;
        }
        match self.world.event(id) {
            Some(ev) if !ev.trigger.is_none() => {}
            _ => return false,
        }
        self.start_foreground(FgKind::Event(id));
        self.run_foreground_tick();
        true
    }

    pub(crate) fn fg_reply(&mut self, r: HostReply) {
        let Some(t) = self.fg.as_mut() else { return };
        let wait = std::mem::replace(&mut t.wait, Wait::None);
        let mut goto: Option<LabelId> = None;
        match (wait, r) {
            (Wait::SceneAssets, HostReply::SceneLoaded) => {
                self.after_scene_loaded();
                // A scene-enter thread that was waiting for its first load has not executed anything yet.
                return self.resume_after_wait(false, None);
            }
            (Wait::Chapter(_), HostReply::Done) => return self.resume_after_wait(false, None),
            (w @ Wait::Battle { .. }, HostReply::ModalDone) => {
                self.battle_victory_ack();
                if let Some(t) = self.fg.as_mut() {
                    t.wait = w;
                }
                return self.run_foreground_tick();
            }
            (Wait::Host, HostReply::Done) | (Wait::Dialogue, HostReply::DialogueDone) | (Wait::Modal, HostReply::ModalDone) => {}
            (Wait::Choice { on_no }, HostReply::Choice(yes)) => {
                if !yes && on_no != NO_LABEL {
                    goto = Some(on_no);
                }
            }
            (Wait::DefeatNotice, HostReply::DialogueDone) => {
                let prompt = self
                    .world
                    .t3(
                        "是否要回到战前重新挑战？",
                        "是否要回到戰前重新挑戰？",
                        "Retry from just before this battle?",
                    )
                    .to_string();
                if let Some(t) = self.fg.as_mut() {
                    t.wait = Wait::DefeatRetryChoice;
                }
                self.emit(HostCmd::ShowDialogue {
                    speaker: String::new(),
                    text: prompt,
                    side: 2,
                    portrait: 0,
                });
                self.emit(HostCmd::AskYesNo);
                return;
            }
            (Wait::DefeatRetryChoice, HostReply::Choice(yes)) => {
                self.emit(HostCmd::HideDialogue);
                if yes {
                    if let Some(snap) = self.pre_battle_save.clone() {
                        if self.load_save_json_keeping_recorder(&snap).is_ok() {
                            let msg = self
                                .world
                                .t3(
                                    "已读取战前自动存档",
                                    "已讀取戰前自動存檔",
                                    "Reloaded pre-battle autosave",
                                )
                                .to_string();
                            self.emit(HostCmd::Toast(msg));
                            return;
                        }
                    }
                }
                self.abort_foreground();
                self.emit(HostCmd::GameOver);
                return;
            }
            (w, _) => {
                // Unexpected reply: keep waiting.
                if let Some(t) = self.fg.as_mut() {
                    t.wait = w;
                }
                return;
            }
        }
        self.resume_after_wait(true, goto);
    }

    /// Continue after a resolved wait: `advance` moves past the waiting instruction.
    fn resume_after_wait(&mut self, advance: bool, goto: Option<LabelId>) {
        if let Some(t) = self.fg.as_mut() {
            if let Some(fr) = t.stack.last_mut() {
                if let Some(l) = goto {
                    fr.pos = ScriptPos::new(l, 0);
                } else if advance {
                    fr.pos.idx += 1;
                }
            }
        }
        self.run_foreground_tick();
    }

    /// Advance timed waits by one tick and run the foreground chain until it waits or finishes.
    pub(crate) fn run_foreground_tick(&mut self) {
        // 1. Timed waits consume this tick.
        let ready = match self.fg.as_ref().map(|t| &t.wait) {
            None => return,
            Some(Wait::None) => true,
            Some(Wait::Timeline(_)) | Some(Wait::WalkParty { .. }) | Some(Wait::WalkNpc { .. }) => self.advance_timed_wait(true),
            Some(Wait::Battle { .. }) => self.advance_battle_wait(),
            Some(_) => false,
        };
        if !ready {
            return;
        }
        // 2. Run instructions.
        let mut budget = 64usize;
        while budget > 0 {
            budget -= 1;
            let Some(t) = self.fg.as_mut() else { return };
            if !matches!(t.wait, Wait::None) {
                return;
            }
            let Some(mut fr) = t.stack.pop() else {
                let res = t.chain_result;
                if !self.fg_chain_finished(res) {
                    return;
                }
                continue;
            };
            match self.run_frame(&mut fr) {
                FrameExit::End(_) if fr.battle_script => {
                    let t = self.fg.as_mut().unwrap();
                    t.wait = t.battle_wait.take().unwrap_or(Wait::None);
                    self.vmc.using_item = false;
                    if let Some(b) = self.battle.as_mut() {
                        b.script_running = false;
                    }
                    if !self.advance_battle_wait() {
                        return;
                    }
                }
                FrameExit::End(res) => {
                    let t = self.fg.as_mut().unwrap();
                    if t.stack.is_empty() {
                        t.chain_result = res;
                    } else if let Some(parent) = t.stack.last_mut() {
                        // Authentic SDLPAL 0x0004 (`script.c:3264-3266`): callee completion always
                        // resumes parent at the next instruction; `0x0041` propagates via
                        // `self.vmc.item_script_failed` without aborting the parent stack.
                        parent.pos.idx += 1;
                    }
                }
                FrameExit::Call(sub) => {
                    let t = self.fg.as_mut().unwrap();
                    if t.stack.len() < Self::MAX_CALL_DEPTH {
                        t.stack.push(fr);
                        t.stack.push(sub);
                    } else {
                        fr.pos.idx += 1;
                        t.stack.push(fr);
                    }
                }
                FrameExit::Wait(w) => {
                    let t = self.fg.as_mut().unwrap();
                    t.stack.push(fr);
                    t.wait = w;
                    // Apply the instantaneous part of timed waits right away.
                    if matches!(self.fg.as_ref().unwrap().wait, Wait::Timeline(_) | Wait::WalkParty { .. } | Wait::WalkNpc { .. })
                        && self.advance_timed_wait(false)
                    {
                        continue;
                    }
                    return;
                }
            }
        }
    }

    /// Advance an in-progress battle (or start one of its scripts). Returns `true` once the battle
    /// is over and the waiting `battle_start` instruction may continue.
    fn advance_battle_wait(&mut self) -> bool {
        // A battle script is pending: run it as a nested foreground frame.
        if let Some((pos, caller)) = self.battle.as_mut().and_then(|b| b.script_request.take()) {
            let t = self.fg.as_mut().unwrap();
            t.battle_wait = Some(std::mem::replace(&mut t.wait, Wait::None));
            let mut fr = Frame::new(pos, 0, caller, false);
            fr.battle_script = true;
            t.stack.push(fr);
            if let Some(b) = self.battle.as_mut() {
                b.script_running = true;
            }
            return true; // let the runner execute the script frame now
        }
        let Some(outcome) = self.battle_tick() else {
            if self.battle.as_ref().map(|b| b.script_request.is_some()).unwrap_or(false) {
                return self.advance_battle_wait();
            }
            return false;
        };
        let t = self.fg.as_mut().unwrap();
        let Wait::Battle { on_defeat, on_flee, prev_music } = std::mem::replace(&mut t.wait, Wait::None) else { return true };
        if prev_music > 0 {
            self.emit(HostCmd::PlayMusic { track: prev_music, looped: true });
        }
        if outcome == BattleOutcome::Defeat {
            // In original DOS PAL (`0x0007`), normal loseable bosses specify `on_defeat: s_9c9b`
            // (`load_last_save`), whereas unwinnable scripted-loss story battles (e.g. 石长老 `s_42a6`,
            // 蝶精彩依 `s_6267`, 锁妖塔 `s_6d0d`) omit `on_defeat` and immediately follow `battle_start`
            // with post-battle cutscene ops (`battle_end_return`, `music_play`, `role_revive`, etc.).
            let has_post_battle_cutscene = self
                .fg
                .as_ref()
                .and_then(|t| t.stack.last())
                .and_then(|fr| self.prog.block(fr.pos.label).map(|blk| (blk, fr.pos.idx as usize)))
                .map(|(blk, idx)| {
                    blk.iter()
                        .skip(idx + 1)
                        .take(4)
                        .any(|ins| {
                            matches!(
                                opcode_name(ins.op),
                                "battle_end_return"
                                    | "role_revive"
                                    | "party_set_roles"
                                    | "music_play"
                                    | "music_stop"
                                    | "scene_set_scripts"
                                    | "event_set_state"
                            )
                        })
                })
                .unwrap_or(false);
            let scripted = matches!(self.fg.as_ref().map(|t| t.kind), Some(FgKind::Battle(_)))
                || on_defeat != NO_LABEL
                || has_post_battle_cutscene;
            if !scripted {
                if self.pre_battle_save.is_some() {
                    let text = self
                        .world
                        .t3(
                            "胜败乃兵家常事，大侠请重新来过。",
                            "勝敗乃兵家常事，大俠請重新來過。",
                            "Victory and defeat are common in battle. Rise again, hero.",
                        )
                        .to_string();
                    if let Some(t) = self.fg.as_mut() {
                        t.wait = Wait::DefeatNotice;
                    }
                    self.emit(HostCmd::ShowDialogue {
                        speaker: String::new(),
                        text,
                        side: 2,
                        portrait: 0,
                    });
                    return false;
                }
                // No pre-battle snapshot available: party wiped out -> game over (review B3).
                self.abort_foreground();
                self.emit(HostCmd::GameOver);
                return false;
            }
            // Scripted losses continue the story: revive fallen heroes at 25 % HP.
            for role in std::mem::take(&mut self.last_battle_heroes) {
                let r = &mut self.world.roles[role];
                if r.hp <= 0 {
                    r.hp = (r.max_hp / 4).max(1);
                }
            }
        }
        let goto = match outcome {
            BattleOutcome::Defeat if on_defeat != NO_LABEL => Some(on_defeat),
            BattleOutcome::Flee if on_flee != NO_LABEL => Some(on_flee),
            _ => None,
        };
        if let Some(fr) = self.fg.as_mut().unwrap().stack.last_mut() {
            match goto {
                Some(l) => fr.pos = ScriptPos::new(l, 0),
                None => fr.pos.idx += 1,
            }
        }
        true
    }

    /// Called when the active chain stack is empty. Returns `true` if another chain was queued.
    fn fg_chain_finished(&mut self, res: bool) -> bool {
        let t = self.fg.as_mut().unwrap();
        let phase = t.phase;
        if let Phase::Main = phase {
            t.result = res;
        }
        t.chain_result = true;
        if let Phase::ItemTrig { prev_using } = phase {
            self.vmc.using_item = prev_using;
        }
        // Item-triggered event chains (`branch_if_not_facing_event`).
        if !matches!(phase, Phase::SceneEnter) {
            while self.vmc.pending_item_triggered_event > 0 {
                let id = std::mem::take(&mut self.vmc.pending_item_triggered_event);
                if let Some(ev) = self.world.event(id) {
                    if ev.state > 0 && ev.vanish_time <= 0 && !ev.trigger.is_none() {
                        let pos = ev.trigger;
                        let prev_using = self.vmc.using_item;
                        self.vmc.using_item = false;
                        let t = self.fg.as_mut().unwrap();
                        t.phase = Phase::ItemTrig { prev_using };
                        t.stack.push(Frame::new(pos, id, Caller::Trigger(id), false));
                        return true;
                    }
                }
            }
        }
        if matches!(phase, Phase::SceneEnter) && !self.vmc.need_fade_in {
            self.world.view.fade_alpha = 0.0;
        }
        if let Some((sid, map_id)) = self.vmc.pending_load_scene.take() {
            // Reset wave on actual scene load (`res.c:238`), after any trailing `PAL_FadeOut`.
            self.world.screen_wave = 0;
            self.emit(HostCmd::LoadScene { scene_id: sid, map_id });
            self.emit(HostCmd::SceneChanged(sid));
            if let Some(t) = self.fg.as_mut() {
                t.wait = Wait::SceneAssets;
            }
            return false;
        }
        if self.vmc.pending_scene_enter {
            self.vmc.pending_scene_enter = false;
            let sid = self.world.scene_id;
            let t = self.fg.as_mut().unwrap();
            t.phase = Phase::SceneEnter;
            if let Some(sc) = self.world.scenes.get(&sid) {
                if !sc.enter.is_none() {
                    t.stack.push(Frame::new(sc.enter, 0, Caller::SceneEnter(sid), false));
                }
            }
            return true;
        }
        self.finish_foreground();
        false
    }

    fn finish_foreground(&mut self) {
        if self.vmc.need_fade_in {
            self.vmc.need_fade_in = false;
            self.vmc.ran_fade_in = true;
            if let Some(t) = self.fg.as_mut() {
                // SDLPAL `scene.c:509-514`: run deferred PAL_FadeIn (600 ms) before returning control.
                t.wait = Wait::Timeline(fade_in_steps(self.vmc.fade_phase_snapped).into_iter().collect());
                return;
            }
        }
        let ran_fade_in = std::mem::take(&mut self.vmc.ran_fade_in);
        let Some(t) = self.fg.take() else { return };
        if self.world.view.fade_alpha > 0.0 {
            self.world.view.fade_alpha = 0.0;
        }
        self.world.view.crossfade_alpha = 0.0;
        self.world.view.cam_override = None;
        self.emit(HostCmd::HideDialogue);
        self.sync_obstacles(0);
        if matches!(t.kind, FgKind::SceneEnter(_)) || matches!(t.phase, Phase::SceneEnter) {
            self.world.view.fade_alpha = 0.0;
            // SDLPAL `game.c:75-85` / `play.c:538`:
            // - After a blocking `PAL_FadeIn` (600 ms), `dwTime` is already in the past -> run immediately (`0`).
            // - After a seamless `SceneEnter` (no fade), `PAL_StartFrame()` returns early -> wait `FRAME_TIME` (`AUTO_TICKS`).
            self.auto_cd = if ran_fade_in { 0 } else { crate::game::AUTO_TICKS };
        } else if matches!(t.kind, FgKind::Event(_)) {
            // SDLPAL `play.c:504`: `UTIL_Delay(50)` after `PAL_RunTriggerScript()` (3 ticks = 60 ms
            // on the 50 Hz clock, not a full 100 ms `FRAME_TIME`).
            self.auto_cd = self.auto_cd.min(3);
            self.vmc.just_finished_event = true;
        }
        match t.kind {
            FgKind::SceneEnter(_) => {}
            FgKind::UseItem(item) => {
                let ok = t.result && !self.vmc.item_script_failed;
                self.vmc.using_item = false;
                self.last_item_result = Some(ok);
                if ok && self.data.items.get(&item).map(|i| i.consumable).unwrap_or(false) {
                    self.world.remove_item(item, 1);
                }
            }
            FgKind::Event(_) | FgKind::Battle(_) | FgKind::Script(..) => {}
        }
        let finished_ev = match t.kind {
            FgKind::Event(id) => Some(id),
            _ => None,
        };
        self.pre_battle_save = None;
        self.on_foreground_end(finished_ev);
    }

    /// Advance a timed wait. `consume` = this call may spend the current tick.
    /// Returns `true` once the wait is finished (and clears it).
    fn advance_timed_wait(&mut self, consume: bool) -> bool {
        let mut wait = match self.fg.as_mut() {
            Some(t) => std::mem::replace(&mut t.wait, Wait::None),
            None => return false,
        };
        let done = match &mut wait {
            Wait::Timeline(q) => self.advance_timeline(q, consume),
            Wait::WalkParty { gx, gy, speed, interval, cd, guard, ride } => {
                if *cd > 0 && (!consume || { *cd -= 1; *cd > 0 }) {
                    false
                } else {
                    let already_at_goal = {
                        let lead = self.world.leader();
                        lead.x == *gx && lead.y == *gy
                    };
                    let finished = self.walk_party_iteration(*gx, *gy, *speed, *ride, guard);
                    if !already_at_goal {
                        // Authentic SDLPAL `PAL_PartyWalkTo` & `PAL_PartyRideEventObject` call
                        // `PAL_GameUpdate(FALSE)` once per `FRAME_TIME` (100 ms) step inside the
                        // `while (xOffset != 0 || yOffset != 0)` loop; skip for zero-distance walks.
                        self.tick_auto_scripts();
                    }
                    if !finished {
                        *cd = *interval;
                    }
                    finished
                }
            }
            Wait::WalkNpc { ev, gx, gy, spd, interval, leg_key: _, iter, stall_iters, cd } => {
                if *cd > 0 && (!consume || { *cd -= 1; *cd > 0 }) {
                    false
                } else {
                    let ev_id = *ev;
                    let r = self.npc_walk_step(ev_id, *gx, *gy, *spd);
                    *iter += 1;
                    if r == 2 {
                        *stall_iters += 1;
                    } else {
                        *stall_iters = 0;
                    }
                    // Cap scripted stall window (~3-6 s at 100-200 ms/step) and snap foreground
                    // scripted `npc_walk_to` (0x0010/11/7C/82) to `(gx, gy)` on arrival or stall.
                    let finished = r == 1 || *stall_iters >= 30 || *iter >= 4096;
                    if finished {
                        if let Some(e) = self.world.event_mut(ev_id) {
                            e.x = *gx;
                            e.y = *gy;
                            e.current_frame = 0;
                        }
                        self.clear_walk_state(ev_id);
                    } else {
                        *cd = *interval;
                    }
                    finished
                }
            }
            _ => true,
        };
        if done {
            if let Some(t) = self.fg.as_mut() {
                if let Some(fr) = t.stack.last_mut() {
                    fr.pos.idx += 1;
                }
            }
            true
        } else {
            if let Some(t) = self.fg.as_mut() {
                t.wait = wait;
            }
            false
        }
    }

    fn advance_timeline(&mut self, q: &mut VecDeque<Tl>, consume: bool) -> bool {
        let mut budget = consume;
        loop {
            let Some(front) = q.front_mut() else { return true };
            if let Tl::Sleep(n) = front {
                if *n == 0 {
                    q.pop_front();
                    continue;
                }
                if !budget {
                    return false;
                }
                budget = false;
                *n -= 1;
                if *n == 0 {
                    q.pop_front();
                    continue;
                }
                return false;
            }
            match q.pop_front().unwrap() {
                Tl::Alpha(a) => self.world.view.fade_alpha = a,
                Tl::Color(c) => self.world.view.fade_color = c,
                Tl::CrossfadeStart => {
                    self.world.view.crossfade_seq = self.world.view.crossfade_seq.wrapping_add(1);
                    self.world.view.crossfade_alpha = 1.0;
                }
                Tl::CrossfadeAlpha(a) => self.world.view.crossfade_alpha = a,
                Tl::AutoTick => self.tick_auto_scripts_no_trigger(),
                Tl::NeedFadeIn(b) => self.vmc.need_fade_in = b,
                Tl::FadeInIfNeeded => {
                    if self.vmc.need_fade_in && !self.vmc.pending_scene_enter {
                        self.vmc.need_fade_in = false;
                        for s in fade_in_steps(self.vmc.fade_phase_snapped).into_iter().rev() {
                            q.push_front(s);
                        }
                    }
                }
                Tl::CamPanStep(dx, dy) => {
                    let lead = self.world.leader();
                    let (cx, cy) = self.world.view.cam_override.unwrap_or((lead.x - 160, lead.y - 112));
                    self.world.view.cam_override = Some((
                        (cx + dx).clamp(0, 2048 - 320),
                        (cy + dy).clamp(0, 2048 - 200),
                    ));
                }
                Tl::Sleep(_) => unreachable!(),
            }
        }
    }
}

fn fade_in_steps(snapped: bool) -> Vec<Tl> {
    // SDLPAL `PAL_FadeOut(1)` ends with a final `UTIL_Delay(10)` at `j == 0` (`palette.c:185`),
    // so `PAL_FadeIn(..., iDelay=1)` (`palette.c:232-261`) starts on odd `j` (`+10 ms` phase)
    // before any blocking modal snaps the clock to a 100 ms boundary (even `j`).
    let mut v = Vec::with_capacity(63);
    for k in 0..=30 {
        let j = if k == 0 {
            0.0
        } else if snapped {
            (k * 2) as f32
        } else {
            (k * 2 - 1) as f32
        };
        v.push(Tl::Alpha(1.0 - j / 64.0));
        v.push(Tl::Sleep(1));
    }
    v.push(Tl::Alpha(0.0));
    v
}

/// Default speaker name (`(zh_cn, zh_tw, en)`) for portrait-bearing `say` steps whose DOS `M.MSG`
/// continuation line omitted an explicit `角色：` prefix (#120).
pub(crate) fn portrait_default_speaker(portrait_id: i32) -> Option<(&'static str, &'static str, &'static str)> {
    match portrait_id {
        1..=10 => Some(("李逍遥", "李逍遙", "Li Xiaoyao")),
        11..=20 | 88 | 91 => Some(("赵灵儿", "趙靈兒", "Zhao Ling'er")),
        21..=25 => Some(("林月如", "林月如", "Lin Yueru")),
        27..=32 => Some(("阿奴", "阿奴", "A-Nu")),
        33..=35 => Some(("秀兰", "秀蘭", "Xiulan")),
        36 => Some(("唐钰", "唐鈺", "Tang Yu")),
        37 => Some(("酒剑仙", "酒劍仙", "Drunken Sword Immortal")),
        39 => Some(("张四", "張四", "Uncle Zhang")),
        40 => Some(("刘晋元", "劉晉元", "Liu Jinyuan")),
        42 => Some(("姬三娘", "姬三娘", "Madam Ji")),
        43 => Some(("天鬼皇", "天鬼皇", "Ghost Emperor")),
        44 => Some(("盖罗娇", "蓋羅嬌", "Gai Luojiao")),
        48..=49 => Some(("彩依", "彩依", "Caiyi")),
        55 => Some(("李大娘", "李大娘", "Auntie Li")),
        60 => Some(("石长老", "石長老", "Elder Shi")),
        63 => Some(("剑圣", "劍聖", "Sword Saint")),
        64 => Some(("林天南", "林天南", "Lin Tiannan")),
        65 => Some(("韩医仙", "韓醫仙", "Doctor Han")),
        69 => Some(("书中仙", "書中仙", "Book Spirit")),
        73 => Some(("巫后", "巫后", "Empress Wu")),
        80..=81 => Some(("拜月教主", "拜月教主", "Moon Cult Leader")),
        82 => Some(("老婆婆", "老婆婆", "Old Granny")),
        87 => Some(("王小虎", "王小虎", "Wang Xiaohu")),
        _ => None,
    }
}

#[cfg(test)]
mod portrait_speaker_tests {
    use super::portrait_default_speaker;

    #[test]
    fn test_portrait_default_speaker_main_cast() {
        assert_eq!(portrait_default_speaker(7), Some(("李逍遥", "李逍遙", "Li Xiaoyao")));
        assert_eq!(portrait_default_speaker(14), Some(("赵灵儿", "趙靈兒", "Zhao Ling'er")));
        assert_eq!(portrait_default_speaker(22), Some(("林月如", "林月如", "Lin Yueru")));
        assert_eq!(portrait_default_speaker(55), Some(("李大娘", "李大娘", "Auntie Li")));
        assert_eq!(portrait_default_speaker(0), None);
    }
}

#[cfg(test)]
mod batch_b_parity_tests {
    use super::super::data::GameData;
    use super::super::world::{Event, PartyMember, Role, Scene};
    use super::super::{Game, HostCmd, TickInput};
    use crate::script::ScriptPos;
    use serde_json::json;

    fn test_game() -> Game {
        let mut g = Game::new(GameData::default());
        g.in_title = false;
        g.world.scene_id = 1;
        g.world.scenes.insert(
            1,
            Scene {
                id: 1,
                map_id: 1,
                enter: ScriptPos::NONE,
                teleport: 0,
                event_start: 1,
                event_end: 10,
            },
        );
        g.world.roles = vec![
            Role {
                role_id: 0,
                hp: 100,
                max_hp: 100,
                mp: 50,
                max_mp: 100,
                ..Default::default()
            },
            Role {
                role_id: 1,
                hp: 0,
                max_hp: 100,
                mp: 10,
                max_mp: 100,
                ..Default::default()
            },
        ];
        g.world.party = vec![
            PartyMember { role_id: 0, x: 320, y: 160, dir: 2, frame: 1 },
            PartyMember { role_id: 1, x: 304, y: 168, dir: 2, frame: 2 },
        ];
        g.world.trail.push_front((320, 160, 2));
        g.world.trail.push_front((304, 168, 2));
        g
    }

    fn run_to_idle(g: &mut Game) {
        for _ in 0..200 {
            if g.fg.is_none() {
                break;
            }
            g.tick(&TickInput::IDLE);
        }
        assert!(g.fg.is_none(), "foreground script did not settle");
    }

    #[test]
    fn test_0041_script_fail_continues_and_call_script_keeps_parent() {
        let mut g = test_game();
        g.prog
            .load_block(
                "callee",
                &json!([
                    {"op": "script_fail"},
                    {"op": "cash_add", "args": [50]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        g.prog
            .load_block(
                "caller",
                &json!([
                    {"op": "call_script", "target": "callee"},
                    {"op": "cash_add", "args": [100]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        assert!(g.run_script("caller", 0));
        run_to_idle(&mut g);
        assert_eq!(g.world.cash, 150, "both callee post-0x0041 and parent post-call ops must execute");
        assert!(g.vmc.item_script_failed, "0x0041 must keep script failure flag set");
    }

    #[test]
    fn test_0002_replace_and_yield_foreground_continues_after_limit() {
        let mut g = test_game();
        g.prog
            .load_block(
                "trig_loop",
                &json!([
                    {"op": "replace_and_yield", "target": "trig_loop", "args": [0, 2]},
                    {"op": "cash_add", "args": [77]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        let lbl = g.prog.intern("trig_loop");
        g.world.events.push(
            Event {
                id: 1,
                state: 2,
                trigger: ScriptPos::new(lbl, 0),
                ..Default::default()
            },
        );
        // 1st trigger: counter 1 < 2 -> yields
        assert!(g.trigger_event(1));
        run_to_idle(&mut g);
        assert_eq!(g.world.cash, 0);
        assert_eq!(g.world.event(1).unwrap().trigger, ScriptPos::new(lbl, 0));

        // 2nd trigger: counter 2 >= 2 -> resets counter and continues to cash_add(77)
        assert!(g.trigger_event(1));
        run_to_idle(&mut g);
        assert_eq!(g.world.cash, 77);
    }

    #[test]
    fn test_search_cone_13_points_and_no_behind_trigger() {
        let mut g = test_game();
        g.prog
            .load_block("talk", &json!([{"op": "cash_add", "args": [10]}, {"op": "end"}]))
            .unwrap();
        let lbl = g.prog.intern("talk");
        // Leader at (320, 160), dir = 2 (NE: +16, -8).
        // Event 1 behind leader at (304, 168), trigger_mode = 3 -> MUST NOT trigger!
        g.world.events.push(
            Event {
                id: 1,
                x: 304,
                y: 168,
                state: 2,
                trigger_mode: 3,
                trigger: ScriptPos::new(lbl, 0),
                sprite_frames: 3,
                current_frame: 2,
                direction: 2,
                ..Default::default()
            },
        );
        assert!(!g.interact_in_front(), "event behind leader must not trigger");

        // Event 2 on leader's own tile (320, 160) with trigger_mode = 1 -> MUST trigger!
        g.world.events.push(
            Event {
                id: 2,
                x: 320,
                y: 160,
                state: 1,
                trigger_mode: 1,
                trigger: ScriptPos::new(lbl, 0),
                sprite_frames: 3,
                current_frame: 2,
                direction: 1,
                ..Default::default()
            },
        );
        assert!(g.interact_in_front(), "mode 1 on leader's own tile must trigger");
        run_to_idle(&mut g);
        assert_eq!(g.world.cash, 10);
        let ev2 = g.world.event(2).unwrap();
        assert_eq!(ev2.current_frame, 0, "search trigger must reset directional NPC frame to 0");
        assert_eq!(ev2.direction, 0, "NPC must turn to face party (opposite of NE=2 -> SW=0)");
        assert!(g.world.party.iter().all(|m| m.frame == 0 && m.dir == 2));

        // Hide ev2 and place ev3 4 half-tiles ahead (320 + 64, 160 - 32) = (384, 128), trigger_mode = 3
        g.world.event_mut(2).unwrap().state = 0;
        g.world.events.push(
            Event {
                id: 3,
                x: 384,
                y: 128,
                state: 2,
                trigger_mode: 3,
                trigger: ScriptPos::new(lbl, 0),
                ..Default::default()
            },
        );
        assert!(g.interact_in_front(), "mode 3 must reach 4 half-tiles forward");
        run_to_idle(&mut g);
        assert_eq!(g.world.cash, 20);
    }

    #[test]
    fn test_004b_negative_vanish_and_0052_positive_vanish() {
        let mut g = test_game();
        g.prog
            .load_block("v_short", &json!([{"op": "npc_vanish_short"}, {"op": "end"}]))
            .unwrap();
        g.prog
            .load_block("v_ticks", &json!([{"op": "npc_vanish_ticks", "args": [3]}, {"op": "end"}]))
            .unwrap();
        g.world.events.push(
            Event {
                id: 1,
                x: 320,
                y: 160,
                state: 2,
                sprite_id: 10,
                ..Default::default()
            },
        );
        assert!(g.run_script("v_short", 1));
        run_to_idle(&mut g);
        assert_eq!(g.world.event(1).unwrap().vanish_time, -15);
        assert_eq!(g.world.event(1).unwrap().state, 2);

        // Increments unconditionally toward 0 even on-screen
        for _ in 0..15 {
            g.tick_auto_scripts();
        }
        assert_eq!(g.world.event(1).unwrap().vanish_time, 0);

        // 0x0052 negates state and sets positive vanish_time
        assert!(g.run_script("v_ticks", 1));
        run_to_idle(&mut g);
        assert_eq!(g.world.event(1).unwrap().state, -2);
        assert_eq!(g.world.event(1).unwrap().vanish_time, 3);
        for _ in 0..5 {
            g.tick_auto_scripts();
        }
        // Still on-screen -> stays hidden (state < 0)
        assert_eq!(g.world.event(1).unwrap().vanish_time, 0);
        assert_eq!(g.world.event(1).unwrap().state, -2);

        // Move off-screen -> restores state = 2 and current_frame = 0
        g.world.event_mut(1).unwrap().x = 1800;
        g.world.event_mut(1).unwrap().current_frame = 2;
        g.tick_auto_scripts();
        assert_eq!(g.world.event(1).unwrap().state, 2);
        assert_eq!(g.world.event(1).unwrap().current_frame, 0);
    }

    #[test]
    fn test_0014_0015_0043_006e_0062_001c_opcodes_and_push_aside() {
        let mut g = test_game();
        g.world.party_layer = 2;
        g.world.chase_alert_cycles = 100;
        g.world.chase_alert_range = 3;
        g.world.events.push(
            Event {
                id: 1,
                x: 400,
                y: 200,
                state: 2,
                direction: 3,
                current_frame: 1,
                ..Default::default()
            },
        );
        g.prog
            .load_block(
                "ops_check",
                &json!([
                    {"op": "npc_set_frame", "args": [5]},
                    {"op": "party_set_dir_frame", "args": [1, 2, 1]},
                    {"op": "music_play", "args": [12, 2]},
                    {"op": "music_play", "args": [13, 1]},
                    {"op": "party_walk_step", "args": [-16, 8, 0]},
                    {"op": "npc_chase_stop_ticks", "args": [30]},
                    {"op": "party_heal_mp", "args": [1, 40]},
                    {"op": "end"}
                ]),
            )
            .unwrap();
        assert!(g.run_script("ops_check", 1));
        run_to_idle(&mut g);

        // 0x0014: resets direction to 0
        let ev1 = g.world.event(1).unwrap();
        assert_eq!(ev1.current_frame, 5);
        assert_eq!(ev1.direction, 0);

        // 0x0015: only slot 1 updated, slot 0 preserved dir=2 (and 0x006E preserved dir=2!)
        assert_eq!(g.world.party[0].dir, 2);
        assert_eq!(g.world.party_layer, 0);

        // 0x0043: a[1]==2 loops, a[1]==1 does not loop
        let cmds = g.drain_cmds();
        assert!(cmds.contains(&HostCmd::PlayMusic { track: 12, looped: true }));
        assert!(cmds.contains(&HostCmd::PlayMusic { track: 13, looped: false }));

        // 0x0062: clears alert boost
        assert_eq!(g.world.chase_disabled_ticks, 30);
        assert_eq!(g.world.chase_alert_cycles, 0);
        assert_eq!(g.world.chase_alert_range, 1);

        // 0x001C: role 0 (hp=100) gained MP, role 1 (hp=0 KO'd) did NOT gain MP
        assert_eq!(g.world.roles[0].mp, 90);
        assert_eq!(g.world.roles[1].mp, 10);

        // Solid NPC push-aside: place solid visible NPC on leader's exact tile
        let lx = g.world.leader().x;
        let ly = g.world.leader().y;
        g.world.events.push(
            Event {
                id: 2,
                x: lx,
                y: ly,
                state: 2,
                sprite_id: 20,
                direction: 0,
                ..Default::default()
            },
        );
        g.tick_auto_scripts();
        // (ev.direction + 1) % 4 == 1 => (-16, -8)
        assert_eq!((g.world.leader().x, g.world.leader().y), (lx - 16, ly - 8));
        assert!(g.world.party.iter().all(|m| m.frame == 0));
    }
}
