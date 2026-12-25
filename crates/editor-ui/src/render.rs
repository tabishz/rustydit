//! wgpu surface, glyph atlas, and the single quad pipeline that draws
//! both text glyphs (sampled from the atlas) and solid rectangles
//! (selection, caret, gutter backgrounds) — one draw call per frame.
//!
//! The glyph atlas is persistent across frames (Phase 5): rasterised
//! glyphs are shelf-packed append-only and cached by cosmic-text
//! `CacheKey`, so identical frames reuse entries and upload nothing.
//! The GPU texture is updated only for the dirty rect of newly
//! packed glyphs. When the atlas fills, the renderer drops further
//! glyphs for that frame and the atlas is fully reset at the next
//! frame boundary (see `Atlas::take_needs_reset`). Vertex/index
//! buffers stay per-frame.

use std::borrow::Cow;
use std::collections::HashMap;

use cosmic_text::CacheKey;
use wgpu::util::DeviceExt;

/// Atlas dimensions in texels (square, power of two for mip-free
/// sampling cleanliness; the sampler is linear, no mipmaps).
pub const ATLAS_SIZE: u32 = 2048;

/// One textured quad vertex: pixel-space position, atlas UV, colour.
#[derive(Debug, Clone, Copy)]
pub struct Vertex {
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

impl Vertex {
    /// Serialises to the 32-byte little-endian vertex layout the
    /// pipeline declares (2 + 2 + 4 f32 attributes).
    fn to_bytes(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        let mut write = |offset: usize, values: &[f32]| {
            for (i, v) in values.iter().enumerate() {
                out[offset + i * 4..offset + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        };
        write(0, &self.pos);
        write(8, &self.uv);
        write(16, &self.color);
        out
    }
}

/// Accumulates quads for one frame; converted to GPU buffers at draw.
#[derive(Debug, Default)]
pub struct Quads {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
}

impl Quads {
    /// A new, empty quad list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether no quads have been accumulated.
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// Adds a solid-colour rectangle (samples the atlas's reserved
    /// white texel at texel (0,0), so the result is exactly `color`).
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: [f32; 4]) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let uv = white_uv();
        self.quad(x, y, w, h, uv, uv, color);
    }

    /// Adds a textured rectangle with corners `uv_min`/`uv_max` in the
    /// atlas multiplied by `color` (glyphs: the mask colour).
    #[allow(clippy::too_many_arguments)]
    pub fn textured(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        uv_min: [f32; 2],
        uv_max: [f32; 2],
        color: [f32; 4],
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        self.quad(x, y, w, h, uv_min, uv_max, color);
    }

    #[allow(clippy::too_many_arguments)]
    fn quad(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        uv_min: [f32; 2],
        uv_max: [f32; 2],
        color: [f32; 4],
    ) {
        let base = self.vertices.len() as u32;
        let corners = [
            Vertex {
                pos: [x, y],
                uv: uv_min,
                color,
            },
            Vertex {
                pos: [x + w, y],
                uv: [uv_max[0], uv_min[1]],
                color,
            },
            Vertex {
                pos: [x, y + h],
                uv: [uv_min[0], uv_max[1]],
                color,
            },
            Vertex {
                pos: [x + w, y + h],
                uv: uv_max,
                color,
            },
        ];
        self.vertices.extend_from_slice(&corners);
        // 0=top-left, 1=top-right, 2=bottom-left, 3=bottom-right.
        self.indices
            .extend_from_slice(&[base, base + 1, base + 2, base + 1, base + 3, base + 2]);
    }

    fn vertex_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.vertices.len() * 32);
        for v in &self.vertices {
            out.extend_from_slice(&v.to_bytes());
        }
        out
    }

    fn index_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.indices.len() * 4);
        for i in &self.indices {
            out.extend_from_slice(&i.to_le_bytes());
        }
        out
    }
}

/// UV of the centre of the reserved white texel at atlas (0, 0).
fn white_uv() -> [f32; 2] {
    [0.5 / ATLAS_SIZE as f32, 0.5 / ATLAS_SIZE as f32]
}

