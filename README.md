# Palmkiln

**An agent-first engine for mobile games, written in Rust.**

Palmkiln is a small engine for iPhone and iPad games: a wgpu (Metal) sprite renderer, an optional 3D scene renderer (instanced meshes, sun shadows, effects, glTF), a native UIKit host, touch gestures, audio and procedural music, iCloud saves, Game Center and haptics. You develop on the Mac, where the same game runs in a window with the mouse acting as a finger.

It is built to be worked on by coding agents as well as people:

- **An agent can check its own work.** `PK_CAPTURE` renders a chosen frame offscreen to a PNG and exits, on a fixed 60 Hz clock so the same frame number always shows the same picture. Agents look at the image instead of guessing.
- **Nothing needs Xcode's GUI.** `scripts/ios_sim.sh` builds, installs and launches on any simulator from the command line, forwarding every `PK_*` flag. Xcode projects come from a text file (XcodeGen).
- **Captures need no window.** `PK_HEADLESS=1` with `PK_CAPTURE` runs the game with no window, display or event loop and writes the same PNG a windowed capture would, so agents can capture while the Mac is in use or locked.
- **Runs are isolated by flags.** `PK_MUTE` (no audio device), `PK_DATA_DIR` (a separate save folder), `PK_CLOUD_DIR` (iCloud as a plain folder, so two dev hosts can test sync) and `PK_CAPTURE_ISOLATE` (ignore stray mouse input during a capture).
- **One small codebase to read.** About 8,300 lines, one sprite pipeline and one optional 3D pass, no editor and no hidden state. [`AGENTS.md`](AGENTS.md) tells an agent the rules, the commands and how to verify a change.

Games draw their art in code at launch (the SDF painter and atlas packer are part of the engine), so a game can ship with no asset files at all.

## Games made with Palmkiln

