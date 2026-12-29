//! Physically based 3D renderer (feature `pbr`): glTF models with GPU skinning and morph
//! targets, image-based lighting, a shadowed sun, point lights, fog, particles and decals,
//! bloom and tone mapping, drawn under the terrain and sprite layers.
//!
//! Each frame the game fills [`Frame::pbr`](crate::sprite::Frame) (a [`PbrScene`]): a
//! camera, lights, model draws and effects, and sets `enabled`. Settings (lights, fog,
//! post-processing) persist from frame to frame; draws, effects and point lights are
//! cleared every frame. Extra scenes render into textures first
//! ([`Frame::pbr_offscreen`](crate::sprite::Frame::pbr_offscreen) with a target from
//! `Renderer::create_render_target`), for portraits in the HUD.
//!
//! ```ignore
//! // init (models load on a worker thread; upload on the main thread)
//! let data = ModelData::from_glb(&std::fs::read("hero.glb")?)?;
//! let hero = ctx.gfx.upload_model(&data);
//! let sky = ctx.gfx.create_environment(&EnvSource::Sky(&|d| sky_colour(d)), 128);
//! let idle = hero.info().clip("idle").unwrap();
//! let mut pose = hero.info().rest_pose();
//!
//! // frame
//! hero.info().sample(idle, t, true, &mut pose, 1.0);
//! let s = &mut frame.pbr;
//! s.enabled = true;
//! s.look(eye, target, 0.8, ctx.screen.x / ctx.screen.y);
//! s.environment = Some(sky);
//! s.draw_model(&hero, Mat4::IDENTITY, &DrawOpts { pose: Some(&pose), ..Default::default() });
//! ```
//!
//! Lighting follows Filament's material model (<https://google.github.io/filament/Filament.html>)
//! and the glTF 2.0 reference BRDF, matching Bevy 0.20's `StandardMaterial` so a game moving
//! from Bevy keeps its look: GGX distribution, height-correlated Smith visibility, Schlick
//! Fresnel, Burley diffuse, multiple-scattering energy compensation. Light units are
//! physical, as in Bevy and Frostbite (Lagarde & de Rousiers, "Moving Frostbite to PBR",
//! 2014): the sun in lux, point lights in lumens, ambient and environment in cd/m², and an
//! exposure in EV100 (`exposure = 1 / (1.2 * 2^ev100)`). Image-based lighting uses Karis's
//! split-sum approximation ("Real Shading in Unreal Engine 4", SIGGRAPH 2013) with a
//! prefiltered GGX cube map and a DFG lookup table, and diffuse irradiance from nine
//! spherical-harmonic coefficients (Ramamoorthi & Hanrahan, "An Efficient Representation
//! for Irradiance Environment Maps", 2001). Bloom is Jimenez's downsample/upsample chain
//! ("Next Generation Post Processing in Call of Duty: Advanced Warfare", SIGGRAPH 2014)
//! as Bevy implements it, composited in the tone-mapping draw instead of a pass of its own.

use crate::model::ModelInfo;
use crate::sprite::{Rgba, TexId, Uv};
use bytemuck::{Pod, Zeroable};
use glam::camera::rh::{proj::directx, view::look_at_mat4};
use glam::{Mat4, Vec3, Vec4};
use std::sync::Arc;

/// Tony McMapface display transform LUT (MIT, see `luts/LICENSE-tony-mc-mapface.txt`).
pub const TONY_MC_MAPFACE: &[u8] = include_bytes!("luts/tony_mc_mapface.ktx2");

/// At most this many point lights light a scene (more are ignored).
pub const MAX_POINT_LIGHTS: usize = 8;

/// An uploaded model: its GPU id and the CPU description that outlives the model data.
#[derive(Clone)]
pub struct Model {
    pub(crate) id: ModelId,
    pub(crate) info: Arc<ModelInfo>,
}

impl Model {
    pub fn info(&self) -> &ModelInfo {
        &self.info
    }

    /// The shared `ModelInfo` (to keep on a worker thread or in game state).
    pub fn info_arc(&self) -> Arc<ModelInfo> {
        self.info.clone()
    }

    pub fn id(&self) -> ModelId {
        self.id
    }
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Model({:?})", self.id)
    }
}

/// GPU slot and generation of a model (a destroyed model's id never draws its successor).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModelId {
    pub(crate) slot: u32,
    pub(crate) generation: u32,
}

