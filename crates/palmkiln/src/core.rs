//! Platform-neutral frame loop shared by the iOS (UIKit) and macOS (winit) hosts.

use crate::gfx::Renderer;
use crate::input::{Gesture, GestureRecognizer, Keyboard, Mouse, V2};
use crate::sprite::Frame;
use std::time::Instant;

/// Safe-area insets in physical pixels.
#[derive(Clone, Copy, Debug, Default)]
pub struct Insets {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// Keyboard keys used by the desktop dev build (no keyboard on iPhone). A fixed set kept
/// for games that match on it; [`Ctx::keyboard`] has every key, modifiers and typed text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Space,
    Escape,
    Enter,
    Digit1,
    Digit2,
    Digit3,
    A,
    B,
    H,
    P,
    R,
    F3,
}

/// The older fixed `Key` for a key code, as the Mac host maps them.
pub(crate) fn legacy_key(code: crate::input::KeyCode) -> Option<Key> {
    use crate::input::KeyCode as K;
    Some(match code {
        K::Space => Key::Space,
        K::Escape => Key::Escape,
        K::Enter => Key::Enter,
        K::Digit1 => Key::Digit1,
        K::Digit2 => Key::Digit2,
        K::Digit3 => Key::Digit3,
        K::A => Key::A,
        K::B => Key::B,
        K::H => Key::H,
        K::P => Key::P,
        K::R => Key::R,
        K::F3 => Key::F3,
        _ => return None,
    })
}

pub struct Ctx<'a> {
    pub gfx: &'a mut Renderer,
    /// Drawable size in physical pixels.
    pub screen: V2,
    /// Physical pixels per point (2.0 or 3.0 on iPhone).
    pub ppp: f32,
    pub safe: Insets,
    /// Seconds since last frame (clamped).
    pub dt: f32,
    pub gestures: &'a [Gesture],
    pub keys: &'a [Key],
    /// Desktop only: cursor position when no button is held.
    pub hover: Option<V2>,
    /// Two-finger rotation since the last frame, radians, counter-clockwise positive (Mac:
    /// trackpad rotation or Alt+scroll). Pivot on the `Gesture::Pinch` centre.
    pub twist: f32,
    /// Every key, held keys, modifiers and typed text: the Mac keyboard, and on iOS hardware
    /// keyboards and the on-screen keyboard (`platform::set_text_input`).
    pub keyboard: &'a Keyboard,
    /// Mac host: cursor, wheel, buttons and right-drag. Default on iOS.
    pub mouse: Mouse,
    /// Every finger on the screen now, by touch id, in the order they went down, in
    /// physical pixels (the Mac's left button is one finger). For controls the gestures
    /// can't express, such as twin thumb sticks. A tap that starts and ends between two
    /// frames shows only as gestures.
    pub touches: &'a [(u64, V2)],
}

pub trait Game: 'static {
    fn init(&mut self, ctx: &mut Ctx);
    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame);
    /// App is going to background (iOS may kill us after this). Save here. Called once per
    /// trip to the background: iOS reports both "resigning active" and "entered the
    /// background", and the engine passes on only the first.
    fn suspend(&mut self) {}
    /// App became active again, or sound came back after an interruption (a call, Siri,
    /// an alarm) while it stayed active: restart audio here.
    fn resume(&mut self) {}
    /// The game's own state as JSON (an object), for `PK_DUMP` and live control's `dump`:
    /// what an agent needs to check a run, such as the screen, score or selection. `None`
    /// (the default) leaves it out.
    fn inspect(&self) -> Option<String> {
        None
    }
    /// iOS is short of memory and may end the app: drop what can be rebuilt (decoded music
    /// not playing, caches, textures for other screens). Called before the next frame; the
    /// engine has already freed its own idle buffers. Input scripts send one with `memory`.
    fn memory_warning(&mut self) {}
}

/// `PK_CAPTURE` with `PK_CAPTURE_FRAME=30` (or `30,60,120`, or `PK_CAPTURE_EVERY=10` up to
/// the last): which frames to write, and where.
struct CapturePlan {
    frames: Vec<u64>,
    path: String,
    dump: Option<String>,
}

impl CapturePlan {
    fn from_env(path: String) -> Option<CapturePlan> {
        let list = crate::platform::engine_env("CAPTURE_FRAME")?;
        let mut frames: Vec<u64> = list
            .split(',')
            .map(|v| {
                let f = v.trim().parse::<u64>().unwrap_or_else(|_| panic!("invalid PK_CAPTURE_FRAME: '{list}'"));
                assert!(f > 0, "PK_CAPTURE_FRAME starts at 1");
                f
            })
            .collect();
        if let Some(every) = crate::platform::engine_env("CAPTURE_EVERY").and_then(|v| v.parse::<u64>().ok()).filter(|&n| n > 0) {
            let last = *frames.iter().max().expect("a frame");
            frames.extend((1..=last / every).map(|k| k * every));
        }
        frames.sort_unstable();
        frames.dedup();
        Some(CapturePlan { frames, path, dump: crate::platform::engine_env("DUMP") })
    }

    fn last(&self) -> u64 {
        *self.frames.last().expect("a frame")
    }

    /// With several frames, `shot.png` becomes `shot-30.png`, `shot-60.png`, ...
    fn path_for(&self, base: &str, frame: u64) -> String {
        if self.frames.len() < 2 {
            return base.to_string();
        }
        let p = std::path::Path::new(base);
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let name = match p.extension() {
            Some(e) => format!("{stem}-{frame}.{}", e.to_string_lossy()),
            None => format!("{stem}-{frame}"),
        };
        p.with_file_name(name).to_string_lossy().to_string()
    }
}

/// `PK_PERF=1`: an on-screen panel and a `[perf]` line on stdout every 2 s.
struct Perf {
    last: Option<Instant>,
    printed: Option<Instant>,
    /// The latest `[perf]` line (printed every 2 s and with each capture).
    line: String,
    fps: f32,
    frame_ms: f32,
    game_ms: f32,
}

