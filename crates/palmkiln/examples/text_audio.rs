//! TrueType text, clipped scrolling, file-based audio and the twist gesture.
//!
//! cargo run --release -p palmkiln --features text,flac --example text_audio
//! EXAMPLE=text_audio FEATURES="text flac" scripts/ios_sim.sh
//!
//! Fonts come from `PK_FONT_TITLE` and `PK_FONT_BODY` (TTF/OTF paths), else from macOS's
//! own fonts (read at run time; Palmkiln ships none). Music comes from `PK_MUSIC_A` and
//! `PK_MUSIC_B` (WAV or FLAC paths), else two loops synthesized here and decoded from WAV
//! bytes in memory, so the file path is exercised either way. The tracks crossfade every
//! 10 s; tap to play a stereo sound; drag or scroll the panel; twist with two fingers
//! (trackpad rotation or Alt+scroll on the Mac); type on a Mac keyboard.
//! `PK_TEXT_STRESS=1` adds 2,000 small glyphs a frame and shows the text time.

use palmkiln::audio::{Audio, Clip, ClipId, MusicSource};
use palmkiln::text::{Align, FontId, Style, Text};
use palmkiln::{camera, Cam, Config, Ctx, Filter, Frame, Game, Gesture, Rgba, TexId, Uv};

const BODY: &str = "Palmkiln draws text from TrueType and OpenType fonts. Glyphs are rasterized at the \
size they appear in drawable pixels, so a 3x phone gets its own sharp bitmaps, and they are packed \
into atlas pages that grow as they fill.\n\nKerning comes from the font's GPOS table: AV, To, Wa, \
LT and Ye sit closer together than their boxes would.\n\nThis panel is clipped with Frame::set_clip, \
so the lines slide under its edges as it scrolls. Drag it, or scroll on a Mac.\n\nMusic is decoded \
from WAV or FLAC into memory, resampled to the output rate and looped; switching tracks crossfades \
with equal power, so the level doesn't dip halfway.";

struct Demo {
    white: Option<TexId>,
    text: Text,
    title: FontId,
    body: FontId,
    audio: Option<Audio>,
    music: [Option<ClipId>; 2],
    blip: Option<ClipId>,
    playing: usize,
    t: f32,
    switch_at: f32,
    scroll: f32,
    twist: f32,
    typed: String,
    stress: bool,
    text_ms: f32,
}

fn font_bytes(flag: &str, fallbacks: &[&str]) -> Vec<u8> {
    let paths: Vec<String> = palmkiln::platform::engine_env(flag).into_iter().chain(fallbacks.iter().map(|s| s.to_string())).collect();
    for p in &paths {
        if let Ok(b) = std::fs::read(p) {
            println!("[text_audio] font {p}");
            return b;
        }
    }
    panic!("no font found; set PK_{flag} to a .ttf or .otf (tried {paths:?})");
}

