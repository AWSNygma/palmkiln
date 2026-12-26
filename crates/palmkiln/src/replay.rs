//! Recordings as tests (feature `png`, on the Mac): play every input script in a folder and
//! compare the game's state and screenshots with what they were when the script was added.
//!
//! ```ignore
//! // tests/replays.rs
//! palmkiln::replay_tests!("tests/replays", my_game::MyGame::new());
//! ```
//!
//! - Record one with `PK_RECORD=tests/replays/shop.txt cargo run` and play; F12 marks a frame
//!   to check. Scripts written by hand work too, with `check` or `check shop_open` lines.
//!   Every replay is also checked at its end, half a second after the last command.
//! - The first `cargo test` writes `shop.expected/` (a JSON and a PNG for each check) and
//!   fails, so that someone looks at them; after that it compares.
//! - A failure says which values differ, and leaves the pictures and a difference image in
//!   `target/replays/shop/`. When the change is meant, `PK_UPDATE_GOLDEN=1 cargo test` accepts it.
//!
//! Each script plays in a process of its own, with a new save folder (a copy of `shop.data/`
//! when there is one: recording makes it from the saves it started with), no sound, no
//! network, and the screen, language and time of day the recording had. So a game replays
//! exactly if it steps by `ctx.dt` and takes its random seeds from itself, `Rng::from_time`
//! or `platform::now_unix`. When a replay fails and two runs of it differ as well, the
//! message says so, and from which frame.

use crate::json::Json;
use crate::platform::Config;
use std::path::{Path, PathBuf};

/// Settings for [`replay_tests!`](crate::replay_tests).
#[derive(Clone, Debug)]
pub struct Replays {
    /// What the game passes to `configure`. It has to be here too if it isn't the default:
    /// the flag prefix decides which flags keep a test away from real saves.
    pub config: Config,
    /// Channel differences up to this don't count (GPUs round differently).
    pub tolerance: u8,
    /// Share of pixels that may differ by more, 0..1.
    pub max_fraction: f64,
    /// Compare screenshots; the state is always compared.
    pub screenshots: bool,
    /// Values to leave out, by path: `"game.fps"`, `"game.enemies.*.id"`.
    pub ignore: &'static [&'static str],
    /// More environment variables for the game.
    pub env: &'static [(&'static str, &'static str)],
}

impl Default for Replays {
    fn default() -> Replays {
        Replays { config: Config::default(), tolerance: 4, max_fraction: 0.001, screenshots: true, ignore: &[], env: &[] }
    }
}

/// Make a test, `replays`, that plays every script in a folder of the crate: see
/// [`replay`](crate::replay).
///
/// ```ignore
/// palmkiln::replay_tests!("tests/replays", MyGame::new());
/// palmkiln::replay_tests!("tests/replays", MyGame::new(), Replays { config: my_game::CONFIG, ..Default::default() });
/// ```
#[macro_export]
macro_rules! replay_tests {
    ($dir:expr, $game:expr $(,)?) => {
        $crate::replay_tests!($dir, $game, $crate::replay::Replays::default());
    };
    ($dir:expr, $game:expr, $options:expr $(,)?) => {
        #[test]
        fn replays() {
            let dir = ::std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join($dir);
            $crate::replay::run(&dir, concat!(module_path!(), "::replays"), &$options, || $game);
        }
    };
}

/// Set for the process that plays one script: where it writes what it saw.
const OUT: &str = "PALMKILN_REPLAY_OUT";
/// Frames played after the last command.
const SETTLE: u64 = 30;

/// Play every script in `dir` and panic with what differs. `test` is the full path of the
/// `#[test]` function this is called from, which is run again in a new process for each
/// script. [`replay_tests!`](crate::replay_tests) fills it in.
pub fn run<G: crate::Game>(dir: &Path, test: &str, options: &Replays, game: impl FnOnce() -> G) {
    if let Err(e) = try_run(dir, test, options, game) {
        panic!("{e}");
    }
}

