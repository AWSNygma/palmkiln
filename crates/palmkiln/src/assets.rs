//! Finding and loading the files a game ships, off the main thread.
//!
//! [`asset_dir`] is the folder the game's files are in: the app bundle on iOS (Xcode copies
//! resources next to the executable), and on the Mac `<prefix>_ASSETS` if set, else an
//! `assets` folder next to the executable or in the working directory or a parent of it
//! (so `cargo run` from anywhere in the repo finds it).
//!
//! [`Loader`] runs decoding on worker threads and hands results back on the main thread,
//! so loading music, models or images doesn't stall frames:
//!
//! ```ignore
//! let music = loader.load(|| Clip::decode(&std::fs::read(asset_path("music/camp.flac"))?));
//! // each frame:
//! if let Some(Ok(clip)) = music.take() { self.audio.add_clip(clip, 1, 1.0); }
//! ```

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

/// The folder the game's shipped files are in (see the module docs).
pub fn asset_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(find_asset_dir).clone()
}

fn find_asset_dir() -> PathBuf {
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "ios") {
        // Resources sit at the bundle root, next to the executable.
        let nested = exe_dir.join("assets");
        return if nested.is_dir() { nested } else { exe_dir };
    }
    if let Some(d) = crate::platform::engine_env("ASSETS") {
        return PathBuf::from(d);
    }
    let mut candidates = vec![exe_dir.join("assets"), exe_dir.join("../Resources/assets")];
    if let Ok(mut cwd) = std::env::current_dir() {
        loop {
            candidates.push(cwd.join("assets"));
            if !cwd.pop() {
                break;
            }
        }
    }
    candidates.into_iter().find(|p| p.is_dir()).unwrap_or_else(|| PathBuf::from("assets"))
}

/// `asset_dir()` joined with a relative path.
pub fn asset_path(rel: impl AsRef<Path>) -> PathBuf {
    asset_dir().join(rel)
}

/// Read a shipped file.
pub fn read_asset(rel: impl AsRef<Path>) -> std::io::Result<Vec<u8>> {
    let p = asset_path(&rel);
    std::fs::read(&p).map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", p.display())))
}

type Job = Box<dyn FnOnce() + Send>;

