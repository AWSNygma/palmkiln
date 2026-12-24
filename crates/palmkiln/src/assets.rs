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

    /// Run `f` on a worker; poll the returned handle each frame.
    pub fn load<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Pending<T> {
        let (tx, rx) = channel();
        let job: Job = Box::new(move || {
            let _ = tx.send(f());
        });
        if let Some(q) = &self.tx {
            let _ = q.send(job);
        }
        Pending { rx, done: None }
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

/// A result that will arrive from a [`Loader`].
pub struct Pending<T> {
    rx: Receiver<T>,
    done: Option<T>,
}

impl<T> Pending<T> {
    /// Arrived (does not block).
    pub fn ready(&mut self) -> bool {
        if self.done.is_none() {
            self.done = self.rx.try_recv().ok();
        }
        self.done.is_some()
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
    }

    #[test]
    fn asset_dir_falls_back_sensibly() {
        // In the repo there is no top-level `assets`; the fallback is a relative path.
        let d = asset_dir();
        assert!(d.ends_with("assets") || d.is_dir());
        assert!(asset_path("a/b.png").ends_with("a/b.png"));
    }
}