pub struct Core {
    pub game: Box<dyn Game>,
    pub gfx: Option<Renderer>,
    pub gestures: GestureRecognizer,
    pub keys: Vec<Key>,
    pub keyboard: Keyboard,
    pub mouse: Mouse,
    pub hover: Option<V2>,
    pub ppp: f32,
    pub safe: Insets,
    frame: Frame,
    last: Instant,
    /// Display time of the previous frame (iOS: `CADisplayLink.targetTimestamp`, seconds).
    last_display: Option<f64>,
    initialized: bool,
    scratch: Vec<Gesture>,
    /// The previous frame's targets, for input scripts that tap by name.
    last_targets: Vec<crate::sprite::Target>,
    /// Read real controllers (not in headless or isolated captures, so a controller on the
    /// desk can't change them).
    real_pads: bool,
    /// The targets differ from the frame before (VoiceOver refreshes its elements).
    pub(crate) targets_changed: bool,
    /// `Game::suspend` ran and `resume` hasn't since.
    suspended: bool,
    /// `PK_DUMP` is set (read once).
    dump_flag: bool,
    /// `PK_CAPTURE` path and `PK_CAPTURE_AT` seconds, read once (not every frame).
    capture: Option<(String, f32)>,
    /// `PK_CAPTURE_FRAME`: frames to capture on the fixed clock.
    plan: Option<CapturePlan>,
    /// `PK_INPUT` and live-control commands.
    player: Option<crate::script::Player>,
    control: Option<crate::control::Control>,
    /// `PK_RECORD`: the player's input, written as a script.
    recorder: Option<crate::script::Recorder>,
    /// A replay test is playing (`replay`): what it has met so far.
    test: Option<Replayed>,
    perf: Option<Perf>,
    /// Frames run so far; the frame being run is `index + 1`.
    index: u64,
    /// Fixed 1/60 s clock (captures by frame, input scripts, live control).
    fixed: bool,
    /// `PK_BENCH=seconds`: frame-time statistics, then exit.
    bench: Option<Bench>,
}

/// What the frames of a replay test asked for.
#[derive(Default)]
struct Replayed {
    /// `check` commands of the frame just run.
    checks: Vec<String>,
    errors: Vec<String>,
    quit: bool,
}