/// A pool of worker threads for loading and decoding.
pub struct Loader {
    tx: Option<Sender<Job>>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl Loader {
    /// `threads` workers (1 to 8; 2 suits a phone).
    pub fn new(threads: usize) -> Loader {
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let workers = (0..threads.clamp(1, 8))
            .map(|i| {
                let rx = rx.clone();
                std::thread::Builder::new()
                    .name(format!("palmkiln-loader-{i}"))
                    .spawn(move || loop {
                        let job = match rx.lock() {
                            Ok(r) => r.recv(),
                            Err(_) => return,
                        };
                        match job {
                            Ok(j) => j(),
                            Err(_) => return,
                        }
                    })
                    .expect("loader thread")
            })
            .collect();
        Loader { tx: Some(tx), workers }
    }

    /// Whether a job that panics is caught (its `Pending` reports `failed()` and the worker
    /// carries on). False when the game is built with `panic = "abort"`, as the `hello`
    /// template's release profile is: there a panic anywhere ends the app.
    pub const CATCHES_PANICS: bool = cfg!(panic = "unwind");

    /// Run `f` on a worker; poll the returned handle each frame. Return a `Result` for files
    /// that may be bad: a panic is only caught when `CATCHES_PANICS`. While recording input,
    /// and in replays, `f` runs before this returns, so that both take the same frames.
    pub fn load<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Pending<T> {
        let (tx, rx) = channel();
        let job: Job = Box::new(move || {
            if let Ok(v) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
                let _ = tx.send(v);
            }
            // On a panic `tx` drops unsent, which the `Pending` sees as a failure.
        });
        if crate::platform::repeatable().is_some() {
            // On a thread it would be ready in a different frame each time.
            job();
        } else if let Some(q) = &self.tx {
            let _ = q.send(job);
        }
        Pending { rx, done: None, failed: false, received: false }
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.tx = None;
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

/// Hot reload while developing: watch files and learn which changed, so the game can
/// reload a texture, a string table or a sprite shader (`Renderer::replace_sprite_shader`)
/// without restarting. Polls modification times at most four times a second. The app
/// bundle on iOS doesn't change, so there it never reports anything.
///
/// ```ignore
/// let mut watch = Watcher::new();
/// watch.add(asset_path("shaders/water.wgsl"));
/// // each frame:
/// for p in watch.changed() { ctx.gfx.replace_sprite_shader(water, &std::fs::read_to_string(p)?)?; }
/// ```
#[derive(Debug)]
pub struct Watcher {
    files: Vec<(PathBuf, Option<std::time::SystemTime>)>,
    last: Option<std::time::Instant>,
    /// Seconds between looks at the files.
    pub interval: f32,
}

impl Default for Watcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Watcher {
    pub fn new() -> Watcher {
        Watcher { files: Vec::new(), last: None, interval: 0.25 }
    }

    /// Watch a file (a file that doesn't exist yet counts as changed when it appears).
    pub fn add(&mut self, path: impl Into<PathBuf>) {
        let p = path.into();
        if !self.files.iter().any(|f| f.0 == p) {
            let t = modified(&p);
            self.files.push((p, t));
        }
    }

    /// Files changed since the last call that returned them (empty between looks).
    pub fn changed(&mut self) -> Vec<PathBuf> {
        if cfg!(target_os = "ios") || self.files.is_empty() {
            return Vec::new();
        }
        let now = std::time::Instant::now();
        if self.last.is_some_and(|l| now.duration_since(l).as_secs_f32() < self.interval) {
            return Vec::new();
        }
        self.last = Some(now);
        let mut out = Vec::new();
        for (p, t) in &mut self.files {
            let m = modified(p);
            if m != *t && m.is_some() {
                out.push(p.clone());
            }
            *t = m;
        }
        out
    }
}

fn modified(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// A result that will arrive from a [`Loader`].
pub struct Pending<T> {
    rx: Receiver<T>,
    done: Option<T>,
    failed: bool,
    received: bool,
}

impl<T> Pending<T> {
    /// Arrived (does not block).
    pub fn ready(&mut self) -> bool {
        if self.done.is_none() && !self.failed && !self.received {
            match self.rx.try_recv() {
                Ok(v) => {
                    self.done = Some(v);
                    self.received = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.failed = true,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        self.done.is_some()
    }

    /// The job panicked (see `Loader::CATCHES_PANICS`): nothing will arrive.
    pub fn failed(&mut self) -> bool {
        self.ready();
        self.failed
    }

    /// The result once, when it has arrived.
    pub fn take(&mut self) -> Option<T> {
        self.ready();
        self.done.take()
    }

    /// Wait for it (loading screens, tests).
    pub fn wait(mut self) -> Option<T> {
        self.done.take().or_else(|| self.rx.recv().ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_off_thread_and_hands_back() {
        let l = Loader::new(2);
        let main = std::thread::current().id();
        let mut a = l.load(move || (std::thread::current().id() != main, 6 * 7));
        let b = l.load(|| "second".to_string());
        assert_eq!(b.wait().as_deref(), Some("second"));
        let mut got = None;
        for _ in 0..200 {
            if let Some(v) = a.take() {
                got = Some(v);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(got, Some((true, 42)));
        assert!(a.take().is_none(), "taken once");
        assert!(!a.failed());
        // A job that panics reports failure, and the worker carries on.
        let one = Loader::new(1);
        let mut bad = one.load(|| -> u32 { panic!("decode failed") });
        let next = one.load(|| 5u32);
        assert_eq!(next.wait(), Some(5));
        assert!(bad.failed() && bad.take().is_none());
    }

    #[test]
    fn watcher_reports_changed_files_once() {
        let dir = std::env::temp_dir().join(format!("pk-watch-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let (a, b) = (dir.join("a.wgsl"), dir.join("b.json"));
        std::fs::write(&a, "1").unwrap();
        let mut w = Watcher::new();
        w.interval = 0.0;
        w.add(&a);
        w.add(&b);
        assert!(w.changed().is_empty(), "nothing changed yet");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&a, "2").unwrap();
        std::fs::write(&b, "{}").unwrap();
        let mut got = w.changed();
        got.sort();
        assert_eq!(got, vec![a.clone(), b.clone()]);
        assert!(w.changed().is_empty(), "reported once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn asset_dir_falls_back_sensibly() {
        // In the repo there is no top-level `assets`; the fallback is a relative path.
        let d = asset_dir();
        assert!(d.ends_with("assets") || d.is_dir());
        assert!(asset_path("a/b.png").ends_with("a/b.png"));
    }
}
