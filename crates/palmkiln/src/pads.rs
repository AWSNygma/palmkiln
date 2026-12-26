//! Game controllers (Xbox, PlayStation, MFi and other extended gamepads) through Apple's
//! GameController framework, on iOS and the Mac. The engine polls them before every frame;
//! read them with [`pads`]. Input scripts can press buttons and tilt sticks (`button A`,
//! `stick left 1,0 30`), so controller play is testable without a controller.
//!
//! Sticks use screen directions: x right, y down (pushing up gives a negative y). Each
//! stick also acts as four buttons (`LeftStickUp`, ...) past half way, for menus.

use crate::input::V2;
use std::sync::Mutex;

/// A controller button. Triggers count as pressed past half way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Button {
    A,
    B,
    X,
    Y,
    L1,
    R1,
    L2,
    R2,
    /// Stick clicks.
    L3,
    R3,
    Up,
    Down,
    Left,
    Right,
    Menu,
    Options,
    LeftStickUp,
    LeftStickDown,
    LeftStickLeft,
    LeftStickRight,
}

impl Button {
    pub const ALL: [Button; 20] = [
        Button::A,
        Button::B,
        Button::X,
        Button::Y,
        Button::L1,
        Button::R1,
        Button::L2,
        Button::R2,
        Button::L3,
        Button::R3,
        Button::Up,
        Button::Down,
        Button::Left,
        Button::Right,
        Button::Menu,
        Button::Options,
        Button::LeftStickUp,
        Button::LeftStickDown,
        Button::LeftStickLeft,
        Button::LeftStickRight,
    ];

    /// The button named as in the enum, in any case (`"a"`, `"L1"`, `"menu"`).
    pub fn from_name(s: &str) -> Option<Button> {
        Button::ALL.into_iter().find(|b| format!("{b:?}").eq_ignore_ascii_case(s))
    }

    fn bit(self) -> u32 {
        1 << self as u32
    }
}

/// One controller this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pad {
    pub connected: bool,
    held: u32,
    pressed: u32,
    released: u32,
    /// Left stick, -1..1, y down.
    pub left: V2,
    pub right: V2,
    /// Analogue triggers, 0..1.
    pub l2: f32,
    pub r2: f32,
}

impl Pad {
    pub fn held(&self, b: Button) -> bool {
        self.held & b.bit() != 0
    }

    /// Went down this frame.
    pub fn pressed(&self, b: Button) -> bool {
        self.pressed & b.bit() != 0
    }

    /// Went up this frame.
    pub fn released(&self, b: Button) -> bool {
        self.released & b.bit() != 0
    }

    /// Any button went down this frame.
    pub fn any_pressed(&self) -> bool {
        self.pressed != 0
    }

    /// Set this frame's state from the buttons held now and the previous frame's state.
    pub fn set(&mut self, held: u32, prev: u32) {
        self.held = held;
        self.pressed = held & !prev;
        self.released = prev & !held;
    }

    /// The buttons held, as a bit set (bit `Button as u8`).
    pub fn held_bits(&self) -> u32 {
        self.held
    }
}

/// Every controller slot (up to four), in the order they connected.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pads(pub [Pad; 4]);

impl Pads {
    /// The first connected controller, or a disconnected default.
    pub fn first(&self) -> Pad {
        self.0.iter().copied().find(|p| p.connected).unwrap_or_default()
    }

    /// Some controller is connected.
    pub fn any(&self) -> bool {
        self.0.iter().any(|p| p.connected)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Pad> {
        self.0.iter().filter(|p| p.connected)
    }
}

static PADS: Mutex<Pads> = Mutex::new(Pads([Pad { connected: false, held: 0, pressed: 0, released: 0, left: V2::new(0.0, 0.0), right: V2::new(0.0, 0.0), l2: 0.0, r2: 0.0 }; 4]));

/// The controllers as of this frame.
pub fn pads() -> Pads {
    PADS.lock().map(|p| *p).unwrap_or_default()
}

/// Raw state read from a controller (or written by an input script).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Raw {
    pub connected: bool,
    /// Buttons other than the stick directions.
    pub buttons: u32,
    pub left: V2,
    pub right: V2,
    pub l2: f32,
    pub r2: f32,
}

/// Stick directions as buttons, with hysteresis (on past 0.5, off below 0.35).
fn stick_bits(v: V2, prev: u32) -> u32 {
    let mut bits = 0;
    let dirs = [(Button::LeftStickUp, -v.y), (Button::LeftStickDown, v.y), (Button::LeftStickLeft, -v.x), (Button::LeftStickRight, v.x)];
    for (b, amount) in dirs {
        let was = prev & b.bit() != 0;
        if amount > 0.5 || (was && amount > 0.35) {
            bits |= b.bit();
        }
    }
    bits
}

/// Turn raw readings into this frame's pads, with edges from the previous frame.
pub(crate) fn update(raw: &[Raw; 4]) {
    let Ok(mut pads) = PADS.lock() else { return };
    for (p, r) in pads.0.iter_mut().zip(raw) {
        if !r.connected {
            *p = Pad::default();
            continue;
        }
        let prev = p.held;
        let mut held = r.buttons;
        if r.l2 > 0.5 {
            held |= Button::L2.bit();
        }
        if r.r2 > 0.5 {
            held |= Button::R2.bit();
        }
        held |= stick_bits(r.left, prev);
        p.set(held, prev);
        p.connected = true;
        p.left = r.left;
        p.right = r.right;
        p.l2 = r.l2;
        p.r2 = r.r2;
    }
}

#[cfg(target_os = "macos")]
#[link(name = "GameController", kind = "framework")]
unsafe extern "C" {}

