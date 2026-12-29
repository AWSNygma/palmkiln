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
/// Names of uploads that failed, for `take_failed`.
static FAILED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn failed(name: &str, why: &str) {
    crate::log::warn(format!("[cloud] {name} not uploaded: {why}"));
    if let Ok(mut f) = FAILED.lock() {
        if !f.iter().any(|n| n == name) {
            f.push(name.to_string());
        }
    }
}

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
        run(c, job);
        if QUEUED.fetch_sub(1, Ordering::AcqRel) == 1 {
            // Nothing left to send: give back any background time asked for.
            #[cfg(target_os = "ios")]
            crate::ios::end_background();
        }
    }
}

/// Whether some key's value names the file (as a word in it, as `put`'s `then` leaves it).
fn pointed_at(b: &dyn Backend, name: &str) -> bool {
    b.keys().iter().filter_map(|k| b.get(k)).any(|v| v.split([' ', ',', ';', '\n', '\t']).any(|w| w == name))
}

fn run(c: &Cloud, job: Job) {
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
                Some(Err(e)) => failed(&name, &e.to_string()),
                None => failed(&name, "no iCloud folder"),
            }
        }
        Job::Remove(name) => {
            // A game puts the new save, then removes the one before it. If the new one
            // didn't get there, the key still names the old one: it is the only copy.
            if pointed_at(&*c.backend, &name) {
                crate::log::warn(format!("[cloud] {name} kept: a key still names it"));
            } else if let Some(d) = resolve(c) {
                c.backend.remove(&d, &name);
            }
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

/// Files whose `put` failed since the last call (iCloud full or signed out), each once: `put`
/// them again later. The copy already in iCloud, and the keys pointing at it, are untouched.
pub fn take_failed() -> Vec<String> {
    FAILED.lock().map(|mut f| std::mem::take(&mut *f)).unwrap_or_default()
}

/// Delete `name` from the cloud folder (queued). Kept while a key's value names it, so the
/// save before stays when the upload meant to follow it failed; point the key elsewhere first
/// (`put` does).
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

/// Put the file `from` in place of `to`, which exists, as Apple asks for files in iCloud: a
/// coordinated write, so the sync daemon sees one new version of the same document rather
/// than a delete and a new file. On an error `to` still has its old contents.
#[cfg(any(target_os = "ios", target_os = "macos"))]
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) fn replace_coordinated(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    let other = |m: &str| std::io::Error::other(m.to_string());
    let class = |n| AnyClass::get(n).ok_or_else(|| other("no Foundation"));
    let (ns_string, ns_url, coordinator, manager) = (class(c"NSString")?, class(c"NSURL")?, class(c"NSFileCoordinator")?, class(c"NSFileManager")?);
    let url = |p: &std::path::Path| -> std::io::Result<Retained<AnyObject>> {
        let c = std::ffi::CString::new(p.to_string_lossy().as_bytes())?;
        unsafe {
            let s: Retained<AnyObject> = msg_send![ns_string, stringWithUTF8String: c.as_ptr()];
            Ok(msg_send![ns_url, fileURLWithPath: &*s])
        }
    };
    let describe = |e: *mut AnyObject, or: &str| -> String {
        let text: *const std::ffi::c_char = unsafe {
            if e.is_null() {
                return or.to_string();
            }
            let d: *mut AnyObject = msg_send![e, localizedDescription];
            if d.is_null() { std::ptr::null() } else { msg_send![d, UTF8String] }
        };
        if text.is_null() { or.to_string() } else { unsafe { std::ffi::CStr::from_ptr(text) }.to_string_lossy().into_owned() }
    };
    objc2::rc::autoreleasepool(|_| {
        let (from, to) = (url(from)?, url(to)?);
        // The block runs before `coordinate...` returns, or not at all.
        let result = std::cell::RefCell::new(Err("the write was not granted".to_string()));
        let write = block2::StackBlock::new(|at: *mut AnyObject| {
            let mut err: *mut AnyObject = std::ptr::null_mut();
            let none: *mut AnyObject = std::ptr::null_mut();
            let no_url: *mut *mut AnyObject = std::ptr::null_mut();
            let ok: bool = unsafe {
                let m: Retained<AnyObject> = msg_send![manager, defaultManager];
                msg_send![&*m, replaceItemAtURL: at, withItemAtURL: &*from, backupItemName: none, options: 0usize, resultingItemURL: no_url, error: &mut err]
            };
            *result.borrow_mut() = if ok { Ok(()) } else { Err(describe(err, "replace failed")) };
        });
        let mut err: *mut AnyObject = std::ptr::null_mut();
        unsafe {
            let none: *mut AnyObject = std::ptr::null_mut();
            let alloc: objc2::rc::Allocated<AnyObject> = msg_send![coordinator, alloc];
            let c: Retained<AnyObject> = msg_send![alloc, initWithFilePresenter: none];
            // NSFileCoordinatorWritingForReplacing.
            let _: () = msg_send![&*c, coordinateWritingItemAtURL: &*to, options: 8usize, error: &mut err, byAccessor: &*write];
        }
        if !err.is_null() {
            return Err(other(&describe(err, "not coordinated")));
        }
        let r = result.borrow().clone();
        r.map_err(|e| other(&e))
    })
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_replace_keeps_the_old_file() {
        let dir = std::env::temp_dir().join(format!("pk-replace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("new save.sav"), dir.join("colony.sav"));
        std::fs::write(&to, b"v1").unwrap();
        assert!(replace_coordinated(&from, &to).is_err(), "nothing to put there");
        assert_eq!(std::fs::read(&to).unwrap(), b"v1");
        std::fs::write(&from, b"v2").unwrap();
        replace_coordinated(&from, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"v2");
        assert!(!from.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder backend whose uploads fail when told to.
    struct Flaky(DirBackend, std::sync::Arc<AtomicBool>);

    impl Backend for Flaky {
        fn available(&self) -> bool {
            true
        }
        fn get(&self, key: &str) -> Option<String> {
            self.0.get(key)
        }
        fn keys(&self) -> Vec<String> {
            self.0.keys()
        }
        fn set(&self, key: &str, value: Option<&str>) {
            self.0.set(key, value)
        }
        fn sync(&self) {}
        fn resolve_docs(&self) -> Option<PathBuf> {
            self.0.resolve_docs()
        }
        fn put(&self, docs: &std::path::Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            if self.1.load(Ordering::Relaxed) { Err(std::io::Error::other("iCloud is full")) } else { self.0.put(docs, name, bytes) }
        }
        fn fetch(&self, docs: &std::path::Path, name: &str) -> Fetch {
            self.0.fetch(docs, name)
        }
        fn remove(&self, docs: &std::path::Path, name: &str) {
            self.0.remove(docs, name)
        }
        fn take_changed(&self) -> bool {
            false
        }
    }

    #[test]
    fn the_last_save_outlives_a_failed_upload() {
        let dir = std::env::temp_dir().join(format!("pk-cloud-full-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let full = std::sync::Arc::new(AtomicBool::new(false));
        let c = Cloud { backend: Box::new(Flaky(DirBackend::new(dir.clone()), full.clone())), tx: Mutex::new(mpsc::channel().0) };
        let files = || {
            let mut v: Vec<String> = std::fs::read_dir(dir.join("docs")).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
            v.sort();
            v
        };
        // As Deadwall does it: a new name each time, then the old file removed.
        let save = |n: u32| {
            run(&c, Job::Put(format!("colony-{n}.sav"), vec![n as u8], vec![("game".into(), format!("{n} dev colony-{n}.sav IPHONE"))]));
            run(&c, Job::Remove(format!("colony-{}.sav", n - 1)));
        };
        save(1);
        save(2);
        assert_eq!(files(), ["colony-2.sav"]);
        full.store(true, Ordering::Relaxed);
        save(3);
        assert_eq!(files(), ["colony-2.sav"], "still there, and still what the key names");
        assert!(take_failed().contains(&"colony-3.sav".to_string()));
        full.store(false, Ordering::Relaxed);
        save(4);
        run(&c, Job::Remove("colony-2.sav".into()));
        assert_eq!(files(), ["colony-4.sav"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
