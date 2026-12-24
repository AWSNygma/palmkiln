//! Input scripts: taps, drags, pinches, keys and typing on the fixed frame clock, so an
//! agent (or a test) can play a game and capture what it sees, the same way every run.
//!
//! One command per line, prefixed by the frame it starts on (from 1), or `+n` frames after
//! the previous line. `#` starts a comment.
//!
//! ```text
//! 30  tap menu.play            # a named target (`Frame::target`)
//! +20 tap 400,220              # drawable pixels
//! +20 tap 200,110pt            # points (times ppp)
//! +10 double unit.3
//! +10 long 300,300 0.6         # hold for 0.6 s
//! +30 drag 100,300 500,300 20  # over 20 frames
//! +30 pinch 600,400 1.5 15     # spread to 1.5x over 15 frames
//! +10 key Space                # KeyCode name; `key W 30` holds it for 30 frames
//! +5  type "hello"
//! +10 capture /tmp/shot.png    # keep running
//! +0  dump /tmp/state.json
//! +60 log reached the battle
//! +1  quit
//! ```
//!
//! `PK_INPUT=script.txt` (or `PK_INPUT=-` to read it from stdin) runs one at start-up. Live
//! control (`PK_CONTROL`) takes the same commands without the frame prefix.

use crate::core::Key;
use crate::input::{GestureRecognizer, KeyCode, Keyboard, V2};
use crate::sprite::Target;

/// Touch ids the script uses (well away from UIKit pointers and the Mac's mouse id).
const SCRIPT_TOUCH: u64 = 0x5C51_0000_0000_0000;

/// A point: pixels, points, or a target's centre.
#[derive(Clone, Debug, PartialEq)]
pub enum Point {
    Px(f32, f32),
    Pt(f32, f32),
    Named(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Tap(Point),
    Double(Point),
    Long(Point, f32),
    Drag(Point, Point, u32),
    Pinch(Point, f32, u32),
    Key(KeyCode, u32),
    Type(String),
    Capture(String),
    Dump(String),
    Log(String),
    Quit,
}

/// What the host does after a frame, for commands that aren't input.
#[derive(Clone, Debug, PartialEq)]
pub enum After {
    Capture(String),
    Dump(String),
    Quit,
}

/// Parse one command (no frame prefix).
pub fn parse_command(line: &str) -> Result<Command, String> {
    let line = line.trim();
    let (verb, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = rest.trim();
    let args: Vec<&str> = rest.split_whitespace().collect();
    let num = |i: usize, default: f32| -> Result<f32, String> {
        match args.get(i) {
            Some(v) => v.parse::<f32>().map_err(|_| format!("'{v}' is not a number")),
            None => Ok(default),
        }
    };
    let frames = |i: usize, default: u32| -> Result<u32, String> {
        match args.get(i) {
            Some(v) => v.parse::<u32>().map_err(|_| format!("'{v}' is not a frame count")).map(|n| n.max(1)),
            None => Ok(default),
        }
    };
    let point = |i: usize| -> Result<Point, String> { parse_point(args.get(i).ok_or_else(|| format!("{verb}: missing a point"))?) };
    Ok(match verb.to_ascii_lowercase().as_str() {
        "tap" => Command::Tap(point(0)?),
        "double" => Command::Double(point(0)?),
        "long" | "hold" => Command::Long(point(0)?, num(1, 0.6)?),
        "drag" => Command::Drag(point(0)?, point(1)?, frames(2, 10)?),
        "pinch" => Command::Pinch(point(0)?, num(1, 1.5)?, frames(2, 10)?),
        "key" => {
            let name = args.first().ok_or("key: missing a key name")?;
            Command::Key(KeyCode::from_name(name).ok_or_else(|| format!("key: unknown key '{name}'"))?, frames(1, 1)?)
        }
        "type" => Command::Type(unquote(rest)),
        "capture" => Command::Capture(unquote(rest)),
        "dump" => Command::Dump(unquote(rest)),
        "log" => Command::Log(rest.to_string()),
        "quit" | "exit" => Command::Quit,
        "" => return Err("empty command".into()),
        v => return Err(format!("unknown command '{v}'")),
    })
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1].replace("\\n", "\n").replace("\\\"", "\"")
    } else {
        s.to_string()
    }
}

