//! A 3D scene under a 2D HUD: low-poly meshes built in code, sun shadows, smoke and a
//! tracer, an orbit camera. Drag to orbit, pinch (scroll on the Mac) to zoom.
//!
//! `cargo run --release -p palmkiln --features 3d --example scene3d`
//! `SCENE3D_COUNT=4000` sets how many crates stand on the field (default 400).
//! `SCENE3D_LOD=1` gives the crate a level of detail: a plain red box below 6% of the
//! screen height, nothing below 2.5%.

use palmkiln::font::Font;
use palmkiln::gfx3d::PLAIN;
use palmkiln::glam::{Mat4, Quat, Vec3};
use palmkiln::image::{Col, Image, ShelfPacker};
use palmkiln::mesh::{rgb, shade, MeshBuilder, UNLIT};
use palmkiln::{camera, Cam, Config, Ctx, Filter, Frame, Game, Gesture, MeshId, Rgba, TexId, Uv};

struct Art {
    tex: TexId,
    white: Uv,
    font: Font,
    ground: MeshId,
    crate_: MeshId,
    tower: MeshId,
    lamp: MeshId,
}

struct Scene3d {
    art: Option<Art>,
    t: f32,
    yaw: f32,
    pitch: f32,
    dist: f32,
    count: usize,
    lod: bool,
}

