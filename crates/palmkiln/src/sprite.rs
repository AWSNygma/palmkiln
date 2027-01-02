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

/// How a layer's sprites combine with what is under them. Colours are premultiplied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Blend {
    /// Normal transparency (and additive for colours with alpha 0, as always).
    #[default]
    Alpha,
    /// Adds light: glows, fire, lasers.
    Add,
    /// Darkens by the sprite's colour: shadows, tints, stains.
    Multiply,
    /// Lightens without blowing out: haze, soft light.
    Screen,
}

impl Blend {
    pub const ALL: [Blend; 4] = [Blend::Alpha, Blend::Add, Blend::Multiply, Blend::Screen];
}

/// A sprite fragment shader made with `Renderer::create_sprite_shader`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShaderId(pub u32);

/// Blend mode, shader and the shader's eight parameters for the layers that follow
/// (`Frame::set_material`), like Godot's `CanvasItemMaterial` and canvas shaders.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpriteMaterial {
    pub blend: Blend,
    pub shader: Option<ShaderId>,
    /// `params.a` and `params.b` in the shader.
    pub params: [f32; 8],
}

impl SpriteMaterial {
    pub fn blend(blend: Blend) -> SpriteMaterial {
        SpriteMaterial { blend, ..SpriteMaterial::default() }
    }

    pub fn shader(shader: ShaderId, params: [f32; 8]) -> SpriteMaterial {
        SpriteMaterial { shader: Some(shader), params, ..SpriteMaterial::default() }
    }
}

/// Most materials a frame can use; later `set_material` calls reuse the last one.
pub const MAX_MATERIALS: usize = 256;

#[derive(Clone, Copy, Debug)]
pub struct Batch {
    pub tex: TexId,
    pub cam: Cam,
    pub start: u32,
    pub end: u32,
    /// Scissor rectangle in drawable pixels (`x, y, w, h`), from `Frame::set_clip`.
    pub clip: Option<[u32; 4]>,
    /// Index into `Frame::materials` (0 is the default: alpha blending, no shader).
    pub material: u16,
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
    /// Clip rectangle for the layers that follow (`set_clip`).
    clip: Option<[u32; 4]>,
    /// Bloom, grading and vignette for the world (`end_world`); persists between frames.
    pub post: crate::post2d::Post2D,
    /// 2D lights and shadows for the world; lights and occluders clear every frame.
    pub lights: crate::post2d::Lights2D,
    /// The first batch after the lit part of the world (`end_lit`).
    lit_end: Option<usize>,
    /// The first batch after the world (`end_world`).
    world_end: Option<usize>,
    /// Materials used this frame; the first is always the default.
    materials: Vec<SpriteMaterial>,
    /// The material for the layers that follow (`set_material`).
    material: u16,
    /// Named, tappable regions the game drew this frame (`Frame::target`): input scripts
    /// tap them by name, `PK_DUMP` lists them and VoiceOver reads them.
    pub targets: Vec<Target>,
    /// Text drawn this frame and where, when something is reading it (`PK_DUMP`,
    /// `PK_CONTROL`); empty otherwise, so recording costs nothing in normal play.
    pub texts: Vec<DrawnText>,
    /// Record `texts` this frame (set by the engine).
    pub record_text: bool,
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

/// What kind of control a [`Target`] is, for VoiceOver (its traits) and `PK_DUMP`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Role {
    /// Anything tappable without a more specific role (a unit, a map tile).
    #[default]
    Other,
    Button,
    /// An on/off switch; `value` is `"on"` or `"off"`.
    Toggle,
    /// A slider: VoiceOver's swipe up and down adjust it.
    Adjustable,
    TextField,
    /// Text that can't be activated, listed for VoiceOver.
    Text,
    Header,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Other => "other",
            Role::Button => "button",
            Role::Toggle => "toggle",
            Role::Adjustable => "adjustable",
            Role::TextField => "text_field",
            Role::Text => "text",
            Role::Header => "header",
        }
    }
}