fn try_run<G: crate::Game>(dir: &Path, test: &str, options: &Replays, game: impl FnOnce() -> G) -> Result<(), String> {
    if let Some(out) = std::env::var_os(OUT) {
        play(Path::new(&out), options, game);
    }
    let mut scripts: Vec<PathBuf> = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "txt")).collect();
    scripts.sort();
    let var = |name: &str| std::env::var(format!("{}_{name}", options.config.env_prefix)).ok().filter(|v| !v.is_empty());
    if let Some(only) = var("REPLAY") {
        scripts.retain(|p| stem(p).contains(&only));
    }
    if scripts.is_empty() {
        return Err(format!("no scripts to replay in {}", dir.display()));
    }
    if !crate::gfx::tests_gpu() {
        return Ok(());
    }
    let update = var("UPDATE_GOLDEN").is_some();
    // Without the crate's name: how the test harness knows it.
    let test = test.split_once("::").map_or(test, |t| t.1);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4).min(scripts.len());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let Some(script) = scripts.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) else { return };
                if let Err(e) = one(script, test, options, update) {
                    failures.lock().unwrap_or_else(|e| e.into_inner()).push((stem(script), e));
                }
            });
        }
    });
    let mut failures = failures.into_inner().unwrap_or_else(|e| e.into_inner());
    if failures.is_empty() {
        return Ok(());
    }
    failures.sort();
    let mut msg = format!("{} of {} replays failed\n", failures.len(), scripts.len());
    for (name, e) in failures {
        msg.push_str(&format!("\n{name}: {}\n", e.trim_end().replace('\n', "\n  ")));
    }
    Err(msg)
}

fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

// ------------------------------------------------------------------ the process that plays

fn play<G: crate::Game>(out: &Path, options: &Replays, game: impl FnOnce() -> G) -> ! {
    crate::platform::configure(options.config);
    let game = game();
    let used = crate::platform::config();
    if used.env_prefix != options.config.env_prefix || used.data_dir_name != options.config.data_dir_name {
        eprintln!("the game configures itself as {used:?}: put that in Replays::config");
        std::process::exit(3);
    }
    let mut core = crate::app::headless_core(game);
    core.replay(out, SETTLE);
    std::process::exit(0)
}

// ------------------------------------------------------------------ the process that compares

/// A folder that is removed again, whatever happens.
struct Temp(PathBuf);

impl Temp {
    fn new() -> std::io::Result<Temp> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("pk-replay-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p)?;
        Ok(Temp(p))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let (p, t) = (e.path(), to.join(e.file_name()));
        if e.file_type()?.is_dir() {
            copy_dir(&p, &t)?;
        } else {
            std::fs::copy(&p, &t)?;
        }
    }
    Ok(())
}

/// Play `script` in a new process that writes into `out`.
fn spawn(script: &Path, test: &str, options: &Replays, out: &Path) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(out).map_err(io)?;
    let home = Temp::new().map_err(io)?;
    let data = home.0.join("saves");
    let seed = script.with_extension("data");
    if seed.is_dir() {
        copy_dir(&seed, &data).map_err(io)?;
    }
    let src = std::fs::read_to_string(script).map_err(io)?;
    let last = crate::script::parse(&src)?.last().map_or(0, |c| c.0);
    let prefix = options.config.env_prefix;
    let log = std::fs::File::create(out.join("log.txt")).map_err(io)?;
    let mut cmd = std::process::Command::new(std::env::current_exe().map_err(io)?);
    cmd.args([test, "--exact", "--include-ignored", "--nocapture", "--test-threads=1"]);
    // None of the flags this run was started with, and nowhere near the person's own files.
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy().into_owned();
        if k.strip_prefix(prefix).is_some_and(|r| r.starts_with('_') && r != "_ASSETS") {
            cmd.env_remove(k);
        }
    }
    cmd.env(OUT, out).env("HOME", &home.0);
    for (k, v) in [("INPUT", script.as_os_str()), ("DATA_DIR", data.as_os_str()), ("HEADLESS", "1".as_ref()), ("MUTE", "1".as_ref())] {
        cmd.env(format!("{prefix}_{k}"), v);
    }
    if crate::script::Setup::of(&src).lang.is_none() {
        cmd.env(format!("{prefix}_LANG"), "en");
    }
    cmd.envs(options.env.iter().copied()).stdin(std::process::Stdio::null()).stdout(log.try_clone().map_err(io)?).stderr(log);
    let mut child = cmd.spawn().map_err(io)?;
    let limit = std::time::Duration::from_secs(60 + last / 10);
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(io)? {
            break Some(s);
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    if status.is_some_and(|s| s.success()) && out.join("done").exists() {
        return Ok(());
    }
    let frame = std::fs::read_to_string(out.join("trace.txt")).unwrap_or_default().lines().count() + 1;
    let what = match status {
        None => format!("still in frame {frame} after {} s", limit.as_secs()),
        Some(s) if s.success() => format!("the game exited in frame {frame}, before the end of the script"),
        Some(s) => format!("crashed in frame {frame} ({s})"),
    };
    let log = std::fs::read_to_string(out.join("log.txt")).unwrap_or_default();
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    // A panic's message comes first and its backtrace may be long.
    let from = lines.iter().position(|l| l.contains("panicked at")).unwrap_or(lines.len().saturating_sub(12));
    Err(format!("{what}\n{}", lines[from..].iter().take(12).copied().collect::<Vec<_>>().join("\n")))
}

