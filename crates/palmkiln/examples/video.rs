//! Plays a movie into a texture, fitted to the screen, looping, with its sound through the
//! mixer. `PK_VIDEO=path.mp4` picks the file (default: the 1-second test clip).
//!
//! `cargo run --release -p palmkiln --features video --example video`
//! `EXAMPLE=video FEATURES=video PK_VIDEO=/tmp/clip.mp4 scripts/ios_sim.sh "iPhone 17"`

use palmkiln::audio::{Audio, MusicSource};
use palmkiln::camera::ui_uniform;
use palmkiln::video::Video;
use palmkiln::{platform, Cam, Config, Ctx, Frame, Game, Rgba, Uv};
use std::sync::Arc;

struct Player {
    video: Option<Video>,
    audio: Option<Audio>,
    error: Option<String>,
}

impl Game for Player {
    fn init(&mut self, _ctx: &mut Ctx) {
        let path = platform::engine_env("VIDEO").unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/clip.mp4").to_string());
        match Video::open(std::path::Path::new(&path)) {
            Ok(mut v) => {
                v.looping = true;
                let audio = Audio::with_music(Arc::new(Vec::new()), MusicSource::Silence);
                if let Ok(clip) = v.audio() {
                    if let Some(id) = audio.add_clip(clip, 1, 1.0) {
                        audio.play_music(MusicSource::Clip { id, looped: true }, 0.0, 1.0);
                    }
                }
                self.audio = Some(audio);
                self.video = Some(v);
            }
            Err(e) => {
                eprintln!("{e}");
                self.error = Some(e);
            }
        }
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        frame.clear = [0.0, 0.0, 0.0, 1.0];
        frame.ui = ui_uniform(ctx.screen);
        let Some(v) = self.video.as_mut() else { return };
        v.update(ctx.gfx, ctx.dt);
        if let Some(tex) = v.texture() {
            // Fit inside the safe area, keeping the aspect ratio.
            let (w, h) = v.size();
            let area = (ctx.screen.x - ctx.safe.left - ctx.safe.right, ctx.screen.y - ctx.safe.top - ctx.safe.bottom);
            let k = (area.0 / w as f32).min(area.1 / h as f32);
            let (dw, dh) = (w as f32 * k, h as f32 * k);
            frame.layer(tex, Cam::Ui);
            frame.rect(ctx.safe.left + (area.0 - dw) * 0.5, ctx.safe.top + (area.1 - dh) * 0.5, dw, dh, Uv::FULL, Rgba::WHITE);
        }
    }

    fn inspect(&self) -> Option<String> {
        let v = self.video.as_ref();
        Some(format!(
            "{{\"time\":{:.3},\"duration\":{:.3},\"size\":[{},{}],\"error\":{}}}",
            v.map_or(0.0, |v| v.time()),
            v.map_or(0.0, |v| v.duration()),
            v.map_or(0, |v| v.size().0),
            v.map_or(0, |v| v.size().1),
            self.error.as_ref().map_or("null".to_string(), |e| format!("\"{}\"", e.replace('"', "'")))
        ))
    }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "PalmkilnVideo", env_prefix: "PK" });
    palmkiln::run("Palmkiln video", Player { video: None, audio: None, error: None });
}
