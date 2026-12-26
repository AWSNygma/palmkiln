//! Touch gesture recognizer. Turns raw touches into the small vocabulary an RTS
//! needs on a phone:
//!
//! | Gesture                 | Typical use                         |
//! |-------------------------|-------------------------------------|
//! | Tap / DoubleTap         | select, command, press buttons      |
//! | Drag (one finger)       | pan camera, drag build ghost        |
//! | LongPress, then drag    | box-select units                    |
//! | Pinch (two fingers)     | zoom + pan                          |
//! | Twist (two fingers)     | rotate (`twist`, read through `Ctx::twist`) |
//!
//! Positions are physical pixels, matching the UI camera.
//!
//! The Mac host also fills a [`Keyboard`] and a [`Mouse`] (`Ctx::keyboard`, `Ctx::mouse`).

use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct V2 {
    pub x: f32,
    pub y: f32,
}

impl V2 {
    pub const fn new(x: f32, y: f32) -> V2 {
        V2 { x, y }
    }
    pub fn dist(self, o: V2) -> f32 {
        ((self.x - o.x).powi(2) + (self.y - o.y).powi(2)).sqrt()
    }
}

impl std::ops::Sub for V2 {
    type Output = V2;
    fn sub(self, o: V2) -> V2 {
        V2::new(self.x - o.x, self.y - o.y)
    }
}
impl std::ops::Add for V2 {
    type Output = V2;
    fn add(self, o: V2) -> V2 {
        V2::new(self.x + o.x, self.y + o.y)
    }
}
impl std::ops::Mul<f32> for V2 {
    type Output = V2;
    fn mul(self, s: f32) -> V2 {
        V2::new(self.x * s, self.y * s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gesture {
    /// A finger went down (first finger only). Useful for button press feedback.
    Down { pos: V2 },
    Tap { pos: V2 },
    /// Second tap of a double-tap (a Tap is also delivered for the first one).
    DoubleTap { pos: V2 },
    /// Finger held still past the threshold.
    LongPress { pos: V2 },
    /// Long press released without dragging.
    LongPressEnd { pos: V2 },
    DragStart { start: V2, pos: V2, long: bool },
    Drag { pos: V2, delta: V2, long: bool },
    DragEnd { pos: V2, long: bool },
    /// Incremental pinch: multiply zoom by `scale`, pan by `pan`, about `center`.
    Pinch { center: V2, scale: f32, pan: V2 },
    PinchEnd,
    /// Current single-finger gesture was interrupted (e.g. a second finger).
    Cancel,
}

#[derive(Clone, Copy, Debug)]
enum State {
    Idle,
    Pending { id: u64, start: V2, t0: f64 },
    LongHeld { id: u64, start: V2 },
    Dragging { id: u64, last: V2, long: bool },
    /// `angle`: direction from finger `a` to `b` (radians, y down), for the twist.
    Pinching { a: u64, b: u64, center: V2, dist: f32, angle: f32 },
    WaitAllUp,
}

/// One raw input the hosts send, as `PK_RECORD` writes it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Raw {
    Down(u64, V2),
    /// Down and held at once (shift-click on the Mac).
    DownLong(u64, V2),
    Move(u64, V2),
    Up(u64, V2),
    Cancel(u64, V2),
    Wheel(V2, f32),
    Twist(f32),
}

pub struct GestureRecognizer {
    /// While recording: input waits here for the frame it will be written under, so a replay
    /// sees it at the same time to the tick.
    queue: Option<Vec<Raw>>,
    touches: Vec<(u64, V2)>,
    state: State,
    last_tap: Option<(f64, V2)>,
    pub out: Vec<Gesture>,
    /// Real time starts here; see `set_clock`.
    epoch: Instant,
    /// Seconds set by the host on a fixed clock (captures, input scripts), so long presses
    /// and double taps depend on frames, not on how fast the machine runs them.
    clock: Option<f64>,
    /// Two-finger rotation since the last frame in radians, counter-clockwise on screen
    /// positive. A separate value rather than a `Gesture` variant so that games matching
    /// every `Gesture` keep compiling. `Core` moves it into `Ctx::twist` each frame.
    pub twist: f32,
    /// Movement threshold in pixels before a touch becomes a drag.
    pub slop: f32,
    pub long_press_secs: f32,
    pub double_tap_secs: f32,
}

impl GestureRecognizer {
    pub fn new(pixels_per_point: f32) -> Self {
        GestureRecognizer {
            queue: None,
            touches: Vec::new(),
            state: State::Idle,
            last_tap: None,
            out: Vec::new(),
            epoch: Instant::now(),
            clock: None,
            twist: 0.0,
            slop: 10.0 * pixels_per_point,
            long_press_secs: 0.35,
            double_tap_secs: 0.3,
        }
    }

    /// Use `secs` as the time from now on (a fixed clock), or real time again (`None`).
    pub fn set_clock(&mut self, secs: Option<f64>) {
        self.clock = secs;
    }

    fn now(&self) -> f64 {
        self.clock.unwrap_or_else(|| self.epoch.elapsed().as_secs_f64())
    }

    fn pos(&self, id: u64) -> Option<V2> {
        self.touches.iter().find(|t| t.0 == id).map(|t| t.1)
    }

    /// Hold input back (`Some`) or take it as it comes; returns what was waiting.
    pub(crate) fn hold(&mut self, on: bool) -> Vec<Raw> {
        std::mem::replace(&mut self.queue, on.then(Vec::new)).unwrap_or_default()
    }

    pub(crate) fn feed(&mut self, r: Raw) {
        match r {
            Raw::Down(id, p) => self.touch_down(id, p),
            Raw::DownLong(id, p) => self.touch_down_long(id, p),
            Raw::Move(id, p) => self.touch_move(id, p),
            Raw::Up(id, p) => self.touch_up(id, p, false),
            Raw::Cancel(id, p) => self.touch_up(id, p, true),
            Raw::Wheel(at, scale) => self.wheel(at, scale),
            Raw::Twist(a) => self.twist_by(a),
        }
    }

    fn held_back(&mut self, r: Raw) -> bool {
        self.queue.as_mut().map(|q| q.push(r)).is_some()
    }

    pub fn touch_down(&mut self, id: u64, p: V2) {
        if self.held_back(Raw::Down(id, p)) {
            return;
        }
        self.touches.retain(|t| t.0 != id);
        self.touches.push((id, p));
        match self.state {
            State::Idle => {
                self.state = State::Pending { id, start: p, t0: self.now() };
                self.out.push(Gesture::Down { pos: p });
            }
            State::Pending { id: first, .. } | State::LongHeld { id: first, .. } | State::Dragging { id: first, .. } => {
                if matches!(self.state, State::Dragging { .. } | State::LongHeld { .. }) {
                    self.out.push(Gesture::Cancel);
                }
                let a = self.pos(first).unwrap_or(p);
                self.state = State::Pinching { a: first, b: id, center: (a + p) * 0.5, dist: a.dist(p).max(1.0), angle: angle(a, p) };
            }
            State::Pinching { .. } | State::WaitAllUp => {}
        }
    }

    /// Begin directly in "long held" mode (desktop: shift+click to box select).
    pub fn touch_down_long(&mut self, id: u64, p: V2) {
        if self.held_back(Raw::DownLong(id, p)) {
            return;
        }
        self.touches.retain(|t| t.0 != id);
        self.touches.push((id, p));
        if let State::Idle = self.state {
            self.out.push(Gesture::Down { pos: p });
            self.out.push(Gesture::LongPress { pos: p });
            self.state = State::LongHeld { id, start: p };
        }
    }

    pub fn touch_move(&mut self, id: u64, p: V2) {
        if self.held_back(Raw::Move(id, p)) {
            return;
        }
        let Some(t) = self.touches.iter_mut().find(|t| t.0 == id) else { return };
        t.1 = p;
        match self.state {
            State::Pending { id: tid, start, .. } if tid == id => {
                if start.dist(p) > self.slop {
                    self.out.push(Gesture::DragStart { start, pos: p, long: false });
                    self.out.push(Gesture::Drag { pos: p, delta: p - start, long: false });
                    self.state = State::Dragging { id, last: p, long: false };
                }
            }
            State::LongHeld { id: tid, start } if tid == id => {
                if start.dist(p) > self.slop {
                    self.out.push(Gesture::DragStart { start, pos: p, long: true });
                    self.out.push(Gesture::Drag { pos: p, delta: p - start, long: true });
                    self.state = State::Dragging { id, last: p, long: true };
                }
            }
            State::Dragging { id: tid, last, long } if tid == id => {
                self.out.push(Gesture::Drag { pos: p, delta: p - last, long });
                self.state = State::Dragging { id, last: p, long };
            }
            State::Pinching { a, b, center, dist, angle: old } if a == id || b == id => {
                let (Some(pa), Some(pb)) = (self.pos(a), self.pos(b)) else { return };
                let c = (pa + pb) * 0.5;
                let d = pa.dist(pb).max(1.0);
                self.out.push(Gesture::Pinch { center: c, scale: d / dist, pan: c - center });
                // Fingers closer than the slop give a noisy angle; hold it until they separate.
                let new = if d > self.slop { angle(pa, pb) } else { old };
                // y is down, so a clockwise-looking turn increases atan2: negate for CCW positive.
                self.twist -= wrap_angle(new - old);
                self.state = State::Pinching { a, b, center: c, dist: d, angle: new };
            }
            _ => {}
        }
    }

    pub fn touch_up(&mut self, id: u64, p: V2, cancelled: bool) {
        if self.held_back(if cancelled { Raw::Cancel(id, p) } else { Raw::Up(id, p) }) {
            return;
        }
        self.touches.retain(|t| t.0 != id);
        match self.state {
            State::Pending { id: tid, .. } if tid == id => {
                if cancelled {
                    self.out.push(Gesture::Cancel);
                } else {
                    let now = self.now();
                    self.out.push(Gesture::Tap { pos: p });
                    if let Some((t, lp)) = self.last_tap {
                        if ((now - t) as f32) < self.double_tap_secs && lp.dist(p) < self.slop * 3.0 {
                            self.out.push(Gesture::DoubleTap { pos: p });
                            self.last_tap = None;
                        } else {
                            self.last_tap = Some((now, p));
                        }
                    } else {
                        self.last_tap = Some((now, p));
                    }
                }
                self.state = State::Idle;
            }
            State::LongHeld { id: tid, .. } if tid == id => {
                self.out.push(if cancelled { Gesture::Cancel } else { Gesture::LongPressEnd { pos: p } });
                self.state = State::Idle;
            }
            State::Dragging { id: tid, long, .. } if tid == id => {
                self.out.push(if cancelled { Gesture::Cancel } else { Gesture::DragEnd { pos: p, long } });
                self.state = State::Idle;
            }
            State::Pinching { a, b, .. } if a == id || b == id => {
                self.out.push(Gesture::PinchEnd);
                self.state = if self.touches.is_empty() { State::Idle } else { State::WaitAllUp };
            }
            State::WaitAllUp if self.touches.is_empty() => self.state = State::Idle,
            _ => {}
        }
        if self.touches.is_empty() && !matches!(self.state, State::Idle) {
            self.state = State::Idle;
        }
    }

    /// Forget every finger down (the window they were on is gone); a gesture in progress ends
    /// with `Cancel`, a pinch with `PinchEnd`.
    pub fn reset(&mut self) {
        match self.state {
            State::Idle | State::WaitAllUp => {}
            State::Pinching { .. } => self.out.push(Gesture::PinchEnd),
            _ => self.out.push(Gesture::Cancel),
        }
        self.touches.clear();
        if let Some(q) = &mut self.queue {
            q.clear();
        }
        self.state = State::Idle;
    }

    /// Advance timers (long press). Call once per frame.
    pub fn update(&mut self) {
        if let State::Pending { id, start, t0 } = self.state {
            if (self.now() - t0) as f32 >= self.long_press_secs {
                self.out.push(Gesture::LongPress { pos: start });
                self.state = State::LongHeld { id, start };
            }
        }
    }

    /// Scroll-wheel zoom (desktop testing).
    pub fn wheel(&mut self, at: V2, scale: f32) {
        if self.held_back(Raw::Wheel(at, scale)) {
            return;
        }
        self.out.push(Gesture::Pinch { center: at, scale, pan: V2::default() });
        self.out.push(Gesture::PinchEnd);
    }

    /// Trackpad or Alt+wheel rotation on the Mac host (radians, counter-clockwise positive).
    pub fn twist_by(&mut self, radians: f32) {
        if self.held_back(Raw::Twist(radians)) {
            return;
        }
        self.twist += radians;
    }

    /// The twist since the last call, and reset it (`Core` calls this once per frame).
    pub fn take_twist(&mut self) -> f32 {
        std::mem::take(&mut self.twist)
    }

    /// Every finger down now, by touch id, in the order they went down (physical pixels).
    pub fn touches(&self) -> &[(u64, V2)] {
        &self.touches
    }

    pub fn active_touches(&self) -> usize {
        self.touches.len()
    }
}

fn angle(a: V2, b: V2) -> f32 {
    (b.y - a.y).atan2(b.x - a.x)
}

/// `a` wrapped into -pi..pi.
fn wrap_angle(a: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    a - TAU * ((a + PI) / TAU).floor()
}

// ---------------------------------------------------------------- keyboard and mouse

/// A key on a hardware keyboard (the Mac dev host). Physical positions on a US layout:
/// `Equal` is the `=`/`+` key, `Minus` the `-`/`_` key. Read typed characters, which follow
/// the layout and Shift, from `Keyboard::text`. New keys may be added in any release, so a
/// `match` needs a `_` arm.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum KeyCode {
    A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    Left, Right, Up, Down,
    Space, Enter, Escape, Tab, Backspace, Delete, Home, End, PageUp, PageDown,
    Minus, Equal, Comma, Period, Slash, Backslash, Semicolon, Quote, Backquote, BracketLeft, BracketRight,
    NumpadAdd, NumpadSubtract, NumpadEnter,
    F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
    Shift, Control, Alt, Super,
}

impl KeyCode {
    /// The key with this name, as written in the enum, in any case (`"Space"`, `"left"`,
    /// `"f3"`), or a single letter or digit (`"w"`, `"3"`). For input scripts.
    pub fn from_name(name: &str) -> Option<KeyCode> {
        use KeyCode::*;
        let n = name.trim();
        let mut chars = n.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if let Some(k) = Self::from_char(c) {
                return Some(k);
            }
        }
        Some(match n.to_ascii_lowercase().as_str() {
            "a" => A,
            "b" => B,
            "c" => C,
            "d" => D,
            "e" => E,
            "f" => F,
            "g" => G,
            "h" => H,
            "i" => I,
            "j" => J,
            "k" => K,
            "l" => L,
            "m" => M,
            "n" => N,
            "o" => O,
            "p" => P,
            "q" => Q,
            "r" => R,
            "s" => S,
            "t" => T,
            "u" => U,
            "v" => V,
            "w" => W,
            "x" => X,
            "y" => Y,
            "z" => Z,
            "digit0" => Digit0,
            "digit1" => Digit1,
            "digit2" => Digit2,
            "digit3" => Digit3,
            "digit4" => Digit4,
            "digit5" => Digit5,
            "digit6" => Digit6,
            "digit7" => Digit7,
            "digit8" => Digit8,
            "digit9" => Digit9,
            "left" => Left,
            "right" => Right,
            "up" => Up,
            "down" => Down,
            "space" => Space,
            "enter" => Enter,
            "escape" => Escape,
            "tab" => Tab,
            "backspace" => Backspace,
            "delete" => Delete,
            "home" => Home,
            "end" => End,
            "pageup" => PageUp,
            "pagedown" => PageDown,
            "minus" => Minus,
            "equal" => Equal,
            "comma" => Comma,
            "period" => Period,
            "slash" => Slash,
            "backslash" => Backslash,
            "semicolon" => Semicolon,
            "quote" => Quote,
            "backquote" => Backquote,
            "bracketleft" => BracketLeft,
            "bracketright" => BracketRight,
            "numpadadd" => NumpadAdd,
            "numpadsubtract" => NumpadSubtract,
            "numpadenter" => NumpadEnter,
            "f1" => F1,
            "f2" => F2,
            "f3" => F3,
            "f4" => F4,
            "f5" => F5,
            "f6" => F6,
            "f7" => F7,
            "f8" => F8,
            "f9" => F9,
            "f10" => F10,
            "f11" => F11,
            "f12" => F12,
            "shift" => Shift,
            "control" => Control,
            "alt" => Alt,
            "super" => Super,
            "return" => Enter,
            "esc" => Escape,
            "ctrl" => Control,
            "cmd" | "command" => Super,
            "option" => Alt,
            _ => return None,
        })
    }

