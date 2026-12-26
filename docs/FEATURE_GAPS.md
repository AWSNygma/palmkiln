# What Palmkiln is missing, compared with Godot

A review of Palmkiln `main` (6428e70, about 17,600 lines) against what Godot 4.6 and the
other engines in [`ENGINE_REVIEW.md`](ENGINE_REVIEW.md) give a mobile game, leaving out
the editor. It's ordered by what would help the four games and an agent working on them
most, with a size for each item.

Evidence for "games need it" comes from searching the four game repos for things each
built for itself. Deadwall, Dustline, Midnight Snack and Hivebreakers each have their own
random numbers, their own buttons and hit-testing, and their own fixed-step loop; Dustline
and Midnight Snack each have their own code to find the app's asset folder; Deadwall has
its own input-script runner for QA.

## Progress

Being implemented in phases, each on `main` once tested (see CHANGELOG):

- [x] Phase 1, the agent loop: input scripts, named targets, state dump, several frames per run, live control, logs, image compare, performance overlay.
- [x] Phase 2, building blocks: fixed step, tweens and easing, timers, RNG and noise, `Rect`/`V2`/`Transform2D`, sprite animation with Aseprite import, nine-slice, camera rig, tile maps, 2D particles, collision queries and a spatial hash, A* and flow fields, asset folder and background loading, keep-awake, the rating prompt, 120 Hz.
- [x] Phase 3, UI: immediate-mode widgets with layout in the safe area, iOS text input (hardware and on-screen keyboards), focus navigation, VoiceOver elements for named targets, string tables with plural rules.
- [x] Phase 4, input, audio, rendering: controllers, action map, motion; Ogg Vorbis, bus effects, positional sound; sprite blend modes and shaders, 2D lights and shadows, 2D post-processing, pipeline warm-up, video.
- [x] Phase 5, physics (Rapier, feature `physics`), purchases (StoreKit), local notifications, Core Haptics patterns, HTTP, share sheet and clipboard, accessibility settings.
- [x] After the review (`REVIEW.md`): streamed music, fallback fonts and complex-script shaping, compressed sprite textures, memory warnings, MetricKit reports, hot reload, an MCP server.

## Where Palmkiln already matches or beats Godot

- **Running and looking without a person:** `PK_CAPTURE` on a fixed clock, `PK_HEADLESS`,
  `PK_DEVICE` emulation, `PK_BENCH`, `PK_GPU_TIMING`. Godot needs an editor plugin or an
  MCP server for the same loop.
- **Rendering:** a batched sprite renderer, a 3D scene renderer (shadows, culling, LODs,
  instance groups, dynamic resolution), and a physically based renderer for glTF models
  (skinning, morphs, IBL, bloom, render targets).
- **Text and audio:** TrueType text with kerning and wrapping; a mixer with clips,
  crossfading music, dialogue with ducking, and sound written in code.
- **iOS:** a native UIKit host, safe areas, haptics, Game Center, iCloud saves, screen
  scale, Low Power Mode and thermal state.

## The agent loop: what Godot gets from MCP servers

