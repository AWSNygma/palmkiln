//! Small platform services: storage location, haptics, frame-rate hints,
//! power state, opening URLs. Everything degrades to a no-op on desktop.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Haptic {
    Light,
    Medium,
    Heavy,
    Success,
    Warning,
    Error,
}

/// App-wide settings. Call [`configure`] once, before anything reads the data
/// directory or an engine flag (normally first thing in `main`).
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Folder name under Application Support for saves and settings. Changing
    /// it after release orphans existing saves.
    pub data_dir_name: &'static str,
    /// Prefix of the engine's own environment flags: `<prefix>_CAPTURE`,
    /// `<prefix>_MUTE`, `<prefix>_DATA_DIR`, ...
    pub env_prefix: &'static str,
}

impl Default for Config {
    fn default() -> Config {
        Config { data_dir_name: "Palmkiln", env_prefix: "PK" }
    }
}

static CONFIG: std::sync::OnceLock<Config> = std::sync::OnceLock::new();

/// Set the app config. Only the first call counts; later calls are ignored.
///
/// Reading the data directory or any engine flag fixes the config, so call this before
/// building the game value too (`run("..", MyGame::new())` builds it first). A late
/// call with a different config prints a warning, as saves would go to the wrong folder.
pub fn configure(config: Config) {
    if let Err(late) = CONFIG.set(config) {
        let used = self::config();
        if late.data_dir_name != used.data_dir_name || late.env_prefix != used.env_prefix {
            eprintln!(
                "[config] configure({:?}, {:?}) came after the config was read and is ignored; using ({:?}, {:?})",
                late.data_dir_name, late.env_prefix, used.data_dir_name, used.env_prefix
            );
        }
    }
}

/// The config passed to [`configure`], or the default.
pub fn config() -> Config {
    *CONFIG.get_or_init(Config::default)
}

/// An engine flag, `<env_prefix>_<name>` (for example `PK_CAPTURE`). Empty values
/// count as unset, as with [`env`].
pub fn engine_env(name: &str) -> Option<String> {
    env(&format!("{}_{name}", config().env_prefix))
}

