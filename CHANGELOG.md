# Changelog

## Unreleased

- CI job `deadwall`: builds and tests Deadwall against every engine commit (branch from the `DEADWALL_REF` repository variable).
- README: how a game depends on Palmkiln through git and tries a local checkout.

## 0.1.0 (2026-12-22)

First release, taken from Deadwall's engine (`sf_engine` in Deadwall 1.3.2) and made general.

- `palmkiln::configure(Config { data_dir_name, env_prefix })` sets the save-folder name (was fixed to `Swarmfall`) and the prefix of the engine's flags (was `SF`).
- Engine flags are read with `platform::engine_env` and default to the `PK_` prefix: `PK_CAPTURE`, `PK_CAPTURE_FRAME`, `PK_CAPTURE_AT`, `PK_CAPTURE_ISOLATE`, `PK_MUTE`, `PK_DATA_DIR`, `PK_CLOUD_DIR`, `PK_FAKE_NOTCH`, `PK_ART_LOG`, `PK_ATLAS_MANIFEST`.
- Objective-C classes are `PKAppDelegate`, `PKSceneDelegate`, `PKGameViewController`, `PKGameView`, `PKAudioObserver` and `PKCloudObserver` (were `SF…`). A game's `Info.plist` must name `PKSceneDelegate`.
- Capture log lines are `[capture] …` and `[atlas] …`.
- `examples/hello` (a complete game with its iOS project), `examples/minimal.rs`, `scripts/ios_sim.sh`, CI.

### Moving Deadwall onto Palmkiln

Call `palmkiln::configure(Config { data_dir_name: "Swarmfall", env_prefix: "SF" })` before anything else, so saves stay where they are and the `SF_*` flags keep working, and change `SFSceneDelegate` to `PKSceneDelegate` in `ios/Info.plist`.
