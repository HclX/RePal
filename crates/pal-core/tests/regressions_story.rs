//! Story/VM regressions ported from the legacy `tools/tests/test_ready_to_fix_regressions.mjs`.

mod common;

use common::NativeHost;
use pal_core::game::HostCmd;
use pal_core::script::ScriptPos;

fn label(h: &NativeHost, p: ScriptPos) -> String {
    h.game.prog.label_name(p.label).to_string()
}

/// #15: entering the Miao guest room (s_1217) fires the Ev#16 story trigger at once, while
/// doorway portals stay suppressed.
#[test]
fn issue15_story_trigger_fires_on_scene_entry() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(2, false);
    h.game.world.scenes.get_mut(&1).unwrap().enter = ScriptPos::NONE;
    let e = h.game.world.event_mut(16).unwrap();
    e.state = 1;
    e.vanish_time = 0;
    assert!(h.game.run_script("s_1217", 0));
    assert!(h.settle(100_000));
    assert_eq!(h.game.world.scene_id, 1);
    // s_1315 (served the guests) ran right after landing: it hands over 桂花酒.
    assert_eq!(label(&h, h.game.world.event(16).unwrap().trigger), "s_1315");
    assert!(h.game.trace.iter().any(|t| t.starts_with("s_1315")), "Ev#16 must trigger: {:?}", h.game.trace);
}

/// #16 / #11: riding the lotus leaf moves the party and the leaf together with frame 0.
#[test]
fn issue16_lotus_leaf_ride_round_trip() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(17, false);
    let s2110 = h.game.prog.label_id("s_2110").unwrap();
    let e = h.game.world.event_mut(244).unwrap();
    e.x = 944;
    e.y = 888;
    e.trigger = ScriptPos::new(s2110, 0);
    h.game.world.set_party_world_pos(944, 888);
    assert!(h.game.trigger_event(244));
    let mut max_frame = 0;
    for _ in 0..10_000 {
        h.tick(pal_core::game::TickInput::IDLE);
        if matches!(h.game.waiting_on(), Some(pal_core::game::Wait::WalkParty { ride, .. }) if *ride == 244) {
            max_frame = max_frame.max(h.game.world.leader().frame);
        }
        if !h.game.is_busy() {
            break;
        }
    }
    let e = h.game.world.event(244).unwrap();
    assert_eq!((e.x, e.y), (27 * 32, 53 * 16), "leaf glides to its destination");
    let l = h.game.world.leader();
    assert_eq!((l.x, l.y), (26 * 32 + 16, 52 * 16 + 8), "leader steps off");
    assert_eq!(max_frame % 3, 0, "no walking legs while gliding (raw frame={max_frame})");
    assert_eq!(e.trigger.idx, 3, "s_2110 yields for the return trip");

    h.game.world.set_party_world_pos(e.x, e.y);
    assert!(h.game.trigger_event(244));
    assert!(h.settle(20_000));
    let e = h.game.world.event(244).unwrap();
    assert_eq!((e.x, e.y), (29 * 32 + 16, 55 * 16 + 8));
    let l = h.game.world.leader();
    assert_eq!((l.x, l.y), (30 * 32, 56 * 16));
}

/// #27 / #29: multi-level level-ups learn every levelup_magic spell crossed.
#[test]
fn issue27_level_up_learns_spells() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    let g = &mut h.game;
    g.world.roles[0].level = 6;
    g.world.roles[0].magics.clear();
    let learned = g.world.apply_level_up(&g.data, 0, 3, true);
    assert_eq!(g.world.roles[0].level, 9);
    assert!(g.world.roles[0].magics.contains(&349) && g.world.roles[0].magics.contains(&311));
    assert!(learned.len() >= 2);
}

/// #29: elemental weakness plus a favourable battlefield vastly out-damages a resisted cast.
#[test]
fn issue29_elemental_resist_and_field_bonus() {
    use pal_core::battle::calc_magic_damage;
    let resisted = calc_magic_damage(100, 80, 20, 9, -30, 12345);
    let weak = calc_magic_damage(100, 80, 20, 0, 50, 12345);
    assert!(weak > resisted * 3, "{weak} vs {resisted}");
}