/// Per-app writable directory for saves and settings (created on demand).
/// iOS: `<sandbox>/Library/Application Support/<data_dir_name>` (backed up by
/// iCloud, never purged). macOS: `~/Library/Application Support/<data_dir_name>`.
/// Android: `<app files>/<data_dir_name>` (`Context.getFilesDir()`, private to the app).
pub fn data_dir() -> PathBuf {
    // Desktop only: `<prefix>_DATA_DIR` runs a second "device" with its own saves (cloud testing).
    #[cfg(not(target_os = "ios"))]
    if let Some(d) = engine_env("DATA_DIR") {
        let dir = PathBuf::from(d);
        let _ = std::fs::create_dir_all(&dir);
        return dir;
    }
    #[cfg(target_os = "android")]
    let dir = crate::android::files_dir().join(config().data_dir_name);
    #[cfg(not(target_os = "android"))]
    let dir = {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        home.join("Library").join("Application Support").join(config().data_dir_name)
    };
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Write a file atomically (temp + rename) so a kill mid-write can't corrupt a save.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    // `save.json.tmp`, not `save.tmp`: files differing only in extension don't share one.
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    // Flush to disk before the rename, so a crash or power loss can't leave the
    // renamed file empty.
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

/// Play a haptic (iPhone and Android phones; nothing elsewhere, or after `set_haptics(false)`).
pub fn haptic(h: Haptic) {
    if !haptics() {
        return;
    }
    #[cfg(target_os = "ios")]
    crate::ios::haptic(h);
    #[cfg(target_os = "android")]
    crate::android::haptic(h);
    let _ = h;
}

/// The frame rate the game last asked for (the macOS host paces itself to it).
#[cfg(not(target_os = "ios"))]
static PREFERRED_FPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(60);

/// Ask for a lower frame rate in menus and pauses to save battery, or up to 120 on
/// ProMotion iPhones and iPads (iPhones also need `CADisableMinimumFrameDurationOnPhone`
/// in Info.plist, as the `hello` template has). The engine starts at 60.
pub fn set_preferred_fps(fps: u32) {
    #[cfg(target_os = "ios")]
    crate::ios::set_fps(fps);
    #[cfg(not(target_os = "ios"))]
    PREFERRED_FPS.store(fps.max(1), std::sync::atomic::Ordering::Relaxed);
}

/// The frame rate last passed to `set_preferred_fps` (60 until then).
#[cfg(not(target_os = "ios"))]
pub fn preferred_fps() -> u32 {
    PREFERRED_FPS.load(std::sync::atomic::Ordering::Relaxed)
}

/// `screen_scale` as f32 bits; 0 until first read (then `<prefix>_SCREEN_SCALE` or 1).
static SCREEN_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Draw at a fraction (0.25 to 1) of the screen's native pixel density; iOS scales the
/// image up to the screen. 0.67 on a 3x iPhone draws at 2x: 56% fewer pixels to fill,
/// for a slightly softer picture. Takes effect on the next frame; `Ctx::screen`, `ppp`,
/// touch positions and the safe area all follow, so layouts in `ppp` units are unchanged.
/// Starts at `<prefix>_SCREEN_SCALE` if set. iOS and Android; the Mac host always draws at 1.
/// (`Renderer::set_scene_scale` scales only the 3D scene.)
pub fn set_screen_scale(scale: f32) {
    let s = if scale.is_finite() { scale.clamp(0.25, 1.0) } else { 1.0 };
    SCREEN_SCALE.store(s.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// `set_screen_gpu_budget`: generation (0 = off, else bumped on every change), budget in
/// milliseconds and the lowest scale, behind one lock; read once a frame by the renderer.
static SCREEN_BUDGET: std::sync::Mutex<(u32, f32, f32)> = std::sync::Mutex::new((0, 0.0, 0.0));
static SCREEN_BUDGET_READ: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Dynamic resolution for the whole screen: keep the GPU time of a frame within `ms`
/// milliseconds by moving [`screen_scale`] between `min_scale` (0.25 to 1) and 1, in
/// steps of 0.05 at most twice a second (larger steps down when far over). HUD and world
/// both follow, as with `set_screen_scale`; layouts in `ppp` units don't change. For a
/// fill-bound game on weak phones: `Some((25.0, 0.45))` holds about 40 fps where the GPU
/// is the limit and returns to full resolution where it isn't. `None` turns it off and
/// leaves the scale where it is. Starts from `<prefix>_SCREEN_BUDGET=ms[,min]` if set.
/// Android, and iOS when the device has GPU timestamps on (feature `3d` or
/// `PK_GPU_TIMING`); the Mac host always draws at 1.
pub fn set_screen_gpu_budget(budget: Option<(f32, f32)>) {
    SCREEN_BUDGET_READ.store(true, std::sync::atomic::Ordering::Relaxed);
    let Ok(mut b) = SCREEN_BUDGET.lock() else { return };
    let gen = b.0.wrapping_add(1).max(1);
    *b = match budget {
        Some((ms, min)) if ms.is_finite() && ms > 0.0 => (gen, ms, if min.is_finite() { min.clamp(0.25, 1.0) } else { 0.5 }),
        _ => (0, 0.0, 0.0),
    };
}

/// The budget set by [`set_screen_gpu_budget`]: (generation, ms, lowest scale).
pub(crate) fn screen_gpu_budget() -> Option<(u32, f32, f32)> {
    if !SCREEN_BUDGET_READ.swap(true, std::sync::atomic::Ordering::Relaxed) {
        let parsed = engine_env("SCREEN_BUDGET").and_then(|v| {
            let mut it = v.split(',').map(|x| x.trim().parse::<f32>());
            let ms = it.next()?.ok()?;
            let min = it.next().and_then(|m| m.ok()).unwrap_or(0.5);
            Some((ms, min))
        });
        if parsed.is_some() {
            set_screen_gpu_budget(parsed);
        }
    }
    let b = *SCREEN_BUDGET.lock().ok()?;
    (b.0 != 0).then_some(b)
}

/// The scale set by [`set_screen_scale`] (1 by default).
pub fn screen_scale() -> f32 {
    let bits = SCREEN_SCALE.load(std::sync::atomic::Ordering::Relaxed);
    if bits != 0 {
        return f32::from_bits(bits);
    }
    set_screen_scale(engine_env("SCREEN_SCALE").and_then(|v| v.parse().ok()).unwrap_or(1.0));
    f32::from_bits(SCREEN_SCALE.load(std::sync::atomic::Ordering::Relaxed))
}

/// The Mac window's size in points, as f32 bits (0: not set).
static WINDOW_W: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static WINDOW_H: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The Mac host's window size in points (default 852 x 393, a 6.1" iPhone in landscape).
/// Call before `run`; `<prefix>_WINDOW` overrides it. Headless captures use it too (at 2x).
pub fn set_window_size(w: f32, h: f32) {
    if w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0 {
        WINDOW_W.store(w.to_bits(), std::sync::atomic::Ordering::Relaxed);
        WINDOW_H.store(h.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
}

/// The size set by [`set_window_size`], in points.
pub fn window_size() -> (f32, f32) {
    let (w, h) = (WINDOW_W.load(std::sync::atomic::Ordering::Relaxed), WINDOW_H.load(std::sync::atomic::Ordering::Relaxed));
    if w == 0 || h == 0 {
        (852.0, 393.0)
    } else {
        (f32::from_bits(w), f32::from_bits(h))
    }
}

static HAPTICS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Turn every `haptic` call on or off (a player setting). On by default.
pub fn set_haptics(on: bool) {
    HAPTICS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether haptics are on (see [`set_haptics`]).
pub fn haptics() -> bool {
    HAPTICS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Collect MetricKit's crash, hang and performance reports for this app (iOS 14 and later;
/// nothing elsewhere). iOS delivers them at most once a day, at a later launch; each is
/// saved as JSON in [`diagnostics_dir`] for the game to send to its own backend or show in a
/// debug screen. Call once at start.
pub fn start_diagnostics() {
    #[cfg(target_os = "ios")]
    crate::ios::start_diagnostics();
}

/// Where diagnostics are saved: `diagnostics` in the save folder.
pub fn diagnostics_dir() -> PathBuf {
    data_dir().join("diagnostics")
}

/// The saved reports (`<unix time>-diagnostic-<n>.json`, `-metrics-` for daily summaries),
/// oldest first.
pub fn diagnostics() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(diagnostics_dir()).map(|r| r.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect()).unwrap_or_default();
    v.sort();
    v
}

/// Delete the saved reports (after the game has sent them).
pub fn clear_diagnostics() {
    for p in diagnostics() {
        let _ = std::fs::remove_file(p);
    }
}

static MEMORY_WARNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Deliver a low-memory warning before the next frame, as iOS does (`Game::memory_warning`);
/// for testing a game's handling on the Mac. Any thread.
pub fn simulate_memory_warning() {
    MEMORY_WARNING.store(true, std::sync::atomic::Ordering::Release);
}

pub(crate) fn take_memory_warning() -> bool {
    MEMORY_WARNING.swap(false, std::sync::atomic::Ordering::AcqRel)
}

static IOS_LEGACY_KEYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// On iOS, also report hardware-keyboard presses in the older fixed `Ctx::keys` (Space,
/// Escape, Enter, 1-3, A, B, H, P, R, F3), as the Mac host does. Off by default, so a game
/// that binds those keys for its Mac builds doesn't start reacting to an iPad keyboard
/// when it updates the engine. `Ctx::keyboard` has every key on iOS either way.
pub fn set_ios_legacy_keys(on: bool) {
    IOS_LEGACY_KEYS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether iOS hardware keys reach `Ctx::keys` (see [`set_ios_legacy_keys`]).
pub fn ios_legacy_keys() -> bool {
    IOS_LEGACY_KEYS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Keep the screen awake while the game runs (long levels, cutscenes, idle games). iOS
/// and Android; off by default. Turn it off again in menus so the phone can sleep.
pub fn set_keep_awake(on: bool) {
    #[cfg(target_os = "ios")]
    crate::ios::set_keep_awake(on);
    #[cfg(target_os = "android")]
    crate::android::set_keep_awake(on);
    let _ = on;
}

/// Ask for an App Store rating at a good moment (after a win, not at launch). iOS shows
/// the system prompt at most three times a year and never in TestFlight; on the Mac this
/// only logs. Needs `StoreKit` in the Xcode project's frameworks.
pub fn request_review() {
    #[cfg(target_os = "ios")]
    crate::ios::request_review();
    #[cfg(not(target_os = "ios"))]
    println!("[platform] review requested (shown only on iOS)");
}

/// Show (`true`) or hide the on-screen keyboard, whose typed text and Backspace and Enter
/// presses arrive in `Ctx::keyboard` (the UI's `text_field` calls this). On the Mac, and on
/// an iPad with a hardware keyboard, keys arrive without it.
pub fn set_text_input(on: bool) {
    #[cfg(target_os = "ios")]
    crate::ios::set_text_input(on);
    let _ = on;
}

/// Bits of the on-screen keyboard's height over the game view, in drawable pixels.
static KEYBOARD_INSET: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// How far the on-screen keyboard covers the bottom of the view, in drawable pixels (0
/// when hidden, and on the Mac). `Ui::area` stays above it.
pub fn keyboard_inset() -> f32 {
    f32::from_bits(KEYBOARD_INSET.load(std::sync::atomic::Ordering::Relaxed))
}

#[allow(dead_code)]
pub(crate) fn set_keyboard_inset(px: f32) {
    KEYBOARD_INSET.store(px.max(0.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// The player's languages, most preferred first, as BCP 47 tags (`"en-GB"`, `"pt-BR"`).
/// `PK_LANG=fr,en` overrides them (for captures of a translation). iOS and the Mac read
/// the system's list, Android the device's language; otherwise `LANG`, then `"en"`.
pub fn preferred_languages() -> Vec<String> {
    if let Some(v) = engine_env("LANG") {
        return v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    }
    #[cfg(target_os = "ios")]
    {
        let l = crate::ios::preferred_languages();
        if !l.is_empty() {
            return l;
        }
    }
    #[cfg(target_os = "android")]
    if let Some(l) = crate::android::language() {
        return vec![l];
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("defaults").args(["read", "-g", "AppleLanguages"]).output() {
            let s = String::from_utf8_lossy(&out.stdout);
            let l: Vec<String> = s.split(['\n', ',', '(', ')']).map(|t| t.trim().trim_matches('"').to_string()).filter(|t| !t.is_empty()).collect();
            if !l.is_empty() {
                return l;
            }
        }
    }
    if let Ok(lang) = std::env::var("LANG") {
        let tag = lang.split('.').next().unwrap_or("").replace('_', "-");
        if !tag.is_empty() && tag != "C" && tag != "POSIX" {
            return vec![tag];
        }
    }
    vec!["en".to_string()]
}

/// The player's accessibility settings (iOS Settings > Accessibility, or the Mac's
/// Display settings). `PK_REDUCE_MOTION=1` and `PK_TEXT_SCALE=1.5` set them for a capture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Accessibility {
    /// Avoid camera shake, parallax, flashes and big zooms.
    pub reduce_motion: bool,
    pub reduce_transparency: bool,
    /// Darker or higher-contrast colours.
    pub increase_contrast: bool,
    pub bold_text: bool,
    pub voiceover: bool,
    /// The system text size relative to the default (0.82 to 3.1 on iOS; 1 on the Mac).
    pub text_scale: f32,
}

impl Default for Accessibility {
    fn default() -> Accessibility {
        Accessibility { reduce_motion: false, reduce_transparency: false, increase_contrast: false, bold_text: false, voiceover: false, text_scale: 1.0 }
    }
}

/// Read the accessibility settings now (cheap; read it when a screen opens, or each frame).
pub fn accessibility() -> Accessibility {
    #[cfg(target_os = "ios")]
    let mut a = crate::ios::accessibility();
    #[cfg(target_os = "macos")]
    let mut a = crate::mac::accessibility();
    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    let mut a = Accessibility::default();
    if engine_env("REDUCE_MOTION").is_some_and(|v| v != "0") {
        a.reduce_motion = true;
    }
    if let Some(s) = engine_env("TEXT_SCALE").and_then(|v| v.parse::<f32>().ok()) {
        a.text_scale = s.clamp(0.5, 4.0);
    }
    a
}

/// Put text on the clipboard.
pub fn set_clipboard(text: &str) {
    #[cfg(target_os = "ios")]
    crate::ios::set_clipboard(text);
    // A scripted or headless run on the Mac keeps its clipboard to itself, so tapping Copy
    // or Share in a test doesn't overwrite the person's own.
    #[cfg(target_os = "macos")]
    if automated() {
        *TEST_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.to_string());
    } else {
        crate::mac::set_clipboard(text);
    }
    let _ = text;
}

#[cfg(target_os = "macos")]
static TEST_CLIPBOARD: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The run is driven by an agent or a test: an input script, live control, a capture or no
/// window (`PK_INPUT`, `PK_CONTROL`, `PK_CAPTURE`, `PK_HEADLESS`).
pub fn automated() -> bool {
    static A: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *A.get_or_init(|| ["INPUT", "CONTROL", "CAPTURE", "HEADLESS"].iter().any(|f| engine_env(f).is_some()))
}

/// The clipboard's text. On iOS, reading it shows the system's paste banner unless the
/// player pasted; read it only when the player asks.
pub fn clipboard() -> Option<String> {
    #[cfg(target_os = "ios")]
    return crate::ios::clipboard();
    #[cfg(target_os = "macos")]
    return if automated() { TEST_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).clone() } else { crate::mac::clipboard() };
    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    None
}

/// Open the share sheet with `text` and, optionally, a PNG (a screenshot from
/// `Renderer::capture_image(..).to_png()`, a score card). The Mac copies the text to the
/// clipboard (a private one in scripted and headless runs) and writes the image to the
/// temporary folder instead, and logs both.
pub fn share(text: &str, png: Option<&[u8]>) {
    #[cfg(target_os = "ios")]
    crate::ios::share(text, png);
    #[cfg(not(target_os = "ios"))]
    {
        set_clipboard(text);
        let path = png.map(|p| {
            let path = std::env::temp_dir().join("palmkiln-share.png");
            let _ = std::fs::write(&path, p);
            path
        });
        crate::log::info(format!("[platform] share \"{text}\"{}", path.map(|p| format!(" image {}", p.display())).unwrap_or_default()));
    }
}

/// iOS Low Power Mode is on (or the device is thermally stressed).
pub fn power_constrained() -> bool {
    #[cfg(target_os = "ios")]
    return crate::ios::power_constrained();
    #[cfg(not(target_os = "ios"))]
    false
}

pub fn open_url(url: &str) {
    #[cfg(target_os = "ios")]
    crate::ios::open_url(url);
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    let _ = url;
}

/// Device-local timestamp for stats (seconds since UNIX epoch).
pub fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Developer flag from the environment; empty values count as unset (the
/// simulator launcher forwards every variable, set or not).
pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// "IPHONE", "IPAD" or "MAC", for labels such as "FROM IPAD". Read on the main thread the
/// first time (UIKit), then cached.
pub fn device_kind() -> &'static str {
    static KIND: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    #[cfg(target_os = "ios")]
    {
        if let Some(k) = KIND.get() {
            return k;
        }
        match crate::ios::device_kind() {
            Some(k) => KIND.get_or_init(|| k),
            None => "DEVICE",
        }
    }
    #[cfg(not(target_os = "ios"))]
    KIND.get_or_init(|| "MAC")
}

// ------------------------------------------------------------------ Game Center
// No-ops off iOS. Every call is safe before sign-in (it does nothing).

/// Sign in to Game Center (iOS shows its sheet if the player isn't signed in yet).
pub fn game_center_start() {
    #[cfg(target_os = "ios")]
    crate::ios::gc_authenticate();
}

/// Signed in to Game Center.
pub fn game_center_ready() -> bool {
    #[cfg(target_os = "ios")]
    return crate::ios::gc_authenticated();
    #[cfg(not(target_os = "ios"))]
    false
}

/// True once after the player signs in, so everything earned so far can be sent.
pub fn game_center_signed_in() -> bool {
    #[cfg(target_os = "ios")]
    return crate::ios::gc_take_new_auth();
    #[cfg(not(target_os = "ios"))]
    false
}

/// Mark Game Center achievements as earned.
pub fn game_center_achievements(ids: &[&str]) {
    #[cfg(target_os = "ios")]
    crate::ios::gc_report(ids);
    let _ = ids;
}

/// Submit a leaderboard score.
pub fn game_center_score(board: &str, score: i64) {
    #[cfg(target_os = "ios")]
    crate::ios::gc_submit(board, score);
    let _ = (board, score);
}

/// Open the Game Center dashboard.
pub fn game_center_show() {
    #[cfg(target_os = "ios")]
    crate::ios::gc_show();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_flags_use_the_prefix_and_ignore_empty_values() {
        // Tests never call `configure`, so the default prefix applies.
        assert_eq!(config().env_prefix, "PK");
        std::env::set_var("PK_TEST_FLAG_SET", "1");
        std::env::set_var("PK_TEST_FLAG_EMPTY", "");
        assert_eq!(engine_env("TEST_FLAG_SET").as_deref(), Some("1"));
        assert_eq!(engine_env("TEST_FLAG_EMPTY"), None);
        assert_eq!(engine_env("TEST_FLAG_UNSET"), None);
    }

    #[test]
    fn screen_gpu_budget_sets_and_clears() {
        set_screen_gpu_budget(Some((25.0, 0.1)));
        let (g1, ms, min) = screen_gpu_budget().unwrap();
        assert_eq!((ms, min), (25.0, 0.25));
        set_screen_gpu_budget(Some((30.0, 0.5)));
        let (g2, ms, _) = screen_gpu_budget().unwrap();
        assert!(g2 != g1 && ms == 30.0);
        set_screen_gpu_budget(Some((f32::NAN, 0.5)));
        assert_eq!(screen_gpu_budget(), None);
        set_screen_gpu_budget(None);
        assert_eq!(screen_gpu_budget(), None);
    }

    #[test]
    fn screen_scale_is_clamped() {
        set_screen_scale(0.1);
        assert_eq!(screen_scale(), 0.25);
        set_screen_scale(f32::NAN);
        assert_eq!(screen_scale(), 1.0);
        set_screen_scale(0.67);
        assert_eq!(screen_scale(), 0.67);
        set_screen_scale(1.0);
    }

    #[test]
    fn window_size_ignores_nonsense() {
        assert_eq!(window_size(), (852.0, 393.0));
        set_window_size(0.0, 100.0);
        set_window_size(f32::NAN, 100.0);
        assert_eq!(window_size(), (852.0, 393.0));
        set_window_size(1180.0, 545.0);
        assert_eq!(window_size(), (1180.0, 545.0));
    }

    #[test]
    fn write_atomic_replaces_the_whole_file() {
        let dir = std::env::temp_dir().join(format!("palmkiln-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("save.bin");
        write_atomic(&path, b"first version").unwrap();
        write_atomic(&path, b"2nd").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"2nd");
        assert!(!path.with_extension("tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
