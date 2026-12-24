//! Dual-mode Font Engine for `pal-render`:
//! - HD mode: `ab_glyph` TTF rasterizer with bounded glyph cache (supports primary CJK + fallback Latin TTF).
//!   Outlines are parsed lazily per glyph, so a 49k-glyph CJK font costs ~its file size in RAM
//!   (`fontdue` pre-parsed every outline at load: ~130 MB for `pal-cjk.ttf`).
//! - Retro mode / Fallback: 1995 DOS PAL `WOR16.ASC` (8x16 ASCII) + built-in 8x8 ASCII bitmap fallback.

use crate::framebuffer::{Color, Framebuffer};
use ab_glyph::{Font, FontVec, ScaleFont};
use std::collections::HashMap;

#[derive(Clone, Debug)]
struct CachedGlyph {
    width: usize,
    height: usize,
    xmin: i32,
    ymin: i32,
    advance_x: f32,
    bitmap: Vec<u8>,
}

pub struct FontEngine {
    primary_ttf: Option<FontVec>,
    fallback_ttf: Option<FontVec>,
    prefer_latin: bool,
    asc_bitmap: Option<Vec<u8>>, // 1995 WOR16.ASC (8x16 per ASCII char)
    /// Optional 1995 DOS `WOR16.FON` 16x15 1-bit CJK glyphs keyed by Unicode char.
    /// Used exclusively for Classic `320x200` rendering at `px_size == 16`; HD mode always uses `ab_glyph`.
    wor16_bitmap: Option<HashMap<char, [u8; 30]>>,
    glyph_cache: HashMap<(char, u16), CachedGlyph>,
    outline_cache: HashMap<(char, u16), CachedGlyph>,
    max_cached_glyphs: usize,
}

impl Default for FontEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl FontEngine {
    pub fn new() -> Self {
        Self {
            primary_ttf: None,
            fallback_ttf: None,
            prefer_latin: false,
            asc_bitmap: None,
            wor16_bitmap: None,
            glyph_cache: HashMap::new(),
            outline_cache: HashMap::new(),
            max_cached_glyphs: 4096,
        }
    }

    /// When enabled (English mode), prefer the proportional Latin TTF (`fallback_ttf`) before CJK.
    /// True while the UI language is English (set via [`Self::set_prefer_latin`]).
    pub fn prefers_latin(&self) -> bool {
        self.prefer_latin
    }

    pub fn set_prefer_latin(&mut self, prefer: bool) {
        if self.prefer_latin != prefer {
            self.prefer_latin = prefer;
            self.glyph_cache.clear();
            self.outline_cache.clear();
        }
    }

    pub fn has_ttf(&self) -> bool {
        self.primary_ttf.is_some() || self.fallback_ttf.is_some()
    }

    pub fn has_wor16_bitmap(&self) -> bool {
        self.wor16_bitmap.is_some()
    }

    /// Load 1995 DOS `WOR16.FON` 16x15 1-bit glyphs indexed by a UTF-8 `char_table`
    /// (decoded from `WOR16.ASC` Big5), matching SDLPAL `font.c:178-193`.
    /// Only used in Classic (`fb.width <= 320`) mode at `px_size == 16`; HD `ab_glyph` fonts are unaffected.
    pub fn load_wor16_fon(&mut self, char_table: &str, fon_bytes: &[u8]) -> usize {
        const GLYPH_OFFSET: usize = 0x682;
        const GLYPH_BYTES: usize = 30;
        if fon_bytes.len() < GLYPH_OFFSET + GLYPH_BYTES {
            return 0;
        }
        let mut map = HashMap::new();
        for (i, ch) in char_table.chars().enumerate() {
            let off = GLYPH_OFFSET + i * GLYPH_BYTES;
            if off + GLYPH_BYTES > fon_bytes.len() {
                break;
            }
            if ch == '\u{FFFD}' {
                continue;
            }
            let mut g = [0u8; 30];
            g.copy_from_slice(&fon_bytes[off..off + GLYPH_BYTES]);
            map.entry(ch).or_insert(g);
        }
        let count = map.len();
        self.wor16_bitmap = if count > 0 { Some(map) } else { None };
        count
    }

    pub fn load_primary_ttf(&mut self, bytes: &[u8]) -> bool {
        if let Ok(font) = FontVec::try_from_vec(bytes.to_vec()) {
            self.primary_ttf = Some(font);
            self.glyph_cache.clear();
            self.outline_cache.clear();
            true
        } else {
            false
        }
    }

    pub fn load_fallback_ttf(&mut self, bytes: &[u8]) -> bool {
        if let Ok(font) = FontVec::try_from_vec(bytes.to_vec()) {
            self.fallback_ttf = Some(font);
            self.glyph_cache.clear();
            self.outline_cache.clear();
            true
        } else {
            false
        }
    }

    pub fn load_wor16_asc(&mut self, bytes: Vec<u8>) {
        if bytes.len() >= 128 * 16 {
            self.asc_bitmap = Some(bytes);
        }
    }

    fn normalize_glyph_char(ch: char) -> char {
        match ch {
            // DOS PAL Big5->UTF-8 uses U+223C (TILDE OPERATOR) extensively; map to fullwidth tilde
            // so CJK fonts never render a `.notdef` tofu box (#119).
            '\u{223C}' => '～',
            '\u{2022}' => '·',
            _ => ch,
        }
    }