impl Core {
    pub fn new(game: Box<dyn Game>, ppp: f32) -> Core {
        crate::log::install();
        let capture_path = crate::platform::engine_env("CAPTURE");
        let plan = capture_path.clone().and_then(CapturePlan::from_env);
        let player = crate::platform::engine_env("INPUT").map(|src| {
            if src == "-" && crate::platform::engine_env("CONTROL").is_some() {
                panic!("PK_INPUT=- and PK_CONTROL both read stdin: give PK_INPUT a file");
            }
            let text = if src == "-" {
                let mut s = String::new();
                let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut s);
                s
            } else {
                std::fs::read_to_string(&src).unwrap_or_else(|e| panic!("PK_INPUT={src}: {e}"))
            };
            let cmds = crate::script::parse(&text).unwrap_or_else(|e| panic!("PK_INPUT={src}: {e}"));
            println!("[script] {} commands from {src}", cmds.len());
            crate::script::Player::new(cmds)
        });
        let control = crate::control::Control::from_env();
        let recorder = crate::platform::engine_env("RECORD").and_then(|p| match crate::script::Recorder::create(&p) {
            Ok(r) => {
                println!("[record] writing input to {p}; F12 marks a frame to check in a replay test");
                keep_saves(&p);
                Some(r)
            }
            Err(e) => {
                eprintln!("[record] {p}: {e}");
                None
            }
        });
        // A recording runs on the fixed clock too, or a replay wouldn't match it.
        let fixed = plan.is_some() || player.is_some() || control.is_some() || recorder.is_some();
        let perf = crate::platform::engine_env("PERF").map(|_| Perf { last: None, printed: None, line: String::new(), fps: 0.0, frame_ms: 0.0, game_ms: 0.0 });
        if perf.is_some() {
            crate::profile::enable();
        }
        Core {
            game,
            gfx: None,
            gestures: GestureRecognizer::new(ppp),
            keys: Vec::new(),
            keyboard: Keyboard::default(),
            mouse: Mouse::default(),
            hover: None,
            ppp,
            safe: Insets::default(),
            frame: Frame::default(),
            last: Instant::now(),
            last_display: None,
            initialized: false,
            scratch: Vec::new(),
            last_targets: Vec::new(),
            targets_changed: false,
            suspended: false,
            dump_flag: crate::platform::engine_env("DUMP").is_some(),
            real_pads: crate::platform::engine_env("HEADLESS").is_none() && crate::platform::engine_env("CAPTURE_ISOLATE").is_none() && crate::platform::repeatable().is_none(),
            capture: capture_path.map(|path| {
                let at = crate::platform::engine_env("CAPTURE_AT").and_then(|v| v.parse().ok()).unwrap_or(20.0);
                (path, at)
            }),
            plan,
            player,
            control,
            recorder,
            test: None,
            perf,
            index: 0,
            fixed,
            bench: Bench::from_env(),
        }
    }

    /// Frames a headless run takes: the last frame to capture, `PK_CAPTURE_AT` seconds'
    /// worth, or no limit under live control.
    #[cfg(target_os = "macos")]
    pub(crate) fn headless_frames(&self) -> u64 {
        if let Some(p) = &self.plan {
            return p.last();
        }
        if self.control.is_some() {
            return u64::MAX;
        }
        let at = self.capture.as_ref().map_or(20.0, |c| c.1).clamp(0.0, 3600.0);
        ((at as f64 * 60.0).ceil() as u64).max(1)
    }

    /// Reset the frame clock (after resuming from background).
    pub fn reset_clock(&mut self) {
        self.last = Instant::now();
        self.last_display = None;
    }

    pub fn tick(&mut self) {
        self.tick_at(None);
    }

    /// Run a frame that will be shown at `display` seconds (a display-link target time).
    /// `dt` is then the gap between display times, which is steady, rather than between
    /// callbacks, which jitter with main-thread scheduling.
    pub fn tick_display(&mut self, display: f64) {
        self.tick_at((display > 0.0).then_some(display));
    }

    /// Headless (Mac): step the game `frames` times on the fixed 1/60 s clock with no
    /// window. `draw_all` draws every frame offscreen, as a window would, so what the game
    /// reads back from the renderer (`scene_drawn`, GPU times) matches; otherwise only
    /// captured frames are drawn. Never returns: the capture or `quit` exits.
    #[cfg(target_os = "macos")]
    pub(crate) fn run_headless(&mut self, frames: u64, draw_all: bool) -> ! {
        self.fixed = true;
        if let Some(c) = self.control.as_mut() {
            c.headless = true;
        }
        // `PK_CAPTURE_AT` becomes a frame count on the fixed clock.
        if self.plan.is_none() && self.control.is_none() {
            if let Some((path, _)) = self.capture.clone() {
                self.plan = Some(CapturePlan { frames: vec![frames], path, dump: crate::platform::engine_env("DUMP") });
            }
        }
        loop {
            let next = self.index + 1;
            let wanted = self.plan.as_ref().is_some_and(|p| p.frames.contains(&next));
            self.step(None, draw_all || wanted || self.control.is_some());
            if self.index >= frames && self.control.is_none() {
                // An input script that never quits and no capture left: stop.
                std::process::exit(0);
            }
        }
    }

    /// A replay test (`replay`): play `PK_INPUT` to its end and `settle` frames more, writing
    /// into `out` each check's state (`<name>.json`) and picture (`.png`), a hash of every
    /// frame's state (`trace.txt`), what went wrong in the script (`errors.txt`), and `done`.
    #[cfg(all(feature = "png", target_os = "macos"))]
    pub(crate) fn replay(&mut self, out: &std::path::Path, settle: u64) {
        use std::io::Write;
        self.fixed = true;
        self.test = Some(Replayed::default());
        let mut trace = std::fs::File::create(out.join("trace.txt")).expect("trace.txt");
        let mut seen = std::collections::HashSet::new();
        let mut errors = Vec::new();
        let mut left = settle;
        loop {
            self.step(None, true);
            let last = left == 0 || self.test.as_ref().is_some_and(|t| t.quit);
            if self.player.as_ref().is_none_or(|p| p.done()) {
                left = left.saturating_sub(1);
            }
            let state = self.replay_state();
            // Flushed as it goes: how many lines there are says where a crash was.
            let _ = writeln!(trace, "{:016x}", state.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3)));
            let t = self.test.as_mut().expect("set above");
            errors.append(&mut t.errors);
            let mut checks = std::mem::take(&mut t.checks);
            if last {
                checks.push("end".into());
            }
            for name in checks {
                if name.contains(['/', '\\']) || name.starts_with('.') {
                    errors.push(format!("check '{name}': not a file name"));
                } else if !seen.insert(name.to_lowercase()) {
                    errors.push(format!("frame {}: another check is called '{name}' already", self.index));
                } else {
                    std::fs::write(out.join(format!("{name}.json")), &state).expect("write state");
                    let gfx = self.gfx.as_mut().expect("renderer");
                    std::fs::write(out.join(format!("{name}.png")), gfx.capture_image(&self.frame).to_png_rgb()).expect("write picture");
                }
            }
            if last {
                break;
            }
        }
        if !errors.is_empty() {
            std::fs::write(out.join("errors.txt"), errors.join("\n") + "\n").expect("errors.txt");
        }
        std::fs::write(out.join("done"), self.index.to_string()).expect("done");
    }

    /// What a replay compares: what the player sees and the game says, without the engine's
    /// own counts and timings, which an optimization may change.
    #[cfg(all(feature = "png", target_os = "macos"))]
    fn replay_state(&mut self) -> String {
        let mut v = crate::json::Json::parse(&self.dump_json()).expect("a dump is JSON");
        if let crate::json::Json::Obj(m) = &mut v {
            m.retain(|k, _| matches!(k.as_str(), "frame" | "screen" | "safe" | "ppp" | "targets" | "texts" | "game" | "game_invalid"));
        }
        crate::replay::pretty(&v)
    }

    fn tick_at(&mut self, display: Option<f64>) {
        self.step(display, true);
    }

    /// One frame: input scripts, `Game::frame`, then (if `render`) draw it, then captures,
    /// dumps and live-control replies.
    fn step(&mut self, display: Option<f64>, render: bool) {
        if self.gfx.is_none() {
            return;
        }
        if !self.poll_control() {
            // Paused under live control: show the last frame again (keeps the window paced).
            if let Some(g) = self.gfx.as_mut() {
                g.render(&self.frame);
            }
            return;
        }
        let now = Instant::now();
        let measured = now.duration_since(self.last).as_secs_f32();
        let dt = match (display, self.last_display) {
            (Some(t), Some(prev)) if t > prev => (t - prev) as f32,
            _ => measured,
        }
        .min(0.1);
        if display.is_some() {
            self.last_display = display;
        }
        let dt = if self.fixed { 1.0 / 60.0 } else { dt };
        self.last = now;
        let n = self.index + 1;
        crate::log::set_frame(n);
        if self.fixed {
            self.gestures.set_clock(Some(n as f64 / 60.0));
        }
        let live = self.gestures.hold(false);
        for r in &live {
            self.gestures.feed(*r);
        }
        if let (Some(rec), Some(g)) = (self.recorder.as_mut(), self.gfx.as_ref()) {
            // F12 is the recorder's: the game doesn't see it, as it won't in the replay.
            let f12 = crate::input::KeyCode::F12;
            let check = self.keyboard.pressed(f12);
            self.keyboard.presses.retain(|p| p.code != f12);
            self.keyboard.key(f12, false, false);
            if check {
                println!("[record] frame {n} will be checked");
            }
            if n == 1 {
                rec.begin(g.size(), self.ppp, self.safe);
            }
            rec.frame(n, &live, &self.keyboard, &self.mouse, check);
        }
        let mut after = Vec::new();
        if let Some(p) = self.player.as_mut() {
            after = p.apply(n, self.ppp, &self.last_targets, &mut self.gestures, &mut self.keyboard, &mut self.keys);
            if let Some(m) = p.mouse.take() {
                self.mouse = m;
                self.hover = m.pos.filter(|_| !m.left);
            }
            for e in p.errors.drain(..) {
                eprintln!("[script] frame={n} {e}");
                if let Some(t) = self.test.as_mut() {
                    t.errors.push(format!("frame {n}: {e}"));
                }
            }
        }

        // Controllers: the real ones, then a script's virtual one in the first free slot.
        let mut raw = if self.real_pads { crate::pads::poll() } else { Default::default() };
        if let Some(v) = self.player.as_ref().and_then(|p| p.pad()) {
            if let Some(slot) = raw.iter_mut().find(|r| !r.connected) {
                *slot = v;
            }
        }
        crate::pads::update(&raw);
        #[cfg(target_os = "ios")]
        crate::ios::poll_motion();

        let recording = self.recording();
        let Some(gfx) = self.gfx.as_mut() else { return };
        self.gestures.update();
        std::mem::swap(&mut self.scratch, &mut self.gestures.out);
        let keys = std::mem::take(&mut self.keys);
        let twist = self.gestures.take_twist();
        self.gestures.hold(self.recorder.is_some());
        let (w, h) = gfx.size();
        let mut ctx = Ctx {
            gfx,
            screen: V2::new(w as f32, h as f32),
            ppp: self.ppp,
            safe: self.safe,
            dt,
            gestures: &self.scratch,
            keys: &keys,
            hover: self.hover,
            twist,
            keyboard: &self.keyboard,
            mouse: self.mouse,
            touches: self.gestures.touches(),
        };
        if !self.initialized {
            if self.bench.is_some() {
                // The screen going off would pause it.
                crate::platform::set_keep_awake(true);
            }
            self.game.init(&mut ctx);
            self.initialized = true;
        }
        if crate::platform::take_memory_warning() {
            crate::log::warn("[memory] low-memory warning");
            ctx.gfx.trim_memory();
            self.game.memory_warning();
        }
        self.frame.reset();
        self.frame.record_text = recording;
        let t0 = Instant::now();
        self.game.frame(&mut ctx, &mut self.frame);
        let t1 = Instant::now();
        crate::ui::after_frame(n);
        crate::profile::end_frame();
        if let Some(p) = self.perf.as_mut() {
            p.update(now, (t1 - t0).as_secs_f32(), ctx.gfx, &self.frame);
        }
        let shown = render && ctx.gfx.render(&self.frame);
        if let Some(b) = self.bench.as_mut() {
            let render = t1.elapsed().as_secs_f32();
            b.skipped += !shown as u32;
            b.record(now, (t1 - t0).as_secs_f32(), render, ctx.gfx, self.frame.sprites.len());
        }
        self.index = n;
        // The targets drawn this frame are what the next frame's script taps. Swapped, not
        // copied: `frame.targets` keeps the previous frame's until the next reset clears it.
        if self.last_targets != self.frame.targets {
            self.targets_changed = true;
        }
        std::mem::swap(&mut self.last_targets, &mut self.frame.targets);

        let mut quit = false;
        for a in after {
            if let Some(t) = self.test.as_mut() {
                match a {
                    crate::script::After::Check(name) => t.checks.push(name),
                    crate::script::After::Quit => t.quit = true,
                    // Their paths are from whoever wrote the script.
                    crate::script::After::Capture(_) | crate::script::After::Dump(_) => {}
                }
                continue;
            }
            match a {
                crate::script::After::Check(_) => {}
                crate::script::After::Capture(p) => {
                    self.write_png(&p);
                }
                crate::script::After::Dump(p) => self.write_dump(&p),
                crate::script::After::Quit => quit = true,
            }
        }
        // A planned capture on the frame a script quits on is still written.
        self.capture_if_due();
        if quit {
            println!("[script] quit at frame {n}");
            std::process::exit(0);
        }
        if let Some(c) = self.control.as_mut() {
            c.after_frame(n);
        }
        self.scratch.clear();
        self.keyboard.end_frame();
        self.mouse.end_frame();
    }

    /// The targets the last frame drew.
    #[allow(dead_code)]
    pub(crate) fn targets(&self) -> &[crate::sprite::Target] {
        &self.last_targets
    }

    /// Text and targets are recorded when something reads them.
    fn recording(&self) -> bool {
        self.control.is_some() || self.player.is_some() || self.dump_flag
    }

    /// The frame as JSON: size, counts, targets, text drawn, GPU time, the game's state.
    pub fn dump_json(&mut self) -> String {
        use crate::json::{write_num, ObjWriter};
        // A JSON array of numbers; NaN and infinities (a zero-size camera) become null.
        fn nums(v: &[f32]) -> String {
            let mut s = String::from("[");
            for (i, x) in v.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                write_num(&mut s, *x as f64);
            }
            s.push(']');
            s
        }
        let mut targets = String::from("[");
        for (i, t) in self.last_targets.iter().enumerate() {
            if i > 0 {
                targets.push(',');
            }
            let mut w = ObjWriter::new(&mut targets);
            w.str("name", &t.name);
            let [cx, cy] = t.center();
            w.raw("rect", &nums(&t.rect)).raw("center", &nums(&[cx, cy]));
            if let Some(l) = &t.label {
                w.str("label", l);
            }
            if t.role != crate::sprite::Role::Other {
                w.str("role", t.role.name());
            }
            if let Some(v) = &t.value {
                w.str("value", v);
            }
            w.bool("enabled", t.enabled);
            w.end();
        }
        targets.push(']');
        let mut texts = String::from("[");
        for (i, t) in self.frame.texts.iter().enumerate() {
            if i > 0 {
                texts.push(',');
            }
            let mut w = ObjWriter::new(&mut texts);
            w.str("text", &t.text).raw("rect", &nums(&t.rect));
            w.end();
        }
        texts.push(']');
        let mut s = String::new();
        let mut w = ObjWriter::new(&mut s);
        w.num("frame", self.index as f64).num("t", (self.index as f64 / 60.0 * 1000.0).round() / 1000.0).num("ppp", self.ppp as f64);
        if let Some(g) = self.gfx.as_ref() {
            let (sw, sh) = g.size();
            w.raw("screen", &format!("[{sw},{sh}]"));
            let st = g.stats();
            w.num("textures", st.textures as f64).num("texture_bytes", st.texture_bytes as f64).num("draws", st.draws as f64);
            if let Some(ms) = g.gpu_ms() {
                w.num("gpu_ms", (ms as f64 * 1000.0).round() / 1000.0);
            }
        }
        let si = self.safe;
        w.raw("safe", &nums(&[si.left, si.top, si.right, si.bottom]));
        w.num("sprites", self.frame.sprites.len() as f64).num("batches", self.frame.batches.len() as f64);
        #[cfg(feature = "3d")]
        if let Some(g) = self.gfx.as_ref() {
            let (v, sh) = g.scene_drawn();
            w.raw("scene_drawn", &format!("[{v},{sh}]"));
        }
        w.raw("targets", &targets).raw("texts", &texts);
        let scopes = crate::profile::scopes();
        if !scopes.is_empty() {
            let mut t = String::new();
            let mut o = ObjWriter::new(&mut t);
            for (name, ms) in scopes {
                o.num(name, (ms as f64 * 1000.0).round() / 1000.0);
            }
            o.end();
            w.raw("profile_ms", &t);
        }
        match self.game.inspect() {
            Some(j) => match crate::json::Json::parse(&j) {
                // A live-control reply is one line, so indented JSON is written compactly.
                Ok(v) if j.contains(['\n', '\r']) => {
                    w.raw("game", &v.to_string_compact());
                }
                Ok(_) => {
                    w.raw("game", &j);
                }
                Err(_) => {
                    w.str("game_invalid", &j);
                }
            },
            None => {}
        }
        w.end();
        s
    }

    fn write_dump(&mut self, path: &str) {
        let j = self.dump_json();
        match std::fs::write(path, j + "\n") {
            Ok(()) => println!("[dump] wrote {path}"),
            Err(e) => eprintln!("[dump] failed {path}: {e}"),
        }
    }

    /// Write the current frame as a PNG (it has already been drawn this frame).
    pub(crate) fn write_png(&mut self, path: &str) -> bool {
        if let Some(p) = &self.perf {
            println!("{}", p.line);
        }
        println!(
            "[capture] frame index={} fixed={} ppp={:.4} instances={} batches={}",
            self.index,
            self.fixed,
            self.ppp,
            self.frame.sprites.len(),
            self.frame.batches.len(),
        );
        let Some(gfx) = self.gfx.as_mut() else { return false };
        match gfx.capture(&self.frame, std::path::Path::new(path)) {
            Ok(()) => {
                println!("[capture] wrote {path}");
                true
            }
            Err(e) => {
                eprintln!("[capture] failed {path}: {e}");
                false
            }
        }
    }

    fn write_capture_and_exit(&mut self) -> ! {
        let Some((path, _)) = self.capture.clone() else { std::process::exit(0) };
        let ok = self.write_png(&path);
        if let Some(d) = crate::platform::engine_env("DUMP") {
            self.write_dump(&d);
        }
        std::process::exit(if ok { 0 } else { 1 });
    }

    /// `PK_CAPTURE` by frame number (`PK_CAPTURE_FRAME`) or after `PK_CAPTURE_AT` seconds of
    /// real time (default 20): write the PNG (and `PK_DUMP`), and exit after the last.
    fn capture_if_due(&mut self) {
        use std::sync::OnceLock;
        static START: OnceLock<Instant> = OnceLock::new();
        let start = *START.get_or_init(Instant::now);
        if let Some(plan) = &self.plan {
            let n = self.index;
            if !plan.frames.contains(&n) {
                return;
            }
            let (png, dump, last) = (plan.path_for(&plan.path, n), plan.dump.as_ref().map(|d| plan.path_for(d, n)), n == plan.last());
            let ok = self.write_png(&png);
            if let Some(d) = dump {
                self.write_dump(&d);
            }
            if !ok {
                std::process::exit(1);
            }
            if last && self.control.is_none() {
                std::process::exit(0);
            }
            return;
        }
        let Some((_, at)) = &self.capture else { return };
        if self.control.is_none() && start.elapsed().as_secs_f32() >= *at {
            self.write_capture_and_exit();
        }
    }

    /// Live control: handle waiting commands; false while paused (no frame to run).
    fn poll_control(&mut self) -> bool {
        loop {
            let Some(c) = self.control.as_mut() else { return true };
            // A `step` runs to the end before the next command is read, so commands take
            // effect in the order they were sent.
            if c.steps > 0 {
                c.steps -= 1;
                c.ack = c.steps == 0;
                return true;
            }
            if c.running {
                if let Some(line) = c.try_recv() {
                    self.control_command(&line);
                    continue;
                }
                return true;
            }
            let line = if c.headless { c.recv() } else { c.try_recv() };
            match line {
                Some(l) => self.control_command(&l),
                None => return false,
            }
        }
    }

    fn control_command(&mut self, line: &str) {
        let line = crate::script::strip_comment(line).trim();
        if line.is_empty() {
            return;
        }
        let (verb, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let reply = |m: &str| println!("[control] {m}");
        match verb {
            "step" => {
                let Some(n) = (if rest.is_empty() { Some(1) } else { rest.parse::<u64>().ok().filter(|&n| n > 0) }) else {
                    return reply(&format!("error '{rest}' is not a number of frames"));
                };
                if let Some(c) = self.control.as_mut() {
                    c.steps += n;
                }
            }
            "run" => {
                if let Some(c) = self.control.as_mut() {
                    c.running = true;
                }
                reply(&format!("ok running frame={}", self.index));
            }
            "pause" => {
                if let Some(c) = self.control.as_mut() {
                    c.running = false;
                    c.steps = 0;
                }
                reply(&format!("ok paused frame={}", self.index));
            }
            "frame" => reply(&format!("ok frame={}", self.index)),
            "capture" if !rest.is_empty() => {
                let path = rest.trim_matches('"').to_string();
                if self.write_png(&path) {
                    reply(&format!("ok wrote {path} frame={}", self.index));
                } else {
                    reply(&format!("error capture failed {path}"));
                }
            }
            "dump" => {
                let j = self.dump_json();
                if rest.is_empty() || rest == "-" {
                    reply(&j);
                } else {
                    let path = rest.trim_matches('"');
                    match std::fs::write(path, j + "\n") {
                        Ok(()) => reply(&format!("ok wrote {path} frame={}", self.index)),
                        Err(e) => reply(&format!("error {path}: {e}")),
                    }
                }
            }
            "targets" => {
                let names: Vec<String> = self.last_targets.iter().map(|t| crate::script::quote_name(&t.name)).collect();
                reply(&format!("ok {}", names.join(" ")));
            }
            "quit" | "exit" => {
                reply("ok quit");
                std::process::exit(0);
            }
            _ => match crate::script::parse_command(line) {
                Ok(cmd) => {
                    let at = self.index + 1;
                    self.player.get_or_insert_with(|| crate::script::Player::new(Vec::new())).push(at, cmd);
                    reply(&format!("ok queued for frame {at}"));
                }
                Err(e) => reply(&format!("error {e}")),
            },
        }
    }

    /// Tell the game it's leaving the screen (once, however many times the OS says so).
    pub fn suspend(&mut self) {
        if !self.suspended {
            self.suspended = true;
            self.game.suspend();
        }
    }

    pub fn resume(&mut self) {
        self.suspended = false;
        self.reset_clock();
        self.game.resume();
    }
}

