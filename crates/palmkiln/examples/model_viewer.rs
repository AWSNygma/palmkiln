//! glTF model viewer for the PBR renderer (feature `pbr`): orbit a model, play its clips,
//! cycle its material variants, and capture frames.
//!
//! `PK_MODEL=hero.glb cargo run --release -p palmkiln --features pbr --example model_viewer`
//!
//! Drag to orbit, pinch or scroll to zoom, tap for the next variant, double tap for the next
//! clip. Without `PK_MODEL` it shows spheres of every metallic/roughness pair. Flags (all
//! optional):
//!
//! | Flag | Effect |
//! |---|---|
//! | `PK_MODEL=a.glb,b.glb` | Models to show, side by side |
//! | `PK_CLIP=idle` | Clip to play (name or index; default `idle`, else the first) |
//! | `PK_VARIANT=1` | Material variant (name or index) |
//! | `PK_COUNT=20` | Copies of the first model in a grid, each at its own time |
//! | `PK_YAW`, `PK_PITCH`, `PK_DIST`, `PK_SPIN` | Camera angles (radians), distance (radii), auto-orbit (rad/s, default 0.15) |
//! | `PK_TIME=1.5` | Start time of the clip (seconds) |
//! | `PK_ORTHO=1` | Orthographic camera |
//! | `PK_TONEMAP=tony\|neutral\|aces\|none`, `PK_EV=9.7` | Display transform, exposure |
//! | `PK_SHADOW=4096`, `PK_MSAA=1` | Renderer settings |
//! | `PK_FIRE=1` | A campfire point light with additive sparks |
//! | `PK_PORTRAIT=1` | A portrait of the first model rendered into a texture, drawn in the HUD (`PK_PORTRAIT=once`: rendered in the first 8 frames only; the texture keeps it) |
//! | `PK_BACKDROP=1` | A painted backdrop behind the 3D view |
//! | `PK_GROUND=0` | No ground |
//! | `PK_MORPH=3:1.0` | Force morph target 3 of every morphing mesh to weight 1 |
//! | `PK_PBR_SCALE=0.7` | Render the 3D view at this fraction of the screen |
//! | `PK_OPACITY=0.5`, `PK_FLASH=0.6`, `PK_TINT=1,0.4,0.4`, `PK_UNLIT=1`, `PK_HIDE=3` | Draw options for every model (`PK_HIDE`: mesh mask) |

use palmkiln::anim::Pose;
use palmkiln::font::Font;
use palmkiln::glam::{Mat4, Vec3};
use palmkiln::image::{Col, Image, ShelfPacker};
use palmkiln::model::{srgb, Material, ModelData, Primitive, Vertex};
use palmkiln::pbr::{Backdrop, DrawOpts, EnvId, EnvSource, Model, PbrConfig, PointLight, Tonemap};
use palmkiln::platform::engine_env;
use palmkiln::{camera, Cam, Config, Ctx, Filter, Frame, Game, Gesture, Rgba, TexId, Uv};

struct Shown {
    name: String,
    model: Model,
    pose: Pose,
    clips: Vec<usize>,
    clip: usize,
    variant: Option<usize>,
    /// Puts the model on the ground at the origin.
    place: Mat4,
    radius: f32,
}

struct Art {
    tex: TexId,
    white: Uv,
    spark: Uv,
    font: Font,
    shown: Vec<Shown>,
    ground: Option<Model>,
    env: EnvId,
    portrait: Option<TexId>,
    backdrop: Option<TexId>,
}

struct Viewer {
    art: Option<Art>,
    t: f32,
    yaw: f32,
    pitch: f32,
    dist: f32,
    spin: f32,
    count: usize,
    cpu: Vec<f32>,
    since: f32,
    frames: u32,
}

fn flag(name: &str) -> Option<String> {
    engine_env(name)
}

