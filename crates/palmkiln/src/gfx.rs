//! wgpu (Metal on Apple) renderer. One pipeline, one instance buffer, one draw
//! call per batch. 20k sprites cost a single 640 KB upload per frame.

use crate::sprite::{Uv, Cam, CamUniform, Frame, Sprite, TexId};
use crate::terrain;
use std::sync::Arc;

const SHADER: &str = r#"
struct Cam { scale: vec2<f32>, offset: vec2<f32> };
@group(0) @binding(0) var<uniform> cam: Cam;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

struct VIn {
    @builtin(vertex_index) vi: u32,
    @location(0) pos: vec2<f32>,
    @location(1) size: vec2<f32>,
    @location(2) uv: vec4<f32>,
    @location(3) color: vec4<f32>,
    @location(4) rot: f32,
};
struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs(v: VIn) -> VOut {
    let corner = vec2<f32>(f32(v.vi & 1u), f32(v.vi >> 1u));
    let local = (corner - vec2<f32>(0.5, 0.5)) * v.size;
    let c = cos(v.rot);
    let s = sin(v.rot);
    let p = v.pos + vec2<f32>(local.x * c - local.y * s, local.x * s + local.y * c);
    var o: VOut;
    o.clip = vec4<f32>(p * cam.scale + cam.offset, 0.0, 1.0);
    o.uv = mix(v.uv.xy, v.uv.zw, corner);
    o.color = v.color;
    return o;
}

@fragment
fn fs(i: VOut) -> @location(0) vec4<f32> {
    return textureSample(tex, samp, i.uv) * i.color;
}
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Linear,
    Nearest,
}

struct Tex {
    texture: Arc<wgpu::Texture>,
    bind: wgpu::BindGroup,
    w: u32,
    h: u32,
    /// ASTC or BC7: one byte a texel instead of four (for `stats`).
    compressed: bool,
    /// Its normal map, for 2D lights (`set_normal_map`).
    normal: Option<wgpu::BindGroup>,
}

/// The first batch 2D lights don't reach: after `Frame::end_lit`, or the world.
fn lit_end(frame: &Frame) -> usize {
    let n = frame.batches.len();
    let world = frame.world_end().unwrap_or(n).min(n);
    frame.lit_end().unwrap_or(world).min(world)
}

/// What the renderer holds and drew (`Renderer::stats`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RenderStats {
    /// Live textures (aliases of one texture counted once).
    pub textures: u32,
    /// Their memory, mip levels included.
    pub texture_bytes: u64,
    /// Sprite draw calls in the last frame drawn.
    pub draws: u32,
}

/// The engine's own panel (`PK_PERF`), drawn over the frame with the 5x7 font.
struct Overlay {
    bind: wgpu::BindGroup,
    font: crate::font::Font,
    white: Uv,
    cam: wgpu::Buffer,
    cam_bind: wgpu::BindGroup,
    instances: wgpu::Buffer,
    cap: u64,
    sprites: Vec<Sprite>,
}

pub struct Renderer {
    pub device: wgpu::Device,
    /// Sprite draw calls in the last frame drawn (`stats`).
    draws: std::cell::Cell<u32>,
    overlay: Option<Overlay>,
    pub queue: wgpu::Queue,
    /// Makes a new surface when the window is replaced (`replace_surface`).
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    instance: wgpu::Instance,
    /// `None` for an offscreen renderer (`Renderer::offscreen`).
    surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    /// Blend modes and custom sprite shaders (`Frame::set_material`).
    fx: crate::fx2d::SpriteFx,
    /// 2D lights and post-processing, made the first time a frame uses them.
    fx2d: Option<crate::post2d::Fx2dGpu>,
    tex_layout: wgpu::BindGroupLayout,
    world_buf: wgpu::Buffer,
    ui_buf: wgpu::Buffer,
    world_bind: wgpu::BindGroup,
    ui_bind: wgpu::BindGroup,
    instances: wgpu::Buffer,
    capacity: u64,
    /// Reused, already-mapped staging memory for the per-frame uploads (sprites, cameras,
    /// terrain uniform). `queue.write_buffer` created a new Metal buffer for them every
    /// frame (about a fifth of the main thread on the Mac in a busy scene).
    belt: wgpu::util::StagingBelt,
    textures: Vec<Option<Tex>>,
    linear: wgpu::Sampler,
    linear_mip: wgpu::Sampler,
    nearest: wgpu::Sampler,
    pub adapter_name: String,
    cam_layout: wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
    terrain_pipeline: Option<(wgpu::RenderPipeline, wgpu::BindGroupLayout)>,
    extended_terrain_pipeline:
        Option<(wgpu::RenderPipeline, wgpu::BindGroupLayout)>,
    terrain_extension_source: Option<&'static str>,
    terrains: Vec<Option<Terrain>>,
    /// `PK_GPU_TIMING=1`: GPU time of the frame's passes, from timestamp queries.
    timer: Option<GpuTimer>,
    /// `PK_BENCH_OFFSCREEN=1`: frames go to this texture instead of the window.
    offscreen: Option<Offscreen>,
    /// The 3D renderer, made the first time a game uses 3D.
    #[cfg(feature = "3d")]
    r3d: Option<crate::gfx3d::Renderer3D>,
    /// The device was created with timestamp queries (for `set_scene_gpu_budget`).
    #[cfg(feature = "3d")]
    timestamps: bool,
    /// `set_scene_gpu_budget`: the 3D scene's resolution follows the GPU time.
    #[cfg(feature = "3d")]
    dynres: Option<DynamicScale>,
    #[cfg(feature = "3d")]
    cfg3d: crate::gfx3d::Scene3DConfig,
    /// The GPU can render, blend and resolve `Rg11b10Ufloat` with 4x MSAA.
    #[cfg(feature = "3d")]
    hdr_compact: bool,
    #[cfg(feature = "pbr")]
    pbr: Option<crate::pbr_gpu::PbrRenderer>,
    #[cfg(feature = "pbr")]
    pbr_cfg: crate::pbr::PbrConfig,
    #[cfg(feature = "ktx2")]
    pbr_caps: crate::ktx2::TextureCaps,
    /// One sprite per PBR view for its backdrop, and the camera that maps 0..1 to the view.
    #[cfg(feature = "pbr")]
    backdrops: (wgpu::Buffer, u64, wgpu::BindGroup),
}

/// Measures the GPU time of the main pass with two timestamps per frame. Each frame writes
/// its own query set; the next frame resolves it (Metal writes the end-of-pass sample after
/// the pass, too late for a resolve in the same command buffer) and maps it a few frames
/// later, so the CPU never waits for the GPU.
struct GpuTimer {
    slots: Vec<TimerSlot>,
    resolve: wgpu::Buffer,
    /// Slot this frame's pass writes (none free: this frame isn't timed).
    current: Option<usize>,
    /// Nanoseconds per timestamp tick.
    period: f64,
    /// Main-pass milliseconds of the frames since the last log line.
    window: Vec<f32>,
    /// Every timed frame since the last `Renderer::drain_gpu_ms` (for `PK_BENCH`).
    fresh: Vec<f32>,
    last_ms: Option<f32>,
    /// Frames measured so far (lets a reader tell a new sample from the last one).
    samples: u64,
    /// Print the `[gpu]` line every 2 s (`PK_GPU_TIMING`).
    log: bool,
    since: std::time::Instant,
    /// Number of the next frame, and the end timestamp of the latest timed one read back.
    next_seq: u64,
    prev_end: Option<(u64, u64)>,
    /// Timestamps read back this call: (frame number, begin, end), sorted before use.
    done: Vec<(u64, u64, u64)>,
}

/// Offscreen target for benchmarks that must run with the screen locked or the window
/// hidden, where the window can't present.
struct Offscreen {
    view: Option<(wgpu::TextureView, u32, u32)>,
    /// The previous frame's submission: waited for before the next, so at most two frames
    /// are in flight, as with a window.
    prev: Option<wgpu::SubmissionIndex>,
}

struct TimerSlot {
    set: wgpu::QuerySet,
    read: wgpu::Buffer,
    state: SlotState,
    /// Which timed frame wrote it.
    seq: u64,
}

enum SlotState {
    Free,
    /// The pass wrote its timestamps; resolve them in the next command buffer.
    Written,
    /// Resolved and copied; map after this submit.
    Copied,
    /// Mapping; the flag is set once the data can be read.
    Mapping(Arc<std::sync::atomic::AtomicBool>),
}

impl GpuTimer {
    const SLOTS: usize = 4;

    fn new(device: &wgpu::Device, queue: &wgpu::Queue, log: bool) -> GpuTimer {
        let slots = (0..Self::SLOTS)
            .map(|_| TimerSlot {
                set: device.create_query_set(&wgpu::QuerySetDescriptor { label: Some("gpu timing"), ty: wgpu::QueryType::Timestamp, count: 2 }),
                read: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gpu timing read"),
                    size: 16,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                }),
                state: SlotState::Free,
                seq: 0,
            })
            .collect();
        let resolve = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu timing resolve"),
            size: wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT * Self::SLOTS as u64,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        GpuTimer {
            slots,
            resolve,
            current: None,
            period: queue.get_timestamp_period() as f64,
            window: Vec::with_capacity(256),
            fresh: Vec::with_capacity(256),
            last_ms: None,
            samples: 0,
            log,
            since: std::time::Instant::now(),
            next_seq: 0,
            prev_end: None,
            done: Vec::with_capacity(Self::SLOTS),
        }
    }

    /// Start of a frame: collect finished readbacks, resolve last frame's timestamps into
    /// `enc`, and pick a free slot for this frame.
    fn begin(&mut self, device: &wgpu::Device, enc: &mut wgpu::CommandEncoder) {
        let _ = device.poll(wgpu::PollType::Poll);
        for (i, slot) in self.slots.iter_mut().enumerate() {
            match &slot.state {
                SlotState::Mapping(flag) if flag.load(std::sync::atomic::Ordering::Acquire) => {
                    let t: [u64; 2] = {
                        let data = slot.read.slice(..).get_mapped_range().expect("gpu timing map");
                        bytemuck::pod_read_unaligned(&data[..16])
                    };
                    slot.read.unmap();
                    slot.state = SlotState::Free;
                    if t[1] > t[0] {
                        self.done.push((slot.seq, t[0], t[1]));
                    }
                }
                SlotState::Written => {
                    let at = wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT * i as u64;
                    enc.resolve_query_set(&slot.set, 0..2, &self.resolve, at);
                    enc.copy_buffer_to_buffer(&self.resolve, at, &slot.read, 0, 16);
                    slot.state = SlotState::Copied;
                }
                _ => {}
            }
        }
        // A pass's span can overlap the next frame's on Apple GPUs (one frame's fragments
        // run while the next one's vertices start), so under load the span is longer than
        // the frame. A frame's cost is its span, but no more than the time since the frame
        // before it finished.
        self.done.sort_unstable_by_key(|d| d.0);
        for i in 0..self.done.len() {
            let (seq, t0, t1) = self.done[i];
            let mut ticks = t1 - t0;
            if let Some((ps, pe)) = self.prev_end {
                // Frames in between that weren't timed share the gap.
                if seq > ps && t1 > pe {
                    ticks = ticks.min((t1 - pe) / (seq - ps));
                }
            }
            self.prev_end = Some((seq, t1));
            let ms = (ticks as f64 * self.period / 1.0e6) as f32;
            self.last_ms = Some(ms);
            self.samples += 1;
            if self.log {
                self.window.push(ms);
            }
            if self.fresh.len() < 4096 {
                self.fresh.push(ms);
            }
        }
        self.done.clear();
        self.current = self.slots.iter().position(|s| matches!(s.state, SlotState::Free));
        // Every frame gets a number, timed or not.
        if let Some(i) = self.current {
            self.slots[i].seq = self.next_seq;
        }
        self.next_seq += 1;
        if self.since.elapsed().as_secs_f32() >= 2.0 && !self.window.is_empty() {
            let w = &mut self.window;
            w.sort_by(|a, b| a.total_cmp(b));
            let avg = w.iter().sum::<f32>() / w.len() as f32;
            let p95 = w[(w.len() * 95 / 100).min(w.len() - 1)];
            println!("[gpu] frames={} pass avg={avg:.3}ms p95={p95:.3}ms max={:.3}ms", w.len(), w[w.len() - 1]);
            w.clear();
            self.since = std::time::Instant::now();
        }
    }

    /// Timestamp writes for a pass that starts (`begin`) and/or ends (`end`) the timed span.
    fn writes(&self, begin: bool, end: bool) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let i = self.current?;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.slots[i].set,
            beginning_of_pass_write_index: begin.then_some(0),
            end_of_pass_write_index: end.then_some(1),
        })
    }

    /// After submit: map what this frame copied, and mark this frame's slot written.
    fn submitted(&mut self) {
        for slot in &mut self.slots {
            if matches!(slot.state, SlotState::Copied) {
                let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let f = flag.clone();
                slot.read.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                    if r.is_ok() {
                        f.store(true, std::sync::atomic::Ordering::Release);
                    }
                });
                slot.state = SlotState::Mapping(flag);
            }
        }
        if let Some(i) = self.current.take() {
            self.slots[i].state = SlotState::Written;
        }
    }
}

/// The controller behind `Renderer::set_scene_gpu_budget`.
#[cfg(feature = "3d")]
struct DynamicScale {
    budget: f32,
    min: f32,
    /// Smoothed GPU milliseconds.
    avg: Option<f32>,
    seen: u64,
    last_change: Option<std::time::Instant>,
}

#[cfg(feature = "3d")]
impl DynamicScale {
    const STEP: f32 = 0.05;
    const HOLD: f32 = 0.5;

