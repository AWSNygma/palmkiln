//! Mesh data on the CPU for the 3D scene (feature `3d`): a small procedural builder and,
//! with feature `gltf`, GLB loading.
//!
//! Every mesh is vertex-coloured. GLB base-colour textures are sampled once at load time
//! and baked into the vertex colours (low-poly kits share one palette image). A vertex's
//! `surface` picks a material in the scene shader: 0 is plain colour, `n > 0` multiplies
//! layer `n - 1` of `Renderer::set_scene_layers` slot 0 at the vertex UV, and
//! [`UNLIT`] glows. Games with their own scene shader give surfaces their own meanings.
//!
//! Taken from Dustline's engine (`dl_engine::mesh`); `surface` is a plain `u32` here.

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec3};

/// Surface that ignores lighting and glows at its own colour (default shader).
pub const UNLIT: u32 = u32::MAX;

/// Position, normal, colour (straight sRGB; alpha free for custom shaders), surface and UV.
/// 36 bytes, the same layout as Dustline's.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Vertex3 {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub color: [u8; 4],
    pub surface: u32,
    /// Texture coordinates as unorm16 (0..1).
    pub uv: [u16; 2],
}

#[derive(Clone, Debug, Default)]
pub struct MeshData {
    pub vertices: Vec<Vertex3>,
    pub indices: Vec<u32>,
}

impl MeshData {
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// Append `other` transformed by `m`.
    pub fn append(&mut self, other: &MeshData, m: Mat4) {
        let base = self.vertices.len() as u32;
        let nm = m.inverse().transpose();
        for v in &other.vertices {
            let p = m.transform_point3(Vec3::from(v.pos));
            let n = nm.transform_vector3(Vec3::from(v.normal)).normalize_or_zero();
            self.vertices.push(Vertex3 { pos: p.into(), normal: n.into(), color: v.color, surface: v.surface, uv: v.uv });
        }
        let from = self.indices.len();
        self.indices.extend(other.indices.iter().map(|i| i + base));
        if m.determinant() < 0.0 {
            // A mirror turns the triangles inside out: wind them the other way.
            for t in self.indices[from..].chunks_exact_mut(3) {
                t.swap(1, 2);
            }
        }
    }

    pub fn transformed(&self, m: Mat4) -> MeshData {
        let mut out = MeshData::default();
        out.append(self, m);
        out
    }

    /// Axis-aligned bounds (min, max). Zero for an empty mesh.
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

    /// A sphere (centre, radius) holding every vertex: the box centre and the farthest
    /// vertex from it. Used to cull instances outside the view.
    pub fn bounding_sphere(&self) -> (Vec3, f32) {
        let (lo, hi) = self.bounds();
        let c = (lo + hi) * 0.5;
        let r = self.vertices.iter().map(|v| Vec3::from(v.pos).distance_squared(c)).fold(0.0f32, f32::max).sqrt();
        (c, r)
    }

    /// Change every vertex colour.
    pub fn recolor(&mut self, f: impl Fn([u8; 4]) -> [u8; 4]) {
        for v in &mut self.vertices {
            v.color = f(v.color);
        }
    }
}

/// One node of a loaded model: its mesh in node-local space plus the node's transform in
/// model space. Moving parts (wheels, doors) stay separate.
#[derive(Clone, Debug)]
pub struct Part {
    pub name: String,
    pub mesh: MeshData,
    pub transform: Mat4,
}

#[derive(Clone, Debug, Default)]
pub struct Model {
    pub parts: Vec<Part>,
}

impl Model {
    /// All parts whose name passes `keep`, merged into one mesh in model space.
    pub fn merged(&self, keep: impl Fn(&str) -> bool) -> MeshData {
        let mut out = MeshData::default();
        for p in self.parts.iter().filter(|p| keep(&p.name)) {
            out.append(&p.mesh, p.transform);
        }
        out
    }

    pub fn part(&self, name: &str) -> Option<&Part> {
        self.parts.iter().find(|p| p.name == name)
    }
}