fn flag_f(name: &str, default: f32) -> f32 {
    flag(name).and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// A dusk sky: warm horizon under a cool zenith, a low amber sun, dark ground.
fn dusk(d: Vec3) -> Vec3 {
    let up = d.y.clamp(0.0, 1.0);
    let horizon = Vec3::new(0.70, 0.40, 0.21);
    let zenith = Vec3::new(0.17, 0.27, 0.46);
    let ground = Vec3::new(0.12, 0.08, 0.05);
    let sky = horizon.lerp(zenith, up.sqrt());
    let below = (-d.y * 4.0).clamp(0.0, 1.0);
    let sun_dir = Vec3::new(-0.62, 0.30, 0.72).normalize();
    let glow = d.dot(sun_dir).max(0.0).powf(24.0) * 6.0 + d.dot(sun_dir).max(0.0).powf(4.0) * 0.6;
    let rim = Vec3::new(0.35, 0.22, -0.9).normalize();
    let cool = d.dot(rim).max(0.0).powf(6.0) * 1.4;
    sky.lerp(ground, below) + Vec3::new(1.0, 0.62, 0.32) * glow + Vec3::new(0.35, 0.6, 1.0) * cool
}

fn sphere(r: f32, rings: u32, segs: u32) -> Primitive {
    let mut vertices = Vec::new();
    for i in 0..=rings {
        let v = i as f32 / rings as f32;
        let th = v * std::f32::consts::PI;
        for j in 0..=segs {
            let u = j as f32 / segs as f32;
            let ph = u * std::f32::consts::TAU;
            let n = Vec3::new(th.sin() * ph.cos(), th.cos(), th.sin() * ph.sin());
            vertices.push(Vertex { pos: (n * r).into(), normal: n.into(), uv: [u, v], ..Default::default() });
        }
    }
    let mut indices = Vec::new();
    for i in 0..rings {
        for j in 0..segs {
            let a = i * (segs + 1) + j;
            let b = a + segs + 1;
            indices.extend_from_slice(&[a, a + 1, b, a + 1, b + 1, b]);
        }
    }
    let mut p = Primitive::new(vertices, indices);
    p.generate_tangents();
    p
}

/// Spheres of every metallic (rows) and roughness (columns) pair, for checking the BRDF.
fn sphere_grid() -> ModelData {
    let mut d = ModelData::default();
    let ball = sphere(0.4, 24, 48);
    for row in 0..2 {
        for col in 0..6 {
            let mi = d.materials.len();
            d.materials.push(Material {
                name: format!("m{row} r{col}"),
                base_color: if row == 0 { [0.8, 0.12, 0.08, 1.0] } else { [0.95, 0.75, 0.4, 1.0] },
                metallic: row as f32,
                roughness: (col as f32 / 5.0).max(0.05),
                ..Default::default()
            });
            let mut p = ball.clone();
            p.material = Some(mi);
            d.meshes.push(palmkiln::model::Mesh { name: format!("ball {row} {col}"), primitives: vec![p], ..Default::default() });
            d.nodes.push(palmkiln::model::Node {
                name: format!("ball {row} {col}"),
                local: palmkiln::model::Trs { t: Vec3::new((col as f32 - 2.5) * 1.0, 0.45 + row as f32 * 1.0, 0.0), ..Default::default() },
                mesh: Some(d.meshes.len() - 1),
                ..Default::default()
            });
            d.roots.push(d.nodes.len() - 1);
        }
    }
    d
}

fn ground() -> ModelData {
    let mut img = vec![0u8; 256 * 256 * 4];
    for y in 0..256 {
        for x in 0..256 {
            // Sandy noise with faint tile lines.
            let h = ((x * 7919 + y * 104729) ^ (x * y)) % 97;
            let line = x % 64 < 2 || y % 64 < 2;
            let v = 150 + (h as i32 - 48) / 3 - if line { 28 } else { 0 };
            let i = (y * 256 + x) * 4;
            img[i..i + 4].copy_from_slice(&[v as u8, (v * 82 / 100) as u8, (v * 62 / 100) as u8, 255]);
        }
    }
    let mut d = ModelData::single(
        "ground",
        Primitive::grid([40.0, 40.0], 40, 40, 4.0, |x, z| 0.04 * (x * 0.7).sin() * (z * 0.5).cos()),
        Material { name: "ground".into(), roughness: 0.92, ..Default::default() },
    );
    let tex = d.add_image(palmkiln::model::TextureData::rgba8("sand", 256, 256, img, true));
    d.materials[0].base_color_tex = Some(palmkiln::model::TexRef::new(tex));
    d
}

impl Viewer {
    fn load(&self, ctx: &mut Ctx) -> Vec<Shown> {
        let mut out = Vec::new();
        let paths: Vec<String> = flag("MODEL").map(|v| v.split(',').map(|s| s.to_string()).collect()).unwrap_or_default();
        let mut sources: Vec<(String, ModelData)> = Vec::new();
        for path in &paths {
            let t0 = std::time::Instant::now();
            let bytes = match std::fs::read(path) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("[viewer] {path}: {e}");
                    continue;
                }
            };
            match ModelData::from_glb(&bytes) {
                Ok(mut d) => {
                    d.decode_unsupported(ctx.gfx.texture_caps());
                    println!("[viewer] {path}: decoded in {:.0} ms, {} warnings", t0.elapsed().as_secs_f64() * 1000.0, d.warnings.len());
                    for w in &d.warnings {
                        println!("[viewer]   {w}");
                    }
                    let name = std::path::Path::new(path).file_stem().map_or(path.clone(), |s| s.to_string_lossy().into_owned());
                    sources.push((name, d));
                }
                Err(e) => eprintln!("[viewer] {path}: {e}"),
            }
        }
        if sources.is_empty() {
            sources.push(("spheres".into(), sphere_grid()));
        }
        for (name, d) in sources {
            let t0 = std::time::Instant::now();
            let model = ctx.gfx.upload_model(&d);
            let info = model.info();
            println!(
                "[viewer] {name}: uploaded in {:.0} ms, {:.1} MB on the GPU, {} clips {:?}, {} variants {:?}",
                t0.elapsed().as_secs_f64() * 1000.0,
                ctx.gfx.model_bytes(&model) as f64 / 1e6,
                info.clips.len(),
                info.clips.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
                info.variants.len(),
                info.variants
            );
            let clips: Vec<usize> = (0..info.clips.len()).collect();
            let clip = match flag("CLIP") {
                Some(c) => c.parse().ok().or_else(|| info.clip(&c)).unwrap_or(0),
                None => info.clip("idle").unwrap_or(0),
            };
            let variant = flag("VARIANT").and_then(|v| v.parse().ok().or_else(|| info.variant(&v)));
            let (lo, hi) = info.bounds;
            let c = (lo + hi) * 0.5;
            let place = Mat4::from_translation(Vec3::new(-c.x, -lo.y, -c.z));
            let radius = ((hi - lo) * 0.5).length().max(0.1);
            let pose = info.rest_pose();
            out.push(Shown { name, pose, clips, clip, variant, place, radius, model });
        }
        out
    }
}