/// Copy the saves a recording starts from beside it (`shop.data` for `shop.txt`), since what
/// happens next depends on them. Replay tests start from the copy.
fn keep_saves(script: &str) {
    let to = std::path::Path::new(script).with_extension("data");
    let from = crate::platform::data_dir();
    if to.exists() {
        // From an earlier recording under the same name.
        if let Err(e) = std::fs::rename(&to, to.with_extension("data.old")).or_else(|_| {
            std::fs::remove_dir_all(to.with_extension("data.old"))?;
            std::fs::rename(&to, to.with_extension("data.old"))
        }) {
            return eprintln!("[record] {}: {e}", to.display());
        }
    }
    fn copy(from: &std::path::Path, to: &std::path::Path, left: &mut u64) -> std::io::Result<()> {
        for e in std::fs::read_dir(from)?.flatten() {
            let (p, t, kind) = (e.path(), to.join(e.file_name()), e.file_type()?);
            if kind.is_dir() {
                if e.file_name() != "diagnostics" {
                    copy(&p, &t, left)?;
                }
            } else if kind.is_file() {
                *left = left.checked_sub(e.metadata()?.len()).ok_or_else(|| std::io::Error::other("over 64 MB of saves"))?;
                std::fs::create_dir_all(to)?;
                std::fs::copy(&p, &t)?;
            }
        }
        Ok(())
    }
    match copy(&from, &to, &mut (64 << 20)) {
        Ok(()) if to.exists() => println!("[record] saves it starts from copied to {}", to.display()),
        Ok(()) => {}
        Err(e) => eprintln!("[record] saves not copied, so a replay starts without them: {e}"),
    }
}

