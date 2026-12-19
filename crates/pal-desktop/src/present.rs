//! Desktop framebuffer presentation: GPU-accelerated fullscreen triangle via `wgpu` with
//! automatic fallback to CPU `softbuffer`.
//!
//! Override backend selection with `REPAL_PRESENT`:
//! - `REPAL_PRESENT=softbuffer`: force CPU `softbuffer`
//! - `REPAL_PRESENT=gpu`: prefer `wgpu` (including software Vulkan/GL adapters if needed)
//! - unset: try hardware `wgpu`, falling back to `softbuffer` automatically if unavailable

use crate::replay_ui::{
    render_replay_bar, render_replay_bar_bottom_strip, render_replay_bar_top_warning_strip,
    replay_bar_overlay_layout, CoreReplayPlayer, ReplayOverlayRect,
};
use crate::splash::{render_splash, SplashState};
use pal_render::framebuffer::Framebuffer;
use softbuffer::{Context as SoftbufferContext, Surface as SoftbufferSurface};
use std::borrow::Cow;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use winit::window::Window;

const PRESENT_WGSL: &str = r#"
struct Uniforms {
    // xy = normalized top-left of viewport in [0, 1] window coords
    // zw = normalized width/height of viewport in [0, 1] window coords
    vp: vec4<f32>,
}

@group(0) @binding(0) var fb_tex: texture_2d<f32>;
@group(0) @binding(1) var fb_sampler: sampler;
@group(0) @binding(2) var<uniform> u: Uniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) screen_uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    // Fullscreen triangle covering NDC [-1, 1] x [-1, 1]
    let x = f32((idx & 1u) << 2u) - 1.0;
    let y = f32((idx & 2u) << 1u) - 1.0;
    var out: VsOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    // Map NDC (-1..1, 1..-1) -> top-left screen UV (0..1, 0..1)
    out.screen_uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let uv = (in.screen_uv - u.vp.xy) / u.vp.zw;
    // Sample unconditionally in uniform control flow, then mask letterbox bars to pure black.
    let c = textureSample(fb_tex, fb_sampler, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)));
    let inside = uv.x >= 0.0 && uv.x <= 1.0 && uv.y >= 0.0 && uv.y <= 1.0;
    return select(vec4<f32>(0.0, 0.0, 0.0, 1.0), vec4<f32>(c.rgb, 1.0), inside);
}

@fragment
fn fs_overlay(in: VsOut) -> @location(0) vec4<f32> {
    let uv = (in.screen_uv - u.vp.xy) / u.vp.zw;
    // Sample unconditionally in uniform control flow, then mask outside the strip rect to transparent.
    let c = textureSample(fb_tex, fb_sampler, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)));
    let inside = uv.x >= 0.0 && uv.x <= 1.0 && uv.y >= 0.0 && uv.y <= 1.0;
    return select(vec4<f32>(0.0, 0.0, 0.0, 0.0), c, inside);
}
"#;

const MAX_CONSECUTIVE_SURFACE_ERRORS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SurfaceErrorOutcome {
    /// Transient surface failure: skip this frame and keep the GPU presenter.
    SkipFrame,
    /// Persistent or fatal GPU error: fall back cleanly to CPU `SoftbufferPresenter`.
    FallbackToSoftbuffer,
}

fn classify_surface_error(
    consecutive_errors: &mut u32,
    err: &wgpu::SurfaceError,
) -> SurfaceErrorOutcome {
    *consecutive_errors = consecutive_errors.saturating_add(1);
    if matches!(err, wgpu::SurfaceError::OutOfMemory)
        || *consecutive_errors >= MAX_CONSECUTIVE_SURFACE_ERRORS
    {
        SurfaceErrorOutcome::FallbackToSoftbuffer
    } else {
        SurfaceErrorOutcome::SkipFrame
    }
}

