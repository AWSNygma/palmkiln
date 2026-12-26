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
//! +10 button A                 # controller button; `button L1 30` holds it 30 frames
//! +10 stick left 1,0 30        # push a stick (x right, y down) for 30 frames
//! +10 tilt 0.3,0               # device tilt in screen directions; `tilt off`
//! +10 capture /tmp/shot.png    # keep running
//! +0  dump /tmp/state.json
//! +60 log reached the battle
//! +1  check shop_open            # compare this frame in a replay test (`replay`)
//! +1  quit
//! ```
//!
//! `PK_RECORD=file.txt` writes what a person does as such a script, in the raw commands `down`,
//! `downlong`, `move`, `up` and `cancel` (a finger's number, then the point), `wheel P scale`,
//! `twist radians`, `keydown`, `keyup` and `mouse` (position or `off`, wheel, buttons, right
//! drag), which can be written by hand too.
//!
//! `PK_INPUT=script.txt` (or `PK_INPUT=-` to read it from stdin) runs one at start-up. Live
//! control (`PK_CONTROL`) takes the same commands without the frame prefix.

use crate::core::Key;
use crate::pads::{Button, Raw};
use crate::input::{GestureRecognizer, KeyCode, Keyboard, Mouse, Raw as Touch, V2};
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

#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Tap(Point),
    Double(Point),
    Long(Point, f32),
    Drag(Point, Point, u32),
    Pinch(Point, f32, u32),
    Key(KeyCode, u32),
    /// A key going down (true) or up.
    KeyEdge(KeyCode, bool),
    /// Raw finger, wheel and twist input, as recorded.
    Finger(Finger, u64, Point),
    Wheel(Point, f32),
    Twist(f32),
    Type(String),
    /// A button on a virtual controller (pad 1), held for frames.
    Button(Button, u32),
    /// Left (`true`) or right stick of the virtual controller, held for frames.
    Stick(bool, V2, u32),
    /// Device tilt in screen directions (`motion::motion`), or `None` to stop.
    Tilt(Option<V2>),
    Capture(String),
    Dump(String),
    /// Compare the state and picture after this frame, in a replay test (`replay`); the name
    /// is empty for the frame's number. Elsewhere it does nothing.
    Check(String),
    /// The Mac's mouse, as recorded.
    Mouse(Mouse),
    Log(String),
    /// A low-memory warning, as iOS sends (`Game::memory_warning`).
    MemoryWarning,
    Quit,
}

/// What a finger does in a recorded script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finger {
    Down,
    /// Down and long-pressed at once.
    DownLong,
    Move,
    Up,
    /// Up, without counting as a tap or the end of a drag.
    Cancel,
}

/// What the host does after a frame, for commands that aren't input.
#[derive(Clone, Debug, PartialEq)]
pub enum After {
    Capture(String),
    Dump(String),
    Check(String),
    Quit,
}

/// How the run a recording was made in was set up, from its first line: `# screen
/// 2622x1206@3 safe 62,0,62,21 lang en-GB time 1766700000`. Any part may be missing, and a
/// script written by hand may have the line too.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Setup {
    /// As `PK_DEVICE` and `PK_DEVICE_SAFE` have them.
    pub screen: Option<String>,
    pub safe: Option<String>,
    pub lang: Option<String>,
    /// Seconds since the Unix epoch when it started.
    pub time: Option<u64>,
}

impl Setup {
    pub fn of(script: &str) -> Setup {
        let mut s = Setup::default();
        let Some(line) = script.lines().next().and_then(|l| l.strip_prefix("# screen ")) else { return s };
        let mut w = line.split_whitespace();
        s.screen = w.next().map(str::to_string);
        while let (Some(k), Some(v)) = (w.next(), w.next()) {
            match k {
                "safe" => s.safe = Some(v.to_string()),
                "lang" => s.lang = Some(v.to_string()),
                "time" => s.time = v.parse().ok(),
                _ => {}
            }
        }
        s
    }
}

