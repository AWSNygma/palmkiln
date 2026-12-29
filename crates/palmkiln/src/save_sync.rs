//! One saved game shared by a player's devices through iCloud. The newest wins when one
//! device played on from the other; when both did, nothing is overwritten until the player
//! has chosen.
//!
//! ```ignore
//! cloud::start();
//! let mut sync = SaveSync::open("colony");               // the same files as save::Slot::new("colony")
//!
//! sync.write(3, &world.to_bytes())?;                     // autosave: as often as you like
//! sync.push();                                           // leaving a level, in Game::suspend, every few minutes
//!
//! // at the title screen, on resume, and when cloud::take_changed()
//! match sync.pull(|s| s.version <= 3) {
//!     Pull::Replaced { .. } => self.reload(),            // sync.load() has the other device's game
//!     Pull::Conflict(c) => self.ask(c),                  // then sync.resolve(Keep::Mine) or Keep::Theirs
//!     Pull::TooNew { .. } => self.say("Update the game to continue the save from your iPad"),
//!     Pull::Removed | Pull::Waiting | Pull::Nothing => {}
//! }
//! ```
//!
//! How it decides: a save carries a count of saves for every device that had a part in it
//! (a version vector). If theirs has all of ours and more, it came after ours; if each has
//! something the other lacks, both were played. Clocks don't come into it, so a wrong one, or
//! two devices offline for a week, can't make one game quietly replace the other.
//!
//! What it leaves on this device: `<name>.save` and its backup, `<name>.sync` (the counts),
//! and `<name> old.save`, the game last given up here. In iCloud: one file, and the key
//! `save.<name>` that names it (with a hash when the name isn't short plain ASCII: `key_for`).
//! The file is always in place before the key says so, and the one
//! before is removed only after that.

use crate::cloud::{self, Fetch};
use crate::save::{self, Saved, Slot};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where the shared copy is: iCloud, or a stand-in for tests.
trait Store {
    fn available(&self) -> bool;
    fn get(&self, key: &str) -> Option<String>;
    /// Upload a file, then point the key at it; nothing changes if the upload fails.
    fn put(&self, name: &str, bytes: Vec<u8>, key: &str, value: String);
    fn set(&self, key: &str, value: &str);
    /// Delete a file, unless the key still names it.
    fn remove(&self, name: &str);
    fn fetch(&self, name: &str) -> Fetch;
    /// Everything asked for has been done, or has failed.
    fn idle(&self) -> bool;
}

struct ICloud;

impl Store for ICloud {
    fn available(&self) -> bool {
        cloud::available()
    }
    fn get(&self, key: &str) -> Option<String> {
        cloud::get(key)
    }
    fn put(&self, name: &str, bytes: Vec<u8>, key: &str, value: String) {
        cloud::put(name, bytes, vec![(key.to_string(), value)]);
    }
    fn set(&self, key: &str, value: &str) {
        cloud::set(key, value);
    }
    fn remove(&self, name: &str) {
        cloud::remove(name);
    }
    fn fetch(&self, name: &str) -> Fetch {
        cloud::fetch(name)
    }
    fn idle(&self) -> bool {
        cloud::idle()
    }
}

/// Saves each device has made, by device.
type Counts = BTreeMap<String, u64>;

/// `a` has everything `b` has.
fn covers(a: &Counts, b: &Counts) -> bool {
    b.iter().all(|(d, n)| a.get(d).is_some_and(|m| m >= n))
}

fn merge(a: &mut Counts, b: &Counts) {
    for (d, n) in b {
        let m = a.entry(d.clone()).or_default();
        *m = (*m).max(*n);
    }
}

fn counts_text(c: &Counts) -> String {
    c.iter().map(|(d, n)| format!("{d}:{n}")).collect::<Vec<_>>().join("+")
}

fn parse_counts(s: &str) -> Option<Counts> {
    s.split('+').filter(|p| !p.is_empty()).map(|p| p.split_once(':').and_then(|(d, n)| Some((d.to_string(), n.parse().ok()?)))).collect()
}

/// The key for a save, from its file's name, so that two saves share one only if they share the
/// file. iCloud allows 64 bytes, and values are read word by word, so a name that is long or has
/// anything but ASCII letters, digits, `-` and `_` is shortened and told apart by a hash.
/// Changing what this returns cuts players off from what they have in iCloud.
fn key_for(slot: &Slot) -> String {
    let name = slot.path().file_stem().unwrap_or_default().to_string_lossy();
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    if name.len() <= 40 && name.chars().all(plain) {
        return format!("save.{name}");
    }
    let short: String = name.chars().take(20).map(|c| if plain(c) { c } else { '_' }).collect();
    // FNV-1a.
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    format!("save.{short}-{hash:016x}")
}