fn overlay_rect_to_vp(rect: ReplayOverlayRect, ow: u32, oh: u32) -> [f32; 4] {
    let dw = ow.max(1) as f32;
    let dh = oh.max(1) as f32;
    [
        rect.x as f32 / dw,
        rect.y as f32 / dh,
        (rect.w as f32 / dw).max(1e-6),
        (rect.h as f32 / dh).max(1e-6),
    ]
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct PresentUniforms {
    vp: [f32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresentPref {
    Auto,
    Gpu,
    Softbuffer,
}

fn parse_present_pref(val: Option<&str>) -> PresentPref {
    match val.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("softbuffer" | "cpu" | "sw") => PresentPref::Softbuffer,
        Some("gpu" | "wgpu") => PresentPref::Gpu,
        _ => PresentPref::Auto,
    }
}

/// Compute the 16:10 letterboxed viewport rectangle `(vx, vy, vw, vh)` inside a `dw x dh` window.
pub(crate) fn compute_letterbox_rect(dw: usize, dh: usize) -> (usize, usize, usize, usize) {
    if dw == 0 || dh == 0 {
        return (0, 0, 0, 0);
    }
    let target_aspect = 16.0 / 10.0;
    let win_aspect = dw as f64 / dh as f64;
    if win_aspect > target_aspect {
        let vw = ((dh as f64) * target_aspect).round() as usize;
        ((dw.saturating_sub(vw)) / 2, 0, vw.max(1).min(dw), dh)
    } else {
        let vh = ((dw as f64) / target_aspect).round() as usize;
        (0, (dh.saturating_sub(vh)) / 2, dw, vh.max(1).min(dh))
    }
}

/// Pick `(surface_format, source_texture_format)` so 8-bit sRGB pixels from `pal-render` pass
/// through 1:1 with zero gamma shift:
/// - Prefer non-sRGB `Bgra8Unorm` / `Rgba8Unorm` surface paired with `Rgba8Unorm` source texture.
/// - If only sRGB surface formats exist, pair with `Rgba8UnormSrgb` source texture so hardware
///   sRGB-to-linear decode and linear-to-sRGB encode cancel out identically.
fn choose_surface_and_texture_format(
    formats: &[wgpu::TextureFormat],
) -> Option<(wgpu::TextureFormat, wgpu::TextureFormat)> {
    let surface_format = formats
        .iter()
        .copied()
        .find(|f| {
            matches!(
                f,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
            )
        })
        .or_else(|| formats.iter().copied().find(|f| !f.is_srgb()))
        .or_else(|| formats.first().copied())?;
    let tex_format = if surface_format.is_srgb() {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    Some((surface_format, tex_format))
}

/// Choose nearest vs linear sampling for the game framebuffer:
/// - 1995 Retro (`<= 320x200`): always crisp nearest-neighbor pixels.
/// - Exact 1:1 HD or integer HD multiples: crisp nearest-neighbor.
/// - Non-integer scaled HD (e.g. 1280x800 -> 1728x1080 fullscreen): linear filtering.
fn should_use_linear_filter(sw: usize, sh: usize, vw: usize, vh: usize) -> bool {
    if sw <= 320 || sh <= 200 {
        return false;
    }
    if vw == sw && vh == sh {
        return false;
    }
    if sw > 0 && sh > 0 && vw >= sw && vh >= sh && vw % sw == 0 && vh % sh == 0 {
        return false;
    }
    true
}

/// Blit an RGBA8 `Framebuffer` into a `0x00RRGGBB` `u32` buffer with 16:10 letterboxing.
fn blit_fb_letterbox_u32(
    fb: &Framebuffer,
    buffer: &mut [u32],
    dw: usize,
    dh: usize,
    sx_lut: &mut Vec<usize>,
    sx_lut_key: &mut (usize, usize),
) {
    let sw = fb.width as usize;
    let sh = fb.height as usize;
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || buffer.len() < dw.saturating_mul(dh) {
        return;
    }
    let (vx, vy, vw, vh) = compute_letterbox_rect(dw, dh);

    // Clear only the letterbox bars (skip full-buffer fill when 16:10 fills the window).
    if vy > 0 {
        buffer[..vy * dw].fill(0);
        let bot = (vy + vh).min(dh) * dw;
        buffer[bot..dh * dw].fill(0);
    } else if vx > 0 {
        for y in 0..dh {
            let row = y * dw;
            buffer[row..row + vx].fill(0);
            let right = (vx + vw).min(dw);
            buffer[row + right..row + dw].fill(0);
        }
    }

    if vw == sw && vh == sh {
        // Fast 1:1 path (default 1280x800 HD window): zero integer divisions per pixel.
        for y in 0..vh {
            let src = &fb.pixels[y * sw * 4..(y + 1) * sw * 4];
            let dst = &mut buffer[(vy + y) * dw + vx..(vy + y) * dw + vx + vw];
            for (px, out) in src.chunks_exact(4).zip(dst.iter_mut()) {
                *out = ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | (px[2] as u32);
            }
        }
    } else {
        // Scaled path (fullscreen / resized window): reuse cached X-index LUT.
        if *sx_lut_key != (sw, vw) {
            *sx_lut = (0..vw).map(|x| ((x * sw) / vw) * 4).collect();
            *sx_lut_key = (sw, vw);
        }
        for y in 0..vh {
            let dy = vy + y;
            if dy >= dh {
                break;
            }
            let sy = (y * sh) / vh;
            let src = &fb.pixels[sy * sw * 4..(sy + 1) * sw * 4];
            let dst = &mut buffer[dy * dw + vx..dy * dw + vx + vw];
            for (&si, out) in sx_lut.iter().zip(dst.iter_mut()) {
                *out = ((src[si] as u32) << 16)
                    | ((src[si + 1] as u32) << 8)
                    | (src[si + 2] as u32);
            }
        }
    }
}

/// Convert `0x00RRGGBB` pixel slice into tightly packed RGBA8 bytes (`[r, g, b, 255]`).
fn u32_rgb_to_rgba_bytes(src: &[u32], dst: &mut Vec<u8>) {
    dst.resize(src.len() * 4, 255);
    for (&px, out) in src.iter().zip(dst.chunks_exact_mut(4)) {
        out[0] = ((px >> 16) & 0xFF) as u8;
        out[1] = ((px >> 8) & 0xFF) as u8;
        out[2] = (px & 0xFF) as u8;
        out[3] = 255;
    }
}

/// Convert straight-alpha `0xAARRGGBB` pixel slice into tightly packed RGBA8 bytes (`[r, g, b, a]`).
fn u32_argb_to_rgba_bytes(src: &[u32], dst: &mut Vec<u8>) {
    dst.resize(src.len() * 4, 0);
    for (&px, out) in src.iter().zip(dst.chunks_exact_mut(4)) {
        out[0] = ((px >> 16) & 0xFF) as u8;
        out[1] = ((px >> 8) & 0xFF) as u8;
        out[2] = (px & 0xFF) as u8;
        out[3] = ((px >> 24) & 0xFF) as u8;
    }
}

pub struct SoftbufferPresenter {
    surface: SoftbufferSurface<Arc<Window>, Arc<Window>>,
    surface_size: (u32, u32),
    sx_lut: Vec<usize>,
    sx_lut_key: (usize, usize),
}

impl SoftbufferPresenter {
    pub fn new(win: Arc<Window>) -> Result<Self, String> {
        let ctx = SoftbufferContext::new(win.clone())
            .map_err(|e| format!("failed to create softbuffer context: {e}"))?;
        let surface = SoftbufferSurface::new(&ctx, win)
            .map_err(|e| format!("failed to create softbuffer surface: {e}"))?;
        Ok(Self {
            surface,
            surface_size: (0, 0),
            sx_lut: Vec::new(),
            sx_lut_key: (0, 0),
        })
    }

    fn ensure_size(&mut self, width: u32, height: u32) -> bool {
        let (Some(dw), Some(dh)) = (NonZeroU32::new(width), NonZeroU32::new(height)) else {
            return false;
        };
        if self.surface_size != (width, height) {
            if self.surface.resize(dw, dh).is_err() {
                return false;
            }
            self.surface_size = (width, height);
        }
        true
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let _ = self.ensure_size(width, height);
    }

    pub fn present_splash(&mut self, width: u32, height: u32, splash: &SplashState) {
        if !self.ensure_size(width, height) {
            return;
        }
        let Ok(mut buffer) = self.surface.buffer_mut() else {
            return;
        };
        let (dw, dh) = (width as usize, height as usize);
        if buffer.len() < dw.saturating_mul(dh) {
            return;
        }
        render_splash(&mut buffer, dw, dh, splash);
        let _ = buffer.present();
    }

    pub fn present_framebuffer(
        &mut self,
        width: u32,
        height: u32,
        fb: &Framebuffer,
        replay_bar: Option<&CoreReplayPlayer>,
    ) {
        if !self.ensure_size(width, height) {
            return;
        }
        let Ok(mut buffer) = self.surface.buffer_mut() else {
            return;
        };
        let (dw, dh) = (width as usize, height as usize);
        if buffer.len() < dw.saturating_mul(dh) {
            return;
        }
        blit_fb_letterbox_u32(
            fb,
            &mut buffer,
            dw,
            dh,
            &mut self.sx_lut,
            &mut self.sx_lut_key,
        );
        if let Some(player) = replay_bar {
            render_replay_bar(&mut buffer, dw, dh, player);
        }
        let _ = buffer.present();
    }
}

struct OverlaySlot {
    texture: Option<wgpu::Texture>,
    tex_size: (u32, u32),
    uniform_buf: wgpu::Buffer,
    last_uniforms: Option<PresentUniforms>,
    bind_group_nearest: Option<wgpu::BindGroup>,
    bind_group_linear: Option<wgpu::BindGroup>,
}

impl OverlaySlot {
    fn new(device: &wgpu::Device, label: &str) -> Self {
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: std::mem::size_of::<PresentUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            texture: None,
            tex_size: (0, 0),
            uniform_buf,
            last_uniforms: None,
            bind_group_nearest: None,
            bind_group_linear: None,
        }
    }

    fn release_texture(&mut self) {
        if self.texture.is_some() {
            self.texture = None;
            self.tex_size = (0, 0);
            self.bind_group_nearest = None;
            self.bind_group_linear = None;
        }
    }
}

pub struct WgpuPresenter {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    surface_size: (u32, u32),
    tex_format: wgpu::TextureFormat,
    max_tex_dim: u32,
    pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler_nearest: wgpu::Sampler,
    sampler_linear: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,
    last_uniforms: Option<PresentUniforms>,
    fb_texture: Option<wgpu::Texture>,
    fb_tex_size: (u32, u32),
    bind_group_nearest: Option<wgpu::BindGroup>,
    bind_group_linear: Option<wgpu::BindGroup>,
    /// Lightweight GPU overlay strip textures (slot 0 = bottom replay bar, slot 1 = top legacy warning pill).
    overlay_slots: [OverlaySlot; 2],
    consecutive_surface_errors: u32,
    /// Lazy scratch buffers used ONLY for splash screen or tiny replay-bar overlay strips.
    scratch_u32: Vec<u32>,
    scratch_rgba: Vec<u8>,
    label: String,
    adapter_summary: String,
}

impl WgpuPresenter {
    pub fn new(win: Arc<Window>, allow_software_adapter: bool) -> Result<Self, String> {
        let size = win.inner_size();
        let init_w = size.width.max(1);
        let init_h = size.height.max(1);

        let instance = wgpu::Instance::default();
        let surface = instance
            .create_surface(win)
            .map_err(|e| format!("create wgpu surface: {e}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::default(),
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .ok_or_else(|| "no compatible GPU adapter found".to_string())?;

        let info = adapter.get_info();
        if !allow_software_adapter && info.device_type == wgpu::DeviceType::Cpu {
            return Err(format!(
                "skipping software adapter '{}' ({:?}) in auto mode",
                info.name, info.backend
            ));
        }

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("repal-present-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                    .using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::default(),
            },
            None,
        ))
        .map_err(|e| format!("request wgpu device: {e}"))?;

        let caps = surface.get_capabilities(&adapter);
        let (surface_format, tex_format) = choose_surface_and_texture_format(&caps.formats)
            .ok_or_else(|| "surface reports no supported texture formats".to_string())?;
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        };
        let alpha_mode = caps
            .alpha_modes
            .iter()
            .copied()
            .find(|&m| m == wgpu::CompositeAlphaMode::Opaque)
            .or_else(|| caps.alpha_modes.first().copied())
            .ok_or_else(|| "surface reports no supported alpha modes".to_string())?;

        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: init_w,
            height: init_h,
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&device, &surface_config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("repal-present-shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(PRESENT_WGSL)),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("repal-present-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(
                            std::mem::size_of::<PresentUniforms>() as u64,
                        ),
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("repal-present-pipeline-layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("repal-present-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let overlay_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("repal-present-overlay-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_overlay"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let sampler_nearest = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("repal-present-nearest"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let sampler_linear = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("repal-present-linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("repal-present-uniforms"),
            size: std::mem::size_of::<PresentUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let overlay_slots = [
            OverlaySlot::new(&device, "repal-overlay-bottom-uniforms"),
            OverlaySlot::new(&device, "repal-overlay-top-uniforms"),
        ];

        let max_tex_dim = device.limits().max_texture_dimension_2d.max(2048);
        let label = format!("wgpu({:?})", info.backend);
        let adapter_summary = format!(
            "{} ({:?}, {:?}, surface={:?}, tex={:?}, present={:?})",
            info.name, info.backend, info.device_type, surface_format, tex_format, present_mode
        );

        Ok(Self {
            surface,
            device,
            queue,
            surface_config,
            surface_size: (init_w, init_h),
            tex_format,
            max_tex_dim,
            pipeline,
            overlay_pipeline,
            bind_group_layout,
            sampler_nearest,
            sampler_linear,
            uniform_buf,
            last_uniforms: None,
            fb_texture: None,
            fb_tex_size: (0, 0),
            bind_group_nearest: None,
            bind_group_linear: None,
            overlay_slots,
            consecutive_surface_errors: 0,
            scratch_u32: Vec::new(),
            scratch_rgba: Vec::new(),
            label,
            adapter_summary,
        })
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if self.surface_size != (width, height) {
            self.surface_config.width = width;
            self.surface_config.height = height;
            self.surface.configure(&self.device, &self.surface_config);
            self.surface_size = (width, height);
        }
    }

    fn ensure_fb_texture(&mut self, width: u32, height: u32) {
        if self.fb_texture.is_some() && self.fb_tex_size == (width, height) {
            return;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("repal-fb-tex"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.tex_format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let make_bg = |label, sampler| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.uniform_buf.as_entire_binding(),
                    },
                ],
            })
        };
        self.bind_group_nearest = Some(make_bg("repal-present-bg-nearest", &self.sampler_nearest));
        self.bind_group_linear = Some(make_bg("repal-present-bg-linear", &self.sampler_linear));
        self.fb_texture = Some(tex);
        self.fb_tex_size = (width, height);
    }

    fn upload_overlay_slot(
        &mut self,
        slot_idx: usize,
        tex_w: u32,
        tex_h: u32,
        rgba_pixels: &[u8],
        vp: [f32; 4],
    ) {
        if tex_w == 0 || tex_h == 0 {
            return;
        }
        let expected_bytes = (tex_w as usize)
            .saturating_mul(tex_h as usize)
            .saturating_mul(4);
        if rgba_pixels.len() < expected_bytes {
            return;
        }
        let slot = &mut self.overlay_slots[slot_idx];
        if slot.texture.is_none() || slot.tex_size != (tex_w, tex_h) {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("repal-overlay-strip-tex"),
                size: wgpu::Extent3d {
                    width: tex_w,
                    height: tex_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.tex_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let make_bg = |label, sampler| {
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(label),
                    layout: &self.bind_group_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(sampler),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: slot.uniform_buf.as_entire_binding(),
                        },
                    ],
                })
            };
            slot.bind_group_nearest =
                Some(make_bg("repal-overlay-bg-nearest", &self.sampler_nearest));
            slot.bind_group_linear = Some(make_bg("repal-overlay-bg-linear", &self.sampler_linear));
            slot.texture = Some(tex);
            slot.tex_size = (tex_w, tex_h);
        }
        if let Some(tex) = slot.texture.as_ref() {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &rgba_pixels[..expected_bytes],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(tex_w * 4),
                    rows_per_image: Some(tex_h),
                },
                wgpu::Extent3d {
                    width: tex_w,
                    height: tex_h,
                    depth_or_array_layers: 1,
                },
            );
        }
        let uniforms = PresentUniforms { vp };
        if slot.last_uniforms != Some(uniforms) {
            self.queue
                .write_buffer(&slot.uniform_buf, 0, bytemuck::bytes_of(&uniforms));
            slot.last_uniforms = Some(uniforms);
        }
    }

    fn acquire_surface_frame(&mut self) -> Result<Option<wgpu::SurfaceTexture>, String> {
        match self.surface.get_current_texture() {
            Ok(f) => {
                self.consecutive_surface_errors = 0;
                Ok(Some(f))
            }
            Err(e @ (wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated)) => {
                if matches!(e, wgpu::SurfaceError::Lost) {
                    eprintln!("[repal] wgpu surface error: {e:?}");
                }
                self.surface.configure(&self.device, &self.surface_config);
                match self.surface.get_current_texture() {
                    Ok(f) => {
                        self.consecutive_surface_errors = 0;
                        Ok(Some(f))
                    }
                    Err(e2) => {
                        eprintln!("[repal] wgpu surface error: {e2:?}");
                        match classify_surface_error(&mut self.consecutive_surface_errors, &e2) {
                            SurfaceErrorOutcome::SkipFrame => Ok(None),
                            SurfaceErrorOutcome::FallbackToSoftbuffer => Err(format!(
                                "{e2:?} after reconfigure (consecutive={})",
                                self.consecutive_surface_errors
                            )),
                        }
                    }
                }
            }
            Err(e) => {
                eprintln!("[repal] wgpu surface error: {e:?}");
                match classify_surface_error(&mut self.consecutive_surface_errors, &e) {
                    SurfaceErrorOutcome::SkipFrame => Ok(None),
                    SurfaceErrorOutcome::FallbackToSoftbuffer => Err(format!(
                        "{e:?} (consecutive={})",
                        self.consecutive_surface_errors
                    )),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn upload_and_draw(
        &mut self,
        win_w: u32,
        win_h: u32,
        tex_w: u32,
        tex_h: u32,
        rgba_pixels: &[u8],
        vp: [f32; 4],
        use_linear: bool,
        active_overlays: [bool; 2],
        overlay_linear: bool,
    ) -> Result<(), String> {
        if win_w == 0 || win_h == 0 || tex_w == 0 || tex_h == 0 {
            return Ok(());
        }
        let expected_bytes = (tex_w as usize)
            .saturating_mul(tex_h as usize)
            .saturating_mul(4);
        if rgba_pixels.len() < expected_bytes {
            return Ok(());
        }
        self.resize(win_w, win_h);
        self.ensure_fb_texture(tex_w, tex_h);

        let Some(tex) = self.fb_texture.as_ref() else {
            return Ok(());
        };
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba_pixels[..expected_bytes],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(tex_w * 4),
                rows_per_image: Some(tex_h),
            },
            wgpu::Extent3d {
                width: tex_w,
                height: tex_h,
                depth_or_array_layers: 1,
            },
        );

        let uniforms = PresentUniforms { vp };
        if self.last_uniforms != Some(uniforms) {
            self.queue
                .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&uniforms));
            self.last_uniforms = Some(uniforms);
        }

        let Some(frame) = self.acquire_surface_frame()? else {
            return Ok(());
        };

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("repal-present-encoder"),
            });
        {
            let bg = if use_linear {
                self.bind_group_linear.as_ref()
            } else {
                self.bind_group_nearest.as_ref()
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("repal-present-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if let Some(bg) = bg {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bg, &[]);
                pass.draw(0..3, 0..1);
            }
            if active_overlays.iter().any(|&a| a) {
                pass.set_pipeline(&self.overlay_pipeline);
                for (slot, &active) in self.overlay_slots.iter().zip(active_overlays.iter()) {
                    if !active {
                        continue;
                    }
                    let ov_bg = if overlay_linear {
                        slot.bind_group_linear.as_ref()
                    } else {
                        slot.bind_group_nearest.as_ref()
                    };
                    if let Some(ov_bg) = ov_bg {
                        pass.set_bind_group(0, ov_bg, &[]);
                        pass.draw(0..3, 0..1);
                    }
                }
            }
        }
        self.queue.submit(std::iter::once(encoder.finish()));
        frame.present();
        Ok(())
    }

    fn clamp_overlay_size(&self, width: u32, height: u32) -> (u32, u32) {
        let max_d = self.max_tex_dim.max(1);
        if width <= max_d && height <= max_d {
            return (width, height);
        }
        let scale = (max_d as f64 / width.max(height) as f64).min(1.0);
        (
            ((width as f64) * scale).round().max(1.0) as u32,
            ((height as f64) * scale).round().max(1.0) as u32,
        )
    }

    fn shrink_scratch_if_oversized(&mut self, needed_pixels: usize) {
        // Release oversized splash-screen scratch capacity when switching to tiny replay strips.
        if needed_pixels > 0 && self.scratch_u32.capacity() > needed_pixels.saturating_mul(4) {
            self.scratch_u32 = Vec::with_capacity(needed_pixels);
            self.scratch_rgba = Vec::with_capacity(needed_pixels.saturating_mul(4));
        }
    }

    pub fn present_splash(
        &mut self,
        width: u32,
        height: u32,
        splash: &SplashState,
    ) -> Result<(), String> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        let (ow, oh) = self.clamp_overlay_size(width, height);
        let len = (ow as usize).saturating_mul(oh as usize);
        self.scratch_u32.resize(len, 0);
        render_splash(&mut self.scratch_u32, ow as usize, oh as usize, splash);
        u32_rgb_to_rgba_bytes(&self.scratch_u32, &mut self.scratch_rgba);
        let mut rgba = std::mem::take(&mut self.scratch_rgba);
        let res = self.upload_and_draw(
            width,
            height,
            ow,
            oh,
            &rgba,
            [0.0, 0.0, 1.0, 1.0],
            ow != width || oh != height,
            [false, false],
            false,
        );
        rgba.clear();
        self.scratch_rgba = rgba;
        res
    }

    pub fn present_framebuffer(
        &mut self,
        width: u32,
        height: u32,
        fb: &Framebuffer,
        replay_bar: Option<&CoreReplayPlayer>,
    ) -> Result<(), String> {
        if width == 0 || height == 0 || fb.width == 0 || fb.height == 0 {
            return Ok(());
        }
        let mut active_overlays = [false; 2];
        let mut overlay_linear = false;

        if let Some(player) = replay_bar {
            // Composite ONLY the tiny replay-bar strip(s) as alpha-blended GPU overlay textures
            // so the main game framebuffer stays native (zero full-window CPU scaling/upload!).
            let (ow, oh) = self.clamp_overlay_size(width, height);
            overlay_linear = ow != width || oh != height;
            let layout = replay_bar_overlay_layout(ow as usize, oh as usize, player);
            let max_strip_px = layout
                .bottom
                .map_or(0, |r| r.w.saturating_mul(r.h))
                .max(layout.top_warning.map_or(0, |r| r.w.saturating_mul(r.h)));
            self.shrink_scratch_if_oversized(max_strip_px);

            if let Some(rect) = layout.bottom {
                let len = rect.w.saturating_mul(rect.h);
                self.scratch_u32.resize(len, 0);
                render_replay_bar_bottom_strip(&mut self.scratch_u32[..len], rect, player);
                u32_argb_to_rgba_bytes(&self.scratch_u32[..len], &mut self.scratch_rgba);
                let mut rgba = std::mem::take(&mut self.scratch_rgba);
                let ov_vp = overlay_rect_to_vp(rect, ow, oh);
                self.upload_overlay_slot(0, rect.w as u32, rect.h as u32, &rgba, ov_vp);
                rgba.clear();
                self.scratch_rgba = rgba;
                active_overlays[0] = true;
            } else {
                self.overlay_slots[0].release_texture();
            }

            if let Some(rect) = layout.top_warning {
                let len = rect.w.saturating_mul(rect.h);
                self.scratch_u32.resize(len, 0);
                render_replay_bar_top_warning_strip(&mut self.scratch_u32[..len], rect, player);
                u32_argb_to_rgba_bytes(&self.scratch_u32[..len], &mut self.scratch_rgba);
                let mut rgba = std::mem::take(&mut self.scratch_rgba);
                let ov_vp = overlay_rect_to_vp(rect, ow, oh);
                self.upload_overlay_slot(1, rect.w as u32, rect.h as u32, &rgba, ov_vp);
                rgba.clear();
                self.scratch_rgba = rgba;
                active_overlays[1] = true;
            } else {
                self.overlay_slots[1].release_texture();
            }
        } else {
            // Release overlay scratch memory and GPU strip textures once splash/replay ends.
            if !self.scratch_u32.is_empty() || !self.scratch_rgba.is_empty() {
                self.scratch_u32 = Vec::new();
                self.scratch_rgba = Vec::new();
            }
            for slot in &mut self.overlay_slots {
                slot.release_texture();
            }
        }

        let (dw, dh) = (width as usize, height as usize);
        let (vx, vy, vw, vh) = compute_letterbox_rect(dw, dh);
        let vp = [
            vx as f32 / dw as f32,
            vy as f32 / dh as f32,
            (vw as f32 / dw as f32).max(1e-6),
            (vh as f32 / dh as f32).max(1e-6),
        ];
        let use_linear = should_use_linear_filter(fb.width as usize, fb.height as usize, vw, vh);
        self.upload_and_draw(
            width,
            height,
            fb.width,
            fb.height,
            &fb.pixels,
            vp,
            use_linear,
            active_overlays,
            overlay_linear,
        )
    }
}

