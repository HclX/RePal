//! `pal-render` — Pure-Rust Software Framebuffer, Asset Cache, Font Engine & World/Battle Renderer.
//!
//! Shared identically across `pal-wasm` (browser static web host) and `pal-headless` (local native CLI/tests).

pub mod cache;
pub mod font;
pub mod framebuffer;
mod iso_font;
pub mod world;

use cache::AssetCache;
use font::FontEngine;
use framebuffer::{Color, Framebuffer};
use pal_core::state::GameState;
use world::{render_world_with_scratch, WorldRenderState};

pub const RETRO_W: u32 = 320;
pub const RETRO_H: u32 = 200;
pub const HD_W: u32 = 1280;
pub const HD_H: u32 = 800;

/// Unified compositor owning the final RGBA output framebuffer, cached UI overlay layer,
/// bounded LRU `AssetCache`, and `FontEngine`.
pub struct PalCompositor {
    pub fb: Framebuffer,
    pub ui_layer: Framebuffer,
    pub ui_dirty: bool,
    ui_has_pixels: bool,
    ui_bounds: Option<[i32; 4]>,
    pub hd_mode: bool,
    pub cache: AssetCache,
    pub fonts: FontEngine,
    ground_backup: Vec<u8>,
    crossfade_backup: Vec<u8>,
    crossfade_backup_dims: (u32, u32),
    last_crossfade_seq: u32,
    classic_shadow_luts: Vec<std::sync::Arc<std::collections::HashMap<u32, u32>>>,
    classic_palettes: Vec<std::sync::Arc<framebuffer::ClassicPalette>>,
    classic_night_luts: Vec<std::collections::HashMap<u32, u32>>,
    pub classic_shadow_palette: usize,
}

impl Default for PalCompositor {
    fn default() -> Self {
        Self::new(true)
    }
}

impl PalCompositor {
    pub fn new(hd_mode: bool) -> Self {
        let (w, h) = if hd_mode { (HD_W, HD_H) } else { (RETRO_W, RETRO_H) };
        Self {
            fb: Framebuffer::new(w, h),
            ui_layer: Framebuffer::new(w, h),
            ui_dirty: true,
            ui_has_pixels: false,
            ui_bounds: None,
            hd_mode,
            cache: AssetCache::default(),
            fonts: FontEngine::new(),
            ground_backup: Vec::new(),
            crossfade_backup: Vec::new(),
            crossfade_backup_dims: (0, 0),
            last_crossfade_seq: 0,
            classic_shadow_luts: Vec::new(),
            classic_palettes: Vec::new(),
            classic_night_luts: Vec::new(),
            classic_shadow_palette: 0,
        }
    }

    pub fn has_classic_night_lut(&self) -> bool {
        self.classic_night_luts
            .get(self.classic_shadow_palette)
            .map(|m| !m.is_empty())
            .unwrap_or(false)
    }

    /// Map every pixel in `self.fb` through the active `PAT.MKF` day→night sub-palette LUT.
    pub fn apply_classic_night_lut(&mut self) {
        let Some(lut) = self.classic_night_luts.get(self.classic_shadow_palette) else {
            return;
        };
        if lut.is_empty() {
            return;
        }
        for px in self.fb.pixels.chunks_exact_mut(4) {
            let key = (((px[0] & 0xFC) as u32) << 16)
                | (((px[1] & 0xFC) as u32) << 8)
                | ((px[2] & 0xFC) as u32);
            if let Some(&mapped) = lut.get(&key) {
                px[0] = (mapped >> 16) as u8;
                px[1] = ((mapped >> 8) & 0xFF) as u8;
                px[2] = (mapped & 0xFF) as u8;
            }
        }
    }

