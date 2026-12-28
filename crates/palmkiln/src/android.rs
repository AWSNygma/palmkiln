//! Android host: winit over NativeActivity, drawing with Vulkan through wgpu. A game adds
//! `palmkiln::android_main!(main);` beside its `fn main()` and is built as a `cdylib`
//! (`scripts/android.sh` builds, packages, installs and runs one).
//!
//! - Touches go through the same gesture recognizer as on iOS, in drawable pixels.
//! - `platform::set_screen_scale` (or `<prefix>_SCREEN_SCALE`) draws below the screen's
//!   resolution; the compositor scales the image up, so a fill-bound game on a weak GPU
//!   gets most of its frame time back. `ppp`, touches and the safe area follow.
//! - The app is full screen (immersive: status and navigation bars hidden until swiped in);
//!   `Ctx::safe` is the part of the window the system bars and cutout leave.
//! - Leaving the screen calls `Game::suspend` and drops the surface (Android destroys the
//!   window); coming back makes a new one and calls `Game::resume`. Textures stay. The audio
//!   stream keeps running in the background, writing silence.
//! - stdout and stderr go to logcat with the tag `palmkiln`, so `[bench]`, `[capture]` and
//!   panics show in `adb logcat -s palmkiln`.
//! - Engine flags: Android apps have no environment, so `NAME=value` lines in
//!   `<external files>/palmkiln.env` become environment variables at launch (the file is
//!   then deleted, so the next launch is a normal one). The working directory is that
//!   external files folder (`/sdcard/Android/data/<package>/files`), which `adb pull` can
//!   read: a relative `PK_CAPTURE=shot.png` lands there.
//! - Saves go in the app's private files folder (`platform::data_dir`); the APK's `assets/`
//!   are copied next to them once per install (`assets::asset_dir`).

use crate::core::{Core, Game, Insets};
use crate::gfx::Renderer;
use crate::keymap::{map_code, map_key};
use crate::input::V2;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, StartCause, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, NamedKey, PhysicalKey};
use winit::platform::android::activity::{AndroidApp, WindowManagerFlags};
use winit::platform::android::EventLoopBuilderExtAndroid;
use winit::window::{Window, WindowId};

static APP: OnceLock<AndroidApp> = OnceLock::new();
static FILES: OnceLock<PathBuf> = OnceLock::new();

/// `NAME=value` lines read at launch (see the module docs).
pub const FLAG_FILE: &str = "palmkiln.env";
/// The list of APK assets that `scripts/android.sh` writes (`path<TAB>size<TAB>mtime`).
const ASSET_INDEX: &str = "palmkiln-assets.txt";

/// The app's private files folder (`Context.getFilesDir()`).
pub(crate) fn files_dir() -> PathBuf {
    FILES.get().cloned().unwrap_or_else(|| PathBuf::from("."))
}

/// The activity, for code that needs the NDK or JNI.
pub fn app() -> Option<&'static AndroidApp> {
    APP.get()
}

/// Called by android-activity on the app's main thread when the activity starts.
#[no_mangle]
fn android_main(app: AndroidApp) {
    log_to_logcat();
    let _ = FILES.set(app.internal_data_path().unwrap_or_else(|| PathBuf::from(".")));
    if let Some(ext) = app.external_data_path() {
        let _ = std::fs::create_dir_all(&ext);
        let _ = std::env::set_current_dir(&ext);
        read_flags(&ext.join(FLAG_FILE));
    }
    extract_assets(&app);
    let _ = APP.set(app);
    extern "C" {
        fn palmkiln_main();
    }
    // SAFETY: defined by the game's `palmkiln::android_main!`, which calls its `main`.
    unsafe { palmkiln_main() }
}

/// `NAME=value` lines become environment variables (before anything reads a flag).
fn read_flags(path: &Path) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let _ = std::fs::remove_file(path);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            if !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                // SAFETY: at launch, before the engine or game starts any thread.
                std::env::set_var(k, v.trim());
                println!("[android] flag {k}={}", v.trim());
            }
        }
    }
}

