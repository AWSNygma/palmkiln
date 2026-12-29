//! macOS dev host (winit). The mouse emulates one finger (shift+drag =
//! long-press drag), the scroll wheel and trackpad pinch emulate pinch, trackpad rotation
//! and Alt+scroll emulate the two-finger twist. Every key, the wheel and the right button
//! also reach the game raw (`Ctx::keyboard`, `Ctx::mouse`). `PK_DEVICE=WxH@S` draws at a
//! device's resolution in a window scaled to fit. `PK_HEADLESS=1` with `PK_CAPTURE` runs a
//! capture with no window at all. iOS uses `ios.rs`.

use crate::core::{Core, Game, Insets, Key};
use crate::gfx::Renderer;
use crate::input::{KeyCode as K, V2};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, StartCause, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Window, WindowId};

const MOUSE_ID: u64 = u64::MAX;
/// Points per wheel line in `Mouse::wheel` (macOS scrolls about this far per notch).
const WHEEL_LINE_PT: f32 = 40.0;

/// `PK_DEVICE=WxH@S`: draw as a device with a `W` x `H` pixel drawable at `S` pixels per
/// point, with `PK_DEVICE_SAFE=left,top,right,bottom` insets in points.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Device {
    w: u32,
    h: u32,
    ppp: f32,
    safe: [f32; 4],
}

fn parse_device(spec: &str, safe: Option<&str>) -> Result<Device, String> {
    let bad = || format!("PK_DEVICE={spec}: expected WIDTHxHEIGHT@SCALE, e.g. 2622x1206@3");
    let (size, ppp) = spec.split_once('@').ok_or_else(bad)?;
    let (w, h) = size.split_once('x').ok_or_else(bad)?;
    let (w, h): (u32, u32) = (w.trim().parse().map_err(|_| bad())?, h.trim().parse().map_err(|_| bad())?);
    let ppp: f32 = ppp.trim().parse().map_err(|_| bad())?;
    if w == 0 || h == 0 || w > 8192 || h > 8192 || !(0.5..=4.0).contains(&ppp) {
        return Err(bad());
    }
    let mut ins = [0.0f32; 4];
    if let Some(safe) = safe {
        let v: Vec<f32> = safe.split(',').map(|v| v.trim().parse::<f32>()).collect::<Result<_, _>>().map_err(|_| format!("PK_DEVICE_SAFE={safe}: expected left,top,right,bottom in points"))?;
        if v.len() != 4 {
            return Err(format!("PK_DEVICE_SAFE={safe}: expected four numbers"));
        }
        ins.copy_from_slice(&v);
    }
    Ok(Device { w, h, ppp, safe: ins })
}
/// `PK_WINDOW`: `1920x1080` is physical pixels, `1180x545pt` is points.
#[derive(Clone, Copy, Debug, PartialEq)]
enum WindowSize {
    Pixels(u32, u32),
    Points(f64, f64),
}

fn parse_window(spec: &str) -> Option<WindowSize> {
    let (pt, spec) = match spec.trim().strip_suffix("pt") {
        Some(s) => (true, s),
        None => (false, spec.trim()),
    };
    let (w, h) = spec.split_once('x')?;
    if pt {
        let (w, h): (f64, f64) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
        ((1.0..=8192.0).contains(&w) && (1.0..=8192.0).contains(&h)).then_some(WindowSize::Points(w, h))
    } else {
        let (w, h): (u32, u32) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
        ((1..=16384).contains(&w) && (1..=16384).contains(&h)).then_some(WindowSize::Pixels(w, h))
    }
}

/// The window size asked for: `PK_WINDOW`, else `platform::set_window_size`, else a 6.1"
/// iPhone in landscape (852 x 393 points).
fn window_size() -> WindowSize {
    if let Some(spec) = crate::platform::engine_env("WINDOW") {
        match parse_window(&spec) {
            Some(s) => return s,
            None => eprintln!("[window] PK_WINDOW={spec}: expected WIDTHxHEIGHT (pixels) or WIDTHxHEIGHTpt (points)"),
        }
    }
    let (w, h) = crate::platform::window_size();
    WindowSize::Points(w as f64, h as f64)
}

/// Pixels per point of headless captures without `PK_DEVICE` (a Retina Mac).
const HEADLESS_PPP: f32 = 2.0;

