//! 2D post-processing (bloom, exposure, contrast, saturation, tint, vignette) and 2D lights
//! with hard shadows from occluder segments, for the sprite frame. Both apply to what is
//! drawn before `Frame::end_world` (everything, if it isn't called), so the HUD drawn after
//! it stays crisp and unlit. Off by default; a frame without them draws exactly as before.
//! Sprites drawn after `Frame::end_lit` glow: lights don't darken them, post still applies.
//! Textures given a normal map (`Renderer::set_normal_map`) catch the light on the side facing
//! it, and `Lights2D::sight` darkens what an eye can't see past the occluders.

use crate::input::V2;
use crate::math::Rect;

/// Post-processing of the 2D frame (`Frame::post`). Settings persist between frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Post2D {
    pub enabled: bool,
    /// Bloom strength (0 off, 0.5 a soft glow, 1.5 strong).
    pub bloom: f32,
    /// Brightness (the largest of r, g, b, 0..1) where bloom starts.
    pub bloom_threshold: f32,
    /// Blur spread (1 is about 2% of the screen height).
    pub bloom_radius: f32,
    pub exposure: f32,
    /// 1 unchanged, above 1 harsher.
    pub contrast: f32,
    /// 0 grey, 1 unchanged, above 1 more vivid.
    pub saturation: f32,
    /// Multiplies the colour (a cold night: `[0.8, 0.9, 1.1]`).
    pub tint: [f32; 3],
    /// Darkening at the corners, 0..1.
    pub vignette: f32,
    /// How far in the vignette starts, 0 (at the edge) to 1 (from the centre).
    pub vignette_size: f32,
}

impl Default for Post2D {
    fn default() -> Post2D {
        Post2D { enabled: false, bloom: 0.0, bloom_threshold: 0.7, bloom_radius: 1.0, exposure: 1.0, contrast: 1.0, saturation: 1.0, tint: [1.0; 3], vignette: 0.0, vignette_size: 0.5 }
    }
}

/// A light in world units (the world camera's space).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light2D {
    pub pos: V2,
    pub radius: f32,
    pub color: [f32; 3],
    /// Up to 2: above 1 brightens past the sprites' own colours.
    pub intensity: f32,
    /// Occluders cast shadows from this light.
    pub shadows: bool,
    /// A cone: direction in radians (0 is +x, y down) and half angle.
    pub cone: Option<(f32, f32)>,
}

impl Light2D {
    pub fn point(pos: V2, radius: f32, color: [f32; 3], intensity: f32) -> Light2D {
        Light2D { pos, radius, color, intensity, shadows: true, cone: None }
    }

    pub fn spot(pos: V2, radius: f32, color: [f32; 3], intensity: f32, direction: f32, half_angle: f32) -> Light2D {
        Light2D { cone: Some((direction, half_angle)), ..Light2D::point(pos, radius, color, intensity) }
    }
}

/// Most lights a frame draws (the shadow stencil is 8 bits).
pub const MAX_LIGHTS: usize = 255;

/// 2D lighting for the world (`Frame::lights`): an ambient colour, lights, and segments
/// that block them. `ambient` and `scale` persist; lights and occluders are cleared every
/// frame, like sprites.
#[derive(Clone, Debug, PartialEq)]
pub struct Lights2D {
    pub enabled: bool,
    /// The light where no light reaches (black is a dark night, white turns lighting off).
    pub ambient: [f32; 3],
    pub lights: Vec<Light2D>,
    /// Segments that cast shadows, in world units.
    pub occluders: Vec<[V2; 2]>,
    /// Light map resolution relative to the screen (0.5 is a quarter of the pixels; light
    /// is soft, so it rarely needs more; normal maps look sharper nearer 1).
    pub scale: f32,
    /// How strongly normal maps bend the light: 0 ignores them, 1 is as painted.
    pub relief: f32,
    /// How high lights hang over the floor, in world units. Nearer than this, light comes
    /// from overhead and relief fades; farther away it rakes across.
    pub height: f32,
    /// What an eye can see (cleared every frame, like the lights).
    pub sight: Option<Sight2D>,
}

/// Line of sight for `Lights2D::sight`: everything the occluders hide from `eye` is darkened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sight2D {
    pub eye: V2,
    /// Occluders farther than this hide nothing; cover the view.
    pub range: f32,
    /// Light left where the eye can't see (0.02 to 1).
    pub dim: f32,
    /// Width of the soft edge, as the size of the eye in world units (0 is a hard edge). Keep
    /// it under the distance the eye stays from walls, or it sees through them.
    pub softness: f32,
}

impl Sight2D {
    pub fn new(eye: V2, range: f32, dim: f32) -> Sight2D {
        Sight2D { eye, range, dim, softness: 0.0 }
    }

    /// The points the eye looks from: one, or a ring whose shadows overlap into a soft edge.
    fn eyes(&self) -> impl Iterator<Item = V2> + '_ {
        let n = self.samples();
        (0..n).map(move |i| if n == 1 { self.eye } else { self.eye + V2::from_angle(i as f32 / n as f32 * std::f32::consts::TAU) * self.softness })
    }

    fn samples(&self) -> usize {
        if self.softness > 0.0 { 8 } else { 1 }
    }
}

/// A texel for `Renderer::set_normal_map`: the surface's lean right (`x`) and down (`y`), each
/// -1..1 with a length of at most 1, how glossy it is (0 dull, 1 wet) and its coverage (the
/// sprite's alpha). Premultiplied, like the colours.
pub fn encode_normal(x: f32, y: f32, gloss: f32, alpha: f32) -> [u8; 4] {
    let a = alpha.clamp(0.0, 1.0);
    let n = |v: f32| ((128.0 + v.clamp(-1.0, 1.0) * 127.0) * a).round() as u8;
    [n(x), n(y), (gloss.clamp(0.0, 1.0) * 255.0 * a).round() as u8, (a * 255.0).round() as u8]
}

