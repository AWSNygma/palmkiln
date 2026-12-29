//! 3D scene (feature `3d`): instanced vertex-coloured meshes lit by one sun with a shadow
//! map, plus camera-facing billboard effects (dust, smoke, fire, tracers, beams).
//!
//! Each frame the game fills [`Frame::scene`](crate::sprite::Frame): a camera, the light,
//! mesh instances and effects, and sets `enabled`. The renderer culls instances against
//! the view and the sun's shadow area, sorts them by mesh and issues one instanced draw per
//! mesh, first into the shadow map and then into a multisampled HDR target. The HDR image
//! is tone-mapped as the first draw of the main pass, so the terrain and sprite layers
//! (the HUD) draw on top in the same pass.
//!
//! Taken from Dustline's engine (`dl_engine::gfx3d`) with the same vertex, instance,
//! effect and uniform layouts and the same shader bindings, so its shaders drop in through
//! [`Scene3DConfig`]. Changes: uploads go through the renderer's staging belt, instances
//! outside the view or the shadow area are skipped, the shadow map size, MSAA and HDR
//! format are settings (2048, 4x, 32-bit HDR by default), nothing is allocated until a
//! game uses 3D, the finish pass is merged into the main pass, and depth is kept only
//! when the finish shader reads it.

use crate::mesh::{MeshData, Vertex3};
use bytemuck::{Pod, Zeroable};
use glam::camera::rh::{proj::directx, view::look_at_mat4};
use glam::{Mat4, Vec3, Vec4};
use wgpu::util::DeviceExt;

const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
pub const DEFAULT_SHADOW_SIZE: u32 = 2048;
const SCENE_SHADER: &str = include_str!("scene.wgsl");
const FINISH_SHADER: &str = include_str!("finish.wgsl");
/// The bloom chain's passes are the PBR renderer's (`fs_down_first`, `fs_down`, `fs_up`).
const BLOOM_SHADER: &str = include_str!("pbr_post.wgsl");
/// Tallest level of the bloom chain.
const BLOOM_HEIGHT: u32 = 512;
/// Game-defined `vec4`s in the scene uniform (`Scene::params`).
pub const SCENE_PARAMS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MeshId(pub u32);

/// A static instance group: many instances of one mesh kept on the GPU
/// (`Renderer::create_instance_group`) and drawn each frame with `Scene::draw_group`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GroupId(pub u32);

/// Instances per culling cluster in an instance group.
const CLUSTER: usize = 64;
/// Scenes with at least this many `Scene::draw` instances are culled on several threads.
const PARALLEL_CULL: usize = 16 * 1024;

/// Tint for `Scene::draw` that leaves a mesh's colours alone (alpha is the flash).
pub const PLAIN: [f32; 4] = [1.0, 1.0, 1.0, 0.0];

/// One mesh instance: model matrix (columns) and tint. `tint.rgb` multiplies the vertex
/// colours; `tint.a` flashes the mesh toward white (hit feedback).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Instance {
    pub model: [[f32; 4]; 4],
    pub tint: [f32; 4],
}

/// A billboard capsule from `a` to `b` with radius `width`, facing the camera. `a == b`
/// gives a round puff. `soft` 0..1 is how much of the radius fades out. `color` is
/// premultiplied sRGB; alpha 0 with non-zero RGB is additive. `cloud`: negative is a
/// capsule (below -1.5 it lies on the ground), otherwise a lit noisy puff with that seed.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Fx {
    pub a: [f32; 3],
    pub width: f32,
    pub b: [f32; 3],
    pub soft: f32,
    pub color: [f32; 4],
    pub cloud: f32,
}

/// The scene uniform (group 0, binding 0 in the shaders).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Globals {
    view_proj: [[f32; 4]; 4],
    light_vp: [[f32; 4]; 4],
    cam_pos: [f32; 4],
    cam_right: [f32; 4],
    cam_up: [f32; 4],
    sun_dir: [f32; 4],
    sun_col: [f32; 4],
    sky: [f32; 4],
    ground: [f32; 4],
    haze_col: [f32; 4],
    haze: [f32; 4],
    shadow: [f32; 4],
    projection: [f32; 4],
    // Everything above is Dustline's layout; additions go at the end, so a shader that
    // declares only the fields it knows keeps working.
    /// Mirror plane height, 1 while drawing the reflection, 1 / target width and height.
    mirror: [f32; 4],
    /// Bloom intensity (0 when off), unused.
    bloom: [f32; 4],
    params: [[f32; 4]; SCENE_PARAMS],
}

/// Bloom for the 3D scene (`Scene::bloom`): light brighter than `threshold` spreads over its
/// surroundings before tone mapping. Off (`intensity` 0) by default; off costs nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneBloom {
    /// How much of the blurred light is added to the picture (0 off, 0.3 soft, 1 strong).
    pub intensity: f32,
    /// Linear radiance where bloom starts (1 is about white on screen).
    pub threshold: f32,
    /// Width of the soft start below the threshold, 0..1 of it.
    pub knee: f32,
    /// How much of each wider blur is mixed into the next, 0 (tight halo) to 1 (wide haze).
    pub spread: f32,
}

impl Default for SceneBloom {
    fn default() -> SceneBloom {
        SceneBloom { intensity: 0.0, threshold: 1.0, knee: 0.5, spread: 0.6 }
    }
}

/// A flat mirror (`Scene::mirror`): the scene is drawn a second time as seen in the plane
/// y = `height`, into a texture the scene shader reads (`mirror_tex`), for wet streets,
/// polished floors and still water. Costs the scene's draws again at `scale` resolution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mirror {
    pub height: f32,
    /// Resolution relative to the scene, 0.1..=1.
    pub scale: f32,
}

impl Mirror {
    pub fn at(height: f32) -> Mirror {
        Mirror { height, scale: 0.5 }
    }

    /// Reflects world positions in the plane.
    fn matrix(&self) -> Mat4 {
        Mat4::from_translation(Vec3::Y * (2.0 * self.height)) * Mat4::from_scale(Vec3::new(1.0, -1.0, 1.0))
    }
}

/// Precision of the scene's colour buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hdr {
    /// 32-bit `Rg11b10Ufloat` where the GPU can render and blend it (every Apple GPU),
    /// else `Rgba16Float`. Half the memory traffic of `Half`; no alpha, no negatives.
    Compact,
    /// 64-bit `Rgba16Float`.
    Half,
}

/// 3D renderer settings (`Renderer::configure_3d`). The defaults suit a phone.
#[derive(Clone, Copy, Debug)]
pub struct Scene3DConfig {
    /// WGSL replacing `scene.wgsl` (same entry points, vertex inputs and bindings).
    pub scene_shader: Option<&'static str>,
    /// WGSL replacing `finish.wgsl`.
    pub finish_shader: Option<&'static str>,
    /// Bind the scene depth to the finish shader (binding 2; multisampled when `msaa` > 1).
    /// Costs storing depth every frame; leave off unless the finish reads it.
    pub finish_reads_depth: bool,
    /// Shadow map width and height in texels.
    pub shadow_size: u32,
    /// Samples per pixel: 1 or 4.
    pub msaa: u32,
    pub hdr: Hdr,
}

impl Default for Scene3DConfig {
    fn default() -> Self {
        Scene3DConfig { scene_shader: None, finish_shader: None, finish_reads_depth: false, shadow_size: DEFAULT_SHADOW_SIZE, msaa: 4, hdr: Hdr::Compact }
    }
}

/// The 3D part of a frame. Leave `enabled` false for screens that are pure 2D.
pub struct Scene {
    pub enabled: bool,
    pub clear: [f64; 4],
    pub view_proj: Mat4,
    pub cam_pos: Vec3,
    pub cam_right: Vec3,
    pub cam_up: Vec3,
    /// Near and far clip distances `look` used.
    pub near: f32,
    pub far: f32,
    /// Unit vector pointing toward the sun.
    pub sun_dir: Vec3,
    /// Linear colours of the sun and of the sky and ground halves of the ambient light.
    pub sun_color: Vec3,
    pub sky: Vec3,
    pub ground: Vec3,
    /// Area the shadow map covers: a square of half-size `shadow_radius`.
    pub shadow_center: Vec3,
    pub shadow_radius: f32,
    /// 0 turns shadows off (and skips the shadow pass).
    pub shadow_strength: f32,
    /// Seconds, for animated materials in custom shaders.
    pub time: f32,
    /// Ground-plane haze: fades to `haze_color` (sRGB) between `haze_near` and `haze_far`
    /// from `haze_center`, scaled by `haze_amount`.
    pub haze_color: Vec3,
    pub haze_center: Vec3,
    pub haze_near: f32,
    pub haze_far: f32,
    pub haze_amount: f32,
    /// Glow around bright things (default off).
    pub bloom: SceneBloom,
    /// A reflecting ground plane (default none).
    pub mirror: Option<Mirror>,
    /// Values for a game's own shaders (`g.params` in the scene and finish shaders).
    pub params: [[f32; 4]; SCENE_PARAMS],
    items: Vec<(MeshId, Instance)>,
    groups: Vec<GroupId>,
    pub fx: Vec<Fx>,
    /// Effects drawn after `fx` without depth testing (always on top).
    pub fx_top: Vec<Fx>,
}