/// Play one script and compare.
fn one(script: &Path, test: &str, options: &Replays, update: bool) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let name = stem(script);
    let expected = script.with_extension("expected");
    let kept = report_dir().join(&name);
    let _ = std::fs::remove_dir_all(&kept);
    let temp = Temp::new().map_err(io)?;
    let out = temp.0.join("a");
    let played = spawn(script, test, options, &out);
    let errors = std::fs::read_to_string(out.join("errors.txt")).unwrap_or_default();
    if let Err(e) = played {
        return Err(if errors.is_empty() { e } else { format!("{errors}{e}") });
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let checks = names(&out);
    let known = names(&expected);
    if update {
        // Only what a replay writes, so a wrong path never takes anything else with it.
        for k in &known {
            let _ = std::fs::remove_file(expected.join(format!("{k}.json")));
            let _ = std::fs::remove_file(expected.join(format!("{k}.png")));
        }
    }
    let keep = |c: &str| -> std::io::Result<()> {
        std::fs::create_dir_all(&expected)?;
        for ext in if options.screenshots { &["json", "png"][..] } else { &["json"] } {
            std::fs::copy(out.join(format!("{c}.{ext}")), expected.join(format!("{c}.{ext}")))?;
        }
        Ok(())
    };
    let (mut problems, mut added) = (Vec::new(), Vec::new());
    for c in &checks {
        if update {
            keep(c).map_err(io)?;
        } else if !known.contains(c) {
            keep(c).map_err(io)?;
            added.push(c.clone());
        } else {
            problems.extend(compare(c, &out, &expected, &kept, options).map_err(|e| format!("{c}: {e}"))?);
        }
    }
    if !update {
        problems.extend(known.iter().filter(|k| !checks.contains(k)).map(|k| format!("{k}: in {} but the script no longer checks it", expected.display())));
    }
    if !added.is_empty() {
        problems.push(format!("new: wrote {} to {}. Look at them, then run again", added.join(", "), expected.display()));
    } else if !problems.is_empty() {
        // Is it the change under test, or a game that never plays the same way twice?
        let again = temp.0.join("b");
        let differs = match spawn(script, test, options, &again) {
            Err(_) => Some("it crashed the second time".to_string()),
            Ok(()) => first_difference(&out, &again).map(|f| format!("two runs of it differ, from frame {f} on")),
        };
        if let Some(d) = differs {
            problems.push(format!("this may not be a change in the game: {d}. Something in it doesn't come from the script, such as the clock, a random seed or a thread"));
        }
        problems.push(format!("if this is meant: {}_UPDATE_GOLDEN=1 {}_REPLAY='{name}' cargo test", options.config.env_prefix, options.config.env_prefix));
    }
    if problems.is_empty() { Ok(()) } else { Err(problems.join("\n")) }
}

/// The checks in a folder: its JSON files, by frame where they are numbers.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).map(|r| r.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).map(|p| stem(&p)).collect()).unwrap_or_default();
    v.sort_by_key(|n| (n.parse::<u64>().unwrap_or(u64::MAX), n.clone()));
    v
}

/// `target/replays`, or the temporary folder when the test isn't running from a target folder.
fn report_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.ancestors().find(|p| p.join("CACHEDIR.TAG").exists()).map_or_else(std::env::temp_dir, Path::to_path_buf).join("replays")
}

