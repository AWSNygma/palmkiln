//! Where a frame's CPU time goes: name the parts of `Game::frame` and `PK_PERF=1` shows each
//! one's milliseconds in its panel and `[perf]` lines, and in dumps.
//!
//! ```ignore
//! {
//!     let _t = profile::scope("ai");
//!     self.world.think();
//! }
//! let path = profile::time("path", || grid.find_path(a, b));
//! ```
//!
//! Without `PK_PERF` a scope costs one flag check, so they can stay in a shipped game. A scope
//! entered several times in a frame adds up; one inside another counts in both. Main thread
//! only: scopes on other threads are ignored.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

static ON: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Entry {
    name: &'static str,
    /// Seconds this frame, and milliseconds a frame smoothed over about 20.
    now: f64,
    ms: f32,
}

thread_local! {
    /// `None` except on the thread that runs the frames.
    static ENTRIES: RefCell<Option<Vec<Entry>>> = const { RefCell::new(None) };
}

/// Times from here until it is dropped.
#[must_use = "the scope ends when this is dropped: bind it with `let _t = `"]
pub struct Scope(Option<(&'static str, Instant)>);

/// Time what follows, until the returned value is dropped, as `name`.
pub fn scope(name: &'static str) -> Scope {
    Scope(ON.load(Ordering::Relaxed).then(|| (name, Instant::now())))
}

/// Time `f` as `name`.
pub fn time<R>(name: &'static str, f: impl FnOnce() -> R) -> R {
    let _t = scope(name);
    f()
}

impl Drop for Scope {
    fn drop(&mut self) {
        let Some((name, start)) = self.0 else { return };
        let secs = start.elapsed().as_secs_f64();
        ENTRIES.with(|e| {
            if let Some(list) = e.borrow_mut().as_mut() {
                match list.iter_mut().find(|x| x.name == name) {
                    Some(x) => x.now += secs,
                    None => list.push(Entry { name, now: secs, ms: 0.0 }),
                }
            }
        });
    }
}

/// Start measuring, on this thread (`PK_PERF`).
pub(crate) fn enable() {
    ENTRIES.with(|e| {
        e.borrow_mut().get_or_insert_with(Vec::new);
    });
    ON.store(true, Ordering::Relaxed);
}

/// After `Game::frame`: fold this frame's times into the averages.
pub(crate) fn end_frame() {
    ENTRIES.with(|e| {
        for x in e.borrow_mut().iter_mut().flatten() {
            let ms = (x.now * 1000.0) as f32;
            x.ms = if x.ms == 0.0 { ms } else { x.ms * 0.95 + ms * 0.05 };
            x.now = 0.0;
        }
    });
}

/// Each scope and its milliseconds a frame (smoothed), the slowest first. Empty without
/// `PK_PERF`.
pub fn scopes() -> Vec<(&'static str, f32)> {
    let mut v: Vec<(&'static str, f32)> = ENTRIES.with(|e| e.borrow().iter().flatten().map(|x| (x.name, x.ms)).collect());
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_add_up_and_rank() {
        let busy = |ms: u64| std::thread::sleep(std::time::Duration::from_millis(ms));
        time("before", || busy(1));
        enable();
        assert!(scopes().is_empty(), "not measuring until asked");
        for _ in 0..2 {
            let _all = scope("all");
            time("a", || busy(2));
        }
        std::thread::spawn(|| time("elsewhere", || ())).join().unwrap();
        end_frame();
        let s = scopes();
        assert_eq!(s.iter().map(|x| x.0).collect::<Vec<_>>(), ["all", "a"]);
        assert!(s[1].1 >= 4.0 && s[0].1 >= s[1].1, "{s:?}");
        // A frame without it brings the average down.
        end_frame();
        assert!(scopes()[1].1 < s[1].1);
    }
}