/// Parse one command (no frame prefix).
pub fn parse_command(line: &str) -> Result<Command, String> {
    let line = line.trim();
    let (verb, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = rest.trim();
    let toks = tokens(rest);
    let args: Vec<&str> = toks.iter().map(|(t, _)| t.as_str()).collect();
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
    // A quoted point is always a target name (`tap "Load game"`, `tap "a,b"`).
    let point = |i: usize| -> Result<Point, String> {
        match toks.get(i) {
            Some((t, true)) => Ok(Point::Named(t.clone())),
            Some((t, false)) => parse_point(t),
            None => Err(format!("{verb}: missing a point")),
        }
    };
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
        "keydown" | "keyup" => {
            let name = args.first().ok_or_else(|| format!("{verb}: missing a key name"))?;
            Command::KeyEdge(KeyCode::from_name(name).ok_or_else(|| format!("{verb}: unknown key '{name}'"))?, verb.eq_ignore_ascii_case("keydown"))
        }
        v @ ("down" | "downlong" | "move" | "up" | "cancel") => {
            let id = args.first().and_then(|a| a.parse::<u64>().ok()).ok_or_else(|| format!("{v}: missing a finger number"))?;
            let f = match v {
                "down" => Finger::Down,
                "downlong" => Finger::DownLong,
                "move" => Finger::Move,
                "up" => Finger::Up,
                _ => Finger::Cancel,
            };
            Command::Finger(f, id, point(1)?)
        }
        "wheel" => Command::Wheel(point(0)?, num(1, 1.0)?),
        "twist" => Command::Twist(num(0, 0.0)?),
        "type" => Command::Type(unquote(rest)),
        "button" | "pad" => {
            let name = args.first().ok_or("button: missing a button name")?;
            Command::Button(Button::from_name(name).ok_or_else(|| format!("button: unknown button '{name}'"))?, frames(1, 1)?)
        }
        "stick" => {
            let left = match args.first().map(|s| s.to_ascii_lowercase()) {
                Some(s) if s == "left" => true,
                Some(s) if s == "right" => false,
                _ => return Err("stick: say left or right".into()),
            };
            let v = vec2(args.get(1).ok_or("stick: missing x,y")?)?;
            Command::Stick(left, v, frames(2, 1)?)
        }
        "tilt" => match args.first() {
            Some(&"off") => Command::Tilt(None),
            Some(v) => Command::Tilt(Some(vec2(v)?)),
            None => return Err("tilt: missing x,y or off".into()),
        },
        "capture" => Command::Capture(unquote(rest)),
        "dump" => Command::Dump(unquote(rest)),
        "check" => Command::Check(unquote(rest)),
        "mouse" => {
            let v = |i: usize| vec2(args.get(i).ok_or("mouse: missing a value")?);
            let b = args.get(2).ok_or("mouse: missing its buttons, or -")?;
            let pos = if args.first() == Some(&"off") { None } else { Some(v(0)?) };
            let has = |c: char| b.contains(c);
            Command::Mouse(Mouse { pos, wheel: v(1)?, left: has('l'), right: has('r'), middle: has('m'), right_pressed: has('P'), right_released: has('R'), right_drag: v(3)? })
        }
        "log" => Command::Log(rest.to_string()),
        "quit" | "exit" => Command::Quit,
        "memory" => Command::MemoryWarning,
        "" => return Err("empty command".into()),
        v => return Err(format!("unknown command '{v}'")),
    })
}

/// Arguments split at whitespace; `"..."` is one argument (quotes removed, `\"` inside),
/// marked true.
fn tokens(s: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '"' {
            chars.next();
            let mut t = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '\\' if chars.peek() == Some(&'"') => t.push(chars.next().unwrap_or('"')),
                    '"' => break,
                    c => t.push(c),
                }
            }
            out.push((t, true));
        } else {
            let mut t = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                t.push(c);
                chars.next();
            }
            out.push((t, false));
        }
    }
    out
}

