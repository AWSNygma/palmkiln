# Palmkiln

**An agent-first engine for mobile games, written in Rust.**

Palmkiln is a small engine for iPhone and iPad games: a wgpu (Metal) sprite renderer, optional 3D renderers (instanced low-poly meshes; or physically based glTF models with skinning, morph targets, animation, image-based light, bloom and tone mapping), a native UIKit host, touch gestures, audio and procedural music, iCloud saves, Game Center and haptics. You develop on the Mac, where the same game runs in a window with the mouse acting as a finger.

It is built to be worked on by coding agents as well as people:

- **An agent can check its own work.** `PK_CAPTURE` renders a chosen frame offscreen to a PNG and exits, on a fixed 60 Hz clock so the same frame number always shows the same picture. Agents look at the image instead of guessing.
- **Nothing needs Xcode's GUI.** `scripts/ios_sim.sh` builds, installs and launches on any simulator from the command line, forwarding every `PK_*` flag. Xcode projects come from a text file (XcodeGen).
- **An agent can play the game and read its state.** `PK_INPUT` replays taps, drags, pinches and keys on the fixed clock; the game names its buttons with `frame.target`, so scripts tap them by name; `PK_DUMP` writes the frame's targets, text and counts plus the game's own state (`Game::inspect`) as JSON; `PK_CONTROL=stdin` drives a running game command by command (step, tap, capture, dump). See [Driving a game](#driving-a-game).
- **Captures need no window.** `PK_HEADLESS=1` with `PK_CAPTURE` runs the game with no window, display or event loop and writes the same PNG a windowed capture would, so agents can capture while the Mac is in use or locked.
- **Runs are isolated by flags.** `PK_MUTE` (no audio device), `PK_DATA_DIR` (a separate save folder), `PK_CLOUD_DIR` (iCloud as a plain folder, so two dev hosts can test sync) and `PK_CAPTURE_ISOLATE` (ignore stray mouse input during a capture).
- **One small codebase to read.** About 31,000 lines, one sprite pipeline and one optional 3D pass, no editor and no hidden state. [`AGENTS.md`](AGENTS.md) tells an agent the rules, the commands and how to verify a change.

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
| `core` | `Game` trait (`init`, `frame`, `suspend` once per trip to the background, `resume`, `memory_warning`, `inspect`) and `Ctx`: renderer, screen size, points-to-pixels, safe-area insets, frame time, gestures, raw touches (every finger down), twist, keys, keyboard and mouse (Mac) |
| `sprite` | `Frame`: layers of 32-byte instanced quads, each layer one draw call with its texture, camera (`Cam::World` or `Cam::Ui`), optional clip rectangle (`set_clip`) and material (`set_material`: blend mode, custom shader, parameters); nine-slice panels |
| `fx2d`, `post2d` | Sprite blend modes (alpha, add, multiply, screen) and custom WGSL sprite shaders; 2D lights (point and spot, up to 255) with hard shadows from occluder segments, normal maps, and line of sight; bloom, exposure, contrast, saturation, tint and vignette on the world, with the HUD drawn after `end_world` untouched |
| `gfx` | wgpu renderer (Metal only), textures (linear, nearest, mipmapped), per-frame uploads through a reused staging belt, offscreen capture to PNG |
| `terrain` | Height-blended splat terrain drawn under the sprite layers |
| `gfx3d` (feature `3d`) | 3D scene under the terrain and sprites: instanced vertex-coloured meshes, one sun with a shadow map, sky/ground ambient light, haze, billboard effects (smoke, dust, tracers, ground strokes), 4x MSAA HDR, render scale, replaceable shaders |
| `mesh` (feature `3d`) | `MeshBuilder` (boxes, cylinders, spikes, polygons, transforms), `MeshData`, GLB loading with textures baked into vertex colours (feature `gltf`) |
| `model` (feature `pbr`) | `ModelData::from_glb`: the whole glTF 2.0 scene (nodes, meshes with two UV sets, generated MikkTSpace tangents, skins, morph targets, clips, metallic-roughness materials, `KHR_materials_variants`, PNG and KTX2 images); models built in code (`Primitive::grid`, `quad`); `ModelInfo` |
| `anim` (feature `pbr`) | `Pose`; sampling clips (LINEAR, STEP, CUBICSPLINE) with crossfades or weighted blends; world matrices and `node_world` for attachments |
| `pbr` (feature `pbr`) | `PbrScene` (`Frame::pbr`): perspective or orthographic camera, `draw_model` with GPU skinning and morphs, sun with soft shadows, fill light, 8 point lights, image-based light, fog, particles, ribbons, decals, backdrop, bloom, tone mapping, grading; scenes rendered into textures |
| `ktx2` (feature `ktx2`, on with `pbr`) | `TextureData` on the CPU and KTX2 files: Zstandard supercompression, RGBA8, ASTC 4x4, BC7, RGB9E5, RGBA16F; ASTC decoded on the CPU where the GPU lacks it. `Renderer::create_texture_data` makes sprite textures from it, so 2D atlases stay ASTC-compressed (a quarter of RGBA8's memory) |
| `image` | CPU RGBA image, anti-aliased SDF shapes (circles, ellipses, rounded rects, polygons, lines), shelf atlas packer, mip downsampling, PNG encoder, PNG decoder (feature `png`) |
| `font` | 5x7 bitmap font baked into your atlas: measure, draw, centre, shadow |
| `ui` | Immediate-mode widgets: labels, buttons, selectable rows, toggles, sliders, text fields, panels, scrolling areas and lists, rows and columns in the safe area (above the on-screen keyboard); each widget a named target with a role and value; focus moved by arrows, Tab or a controller; a theme painted into your atlas; bitmap or TrueType text |
| `i18n` | String tables from JSON (nested keys, plural forms), the player's preferred languages and best match, CLDR plural rules for the common languages, `{name}` arguments, `tr` and `tr_n` |
| `script`, `control` | Input scripts (`PK_INPUT`) and live control (`PK_CONTROL`): taps, drags, pinches, keys and typing on the fixed clock, by position or by target name |
| `json` | A small JSON reader and writer (state dumps, string tables, sprite-sheet metadata) |
| `log` | `log::info`/`warn`/`error`/`debug`, plain or one JSON line each (`PK_LOG=json`), panics included |
| `testing` | Image comparison (`compare`, `diff_image`) and golden-image tests (`assert_golden`, feature `png`) |
| `replay` (feature `png`, Mac) | Recordings as tests: `replay_tests!` plays every script in a folder and compares the game's state and screenshots with accepted ones |
| `text` (feature `text`) | TrueType/OpenType text: several fonts, fallback fonts for characters a font lacks (`set_fallbacks`: CJK, symbols), a shared glyph atlas rasterized at drawable-pixel sizes, kerning (GPOS), wrapping (cached for long and wrapped text), alignment, line height, tracking, shadow, outline, UI or world space; with feature `shaping`, right-to-left lines in visual order and OpenType shaping (Arabic, Hebrew, Indic scripts) |
| `input` | Gesture recognizer: down, tap, double tap, long press, drag, long-press drag, pinch (zoom and pan), two-finger twist; `Keyboard` (every key, held keys, modifiers, typed text; the Mac, iPad and simulator hardware keyboards and the iOS on-screen keyboard) and `Mouse` for the Mac host |
| `physics` (feature `physics`) | 2D rigid bodies over Rapier in the game's units: circle, box, capsule, polygon and chain shapes, sensors, contact events, ray casts, point queries, hinge, rope and spring joints, debug outlines; `rapier2d` re-exported |
| `video` (feature `video`) | Movies (H.264, HEVC, ProRes) decoded in order with AVFoundation into a texture on the game's clock, looping, and the sound track as a mixer `Clip` |
| `store` | In-app purchases through StoreKit: products with local prices, buy, restore, Ask to Buy, owned unlocks remembered in the save folder; a stand-in store on the Mac and with `PK_STORE` |
| `notify`, `haptics`, `http` | Local notifications (permission, schedule by id, cancel, `pending`); Core Haptics patterns (taps and buzzes at chosen strength and sharpness); HTTP requests through NSURLSession, polled each frame |
| `pads`, `actions`, `motion` | Game controllers (Xbox, PlayStation, MFi) through GameController on iOS and the Mac: buttons with pressed and released edges, sticks, triggers; an action map binding keys, buttons, sticks and screen regions to named actions and axes, saved as text for rebinding; Core Motion gravity, rotation rate, attitude and tilt in screen directions |
| `camera` | `Camera2D`: zoom, pan, zoom about a point, screen/world conversion; `CameraRig`: smooth follow, dead zone, limits, trauma shake |
| `math` | `V2` operations (dot, length, rotate, lerp, move toward ...), `Rect` (hit tests, intersection, cuts into rows and columns for layout), `Transform2D`, `lerp`, `remap`, frame-rate independent `damp` |
| `rng` | Seeded `Rng` (ranges, chance, pick, weighted, shuffle, discs, gaussian) and noise: value, Perlin (2D, 3D), simplex, cellular, and `Noise` with fBm, ridged and turbulence octaves |
| `tween` | `Ease` (Godot's transitions in, out, in-out), `Tween` of numbers, vectors and colours with delay, loop and ping-pong, `Timer`, `Cooldown`, `FixedStep` (fixed-rate simulation with an interpolation factor) |
| `anim2d` | Sprite animation: clips of atlas frames with per-frame times (loop, once, ping-pong), an `Animator` that reports frame changes, loops and ends, Aseprite JSON import |
| `tilemap` | Tile maps from a tile set grid, drawn culled to the view; text-row maps for small levels; wall maps for pathfinding |
| `particles` | 2D particle emitters: rate and bursts, life, speed and spread, gravity, drag, size and colour over life, spin, velocity stretch |
| `collide` | Circle, rectangle, segment and polygon tests, separation vectors, rays and swept circles, and a `SpatialHash` for neighbour queries |
| `path` | Grid A* (4 or 8 directions, costs, no corner cutting), flow fields for crowds, path simplification |
| `assets` | `asset_dir` (the app bundle on iOS, an `assets` folder on the Mac), `read_asset`, a background `Loader` (with `panic = "unwind"` a panicking job reports `failed`; with `"abort"`, as in the `hello` template, a panic ends the app, so return a `Result`), and a `Watcher` for hot reload on the Mac (with `Renderer::replace_sprite_shader`) |
| `audio`, `synth` | cpal output, 40-voice mixer with per-sound caps, procedural music that follows an intensity value, WAV, FLAC (feature `flac`) and Ogg Vorbis (feature `ogg`) clips in mono or stereo, low-pass, high-pass and reverb on each bus (`audio_fx`), distance and pan for positional sound, looping music tracks with crossfades, a dialogue bus with a lip-sync meter and music ducking, game-written sound sources (`Source`) and gliding clip loops (`Looper`) for engines and ambience, music streamed from its file while it plays (`MusicStream`: WAV, FLAC, Ogg; about a second decoded ahead), sinc resampling, offline mixing for trailers, synthesis helpers (tones, saws, noise, pluck, filters, echo) |
| `cloud` | iCloud key-value store and documents with ordered background writes; a plain folder on the Mac |
| `save` | Save slots: each write checksummed and atomic, the save before kept as a backup that `load` falls back to when the newest is damaged; a version number for upgrading old saves; `pack` and `unpack` for bytes that go elsewhere (iCloud) |
| `save_sync` | One save shared by a player's devices through iCloud: uploads, takes newer games from other devices, and asks when two devices both played on (`Pull::Conflict`) |
| `atlas` | Sprites by name from an atlas that `tools/pack` made, and animations from numbered ones |
| `profile` | Named CPU timings (`profile::scope("ai")`) in the `PK_PERF` panel, its log lines and dumps; one flag check each when off |
| `platform` | `configure`, data directory, atomic writes, low-memory warnings (`simulate_memory_warning` to test them), MetricKit crash and hang reports saved as JSON (`start_diagnostics`, `diagnostics`), haptics (with an on/off setting), preferred frame rate (up to 120 on ProMotion), keep the screen awake, the App Store rating prompt, the share sheet, the clipboard, accessibility settings (Reduce Motion, text size, contrast, bold text, VoiceOver), screen scale, Mac window size, Low Power Mode and thermal state, open URL, device kind, Game Center (sign-in, achievements, leaderboards, dashboard) |
| `ios` | Native UIKit host: UIScene lifecycle, `CADisplayLink` pacing (frame `dt` from its display times), multi-touch, exact safe areas, hidden home indicator, deferred edge gestures, Ambient audio session restored after interruptions, hardware keyboards, the on-screen keyboard and its height, VoiceOver elements for named targets |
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

Three things are off until a scene sets them, and then cost only what they draw:

- **Bloom.** `s.bloom = SceneBloom { intensity: 0.4, ..Default::default() }` spreads light brighter than `threshold` (linear) before tone mapping: the PBR renderer's downsample and upsample chain, at most 512 pixels high. A game's own finish shader reads it at binding 4 and the intensity at `g.bloom.x`.
- **Mirror.** `s.mirror = Some(Mirror::at(0.0))` draws the scene a second time, reflected in the plane y = 0, at half resolution. The default shader doesn't show it; a game's own scene shader samples `mirror_tex` (binding 6) at `position.xy * g.mirror.zw` for wet streets, glass floors and water.
- **Parameters.** `s.params` is eight `vec4`s for a game's own shaders (`g.params`).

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

Characters a font lacks come from its fallbacks: `text.set_fallbacks(body, &[cjk, arabic])` (the line height stays the first font's). Long strings and wrapped paragraphs keep their line breaks between frames, so a story panel isn't wrapped again every frame. With feature `shaping`, lines with Arabic, Hebrew, Indic or other complex scripts are laid out in visual order (Unicode bidi) and shaped with rustybuzz (joined Arabic letters, marks, ligatures); other text keeps the faster path and its exact pixels.

Glyphs are rasterized on first use at the size they're drawn, into 1024-pixel atlas pages (up to 8 by default, the least recently used is reused after that), and only the new rows are uploaded. `Text::draw` leaves the frame on the layer it was on, so the game's sprites can follow. Kerning is read from the font's `GPOS` table (Google Fonts have no `kern` table, which is all fontdue reads). Without `shaping` there are no ligatures and complex scripts draw unjoined in logical order.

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

Long music streams instead of sitting decoded in memory (a 3-minute Ogg is 3 MB instead of 35 MB):

```rust
use palmkiln::audio::{Bus, MusicStream};

let (camp, handle) = MusicStream::open(&palmkiln::assets::asset_path("camp.ogg"), true, audio.sample_rate())?;
let id = audio.add_source(camp.gain(0.0), Bus::Music).unwrap();
audio.set_param(id, MusicStream::GAIN, 1.0);          // fade in; 0 to fade out, then remove_source
if handle.finished() { /* a track that doesn't loop has ended */ }
```

A worker thread decodes about a second ahead into a ring buffer that the callback reads without locking or allocating (tested); `handle.finished()` is also true for a one-shot track that was dropped unplayed, as in a muted run. `handle.underruns()` counts the times it fell behind. A file at another rate than the output is resampled linearly as it decodes.

Clips are 16-bit in memory, mono or stereo, at any rate; the mixer resamples linearly per voice (for pitch), and `Clip::resampled` does a windowed-sinc conversion once for music. A minute of 48 kHz stereo is 11 MB. `play_music` crossfades with equal power; `MusicSource::Synth` is the procedural score, which plays at start, so a game that never calls `play_music` sounds as before. The audio callback still never allocates or frees: released clips go back to the game thread.

Effects on a bus, and sound placed in the world:

```rust
use palmkiln::audio_fx::{spatial, Effects, FxBus};

audio.set_effects(FxBus::Master, Effects::muffled(800.0));     // under the pause menu
audio.set_effects(FxBus::Sfx, Effects::space(0.4, 0.8));       // a cave: reverb on effects
audio.set_effects(FxBus::Master, Effects::none());             // back to dry (glides 0.15 s)

let (gain, pan) = spatial(explosion, camera_centre, 200.0, 2000.0, 800.0); // near, far, pan width
audio.play_clip(boom, gain, pan, 1.0);
```

Buses are `Sfx` (effects), `Music`, `Voice` and `Master`. Each has a high-pass, a low-pass and a reverb (Freeverb), with cutoffs gliding in octaves so changes don't click; a bus with no effect costs nothing. A reverb's delay lines (about 100 KB) are made on the game thread the first time a bus asks for one. `spatial3` takes 3D positions and the listener's right vector. Ogg Vorbis (feature `ogg`) keeps music about ten times smaller than FLAC; `Clip::decode` reads it, trimmed to its last sample so loops are seamless.

[`crates/palmkiln/examples/text_audio.rs`](crates/palmkiln/examples/text_audio.rs) shows both (`cargo run --release -p palmkiln --features text,flac --example text_audio`; `EXAMPLE=text_audio FEATURES="text flac" scripts/ios_sim.sh`). It reads macOS's own fonts unless `PK_FONT_TITLE`/`PK_FONT_BODY` name others; Palmkiln ships no fonts.

## Physically based models

Turn on the `pbr` feature for glTF models drawn the way Bevy 0.20's `StandardMaterial` draws them (Hivebreakers' look comes from there): the Filament / glTF reference BRDF, physical light units with an exposure in EV100, image-based light and Tony McMapface tone mapping. It renders on its own under the terrain and sprites, next to (and over) the `3d` scene.

```rust
use palmkiln::pbr::{DrawOpts, EnvSource};

// Loading thread: parse and decode (PNG, KTX2, mips, tangents).
let mut data = ModelData::from_glb(&std::fs::read("hero.glb")?)?;
data.decode_unsupported(caps);                 // caps = ctx.gfx.texture_caps(), read on the main thread
// Main thread: upload. `Model` keeps the ModelInfo (nodes, clips, names, bounds).
let hero = ctx.gfx.upload_model(&data);
let sky = ctx.gfx.create_environment(&EnvSource::Sky(&|d| sky_colour(d)), 128);
let idle = hero.info().clip("idle").unwrap();
let mut pose = hero.info().rest_pose();

// Every frame.
hero.info().sample(idle, t, true, &mut pose, 1.0);
let s = &mut frame.pbr;
s.enabled = true;
s.look(eye, target, 0.8, ctx.screen.x / ctx.screen.y);
s.sun.direction = Vec3::new(-0.85, 0.68, 0.48).normalize();   // toward the sun
s.sun.illuminance = 2450.0;                                    // lux
s.environment = Some(sky);
s.env_intensity = 360.0;
s.shadow.center = Vec3::ZERO;
s.shadow.radius = 8.0;
s.draw_model(&hero, Mat4::IDENTITY, &DrawOpts { pose: Some(&pose), variant: Some(1), ..Default::default() });
let hand = hero.info().node("Bip01 R Hand").unwrap();
let sword_at = hero.info().node_world(&pose, hand);           // attach a weapon
```

[`crates/palmkiln/examples/model_viewer.rs`](crates/palmkiln/examples/model_viewer.rs) shows any GLB (`PK_MODEL=hero.glb cargo run --release -p palmkiln --features pbr --example model_viewer`, `EXAMPLE=model_viewer FEATURES=pbr scripts/ios_sim.sh` in the simulator); its doc comment lists its flags (clip, variant, copies, camera, tone map, fire, portrait, backdrop).

- **Models.** Skinned meshes (several skins per model; skins over one skeleton share one joint palette), morph targets (only non-zero weights are evaluated), material variants, `DrawOpts` tint, white hit `flash`, `opacity` (blended when below 1), `cast_shadow`, `hidden_meshes`, `unlit` and a `uv_offset` for scrolling textures. Materials: base colour, metallic-roughness, normal (with scale), occlusion, emissive, either UV set per texture, alpha opaque, mask (alpha-to-coverage under MSAA), blend (sorted back to front) or additive, double-sided, unlit, `extras` kept as JSON text. Images can be repainted in `ModelData::images` before upload (`TextureData::rebuild_mips`).
- **Light.** One sun with a 9-tap filtered shadow map fitted to a sphere the game gives (`Shadow`), an unshadowed fill light, up to 8 point lights (lumens, range, sphere radius), uniform ambient, an environment (`create_environment` from an equirectangular image or a sky function: prefiltered GGX cube map plus spherical-harmonic irradiance, rotatable), occlusion textures, linear fog with an optional height falloff.
- **Effects.** `particle` (camera-facing, rotated), `ribbon` (camera-facing strip), `quad` and `decal` (world-space quads; decals draw after opaque models), textured from any sprite texture, premultiplied, additive when alpha is 0.
- **Post.** Bloom (Bevy's settings and blend factors, soft-knee threshold, chain at most 512 pixels high), Tony McMapface, Khronos PBR Neutral or ACES, midtone contrast and saturation, post saturation, vignette, dither.
- **Views.** `PbrScene::backdrop` draws a texture behind the 3D view, untouched by light, fog and bloom. `Renderer::create_render_target` makes a texture that `Frame::pbr_offscreen(tex)` renders a scene into before the main view (portraits), transparent where `clear` alpha is 0; it keeps its image when not redrawn. `set_pbr_scale` renders the main view below screen resolution.

How a PBR frame is drawn, per view: draws are culled against the view and the shadow sphere, sorted by pipeline, model and material (blended ones back to front) and merged into instanced draws; a depth-only shadow pass; one scene pass into 4x MSAA colour and reversed-Z depth that stay in tile memory (resolved to `Rg11b10Ufloat`, or `Rgba16Float` when the view needs alpha); the bloom chain; then the finish draw (bloom composite, grading, tone map, dither) as the first draw of the main pass, under the terrain and sprites. Per-frame data goes through the staging belt into buffers that only grow. ASTC textures stay compressed on every Apple GPU since A8 and on Apple silicon Macs, and are decoded on the CPU elsewhere.

Measured on an Apple silicon Mac (offscreen, `PK_GPU_TIMING=1` with a capture, 1704x786, 4x MSAA, 2048 shadow map): 20 animated Ryzom heroes (21 primitives each over a 103-node skeleton; 421 primitive draws merged into 22 instanced calls, and 21 more for the shadow map) take 0.05 ms of CPU for animation and draw recording, 0.2 ms to record the frame and 1.2 ms until the GPU has finished it. Phone numbers are still to be measured.

## Cargo features

| Feature | Adds | Dependencies |
|---|---|---|
| `3d` | `gfx3d`, `mesh`, `Frame::scene`, `palmkiln::glam` | glam |
| `png` | `Image::from_png` | png |
| `gltf` | `mesh::load_glb` (implies `3d` and `png`) | gltf |
| `text` | `text` module (TrueType text) | fontdue, ttf-parser |
| `shaping` | Bidi and OpenType shaping in `text` (implies `text`) | rustybuzz, unicode-bidi |
| `ktx2` | `ktx2` module, `Renderer::create_texture_data` (compressed sprite textures) | ruzstd, astc-decode |
| `flac` | `audio::Clip::from_flac` (WAV needs no feature) | claxon |
| `ogg` | `audio::Clip::from_ogg` (Ogg Vorbis; `Clip::decode` detects it) | lewton |
| `physics` | `physics` module (Rapier 2D) | rapier2d |
| `video` | `video` module (iOS and the Mac); the Xcode project must link AVFoundation, CoreMedia and CoreVideo | none |
| `pbr` | `model`, `anim`, `pbr`, `Frame::pbr` (implies `gltf` and `ktx2`) | bevy_mikktspace |

## 2D toolkit

Small types a game calls, in place of the nodes Godot gives a scene tree: no ECS, no scripting, the game keeps its own state.

```rust
use palmkiln::{tween::*, rng::*, path::*, particles::*, anim2d::*, collide::*};

let mut step = FixedStep::new(30.0);                        // simulation at 30 Hz
for _ in step.ticks(ctx.dt) { world.tick(1.0 / 30.0); }
let alpha = step.alpha();                                   // draw between ticks

let mut slide = Tween::new(-300.0, 0.0, 0.4, Ease::OutBack); // a panel sliding in
let x = slide.update(ctx.dt);

let mut rng = Rng::new(seed);                               // same numbers every run
let height = Noise::new(7).get01(x, y);                     // simplex fBm

let path = grid.find_path((1, 1), (22, 10));                // A* on a tile grid
let field = grid.flow_field(&[base]);                       // every unit, one search

sparks.burst(80); sparks.update(ctx.dt); sparks.draw(frame);
walker.update(&sheet, ctx.dt); let f = walker.current(&sheet);
frame.nine_slice(x, y, w, h, panel_uv, 512, 512, [12.0; 4], ctx.ppp, Rgba::WHITE);
```

[`crates/palmkiln/examples/toolkit.rs`](crates/palmkiln/examples/toolkit.rs) puts them together: a tile map, an A* path walked by an animated sprite, sparks on tap with a camera shake, a nine-slice panel that slides in, and a ridged-noise swatch.

## UI

Immediate mode: the game keeps a `UiState` and a `Theme` and calls widgets every frame, inside the safe area. Each widget is a named target, so input scripts tap it by name, `PK_DUMP` lists it with its role and value, and VoiceOver reads it.

```rust
use palmkiln::{tr, Theme, ThemeArt, Ui, UiInput, UiState};

// init: paint the theme into the atlas that has the font
let art = ThemeArt::bake(&mut img, &mut packer);
self.font = Font::bake(&mut img, &mut packer);
self.theme = Theme::new(ctx.gfx.create_texture(256, 256, &img.data, Filter::Linear), art);

// frame
let mut ui = Ui::new(UiInput::of(ctx), frame, &mut self.ui, &mut self.font, &self.theme);
let panel = ui.area().place(ui.pt(360.0), ui.pt(300.0), 0.5, 0.5);
ui.scope("settings", |ui| ui.panel(panel, |ui| {
    ui.label(&tr("settings.title"));
    ui.toggle("Music", &mut self.music);                  // target "settings.music", value "on"
    ui.slider("Volume", &mut self.volume, 0.0..=1.0);     // VoiceOver swipes adjust it
    ui.text_field("Your name##name", &mut self.name, 16); // shows the on-screen keyboard
    ui.columns(2, |ui| {
        if ui.button("Back") { self.screen = Screen::Title; }
        if ui.button_enabled("Play", !self.name.is_empty()) { self.start(); }
    });
}));
```

- **Layout:** widgets fill the width of the current column; `row` puts them side by side at their own widths, `columns(n)` in equal cells, `column(rect, ..)` starts a column anywhere, `place(rect)` sets the next widget's rectangle and `space` adds a gap. Rectangles are drawable pixels; `ui.pt` converts points. `ui.area()` is the safe area above the on-screen keyboard.
- **Names:** a widget's target name is its scopes and its label in lower case with `_` for spaces (`settings.music`); `"Label##name"` picks the name, so translated labels keep their names. Repeats get `#2`, `#3`.
- **Scrolling:** `scroll(name, height, ..)` clips its widgets, scrolls by drag with momentum and by the wheel, and moves to the focused widget or the field being typed into; `list` is a scroll of selectable rows.
- **Focus:** arrows and Tab move focus through the widgets in drawing order, Enter or Space activates, left and right change toggles and sliders, Escape is `ui.back()`. `UiInput::with_nav` adds a controller's or the game's own navigation.
- **The world behind the UI:** `UiState::over(pos)` is true where last frame's widgets and panels were, so a game can ignore those touches.
- **Text:** the bitmap `Font` or, with feature `text`, `ui::TtFont { text, gfx, font }`; any type implementing `UiFont` works.
- **Translations:** `i18n::install(Strings::pick(&[("en", EN), ("fr", FR)], &platform::preferred_languages())?)`, then `tr("menu.play")` and `tr_n("colonists", n)` (`{"one": "{n} colonist", "other": "{n} colonists"}`). Missing keys show as the key and are logged once. `PK_LANG=fr` captures another language.

[`crates/palmkiln/examples/ui.rs`](crates/palmkiln/examples/ui.rs) is a settings panel and a list of saves in English and French (`PK_LANG=fr`).

## 2D effects

```rust
use palmkiln::{post2d::{encode_normal, Light2D, Sight2D}, Blend, SpriteMaterial};

// At load: a sprite shader is a WGSL `shade` function (see `fx2d::SHADER_PRELUDE`).
let ripple = ctx.gfx.create_sprite_shader(r#"
    fn shade(f: Frag) -> vec4<f32> {
        let w = sin(f.local.x * 12.0 + params.a.x * 1.7);
        let c = sample(f.uv) * f.color;
        return vec4<f32>(c.rgb * (0.85 + 0.15 * w), c.a);
    }"#)?;                                   // WGSL errors come back as Err
ctx.gfx.set_normal_map(atlas, &normals);     // relief: RGBA8 from `encode_normal`, the atlas's size
ctx.gfx.warm_up();                           // build lazily made pipelines now

// Every frame.
frame.set_material(SpriteMaterial::shader(ripple, [t, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
frame.quad(930.0, 470.0, 260.0, 160.0, pond_uv, water);
frame.set_blend(Blend::Add);                 // glows; Multiply darkens, Screen lightens
frame.quad(ember.x, ember.y, 10.0, 10.0, disc_uv, orange);
frame.set_material(SpriteMaterial::default());

frame.lights.enabled = true;
frame.lights.ambient = [0.10, 0.12, 0.22];
frame.lights.add(Light2D::point(torch, 300.0, [1.0, 0.62, 0.3], 1.1));
frame.lights.add(Light2D::spot(lamp, 560.0, [0.75, 0.85, 1.0], 1.3, angle, 0.45));
frame.lights.occluder_rect(wall);            // shadows; also `occluder`, `occluder_poly`

frame.lights.sight = Some(Sight2D { softness: 8.0, ..Sight2D::new(eye, 1300.0, 0.2) });   // hide what walls hide

frame.end_lit();                             // what follows glows in the dark
frame.quad(eyes.x, eyes.y, 6.0, 6.0, disc_uv, red);

frame.post.enabled = true;                   // persists between frames
frame.post.bloom = 0.6;
frame.post.vignette = 0.55;
frame.post.tint = [0.92, 0.97, 1.08];

frame.end_world();                           // the HUD below is unlit and unprocessed
```

A material splits the layer into another draw call; up to 256 materials a frame. Every blend's pipeline is built when the renderer starts and every shader's when it is created, so nothing compiles mid-game; `Renderer::warm_up` also builds the lights, post, terrain, 3D and PBR pipelines, which are otherwise made on first use. Lights render into a light map (`lights.scale`, default half resolution) that multiplies the world, so intensities above 1 brighten past the sprites' colours (up to 2x). Shadows are hard, cast from occluder segments within each light's radius. A texture with a normal map is lit by which way its surface leans; one without is flat, and a flat map changes nothing. It costs one more pass over the lit sprites, only in frames that draw such a texture, and looks sharper with `lights.scale` nearer 1. Line of sight uses the same occluders as the shadows. Bloom runs at half resolution. Lights and post apply to the batches before `Frame::end_world` (all of them if it isn't called). A frame without them draws exactly as before. [`crates/palmkiln/examples/lights.rs`](crates/palmkiln/examples/lights.rs) puts them together.

## Physics

```rust
use palmkiln::physics::{Body, Shape, World};

let mut world = World::new(50.0);                            // 50 world units a metre
world.add(&Body::fixed(Shape::Box(2000.0, 40.0), V2::new(0.0, 500.0)));
let crate_ = world.add(&Body { restitution: 0.2, user: 7, ..Body::dynamic(Shape::Box(40.0, 40.0), V2::new(0.0, 0.0)) });

for _ in step.ticks(ctx.dt) { world.step(1.0 / 60.0); }      // a fixed step: repeatable
let (pos, angle) = world.position(crate_).unwrap();
for c in world.contacts() { if c.started && c.sensor { /* entered a trigger */ } }
if let Some(hit) = world.ray(eye, dir, 600.0) { /* hit.body, hit.point, hit.normal */ }
world.debug_draw(frame, white_uv, 2.0);                      // collider outlines
```

Gravity points down the screen. Positions, sizes, velocities and impulses are in world units; masses stay in kilograms (`density` is kg per square metre), so spring stiffness (N/m) and damping (N·s/m) mean the same at any scale. Kinematic bodies follow `set_position`, push dynamic ones and trigger sensors, fixed ones included. `Stopped` contacts of removed bodies arrive with the next step; `hinge`, `rope` and `spring` join bodies. `World::raw` is the whole Rapier world (in metres) for anything else. [`crates/palmkiln/examples/physics.rs`](crates/palmkiln/examples/physics.rs) drops crates and balls down ramps.

## Video

```rust
use palmkiln::video::Video;

let mut intro = Video::open(&palmkiln::assets::asset_path("intro.mp4"))?;
let id = audio.add_clip(intro.audio()?, 1, 1.0).unwrap();          // the sound track, via the mixer
audio.play_music(MusicSource::Clip { id, looped: false }, 0.0, 1.0);

// every frame
if !intro.update(ctx.gfx, ctx.dt) { self.screen = Screen::Title; }   // false once it ended
if let Some(tex) = intro.texture() {
    frame.layer(tex, Cam::Ui);
    frame.rect(0.0, 0.0, ctx.screen.x, ctx.screen.y, Uv::FULL, Rgba::WHITE);
}
```

Frames come from `AVAssetReader` in order and are timed by `update`'s `dt`, so a capture on the fixed clock shows the same frame every run and a paused game pauses the video. Each new frame is copied into one texture (a 1080p frame is 8 MB a copy; use 720p for long cutscenes on older phones). The sound track decodes once into 48 kHz stereo. [`crates/palmkiln/examples/video.rs`](crates/palmkiln/examples/video.rs) plays `PK_VIDEO=file.mp4` fitted to the safe area, looping.

## Purchases, notifications and other services

```rust
use palmkiln::{haptics, http, notify, platform, store};

store::start(&["com.me.game.full"], &["com.me.game.coins100"]);   // in init: unlocks, consumables
store::buy("com.me.game.full");                                    // from a shop button
for e in store::poll() { /* Purchased(id), Restored(id), Cancelled, Failed, Deferred, ... */ }
store::finish("com.me.game.coins100");                            // a consumable, once its coins are saved
for p in store::unfinished_purchases() { /* p.transaction: keep the ids paid out in the save, never pay twice */ }
if store::owned("com.me.game.full") { /* unlocked, on this device or after restore() */ }

notify::request_permission();
notify::schedule("colony", "Deadwall", "The walls are holding. Barely.", 6.0 * 3600.0);

haptics::play(&haptics::Pattern::explosion());
let req = http::get("https://example.com/motd.json");             // later: http::poll(req)
platform::share("I held the wall for 12 nights.", Some(&screenshot_png));
if platform::accessibility().reduce_motion { shake = 0.0; }
```

- **Store:** StoreKit 2 is Swift-only, so the engine uses StoreKit's original API (`SKPaymentQueue`), which still works on every iOS version. Unlocks are remembered in `store.txt` in the save folder, and their transaction is finished once that file is written. Consumables are only reported: the game saves what was bought, then calls `store::finish(id)`; until then StoreKit keeps the purchase and delivers it again at the next launch (`store::unfinished()` lists them). If the app ends after saving and before `finish`, the purchase comes again: a game that must not pay twice saves the ids from `store::unfinished_purchases()` with the coins and finishes each with `finish_transaction`. A transaction StoreKit repeats within a run is reported once. A stand-in store answers on the Mac and on iOS with `PK_STORE=fake` (`fail` and `cancel` test those paths), keeping its unlocks in `store-fake.txt`, so purchase flows can be scripted and captured. Real purchases need the products in App Store Connect and a device or a StoreKit configuration.
- **Notifications** show when the game isn't in front; `notify::pending()` lists what this run scheduled on every platform. Linked: UserNotifications.
- **Haptics:** `Pattern::new().tap(t, intensity, sharpness).buzz(t, secs, intensity, sharpness)`, or `heartbeat`, `explosion`, `rumble`. iPhone only; off with `set_haptics(false)`.
- **iCloud uploads that fail** (iCloud full, signed out) leave the copy already there and its keys untouched; `cloud::take_failed()` lists the files to `put` again.
- **HTTP:** `http` and `https` URLs only (others fail at once). iOS needs `https` unless the Info.plist allows otherwise. Bodies are kept in memory until polled; `http::forget(req)` drops a result nobody will poll. The 30 s timeout is for silence, not for the whole request.
- **Share and clipboard:** the share sheet takes text and a PNG; on the Mac, `share` copies the text and writes the image to the temporary folder.
- **Accessibility:** `platform::accessibility()` returns `reduce_motion`, `reduce_transparency`, `increase_contrast`, `bold_text`, `voiceover` and `text_scale`; `PK_REDUCE_MOTION=1` and `PK_TEXT_SCALE=1.5` set them for captures.

- **Low memory:** iOS's memory warnings reach `Game::memory_warning` before the next frame, after the engine has freed its idle 2D targets; free what you can rebuild. `platform::simulate_memory_warning()` or the script command `memory` sends one on the Mac.
- **Crash and hang reports:** `platform::start_diagnostics()` subscribes to MetricKit (iOS 14+); iOS delivers crash, hang, CPU, disk-write and daily performance reports at a later launch, and each is saved as JSON in `platform::diagnostics_dir()` for the game to upload or show (`diagnostics()`, `clear_diagnostics()`). The Xcode project needs MetricKit (the `hello` template links it); without it this does nothing.

[`crates/palmkiln/examples/services.rs`](crates/palmkiln/examples/services.rs) has a button for each (`PK_STORE=fake EXAMPLE=services FEATURES= scripts/ios_sim.sh "iPhone 17"`).

### Saves

```rust
let slot = save::Slot::new("colony");
slot.write(3, &world.to_bytes())?;                    // 3: this game's save version
if let Some(s) = slot.load()? {                       // the newest good save, or the one before
    world = World::read(s.version, &s.data)?;
}
```

`load` gives `None` only when nothing was ever saved; files that are all damaged are an error, so a game doesn't start afresh over them. `unpack` returns `Damage::NotASave` for bytes from before a game used this, which it can then read the old way.

### One save on every device

```rust
let mut sync = SaveSync::open("colony");              // the files of save::Slot::new("colony")
sync.write(3, &world.to_bytes())?;                    // autosave
sync.push();                                          // in suspend, after a level, every few minutes
match sync.pull(|s| s.version <= 3) {                 // at the title, on resume, on cloud::take_changed()
    Pull::Replaced { .. } => self.reload(),           // the other device's game is in sync.load() now
    Pull::Conflict(c) => self.ask(c),                 // both played on: then sync.resolve(Keep::Mine or Theirs)
    _ => {}
}
```

Each save carries a count of saves per device, so whether one game came after another doesn't depend on clocks or on who was online. Nothing is uploaded or replaced while a conflict waits for the player, the game not chosen is kept as `sync.old()`, and an upload that fails leaves the one before in iCloud and is tried again by the next `push`. A damaged file in iCloud is replaced by the next `push` from a device that finds it; if another device still has that game whole, it is sent again or becomes a conflict. A game saved before it was shared is treated as a conflict, never replaced silently. Call `cloud::start` first; it needs the iCloud entitlements (see "iOS project"). Try it on the Mac with two `PK_DATA_DIR`s and one `PK_CLOUD_DIR`.

### Building assets

```sh
cargo run --release -p palmkiln-pack -- ~/mygame/art ~/mygame/assets     # only what changed
cargo run --release -p palmkiln-pack -- --check ~/mygame/art             # read every file as a game would
```

[`tools/pack`](tools/pack/src/main.rs) packs each folder named `something.atlas` into one texture for `Atlas::open(ctx.gfx, "something")?`, turns other PNGs into ASTC KTX2 files (a quarter of the memory on the GPU, though often no smaller on disk), long WAVs into Ogg Vorbis, and checks models, fonts, sounds and JSON by loading them. Bad files are named and the exit status is 1, so it can run in CI. A `pack.json` in a folder changes how its files are treated (`{"textures": "png"}` for pixel art; `mips`, `extrude`, `quality`, `ogg_from_secs` and more in [`rules.rs`](tools/pack/src/rules.rs)). PNGs whose sides aren't multiples of 4 stay PNGs: put them in an atlas. It is a tool for the Mac; nothing of it goes into a game.

### Compressed sprite textures and hot reload

```rust
// Feature `ktx2`: ASTC stays compressed on every iPhone and iPad (and Apple silicon Macs).
let data = palmkiln::ktx2::decode(&palmkiln::assets::read_asset("atlas.ktx2")?)?;
let atlas = ctx.gfx.create_texture_data(&data, Filter::Linear)?;   // its mips too

// On the Mac: reload a sprite shader when its file changes.
let mut watch = palmkiln::assets::Watcher::new();
watch.add(palmkiln::assets::asset_path("water.wgsl"));
for path in watch.changed() {                                       // every frame; cheap
    if let Err(e) = ctx.gfx.replace_sprite_shader(water, &std::fs::read_to_string(path)?) { log::warn(e); }
}
```

Sprites blend premultiplied alpha, so compress premultiplied images (for example `toktx --encode astc --astc_blk_d 4x4` on a premultiplied PNG). A shader edit with an error keeps the last good one drawing.

## Controllers, actions and tilt

```rust
use palmkiln::{actions::*, pads, Button, KeyCode, Rect};

let mut act = Actions::new();
act.bind("jump", Bind::Key(KeyCode::Space)).bind("jump", Bind::Pad(Button::A)).bind("jump", Bind::Region(jump_rect));
act.axis("move_x", Axis::Keys(KeyCode::A, KeyCode::D)).axis("move_x", Axis::Stick(Stick::LeftX));

act.update(&ActionInput::of(ctx));            // every frame
if act.pressed("jump") { player.jump(); }
let v = act.vector("move_x", "move_y");      // length at most 1, dead zone applied

let pad = pads().first();                     // or read controllers directly
if pad.pressed(Button::Menu) { pause(); }

palmkiln::motion::set_enabled(true);          // tilt controls (device only)
if let Some(m) = palmkiln::motion::motion() { ball.vel += m.tilt * 400.0 * ctx.dt; }
```

Controllers are polled before every frame on iOS and the Mac (the simulator sees the Mac's controllers). The UI moves focus with the D-pad or left stick, activates with A and goes back with B. `act.to_text()` and `load_text` save and restore key and button bindings. Headless and isolated captures ignore real controllers; scripts use `button`, `stick` and `tilt` instead. The `hello` template links GameController and CoreMotion; Core Motion needs no permission prompt.

## Driving a game

Name what the player can tap, where you draw it, and say what state an agent should see:

```rust
// In Game::frame, beside the button's sprites (drawable pixels).
frame.target("menu.play", x, y, w, h).label = Some("Play".into());

// Game::inspect: the game's own state, as a JSON object.
fn inspect(&self) -> Option<String> {
    Some(format!("{{\"screen\":\"{}\",\"score\":{}}}", self.screen, self.score))
}
```

Then an agent can play it without a person, headless, and get the same frames every run:

```sh
printf '30 tap menu.play\n+40 drag 900,500 300,500 20\n+30 pinch 850,400 1.5 15\n+20 key Space\n+10 type "Mark"\n' > /tmp/play.txt
PK_HEADLESS=1 PK_MUTE=1 PK_INPUT=/tmp/play.txt PK_CAPTURE=/tmp/s.png PK_CAPTURE_FRAME=30,80,160 \
  PK_DUMP=/tmp/s.json cargo run --release -p hello      # s-30.png, s-30.json, s-80.png, ...
```

Each command starts on a frame (`30`) or a number of frames after the last (`+40`). Points are drawable pixels (`400,220`), points (`200,110pt`) or a target's name. The commands are `tap`, `double`, `long P [secs]`, `drag A B [frames]`, `pinch P scale [frames]`, `key Name [frames]`, `type "text"`, `button A [frames]` and `stick left x,y [frames]` (a virtual controller), `tilt x,y` or `tilt off`, `memory` (a low-memory warning), `check [name]` (a frame for a replay test to compare), `capture path`, `dump path`, `log text` and `quit` (see [`script.rs`](crates/palmkiln/src/script.rs)). A dump has the frame number, screen size, safe area, sprite, batch and draw counts, texture memory, GPU time, every target (name, rect, centre, label), every piece of text drawn and where, and the game's `inspect` JSON.

To turn something a person did into a script, run with `PK_RECORD=/tmp/bug.txt` and play. Each frame's input is in the file before the game sees it, so a crash leaves the script that causes it: `PK_INPUT=/tmp/bug.txt` replays it exactly, provided the game steps by `ctx.dt` and takes its random seeds from itself, `Rng::from_time` or `platform::now_unix`. So that it can, a recording and its replay keep the outside world out: those two follow the recording's start time, `Loader` finishes each job as it is asked for (loading screens may stall), `http` requests fail at once, controllers are ignored and accessibility settings are the defaults.

### Replay tests

```rust
// tests/replays.rs, with palmkiln's `png` feature under [dev-dependencies]
palmkiln::replay_tests!("tests/replays", my_game::MyGame::new());
```

1. `PK_RECORD=tests/replays/shop.txt cargo run --release`, play, and press F12 on each frame worth checking. The saves it started from are copied to `shop.data/`. A script written by hand works too, with `check` or `check shop_open` lines.
2. `cargo test` plays it, writes `shop.expected/` (the state as JSON and a screenshot for each check, and for the end) and fails so that you look at them. Commit them.
3. From then on `cargo test` compares. A failure says what differs (`450: game.gold: 90, expected 100`), or the frame it crashed in and the panic, and leaves the pictures with a difference image in `target/replays/shop/`.
4. When a change is meant, `PK_UPDATE_GOLDEN=1 cargo test --test replays` accepts it. `PK_REPLAY=shop` runs only the scripts with that in their name.

The state is what `Game::inspect` returns, the named targets and the text on screen, so the more `inspect` says, the more a replay notices. Each script plays in its own process with a temporary save folder and home folder, several at once, faster than real time. When a script fails, it is played again; if those two runs differ, the message says from which frame, as the game then depends on something outside the script. A game with its own `Config` passes it, along with tolerances and values to ignore, as `palmkiln::replay::Replays`. Screenshots allow for small differences between GPUs (a channel off by 4, 0.1% of pixels beyond that); `screenshots: false` compares only the state. [`examples/hello/tests`](examples/hello/tests/replays.rs) has one.

Live control takes the same commands one line at a time and answers each with a `[control]` line:

```sh
PK_HEADLESS=1 PK_MUTE=1 PK_CONTROL=stdin target/release/hello
step 30                  # [control] ok frame=30
tap box                  # [control] ok queued for frame 31
step 2                   # [control] ok frame=32
dump                     # [control] {"frame":32,...,"game":{"balls":13,...}}
capture /tmp/now.png     # [control] ok wrote /tmp/now.png frame=32
quit
```

The game starts paused; it runs only on `step` (or `run` in a window), so an MCP server or agent loop can drive it frame by frame. [`scripts/palmkiln_mcp.py`](scripts/palmkiln_mcp.py) is that MCP server (Python standard library only; register it as a stdio server with `python3 scripts/palmkiln_mcp.py`): its tools `launch` a game headless, `step`, `send` any command, `capture` (returned as an image), `dump`, `targets` and `quit`. `PK_PERF=1` adds a panel (fps, frame, game and GPU ms, sprites, draws, texture memory) and a `[perf]` line every 2 s and with each capture; the panel is drawn into captures too, and its timings change from run to run, so leave it off for captures you compare. `PK_INPUT=-` reads stdin, so it can't be used with `PK_CONTROL=stdin`. On the Mac, scripted, captured and headless runs use a private clipboard (`platform::automated`).

## Engine flags

The engine reads these from the environment. The prefix is `PK` unless the game sets another with `configure` (Deadwall uses `SF`). Empty values count as unset, because the simulator launcher forwards every variable.

| Flag | Effect |
|---|---|
| `PK_CAPTURE=path.png` | Render one frame offscreen to a PNG, then exit (status 0, or 1 if writing failed) |
| `PK_CAPTURE_FRAME=n` or `n,m,...` | Capture these frames (from 1) on a fixed 1/60 s clock; with more than one, `shot.png` becomes `shot-30.png`, `shot-60.png`, ... Exits after the last |
| `PK_CAPTURE_EVERY=n` | With `PK_CAPTURE_FRAME`: also every n-th frame up to the last (a flip-book) |
| `PK_DUMP=path.json` | With each capture, the frame and the game's state as JSON (named like the PNGs) |
| `PK_RECORD=script.txt` | Write what the player does (fingers, keys, typing, wheel) as an input script that `PK_INPUT` plays back frame for frame; turns on the fixed clock. F12 marks a frame to check in a replay test. The saves it starts from are copied beside it (`script.data`). Controllers and tilt aren't recorded; see "Replay tests" for what else is held still |
| `PK_INPUT=script.txt` | Play an input script (`-` reads stdin); turns on the fixed clock |
| `PK_CONTROL=stdin` | Live control: commands on stdin, `[control]` replies on stdout; starts paused |
| `PK_PERF=1` | Performance panel and `[perf]` lines |
| `PK_LOG=json` (and `debug`, `warn`, `error`) | Log format and level for `palmkiln::log`; `PK_LOG_FILE=path` writes to a file |
| `PK_LANG=fr,en` | Use these languages instead of the system's (`platform::preferred_languages`) |
| `PK_A11Y_LOG=1` | iOS: log the VoiceOver elements (labels, values, traits, frames) whenever the named targets change |
| `PK_STORE=fake` (`fail`, `cancel`) | Use the stand-in store for purchases (always on the Mac) |
| `PK_REDUCE_MOTION=1`, `PK_TEXT_SCALE=1.5` | Override `platform::accessibility()` |
| `PK_UPDATE_GOLDEN=1` | `testing::assert_golden` and replay tests rewrite what they compare with instead of comparing |
| `PK_REPLAY=text` | Replay tests: only the scripts with this in their name |
| `PK_CAPTURE_AT=secs` | Capture after this many seconds of real time (default 20) |
| `PK_CAPTURE_ISOLATE=1` | During a capture, ignore mouse and keyboard input to the window (Mac) |
| `PK_HEADLESS=1` | With `PK_CAPTURE` or `PK_CONTROL`: no window, display or event loop (Mac). Runs `PK_CAPTURE_FRAME` frames, or `PK_CAPTURE_AT` seconds' worth, on the fixed 1/60 s clock, drawing each offscreen; the PNG matches a windowed capture. `PK_HEADLESS=last` draws only the captured frame (faster; the renderer's read-backs, such as `scene_drawn`, then lag). Size from `PK_DEVICE`, else `PK_WINDOW`, else the game's window size, at 2 pixels per point |
| `PK_MUTE=1` | Don't open an audio device |
| `PK_BENCH=secs` | Run in real time for this long after `PK_BENCH_WARMUP` seconds (default 2), print one `[bench] frames=… fps=… \| frame ms … \| game ms … \| render-cpu ms … \| gpu ms …` line and exit. On the Mac, presents without vsync |
| `PK_BENCH_OFFSCREEN=1` | With `PK_BENCH`, draw into an offscreen texture instead of the window (works with the screen locked) |
| `PK_WINDOW=WxH` or `WxHpt` | Mac window of this many physical pixels, or points (default `platform::set_window_size`, else 852x393 points) |
| `PK_GPU_TIMING=1` | Log the GPU time of the main pass every 2 s (`[gpu] frames=… pass avg=… p95=… max=…`); `Renderer::gpu_ms()` returns the latest. With `PK_CAPTURE`, also draws the captured frame 60 times offscreen and logs the time to record it and to finish it on the GPU (works with the display locked) |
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

0.1 is the engine Deadwall ships with, made general: the save-folder name, the flag prefix and the Objective-C class names are no longer the game's. [`docs/ENGINE_REVIEW.md`](docs/ENGINE_REVIEW.md) measures where Deadwall's frames go on Palmkiln, compares other engines and orders the next steps. [`docs/FEATURE_GAPS.md`](docs/FEATURE_GAPS.md) lists what Palmkiln is missing compared with Godot, leaving out the editor, and in what order to add it. [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md) runs the same 2D and 3D scenes in Palmkiln, Bevy and Godot (`scripts/compare_engines.sh`). [`docs/REVIEW.md`](docs/REVIEW.md) is the December 2026 review: the bugs found and fixed, and what still needs a device. [`improvements/`](improvements/README.md) is a running log of the technical challenges met along the way and how they were solved. Planned next:

- Publishing the crate on crates.io.

## License

Copyright © 2026 Mark Baldwin. All rights reserved for now; an open-source license is being chosen.
