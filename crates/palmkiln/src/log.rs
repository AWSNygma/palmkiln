//! Logging for games and the engine: `log::info!`-style calls that write plain lines, or
//! one JSON object per line with `PK_LOG=json` (frame number, seconds, level, message), so
//! an agent can filter a run's output without guessing at formats. `PK_LOG=warn` hides
//! debug and info; `PK_LOG_FILE=path` writes to a file instead of stderr. Panics are
//! reported the same way once `log::install` has run (`palmkiln::run` calls it).

use std::io::Write;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// The frame the engine is on (set by the frame loop), for log lines.
static FRAME: AtomicU64 = AtomicU64::new(0);
/// Lowest level written; 255 until read from the flags.
static MIN: AtomicU8 = AtomicU8::new(255);

struct Sink {
    json: bool,
    file: Option<std::fs::File>,
}

fn sink() -> &'static Mutex<Sink> {
    static SINK: OnceLock<Mutex<Sink>> = OnceLock::new();
    SINK.get_or_init(|| {
        let mode = crate::platform::engine_env("LOG").unwrap_or_default().to_ascii_lowercase();
        let file = crate::platform::engine_env("LOG_FILE").and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
        Mutex::new(Sink { json: mode.split(',').any(|m| m == "json"), file })
    })
}

fn min_level() -> u8 {
    let m = MIN.load(Ordering::Relaxed);
    if m != 255 {
        return m;
    }
    let mode = crate::platform::engine_env("LOG").unwrap_or_default().to_ascii_lowercase();
    let lvl = if mode.contains("debug") {
        Level::Debug
    } else if mode.contains("error") {
        Level::Error
    } else if mode.contains("warn") {
        Level::Warn
    } else {
        Level::Info
    };
    MIN.store(lvl as u8, Ordering::Relaxed);
    lvl as u8
}

/// Called by the frame loop.
pub(crate) fn set_frame(n: u64) {
    FRAME.store(n, Ordering::Relaxed);
}

/// The frame number log lines carry.
pub fn frame() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

fn secs() -> f64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}

/// Write `msg` at `level` from `target` (a module or system name, may be empty).
pub fn write(level: Level, target: &str, msg: &str) {
    if (level as u8) < min_level() {
        return;
    }
    let line = format_line(level, target, msg, frame(), secs(), sink().lock().map(|s| s.json).unwrap_or(false));
    if let Ok(mut s) = sink().lock() {
        match s.file.as_mut() {
            Some(f) => {
                let _ = writeln!(f, "{line}");
            }
            None => eprintln!("{line}"),
        }
    }
}

fn format_line(level: Level, target: &str, msg: &str, frame: u64, secs: f64, json: bool) -> String {
    if json {
        let mut s = String::new();
        let mut w = crate::json::ObjWriter::new(&mut s);
        w.num("frame", frame as f64).num("t", (secs * 1000.0).round() / 1000.0).str("level", level.name());
        if !target.is_empty() {
            w.str("target", target);
        }
        w.str("msg", msg);
        w.end();
        s
    } else if target.is_empty() {
        format!("[{}] {msg}", level.name())
    } else {
        format!("[{}] {target}: {msg}", level.name())
    }
}

pub fn debug(msg: impl AsRef<str>) {
    write(Level::Debug, "", msg.as_ref());
}
pub fn info(msg: impl AsRef<str>) {
    write(Level::Info, "", msg.as_ref());
}
pub fn warn(msg: impl AsRef<str>) {
    write(Level::Warn, "", msg.as_ref());
}
pub fn error(msg: impl AsRef<str>) {
    write(Level::Error, "", msg.as_ref());
}

/// Report panics through the log (once; `palmkiln::run` calls this). With `PK_LOG=json` a
/// panic is one `{"level":"panic",...}` line with its message and location.
pub fn install() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        let (json, file) = sink().lock().map(|s| (s.json, s.file.is_some())).unwrap_or((false, false));
        // Plain logs to stderr: the standard panic message is already the right line.
        if !json && !file {
            return;
        }
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
            let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            let line = if json {
                let mut s = String::new();
                let mut w = crate::json::ObjWriter::new(&mut s);
                w.num("frame", frame() as f64).str("level", "panic").str("msg", &msg).str("at", &at);
                w.end();
                s
            } else {
                format!("[panic] {msg} at {at}")
            };
            // Into the log file when there is one (and stderr as usual from the default hook).
            match sink().try_lock() {
                Ok(mut s) => match s.file.as_mut() {
                    Some(f) => {
                        let _ = writeln!(f, "{line}");
                    }
                    None => eprintln!("{line}"),
                },
                Err(_) => eprintln!("{line}"),
            }
            previous(info);
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_plain_or_json() {
        assert_eq!(format_line(Level::Warn, "", "low fuel", 3, 1.0, false), "[warn] low fuel");
        assert_eq!(format_line(Level::Info, "save", "ok", 3, 1.0, false), "[info] save: ok");
        let j = format_line(Level::Error, "net", "a \"quote\"", 42, 1.23456, true);
        let v = crate::json::Json::parse(&j).unwrap();
        assert_eq!(v.get("frame").and_then(|f| f.as_f64()), Some(42.0));
        assert_eq!(v.get("t").and_then(|f| f.as_f64()), Some(1.235));
        assert_eq!(v.get("msg").and_then(|f| f.as_str()), Some("a \"quote\""));
        assert_eq!(v.get("target").and_then(|f| f.as_str()), Some("net"));
    }
}
