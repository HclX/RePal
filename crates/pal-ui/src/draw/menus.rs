//! Root menu, role picker, item/system/remake submenus, Status (FBP000), and Equip (FBP001).

use super::overlays::draw_agent_token_bar;
use super::*;
use pal_render::world::blit_fbp_fullscreen;

/// Authentic 1995 DOS Root Menu:
/// Top-left Cash single-line scroll box `(0,0)` + Left 9-slice Style 1 command list `(3,37)` (`状态/法术/物品/系统`).
/// No bulky right-side party cards blocking the HD world map!
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_root_menu(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    s: i32,
    hd: bool,
    interactive: bool,
) {
    if ui.replay_mode {
        // Exclusive Replay Mode Root Menu: top-left Replay badge + 4-item scroll box
        draw_pal_single_line_box(fb, cache, 0, 0, 5, s, hd);
        fonts.draw_text_centered(
            fb,
            48 * s,
            11 * s,
            tr(ui, "錄像回放", "录像回放", "Replay"),
            (10 * s) as u16,
            Color::GOLD_HI,
            Some(Color::BLACK),
        );
        let bx = 3;
        let by = 37;
        let n_cols = if ui.lang.is_en() { 4 } else { 3 };
        let (bw, _) = draw_pal_box(fb, cache, bx, by, 3, n_cols, 0, s, hd);
        let replay_labels = [
            tr(ui, "選擇章節", "选择章节", "Chapters"),
            tr(ui, "從此接管", "从此接管", "Take Over"),
            tr(ui, "系統", "系统", "System"),
            tr(ui, "重製", "重制", "Remake"),
        ];
        for (i, label) in replay_labels.iter().enumerate() {
            let ry = by + 13 + (i as i32) * 18;
            let sel = ui.root_cursor == i;
            let color = if sel {
                if interactive { Color::GOLD_HI } else { CONFIRMED_GREEN }
            } else {
                Color::PAPER_TEXT
            };
            fonts.draw_text_centered(
                fb,
                (bx + bw / 2 - 4) * s,
                ry * s,
                label,
                (11 * s) as u16,
                color,
                Some(Color::BLACK),
            );
            if interactive {
                ui.hit_rects.push(HitRect {
                    x: bx + 8,
                    y: ry - 2,
                    w: bw - 18,
                    h: 17,
                    tag: HitTag::RootMenuItem(i),
                });
            }
        }
        return;
    }

    // Top-left Cash single-line scroll box (`PAL_ShowCash`)
    let classic_wor16 = s == 1 && fonts.has_wor16_bitmap();
    let cash_len = if !ui.classic_strict && state.cash >= 1_000_000 { 7 } else { 5 };
    draw_pal_single_line_box(fb, cache, 0, 0, cash_len, s, hd);
    let (cash_tx, cash_ty, cash_px, cash_color, cash_outline, cash_nx, cash_ny) = if classic_wor16 {
        (10, 10, 16u16, Color::BLACK, Color::rgba(0, 0, 0, 0), 49, 14)
    } else {
        (10, 11, (10 * s) as u16, Color::PAPER_TEXT, Color::BLACK, 46, 13)
    };
    fonts.draw_text_outlined(
        fb,
        cash_tx * s,
        cash_ty * s,
        tr(ui, "金錢", "金钱", "Wen"),
        cash_px,
        cash_color,
        cash_outline,
    );
    let digits = if !ui.classic_strict && state.cash >= 1_000_000 { 8 } else { 6 };
    if ui.classic_strict && state.cash >= 1_000_000 {
        // Authentic SDLPAL `PAL_DrawNumber(dwCash, 6, ...)` truncates to 6 digits WITH leading zeros (`ui.c:696-699`).
        let cash_text = format!("{:06}", state.cash % 1_000_000);
        super::draw_pal_number_str(fb, cache, &cash_text, digits, cash_nx, cash_ny, NumColor::Yellow, true, s, hd);
    } else {
        draw_pal_number(fb, cache, state.cash, digits, cash_nx, cash_ny, NumColor::Yellow, true, s, hd);
    }

    // Left 9-slice Style 0 scroll box at `(3, 37)` (`PAL_InGameMenu`)
    let bx = 3;
    let by = 37;
    let n_cols = if ui.lang.is_en() { 2 } else { 1 };
    let box_rows = if ui.classic_strict { 3 } else { 4 };
    let (bw, _) = draw_pal_box(fb, cache, bx, by, box_rows, n_cols, 0, s, hd);

    let root_labels = [
        tr(ui, "狀態", "状态", "Status"),
        tr(ui, "仙術", "仙术", "Magic"),
        tr(ui, "物品", "物品", "Items"),
        tr(ui, "系統", "系统", "System"),
        tr(ui, "重製", "重制", "Remake"),
    ];
    let n_items = if ui.classic_strict { 4 } else { 5 };
    for (i, label) in root_labels.iter().take(n_items).enumerate() {
        let ry = by + 13 + (i as i32) * 18;
        let sel = ui.root_cursor == i;
        let color = if sel {
            if !interactive && classic_wor16 {
                fb.classic_palette
                    .as_ref()
                    .map(|p| {
                        let c = p.colors[0x2C];
                        Color::rgba((c >> 16) as u8, (c >> 8) as u8, c as u8, 255)
                    })
                    .unwrap_or(Color::rgba(252, 200, 112, 255))
            } else if ui.classic_strict {
                ui.classic_selected_color()
            } else if interactive {
                Color::GOLD_HI
            } else {
                CONFIRMED_GREEN
            }
        } else if classic_wor16 {
            Color([196, 184, 172, 255])
        } else {
            Color::PAPER_TEXT
        };
        if classic_wor16 && !ui.lang.is_en() {
            // SDLPAL `uigame.c:974`: PAL_XY(16, 50 + i * 18) with 16x15 WOR16.FON.
            fonts.draw_text_outlined(fb, 16, 50 + (i as i32) * 18, label, 16, color, Color::BLACK);
        } else {
            fonts.draw_text_centered(
                fb,
                (bx + bw / 2 - 4) * s,
                ry * s,
                label,
                (11 * s) as u16,
                color,
                Some(Color::BLACK),
            );
        }
        if interactive {
            ui.hit_rects.push(HitRect {
                x: bx + 8,
                y: ry - 2,
                w: bw - 18,
                h: 17,
                tag: HitTag::RootMenuItem(i),
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_field_target_boxes(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    target_idx: usize,
    s: i32,
    hd: bool,
) {
    let n = state.party.len().clamp(1, 3);
    let sel = target_idx.min(n - 1);
    for (idx, pm) in state.party.iter().take(3).enumerate() {
        let role = &state.roles[(pm.role_id as usize).min(5)];
        let bx = 45 + (idx as i32) * 78;
        let poisoned = role.poisons.iter().any(|pid| {
            ui.catalog
                .poison_levels
                .get(pid)
                .copied()
                .unwrap_or_else(|| if matches!(pid, 561..=564) { 99 } else { 1 })
                <= 3
        });
        draw_player_info_box(
            fb,
            cache,
            fonts,
            bx,
            165,
            role.role_id,
            role.avatar_rgm,
            role.hp,
            role.max_hp,
            role.mp,
            role.max_mp,
            100,
            sel == idx,
            poisoned,
            &[],
            s,
            hd,
        );
        ui.hit_rects.push(HitRect {
            x: bx,
            y: 165,
            w: 75,
            h: 35,
            tag: HitTag::RoleSelectItem(idx),
        });
    }
    blit_atlas_frame(
        fb,
        cache,
        "ui",
        "spriteui",
        SPR_CURSOR_UP,
        (75 + 78 * (sel as i32)) * s,
        158 * s,
        s,
        hd,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_role_select(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    s: i32,
    hd: bool,
) {
    // Authentic SDLPAL: show compact PLAYERINFOBOX cards along the bottom while choosing a party member
    for (idx, pm) in state.party.iter().take(3).enumerate() {
        let role = &state.roles[(pm.role_id as usize).min(5)];
        let poisoned = role.poisons.iter().any(|pid| {
            ui.catalog
                .poison_levels
                .get(pid)
                .copied()
                .unwrap_or_else(|| if matches!(pid, 561..=564) { 99 } else { 1 })
                <= 3
        });
        draw_player_info_box(
            fb,
            cache,
            fonts,
            45 + (idx as i32) * 78,
            165,
            role.role_id,
            role.avatar_rgm,
            role.hp,
            role.max_hp,
            role.mp,
            role.max_mp,
            100,
            ui.role_cursor == idx,
            poisoned,
            &[],
            s,
            hd,
        );
    }

    let classic_wor16 = !hd && fonts.has_wor16_bitmap();
    let (bx, by) = if classic_wor16 { (35, 62) } else { (38, 58) };
    let n = state.party.len().max(1) as i32;
    let n_cols = if ui.lang.is_en() { 4 } else { 2 };
    let (bw, _) = draw_pal_box(fb, cache, bx, by, (n - 1).max(1), n_cols, 0, s, hd);

    for (i, pm) in state.party.iter().enumerate() {
        let ry = by + 13 + (i as i32) * 18;
        let sel = ui.role_cursor == i;
        let name = ui.catalog.role_name(pm.role_id);
        let (tx, px, color) = if classic_wor16 {
            let role = &state.roles[(pm.role_id as usize).min(5)];
            let c = if role.hp == 0 {
                Color([164, 40, 32, 255])
            } else if sel {
                ui.classic_selected_color()
            } else {
                Color([196, 184, 172, 255])
            };
            (48, 16u16, c)
        } else {
            (
                bx + 15,
                (11 * s) as u16,
                if sel { Color::GOLD_HI } else { Color::PAPER_TEXT },
            )
        };
        fonts.draw_text_outlined(
            fb,
            tx * s,
            ry * s,
            name,
            px,
            color,
            Color::BLACK,
        );
        ui.hit_rects.push(HitRect {
            x: bx + 8,
            y: ry - 2,
            w: bw - 18,
            h: 17,
            tag: HitTag::RoleSelectItem(i),
        });
    }
}

pub(super) fn draw_item_submenu(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    s: i32,
    hd: bool,
) {
    let classic_wor16 = s == 1 && fonts.has_wor16_bitmap() && !ui.lang.is_en() && !ui.replay_mode;
    let bx = if classic_wor16 { 30 } else { 40 };
    let by = 60;
    let n_cols = if ui.lang.is_en() { 2 } else { 1 };
    let (bw, _) = draw_pal_box(fb, cache, bx, by, 1, n_cols, 0, s, hd);

    let item_sub_labels = [
        // Authentic SDLPAL `uigame.c:901-902`: Equip on top, Use below.
        tr(ui, "裝備", "装备", "Equip"),
        tr(ui, "使用", "使用", "Use"),
    ];
    for (i, label) in item_sub_labels.iter().enumerate() {
        let ry = by + 13 + (i as i32) * 18;
        let sel = ui.item_sub_cursor == i;
        if classic_wor16 {
            let color = if sel {
                ui.classic_selected_color()
            } else {
                Color([196, 184, 172, 255])
            };
            fonts.draw_text_outlined(
                fb,
                (bx + 13) * s,
                ry * s,
                label,
                16,
                color,
                Color::BLACK,
            );
        } else {
            fonts.draw_text_centered(
                fb,
                (bx + bw / 2 - 4) * s,
                ry * s,
                label,
                (11 * s) as u16,
                if sel { Color::GOLD_HI } else { Color::PAPER_TEXT },
                Some(Color::BLACK),
            );
        }
        ui.hit_rects.push(HitRect {
            x: bx + 8,
            y: ry - 2,
            w: bw - 18,
            h: 17,
            tag: HitTag::ItemSubmenuItem(i),
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_system_submenu(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    s: i32,
    hd: bool,
    interactive: bool,
) {
    let bx = if ui.replay_mode {
        62
    } else if ui.lang.is_en() {
        34
    } else {
        40
    };
    let by = 60;
    let classic_wor16 = s == 1 && fonts.has_wor16_bitmap() && !ui.lang.is_en() && !ui.replay_mode;
    let n_cols = if ui.lang.is_en() { 4 } else { 3 };
    let mut items = Vec::with_capacity(5);
    if !ui.replay_mode {
        items.push(tr(ui, "儲存進度", "储存进度", "Save Game").to_string());
    }
    items.push(tr(ui, "讀取進度", "读取进度", "Load Game").to_string());
    if classic_wor16 {
        items.push(tr(ui, "音樂", "音乐", "Music").to_string());
        items.push(tr(ui, "音效", "音效", "SFX").to_string());
    } else {
        items.push(format!(
            "{}: {}",
            tr(ui, "音樂", "音乐", "Music"),
            if ui.music_on { tr(ui, "開", "开", "On") } else { tr(ui, "關", "关", "Off") }
        ));
        items.push(format!(
            "{}: {}",
            tr(ui, "音效", "音效", "SFX"),
            if ui.sfx_on { tr(ui, "開", "开", "On") } else { tr(ui, "關", "关", "Off") }
        ));
    }
    items.push(tr(ui, "結束遊戲", "结束游戏", "Title Screen").to_string());

    let n_rows = (items.len() as i32 - 1).max(1);
    let (bw, _) = draw_pal_box(fb, cache, bx, by, n_rows, n_cols, 0, s, hd);

    for (i, label) in items.iter().enumerate() {
        let ry = by + if classic_wor16 { 12 } else { 13 } + (i as i32) * 18;
        let sel = ui.sys_sub_cursor == i;
        let color = if sel {
            if interactive {
                if classic_wor16 { ui.classic_selected_color() } else { Color::GOLD_HI }
            } else if classic_wor16 {
                fb.classic_palette
                    .as_ref()
                    .map(|p| {
                        let c = p.colors[0x2C];
                        Color::rgba((c >> 16) as u8, (c >> 8) as u8, c as u8, 255)
                    })
                    .unwrap_or(Color::rgba(252, 200, 112, 255))
            } else {
                CONFIRMED_GREEN
            }
        } else if classic_wor16 {
            Color([196, 184, 172, 255])
        } else {
            Color::PAPER_TEXT
        };
        let font_px = if classic_wor16 { 16 } else { (10 * s) as u16 };
        let rx = if classic_wor16 { bx + 13 } else { bx + 14 };
        fonts.draw_text_outlined(
            fb,
            rx * s,
            ry * s,
            label,
            font_px,
            color,
            Color::BLACK,
        );
        if interactive {
            ui.hit_rects.push(HitRect {
                x: bx + 8,
                y: ry - 2,
                w: bw - 18,
                h: 17,
                tag: HitTag::SystemSubmenuItem(i),
            });
        }
    }
}

pub(super) fn draw_remake_submenu(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    s: i32,
    hd: bool,
) {
    // Position clear of top-left Cash box (x=0..96, y=0..30) and RootMenu (x=3..64) (#168).
    let bx = if ui.replay_mode { 68 } else { 98 };
    let by = if ui.replay_mode { 48 } else { 10 };
    let n_cols = if ui.lang.is_en() { 7 } else { 6 };

    let items: Vec<String> = if ui.replay_mode {
        vec![
            format!(
                "{}: {}",
                tr(ui, "畫質", "画质", "Mode"),
                if ui.hd_mode { "HD" } else { tr(ui, "復古", "复古", "Retro") }
            ),
            format!(
                "{}: {}",
                tr(ui, "文字", "文字", "Lang"),
                match ui.lang {
                    pal_core::Language::ZhHant => "繁體",
                    pal_core::Language::ZhHans => "简体",
                    pal_core::Language::En => "English",
                }
            ),
            tr(ui, "開啟錄像 [F8]", "打开录像 [F8]", "Open Replay [F8]").to_string(),
            tr(ui, "畫面截圖 [F10]", "画面截图 [F10]", "Screenshot [F10]").to_string(),
            format!(
                "{}: {}",
                tr(ui, "全螢幕", "全屏", "Fullscreen"),
                if ui.fullscreen { tr(ui, "開", "开", "On") } else { tr(ui, "關", "关", "Off") }
            ),
        ]
    } else {
        vec![
            tr(ui, "匯出存檔", "导出存档", "Export Save").to_string(),
            tr(ui, "匯入存檔", "导入存档", "Import Save").to_string(),
            format!(
                "{}: {}",
                tr(ui, "畫質", "画质", "Mode"),
                if ui.hd_mode { "HD" } else { tr(ui, "復古", "复古", "Retro") }
            ),
            format!(
                "{}: {}",
                tr(ui, "文字", "文字", "Lang"),
                match ui.lang {
                    pal_core::Language::ZhHant => "繁體",
                    pal_core::Language::ZhHans => "简体",
                    pal_core::Language::En => "English",
                }
            ),
            tr(ui, "錯誤報告 [F9]", "错误报告 [F9]", "Bug Report [F9]").to_string(),
            tr(ui, "畫面截圖 [F10]", "画面截图 [F10]", "Screenshot [F10]").to_string(),
            format!(
                "{}: {}",
                tr(ui, "全螢幕", "全屏", "Fullscreen"),
                if ui.fullscreen { tr(ui, "開", "开", "On") } else { tr(ui, "關", "关", "Off") }
            ),
            format!(
                "{}: {}",
                tr(ui, "AI 旁觀", "AI 旁观", "Agent"),
                match ui.agent_mode {
                    1 => tr(ui, "本機", "本机", "Local"),
                    2 => tr(ui, "區網", "局域网", "LAN"),
                    _ => tr(ui, "關", "关", "Off"),
                }
            ),
            tr(ui, "重新開始錄製", "重新开始录制", "New Recording").to_string(),
            tr(ui, "匯出錄像", "导出录像", "Export Replay").to_string(),
        ]
    };
    let mut items = items;
    if !ui.replay_mode {
        if let Some(dl) = ui.download_all_label() {
            items.push(dl);
        }
    }

    let (n_rows, row_pitch, font_sz) = if ui.replay_mode {
        ((items.len() as i32 - 1).max(1), 17, (10 * s) as u16)
    } else if items.len() > 10 {
        // 11th host item ("download all assets", #18): tighten the pitch to stay within y=10..190.
        (8, 15, (9 * s) as u16)
    } else {
        // Fit all 10 gameplay remake options cleanly within y=10..190 without bottom clipping (#168).
        (8, 16, (9 * s) as u16)
    };
    let (bw, _) = draw_pal_box(fb, cache, bx, by, n_rows, n_cols, 0, s, hd);

    for (i, label) in items.iter().enumerate() {
        let ry = by + 11 + (i as i32) * row_pitch;
        let sel = ui.remake_sub_cursor == i;
        fonts.draw_text_outlined(
            fb,
            (bx + 14) * s,
            ry * s,
            label,
            font_sz,
            if sel { Color::GOLD_HI } else { Color::PAPER_TEXT },
            Color::BLACK,
        );
        ui.hit_rects.push(HitRect {
            x: bx + 8,
            y: ry - 2,
            w: bw - 18,
            h: row_pitch,
            tag: HitTag::RemakeSubmenuItem(i),
        });
    }
    draw_agent_token_bar(fb, fonts, ui, s);
}

/// Authentic 1995 DOS PAL `狀態` screen backed by `FBP_000`.
pub(super) fn draw_status_fbp000(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    s: i32,
    hd: bool,
) {
    let has_fbp = blit_fbp_fullscreen(fb, cache, 0, hd);
    if !has_fbp {
        fb.fill_rect(0, 0, fb.width as i32, fb.height as i32, Color::rgba(28, 22, 16, 245));
    }

    let role_id = state
        .party
        .get(ui.active_role_idx)
        .map(|p| p.role_id as usize)
        .unwrap_or(0)
        .min(5);
    let role = &state.roles[role_id];
    let name = ui.catalog.role_name(role.role_id).to_string();
    let classic_wor16 = s == 1 && fonts.has_wor16_bitmap();

    if classic_wor16 {
        // Exact SDLPAL `PAL_PlayerStatus` layout (`palcfg.c:336-372`, `uigame.c:1120-1240`).
        let text_col = Color([196, 184, 172, 255]);
        let eq_col = Color([228, 220, 192, 255]);
        let name_col = Color([252, 200, 112, 255]);

        // 1. Portrait & equipment icons blitted 1:1 (no fit scaling).
        blit_atlas_frame(fb, cache, "ui", "rgm", role.avatar_rgm as usize, 110, 30, 1, false);
        const EQ_BOXES: [(i32, i32); 6] = [
            (189, -1),
            (247, 39),
            (251, 101),
            (201, 133),
            (141, 141),
            (81, 125),
        ];
        const EQ_NAMES: [(i32, i32); 6] = [
            (195, 38),
            (253, 78),
            (257, 140),
            (207, 172),
            (147, 180),
            (87, 164),
        ];
        for slot in 0..6 {
            let item_id = role.equipment[slot];
            if item_id == 0 {
                continue;
            }
            let (bx, by) = EQ_BOXES[slot];
            blit_atlas_frame(fb, cache, "ui", "ball", ui.catalog.item_icon(item_id), bx + 1, by + 1, 1, false);
            let item_name = ui.catalog.item_name(item_id);
            let (nx, ny) = EQ_NAMES[slot];
            let nw = (item_name.chars().count() as i32) * 16;
            let draw_x = if nx + nw > 320 { 320 - nw } else { nx };
            fonts.draw_text_outlined(fb, draw_x, ny, &item_name, 16, eq_col, Color::BLACK);
        }

        // 2. Role name & stat labels.
        fonts.draw_text_outlined(fb, 110, 8, &name, 16, name_col, Color::BLACK);
        fonts.draw_text_outlined(fb, 6, 6, tr(ui, "經驗值", "经验值", "EXP"), 16, text_col, Color::BLACK);
        fonts.draw_text_outlined(fb, 6, 32, tr(ui, "修行", "修行", "LV"), 16, text_col, Color::BLACK);
        fonts.draw_text_outlined(fb, 6, 54, tr(ui, "體力", "体力", "HP"), 16, text_col, Color::BLACK);
        fonts.draw_text_outlined(fb, 6, 76, tr(ui, "真氣", "真气", "MP"), 16, text_col, Color::BLACK);
        let status_labels = [
            tr(ui, "武術", "武术", "ATK"),
            tr(ui, "靈力", "灵力", "MAG"),
            tr(ui, "防禦", "防御", "DEF"),
            tr(ui, "身法", "身法", "AGI"),
            tr(ui, "吉運", "吉运", "LUK"),
        ];
        let status_label_y = [98, 118, 138, 158, 178];
        for (i, label) in status_labels.iter().enumerate() {
            fonts.draw_text_outlined(fb, 6, status_label_y[i], label, 16, text_col, Color::BLACK);
        }

        // 3. Bitmap numbers & slashes.
        draw_pal_number(fb, cache, role.exp as u32, 5, 58, 6, NumColor::Yellow, true, 1, false);
        let next_exp = ui
            .catalog
            .levelup_exp
            .get(role.level.max(0) as usize)
            .copied()
            .unwrap_or(0)
            .max(0) as u32;
        draw_pal_number(fb, cache, next_exp, 5, 58, 15, NumColor::Cyan, true, 1, false);
        draw_pal_number(fb, cache, role.level as u32, 2, 54, 35, NumColor::Yellow, true, 1, false);
        blit_atlas_frame(fb, cache, "ui", "spriteui", SPR_SLASH, 65, 58, 1, false);
        draw_pal_number(fb, cache, role.hp as u32, 4, 42, 56, NumColor::Yellow, true, 1, false);
        draw_pal_number(fb, cache, role.max_hp as u32, 4, 63, 61, NumColor::Blue, true, 1, false);
        blit_atlas_frame(fb, cache, "ui", "spriteui", SPR_SLASH, 65, 80, 1, false);
        draw_pal_number(fb, cache, role.mp as u32, 4, 42, 78, NumColor::Yellow, true, 1, false);
        draw_pal_number(fb, cache, role.max_mp as u32, 4, 63, 83, NumColor::Blue, true, 1, false);
        let status_val_y = [102, 122, 142, 162, 182];
        for i in 0..5 {
            draw_pal_number(fb, cache, role.stats[i] as u32, 4, 42, status_val_y[i], NumColor::Yellow, true, 1, false);
        }
        return;
    }

    fonts.draw_text_centered(
        fb,
        136 * s,
        10 * s,
        &format!("{}  Lv.{}", name, role.level),
        (11 * s) as u16,
        Color::GOLD_HI,
        Some(Color::BLACK),
    );

    blit_atlas_frame_fit(
        fb,
        cache,
        "ui",
        "rgm",
        role.avatar_rgm as usize,
        106 * s,
        34 * s,
        64 * s,
        64 * s,
        hd,
    );

    // Authentic SDLPAL stat ordering: EXP, LV, HP, MP, ATK, MAG, DEF, AGI, LUK
    let stats_rows = [
        (tr(ui, "經驗", "经验", "EXP"), format!("{}", role.exp)),
        (tr(ui, "修行", "修行", "LV"), format!("{}", role.level)),
        (tr(ui, "體力", "体力", "HP"), format!("{}/{}", role.hp, role.max_hp)),
        (tr(ui, "真氣", "真气", "MP"), format!("{}/{}", role.mp, role.max_mp)),
        (tr(ui, "武術", "武术", "ATK"), format!("{}", role.stats[0])),
        (tr(ui, "靈力", "灵力", "MAG"), format!("{}", role.stats[1])),
        (tr(ui, "防禦", "防御", "DEF"), format!("{}", role.stats[2])),
        (tr(ui, "身法", "身法", "AGI"), format!("{}", role.stats[3])),
        (tr(ui, "吉運", "吉运", "LUK"), format!("{}", role.stats[4])),
    ];
    for (i, (label, val)) in stats_rows.iter().enumerate() {
        let y = 16 + (i as i32) * 19;
        fonts.draw_text_outlined(fb, 8 * s, y * s, label, (9 * s) as u16, Color::GOLD_HI, Color::BLACK);
        fonts.draw_text_outlined(fb, 38 * s, y * s, val, (9 * s) as u16, Color::PAPER_TEXT, Color::BLACK);
    }

    const FBP000_SLOTS: [(i32, i32); 6] = [
        (190, 2),
        (248, 40),
        (252, 102),
        (202, 134),
        (142, 142),
        (82, 126),
    ];
    for (slot, &(sx, sy)) in FBP000_SLOTS.iter().enumerate() {
        if !has_fbp {
            fb.draw_bevel_box(sx * s, sy * s, 48 * s, 47 * s, (s.max(1) + 1) / 2);
        }
        let item_id = role.equipment[slot];
        if item_id > 0 {
            blit_atlas_frame_fit(
                fb,
                cache,
                "ui",
                "ball",
                ui.catalog.item_icon(item_id),
                (sx + 6) * s,
                (sy + 4) * s,
                36 * s,
                28 * s,
                hd,
            );
            let item_name = ui.catalog.item_name(item_id);
            let name_px = if ui.lang.is_en() && item_name.chars().count() > 8 {
                (6 * s) as u16
            } else {
                (7 * s) as u16
            };
            fonts.draw_text_centered(
                fb,
                (sx + 24) * s,
                (sy + 35) * s,
                &item_name,
                name_px,
                Color::PAPER_TEXT,
                Some(Color::BLACK),
            );
        } else {
            let slot_lbls = [
                tr(ui, "頭戴", "头戴", "Head"),
                tr(ui, "披掛", "披挂", "Cloak"),
                tr(ui, "身穿", "身穿", "Armor"),
                tr(ui, "手持", "手持", "Weapon"),
                tr(ui, "腳穿", "脚穿", "Boots"),
                tr(ui, "配帶", "佩带", "Charm"),
            ];
            fonts.draw_text_centered(
                fb,
                (sx + 24) * s,
                (sy + 19) * s,
                slot_lbls[slot],
                (8 * s) as u16,
                Color::MUTED_TEXT,
                Some(Color::BLACK),
            );
        }
    }
}

/// Authentic 1995 DOS PAL `物品 -> 裝備` screen backed by `FBP_001`.
pub(super) fn draw_equip_fbp001(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    s: i32,
    hd: bool,
) {
    let has_fbp = blit_fbp_fullscreen(fb, cache, 1, hd);
    if !has_fbp {
        fb.fill_rect(0, 0, fb.width as i32, fb.height as i32, Color::rgba(28, 22, 16, 245));
    }

    let role_id = state
        .party
        .get(ui.active_role_idx)
        .map(|p| p.role_id as usize)
        .unwrap_or(0)
        .min(5);
    let role = &state.roles[role_id];
    let name = ui.catalog.role_name(role.role_id).to_string();

    let sel_item_id = role.equipment[ui.equip_slot_cursor.min(5)];
    if sel_item_id > 0 {
        blit_atlas_frame_fit(
            fb,
            cache,
            "ui",
            "ball",
            ui.catalog.item_icon(sel_item_id),
            18 * s,
            14 * s,
            46 * s,
            46 * s,
            hd,
        );
    }
    fonts.draw_text_centered(
        fb,
        40 * s,
        74 * s,
        &name,
        (11 * s) as u16,
        Color::GOLD_HI,
        Some(Color::BLACK),
    );

    // FBP_001 already contains authentic baked brush-calligraphy labels in Classic CJK mode.
    // Keep dynamic gold labels for HD & English so localized/1x FBP_001 never looks black (#169).
    let classic_wor16 = !hd && fonts.has_wor16_bitmap();
    let draw_dynamic_labels = !(classic_wor16 && !ui.lang.is_en());
    let equip_labels = [
        tr(ui, "頭戴", "头戴", "Head"),
        tr(ui, "披掛", "披挂", "Cloak"),
        tr(ui, "身穿", "身穿", "Armor"),
        tr(ui, "手持", "手持", "Weapon"),
        tr(ui, "腳穿", "脚穿", "Boots"),
        tr(ui, "配帶", "佩带", "Charm"),
    ];
    let is_en = ui.lang.is_en();
    let lbl_x = if is_en { 82 } else { 88 };
    let lbl_px = if is_en { (9 * s) as u16 } else { (11 * s) as u16 };
    let val_x = if is_en { 134 } else { 132 };
    let val_px = if is_en { (9 * s) as u16 } else { (10 * s) as u16 };
    let sel_w = if is_en { 86 } else { 64 };
    for slot in 0..6 {
        let ry = 12 + (slot as i32) * 22;
        let sel = ui.equip_slot_cursor == slot;
        if sel {
            fb.fill_rect(128 * s, (ry - 1) * s, sel_w * s, 18 * s, Color::SEL_BG);
        }
        if draw_dynamic_labels {
            fonts.draw_text_outlined(
                fb,
                lbl_x * s,
                (ry + 2) * s,
                equip_labels[slot],
                lbl_px,
                Color::GOLD_HI,
                Color::BLACK,
            );
        }
        let item_name = if role.equipment[slot] == 0 {
            tr(ui, "無", "无", "None").to_string()
        } else {
            ui.catalog.item_name(role.equipment[slot])
        };
        fonts.draw_text_outlined(
            fb,
            val_x * s,
            (ry + 2) * s,
            &item_name,
            val_px,
            if sel { Color::GOLD_HI } else { Color::PAPER_TEXT },
            Color::BLACK,
        );
        ui.hit_rects.push(HitRect {
            x: 84,
            y: ry - 1,
            w: 130,
            h: 18,
            tag: HitTag::EquipSlot(slot),
        });
    }

    let right_stats = [
        (tr(ui, "武術", "武术", "ATK"), role.stats[0]),
        (tr(ui, "靈力", "灵力", "MAG"), role.stats[1]),
        (tr(ui, "防禦", "防御", "DEF"), role.stats[2]),
        (tr(ui, "身法", "身法", "AGI"), role.stats[3]),
        (tr(ui, "吉運", "吉运", "LUK"), role.stats[4]),
    ];
    for (i, (label, val)) in right_stats.iter().enumerate() {
        let y = 14 + (i as i32) * 23;
        if draw_dynamic_labels {
            fonts.draw_text_outlined(fb, 224 * s, y * s, label, (11 * s) as u16, Color::GOLD_HI, Color::BLACK);
        }
        fonts.draw_text_outlined(
            fb,
            268 * s,
            y * s,
            &val.to_string(),
            (11 * s) as u16,
            Color::PAPER_TEXT,
            Color::BLACK,
        );
    }
}

/// Authentic SDLPAL `PAL_EquipItemMenu` (`uigame.c:1794-1963`, `palcfg.c:311-334`) backed by `FBP_001`.
/// Shown when picking an equippable item from `ItemGrid` in equip mode (`W` or `物品 -> 裝備`).
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_equip_item_target(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    item_id: u16,
    target_idx: usize,
    s: i32,
    hd: bool,
) {
    let has_fbp = blit_fbp_fullscreen(fb, cache, 1, hd);
    if !has_fbp {
        fb.fill_rect(0, 0, fb.width as i32, fb.height as i32, Color::rgba(28, 22, 16, 245));
    }

    let classic_wor16 = !hd && fonts.has_wor16_bitmap();
    let draw_dynamic_labels = !(classic_wor16 && !ui.lang.is_en());
    let n_party = state.party.len().max(1);
    let cur = target_idx.min(n_party - 1);
    let cur_role_id = state
        .party
        .get(cur)
        .map(|p| p.role_id as usize)
        .unwrap_or(0)
        .min(5);
    let role = &state.roles[cur_role_id];

    // Item picture in the top-left image box (`EquipImageBox = (8, 8)`, blit at +8,+8).
    if item_id > 0 {
        blit_atlas_frame_fit(
            fb,
            cache,
            "ui",
            "ball",
            ui.catalog.item_icon(item_id),
            16 * s,
            16 * s,
            48 * s,
            48 * s,
            hd,
        );
    }

    // Current equipment of the highlighted party member (`EquipNames` at `(130, 11 + 22*i)`).
    let equip_labels = [
        tr(ui, "頭戴", "头戴", "Head"),
        tr(ui, "披掛", "披挂", "Cloak"),
        tr(ui, "身穿", "身穿", "Armor"),
        tr(ui, "手持", "手持", "Weapon"),
        tr(ui, "腳穿", "脚穿", "Boots"),
        tr(ui, "配帶", "佩带", "Charm"),
    ];
    let is_en = ui.lang.is_en();
    let lbl_x = if is_en { 82 } else { 92 };
    let lbl_px = if is_en { (9 * s) as u16 } else { (11 * s) as u16 };
    let val_x = if is_en { 134 } else { 130 };
    let val_px = if classic_wor16 {
        (16 * s) as u16
    } else if is_en {
        (9 * s) as u16
    } else {
        (10 * s) as u16
    };
    let item_color_normal = if classic_wor16 {
        Color([196, 184, 172, 255])
    } else {
        Color::PAPER_TEXT
    };
    for slot in 0..6 {
        let ry = 11 + (slot as i32) * 22;
        if draw_dynamic_labels {
            fonts.draw_text_outlined(
                fb,
                lbl_x * s,
                ry * s,
                equip_labels[slot],
                lbl_px,
                Color::GOLD_HI,
                Color::BLACK,
            );
        }
        let eq_id = role.equipment[slot];
        if eq_id > 0 {
            let eq_name = ui.catalog.item_name(eq_id);
            fonts.draw_text_outlined(fb, val_x * s, ry * s, &eq_name, val_px, item_color_normal, Color::BLACK);
        } else if !classic_wor16 {
            fonts.draw_text_outlined(
                fb,
                val_x * s,
                ry * s,
                tr(ui, "無", "无", "None"),
                val_px,
                item_color_normal,
                Color::BLACK,
            );
        }
    }

    // Stats of the highlighted party member (`EquipStatusValues` at `(260, 14 + 22*i)`).
    let right_stats = [
        (tr(ui, "武術", "武术", "ATK"), role.stats[0]),
        (tr(ui, "靈力", "灵力", "MAG"), role.stats[1]),
        (tr(ui, "防禦", "防御", "DEF"), role.stats[2]),
        (tr(ui, "身法", "身法", "AGI"), role.stats[3]),
        (tr(ui, "吉運", "吉运", "LUK"), role.stats[4]),
    ];
    for (i, (label, val)) in right_stats.iter().enumerate() {
        let ly = 10 + (i as i32) * 22;
        if draw_dynamic_labels {
            fonts.draw_text_outlined(fb, 226 * s, ly * s, label, (11 * s) as u16, Color::GOLD_HI, Color::BLACK);
        }
        draw_pal_number(
            fb,
            cache,
            (*val).max(0) as u32,
            4,
            260,
            14 + (i as i32) * 22,
            NumColor::Cyan,
            true,
            s,
            hd,
        );
    }

    // Party role list box (`EquipRoleListBox = (2, 95)`, rows = `max_party_idx`, cols = 2 for CJK
    // matching `PAL_WordMaxWidth(36, 4) - 1` at `uigame.c:1920`, wider for English names).
    let box_x = 2;
    let box_y = 95;
    let n_rows = (n_party as i32 - 1).max(0);
    let n_cols = if is_en { 4 } else { 2 };
    let (bw, _) = draw_pal_box(fb, cache, box_x, box_y, n_rows, n_cols, 0, s, hd);
    let mask = if item_id > 0 {
        ui.catalog.item_equip_mask.get(&item_id).copied().unwrap_or(0)
    } else {
        0
    };
    for (i, p) in state.party.iter().enumerate() {
        let rid = p.role_id as usize;
        let can_equip = item_id > 0 && (mask == 0 || (mask & (1 << rid)) != 0);
        let color = if i == cur {
            if can_equip {
                if classic_wor16 {
                    ui.classic_selected_color()
                } else {
                    Color::GOLD_HI
                }
            } else {
                Color([212, 108, 92, 255])
            }
        } else if can_equip {
            item_color_normal
        } else if classic_wor16 {
            Color([164, 40, 32, 255])
        } else {
            Color([140, 128, 118, 255])
        };
        let ry = box_y + 13 + (i as i32) * 18;
        let rname = ui.catalog.role_name(p.role_id).to_string();
        fonts.draw_text_outlined(
            fb,
            (box_x + 13) * s,
            ry * s,
            &rname,
            if classic_wor16 { (16 * s) as u16 } else { (11 * s) as u16 },
            color,
            Color::BLACK,
        );
        ui.hit_rects.push(HitRect {
            x: box_x + 6,
            y: ry - 2,
            w: (bw - 12).max(48),
            h: 18,
            tag: HitTag::RoleSelectItem(i),
        });
    }

    // Selected item name (`EquipItemName = (5, 70)`) and amount (`EquipItemAmount = (51, 57)`).
    if item_id > 0 {
        let iname = ui.catalog.item_name(item_id);
        let amt = state.inventory.get(&item_id).copied().unwrap_or(0);
        let name_color = if classic_wor16 {
            Color([244, 240, 148, 255])
        } else {
            Color::GOLD_HI
        };
        fonts.draw_text_outlined(
            fb,
            5 * s,
            70 * s,
            &iname,
            if classic_wor16 { (16 * s) as u16 } else { (10 * s) as u16 },
            name_color,
            Color::BLACK,
        );
        draw_pal_number(fb, cache, amt as u32, 2, 51, 57, NumColor::Cyan, true, s, hd);
    }
}