/// What the `gltf` crate's reader takes for granted: every attribute has one value a vertex,
/// and indices are whole numbers.
#[cfg(feature = "gltf")]
pub(crate) fn check_primitive(prim: &gltf::Primitive) -> Result<(), String> {
    use gltf::accessor::DataType;
    let Some(n) = prim.get(&gltf::Semantic::Positions).map(|a| a.count()) else { return Ok(()) };
    for (semantic, a) in prim.attributes() {
        if a.count() != n {
            return Err(format!("{} {semantic:?} for {n} vertices", a.count()));
        }
    }
    match prim.indices().map(|a| a.data_type()) {
        None | Some(DataType::U8 | DataType::U16 | DataType::U32) => Ok(()),
        Some(t) => Err(format!("indices of type {t:?}")),
    }
}

/// Load a GLB. `image` resolves external image URIs (relative to the GLB) to decoded
/// images; embedded PNGs are decoded directly. Parts are sorted by name.
#[cfg(feature = "gltf")]
pub fn load_glb(bytes: &[u8], image: &mut dyn FnMut(&str) -> Option<crate::image::Image>) -> Result<Model, String> {
    use crate::image::Image;
    let gltf = gltf::Gltf::from_slice(bytes).map_err(|e| e.to_string())?;
    let blob = gltf.blob.as_deref();
    let doc = &gltf.document;

    // Decode every image once.
    let mut images: Vec<Option<Image>> = Vec::new();
    for img in doc.images() {
        let decoded = match img.source() {
            gltf::image::Source::Uri { uri, .. } => image(uri),
            gltf::image::Source::View { view, .. } => blob.and_then(|b| {
                let start = view.offset();
                b.get(start..start + view.length()).and_then(|png| Image::from_png(png).ok())
            }),
        };
        images.push(decoded);
    }

    let mut model = Model::default();
    let scene = doc.default_scene().or_else(|| doc.scenes().next()).ok_or("no scene")?;
    let mut stack: Vec<(gltf::Node, Mat4)> = scene.nodes().map(|n| (n, Mat4::IDENTITY)).collect();
    while let Some((node, parent)) = stack.pop() {
        let local = Mat4::from_cols_array_2d(&node.transform().matrix());
        let world = parent * local;
        if let Some(mesh) = node.mesh() {
            let mut data = MeshData::default();
            for prim in mesh.primitives() {
                if prim.mode() != gltf::mesh::Mode::Triangles {
                    continue;
                }
                check_primitive(&prim).map_err(|e| format!("mesh {}: {e}", mesh.name().unwrap_or("")))?;
                let reader = prim.reader(|b| match b.source() {
                    gltf::buffer::Source::Bin => blob,
                    _ => None,
                });
                let Some(positions) = reader.read_positions() else { continue };
                let positions: Vec<[f32; 3]> = positions.collect();
                let normals: Vec<[f32; 3]> =
                    reader.read_normals().map(|n| n.collect()).unwrap_or_else(|| vec![[0.0, 1.0, 0.0]; positions.len()]);
                let uvs: Option<Vec<[f32; 2]>> = reader.read_tex_coords(0).map(|t| t.into_f32().collect());
                let vcols: Option<Vec<[f32; 4]>> = reader.read_colors(0).map(|c| c.into_rgba_f32().collect());
                let pbr = prim.material().pbr_metallic_roughness();
                let factor = pbr.base_color_factor();
                let tex = pbr.base_color_texture().and_then(|t| images.get(t.texture().source().index()).and_then(|i| i.as_ref()));
                let base = data.vertices.len() as u32;
                for i in 0..positions.len() {
                    let mut c = factor;
                    if let (Some(img), Some(uvs)) = (tex, uvs.as_ref()) {
                        let s = sample(img, uvs[i]);
                        for k in 0..4 {
                            c[k] *= s[k];
                        }
                    }
                    if let Some(vc) = vcols.as_ref() {
                        for k in 0..4 {
                            c[k] *= vc[i][k];
                        }
                    }
                    let to8 = |f: f32| (f.clamp(0.0, 1.0) * 255.0).round() as u8;
                    let uv = uvs.as_ref().map_or([0; 2], |uvs| uvs[i].map(|x| (x.clamp(0.0, 1.0) * 65535.0).round() as u16));
                    data.vertices.push(Vertex3 { uv, pos: positions[i], normal: normals[i], surface: 0, color: [to8(c[0]), to8(c[1]), to8(c[2]), to8(c[3])] });
                }
                match reader.read_indices() {
                    Some(idx) => data.indices.extend(idx.into_u32().map(|i| i + base)),
                    None => data.indices.extend(base..base + positions.len() as u32),
                }
                if data.indices.iter().any(|&i| i as usize >= data.vertices.len()) {
                    return Err(format!("mesh {}: index out of range", mesh.name().unwrap_or("")));
                }
            }
            model.parts.push(Part { name: node.name().unwrap_or("").to_string(), mesh: data, transform: world });
        }
        for child in node.children() {
            stack.push((child, world));
        }
    }
    model.parts.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(model)
}