/// An environment made by `Renderer::create_environment`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EnvId(pub u32);

/// Where an environment's light comes from. Radiance is linear, in the same units as
/// `PbrScene::env_intensity` scales (Bevy-style: image value times intensity is cd/m²).
pub enum EnvSource<'a> {
    /// An equirectangular image: `width` x `height` RGB floats, row 0 at the top (+Y),
    /// the image centre facing -Z (three.js and Blender convention).
    Equirect { width: u32, height: u32, rgb: &'a [f32] },
    /// Radiance arriving from each unit direction (Y up). Evaluated on a 256 x 128 grid.
    Sky(&'a dyn Fn(Vec3) -> Vec3),
}

/// Camera of a scene. Depth is reversed (near 1, far 0) for precision.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub view: Mat4,
    pub proj: Mat4,
    pub eye: Vec3,
    /// Unit view direction.
    pub forward: Vec3,
    pub ortho: bool,
    pub near: f32,
    pub far: f32,
}

impl Default for Camera {
    fn default() -> Self {
        let mut c = Camera { view: Mat4::IDENTITY, proj: Mat4::IDENTITY, eye: Vec3::ZERO, forward: Vec3::NEG_Z, ortho: false, near: 0.1, far: 500.0 };
        c.look_at(Vec3::new(0.0, 2.0, 6.0), Vec3::ZERO);
        c.proj = directx::perspective(0.8, 16.0 / 9.0, c.far, c.near);
        c
    }
}

impl Camera {
    fn look_at(&mut self, eye: Vec3, target: Vec3) {
        let fwd = (target - eye).normalize_or(Vec3::NEG_Z);
        let up = if fwd.y.abs() > 0.999 { Vec3::Z } else { Vec3::Y };
        self.view = look_at_mat4(eye, target, up);
        self.eye = eye;
        self.forward = fwd;
    }

    pub fn view_proj(&self) -> Mat4 {
        self.proj * self.view
    }

    /// Camera right and up in world space.
    pub fn right_up(&self) -> (Vec3, Vec3) {
        let inv = self.view.inverse();
        (inv.x_axis.truncate().normalize(), inv.y_axis.truncate().normalize())
    }
}

/// A directional light. `direction` points toward the light (the opposite of the way the
/// light travels); `color` is linear;
/// `illuminance` is in lux (Bevy's `DirectionalLight`; 0 turns it off).
#[derive(Clone, Copy, Debug)]
pub struct DirLight {
    pub direction: Vec3,
    pub color: Vec3,
    pub illuminance: f32,
}

/// The sun's shadow map: covers a sphere the game picks (the board, the stage).
#[derive(Clone, Copy, Debug)]
pub struct Shadow {
    pub enabled: bool,
    pub center: Vec3,
    pub radius: f32,
    /// Offset toward the light, in world units (Bevy's `shadow_depth_bias`).
    pub depth_bias: f32,
    /// Offset along the surface normal, in shadow-map texels (Bevy's `shadow_normal_bias`).
    pub normal_bias: f32,
    /// 0..1: how dark shadowed areas get.
    pub strength: f32,
}

impl Default for Shadow {
    fn default() -> Self {
        Shadow { enabled: true, center: Vec3::ZERO, radius: 12.0, depth_bias: 0.02, normal_bias: 1.8, strength: 1.0 }
    }
}

/// A point light: `intensity` in lumens (Bevy's `PointLight`), light reaches `range`.
/// `radius` > 0 makes it a sphere light (softer highlights).
#[derive(Clone, Copy, Debug)]
pub struct PointLight {
    pub position: Vec3,
    pub color: Vec3,
    pub intensity: f32,
    pub range: f32,
    pub radius: f32,
}

/// Distance fog in linear colour, applied before tone mapping: the fog colour is shown as
/// is (not scaled by the exposure), like Bevy's `DistanceFog`. `amount` 0 turns it off.
#[derive(Clone, Copy, Debug)]
pub struct Fog {
    pub color: Vec3,
    pub amount: f32,
    pub start: f32,
    pub end: f32,
    /// With `height_falloff` > 0, fog thins above this height: amount times
    /// `exp(-(y - height) * height_falloff)`.
    pub height: f32,
    pub height_falloff: f32,
}

impl Default for Fog {
    fn default() -> Self {
        Fog { color: Vec3::splat(0.5), amount: 0.0, start: 50.0, end: 200.0, height: 0.0, height_falloff: 0.0 }
    }
}