/// Copy the APK's assets (listed in `palmkiln-assets.txt`) into `<files>/assets`, unless the
/// copy there came from the same list (same sizes and times).
fn extract_assets(app: &AndroidApp) {
    let am = app.asset_manager();
    let Ok(name) = std::ffi::CString::new(ASSET_INDEX) else { return };
    let Some(mut index) = am.open(&name) else { return };
    let mut list = String::new();
    if index.read_to_string(&mut list).is_err() {
        return;
    }
    let dest = files_dir().join("assets");
    let stamp = dest.join(format!(".{ASSET_INDEX}"));
    if std::fs::read_to_string(&stamp).ok().as_deref() == Some(list.as_str()) {
        return;
    }
    let t = Instant::now();
    let mut n = 0;
    for line in list.lines() {
        let rel = line.split('\t').next().unwrap_or("").trim();
        if rel.is_empty() || rel.split('/').any(|p| p == ".." || p.is_empty()) {
            continue;
        }
        let Ok(c) = std::ffi::CString::new(rel) else { continue };
        let Some(mut a) = am.open(&c) else {
            eprintln!("[assets] missing from the APK: {rel}");
            continue;
        };
        let mut bytes = Vec::new();
        if a.read_to_end(&mut bytes).is_err() {
            continue;
        }
        let out = dest.join(rel);
        if let Some(p) = out.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if crate::platform::write_atomic(&out, &bytes).is_ok() {
            n += 1;
        }
    }
    let _ = crate::platform::write_atomic(&stamp, list.as_bytes());
    println!("[assets] copied {n} files in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
}

// ---------------------------------------------------------------------------------------
// stdout and stderr to logcat

extern "C" {
    fn __android_log_write(prio: libc::c_int, tag: *const libc::c_char, text: *const libc::c_char) -> libc::c_int;
}
static LOG_READ_FD: AtomicI32 = AtomicI32::new(-1);
/// logcat drops the end of longer messages.
const LOG_LINE_MAX: usize = 3000;

fn log_to_logcat() {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: plain POSIX calls on fds this function owns.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return;
        }
        libc::dup2(fds[1], 1);
        libc::dup2(fds[1], 2);
        libc::close(fds[1]);
        libc::atexit(drain_log);
    }
    let fd = fds[0];
    LOG_READ_FD.store(fd, Ordering::Relaxed);
    let _ = std::thread::Builder::new().name("logcat".into()).spawn(move || {
        let mut buf = [0u8; 4096];
        let mut line: Vec<u8> = Vec::with_capacity(LOG_LINE_MAX + 1);
        loop {
            // SAFETY: reading into a buffer we own.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            for &b in &buf[..n as usize] {
                if b == b'\n' || line.len() >= LOG_LINE_MAX {
                    write_line(&mut line);
                }
                if b != b'\n' {
                    line.push(b);
                }
            }
        }
    });
}

fn write_line(line: &mut Vec<u8>) {
    line.retain(|&b| b != 0);
    line.push(0);
    // SAFETY: both strings are NUL-terminated.
    unsafe { __android_log_write(4, c"palmkiln".as_ptr(), line.as_ptr().cast()) };
    line.clear();
}

/// At exit (`process::exit` after a capture or benchmark), give the logcat thread time to
/// write what was printed last.
extern "C" fn drain_log() {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let fd = LOG_READ_FD.load(Ordering::Relaxed);
    for _ in 0..100 {
        let mut n: libc::c_int = 0;
        // SAFETY: FIONREAD writes the number of unread bytes into `n`.
        if fd < 0 || unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) } != 0 || n == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(30));
}

// ---------------------------------------------------------------------------------------
// Platform services

/// Hide the status and navigation bars until the player swipes them in (immersive sticky).
/// Runs on the Java main thread; Android resets it when the app loses focus, so the host
/// calls it whenever a window arrives.
fn immersive(app: &AndroidApp) {
    let vm = app.vm_as_ptr() as usize;
    let activity = app.activity_as_ptr() as usize;
    app.run_on_java_main_thread(Box::new(move || {
        if let Err(e) = set_system_ui(vm, activity) {
            eprintln!("[android] immersive mode: {e}");
        }
    }));
}

fn set_system_ui(vm: usize, activity: usize) -> Result<(), jni::errors::Error> {
    use jni::{jni_sig, jni_str, objects::JObject, JValue};
    // SAFETY: the pointers are the activity's JavaVM and its global reference, valid while
    // the activity lives (this runs on its main thread).
    let vm = unsafe { jni::JavaVM::from_raw(vm as *mut jni::sys::JavaVM) };
    vm.attach_current_thread(|env| -> Result<(), jni::errors::Error> {
        let activity = unsafe { JObject::from_raw(env, activity as jni::sys::jobject) };
        let window = env.call_method(&activity, jni_str!("getWindow"), jni_sig!("()Landroid/view/Window;"), &[])?.l()?;
        let decor = env.call_method(&window, jni_str!("getDecorView"), jni_sig!("()Landroid/view/View;"), &[])?.l()?;
        // LAYOUT_STABLE | LAYOUT_HIDE_NAVIGATION | LAYOUT_FULLSCREEN | HIDE_NAVIGATION |
        // FULLSCREEN | IMMERSIVE_STICKY.
        env.call_method(&decor, jni_str!("setSystemUiVisibility"), jni_sig!("(I)V"), &[JValue::Int(0x1706)])?;
        Ok(())
    })
}