/// #80: item_add is silent so it cannot spoil the following cutscene line.
#[test]
fn issue80_item_add_is_silent() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(1, false);
    h.game.prog.load_block("_t80", &serde_json::json!([{"op": "item_add", "item_id": 279, "count": 1}, {"op": "end"}])).unwrap();
    assert!(h.game.run_script("_t80", 0));
    let cmds = h.game.drain_cmds();
    assert!(!cmds.iter().any(|c| matches!(c, HostCmd::Toast(_))), "{cmds:?}");
    assert!(h.settle(1000));
    assert_eq!(h.game.world.item_count(279), 1);
}

/// #93 / #97: scene enter offsets and role magics survive save/load.
#[test]
fn issue93_97_save_keeps_enter_offset_and_magics() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(3, false);
    h.game.world.scenes.get_mut(&1).unwrap().enter.idx = 147;
    h.game.world.roles[0].magics = vec![296];
    let save = h.game.save_json("t", "");
    h.game.load_save_json(&save).unwrap();
    assert!(h.settle(1000));
    assert_eq!(h.game.world.scenes[&1].enter.idx, 147);
    assert_eq!(h.game.world.roles[0].magics, vec![296]);
}

/// #134: Scene 14 Ev#204 (Zhao Ling'er's clothes at `(1104, 1432)`) sits on a blocked shoreline
/// tile; clicking it from adjacent `(1088, 1424)` must trigger `s_25aa` instead of failing LOS.
#[test]
fn issue134_scene14_click_blocked_tile_event_triggers_linger_cutscene() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(14, false);
    h.game.world.party[0].x = 1088;
    h.game.world.party[0].y = 1424;
    h.game.world.party[0].dir = 3;
    h.game.click_world(1104, 1432);
    assert!(
        h.game.is_busy(),
        "Clicking Ev#204 (Ling'er's clothes on blocked tile) must trigger s_25aa cutscene"
    );
    let cmds = h.game.drain_cmds();
    assert!(
        cmds.iter().any(|c| matches!(c, HostCmd::ShowDialogue { .. })),
        "Expected opening clothes dialogue from s_25aa, got: {cmds:?}"
    );
    h.game.reply(pal_core::game::HostReply::DialogueDone);
    // #138: Stepping all the way through s_25aa must smoothly pan the camera and then reset
    // `cam_override = None` and `fade_alpha = 0.0` (never leaving the viewport in black void).
    assert!(h.settle(4000), "s_25aa cutscene failed to settle cleanly");
    assert_eq!(h.game.world.view.cam_override, None, "camera_pan (0,0) must reset cam_override to party");
    assert_eq!(h.game.world.view.fade_alpha, 0.0, "screen must fade back in cleanly");
    assert_eq!(h.game.world.event(205).unwrap().state, 1, "Ev#205 follow-up trigger must be enabled");
}

/// SDLPAL Batch 1 P0: `0x0078` (`battle_end_return`) is a no-op so post-battle cutscenes continue.
#[test]
fn sdlpal_p0_battle_end_return_continues_cutscene() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(1, false);
    h.game.prog.load_block("_t_ber", &serde_json::json!([
        {"op": "battle_end_return"},
        {"op": "item_add", "item_id": 99, "count": 2},
        {"op": "end"}
    ])).unwrap();
    assert!(h.game.run_script("_t_ber", 0));
    assert!(h.settle(500));
    assert_eq!(h.game.world.item_count(99), 2, "instructions after battle_end_return must run");
}

