//! Battle HUD: party status strip, 4-way Bagua command wheel, target reticles, and victory overlay.

use super::*;

/// Always-visible bottom-right party `PLAYERINFOBOX` strip + status badges during battle.
pub(super) fn draw_battle_party_strip(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    b: &BattleVisuals,
    s: i32,
    hd: bool,
) {
    for (idx, hero) in b.heroes.iter().take(3).enumerate() {
        let hx = 91 + (idx as i32) * 77;
        let is_active = b.prompting && idx == b.active_hero;
        let atb = if is_active { 100 } else { hero.atb_pct as i32 };
        let poisoned = hero.statuses.contains(&99);
        draw_player_info_box(
            fb,
            cache,
            fonts,
            hx,
            165,
            hero.role_id,
            hero.avatar_rgm,
            hero.hp,
            hero.max_hp,
            hero.mp,
            hero.max_mp,
            atb,
            is_active,
            poisoned,
            &hero.statuses,
            s,
            hd,
        );
    }
}

/// Authentic 1995 SDLPAL dual stacked single-line scroll banners for Battle Victory
/// (EXP banner + Cash banner, plus optional compact Level-Up box below).
pub(super) fn draw_battle_victory(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    s: i32,
    hd: bool,
) {
    let info = &ui.battle_victory;
    if ui.classic_strict && !hd {
        // Authentic SDLPAL `PAL_BattleWon()` (`battle.c:1011-1030`):
        // "獲得經驗值" (width 5 -> w1=8, ww1=0) box at (83,60), "打敗敵人得 ... 文錢" box at (65,105).
        let (exp_lbl, beat_lbl, dollar_lbl) = match ui.lang {
            pal_core::Language::En => ("Gained EXP", "Won", "Wen"),
            pal_core::Language::ZhHans => ("获得经验值", "打败敌人得", "文钱"),
            pal_core::Language::ZhHant => ("獲得經驗值", "打敗敵人得", "文錢"),
        };
        draw_pal_single_line_box(fb, cache, 83, 60, 8, s, hd);
        draw_pal_single_line_box(fb, cache, 65, 105, 10, s, hd);
        fonts.draw_text(fb, 95 * s, 70 * s, exp_lbl, (16 * s) as u16, Color::BLACK);
        fonts.draw_text(fb, 77 * s, 115 * s, beat_lbl, (16 * s) as u16, Color::BLACK);
        fonts.draw_text(fb, 197 * s, 115 * s, dollar_lbl, (16 * s) as u16, Color::BLACK);
        draw_pal_number(fb, cache, info.exp.max(0) as u32, 5, 182, 74, NumColor::Yellow, true, s, hd);
        let cash_digits = info.cash.max(0).to_string().len() as i32;
        let cash_x = 162 + ((5 - cash_digits).max(0) * 6) / 2;
        draw_pal_number(fb, cache, info.cash.max(0) as u32, 5, cash_x, 119, NumColor::Yellow, false, s, hd);
        return;
    }
    let has_lv = !info.level_ups.is_empty();
    let top_y = if has_lv { 36 } else { 62 };

    let exp_line = match ui.lang {
        pal_core::Language::En => format!("Gained {} EXP", info.exp),
        pal_core::Language::ZhHans => format!("获得经验值 {}", info.exp),
        pal_core::Language::ZhHant => format!("獲得經驗值 {}", info.exp),
    };
    let cash_line = match ui.lang {
        pal_core::Language::En => format!("Gained {} Wen", info.cash),
        pal_core::Language::ZhHans => format!("获得金钱 {} 文", info.cash),
        pal_core::Language::ZhHant => format!("獲得金錢 {} 文", info.cash),
    };

    for (idx, text) in [&exp_line, &cash_line].iter().enumerate() {
        let est_px = if ui.lang.is_en() {
            (text.chars().count() as i32) * 7 + 22
        } else {
            (text.chars().count() as i32) * 11 + 24
        };
        let n_len = ((est_px + 15) / 16).clamp(7, 15);
        let box_w = 16 + n_len * 16;
        let bx = (320 - box_w) / 2;
        let by = top_y + (idx as i32) * 36;
        draw_pal_single_line_box(fb, cache, bx, by, n_len, s, hd);
        fonts.draw_text_centered(
            fb,
            (bx + box_w / 2) * s,
            (by + 11) * s,
            text,
            (10 * s) as u16,
            Color::GOLD_HI,
            Some(Color::BLACK),
        );
    }

    if has_lv {
        let extra_rows = info.level_ups.len().min(4) as i32;
        let n_cols = 10;
        let bx = 64;
        let by = top_y + 74;
        let (bw, _) = draw_pal_box(fb, cache, bx, by, (extra_rows - 1).max(0), n_cols, 0, s, hd);
        let cx = bx + bw / 2 - 2;
        for (i, lv) in info.level_ups.iter().take(4).enumerate() {
            let ry = by + 11 + (i as i32) * 17;
            let line = format!("★ {lv}");
            fonts.draw_text_centered(
                fb,
                cx * s,
                ry * s,
                &line,
                (10 * s) as u16,
                CONFIRMED_GREEN,
                Some(Color::BLACK),
            );
        }
    }

    ui.hit_rects.push(HitRect {
        x: 0,
        y: 0,
        w: 320,
        h: 200,
        tag: HitTag::BattleVictoryConfirm,
    });
}