/// CPU-side RGBA glyph atlas with simple shelf packing, persistent
/// across frames. Texel (0,0) is reserved white (sampled by solid
/// rects), and glyphs are packed after a 1-texel padding gutter so
/// linear filtering does not bleed neighbouring glyphs. Packed
/// glyphs are cached by [`CacheKey`] in `entries`; the cache is
/// only cleared by [`Atlas::reset`] (atlas full, or explicit
/// invalidation). Glyph rasters are alpha masks / colour bitmaps
/// independent of the theme, so theme changes never invalidate
/// entries; a font or size change produces different cache keys
/// and simply packs new entries.
pub struct Atlas {
    pixels: Vec<u8>,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
    /// Packed glyphs by rasterisation key: (x, y, w, h) in texels.
    entries: HashMap<CacheKey, (u32, u32, u32, u32)>,
    /// Texel rect `(x0, y0, x1, y1)` (exclusive max) changed since
    /// the last GPU upload; `None` = clean, upload nothing.
    dirty: Option<(u32, u32, u32, u32)>,
    /// Set by the caller when packing fails mid-frame; consumed at
    /// the next frame boundary via [`Atlas::take_needs_reset`].
    needs_reset: bool,
}

impl Atlas {
    /// A cleared (transparent black, white texel at origin) atlas.
    /// The whole texture starts dirty so the first frame uploads it.
    pub fn new() -> Self {
        let mut atlas = Self {
            pixels: vec![0; (ATLAS_SIZE * ATLAS_SIZE * 4) as usize],
            cursor_x: 0,
            cursor_y: 0,
            row_height: 0,
            entries: HashMap::new(),
            dirty: None,
            needs_reset: false,
        };
        atlas.reset();
        atlas
    }

    /// Fully clears the atlas: pixels, packing cursor, and the
    /// glyph-entry cache. The whole texture is marked dirty for
    /// re-upload. Called at startup and at a frame boundary after
    /// the atlas filled up mid-frame — never mid-frame, which would
    /// invalidate UVs of quads already emitted for that frame.
    pub fn reset(&mut self) {
        for px in self.pixels.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[0, 0, 0, 0]);
        }
        // Reserved white texel at (0,0) for solid rects.
        self.pixels[0..4].copy_from_slice(&[255, 255, 255, 255]);
        self.cursor_x = 1;
        self.cursor_y = 0;
        self.row_height = 1;
        self.entries.clear();
        self.dirty = Some((0, 0, ATLAS_SIZE, ATLAS_SIZE));
        self.needs_reset = false;
    }

    /// Records that packing failed (atlas full); the caller resets
    /// at the next frame boundary. See [`Atlas::take_needs_reset`].
    pub fn mark_full(&mut self) {
        self.needs_reset = true;
    }

    /// Returns (and clears) the reset request set by
    /// [`Atlas::mark_full`].
    pub fn take_needs_reset(&mut self) -> bool {
        let taken = self.needs_reset;
        self.needs_reset = false;
        taken
    }

    /// The packed texel rect `(x, y, w, h)` for a previously
    /// inserted glyph, or `None` when it must be rasterised.
    pub fn glyph_entry(&self, key: &CacheKey) -> Option<(u32, u32, u32, u32)> {
        self.entries.get(key).copied()
    }

    /// Number of cached glyph entries (diagnostics/tests).
    #[allow(dead_code)]
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Caches a packed glyph's texel rect under `key` and marks
    /// its region dirty for GPU upload.
    pub fn insert_glyph(&mut self, key: CacheKey, x: u32, y: u32, w: u32, h: u32) {
        self.entries.insert(key, (x, y, w, h));
        self.union_dirty(x, y, x.saturating_add(w), y.saturating_add(h));
    }

    /// The texel rect `(x0, y0, x1, y1)` to upload, or `None` when
    /// nothing changed since the last upload.
    pub fn dirty_rect(&self) -> Option<(u32, u32, u32, u32)> {
        self.dirty
    }

    /// Marks the atlas clean after a GPU upload of `dirty_rect`.
    pub fn clear_dirty(&mut self) {
        self.dirty = None;
    }

    fn union_dirty(&mut self, x0: u32, y0: u32, x1: u32, y1: u32) {
        let rect = (
            x0.min(ATLAS_SIZE),
            y0.min(ATLAS_SIZE),
            x1.min(ATLAS_SIZE),
            y1.min(ATLAS_SIZE),
        );
        self.dirty = Some(match self.dirty {
            Some((dx0, dy0, dx1, dy1)) => (
                dx0.min(rect.0),
                dy0.min(rect.1),
                dx1.max(rect.2),
                dy1.max(rect.3),
            ),
            None => rect,
        });
    }

    /// Raw RGBA pixels, row-major, `ATLAS_SIZE` texels per row.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Reserves a `w`x`h` region (plus 1-texel padding); returns its
    /// top-left texel coordinate, or `None` when the atlas is full.
    pub fn pack(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 {
            return Some((0, 0));
        }
        let need_w = w + 1;
        let need_h = h + 1;
        if self.cursor_x + need_w > ATLAS_SIZE {
            self.cursor_x = 0;
            self.cursor_y += self.row_height;
            self.row_height = 0;
        }
        if self.cursor_y + need_h > ATLAS_SIZE {
            return None;
        }
        let origin = (self.cursor_x, self.cursor_y);
        self.cursor_x += need_w;
        self.row_height = self.row_height.max(need_h);
        Some(origin)
    }

    /// Writes an alpha-mask glyph (`data` is `w*h` coverage bytes).
    pub fn put_mask(&mut self, x: u32, y: u32, w: u32, h: u32, data: &[u8]) {
        self.union_dirty(x, y, x.saturating_add(w), y.saturating_add(h));
        for row in 0..h {
            for col in 0..w {
                let alpha = data.get((row * w + col) as usize).copied().unwrap_or(0);
                self.put_pixel(x + col, y + row, [255, 255, 255, alpha]);
            }
        }
    }

    /// Writes a colour glyph (`data` is `w*h` RGBA bytes).
    pub fn put_color(&mut self, x: u32, y: u32, w: u32, h: u32, data: &[u8]) {
        self.union_dirty(x, y, x.saturating_add(w), y.saturating_add(h));
        for row in 0..h {
            for col in 0..w {
                let i = ((row * w + col) * 4) as usize;
                let px = [
                    data.get(i).copied().unwrap_or(0),
                    data.get(i + 1).copied().unwrap_or(0),
                    data.get(i + 2).copied().unwrap_or(0),
                    data.get(i + 3).copied().unwrap_or(0),
                ];
                self.put_pixel(x + col, y + row, px);
            }
        }
    }

    fn put_pixel(&mut self, x: u32, y: u32, px: [u8; 4]) {
        if x >= ATLAS_SIZE || y >= ATLAS_SIZE {
            return;
        }
        let i = ((y * ATLAS_SIZE + x) * 4) as usize;
        self.pixels[i..i + 4].copy_from_slice(&px);
    }

    /// UV rectangle for a packed glyph region.
    pub fn uv_rect(&self, x: u32, y: u32, w: u32, h: u32) -> ([f32; 2], [f32; 2]) {
        let s = ATLAS_SIZE as f32;
        (
            [x as f32 / s, y as f32 / s],
            [(x + w) as f32 / s, (y + h) as f32 / s],
        )
    }
}