/// The line without its comment: `#` at the start or after whitespace, outside quotes, so
/// target names such as `sound_fx#2` and typed text keep theirs.
pub fn strip_comment(line: &str) -> &str {
    let mut quoted = false;
    let mut prev_space = true;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' if !(quoted && escaped) => quoted = !quoted,
            '#' if !quoted && prev_space => return &line[..i],
            _ => {}
        }
        prev_space = c.is_whitespace();
        escaped = c == '\\' && !escaped;
    }
    line
}

/// A target name as live control's `targets` lists it: bare, or quoted when it has spaces,
/// commas or quotes (so it can be pasted back into a command).
pub fn quote_name(name: &str) -> String {
    if name.is_empty() || name.starts_with('#') || name.contains(|c: char| c.is_whitespace() || c == ',' || c == '"') {
        format!("\"{}\"", name.replace('"', "\\\""))
    } else {
        name.to_string()
    }
}

fn vec2(s: &str) -> Result<V2, String> {
    let (x, y) = s.split_once(',').ok_or_else(|| format!("'{s}' is not x,y"))?;
    match (x.trim().parse::<f32>(), y.trim().parse::<f32>()) {
        (Ok(x), Ok(y)) => Ok(V2::new(x, y)),
        _ => Err(format!("'{s}' is not x,y")),
    }
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let mut out = String::new();
        let mut chars = s[1..s.len() - 1].chars().peekable();
        while let Some(c) = chars.next() {
            match (c, chars.peek()) {
                ('\\', Some('n')) => out.push('\n'),
                ('\\', Some('"')) => out.push('"'),
                ('\\', Some('\\')) => out.push('\\'),
                _ => {
                    out.push(c);
                    continue;
                }
            }
            chars.next();
        }
        out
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
        let line = strip_comment(raw).trim();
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
    Raw(Touch),
    KeyDown(KeyCode),
    KeyUp(KeyCode),
    Text(String),
    PadDown(Button),
    PadUp(Button),
    Stick(bool, V2),
}

/// Plays commands into the gesture recognizer and keyboard, frame by frame.
#[derive(Default)]
pub struct Player {
    commands: Vec<(u64, Command)>,
    next: usize,
    low: Vec<(u64, Low)>,
    touch: u64,
    /// The virtual controller, once a script uses it.
    pad: Option<Raw>,
    /// The mouse for this frame, taken by the host.
    pub(crate) mouse: Option<Mouse>,
    /// Problems to report (a target that wasn't on screen), drained by the host.
    pub errors: Vec<String>,
}

/// A modifier key also sets `Keyboard::mods`, as a real one does.
fn set_mod(kb: &mut Keyboard, k: KeyCode, down: bool) {
    match k {
        KeyCode::Shift => kb.mods.shift = down,
        KeyCode::Control => kb.mods.ctrl = down,
        KeyCode::Alt => kb.mods.alt = down,
        KeyCode::Super => kb.mods.cmd = down,
        _ => {}
    }
}

/// `PK_RECORD`: writes the player's input as a script that plays it back frame for frame.
/// Each frame's lines are in the file before the game runs that frame, so after a crash the
/// recording has what led to it.
pub(crate) struct Recorder {
    file: std::fs::File,
    path: String,
    /// Fingers down, by the host's id: their number in the script is their place here.
    fingers: Vec<Option<u64>>,
    /// Keys down at the end of the last frame.
    held: Vec<KeyCode>,
    /// The mouse at the end of the last frame.
    mouse: Mouse,
}

impl Recorder {
    pub fn create(path: &str) -> std::io::Result<Recorder> {
        let file = std::fs::File::create(path)?;
        Ok(Recorder { file, path: path.to_string(), fingers: Vec::new(), held: Vec::new(), mouse: Mouse::default() })
    }

