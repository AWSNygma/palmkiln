//! Bevy's `bevymark` and `many_cubes` stress tests as one Android library, for
//! `benches/bevy_android.sh`, which copies the two examples next to this file (`main` made
//! public, arguments read from `BEVY_ARGS` instead of the command line) and packages it with
//! `scripts/android.sh`. `BENCH=many_cubes` picks the 3D one.

mod bevymark;
mod many_cubes;

/// The example's arguments from `BEVY_ARGS` (Android apps get no command line).
pub(crate) fn args<T: argh::FromArgs>(name: &str) -> T {
    let s = std::env::var("BEVY_ARGS").unwrap_or_default();
    let v: Vec<&str> = s.split_whitespace().collect();
    T::from_args(&[name], &v).unwrap_or_else(|e| panic!("BEVY_ARGS={s}: {}", e.output))
}

/// The same `palmkiln.env` flag file Palmkiln's Android host reads: `NAME=value` lines.
fn read_flags(path: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let _ = std::fs::remove_file(path);
    for line in text.lines() {
        if let Some((k, v)) = line.trim().split_once('=') {
            // SAFETY: at launch, before Bevy starts any thread.
            unsafe { std::env::set_var(k.trim(), v.trim()) };
        }
    }
}

#[unsafe(no_mangle)]
fn android_main(app: bevy::android::android_activity::AndroidApp) {
    if let Some(ext) = app.external_data_path() {
        read_flags(&ext.join("palmkiln.env"));
    }
    let _ = bevy::android::ANDROID_APP.set(app);
    match std::env::var("BENCH").as_deref() {
        Ok("many_cubes") => many_cubes::main(),
        _ => bevymark::main(),
    }
}
