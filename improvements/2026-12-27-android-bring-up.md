# Bringing up the Android host: the problems found on the way

2026-12-27. Branch `android` (commits `96cd18f`, `43f1bb5`, `b873b31`), not merged to `main`.
Phone: Samsung Galaxy A14 5G (SM-A146U, Dimensity 700, Mali-G57 MC2, 4 GB RAM, Android 13,
90 Hz 2408x1080 screen) on USB to the Mac.

Mark asked for Palmkiln benchmarks on the phone, against Bevy and Godot, and for as much of
the engine as possible to be tested there. Palmkiln was Metal-only, so this needed an Android
host first. Each section below is one problem and its fix; the benchmark numbers are in
`docs/BENCHMARKS.md`.

## The engine was Metal-only

- **Problem:** wgpu was built with only the Metal backend, and the project's rules say not to
  add backends without asking, because app size and build time matter.
- **Decision (Mark):** add Vulkan for Android only, on a branch. It's a target-specific
  dependency (`[target.'cfg(target_os = "android")'.dependencies] wgpu = { features =
  ["vulkan"] }`), so iOS and Mac builds compile exactly what they did before.
- **Result:** Mac captures byte-identical to `main`; Deadwall's tests and iOS build pass on
  the branch (`scripts/check_deadwall.sh`).

## Which Android host

- **Options:** winit over `NativeActivity` (the Mac host already uses winit; no Java code),
  winit over `GameActivity` (better input and IME, but needs a Java library and Gradle), or a
  hand-written NDK host.
- **Decision:** winit with `NativeActivity`. With no Java code the APK can be built by the
  SDK's own tools (`aapt2`, `zipalign`, `apksigner`), with no Gradle or Android Studio, which
  keeps the "nothing needs a GUI" rule (`scripts/android.sh`). The cost: the on-screen
  keyboard and Play Billing, which need Java, aren't there yet.
- The key mapping moved from `app.rs` into `keymap.rs` so both winit hosts share it.

## Android apps have no environment variables

- **Problem:** every agent workflow (`PK_CAPTURE`, `PK_BENCH`, `PK_INPUT`) is driven by
  environment variables, and an Android app is started by the system with none.
- **Options:** intent extras (`am start --es`, read through JNI), system properties
  (`setprop debug.*`, values limited to 92 bytes), or a file.
- **Decision:** a file. `scripts/android.sh` pushes `NAME=value` lines as `palmkiln.env` into
  the app's external files folder (which `adb` can write on Android 13); the host sets them as
  environment variables at launch and deletes the file, so the next launch from the icon is a
  normal one. The working directory is that folder too, so a relative `PK_CAPTURE` lands where
  `adb pull` can read it. Input scripts are pushed beside it.
- **Snag:** the first version forwarded every shell variable starting with `PK_`, including
  the script's own helper variables. They were renamed.

## Output was invisible, and the last lines were lost

- **Problem:** stdout and stderr of an Android app go nowhere, so `[bench]` and `[capture]`
  lines never appeared.
- **Fix:** the host points file descriptors 1 and 2 at a pipe, and a thread writes each line
  to logcat with the tag `palmkiln`. A capture or benchmark ends with `process::exit`, which
  could kill the process before the thread wrote the result; an `atexit` handler now waits
  until the pipe is empty (at most 0.2 s).

## Cargo won't build an example as a library

- **Problem:** an Android app is a shared library (`cdylib`), and `cargo rustc --crate-type`
  refuses examples ("crate types can only be specified for libraries").
- **Fix:** the script generates a small wrapper crate per example (the example file as a
  module, `crate-type = ["cdylib"]`), sharing the checkout's target folder and lock file. The
  game side is one line beside `main`: `palmkiln::android_main!(main);`, which does nothing on
  other platforms. The same wrapper idea built Deadwall from a throwaway clone without
  changing its repository.

## The window comes and goes

- **Problem:** Android destroys the app's window whenever it leaves the screen; the renderer
  owned one surface for its whole life.
- **Fix:** the renderer keeps its `wgpu::Instance` and can drop and remake its surface
  (`drop_surface`, `set_surface`), keeping textures and pipelines. Checked: Home, then back
  into the app, the game kept its state and took taps. The first window after returning is
  portrait (the launcher's), then resizes to landscape.
- Audio keeps running in the background on Android (iOS suspends the app instead), so the
  mixer writes silence while the app is away.

## A purchase stand-in that would give unlocks away

- **Problem:** off iOS the store used the stand-in store by default, which "sells" every
  product at once. An Android build of a game would have handed out its unlocks for free.
- **Decision:** on Android the stand-in runs only with `PK_STORE`, as on iOS; otherwise a
  purchase fails with "no store on this platform". Real purchases need Google Play Billing.

## Samsung's full-screen notice swallowed taps

- **Problem:** the first time an app goes immersive, Samsung shows a "this app is using the
  full screen" panel that takes every touch, so scripted taps did nothing.
- **Fix (on the phone, not the engine):** `settings put secure immersive_mode_confirmations
  confirmed`, which marks the notice as seen, as dismissing it by hand would.

## The 2D benchmark was held back by texture reads

- **Problem:** 10,000 sprites took 19 ms of GPU time, about ten times what the Mali-G57's
  fill rate suggests.
- **Cause:** the bench draws a 256-pixel texture at 38 pixels without mipmaps (as Bevy's
  `bevymark` does), so every sample misses the texture cache. With the texture mipmapped
  (`create_texture_mipped`) or 32 pixels wide: 9.8 ms, 89 fps instead of 48.
- **Decision:** keep the bench as it is, so the comparison with Bevy stays fair, and say in
  `docs/BENCHMARKS.md` that games should mipmap sprites drawn much smaller than their atlas
  size on Android.

## Godot's export restarts adb

- **Problem:** every Godot Android export restarted the adb server, which closed `scrcpy`
  (the phone mirror that also keeps the screen awake). The phone then went to sleep and a
  later launch got no window, a black screen.
- **Fix:** restart `scrcpy --stay-awake` after Godot runs; noted in `AGENTS.md`. Godot's
  editor settings pointed at Android SDK and JDK folders that didn't exist; symlinks to
  Homebrew's copies fixed that without editing the settings file. Godot 4.8 also needed
  `build-tools;36.1.0`, `platforms;android-36` and `import_etc2_astc=true` in the project.

## Deadwall's menus froze after one frame

- **Problem:** Deadwall's menus ask for 30 fps. The Android host paced frames below 60 fps
  with a timer, but when the timer was already due by the time the event loop went idle, it
  waited for an event that never came. The screen showed the first frame and stopped.
- **Fix:** a frame that is already due is drawn at once (`android.rs`, `about_to_wait`). The
  Mac host already handled this case; the Android host had copied only half of it.

## Bevy on the phone

- Bevy 0.20.1 ran far below what its own work explains (29 fps with 1,000 sprites, its
  threads 14-21% busy, six of eight cores idle) and its 3D results varied from 7 to 67 fps
  between identical runs. We didn't profile it; `docs/BENCHMARKS.md` reports its numbers as
  out-of-the-box rather than its best case.

## Open

- Merge of `android` into `main` (waiting for Mark).
- Not on Android yet: Play Billing, notifications, HTTP, share sheet, clipboard, controllers,
  Core Motion's equivalent, video, the on-screen keyboard, release signing and AAB.
