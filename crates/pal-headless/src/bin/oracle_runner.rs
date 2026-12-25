//! Scripted headless oracle runner for RePal.
//!
//! Consumes the exact same plain-text script format as `sdlpal-oracle`,
//! runs `HeadlessApp` in classic 320x200 mode at 20 ms ticks (matching
//! `FRAME_TIME = 100 ms` = 5 ticks), and emits matching `frame_<label>.png`
//! and `state_<label>.json` files for automated side-by-side diffing.

use pal_core::game::TickInput;
use pal_headless::HeadlessApp;
use pal_ui::UiKey;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
enum ScriptEventKind {
    KeyDown(String),
    KeyUp(String),
    Capture(String),
}

#[derive(Clone, Debug)]
struct ScriptEvent {
    at_ms: u32,
    kind: ScriptEventKind,
    fired: bool,
}

#[derive(Default)]
struct OracleScript {
    save: i32,
    seed: u32,
    max_ms: u32,
    events: Vec<ScriptEvent>,
}

fn parse_script(path: &Path) -> Result<OracleScript, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read script: {}", e))?;
    let mut s = OracleScript {
        save: 0,
        seed: 1,
        max_ms: 30000,
        events: Vec::new(),
    };
    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts[0].to_ascii_lowercase().as_str() {
            "save" if parts.len() >= 2 => {
                s.save = parts[1].parse().unwrap_or(0);
            }
            "seed" if parts.len() >= 2 => {
                s.seed = parts[1].parse().unwrap_or(1);
            }
            "max_ms" if parts.len() >= 2 => {
                s.max_ms = parts[1].parse().unwrap_or(30000);
            }
            "key_down" if parts.len() >= 3 => {
                let at_ms = parts[1].parse().unwrap_or(0);
                s.events.push(ScriptEvent {
                    at_ms,
                    kind: ScriptEventKind::KeyDown(parts[2].to_ascii_lowercase()),
                    fired: false,
                });
            }
            "key_up" if parts.len() >= 3 => {
                let at_ms = parts[1].parse().unwrap_or(0);
                s.events.push(ScriptEvent {
                    at_ms,
                    kind: ScriptEventKind::KeyUp(parts[2].to_ascii_lowercase()),
                    fired: false,
                });
            }
            "key_tap" if parts.len() >= 3 => {
                let at_ms: u32 = parts[1].parse().unwrap_or(0);
                let hold: u32 = parts.get(3).and_then(|v| v.parse().ok()).unwrap_or(120);
                let k = parts[2].to_ascii_lowercase();
                s.events.push(ScriptEvent {
                    at_ms,
                    kind: ScriptEventKind::KeyDown(k.clone()),
                    fired: false,
                });
                s.events.push(ScriptEvent {
                    at_ms: at_ms.saturating_add(hold),
                    kind: ScriptEventKind::KeyUp(k),
                    fired: false,
                });
            }
            "capture" if parts.len() >= 2 => {
                let at_ms = parts[1].parse().unwrap_or(0);
                let label = parts
                    .get(2)
                    .map(|v| (*v).to_string())
                    .unwrap_or_else(|| format!("ms_{}", at_ms));
                s.events.push(ScriptEvent {
                    at_ms,
                    kind: ScriptEventKind::Capture(label),
                    fired: false,
                });
            }
            other => {
                eprintln!("[repal-oracle] WARN line {}: unknown directive '{}'", lineno + 1, other);
            }
        }
    }
    Ok(s)
}

fn apply_classic_strict_collision(app: &mut pal_headless::HeadlessApp, classic_strict: bool) {
    if !classic_strict {
        return;
    }
    let map_id = if let Some(g) = app.rt.game.as_mut() {
        g.classic_strict = true;
        g.world.current_scene().map(|s| s.map_id)
    } else {
        None
    };
    if let Some(mid) = map_id {
        let key = format!("maps/map_{mid:03}.bin");
        if let Ok(bytes) = app.vfs.read_bytes(&key) {
            if let Some(g) = app.rt.game.as_mut() {
                if let Some(vf) = g.gop_visual_flags.get(&mid).cloned() {
                    let _ = g.set_map_collision_with_visuals(
                        &bytes,
                        vf.frame0_is_void,
                        &vf.opaque_frames,
                    );
                } else {
                    let _ = g.set_map_collision(&bytes);
                }
                g.sync_scene_obstacles();
            }
        }
    }
}