fn parse_point(s: &str) -> Result<Point, String> {
    let (body, pt) = match s.strip_suffix("pt") {
        Some(b) => (b, true),
        None => (s, false),
    };
    if let Some((x, y)) = body.split_once(',') {
        if let (Ok(x), Ok(y)) = (x.trim().parse::<f32>(), y.trim().parse::<f32>()) {
            return Ok(if pt { Point::Pt(x, y) } else { Point::Px(x, y) });
        }
    }
    if s.is_empty() || s.contains(',') {
        return Err(format!("'{s}' is not a point (x,y, x,ypt or a target name)"));
    }
    Ok(Point::Named(s.to_string()))
}

/// Parse a whole script into (start frame, command), in order.
pub fn parse(src: &str) -> Result<Vec<(u64, Command)>, String> {
    let mut out = Vec::new();
    let mut at = 0u64;
    for (n, raw) in src.lines().enumerate() {
        let line = raw.split_once('#').map_or(raw, |(a, _)| a).trim();
        if line.is_empty() {
            continue;
        }
        let err = |e: String| format!("script line {}: {e}", n + 1);
        let (when, cmd) = line.split_once(char::is_whitespace).ok_or_else(|| err("expected '<frame> <command>'".into()))?;
        at = match when.strip_prefix('+') {
            Some(d) => at + d.parse::<u64>().map_err(|_| err(format!("'{when}' is not +frames")))?,
            None => when.parse::<u64>().map_err(|_| err(format!("'{when}' is not a frame number")))?,
        };
        if at == 0 {
            return Err(err("frames start at 1".into()));
        }
        out.push((at, parse_command(cmd).map_err(err)?));
    }
    out.sort_by_key(|(f, _)| *f);
    Ok(out)
}

/// A low-level step at a frame.
#[derive(Clone, Debug)]
enum Low {
    Down(u64, V2),
    Move(u64, V2),
    Up(u64, V2),
    KeyDown(KeyCode),
    KeyUp(KeyCode),
    Text(String),
}

/// Plays commands into the gesture recognizer and keyboard, frame by frame.
#[derive(Default)]
pub struct Player {
    commands: Vec<(u64, Command)>,
    next: usize,
    low: Vec<(u64, Low)>,
    touch: u64,
    /// Problems to report (a target that wasn't on screen), drained by the host.
    pub errors: Vec<String>,
}

impl Player {
    pub fn new(commands: Vec<(u64, Command)>) -> Player {
        Player { commands, ..Default::default() }
    }

    /// Queue a command to start at `frame` (live control).
    pub fn push(&mut self, frame: u64, cmd: Command) {
        let at = self.commands[self.next..].iter().position(|(f, _)| *f > frame).map_or(self.commands.len(), |i| self.next + i);
        self.commands.insert(at, (frame, cmd));
    }

    /// Nothing left to play.
    pub fn done(&self) -> bool {
        self.next >= self.commands.len() && self.low.is_empty()
    }

    fn resolve(&mut self, p: &Point, ppp: f32, targets: &[Target]) -> Option<V2> {
        match p {
            Point::Px(x, y) => Some(V2::new(*x, *y)),
            Point::Pt(x, y) => Some(V2::new(x * ppp, y * ppp)),
            Point::Named(n) => match targets.iter().rev().find(|t| &t.name == n) {
                Some(t) => {
                    let [x, y] = t.center();
                    Some(V2::new(x, y))
                }
                None => {
                    self.errors.push(format!("no target named '{n}' on screen"));
                    None
                }
            },
        }
    }

    fn id(&mut self) -> u64 {
        self.touch += 1;
        SCRIPT_TOUCH + self.touch
    }

