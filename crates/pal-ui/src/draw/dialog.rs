//! Dialogue pagination and authentic 1995 DOS PAL dialogue / choice box renderer.

use super::*;

/// Authentic SDLPAL dialogue capacity (`text.c:1645`: `if (nCurrentDialogLine > 3)` -> 4 lines/page).
const MAX_LINES_PER_PAGE: usize = 4;

/// Detect aligned multi-line Chinese verse/poems in 1995 DOS PAL1 `M.MSG` (e.g. #86, #87):
/// at least 2 non-empty lines contain a full-width ideographic space `\u{3000}` and all such
/// lines share the same column width before the first `\u{3000}`.
fn is_aligned_verse_block(raw: &str) -> bool {
    let mut non_empty = 0usize;
    let mut col_w: Option<usize> = None;
    let mut verse_lines = 0usize;
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        non_empty += 1;
        let Some((lhs, _)) = t.split_once('\u{3000}') else {
            return false;
        };
        let w = lhs.chars().count();
        if w == 0 {
            return false;
        }
        match col_w {
            None => col_w = Some(w),
            Some(prev) if prev == w => {}
            Some(_) => return false,
        }
        verse_lines += 1;
    }
    non_empty >= 2 && verse_lines >= 2
}

/// Reflow legacy 1995 DOS PAL hard-wrapped dialogue lines (single `\n` every ~13 CJK chars)
/// so text fills the full dialogue width cleanly, while preserving explicit `\n\n` paragraphs
/// and structured multi-line poems/verses (#86, #87).
pub(super) fn reflow_dialog_text(raw: &str) -> String {
    if is_aligned_verse_block(raw) {
        return raw
            .lines()
            .map(|l| l.trim_end_matches('\r'))
            .collect::<Vec<_>>()
            .join("\n");
    }
    let mut out = String::with_capacity(raw.len());
    let mut prev_newline = false;
    for ch in raw.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            if prev_newline && !out.ends_with('\n') {
                out.push('\n');
            }
            prev_newline = true;
        } else {
            if prev_newline {
                let prev_ch = out.chars().last();
                if prev_ch.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, ',' | '.' | ';' | ':' | '!' | '?'))
                    && ch.is_ascii_alphanumeric()
                {
                    out.push(' ');
                }
            }
            prev_newline = false;
            out.push(ch);
        }
    }
    out
}