    /// The letter key for `'a'..='z'` or `'A'..='Z'`, the digit key for `'0'..='9'`.
    pub fn from_char(c: char) -> Option<KeyCode> {
        const LETTERS: [KeyCode; 26] = {
            use KeyCode::*;
            [A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z]
        };
        const DIGITS: [KeyCode; 10] = {
            use KeyCode::*;
            [Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9]
        };
        match c {
            'a'..='z' => Some(LETTERS[c as usize - 'a' as usize]),
            'A'..='Z' => Some(LETTERS[c as usize - 'A' as usize]),
            '0'..='9' => Some(DIGITS[c as usize - '0' as usize]),
            _ => None,
        }
    }
}

/// Modifier keys held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// Command on the Mac.
    pub cmd: bool,
}

/// One key press (or auto-repeat) this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyPress {
    pub code: KeyCode,
    /// Modifiers held when the key went down.
    pub mods: Mods,
    /// An auto-repeat of a held key.
    pub repeat: bool,
}

/// Keyboard state for a frame: presses since the last frame, keys held now, modifiers and
/// typed text, on the Mac and on iOS (hardware and on-screen keyboards). The older `Ctx::keys` (a fixed set of `Key`s) still works.
#[derive(Clone, Debug, Default)]
pub struct Keyboard {
    /// Presses and auto-repeats since the last frame, in order.
    pub presses: Vec<KeyPress>,
    /// Characters typed since the last frame (layout and Shift applied; no control characters).
    pub text: String,
    pub mods: Mods,
    held: [u64; 2],
}