    fn new(budget: f32, min: f32, seen: u64) -> DynamicScale {
        DynamicScale { budget: budget.max(0.1), min: min.clamp(0.4, 1.0), avg: None, seen, last_change: None }
    }

    /// Feed one GPU time; returns a new scale when it should change.
    fn update(&mut self, ms: f32, scale: f32, now: std::time::Instant) -> Option<f32> {
        let avg = match self.avg {
            Some(a) => a * 0.9 + ms * 0.1,
            None => ms,
        };
        self.avg = Some(avg);
        if self.last_change.is_some_and(|t| now.duration_since(t).as_secs_f32() < Self::HOLD) {
            return None;
        }
        let q = |s: f32| (s / Self::STEP).round() * Self::STEP;
        let next = if avg > self.budget {
            // GPU time goes with the pixel count, the square of the scale.
            let want = scale * (self.budget / avg).sqrt();
            q(want.max(scale - 2.0 * Self::STEP)).min(scale - Self::STEP)
        } else if avg < self.budget * 0.75 {
            scale + Self::STEP
        } else {
            return None;
        };
        let next = q(next.clamp(self.min, 1.0));
        if (next - scale).abs() < 1e-3 {
            return None;
        }
        self.last_change = Some(now);
        // A changed resolution changes the GPU time; start the average again.
        self.avg = None;
        Some(next)
    }
}

struct Terrain {
    bind: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    size: [f32; 2],
    repeat: f32,
    extension: Option<wgpu::Texture>,
}

impl Renderer {
    /// `make_surface` builds the platform surface (winit window on macOS,
    /// CAMetalLayer on iOS) from the instance.
    pub fn new(make_surface: impl FnOnce(&wgpu::Instance) -> wgpu::Surface<'static>, width: u32, height: u32) -> Renderer {
        Self::build(Some(Box::new(make_surface)), width, height)
    }

    /// A renderer with no window or display: frames draw into an offscreen texture, and
    /// `capture`, `capture_image` and `render_image` read them back. For headless captures
    /// (`PK_HEADLESS`), tools that bake images, and tests that need a GPU. The same
    /// pipelines and pixel format as a window on the Mac, so captures match.
    pub fn offscreen(width: u32, height: u32) -> Renderer {
        Self::build(None, width, height)
    }