/// `platform::haptic` on Android: the system's predefined click, tick and heavy click
/// (`VibrationEffect.createPredefined`), which follow the phone's own haptic strength.
pub(crate) fn haptic(h: crate::platform::Haptic) {
    use crate::platform::Haptic;
    // EFFECT_CLICK 0, EFFECT_DOUBLE_CLICK 1, EFFECT_TICK 2, EFFECT_HEAVY_CLICK 5.
    let effect = match h {
        Haptic::Light => 2,
        Haptic::Medium => 0,
        Haptic::Heavy => 5,
        Haptic::Success => 1,
        Haptic::Warning => 0,
        Haptic::Error => 5,
    };
    vibrate(Vibration::Predefined(effect));
}

/// `haptics::play` on Android: the pattern as a vibration waveform.
pub(crate) fn play_pattern(p: &crate::haptics::Pattern) {
    let (timings, amps) = crate::haptics::waveform(p);
    if !timings.is_empty() {
        vibrate(Vibration::Waveform(&timings, &amps));
    }
}

enum Vibration<'a> {
    Predefined(i32),
    Waveform(&'a [i64], &'a [i32]),
}

fn vibrate(v: Vibration) {
    let Some(app) = APP.get() else { return };
    if let Err(e) = vibrate_jni(app.vm_as_ptr() as usize, app.activity_as_ptr() as usize, v) {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| eprintln!("[haptics] vibrate failed: {e}"));
    }
}