/// What the key in iCloud says: `1 <file or -> <kind> <unix time> <counts>`.
#[derive(Clone, Debug, PartialEq)]
struct Shared {
    /// `None`: the game was deleted.
    file: Option<String>,
    kind: String,
    time: u64,
    counts: Counts,
}

impl Shared {
    fn parse(v: &str) -> Option<Shared> {
        let w: Vec<&str> = v.split(' ').collect();
        let ["1", file, kind, time, counts] = w[..] else { return None };
        Some(Shared { file: (file != "-").then(|| file.to_string()), kind: kind.to_string(), time: time.parse().ok()?, counts: parse_counts(counts)? })
    }

    fn text(&self) -> String {
        format!("1 {} {} {} {}", self.file.as_deref().unwrap_or("-"), self.kind, self.time, counts_text(&self.counts))
    }
}

/// Both devices played on from the same game.
#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    /// This device's game, and when it was saved (Unix time).
    pub mine: Saved,
    pub mine_time: u64,
    pub theirs: Saved,
    pub theirs_time: u64,
    /// `"IPHONE"`, `"IPAD"` or `"MAC"` (`platform::device_kind`).
    pub theirs_kind: String,
}

/// What [`SaveSync::pull`] found.
#[derive(Clone, Debug, PartialEq)]
pub enum Pull {
    /// This device has the newest game, or iCloud is off. Also when the one in iCloud is
    /// damaged (the next `push` puts this device's there), or this device's couldn't be read or
    /// set aside (the next `pull` tries again).
    Nothing,
    /// The other device's game is now this device's: load it. This device's own is the backup.
    Replaced { kind: String, time: u64 },
    /// The game was ended on another device; this device's copy was moved to `<name> old.save`.
    Removed,
    /// A newer game is in iCloud but not on this device yet: pull again in a few seconds. If it
    /// never comes, `resolve(Keep::Mine)` goes on without it.
    Waiting,
    /// Ask the player, then call [`SaveSync::resolve`]. Nothing is uploaded or replaced until
    /// then; pulling again reports it again.
    Conflict(Box<Conflict>),
    /// The other device's game is from a version this one can't read (`readable` said no).
    /// Nothing is uploaded over it, unless `resolve(Keep::Mine)` says to.
    TooNew { version: u32, kind: String },
}

/// Which game to go on with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Mine,
    Theirs,
}

/// A save slot shared through iCloud (see the module docs).
pub struct SaveSync {
    slot: Slot,
    /// The game last given up here.
    old: Slot,
    state: PathBuf,
    key: String,
    device: String,
    store: Box<dyn Store>,
    /// What the local game contains.
    counts: Counts,
    /// When it was saved.
    time: u64,
    /// It ended here (there is no local game, and that is news).
    deleted: bool,
    /// Another device's game, when this device's game came from there and hasn't been saved
    /// since: its kind and when it was saved.
    from: Option<(String, u64)>,
    /// An upload on its way.
    sent: Option<Shared>,
    /// The file this device last uploaded.
    pushed: String,
    /// The other device's game a `pull` read, for `resolve`.
    theirs: Option<(Shared, Saved)>,
    /// What iCloud's key said when the file it names turned out damaged: `push` may replace it.
    damaged: Option<Shared>,
}

impl SaveSync {
    /// The save called `name` (as `save::Slot::new`), shared through iCloud. A game that was
    /// saved before it was shared is kept, and never replaced without asking.
    pub fn open(name: &str) -> SaveSync {
        let device = device_id(&crate::platform::caches_dir());
        SaveSync::with(name, &crate::platform::data_dir(), device, Box::new(ICloud))
    }

    fn with(name: &str, dir: &Path, device: String, store: Box<dyn Store>) -> SaveSync {
        let slot = Slot::in_dir(dir, name);
        let state = slot.path().with_extension("sync");
        let key = key_for(&slot);
        let mut s = SaveSync { old: Slot::in_dir(dir, &format!("{name} old")), slot, state, key, device, store, counts: Counts::new(), time: 0, deleted: false, from: None, sent: None, pushed: String::new(), theirs: None, damaged: None };
        if !s.read_state() && s.slot.exists() {
            // Not shared until now, or its counts are lost: count it as a save nobody has seen,
            // so whatever is in iCloud is a conflict and not an update.
            s.time = std::fs::metadata(s.slot.path()).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            // Under a name of its own: counted as this device's first, it could look like a save
            // iCloud has seen.
            s.counts.insert(new_id(), 1);
            let _ = s.write_state();
        }
        s
    }