    fn finger(&mut self, id: u64) -> usize {
        let at = self.fingers.iter().position(|f| *f == Some(id)).or_else(|| self.fingers.iter().position(Option::is_none));
        let i = at.unwrap_or_else(|| {
            self.fingers.push(None);
            self.fingers.len() - 1
        });
        self.fingers[i] = Some(id);
        i
    }

    /// The first line: see `Setup`.
    pub fn begin(&mut self, screen: (u32, u32), ppp: f32, safe: crate::core::Insets) {
        let i = [safe.left, safe.top, safe.right, safe.bottom].map(|v| (v / ppp).to_string()).join(",");
        let lang = crate::platform::preferred_languages().join(",");
        self.write(&format!("# screen {}x{}@{ppp} safe {i} lang {lang} time {}\n", screen.0, screen.1, crate::platform::now_unix()));
    }

    fn write(&mut self, s: &str) {
        if let Err(e) = std::io::Write::write_all(&mut self.file, s.as_bytes()) {
            eprintln!("[record] {}: {e}", self.path);
        }
    }

    /// The input frame `n` is about to see, and whether to check what it shows.
    pub fn frame(&mut self, n: u64, touches: &[Touch], kb: &Keyboard, mouse: &Mouse, check: bool) {
        use std::fmt::Write;
        let mut s = String::new();
        for t in touches {
            let (verb, id, p) = match *t {
                Touch::Down(id, p) => ("down", id, p),
                Touch::DownLong(id, p) => ("downlong", id, p),
                Touch::Move(id, p) => ("move", id, p),
                Touch::Up(id, p) => ("up", id, p),
                Touch::Cancel(id, p) => ("cancel", id, p),
                Touch::Wheel(p, scale) => {
                    let _ = writeln!(s, "{n} wheel {},{} {scale}", p.x, p.y);
                    continue;
                }
                Touch::Twist(a) => {
                    let _ = writeln!(s, "{n} twist {a}");
                    continue;
                }
            };
            let i = self.finger(id);
            let _ = writeln!(s, "{n} {verb} {i} {},{}", p.x, p.y);
            if matches!(t, Touch::Up(..) | Touch::Cancel(..)) {
                self.fingers[i] = None;
            }
        }
        // Presses in order; a key let go and pressed again within the frame is both.
        for p in kb.presses.iter().filter(|p| !p.repeat) {
            if self.held.contains(&p.code) {
                let _ = writeln!(s, "{n} keyup {:?}", p.code);
            } else {
                self.held.push(p.code);
            }
            let _ = writeln!(s, "{n} keydown {:?}", p.code);
        }
        self.held.retain(|&k| {
            let down = kb.held(k);
            if !down {
                let _ = writeln!(s, "{n} keyup {k:?}");
            }
            down
        });
        if !kb.text.is_empty() {
            let _ = writeln!(s, "{n} type \"{}\"", kb.text.replace('\\', "\\\\").replace('"', "\\\""));
        }
        if *mouse != self.mouse {
            let m = mouse;
            let pos = m.pos.map_or("off".to_string(), |p| format!("{},{}", p.x, p.y));
            let mut b: String = [(m.left, 'l'), (m.right, 'r'), (m.middle, 'm'), (m.right_pressed, 'P'), (m.right_released, 'R')].iter().filter(|b| b.0).map(|b| b.1).collect();
            if b.is_empty() {
                b.push('-');
            }
            let _ = writeln!(s, "{n} mouse {pos} {},{} {b} {},{}", m.wheel.x, m.wheel.y, m.right_drag.x, m.right_drag.y);
            self.mouse = *m;
            self.mouse.end_frame();
        }
        if check {
            let _ = writeln!(s, "{n} check");
        }
        if !s.is_empty() {
            self.write(&s);
        }
    }
}

fn pad_raw() -> Raw {
    Raw { connected: true, ..Default::default() }
}

impl Player {
    pub fn new(commands: Vec<(u64, Command)>) -> Player {
        Player { commands, ..Default::default() }
    }