impl Game for Scene3d {
    fn init(&mut self, ctx: &mut Ctx) {
        let mut img = Image::new(256, 256);
        let mut packer = ShelfPacker::new(256, 256);
        let (wx, wy) = packer.alloc(4, 4).expect("atlas");
        img.rect(wx as f32, wy as f32, 4.0, 4.0, Col(1.0, 1.0, 1.0, 1.0));
        let font = Font::bake(&mut img, &mut packer);
        let tex = ctx.gfx.create_texture(256, 256, &img.data, Filter::Nearest);

        let mut b = MeshBuilder::new();
        b.box_lohi(Vec3::new(-60.0, -0.2, -60.0), Vec3::new(60.0, 0.0, 60.0), rgb(0x6b5a45), rgb(0x8a7556));
        let ground = ctx.gfx.upload_mesh(&b.finish());
        ctx.gfx.set_casts_shadow(ground, false);

        let mut b = MeshBuilder::new();
        let wood = rgb(0xb07a48);
        b.box_lohi(Vec3::new(-0.5, 0.0, -0.5), Vec3::new(0.5, 1.0, 0.5), wood, shade(wood, 1.1));
        for y in [0.12, 0.88] {
            b.cube(Vec3::new(0.0, y, 0.0), Vec3::new(0.52, 0.06, 0.52), shade(wood, 0.7));
        }
        let crate_ = ctx.gfx.upload_mesh(&b.finish());
        if self.lod {
            let mut b = MeshBuilder::new();
            b.box_lohi(Vec3::new(-0.5, 0.0, -0.5), Vec3::new(0.5, 1.0, 0.5), rgb(0xc03020), rgb(0xe04030));
            let far = ctx.gfx.upload_mesh(&b.finish());
            ctx.gfx.set_mesh_lods(crate_, &[(0.06, Some(far)), (0.025, None)]);
        }

        let mut b = MeshBuilder::new();
        let stone = rgb(0x9a968c);
        b.cylinder(Vec3::ZERO, Vec3::new(0.0, 5.0, 0.0), 1.2, 10, stone);
        b.cube(Vec3::new(0.0, 5.2, 0.0), Vec3::new(1.5, 0.3, 1.5), shade(stone, 0.85));
        b.spike(Vec3::new(0.0, 5.5, 0.0), Vec3::new(0.0, 7.5, 0.0), 1.5, rgb(0x7a3b2e));
        let tower = ctx.gfx.upload_mesh(&b.finish());

        let mut b = MeshBuilder::new();
        b.surface = UNLIT;
        b.cube(Vec3::ZERO, Vec3::splat(0.25), rgb(0xffd27a));
        let lamp = ctx.gfx.upload_mesh(&b.finish());

        self.art = Some(Art { tex, white: Uv::from_px(wx + 1, wy + 1, 2, 2, 256, 256), font, ground, crate_, tower, lamp });
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        for g in ctx.gestures {
            match *g {
                Gesture::Drag { delta, .. } => {
                    self.yaw -= delta.x * 0.005;
                    self.pitch = (self.pitch + delta.y * 0.004).clamp(0.15, 1.4);
                }
                Gesture::Pinch { scale, .. } => self.dist = (self.dist / scale).clamp(8.0, 120.0),
                _ => {}
            }
        }
        self.t += ctx.dt;
        let Some(art) = &self.art else { return };
        let (w, h) = (ctx.screen.x, ctx.screen.y);

        let s = &mut frame.scene;
        s.enabled = true;
        s.clear = [0.42, 0.55, 0.72, 1.0];
        let target = Vec3::new(0.0, 1.0, 0.0);
        let eye = target + Vec3::new(self.yaw.cos() * self.pitch.cos(), self.pitch.sin(), self.yaw.sin() * self.pitch.cos()) * self.dist;
        s.look(eye, target, 0.85, w / h);
        s.sun_dir = Vec3::new(-0.45, 0.8, 0.35).normalize();
        s.sun_color = Vec3::new(1.25, 1.1, 0.9);
        s.sky = Vec3::new(0.28, 0.34, 0.45);
        s.ground = Vec3::new(0.18, 0.14, 0.1);
        s.shadow_center = target;
        s.shadow_radius = 40.0;
        s.haze_color = Vec3::new(0.62, 0.68, 0.76);
        s.haze_center = eye;
        s.haze_near = 30.0;
        s.haze_far = 110.0;
        s.haze_amount = 0.8;
        s.time = self.t;

        s.draw(art.ground, Mat4::IDENTITY, PLAIN);
        // Crates on a spiral, some spinning.
        for i in 0..self.count {
            let a = i as f32 * 2.399;
            let r = 3.0 + (i as f32).sqrt() * 2.2;
            let p = Vec3::new(a.cos() * r, 0.0, a.sin() * r);
            let spin = if i % 7 == 0 { self.t * 1.5 } else { a };
            let size = 0.8 + (i % 5) as f32 * 0.15;
            let m = Mat4::from_scale_rotation_translation(Vec3::splat(size), Quat::from_rotation_y(spin), p);
            let flash = if i % 31 == 0 { (self.t * 4.0 + i as f32).sin().max(0.0) * 0.6 } else { 0.0 };
            s.draw(art.crate_, m, [1.0, 1.0, 1.0, flash]);
            s.contact(p - Vec3::X * 0.3 * size, p + Vec3::X * 0.3 * size, 0.75 * size, 0.5);
        }
        for k in 0..4 {
            let a = k as f32 * std::f32::consts::FRAC_PI_2 + 0.4;
            let p = Vec3::new(a.cos() * 9.0, 0.0, a.sin() * 9.0);
            s.draw(art.tower, Mat4::from_translation(p), PLAIN);
            s.draw(art.lamp, Mat4::from_translation(p + Vec3::new(0.0, 5.75, 0.0)), PLAIN);
            for j in 0..6 {
                let f = ((self.t * 0.6 + j as f32 / 6.0) % 1.0) * 1.0;
                let q = p + Vec3::new(0.4 + f * 1.5, 7.6 + f * 4.0, 0.2);
                let fade = 1.0 - f;
                s.plume(q, 0.5 + f * 1.4, (k * 6 + j) as f32 * 1.37, [0.55 * fade, 0.55 * fade, 0.58 * fade, 0.7 * fade]);
            }
        }
        // A tracer crossing the field, additive.
        let x = ((self.t * 0.7) % 2.0 - 1.0) * 30.0;
        s.line(Vec3::new(x - 3.0, 2.0, -6.0), Vec3::new(x, 2.0, -6.0), 0.08, 0.6, [1.0, 0.8, 0.4, 0.0]);

        // HUD.
        frame.ui = camera::ui_uniform(ctx.screen);
        frame.layer(art.tex, Cam::Ui);
        let dot = (2.0 * ctx.ppp).round();
        let x = ctx.safe.left + 12.0 * ctx.ppp;
        let y = ctx.safe.top + 12.0 * ctx.ppp;
        frame.rect(x - 6.0 * ctx.ppp, y - 6.0 * ctx.ppp, 250.0 * ctx.ppp, 34.0 * ctx.ppp, art.white, Rgba::new(0, 0, 0, 120));
        art.font.draw_shadowed(frame, "PALMKILN 3D", x, y, dot, Rgba::rgb(255, 214, 120));
        let (seen, shadow) = ctx.gfx.scene_drawn();
        let line = format!("DRAWN {seen}  SHADOW {shadow}");
        art.font.draw_shadowed(frame, &line, x, y + Font::height(dot) * 1.5, (dot * 0.75).round(), Rgba::rgb(220, 224, 232));
    }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "Scene3D", env_prefix: "PK" });
    let count = std::env::var("SCENE3D_COUNT").ok().and_then(|v| v.parse().ok()).unwrap_or(400);
    let lod = std::env::var("SCENE3D_LOD").is_ok_and(|v| v == "1");
    palmkiln::run("Palmkiln 3D", Scene3d { art: None, t: 0.0, yaw: 0.9, pitch: 0.55, dist: 34.0, count, lod });
}

palmkiln::android_main!(main);