    fn build(make_surface: Option<Box<dyn FnOnce(&wgpu::Instance) -> wgpu::Surface<'static> + '_>>, width: u32, height: u32) -> Renderer {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let surface = make_surface.map(|f| f(&instance));
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter: false,
            compatible_surface: surface.as_ref(),
            ..Default::default()
        }))
        .expect("no GPU adapter");
        let adapter_name = adapter.get_info().name;
        let bench = crate::platform::engine_env("BENCH").is_some();
        let timing = crate::platform::engine_env("GPU_TIMING").is_some() || crate::platform::engine_env("PERF").is_some() || bench;
        let has_timestamps = adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);
        let timing = timing && has_timestamps;
        // With 3D, timestamps are requested whenever the GPU has them, so a game can turn on
        // `set_scene_gpu_budget` later.
        let want_timestamps = timing || (cfg!(feature = "3d") && has_timestamps);
        #[cfg_attr(not(feature = "3d"), allow(unused_mut))]
        let mut features = if want_timestamps { wgpu::Features::TIMESTAMP_QUERY } else { wgpu::Features::empty() };
        #[cfg(feature = "3d")]
        let hdr_compact = {
            use wgpu::TextureFormatFeatureFlags as F;
            let f = adapter.get_texture_format_features(wgpu::TextureFormat::Rg11b10Ufloat);
            let ok = adapter.features().contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE)
                && f.allowed_usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
                && f.flags.contains(F::FILTERABLE | F::BLENDABLE | F::MULTISAMPLE_X4 | F::MULTISAMPLE_RESOLVE);
            if ok {
                features |= wgpu::Features::RG11B10UFLOAT_RENDERABLE;
            }
            ok
        };
        // Compressed textures (feature `ktx2`, models and sprites): ASTC on every Apple GPU
        // since A8 and on Apple silicon Macs, BC on Macs. Without them they're decoded on the CPU.
        #[cfg(feature = "ktx2")]
        let pbr_caps = {
            let f = adapter.features();
            let caps = crate::ktx2::TextureCaps { astc: f.contains(wgpu::Features::TEXTURE_COMPRESSION_ASTC), bc: f.contains(wgpu::Features::TEXTURE_COMPRESSION_BC) };
            if caps.astc {
                features |= wgpu::Features::TEXTURE_COMPRESSION_ASTC;
            }
            if caps.bc {
                features |= wgpu::Features::TEXTURE_COMPRESSION_BC;
            }
            caps
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("palmkiln"),
            required_features: features,
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        }))
        .expect("request device");

        let mut config = match &surface {
            Some(surface) => {
                let caps = surface.get_capabilities(&adapter);
                // Non-sRGB target: colours are authored in gamma space, as is usual for 2D.
                let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
                let mut config = surface.get_default_config(&adapter, width.max(1), height.max(1)).expect("surface config");
                config.format = format;
                config.present_mode = wgpu::PresentMode::Fifo;
                // Benchmarks on the Mac measure throughput: present without waiting for the display.
                if bench && cfg!(target_os = "macos") {
                    config.present_mode = wgpu::PresentMode::AutoNoVsync;
                    println!("[bench] present {:?} of {:?}", config.present_mode, caps.present_modes);
                }
                config
            }
            // What a CAMetalLayer gives on Apple GPUs, so offscreen captures match a window's.
            None => wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format: wgpu::TextureFormat::Bgra8Unorm,
                width: width.max(1),
                height: height.max(1),
                present_mode: wgpu::PresentMode::Fifo,
                desired_maximum_frame_latency: 2,
                alpha_mode: wgpu::CompositeAlphaMode::Opaque,
                view_formats: vec![],
                color_space: Default::default(),
            },
        };
        let format = config.format;
        config.desired_maximum_frame_latency = 2;
        if let Some(surface) = &surface {
            surface.configure(&device, &config);
        }

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sprite"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let cam_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("cam"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tex"),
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
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sprite"),
            bind_group_layouts: &[Some(&cam_layout), Some(&tex_layout)],
            immediate_size: 0,
        });
        let attrs = wgpu::vertex_attr_array![
            0 => Float32x2,
            1 => Float32x2,
            2 => Unorm16x4,
            3 => Unorm8x4,
            4 => Float32,
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sprite"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Sprite>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attrs,
                })],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        // The other blends and custom shaders, built now so none compiles during play.
        let fx = crate::fx2d::SpriteFx::new(&device, &shader, &layout, &cam_layout, &tex_layout, format);

        let mk_cam = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: std::mem::size_of::<CamUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let world_buf = mk_cam("world cam");
        let ui_buf = mk_cam("ui cam");
        let mk_bind = |buf: &wgpu::Buffer| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &cam_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() }],
            })
        };
        let world_bind = mk_bind(&world_buf);
        let ui_bind = mk_bind(&ui_buf);
        let capacity = 16 * 1024;
        let instances = Self::make_instances(&device, capacity);
        let mk_sampler = |f: wgpu::FilterMode| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: None,
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                mag_filter: f,
                min_filter: f,
                ..Default::default()
            })
        };
        let linear = mk_sampler(wgpu::FilterMode::Linear);
        let nearest = mk_sampler(wgpu::FilterMode::Nearest);
        let linear_mip = device.create_sampler(&wgpu::SamplerDescriptor {
            label: None,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });

        let belt = wgpu::util::StagingBelt::new(device.clone(), 1 << 20);
        let timer = timing.then(|| GpuTimer::new(&device, &queue, crate::platform::engine_env("GPU_TIMING").is_some()));
        if crate::platform::engine_env("GPU_TIMING").is_some() && timer.is_none() {
            eprintln!("[gpu] timing unavailable: the adapter has no timestamp queries");
        }
        #[cfg(feature = "pbr")]
        let backdrops = {
            let unit = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("unit cam"),
                size: std::mem::size_of::<CamUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&unit, 0, bytemuck::bytes_of(&CamUniform { scale: [2.0, -2.0], offset: [-1.0, 1.0] }));
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("unit cam"),
                layout: &cam_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: unit.as_entire_binding() }],
            });
            (Self::make_instances(&device, 8), 8, bind)
        };
        let offscreen = (surface.is_none() || bench && crate::platform::engine_env("BENCH_OFFSCREEN").as_deref() == Some("1")).then(|| Offscreen { view: None, prev: None });
        Renderer {
            #[cfg(feature = "pbr")]
            pbr: None,
            #[cfg(feature = "pbr")]
            pbr_cfg: Default::default(),
            #[cfg(feature = "ktx2")]
            pbr_caps,
            #[cfg(feature = "pbr")]
            backdrops,
            timer,
            draws: std::cell::Cell::new(0),
            overlay: None,
            offscreen,
            #[cfg(feature = "3d")]
            r3d: None,
            #[cfg(feature = "3d")]
            timestamps: want_timestamps,
            #[cfg(feature = "3d")]
            dynres: None,
            #[cfg(feature = "3d")]
            cfg3d: Default::default(),
            #[cfg(feature = "3d")]
            hdr_compact,
            belt,
            device,
            queue,
            instance,
            surface,
            config,
            pipeline,
            fx,
            fx2d: None,
            tex_layout,
            world_buf,
            ui_buf,
            world_bind,
            ui_bind,
            instances,
            capacity,
            textures: Vec::new(),
            linear,
            linear_mip,
            nearest,
            adapter_name,
            cam_layout,
            format,
            terrain_pipeline: None,
            extended_terrain_pipeline: None,
            terrain_extension_source: None,
            terrains: Vec::new(),
        }
    }

    fn make_instances(device: &wgpu::Device, capacity: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("instances"),
            size: capacity * std::mem::size_of::<Sprite>() as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Draw to another surface from now on (iOS connected a new scene), keeping every texture
    /// and pipeline.
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn replace_surface(&mut self, make_surface: impl FnOnce(&wgpu::Instance) -> wgpu::Surface<'static>, width: u32, height: u32) {
        // The old one first: its drawables are part of the memory iOS wanted back.
        self.surface = None;
        self.surface = Some(make_surface(&self.instance));
        self.resize(width, height);
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        if let Some(s) = &self.surface {
            s.configure(&self.device, &self.config);
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Upload premultiplied RGBA8 pixels as a new texture.
    pub fn create_texture(&mut self, w: u32, h: u32, rgba: &[u8], filter: Filter) -> TexId {
        let texture = Arc::new(self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        }));
        let id = self.bind_texture(texture, w, h, filter);
        self.update_texture(id, rgba);
        id
    }

    /// A linear-filtered texture with `levels` mip levels, box-filtered on the
    /// CPU from `rgba` (premultiplied). For sprite atlases that are drawn both
    /// close up and far away; keep atlas padding at least `2^(levels-1)` px.
    pub fn create_texture_mipped(&mut self, w: u32, h: u32, rgba: &[u8], levels: u32) -> TexId {
        let levels = levels.clamp(1, 32 - w.min(h).leading_zeros());
        let texture = Arc::new(self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        }));
        let (mut lw, mut lh) = (w, h);
        let mut level = std::borrow::Cow::Borrowed(rgba);
        for mip in 0..levels {
            if mip > 0 {
                let (nw, nh) = ((lw / 2).max(1), (lh / 2).max(1));
                level = std::borrow::Cow::Owned(crate::image::downsample(&level, lw, lh));
                (lw, lh) = (nw, nh);
            }
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &level,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(lw * 4), rows_per_image: Some(lh) },
                wgpu::Extent3d { width: lw, height: lh, depth_or_array_layers: 1 },
            );
        }
        let id = self.bind_texture(texture, w, h, Filter::Linear);
        // Swap in the mip-aware sampler for this binding.
        let t = self.textures[id.0 as usize].as_mut().expect("just bound");
        let view = t.texture.create_view(&Default::default());
        t.bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.tex_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.linear_mip) },
            ],
        });
        id
    }

    /// Give a sprite texture relief: a map of the same size whose texels come from
    /// `post2d::encode_normal`. 2D lights (`Frame::lights`) then catch the sides of its sprites
    /// that face them, turned with each sprite, and shine on glossy parts. Applies to sprites
    /// drawn with plain alpha blending; other blends and custom shaders leave the surface under
    /// them as it was. An alias (`alias_texture`) needs its own. Calling it again replaces it.
    pub fn set_normal_map(&mut self, id: TexId, rgba: &[u8]) {
        let Some((w, h)) = self.texture_size(id) else { return };
        let map = self.create_texture(w, h, rgba, Filter::Linear);
        let map = self.textures[map.0 as usize].take().expect("just made");
        if let Some(Some(t)) = self.textures.get_mut(id.0 as usize) {
            t.normal = Some(map.bind);
        }
    }

    /// Second binding of an existing texture with a different filter
    /// (e.g. nearest-sampled UI text from the same atlas).
    pub fn alias_texture(&mut self, id: TexId, filter: Filter) -> TexId {
        let t = self.textures[id.0 as usize].as_ref().expect("live texture");
        let (tex, w, h) = (t.texture.clone(), t.w, t.h);
        self.bind_texture(tex, w, h, filter)
    }

    fn bind_texture(&mut self, texture: Arc<wgpu::Texture>, w: u32, h: u32, filter: Filter) -> TexId {
        let view = texture.create_view(&Default::default());
        let sampler = match filter {
            Filter::Linear => &self.linear,
            Filter::Nearest => &self.nearest,
        };
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.tex_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
            ],
        });
        let t = Some(Tex { texture, bind, w, h, compressed: false, normal: None });
        if let Some(i) = self.textures.iter().position(|t| t.is_none()) {
            self.textures[i] = t;
            return TexId(i as u32);
        }
        self.textures.push(t);
        TexId(self.textures.len() as u32 - 1)
    }

    /// Release a texture slot (GPU memory is freed once in-flight frames finish).
    pub fn destroy_texture(&mut self, id: TexId) {
        if let Some(t) = self.textures.get_mut(id.0 as usize) {
            *t = None;
        }
    }

    pub fn texture_size(&self, id: TexId) -> Option<(u32, u32)> {
        self.textures.get(id.0 as usize).and_then(|t| t.as_ref()).map(|t| (t.w, t.h))
    }

    pub fn update_texture(&mut self, id: TexId, rgba: &[u8]) {
        let Some(t) = self.textures.get(id.0 as usize).and_then(|t| t.as_ref()) else { return };
        assert_eq!(rgba.len(), (t.w * t.h * 4) as usize);
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &t.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(t.w * 4), rows_per_image: Some(t.h) },
            wgpu::Extent3d { width: t.w, height: t.h, depth_or_array_layers: 1 },
        );
    }

    /// Upload only the rectangle `x, y, w, h` of `rgba` (the whole texture's pixels, premultiplied
    /// RGBA8), e.g. glyphs added to an atlas. Rectangles outside the texture are ignored.
    pub fn update_texture_region(&mut self, id: TexId, rgba: &[u8], x: u32, y: u32, w: u32, h: u32) {
        let Some(t) = self.textures.get(id.0 as usize).and_then(|t| t.as_ref()) else { return };
        assert_eq!(rgba.len(), (t.w * t.h * 4) as usize);
        if w == 0 || h == 0 || x + w > t.w || y + h > t.h {
            return;
        }
        let row = (t.w * 4) as usize;
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &t.texture, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All },
            &rgba[y as usize * row..(y + h) as usize * row],
            wgpu::TexelCopyBufferLayout { offset: x as u64 * 4, bytes_per_row: Some(t.w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    /// Compile a sprite fragment shader: WGSL defining `fn shade(f: Frag) -> vec4<f32>`,
    /// returning a premultiplied colour, with `sample(uv)`, `params.a`, `params.b`, `f.uv`,
    /// `f.color`, `f.local` (0..1 in the quad), `f.rect` (the sprite's texture region) and
    /// `f.pixel` (see `fx2d::SHADER_PRELUDE`). Draw with it through
    /// `frame.set_material(SpriteMaterial::shader(id, params))`. Every blend's pipeline is built
    /// here, so call it at load. Errors are the WGSL compiler's messages.
    pub fn create_sprite_shader(&mut self, wgsl: &str) -> Result<crate::sprite::ShaderId, String> {
        self.fx.create(&self.device, wgsl).map(crate::sprite::ShaderId)
    }

    /// Give a sprite shader new source under the same id (hot reload with
    /// `assets::Watcher`); on an error the old shader keeps drawing and the error comes back.
    pub fn replace_sprite_shader(&mut self, id: crate::sprite::ShaderId, wgsl: &str) -> Result<(), String> {
        self.fx.replace(&self.device, id.0, wgsl)
    }

    /// Free a sprite shader; layers still using it draw nothing.
    pub fn destroy_sprite_shader(&mut self, id: crate::sprite::ShaderId) {
        self.fx.destroy(id.0);
    }

    /// Build the pipelines the renderer otherwise makes on first use: 2D lights and
    /// post-processing, the terrain's, and with
    /// features `3d` and `pbr` the scene renderers', so the first frame that uses them
    /// doesn't stall. Sprite blends and shaders are always built ahead.
    pub fn warm_up(&mut self) {
        if self.fx2d.is_none() {
            self.fx2d = Some(crate::post2d::Fx2dGpu::new(&self.device, self.format, &self.cam_layout, &self.tex_layout));
        }
        if self.terrain_pipeline.is_none() {
            self.terrain_pipeline = Some(self.make_terrain_pipeline(None));
        }
        #[cfg(feature = "3d")]
        {
            let _ = self.scene3d();
        }
        #[cfg(feature = "pbr")]
        {
            let _ = self.pbr_renderer();
        }
    }

    /// Create a height-blended terrain (see `terrain.rs`). `materials` holds
    /// `terrain::MATERIALS` square straight-RGBA8 layers of `mat_size`;
    /// `splat` holds two `w x h` RGBA8 layers, one texel per tile. `repeat` is
    /// tiles per material repeat. Returns the id for `Frame::terrain`.
    pub fn create_terrain(&mut self, mat_size: u32, materials: &[&[u8]], w: u32, h: u32, splat: &[u8], repeat: f32) -> u32 {
        self.create_terrain_with_relief(
            mat_size, materials, w, h, splat, repeat,
            1, 1, &[128, 0, 0, 0],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_terrain_with_relief(
        &mut self,
        mat_size: u32,
        materials: &[&[u8]],
        w: u32,
        h: u32,
        splat: &[u8],
        repeat: f32,
        relief_w: u32,
        relief_h: u32,
        relief_rgba: &[u8],
    ) -> u32 {
        self.create_terrain_internal(
            mat_size, materials, w, h, splat, repeat,
            relief_w, relief_h, relief_rgba, None,
        )
    }

    /// Add an optional RGBA8 material-control field. It is sampled in
    /// the existing terrain pass, not composited over sprite layers.
    #[allow(clippy::too_many_arguments)]
    pub fn create_extended_terrain(
        &mut self,
        mat_size: u32,
        materials: &[&[u8]],
        w: u32,
        h: u32,
        splat: &[u8],
        repeat: f32,
        relief_w: u32,
        relief_h: u32,
        relief_rgba: &[u8],
        rate: u32,
        fragment: &'static str,
    ) -> u32 {
        assert!(rate > 0);

        self.create_terrain_internal(
            mat_size, materials, w, h, splat, repeat,
            relief_w, relief_h, relief_rgba,
            Some((rate, fragment)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create_terrain_internal(
        &mut self,
        mat_size: u32,
        materials: &[&[u8]],
        w: u32,
        h: u32,
        splat: &[u8],
        repeat: f32,
        relief_w: u32,
        relief_h: u32,
        relief_rgba: &[u8],
        extension_spec: Option<(u32, &'static str)>,
    ) -> u32 {
        assert!(relief_w > 0 && relief_h > 0);
        assert_eq!(
            relief_rgba.len(),
            relief_w as usize * relief_h as usize * 4,
        );

        assert!(relief_w <= self.device.limits().max_texture_dimension_2d);
        assert!(relief_h <= self.device.limits().max_texture_dimension_2d);

        assert_eq!(materials.len() as u32, terrain::MATERIALS);
        assert_eq!(splat.len(), (w * h * 4 * 2) as usize);
        if let Some((_, fragment)) = extension_spec {
            if let Some(previous) = self.terrain_extension_source {
                assert_eq!(previous, fragment,
                    "different terrain extension requested");
            }

            if self.extended_terrain_pipeline.is_none() {
                self.extended_terrain_pipeline =
                    Some(self.make_terrain_pipeline(Some(fragment)));

                self.terrain_extension_source = Some(fragment);
            }
        } else if self.terrain_pipeline.is_none() {
            self.terrain_pipeline =
                Some(self.make_terrain_pipeline(None));
        }
        let levels = mat_size.ilog2() - 2;
        let mats = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("terrain materials"),
            size: wgpu::Extent3d { width: mat_size, height: mat_size, depth_or_array_layers: terrain::MATERIALS },
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (layer, data) in materials.iter().enumerate() {
            assert_eq!(data.len(), (mat_size * mat_size * 4) as usize);
            let mut cur = data.to_vec();
            let mut size = mat_size;
            for level in 0..levels {
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &mats,
                        mip_level: level,
                        origin: wgpu::Origin3d { x: 0, y: 0, z: layer as u32 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &cur,
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size * 4), rows_per_image: Some(size) },
                    wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
                );
                if level + 1 < levels {
                    let half = size / 2;
                    let mut next = vec![0u8; (half * half * 4) as usize];
                    for y in 0..half as usize {
                        for x in 0..half as usize {
                            for c in 0..4 {
                                let at = |xx: usize, yy: usize| cur[(yy * size as usize + xx) * 4 + c] as u32;
                                let v = at(2 * x, 2 * y) + at(2 * x + 1, 2 * y) + at(2 * x, 2 * y + 1) + at(2 * x + 1, 2 * y + 1);
                                next[(y * half as usize + x) * 4 + c] = ((v + 2) / 4) as u8;
                            }
                        }
                    }
                    cur = next;
                    size = half;
                }
            }
        }
        let splat_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("terrain splat"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 2 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &splat_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            splat,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 2 },
        );
        let relief = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("terrain relief"),
            size: wgpu::Extent3d {
                width: relief_w,
                height: relief_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &relief,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            relief_rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(relief_w * 4),
                rows_per_image: Some(relief_h),
            },
            wgpu::Extent3d {
                width: relief_w,
                height: relief_h,
                depth_or_array_layers: 1,
            },
        );

        let relief_view = relief.create_view(&Default::default());

        let extension = extension_spec.map(|(rate, _)| {
            let width = w.checked_mul(rate).expect("extension width");
            let height = h.checked_mul(rate).expect("extension height");

            let limit = self.device.limits().max_texture_dimension_2d;

            assert!(width <= limit && height <= limit);

            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("terrain material extension"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        });

        let extension_view = extension.as_ref()
            .map(|texture| texture.create_view(&Default::default()));

        let uniform = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terrain"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let wrap = self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("terrain wrap"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 4,
            ..Default::default()
        });
        let array = |t: &wgpu::Texture| {
            t.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() })
        };
        let pipeline = if extension.is_some() {
            &self.extended_terrain_pipeline
        } else {
            &self.terrain_pipeline
        };

        let layout = &pipeline.as_ref().unwrap().1;

        let material_view = array(&mats);
        let splat_view = array(&splat_tex);

        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&material_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&splat_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(&wrap),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(&self.linear),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(&relief_view),
            },
        ];

        if let Some(view) = &extension_view {
            entries.push(wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::TextureView(view),
            });
        }

        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terrain"),
            layout,
            entries: &entries,
        });

        let t = Terrain {
            bind,
            uniform,
            size: [w as f32, h as f32],
            repeat,
            extension,
        };
        if let Some(i) = self.terrains.iter().position(|t| t.is_none()) {
            self.terrains[i] = Some(t);
            i as u32
        } else {
            self.terrains.push(Some(t));
            self.terrains.len() as u32 - 1
        }
    }

    /// Upload a changed rectangle from a complete row-major field.
    /// Queue::write_texture accepts a non-256-byte-aligned row pitch.
    #[allow(clippy::too_many_arguments)]
    pub fn update_terrain_extension(
        &mut self,
        id: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        source_width: u32,
        rgba: &[u8],
    ) {
        let terrain = self.terrains
            .get(id as usize)
            .and_then(|t| t.as_ref())
            .expect("live terrain");

        let texture = terrain.extension.as_ref()
            .expect("terrain has no material extension");

        assert!(width > 0 && height > 0);
        assert_eq!(source_width, texture.width());

        assert!(x.checked_add(width).is_some_and(|v| {
            v <= texture.width()
        }));

        assert!(y.checked_add(height).is_some_and(|v| {
            v <= texture.height()
        }));

        assert_eq!(
            rgba.len(),
            source_width as usize * texture.height() as usize * 4,
        );

        let offset = (y as usize * source_width as usize
            + x as usize) * 4;

        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            &rgba[offset..],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(source_width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }

    pub fn destroy_terrain(&mut self, id: u32) {
        if let Some(slot) = self.terrains.get_mut(id as usize) {
            *slot = None;
        }
    }

    fn make_terrain_pipeline(
        &self,
        extension: Option<&'static str>,
    ) -> (wgpu::RenderPipeline, wgpu::BindGroupLayout) {
        let source = match extension {
            Some(fragment) => {
                std::borrow::Cow::Owned(terrain::extended_shader(fragment))
            }
            None => std::borrow::Cow::Borrowed(terrain::SHADER),
        };

        let shader = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("terrain"),
            source: wgpu::ShaderSource::Wgsl(source),
        });
        let tex = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2Array,
                multisampled: false,
            },
            count: None,
        };
        let samp = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let field = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float {
                    filterable: true,
                },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };

        let mut entries = vec![
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            tex(1),
            tex(2),
            samp(3),
            samp(4),
            field(5),
        ];

        if extension.is_some() {
            entries.push(field(6));
        }

        let layout = self.device.create_bind_group_layout(
            &wgpu::BindGroupLayoutDescriptor {
                label: Some("terrain"),
                entries: &entries,
            },
        );
        let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("terrain"),
            bind_group_layouts: &[Some(&self.cam_layout), Some(&layout)],
            immediate_size: 0,
        });
        let pipe = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("terrain"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: self.format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        (pipe, layout)
    }

    /// The 3D renderer, made on first use with the current `Scene3DConfig`.
    #[cfg(feature = "3d")]
    fn scene3d(&mut self) -> &mut crate::gfx3d::Renderer3D {
        let (device, hdr, format, cfg) = (&self.device, self.hdr_compact, self.format, self.cfg3d);
        self.r3d.get_or_insert_with(|| crate::gfx3d::Renderer3D::new(device, hdr, format, cfg))
    }

    /// Set the 3D renderer's shaders, shadow map size, MSAA and HDR format (feature `3d`).
    /// Call it before uploading meshes: changing it later rebuilds the 3D renderer, and
    /// meshes and scene layers uploaded before are lost.
    #[cfg(feature = "3d")]
    pub fn configure_3d(&mut self, cfg: crate::gfx3d::Scene3DConfig) {
        self.cfg3d = cfg;
        if self.r3d.take().is_some() {
            eprintln!("[3d] configure_3d after 3D was in use: meshes and layers were dropped");
        }
    }

    /// The colour format the 3D scene renders into (`Rg11b10Ufloat` or `Rgba16Float`).
    #[cfg(feature = "3d")]
    pub fn scene_hdr_format(&mut self) -> wgpu::TextureFormat {
        self.scene3d().hdr_format()
    }

    /// The 3D settings in use.
    #[cfg(feature = "3d")]
    pub fn scene_config(&self) -> crate::gfx3d::Scene3DConfig {
        self.r3d.as_ref().map_or(self.cfg3d, |r| r.config())
    }

    /// Upload a mesh for drawing with `Scene::draw`. Meshes up to 65,536 vertices use
    /// 16-bit indices.
    #[cfg(feature = "3d")]
    pub fn upload_mesh(&mut self, mesh: &crate::mesh::MeshData) -> crate::gfx3d::MeshId {
        let device = self.device.clone();
        self.scene3d().upload(&device, mesh)
    }

    /// Leave a mesh out of the shadow map (flat ground that only receives shadows).
    #[cfg(feature = "3d")]
    pub fn set_casts_shadow(&mut self, id: crate::gfx3d::MeshId, on: bool) {
        self.scene3d().set_casts_shadow(id, on);
    }

    /// Model-space bounding sphere used to skip instances outside the view and the shadow
    /// area. `upload_mesh` computes one from the vertices; set a bigger one if a custom
    /// vertex shader moves vertices outward, or `None` to never skip the mesh.
    #[cfg(feature = "3d")]
    pub fn set_mesh_bounds(&mut self, id: crate::gfx3d::MeshId, bounds: Option<(glam::Vec3, f32)>) {
        self.scene3d().set_bounds(id, bounds);
    }

    /// Level-of-detail meshes for `mesh`. Each `(screen_size, lod)` takes over when an
    /// instance's bounding sphere covers less than `screen_size` of the screen height
    /// (its diameter over the height: 0.1 is a tenth of the screen); `None` stops drawing
    /// the instance. Applies to `Scene::draw` and instance groups (chosen per cluster from
    /// its nearest point). An empty list turns LODs off.
    #[cfg(feature = "3d")]
    pub fn set_mesh_lods(&mut self, mesh: crate::gfx3d::MeshId, lods: &[(f32, Option<crate::gfx3d::MeshId>)]) {
        self.scene3d().set_lods(mesh, lods);
    }

    /// Dynamic resolution: keep the GPU frame within `ms` milliseconds by moving the 3D
    /// scene's render scale between `min_scale` (0.4 to 1) and 1, in steps of 0.05 at most
    /// twice a second. The terrain, sprites and HUD stay at full resolution. `None` turns
    /// it off and returns the scene to full resolution. Needs GPU timestamps (every Apple
    /// GPU wgpu reports them on); without them this does nothing and says so once.
    #[cfg(feature = "3d")]
    pub fn set_scene_gpu_budget(&mut self, budget: Option<(f32, f32)>) {
        let Some((ms, min_scale)) = budget else {
            if self.dynres.take().is_some() {
                self.set_scene_scale(1.0);
            }
            return;
        };
        if !self.timestamps {
            eprintln!("[gpu] scene GPU budget unavailable: the adapter has no timestamp queries");
            return;
        }
        if self.timer.is_none() {
            self.timer = Some(GpuTimer::new(&self.device, &self.queue, false));
        }
        let seen = self.timer.as_ref().map_or(0, |t| t.samples);
        self.dynres = Some(DynamicScale::new(ms, min_scale, seen));
    }

    /// The 3D scene's current render scale (moved by `set_scene_gpu_budget`).
    #[cfg(feature = "3d")]
    pub fn scene_scale(&self) -> f32 {
        self.r3d.as_ref().map_or(1.0, |r| r.scale.clamp(0.4, 1.0))
    }

    #[cfg(feature = "3d")]
    fn follow_gpu_budget(&mut self) {
        if self.dynres.is_some() && crate::platform::repeatable().is_some() {
            return;
        }
        let (Some(d), Some(t)) = (self.dynres.as_mut(), self.timer.as_ref()) else { return };
        if t.samples == d.seen {
            return;
        }
        d.seen = t.samples;
        let Some(ms) = t.last_ms else { return };
        let Some(r) = self.r3d.as_mut() else { return };
        if let Some(scale) = d.update(ms, r.scale.clamp(0.4, 1.0), std::time::Instant::now()) {
            r.scale = scale;
        }
    }

    /// Upload many instances of one mesh once, for static scenery (forests, rocks, walls,
    /// crowds that don't move). They are kept on the GPU in spatial clusters of 64; each
    /// frame `Scene::draw_group` draws the clusters inside the view and the shadow area,
    /// without the per-instance CPU work and upload of `Scene::draw`. Call it again (and
    /// destroy the old group) to change the instances.
    #[cfg(feature = "3d")]
    pub fn create_instance_group(&mut self, mesh: crate::gfx3d::MeshId, instances: &[crate::gfx3d::Instance]) -> crate::gfx3d::GroupId {
        let device = self.device.clone();
        self.scene3d().create_group(&device, mesh, instances)
    }

    #[cfg(feature = "3d")]
    pub fn destroy_instance_group(&mut self, id: crate::gfx3d::GroupId) {
        if let Some(r) = self.r3d.as_mut() {
            r.destroy_group(id);
        }
    }

    #[cfg(feature = "3d")]
    pub fn destroy_mesh(&mut self, id: crate::gfx3d::MeshId) {
        if let Some(r) = self.r3d.as_mut() {
            r.destroy(id);
        }
    }

    /// Render the 3D scene at this fraction (0.4 to 1) of the drawable's resolution; the
    /// terrain and sprites stay at full resolution.
    #[cfg(feature = "3d")]
    pub fn set_scene_scale(&mut self, scale: f32) {
        self.scene3d().scale = scale;
    }

    /// Make texture-array slot 0 or 1 (`layers_a`, `layers_b` in the scene shader) hold
    /// `count` square layers of `size` pixels, with mips. Until then each is 1x1 white.
    #[cfg(feature = "3d")]
    pub fn set_scene_layers(&mut self, slot: usize, size: u32, count: u32) {
        let device = self.device.clone();
        self.scene3d().set_layers(&device, slot, size, count);
    }

    /// Upload one layer (`size` x `size` RGBA8) of a slot set by `set_scene_layers`.
    #[cfg(feature = "3d")]
    pub fn load_scene_layer(&mut self, slot: usize, index: u32, image: &crate::image::Image) {
        let queue = self.queue.clone();
        self.scene3d().load_layer(&queue, slot, index, image);
    }

    /// Mesh instances the last 3D frame drew into the view and into the shadow map, after
    /// culling.
    #[cfg(feature = "3d")]
    pub fn scene_drawn(&self) -> (u32, u32) {
        self.r3d.as_ref().map_or((0, 0), |r| r.drawn())
    }

    /// The PBR renderer, made on first use with the current `PbrConfig`.
    #[cfg(feature = "pbr")]
    fn pbr_renderer(&mut self) -> &mut crate::pbr_gpu::PbrRenderer {
        let (device, queue, cfg, caps, hdr, format, layout) = (&self.device, &self.queue, self.pbr_cfg, self.pbr_caps, self.hdr_compact, self.format, &self.tex_layout);
        self.pbr.get_or_insert_with(|| crate::pbr_gpu::PbrRenderer::new(device, queue, cfg, caps, hdr, format, layout))
    }

    /// Shadow map size, MSAA and bloom size of the PBR renderer (feature `pbr`). Call it
    /// before uploading models: changing it later drops the models and environments
    /// uploaded before.
    #[cfg(feature = "pbr")]
    pub fn configure_pbr(&mut self, cfg: crate::pbr::PbrConfig) {
        self.pbr_cfg = cfg;
        if self.pbr.take().is_some() {
            eprintln!("[pbr] configure_pbr after models were uploaded: they were dropped");
        }
    }

    /// The PBR settings in use.
    #[cfg(feature = "pbr")]
    pub fn pbr_config(&self) -> crate::pbr::PbrConfig {
        self.pbr.as_ref().map_or(self.pbr_cfg, |p| p.config())
    }

    /// Compressed texture formats this GPU samples directly (for
    /// `ModelData::decode_unsupported` on a loading thread).
    #[cfg(feature = "ktx2")]
    pub fn texture_caps(&self) -> crate::ktx2::TextureCaps {
        self.pbr_caps
    }

    /// A sprite texture from CPU texture data, with the mips it has (feature `ktx2`): a KTX2
    /// file's ASTC 4x4 or BC7 levels stay compressed on the GPU where it samples them (every
    /// iPhone and iPad, Apple silicon Macs; a quarter of RGBA8's memory), and are decoded to
    /// RGBA8 otherwise. Sprites blend premultiplied alpha, so compress premultiplied images.
    /// The data is uploaded as stored (no sRGB conversion), like `create_texture`.
    #[cfg(feature = "ktx2")]
    pub fn create_texture_data(&mut self, data: &crate::ktx2::TextureData, filter: Filter) -> Result<TexId, String> {
        use crate::ktx2::TexelFormat as T;
        let owned;
        let mut img = data;
        let blocks_ok = !img.format.is_compressed() || (img.width.is_multiple_of(4) && img.height.is_multiple_of(4));
        if !self.pbr_caps.supports(img.format) || !blocks_ok {
            owned = img.to_rgba8().ok_or_else(|| format!("texture {}: {:?} can't be decoded here", img.name, img.format))?;
            img = &owned;
        }
        let format = match img.format {
            T::Rgba8 => wgpu::TextureFormat::Rgba8Unorm,
            T::Astc4x4 => wgpu::TextureFormat::Astc { block: wgpu::AstcBlock::B4x4, channel: wgpu::AstcChannel::Unorm },
            T::Bc7 => wgpu::TextureFormat::Bc7RgbaUnorm,
            f => return Err(format!("texture {}: {f:?} isn't a sprite format", img.name)),
        };
        if img.depth != 1 || img.levels.is_empty() {
            return Err(format!("texture {}: needs one 2D layer", img.name));
        }
        let levels = img.levels.len() as u32;
        let texture = Arc::new(self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(&img.name),
            size: wgpu::Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 },
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        }));
        for (mip, bytes) in img.levels.iter().enumerate() {
            let (w, h) = ((img.width >> mip).max(1), (img.height >> mip).max(1));
            let (row, rows, ew, eh) = if img.format.is_compressed() { (w.div_ceil(4) * 16, h.div_ceil(4), w.div_ceil(4) * 4, h.div_ceil(4) * 4) } else { (w * 4, h, w, h) };
            if bytes.len() < img.format.level_bytes(w, h) {
                return Err(format!("texture {}: level {mip} is short", img.name));
            }
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: mip as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                bytes,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(rows) },
                wgpu::Extent3d { width: ew, height: eh, depth_or_array_layers: 1 },
            );
        }
        let id = self.bind_texture(texture, img.width, img.height, filter);
        let t = self.textures[id.0 as usize].as_mut().expect("just bound");
        t.compressed = img.format.is_compressed();
        if levels > 1 && filter == Filter::Linear {
            let view = t.texture.create_view(&Default::default());
            t.bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.tex_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.linear_mip) },
                ],
            });
        }
        Ok(id)
    }

    /// Upload a model (meshes, materials, textures) for `PbrScene::draw_model`. Textures the
    /// GPU can't sample are decoded here first; do that on a loading thread with
    /// `ModelData::decode_unsupported` to keep this fast.
    #[cfg(feature = "pbr")]
    pub fn upload_model(&mut self, data: &crate::model::ModelData) -> crate::pbr::Model {
        let (device, queue) = (self.device.clone(), self.queue.clone());
        self.pbr_renderer().upload_model(&device, &queue, data)
    }

    /// Free a model's GPU memory (once in-flight frames finish). Its `ModelInfo` lives on in
    /// any `Model` handles still held; drawing them does nothing.
    #[cfg(feature = "pbr")]
    pub fn destroy_model(&mut self, model: &crate::pbr::Model) {
        if let Some(p) = self.pbr.as_mut() {
            p.destroy_model(model.id());
        }
    }

    /// GPU bytes a model takes (textures, vertices, indices, skin and morph data).
    #[cfg(feature = "pbr")]
    pub fn model_bytes(&self, model: &crate::pbr::Model) -> u64 {
        self.pbr.as_ref().map_or(0, |p| p.model_bytes(model.id()))
    }

    /// Image-based light from a sky: a prefiltered specular cube map `size` texels across
    /// (GGX, one roughness per mip) and spherical-harmonic irradiance. Takes a few
    /// milliseconds of GPU time; make environments at load, not every frame.
    #[cfg(feature = "pbr")]
    pub fn create_environment(&mut self, source: &crate::pbr::EnvSource, size: u32) -> crate::pbr::EnvId {
        let (device, queue) = (self.device.clone(), self.queue.clone());
        self.pbr_renderer().create_environment(&device, &queue, source, size)
    }

    #[cfg(feature = "pbr")]
    pub fn destroy_environment(&mut self, id: crate::pbr::EnvId) {
        if let Some(p) = self.pbr.as_mut() {
            p.destroy_environment(id);
        }
    }

    /// A texture a `PbrScene` can render into (`Frame::pbr_offscreen`), drawn like any
    /// sprite texture (premultiplied alpha, linear filtering).
    #[cfg(feature = "pbr")]
    pub fn create_render_target(&mut self, w: u32, h: u32) -> TexId {
        let texture = Arc::new(self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("render target"),
            size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        }));
        self.bind_texture(texture, w.max(1), h.max(1), Filter::Linear)
    }

    /// Render the main PBR view at this fraction (0.4 to 1) of the drawable; the terrain and
    /// sprites stay at full resolution.
    #[cfg(feature = "pbr")]
    pub fn set_pbr_scale(&mut self, scale: f32) {
        self.pbr_renderer().scale = scale;
    }

    /// Primitive instances the main PBR view drew last frame (view, shadow map), after
    /// culling.
    #[cfg(feature = "pbr")]
    pub fn pbr_drawn(&self) -> (u32, u32) {
        self.pbr.as_ref().map_or((0, 0), |p| p.drawn())
    }

    /// Draw the frame. Returns false if the surface wasn't available (skip frame).
    pub fn render(&mut self, frame: &Frame) -> bool {
        // Record the uploads first and take the drawable as late as possible: iOS has only a
        // few, and holding one while the CPU copies sprites can make the next frame wait.
        let mut enc = self.upload(frame);
        if let Some(t) = self.timer.as_mut() {
            t.begin(&self.device, &mut enc);
        }
        #[cfg(feature = "3d")]
        self.follow_gpu_budget();
        let Some(surface) = self.surface.as_ref().filter(|_| self.offscreen.is_none()) else {
            self.render_offscreen(frame, enc);
            return true;
        };
        let surface_tex = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            other => {
                if matches!(other, wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost) {
                    surface.configure(&self.device, &self.config);
                }
                // Render targets don't need the drawable: draw them anyway, or a scene drawn
                // into one only while the screen is unavailable would never reach it.
                #[cfg(feature = "pbr")]
                if let Some(p) = self.pbr.as_ref() {
                    self.encode_pbr(frame, &mut enc, &p.view_keys, &mut None, true);
                }
                // Submit the uploads anyway so the staging belt gets its chunks back.
                self.queue.submit([enc.finish()]);
                if let Some(t) = self.timer.as_mut() {
                    t.current = None;
                    t.submitted();
                }
                return false;
            }
        };
        let view = surface_tex.texture.create_view(&Default::default());
        self.draw(frame, &view, &mut enc, true);
        self.queue.submit([enc.finish()]);
        if let Some(t) = self.timer.as_mut() {
            t.submitted();
        }
        self.queue.present(surface_tex);
        true
    }

    fn render_offscreen(&mut self, frame: &Frame, mut enc: wgpu::CommandEncoder) {
        let (w, h) = (self.config.width, self.config.height);
        let mut off = self.offscreen.take().expect("offscreen");
        if !matches!(&off.view, Some((_, vw, vh)) if *vw == w && *vh == h) {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("bench offscreen"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            off.view = Some((tex.create_view(&Default::default()), w, h));
        }
        let view = &off.view.as_ref().expect("view").0;
        self.draw(frame, view, &mut enc, true);
        let idx = self.queue.submit([enc.finish()]);
        if let Some(t) = self.timer.as_mut() {
            t.submitted();
        }
        if let Some(prev) = off.prev.replace(idx) {
            let _ = self.device.poll(wgpu::PollType::Wait { submission_index: Some(prev), timeout: None });
        }
        self.offscreen = Some(off);
    }

    /// GPU times measured since the last call, appended to `out` (`PK_BENCH`).
    pub(crate) fn drain_gpu_ms(&mut self, out: &mut Vec<f32>) {
        if let Some(t) = self.timer.as_mut() {
            out.append(&mut t.fresh);
        }
    }

    /// GPU milliseconds of the main pass for a recent frame (`PK_GPU_TIMING=1` only), for
    /// a game's own performance overlay.
    pub fn gpu_ms(&self) -> Option<f32> {
        self.timer.as_ref().and_then(|t| t.last_ms)
    }

    /// Development capture: draw `frame` into an offscreen target the size
    /// of the surface (works with the display asleep or locked) and write it
    /// as a PNG.
    pub fn capture(&mut self, frame: &Frame, path: &std::path::Path) -> std::io::Result<()> {
        std::fs::write(path, self.capture_image(frame).to_png_rgb())
    }

    /// Draw `frame` offscreen at the drawable's size and return it as an opaque image.
    pub fn capture_image(&mut self, frame: &Frame) -> crate::image::Image {
        let (w, h) = (self.config.width, self.config.height);
        self.read_back(frame, w, h)
    }

    /// Draw `frame` offscreen at `w` x `h` pixels and return it as an opaque image, for
    /// contact sheets, thumbnails and close-ups. The frame's cameras are used as they are,
    /// so set them up for this size (`camera::ui_uniform`, `Scene::look` with its aspect).
    /// The 3D targets follow the size and go back at the next frame.
    pub fn render_image(&mut self, frame: &Frame, w: u32, h: u32) -> crate::image::Image {
        let (w, h) = (w.max(1), h.max(1));
        let old = (self.config.width, self.config.height);
        // The drawable size drives the scissor and 3D target sizes; the surface itself
        // isn't reconfigured.
        (self.config.width, self.config.height) = (w, h);
        let im = self.read_back(frame, w, h);
        (self.config.width, self.config.height) = old;
        im
    }

    fn read_back(&mut self, frame: &Frame, w: u32, h: u32) -> crate::image::Image {
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("capture"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        if self.timer.is_some() {
            self.time_offscreen(frame, &view);
        }
        let mut enc = self.upload(frame);
        self.draw(frame, &view, &mut enc, false);
        let row = (w * 4).div_ceil(256) * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("capture read"),
            size: (row * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let data = slice.get_mapped_range().expect("capture map");
        let bgra = matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        let mut im = crate::image::Image::new(w, h);
        for y in 0..h as usize {
            for x in 0..w as usize {
                let s = y * row as usize + x * 4;
                let d = (y * w as usize + x) * 4;
                let px = &data[s..s + 4];
                let (r, b) = if bgra { (px[2], px[0]) } else { (px[0], px[2]) };
                im.data[d..d + 4].copy_from_slice(&[r, px[1], b, 255]);
            }
        }
        drop(data);
        buf.unmap();
        im
    }

    /// `PK_GPU_TIMING` with a capture: draw the captured frame offscreen 60 times, each
    /// submitted alone and waited for, and log the CPU time to record it and the time until
    /// the GPU finished it. Works with the display asleep or locked, where real frames are
    /// never presented. (Metal's pass timestamps across several passes aren't ordered, so
    /// this measures completion instead.)
    fn time_offscreen(&mut self, frame: &Frame, view: &wgpu::TextureView) {
        let mut cpu = Vec::with_capacity(60);
        let mut total = Vec::with_capacity(60);
        for _ in 0..60 {
            let t0 = std::time::Instant::now();
            let mut enc = self.upload(frame);
            self.draw(frame, view, &mut enc, false);
            let buf = enc.finish();
            let t1 = std::time::Instant::now();
            self.queue.submit([buf]);
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
            cpu.push((t1 - t0).as_secs_f32() * 1000.0);
            total.push(t0.elapsed().as_secs_f32() * 1000.0);
        }
        let med = |v: &mut Vec<f32>| {
            v.sort_by(|a, b| a.total_cmp(b));
            (v[v.len() / 2], v[v.len() * 9 / 10])
        };
        let (c, cp) = med(&mut cpu);
        let (t, tp) = med(&mut total);
        println!("[gpu] capture frame x60 offscreen: record median={c:.3}ms p90={cp:.3}ms, record+GPU median={t:.3}ms p90={tp:.3}ms ({}x{})", self.config.width, self.config.height);
    }

    /// Texture memory and the last frame's draw calls.
    pub fn stats(&self) -> RenderStats {
        let mut seen: Vec<*const wgpu::Texture> = Vec::new();
        let (mut textures, mut bytes) = (0u32, 0u64);
        for t in self.textures.iter().flatten() {
            let ptr = Arc::as_ptr(&t.texture);
            if seen.contains(&ptr) {
                continue;
            }
            seen.push(ptr);
            textures += 1;
            let (mut w, mut h) = (t.w as u64, t.h as u64);
            let per = if t.compressed { 1 } else { 4 };
            for _ in 0..t.texture.mip_level_count() {
                bytes += w * h * per;
                w = (w / 2).max(1);
                h = (h / 2).max(1);
            }
        }
        RenderStats { textures, texture_bytes: bytes, draws: self.draws.get() }
    }

    /// Free the engine's GPU targets the last frame didn't use (2D light-map, post and bloom
    /// targets). Called on a low-memory warning; anything freed is made again when needed.
    pub fn trim_memory(&mut self) {
        if let Some(fx) = self.fx2d.as_mut() {
            fx.trim();
        }
        let _ = self.device.poll(wgpu::PollType::Poll);
    }

    /// Lines of text the engine draws in a panel at the top left of every frame, over the
    /// game (`PK_PERF` uses it). An empty slice removes the panel.
    pub fn set_overlay(&mut self, lines: &[String]) {
        if lines.is_empty() {
            if let Some(o) = self.overlay.as_mut() {
                o.sprites.clear();
            }
            return;
        }
        if self.overlay.is_none() {
            self.overlay = Some(self.make_overlay());
        }
        let ppp = (self.config.height as f32 / 400.0).clamp(1.0, 3.0).round();
        let o = self.overlay.as_mut().expect("overlay");
        o.sprites.clear();
        let dot = 2.0 * ppp;
        let lh = crate::font::GLYPH_H * dot * 1.4;
        let w = lines.iter().map(|l| o.font.measure(l, dot)).fold(0.0, f32::max);
        let pad = 6.0 * ppp;
        // Top right, clear of the game's own title and HUD, which usually start top left.
        let bw = w + pad * 2.0;
        let (x0, y0) = (self.config.width as f32 - bw - 8.0 * ppp, 8.0 * ppp);
        let bh = lh * lines.len() as f32 + pad * 2.0 - (lh - crate::font::GLYPH_H * dot);
        o.sprites.push(Sprite { pos: [x0 + bw * 0.5, y0 + bh * 0.5], size: [bw, bh], uv: o.white.0, color: [0, 0, 0, 170], rot: 0.0 });
        for (i, line) in lines.iter().enumerate() {
            let mut cx = x0 + pad;
            let y = y0 + pad + i as f32 * lh;
            for c in line.chars() {
                if let Some(uv) = o.font.glyph(c) {
                    let (gw, gh) = (crate::font::GLYPH_W * dot, crate::font::GLYPH_H * dot);
                    o.sprites.push(Sprite { pos: [cx.round() + gw * 0.5, y.round() + gh * 0.5], size: [gw, gh], uv: uv.0, color: [140, 255, 170, 255], rot: 0.0 });
                }
                cx += crate::font::ADVANCE * dot;
            }
        }
    }

    fn make_overlay(&mut self) -> Overlay {
        let mut img = crate::image::Image::new(256, 128);
        let mut packer = crate::image::ShelfPacker::new(256, 128);
        let (wx, wy) = packer.alloc(4, 4).expect("overlay atlas");
        img.rect(wx as f32, wy as f32, 4.0, 4.0, crate::image::Col(1.0, 1.0, 1.0, 1.0));
        let font = crate::font::Font::bake(&mut img, &mut packer);
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("overlay font"),
            size: wgpu::Extent3d { width: 256, height: 128, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &img.data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256 * 4), rows_per_image: Some(128) },
            wgpu::Extent3d { width: 256, height: 128, depth_or_array_layers: 1 },
        );
        let view = texture.create_view(&Default::default());
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("overlay font"),
            layout: &self.tex_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.nearest) },
            ],
        });
        let cam = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("overlay cam"),
            size: std::mem::size_of::<CamUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let cam_bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("overlay cam"),
            layout: &self.cam_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: cam.as_entire_binding() }],
        });
        let cap = 512;
        Overlay { bind, font, white: Uv::from_px(wx + 1, wy + 1, 2, 2, 256, 128), cam, cam_bind, instances: Self::make_instances(&self.device, cap), cap, sprites: Vec::new() }
    }

    /// A new encoder holding this frame's uploads: sprites, cameras, terrain uniform.
    fn upload(&mut self, frame: &Frame) -> wgpu::CommandEncoder {
        let n = frame.sprites.len() as u64;
        let render_world = frame.world;
        if n > self.capacity {
            self.capacity = n.next_power_of_two();
            self.instances = Self::make_instances(&self.device, self.capacity);
        }
        let mut enc = self.device.create_command_encoder(&Default::default());
        let upload = |belt: &mut wgpu::util::StagingBelt, enc: &mut wgpu::CommandEncoder, target: &wgpu::Buffer, bytes: &[u8]| {
            if let Some(size) = wgpu::BufferSize::new(bytes.len() as u64) {
                belt.write_buffer(enc, target, 0, size).copy_from_slice(bytes);
            }
        };
        if n > 0 {
            upload(&mut self.belt, &mut enc, &self.instances, bytemuck::cast_slice(&frame.sprites[..n as usize]));
        }
        upload(&mut self.belt, &mut enc, &self.world_buf, bytemuck::bytes_of(&render_world));
        self.fx.upload(&self.device, &mut self.belt, &mut enc, frame);
        if frame.lights.enabled || frame.post.enabled {
            let (w, h) = (self.config.width, self.config.height);
            let (device, format, cam_layout, tex_layout) = (&self.device, self.format, &self.cam_layout, &self.tex_layout);
            let fx = self.fx2d.get_or_insert_with(|| crate::post2d::Fx2dGpu::new(device, format, cam_layout, tex_layout));
            let mapped = frame.batches[..lit_end(frame)].iter().any(|b| matches!(self.textures.get(b.tex.0 as usize), Some(Some(t)) if t.normal.is_some()));
            fx.prepare(device, &mut self.belt, &mut enc, frame, w, h, mapped);
        } else if let Some(fx) = self.fx2d.as_mut() {
            fx.idle();
        }
        upload(&mut self.belt, &mut enc, &self.ui_buf, bytemuck::bytes_of(&frame.ui));
        if let Some(td) = frame.terrain {
            if let Some(Some(t)) = self.terrains.get(td.id as usize) {
                let u = [t.size[0], t.size[1], t.repeat, td.time];
                upload(&mut self.belt, &mut enc, &t.uniform, bytemuck::cast_slice(&u));
            }
        }
        #[cfg(feature = "3d")]
        if frame.scene.enabled {
            let (w, h) = (self.config.width, self.config.height);
            let (device, hdr, format, cfg) = (&self.device, self.hdr_compact, self.format, self.cfg3d);
            let r = self.r3d.get_or_insert_with(|| crate::gfx3d::Renderer3D::new(device, hdr, format, cfg));
            r.prepare(device, &mut self.belt, &mut enc, &frame.scene, w, h);
        }
        #[cfg(feature = "pbr")]
        self.upload_pbr(frame, &mut enc);
        if let Some(o) = self.overlay.as_mut() {
            let n = o.sprites.len() as u64;
            if n > o.cap {
                o.cap = n.next_power_of_two();
                o.instances = Self::make_instances(&self.device, o.cap);
            }
            let cam = crate::camera::ui_uniform(crate::input::V2::new(self.config.width as f32, self.config.height as f32));
            upload(&mut self.belt, &mut enc, &o.cam, bytemuck::bytes_of(&cam));
            if n > 0 {
                upload(&mut self.belt, &mut enc, &o.instances, bytemuck::cast_slice(&o.sprites));
            }
        }
        self.belt.finish_and_recall_on_submit(&enc);
        enc
    }

    /// Prepare this frame's PBR views: render targets first, then the main view.
    #[cfg(feature = "pbr")]
    fn upload_pbr(&mut self, frame: &Frame, enc: &mut wgpu::CommandEncoder) {
        let offscreen = frame.pbr_views.active();
        if !frame.pbr.enabled && offscreen.is_empty() && self.pbr.is_none() {
            return;
        }
        let mut views: Vec<(Option<(TexId, Arc<wgpu::Texture>)>, &crate::pbr::PbrScene)> = Vec::with_capacity(offscreen.len() + 1);
        for (target, scene) in offscreen {
            if let Some(Some(t)) = self.textures.get(target.0 as usize) {
                views.push((Some((*target, t.texture.clone())), scene));
            }
        }
        if frame.pbr.enabled {
            views.push((None, &frame.pbr));
        }
        let size = (self.config.width, self.config.height);
        let device = self.device.clone();
        if views.is_empty() {
            if let Some(p) = self.pbr.as_mut() {
                p.prepare(&device, &mut self.belt, enc, &[], size);
            }
            return;
        }
        // Backdrop sprites, one slot per view.
        let n = views.len() as u64;
        if n > self.backdrops.1 {
            self.backdrops.1 = n.next_power_of_two();
            self.backdrops.0 = Self::make_instances(&device, self.backdrops.1);
        }
        let sz = std::mem::size_of::<Sprite>();
        if let Some(size) = wgpu::BufferSize::new((views.len() * sz) as u64) {
            let mut out = self.belt.write_buffer(enc, &self.backdrops.0, 0, size);
            for (i, (_, s)) in views.iter().enumerate() {
                let sprite = match s.backdrop {
                    Some(b) => Sprite { pos: [0.5, 0.5], size: [1.0, 1.0], uv: b.uv.0, color: b.tint.0, rot: 0.0 },
                    None => Sprite { pos: [0.0; 2], size: [0.0; 2], uv: [0; 4], color: [0; 4], rot: 0.0 },
                };
                out.slice(i * sz..(i + 1) * sz).copy_from_slice(bytemuck::bytes_of(&sprite));
            }
        }
        self.pbr_renderer();
        let p = self.pbr.as_mut().expect("pbr renderer");
        p.prepare(&device, &mut self.belt, enc, &views, size);
    }

    /// Draw view `i`'s backdrop (if any) with the sprite pipeline over the whole target.
    #[cfg(feature = "pbr")]
    fn draw_backdrop(&self, pass: &mut wgpu::RenderPass, i: usize, backdrop: Option<crate::pbr::Backdrop>) {
        let Some(b) = backdrop else { return };
        let Some(Some(t)) = self.textures.get(b.tex.0 as usize) else { return };
        let sz = std::mem::size_of::<Sprite>() as u64;
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.backdrops.2, &[]);
        pass.set_bind_group(1, &t.bind, &[]);
        pass.set_vertex_buffer(0, self.backdrops.0.slice(i as u64 * sz..(i as u64 + 1) * sz));
        pass.draw(0..4, 0..1);
    }

    /// Draw `frame.batches[range]` into `pass` with the sprite pipelines (the default one is
    /// set and the instance buffer bound here). Returns the draw calls.
    fn draw_batches(&self, pass: &mut wgpu::RenderPass, frame: &Frame, range: std::ops::Range<usize>, n: u64) -> u32 {
        let mut draws = 0u32;
        pass.set_pipeline(&self.pipeline);
        if n > 0 {
            pass.set_vertex_buffer(0, self.instances.slice(..n * std::mem::size_of::<Sprite>() as u64));
        }
        let mut cur_cam = None;
        let mut cur_tex = None;
        let mut cur_clip = None;
        // The default material's pipeline is set; others switch it per batch.
        let mut cur_mat = Some(0u16);
        for b in &frame.batches[range] {
            let end = b.end.min(n as u32);
            if end <= b.start {
                continue;
            }
            if cur_mat != Some(b.material) {
                let m = frame.materials().get(b.material as usize).copied().unwrap_or_default();
                let Some(pipe) = self.fx.pipeline(&self.pipeline, &m) else { continue };
                pass.set_pipeline(pipe);
                if m.shader.is_some() {
                    pass.set_bind_group(2, &self.fx.params_bind, &[b.material as u32 * crate::fx2d::PARAM_STRIDE as u32]);
                }
                cur_mat = Some(b.material);
                cur_cam = None;
                cur_tex = None;
            }
            if cur_clip != Some(b.clip) {
                // Scissor from `Frame::set_clip`, cut to the target (wgpu rejects rects
                // outside it). The scissor only affects the sprite draws after this point.
                let (tw, th) = (self.config.width, self.config.height);
                let [x, y, w, h] = b.clip.unwrap_or([0, 0, tw, th]);
                let (x, y) = (x.min(tw), y.min(th));
                let (w, h) = (w.min(tw - x), h.min(th - y));
                if w == 0 || h == 0 {
                    continue;
                }
                pass.set_scissor_rect(x, y, w, h);
                cur_clip = Some(b.clip);
            }
            if cur_cam != Some(b.cam) {
                let bind = match b.cam {
                    Cam::World => &self.world_bind,
                    Cam::Ui => &self.ui_bind,
                };
                pass.set_bind_group(0, bind, &[]);
                cur_cam = Some(b.cam);
            }
            if cur_tex != Some(b.tex) {
                let Some(t) = self.textures.get(b.tex.0 as usize).and_then(|t| t.as_ref()) else { continue };
                pass.set_bind_group(1, &t.bind, &[]);
                cur_tex = Some(b.tex);
            }
            pass.draw(0..4, b.start..end);
            draws += 1;
        }
        draws
    }

    /// Draw the surfaces of the lit world (`Renderer::set_normal_map`) for its lights.
    fn encode_normals(&self, enc: &mut wgpu::CommandEncoder, frame: &Frame, fx: &crate::post2d::Fx2dGpu, n: u64) {
        let Some((mut pass, (w, h))) = fx.normal_pass(enc) else { return };
        if n == 0 {
            return;
        }
        pass.set_vertex_buffer(0, self.instances.slice(..n * std::mem::size_of::<Sprite>() as u64));
        let scale = [w as f32 / self.config.width as f32, h as f32 / self.config.height as f32];
        for b in &frame.batches[..lit_end(frame)] {
            let end = b.end.min(n as u32);
            let plain = frame.materials().get(b.material as usize).is_none_or(|m| m.shader.is_none() && m.blend == crate::sprite::Blend::Alpha);
            let Some(Some(t)) = self.textures.get(b.tex.0 as usize) else { continue };
            if end <= b.start || !plain {
                continue;
            }
            let [x, y, cw, ch] = b.clip.unwrap_or([0, 0, self.config.width, self.config.height]);
            let (x0, y0) = (((x as f32 * scale[0]) as u32).min(w), ((y as f32 * scale[1]) as u32).min(h));
            let (x1, y1) = ((((x + cw) as f32 * scale[0]).ceil() as u32).min(w), (((y + ch) as f32 * scale[1]).ceil() as u32).min(h));
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
            pass.set_bind_group(0, if b.cam == Cam::World { &self.world_bind } else { &self.ui_bind }, &[]);
            match &t.normal {
                Some(map) => {
                    pass.set_pipeline(&fx.normal_mapped);
                    pass.set_bind_group(1, map, &[]);
                }
                None => {
                    pass.set_pipeline(&fx.normal_flat);
                    pass.set_bind_group(1, &t.bind, &[]);
                }
            }
            pass.draw(0..4, b.start..end);
        }
    }

    /// Record the main pass (terrain, then the sprite layers) into `view`.
    fn draw(&self, frame: &Frame, view: &wgpu::TextureView, enc: &mut wgpu::CommandEncoder, timed: bool) {
        let n = (frame.sprites.len() as u64).min(self.capacity);
        let timer = if timed { self.timer.as_ref() } else { None };
        let mut draws = 0u32;
        // The 3D scene renders into its own targets first; its finished image is then the
        // first draw of the main pass.
        #[cfg(feature = "3d")]
        let scene3d = self.r3d.as_ref().filter(|_| frame.scene.enabled);
        #[cfg(not(feature = "3d"))]
        let scene3d: Option<()> = None;
        #[cfg(feature = "pbr")]
        let pbr_views: &[(Option<u32>, bool)] = self.pbr.as_ref().map_or(&[], |p| &p.view_keys);
        #[cfg(not(feature = "pbr"))]
        let pbr_views: &[(Option<u32>, bool)] = &[];
        let pre_passes = scene3d.is_some() || !pbr_views.is_empty();
        #[cfg(feature = "3d")]
        let mut first = if pre_passes { timer.and_then(|t| t.writes(true, false)) } else { None };
        #[cfg(feature = "3d")]
        if let Some(r) = scene3d {
            r.encode(enc, &frame.scene, first.take());
        }
        #[cfg(feature = "pbr")]
        let pbr_main = self.encode_pbr(frame, enc, pbr_views, &mut first, false);
        // 2D lights and post-processing (`Frame::lights`, `Frame::post`): the light map is
        // drawn first; with post, the world goes to an offscreen target finished below.
        let fx2d = self.fx2d.as_ref().filter(|_| frame.lights.enabled || frame.post.enabled);
        let split = frame.world_end().unwrap_or(frame.batches.len()).min(frame.batches.len());
        let (target_w, target_h) = (self.config.width, self.config.height);
        let post_view = fx2d.filter(|_| frame.post.enabled).and_then(|fx| fx.scene_view());
        let post_on = post_view.is_some();
        if let Some(fx) = fx2d.filter(|_| frame.lights.enabled) {
            self.encode_normals(enc, frame, fx, n);
            fx.encode_lights(enc, frame, &self.world_bind);
        }
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: post_view.unwrap_or(view),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: frame.clear[0],
                            g: frame.clear[1],
                            b: frame.clear[2],
                            a: frame.clear[3],
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: timer.and_then(|t| t.writes(!pre_passes, true)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            #[cfg(feature = "3d")]
            if let Some(r) = scene3d {
                r.draw_finish(&mut pass);
            }
            #[cfg(feature = "pbr")]
            if let (Some(i), Some(p)) = (pbr_main, self.pbr.as_ref()) {
                self.draw_backdrop(&mut pass, i, frame.pbr.backdrop);
                p.draw_finish(&mut pass, i);
            }
            if let Some(td) = frame.terrain {
                if let Some(Some(t)) = self.terrains.get(td.id as usize) {
                    let pipeline = if t.extension.is_some() {
                        &self.extended_terrain_pipeline
                    } else {
                        &self.terrain_pipeline
                    };

                    let (pipe, _) = pipeline.as_ref()
                        .expect("terrain pipeline registered");

                    pass.set_pipeline(pipe);
                    pass.set_bind_group(0, &self.world_bind, &[]);
                    pass.set_bind_group(1, &t.bind, &[]);
                    pass.draw(0..4, 0..1);
                }
            }
            match fx2d {
                None => draws += self.draw_batches(&mut pass, frame, 0..frame.batches.len(), n),
                Some(fx) => {
                    let lit = lit_end(frame);
                    draws += self.draw_batches(&mut pass, frame, 0..lit, n);
                    if frame.lights.enabled {
                        pass.set_scissor_rect(0, 0, target_w, target_h);
                        fx.draw_light_composite(&mut pass);
                    }
                    if lit < split {
                        draws += self.draw_batches(&mut pass, frame, lit..split, n);
                    }
                    if !post_on {
                        draws += self.draw_batches(&mut pass, frame, split..frame.batches.len(), n);
                    }
                }
            }
            if !post_on {
                self.draw_overlay(&mut pass);
            }
        }
        if let (Some(fx), true) = (fx2d, post_on) {
            fx.encode_bloom(enc, frame);
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("post2d"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            fx.draw_composite(&mut pass, frame);
            draws += self.draw_batches(&mut pass, frame, split..frame.batches.len(), n);
            self.draw_overlay(&mut pass);
        }
        let _ = (target_w, target_h);
        self.draws.set(draws);
    }

    /// The engine's `PK_PERF` panel, over everything.
    fn draw_overlay(&self, pass: &mut wgpu::RenderPass) {
        if let Some(o) = self.overlay.as_ref().filter(|o| !o.sprites.is_empty()) {
            pass.set_scissor_rect(0, 0, self.config.width, self.config.height);
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &o.cam_bind, &[]);
            pass.set_bind_group(1, &o.bind, &[]);
            pass.set_vertex_buffer(0, o.instances.slice(..));
            pass.draw(0..4, 0..o.sprites.len() as u32);
        }
    }
}