/// A named region of the screen the player can tap: a button, a unit, a menu item.
/// Made with `Frame::target`, so fields may be added.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// Stable name for scripts and agents, such as `"menu.play"` or `"unit.3"`.
    pub name: String,
    /// Drawable pixels: x, y (top left), width, height.
    pub rect: [f32; 4],
    /// What a person would read or hear (VoiceOver); defaults to nothing.
    pub label: Option<String>,
    /// Can be activated now (a disabled button is still listed, with `enabled: false`).
    pub enabled: bool,
    pub role: Role,
    /// Current value read after the label (`"on"`, `"40%"`, a field's text).
    pub value: Option<String>,
}

impl Target {
    /// Set what VoiceOver reads (chain after `Frame::target`).
    pub fn labeled(&mut self, label: &str) -> &mut Target {
        self.label = Some(label.to_string());
        self
    }

    pub fn with_role(&mut self, role: Role) -> &mut Target {
        self.role = role;
        self
    }

    pub fn with_value(&mut self, value: &str) -> &mut Target {
        self.value = Some(value.to_string());
        self
    }

    pub fn center(&self) -> [f32; 2] {
        [self.rect[0] + self.rect[2] * 0.5, self.rect[1] + self.rect[3] * 0.5]
    }
}

/// A piece of text drawn this frame (`Frame::texts`).
#[derive(Clone, Debug, PartialEq)]
pub struct DrawnText {
    pub text: String,
    /// Drawable pixels: x, y, width, height of what was drawn.
    pub rect: [f32; 4],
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
            clip: None,
            post: Default::default(),
            lights: Default::default(),
            lit_end: None,
            world_end: None,
            materials: vec![SpriteMaterial::default()],
            material: 0,
            targets: Vec::new(),
            texts: Vec::new(),
            record_text: false,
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
        self.clip = None;
        self.lights.reset();
        self.lit_end = None;
        self.world_end = None;
        self.materials.truncate(1);
        self.material = 0;
        self.targets.clear();
        self.texts.clear();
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

    /// Name a tappable region (drawable pixels, top-left `x, y`, size `w, h`) for input
    /// scripts, `PK_DUMP` and VoiceOver. Cheap; call it where the button is drawn.
    pub fn target(&mut self, name: &str, x: f32, y: f32, w: f32, h: f32) -> &mut Target {
        self.targets.push(Target { name: name.to_string(), rect: [x, y, w, h], label: None, enabled: true, role: Role::Other, value: None });
        self.targets.last_mut().expect("just pushed")
    }

    /// The target named `name` this frame, if any.
    pub fn find_target(&self, name: &str) -> Option<&Target> {
        self.targets.iter().rev().find(|t| t.name == name)
    }

    /// Record text drawn at a rectangle (only while `record_text` is on). The engine's text
    /// and bitmap font call this; games drawing text another way can too.
    pub fn note_text(&mut self, text: &str, x: f32, y: f32, w: f32, h: f32) {
        if self.record_text && !text.is_empty() {
            self.texts.push(DrawnText { text: text.to_string(), rect: [x, y, w, h] });
        }
    }

    /// Start (or continue) a batch drawing with `tex` in camera space `cam`.
    pub fn layer(&mut self, tex: TexId, cam: Cam) {
        let n = self.sprites.len() as u32;
        let (clip, material) = (self.clip, self.material);
        if let Some(b) = self.batches.last_mut() {
            if b.tex == tex && b.cam == cam && b.clip == clip && b.material == material {
                return;
            }
            if b.start == b.end && b.end == n {
                b.tex = tex;
                b.cam = cam;
                b.clip = clip;
                b.material = material;
                return;
            }
        }
        self.batches.push(Batch { tex, cam, start: n, end: n, clip, material });
    }