    fn read_state(&mut self) -> bool {
        let Ok(text) = std::fs::read(&self.state) else { return false };
        let Some(text) = save::unpack(&text).ok().and_then(|(_, b)| std::str::from_utf8(b).ok()) else { return false };
        let mut lines = text.lines();
        let (Some(shared), Some(from)) = (lines.next().and_then(Shared::parse), lines.next()) else { return false };
        self.counts = shared.counts;
        self.time = shared.time;
        self.deleted = shared.file.is_none();
        self.from = from.split_once(' ').and_then(|(k, t)| Some((k.to_string(), t.parse().ok()?)));
        self.pushed = lines.next().unwrap_or_default().to_string();
        true
    }

    fn write_state(&self) -> std::io::Result<()> {
        let from = self.from.as_ref().map(|(k, t)| format!("{k} {t}")).unwrap_or_default();
        let text = format!("{}\n{from}\n{}\n", self.shared((!self.deleted).then(|| "local".into())).text(), self.pushed);
        crate::platform::write_atomic(&self.state, &save::pack(1, text.as_bytes()))
    }

    fn shared(&self, file: Option<String>) -> Shared {
        Shared { file, kind: crate::platform::device_kind().to_string(), time: self.time, counts: self.counts.clone() }
    }

    fn count_one(&mut self) -> std::io::Result<()> {
        *self.counts.entry(self.device.clone()).or_default() += 1;
        self.write_state()
    }

    fn in_cloud(&self) -> Option<Shared> {
        self.store.get(&self.key).and_then(|v| Shared::parse(&v))
    }

    /// The local save, for its path.
    pub fn slot(&self) -> &Slot {
        &self.slot
    }

    /// The local game, as `save::Slot::load`.
    pub fn load(&self) -> std::io::Result<Option<Saved>> {
        self.slot.load()
    }

    /// Where the local game came from, when that was another device and it hasn't been saved
    /// here since: `("IPAD", unix time)`, for "from iPad, 10 minutes ago".
    pub fn from(&self) -> Option<(&str, u64)> {
        self.from.as_ref().map(|(k, t)| (k.as_str(), *t))
    }

    /// Save on this device, as `save::Slot::write`. `push` uploads it.
    pub fn write(&mut self, version: u32, data: &[u8]) -> std::io::Result<()> {
        self.time = crate::platform::now_unix();
        self.from = None;
        self.deleted = false;
        // The count first: if the app ends in between, the old game goes up as a new one,
        // which does no harm. The other way round the new game would pass for the old, and
        // could be replaced without asking.
        self.count_one()?;
        self.slot.write(version, data)
    }

    /// The game is over, or the player deleted it: here, and on the other devices when they
    /// next pull. A game played on elsewhere in the meantime survives.
    pub fn delete(&mut self) -> std::io::Result<()> {
        self.time = crate::platform::now_unix();
        self.from = None;
        self.deleted = true;
        self.count_one()?;
        self.slot.delete()?;
        self.push();
        Ok(())
    }

    /// This device has something iCloud doesn't.
    pub fn unsent(&self) -> bool {
        !self.counts.is_empty() && !self.in_cloud().is_some_and(|c| covers(&c.counts, &self.counts) && !self.is_damaged(&c))
    }

    fn is_damaged(&self, c: &Shared) -> bool {
        self.damaged.as_ref() == Some(c)
    }

    /// Upload the local game if iCloud doesn't have it. Cheap when there is nothing to do, and
    /// tries again what failed before. Holds back while the other device has something this one
    /// hasn't seen: `pull` first.
    pub fn push(&mut self) {
        if !self.store.available() || !self.settle() || !self.unsent() {
            return;
        }
        let before = self.in_cloud();
        if before.as_ref().is_some_and(|c| !covers(&self.counts, &c.counts) && !self.is_damaged(c)) {
            return;
        }
        let mut done_with = vec![std::mem::take(&mut self.pushed), before.and_then(|c| c.file).unwrap_or_default()];
        let s = if self.deleted {
            let s = self.shared(None);
            self.store.set(&self.key, &s.text());
            s
        } else {
            let Ok(Some(saved)) = self.slot.load() else { return };
            let n = self.counts.get(&self.device).copied().unwrap_or(0);
            let name = format!("{}-{}-{n}.save", self.key, self.device);
            let s = self.shared(Some(name.clone()));
            self.store.put(&name, save::pack(saved.version, &saved.data), &self.key, s.text());
            done_with.retain(|f| *f != name);
            self.pushed = name;
            s
        };
        // Queued behind the upload, and kept if that fails: the key then still names one.
        for f in done_with.iter().filter(|f| !f.is_empty()) {
            self.store.remove(f);
        }
        self.sent = Some(s);
        let _ = self.write_state();
    }

