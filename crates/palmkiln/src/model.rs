//! Models on the CPU (feature `pbr`): glTF 2.0 scenes with node hierarchies, skinned and
//! morphing meshes, animation clips, metallic-roughness materials, material variants and
//! textures (PNG, KTX2 with Zstandard, RGBA8 / ASTC 4x4 / BC7).
//!
//! [`ModelData::from_glb`] reads a whole `.glb` and does all the slow work (decoding images,
//! building mips, generating tangents), so call it on a worker thread; `ModelData` is
//! `Send`. Edit it if you like (repaint `images`, swap materials), then upload it on the
//! main thread with `Renderer::upload_model`, which returns a [`Model`]: a cheap handle that
//! keeps the [`ModelInfo`] (nodes, clips, skins, bounds, names) after the CPU data is gone.
//!
//! Games can build `ModelData` in code too (ground, cliffs, decals): [`ModelData::single`]
//! wraps one [`Primitive`] and a [`Material`].
//!
//! Follows the glTF 2.0 specification (<https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html>):
//! skinned meshes ignore the transform of the node they hang on (§3.7.3.3), texture
//! coordinates have their origin at the top left, normal textures are +Y up (OpenGL), base
//! colour and emissive textures are sRGB and everything else is linear, and missing
//! tangents are generated with MikkTSpace (§3.7.2.1; `bevy_mikktspace`, a safe port of
//! Mikkelsen's reference code). Material variants follow `KHR_materials_variants`
//! (<https://github.com/KhronosGroup/glTF/tree/main/extensions/2.0/Khronos/KHR_materials_variants>).

use glam::{Mat4, Quat, Vec3};
use std::sync::Arc;

// ------------------------------------------------------------------ textures

/// How a texture's texels are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TexelFormat {
    /// 8-bit RGBA, straight (not premultiplied) alpha.
    Rgba8,
    /// ASTC with 4x4 blocks (16 bytes per block). Needs `TEXTURE_COMPRESSION_ASTC` on the
    /// GPU (every Apple GPU since A8 and Apple silicon Macs); decoded on the CPU otherwise.
    Astc4x4,
    /// BC7 (16 bytes per 4x4 block). Uploaded only where the GPU supports BC compression.
    Bc7,
    /// Shared-exponent RGB float (`RGB9E5`), 4 bytes per texel.
    Rgb9e5,
    /// 16-bit float RGBA, 8 bytes per texel.
    Rgba16f,
}

impl TexelFormat {
    /// Bytes of one `w` x `h` level.
    pub fn level_bytes(self, w: u32, h: u32) -> usize {
        let (w, h) = (w as usize, h as usize);
        match self {
            TexelFormat::Rgba8 | TexelFormat::Rgb9e5 => w * h * 4,
            TexelFormat::Rgba16f => w * h * 8,
            TexelFormat::Astc4x4 | TexelFormat::Bc7 => w.div_ceil(4) * h.div_ceil(4) * 16,
        }
    }

    pub fn is_compressed(self) -> bool {
        matches!(self, TexelFormat::Astc4x4 | TexelFormat::Bc7)
    }
}

/// A texture on the CPU: level 0 first, then its mips.
#[derive(Clone, Debug)]
pub struct TextureData {
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// 1 for 2D textures.
    pub depth: u32,
    pub format: TexelFormat,
    /// Colour data (base colour, emissive): stored with the sRGB transfer, and mips are
    /// averaged in linear light. Set from how materials use the image.
    pub srgb: bool,
    pub levels: Vec<Vec<u8>>,
}

impl TextureData {
    /// An RGBA8 texture (straight alpha) with its full mip chain.
    pub fn rgba8(name: &str, width: u32, height: u32, pixels: Vec<u8>, srgb: bool) -> TextureData {
        assert_eq!(pixels.len(), (width * height * 4) as usize, "pixel count");
        let mut t = TextureData { name: name.to_string(), width, height, depth: 1, format: TexelFormat::Rgba8, srgb, levels: vec![pixels] };
        t.rebuild_mips();
        t
    }

    /// A 1x1 texture of one colour (straight RGBA8).
    pub fn solid(rgba: [u8; 4], srgb: bool) -> TextureData {
        TextureData::rgba8("solid", 1, 1, rgba.to_vec(), srgb)
    }

    /// Number of mip levels a full chain has for this size.
    pub fn full_chain(&self) -> u32 {
        32 - self.width.max(self.height).max(1).leading_zeros()
    }

    /// Recompute every mip from level 0 (2x2 box filter; in linear light when `srgb`).
    /// Call it after painting into `levels[0]` of an RGBA8 texture. Compressed textures
    /// keep the levels they came with.
    pub fn rebuild_mips(&mut self) {
        if self.format != TexelFormat::Rgba8 || self.depth != 1 {
            return;
        }
        self.levels.truncate(1);
        let (mut w, mut h) = (self.width, self.height);
        while w > 1 || h > 1 {
            let next = downsample_rgba(self.levels.last().unwrap(), w, h, self.srgb);
            w = (w / 2).max(1);
            h = (h / 2).max(1);
            self.levels.push(next);
        }
    }

    /// The texture as RGBA8 with mips (ASTC is decoded on the CPU). `None` for formats this
    /// can't decode (BC7, float).
    pub fn to_rgba8(&self) -> Option<TextureData> {
        match self.format {
            TexelFormat::Rgba8 => Some(self.clone()),
            TexelFormat::Astc4x4 => {
                let (w, h) = (self.width, self.height);
                let mut px = vec![0u8; (w * h * 4) as usize];
                astc_decode::astc_decode(&self.levels[0][..], w, h, astc_decode::Footprint::ASTC_4X4, |x, y, c| {
                    let i = ((y * w + x) * 4) as usize;
                    px[i..i + 4].copy_from_slice(&c);
                })
                .ok()?;
                let mut t = TextureData { name: self.name.clone(), width: w, height: h, depth: 1, format: TexelFormat::Rgba8, srgb: self.srgb, levels: vec![px] };
                t.rebuild_mips();
                Some(t)
            }
            _ => None,
        }
    }

    /// Bytes of all levels.
    pub fn bytes(&self) -> usize {
        self.levels.iter().map(|l| l.len()).sum()
    }
}

/// sRGB transfer functions as tables (8-bit in, 12-bit out).
struct SrgbTables {
    to_linear: [f32; 256],
    to_srgb: Vec<u8>,
}