impl Perf {
    fn update(&mut self, now: Instant, game: f32, gfx: &mut Renderer, frame: &Frame) {
        // Real time between frames, smoothed over about 20 frames (on a fixed clock this is
        // how fast the machine runs the game, not 60).
        if let Some(last) = self.last {
            let ms = now.duration_since(last).as_secs_f32() * 1000.0;
            self.frame_ms = if self.frame_ms == 0.0 { ms } else { self.frame_ms * 0.95 + ms * 0.05 };
            self.fps = if self.frame_ms > 0.0 { 1000.0 / self.frame_ms } else { 0.0 };
        }
        self.last = Some(now);
        let g = game * 1000.0;
        self.game_ms = if self.game_ms == 0.0 { g } else { self.game_ms * 0.95 + g * 0.05 };
        let st = gfx.stats();
        let gpu = gfx.gpu_ms().map_or("-".to_string(), |m| format!("{m:.2}"));
        let mut lines = vec![
            format!("FPS {:.0}  FRAME {:.2} MS", self.fps, self.frame_ms),
            format!("GAME {:.2} MS  GPU {gpu} MS", self.game_ms),
            format!("SPRITES {}  BATCHES {}  DRAWS {}", frame.sprites.len(), frame.batches.len(), st.draws),
            format!("TEXTURES {}  {:.1} MB", st.textures, st.texture_bytes as f64 / 1048576.0),
        ];
        self.line = format!("[perf] frame={} fps={:.1} frame_ms={:.2} game_ms={:.2} gpu_ms={gpu} sprites={} batches={} draws={} textures={} texture_mb={:.1}", crate::log::frame(), self.fps, self.frame_ms, self.game_ms, frame.sprites.len(), frame.batches.len(), st.draws, st.textures, st.texture_bytes as f64 / 1048576.0);
        for (name, ms) in crate::profile::scopes().into_iter().take(6) {
            lines.push(format!("  {} {ms:.2} MS", name.to_uppercase()));
            self.line.push_str(&format!(" {}_ms={ms:.2}", name.replace(char::is_whitespace, "_")));
        }
        if self.printed.is_none_or(|t| now.duration_since(t).as_secs_f32() >= 2.0) {
            self.printed = Some(now);
            println!("{}", self.line);
        }
        gfx.set_overlay(&lines);
    }
}

