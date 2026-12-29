# Working on Palmkiln (for coding agents)

Palmkiln is a small Rust engine for iPhone and iPad games. Read `README.md` for what each module does. This file is how to change it safely.

## Layout

- `crates/palmkiln/`: the engine. All source is in `src/`, one file per module.
- `crates/palmkiln/examples/minimal.rs`: the README's example. Keep it identical to the README.
- `crates/palmkiln/examples/scene3d.rs`: the 3D example (feature `3d`). `scene.wgsl` and `finish.wgsl` are the default 3D shaders.
- `crates/palmkiln/examples/text_audio.rs`: TrueType text, clipping, file audio and twist (features `text`, `flac`).
- `crates/palmkiln/testdata/`: small audio files made for the tests. Palmkiln is public: commit no fonts, art or audio from games.
- `crates/palmkiln/examples/bench2d.rs`, `bench3d.rs`: Bevy's `bevymark` and `many_cubes` scenes, for `PK_BENCH` runs. `benches/godot/` is the same pair in Godot; `scripts/compare_engines.sh` runs all three (`docs/BENCHMARKS.md`).
- `crates/palmkiln/examples/model_viewer.rs`: the PBR example (feature `pbr`). `pbr.wgsl` (meshes, shadows, quads), `pbr_post.wgsl` (bloom, finish) and `pbr_env.wgsl` (environment prefilter) are its shaders; `pbr.rs` is the scene API, `pbr_gpu.rs` the renderer.
- `examples/hello/`: a complete game plus its iOS project (`ios/`), the template for new games.
- `tools/pack/`: the asset builder (`palmkiln-pack`), a Mac tool with its own dependencies. Not a default member: test it with `-p palmkiln-pack`.
- `scripts/bench_phone.py`: the bench examples on a connected iPhone against `benches/phone/<model>.json`.
- `examples/hello/tests/replays/`: a recording with its accepted state and pictures, played by `cargo test`.
- `scripts/ios_sim.sh`: build, install and launch an example on a simulator.
- `scripts/check_deadwall.sh`: Deadwall's tests and iOS build against this engine (needs `~/swarmfall`).
- `scripts/palmkiln_mcp.py`: an MCP server over live control, for agents that speak MCP (Python standard library).

## Commands

```sh
cargo test --release                                   # all tests
cargo test --release --all-features                    # with 3D, PNG and glTF
cargo test --all-features                              # debug: Objective-C message types, overflow, Rapier's assertions
python3 scripts/test_mcp.py                            # the MCP server
cargo test -p palmkiln-pack                            # the asset builder
scripts/bench_phone.py                                 # benchmarks on a connected, unlocked iPhone
cargo clippy --release --all-targets --all-features -- -D warnings
cargo clippy --release --all-targets -- -D warnings    # must be clean (CI fails on warnings)
IPHONEOS_DEPLOYMENT_TARGET=16.0 cargo clippy --release -p palmkiln -p hello --target aarch64-apple-ios -- -D warnings   # the iOS host too
cargo run --release -p hello                           # run on the Mac
scripts/ios_sim.sh "iPhone 17"                         # run in the iOS Simulator
IPHONEOS_DEPLOYMENT_TARGET=16.0 cargo build --release -p hello --lib --target aarch64-apple-ios   # device build links
```

Use `PK_MUTE=1` for every automated run, so nothing opens an audio device.

## Verify what you changed

A change isn't done until you have seen it work.