    /// Rasterize `ch` at `px_size` pixels per em. Metrics follow the previous `fontdue` convention so
    /// drawing code is unchanged: `xmin` = left edge from the pen position, `ymin` = bitmap bottom
    /// relative to the baseline (positive up), bitmap rows top-to-bottom with 0..=255 coverage.
    ///
    /// Renders at 2× scale and 2×2 box-downsamples directly into the 1× output buffer to eliminate
    /// `ab_glyph_rasterizer::draw_quad`'s coarse Bézier chord faceting on curves (#43) with zero
    /// new dependencies or extra steady-state RAM.
    fn rasterize_glyph(font: &FontVec, ch: char, px_size: u16) -> CachedGlyph {
        // `px_size` is pixels per em (fontdue convention); ab_glyph's PxScale is the ascent-descent height.
        let upem = font.units_per_em().unwrap_or(1000.0);
        let scale_1x = ab_glyph::PxScale::from(px_size as f32 * font.height_unscaled() / upem);
        let gid = font.glyph_id(ch);
        let advance_x = font.as_scaled(scale_1x).h_advance(gid);
        let scale_2x = ab_glyph::PxScale::from(scale_1x.x * 2.0);
        let glyph = gid.with_scale_and_position(scale_2x, ab_glyph::point(0.0, 0.0));
        let Some(outlined) = font.outline_glyph(glyph) else {
            return CachedGlyph { width: 0, height: 0, xmin: 0, ymin: 0, advance_x, bitmap: Vec::new() };
        };
        let b2 = outlined.px_bounds();
        let min_x2 = b2.min.x.floor() as i32;
        let min_y2 = b2.min.y.floor() as i32;
        let max_x2 = b2.max.x.ceil() as i32;
        let max_y2 = b2.max.y.ceil() as i32;
        let x0 = min_x2.div_euclid(2) * 2;
        let y0 = min_y2.div_euclid(2) * 2;
        let x1 = (max_x2 + 1).div_euclid(2) * 2;
        let y1 = (max_y2 + 1).div_euclid(2) * 2;
        let width = ((x1 - x0) / 2).max(0) as usize;
        let height = ((y1 - y0) / 2).max(0) as usize;
        if width == 0 || height == 0 {
            return CachedGlyph { width: 0, height: 0, xmin: 0, ymin: 0, advance_x, bitmap: Vec::new() };
        }
        let off_x = (min_x2 - x0).max(0) as usize;
        let off_y = (min_y2 - y0).max(0) as usize;
        let mut accum = vec![0.0f32; width * height];
        outlined.draw(|x, y, c| {
            let dx = (x as usize + off_x) / 2;
            let dy = (y as usize + off_y) / 2;
            if dx < width && dy < height {
                accum[dy * width + dx] += c.clamp(0.0, 1.0);
            }
        });
        let bitmap = accum
            .into_iter()
            .map(|sum| ((sum * 0.25).clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect();
        CachedGlyph { width, height, xmin: x0 / 2, ymin: -(y1 / 2), advance_x, bitmap }
    }

    fn rasterize_ttf(&mut self, ch: char, px_size: u16) -> Option<&CachedGlyph> {
        let ch = Self::normalize_glyph_char(ch);
        let key = (ch, px_size);
        if !self.glyph_cache.contains_key(&key) {
            let font = match (&self.primary_ttf, &self.fallback_ttf) {
                (Some(p), Some(f)) => {
                    if self.prefer_latin {
                        if f.glyph_id(ch).0 != 0 {
                            Some(f)
                        } else if p.glyph_id(ch).0 != 0 {
                            Some(p)
                        } else {
                            None
                        }
                    } else if p.glyph_id(ch).0 != 0 {
                        Some(p)
                    } else if f.glyph_id(ch).0 != 0 {
                        Some(f)
                    } else {
                        None
                    }
                }
                (Some(p), None) => (p.glyph_id(ch).0 != 0).then_some(p),
                (None, Some(f)) => (f.glyph_id(ch).0 != 0).then_some(f),
                (None, None) => return None,
            };

            let glyph = if let Some(font) = font {
                Self::rasterize_glyph(font, ch, px_size)
            } else {
                // Never draw an ugly `.notdef` tofu box `□` for rare unmapped symbols (#119).
                CachedGlyph {
                    width: 0,
                    height: 0,
                    xmin: 0,
                    ymin: 0,
                    advance_x: (px_size as f32) * 0.5,
                    bitmap: Vec::new(),
                }
            };
            if self.glyph_cache.len() >= self.max_cached_glyphs {
                self.glyph_cache.clear();
            }
            self.glyph_cache.insert(key, glyph);
        }
        self.glyph_cache.get(&key)
    }

    /// Dilate a `w × h` coverage bitmap by Chebyshev radius `radius` (`dx, dy in -radius..=radius`),
    /// producing a `(w + 2 * radius) × (h + 2 * radius)` max-filtered outline mask.
    fn dilate_alpha_max(src: &[u8], w: usize, h: usize, radius: usize) -> Vec<u8> {
        if w == 0 || h == 0 {
            return Vec::new();
        }
        let ow = w + 2 * radius;
        let oh = h + 2 * radius;
        let r = radius as i32;
        // Separable 1D horizontal max -> 1D vertical max (mathematically identical to 2D box max).
        let mut horiz = vec![0u8; ow * h];
        for y in 0..h {
            let s_row = &src[y * w..(y + 1) * w];
            let h_row = &mut horiz[y * ow..(y + 1) * ow];
            for ox in 0..ow {
                let cx = ox as i32 - r;
                let x_lo = (cx - r).max(0) as usize;
                let x_hi = (cx + r).min(w as i32 - 1) as usize;
                let mut m = 0u8;
                for &v in &s_row[x_lo..=x_hi] {
                    if v > m {
                        m = v;
                    }
                }
                h_row[ox] = m;
            }
        }
        let mut out = vec![0u8; ow * oh];
        for oy in 0..oh {
            let cy = oy as i32 - r;
            let y_lo = (cy - r).max(0) as usize;
            let y_hi = (cy + r).min(h as i32 - 1) as usize;
            let o_row = &mut out[oy * ow..(oy + 1) * ow];
            o_row.copy_from_slice(&horiz[y_lo * ow..(y_lo + 1) * ow]);
            for y in (y_lo + 1)..=y_hi {
                let h_row = &horiz[y * ow..(y + 1) * ow];
                for (dst, &src_v) in o_row.iter_mut().zip(h_row.iter()) {
                    if src_v > *dst {
                        *dst = src_v;
                    }
                }
            }
        }
        out
    }

    fn build_outlined_glyph(fill: &CachedGlyph, radius: usize) -> CachedGlyph {
        if fill.width == 0 || fill.height == 0 {
            return CachedGlyph {
                width: 0,
                height: 0,
                xmin: fill.xmin,
                ymin: fill.ymin,
                advance_x: fill.advance_x,
                bitmap: Vec::new(),
            };
        }
        let r = radius as i32;
        CachedGlyph {
            width: fill.width + 2 * radius,
            height: fill.height + 2 * radius,
            xmin: fill.xmin - r,
            ymin: fill.ymin - r,
            advance_x: fill.advance_x,
            bitmap: Self::dilate_alpha_max(&fill.bitmap, fill.width, fill.height, radius),
        }
    }

    fn rasterize_outlined_ttf(&mut self, ch: char, px_size: u16) -> Option<&CachedGlyph> {
        let ch = Self::normalize_glyph_char(ch);
        let key = (ch, px_size);
        if !self.outline_cache.contains_key(&key) {
            let radius = if px_size >= 24 { 2usize } else { 1usize };
            let fill = self.rasterize_ttf(ch, px_size)?;
            let outlined = Self::build_outlined_glyph(fill, radius);
            if self.outline_cache.len() >= self.max_cached_glyphs {
                self.outline_cache.clear();
            }
            self.outline_cache.insert(key, outlined);
        }
        self.outline_cache.get(&key)
    }

    fn char_advance(&mut self, ch: char, px_size: u16) -> f32 {
        let px_size = px_size.max(8);
        if px_size == 16 && self.wor16_bitmap.as_ref().is_some_and(|m| m.contains_key(&ch)) {
            return 16.0;
        }
        if self.has_ttf() {
            if let Some(g) = self.rasterize_ttf(ch, px_size) {
                return g.advance_x;
            }
            return (px_size as f32) * 0.6;
        }
        if self.asc_bitmap.is_some() && (ch as u32) < 128 {
            let s = (px_size / 16).max(1) as f32;
            return 8.0 * s;
        }
        let scale = (px_size / 8).max(1) as f32;
        if ch.is_ascii() { 8.0 * scale } else { 12.0 * scale }
    }

    pub fn measure_text(&mut self, text: &str, px_size: u16) -> i32 {
        let px_size = px_size.max(8);
        if self.has_ttf() {
            let mut width = 0.0f32;
            for ch in text.chars() {
                width += self.char_advance(ch, px_size);
            }
            return width.ceil() as i32;
        }
        let scale = (px_size / 8).max(1) as i32;
        let asc_scale = (px_size / 16).max(1) as i32;
        let has_asc = self.asc_bitmap.is_some();
        let mut w = 0i32;
        for ch in text.chars() {
            if has_asc && (ch as u32) < 128 {
                w += 8 * asc_scale;
            } else {
                w += if ch.is_ascii() { 8 * scale } else { 12 * scale };
            }
        }
        w
    }

    pub fn draw_text(&mut self, fb: &mut Framebuffer, x: i32, y: i32, text: &str, px_size: u16, color: Color) {
        let clip = [0, 0, fb.width as i32, fb.height as i32];
        self.draw_text_clipped(fb, x, y, text, px_size, color, clip);
    }

    /// Draw text clipped strictly to half-open rectangle `clip = [x0, y0, x1, y1]`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_clipped(
        &mut self,
        fb: &mut Framebuffer,
        x: i32,
        y: i32,
        text: &str,
        px_size: u16,
        color: Color,
        clip: [i32; 4],
    ) {
        let px_size = px_size.max(8);
        // Classic 320x200 16x15 DOS bitmap font path (leaves HD ab_glyph rendering untouched).
        if px_size == 16 && fb.width <= 320 && self.wor16_bitmap.is_some() {
            let mut pen_x = x as f32;
            for ch in text.chars() {
                if (ch as u32) < 128 {
                    let glyph = &crate::iso_font::ISO_FONT_8X15[ch as usize];
                    let gx0 = pen_x.round() as i32;
                    for (row, &bits) in glyph.iter().enumerate() {
                        for col in 0..8 {
                            if (bits & (1u8 << col)) != 0 {
                                fill_rect_clipped(fb, gx0 + col, y + row as i32, 1, 1, color, clip);
                            }
                        }
                    }
                    pen_x += 8.0;
                } else if let Some(glyph) = self.wor16_bitmap.as_ref().and_then(|m| m.get(&ch).copied()) {
                    let gx0 = pen_x.round() as i32;
                    for row in 0..15 {
                        let bits = ((glyph[row * 2] as u16) << 8) | (glyph[row * 2 + 1] as u16);
                        for col in 0..16 {
                            if (bits & (0x8000 >> col)) != 0 {
                                fill_rect_clipped(fb, gx0 + col, y + row as i32, 1, 1, color, clip);
                            }
                        }
                    }
                    pen_x += 16.0;
                } else if self.has_ttf() {
                    let baseline = y + ((px_size as f32) * 0.82) as i32;
                    if let Some(g) = self.rasterize_ttf(ch, px_size) {
                        let gx0 = pen_x.round() as i32 + g.xmin;
                        let gy0 = baseline - g.height as i32 - g.ymin;
                        blit_glyph_bitmap_clipped(fb, g, gx0, gy0, color, clip);
                        pen_x += if ch.is_ascii() { 8.0 } else { g.advance_x };
                    } else {
                        pen_x += if ch.is_ascii() { 8.0 } else { (px_size as f32) * 0.6 };
                    }
                } else {
                    pen_x += if ch.is_ascii() { 8.0 } else { 16.0 };
                }
            }
            return;
        }
        if self.has_ttf() {
            let baseline = y + ((px_size as f32) * 0.82) as i32;
            let mut pen_x = x as f32;
            for ch in text.chars() {
                if let Some(g) = self.rasterize_ttf(ch, px_size) {
                    let gx0 = pen_x.round() as i32 + g.xmin;
                    let gy0 = baseline - g.height as i32 - g.ymin;
                    blit_glyph_bitmap_clipped(fb, g, gx0, gy0, color, clip);
                    pen_x += g.advance_x;
                } else {
                    pen_x += (px_size as f32) * 0.6;
                }
            }
            return;
        }

        // Fallback bitmap rendering (WOR16.ASC or built-in 8x8 ASCII)
        let scale = (px_size / 8).max(1) as i32;
        let mut cur_x = x;
        for ch in text.chars() {
            if let Some(asc) = &self.asc_bitmap {
                if (ch as u32) < 128 {
                    let base = (ch as usize) * 16;
                    let s = (px_size / 16).max(1) as i32;
                    for row in 0..16 {
                        let bits = asc[base + row];
                        for col in 0..8 {
                            if (bits & (0x80 >> col)) != 0 {
                                fill_rect_clipped(fb, cur_x + col * s, y + (row as i32) * s, s, s, color, clip);
                            }
                        }
                    }
                    cur_x += 8 * s;
                    continue;
                }
            }
            if ch.is_ascii() {
                let glyph = ascii_8x8(ch as u8);
                for (row, &bits) in glyph.iter().enumerate() {
                    for col in 0..8 {
                        if (bits & (1 << col)) != 0 {
                            fill_rect_clipped(fb, cur_x + col * scale, y + (row as i32) * scale, scale, scale, color, clip);
                        }
                    }
                }
                cur_x += 8 * scale;
            } else {
                // Simple placeholder box for non-ASCII when no CJK font is loaded
                let bx = cur_x + 1;
                let by = y + 1;
                let bw = 10 * scale;
                let bh = 7 * scale;
                fill_rect_clipped(fb, bx, by, bw, 1, color, clip);
                fill_rect_clipped(fb, bx, by + bh - 1, bw, 1, color, clip);
                fill_rect_clipped(fb, bx, by, 1, bh, color, clip);
                fill_rect_clipped(fb, bx + bw - 1, by, 1, bh, color, clip);
                cur_x += 12 * scale;
            }
        }
    }

    pub fn draw_text_outlined(
        &mut self,
        fb: &mut Framebuffer,
        x: i32,
        y: i32,
        text: &str,
        px_size: u16,
        color: Color,
        outline: Color,
    ) {
        let clip = [0, 0, fb.width as i32, fb.height as i32];
        self.draw_text_outlined_clipped(fb, x, y, text, px_size, color, outline, clip);
    }

    /// Draw outlined text clipped strictly to half-open rectangle `clip = [x0, y0, x1, y1]`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_outlined_clipped(
        &mut self,
        fb: &mut Framebuffer,
        x: i32,
        y: i32,
        text: &str,
        px_size: u16,
        color: Color,
        outline: Color,
        clip: [i32; 4],
    ) {
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            return;
        }
        let px_size = px_size.max(8);
        // Classic 320x200 16x15 DOS bitmap font path with crisp 1px SDLPAL drop shadow.
        // Leaves HD (fb.width > 320) ab_glyph rendering completely untouched.
        if px_size == 16 && fb.width <= 320 && self.wor16_bitmap.is_some() {
            if outline.0[3] > 0 {
                // SDLPAL `text.c:1152-1154`: 3-pass shadow at (x+1,y), (x,y+1), (x+1,y+1).
                self.draw_text_clipped(fb, x + 1, y, text, px_size, outline, clip);
                self.draw_text_clipped(fb, x, y + 1, text, px_size, outline, clip);
                self.draw_text_clipped(fb, x + 1, y + 1, text, px_size, outline, clip);
            }
            if color.0[3] > 0 {
                self.draw_text_clipped(fb, x, y, text, px_size, color, clip);
            }
            return;
        }
        if self.has_ttf() {
            let baseline = y + ((px_size as f32) * 0.82) as i32;
            // Pass 1: cached dilated outline alpha masks (all chars first so no outline overlaps a neighbor's fill)
            if outline.0[3] > 0 {
                let mut pen_x = x as f32;
                for ch in text.chars() {
                    if let Some(g) = self.rasterize_outlined_ttf(ch, px_size) {
                        let gx0 = pen_x.round() as i32 + g.xmin;
                        let gy0 = baseline - g.height as i32 - g.ymin;
                        blit_glyph_bitmap_clipped(fb, g, gx0, gy0, outline, clip);
                        pen_x += g.advance_x;
                    } else {
                        pen_x += (px_size as f32) * 0.6;
                    }
                }
            }
            // Pass 2: cached fill alpha masks
            if color.0[3] > 0 {
                let mut pen_x = x as f32;
                for ch in text.chars() {
                    if let Some(g) = self.rasterize_ttf(ch, px_size) {
                        let gx0 = pen_x.round() as i32 + g.xmin;
                        let gy0 = baseline - g.height as i32 - g.ymin;
                        blit_glyph_bitmap_clipped(fb, g, gx0, gy0, color, clip);
                        pen_x += g.advance_x;
                    } else {
                        pen_x += (px_size as f32) * 0.6;
                    }
                }
            }
            return;
        }