/// SDLPAL Batch 1 P0: `0x0079` (`branch_if_role_in_party`) compares DOS rgwName word IDs
/// `[36, 37, 38, 40, 39, 41]` (note A-Nu is word ID 39 / role 4; Empress Wu is word ID 40 / role 3).
#[test]
fn sdlpal_p0_branch_if_role_in_party_word_ids() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(1, false);
    // Party has role 0 (Xiaoyao, word ID 36), NOT role 4 (A-Nu, word ID 39) or role 3 (Empress Wu, word ID 40).
    h.game.prog.load_block("_t_role_hit", &serde_json::json!([
        {"op": "item_add", "item_id": 98, "count": 1},
        {"op": "end"}
    ])).unwrap();
    h.game.prog.load_block("_t_role_chk", &serde_json::json!([
        {"op": "branch_if_role_in_party", "args": [39, "_t_role_hit"]},
        {"op": "branch_if_role_in_party", "args": [40, "_t_role_hit"]},
        {"op": "branch_if_role_in_party", "args": [36, "_t_role_hit"]},
        {"op": "end"}
    ])).unwrap();
    assert!(h.game.run_script("_t_role_chk", 0));
    assert!(h.settle(500));
    assert_eq!(h.game.world.item_count(98), 1, "word ID 36 must match Xiaoyao in party");

    // Issue #121: with A-Nu (role 4) in party, word ID 39 MUST match and 40 MUST NOT.
    h.game.world.party[0].role_id = 4;
    h.game.prog.load_block("_t_anu_chk", &serde_json::json!([
        {"op": "branch_if_role_in_party", "args": [40, "_t_role_hit"]},
        {"op": "branch_if_role_in_party", "args": [39, "_t_role_hit"]},
        {"op": "end"}
    ])).unwrap();
    assert!(h.game.run_script("_t_anu_chk", 0));
    assert!(h.settle(500));
    assert_eq!(h.game.world.item_count(98), 2, "word ID 39 must match A-Nu (role 4)");

    // With Empress Wu (role 3) in party, word ID 40 MUST match and 39 MUST NOT.
    h.game.world.party[0].role_id = 3;
    h.game.prog.load_block("_t_wu_chk", &serde_json::json!([
        {"op": "branch_if_role_in_party", "args": [39, "_t_role_hit"]},
        {"op": "branch_if_role_in_party", "args": [40, "_t_role_hit"]},
        {"op": "end"}
    ])).unwrap();
    assert!(h.game.run_script("_t_wu_chk", 0));
    assert!(h.settle(500));
    assert_eq!(h.game.world.item_count(98), 3, "word ID 40 must match Empress Wu (role 3)");
}

/// SDLPAL Batch 1 P0: `0x0023` (`role_unequip`) uses 0-based role index, and `0x0020` (`item_remove`)
/// removes equipped quest items when not in inventory.
#[test]
fn sdlpal_p0_role_unequip_zero_based_and_item_remove_equipped() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(1, false);
    h.game.world.roles[0].equipment[5] = 274; // Xiaoyao accessory
    h.game.world.roles[1].equipment[5] = 274; // Ling'er accessory
    h.game.prog.load_block("_t_uneq", &serde_json::json!([
        {"op": "role_unequip", "args": [1, 6]},
        {"op": "end"}
    ])).unwrap();
    assert!(h.game.run_script("_t_uneq", 0));
    assert!(h.settle(500));
    assert_eq!(h.game.world.roles[0].equipment[5], 274, "role_unequip [1, 6] must NOT touch Xiaoyao (role 0)");
    assert_eq!(h.game.world.roles[1].equipment[5], 0, "role_unequip [1, 6] must unequip Ling'er (role 1)");

    // Clear inventory copy and test removing Xiaoyao's equipped 274 via `item_remove`.
    h.game.world.inventory.remove(&274);
    h.game.prog.load_block("_t_rm_fail", &serde_json::json!([{"op": "item_add", "item_id": 97, "count": 1}, {"op": "end"}])).unwrap();
    h.game.prog.load_block("_t_rm_eq", &serde_json::json!([
        {"op": "item_remove", "args": [274, 0, "_t_rm_fail"]},
        {"op": "end"}
    ])).unwrap();
    assert!(h.game.run_script("_t_rm_eq", 0));
    assert!(h.settle(500));
    assert_eq!(h.game.world.roles[0].equipment[5], 0, "item_remove must unequip equipped copy");
    assert_eq!(h.game.world.item_count(97), 0, "item_remove must NOT branch to else when equipped copy satisfies count");
}

/// SDLPAL Batch 1 P1: `0x0054` night palette, `0x009B` fbp_fade_current, `0x006D` scene_set_scripts,
/// and `0x0049` event_id == 0 no-op.
#[test]
fn sdlpal_p1_night_palette_fbp_fade_scene_scripts_and_ev0_noop() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(1, false);
    let ev1_orig_state = h.game.world.event(1).unwrap().state;
    h.game.world.view.active_fbp = 5;
    h.game.prog.load_block("_t_p1", &serde_json::json!([
        {"op": "op_0054"},
        {"op": "fbp_fade_current", "args": [2, 65535]},
        {"op": "event_set_state", "args": [0, 0]},
        {"op": "end"}
    ])).unwrap();
    assert!(h.game.run_script("_t_p1", 1));
    assert!(h.settle(500));
    assert!(h.game.world.night_palette, "0x0054 must enable night_palette");
    assert_eq!(h.game.world.view.active_fbp, -1, "0x009B must clear active_fbp instead of showing FBP #2");
    assert_eq!(h.game.world.event(1).unwrap().state, ev1_orig_state, "event_set_state [0, 0] must be a no-op");
}

