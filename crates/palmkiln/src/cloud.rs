//! iCloud storage for saves: a small key-value store (records, achievements, and which
//! saved game is newest) and a document folder (the saved game itself).
//!
//! - iOS: `NSUbiquitousKeyValueStore` and the app's iCloud container (`Documents/`).
//! - Desktop: `PK_CLOUD_DIR=<dir>` keeps both in a plain folder, so two dev hosts with
//!   different `PK_DATA_DIR`s can sync through it.
//! - Otherwise cloud is unavailable and every call is a no-op.
//!
//! Writes run on one background thread, in the order they were made, so a save file is
//! always in iCloud before the key that points at it. Reads are synchronous and cheap.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

/// State of a file in the cloud folder.
#[derive(Debug, PartialEq, Eq)]
pub enum Fetch {
    /// Downloaded; here are its bytes.
    Ready(Vec<u8>),
    /// Known or expected, but not downloaded yet (a download has been asked for).
    Pending,
    /// Cloud is off or unavailable.
    Missing,
}

pub(crate) trait Backend: Send + Sync {
    fn available(&self) -> bool;
    fn get(&self, key: &str) -> Option<String>;
    fn keys(&self) -> Vec<String>;
    fn set(&self, key: &str, value: Option<&str>);
    fn sync(&self);
    /// Resolve the document folder. May block (iOS asks iCloud), so only the worker calls it.
    fn resolve_docs(&self) -> Option<PathBuf>;
    fn put(&self, docs: &std::path::Path, name: &str, bytes: &[u8]) -> std::io::Result<()>;
    fn fetch(&self, docs: &std::path::Path, name: &str) -> Fetch;
    fn remove(&self, docs: &std::path::Path, name: &str);
    /// True when another device changed something (or the account changed). Clears the flag.
    fn take_changed(&self) -> bool;
}

enum Job {
    Set(String, Option<String>),
    /// Upload a file, then set these keys.
    Put(String, Vec<u8>, Vec<(String, String)>),
    Remove(String),
}

struct Cloud {
    backend: Box<dyn Backend>,
    tx: Mutex<mpsc::Sender<Job>>,
}

static CLOUD: OnceLock<Option<Cloud>> = OnceLock::new();
static DOCS: Mutex<Option<PathBuf>> = Mutex::new(None);
static DOCS_TRIED: AtomicBool = AtomicBool::new(false);
static QUEUED: AtomicUsize = AtomicUsize::new(0);

fn backend() -> Option<Box<dyn Backend>> {
    #[cfg(target_os = "ios")]
    {
        Some(Box::new(crate::ios::ICloud::new()))
    }
    #[cfg(not(target_os = "ios"))]
    {
        crate::platform::engine_env("CLOUD_DIR").map(|d| Box::new(DirBackend::new(PathBuf::from(d))) as Box<dyn Backend>)
    }
}

fn cloud() -> Option<&'static Cloud> {
    CLOUD.get().and_then(|c| c.as_ref())
}

/// Start cloud storage (once; later calls do nothing). Call on the main thread at launch.
pub fn start() {
    CLOUD.get_or_init(|| {
        let backend = backend()?;
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("cloud".into())
            .spawn(move || worker(rx))
            .ok()?;
        Some(Cloud { backend, tx: Mutex::new(tx) })
    });
}

