//! Hello: the smallest complete Palmkiln game.
//!
//! Tap to drop a ball, drag to pan, pinch (or scroll on the Mac) to zoom, double tap
//! to clear. It shows the pieces every game uses: config, a procedural atlas, the
//! world and UI cameras, gestures, text, sound and haptics.
//!
//! - Mac: `cargo run -p hello`
//! - iOS Simulator: `scripts/ios_sim.sh "iPhone 17"`
//! - Headless check: `PK_CAPTURE=/tmp/hello.png PK_CAPTURE_FRAME=30 PK_MUTE=1 cargo run -p hello`

use palmkiln::audio::{Audio, Sound};
use palmkiln::font::Font;
use palmkiln::image::{Col, Image, ShelfPacker};
use palmkiln::platform::{self, Haptic};
use palmkiln::{camera, synth, Cam, Camera2D, Config, Ctx, Filter, Frame, Game, Gesture, Rgba, TexId, Uv, V2};
use std::sync::Arc;

/// World size in tiles.
const W: f32 = 40.0;
const H: f32 = 24.0;
const GRAVITY: f32 = 30.0;

struct Ball {
    pos: V2,
    vel: V2,
    r: f32,
    color: Rgba,
}

struct Art {
    tex: TexId,
    white: Uv,
    disc: Uv,
    font: Font,
}

pub struct Hello {
    art: Option<Art>,
    audio: Option<Audio>,
    cam: Camera2D,
    balls: Vec<Ball>,
    seed: u32,
}

impl Hello {
    pub fn new() -> Hello {
        Hello { art: None, audio: None, cam: Camera2D::new(V2::new(W * 0.5, H * 0.5), 30.0), balls: Vec::new(), seed: 1 }
    }

    fn rand(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed % 10_000) as f32 / 10_000.0
    }

    fn drop_ball(&mut self, at: V2) {
        let hue = self.rand();
        let color = hsv(hue, 0.6, 1.0);
        let r = 0.5 + self.rand() * 0.6;
        let vx = (self.rand() - 0.5) * 8.0;
        self.balls.push(Ball { pos: at, vel: V2::new(vx, 0.0), r, color });
        if let Some(a) = &self.audio {
            a.play(0, 0.6, 0.0, 0.8 + hue * 0.6);
        }
        platform::haptic(Haptic::Light);
    }

    fn step(&mut self, dt: f32) {
        for b in &mut self.balls {
            b.vel.y += GRAVITY * dt;
            b.pos += b.vel * dt;
            if b.pos.y > H - b.r {
                b.pos.y = H - b.r;
                b.vel.y = -b.vel.y * 0.7;
            }
            if b.pos.x < b.r || b.pos.x > W - b.r {
                b.pos.x = b.pos.x.clamp(b.r, W - b.r);
                b.vel.x = -b.vel.x * 0.8;
            }
        }
    }
}

impl Default for Hello {
    fn default() -> Hello {
        Hello::new()
    }
}

