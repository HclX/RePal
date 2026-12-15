//! Desktop framebuffer presentation: GPU-accelerated fullscreen triangle via `wgpu` with
//! automatic fallback to CPU `softbuffer`.
//!
//! Override backend selection with `REPAL_PRESENT`:
//! - `REPAL_PRESENT=softbuffer`: force CPU `softbuffer`
//! - `REPAL_PRESENT=gpu`: prefer `wgpu` (including software Vulkan/GL adapters if needed)
//! - unset: try hardware `wgpu`, falling back to `softbuffer` automatically if unavailable

use crate::replay_ui::{render_replay_bar, CoreReplayPlayer};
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
"#;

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

pub struct WgpuPresenter {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    surface_size: (u32, u32),
    tex_format: wgpu::TextureFormat,
    max_tex_dim: u32,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler_nearest: wgpu::Sampler,
    sampler_linear: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,
    last_uniforms: Option<PresentUniforms>,
    fb_texture: Option<wgpu::Texture>,
    fb_tex_size: (u32, u32),
    bind_group_nearest: Option<wgpu::BindGroup>,
    bind_group_linear: Option<wgpu::BindGroup>,
    /// Lazy scratch buffers used ONLY while splash or replay bar (`&mut [u32]`) is active.
    scratch_u32: Vec<u32>,
    scratch_rgba: Vec<u8>,
    sx_lut: Vec<usize>,
    sx_lut_key: (usize, usize),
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
            bind_group_layout,
            sampler_nearest,
            sampler_linear,
            uniform_buf,
            last_uniforms: None,
            fb_texture: None,
            fb_tex_size: (0, 0),
            bind_group_nearest: None,
            bind_group_linear: None,
            scratch_u32: Vec::new(),
            scratch_rgba: Vec::new(),
            sx_lut: Vec::new(),
            sx_lut_key: (0, 0),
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

    fn upload_and_draw(
        &mut self,
        win_w: u32,
        win_h: u32,
        tex_w: u32,
        tex_h: u32,
        rgba_pixels: &[u8],
        vp: [f32; 4],
        use_linear: bool,
    ) {
        if win_w == 0 || win_h == 0 || tex_w == 0 || tex_h == 0 {
            return;
        }
        let expected_bytes = (tex_w as usize)
            .saturating_mul(tex_h as usize)
            .saturating_mul(4);
        if rgba_pixels.len() < expected_bytes {
            return;
        }
        self.resize(win_w, win_h);
        self.ensure_fb_texture(tex_w, tex_h);

        let Some(tex) = self.fb_texture.as_ref() else {
            return;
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

        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.surface.configure(&self.device, &self.surface_config);
                match self.surface.get_current_texture() {
                    Ok(f) => f,
                    Err(_) => return,
                }
            }
            Err(_) => return,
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
        }
        self.queue.submit(std::iter::once(encoder.finish()));
        frame.present();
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

    pub fn present_splash(&mut self, width: u32, height: u32, splash: &SplashState) {
        if width == 0 || height == 0 {
            return;
        }
        let (ow, oh) = self.clamp_overlay_size(width, height);
        let len = (ow as usize).saturating_mul(oh as usize);
        self.scratch_u32.resize(len, 0);
        render_splash(&mut self.scratch_u32, ow as usize, oh as usize, splash);
        u32_rgb_to_rgba_bytes(&self.scratch_u32, &mut self.scratch_rgba);
        let mut rgba = std::mem::take(&mut self.scratch_rgba);
        self.upload_and_draw(
            width,
            height,
            ow,
            oh,
            &rgba,
            [0.0, 0.0, 1.0, 1.0],
            ow != width || oh != height,
        );
        rgba.clear();
        self.scratch_rgba = rgba;
    }

