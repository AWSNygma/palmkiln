# Changelog

## Unreleased

Nothing a game has to change. Captures of Deadwall's `laststand`, `battle` and `roster` scenes and of `hello` are pixel-identical to 0.1.0.

- `platform::set_render_scale(f32)` / `render_scale()` and the `PK_RENDER_SCALE` flag: draw at 0.25 to 1 of the screen's pixel density on iOS (Core Animation scales it up). `ctx.screen`, `ppp`, touches and the safe area follow; touch slop stays the same in points. No effect on the Mac.
- `PK_GPU_TIMING=1` logs the main pass's GPU time every 2 s; `Renderer::gpu_ms()` returns the latest.
- `Core::tick_display(t)`: the iOS host now steps the game by the time between `CADisplayLink.targetTimestamp`s instead of between callbacks, for steadier motion. `Core::tick()` is unchanged.
- The renderer records its uploads before taking the drawable, and holds it only for the draw.
- Mixer: stealing a voice no longer allocates in the audio callback; voices mix over 256-frame blocks and chord frequencies are computed once per chord (40 voices plus music on the Mac: 10-20% less CPU, same output). The 16-bit output path sizes its buffer up front.
- `configure` called after the config was already read (for example after building the game value passed to `run`) now prints a `[config]` warning instead of being silently ignored. Deadwall must call it before `Shell::new()`.
- The capture flags are read once at start instead of every frame. The `[audio] disabled` message names the game's flag prefix.
- Tests validate the WGSL shaders with naga (dev-dependency only). CI also runs clippy for the iOS host.

## Unreleased

- `scripts/check_deadwall.sh`: runs Deadwall's tests and iOS build against the engine checkout, before pushing to `main`.
- README: how a game depends on Palmkiln through git and tries a local checkout.

## 0.1.0 (2026-12-22)

First release, taken from Deadwall's engine (`sf_engine` in Deadwall 1.3.2) and made general.

- `palmkiln::configure(Config { data_dir_name, env_prefix })` sets the save-folder name (was fixed to `Swarmfall`) and the prefix of the engine's flags (was `SF`).
- Engine flags are read with `platform::engine_env` and default to the `PK_` prefix: `PK_CAPTURE`, `PK_CAPTURE_FRAME`, `PK_CAPTURE_AT`, `PK_CAPTURE_ISOLATE`, `PK_MUTE`, `PK_DATA_DIR`, `PK_CLOUD_DIR`, `PK_FAKE_NOTCH`, `PK_ART_LOG`, `PK_ATLAS_MANIFEST`.
- Objective-C classes are `PKAppDelegate`, `PKSceneDelegate`, `PKGameViewController`, `PKGameView`, `PKAudioObserver` and `PKCloudObserver` (were `SF…`). A game's `Info.plist` must name `PKSceneDelegate`.
- Capture log lines are `[capture] …` and `[atlas] …`.
- `examples/hello` (a complete game with its iOS project), `examples/minimal.rs`, `scripts/ios_sim.sh`, CI.

### Moving Deadwall onto Palmkiln

Call `palmkiln::configure(Config { data_dir_name: "Swarmfall", env_prefix: "SF" })` before anything else (in `swarmfall::run`, before `shell::Shell::new()`, which reads the data directory), so saves stay where they are and the `SF_*` flags keep working, and change `SFSceneDelegate` to `PKSceneDelegate` in `ios/Info.plist`.
