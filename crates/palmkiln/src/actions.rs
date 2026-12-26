//! Action map: name what the player does (`"jump"`, `"move_x"`) and bind keys, controller
//! buttons and sticks, and on-screen regions to it, like Godot's input map. The game reads
//! actions instead of devices, so a touch button, Space and A all jump.
//!
//! ```ignore
//! let mut act = Actions::new();
//! act.bind("jump", Bind::Key(KeyCode::Space)).bind("jump", Bind::Pad(Button::A));
//! act.bind("jump", Bind::Region(jump_button_rect));
//! act.axis("move_x", Axis::Keys(KeyCode::A, KeyCode::D)).axis("move_x", Axis::Stick(Stick::LeftX));
//! // every frame
//! act.update(&ActionInput::of(ctx));
//! if act.pressed("jump") { ... }
//! let dx = act.value("move_x");
//! ```
//!
//! Bindings save and load as text (`Actions::to_text`, `load_text`) for a rebinding screen.

use crate::input::{KeyCode, Keyboard, V2};
use crate::math::Rect;
use crate::pads::{Button, Pads};
use std::collections::{BTreeSet, HashMap};

/// Something that holds a button-like action down.
#[derive(Clone, Debug, PartialEq)]
pub enum Bind {
    Key(KeyCode),
    /// A button on any connected controller.
    Pad(Button),
    /// A finger (or the Mac's mouse button) inside this rectangle, in drawable pixels.
    Region(Rect),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stick {
    LeftX,
    LeftY,
    RightX,
    RightY,
    /// Triggers, 0..1.
    L2,
    R2,
}

/// Something that gives an axis a value in -1..1.
#[derive(Clone, Debug, PartialEq)]
pub enum Axis {
    /// Negative key, positive key.
    Keys(KeyCode, KeyCode),
    Buttons(Button, Button),
    /// A stick or trigger on any controller (the one pushed furthest).
    Stick(Stick),
}

/// The input an update reads (`ActionInput::of(ctx)`, or built by hand in tests).
#[derive(Clone, Copy, Debug)]
pub struct ActionInput<'a> {
    pub keyboard: &'a Keyboard,
    pub touches: &'a [(u64, V2)],
    pub pads: Pads,
}