impl Default for Lights2D {
    fn default() -> Lights2D {
        Lights2D { enabled: false, ambient: [0.15, 0.15, 0.2], lights: Vec::new(), occluders: Vec::new(), scale: 0.5, relief: 1.0, height: 60.0, sight: None }
    }
}

impl Lights2D {
    pub fn add(&mut self, l: Light2D) {
        if self.lights.len() < MAX_LIGHTS {
            self.lights.push(l);
        }
    }

    pub fn occluder(&mut self, a: V2, b: V2) {
        self.occluders.push([a, b]);
    }

    /// The four sides of a rectangle (a wall, a crate).
    pub fn occluder_rect(&mut self, r: Rect) {
        let [a, b, c, d] = [V2::new(r.x, r.y), V2::new(r.right(), r.y), V2::new(r.right(), r.bottom()), V2::new(r.x, r.bottom())];
        self.occluders.extend([[a, b], [b, c], [c, d], [d, a]]);
    }

    /// A closed polygon's edges.
    pub fn occluder_poly(&mut self, pts: &[V2]) {
        for i in 0..pts.len() {
            self.occluders.push([pts[i], pts[(i + 1) % pts.len()]]);
        }
    }

    pub(crate) fn reset(&mut self) {
        self.lights.clear();
        self.occluders.clear();
        self.sight = None;
    }
}

/// Shadow geometry for light `l`: each occluder near it, extruded away from the light past
/// its radius, as three triangles (the segment, its two rays from the light, and a far edge
/// bent at the middle so it stays outside the light's circle however close the light is).
/// Appends to `out` and returns how many vertices it added.
pub(crate) fn shadow_quads(l: &Light2D, occluders: &[[V2; 2]], out: &mut Vec<[f32; 2]>) -> u32 {
    let start = out.len();
    // Each half of the far edge spans at most 90 degrees seen from the light, so its
    // nearest point is at least reach * cos(45°) = 1.41 radius away.
    let reach = l.radius * 2.0;
    for &[a, b] in occluders {
        // Skip segments wholly outside the light (by distance from the light to the segment).
        let ab = b - a;
        let t = if ab.len_sq() > 0.0 { ((l.pos - a).dot(ab) / ab.len_sq()).clamp(0.0, 1.0) } else { 0.0 };
        if (a + ab * t - l.pos).len() > l.radius {
            continue;
        }
        let (da, db) = (a - l.pos, b - l.pos);
        let (la, lb) = (da.len(), db.len());
        if la < 1e-4 || lb < 1e-4 {
            continue;
        }
        let (ua, ub) = (da * (1.0 / la), db * (1.0 / lb));
        let mid = ua + ub;
        // The light on the segment's line between its ends: no side to shade.
        if mid.len_sq() < 1e-8 {
            continue;
        }
        let um = mid * (1.0 / mid.len());
        let (fa, fb) = (l.pos + ua * reach.max(la), l.pos + ub * reach.max(lb));
        let fm = l.pos + um * reach.max(la).max(lb);
        for p in [a, b, fb, a, fb, fm, a, fm, fa] {
            out.push([p.x, p.y]);
        }
    }
    (out.len() - start) as u32
}

/// Per-light data for the light shader.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct LightGpu {
    pos: [f32; 2],
    radius: f32,
    _pad: f32,
    color: [f32; 4],
    /// Direction x, y, cos(half angle), and 1 for a cone.
    cone: [f32; 4],
}

impl LightGpu {
    pub(crate) fn from(l: &Light2D) -> LightGpu {
        let i = l.intensity.clamp(0.0, 2.0);
        let cone = match l.cone {
            Some((dir, half)) => [dir.cos(), dir.sin(), half.clamp(0.0, std::f32::consts::PI).cos(), 1.0],
            None => [0.0; 4],
        };
        LightGpu { pos: [l.pos.x, l.pos.y], radius: l.radius.max(1e-3), _pad: 0.0, color: [l.color[0] * i, l.color[1] * i, l.color[2] * i, 1.0], cone }
    }
}

/// Uniforms of the post passes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct PostGpu {
    /// Bloom strength, threshold, exposure, contrast.
    a: [f32; 4],
    /// Saturation, vignette, vignette size, aspect (w / h).
    b: [f32; 4],
    /// Tint, unused.
    tint: [f32; 4],
}

impl PostGpu {
    pub(crate) fn from(p: &Post2D, w: u32, h: u32) -> PostGpu {
        PostGpu {
            a: [p.bloom.max(0.0), p.bloom_threshold.clamp(0.0, 1.0), p.exposure.max(0.0), p.contrast.max(0.0)],
            b: [p.saturation.max(0.0), p.vignette.clamp(0.0, 1.0), p.vignette_size.clamp(0.0, 1.0), w as f32 / h.max(1) as f32],
            tint: [p.tint[0], p.tint[1], p.tint[2], 0.0],
        }
    }
}

pub(crate) const SHADER: &str = r#"
struct Cam { scale: vec2<f32>, offset: vec2<f32> };

struct FOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> FOut {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: FOut;
    o.pos = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    o.uv = uv;
    return o;
}

// ---- lights (group 0: world camera)
@group(0) @binding(0) var<uniform> cam: Cam;

struct LIn {
    @builtin(vertex_index) vi: u32,
    @location(0) pos: vec2<f32>,
    @location(1) radius: f32,
    @location(2) color: vec4<f32>,
    @location(3) cone: vec4<f32>,
};
struct LOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) d: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) cone: vec4<f32>,
    @location(3) radius: f32,
};

