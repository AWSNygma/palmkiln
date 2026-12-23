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
    /// Mac host: every key, held keys, modifiers and typed text. Empty on iOS.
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
    /// App is going to background (iOS may kill us after this). Save here.
    fn suspend(&mut self) {}
    /// App became active again.
    fn resume(&mut self) {}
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
    /// `PK_CAPTURE` path and `PK_CAPTURE_AT` seconds, read once (not every frame).
    capture: Option<(String, f32)>,
    /// `PK_BENCH=seconds`: frame-time statistics, then exit.
    bench: Option<Bench>,

    #[cfg(target_os = "macos")]
    capture_frame: Option<u64>,
    #[cfg(target_os = "macos")]
    capture_index: u64,
}

impl Core {
    pub fn new(game: Box<dyn Game>, ppp: f32) -> Core {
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
            capture: crate::platform::engine_env("CAPTURE").map(|path| {
                let at = crate::platform::engine_env("CAPTURE_AT").and_then(|v| v.parse().ok()).unwrap_or(20.0);
                (path, at)
            }),
            bench: Bench::from_env(),

            #[cfg(target_os = "macos")]
            capture_frame: if crate::platform::engine_env("CAPTURE").is_some() {
                crate::platform::engine_env("CAPTURE_FRAME").map(|v| {
                    let frame = v.parse::<u64>().expect("invalid PK_CAPTURE_FRAME");
                    assert!(frame > 0, "PK_CAPTURE_FRAME starts at 1");
                    frame
                })
            } else {
                None
            },

            #[cfg(target_os = "macos")]
            capture_index: 0,
        }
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

    /// Headless capture (Mac): step the game `frames` times on the fixed 1/60 s clock with
    /// no window and capture the last. `draw_all` draws every frame offscreen, as a window
    /// would, so what the game reads back from the renderer (`scene_drawn`, GPU times)
    /// matches; otherwise only the captured frame is drawn. Never returns.
    #[cfg(target_os = "macos")]
    pub(crate) fn run_headless(&mut self, frames: u64, draw_all: bool) -> ! {
        self.capture_frame = Some(frames.max(1));
        loop {
            let last = self.capture_index + 1 >= frames;
            self.step(None, draw_all || last);
        }
    }

    fn tick_at(&mut self, display: Option<f64>) {
        self.step(display, true);
    }

    /// One frame: `Game::frame`, then (if `render`) draw it.
    fn step(&mut self, display: Option<f64>, render: bool) {
        let Some(gfx) = self.gfx.as_mut() else { return };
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

        #[cfg(target_os = "macos")]
        let dt = if self.capture_frame.is_some() {
            1.0 / 60.0
        } else {
            dt
        };

        self.last = now;
        self.gestures.update();
        std::mem::swap(&mut self.scratch, &mut self.gestures.out);
        let keys = std::mem::take(&mut self.keys);
        let twist = self.gestures.take_twist();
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
            self.game.init(&mut ctx);
            self.initialized = true;
        }
        self.frame.reset();
        let t0 = Instant::now();
        self.game.frame(&mut ctx, &mut self.frame);
        let t1 = Instant::now();
        let shown = render && ctx.gfx.render(&self.frame);
        if let Some(b) = self.bench.as_mut() {
            let render = t1.elapsed().as_secs_f32();
            b.skipped += !shown as u32;
            b.record(now, (t1 - t0).as_secs_f32(), render, ctx.gfx, self.frame.sprites.len());
        }

        #[cfg(target_os = "macos")]
        {
            self.capture_index += 1;
        }

        self.capture_if_due();
        self.scratch.clear();
        self.keyboard.end_frame();
        self.mouse.end_frame();
    }

    /// `PK_CAPTURE=path [PK_CAPTURE_AT=seconds]`: write one offscreen frame
    /// as a PNG once the app has run that long (default 20 s), then exit.
    fn capture_if_due(&mut self) {
        use std::sync::OnceLock;
        static START: OnceLock<Instant> = OnceLock::new();
        let start = *START.get_or_init(Instant::now);
        let Some((path, at)) = &self.capture else { return };
        let at = *at;
        #[cfg(target_os = "macos")]
        let due = match self.capture_frame {
            Some(target) => self.capture_index == target,
            None => start.elapsed().as_secs_f32() >= at,
        };

        #[cfg(not(target_os = "macos"))]
        let due = start.elapsed().as_secs_f32() >= at;

        if !due {
            return;
        }

        #[cfg(target_os = "macos")]
        println!(
            "[capture] frame index={} fixed={} ppp={:.4} instances={} batches={}",
            self.capture_index,
            self.capture_frame.is_some(),
            self.ppp,
            self.frame.sprites.len(),
            self.frame.batches.len(),
        );
        if let Some(gfx) = self.gfx.as_mut() {
            match gfx.capture(&self.frame, std::path::Path::new(path)) {
                Ok(()) => println!("[capture] wrote {path}"),
                Err(e) => {
                    eprintln!("[capture] failed {path}: {e}");
                    std::process::exit(1);
                }
            }
        }
        std::process::exit(0);
    }

    pub fn suspend(&mut self) {
        self.game.suspend();
    }

    pub fn resume(&mut self) {
        self.reset_clock();
        self.game.resume();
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
            "[bench] frames={} skipped={} fps={fps:.1} sprites={} | frame ms {} | game ms {} | render-cpu ms {} | gpu ms {}",
            self.interval.len(),
            self.skipped,
            self.sprites,
            stats(&mut self.interval),
            stats(&mut self.game),
            stats(&mut self.render),
            stats(&mut self.gpu),
        )
    }
}