/// `PK_HEADLESS=1` with `PK_CAPTURE`: no window, no display, no event loop. The game runs
/// `PK_CAPTURE_FRAME` frames (or `PK_CAPTURE_AT` seconds' worth) on the fixed 1/60 s clock,
/// every frame is drawn offscreen (`PK_HEADLESS=last`: only the captured one, faster, but
/// renderer read-backs such as `scene_drawn` then lag), and the last is written. The
/// drawable is `PK_DEVICE`'s, or `PK_WINDOW` (points at 2x, or pixels), as a window on a
/// Retina Mac would have, so the PNG matches a windowed capture.
fn run_headless<G: Game>(game: G) -> ! {
    let draw_all = crate::platform::engine_env("HEADLESS").as_deref() != Some("last");
    let mut core = headless_core(game);
    let frames = core.headless_frames();
    let (w, h) = core.gfx.as_ref().map_or((0, 0), |g| g.size());
    let shown = if frames == u64::MAX { "live".to_string() } else { frames.to_string() };
    println!("[capture] headless {w}x{h} ppp={} frames={shown} draw={}", core.ppp, if draw_all { "all" } else { "last" });
    core.run_headless(frames, draw_all)
}

/// `PK_DEVICE`, or the screen a recording in `PK_INPUT` was made on.
fn device_from_env() -> Option<Device> {
    let setup = crate::platform::replayed();
    let safe = crate::platform::engine_env("DEVICE_SAFE");
    let (spec, safe) = match crate::platform::engine_env("DEVICE") {
        Some(d) => (d, safe),
        None => (setup.and_then(|s| s.screen.clone())?, safe.or_else(|| setup.and_then(|s| s.safe.clone()))),
    };
    Some(parse_device(&spec, safe.as_deref()).unwrap_or_else(|e| {
        eprintln!("[device] {e}");
        std::process::exit(2);
    }))
}

/// A `Core` that draws offscreen, at the size the flags ask for.
pub(crate) fn headless_core<G: Game>(game: G) -> Core {
    let device = device_from_env();
    let (w, h, ppp) = match (device, window_size()) {
        (Some(d), _) => (d.w, d.h, d.ppp),
        (None, WindowSize::Pixels(w, h)) => (w, h, HEADLESS_PPP),
        (None, WindowSize::Points(w, h)) => ((w * HEADLESS_PPP as f64).round() as u32, (h * HEADLESS_PPP as f64).round() as u32, HEADLESS_PPP),
    };
    let mut core = Core::new(Box::new(game), ppp);
    if let Some(d) = device {
        let [l, t, r, b] = d.safe;
        core.safe = Insets { left: l * ppp, top: t * ppp, right: r * ppp, bottom: b * ppp };
    } else if crate::platform::engine_env("FAKE_NOTCH").is_some() {
        core.safe = Insets { left: 59.0 * ppp, top: 0.0, right: 59.0 * ppp, bottom: 21.0 * ppp };
    }
    core.gfx = Some(Renderer::offscreen(w, h));
    core
}

/// Frame rate while the window is covered, minimised or on another Space. The game keeps
/// running (slowly) instead of spinning a core: with the window hidden, presenting no longer
/// waits for the display, so an unpaced host draws as fast as it can (100% of a core).
const COVERED_FPS: u32 = 10;

struct Host {
    core: Core,
    title: String,
    window: Option<Arc<Window>>,
    /// Cursor in drawable pixels.
    mouse: V2,
    mouse_down: bool,
    mods: ModifiersState,
    /// `PK_DEVICE` emulation: the drawable keeps the device's size whatever the window's.
    device: Option<Device>,
    /// Window size in physical pixels, to map the cursor onto an emulated drawable.
    window_px: (u32, u32),
    capture_isolated: bool,
    /// macOS reports the window covered (`WindowEvent::Occluded`).
    occluded: bool,
    /// When the next frame is due, if frames are paced by a timer instead of the display.
    next_frame: Option<Instant>,
    /// `PK_CAPTURE` runs draw every frame, as before.
    capturing: bool,
    /// `PK_BENCH`: draw from the event loop as fast as possible. macOS delivers
    /// `RedrawRequested` at the display's refresh rate, which would cap the measurement.
    benching: bool,
}

