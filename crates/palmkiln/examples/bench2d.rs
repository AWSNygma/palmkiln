//! 2D benchmark: the same scene as Bevy's `bevymark` stress test, so the two engines can
//! be compared on one machine. Waves of 38 px blended sprites from one texture fall,
//! bounce off the window edges, one tint per wave, stepped at a fixed 1/60 s.
//!
//! `PK_BENCH=10 PK_WINDOW=1920x1080 PK_MUTE=1 WAVES=160 PER_WAVE=1000 cargo run --release -p palmkiln --example bench2d`
//! matches `bevymark --benchmark --waves 160 --per-wave 1000` (1920x1080, scale 1).

use palmkiln::image::{Col, Image};
use palmkiln::{camera, Cam, Config, Ctx, Filter, Frame, Game, Rgba, TexId, Uv};

const GRAVITY: f32 = 9.8 * 100.0;
const MAX_VELOCITY: f32 = 750.0;
const HALF: f32 = 256.0 * 0.15 * 0.5;
const DT: f32 = 1.0 / 60.0;
/// Seconds between waves (Bevy's fixed step for its spawner).
const WAVE_STEP: f32 = 0.2;

struct Bird {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    color: Rgba,
}

struct Bench2d {
    tex: Option<TexId>,
    birds: Vec<Bird>,
    waves: usize,
    per_wave: usize,
    rng: u64,
}

impl Bench2d {
    fn rand(&mut self) -> f32 {
        // xorshift64*, deterministic across runs.
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        ((self.rng.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 40) as f32) / (1u64 << 24) as f32
    }

    fn spawn(&mut self, w: f32, h: f32) {
        for wave in (0..self.waves).rev() {
            let color = Rgba::rgb((self.rand() * 255.0) as u8, (self.rand() * 255.0) as u8, (self.rand() * 255.0) as u8);
            for _ in 0..self.per_wave {
                let mut b = Bird { x: HALF, y: HALF, vx: MAX_VELOCITY * (self.rand() - 0.5), vy: 0.0, color };
                // As if the wave had been spawned `wave` steps ago.
                for _ in 0..wave * (WAVE_STEP / DT).round() as usize {
                    step(&mut b, w, h);
                }
                self.birds.push(b);
            }
        }
    }
}

#[inline]
fn step(b: &mut Bird, w: f32, h: f32) {
    b.x += b.vx * DT;
    b.y += b.vy * DT;
    b.vy += GRAVITY * DT;
    if (b.vx > 0.0 && b.x + HALF > w) || (b.vx <= 0.0 && b.x - HALF < 0.0) {
        b.vx = -b.vx;
    }
    // y grows downward here (Bevy's grows upward).
    if b.vy > 0.0 && b.y + HALF > h {
        b.vy = -b.vy;
    }
    if b.y - HALF < 0.0 && b.vy < 0.0 {
        b.vy = 0.0;
    }
}

impl Game for Bench2d {
    fn init(&mut self, ctx: &mut Ctx) {
        let mut img = Image::new(256, 256);
        img.circle(128.0, 140.0, 100.0, Col::hex(0xf2f2f2));
        img.circle(100.0, 110.0, 18.0, Col::hex(0x202020));
        img.poly(&[(200.0, 120.0), (250.0, 140.0), (200.0, 160.0)], Col::hex(0xffb020));
        self.tex = Some(ctx.gfx.create_texture(256, 256, &img.data, Filter::Linear));
        self.spawn(ctx.screen.x, ctx.screen.y);
        println!("[bench2d] birds={} window={}x{}", self.birds.len(), ctx.screen.x, ctx.screen.y);
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        let (w, h) = (ctx.screen.x, ctx.screen.y);
        frame.clear = [0.17, 0.17, 0.17, 1.0];
        frame.ui = camera::ui_uniform(ctx.screen);
        frame.layer(self.tex.expect("init"), Cam::Ui);
        let s = HALF * 2.0;
        for b in &mut self.birds {
            step(b, w, h);
            frame.quad(b.x, b.y, s, s, Uv::FULL, b.color);
        }
    }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "PalmkilnBench", env_prefix: "PK" });
    let num = |k: &str, d: usize| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let game = Bench2d { tex: None, birds: Vec::new(), waves: num("WAVES", 50), per_wave: num("PER_WAVE", 1000), rng: 0x9e37_79b9_7f4a_7c15 };
    palmkiln::run("Palmkiln bench2d", game);
}

palmkiln::android_main!(main);