        let d = if px_size >= 24 { 2 } else { 1 };
        // Full 8-direction pixel stroke for fallback bitmap fonts (WOR16.ASC / 8x8 ASCII).
        self.draw_text_clipped(fb, x - d, y - d, text, px_size, outline, clip);
        self.draw_text_clipped(fb, x, y - d, text, px_size, outline, clip);
        self.draw_text_clipped(fb, x + d, y - d, text, px_size, outline, clip);
        self.draw_text_clipped(fb, x - d, y, text, px_size, outline, clip);
        self.draw_text_clipped(fb, x + d, y, text, px_size, outline, clip);
        self.draw_text_clipped(fb, x - d, y + d, text, px_size, outline, clip);
        self.draw_text_clipped(fb, x, y + d, text, px_size, outline, clip);
        self.draw_text_clipped(fb, x + d, y + d, text, px_size, outline, clip);
        self.draw_text_clipped(fb, x, y, text, px_size, color, clip);
    }

    pub fn draw_text_centered(
        &mut self,
        fb: &mut Framebuffer,
        center_x: i32,
        y: i32,
        text: &str,
        px_size: u16,
        color: Color,
        outline: Option<Color>,
    ) {
        let w = self.measure_text(text, px_size);
        let x = center_x - w / 2;
        if let Some(oc) = outline {
            self.draw_text_outlined(fb, x, y, text, px_size, color, oc);
        } else {
            self.draw_text(fb, x, y, text, px_size, color);
        }
    }

    pub fn wrap_text(&mut self, text: &str, px_size: u16, max_width: i32) -> Vec<String> {
        let mut lines = Vec::new();
        let max_w = max_width as f32;
        for raw_line in text.split('\n') {
            if raw_line.is_empty() {
                lines.push(String::new());
                continue;
            }
            let mut cur = String::new();
            let mut cur_w = 0.0f32;
            let chars: Vec<char> = raw_line.chars().collect();
            let mut i = 0usize;
            while i < chars.len() {
                let ch = chars[i];
                // Group contiguous Latin/ASCII word characters (including apostrophes/hyphens)
                // so English words wrap cleanly at word boundaries instead of mid-word.
                let is_latin_word = |c: char| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, '\'' | '’' | '-' | '.' | ',' | '!' | '?' | ':' | ';' | '"' | '“' | '”' | '(' | ')')
                };
                if is_latin_word(ch) {
                    let start = i;
                    let mut word_w = 0.0f32;
                    while i < chars.len() && is_latin_word(chars[i]) {
                        word_w += self.char_advance(chars[i], px_size);
                        i += 1;
                    }
                    let word: String = chars[start..i].iter().collect();
                    if !cur.is_empty() && (cur_w + word_w).ceil() > max_w {
                        lines.push(cur.trim_end().to_string());
                        cur.clear();
                        cur_w = 0.0;
                    }
                    if (cur_w + word_w).ceil() <= max_w {
                        cur.push_str(&word);
                        cur_w += word_w;
                    } else {
                        // Single word wider than max_width: fall back to character split.
                        for wc in word.chars() {
                            let adv = self.char_advance(wc, px_size);
                            if !cur.is_empty() && (cur_w + adv).ceil() > max_w {
                                lines.push(cur);
                                cur = wc.to_string();
                                cur_w = adv;
                            } else {
                                cur.push(wc);
                                cur_w += adv;
                            }
                        }
                    }
                } else if ch == ' ' {
                    let adv = self.char_advance(ch, px_size);
                    if !cur.is_empty() {
                        if (cur_w + adv).ceil() > max_w {
                            lines.push(cur.trim_end().to_string());
                            cur.clear();
                            cur_w = 0.0;
                        } else {
                            cur.push(' ');
                            cur_w += adv;
                        }
                    }
                    i += 1;
                } else {
                    let adv = self.char_advance(ch, px_size);
                    if !cur.is_empty() && (cur_w + adv).ceil() > max_w {
                        lines.push(cur.trim_end().to_string());
                        cur = ch.to_string();
                        cur_w = adv;
                    } else {
                        cur.push(ch);
                        cur_w += adv;
                    }
                    i += 1;
                }
            }
            if !cur.is_empty() {
                lines.push(cur.trim_end().to_string());
            }
        }
        lines
    }
}