/// Explicit automated macOS QA only.
/// Physical input is ignored only when a capture explicitly opts in.
fn isolated_capture() -> bool {
    cfg!(target_os = "macos")
        && crate::platform::engine_env("CAPTURE").is_some()
        && (crate::platform::engine_env("CAPTURE_FRAME").is_some()
            || crate::platform::engine_env("CAPTURE_AT").is_some())
        && crate::platform::engine_env("CAPTURE_ISOLATE")
            .as_deref() == Some("1")
}

fn map_key(k: KeyCode) -> Option<Key> {
    Some(match k {
        KeyCode::Space => Key::Space,
        KeyCode::Escape => Key::Escape,
        KeyCode::Enter => Key::Enter,
        KeyCode::Digit1 => Key::Digit1,
        KeyCode::Digit2 => Key::Digit2,
        KeyCode::Digit3 => Key::Digit3,
        KeyCode::KeyA => Key::A,
        KeyCode::KeyB => Key::B,
        KeyCode::KeyH => Key::H,
        KeyCode::KeyP => Key::P,
        KeyCode::KeyR => Key::R,
        KeyCode::F3 => Key::F3,
        _ => return None,
    })
}

/// Physical key to `input::KeyCode` (US layout positions).
fn map_code(k: KeyCode) -> Option<K> {
    Some(match k {
        KeyCode::KeyA => K::A, KeyCode::KeyB => K::B, KeyCode::KeyC => K::C, KeyCode::KeyD => K::D,
        KeyCode::KeyE => K::E, KeyCode::KeyF => K::F, KeyCode::KeyG => K::G, KeyCode::KeyH => K::H,
        KeyCode::KeyI => K::I, KeyCode::KeyJ => K::J, KeyCode::KeyK => K::K, KeyCode::KeyL => K::L,
        KeyCode::KeyM => K::M, KeyCode::KeyN => K::N, KeyCode::KeyO => K::O, KeyCode::KeyP => K::P,
        KeyCode::KeyQ => K::Q, KeyCode::KeyR => K::R, KeyCode::KeyS => K::S, KeyCode::KeyT => K::T,
        KeyCode::KeyU => K::U, KeyCode::KeyV => K::V, KeyCode::KeyW => K::W, KeyCode::KeyX => K::X,
        KeyCode::KeyY => K::Y, KeyCode::KeyZ => K::Z,
        KeyCode::Digit0 | KeyCode::Numpad0 => K::Digit0, KeyCode::Digit1 | KeyCode::Numpad1 => K::Digit1,
        KeyCode::Digit2 | KeyCode::Numpad2 => K::Digit2, KeyCode::Digit3 | KeyCode::Numpad3 => K::Digit3,
        KeyCode::Digit4 | KeyCode::Numpad4 => K::Digit4, KeyCode::Digit5 | KeyCode::Numpad5 => K::Digit5,
        KeyCode::Digit6 | KeyCode::Numpad6 => K::Digit6, KeyCode::Digit7 | KeyCode::Numpad7 => K::Digit7,
        KeyCode::Digit8 | KeyCode::Numpad8 => K::Digit8, KeyCode::Digit9 | KeyCode::Numpad9 => K::Digit9,
        KeyCode::ArrowLeft => K::Left, KeyCode::ArrowRight => K::Right, KeyCode::ArrowUp => K::Up, KeyCode::ArrowDown => K::Down,
        KeyCode::Space => K::Space, KeyCode::Enter => K::Enter, KeyCode::Escape => K::Escape, KeyCode::Tab => K::Tab,
        KeyCode::Backspace => K::Backspace, KeyCode::Delete => K::Delete, KeyCode::Home => K::Home, KeyCode::End => K::End,
        KeyCode::PageUp => K::PageUp, KeyCode::PageDown => K::PageDown,
        KeyCode::Minus => K::Minus, KeyCode::Equal => K::Equal, KeyCode::Comma => K::Comma, KeyCode::Period => K::Period,
        KeyCode::Slash => K::Slash, KeyCode::Backslash => K::Backslash, KeyCode::Semicolon => K::Semicolon,
        KeyCode::Quote => K::Quote, KeyCode::Backquote => K::Backquote,
        KeyCode::BracketLeft => K::BracketLeft, KeyCode::BracketRight => K::BracketRight,
        KeyCode::NumpadAdd => K::NumpadAdd, KeyCode::NumpadSubtract => K::NumpadSubtract, KeyCode::NumpadEnter => K::NumpadEnter,
        KeyCode::F1 => K::F1, KeyCode::F2 => K::F2, KeyCode::F3 => K::F3, KeyCode::F4 => K::F4,
        KeyCode::F5 => K::F5, KeyCode::F6 => K::F6, KeyCode::F7 => K::F7, KeyCode::F8 => K::F8,
        KeyCode::F9 => K::F9, KeyCode::F10 => K::F10, KeyCode::F11 => K::F11, KeyCode::F12 => K::F12,
        KeyCode::ShiftLeft | KeyCode::ShiftRight => K::Shift,
        KeyCode::ControlLeft | KeyCode::ControlRight => K::Control,
        KeyCode::AltLeft | KeyCode::AltRight => K::Alt,
        KeyCode::SuperLeft | KeyCode::SuperRight => K::Super,
        _ => return None,
    })
}