/// Authentic 1995 DOS Battle HUD (`PAL_BattleUIUpdate`):
/// - Bottom-left 4-way Bagua diamond cross icons (`40..43`), shown ONLY when awaiting player input
/// - Active hero bouncing arrow (`69`)
/// - Misc submenu (`2, 20`) 9-slice Style 0 box
/// - Centered single-line scroll target banner & Style 1 Magic/Item pickers
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_battle_hud(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    battle: Option<&BattleVisuals>,
    phase: BattleSubPhase,
    s: i32,
    hd: bool,
) {
    let Some(b) = battle else { return };
    // Hide the command wheel & menus during attack/spell/enemy animations (authentic SDLPAL behavior).
    if !b.prompting {
        return;
    }

    // 1. Bottom-left 4-way Bagua diamond cross icons (uibattle.c:813-816)
    let coop_valid = b.heroes.iter().filter(|h| h.hp > 0).count() > 1;
    let icons = [
        (SPR_BATTLE_ATTACK, 27, 140, true),
        (SPR_BATTLE_MAGIC, 0, 155, true),
        (SPR_BATTLE_COOP, 54, 155, coop_valid),
        (SPR_BATTLE_MISC, 27, 170, true),
    ];
    let in_cmd_or_misc = matches!(phase, BattleSubPhase::CommandWheel | BattleSubPhase::MiscMenu);
    for (idx, &(fidx, ix, iy, valid)) in icons.iter().enumerate() {
        let selected = in_cmd_or_misc && ui.battle_cmd_cursor == idx;
        if selected {
            blit_atlas_frame(fb, cache, "ui", "spriteui", fidx, ix * s, iy * s, s, hd);
        } else if valid {
            if !hd {
                // Authentic SDLPAL `uibattle.c:1072`: `PAL_RLEBlitMonoColor(..., 0, -4)`.
                blit_atlas_frame_pal_mono(
                    fb, cache, "ui", "spriteui", fidx, ix * s, iy * s, s, hd, 0x00, -4, [170, 170, 170],
                );
            } else {
                blit_atlas_frame_mono(fb, cache, "ui", "spriteui", fidx, ix * s, iy * s, s, hd, [132, 132, 140]);
            }
        } else if !hd {
            // Authentic SDLPAL `uibattle.c:1077`: `PAL_RLEBlitMonoColor(..., 0x10, -4)`.
            blit_atlas_frame_pal_mono(
                fb, cache, "ui", "spriteui", fidx, ix * s, iy * s, s, hd, 0x10, -4, [128, 44, 44],
            );
        } else {
            blit_atlas_frame_mono(fb, cache, "ui", "spriteui", fidx, ix * s, iy * s, s, hd, [128, 44, 44]);
        }
        if matches!(
            phase,
            BattleSubPhase::CommandWheel
                | BattleSubPhase::MiscMenu
                | BattleSubPhase::SelectEnemyForAttack
                | BattleSubPhase::SelectEnemyForCoop
        ) {
            ui.hit_rects.push(HitRect {
                x: ix,
                y: iy,
                w: 30,
                h: 30,
                tag: HitTag::BattleCommand(idx),
            });
        }
    }

    // 2. Active hero indicator arrow above hero sprite
    if let Some(hero) = b.heroes.get(b.active_hero) {
        let (ax, ay) = if !hd {
            (hero.x - 8, (hero.y - 74).max(8))
        } else {
            (hero.x - 4, (hero.y - 68).max(8))
        };
        let arrow = if ui.classic_strict && !b.target_blink {
            SPR_CURSOR_RED_DOWN
        } else {
            SPR_CURSOR_DOWN
        };
        blit_atlas_frame(
            fb,
            cache,
            "ui",
            "spriteui",
            arrow,
            ax * s,
            ay * s,
            s,
            hd,
        );
    }

    // Register clickable enemy hitboxes when choosing an enemy target
    if matches!(
        phase,
        BattleSubPhase::CommandWheel
            | BattleSubPhase::SelectEnemyForAttack
            | BattleSubPhase::SelectEnemyForCoop
            | BattleSubPhase::SelectEnemyForMagic(_)
            | BattleSubPhase::SelectEnemyForItem(_)
    ) {
        for (idx, enemy) in b.enemies.iter().enumerate() {
            if !enemy.alive {
                continue;
            }
            ui.hit_rects.push(HitRect {
                x: enemy.x - 24,
                y: enemy.y - 48,
                w: 48,
                h: 48,
                tag: HitTag::BattleEnemy(idx),
            });
        }
    }

    // Register clickable hero sprite + PLAYERINFOBOX hitboxes when choosing an ally target
    if matches!(
        phase,
        BattleSubPhase::SelectAllyForMagic(_) | BattleSubPhase::SelectAllyForItem(_)
    ) {
        for (idx, hero) in b.heroes.iter().take(3).enumerate() {
            ui.hit_rects.push(HitRect {
                x: hero.x - 24,
                y: hero.y - 54,
                w: 48,
                h: 56,
                tag: HitTag::BattleHero(idx),
            });
            let hx = 91 + (idx as i32) * 77;
            ui.hit_rects.push(HitRect {
                x: hx,
                y: 165,
                w: 75,
                h: 35,
                tag: HitTag::BattleHero(idx),
            });
        }
    }

    match phase {
        BattleSubPhase::CommandWheel => {}
        BattleSubPhase::MiscMenu => {
            let n_cols = if ui.lang.is_en() { 3 } else { 1 };
            let classic = ui.classic_strict;
            // Authentic SDLPAL `uibattle.c:368-376` (`#ifdef PAL_CLASSIC`):
            // 5 rows at `(2, 20)`: 圍攻 / 道具 / 防禦 / 逃跑 / 狀態.
            let misc_labels: Vec<&str> = if classic {
                vec![
                    tr(ui, "圍攻", "围攻", "Auto"),
                    tr(ui, "道具", "道具", "Item"),
                    tr(ui, "防禦", "防御", "Defend"),
                    tr(ui, "逃跑", "逃跑", "Flee"),
                    tr(ui, "狀態", "状态", "Status"),
                ]
            } else {
                vec![
                    tr(ui, "物品", "物品", "Item"),
                    tr(ui, "防禦", "防御", "Defend"),
                    tr(ui, "圍攻", "围攻", "Auto"),
                    tr(ui, "逃跑", "逃跑", "Flee"),
                ]
            };
            let box_rows = if classic { 4 } else { 3 };
            let (bw, _) = draw_pal_box(fb, cache, 2, 20, box_rows, n_cols, 0, s, hd);
            let sel_col = if classic { ui.classic_selected_color() } else { Color::GOLD_HI };
            let font_px = if classic { (16 * s) as u16 } else { (11 * s) as u16 };
            for (i, label) in misc_labels.iter().enumerate() {
                let ry = (if classic { 32 } else { 33 }) + (i as i32) * 18;
                let sel = ui.battle_misc_cursor == i;
                if classic {
                    // SDLPAL `uibattle.c:371-375`: `PAL_XY(16, 32 + i * 18)`, `MENUITEM_COLOR = 0x4F`.
                    let unsel_col = Color::rgba(196, 184, 172, 255);
                    fonts.draw_text_outlined(
                        fb,
                        16 * s,
                        ry * s,
                        label,
                        font_px,
                        if sel { sel_col } else { unsel_col },
                        Color::BLACK,
                    );
                } else {
                    fonts.draw_text_centered(
                        fb,
                        (2 + bw / 2 - 4) * s,
                        ry * s,
                        label,
                        font_px,
                        if sel { sel_col } else { Color::PAPER_TEXT },
                        Some(Color::BLACK),
                    );
                }
                ui.hit_rects.push(HitRect {
                    x: 10,
                    y: ry - 2,
                    w: bw - 18,
                    h: 17,
                    tag: HitTag::BattleMiscItem(i),
                });
            }
        }
        BattleSubPhase::SelectEnemyForAttack
        | BattleSubPhase::SelectEnemyForCoop
        | BattleSubPhase::SelectEnemyForMagic(_)
        | BattleSubPhase::SelectEnemyForItem(_) => {
            // Authentic SDLPAL `PAL_CLASSIC` (#119): target selection flashes the enemy sprite
            // directly (`target_blink`) with no top-center target banner box.
        }
        BattleSubPhase::SelectAllyForMagic(id) | BattleSubPhase::SelectAllyForItem(id) => {
            if let Some(sel_idx) = b.selected_ally {
                if let Some(hero) = b.heroes.get(sel_idx) {
                    let arrow = if b.target_blink { SPR_CURSOR_YELLOW_UP } else { SPR_CURSOR_UP };
                    blit_atlas_frame(
                        fb,
                        cache,
                        "ui",
                        "spriteui",
                        arrow,
                        (hero.x - 8) * s,
                        (hero.y - 67).max(4) * s,
                        s,
                        hd,
                    );
                    if !ui.classic_strict {
                        let skill_name = match phase {
                            BattleSubPhase::SelectAllyForMagic(_) => ui.catalog.magic_name(id),
                            _ => ui.catalog.item_name(id),
                        };
                        let label = format!("{} → {}", skill_name, hero.name);
                        let n_len = ((label.chars().count() as i32 * 10 + 18) / 16).clamp(5, 15);
                        let box_w = 16 + n_len * 16;
                        let bx = (320 - box_w) / 2;
                        draw_pal_single_line_box(fb, cache, bx, 6, n_len, s, hd);
                        fonts.draw_text_centered(
                            fb,
                            160 * s,
                            17 * s,
                            &label,
                            (10 * s) as u16,
                            CONFIRMED_GREEN,
                            Some(Color::BLACK),
                        );
                    }
                }
            }
        }
        BattleSubPhase::SelectMagic => {
            if s == 1 && fonts.has_wor16_bitmap() && !ui.lang.is_en() {
                // Authentic SDLPAL battle magic picker shares `PAL_MagicSelectionMenu` (`magicmenu.c`)
                // 3x5 brocade box, top-left MP box, and yellow WOR16 description.
                super::grids::draw_magic_grid_ex(fb, cache, fonts, ui, state, s, hd, true, b.active_hero);
                return;
            }
            draw_pal_box(fb, cache, 2, 0, 5, 17, 1, s, hd);
            let role_id = state
                .party
                .get(b.active_hero)
                .map(|p| p.role_id as usize)
                .unwrap_or(b.active_hero);
            let magics: Vec<u16> = state
                .roles
                .get(role_id)
                .map(|r| r.magics.iter().copied().filter(|&m| m > 0).collect())
                .unwrap_or_default();
            if magics.is_empty() {
                fonts.draw_text_centered(
                    fb,
                    160 * s,
                    56 * s,
                    tr(ui, "（尚未習得任何仙術）", "（尚未习得任何仙术）", "(No spells learned)"),
                    (10 * s) as u16,
                    Color::PAPER_TEXT,
                    Some(Color::BLACK),
                );
            } else {
                let page_start = (ui.grid_cursor / 12) * 12;
                for (slot, &mid) in magics.iter().skip(page_start).take(12).enumerate() {
                    let idx = page_start + slot;
                    let col = (slot % 2) as i32;
                    let row = (slot / 2) as i32;
                    let cx = 16 + col * 144;
                    let cy = 13 + row * 17;
                    let sel = ui.grid_cursor == idx;
                    let label = ui.catalog.magic_name(mid);
                    fonts.draw_text_outlined(
                        fb,
                        cx * s,
                        cy * s,
                        &label,
                        (10 * s) as u16,
                        if sel { Color::GOLD_HI } else { Color::PAPER_TEXT },
                        Color::BLACK,
                    );
                    let cost = ui.catalog.magic_cost(mid);
                    draw_pal_number(fb, cache, cost as u32, 3, cx + 112, cy + 3, NumColor::Cyan, true, s, hd);
                    ui.hit_rects.push(HitRect {
                        x: cx - 2,
                        y: cy - 2,
                        w: 138,
                        h: 16,
                        tag: HitTag::GridCell(idx),
                    });
                }
                // Sleek description bar directly below the 2x6 spell picker (above PLAYERINFOBOX)
                if let Some(&mid) = magics.get(ui.grid_cursor) {
                    let cost = ui.catalog.magic_cost(mid);
                    let is_enemy = ui.catalog.magic_target_enemy.get(&mid).copied().unwrap_or(true);
                    let is_all = ui.catalog.magic_target_all.get(&mid).copied().unwrap_or(false);
                    let scope = match (is_enemy, is_all) {
                        (true, true) => tr(ui, "敵全體", "敌全体", "All Enemies"),
                        (true, false) => tr(ui, "敵單體", "敌单体", "1 Enemy"),
                        (false, true) => tr(ui, "我全體", "我全体", "All Allies"),
                        (false, false) => tr(ui, "我單體", "我单体", "1 Ally"),
                    };
                    let desc = ui.catalog.magic_descs.get(&mid).map(|s| s.as_str()).unwrap_or("");
                    let summary = if desc.is_empty() {
                        format!("[{}]  MP:{}", scope, cost)
                    } else {
                        format!("[{} · MP:{}] {}", scope, cost, desc)
                    };
                    let wrapped = fonts.wrap_text(&summary, (9 * s) as u16, 304 * s);
                    if let Some(line) = wrapped.first() {
                        fonts.draw_text_outlined(
                            fb,
                            8 * s,
                            136 * s,
                            line,
                            (9 * s) as u16,
                            Color::PAPER_TEXT,
                            Color::BLACK,
                        );
                    }
                }
            }
        }
        BattleSubPhase::SelectItem => {
            if s == 1 && fonts.has_wor16_bitmap() && !ui.lang.is_en() {
                // Authentic SDLPAL battle item picker shares `PAL_ItemSelectMenu` (`itemmenu.c`)
                // 3x7 brocade box, `ITEMBOX` at `(5, 132)`, and yellow WOR16 description.
                super::grids::draw_item_grid_ex(fb, cache, fonts, ui, state, s, hd, true);
                return;
            }
            draw_pal_box(fb, cache, 2, 0, 5, 17, 1, s, hd);
            let items = ui.battle_usable_items(state);
            if items.is_empty() {
                fonts.draw_text_centered(
                    fb,
                    160 * s,
                    56 * s,
                    tr(ui, "（行囊中沒有可用物品）", "（行囊中没有可用物品）", "(No usable items)"),
                    (10 * s) as u16,
                    Color::PAPER_TEXT,
                    Some(Color::BLACK),
                );
            } else {
                let page_start = (ui.grid_cursor / 12) * 12;
                for (slot, &(item_id, qty)) in items.iter().skip(page_start).take(12).enumerate() {
                    let idx = page_start + slot;
                    let col = (slot % 2) as i32;
                    let row = (slot / 2) as i32;
                    let cx = 16 + col * 144;
                    let cy = 13 + row * 17;
                    let sel = ui.grid_cursor == idx;
                    let label = ui.catalog.item_name(item_id);
                    fonts.draw_text_outlined(
                        fb,
                        cx * s,
                        cy * s,
                        &label,
                        (10 * s) as u16,
                        if sel { Color::GOLD_HI } else { Color::PAPER_TEXT },
                        Color::BLACK,
                    );
                    draw_pal_number(fb, cache, qty as u32, 2, cx + 118, cy + 3, NumColor::Cyan, true, s, hd);
                    ui.hit_rects.push(HitRect {
                        x: cx - 2,
                        y: cy - 2,
                        w: 138,
                        h: 16,
                        tag: HitTag::GridCell(idx),
                    });
                }
                // Sleek description bar directly below the 2x6 item picker (above PLAYERINFOBOX)
                if let Some(&(item_id, _)) = items.get(ui.grid_cursor) {
                    let throwable = ui.catalog.item_throwable.get(&item_id).copied().unwrap_or(false);
                    let usable = ui.catalog.item_usable.get(&item_id).copied().unwrap_or(false);
                    let is_all = ui.catalog.item_target_all.get(&item_id).copied().unwrap_or(false);
                    let kind_tag = if throwable && !usable {
                        if is_all {
                            tr(ui, "暗器·全體", "暗器·全体", "Throw All")
                        } else {
                            tr(ui, "暗器·投擲", "暗器·投掷", "Throw")
                        }
                    } else if is_all {
                        tr(ui, "道具·全體", "道具·全体", "Use All")
                    } else {
                        tr(ui, "道具·單體", "道具·单体", "Use")
                    };
                    let raw_desc = ui.catalog.item_descs.get(&item_id).map(|s| s.as_str()).unwrap_or("");
                    let desc = raw_desc
                        .replace('\r', "")
                        .replace('\n', if ui.lang.is_en() { " " } else { "" });
                    let summary = if desc.is_empty() {
                        format!("[{}]", kind_tag)
                    } else {
                        format!("[{}] {}", kind_tag, desc)
                    };
                    let wrapped = fonts.wrap_text(&summary, (9 * s) as u16, 304 * s);
                    if let Some(line) = wrapped.first() {
                        fonts.draw_text_outlined(
                            fb,
                            8 * s,
                            136 * s,
                            line,
                            (9 * s) as u16,
                            Color::PAPER_TEXT,
                            Color::BLACK,
                        );
                    }
                }
            }
        }
    }
}