    /// Whether the last upload is over. (If it failed, `unsent` still says so.)
    fn settle(&mut self) -> bool {
        if self.sent.as_ref().is_some_and(|s| self.in_cloud().as_ref() != Some(s)) && !self.store.idle() {
            return false;
        }
        self.sent = None;
        true
    }

    /// Look for a newer game from another device. `readable` says whether this version of the
    /// game can load a save (by its `version`, or by trying).
    pub fn pull(&mut self, readable: impl Fn(&Saved) -> bool) -> Pull {
        self.theirs = None;
        if !self.store.available() || !self.settle() {
            return Pull::Nothing;
        }
        let Some(c) = self.in_cloud() else { return Pull::Nothing };
        if covers(&self.counts, &c.counts) {
            return Pull::Nothing;
        }
        let after_ours = covers(&c.counts, &self.counts);
        let local = self.slot.exists();
        let Some(file) = &c.file else {
            // Ended there. A game played on here since goes on.
            if local && !after_ours {
                self.adopt(&c.counts);
                return Pull::Nothing;
            }
            if local {
                if let Err(e) = self.set_aside().and_then(|()| self.slot.delete()) {
                    crate::log::warn(format!("[save] {} ended elsewhere, but stays: {e}", self.slot.path().display()));
                    return Pull::Nothing;
                }
            }
            self.adopt(&c.counts);
            self.deleted = true;
            self.from = None;
            let _ = self.write_state();
            return if local { Pull::Removed } else { Pull::Nothing };
        };
        let bytes = match self.store.fetch(file) {
            Fetch::Ready(b) => b,
            // Missing: the iCloud folder can't be opened, though the key says what is in it.
            Fetch::Pending | Fetch::Missing => return Pull::Waiting,
        };
        let theirs = match save::unpack(&bytes) {
            Ok((version, data)) => Saved { version, data: data.to_vec(), from_backup: false },
            Err(d) => {
                // Nobody can load it, so ours may take its place. Its counts aren't ours,
                // though: the device that made it may still have it whole, and then sends it
                // again, or asks if we played on too.
                crate::log::warn(format!("[save] {file} in iCloud: {d}; keeping this device's"));
                self.damaged = (local || self.deleted).then_some(c);
                return Pull::Nothing;
            }
        };
        if !readable(&theirs) {
            return Pull::TooNew { version: theirs.version, kind: c.kind };
        }
        // Deleted here while it was played on there: it goes on, as the other way round.
        let mine = if after_ours || !local {
            None
        } else {
            match unless_damaged(self.slot.load()) {
                Ok(mine) => mine,
                Err(e) => {
                    crate::log::warn(format!("[save] {}: {e}", self.slot.path().display()));
                    return Pull::Nothing;
                }
            }
        };
        if let Some(mine) = mine {
            let conflict = Conflict { mine, mine_time: self.time, theirs: theirs.clone(), theirs_time: c.time, theirs_kind: c.kind.clone() };
            self.theirs = Some((c, theirs));
            return Pull::Conflict(Box::new(conflict));
        }
        let (kind, time) = (c.kind.clone(), c.time);
        if self.install(&c, &theirs).is_err() { Pull::Nothing } else { Pull::Replaced { kind, time } }
    }

    /// The player's answer to a [`Pull::Conflict`]. The game not kept is moved to
    /// `<name> old.save`, and the one kept goes up as newer than both. `Keep::Mine` also
    /// settles `TooNew` and a `Waiting` that doesn't end; what is in iCloud then isn't kept.
    pub fn resolve(&mut self, keep: Keep) -> std::io::Result<()> {
        let theirs = self.theirs.take();
        match (keep, theirs) {
            (Keep::Theirs, Some((c, saved))) => {
                self.set_aside()?;
                self.install(&c, &saved)?;
            }
            (Keep::Theirs, None) => return Err(std::io::Error::other("no conflict to resolve: call pull first")),
            (Keep::Mine, theirs) => {
                if let Some((_, saved)) = &theirs {
                    self.old.write(saved.version, &saved.data)?;
                }
                if let Some(c) = self.in_cloud() {
                    merge(&mut self.counts, &c.counts);
                }
            }
        }
        // Newer than both, so that every device takes it, the one whose game lost too.
        self.count_one()?;
        self.push();
        Ok(())
    }

    /// Count what `counts` has as seen here.
    fn adopt(&mut self, counts: &Counts) {
        merge(&mut self.counts, counts);
        let _ = self.write_state();
    }

    /// Copy the local game to `old`. On an error it isn't there: don't delete the local one.
    fn set_aside(&self) -> std::io::Result<()> {
        match unless_damaged(self.slot.load())? {
            Some(s) => self.old.write(s.version, &s.data),
            None => Ok(()),
        }
    }