fn handle_press_key(
    app: &mut pal_headless::HeadlessApp,
    uk: UiKey,
    saves_dir: &Option<PathBuf>,
    seed: u32,
) {
    match app.press_key(uk) {
        pal_ui::UiAction::LoadSlot(slot) | pal_ui::UiAction::LoadOrigSave(slot) => {
            let base = saves_dir.clone().unwrap_or_else(|| PathBuf::from("DoSPal"));
            let rpg_path = base.join(format!("{}.rpg", slot + 1));
            if app.load_rpg_file(&rpg_path).is_ok() {
                if let Some(g) = app.rt.game.as_mut() {
                    g.world.rng = pal_core::rng::GameRng::new(seed);
                }
                let cs = app.rt.ui.classic_strict;
                apply_classic_strict_collision(app, cs);
                app.rt.ui.view = pal_ui::UiView::None;
            }
        }
        _ => {}
    }
}

fn dir_for_key(key: &str) -> Option<usize> {
    // SDLPAL 1995 diagonal mapping: down=0(SW), left=1(NW), up=2(NE), right=3(SE)
    match key {
        "down" => Some(0),
        "left" => Some(1),
        "up" => Some(2),
        "right" => Some(3),
        _ => None,
    }
}

fn ui_key_for_name(key: &str) -> Option<UiKey> {
    match key {
        "up" => Some(UiKey::Up),
        "down" => Some(UiKey::Down),
        "left" => Some(UiKey::Left),
        "right" => Some(UiKey::Right),
        "space" | "return" | "enter" => Some(UiKey::Confirm),
        "escape" | "esc" => Some(UiKey::Cancel),
        "menu" | "alt" => Some(UiKey::MenuToggle),
        "e" => Some(UiKey::BattleUseItem),
        "w" => Some(UiKey::BattleThrowItem),
        "s" => Some(UiKey::BattleStatus),
        "a" => Some(UiKey::BattleAuto),
        "d" => Some(UiKey::BattleDefend),
        "f" => Some(UiKey::BattleForce),
        "r" => Some(UiKey::BattleRepeat),
        "q" => Some(UiKey::BattleFlee),
        _ => None,
    }
}