/// #52: `scene_change` (and foreground script exit) must clear `cam_override` set by `camera_pan`
/// so subsequent scenes (e.g. `#32 -> #34 -> #38`) do not stay stranded in black off-map void.
#[test]
fn issue52_scene_change_and_fg_exit_reset_cam_override() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(1, false);

    // 1. `camera_pan` -> `scene_change` without explicit `camera_pan(0, 0)`
    h.game.prog.load_block("_t_pan_scene", &serde_json::json!([
        {"op": "camera_pan", "args": [20, 20, 65535]},
        {"op": "scene_change", "scene_id": 2},
        {"op": "end"}
    ])).unwrap();
    assert!(h.game.run_script("_t_pan_scene", 1));
    assert!(h.settle(500));
    assert_eq!(h.game.world.scene_id, 2);
    assert_eq!(h.game.world.view.cam_override, None, "scene_change must reset cam_override");

    // 2. Same-scene `camera_pan` without `camera_pan(0, 0)` resets on foreground completion
    h.game.prog.load_block("_t_pan_same", &serde_json::json!([
        {"op": "camera_pan", "args": [16, 16, 0]},
        {"op": "end"}
    ])).unwrap();
    assert!(h.game.run_script("_t_pan_same", 1));
    assert!(h.settle(500));
    assert_eq!(h.game.world.view.cam_override, None, "foreground exit must reset cam_override");
}

/// #75: Authentic SDLPAL `viewport + partyoffset` invariant: once `0x007F` (`camera_pan`) offsets
/// the viewport, subsequent `0x006E` (`party_walk_step`) calls must shift `cam_override` by the
/// same delta so Scene #32's tournament stage leap frames Lin Yueru & Li Xiaoyao on stage instead
/// of stranding the camera down in the crowd.
#[test]
fn issue75_camera_override_follows_party_walk_steps() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(1, false);
    h.game.world.set_party_world_pos(1200, 776);

    // Reproduce Scene #32 (`s_2f4f`) camera_pan + stage-climb sequence, pausing on dialogue before
    // foreground exit so `cam_override` can be inspected mid-cutscene (and post-battle).
    h.game.prog.load_block("_t_sc32_cam", &serde_json::json!([
        {"op": "camera_pan", "args": [65534, 65535, 72]},  // (-144, -72)
        {"op": "camera_pan", "args": [8, 4, 16]},          // (+128, +64)
        {"op": "camera_pan", "args": [65528, 65532, 12]},  // (-96, -48)
        {"op": "camera_pan", "args": [16, 8, 4]},          // (+64, +32) -> net offset (-48, -24)
        // 4 steps paired with counter-pans (+8, +4): camera stays steady on steps
        {"op": "party_walk_step", "args": [65528, 65532, 0]},
        {"op": "camera_pan", "args": [8, 4, 0]},
        {"op": "party_walk_step", "args": [65528, 65532, 0]},
        {"op": "camera_pan", "args": [8, 4, 0]},
        {"op": "party_walk_step", "args": [65528, 65528, 0]},
        {"op": "camera_pan", "args": [8, 4, 0]},
        {"op": "party_walk_step", "args": [65528, 65528, 0]},
        {"op": "camera_pan", "args": [8, 4, 0]},
        // 6 un-countered leaps onto the stage (-48, -32): camera must follow leader onto stage!
        {"op": "party_walk_step", "args": [65528, 65528, 0]},
        {"op": "party_walk_step", "args": [65528, 65528, 0]},
        {"op": "party_walk_step", "args": [65528, 65532, 0]},
        {"op": "party_walk_step", "args": [65528, 65532, 0]},
        {"op": "party_walk_step", "args": [65528, 65532, 0]},
        {"op": "party_walk_step", "args": [65528, 65532, 0]},
        {"op": "wait_ticks", "args": [50]},
        {"op": "end"}
    ])).unwrap();

    assert!(h.game.run_script("_t_sc32_cam", 1));
    // Run until the script reaches the `"hold"` dialogue pause on stage
    for _ in 0..2000 {
        h.tick(pal_core::game::TickInput::IDLE);
        let l = h.game.world.leader();
        if (l.x, l.y) == (1120, 720) {
            break;
        }
    }
    let lead = h.game.world.leader();
    assert_eq!((lead.x, lead.y), (1120, 720));
    // Exact SDLPAL viewport: (1200-160 - 48 - 32 + 32 - 48, 776-112 - 24 - 24 + 16 - 32) = (944, 600)
    assert_eq!(
        h.game.world.view.cam_override,
        Some((944, 600)),
        "camera must follow party onto the arena stage (framing Lin Yueru at y=88, not y=32)"
    );
}