/// Fill a rectangle clipped strictly to half-open rectangle `clip = [x0, y0, x1, y1]`.
fn fill_rect_clipped(
    fb: &mut Framebuffer,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: Color,
    clip: [i32; 4],
) {
    let x0 = x.max(clip[0]);
    let y0 = y.max(clip[1]);
    let x1 = (x + w).min(clip[2]);
    let y1 = (y + h).min(clip[3]);
    if x1 > x0 && y1 > y0 {
        fb.fill_rect(x0, y0, x1 - x0, y1 - y0, color);
    }
}

/// Blend a single cached coverage glyph bitmap into `fb` clipped to the framebuffer bounds.
#[cfg(test)]
fn blit_glyph_bitmap(fb: &mut Framebuffer, g: &CachedGlyph, gx0: i32, gy0: i32, color: Color) {
    let clip = [0, 0, fb.width as i32, fb.height as i32];
    blit_glyph_bitmap_clipped(fb, g, gx0, gy0, color, clip);
}

/// Blend a single cached coverage glyph bitmap into `fb` clipped to half-open `clip = [x0, y0, x1, y1]`.
fn blit_glyph_bitmap_clipped(
    fb: &mut Framebuffer,
    g: &CachedGlyph,
    gx0: i32,
    gy0: i32,
    color: Color,
    clip: [i32; 4],
) {
    let [cr, cg, cb, ca] = color.0;
    if g.width == 0 || g.height == 0 || ca == 0 {
        return;
    }
    let clip_x0 = clip[0].max(0);
    let clip_y0 = clip[1].max(0);
    let clip_x1 = clip[2].min(fb.width as i32);
    let clip_y1 = clip[3].min(fb.height as i32);
    if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
        return;
    }
    let row_start = clip_y0.saturating_sub(gy0).max(0) as usize;
    let row_end = clip_y1.saturating_sub(gy0).clamp(0, g.height as i32) as usize;
    let col_start = clip_x0.saturating_sub(gx0).max(0) as usize;
    let col_end = clip_x1.saturating_sub(gx0).clamp(0, g.width as i32) as usize;
    if row_start >= row_end || col_start >= col_end {
        return;
    }
    let fb_stride = (fb.width as usize) * 4;
    let ca32 = ca as u32;
    let cr32 = cr as u32;
    let cg32 = cg as u32;
    let cb32 = cb as u32;
    for row in row_start..row_end {
        let py = (gy0 + row as i32) as usize;
        let src_row = &g.bitmap[row * g.width + col_start..row * g.width + col_end];
        let dst_start = py * fb_stride + ((gx0 + col_start as i32) as usize) * 4;
        let dst_row = &mut fb.pixels[dst_start..dst_start + src_row.len() * 4];
        for (&cov, d) in src_row.iter().zip(dst_row.chunks_exact_mut(4)) {
            if cov == 0 {
                continue;
            }
            let sa = (cov as u32 * ca32) / 255;
            if sa == 0 {
                continue;
            }
            if sa == 255 {
                d[0] = cr;
                d[1] = cg;
                d[2] = cb;
                d[3] = 255;
            } else {
                let inv = 255 - sa;
                d[0] = ((cr32 * sa + d[0] as u32 * inv) / 255) as u8;
                d[1] = ((cg32 * sa + d[1] as u32 * inv) / 255) as u8;
                d[2] = ((cb32 * sa + d[2] as u32 * inv) / 255) as u8;
                d[3] = (sa + (d[3] as u32 * inv) / 255).min(255) as u8;
            }
        }
    }
}