/// Display transform from HDR to the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tonemap {
    /// Tony McMapface (Tomasz Stachowiak, MIT): Bevy's default and Hivebreakers' look.
    TonyMcMapface,
    /// Khronos PBR Neutral (<https://github.com/KhronosGroup/ToneMapping>): keeps base
    /// colours true up to 0.76, then compresses.
    PbrNeutral,
    /// Narkowicz's ACES filmic fit.
    Aces,
    /// Clamp only.
    None,
}

/// Bloom settings, Bevy's `Bloom` (defaults are `Bloom::NATURAL`, energy conserving).
#[derive(Clone, Copy, Debug)]
pub struct Bloom {
    /// 0 turns bloom off (its passes are skipped).
    pub intensity: f32,
    pub low_frequency_boost: f32,
    pub low_frequency_boost_curvature: f32,
    pub high_pass_frequency: f32,
    /// Brightness where bloom starts (0 blooms everything), with a soft knee.
    pub threshold: f32,
    pub threshold_softness: f32,
}

impl Default for Bloom {
    fn default() -> Self {
        Bloom { intensity: 0.15, low_frequency_boost: 0.7, low_frequency_boost_curvature: 0.95, high_pass_frequency: 1.0, threshold: 0.0, threshold_softness: 0.0 }
    }
}

impl Bloom {
    /// Bevy's blend factor for mip `mip` of `max_mip` (energy-conserving composite).
    pub fn blend_factor(&self, mip: f32, max_mip: f32) -> f32 {
        let lf = (1.0 - (1.0 - mip / max_mip).powf(1.0 / (1.0 - self.low_frequency_boost_curvature))) * self.low_frequency_boost * (1.0 - self.intensity);
        let high_pass = 1.0 - ((mip / max_mip - self.high_pass_frequency) / self.high_pass_frequency).clamp(0.0, 1.0);
        (self.intensity + lf) * high_pass
    }
}

/// Post-processing after lighting.
#[derive(Clone, Copy, Debug)]
pub struct Post {
    pub tonemap: Tonemap,
    pub bloom: Bloom,
    /// Midtone contrast around 0.5 before tone mapping (Bevy `ColorGrading::midtones.contrast`).
    pub contrast: f32,
    /// Midtone saturation before tone mapping (Bevy `midtones.saturation`).
    pub saturation: f32,
    /// Saturation after tone mapping (Bevy `global.post_saturation`).
    pub post_saturation: f32,
    /// Darkening toward the corners, 0..1.
    pub vignette: f32,
    /// Breaks up banding in gradients (Bevy's `DebandDither`).
    pub dither: bool,
}

impl Default for Post {
    fn default() -> Self {
        Post { tonemap: Tonemap::TonyMcMapface, bloom: Bloom::default(), contrast: 1.0, saturation: 1.0, post_saturation: 1.0, vignette: 0.0, dither: true }
    }
}

/// A screen-filling picture behind the 3D view (a painted stage plate). The game picks the
/// UV rectangle (cover-fit, pan). Drawn as it is: no lighting, fog, bloom or tone mapping.
#[derive(Clone, Copy, Debug)]
pub struct Backdrop {
    pub tex: TexId,
    pub uv: Uv,
    pub tint: Rgba,
}

/// How to draw one model.
#[derive(Clone, Copy, Debug)]
pub struct DrawOpts<'a> {
    /// `None` draws the rest pose.
    pub pose: Option<&'a Pose>,
    /// A `KHR_materials_variants` index (`ModelInfo::variant`).
    pub variant: Option<usize>,
    /// Multiplies the base colour (linear).
    pub tint: [f32; 4],
    /// 0..1 toward white (hit flash).
    pub flash: f32,
    /// Below 1 the model is alpha blended.
    pub opacity: f32,
    pub cast_shadow: bool,
    /// Bit `m` hides mesh `m` (meshes 64 and up can't be hidden).
    pub hidden_meshes: u64,
    /// Lights ignored, base colour shown (highlights, ghosts).
    pub unlit: bool,
    /// Added to `TEXCOORD_0` before sampling (scrolling water ripples).
    pub uv_offset: [f32; 2],
}