| Game | Platforms | |
|---|---|---|
| **Deadwall**: colony-survival RTS, thousands of infected on screen | iPhone, iPad | [App Store](https://apps.apple.com/us/app/deadwall/id6845838249) · [Website](https://skullchest.com/deadwall) |

### Using Palmkiln in a game

Depend on the `main` branch through git; your `Cargo.lock` pins the exact commit, so nothing changes until you run `cargo update -p palmkiln`:

```toml
[dependencies]
palmkiln = { git = "https://github.com/AWSNygma/palmkiln", branch = "main" }
```

To try engine changes in a game before pushing them, point Cargo at a local checkout in the game's (uncommitted) `.cargo/config.toml`:

```toml
[patch."https://github.com/AWSNygma/palmkiln"]
palmkiln = { path = "../palmkiln/crates/palmkiln" }
```

Before engine changes reach `main` they are checked against Deadwall (`scripts/check_deadwall.sh`), so `main` stays safe to pull. `CHANGELOG.md` says what a game must change when the API moves.

Palmkiln 0.1 is Deadwall's engine, taken out of the game so other games can share it. In the iPhone 18 Pro Max simulator Deadwall holds 60 fps with 15,000 awake infected attacking at once (23,000 to 28,000 sprites a frame).

## Quick start

```sh
# Rust and the iOS targets
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
brew install xcodegen            # only needed for the Xcode project

git clone https://github.com/AWSNygma/palmkiln.git && cd palmkiln

cargo run --release -p hello                 # the example on the Mac
scripts/ios_sim.sh "iPhone 17"               # the example in the iOS Simulator
PK_CAPTURE=/tmp/hello.png PK_CAPTURE_FRAME=30 PK_MUTE=1 cargo run --release -p hello   # one frame to a PNG
cargo test --release                         # tests
```

On the Mac: click to tap, drag to pan, scroll or trackpad-pinch to zoom, shift+drag for a long-press drag, trackpad rotation or Alt+scroll to twist. `PK_DEVICE=2622x1206@3` runs at a phone's resolution (see Engine flags).

To run on a device or ship to the App Store, open the example's Xcode project:

```sh
cd examples/hello/ios && xcodegen && open Hello.xcodeproj
```

Set your Team ID in Xcode's Signing settings (or `DEVELOPMENT_TEAM` in `project.yml`, without committing it), pick the Release configuration, and run.

## A game in 30 lines

```rust
use palmkiln::{camera, Cam, Config, Ctx, Filter, Frame, Game, Gesture, Rgba, TexId, Uv};

struct MyGame { tex: Option<TexId>, white: Uv, taps: u32 }

impl Game for MyGame {
    fn init(&mut self, ctx: &mut Ctx) {
        let rgba = vec![255u8; 4 * 4 * 4];                 // a 4x4 white texture
        self.tex = Some(ctx.gfx.create_texture(4, 4, &rgba, Filter::Linear));
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        for g in ctx.gestures {
            if let Gesture::Tap { .. } = g { self.taps += 1; }
        }
        frame.ui = camera::ui_uniform(ctx.screen);         // pixel space, y down
        frame.layer(self.tex.unwrap(), Cam::Ui);
        let s = 40.0 * ctx.ppp * (1 + self.taps % 5) as f32;
        frame.quad(ctx.screen.x / 2.0, ctx.screen.y / 2.0, s, s, self.white, Rgba::rgb(255, 180, 60));
    }

    fn suspend(&mut self) { /* save here: iOS may end the app after this */ }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "MyGame", env_prefix: "PK" });
    palmkiln::run("My Game", MyGame { tex: None, white: Uv([0, 0, 65535, 65535]), taps: 0 });
}
```

This is [`crates/palmkiln/examples/minimal.rs`](crates/palmkiln/examples/minimal.rs) (`cargo run --release -p palmkiln --example minimal`). [`examples/hello`](examples/hello/src/lib.rs) is a complete version with a painted atlas, a world camera, pinch zoom, text, sound and haptics, plus its iOS project.

## What's in it

| Module | What it does |
|---|---|
| `core` | `Game` trait (`init`, `frame`, `suspend`, `resume`) and `Ctx`: renderer, screen size, points-to-pixels, safe-area insets, frame time, gestures, raw touches (every finger down), twist, keys, keyboard and mouse (Mac) |
| `sprite` | `Frame`: layers of 32-byte instanced quads, each layer one draw call with its texture, camera (`Cam::World` or `Cam::Ui`) and optional clip rectangle (`set_clip`) |
| `gfx` | wgpu renderer (Metal only), textures (linear, nearest, mipmapped), per-frame uploads through a reused staging belt, offscreen capture to PNG |
| `terrain` | Height-blended splat terrain drawn under the sprite layers |
| `gfx3d` (feature `3d`) | 3D scene under the terrain and sprites: instanced vertex-coloured meshes, one sun with a shadow map, sky/ground ambient light, haze, billboard effects (smoke, dust, tracers, ground strokes), 4x MSAA HDR, render scale, replaceable shaders |
| `mesh` (feature `3d`) | `MeshBuilder` (boxes, cylinders, spikes, polygons, transforms), `MeshData`, GLB loading with textures baked into vertex colours (feature `gltf`) |
| `image` | CPU RGBA image, anti-aliased SDF shapes (circles, ellipses, rounded rects, polygons, lines), shelf atlas packer, mip downsampling, PNG encoder, PNG decoder (feature `png`) |
| `font` | 5x7 bitmap font baked into your atlas: measure, draw, centre, shadow |
| `text` (feature `text`) | TrueType/OpenType text: several fonts, a shared glyph atlas rasterized at drawable-pixel sizes, kerning (GPOS), wrapping, alignment, line height, tracking, shadow, outline, UI or world space |
| `input` | Gesture recognizer: down, tap, double tap, long press, drag, long-press drag, pinch (zoom and pan), two-finger twist; `Keyboard` (every key, held keys, modifiers, typed text) and `Mouse` for the Mac host |
| `camera` | `Camera2D`: zoom, pan, zoom about a point, screen/world conversion |
| `audio`, `synth` | cpal output, 40-voice mixer with per-sound caps, procedural music that follows an intensity value, WAV and FLAC (feature `flac`) clips in mono or stereo, looping music tracks with crossfades, a dialogue bus with a lip-sync meter and music ducking, game-written sound sources (`Source`) and gliding clip loops (`Looper`) for engines and ambience, sinc resampling, offline mixing for trailers, synthesis helpers (tones, saws, noise, pluck, filters, echo) |
| `cloud` | iCloud key-value store and documents with ordered background writes; a plain folder on the Mac |
| `platform` | `configure`, data directory, atomic writes, haptics (with an on/off setting), preferred frame rate, screen scale, Mac window size, Low Power Mode and thermal state, open URL, device kind, Game Center (sign-in, achievements, leaderboards, dashboard) |
| `ios` | Native UIKit host: UIScene lifecycle, `CADisplayLink` pacing (frame `dt` from its display times), multi-touch, exact safe areas, hidden home indicator, deferred edge gestures, Ambient audio session restored after interruptions |
| `app` | macOS dev host (winit): mouse as touch, full keyboard, wheel and right button, trackpad pinch and rotation, device emulation (`PK_DEVICE`), headless captures (`PK_HEADLESS`), 10 fps while the window is covered, timer pacing below 60 fps |

### A frame

1. The host (display link on iOS, winit redraw on the Mac) collects touches, runs them through the gesture recognizer and calls `Game::frame`. On iOS `ctx.dt` is the time between the frames' display times, which is steadier than the time between callbacks.
2. The game pushes sprites into the `Frame`, layer by layer.
3. The renderer uploads every instance once and draws each layer with one instanced call.
4. Audio runs on its own thread; the game sends it commands over a channel. The callback never allocates.

### Fill rate and screen scale

On phones the GPU's cost is mostly pixels: the terrain and blended sprites are shaded at the screen's full density (3x on most iPhones). `platform::set_screen_scale(0.67)` draws a 3x iPhone at 2x, 56% fewer pixels, and Core Animation scales the image up to the screen at no cost. `ctx.screen`, `ctx.ppp`, touch positions and the safe area all follow, so a layout written in `ppp` units doesn't change. It's a good response to `platform::power_constrained()`. iOS only; the Mac host always draws at 1.

Keep simulation and drawing apart in your game: a fixed-step simulation with interpolated drawing keeps it deterministic and testable without a GPU. Deadwall steps at 30 Hz and draws at 60.

## 3D

Turn on the `3d` feature (`gltf` adds GLB loading and PNG decoding). A 2D game that leaves it off builds and draws exactly as before; with it on, nothing 3D is allocated until a game uploads a mesh or enables a scene.

```rust
// init: build or load meshes once.
let mut b = palmkiln::mesh::MeshBuilder::new();
b.cube(Vec3::new(0.0, 0.5, 0.0), Vec3::splat(0.5), palmkiln::mesh::rgb(0xb07a48));
self.crate_mesh = ctx.gfx.upload_mesh(&b.finish());

// frame: fill the scene, then draw the HUD as usual on top.
let s = &mut frame.scene;
s.enabled = true;
s.look(eye, target, 0.85, ctx.screen.x / ctx.screen.y);
s.sun_dir = Vec3::new(-0.45, 0.8, 0.35).normalize();
s.shadow_center = target;
s.draw(self.crate_mesh, Mat4::from_translation(p), palmkiln::gfx3d::PLAIN);
s.plume(p + Vec3::Y * 2.0, 0.8, 1.0, [0.5, 0.5, 0.5, 0.6]);
```

[`crates/palmkiln/examples/scene3d.rs`](crates/palmkiln/examples/scene3d.rs) is a complete scene (`cargo run --release -p palmkiln --features 3d --example scene3d`; `EXAMPLE=scene3d scripts/ios_sim.sh` in the simulator).

How a 3D frame is drawn:

1. Instances are tested against the camera's view and the sun's shadow area (bounding spheres from `upload_mesh`; on up to 4 threads above 16,384 instances), grouped by mesh, and uploaded with the sprites through one staging belt.
2. A shadow pass (skipped when `shadow_strength` is 0) and the scene pass draw one instanced call per mesh. The scene pass renders into 4x MSAA colour and depth that live only in tile memory, resolved into a 32-bit HDR image (`Rg11b10Ufloat`).
3. The main pass starts by tone-mapping that image to the screen, then draws the terrain and sprite layers, so the HUD costs no extra pass.

`Renderer::configure_3d(Scene3DConfig { .. })` sets the shadow map size (default 2048), MSAA (1 or 4), HDR precision and the shaders. A game can replace `scene.wgsl` and `finish.wgsl` with its own, keeping the bindings; two texture arrays (`set_scene_layers`, `load_scene_layer`) feed them. `set_scene_scale(0.4..1)` renders the scene below the screen's resolution while the HUD stays sharp.

### Large scenes

- **Static instance groups.** `ctx.gfx.create_instance_group(mesh, &instances)` uploads many instances of one mesh once (forests, rocks, walls); `frame.scene.draw_group(id)` draws them each frame. They are kept on the GPU in spatial clusters of 64, and only clusters inside the view or the shadow area are drawn, so a frame costs nothing per instance on the CPU. 1.6 million cubes run at 436 fps on an M5 Max, against 65 fps drawn one by one ([`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)).
- **Levels of detail.** `ctx.gfx.set_mesh_lods(mesh, &[(0.06, Some(simpler)), (0.02, None)])` swaps in a simpler mesh when an instance's bounding sphere is under 6% of the screen height and stops drawing it under 2%. It applies to `draw` and to groups (per cluster).
- **Dynamic resolution.** `ctx.gfx.set_scene_gpu_budget(Some((ms, min_scale)))` keeps the GPU frame within `ms` by moving the scene's render scale between `min_scale` and 1, in steps of 0.05 at most twice a second; the HUD stays sharp. `scene_scale()` reads the current scale.

The 3D code comes from Dustline's engine and keeps its vertex, instance and shader layouts, so Dustline's desert shaders run on it unchanged (see `CHANGELOG.md`).

## Text and audio

```rust
// init: fonts once (TTF/OTF bytes), music decoded off the main thread in a real game.
let title = self.text.add_font(&std::fs::read("cinzel.ttf")?)?;
let body = self.text.add_font(&std::fs::read("noto_sans_display.ttf")?)?;
let rate = audio.sample_rate();
let camp = audio.add_clip(Clip::decode(&std::fs::read("music_camp.flac")?)?.resampled(rate), 1, 1.0).unwrap();
let click = audio.add_clip(Clip::decode(&std::fs::read("ui_click.wav")?)?, 4, 0.8).unwrap();
audio.play_music(MusicSource::Clip { id: camp, looped: true }, 1.5, 1.0);

// frame: sizes in drawable pixels (points times ppp).
let h1 = Style::new(title, 34.0 * ctx.ppp).color(Rgba::rgb(240, 200, 120)).outline(1.5 * ctx.ppp, Rgba::BLACK).shadow(0.0, 3.0, Rgba::new(0, 0, 0, 160));
self.text.draw(ctx.gfx, frame, "Camp", x, y, &h1);
frame.set_clip(Some([px, py, pw, ph]));             // a scrolling panel
let b = self.text.draw(ctx.gfx, frame, story, px + pad, py - scroll, &Style::new(body, 16.0 * ctx.ppp).wrap(pw - 2.0 * pad).line_height(1.25));
frame.set_clip(None);
audio.play_clip(click, 1.0, 0.0, 1.0);
```

Glyphs are rasterized on first use at the size they're drawn, into 1024-pixel atlas pages (up to 8 by default, the least recently used is reused after that), and only the new rows are uploaded. `Text::draw` leaves the frame on the layer it was on, so the game's sprites can follow. Kerning is read from the font's `GPOS` table (Google Fonts have no `kern` table, which is all fontdue reads). No shaping: ligatures and complex scripts aren't supported.

Dialogue, engines and a game's own score:

```rust
// A line of dialogue: the music ducks to 45% under it; `voice_level` drives a mouth.
audio.say(line, 1.0);
let open = audio.voice_level();                       // 0..1, every frame

// A looping engine whose loudness and pitch follow the throttle.
let engine = audio.add_source(Looper::new(Clip::decode(&engine_wav)?), Bus::Sfx).unwrap();
audio.set_param(engine, Looper::GAIN, 0.2 + 0.6 * throttle);
audio.set_param(engine, Looper::PITCH, 0.8 + 0.7 * rpm);

// Sound written in code runs in the callback (no allocation there): implement `Source`.
struct Drone { phase: f32, hz: f32 }
impl Source for Drone {
    fn render(&mut self, l: &mut [f32], r: &mut [f32], rate: u32) {
        for (a, b) in l.iter_mut().zip(r) {
            self.phase = (self.phase + self.hz / rate as f32).fract();
            let v = (self.phase * 2.0 - 1.0) * 0.1;
            *a += v;
            *b += v;
        }
    }
    fn set_param(&mut self, _p: u16, hz: f32) { self.hz = hz; }
}
let drone = audio.add_source(Drone { phase: 0.0, hz: 40.0 }, Bus::Sfx).unwrap();
```

A source on `Bus::Music` follows the music volume and ducks under dialogue; a game with its own score plays it as a source and starts with `Audio::with_music(bank, MusicSource::Silence)`, so the built-in score never sounds. Up to 32 sources at once; removed ones are dropped on the game thread.

Clips are 16-bit in memory, mono or stereo, at any rate; the mixer resamples linearly per voice (for pitch), and `Clip::resampled` does a windowed-sinc conversion once for music. A minute of 48 kHz stereo is 11 MB. `play_music` crossfades with equal power; `MusicSource::Synth` is the procedural score, which plays at start, so a game that never calls `play_music` sounds as before. The audio callback still never allocates or frees: released clips go back to the game thread.

[`crates/palmkiln/examples/text_audio.rs`](crates/palmkiln/examples/text_audio.rs) shows both (`cargo run --release -p palmkiln --features text,flac --example text_audio`; `EXAMPLE=text_audio FEATURES="text flac" scripts/ios_sim.sh`). It reads macOS's own fonts unless `PK_FONT_TITLE`/`PK_FONT_BODY` name others; Palmkiln ships no fonts.

## Cargo features

| Feature | Adds | Dependencies |
|---|---|---|
| `3d` | `gfx3d`, `mesh`, `Frame::scene`, `palmkiln::glam` | glam |
| `png` | `Image::from_png` | png |
| `gltf` | `mesh::load_glb` (implies `3d` and `png`) | gltf |
| `text` | `text` module (TrueType text) | fontdue, ttf-parser |
| `flac` | `audio::Clip::from_flac` (WAV needs no feature) | claxon |

## Engine flags

The engine reads these from the environment. The prefix is `PK` unless the game sets another with `configure` (Deadwall uses `SF`). Empty values count as unset, because the simulator launcher forwards every variable.

| Flag | Effect |
|---|---|
| `PK_CAPTURE=path.png` | Render one frame offscreen to a PNG, then exit (status 0, or 1 if writing failed) |
| `PK_CAPTURE_FRAME=n` | Capture frame n (from 1) on a fixed 1/60 s clock; Mac only |
| `PK_CAPTURE_AT=secs` | Capture after this many seconds of real time (default 20) |
| `PK_CAPTURE_ISOLATE=1` | During a capture, ignore mouse and keyboard input to the window (Mac) |
| `PK_HEADLESS=1` | With `PK_CAPTURE`: no window, display or event loop (Mac). Runs `PK_CAPTURE_FRAME` frames, or `PK_CAPTURE_AT` seconds' worth, on the fixed 1/60 s clock, drawing each offscreen; the PNG matches a windowed capture. `PK_HEADLESS=last` draws only the captured frame (faster; the renderer's read-backs, such as `scene_drawn`, then lag). Size from `PK_DEVICE`, else `PK_WINDOW`, else the game's window size, at 2 pixels per point |
| `PK_MUTE=1` | Don't open an audio device |
| `PK_BENCH=secs` | Run in real time for this long after `PK_BENCH_WARMUP` seconds (default 2), print one `[bench] frames=… fps=… \| frame ms … \| game ms … \| render-cpu ms … \| gpu ms …` line and exit. On the Mac, presents without vsync |
| `PK_BENCH_OFFSCREEN=1` | With `PK_BENCH`, draw into an offscreen texture instead of the window (works with the screen locked) |
| `PK_WINDOW=WxH` or `WxHpt` | Mac window of this many physical pixels, or points (default `platform::set_window_size`, else 852x393 points) |
| `PK_GPU_TIMING=1` | Log the GPU time of the main pass every 2 s (`[gpu] frames=… pass avg=… p95=… max=…`); `Renderer::gpu_ms()` returns the latest |
| `PK_SCREEN_SCALE=0.25..1` | Starting value of `platform::set_screen_scale` (iOS) |
| `PK_DATA_DIR=dir` | Use this folder for saves instead of Application Support (Mac) |
| `PK_CLOUD_DIR=dir` | Use this folder as iCloud (Mac), so two hosts with different `PK_DATA_DIR`s sync through it |
| `PK_FAKE_NOTCH=1` | Simulate an iPhone safe area on the Mac |
| `PK_DEVICE=WxH@S` | Mac: draw as a device with a W x H pixel drawable at S pixels per point (`2622x1206@3` is an iPhone 17 in landscape); `ctx.screen`, `ppp`, touches and captures follow, the window shows it scaled to fit (overrides `PK_WINDOW`) |
| `PK_DEVICE_SAFE=l,t,r,b` | Safe-area insets in points for `PK_DEVICE` (`62,0,62,21` for a landscape iPhone) |
| `PK_ART_LOG=1`, `PK_ATLAS_MANIFEST=file.csv` | Atlas packing diagnostics |

`[capture] frame index=… instances=… batches=…` on stdout reports what the captured frame drew.

## iOS project

`examples/hello/ios/` is the template to copy for a new game:

- `project.yml`: XcodeGen spec. The Rust library is built by a pre-build script and linked with `-l<crate>`; frameworks are UIKit, Metal, QuartzCore, Foundation, CoreGraphics, AudioToolbox, AVFAudio, CoreAudio and GameKit.
- `build_rust.sh`: picks the device or simulator target and debug or release from Xcode's settings, and copies the static library where Xcode looks for it.
- `Info.plist`: the scene manifest must name `PKSceneDelegate`, the engine's scene delegate. Landscape on iPhone, any orientation on iPad.
- `main.m`: calls the game's exported `extern "C"` entry point.
- `PrivacyInfo.xcprivacy`: no tracking and no data collected; declares the file-timestamp and boot-time APIs the Rust standard library uses.

iCloud and Game Center need their capabilities on your App ID and an entitlements file; without them those calls do nothing.

## Requirements

- macOS with Xcode and the iOS SDK. Built and tested with Rust 1.98, Xcode 27.2 and XcodeGen 2.46.
- iOS 16 or later. Only the Metal backend is compiled in, so the engine doesn't build for Android, Windows or Linux yet.

## Status

0.1 is the engine Deadwall ships with, made general: the save-folder name, the flag prefix and the Objective-C class names are no longer the game's. [`docs/ENGINE_REVIEW.md`](docs/ENGINE_REVIEW.md) measures where Deadwall's frames go on Palmkiln, compares other engines and orders the next steps. [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md) runs the same 2D and 3D scenes in Palmkiln, Bevy and Godot (`scripts/compare_engines.sh`). Planned next:

- Publishing the crate on crates.io.

## License

Copyright © 2026 Mark Baldwin. All rights reserved for now; an open-source license is being chosen.