/// `PK_BENCH=seconds` (with optional `PK_BENCH_WARMUP=seconds`, default 2): run in real
/// time, collect per-frame timings, print one `[bench]` summary line and exit. On the Mac
/// the renderer presents without waiting for the display while benchmarking, so the
/// frame rate shows the engine's throughput instead of the display's 60 or 120 Hz.
/// `PK_BENCH_OFFSCREEN=1` draws into an offscreen texture instead of the window.
struct Bench {
    warmup: f32,
    length: f32,
    start: Instant,
    last: Option<Instant>,
    /// Milliseconds per measured frame: between frames, in `Game::frame`, in `render`.
    interval: Vec<f32>,
    game: Vec<f32>,
    render: Vec<f32>,
    gpu: Vec<f32>,
    sprites: usize,
    /// Frames the window couldn't present (screen locked, window hidden).
    skipped: u32,
}

impl Bench {
    fn from_env() -> Option<Bench> {
        let length: f32 = crate::platform::engine_env("BENCH")?.parse().ok().filter(|s: &f32| *s > 0.0)?;
        let warmup = crate::platform::engine_env("BENCH_WARMUP").and_then(|v| v.parse().ok()).unwrap_or(2.0);
        let cap = (length * 2000.0) as usize;
        Some(Bench {
            warmup,
            length,
            start: Instant::now(),
            last: None,
            interval: Vec::with_capacity(cap),
            game: Vec::with_capacity(cap),
            render: Vec::with_capacity(cap),
            gpu: Vec::with_capacity(cap),
            sprites: 0,
            skipped: 0,
        })
    }