pub(crate) fn is_system_notice_text(trimmed: &str, is_unnamed: bool) -> bool {
    (trimmed.starts_with('『') && trimmed.ends_with('』'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || (is_unnamed
            && (trimmed.starts_with("获得")
                || trimmed.starts_with("獲得")
                || trimmed.starts_with("得到")
                || trimmed.starts_with("学会")
                || trimmed.starts_with("學會")
                || trimmed.starts_with("失去")
                || trimmed.starts_with("遗忘")
                || trimmed.starts_with("遺忘")
                || trimmed.starts_with("Obtained ")
                || trimmed.starts_with("Received ")
                || trimmed.starts_with("Learned ")
                || trimmed.starts_with("Gained ")))
}

/// Pure deterministic dialog pagination shared by both `UiState::sync_dialog_layout` (headless &
/// runtime) and `draw_dialog` (GUI) so `total_pages` and page contents are 100% identical (#217).
pub fn layout_dialog_pages(dialog: &crate::DialogModel, fonts: &mut FontEngine, hd: bool) -> Vec<Vec<String>> {
    let s = if hd { 4 } else { 1 };
    let has_speaker = !dialog.speaker.is_empty();
    let has_portrait = dialog.portrait_rgm.is_some();
    let is_unnamed = !has_speaker && !has_portrait;
    let portrait_on_left = has_portrait && dialog.at_top;
    let portrait_on_right = has_portrait && !dialog.at_top;
    let classic_wor16 = s == 1 && fonts.has_wor16_bitmap();
    // Classic 1995 WOR16.FON mode uses authentic pre-broken script line breaks directly;
    // HD mode reflows prose for proportional ab_glyph typography.
    let reflowed = if classic_wor16 {
        dialog.text.clone()
    } else {
        reflow_dialog_text(&dialog.text)
    };
    let trimmed_all = reflowed.trim();

    if is_unnamed
        && dialog.choices.is_empty()
        && !trimmed_all.contains('\n')
        && trimmed_all.chars().count() <= 26
        && is_system_notice_text(trimmed_all, true)
    {
        return vec![vec![trimmed_all.to_string()]];
    }
    let text_x = if classic_wor16 {
        if portrait_on_left { 96 } else if portrait_on_right { 20 } else { 44 }
    } else if portrait_on_left {
        66
    } else {
        14
    };
    let text_right = if classic_wor16 {
        if portrait_on_right { 236 } else { 306 }
    } else if portrait_on_right {
        250
    } else {
        306
    };
    let font_px = if classic_wor16 { 16 } else { (10 * s) as u16 };
    let max_w = (text_right - text_x) * s;
    let lines = fonts.wrap_text(&reflowed, font_px, max_w);
    if lines.is_empty() {
        return vec![vec![String::new()]];
    }
    lines.chunks(MAX_LINES_PER_PAGE).map(|c| c.to_vec()).collect()
}

pub(super) fn draw_dialog(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    ui: &mut UiState,
    s: i32,
    hd: bool,
) {
    let has_speaker = !ui.dialog.speaker.is_empty();
    let has_portrait = ui.dialog.portrait_rgm.is_some();
    let is_unnamed = !has_speaker && !has_portrait;
    let reflowed = reflow_dialog_text(&ui.dialog.text);
    let trimmed_all = reflowed.trim();

    // Authentic SDLPAL centered single-line scroll box (`kDialogCenterWindow`) for short system notices!
    if is_unnamed
        && ui.dialog.choices.is_empty()
        && !trimmed_all.contains('\n')
        && trimmed_all.chars().count() <= 26
        && is_system_notice_text(trimmed_all, true)
    {
        ui.dialog.total_pages = 1;
        ui.dialog.page = 0;
        let classic_wor16 = s == 1 && fonts.has_wor16_bitmap();
        if classic_wor16 {
            // Exact SDLPAL `text.c:1344-1346, 1680-1698` layout for `kDialogCenterWindow`.
            // Authentic SDLPAL `text.c:1518-1532,1679-1699`: `kDialogCenterWindow` computes
            // box width including the ASCII `"` highlight toggles (encoded as `『`/`』`, each
            // counting as 1 half-width unit via `PAL_CharWidth('"') >> 3`), then strips them when
            // drawing the text.
            let len: i32 = trimmed_all
                .chars()
                .map(|c| {
                    if c.is_ascii() || c == '『' || c == '』' {
                        1
                    } else {
                        2
                    }
                })
                .sum();
            let stripped: String = trimmed_all
                .chars()
                .filter(|&c| c != '『' && c != '』')
                .collect();
            let n_len = ((len + 1) / 2).max(1);
            let bx = 160 - len * 4;
            let by = 40;
            // Follow SDLPAL `text.c:1687`: `g_TextLib.iDialogShadow` is 0 in 1995 DOS PAL1.
            draw_pal_single_line_box_with_shadow(fb, cache, bx, by, n_len, 0, s, hd);
            let tx = bx + 8 + ((len & 1) << 2);
            let ty = by + 10;
            fonts.draw_text(fb, tx, ty, &stripped, 16, Color::BLACK);
        } else {
            let stripped: String = trimmed_all
                .chars()
                .filter(|&c| c != '『' && c != '』')
                .collect();
            let est_px = if ui.lang.is_en() {
                (stripped.chars().count() as i32) * 6 + 18
            } else {
                (stripped.chars().count() as i32) * 11 + 20
            };
            let n_len = ((est_px + 15) / 16).clamp(4, 17);
            let box_w = 16 + n_len * 16;
            let bx = (320 - box_w) / 2;
            let by = 84;
            let (_, bh) = draw_pal_single_line_box_with_shadow(fb, cache, bx, by, n_len, 0, s, hd);
            fonts.draw_text_centered(
                fb,
                (bx + box_w / 2) * s,
                (by + 11) * s,
                &stripped,
                (10 * s) as u16,
                Color::BLACK,
                None,
            );
            let _ = bh;
        }
        ui.hit_rects.push(HitRect {
            x: 0,
            y: 0,
            w: 320,
            h: 200,
            tag: HitTag::DialogConfirm,
        });
        return;
    }

    // Authentic 1995 SDLPAL dual-speaker persistence: render the previous opposite-side
    // speaker's dialogue (borderless) before drawing the active speaker.
    if ui.dialog.choices.is_empty() {
        if let Some(prev) = ui.prev_dialog.clone() {
            if prev.at_top != ui.dialog.at_top {
                draw_borderless_dialog_pane(
                    fb,
                    cache,
                    fonts,
                    ui.lang,
                    &prev.speaker,
                    &prev.lines,
                    prev.portrait_rgm,
                    prev.at_top,
                    false,
                    None,
                    ui.classic_selected_color(),
                    s,
                    hd,
                );
            }
        }
    }

    let pages = layout_dialog_pages(&ui.dialog, fonts, hd);
    let total_pages = pages.len().max(1);
    ui.dialog.total_pages = total_pages;
    ui.dialog.pages = pages.iter().map(|pl| pl.join("\n")).collect();
    let page = ui.dialog.page.min(total_pages - 1);
    ui.dialog.page = page;
    let page_lines: &[String] = pages.get(page).map(|v| v.as_slice()).unwrap_or(&[]);
    let has_more_pages = page + 1 < total_pages;

    let classic_wor16 = s == 1 && fonts.has_wor16_bitmap();
    let typewriter_cap = ui.dialog.classic_typewriter_chars;
    let suppress_cursor = (classic_wor16 && ui.dialog.centered && is_unnamed) || typewriter_cap.is_some();
    let cursor_hint = if suppress_cursor {
        None
    } else if has_more_pages {
        Some(format!("{}/{} ▼", page + 1, total_pages))
    } else if ui.dialog.choices.is_empty() {
        Some("▼".to_string())
    } else {
        None
    };

    let visible_lines: Vec<String> = if let Some(limit) = typewriter_cap {
        let mut left = limit;
        let mut out = Vec::with_capacity(page_lines.len());
        for line in page_lines {
            if left == 0 {
                break;
            }
            let take: String = line.chars().take(left).collect();
            let took = take.chars().count();
            left = left.saturating_sub(took);
            out.push(take);
        }
        out
    } else {
        page_lines.to_vec()
    };

    let cursor_fill = ui
        .dialog
        .classic_wait_phase
        .map(UiState::classic_selected_color_at)
        .unwrap_or_else(|| ui.classic_selected_color());

    let (by, bh) = draw_borderless_dialog_pane(
        fb,
        cache,
        fonts,
        ui.lang,
        &ui.dialog.speaker,
        &visible_lines,
        ui.dialog.portrait_rgm,
        ui.dialog.at_top,
        ui.dialog.centered,
        cursor_hint.as_deref(),
        cursor_fill,
        s,
        hd,
    );

    ui.hit_rects.push(HitRect {
        x: 0,
        y: by,
        w: 320,
        h: bh,
        tag: HitTag::DialogConfirm,
    });

    // Authentic SDLPAL side-by-side single-line scroll boxes for Yes/No & choices
    if !has_more_pages && !ui.dialog.choices.is_empty() {
        let cy_base = if ui.dialog.at_top { by + bh + 12 } else { (by - 44).max(76) };
        for (i, choice) in ui.dialog.choices.iter().enumerate() {
            let col = (i % 2) as i32;
            let row = (i / 2) as i32;
            let chars = choice.chars().count() as i32;
            let n_len = if ui.lang.is_en() {
                ((chars * 7 + 12) / 16).clamp(2, 6)
            } else {
                (chars + 1).clamp(2, 6)
            };
            let cx = 114 + col * 84;
            let cy = cy_base + row * 40;
            let (cw, ch) = draw_pal_single_line_box(fb, cache, cx, cy, n_len, s, hd);
            let sel = ui.dialog.choice_cursor == i;
            fonts.draw_text_centered(
                fb,
                (cx + cw / 2) * s,
                (cy + 11) * s,
                choice,
                (11 * s) as u16,
                if sel { Color::GOLD_HI } else { Color::PAPER_TEXT },
                Some(Color::BLACK),
            );
            ui.hit_rects.push(HitRect {
                x: cx,
                y: cy,
                w: cw,
                h: ch,
                tag: HitTag::DialogChoice(i),
            });
        }
    }
}

/// Render a single authentic 1995 SDLPAL borderless dialogue pane (upper-left or lower-right
/// portrait + heavy pixel-outlined text floating directly over the live scene).
#[allow(clippy::too_many_arguments)]
fn draw_borderless_dialog_pane(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    lang: pal_core::Language,
    speaker: &str,
    page_lines: &[String],
    portrait_rgm: Option<u16>,
    at_top: bool,
    centered: bool,
    cursor_hint: Option<&str>,
    cursor_fill: Color,
    s: i32,
    hd: bool,
) -> (i32, i32) {
    let has_speaker = !speaker.is_empty();
    let has_portrait = portrait_rgm.is_some();
    let is_unnamed = !has_speaker && !has_portrait;
    let portrait_on_left = has_portrait && at_top;
    let portrait_on_right = has_portrait && !at_top;

    let classic_wor16 = s == 1 && fonts.has_wor16_bitmap();
    let text_x = if classic_wor16 {
        if portrait_on_left { 96 } else if portrait_on_right { 20 } else { 44 }
    } else if portrait_on_left {
        66
    } else {
        14
    };
    let text_right = if classic_wor16 {
        if portrait_on_right { 236 } else { 306 }
    } else if portrait_on_right {
        250
    } else {
        306
    };
    let font_px = if classic_wor16 { 16 } else { (10 * s) as u16 };

    let shown_lines = page_lines.len().clamp(1, MAX_LINES_PER_PAGE) as i32;
    let speaker_h = if has_speaker { if classic_wor16 { 18 } else { 15 } } else { 0 };
    let line_h = if classic_wor16 { 18 } else { 14 };
    let cursor_h = if cursor_hint.is_some() { 8 } else { 0 };
    let min_h = if has_portrait { 92 } else { 46 };
    let bh = (10 + speaker_h + shown_lines * line_h + cursor_h)
        .max(min_h)
        .min(92);
    let by = if at_top { 0 } else { 200 - bh };

    if let Some(rgm_id) = portrait_rgm {
        // Authentic SDLPAL `text.c:1290-1335`: draw RGM portrait at full native size
        // centered at (48, 55) for upper dialogue and (270, 144) for lower dialogue (#120).
        let meta_key = pal_render::world::atlas_meta_key("ui", "rgm");
        let (pw, ph) = cache
            .get_atlas(&meta_key)
            .and_then(|m| m.resolve_frame(rgm_id as usize).map(|(_, f, _)| (f[2], f[3])))
            .unwrap_or((80, 80));
        let (cx, cy) = if portrait_on_left { (48, 55) } else { (270, 144) };
        let (px, py) = if portrait_on_left {
            // SDLPAL `text.c:1289-1300`: upper portrait clamps top-left >= 0 only.
            ((cx - pw / 2).max(0), (cy - ph / 2).max(0))
        } else {
            // SDLPAL `text.c:1332-1335`: lower portrait is NOT clamped to screen bottom (clips cleanly).
            (cx - pw / 2, cy - ph / 2)
        };
        blit_atlas_frame(
            fb,
            cache,
            "ui",
            "rgm",
            rgm_id as usize,
            px * s,
            py * s,
            s,
            hd,
        );
    }

    let mut cur_y = if classic_wor16 {
        if at_top { 8 } else { 108 }
    } else {
        by + if has_portrait { 4 } else { 6 }
    };
    if has_speaker {
        let header = if lang.is_en() {
            format!("{speaker}:")
        } else {
            format!("{speaker}：")
        };
        let title_x = if portrait_on_left {
            80
        } else if portrait_on_right {
            4
        } else {
            12
        };
        let speaker_color = if classic_wor16 {
            Color([104, 200, 180, 255])
        } else {
            Color::CYAN_SPEAKER
        };
        fonts.draw_text_outlined(
            fb,
            title_x * s,
            cur_y * s,
            &header,
            font_px,
            speaker_color,
            Color::BLACK,
        );
        cur_y += if classic_wor16 { 18 } else { speaker_h };
    } else if classic_wor16 {
        cur_y = if centered && is_unnamed {
            40
        } else if at_top {
            26
        } else {
            126
        };
    }

    let body_x = if portrait_on_left {
        96
    } else if portrait_on_right {
        20
    } else if classic_wor16 {
        if centered && is_unnamed { 80 } else { 44 }
    } else {
        text_x
    };
    let mut last_line_end = (body_x, cur_y);
    for line in page_lines.iter().take(MAX_LINES_PER_PAGE) {
        let trimmed = line.trim();
        let line_color = if is_system_notice_text(trimmed, is_unnamed) {
            Color::GOLD_HI
        } else if classic_wor16 {
            Color([196, 184, 172, 255])
        } else {
            Color::PAPER_TEXT
        };
        if !is_system_notice_text(trimmed, is_unnamed)
            && line.contains('『')
            && line.contains('』')
        {
            // Authentic SDLPAL `text.c:1518-1532`: inline `『...』` highlights (encoded from
            // `"` toggles in `M.MSG`) render in `FONT_COLOR_YELLOW` without literal brackets.
            let yellow = Color([252, 220, 132, 255]);
            let mut in_hl = false;
            let mut seg = String::new();
            let mut cx = body_x * s;
            let dy = cur_y * s;
            for ch in line.chars() {
                if ch == '『' {
                    if !seg.is_empty() {
                        let col = if in_hl { yellow } else { line_color };
                        fonts.draw_text_outlined(fb, cx, dy, &seg, font_px, col, Color::BLACK);
                        cx += fonts.measure_text(&seg, font_px);
                        seg.clear();
                    }
                    in_hl = true;
                } else if ch == '』' {
                    if !seg.is_empty() {
                        let col = if in_hl { yellow } else { line_color };
                        fonts.draw_text_outlined(fb, cx, dy, &seg, font_px, col, Color::BLACK);
                        cx += fonts.measure_text(&seg, font_px);
                        seg.clear();
                    }
                    in_hl = false;
                } else {
                    seg.push(ch);
                }
            }
            if !seg.is_empty() {
                let col = if in_hl { yellow } else { line_color };
                fonts.draw_text_outlined(fb, cx, dy, &seg, font_px, col, Color::BLACK);
                cx += fonts.measure_text(&seg, font_px);
            }
            last_line_end = (cx / s.max(1) + 3, cur_y + 1);
            cur_y += line_h;
            continue;
        }
        fonts.draw_text_outlined(
            fb,
            body_x * s,
            cur_y * s,
            line,
            font_px,
            line_color,
            Color::BLACK,
        );
        let lw = fonts.measure_text(line, font_px) / s.max(1);
        last_line_end = (body_x + lw + 3, cur_y + 1);
        cur_y += line_h;
    }

    if let Some(hint) = cursor_hint {
        if classic_wor16 {
            // Classic 320x200 SDLPAL dialog wait icon: symmetric 13x7 downward triangle
            // anchored at the bottom-right of the last glyph (`line_y + 9`, `end_x + 3`).
            let hx = (last_line_end.0).min(320 - 13).max(body_x);
            let hy = (last_line_end.1 + 8).min(by + bh - 7);
            let border = Color([40, 48, 48, 255]);
            let fill = cursor_fill;
            for r in 0..7i32 {
                let left = r;
                let right = 12 - r;
                for dx in left..=right {
                    let c = if dx == left || dx == right { border } else { fill };
                    fb.blend_pixel(hx + dx, hy + r, c);
                }
            }
        } else {
            // Authentic SDLPAL `text.c` inline cursor: place `▼` immediately after the last glyph.
            let hint_px = (8 * s) as u16;
            let hint_w = fonts.measure_text(hint, hint_px) / s.max(1);
            let (hx, hy) = if last_line_end.0 + hint_w <= text_right {
                (last_line_end.0, last_line_end.1)
            } else {
                ((text_right - hint_w - 2).max(body_x), cur_y.min(by + bh - 10))
            };
            fonts.draw_text_outlined(
                fb,
                hx * s,
                hy * s,
                hint,
                hint_px,
                Color::GOLD_HI,
                Color::BLACK,
            );
        }
    }

    (by, bh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_aligned_poems_and_reflows_prose() {
        let poem_86 = "既不回头　何必不忘\n既然无缘　何须誓言\n今日种种　似水无痕\n明夕何夕　君已陌路．．．";
        assert_eq!(reflow_dialog_text(poem_86).lines().count(), 4);

        let poem_87 = "『御剑乘风来　除魔天地间』\n『有酒乐逍遥　无酒我亦癫』\n『一饮尽江河　再饮吞日月』\n『千杯醉不倒　唯我酒剑仙』";
        assert_eq!(reflow_dialog_text(poem_87).lines().count(), 4);

        let couplet = "仙灵仙岛藏仙踪　翩翩少年把仙求\n仙宫仙女不相识　错把牛郎当情郎";
        assert_eq!(reflow_dialog_text(couplet).lines().count(), 2);

        // Non-aligned prose containing full-width spaces must still reflow.
        let prose = "嗯？　阿青怎么还没把这\n东西烧掉呢！　真是的．．";
        assert!(!reflow_dialog_text(prose).contains('\n'));
    }
}