- **3D:** `PK_CAPTURE=/tmp/x.png PK_CAPTURE_FRAME=60 PK_CAPTURE_ISOLATE=1 PK_MUTE=1 cargo run --release -p palmkiln --features 3d --example scene3d`, and `EXAMPLE=scene3d scripts/ios_sim.sh` for iPhone and iPad. The HUD shows how many instances survived culling. A culling change must leave the picture unchanged.
- **Text and audio:** `PK_CAPTURE=/tmp/x.png PK_CAPTURE_FRAME=90 PK_CAPTURE_ISOLATE=1 PK_MUTE=1 cargo run --release -p palmkiln --features text,flac --example text_audio` (with `--features shaping,flac` the Arabic and Hebrew line joins and reads right to left; its last status line shows a timing that changes every run). Fallback and shaping tests use macOS's Hiragino Sans GB and SF Arabic and skip without them. Streaming music (`audio_stream`) has its own allocation test in `audio::tests`. Text tests use macOS's Arial (or `PK_TEST_FONT`); tests that use a game's fonts or music skip when the files are absent. The audio tests count allocations in the mixer: keep them at zero. A simulator app can't read `~/Desktop` or `~/Documents` (macOS asks for permission and the app hangs at the prompt), so copy test files to `/tmp` before passing their paths in `PK_*` flags.
- **UI:** `PK_HEADLESS=1 PK_INPUT=script.txt PK_CAPTURE=/tmp/x.png PK_CAPTURE_FRAME=90 PK_DUMP=/tmp/x.json PK_MUTE=1 cargo run --release -p palmkiln --example ui` with a script that taps widgets by name (`tap settings.music`, `type Mark`, `key Down`); the dump has each widget's role, value and `enabled`. `PK_LANG=fr` checks a translation. In the simulator, `PK_A11Y_LOG=1 PK_LOG_FILE=/tmp/a11y.log` logs what VoiceOver would read (the simulator has no VoiceOver); with `defaults write com.apple.iphonesimulator ConnectHardwareKeyboard -bool false` a tapped text field shows the on-screen keyboard. Typing on it and VoiceOver gestures need a device.
- **2D effects:** `PK_HEADLESS=1 PK_CAPTURE=/tmp/x.png PK_CAPTURE_FRAME=40 PK_MUTE=1 cargo run --release -p palmkiln --example lights`. `gfx::tests` reads back blend modes, a custom shader, a shadow behind a wall and the graded world beside an untouched HUD; extend those when changing `fx2d` or `post2d`. A frame with no material, lights or post must stay pixel-identical (compare `hello` and Deadwall captures).
- **Phone or iPad layouts on the Mac:** `PK_DEVICE=2622x1206@3 PK_DEVICE_SAFE=62,0,62,21` (pixels@scale, insets in points) makes `ctx.screen`, `ppp`, `safe` and captures match a device.
- **PBR (feature `pbr`):** `PK_MODEL=a.glb PK_CAPTURE=/tmp/x.png PK_CAPTURE_FRAME=30 PK_CAPTURE_ISOLATE=1 PK_MUTE=1 cargo run --release -p palmkiln --features pbr --example model_viewer` (no `PK_MODEL`: metallic/roughness spheres), and `EXAMPLE=model_viewer FEATURES=pbr scripts/ios_sim.sh` for iPhone and iPad. Simulator apps can't open files under `~/Desktop` (macOS privacy prompt; the app hangs in `open`): copy models to `/tmp` first. Don't commit game assets. `PK_GPU_TIMING=1` with a capture logs the frame's offscreen cost.
- **Play it, don't guess:** write an input script (`PK_INPUT`, README "Driving a game") that taps by target name, capture the frames you need in one run (`PK_CAPTURE_FRAME=30,90,150`), and read `PK_DUMP`'s JSON for numbers instead of reading pixels. A game should name its buttons with `frame.target` and report its state from `Game::inspect`. For back-and-forth checks, `PK_HEADLESS=1 PK_CONTROL=stdin`. Engine changes keep the same script producing the same frames.
- **Anything visible:** capture a frame and look at the PNG.
  `PK_CAPTURE=/tmp/x.png PK_CAPTURE_FRAME=30 PK_CAPTURE_ISOLATE=1 PK_MUTE=1 cargo run --release -p hello`
  Add `PK_HEADLESS=1` to capture with no window (same pixels); prefer it while Mark is using the Mac. Captures from a host change must match before and after, headless and windowed.
  Frames are on a fixed 1/60 s clock, so the same frame number gives the same picture. Capture before and after a renderer change and compare pixels; a refactor should change none.
- **iOS host, touches, safe areas, audio session:** run in the simulator and take a screenshot with `xcrun simctl io booted screenshot /tmp/sim.png`. Check an iPhone (landscape, Dynamic Island on the left or right) and an iPad.
- **Performance:** measure, don't guess. `PK_BENCH=8 PK_WINDOW=1920x1080 PK_MUTE=1 cargo run --release -p palmkiln --features 3d --example bench3d` prints frame, game, render-CPU and GPU milliseconds (avg, p50, p95, p99, max). If the screen is locked the window can't present and the line says `skipped=`; add `PK_BENCH_OFFSCREEN=1`. Light scenes on the Mac hit a ceiling of about 450-500 fps from window presentation; compare at loads above it. On the Mac, `xcrun xctrace record --template 'Time Profiler' --launch -- target/release/hello` and compare main-thread samples before and after. For the GPU, `PK_GPU_TIMING=1` logs the main pass's GPU time every 2 s (real-time runs, not `PK_CAPTURE_FRAME`). A lightly loaded GPU runs at a low clock, so compare only runs at similar load, and keep the window uncovered: a covered window presents without waiting for the display and frame times stop meaning anything. Simulator numbers are not phone numbers; say which you measured. On a phone, `scripts/bench_phone.py` compares with the last accepted run and exits 1 if something got slower; `--save` accepts, for a change that is meant to cost time.
- **Shaders:** `cargo test` validates the WGSL with naga (`gfx::tests::shaders_validate`, `gfx3d::tests`, `pbr_gpu::tests::pbr_shaders_validate`); add new shaders there.
- **Services:** `PK_HEADLESS=1 PK_INPUT=script.txt ... cargo run --release -p palmkiln --example services` taps each button by name (`tap buy_full`, `tap notify`); the stand-in store, `notify::pending()` and the logged share make them scriptable on the Mac. Its Copy button writes the Mac's real clipboard. In the simulator (`PK_STORE=fake`) the share sheet and the notification prompt appear in screenshots and HTTP reaches the network.
- **Recording:** `PK_RECORD=/tmp/r.txt` then `PK_INPUT=/tmp/r.txt`; `core::tests::a_recording_plays_back_exactly` covers every kind of input. New input kinds need a script command and a line in `script::Recorder`.
- **Shared saves:** `save_sync::tests::any_order_of_things_ends_well` plays random orders of saving, going offline, failing uploads and deleting on two devices; after changing how it decides, run it once with a few thousand seeds. iCloud itself needs two devices.
- **Replay tests:** `cargo test -p hello --test replays` plays `examples/hello/tests/replays/`. When one fails, read the message and look at the pictures in `target/replays/` before accepting anything with `PK_UPDATE_GOLDEN=1`; an engine change that alters them needs a reason. Fixing a bug someone recorded? Keep the recording as a test. Anything new that reaches a game from outside (a clock, a sensor, a thread) has to stand still under `platform::repeatable()`.
- **MCP server:** pipe JSON-RPC lines into `python3 scripts/palmkiln_mcp.py` (`initialize`, then `tools/call` with `launch` `{"command": "target/release/hello"}`, `step`, `capture`, `quit`) and check each reply; a capture comes back as a base64 PNG.
- **Memory warnings:** the script command `memory` or `platform::simulate_memory_warning()` delivers one on the Mac; `core::tests` checks it reaches `Game::memory_warning`.
- **Device-only behaviour** (haptics and haptic patterns, Game Center, iCloud, real purchases, notifications arriving, VoiceOver, thermal state, MetricKit reports, real memory warnings, Core Motion tilt) can't be checked in CI or the simulator. Say so when you report.