/// Minimal 8x8 ASCII bitmap fallback for digits/letters/punctuation when no TTF is uploaded yet.
fn ascii_8x8(b: u8) -> [u8; 8] {
    match b {
        b'0' => [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C, 0x00],
        b'1' => [0x18, 0x1C, 0x18, 0x18, 0x18, 0x18, 0x7E, 0x00],
        b'2' => [0x3C, 0x66, 0x60, 0x38, 0x0C, 0x06, 0x7E, 0x00],
        b'3' => [0x3C, 0x66, 0x60, 0x38, 0x60, 0x66, 0x3C, 0x00],
        b'4' => [0x30, 0x38, 0x3C, 0x36, 0x7E, 0x30, 0x30, 0x00],
        b'5' => [0x7E, 0x06, 0x3E, 0x60, 0x60, 0x66, 0x3C, 0x00],
        b'6' => [0x38, 0x0C, 0x06, 0x3E, 0x66, 0x66, 0x3C, 0x00],
        b'7' => [0x7E, 0x60, 0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x00],
        b'8' => [0x3C, 0x66, 0x66, 0x3C, 0x66, 0x66, 0x3C, 0x00],
        b'9' => [0x3C, 0x66, 0x66, 0x7C, 0x60, 0x30, 0x1C, 0x00],
        b'/' => [0x40, 0x60, 0x30, 0x18, 0x0C, 0x06, 0x02, 0x00],
        b'-' => [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00, 0x00],
        b':' => [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00],
        b'.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00],
        b' ' => [0x00; 8],
        b'A'..=b'Z' | b'a'..=b'z' => [0x3C, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x66, 0x00],
        _ => [0x00, 0x3C, 0x42, 0x42, 0x42, 0x3C, 0x00, 0x00],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fallback_text_draws_pixels() {
        let mut fonts = FontEngine::new();
        let mut fb = Framebuffer::new(120, 40);
        fb.clear(Color::BLACK);
        fonts.draw_text(&mut fb, 4, 4, "123/456", 16, Color::WHITE);
        let non_black = fb.pixels.chunks_exact(4).filter(|p| p[0] > 0).count();
        assert!(non_black > 20);
    }

    #[test]
    fn test_normalize_glyph_char_prevents_tofu_box() {
        assert_eq!(FontEngine::normalize_glyph_char('\u{223C}'), '～');
        assert_eq!(FontEngine::normalize_glyph_char('\u{2022}'), '·');
        assert_eq!(FontEngine::normalize_glyph_char('剑'), '剑');
    }

    #[test]
    fn test_wrap_text_keeps_english_words_intact() {
        let mut fonts = FontEngine::new();
        // Fallback ASCII width at px_size=8 is 8px per char -> max_width=88 fits 11 chars.
        let lines = fonts.wrap_text("Hello world Xiaoyao", 8, 88);
        assert_eq!(lines, vec!["Hello world", "Xiaoyao"]);
    }

    fn brute_force_dilate(src: &[u8], w: usize, h: usize, radius: usize) -> Vec<u8> {
        let ow = w + 2 * radius;
        let oh = h + 2 * radius;
        let r = radius as i32;
        let mut out = vec![0u8; ow * oh];
        for oy in 0..oh {
            for ox in 0..ow {
                let cx = ox as i32 - r;
                let cy = oy as i32 - r;
                let mut m = 0u8;
                for dy in -r..=r {
                    for dx in -r..=r {
                        let sx = cx + dx;
                        let sy = cy + dy;
                        if sx >= 0 && sx < w as i32 && sy >= 0 && sy < h as i32 {
                            m = m.max(src[sy as usize * w + sx as usize]);
                        }
                    }
                }
                out[oy * ow + ox] = m;
            }
        }
        out
    }

    #[test]
    fn test_dilate_alpha_max_matches_8_neighbor_bruteforce() {
        // Non-uniform anti-aliased glyph pattern (7x5)
        let (w, h) = (7usize, 5usize);
        let mut src = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                src[y * w + x] = match (x, y) {
                    (0, 0) => 255,
                    (3, 2) => 200,
                    (4, 2) => 120,
                    (6, 4) => 180,
                    (2, 4) => 64,
                    _ => 0,
                };
            }
        }
        for radius in [1usize, 2usize] {
            let got = FontEngine::dilate_alpha_max(&src, w, h, radius);
            let expected = brute_force_dilate(&src, w, h, radius);
            assert_eq!(got, expected, "dilation mismatch for radius={radius}");
        }
        // Single-pixel bitmap
        assert_eq!(FontEngine::dilate_alpha_max(&[177], 1, 1, 1), vec![177; 9]);
        // Empty bitmap
        assert!(FontEngine::dilate_alpha_max(&[], 0, 0, 1).is_empty());
    }

    #[test]
    fn test_draw_text_outlined_cached_matches_8_neighbor_dilation() {
        // 1. Synthetic cached glyph test (runs everywhere, no external TTF required)
        let mut fonts = FontEngine::new();
        let fill = CachedGlyph {
            width: 5,
            height: 6,
            xmin: 1,
            ymin: -1,
            advance_x: 8.0,
            bitmap: vec![
                0, 128, 255, 128, 0,
                0, 255, 255, 255, 0,
                128, 255, 0, 255, 128,
                255, 255, 255, 255, 255,
                255, 0, 0, 0, 255,
                200, 0, 0, 0, 200,
            ],
        };
        fonts.glyph_cache.insert(('A', 16), fill.clone());
        let outlined = fonts.rasterize_outlined_ttf('A', 16).unwrap().clone();
        assert_eq!(outlined.width, fill.width + 2);
        assert_eq!(outlined.height, fill.height + 2);
        assert_eq!(outlined.xmin, fill.xmin - 1);
        assert_eq!(outlined.ymin, fill.ymin - 1);
        assert_eq!(outlined.bitmap, brute_force_dilate(&fill.bitmap, fill.width, fill.height, 1));
        assert_eq!(fonts.outline_cache.len(), 1);

        // Rendering the cached outline + fill via blit_glyph_bitmap matches reference 8-neighbor dilation.
        let mut fb_cached = Framebuffer::new(32, 32);
        fb_cached.clear(Color::rgba(40, 80, 120, 255));
        let mut fb_ref = fb_cached.clone();
        let baseline = 10 + (16.0f32 * 0.82) as i32;
        let gx0_o = 6 + outlined.xmin;
        let gy0_o = baseline - outlined.height as i32 - outlined.ymin;
        blit_glyph_bitmap(&mut fb_cached, &outlined, gx0_o, gy0_o, Color::BLACK);
        let gx0_f = 6 + fill.xmin;
        let gy0_f = baseline - fill.height as i32 - fill.ymin;
        blit_glyph_bitmap(&mut fb_cached, &fill, gx0_f, gy0_f, Color::WHITE);

        let ref_mask = brute_force_dilate(&fill.bitmap, fill.width, fill.height, 1);
        for oy in 0..(fill.height + 2) {
            for ox in 0..(fill.width + 2) {
                let cov = ref_mask[oy * (fill.width + 2) + ox];
                if cov > 0 {
                    fb_ref.blend_pixel(gx0_f - 1 + ox as i32, gy0_f - 1 + oy as i32, Color::rgba(0, 0, 0, cov));
                }
            }
        }
        for row in 0..fill.height {
            for col in 0..fill.width {
                let cov = fill.bitmap[row * fill.width + col];
                if cov > 0 {
                    fb_ref.blend_pixel(gx0_f + col as i32, gy0_f + row as i32, Color::rgba(255, 255, 255, cov));
                }
            }
        }
        assert_eq!(fb_cached.pixels, fb_ref.pixels);

        // Language switch clears outline_cache too
        fonts.set_prefer_latin(true);
        assert!(fonts.outline_cache.is_empty());

        // 2. If local TTF asset exists, also verify end-to-end TTF draw_text_outlined caching
        let ttf_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../site/assets/fonts/pal-latin.ttf");
        if let Ok(bytes) = std::fs::read(&ttf_path) {
            let mut ttf_fonts = FontEngine::new();
            assert!(ttf_fonts.load_primary_ttf(&bytes));
            for px_size in [16u16, 32u16] {
                let mut fb1 = Framebuffer::new(160, 64);
                fb1.clear(Color::rgba(30, 50, 70, 255));
                ttf_fonts.draw_text_outlined(&mut fb1, 8, 8, "Hello!", px_size, Color::WHITE, Color::BLACK);
                assert!(!ttf_fonts.outline_cache.is_empty());
                // Second call hits outline_cache and produces byte-identical output
                let mut fb2 = Framebuffer::new(160, 64);
                fb2.clear(Color::rgba(30, 50, 70, 255));
                ttf_fonts.draw_text_outlined(&mut fb2, 8, 8, "Hello!", px_size, Color::WHITE, Color::BLACK);
                assert_eq!(fb1.pixels, fb2.pixels);
                // Verify both outline (dark) and fill (white) pixels were written
                let has_black = fb1.pixels.chunks_exact(4).any(|p| p[0] < 10 && p[1] < 10 && p[2] < 10);
                let has_white = fb1.pixels.chunks_exact(4).any(|p| p[0] > 240 && p[1] > 240 && p[2] > 240);
                assert!(has_black && has_white, "expected outline and fill pixels for px_size={px_size}");
            }
        }
    }

    #[test]
    fn test_rasterize_glyph_2x_supersample_metrics_and_aa() {
        let ttf_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../site/assets/fonts/pal-latin.ttf");
        let Ok(bytes) = std::fs::read(&ttf_path) else {
            return;
        };
        let font = ab_glyph::FontVec::try_from_vec(bytes).unwrap();
        let g = FontEngine::rasterize_glyph(&font, 'e', 24);
        assert!(g.width > 4 && g.height > 4);
        assert_eq!(g.bitmap.len(), g.width * g.height);
        assert!(g.advance_x > 4.0);
        // Curved glyph 'e' must contain rich intermediate AA coverage values (not binary).
        let mid_levels = g.bitmap.iter().filter(|&&v| v > 16 && v < 240).count();
        assert!(mid_levels >= 8, "expected smooth AA mid-levels, got {mid_levels}");
        // Metrics stay anchored to 1x scale (width/height roughly proportional to px_size).
        assert!(g.width <= 28 && g.height <= 28, "unexpected 2x-sized output: {}x{}", g.width, g.height);
    }

    #[test]
    fn test_draw_text_outlined_clipped_respects_bounds() {
        let bg = Color::rgba(12, 34, 56, 255);
        let clip = [20, 10, 48, 30];

        // Fallback bitmap path
        let mut bm_fonts = FontEngine::new();
        let mut fb = Framebuffer::new(80, 40);
        fb.clear(bg);
        bm_fonts.draw_text_outlined_clipped(&mut fb, 4, 12, "0123456789", 16, Color::WHITE, Color::BLACK, clip);
        for y in 0..40i32 {
            for x in 0..80i32 {
                let inside = x >= clip[0] && x < clip[2] && y >= clip[1] && y < clip[3];
                if !inside {
                    let i = ((y as usize) * 80 + (x as usize)) * 4;
                    assert_eq!(&fb.pixels[i..i + 4], &bg.0, "bitmap leak at ({x}, {y})");
                }
            }
        }
        let inside_changed = (clip[1]..clip[3]).any(|y| {
            (clip[0]..clip[2]).any(|x| {
                let i = ((y as usize) * 80 + (x as usize)) * 4;
                fb.pixels[i..i + 4] != bg.0
            })
        });
        assert!(inside_changed, "expected clipped bitmap pixels inside clip rect");

        // TTF path
        let ttf_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../site/assets/fonts/pal-latin.ttf");
        if let Ok(bytes) = std::fs::read(&ttf_path) {
            let mut ttf_fonts = FontEngine::new();
            assert!(ttf_fonts.load_primary_ttf(&bytes));
            fb.clear(bg);
            ttf_fonts.draw_text_outlined_clipped(&mut fb, 4, 12, "Shengyu Village Inn", 16, Color::WHITE, Color::BLACK, clip);
            for y in 0..40i32 {
                for x in 0..80i32 {
                    let inside = x >= clip[0] && x < clip[2] && y >= clip[1] && y < clip[3];
                    if !inside {
                        let i = ((y as usize) * 80 + (x as usize)) * 4;
                        assert_eq!(&fb.pixels[i..i + 4], &bg.0, "ttf leak at ({x}, {y})");
                    }
                }
            }
        }
    }

    #[test]
    fn wor16_fon_applies_only_to_classic_16px_mode() {
        let mut fonts = FontEngine::new();
        let mut fon = vec![0u8; 0x682 + 30];
        // Solid top row (0xFFFF) for glyph '經'.
        fon[0x682] = 0xFF;
        fon[0x683] = 0xFF;
        assert_eq!(fonts.load_wor16_fon("經", &fon), 1);
        assert!(fonts.has_wor16_bitmap());

        let mut fb_classic = Framebuffer::new(320, 200);
        fonts.draw_text(&mut fb_classic, 10, 20, "經", 16, Color([255, 255, 255, 255]));
        let p0 = (20 * 320 + 10) * 4;
        let p1 = (20 * 320 + 25) * 4;
        assert_eq!(&fb_classic.pixels[p0..p0 + 3], &[255, 255, 255]);
        assert_eq!(&fb_classic.pixels[p1..p1 + 3], &[255, 255, 255]);
        let p_row1 = (21 * 320 + 10) * 4;
        assert_eq!(&fb_classic.pixels[p_row1..p_row1 + 3], &[0, 0, 0]);
    }
}
