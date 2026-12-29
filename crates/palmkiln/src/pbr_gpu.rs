//! GPU side of the PBR renderer (feature `pbr`): model and texture uploads, environments,
//! pipelines, per-frame culling and sorting, and the passes.
//!
//! Per view (the main view and each render target) a frame is: an optional shadow pass
//! (depth only), one scene pass into 4x MSAA colour and depth that live only in tile
//! memory (`TRANSIENT_ATTACHMENT`, stored as `Discard`) and resolve into a single-sample
//! HDR image, the bloom chain at up to 512 pixels high, and the finish draw (bloom
//! composite, grading, tone map, dither) as the first draw of the pass that shows it.
//! That follows Apple's guidance for tile-based GPUs ("Metal Best Practices Guide":
//! load and store actions, memoryless render targets, few render passes). Per-frame data
//! goes through the renderer's staging belt into buffers that only grow.

use crate::model::{AlphaMode, ModelData, TexelFormat, TextureData, Wrap};
use crate::pbr::*;
use crate::sprite::TexId;
use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use std::collections::HashMap;
use std::sync::Arc;
use wgpu::util::DeviceExt;

const SHADER: &str = include_str!("pbr.wgsl");
const POST_SHADER: &str = include_str!("pbr_post.wgsl");
const ENV_SHADER: &str = include_str!("pbr_env.wgsl");
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const ALPHA_HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const VIEW_STRIDE: u64 = 768;
const MATERIAL_STRIDE: u64 = 256;

pub use crate::ktx2::TextureCaps;