    /// Make their game the local one.
    fn install(&mut self, c: &Shared, saved: &Saved) -> std::io::Result<()> {
        // The game first, unlike `write`: ending in between then installs it again.
        self.slot.write(saved.version, &saved.data)?;
        merge(&mut self.counts, &c.counts);
        self.time = c.time;
        self.deleted = false;
        self.from = Some((c.kind.clone(), c.time));
        self.write_state()
    }

    /// The game last given up on this device, by a conflict or because it ended elsewhere.
    pub fn old(&self) -> std::io::Result<Option<Saved>> {
        self.old.load()
    }
}

/// A save too damaged to load is no save; one that can't be read just now is still an error.
fn unless_damaged(r: std::io::Result<Option<Saved>>) -> std::io::Result<Option<Saved>> {
    r.or_else(|e| if e.kind() == std::io::ErrorKind::InvalidData { Ok(None) } else { Err(e) })
}

/// This device's name in the counts: random, and kept where backups don't reach. A phone set
/// up from another's backup must not count as the same device, or two different saves could
/// have the same counts. When iOS clears the caches the device just gets a new name.
fn device_id(caches: &Path) -> String {
    let path = caches.join("device");
    if let Ok(id) = std::fs::read_to_string(&path) {
        if id.len() == 12 && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return id;
        }
    }
    let id = new_id();
    let _ = crate::platform::write_atomic(&path, id.as_bytes());
    id
}

fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    format!("{:012x}", h.finish() & 0xFFFF_FFFF_FFFF)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// iCloud as one device sees it: keys and files reach the others on `Net::sync`.
    #[derive(Default)]
    struct View {
        keys: BTreeMap<String, (u64, String)>,
        files: BTreeMap<String, Vec<u8>>,
        gone: Vec<String>,
        full: bool,
        off: bool,
        no_folder: bool,
        clock: Rc<RefCell<u64>>,
    }

    #[derive(Clone, Default)]
    struct Mem(Rc<RefCell<View>>);

    impl Store for Mem {
        fn available(&self) -> bool {
            !self.0.borrow().off
        }
        fn get(&self, key: &str) -> Option<String> {
            self.0.borrow().keys.get(key).map(|k| k.1.clone())
        }
        fn put(&self, name: &str, bytes: Vec<u8>, key: &str, value: String) {
            if !self.0.borrow().full {
                self.0.borrow_mut().files.insert(name.into(), bytes);
                self.set(key, &value);
            }
        }
        fn set(&self, key: &str, value: &str) {
            let mut v = self.0.borrow_mut();
            let t = {
                let mut c = v.clock.borrow_mut();
                *c += 1;
                *c
            };
            v.keys.insert(key.into(), (t, value.into()));
        }
        fn remove(&self, name: &str) {
            let mut v = self.0.borrow_mut();
            if v.keys.values().any(|k| k.1.split(' ').any(|w| w == name)) {
                return;
            }
            v.files.remove(name);
            v.gone.push(name.into());
        }
        fn fetch(&self, name: &str) -> Fetch {
            if self.0.borrow().no_folder {
                return Fetch::Missing;
            }
            self.0.borrow().files.get(name).map_or(Fetch::Pending, |b| Fetch::Ready(b.clone()))
        }
        fn idle(&self) -> bool {
            true
        }
    }

    struct Device {
        dir: PathBuf,
        sync: SaveSync,
        net: Mem,
        id: &'static str,
    }

    impl Device {
        fn restart(&mut self) {
            self.sync = SaveSync::with("a game", &self.dir, self.id.into(), Box::new(self.net.clone()));
        }
        fn save(&mut self, text: &str) {
            self.sync.write(1, text.as_bytes()).unwrap();
        }
        fn has(&self) -> Option<String> {
            self.sync.load().unwrap().map(|s| String::from_utf8(s.data).unwrap())
        }
        fn pull(&mut self) -> Pull {
            self.sync.pull(|s| s.version == 1)
        }
    }

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn devices(test: &str) -> (Temp, Device, Device) {
        let root = std::env::temp_dir().join(format!("pk-sync-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let clock = Rc::new(RefCell::new(0));
        let make = |id: &'static str| {
            let dir = root.join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let net = Mem(Rc::new(RefCell::new(View { clock: clock.clone(), ..Default::default() })));
            Device { sync: SaveSync::with("a game", &dir, id.into(), Box::new(net.clone())), dir, net, id }
        };
        let (a, b) = (make("phone"), make("ipad"));
        (Temp(root), a, b)
    }

    /// Both devices go online: the last value set for a key wins, files are copied.
    fn online(a: &Device, b: &Device, files: bool) {
        let (mut x, mut y) = (a.net.0.borrow_mut(), b.net.0.borrow_mut());
        let mut keys = x.keys.clone();
        for (k, v) in &y.keys {
            if keys.get(k).is_none_or(|o| o.0 < v.0) {
                keys.insert(k.clone(), v.clone());
            }
        }
        (x.keys, y.keys) = (keys.clone(), keys);
        if files {
            let gone: Vec<String> = x.gone.drain(..).chain(y.gone.drain(..)).collect();
            let mut all = x.files.clone();
            all.extend(y.files.clone());
            all.retain(|n, _| !gone.contains(n));
            (x.files, y.files) = (all.clone(), all);
        }
    }

    #[test]
    fn a_game_moves_between_devices() {
        let (_t, mut a, mut b) = devices("moves");
        a.save("day 1");
        assert!(a.sync.unsent());
        a.sync.push();
        assert!(!a.sync.unsent());
        // The key can be there before the file.
        online(&a, &b, false);
        assert_eq!(b.pull(), Pull::Waiting);
        online(&a, &b, true);
        assert!(matches!(b.pull(), Pull::Replaced { .. }));
        assert_eq!((b.has().as_deref(), b.sync.from().is_some()), (Some("day 1"), true));
        assert_eq!(b.pull(), Pull::Nothing);
        for (day, there) in [("day 2", true), ("day 3", false), ("day 4", true)] {
            let (from, to) = if there { (&mut b, &mut a) } else { (&mut a, &mut b) };
            from.save(day);
            from.save(&format!("{day}!"));
            assert!(from.sync.from().is_none());
            from.sync.push();
            online(from, to, true);
            assert!(matches!(to.pull(), Pull::Replaced { .. }), "{day}");
            assert_eq!(to.has(), Some(format!("{day}!")));
        }
        assert_eq!(a.net.0.borrow().files.len(), 1, "the ones before are gone");
        // Restarting changes nothing.
        a.restart();
        assert_eq!((a.pull(), a.sync.unsent()), (Pull::Nothing, false));
    }

    #[test]
    fn both_played_so_the_player_chooses() {
        for keep in [Keep::Mine, Keep::Theirs] {
            let (_t, mut a, mut b) = devices("chooses");
            a.save("start");
            a.sync.push();
            online(&a, &b, true);
            b.pull();
            // Offline, both play and both upload; the iPad's key is set last and wins.
            a.save("phone's");
            a.sync.push();
            b.save("ipad's");
            b.sync.push();
            online(&a, &b, true);
            // Nothing is unsent as far as the phone knew, and still nothing is lost.
            let Pull::Conflict(c) = a.pull() else { panic!("a conflict") };
            assert_eq!((&c.mine.data[..], &c.theirs.data[..]), (&b"phone's"[..], &b"ipad's"[..]));
            // Not answered yet: no upload, and it asks again after a restart.
            a.save("phone's, on");
            a.sync.push();
            assert!(a.net.get(&a.sync.key).unwrap().contains("ipad"));
            a.restart();
            assert!(matches!(a.pull(), Pull::Conflict(_)));
            a.sync.resolve(keep).unwrap();
            let (won, lost) = if keep == Keep::Mine { ("phone's, on", "ipad's") } else { ("ipad's", "phone's, on") };
            assert_eq!(a.has().as_deref(), Some(won));
            assert_eq!(a.sync.old().unwrap().unwrap().data, lost.as_bytes());
            online(&a, &b, true);
            assert!(matches!(b.pull(), Pull::Replaced { .. }));
            assert_eq!(b.has().as_deref(), Some(won));
            online(&a, &b, true);
            assert_eq!((a.pull(), b.pull()), (Pull::Nothing, Pull::Nothing));
            b.save("on");
            b.sync.push();
            online(&a, &b, true);
            assert_eq!(a.net.0.borrow().files.len(), 1, "nothing is left behind of either");
        }
    }

    #[test]
    fn a_failed_upload_is_tried_again() {
        let (_t, mut a, mut b) = devices("full");
        a.save("one");
        a.sync.push();
        a.net.0.borrow_mut().full = true;
        a.save("two");
        a.sync.push();
        a.sync.push();
        assert!(a.sync.unsent());
        assert_eq!(a.net.0.borrow().files.len(), 1, "the one before is still there");
        online(&a, &b, true);
        b.pull();
        assert_eq!(b.has().as_deref(), Some("one"));
        a.net.0.borrow_mut().full = false;
        a.restart();
        a.sync.push();
        online(&a, &b, true);
        b.pull();
        assert_eq!(b.has().as_deref(), Some("two"));
        a.net.0.borrow_mut().off = true;
        a.save("three");
        a.sync.push();
        assert_eq!(a.pull(), Pull::Nothing);
        assert_eq!(a.has().as_deref(), Some("three"));
    }

    #[test]
    fn ending_a_game_ends_it_everywhere_unless_it_went_on() {
        let (_t, mut a, mut b) = devices("ends");
        a.save("x");
        a.sync.push();
        online(&a, &b, true);
        b.pull();
        a.sync.delete().unwrap();
        online(&a, &b, true);
        assert_eq!((b.pull(), b.has()), (Pull::Removed, None));
        assert_eq!(b.sync.old().unwrap().unwrap().data, b"x");
        // A new game after that, and it reaches the first.
        b.save("y");
        b.sync.push();
        online(&a, &b, true);
        assert!(matches!(a.pull(), Pull::Replaced { .. }));
        // Ended on one while played on the other: it goes on, whichever key wins.
        for phone_last in [true, false] {
            if phone_last {
                b.save("z");
                b.sync.push();
                a.sync.delete().unwrap();
            } else {
                a.sync.delete().unwrap();
                b.save("z");
                b.sync.push();
            }
            online(&a, &b, true);
            for _ in 0..2 {
                for d in [&mut a, &mut b] {
                    assert!(!matches!(d.pull(), Pull::Conflict(_) | Pull::Removed));
                    d.sync.push();
                }
                online(&a, &b, true);
            }
            assert_eq!((a.has().as_deref(), b.has().as_deref()), (Some("z"), Some("z")), "{phone_last}");
        }
    }

    #[test]
    fn saves_from_before_newer_or_broken() {
        let (_t, mut a, mut b) = devices("odd");
        // A game saved before it was shared is never replaced silently.
        Slot::in_dir(&b.dir, "a game").write(1, b"old times").unwrap();
        b.restart();
        a.save("phone");
        a.sync.push();
        online(&a, &b, true);
        assert!(matches!(b.pull(), Pull::Conflict(_)));
        // Nor when the counts are damaged.
        b.sync.resolve(Keep::Theirs).unwrap();
        std::fs::write(&b.sync.state, "junk").unwrap();
        b.restart();
        assert!(matches!(b.pull(), Pull::Conflict(_)));
        b.sync.resolve(Keep::Mine).unwrap();
        online(&a, &b, true);
        a.pull();
        // From a newer version of the game: left alone, on both sides.
        a.sync.write(2, b"new format").unwrap();
        a.sync.push();
        online(&a, &b, true);
        assert!(matches!(b.pull(), Pull::TooNew { version: 2, .. }));
        b.save("played on");
        b.sync.push();
        online(&a, &b, true);
        assert!(!a.sync.unsent() && a.pull() == Pull::Nothing, "the older version didn't upload over it");
        b.sync.resolve(Keep::Mine).unwrap();
        online(&a, &b, true);
        assert!(matches!(a.sync.pull(|_| true), Pull::Conflict(_) | Pull::Replaced { .. }));
        assert!(b.sync.resolve(Keep::Theirs).is_err());
        // Damaged in iCloud: this device's stays, and may replace it.
        let file = b.net.0.borrow().files.keys().last().unwrap().clone();
        a.net.0.borrow_mut().files.insert(file, b"PKSAVE1\nrubbish".to_vec());
        let had = a.has();
        a.sync.theirs = None;
        a.pull();
        assert_eq!(a.has(), had);
    }

    #[test]
    fn a_game_that_cannot_be_set_aside_stays() {
        let (_t, mut a, mut b) = devices("aside");
        a.save("x");
        a.sync.push();
        online(&a, &b, true);
        b.pull();
        a.sync.delete().unwrap();
        online(&a, &b, true);
        // A folder in the temporary file's place makes the write fail.
        let block = b.dir.join("a game old.save.tmp");
        std::fs::create_dir_all(&block).unwrap();
        assert_eq!((b.pull(), b.has().as_deref()), (Pull::Nothing, Some("x")));
        std::fs::remove_dir(&block).unwrap();
        assert_eq!((b.pull(), b.has()), (Pull::Removed, None));
        assert_eq!(b.sync.old().unwrap().unwrap().data, b"x");
    }

    #[test]
    fn a_damaged_upload_is_replaced_and_no_newer_game_lost() {
        for played_on in [false, true] {
            let (_t, mut a, mut b) = devices("damaged");
            a.save("day 1");
            a.sync.push();
            online(&a, &b, true);
            b.pull();
            a.save("day 2");
            a.sync.push();
            for f in a.net.0.borrow_mut().files.values_mut() {
                *f = b"PKSAVE1\nrubbish".to_vec();
            }
            online(&a, &b, true);
            if played_on {
                b.save("ipad's");
            }
            assert_eq!(b.pull(), Pull::Nothing);
            assert!(b.sync.unsent());
            b.sync.push();
            assert!(!b.sync.unsent());
            online(&a, &b, true);
            // The phone still has day 2: it isn't replaced without asking.
            if played_on {
                assert!(matches!(a.pull(), Pull::Conflict(_)));
                a.sync.resolve(Keep::Mine).unwrap();
            } else {
                assert_eq!(a.pull(), Pull::Nothing);
                assert!(a.sync.unsent());
                a.sync.push();
            }
            online(&a, &b, true);
            assert!(matches!(b.pull(), Pull::Replaced { .. }));
            assert_eq!((a.has().as_deref(), b.has().as_deref()), (Some("day 2"), Some("day 2")));
        }
    }

    #[test]
    fn a_folder_that_does_not_open_is_waiting() {
        let (_t, mut a, mut b) = devices("folder");
        a.save("x");
        a.sync.push();
        online(&a, &b, true);
        b.net.0.borrow_mut().no_folder = true;
        assert_eq!(b.pull(), Pull::Waiting);
        b.net.0.borrow_mut().no_folder = false;
        assert!(matches!(b.pull(), Pull::Replaced { .. }));
    }

    #[test]
    fn every_save_has_its_own_key() {
        let key = |n: &str| key_for(&Slot::in_dir(Path::new("/x"), n));
        // What players have in iCloud hangs on these staying the same.
        assert_eq!((key("colony"), key("slot_1-b")), ("save.colony".into(), "save.slot_1-b".into()));
        assert_eq!(key("a game"), "save.a_game-3bf8a55faa97a38e");
        let long = "x".repeat(60);
        let names = ["\u{6728}", "\u{6c34}", "save 1", "save_1", "save.1", "save-1", &long, &long[1..]];
        let keys: std::collections::BTreeSet<String> = names.iter().map(|n| key(n)).collect();
        assert_eq!(keys.len(), names.len(), "{keys:?}");
        assert!(keys.iter().all(|k| k.len() <= 64 && k.is_ascii() && !k.contains(' ')), "{keys:?}");
        assert_eq!(key("a/b"), key("a:b"), "the same file");
    }

    /// Two devices doing anything in any order, on and offline: once they are online and any
    /// conflicts are answered they agree, and no save vanishes that wasn't given up.
    #[test]
    fn any_order_of_things_ends_well() {
        for seed in 0..15u64 {
            let (_t, mut a, mut b) = devices("any");
            let mut rng = crate::Rng::new(seed);
            for step in 0..40 {
                let which = rng.next_u32() % 2 == 0;
                let d = if which { &mut a } else { &mut b };
                match rng.next_u32() % 8 {
                    0 | 1 => d.save(&format!("{} {step}", d.id)),
                    2 => d.sync.push(),
                    3 => {
                        let before = d.has();
                        match d.pull() {
                            Pull::Conflict(c) => {
                                assert_eq!(before.as_deref().map(str::as_bytes), Some(&c.mine.data[..]));
                                if rng.next_u32() % 2 == 0 {
                                    d.sync.resolve(if rng.next_u32() % 2 == 0 { Keep::Mine } else { Keep::Theirs }).unwrap();
                                }
                            }
                            Pull::Nothing | Pull::Waiting => assert_eq!(d.has(), before, "seed {seed}"),
                            _ => {}
                        }
                    }
                    4 => d.restart(),
                    5 => d.net.0.borrow_mut().full ^= true,
                    6 if rng.next_u32() % 4 == 0 => d.sync.delete().unwrap(),
                    _ => online(&a, &b, rng.next_u32() % 3 > 0),
                }
            }
            a.net.0.borrow_mut().full = false;
            b.net.0.borrow_mut().full = false;
            for _ in 0..6 {
                online(&a, &b, true);
                for d in [&mut a, &mut b] {
                    if let Pull::Conflict(_) = d.pull() {
                        d.sync.resolve(Keep::Mine).unwrap();
                    }
                    d.sync.push();
                }
            }
            online(&a, &b, true);
            assert_eq!(a.has(), b.has(), "seed {seed}");
            assert_eq!((a.pull(), b.pull(), a.sync.unsent(), b.sync.unsent()), (Pull::Nothing, Pull::Nothing, false, false), "seed {seed}");
        }
    }

    #[test]
    fn a_device_keeps_its_name() {
        let dir = std::env::temp_dir().join(format!("pk-device-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = device_id(&dir);
        assert_eq!(device_id(&dir), id);
        std::fs::write(dir.join("device"), "x y").unwrap();
        assert_ne!(device_id(&dir), id);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