fn first_difference(a: &Path, b: &Path) -> Option<usize> {
    let read = |p: &Path| std::fs::read_to_string(p.join("trace.txt")).unwrap_or_default();
    let (a, b) = (read(a), read(b));
    let (n, m) = (a.lines().count(), b.lines().count());
    a.lines().zip(b.lines()).position(|(x, y)| x != y).or((n != m).then_some(n.min(m))).map(|i| i + 1)
}

/// What differs at one check, as lines to print.
fn compare(name: &str, out: &Path, expected: &Path, kept: &Path, options: &Replays) -> Result<Vec<String>, String> {
    use crate::image::Image;
    let io = |e: std::io::Error| e.to_string();
    let json = |d: &Path| -> Result<Json, String> { Json::parse(&std::fs::read_to_string(d.join(format!("{name}.json"))).map_err(io)?) };
    let mut diffs = Vec::new();
    json_diff(&json(expected)?, &json(out)?, &mut Vec::new(), options.ignore, &mut diffs);
    let more = diffs.len().saturating_sub(12);
    diffs.truncate(12);
    let mut lines: Vec<String> = diffs.into_iter().map(|d| format!("{name}: {d}")).collect();
    if more > 0 {
        lines.push(format!("{name}: and {more} more"));
    }
    if options.screenshots {
        let png = |d: &Path| -> Result<Image, String> { Image::from_png(&std::fs::read(d.join(format!("{name}.png"))).map_err(|e| format!("{name}.png: {e}"))?) };
        let (want, got) = (png(expected)?, png(out)?);
        let picture = if (want.w, want.h) != (got.w, got.h) {
            Some(format!("{}x{}, expected {}x{}", got.w, got.h, want.w, want.h))
        } else {
            let d = crate::testing::compare(&want, &got, options.tolerance);
            (d.fraction() > options.max_fraction).then(|| {
                let _ = std::fs::create_dir_all(kept);
                let _ = std::fs::write(kept.join(format!("{name}.diff.png")), crate::testing::diff_image(&want, &got).to_png());
                d.to_string()
            })
        };
        lines.extend(picture.map(|p| format!("{name}: picture: {p}")));
    }
    if !lines.is_empty() {
        std::fs::create_dir_all(kept).map_err(io)?;
        for (dir, what) in [(out, "actual"), (expected, "expected")] {
            for ext in ["json", "png"] {
                let _ = std::fs::copy(dir.join(format!("{name}.{ext}")), kept.join(format!("{name}.{what}.{ext}")));
            }
        }
        lines.push(format!("{name}: see {}", kept.display()));
    }
    Ok(lines)
}

/// The parts of `want` that `got` has differently, as `path: this, expected that`.
fn json_diff(want: &Json, got: &Json, path: &mut Vec<String>, ignore: &[&str], out: &mut Vec<String>) {
    let ignored = |i: &&str| {
        let mut parts = i.split('.');
        path.iter().all(|p| parts.next().is_some_and(|q| q == "*" || q == p)) && parts.next().is_none()
    };
    if !path.is_empty() && ignore.iter().any(ignored) {
        return;
    }
    let show = |v: &Json| {
        let s = v.to_string_compact();
        if s.chars().count() > 80 { s.chars().take(77).chain("...".chars()).collect() } else { s }
    };
    match (want, got) {
        (Json::Obj(a), Json::Obj(b)) => {
            for k in a.keys().chain(b.keys().filter(|k| !a.contains_key(*k))) {
                path.push(k.clone());
                json_diff(a.get(k).unwrap_or(&Json::Null), b.get(k).unwrap_or(&Json::Null), path, ignore, out);
                path.pop();
            }
        }
        (Json::Arr(a), Json::Arr(b)) => {
            if a.len() != b.len() {
                out.push(format!("{}: {} items, expected {}", path.join("."), b.len(), a.len()));
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                path.push(i.to_string());
                json_diff(x, y, path, ignore, out);
                path.pop();
            }
        }
        // Positions, mostly: a hundredth of a pixel is nothing.
        (Json::Num(a), Json::Num(b)) if (a - b).abs() <= 0.01f64.min(a.abs().max(b.abs()) * 1e-3) => {}
        (a, b) if a == b => {}
        (a, b) => out.push(format!("{}: {}, expected {}", path.join("."), show(b), show(a))),
    }
}

