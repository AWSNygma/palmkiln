//! The README's "A game in 30 lines". Keep the two the same.
//! `cargo run --release -p palmkiln --example minimal`


use palmkiln::{camera, Cam, Config, Ctx, Filter, Frame, Game, Gesture, Rgba, TexId, Uv};

struct MyGame { tex: Option<TexId>, white: Uv, taps: u32 }

impl Game for MyGame {
    fn init(&mut self, ctx: &mut Ctx) {
        let rgba = vec![255u8; 4 * 4 * 4];                 // a 4x4 white texture
        self.tex = Some(ctx.gfx.create_texture(4, 4, &rgba, Filter::Linear));
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        for g in ctx.gestures {
            if let Gesture::Tap { .. } = g { self.taps += 1; }
        }
        frame.ui = camera::ui_uniform(ctx.screen);         // pixel space, y down
        frame.layer(self.tex.unwrap(), Cam::Ui);
        let s = 40.0 * ctx.ppp * (1 + self.taps % 5) as f32;
        frame.quad(ctx.screen.x / 2.0, ctx.screen.y / 2.0, s, s, self.white, Rgba::rgb(255, 180, 60));
    }

    fn suspend(&mut self) { /* save here: iOS may end the app after this */ }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "MyGame", env_prefix: "PK" });
    palmkiln::run("My Game", MyGame { tex: None, white: Uv([0, 0, 65535, 65535]), taps: 0 });
}
