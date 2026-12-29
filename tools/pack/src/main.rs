//! Build a game's assets from its source art.
//!
//! ```text
//! cargo run --release -p palmkiln-pack -- art assets       # build what changed
//! cargo run --release -p palmkiln-pack -- --check art      # only check every file
//! ```
//!
//! What it does with each file in the source folder:
//!
//! | Source | Result |
//! |---|---|
//! | `units.atlas/` (a folder of PNGs) | `units.ktx2` and `units.json` (`palmkiln::atlas`): trimmed, packed, ASTC 4x4 |
//! | `.png` | `.ktx2`, ASTC 4x4, when both sides are multiples of 4; otherwise copied |
//! | `.wav` of 3 s or more | `.ogg` |
//! | `.glb`, `.ttf`, `.otf`, `.ktx2`, `.flac`, `.ogg`, `.json`, short `.wav` | read as a game would, then copied |
//! | anything else | copied; names starting with `.` are skipped |
//!
//! A file that can't be read is an error, with its name, and nothing is written for it; the
//! others are still built, and the exit status is 1. Settings are in `pack.json` in any folder,
//! for that folder and those inside it: see [`rules::Rules`].
//!
//! The result folder has a list of what was made (`.pack.json`), so the next run builds only
//! what changed and removes what has no source any more. Files it didn't make are left alone.

mod astc;
mod atlas;
mod convert;
mod rules;

use palmkiln::json::{write_str, Json};
use rules::Rules;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Changing what the tool makes of the same file: count this up, so everything is made again.
const FORMAT: u32 = 1;
const LIST: &str = ".pack.json";

/// One source: a file, or an atlas folder with its PNGs.
#[derive(Clone, Debug)]
struct Job {
    /// Path from the source folder, with `/`.
    name: String,
    files: Vec<PathBuf>,
    atlas: bool,
    rules: Rules,
}

/// What a job makes.
#[derive(Default)]
struct Made {
    /// Extension (or the source's own when empty) and contents.
    files: Vec<(&'static str, Vec<u8>)>,
    notes: Vec<String>,
}

fn main() {
    let mut check = false;
    let mut paths = Vec::new();
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--check" => check = true,
            "-h" | "--help" => return usage(),
            _ if a.starts_with('-') => {
                eprintln!("pack: unknown option {a}");
                std::process::exit(2);
            }
            _ => paths.push(PathBuf::from(a)),
        }
    }
    let r = match (&paths[..], check) {
        ([src], true) | ([src, _], true) => run(src, None),
        ([src, out], false) => run(src, Some(out)),
        _ => {
            usage();
            std::process::exit(2);
        }
    };
    match r {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(e) => {
            eprintln!("pack: {e}");
            std::process::exit(1);
        }
    }
}

fn usage() {
    eprintln!("palmkiln-pack SOURCE RESULT    build a game's assets, only what changed\npalmkiln-pack --check SOURCE   check them without writing anything");
}