/// JSON a line per value, so that a change to it reads well in a diff; short arrays (points,
/// rectangles) stay on one.
pub(crate) fn pretty(v: &Json) -> String {
    fn go(v: &Json, indent: usize, out: &mut String) {
        let pad = |out: &mut String, n: usize| {
            out.push('\n');
            out.push_str(&"  ".repeat(n));
        };
        match v {
            Json::Obj(m) if !m.is_empty() => {
                out.push('{');
                for (i, (k, v)) in m.iter().enumerate() {
                    out.push_str(if i > 0 { "," } else { "" });
                    pad(out, indent + 1);
                    crate::json::write_str(out, k);
                    out.push_str(": ");
                    go(v, indent + 1, out);
                }
                pad(out, indent);
                out.push('}');
            }
            Json::Arr(a) if a.iter().any(|v| matches!(v, Json::Obj(_) | Json::Arr(_))) || a.len() > 8 => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    out.push_str(if i > 0 { "," } else { "" });
                    pad(out, indent + 1);
                    go(v, indent + 1, out);
                }
                pad(out, indent);
                out.push(']');
            }
            v => out.push_str(&v.to_string_compact()),
        }
    }
    let mut s = String::new();
    go(v, 0, &mut s);
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cam, Ctx, Filter, Frame, Game, Gesture, Rgba, TexId, Uv};

    /// Counts taps and draws a bar that long. `REPLAY_TEST` makes it misbehave.
    struct Tapper {
        taps: u32,
        tex: Option<TexId>,
        roll: u64,
        mode: String,
        loaded: Option<crate::assets::Pending<u32>>,
        /// The frame its background job was done in.
        ready: u32,
        frames: u32,
        loader: crate::assets::Loader,
    }

    impl Tapper {
        fn new() -> Tapper {
            Tapper { taps: 0, tex: None, roll: crate::Rng::from_time().next_u64() % 1_000_000, mode: std::env::var("REPLAY_TEST").unwrap_or_default(), loaded: None, ready: 0, frames: 0, loader: crate::assets::Loader::new(1) }
        }
    }

    impl Game for Tapper {
        fn init(&mut self, ctx: &mut Ctx) {
            self.tex = Some(ctx.gfx.create_texture(1, 1, &[255; 4], Filter::Nearest));
            let saves = crate::save::Slot::new("taps");
            self.taps = saves.load().unwrap().map_or(0, |s| s.data[0] as u32);
            self.loaded = Some(self.loader.load(|| {
                std::thread::sleep(std::time::Duration::from_millis(30));
                7
            }));
        }
        fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
            self.frames += 1;
            if self.ready == 0 && self.loaded.as_mut().is_some_and(|l| l.take().is_some()) {
                self.ready = self.frames;
            }
            let tapped = ctx.gestures.iter().any(|g| matches!(g, Gesture::Tap { .. }));
            match self.mode.as_str() {
                "double" if tapped => self.taps += 2,
                _ if tapped => self.taps += 1,
                "crash" if self.taps == 2 => panic!("two taps too many"),
                "exit" if self.taps == 2 => std::process::exit(0),
                "random" if self.frames == 9 => self.taps += std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_micros() % 9973 + 10,
                _ => {}
            }
            self.taps += ctx.mouse.wheel.y as u32 * 100;
            frame.ui = crate::camera::ui_uniform(ctx.screen);
            frame.layer(self.tex.unwrap(), Cam::Ui);
            let shade = if self.mode == "green" { Rgba::rgb(0, 255, 0) } else { Rgba::WHITE };
            frame.rect(0.0, 0.0, self.taps as f32 * 10.0, 20.0, Uv::FULL, shade);
            frame.target("bar", 0.0, 0.0, 100.0, 20.0);
        }
        fn inspect(&self) -> Option<String> {
            let lang = crate::platform::preferred_languages();
            Some(format!("{{\"taps\":{},\"roll\":{},\"ready\":{},\"lang\":\"{}\",\"now\":{}}}", self.taps, self.roll, self.ready, lang[0], crate::platform::now_unix()))
        }
    }

    const PLAIN: Replays = Replays { config: Config { data_dir_name: "Tapper", env_prefix: "TAP" }, tolerance: 4, max_fraction: 0.001, screenshots: true, ignore: &[], env: &[] };

    #[test]
    fn replays_notice_what_changed() {
        let test = concat!(module_path!(), "::replays_notice_what_changed");
        if std::env::var_os(OUT).is_some() {
            run(Path::new(""), test, &PLAIN, Tapper::new);
        }
        if !crate::gfx::tests_gpu() {
            return;
        }
        let temp = Temp::new().unwrap();
        let dir = temp.0.join("replays");
        std::fs::create_dir_all(&dir).unwrap();
        let go = |env: &'static [(&str, &str)], ignore: &'static [&str]| try_run(&dir, test, &Replays { env, ignore, ..PLAIN }, Tapper::new);
        assert!(go(&[], &[]).unwrap_err().contains("no scripts"));
        std::fs::write(dir.join("two taps.txt"), "# screen 320x100@2 safe 0,0,0,0 lang fr time 1700000000\n3 tap bar\n+3 tap bar\n+2 check\n+2 mouse 5,5 0,1 - 0,0\n+1 check after wheel\n").unwrap();
        // It starts from the saves beside it.
        crate::save::Slot::in_dir(&{ let d = dir.join("two taps.data"); std::fs::create_dir_all(&d).unwrap(); d }, "taps").write(1, &[0]).unwrap();
        let e = go(&[], &[]).unwrap_err();
        assert!(e.contains("new: wrote 8, after wheel, end"), "{e}");
        let expected = dir.join("two taps.expected");
        let state = std::fs::read_to_string(expected.join("8.json")).unwrap();
        for part in ["\"taps\": 2", "\"lang\": \"fr\"", "\"now\": 1700000000", "\"ready\": 1", "\"rect\": [0,0,100,20]"] {
            assert!(state.contains(part), "{part} in {state}");
        }
        assert!(std::fs::read_to_string(expected.join("after wheel.json")).unwrap().contains("\"taps\": 102"));
        // The same again, the time and the "random" roll with it.
        assert_eq!(go(&[], &[]), Ok(()));
        // The state, the picture, a crash, an early exit.
        let e = go(&[("REPLAY_TEST", "double")], &[]).unwrap_err();
        assert!(e.contains("8: game.taps: 4, expected 2") && e.contains("8: picture:") && !e.contains("two runs"), "{e}");
        let e = go(&[("REPLAY_TEST", "green")], &[]).unwrap_err();
        assert!(e.contains("8: picture:") && !e.contains("game.taps"), "{e}");
        let e = go(&[("REPLAY_TEST", "crash")], &[]).unwrap_err();
        assert!(e.contains("crashed in frame 8") && e.contains("two taps too many"), "{e}");
        assert!(go(&[("REPLAY_TEST", "exit")], &[]).unwrap_err().contains("exited in frame 8"));
        // A game that isn't repeatable is told apart from one that changed.
        let e = go(&[("REPLAY_TEST", "random")], &[]).unwrap_err();
        assert!(e.contains("two runs of it differ, from frame 9 on"), "{e}");
        // A script that can't be played as written, and a check taken out.
        let good = std::fs::read_to_string(dir.join("two taps.txt")).unwrap();
        std::fs::write(dir.join("two taps.txt"), good.replace("+3 tap bar", "+3 tap baz")).unwrap();
        assert!(go(&[], &[]).unwrap_err().contains("no target named 'baz'"));
        std::fs::write(dir.join("two taps.txt"), good.replace("+2 check\n", "+2 log here\n")).unwrap();
        assert!(go(&[], &[]).unwrap_err().contains("no longer checks it"));
    }

    #[test]
    fn json_differences_have_paths() {
        let p = |s: &str| Json::parse(s).unwrap();
        let a = p(r#"{"game":{"units":[{"id":1,"hp":10},{"id":2,"hp":5}],"fps":60},"x":100.0}"#);
        let b = p(r#"{"game":{"units":[{"id":7,"hp":10},{"id":8,"hp":4}],"fps":31,"new":true},"x":100.004}"#);
        let mut d = Vec::new();
        json_diff(&a, &b, &mut Vec::new(), &["game.fps", "game.units.*.id"], &mut d);
        assert_eq!(d, ["game.units.1.hp: 4, expected 5", "game.new: true, expected null"]);
        assert_eq!(p(&pretty(&a)), a);
        let mut d = Vec::new();
        json_diff(&p("[0.0001,0]"), &p("[0.0002,0]"), &mut Vec::new(), &[], &mut d);
        assert_eq!(d.len(), 1, "small numbers aren't all the same");
    }
}