/// Nearest-texel sample with wrapping. Returns straight-alpha 0..1.
#[cfg(feature = "gltf")]
fn sample(img: &crate::image::Image, uv: [f32; 2]) -> [f32; 4] {
    let u = uv[0].rem_euclid(1.0);
    let v = uv[1].rem_euclid(1.0);
    let x = ((u * img.w as f32) as u32).min(img.w - 1);
    let y = ((v * img.h as f32) as u32).min(img.h - 1);
    let i = ((y * img.w + x) * 4) as usize;
    let p = &img.data[i..i + 4];
    let a = p[3] as f32 / 255.0;
    // Image data is premultiplied; undo it.
    let un = |c: u8| if a > 0.0 { (c as f32 / 255.0 / a).min(1.0) } else { 0.0 };
    [un(p[0]), un(p[1]), un(p[2]), a]
}

/// Builds flat-shaded meshes from boxes, cylinders and wedges. Every face has its own
/// vertices, so edges stay hard (the low-poly look).
#[derive(Default)]
pub struct MeshBuilder {
    pub mesh: MeshData,
    /// Applied to everything added after it is set.
    pub transform: Option<Mat4>,
    /// Surface of the faces added from now on.
    pub surface: u32,
}

pub fn rgb(hex: u32) -> [u8; 4] {
    [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 255]
}

impl MeshBuilder {
    pub fn new() -> MeshBuilder {
        MeshBuilder::default()
    }

    pub fn finish(self) -> MeshData {
        self.mesh
    }

    fn xf(&self, p: Vec3) -> Vec3 {
        match self.transform {
            Some(m) => m.transform_point3(p),
            None => p,
        }
    }

    /// Flat triangle fan over a convex polygon (counter-clockwise seen from outside).
    pub fn poly(&mut self, pts: &[Vec3], color: [u8; 4]) {
        if pts.len() < 3 {
            return;
        }
        let p: Vec<Vec3> = pts.iter().map(|&p| self.xf(p)).collect();
        let n = (p[1] - p[0]).cross(p[2] - p[0]).normalize_or_zero();
        let base = self.mesh.vertices.len() as u32;
        for q in &p {
            self.mesh.vertices.push(Vertex3 { pos: (*q).into(), normal: n.into(), color, surface: self.surface, uv: [0; 2] });
        }
        for i in 1..p.len() as u32 - 1 {
            self.mesh.indices.extend([base, base + i, base + i + 1]);
        }
    }

    pub fn quad(&mut self, a: Vec3, b: Vec3, c: Vec3, d: Vec3, color: [u8; 4]) {
        self.poly(&[a, b, c, d], color);
    }

    /// Axis-aligned box from `lo` to `hi`. `top` colours the +Y face.
    pub fn box_lohi(&mut self, lo: Vec3, hi: Vec3, color: [u8; 4], top: [u8; 4]) {
        let (x0, y0, z0) = (lo.x, lo.y, lo.z);
        let (x1, y1, z1) = (hi.x, hi.y, hi.z);
        let v = Vec3::new;
        self.quad(v(x0, y1, z0), v(x0, y1, z1), v(x1, y1, z1), v(x1, y1, z0), top); // +Y
        self.quad(v(x0, y0, z0), v(x1, y0, z0), v(x1, y0, z1), v(x0, y0, z1), color); // -Y
        self.quad(v(x1, y0, z0), v(x1, y1, z0), v(x1, y1, z1), v(x1, y0, z1), color); // +X
        self.quad(v(x0, y0, z1), v(x0, y1, z1), v(x0, y1, z0), v(x0, y0, z0), color); // -X
        self.quad(v(x1, y0, z1), v(x1, y1, z1), v(x0, y1, z1), v(x0, y0, z1), color); // +Z
        self.quad(v(x0, y0, z0), v(x0, y1, z0), v(x1, y1, z0), v(x1, y0, z0), color); // -Z
    }

