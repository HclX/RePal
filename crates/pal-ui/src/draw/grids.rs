//! Magic grid, item grid, save/load slots, replay chapter gallery, and shop/pawnshop UI.

use super::*;
use crate::state::{SaveSlotMode, SaveTab};

/// Wrap Classic WOR16 description text within `max_w` logical pixels (16px CJK / 8px ASCII).
fn wrap_classic_desc_lines(desc: &str, max_w: i32, break_on_period: bool) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let segments: Vec<&str> = if break_on_period {
        if let Some(pos) = desc.find('。') {
            let split = pos + '。'.len_utf8();
            let (first, rest) = desc.split_at(split);
            let rest = rest.trim();
            if rest.is_empty() { vec![first] } else { vec![first, rest] }
        } else {
            vec![desc]
        }
    } else {
        vec![desc]
    };
    for seg in segments {
        for raw in seg.split('\n') {
            let raw = raw.trim_end_matches('\r');
            if raw.is_empty() {
                continue;
            }
            let mut cur = String::new();
            let mut cur_w = 0i32;
            for ch in raw.chars() {
                let cw = if ch.is_ascii() { 8 } else { 16 };
                if cur_w + cw > max_w && !cur.is_empty() {
                    lines.push(cur);
                    cur = String::new();
                    cur_w = 0;
                }
                cur.push(ch);
                cur_w += cw;
            }
            if !cur.is_empty() {
                lines.push(cur);
            }
        }
    }
    lines
}