impl Keyboard {
    /// `code` went down this frame (not counting auto-repeat).
    pub fn pressed(&self, code: KeyCode) -> bool {
        self.presses.iter().any(|p| p.code == code && !p.repeat)
    }

    /// `code` went down or auto-repeated this frame.
    pub fn pressed_or_repeated(&self, code: KeyCode) -> bool {
        self.presses.iter().any(|p| p.code == code)
    }

    /// `code` is held down now.
    pub fn held(&self, code: KeyCode) -> bool {
        let i = code as usize;
        self.held[i / 64] & (1 << (i % 64)) != 0
    }

    /// Record a key going down (`repeat`: auto-repeat) or up. Hosts call this.
    pub fn key(&mut self, code: KeyCode, down: bool, repeat: bool) {
        let i = code as usize;
        let bit = 1u64 << (i % 64);
        if down {
            self.held[i / 64] |= bit;
            self.presses.push(KeyPress { code, mods: self.mods, repeat });
        } else {
            self.held[i / 64] &= !bit;
        }
    }

    /// Forget held keys (the window lost focus, so their releases won't arrive).
    pub fn release_all(&mut self) {
        self.held = [0; 2];
        self.mods = Mods::default();
    }

    /// Start a new frame: drop this frame's presses and text, keep what is held.
    pub fn end_frame(&mut self) {
        self.presses.clear();
        self.text.clear();
    }
}