impl Default for DrawOpts<'_> {
    fn default() -> Self {
        DrawOpts { pose: None, variant: None, tint: [1.0; 4], flash: 0.0, opacity: 1.0, cast_shadow: true, hidden_meshes: 0, unlit: false, uv_offset: [0.0; 2] }
    }
}

use crate::anim::Pose;

/// GPU instance of one primitive draw (128 bytes): model matrix, tint, flags and offsets
/// into the joint palette, morph weights and the model's skin and morph data.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct Instance {
    pub model: [[f32; 4]; 4],
    pub tint: [f32; 4],
    /// flash, unlit (0/1), uv0 offset
    pub params: [f32; 4],
    /// joint base (u32::MAX: not skinned), skin data offset, morph data offset, vertex count
    pub idx0: [u32; 4],
    /// weights base, weights count, first vertex, 0
    pub idx1: [u32; 4],
}

pub(crate) const NO_JOINTS: u32 = u32::MAX;

/// One primitive to draw (filled in by `draw_model`, finished by the renderer).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Item {
    pub model: ModelId,
    /// Primitive index in the model (flattened over meshes).
    pub prim: u32,
    /// Material index, or u32::MAX for the default material.
    pub material: u32,
    /// Bounding-sphere group (one per `draw_model`).
    pub group: u32,
    pub blend: bool,
    pub shadow: bool,
    /// The transform mirrors, so the triangles wind the other way.
    pub mirrored: bool,
    /// The node's skin, or u32::MAX.
    pub skin: u32,
    pub inst: Instance,
}

/// A camera-facing particle, a ribbon segment or a world-space quad (72 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct QuadInst {
    pub a: [f32; 3],
    /// 0 world axes (a + x b + y c), 1 billboard (size, rot), 2 ribbon from a to b.
    pub kind: f32,
    pub b: [f32; 3],
    pub size: f32,
    pub c: [f32; 3],
    pub rot: f32,
    pub uv: [u16; 4],
    pub color: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct QuadBatch {
    pub tex: TexId,
    pub start: u32,
    pub end: u32,
}

/// The 3D part of a frame (feature `pbr`).
pub struct PbrScene {
    pub enabled: bool,
    pub camera: Camera,
    /// Background where nothing is drawn, linear (shown as is, like the fog colour). Alpha
    /// below 1 makes the view transparent there (render targets composited over the UI).
    pub clear: [f32; 4],
    pub backdrop: Option<Backdrop>,
    pub sun: DirLight,
    pub shadow: Shadow,
    /// A second, unshadowed directional light (rim or fill).
    pub fill: DirLight,
    /// Uniform ambient light, linear colour times brightness in cd/m² (Bevy's
    /// `GlobalAmbientLight::color * brightness`).
    pub ambient: Vec3,
    pub environment: Option<EnvId>,
    /// Scales the environment's radiance to cd/m² (Bevy's `EnvironmentMapLight::intensity`).
    pub env_intensity: f32,
    /// Turns the environment about +Y (radians).
    pub env_rotation: f32,
    /// Cleared every frame; at most `MAX_POINT_LIGHTS` are used.
    pub point_lights: Vec<PointLight>,
    pub fog: Fog,
    /// Exposure value at ISO 100 (Bevy's `Exposure::ev100`; 9.7 is Bevy's indoor default).
    pub ev100: f32,
    pub post: Post,
    /// Seconds, for animated effects.
    pub time: f32,
    pub(crate) items: Vec<Item>,
    pub(crate) groups: Vec<(Vec3, f32)>,
    /// Joint matrices as three rows each.
    pub(crate) palette: Vec<[f32; 4]>,
    /// (target index, weight bits).
    pub(crate) weights: Vec<[u32; 2]>,
    pub(crate) quads: Vec<QuadInst>,
    pub(crate) quad_batches: Vec<QuadBatch>,
    pub(crate) decals: Vec<QuadInst>,
    pub(crate) decal_batches: Vec<QuadBatch>,
    world: Vec<Mat4>,
    pal_base: Vec<u32>,
    mesh_weights: Vec<(u32, u32)>,
}

