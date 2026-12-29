//! Saved games that survive a crash, a full disk or a damaged file: each write is checksummed
//! and atomic, and the save before it is kept as a backup that `load` falls back to.
//!
//! ```ignore
//! let slot = save::Slot::new("colony");
//! slot.write(3, &self.world.to_bytes())?;               // 3: this game's save version
//! if let Some(s) = slot.load()? {
//!     let world = match s.version { 3 => World::read(&s.data)?, v => World::upgrade(v, &s.data)? };
//!     if s.from_backup { toast("The last save was damaged; this is the one before it."); }
//! }
//! ```
//!
//! What the bytes mean is the game's business. [`pack`] and [`unpack`] do the same check for
//! bytes that go elsewhere, such as `cloud::put`.

use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"PKSAVE1\n";
const HEADER: usize = 8 + 4 + 8 + 4;

/// A save read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    /// The version passed to `write`, to upgrade old saves by.
    pub version: u32,
    pub data: Vec<u8>,
    /// The newest save was missing or damaged and this is the one before it.
    pub from_backup: bool,
}

/// Why bytes aren't a usable save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Damage {
    /// They don't start as a save does (another format, a save from before the game used this).
    NotASave,
    /// Cut short, or changed since they were written.
    Corrupt,
}

impl std::fmt::Display for Damage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Damage::NotASave => "not a save",
            Damage::Corrupt => "damaged save",
        })
    }
}

/// `data` with a header holding its version, length and checksum.
pub fn pack(version: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + data.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    let crc = checksum(&out, data);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(data);
    out
}

/// The version and data in `bytes` from [`pack`], if they are whole and unchanged.
pub fn unpack(bytes: &[u8]) -> Result<(u32, &[u8]), Damage> {
    if !bytes.starts_with(MAGIC) {
        return Err(if MAGIC.starts_with(bytes) { Damage::Corrupt } else { Damage::NotASave });
    }
    let (head, data) = bytes.split_at_checked(HEADER).ok_or(Damage::Corrupt)?;
    let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    let len = word(12) as u64 | (word(16) as u64) << 32;
    if len != data.len() as u64 || word(20) != checksum(&head[..20], data) {
        return Err(Damage::Corrupt);
    }
    Ok((word(8), data))
}

/// CRC-32 (as PNG and zip use) of the header, then the data.
fn checksum(head: &[u8], data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| std::array::from_fn(|i| (0..8).fold(i as u32, |c, _| if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 })));
    !head.iter().chain(data).fold(!0u32, |c, &b| table[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8))
}

/// A named save in the save folder (`platform::data_dir`): `<name>.save`, and `<name>.save.bak`
/// for the one before.
#[derive(Clone, Debug)]
pub struct Slot {
    path: PathBuf,
}

impl Slot {
    /// `name` is a file name; characters that can't be in one become `_`.
    pub fn new(name: &str) -> Slot {
        Slot::in_dir(&crate::platform::data_dir(), name)
    }

    /// A slot in another folder.
    pub fn in_dir(dir: &Path, name: &str) -> Slot {
        let safe: String = name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.') { c } else { '_' }).collect();
        Slot { path: dir.join(format!("{safe}.save")) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn backup(&self) -> PathBuf {
        self.path.with_extension("save.bak")
    }

    /// Save. On an error (a full disk) what was saved before can still be loaded.
    pub fn write(&self, version: u32, data: &[u8]) -> std::io::Result<()> {
        // Only a good save becomes the backup, so a damaged one never replaces it. If the
        // app ends between the two steps, `load` finds the backup.
        if std::fs::read(&self.path).is_ok_and(|b| unpack(&b).is_ok()) {
            std::fs::rename(&self.path, self.backup())?;
        }
        crate::platform::write_atomic(&self.path, &pack(version, data))
    }

    /// The newest good save: `None` if nothing was ever saved, an error if there are files but
    /// none is good.
    pub fn load(&self) -> std::io::Result<Option<Saved>> {
        let mut trouble = None;
        for (path, from_backup) in [(self.path.clone(), false), (self.backup(), true)] {
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    trouble.get_or_insert(e);
                    continue;
                }
            };
            match unpack(&bytes) {
                Ok((version, data)) => return Ok(Some(Saved { version, data: data.to_vec(), from_backup })),
                Err(d) => {
                    crate::log::warn(format!("[save] {}: {d}", path.display()));
                    trouble.get_or_insert_with(|| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {d}", path.display())));
                }
            }
        }
        trouble.map_or(Ok(None), Err)
    }

    /// Something is saved here (it may still turn out damaged).
    pub fn exists(&self) -> bool {
        self.path.exists() || self.backup().exists()
    }

    /// Delete the save and its backup.
    pub fn delete(&self) -> std::io::Result<()> {
        // The backup first: if that is as far as it gets, the newest save is still there,
        // rather than an older one coming back.
        for p in [self.backup(), self.path.clone()] {
            match std::fs::remove_file(p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_bytes_notice_any_change() {
        assert_eq!(checksum(b"1234", b"56789"), 0xCBF4_3926, "CRC-32's check value");
        let p = pack(7, b"walls and wells");
        assert_eq!(unpack(&p), Ok((7, &b"walls and wells"[..])));
        for i in 0..p.len() {
            let mut q = p.clone();
            q[i] ^= 0x10;
            assert!(unpack(&q).is_err(), "byte {i}");
            assert_eq!(unpack(&p[..i]), Err(Damage::Corrupt), "cut to {i}");
        }
        assert_eq!(unpack(b"{\"old\":1}"), Err(Damage::NotASave));
        assert_eq!(unpack(&pack(1, b"")), Ok((1, &b""[..])));
    }

    #[test]
    fn a_damaged_save_falls_back_to_the_one_before() {
        let dir = std::env::temp_dir().join(format!("pk-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let s = Slot::in_dir(&dir, "a/b: colony.1");
        assert_eq!(s.path().file_name().unwrap(), "a_b_ colony.1.save");
        assert!(!s.exists() && s.load().unwrap().is_none());
        s.write(1, b"day 1").unwrap();
        s.write(2, b"day 2").unwrap();
        assert_eq!(s.load().unwrap(), Some(Saved { version: 2, data: b"day 2".to_vec(), from_backup: false }));
        std::fs::write(s.path(), b"PKSAVE1\nhalf").unwrap();
        let day1 = Some(Saved { version: 1, data: b"day 1".to_vec(), from_backup: true });
        assert_eq!(s.load().unwrap(), day1);
        // Saving over the damaged file keeps the good backup.
        s.write(3, b"day 3").unwrap();
        assert_eq!(s.load().unwrap().unwrap().data, b"day 3");
        std::fs::remove_file(s.path()).unwrap();
        assert_eq!(s.load().unwrap(), day1, "as after a crash part way through a write");
        // A write that fails leaves something to load.
        s.write(4, b"day 4").unwrap();
        std::fs::create_dir_all(dir.join("a_b_ colony.1.save.tmp")).unwrap();
        assert!(s.write(5, b"day 5").is_err());
        assert_eq!(s.load().unwrap().unwrap().data, b"day 4");
        // Nothing good left: an error, not a new game.
        std::fs::write(s.backup(), b"junk").unwrap();
        assert_eq!(s.load().unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        s.delete().unwrap();
        assert!(!s.exists());
        s.delete().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