fn dump_snapshot(
    app: &mut HeadlessApp,
    out_dir: &Path,
    label: &str,
    virtual_ms: u32,
    tick_idx: u32,
    prev_fb_pixels: &[u8],
    teleport_defer_fb: Option<&[u8]>,
    no_render: bool,
) {
    if no_render {
        app.rt.flush_projection();
    } else {
        // SDLPAL `play.c:548`: `PAL_MakeScene()` runs before `0x006E` (`party_walk_step`) or
        // same-scene `party_set_pos` teleports update `gpGlobals->viewport`, so the visual frame
        // stays on the pre-step viewport for 100 ms.
        let defer_006e = !app.rt.ui.is_modal_open()
            && app
                .rt
                .game
                .as_ref()
                .is_some_and(|g| g.party_walk_step_frame == Some(g.auto_frame_num()));
        app.render_settled_frame();
        let png_path = out_dir.join(format!("frame_{}.png", label));
        let swap_src = if !app.rt.ui.is_modal_open() {
            teleport_defer_fb.or_else(|| defer_006e.then_some(prev_fb_pixels))
        } else {
            None
        };
        let export_res = if let Some(src) = swap_src.filter(|s| s.len() == app.rt.compositor.fb.pixels.len()) {
            let mut tmp = src.to_vec();
            std::mem::swap(&mut app.rt.compositor.fb.pixels, &mut tmp);
            let res = app.export_png(&png_path);
            std::mem::swap(&mut app.rt.compositor.fb.pixels, &mut tmp);
            res
        } else {
            app.export_png(&png_path)
        };
        if let Err(e) = export_res {
            eprintln!("[repal-oracle] ERROR saving {}: {}", png_path.display(), e);
        }
    }

    let st = &app.rt.state;
    // During a deferred `0x0059` scene change fade-out (`pending_load_scene`), `app.rt.state` is
    // intentionally frozen on the OLD scene for rendering, whereas SDLPAL already updated
    // `gpGlobals->wNumScene`, `gpGlobals->viewport`, and `gpGlobals->rgParty`.
    let pending_scene_game = app
        .rt
        .game
        .as_ref()
        .filter(|g| g.vmc.pending_load_scene.is_some());
    let (vp_x, vp_y) = if let Some(g) = pending_scene_game {
        g.world
            .view
            .cam_override
            .unwrap_or_else(|| {
                let l = g.world.leader();
                (l.x - 160, l.y - 112)
            })
    } else {
        app.rt.world.cam_override.unwrap_or_else(|| {
            (
                st.party.first().map(|p| p.x - 160).unwrap_or(0),
                st.party.first().map(|p| p.y - 112).unwrap_or(0),
            )
        })
    };
    let party_dir = if let Some(g) = pending_scene_game {
        g.world.leader().dir
    } else {
        st.party.first().map(|p| p.dir).unwrap_or(0)
    };

    let party_json: Vec<_> = if let Some(g) = pending_scene_game {
        g.world
            .party
            .iter()
            .map(|pm| {
                let role = &g.world.roles[(pm.role_id as usize).min(g.world.roles.len().saturating_sub(1))];
                let sx = pm.x - vp_x;
                let sy = pm.y - vp_y;
                json!({
                    "role_id": pm.role_id,
                    "x": sx,
                    "y": sy,
                    "world_x": pm.x,
                    "world_y": pm.y,
                    "frame": pm.frame,
                    "hp": role.hp,
                    "max_hp": role.max_hp,
                    "mp": role.mp,
                    "max_mp": role.max_mp,
                    "level": role.level,
                    "exp": role.exp,
                    "attack": role.stats[0],
                    "magic": role.stats[1],
                    "defense": role.stats[2],
                    "dexterity": role.stats[3],
                    "flee": role.stats[4],
                })
            })
            .collect()
    } else {
        st.party
            .iter()
            .map(|pm| {
                let role = &st.roles[(pm.role_id as usize).min(st.roles.len().saturating_sub(1))];
                let sx = pm.x - vp_x;
                let sy = pm.y - vp_y;
                json!({
                    "role_id": pm.role_id,
                    "x": sx,
                    "y": sy,
                    "world_x": pm.x,
                    "world_y": pm.y,
                    "frame": pm.frame,
                    "hp": role.hp,
                    "max_hp": role.max_hp,
                    "mp": role.mp,
                    "max_mp": role.max_mp,
                    "level": role.level,
                    "exp": role.exp,
                    "attack": role.stats[0],
                    "magic": role.stats[1],
                    "defense": role.stats[2],
                    "dexterity": role.stats[3],
                    "flee": role.stats[4],
                })
            })
            .collect()
    };

    let inv_json: Vec<_> = st
        .inventory
        .iter()
        .filter(|(&id, &qty)| id != 0 && qty > 0)
        .map(|(&id, &qty)| json!({"id": id, "qty": qty}))
        .collect();

    let mut events_json = Vec::new();
    if let Some(g) = pending_scene_game {
        if let Some(sc) = g.world.scenes.get(&g.world.scene_id) {
            for ev in &g.world.events {
                if sc.event_end == 0 || (ev.id >= sc.event_start && ev.id <= sc.event_end) {
                    events_json.push(json!({
                        "id": ev.id,
                        "x": ev.x,
                        "y": ev.y,
                        "state": ev.state,
                        "vanish_time": ev.vanish_time,
                        "sprite_id": ev.sprite_id,
                        "dir": ev.direction,
                        "frame": ev.current_frame,
                        "trigger_mode": ev.trigger_mode,
                    }));
                }
            }
        }
    } else {
        let ev_start = app.rt.world.ev_start;
        let ev_end = app.rt.world.ev_end;
        for ev in &st.events {
            let eid = ev.id;
            if ev_end == 0 || (eid >= ev_start && eid <= ev_end) {
                events_json.push(json!({
                    "id": ev.id,
                    "x": ev.x,
                    "y": ev.y,
                    "state": ev.state,
                    "vanish_time": ev.vanish_time,
                    "sprite_id": ev.sprite_id,
                    "dir": ev.dir,
                    "frame": ev.current_frame,
                    "trigger_mode": ev.trigger_mode,
                }));
            }
        }
    }

    let reported_scene_id = app
        .rt
        .game
        .as_ref()
        .map(|g| g.world.scene_id)
        .unwrap_or(st.scene_id);
    let doc = json!({
        "label": label,
        "virtual_ms": virtual_ms,
        "tick": tick_idx,
        "frame_num": tick_idx / 5,
        "scene_id": reported_scene_id,
        "viewport_x": vp_x,
        "viewport_y": vp_y,
        "party_dir": party_dir,
        "n_party": st.party.len(),
        "cash": st.cash,
        "collect_value": st.collect_value,
        "in_battle": app.rt.world.battle.active,
        "party": party_json,
        "inventory": inv_json,
        "events": events_json,
    });

    let json_path = out_dir.join(format!("state_{}.json", label));
    let _ = fs::write(&json_path, serde_json::to_string_pretty(&doc).unwrap_or_default());
    eprintln!(
        "[repal-oracle] captured label={} ms={} tick={} scene={} vp=({},{}) dir={}",
        label, virtual_ms, tick_idx, st.scene_id, vp_x, vp_y, party_dir
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut assets_dir = PathBuf::from("../RePal_Assets/assets");
    let mut saves_dir: Option<PathBuf> = None;
    let mut script_path: Option<PathBuf> = None;
    let mut out_dir = PathBuf::from("repal_oracle_out");
    let mut hd_mode = false;
    let mut fade_ms: u32 = 0;
    let mut wor16_map: Option<PathBuf> = None;
    let mut wor16_fon: Option<PathBuf> = None;
    let mut pat_mkf: Option<PathBuf> = None;
    let mut classic_strict = false;
    let mut no_render = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--assets" if i + 1 < args.len() => {
                assets_dir = PathBuf::from(&args[i + 1]);
                i += 1;
            }
            "--saves" if i + 1 < args.len() => {
                saves_dir = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--script" if i + 1 < args.len() => {
                script_path = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--out" if i + 1 < args.len() => {
                out_dir = PathBuf::from(&args[i + 1]);
                i += 1;
            }
            "--fade-ms" if i + 1 < args.len() => {
                fade_ms = args[i + 1].parse().unwrap_or(0);
                i += 1;
            }
            "--wor16-map" if i + 1 < args.len() => {
                wor16_map = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--wor16-fon" if i + 1 < args.len() => {
                wor16_fon = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--pat-mkf" if i + 1 < args.len() => {
                pat_mkf = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--hd" => hd_mode = true,
            "--classic-strict" => classic_strict = true,
            "--no-render" => no_render = true,
            _ => {}
        }
        i += 1;
    }

    let Some(script_path) = script_path else {
        eprintln!("Usage: oracle_runner --assets <dir> --saves <dir> --script <file> --out <dir> [--hd]");
        std::process::exit(2);
    };

    let mut script = match parse_script(&script_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[repal-oracle] ERROR: {}", e);
            std::process::exit(2);
        }
    };
    let _ = fs::create_dir_all(&out_dir);

    let mut app = HeadlessApp::new(&assets_dir, hd_mode);
    app.play_rng_realtime = true;
    app.rt.ui.classic_strict = classic_strict;
    if !hd_mode {
        if let (Some(map_p), Some(fon_p)) = (&wor16_map, &wor16_fon) {
            if let (Ok(map_s), Ok(fon_b)) = (fs::read_to_string(map_p), fs::read(fon_p)) {
                let n = app.rt.compositor.fonts.load_wor16_fon(&map_s, &fon_b);
                eprintln!("[repal-oracle] loaded WOR16.FON ({} glyphs)", n);
            }
        }
        if let Some(pat_p) = &pat_mkf {
            if let Ok(pat_b) = fs::read(pat_p) {
                let n = app.rt.compositor.load_pat_shadow_luts(&pat_b);
                eprintln!("[repal-oracle] loaded PAT.MKF ({} shadow LUTs)", n);
            }
        }
    }
    if let Err(e) = app.ensure_chapters_loaded() {
        eprintln!("[repal-oracle] ERROR loading chapters: {}", e);
        std::process::exit(2);
    }

    if script.save > 0 {
        let base = saves_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("DoSPal"));
        let rpg_path = base.join(format!("{}.rpg", script.save));
        if let Err(e) = app.load_rpg_file(&rpg_path) {
            eprintln!("[repal-oracle] ERROR loading {}: {}", rpg_path.display(), e);
            std::process::exit(2);
        }
        // Align RNG seed with the oracle script so SDLPAL LCG draws match 1:1.
        if let Some(g) = app.rt.game.as_mut() {
            g.world.rng = pal_core::rng::GameRng::new(script.seed);
        }
        apply_classic_strict_collision(&mut app, classic_strict);
        pal_runtime::disk::refresh_save_slots_from_vfs(&base, &mut app.vfs, &mut app.rt);
        for (i, slot) in app.rt.ui.save_slots.iter_mut().enumerate() {
            let p = base.join(format!("{}.rpg", i + 1));
            slot.exists = p.is_file();
            slot.saved_times = fs::read(&p)
                .ok()
                .filter(|b| b.len() >= 2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]) as u32)
                .unwrap_or(0);
        }
        eprintln!("[repal-oracle] loaded save {} ({}) seed={}", script.save, rpg_path.display(), script.seed);
    } else if let Err(e) = app.new_game(script.seed) {
        eprintln!("[repal-oracle] ERROR starting new game: {}", e);
        std::process::exit(2);
    }

    let mut dir_order = [0u64; 4];
    let mut order_seq = 1u64;
    let mut virtual_ms: u32 = 0;
    let mut tick_idx: u32 = 0;
    // Authentic SDLPAL `PAL_StartFrame()` (`play.c:534-585`): field menu/hotkey/search presses
    // are processed AFTER `PAL_GameUpdate(TRUE)` + `PAL_MakeScene()` on the 10 Hz frame boundary.
    let mut pending_field_menu_keys: Vec<UiKey> = Vec::new();
    let mut pending_interact = false;
    // SDLPAL `game.c:70-85` + `itemmenu.c:442` / `magicmenu.c:464`: exiting `ItemGrid`/`MagicGrid`
    // aligns `dwTime` to the exact 20 ms tick grid (`exit_ms + FRAME_TIME`), so a subsequent menu key
    // arriving on an exact 10 Hz boundary belongs to the *next* `PAL_StartFrame()`.
    let mut prev_was_grid = false;
    let mut prev_scene_id = app.rt.game.as_ref().map(|g| g.world.scene_id).unwrap_or(0);
    let mut prev_script_busy = app.rt.game.as_ref().is_some_and(|g| g.is_busy());
    let mut grid_menu_exited = false;
    // Authentic SDLPAL `PAL_DialogWaitForKey` (`text.c:1408-1437`): polls `dwKeyPress != 0`
    // at the end of each `UTIL_Delay(100)` iteration (every 100 ms wait phase tick).
    let mut pending_dialog_dismiss_key: Option<UiKey> = None;
    let mut prev_in_dialog_wait = false;
    let mut just_entered_wait_prev_tick = false;
    let mut prev_fb_pixels: Vec<u8> = Vec::new();
    let mut pre_tick_fb: Vec<u8> = Vec::new();
    let mut teleport_defer_fb: Vec<u8> = Vec::new();
    let mut teleport_defer_frame: Option<u32> = None;

    while virtual_ms <= script.max_ms {
        let interact = false;
        let mut pending_captures = Vec::new();
        let mut deferred_field_menu_keys: Vec<UiKey> = Vec::new();
        let mut deferred_interact = false;
        let mut deferred_dir_updates: Vec<(usize, bool)> = Vec::new();
        for ev in &mut script.events {
            if !ev.fired && virtual_ms >= ev.at_ms {
                ev.fired = true;
                match &ev.kind {
                    ScriptEventKind::KeyDown(k) => {
                        if let Some(d) = dir_for_key(k) {
                            if grid_menu_exited && !app.rt.ui.is_modal_open() {
                                deferred_dir_updates.push((d, true));
                            } else {
                                dir_order[d] = order_seq;
                                order_seq += 1;
                            }
                        }
                        let modal_open = app.rt.ui.is_modal_open();
                        let is_menu_or_cancel = matches!(
                            k.as_str(),
                            "menu" | "alt" | "escape" | "esc" | "e" | "w" | "f" | "s"
                        );
                        if modal_open {
                            if let Some(uk) = ui_key_for_name(k) {
                                let in_dialog_wait = matches!(app.rt.ui.view, pal_ui::UiView::Dialog)
                                    && app.rt.ui.dialog.choices.is_empty()
                                    && app.rt.ui.dialog.classic_typewriter_chars.is_none();
                                if in_dialog_wait {
                                    // SDLPAL `text.c:1406`: `PAL_DialogWaitForKey` starts with
                                    // `PAL_ClearKeyState()`, discarding any key whose timestamp
                                    // falls strictly before wait mode began (e.g. `ev.at_ms` ending
                                    // in `...50` rounded up to `...60` when wait started in `(50, 60]`).
                                    let predates_wait = just_entered_wait_prev_tick && ev.at_ms < virtual_ms;
                                    if !predates_wait && pending_dialog_dismiss_key.is_none() {
                                        pending_dialog_dismiss_key = Some(uk);
                                    }
                                } else {
                                    handle_press_key(&mut app, uk, &saves_dir, script.seed);
                                }
                            }
                        } else if app.rt.world.battle.active {
                            // SDLPAL `battle.c:748`: keys pressed during battle intro transition
                            // before command UI opens are cleared by `PAL_ClearKeyState()`.
                        } else if is_menu_or_cancel {
                            if let Some(uk) = ui_key_for_name(k) {
                                if grid_menu_exited {
                                    deferred_field_menu_keys.push(uk);
                                } else {
                                    pending_field_menu_keys.push(uk);
                                }
                            }
                        } else if k == "space" || k == "return" || k == "enter" {
                            if grid_menu_exited {
                                deferred_interact = true;
                            } else {
                                pending_interact = true;
                            }
                        }
                    }
                    ScriptEventKind::KeyUp(k) => {
                        if let Some(d) = dir_for_key(k) {
                            if grid_menu_exited && !app.rt.ui.is_modal_open() {
                                deferred_dir_updates.push((d, false));
                            } else {
                                dir_order[d] = 0;
                            }
                        }
                    }
                    ScriptEventKind::Capture(label) => {
                        pending_captures.push(label.clone());
                    }
                }
            }
        }

        let next_phase = (((virtual_ms / 100) + 5) % 6) as u8;
        if app.rt.ui.classic_selected_phase != Some(next_phase) {
            app.rt.ui.classic_selected_phase = Some(next_phase);
            if app.rt.ui.is_modal_open() {
                app.rt.compositor.mark_ui_dirty();
            }
        }

        for label in pending_captures {
            let cur_af = app.rt.game.as_ref().map(|g| g.auto_frame_num()).unwrap_or(0);
            let tp_fb = (teleport_defer_frame == Some(cur_af) && !teleport_defer_fb.is_empty())
                .then_some(teleport_defer_fb.as_slice());
            dump_snapshot(&mut app, &out_dir, &label, virtual_ms, tick_idx, &prev_fb_pixels, tp_fb, no_render);
        }

        let mut held_dir: i8 = -1;
        if !app.rt.ui.is_modal_open() && !app.rt.world.battle.active {
            let mut best_ord: u64 = 0;
            for (d, &ord) in dir_order.iter().enumerate() {
                if ord > best_ord {
                    best_ord = ord;
                    held_dir = d as i8;
                }
            }
        }

        if virtual_ms >= fade_ms {
            let prev_auto_frame = app.rt.game.as_ref().map(|g| g.auto_frame_num()).unwrap_or(0);
            let prev_fade_alpha = app.rt.world.fade_alpha;
            if !no_render && !hd_mode && !app.rt.ui.is_modal_open() && !app.rt.world.battle.active {
                pre_tick_fb.clear();
                pre_tick_fb.extend_from_slice(&app.rt.compositor.fb.pixels);
            }
            let prev_wait_phase = if matches!(app.rt.ui.view, pal_ui::UiView::Dialog) {
                app.rt.ui.dialog.classic_wait_phase
            } else {
                None
            };
            app.tick(TickInput {
                held_dir,
                interact,
                click: None,
                steer: None,
            });
            tick_idx += 1;
            if let Some(uk) = pending_dialog_dismiss_key {
                if !matches!(app.rt.ui.view, pal_ui::UiView::Dialog)
                    || !app.rt.ui.dialog.choices.is_empty()
                    || app.rt.ui.dialog.classic_typewriter_chars.is_some()
                {
                    pending_dialog_dismiss_key = None;
                } else if app.rt.ui.dialog.classic_wait_phase != prev_wait_phase {
                    pending_dialog_dismiss_key = None;
                    handle_press_key(&mut app, uk, &saves_dir, script.seed);
                }
            }
            let cur_auto_frame = app.rt.game.as_ref().map(|g| g.auto_frame_num()).unwrap_or(0);
            let cur_scene_id = app.rt.game.as_ref().map(|g| g.world.scene_id).unwrap_or(0);
            if teleport_defer_frame.is_some_and(|f| f != cur_auto_frame) {
                teleport_defer_frame = None;
                teleport_defer_fb.clear();
            }
            let live_fading = app
                .rt
                .game
                .as_ref()
                .is_some_and(|g| g.is_fading_out() || g.vmc.need_fade_in || g.world.view.fade_alpha > 0.0);
            if !app.rt.ui.is_modal_open()
                && !app.rt.world.battle.active
                && prev_fade_alpha <= 0.0
                && app.rt.world.fade_alpha <= 0.0
                && !live_fading
            {
                if cur_scene_id != prev_scene_id && !pre_tick_fb.is_empty() {
                    teleport_defer_frame = Some(cur_auto_frame);
                    teleport_defer_fb.clear();
                    teleport_defer_fb.extend_from_slice(&pre_tick_fb);
                }
            } else {
                teleport_defer_frame = None;
                teleport_defer_fb.clear();
            }
            if cur_scene_id != prev_scene_id || app.rt.world.fade_alpha >= 0.999 {
                // SDLPAL `game.c:68-70`: `PAL_LoadResources()` is immediately followed by
                // `PAL_ClearKeyState()`, so keys pressed during the preceding `PAL_FadeOut`
                // (up to the black transition before `PAL_FadeIn`) never leak into the new scene.
                prev_scene_id = cur_scene_id;
                pending_field_menu_keys.clear();
                pending_interact = false;
            }
            // Match SDLPAL `PAL_MakeScene()` 10 Hz rendering so Classic no-clear `fb` keeps
            // the exact previous 100 ms frame's pixels inside 1px GOP diamond corner seams.
            if !no_render && !hd_mode && tick_idx % 5 == 0 && !app.rt.ui.is_modal_open() {
                prev_fb_pixels.clear();
                prev_fb_pixels.extend_from_slice(&app.rt.compositor.fb.pixels);
                app.render_settled_frame();
            }
            let script_busy = app.rt.game.as_ref().is_some_and(|g| g.is_busy());
            let script_just_finished = prev_script_busy && !script_busy;
            prev_script_busy = script_busy;
            if app.rt.ui.is_modal_open() {
                // SDLPAL `play.c:155` / `text.c:1406,1445` / `game.c:70`: `PAL_ClearKeyState()`
                // clears pending field hotkeys/search whenever a dialog/modal opens instead of holding
                // them for seconds until the foreground chain completes.
                pending_field_menu_keys.clear();
                pending_interact = false;
            } else if (script_busy || script_just_finished) && app.rt.world.fade_alpha <= 0.0 {
                // SDLPAL `play.c:155,505`: non-fade cutscenes clear unconsumed field keys via
                // `PAL_ClearKeyState()`, including keys queued on the tick the cutscene finishes,
                // while blocking `PAL_FadeIn`/`PAL_FadeOut` preserve them.
                pending_field_menu_keys.clear();
                pending_interact = false;
            }
            // Authentic SDLPAL `uibattle.c:1032-1056`: `kBattleUISelectMove` polls the continuously
            // held `g_InputState.dir` every frame (not just edge-triggered `dwKeyPress`).
            if matches!(
                app.rt.ui.view,
                pal_ui::UiView::BattleHud(pal_ui::BattleSubPhase::CommandWheel)
            ) {
                let mut best_ord: u64 = 0;
                let mut bdir: i8 = -1;
                for (d, &ord) in dir_order.iter().enumerate() {
                    if ord > best_ord {
                        best_ord = ord;
                        bdir = d as i8;
                    }
                }
                let (want_cursor, uk) = match bdir {
                    0 => (Some(3), Some(UiKey::Down)),
                    1 => (Some(1), Some(UiKey::Left)),
                    2 => (Some(0), Some(UiKey::Up)),
                    3 => (Some(2), Some(UiKey::Right)),
                    _ => (None, None),
                };
                if let (Some(wc), Some(uk)) = (want_cursor, uk) {
                    if app.rt.ui.battle_cmd_cursor != wc {
                        handle_press_key(&mut app, uk, &saves_dir, script.seed);
                    }
                }
            }
            if cur_auto_frame > prev_auto_frame && (pending_interact || !pending_field_menu_keys.is_empty()) {
                if !script_busy {
                    let do_interact = pending_interact;
                    pending_interact = false;
                    // SDLPAL `play.c:551-585`: `g_InputState.dwKeyPress` is dispatched in strict
                    // priority order (`kKeyMenu > kKeyUseItem > kKeyThrowItem > kKeyForce > kKeyStatus > kKeySearch`),
                    // executing only the highest-priority pending key and discarding the rest.
                    let winner = pending_field_menu_keys.drain(..).min_by_key(|uk| match uk {
                        UiKey::MenuToggle | UiKey::Cancel => 0,
                        UiKey::BattleUseItem => 1,
                        UiKey::BattleThrowItem => 2,
                        UiKey::BattleForce => 3,
                        UiKey::BattleStatus => 4,
                        _ => 5,
                    });
                    if let Some(uk) = winner {
                        if !app.rt.world.battle.active {
                            handle_press_key(&mut app, uk, &saves_dir, script.seed);
                        }
                    } else if do_interact && !app.rt.world.battle.active {
                        let interacted = app
                            .rt
                            .game
                            .as_mut()
                            .is_some_and(|g| g.interact_in_front());
                        if interacted {
                            app.rt.route_cmds();
                            app.rt.project();
                            if app.rt.ui.is_modal_open() {
                                app.rt.compositor.mark_ui_dirty();
                                app.rt.render_frame();
                            }
                        }
                    }
                } else {
                    // SDLPAL `game.c:70`: `PAL_ClearKeyState()` clears unconsumed presses before
                    // the next frame instead of holding them across multi-frame walk/script steps.
                    pending_field_menu_keys.clear();
                    pending_interact = false;
                }
            }
            if deferred_interact {
                pending_interact = true;
            }
            if !deferred_field_menu_keys.is_empty() {
                pending_field_menu_keys.extend(deferred_field_menu_keys);
            }
            for (d, down) in deferred_dir_updates {
                if down {
                    dir_order[d] = order_seq;
                    order_seq += 1;
                } else {
                    dir_order[d] = 0;
                }
            }
            let cur_is_grid = matches!(
                app.rt.ui.view,
                pal_ui::UiView::ItemGrid | pal_ui::UiView::MagicGrid | pal_ui::UiView::StatusFbp000
            );
            if prev_was_grid && matches!(app.rt.ui.view, pal_ui::UiView::None) {
                grid_menu_exited = true;
            }
            prev_was_grid = cur_is_grid;
            let cur_in_dialog_wait = matches!(app.rt.ui.view, pal_ui::UiView::Dialog)
                && app.rt.ui.dialog.choices.is_empty()
                && app.rt.ui.dialog.classic_typewriter_chars.is_none();
            just_entered_wait_prev_tick = !prev_in_dialog_wait && cur_in_dialog_wait;
            prev_in_dialog_wait = cur_in_dialog_wait;
        }
        virtual_ms = virtual_ms.saturating_add(20);
    }

    eprintln!("[repal-oracle] reached max_ms={}, exiting cleanly.", script.max_ms);
}