/// Read every connected extended gamepad (main thread, before each frame).
#[cfg(any(target_os = "ios", target_os = "macos"))]
pub(crate) fn poll() -> [Raw; 4] {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    let mut out = [Raw::default(); 4];
    let Some(cls) = AnyClass::get(c"GCController") else { return out };
    objc2::rc::autoreleasepool(|_| unsafe {
        let list: *mut AnyObject = msg_send![cls, controllers];
        if list.is_null() {
            return;
        }
        let n: usize = msg_send![list, count];
        // Each controller keeps its slot while it stays connected, so unplugging one doesn't
        // move another into its place (with that slot's held buttons as its edges).
        let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut found = [(0usize, std::ptr::null_mut::<AnyObject>()); 8];
        let mut count = 0;
        for i in 0..n {
            let c: *mut AnyObject = msg_send![list, objectAtIndex: i];
            let gp: *mut AnyObject = msg_send![c, extendedGamepad];
            if !gp.is_null() && count < found.len() {
                found[count] = (c as usize, gp);
                count += 1;
            }
        }
        let present = &found[..count];
        for s in slots.iter_mut() {
            if *s != 0 && !present.iter().any(|p| p.0 == *s) {
                *s = 0;
            }
        }
        for &(id, _) in present {
            if !slots.contains(&id) {
                if let Some(free) = slots.iter_mut().find(|s| **s == 0) {
                    *free = id;
                }
            }
        }
        for &(id, gp) in present {
            let Some(slot) = slots.iter().position(|&s| s == id) else { continue };
            let button = |sel: &str| -> bool {
                let b: *mut AnyObject = match sel {
                    "A" => msg_send![gp, buttonA],
                    "B" => msg_send![gp, buttonB],
                    "X" => msg_send![gp, buttonX],
                    "Y" => msg_send![gp, buttonY],
                    "L1" => msg_send![gp, leftShoulder],
                    "R1" => msg_send![gp, rightShoulder],
                    "L3" => msg_send![gp, leftThumbstickButton],
                    "R3" => msg_send![gp, rightThumbstickButton],
                    "Menu" => msg_send![gp, buttonMenu],
                    _ => msg_send![gp, buttonOptions],
                };
                !b.is_null() && msg_send![b, isPressed]
            };
            let value = |b: *mut AnyObject| -> f32 {
                if b.is_null() {
                    0.0
                } else {
                    msg_send![b, value]
                }
            };
            let stick = |p: *mut AnyObject| -> V2 {
                if p.is_null() {
                    return V2::default();
                }
                let x: *mut AnyObject = msg_send![p, xAxis];
                let y: *mut AnyObject = msg_send![p, yAxis];
                V2::new(value(x), -value(y))
            };
            let mut bits = 0u32;
            for (name, b) in [("A", Button::A), ("B", Button::B), ("X", Button::X), ("Y", Button::Y), ("L1", Button::L1), ("R1", Button::R1), ("L3", Button::L3), ("R3", Button::R3), ("Menu", Button::Menu), ("Options", Button::Options)] {
                if button(name) {
                    bits |= b.bit();
                }
            }
            let dpad: *mut AnyObject = msg_send![gp, dpad];
            if !dpad.is_null() {
                let dirs: [(*mut AnyObject, Button); 4] =
                    [(msg_send![dpad, up], Button::Up), (msg_send![dpad, down], Button::Down), (msg_send![dpad, left], Button::Left), (msg_send![dpad, right], Button::Right)];
                for (e, b) in dirs {
                    if !e.is_null() && msg_send![e, isPressed] {
                        bits |= b.bit();
                    }
                }
            }
            let lt: *mut AnyObject = msg_send![gp, leftTrigger];
            let rt: *mut AnyObject = msg_send![gp, rightTrigger];
            out[slot] = Raw {
                connected: true,
                buttons: bits,
                left: stick(msg_send![gp, leftThumbstick]),
                right: stick(msg_send![gp, rightThumbstick]),
                l2: value(lt),
                r2: value(rt),
            };
        }
    });
    out
}

/// Which controller (its object's address) is in each slot; 0 for none.
#[cfg(any(target_os = "ios", target_os = "macos"))]
static SLOTS: std::sync::Mutex<[usize; 4]> = std::sync::Mutex::new([0; 4]);

#[cfg(not(any(target_os = "ios", target_os = "macos")))]
pub(crate) fn poll() -> [Raw; 4] {
    [Raw::default(); 4]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(buttons: u32, left: V2) -> [Raw; 4] {
        let mut r = [Raw::default(); 4];
        r[1] = Raw { connected: true, buttons, left, right: V2::default(), l2: 0.8, r2: 0.0 };
        r
    }

    #[test]
    fn edges_triggers_and_stick_buttons() {
        // Pads are global; this is the only test that writes them.
        update(&raw(Button::A.bit(), V2::new(0.0, -0.6)));
        let p = pads();
        assert!(p.any() && !p.0[0].connected && p.0[1].connected);
        let f = p.first();
        assert!(f.pressed(Button::A) && f.held(Button::A) && f.held(Button::L2) && !f.held(Button::R2));
        assert!(f.pressed(Button::LeftStickUp));
        update(&raw(Button::A.bit(), V2::new(0.0, -0.4)));
        let f = pads().first();
        assert!(!f.pressed(Button::A) && f.held(Button::A), "held, not pressed again");
        assert!(f.held(Button::LeftStickUp), "hysteresis keeps it above 0.35");
        update(&raw(0, V2::new(0.0, -0.2)));
        let f = pads().first();
        assert!(f.released(Button::A) && f.released(Button::LeftStickUp));
        update(&[Raw::default(); 4]);
        assert!(!pads().any());
        assert_eq!(Button::from_name("l1"), Some(Button::L1));
        assert_eq!(Button::from_name("nope"), None);
    }
}