impl Game for Hello {
    fn init(&mut self, ctx: &mut Ctx) {
        // Paint the atlas on the CPU, upload it once.
        let mut img = Image::new(256, 256);
        let mut packer = ShelfPacker::new(256, 256);
        let white = Col(1.0, 1.0, 1.0, 1.0);
        let (wx, wy) = packer.alloc(4, 4).expect("atlas");
        img.rect(wx as f32, wy as f32, 4.0, 4.0, white);
        let (dx, dy) = packer.alloc(64, 64).expect("atlas");
        img.circle(dx as f32 + 32.0, dy as f32 + 32.0, 31.0, white);
        let font = Font::bake(&mut img, &mut packer);
        let tex = ctx.gfx.create_texture(256, 256, &img.data, Filter::Linear);
        self.art = Some(Art {
            tex,
            white: Uv::from_px(wx + 1, wy + 1, 2, 2, 256, 256),
            disc: Uv::from_px(dx, dy, 64, 64, 256, 256),
            font,
        });

        // One synthesized sound: a plucked string.
        let pluck = synth::finish(synth::pluck(330.0, 0.6, 0.996, 7), 0.8);
        self.audio = Some(Audio::new(Arc::new(vec![Sound { data: pluck, max_instances: 6, base_gain: 0.7 }])));

        // Fit the world to the screen.
        self.cam.zoom = (ctx.screen.x / (W + 2.0)).min(ctx.screen.y / (H + 2.0));

        // A few balls to start with, so the first frame shows something.
        for i in 0..12 {
            let x = 4.0 + i as f32 * 2.8;
            let y = 3.0 + (i % 4) as f32 * 4.0;
            let hue = self.rand();
            let r = 0.5 + self.rand() * 0.6;
            self.balls.push(Ball { pos: V2::new(x, y), vel: V2::new(0.0, 0.0), r, color: hsv(hue, 0.6, 1.0) });
        }
        platform::set_preferred_fps(60);
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        for g in ctx.gestures {
            match *g {
                Gesture::Tap { pos } => {
                    let at = self.cam.screen_to_world(pos, ctx.screen);
                    self.drop_ball(at);
                }
                Gesture::DoubleTap { .. } => self.balls.clear(),
                Gesture::Drag { delta, .. } => self.cam.pan_pixels(delta),
                Gesture::Pinch { center, scale, pan } => {
                    self.cam.pan_pixels(pan);
                    self.cam.zoom_at(center, scale, ctx.screen);
                }
                _ => {}
            }
        }
        self.step(ctx.dt);

        let Some(art) = &self.art else { return };
        frame.clear = [0.07, 0.08, 0.11, 1.0];
        frame.world = self.cam.uniform(ctx.screen);
        frame.ui = camera::ui_uniform(ctx.screen);

        // World: the box, then the balls.
        frame.layer(art.tex, Cam::World);
        frame.rect(0.0, 0.0, W, H, art.white, Rgba::rgb(28, 32, 44));
        // Name the box so input scripts can `tap box` and `PK_DUMP` lists it.
        let a = self.cam.world_to_screen(V2::new(0.0, 0.0), ctx.screen);
        let b = self.cam.world_to_screen(V2::new(W, H), ctx.screen);
        frame.target("box", a.x, a.y, b.x - a.x, b.y - a.y).label = Some("Drop a ball".into());
        for b in &self.balls {
            frame.quad(b.pos.x, b.pos.y, b.r * 2.0, b.r * 2.0, art.disc, b.color);
        }

        // UI: a label inside the safe area, in physical pixels.
        frame.layer(art.tex, Cam::Ui);
        let dot = (3.0 * ctx.ppp).round();
        let x = ctx.safe.left + 12.0 * ctx.ppp;
        let y = ctx.safe.top + 12.0 * ctx.ppp;
        art.font.draw_shadowed(frame, "PALMKILN", x, y, dot, Rgba::rgb(255, 214, 120));
        let line = format!("TAP TO DROP  BALLS: {}", self.balls.len());
        art.font.draw_shadowed(frame, &line, x, y + Font::height(dot) * 1.6, (dot * 0.6).round(), Rgba::rgb(220, 224, 232));
    }

    /// What `PK_DUMP` and live control's `dump` report about the game.
    fn inspect(&self) -> Option<String> {
        Some(format!("{{\"balls\":{},\"zoom\":{:.2}}}", self.balls.len(), self.cam.zoom))
    }

    fn suspend(&mut self) {
        if let Some(a) = &self.audio {
            a.set_active(false);
        }
    }

    fn resume(&mut self) {
        if let Some(a) = &self.audio {
            a.set_active(true);
        }
    }
}

fn hsv(h: f32, s: f32, v: f32) -> Rgba {
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    let (r, g, b) = match i as i32 % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    Rgba::rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

/// Set before anything else; the replay tests need it too.
pub const CONFIG: Config = Config { data_dir_name: "Hello", env_prefix: "PK" };

/// Shared by the desktop binary and the iOS entry point.
pub fn run() {
    palmkiln::configure(CONFIG);
    palmkiln::run("Hello", Hello::new());
}

/// Entry point for the Xcode project (`ios/main.m`).
#[no_mangle]
pub extern "C" fn hello_main() {
    run();
}