impl<'a> ActionInput<'a> {
    pub fn of(ctx: &crate::core::Ctx<'a>) -> ActionInput<'a> {
        ActionInput { keyboard: ctx.keyboard, touches: ctx.touches, pads: crate::pads::pads() }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct State {
    held: bool,
    was: bool,
    value: f32,
}

/// Named actions and axes with their bindings.
#[derive(Clone, Debug, Default)]
pub struct Actions {
    binds: Vec<(String, Bind)>,
    axes: Vec<(String, Axis)>,
    state: HashMap<String, State>,
    /// Actions left without a key, button or stick by `clear`, for `to_text`.
    cleared: BTreeSet<String>,
    /// Stick values below this count as 0 (default 0.2), and the rest is rescaled to 0..1.
    pub dead_zone: f32,
}

impl Actions {
    pub fn new() -> Actions {
        Actions { dead_zone: 0.2, ..Default::default() }
    }

    /// Add a binding to an action (an action may have any number).
    pub fn bind(&mut self, action: &str, b: Bind) -> &mut Self {
        if !matches!(b, Bind::Region(_)) {
            self.cleared.remove(action);
        }
        self.binds.push((action.to_string(), b));
        self.state.entry(action.to_string()).or_default();
        self
    }

    /// Add a source to an axis.
    pub fn axis(&mut self, name: &str, a: Axis) -> &mut Self {
        self.cleared.remove(name);
        self.axes.push((name.to_string(), a));
        self.state.entry(name.to_string()).or_default();
        self
    }

    /// Remove every binding of `action` (before rebinding it).
    pub fn clear(&mut self, action: &str) {
        self.binds.retain(|b| b.0 != action);
        self.axes.retain(|a| a.0 != action);
        self.cleared.insert(action.to_string());
    }

    /// The bindings of `action`.
    pub fn bindings<'a>(&'a self, action: &'a str) -> impl Iterator<Item = &'a Bind> + 'a {
        self.binds.iter().filter(move |b| b.0 == action).map(|b| &b.1)
    }

    /// Read this frame's input.
    pub fn update(&mut self, input: &ActionInput) {
        for s in self.state.values_mut() {
            s.was = s.held;
            s.held = false;
            s.value = 0.0;
        }
        for (name, b) in &self.binds {
            let on = match b {
                Bind::Key(k) => input.keyboard.held(*k) || input.keyboard.pressed(*k),
                Bind::Pad(btn) => input.pads.iter().any(|p| p.held(*btn) || p.pressed(*btn)),
                Bind::Region(r) => input.touches.iter().any(|(_, p)| r.contains(*p)),
            };
            if on {
                let s = self.state.get_mut(name).expect("bound");
                s.held = true;
                s.value = 1.0;
            }
        }
        let dz = self.dead_zone.clamp(0.0, 0.95);
        let shape = |v: f32| {
            let a = v.abs();
            if a <= dz {
                0.0
            } else {
                v.signum() * ((a - dz) / (1.0 - dz)).min(1.0)
            }
        };
        for (name, a) in &self.axes {
            let v = match a {
                Axis::Keys(n, p) => (input.keyboard.held(*p) as i32 - input.keyboard.held(*n) as i32) as f32,
                Axis::Buttons(n, p) => {
                    let h = |b: Button| input.pads.iter().any(|pad| pad.held(b));
                    (h(*p) as i32 - h(*n) as i32) as f32
                }
                Axis::Stick(s) => input
                    .pads
                    .iter()
                    .map(|p| match s {
                        Stick::LeftX => p.left.x,
                        Stick::LeftY => p.left.y,
                        Stick::RightX => p.right.x,
                        Stick::RightY => p.right.y,
                        Stick::L2 => p.l2,
                        Stick::R2 => p.r2,
                    })
                    .map(shape)
                    .fold(0.0f32, |m, v| if v.abs() > m.abs() { v } else { m }),
            };
            let s = self.state.get_mut(name).expect("bound");
            if v.abs() > s.value.abs() {
                s.value = v;
            }
            if v.abs() > 0.5 {
                s.held = true;
            }
        }
    }

    fn get(&self, action: &str) -> State {
        self.state.get(action).copied().unwrap_or_default()
    }

    /// Held now.
    pub fn held(&self, action: &str) -> bool {
        self.get(action).held
    }

    /// Went down this frame.
    pub fn pressed(&self, action: &str) -> bool {
        let s = self.get(action);
        s.held && !s.was
    }

    /// Went up this frame.
    pub fn released(&self, action: &str) -> bool {
        let s = self.get(action);
        !s.held && s.was
    }

    /// An axis in -1..1 (an action gives 0 or 1).
    pub fn value(&self, action: &str) -> f32 {
        self.get(action).value
    }

    /// Two axes as a vector, at most length 1 (a diagonal on keys isn't faster).
    pub fn vector(&self, x: &str, y: &str) -> V2 {
        V2::new(self.value(x), self.value(y)).clamp_len(1.0)
    }

    /// The key and controller bindings as text, one per line (`jump key Space`,
    /// `jump pad A`, `move_x keys A D`, `move_x stick LeftX`; `jump none` for one `clear`ed and
    /// not bound again, so its defaults don't come back with the next launch). Regions are layout, not
    /// settings, so they aren't saved.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (n, b) in &self.binds {
            match b {
                Bind::Key(k) => out.push_str(&format!("{n} key {k:?}\n")),
                Bind::Pad(p) => out.push_str(&format!("{n} pad {p:?}\n")),
                Bind::Region(_) => {}
            }
        }
        for (n, a) in &self.axes {
            match a {
                Axis::Keys(a, b) => out.push_str(&format!("{n} keys {a:?} {b:?}\n")),
                Axis::Buttons(a, b) => out.push_str(&format!("{n} buttons {a:?} {b:?}\n")),
                Axis::Stick(s) => out.push_str(&format!("{n} stick {s:?}\n")),
            }
        }
        for n in &self.cleared {
            out.push_str(&format!("{n} none\n"));
        }
        out
    }

    /// Replace the key and controller bindings of every action named in `text` (from
    /// `to_text`); regions stay. Returns the first bad line, if any, after applying the rest.
    pub fn load_text(&mut self, text: &str) -> Result<(), String> {
        let mut parsed: Vec<(String, Result<Bind, Axis>)> = Vec::new();
        let mut none: Vec<String> = Vec::new();
        let mut err = None;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            if let Some(n) = line.strip_suffix("none").filter(|n| n.ends_with(char::is_whitespace)) {
                none.push(n.trim().to_string());
                continue;
            }
            match parse_line(line) {
                Ok(p) => parsed.push(p),
                Err(e) => {
                    err.get_or_insert(format!("{line}: {e}"));
                }
            }
        }
        let mut names: Vec<&str> = parsed.iter().map(|p| p.0.as_str()).chain(none.iter().map(String::as_str)).collect();
        names.dedup();
        for n in &names {
            self.binds.retain(|b| b.0 != *n || matches!(b.1, Bind::Region(_)));
            self.axes.retain(|a| a.0 != *n);
        }
        self.cleared.extend(none);
        for (n, p) in parsed {
            match p {
                Ok(b) => {
                    self.bind(&n, b);
                }
                Err(a) => {
                    self.axis(&n, a);
                }
            }
        }
        err.map_or(Ok(()), Err)
    }
}

