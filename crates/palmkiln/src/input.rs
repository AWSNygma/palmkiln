//! Touch gesture recognizer. Turns raw touches into the small vocabulary an RTS
//! needs on a phone:
//!
//! | Gesture                 | Typical use                         |
//! |-------------------------|-------------------------------------|
//! | Tap / DoubleTap         | select, command, press buttons      |
//! | Drag (one finger)       | pan camera, drag build ghost        |
//! | LongPress, then drag    | box-select units                    |
//! | Pinch (two fingers)     | zoom + pan                          |
//!
//! Positions are physical pixels, matching the UI camera.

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
    Pending { id: u64, start: V2, t0: Instant },
    LongHeld { id: u64, start: V2 },
    Dragging { id: u64, last: V2, long: bool },
    Pinching { a: u64, b: u64, center: V2, dist: f32 },
    WaitAllUp,
}

pub struct GestureRecognizer {
    touches: Vec<(u64, V2)>,
    state: State,
    last_tap: Option<(Instant, V2)>,
    pub out: Vec<Gesture>,
    /// Movement threshold in pixels before a touch becomes a drag.
    pub slop: f32,
    pub long_press_secs: f32,
    pub double_tap_secs: f32,
}

impl GestureRecognizer {
    pub fn new(pixels_per_point: f32) -> Self {
        GestureRecognizer {
            touches: Vec::new(),
            state: State::Idle,
            last_tap: None,
            out: Vec::new(),
            slop: 10.0 * pixels_per_point,
            long_press_secs: 0.35,
            double_tap_secs: 0.3,
        }
    }

    fn pos(&self, id: u64) -> Option<V2> {
        self.touches.iter().find(|t| t.0 == id).map(|t| t.1)
    }

    pub fn touch_down(&mut self, id: u64, p: V2) {
        self.touches.retain(|t| t.0 != id);
        self.touches.push((id, p));
        match self.state {
            State::Idle => {
                self.state = State::Pending { id, start: p, t0: Instant::now() };
                self.out.push(Gesture::Down { pos: p });
            }
            State::Pending { id: first, .. } | State::LongHeld { id: first, .. } | State::Dragging { id: first, .. } => {
                if matches!(self.state, State::Dragging { .. } | State::LongHeld { .. }) {
                    self.out.push(Gesture::Cancel);
                }
                let a = self.pos(first).unwrap_or(p);
                self.state = State::Pinching { a: first, b: id, center: (a + p) * 0.5, dist: a.dist(p).max(1.0) };
            }
            State::Pinching { .. } | State::WaitAllUp => {}
        }
    }

    /// Begin directly in "long held" mode (desktop: shift+click to box select).
    pub fn touch_down_long(&mut self, id: u64, p: V2) {
        self.touches.retain(|t| t.0 != id);
        self.touches.push((id, p));
        if let State::Idle = self.state {
            self.out.push(Gesture::Down { pos: p });
            self.out.push(Gesture::LongPress { pos: p });
            self.state = State::LongHeld { id, start: p };
        }
    }

    pub fn touch_move(&mut self, id: u64, p: V2) {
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
            State::Pinching { a, b, center, dist } if a == id || b == id => {
                let (Some(pa), Some(pb)) = (self.pos(a), self.pos(b)) else { return };
                let c = (pa + pb) * 0.5;
                let d = pa.dist(pb).max(1.0);
                self.out.push(Gesture::Pinch { center: c, scale: d / dist, pan: c - center });
                self.state = State::Pinching { a, b, center: c, dist: d };
            }
            _ => {}
        }
    }

    pub fn touch_up(&mut self, id: u64, p: V2, cancelled: bool) {
        self.touches.retain(|t| t.0 != id);
        match self.state {
            State::Pending { id: tid, .. } if tid == id => {
                if cancelled {
                    self.out.push(Gesture::Cancel);
                } else {
                    let now = Instant::now();
                    self.out.push(Gesture::Tap { pos: p });
                    if let Some((t, lp)) = self.last_tap {
                        if now.duration_since(t).as_secs_f32() < self.double_tap_secs && lp.dist(p) < self.slop * 3.0 {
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

    /// Advance timers (long press). Call once per frame.
    pub fn update(&mut self) {
        if let State::Pending { id, start, t0 } = self.state {
            if t0.elapsed().as_secs_f32() >= self.long_press_secs {
                self.out.push(Gesture::LongPress { pos: start });
                self.state = State::LongHeld { id, start };
            }
        }
    }

    /// Scroll-wheel zoom (desktop testing).
    pub fn wheel(&mut self, at: V2, scale: f32) {
        self.out.push(Gesture::Pinch { center: at, scale, pan: V2::default() });
        self.out.push(Gesture::PinchEnd);
    }

    pub fn active_touches(&self) -> usize {
        self.touches.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
