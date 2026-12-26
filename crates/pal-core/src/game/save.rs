//! Save games and the render projection.
//!
//! Saves use the same JSON layout as the legacy `GameState.serializeSave()` (version 1) so
//! existing browser `localStorage` slots keep loading, plus core-only fields (`rng`, chase state)
//! that make a save a complete deterministic snapshot.

use super::world::{CounterKey, Event, PartyMember, Role, EQUIP_SLOTS, STAT_KEYS};
use super::Game;
use crate::script::{ScriptPos, NO_LABEL};
use crate::state::{EventState, GameState, PartyMember as RenderMember, SceneState};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

fn i(v: &Value) -> i32 {
    v.as_i64().map(|x| x as i32).or_else(|| v.as_f64().map(|x| x as i32)).unwrap_or(0)
}

impl Game {
    fn label_str(&self, pos: ScriptPos) -> String {
        self.prog.label_name(pos.label).to_string()
    }

    /// Serialize the full world state (legacy save format v1 + core extensions).
    pub fn save_json(&self, note: &str, saved_at: &str) -> Value {
        let w = &self.world;
        let mut scene_diffs = Vec::new();
        for sc in w.scenes.values() {
            let Some(base) = self.data.scenes.get(&sc.id) else { continue };
            let enter = self.label_str(sc.enter);
            let tp = self.prog.label_name(sc.teleport).to_string();
            if sc.map_id != base.map_id || enter != base.script_enter || tp != base.script_teleport || sc.enter.idx != 0 {
                scene_diffs.push(json!([sc.id, sc.map_id, enter, tp, sc.enter.idx]));
            }
        }
        let mut event_diffs = Vec::new();
        for ev in &w.events {
            let Some(b) = self.data.events.get(&ev.id) else { continue };
            let trig = self.label_str(ev.trigger);
            let auto = self.label_str(ev.auto);
            if ev.x != b.x
                || ev.y != b.y
                || ev.layer != b.layer
                || ev.state != b.state
                || ev.direction != b.direction
                || ev.current_frame != b.current_frame
                || ev.sprite_id != b.sprite_id
                || ev.sprite_frames != b.sprite_frames
                || trig != b.script_trigger
                || auto != b.script_auto
                || ev.vanish_time != b.vanish_time
                || ev.trigger_mode != b.trigger_mode
                || ev.trigger.idx != 0
                || ev.auto.idx != 0
                || ev.idle_auto != 0
                || ev.spawn.is_some()
            {
                let mut obj = json!({
                    "id": ev.id, "x": ev.x, "y": ev.y, "ly": ev.layer, "st": ev.state, "d": ev.direction,
                    "cf": ev.current_frame, "sp": ev.sprite_id, "st_scr": trig, "sa_scr": auto,
                    "vt": ev.vanish_time, "tm": ev.trigger_mode, "to": ev.trigger.idx, "ao": ev.auto.idx,
                });
                if ev.idle_auto != 0 {
                    obj["ia"] = json!(ev.idle_auto);
                }
                if ev.sprite_frames != b.sprite_frames {
                    obj["sf"] = json!(ev.sprite_frames);
                }
                if let Some((sx, sy)) = ev.spawn {
                    obj["sx"] = json!(sx);
                    obj["sy"] = json!(sy);
                }
                event_diffs.push(obj);
            }
        }
        let roles: Vec<Value> = w.roles.iter().map(role_json).collect();
        let mut counters: Vec<(String, i32)> = w
            .script_counters
            .iter()
            .map(|(k, &v)| {
                let base = format!("{}:{}:{}", k.event_id, self.prog.label_name(k.pos.label), k.pos.idx);
                (if k.wait { format!("wait:{base}") } else { base }, v)
            })
            .collect();
        counters.sort();
        let mut magic_pos: Vec<(u16, String, u32)> = w
            .magic_script_pos
            .iter()
            .filter(|(_, pos)| !pos.is_none())
            .map(|(&mid, &pos)| (mid, self.prog.label_name(pos.label).to_string(), pos.idx))
            .collect();
        magic_pos.sort_by_key(|(mid, _, _)| *mid);
        let mut hero_poison_pos: Vec<(usize, u16, String, u32)> = w
            .hero_poison_pos
            .iter()
            .filter(|(_, pos)| !pos.is_none())
            .map(|(&(rid, pid), &pos)| (rid, pid, self.prog.label_name(pos.label).to_string(), pos.idx))
            .collect();
        hero_poison_pos.sort_by_key(|(rid, pid, _, _)| (*rid, *pid));
        let scene_name = w
            .current_scene()
            .and_then(|s| self.data.scenes.get(&s.id))
            .map(|s| s.name.clone())
            .unwrap_or_else(|| format!("场景 #{}", w.scene_id));
        json!({
            "version": 1,
            "core": 1,
            "savedAt": saved_at,
            "sceneName": scene_name,
            "note": note,
            "sceneId": w.scene_id,
            "musicTrack": w.music_track,
            "battleMusicTrack": w.battle_music_track,
            "battlefieldId": w.battlefield_id,
            "cash": w.cash,
            "partyLayer": w.party_layer,
            "partyStepPhase": w.party_step_phase,
            "party": w.party.iter().map(|m| json!({"roleId": m.role_id, "x": m.x, "y": m.y, "dir": m.dir, "frame": m.frame})).collect::<Vec<_>>(),
            "trail": w.trail.iter().map(|&(x, y, d)| json!([x, y, d])).collect::<Vec<_>>(),
            "roles": roles,
            "inventory": w.inventory.iter().map(|(&k, &v)| json!([k, v])).collect::<Vec<_>>(),
            "scriptCounters": counters.into_iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
            "objectScripts": w.object_scripts.iter().map(|(&k, &v)| json!([k, self.prog.label_name(v)])).collect::<Vec<_>>(),
            "objectScriptSlots": w.object_script_slots.iter().map(|(&(oid, slot), &v)| json!([oid, slot, self.prog.label_name(v)])).collect::<Vec<_>>(),
            "magicScriptPos": magic_pos.into_iter().map(|(id, lbl, idx)| json!([id, lbl, idx])).collect::<Vec<_>>(),
            "heroPoisonPos": hero_poison_pos.into_iter().map(|(rid, pid, lbl, idx)| json!([rid, pid, lbl, idx])).collect::<Vec<_>>(),
            "gourdEssences": w.gourd_essences,
            "collectValue": w.collect_value,
            "followerSprites": w.follower_sprites,
            "nightPalette": w.night_palette,
            "paletteId": w.palette_id,
            "screenWave": w.screen_wave,
            "chaseAlertRange": w.chase_alert_range,
            "chaseAlertCycles": w.chase_alert_cycles,
            "chaseDisabledTicks": w.chase_disabled_ticks,
            "rng": w.rng.state,
            "sceneDiffs": scene_diffs,
            "eventDiffs": event_diffs,
        })
    }