impl Default for PbrScene {
    fn default() -> Self {
        PbrScene {
            enabled: false,
            camera: Camera::default(),
            clear: [0.0, 0.0, 0.0, 1.0],
            backdrop: None,
            sun: DirLight { direction: Vec3::new(-0.4, 0.8, 0.45).normalize(), color: Vec3::ONE, illuminance: 3000.0 },
            shadow: Shadow::default(),
            fill: DirLight { direction: Vec3::new(0.3, 0.2, -1.0).normalize(), color: Vec3::ONE, illuminance: 0.0 },
            ambient: Vec3::splat(300.0),
            environment: None,
            env_intensity: 1000.0,
            env_rotation: 0.0,
            point_lights: Vec::with_capacity(MAX_POINT_LIGHTS),
            fog: Fog::default(),
            ev100: 9.7,
            post: Post::default(),
            time: 0.0,
            items: Vec::with_capacity(1024),
            groups: Vec::with_capacity(256),
            palette: Vec::with_capacity(4096),
            weights: Vec::with_capacity(1024),
            quads: Vec::with_capacity(1024),
            quad_batches: Vec::with_capacity(32),
            decals: Vec::with_capacity(256),
            decal_batches: Vec::with_capacity(16),
            world: Vec::with_capacity(256),
            pal_base: Vec::with_capacity(8),
            mesh_weights: Vec::with_capacity(16),
        }
    }
}

impl PbrScene {
    /// Clear this frame's draws, effects and point lights (settings stay).
    pub fn reset(&mut self) {
        self.enabled = false;
        self.items.clear();
        self.groups.clear();
        self.palette.clear();
        self.weights.clear();
        self.quads.clear();
        self.quad_batches.clear();
        self.decals.clear();
        self.decal_batches.clear();
        self.point_lights.clear();
    }

    /// Linear exposure from `ev100`.
    pub fn exposure(&self) -> f32 {
        1.0 / (1.2 * 2f32.powf(self.ev100))
    }

    /// Perspective camera from `eye` toward `target`, clip range 0.1 to 500.
    pub fn look(&mut self, eye: Vec3, target: Vec3, fov_y: f32, aspect: f32) {
        self.look_range(eye, target, fov_y, aspect, 0.1, 500.0);
    }

    pub fn look_range(&mut self, eye: Vec3, target: Vec3, fov_y: f32, aspect: f32, near: f32, far: f32) {
        self.camera.look_at(eye, target);
        // Reversed depth: near maps to 1, far to 0.
        self.camera.proj = directx::perspective(fov_y, aspect.max(0.01), far, near);
        self.camera.ortho = false;
        self.camera.near = near;
        self.camera.far = far;
    }

    /// Orthographic camera showing `height` world units vertically.
    pub fn ortho(&mut self, eye: Vec3, target: Vec3, height: f32, aspect: f32, near: f32, far: f32) {
        self.camera.look_at(eye, target);
        let (hh, hw) = (height * 0.5, height * 0.5 * aspect.max(0.01));
        self.camera.proj = directx::orthographic(-hw, hw, -hh, hh, far, near);
        self.camera.ortho = true;
        self.camera.near = near;
        self.camera.far = far;
    }

    /// Project a world point to pixels on a `w` x `h` view (y down). `None` behind the camera.
    pub fn to_screen(&self, p: Vec3, w: f32, h: f32) -> Option<(f32, f32)> {
        let c = self.camera.view_proj() * p.extend(1.0);
        if c.w <= 1e-6 {
            return None;
        }
        let n = c / c.w;
        Some(((n.x * 0.5 + 0.5) * w, (0.5 - n.y * 0.5) * h))
    }

    /// Ray through a pixel: (origin on the near plane, unit direction).
    pub fn screen_ray(&self, x: f32, y: f32, w: f32, h: f32) -> (Vec3, Vec3) {
        let inv = self.camera.view_proj().inverse();
        let nx = x / w * 2.0 - 1.0;
        let ny = 1.0 - y / h * 2.0;
        let near = inv.project_point3(Vec3::new(nx, ny, 1.0));
        let far = inv.project_point3(Vec3::new(nx, ny, 0.0));
        (near, (far - near).normalize_or(self.camera.forward))
    }

    /// Where a pixel's ray meets the plane through `point` with `normal`.
    pub fn screen_to_plane(&self, x: f32, y: f32, w: f32, h: f32, point: Vec3, normal: Vec3) -> Option<Vec3> {
        let (o, d) = self.screen_ray(x, y, w, h);
        let den = d.dot(normal);
        if den.abs() < 1e-6 {
            return None;
        }
        let t = (point - o).dot(normal) / den;
        (t >= 0.0).then(|| o + d * t)
    }