/// Authentic 1995 DOS 3-column Magic Grid using Style 1 crimson-gold ornate 9-slice box + bottom MP bar.
pub(super) fn draw_magic_grid(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    s: i32,
    hd: bool,
) {
    draw_magic_grid_ex(fb, cache, fonts, ui, state, s, hd, false, ui.active_role_idx);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_magic_grid_ex(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    s: i32,
    hd: bool,
    in_battle: bool,
    active_role_idx: usize,
) {
    let role_id = state
        .party
        .get(active_role_idx)
        .map(|p| p.role_id as usize)
        .unwrap_or(0)
        .min(5);
    let role = &state.roles[role_id];
    let role_name = ui.catalog.role_name(role.role_id).to_string();
    let classic_wor16 = s == 1 && fonts.has_wor16_bitmap();
    let magics = UiState::ordered_role_magics(state, role_id);
    let (cols, _rows, per_page) = UiState::magic_grid_layout(ui.lang.is_en());

    if classic_wor16 && !ui.lang.is_en() {
        // Authentic SDLPAL `PAL_MagicSelectionMenu` (`magicmenu.c:58,121-274,347-397`).
        draw_pal_box_with_shadow(fb, cache, 10, 42, 4, 16, 1, 0, 1, false);
        let page_start = (ui.grid_cursor / per_page) * per_page;
        for slot in 0..per_page {
            let idx = page_start + slot;
            let Some(&magic_id) = magics.get(idx) else {
                break;
            };
            let col = (slot % cols) as i32;
            let row = (slot / cols) as i32;
            let cx = 35 + col * 87;
            let cy = 54 + row * 18;
            let sel = idx == ui.grid_cursor;
            let mname = ui.catalog.magic_name(magic_id);
            let cost = ui.catalog.magic_cost(magic_id);
            let usable_here = if in_battle {
                true
            } else {
                ui.catalog
                    .magic_usable_outside
                    .get(&magic_id)
                    .copied()
                    .unwrap_or(true)
            };
            let enabled = cost <= role.mp && usable_here;
            let color = match (sel, enabled) {
                (true, true) => ui.classic_selected_color(),
                (true, false) => Color([212, 108, 92, 255]),
                (false, true) => Color([196, 184, 172, 255]),
                (false, false) => Color([164, 40, 32, 255]),
            };
            fonts.draw_text_outlined(fb, cx, cy, &mname, 16, color, Color::BLACK);
            if sel {
                blit_atlas_frame(fb, cache, "ui", "spriteui", SPR_CURSOR_DOWN, cx + 25, cy + 10, 1, false);
            }
            ui.hit_rects.push(HitRect {
                x: cx - 2,
                y: cy - 2,
                w: 85,
                h: 18,
                tag: HitTag::GridCell(idx),
            });
        }
        let selected_magic = magics.get(ui.grid_cursor).copied().unwrap_or(0);
        if selected_magic > 0 {
            if let Some(desc) = ui.catalog.magic_descs.get(&selected_magic) {
                for (li, line) in wrap_classic_desc_lines(desc, 192, false).iter().take(2).enumerate() {
                    fonts.draw_text_outlined(
                        fb,
                        102,
                        3 + (li as i32) * 16,
                        line,
                        16,
                        Color([240, 236, 92, 255]),
                        Color::BLACK,
                    );
                }
            }
        }
        let mp_cost = if selected_magic > 0 { ui.catalog.magic_cost(selected_magic) } else { 0 };
        draw_pal_single_line_box(fb, cache, 0, 0, 5, 1, false);
        blit_atlas_frame(fb, cache, "ui", "spriteui", SPR_SLASH, 45, 14, 1, false);
        draw_pal_number(fb, cache, mp_cost as u32, 4, 15, 14, NumColor::Yellow, true, 1, false);
        draw_pal_number(fb, cache, role.mp as u32, 4, 50, 14, NumColor::Cyan, true, 1, false);
        if !in_battle {
            draw_player_info_box(
                fb,
                cache,
                fonts,
                45,
                165,
                role.role_id,
                role.avatar_rgm,
                role.hp,
                role.max_hp,
                role.mp,
                role.max_mp,
                100,
                false,
                false,
                &[],
                1,
                false,
            );
        }
        return;
    }

    // Top ornate brocade box (`PAL_MagicSelectionMenu`): 3×5 for CJK (SDLPAL parity), 2×6 for English so long spell names never overlap
    draw_pal_box(fb, cache, 2, 0, 5, 17, 1, s, hd);
    let col_w = if ui.lang.is_en() { 146 } else { 99 };
    let font_px = if ui.lang.is_en() { (9 * s) as u16 } else { (10 * s) as u16 };
    let num_dx = if ui.lang.is_en() { 120 } else { 74 };
    let row_step = if ui.lang.is_en() { 17 } else { 19 };
    let page_start = (ui.grid_cursor / per_page) * per_page;
    for slot in 0..per_page {
        let idx = page_start + slot;
        let Some(&magic_id) = magics.get(idx) else {
            break;
        };
        let col = (slot % cols) as i32;
        let row = (slot / cols) as i32;
        let cx = 14 + col * col_w;
        let cy = 13 + row * row_step;
        let sel = idx == ui.grid_cursor;
        let mname = ui.catalog.magic_name(magic_id);
        let cost = ui.catalog.magic_cost(magic_id);
        let usable_here = if in_battle {
            true
        } else {
            ui.catalog
                .magic_usable_outside
                .get(&magic_id)
                .copied()
                .unwrap_or(true)
        };
        let enabled = cost <= role.mp && usable_here;
        let color = if sel {
            Color::GOLD_HI
        } else if enabled {
            Color::PAPER_TEXT
        } else {
            Color::MUTED_TEXT
        };
        fonts.draw_text_outlined(
            fb,
            cx * s,
            cy * s,
            &mname,
            font_px,
            color,
            Color::BLACK,
        );
        draw_pal_number(fb, cache, cost as u32, 3, cx + num_dx, cy + 3, NumColor::Cyan, true, s, hd);
        ui.hit_rects.push(HitRect {
            x: cx - 2,
            y: cy - 2,
            w: col_w - 4,
            h: row_step - 1,
            tag: HitTag::GridCell(idx),
        });
    }

    let total_magic_pages = magics.len().max(1).div_ceil(per_page);
    if total_magic_pages > 1 {
        let cur_page = (ui.grid_cursor / per_page) + 1;
        let pg_txt = format!("{cur_page}/{total_magic_pages}");
        fonts.draw_text_outlined(
            fb,
            286 * s,
            113 * s,
            &pg_txt,
            (8 * s) as u16,
            Color::GOLD_HI,
            Color::BLACK,
        );
    }

    // Selected spell borderless description + bottom single-line scroll box (field only; battle shows PLAYERINFOBOX)
    let selected_magic = magics.get(ui.grid_cursor).copied().unwrap_or(0);
    if selected_magic > 0 {
        if let Some(desc) = ui.catalog.magic_descs.get(&selected_magic) {
            let clean = desc.replace('\r', "").replace('\n', if ui.lang.is_en() { " " } else { "" });
            let wrapped = fonts.wrap_text(&clean, (9 * s) as u16, 296 * s);
            if let Some(line) = wrapped.first() {
                fonts.draw_text_outlined(
                    fb,
                    12 * s,
                    (if in_battle { 136 } else { 138 }) * s,
                    line,
                    (9 * s) as u16,
                    Color::PAPER_TEXT,
                    Color::BLACK,
                );
            }
        }
    }
    if in_battle {
        return;
    }
    let mp_cost = if selected_magic > 0 { ui.catalog.magic_cost(selected_magic) } else { 0 };
    draw_pal_single_line_box(fb, cache, 10, 160, 17, s, hd);
    fonts.draw_text_outlined(
        fb,
        22 * s,
        171 * s,
        &format!(
            "{} {}   {} {}/{}   {} {}",
            role_name,
            tr(ui, "仙術", "仙术", "Magic"),
            tr(ui, "真氣", "真气", "MP"),
            role.mp,
            role.max_mp,
            tr(ui, "耗氣", "耗气", "Cost"),
            mp_cost
        ),
        (10 * s) as u16,
        Color::GOLD_HI,
        Color::BLACK,
    );
}

/// Authentic 1995 DOS 3-column Item Grid (`PAL_ItemSelectMenu`):
/// Style 1 crimson-gold ornate 9-slice list at TOP `(2,0)`, `ITEMBOX` (frame 70) at bottom-left `(5,132)`,
/// and item description at bottom-right.
pub(super) fn draw_item_grid(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    s: i32,
    hd: bool,
) {
    draw_item_grid_ex(fb, cache, fonts, ui, state, s, hd, false);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_item_grid_ex(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    s: i32,
    hd: bool,
    in_battle: bool,
) {
    let classic_wor16 = s == 1 && fonts.has_wor16_bitmap();
    let items: Vec<(u16, u16)> = if !state.inventory_order.is_empty() {
        let mut out = Vec::with_capacity(state.inventory.len());
        for &id in &state.inventory_order {
            if let Some(&q) = state.inventory.get(&id) {
                if q > 0 {
                    out.push((id, q));
                }
            }
        }
        for (&id, &q) in &state.inventory {
            if q > 0 && !state.inventory_order.contains(&id) {
                out.push((id, q));
            }
        }
        out
    } else {
        state
            .inventory
            .iter()
            .filter(|(_, &q)| q > 0)
            .map(|(&id, &q)| (id, q))
            .collect()
    };

    // Top crimson-gold brocade box: 3 columns for CJK, 2 columns for English so long item names never clip.
    // SDLPAL `itemmenu.c:117` calls `PAL_CreateBoxWithShadow(..., 0)` (no outer shadow).
    let shadow_off = if classic_wor16 { 0 } else { 6 };
    draw_pal_box_with_shadow(fb, cache, 2, 0, 6, 17, 1, shadow_off, s, hd);
    if items.is_empty() {
        fonts.draw_text_centered(
            fb,
            160 * s,
            66 * s,
            tr(ui, "行囊空空如也", "行囊空空如也", "Inventory is empty"),
            (11 * s) as u16,
            Color::MUTED_TEXT,
            Some(Color::BLACK),
        );
    } else {
        let (cols, _rows, per_page) = UiState::item_grid_layout(ui.lang.is_en());
        let col_w = if ui.lang.is_en() { 146 } else if classic_wor16 { 100 } else { 99 };
        let font_px = if classic_wor16 && !ui.lang.is_en() {
            16u16
        } else if ui.lang.is_en() {
            (9 * s) as u16
        } else {
            (10 * s) as u16
        };
        let num_dx = if ui.lang.is_en() { 126 } else if classic_wor16 { 81 } else { 80 };
        let page_start = (ui.grid_cursor / per_page) * per_page;
        for slot in 0..per_page {
            let idx = page_start + slot;
            let Some(&(item_id, qty)) = items.get(idx) else {
                break;
            };
            let col = (slot % cols) as i32;
            let row = (slot / cols) as i32;
            let cx = if classic_wor16 { 15 + col * col_w } else { 14 + col * col_w };
            let cy = if classic_wor16 { 12 + row * 18 } else { 10 + row * 17 };
            let sel = idx == ui.grid_cursor;
            let name = ui.catalog.item_name(item_id);
            let usable = if in_battle {
                match ui.battle_item_filter {
                    crate::state::BattleItemFilter::UseOnly => {
                        ui.catalog.item_usable.get(&item_id).copied().unwrap_or(false)
                    }
                    crate::state::BattleItemFilter::ThrowOnly => {
                        ui.catalog.item_throwable.get(&item_id).copied().unwrap_or(false)
                    }
                    crate::state::BattleItemFilter::All => {
                        ui.catalog.item_usable.get(&item_id).copied().unwrap_or(false)
                            || ui.catalog.item_throwable.get(&item_id).copied().unwrap_or(false)
                    }
                }
            } else if ui.item_grid_equip_mode {
                ui.catalog.item_equip_slot.contains_key(&item_id)
            } else {
                ui.catalog.item_usable.get(&item_id).copied().unwrap_or(true)
            };
            let item_color = if sel {
                if classic_wor16 {
                    if usable { ui.classic_selected_color() } else { Color([212, 108, 92, 255]) }
                } else {
                    Color::GOLD_HI
                }
            } else if classic_wor16 {
                if usable { Color([196, 184, 172, 255]) } else { Color([164, 40, 32, 255]) }
            } else {
                Color::PAPER_TEXT
            };
            fonts.draw_text_outlined(
                fb,
                cx * s,
                cy * s,
                &name,
                font_px,
                item_color,
                Color::BLACK,
            );
            // SDLPAL `itemmenu.c:211`: only display amount when qty > 1.
            if qty > 1 {
                let ny = if classic_wor16 { cy + 5 } else { cy + 3 };
                draw_pal_number(fb, cache, qty as u32, 2, cx + num_dx, ny, NumColor::Cyan, true, s, hd);
            }
            if classic_wor16 && sel {
                blit_atlas_frame(fb, cache, "ui", "spriteui", SPR_CURSOR_DOWN, cx + 25, cy + 10, 1, false);
            }
            ui.hit_rects.push(HitRect {
                x: cx - 2,
                y: cy - 2,
                w: col_w - 4,
                h: 18,
                tag: HitTag::GridCell(idx),
            });
        }
        let total_item_pages = items.len().max(1).div_ceil(per_page);
        if total_item_pages > 1 && !classic_wor16 {
            let cur_page = (ui.grid_cursor / per_page) + 1;
            let pg_txt = format!("{cur_page}/{total_item_pages}");
            fonts.draw_text_outlined(
                fb,
                286 * s,
                130 * s,
                &pg_txt,
                (8 * s) as u16,
                Color::GOLD_HI,
                Color::BLACK,
            );
        }
    }

    // Authentic 1995 SDLPAL borderless bottom-left `SPRITENUM_ITEMBOX` (frame 70, 64x64) +
    // (+5, +5) shadow (`itemmenu.c:196-199`) + heavy-outlined description floating over live scene.
    let (ibx, iby) = if classic_wor16 { (0, 140) } else { (5, 134) };
    if classic_wor16 {
        blit_atlas_frame_shadow(
            fb,
            cache,
            "ui",
            "spriteui",
            SPR_ITEMBOX,
            ibx + 5,
            iby + 5,
            1,
            false,
            pal_render::framebuffer::SHADOW_SENTINEL_ALPHA,
        );
    }
    if blit_atlas_frame(fb, cache, "ui", "spriteui", SPR_ITEMBOX, ibx * s, iby * s, s, hd).is_none() {
        fb.draw_bevel_box(ibx * s, iby * s, 64 * s, 64 * s, s.max(1));
    }
    if let Some(&(item_id, qty)) = items.get(ui.grid_cursor) {
        if classic_wor16 {
            blit_atlas_frame(fb, cache, "ui", "ball", ui.catalog.item_icon(item_id), ibx + 8, iby + 7, 1, false);
            if let Some(desc) = ui.catalog.item_descs.get(&item_id) {
                // Classic SDLPAL `itemmenu.c:244-255` only breaks on explicit '*' ('\n'), never on '。'.
                for (li, line) in wrap_classic_desc_lines(desc, 240, false).iter().take(3).enumerate() {
                    fonts.draw_text_outlined(
                        fb,
                        75,
                        150 + (li as i32) * 16,
                        line,
                        16,
                        Color([240, 236, 92, 255]),
                        Color::BLACK,
                    );
                }
            }
        } else {
            blit_atlas_frame_fit(
                fb,
                cache,
                "ui",
                "ball",
                ui.catalog.item_icon(item_id),
                13 * s,
                142 * s,
                48 * s,
                48 * s,
                hd,
            );
            let title = format!("{}  ×{}", ui.catalog.item_name(item_id), qty);
            fonts.draw_text_outlined(fb, 76 * s, 152 * s, &title, (11 * s) as u16, Color::GOLD_HI, Color::BLACK);
            if let Some(desc) = ui.catalog.item_descs.get(&item_id) {
                let wrapped = fonts.wrap_text(desc, (9 * s) as u16, 234 * s);
                for (li, line) in wrapped.iter().take(2).enumerate() {
                    fonts.draw_text_outlined(
                        fb,
                        76 * s,
                        (168 + (li as i32) * 12) * s,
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

fn save_tab_label(ui: &UiState, tab: SaveTab, compact: bool) -> &'static str {
    match (tab, compact) {
        (SaveTab::User, false) => tr(ui, "玩家存檔", "玩家存档", "User Saves"),
        (SaveTab::Demo, false) => tr(ui, "章節演示", "章节演示", "Demo Saves"),
        (SaveTab::Original, false) => tr(ui, "1995原版", "1995原版", "1995 Orig"),
        (SaveTab::User, true) => tr(ui, "玩家", "玩家", "User"),
        (SaveTab::Demo, true) => tr(ui, "演示", "演示", "Demo"),
        (SaveTab::Original, true) => tr(ui, "原版", "原版", "Orig"),
    }
}

/// Authentic 1995 DOS Save/Load Slots (`PAL_SaveSlotMenu`):
/// 5 independent single-line scroll boxes stacked on the right side `(136, 7 + 38 * i)`.
pub(super) fn draw_save_load_slots(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    mode: SaveSlotMode,
    s: i32,
    hd: bool,
) {
    let active_tab = if mode == SaveSlotMode::SaveInGame {
        SaveTab::User
    } else {
        ui.save_tab
    };
    let slot_count = ui.active_save_list(mode).len();
    if ui.classic_strict
        && !hd
        && matches!(mode, SaveSlotMode::SaveInGame | SaveSlotMode::LoadInGame)
    {
        // Authentic SDLPAL `PAL_SaveSlotMenu()` (`uigame.c:199-221`):
        // 5 fixed single-line boxes at `(195, 7 + 38 * i)` with width 6 and labels
        // `進度一..進度五` at `(210, 17 + 38 * i)`.
        let labels = match ui.lang {
            pal_core::Language::En => ["Slot 1", "Slot 2", "Slot 3", "Slot 4", "Slot 5"],
            pal_core::Language::ZhHans => ["进度一", "进度二", "进度三", "进度四", "进度五"],
            pal_core::Language::ZhHant => ["進度一", "進度二", "進度三", "進度四", "進度五"],
        };
        let classic_wor16 = s == 1 && fonts.has_wor16_bitmap() && !ui.lang.is_en();
        let font_px = if classic_wor16 { 16 } else { (10 * s) as u16 };
        let sel = ui.save_slot_cursor % 5;
        for (i, label) in labels.iter().enumerate() {
            let by = 7 + 38 * (i as i32);
            let (bw, bh) = draw_pal_single_line_box(fb, cache, 195, by, 6, s, hd);
            let color = if i == sel {
                if classic_wor16 {
                    ui.classic_selected_color()
                } else {
                    Color::GOLD_HI
                }
            } else if classic_wor16 {
                Color([196, 184, 172, 255])
            } else {
                Color::PAPER_TEXT
            };
            fonts.draw_text_outlined(
                fb,
                210 * s,
                (17 + 38 * (i as i32)) * s,
                label,
                font_px,
                color,
                Color::BLACK,
            );
            // Authentic SDLPAL `PAL_SaveSlotMenu()` (`uigame.c:213-220`):
            // right-aligned 4-digit yellow bitmap `GetSavedTimes(i + 1)` at `(270, 21 + 38 * i)`.
            let saved_times = ui.save_slots.get(i).map(|sl| sl.saved_times).unwrap_or(0);
            draw_pal_number(
                fb,
                cache,
                saved_times,
                4,
                270,
                21 + 38 * (i as i32),
                NumColor::Yellow,
                true,
                s,
                hd,
            );
            ui.hit_rects.push(HitRect {
                x: 195,
                y: by,
                w: bw,
                h: bh,
                tag: HitTag::SaveSlot(i),
            });
        }
        return;
    }
    let page_size = 5usize;
    let total_slots = slot_count.max(1);
    let total_pages = (total_slots + page_size - 1) / page_size;
    let page = (ui.save_slot_cursor / page_size).min(total_pages - 1);
    let page_start = page * page_size;

    let page_txt = match ui.lang {
        pal_core::Language::En => format!("Page {}/{}", page + 1, total_pages),
        pal_core::Language::ZhHans => format!("第 {}/{} 页", page + 1, total_pages),
        pal_core::Language::ZhHant => format!("第 {}/{} 頁", page + 1, total_pages),
    };

    if mode == SaveSlotMode::LoadFromTitle {
        // Standalone Title-screen load: header + 3 clickable category tabs + page indicator.
        let header = tr(ui, "讀取進度", "读取进度", "Load Game");
        draw_pal_single_line_box(fb, cache, 8, 7, 5, s, hd);
        fonts.draw_text_centered(
            fb,
            56 * s,
            18 * s,
            header,
            (11 * s) as u16,
            Color::GOLD_HI,
            Some(Color::BLACK),
        );
        for (idx, tab) in SaveTab::ALL.iter().copied().enumerate() {
            let ty = 42 + (idx as i32) * 32;
            let (tw, th) = draw_pal_single_line_box(fb, cache, 8, ty, 5, s, hd);
            let sel_tab = active_tab == tab;
            fonts.draw_text_centered(
                fb,
                56 * s,
                (ty + 11) * s,
                save_tab_label(ui, tab, false),
                (9 * s) as u16,
                if sel_tab { Color::GOLD_HI } else { Color::PAPER_TEXT },
                Some(Color::BLACK),
            );
            ui.hit_rects.push(HitRect {
                x: 8,
                y: ty,
                w: tw,
                h: th,
                tag: HitTag::SaveTab(tab),
            });
        }
        let compact_page = format!("{}  ←/→", page_txt);
        fonts.draw_text_centered(
            fb,
            56 * s,
            144 * s,
            &compact_page,
            (8 * s) as u16,
            Color::PAPER_TEXT,
            Some(Color::BLACK),
        );
        let tab_hint = tr(ui, "Tab/Q/E 切換", "Tab/Q/E 切换", "Tab/Q/E Tab");
        fonts.draw_text_centered(
            fb,
            56 * s,
            160 * s,
            tab_hint,
            (8 * s) as u16,
            Color::GOLD_HI,
            Some(Color::BLACK),
        );
    } else if mode == SaveSlotMode::LoadInGame {
        // In-game Load: Cash + RootMenu + SystemSubmenu stay visible on the left;
        // place compact page readout and 3 clickable category pills cleanly at bottom-left.
        let compact = format!("{}  ←/→  Tab", page_txt);
        fonts.draw_text_outlined(
            fb,
            6 * s,
            168 * s,
            &compact,
            (8 * s) as u16,
            Color::GOLD_HI,
            Color::BLACK,
        );
        for (idx, tab) in SaveTab::ALL.iter().copied().enumerate() {
            let tx = 4 + (idx as i32) * 42;
            let ty = 180;
            let (tw, th) = draw_pal_single_line_box(fb, cache, tx, ty, 2, s, hd);
            let sel_tab = active_tab == tab;
            fonts.draw_text_centered(
                fb,
                (tx + tw / 2) * s,
                (ty + 11) * s,
                save_tab_label(ui, tab, true),
                (8 * s) as u16,
                if sel_tab { Color::GOLD_HI } else { Color::PAPER_TEXT },
                Some(Color::BLACK),
            );
            ui.hit_rects.push(HitRect {
                x: tx,
                y: ty,
                w: tw,
                h: th,
                tag: HitTag::SaveTab(tab),
            });
        }
    } else if total_pages > 1 {
        let compact = format!("{}  ←/→", page_txt);
        fonts.draw_text_outlined(
            fb,
            8 * s,
            184 * s,
            &compact,
            (8 * s) as u16,
            Color::GOLD_HI,
            Color::BLACK,
        );
    }

    let bx = 136;
    let n_len = 10; // 176px wide -> fits both localized slot label + scene/level cleanly
    if slot_count == 0 {
        ui.reset_save_marquee();
        draw_pal_single_line_box(fb, cache, bx, 7, n_len, s, hd);
        let empty_msg = tr(ui, "暫無存檔", "暂无存档", "No Saves Available");
        fonts.draw_text_outlined(
            fb,
            (bx + 12) * s,
            18 * s,
            empty_msg,
            (10 * s) as u16,
            Color::PAPER_TEXT,
            Color::BLACK,
        );
        return;
    }
    let marquee_key = (active_tab, ui.save_slot_cursor);
    if ui.save_marquee_key != marquee_key {
        ui.save_marquee_key = marquee_key;
        ui.reset_save_marquee();
    }
    let mut selected_overflow_px = 0i32;
    let font_px = (10 * s) as u16;
    for row in 0..page_size {
        let i = page_start + row;
        let Some((slot_num, slot_exists, slot_detail)) =
            ui.active_save_list(mode).get(i).map(|s| (s.slot, s.exists, s.detail.clone()))
        else {
            break;
        };
        let ry = 7 + (row as i32) * 38;
        let (bw, bh) = draw_pal_single_line_box(fb, cache, bx, ry, n_len, s, hd);
        let sel = ui.save_slot_cursor == i;
        let color = if sel { Color::GOLD_HI } else { Color::PAPER_TEXT };
        let slot_label = match (active_tab, ui.lang) {
            (SaveTab::User, pal_core::Language::En) => format!("Slot {:02}", i + 1),
            (SaveTab::User, pal_core::Language::ZhHans) => format!("进度{:02}", i + 1),
            (SaveTab::User, pal_core::Language::ZhHant) => format!("進度{:02}", i + 1),
            (SaveTab::Demo, pal_core::Language::En) => format!("Demo {:02}", i + 1),
            (SaveTab::Demo, _) => format!("演示{:02}", i + 1),
            (SaveTab::Original, pal_core::Language::En) => format!("Orig {:02}", slot_num),
            (SaveTab::Original, _) => format!("原版{:02}", slot_num),
        };
        let detail = if !slot_exists || slot_detail.is_empty() || slot_detail == "空" {
            tr(ui, "空", "空", "Empty")
        } else if ui.lang.is_en() && slot_detail == "餘杭客棧 Lv.1" {
            "Yuhang Inn Lv.1"
        } else {
            slot_detail.as_str()
        };
        let text_x_px = (bx + 12) * s;
        let text_y_px = (ry + 11) * s;
        let prefix = format!("{slot_label}  ");
        fonts.draw_text_outlined(fb, text_x_px, text_y_px, &slot_label, font_px, color, Color::BLACK);
        let detail_x_px = text_x_px + fonts.measure_text(&prefix, font_px);
        let detail_right_px = (bx + bw - 10) * s;
        let avail_w_px = (detail_right_px - detail_x_px).max(0);
        let detail_w_px = fonts.measure_text(detail, font_px);

        if detail_w_px <= avail_w_px || avail_w_px <= 0 {
            fonts.draw_text_outlined(fb, detail_x_px, text_y_px, detail, font_px, color, Color::BLACK);
        } else if sel {
            let overflow_base_px = (detail_w_px - avail_w_px + s - 1) / s.max(1);
            selected_overflow_px = overflow_base_px;
            let offset_px = ui.save_marquee_offset_px.clamp(0, overflow_base_px) * s;
            let clip = [detail_x_px - s, (ry + 2) * s, detail_right_px, (ry + bh - 2) * s];
            fonts.draw_text_outlined_clipped(
                fb,
                detail_x_px - offset_px,
                text_y_px,
                detail,
                font_px,
                color,
                Color::BLACK,
                clip,
            );
        } else {
            let clipped = truncate_detail_preserve_level(fonts, detail, font_px, avail_w_px);
            let clip = [detail_x_px - s, (ry + 2) * s, detail_right_px, (ry + bh - 2) * s];
            fonts.draw_text_outlined_clipped(
                fb,
                detail_x_px,
                text_y_px,
                &clipped,
                font_px,
                color,
                Color::BLACK,
                clip,
            );
        }
        ui.hit_rects.push(HitRect {
            x: bx,
            y: ry,
            w: bw,
            h: bh,
            tag: HitTag::SaveSlot(i),
        });
    }
    ui.save_marquee_overflow_px = selected_overflow_px;
    if selected_overflow_px == 0 {
        ui.save_marquee_tick = 0;
        ui.save_marquee_offset_px = 0;
    } else if ui.save_marquee_offset_px > selected_overflow_px {
        ui.save_marquee_offset_px = selected_overflow_px;
    }
}

/// Ellipsize an overflowing save-slot detail while keeping a trailing `" Lv.<n>"` visible when possible.
fn truncate_detail_preserve_level(
    fonts: &mut FontEngine,
    detail: &str,
    font_px: u16,
    max_w_px: i32,
) -> String {
    if fonts.measure_text(detail, font_px) <= max_w_px {
        return detail.to_string();
    }
    let (prefix, suffix) = match detail.rfind(" Lv.") {
        Some(pos) if detail[pos + 4..].chars().all(|c| c.is_ascii_digit()) && pos + 4 < detail.len() => {
            (&detail[..pos], &detail[pos..])
        }
        _ => (detail, ""),
    };
    if !suffix.is_empty() && fonts.measure_text(&format!("…{suffix}"), font_px) <= max_w_px {
        let mut head: Vec<char> = prefix.trim_end().chars().collect();
        while !head.is_empty() {
            let cand: String = head.iter().collect::<String>() + "…" + suffix;
            if fonts.measure_text(&cand, font_px) <= max_w_px {
                return cand;
            }
            head.pop();
        }
        return format!("…{suffix}");
    }
    let mut head: Vec<char> = detail.chars().collect();
    while !head.is_empty() {
        let cand: String = head.iter().collect::<String>() + "…";
        if fonts.measure_text(&cand, font_px) <= max_w_px {
            return cand;
        }
        head.pop();
    }
    "…".to_string()
}

/// Blit an RGBA8 thumbnail scaled via nearest-neighbor into `fb` at `(dx, dy, dw, dh)`.
pub(super) fn blit_rgba_scaled(
    fb: &mut Framebuffer,
    src_w: u32,
    src_h: u32,
    src: &[u8],
    dx: i32,
    dy: i32,
    dw: i32,
    dh: i32,
) {
    if src_w == 0 || src_h == 0 || dw <= 0 || dh <= 0 {
        return;
    }
    let fbw = fb.width as i32;
    let fbh = fb.height as i32;
    for y in 0..dh {
        let py = dy + y;
        if py < 0 || py >= fbh {
            continue;
        }
        let sy = ((y as u64 * src_h as u64) / dh as u64).min(src_h as u64 - 1) as usize;
        for x in 0..dw {
            let px = dx + x;
            if px < 0 || px >= fbw {
                continue;
            }
            let sx = ((x as u64 * src_w as u64) / dw as u64).min(src_w as u64 - 1) as usize;
            let si = (sy * src_w as usize + sx) * 4;
            if si + 3 < src.len() {
                let di = (py as usize * fb.width as usize + px as usize) * 4;
                if di + 3 < fb.pixels.len() {
                    fb.pixels[di] = src[si];
                    fb.pixels[di + 1] = src[si + 1];
                    fb.pixels[di + 2] = src[si + 2];
                    fb.pixels[di + 3] = 255;
                }
            }
        }
    }
}

/// Replay Chapter Selector (styled identically to `PAL_SaveSlotMenu`, with thumbnail preview on the left).
pub(super) fn draw_replay_chapters(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    s: i32,
    hd: bool,
) {
    let header = tr(ui, "選擇章節", "选择章节", "Chapters");
    draw_pal_single_line_box(fb, cache, 8, 7, 5, s, hd);
    fonts.draw_text_centered(
        fb,
        56 * s,
        18 * s,
        header,
        (11 * s) as u16,
        Color::GOLD_HI,
        Some(Color::BLACK),
    );

    let page_size = 5usize;
    let total = ui.replay_chapters.len();
    let total_pages = total.max(1).div_ceil(page_size);
    let page = if total == 0 {
        0
    } else {
        (ui.replay_chapter_cursor.min(total - 1) / page_size).min(total_pages - 1)
    };
    let page_start = page * page_size;

    draw_pal_single_line_box(fb, cache, 8, 45, 5, s, hd);
    let page_txt = match ui.lang {
        pal_core::Language::En => format!("Page {}/{}", page + 1, total_pages),
        pal_core::Language::ZhHans => format!("第 {}/{} 页", page + 1, total_pages),
        pal_core::Language::ZhHant => format!("第 {}/{} 頁", page + 1, total_pages),
    };
    fonts.draw_text_centered(
        fb,
        56 * s,
        56 * s,
        &page_txt,
        (9 * s) as u16,
        Color::PAPER_TEXT,
        Some(Color::BLACK),
    );

    // Left-side thumbnail preview box (120x75 logical = 480x300 HD) for the selected chapter
    let tx = 8;
    let ty = 86;
    let tw = 120;
    let th = 75;
    fb.fill_rect((tx - 2) * s, (ty - 2) * s, (tw + 4) * s, (th + 4) * s, Color::rgba(14, 18, 26, 235));
    fb.draw_bevel_box((tx - 2) * s, (ty - 2) * s, (tw + 4) * s, (th + 4) * s, s.max(1));
    if let Some(ch) = ui.replay_chapters.get(ui.replay_chapter_cursor) {
        if let Some((w, h, rgba)) = &ch.thumb_rgba {
            blit_rgba_scaled(fb, *w, *h, rgba, tx * s, ty * s, tw * s, th * s);
        } else {
            fonts.draw_text_centered(
                fb,
                (tx + tw / 2) * s,
                (ty + th / 2 - 5) * s,
                tr(ui, "無縮圖", "无缩略图", "No Preview"),
                (9 * s) as u16,
                Color::PAPER_TEXT,
                Some(Color::BLACK),
            );
        }
        let secs = ch.start_tick / 50;
        let cap = format!("#{:02}  {:02}:{:02}", ch.index + 1, secs / 60, secs % 60);
        fonts.draw_text_centered(
            fb,
            (tx + tw / 2) * s,
            (ty + th + 7) * s,
            &cap,
            (9 * s) as u16,
            Color::GOLD_HI,
            Some(Color::BLACK),
        );
    }

    let bx = 136;
    let n_len = 10;
    for row in 0..page_size {
        let i = page_start + row;
        let Some(ch) = ui.replay_chapters.get(i) else {
            break;
        };
        let ry = 7 + (row as i32) * 38;
        let (bw, bh) = draw_pal_single_line_box(fb, cache, bx, ry, n_len, s, hd);
        let sel = ui.replay_chapter_cursor == i;
        let secs = ch.start_tick / 50;
        let line = format!("#{:02} {:02}:{:02} {}", ch.index + 1, secs / 60, secs % 60, ch.label);
        fonts.draw_text_outlined(
            fb,
            (bx + 12) * s,
            (ry + 11) * s,
            &line,
            (10 * s) as u16,
            if sel { Color::GOLD_HI } else { Color::PAPER_TEXT },
            Color::BLACK,
        );
        ui.hit_rects.push(HitRect {
            x: bx,
            y: ry,
            w: bw,
            h: bh,
            tag: HitTag::ReplayChapter(i),
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_shop(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    state: &GameState,
    is_sell: bool,
    s: i32,
    hd: bool,
) {
    // Top-left Cash single-line scroll box
    let cash_len = if state.cash >= 1_000_000 { 7 } else { 5 };
    draw_pal_single_line_box(fb, cache, 0, 0, cash_len, s, hd);
    fonts.draw_text_outlined(
        fb,
        10 * s,
        11 * s,
        tr(ui, "金錢", "金钱", "Wen"),
        (10 * s) as u16,
        Color::PAPER_TEXT,
        Color::BLACK,
    );
    draw_pal_number(fb, cache, state.cash, if state.cash >= 1_000_000 { 8 } else { 6 }, 46, 13, NumColor::Yellow, true, s, hd);

    // Top-right shop title badge
    let title = if is_sell {
        tr(ui, "當鋪變賣", "当铺变卖", "Pawnshop")
    } else {
        tr(ui, "商店購買", "商店购买", "Shop")
    };
    draw_pal_single_line_box(fb, cache, 198, 0, 6, s, hd);
    fonts.draw_text_centered(fb, 254 * s, 11 * s, title, (10 * s) as u16, Color::GOLD_HI, Some(Color::BLACK));

    // Right-side Style 1 brocade item list + bottom-left ITEMBOX
    draw_pal_box(fb, cache, 76, 36, 6, 12, 1, s, hd);
    let page_start = (ui.shop_cursor / 6) * 6;
    for (row_idx, entry) in ui.shop_items.iter().skip(page_start).take(6).enumerate() {
        let idx = page_start + row_idx;
        let ry = 49 + (row_idx as i32) * 19;
        let sel = ui.shop_cursor == idx;
        fonts.draw_text_outlined(
            fb,
            90 * s,
            ry * s,
            &entry.name,
            (10 * s) as u16,
            if sel { Color::GOLD_HI } else { Color::PAPER_TEXT },
            Color::BLACK,
        );
        let right = if is_sell {
            format!("{}  (×{})", entry.price, entry.count)
        } else {
            format!("{}", entry.price)
        };
        fonts.draw_text_outlined(
            fb,
            234 * s,
            ry * s,
            &right,
            (10 * s) as u16,
            if sel { Color::GOLD_HI } else { Color::PAPER_TEXT },
            Color::BLACK,
        );
        ui.hit_rects.push(HitRect {
            x: 86,
            y: ry - 2,
            w: 220,
            h: 18,
            tag: HitTag::ShopRow(idx),
        });
    }

    // Left ITEMBOX showing selected shop item icon
    if blit_atlas_frame(fb, cache, "ui", "spriteui", SPR_ITEMBOX, 6 * s, 54 * s, s, hd).is_none() {
        fb.draw_bevel_box(6 * s, 54 * s, 64 * s, 64 * s, s.max(1));
    }
    if let Some(entry) = ui.shop_items.get(ui.shop_cursor) {
        blit_atlas_frame_fit(
            fb,
            cache,
            "ui",
            "ball",
            ui.catalog.item_icon(entry.item_id),
            14 * s,
            62 * s,
            48 * s,
            48 * s,
            hd,
        );
        // Show clear 2-step sell confirmation banner when armed in PawnshopSell (#181).
        if is_sell && ui.pawnshop_confirm_idx == Some(ui.shop_cursor) {
            let prompt = match ui.lang {
                pal_core::Language::En => format!("Confirm sell {} (+{} Wen)? [Enter/Esc]", entry.name, entry.price),
                pal_core::Language::ZhHans => format!("再次确认变卖「{}」(+{} 文)？ [确认/取消]", entry.name, entry.price),
                pal_core::Language::ZhHant => format!("再次確認變賣「{}」(+{} 文)？ [確認/取消]", entry.name, entry.price),
            };
            fb.fill_rect(12 * s, 174 * s, 296 * s, 18 * s, Color::rgba(28, 18, 10, 225));
            fb.stroke_rect(12 * s, 174 * s, 296 * s, 18 * s, s.max(1), Color::GOLD_HI);
            fonts.draw_text_centered(
                fb,
                160 * s,
                178 * s,
                &prompt,
                (9 * s) as u16,
                Color::GOLD_HI,
                Some(Color::BLACK),
            );
        }
    }
}