impl Default for Atlas {
    fn default() -> Self {
        Self::new()
    }
}

const SHADER: &str = r#"
struct Uniforms {
    resolution: vec2<f32>,
}
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var<uniform> uni: Uniforms;

struct VertexInput {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
}
struct VertexOutput {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
}
@vertex
fn vs(input: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    // Pixel space is top-left origin with y down; clip space y is up,
    // so the y axis must be flipped (x stays left-to-right).
    out.clip = vec4<f32>(
        vec2<f32>(
            (input.pos.x / uni.resolution.x) * 2.0 - 1.0,
            1.0 - (input.pos.y / uni.resolution.y) * 2.0,
        ),
        0.0,
        1.0,
    );
    out.uv = input.uv;
    out.color = input.color;
    return out;
}
@fragment
fn fs(input: VertexOutput) -> @location(0) vec4<f32> {
    let t = textureSample(tex, samp, input.uv);
    return vec4<f32>(input.color.rgb * t.rgb, input.color.a * t.a);
}
"#;

/// wgpu device/queue/surface plus the quad pipeline and glyph atlas
/// texture. Created once when the window is realised; only the
/// surface is reconfigured on resize.
pub struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    atlas_texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    uniform_buffer: wgpu::Buffer,
}

impl Gpu {
    /// Initialises wgpu on `window` (must be the `Arc<Window>` that
    /// owns the surface). Blocks on adapter/device futures with
    /// pollster — setup only, never per frame.
    pub fn new(
        window: std::sync::Arc<winit::window::Window>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("editor-ui device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
                default_queue: wgpu::QueueDescriptor { label: None },
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
            }))?;

        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        // Prefer a non-sRGB surface format: colours enter the
        // renderer as authored sRGB bytes (`byte / 255.0`), so an
        // sRGB surface would re-encode them linear->sRGB on output
        // and wash every theme out (Dracula `#282a36` displayed as
        // `#6f717f`). A plain Unorm surface stores the bytes as-is.
        let format = caps
            .formats
            .iter()
            .find(|f| !f.has_srgb_suffix())
            .copied()
            .unwrap_or(caps.formats[0]);
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            caps.present_modes[0]
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode: caps.alpha_modes[0],
            color_space: wgpu::SurfaceColorSpace::Auto,
            view_formats: Vec::new(),
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let atlas_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_SIZE,
                height: ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame uniforms"),
            size: 8,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("atlas bind group layout"),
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
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(8),
                    },
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("atlas bind group"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &atlas_texture.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform_buffer.as_entire_binding(),
                },
            ],
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("quad shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER)),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quad pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("quad pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 32,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            offset: 0,
                            shader_location: 0,
                            format: wgpu::VertexFormat::Float32x2,
                        },
                        wgpu::VertexAttribute {
                            offset: 8,
                            shader_location: 1,
                            format: wgpu::VertexFormat::Float32x2,
                        },
                        wgpu::VertexAttribute {
                            offset: 16,
                            shader_location: 2,
                            format: wgpu::VertexFormat::Float32x4,
                        },
                    ],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::SrcAlpha,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState {
                count: 1,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            cache: None,
            multiview_mask: None,
        });

        Ok(Self {
            surface,
            device,
            queue,
            config,
            pipeline,
            atlas_texture,
            bind_group,
            uniform_buffer,
        })
    }

    /// Reconfigures the surface for a new physical size (no-op for
    /// zero sizes, which macOS reports transiently while resizing).
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || (width == self.config.width && height == self.config.height)
        {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }

    /// Uploads the atlas's dirty rect (nothing when the atlas is
    /// clean — the common case for an unchanged frame) plus the
    /// resolution uniform, then draws `quads` cleared to
    /// `clear_color`. Transient surface states
    /// (timeout/outdated/lost) reconfigure or skip the frame instead
    /// of erroring, matching standard wgpu practice.
    pub fn render(&mut self, quads: &Quads, atlas: &mut Atlas, clear_color: [f32; 4]) {
        if self.config.width == 0 || self.config.height == 0 {
            return;
        }
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f)
            | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            _ => return,
        };

        // Upload only the dirty texel rect (rows are strided by the
        // full atlas row width in the CPU pixel buffer). A clean
        // atlas — every glyph already on the GPU — uploads nothing.
        if let Some((x0, y0, x1, y1)) = atlas.dirty_rect() {
            let (w, h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
            if w > 0 && h > 0 {
                let offset = ((y0 * ATLAS_SIZE + x0) * 4) as usize;
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &self.atlas_texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d { x: x0, y: y0, z: 0 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &atlas.pixels()[offset..],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(ATLAS_SIZE * 4),
                        rows_per_image: Some(h),
                    },
                    wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                );
            }
            atlas.clear_dirty();
        }
        self.queue.write_buffer(
            &self.uniform_buffer,
            0,
            &[self.config.width as f32, self.config.height as f32]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>(),
        );

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("editor frame"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("editor pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(clear_color[0]),
                            g: f64::from(clear_color[1]),
                            b: f64::from(clear_color[2]),
                            a: f64::from(clear_color[3]),
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                multiview_mask: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if !quads.is_empty() {
                let vertex_bytes = quads.vertex_bytes();
                let index_bytes = quads.index_bytes();
                let vertex_buffer =
                    self.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("frame vertices"),
                            contents: &vertex_bytes,
                            usage: wgpu::BufferUsages::VERTEX,
                        });
                let index_buffer =
                    self.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("frame indices"),
                            contents: &index_bytes,
                            usage: wgpu::BufferUsages::INDEX,
                        });
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_vertex_buffer(0, vertex_buffer.slice(..));
                pass.set_index_buffer(index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..quads.indices.len() as u32, 0, 0..1);
            }
        }
        self.queue.submit(std::iter::once(encoder.finish()));
        self.queue.present(frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quads_emit_two_triangles_each() {
        let mut quads = Quads::new();
        quads.rect(0.0, 0.0, 10.0, 10.0, [1.0, 1.0, 1.0, 1.0]);
        quads.rect(5.0, 5.0, 0.0, 10.0, [1.0, 1.0, 1.0, 1.0]); // degenerate: skipped
        assert_eq!(quads.indices.len(), 6);
        assert_eq!(quads.vertices.len(), 4);
    }

    #[test]
    fn shader_flips_y_for_clip_space() {
        // Pixel y grows downward, clip-space y grows upward; without
        // the flip the whole canvas renders upside down (regression
        // caught by screenshot smoke test, 2026-12-23).
        assert!(
            SHADER.contains("1.0 - (input.pos.y / uni.resolution.y) * 2.0"),
            "vertex shader must flip y into clip space"
        );
    }

    #[test]
    fn atlas_packing_starts_after_white_texel_and_wraps_rows() {
        let mut atlas = Atlas::new();
        assert_eq!(atlas.pixels()[0..4], [255, 255, 255, 255]);
        let first = atlas.pack(10, 10).expect("fits");
        assert_eq!(first, (1, 0));
        // Fill the row, then confirm wrap to the next shelf.
        let mut placed = None;
        for _ in 0..300 {
            placed = atlas.pack(50, 10);
        }
        let (x, y) = placed.expect("still fits");
        assert!(x < ATLAS_SIZE && y > 0, "wrapped to a later row: ({x},{y})");
    }

    fn test_key(glyph_id: u16) -> CacheKey {
        CacheKey {
            font_id: fontdb::ID::dummy(),
            glyph_id,
            font_size_bits: 13.5f32.to_bits(),
            x_bin: cosmic_text::SubpixelBin::Zero,
            y_bin: cosmic_text::SubpixelBin::Zero,
            font_weight: fontdb::Weight::NORMAL,
            flags: cosmic_text::CacheKeyFlags::empty(),
        }
    }

    /// Simulates one frame's glyph placement for a fixed glyph set:
    /// cache hits reuse the entry (no pack, no growth); misses pack
    /// + rasterise + insert, exactly like `GlyphRenderer::glyph`.
    fn place_frame(atlas: &mut Atlas, glyphs: &[u16]) -> Vec<(u32, u32)> {
        let mut origins = Vec::new();
        for &g in glyphs {
            let key = test_key(g);
            if let Some((x, y, _, _)) = atlas.glyph_entry(&key) {
                origins.push((x, y));
                continue;
            }
            let (x, y) = atlas.pack(8, 10).expect("fits");
            atlas.put_mask(x, y, 8, 10, &[200u8; 80]);
            atlas.insert_glyph(key, x, y, 8, 10);
            origins.push((x, y));
        }
        origins
    }

    #[test]
    fn repeated_identical_frames_reuse_atlas_entries_without_growth() {
        let mut atlas = Atlas::new();
        atlas.clear_dirty(); // pretend the empty atlas was uploaded
        let glyphs: Vec<u16> = (32..90).collect();
        let first = place_frame(&mut atlas, &glyphs);
        let count_after_first = atlas.entry_count();
        assert!(atlas.dirty_rect().is_some(), "new glyphs are dirty");
        atlas.clear_dirty();

        let second = place_frame(&mut atlas, &glyphs);
        assert_eq!(first, second, "same glyphs, same texels");
        assert_eq!(
            atlas.entry_count(),
            count_after_first,
            "second identical frame packs nothing new"
        );
        assert_eq!(atlas.dirty_rect(), None, "nothing to upload");
    }

    #[test]
    fn atlas_full_marks_reset_and_reset_clears_entries() {
        let mut atlas = Atlas::new();
        let key = test_key(65);
        let (x, y) = atlas.pack(8, 10).expect("fits");
        atlas.insert_glyph(key, x, y, 8, 10);
        assert_eq!(atlas.entry_count(), 1);
        assert!(!atlas.take_needs_reset());
        atlas.mark_full();
        assert!(atlas.take_needs_reset());
        assert!(!atlas.take_needs_reset(), "flag is consumed once");
        atlas.reset();
        assert_eq!(atlas.entry_count(), 0);
        assert_eq!(atlas.glyph_entry(&key), None);
        assert_eq!(
            atlas.dirty_rect(),
            Some((0, 0, ATLAS_SIZE, ATLAS_SIZE)),
            "reset re-uploads the whole texture"
        );
        assert_eq!(atlas.pixels()[0..4], [255, 255, 255, 255]);
    }
}