## Rules

- **Games pull `main`.** Deadwall depends on this repository's `main` branch through git (its `Cargo.lock` pins a commit; it updates with `scripts/engine.sh update`). Before pushing to `main`, run `scripts/check_deadwall.sh`: it runs Deadwall's tests and iOS build against your engine checkout (Deadwall's repository is private, so this can't run in public CI). If it fails, fix the engine or keep the old API next to the new one; never push a `main` that breaks Deadwall.
- **Games depend on this API.** Deadwall is on the App Store. Don't rename or remove a public item, or change what a flag does, without a note in `CHANGELOG.md` saying how a game updates. Prefer adding.
- **Saves must keep loading.** Don't change `platform::data_dir`, `write_atomic` or the cloud key and file layout in a way that loses a player's data. `Config::data_dir_name` must stay what a shipped game set.
- **Objective-C class names** (`PKAppDelegate`, `PKSceneDelegate`, ...) are referenced from each game's `Info.plist`. Renaming one breaks every game's launch.
- **Objective-C messages.** `msg_send!` return and argument types must be the method's own (`*const c_void` for `const void *`, not `*const u8`): debug builds panic on a mismatch, release builds don't look. Run the debug tests after touching any.
- **Main thread on iOS.** UIKit calls must run on the main thread. Callbacks that may arrive on another thread (audio interruptions, iCloud notifications) only set a flag that the next frame reads.
- **No allocation in the audio callback.** The mixer pre-allocates its voices and mixes on the stack; commands it handles there (`Play`, ...) must not allocate or free either. Freeing counts: the command channel is bounded (`sync_channel`) because an unbounded `mpsc` channel frees on the receiving side. Allocation tests must send commands at a game's rate (dozens a callback), not one or two.
- **Metal only.** Don't add wgpu backends or platform crates without asking; app size and build time matter.
- **Features stay optional.** 3D, PNG and glTF are behind cargo features; a game without them must build and draw exactly as before (check with Deadwall-style 2D captures).
- **3D layouts are shared with Dustline.** `Vertex3` (36 bytes), `Instance` (80), `Fx` (52), the scene uniform and the shader bindings match Dustline's shaders (`gfx3d::tests::layouts_match_dustline`). Change them only with a CHANGELOG note.
- **Keep it small.** No editor, no ECS, no scripting layer. Games own their simulation; the engine draws, plays sound and talks to the OS.
- **Style:** follow the file you're in. Don't run `cargo fmt` over the whole tree; some files keep long lines on purpose.
- **Secrets:** never commit a Team ID (`DEVELOPMENT_TEAM`), passwords, tokens or signing material. `project.yml` ships with `DEVELOPMENT_TEAM: ""`.
- **Docs:** update `README.md` (module table, flags) and `CHANGELOG.md` with any change in behaviour.
- **Improvements log:** when you solve a real technical challenge (a performance problem, a platform surprise, a design decision with trade-offs), add an entry to `improvements/` as described in `improvements/README.md`: the problem in numbers, the options, the decision and who made it, the result. `CHANGELOG.md` says what changed; the log says why.

## Adding an engine flag

Read it with `platform::engine_env("NAME")`, never `std::env::var("PK_NAME")`, so a game's own prefix applies. Add it to the flags table in `README.md`. `scripts/ios_sim.sh` forwards every `PK_*` variable already.