    /// Restore a save produced by [`Game::save_json`] or the legacy JS runtime.
    /// The host must then call [`Game::enter_scene`]`(scene, false)` (done here) and service
    /// the resulting `LoadScene` command.
    pub fn load_save_json(&mut self, data: &Value) -> Result<(), String> {
        self.load_save_json_inner(data, true)
    }

    /// Load a save JSON without resetting `self.recorder` or `self.tick_count` (used for
    /// pre-battle defeat retry and checkpoint jumps during replay playback).
    pub fn load_save_json_keeping_recorder(&mut self, data: &Value) -> Result<(), String> {
        self.load_save_json_inner(data, false)
    }

    fn load_save_json_inner(&mut self, data: &Value, reset_recorder: bool) -> Result<(), String> {
        let ver = data.get("version").and_then(Value::as_i64).unwrap_or(0);
        if ver != 1 && ver != 2 {
            return Err(format!("unsupported save version {ver}"));
        }
        let scene_id = data.get("sceneId").and_then(Value::as_u64).ok_or("missing sceneId")? as u16;
        if !self.data.scenes.is_empty() && !self.data.scenes.contains_key(&scene_id) {
            return Err(format!("unknown sceneId {scene_id}"));
        }
        let party = data.get("party").and_then(Value::as_array).ok_or("missing party")?;
        let roles = data.get("roles").and_then(Value::as_array).ok_or("missing roles")?;
        if party.is_empty() || party.len() > 6 {
            return Err("invalid party length".into());
        }
        // Build and validate into a temporary World before aborting/mutating self.world.
        let seed = data.get("rng").and_then(Value::as_u64).unwrap_or(self.world.rng.state as u64) as u32;
        let mut next_world = super::world::World::new_game(&self.data, &mut self.prog, seed);
        // `save_json` stores raw `rng.state`, so restore it directly instead of re-hashing via `GameRng::new`.
        next_world.rng.state = seed;
        let role_count = next_world.roles.len();
        let parsed_party: Vec<PartyMember> = party
            .iter()
            .take(6)
            .filter_map(|m| {
                let raw_id = i(&m["roleId"]);
                if raw_id < 0 || (raw_id as usize) >= role_count {
                    return None;
                }
                Some(PartyMember {
                    role_id: raw_id as u16,
                    x: i(&m["x"]).clamp(0, 2048),
                    y: i(&m["y"]).clamp(0, 2048),
                    dir: (i(&m["dir"]) & 3) as u8,
                    frame: (i(&m["frame"]).clamp(0, 255)) as u8,
                })
            })
            .collect();
        if parsed_party.is_empty() {
            return Err("empty or out-of-range party".into());
        }
        let prev_lang = self.world.lang;
        self.abort_foreground();
        self.world = next_world;
        self.world.set_lang(prev_lang);
        let w = &mut self.world;
        w.scene_id = scene_id;
        w.music_track = data.get("musicTrack").map(i).unwrap_or(0);
        w.battle_music_track = data.get("battleMusicTrack").map(i).filter(|&v| v != 0).unwrap_or(4);
        w.battlefield_id = data.get("battlefieldId").map(i).unwrap_or(0);
        w.cash = data.get("cash").map(i).unwrap_or(0).max(0) as u32;
        w.party_layer = data.get("partyLayer").map(i).unwrap_or(0);
        w.party_step_phase = data.get("partyStepPhase").map(i).unwrap_or(0) as u8;
        w.night_palette = data.get("nightPalette").and_then(Value::as_bool).unwrap_or(false);
        w.palette_id = data.get("paletteId").map(i).unwrap_or(0);
        w.screen_wave = data.get("screenWave").map(i).unwrap_or(0);
        w.chase_alert_range = data.get("chaseAlertRange").map(i).unwrap_or(3).max(0);
        w.chase_alert_cycles = data.get("chaseAlertCycles").map(i).unwrap_or(0).max(0);
        w.chase_disabled_ticks = data.get("chaseDisabledTicks").map(i).unwrap_or(0).max(0);
        w.collect_value = data.get("collectValue").map(i).unwrap_or(0).clamp(0, u16::MAX as i32) as u16;
        w.party = parsed_party;
        w.trail.clear();
        if let Some(arr) = data.get("trail").and_then(Value::as_array) {
            for item in arr.iter().take(24) {
                if let Some(t) = item.as_array() {
                    if t.len() >= 2 {
                        let tx = i(&t[0]);
                        let ty = i(&t[1]);
                        let td = (t.get(2).map(i).unwrap_or(0) & 3) as u8;
                        w.trail.push_back((tx, ty, td));
                    }
                }
            }
        }
        // Legacy JSON saves without `trail` (#249): seed trail from party positions in party order
        // so step 1 never teleports followers onto the leader.
        if w.trail.is_empty() && w.party.len() > 1 {
            for m in &w.party {
                w.trail.push_back((m.x, m.y, m.dir));
            }
        }
        let mut roles_need_base_sync = Vec::new();
        for (idx, r) in roles.iter().take(16).enumerate() {
            if let Some(dst) = w.roles.get_mut(idx) {
                let had_base_stats = apply_role_json(dst, r);
                dst.level = dst.level.clamp(0, 99);
                dst.max_hp = dst.max_hp.clamp(0, u16::MAX as i32);
                dst.max_mp = dst.max_mp.clamp(0, u16::MAX as i32);
                dst.hp = dst.hp.clamp(0, u16::MAX as i32);
                dst.mp = dst.mp.clamp(0, u16::MAX as i32);
                if !had_base_stats {
                    roles_need_base_sync.push(idx);
                }
            }
        }
        w.inventory = data
            .get("inventory")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .take(512)
                    .filter_map(|p| Some((i(p.get(0)?) as u16, i(p.get(1)?).clamp(0, u16::MAX as i32))))
                    .filter(|&(_, n)| n > 0)
                    .collect()
            })
            .unwrap_or_default();
        w.gourd_essences = data
            .get("gourdEssences")
            .and_then(Value::as_array)
            .map(|a| a.iter().take(256).map(|v| i(v) as u16).collect())
            .unwrap_or_default();
        w.follower_sprites = data
            .get("followerSprites")
            .and_then(Value::as_array)
            .map(|a| a.iter().take(16).map(|v| i(v) as u16).collect())
            .unwrap_or_default();

        let counters: Vec<(String, i32)> = data
            .get("scriptCounters")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .take(4096)
                    .filter_map(|p| Some((p.get(0)?.as_str()?.to_string(), i(p.get(1)?))))
                    .collect()
            })
            .unwrap_or_default();
        for (k, v) in counters {
            let (wait, rest) = match k.strip_prefix("wait:") {
                Some(r) => (true, r),
                None => (false, k.as_str()),
            };
            let mut parts = rest.splitn(3, ':');
            let (Some(ev), Some(lbl), Some(idx)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let pos = ScriptPos::new(self.prog.intern(lbl), idx.parse().unwrap_or(0));
            self.world.script_counters.insert(CounterKey { wait, event_id: ev.parse().unwrap_or(0), pos }, v);
        }
        let objs: Vec<(i32, String)> = data
            .get("objectScripts")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .take(1024)
                    .filter_map(|p| Some((i(p.get(0)?), p.get(1)?.as_str().unwrap_or("").to_string())))
                    .collect()
            })
            .unwrap_or_default();
        for (k, l) in objs {
            let id = self.prog.intern(&l);
            self.world.object_scripts.insert(k, id);
        }
        let obj_slots: Vec<(i32, i32, String)> = data
            .get("objectScriptSlots")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .take(1024)
                    .filter_map(|p| Some((i(p.get(0)?), i(p.get(1)?), p.get(2)?.as_str().unwrap_or("").to_string())))
                    .collect()
            })
            .unwrap_or_default();
        for (oid, slot, l) in obj_slots {
            let id = self.prog.intern(&l);
            self.world.object_script_slots.insert((oid, slot), id);
        }
        let mpos: Vec<(u16, String, u32)> = data
            .get("magicScriptPos")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .take(512)
                    .filter_map(|p| {
                        let mid = i(p.get(0)?).max(0) as u16;
                        let lbl = p.get(1)?.as_str()?.to_string();
                        let idx = i(p.get(2)?).max(0) as u32;
                        Some((mid, lbl, idx))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (mid, lbl, idx) in mpos {
            let lid = self.prog.intern(&lbl);
            if lid != NO_LABEL {
                self.world.magic_script_pos.insert(mid, ScriptPos::new(lid, idx));
            }
        }
        let ppos: Vec<(usize, u16, String, u32)> = data
            .get("heroPoisonPos")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .take(512)
                    .filter_map(|p| {
                        let rid = i(p.get(0)?).max(0) as usize;
                        let pid = i(p.get(1)?).max(0) as u16;
                        let lbl = p.get(2)?.as_str()?.to_string();
                        let idx = i(p.get(3)?).max(0) as u32;
                        Some((rid, pid, lbl, idx))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (rid, pid, lbl, idx) in ppos {
            let lid = self.prog.intern(&lbl);
            if lid != NO_LABEL {
                self.world.hero_poison_pos.insert((rid, pid), ScriptPos::new(lid, idx));
            }
        }
        for d in data
            .get("sceneDiffs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(512)
        {
            let Some(a) = d.as_array() else { continue };
            let sid = a.first().map(i).unwrap_or(0) as u16;
            let enter = a.get(2).and_then(Value::as_str).unwrap_or("").to_string();
            let tp = a.get(3).and_then(Value::as_str).unwrap_or("").to_string();
            let (el, tl) = (self.prog.intern(&enter), self.prog.intern(&tp));
            if let Some(sc) = self.world.scenes.get_mut(&sid) {
                sc.map_id = a.get(1).map(i).unwrap_or(0) as u16;
                sc.enter = ScriptPos::new(el, a.get(4).map(i).unwrap_or(0).max(0) as u32);
                sc.teleport = tl;
            }
        }
        self.world.mark_scenes_dirty();
        for d in data
            .get("eventDiffs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(8192)
        {
            let id = d.get("id").map(i).unwrap_or(0) as u16;
            let s = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let (tl, al) = (self.prog.intern(&s("st_scr")), self.prog.intern(&s("sa_scr")));
            let Some(ev) = self.world.event_mut(id) else { continue };
            let n = |k: &str, dflt: i32| d.get(k).map(i).unwrap_or(dflt);
            ev.x = n("x", ev.x);
            ev.y = n("y", ev.y);
            ev.layer = n("ly", ev.layer);
            ev.state = n("st", ev.state);
            ev.direction = n("d", ev.direction);
            ev.current_frame = n("cf", ev.current_frame);
            ev.sprite_id = n("sp", ev.sprite_id as i32) as u16;
            if let Some(sf) = d.get("sf") {
                ev.sprite_frames = i(sf);
            }
            if let Some(ia) = d.get("ia") {
                ev.idle_auto = i(ia);
            }
            if let (Some(sx), Some(sy)) = (d.get("sx"), d.get("sy")) {
                ev.spawn = Some((i(sx), i(sy)));
            }
            ev.vanish_time = n("vt", ev.vanish_time);
            ev.trigger_mode = n("tm", ev.trigger_mode);
            ev.trigger = ScriptPos::new(tl, n("to", 0).max(0) as u32);
            ev.auto = ScriptPos::new(al, n("ao", 0).max(0) as u32);
        }
        for rid in roles_need_base_sync {
            self.sync_base_stats_from_effective(rid);
        }
        let prev_tick = self.tick_count;
        self.reset_runtime();
        if reset_recorder {
            self.debug_mode = false;
            self.god_mode = false;
            let label = self.scene_label(scene_id);
            self.recorder.reset_with_anchor(
                prev_tick,
                scene_id,
                label,
                super::replay_rec::ReplayAnchor::SaveJson(data.clone()),
            );
            self.recorder.seg_start_abs_tick = 0;
        } else {
            self.tick_count = prev_tick;
        }
        if self.world.music_track > 0 {
            let track = self.world.music_track;
            self.emit(super::HostCmd::PlayMusic { track, looped: true });
        }
        self.recompute_all_equip_effects();
        self.enter_scene(scene_id, false);
        // Loading a save is not a scene transition; clear `just_changed_scene` so the first
        // post-load foreground script finishes identically to the live session (#272).
        self.just_changed_scene = false;
        Ok(())
    }

    /// Load an original 1995 DOS `.rpg` save (`183,488` bytes).
    pub fn load_dos_rpg(&mut self, buf: &[u8]) -> Result<(), String> {
        let mut gs = GameState::new();
        gs.load_dos_rpg(buf).map_err(str::to_string)?;
        let prev_lang = self.world.lang;
        self.abort_foreground();
        self.debug_mode = false;
        self.god_mode = false;
        // Deterministic RNG seed derived from the .rpg bytes (FNV-1a 32-bit, non-zero) so loading
        // the same DOS .rpg twice behaves identically regardless of prior session state (#264).
        let mut h: u32 = 0x811c_9dc5;
        for &b in buf {
            h ^= b as u32;
            h = h.wrapping_mul(0x0100_0193);
        }
        let seed = if h == 0 { 1 } else { h };
        self.world = super::world::World::new_game(&self.data, &mut self.prog, seed);
        self.world.set_lang(prev_lang);
        let lbl = |prog: &mut crate::script::Program, addr: u16| -> ScriptPos {
            if addr == 0 {
                return ScriptPos::NONE;
            }
            let name = format!("s_{addr:04x}");
            prog.resolve_entry(&name).unwrap_or_else(|| ScriptPos::new(prog.intern(&name), 0))
        };
        let w = &mut self.world;
        w.scene_id = gs.scene_id;
        w.night_palette = gs.night_palette;
        w.music_track = gs.music_track as i32;
        w.battle_music_track = gs.battle_music_track as i32;
        w.battlefield_id = gs.battlefield_id as i32;
        w.screen_wave = gs.screen_wave as i32;
        w.cash = gs.cash;
        w.collect_value = gs.collect_value;
        w.party_layer = gs.party_layer;
        w.chase_alert_range = gs.chase_range as i32;
        w.chase_alert_cycles = gs.chase_speed_change_cycles as i32;
        if !gs.party.is_empty() {
            w.party = gs.party.iter().map(|p| PartyMember { role_id: p.role_id, x: p.x, y: p.y, dir: p.dir, frame: p.frame }).collect();
        }
        w.trail.clear();
        for &(tx, ty, td) in &gs.trail {
            w.trail.push_back((tx, ty, td));
        }
        w.follower_sprites = gs.follower_sprites.clone();
        for (dst, src) in w.roles.iter_mut().zip(gs.roles.iter()) {
            dst.avatar_rgm = src.avatar_rgm;
            dst.battle_sprite_f = src.battle_sprite_f;
            dst.base_battle_sprite_f = src.battle_sprite_f;
            dst.walk_sprite_mgo = src.walk_sprite_mgo;
            dst.attack_all = src.attack_all;
            dst.level = src.level as i32;
            dst.exp = src.exp as i32;
            dst.max_hp = src.max_hp as i32;
            dst.max_mp = src.max_mp as i32;
            dst.hp = src.hp as i32;
            dst.mp = src.mp as i32;
            dst.equipment = src.equipment;
            dst.stats = src.stats.map(|v| v as i32);
            dst.base_stats = dst.stats;
            dst.innate_poison_resist = src.poison_resist as i32;
            for e in 0..5 {
                dst.innate_elem_resist[e] = src.elem_resist[e] as i32;
            }
            dst.covered_by = if src.covered_by < 6 {
                Some(src.covered_by as u8)
            } else {
                None
            };
            dst.magics = src.magics.clone();
            dst.coop_magic = src.coop_magic;
            dst.base_coop_magic = src.coop_magic;
            dst.poisons = src.poisons.clone();
        }
        w.inventory = gs.inventory.iter().map(|(&k, &v)| (k, v as i32)).collect();
        w.inventory_order = gs.inventory_order.clone();
        // Restore modified runtime scripts from DOS SAVEDGAME.rgObject[600] (#264):
        // - Magic `wScriptOnSuccess` (e.g. 酒神咒 #370 remaining-uses resume address)
        // - Item `wScriptOnUse`
        // - Enemy `wScriptOnTurnStart` (slot 0), `wScriptOnBattleEnd` (slot 1), `wScriptOnReady` (slot 2)
        for (&obj_id, &[w0, w2, w3, w4]) in &gs.object_entries {
            if let Some(md) = self.data.magics.get(&obj_id) {
                if w2 > 0 {
                    let name = format!("s_{w2:04x}");
                    if name != md.script_success {
                        let pos = lbl(&mut self.prog, w2);
                        self.world.object_scripts.insert(obj_id as i32, pos.label);
                        if !pos.is_none() {
                            self.world.magic_script_pos.insert(obj_id, pos);
                        }
                    }
                } else if !md.script_success.is_empty() {
                    self.world.object_scripts.insert(obj_id as i32, NO_LABEL);
                    self.world.magic_script_pos.insert(obj_id, ScriptPos::NONE);
                }
            } else if let Some(it) = self.data.items.get(&obj_id) {
                if w2 > 0 {
                    let name = format!("s_{w2:04x}");
                    if name != it.script_use {
                        let pos = lbl(&mut self.prog, w2);
                        self.world.object_scripts.insert(obj_id as i32, pos.label);
                    }
                }
            } else if !self.data.poisons.contains_key(&obj_id) {
                let ed = self
                    .data
                    .enemies
                    .get(&w0)
                    .or_else(|| self.data.enemies.get(&obj_id));
                if let Some(ed) = ed {
                    if w2 > 0 {
                        let name = format!("s_{w2:04x}");
                        if name != ed.script_pre_turn {
                            let pos = lbl(&mut self.prog, w2);
                            self.world.object_scripts.insert(obj_id as i32, pos.label);
                        }
                    } else if !ed.script_pre_turn.is_empty() {
                        self.world.object_scripts.insert(obj_id as i32, NO_LABEL);
                    }
                    if w3 > 0 {
                        let name = format!("s_{w3:04x}");
                        if name != ed.script_post_battle {
                            let pos = lbl(&mut self.prog, w3);
                            self.world.object_script_slots.insert((obj_id as i32, 1), pos.label);
                        }
                    } else if !ed.script_post_battle.is_empty() {
                        self.world.object_script_slots.insert((obj_id as i32, 1), NO_LABEL);
                    }
                    if w4 > 0 {
                        let name = format!("s_{w4:04x}");
                        if name != ed.script_in_turn {
                            let pos = lbl(&mut self.prog, w4);
                            self.world.object_script_slots.insert((obj_id as i32, 2), pos.label);
                        }
                    } else if !ed.script_in_turn.is_empty() {
                        self.world.object_script_slots.insert((obj_id as i32, 2), NO_LABEL);
                    }
                }
            }
        }
        for s in &gs.scenes {
            let enter = lbl(&mut self.prog, s.script_enter);
            let tp = lbl(&mut self.prog, s.script_teleport).label;
            if let Some(sc) = self.world.scenes.get_mut(&s.id) {
                sc.map_id = s.map_id;
                sc.enter = enter;
                sc.teleport = tp;
            }
        }
        self.world.mark_scenes_dirty();
        for e in &gs.events {
            let trig = lbl(&mut self.prog, e.script_trigger);
            let auto = lbl(&mut self.prog, e.script_auto);
            if let Some(ev) = self.world.event_mut(e.id) {
                ev.vanish_time = e.vanish_time as i32;
                ev.x = e.x as i32;
                ev.y = e.y as i32;
                ev.layer = e.layer as i32;
                ev.trigger = trig;
                ev.auto = auto;
                ev.state = e.state as i32;
                ev.trigger_mode = e.trigger_mode as i32;
                ev.sprite_id = e.sprite_id;
                ev.sprite_frames = e.sprite_frames as i32;
                ev.direction = e.dir as i32;
                ev.current_frame = e.current_frame as i32;
                ev.idle_auto = e.script_idle_auto as i32;
            }
        }
        let prev_tick = self.tick_count;
        self.reset_runtime();
        // SDLPAL `PAL_InitGameData` + `PAL_UpdateEquipments`: DOS `.rpg` `PlayerRoles` stores base stats;
        // add equipped gear bonuses on top (#271), preserving `rgwAttackAll` from the save.
        self.recompute_all_equip_effects();
        for (dst, src) in self.world.roles.iter_mut().zip(gs.roles.iter()) {
            dst.attack_all |= src.attack_all;
        }
        let sid = self.world.scene_id;
        let label = self.scene_label(sid);
        let snap = self.save_json(&label, "dos_rpg_anchor");
        self.recorder.reset_with_anchor(
            prev_tick,
            sid,
            label,
            super::replay_rec::ReplayAnchor::SaveJson(snap),
        );
        self.recorder.seg_start_abs_tick = 0;
        if self.world.music_track > 0 {
            let track = self.world.music_track;
            self.emit(super::HostCmd::PlayMusic { track, looped: true });
        }
        self.enter_scene(sid, false);
        self.just_changed_scene = false;
        Ok(())
    }

    /// Project the authoritative world into the render/UI-facing [`GameState`].
    pub fn project_render_state(&self, gs: &mut GameState) {
        use std::sync::atomic::Ordering::Relaxed;
        let w = &self.world;
        let u16c = |v: i32| v.clamp(0, u16::MAX as i32) as u16;
        let gs_id = gs.proj_id;
        let prev_gs_id = self.proj_cache.last_gs_id.load(Relaxed);
        let prev_world_gen = self.proj_cache.world_gen.load(Relaxed);
        let prev_scenes_gen = self.proj_cache.scenes_gen.load(Relaxed);
        let prev_proj_scene = self.proj_cache.scene_id.load(Relaxed);
        let prev_gs_scene = gs.scene_id;
        let same_target = prev_gs_id != 0
            && prev_gs_id == gs_id
            && prev_world_gen == w.world_gen
            && !w.events.is_empty()
            && gs.events.len() == w.events.len()
            && gs.scenes.len() == w.scenes.len();

        gs.scene_id = w.scene_id;
        gs.palette_id = u16c(w.palette_id);
        gs.night_palette = w.night_palette;
        gs.music_track = u16c(w.music_track);
        gs.battle_music_track = u16c(w.battle_music_track);
        gs.battlefield_id = u16c(w.battlefield_id);
        gs.screen_wave = u16c(w.screen_wave);
        gs.cash = w.cash;
        gs.party_layer = w.party_layer;

        gs.party.clear();
        gs.party.extend(w.party.iter().map(|m| RenderMember {
            role_id: m.role_id,
            x: m.x,
            y: m.y,
            dir: m.dir,
            frame: m.frame,
        }));

        for (dst, r) in gs.roles.iter_mut().zip(w.roles.iter()) {
            dst.role_id = r.role_id;
            dst.avatar_rgm = r.avatar_rgm;
            dst.battle_sprite_f = r.battle_sprite_f;
            dst.walk_sprite_mgo = r.walk_sprite_mgo;
            dst.level = u16c(r.level);
            dst.exp = r.exp.max(0) as u32;
            dst.max_hp = u16c(r.max_hp);
            dst.max_mp = u16c(r.max_mp);
            dst.hp = u16c(r.hp);
            dst.mp = u16c(r.mp);
            dst.equipment = r.equipment;
            dst.stats = r.stats.map(u16c);
            dst.coop_magic = r.coop_magic;
            dst.attack_all = r.attack_all;
            dst.poison_resist = u16c(r.poison_resist());
            dst.elem_resist = core::array::from_fn(|e| u16c(r.elem_resist(e)));
            dst.covered_by = r.covered_by.map(u16::from).unwrap_or(0xFFFF);
            if dst.magics != r.magics {
                dst.magics.clone_from(&r.magics);
            }
            if dst.poisons != r.poisons {
                dst.poisons.clone_from(&r.poisons);
            }
            let statuses_same = dst.statuses.len() == r.statuses.len()
                && dst
                    .statuses
                    .iter()
                    .zip(r.statuses.iter())
                    .all(|((&dk, &dv), (&rk, &rv))| dk == rk && dv == u16c(rv));
            if !statuses_same {
                dst.statuses.clear();
                for (&k, &v) in &r.statuses {
                    dst.statuses.insert(k, u16c(v));
                }
            }
        }

        let inv_same = {
            let mut wi = w.inventory.iter().filter(|(_, &n)| n > 0);
            let mut gi = gs.inventory.iter();
            loop {
                match (gi.next(), wi.next()) {
                    (None, None) => break true,
                    (Some((&gk, &gv)), Some((&wk, &wn))) if gk == wk && gv == u16c(wn) => continue,
                    _ => break false,
                }
            }
        };
        if !inv_same {
            gs.inventory.clear();
            for (&k, &n) in &w.inventory {
                if n > 0 {
                    gs.inventory.insert(k, u16c(n));
                }
            }
        }
        if gs.inventory_order != w.inventory_order {
            gs.inventory_order = w.inventory_order.clone();
        }

        // Rebuild `gs.scenes` (294 entries) only when scenes changed, length mismatched, or
        // projecting into a fresh GameState/World; always refresh the active scene slot in O(1).
        let need_full_scenes = !same_target || prev_scenes_gen != w.scenes_gen;
        if need_full_scenes {
            gs.scenes.clear();
            gs.scenes.extend(w.scenes.values().map(|s| SceneState {
                id: s.id,
                map_id: s.map_id,
                script_enter: u16::from(!s.enter.is_none()),
                script_teleport: u16::from(s.teleport != NO_LABEL),
            }));
        } else if let Some(sc) = w.scenes.get(&w.scene_id) {
            let projected = SceneState {
                id: sc.id,
                map_id: sc.map_id,
                script_enter: u16::from(!sc.enter.is_none()),
                script_teleport: u16::from(sc.teleport != NO_LABEL),
            };
            let idx = (w.scene_id as usize).saturating_sub(1);
            if let Some(dst) = gs.scenes.get_mut(idx).filter(|s| s.id == w.scene_id) {
                *dst = projected;
            } else if let Some(dst) = gs.scenes.iter_mut().find(|s| s.id == w.scene_id) {
                *dst = projected;
            }
        }

        // Rebuild all `gs.events` (~5,332 entries) only on fresh state / world load / scene
        // change; within the same scene on subsequent ticks, project only the active scene's
        // `event_start..=event_end` slice (typically 20-80 events).
        let need_full_events =
            !same_target || prev_gs_scene != w.scene_id || prev_proj_scene != w.scene_id;
        if need_full_events {
            gs.events.resize_with(w.events.len(), EventState::default);
            for (dst, e) in gs.events.iter_mut().zip(w.events.iter()) {
                project_event(dst, e);
            }
        } else if let Some(sc) = w.scenes.get(&w.scene_id) {
            if sc.event_start > 0 && sc.event_end >= sc.event_start {
                let start_idx = (sc.event_start as usize).saturating_sub(1);
                let end_idx = (sc.event_end as usize).min(w.events.len());
                if start_idx < end_idx
                    && w.events.get(start_idx).is_some_and(|e| e.id == sc.event_start)
                {
                    for (dst, e) in gs.events[start_idx..end_idx]
                        .iter_mut()
                        .zip(&w.events[start_idx..end_idx])
                    {
                        project_event(dst, e);
                    }
                } else {
                    for (dst, e) in gs.events.iter_mut().zip(w.events.iter()) {
                        project_event(dst, e);
                    }
                }
            }
        } else {
            for (dst, e) in gs.events.iter_mut().zip(w.events.iter()) {
                project_event(dst, e);
            }
        }

        if gs.gourd_essences != w.gourd_essences {
            gs.gourd_essences.clone_from(&w.gourd_essences);
        }
        if gs.follower_sprites != w.follower_sprites {
            gs.follower_sprites.clone_from(&w.follower_sprites);
        }
        gs.follower_positions.clear();
        if !w.follower_sprites.is_empty() {
            let last_party = w.party.last().cloned().unwrap_or_default();
            gs.follower_positions
                .extend(w.follower_sprites.iter().enumerate().map(|(fi, _)| {
                    let slot = w.party.len() + fi;
                    let k = (slot * 2).saturating_sub(1);
                    if let Some(&pos) = w.trail.get(k).or_else(|| w.trail.back()) {
                        pos
                    } else {
                        (last_party.x, last_party.y, last_party.dir)
                    }
                }));
        }
        gs.ending_triggered = w.ending_triggered;
        gs.game_quit = w.game_quit;

        self.proj_cache.last_gs_id.store(gs_id, Relaxed);
        self.proj_cache.world_gen.store(w.world_gen, Relaxed);
        self.proj_cache.scenes_gen.store(w.scenes_gen, Relaxed);
        self.proj_cache.scene_id.store(w.scene_id, Relaxed);
    }
}

fn project_event(dst: &mut EventState, e: &Event) {
    let u16c = |v: i32| v.clamp(0, u16::MAX as i32) as u16;
    *dst = EventState {
        id: e.id,
        vanish_time: e.vanish_time.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        x: u16c(e.x),
        y: u16c(e.y),
        layer: e.layer as i16,
        script_trigger: u16::from(!e.trigger.is_none()),
        script_auto: u16::from(!e.auto.is_none()),
        state: e.state as i16,
        trigger_mode: u16c(e.trigger_mode),
        sprite_id: e.sprite_id,
        sprite_frames: u16c(e.sprite_frames),
        dir: u16c(e.direction),
        current_frame: u16c(e.current_frame),
        script_idle_auto: u16c(e.idle_auto),
    };
}

fn role_json(r: &Role) -> Value {
    let mut eq = Map::new();
    for (k, v) in EQUIP_SLOTS.iter().zip(r.equipment) {
        eq.insert((*k).into(), json!(v));
    }
    let mut st = Map::new();
    for (k, v) in STAT_KEYS.iter().zip(r.stats) {
        st.insert((*k).into(), json!(v));
    }
    let mut bst = Map::new();
    for (k, v) in STAT_KEYS.iter().zip(r.base_stats) {
        bst.insert((*k).into(), json!(v));
    }
    let statuses: Map<String, Value> = r.statuses.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    let effects: Vec<Value> = r.equip_effects.iter().map(|(&(s, a), &v)| json!([s, a, v])).collect();
    json!({
        "roleId": r.role_id, "name": r.name, "nameHant": r.name_hant,
        "avatarRgm": r.avatar_rgm, "battleSpriteF": r.battle_sprite_f, "baseBattleSpriteF": r.base_battle_sprite_f, "walkSpriteMgo": r.walk_sprite_mgo,
        "level": r.level, "exp": r.exp, "maxHp": r.max_hp, "maxMp": r.max_mp, "hp": r.hp, "mp": r.mp,
        "equipment": eq, "stats": st, "baseStats": bst, "magics": r.magics,
        "coopMagic": r.coop_magic, "baseCoopMagic": r.base_coop_magic,
        "sfx": {"death": r.sfx.death, "attack": r.sfx.attack, "weapon": r.sfx.weapon, "critical": r.sfx.critical, "magic": r.sfx.magic},
        "statuses": statuses, "poisons": r.poisons, "equipEffectsCore": effects,
        "innateElemResist": r.innate_elem_resist, "innatePoisonResist": r.innate_poison_resist,
        "coveredBy": r.covered_by,
    })
}

fn apply_role_json(dst: &mut Role, r: &Value) -> bool {
    let n = |k: &str, d: i32| r.get(k).map(i).unwrap_or(d);
    dst.avatar_rgm = n("avatarRgm", dst.avatar_rgm as i32) as u16;
    dst.battle_sprite_f = n("battleSpriteF", dst.battle_sprite_f as i32) as u16;
    dst.base_battle_sprite_f = n("baseBattleSpriteF", dst.battle_sprite_f as i32) as u16;
    dst.walk_sprite_mgo = n("walkSpriteMgo", dst.walk_sprite_mgo as i32) as u16;
    dst.level = n("level", dst.level);
    dst.exp = n("exp", 0);
    dst.max_hp = n("maxHp", dst.max_hp);
    dst.max_mp = n("maxMp", dst.max_mp);
    dst.hp = n("hp", dst.hp);
    dst.mp = n("mp", dst.mp);
    dst.coop_magic = n("coopMagic", dst.coop_magic as i32) as u16;
    dst.base_coop_magic = n("baseCoopMagic", dst.coop_magic as i32) as u16;
    if let Some(eq) = r.get("equipment") {
        for (slot, k) in EQUIP_SLOTS.iter().enumerate() {
            dst.equipment[slot] = eq.get(*k).map(i).unwrap_or(0) as u16;
        }
    }
    if let Some(st) = r.get("stats") {
        for (slot, k) in STAT_KEYS.iter().enumerate() {
            dst.stats[slot] = st.get(*k).map(i).unwrap_or(dst.stats[slot]);
        }
    }
    let has_base_stats = if let Some(bst) = r.get("baseStats") {
        for (slot, k) in STAT_KEYS.iter().enumerate() {
            dst.base_stats[slot] = bst.get(*k).map(i).unwrap_or(dst.stats[slot]);
        }
        true
    } else {
        dst.base_stats = dst.stats;
        false
    };
    if let Some(m) = r.get("magics").and_then(Value::as_array) {
        dst.magics = m.iter().take(64).map(|v| i(v) as u16).collect();
    }
    if let Some(p) = r.get("poisons").and_then(Value::as_array) {
        let mut norm = Vec::new();
        for v in p.iter().take(32) {
            let pid = match i(v) as u16 {
                0 | 85 | 127 => continue,
                116 => 552,
                117 | 119 | 120 => 551,
                130 => 553,
                159 => 554,
                other => other,
            };
            if !norm.contains(&pid) {
                norm.push(pid);
            }
        }
        dst.poisons = norm;
    }
    if let Some(s) = r.get("statuses").and_then(Value::as_object) {
        dst.statuses = s.iter().take(32).filter_map(|(k, v)| Some((k.parse().ok()?, i(v)))).collect::<BTreeMap<_, _>>();
    }
    if let Some(e) = r.get("equipEffectsCore").and_then(Value::as_array) {
        dst.equip_effects = e.iter().take(64).filter_map(|t| Some(((i(t.get(0)?), i(t.get(1)?)), i(t.get(2)?)))).collect();
    }
    if let Some(arr) = r.get("innateElemResist").and_then(Value::as_array) {
        for (slot, v) in arr.iter().take(5).enumerate() {
            dst.innate_elem_resist[slot] = i(v);
        }
    }
    if let Some(v) = r.get("innatePoisonResist") {
        dst.innate_poison_resist = i(v);
    }
    if let Some(v) = r.get("coveredBy") {
        if v.is_null() {
            dst.covered_by = None;
        } else {
            let id = i(v);
            dst.covered_by = if (0..6).contains(&id) { Some(id as u8) } else { None };
        }
    }
    has_base_stats
}

#[cfg(test)]
mod batch_d2_save_tests {
    use super::*;
    use crate::game::data::{EnemyDef, GameData, MagicDef, RoleDef, SceneDef};

    fn test_game_for_saves() -> Game {
        let mut data = GameData::default();
        for id in 0..6u16 {
            data.roles.push(RoleDef {
                role_id: id,
                name: format!("Hero{id}"),
                level: 1,
                max_hp: 150,
                max_mp: 100,
                hp: 150,
                mp: 100,
                ..Default::default()
            });
        }
        data.scenes.insert(
            1,
            SceneDef {
                id: 1,
                name: "S1".into(),
                map_id: 12,
                ..Default::default()
            },
        );
        data.magics.insert(
            370,
            MagicDef {
                obj_id: 370,
                name: "酒神".into(),
                script_success: "s_a49e".into(),
                script_use: "s_a46b".into(),
                ..Default::default()
            },
        );
        data.enemies.insert(
            5,
            EnemyDef {
                enemy_id: 5,
                name: "凤梨小妖".into(),
                script_pre_turn: "".into(),
                script_post_battle: "s_9c58".into(),
                script_in_turn: "s_a28f".into(),
                ..Default::default()
            },
        );
        let mut g = Game::new(data);
        g.start_new_game(42);
        g
    }

    #[test]
    fn d2_json_roundtrip_hero_poison_pos_and_innate_resistances() {
        let mut g = test_game_for_saves();
        let lbl = g.prog.intern("s_poison_tick");
        g.world.hero_poison_pos.insert((0, 551), ScriptPos::new(lbl, 3));
        g.world.hero_poison_pos.insert((1, 552), ScriptPos::new(lbl, 7));
        g.world.roles[0].innate_elem_resist = [10, 20, 30, 40, 50];
        g.world.roles[0].innate_poison_resist = 35;
        g.world.roles[0].covered_by = Some(4);

        let snap = g.save_json("test", "now");

        // Reload into a fresh game and verify roundtrip.
        let mut g2 = test_game_for_saves();
        g2.load_save_json(&snap).unwrap();
        let lbl2 = g2.prog.intern("s_poison_tick");
        assert_eq!(g2.world.hero_poison_pos.get(&(0, 551)), Some(&ScriptPos::new(lbl2, 3)));
        assert_eq!(g2.world.hero_poison_pos.get(&(1, 552)), Some(&ScriptPos::new(lbl2, 7)));
        assert_eq!(g2.world.roles[0].innate_elem_resist, [10, 20, 30, 40, 50]);
        assert_eq!(g2.world.roles[0].innate_poison_resist, 35);
        assert_eq!(g2.world.roles[0].covered_by, Some(4));

        // Legacy JSON without `heroPoisonPos` loads cleanly with empty map.
        let mut legacy = snap.clone();
        legacy.as_object_mut().unwrap().remove("heroPoisonPos");
        let mut g3 = test_game_for_saves();
        g3.load_save_json(&legacy).unwrap();
        assert!(g3.world.hero_poison_pos.is_empty());
    }

    #[test]
    fn d2_dos_rpg_loads_followers_innate_resistances_and_rgobject_scripts() {
        let mut buf = vec![0u8; 183_488];
        // nParty=1 (2 heroes: slots 0..=1), sceneId=1, nFollower=2 (slots 2, 3)
        buf[6..8].copy_from_slice(&1u16.to_le_bytes());
        buf[8..10].copy_from_slice(&1u16.to_le_bytes());
        buf[32..34].copy_from_slice(&2u16.to_le_bytes());
        // rgParty[0..4]: role 0, role 1, follower sprite 45, follower sprite 88
        buf[44..46].copy_from_slice(&0u16.to_le_bytes());
        buf[54..56].copy_from_slice(&1u16.to_le_bytes());
        buf[64..66].copy_from_slice(&45u16.to_le_bytes());
        buf[74..76].copy_from_slice(&88u16.to_le_bytes());

        // PlayerRoles table at offset 508 (row * 6 + col)
        let mut set_role = |row: usize, col: usize, val: u16| {
            let off = 508 + (row * 6 + col) * 2;
            buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
        };
        set_role(4, 2, 1); // Lin Yueru attack_all
        set_role(22, 1, 65); // Zhao Linger poison_resist
        set_role(23, 1, 15); // Wind
        set_role(24, 1, 25); // Thunder
        set_role(25, 1, 35); // Water
        set_role(26, 1, 45); // Fire
        set_role(27, 1, 55); // Earth
        set_role(31, 0, 2); // Xiaoyao covered by Yueru
        set_role(31, 1, 0); // Linger covered by Xiaoyao

        // rgObject[370] (酒神咒): modified wScriptOnSuccess = 0xa4a2 (remaining uses)
        let off_magic = 5664 + 370 * 12;
        buf[off_magic + 4..off_magic + 6].copy_from_slice(&0xa4a2u16.to_le_bytes());

        // rgObject[402] (enemy_id = 5): modified wScriptOnTurnStart, wScriptOnBattleEnd, wScriptOnReady
        let off_enemy = 5664 + 402 * 12;
        buf[off_enemy..off_enemy + 2].copy_from_slice(&5u16.to_le_bytes());
        buf[off_enemy + 4..off_enemy + 6].copy_from_slice(&0x1111u16.to_le_bytes());
        buf[off_enemy + 6..off_enemy + 8].copy_from_slice(&0x2222u16.to_le_bytes());
        buf[off_enemy + 8..off_enemy + 10].copy_from_slice(&0x3333u16.to_le_bytes());

        let mut g = test_game_for_saves();
        g.load_dos_rpg(&buf).unwrap();

        assert_eq!(g.world.follower_sprites, vec![45, 88]);
        assert!(g.world.roles[2].attack_all);
        assert_eq!(g.world.roles[1].innate_poison_resist, 65);
        assert_eq!(g.world.roles[1].poison_resist(), 65);
        assert_eq!(g.world.roles[1].innate_elem_resist, [15, 25, 35, 45, 55]);
        assert_eq!(g.world.roles[1].elem_resist(2), 35);
        assert_eq!(g.world.roles[0].covered_by, Some(2));
        assert_eq!(g.world.roles[1].covered_by, Some(0));

        let m_lbl = g.prog.intern("s_a4a2");
        assert_eq!(g.world.magic_script_pos.get(&370), Some(&ScriptPos::new(m_lbl, 0)));
        assert_eq!(g.world.object_scripts.get(&402), Some(&g.prog.intern("s_1111")));
        assert_eq!(g.world.object_script_slots.get(&(402, 1)), Some(&g.prog.intern("s_2222")));
        assert_eq!(g.world.object_script_slots.get(&(402, 2)), Some(&g.prog.intern("s_3333")));
    }

    #[test]
    fn incremental_project_render_state_matches_full_on_scene_switch_and_reload() {
        use crate::game::data::EventDef;
        let mut data = GameData::default();
        for id in 0..6u16 {
            data.roles.push(RoleDef {
                role_id: id,
                name: format!("Hero{id}"),
                level: 1,
                max_hp: 150,
                max_mp: 100,
                hp: 150,
                mp: 100,
                ..Default::default()
            });
        }
        data.scenes.insert(
            1,
            SceneDef {
                id: 1,
                name: "S1".into(),
                map_id: 12,
                event_start: 1,
                event_end: 3,
                ..Default::default()
            },
        );
        data.scenes.insert(
            2,
            SceneDef {
                id: 2,
                name: "S2".into(),
                map_id: 15,
                event_start: 4,
                event_end: 6,
                ..Default::default()
            },
        );
        for eid in 1..=6u16 {
            data.events.insert(
                eid,
                EventDef {
                    id: eid,
                    x: (eid as i32) * 32,
                    y: (eid as i32) * 16,
                    state: 1,
                    ..Default::default()
                },
            );
        }

        let mut g = Game::new(data);
        g.start_new_game(7);
        let mut gs = GameState::new();

        // Initial projection populates both scenes and all 6 events.
        g.project_render_state(&mut gs);
        assert_eq!(gs.scenes.len(), 2);
        assert_eq!(gs.scenes[1].map_id, 15);
        assert_eq!(gs.events.len(), 6);
        assert_eq!(gs.events[1].x, 64);

        // Same-scene mutation updates active scene's event slice immediately.
        g.world.event_mut(2).unwrap().x = 320;
        // Cross-scene mutation while still in Scene 1.
        g.world.event_mut(5).unwrap().x = 512;
        g.project_render_state(&mut gs);
        assert_eq!(gs.events[1].x, 320);

        // Switching to Scene 2 triggers full event projection so event #5 is fresh.
        g.world.scene_id = 2;
        g.project_render_state(&mut gs);
        assert_eq!(gs.events[4].x, 512);

        // Mutating scene metadata + `mark_scenes_dirty` updates `gs.scenes`.
        g.world.scenes.get_mut(&1).unwrap().map_id = 99;
        g.world.mark_scenes_dirty();
        g.project_render_state(&mut gs);
        assert_eq!(gs.scenes[0].map_id, 99);

        // Fresh GameState always receives a full projection of scenes and events.
        let mut gs_fresh = GameState::new();
        g.project_render_state(&mut gs_fresh);
        assert_eq!(gs_fresh.scenes.len(), 2);
        assert_eq!(gs_fresh.scenes[0].map_id, 99);
        assert_eq!(gs_fresh.events[1].x, 320);
        assert_eq!(gs_fresh.events[4].x, 512);

        // Reloading new game in same scene_id invalidates world_gen and resets gs.
        g.world.scene_id = 1;
        g.project_render_state(&mut gs);
        assert_eq!(gs.events[1].x, 320);
        g.start_new_game(7);
        g.project_render_state(&mut gs);
        assert_eq!(gs.scenes[0].map_id, 12);
        assert_eq!(gs.events[1].x, 64);
        assert_eq!(gs.events[4].x, 160);
    }

    #[test]
    fn proj_cache_monotonic_id_prevents_same_address_aba_stale_hit() {
        use crate::game::data::EventDef;
        let mut data = GameData::default();
        for id in 0..6u16 {
            data.roles.push(RoleDef {
                role_id: id,
                name: format!("Hero{id}"),
                level: 1,
                max_hp: 150,
                max_mp: 100,
                hp: 150,
                mp: 100,
                ..Default::default()
            });
        }
        data.scenes.insert(
            1,
            SceneDef {
                id: 1,
                name: "S1".into(),
                map_id: 12,
                event_start: 1,
                event_end: 3,
                ..Default::default()
            },
        );
        data.scenes.insert(
            2,
            SceneDef {
                id: 2,
                name: "S2".into(),
                map_id: 15,
                event_start: 4,
                event_end: 6,
                ..Default::default()
            },
        );
        for eid in 1..=6u16 {
            data.events.insert(
                eid,
                EventDef {
                    id: eid,
                    x: (eid as i32) * 32,
                    y: (eid as i32) * 16,
                    state: 1,
                    ..Default::default()
                },
            );
        }

        let mut g = Game::new(data);
        g.start_new_game(9);
        let mut gs = GameState::new();
        g.project_render_state(&mut gs);
        let orig_ptr = (&gs as *const GameState) as usize;
        let orig_id = gs.proj_id;

        // Clone gets a fresh `proj_id` while remaining value-equal (`PartialEq` ignores `proj_id`).
        let mut cloned = gs.clone();
        assert_eq!(gs, cloned);
        assert_ne!(orig_id, cloned.proj_id);

        // Corrupt an off-scene event (#5 in Scene 2) and off-scene metadata (#2) in the clone
        // while keeping `scene_id`, `events.len()`, and `scenes.len()` identical.
        cloned.events[4].x = 9999;
        cloned.scenes[1].map_id = 777;

        // Replace `gs` in place at the EXACT SAME memory address (classic pointer-reuse ABA).
        gs = cloned;
        assert_eq!((&gs as *const GameState) as usize, orig_ptr);
        assert_eq!(gs.scene_id, 1);
        assert_eq!(gs.events.len(), 6);
        assert_eq!(gs.scenes.len(), 2);

        // Projection MUST detect the new `proj_id` and perform a full refresh instead of
        // hitting the stale same-address cache and leaving off-scene entries corrupted.
        g.project_render_state(&mut gs);
        assert_eq!(gs.events[4].x, 160, "off-scene event must be refreshed on ABA replacement");
        assert_eq!(gs.scenes[1].map_id, 15, "off-scene metadata must be refreshed on ABA replacement");

        // Replacing with a freshly constructed `GameState::new()` at the same address also refreshes.
        let mut fresh = GameState::new();
        fresh.scene_id = 1;
        fresh.events = vec![EventState::default(); 6];
        fresh.scenes = vec![SceneState::default(); 2];
        gs = fresh;
        assert_eq!((&gs as *const GameState) as usize, orig_ptr);
        g.project_render_state(&mut gs);
        assert_eq!(gs.events[4].x, 160);
        assert_eq!(gs.scenes[1].map_id, 15);
    }
}