/// Everything to do in `dir`, with the rules that hold there.
fn find(root: &Path, dir: &Path, rules: &Rules, jobs: &mut Vec<Job>, errors: &mut Vec<String>) -> Result<(), String> {
    let mut rules = rules.clone();
    let own = dir.join("pack.json");
    if own.is_file() {
        let text = std::fs::read_to_string(&own).map_err(|e| format!("{}: {e}", own.display()))?;
        rules.read(&text).map_err(|e| format!("{}: {e}", own.display()))?;
    }
    let rel = |p: &Path| p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/");
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let file = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if file.starts_with('.') || file == "pack.json" {
            continue;
        }
        if !p.is_dir() {
            jobs.push(Job { name: rel(&p), files: vec![p], atlas: false, rules: rules.clone() });
        } else if file.ends_with(".atlas") {
            let mut inside = Vec::new();
            find(root, &p, &rules, &mut inside, errors)?;
            let mut own = rules.clone();
            if let Ok(t) = std::fs::read_to_string(p.join("pack.json")) {
                own.read(&t).map_err(|e| format!("{}: {e}", p.join("pack.json").display()))?;
            }
            for j in inside.iter().filter(|j| !j.name.to_lowercase().ends_with(".png")) {
                errors.push(format!("{}: only PNGs go in an atlas", j.name));
            }
            jobs.push(Job { name: rel(&p), files: inside.into_iter().flat_map(|j| j.files).filter(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"))).collect(), atlas: true, rules: own });
        } else {
            find(root, &p, &rules, jobs, errors)?;
        }
    }
    Ok(())
}

/// A file's path in its atlas folder, or just its name if it isn't in one.
fn inside(job: &Job, f: &Path) -> String {
    let path = f.to_string_lossy().replace('\\', "/");
    let folder = if job.atlas { format!("{}/", job.name) } else { "/".into() };
    path.rsplit_once(&folder).map_or(path.as_str(), |p| p.1).to_string()
}

/// FNV-1a over a job's files, their names and its rules: when it changes, build it again.
fn fingerprint(job: &Job, contents: &[Vec<u8>]) -> String {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut add = |b: &[u8]| {
        for &x in (b.len() as u64).to_le_bytes().iter().chain(b) {
            h = (h ^ x as u64).wrapping_mul(0x100_0000_01b3);
        }
    };
    add(format!("{FORMAT} {:?}", job.rules).as_bytes());
    for (f, c) in job.files.iter().zip(contents) {
        // With its folder, which is part of a picture's name in the atlas.
        add(inside(job, f).as_bytes());
        add(c);
    }
    format!("{h:016x}")
}

fn read_list(out: &Path) -> BTreeMap<String, (String, Vec<String>)> {
    let Some(doc) = std::fs::read_to_string(out.join(LIST)).ok().and_then(|t| Json::parse(&t).ok()) else { return BTreeMap::new() };
    let mut m = BTreeMap::new();
    for (name, v) in doc.as_object().into_iter().flatten() {
        let mut words = v.as_array().iter().filter_map(Json::as_str).map(str::to_string);
        if let Some(hash) = words.next() {
            // Only names inside the folder: this list decides what is deleted.
            m.insert(name.clone(), (hash, words.filter(|w| safe(w)).collect()));
        }
    }
    m
}

fn safe(name: &str) -> bool {
    !name.is_empty() && Path::new(name).components().all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn kb(n: usize) -> String {
    if n < 1 << 20 { format!("{:.0} KB", (n as f64 / 1024.0).ceil()) } else { format!("{:.1} MB", n as f64 / 1048576.0) }
}

/// Build (or with no `out`, check) everything; false if some files were bad.
fn run(src: &Path, out: Option<&Path>) -> Result<bool, String> {
    if !src.is_dir() {
        return Err(format!("{}: not a folder", src.display()));
    }
    if let Some(out) = out {
        std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
        let full = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let (s, o) = (full(src), full(out));
        if s.starts_with(&o) || o.starts_with(&s) {
            return Err("the source and the result can't be inside each other".into());
        }
    }
    let (mut jobs, mut errors) = (Vec::new(), Vec::new());
    find(src, src, &Rules::default(), &mut jobs, &mut errors)?;
    let old = out.map(read_list).unwrap_or_default();

    let next = std::sync::atomic::AtomicUsize::new(0);
    type Outcome = Result<(String, Option<Made>, usize), String>;
    let done: std::sync::Mutex<Vec<(usize, Outcome)>> = Default::default();
    let work = || loop {
        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let Some(job) = jobs.get(i) else { return };
        let one = || -> Outcome {
            let contents = job.files.iter().map(|f| std::fs::read(f).map_err(|e| format!("{}: {e}", f.display()))).collect::<Result<Vec<_>, _>>()?;
            let hash = fingerprint(job, &contents);
            let size = contents.iter().map(Vec::len).sum();
            if let (Some(out), Some((h, files))) = (out, old.get(&job.name)) {
                if *h == hash && files.iter().all(|f| out.join(f).is_file()) {
                    return Ok((hash, None, size));
                }
            }
            let made = if job.atlas { atlas::build(job, &contents) } else { convert::build(&job.name, &contents[0], &job.rules) };
            made.map(|m| (hash, Some(m), size)).map_err(|e| format!("{}: {e}", job.name))
        };
        // Decoders of other people's formats may panic: that is a bad file too.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(one)).unwrap_or_else(|_| Err(format!("{}: the decoder gave up on it", job.name)));
        done.lock().unwrap().push((i, r));
    };
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            s.spawn(work);
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|d| d.0);

    let mut list: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    let mut owner: BTreeMap<String, String> = BTreeMap::new();
    let (mut built, mut same, mut before, mut after) = (0, 0, 0usize, 0usize);
    for (i, r) in done {
        let job = &jobs[i];
        let (hash, made, size) = match r {
            Ok(r) => r,
            Err(e) => {
                errors.push(e);
                // What an earlier run made of it stays until the source is good again.
                if let Some(o) = old.get(&job.name) {
                    list.insert(job.name.clone(), (String::new(), o.1.clone()));
                }
                continue;
            }
        };
        before += size;
        let stem = job.name.rsplit_once('.').map_or(job.name.as_str(), |s| s.0);
        let names: Vec<String> = match &made {
            Some(m) => m.files.iter().map(|f| if f.0.is_empty() { job.name.clone() } else { format!("{stem}.{}", f.0) }).collect(),
            None => old[&job.name].1.clone(),
        };
        // Case doesn't tell files apart on a Mac.
        if let Some(n) = names.iter().find(|n| owner.contains_key(&n.to_lowercase())) {
            errors.push(format!("{} and {} would both make {n}", owner[&n.to_lowercase()], job.name));
            continue;
        }
        owner.extend(names.iter().map(|n| (n.to_lowercase(), job.name.clone())));
        match made {
            Some(m) => {
                built += 1;
                let made_size: usize = m.files.iter().map(|f| f.1.len()).sum();
                after += made_size;
                let notes = if m.notes.is_empty() { String::new() } else { format!("  ({})", m.notes.join("; ")) };
                println!("{}  {} -> {}{notes}", job.name, kb(size), kb(made_size));
                if let Some(out) = out {
                    for (n, (_, bytes)) in names.iter().zip(&m.files) {
                        let p = out.join(n);
                        std::fs::create_dir_all(p.parent().unwrap_or(out)).and_then(|_| palmkiln::platform::write_atomic(&p, bytes)).map_err(|e| format!("{}: {e}", p.display()))?;
                    }
                }
            }
            None => {
                same += 1;
                after += names.iter().filter_map(|n| std::fs::metadata(out?.join(n)).ok()).map(|m| m.len() as usize).sum::<usize>();
            }
        }
        list.insert(job.name.clone(), (hash, names));
    }
    if let Some(out) = out {
        let keep: BTreeSet<String> = list.values().flat_map(|l| &l.1).map(|n| n.to_lowercase()).collect();
        for f in old.values().flat_map(|o| &o.1).filter(|f| !keep.contains(&f.to_lowercase())) {
            if std::fs::remove_file(out.join(f)).is_ok() {
                println!("{f}  removed: its source is gone");
            }
        }
        let mut s = String::from("{");
        for (i, (name, (hash, files))) in list.iter().enumerate() {
            s.push_str(if i > 0 { ",\n" } else { "\n" });
            write_str(&mut s, name);
            s.push_str(": [");
            write_str(&mut s, hash);
            for f in files {
                s.push_str(", ");
                write_str(&mut s, f);
            }
            s.push(']');
        }
        s.push_str("\n}\n");
        palmkiln::platform::write_atomic(&out.join(LIST), s.as_bytes()).map_err(|e| e.to_string())?;
    }
    println!("{} {built}, {same} unchanged: {} -> {}", if out.is_some() { "built" } else { "checked" }, kb(before), kb(after));
    for e in &errors {
        eprintln!("error: {e}");
    }
    if !errors.is_empty() {
        eprintln!("{} bad", errors.len());
    }
    Ok(errors.is_empty())
}

#[cfg(test)]
mod tests;