enum PresenterBackend {
    Gpu(WgpuPresenter),
    Softbuffer(SoftbufferPresenter),
    Unavailable,
}

pub struct DesktopPresenter {
    win: Arc<Window>,
    backend: PresenterBackend,
}

impl DesktopPresenter {
    /// Initialize presenter according to `REPAL_PRESENT` (`"softbuffer"`, `"gpu"`, or auto GPU -> softbuffer fallback).
    pub fn new(win: Arc<Window>, log_perf: bool) -> Result<Self, String> {
        let env_val = std::env::var("REPAL_PRESENT").ok();
        let pref = parse_present_pref(env_val.as_deref());
        let backend = match pref {
            PresentPref::Softbuffer => {
                PresenterBackend::Softbuffer(SoftbufferPresenter::new(win.clone())?)
            }
            PresentPref::Gpu | PresentPref::Auto => {
                let allow_sw = pref == PresentPref::Gpu;
                match WgpuPresenter::new(win.clone(), allow_sw) {
                    Ok(gpu) => PresenterBackend::Gpu(gpu),
                    Err(err) => {
                        if log_perf || pref == PresentPref::Gpu {
                            eprintln!(
                                "[repal] GPU presenter unavailable ({err}); falling back to softbuffer"
                            );
                        }
                        PresenterBackend::Softbuffer(SoftbufferPresenter::new(win.clone())?)
                    }
                }
            }
        };
        if log_perf {
            match &backend {
                PresenterBackend::Gpu(g) => {
                    eprintln!("[perf] presenter={} [{}]", g.label, g.adapter_summary)
                }
                PresenterBackend::Softbuffer(_) => eprintln!("[perf] presenter=softbuffer"),
                PresenterBackend::Unavailable => eprintln!("[perf] presenter=unavailable"),
            }
        }
        Ok(Self { win, backend })
    }