impl Renderer {
    /// Encode every PBR view's passes; render targets get their finished image here. Returns
    /// the main view's index, whose finish is drawn in the main pass.
    #[cfg(feature = "pbr")]
    fn encode_pbr(&self, frame: &Frame, enc: &mut wgpu::CommandEncoder, views: &[(Option<u32>, bool)], first: &mut Option<wgpu::RenderPassTimestampWrites<'_>>, offscreen_only: bool) -> Option<usize> {
        let p = self.pbr.as_ref()?;
        let textures = &self.textures;
        let tex = |id: TexId| textures.get(id.0 as usize).and_then(|t| t.as_ref()).map(|t| &t.bind);
        let mut main = None;
        let offscreen = frame.pbr_views.active();
        for (i, &(key, alpha)) in views.iter().enumerate() {
            if key.is_none() && offscreen_only {
                continue;
            }
            p.encode_view(enc, i, &tex, first);
            let Some(target) = key else {
                main = Some(i);
                continue;
            };
            let Some(view) = p.target_view(TexId(target)) else { continue };
            let scene = offscreen.iter().find(|(t, _)| t.0 == target).map(|(_, s)| s);
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pbr target"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(if alpha { wgpu::Color::TRANSPARENT } else { wgpu::Color::BLACK }), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.draw_backdrop(&mut pass, i, scene.and_then(|s| s.backdrop));
            p.draw_finish(&mut pass, i);
        }
        main
    }
}