impl ModelData {
    /// Decode, on the CPU, the textures this GPU can't sample (ASTC on a GPU without it).
    /// `upload_model` does this too, but on the main thread; call it on the loading thread
    /// with `Renderer::texture_caps()`.
    pub fn decode_unsupported(&mut self, caps: TextureCaps) {
        for img in &mut self.images {
            if !caps.supports(img.format) || (img.format.is_compressed() && (!img.width.is_multiple_of(4) || !img.height.is_multiple_of(4))) {
                if let Some(t) = img.to_rgba8() {
                    *img = t;
                }
            }
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuVertex {
    pos: [f32; 3],
    normal: [i16; 4],
    tangent: [i16; 4],
    uv: [f32; 2],
    uv1: [f32; 2],
    color: [u16; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuPoint {
    pos_range: [f32; 4],
    color_radius: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ViewU {
    view_proj: [[f32; 4]; 4],
    light_vp: [[f32; 4]; 4],
    cam_pos: [f32; 4],
    cam_fwd: [f32; 4],
    cam_right: [f32; 4],
    cam_up: [f32; 4],
    sun_dir: [f32; 4],
    sun_color: [f32; 4],
    fill_dir: [f32; 4],
    fill_color: [f32; 4],
    ambient: [f32; 4],
    env: [f32; 4],
    sh: [[f32; 4]; 9],
    fog_color: [f32; 4],
    fog: [f32; 4],
    shadow: [f32; 4],
    misc: [f32; 4],
    points: [GpuPoint; MAX_POINT_LIGHTS],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MaterialU {
    base: [f32; 4],
    emissive: [f32; 4],
    pbr: [f32; 4],
    alpha: [f32; 4],
    /// 1 where a texture reads TEXCOORD_1: base colour, metallic-roughness, normal,
    /// occlusion; emissive in `sets2.x`.
    sets: [f32; 4],
    sets2: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FinishU {
    a: [f32; 4],
    grade: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct EnvU {
    a: [f32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Opaque,
    Mask,
    Blend,
    /// Depth only, before a faded model's blended draws (hides its inner surfaces).
    Depth,
    ShadowOpaque,
    ShadowMask,
    Quad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PipeKey {
    kind: Kind,
    double_sided: bool,
    alpha: bool,
    /// Front faces wind clockwise (a mirrored transform).
    mirrored: bool,
}

struct GpuPrim {
    first_index: u32,
    index_count: u32,
    base_vertex: u32,
    vertex_count: u32,
    /// Joint indices and weights for each skin the mesh is drawn with: (skin, offset).
    skins: Vec<(u32, u32)>,
    morph_offset: u32,
    skinned: bool,
    morphs: bool,
}

struct GpuMaterial {
    bind: wgpu::BindGroup,
    alpha: AlphaMode,
    double_sided: bool,
}

struct GpuModel {
    generation: u32,
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    index: wgpu::IndexFormat,
    prims: Vec<GpuPrim>,
    bind: wgpu::BindGroup,
    materials: Vec<GpuMaterial>,
    bytes: u64,
}

struct GpuEnv {
    bind: wgpu::BindGroup,
    sh: [[f32; 4]; 9],
    max_mip: f32,
}

struct ViewTargets {
    w: u32,
    h: u32,
    alpha: bool,
    msaa: Option<wgpu::TextureView>,
    depth: wgpu::TextureView,
    hdr: wgpu::TextureView,
    bloom: Vec<wgpu::TextureView>,
    bloom_down: Vec<wgpu::BindGroup>,
    bloom_up: Vec<wgpu::BindGroup>,
    bloom_buf: wgpu::Buffer,
    finish_buf: wgpu::Buffer,
    finish: wgpu::BindGroup,
    /// Render target texture (offscreen views) and its view.
    target: Option<(Arc<wgpu::Texture>, wgpu::TextureView)>,
}

#[derive(Clone, Copy, Debug)]
struct Draw {
    key: PipeKey,
    model: u32,
    prim: u32,
    material: u32,
    start: u32,
    end: u32,
}

#[derive(Clone, Copy, Debug)]
struct Batch {
    tex: TexId,
    start: u32,
    end: u32,
}

/// One view's work this frame.
struct Prepared {
    key: Option<u32>,
    view_offset: u32,
    shadows: bool,
    draws: std::ops::Range<usize>,
    /// Where opaque/mask, blended and shadow draws split `draws`.
    blend_at: usize,
    shadow_at: usize,
    decals: std::ops::Range<usize>,
    quads: std::ops::Range<usize>,
    env: Option<u32>,
    bloom_mips: u32,
    bloom: Bloom,
    clear: wgpu::Color,
    alpha: bool,
    pub drawn: (u32, u32),
}

pub(crate) struct PbrRenderer {
    cfg: PbrConfig,
    pub caps: TextureCaps,
    hdr: wgpu::TextureFormat,
    shader: wgpu::ShaderModule,
    view_layout: wgpu::BindGroupLayout,
    /// Group 0 of the shadow pass: the view without the shadow map it writes.
    shadow_view_layout: wgpu::BindGroupLayout,
    mat_layout: wgpu::BindGroupLayout,
    model_layout: wgpu::BindGroupLayout,
    env_layout: wgpu::BindGroupLayout,
    bloom_layout: wgpu::BindGroupLayout,
    finish_layout: wgpu::BindGroupLayout,
    env_src_layout: wgpu::BindGroupLayout,
    mesh_pl: wgpu::PipelineLayout,
    shadow_pl: wgpu::PipelineLayout,
    quad_pl: wgpu::PipelineLayout,
    pipes: HashMap<PipeKey, wgpu::RenderPipeline>,
    bloom_pipes: [wgpu::RenderPipeline; 3],
    finish_opaque: wgpu::RenderPipeline,
    finish_blend: wgpu::RenderPipeline,
    env_pipe: wgpu::RenderPipeline,
    view_buf: wgpu::Buffer,
    view_cap: u64,
    palette_buf: wgpu::Buffer,
    palette_cap: u64,
    weights_buf: wgpu::Buffer,
    weights_cap: u64,
    view_bind: wgpu::BindGroup,
    shadow_view_bind: wgpu::BindGroup,
    shadow_view: wgpu::TextureView,
    shadow_samp: wgpu::Sampler,
    clamp_samp: wgpu::Sampler,
    env_samp: wgpu::Sampler,
    dfg: wgpu::TextureView,
    tony: wgpu::TextureView,
    inst_buf: wgpu::Buffer,
    inst_cap: u64,
    quad_buf: wgpu::Buffer,
    quad_cap: u64,
    samplers: HashMap<(Wrap, Wrap, bool), wgpu::Sampler>,
    white: wgpu::TextureView,
    flat_normal: wgpu::TextureView,
    default_material: GpuMaterial,
    _default_mat_buf: wgpu::Buffer,
    models: Vec<Option<GpuModel>>,
    envs: Vec<Option<GpuEnv>>,
    black_env: wgpu::BindGroup,
    targets: HashMap<Option<u32>, ViewTargets>,
    // Per frame (kept for their capacity).
    prepared: Vec<Prepared>,
    draws: Vec<Draw>,
    insts: Vec<Instance>,
    palette: Vec<[f32; 4]>,
    weights: Vec<[u32; 2]>,
    quads: Vec<QuadInst>,
    batches: Vec<Batch>,
    order: Vec<u32>,
    vis: Vec<(bool, bool)>,
    view_bytes: Vec<u8>,
    faded: Vec<(u32, bool)>,
    scratch_draws: Vec<Draw>,
    /// (render target, has alpha) of each prepared view, for the passes.
    pub(crate) view_keys: Vec<(Option<u32>, bool)>,
    /// Fraction of the drawable the main view renders at (0.4..=1).
    pub scale: f32,
}

fn tex_entry(binding: u32, dim: wgpu::TextureViewDimension, sample: wgpu::TextureSampleType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture { sample_type: sample, view_dimension: dim, multisampled: false },
        count: None,
    }
}

fn float_tex(binding: u32) -> wgpu::BindGroupLayoutEntry {
    tex_entry(binding, wgpu::TextureViewDimension::D2, wgpu::TextureSampleType::Float { filterable: true })
}

fn samp_entry(binding: u32, ty: wgpu::SamplerBindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(ty), count: None }
}

fn uniform_entry(binding: u32, vis: wgpu::ShaderStages, dynamic: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: vis,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: dynamic, min_binding_size: None },
        count: None,
    }
}

fn storage_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn snorm16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

fn unorm16(v: f32) -> u16 {
    (v.clamp(0.0, 1.0) * 65535.0).round() as u16
}

/// IEEE 754 binary16 from binary32 (round to nearest even; overflow to infinity).
pub(crate) fn f16_bits(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xff) as i32;
    let man = b & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = man | 0x80_0000;
        let shift = (14 - e) as u32;
        let half = m >> shift;
        let rem = m & ((1 << shift) - 1);
        let mid = 1 << (shift - 1);
        let r = if rem > mid || (rem == mid && half & 1 == 1) { half + 1 } else { half };
        return sign | r as u16;
    }
    let half = ((e as u32) << 10) | (man >> 13);
    let rem = man & 0x1fff;
    let r = if rem > 0x1000 || (rem == 0x1000 && half & 1 == 1) { half + 1 } else { half };
    sign | r as u16
}

fn pack_f16x2(a: f32, b: f32) -> u32 {
    f16_bits(a) as u32 | ((f16_bits(b) as u32) << 16)
}

/// The split-sum DFG table (Karis 2013) with Filament's height-correlated visibility:
/// x = n.v, y = perceptual roughness; red = scale, green = bias of f0.
pub(crate) fn dfg_table(n: usize, samples: u32) -> Vec<[f32; 2]> {
    let mut out = Vec::with_capacity(n * n);
    for j in 0..n {
        let perceptual = ((j as f32 + 0.5) / n as f32).max(0.089);
        let a = perceptual * perceptual;
        let a2 = a * a;
        for i in 0..n {
            let nov = ((i as f32 + 0.5) / n as f32).max(1e-4);
            let v = Vec3::new((1.0 - nov * nov).sqrt(), 0.0, nov);
            let (mut sa, mut sb) = (0.0f32, 0.0f32);
            for k in 0..samples {
                let u = (k as f32 + 0.5) / samples as f32;
                let w = k.reverse_bits() as f32 * 2.328_306_4e-10;
                let phi = std::f32::consts::TAU * u;
                let cos_t = ((1.0 - w) / (1.0 + (a2 - 1.0) * w)).sqrt();
                let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
                let h = Vec3::new(sin_t * phi.cos(), sin_t * phi.sin(), cos_t);
                let l = 2.0 * v.dot(h) * h - v;
                let (nol, noh, voh) = (l.z, h.z.max(0.0), v.dot(h).max(0.0));
                if nol > 0.0 {
                    let lv = nol * ((nov - a2 * nov) * nov + a2).sqrt();
                    let ll = nov * ((nol - a2 * nol) * nol + a2).sqrt();
                    let vis = 0.5 / (lv + ll);
                    let g = vis * 4.0 * nol * voh / noh.max(1e-6);
                    let fc = (1.0 - voh).powi(5);
                    sa += (1.0 - fc) * g;
                    sb += fc * g;
                }
            }
            out.push([sa / samples as f32, sb / samples as f32]);
        }
    }
    out
}

/// Nine SH coefficients of cosine-convolved irradiance divided by pi (so a white Lambert
/// surface shows the value), basis as `sh_irradiance` in pbr.wgsl.
pub(crate) fn sh9(w: u32, h: u32, rgb: &[f32]) -> [[f32; 4]; 9] {
    let mut c = [[0.0f64; 3]; 9];
    let dphi = std::f64::consts::TAU / w as f64;
    let dtheta = std::f64::consts::PI / h as f64;
    for y in 0..h {
        let theta = (y as f64 + 0.5) * dtheta;
        let d_omega = dphi * dtheta * theta.sin();
        for x in 0..w {
            let phi = ((x as f64 + 0.5) / w as f64 - 0.5) * std::f64::consts::TAU;
            let d = equirect_dir(phi, theta);
            let (dx, dy, dz) = (d.x as f64, d.y as f64, d.z as f64);
            let basis = [
                0.282095,
                0.488603 * dy,
                0.488603 * dz,
                0.488603 * dx,
                1.092548 * dx * dy,
                1.092548 * dy * dz,
                0.315392 * (3.0 * dz * dz - 1.0),
                1.092548 * dx * dz,
                0.546274 * (dx * dx - dy * dy),
            ];
            let i = ((y * w + x) * 3) as usize;
            for k in 0..9 {
                for ch in 0..3 {
                    c[k][ch] += rgb[i + ch] as f64 * basis[k] * d_omega;
                }
            }
        }
    }
    // Irradiance convolution (Ramamoorthi & Hanrahan 2001): A0 = pi, A1 = 2pi/3, A2 = pi/4;
    // divided by pi.
    let band = [1.0, 2.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0, 0.25, 0.25, 0.25, 0.25, 0.25];
    let mut out = [[0.0f32; 4]; 9];
    for k in 0..9 {
        for ch in 0..3 {
            out[k][ch] = (c[k][ch] * band[k]) as f32;
        }
    }
    out
}

/// Direction of an equirectangular texel (phi from the image centre, theta from +Y), the
/// inverse of `equirect_uv` in pbr_env.wgsl.
fn equirect_dir(phi: f64, theta: f64) -> Vec3 {
    let (st, ct) = theta.sin_cos();
    Vec3::new((st * phi.sin()) as f32, ct as f32, (-st * phi.cos()) as f32)
}

impl PbrRenderer {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue, cfg: PbrConfig, caps: TextureCaps, hdr_compact: bool, surface: wgpu::TextureFormat, sprite_tex_layout: &wgpu::BindGroupLayout) -> PbrRenderer {
        assert!(cfg.msaa == 1 || cfg.msaa == 4, "msaa must be 1 or 4");
        assert!(cfg.shadow_size.is_power_of_two() && cfg.shadow_size <= device.limits().max_texture_dimension_2d);
        let hdr = if hdr_compact { wgpu::TextureFormat::Rg11b10Ufloat } else { wgpu::TextureFormat::Rgba16Float };
        let module = |label, src: &str| device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) });
        let shader = module("pbr", SHADER);
        let post = module("pbr post", POST_SHADER);
        let env_shader = module("pbr env", ENV_SHADER);
        use wgpu::ShaderStages as S;
        let view_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr view"),
            entries: &[
                uniform_entry(0, S::VERTEX_FRAGMENT, true),
                tex_entry(1, wgpu::TextureViewDimension::D2, wgpu::TextureSampleType::Depth),
                samp_entry(2, wgpu::SamplerBindingType::Comparison),
                float_tex(3),
                samp_entry(4, wgpu::SamplerBindingType::Filtering),
                storage_entry(5),
                storage_entry(6),
            ],
        });
        let shadow_view_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr shadow view"),
            entries: &[uniform_entry(0, S::VERTEX_FRAGMENT, true), storage_entry(5), storage_entry(6)],
        });
        let mat_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr material"),
            entries: &[uniform_entry(0, S::FRAGMENT, false), float_tex(1), float_tex(2), float_tex(3), float_tex(4), float_tex(5), samp_entry(6, wgpu::SamplerBindingType::Filtering)],
        });
        let model_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("pbr model"), entries: &[storage_entry(0)] });
        let env_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr env"),
            entries: &[tex_entry(0, wgpu::TextureViewDimension::Cube, wgpu::TextureSampleType::Float { filterable: true }), samp_entry(1, wgpu::SamplerBindingType::Filtering)],
        });
        let bloom_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr bloom"),
            entries: &[float_tex(0), samp_entry(1, wgpu::SamplerBindingType::Filtering), uniform_entry(2, S::FRAGMENT, false)],
        });
        let finish_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr finish"),
            entries: &[
                float_tex(0),
                float_tex(1),
                samp_entry(2, wgpu::SamplerBindingType::Filtering),
                tex_entry(3, wgpu::TextureViewDimension::D3, wgpu::TextureSampleType::Float { filterable: true }),
                uniform_entry(4, S::FRAGMENT, false),
            ],
        });
        let env_src_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr env source"),
            entries: &[float_tex(0), samp_entry(1, wgpu::SamplerBindingType::Filtering), uniform_entry(2, S::FRAGMENT, false)],
        });
        let pl = |label, layouts: &[&wgpu::BindGroupLayout]| {
            let l: Vec<Option<&wgpu::BindGroupLayout>> = layouts.iter().map(|l| Some(*l)).collect();
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: &l, immediate_size: 0 })
        };
        let mesh_pl = pl("pbr mesh", &[&view_layout, &mat_layout, &model_layout, &env_layout]);
        let shadow_pl = pl("pbr shadow", &[&shadow_view_layout, &mat_layout, &model_layout]);
        let quad_pl = pl("pbr quad", &[&view_layout, sprite_tex_layout]);
        let bloom_pl = pl("pbr bloom", &[&bloom_layout]);
        let finish_pl = pl("pbr finish", &[&finish_layout]);
        let env_pl = pl("pbr env", &[&env_src_layout]);

        let full = |layout: &wgpu::PipelineLayout, module: &wgpu::ShaderModule, fs: &str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>, label: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState { module, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let up_blend = wgpu::BlendState {
            color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Constant, dst_factor: wgpu::BlendFactor::OneMinusConstant, operation: wgpu::BlendOperation::Add },
            alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add },
        };
        let bloom_pipes = [
            full(&bloom_pl, &post, "fs_down_first", hdr, None, "bloom down first"),
            full(&bloom_pl, &post, "fs_down", hdr, None, "bloom down"),
            full(&bloom_pl, &post, "fs_up", hdr, Some(up_blend), "bloom up"),
        ];
        let finish_opaque = full(&finish_pl, &post, "fs_finish", surface, None, "pbr finish");
        let finish_blend = full(&finish_pl, &post, "fs_finish", surface, Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), "pbr finish over");
        let env_pipe = full(&env_pl, &env_shader, "fs_prefilter", ALPHA_HDR, None, "pbr env prefilter");

        let tex2d = |w: u32, h: u32, format, levels, usage, label| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: levels,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let shadow_tex = tex2d(cfg.shadow_size, cfg.shadow_size, DEPTH, 1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING, "pbr shadow map");
        let shadow_view = shadow_tex.create_view(&Default::default());
        let shadow_samp = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pbr shadow"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let linear = |mip: bool| wgpu::SamplerDescriptor {
            label: Some("pbr linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: if mip { wgpu::MipmapFilterMode::Linear } else { wgpu::MipmapFilterMode::Nearest },
            ..Default::default()
        };
        let clamp_samp = device.create_sampler(&linear(false));
        let env_samp = device.create_sampler(&linear(true));

        // DFG table and the Tony McMapface LUT.
        let n = 64;
        let table = dfg_table(n, 128);
        let mut px = Vec::with_capacity(n * n * 2);
        for v in &table {
            px.push(f16_bits(v[0]));
            px.push(f16_bits(v[1]));
        }
        let dfg_tex = tex2d(n as u32, n as u32, wgpu::TextureFormat::Rg16Float, 1, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, "pbr dfg");
        queue.write_texture(dfg_tex.as_image_copy(), bytemuck::cast_slice(&px), wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(n as u32 * 4), rows_per_image: None }, dfg_tex.size());
        let dfg = dfg_tex.create_view(&Default::default());
        let lut = crate::ktx2::decode(TONY_MC_MAPFACE).expect("Tony McMapface LUT");
        let tony_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("tony mc mapface"),
            size: wgpu::Extent3d { width: lut.width, height: lut.height, depth_or_array_layers: lut.depth },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgb9e5Ufloat,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            tony_tex.as_image_copy(),
            &lut.levels[0],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(lut.width * 4), rows_per_image: Some(lut.height) },
            tony_tex.size(),
        );
        let tony = tony_tex.create_view(&Default::default());

        let solid = |rgba: [u8; 4], label| {
            let t = tex2d(1, 1, wgpu::TextureFormat::Rgba8Unorm, 1, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, label);
            queue.write_texture(t.as_image_copy(), &rgba, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None }, t.size());
            t.create_view(&Default::default())
        };
        let white = solid([255; 4], "pbr white");
        let flat_normal = solid([128, 128, 255, 255], "pbr flat normal");
        let black_cube = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pbr black env"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 6 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let black_view = black_cube.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::Cube), ..Default::default() });
        let black_env = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pbr black env"),
            layout: &env_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&black_view) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&env_samp) }],
        });

        let buf = |size: u64, usage: wgpu::BufferUsages, label| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage: usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let view_cap = 4;
        let view_buf = buf(VIEW_STRIDE * view_cap, wgpu::BufferUsages::UNIFORM, "pbr views");
        let palette_cap = 4096;
        let palette_buf = buf(palette_cap * 16, wgpu::BufferUsages::STORAGE, "pbr palette");
        let weights_cap = 256;
        let weights_buf = buf(weights_cap * 8, wgpu::BufferUsages::STORAGE, "pbr weights");
        let inst_cap = 1024;
        let inst_buf = buf(inst_cap * std::mem::size_of::<Instance>() as u64, wgpu::BufferUsages::VERTEX, "pbr instances");
        let quad_cap = 1024;
        let quad_buf = buf(quad_cap * std::mem::size_of::<QuadInst>() as u64, wgpu::BufferUsages::VERTEX, "pbr quads");

        let default_mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pbr default material"),
            contents: bytemuck::bytes_of(&MaterialU { base: [1.0; 4], emissive: [0.0; 4], pbr: [0.0, 0.5, 1.0, 1.0], alpha: [0.5, 0.0, 0.0, 0.0], sets: [0.0; 4], sets2: [0.0; 4] }),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let mut samplers = HashMap::new();
        let s = Self::sampler_for(device, &mut samplers, Wrap::Repeat, Wrap::Repeat, false).clone();
        let default_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pbr default material"),
            layout: &mat_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: default_mat_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&white) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&white) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&flat_normal) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&white) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&white) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&s) },
            ],
        });
        let view_bind = Self::make_view_bind(device, &view_layout, &view_buf, &shadow_view, &shadow_samp, &dfg, &clamp_samp, &palette_buf, &weights_buf);
        let shadow_view_bind = Self::make_shadow_view_bind(device, &shadow_view_layout, &view_buf, &palette_buf, &weights_buf);
        PbrRenderer {
            cfg,
            caps,
            hdr,
            shader,
            view_layout,
            shadow_view_layout,
            mat_layout,
            model_layout,
            env_layout,
            bloom_layout,
            finish_layout,
            env_src_layout,
            mesh_pl,
            shadow_pl,
            quad_pl,
            pipes: HashMap::new(),
            bloom_pipes,
            finish_opaque,
            finish_blend,
            env_pipe,
            view_buf,
            view_cap,
            palette_buf,
            palette_cap,
            weights_buf,
            weights_cap,
            view_bind,
            shadow_view_bind,
            shadow_view,
            shadow_samp,
            clamp_samp,
            env_samp,
            dfg,
            tony,
            inst_buf,
            inst_cap,
            quad_buf,
            quad_cap,
            samplers,
            white,
            flat_normal,
            default_material: GpuMaterial { bind: default_bind, alpha: AlphaMode::Opaque, double_sided: false },
            _default_mat_buf: default_mat_buf,
            models: Vec::new(),
            envs: Vec::new(),
            black_env,
            targets: HashMap::new(),
            prepared: Vec::new(),
            draws: Vec::new(),
            insts: Vec::new(),
            palette: Vec::new(),
            weights: Vec::new(),
            quads: Vec::new(),
            batches: Vec::new(),
            order: Vec::new(),
            vis: Vec::new(),
            view_bytes: Vec::new(),
            faded: Vec::new(),
            scratch_draws: Vec::new(),
            view_keys: Vec::new(),
            scale: 1.0,
        }
    }

    pub(crate) fn config(&self) -> PbrConfig {
        self.cfg
    }

    #[allow(clippy::too_many_arguments)]
    fn make_view_bind(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        view_buf: &wgpu::Buffer,
        shadow: &wgpu::TextureView,
        shadow_samp: &wgpu::Sampler,
        dfg: &wgpu::TextureView,
        clamp: &wgpu::Sampler,
        palette: &wgpu::Buffer,
        weights: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pbr view"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: view_buf, offset: 0, size: wgpu::BufferSize::new(std::mem::size_of::<ViewU>() as u64) }),
                },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(shadow) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(shadow_samp) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(dfg) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(clamp) },
                wgpu::BindGroupEntry { binding: 5, resource: palette.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: weights.as_entire_binding() },
            ],
        })
    }

    fn make_shadow_view_bind(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, view_buf: &wgpu::Buffer, palette: &wgpu::Buffer, weights: &wgpu::Buffer) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pbr shadow view"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: view_buf, offset: 0, size: wgpu::BufferSize::new(std::mem::size_of::<ViewU>() as u64) }),
                },
                wgpu::BindGroupEntry { binding: 5, resource: palette.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: weights.as_entire_binding() },
            ],
        })
    }

    fn sampler_for<'a>(device: &wgpu::Device, cache: &'a mut HashMap<(Wrap, Wrap, bool), wgpu::Sampler>, u: Wrap, v: Wrap, nearest: bool) -> &'a wgpu::Sampler {
        cache.entry((u, v, nearest)).or_insert_with(|| {
            let mode = |w| match w {
                Wrap::Repeat => wgpu::AddressMode::Repeat,
                Wrap::Mirror => wgpu::AddressMode::MirrorRepeat,
                Wrap::Clamp => wgpu::AddressMode::ClampToEdge,
            };
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("pbr material"),
                address_mode_u: mode(u),
                address_mode_v: mode(v),
                mag_filter: if nearest { wgpu::FilterMode::Nearest } else { wgpu::FilterMode::Linear },
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                // Anisotropy needs every filter linear.
                anisotropy_clamp: if nearest { 1 } else { 4 },
                ..Default::default()
            })
        })
    }

    // ------------------------------------------------------------------ models

    fn upload_texture(&self, device: &wgpu::Device, queue: &wgpu::Queue, img: &TextureData, srgb: bool, also_other: bool, warnings: &mut Vec<String>) -> (wgpu::Texture, wgpu::TextureFormat) {
        let owned;
        let mut img = img;
        let block_ok = !img.format.is_compressed() || (img.width.is_multiple_of(4) && img.height.is_multiple_of(4));
        if !self.caps.supports(img.format) || !block_ok || img.depth != 1 {
            match img.to_rgba8() {
                Some(t) => {
                    owned = t;
                    img = &owned;
                }
                None => {
                    warnings.push(format!("texture {}: {:?} not supported on this GPU", img.name, img.format));
                    owned = TextureData::solid([255, 0, 255, 255], srgb);
                    img = &owned;
                }
            }
        }
        use wgpu::TextureFormat as F;
        let (lin, srgb_f) = match img.format {
            TexelFormat::Rgba8 => (F::Rgba8Unorm, Some(F::Rgba8UnormSrgb)),
            TexelFormat::Astc4x4 => (
                F::Astc { block: wgpu::AstcBlock::B4x4, channel: wgpu::AstcChannel::Unorm },
                Some(F::Astc { block: wgpu::AstcBlock::B4x4, channel: wgpu::AstcChannel::UnormSrgb }),
            ),
            TexelFormat::Bc7 => (F::Bc7RgbaUnorm, Some(F::Bc7RgbaUnormSrgb)),
            TexelFormat::Rgb9e5 => (F::Rgb9e5Ufloat, None),
            TexelFormat::Rgba16f => (F::Rgba16Float, None),
        };
        let (format, other) = match srgb_f {
            Some(s) if srgb => (s, Some(lin)),
            Some(s) => (lin, Some(s)),
            None => (lin, None),
        };
        let view_formats: Vec<F> = if also_other { other.into_iter().collect() } else { Vec::new() };
        let levels = img.levels.len().max(1) as u32;
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(&img.name),
            size: wgpu::Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 },
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &view_formats,
        });
        for (mip, data) in img.levels.iter().enumerate() {
            let (w, h) = ((img.width >> mip).max(1), (img.height >> mip).max(1));
            let (row, rows, ew, eh) = if img.format.is_compressed() {
                (w.div_ceil(4) * 16, h.div_ceil(4), w.div_ceil(4) * 4, h.div_ceil(4) * 4)
            } else {
                let bpp = if img.format == TexelFormat::Rgba16f { 8 } else { 4 };
                (w * bpp, h, w, h)
            };
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: mip as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                data,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(rows) },
                wgpu::Extent3d { width: ew, height: eh, depth_or_array_layers: 1 },
            );
        }
        (tex, other.unwrap_or(format))
    }

    pub(crate) fn upload_model(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, data: &ModelData) -> Model {
        let info = Arc::new(data.info());
        let mut warnings = Vec::new();
        // Textures, viewed as sRGB for colour roles and linear for the rest.
        let mut srgb_use = vec![false; data.images.len()];
        let mut lin_use = vec![false; data.images.len()];
        for m in &data.materials {
            for t in [m.base_color_tex, m.emissive_tex].into_iter().flatten() {
                if let Some(u) = srgb_use.get_mut(t.image) {
                    *u = true;
                }
            }
            for t in [m.metallic_roughness_tex, m.normal_tex, m.occlusion_tex].into_iter().flatten() {
                if let Some(u) = lin_use.get_mut(t.image) {
                    *u = true;
                }
            }
        }
        let mut views: Vec<Option<(wgpu::TextureView, wgpu::TextureView)>> = Vec::with_capacity(data.images.len());
        let mut tex_bytes = 0u64;
        for (i, img) in data.images.iter().enumerate() {
            if !srgb_use[i] && !lin_use[i] {
                views.push(None);
                continue;
            }
            let (tex, other) = self.upload_texture(device, queue, img, srgb_use[i], srgb_use[i] && lin_use[i], &mut warnings);
            tex_bytes += img.bytes() as u64;
            let primary = tex.create_view(&Default::default());
            let second = if srgb_use[i] && lin_use[i] { tex.create_view(&wgpu::TextureViewDescriptor { format: Some(other), ..Default::default() }) } else { primary.clone() };
            // (sRGB view, linear view)
            views.push(Some(if srgb_use[i] { (primary, second) } else { (primary.clone(), primary) }));
        }
        // Materials: one uniform buffer, one bind group each.
        let mut mat_bytes = vec![0u8; (data.materials.len().max(1) as u64 * MATERIAL_STRIDE) as usize];
        for (i, m) in data.materials.iter().enumerate() {
            let cutoff = if let AlphaMode::Mask(c) = m.alpha { c } else { 0.5 };
            let u = MaterialU {
                base: m.base_color,
                emissive: [m.emissive[0], m.emissive[1], m.emissive[2], 0.0],
                pbr: [m.metallic, m.roughness, m.normal_scale, m.occlusion_strength],
                alpha: [
                    cutoff,
                    m.unlit as u32 as f32,
                    m.double_sided as u32 as f32,
                    match m.alpha {
                        AlphaMode::Opaque => 0.0,
                        AlphaMode::Mask(_) => 1.0,
                        AlphaMode::Blend => 2.0,
                        AlphaMode::Additive => 3.0,
                    },
                ],
                sets: [m.base_color_tex, m.metallic_roughness_tex, m.normal_tex, m.occlusion_tex].map(|t| t.map_or(0.0, |t| t.uv_set.min(1) as f32)),
                sets2: [m.emissive_tex.map_or(0.0, |t| t.uv_set.min(1) as f32), 0.0, 0.0, 0.0],
            };
            let at = i * MATERIAL_STRIDE as usize;
            mat_bytes[at..at + std::mem::size_of::<MaterialU>()].copy_from_slice(bytemuck::bytes_of(&u));
        }
        let mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("pbr materials"), contents: &mat_bytes, usage: wgpu::BufferUsages::UNIFORM });
        let mut materials = Vec::with_capacity(data.materials.len());
        for (i, m) in data.materials.iter().enumerate() {
            let pick = |t: Option<crate::model::TexRef>, srgb: bool, fallback: &wgpu::TextureView| -> wgpu::TextureView {
                t.and_then(|t| views.get(t.image).and_then(|v| v.as_ref())).map(|(s, l)| if srgb { s.clone() } else { l.clone() }).unwrap_or_else(|| fallback.clone())
            };
            let base = pick(m.base_color_tex, true, &self.white);
            let mr = pick(m.metallic_roughness_tex, false, &self.white);
            let normal = pick(m.normal_tex, false, &self.flat_normal);
            let occ = pick(m.occlusion_tex, false, &self.white);
            let emis = pick(m.emissive_tex, true, &self.white);
            let r = m.base_color_tex.or(m.normal_tex).or(m.metallic_roughness_tex);
            let (wu, wv, nearest) = r.map_or((Wrap::Repeat, Wrap::Repeat, false), |t| (t.wrap[0], t.wrap[1], t.nearest));
            let samp = Self::sampler_for(device, &mut self.samplers, wu, wv, nearest).clone();
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(&m.name),
                layout: &self.mat_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &mat_buf, offset: i as u64 * MATERIAL_STRIDE, size: wgpu::BufferSize::new(std::mem::size_of::<MaterialU>() as u64) }),
                    },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&base) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&mr) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&normal) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&occ) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&emis) },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&samp) },
                ],
            });
            materials.push(GpuMaterial { bind, alpha: m.alpha, double_sided: m.double_sided });
        }

        // Geometry: one vertex and one index buffer; skin and morph data in one storage buffer.
        let prims: Vec<(usize, &crate::model::Primitive)> = data.meshes.iter().enumerate().flat_map(|(mi, m)| m.primitives.iter().map(move |p| (mi, p))).collect();
        let small = prims.iter().all(|(_, p)| p.vertices.len() <= 65536);
        let mut verts: Vec<GpuVertex> = Vec::new();
        let mut idx16: Vec<u16> = Vec::new();
        let mut idx32: Vec<u32> = Vec::new();
        let mut words: Vec<u32> = Vec::new();
        let mut gprims = Vec::with_capacity(prims.len());
        for (mi, p) in &prims {
            let base_vertex = verts.len() as u32;
            let first_index = if small { idx16.len() } else { idx32.len() } as u32;
            for v in &p.vertices {
                verts.push(GpuVertex {
                    pos: v.pos,
                    normal: [snorm16(v.normal[0]), snorm16(v.normal[1]), snorm16(v.normal[2]), 0],
                    tangent: [snorm16(v.tangent[0]), snorm16(v.tangent[1]), snorm16(v.tangent[2]), if v.tangent[3] < 0.0 { -32767 } else { 32767 }],
                    uv: v.uv,
                    uv1: v.uv1,
                    color: v.color.map(unorm16),
                });
            }
            if small {
                idx16.extend(p.indices.iter().map(|&i| i as u16));
            } else {
                idx32.extend_from_slice(&p.indices);
            }
            let skinned = !p.skin.is_empty() && p.skin.len() == p.vertices.len();
            // Two nodes may draw one mesh with different skins, whose joints sit in different
            // places in the palette.
            let mut skins: Vec<(u32, u32)> = Vec::new();
            let mut used: Vec<usize> = data.nodes.iter().filter(|n| skinned && n.mesh == Some(*mi)).filter_map(|n| n.skin).collect();
            used.sort_unstable();
            used.dedup();
            for skin in used {
                skins.push((skin as u32, words.len() as u32));
                let remap = info.skin_palette.get(skin).map(|s| &s.1);
                for s in &p.skin {
                    let j = s.joints.map(|j| remap.and_then(|r| r.get(j as usize).copied()).unwrap_or(j));
                    words.push(j[0] as u32 | ((j[1] as u32) << 16));
                    words.push(j[2] as u32 | ((j[3] as u32) << 16));
                    words.push(unorm16(s.weights[0]) as u32 | ((unorm16(s.weights[1]) as u32) << 16));
                    words.push(unorm16(s.weights[2]) as u32 | ((unorm16(s.weights[3]) as u32) << 16));
                }
            }
            let morph_offset = words.len() as u32;
            for t in &p.targets {
                for vi in 0..p.vertices.len() {
                    let dp = t.positions.get(vi).copied().unwrap_or([0.0; 3]);
                    let dn = t.normals.get(vi).copied().unwrap_or([0.0; 3]);
                    words.push(pack_f16x2(dp[0], dp[1]));
                    words.push(pack_f16x2(dp[2], dn[0]));
                    words.push(pack_f16x2(dn[1], dn[2]));
                }
            }
            gprims.push(GpuPrim {
                first_index,
                index_count: p.indices.len() as u32,
                base_vertex,
                vertex_count: p.vertices.len() as u32,
                skins,
                morph_offset,
                skinned,
                morphs: !p.targets.is_empty(),
            });
        }
        if words.is_empty() {
            words.push(0);
        }
        let pad = |mut b: Vec<u8>| {
            while !b.len().is_multiple_of(4) || b.is_empty() {
                b.push(0);
            }
            b
        };
        let vbytes = pad(bytemuck::cast_slice(&verts).to_vec());
        let ibytes = pad(if small { bytemuck::cast_slice(&idx16).to_vec() } else { bytemuck::cast_slice(&idx32).to_vec() });
        let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("pbr vertices"), contents: &vbytes, usage: wgpu::BufferUsages::VERTEX });
        let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("pbr indices"), contents: &ibytes, usage: wgpu::BufferUsages::INDEX });
        let dbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("pbr skin and morphs"), contents: bytemuck::cast_slice(&words), usage: wgpu::BufferUsages::STORAGE });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pbr model"),
            layout: &self.model_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: dbuf.as_entire_binding() }],
        });
        for w in warnings {
            eprintln!("[pbr] {w}");
        }
        // Never repeated, by another renderer (`configure_pbr`) either.
        static GENERATION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let gm = GpuModel {
            generation,
            vbuf,
            ibuf,
            index: if small { wgpu::IndexFormat::Uint16 } else { wgpu::IndexFormat::Uint32 },
            prims: gprims,
            bind,
            materials,
            bytes: tex_bytes + (vbytes.len() + ibytes.len() + words.len() * 4) as u64,
        };
        let slot = match self.models.iter().position(|m| m.is_none()) {
            Some(i) => {
                self.models[i] = Some(gm);
                i
            }
            None => {
                self.models.push(Some(gm));
                self.models.len() - 1
            }
        };
        Model { id: ModelId { slot: slot as u32, generation }, info }
    }

    pub(crate) fn destroy_model(&mut self, id: ModelId) {
        if let Some(slot) = self.models.get_mut(id.slot as usize) {
            if slot.as_ref().is_some_and(|m| m.generation == id.generation) {
                *slot = None;
            }
        }
    }

    pub(crate) fn model_bytes(&self, id: ModelId) -> u64 {
        self.model(id).map_or(0, |m| m.bytes)
    }

    fn model(&self, id: ModelId) -> Option<&GpuModel> {
        self.models.get(id.slot as usize).and_then(|m| m.as_ref()).filter(|m| m.generation == id.generation)
    }

    // ------------------------------------------------------------------ environments

    pub(crate) fn create_environment(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, src: &EnvSource, size: u32) -> EnvId {
        let (w, h, rgb): (u32, u32, std::borrow::Cow<[f32]>) = match src {
            EnvSource::Equirect { width, height, rgb } => {
                assert_eq!(rgb.len(), (width * height * 3) as usize, "equirect size");
                (*width, *height, std::borrow::Cow::Borrowed(*rgb))
            }
            EnvSource::Sky(f) => {
                let (w, h) = (256u32, 128u32);
                let mut v = Vec::with_capacity((w * h * 3) as usize);
                for y in 0..h {
                    let theta = (y as f64 + 0.5) / h as f64 * std::f64::consts::PI;
                    for x in 0..w {
                        let phi = ((x as f64 + 0.5) / w as f64 - 0.5) * std::f64::consts::TAU;
                        let c = f(equirect_dir(phi, theta));
                        v.extend_from_slice(&[c.x.max(0.0), c.y.max(0.0), c.z.max(0.0)]);
                    }
                }
                (w, h, std::borrow::Cow::Owned(v))
            }
        };
        // The sun in an unclipped HDR photograph is past what a half float holds, and one
        // infinite texel would spread over the whole environment.
        let rgb: Vec<f32> = rgb.iter().map(|v| if v.is_nan() { 0.0 } else { v.clamp(0.0, 65504.0) }).collect();
        let sh = sh9(w, h, &rgb);
        // Source with box-filtered mips, as 16-bit float.
        let src_levels = 32 - w.max(h).leading_zeros();
        let src_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pbr env source"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: src_levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: ALPHA_HDR,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let mut level = rgb;
        let (mut lw, mut lh) = (w, h);
        for mip in 0..src_levels {
            let px: Vec<u16> = level.chunks_exact(3).flat_map(|c| [f16_bits(c[0]), f16_bits(c[1]), f16_bits(c[2]), f16_bits(1.0)]).collect();
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &src_tex, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                bytemuck::cast_slice(&px),
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(lw * 8), rows_per_image: Some(lh) },
                wgpu::Extent3d { width: lw, height: lh, depth_or_array_layers: 1 },
            );
            if mip + 1 < src_levels {
                let (nw, nh) = ((lw / 2).max(1), (lh / 2).max(1));
                let mut next = vec![0.0f32; (nw * nh * 3) as usize];
                for y in 0..nh {
                    for x in 0..nw {
                        for c in 0..3 {
                            let at = |xx: u32, yy: u32| level[((yy.min(lh - 1) * lw + xx.min(lw - 1)) * 3 + c) as usize];
                            next[((y * nw + x) * 3 + c) as usize] = 0.25 * (at(2 * x, 2 * y) + at(2 * x + 1, 2 * y) + at(2 * x, 2 * y + 1) + at(2 * x + 1, 2 * y + 1));
                        }
                    }
                }
                level = next;
                (lw, lh) = (nw, nh);
            }
        }
        let src_view = src_tex.create_view(&Default::default());
        let size = size.clamp(16, 512).next_power_of_two();
        let mips = (size.ilog2()).saturating_sub(1).max(1);
        let cube = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pbr env specular"),
            size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 6 },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: ALPHA_HDR,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let n = (mips * 6) as usize;
        let align = device.limits().min_uniform_buffer_offset_alignment.max(16) as u64;
        let mut ubytes = vec![0u8; n * align as usize];
        let texel = 4.0 * std::f32::consts::PI / (w * h) as f32;
        for mip in 0..mips {
            for face in 0..6 {
                let k = (mip * 6 + face) as usize;
                let rough = if mips > 1 { mip as f32 / (mips - 1) as f32 } else { 0.0 };
                let u = EnvU { a: [face as f32, rough, if mip == 0 { 1.0 } else { 256.0 }, texel] };
                ubytes[k * align as usize..k * align as usize + 16].copy_from_slice(bytemuck::bytes_of(&u));
            }
        }
        let ubuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("pbr env params"), contents: &ubytes, usage: wgpu::BufferUsages::UNIFORM });
        let mut enc = device.create_command_encoder(&Default::default());
        for mip in 0..mips {
            for face in 0..6u32 {
                let k = (mip * 6 + face) as u64;
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &self.env_src_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&src_view) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.env_samp) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &ubuf, offset: k * align, size: wgpu::BufferSize::new(16) }) },
                    ],
                });
                let target = cube.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_mip_level: mip,
                    mip_level_count: Some(1),
                    base_array_layer: face,
                    array_layer_count: Some(1),
                    ..Default::default()
                });
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pbr env prefilter"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.env_pipe);
                pass.set_bind_group(0, &bind, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        queue.submit([enc.finish()]);
        let cube_view = cube.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::Cube), ..Default::default() });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pbr env"),
            layout: &self.env_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&cube_view) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.env_samp) }],
        });
        let env = GpuEnv { bind, sh, max_mip: (mips - 1) as f32 };
        // A new slot each time: `PbrScene::environment` lasts from frame to frame, and one
        // still naming a destroyed environment must not pick up its successor.
        self.envs.push(Some(env));
        EnvId(self.envs.len() as u32 - 1)
    }

    pub(crate) fn destroy_environment(&mut self, id: EnvId) {
        if let Some(e) = self.envs.get_mut(id.0 as usize) {
            *e = None;
        }
    }

    // ------------------------------------------------------------------ pipelines

    fn pipeline(&mut self, device: &wgpu::Device, key: PipeKey) {
        if self.pipes.contains_key(&key) {
            return;
        }
        let format = if key.alpha { ALPHA_HDR } else { self.hdr };
        let msaa = self.cfg.msaa;
        let vattrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Snorm16x4, 2 => Snorm16x4, 3 => Float32x2, 13 => Float32x2, 4 => Unorm16x4];
        let iattrs = wgpu::vertex_attr_array![5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Float32x4, 10 => Float32x4, 11 => Uint32x4, 12 => Uint32x4];
        let mesh_buffers = [
            Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<GpuVertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &vattrs }),
            Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<Instance>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &iattrs }),
        ];
        let qattrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32, 2 => Float32x3, 3 => Float32, 4 => Float32x3, 5 => Float32, 6 => Unorm16x4, 7 => Float32x4];
        let quad_buffers = [Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<QuadInst>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &qattrs })];
        // Reversed depth: nearer is greater.
        let depth = |write: bool, bias: wgpu::DepthBiasState, compare: wgpu::CompareFunction| wgpu::DepthStencilState {
            format: DEPTH,
            depth_write_enabled: Some(write),
            depth_compare: Some(compare),
            stencil: Default::default(),
            bias,
        };
        let front_face = if key.mirrored { wgpu::FrontFace::Cw } else { wgpu::FrontFace::Ccw };
        let cull = if key.double_sided { None } else { Some(wgpu::Face::Back) };
        let shader = &self.shader;
        let pipe = match key.kind {
            Kind::Opaque | Kind::Mask | Kind::Blend | Kind::Depth => {
                let (fs, blend, write, a2c) = match key.kind {
                    Kind::Opaque => ("fs_opaque", None, true, false),
                    Kind::Mask if msaa > 1 => ("fs_mask", None, true, true),
                    Kind::Mask => ("fs_cutout", None, true, false),
                    Kind::Depth => ("fs_depth", None, true, false),
                    _ => ("fs_blend", Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), false, false),
                };
                let mask = if key.kind == Kind::Depth { wgpu::ColorWrites::empty() } else { wgpu::ColorWrites::ALL };
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("pbr mesh"),
                    layout: Some(&self.mesh_pl),
                    vertex: wgpu::VertexState { module: shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &mesh_buffers },
                    primitive: wgpu::PrimitiveState { cull_mode: cull, front_face, ..Default::default() },
                    depth_stencil: Some(depth(write, Default::default(), wgpu::CompareFunction::GreaterEqual)),
                    multisample: wgpu::MultisampleState { count: msaa, mask: !0, alpha_to_coverage_enabled: a2c },
                    fragment: Some(wgpu::FragmentState {
                        module: shader,
                        entry_point: Some(fs),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: mask })],
                    }),
                    multiview_mask: None,
                    cache: None,
                })
            }
            Kind::ShadowOpaque | Kind::ShadowMask => device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("pbr shadow"),
                layout: Some(&self.shadow_pl),
                vertex: wgpu::VertexState { module: shader, entry_point: Some("vs_shadow"), compilation_options: Default::default(), buffers: &mesh_buffers },
                // Both faces: Ryzom and kit meshes are often open shells.
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(depth(true, wgpu::DepthBiasState { constant: 1, slope_scale: 1.5, clamp: 0.0 }, wgpu::CompareFunction::LessEqual)),
                multisample: Default::default(),
                fragment: (key.kind == Kind::ShadowMask).then_some(wgpu::FragmentState { module: shader, entry_point: Some("fs_shadow_mask"), compilation_options: Default::default(), targets: &[] }),
                multiview_mask: None,
                cache: None,
            }),
            Kind::Quad => device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("pbr quads"),
                layout: Some(&self.quad_pl),
                vertex: wgpu::VertexState { module: shader, entry_point: Some("vs_quad"), compilation_options: Default::default(), buffers: &quad_buffers },
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: Some(depth(false, Default::default(), wgpu::CompareFunction::GreaterEqual)),
                multisample: wgpu::MultisampleState { count: msaa, ..Default::default() },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs_quad"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            }),
        };
        self.pipes.insert(key, pipe);
    }

    // ------------------------------------------------------------------ targets

    fn ensure_targets(&mut self, device: &wgpu::Device, key: Option<u32>, w: u32, h: u32, alpha: bool, target: Option<Arc<wgpu::Texture>>) {
        if let Some(t) = self.targets.get(&key) {
            let same_target = match (&t.target, &target) {
                (Some((a, _)), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if t.w == w && t.h == h && t.alpha == alpha && same_target {
                return;
            }
        }
        let format = if alpha { ALPHA_HDR } else { self.hdr };
        let msaa = self.cfg.msaa;
        let mk = |format, samples, levels, usage, label, tw: u32, th: u32| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 },
                mip_level_count: levels,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        use wgpu::TextureUsages as U;
        let depth = mk(DEPTH, msaa, 1, U::RENDER_ATTACHMENT | U::TRANSIENT_ATTACHMENT, "pbr depth", w, h).create_view(&Default::default());
        let msaa_view = (msaa > 1).then(|| mk(format, msaa, 1, U::RENDER_ATTACHMENT | U::TRANSIENT_ATTACHMENT, "pbr msaa colour", w, h).create_view(&Default::default()));
        let hdr = mk(format, 1, 1, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING, "pbr hdr", w, h).create_view(&Default::default());
        // Bloom chain: at most `bloom_size` high and at most half the view.
        let bh = self.cfg.bloom_size.min(h / 2).max(8);
        let bw = ((w as f32 * bh as f32 / h as f32).round() as u32).max(1);
        let mips = bh.ilog2().max(2) - 1;
        let bloom_tex = mk(self.hdr, 1, mips, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING, "pbr bloom", bw, bh);
        let bloom: Vec<wgpu::TextureView> = (0..mips).map(|m| bloom_tex.create_view(&wgpu::TextureViewDescriptor { base_mip_level: m, mip_level_count: Some(1), ..Default::default() })).collect();
        let bloom_buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("pbr bloom"), size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let finish_buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("pbr finish"), size: std::mem::size_of::<FinishU>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let bloom_bind = |input: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pbr bloom"),
                layout: &self.bloom_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(input) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.clamp_samp) },
                    wgpu::BindGroupEntry { binding: 2, resource: bloom_buf.as_entire_binding() },
                ],
            })
        };
        let mut bloom_down = vec![bloom_bind(&hdr)];
        for m in 1..mips as usize {
            bloom_down.push(bloom_bind(&bloom[m - 1]));
        }
        let bloom_up: Vec<wgpu::BindGroup> = (0..mips as usize).map(|m| bloom_bind(&bloom[m])).collect();
        let finish = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pbr finish"),
            layout: &self.finish_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&hdr) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&bloom[0]) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.clamp_samp) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&self.tony) },
                wgpu::BindGroupEntry { binding: 4, resource: finish_buf.as_entire_binding() },
            ],
        });
        let target = target.map(|t| {
            let v = t.create_view(&Default::default());
            (t, v)
        });
        self.targets.insert(key, ViewTargets { w, h, alpha, msaa: msaa_view, depth, hdr, bloom, bloom_down, bloom_up, bloom_buf, finish_buf, finish, target });
    }

    /// The view of an offscreen target texture.
    pub(crate) fn target_view(&self, target: TexId) -> Option<&wgpu::TextureView> {
        self.targets.get(&Some(target.0)).and_then(|t| t.target.as_ref()).map(|t| &t.1)
    }

    // ------------------------------------------------------------------ per frame

    /// Pipeline for an item in pass 0 (opaque and mask), 1 (blended) or 2 (shadow).
    fn key_of(&self, it: &Item, pass: usize, alpha: bool) -> PipeKey {
        let mat = self.model(it.model).and_then(|gm| gm.materials.get(it.material as usize)).unwrap_or(&self.default_material);
        let mask = matches!(mat.alpha, AlphaMode::Mask(_));
        let kind = match (pass, mask) {
            (0, true) => Kind::Mask,
            (0, false) => Kind::Opaque,
            (1, _) => Kind::Blend,
            (_, true) => Kind::ShadowMask,
            (_, false) => Kind::ShadowOpaque,
        };
        PipeKey { kind, double_sided: mat.double_sided && pass < 2, alpha: alpha && pass < 2, mirrored: it.mirrored && pass < 2 }
    }

    /// Cull, sort and upload every view's draws. `views`: offscreen scenes (with their
    /// target texture), then the main scene (`None`).
    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        belt: &mut wgpu::util::StagingBelt,
        enc: &mut wgpu::CommandEncoder,
        views: &[(Option<(TexId, Arc<wgpu::Texture>)>, &PbrScene)],
        surface: (u32, u32),
    ) {
        self.prepared.clear();
        self.view_keys.clear();
        self.draws.clear();
        self.insts.clear();
        self.palette.clear();
        self.weights.clear();
        self.quads.clear();
        self.batches.clear();
        if views.is_empty() {
            self.targets.retain(|k, _| k.is_none());
            return;
        }
        let n = views.len() as u64;
        let mut rebind = false;
        if n > self.view_cap {
            self.view_cap = n.next_power_of_two();
            self.view_buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("pbr views"), size: VIEW_STRIDE * self.view_cap, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            rebind = true;
        }
        let mut view_bytes = std::mem::take(&mut self.view_bytes);
        view_bytes.clear();
        view_bytes.resize((VIEW_STRIDE * n) as usize, 0);
        for (vi, (target, scene)) in views.iter().enumerate() {
            let alpha = scene.needs_alpha();
            let (key, (w, h)) = match target {
                Some((id, tex)) => (Some(id.0), (tex.width(), tex.height())),
                None => {
                    let s = self.scale.clamp(0.4, 1.0);
                    (None, if s < 0.999 { (((surface.0 as f32 * s).round() as u32).max(1), ((surface.1 as f32 * s).round() as u32).max(1)) } else { surface })
                }
            };
            self.ensure_targets(device, key, w, h, alpha, target.as_ref().map(|t| t.1.clone()));
            let palette_base = self.palette.len() as u32 / 3;
            let weights_base = self.weights.len() as u32;
            self.palette.extend_from_slice(&scene.palette);
            self.weights.extend_from_slice(&scene.weights);

            // View uniform.
            let exposure = scene.exposure();
            let cam = &scene.camera;
            let vp = cam.view_proj();
            let (right, up) = cam.right_up();
            let shadows = scene.shadow.enabled && scene.sun.illuminance > 0.0 && scene.shadow.strength > 0.0;
            let lvp = light_view_proj(scene.sun.direction, &scene.shadow, self.cfg.shadow_size);
            let env = scene.environment.and_then(|e| self.envs.get(e.0 as usize).and_then(|x| x.as_ref()).map(|x| (e.0, x.sh, x.max_mip)));
            let mut points = [GpuPoint::zeroed(); MAX_POINT_LIGHTS];
            let np = scene.point_lights.len().min(MAX_POINT_LIGHTS);
            for (p, l) in points.iter_mut().zip(&scene.point_lights) {
                // Lumens to candela (Bevy: intensity / 4 pi), times exposure.
                let cd = l.intensity / (4.0 * std::f32::consts::PI) * exposure;
                p.pos_range = [l.position.x, l.position.y, l.position.z, 1.0 / (l.range * l.range).max(1e-6)];
                p.color_radius = [l.color.x * cd, l.color.y * cd, l.color.z * cd, l.radius];
            }
            let v4 = |v: Vec3, w: f32| [v.x, v.y, v.z, w];
            let u = ViewU {
                view_proj: vp.to_cols_array_2d(),
                light_vp: lvp.to_cols_array_2d(),
                cam_pos: v4(cam.eye, cam.ortho as u32 as f32),
                cam_fwd: v4(cam.forward, 0.0),
                cam_right: v4(right, 0.0),
                cam_up: v4(up, 0.0),
                sun_dir: v4(scene.sun.direction.normalize_or(Vec3::Y), shadows as u32 as f32),
                sun_color: v4(scene.sun.color * scene.sun.illuminance * exposure, 0.0),
                fill_dir: v4(scene.fill.direction.normalize_or(Vec3::Y), 0.0),
                fill_color: v4(scene.fill.color * scene.fill.illuminance * exposure, 0.0),
                ambient: v4(scene.ambient * exposure, scene.env_intensity * exposure),
                env: [scene.env_rotation.cos(), scene.env_rotation.sin(), env.map_or(0.0, |e| e.2), env.is_some() as u32 as f32],
                sh: env.map_or([[0.0; 4]; 9], |e| e.1),
                fog_color: v4(scene.fog.color, scene.fog.amount.clamp(0.0, 1.0)),
                fog: [scene.fog.start, scene.fog.end, scene.fog.height, scene.fog.height_falloff],
                shadow: [2.0 * scene.shadow.radius / self.cfg.shadow_size as f32, scene.shadow.depth_bias, scene.shadow.normal_bias, scene.shadow.strength.clamp(0.0, 1.0)],
                misc: [scene.time, np as f32, exposure, 0.0],
                points,
            };
            let at = vi * VIEW_STRIDE as usize;
            view_bytes[at..at + std::mem::size_of::<ViewU>()].copy_from_slice(bytemuck::bytes_of(&u));

            // Cull groups against the view and the shadow area.
            let fv = frustum(vp);
            let fl = frustum(lvp);
            self.vis.clear();
            self.vis.extend(scene.groups.iter().map(|&(c, r)| (!sphere_outside(&fv, c, r), shadows && !sphere_outside(&fl, c, r))));

            // Classify, sort and merge: opaque and mask (by state), blended (back to front),
            // then shadow casters (by state).
            let draws_start = self.draws.len();
            let mut marks = [0usize; 2];
            let mut drawn = (0u32, 0u32);
            let (fwd, eye) = (cam.forward, cam.eye);
            let items = &scene.items;
            for pass in 0..3 {
                self.order.clear();
                for (k, it) in items.iter().enumerate() {
                    let (in_view, in_light) = self.vis[it.group as usize];
                    let Some(gm) = self.model(it.model) else { continue };
                    let Some(gp) = gm.prims.get(it.prim as usize) else { continue };
                    if gp.index_count == 0 {
                        continue;
                    }
                    let mat = gm.materials.get(it.material as usize).unwrap_or(&self.default_material);
                    let blended_mat = matches!(mat.alpha, AlphaMode::Blend | AlphaMode::Additive);
                    let keep = match pass {
                        0 => in_view && !(it.blend || blended_mat),
                        1 => in_view && (it.blend || blended_mat),
                        _ => in_light && it.shadow && !blended_mat,
                    };
                    if keep {
                        self.order.push(k as u32);
                    }
                }
                if pass == 1 {
                    let groups = &scene.groups;
                    self.order.sort_by(|&a, &b| {
                        let da = (groups[items[a as usize].group as usize].0 - eye).dot(fwd);
                        let db = (groups[items[b as usize].group as usize].0 - eye).dot(fwd);
                        db.total_cmp(&da)
                    });
                } else {
                    let mut order = std::mem::take(&mut self.order);
                    order.sort_by_cached_key(|&k| {
                        let it = &items[k as usize];
                        let pk = self.key_of(it, pass, alpha);
                        (pk.kind as u8, pk.double_sided, pk.mirrored, it.model.slot, it.material, it.prim)
                    });
                    self.order = order;
                }
                let order = std::mem::take(&mut self.order);
                let pass_start = self.draws.len();
                self.faded.clear();
                for &k in &order {
                    let it = &items[k as usize];
                    let pk = self.key_of(it, pass, alpha);
                    if pass == 1 {
                        let gm = self.model(it.model).expect("live model");
                        let mat = gm.materials.get(it.material as usize).unwrap_or(&self.default_material);
                        self.faded.push((it.group, !matches!(mat.alpha, AlphaMode::Blend | AlphaMode::Additive)));
                    }
                    let gp = &self.model(it.model).expect("live model").prims[it.prim as usize];
                    let mut inst = it.inst;
                    let skin = gp.skins.iter().find(|s| s.0 == it.skin).filter(|_| gp.skinned && inst.idx0[0] != NO_JOINTS);
                    inst.idx0[0] = if skin.is_some() { inst.idx0[0] + palette_base } else { NO_JOINTS };
                    inst.idx0[1] = skin.map_or(0, |s| s.1);
                    inst.idx0[2] = gp.morph_offset;
                    inst.idx0[3] = gp.vertex_count;
                    inst.idx1[0] += weights_base;
                    if !gp.morphs {
                        inst.idx1[1] = 0;
                    }
                    inst.idx1[2] = gp.base_vertex;
                    let i = self.insts.len() as u32;
                    self.insts.push(inst);
                    if pass == 2 {
                        drawn.1 += 1;
                    } else {
                        drawn.0 += 1;
                    }
                    let fresh = self.draws.len();
                    match self.draws.last_mut() {
                        Some(d) if fresh > draws_start && pass != 1 && d.key == pk && d.model == it.model.slot && d.prim == it.prim && d.material == it.material && d.end == i => d.end = i + 1,
                        _ => self.draws.push(Draw { key: pk, model: it.model.slot, prim: it.prim, material: it.material, start: i, end: i + 1 }),
                    }
                }
                self.order = order;
                if pass == 1 {
                    // Faded models (opacity below 1, opaque materials): each model's depth
                    // first, then its colour, so only its nearest surface shows.
                    let mut out = std::mem::take(&mut self.scratch_draws);
                    out.clear();
                    let blended = &self.draws[pass_start..];
                    let mut i = 0;
                    while i < blended.len() {
                        let (group, faded) = self.faded[i];
                        let mut j = i + 1;
                        while j < blended.len() && self.faded[j] == (group, faded) {
                            j += 1;
                        }
                        if faded {
                            out.extend(blended[i..j].iter().map(|d| Draw { key: PipeKey { kind: Kind::Depth, ..d.key }, ..*d }));
                        }
                        out.extend_from_slice(&blended[i..j]);
                        i = j;
                    }
                    self.draws.truncate(pass_start);
                    self.draws.extend_from_slice(&out);
                    self.scratch_draws = out;
                }
                if pass < 2 {
                    marks[pass] = self.draws.len();
                }
            }
            // Pipelines this view needs.
            for d in draws_start..self.draws.len() {
                let k = self.draws[d].key;
                self.pipeline(device, k);
            }
            // Quads: decals then effects, offset into the shared buffer.
            let decal_start = self.batches.len();
            let qbase = self.quads.len() as u32;
            self.quads.extend_from_slice(&scene.decals);
            self.batches.extend(scene.decal_batches.iter().map(|b| Batch { tex: b.tex, start: b.start + qbase, end: b.end + qbase }));
            let quad_start = self.batches.len();
            let qbase = self.quads.len() as u32;
            self.quads.extend_from_slice(&scene.quads);
            self.batches.extend(scene.quad_batches.iter().map(|b| Batch { tex: b.tex, start: b.start + qbase, end: b.end + qbase }));
            if self.batches.len() > decal_start {
                self.pipeline(device, PipeKey { kind: Kind::Quad, double_sided: true, alpha, mirrored: false });
            }
            let t = self.targets.get(&key).expect("targets");
            let bloom_on = scene.post.bloom.intensity > 0.0;
            let mips = t.bloom.len() as u32;
            let b = &scene.post.bloom;
            let knee = b.threshold * b.threshold_softness.clamp(0.0, 1.0);
            let bu = [b.threshold, b.threshold - knee, 2.0 * knee, 0.25 / (knee + 1e-5)];
            let fu = FinishU {
                a: [
                    if bloom_on { b.blend_factor(0.0, (mips - 1) as f32) } else { 0.0 },
                    match scene.post.tonemap {
                        Tonemap::TonyMcMapface => 0.0,
                        Tonemap::PbrNeutral => 1.0,
                        Tonemap::Aces => 2.0,
                        Tonemap::None => 3.0,
                    },
                    scene.post.dither as u32 as f32,
                    alpha as u32 as f32,
                ],
                grade: [scene.post.contrast, scene.post.saturation, scene.post.post_saturation, scene.post.vignette],
            };
            let mut write = |buf: &wgpu::Buffer, bytes: &[u8]| {
                if let Some(size) = wgpu::BufferSize::new(bytes.len() as u64) {
                    belt.write_buffer(enc, buf, 0, size).copy_from_slice(bytes);
                }
            };
            write(&t.bloom_buf, bytemuck::cast_slice(&bu));
            write(&t.finish_buf, bytemuck::bytes_of(&fu));
            let c = scene.clear;
            self.view_keys.push((key, alpha));
            self.prepared.push(Prepared {
                key,
                view_offset: (vi as u64 * VIEW_STRIDE) as u32,
                shadows,
                draws: draws_start..self.draws.len(),
                blend_at: marks[0],
                shadow_at: marks[1],
                decals: decal_start..quad_start,
                quads: quad_start..self.batches.len(),
                env: env.map(|e| e.0),
                bloom_mips: if bloom_on { mips } else { 0 },
                bloom: *b,
                clear: wgpu::Color { r: (c[0] * c[3]) as f64, g: (c[1] * c[3]) as f64, b: (c[2] * c[3]) as f64, a: if alpha { c[3] as f64 } else { 1.0 } },
                alpha,
                drawn,
            });
        }
        // Offscreen views not drawn this frame give back their HDR, bloom and MSAA targets
        // (a portrait rendered once keeps only its texture).
        let keys = &self.view_keys;
        self.targets.retain(|k, _| k.is_none() || keys.iter().any(|v| v.0 == *k));
        // Grow and upload the shared buffers.
        let grow = |device: &wgpu::Device, buf: &mut wgpu::Buffer, cap: &mut u64, need: u64, elem: u64, usage: wgpu::BufferUsages, label: &str| -> bool {
            if need > *cap {
                *cap = need.next_power_of_two();
                *buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: *cap * elem, usage: usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
                return true;
            }
            false
        };
        rebind |= grow(device, &mut self.palette_buf, &mut self.palette_cap, self.palette.len() as u64, 16, wgpu::BufferUsages::STORAGE, "pbr palette");
        rebind |= grow(device, &mut self.weights_buf, &mut self.weights_cap, self.weights.len() as u64, 8, wgpu::BufferUsages::STORAGE, "pbr weights");
        grow(device, &mut self.inst_buf, &mut self.inst_cap, self.insts.len() as u64, std::mem::size_of::<Instance>() as u64, wgpu::BufferUsages::VERTEX, "pbr instances");
        grow(device, &mut self.quad_buf, &mut self.quad_cap, self.quads.len() as u64, std::mem::size_of::<QuadInst>() as u64, wgpu::BufferUsages::VERTEX, "pbr quads");
        if rebind {
            self.view_bind = Self::make_view_bind(device, &self.view_layout, &self.view_buf, &self.shadow_view, &self.shadow_samp, &self.dfg, &self.clamp_samp, &self.palette_buf, &self.weights_buf);
            self.shadow_view_bind = Self::make_shadow_view_bind(device, &self.shadow_view_layout, &self.view_buf, &self.palette_buf, &self.weights_buf);
        }
        let mut write = |buf: &wgpu::Buffer, bytes: &[u8]| {
            if let Some(size) = wgpu::BufferSize::new(bytes.len() as u64) {
                belt.write_buffer(enc, buf, 0, size).copy_from_slice(bytes);
            }
        };
        write(&self.view_buf, &view_bytes);
        self.view_bytes = view_bytes;
        write(&self.palette_buf, bytemuck::cast_slice(&self.palette));
        write(&self.weights_buf, bytemuck::cast_slice(&self.weights));
        write(&self.inst_buf, bytemuck::cast_slice(&self.insts));
        write(&self.quad_buf, bytemuck::cast_slice(&self.quads));
    }


    /// Primitive instances drawn into the main view and its shadow map last frame.
    pub(crate) fn drawn(&self) -> (u32, u32) {
        self.prepared.iter().find(|p| p.key.is_none()).map_or((0, 0), |p| p.drawn)
    }

    fn draw_list(&self, pass: &mut wgpu::RenderPass, draws: &[Draw], view: &wgpu::BindGroup, view_offset: u32, env: Option<&wgpu::BindGroup>) {
        if draws.is_empty() {
            return;
        }
        pass.set_bind_group(0, view, &[view_offset]);
        if let Some(env) = env {
            pass.set_bind_group(3, env, &[]);
        }
        pass.set_vertex_buffer(1, self.inst_buf.slice(..));
        let mut pipe = None;
        let mut model = u32::MAX;
        let mut mat = (u32::MAX, u32::MAX);
        for d in draws {
            let Some(Some(gm)) = self.models.get(d.model as usize) else { continue };
            if pipe != Some(d.key) {
                let Some(p) = self.pipes.get(&d.key) else { continue };
                pass.set_pipeline(p);
                pipe = Some(d.key);
            }
            if model != d.model {
                pass.set_bind_group(2, &gm.bind, &[]);
                pass.set_vertex_buffer(0, gm.vbuf.slice(..));
                pass.set_index_buffer(gm.ibuf.slice(..), gm.index);
                model = d.model;
            }
            if mat != (d.model, d.material) {
                let m = gm.materials.get(d.material as usize).unwrap_or(&self.default_material);
                pass.set_bind_group(1, &m.bind, &[]);
                mat = (d.model, d.material);
            }
            let p = &gm.prims[d.prim as usize];
            pass.draw_indexed(p.first_index..p.first_index + p.index_count, p.base_vertex as i32, d.start..d.end);
        }
    }

    fn draw_quads<'t>(&self, pass: &mut wgpu::RenderPass, batches: &[Batch], view_offset: u32, alpha: bool, tex: &dyn Fn(TexId) -> Option<&'t wgpu::BindGroup>) {
        if batches.is_empty() {
            return;
        }
        let Some(p) = self.pipes.get(&PipeKey { kind: Kind::Quad, double_sided: true, alpha, mirrored: false }) else { return };
        pass.set_pipeline(p);
        pass.set_bind_group(0, &self.view_bind, &[view_offset]);
        pass.set_vertex_buffer(0, self.quad_buf.slice(..));
        for b in batches {
            let Some(bind) = tex(b.tex) else { continue };
            pass.set_bind_group(1, bind, &[]);
            pass.draw(0..4, b.start..b.end);
        }
    }

    /// Shadow, scene and bloom passes of prepared view `i`. `first` (the GPU timer's start
    /// stamp) goes to the first pass.
    pub(crate) fn encode_view<'t>(&self, enc: &mut wgpu::CommandEncoder, i: usize, tex: &dyn Fn(TexId) -> Option<&'t wgpu::BindGroup>, first: &mut Option<wgpu::RenderPassTimestampWrites<'_>>) {
        let p = &self.prepared[i];
        let Some(t) = self.targets.get(&p.key) else { return };
        let draws = &self.draws[p.draws.clone()];
        let (main, rest) = draws.split_at(p.blend_at - p.draws.start);
        let (blend, shadow) = rest.split_at(p.shadow_at - p.blend_at);
        if p.shadows {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pbr shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: first.take(),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(1, &self.default_material.bind, &[]);
            self.draw_list(&mut pass, shadow, &self.shadow_view_bind, p.view_offset, None);
        }
        let env = p.env.and_then(|e| self.envs.get(e as usize).and_then(|x| x.as_ref())).map_or(&self.black_env, |e| &e.bind);
        let (view, resolve, store) = match &t.msaa {
            Some(m) => (m, Some(&t.hdr), wgpu::StoreOp::Discard),
            None => (&t.hdr, None, wgpu::StoreOp::Store),
        };
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pbr scene"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: resolve, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(p.clear), store } })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: first.take(),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(3, env, &[]);
            self.draw_list(&mut pass, main, &self.view_bind, p.view_offset, Some(env));
            self.draw_quads(&mut pass, &self.batches[p.decals.clone()], p.view_offset, p.alpha, tex);
            self.draw_list(&mut pass, blend, &self.view_bind, p.view_offset, Some(env));
            self.draw_quads(&mut pass, &self.batches[p.quads.clone()], p.view_offset, p.alpha, tex);
        }
        if p.bloom_mips > 1 {
            let mips = p.bloom_mips as usize;
            let run = |enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, pipe: &wgpu::RenderPipeline, bind: &wgpu::BindGroup, blend: Option<f32>| {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pbr bloom"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: if blend.is_some() { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(wgpu::Color::BLACK) }, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(pipe);
                pass.set_bind_group(0, bind, &[]);
                if let Some(c) = blend {
                    pass.set_blend_constant(wgpu::Color { r: c as f64, g: c as f64, b: c as f64, a: c as f64 });
                }
                pass.draw(0..3, 0..1);
            };
            run(enc, &t.bloom[0], &self.bloom_pipes[0], &t.bloom_down[0], None);
            for m in 1..mips {
                run(enc, &t.bloom[m], &self.bloom_pipes[1], &t.bloom_down[m], None);
            }
            for m in (1..mips).rev() {
                let c = p.bloom.blend_factor(m as f32, (mips - 1) as f32);
                run(enc, &t.bloom[m - 1], &self.bloom_pipes[2], &t.bloom_up[m], Some(c));
            }
        }
    }

    /// The finish draw of prepared view `i` (bloom composite, grading, tone map) over
    /// the whole of `pass`'s target.
    pub(crate) fn draw_finish(&self, pass: &mut wgpu::RenderPass, i: usize) {
        let p = &self.prepared[i];
        let Some(t) = self.targets.get(&p.key) else { return };
        pass.set_pipeline(if p.alpha { &self.finish_blend } else { &self.finish_opaque });
        pass.set_bind_group(0, &t.finish, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(src: &str) {
        let module = naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{}", e.emit_to_string(src)));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
            .validate(&module)
            .unwrap_or_else(|e| panic!("{}", e.emit_to_string(src)));
    }

    #[test]
    fn pbr_shaders_validate() {
        validate(SHADER);
        validate(POST_SHADER);
        validate(ENV_SHADER);
    }

    #[test]
    fn uniform_layouts() {
        assert_eq!(std::mem::size_of::<ViewU>(), 752);
        assert!(std::mem::size_of::<ViewU>() as u64 <= VIEW_STRIDE);
        assert_eq!(std::mem::size_of::<GpuVertex>(), 52);
        assert_eq!(std::mem::size_of::<MaterialU>(), 96);
    }

    #[test]
    fn half_floats() {
        for (x, bits) in [(0.0, 0), (1.0, 0x3c00), (-2.0, 0xc000), (0.5, 0x3800), (65504.0, 0x7bff), (1e6, 0x7c00), (6.1035156e-5, 0x0400), (5.9604645e-8, 0x0001)] {
            assert_eq!(f16_bits(x), bits, "{x}");
        }
        assert_eq!(f16_bits(1.0 + 1.0 / 2048.0), 0x3c00, "ties to even");
    }

    #[test]
    fn dfg_table_is_plausible() {
        let t = dfg_table(16, 64);
        // A near-mirror reflects everything; scale falls and bias rises toward grazing angles
        // (values checked against an independent float64 integration).
        let smooth = t[8];
        assert!((smooth[0] + smooth[1] - 1.0).abs() < 0.01, "{smooth:?}");
        let rough_grazing = t[15 * 16];
        assert!((rough_grazing[0] - 0.855).abs() < 0.01 && (rough_grazing[1] - 0.037).abs() < 0.01, "{rough_grazing:?}");
        assert!(t.iter().all(|v| v[0] >= 0.0 && v[1] >= 0.0 && v[0] + v[1] <= 1.01));
    }

    #[test]
    fn sh_of_uniform_sky_is_flat() {
        // Uniform radiance 1 everywhere: irradiance / pi = 1 in every direction.
        let (w, h) = (64, 32);
        let rgb = vec![1.0f32; (w * h * 3) as usize];
        let sh = sh9(w, h, &rgb);
        let e = sh[0][0] * 0.282095;
        assert!((e - 1.0).abs() < 0.01, "{e}");
        for k in 1..9 {
            assert!(sh[k][0].abs() < 0.01, "band {k}: {}", sh[k][0]);
        }
        // Light from above only: up-facing surfaces see it, down-facing ones don't.
        let mut top = vec![0.0f32; (w * h * 3) as usize];
        for y in 0..h / 2 {
            for x in 0..w {
                top[((y * w + x) * 3) as usize] = 1.0;
            }
        }
        let sh = sh9(w, h, &top);
        let eval = |n: Vec3| sh[0][0] * 0.282095 + sh[1][0] * 0.488603 * n.y + sh[2][0] * 0.488603 * n.z + sh[3][0] * 0.488603 * n.x + sh[6][0] * 0.315392 * (3.0 * n.z * n.z - 1.0) + sh[8][0] * 0.546274 * (n.x * n.x - n.y * n.y);
        assert!(eval(Vec3::Y) > 0.9 && eval(Vec3::NEG_Y) < 0.1, "{} {}", eval(Vec3::Y), eval(Vec3::NEG_Y));
    }

    use glam::Mat4;

    /// A 2 x 2 square facing +Z.
    fn square() -> crate::model::Primitive {
        let v = |x: f32, y: f32| crate::model::Vertex { pos: [x, y, 0.0], normal: [0.0, 0.0, 1.0], uv: [x * 0.5 + 0.5, 0.5 - y * 0.5], ..Default::default() };
        crate::model::Primitive::new(vec![v(-1.0, -1.0), v(1.0, -1.0), v(1.0, 1.0), v(-1.0, 1.0)], vec![0, 1, 2, 0, 2, 3])
    }

    /// `f` draws into a scene seen from +Z at 10 units, lit from the right; the 64 x 64 picture.
    fn picture(r: &mut crate::Renderer, f: impl FnOnce(&mut PbrScene)) -> crate::image::Image {
        let mut frame = crate::Frame::default();
        let s = &mut frame.pbr;
        s.enabled = true;
        s.look(Vec3::new(0.0, 0.0, 10.0), Vec3::ZERO, 0.8, 1.0);
        s.sun.direction = Vec3::new(0.7, 0.0, 0.7).normalize();
        s.shadow.strength = 0.0;
        s.post.dither = false;
        s.post.bloom.intensity = 0.0;
        f(s);
        r.capture_image(&frame)
    }

    fn px(im: &crate::image::Image, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * im.w + x) * 4) as usize;
        [im.data[i], im.data[i + 1], im.data[i + 2]]
    }

    #[test]
    fn mirrored_and_scaled_models_look_right() {
        use crate::model::{Material, ModelData, TexRef, TextureData};
        if !crate::gfx::tests_gpu() {
            return;
        }
        let mut r = crate::Renderer::offscreen(64, 64);
        // A normal map leaning toward the light.
        let mut m = ModelData::single("square", square(), Material { normal_tex: Some(TexRef::new(0)), ..Default::default() });
        m.add_image(TextureData::solid([200, 128, 220, 255], false));
        let model = r.upload_model(&m);
        let at = |r: &mut crate::Renderer, t: Mat4, ambient: f32| {
            let im = picture(r, |s| {
                // Grazing light only, so the slope the map gives decides the brightness.
                s.sun.direction = Vec3::new(1.0, 0.0, 0.1).normalize();
                s.ambient = Vec3::splat(ambient);
                s.draw_model(&model, t, &Default::default());
            });
            px(&im, 32, 32)
        };
        let plain = at(&mut r, Mat4::IDENTITY, 0.0);
        assert!(plain[0] > 20, "{plain:?}");
        // The same surface, so the same colour, at any size.
        for scale in [0.4, 3.0] {
            let c = at(&mut r, Mat4::from_scale(Vec3::splat(scale)), 0.0);
            assert!(c.iter().zip(&plain).all(|(a, b)| a.abs_diff(*b) <= 2), "scale {scale}: {c:?} for {plain:?}");
        }
        // Mirrored: still facing us, not culled.
        let flipped = at(&mut r, Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)), 300.0);
        assert!(flipped[0] > 5, "mirrored: {flipped:?}");
        // Its back is what's culled.
        let away = at(&mut r, Mat4::from_rotation_y(std::f32::consts::PI) * Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)), 300.0);
        assert_eq!(away, [0, 0, 0]);
    }

    #[test]
    fn faded_masks_keep_their_holes() {
        use crate::model::{AlphaMode, Material, ModelData, TexRef, TextureData};
        if !crate::gfx::tests_gpu() {
            return;
        }
        let mut r = crate::Renderer::offscreen(64, 64);
        // Left half cut out.
        let texels = [0u8, 255].iter().flat_map(|&a| [255, 255, 255, a]).collect();
        let mut clamp = TexRef::new(0);
        clamp.wrap = [crate::model::Wrap::Clamp; 2];
        clamp.nearest = true;
        let mut m = ModelData::single("leaf", square(), Material { base_color_tex: Some(clamp), alpha: AlphaMode::Mask(0.5), ..Default::default() });
        m.add_image(TextureData::rgba8("half", 2, 1, texels, true));
        m.images[0].levels.truncate(1);
        let leaf = r.upload_model(&m);
        let dot = r.create_texture(1, 1, &[255; 4], crate::Filter::Nearest);
        let mut show = |opacity: f32| {
            picture(&mut r, |s| {
                s.draw_model(&leaf, Mat4::from_scale(Vec3::splat(3.0)), &crate::DrawOpts { opacity, ..Default::default() });
                // Behind it, over the whole picture.
                s.particle(dot, Vec3::new(0.0, 0.0, -2.0), 8.0, 0.0, crate::Uv::FULL, [0.0, 50.0, 0.0, 1.0]);
            })
        };
        for opacity in [1.0, 0.5] {
            let im = show(opacity);
            assert!(px(&im, 20, 32)[1] > 100, "seen through the hole at opacity {opacity}: {:?}", px(&im, 20, 32));
        }
        let im = show(0.0);
        assert!(px(&im, 44, 32)[1] > 100, "gone, it hides nothing");
    }

    #[test]
    fn posed_models_are_seen_where_they_are() {
        use crate::model::{Material, ModelData, Node, Skin, SkinVertex};
        if !crate::gfx::tests_gpu() {
            return;
        }
        let mut r = crate::Renderer::offscreen(64, 64);
        // A lift far below the view at rest, up in front of us when posed.
        let mut m = ModelData::single("lift", square(), Material::default());
        m.nodes[0].local.t.y = -100.0;
        let lift = r.upload_model(&m);
        let mut pose = lift.info().rest_pose();
        pose.local[0].t.y = 0.0;
        let im = picture(&mut r, |s| s.draw_model(&lift, Mat4::IDENTITY, &crate::DrawOpts { pose: Some(&pose), ..Default::default() }));
        assert!(px(&im, 32, 32)[0] > 5);
        // One mesh on two skeletons, each moved its own way.
        let mut p = square();
        p.skin = vec![SkinVertex { joints: [0; 4], weights: [1.0, 0.0, 0.0, 0.0] }; 4];
        let mut m = ModelData::single("twin", p, Material::default());
        m.nodes[0].skin = Some(0);
        m.nodes.push(Node { mesh: Some(0), skin: Some(1), ..Default::default() });
        for x in [-2.0, 2.0] {
            let mut n = Node::default();
            n.local.t.x = x;
            m.skins.push(Skin { joints: vec![m.nodes.len()], inverse_bind: vec![Mat4::IDENTITY], ..Default::default() });
            m.nodes.push(n);
        }
        m.roots = vec![0, 1, 2, 3];
        let twin = r.upload_model(&m);
        let (c, radius) = twin.info().posed_sphere(&twin.info().rest_world);
        assert!(c.length() < 1e-4 && radius >= 3.0, "{c} {radius}");
        let im = picture(&mut r, |s| s.draw_model(&twin, Mat4::IDENTITY, &Default::default()));
        let (left, right) = (px(&im, 17, 32), px(&im, 47, 32));
        assert!(left[0] > 5 && right[0] > 5, "one on each side: {left:?} {right:?}");
        assert_eq!(px(&im, 32, 32), [0, 0, 0]);
        // A node outside the scene isn't drawn.
        m.roots = vec![0, 2, 3];
        let one = r.upload_model(&m);
        let im = picture(&mut r, |s| s.draw_model(&one, Mat4::IDENTITY, &Default::default()));
        assert!(px(&im, 17, 32)[0] > 5 && px(&im, 47, 32) == [0, 0, 0]);
        // A handle from before `configure_pbr` never draws what was uploaded after.
        r.configure_pbr(Default::default());
        let after = r.upload_model(&m);
        assert!(after.id() != one.id() && r.model_bytes(&one) == 0);
    }

    #[test]
    fn a_blazing_sun_does_not_spoil_the_environment() {
        if !crate::gfx::tests_gpu() {
            return;
        }
        let mut r = crate::Renderer::offscreen(64, 64);
        let ball = r.upload_model(&crate::ModelData::single("square", square(), crate::Material { metallic: 1.0, roughness: 0.3, ..Default::default() }));
        let mut rgb = vec![0.2f32; 32 * 16 * 3];
        // Suns all round, so that one is in the reflection wherever it points.
        for x in (0..32).step_by(4) {
            rgb[(8 * 32 + x) * 3..][..3].copy_from_slice(&[4.0e5, f32::INFINITY, f32::NAN]);
        }
        let env = r.create_environment(&crate::EnvSource::Equirect { width: 32, height: 16, rgb: &rgb }, 32);
        let im = picture(&mut r, |s| {
            s.sun.illuminance = 0.0;
            s.ambient = Vec3::ZERO;
            s.environment = Some(env);
            s.draw_model(&ball, Mat4::IDENTITY, &Default::default());
        });
        assert!(px(&im, 32, 32)[0] > 150 && px(&im, 32, 32)[1] > 150, "{:?}", px(&im, 32, 32));
    }
}