impl Default for Scene {
    fn default() -> Self {
        Scene {
            enabled: false,
            clear: [0.0, 0.0, 0.0, 1.0],
            view_proj: Mat4::IDENTITY,
            cam_pos: Vec3::ZERO,
            cam_right: Vec3::X,
            cam_up: Vec3::Y,
            near: 0.5,
            far: 400.0,
            sun_dir: Vec3::new(0.3, 0.9, 0.3).normalize(),
            sun_color: Vec3::splat(0.8),
            sky: Vec3::splat(0.5),
            ground: Vec3::splat(0.3),
            shadow_center: Vec3::ZERO,
            shadow_radius: 30.0,
            shadow_strength: 1.0,
            time: 0.0,
            haze_color: Vec3::splat(0.8),
            haze_center: Vec3::ZERO,
            haze_near: 1.0e5,
            haze_far: 2.0e5,
            haze_amount: 0.0,
            bloom: SceneBloom::default(),
            mirror: None,
            params: [[0.0; 4]; SCENE_PARAMS],
            items: Vec::with_capacity(4096),
            groups: Vec::new(),
            fx: Vec::with_capacity(4096),
            fx_top: Vec::with_capacity(256),
        }
    }
}

impl Scene {
    pub fn reset(&mut self) {
        self.enabled = false;
        self.items.clear();
        self.groups.clear();
        self.fx.clear();
        self.fx_top.clear();
    }

    /// Perspective camera looking from `eye` at `target` (clip range 0.5 to 400).
    pub fn look(&mut self, eye: Vec3, target: Vec3, fov_y: f32, aspect: f32) {
        self.look_range(eye, target, fov_y, aspect, 0.5, 400.0);
    }

    /// `look` with its own near and far clip distances.
    pub fn look_range(&mut self, eye: Vec3, target: Vec3, fov_y: f32, aspect: f32, near: f32, far: f32) {
        let fwd = (target - eye).normalize_or(Vec3::NEG_Z);
        // Straight up or down, Y is no guide to which way is up on screen.
        let up = if fwd.y.abs() > 0.9999 { Vec3::Z } else { Vec3::Y };
        let view = look_at_mat4(eye, if target == eye { eye + fwd } else { target }, up);
        let proj = directx::perspective(fov_y, aspect.max(0.01), near, far);
        self.view_proj = proj * view;
        self.cam_pos = eye;
        self.near = near;
        self.far = far;
        self.cam_right = fwd.cross(up).normalize();
        self.cam_up = self.cam_right.cross(fwd).normalize();
    }

    #[inline]
    pub fn draw(&mut self, mesh: MeshId, model: Mat4, tint: [f32; 4]) {
        self.items.push((mesh, Instance { model: model.to_cols_array_2d(), tint }));
    }

    /// Draw a static instance group this frame. Its instances are already on the GPU;
    /// only the clusters inside the view (and the shadow area) are drawn.
    #[inline]
    pub fn draw_group(&mut self, group: GroupId) {
        self.groups.push(group);
    }

    /// Mesh instances drawn this frame with `draw` (not counting groups).
    pub fn instances(&self) -> usize {
        self.items.len()
    }

    #[inline]
    pub fn puff(&mut self, p: Vec3, r: f32, soft: f32, color: [f32; 4]) {
        self.fx.push(Fx { a: p.into(), width: r, b: p.into(), soft, color, cloud: -1.0 });
    }

    #[inline]
    pub fn line(&mut self, a: Vec3, b: Vec3, width: f32, soft: f32, color: [f32; 4]) {
        self.fx.push(Fx { a: a.into(), width, b: b.into(), soft, color, cloud: -1.0 });
    }

    /// A translucent stroke on the ground (skid marks, contact shadows).
    pub fn ground_stroke(&mut self, a: Vec3, b: Vec3, width: f32, soft: f32, color: [f32; 4]) {
        self.fx.push(Fx { a: a.into(), b: b.into(), width, soft, color, cloud: -2.0 });
    }

    /// Soft, ground-aligned darkening under an object.
    pub fn contact(&mut self, a: Vec3, b: Vec3, width: f32, opacity: f32) {
        self.ground_stroke(a, b, width, 0.93, [0.025 * opacity, 0.032 * opacity, 0.04 * opacity, opacity]);
    }

    /// A lit, noisy puff of smoke or dust; `seed` (0 or more) varies its shape.
    pub fn plume(&mut self, p: Vec3, radius: f32, seed: f32, color: [f32; 4]) {
        self.fx.push(Fx { a: p.into(), b: p.into(), width: radius, soft: 1.0, color, cloud: seed });
    }

    /// Project a world point to pixel coordinates on a `w` x `h` target. `None` when
    /// behind the camera.
    pub fn to_screen(&self, p: Vec3, w: f32, h: f32) -> Option<(f32, f32)> {
        let c = self.view_proj * p.extend(1.0);
        if c.w <= 1e-4 {
            return None;
        }
        let n = c / c.w;
        Some(((n.x * 0.5 + 0.5) * w, (0.5 - n.y * 0.5) * h))
    }

    /// Ray from a pixel into the world: (origin, unit direction).
    pub fn screen_ray(&self, x: f32, y: f32, w: f32, h: f32) -> (Vec3, Vec3) {
        let inv = self.view_proj.inverse();
        let nx = x / w * 2.0 - 1.0;
        let ny = 1.0 - y / h * 2.0;
        let a = inv.project_point3(Vec3::new(nx, ny, 0.0));
        let b = inv.project_point3(Vec3::new(nx, ny, 1.0));
        (a, (b - a).normalize())
    }

    /// Where a pixel's ray meets the ground plane y = `height`.
    pub fn screen_to_ground(&self, x: f32, y: f32, w: f32, h: f32, height: f32) -> Option<Vec3> {
        let (o, d) = self.screen_ray(x, y, w, h);
        if d.y.abs() < 1e-5 {
            return None;
        }
        let t = (height - o.y) / d.y;
        (t > 0.0).then(|| o + d * t)
    }

    fn light_view_proj(&self, shadow_size: u32) -> Mat4 {
        let c = self.shadow_center;
        let up = if self.sun_dir.y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };
        let r = self.shadow_radius;
        // Align the shadow camera to its texel grid, or fine edges shimmer when the camera
        // moves by less than one shadow texel.
        let axis_x = up.cross(self.sun_dir).normalize();
        let axis_y = self.sun_dir.cross(axis_x).normalize();
        let texel = 2.0 * r / shadow_size as f32;
        let snap = |axis: Vec3| {
            let v = c.dot(axis);
            axis * ((v / texel).round() * texel - v)
        };
        let c = c + snap(axis_x) + snap(axis_y);
        let light_view = look_at_mat4(c + self.sun_dir * 150.0, c, up);
        let light_proj = directx::orthographic(-r, r, -r, r, 1.0, 300.0);
        light_proj * light_view
    }

    /// The uniform for drawing the scene as seen in `m`: the world reflected under the
    /// camera. Billboards and highlights face the reflected camera.
    fn mirrored_globals(&self, shadow_size: u32, m: Mirror, w: u32, h: u32) -> Globals {
        let r = m.matrix();
        let v4 = |v: Vec3, w: f32| [v.x, v.y, v.z, w];
        Globals {
            view_proj: (self.view_proj * r).to_cols_array_2d(),
            cam_pos: v4(r.transform_point3(self.cam_pos), 1.0),
            cam_right: v4(r.transform_vector3(self.cam_right), 0.0),
            cam_up: v4(r.transform_vector3(self.cam_up), 0.0),
            mirror: [m.height, 1.0, 1.0 / w as f32, 1.0 / h as f32],
            ..self.globals(shadow_size, w, h)
        }
    }

    fn globals(&self, shadow_size: u32, w: u32, h: u32) -> Globals {
        let v4 = |v: Vec3, w: f32| [v.x, v.y, v.z, w];
        Globals {
            view_proj: self.view_proj.to_cols_array_2d(),
            light_vp: self.light_view_proj(shadow_size).to_cols_array_2d(),
            cam_pos: v4(self.cam_pos, 1.0),
            cam_right: v4(self.cam_right, 0.0),
            cam_up: v4(self.cam_up, 0.0),
            sun_dir: v4(self.sun_dir.normalize(), 0.0),
            sun_col: v4(self.sun_color, 0.0),
            sky: v4(self.sky, 0.0),
            ground: v4(self.ground, 0.0),
            haze_col: v4(self.haze_color, self.haze_amount),
            haze: [self.haze_center.x, self.haze_center.z, self.haze_near, self.haze_far],
            shadow: [1.0 / shadow_size as f32, 0.00017, self.shadow_strength, self.time],
            projection: [
                self.view_proj.row(0).truncate().length().recip(),
                self.view_proj.row(1).truncate().length().recip(),
                self.near,
                self.far,
            ],
            mirror: [self.mirror.map_or(0.0, |m| m.height), 0.0, 1.0 / w as f32, 1.0 / h as f32],
            bloom: [self.bloom.intensity.max(0.0), 0.0, 0.0, 0.0],
            params: self.params,
        }
    }
}