    /// Where a pixel's ray meets the ground plane y = `height`.
    pub fn screen_to_ground(&self, x: f32, y: f32, w: f32, h: f32, height: f32) -> Option<Vec3> {
        self.screen_to_plane(x, y, w, h, Vec3::new(0.0, height, 0.0), Vec3::Y)
    }

    /// Primitive draws recorded this frame.
    pub fn draws(&self) -> usize {
        self.items.len()
    }

    /// Draw a model at `transform`.
    pub fn draw_model(&mut self, model: &Model, transform: Mat4, opts: &DrawOpts) {
        if opts.opacity <= 0.0 {
            return;
        }
        let info = &*model.info;
        let world: &[Mat4] = match opts.pose {
            Some(pose) => {
                info.world_matrices(pose, &mut self.world);
                &self.world
            }
            None => &info.rest_world,
        };
        let (c, r) = if opts.pose.is_some() { info.posed_sphere(world) } else { info.sphere };
        let scale = transform.x_axis.truncate().length().max(transform.y_axis.truncate().length()).max(transform.z_axis.truncate().length());
        let group = self.groups.len() as u32;
        self.groups.push((transform.transform_point3(c), r * scale + 1e-3));
        // Joint palettes, as rows of the model-space joint matrices.
        self.pal_base.clear();
        for p in &info.palettes {
            self.pal_base.push((self.palette.len() / 3) as u32);
            for (&j, ibm) in p.joints.iter().zip(&p.inverse_bind) {
                let m = world[j] * *ibm;
                for row in 0..3 {
                    self.palette.push(m.row(row).into());
                }
            }
        }
        // Active morph weights per mesh.
        self.mesh_weights.clear();
        for m in &info.meshes {
            let base = self.weights.len() as u32;
            let n = m.default_weights.len();
            for k in 0..n {
                let w = opts.pose.map_or(m.default_weights[k], |p| p.weights.get(m.weight_offset + k).copied().unwrap_or(0.0));
                if w.abs() > 1e-4 {
                    self.weights.push([k as u32, w.to_bits()]);
                }
            }
            self.mesh_weights.push((base, self.weights.len() as u32 - base));
        }
        let blend_all = opts.opacity < 0.999;
        let mut tint = opts.tint;
        tint[3] *= opts.opacity.clamp(0.0, 1.0);
        let params = [opts.flash.clamp(0.0, 1.0), opts.unlit as u32 as f32, opts.uv_offset[0], opts.uv_offset[1]];
        for (ni, node) in info.nodes.iter().enumerate() {
            let Some(mi) = node.mesh.filter(|_| info.in_scene[ni]) else { continue };
            if mi < 64 && opts.hidden_meshes & (1 << mi) != 0 {
                continue;
            }
            let mesh = &info.meshes[mi];
            let skinned = node.skin.and_then(|s| info.skin_palette.get(s)).filter(|_| mesh.skinned);
            let (m, joint_base, det) = match skinned {
                Some((pal, joints)) => {
                    // The joints move a skinned mesh; a mirrored skeleton mirrors in all of them.
                    let p = &info.palettes[*pal];
                    let j = joints.first().map_or(1.0, |&j| (world[p.joints[j as usize]] * p.inverse_bind[j as usize]).determinant());
                    (transform, self.pal_base[*pal], transform.determinant() * j)
                }
                None => {
                    let m = transform * world[ni];
                    (m, NO_JOINTS, m.determinant())
                }
            };
            let (wb, wc) = self.mesh_weights[mi];
            for (k, pm) in mesh.prim_materials.iter().enumerate() {
                let material = pm.resolve(opts.variant);
                let blend = blend_all || material.is_some_and(|i| matches!(info.material_alpha.get(i), Some(crate::model::AlphaMode::Blend | crate::model::AlphaMode::Additive)));
                self.items.push(Item {
                    model: model.id,
                    prim: (mesh.first_prim + k) as u32,
                    material: material.map_or(u32::MAX, |i| i as u32),
                    group,
                    blend,
                    shadow: opts.cast_shadow,
                    mirrored: det < 0.0,
                    skin: node.skin.map_or(u32::MAX, |s| s as u32),
                    inst: Instance { model: m.to_cols_array_2d(), tint, params, idx0: [joint_base, 0, 0, 0], idx1: [wb, wc, 0, if blend_all { opts.opacity.clamp(0.0, 1.0) } else { 1.0f32 }.to_bits()] },
                });
            }
        }
    }