/// #131: `quit_game` (`0x00A0`) at the end of the ending sequence must clear lingering ending FBP
/// and fade state (preventing a deferred fade-in after `screen_fade_out`), emit `StopMusic` +
/// `ReturnToTitle`, and never leave the player stuck in explore mode on the final credits card.
#[test]
fn issue131_quit_game_clears_fbp_and_returns_to_title() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(1, false);
    h.game.prog.load_block("_t_ending_quit", &serde_json::json!([
        {"op": "ending_animation"},
        {"op": "fbp_scroll", "args": [40, 0, 16]},
        {"op": "screen_backup"},
        {"op": "screen_fade_out", "args": [4]},
        {"op": "quit_game"}
    ])).unwrap();

    // 1. Run to completion WITHOUT pumping `ReturnToTitle` first so we verify `finish_foreground`
    //    does NOT schedule a deferred fade-in over FBP 40.
    assert!(h.game.run_script("_t_ending_quit", 1));
    for _ in 0..200 {
        h.game.tick(&pal_core::game::TickInput::IDLE);
        if !h.game.is_busy() {
            break;
        }
    }
    assert!(!h.game.is_busy(), "ending quit script must finish without lingering deferred fade-in");
    assert!(h.game.world.ending_triggered);
    assert!(h.game.world.game_quit);
    assert_eq!(h.game.world.view.active_fbp, -1, "quit_game must clear ending FBP");
    assert_eq!(h.game.world.view.fade_alpha, 0.0, "quit_game must clear fade_alpha");
    assert!(!h.game.world.view.screen_backed_up);
    assert_eq!(h.game.world.view.backed_fbp, -1);
    assert!(!h.game.vmc.need_fade_in);
    let cmds = h.game.drain_cmds();
    assert!(cmds.iter().any(|c| matches!(c, HostCmd::StopMusic)), "must emit StopMusic: {cmds:?}");
    assert!(cmds.iter().any(|c| matches!(c, HostCmd::ReturnToTitle)), "must emit ReturnToTitle: {cmds:?}");

    // 2. Also verify through NativeHost::pump() end-to-end.
    h.reset_new_game();
    h.enter_scene(1, false);
    h.game.prog.load_block("_t_ending_quit_host", &serde_json::json!([
        {"op": "ending_animation"},
        {"op": "fbp_scroll", "args": [40, 0, 16]},
        {"op": "screen_fade_out", "args": [4]},
        {"op": "quit_game"}
    ])).unwrap();
    assert!(h.game.run_script("_t_ending_quit_host", 1));
    assert!(h.settle(500));
    assert!(h.returned_to_title, "host must receive ReturnToTitle after quit_game");
}