@vertex
fn vs_light(v: LIn) -> LOut {
    let corner = vec2<f32>(f32(v.vi & 1u), f32(v.vi >> 1u)) * 2.0 - vec2<f32>(1.0, 1.0);
    let p = v.pos + corner * v.radius;
    var o: LOut;
    o.clip = vec4<f32>(p * cam.scale + cam.offset, 0.0, 1.0);
    o.d = corner;
    o.color = v.color;
    o.cone = v.cone;
    o.radius = v.radius;
    return o;
}

fn falloff(i: LOut) -> f32 {
    // Smooth window: full at the centre, half at about 0.64 of the radius, 0 at the edge.
    let r = length(i.d);
    var f = clamp(1.0 - r * r, 0.0, 1.0);
    f = f * f;
    if (i.cone.w > 0.5) {
        let c = dot(normalize(i.d + vec2<f32>(1e-5, 0.0)), i.cone.xy);
        // A soft edge, narrower in a narrow beam, which has to reach full brightness inside.
        let full = max(min(i.cone.z + 0.08, mix(i.cone.z, 1.0, 0.8)), i.cone.z + 1e-4);
        f = f * smoothstep(i.cone.z, full, c);
    }
    return f;
}

@fragment
fn fs_light(i: LOut) -> @location(0) vec4<f32> {
    return vec4<f32>(i.color.rgb * falloff(i), 0.0);
}

// The same light on surfaces with relief. A flat, dull one gets exactly what `fs_light` gives.
@group(1) @binding(0) var normals: texture_2d<f32>;
// Strength, light height.
@group(1) @binding(1) var<uniform> relief: vec4<f32>;

@fragment
fn fs_light_relief(i: LOut) -> @location(0) vec4<f32> {
    let t = textureLoad(normals, vec2<i32>(i.clip.xy), 0);
    var n = (t.rg * 255.0 - vec2<f32>(128.0)) / 127.0 * relief.x;
    n = n / max(length(n), 1.0);
    let nz = sqrt(max(1.0 - dot(n, n), 0.0));
    let to = -i.d * i.radius;
    let l = to / sqrt(dot(to, to) + relief.y * relief.y);
    let lz = sqrt(max(1.0 - dot(l, l), 0.0));
    let h = normalize(vec3<f32>(l, lz + 1.0));
    let shine = pow(max(dot(vec3<f32>(n, nz), h), 0.0), 40.0) * t.b * 2.0;
    return vec4<f32>(i.color.rgb * falloff(i) * (max(nz + dot(n, l), 0.0) + shine), 0.0);
}

@vertex
fn vs_shadow(@location(0) p: vec2<f32>) -> @builtin(position) vec4<f32> {
    return vec4<f32>(p * cam.scale + cam.offset, 0.0, 1.0);
}

@fragment
fn fs_shadow() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0);
}

// ---- passes reading a texture (group 0: texture, sampler; group 1: uniforms)
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

struct Post { a: vec4<f32>, b: vec4<f32>, tint: vec4<f32> };
@group(1) @binding(0) var<uniform> post: Post;
@group(1) @binding(1) var<uniform> dir: vec4<f32>;
@group(1) @binding(2) var bloom_tex: texture_2d<f32>;

// Light map times the world: up to 1 darkens, then a second pass adds the part above 1.
@fragment
fn fs_light_mul(i: FOut) -> @location(0) vec4<f32> {
    let l = textureSample(src, samp, i.uv).rgb;
    return vec4<f32>(min(l, vec3<f32>(1.0)), 1.0);
}

@fragment
fn fs_light_over(i: FOut) -> @location(0) vec4<f32> {
    let l = textureSample(src, samp, i.uv).rgb;
    return vec4<f32>(max(l - vec3<f32>(1.0), vec3<f32>(0.0)), 1.0);
}

// Bright parts, at half resolution (the bilinear sample averages 2 x 2 pixels).
@fragment
fn fs_bright(i: FOut) -> @location(0) vec4<f32> {
    let c = textureSample(src, samp, i.uv).rgb;
    let m = max(c.r, max(c.g, c.b));
    let k = smoothstep(post.a.y, post.a.y + 0.15, m);
    return vec4<f32>(c * k, 1.0);
}

// Nine-tap Gaussian along `dir.xy` (one texel times the radius).
@fragment
fn fs_blur(i: FOut) -> @location(0) vec4<f32> {
    let w = array<f32, 5>(0.227027, 0.1945946, 0.1216216, 0.054054, 0.016216);
    var c = textureSample(src, samp, i.uv).rgb * w[0];
    for (var k = 1; k < 5; k = k + 1) {
        let o = dir.xy * f32(k);
        c = c + (textureSample(src, samp, i.uv + o).rgb + textureSample(src, samp, i.uv - o).rgb) * w[k];
    }
    return vec4<f32>(c, 1.0);
}