Several MCP servers now let an agent run a Godot game, take screenshots, read the live
scene tree, inject input, read errors and watch performance monitors
([slangwald/godot-mcp](https://github.com/slangwald/godot-mcp),
[CyberIce2077/godot-mcp](https://github.com/CyberIce2077/godot-mcp),
[beckett-godot-mcp](https://github.com/beckettlab/beckett-godot-mcp)). Palmkiln can run
and screenshot. It can't yet do the rest, and this is where it should lead, since it has
no editor to fall back on.

| Missing | What it would be | Size |
|---|---|---|
| **Input scripts** | `PK_INPUT=script.txt`: taps, drags, pinches, keys and waits on the fixed clock (`30 tap 400,220`, `60 drag 100,300 500,300 20`, `90 key Space`), replayed through the gesture recognizer and `Ctx::touches`. Deterministic, so a capture after a script is repeatable. Replaces Deadwall's own runner | Small |
| **Named targets** | `frame.target("build.wall", rect)`: the game names what it draws as tappable. Input scripts tap by name (`tap build.wall`), so scripts survive layout changes. The same list feeds VoiceOver (below) | Small |
| **State dump** | `PK_DUMP=state.json` with a capture: the frame's named targets, the text drawn and where, sprite and instance counts, GPU time, plus whatever the game returns from a new `Game::inspect() -> String` (its own state as JSON). The Palmkiln answer to Godot's scene-tree inspector | Small |
| **Several frames per run** | `PK_CAPTURE_FRAME=30,60,120` writes one PNG each (and a dump each); `PK_CAPTURE_EVERY=10` for a flip-book. One launch instead of three | Small |
| **Live control** | `PK_CONTROL=stdin` (or a Unix socket): commands `step 10`, `tap build.wall`, `capture /tmp/a.png`, `dump`, `quit`, so an agent or an MCP server drives a running game headless, frame by frame | Medium |
| **Logs** | `platform::log(level, msg)` with `PK_LOG=json` writing one JSON line per message (frame number, level, text), and panics reported the same way. Today games print freely | Small |
| **Image compare** | `palmkiln::testing::compare(a, b) -> Diff` (pixels differing, max difference, bounding box, a diff image) for golden-image tests in `cargo test`. Agents now write Python each time | Small |
| **Performance overlay** | `PK_PERF=1`: fps, frame, game and GPU ms, sprites, draws, texture memory, drawn on top (Deadwall has its own `SF_PERF`) | Small |

## Building blocks games keep writing (Godot nodes without a scene tree)

AGENTS.md rules out an ECS and a scripting layer, and these don't need either: they're
small types a game calls.

| Missing | Godot equivalent | Size |
|---|---|---|
| **Fixed-step loop** with an interpolation factor (`FixedStep::new(30.0)` then `for _ in step.ticks(dt)`, `step.alpha()`). README recommends this; every game writes it | `_physics_process` | Small |
| **Tweens and easing** (`ease::out_cubic(t)`, `Tween` of a value over time with a curve) | `Tween`, `Curve` | Small |
| **Random numbers and noise** (seeded fast RNG; value, Perlin and simplex noise, fBm) | `RandomNumberGenerator`, `FastNoiseLite` | Small |
| **2D math:** `Rect` (contains, intersects, inset, split), `V2` ops (dot, length, lerp, normalize), `Transform2D` | `Rect2`, `Vector2`, `Transform2D` | Small |
| **Timers** (`Timer::every(0.5)`, cooldowns) | `Timer` | Small |
| **Sprite animation** (frames from an atlas or a sprite sheet, fps, loop, events; Aseprite JSON import) | `AnimatedSprite2D`, `SpriteFrames` | Small |
| **Nine-slice drawing** (`frame.nine_slice(rect, uv, borders, color)`) | `NinePatchRect` | Small |
| **2D particles** (emitter: rate, life, velocity, gravity, colour and size over life; one instanced layer) | `CPUParticles2D` | Medium |
| **Camera helpers:** follow with smoothing, limits, shake, screen-to-world for the UI camera | `Camera2D` | Small |
| **Tile maps** (layers of tile indices drawn from an atlas, culled to the view) | `TileMapLayer` | Medium |
| **Collision queries:** circle, rect and ray tests, and a spatial hash for "what's near here" | `Area2D`, `PhysicsDirectSpaceState2D` | Medium |
| **Pathfinding:** A* on a grid and flow fields (Deadwall has its own) | `AStarGrid2D`, navigation | Medium |
| **Physics** (rigid bodies, joints). Rapier behind a feature if a game needs it | Godot Physics, Jolt | Large; only on demand |

## UI

Godot's biggest non-editor feature is its `Control` UI. Every Palmkiln game draws its own
buttons, panels and hit-testing.

| Missing | Size |
|---|---|
| **Immediate-mode widgets:** `ui.button`, `label`, `panel` (nine-slice), `toggle`, `slider`, `scroll` (with the existing clip rects), `list`, rows and columns that lay out inside the safe area in points. Each widget is a named target automatically | Medium |
| **Text input on iOS:** the on-screen keyboard (`UIKeyInput`), typed text into `Ctx::keyboard.text`, a `text_field` widget | Medium |
| **Focus and controller navigation:** move focus with a D-pad or arrow keys, activate with A or Enter | Small, after widgets |
| **VoiceOver:** each named target becomes a `UIAccessibilityElement` with its label and frame. Godot 4.5 added screen readers through AccessKit, on iOS as well ([Godot 4.5](https://godotengine.org/releases/4.5/), [iOS commit](https://github.com/godotengine/godot/commit/c0e22ee23825fd99abd1cc1aabf0191cb9201587)) | Medium |
| **Localization:** the device's preferred languages, a string table (`tr("key")`) loaded from a file, plural rules for the common languages | Small |

## Input

| Missing | Size |
|---|---|
| **Game controllers** (`GCController`: Xbox, PlayStation, MFi; buttons, sticks, triggers; `Ctx::pads`) | Medium |
| **Action map** (name actions, bind keys, buttons and on-screen regions to them; read `actions.pressed("jump")`) | Small |
| **Motion** (`CMMotionManager` tilt and rotation rate) | Small |

## Audio

| Missing | Size |
|---|---|
| **Compressed music:** Ogg Vorbis (`lewton`) or AAC through `AudioToolbox`, so a game doesn't ship FLAC or decoded WAV. Godot uses Ogg Vorbis and MP3 | Small to medium |
| **Bus effects:** low-pass, high-pass and a small reverb per bus (muffle under a pause menu, a cave) | Medium |
| **Positional sound:** a helper from world position and listener to gain and pan, with distance falloff | Small |

## Rendering

| Missing | Size |
|---|---|
| **Sprite blend modes and custom fragment shaders per layer** (multiply, screen, a dissolve or outline shader), like Godot's `CanvasItem` shaders | Medium |
| **2D post-processing:** bloom, vignette, colour grade on the whole 2D frame (the PBR renderer has these for 3D only) | Medium |
| **2D lights and shadows** (`PointLight2D`, light occluders): useful for night scenes; Deadwall fakes them | Large |
| **Pipeline warm-up:** build every pipeline a game will use at load, so the first explosion doesn't stall. Godot 4.5 added a shader baker for this | Small |
| **120 Hz on ProMotion iPhones:** the iOS host is capped at 60. An opt-in `set_preferred_fps(120)` for games that can afford it | Small |
| **Video playback** (`AVPlayer` into a texture for intros and cutscenes) | Medium |

## iOS services a mobile game expects

| Missing | Size |
|---|---|
| **App folder and async loading:** `platform::asset_dir()` (the app bundle on iOS, a dev folder on the Mac) and a background loader that decodes off the main thread and uploads on it (Dustline and Midnight Snack each wrote the first) | Small |
| **Ask for a rating** (`AppStore.requestReview`) | Small |
| **In-app purchases** (StoreKit 2: products, purchase, restore, entitlements) | Medium to large |
| **Local notifications** ("your colony needs you") | Small |
| **Share sheet** (share a screenshot or a score), clipboard | Small |
| **Keep the screen awake** during long play (`idleTimerDisabled`) | Small |
| **Reduce Motion and other accessibility settings** as values a game can read | Small |
| **Core Haptics** patterns (beyond the six fixed haptics) | Small |
| **HTTP requests** (`URLSession`, for a game's own backend) | Small to medium |

## Deliberately left out

- **The editor, a scene tree or ECS, and a scripting language.** Games own their state;
  `Game::inspect` and named targets give agents the visibility a scene tree gives Godot.
- **Android, Windows, Linux and the web.** Palmkiln is Metal only by design.
- **Multiplayer networking.** Game Center's real-time and turn-based matches would be the
  first step if a game needs it.
- **Global illumination, volumetrics, SSR.** Too expensive for the phones these games
  target.

## Recommended order

1. **Agent loop:** input scripts, named targets, state dump, several frames per run, logs,
   image compare, performance overlay. All small, all new flags or additions, and they
   change how fast every game's agent can work.
2. **Building blocks:** fixed step, tweens, RNG and noise, `Rect` and `V2` maths, timers,
   sprite animation, nine-slice, asset folder and async loading, keep-awake, rating prompt.
3. **UI widgets** with text input, focus, VoiceOver and localization, built on named targets.
4. **Controllers and action map, compressed music, sprite shaders and 2D post.**
5. **On demand:** 2D particles, tile maps, collision and pathfinding, physics, IAP,
   notifications, 2D lights, video.

Each item would come with tests, a capture or simulator check, and README, AGENTS and
CHANGELOG entries, as the rest of the engine does. Nothing here changes an existing API.

Content from linked pages was rephrased for compliance with licensing restrictions.