fn srgb_tables() -> &'static SrgbTables {
    static T: std::sync::OnceLock<SrgbTables> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut to_linear = [0.0; 256];
        for (i, v) in to_linear.iter_mut().enumerate() {
            *v = srgb_to_linear(i as f32 / 255.0);
        }
        let to_srgb = (0..4096).map(|i| (linear_to_srgb(i as f32 / 4095.0) * 255.0 + 0.5) as u8).collect();
        SrgbTables { to_linear, to_srgb }
    })
}

/// sRGB electro-optical transfer (IEC 61966-2-1).
pub fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

pub fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// An sRGB colour (0..1 per channel) in linear light.
pub fn srgb(r: f32, g: f32, b: f32) -> Vec3 {
    Vec3::new(srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b))
}

/// Halve a straight-alpha RGBA8 level with a 2x2 box filter. Colour channels are weighted
/// by alpha so transparent texels don't bleed their (often black) colour into the edge.
fn downsample_rgba(src: &[u8], w: u32, h: u32, srgb: bool) -> Vec<u8> {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let t = srgb_tables();
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        for x in 0..nw {
            let mut acc = [0.0f32; 4];
            let mut plain = [0.0f32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let sx = (2 * x + dx).min(w - 1);
                let sy = (2 * y + dy).min(h - 1);
                let i = ((sy * w + sx) * 4) as usize;
                let a = src[i + 3] as f32 / 255.0;
                for c in 0..3 {
                    let v = if srgb { t.to_linear[src[i + c] as usize] } else { src[i + c] as f32 / 255.0 };
                    acc[c] += v * a;
                    plain[c] += v;
                }
                acc[3] += a;
            }
            let o = ((y * nw + x) * 4) as usize;
            for c in 0..3 {
                let v = if acc[3] > 1e-4 { acc[c] / acc[3] } else { plain[c] * 0.25 };
                out[o + c] = if srgb { t.to_srgb[(v.clamp(0.0, 1.0) * 4095.0 + 0.5) as usize] } else { (v * 255.0 + 0.5) as u8 };
            }
            out[o + 3] = (acc[3] * 0.25 * 255.0 + 0.5) as u8;
        }
    }
    out
}

/// Decode an embedded image: PNG (straight alpha) or KTX2.
pub fn decode_image(bytes: &[u8]) -> Result<TextureData, String> {
    if crate::ktx2::is_ktx2(bytes) {
        return crate::ktx2::decode(bytes);
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
        dec.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = dec.read_info().map_err(|e| e.to_string())?;
        let mut buf = vec![0; reader.output_buffer_size().ok_or("png too large")?];
        let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
        let (w, h) = (info.width, info.height);
        let src = &buf[..info.buffer_size()];
        let mut px = vec![0u8; (w * h * 4) as usize];
        match info.color_type {
            png::ColorType::Rgba => px.copy_from_slice(src),
            png::ColorType::Rgb => {
                for (d, s) in px.chunks_exact_mut(4).zip(src.chunks_exact(3)) {
                    d.copy_from_slice(&[s[0], s[1], s[2], 255]);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for (d, s) in px.chunks_exact_mut(4).zip(src.chunks_exact(2)) {
                    d.copy_from_slice(&[s[0], s[0], s[0], s[1]]);
                }
            }
            png::ColorType::Grayscale => {
                for (d, s) in px.chunks_exact_mut(4).zip(src.iter()) {
                    d.copy_from_slice(&[*s, *s, *s, 255]);
                }
            }
            png::ColorType::Indexed => return Err("indexed png was not expanded".into()),
        }
        return Ok(TextureData { name: String::new(), width: w, height: h, depth: 1, format: TexelFormat::Rgba8, srgb: false, levels: vec![px] });
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return Err("JPEG images are not supported; convert to PNG or KTX2".into());
    }
    Err("unknown image format".into())
}

// ------------------------------------------------------------------ meshes

/// One vertex of a model primitive. Colours are linear RGBA (glTF `COLOR_0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    /// xyz tangent, w = bitangent sign (glTF `TANGENT`).
    pub tangent: [f32; 4],
    /// `TEXCOORD_0`.
    pub uv: [f32; 2],
    /// `TEXCOORD_1` (zero when the file has none).
    pub uv1: [f32; 2],
    pub color: [f32; 4],
}

impl Default for Vertex {
    fn default() -> Self {
        Vertex { pos: [0.0; 3], normal: [0.0, 1.0, 0.0], tangent: [1.0, 0.0, 0.0, 1.0], uv: [0.0; 2], uv1: [0.0; 2], color: [1.0; 4] }
    }
}

/// Up to four joint influences of a skinned vertex (`JOINTS_0`, `WEIGHTS_0`). Joint indices
/// index the skin's `joints`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SkinVertex {
    pub joints: [u16; 4],
    pub weights: [f32; 4],
}

/// Position and normal offsets of one morph target, one per vertex. `normals` may be empty.
#[derive(Clone, Debug, Default)]
pub struct MorphTarget {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
}

/// Triangles with one material.
#[derive(Clone, Debug, Default)]
pub struct Primitive {
    pub vertices: Vec<Vertex>,
    /// Empty, or one per vertex.
    pub skin: Vec<SkinVertex>,
    pub indices: Vec<u32>,
    /// Material when no variant is chosen (index into `ModelData::materials`).
    pub material: Option<usize>,
    /// `KHR_materials_variants` mappings: (variant, material).
    pub variants: Vec<(usize, usize)>,
    pub targets: Vec<MorphTarget>,
}

impl Primitive {
    pub fn new(vertices: Vec<Vertex>, indices: Vec<u32>) -> Primitive {
        Primitive { vertices, indices, ..Default::default() }
    }

    /// The material for `variant` (falls back to the default material).
    pub fn material_for(&self, variant: Option<usize>) -> Option<usize> {
        variant.and_then(|v| self.variants.iter().find(|m| m.0 == v).map(|m| m.1)).or(self.material)
    }

    /// Axis-aligned bounds of the vertices (zero when empty).
    pub fn bounds(&self) -> (Vec3, Vec3) {
        if self.vertices.is_empty() {
            return (Vec3::ZERO, Vec3::ZERO);
        }
        let mut lo = Vec3::splat(f32::MAX);
        let mut hi = Vec3::splat(f32::MIN);
        for v in &self.vertices {
            lo = lo.min(Vec3::from(v.pos));
            hi = hi.max(Vec3::from(v.pos));
        }
        (lo, hi)
    }