    fn record(&mut self, now: Instant, game: f32, render: f32, gfx: &mut Renderer, sprites: usize) {
        let t = now.duration_since(self.start).as_secs_f32();
        if t < self.warmup {
            gfx.drain_gpu_ms(&mut Vec::new());
            self.skipped = 0;
            return;
        }
        gfx.drain_gpu_ms(&mut self.gpu);
        if self.last.is_none() {
            self.skipped = 0;
        }
        if let Some(last) = self.last {
            self.interval.push(now.duration_since(last).as_secs_f32() * 1000.0);
            self.game.push(game * 1000.0);
            self.render.push(render * 1000.0);
            self.sprites = self.sprites.max(sprites);
        }
        self.last = Some(now);
        if t >= self.warmup + self.length {
            println!("{}", self.summary());
            if self.skipped as usize * 2 > self.interval.len() {
                eprintln!("[bench] warning: {} of {} frames were not shown (screen locked or window hidden?); PK_BENCH_OFFSCREEN=1 renders offscreen", self.skipped, self.interval.len());
            }
            std::process::exit(0);
        }
    }

    fn summary(&mut self) -> String {
        fn stats(v: &mut [f32]) -> String {
            if v.is_empty() {
                return "n/a".into();
            }
            v.sort_by(|a, b| a.total_cmp(b));
            let avg = v.iter().sum::<f32>() / v.len() as f32;
            let at = |q: usize| v[(v.len() * q / 100).min(v.len() - 1)];
            format!("avg={avg:.3} p50={:.3} p95={:.3} p99={:.3} max={:.3}", at(50), at(95), at(99), v[v.len() - 1])
        }
        let secs: f32 = self.interval.iter().sum::<f32>() / 1000.0;
        let fps = self.interval.len() as f32 / secs.max(1e-6);
        format!(
            "[bench] frames={} skipped={} fps={fps:.1} sprites={} | frame ms {} | game ms {} | render-cpu ms {} | gpu ms {} | constrained={}",
            self.interval.len(),
            self.skipped,
            self.sprites,
            stats(&mut self.interval),
            stats(&mut self.game),
            stats(&mut self.render),
            stats(&mut self.gpu),
            // Low Power Mode or a hot phone: not a fair measurement.
            crate::platform::power_constrained() as u8,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sprite::{Cam, Rgba, TexId, Uv};

    #[test]
    fn capture_paths_get_frame_numbers_when_several() {
        let one = CapturePlan { frames: vec![30], path: String::new(), dump: None };
        assert_eq!(one.path_for("/tmp/a.png", 30), "/tmp/a.png");
        let many = CapturePlan { frames: vec![30, 60], path: String::new(), dump: None };
        assert_eq!(many.path_for("/tmp/a.png", 60), "/tmp/a-60.png");
        assert_eq!(many.path_for("/tmp/state.json", 30), "/tmp/state-30.json");
        assert_eq!(many.path_for("/tmp/shot", 30), "/tmp/shot-30");
        assert_eq!(many.last(), 60);
    }

    /// Draws a box with two targets (one with a space in its name) and counts suspends.
    struct Probe {
        tex: Option<TexId>,
        suspends: std::rc::Rc<std::cell::Cell<u32>>,
        x: f32,
    }

    impl Game for Probe {
        fn init(&mut self, ctx: &mut Ctx) {
            self.tex = Some(ctx.gfx.create_texture(1, 1, &[255; 4], crate::gfx::Filter::Nearest));
        }
        fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
            frame.ui = crate::camera::ui_uniform(ctx.screen);
            frame.layer(self.tex.unwrap(), Cam::Ui);
            frame.rect(self.x, 4.0, 8.0, 8.0, Uv::FULL, Rgba::WHITE);
            frame.target("play", self.x, 4.0, 8.0, 8.0);
            frame.target("load game", 20.0, 4.0, f32::NAN, 8.0);
            self.x += 1.0;
        }
        fn suspend(&mut self) {
            self.suspends.set(self.suspends.get() + 1);
        }
        fn memory_warning(&mut self) {
            self.x = 100.0;
        }
        fn inspect(&self) -> Option<String> {
            Some(format!("{{\n  \"x\": {}\n}}", self.x))
        }
    }

    /// Notes everything the player does, frame by frame.
    struct Notes(std::rc::Rc<std::cell::RefCell<Vec<String>>>);

    impl Game for Notes {
        fn init(&mut self, _: &mut Ctx) {}
        fn frame(&mut self, ctx: &mut Ctx, _: &mut Frame) {
            let k = ctx.keyboard;
            let touches: Vec<V2> = ctx.touches.iter().map(|t| t.1).collect();
            self.0.borrow_mut().push(format!("{:?} {} {touches:?} {:?} {:?} {:?} {} {:?} {:?}", ctx.gestures, ctx.twist, k.presses, k.text, k.mods, k.held(crate::KeyCode::W), ctx.mouse, ctx.hover));
        }
    }

    #[test]
    fn a_recording_plays_back_exactly() {
        use crate::KeyCode as K;
        if !crate::gfx::tests_gpu() {
            return;
        }
        let path = std::env::temp_dir().join(format!("pk-record-{}.txt", std::process::id()));
        let notes = || std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let core = |n: &std::rc::Rc<std::cell::RefCell<Vec<String>>>| {
            let mut c = Core::new(Box::new(Notes(n.clone())), 2.0);
            c.gfx = Some(Renderer::offscreen(64, 32));
            c.fixed = true;
            c
        };
        let played = notes();
        let mut c = core(&played);
        c.recorder = Some(crate::script::Recorder::create(path.to_str().unwrap()).unwrap());
        for f in 0..80u32 {
            // What a host sends between frames.
            let (g, k) = (&mut c.gestures, &mut c.keyboard);
            let p = V2::new(10.1 + f as f32 * 3.3, 20.0 / 3.0);
            match f {
                2 | 9 => g.touch_down(7000, p),
                3 => g.touch_up(7000, p, false),
                10..=20 => g.touch_move(7000, p),
                21 => {
                    g.touch_down(9000, V2::new(300.0, 9.0));
                    g.touch_move(9000, V2::new(310.0, 40.0));
                }
                22 => g.touch_up(9000, p, false),
                23 => g.touch_up(7000, p, true),
                // Held just long enough: the frame a long press lands on depends on the clock.
                30 => g.touch_down(5, p),
                55 => g.touch_up(5, p, false),
                60 => {
                    g.wheel(p, 1.12);
                    g.twist_by(0.3);
                    g.touch_down_long(1, p);
                }
                61 => g.touch_up(1, p, false),
                65 => {
                    k.mods.shift = true;
                    k.key(K::Shift, true, false);
                    k.key(K::W, true, false);
                    k.text.push_str("W\\n \"#\" é");
                }
                70 => {
                    // Up and down again within a frame.
                    k.key(K::W, false, false);
                    k.key(K::W, true, false);
                }
                72 => {
                    k.key(K::W, false, false);
                    k.key(K::Shift, false, false);
                    k.mods.shift = false;
                }
                73 | 74 => {
                    c.mouse.pos = Some(p);
                    c.mouse.wheel = V2::new(0.0, -40.5);
                    c.mouse.right = true;
                    c.mouse.right_pressed = f == 73;
                    c.mouse.right_drag = V2::new(1.5, 2.0);
                    c.hover = Some(p);
                }
                75 => {
                    c.mouse.right = false;
                    c.mouse.right_released = true;
                    k.key(K::F12, true, false);
                }
                76 => {
                    c.mouse.pos = None;
                    c.hover = None;
                }
                _ => {}
            }
            c.step(None, false);
        }
        let script = std::fs::read_to_string(&path).unwrap();
        assert!(script.starts_with("# screen 64x32@2 safe 0,0,0,0 lang "), "{script}");
        assert!(crate::script::Setup::of(&script).time.is_some());
        assert!(script.contains("76 check\n") && !script.contains("F12"), "{script}");
        let again = notes();
        let mut c = core(&again);
        c.player = Some(crate::script::Player::new(crate::script::parse(&script).unwrap()));
        for _ in 0..80 {
            c.step(None, false);
        }
        assert!(played.borrow().iter().any(|l| l.contains("LongPress")) && played.borrow().iter().any(|l| l.contains("Pinch")));
        for (i, (a, b)) in played.borrow().iter().zip(again.borrow().iter()).enumerate() {
            assert_eq!(a, b, "frame {}\n{script}", i + 1);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn frames_targets_dumps_and_lifecycle() {
        if !crate::gfx::tests_gpu() {
            return;
        }
        let suspends = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut c = Core::new(Box::new(Probe { tex: None, suspends: suspends.clone(), x: 0.0 }), 2.0);
        c.gfx = Some(Renderer::offscreen(64, 32));
        c.fixed = true;
        for _ in 0..3 {
            c.step(None, true);
        }
        assert_eq!(c.index, 3);
        // The last frame's targets, kept by swapping (not copying) each frame.
        let names: Vec<&str> = c.targets().iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["play", "load game"]);
        assert_eq!(c.targets()[0].rect[0], 2.0, "frame 3 drew the box at x = 2");
        assert!(c.targets_changed, "the box moves every frame");
        // The dump is JSON even with a NaN in a rect, and carries the game's state.
        assert!(!c.dump_json().contains('\n'), "one line, though `inspect` is indented");
        let j = crate::json::Json::parse(&c.dump_json()).expect("valid JSON");
        assert_eq!(j.get("frame").and_then(|f| f.as_f64()), Some(3.0));
        assert_eq!(j.at(&["game", "x"]).and_then(|x| x.as_f64()), Some(3.0));
        assert_eq!(j.at(&["targets", "1", "rect", "2"]), Some(&crate::json::Json::Null));
        // iOS says "resign active" and then "entered background": the game hears it once.
        c.suspend();
        c.suspend();
        assert_eq!(suspends.get(), 1);
        c.resume();
        c.suspend();
        assert_eq!(suspends.get(), 2);
        // A low-memory warning reaches the game before its next frame.
        crate::platform::simulate_memory_warning();
        c.step(None, true);
        assert_eq!(c.targets()[0].rect[0], 100.0);
    }
}