@fragment
fn fs_composite(i: FOut) -> @location(0) vec4<f32> {
    var c = textureSample(src, samp, i.uv).rgb;
    c = c + textureSample(bloom_tex, samp, i.uv).rgb * post.a.x;
    c = c * post.a.z;
    c = (c - vec3<f32>(0.5)) * post.a.w + vec3<f32>(0.5);
    let luma = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    c = mix(vec3<f32>(luma), c, post.b.x);
    c = c * post.tint.rgb;
    let d = (i.uv - vec2<f32>(0.5)) * vec2<f32>(post.b.w, 1.0) / max(post.b.w, 1.0) * 2.0;
    let v = 1.0 - post.b.y * smoothstep(post.b.z, post.b.z + 0.9, length(d));
    return vec4<f32>(clamp(c * v, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

/// Draws the world's surfaces: sprites with a normal map lean as it says, turned with the
/// sprite; the others are flat.
const NORMAL_SHADER: &str = r#"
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
    @location(1) alpha: f32,
    @location(2) @interpolate(flat) turn: vec2<f32>,
    @location(3) @interpolate(flat) flip: vec2<f32>,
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
    o.alpha = v.color.a;
    o.turn = vec2<f32>(c, s);
    o.flip = select(vec2<f32>(1.0), vec2<f32>(-1.0), v.uv.zw < v.uv.xy);
    return o;
}

const MID: f32 = 128.0 / 255.0;
"#;

const NORMAL_MAPPED: &str = r#"
@fragment
fn fs(i: VOut) -> @location(0) vec4<f32> {
    let t = textureSample(tex, samp, i.uv);
    let n = (t.rg - vec2<f32>(MID * t.a)) * i.flip;
    let w = vec2<f32>(n.x * i.turn.x - n.y * i.turn.y, n.x * i.turn.y + n.y * i.turn.x);
    return vec4<f32>(w + vec2<f32>(MID * t.a), t.b, t.a) * i.alpha;
}
"#;

const NORMAL_FLAT: &str = r#"
@fragment
fn fs(i: VOut) -> @location(0) vec4<f32> {
    return vec4<f32>(MID, MID, 0.0, 1.0) * (textureSample(tex, samp, i.uv).a * i.alpha);
}
"#;

const NORMAL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const LIGHT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const BLOOM_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

struct Target {
    _tex: wgpu::Texture,
    view: wgpu::TextureView,
    /// Bound for sampling (texture, sampler).
    bind: wgpu::BindGroup,
    size: (u32, u32),
}

/// GPU side: pipelines, targets and per-frame buffers.
pub(crate) struct Fx2dGpu {
    light: wgpu::RenderPipeline,
    light_relief: wgpu::RenderPipeline,
    /// Darkens what the sight's shadows marked.
    unseen: wgpu::RenderPipeline,
    pub(crate) normal_mapped: wgpu::RenderPipeline,
    pub(crate) normal_flat: wgpu::RenderPipeline,
    shadow: wgpu::RenderPipeline,
    light_mul: wgpu::RenderPipeline,
    light_over: wgpu::RenderPipeline,
    bright: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
    tex_layout: wgpu::BindGroupLayout,
    uni_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    post_buf: wgpu::Buffer,
    dir_h: wgpu::Buffer,
    dir_v: wgpu::Buffer,
    lightmap: Option<Target>,
    /// The surfaces under the lights, the light map's size, and its binding for
    /// `light_relief`; only while something drawn has a normal map.
    normals: Option<(Target, wgpu::BindGroup)>,
    relief_layout: wgpu::BindGroupLayout,
    relief_buf: wgpu::Buffer,
    /// This frame uses `normals`.
    relief_on: bool,
    stencil: Option<(wgpu::TextureView, (u32, u32))>,
    scene: Option<Target>,
    half_a: Option<Target>,
    half_b: Option<Target>,
    /// Uniforms with the horizontal blur step and `half_a` as the bloom texture (blur across,
    /// composite), and with the vertical step and `half_b` (bright pass, blur down). No pass
    /// samples the texture it draws into.
    uni_a: Option<wgpu::BindGroup>,
    uni_b: Option<wgpu::BindGroup>,
    composite_format: wgpu::TextureFormat,
    lights_buf: wgpu::Buffer,
    lights_cap: u64,
    shadow_buf: wgpu::Buffer,
    shadow_cap: u64,
    /// This frame's shadow vertex ranges, one per light.
    pub(crate) ranges: Vec<(u32, u32)>,
    /// The sight's, one per eye.
    sight_ranges: Vec<(u32, u32)>,
    shadow_verts: Vec<[f32; 2]>,
    /// This frame's lights for the GPU (reused, so a lit frame doesn't allocate).
    light_data: Vec<LightGpu>,
    /// Frames lights, post and bloom have been off: their targets are freed after
    /// `RELEASE_AFTER` (about 25 MB on a 3x iPhone), not at once, so toggling is cheap.
    lights_off: u32,
    post_off: u32,
    bloom_off: u32,
}

/// Frames a 2D effect must stay off before its targets are freed.
const RELEASE_AFTER: u32 = 60;

impl Fx2dGpu {
    pub(crate) fn new(device: &wgpu::Device, format: wgpu::TextureFormat, cam_layout: &wgpu::BindGroupLayout, sprite_tex: &wgpu::BindGroupLayout) -> Fx2dGpu {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("fx2d"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fx2d tex"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let uni = |binding| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None };
        let uni_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fx2d uniforms"),
            entries: &[
                uni(0),
                uni(1),
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
            ],
        });
        let relief_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("light relief"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                uni(1),
            ],
        });
        let lay = |groups: &[Option<&wgpu::BindGroupLayout>]| device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("fx2d"), bind_group_layouts: groups, immediate_size: 0 });
        let cam_pl = lay(&[Some(cam_layout)]);
        let tex_pl = lay(&[Some(&tex_layout)]);
        let relief_pl = lay(&[Some(cam_layout), Some(&relief_layout)]);
        let sprite_pl = lay(&[Some(cam_layout), Some(sprite_tex)]);
        let bare_pl = lay(&[]);
        let post_pl = lay(&[Some(&tex_layout), Some(&uni_layout)]);
        use wgpu::{BlendComponent as C, BlendFactor as F, BlendOperation as O};
        let add = wgpu::BlendState { color: C { src_factor: F::One, dst_factor: F::One, operation: O::Add }, alpha: C { src_factor: F::Zero, dst_factor: F::One, operation: O::Add } };
        let keep_a = C { src_factor: F::Zero, dst_factor: F::One, operation: O::Add };
        let mul = wgpu::BlendState { color: C { src_factor: F::Dst, dst_factor: F::Zero, operation: O::Add }, alpha: keep_a };
        let over = wgpu::BlendState { color: C { src_factor: F::Dst, dst_factor: F::One, operation: O::Add }, alpha: keep_a };
        let stencil = |compare, pass_op| {
            Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Stencil8,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: wgpu::StencilState {
                    front: wgpu::StencilFaceState { compare, fail_op: wgpu::StencilOperation::Keep, depth_fail_op: wgpu::StencilOperation::Keep, pass_op },
                    back: wgpu::StencilFaceState { compare, fail_op: wgpu::StencilOperation::Keep, depth_fail_op: wgpu::StencilOperation::Keep, pass_op },
                    read_mask: 0xff,
                    write_mask: 0xff,
                },
                bias: Default::default(),
            })
        };
        let light_attrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32, 2 => Float32x4, 3 => Float32x4];
        let light_layout = [Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<LightGpu>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &[light_attrs[0], wgpu::VertexAttribute { offset: 8, ..light_attrs[1] }, wgpu::VertexAttribute { offset: 16, ..light_attrs[2] }, wgpu::VertexAttribute { offset: 32, ..light_attrs[3] }],
        })];
        let shadow_attrs = wgpu::vertex_attr_array![0 => Float32x2];
        let shadow_layout = [Some(wgpu::VertexBufferLayout { array_stride: 8, step_mode: wgpu::VertexStepMode::Vertex, attributes: &shadow_attrs })];
        #[allow(clippy::too_many_arguments)]
        let pipe = |label: &str, layout: &wgpu::PipelineLayout, vs: &str, fs: &str, buffers: &[Option<wgpu::VertexBufferLayout>], topology, format, blend: Option<wgpu::BlendState>, ds: Option<wgpu::DepthStencilState>, mask: wgpu::ColorWrites| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState { module: &module, entry_point: Some(vs), compilation_options: Default::default(), buffers },
                primitive: wgpu::PrimitiveState { topology, ..Default::default() },
                depth_stencil: ds,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some(fs), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: mask })] }),
                multiview_mask: None,
                cache: None,
            })
        };
        use wgpu::PrimitiveTopology::{TriangleList as List, TriangleStrip as Strip};
        let all = wgpu::ColorWrites::ALL;
        let light = pipe("light2d", &cam_pl, "vs_light", "fs_light", &light_layout, Strip, LIGHT_FORMAT, Some(add), stencil(wgpu::CompareFunction::NotEqual, wgpu::StencilOperation::Keep), all);
        let light_relief = pipe("light2d relief", &relief_pl, "vs_light", "fs_light_relief", &light_layout, Strip, LIGHT_FORMAT, Some(add), stencil(wgpu::CompareFunction::NotEqual, wgpu::StencilOperation::Keep), all);
        let fade = wgpu::BlendState { color: C { src_factor: F::Zero, dst_factor: F::Constant, operation: O::Add }, alpha: keep_a };
        let unseen = pipe("sight2d", &bare_pl, "vs_full", "fs_shadow", &[], List, LIGHT_FORMAT, Some(fade), stencil(wgpu::CompareFunction::Equal, wgpu::StencilOperation::Keep), all);
        let normal = |fs: &str, label: &str| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(format!("{NORMAL_SHADER}{fs}").into()) });
            crate::fx2d::sprite_pipeline(device, &module, &sprite_pl, NORMAL_FORMAT, crate::sprite::Blend::Alpha, label)
        };
        let normal_mapped = normal(NORMAL_MAPPED, "normal mapped");
        let normal_flat = normal(NORMAL_FLAT, "normal flat");
        let shadow = pipe("shadow2d", &cam_pl, "vs_shadow", "fs_shadow", &shadow_layout, List, LIGHT_FORMAT, None, stencil(wgpu::CompareFunction::Always, wgpu::StencilOperation::Replace), wgpu::ColorWrites::empty());
        let light_mul = pipe("light2d mul", &tex_pl, "vs_full", "fs_light_mul", &[], List, format, Some(mul), None, all);
        let light_over = pipe("light2d over", &tex_pl, "vs_full", "fs_light_over", &[], List, format, Some(over), None, all);
        let bright = pipe("bloom bright", &post_pl, "vs_full", "fs_bright", &[], List, BLOOM_FORMAT, None, None, all);
        let blur = pipe("bloom blur", &post_pl, "vs_full", "fs_blur", &[], List, BLOOM_FORMAT, None, None, all);
        let composite = pipe("post2d", &post_pl, "vs_full", "fs_composite", &[], List, format, None, None, all);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("fx2d"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let ubuf = |label, size| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let vbuf = |label, size| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        Fx2dGpu {
            light,
            light_relief,
            unseen,
            normal_mapped,
            normal_flat,
            shadow,
            light_mul,
            light_over,
            bright,
            blur,
            composite,
            tex_layout,
            uni_layout,
            sampler,
            post_buf: ubuf("post2d", std::mem::size_of::<PostGpu>() as u64),
            dir_h: ubuf("blur h", 16),
            dir_v: ubuf("blur v", 16),
            lightmap: None,
            normals: None,
            relief_layout,
            relief_buf: ubuf("light relief", 16),
            relief_on: false,
            stencil: None,
            scene: None,
            half_a: None,
            half_b: None,
            uni_a: None,
            uni_b: None,
            composite_format: format,
            lights_buf: vbuf("lights2d", 64 * std::mem::size_of::<LightGpu>() as u64),
            lights_cap: 64,
            shadow_buf: vbuf("shadows2d", 1024 * 8),
            shadow_cap: 1024,
            ranges: Vec::new(),
            sight_ranges: Vec::new(),
            shadow_verts: Vec::new(),
            light_data: Vec::new(),
            lights_off: 0,
            post_off: 0,
            bloom_off: 0,
        }
    }

    /// Free every target the last frame didn't use, now (a low-memory warning).
    pub(crate) fn trim(&mut self) {
        if self.lights_off > 0 {
            self.lights_off = RELEASE_AFTER;
        }
        if self.post_off > 0 {
            self.post_off = RELEASE_AFTER;
        }
        if self.bloom_off > 0 {
            self.bloom_off = RELEASE_AFTER;
        }
        self.note_off(self.lights_off > 0, self.post_off > 0);
    }

    /// A frame with neither lights nor post: count towards freeing their targets.
    pub(crate) fn idle(&mut self) {
        self.note_off(true, true);
    }

    fn note_off(&mut self, lights: bool, post: bool) {
        if lights {
            self.lights_off = self.lights_off.saturating_add(1);
            if self.lights_off > RELEASE_AFTER {
                self.lightmap = None;
                self.normals = None;
                self.stencil = None;
            }
        } else {
            self.lights_off = 0;
        }
        if post {
            self.post_off = self.post_off.saturating_add(1);
            if self.post_off > RELEASE_AFTER {
                self.scene = None;
                self.half_a = None;
                self.half_b = None;
                self.uni_a = None;
                self.uni_b = None;
            }
        } else {
            self.post_off = 0;
        }
    }

    /// Bytes held in light-map, post and bloom targets (for tests and diagnostics).
    #[allow(dead_code)]
    pub(crate) fn target_bytes(&self) -> u64 {
        let px = |t: &Option<Target>, bpp: u64| t.as_ref().map_or(0, |t| t.size.0 as u64 * t.size.1 as u64 * bpp);
        let normals = self.normals.as_ref().map_or(0, |(t, _)| t.size.0 as u64 * t.size.1 as u64 * 4);
        normals + px(&self.lightmap, 8) + px(&self.scene, 4) + px(&self.half_a, 8) + px(&self.half_b, 8)
    }

    fn target(&self, device: &wgpu::Device, label: &str, format: wgpu::TextureFormat, w: u32, h: u32) -> Target {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.tex_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) }],
        });
        Target { _tex: tex, view, bind, size: (w, h) }
    }

    fn uniforms(&self, device: &wgpu::Device, dir: &wgpu::Buffer, bloom: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fx2d uniforms"),
            layout: &self.uni_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.post_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: dir.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(bloom) },
            ],
        })
    }

    /// Size the targets for a `w` x `h` frame and upload this frame's lights and settings.
    /// `mapped`: something in the lit world has a normal map.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare(&mut self, device: &wgpu::Device, belt: &mut wgpu::util::StagingBelt, enc: &mut wgpu::CommandEncoder, frame: &crate::sprite::Frame, w: u32, h: u32, mapped: bool) {
        let write = |belt: &mut wgpu::util::StagingBelt, enc: &mut wgpu::CommandEncoder, buf: &wgpu::Buffer, bytes: &[u8]| {
            if let Some(size) = wgpu::BufferSize::new(bytes.len() as u64) {
                belt.write_buffer(enc, buf, 0, size).copy_from_slice(bytes);
            }
        };
        let lights = &frame.lights;
        self.note_off(!lights.enabled, !frame.post.enabled);
        if lights.enabled {
            let s = lights.scale.clamp(0.1, 1.0);
            let (lw, lh) = (((w as f32 * s) as u32).max(1), ((h as f32 * s) as u32).max(1));
            if self.lightmap.as_ref().is_none_or(|t| t.size != (lw, lh)) {
                self.lightmap = Some(self.target(device, "light map", LIGHT_FORMAT, lw, lh));
                let st = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("light stencil"),
                    size: wgpu::Extent3d { width: lw, height: lh, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Stencil8,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                });
                self.stencil = Some((st.create_view(&Default::default()), (lw, lh)));
            }
            self.relief_on = mapped && lights.relief > 0.0;
            if self.relief_on {
                if self.normals.as_ref().is_none_or(|(t, _)| t.size != (lw, lh)) {
                    let t = self.target(device, "surface normals", NORMAL_FORMAT, lw, lh);
                    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("light relief"),
                        layout: &self.relief_layout,
                        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&t.view) }, wgpu::BindGroupEntry { binding: 1, resource: self.relief_buf.as_entire_binding() }],
                    });
                    self.normals = Some((t, bind));
                }
                write(belt, enc, &self.relief_buf, bytemuck::cast_slice(&[lights.relief, lights.height.max(1e-3), 0.0, 0.0]));
            }
            self.light_data.clear();
            self.light_data.extend(lights.lights.iter().take(MAX_LIGHTS).map(LightGpu::from));
            let gl = &self.light_data;
            if gl.len() as u64 > self.lights_cap {
                self.lights_cap = (gl.len() as u64).next_power_of_two();
                self.lights_buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("lights2d"), size: self.lights_cap * std::mem::size_of::<LightGpu>() as u64, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            }
            write(belt, enc, &self.lights_buf, bytemuck::cast_slice(gl));
            self.shadow_verts.clear();
            self.ranges.clear();
            for l in lights.lights.iter().take(MAX_LIGHTS) {
                let start = self.shadow_verts.len() as u32;
                let n = if l.shadows { shadow_quads(l, &lights.occluders, &mut self.shadow_verts) } else { 0 };
                self.ranges.push((start, start + n));
            }
            self.sight_ranges.clear();
            if let Some(s) = &lights.sight {
                for eye in s.eyes() {
                    let start = self.shadow_verts.len() as u32;
                    let n = shadow_quads(&Light2D::point(eye, s.range, [1.0; 3], 1.0), &lights.occluders, &mut self.shadow_verts);
                    self.sight_ranges.push((start, start + n));
                }
            }
            let nv = self.shadow_verts.len() as u64;
            if nv > self.shadow_cap {
                self.shadow_cap = nv.next_power_of_two();
                self.shadow_buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("shadows2d"), size: self.shadow_cap * 8, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            }
            write(belt, enc, &self.shadow_buf, bytemuck::cast_slice(&self.shadow_verts));
        }
        let post = &frame.post;
        if post.enabled {
            if self.scene.as_ref().is_none_or(|t| t.size != (w, h)) {
                let format = self.composite_format;
                self.scene = Some(self.target(device, "post2d scene", format, w, h));
            }
            let (hw, hh) = ((w / 2).max(1), (h / 2).max(1));
            // Bloom targets only while bloom is on (1x1 stand-ins keep the composite's
            // bindings valid otherwise); freed a second after it goes off.
            self.bloom_off = if post.bloom > 0.0 { 0 } else { self.bloom_off.saturating_add(1) };
            let want = if post.bloom > 0.0 { (hw, hh) } else if self.half_a.is_some() && self.bloom_off <= RELEASE_AFTER { self.half_a.as_ref().map_or((1, 1), |t| t.size) } else { (1, 1) };
            if self.half_a.as_ref().is_none_or(|t| t.size != want) {
                let (hw, hh) = want;
                self.half_a = Some(self.target(device, "bloom a", BLOOM_FORMAT, hw, hh));
                self.half_b = Some(self.target(device, "bloom b", BLOOM_FORMAT, hw, hh));
                let a = &self.half_a.as_ref().expect("made").view;
                let b = &self.half_b.as_ref().expect("made").view;
                self.uni_a = Some(self.uniforms(device, &self.dir_h, a));
                self.uni_b = Some(self.uniforms(device, &self.dir_v, b));
            }
            write(belt, enc, &self.post_buf, bytemuck::bytes_of(&PostGpu::from(post, w, h)));
            // Radius 1 spreads about 2% of the height over the nine taps (two passes).
            let step = post.bloom_radius.max(0.0) * 0.02 * hh as f32 / 4.0;
            write(belt, enc, &self.dir_h, bytemuck::cast_slice(&[step / hw as f32, 0.0, 0.0, 0.0]));
            write(belt, enc, &self.dir_v, bytemuck::cast_slice(&[0.0, step / hh as f32, 0.0, 0.0]));
        }
    }

    /// The pass that draws the lit world's surfaces for `light_relief`, when this frame needs
    /// it (the renderer fills it: it has the textures). Also the target's size over the frame's.
    pub(crate) fn normal_pass<'e>(&self, enc: &'e mut wgpu::CommandEncoder) -> Option<(wgpu::RenderPass<'e>, (u32, u32))> {
        let (t, _) = self.normals.as_ref().filter(|_| self.relief_on)?;
        let mid = 128.0 / 255.0;
        let pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("surface normals"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &t.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: mid, g: mid, b: 0.0, a: 1.0 }), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        Some((pass, t.size))
    }

    /// Render the light map: ambient, then each light added where its shadows aren't, then
    /// what the eye can't see darkened.
    pub(crate) fn encode_lights(&self, enc: &mut wgpu::CommandEncoder, frame: &crate::sprite::Frame, world_bind: &wgpu::BindGroup) {
        let (Some(lm), Some((stencil, _))) = (self.lightmap.as_ref(), self.stencil.as_ref()) else { return };
        let a = frame.lights.ambient;
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("light map"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &lm.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: a[0] as f64, g: a[1] as f64, b: a[2] as f64, a: 1.0 }), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: stencil, depth_ops: None, stencil_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0), store: wgpu::StoreOp::Discard }) }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, world_bind, &[]);
        for (i, &(s0, s1)) in self.ranges.iter().enumerate() {
            pass.set_stencil_reference(i as u32 + 1);
            if s1 > s0 {
                pass.set_pipeline(&self.shadow);
                pass.set_vertex_buffer(0, self.shadow_buf.slice(..));
                pass.draw(s0..s1, 0..1);
            }
            match self.normals.as_ref().filter(|_| self.relief_on) {
                Some((_, bind)) => {
                    pass.set_pipeline(&self.light_relief);
                    pass.set_bind_group(1, bind, &[]);
                }
                None => pass.set_pipeline(&self.light),
            }
            pass.set_vertex_buffer(0, self.lights_buf.slice(..));
            pass.draw(0..4, i as u32..i as u32 + 1);
        }
        drop(pass);
        let Some(s) = frame.lights.sight.as_ref().filter(|_| self.sight_ranges.iter().any(|r| r.1 > r.0)) else { return };
        // A pass of its own, for a clean stencil: the lights may have used all 255 marks.
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("line of sight"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &lm.view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: stencil, depth_ops: None, stencil_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0), store: wgpu::StoreOp::Discard }) }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        // Each eye takes its share, so hidden from all of them is `dim`.
        let share = s.dim.clamp(0.02, 1.0).powf(1.0 / s.samples() as f32) as f64;
        pass.set_blend_constant(wgpu::Color { r: share, g: share, b: share, a: 1.0 });
        pass.set_bind_group(0, world_bind, &[]);
        for (i, &(s0, s1)) in self.sight_ranges.iter().enumerate().filter(|(_, r)| r.1 > r.0) {
            pass.set_stencil_reference(i as u32 + 1);
            pass.set_pipeline(&self.shadow);
            pass.set_vertex_buffer(0, self.shadow_buf.slice(..));
            pass.draw(s0..s1, 0..1);
            pass.set_pipeline(&self.unseen);
            pass.draw(0..3, 0..1);
        }
    }

    /// Multiply the world drawn so far by the light map (in the pass drawing it).
    pub(crate) fn draw_light_composite(&self, pass: &mut wgpu::RenderPass) {
        let Some(lm) = self.lightmap.as_ref() else { return };
        pass.set_bind_group(0, &lm.bind, &[]);
        pass.set_pipeline(&self.light_mul);
        pass.draw(0..3, 0..1);
        pass.set_pipeline(&self.light_over);
        pass.draw(0..3, 0..1);
    }

    /// Where the world is drawn when post-processing is on.
    pub(crate) fn scene_view(&self) -> Option<&wgpu::TextureView> {
        self.scene.as_ref().map(|t| &t.view)
    }

    /// Bloom passes (bright parts at half size, blurred across then down).
    pub(crate) fn encode_bloom(&self, enc: &mut wgpu::CommandEncoder, frame: &crate::sprite::Frame) {
        let (Some(scene), Some(a), Some(b), Some(ua), Some(ub)) = (self.scene.as_ref(), self.half_a.as_ref(), self.half_b.as_ref(), self.uni_a.as_ref(), self.uni_b.as_ref()) else { return };
        if frame.post.bloom <= 0.0 {
            return;
        }
        let run = |enc: &mut wgpu::CommandEncoder, target: &Target, pipe: &wgpu::RenderPipeline, src: &wgpu::BindGroup, uni: &wgpu::BindGroup| {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bloom"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &target.view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, src, &[]);
            pass.set_bind_group(1, uni, &[]);
            pass.draw(0..3, 0..1);
        };
        run(enc, a, &self.bright, &scene.bind, ub);
        run(enc, b, &self.blur, &a.bind, ua);
        run(enc, a, &self.blur, &b.bind, ub);
    }

    /// Draw the processed world into the pass on the screen.
    pub(crate) fn draw_composite(&self, pass: &mut wgpu::RenderPass, frame: &crate::sprite::Frame) {
        let (Some(scene), Some(ua)) = (self.scene.as_ref(), self.uni_a.as_ref()) else { return };
        // Without bloom, `half_a` is stale but its strength is 0.
        let _ = frame;
        pass.set_pipeline(&self.composite);
        pass.set_bind_group(0, &scene.bind, &[]);
        pass.set_bind_group(1, ua, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_validates() {
        for src in [SHADER.to_string(), format!("{NORMAL_SHADER}{NORMAL_MAPPED}"), format!("{NORMAL_SHADER}{NORMAL_FLAT}")] {
            let module = naga::front::wgsl::parse_str(&src).expect("WGSL parses");
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).expect("WGSL validates");
        }
    }

    /// Inside any of the triangles in `v`.
    fn shaded(v: &[[f32; 2]], p: V2) -> bool {
        v.chunks(3).any(|t| {
            let [a, b, c] = [t[0], t[1], t[2]].map(|q| V2::new(q[0], q[1]));
            let s = |u: V2, w: V2| (w - u).cross(p - u);
            let (d1, d2, d3) = (s(a, b), s(b, c), s(c, a));
            !((d1 < 0.0 || d2 < 0.0 || d3 < 0.0) && (d1 > 0.0 || d2 > 0.0 || d3 > 0.0))
        })
    }

    #[test]
    fn a_light_beside_a_long_wall_is_shaded_out_to_its_radius() {
        // A torch 5 units from a wall longer than its radius: everything behind the wall
        // and inside the radius is in shadow.
        let l = Light2D::point(V2::new(0.0, 0.0), 300.0, [1.0; 3], 1.0);
        let mut v = Vec::new();
        shadow_quads(&l, &[[V2::new(-100.0, 5.0), V2::new(100.0, 5.0)]], &mut v);
        for p in [V2::new(0.0, 290.0), V2::new(200.0, 200.0), V2::new(-200.0, 200.0), V2::new(0.0, 60.0), V2::new(90.0, 280.0)] {
            assert!(shaded(&v, p), "{p:?} should be in shadow");
        }
        for p in [V2::new(0.0, -100.0), V2::new(200.0, 0.0), V2::new(250.0, 4.0)] {
            assert!(!shaded(&v, p), "{p:?} should be lit");
        }
    }

    #[test]
    fn shadows_skip_far_occluders_and_extrude_away() {
        let l = Light2D::point(V2::new(0.0, 0.0), 100.0, [1.0; 3], 1.0);
        let mut v = Vec::new();
        let occ = [[V2::new(50.0, -10.0), V2::new(50.0, 10.0)], [V2::new(500.0, 0.0), V2::new(500.0, 10.0)]];
        assert_eq!(shadow_quads(&l, &occ, &mut v), 9, "the far segment casts nothing");
        // The far edge lies beyond the light, on the other side of the segment.
        assert!(v.iter().all(|p| p[0] >= 50.0 - 1e-3));
        assert!(v.iter().any(|p| p[0] > 150.0));
        let mut lights = Lights2D::default();
        lights.occluder_rect(Rect::new(0.0, 0.0, 10.0, 10.0));
        lights.occluder_poly(&[V2::new(0.0, 0.0), V2::new(1.0, 0.0), V2::new(0.0, 1.0)]);
        assert_eq!(lights.occluders.len(), 7);
        for _ in 0..300 {
            lights.add(l);
        }
        assert_eq!(lights.lights.len(), MAX_LIGHTS);
        lights.reset();
        assert!(lights.lights.is_empty() && lights.occluders.is_empty());
    }
}