    /// Parse `PAT.MKF` bytes into per-palette `PAL_CalcShadowColor` RGB lookup tables
    /// (`(idx & 0xF0) | ((idx & 0x0F) >> 1)`) and exact day→night sub-palette LUTs.
    pub fn load_pat_shadow_luts(&mut self, pat_bytes: &[u8]) -> usize {
        self.classic_shadow_luts.clear();
        self.classic_palettes.clear();
        self.classic_night_luts.clear();
        if pat_bytes.len() < 8 {
            return 0;
        }
        let first_off = u32::from_le_bytes([pat_bytes[0], pat_bytes[1], pat_bytes[2], pat_bytes[3]]) as usize;
        if first_off < 8 || first_off % 4 != 0 || first_off > pat_bytes.len() {
            return 0;
        }
        let n_chunks = first_off / 4 - 1;
        for i in 0..n_chunks {
            let o0 = u32::from_le_bytes([
                pat_bytes[i * 4],
                pat_bytes[i * 4 + 1],
                pat_bytes[i * 4 + 2],
                pat_bytes[i * 4 + 3],
            ]) as usize;
            let o1 = u32::from_le_bytes([
                pat_bytes[(i + 1) * 4],
                pat_bytes[(i + 1) * 4 + 1],
                pat_bytes[(i + 1) * 4 + 2],
                pat_bytes[(i + 1) * 4 + 3],
            ]) as usize;
            if o1 <= o0 || o1 > pat_bytes.len() || o1 - o0 < 768 {
                self.classic_shadow_luts.push(std::sync::Arc::new(std::collections::HashMap::new()));
                self.classic_palettes.push(std::sync::Arc::new(framebuffer::ClassicPalette {
                    colors: [0u32; 256],
                    rgb_to_idx: std::collections::HashMap::new(),
                }));
                self.classic_night_luts.push(std::collections::HashMap::new());
                continue;
            }
            let chunk = &pat_bytes[o0..o0 + 768];
            let mut pal = [0u32; 256];
            let mut rgb_to_idx = std::collections::HashMap::with_capacity(256);
            for c in 0..256 {
                let r = (chunk[c * 3] << 2) as u32;
                let g = (chunk[c * 3 + 1] << 2) as u32;
                let b = (chunk[c * 3 + 2] << 2) as u32;
                pal[c] = (r << 16) | (g << 8) | b;
                rgb_to_idx.entry(pal[c]).or_insert(c as u8);
            }
            self.classic_palettes.push(std::sync::Arc::new(framebuffer::ClassicPalette {
                colors: pal,
                rgb_to_idx,
            }));
            let mut lut = std::collections::HashMap::with_capacity(256);
            for c in 0..256 {
                let sh = (c & 0xF0) | ((c & 0x0F) >> 1);
                lut.entry(pal[c]).or_insert(pal[sh]);
            }
            self.classic_shadow_luts.push(std::sync::Arc::new(lut));
            let mut nlut = std::collections::HashMap::new();
            if o1 - o0 >= 1536 {
                let nchunk = &pat_bytes[o0 + 768..o0 + 1536];
                nlut.reserve(256);
                for c in 0..256 {
                    let r = (nchunk[c * 3] << 2) as u32;
                    let g = (nchunk[c * 3 + 1] << 2) as u32;
                    let b = (nchunk[c * 3 + 2] << 2) as u32;
                    nlut.entry(pal[c]).or_insert((r << 16) | (g << 8) | b);
                }
            }
            self.classic_night_luts.push(nlut);
        }
        self.classic_shadow_luts.len()
    }

    pub fn new_with_cache_budget(hd_mode: bool, budget_bytes: usize) -> Self {
        let mut this = Self::new(hd_mode);
        this.cache = AssetCache::new(budget_bytes);
        this
    }

    pub fn set_hd_mode(&mut self, hd_mode: bool) {
        if self.hd_mode == hd_mode {
            return;
        }
        self.hd_mode = hd_mode;
        let (w, h) = if hd_mode { (HD_W, HD_H) } else { (RETRO_W, RETRO_H) };
        self.fb.resize(w, h);
        self.ui_layer.resize(w, h);
        self.ui_bounds = None;
        self.ui_has_pixels = false;
        self.ui_dirty = true;
    }