impl Game for Viewer {
    fn init(&mut self, ctx: &mut Ctx) {
        let shadow = flag_f("SHADOW", 2048.0) as u32;
        let msaa = flag_f("MSAA", 4.0) as u32;
        ctx.gfx.configure_pbr(PbrConfig { shadow_size: shadow, msaa, ..Default::default() });
        if let Some(scale) = flag("PBR_SCALE").and_then(|v| v.parse().ok()) {
            ctx.gfx.set_pbr_scale(scale);
        }

        let mut img = Image::new(256, 256);
        let mut packer = ShelfPacker::new(256, 256);
        let (wx, wy) = packer.alloc(4, 4).expect("atlas");
        img.rect(wx as f32, wy as f32, 4.0, 4.0, Col(1.0, 1.0, 1.0, 1.0));
        let (sx, sy) = packer.alloc(32, 32).expect("atlas");
        img.shade(sx as f32, sy as f32, sx as f32 + 32.0, sy as f32 + 32.0, |x, y| {
            let d = ((x - sx as f32 - 16.0).powi(2) + (y - sy as f32 - 16.0).powi(2)).sqrt() / 16.0;
            (Col(1.0, 1.0, 1.0, (1.0 - d).clamp(0.0, 1.0).powi(2)), -1.0)
        });
        let font = Font::bake(&mut img, &mut packer);
        let tex = ctx.gfx.create_texture(256, 256, &img.data, Filter::Linear);

        let t0 = std::time::Instant::now();
        let env = ctx.gfx.create_environment(&EnvSource::Sky(&dusk), 128);
        println!("[viewer] environment in {:.1} ms (CPU side)", t0.elapsed().as_secs_f64() * 1000.0);
        let shown = self.load(ctx);
        let ground = (flag("GROUND").as_deref() != Some("0")).then(|| ctx.gfx.upload_model(&ground()));
        let portrait = flag("PORTRAIT").map(|_| ctx.gfx.create_render_target(320, 320));
        let backdrop = flag("BACKDROP").map(|_| {
            let (w, h) = (480, 270);
            let mut b = Image::new(w, h);
            b.shade(0.0, 0.0, w as f32, h as f32, |_, y| {
                let t = y / h as f32;
                (Col(0.12 + 0.5 * t, 0.10 + 0.22 * t, 0.16 + 0.05 * t, 1.0), -1.0)
            });
            b.circle(330.0, 110.0, 36.0, Col(1.0, 0.86, 0.6, 1.0));
            for k in 0..9 {
                let x = 20.0 + k as f32 * 55.0;
                b.poly(&[(x, 270.0), (x + 22.0, 150.0 + (k % 3) as f32 * 25.0), (x + 44.0, 270.0)], Col(0.08, 0.06, 0.09, 1.0));
            }
            ctx.gfx.create_texture(w, h, &b.data, Filter::Linear)
        });
        self.art = Some(Art { tex, white: Uv::from_px(wx + 1, wy + 1, 2, 2, 256, 256), spark: Uv::from_px(sx, sy, 32, 32, 256, 256), font, shown, ground, env, portrait, backdrop });
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        let Some(art) = self.art.as_mut() else { return };
        for g in ctx.gestures {
            match *g {
                Gesture::Drag { delta, .. } => {
                    self.yaw -= delta.x * 0.006;
                    self.pitch = (self.pitch + delta.y * 0.004).clamp(-0.2, 1.45);
                    self.spin = 0.0;
                }
                Gesture::Pinch { scale, .. } => self.dist = (self.dist / scale).clamp(0.3, 20.0),
                Gesture::DoubleTap { .. } => {
                    for s in &mut art.shown {
                        if !s.clips.is_empty() {
                            s.clip = (s.clip + 1) % s.clips.len();
                        }
                    }
                }
                Gesture::Tap { .. } => {
                    for s in &mut art.shown {
                        let n = s.model.info().variants.len();
                        if n > 0 {
                            s.variant = match s.variant {
                                Some(v) if v + 1 < n => Some(v + 1),
                                Some(_) => None,
                                None => Some(0),
                            };
                        }
                    }
                }
                _ => {}
            }
        }
        self.t += ctx.dt;
        self.yaw += self.spin * ctx.dt;
        let (w, h) = (ctx.screen.x, ctx.screen.y);
        let cpu0 = std::time::Instant::now();

        // Layout: models in a row, or the first model in a grid of `count`.
        let gap = art.shown.iter().map(|s| s.radius).fold(0.0, f32::max) * 1.6;
        let count = if self.count > 1 { self.count } else { art.shown.len() };
        let cols = if self.count > 1 { (count as f32).sqrt().ceil() as usize } else { count };
        let rows = count.div_ceil(cols);
        let spot = |i: usize| Vec3::new((i % cols) as f32 - (cols as f32 - 1.0) * 0.5, 0.0, (i / cols) as f32 - (rows as f32 - 1.0) * 0.5) * gap;
        let radius = art.shown.first().map_or(1.0, |s| s.radius);
        let extent = gap * 0.5 * (cols.max(rows) as f32 - 1.0) + radius;
        let target = Vec3::new(0.0, radius * 0.9, 0.0);
        // Fit the whole extent in the 0.6 rad field of view.
        let dist = extent / 0.3f32.tan() * 1.1 * self.dist;
        let eye = target + Vec3::new(self.yaw.sin() * self.pitch.cos(), self.pitch.sin(), self.yaw.cos() * self.pitch.cos()) * dist;

        let s = &mut frame.pbr;
        s.enabled = true;
        if flag("ORTHO").is_some() {
            s.ortho(eye, target, extent * 2.6 * self.dist, w / h, 0.05, dist * 4.0);
        } else {
            s.look_range(eye, target, 0.6, w / h, (dist * 0.02).max(0.02), dist * 6.0);
        }
        // Hivebreakers' dusk settings on Bevy (sun, fill, ambient, environment, exposure,
        // bloom, Tony McMapface, grading) as the baseline look.
        s.sun.direction = Vec3::new(-0.85, 0.68, 0.48).normalize();
        s.sun.color = srgb(1.0, 0.75, 0.54);
        s.sun.illuminance = 2450.0;
        s.fill.direction = Vec3::new(-0.3, 0.24, -1.0).normalize();
        s.fill.color = srgb(0.49, 0.72, 1.0);
        s.fill.illuminance = 940.0;
        s.ambient = srgb(0.65, 0.75, 0.94) * 310.0;
        s.environment = Some(art.env);
        s.env_intensity = 360.0;
        s.ev100 = flag_f("EV", 9.7);
        s.shadow.center = Vec3::new(0.0, radius * 0.5, 0.0);
        s.shadow.radius = extent * 1.3;
        s.shadow.depth_bias = 0.04 * radius.min(2.0) * 0.5;
        s.shadow.normal_bias = 1.2;
        s.post.tonemap = match flag("TONEMAP").as_deref() {
            Some("neutral") => Tonemap::PbrNeutral,
            Some("aces") => Tonemap::Aces,
            Some("none") => Tonemap::None,
            _ => Tonemap::TonyMcMapface,
        };
        s.post.bloom.intensity = 0.12;
        s.post.bloom.low_frequency_boost = 0.27;
        s.post.bloom.threshold = 0.72;
        s.post.bloom.threshold_softness = 0.52;
        s.post.post_saturation = 0.83;
        s.post.contrast = 1.08;
        s.fog.color = srgb(0.41, 0.29, 0.23);
        s.fog.amount = 1.0;
        s.fog.start = dist * 1.5;
        s.fog.end = dist * 6.0;
        s.clear = [0.09, 0.06, 0.05, 1.0];
        s.time = self.t;
        s.backdrop = art.backdrop.map(|tex| Backdrop { tex, uv: Uv::FULL, tint: Rgba::WHITE });
        if s.backdrop.is_some() {
            s.clear = [0.0; 4];
        }
        if let Some(g) = &art.ground {
            s.draw_model(g, Mat4::IDENTITY, &DrawOpts { cast_shadow: false, ..Default::default() });
        }
        let t0 = flag_f("TIME", 0.0);
        for i in 0..count {
            let shown = if self.count > 1 { 0 } else { i };
            let sh = &mut art.shown[shown];
            let info = sh.model.info_arc();
            let t = t0 + self.t + i as f32 * 0.37;
            if let Some(&c) = sh.clips.get(sh.clip) {
                info.sample(c, t, true, &mut sh.pose, 1.0);
            }
            if let Some((k, w)) = flag("MORPH").and_then(|v| v.split_once(':').and_then(|(k, w)| Some((k.parse::<usize>().ok()?, w.parse::<f32>().ok()?)))) {
                for (mi, m) in info.meshes.iter().enumerate() {
                    if k < m.default_weights.len() {
                        sh.pose.mesh_weights_mut(&info, mi)[k] = w;
                    }
                }
            }
            let m = Mat4::from_translation(spot(i)) * sh.place;
            let tint = flag("TINT").map(|v| {
                let c: Vec<f32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                [c.first().copied().unwrap_or(1.0), c.get(1).copied().unwrap_or(1.0), c.get(2).copied().unwrap_or(1.0), 1.0]
            });
            let opts = DrawOpts {
                pose: Some(&sh.pose),
                variant: sh.variant,
                opacity: flag_f("OPACITY", 1.0),
                flash: flag_f("FLASH", 0.0),
                tint: tint.unwrap_or([1.0; 4]),
                unlit: flag("UNLIT").is_some(),
                hidden_meshes: flag_f("HIDE", 0.0) as u64,
                ..Default::default()
            };
            s.draw_model(&sh.model, m, &opts);
        }
        if flag("FIRE").is_some() {
            let p = Vec3::new(extent * 0.9, 0.0, extent * 0.6);
            let flicker = 1.0 + 0.15 * (self.t * 13.0).sin() * (self.t * 7.3).cos();
            s.point_lights.push(PointLight { position: p + Vec3::Y * 0.9, color: srgb(1.0, 0.45, 0.16), intensity: 51000.0 * flicker, range: 7.5, radius: 0.5 });
            for k in 0..40 {
                let f = ((self.t * 0.8 + k as f32 * 0.137) % 1.0).max(0.0);
                let a = k as f32 * 2.4;
                let q = p + Vec3::new(a.cos() * 0.25 * (1.0 - f), 0.2 + f * 1.6, a.sin() * 0.25 * (1.0 - f));
                let e = (1.0 - f) * 3.0;
                s.particle(art.tex, q, 0.12 * (1.0 - f * 0.5), a, art.spark, [1.0 * e, 0.45 * e, 0.12 * e, 0.0]);
            }
            s.decal(art.tex, p + Vec3::Y * 0.02, Vec3::X * 1.2, Vec3::Z * 1.2, art.spark, [0.0, 0.0, 0.0, 0.6]);
        }

        // A portrait bust of the first model in a render target.
        self.frames += 1;
        let portrait_now = flag("PORTRAIT").as_deref() != Some("once") || self.frames <= 8;
        if let (Some(target), Some(sh), true) = (art.portrait, art.shown.first(), portrait_now) {
            let main = &frame.pbr;
            let (sun, fill, ambient, environment, env_intensity, post) = (main.sun, main.fill, main.ambient, main.environment, main.env_intensity, main.post);
            let p = frame.pbr_offscreen(target);
            let (lo, hi) = sh.model.info().bounds;
            let head = Vec3::new(0.0, (hi.y - lo.y) * 0.86, 0.0);
            p.look_range(head + Vec3::new(0.0, 0.05, 1.0) * (hi.y - lo.y) * 0.45, head, 0.5, 1.0, 0.05, 20.0);
            p.clear = [0.0, 0.0, 0.0, 0.0];
            p.sun = sun;
            p.fill = fill;
            p.ambient = ambient;
            p.environment = environment;
            p.env_intensity = env_intensity;
            p.post = post;
            p.shadow.enabled = false;
            p.draw_model(&sh.model, sh.place, &DrawOpts { pose: Some(&sh.pose), variant: sh.variant, cast_shadow: false, ..Default::default() });
        }
        let cpu = cpu0.elapsed().as_secs_f32() * 1000.0;
        self.cpu.push(cpu);
        self.since += ctx.dt;
        if self.since >= 2.0 && !self.cpu.is_empty() {
            let avg = self.cpu.iter().sum::<f32>() / self.cpu.len() as f32;
            let (drawn, shadow) = ctx.gfx.pbr_drawn();
            println!("[viewer] frames={} cpu(anim+draw) avg={avg:.3}ms models={count} prims drawn={drawn} shadow={shadow}", self.cpu.len());
            self.cpu.clear();
            self.since = 0.0;
        }

        // HUD.
        frame.ui = camera::ui_uniform(ctx.screen);
        if let Some(target) = art.portrait {
            frame.layer(target, Cam::Ui);
            let size = 150.0 * ctx.ppp;
            frame.rect(w - ctx.safe.right - size - 12.0 * ctx.ppp, ctx.safe.top + 12.0 * ctx.ppp, size, size, Uv::FULL, Rgba::WHITE);
        }
        frame.layer(art.tex, Cam::Ui);
        let dot = (2.0 * ctx.ppp).round();
        let x = ctx.safe.left + 12.0 * ctx.ppp;
        let y = ctx.safe.top + 12.0 * ctx.ppp;
        frame.rect(x - 6.0 * ctx.ppp, y - 6.0 * ctx.ppp, 330.0 * ctx.ppp, 46.0 * ctx.ppp, art.white, Rgba::new(0, 0, 0, 120));
        let first = &art.shown[0];
        let info = first.model.info();
        let clip = first.clips.get(first.clip).map_or("-", |&c| info.clips[c].name.as_str());
        let variant = first.variant.map_or("default".to_string(), |v| info.variants.get(v).cloned().unwrap_or_default());
        let title = format!("{}  {}  {}", first.name.to_uppercase(), clip.to_uppercase(), variant.to_uppercase());
        art.font.draw_shadowed(frame, &title, x, y, dot, Rgba::rgb(255, 214, 120));
        let (drawn, shadow) = ctx.gfx.pbr_drawn();
        let gpu = ctx.gfx.gpu_ms().map_or(String::new(), |g| format!("  GPU {g:.2} MS"));
        let line = format!("DRAWN {drawn}  SHADOW {shadow}  CPU {cpu:.2} MS{gpu}");
        art.font.draw_shadowed(frame, &line, x, y + Font::height(dot) * 1.5, (dot * 0.75).round(), Rgba::rgb(220, 224, 232));
    }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "ModelViewer", env_prefix: "PK" });
    let count = flag_f("COUNT", 1.0) as usize;
    let viewer = Viewer {
        art: None,
        t: 0.0,
        yaw: flag_f("YAW", 0.5),
        pitch: flag_f("PITCH", 0.18),
        dist: flag_f("DIST", 1.0),
        spin: flag_f("SPIN", 0.15),
        count,
        cpu: Vec::with_capacity(256),
        since: 0.0,
        frames: 0,
    };
    palmkiln::run("Palmkiln model viewer", viewer);
}

palmkiln::android_main!(main);
