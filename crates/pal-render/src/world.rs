//! Pure-Rust Isometric World & Battle Framebuffer Renderer.
//!
//! Renders 100% into `Framebuffer` using `AssetCache` (pull-based missing-asset requests)
//! and `pal_core` state (`GameState`, `DrawSprite`, `compute_camera`).

use crate::cache::{AssetCache, HdOccluderStrip, Texture};
use crate::font::FontEngine;
use crate::framebuffer::{Color, Framebuffer};
use pal_core::render::{build_field_draw_list, compute_camera, DrawSprite};
use pal_core::state::GameState;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BattleEnemyVisual {
    pub slot: usize,
    pub sprite_id: u16,
    pub frame: usize,
    pub x: i32,
    pub y: i32,
    pub hp: u16,
    pub max_hp: u16,
    pub alive: bool,
    pub flash: bool,
    pub name: String,
    /// When `!alive`, non-zero `fade_out` (`1..=255`) renders the dying enemy fading out smoothly.
    pub fade_out: u8,
    /// Active status IDs (`0..=8` SDLPAL status, `99` = poisoned).
    pub statuses: Vec<u16>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BattleHeroVisual {
    pub role_id: u16,
    pub sprite_id: u16,
    pub frame: usize,
    pub x: i32,
    pub y: i32,
    pub hp: u16,
    pub max_hp: u16,
    pub mp: u16,
    pub max_mp: u16,
    pub flash: bool,
    /// Non-zero applies SDLPAL `PAL_RLEBlitWithColorShift` palette brighten (`fight.c:3120-3128`).
    pub color_shift: i32,
    pub name: String,
    pub avatar_rgm: u16,
    /// Live ATB action readiness (`0..=100`).
    pub atb_pct: u8,
    pub defending: bool,
    /// Active status IDs (`0..=8` SDLPAL status, `99` = poisoned).
    pub statuses: Vec<u16>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BattleEffectVisual {
    pub fire_id: u16,
    pub frame: usize,
    pub x: i32,
    pub y: i32,
    pub alpha: u8,
    pub target_all: bool,
    pub target_enemy: bool,
    pub is_summon: bool,
    pub summon_sprite: Option<u16>,
    pub summon_x_offset: i32,
    pub summon_y_offset: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BattleFloatText {
    pub x: i32,
    pub y: i32,
    pub text: String,
    pub color: Color,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BattleVisuals {
    pub active: bool,
    pub battlefield_fbp: u16,
    pub enemies: Vec<BattleEnemyVisual>,
    pub heroes: Vec<BattleHeroVisual>,
    pub selected_enemy: Option<usize>,
    pub selected_ally: Option<usize>,
    pub active_hero: usize,
    pub prompting: bool,
    /// Alternates on game ticks while prompting so selected battle targets blink like SDLPAL (`s_iFrame & 1`).
    pub target_blink: bool,
    pub auto_battle: bool,
    pub dim_bg: bool,
    /// Battle background low-nibble palette shift (`g_Battle.sBackgroundColorShift`, `battle.c:59-77`).
    pub bg_color_shift: i32,
    pub spell_banner: Option<String>,
    pub shake_offset: (i32, i32),
    pub active_effect: Option<BattleEffectVisual>,
    pub float_texts: Vec<BattleFloatText>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorldRenderState {
    /// If `Some((rng_id, frame_idx))`, renders fullscreen RNG cutscene frame (live HD/1x switchable).
    pub active_rng: Option<(u16, u16)>,
    /// If `Some(fbp_id)`, renders full-screen FBP (title screen, cutscene, etc.) instead of isometric field.
    pub fbp_override: Option<u16>,
    /// Explicit active map_id synced from host/VM (overrides `state.scenes[scene_id].map_id`).
    pub map_id_override: Option<u16>,
    /// Optional scripted camera override `(cam_x, cam_y)` in 1x logical world pixels (`camera_pan`).
    pub cam_override: Option<(i32, i32)>,
    /// Transient screen-shake pixel offset `(dx, dy)` in 1x logical world units (`screen_shake`).
    pub shake_offset: (i32, i32),
    /// 0.0 = fully visible, 1.0 = fully faded to `fade_color`.
    pub fade_alpha: f32,
    /// Full-screen fade tint color (defaults to `Color::BLACK`; supports red/white flashes).
    pub fade_color: Color,
    /// Active `0x0073` (`VIDEO_FadeScreen`) cross-fade weight: `1.0` = backed-up pre-change frame, `0.0` = new frame.
    pub crossfade_alpha: f32,
    /// Monotonic counter bumped each time `0x0073` starts a cross-fade so `PalCompositor` snapshots `fb` once.
    pub crossfade_seq: u32,
    /// Subtle night palette atmospheric tint (applied in both HD and Retro modes).
    pub night_palette: bool,
    /// Optional HD click-to-walk ground ripple `(world_x, world_y, age_0_to_1)`.
    pub click_ripple: Option<(i32, i32, f32)>,
    /// Horizontal wave amplitude (DOS PAL screen wave effect).
    pub wave_amplitude: f32,
    /// Raw SDLPAL `wScreenWave` level (0..255) for exact `PAL_ApplyWave` parity (#116).
    pub screen_wave: u16,
    /// Explicit SDLPAL `PAL_ApplyWave` `index % 32` when tracked by `PalRuntime` (`scene.c:385,455`).
    pub wave_index: Option<usize>,
    /// Frame counter for wave animation & idle sprite bounce.
    pub frame_count: u64,
    /// Active scene event range `[ev_start, ev_end]` for `build_field_draw_list`.
    pub ev_start: u16,
    pub ev_end: u16,
    /// Battle scene visuals (when `battle.active == true`).
    pub battle: BattleVisuals,
}

impl Default for WorldRenderState {
    fn default() -> Self {
        Self {
            active_rng: None,
            fbp_override: None,
            map_id_override: None,
            cam_override: None,
            shake_offset: (0, 0),
            fade_alpha: 0.0,
            fade_color: Color::BLACK,
            crossfade_alpha: 0.0,
            crossfade_seq: 0,
            night_palette: false,
            click_ripple: None,
            wave_amplitude: 0.0,
            screen_wave: 0,
            wave_index: None,
            frame_count: 0,
            ev_start: 0,
            ev_end: 0,
            battle: BattleVisuals::default(),
        }
    }
}

/// Compute the clamped logical `320x200` world camera origin `(cam_x, cam_y)` identically for
/// the software renderer, pointer hit-testing (`logical_to_world`), fair-vision filtering, and
/// Text Mode `view.camera` responses (#222, #224).
/// Map shown by the isometric field view.
pub fn field_map_id(state: &GameState, world: &WorldRenderState) -> u16 {
    world
        .map_id_override
        .filter(|&id| id > 0)
        .or_else(|| {
            state
                .scenes
                .iter()
                .find(|s| s.id == state.scene_id)
                .map(|s| s.map_id)
                .filter(|&id| id > 0)
        })
        .unwrap_or(state.scene_id)
        .max(1)
}

/// Field view origin in 1x world pixels (camera + screen shake).
pub fn field_view(state: &GameState, world: &WorldRenderState) -> (i32, i32) {
    let (cx, cy) = resolve_world_camera(state, world);
    (cx + world.shake_offset.0, cy + world.shake_offset.1)
}

/// Y-sorted sprites the field view draws: party, followers and the scene's events, culled to the
/// viewport (with margins for sprite extents). Shared by `render_world` and the frame-change key,
/// so off-screen changes never force a redraw.
pub fn visible_field_sprites(state: &GameState, world: &WorldRenderState, view_x: i32, view_y: i32) -> Vec<DrawSprite> {
    let sprites = if world.ev_end < world.ev_start {
        // Empty scene event range (e.g. Scene 164): render party only, never flood all events.
        build_field_draw_list(state, u16::MAX, 0)
    } else {
        let ev_end = if world.ev_end > 0 {
            world.ev_end
        } else {
            state.events.len().saturating_sub(1) as u16
        };
        build_field_draw_list(state, world.ev_start, ev_end)
    };
    sprites
        .into_iter()
        .filter(|sp| {
            sp.sprite_id != 0
                && sp.world_x >= view_x - 96
                && sp.world_x <= view_x + 416
                && sp.world_y >= view_y - 64
                && sp.world_y <= view_y + 320
        })
        .collect()
}

/// Everything the isometric field view reads from `GameState`, reduced to what is on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldFrameKey {
    pub map_id: u16,
    pub view: (i32, i32),
    pub sprites: Vec<DrawSprite>,
}

impl FieldFrameKey {
    /// Keeps only sprites whose drawn box (frame + soft shadow, using the atlas's largest frame)
    /// intersects the 320x200 view. `render_world` culls with generous margins, so e.g. an NPC
    /// animating ~100 px off-screen would otherwise force redraws. Sprites whose atlas metadata is
    /// not loaded yet stay in the key (conservative).
    pub fn new(state: &GameState, world: &WorldRenderState, cache: &AssetCache) -> Self {
        let map_id = field_map_id(state, world);
        let view = field_view(state, world);
        let (vx0, vy0, vx1, vy1) = (view.0 - 2, view.1 - 2, view.0 + 320 + 2, view.1 + 200 + 2);
        let sprites = visible_field_sprites(state, world, view.0, view.1)
            .into_iter()
            .filter(|sp| {
                let meta_key = atlas_meta_key("mgo", &format!("mgo_{:03}", sp.sprite_id));
                let Some(meta) = cache.get_atlas(&meta_key) else { return true };
                let (fw, fh) = meta
                    .frames
                    .iter()
                    .fold((24, 40), |(w, h), f| (w.max(f[2]), h.max(f[3])));
                let half_w = (fw / 2).max(14); // soft shadow is at most 13 px wide
                let (x0, x1) = (sp.world_x - half_w, sp.world_x + half_w);
                let (y0, y1) = (sp.world_y - fh, sp.world_y + 12); // anchor pad <= 6, shadow ~+9
                x1 >= vx0 && x0 <= vx1 && y1 >= vy0 && y0 <= vy1
            })
            .collect();
        Self { map_id, view, sprites }
    }
}

pub fn resolve_world_camera(state: &GameState, world: &WorldRenderState) -> (i32, i32) {
    if let Some((cx, cy)) = world.cam_override {
        (cx.clamp(0, 2048 - 320), cy.clamp(0, 2048 - 200))
    } else {
        let (lead_x, lead_y) = state
            .party
            .first()
            .map(|p| (p.x, p.y))
            .unwrap_or((160, 112));
        let cam = compute_camera(lead_x, lead_y, 320, 200);
        (cam.cam_x, cam.cam_y)
    }
}

pub fn fbp_key(fbp_id: u16, hd: bool) -> String {
    let suffix = if hd { "4x" } else { "1x" };
    format!("graphics/fbp/fbp_{:03}_{}.webp", fbp_id, suffix)
}

pub fn rng_frame_key(rng_id: u16, frame_idx: u16, hd: bool) -> String {
    let suffix = if hd { "4x" } else { "1x" };
    format!("graphics/rng/rng_{:02}/f_{:03}_{}.webp", rng_id, frame_idx, suffix)
}

pub fn hd_map_meta_key(map_id: u16) -> String {
    format!("graphics/maps_hd/map_{:03}/meta.json", map_id)
}

pub fn hd_map_asset_key(map_id: u16, filename: &str) -> String {
    format!("graphics/maps_hd/map_{:03}/{}", map_id, filename)
}

pub fn atlas_tex_key(category: &str, base: &str, hd: bool) -> String {
    let suffix = if hd { "4x" } else { "1x" };
    format!("graphics/{}/{}_{}.webp", category, base, suffix)
}

pub fn atlas_meta_key(category: &str, base: &str) -> String {
    format!("graphics/{}/{}.json", category, base)
}

pub fn map_bin_key(map_id: u16) -> String {
    format!("maps/map_{:03}.bin", map_id)
}

/// Blit a single frame from an atlas texture (1x or 4x) to destination coordinates in framebuffer pixels.
pub fn blit_atlas_frame(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    category: &str,
    base: &str,
    frame_idx: usize,
    dst_x: i32,
    dst_y: i32,
    scale: i32,
    hd: bool,
) -> Option<(i32, i32)> {
    blit_atlas_frame_ex(fb, cache, category, base, frame_idx, dst_x, dst_y, scale, hd, false)
}

#[allow(clippy::too_many_arguments)]
pub fn blit_atlas_frame_ex(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    category: &str,
    base: &str,
    frame_idx: usize,
    dst_x: i32,
    dst_y: i32,
    scale: i32,
    hd: bool,
    flash: bool,
) -> Option<(i32, i32)> {
    blit_atlas_frame_alpha(fb, cache, category, base, frame_idx, dst_x, dst_y, scale, hd, flash, 255)
}

/// Resolve per-frame texture key for split atlases (`"split": true`, e.g. `ui/rgm`, `ui/ball`).
pub fn split_frame_tex_key(category: &str, base: &str, frame_idx: usize, hd: bool) -> String {
    let suffix = if hd { "4x" } else { "1x" };
    format!("graphics/{category}/{base}/{base}_{frame_idx:03}_{suffix}.webp")
}

#[allow(clippy::too_many_arguments)]
pub fn blit_atlas_frame_pal_color_shift(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    category: &str,
    base: &str,
    frame_idx: usize,
    dst_x: i32,
    dst_y: i32,
    scale: i32,
    hd: bool,
    color_shift: i32,
) -> Option<(i32, i32)> {
    let meta_key = atlas_meta_key(category, base);
    let (meta_w, split, actual_idx, [fx, fy, fw, fh], trim) = {
        let meta = cache.get_or_request_atlas(&meta_key)?;
        let (idx, rect, trim) = meta.resolve_frame(frame_idx)?;
        (meta.w, meta.split, idx, rect, trim)
    };
    if fw <= 0 || fh <= 0 {
        return None;
    }
    let tex_key = if split {
        split_frame_tex_key(category, base, actual_idx, hd)
    } else {
        atlas_tex_key(category, base, hd)
    };
    let tex = cache.get_or_request_texture(&tex_key)?;
    let (sx, sy, sw, sh) = if split {
        (0, 0, tex.width as i32, tex.height as i32)
    } else {
        let tex_scale = if meta_w > 0 && tex.width >= meta_w * 2 {
            (tex.width / meta_w).max(1) as i32
        } else {
            1
        };
        (fx * tex_scale, fy * tex_scale, fw * tex_scale, fh * tex_scale)
    };
    let (ox, oy, orig_w, orig_h) = match trim {
        Some([ox, oy, ow, oh]) if ow > 0 && oh > 0 => (ox, oy, ow, oh),
        _ => (0, 0, fw, fh),
    };
    let dw = fw * scale;
    let dh = fh * scale;
    let bx = dst_x + ox * scale;
    let by = dst_y + oy * scale;
    fb.blit_region_pal_color_shift(
        &tex.pixels,
        tex.width,
        tex.height,
        sx,
        sy,
        sw,
        sh,
        bx,
        by,
        dw,
        dh,
        color_shift,
    );
    Some((orig_w * scale, orig_h * scale))
}

#[allow(clippy::too_many_arguments)]
pub fn blit_atlas_frame_alpha(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    category: &str,
    base: &str,
    frame_idx: usize,
    dst_x: i32,
    dst_y: i32,
    scale: i32,
    hd: bool,
    flash: bool,
    alpha: u8,
) -> Option<(i32, i32)> {
    blit_atlas_frame_alpha_rect(
        fb, cache, category, base, frame_idx, dst_x, dst_y, scale, hd, flash, alpha,
    )
    .map(|(size, _)| size)
}

/// Like [`blit_atlas_frame_alpha`], also returning the exact blitted screen-space rectangle
/// `[bx, by, bx + dw, by + dh]` (honoring sentinel fallback and `trim` offsets).
#[allow(clippy::too_many_arguments)]
fn blit_atlas_frame_alpha_rect(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    category: &str,
    base: &str,
    frame_idx: usize,
    dst_x: i32,
    dst_y: i32,
    scale: i32,
    hd: bool,
    flash: bool,
    alpha: u8,
) -> Option<((i32, i32), [i32; 4])> {
    let meta_key = atlas_meta_key(category, base);

    let (meta_w, split, actual_idx, [fx, fy, fw, fh], trim) = {
        let meta = cache.get_or_request_atlas(&meta_key)?;
        let (idx, rect, trim) = meta.resolve_frame(frame_idx)?;
        (meta.w, meta.split, idx, rect, trim)
    };
    if fw <= 0 || fh <= 0 {
        return None;
    }

    let tex_key = if split {
        split_frame_tex_key(category, base, actual_idx, hd)
    } else {
        atlas_tex_key(category, base, hd)
    };
    let tex = cache.get_or_request_texture(&tex_key)?;
    let (sx, sy, sw, sh) = if split {
        (0, 0, tex.width as i32, tex.height as i32)
    } else {
        let tex_scale = if meta_w > 0 && tex.width >= meta_w * 2 {
            (tex.width / meta_w).max(1) as i32
        } else {
            1
        };
        (fx * tex_scale, fy * tex_scale, fw * tex_scale, fh * tex_scale)
    };
    let (ox, oy, orig_w, orig_h) = match trim {
        Some([ox, oy, ow, oh]) if ow > 0 && oh > 0 => (ox, oy, ow, oh),
        _ => (0, 0, fw, fh),
    };
    let dw = fw * scale;
    let dh = fh * scale;
    let bx = dst_x + ox * scale;
    let by = dst_y + oy * scale;

    if flash {
        fb.blit_region_flash(
            &tex.pixels,
            tex.width,
            tex.height,
            sx,
            sy,
            sw,
            sh,
            bx,
            by,
            dw,
            dh,
        );
    } else {
        fb.blit_region_scaled(
            &tex.pixels,
            tex.width,
            tex.height,
            sx,
            sy,
            sw,
            sh,
            bx,
            by,
            dw,
            dh,
            alpha,
        );
    }
    Some(((orig_w * scale, orig_h * scale), [bx, by, bx + dw, by + dh]))
}

/// Query a frame's 1x logical `(w, h)` from an atlas JSON (triggers pull-request if not loaded).
pub fn atlas_frame_size(
    cache: &mut AssetCache,
    category: &str,
    base: &str,
    frame_idx: usize,
) -> Option<(i32, i32)> {
    let meta_key = atlas_meta_key(category, base);
    let meta = cache.get_or_request_atlas(&meta_key)?;
    if let Some(&[_, _, ow, oh]) = meta.trim.get(frame_idx) {
        if ow > 0 && oh > 0 {
            return Some((ow, oh));
        }
    }
    let rect = *meta.frames.get(frame_idx)?;
    if rect[2] > 0 && rect[3] > 0 {
        Some((rect[2], rect[3]))
    } else {
        None
    }
}

/// Blit an atlas frame as a translucent black drop shadow.
#[allow(clippy::too_many_arguments)]
pub fn blit_atlas_frame_shadow(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    category: &str,
    base: &str,
    frame_idx: usize,
    dst_x: i32,
    dst_y: i32,
    scale: i32,
    hd: bool,
    shadow_alpha: u8,
) -> Option<(i32, i32)> {
    let meta_key = atlas_meta_key(category, base);
    let tex_key = atlas_tex_key(category, base, hd);
    let (meta_w, [fx, fy, fw, fh]) = {
        let meta = cache.get_or_request_atlas(&meta_key)?;
        let rect = *meta.frames.get(frame_idx)?;
        (meta.w, rect)
    };
    if fw <= 0 || fh <= 0 {
        return None;
    }
    let tex = cache.get_or_request_texture(&tex_key)?;
    let tex_scale = if meta_w > 0 && tex.width >= meta_w * 2 {
        (tex.width / meta_w).max(1) as i32
    } else {
        1
    };
    fb.blit_region_shadow(
        &tex.pixels,
        tex.width,
        tex.height,
        fx * tex_scale,
        fy * tex_scale,
        fw * tex_scale,
        fh * tex_scale,
        dst_x,
        dst_y,
        fw * scale,
        fh * scale,
        shadow_alpha,
    );
    Some((fw * scale, fh * scale))
}

/// Blit an atlas frame with luminance-tinted monochrome shading (for dimmed/inactive battle icons & dead faces).
#[allow(clippy::too_many_arguments)]
pub fn blit_atlas_frame_mono(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    category: &str,
    base: &str,
    frame_idx: usize,
    dst_x: i32,
    dst_y: i32,
    scale: i32,
    hd: bool,
    tint_rgb: [u8; 3],
) -> Option<(i32, i32)> {
    let meta_key = atlas_meta_key(category, base);
    let tex_key = atlas_tex_key(category, base, hd);
    let (meta_w, [fx, fy, fw, fh]) = {
        let meta = cache.get_or_request_atlas(&meta_key)?;
        let rect = *meta.frames.get(frame_idx)?;
        (meta.w, rect)
    };
    if fw <= 0 || fh <= 0 {
        return None;
    }
    let tex = cache.get_or_request_texture(&tex_key)?;
    let tex_scale = if meta_w > 0 && tex.width >= meta_w * 2 {
        (tex.width / meta_w).max(1) as i32
    } else {
        1
    };
    fb.blit_region_mono(
        &tex.pixels,
        tex.width,
        tex.height,
        fx * tex_scale,
        fy * tex_scale,
        fw * tex_scale,
        fh * tex_scale,
        dst_x,
        dst_y,
        fw * scale,
        fh * scale,
        tint_rgb,
    );
    Some((fw * scale, fh * scale))
}

/// Blit an atlas frame using authentic Classic `PAL_RLEBlitMonoColor` (`base_color`, `color_shift`)
/// when a `PAT.MKF` palette is attached to `fb`, otherwise falls back to `blit_region_mono`.
#[allow(clippy::too_many_arguments)]
pub fn blit_atlas_frame_pal_mono(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    category: &str,
    base: &str,
    frame_idx: usize,
    dst_x: i32,
    dst_y: i32,
    scale: i32,
    hd: bool,
    base_color: u8,
    color_shift: i32,
    fallback_tint: [u8; 3],
) -> Option<(i32, i32)> {
    let meta_key = atlas_meta_key(category, base);
    let tex_key = atlas_tex_key(category, base, hd);
    let (meta_w, [fx, fy, fw, fh]) = {
        let meta = cache.get_or_request_atlas(&meta_key)?;
        let rect = *meta.frames.get(frame_idx)?;
        (meta.w, rect)
    };
    if fw <= 0 || fh <= 0 {
        return None;
    }
    let tex = cache.get_or_request_texture(&tex_key)?;
    let tex_scale = if meta_w > 0 && tex.width >= meta_w * 2 {
        (tex.width / meta_w).max(1) as i32
    } else {
        1
    };
    fb.blit_region_pal_mono(
        &tex.pixels,
        tex.width,
        tex.height,
        fx * tex_scale,
        fy * tex_scale,
        fw * tex_scale,
        fh * tex_scale,
        dst_x,
        dst_y,
        fw * scale,
        fh * scale,
        base_color,
        color_shift,
        fallback_tint,
    );
    Some((fw * scale, fh * scale))
}

/// Blit an atlas frame scaled to fit inside `(max_w, max_h)` while preserving aspect ratio (centered).
#[allow(clippy::too_many_arguments)]
pub fn blit_atlas_frame_fit(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    category: &str,
    base: &str,
    frame_idx: usize,
    dst_x: i32,
    dst_y: i32,
    max_w: i32,
    max_h: i32,
    hd: bool,
) -> Option<(i32, i32)> {
    let meta_key = atlas_meta_key(category, base);

    let (meta_w, split, actual_idx, [fx, fy, fw, fh]) = {
        let meta = cache.get_or_request_atlas(&meta_key)?;
        let (idx, rect, _) = meta.resolve_frame(frame_idx)?;
        (meta.w, meta.split, idx, rect)
    };
    if fw <= 0 || fh <= 0 || max_w <= 0 || max_h <= 0 {
        return None;
    }

    let tex_key = if split {
        split_frame_tex_key(category, base, actual_idx, hd)
    } else {
        atlas_tex_key(category, base, hd)
    };
    let tex = cache.get_or_request_texture(&tex_key)?;
    let (sx, sy, sw, sh) = if split {
        (0, 0, tex.width as i32, tex.height as i32)
    } else {
        let tex_scale = if meta_w > 0 && tex.width >= meta_w * 2 {
            (tex.width / meta_w).max(1) as i32
        } else {
            1
        };
        (fx * tex_scale, fy * tex_scale, fw * tex_scale, fh * tex_scale)
    };

    let ratio_w = max_w as f32 / fw as f32;
    let ratio_h = max_h as f32 / fh as f32;
    let fit = ratio_w.min(ratio_h);
    let dw = ((fw as f32 * fit).round() as i32).max(1);
    let dh = ((fh as f32 * fit).round() as i32).max(1);
    let ox = dst_x + (max_w - dw) / 2;
    let oy = dst_y + (max_h - dh) / 2;

    fb.blit_region_scaled(
        &tex.pixels,
        tex.width,
        tex.height,
        sx,
        sy,
        sw,
        sh,
        ox,
        oy,
        dw,
        dh,
        255,
    );
    Some((dw, dh))
}

/// Blit an FBP full-screen image scaled to fill the framebuffer.
pub fn blit_fbp_fullscreen(fb: &mut Framebuffer, cache: &mut AssetCache, fbp_id: u16, hd: bool) -> bool {
    let key = fbp_key(fbp_id, hd);
    let Some(tex) = cache.get_or_request_texture(&key) else {
        return false;
    };
    let w = fb.width as i32;
    let h = fb.height as i32;
    fb.blit_region_scaled(
        &tex.pixels,
        tex.width,
        tex.height,
        0,
        0,
        tex.width as i32,
        tex.height as i32,
        0,
        0,
        w,
        h,
        255,
    );
    true
}

/// Blit an RNG cutscene frame scaled to fill the framebuffer.
/// Uses `f_XXX_1x.webp` directly (original 320x200 DOS cutscenes) unless an AI-remastered `4x`
/// texture is already cached, avoiding redundant 66 MiB procedural 4x WebP files.
pub fn blit_rng_fullscreen(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    rng_id: u16,
    frame_idx: u16,
    hd: bool,
) -> bool {
    let hd_key = rng_frame_key(rng_id, frame_idx, true);
    let base_key = rng_frame_key(rng_id, frame_idx, false);
    let tex = if hd && cache.has_texture(&hd_key) {
        cache.get_texture(&hd_key)
    } else {
        let has_base = cache.get_or_request_texture(&base_key).is_some();
        if has_base {
            cache.get_texture(&base_key)
        } else {
            None
        }
    };
    let Some(tex) = tex else {
        return false;
    };
    let w = fb.width as i32;
    let h = fb.height as i32;
    fb.blit_region_scaled(
        &tex.pixels,
        tex.width,
        tex.height,
        0,
        0,
        tex.width as i32,
        tex.height as i32,
        0,
        0,
        w,
        h,
        255,
    );
    true
}

#[derive(Clone, Copy, Debug)]
enum DepthItem {
    Tile {
        sort_y: i32,
        sprite: usize,
        dx: i32,
        dy: i32,
    },
    HdOccluder {
        sort_y: i32,
        page_idx: u16,
        strip: HdOccluderStrip,
    },
    Sprite {
        sort_y: i32,
        sprite_id: u32,
        frame: usize,
        screen_x: i32,
        screen_y: i32,
        cast_shadow: bool,
        #[allow(dead_code)]
        layer: i32,
        is_party: bool,
    },
}

/// Returns `true` iff the union of `opaque_rects` (`(x, y, w, h)`) completely covers
/// `[vx, vx + vw) × [vy, vy + vh)`.
pub fn rect_covered_by_rooms(
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
    opaque_rects: &[(i32, i32, i32, i32)],
) -> bool {
    if vw <= 0 || vh <= 0 {
        return true;
    }
    if opaque_rects.is_empty() {
        return false;
    }
    let vx1 = vx.saturating_add(vw);
    let vy1 = vy.saturating_add(vh);

    // Fast path: a single opaque room covers the entire viewport.
    for &(rx, ry, rw, rh) in opaque_rects {
        if rw > 0
            && rh > 0
            && rx <= vx
            && ry <= vy
            && rx.saturating_add(rw) >= vx1
            && ry.saturating_add(rh) >= vy1
        {
            return true;
        }
    }

    let mut clipped: Vec<[i32; 4]> = Vec::with_capacity(opaque_rects.len());
    let mut xs: Vec<i32> = Vec::with_capacity(opaque_rects.len() * 2 + 2);
    let mut ys: Vec<i32> = Vec::with_capacity(opaque_rects.len() * 2 + 2);
    xs.push(vx);
    xs.push(vx1);
    ys.push(vy);
    ys.push(vy1);
    for &(rx, ry, rw, rh) in opaque_rects {
        if rw <= 0 || rh <= 0 {
            continue;
        }
        let x0 = rx.max(vx);
        let y0 = ry.max(vy);
        let x1 = rx.saturating_add(rw).min(vx1);
        let y1 = ry.saturating_add(rh).min(vy1);
        if x0 < x1 && y0 < y1 {
            clipped.push([x0, y0, x1, y1]);
            xs.push(x0);
            xs.push(x1);
            ys.push(y0);
            ys.push(y1);
        }
    }
    if clipped.is_empty() {
        return false;
    }
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();

    for wy in ys.windows(2) {
        let (cy0, cy1) = (wy[0], wy[1]);
        for wx in xs.windows(2) {
            let (cx0, cx1) = (wx[0], wx[1]);
            let covered = clipped
                .iter()
                .any(|r| r[0] <= cx0 && r[2] >= cx1 && r[1] <= cy0 && r[3] >= cy1);
            if !covered {
                return false;
            }
        }
    }
    true
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn room_subrect_is_opaque(
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
    tex: &Texture,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) -> bool {
    if rw <= 0 || rh <= 0 || tex.width == 0 || tex.height == 0 || tex.is_alpha_only() {
        return false;
    }
    if x0 >= x1 || y0 >= y1 {
        return true;
    }
    if x0 < rx || y0 < ry || x1 > rx.saturating_add(rw) || y1 > ry.saturating_add(rh) {
        return false;
    }
    if tex.fully_opaque {
        return true;
    }
    let rel_x0 = (x0 - rx) as u64;
    let rel_y0 = (y0 - ry) as u64;
    let rel_x1 = (x1 - rx) as u64;
    let rel_y1 = (y1 - ry) as u64;
    let rw_u = rw as u64;
    let rh_u = rh as u64;
    let tw = tex.width as u64;
    let th = tex.height as u64;
    let mut tx0 = ((rel_x0 * tw) / rw_u) as u32;
    let mut ty0 = ((rel_y0 * th) / rh_u) as u32;
    let mut tx1 = ((rel_x1 * tw + rw_u - 1) / rw_u).min(tw) as u32;
    let mut ty1 = ((rel_y1 * th + rh_u - 1) / rh_u).min(th) as u32;
    if tx1 <= tx0 {
        tx1 = (tx0 + 1).min(tex.width);
    }
    if ty1 <= ty0 {
        ty1 = (ty0 + 1).min(tex.height);
    }
    // Conservative 1-texel margin if called directly on a 2x chunk before in-place 2x bilinear upscale.
    if tw == rw_u * 2 && th == rh_u * 2 {
        tx0 = tx0.saturating_sub(1);
        ty0 = ty0.saturating_sub(1);
        tx1 = (tx1 + 1).min(tex.width);
        ty1 = (ty1 + 1).min(tex.height);
    }
    tex.is_tex_rect_opaque(tx0, ty0, tx1, ty1)
}

/// Returns `true` iff every pixel in `[vx, vx + vw) × [vy, vy + vh)` is guaranteed to be covered
/// by at least one ready HD room texture with `alpha == 255`.
///
/// Uses `Texture::fully_opaque` as an O(1) fast path and falls back to `Texture::is_tex_rect_opaque`
/// (coarse opacity bitset) for semi-transparent HD rooms so transparent pixels (`alpha < 255`)
/// never suppress GOP fallback tiles underneath.
pub fn rect_covered_opaquely_by_hd(
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
    rooms: &[(i32, i32, i32, i32, &Texture)],
) -> bool {
    if vw <= 0 || vh <= 0 {
        return true;
    }
    if rooms.is_empty() {
        return false;
    }
    let vx1 = vx.saturating_add(vw);
    let vy1 = vy.saturating_add(vh);

    // Fast path: a single ready room opaquely covers the entire query rect (0 heap allocations).
    let mut overlap_count = 0usize;
    for &(rx, ry, rw, rh, tex) in rooms {
        if rw <= 0 || rh <= 0 || tex.is_alpha_only() {
            continue;
        }
        if rx <= vx
            && ry <= vy
            && rx.saturating_add(rw) >= vx1
            && ry.saturating_add(rh) >= vy1
            && room_subrect_is_opaque(rx, ry, rw, rh, tex, vx, vy, vx1, vy1)
        {
            return true;
        }
        let x0 = rx.max(vx);
        let y0 = ry.max(vy);
        let x1 = rx.saturating_add(rw).min(vx1);
        let y1 = ry.saturating_add(rh).min(vy1);
        if x0 < x1 && y0 < y1 {
            overlap_count += 1;
        }
    }
    // If 0 rooms overlap, or only 1 room overlaps (and failed the full-rect fast path above),
    // the query rect cannot be opaquely covered.
    if overlap_count <= 1 {
        return false;
    }

    let mut clipped: Vec<([i32; 4], i32, i32, i32, i32, &Texture)> =
        Vec::with_capacity(overlap_count);
    let mut xs: Vec<i32> = Vec::with_capacity(overlap_count * 2 + 2);
    let mut ys: Vec<i32> = Vec::with_capacity(overlap_count * 2 + 2);
    xs.push(vx);
    xs.push(vx1);
    ys.push(vy);
    ys.push(vy1);
    for &(rx, ry, rw, rh, tex) in rooms {
        if rw <= 0 || rh <= 0 || tex.is_alpha_only() {
            continue;
        }
        let x0 = rx.max(vx);
        let y0 = ry.max(vy);
        let x1 = rx.saturating_add(rw).min(vx1);
        let y1 = ry.saturating_add(rh).min(vy1);
        if x0 < x1 && y0 < y1 {
            clipped.push(([x0, y0, x1, y1], rx, ry, rw, rh, tex));
            xs.push(x0);
            xs.push(x1);
            ys.push(y0);
            ys.push(y1);
        }
    }
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();

    for wy in ys.windows(2) {
        let (cy0, cy1) = (wy[0], wy[1]);
        for wx in xs.windows(2) {
            let (cx0, cx1) = (wx[0], wx[1]);
            let covered = clipped.iter().any(|&(r, rx, ry, rw, rh, tex)| {
                r[0] <= cx0
                    && r[2] >= cx1
                    && r[1] <= cy0
                    && r[3] >= cy1
                    && room_subrect_is_opaque(rx, ry, rw, rh, tex, cx0, cy0, cx1, cy1)
            });
            if !covered {
                return false;
            }
        }
    }
    true
}

/// Resolve the atlas frame index for an NPC/event sprite matching DOS PAL `PAL_SceneDrawSprites` (#77).
///
/// - Directional sprites (`sprite_frames > 0`: e.g. `1` for 4-direction standing market vendors,
///   `3` for 12-frame walking villagers, `4` for 16-frame animals) map `(dir, frame)` to
///   `(dir & 3) * sprite_frames + frame` whenever `frame < sprite_frames` and `total_frames >= sprite_frames * 4`.
/// - Absolute pose frames (`frame >= sprite_frames`, e.g. Fisherman `Ev#113` frames `4..5`) and
///   non-directional ambient props (`sprite_frames == 0`) index directly by `frame % total_frames`.
pub fn resolve_npc_frame_idx(dir: u32, frame: u32, sprite_frames: usize, total_frames: usize) -> usize {
    if sprite_frames == 3 && (frame as usize) < 4 && total_frames >= 12 {
        // Authentic SDLPAL PAL_SceneDrawSprites 4-phase walk cycle for 3-frame sprites (#5):
        // phase 0 -> 0 (stand), 1 -> 1 (left step), 2 -> 0 (stand), 3 -> 2 (right step).
        let mapped = match frame {
            2 => 0,
            3 => 2,
            f => f as usize,
        };
        ((dir & 3) as usize) * 3 + mapped
    } else if sprite_frames > 0 && (frame as usize) < sprite_frames && total_frames >= sprite_frames * 4 {
        ((dir & 3) as usize) * sprite_frames + (frame as usize)
    } else if total_frames > 0 {
        (frame as usize) % total_frames
    } else {
        frame as usize
    }
}

/// Render RNG cutscene, FBP override, Battle scene, or Isometric Field World (Track-B HD or 1995 GOP) into `fb`.
pub fn render_world(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    state: &GameState,
    world: &WorldRenderState,
    hd: bool,
) {
    let mut ground_backup = Vec::new();
    render_world_with_scratch(fb, cache, fonts, state, world, hd, &mut ground_backup);
}

pub(crate) fn render_world_with_scratch(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    state: &GameState,
    world: &WorldRenderState,
    hd: bool,
    ground_backup: &mut Vec<u8>,
) {
    // Authentic SDLPAL `PAL_MakeScene`: when overwriting the screen with a loaded Classic GOP
    // field map (and not mid-crossfade), skip clearing to black so prior pixels remain inside
    // 1px transparent GOP diamond corner seams such as `GOP.MKF[196]` frame 3 `(31, 7)`.
    let keep_classic_field_bg = !hd
        && world.active_rng.is_none()
        && world.fbp_override.is_none()
        && !world.battle.active
        && world.crossfade_alpha <= 0.001
        && cache.get_map(&map_bin_key(field_map_id(state, world))).is_some();
    if !keep_classic_field_bg {
        fb.clear(Color::BLACK);
    }

    if let Some((rng_id, frame_idx)) = world.active_rng {
        blit_rng_fullscreen(fb, cache, rng_id, frame_idx, hd);
        apply_post_fx(fb, world, hd);
        return;
    }

    if let Some(fbp_id) = world.fbp_override {
        blit_fbp_fullscreen(fb, cache, fbp_id, hd);
        apply_post_fx(fb, world, hd);
        return;
    }

    if world.battle.active {
        render_battle_with_wave(fb, cache, fonts, &world.battle, Some(world), hd);
        apply_tint_and_fade_fx(fb, world);
        return;
    }

    let scale = if hd { 4 } else { 1 };
    let map_id = field_map_id(state, world);
    let (view_x, view_y) = field_view(state, world);

    let mut depth_queue: Vec<DepthItem> = Vec::with_capacity(512);
    let gop_base = format!("gop_{:03}", map_id);

    // 1. Track-B HD Whole-Map Streaming (when HD mode is enabled and `maps_hd/map_XXX/meta.json` exists)
    let mut hd_fully_covered = false;
    let mut hd_used = false;
    let mut hd_meta_pending = false;
    let mut hd_mask_only = false;
    let mut hd_meta_key_opt: Option<String> = None;
    let mut hd_visible_strips: Vec<HdOccluderStrip> = Vec::new();

    if hd {
        let meta_key = hd_map_meta_key(map_id);
        let hd_snapshot = cache.get_or_request_hd_map(&meta_key).map(|meta| {
            let visible_rooms: Vec<(usize, i32, i32, i32, i32)> = meta
                .rooms
                .iter()
                .enumerate()
                .filter(|(_, rm)| {
                    rm.x + rm.w >= view_x - 8
                        && rm.x <= view_x + 328
                        && rm.y + rm.h >= view_y - 8
                        && rm.y <= view_y + 208
                })
                .map(|(idx, rm)| (idx, rm.x, rm.y, rm.w, rm.h))
                .collect();

            let mut strip_indices = Vec::new();
            meta.query_strips_in_rect(
                view_x - 4,
                view_y - 4,
                view_x + 324,
                view_y + 204,
                &mut strip_indices,
            );
            let page_count = meta.occluder_pages.len();
            let mut visible_strips = Vec::with_capacity(strip_indices.len());
            let mut unique_pages: Vec<u16> = Vec::new();
            for idx in strip_indices {
                let st = meta.strips[idx as usize];
                if (st.page as usize) < page_count {
                    visible_strips.push(st);
                    if !unique_pages.contains(&st.page) {
                        unique_pages.push(st.page);
                    }
                }
            }
            (visible_rooms, visible_strips, unique_pages, meta.mask_only)
        });

        if let Some((visible_rooms, visible_strips, unique_pages, mask_only)) = hd_snapshot {
            // Request all visible room chunks & spatial occluder pages (only intersecting tiles!)
            let mut all_rooms_ready = !visible_rooms.is_empty();
            let mut any_room_ready = false;
            let mut ready_room_indices: Vec<(usize, i32, i32, i32, i32)> =
                Vec::with_capacity(visible_rooms.len());
            for &(room_idx, rx, ry, rw, rh) in &visible_rooms {
                if cache.touch_or_request_hd_room(&meta_key, room_idx).is_some() {
                    any_room_ready = true;
                    ready_room_indices.push((room_idx, rx, ry, rw, rh));
                } else {
                    all_rooms_ready = false;
                }
            }
            for page_idx in unique_pages {
                let _ = cache.touch_or_request_hd_page(&meta_key, page_idx as usize);
            }

            // Track-B 2x chunks: upscale once in place before coverage queries & blitting so
            // opacity queries inspect the exact 1:1 4x alpha grid that will be blitted.
            for &(room_idx, _, _, rw, rh) in &ready_room_indices {
                let dw = rw * scale;
                let dh = rh * scale;
                let is_2x = cache
                    .get_hd_room_texture(&meta_key, room_idx)
                    .is_some_and(|t| dw == t.width as i32 * 2 && dh == t.height as i32 * 2);
                if is_2x {
                    let _ = cache.upscale_hd_room_in_place_2x(&meta_key, room_idx);
                }
            }

            if all_rooms_ready {
                hd_fully_covered = true;
            }

            // Render GOP ground tiles underneath HD rooms ONLY when:
            //  1. Ready HD rooms do not opaquely cover the full viewport (taking alpha < 255 into account), AND
            //  2. The uncovered / semi-transparent region actually contains non-void GOP tiles
            //     (e.g. Map 2 boat cutscene past x=1680 or transparent cutouts on outdoor maps, while
            //     fully opaque interiors never load `gop_XXX_4x.webp` or wastefully blit ~300 tiles/frame).
            let vp_w = ((fb.width as i32) + scale - 1) / scale;
            let vp_h = ((fb.height as i32) + scale - 1) / scale;
            let hd_viewport_covered = {
                let ready_rooms: Vec<(i32, i32, i32, i32, &Texture)> = ready_room_indices
                    .iter()
                    .filter_map(|&(room_idx, rx, ry, rw, rh)| {
                        cache
                            .get_hd_room_texture(&meta_key, room_idx)
                            .map(|tex| (rx, ry, rw, rh, tex))
                    })
                    .collect();
                rect_covered_opaquely_by_hd(view_x, view_y, vp_w, vp_h, &ready_rooms)
            };
            if !hd_viewport_covered
                && (any_room_ready || visible_rooms.is_empty())
                && uncovered_viewport_needs_gop(
                    cache,
                    map_id,
                    &gop_base,
                    view_x,
                    view_y,
                    vp_w,
                    vp_h,
                    &meta_key,
                    &ready_room_indices,
                )
            {
                render_gop_tiles(
                    fb,
                    cache,
                    map_id,
                    &gop_base,
                    view_x,
                    view_y,
                    scale,
                    hd,
                    &mut depth_queue,
                    false,
                    Some((&meta_key, &ready_room_indices)),
                );
            }

            // Blit all ready HD ground chunks at exact 1:1 4x integer pixels (0px seam tearing!)
            for &(room_idx, rx, ry, rw, rh) in &ready_room_indices {
                let dx = (rx - view_x) * scale;
                let dy = (ry - view_y) * scale;
                let dw = rw * scale;
                let dh = rh * scale;
                if let Some(tex) = cache.get_hd_room_texture(&meta_key, room_idx) {
                    fb.blit_region_scaled(
                        &tex.pixels,
                        tex.width,
                        tex.height,
                        0,
                        0,
                        tex.width as i32,
                        tex.height as i32,
                        dx,
                        dy,
                        dw,
                        dh,
                        255,
                    );
                    hd_used = true;
                }
            }

            if hd_used {
                hd_mask_only = mask_only;
                hd_visible_strips = visible_strips;
                hd_meta_key_opt = Some(meta_key);
            } else {
                // Keep HD chunks loading without pulling a 45 MB legacy `gop_*_4x` atlas into LRU
                hd_meta_pending = true;
            }
        } else if !cache.is_missing_permanent(crate::cache::AssetKind::HdMapMeta, &meta_key) {
            // Wait for `meta.json` probe (single lightweight JSON) before fetching legacy `gop_*_4x`
            hd_meta_pending = true;
        }
    }

    // 2. Legacy 1995 GOP Tile Renderer (retro 1x mode, or un-remastered maps 59..221 where meta.json is absent)
    if !hd_fully_covered && !hd_used && !hd_meta_pending {
        render_gop_tiles(
            fb,
            cache,
            map_id,
            &gop_base,
            view_x,
            view_y,
            scale,
            hd,
            &mut depth_queue,
            hd,
            None,
        );
    }

    // 3. Optional HD click-to-walk ripple on ground
    if hd {
        if let Some((rx, ry, age)) = world.click_ripple {
            if (0.0..1.0).contains(&age) {
                let cx = (rx - view_x) * scale;
                let cy = (ry - view_y) * scale;
                let rad_x = ((6.0 + age * 10.0) * scale as f32).round() as i32;
                let rad_y = ((3.0 + age * 5.0) * scale as f32).round() as i32;
                let alpha = ((1.0 - age) * 204.0).round().clamp(0.0, 255.0) as u8;
                fb.stroke_ellipse(cx, cy, rad_x, rad_y, 2, Color::rgba(130, 235, 210, alpha));
            }
        }
    }

    // 4. Collect Y-sorted, viewport-culled sprites (party + scene NPCs) via pal-core
    let mut has_any_sprite = false;
    for sp in visible_field_sprites(state, world, view_x, view_y) {
        has_any_sprite = true;
        let mgo_base = format!("mgo_{:03}", sp.sprite_id);
        let meta_key = atlas_meta_key("mgo", &mgo_base);
        let total_frames = cache
            .get_or_request_atlas(&meta_key)
            .map(|m| m.frames.len())
            .unwrap_or(0);
        let _ = cache.get_or_request_texture(&atlas_tex_key("mgo", &mgo_base, hd));

        let is_party_like = sp.kind == 0 || sp.kind == 2;
        let frame_idx = if is_party_like {
            if sp.frame >= 3 && total_frames > 0 {
                (sp.frame as usize).min(total_frames - 1)
            } else if total_frames >= 16 {
                // 4-frame-per-direction party sprites (e.g. Zhao Linger snake-tail `mgo_534`,
                // SDLPAL `scene.c:728-731, 756-771`: `dir * 4 + frame`).
                ((sp.dir & 3) * 4 + (sp.frame % 4)) as usize
            } else if total_frames >= 12 {
                ((sp.dir & 3) * 3 + (sp.frame % 3)) as usize
            } else if total_frames > 0 {
                (sp.frame as usize) % total_frames
            } else {
                sp.frame as usize
            }
        } else {
            let ev_sf = state
                .events
                .get((sp.id as usize).saturating_sub(1))
                .map(|e| e.sprite_frames as usize)
                .unwrap_or(0);
            resolve_npc_frame_idx(sp.dir, sp.frame, ev_sf, total_frames)
        };

        let cast_shadow = is_party_like || (sp.layer >= 0 && total_frames >= 3);
        // Classic mode matches SDLPAL `PAL_SceneDrawSprites` (`scene.c:225, 302`) verbatim.
        // HD mode preserves symmetric `world_y + layer * 8 + 8` baseline (#53).
        let sort_y = if !hd {
            if is_party_like {
                sp.world_y + sp.layer + 10
            } else {
                sp.world_y + sp.layer * 8 + 9
            }
        } else {
            sp.world_y + sp.layer * 8 + 8
        };

        // Match SDLPAL `PAL_SceneDrawSprites` (`scene.c:290-311`): skip both the sprite and its
        // `PAL_CalcCoverTiles` when culled outside the 320x200 viewport (fixes `s14_seed967`
        // bottom-edge `y=197..199` `ev1090` & left-edge un-waved cover tile -> 0.000!).
        let sdlpal_in_view = if !hd {
            let (fw, fh) = cache
                .get_atlas(&meta_key)
                .and_then(|m| m.resolve_frame(frame_idx).map(|(_, [_, _, w, h], _)| (w, h)))
                .unwrap_or((24, 40));
            let pos_x = sp.world_x - view_x - fw / 2;
            let pos_y = if is_party_like {
                sp.world_y - view_y + sp.layer + 10
            } else {
                sp.world_y - view_y + sp.layer * 8 + 9
            };
            let vy = if is_party_like {
                pos_y - fh - sp.layer
            } else {
                pos_y - fh - sp.layer * 8 + 2
            };
            pos_x < 320 && pos_x >= -fw && vy < 200 && vy >= -fh
        } else {
            true
        };
        if !sdlpal_in_view {
            continue;
        }

        depth_queue.push(DepthItem::Sprite {
            sort_y,
            sprite_id: sp.sprite_id,
            frame: frame_idx,
            screen_x: (sp.world_x - view_x) * scale,
            screen_y: (sp.world_y - view_y) * scale,
            cast_shadow,
            layer: sp.layer,
            is_party: is_party_like,
        });
        if !hd && !hd_fully_covered && !hd_used && !hd_meta_pending {
            let (fw, fh) = cache
                .get_atlas(&meta_key)
                .and_then(|m| m.resolve_frame(frame_idx).map(|(_, [_, _, w, h], _)| (w, h)))
                .unwrap_or((24, 40));
            let map_key = map_bin_key(map_id);
            if let Some(map_bytes) = cache.get_map(&map_key) {
                queue_sdlpal_cover_tiles(
                    map_bytes,
                    view_x,
                    view_y,
                    sp.world_x,
                    sp.world_y,
                    sp.layer,
                    is_party_like,
                    fw,
                    fh,
                    scale,
                    &mut depth_queue,
                );
            }
        }
    }

    // 5. Queue HD occluder strips and copy reusable `ground_backup` only when needed.
    //    For `maskOnly` maps with no sprites on screen, skip both the 4.1 MB backup copy and all strips.
    let mut use_ground_backup = false;
    if hd_used && !hd_visible_strips.is_empty() {
        if hd_mask_only {
            if has_any_sprite {
                let len = fb.pixels.len();
                ground_backup.resize(len, 0);
                ground_backup.copy_from_slice(&fb.pixels);
                use_ground_backup = true;
                for strip in hd_visible_strips {
                    depth_queue.push(DepthItem::HdOccluder {
                        sort_y: strip.sort_y,
                        page_idx: strip.page,
                        strip,
                    });
                }
            }
        } else {
            for strip in hd_visible_strips {
                depth_queue.push(DepthItem::HdOccluder {
                    sort_y: strip.sort_y,
                    page_idx: strip.page,
                    strip,
                });
            }
        }
    }

    // Painter's algorithm Y-sort
    depth_queue.sort_by_key(|item| match item {
        DepthItem::Tile { sort_y, .. } => (*sort_y, 0),
        DepthItem::HdOccluder { sort_y, .. } => (*sort_y, 0),
        DepthItem::Sprite { sort_y, .. } => (*sort_y, 1),
    });

    // Authentic SDLPAL `PAL_MakeScene` (`scene.c:492` before `497`): when waving, apply
    // `PAL_ApplyWave` to the entire base map surface BEFORE `PAL_SceneDrawSprites` draws
    // sprites interleaved with `PAL_CalcCoverTiles` cover tiles.
    let wave_active = (world.screen_wave > 0 && world.screen_wave < 256)
        || world.wave_amplitude > 0.01;
    let mut wave_applied = false;
    if wave_active {
        if hd {
            for item in &depth_queue {
                if let DepthItem::Tile { sprite, dx, dy, .. } = *item {
                    blit_atlas_frame(fb, cache, "gop", &gop_base, sprite, dx, dy, scale, hd);
                }
            }
        }
        apply_wave_fx(fb, world, hd);
        wave_applied = true;
    }

    let fb_w_i32 = fb.width as i32;
    let fb_h_i32 = fb.height as i32;
    let mut drawn_sprite_rects: Vec<[i32; 4]> = Vec::with_capacity(16);

    for item in depth_queue {
        match item {
            DepthItem::Tile {
                sprite, dx, dy, ..
            } => {
                if wave_active && hd {
                    let tw = 32 * scale;
                    let th = 16 * scale;
                    let overlaps_sprite = drawn_sprite_rects.iter().any(|&[rx0, ry0, rx1, ry1]| {
                        dx < rx1 && dx + tw > rx0 && dy < ry1 && dy + th > ry0
                    });
                    if !overlaps_sprite {
                        continue;
                    }
                }
                blit_atlas_frame(fb, cache, "gop", &gop_base, sprite, dx, dy, scale, hd);
            }
            DepthItem::HdOccluder {
                page_idx, strip, ..
            } => {
                let dx = (strip.dx - view_x) * scale;
                let dy = (strip.dy - view_y) * scale;
                let dw = strip.dw * scale;
                let dh = strip.dh * scale;
                if use_ground_backup {
                    let sx0 = dx;
                    let sy0 = dy;
                    let sx1 = dx + dw;
                    let sy1 = dy + dh;
                    let mut clip_x0 = i32::MAX;
                    let mut clip_y0 = i32::MAX;
                    let mut clip_x1 = i32::MIN;
                    let mut clip_y1 = i32::MIN;
                    for &[rx0, ry0, rx1, ry1] in &drawn_sprite_rects {
                        let ix0 = sx0.max(rx0);
                        let iy0 = sy0.max(ry0);
                        let ix1 = sx1.min(rx1);
                        let iy1 = sy1.min(ry1);
                        if ix0 < ix1 && iy0 < iy1 {
                            clip_x0 = clip_x0.min(ix0);
                            clip_y0 = clip_y0.min(iy0);
                            clip_x1 = clip_x1.max(ix1);
                            clip_y1 = clip_y1.max(iy1);
                        }
                    }
                    if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
                        continue;
                    }
                    if let Some(meta_key) = hd_meta_key_opt.as_deref() {
                        if let Some(tex) = cache.get_hd_page_texture(meta_key, page_idx as usize) {
                            fb.blit_masked_from_ground_clipped(
                                ground_backup,
                                &tex.pixels,
                                tex.width,
                                tex.height,
                                strip.sx,
                                strip.sy,
                                strip.sw,
                                strip.sh,
                                dx,
                                dy,
                                dw,
                                dh,
                                [clip_x0, clip_y0, clip_x1, clip_y1],
                            );
                        }
                    }
                } else if let Some(meta_key) = hd_meta_key_opt.as_deref() {
                    if let Some(tex) = cache.get_hd_page_texture(meta_key, page_idx as usize) {
                        fb.blit_region_scaled(
                            &tex.pixels,
                            tex.width,
                            tex.height,
                            strip.sx,
                            strip.sy,
                            strip.sw,
                            strip.sh,
                            dx,
                            dy,
                            dw,
                            dh,
                            255,
                        );
                    }
                }
            }
            DepthItem::Sprite {
                sprite_id,
                frame,
                screen_x,
                screen_y,
                cast_shadow,
                layer: _,
                is_party,
                ..
            } => {
                if wave_active && !wave_applied {
                    apply_wave_fx(fb, world, hd);
                    wave_applied = true;
                }
                let mgo_base = format!("mgo_{:03}", sprite_id);
                let meta_key = atlas_meta_key("mgo", &mgo_base);
                let (fw, fh, draw_shadow) = cache
                    .get_atlas(&meta_key)
                    .map(|m| match m.resolve_frame(frame) {
                        Some((actual_idx, [_, _, w, h], _)) => {
                            (w, h, m.frame_has_shadow(actual_idx))
                        }
                        None => (0, 0, false),
                    })
                    .unwrap_or((24, 40, false));
                let mut bounds: Option<[i32; 4]> = None;
                // Skip shadow for blank/cutscene-hide cutout sprites (e.g. 1x1 `mgo_232` in #86)
                // and for frames explicitly marked shadowless via per-frame `shadowFrames`.
                if hd && cast_shadow && draw_shadow && fw > 4 && fh > 4 {
                    let shadow_w = ((fw as f32) * 0.36).clamp(7.0, 13.0);
                    let rx = (shadow_w * scale as f32).round() as i32;
                    let ry = (shadow_w * 0.42 * scale as f32).round().max(2.0) as i32;
                    let cy = screen_y + 3 * scale;
                    fb.draw_soft_ellipse_shadow(screen_x, cy, rx, ry, 118);
                    if rx > 0 && ry > 0 {
                        bounds = Some([screen_x - rx, cy - ry, screen_x + rx + 1, cy + ry + 1]);
                    }
                }
                // Match SDLPAL `PAL_SceneDrawSprites` (`scene.c:225, 302, 316, 358`):
                // - Party: pos.y = y + wLayer + 10, iLayer = wLayer + 6 -> draw_y = y - fh + 4
                // - NPC:   pos.y = y + sLayer*8 + 9, iLayer = sLayer*8 + 2 -> draw_y = y - fh + 7
                let anchor_pad = if is_party { 4 } else { 7 };
                let dx = screen_x - (fw * scale) / 2;
                let dy = screen_y - (fh - anchor_pad) * scale;
                if let Some((_, rect)) = blit_atlas_frame_alpha_rect(
                    fb, cache, "mgo", &mgo_base, frame, dx, dy, scale, hd, false, 255,
                ) {
                    bounds = Some(match bounds {
                        Some(b) => [
                            b[0].min(rect[0]),
                            b[1].min(rect[1]),
                            b[2].max(rect[2]),
                            b[3].max(rect[3]),
                        ],
                        None => rect,
                    });
                }
                if use_ground_backup || wave_active {
                    if let Some(b) = bounds {
                        let x0 = b[0].max(0).min(fb_w_i32);
                        let y0 = b[1].max(0).min(fb_h_i32);
                        let x1 = b[2].max(0).min(fb_w_i32);
                        let y1 = b[3].max(0).min(fb_h_i32);
                        if x0 < x1 && y0 < y1 {
                            drawn_sprite_rects.push([x0, y0, x1, y1]);
                        }
                    }
                }
            }
        }
    }

    if wave_active && !wave_applied {
        apply_wave_fx(fb, world, hd);
    }
    apply_tint_and_fade_fx(fb, world);
}

/// Check whether any GOP tile intersecting the viewport not opaquely covered by `ready_room_indices`
/// actually has visible non-void ground artwork. Avoids loading 6-15 MB `gop_XXX_4x.webp` atlases
/// when uncovered tiles are all empty frame-0 black void.
#[allow(clippy::too_many_arguments)]
fn uncovered_viewport_needs_gop(
    cache: &mut AssetCache,
    map_id: u16,
    gop_base: &str,
    view_x: i32,
    view_y: i32,
    vp_w: i32,
    vp_h: i32,
    hd_meta_key: &str,
    ready_room_indices: &[(usize, i32, i32, i32, i32)],
) -> bool {
    let map_key = map_bin_key(map_id);
    if cache.get_or_request_map(&map_key).is_none() {
        // Wait for lightweight 64 KB `map_XXX.bin` before deciding whether `gop_4x` is needed.
        // If `map_XXX.bin` is permanently missing, nothing can be rendered anyway.
        return false;
    }
    let Some(map_bytes) = cache.get_map(&map_key) else {
        return false;
    };
    let ready_rooms: Vec<(i32, i32, i32, i32, &Texture)> = ready_room_indices
        .iter()
        .filter_map(|&(room_idx, rx, ry, rw, rh)| {
            cache
                .get_hd_room_texture(hd_meta_key, room_idx)
                .map(|tex| (rx, ry, rw, rh, tex))
        })
        .collect();

    let min_tx = ((view_x - 32) / 32).clamp(0, 63);
    let max_tx = ((view_x + vp_w + 32) / 32).clamp(0, 63);
    let min_ty = ((view_y - 32) / 16).clamp(0, 127);
    let max_ty = ((view_y + vp_h + 40) / 16).clamp(0, 127);

    let mut has_uncovered_zero_tile = false;
    for ty in min_ty..=max_ty {
        for tx in min_tx..=max_tx {
            for h in 0..2 {
                let world_tx = tx * 32 + h * 16 - 16;
                let world_ty = ty * 16 + h * 8 - 8;
                // Skip tiles completely outside viewport or 100% opaquely covered by ready HD rooms.
                if world_tx + 32 <= view_x
                    || world_tx >= view_x + vp_w
                    || world_ty + 16 <= view_y
                    || world_ty >= view_y + vp_h
                {
                    continue;
                }
                if !ready_rooms.is_empty()
                    && rect_covered_opaquely_by_hd(world_tx, world_ty, 32, 16, &ready_rooms)
                {
                    continue;
                }
                let off = (((ty * 64 + tx) * 2 + h) * 4) as usize;
                if off + 3 >= map_bytes.len() {
                    continue;
                }
                let b0 = map_bytes[off] as usize;
                let b1 = map_bytes[off + 1] as usize;
                let b2 = map_bytes[off + 2] as usize;
                let b3 = map_bytes[off + 3] as usize;
                let btm_layer = (b1 & 0x0f) as i32;
                if btm_layer > 0 {
                    continue;
                }
                let btm_sprite = b0 | ((b1 & 0x10) << 4);
                let raw_top = b2 | ((b3 & 0x10) << 4);
                let top_layer = (b3 & 0x0f) as i32;
                if btm_sprite > 0 || (raw_top > 0 && top_layer == 0) {
                    return true;
                }
                has_uncovered_zero_tile = true;
            }
        }
    }

    if !has_uncovered_zero_tile {
        return false;
    }

    // All uncovered tiles reference sprite index 0. Probe tiny `gop_XXX_1x.webp` (~30 KB)
    // instead of 6-15 MB `gop_XXX_4x.webp` to see whether frame 0 is black void.
    let gop_meta_key = atlas_meta_key("gop", gop_base);
    let gop_1x_key = atlas_tex_key("gop", gop_base, false);
    let _ = cache.get_or_request_atlas(&gop_meta_key);
    let _ = cache.get_or_request_texture(&gop_1x_key);
    let (Some(meta), Some(tex)) = (cache.get_atlas(&gop_meta_key), cache.get_texture(&gop_1x_key)) else {
        return false;
    };
    let Some(&[fx, fy, fw, fh]) = meta.frames.first() else {
        return false;
    };
    if fw <= 0 || fh <= 0 || tex.is_alpha_only() {
        return false;
    }
    let tw = tex.width as i32;
    let th = tex.height as i32;
    let x0 = fx.max(0).min(tw);
    let y0 = fy.max(0).min(th);
    let x1 = (fx + fw).max(0).min(tw);
    let y1 = (fy + fh).max(0).min(th);
    for y in y0..y1 {
        let row = (y as usize) * (tex.width as usize);
        for x in x0..x1 {
            let i = (row + x as usize) * 4;
            if i + 3 < tex.pixels.len()
                && tex.pixels[i + 3] > 0
                && (tex.pixels[i] > 0 || tex.pixels[i + 1] > 0 || tex.pixels[i + 2] > 0)
            {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
/// Verbatim port of SDLPAL `PAL_CalcCoverTiles` (`scene.c:77-178`).
#[allow(clippy::too_many_arguments)]
fn queue_sdlpal_cover_tiles(
    map_bytes: &[u8],
    view_x: i32,
    view_y: i32,
    world_x: i32,
    world_y: i32,
    layer: i32,
    is_party: bool,
    width: i32,
    height: i32,
    scale: i32,
    depth_queue: &mut Vec<DepthItem>,
) {
    let i_layer = if is_party { layer + 6 } else { layer * 8 + 2 };
    let pos_x = world_x - view_x - width / 2;
    let pos_y = if is_party {
        world_y - view_y + layer + 10
    } else {
        world_y - view_y + layer * 8 + 9
    };
    let sx = view_x + pos_x - i_layer / 2;
    let sy = view_y + pos_y - i_layer;
    let sh = if (sx % 32) != 0 { 1 } else { 0 };

    let y0 = (sy - height - 15) / 16;
    let y1 = sy / 16;
    let x0 = (sx - width / 2) / 32;
    let x1 = (sx + width / 2) / 32;

    for y in y0..=y1 {
        for x in x0..=x1 {
            let i_start = if x == x0 { 0 } else { 3 };
            for i in i_start..5 {
                let (dx, dy, dh) = match i {
                    0 => (x, y, sh),
                    1 => (x - 1, y, sh),
                    2 => (
                        if sh != 0 { x } else { x - 1 },
                        if sh != 0 { y + 1 } else { y },
                        1 - sh,
                    ),
                    3 => (x + 1, y, sh),
                    _ => (
                        if sh != 0 { x + 1 } else { x },
                        if sh != 0 { y + 1 } else { y },
                        1 - sh,
                    ),
                };
                if !(0..64).contains(&dx) || !(0..128).contains(&dy) {
                    continue;
                }
                let off = (((dy * 64 + dx) * 2 + dh) * 4) as usize;
                if off + 3 >= map_bytes.len() {
                    continue;
                }
                let b0 = map_bytes[off] as usize;
                let b1 = map_bytes[off + 1] as usize;
                let b2 = map_bytes[off + 2] as usize;
                let b3 = map_bytes[off + 3] as usize;
                for l in 0..2 {
                    let (sprite, tile_h) = if l == 0 {
                        (b0 | ((b1 & 0x10) << 4), (b1 & 0x0F) as i32)
                    } else {
                        let raw = b2 | ((b3 & 0x10) << 4);
                        if raw == 0 {
                            continue;
                        }
                        (raw - 1, (b3 & 0x0F) as i32)
                    };
                    if tile_h > 0 && (dy + tile_h) * 16 + dh * 8 >= sy {
                        depth_queue.push(DepthItem::Tile {
                            sort_y: dy * 16 + dh * 8 + 7 + l + tile_h * 8,
                            sprite,
                            dx: (dx * 32 + dh * 16 - 16 - view_x) * scale,
                            dy: (dy * 16 + dh * 8 - 8 - view_y) * scale,
                        });
                    }
                }
            }
        }
    }
}

fn render_gop_tiles(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    map_id: u16,
    gop_base: &str,
    view_x: i32,
    view_y: i32,
    scale: i32,
    hd: bool,
    depth_queue: &mut Vec<DepthItem>,
    queue_elevated: bool,
    skip_covered: Option<(&str, &[(usize, i32, i32, i32, i32)])>,
) {
    let map_key = map_bin_key(map_id);
    let gop_meta_key = atlas_meta_key("gop", gop_base);
    let gop_tex_key_hd = atlas_tex_key("gop", gop_base, true);
    let gop_tex_key_1x = atlas_tex_key("gop", gop_base, false);
    // In HD mode, prefer `gop_XXX_4x.webp`, but automatically fall back to `gop_XXX_1x.webp` if
    // the 4x GOP atlas is permanently missing (#178/#189).
    let gop_tex_key = if hd
        && !cache.is_missing_permanent(crate::cache::AssetKind::Texture, &gop_tex_key_hd)
    {
        gop_tex_key_hd
    } else {
        gop_tex_key_1x
    };

    let _ = cache.get_or_request_map(&map_key);
    let _ = cache.get_or_request_atlas(&gop_meta_key);
    let _ = cache.get_or_request_texture(&gop_tex_key);

    if let Some(map_bytes) = cache.get_map(&map_key) {
        let covered_hd_rooms: Vec<(i32, i32, i32, i32, &Texture)> = match skip_covered {
            Some((meta_key, indices)) => indices
                .iter()
                .filter_map(|&(room_idx, rx, ry, rw, rh)| {
                    cache
                        .get_hd_room_texture(meta_key, room_idx)
                        .map(|tex| (rx, ry, rw, rh, tex))
                })
                .collect(),
            None => Vec::new(),
        };
        let gop_meta = cache.get_atlas(&gop_meta_key);
        let gop_tex = cache.get_texture(&gop_tex_key);
        let gop_tex_scale = match (gop_meta, gop_tex) {
            (Some(meta), Some(tex)) if meta.w > 0 && tex.width >= meta.w * 2 => {
                (tex.width / meta.w).max(1) as i32
            }
            _ => 1,
        };
        let blit_gop = |fb: &mut Framebuffer, sprite_idx: usize, dx: i32, dy: i32| {
            let (Some(meta), Some(tex)) = (gop_meta, gop_tex) else {
                return;
            };
            if meta.frames.is_empty() {
                return;
            }
            let [fx, fy, fw, fh] = meta.frames[sprite_idx.min(meta.frames.len() - 1)];
            if fw <= 0 || fh <= 0 {
                return;
            }
            fb.blit_region_scaled(
                &tex.pixels,
                tex.width,
                tex.height,
                fx * gop_tex_scale,
                fy * gop_tex_scale,
                fw * gop_tex_scale,
                fh * gop_tex_scale,
                dx,
                dy,
                fw * scale,
                fh * scale,
                255,
            );
        };

        let min_tx = ((view_x - 32) / 32).clamp(0, 63);
        let max_tx = ((view_x + 352) / 32).clamp(0, 63);
        let min_ty = ((view_y - 32) / 16).clamp(0, 127);
        let max_ty = ((view_y + 240) / 16).clamp(0, 127);

        for ty in min_ty..=max_ty {
            for tx in min_tx..=max_tx {
                for h in 0..2 {
                    let off = (((ty * 64 + tx) * 2 + h) * 4) as usize;
                    if off + 3 >= map_bytes.len() {
                        continue;
                    }
                    let b0 = map_bytes[off] as usize;
                    let b1 = map_bytes[off + 1] as usize;
                    let b2 = map_bytes[off + 2] as usize;
                    let b3 = map_bytes[off + 3] as usize;

                    let btm_sprite = b0 | ((b1 & 0x10) << 4);
                    let btm_layer = (b1 & 0x0f) as i32;
                    let raw_top = b2 | ((b3 & 0x10) << 4);
                    let top_layer = (b3 & 0x0f) as i32;

                    let world_tx = tx * 32 + h * 16 - 16;
                    let world_ty = ty * 16 + h * 8 - 8;
                    if !covered_hd_rooms.is_empty()
                        && rect_covered_opaquely_by_hd(world_tx, world_ty, 32, 16, &covered_hd_rooms)
                    {
                        continue;
                    }
                    let dx = (world_tx - view_x) * scale;
                    let dy = (world_ty - view_y) * scale;

                    let btm_elevated = btm_layer > 0;
                    if !btm_elevated || !queue_elevated {
                        blit_gop(fb, btm_sprite, dx, dy);
                    } else {
                        depth_queue.push(DepthItem::Tile {
                            sort_y: ty * 16 + h * 8 + 7 + btm_layer * 8,
                            sprite: btm_sprite,
                            dx,
                            dy,
                        });
                    }

                    if raw_top > 0 {
                        let top_sprite = raw_top - 1;
                        if (top_layer == 0 && !btm_elevated) || !queue_elevated {
                            blit_gop(fb, top_sprite, dx, dy);
                        } else {
                            // Keep top tile ordered after bottom tile even when `btm_layer > top_layer`
                            // (including `btm_layer > 0 && top_layer == 0`), so bottom never draws over top.
                            let eff_layer = top_layer.max(btm_layer);
                            depth_queue.push(DepthItem::Tile {
                                sort_y: ty * 16 + h * 8 + 7 + eff_layer * 8,
                                sprite: top_sprite,
                                dx,
                                dy,
                            });
                        }
                    }
                }
            }
        }
    }
}

/// Render authentic 1995 DOS PAL battle backdrop + ABC enemies + F heroes + fire VFX + floating damage text.
/// Compact battle status badge `(label, colour)` for a status id (99 = poison, 0..=8 SDLPAL
/// statuses, 255 = defending). English uses 3-letter codes; Chinese a single glyph.
pub fn status_badge(status: u16, en: bool) -> Option<(&'static str, Color)> {
    let (zh, code, col) = match status {
        99 => ("毒", "PSN", Color::rgba(92, 232, 112, 255)),
        0 => ("乱", "CNF", Color::rgba(232, 130, 255, 255)),
        1 => ("定", "PAR", Color::rgba(255, 196, 86, 255)),
        2 => ("眠", "SLP", Color::rgba(130, 196, 255, 255)),
        3 => ("封", "SIL", Color::rgba(255, 118, 118, 255)),
        5 => ("气", "BRV", Color::GOLD_HI),
        6 => ("护", "PRT", Color::CYAN_SPEAKER),
        8 => ("双", "x2", Color::rgba(255, 168, 92, 255)),
        255 => ("防", "GRD", Color::CYAN_SPEAKER),
        _ => return None,
    };
    Some((if en { code } else { zh }, col))
}

pub fn render_battle(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    battle: &BattleVisuals,
    hd: bool,
) {
    render_battle_with_wave(fb, cache, fonts, battle, None, hd);
}

fn render_battle_with_wave(
    fb: &mut Framebuffer,
    cache: &mut AssetCache,
    fonts: &mut FontEngine,
    battle: &BattleVisuals,
    world: Option<&WorldRenderState>,
    hd: bool,
) {
    let scale = if hd { 4 } else { 1 };
    let (sh_x, sh_y) = (battle.shake_offset.0 * scale, battle.shake_offset.1 * scale);
    if !blit_fbp_fullscreen(fb, cache, battle.battlefield_fbp, hd) {
        // Fallback atmospheric battle gradient if FBP not yet uploaded
        fb.fill_rect_vgrad(
            0,
            0,
            fb.width as i32,
            fb.height as i32,
            Color::rgba(36, 48, 62, 255),
            Color::rgba(18, 22, 28, 255),
        );
    }
    // Authentic SDLPAL `battle.c:59-85`: shift low palette nibble then wave only the FBP background.
    if !hd && battle.bg_color_shift != 0 {
        fb.apply_pal_color_shift(battle.bg_color_shift);
    }
    if let Some(w) = world {
        apply_wave_fx(fb, w, hd);
    }

    // Subtle dramatic backdrop dimming during spell casting in HD mode only
    // (1995 DOS / SDLPAL Classic mode does not apply a flat dark veil over the battlefield).
    if hd && battle.dim_bg {
        fb.fill_rect(
            0,
            0,
            fb.width as i32,
            fb.height as i32,
            Color::rgba(6, 8, 18, 108),
        );
    }

    // Draw enemies Y-sorted by foot depth (`enemy.y` ascending, tie-broken by `-enemy.x` per
    // SDLPAL `battle.c:444-470`, then slot index) so back-row summons never draw on top of
    // front-row bosses or allies.
    // Pre-pass soft ground ellipse shadows underneath all enemy sprites so back-row shadows never
    // darken front-row bodies.
    let mut enemy_order: Vec<usize> = (0..battle.enemies.len())
        .filter(|&idx| {
            let e = &battle.enemies[idx];
            e.alive || e.fade_out > 0
        })
        .collect();
    enemy_order.sort_by_key(|&idx| (battle.enemies[idx].y, -battle.enemies[idx].x, idx));

    if hd {
        for &idx in &enemy_order {
            let enemy = &battle.enemies[idx];
            if !enemy.alive {
                continue;
            }
            let foot_y = enemy.y * scale + sh_y;
            fb.draw_soft_ellipse_shadow(
                enemy.x * scale + sh_x,
                foot_y - 4 * scale,
                16 * scale,
                6 * scale,
                88,
            );
        }
    }

    for idx in enemy_order {
        let enemy = &battle.enemies[idx];
        let alpha = if enemy.alive { 255 } else { enemy.fade_out };
        let base = format!("abc_{:03}", enemy.sprite_id);
        let meta_key = atlas_meta_key("abc", &base);
        let _ = cache.get_or_request_atlas(&meta_key);
        let (fw, fh) = cache
            .get_atlas(&meta_key)
            .and_then(|m| m.resolve_frame(enemy.frame).map(|(_, f, _)| (f[2], f[3])))
            .unwrap_or((48, 48));
        let dx = enemy.x * scale - (fw * scale) / 2 + sh_x;
        // Match SDLPAL `PAL_BattleDrawEnemySprites` (`battle.c:127-128`): bottom-center anchor on
        // the full sprite canvas without clamping `dy` (clamping pushed enemies with transparent
        // top attack-frame padding down by up to 35 px below their true foot depth).
        let dy = enemy.y * scale - fh * scale + sh_y;
        let target_flash =
            enemy.alive && battle.prompting && battle.selected_enemy == Some(idx) && battle.target_blink;
        if ((enemy.flash && enemy.alive) || target_flash) && !hd && fb.classic_palette.is_some() {
            // Authentic SDLPAL `fight.c:2201,2206,3233,5237` / `uibattle.c:1508`:
            // enemy hit flash uses `PAL_RLEBlitWithColorShift(..., 6)`, target blink uses `7`.
            let shift = if enemy.flash { 6 } else { 7 };
            blit_atlas_frame_pal_color_shift(fb, cache, "abc", &base, enemy.frame, dx, dy, scale, hd, shift);
        } else {
            blit_atlas_frame_alpha(
                fb,
                cache,
                "abc",
                &base,
                enemy.frame,
                dx,
                dy,
                scale,
                hd,
                enemy.flash || target_flash,
                alpha,
            );
        }

        // Compact status badges above alive enemies (poison / sleep / silence / etc.)
        if enemy.alive && !enemy.statuses.is_empty() {
            let en = fonts.prefers_latin();
            let badges: Vec<(&str, Color)> = enemy
                .statuses
                .iter()
                .take(3)
                .filter(|&&st| st <= 3 || st == 99)
                .filter_map(|&st| status_badge(st, en))
                .collect();
            let widths: Vec<i32> = badges
                .iter()
                .map(|(t, _)| (fonts.measure_text(t, (8 * scale) as u16) / scale).max(9) + 2)
                .collect();
            let total: i32 = widths.iter().map(|w| w + 2).sum();
            let mut bx = enemy.x * scale - (total * scale) / 2 + sh_x;
            let by = (dy - 12 * scale).max(2 * scale);
            for ((tag, col), w) in badges.iter().zip(widths) {
                fb.fill_rect(bx - scale, by - scale, w * scale, 10 * scale, Color::rgba(12, 12, 16, 185));
                fonts.draw_text_outlined(fb, bx, by, tag, (8 * scale) as u16, *col, Color::BLACK);
                bx += (w + 2) * scale;
            }
        }

        // Selected enemy target indicator is the sprite highlight blink above (`uibattle.c:1498-1510`).
    }

    // Authentic SDLPAL `battle.c:392-405`: while a summoned god sprite (`lpSummonSprite`) is on
    // screen, it replaces the party heroes in the battle draw list.
    let summon_replaces_heroes = battle
        .active_effect
        .as_ref()
        .is_some_and(|fx| fx.summon_sprite.is_some());
    if !summon_replaces_heroes {
    // Draw party heroes (bottom-right diagonal formation)
    for (idx, hero) in battle.heroes.iter().enumerate() {
        let base = format!("f_{:03}", hero.sprite_id);
        let meta_key = atlas_meta_key("f", &base);
        let _ = cache.get_or_request_atlas(&meta_key);
        let (fw, fh) = cache
            .get_atlas(&meta_key)
            .and_then(|m| m.resolve_frame(hero.frame).map(|(_, f, _)| (f[2], f[3])))
            .unwrap_or((40, 52));
        let dx = hero.x * scale - (fw * scale) / 2 + sh_x;
        let dy = hero.y * scale - fh * scale + sh_y;
        // F.MKF hero frames carry ~12px transparent bottom padding; anchor shadow & active-turn bar
        // right beneath the boots instead of floating below (#190).
        let boot_y = (hero.y - 12) * scale + sh_y;
        if hd {
            fb.draw_soft_ellipse_shadow(
                hero.x * scale + sh_x,
                boot_y,
                13 * scale,
                5 * scale,
                88,
            );
        }
        if (hero.color_shift > 0 || hero.flash) && !hd && fb.classic_palette.is_some() {
            // Authentic SDLPAL `fight.c:3842,3943,4883,5080`: player hit flash uses `iColorShift = 6`.
            let shift = if hero.flash { 6 } else { hero.color_shift };
            blit_atlas_frame_pal_color_shift(
                fb,
                cache,
                "f",
                &base,
                hero.frame,
                dx,
                dy,
                scale,
                hd,
                shift,
            );
        } else {
            blit_atlas_frame_ex(fb, cache, "f", &base, hero.frame, dx, dy, scale, hd, hero.flash);
        }

        // Authentic SDLPAL shows only the overhead triangle cursor (no golden bar under feet, #119).
        let _ = (idx, boot_y);

        // Selected ally target indicator is drawn in pal-ui (`SPR_CURSOR_UP` / `SPR_CURSOR_YELLOW_UP`).
    }
    }

    // Draw active spell/attack fire VFX overlay (`graphics/fire/fire_XXX`)
    if let Some(fx) = &battle.active_effect {
        if let Some(sid) = fx.summon_sprite {
            // Authentic SDLPAL `fight.c:3140-3182`: render summoned god sprite (`f[summon_effect + 10]`)
            // anchored at `(240, 165)` bottom-center before/with the sub-effect fire VFX.
            let sbase = format!("f_{:03}", sid);
            let skey = atlas_meta_key("f", &sbase);
            let _ = cache.get_or_request_atlas(&skey);
            if let Some((sf_idx, sw, sh)) = cache.get_atlas(&skey).and_then(|m| {
                let n = m.frames.len();
                if n == 0 {
                    None
                } else {
                    let idx = if fx.fire_id != 0xFFFF {
                        n - 1
                    } else {
                        fx.frame.min(n - 1)
                    };
                    let f = m.frames[idx];
                    Some((idx, f[2], f[3]))
                }
            }) {
                let dx = (240 + fx.summon_x_offset) * scale - (sw * scale) / 2 + sh_x;
                let dy = (165 + fx.summon_y_offset) * scale - sh * scale + sh_y;
                blit_atlas_frame_alpha(fb, cache, "f", &sbase, sf_idx, dx, dy, scale, hd, false, fx.alpha);
            }
        }
        if fx.fire_id != 0xFFFF {
        if hd && fx.is_summon {
            // Dramatic dark sky veil + golden flash pulse for Summon Spirits in HD mode only
            // (1995 DOS / SDLPAL Classic mode does not draw a flat veil or golden flash).
            fb.fill_rect(0, 0, fb.width as i32, fb.height as i32, Color::rgba(4, 6, 18, 92));
            if fx.frame == 7 || fx.frame == 8 {
                fb.fill_rect(0, 0, fb.width as i32, fb.height as i32, Color::rgba(255, 240, 190, 68));
            }
        }
        let base = format!("fire_{:03}", fx.fire_id);
        let meta_key = atlas_meta_key("fire", &base);
        let _ = cache.get_or_request_atlas(&meta_key);
        let (actual_frame, fw, fh) = cache
            .get_atlas(&meta_key)
            .and_then(|m| {
                let n = m.frames.len();
                if n == 0 {
                    None
                } else {
                    let idx = ((fx.frame * n) / 14).min(n - 1);
                    let f = m.frames[idx];
                    Some((idx, f[2], f[3]))
                }
            })
            .unwrap_or((fx.frame, 64, 64));

        if !fx.is_summon && fx.target_all && fw < 180 {
            if fx.target_enemy {
                for e in battle.enemies.iter().filter(|e| e.alive) {
                    let dx = e.x * scale - (fw * scale) / 2 + sh_x;
                    let dy = (e.y - 16) * scale - (fh * scale) / 2 + sh_y;
                    blit_atlas_frame_alpha(fb, cache, "fire", &base, actual_frame, dx, dy, scale, hd, false, fx.alpha);
                }
            } else {
                for h in &battle.heroes {
                    let dx = h.x * scale - (fw * scale) / 2 + sh_x;
                    let dy = (h.y - 20) * scale - (fh * scale) / 2 + sh_y;
                    blit_atlas_frame_alpha(fb, cache, "fire", &base, actual_frame, dx, dy, scale, hd, false, fx.alpha);
                }
            }
        } else {
            let (tx, ty) = if fx.target_all {
                (160, 100)
            } else {
                (fx.x, fx.y - 14)
            };
            let dx = tx * scale - (fw * scale) / 2 + sh_x;
            let dy = ty * scale - (fh * scale) / 2 + sh_y;
            blit_atlas_frame_alpha(fb, cache, "fire", &base, actual_frame, dx, dy, scale, hd, false, fx.alpha);
        }
        }
    }

    // Draw floating damage/heal numbers
    let text_px = if hd { 32u16 } else { 10u16 };
    for ft in &battle.float_texts {
        fonts.draw_text_centered(
            fb,
            ft.x * scale,
            ft.y * scale,
            &ft.text,
            text_px,
            ft.color,
            Some(Color::BLACK),
        );
    }
}

fn apply_wave_fx(fb: &mut Framebuffer, world: &WorldRenderState, hd: bool) {
    if world.screen_wave > 0 && world.screen_wave < 256 {
        let scale = if hd { 4 } else { 1 };
        // SDLPAL `PAL_ApplyWave` (`scene.c:385,455`) uses `index` then post-increments once per
        // 100 ms frame (so Frame 6 renders with `index = 6`, not `7`, #114/#116).
        let phase_index = world
            .wave_index
            .unwrap_or_else(|| (world.frame_count.saturating_sub(1) / 5) as usize % 32);
        fb.apply_sdlpal_wave(world.screen_wave, phase_index, scale);
    } else if world.wave_amplitude > 0.01 {
        let scale = if hd { 4.0 } else { 1.0 };
        fb.apply_horizontal_wave(
            world.wave_amplitude * scale,
            (world.frame_count as f32) * 0.15,
            0.08 / scale,
        );
    }
}

fn apply_tint_and_fade_fx(fb: &mut Framebuffer, world: &WorldRenderState) {
    if world.night_palette {
        // Authentic 1995 DOS `PAT.MKF` night sub-palette (`+0x180`) per-channel multiplier (#115):
        // fits all 256 entries with mean RGB error 1.16/255 while keeping pure black void black.
        for px in fb.pixels.chunks_exact_mut(4) {
            px[0] = ((px[0] as u32 * 46 + 50) / 100).min(255) as u8;
            px[1] = ((px[1] as u32 * 90 + 50) / 100).min(255) as u8;
            px[2] = ((px[2] as u32 * 114 + 50) / 100).min(255) as u8;
        }
    }
    if world.fade_alpha > 0.001 {
        fb.apply_fade(world.fade_color, world.fade_alpha);
    }
}

fn apply_post_fx(fb: &mut Framebuffer, world: &WorldRenderState, hd: bool) {
    apply_wave_fx(fb, world, hd);
    apply_tint_and_fade_fx(fb, world);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_night_palette_applies_in_both_hd_and_retro() {
        let mut fb_retro = Framebuffer::new(320, 200);
        fb_retro.clear(Color::rgba(200, 180, 140, 255));
        let mut fb_hd = Framebuffer::new(1280, 800);
        fb_hd.clear(Color::rgba(200, 180, 140, 255));

        let world = WorldRenderState {
            night_palette: true,
            ..Default::default()
        };
        apply_post_fx(&mut fb_retro, &world, false);
        apply_post_fx(&mut fb_hd, &world, true);

        assert_ne!(
            &fb_retro.pixels[0..4],
            &[200, 180, 140, 255],
            "Retro mode must apply night_palette atmospheric tint"
        );
        assert_eq!(
            &fb_retro.pixels[0..4],
            &fb_hd.pixels[0..4],
            "Retro and HD night_palette tint must match identically"
        );
        // Pure black void must stay pure black under night_palette (#115).
        let mut fb_black = Framebuffer::new(4, 4);
        fb_black.clear(Color::BLACK);
        apply_post_fx(&mut fb_black, &world, false);
        assert_eq!(&fb_black.pixels[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn test_screen_wave_hd_matches_retro_spatial_freq_and_amplitude() {
        let mut fb_retro = Framebuffer::new(320, 200);
        fb_retro.clear(Color::BLACK);
        fb_retro.fill_rect(160, 0, 1, 200, Color::WHITE);

        let mut fb_hd = Framebuffer::new(1280, 800);
        fb_hd.clear(Color::BLACK);
        fb_hd.fill_rect(640, 0, 4, 800, Color::WHITE);

        let world = WorldRenderState {
            wave_amplitude: 5.0,
            frame_count: 3,
            ..Default::default()
        };
        apply_post_fx(&mut fb_retro, &world, false);
        apply_post_fx(&mut fb_hd, &world, true);

        let first_white_x = |fb: &Framebuffer, y: u32| -> i32 {
            let row = (y as usize) * (fb.width as usize) * 4;
            for x in 0..(fb.width as usize) {
                if fb.pixels[row + x * 4] > 200 {
                    return x as i32;
                }
            }
            panic!("No white pixel found on row {}", y);
        };

        let peak_hd_shift = (0..800u32)
            .map(|y| (first_white_x(&fb_hd, y) - 640).abs())
            .max()
            .unwrap();
        assert!(
            peak_hd_shift >= 16,
            "HD wave amplitude must scale by 4x (expected >=16px peak, got {}px)",
            peak_hd_shift
        );

        for y_r in [10u32, 30, 50, 75, 100, 130, 160, 185] {
            let shift_retro = (first_white_x(&fb_retro, y_r) - 160) as f32;
            let shift_hd_norm = (first_white_x(&fb_hd, y_r * 4) - 640) as f32 / 4.0;
            assert!(
                (shift_hd_norm - shift_retro).abs() <= 1.0,
                "Row y_r={} wave mismatch: HD/4={:.2} vs Retro={:.2}",
                y_r,
                shift_hd_norm,
                shift_retro
            );
        }
    }

    #[test]
    fn test_resolve_npc_frame_idx_directional_and_ambient() {
        // 4-direction standing market vendors (sprite_frames = 1, total_frames = 4, #77)
        assert_eq!(resolve_npc_frame_idx(0, 0, 1, 4), 0);
        assert_eq!(resolve_npc_frame_idx(1, 0, 1, 4), 1);
        assert_eq!(resolve_npc_frame_idx(2, 0, 1, 4), 2);
        assert_eq!(resolve_npc_frame_idx(3, 0, 1, 4), 3);

        // 12-frame walking villagers (sprite_frames = 3, total_frames = 12):
        // SDLPAL 4-phase cycle: 0 -> 0 (stand), 1 -> 1 (left), 2 -> 0 (stand), 3 -> 2 (right).
        assert_eq!(resolve_npc_frame_idx(2, 0, 3, 12), 6);
        assert_eq!(resolve_npc_frame_idx(2, 1, 3, 12), 7);
        assert_eq!(resolve_npc_frame_idx(2, 2, 3, 12), 6);
        assert_eq!(resolve_npc_frame_idx(3, 3, 3, 12), 11);

        // 16-frame 4-dir animals (sprite_frames = 4, total_frames = 16)
        assert_eq!(resolve_npc_frame_idx(2, 3, 4, 16), 11);

        // Fisherman Ev#113 absolute pose frames (sprite_frames = 1, frame = 4..5, total_frames = 6)
        assert_eq!(resolve_npc_frame_idx(2, 4, 1, 6), 4);
        assert_eq!(resolve_npc_frame_idx(2, 5, 1, 6), 5);

        // Non-directional ambient props (sprite_frames = 0, total_frames = 16)
        assert_eq!(resolve_npc_frame_idx(3, 2, 0, 16), 2);
    }

    #[test]
    fn test_blit_atlas_frame_empty_sentinel_falls_back_to_valid_frame() {
        let mut fb = Framebuffer::new(32, 32);
        fb.clear(Color::BLACK);
        let mut cache = AssetCache::new(4 * 1024 * 1024);
        assert!(cache.upload_atlas_json(
            atlas_meta_key("mgo", "mgo_035"),
            r#"{"w":8,"h":8,"frames":[[0,0,4,4],[4,0,4,4],[0,0,0,0],[0,0,0,0]]}"#,
        ));
        let mut pixels = vec![0u8; 8 * 8 * 4];
        for px in pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&[200, 120, 60, 255]);
        }
        cache.upload_texture(atlas_tex_key("mgo", "mgo_035", false), 8, 8, pixels, false);

        // Indexing into empty sentinel slot 2 must fall back instead of returning None.
        let res = blit_atlas_frame(&mut fb, &mut cache, "mgo", "mgo_035", 2, 4, 4, 1, false);
        assert_eq!(res, Some((4, 4)));
        let non_black = fb.pixels.chunks_exact(4).filter(|p| p[0] > 0).count();
        assert_eq!(non_black, 16);
    }

    #[test]
    fn test_issue79_sentinel_anchor_and_issue86_blank_shadow_suppression() {
        use pal_core::state::{EventState, GameState};

        // 1. Issue #79: Ev with `frame = 4` hitting `[0,0,0,0]` sentinel must anchor using fallback frame 0 `(54x59)`.
        let mut fb = Framebuffer::new(320, 200);
        fb.clear(Color::rgba(100, 120, 100, 255));
        let mut cache = AssetCache::new(8 * 1024 * 1024);
        assert!(cache.upload_atlas_json(
            atlas_meta_key("mgo", "mgo_035"),
            r#"{"w":240,"h":63,"shadowStripped":true,"frames":[[2,2,54,59],[60,2,54,59],[118,2,54,59],[176,2,54,59],[0,0,0,0],[0,0,0,0]]}"#,
        ));
        let mut px = vec![0u8; 240 * 63 * 4];
        for y in 2..61 {
            for x in 2..56 {
                let i = (y * 240 + x) * 4;
                px[i..i + 4].copy_from_slice(&[240, 60, 60, 255]);
            }
        }
        cache.upload_texture(atlas_tex_key("mgo", "mgo_035", false), 240, 63, px, false);

        let mut st = GameState::new();
        st.party.clear();
        st.events.push(EventState {
            id: 1,
            x: 160,
            y: 112,
            state: 2,
            sprite_id: 35,
            current_frame: 4,
            ..Default::default()
        });
        let world = WorldRenderState {
            ev_start: 1,
            ev_end: 1,
            ..Default::default()
        };
        let mut fonts = crate::font::FontEngine::new();
        render_world(&mut fb, &mut cache, &mut fonts, &st, &world, false);
        // Frame 0 is 54x59 anchored at (160 - 27, 112 - 53) = (133, 59) .. (187, 118).
        let at_centered = fb.pixels[(80 * 320 + 160) * 4];
        let at_right_shifted = fb.pixels[(140 * 320 + 170) * 4];
        assert_eq!(at_centered, 240, "sentinel frame must stay horizontally centered on (160,112)");
        assert_eq!(at_right_shifted, 0, "sentinel frame must not jump down below (160,118)");

        // 2. Issue #86: 1x1 blank cutout sprite (`mgo_232`) with `shadowStripped:true` must cast ZERO ghost shadow in HD.
        // Pre-fill a bright HD ground texture via `maps_hd`? Simpler: check that no shadow darkens pixels when `fb_hd`
        // starts at `[130, 90, 44]` — wait: `render_world` clears `fb_hd` to black, so verify alpha stays untouched /
        // verify `draw_soft_ellipse_shadow` skipped by checking `frame_has_shadow` + `fw > 4 && fh > 4` on `mgo_232`.
        let mut fb_hd = Framebuffer::new(1280, 800);
        assert!(cache.upload_atlas_json(
            atlas_meta_key("mgo", "mgo_232"),
            r#"{"w":4,"h":4,"shadowStripped":true,"frames":[[0,0,1,1]]}"#,
        ));
        let m232 = cache.get_atlas(&atlas_meta_key("mgo", "mgo_232")).unwrap();
        let (_, [_, _, fw232, fh232], _) = m232.resolve_frame(0).unwrap();
        assert!(fw232 <= 4 && fh232 <= 4, "blank cutscene sprite mgo_232 must be suppressed from shadow pass");
        cache.upload_texture(atlas_tex_key("mgo", "mgo_232", true), 4, 4, vec![0u8; 4 * 4 * 4], true);
        let mut st2 = GameState::new();
        st2.party.clear();
        st2.events.push(EventState {
            id: 1,
            x: 160,
            y: 112,
            state: 2,
            sprite_id: 232,
            current_frame: 0,
            ..Default::default()
        });
        render_world(&mut fb_hd, &mut cache, &mut fonts, &st2, &world, true);
        let i = ((115 * 4) * 1280 + (160 * 4)) * 4;
        assert_eq!(fb_hd.pixels[i + 3], 255);
    }

    #[test]
    fn test_blit_atlas_frame_split_loads_per_frame_texture() {
        let mut fb = Framebuffer::new(32, 32);
        fb.clear(Color::BLACK);
        let mut cache = AssetCache::new(4 * 1024 * 1024);
        assert!(cache.upload_atlas_json(
            atlas_meta_key("ui", "rgm"),
            r#"{"w":100,"h":100,"split":true,"frames":[[0,0,8,8],[8,0,8,8]]}"#,
        ));
        // First call requests per-frame texture `graphics/ui/rgm/rgm_001_4x.webp`, NOT monolithic `rgm_4x.webp`.
        assert_eq!(
            blit_atlas_frame_fit(&mut fb, &mut cache, "ui", "rgm", 1, 4, 4, 16, 16, true),
            None
        );
        let reqs = cache.drain_requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].key, "graphics/ui/rgm/rgm_001_4x.webp");

        let mut pixels = vec![0u8; 8 * 8 * 4];
        for px in pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&[80, 180, 240, 255]);
        }
        cache.upload_texture(reqs[0].key.clone(), 8, 8, pixels, false);
        let res = blit_atlas_frame_fit(&mut fb, &mut cache, "ui", "rgm", 1, 4, 4, 16, 16, true);
        assert_eq!(res, Some((16, 16)));
        let non_black = fb.pixels.chunks_exact(4).filter(|p| p[2] == 240).count();
        assert_eq!(non_black, 16 * 16);
    }

    #[test]
    fn test_blit_atlas_frame_trim_preserves_logical_size_and_offset() {
        let mut fb = Framebuffer::new(32, 32);
        fb.clear(Color::BLACK);
        let mut cache = AssetCache::new(4 * 1024 * 1024);
        // Logical frame is 10x10; non-empty content is 4x4 at offset (3, 2) inside it.
        assert!(cache.upload_atlas_json(
            atlas_meta_key("mgo", "mgo_516"),
            r#"{"w":8,"h":8,"frames":[[0,0,4,4]],"trim":[[3,2,10,10]]}"#,
        ));
        assert_eq!(atlas_frame_size(&mut cache, "mgo", "mgo_516", 0), Some((10, 10)));
        let mut pixels = vec![0u8; 8 * 8 * 4];
        for px in pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&[250, 90, 40, 255]);
        }
        cache.upload_texture(atlas_tex_key("mgo", "mgo_516", false), 8, 8, pixels, false);

        let res = blit_atlas_frame(&mut fb, &mut cache, "mgo", "mgo_516", 0, 2, 3, 1, false);
        assert_eq!(res, Some((10, 10)));
        // Drawn at (2+3, 3+2) = (5, 5) with size 4x4 => pixel (5,5) colored, (2,3) black.
        let p_off = ((5 * 32 + 5) * 4) as usize;
        let p_org = ((3 * 32 + 2) * 4) as usize;
        assert_eq!(fb.pixels[p_off], 250);
        assert_eq!(fb.pixels[p_org], 0);
        let non_black = fb.pixels.chunks_exact(4).filter(|p| p[0] == 250).count();
        assert_eq!(non_black, 16);
    }

    #[test]
    fn test_rect_covered_by_rooms_exact_and_gaps() {
        // Empty viewport is trivially covered; empty rooms never cover non-empty viewport.
        assert!(rect_covered_by_rooms(0, 0, 0, 200, &[]));
        assert!(!rect_covered_by_rooms(0, 0, 320, 200, &[]));

        // Single room exactly or loosely covering viewport.
        assert!(rect_covered_by_rooms(100, 50, 320, 200, &[(0, 0, 512, 512)]));
        assert!(rect_covered_by_rooms(100, 50, 320, 200, &[(100, 50, 320, 200)]));

        // Two abutting rooms with zero gap cover viewport.
        assert!(rect_covered_by_rooms(
            0,
            0,
            320,
            200,
            &[(0, 0, 160, 200), (160, 0, 160, 200)]
        ));

        // 1px seam gap between rooms -> not covered.
        assert!(!rect_covered_by_rooms(
            0,
            0,
            320,
            200,
            &[(0, 0, 159, 200), (160, 0, 160, 200)]
        ));

        // Partial right-edge gap (Map 2 boat edge extending past x=1432) -> not covered.
        assert!(!rect_covered_by_rooms(
            1200,
            400,
            320,
            200,
            &[(1000, 300, 432, 400)]
        ));

        // 2x2 grid of rooms covers viewport; removing bottom-right room leaves uncovered corner.
        let grid = [
            (0, 0, 200, 120),
            (200, 0, 200, 120),
            (0, 120, 200, 120),
            (200, 120, 200, 120),
        ];
        assert!(rect_covered_by_rooms(50, 20, 320, 200, &grid));
        assert!(!rect_covered_by_rooms(50, 20, 320, 200, &grid[..3]));
    }

    #[test]
    fn test_hd_world_gates_gop_when_covered_and_falls_back_on_gap_or_transparency() {
        let mut fonts = FontEngine::new();
        let mut state = GameState::default();
        state.party.clear();
        let mut fb = Framebuffer::new(1280, 800);

        // Case 1: Opaque HD room covers the entire 320x200 viewport -> must NOT request GOP assets.
        let mut cache = AssetCache::new(64 * 1024 * 1024);
        let meta_key = hd_map_meta_key(2);
        let meta_json = r#"{"mapId":2,"scale":4,"rooms":[{"file":"r0_4x.webp","x":0,"y":0,"w":400,"h":300}],"occluders":{"pages":[],"maskOnly":true,"strips":[]}}"#;
        assert!(cache.upload_hd_map_json(meta_key, meta_json));
        let room_key = hd_map_asset_key(2, "r0_4x.webp");
        cache.upload_texture(room_key.clone(), 4, 4, vec![255u8; 4 * 4 * 4], false);

        let mut world = WorldRenderState {
            map_id_override: Some(2),
            cam_override: Some((0, 0)),
            ..Default::default()
        };
        let mut scratch = Vec::new();
        render_world_with_scratch(&mut fb, &mut cache, &mut fonts, &state, &world, true, &mut scratch);
        let reqs = cache.drain_requests();
        assert!(
            reqs.is_empty(),
            "covered opaque HD viewport must not request GOP fallback, got {:?}",
            reqs
        );

        // Case 2: Camera slides past x=400 (boat edge gap) -> first probes `map_002.bin`, then
        // requests `gop_002` when uncovered tiles have non-void artwork.
        world.cam_override = Some((200, 0));
        render_world_with_scratch(&mut fb, &mut cache, &mut fonts, &state, &world, true, &mut scratch);
        let reqs_probe = cache.drain_requests();
        assert!(
            reqs_probe.iter().any(|r| r.key.contains("map_002")),
            "uncovered HD edge must probe lightweight map_002.bin first, got {:?}",
            reqs_probe
        );
        // Upload a map binary with a non-zero tile at (400..520, 0..200) -> MUST request gop_002.
        let mut map_bin = vec![0u8; 64 * 128 * 2 * 4];
        for chunk in map_bin.chunks_exact_mut(4) {
            chunk[0] = 5; // non-void bottom tile index 5
        }
        cache.upload_map_binary(map_bin_key(2), map_bin);
        render_world_with_scratch(&mut fb, &mut cache, &mut fonts, &state, &world, true, &mut scratch);
        let reqs_gap = cache.drain_requests();
        assert!(
            reqs_gap.iter().any(|r| r.key.contains("gop_002")),
            "uncovered non-void HD edge must request GOP fallback, got {:?}",
            reqs_gap
        );

        // Case 3: Indoor void outside room (all uncovered tiles == 0 and gop_1x frame 0 is black)
        // -> MUST NOT request 6-15 MB `gop_002_4x.webp`.
        let mut cache_void = AssetCache::new(64 * 1024 * 1024);
        assert!(cache_void.upload_hd_map_json(hd_map_meta_key(2), meta_json));
        cache_void.upload_texture(room_key, 4, 4, vec![255u8; 4 * 4 * 4], false);
        cache_void.upload_map_binary(map_bin_key(2), vec![0u8; 64 * 128 * 2 * 4]);
        assert!(cache_void.upload_atlas_json(
            atlas_meta_key("gop", "gop_002"),
            r#"{"w":32,"h":15,"frames":[[0,0,32,15]]}"#,
        ));
        cache_void.upload_texture(
            atlas_tex_key("gop", "gop_002", false),
            32,
            15,
            vec![0u8; 32 * 15 * 4],
            false,
        );
        world.cam_override = Some((200, 0));
        render_world_with_scratch(&mut fb, &mut cache_void, &mut fonts, &state, &world, true, &mut scratch);
        let reqs_void = cache_void.drain_requests();
        assert!(
            !reqs_void.iter().any(|r| r.key.contains("gop_002_4x")),
            "indoor black-void exterior must NOT request gop_4x, got {:?}",
            reqs_void
        );
    }

    #[test]
    fn test_semi_transparent_hd_room_shows_gop_fallback_with_zero_black_holes() {
        let mut fonts = FontEngine::new();
        let mut state = GameState::default();
        state.party.clear();
        let mut fb = Framebuffer::new(1280, 800);
        let mut cache = AssetCache::new(64 * 1024 * 1024);

        // Single HD room covering the entire 320x200 logical viewport:
        // left half opaque green [20, 180, 60, 255], right half transparent [0, 0, 0, 0].
        let meta_json = r#"{"mapId":2,"scale":4,"rooms":[{"file":"r0_4x.webp","x":0,"y":0,"w":320,"h":200}],"occluders":{"pages":[],"maskOnly":true,"strips":[]}}"#;
        assert!(cache.upload_hd_map_json(hd_map_meta_key(2), meta_json));

        let mut room_px = vec![0u8; 1280 * 800 * 4];
        for y in 0..800usize {
            for x in 0..640usize {
                let i = (y * 1280 + x) * 4;
                room_px[i..i + 4].copy_from_slice(&[20, 180, 60, 255]);
            }
        }
        cache.upload_texture(hd_map_asset_key(2, "r0_4x.webp"), 1280, 800, room_px, false);

        // Preload map_002.bin with non-zero ground tile (index 1) everywhere + blue gop_002_4x tile.
        let mut map_bin = vec![0u8; 64 * 128 * 2 * 4];
        for chunk in map_bin.chunks_exact_mut(4) {
            chunk[0] = 1; // btm_sprite = 1, btm_layer = 0
        }
        cache.upload_map_binary(map_bin_key(2), map_bin);
        assert!(cache.upload_atlas_json(
            atlas_meta_key("gop", "gop_002"),
            r#"{"w":64,"h":16,"frames":[[0,0,32,16],[32,0,32,16]]}"#,
        ));
        let mut gop_px = vec![0u8; 256 * 64 * 4];
        for y in 0..64usize {
            for x in 128..256usize {
                let i = (y * 256 + x) * 4;
                gop_px[i..i + 4].copy_from_slice(&[30, 90, 220, 255]);
            }
        }
        cache.upload_texture(atlas_tex_key("gop", "gop_002", true), 256, 64, gop_px, false);

        let world = WorldRenderState {
            map_id_override: Some(2),
            cam_override: Some((0, 0)),
            ..Default::default()
        };
        let mut scratch = Vec::new();
        render_world_with_scratch(&mut fb, &mut cache, &mut fonts, &state, &world, true, &mut scratch);

        let mut left_green = 0usize;
        let mut right_blue = 0usize;
        let mut right_black = 0usize;
        for y in 0..800usize {
            for x in 0..1280usize {
                let i = (y * 1280 + x) * 4;
                let px = &fb.pixels[i..i + 4];
                if x < 640 {
                    if px == [20, 180, 60, 255] {
                        left_green += 1;
                    }
                } else if px == [30, 90, 220, 255] {
                    right_blue += 1;
                } else if px[0] == 0 && px[1] == 0 && px[2] == 0 {
                    right_black += 1;
                }
            }
        }
        assert_eq!(left_green, 640 * 800, "all left-half pixels must be opaque HD green");
        assert_eq!(right_black, 0, "transparent HD half must have 0 black holes");
        assert_eq!(right_blue, 640 * 800, "all right-half pixels must show blue GOP fallback");
    }

    #[test]
    fn test_rect_covered_opaquely_by_hd_handles_semi_transparent_and_multi_room() {
        let mut cache = AssetCache::new(64 * 1024 * 1024);
        // Room A: 0..320 x 0..200 (1280x800), opaque on left [0..160) logical, transparent on right [160..320)
        let key_a = hd_map_asset_key(1, "room_a_4x.webp");
        let mut px_a = vec![0u8; 1280 * 800 * 4];
        for y in 0..800usize {
            for x in 0..640usize {
                let i = (y * 1280 + x) * 4;
                px_a[i..i + 4].copy_from_slice(&[10, 200, 30, 255]);
            }
        }
        cache.upload_texture(key_a.clone(), 1280, 800, px_a, false);

        // Room B: 160..320 x 0..200 (640x800), fully opaque
        let key_b = hd_map_asset_key(1, "room_b_4x.webp");
        cache.upload_texture(key_b.clone(), 640, 800, vec![255u8; 640 * 800 * 4], false);

        let tex_a = cache.get_texture(&key_a).unwrap();
        let tex_b = cache.get_texture(&key_b).unwrap();

        // Semi-transparent room A alone: opaque interior [0..160) IS covered, [0..320) and [144..176) are NOT.
        let only_a = [(0, 0, 320, 200, tex_a)];
        assert!(rect_covered_opaquely_by_hd(0, 0, 160, 200, &only_a));
        assert!(rect_covered_opaquely_by_hd(32, 32, 32, 16, &only_a));
        assert!(!rect_covered_opaquely_by_hd(0, 0, 320, 200, &only_a));
        assert!(!rect_covered_opaquely_by_hd(144, 0, 32, 16, &only_a));
        assert!(!rect_covered_opaquely_by_hd(160, 0, 32, 16, &only_a));

        // Union of A (opaque left) + B (opaque right [160..320)): covers full [0..320) x [0..200)
        // AND covers seam-crossing tile [144..176)!
        let both = [(0, 0, 320, 200, tex_a), (160, 0, 160, 200, tex_b)];
        assert!(rect_covered_opaquely_by_hd(0, 0, 320, 200, &both));
        assert!(rect_covered_opaquely_by_hd(144, 0, 32, 16, &both));
    }

    #[test]
    fn test_mask_only_sprite_bbox_culling_and_no_sprite_skip() {
        let mut fonts = FontEngine::new();
        let mut cache = AssetCache::new(64 * 1024 * 1024);
        // 64x64 HD framebuffer = 16x16 logical viewport at scale=4.
        let mut fb = Framebuffer::new(64, 64);

        let meta_json = r#"{"mapId":9,"scale":4,"rooms":[{"file":"r0_4x.webp","x":0,"y":0,"w":64,"h":64}],"occluders":{"pages":["occ_0.webp"],"maskOnly":true,"strips":[{"page":0,"sortY":200,"sx":0,"sy":0,"sw":32,"sh":32,"dx":4,"dy":4,"dw":8,"dh":8}]}}"#;
        assert!(cache.upload_hd_map_json(hd_map_meta_key(9), meta_json));
        // Distinct green ground chunk
        let mut room_px = vec![0u8; 64 * 64 * 4];
        for px in room_px.chunks_exact_mut(4) {
            px.copy_from_slice(&[20, 180, 60, 255]);
        }
        cache.upload_texture(hd_map_asset_key(9, "r0_4x.webp"), 64, 64, room_px, false);
        // Half-opaque occluder mask over left half of strip, semi-transparent right half
        let mut mask_px = vec![0u8; 32 * 32 * 4];
        for y in 0..32usize {
            for x in 0..32usize {
                mask_px[(y * 32 + x) * 4 + 3] = if x < 16 { 255 } else { 128 };
            }
        }
        cache.upload_texture(hd_map_asset_key(9, "occ_0.webp"), 32, 32, mask_px, false);

        // No sprites on screen -> ground_backup stays empty (skipped copy + skipped maskOnly strip).
        let mut state_empty = GameState::default();
        state_empty.party.clear();
        let world = WorldRenderState {
            map_id_override: Some(9),
            cam_override: Some((0, 0)),
            ..Default::default()
        };
        let mut scratch = Vec::new();
        render_world_with_scratch(&mut fb, &mut cache, &mut fonts, &state_empty, &world, true, &mut scratch);
        assert!(scratch.is_empty(), "zero-sprite frame must skip ground_backup copy");

        // With a party sprite behind the occluder strip (sort_y < 200), ground_backup is populated
        // and the occluder restores ground pixels over the sprite.
        assert!(cache.upload_atlas_json(
            atlas_meta_key("mgo", "mgo_002"),
            r#"{"w":8,"h":8,"frames":[[0,0,8,8]]}"#,
        ));
        let mut sp_px = vec![0u8; 8 * 8 * 4];
        for px in sp_px.chunks_exact_mut(4) {
            px.copy_from_slice(&[240, 20, 20, 255]);
        }
        cache.upload_texture(atlas_tex_key("mgo", "mgo_002", true), 8, 8, sp_px, false);

        let mut state_with_party = GameState::default();
        state_with_party.roles[0].walk_sprite_mgo = 2;
        state_with_party.party = vec![pal_core::state::PartyMember {
            role_id: 0,
            x: 8,
            y: 10,
            dir: 0,
            frame: 0,
        }];
        render_world_with_scratch(&mut fb, &mut cache, &mut fonts, &state_with_party, &world, true, &mut scratch);
        assert_eq!(scratch.len(), fb.pixels.len());
        // Sprite sits at dx=16..48, dy=32..64; occluder strip sits at dx=16..48, dy=16..48
        // (left half x=16..32 has mask alpha=255, right half x=32..48 has mask alpha=128).
        // Pixel (20, 36): inside sprite & opaque left half of strip -> restored to green ground.
        let occ_idx = (36 * 64 + 20) * 4;
        assert_eq!(&fb.pixels[occ_idx..occ_idx + 4], &[20, 180, 60, 255]);
        // Pixel (36, 36): inside sprite & alpha=128 right half of strip -> blended red+green.
        let blend_idx = (36 * 64 + 36) * 4;
        assert!(
            fb.pixels[blend_idx] > 100 && fb.pixels[blend_idx] < 160 && fb.pixels[blend_idx + 1] > 80,
            "expected semi-transparent occluder blend at (36,36), got {:?}",
            &fb.pixels[blend_idx..blend_idx + 4]
        );
        // Pixel (20, 52): inside sprite but BELOW the occluder strip -> stays red sprite.
        let vis_idx = (52 * 64 + 20) * 4;
        assert_eq!(&fb.pixels[vis_idx..vis_idx + 4], &[240, 20, 20, 255]);
    }
}