fn worker(rx: mpsc::Receiver<Job>) {
    // Wait for `start` to finish publishing CLOUD.
    let c = loop {
        if let Some(c) = CLOUD.get() {
            break c.as_ref();
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let Some(c) = c else { return };
    resolve(c);
    for job in rx {
        match job {
            Job::Set(k, v) => c.backend.set(&k, v.as_deref()),
            Job::Put(name, bytes, then) => {
                let docs = resolve(c);
                match docs.map(|d| c.backend.put(&d, &name, &bytes)) {
                    Some(Ok(())) => {
                        for (k, v) in then {
                            c.backend.set(&k, Some(&v));
                        }
                        c.backend.sync();
                    }
                    Some(Err(e)) => eprintln!("[cloud] upload of {name} failed: {e}"),
                    None => eprintln!("[cloud] no iCloud folder; {name} not uploaded"),
                }
            }
            Job::Remove(name) => {
                if let Some(d) = resolve(c) {
                    c.backend.remove(&d, &name);
                }
            }
        }
        if QUEUED.fetch_sub(1, Ordering::AcqRel) == 1 {
            // Nothing left to send: give back any background time asked for.
            #[cfg(target_os = "ios")]
            crate::ios::end_background();
        }
    }
}

/// The document folder, resolving it if that hasn't been done (worker thread only).
fn resolve(c: &Cloud) -> Option<PathBuf> {
    if let Some(d) = DOCS.lock().ok()?.clone() {
        return Some(d);
    }
    let d = c.backend.resolve_docs();
    DOCS_TRIED.store(true, Ordering::Release);
    if let Ok(mut g) = DOCS.lock() {
        g.clone_from(&d);
    }
    d
}

fn queue(job: Job) {
    if let Some(c) = cloud() {
        QUEUED.fetch_add(1, Ordering::AcqRel);
        if c.tx.lock().map(|tx| tx.send(job).is_err()).unwrap_or(true) {
            QUEUED.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Signed in to iCloud (and the app is allowed to use it).
pub fn available() -> bool {
    cloud().is_some_and(|c| c.backend.available())
}

pub fn get(key: &str) -> Option<String> {
    cloud()?.backend.get(key)
}

/// Every key in the store.
pub fn keys() -> Vec<String> {
    cloud().map(|c| c.backend.keys()).unwrap_or_default()
}

/// Set a key (queued behind earlier writes).
pub fn set(key: &str, value: &str) {
    queue(Job::Set(key.into(), Some(value.into())));
}

pub fn remove_key(key: &str) {
    queue(Job::Set(key.into(), None));
}

/// Upload `bytes` as `name` in the cloud folder, then set `then` (queued).
pub fn put(name: &str, bytes: Vec<u8>, then: Vec<(String, String)>) {
    queue(Job::Put(name.into(), bytes, then));
}

/// Delete `name` from the cloud folder (queued).
pub fn remove(name: &str) {
    queue(Job::Remove(name.into()));
}

/// The file `name` from the cloud folder, asking for a download if it isn't local yet.
pub fn fetch(name: &str) -> Fetch {
    let Some(c) = cloud() else { return Fetch::Missing };
    if !c.backend.available() {
        return Fetch::Missing;
    }
    let docs = DOCS.lock().ok().and_then(|g| g.clone());
    match docs {
        Some(d) => c.backend.fetch(&d, name),
        None if DOCS_TRIED.load(Ordering::Acquire) => Fetch::Missing,
        None => Fetch::Pending,
    }
}

/// Another device changed something since the last call.
pub fn take_changed() -> bool {
    cloud().is_some_and(|c| c.backend.take_changed())
}

/// Ask the system to sync the key-value store soon (after resume).
pub fn sync() {
    if let Some(c) = cloud() {
        c.backend.sync();
    }
}

/// The app is leaving the screen: if writes are still queued, ask iOS for time to finish
/// them (ended as soon as the queue is empty). Call on the main thread.
pub fn finish_in_background() {
    #[cfg(target_os = "ios")]
    if !idle() {
        crate::ios::begin_background();
        // The queue may have emptied in between.
        if idle() {
            crate::ios::end_background();
        }
    }
}

/// No writes waiting (for tests and the desktop host).
pub fn idle() -> bool {
    QUEUED.load(Ordering::Acquire) == 0
}

// ------------------------------------------------------------------ desktop folder backend

/// `<dir>/kv/<key>` files for the key-value store and `<dir>/docs/` for documents.
#[cfg(not(target_os = "ios"))]
pub(crate) struct DirBackend {
    dir: PathBuf,
    seen: Mutex<Option<std::time::SystemTime>>,
}

#[cfg(not(target_os = "ios"))]
impl DirBackend {
    pub(crate) fn new(dir: PathBuf) -> DirBackend {
        let _ = std::fs::create_dir_all(dir.join("kv"));
        let _ = std::fs::create_dir_all(dir.join("docs"));
        DirBackend { dir, seen: Mutex::new(None) }
    }

    fn key_path(&self, key: &str) -> PathBuf {
        let safe: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' }).collect();
        self.dir.join("kv").join(safe)
    }

    fn newest(&self) -> Option<std::time::SystemTime> {
        let mut t = None;
        for sub in ["kv", "docs"] {
            for e in std::fs::read_dir(self.dir.join(sub)).ok()?.flatten() {
                let m = e.metadata().ok()?.modified().ok()?;
                t = Some(t.map_or(m, |x: std::time::SystemTime| x.max(m)));
            }
            // A removed file changes the folder's own time.
            if let Ok(m) = std::fs::metadata(self.dir.join(sub)).and_then(|m| m.modified()) {
                t = Some(t.map_or(m, |x: std::time::SystemTime| x.max(m)));
            }
        }
        t
    }
}

#[cfg(not(target_os = "ios"))]
impl Backend for DirBackend {
    fn available(&self) -> bool {
        true
    }
    fn get(&self, key: &str) -> Option<String> {
        std::fs::read_to_string(self.key_path(key)).ok()
    }
    fn keys(&self) -> Vec<String> {
        std::fs::read_dir(self.dir.join("kv"))
            .map(|r| r.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| !n.ends_with(".tmp")).collect())
            .unwrap_or_default()
    }
    fn set(&self, key: &str, value: Option<&str>) {
        let p = self.key_path(key);
        match value {
            Some(v) => {
                let _ = crate::platform::write_atomic(&p, v.as_bytes());
            }
            None => {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    fn sync(&self) {}
    fn resolve_docs(&self) -> Option<PathBuf> {
        Some(self.dir.join("docs"))
    }
    fn put(&self, docs: &std::path::Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        crate::platform::write_atomic(&docs.join(name), bytes)
    }
    fn fetch(&self, docs: &std::path::Path, name: &str) -> Fetch {
        match std::fs::read(docs.join(name)) {
            Ok(b) => Fetch::Ready(b),
            Err(_) => Fetch::Pending,
        }
    }
    fn remove(&self, docs: &std::path::Path, name: &str) {
        let _ = std::fs::remove_file(docs.join(name));
    }
    fn take_changed(&self) -> bool {
        // Poll the folder: anything newer than last time counts as a change.
        let now = self.newest();
        let Ok(mut seen) = self.seen.lock() else { return false };
        let changed = now.is_some() && now != *seen;
        *seen = now;
        changed
    }
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use super::*;

    #[test]
    fn folder_backend_keys_documents_and_changes() {
        // The backend on its own (the global `start` reads PK_CLOUD_DIR once per process).
        let dir = std::env::temp_dir().join(format!("pk-cloud-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let b = DirBackend::new(dir.clone());
        assert!(b.available());
        assert!(!b.take_changed() || !b.take_changed(), "settles after the first look");
        b.set("best/score", Some("1200"));
        assert_eq!(b.get("best/score").as_deref(), Some("1200"), "unsafe key characters are mapped");
        assert_eq!(b.keys(), vec!["best_score".to_string()]);
        let docs = b.resolve_docs().unwrap();
        assert_eq!(b.fetch(&docs, "colony.sav"), Fetch::Pending, "not there yet");
        b.put(&docs, "colony.sav", b"v1").unwrap();
        assert_eq!(b.fetch(&docs, "colony.sav"), Fetch::Ready(b"v1".to_vec()));
        // Another "device" writing into the folder shows up as a change.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = b.take_changed();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let other = DirBackend::new(dir.clone());
        other.put(&docs, "colony.sav", b"v2").unwrap();
        assert!(b.take_changed());
        assert!(!b.take_changed());
        assert_eq!(b.fetch(&docs, "colony.sav"), Fetch::Ready(b"v2".to_vec()));
        b.remove(&docs, "colony.sav");
        b.set("best/score", None);
        assert!(b.keys().is_empty());
        // No temporary files are left behind.
        assert!(std::fs::read_dir(&docs).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