    /// The virtual controller's state, once a script has used it (it stays connected).
    pub(crate) fn pad(&self) -> Option<Raw> {
        self.pad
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
                Command::KeyEdge(code, down) => self.low.push((f, if down { Low::KeyDown(code) } else { Low::KeyUp(code) })),
                Command::Finger(what, id, p) => {
                    if let Some(p) = self.resolve(&p, ppp, targets) {
                        // Recorded fingers count from 0; keep them clear of the script's own.
                        let id = SCRIPT_TOUCH + (1 << 32) + id;
                        self.low.push((
                            f,
                            Low::Raw(match what {
                                Finger::Down => Touch::Down(id, p),
                                Finger::DownLong => Touch::DownLong(id, p),
                                Finger::Move => Touch::Move(id, p),
                                Finger::Up => Touch::Up(id, p),
                                Finger::Cancel => Touch::Cancel(id, p),
                            }),
                        ));
                    }
                }
                Command::Wheel(p, scale) => {
                    if let Some(p) = self.resolve(&p, ppp, targets) {
                        self.low.push((f, Low::Raw(Touch::Wheel(p, scale))));
                    }
                }
                Command::Twist(a) => self.low.push((f, Low::Raw(Touch::Twist(a)))),
                Command::Type(t) => self.low.push((f, Low::Text(t))),
                Command::Button(b, n) => {
                    self.low.push((f, Low::PadDown(b)));
                    self.low.push((f + n as u64, Low::PadUp(b)));
                }
                Command::Stick(left, v, n) => {
                    self.low.push((f, Low::Stick(left, v)));
                    self.low.push((f + n as u64, Low::Stick(left, V2::default())));
                }
                Command::Tilt(t) => crate::motion::set_scripted(t),
                Command::Capture(p) => after.push(After::Capture(p)),
                Command::Dump(p) => after.push(After::Dump(p)),
                Command::Check(name) => after.push(After::Check(if name.is_empty() { frame.to_string() } else { name })),
                Command::Mouse(m) => self.mouse = Some(m),
                Command::Log(m) => println!("[script] frame={frame} {m}"),
                Command::MemoryWarning => crate::platform::simulate_memory_warning(),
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
                Low::Raw(r) => g.feed(r),
                Low::KeyDown(k) => {
                    set_mod(kb, k, true);
                    kb.key(k, true, false);
                    if let Some(old) = crate::core::legacy_key(k) {
                        keys.push(old);
                    }
                }
                Low::KeyUp(k) => {
                    set_mod(kb, k, false);
                    kb.key(k, false, false);
                }
                Low::Text(t) => kb.text.push_str(&t),
                Low::PadDown(b) => self.pad.get_or_insert_with(pad_raw).buttons |= 1 << b as u32,
                Low::PadUp(b) => self.pad.get_or_insert_with(pad_raw).buttons &= !(1 << b as u32),
                Low::Stick(left, v) => {
                    let p = self.pad.get_or_insert_with(pad_raw);
                    if left {
                        p.left = v;
                    } else {
                        p.right = v;
                    }
                }
            }
        }
        after
    }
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
        // `#` inside a name or quoted text is not a comment; after a space it is.
        let s = parse("1 tap sound_fx#2 # the second one\n2 type \"C# notes\"\n3 tap \"Load game\"\n4 tap \"a,b\" #x").unwrap();
        assert_eq!(s[0].1, Command::Tap(Point::Named("sound_fx#2".into())));
        assert_eq!(s[1].1, Command::Type("C# notes".into()));
        assert_eq!(s[2].1, Command::Tap(Point::Named("Load game".into())));
        assert_eq!(s[3].1, Command::Tap(Point::Named("a,b".into())));
        assert_eq!(strip_comment("tap x # y"), "tap x ");
        assert_eq!(quote_name("load game"), "\"load game\"");
        assert_eq!(quote_name("sound_fx#2"), "sound_fx#2");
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
