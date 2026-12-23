//! macOS dev host (winit). The mouse emulates one finger (shift+drag =
//! long-press drag), the scroll wheel emulates pinch. iOS uses `ios.rs`.

use crate::core::{Core, Game, Insets, Key};
use crate::gfx::Renderer;
use crate::input::V2;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, StartCause, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Window, WindowId};

const MOUSE_ID: u64 = u64::MAX;
/// Frame rate while the window is covered, minimised or on another Space. The game keeps
/// running (slowly) instead of spinning a core: with the window hidden, presenting no longer
/// waits for the display, so an unpaced host draws as fast as it can (100% of a core).
const COVERED_FPS: u32 = 10;

struct Host {
    core: Core,
    title: String,
    window: Option<Arc<Window>>,
    mouse: V2,
    mouse_down: bool,
    mods: ModifiersState,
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

impl ApplicationHandler for Host {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // Same point size as a 6.1" iPhone in landscape.
        let attrs = Window::default_attributes().with_title(self.title.clone());
        // `PK_WINDOW=1920x1080`: that many physical pixels (benchmarks against other engines).
        let fixed = crate::platform::engine_env("WINDOW").and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?))
        });
        let attrs = match fixed {
            Some((w, h)) => attrs.with_inner_size(winit::dpi::PhysicalSize::new(w, h)),
            None => attrs.with_inner_size(winit::dpi::LogicalSize::new(852.0, 393.0)),
        };
        let window = Arc::new(event_loop.create_window(attrs).expect("create window"));
        let size = window.inner_size();
        let w2 = window.clone();
        self.core.gfx = Some(Renderer::new(move |inst| inst.create_surface(w2).expect("surface"), size.width, size.height));
        let s = window.scale_factor() as f32;
        self.core.ppp = s;
        self.core.gestures = crate::input::GestureRecognizer::new(s);
        if crate::platform::engine_env("FAKE_NOTCH").is_some() {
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
                if let Some(gfx) = self.core.gfx.as_mut() {
                    gfx.resize(s.width, s.height);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => self.core.ppp = scale_factor as f32,
            WindowEvent::RedrawRequested if self.benching => {}
            WindowEvent::RedrawRequested => {
                self.core.hover = if self.capture_isolated || self.mouse_down {
                    None
                } else {
                    Some(self.mouse)
                };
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
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = V2::new(position.x as f32, position.y as f32);
                if self.mouse_down {
                    g.touch_move(MOUSE_ID, self.mouse);
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => match state {
                ElementState::Pressed => {
                    self.mouse_down = true;
                    if self.mods.shift_key() {
                        g.touch_down_long(MOUSE_ID, self.mouse);
                    } else {
                        g.touch_down(MOUSE_ID, self.mouse);
                    }
                }
                ElementState::Released => {
                    self.mouse_down = false;
                    g.touch_up(MOUSE_ID, self.mouse, false);
                }
            },
            WindowEvent::MouseWheel { delta, .. } => {
                let s = match delta {
                    MouseScrollDelta::LineDelta(_, y) => 1.12f32.powf(y),
                    MouseScrollDelta::PixelDelta(p) => (p.y as f32 * 0.004).exp(),
                };
                g.wheel(self.mouse, s);
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat => {
                    if let PhysicalKey::Code(code) = event.physical_key {
                        if let Some(k) = map_key(code) {
                            self.core.keys.push(k);
                        }
                    }
                }
            _ => {}
        }
    }
}

pub fn run<G: Game>(title: &str, game: G) {
    let event_loop = EventLoop::new().expect("event loop");
    event_loop.set_control_flow(ControlFlow::Wait);
    let capture_isolated = isolated_capture();

    if capture_isolated {
        println!("[capture] isolated");
    }

    let mut host = Host {
        core: Core::new(Box::new(game), 2.0),
        title: title.to_string(),
        window: None,
        mouse: V2::default(),
        mouse_down: false,
        mods: ModifiersState::empty(),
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