/// True when a Metal adapter exists (tests that need a GPU skip without one).
#[cfg(any(test, all(feature = "png", target_os = "macos")))]
pub(crate) fn tests_gpu() -> bool {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::METAL, ..wgpu::InstanceDescriptor::new_without_display_handle() });
    let ok = pollster::block_on(instance.request_adapter(&Default::default())).is_ok();
    if !ok {
        eprintln!("no Metal adapter: GPU test skipped");
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::tests_gpu as gpu;

    #[test]
    fn offscreen_renderer_draws_and_reads_back_at_any_size() {
        use crate::sprite::{Cam, Frame, Rgba, Uv};
        if !gpu() {
            return;
        }
        let mut r = super::Renderer::offscreen(64, 32);
        assert_eq!(r.size(), (64, 32));
        let tex = r.create_texture(1, 1, &[255, 255, 255, 255], super::Filter::Nearest);
        let draw = |w: f32, h: f32| {
            let mut f = Frame::default();
            f.clear = [0.0, 0.0, 1.0, 1.0];
            f.ui = crate::camera::ui_uniform(crate::input::V2::new(w, h));
            f.layer(tex, Cam::Ui);
            // Red left half.
            f.rect(0.0, 0.0, w / 2.0, h, Uv::FULL, Rgba::rgb(255, 0, 0));
            f
        };
        // Drawing a frame with no window or display must work (headless runs).
        assert!(r.render(&draw(64.0, 32.0)));
        let full = r.capture_image(&draw(64.0, 32.0));
        assert_eq!((full.w, full.h), (64, 32));
        let px = |im: &crate::image::Image, x: u32, y: u32| im.data[((y * im.w + x) * 4) as usize..][..4].to_vec();
        assert_eq!(px(&full, 5, 5), [255, 0, 0, 255]);
        assert_eq!(px(&full, 50, 20), [0, 0, 255, 255]);
        let small = r.render_image(&draw(20.0, 10.0), 20, 10);
        assert_eq!((small.w, small.h), (20, 10));
        assert_eq!(px(&small, 2, 2), [255, 0, 0, 255]);
        assert_eq!(px(&small, 15, 8), [0, 0, 255, 255]);
        // The drawable keeps its size.
        assert_eq!(r.size(), (64, 32));
        r.resize(30, 20);
        assert_eq!(r.capture_image(&draw(30.0, 20.0)).w, 30);
    }

    #[test]
    fn blend_modes_and_sprite_shaders_draw() {
        use crate::sprite::{Blend, Cam, Frame, Rgba, SpriteMaterial, Uv};
        if !gpu() {
            return;
        }
        let mut r = super::Renderer::offscreen(40, 10);
        let tex = r.create_texture(1, 1, &[255, 255, 255, 255], super::Filter::Nearest);
        let shader = r
            .create_sprite_shader("fn shade(f: Frag) -> vec4<f32> { return vec4<f32>(params.a.rgb * f.local.x, 1.0) * sample(f.uv).a; }")
            .expect("compiles");
        assert!(r.create_sprite_shader("fn shade(f: Frag) -> vec4<f32> { return nope; }").is_err(), "bad WGSL is an error, not a panic");
        let mut f = Frame::default();
        // A grey background, then 10 px columns: add, multiply, screen, shader.
        f.clear = [0.0, 0.0, 0.0, 1.0];
        f.ui = crate::camera::ui_uniform(crate::input::V2::new(40.0, 10.0));
        f.layer(tex, Cam::Ui);
        f.rect(0.0, 0.0, 40.0, 10.0, Uv::FULL, Rgba::rgb(128, 128, 128));
        for (i, b) in [Blend::Add, Blend::Multiply, Blend::Screen].into_iter().enumerate() {
            f.set_blend(b);
            f.rect(i as f32 * 10.0, 0.0, 10.0, 10.0, Uv::FULL, Rgba::rgb(128, 0, 255));
        }
        f.set_material(SpriteMaterial::shader(shader, [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        f.rect(30.0, 0.0, 10.0, 10.0, Uv::FULL, Rgba::WHITE);
        let im = r.capture_image(&f);
        let px = |x: u32| im.data[((5 * im.w + x) * 4) as usize..][..3].to_vec();
        let near = |a: Vec<u8>, b: [u8; 3]| a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() <= 2);
        assert!(near(px(5), [255, 128, 255]), "add {:?}", px(5));
        assert!(near(px(15), [64, 0, 128]), "multiply {:?}", px(15));
        assert!(near(px(25), [192, 128, 255]), "screen {:?}", px(25));
        // Green ramping across the quad from the shader's `local.x`.
        let (a, b) = (px(31), px(38));
        assert!(a[1] < b[1] && b[1] > 200 && a[0] == 0 && a[2] == 0, "shader {a:?} {b:?}");
        // Hot reload: new source under the same id; a broken edit keeps the last good one.
        r.replace_sprite_shader(shader, "fn shade(f: Frag) -> vec4<f32> { return vec4<f32>(0.0, 0.0, 1.0, 1.0) * sample(f.uv).a; }").expect("recompiles");
        let im = r.capture_image(&f);
        assert_eq!(im.data[((5 * im.w + 35) * 4) as usize..][..3], [0, 0, 255]);
        assert!(r.replace_sprite_shader(shader, "fn shade(f: Frag) -> vec4<f32> { return oops; }").is_err());
        let im = r.capture_image(&f);
        assert_eq!(im.data[((5 * im.w + 35) * 4) as usize..][..3], [0, 0, 255]);
    }

    #[test]
    fn lights_shadows_and_post_apply_to_the_world_only() {
        use crate::post2d::Light2D;
        use crate::sprite::{Cam, Frame, Rgba, Uv};
        use crate::input::V2;
        if !gpu() {
            return;
        }
        let mut r = super::Renderer::offscreen(64, 32);
        let tex = r.create_texture(1, 1, &[255, 255, 255, 255], super::Filter::Nearest);
        let draw = |lights: bool, post: bool| {
            let mut f = Frame::default();
            f.world = crate::camera::ui_uniform(V2::new(64.0, 32.0));
            f.ui = f.world;
            f.layer(tex, Cam::World);
            f.rect(0.0, 0.0, 64.0, 32.0, Uv::FULL, Rgba::WHITE);
            f.lights.enabled = lights;
            f.lights.ambient = [0.25, 0.25, 0.25];
            f.lights.add(Light2D::point(V2::new(16.0, 16.0), 14.0, [1.0, 1.0, 1.0], 1.0));
            // A wall right of the light shadows everything behind it.
            f.lights.occluder(V2::new(24.0, 0.0), V2::new(24.0, 32.0));
            f.post.enabled = post;
            f.post.saturation = 0.0;
            f.post.tint = [1.0, 0.5, 0.5];
            f.end_world();
            f.layer(tex, Cam::Ui);
            f.rect(60.0, 0.0, 4.0, 4.0, Uv::FULL, Rgba::rgb(0, 255, 0));
            f
        };
        let px = |im: &crate::image::Image, x: u32, y: u32| im.data[((y * im.w + x) * 4) as usize..][..3].to_vec();
        let lit = r.capture_image(&draw(true, false));
        let centre = px(&lit, 16, 16);
        assert!(centre[0] > 240, "lit under the light: {centre:?}");
        let near = px(&lit, 22, 16);
        assert!(near[0] > 90 && near[0] < 240, "falling off: {near:?}");
        let behind = px(&lit, 28, 16);
        assert!((60..=70).contains(&behind[0]), "ambient only behind the wall: {behind:?}");
        assert_eq!(px(&lit, 62, 2), [0, 255, 0], "the HUD after end_world is unlit");
        let graded = r.capture_image(&draw(false, true));
        let g = px(&graded, 10, 16);
        assert!(g[0] > 240 && (g[1] as i32 - 128).abs() < 4 && g[1] == g[2], "grade and tint apply to the world: {g:?}");
        assert_eq!(px(&graded, 62, 2), [0, 255, 0], "but not to the HUD");
        // Both at once, and back to a plain frame.
        let both = r.capture_image(&draw(true, true));
        assert!(px(&both, 28, 16)[0] < 80);
        let plain = r.capture_image(&draw(false, false));
        assert_eq!(px(&plain, 28, 16), [255, 255, 255]);
        // Turned off, their targets are freed after a second of frames.
        assert!(r.fx2d.as_ref().unwrap().target_bytes() > 0);
        for _ in 0..62 {
            r.capture_image(&draw(false, false));
        }
        assert_eq!(r.fx2d.as_ref().unwrap().target_bytes(), 0);
        // And come back when needed.
        let again = r.capture_image(&draw(true, false));
        assert_eq!(px(&again, 28, 16), px(&lit, 28, 16));
    }

    /// Bloom spreads light past a bright cube's edge and adds nothing when off; a mirror
    /// shows a cube standing on it upside down, through a game's own scene shader.
    #[cfg(feature = "3d")]
    #[test]
    fn scene_bloom_and_mirror() {
        use crate::gfx3d::{Mirror, Scene3DConfig};
        use crate::mesh::{rgb, MeshBuilder, UNLIT};
        use crate::sprite::Frame;
        use glam::{Mat4, Vec3};
        if !gpu() {
            return;
        }
        // The default shader, with the floor (surface 1) showing the reflection.
        const NEEDLE: &str = "    var base = i.color;";
        let src = include_str!("scene.wgsl");
        assert!(src.contains(NEEDLE));
        let src = src.replace(NEEDLE, "    if (i.surface == 1u) { return vec4<f32>(textureSampleLevel(mirror_tex, tiled, i.clip.xy * g.mirror.zw, 0.0).rgb, 1.0); }\n    var base = i.color;");
        let mut r = super::Renderer::offscreen(128, 128);
        r.configure_3d(Scene3DConfig { scene_shader: Some(Box::leak(src.into_boxed_str())), ..Default::default() });
        let mut mesh = |surface: u32, half: Vec3| {
            let mut b = MeshBuilder::new();
            b.surface = surface;
            b.cube(Vec3::ZERO, half, rgb(0xffffff));
            r.upload_mesh(&b.finish())
        };
        let (lamp, floor) = (mesh(UNLIT, Vec3::splat(0.5)), mesh(1, Vec3::new(20.0, 0.05, 20.0)));
        let draw = |bloom: f32, mirror: Option<Mirror>| {
            let mut f = Frame::default();
            let s = &mut f.scene;
            s.enabled = true;
            s.shadow_strength = 0.0;
            s.look(Vec3::new(0.0, 2.0, 10.0), Vec3::new(0.0, 0.0, 0.0), 0.8, 1.0);
            s.bloom.intensity = bloom;
            s.mirror = mirror;
            // Green, from 1 to 2 above the floor, whose top is at 0.
            s.draw(lamp, Mat4::from_translation(Vec3::Y * 1.5), [0.0, 1.0, 0.0, 0.0]);
            s.draw(floor, Mat4::from_translation(Vec3::Y * -0.05), [1.0, 1.0, 1.0, 0.0]);
            f
        };
        let at = |f: &Frame, im: &crate::image::Image, p: Vec3| {
            let (x, y) = f.scene.to_screen(p, 128.0, 128.0).expect("on screen");
            im.data[((y as u32 * im.w + x as u32) * 4 + 1) as usize]
        };
        let beside = Vec3::new(0.75, 1.5, 0.5);
        let under = Vec3::new(0.0, -1.5, 0.5);
        let f = draw(0.0, None);
        let plain = r.capture_image(&f);
        assert!(at(&f, &plain, Vec3::new(0.0, 1.5, 0.5)) > 200, "the lamp");
        assert_eq!((at(&f, &plain, beside), at(&f, &plain, under)), (0, 0), "no glow, no reflection");
        let f = draw(1.0, None);
        let glow = r.capture_image(&f);
        assert!(at(&f, &glow, beside) > 20, "glow beside the lamp: {}", at(&f, &glow, beside));
        let f = draw(0.0, Some(Mirror::at(0.0)));
        let im = r.capture_image(&f);
        assert!(at(&f, &im, under) > 200, "reflected: {}", at(&f, &im, under));
        assert_eq!(at(&f, &im, Vec3::new(0.0, -0.5, 0.5)), 0, "the gap under the lamp is reflected too");
        // Turned off again, the picture is the first one, pixel for pixel.
        assert_eq!(r.capture_image(&draw(0.0, None)).data, plain.data);
    }

    /// ASTC and RGBA8 texture data become sprites: compressed where the GPU samples it,
    /// decoded on the CPU where it doesn't, the same picture either way.
    #[cfg(feature = "3d")]
    #[test]
    fn a_group_of_a_destroyed_mesh_does_not_draw_the_next_one() {
        if !gpu() {
            return;
        }
        let mut r = super::Renderer::offscreen(32, 32);
        let mut b = crate::mesh::MeshBuilder::new();
        b.cube(glam::Vec3::ZERO, glam::Vec3::ONE, [255; 4]);
        let cube = b.finish();
        let first = r.upload_mesh(&cube);
        let group = r.create_instance_group(first, &[crate::gfx3d::Instance { model: glam::Mat4::IDENTITY.to_cols_array_2d(), tint: [1.0; 4] }]);
        let drawn = |r: &mut super::Renderer| {
            let mut f = crate::sprite::Frame::default();
            f.scene.enabled = true;
            f.scene.look(glam::Vec3::new(0.0, 2.0, 8.0), glam::Vec3::ZERO, 0.8, 1.0);
            f.scene.draw_group(group);
            r.render(&f);
            r.scene_drawn().0
        };
        assert_eq!(drawn(&mut r), 1);
        r.destroy_mesh(first);
        assert_eq!(r.upload_mesh(&cube), first, "the slot is used again");
        assert_eq!(drawn(&mut r), 0);
    }

    #[test]
    fn narrow_spotlights_are_bright_inside() {
        use crate::{post2d::Light2D, Cam, Frame, Rgba, Uv, V2};
        if !gpu() {
            return;
        }
        let mut r = super::Renderer::offscreen(200, 100);
        let white = r.create_texture(1, 1, &[255; 4], super::Filter::Nearest);
        let mut lit = |half: f32| {
            let mut f = Frame::default();
            f.world = crate::camera::ui_uniform(V2::new(200.0, 100.0));
            f.layer(white, Cam::World);
            f.rect(0.0, 0.0, 200.0, 100.0, Uv::FULL, Rgba::rgb(200, 200, 200));
            f.lights.enabled = true;
            f.lights.ambient = [0.0; 3];
            f.lights.add(Light2D::spot(V2::new(10.0, 50.0), 400.0, [1.0; 3], 1.0, 0.0, half));
            let im = r.capture_image(&f);
            let px = |x: usize, y: usize| im.data[(y * 200 + x) * 4];
            (px(100, 50), px(100, 95))
        };
        let (wide, narrow) = (lit(0.8), lit(0.17));
        assert!(narrow.0.abs_diff(wide.0) < 6, "{narrow:?} {wide:?}");
        assert_eq!(narrow.1, 0, "and dark outside");
    }

    /// A ridge lit from the left is brighter on its left slope, wherever its sprite is turned;
    /// a flat map changes nothing; gloss only adds.
    #[test]
    fn normal_maps_catch_the_light() {
        use crate::{post2d::encode_normal, post2d::Light2D, Cam, Frame, Rgba, Uv, V2};
        if !gpu() {
            return;
        }
        let mut r = super::Renderer::offscreen(120, 60);
        // Left half leans left, right half leans right.
        let ridge: Vec<u8> = (0..4).flat_map(|i| encode_normal(if i % 2 == 0 { -0.6 } else { 0.6 }, 0.0, 0.0, 1.0)).collect();
        let level = |gloss: f32| (0..4).flat_map(|_| encode_normal(0.0, 0.0, gloss, 1.0)).collect::<Vec<u8>>();
        let mut make = |map: Option<Vec<u8>>| {
            let t = r.create_texture(2, 2, &[255; 16], super::Filter::Nearest);
            if let Some(m) = map {
                r.set_normal_map(t, &m);
            }
            t
        };
        let (plain, flat, glossy, ridged) = (make(None), make(Some(level(0.0))), make(Some(level(1.0))), make(Some(ridge)));
        let mut lit_from = |height: f32, tex, uv: Uv, rot: f32, clip: Option<[f32; 4]>| {
            let mut f = Frame::default();
            f.world = crate::camera::ui_uniform(V2::new(120.0, 60.0));
            f.set_clip(clip);
            f.layer(tex, Cam::World);
            f.quad_rot(80.0, 30.0, 40.0, 40.0, rot, uv, Rgba::rgb(200, 200, 200));
            f.lights.enabled = true;
            f.lights.scale = 1.0;
            f.lights.ambient = [0.1; 3];
            f.lights.height = height;
            f.lights.add(Light2D::point(V2::new(0.0, 30.0), 200.0, [1.0; 3], 0.6));
            r.capture_image(&f)
        };
        let px = |im: &crate::image::Image, x: usize| im.data[(30 * 120 + x) * 4] as i32;
        // Gloss shines under a light high enough to reflect off a level surface.
        let (g, dull) = (lit_from(200.0, glossy, Uv::FULL, 0.0, None), lit_from(200.0, plain, Uv::FULL, 0.0, None));
        assert!(g.data.iter().zip(&dull.data).all(|(a, b)| a >= b) && px(&g, 62) > px(&dull, 62) + 10, "gloss adds");
        let mut lit = |tex, uv, rot, clip| lit_from(10.0, tex, uv, rot, clip);
        let base = lit(plain, Uv::FULL, 0.0, None);
        assert_eq!(lit(flat, Uv::FULL, 0.0, None).data, base.data, "a flat surface is lit as without a map");
        let im = lit(ridged, Uv::FULL, 0.0, None);
        let (near, far) = (px(&im, 66), px(&im, 94));
        assert!(near > px(&base, 66) + 10 && far < px(&base, 94) - 30, "near {near}, far {far}");
        // Turned half round or mirrored, the slopes swap sides: what faces the light still shines.
        for (uv, rot) in [(Uv::FULL, std::f32::consts::PI), (Uv::FULL.flip_x(), 0.0)] {
            let im = lit(ridged, uv, rot, None);
            assert!((px(&im, 66) - near).abs() <= 2 && (px(&im, 94) - far).abs() <= 2, "{} {}", px(&im, 66), px(&im, 94));
        }
        let cut = lit(ridged, Uv::FULL, 0.0, Some([60.0, 0.0, 20.0, 60.0]));
        assert_eq!((px(&cut, 66), px(&cut, 94)), (near, 0), "clipped as the sprite is");
    }

    #[test]
    fn sight_darkens_what_walls_hide_and_glowing_sprites_stay_bright() {
        use crate::{post2d::Sight2D, Cam, Frame, Rgba, Uv, V2};
        if !gpu() {
            return;
        }
        let mut r = super::Renderer::offscreen(120, 60);
        let white = r.create_texture(1, 1, &[255; 4], super::Filter::Nearest);
        let mut look = |softness: f32| {
            let mut f = Frame::default();
            f.world = crate::camera::ui_uniform(V2::new(120.0, 60.0));
            f.ui = f.world;
            f.layer(white, Cam::World);
            f.rect(0.0, 0.0, 120.0, 60.0, Uv::FULL, Rgba::rgb(200, 200, 200));
            f.end_lit();
            f.rect(100.0, 28.0, 6.0, 6.0, Uv::FULL, Rgba::rgb(200, 0, 0));
            f.end_world();
            f.rect(110.0, 28.0, 6.0, 6.0, Uv::FULL, Rgba::rgb(0, 200, 0));
            f.lights.enabled = true;
            f.lights.scale = 1.0;
            f.lights.ambient = [1.0; 3];
            f.lights.occluder(V2::new(60.0, 20.0), V2::new(60.0, 60.0));
            f.lights.sight = Some(Sight2D { softness, ..Sight2D::new(V2::new(20.0, 30.0), 400.0, 0.25) });
            f.post.enabled = true;
            f.post.tint = [0.5, 1.0, 1.0];
            r.capture_image(&f)
        };
        let px = |im: &crate::image::Image, x: usize, y: usize| [0, 1, 2].map(|c| im.data[(y * 120 + x) * 4 + c]);
        let hard = look(0.0);
        assert_eq!(px(&hard, 40, 30)[1], 200, "in view");
        assert_eq!(px(&hard, 90, 5)[1], 200, "over the wall's end");
        assert!(px(&hard, 80, 40)[1].abs_diff(50) <= 2, "hidden: {:?}", px(&hard, 80, 40));
        assert_eq!(px(&hard, 103, 30), [100, 0, 0], "a glow behind the wall keeps its colour, graded");
        assert_eq!(px(&hard, 113, 30), [0, 200, 0], "the HUD is neither");
        let soft = look(4.0);
        assert!(px(&soft, 80, 40)[1].abs_diff(50) <= 4, "hidden from every eye: {:?}", px(&soft, 80, 40));
        let steps: std::collections::BTreeSet<u8> = (0..30).map(|y| px(&soft, 95, y)[1]).collect();
        assert!(steps.len() >= 5, "a soft edge has steps: {steps:?}");
    }

    #[cfg(feature = "ktx2")]
    #[test]
    fn compressed_sprite_textures_draw() {
        use crate::input::V2;
        use crate::ktx2::{TexelFormat, TextureData};
        use crate::sprite::{Cam, Frame, Rgba, Uv};
        if !gpu() {
            return;
        }
        let mut r = super::Renderer::offscreen(16, 16);
        // ASTC "void extent" blocks: one solid colour each (16-bit RGBA), here orange.
        let block = [0xFC, 0xFD, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x80, 0x00, 0x00, 0xFF, 0xFF];
        let astc = TextureData { name: "orange".into(), width: 8, height: 8, depth: 1, format: TexelFormat::Astc4x4, srgb: false, levels: vec![block.repeat(4)] };
        let rgba = TextureData::rgba8("blue", 4, 4, [0, 0, 255, 255].repeat(16), false);
        let draw = |r: &mut super::Renderer, data: &TextureData| {
            let tex = r.create_texture_data(data, super::Filter::Linear).expect("uploads");
            let mut f = Frame::default();
            f.ui = crate::camera::ui_uniform(V2::new(16.0, 16.0));
            f.layer(tex, Cam::Ui);
            f.rect(0.0, 0.0, 16.0, 16.0, Uv::FULL, Rgba::WHITE);
            let im = r.capture_image(&f);
            im.data[((8 * 16 + 8) * 4) as usize..][..3].to_vec()
        };
        let o = draw(&mut r, &astc);
        assert!(o[0] > 250 && (o[1] as i32 - 128).abs() < 3 && o[2] < 3, "orange from ASTC: {o:?}");
        assert_eq!(draw(&mut r, &rgba), [0, 0, 255]);
        // Decoded on the CPU when the GPU can't sample ASTC: same colour.
        let decoded = astc.to_rgba8().unwrap();
        let px = &decoded.levels[0][..4];
        assert!(px[0] > 250 && (px[1] as i32 - 128).abs() < 3, "{px:?}");
        assert!(r.stats().texture_bytes > 0);
    }

    #[cfg(feature = "3d")]
    #[test]
    fn dynamic_scale_follows_budget() {
        use std::time::{Duration, Instant};
        let mut d = super::DynamicScale::new(8.0, 0.5, 0);
        let t0 = Instant::now();
        let near = |got: Option<f32>, want: Option<f32>| match (got, want) {
            (Some(g), Some(w)) => (g - w).abs() < 1e-4,
            (g, w) => g == w,
        };
        // Over budget: down by at most two steps, never below the floor.
        assert!(near(d.update(16.0, 1.0, t0), Some(0.9)));
        assert!(near(d.update(16.0, 0.9, t0 + Duration::from_millis(100)), None), "holds for half a second");
        assert!(near(d.update(40.0, 0.55, t0 + Duration::from_secs(1)), Some(0.5)));
        assert!(near(d.update(40.0, 0.5, t0 + Duration::from_secs(2)), None), "at the floor");
        // Well under budget: back up one step at a time; near the budget: stay.
        // The average needs a few frames to come down from 40 ms.
        let t3 = t0 + Duration::from_secs(3);
        let ups: Vec<f32> = (0..40).filter_map(|_| d.update(3.0, 0.5, t3)).collect();
        assert!(ups.len() == 1 && near(Some(ups[0]), Some(0.55)), "{ups:?}");
        let mut steady = super::DynamicScale::new(8.0, 0.5, 0);
        assert!(near(steady.update(7.0, 0.55, t0), None), "within the budget band");
        assert!(near(d.update(1.0, 1.0, t0 + Duration::from_secs(5)), None), "at full resolution");
    }

    #[test]
    fn shaders_validate() {
        let fragment = "    col = mix(col, m[3].rgb * m[6].a, 0.1);";
        for src in [super::SHADER.to_string(), crate::terrain::SHADER.to_string(), crate::terrain::extended_shader(fragment)] {
            let module = naga::front::wgsl::parse_str(&src).expect("WGSL parses");
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
                .validate(&module)
                .expect("WGSL validates");
        }
    }
}