    /// Box by centre and half-extents, one colour.
    pub fn cube(&mut self, c: Vec3, half: Vec3, color: [u8; 4]) {
        self.box_lohi(c - half, c + half, color, color);
    }

    /// Cylinder between `a` and `b` with `sides` facets and end caps.
    pub fn cylinder(&mut self, a: Vec3, b: Vec3, r: f32, sides: u32, color: [u8; 4]) {
        let axis = (b - a).normalize_or_zero();
        let up = if axis.y.abs() > 0.9 { Vec3::X } else { Vec3::Y };
        let u = axis.cross(up).normalize();
        let w = axis.cross(u);
        let ring = |c: Vec3, i: u32| {
            let t = i as f32 / sides as f32 * std::f32::consts::TAU;
            c + (u * t.cos() + w * t.sin()) * r
        };
        for i in 0..sides {
            let (p0, p1) = (ring(a, i), ring(a, i + 1));
            let (q0, q1) = (ring(b, i), ring(b, i + 1));
            self.quad(p0, p1, q1, q0, color);
        }
        let ca: Vec<Vec3> = (0..sides).rev().map(|i| ring(a, i)).collect();
        let cb: Vec<Vec3> = (0..sides).map(|i| ring(b, i)).collect();
        self.poly(&ca, color);
        self.poly(&cb, color);
    }

    /// Four-sided pyramid from a square base centred at `base` pointing to `tip`.
    pub fn spike(&mut self, base: Vec3, tip: Vec3, r: f32, color: [u8; 4]) {
        let axis = (tip - base).normalize_or_zero();
        let up = if axis.y.abs() > 0.9 { Vec3::X } else { Vec3::Y };
        let u = axis.cross(up).normalize() * r;
        let w = axis.cross(u.normalize()) * r;
        let c = [base + u, base + w, base - u, base - w];
        for i in 0..4 {
            self.poly(&[c[i], c[(i + 1) % 4], tip], color);
        }
    }

    /// Append another mesh through the current transform.
    pub fn add(&mut self, m: &MeshData, local: Mat4) {
        let t = self.transform.unwrap_or(Mat4::IDENTITY) * local;
        self.mesh.append(m, t);
    }

    pub fn with(&mut self, t: Mat4, f: impl FnOnce(&mut MeshBuilder)) {
        let old = self.transform;
        self.transform = Some(old.unwrap_or(Mat4::IDENTITY) * t);
        f(self);
        self.transform = old;
    }
}

pub fn shade(c: [u8; 4], f: f32) -> [u8; 4] {
    let s = |v: u8| (v as f32 * f).clamp(0.0, 255.0) as u8;
    [s(c[0]), s(c[1]), s(c[2]), c[3]]
}