    pub fn scale(&self) -> i32 {
        if self.hd_mode { 4 } else { 1 }
    }

    pub fn mark_ui_dirty(&mut self) {
        self.ui_dirty = true;
    }

    /// Render the world into `self.fb`, optionally re-render `self.ui_layer` if dirty,
    /// and composite `self.ui_layer` over `self.fb`.
    pub fn render_frame<F>(&mut self, state: &GameState, world: &WorldRenderState, draw_ui: F)
    where
        F: FnOnce(&mut Framebuffer, &mut AssetCache, &mut FontEngine, bool),
    {
        self.cache.advance_tick();
        if world.crossfade_alpha > 0.001 && world.crossfade_seq != self.last_crossfade_seq {
            // Snapshot the pre-change world framebuffer (authentic SDLPAL VIDEO_BackupScreen).
            self.crossfade_backup = self.fb.pixels.clone();
            self.crossfade_backup_dims = (self.fb.width, self.fb.height);
            self.last_crossfade_seq = world.crossfade_seq;
        }
        self.fb.classic_palette = if !self.hd_mode {
            self.classic_palettes.get(self.classic_shadow_palette).cloned()
        } else {
            None
        };
        render_world_with_scratch(
            &mut self.fb,
            &mut self.cache,
            &mut self.fonts,
            state,
            world,
            self.hd_mode,
            &mut self.ground_backup,
        );
        if world.crossfade_alpha > 0.001
            && self.crossfade_backup_dims == (self.fb.width, self.fb.height)
            && self.crossfade_backup.len() == self.fb.pixels.len()
        {
            // Authentic SDLPAL VIDEO_FadeScreen cross-fade: blend backup (old scene) into new scene.
            let a = (world.crossfade_alpha.clamp(0.0, 1.0) * 256.0) as u32;
            let inv = 256 - a;
            for (dst, src) in self
                .fb
                .pixels
                .chunks_exact_mut(4)
                .zip(self.crossfade_backup.chunks_exact(4))
            {
                dst[0] = ((src[0] as u32 * a + dst[0] as u32 * inv) >> 8) as u8;
                dst[1] = ((src[1] as u32 * a + dst[1] as u32 * inv) >> 8) as u8;
                dst[2] = ((src[2] as u32 * a + dst[2] as u32 * inv) >> 8) as u8;
            }
        } else if world.crossfade_alpha <= 0.001 && !self.crossfade_backup.is_empty() {
            self.crossfade_backup.clear();
            self.crossfade_backup.shrink_to_fit();
            self.crossfade_backup_dims = (0, 0);
        }

        if self.ui_dirty {
            if let Some(prev) = self.ui_bounds {
                self.ui_layer.clear_rect(prev, Color::TRANSPARENT);
            } else {
                self.ui_layer.clear(Color::TRANSPARENT);
            }
            self.ui_layer.shadow_lut = if !self.hd_mode {
                self.classic_shadow_luts.get(self.classic_shadow_palette).cloned()
            } else {
                None
            };
            self.ui_layer.classic_palette = if !self.hd_mode {
                self.classic_palettes.get(self.classic_shadow_palette).cloned()
            } else {
                None
            };
            draw_ui(&mut self.ui_layer, &mut self.cache, &mut self.fonts, self.hd_mode);
            self.ui_bounds = self.ui_layer.non_transparent_bounds();
            self.ui_has_pixels = self.ui_bounds.is_some();
            self.ui_dirty = false;
        }
        if let Some(rect) = self.ui_bounds {
            if !self.hd_mode {
                let lut = self.classic_shadow_luts.get(self.classic_shadow_palette).map(|a| a.as_ref());
                self.fb.composite_over_rect_with_shadow_lut(&self.ui_layer, rect, lut);
            } else {
                self.fb.composite_over_rect(&self.ui_layer, rect);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compositor_mode_switch_resizes_buffers() {
        let mut comp = PalCompositor::new(true);
        assert_eq!((comp.fb.width, comp.fb.height), (1280, 800));
        comp.set_hd_mode(false);
        assert_eq!((comp.fb.width, comp.fb.height), (320, 200));
        assert_eq!((comp.ui_layer.width, comp.ui_layer.height), (320, 200));
        assert!(comp.ui_dirty);
    }

    #[test]
    fn test_compositor_crossfade_blends_backup_and_frees_when_done() {
        let mut comp = PalCompositor::new(false);
        // Simulate a pre-change rendered frame filled with solid blue.
        comp.fb.clear(Color::rgba(0, 0, 200, 255));
        let state = GameState::default();
        let mut world = WorldRenderState {
            crossfade_alpha: 0.5,
            crossfade_seq: 1,
            ..Default::default()
        };
        // New frame renders black (empty world); 50% blend with blue backup should produce ~100 blue.
        comp.render_frame(&state, &world, |_, _, _, _| {});
        assert!(comp.fb.pixels[2] >= 95 && comp.fb.pixels[2] <= 105, "expected ~100 blue, got {}", comp.fb.pixels[2]);
        assert!(!comp.crossfade_backup.is_empty());

        // Finishing cross-fade frees backup buffer and shows pure new frame.
        world.crossfade_alpha = 0.0;
        comp.render_frame(&state, &world, |_, _, _, _| {});
        assert_eq!(comp.fb.pixels[2], 0);
        assert!(comp.crossfade_backup.is_empty());
    }

    #[test]
    fn test_compositor_ui_dirty_bounds_partial_clear_and_composite() {
        let mut comp = PalCompositor::new(false);
        let state = GameState::default();
        let world = WorldRenderState::default();

        // Frame 1: draw a small box at [10..30, 15..25]
        comp.render_frame(&state, &world, |ui, _, _, _| {
            ui.fill_rect(10, 15, 20, 10, Color::rgba(220, 180, 40, 255));
        });
        assert_eq!(comp.ui_bounds, Some([10, 15, 30, 25]));
        assert!(comp.ui_has_pixels);
        let p_in = (20 * 320 + 15) * 4;
        assert_eq!(&comp.fb.pixels[p_in..p_in + 4], &[220, 180, 40, 255]);

        // Frame 2: move box to [100..120, 50..60] -> old region must be cleared cleanly
        comp.mark_ui_dirty();
        comp.render_frame(&state, &world, |ui, _, _, _| {
            ui.fill_rect(100, 50, 20, 10, Color::rgba(40, 160, 240, 255));
        });
        assert_eq!(comp.ui_bounds, Some([100, 50, 120, 60]));
        assert_eq!(&comp.fb.pixels[p_in..p_in + 4], &[0, 0, 0, 255]);
        let p_new = (55 * 320 + 110) * 4;
        assert_eq!(&comp.fb.pixels[p_new..p_new + 4], &[40, 160, 240, 255]);

        // Frame 3: clear UI completely -> ui_bounds becomes None and ui_layer is all zeros
        comp.mark_ui_dirty();
        comp.render_frame(&state, &world, |_, _, _, _| {});
        assert_eq!(comp.ui_bounds, None);
        assert!(!comp.ui_has_pixels);
        assert!(comp.ui_layer.pixels.iter().all(|&b| b == 0));

        // Mode switch resets ui_bounds and marks dirty
        comp.mark_ui_dirty();
        comp.render_frame(&state, &world, |ui, _, _, _| {
            ui.fill_rect(1, 1, 4, 4, Color::WHITE);
        });
        assert!(comp.ui_bounds.is_some());
        comp.set_hd_mode(true);
        assert_eq!(comp.ui_bounds, None);
        assert!(!comp.ui_has_pixels);
        assert!(comp.ui_dirty);
    }
}