/// Mouse state for a frame on the Mac host (iOS: always the default). The left button is
/// also a finger for the gesture recognizer, and the wheel still zooms through
/// `Gesture::Pinch`; this is the raw input for games that want more.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mouse {
    /// Cursor position in drawable pixels, while it is over the window.
    pub pos: Option<V2>,
    /// Scroll since the last frame in drawable pixels, as winit reports it: positive values
    /// mean the content should move right and down. Wheel lines count as 40 points.
    pub wheel: V2,
    pub left: bool,
    pub right: bool,
    pub middle: bool,
    /// Right button went down or up this frame.
    pub right_pressed: bool,
    pub right_released: bool,
    /// Cursor movement while the right button is held, since the last frame (right-drag).
    pub right_drag: V2,
}

impl Mouse {
    /// Start a new frame: keep position and buttons, clear the per-frame values.
    pub fn end_frame(&mut self) {
        self.wheel = V2::default();
        self.right_pressed = false;
        self.right_released = false;
        self.right_drag = V2::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touches_list_every_finger_down() {
        let mut g = GestureRecognizer::new(1.0);
        g.touch_down(7, V2::new(10.0, 10.0));
        g.touch_down(9, V2::new(300.0, 40.0));
        g.touch_move(9, V2::new(310.0, 50.0));
        assert_eq!(g.touches(), &[(7, V2::new(10.0, 10.0)), (9, V2::new(310.0, 50.0))]);
        g.touch_up(7, V2::new(10.0, 10.0), false);
        assert_eq!(g.touches(), &[(9, V2::new(310.0, 50.0))]);
        g.touch_up(9, V2::new(310.0, 50.0), true);
        assert!(g.touches().is_empty());
    }

    #[test]
    fn tap() {
        let mut g = GestureRecognizer::new(1.0);
        g.touch_down(1, V2::new(10.0, 10.0));
        g.touch_up(1, V2::new(11.0, 10.0), false);
        assert!(g.out.iter().any(|e| matches!(e, Gesture::Tap { .. })));
    }

    #[test]
    fn drag() {
        let mut g = GestureRecognizer::new(1.0);
        g.touch_down(1, V2::new(10.0, 10.0));
        g.touch_move(1, V2::new(40.0, 10.0));
        g.touch_move(1, V2::new(50.0, 10.0));
        g.touch_up(1, V2::new(50.0, 10.0), false);
        assert!(matches!(g.out[1], Gesture::DragStart { long: false, .. }));
        assert!(matches!(g.out.last(), Some(Gesture::DragEnd { long: false, .. })));
    }

    #[test]
    fn pinch() {
        let mut g = GestureRecognizer::new(1.0);
        g.touch_down(1, V2::new(0.0, 0.0));
        g.touch_down(2, V2::new(100.0, 0.0));
        g.touch_move(2, V2::new(200.0, 0.0));
        let p = g.out.iter().find_map(|e| if let Gesture::Pinch { scale, .. } = e { Some(*scale) } else { None });
        assert!((p.unwrap() - 2.0).abs() < 1e-4);
        g.touch_up(2, V2::new(200.0, 0.0), false);
        g.touch_up(1, V2::new(0.0, 0.0), false);
        assert!(g.out.contains(&Gesture::PinchEnd));
    }

    #[test]
    fn twist_is_counter_clockwise_positive() {
        let mut g = GestureRecognizer::new(1.0);
        g.touch_down(1, V2::new(0.0, 0.0));
        g.touch_down(2, V2::new(100.0, 0.0));
        // Finger 2 moves up the screen (y down): a counter-clockwise turn of 45 degrees.
        g.touch_move(2, V2::new(100.0, -100.0));
        let t = g.take_twist();
        assert!((t - std::f32::consts::FRAC_PI_4).abs() < 1e-4, "{t}");
        assert_eq!(g.take_twist(), 0.0);
        // Across the -pi/pi seam: no jump of a full turn.
        g.touch_move(2, V2::new(-100.0, -1.0));
        g.touch_move(2, V2::new(-100.0, 1.0));
        let t = g.take_twist();
        assert!(t > 0.0 && t < std::f32::consts::PI, "{t}");
        // Pinch still reported as before.
        assert!(g.out.iter().any(|e| matches!(e, Gesture::Pinch { .. })));
    }

    #[test]
    fn keyboard_tracks_presses_and_held_keys() {
        let mut k = Keyboard::default();
        k.mods.shift = true;
        k.key(KeyCode::Equal, true, false);
        k.key(KeyCode::Right, true, false);
        k.key(KeyCode::Right, true, true);
        assert!(k.pressed(KeyCode::Equal) && k.presses[0].mods.shift);
        assert!(k.held(KeyCode::Right) && k.held(KeyCode::Equal) && !k.held(KeyCode::Left));
        k.end_frame();
        assert!(!k.pressed(KeyCode::Equal) && k.held(KeyCode::Equal));
        k.key(KeyCode::Equal, false, false);
        assert!(!k.held(KeyCode::Equal));
        // Codes past 64 use the second word.
        k.key(KeyCode::Super, true, false);
        assert!(k.held(KeyCode::Super));
        assert_eq!(KeyCode::from_char('q'), Some(KeyCode::Q));
        assert_eq!(KeyCode::from_char('7'), Some(KeyCode::Digit7));
    }
}