fn parse_line(line: &str) -> Result<(String, Result<Bind, Axis>), String> {
    let w: Vec<&str> = line.split_whitespace().collect();
    let key = |s: &str| KeyCode::from_name(s).ok_or_else(|| format!("unknown key {s}"));
    let btn = |s: &str| Button::from_name(s).ok_or_else(|| format!("unknown button {s}"));
    let arg = |i: usize| w.get(i).copied().ok_or("missing a value");
    let name = arg(0)?.to_string();
    let b = match arg(1)? {
        "key" => Ok(Bind::Key(key(arg(2)?)?)),
        "pad" => Ok(Bind::Pad(btn(arg(2)?)?)),
        "keys" => Err(Axis::Keys(key(arg(2)?)?, key(arg(3)?)?)),
        "buttons" => Err(Axis::Buttons(btn(arg(2)?)?, btn(arg(3)?)?)),
        "stick" => Err(Axis::Stick(match arg(2)? {
            "LeftX" => Stick::LeftX,
            "LeftY" => Stick::LeftY,
            "RightX" => Stick::RightX,
            "RightY" => Stick::RightY,
            "L2" => Stick::L2,
            "R2" => Stick::R2,
            s => return Err(format!("unknown stick {s}")),
        })),
        k => return Err(format!("unknown binding kind {k}")),
    };
    Ok((name, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pads::Pad;

    fn pads_with(held: &[Button], left: V2) -> Pads {
        let mut p = Pad::default();
        p.connected = true;
        p.left = left;
        p.set(held.iter().fold(0, |m, b| m | (1 << *b as u32)), 0);
        let mut all = Pads::default();
        all.0[2] = p;
        all
    }

    fn actions() -> Actions {
        let mut a = Actions::new();
        a.bind("jump", Bind::Key(KeyCode::Space)).bind("jump", Bind::Pad(Button::A)).bind("jump", Bind::Region(Rect::new(0.0, 0.0, 100.0, 100.0)));
        a.axis("move_x", Axis::Keys(KeyCode::A, KeyCode::D)).axis("move_x", Axis::Stick(Stick::LeftX));
        a.axis("move_y", Axis::Keys(KeyCode::W, KeyCode::S));
        a
    }

    #[test]
    fn keys_pads_and_regions_drive_actions() {
        let mut a = actions();
        let kb = Keyboard::default();
        let none = Pads::default();
        a.update(&ActionInput { keyboard: &kb, touches: &[], pads: none });
        assert!(!a.held("jump"));
        a.update(&ActionInput { keyboard: &kb, touches: &[(1, V2::new(50.0, 50.0))], pads: none });
        assert!(a.pressed("jump") && a.held("jump"));
        a.update(&ActionInput { keyboard: &kb, touches: &[(1, V2::new(50.0, 50.0))], pads: none });
        assert!(a.held("jump") && !a.pressed("jump"));
        a.update(&ActionInput { keyboard: &kb, touches: &[], pads: pads_with(&[Button::A], V2::new(0.6, 0.0)) });
        assert!(a.held("jump"));
        assert!((a.value("move_x") - 0.5).abs() < 1e-5, "dead zone rescales 0.6 to 0.5: {}", a.value("move_x"));
        a.update(&ActionInput { keyboard: &kb, touches: &[], pads: none });
        assert!(a.released("jump"));
        let mut keys = Keyboard::default();
        keys.key(KeyCode::D, true, false);
        keys.key(KeyCode::S, true, false);
        a.update(&ActionInput { keyboard: &keys, touches: &[], pads: none });
        assert_eq!(a.value("move_x"), 1.0);
        let v = a.vector("move_x", "move_y");
        assert!((v.len() - 1.0).abs() < 1e-5, "diagonals are normalized");
        assert_eq!(a.value("unknown"), 0.0);
    }

    #[test]
    fn bindings_round_trip_as_text() {
        let a = actions();
        let text = a.to_text();
        assert_eq!(text, "jump key Space\njump pad A\nmove_x keys A D\nmove_x stick LeftX\nmove_y keys W S\n");
        let mut b = actions();
        b.load_text("jump key Enter\n# comment\nmove_y stick LeftY\nbad line here\n").unwrap_err();
        let jump: Vec<_> = b.bindings("jump").cloned().collect();
        assert_eq!(jump, vec![Bind::Region(Rect::new(0.0, 0.0, 100.0, 100.0)), Bind::Key(KeyCode::Enter)], "regions stay");
        assert!(b.to_text().contains("move_y stick LeftY") && !b.to_text().contains("move_y keys"));
        assert!(b.to_text().contains("move_x keys A D"), "actions not in the text keep their bindings");
    }

    #[test]
    fn an_action_left_unbound_stays_unbound() {
        let mut a = actions();
        a.clear("jump");
        a.clear("move_y");
        a.axis("move_y", Axis::Stick(Stick::LeftY));
        let text = a.to_text();
        assert!(text.contains("jump none\n") && !text.contains("move_y none"), "{text}");
        // The next launch: the defaults, then the player's.
        let mut b = actions();
        b.load_text(&text).unwrap();
        assert!(b.bindings("jump").all(|b| matches!(b, Bind::Region(_))), "only the touch button is left");
        assert_eq!(b.to_text(), text);
        b.bind("jump", Bind::Key(KeyCode::W));
        assert!(!b.to_text().contains("none"));
    }
}