    fn push_quad(list: &mut Vec<QuadInst>, batches: &mut Vec<QuadBatch>, tex: TexId, q: QuadInst) {
        let n = list.len() as u32;
        match batches.last_mut() {
            Some(b) if b.tex == tex && b.end == n => b.end = n + 1,
            _ => batches.push(QuadBatch { tex, start: n, end: n + 1 }),
        }
        list.push(q);
    }

    /// A camera-facing particle of half-size `size`, turned by `rot`. `color` is linear and
    /// premultiplied; alpha 0 with colour adds light (fire, sparks), like sprites.
    pub fn particle(&mut self, tex: TexId, p: Vec3, size: f32, rot: f32, uv: Uv, color: [f32; 4]) {
        Self::push_quad(&mut self.quads, &mut self.quad_batches, tex, QuadInst { a: p.into(), kind: 1.0, b: [0.0; 3], size, c: [0.0; 3], rot, uv: uv.0, color });
    }

    /// A camera-facing strip from `a` to `b`, `width` wide (trails, beams, tracers). The
    /// texture's u runs across, v along.
    pub fn ribbon(&mut self, tex: TexId, a: Vec3, b: Vec3, width: f32, uv: Uv, color: [f32; 4]) {
        Self::push_quad(&mut self.quads, &mut self.quad_batches, tex, QuadInst { a: a.into(), kind: 2.0, b: b.into(), size: width * 0.5, c: [0.0; 3], rot: 0.0, uv: uv.0, color });
    }

    /// A quad in world space: `center` plus or minus the half-axes `u` and `v`.
    pub fn quad(&mut self, tex: TexId, center: Vec3, u: Vec3, v: Vec3, uv: Uv, color: [f32; 4]) {
        Self::push_quad(&mut self.quads, &mut self.quad_batches, tex, QuadInst { a: center.into(), kind: 0.0, b: u.into(), size: 1.0, c: v.into(), rot: 0.0, uv: uv.0, color });
    }

    /// A decal lying on the ground or a wall (tile highlights, rings, movement area): drawn
    /// after opaque models and before blended ones. Lift it a little off the surface.
    pub fn decal(&mut self, tex: TexId, center: Vec3, u: Vec3, v: Vec3, uv: Uv, color: [f32; 4]) {
        Self::push_quad(&mut self.decals, &mut self.decal_batches, tex, QuadInst { a: center.into(), kind: 0.0, b: u.into(), size: 1.0, c: v.into(), rot: 0.0, uv: uv.0, color });
    }

    /// Whether the view needs an alpha channel (transparent clear or a backdrop).
    pub(crate) fn needs_alpha(&self) -> bool {
        self.backdrop.is_some() || self.clear[3] < 0.999
    }
}

/// Scenes rendered into textures before the main view (`Frame::pbr_offscreen`).
#[derive(Default)]
pub struct PbrViews {
    pub(crate) pool: Vec<(TexId, PbrScene)>,
    pub(crate) used: usize,
}

impl PbrViews {
    pub(crate) fn reset(&mut self) {
        for (_, s) in &mut self.pool[..self.used] {
            s.reset();
        }
        self.used = 0;
    }

    /// The scene for `target` this frame (enabled). Slots are reused frame to frame in the
    /// order they are asked for, so settings carry over when the order stays the same.
    pub fn get(&mut self, target: TexId) -> &mut PbrScene {
        if self.used == self.pool.len() {
            self.pool.push((target, PbrScene::default()));
        }
        let slot = &mut self.pool[self.used];
        self.used += 1;
        slot.0 = target;
        slot.1.reset();
        slot.1.enabled = true;
        &mut slot.1
    }

    pub(crate) fn active(&self) -> &[(TexId, PbrScene)] {
        &self.pool[..self.used]
    }
}

/// Renderer settings (`Renderer::configure_pbr`). Defaults suit a phone.
#[derive(Clone, Copy, Debug)]
pub struct PbrConfig {
    /// Shadow map size: 1024, 2048 (default) or 4096.
    pub shadow_size: u32,
    /// 1 or 4 samples per pixel.
    pub msaa: u32,
    /// Largest bloom mip height (Bevy's `max_mip_dimension`, 512).
    pub bloom_size: u32,
}

impl Default for PbrConfig {
    fn default() -> Self {
        PbrConfig { shadow_size: 2048, msaa: 4, bloom_size: 512 }
    }
}

