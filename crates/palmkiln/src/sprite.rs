//! Per-frame draw list. Everything on screen is an instanced quad; a frame is
//! one contiguous instance buffer split into batches by (texture, camera).

use bytemuck::{Pod, Zeroable};

/// 32-byte instance. `color` is premultiplied RGBA8; alpha 0 with non-zero
/// RGB gives additive blending (glows, muzzle flashes) for free.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Sprite {
    /// Centre of the quad.
    pub pos: [f32; 2],
    pub size: [f32; 2],
    /// u0, v0, u1, v1 as unorm16.
    pub uv: [u16; 4],
    pub color: [u8; 4],
    /// Rotation in radians around the centre.
    pub rot: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uv(pub [u16; 4]);

impl Uv {
    pub const FULL: Uv = Uv([0, 0, 65535, 65535]);

    pub fn from_px(x: u32, y: u32, w: u32, h: u32, tex_w: u32, tex_h: u32) -> Uv {
        let f = |v: u32, d: u32| ((v as f64 / d as f64) * 65535.0).round() as u16;
        Uv([f(x, tex_w), f(y, tex_h), f(x + w, tex_w), f(y + h, tex_h)])
    }

    /// Mirror horizontally.
    pub fn flip_x(self) -> Uv {
        Uv([self.0[2], self.0[1], self.0[0], self.0[3]])
    }
}

/// Premultiplied colour helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba(pub [u8; 4]);

impl Rgba {
    pub const WHITE: Rgba = Rgba([255, 255, 255, 255]);
    pub const BLACK: Rgba = Rgba([0, 0, 0, 255]);
    pub const CLEAR: Rgba = Rgba([0, 0, 0, 0]);

    /// Straight-alpha input, stored premultiplied.
    pub fn new(r: u8, g: u8, b: u8, a: u8) -> Rgba {
        let m = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
        Rgba([m(r), m(g), m(b), a])
    }

    pub fn rgb(r: u8, g: u8, b: u8) -> Rgba {
        Rgba([r, g, b, 255])
    }

    pub fn hex(v: u32) -> Rgba {
        Rgba::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }

    /// Additive: adds light without occluding.
    pub fn additive(r: u8, g: u8, b: u8) -> Rgba {
        Rgba([r, g, b, 0])
    }

    /// Scale opacity (works for both normal and additive colours).
    pub fn fade(self, f: f32) -> Rgba {
        let f = f.clamp(0.0, 1.0);
        let s = |c: u8| (c as f32 * f) as u8;
        Rgba([s(self.0[0]), s(self.0[1]), s(self.0[2]), s(self.0[3])])
    }

    pub fn mul_rgb(self, f: f32) -> Rgba {
        let s = |c: u8| (c as f32 * f).min(255.0) as u8;
        Rgba([s(self.0[0]), s(self.0[1]), s(self.0[2]), self.0[3]])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TexId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cam {
    World,
    Ui,
}

#[derive(Clone, Copy, Debug)]
pub struct Batch {
    pub tex: TexId,
    pub cam: Cam,
    pub start: u32,
    pub end: u32,
}

/// Maps a camera space to clip space: clip = p * scale + offset.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct CamUniform {
    pub scale: [f32; 2],
    pub offset: [f32; 2],
}

/// A terrain drawn under every layer (see `Renderer::create_terrain`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TerrainDraw {
    pub id: u32,
    /// Seconds, for animated materials (water).
    pub time: f32,
}

pub struct Frame {
    pub clear: [f64; 4],
    pub terrain: Option<TerrainDraw>,
    pub world: CamUniform,
    pub ui: CamUniform,
    pub sprites: Vec<Sprite>,
    pub batches: Vec<Batch>,
    /// 3D scene drawn under the terrain and sprites when `scene.enabled` (feature `3d`).
    #[cfg(feature = "3d")]
    pub scene: crate::gfx3d::Scene,
    /// Physically based 3D view drawn under the terrain and sprites when `pbr.enabled`
    /// (feature `pbr`), over `scene`.
    #[cfg(feature = "pbr")]
    pub pbr: crate::pbr::PbrScene,
    /// Scenes rendered into textures before the main view (`pbr_offscreen`).
    #[cfg(feature = "pbr")]
    pub pbr_views: crate::pbr::PbrViews,
}

impl Default for Frame {
    fn default() -> Self {
        Frame {
            clear: [0.0, 0.0, 0.0, 1.0],
            terrain: None,
            world: CamUniform::default(),
            ui: CamUniform::default(),
            sprites: Vec::with_capacity(32 * 1024),
            batches: Vec::with_capacity(64),
            #[cfg(feature = "3d")]
            scene: Default::default(),
            #[cfg(feature = "pbr")]
            pbr: Default::default(),
            #[cfg(feature = "pbr")]
            pbr_views: Default::default(),
        }
    }
}

impl Frame {
    pub fn reset(&mut self) {
        self.sprites.clear();
        self.batches.clear();
        self.terrain = None;
        #[cfg(feature = "3d")]
        self.scene.reset();
        #[cfg(feature = "pbr")]
        {
            self.pbr.reset();
            self.pbr_views.reset();
        }
    }

    /// A 3D scene rendered into `target` (from `Renderer::create_render_target`) before the
    /// main view, this frame (feature `pbr`). Draw `target` as a sprite texture.
    #[cfg(feature = "pbr")]
    pub fn pbr_offscreen(&mut self, target: TexId) -> &mut crate::pbr::PbrScene {
        self.pbr_views.get(target)
    }

    /// Start (or continue) a batch drawing with `tex` in camera space `cam`.
    pub fn layer(&mut self, tex: TexId, cam: Cam) {
        let n = self.sprites.len() as u32;
        if let Some(b) = self.batches.last_mut() {
            if b.tex == tex && b.cam == cam {
                return;
            }
            if b.start == b.end && b.end == n {
                b.tex = tex;
                b.cam = cam;
                return;
            }
        }
        self.batches.push(Batch { tex, cam, start: n, end: n });
    }

    #[inline]
    pub fn push(&mut self, s: Sprite) {
        self.sprites.push(s);
        if let Some(b) = self.batches.last_mut() {
            b.end = self.sprites.len() as u32;
        }
    }

    #[inline]
    pub fn quad(&mut self, cx: f32, cy: f32, w: f32, h: f32, uv: Uv, color: Rgba) {
        self.push(Sprite { pos: [cx, cy], size: [w, h], uv: uv.0, color: color.0, rot: 0.0 });
    }

    #[inline]
    pub fn quad_rot(&mut self, cx: f32, cy: f32, w: f32, h: f32, rot: f32, uv: Uv, color: Rgba) {
        self.push(Sprite { pos: [cx, cy], size: [w, h], uv: uv.0, color: color.0, rot });
    }

    /// Axis-aligned rect by top-left corner.
    #[inline]
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, uv: Uv, color: Rgba) {
        self.quad(x + w * 0.5, y + h * 0.5, w, h, uv, color);
    }

    /// Line segment as a rotated quad.
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, uv: Uv, color: Rgba) {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-5 {
            return;
        }
        self.quad_rot((x0 + x1) * 0.5, (y0 + y1) * 0.5, len, width, dy.atan2(dx), uv, color);
    }
}