/// The six planes of a clip-space frustum (DirectX depth 0..1), normalised, pointing in.
fn frustum(m: Mat4) -> [Vec4; 6] {
    let (r0, r1, r2, r3) = (m.row(0), m.row(1), m.row(2), m.row(3));
    [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2].map(|p| p / p.truncate().length().max(1e-20))
}

#[inline]
fn sphere_outside(planes: &[Vec4; 6], c: Vec3, r: f32) -> bool {
    planes.iter().any(|p| p.truncate().dot(c) + p.w < -r)
}

struct GpuMesh {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    index: wgpu::IndexFormat,
    count: u32,
    /// Drawn into the shadow map. Flat ground only receives shadows.
    casts_shadow: bool,
    /// Model-space bounding sphere; `None` never culls.
    bounds: Option<(Vec3, f32)>,
    /// Simpler meshes by screen size, largest size first (`Renderer::set_mesh_lods`).
    lods: Vec<(f32, Option<MeshId>)>,
}

impl GpuMesh {
    /// The mesh to draw for a bounding sphere `size` (diameter over screen height):
    /// this one, a LOD, or none.
    #[inline]
    fn pick(&self, me: MeshId, size: f32) -> Option<MeshId> {
        pick_lod(&self.lods, me, size)
    }
}

#[inline]
fn pick_lod(lods: &[(f32, Option<MeshId>)], me: MeshId, size: f32) -> Option<MeshId> {
    let mut out = Some(me);
    for &(below, lod) in lods {
        if size >= below {
            break;
        }
        out = lod;
    }
    out
}

/// A run of instances in a group with one bounding sphere around them all.
struct Cluster {
    start: u32,
    end: u32,
    center: Vec3,
    /// Negative: never culled (the mesh has no bounds).
    radius: f32,
    /// Largest instance bounding radius in the cluster, for LOD choice.
    inst_radius: f32,
}

struct GpuGroup {
    mesh: MeshId,
    buf: wgpu::Buffer,
    clusters: Vec<Cluster>,
}

struct Targets {
    /// Size the scene renders at (`scale` x the drawable).
    sw: u32,
    sh: u32,
    /// MSAA colour (transient); `None` with `msaa` 1, which draws into `resolve`.
    color: Option<wgpu::TextureView>,
    depth: wgpu::TextureView,
    resolve: wgpu::TextureView,
    finish: wgpu::BindGroup,
    bloom: Option<BloomTargets>,
    mirror: Option<MirrorTargets>,
}

struct BloomTargets {
    /// The chain's levels, largest first.
    mips: Vec<wgpu::TextureView>,
    /// What each level is made from: the scene, then the level above.
    down: Vec<wgpu::BindGroup>,
    /// Each level as the source of the one above.
    up: Vec<wgpu::BindGroup>,
}

struct MirrorTargets {
    w: u32,
    h: u32,
    scale: f32,
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
}

/// Bloom's pipelines and settings buffer, made when a scene first uses bloom.
struct BloomPipes {
    layout: wgpu::BindGroupLayout,
    down_first: wgpu::RenderPipeline,
    down: wgpu::RenderPipeline,
    up: wgpu::RenderPipeline,
    settings: wgpu::Buffer,
}

/// The reflection's pipelines and uniform, made when a scene first uses a mirror.
struct MirrorPipes {
    main: wgpu::RenderPipeline,
    fx: wgpu::RenderPipeline,
    globals: wgpu::Buffer,
    bind: wgpu::BindGroup,
}

struct Pipes {
    main: wgpu::RenderPipeline,
    shadow: wgpu::RenderPipeline,
    fx: wgpu::RenderPipeline,
    fx_top: wgpu::RenderPipeline,
    finish: wgpu::RenderPipeline,
    finish_layout: wgpu::BindGroupLayout,
}

/// What `prepare` put in the buffers this frame.
#[derive(Default)]
struct Prepared {
    main: u32,
    shadow: u32,
    /// Group instances in visible clusters.
    group_main: u32,
    group_shadow: u32,
    fx: u32,
    fx_top: u32,
    shadows: bool,
    /// Bloom's `spread` when it is on.
    bloom: Option<f32>,
    mirror: bool,
}

pub(crate) struct Renderer3D {
    cfg: Scene3DConfig,
    hdr: wgpu::TextureFormat,
    meshes: Vec<Option<GpuMesh>>,
    globals: wgpu::Buffer,
    main_layout: wgpu::BindGroupLayout,
    main_bind: wgpu::BindGroup,
    /// `main_bind` with the reflection, for frames that have a mirror.
    reflecting_bind: Option<wgpu::BindGroup>,
    shadow_bind: wgpu::BindGroup,
    pipes: Pipes,
    shadow_tex: wgpu::Texture,
    shadow_view: wgpu::TextureView,
    shadow_samp: wgpu::Sampler,
    repeat: wgpu::Sampler,
    finish_samp: wgpu::Sampler,
    layers: [wgpu::Texture; 2],
    /// 1x1 black: the reflection when there is none, and the bloom when it is off.
    black: wgpu::TextureView,
    bloom: Option<BloomPipes>,
    mirror: Option<MirrorPipes>,
    instances: wgpu::Buffer,
    inst_cap: u64,
    fx_buf: wgpu::Buffer,
    fx_cap: u64,
    targets: Option<Targets>,
    /// Scratch: per-instance visibility (bit 0 view, bit 1 shadow), per-mesh counts and
    /// offsets, the visible lists and their draw ranges.
    vis: Vec<u32>,
    counts: Vec<[u32; 2]>,
    main_list: Vec<Instance>,
    shadow_list: Vec<Instance>,
    main_ranges: Vec<(MeshId, u32, u32)>,
    shadow_ranges: Vec<(MeshId, u32, u32)>,
    groups: Vec<Option<GpuGroup>>,
    /// Visible instance ranges of groups this frame: (group, start, end).
    main_group_ranges: Vec<(GroupId, MeshId, u32, u32)>,
    shadow_group_ranges: Vec<(GroupId, MeshId, u32, u32)>,
    prepared: Prepared,
    /// Fraction of the drawable's resolution the scene renders at (0.4..=1). Below 1 the
    /// scene is scaled up by the finish draw while the HUD stays sharp.
    pub scale: f32,
}