impl Host {
    /// Window pixels to drawable pixels (they differ only under `PK_DEVICE`).
    fn to_drawable(&self, x: f64, y: f64) -> V2 {
        match self.device {
            Some(d) if self.window_px.0 > 0 && self.window_px.1 > 0 => V2::new(
                (x * d.w as f64 / self.window_px.0 as f64) as f32,
                (y * d.h as f64 / self.window_px.1 as f64) as f32,
            ),
            _ => V2::new(x as f32, y as f32),
        }
    }
}

impl ApplicationHandler for Host {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // Same point size as a 6.1" iPhone in landscape, or the emulated device's points
        // scaled down to fit a laptop screen.
        let attrs = Window::default_attributes().with_title(self.title.clone());
        // `PK_WINDOW=1920x1080` (physical pixels, for benchmarks) or `1180x545pt` (points),
        // else the game's `platform::set_window_size`, else 852 x 393 points.
        let attrs = match (self.device, window_size()) {
            (Some(d), _) => {
                let (pw, ph) = (d.w as f64 / d.ppp as f64, d.h as f64 / d.ppp as f64);
                let fit = (1280.0 / pw).min(800.0 / ph).min(1.0);
                attrs.with_inner_size(winit::dpi::LogicalSize::new(pw * fit, ph * fit))
            }
            (None, WindowSize::Pixels(w, h)) => attrs.with_inner_size(winit::dpi::PhysicalSize::new(w, h)),
            (None, WindowSize::Points(w, h)) => attrs.with_inner_size(winit::dpi::LogicalSize::new(w, h)),
        };
        let window = Arc::new(event_loop.create_window(attrs).expect("create window"));
        let size = window.inner_size();
        self.window_px = (size.width, size.height);
        let (dw, dh) = self.device.map_or((size.width, size.height), |d| (d.w, d.h));
        let w2 = window.clone();
        self.core.gfx = Some(Renderer::new(move |inst| inst.create_surface(w2).expect("surface"), dw, dh));
        let s = self.device.map_or(window.scale_factor() as f32, |d| d.ppp);
        self.core.ppp = s;
        self.core.gestures = crate::input::GestureRecognizer::new(s);
        if let Some(d) = self.device {
            let [l, t, r, b] = d.safe;
            self.core.safe = Insets { left: l * s, top: t * s, right: r * s, bottom: b * s };
            println!("[device] drawable={}x{} ppp={} safe={:?} window={}x{}", d.w, d.h, d.ppp, d.safe, size.width, size.height);
        } else if crate::platform::engine_env("FAKE_NOTCH").is_some() {
            // Emulate iPhone landscape safe area for layout testing.
            self.core.safe = Insets { left: 59.0 * s, top: 0.0, right: 59.0 * s, bottom: 21.0 * s };
        }
        self.core.reset_clock();
        window.request_redraw();
        self.window = Some(window);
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
            self.core.hover = None;
            self.core.tick();
            event_loop.set_control_flow(ControlFlow::Poll);
            return;
        }
        match self.next_frame {
            Some(t) if t > Instant::now() => event_loop.set_control_flow(ControlFlow::WaitUntil(t)),
            Some(_) => {
                self.next_frame = None;
                event_loop.set_control_flow(ControlFlow::Wait);
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // Drop physical game input at the desktop boundary only.
        // Session::run_script still produces intentional QA gestures.
        if self.capture_isolated {
            match &event {
                WindowEvent::Touch(_)
                | WindowEvent::ModifiersChanged(_)
                | WindowEvent::CursorMoved { .. }
                | WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::PinchGesture { .. }
                | WindowEvent::RotationGesture { .. }
                | WindowEvent::KeyboardInput { .. } => return,

                WindowEvent::CloseRequested => {
                    // An explicit window close remains an operator abort.
                    // Never autosave a synthetic capture session here.
                    eprintln!(
                        "[capture] abort reason=close_requested"
                    );
                    event_loop.exit();
                    return;
                }

                WindowEvent::Destroyed => {
                    eprintln!(
                        "[capture] abort reason=window_destroyed"
                    );
                    event_loop.exit();
                    return;
                }

                WindowEvent::Focused(focused) => {
                    println!(
                        "[capture] focus active={}",
                        focused,
                    );
                }

                _ => {}
            }
        }

        let g = &mut self.core.gestures;
        match event {
            WindowEvent::CloseRequested => {
                self.core.suspend();
                event_loop.exit();
            }
            WindowEvent::Resized(s) => {
                self.window_px = (s.width, s.height);
                // Under PK_DEVICE the drawable keeps the device's size (configuring again
                // resets the layer's drawable, which AppKit may have changed with the window).
                let (w, h) = self.device.map_or((s.width, s.height), |d| (d.w, d.h));
                if let Some(gfx) = self.core.gfx.as_mut() {
                    gfx.resize(w, h);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if self.device.is_none() {
                    let s = scale_factor as f32;
                    if self.core.ppp > 0.0 {
                        // In pixels: the same distance in points on the new display.
                        self.core.gestures.slop *= s / self.core.ppp;
                    }
                    self.core.ppp = s;
                }
            }
            WindowEvent::Focused(false) => self.core.keyboard.release_all(),
            WindowEvent::CursorLeft { .. } => self.core.mouse.pos = None,
            WindowEvent::RedrawRequested if self.benching => {}
            WindowEvent::RedrawRequested => {
                // Nothing is under the cursor while it's outside the window.
                self.core.hover = self.core.mouse.pos.filter(|_| !self.capture_isolated && !self.mouse_down);
                let start = Instant::now();
                self.core.tick();
                // Full rate: the display paces presentation (Fifo). Below it (menus at 30 fps,
                // a covered window), wait for a timer in `about_to_wait`.
                let fps = if self.occluded && !self.capturing { COVERED_FPS } else { crate::platform::preferred_fps() };
                if fps >= 60 || self.capturing {
                    self.next_frame = None;
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                } else {
                    self.next_frame = Some(start + Duration::from_secs_f64(1.0 / fps as f64));
                }
            }
            WindowEvent::Occluded(covered) => {
                self.occluded = covered;
                // Back in view: draw now rather than at the covered rate's next tick.
                if !covered {
                    self.next_frame = None;
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                }
            }
            WindowEvent::Touch(t) => {
                let p = V2::new(t.location.x as f32, t.location.y as f32);
                match t.phase {
                    TouchPhase::Started => g.touch_down(t.id, p),
                    TouchPhase::Moved => g.touch_move(t.id, p),
                    TouchPhase::Ended => g.touch_up(t.id, p, false),
                    TouchPhase::Cancelled => g.touch_up(t.id, p, true),
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                self.mods = m.state();
                let km = &mut self.core.keyboard.mods;
                km.shift = self.mods.shift_key();
                km.ctrl = self.mods.control_key();
                km.alt = self.mods.alt_key();
                km.cmd = self.mods.super_key();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = self.to_drawable(position.x, position.y);
                let m = &mut self.core.mouse;
                if m.right {
                    if let Some(old) = m.pos {
                        m.right_drag += p - old;
                    }
                }
                m.pos = Some(p);
                self.mouse = p;
                if self.mouse_down {
                    self.core.gestures.touch_move(MOUSE_ID, p);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let down = state == ElementState::Pressed;
                let m = &mut self.core.mouse;
                match button {
                    MouseButton::Left => {
                        m.left = down;
                        self.mouse_down = down;
                        if !down {
                            g.touch_up(MOUSE_ID, self.mouse, false);
                        } else if self.mods.shift_key() {
                            g.touch_down_long(MOUSE_ID, self.mouse);
                        } else {
                            g.touch_down(MOUSE_ID, self.mouse);
                        }
                    }
                    MouseButton::Right => {
                        m.right = down;
                        if down {
                            m.right_pressed = true;
                        } else {
                            m.right_released = true;
                        }
                    }
                    MouseButton::Middle => m.middle = down,
                    _ => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let ppp = self.core.ppp;
                let (wheel, s) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (V2::new(x, y) * (WHEEL_LINE_PT * ppp), 1.12f32.powf(y)),
                    MouseScrollDelta::PixelDelta(p) => {
                        let d = self.to_drawable(p.x, p.y);
                        (d, (p.y as f32 * 0.004).exp())
                    }
                };
                self.core.mouse.wheel += wheel;
                if self.mods.alt_key() {
                    // Alt+scroll: twist, 15 degrees a wheel line.
                    self.core.gestures.twist_by(wheel.y / (WHEEL_LINE_PT * ppp) * 15f32.to_radians());
                } else {
                    self.core.gestures.wheel(self.mouse, s);
                }
            }
            WindowEvent::PinchGesture { delta, .. } if delta.is_finite() => {
                g.wheel(self.mouse, (1.0 + delta as f32).max(0.1));
            }
            WindowEvent::RotationGesture { delta, .. } if delta.is_finite() => {
                // winit: degrees, counter-clockwise positive, as `Ctx::twist`.
                g.twist_by(delta.to_radians());
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let down = event.state == ElementState::Pressed;
                if let PhysicalKey::Code(code) = event.physical_key {
                    if down && !event.repeat {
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
                        // Typed characters only; Cmd shortcuts are not text.
                        if !self.mods.super_key() {
                            self.core.keyboard.text.extend(t.chars().filter(|c| !c.is_control()));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn run<G: Game>(title: &str, game: G) {
    if crate::platform::engine_env("HEADLESS").is_some() {
        if crate::platform::engine_env("CAPTURE").is_none() && crate::platform::engine_env("CONTROL").is_none() {
            eprintln!("[capture] {0}_HEADLESS needs {0}_CAPTURE=path.png or {0}_CONTROL=stdin", crate::platform::config().env_prefix);
            std::process::exit(2);
        }
        run_headless(game);
    }
    let event_loop = EventLoop::new().expect("event loop");
    event_loop.set_control_flow(ControlFlow::Wait);
    let capture_isolated = isolated_capture();

    if capture_isolated {
        println!("[capture] isolated");
    }

    let device = device_from_env();
    let mut host = Host {
        core: Core::new(Box::new(game), device.map_or(2.0, |d| d.ppp)),
        title: title.to_string(),
        window: None,
        mouse: V2::default(),
        mouse_down: false,
        mods: ModifiersState::empty(),
        device,
        window_px: (0, 0),
        capture_isolated,
        occluded: false,
        next_frame: None,
        capturing: crate::platform::engine_env("CAPTURE").is_some(),
        benching: crate::platform::engine_env("BENCH").is_some(),
    };

    event_loop.run_app(&mut host).expect("run app");

    if capture_isolated {
        // Successful capture exits from Core::capture_if_due.
        // A returned event loop therefore did not complete its contract.
        eprintln!("[capture] abort reason=event_loop_returned");
        std::process::exit(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_spec_parses() {
        assert_eq!(parse_window("1920x1080"), Some(WindowSize::Pixels(1920, 1080)));
        assert_eq!(parse_window("1180x545pt"), Some(WindowSize::Points(1180.0, 545.0)));
        assert_eq!(parse_window(" 512.5x300pt "), Some(WindowSize::Points(512.5, 300.0)));
        for bad in ["", "1920", "0x10", "10x0pt", "axb", "99999x10"] {
            assert_eq!(parse_window(bad), None, "{bad}");
        }
    }

    #[test]
    fn device_spec_parses() {
        let d = parse_device("2622x1206@3", Some("62, 0, 62, 21")).unwrap();
        assert_eq!(d, Device { w: 2622, h: 1206, ppp: 3.0, safe: [62.0, 0.0, 62.0, 21.0] });
        assert_eq!(parse_device("2732x2048@2", None).unwrap().safe, [0.0; 4]);
        assert!(parse_device("2622x1206", None).is_err());
        assert!(parse_device("0x10@2", None).is_err());
        assert!(parse_device("10x10@2", Some("1,2,3")).is_err());
    }
}