    /// Before `Game::frame` of frame `frame` (from 1): feed this frame's input. `targets`
    /// are the previous frame's. Returns what to do after the frame is drawn.
    pub fn apply(&mut self, frame: u64, ppp: f32, targets: &[Target], g: &mut GestureRecognizer, kb: &mut Keyboard, keys: &mut Vec<Key>) -> Vec<After> {
        let mut after = Vec::new();
        while self.next < self.commands.len() && self.commands[self.next].0 <= frame {
            let (_, cmd) = self.commands[self.next].clone();
            self.next += 1;
            let f = frame;
            match cmd {
                Command::Tap(p) => {
                    if let Some(p) = self.resolve(&p, ppp, targets) {
                        let id = self.id();
                        self.low.push((f, Low::Down(id, p)));
                        self.low.push((f + 1, Low::Up(id, p)));
                    }
                }
                Command::Double(p) => {
                    if let Some(p) = self.resolve(&p, ppp, targets) {
                        let (a, b) = (self.id(), self.id());
                        self.low.extend([(f, Low::Down(a, p)), (f + 1, Low::Up(a, p)), (f + 3, Low::Down(b, p)), (f + 4, Low::Up(b, p))]);
                    }
                }
                Command::Long(p, secs) => {
                    if let Some(p) = self.resolve(&p, ppp, targets) {
                        let id = self.id();
                        let n = ((secs * 60.0).round() as u64).max(1);
                        self.low.push((f, Low::Down(id, p)));
                        self.low.push((f + n, Low::Up(id, p)));
                    }
                }
                Command::Drag(a, b, n) => {
                    if let (Some(a), Some(b)) = (self.resolve(&a, ppp, targets), self.resolve(&b, ppp, targets)) {
                        let id = self.id();
                        self.low.push((f, Low::Down(id, a)));
                        for k in 1..=n {
                            let t = k as f32 / n as f32;
                            self.low.push((f + k as u64, Low::Move(id, a + (b - a) * t)));
                        }
                        self.low.push((f + n as u64 + 1, Low::Up(id, b)));
                    }
                }
                Command::Pinch(c, scale, n) => {
                    if let Some(c) = self.resolve(&c, ppp, targets) {
                        let (a, b) = (self.id(), self.id());
                        let d0 = 60.0 * ppp;
                        let at = |d: f32| (c - V2::new(d, 0.0), c + V2::new(d, 0.0));
                        let (pa, pb) = at(d0);
                        self.low.push((f, Low::Down(a, pa)));
                        self.low.push((f, Low::Down(b, pb)));
                        for k in 1..=n {
                            let d = d0 * (1.0 + (scale - 1.0) * k as f32 / n as f32);
                            let (pa, pb) = at(d);
                            self.low.push((f + k as u64, Low::Move(a, pa)));
                            self.low.push((f + k as u64, Low::Move(b, pb)));
                        }
                        let (pa, pb) = at(d0 * scale);
                        self.low.push((f + n as u64 + 1, Low::Up(b, pb)));
                        self.low.push((f + n as u64 + 1, Low::Up(a, pa)));
                    }
                }
                Command::Key(code, held) => {
                    self.low.push((f, Low::KeyDown(code)));
                    self.low.push((f + held as u64, Low::KeyUp(code)));
                }
                Command::Type(t) => self.low.push((f, Low::Text(t))),
                Command::Capture(p) => after.push(After::Capture(p)),
                Command::Dump(p) => after.push(After::Dump(p)),
                Command::Log(m) => println!("[script] frame={frame} {m}"),
                Command::Quit => after.push(After::Quit),
            }
        }
        // This frame's low-level steps, in the order they were queued.
        let mut i = 0;
        while i < self.low.len() {
            if self.low[i].0 > frame {
                i += 1;
                continue;
            }
            let (_, step) = self.low.remove(i);
            match step {
                Low::Down(id, p) => g.touch_down(id, p),
                Low::Move(id, p) => g.touch_move(id, p),
                Low::Up(id, p) => g.touch_up(id, p, false),
                Low::KeyDown(k) => {
                    kb.key(k, true, false);
                    if let Some(old) = legacy_key(k) {
                        keys.push(old);
                    }
                }
                Low::KeyUp(k) => kb.key(k, false, false),
                Low::Text(t) => kb.text.push_str(&t),
            }
        }
        after
    }
}