impl Renderer3D {
    pub(crate) fn new(device: &wgpu::Device, adapter_hdr_compact: bool, format: wgpu::TextureFormat, cfg: Scene3DConfig) -> Renderer3D {
        assert!(cfg.msaa == 1 || cfg.msaa == 4, "msaa must be 1 or 4");
        assert!(cfg.shadow_size.is_power_of_two() && cfg.shadow_size <= device.limits().max_texture_dimension_2d);
        let hdr = if cfg.hdr == Hdr::Compact && adapter_hdr_compact { wgpu::TextureFormat::Rg11b10Ufloat } else { wgpu::TextureFormat::Rgba16Float };
        let uniform_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let array = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2Array,
                multisampled: false,
            },
            count: None,
        };
        let main_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene main"),
            entries: &[
                uniform_entry,
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                array(3),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                array(5),
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let shadow_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("scene shadow"), entries: &[uniform_entry] });
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow map"),
            size: wgpu::Extent3d { width: cfg.shadow_size, height: cfg.shadow_size, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let shadow_view = shadow_tex.create_view(&Default::default());
        let shadow_samp = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let repeat = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene layers"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            min_filter: wgpu::FilterMode::Linear,
            mag_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let finish_samp = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("finish"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        // 1x1 white until a game sets its own layers.
        let layers = [Self::layer_texture(device, 1, 1), Self::layer_texture(device, 1, 1)];
        // wgpu clears new textures to zero.
        let black = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("scene black"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let main_bind = Self::main_bind(device, &main_layout, &globals, &shadow_view, &shadow_samp, &repeat, &layers, &black);
        let shadow_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &shadow_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() }],
        });
        let pipes = Self::pipelines(device, &cfg, hdr, format, &main_layout, &shadow_layout);
        let (inst_cap, fx_cap) = (1024, 1024);
        Renderer3D {
            cfg,
            hdr,
            meshes: Vec::new(),
            globals,
            main_layout,
            main_bind,
            reflecting_bind: None,
            shadow_bind,
            pipes,
            shadow_tex,
            shadow_view,
            shadow_samp,
            repeat,
            finish_samp,
            layers,
            black,
            bloom: None,
            mirror: None,
            instances: Self::buffer(device, inst_cap * std::mem::size_of::<Instance>() as u64, "scene instances"),
            inst_cap,
            fx_buf: Self::buffer(device, fx_cap * std::mem::size_of::<Fx>() as u64, "scene fx"),
            fx_cap,
            targets: None,
            vis: Vec::new(),
            counts: Vec::new(),
            main_list: Vec::new(),
            shadow_list: Vec::new(),
            main_ranges: Vec::new(),
            shadow_ranges: Vec::new(),
            groups: Vec::new(),
            main_group_ranges: Vec::new(),
            shadow_group_ranges: Vec::new(),
            prepared: Prepared::default(),
            scale: 1.0,
        }
    }

    pub(crate) fn hdr_format(&self) -> wgpu::TextureFormat {
        self.hdr
    }

    pub(crate) fn config(&self) -> Scene3DConfig {
        self.cfg
    }

    fn layer_texture(device: &wgpu::Device, size: u32, count: u32) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene layers"),
            size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: count },
            mip_level_count: size.ilog2() + 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn main_bind(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        shadow_view: &wgpu::TextureView,
        shadow_samp: &wgpu::Sampler,
        repeat: &wgpu::Sampler,
        layers: &[wgpu::Texture; 2],
        mirror: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        let array = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        let (a, b) = (array(&layers[0]), array(&layers[1]));
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene main"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(shadow_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(shadow_samp) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&a) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(repeat) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&b) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(mirror) },
            ],
        })
    }

    fn scene_module(device: &wgpu::Device, cfg: &Scene3DConfig) -> wgpu::ShaderModule {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene"),
            source: wgpu::ShaderSource::Wgsl(cfg.scene_shader.unwrap_or(SCENE_SHADER).into()),
        })
    }

    /// Meshes. A reflection turns triangles inside out, so it draws with `front` clockwise.
    fn main_pipeline(device: &wgpu::Device, shader: &wgpu::ShaderModule, layout: &wgpu::BindGroupLayout, hdr: wgpu::TextureFormat, samples: u32, front: wgpu::FrontFace) -> wgpu::RenderPipeline {
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("scene main"), bind_group_layouts: &[Some(layout)], immediate_size: 0 });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene main"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &mesh_buffers() },
            primitive: wgpu::PrimitiveState { cull_mode: Some(wgpu::Face::Back), front_face: front, ..Default::default() },
            depth_stencil: Some(depth_state(true, wgpu::CompareFunction::Less, Default::default())),
            multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: hdr, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    fn fx_pipeline(device: &wgpu::Device, shader: &wgpu::ShaderModule, layout: &wgpu::BindGroupLayout, hdr: wgpu::TextureFormat, samples: u32, compare: wgpu::CompareFunction, label: &str) -> wgpu::RenderPipeline {
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("scene main"), bind_group_layouts: &[Some(layout)], immediate_size: 0 });
        const ATTRS: [wgpu::VertexAttribute; 6] = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32, 2 => Float32x3, 3 => Float32, 4 => Float32x4, 5 => Float32];
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_fx"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<Fx>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &ATTRS })],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: Some(depth_state(false, compare, Default::default())),
            multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_fx"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: hdr, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    fn uniform(device: &wgpu::Device, size: usize, label: &str) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: size as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
    }

    fn make_bloom(device: &wgpu::Device, hdr: wgpu::TextureFormat) -> BloomPipes {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene bloom"),
            entries: &[
                color_texture_entry(0),
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, ..uniform_entry_fragment() },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("scene bloom"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("scene bloom"), source: wgpu::ShaderSource::Wgsl(BLOOM_SHADER.into()) });
        let make = |fs: &str, blend: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene bloom"),
                layout: Some(&pl),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: hdr, blend, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let mix = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Constant, dst_factor: wgpu::BlendFactor::OneMinusConstant, operation: wgpu::BlendOperation::Add };
        BloomPipes {
            down_first: make("fs_down_first", None),
            down: make("fs_down", None),
            up: make("fs_up", Some(wgpu::BlendState { color: mix, alpha: mix })),
            settings: Self::uniform(device, 16, "scene bloom"),
            layout,
        }
    }

    fn make_mirror(&self, device: &wgpu::Device) -> MirrorPipes {
        let shader = Self::scene_module(device, &self.cfg);
        let globals = Self::uniform(device, std::mem::size_of::<Globals>(), "scene mirror globals");
        MirrorPipes {
            main: Self::main_pipeline(device, &shader, &self.main_layout, self.hdr, 1, wgpu::FrontFace::Cw),
            fx: Self::fx_pipeline(device, &shader, &self.main_layout, self.hdr, 1, wgpu::CompareFunction::LessEqual, "scene mirror fx"),
            bind: Self::main_bind(device, &self.main_layout, &globals, &self.shadow_view, &self.shadow_samp, &self.repeat, &self.layers, &self.black),
            globals,
        }
    }

    /// Point the scene's bind groups at the current layers and reflection.
    fn rebind(&mut self, device: &wgpu::Device) {
        let bind = |mirror| Self::main_bind(device, &self.main_layout, &self.globals, &self.shadow_view, &self.shadow_samp, &self.repeat, &self.layers, mirror);
        let plain = bind(&self.black);
        let reflecting = self.targets.as_ref().and_then(|t| t.mirror.as_ref()).map(|m| bind(&m.color));
        self.main_bind = plain;
        self.reflecting_bind = reflecting;
        if let Some(m) = self.mirror.as_mut() {
            m.bind = Self::main_bind(device, &self.main_layout, &m.globals, &self.shadow_view, &self.shadow_samp, &self.repeat, &self.layers, &self.black);
        }
    }

    fn pipelines(
        device: &wgpu::Device,
        cfg: &Scene3DConfig,
        hdr: wgpu::TextureFormat,
        format: wgpu::TextureFormat,
        main_layout: &wgpu::BindGroupLayout,
        shadow_layout: &wgpu::BindGroupLayout,
    ) -> Pipes {
        let shader = Self::scene_module(device, cfg);
        let main = Self::main_pipeline(device, &shader, main_layout, hdr, cfg.msaa, wgpu::FrontFace::Ccw);
        let fx = Self::fx_pipeline(device, &shader, main_layout, hdr, cfg.msaa, wgpu::CompareFunction::LessEqual, "scene fx");
        let fx_top = Self::fx_pipeline(device, &shader, main_layout, hdr, cfg.msaa, wgpu::CompareFunction::Always, "scene fx top");
        let shadow_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("scene shadow"), bind_group_layouts: &[Some(shadow_layout)], immediate_size: 0 });
        let shadow = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene shadow"),
            layout: Some(&shadow_pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_shadow"), compilation_options: Default::default(), buffers: &mesh_buffers() },
            // No culling: kit meshes are often open shells.
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(depth_state(true, wgpu::CompareFunction::Less, wgpu::DepthBiasState { constant: 1, slope_scale: 1.0, clamp: 0.0 })),
            multisample: Default::default(),
            fragment: None,
            multiview_mask: None,
            cache: None,
        });

        let finish_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene finish"),
            source: wgpu::ShaderSource::Wgsl(cfg.finish_shader.unwrap_or(FINISH_SHADER).into()),
        });
        let mut entries = vec![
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
            wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            wgpu::BindGroupLayoutEntry { binding: 3, ..uniform_entry_fragment() },
            color_texture_entry(4),
        ];
        if cfg.finish_reads_depth {
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: cfg.msaa > 1,
                },
                count: None,
            });
        }
        let finish_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("scene finish"), entries: &entries });
        let finish_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("scene finish"), bind_group_layouts: &[Some(&finish_layout)], immediate_size: 0 });
        let finish = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene finish"),
            layout: Some(&finish_pl),
            vertex: wgpu::VertexState { module: &finish_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &finish_shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Pipes { main, shadow, fx, fx_top, finish, finish_layout }
    }

    fn buffer(device: &wgpu::Device, size: u64, label: &str) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
    }

    pub(crate) fn upload(&mut self, device: &wgpu::Device, mesh: &MeshData) -> MeshId {
        let small = mesh.vertices.len() <= u16::MAX as usize + 1;
        let (index, ibytes): (_, Vec<u8>) = if small {
            let idx: Vec<u16> = mesh.indices.iter().map(|&i| i as u16).collect();
            (wgpu::IndexFormat::Uint16, bytemuck::cast_slice(&idx).to_vec())
        } else {
            (wgpu::IndexFormat::Uint32, bytemuck::cast_slice(&mesh.indices).to_vec())
        };
        let mk = |bytes: &[u8], usage: wgpu::BufferUsages| {
            // Never zero-sized (wgpu rejects empty vertex buffers).
            let contents: &[u8] = if bytes.is_empty() { &[0; 4] } else { bytes };
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("mesh"), contents, usage })
        };
        let gm = GpuMesh {
            vbuf: mk(bytemuck::cast_slice(&mesh.vertices), wgpu::BufferUsages::VERTEX),
            ibuf: mk(&ibytes, wgpu::BufferUsages::INDEX),
            index,
            count: mesh.indices.len() as u32,
            casts_shadow: true,
            bounds: Some(mesh.bounding_sphere()),
            lods: Vec::new(),
        };
        if let Some(i) = self.meshes.iter().position(|m| m.is_none()) {
            self.meshes[i] = Some(gm);
            return MeshId(i as u32);
        }
        self.meshes.push(Some(gm));
        MeshId(self.meshes.len() as u32 - 1)
    }

    pub(crate) fn set_casts_shadow(&mut self, id: MeshId, on: bool) {
        if let Some(Some(m)) = self.meshes.get_mut(id.0 as usize) {
            m.casts_shadow = on;
        }
    }

    pub(crate) fn set_bounds(&mut self, id: MeshId, bounds: Option<(Vec3, f32)>) {
        if let Some(Some(m)) = self.meshes.get_mut(id.0 as usize) {
            m.bounds = bounds;
        }
    }

    pub(crate) fn set_lods(&mut self, id: MeshId, lods: &[(f32, Option<MeshId>)]) {
        let mut lods = lods.to_vec();
        lods.sort_by(|a, b| b.0.total_cmp(&a.0));
        if let Some(Some(m)) = self.meshes.get_mut(id.0 as usize) {
            m.lods = lods;
        }
    }

    pub(crate) fn destroy(&mut self, id: MeshId) {
        if let Some(m) = self.meshes.get_mut(id.0 as usize) {
            *m = None;
        }
        // Its slot will be used again: groups and LODs that named it draw nothing from now on.
        for g in self.groups.iter_mut().flatten().filter(|g| g.mesh == id) {
            g.mesh = MeshId(u32::MAX);
        }
        for l in self.meshes.iter_mut().flatten().flat_map(|m| &mut m.lods) {
            if l.1 == Some(id) {
                l.1 = None;
            }
        }
    }

    /// Sort `instances` into spatial clusters (Morton order of their bounding-sphere
    /// centres) and upload them once.
    pub(crate) fn create_group(&mut self, device: &wgpu::Device, mesh: MeshId, instances: &[Instance]) -> GroupId {
        let bounds = self.meshes.get(mesh.0 as usize).and_then(|m| m.as_ref()).and_then(|m| m.bounds);
        let spheres: Vec<(Vec3, f32)> = instances
            .iter()
            .map(|inst| {
                let m = Mat4::from_cols_array_2d(&inst.model);
                match bounds {
                    Some((c, r)) => (m.transform_point3(c), r * max_scale(&m)),
                    None => (m.w_axis.truncate(), -1.0),
                }
            })
            .collect();
        let (lo, hi) = spheres.iter().fold((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)), |(lo, hi), (c, _)| (lo.min(*c), hi.max(*c)));
        let extent = (hi - lo).max(Vec3::splat(1e-6));
        let mut order: Vec<(u32, u32)> = spheres
            .iter()
            .enumerate()
            .map(|(i, (c, _))| {
                let q = ((*c - lo) / extent * 1023.0).clamp(Vec3::ZERO, Vec3::splat(1023.0));
                (morton3(q.x as u32, q.y as u32, q.z as u32), i as u32)
            })
            .collect();
        order.sort_unstable();
        let sorted: Vec<Instance> = order.iter().map(|&(_, i)| instances[i as usize]).collect();
        let clusters = order
            .chunks(CLUSTER)
            .enumerate()
            .map(|(k, chunk)| {
                let start = (k * CLUSTER) as u32;
                let end = start + chunk.len() as u32;
                let s: Vec<(Vec3, f32)> = chunk.iter().map(|&(_, i)| spheres[i as usize]).collect();
                if s.iter().any(|(_, r)| *r < 0.0) {
                    return Cluster { start, end, center: Vec3::ZERO, radius: -1.0, inst_radius: 0.0 };
                }
                let (a, b) = s.iter().fold((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)), |(a, b), (c, r)| (a.min(*c - *r), b.max(*c + *r)));
                let center = (a + b) * 0.5;
                let radius = s.iter().map(|(c, r)| c.distance(center) + r).fold(0.0, f32::max);
                let inst_radius = s.iter().map(|(_, r)| *r).fold(0.0, f32::max);
                Cluster { start, end, center, radius, inst_radius }
            })
            .collect();
        let contents: &[u8] = if sorted.is_empty() { &[0; 80] } else { bytemuck::cast_slice(&sorted) };
        let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("instance group"), contents, usage: wgpu::BufferUsages::VERTEX });
        let g = Some(GpuGroup { mesh, buf, clusters });
        if let Some(i) = self.groups.iter().position(|g| g.is_none()) {
            self.groups[i] = g;
            return GroupId(i as u32);
        }
        self.groups.push(g);
        GroupId(self.groups.len() as u32 - 1)
    }

    pub(crate) fn destroy_group(&mut self, id: GroupId) {
        if let Some(g) = self.groups.get_mut(id.0 as usize) {
            *g = None;
        }
    }

    pub(crate) fn set_layers(&mut self, device: &wgpu::Device, slot: usize, size: u32, count: u32) {
        assert!(slot < 2, "layer slot is 0 or 1");
        assert!(size.is_power_of_two() && count >= 1);
        self.layers[slot] = Self::layer_texture(device, size, count);
        self.rebind(device);
    }

    /// Upload one square straight-or-premultiplied RGBA8 layer with its mips.
    pub(crate) fn load_layer(&self, queue: &wgpu::Queue, slot: usize, index: u32, image: &crate::image::Image) {
        let t = &self.layers[slot];
        assert_eq!((image.w, image.h), (t.width(), t.height()), "layer size");
        assert!(index < t.depth_or_array_layers());
        let mut size = image.w;
        let mut pixels = std::borrow::Cow::Borrowed(&image.data[..]);
        for mip in 0..t.mip_level_count() {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: t, mip_level: mip, origin: wgpu::Origin3d { x: 0, y: 0, z: index }, aspect: wgpu::TextureAspect::All },
                &pixels,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size * 4), rows_per_image: Some(size) },
                wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
            );
            if size > 1 {
                pixels = std::borrow::Cow::Owned(crate::image::downsample(&pixels, size, size));
                size /= 2;
            }
        }
    }

    /// Bloom and mirror targets are added when a scene first asks for them and then kept, so
    /// switching the effects on and off in play allocates nothing.
    fn ensure_targets(&mut self, device: &wgpu::Device, w: u32, h: u32, bloom: bool, mirror: Option<Mirror>) {
        let scale = self.scale.clamp(0.4, 1.0);
        let (sw, sh) = if scale < 0.999 { (((w as f32 * scale).round() as u32).max(1), ((h as f32 * scale).round() as u32).max(1)) } else { (w, h) };
        let old = self.targets.as_ref();
        let bloom = bloom || old.is_some_and(|t| t.bloom.is_some());
        let mirror_scale = mirror.map(|m| m.scale.clamp(0.1, 1.0)).or(old.and_then(|t| t.mirror.as_ref()).map(|m| m.scale));
        if old.is_some_and(|t| t.sw == sw && t.sh == sh && t.bloom.is_some() == bloom && t.mirror.as_ref().map(|m| m.scale) == mirror_scale) {
            return;
        }
        if bloom && self.bloom.is_none() {
            self.bloom = Some(Self::make_bloom(device, self.hdr));
        }
        if mirror_scale.is_some() && self.mirror.is_none() {
            self.mirror = Some(self.make_mirror(device));
        }
        let msaa = self.cfg.msaa;
        let mk_sized = |width: u32, height: u32, format, samples, label, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let mk = |format, samples, label, usage| mk_sized(sw, sh, format, samples, label, usage);
        // Tile memory only, unless the finish shader reads depth.
        let depth_usage = if self.cfg.finish_reads_depth { wgpu::TextureUsages::TEXTURE_BINDING } else { wgpu::TextureUsages::TRANSIENT_ATTACHMENT };
        let depth = mk(DEPTH, msaa, "scene depth", depth_usage);
        let color = (msaa > 1).then(|| mk(self.hdr, msaa, "scene msaa colour", wgpu::TextureUsages::TRANSIENT_ATTACHMENT));
        let resolve = mk(self.hdr, 1, "scene colour", wgpu::TextureUsages::TEXTURE_BINDING);
        let bloom = self.bloom.as_ref().filter(|_| bloom).map(|pipes| {
            let bh = BLOOM_HEIGHT.min(sh / 2).max(8);
            let bw = ((sw as f32 * bh as f32 / sh as f32).round() as u32).max(1);
            let n = bh.ilog2().max(2) - 1;
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene bloom"),
                size: wgpu::Extent3d { width: bw, height: bh, depth_or_array_layers: 1 },
                mip_level_count: n,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.hdr,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let mips: Vec<_> = (0..n).map(|m| tex.create_view(&wgpu::TextureViewDescriptor { base_mip_level: m, mip_level_count: Some(1), ..Default::default() })).collect();
            let bind = |input: &wgpu::TextureView| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("scene bloom"),
                    layout: &pipes.layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(input) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.finish_samp) },
                        wgpu::BindGroupEntry { binding: 2, resource: pipes.settings.as_entire_binding() },
                    ],
                })
            };
            let down = std::iter::once(&resolve).chain(&mips[..mips.len() - 1]).map(bind).collect();
            let up = mips.iter().map(bind).collect();
            BloomTargets { mips, down, up }
        });
        let mirror = mirror_scale.map(|scale| {
            let (w, h) = (((sw as f32 * scale).round() as u32).max(1), ((sh as f32 * scale).round() as u32).max(1));
            MirrorTargets {
                w,
                h,
                scale,
                color: mk_sized(w, h, self.hdr, 1, "scene mirror", wgpu::TextureUsages::TEXTURE_BINDING),
                depth: mk_sized(w, h, DEPTH, 1, "scene mirror depth", wgpu::TextureUsages::TRANSIENT_ATTACHMENT),
            }
        });
        let bloom_view = bloom.as_ref().map_or(&self.black, |b| &b.mips[0]);
        let mut entries = vec![
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&resolve) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.finish_samp) },
            wgpu::BindGroupEntry { binding: 3, resource: self.globals.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(bloom_view) },
        ];
        if self.cfg.finish_reads_depth {
            entries.push(wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&depth) });
        }
        let finish = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("scene finish"), layout: &self.pipes.finish_layout, entries: &entries });
        self.targets = Some(Targets { sw, sh, color, depth, resolve, finish, bloom, mirror });
        self.rebind(device);
    }

    /// Cull, sort and upload this frame's instances, effects and uniform (through the
    /// renderer's staging belt, into `enc`).
    pub(crate) fn prepare(&mut self, device: &wgpu::Device, belt: &mut wgpu::util::StagingBelt, enc: &mut wgpu::CommandEncoder, scene: &Scene, w: u32, h: u32) {
        let bloom = (scene.bloom.intensity > 0.0).then_some(scene.bloom);
        self.ensure_targets(device, w, h, bloom.is_some(), scene.mirror);
        let t = self.targets.as_ref().expect("scene targets");
        let globals = scene.globals(self.cfg.shadow_size, t.sw, t.sh);
        let mirror = scene.mirror.zip(t.mirror.as_ref()).map(|(m, t)| scene.mirrored_globals(self.cfg.shadow_size, m, t.w, t.h));
        let view = frustum(scene.view_proj);
        // What only the reflection shows is drawn in both passes: one list serves the two.
        let mirror_view = mirror.map(|m| frustum(Mat4::from_cols_array_2d(&m.view_proj)));
        let unseen = |c: Vec3, r: f32| sphere_outside(&view, c, r) && mirror_view.as_ref().is_none_or(|v| sphere_outside(v, c, r));
        let shadows = scene.shadow_strength > 0.0;
        let light = frustum(Mat4::from_cols_array_2d(&globals.light_vp));

        // Split into what the camera sees and what casts into the shadow map, grouped by
        // mesh (a counting sort, keeping submission order within a mesh): one draw per mesh
        // and pass. The per-instance tests run on several threads in big scenes.
        let items = &scene.items[..];
        let n = items.len();
        self.vis.clear();
        self.vis.resize(n, 0);
        let meshes = &self.meshes;
        let lod = Lod::new(scene.view_proj);
        // Per instance: bit 0 in view, bit 1 casts into the shadow map, bits 2.. the mesh
        // to draw (the instance's own or one of its LODs).
        let classify = |chunk: &[(MeshId, Instance)], out: &mut [u32]| {
            for ((mesh, inst), o) in chunk.iter().zip(out) {
                let Some(Some(m)) = meshes.get(mesh.0 as usize) else { continue };
                if m.count == 0 {
                    continue;
                }
                let (in_view, in_light, draw) = match m.bounds {
                    None => (true, shadows, Some(*mesh)),
                    Some((c, r)) => {
                        let model = Mat4::from_cols_array_2d(&inst.model);
                        let wc = model.transform_point3(c);
                        let wr = r * max_scale(&model);
                        let draw = if m.lods.is_empty() { Some(*mesh) } else { m.pick(*mesh, lod.size(wc, wr)) };
                        (!unseen(wc, wr), shadows && m.casts_shadow && !sphere_outside(&light, wc, wr), draw)
                    }
                };
                let Some(draw) = draw.filter(|d| matches!(meshes.get(d.0 as usize), Some(Some(dm)) if dm.count > 0)) else { continue };
                *o = in_view as u32 | (((in_light && m.casts_shadow) as u32) << 1) | (draw.0 << 2);
            }
        };
        let threads = if n >= PARALLEL_CULL { std::thread::available_parallelism().map_or(1, |p| p.get()).min(4) } else { 1 };
        if threads > 1 {
            let per = n.div_ceil(threads);
            std::thread::scope(|sc| {
                for (chunk, out) in items.chunks(per).zip(self.vis.chunks_mut(per)) {
                    sc.spawn(move || classify(chunk, out));
                }
            });
        } else {
            classify(items, &mut self.vis);
        }
        // Per-mesh counts, then each mesh's start offset in the two lists.
        self.counts.clear();
        self.counts.resize(meshes.len(), [0, 0]);
        for &v in &self.vis {
            if v & 3 != 0 {
                let c = &mut self.counts[(v >> 2) as usize];
                c[0] += v & 1;
                c[1] += (v >> 1) & 1;
            }
        }
        self.main_ranges.clear();
        self.shadow_ranges.clear();
        let (mut main_n, mut shadow_n) = (0u32, 0u32);
        for (i, c) in self.counts.iter_mut().enumerate() {
            let id = MeshId(i as u32);
            if c[0] > 0 {
                self.main_ranges.push((id, main_n, main_n + c[0]));
            }
            if c[1] > 0 {
                self.shadow_ranges.push((id, shadow_n, shadow_n + c[1]));
            }
            let start = [main_n, shadow_n];
            main_n += c[0];
            shadow_n += c[1];
            *c = start;
        }
        self.main_list.clear();
        self.main_list.resize(main_n as usize, Instance::zeroed());
        self.shadow_list.clear();
        self.shadow_list.resize(shadow_n as usize, Instance::zeroed());
        for ((_, inst), &v) in items.iter().zip(&self.vis) {
            if v & 3 == 0 {
                continue;
            }
            let at = &mut self.counts[(v >> 2) as usize];
            if v & 1 != 0 {
                self.main_list[at[0] as usize] = *inst;
                at[0] += 1;
            }
            if v & 2 != 0 {
                self.shadow_list[at[1] as usize] = *inst;
                at[1] += 1;
            }
        }
        // Static groups: test each cluster, merging neighbours into one range.
        self.main_group_ranges.clear();
        self.shadow_group_ranges.clear();
        let mut group_main = 0u32;
        let mut group_shadow = 0u32;
        for &gid in &scene.groups {
            let Some(Some(g)) = self.groups.get(gid.0 as usize) else { continue };
            let Some(Some(m)) = self.meshes.get(g.mesh.0 as usize) else { continue };
            if m.count == 0 {
                continue;
            }
            let cast = shadows && m.casts_shadow;
            for c in &g.clusters {
                let always = c.radius < 0.0;
                // LOD from the cluster's nearest point, so no instance gets less detail
                // than it would on its own.
                let draw = if m.lods.is_empty() || always { Some(g.mesh) } else { m.pick(g.mesh, lod.size_near(c.center, c.radius, c.inst_radius)) };
                let Some(draw) = draw.filter(|d| matches!(self.meshes.get(d.0 as usize), Some(Some(dm)) if dm.count > 0)) else { continue };
                if always || !unseen(c.center, c.radius) {
                    extend_range(&mut self.main_group_ranges, gid, draw, c.start, c.end);
                    group_main += c.end - c.start;
                }
                if cast && (always || !sphere_outside(&light, c.center, c.radius)) {
                    extend_range(&mut self.shadow_group_ranges, gid, draw, c.start, c.end);
                    group_shadow += c.end - c.start;
                }
            }
        }
        // The shadow list sits after the main list in the one instance buffer.
        let main = self.main_list.len() as u64;
        let total = main + self.shadow_list.len() as u64;
        if total > self.inst_cap {
            self.inst_cap = total.next_power_of_two();
            self.instances = Self::buffer(device, self.inst_cap * std::mem::size_of::<Instance>() as u64, "scene instances");
        }
        let nfx = (scene.fx.len() + scene.fx_top.len()) as u64;
        if nfx > self.fx_cap {
            self.fx_cap = nfx.next_power_of_two();
            self.fx_buf = Self::buffer(device, self.fx_cap * std::mem::size_of::<Fx>() as u64, "scene fx");
        }
        let mut write = |target: &wgpu::Buffer, offset: u64, bytes: &[u8]| {
            if let Some(size) = wgpu::BufferSize::new(bytes.len() as u64) {
                belt.write_buffer(enc, target, offset, size).copy_from_slice(bytes);
            }
        };
        let isz = std::mem::size_of::<Instance>() as u64;
        write(&self.globals, 0, bytemuck::bytes_of(&globals));
        if let (Some(m), Some(p)) = (&mirror, &self.mirror) {
            write(&p.globals, 0, bytemuck::bytes_of(m));
        }
        if let (Some(b), Some(p)) = (&bloom, &self.bloom) {
            let knee = (b.threshold * b.knee.clamp(0.0, 1.0)).max(1e-4);
            write(&p.settings, 0, bytemuck::cast_slice(&[b.threshold.max(0.0), b.threshold - knee, 2.0 * knee, 0.25 / knee]));
        }
        write(&self.instances, 0, bytemuck::cast_slice(&self.main_list));
        write(&self.instances, main * isz, bytemuck::cast_slice(&self.shadow_list));
        write(&self.fx_buf, 0, bytemuck::cast_slice(&scene.fx));
        write(&self.fx_buf, (scene.fx.len() * std::mem::size_of::<Fx>()) as u64, bytemuck::cast_slice(&scene.fx_top));
        self.prepared = Prepared {
            main: main as u32,
            shadow: self.shadow_list.len() as u32,
            group_main,
            group_shadow,
            fx: scene.fx.len() as u32,
            fx_top: scene.fx_top.len() as u32,
            shadows,
            bloom: bloom.map(|b| b.spread.clamp(0.0, 1.0)),
            mirror: mirror.is_some(),
        };
    }

    /// Encode the shadow and scene passes. `first` gets the GPU timer's start stamp.
    pub(crate) fn encode(&self, enc: &mut wgpu::CommandEncoder, scene: &Scene, first: Option<wgpu::RenderPassTimestampWrites<'_>>) {
        let p = &self.prepared;
        let isz = std::mem::size_of::<Instance>() as u64;
        let mut first = first;
        // Skipped entirely with shadows off; the shader then ignores the (stale) map.
        if p.shadows {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene shadow"),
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
            if p.shadow > 0 || !self.shadow_group_ranges.is_empty() {
                pass.set_pipeline(&self.pipes.shadow);
                pass.set_bind_group(0, &self.shadow_bind, &[]);
            }
            if p.shadow > 0 {
                let start = p.main as u64 * isz;
                pass.set_vertex_buffer(1, self.instances.slice(start..start + p.shadow as u64 * isz));
                self.draw_meshes(&mut pass, &self.shadow_ranges);
            }
            self.draw_groups(&mut pass, &self.shadow_group_ranges);
        }

        let t = self.targets.as_ref().expect("scene targets");
        let clear = wgpu::Color { r: scene.clear[0], g: scene.clear[1], b: scene.clear[2], a: scene.clear[3] };
        if let (true, Some(mt), Some(mp)) = (p.mirror, &t.mirror, &self.mirror) {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene mirror"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &mt.color,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &mt.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: first.take(),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &mp.bind, &[]);
            pass.set_pipeline(&mp.main);
            self.draw_solids(&mut pass);
            if p.fx > 0 {
                pass.set_vertex_buffer(0, self.fx_buf.slice(..p.fx as u64 * std::mem::size_of::<Fx>() as u64));
                pass.set_pipeline(&mp.fx);
                pass.draw(0..4, 0..p.fx);
            }
        }
        let (view, resolve_target, store) = match &t.color {
            Some(msaa) => (msaa, Some(&t.resolve), wgpu::StoreOp::Discard),
            None => (&t.resolve, None, wgpu::StoreOp::Store),
        };
        let depth_store = if self.cfg.finish_reads_depth { wgpu::StoreOp::Store } else { wgpu::StoreOp::Discard };
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &t.depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: depth_store }),
                stencil_ops: None,
            }),
            timestamp_writes: first.take(),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, self.reflecting_bind.as_ref().filter(|_| p.mirror).unwrap_or(&self.main_bind), &[]);
        if p.main > 0 || !self.main_group_ranges.is_empty() {
            pass.set_pipeline(&self.pipes.main);
        }
        self.draw_solids(&mut pass);
        let nfx = p.fx + p.fx_top;
        if nfx > 0 {
            pass.set_vertex_buffer(0, self.fx_buf.slice(..nfx as u64 * std::mem::size_of::<Fx>() as u64));
            if p.fx > 0 {
                pass.set_pipeline(&self.pipes.fx);
                pass.draw(0..4, 0..p.fx);
            }
            if p.fx_top > 0 {
                pass.set_pipeline(&self.pipes.fx_top);
                pass.draw(0..4, p.fx..nfx);
            }
        }
        drop(pass);
        if let (Some(spread), Some(bt), Some(bp)) = (p.bloom, &t.bloom, &self.bloom) {
            let run = |enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, pipe: &wgpu::RenderPipeline, bind: &wgpu::BindGroup, mix: Option<f32>| {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("scene bloom"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: if mix.is_some() { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(wgpu::Color::BLACK) }, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(pipe);
                pass.set_bind_group(0, bind, &[]);
                if let Some(c) = mix {
                    pass.set_blend_constant(wgpu::Color { r: c as f64, g: c as f64, b: c as f64, a: c as f64 });
                }
                pass.draw(0..3, 0..1);
            };
            for (m, target) in bt.mips.iter().enumerate() {
                run(enc, target, if m == 0 { &bp.down_first } else { &bp.down }, &bt.down[m], None);
            }
            for m in (1..bt.mips.len()).rev() {
                run(enc, &bt.mips[m - 1], &bp.up, &bt.up[m], Some(spread));
            }
        }
    }

    /// The meshes and groups of the main list, for the scene and its reflection.
    fn draw_solids(&self, pass: &mut wgpu::RenderPass) {
        if self.prepared.main > 0 {
            pass.set_vertex_buffer(1, self.instances.slice(..self.prepared.main as u64 * std::mem::size_of::<Instance>() as u64));
            self.draw_meshes(pass, &self.main_ranges);
        }
        self.draw_groups(pass, &self.main_group_ranges);
    }

    /// Draw the finished scene over the whole target (first draw of the main pass).
    pub(crate) fn draw_finish(&self, pass: &mut wgpu::RenderPass) {
        let t = self.targets.as_ref().expect("scene targets");
        pass.set_pipeline(&self.pipes.finish);
        pass.set_bind_group(0, &t.finish, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Instances drawn into (the view, the shadow map) last frame, groups included.
    pub(crate) fn drawn(&self) -> (u32, u32) {
        let p = &self.prepared;
        (p.main + p.group_main, p.shadow + p.group_shadow)
    }

    fn draw_groups(&self, pass: &mut wgpu::RenderPass, ranges: &[(GroupId, MeshId, u32, u32)]) {
        let (mut bound_group, mut bound_mesh) = (None, None);
        for &(gid, mid, start, end) in ranges {
            let Some(Some(g)) = self.groups.get(gid.0 as usize) else { continue };
            let Some(Some(m)) = self.meshes.get(mid.0 as usize) else { continue };
            if bound_mesh != Some(mid) {
                pass.set_vertex_buffer(0, m.vbuf.slice(..));
                pass.set_index_buffer(m.ibuf.slice(..), m.index);
                bound_mesh = Some(mid);
            }
            if bound_group != Some(gid) {
                pass.set_vertex_buffer(1, g.buf.slice(..));
                bound_group = Some(gid);
            }
            pass.draw_indexed(0..m.count, 0, start..end);
        }
    }

    fn draw_meshes(&self, pass: &mut wgpu::RenderPass, ranges: &[(MeshId, u32, u32)]) {
        for &(id, start, end) in ranges {
            let Some(Some(m)) = self.meshes.get(id.0 as usize) else { continue };
            pass.set_vertex_buffer(0, m.vbuf.slice(..));
            pass.set_index_buffer(m.ibuf.slice(..), m.index);
            pass.draw_indexed(0..m.count, 0, start..end);
        }
    }

    /// Memory the shadow map takes, for the docs and tests.
    #[allow(dead_code)]
    pub(crate) fn shadow_bytes(&self) -> u64 {
        let s = self.shadow_tex.width() as u64;
        s * s * 4
    }
}

/// Largest axis scale of a model matrix (bounding spheres grow by it).
#[inline]
fn max_scale(m: &Mat4) -> f32 {
    m.x_axis.truncate().length_squared().max(m.y_axis.truncate().length_squared()).max(m.z_axis.truncate().length_squared()).sqrt()
}

/// Append `start..end` of `group` drawn with `mesh`, joining it to the last range when
/// they touch.
fn extend_range(ranges: &mut Vec<(GroupId, MeshId, u32, u32)>, group: GroupId, mesh: MeshId, start: u32, end: u32) {
    match ranges.last_mut() {
        Some(r) if r.0 == group && r.1 == mesh && r.3 == start => r.3 = end,
        _ => ranges.push((group, mesh, start, end)),
    }
}

/// Screen size of a bounding sphere: its diameter as a fraction of the screen height.
struct Lod {
    w_row: Vec4,
    /// `cot(fov_y / 2)` (for an orthographic camera, 1 over its half height).
    scale_y: f32,
}

impl Lod {
    fn new(view_proj: Mat4) -> Lod {
        Lod { w_row: view_proj.row(3), scale_y: view_proj.row(1).truncate().length() }
    }

    #[inline]
    fn size(&self, c: Vec3, r: f32) -> f32 {
        let w = self.w_row.truncate().dot(c) + self.w_row.w;
        if w <= 1e-4 {
            return f32::MAX;
        }
        r * self.scale_y / w
    }

    /// Size of a sphere of radius `r` at the nearest point of the sphere (`c`, `reach`).
    #[inline]
    fn size_near(&self, c: Vec3, reach: f32, r: f32) -> f32 {
        let w = self.w_row.truncate().dot(c) + self.w_row.w;
        let near = w - reach * self.w_row.truncate().length();
        if near <= 1e-4 {
            return f32::MAX;
        }
        r * self.scale_y / near
    }
}

/// Interleave the low 10 bits of x, y and z (Morton / Z-order code).
fn morton3(x: u32, y: u32, z: u32) -> u32 {
    fn spread(mut v: u32) -> u32 {
        v &= 0x3ff;
        v = (v | (v << 16)) & 0x0300_00ff;
        v = (v | (v << 8)) & 0x0300_f00f;
        v = (v | (v << 4)) & 0x030c_30c3;
        (v | (v << 2)) & 0x0924_9249
    }
    spread(x) | (spread(y) << 1) | (spread(z) << 2)
}

fn mesh_buffers() -> [Option<wgpu::VertexBufferLayout<'static>>; 2] {
    const VERTEX: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Unorm8x4, 8 => Uint32, 9 => Unorm16x2];
    const INSTANCE: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4];
    [
        Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<Vertex3>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &VERTEX }),
        Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<Instance>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &INSTANCE }),
    ]
}