/// Rotation about Y that turns a +Z-forward model to face `heading` (radians, measured
/// from +X toward +Z in the ground plane).
pub fn face(heading: f32) -> Quat {
    Quat::from_rotation_y(std::f32::consts::FRAC_PI_2 - heading)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounding_sphere_holds_every_vertex() {
        let mut b = MeshBuilder::new();
        b.cube(Vec3::new(1.0, 2.0, 3.0), Vec3::new(0.5, 1.0, 2.0), rgb(0xffffff));
        b.cylinder(Vec3::ZERO, Vec3::new(0.0, 4.0, 0.0), 0.3, 8, rgb(0x808080));
        let m = b.finish();
        let (c, r) = m.bounding_sphere();
        assert!(m.vertices.iter().all(|v| Vec3::from(v.pos).distance(c) <= r + 1e-4));
        assert_eq!(MeshData::default().bounding_sphere(), (Vec3::ZERO, 0.0));
    }

    #[test]
    fn a_mirrored_copy_still_faces_outward() {
        let mut b = MeshBuilder::new();
        b.cube(Vec3::new(3.0, 0.0, 0.0), Vec3::ONE, rgb(0xffffff));
        let m = b.finish();
        let outward = |m: &MeshData| {
            m.indices.chunks_exact(3).all(|t| {
                let v = |i: usize| &m.vertices[t[i] as usize];
                let p = |i: usize| Vec3::from(v(i).pos);
                (p(1) - p(0)).cross(p(2) - p(0)).dot(Vec3::from(v(0).normal)) > 0.0
            })
        };
        assert_eq!(outward(&m), outward(&m.transformed(Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)))));
        assert_eq!(outward(&m), outward(&m.transformed(Mat4::from_scale(Vec3::new(-1.0, -1.0, 1.0)))));
    }

    /// A GLB whose attributes disagree, or whose indices aren't integers, is an error.
    #[cfg(feature = "gltf")]
    #[test]
    fn malformed_primitives_are_errors() {
        let glb = |attributes: &str, extra: &str| {
            let json = format!(
                r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
                "meshes":[{{"primitives":[{{"attributes":{{{attributes}}}{extra}}}]}}],
                "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}},
                {{"bufferView":0,"componentType":5126,"count":2,"type":"VEC3"}},
                {{"bufferView":0,"componentType":5126,"count":3,"type":"SCALAR"}},
                {{"bufferView":1,"componentType":5125,"count":3,"type":"SCALAR"}}],
                "bufferViews":[{{"buffer":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":12}}],"buffers":[{{"byteLength":48}}]}}"#
            );
            let mut json = json.into_bytes();
            while !json.len().is_multiple_of(4) {
                json.push(b' ');
            }
            let mut bin: Vec<u8> = bytemuck::cast_slice(&[0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]).to_vec();
            bin.extend_from_slice(bytemuck::cast_slice(&[0u32, 1, 9]));
            let mut f = b"glTF".to_vec();
            f.extend(2u32.to_le_bytes());
            f.extend((12 + 8 + json.len() as u32 + 8 + bin.len() as u32).to_le_bytes());
            f.extend((json.len() as u32).to_le_bytes());
            f.extend(b"JSON");
            f.extend(&json);
            f.extend((bin.len() as u32).to_le_bytes());
            f.extend(b"BIN\0");
            f.extend(&bin);
            f
        };
        let load = |f: Vec<u8>| load_glb(&f, &mut |_| None).map(|m| m.parts.len());
        assert_eq!(load(glb(r#""POSITION":0,"NORMAL":0"#, "")), Ok(1));
        for (attributes, extra, why) in [(r#""POSITION":0,"NORMAL":1"#, "", "2 Normals"), (r#""POSITION":0"#, r#","indices":2"#, "indices of type"), (r#""POSITION":0"#, r#","indices":3"#, "out of range")] {
            assert!(load(glb(attributes, extra)).unwrap_err().contains(why), "{why}");
            #[cfg(feature = "pbr")]
            assert!(crate::model::ModelData::from_glb(&glb(attributes, extra)).unwrap_err().contains(why), "{why}");
        }
    }

    /// A one-triangle GLB with a node transform and an embedded material colour.
    #[cfg(feature = "gltf")]
    #[test]
    fn loads_a_glb() {
        let pos: [f32; 9] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let bin: Vec<u8> = bytemuck::cast_slice(&pos).to_vec();
        let json = r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],
            "nodes":[{"name":"tri","mesh":0,"translation":[0,2,0]}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0},"material":0}]}],
            "materials":[{"pbrMetallicRoughness":{"baseColorFactor":[1,0.5,0,1]}}],
            "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}],
            "bufferViews":[{"buffer":0,"byteLength":36}],"buffers":[{"byteLength":36}]}"#;
        let mut json = json.as_bytes().to_vec();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let mut glb = Vec::new();
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&((12 + 8 + json.len() + 8 + bin.len()) as u32).to_le_bytes());
        glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);

        let model = load_glb(&glb, &mut |_| None).unwrap();
        let part = model.part("tri").unwrap();
        assert_eq!(part.mesh.indices, [0, 1, 2]);
        assert_eq!(part.mesh.vertices[0].color, [255, 128, 0, 255]);
        let merged = model.merged(|_| true);
        assert_eq!(merged.vertices[2].pos, [0.0, 3.0, 0.0]);
    }
}