    /// Smooth normals from the triangles (area weighted).
    pub fn compute_normals(&mut self) {
        let mut acc = vec![Vec3::ZERO; self.vertices.len()];
        for t in self.indices.chunks_exact(3) {
            let p = |i: u32| Vec3::from(self.vertices[i as usize].pos);
            let n = (p(t[1]) - p(t[0])).cross(p(t[2]) - p(t[0]));
            for &i in t {
                acc[i as usize] += n;
            }
        }
        for (v, n) in self.vertices.iter_mut().zip(acc) {
            v.normal = n.normalize_or(Vec3::Y).into();
        }
    }

    /// MikkTSpace tangents from positions, normals and `TEXCOORD_0`.
    pub fn generate_tangents(&mut self) {
        self.generate_tangents_for(0);
    }

    /// MikkTSpace tangents for the UV set (0 or 1) the normal map uses.
    pub fn generate_tangents_for(&mut self, uv_set: u32) {
        struct Geo<'a>(&'a mut Primitive, u32);
        impl bevy_mikktspace::Geometry for Geo<'_> {
            fn num_faces(&self) -> usize {
                self.0.indices.len() / 3
            }
            fn num_vertices_of_face(&self, _face: usize) -> usize {
                3
            }
            fn position(&self, face: usize, vert: usize) -> [f32; 3] {
                self.0.vertices[self.0.indices[face * 3 + vert] as usize].pos
            }
            fn normal(&self, face: usize, vert: usize) -> [f32; 3] {
                self.0.vertices[self.0.indices[face * 3 + vert] as usize].normal
            }
            fn tex_coord(&self, face: usize, vert: usize) -> [f32; 2] {
                let v = &self.0.vertices[self.0.indices[face * 3 + vert] as usize];
                if self.1 == 1 { v.uv1 } else { v.uv }
            }
            fn set_tangent(&mut self, t: Option<bevy_mikktspace::TangentSpace>, face: usize, vert: usize) {
                let i = self.0.indices[face * 3 + vert] as usize;
                if let Some(t) = t {
                    let e = t.tangent_encoded();
                    // Same convention as glTF: bitangent = cross(normal, tangent) * w.
                    self.0.vertices[i].tangent = [e[0], e[1], e[2], e[3]];
                }
            }
        }
        if self.indices.len() < 3 {
            return;
        }
        let _ = bevy_mikktspace::generate_tangents(&mut Geo(self, uv_set));
    }

    /// A flat quad in the XZ plane, `size` across, facing +Y, UVs 0..1 (decals, tiles).
    pub fn quad(size: f32) -> Primitive {
        let h = size * 0.5;
        let v = |x: f32, z: f32, u: f32, w: f32| Vertex { pos: [x, 0.0, z], uv: [u, w], ..Default::default() };
        Primitive::new(vec![v(-h, -h, 0.0, 0.0), v(h, -h, 1.0, 0.0), v(h, h, 1.0, 1.0), v(-h, h, 0.0, 1.0)], vec![0, 2, 1, 0, 3, 2])
    }

    /// A regular grid in the XZ plane (`nx` x `nz` cells over `size`) whose heights come from
    /// `height(x, z)`; normals and tangents are computed. UVs repeat every `uv_scale` units.
    pub fn grid(size: [f32; 2], nx: u32, nz: u32, uv_scale: f32, height: impl Fn(f32, f32) -> f32) -> Primitive {
        let mut vertices = Vec::with_capacity(((nx + 1) * (nz + 1)) as usize);
        for j in 0..=nz {
            for i in 0..=nx {
                let x = (i as f32 / nx as f32 - 0.5) * size[0];
                let z = (j as f32 / nz as f32 - 0.5) * size[1];
                vertices.push(Vertex { pos: [x, height(x, z), z], uv: [x / uv_scale, z / uv_scale], ..Default::default() });
            }
        }
        let mut indices = Vec::with_capacity((nx * nz * 6) as usize);
        for j in 0..nz {
            for i in 0..nx {
                let a = j * (nx + 1) + i;
                let (b, c, d) = (a + 1, a + nx + 1, a + nx + 2);
                indices.extend_from_slice(&[a, c, b, b, c, d]);
            }
        }
        let mut p = Primitive::new(vertices, indices);
        p.compute_normals();
        p.generate_tangents();
        p
    }
}

/// A glTF mesh: primitives sharing morph weights.
#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub name: String,
    pub primitives: Vec<Primitive>,
    /// Default morph weights (one per target).
    pub weights: Vec<f32>,
    /// Morph target names (`extras.targetNames`), if the file has them.
    pub target_names: Vec<String>,
}

// ------------------------------------------------------------------ materials

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Wrap {
    #[default]
    Repeat,
    Mirror,
    Clamp,
}

/// A material's use of an image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TexRef {
    /// Index into `ModelData::images`.
    pub image: usize,
    pub wrap: [Wrap; 2],
    /// Nearest-neighbour magnification (glTF sampler `magFilter` 9728).
    pub nearest: bool,
    /// Texture coordinate set: 0 (`TEXCOORD_0`) or 1 (`TEXCOORD_1`), glTF `texCoord`.
    pub uv_set: u32,
}

impl TexRef {
    pub fn new(image: usize) -> TexRef {
        TexRef { image, wrap: [Wrap::Repeat; 2], nearest: false, uv_set: 0 }
    }