    pub fn present_framebuffer(
        &mut self,
        width: u32,
        height: u32,
        fb: &Framebuffer,
        replay_bar: Option<&CoreReplayPlayer>,
    ) {
        if width == 0 || height == 0 || fb.width == 0 || fb.height == 0 {
            return;
        }
        if let Some(player) = replay_bar {
            // Replay bar alpha-blends in window pixel coordinates (matching `hit_test_replay_bar`).
            // Composite into scratch buffers only while the replay bar is active.
            let (ow, oh) = self.clamp_overlay_size(width, height);
            let len = (ow as usize).saturating_mul(oh as usize);
            self.scratch_u32.resize(len, 0);
            blit_fb_letterbox_u32(
                fb,
                &mut self.scratch_u32,
                ow as usize,
                oh as usize,
                &mut self.sx_lut,
                &mut self.sx_lut_key,
            );
            render_replay_bar(&mut self.scratch_u32, ow as usize, oh as usize, player);
            u32_rgb_to_rgba_bytes(&self.scratch_u32, &mut self.scratch_rgba);
            let mut rgba = std::mem::take(&mut self.scratch_rgba);
            self.upload_and_draw(
                width,
                height,
                ow,
                oh,
                &rgba,
                [0.0, 0.0, 1.0, 1.0],
                ow != width || oh != height,
            );
            rgba.clear();
            self.scratch_rgba = rgba;
            return;
        }

        // Release overlay scratch memory once splash/replay ends.
        if !self.scratch_u32.is_empty() || !self.scratch_rgba.is_empty() {
            self.scratch_u32 = Vec::new();
            self.scratch_rgba = Vec::new();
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
        self.upload_and_draw(width, height, fb.width, fb.height, &fb.pixels, vp, use_linear);
    }
}

pub enum DesktopPresenter {
    Gpu(WgpuPresenter),
    Softbuffer(SoftbufferPresenter),
}

impl DesktopPresenter {
    /// Initialize presenter according to `REPAL_PRESENT` (`"softbuffer"`, `"gpu"`, or auto GPU -> softbuffer fallback).
    pub fn new(win: Arc<Window>, log_perf: bool) -> Result<Self, String> {
        let env_val = std::env::var("REPAL_PRESENT").ok();
        let pref = parse_present_pref(env_val.as_deref());
        let presenter = match pref {
            PresentPref::Softbuffer => Self::Softbuffer(SoftbufferPresenter::new(win)?),
            PresentPref::Gpu | PresentPref::Auto => {
                let allow_sw = pref == PresentPref::Gpu;
                match WgpuPresenter::new(win.clone(), allow_sw) {
                    Ok(gpu) => Self::Gpu(gpu),
                    Err(err) => {
                        if log_perf || pref == PresentPref::Gpu {
                            eprintln!(
                                "[repal] GPU presenter unavailable ({err}); falling back to softbuffer"
                            );
                        }
                        Self::Softbuffer(SoftbufferPresenter::new(win)?)
                    }
                }
            }
        };
        if log_perf {
            match &presenter {
                Self::Gpu(g) => eprintln!("[perf] presenter={} [{}]", g.label, g.adapter_summary),
                Self::Softbuffer(_) => eprintln!("[perf] presenter=softbuffer"),
            }
        }
        Ok(presenter)
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Gpu(g) => &g.label,
            Self::Softbuffer(_) => "softbuffer",
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        match self {
            Self::Gpu(g) => g.resize(width, height),
            Self::Softbuffer(s) => s.resize(width, height),
        }
    }

    pub fn present_splash(&mut self, width: u32, height: u32, splash: &SplashState) {
        match self {
            Self::Gpu(g) => g.present_splash(width, height, splash),
            Self::Softbuffer(s) => s.present_splash(width, height, splash),
        }
    }

    pub fn present_framebuffer(
        &mut self,
        width: u32,
        height: u32,
        fb: &Framebuffer,
        replay_bar: Option<&CoreReplayPlayer>,
    ) {
        match self {
            Self::Gpu(g) => g.present_framebuffer(width, height, fb, replay_bar),
            Self::Softbuffer(s) => s.present_framebuffer(width, height, fb, replay_bar),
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
        let err = pollster::block_on(device.pop_error_scope());
        assert!(err.is_none(), "WGSL present pipeline validation error: {err:?}");
    }
}