    /// Clip what follows to a rectangle in drawable pixels (`[x, y, w, h]`, the same space
    /// as `ctx.screen` and touch positions), or stop clipping with `None`. The current layer
    /// continues with the new clip, and later `layer` calls keep it until it changes, so a
    /// scrolling panel is `set_clip(Some(panel))`, its contents, `set_clip(None)`.
    /// Fractional edges round outward to whole pixels; a rect off the screen hides its sprites.
    pub fn set_clip(&mut self, rect: Option<[f32; 4]>) {
        let clip = rect.map(|[x, y, w, h]| {
            let (x0, y0) = (x.floor().max(0.0), y.floor().max(0.0));
            let (x1, y1) = ((x + w).ceil().max(x0), (y + h).ceil().max(y0));
            [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32]
        });
        if clip == self.clip {
            return;
        }
        self.clip = clip;
        if let Some(b) = self.batches.last().copied() {
            self.layer(b.tex, b.cam);
        }
    }

    /// Blend mode, shader and parameters for what follows (the current layer continues with
    /// it, like `set_clip`); `SpriteMaterial::default()` goes back to normal drawing. Each
    /// different material splits the layer into another draw call.
    pub fn set_material(&mut self, m: SpriteMaterial) {
        if self.materials[self.material as usize] == m {
            return;
        }
        let i = match self.materials.iter().position(|x| *x == m) {
            Some(i) => i,
            None if self.materials.len() < MAX_MATERIALS => {
                self.materials.push(m);
                self.materials.len() - 1
            }
            None => {
                // Out of slots: reuse the last one (the frame looks wrong, but draws).
                let last = self.materials.len() - 1;
                self.materials[last] = m;
                last
            }
        };
        self.material = i as u16;
        if let Some(b) = self.batches.last().copied() {
            self.layer(b.tex, b.cam);
        }
    }

    /// `set_material` with only a blend mode.
    pub fn set_blend(&mut self, blend: Blend) {
        self.set_material(SpriteMaterial::blend(blend));
    }

    /// Mark the end of the world: 2D lights and post-processing apply to what was drawn
    /// before this, and what follows (the HUD) is drawn after them, unlit. Without it they
    /// apply to everything.
    pub fn end_world(&mut self) {
        if self.world_end.is_none() {
            self.world_end = Some(self.split());
        }
    }

    /// Mark the end of the lit world: what follows, up to `end_world`, glows. 2D lights and
    /// line of sight don't darken it, and bloom and grading still apply. For muzzle flashes,
    /// screens, eyes in the dark. Without it the lights reach everything in the world.
    pub fn end_lit(&mut self) {
        if self.lit_end.is_none() && self.world_end.is_none() {
            self.lit_end = Some(self.split());
        }
    }

    /// Make sure what follows starts a new batch, and say which.
    fn split(&mut self) -> usize {
        let n = self.sprites.len() as u32;
        match self.batches.last().copied() {
            Some(b) if b.end > b.start => {
                self.batches.push(Batch { start: n, end: n, ..b });
                self.batches.len() - 1
            }
            Some(_) => self.batches.len() - 1,
            None => 0,
        }
    }

    /// The first batch after `end_world`, if it was called.
    pub fn world_end(&self) -> Option<usize> {
        self.world_end
    }

    /// The first batch the lights don't reach, if `end_lit` was called.
    pub fn lit_end(&self) -> Option<usize> {
        self.lit_end
    }

    /// The materials this frame uses (`Batch::material` indexes it).
    pub fn materials(&self) -> &[SpriteMaterial] {
        &self.materials
    }

    /// The clip set by `set_clip`, in whole pixels.
    pub fn clip(&self) -> Option<[u32; 4]> {
        self.clip
    }

