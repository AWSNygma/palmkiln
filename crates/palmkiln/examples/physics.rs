//! Rigid bodies (feature `physics`): crates and balls tumble down ramps into a pit; tap to
//! drop more. Bodies are drawn as sprites at their positions, and `World::debug_draw`
//! outlines the colliders on top. The simulation steps at a fixed 60 Hz.
//!
//! `cargo run --release -p palmkiln --features physics --example physics`

use palmkiln::camera::ui_uniform;
use palmkiln::font::Font;
use palmkiln::image::{Col, Image, ShelfPacker};
use palmkiln::physics::{Body, BodyId, Shape, World};
use palmkiln::{Cam, Camera2D, Config, Ctx, Filter, FixedStep, Frame, Game, Gesture, Rgba, TexId, Uv, V2};

struct Art {
    tex: TexId,
    white: Uv,
    disc: Uv,
    font: Font,
}

struct Demo {
    art: Option<Art>,
    world: World,
    things: Vec<(BodyId, bool, f32, Rgba)>,
    step: FixedStep,
    cam: Camera2D,
    n: u32,
}

impl Demo {
    fn drop(&mut self, p: V2) {
        self.n += 1;
        let ball = self.n.is_multiple_of(3);
        let size = 24.0 + (self.n * 37 % 5) as f32 * 6.0;
        let shape = if ball { Shape::Circle(size * 0.5) } else { Shape::Box(size, size) };
        let id = self.world.add(&Body { restitution: if ball { 0.5 } else { 0.1 }, user: self.n as u64, ..Body::dynamic(shape, p) });
        let hue = [Rgba::rgb(230, 120, 70), Rgba::rgb(90, 170, 230), Rgba::rgb(240, 200, 80), Rgba::rgb(130, 210, 120)][self.n as usize % 4];
        self.things.push((id, ball, size, hue));
    }
}

impl Game for Demo {
    fn init(&mut self, ctx: &mut Ctx) {
        let mut img = Image::new(256, 256);
        let mut pk = ShelfPacker::new(256, 256);
        let (wx, wy) = pk.alloc(4, 4).unwrap();
        img.rect(wx as f32, wy as f32, 4.0, 4.0, Col(1.0, 1.0, 1.0, 1.0));
        let (dx, dy) = pk.alloc(64, 64).unwrap();
        img.circle(dx as f32 + 32.0, dy as f32 + 32.0, 31.0, Col(1.0, 1.0, 1.0, 1.0));
        let font = Font::bake(&mut img, &mut pk);
        let tex = ctx.gfx.create_texture(256, 256, &img.data, Filter::Linear);
        self.art = Some(Art { tex, white: Uv::from_px(wx + 1, wy + 1, 2, 2, 256, 256), disc: Uv::from_px(dx, dy, 64, 64, 256, 256), font });
        // The pit and two ramps.
        let w = &mut self.world;
        w.add(&Body::fixed(Shape::Chain(vec![V2::new(-40.0, 0.0), V2::new(-40.0, 700.0), V2::new(1320.0, 700.0), V2::new(1320.0, 0.0)]), V2::default()));
        w.add(&Body { angle: 0.35, ..Body::fixed(Shape::Box(560.0, 24.0), V2::new(360.0, 260.0)) });
        w.add(&Body { angle: -0.3, ..Body::fixed(Shape::Box(520.0, 24.0), V2::new(900.0, 460.0)) });
        for i in 0..24 {
            self.drop(V2::new(120.0 + (i % 8) as f32 * 40.0, -40.0 - (i / 8) as f32 * 60.0));
        }
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        let Some(art) = self.art.as_ref() else { return };
        let (tex, white, disc) = (art.tex, art.white, art.disc);
        self.cam.zoom = (ctx.screen.y / 760.0).max(0.1);
        self.cam.center = V2::new(640.0, 340.0);
        let taps: Vec<V2> = ctx.gestures.iter().filter_map(|g| if let Gesture::Tap { pos } = g { Some(self.cam.screen_to_world(*pos, ctx.screen)) } else { None }).collect();
        for p in taps {
            self.drop(p);
        }
        for _ in self.step.ticks(ctx.dt) {
            self.world.step(1.0 / 60.0);
        }
        frame.clear = [0.07, 0.08, 0.1, 1.0];
        frame.world = self.cam.uniform(ctx.screen);
        frame.ui = ui_uniform(ctx.screen);
        frame.layer(tex, Cam::World);
        for &(id, ball, size, col) in &self.things {
            let Some((p, a)) = self.world.position(id) else { continue };
            frame.quad_rot(p.x, p.y, size, size, a, if ball { disc } else { white }, col);
        }
        self.world.debug_draw(frame, white, 2.0);
        frame.layer(tex, Cam::Ui);
        let dot = (ctx.ppp * 2.0).round();
        let art = self.art.as_ref().expect("art");
        art.font.draw(frame, &format!("BODIES {}  TAP TO DROP", self.things.len()), ctx.safe.left + 20.0, 20.0, dot, Rgba::WHITE);
    }

    fn inspect(&self) -> Option<String> {
        let resting = self.things.iter().filter(|t| self.world.velocity(t.0).is_some_and(|v| v.len() < 5.0)).count();
        Some(format!("{{\"bodies\":{},\"resting\":{}}}", self.things.len(), resting))
    }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "PalmkilnPhysics", env_prefix: "PK" });
    palmkiln::run("Palmkiln physics", Demo { art: None, world: World::new(50.0), things: Vec::new(), step: FixedStep::new(60.0), cam: Camera2D::new(V2::new(640.0, 340.0), 1.0), n: 0 });
}

palmkiln::android_main!(main);
