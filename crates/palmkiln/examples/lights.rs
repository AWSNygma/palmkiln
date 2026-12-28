//! 2D rendering effects: a night courtyard lit by torches and a swinging lantern, with hard
//! shadows from the walls, glowing embers drawn with additive blending, a ripple shader on
//! the pond, bloom, a cold colour grade and a vignette, and a HUD drawn after
//! `Frame::end_world` that stays unlit. Tap to drop a torch.
//!
//! `cargo run --release -p palmkiln --example lights`

use palmkiln::camera::ui_uniform;
use palmkiln::font::Font;
use palmkiln::image::{Col, Image, ShelfPacker};
use palmkiln::post2d::Light2D;
use palmkiln::rng::Rng;
use palmkiln::{Blend, Cam, Camera2D, Config, Ctx, Filter, Frame, Game, Gesture, Rect, Rgba, ShaderId, SpriteMaterial, TexId, Uv, V2};

const RIPPLE: &str = r#"
fn shade(f: Frag) -> vec4<f32> {
    // Water: two moving sine ripples shade the pond's colour; params.a.x is time.
    let t = params.a.x;
    let p = f.local * 12.0;
    let w = sin(p.x + t * 1.7) * 0.5 + sin(p.y * 1.3 - t * 1.1) * 0.5;
    let base = sample(f.uv) * f.color;
    return vec4<f32>(base.rgb * (0.85 + 0.15 * w), base.a);
}
"#;

struct Art {
    tex: TexId,
    white: Uv,
    disc: Uv,
    stone: Uv,
    font: Font,
    ripple: ShaderId,
}

struct Demo {
    art: Option<Art>,
    cam: Camera2D,
    walls: Vec<Rect>,
    torches: Vec<V2>,
    t: f32,
}