fn vibrate_jni(vm: usize, activity: usize, v: Vibration) -> Result<(), jni::errors::Error> {
    use jni::{jni_sig, jni_str, objects::JObject, JValue};
    // SAFETY: the activity's JavaVM and global reference, valid while it lives.
    let vm = unsafe { jni::JavaVM::from_raw(vm as *mut jni::sys::JavaVM) };
    vm.attach_current_thread(|env| -> Result<(), jni::errors::Error> {
        let activity = unsafe { JObject::from_raw(env, activity as jni::sys::jobject) };
        let name = env.new_string("vibrator")?;
        let vib = env
            .call_method(&activity, jni_str!("getSystemService"), jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"), &[JValue::Object(&name)])?
            .l()?;
        if vib.is_null() {
            return Ok(());
        }
        let effect = match v {
            Vibration::Predefined(id) => env
                .call_static_method(jni_str!("android/os/VibrationEffect"), jni_str!("createPredefined"), jni_sig!("(I)Landroid/os/VibrationEffect;"), &[JValue::Int(id)])?
                .l()?,
            Vibration::Waveform(t, a) => {
                let jt = env.new_long_array(t.len())?;
                jt.set_region(env, 0, t)?;
                let ja = env.new_int_array(a.len())?;
                ja.set_region(env, 0, a)?;
                env.call_static_method(
                    jni_str!("android/os/VibrationEffect"),
                    jni_str!("createWaveform"),
                    jni_sig!("([J[II)Landroid/os/VibrationEffect;"),
                    &[JValue::Object(&jt), JValue::Object(&ja), JValue::Int(-1)],
                )?
                .l()?
            }
        };
        env.call_method(&vib, jni_str!("vibrate"), jni_sig!("(Landroid/os/VibrationEffect;)V"), &[JValue::Object(&effect)])?;
        Ok(())
    })
}

/// `platform::set_keep_awake` on Android: the window's KEEP_SCREEN_ON flag.
pub(crate) fn set_keep_awake(on: bool) {
    if let Some(app) = APP.get() {
        if on {
            app.set_window_flags(WindowManagerFlags::KEEP_SCREEN_ON, WindowManagerFlags::empty());
        } else {
            app.set_window_flags(WindowManagerFlags::empty(), WindowManagerFlags::KEEP_SCREEN_ON);
        }
    }
}

/// The device's language as a BCP 47 tag (`en-US`), for `platform::preferred_languages`.
pub(crate) fn language() -> Option<String> {
    let config = APP.get()?.config();
    let lang = config.language()?;
    Some(match config.country() {
        Some(c) if !c.is_empty() => format!("{lang}-{c}"),
        _ => lang,
    })
}

// ---------------------------------------------------------------------------------------
// The host

struct Host {
    core: Core,
    app: AndroidApp,
    window: Option<Arc<Window>>,
    /// A window has been shown before: the next one is a return from the background.
    shown: bool,
    /// `PK_BENCH`: draw from the event loop as fast as presentation allows.
    benching: bool,
    capturing: bool,
    /// When the next frame is due, below 60 fps (`platform::set_preferred_fps`).
    next_frame: Option<Instant>,
    /// The `platform::screen_scale` the drawable was last sized for.
    scale: f32,
    /// The screen's density (pixels per dp) before the screen scale.
    density: f32,
}

impl Host {
    /// The drawable for a window of `w` x `h` pixels at the current screen scale. Android's
    /// Vulkan swapchain gives the window buffers of this size and the compositor scales
    /// them up to the screen at no cost to the GPU.
    fn drawable(&self, w: u32, h: u32) -> (u32, u32) {
        (((w as f32 * self.scale).round() as u32).max(1), ((h as f32 * self.scale).round() as u32).max(1))
    }

    /// Follow `platform::set_screen_scale`: resize the drawable and scale `ppp`, touches and
    /// the safe area with it.
    fn apply_scale(&mut self) {
        let want = crate::platform::screen_scale();
        if (want - self.scale).abs() < 1e-3 {
            return;
        }
        self.scale = want;
        let ppp = self.density * want;
        self.core.ppp = ppp;
        self.core.gestures = crate::input::GestureRecognizer::new(ppp);
        if let Some(w) = self.window.clone() {
            let size = w.inner_size();
            let (dw, dh) = self.drawable(size.width, size.height);
            if let Some(gfx) = self.core.gfx.as_mut() {
                gfx.resize(dw, dh);
            }
            println!("[android] screen scale {want:.2}: drawable {dw}x{dh} ppp={ppp:.3}");
        }
        self.update_safe();
    }

    /// The safe area: what the system bars and the cutout leave of the window.
    fn update_safe(&mut self) {
        let Some(w) = &self.window else { return };
        let size = w.inner_size();
        let r = self.app.content_rect();
        let (w, h) = (size.width as i32, size.height as i32);
        let k = self.scale;
        let ins = Insets {
            left: r.left.clamp(0, w) as f32 * k,
            top: r.top.clamp(0, h) as f32 * k,
            right: (w - r.right).clamp(0, w) as f32 * k,
            bottom: (h - r.bottom).clamp(0, h) as f32 * k,
        };
        // An empty rect before the first layout: no insets.
        self.core.safe = if r.right > r.left && r.bottom > r.top { ins } else { Insets::default() };
    }
}

impl ApplicationHandler for Host {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let window = match event_loop.create_window(Window::default_attributes()) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("[android] no window: {e}");
                return;
            }
        };
        let size = window.inner_size();
        self.density = window.scale_factor() as f32;
        self.scale = crate::platform::screen_scale();
        let (dw, dh) = self.drawable(size.width, size.height);
        let w2 = window.clone();
        let make = move |inst: &wgpu::Instance| inst.create_surface(w2).expect("surface");
        match self.core.gfx.as_mut() {
            Some(gfx) => gfx.set_surface(make, dw, dh),
            None => self.core.gfx = Some(Renderer::new(make, dw, dh)),
        }
        let s = self.density * self.scale;
        if !self.shown || self.core.ppp != s {
            self.core.ppp = s;
            self.core.gestures = crate::input::GestureRecognizer::new(s);
        }
        println!("[android] window {}x{} drawable {dw}x{dh} ppp={s}", size.width, size.height);
        self.window = Some(window.clone());
        self.update_safe();
        immersive(&self.app);
        crate::audio::BACKGROUND.store(false, Ordering::Relaxed);
        if self.shown {
            self.core.resume();
        } else {
            self.core.reset_clock();
        }
        self.shown = true;
        window.request_redraw();
    }

    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        self.core.suspend();
        crate::audio::BACKGROUND.store(true, Ordering::Relaxed);
        self.core.keyboard.release_all();
        if let Some(gfx) = self.core.gfx.as_mut() {
            gfx.drop_surface();
        }
        self.window = None;
        self.next_frame = None;
    }

    fn memory_warning(&mut self, _event_loop: &ActiveEventLoop) {
        crate::platform::simulate_memory_warning();
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        if let StartCause::ResumeTimeReached { .. } = cause {
            self.next_frame = None;
            if let Some(w) = &self.window {
                w.request_redraw();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.benching && self.window.is_some() {
            self.apply_scale();
            self.update_safe();
            self.core.tick();
            event_loop.set_control_flow(ControlFlow::Poll);
            return;
        }
        match self.next_frame {
            Some(t) if t > Instant::now() => event_loop.set_control_flow(ControlFlow::WaitUntil(t)),
            Some(_) => {
                // Already due: draw now, or the loop would wait for an event that never comes.
                self.next_frame = None;
                event_loop.set_control_flow(ControlFlow::Wait);
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let g = &mut self.core.gestures;
        match event {
            WindowEvent::Resized(s) => {
                let (dw, dh) = self.drawable(s.width, s.height);
                if let Some(gfx) = self.core.gfx.as_mut() {
                    gfx.resize(dw, dh);
                }
                self.update_safe();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.density = scale_factor as f32;
                self.core.ppp = self.density * self.scale;
            }
            WindowEvent::Focused(false) => self.core.keyboard.release_all(),
            WindowEvent::RedrawRequested if self.benching => {}
            WindowEvent::RedrawRequested => {
                if self.window.is_none() {
                    return;
                }
                self.apply_scale();
                self.update_safe();
                let start = Instant::now();
                self.core.tick();
                // Full rate: presentation (Fifo) paces the loop. Below it, wait for a timer.
                let fps = crate::platform::preferred_fps();
                if fps >= 60 || self.capturing {
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                } else {
                    self.next_frame = Some(start + Duration::from_secs_f64(1.0 / fps as f64));
                }
            }
            WindowEvent::Touch(t) => {
                // Window pixels to drawable pixels.
                let k = self.scale;
                let p = V2::new(t.location.x as f32 * k, t.location.y as f32 * k);
                match t.phase {
                    TouchPhase::Started => g.touch_down(t.id, p),
                    TouchPhase::Moved => g.touch_move(t.id, p),
                    TouchPhase::Ended => g.touch_up(t.id, p, false),
                    TouchPhase::Cancelled => g.touch_up(t.id, p, true),
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                let m = m.state();
                let km = &mut self.core.keyboard.mods;
                km.shift = m.shift_key();
                km.ctrl = m.control_key();
                km.alt = m.alt_key();
                km.cmd = m.super_key();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let down = event.state == ElementState::Pressed;
                // The system Back button (or gesture) is Escape, which `Ui::back` reads.
                let code = match (event.physical_key, &event.logical_key) {
                    (_, winit::keyboard::Key::Named(NamedKey::BrowserBack)) => Some(KeyCode::Escape),
                    (PhysicalKey::Code(c), _) => Some(c),
                    _ => None,
                };
                if let Some(code) = code {
                    // As on iOS: the fixed `Ctx::keys` only when the game asks for them.
                    if down && !event.repeat && crate::platform::ios_legacy_keys() {
                        if let Some(k) = map_key(code) {
                            self.core.keys.push(k);
                        }
                    }
                    if let Some(k) = map_code(code) {
                        self.core.keyboard.key(k, down, event.repeat);
                    }
                }
                if down {
                    if let Some(t) = &event.text {
                        if !self.core.keyboard.mods.ctrl {
                            self.core.keyboard.text.extend(t.chars().filter(|c| !c.is_control()));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Run the game (Android). Called from the game's `main`, which `palmkiln::android_main!`
/// runs on the activity's main thread.
pub fn run<G: Game>(_title: &str, game: G) {
    let Some(app) = APP.get().cloned() else {
        eprintln!("[android] palmkiln::run before android_main: add `palmkiln::android_main!(main);`");
        return;
    };
    let event_loop = match EventLoop::builder().with_android_app(app.clone()).build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[android] event loop: {e}");
            return;
        }
    };
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut host = Host {
        core: Core::new(Box::new(game), 2.0),
        app,
        window: None,
        shown: false,
        benching: crate::platform::engine_env("BENCH").is_some(),
        capturing: crate::platform::engine_env("CAPTURE").is_some(),
        next_frame: None,
        scale: 1.0,
        density: 2.0,
    };
    if let Err(e) = event_loop.run_app(&mut host) {
        eprintln!("[android] event loop ended: {e}");
    }
}