    /// The same image read with `TEXCOORD_1`.
    pub fn uv1(self) -> TexRef {
        TexRef { uv_set: 1, ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum AlphaMode {
    #[default]
    Opaque,
    /// Alpha below the cutoff is cut out (alpha-to-coverage under MSAA).
    Mask(f32),
    /// Alpha blended, sorted back to front.
    Blend,
    /// Added to what is behind (glows, fire). Not part of glTF.
    Additive,
}

/// A metallic-roughness material (glTF 2.0 `material`). Colours are linear.
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    pub name: String,
    pub base_color: [f32; 4],
    pub base_color_tex: Option<TexRef>,
    pub metallic: f32,
    pub roughness: f32,
    /// Blue = metallic, green = roughness.
    pub metallic_roughness_tex: Option<TexRef>,
    pub normal_tex: Option<TexRef>,
    pub normal_scale: f32,
    /// Red = ambient occlusion.
    pub occlusion_tex: Option<TexRef>,
    pub occlusion_strength: f32,
    /// Linear emitted colour, already multiplied by `KHR_materials_emissive_strength`.
    pub emissive: [f32; 3],
    pub emissive_tex: Option<TexRef>,
    pub alpha: AlphaMode,
    pub double_sided: bool,
    /// Ignores lights and shows its base colour (`KHR_materials_unlit`).
    pub unlit: bool,
    /// The material's `extras`, as JSON text.
    pub extras: Option<String>,
}

impl Default for Material {
    fn default() -> Self {
        Material {
            name: String::new(),
            base_color: [1.0; 4],
            base_color_tex: None,
            metallic: 0.0,
            roughness: 0.5,
            metallic_roughness_tex: None,
            normal_tex: None,
            normal_scale: 1.0,
            occlusion_tex: None,
            occlusion_strength: 1.0,
            emissive: [0.0; 3],
            emissive_tex: None,
            alpha: AlphaMode::Opaque,
            double_sided: false,
            unlit: false,
            extras: None,
        }
    }
}

// ------------------------------------------------------------------ nodes, skins, clips

/// Local transform: translation, rotation, scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trs {
    pub t: Vec3,
    pub r: Quat,
    pub s: Vec3,
}

impl Default for Trs {
    fn default() -> Self {
        Trs { t: Vec3::ZERO, r: Quat::IDENTITY, s: Vec3::ONE }
    }
}

impl Trs {
    #[inline]
    pub fn matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.s, self.r, self.t)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Node {
    pub name: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub local: Trs,
    pub mesh: Option<usize>,
    pub skin: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct Skin {
    pub name: String,
    /// Joint nodes.
    pub joints: Vec<usize>,
    /// One per joint (identity when the file has none).
    pub inverse_bind: Vec<Mat4>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interpolation {
    Linear,
    Step,
    CubicSpline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Property {
    Translation,
    Rotation,
    Scale,
    /// Morph weights of the node's mesh.
    Weights,
}

/// Keyframes for one property of one node.
#[derive(Clone, Debug)]
pub struct Channel {
    pub node: usize,
    pub property: Property,
    pub interpolation: Interpolation,
    pub times: Vec<f32>,
    /// `width` floats per key (three times that for cubic splines: in-tangent, value,
    /// out-tangent). Rotations are x, y, z, w.
    pub values: Vec<f32>,
    pub width: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Clip {
    pub name: String,
    pub duration: f32,
    pub channels: Vec<Channel>,
}

// ------------------------------------------------------------------ the model

/// A whole model on the CPU.
#[derive(Clone, Debug, Default)]
pub struct ModelData {
    pub nodes: Vec<Node>,
    /// Nodes of the scene (roots of the hierarchy).
    pub roots: Vec<usize>,
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
    pub images: Vec<TextureData>,
    pub skins: Vec<Skin>,
    pub clips: Vec<Clip>,
    /// `KHR_materials_variants` names.
    pub variants: Vec<String>,
    /// Problems that didn't stop the load (an image that failed to decode, ...).
    pub warnings: Vec<String>,
}

impl ModelData {
    /// A model of one primitive with one material, on a root node named `name`.
    pub fn single(name: &str, mut prim: Primitive, material: Material) -> ModelData {
        prim.material = Some(0);
        ModelData {
            nodes: vec![Node { name: name.to_string(), mesh: Some(0), ..Default::default() }],
            roots: vec![0],
            meshes: vec![Mesh { name: name.to_string(), primitives: vec![prim], ..Default::default() }],
            materials: vec![material],
            ..Default::default()
        }
    }

    /// Add an image and return its index (for `TexRef::new`).
    pub fn add_image(&mut self, image: TextureData) -> usize {
        self.images.push(image);
        self.images.len() - 1
    }

    pub fn node(&self, name: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.name == name)
    }

    pub fn material(&self, name: &str) -> Option<usize> {
        self.materials.iter().position(|m| m.name == name)
    }

    /// The CPU-side description that outlives this data (`Renderer::upload_model` makes one
    /// too).
    pub fn info(&self) -> ModelInfo {
        ModelInfo::new(self)
    }

    /// Bytes of texture data (all levels).
    pub fn texture_bytes(&self) -> usize {
        self.images.iter().map(|i| i.bytes()).sum()
    }

    /// Read a `.glb` (binary glTF 2.0 with its buffer and images inside).
    pub fn from_glb(bytes: &[u8]) -> Result<ModelData, String> {
        let gltf = gltf::Gltf::from_slice(bytes).map_err(|e| e.to_string())?;
        let blob = gltf.blob.as_deref();
        let doc = &gltf.document;
        let mut out = ModelData::default();

        // Images: decoded once each.
        for img in doc.images() {
            let name = img.name().unwrap_or("").to_string();
            let decoded = match img.source() {
                gltf::image::Source::View { view, .. } => {
                    let start = view.offset();
                    match blob.and_then(|b| b.get(start..start + view.length())) {
                        Some(bytes) => decode_image(bytes),
                        None => Err("image view outside the buffer".into()),
                    }
                }
                gltf::image::Source::Uri { uri, .. } => Err(format!("external image {uri} (only .glb with embedded images)")),
            };
            let mut t = decoded.unwrap_or_else(|e| {
                out.warnings.push(format!("image {} ({name}): {e}", img.index()));
                TextureData::solid([255, 0, 255, 255], false)
            });
            t.name = name;
            out.images.push(t);
        }

        // Materials.
        let texref = |info: Option<(gltf::texture::Texture, u32)>| -> Option<TexRef> {
            let (tex, uv_set) = info?;
            let s = tex.sampler();
            let wrap = |w: gltf::texture::WrappingMode| match w {
                gltf::texture::WrappingMode::Repeat => Wrap::Repeat,
                gltf::texture::WrappingMode::MirroredRepeat => Wrap::Mirror,
                gltf::texture::WrappingMode::ClampToEdge => Wrap::Clamp,
            };
            Some(TexRef {
                image: tex.source().index(),
                wrap: [wrap(s.wrap_s()), wrap(s.wrap_t())],
                nearest: s.mag_filter() == Some(gltf::texture::MagFilter::Nearest),
                uv_set: uv_set.min(1),
            })
        };
        for m in doc.materials() {
            if m.index().is_none() {
                continue;
            }
            let pbr = m.pbr_metallic_roughness();
            let strength = m.emissive_strength().unwrap_or(1.0);
            let e = m.emissive_factor();
            out.materials.push(Material {
                name: m.name().unwrap_or("").to_string(),
                base_color: pbr.base_color_factor(),
                base_color_tex: texref(pbr.base_color_texture().map(|t| (t.texture(), t.tex_coord()))),
                metallic: pbr.metallic_factor(),
                roughness: pbr.roughness_factor(),
                metallic_roughness_tex: texref(pbr.metallic_roughness_texture().map(|t| (t.texture(), t.tex_coord()))),
                normal_tex: texref(m.normal_texture().map(|t| (t.texture(), t.tex_coord()))),
                normal_scale: m.normal_texture().map_or(1.0, |t| t.scale()),
                occlusion_tex: texref(m.occlusion_texture().map(|t| (t.texture(), t.tex_coord()))),
                occlusion_strength: m.occlusion_texture().map_or(1.0, |t| t.strength()),
                emissive: [e[0] * strength, e[1] * strength, e[2] * strength],
                emissive_tex: texref(m.emissive_texture().map(|t| (t.texture(), t.tex_coord()))),
                alpha: match m.alpha_mode() {
                    gltf::material::AlphaMode::Opaque => AlphaMode::Opaque,
                    gltf::material::AlphaMode::Mask => AlphaMode::Mask(m.alpha_cutoff().unwrap_or(0.5)),
                    gltf::material::AlphaMode::Blend => AlphaMode::Blend,
                },
                double_sided: m.double_sided(),
                unlit: m.unlit(),
                extras: m.extras().as_ref().map(|r| r.get().to_string()),
            });
        }
        // Colour images are sRGB; their mips must be averaged in linear light.
        for m in &out.materials {
            for t in [m.base_color_tex, m.emissive_tex].into_iter().flatten() {
                if let Some(img) = out.images.get_mut(t.image) {
                    img.srgb = true;
                }
            }
        }
        for img in &mut out.images {
            if img.format == TexelFormat::Rgba8 && img.levels.len() == 1 {
                img.rebuild_mips();
            }
        }
        // Which materials need tangents (normal-mapped).
        let normal_mapped: Vec<Option<u32>> = out.materials.iter().map(|m| m.normal_tex.map(|t| t.uv_set)).collect();

        if let Some(vs) = doc.variants() {
            out.variants = vs.map(|v| v.name().to_string()).collect();
        }

        // Meshes.
        for mesh in doc.meshes() {
            let mut m = Mesh {
                name: mesh.name().unwrap_or("").to_string(),
                weights: mesh.weights().map(|w| w.to_vec()).unwrap_or_default(),
                ..Default::default()
            };
            if let Some(extras) = mesh.extras() {
                m.target_names = target_names(extras.get());
            }
            for prim in mesh.primitives() {
                if prim.mode() != gltf::mesh::Mode::Triangles {
                    out.warnings.push(format!("mesh {}: primitive mode {:?} skipped", m.name, prim.mode()));
                    continue;
                }
                let reader = prim.reader(|b| match b.source() {
                    gltf::buffer::Source::Bin => blob,
                    _ => None,
                });
                let Some(positions) = reader.read_positions() else { continue };
                let positions: Vec<[f32; 3]> = positions.collect();
                let n = positions.len();
                let normals: Option<Vec<[f32; 3]>> = reader.read_normals().map(|i| i.collect());
                let tangents: Option<Vec<[f32; 4]>> = reader.read_tangents().map(|i| i.collect());
                let uvs: Option<Vec<[f32; 2]>> = reader.read_tex_coords(0).map(|i| i.into_f32().collect());
                let uvs1: Option<Vec<[f32; 2]>> = reader.read_tex_coords(1).map(|i| i.into_f32().collect());
                let colors: Option<Vec<[f32; 4]>> = reader.read_colors(0).map(|i| i.into_rgba_f32().collect());
                let mut vertices: Vec<Vertex> = (0..n)
                    .map(|i| Vertex {
                        pos: positions[i],
                        normal: normals.as_ref().map_or([0.0, 1.0, 0.0], |v| v[i]),
                        tangent: tangents.as_ref().map_or([1.0, 0.0, 0.0, 1.0], |v| v[i]),
                        uv: uvs.as_ref().map_or([0.0; 2], |v| v[i]),
                        uv1: uvs1.as_ref().map_or([0.0; 2], |v| v[i]),
                        color: colors.as_ref().map_or([1.0; 4], |v| v[i]),
                    })
                    .collect();
                let indices: Vec<u32> = match reader.read_indices() {
                    Some(idx) => idx.into_u32().collect(),
                    None => (0..n as u32).collect(),
                };
                if indices.iter().any(|&i| i as usize >= n) {
                    return Err(format!("mesh {}: index out of range", m.name));
                }
                let skin: Vec<SkinVertex> = match (reader.read_joints(0), reader.read_weights(0)) {
                    (Some(j), Some(w)) => j
                        .into_u16()
                        .zip(w.into_f32())
                        .map(|(joints, weights)| {
                            let sum: f32 = weights.iter().sum();
                            let weights = if sum > 1e-6 { weights.map(|w| w / sum) } else { [1.0, 0.0, 0.0, 0.0] };
                            SkinVertex { joints, weights }
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                let targets: Vec<MorphTarget> = reader
                    .read_morph_targets()
                    .map(|(p, nrm, _t)| MorphTarget {
                        positions: p.map(|i| i.collect()).unwrap_or_else(|| vec![[0.0; 3]; n]),
                        normals: nrm.map(|i| i.collect()).unwrap_or_default(),
                    })
                    .collect();
                let mut variants = Vec::new();
                for mapping in prim.mappings() {
                    for &v in mapping.variants() {
                        variants.push((v as usize, mapping.material().index().unwrap_or(0)));
                    }
                }
                let material = prim.material().index();
                let mut p = Primitive { vertices: std::mem::take(&mut vertices), skin, indices, material, variants, targets };
                if normals.is_none() {
                    p.compute_normals();
                }
                let normal_set = material.and_then(|i| normal_mapped[i]).or_else(|| p.variants.iter().find_map(|v| normal_mapped.get(v.1).copied().flatten()));
                if let (None, Some(set)) = (&tangents, normal_set) {
                    if (set == 0 && uvs.is_some()) || (set == 1 && uvs1.is_some()) {
                        p.generate_tangents_for(set);
                    }
                }
                m.primitives.push(p);
            }
            out.meshes.push(m);
        }

        // Skins.
        for skin in doc.skins() {
            let joints: Vec<usize> = skin.joints().map(|j| j.index()).collect();
            let reader = skin.reader(|b| match b.source() {
                gltf::buffer::Source::Bin => blob,
                _ => None,
            });
            let mut ibm: Vec<Mat4> = reader.read_inverse_bind_matrices().map(|i| i.map(|m| Mat4::from_cols_array_2d(&m)).collect()).unwrap_or_default();
            ibm.resize(joints.len(), Mat4::IDENTITY);
            out.skins.push(Skin { name: skin.name().unwrap_or("").to_string(), joints, inverse_bind: ibm });
        }

        // Nodes.
        for node in doc.nodes() {
            let (t, r, s) = node.transform().decomposed();
            out.nodes.push(Node {
                name: node.name().unwrap_or("").to_string(),
                parent: None,
                children: node.children().map(|c| c.index()).collect(),
                local: Trs { t: Vec3::from(t), r: Quat::from_array(r).normalize(), s: Vec3::from(s) },
                mesh: node.mesh().map(|m| m.index()),
                skin: node.skin().map(|s| s.index()),
            });
        }
        for i in 0..out.nodes.len() {
            for c in out.nodes[i].children.clone() {
                out.nodes[c].parent = Some(i);
            }
        }
        let scene = doc.default_scene().or_else(|| doc.scenes().next());
        out.roots = match scene {
            Some(s) => s.nodes().map(|n| n.index()).collect(),
            None => (0..out.nodes.len()).filter(|&i| out.nodes[i].parent.is_none()).collect(),
        };

        // Animations.
        for anim in doc.animations() {
            let mut clip = Clip { name: anim.name().unwrap_or("").to_string(), ..Default::default() };
            for ch in anim.channels() {
                let reader = ch.reader(|b| match b.source() {
                    gltf::buffer::Source::Bin => blob,
                    _ => None,
                });
                let Some(times) = reader.read_inputs() else { continue };
                let times: Vec<f32> = times.collect();
                let Some(outputs) = reader.read_outputs() else { continue };
                use gltf::animation::util::ReadOutputs;
                let (property, values, width): (Property, Vec<f32>, usize) = match outputs {
                    ReadOutputs::Translations(i) => (Property::Translation, i.flatten().collect(), 3),
                    ReadOutputs::Rotations(i) => (Property::Rotation, i.into_f32().flatten().collect(), 4),
                    ReadOutputs::Scales(i) => (Property::Scale, i.flatten().collect(), 3),
                    ReadOutputs::MorphTargetWeights(i) => {
                        let v: Vec<f32> = i.into_f32().collect();
                        let per = if ch.sampler().interpolation() == gltf::animation::Interpolation::CubicSpline { 3 } else { 1 };
                        let w = if times.is_empty() { 0 } else { v.len() / (times.len() * per) };
                        (Property::Weights, v, w)
                    }
                };
                let interpolation = match ch.sampler().interpolation() {
                    gltf::animation::Interpolation::Linear => Interpolation::Linear,
                    gltf::animation::Interpolation::Step => Interpolation::Step,
                    gltf::animation::Interpolation::CubicSpline => Interpolation::CubicSpline,
                };
                let per = if interpolation == Interpolation::CubicSpline { 3 } else { 1 };
                if times.is_empty() || width == 0 || values.len() != times.len() * width * per {
                    out.warnings.push(format!("clip {}: channel with bad key data skipped", clip.name));
                    continue;
                }
                clip.duration = clip.duration.max(*times.last().unwrap());
                clip.channels.push(Channel { node: ch.target().node().index(), property, interpolation, times, values, width });
            }
            out.clips.push(clip);
        }
        Ok(out)
    }
}

/// `{"targetNames": ["a", "b"]}` from a mesh's extras.
fn target_names(json: &str) -> Vec<String> {
    let Some(at) = json.find("\"targetNames\"") else { return Vec::new() };
    let rest = &json[at..];
    let (Some(open), Some(close)) = (rest.find('['), rest.find(']')) else { return Vec::new() };
    if close < open {
        return Vec::new();
    }
    rest[open + 1..close].split(',').map(|s| s.trim().trim_matches('"').to_string()).filter(|s| !s.is_empty()).collect()
}

// ------------------------------------------------------------------ info

/// A joint palette shared by skins whose joints agree on their inverse bind matrices
/// (Ryzom's characters have up to eight skins over one skeleton: one palette instead of
/// eight per character per frame).
#[derive(Clone, Debug, Default)]
pub struct Palette {
    pub joints: Vec<usize>,
    pub inverse_bind: Vec<Mat4>,
}

#[derive(Clone, Debug)]
pub struct NodeInfo {
    pub name: String,
    pub parent: Option<usize>,
    pub rest: Trs,
    pub mesh: Option<usize>,
    pub skin: Option<usize>,
}

/// A primitive's default material and its variant mappings.
#[derive(Clone, Debug, Default)]
pub struct PrimMaterial {
    pub default: Option<usize>,
    pub variants: Vec<(usize, usize)>,
}

impl PrimMaterial {
    pub fn resolve(&self, variant: Option<usize>) -> Option<usize> {
        variant.and_then(|v| self.variants.iter().find(|m| m.0 == v).map(|m| m.1)).or(self.default)
    }
}

#[derive(Clone, Debug)]
pub struct MeshInfo {
    pub name: String,
    pub primitives: usize,
    /// Index of the mesh's first primitive when all meshes' primitives are numbered in order.
    pub first_prim: usize,
    pub prim_materials: Vec<PrimMaterial>,
    /// Some primitive has joints and weights.
    pub skinned: bool,
    /// The skin of the first node that draws this mesh with a skin (its joint indices are
    /// remapped to that skin's palette on upload).
    pub skin: Option<usize>,
    /// Offset of this mesh's morph weights in `Pose::weights`.
    pub weight_offset: usize,
    pub default_weights: Vec<f32>,
    pub target_names: Vec<String>,
    /// Model-space bounds of the mesh at rest (min, max).
    pub bounds: (Vec3, Vec3),
}

#[derive(Clone, Debug)]
pub struct ClipInfo {
    pub name: String,
    pub duration: f32,
}

/// What stays on the CPU after a model is uploaded: hierarchy, clips, skins, names, bounds.
#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub nodes: Vec<NodeInfo>,
    /// Every node after its parent.
    pub order: Vec<usize>,
    pub meshes: Vec<MeshInfo>,
    pub clips: Arc<[Clip]>,
    pub palettes: Vec<Palette>,
    /// Per skin: (palette, palette index of each of the skin's joints).
    pub skin_palette: Vec<(usize, Vec<u16>)>,
    pub material_names: Vec<String>,
    pub material_alpha: Vec<AlphaMode>,
    pub variants: Vec<String>,
    /// Total morph weights over all meshes.
    pub weight_count: usize,
    /// Model-space world matrices at rest.
    pub rest_world: Vec<Mat4>,
    /// Model-space bounds at rest (min, max) and a sphere around them (centre, radius).
    pub bounds: (Vec3, Vec3),
    pub sphere: (Vec3, f32),
    pub skinned: bool,
}

impl ModelInfo {
    fn new(d: &ModelData) -> ModelInfo {
        let nodes: Vec<NodeInfo> = d.nodes.iter().map(|n| NodeInfo { name: n.name.clone(), parent: n.parent, rest: n.local, mesh: n.mesh, skin: n.skin }).collect();
        // Parents before children.
        let mut order = Vec::with_capacity(nodes.len());
        let mut seen = vec![false; nodes.len()];
        let mut stack: Vec<usize> = (0..nodes.len()).filter(|&i| nodes[i].parent.is_none()).rev().collect();
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            order.push(i);
            for &c in d.nodes[i].children.iter().rev() {
                stack.push(c);
            }
        }
        let mut weight_offset = 0;
        let mut first_prim = 0;
        let mut meshes = Vec::with_capacity(d.meshes.len());
        for (mi, m) in d.meshes.iter().enumerate() {
            let targets = m.primitives.iter().map(|p| p.targets.len()).max().unwrap_or(0);
            let mut w = m.weights.clone();
            w.resize(targets, 0.0);
            meshes.push(MeshInfo {
                name: m.name.clone(),
                primitives: m.primitives.len(),
                first_prim,
                prim_materials: m.primitives.iter().map(|p| PrimMaterial { default: p.material, variants: p.variants.clone() }).collect(),
                skinned: m.primitives.iter().any(|p| !p.skin.is_empty()),
                skin: d.nodes.iter().find(|n| n.mesh == Some(mi) && n.skin.is_some()).and_then(|n| n.skin),
                weight_offset,
                default_weights: w,
                target_names: m.target_names.clone(),
                bounds: (Vec3::ZERO, Vec3::ZERO),
            });
            weight_offset += targets;
            first_prim += m.primitives.len();
        }
        // Merge skins into shared palettes.
        let mut palettes: Vec<Palette> = Vec::new();
        let mut skin_palette = Vec::with_capacity(d.skins.len());
        for s in &d.skins {
            let fits = |p: &Palette| {
                let mut extra = 0;
                for (j, &node) in s.joints.iter().enumerate() {
                    match p.joints.iter().position(|&n| n == node) {
                        Some(k) => {
                            if !p.inverse_bind[k].abs_diff_eq(s.inverse_bind[j], 1e-4) {
                                return false;
                            }
                        }
                        None => extra += 1,
                    }
                }
                p.joints.len() + extra <= 1024
            };
            let pi = match palettes.iter().position(fits) {
                Some(i) => i,
                None => {
                    palettes.push(Palette::default());
                    palettes.len() - 1
                }
            };
            let p = &mut palettes[pi];
            let remap: Vec<u16> = s
                .joints
                .iter()
                .zip(&s.inverse_bind)
                .map(|(&node, ibm)| match p.joints.iter().position(|&n| n == node) {
                    Some(k) => k as u16,
                    None => {
                        p.joints.push(node);
                        p.inverse_bind.push(*ibm);
                        (p.joints.len() - 1) as u16
                    }
                })
                .collect();
            skin_palette.push((pi, remap));
        }
        let mut info = ModelInfo {
            nodes,
            order,
            meshes,
            clips: d.clips.clone().into(),
            palettes,
            skin_palette,
            material_names: d.materials.iter().map(|m| m.name.clone()).collect(),
            material_alpha: d.materials.iter().map(|m| m.alpha).collect(),
            variants: d.variants.clone(),
            weight_count: weight_offset,
            rest_world: Vec::new(),
            bounds: (Vec3::ZERO, Vec3::ZERO),
            sphere: (Vec3::ZERO, 0.0),
            skinned: !d.skins.is_empty(),
        };
        let rest = info.rest_pose();
        let mut world = Vec::new();
        info.world_matrices(&rest, &mut world);
        // Bounds at rest: skinned vertices through their joints, others through their node.
        let mut palettes_rest: Vec<Vec<Mat4>> = Vec::new();
        info.palettes_into(&world, &mut palettes_rest);
        let mut lo = Vec3::splat(f32::MAX);
        let mut hi = Vec3::splat(f32::MIN);
        for (ni, n) in d.nodes.iter().enumerate() {
            let Some(mi) = n.mesh else { continue };
            let mut mlo = Vec3::splat(f32::MAX);
            let mut mhi = Vec3::splat(f32::MIN);
            for p in &d.meshes[mi].primitives {
                let skin = n.skin.filter(|_| !p.skin.is_empty()).map(|s| &info.skin_palette[s]);
                for (vi, v) in p.vertices.iter().enumerate() {
                    let pos = Vec3::from(v.pos);
                    let wp = match skin {
                        Some((pal, remap)) => {
                            let sv = p.skin[vi];
                            let mut acc = Vec3::ZERO;
                            for k in 0..4 {
                                if sv.weights[k] > 0.0 {
                                    let j = remap.get(sv.joints[k] as usize).copied().unwrap_or(0) as usize;
                                    acc += palettes_rest[*pal].get(j).copied().unwrap_or(Mat4::IDENTITY).transform_point3(pos) * sv.weights[k];
                                }
                            }
                            acc
                        }
                        None => world[ni].transform_point3(pos),
                    };
                    mlo = mlo.min(wp);
                    mhi = mhi.max(wp);
                }
            }
            if mlo.x <= mhi.x {
                info.meshes[mi].bounds = (mlo, mhi);
                lo = lo.min(mlo);
                hi = hi.max(mhi);
            }
        }
        if lo.x > hi.x {
            lo = Vec3::ZERO;
            hi = Vec3::ZERO;
        }
        info.bounds = (lo, hi);
        info.sphere = ((lo + hi) * 0.5, (hi - lo).length() * 0.5);
        info.rest_world = world;
        info
    }

    pub fn node(&self, name: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.name == name)
    }

    /// Index of the clip called `name`.
    pub fn clip(&self, name: &str) -> Option<usize> {
        self.clips.iter().position(|c| c.name == name)
    }

    pub fn clip_names(&self) -> impl Iterator<Item = ClipInfo> + '_ {
        self.clips.iter().map(|c| ClipInfo { name: c.name.clone(), duration: c.duration })
    }

    pub fn variant(&self, name: &str) -> Option<usize> {
        self.variants.iter().position(|v| v == name)
    }

    pub fn mesh(&self, name: &str) -> Option<usize> {
        self.meshes.iter().position(|m| m.name == name)
    }

    /// Model-space joint matrices of every palette (`world[joint] * inverse_bind`).
    pub fn palettes_into(&self, world: &[Mat4], out: &mut Vec<Vec<Mat4>>) {
        out.resize_with(self.palettes.len(), Vec::new);
        for (p, o) in self.palettes.iter().zip(out.iter_mut()) {
            o.clear();
            o.extend(p.joints.iter().zip(&p.inverse_bind).map(|(&j, ibm)| world[j] * *ibm));
        }
    }
}

/// Bounding sphere of an axis-aligned box.
pub fn sphere_of(lo: Vec3, hi: Vec3) -> (Vec3, f32) {
    ((lo + hi) * 0.5, (hi - lo).length() * 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mips_average_in_linear_light() {
        // Black and white texels average to sRGB 188, not 128.
        let px = vec![0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255];
        let t = TextureData::rgba8("t", 2, 2, px.clone(), true);
        assert_eq!(t.levels.len(), 2);
        assert!((t.levels[1][0] as i32 - 188).abs() <= 1, "{}", t.levels[1][0]);
        let lin = TextureData::rgba8("t", 2, 2, px, false);
        assert!((lin.levels[1][0] as i32 - 128).abs() <= 1);
    }

    #[test]
    fn transparent_texels_do_not_bleed() {
        let px = vec![255, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0];
        let t = TextureData::rgba8("t", 2, 2, px, false);
        assert_eq!(&t.levels[1][..], &[255, 0, 0, 128]);
    }

    #[test]
    fn grid_has_up_normals_and_tangents() {
        let p = Primitive::grid([4.0, 4.0], 4, 4, 1.0, |_, _| 0.0);
        assert_eq!(p.vertices.len(), 25);
        for v in &p.vertices {
            assert!((Vec3::from(v.normal) - Vec3::Y).length() < 1e-4);
            assert!(Vec3::from_slice(&v.tangent[..3]).dot(Vec3::X) > 0.99, "{:?}", v.tangent);
        }
    }

    #[test]
    fn variants_pick_materials() {
        let p = Primitive { material: Some(0), variants: vec![(1, 3), (2, 4)], ..Default::default() };
        assert_eq!(p.material_for(None), Some(0));
        assert_eq!(p.material_for(Some(1)), Some(3));
        assert_eq!(p.material_for(Some(7)), Some(0));
    }

    #[test]
    fn target_names_from_extras() {
        assert_eq!(target_names(r#"{"targetNames":["a", "b c"]}"#), vec!["a", "b c"]);
        assert!(target_names("{}").is_empty());
    }

    #[test]
    fn skins_share_palettes() {
        let mut d = ModelData::default();
        for i in 0..3 {
            d.nodes.push(Node { name: format!("j{i}"), ..Default::default() });
        }
        d.nodes[0].children = vec![1, 2];
        d.nodes[1].parent = Some(0);
        d.nodes[2].parent = Some(0);
        d.skins.push(Skin { name: "a".into(), joints: vec![0, 1], inverse_bind: vec![Mat4::IDENTITY; 2] });
        d.skins.push(Skin { name: "b".into(), joints: vec![2, 0], inverse_bind: vec![Mat4::IDENTITY; 2] });
        d.skins.push(Skin { name: "c".into(), joints: vec![1], inverse_bind: vec![Mat4::from_translation(Vec3::X)] });
        let info = d.info();
        assert_eq!(info.palettes.len(), 2);
        assert_eq!(info.skin_palette[0], (0, vec![0, 1]));
        assert_eq!(info.skin_palette[1], (0, vec![2, 0]));
        assert_eq!(info.skin_palette[2].0, 1);
        assert_eq!(info.order[0], 0);
    }
}

/// `PK_TEST_GLB=a.glb,b.glb cargo test --release --features pbr load_glb_files -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn load_glb_files() {
    for path in std::env::var("PK_TEST_GLB").unwrap_or_default().split(',').filter(|p| !p.is_empty()) {
        let bytes = std::fs::read(path).unwrap();
        let t = std::time::Instant::now();
        let d = ModelData::from_glb(&bytes).unwrap();
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        let t = std::time::Instant::now();
        let info = d.info();
        let info_ms = t.elapsed().as_secs_f64() * 1000.0;
        let prims: usize = d.meshes.iter().map(|m| m.primitives.len()).sum();
        let verts: usize = d.meshes.iter().flat_map(|m| &m.primitives).map(|p| p.vertices.len()).sum();
        let formats: std::collections::BTreeMap<String, usize> = d.images.iter().fold(Default::default(), |mut m, i| {
            *m.entry(format!("{:?}{}", i.format, if i.srgb { "-srgb" } else { "" })).or_default() += 1;
            m
        });
        println!(
            "{path}: {ms:.0} ms (+{info_ms:.1} info), {} nodes, {} meshes, {prims} prims, {verts} verts, {} skins -> {} palettes ({:?}), {} clips, {} variants, {} materials, images {:?}, {:.1} MB texels, bounds {:?}, warnings {:?}",
            d.nodes.len(), d.meshes.len(), d.skins.len(), info.palettes.len(), info.palettes.iter().map(|p| p.joints.len()).collect::<Vec<_>>(),
            d.clips.len(), d.variants.len(), d.materials.len(), formats, d.texture_bytes() as f64 / 1e6, info.bounds, d.warnings
        );
        for m in &d.meshes {
            if !m.weights.is_empty() || m.primitives.iter().any(|p| !p.targets.is_empty()) {
                println!("  morph mesh {}: {} targets, names {:?}", m.name, m.primitives[0].targets.len(), &m.target_names[..m.target_names.len().min(4)]);
            }
        }
    }
}