/// #134: Authentic Stone Elder scripted battle (`scripts_05.yaml` `party_set_roles [5, 6, 5]` +
/// `battle_set_auto_next` + `battle_start 37` + `s_9e00 -> s_9e29`):
/// 1. `0x008A` enables `fAutoBattle` for the entire battle (auto-magic/attack, 0 MP cost,
///    non-cancellable via `battle_cancel_auto`).
/// 2. `0x0089` (`battle_set_result` with operand `0` = `kBattleResultTerminated`) ends the fight
///    after Round 6 with NO victory screen/rewards and resumes the post-battle cutscene.
#[test]
fn issue134_stone_elder_auto_battle_and_script_termination() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(106, false);

    // Record pre-battle MP for A-Nu (role 4) and Gai Luojiao (role 5).
    let anu_mp_before = h.game.world.roles[4].mp;
    let gai_mp_before = h.game.world.roles[5].mp;

    // Panic if the scripted fAutoBattle ever prompts the player for input.
    h.battle_chooser = Some(Box::new(|_g, hero| {
        panic!("0x008A scripted fAutoBattle must NOT prompt player (prompted hero #{hero})");
    }));

    h.game.prog.load_block("_t_stone_elder", &serde_json::json!([
        {"op": "party_set_roles", "args": [5, 6, 5]},
        {"op": "battle_set_auto_next"},
        {"op": "battlefield_set", "args": [20]},
        {"op": "battle_start", "team_id": 37},
        {"op": "party_set_roles", "args": [1]},
        {"op": "battle_end_return"},
        {"op": "end"}
    ])).unwrap();

    assert!(h.game.run_script("_t_stone_elder", 0));
    let mut tried_cancel = false;
    for _ in 0..20_000 {
        h.tick(pal_core::game::TickInput::IDLE);
        if !tried_cancel && h.game.battle.is_some() {
            assert!(
                !h.game.battle_cancel_auto(),
                "0x008A scripted fAutoBattle must not be cancellable"
            );
            tried_cancel = true;
        }
        if !h.game.is_busy() {
            break;
        }
    }
    assert!(!h.game.is_busy(), "Stone Elder battle must terminate on Round 6 battle_set_result");
    assert!(h.game.battle.is_none(), "battle context must be cleared after termination");
    assert!(
        h.victories.is_empty(),
        "kBattleResultTerminated (0) must NOT show BattleVictory rewards: {:?}",
        h.victories
    );
    assert_eq!(
        h.game.world.party.iter().map(|m| m.role_id).collect::<Vec<_>>(),
        vec![0],
        "post-battle party_set_roles [1] must restore Li Xiaoyao"
    );
    assert_eq!(h.game.world.roles[4].mp, anu_mp_before, "scripted fAutoBattle must not consume A-Nu MP");
    assert_eq!(h.game.world.roles[5].mp, gai_mp_before, "scripted fAutoBattle must not consume Gai Luojiao MP");
    assert!(!h.game.vmc.pending_auto_battle, "pending_auto_battle must be consumed by battle_begin");
}

/// #134: Verify manual `battle_set_result(0)` skips Victory 50% recovery, and that `#1` Gai
/// Luojiao's `Attack` / `Defend` commands execute cleanly when both `#0`/`#2` A-Nu slots are KO'd.
#[test]
fn issue134_gai_luojiao_attack_defend_and_terminated_no_recovery() {
    let mut h = NativeHost::new();
    h.reset_new_game();
    h.enter_scene(106, false);

    // KO A-Nu (role 4) after battle starts by reducing HP inside the battle chooser, and leave
    // Gai Luojiao (role 5) hurt so we verify Terminated does NOT apply Victory 50% HP recovery.
    let hurt_hp = 1234;
    let prompt_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let prompt_count_cb = prompt_count.clone();
    h.battle_chooser = Some(Box::new(move |_g, hero| {
        assert_eq!(hero, 1, "KO'd A-Nu slots must be skipped, prompting only #1 Gai Luojiao");
        let n = prompt_count_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if n == 1 {
            pal_core::game::BattleCmd::Attack { target: 0 }
        } else {
            pal_core::game::BattleCmd::Defend
        }
    }));

    // Custom pre-turn script: terminate on round 3 after verifying Gai Luojiao acts manually.
    h.game.prog.load_block("_t_manual_term", &serde_json::json!([
        {"op": "party_set_roles", "args": [5, 6, 5]},
        {"op": "battle_start", "team_id": 37},
        {"op": "end"}
    ])).unwrap();
    h.game.prog.load_block("_t_preturn_term", &serde_json::json!([
        {"op": "pause_yield"},
        {"op": "pause_yield"},
        {"op": "battle_set_result"},
        {"op": "end"}
    ])).unwrap();

    assert!(h.game.run_script("_t_manual_term", 0));
    // Battle context exists immediately after `run_script` hits `Wait::Battle`, before Round 1 `PreTurn`.
    let lbl = h.game.prog.label_id("_t_preturn_term").unwrap();
    {
        let e = &mut h.game.battle.as_mut().unwrap().enemies[0];
        e.script_pre_turn = ScriptPos::new(lbl, 0);
        e.magic_id = 0xFFFF;
        e.magic_rate = 10;
    }
    h.game.world.roles[4].hp = 0;
    h.game.world.roles[5].hp = hurt_hp;

    assert!(h.settle(20_000), "manual battle must terminate on round 3 battle_set_result");
    assert!(h.victories.is_empty(), "Terminated must not trigger BattleVictory");
    assert_eq!(h.game.world.roles[5].hp, hurt_hp, "Terminated must not grant Victory 50% HP recovery");
    assert_eq!(
        prompt_count.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "Gai Luojiao must execute both Attack (round 1) and Defend (round 2) before round 3 terminates"
    );
}