/// A 16-bit stereo WAV file in memory.
fn wav_bytes(rate: u32, frames: &[(f32, f32)]) -> Vec<u8> {
    let data: Vec<u8> = frames.iter().flat_map(|&(l, r)| [l, r]).flat_map(|v| ((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
    let mut v = b"RIFF".to_vec();
    v.extend((36 + data.len() as u32).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(rate.to_le_bytes());
    v.extend((rate * 4).to_le_bytes());
    v.extend(4u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend((data.len() as u32).to_le_bytes());
    v.extend(data);
    v
}

/// A 4 s loop at 44.1 kHz: a chord pad (left/right detuned) with a pulse, in `semis` from A3.
fn loop_wav(semis: [f32; 3], pulse: f32) -> Vec<u8> {
    let rate = 44_100;
    let n = rate as usize * 4;
    let frames: Vec<(f32, f32)> = (0..n)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let (mut l, mut r) = (0.0, 0.0);
            for (k, s) in semis.iter().enumerate() {
                // Whole cycles per loop, so the loop point is seamless.
                let f = (220.0 * 2f32.powf(s / 12.0) * 4.0).round() / 4.0;
                l += (std::f32::consts::TAU * f * t).sin() * 0.12;
                r += (std::f32::consts::TAU * (f + 0.25 * (k as f32 + 1.0)) * t).sin() * 0.12;
            }
            let beat = (t * pulse).fract();
            let p = (-beat * 12.0).exp() * (std::f32::consts::TAU * 110.0 * t).sin() * 0.25;
            (l + p, r + p)
        })
        .collect();
    wav_bytes(rate, &frames)
}

fn blip_wav() -> Vec<u8> {
    let rate = 48_000;
    let frames: Vec<(f32, f32)> = (0..rate as usize / 4)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let e = (-t * 18.0).exp() * 0.5;
            ((std::f32::consts::TAU * 880.0 * t).sin() * e, (std::f32::consts::TAU * 1320.0 * t).sin() * e)
        })
        .collect();
    wav_bytes(rate, &frames)
}

impl Demo {
    fn new() -> Demo {
        let mut text = Text::new();
        let title = text
            .add_font(&font_bytes("FONT_TITLE", &["/System/Library/Fonts/Supplemental/Copperplate.ttc", "/System/Library/Fonts/Supplemental/Georgia Bold.ttf"]))
            .expect("title font");
        let body = text
            .add_font(&font_bytes("FONT_BODY", &["/System/Library/Fonts/Supplemental/Arial.ttf", "/System/Library/Fonts/Supplemental/Verdana.ttf"]))
            .expect("body font");
        // Characters the body font lacks come from these (macOS's own; skipped if absent).
        let more: Vec<_> = ["/System/Library/Fonts/Hiragino Sans GB.ttc", "/System/Library/Fonts/SFArabic.ttf", "/System/Library/Fonts/SFHebrew.ttf"]
            .iter()
            .filter_map(|p| std::fs::read(p).ok().and_then(|b| text.add_font(&b).ok()))
            .collect();
        text.set_fallbacks(body, &more);
        Demo {
            white: None,
            text,
            title,
            body,
            audio: None,
            music: [None, None],
            blip: None,
            playing: 0,
            t: 0.0,
            switch_at: 10.0,
            scroll: 0.0,
            twist: 0.0,
            typed: String::new(),
            stress: palmkiln::platform::engine_env("TEXT_STRESS").is_some(),
            text_ms: 0.0,
        }
    }
}

fn load_clip(flag: &str, fallback: impl FnOnce() -> Vec<u8>, rate: u32) -> Clip {
    let bytes = palmkiln::platform::engine_env(flag).and_then(|p| std::fs::read(&p).map_err(|e| eprintln!("[text_audio] {p}: {e}")).ok()).unwrap_or_else(fallback);
    let t = std::time::Instant::now();
    let c = Clip::decode(&bytes).expect("decode");
    let r = c.resampled(rate);
    println!(
        "[text_audio] {flag}: {:.1} s, {} ch, {} Hz -> {} Hz, {:.1} MB in memory, decoded and resampled in {:.0} ms",
        c.duration(),
        c.channels,
        c.rate,
        r.rate,
        r.bytes() as f64 / 1e6,
        t.elapsed().as_secs_f64() * 1000.0
    );
    r
}

impl Game for Demo {
    fn init(&mut self, ctx: &mut Ctx) {
        self.white = Some(ctx.gfx.create_texture(4, 4, &[255; 64], Filter::Linear));
        let audio = Audio::new(std::sync::Arc::new(Vec::new()));
        let rate = audio.sample_rate();
        // A real game decodes on a worker thread; this example is small enough not to.
        let a = load_clip("MUSIC_A", || loop_wav([0.0, 3.0, 7.0], 2.0), rate);
        let b = load_clip("MUSIC_B", || loop_wav([-4.0, 0.0, 3.0], 3.0), rate);
        self.music = [audio.add_clip(a, 1, 1.0), audio.add_clip(b, 1, 1.0)];
        self.blip = audio.add_clip(Clip::decode(&blip_wav()).expect("blip"), 4, 1.0);
        audio.set_volumes(0.9, 1.0, 0.7);
        if let Some(id) = self.music[0] {
            audio.play_music(MusicSource::Clip { id, looped: true }, 1.0, 1.0);
        }
        self.audio = Some(audio);
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        self.t += ctx.dt;
        let (w, h, u) = (ctx.screen.x, ctx.screen.y, ctx.ppp);
        let safe = ctx.safe;
        // Panel: right half below the title.
        let panel = [w * 0.5, safe.top + 70.0 * u, w * 0.5 - safe.right - 16.0 * u, h - safe.top - safe.bottom - 86.0 * u];
        for g in ctx.gestures {
            match *g {
                Gesture::Tap { pos } => {
                    if let (Some(a), Some(id)) = (&self.audio, self.blip) {
                        a.play_clip(id, 0.8, (pos.x / w) * 2.0 - 1.0, 1.0);
                    }
                }
                Gesture::Drag { pos, delta, .. } if pos.x > panel[0] => self.scroll -= delta.y,
                _ => {}
            }
        }
        self.scroll -= ctx.mouse.wheel.y;
        self.twist += ctx.twist;
        self.typed.push_str(&ctx.keyboard.text);
        if ctx.keyboard.pressed(palmkiln::KeyCode::Backspace) {
            self.typed.pop();
        }
        if self.typed.len() > 40 {
            self.typed.drain(..self.typed.len() - 40);
        }
        if self.t >= self.switch_at {
            self.switch_at += 10.0;
            self.playing ^= 1;
            if let (Some(a), Some(id)) = (&self.audio, self.music[self.playing]) {
                a.play_music(MusicSource::Clip { id, looped: true }, 2.0, 1.0);
            }
        }

        frame.clear = [0.06, 0.06, 0.08, 1.0];
        frame.ui = camera::ui_uniform(ctx.screen);
        let white = self.white.unwrap();
        let px = Uv([16384, 16384, 49151, 49151]);
        frame.layer(white, Cam::Ui);
        frame.rect(panel[0], panel[1], panel[2], panel[3], px, Rgba::new(40, 44, 58, 255));
        // A square turned by the twist gesture.
        let (sx, sy) = (w - safe.right - 40.0 * u, safe.top + 36.0 * u);
        frame.quad_rot(sx, sy, 36.0 * u, 36.0 * u, -self.twist, px, Rgba::rgb(230, 180, 80));

        let t0 = std::time::Instant::now();
        let gfx = &mut *ctx.gfx;
        let gold = Rgba::rgb(240, 200, 120);
        let left = safe.left + 20.0 * u;
        let title = Style::new(self.title, 34.0 * u).color(gold).tracking(0.04).shadow(0.0, 3.0 * u, Rgba::new(0, 0, 0, 180)).outline(1.5 * u, Rgba::rgb(60, 30, 10));
        self.text.draw(gfx, frame, "Hivebreakers · Palmkiln", left, safe.top + 14.0 * u, &title);

        // Left column: alignment, sizes, live state.
        let col = w * 0.5 - left - 24.0 * u;
        let body = Style::new(self.body, 15.0 * u).color(Rgba::rgb(225, 225, 230));
        let mut y = safe.top + 74.0 * u;
        for (a, name) in [(Align::Left, "Left aligned"), (Align::Center, "Centred"), (Align::Right, "Right aligned")] {
            let b = self.text.draw(gfx, frame, name, left, y, &body.align(a).wrap(col));
            y += b.h;
        }
        y += 6.0 * u;
        for (i, size) in [11.0, 14.0, 18.0, 24.0].into_iter().enumerate() {
            let s = Style::new(if i % 2 == 0 { self.body } else { self.title }, size * u).color(Rgba::rgb(200, 210, 255));
            y += self.text.draw(gfx, frame, &format!("{size} pt  AVATAR Toward Wally"), left, y, &s).h;
        }
        // Fallback fonts (and, with feature `shaping`, joined Arabic in right-to-left order).
        let world = Style::new(self.body, 16.0 * u).color(Rgba::rgb(255, 214, 150));
        y += self.text.draw(gfx, frame, "日本語 · مرحبا بالعالم · שלום", left, y, &world).h;
        y += 6.0 * u;
        let (glyphs, pages) = self.text.cache_stats();
        let status = format!(
            "Music: track {} ({}s to the next crossfade)\nTwist: {:.0} degrees\nTyped: {}\nGlyph cache: {glyphs} bitmaps on {pages} page(s), text {:.2} ms",
            if self.playing == 0 { "A" } else { "B" },
            (self.switch_at - self.t).ceil(),
            self.twist.to_degrees(),
            if self.typed.is_empty() { "(type on a Mac keyboard)" } else { &self.typed },
            self.text_ms,
        );
        self.text.draw(gfx, frame, &status, left, y, &body.color(Rgba::rgb(160, 230, 170)).wrap(col).line_height(1.15));

        // Right: wrapped body text, clipped to the panel, scrolling.
        let pad = 14.0 * u;
        let inner = Style::new(self.body, 16.0 * u).color(Rgba::rgb(235, 232, 220)).wrap(panel[2] - 2.0 * pad).line_height(1.25);
        let full = self.text.measure(BODY, &inner);
        let range = (full.h - panel[3] + 2.0 * pad).max(0.0);
        let auto = (self.t * 20.0 * u) % (range + 60.0 * u);
        let off = (self.scroll + auto).rem_euclid(range.max(1.0));
        frame.set_clip(Some(panel));
        self.text.draw(gfx, frame, BODY, panel[0] + pad, panel[1] + pad - off, &inner);
        frame.set_clip(None);

        if self.stress {
            // 2,480 glyphs (20 lines of 124), clipped to the bottom of the left column.
            let s = Style::new(self.body, 9.0 * u).color(Rgba::new(255, 255, 255, 110));
            let line = "0123456789 abcdefghijklmnopqrstuvwxyz ABCDEFGHIJKLMNOPQRSTUVWXYZ ".repeat(2);
            let top = h - safe.bottom - 20.0 * 10.0 * u - 8.0 * u;
            frame.set_clip(Some([left, top, col, h - top]));
            for i in 0..20 {
                self.text.draw(gfx, frame, &line, left, top + i as f32 * 10.0 * u, &s);
            }
            frame.set_clip(None);
        }
        self.text_ms = self.text_ms * 0.9 + t0.elapsed().as_secs_f32() * 1000.0 * 0.1;
    }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "PalmkilnTextAudio", env_prefix: "PK" });
    palmkiln::run("Palmkiln text and audio", Demo::new());
}

palmkiln::android_main!(main);