/// The fixed `Key` set the old `Ctx::keys` reports.
fn legacy_key(k: KeyCode) -> Option<Key> {
    Some(match k {
        KeyCode::Space => Key::Space,
        KeyCode::Escape => Key::Escape,
        KeyCode::Enter => Key::Enter,
        KeyCode::Digit1 => Key::Digit1,
        KeyCode::Digit2 => Key::Digit2,
        KeyCode::Digit3 => Key::Digit3,
        KeyCode::A => Key::A,
        KeyCode::B => Key::B,
        KeyCode::H => Key::H,
        KeyCode::P => Key::P,
        KeyCode::R => Key::R,
        KeyCode::F3 => Key::F3,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Gesture;

    #[test]
    fn parses_frames_points_and_names() {
        let s = parse("# start\n30 tap menu.play\n+20 tap 400,220\n+5 tap 10,20pt # note\n+1 drag a 1,2 5\n90 key space 3\n+0 type \"hi there\"\n+1 quit").unwrap();
        assert_eq!(s[0], (30, Command::Tap(Point::Named("menu.play".into()))));
        assert_eq!(s[1], (50, Command::Tap(Point::Px(400.0, 220.0))));
        assert_eq!(s[2], (55, Command::Tap(Point::Pt(10.0, 20.0))));
        assert_eq!(s[3], (56, Command::Drag(Point::Named("a".into()), Point::Px(1.0, 2.0), 5)));
        assert_eq!(s[4], (90, Command::Key(KeyCode::Space, 3)));
        assert_eq!(s[5], (90, Command::Type("hi there".into())));
        assert!(parse("0 tap 1,2").is_err());
        assert!(parse("5 fly 1,2").unwrap_err().contains("line 1"));
        assert!(parse("5 key Nope").is_err());
        assert!(parse("5 tap 1,").is_err());
    }

    fn run(src: &str, frames: u64, targets: &[Target]) -> (Vec<Gesture>, Keyboard, Vec<After>, Vec<String>) {
        let mut p = Player::new(parse(src).unwrap());
        let mut g = GestureRecognizer::new(2.0);
        let mut kb = Keyboard::default();
        let mut keys = Vec::new();
        let mut after = Vec::new();
        let mut all = Vec::new();
        for f in 1..=frames {
            g.set_clock(Some(f as f64 / 60.0));
            after.extend(p.apply(f, 2.0, targets, &mut g, &mut kb, &mut keys));
            g.update();
            all.append(&mut g.out);
        }
        let errors = std::mem::take(&mut p.errors);
        (all, kb, after, errors)
    }

    #[test]
    fn plays_gestures_the_recognizer_understands() {
        let t = [Target { name: "ok".into(), rect: [100.0, 100.0, 40.0, 20.0], label: None, enabled: true, role: crate::sprite::Role::Other, value: None }];
        let (g, _, _, e) = run("2 tap ok\n10 double 300,300\n40 long 50,50 0.5\n100 drag 0,0 200,0 10\n130 pinch 500,500 2 10", 160, &t);
        assert!(e.is_empty());
        assert!(g.contains(&Gesture::Tap { pos: V2::new(120.0, 110.0) }));
        assert!(g.iter().any(|x| matches!(x, Gesture::DoubleTap { .. })));
        assert!(g.iter().any(|x| matches!(x, Gesture::LongPress { .. })));
        assert!(g.iter().any(|x| matches!(x, Gesture::DragEnd { pos, .. } if pos.x == 200.0)));
        let zoom: f32 = g.iter().filter_map(|x| if let Gesture::Pinch { scale, .. } = x { Some(*scale) } else { None }).product();
        assert!((zoom - 2.0).abs() < 1e-3, "pinch total {zoom}");
        // Same script, same gestures (deterministic on the fixed clock).
        assert_eq!(g, run("2 tap ok\n10 double 300,300\n40 long 50,50 0.5\n100 drag 0,0 200,0 10\n130 pinch 500,500 2 10", 160, &t).0);
    }

    #[test]
    fn keys_text_after_and_missing_targets() {
        let (_, kb, after, e) = run("3 key W 5\n3 type \"abc\"\n4 capture /tmp/a.png\n5 tap nowhere\n6 quit", 5, &[]);
        assert!(kb.held(KeyCode::W), "held for 5 frames");
        assert_eq!(kb.text, "abc");
        assert_eq!(after, vec![After::Capture("/tmp/a.png".into())]);
        assert_eq!(e, vec!["no target named 'nowhere' on screen".to_string()]);
    }
}