impl Game for Demo {
    fn init(&mut self, ctx: &mut Ctx) {
        let mut img = Image::new(256, 256);
        let mut pk = ShelfPacker::new(256, 256);
        let (wx, wy) = pk.alloc(4, 4).unwrap();
        img.rect(wx as f32, wy as f32, 4.0, 4.0, Col(1.0, 1.0, 1.0, 1.0));
        let (dx, dy) = pk.alloc(64, 64).unwrap();
        img.circle(dx as f32 + 32.0, dy as f32 + 32.0, 31.0, Col(1.0, 1.0, 1.0, 1.0));
        let (sx, sy) = pk.alloc(32, 32).unwrap();
        img.rect(sx as f32, sy as f32, 32.0, 32.0, Col::hex(0x8c8478));
        img.rect(sx as f32 + 1.0, sy as f32 + 1.0, 14.0, 14.0, Col::hex(0x9a9286));
        img.rect(sx as f32 + 17.0, sy as f32 + 17.0, 14.0, 14.0, Col::hex(0x9a9286));
        let font = Font::bake(&mut img, &mut pk);
        let tex = ctx.gfx.create_texture(256, 256, &img.data, Filter::Linear);
        let ripple = ctx.gfx.create_sprite_shader(RIPPLE).expect("ripple shader");
        // Build every lazily made pipeline now (lights, post), so the first frame doesn't stall.
        ctx.gfx.warm_up();
        self.art = Some(Art { tex, white: Uv::from_px(wx + 1, wy + 1, 2, 2, 256, 256), disc: Uv::from_px(dx, dy, 64, 64, 256, 256), stone: Uv::from_px(sx, sy, 32, 32, 256, 256), font, ripple });
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        let Some(art) = self.art.as_ref() else { return };
        self.t += ctx.dt;
        let t = self.t;
        self.cam.zoom = (ctx.screen.y / 720.0).max(0.1);
        self.cam.center = V2::new(640.0, 360.0);
        for g in ctx.gestures {
            if let Gesture::Tap { pos } = g {
                if self.torches.len() < 12 {
                    self.torches.push(self.cam.screen_to_world(*pos, ctx.screen));
                }
            }
        }
        frame.clear = [0.0, 0.0, 0.0, 1.0];
        frame.world = self.cam.uniform(ctx.screen);
        frame.ui = ui_uniform(ctx.screen);

        // The world: flagstones, a pond with a ripple shader, walls.
        frame.layer(art.tex, Cam::World);
        for y in 0..23 {
            for x in -10..50 {
                frame.rect(x as f32 * 32.0, y as f32 * 32.0, 32.0, 32.0, art.stone, Rgba::WHITE);
            }
        }
        frame.set_material(SpriteMaterial::shader(art.ripple, [t, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        frame.quad(930.0, 470.0, 260.0, 160.0, art.disc, Rgba::rgb(40, 80, 130));
        frame.set_material(SpriteMaterial::default());
        for w in &self.walls {
            frame.rect(w.x, w.y, w.w, w.h, art.white, Rgba::rgb(70, 62, 58));
        }

        // Light: dim blue ambient, torches flickering, a lantern swinging.
        frame.lights.enabled = true;
        frame.lights.ambient = [0.10, 0.12, 0.22];
        for w in &self.walls {
            frame.lights.occluder_rect(*w);
        }
        let mut rng = Rng::new((t * 12.0) as u64);
        let torches: Vec<V2> = [V2::new(200.0, 160.0), V2::new(1080.0, 160.0), V2::new(560.0, 560.0)].into_iter().chain(self.torches.iter().copied()).collect();
        for p in &torches {
            let flicker = 0.9 + 0.2 * rng.f32();
            frame.lights.add(Light2D::point(*p, 300.0 * flicker, [1.0, 0.62, 0.3], 1.1));
        }
        let swing = (t * 0.9).sin() * 0.9;
        frame.lights.add(Light2D::spot(V2::new(640.0, 40.0), 560.0, [0.75, 0.85, 1.0], 1.3, std::f32::consts::FRAC_PI_2 + swing, 0.45));

        // Embers: additive blending, so they glow and feed the bloom.
        frame.set_blend(Blend::Add);
        for (i, p) in torches.iter().enumerate() {
            for k in 0..6 {
                let a = t * (1.5 + k as f32 * 0.3) + i as f32 * 2.0 + k as f32;
                let q = *p + V2::new(a.sin() * 10.0, -((t * 40.0 + k as f32 * 17.0) % 60.0));
                frame.quad(q.x, q.y, 10.0, 10.0, art.disc, Rgba::rgb(255, 140, 40));
            }
            frame.quad(p.x, p.y, 26.0, 26.0, art.disc, Rgba::rgb(255, 200, 120));
        }
        frame.set_blend(Blend::Alpha);

        // Post: bloom, a cold grade, a vignette.
        frame.post.enabled = true;
        frame.post.bloom = 0.6;
        frame.post.bloom_threshold = 0.75;
        frame.post.saturation = 0.85;
        frame.post.tint = [0.92, 0.97, 1.08];
        frame.post.vignette = 0.55;

        // The HUD: after `end_world`, so neither lights nor post touch it.
        frame.end_world();
        frame.layer(art.tex, Cam::Ui);
        let dot = (ctx.ppp * 2.0).round();
        let label = format!("TORCHES {}  TAP TO ADD", torches.len());
        let w = art.font.measure(&label, dot);
        frame.rect(ctx.safe.left + 12.0, 12.0, w + 20.0, Font::height(dot) + 16.0, art.white, Rgba::new(0, 0, 0, 160));
        art.font.draw(frame, &label, ctx.safe.left + 22.0, 20.0, dot, Rgba::WHITE);
    }

    fn inspect(&self) -> Option<String> {
        Some(format!("{{\"torches\":{},\"t\":{:.2}}}", 3 + self.torches.len(), self.t))
    }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "PalmkilnLights", env_prefix: "PK" });
    let walls = vec![
        Rect::new(300.0, 250.0, 40.0, 220.0),
        Rect::new(300.0, 250.0, 260.0, 40.0),
        Rect::new(760.0, 120.0, 40.0, 200.0),
        Rect::new(820.0, 600.0, 220.0, 36.0),
        Rect::new(140.0, 480.0, 120.0, 40.0),
    ];
    palmkiln::run("Palmkiln lights", Demo { art: None, cam: Camera2D::new(V2::new(640.0, 360.0), 1.0), walls, torches: Vec::new(), t: 0.0 });
}

palmkiln::android_main!(main);