    /// `layer` with a clip rectangle (see `set_clip`); the clip stays for later layers.
    pub fn layer_clipped(&mut self, tex: TexId, cam: Cam, rect: [f32; 4]) {
        self.set_clip(Some(rect));
        self.layer(tex, cam);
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

    /// A nine-slice panel (Godot's `NinePatchRect`): the source `uv` region of a texture
    /// `tex_w` x `tex_h` pixels is split by `border` (left, top, right, bottom, in source
    /// pixels); corners keep their size times `scale`, edges stretch along one axis and the
    /// centre stretches both. Draws nine quads at (`x`, `y`) of size `w` x `h`.
    #[allow(clippy::too_many_arguments)]
    pub fn nine_slice(&mut self, x: f32, y: f32, w: f32, h: f32, uv: Uv, tex_w: u32, tex_h: u32, border: [f32; 4], scale: f32, color: Rgba) {
        let [u0, v0, u1, v1] = uv.0.map(|v| v as f32 / 65535.0);
        let (tw, th) = (tex_w as f32, tex_h as f32);
        let [bl, bt, br, bb] = border;
        // Source cuts in UV space, destination cuts in pixels (corners shrink if the panel
        // is smaller than its borders).
        let su = [u0, u0 + bl / tw, u1 - br / tw, u1];
        let sv = [v0, v0 + bt / th, v1 - bb / th, v1];
        let fit = |a: f32, b: f32, len: f32| {
            let (a, b) = (a * scale, b * scale);
            let k = if a + b > len && a + b > 0.0 { len / (a + b) } else { 1.0 };
            (a * k, b * k)
        };
        let (dl, dr) = fit(bl, br, w);
        let (dt, db) = fit(bt, bb, h);
        let dx = [x, x + dl, x + w - dr, x + w];
        let dy = [y, y + dt, y + h - db, y + h];
        let q = |f: f32| (f.clamp(0.0, 1.0) * 65535.0).round() as u16;
        for j in 0..3 {
            for i in 0..3 {
                let (qw, qh) = (dx[i + 1] - dx[i], dy[j + 1] - dy[j]);
                if qw <= 0.0 || qh <= 0.0 {
                    continue;
                }
                let part = Uv([q(su[i]), q(sv[j]), q(su[i + 1]), q(sv[j + 1])]);
                self.rect(dx[i], dy[j], qw, qh, part, color);
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_splits_batches_and_layer_keeps_it() {
        let mut f = Frame::default();
        let (a, b) = (TexId(1), TexId(2));
        f.layer(a, Cam::Ui);
        f.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        f.set_clip(Some([10.2, 20.0, 30.5, 40.0]));
        f.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        f.layer(b, Cam::Ui);
        f.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        f.set_clip(None);
        f.layer(a, Cam::Ui);
        f.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        let got: Vec<_> = f.batches.iter().map(|b| (b.tex, b.start, b.end, b.clip)).collect();
        let c = Some([10, 20, 31, 40]);
        assert_eq!(got, vec![(a, 0, 1, None), (a, 1, 2, c), (b, 2, 3, c), (a, 3, 4, None)]);
        // Without clips, layers merge as before.
        let mut g = Frame::default();
        g.layer(a, Cam::Ui);
        g.set_clip(None);
        g.layer(a, Cam::Ui);
        g.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        assert_eq!(g.batches.len(), 1);
        g.reset();
        assert_eq!(g.clip(), None);
    }

    #[test]
    fn materials_split_batches_and_reset() {
        let mut f = Frame::default();
        let a = TexId(1);
        f.layer(a, Cam::World);
        f.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        f.set_blend(Blend::Add);
        f.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        f.set_material(SpriteMaterial::shader(ShaderId(3), [1.0; 8]));
        f.layer(a, Cam::World);
        f.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        f.set_blend(Blend::Add);
        f.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        f.set_material(SpriteMaterial::default());
        f.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        let got: Vec<_> = f.batches.iter().map(|b| (b.start, b.end, b.material)).collect();
        assert_eq!(got, vec![(0, 1, 0), (1, 2, 1), (2, 3, 2), (3, 4, 1), (4, 5, 0)], "an earlier material is reused");
        assert_eq!(f.materials().len(), 3);
        f.reset();
        assert_eq!(f.materials().len(), 1);
        // Setting the same material again changes nothing.
        f.layer(a, Cam::World);
        f.set_material(SpriteMaterial::default());
        f.quad(0.0, 0.0, 1.0, 1.0, Uv::FULL, Rgba::WHITE);
        assert_eq!(f.batches.len(), 1);
    }
}