    pub fn label(&self) -> &str {
        match &self.backend {
            PresenterBackend::Gpu(g) => &g.label,
            PresenterBackend::Softbuffer(_) => "softbuffer",
            PresenterBackend::Unavailable => "unavailable",
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        match &mut self.backend {
            PresenterBackend::Gpu(g) => g.resize(width, height),
            PresenterBackend::Softbuffer(s) => s.resize(width, height),
            PresenterBackend::Unavailable => {}
        }
    }

    fn fallback_to_softbuffer(&mut self, reason: &str) -> bool {
        eprintln!(
            "[repal] wgpu presenter failed persistently ({reason}); falling back to softbuffer"
        );
        // Drop the wgpu surface/device before attaching softbuffer to the same native window.
        self.backend = PresenterBackend::Unavailable;
        match SoftbufferPresenter::new(self.win.clone()) {
            Ok(sb) => {
                self.backend = PresenterBackend::Softbuffer(sb);
                true
            }
            Err(err) => {
                eprintln!("[repal] softbuffer fallback also failed: {err}");
                false
            }
        }
    }

    pub fn present_splash(&mut self, width: u32, height: u32, splash: &SplashState) {
        let fallback_err = match &mut self.backend {
            PresenterBackend::Gpu(g) => g.present_splash(width, height, splash).err(),
            PresenterBackend::Softbuffer(s) => {
                s.present_splash(width, height, splash);
                return;
            }
            PresenterBackend::Unavailable => return,
        };
        if let Some(reason) = fallback_err {
            if self.fallback_to_softbuffer(&reason) {
                if let PresenterBackend::Softbuffer(s) = &mut self.backend {
                    s.present_splash(width, height, splash);
                }
            }
        }
    }

    pub fn present_framebuffer(
        &mut self,
        width: u32,
        height: u32,
        fb: &Framebuffer,
        replay_bar: Option<&CoreReplayPlayer>,
    ) {
        let fallback_err = match &mut self.backend {
            PresenterBackend::Gpu(g) => {
                g.present_framebuffer(width, height, fb, replay_bar).err()
            }
            PresenterBackend::Softbuffer(s) => {
                s.present_framebuffer(width, height, fb, replay_bar);
                return;
            }
            PresenterBackend::Unavailable => return,
        };
        if let Some(reason) = fallback_err {
            if self.fallback_to_softbuffer(&reason) {
                if let PresenterBackend::Softbuffer(s) = &mut self.backend {
                    s.present_framebuffer(width, height, fb, replay_bar);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_rect_matches_16_10_across_aspects() {
        assert_eq!(compute_letterbox_rect(1280, 800), (0, 0, 1280, 800));
        assert_eq!(compute_letterbox_rect(1920, 1080), (96, 0, 1728, 1080));
        assert_eq!(compute_letterbox_rect(1024, 768), (0, 64, 1024, 640));
        assert_eq!(compute_letterbox_rect(0, 800), (0, 0, 0, 0));
    }

    #[test]
    fn present_env_parsing() {
        assert_eq!(parse_present_pref(None), PresentPref::Auto);
        assert_eq!(parse_present_pref(Some("")), PresentPref::Auto);
        assert_eq!(parse_present_pref(Some("softbuffer")), PresentPref::Softbuffer);
        assert_eq!(parse_present_pref(Some("  SoftBuffer ")), PresentPref::Softbuffer);
        assert_eq!(parse_present_pref(Some("gpu")), PresentPref::Gpu);
        assert_eq!(parse_present_pref(Some("WGPU")), PresentPref::Gpu);
    }

    #[test]
    fn surface_and_texture_format_avoids_gamma_shift() {
        use wgpu::TextureFormat;
        // Prefers non-sRGB surface paired with non-sRGB source texture.
        assert_eq!(
            choose_surface_and_texture_format(&[
                TextureFormat::Bgra8UnormSrgb,
                TextureFormat::Bgra8Unorm,
            ]),
            Some((TextureFormat::Bgra8Unorm, TextureFormat::Rgba8Unorm))
        );
        assert_eq!(
            choose_surface_and_texture_format(&[
                TextureFormat::Rgba8UnormSrgb,
                TextureFormat::Rgba8Unorm,
            ]),
            Some((TextureFormat::Rgba8Unorm, TextureFormat::Rgba8Unorm))
        );
        // If only sRGB surface formats exist, pair with Rgba8UnormSrgb so decode+encode cancel 1:1.
        assert_eq!(
            choose_surface_and_texture_format(&[TextureFormat::Bgra8UnormSrgb]),
            Some((TextureFormat::Bgra8UnormSrgb, TextureFormat::Rgba8UnormSrgb))
        );
        assert_eq!(choose_surface_and_texture_format(&[]), None);
    }

    #[test]
    fn filter_mode_keeps_retro_and_exact_hd_crisp() {
        // Retro 320x200 is always nearest even at non-integer window sizes.
        assert!(!should_use_linear_filter(320, 200, 1728, 1080));
        assert!(!should_use_linear_filter(320, 200, 1280, 800));
        // Exact 1:1 HD and exact 2x HiDPI HD stay nearest.
        assert!(!should_use_linear_filter(1280, 800, 1280, 800));
        assert!(!should_use_linear_filter(1280, 800, 2560, 1600));
        // Non-integer scaled HD uses linear filtering.
        assert!(should_use_linear_filter(1280, 800, 1728, 1080));
        assert!(should_use_linear_filter(1280, 800, 960, 600));
    }

    #[test]
    fn u32_rgb_to_rgba_conversion_preserves_channels() {
        let src = [0x0012_3456u32, 0x00FF_0080u32];
        let mut dst = Vec::new();
        u32_rgb_to_rgba_bytes(&src, &mut dst);
        assert_eq!(dst, vec![0x12, 0x34, 0x56, 255, 0xFF, 0x00, 0x80, 255]);
    }

    #[test]
    fn u32_argb_to_rgba_conversion_preserves_alpha() {
        let src = [0x0000_0000u32, 0xD412_3456u32, 0xFFFF_0080u32];
        let mut dst = Vec::new();
        u32_argb_to_rgba_bytes(&src, &mut dst);
        assert_eq!(
            dst,
            vec![0x00, 0x00, 0x00, 0x00, 0x12, 0x34, 0x56, 0xD4, 0xFF, 0x00, 0x80, 0xFF]
        );
    }

    #[test]
    fn surface_error_threshold_and_oom_trigger_softbuffer_fallback() {
        let mut errs = 0u32;
        assert_eq!(
            classify_surface_error(&mut errs, &wgpu::SurfaceError::Timeout),
            SurfaceErrorOutcome::SkipFrame
        );
        assert_eq!(errs, 1);
        assert_eq!(
            classify_surface_error(&mut errs, &wgpu::SurfaceError::Lost),
            SurfaceErrorOutcome::SkipFrame
        );
        assert_eq!(errs, 2);
        // Third consecutive unrecoverable surface error must trigger softbuffer fallback.
        assert_eq!(
            classify_surface_error(&mut errs, &wgpu::SurfaceError::Timeout),
            SurfaceErrorOutcome::FallbackToSoftbuffer
        );
        assert_eq!(errs, MAX_CONSECUTIVE_SURFACE_ERRORS);

        // OutOfMemory triggers immediate fallback on the very first occurrence.
        let mut oom_errs = 0u32;
        assert_eq!(
            classify_surface_error(&mut oom_errs, &wgpu::SurfaceError::OutOfMemory),
            SurfaceErrorOutcome::FallbackToSoftbuffer
        );
        assert_eq!(oom_errs, 1);
    }

    #[test]
    fn replay_bar_overlay_geometry_uses_tiny_strips_instead_of_full_window() {
        use crate::replay_ui::{CONTROLS_BAR_HEIGHT, THIN_BAR_HEIGHT};
        use pal_core::game::replay_rec::{ReplayAnchor, ReplayBundle, ReplaySegment, ENGINE_VERSION};

        let make_player = |version: &str, paused: bool| {
            let bundle = ReplayBundle {
                engine_version: version.into(),
                total_ticks: 200,
                segments: vec![ReplaySegment {
                    index: 0,
                    start_tick: 0,
                    duration_ticks: 200,
                    scene_id: 1,
                    label: "Inn".into(),
                    anchor: ReplayAnchor::NewGame { seed: 1 },
                    events: vec![],
                    annotations: vec![],
                    thumb_png: None,
                }],
                end_screenshot_png: None,
                state_json: None,
                note: None,
                tainted_by_debug: false,
                debug_mode: false,
            };
            let mut p = CoreReplayPlayer::from_bundle("t.repal".into(), bundle).unwrap();
            p.paused = paused;
            p
        };

        // Controls visible (paused): bottom strip is only 49px tall at 4K (3840x49 = ~752 KB vs 33 MB!).
        let p_controls = make_player(ENGINE_VERSION, true);
        let lay_4k = replay_bar_overlay_layout(3840, 2160, &p_controls);
        let bot = lay_4k.bottom.expect("bottom strip must exist");
        assert_eq!(
            bot,
            ReplayOverlayRect {
                x: 0,
                y: 2160 - (THIN_BAR_HEIGHT + CONTROLS_BAR_HEIGHT),
                w: 3840,
                h: THIN_BAR_HEIGHT + CONTROLS_BAR_HEIGHT,
            }
        );
        assert_eq!(lay_4k.top_warning, None);
        // Strip area must be < 3% of full 4K window area.
        assert!((bot.w * bot.h) * 40 < 3840 * 2160);

        let vp = overlay_rect_to_vp(bot, 3840, 2160);
        assert_eq!(vp[0], 0.0);
        assert!((vp[1] - (2111.0 / 2160.0)).abs() < 1e-5);
        assert_eq!(vp[2], 1.0);
        assert!((vp[3] - (49.0 / 2160.0)).abs() < 1e-5);

        // Render bottom strip into straight-alpha ARGB and verify translucent bar + opaque controls.
        let mut argb = vec![0u32; bot.w * bot.h];
        render_replay_bar_bottom_strip(&mut argb, bot, &p_controls);
        let top_row_alpha = (argb[0] >> 24) & 0xFF;
        assert!(top_row_alpha > 150 && top_row_alpha < 255);
        // Bottom-left progress bar row must also have non-zero alpha.
        let progress_alpha = (argb[(bot.h - 1) * bot.w] >> 24) & 0xFF;
        assert!(progress_alpha >= 165);

        // Controls auto-hidden: bottom strip shrinks to razor-thin 5px progress bar only!
        let mut p_hidden = make_player(ENGINE_VERSION, false);
        p_hidden.last_ui_activity =
            std::time::Instant::now() - std::time::Duration::from_secs(10);
        p_hidden.pointer_in_bottom = false;
        let lay_hidden = replay_bar_overlay_layout(1920, 1080, &p_hidden);
        assert_eq!(
            lay_hidden.bottom,
            Some(ReplayOverlayRect {
                x: 0,
                y: 1080 - THIN_BAR_HEIGHT,
                w: 1920,
                h: THIN_BAR_HEIGHT,
            })
        );

        // Legacy incompatible replay adds only a compact top warning pill strip.
        let p_legacy = make_player("0.3.8", true);
        let lay_legacy = replay_bar_overlay_layout(1920, 1080, &p_legacy);
        let top = lay_legacy
            .top_warning
            .expect("legacy replay must emit top warning pill strip");
        assert_eq!(top.y, 12);
        assert_eq!(top.h, 26);
        assert!(top.w < 1920);
        let mut top_argb = vec![0u32; top.w * top.h];
        render_replay_bar_top_warning_strip(&mut top_argb, top, &p_legacy);
        // Border pixel is opaque (alpha=255), interior background is translucent (alpha=210).
        assert_eq!((top_argb[0] >> 24) & 0xFF, 255);
        assert_eq!((top_argb[top.w + 2] >> 24) & 0xFF, 210);
    }

    #[test]
    fn wgsl_present_shader_compiles_when_adapter_available() {
        let instance = wgpu::Instance::default();
        let Some(adapter) = pollster::block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::default(),
                compatible_surface: None,
                force_fallback_adapter: false,
            },
        )) else {
            return; // skip in environments without any Vulkan/GL/Metal/DX12 adapter
        };
        let Ok((device, _queue)) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("repal-shader-test"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                    .using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::default(),
            },
            None,
        )) else {
            return;
        };
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("repal-present-shader-test"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(PRESENT_WGSL)),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(
                            std::mem::size_of::<PresentUniforms>() as u64,
                        ),
                    },
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let _pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Bgra8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let _overlay_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_overlay"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Bgra8Unorm,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let err = pollster::block_on(device.pop_error_scope());
        assert!(err.is_none(), "WGSL present pipeline validation error: {err:?}");
    }
}