fn depth_state(write: bool, compare: wgpu::CompareFunction, bias: wgpu::DepthBiasState) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState { format: DEPTH, depth_write_enabled: Some(write), depth_compare: Some(compare), stencil: Default::default(), bias }
}

fn color_texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
        count: None,
    }
}

fn uniform_entry_fragment() -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(src: &str) {
        let module = naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{}", e.emit_to_string(src)));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).unwrap();
    }

    #[test]
    fn scene_shaders_validate() {
        validate(SCENE_SHADER);
        validate(FINISH_SHADER);
    }

    #[test]
    fn layouts_match_dustline() {
        // Dustline's shaders read these layouts; keep them so they drop in.
        assert_eq!(std::mem::size_of::<Vertex3>(), 36);
        assert_eq!(std::mem::size_of::<Instance>(), 80);
        assert_eq!(std::mem::size_of::<Fx>(), 52);
        // The uniform starts with Dustline's fields; the engine's additions follow.
        assert_eq!(std::mem::offset_of!(Globals, mirror), 2 * 64 + 11 * 16);
        assert_eq!(std::mem::size_of::<Globals>(), 2 * 64 + (11 + 2 + SCENE_PARAMS) * 16);
    }

    #[test]
    fn a_mirror_shows_the_world_upside_down_under_its_plane() {
        let mut s = Scene { mirror: Some(Mirror::at(1.0)), ..Default::default() };
        s.look(Vec3::new(0.0, 5.0, 10.0), Vec3::new(0.0, 1.0, 0.0), 0.9, 1.0);
        let g = s.mirrored_globals(DEFAULT_SHADOW_SIZE, Mirror::at(1.0), 100, 200);
        let project = |m: Mat4, p: Vec3| m.project_point3(p);
        let mirrored = Mat4::from_cols_array_2d(&g.view_proj);
        // A point at height 3 appears where height -1 would be; points in the plane stay.
        assert!((project(mirrored, Vec3::new(2.0, 3.0, -4.0)) - project(s.view_proj, Vec3::new(2.0, -1.0, -4.0))).length() < 1e-4);
        assert!((project(mirrored, Vec3::new(2.0, 1.0, -4.0)) - project(s.view_proj, Vec3::new(2.0, 1.0, -4.0))).length() < 1e-4);
        assert!((g.cam_pos[1] + 3.0).abs() < 1e-5, "the camera is as far below the plane as it was above");
        assert_eq!(g.mirror, [1.0, 1.0, 0.01, 0.005]);
        assert_eq!(s.globals(DEFAULT_SHADOW_SIZE, 100, 200).mirror[1], 0.0);
    }

    #[test]
    fn a_camera_looking_straight_down_sees() {
        let mut s = Scene::default();
        s.look(Vec3::new(0.0, 20.0, 0.0), Vec3::ZERO, 0.8, 1.5);
        let p = s.view_proj.project_point3(Vec3::ZERO);
        assert!(p.is_finite() && p.x.abs() < 1e-4 && p.y.abs() < 1e-4, "{p}");
        assert!((s.cam_right.length() - 1.0).abs() < 1e-4 && (s.cam_up.length() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn lod_screen_size_and_pick() {
        let mut s = Scene::default();
        s.look(Vec3::new(0.0, 0.0, 10.0), Vec3::ZERO, std::f32::consts::FRAC_PI_2, 1.0);
        let lod = Lod::new(s.view_proj);
        // fov 90: at distance 10 the screen is 20 tall; a radius-1 sphere is 2/20 of it.
        assert!((lod.size(Vec3::ZERO, 1.0) - 0.1).abs() < 1e-4);
        assert!((lod.size(Vec3::new(0.0, 0.0, -10.0), 1.0) - 0.05).abs() < 1e-4);
        assert_eq!(lod.size(Vec3::new(0.0, 0.0, 20.0), 1.0), f32::MAX, "behind the camera");
        // The nearest point of a cluster decides.
        assert!((lod.size_near(Vec3::new(0.0, 0.0, -10.0), 10.0, 1.0) - 0.1).abs() < 1e-4);
        let lods = [(0.2, Some(MeshId(1))), (0.05, Some(MeshId(2))), (0.01, None)];
        assert_eq!(pick_lod(&lods, MeshId(0), 0.5), Some(MeshId(0)));
        assert_eq!(pick_lod(&lods, MeshId(0), 0.1), Some(MeshId(1)));
        assert_eq!(pick_lod(&lods, MeshId(0), 0.02), Some(MeshId(2)));
        assert_eq!(pick_lod(&lods, MeshId(0), 0.005), None);
    }

    #[test]
    fn morton_keeps_neighbours_close() {
        assert_eq!(morton3(0, 0, 0), 0);
        assert_eq!(morton3(1, 0, 0), 1);
        assert_eq!(morton3(0, 1, 0), 2);
        assert_eq!(morton3(0, 0, 1), 4);
        assert_eq!(morton3(1023, 1023, 1023), (1 << 30) - 1);
    }

    #[test]
    fn shadow_projection_in_range() {
        let s = Scene { sun_dir: Vec3::new(0.35, 0.78, 0.52).normalize(), shadow_center: Vec3::new(100.0, 0.0, 2.0), shadow_radius: 42.0, ..Default::default() };
        let lvp = s.light_view_proj(DEFAULT_SHADOW_SIZE);
        let top = lvp * Vec3::new(100.0, 2.5, 0.0).extend(1.0);
        let ground = lvp * (Vec3::new(100.0, 2.5, 0.0) - s.sun_dir * (2.5 / s.sun_dir.y)).extend(1.0);
        assert!((top.x - ground.x).abs() < 1e-3 && (top.y - ground.y).abs() < 1e-3);
        assert!(top.z < ground.z && top.z > 0.0 && ground.z < 1.0);
    }

    #[test]
    fn frustum_culls_only_what_is_outside() {
        let mut s = Scene::default();
        s.look(Vec3::new(0.0, 5.0, -10.0), Vec3::ZERO, 0.9, 16.0 / 9.0);
        let f = frustum(s.view_proj);
        assert!(!sphere_outside(&f, Vec3::ZERO, 0.5), "in front");
        assert!(sphere_outside(&f, Vec3::new(0.0, 5.0, -20.0), 1.0), "behind the camera");
        assert!(sphere_outside(&f, Vec3::new(200.0, 0.0, 0.0), 1.0), "far to the side");
        assert!(sphere_outside(&f, Vec3::new(0.0, 0.0, 600.0), 1.0), "beyond far");
        // A big sphere off screen whose edge reaches into view is kept.
        assert!(!sphere_outside(&f, Vec3::new(30.0, 0.0, 10.0), 25.0));
        // Exhaustive check against projected corners: any point inside clip space is kept.
        for x in -10..=10 {
            for z in -5..=30 {
                let p = Vec3::new(x as f32 * 3.0, 0.0, z as f32 * 3.0);
                let c = s.view_proj * p.extend(1.0);
                let inside = c.w > 0.0 && c.x.abs() <= c.w && c.y.abs() <= c.w && c.z >= 0.0 && c.z <= c.w;
                if inside {
                    assert!(!sphere_outside(&f, p, 0.01), "{p} is visible");
                }
            }
        }
    }
}