/// Light-space view-projection fitted to the shadow sphere, snapped to whole texels so
/// edges don't shimmer as the camera moves.
pub(crate) fn light_view_proj(sun: Vec3, s: &Shadow, size: u32) -> Mat4 {
    let dir = sun.normalize_or(Vec3::Y);
    let up = if dir.y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };
    let r = s.radius.max(0.01);
    let axis_x = up.cross(dir).normalize();
    let axis_y = dir.cross(axis_x).normalize();
    let texel = 2.0 * r / size as f32;
    let snap = |axis: Vec3| {
        let v = s.center.dot(axis);
        axis * ((v / texel).round() * texel - v)
    };
    let c = s.center + snap(axis_x) + snap(axis_y);
    let view = look_at_mat4(c + dir * (r * 3.0), c, up);
    let proj = directx::orthographic(-r, r, -r, r, 0.0, r * 6.0);
    proj * view
}

/// The six planes of a clip-space frustum (depth 0..1 either way round), pointing in.
pub(crate) fn frustum(m: Mat4) -> [Vec4; 6] {
    let (r0, r1, r2, r3) = (m.row(0), m.row(1), m.row(2), m.row(3));
    [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2].map(|p| p / p.truncate().length().max(1e-20))
}

#[inline]
pub(crate) fn sphere_outside(planes: &[Vec4; 6], c: Vec3, r: f32) -> bool {
    planes.iter().any(|p| p.truncate().dot(c) + p.w < -r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        assert_eq!(std::mem::size_of::<Instance>(), 128);
        assert_eq!(std::mem::size_of::<QuadInst>(), 72);
    }

    #[test]
    fn reversed_depth_and_picking() {
        let mut s = PbrScene::default();
        s.look(Vec3::new(0.0, 10.0, 10.0), Vec3::ZERO, 0.8, 1.5);
        let near = s.camera.view_proj().project_point3(Vec3::new(0.0, 9.0, 9.0));
        let far = s.camera.view_proj().project_point3(Vec3::new(0.0, -50.0, -50.0));
        assert!(near.z > far.z, "reversed: nearer is larger");
        let (x, y) = s.to_screen(Vec3::new(1.0, 0.0, -2.0), 1500.0, 1000.0).unwrap();
        let hit = s.screen_to_ground(x, y, 1500.0, 1000.0, 0.0).unwrap();
        assert!((hit - Vec3::new(1.0, 0.0, -2.0)).length() < 1e-3, "{hit}");
        s.ortho(Vec3::new(0.0, 10.0, 10.0), Vec3::ZERO, 12.0, 1.5, 0.1, 100.0);
        let (x, y) = s.to_screen(Vec3::new(2.0, 0.0, 1.0), 1500.0, 1000.0).unwrap();
        let hit = s.screen_to_ground(x, y, 1500.0, 1000.0, 0.0).unwrap();
        assert!((hit - Vec3::new(2.0, 0.0, 1.0)).length() < 1e-3, "{hit}");
        let f = frustum(s.camera.view_proj());
        assert!(!sphere_outside(&f, Vec3::ZERO, 0.1));
        assert!(sphere_outside(&f, Vec3::new(0.0, 10.0, 200.0), 1.0));
    }

    #[test]
    fn shadow_fit_covers_sphere() {
        let s = Shadow { center: Vec3::new(3.0, 0.0, -2.0), radius: 10.0, ..Default::default() };
        let m = light_view_proj(Vec3::new(-0.5, 0.7, 0.3), &s, 2048);
        for p in [Vec3::new(13.0, 0.0, -2.0), Vec3::new(3.0, 10.0, -2.0), Vec3::new(3.0, -10.0, -2.0), Vec3::new(3.0, 0.0, 8.0)] {
            let c = m.project_point3(p);
            assert!(c.x.abs() <= 1.01 && c.y.abs() <= 1.01 && (0.0..=1.0).contains(&c.z), "{p} -> {c}");
        }
    }

    #[test]
    fn bloom_blend_matches_bevy() {
        // Bevy 0.20 compute_blend_factor with Bloom::NATURAL at mip 0 of 7: intensity only.
        let b = Bloom::default();
        assert!((b.blend_factor(0.0, 7.0) - 0.15).abs() < 1e-6);
        assert!(b.blend_factor(7.0, 7.0) > 0.15);
    }
}
