# Changelog

## Unreleased

### 2D lights: relief, line of sight, glowing sprites

Nothing a game has to change, unless it builds `Lights2D` field by field: it has three new fields (`..Default::default()` covers them). Frames that use none of this draw the same pixels (`lights` compared before and after).

- `Renderer::set_normal_map(tex, map)` with texels from `post2d::encode_normal`: 2D lights catch the side of a sprite that faces them, turned and mirrored with the sprite, and shine on glossy parts. `Lights2D::relief` is the strength and `height` how high the lights hang.
- `Lights2D::sight` (`Sight2D`): what the occluders hide from an eye is darkened, with a hard or soft edge. Cleared every frame.
- `Frame::end_lit`: sprites between it and `end_world` aren't darkened by lights or sight, and still get bloom and grading.

### 3D bloom, mirrors and shader parameters; audio output latency

Nothing a game has to change: replacement scene and finish shaders keep working, and a scene that sets none of these draws the same pixels (`scene3d` compared before and after).

- `Scene::bloom` (`SceneBloom`): bloom for `gfx3d` without the `pbr` feature. The finish shader has it at binding 4.
- `Scene::mirror` (`Mirror`): the scene reflected in a horizontal plane, for a game's scene shader at binding 6.
- `Scene::params`: eight `vec4`s for a game's shaders. The scene uniform grew at the end (`mirror`, `bloom`, `params`); the fields before them, Dustline's, are where they were.
- `Audio::output_latency`: seconds from the mixer to the player's ear, as the system reports it (Bluetooth included), for games timed to their music.

### Shared saves, atlases, an asset builder, phone benchmarks

Nothing a game has to change.

- `save_sync::SaveSync`: one save slot shared between devices through iCloud, with conflicts for the player to settle. New files beside the save: `<name>.sync` and `<name> old.save`; in iCloud the key `save.<name>`, with a hash added when the name isn't short plain ASCII, so no two saves share one. Deadwall's own sync is untouched and its files are not read.
- `atlas::Atlas` (`open`, `parse`, `get`, `clip`) and `Region`.
- `tools/pack` (`palmkiln-pack`): atlases, ASTC textures, Ogg Vorbis, and a check of every asset.
- `scripts/bench_phone.py`. A benchmark (`PK_BENCH`) keeps the screen on, and its line ends with `constrained=1` in Low Power Mode or when the phone is hot.
- `platform::caches_dir`.

### Replay tests

Nothing a game has to change. `PK_RECORD` is new since 0.1 as well; a recording made with it before this still plays, without the parts below.

- Module `replay` (feature `png`, Mac) and the macro `replay_tests!`: play every input script in a folder, each in its own process, and compare the game's state and screenshots with accepted ones. Reports what differs, where it crashed, and whether the game itself isn't repeatable.
- Script command `check [name]`; F12 while recording adds one (the game doesn't see the key).
- Recordings start with the screen, safe area, languages and time they were made with, and `PK_INPUT` uses them unless `PK_DEVICE`, `PK_DEVICE_SAFE` or `PK_LANG` say otherwise. The Mac's cursor, wheel and buttons are recorded (`mouse`). The saves at the start are copied beside the script.
- While recording, and playing a recording back: `platform::now_unix` and `Rng::from_time` follow the recording's start, `Loader` runs jobs at once, `http` fails at once, controllers are ignored, accessibility settings are the defaults, `set_scene_gpu_budget` leaves the resolution alone, `Audio::output_latency` is 0, and the clipboard is private. Scripts without that first line play as they did.

### Second review: fixes, save slots, input recording, CPU timings (docs/REVIEW_2.md)

A game has to change something only if it matches exhaustively on `script::Command`, or relied on one of these:

- `store::Purchased` for a product in neither of `start`'s lists is now kept unfinished until `finish`ed, and isn't recorded as an owned unlock.
- PBR models drawn at a scale other than 1 get their normal maps at full strength (weaker or stronger before, with the scale). Mirrored ones show their outside.
- Nodes outside a GLB's default scene are no longer drawn by `PbrScene::draw_model`.
- `EnvId`s aren't used again after `destroy_environment`.
- `Clip`s and GLBs that used to panic return errors.

New:

- `save::Slot` (`write`, `load`, `exists`, `delete`), `save::pack` and `unpack`: checksummed, versioned saves with a backup.
- `PK_RECORD=file`: the player's input as a script, played back exactly by `PK_INPUT`. Script commands `down`, `downlong`, `move`, `up`, `cancel`, `wheel`, `twist`, `keydown`, `keyup`. Modifier keys in scripts set `Keyboard::mods`; `\\` in typed text is a backslash.
- `profile::scope`, `time`, `scopes`: named CPU timings in the `PK_PERF` panel and `[perf]` lines, and `profile_ms` in dumps.
- `store::unfinished_purchases`, `finish_transaction`, `Purchase`; `cloud::take_failed`; `Loader::CATCHES_PANICS`; `GestureRecognizer::reset`.

Fixed:

- **Store:** an unlock that couldn't be saved was finished on its second delivery, and lost at the next launch. A transaction StoreKit repeats is reported once.
- **iCloud:** `cloud::remove` keeps a file that a key still names. A game that puts each save under a new name and then removes the one before (Deadwall does) lost both when the upload failed.
- **iCloud:** uploading over an existing file replaces it in one coordinated step. It used to delete the copy in iCloud first, so a failed upload lost it. Needs a check on a device.
- **iOS scenes:** a scene connected again after iOS dropped it shows the running game (it panicked with "game already started"). `set_preferred_fps` before the first frame is kept.
- **Debug builds** on iOS crashed on exit after a capture, and on the Mac and iOS panicked on every HTTP response, video frame and MetricKit report (wrong message types).
- **Video:** clips recorded in portrait play upright, and `size` says so; clips whose pixels aren't square show instead of staying blank.
- **Music streams:** an empty or broken file set to loop no longer keeps a CPU core busy; the decoder wakes a quarter as often; `finished` no longer waits forever in muted runs.
- **KTX2:** sizes in the file are checked before memory is taken for them.
- **HTTP:** `forget` can't miss a result that arrives at the same moment.
- **Physics:** a `ray` or `bodies_at` between adding, pushing or removing bodies and the next step left them frozen: new ones never fell, and ones asleep on a removed floor never woke. Queries now only update their own tree. `rope` and `spring` to a removed body, and polygons of one point, no longer panic. `World::raw` counts as a change.
- **Collisions:** a circle moved to where `sweep_circle_rect` said it hits can slide along or leave (every sweep after it hit again at 0); `ray_rect` from an edge likewise; `separate_rects` separates rectangles that lie inside or across each other; `SpatialHash::remove` frees empty cells.
- **Synthesis:** `synth::add_tone` stays in tune on long sounds (440 Hz was 433 Hz after ten seconds). Sounds made with it change slightly.
- **Toolkit:** `CameraRig::view_rect`, for drawing a tile map without bare edges in a shake; flow fields past enormous costs don't send units back and forth; `Timer::ticks` over a long time returns.
- **Gestures:** a second finger landing sends `Cancel` for a first that hadn't moved yet, as documented.
- **PBR:** posed models are culled by where the pose puts them; two nodes can draw one mesh with different skins; faded cut-out materials keep their holes and shadows; HDR skies with a sun brighter than 65,504 work; height fog reaches particles and decals; a `Model` from before `configure_pbr` never draws a newer one; `opacity` 0 draws nothing.
- **3D:** `Scene::look` straight down works; `MeshData::append` with a mirror keeps faces outward; groups and LODs of a destroyed mesh draw nothing rather than the mesh that took its slot.
- **UI:** a button held for more than a third of a second still clicks; the first arrow or Enter after a touch only shows the focus; a list doesn't fling after the finger rests; an empty slider range doesn't panic; the caret follows trailing spaces in TrueType fields; `list` shows `##` in items.
- **Text:** a glyph page used in this frame isn't cleared in it, which changed text already drawn.
- **2D lights:** spotlights narrower than about 23 degrees reach full brightness.
- **Actions:** an action left without bindings stays so after `load_text`.
- **Mac host:** no hover once the cursor leaves the window; the drag threshold follows the display's scale.
- **MCP server and live control:** `send` takes several lines; blank lines and comments answer at once; a late reply isn't taken for the next command's; `inspect` JSON may be indented; `step` with a bad number is an error.
- CI runs the tests in debug as well, and the MCP server's.

### Streaming music, fallback fonts and shaping, compressed sprites, memory warnings, crash reports, hot reload, MCP server

Nothing a game has to change. `Game::memory_warning` is a new trait method with a default. `model::TextureData`, `TexelFormat`, `srgb_to_linear` and `linear_to_srgb` now live in `ktx2` and are re-exported from `model` as before; `TextureCaps` moved from `pbr_gpu` to `ktx2` (still `palmkiln::TextureCaps`).

- `audio::MusicStream` (with `StreamHandle`): music decoded from its file as it plays, about a second ahead on a worker thread, read by the callback from a lock-free ring (no allocation, tested). WAV, FLAC and Ogg Vorbis; loops cut at the Ogg granule end; linear resampling to the output rate; gain glides (`MusicStream::GAIN`).
- `text::Text::set_fallbacks`, `can_draw`: characters a font lacks come from other fonts (CJK behind Latin, symbols). Long and wrapped strings keep their layout between frames.
- Feature `shaping` (rustybuzz, unicode-bidi): right-to-left lines in visual order and OpenType shaping for Arabic, Hebrew, the Indic scripts, Thai and others. Text without them takes the old path, pixel for pixel.
- Feature `ktx2` (on with `pbr`): `ktx2` without the PBR renderer, and `Renderer::create_texture_data` for sprite textures from `TextureData` (ASTC 4x4 or BC7 kept compressed where the GPU samples them, decoded on the CPU elsewhere; mips kept). `RenderStats::texture_bytes` counts compressed textures at their size. `pbr` no longer lists ruzstd and astc-decode itself (it gets them through `ktx2`).
- `Game::memory_warning`, `platform::simulate_memory_warning`, script command `memory`, `Renderer::trim_memory` (frees idle 2D light, post and bloom targets at once). iOS: `PKAppDelegate` answers `applicationDidReceiveMemoryWarning:`.
- `platform::start_diagnostics`, `diagnostics`, `diagnostics_dir`, `clear_diagnostics`: MetricKit crash, hang and performance reports saved as JSON in the save folder (new class `PKMetricsSubscriber`; a game's Xcode project needs MetricKit, which the `hello` template now links; without it nothing happens).
- `assets::Watcher` (hot reload on the Mac by modification time) and `Renderer::replace_sprite_shader` (new source under the same id; a broken edit keeps the old one).
- `scripts/palmkiln_mcp.py`: an MCP server over live control (launch, step, send, capture as an image, dump, targets, quit).
- Captures are compressed: the built-in PNG encoder filters rows and deflates (LZ77, fixed Huffman), so a `hello` capture is 52 KB instead of 4 MB, decoded pixel for pixel the same (tested with the png crate).

### More fixes from the engine review

- Controllers keep their slot while connected, so unplugging one no longer hands its buttons' edges to another. No per-frame allocation while polling.
- A bus reverb that faded out starts silent next time instead of replaying its old tail.
- Sprite shader parameters go straight into the staging belt (no per-frame buffer).
- JSON: an unpaired high surrogate no longer swallows the escape after it; numbers follow JSON's grammar (`01`, `-.5`, `1.` and `1e999` are errors).
- i18n: Romanian `few` covers 101, 201 ...; Icelandic plurals; another region of a language never crosses scripts (`zh-TW` gets `zh-Hant` or `zh`, not `zh-Hans`).
- `SpatialHash` frees buckets a roaming world left empty and bounds huge or NaN rectangles; `Rect::clamp_point` and the `cut_*` helpers no longer panic on negative or NaN sizes; ray tests document the zero normal from inside a shape.
- `assets::Loader`: a job that panics reports `Pending::failed()` and its worker carries on.
- `log`: with `PK_LOG_FILE` (or `PK_LOG=json`) panics are written to the log too.
- `platform::write_atomic` names its temporary file `<name>.tmp` (it was `<stem>.tmp`, shared by files that differ only in extension).
- On the Mac, scripted, captured and headless runs use a private clipboard (`platform::automated`), so tapping Copy or Share in a test leaves the person's clipboard alone.
- `PK_INPUT=-` with `PK_CONTROL=stdin` is refused with a message (both read stdin).
- The 16-bit audio output path renders in pieces instead of growing its buffer in the callback.
- The `ui` example's `inspect` escapes what was typed; the `services` example finishes its coin purchase.
- Tests for `cloud` (folder backend), `core` (capture paths, targets, dumps, suspend, memory warnings), `synth`, the stream, the watcher, shaping and fallback fonts.

### Fixes from the engine review (docs/REVIEW.md)

A game that uses the new store must now call `store::finish` for consumables. Everything else needs no change; captures of `hello`, `minimal`, `scene3d`, `ui`, `toolkit`, `physics`, `services`, `model_viewer`, `video`, `bench2d` and `bench3d` are pixel-identical (the `lights` example changes: wider bloom, as documented).

- **iPad keyboards and Deadwall:** iOS hardware keys no longer reach the fixed `Ctx::keys` unless the game calls `platform::set_ios_legacy_keys(true)`, so a game that binds Space, Escape, 1-3 and so on for its Mac builds behaves as on 0.1.0 when it updates. `Ctx::keyboard` still has every key on iOS.
- **Motion:** `Motion::tilt` was reversed in both landscape orientations (`UIInterfaceOrientation` 3 and 4 were swapped).
- **Store:** a consumable's transaction stays open until the game calls the new `store::finish(id)` after saving what was bought (StoreKit delivers it again at the next launch until then); `store::unfinished()` lists them. An unlock's transaction is finished only once `store.txt` is written. `owned` reads `store.txt` on first use, before `start`. The stand-in store keeps its unlocks in `store-fake.txt`.
- **HTTP:** only `http` and `https` URLs are sent (a `file:` or `data:` URL used to abort the app on its response); `http::forget(req)` drops a result nobody polls.
- **Physics:** kinematic bodies and sensors detect fixed and kinematic bodies (Rapier leaves those pairs out by default); contacts found by `ray`/`bodies_at` between steps are reported by the next step instead of lost; removing a body reports `Stopped` for what it touched; the docs say which units are SI (density, spring stiffness and damping). `step` no longer allocates channels.
- **2D lights:** shadows reach the edge of the light however close it is to a long wall (they stopped short before); bloom spreads as documented (2% of the height at radius 1, 8x wider than before); light-map, post and bloom targets are freed after a second off (about 25 MB on a 3x iPhone) and bloom's only exist while bloom is on; no per-frame light allocation.
- **Pathfinding:** flow-field directions follow the cheapest route (they could step into mud nearer the goal); A* stays optimal with cells cheaper than 1.
- **Input scripts and live control:** `#` starts a comment only at the start of a line or after a space, so `tap sound_fx#2` and `type "C# notes"` work; quoted names (`tap "Load game"`); live control strips comments too and `targets` quotes names with spaces or commas. A script's `quit` no longer skips a `PK_CAPTURE_FRAME` capture on the same frame. Dumps write non-finite rects as `null`.
- **VoiceOver (iOS):** when only values or positions change (a slider moving, a list scrolling) the elements are updated in place and nothing is announced; a layout change is posted only when the set of targets changes. A double-tap on a slider no longer sets it to the middle.
- **UI:** Escape (or a controller's B) while typing ends editing without also reporting `back`; VoiceOver adjustments go to the slider that draws with that name, in whichever `Ui`; the on-screen keyboard is hidden when no `Ui` runs or the edited field is gone; focus scrolls into view once when it arrives, so the wheel can scroll away; lists skip measuring and drawing rows out of view; long text is clipped to its field and follows the caret; `Ui` reuses its buffers.
- **Text recording:** bitmap `Font::draw` records black text too (only the shadow pass is left out).
- **Video:** a looping video shows its last frame and keeps time with its sound track (it lost about a frame per loop); a sample without a picture is skipped instead of ending the video; a reader that fails (iOS reclaiming the decoder in the background) reopens where the clock is; only the frame shown is converted, into one reused buffer.
- **Lifecycle:** `Game::suspend` is called once per trip to the background (iOS reports resigning active and entering the background).
- **GPU timing:** a frame's GPU time is capped by the time since the frame before it finished, so overlapping passes no longer report more GPU time than the frame took (50,000 sprites offscreen: 2.2 ms GPU at 2.2 ms frames, was 5.0 ms at 3.0 ms). This feeds `set_scene_gpu_budget`.
- **Efficiency:** targets are swapped, not cloned, each frame; `PK_DUMP` is read once.

### Purchases, notifications, haptic patterns, HTTP, share sheet, clipboard, accessibility

Nothing a game has to change. A game's Xcode project needs UserNotifications and CoreHaptics for notifications and haptic patterns (the `hello` template links them; StoreKit was already linked).

- Module `store`: `start`, `products`, `buy`, `restore`, `poll`, `owned`, `forget_owned`; `Product`, `StoreEvent`. StoreKit 1 on iOS (class `PKStoreObserver`); the stand-in store on the Mac and with `PK_STORE`. Owned unlocks are kept in `store.txt` in the save folder (a new file; existing saves are untouched).
- Module `notify`: `request_permission`, `permission`, `schedule`, `cancel`, `cancel_all`, `pending`.
- Module `haptics`: `Pattern` (`tap`, `buzz`, `heartbeat`, `explosion`, `rumble`), `play`, `supported`.
- Module `http`: `get`, `post`, `send`, `poll`, `Response` (`text`, `json`). NSURLSession on iOS and the Mac.
- `platform::share`, `set_clipboard`, `clipboard`, `accessibility` (`Accessibility`); flags `PK_STORE`, `PK_REDUCE_MOTION`, `PK_TEXT_SCALE`.
- The Mac build depends on `block2` directly (already in the tree).
- Example `services`.

### Physics (feature `physics`)

- Module `physics` over Rapier 2D (rapier2d 0.36): `World` (`add`, `remove`, `step`, `contacts`, `position`, `velocity`, `set_velocity`, `apply_impulse`, `set_position`, `ray`, `bodies_at`, `hinge`, `rope`, `spring`, `debug_draw`, `raw`), `Body`, `Kind`, `Shape`, `Contact`, `RayHit`. Example `physics`.

### Video (feature `video`)

- Module `video`: `Video::open`, `update(gfx, dt)`, `texture`, `size`, `duration`, `time`, `ended`, `restart`, `looping`, `audio` and `Video::audio_of` (the sound track as a `Clip`). iOS and the Mac, through AVFoundation; no crates added. A game's Xcode project needs AVFoundation, CoreMedia and CoreVideo.
- Example `video`; test clip `testdata/clip.mp4` (1 s, 6.7 KB).

### 2D rendering: blend modes, sprite shaders, lights, post-processing, warm-up

Captures of `hello`, `scene3d` and Deadwall are pixel-identical. `Batch` has a new `material` field (games read batches; none builds one).

- `Frame::set_material`, `set_blend`, `materials`; `SpriteMaterial`, `Blend` (`Alpha`, `Add`, `Multiply`, `Screen`), `ShaderId`, `MAX_MATERIALS`.
- `Renderer::create_sprite_shader` (WGSL `shade` function; errors returned), `destroy_sprite_shader`, `warm_up`. Module `fx2d` (`SHADER_PRELUDE`, `sprite_shader_source`).
- Module `post2d`: `Frame::lights` (`Lights2D`, `Light2D::point`, `spot`, occluders with hard shadows), `Frame::post` (`Post2D`: bloom, exposure, contrast, saturation, tint, vignette), `Frame::end_world`.
- Example `lights`.

### Audio: Ogg Vorbis, bus effects, positional sound

Nothing a game has to change; with no effects set, the mixer's output is sample-for-sample as before.

- Feature `ogg`: `Clip::from_ogg`, and `Clip::decode` reads Ogg Vorbis. Adds lewton.
- New module `audio_fx`: `Effects` (low-pass, high-pass, reverb, glide), `FxBus` (`Sfx`, `Music`, `Voice`, `Master`), `spatial` and `spatial3`. `Audio::set_effects` and `OfflineMix::set_effects`. The callback still never allocates (tested).

### Controllers, action map and motion

Nothing a game has to change, except `script::Command`, which gains variants and is now `#[non_exhaustive]` (a game matching it needs a `_` arm).

- New module `pads`: `pads()`, `Pads`, `Pad` (`held`, `pressed`, `released`, sticks, triggers), `Button`. Polled before each frame through GameController on iOS and the Mac; ignored in headless and `PK_CAPTURE_ISOLATE` runs.
- New module `actions`: `Actions` (`bind`, `axis`, `update`, `held`, `pressed`, `released`, `value`, `vector`, `to_text`, `load_text`), `Bind`, `Axis`, `Stick`, `ActionInput`.
- New module `motion`: `set_enabled`, `motion()` (gravity, user acceleration, rotation rate, attitude, `tilt` in screen directions), `screen_tilt`.
- `ui::Nav::from_pads`; `UiInput::of` includes controller navigation.
- Input scripts: `button`, `stick`, `tilt`.
- The Mac build depends on `objc2` directly (it was already in the tree through cpal). The `hello` template links GameController and CoreMotion; a game's own Xcode project needs both for controllers and motion.

### UI, text input, focus, VoiceOver and translations

`hello` captures are pixel-identical. Games that build `Target` themselves need one change, below.

- New module `ui`: `Ui` with `label`, `caption`, `button`, `button_enabled`, `selectable`, `toggle`, `slider`, `text_field`, `image`, `panel`, `scroll`, `list`, `row`, `columns`, `column`, `place`, `space`, `scope`, `back`; `UiState` (focus, editing, scroll offsets, `over`); `Theme` and `ThemeArt` (`bake` paints rounded panels, a focus ring and a knob into the game's atlas); `UiInput`, `Nav`, `UiFont` (implemented for `Font`, and `TtFont` with feature `text`).
- New module `i18n`: `Strings` (JSON tables with nested keys and plural forms, `pick`, fallback), `best_language`, `plural` (CLDR rules), `format`, and the global `install`, `tr`, `tr_n` (also `palmkiln::tr`, `palmkiln::tr_n`).
- `Target` has `role` (`Role`: button, toggle, adjustable, text field, text, header) and `value`, and is `#[non_exhaustive]`: make targets with `Frame::target` (now with `labeled`, `with_role`, `with_value`) rather than a struct literal. `PK_DUMP` lists `role` and `value`.
- `platform::set_text_input`, `platform::keyboard_inset`, `platform::preferred_languages`; flags `PK_LANG` and `PK_A11Y_LOG`.
- iOS: `Ctx::keyboard` now fills on iOS too, from hardware keyboards (iPad, the simulator) and the on-screen keyboard; the older `Ctx::keys` gets the same fixed keys as on the Mac. The game view becomes first responder at launch so hardware keys arrive. New Objective-C classes `PKTextInput`, `PKAccessibilityElement` and `PKKeyboardObserver` (no `Info.plist` change). The game view is a VoiceOver container with one element per named target; double-tapping one taps its centre.
- Example `ui`.

### 2D toolkit and small iOS services

Nothing a game has to change. `hello` captures are pixel-identical.

- New modules: `math` (`V2` operations, `Rect`, `Transform2D`, `lerp`, `remap`, `damp`, `angle_diff`), `rng` (`Rng`; `value2`, `perlin2`, `perlin3`, `simplex2`, `cellular2`, `Noise` with `Basis` and `Fractal`), `tween` (`Ease`, `Tween`, `Lerp`, `Repeat`, `Timer`, `Cooldown`, `FixedStep`), `anim2d` (`Clip`, `SpriteSheet::from_aseprite`, `Animator`), `tilemap` (`TileSet`, `TileMap`), `particles` (`ParticleConfig`, `Particles`), `collide` (`Circle`, overlap, separation, rays, `sweep_circle_rect`, `SpatialHash`), `path` (`Grid` A*, `flow_field`, `simplify`), `assets` (`asset_dir`, `asset_path`, `read_asset`, `Loader`, `Pending`).
- `Frame::nine_slice`; `camera::CameraRig` (follow, dead zone, limits, shake).
- `platform::set_keep_awake`, `platform::request_review` (StoreKit; the `hello` template links StoreKit). `set_preferred_fps` goes up to 120 on ProMotion screens; the `hello` Info.plist sets `CADisableMinimumFrameDurationOnPhone`.
- Example `toolkit`.
- `V2` now has `+=`, `-=`, `*=`, `/`, unary `-` and `f32 * V2`. Clippy's `assign_op_pattern` lint then flags `v = v + w` in game code; write `v += w`.

### Driving a game: input scripts, targets, dumps, live control

Nothing a game has to change. Captures of `hello`, `scene3d` and Deadwall's `laststand`, `battle` and `roster` are pixel-identical, windowed and headless.

- `Frame::target(name, x, y, w, h)` (returns the `Target` to set `label`, `enabled`), `Frame::targets`, `find_target`; `Frame::texts` and `note_text` record text drawn (`Text::draw` and `Font::draw` record it when something reads it).
- `Game::inspect(&self) -> Option<String>` (default `None`): the game's state as JSON for dumps.
- `PK_INPUT` input scripts (`script` module: `parse`, `parse_command`, `Player`), by pixel, point or target name; deterministic on the fixed clock. `GestureRecognizer::set_clock` runs long presses and double taps on that clock. `KeyCode::from_name`.
- `PK_CAPTURE_FRAME` takes a list and works on iOS too; `PK_CAPTURE_EVERY`; `PK_DUMP`.
- `PK_CONTROL=stdin`: live control (step, run, pause, script commands, capture, dump, targets, frame, quit). `PK_HEADLESS` works with it, with no capture.
- `PK_PERF=1`: a performance panel drawn by the engine (`Renderer::set_overlay`) and `[perf]` lines. `Renderer::stats()` (`RenderStats`: textures, texture bytes, draw calls).
- `log` module (`PK_LOG=json`, levels, `PK_LOG_FILE`, panic hook); `json` module (`Json::parse`, `ObjWriter`); `testing` module (`compare`, `diff_image`, `assert_golden` with feature `png`, `PK_UPDATE_GOLDEN`).
- `hello` names its box (`tap box`) and reports its balls from `inspect`.

### Physically based models (feature `pbr`, for Hivebreakers)

Nothing a game has to change: without `pbr` the engine builds and draws as before (captures of `hello` and `scene3d`, with and without the feature, are byte-identical to `main`).

- New feature `pbr` (implies `gltf`; adds `ruzstd`, `bevy_mikktspace`, `astc-decode`) with modules `model`, `anim`, `pbr` and `ktx2`, and `Frame::pbr`, `Frame::pbr_offscreen`. See README "Physically based models".
- `model`: `ModelData::from_glb` reads a whole glTF 2.0 scene (nodes, meshes with `TEXCOORD_0/1`, `TANGENT` or generated MikkTSpace tangents, `COLOR_0`, skins, morph targets, clips, materials with per-texture `texCoord`, `KHR_materials_variants`, `KHR_materials_emissive_strength`, `KHR_materials_unlit`, `extras`); PNG and KTX2 images (Zstandard; RGBA8, ASTC 4x4, BC7, RGB9E5, RGBA16F), sRGB-correct mips; `ModelData::decode_unsupported`; models built in code; `ModelInfo` with merged joint palettes. JPEG and Basis Universal images are not read (the image becomes magenta with a warning).
- `anim`: `Pose`, `ModelInfo::sample` / `accumulate` / `end_blend` / `world_matrices` / `node_world`.
- `pbr` and the renderer: `Renderer::upload_model`, `destroy_model`, `model_bytes`, `create_environment`, `destroy_environment`, `create_render_target`, `configure_pbr`, `set_pbr_scale`, `pbr_drawn`, `texture_caps`. The device asks for `TEXTURE_COMPRESSION_ASTC` and `TEXTURE_COMPRESSION_BC` when the adapter has them (only with `pbr`).
- `PK_GPU_TIMING=1` with `PK_CAPTURE` also times the captured frame offscreen (record and completion), so it can be measured with the display locked.
- Includes the Tony McMapface LUT (`src/luts/tony_mc_mapface.ktx2`, Bevy's KTX2 conversion), MIT licensed; notice in `src/luts/LICENSE-tony-mc-mapface.txt`.
- Example `model_viewer`.

### Engine review and efficiency pass

Nothing a game has to change. Captures of Deadwall's `laststand`, `battle` and `roster` scenes and of `hello` are pixel-identical to 0.1.0.

- `platform::set_render_scale(f32)` / `render_scale()` and the `PK_RENDER_SCALE` flag: draw at 0.25 to 1 of the screen's pixel density on iOS (Core Animation scales it up). `ctx.screen`, `ppp`, touches and the safe area follow; touch slop stays the same in points. No effect on the Mac.
- `PK_GPU_TIMING=1` logs the main pass's GPU time every 2 s; `Renderer::gpu_ms()` returns the latest.
- `Core::tick_display(t)`: the iOS host now steps the game by the time between `CADisplayLink.targetTimestamp`s instead of between callbacks, for steadier motion. `Core::tick()` is unchanged.
- The renderer records its uploads before taking the drawable, and holds it only for the draw.
- Mixer: stealing a voice no longer allocates in the audio callback; voices mix over 256-frame blocks and chord frequencies are computed once per chord (40 voices plus music on the Mac: 10-20% less CPU, same output). The 16-bit output path sizes its buffer up front.
- `configure` called after the config was already read (for example after building the game value passed to `run`) now prints a `[config]` warning instead of being silently ignored. Deadwall must call it before `Shell::new()`.
- The capture flags are read once at start instead of every frame. The `[audio] disabled` message names the game's flag prefix.
- Tests validate the WGSL shaders with naga (dev-dependency only). CI also runs clippy for the iOS host.

### Text, audio and input (for Hivebreakers)

Nothing a game has to change: `Gesture`, `Key`, `Ctx::keys`, `Sound`, `Bank`, `Audio::play`/`set_volumes`/`set_music` and `OfflineMix` work as before. The mixer's output for bank sounds and the procedural score is bit-identical to before (compared over 6 s of plays, pans, pitches and a volume change), and `hello` captures are pixel-identical.

- `text` feature: `palmkiln::text::{Text, Style, FontId, Align, TextBox, LineMetrics}`. TrueType/OpenType fonts through fontdue, kerning from `GPOS` (ttf-parser) or `kern`, a shared paged glyph atlas rasterized at drawable-pixel sizes, word wrap, newlines, alignment, line height, tracking, drop shadow, outline, UI or world camera.
- `Frame::set_clip(Option<[f32; 4]>)`, `Frame::layer_clipped` and `Batch::clip`: scissor rectangles in drawable pixels for the layers that follow. `Batch` has a new public field (`clip`); code that only reads batches is unaffected.
- `Renderer::update_texture_region` uploads part of a texture (same signature as Dustline's).
- Audio clips: `audio::Clip` (`decode`, `from_wav` for PCM 8/16/24/32-bit and float 32/64, `from_flac` with the new `flac` feature, `from_f32`, `resampled`), `Audio::add_clip`/`remove_clip`/`play_clip`/`sample_rate`, and the same on `OfflineMix`. Stereo clips are balanced by `pan`.
- Music from files: `Audio::play_music(MusicSource, fade, gain)` with `MusicSource::{Synth, Clip { id, looped }, Silence}` crossfades with equal power. The procedural score is `Synth` and plays at start, as before. A cut (`fade` 0) still ramps over one 256-frame block.
- Released clips are handed back to the game thread to be freed; a test counts allocations in the callback (none).
- `Ctx::twist`: two-finger rotation per frame in radians, counter-clockwise positive (`GestureRecognizer::twist`, `take_twist`, `twist_by`). Not a `Gesture` variant, so exhaustive matches keep compiling.
- `Ctx::keyboard` (`input::Keyboard`, `KeyCode`, `Mods`, `KeyPress`): every key on the Mac host, held keys, modifiers, auto-repeat and typed text. `KeyCode` is `#[non_exhaustive]`.
- `Ctx::mouse` (`input::Mouse`): cursor, wheel in pixels, buttons, right-drag on the Mac host.
- Mac host: trackpad pinch zooms, trackpad rotation and Alt+scroll twist (Alt+scroll no longer zooms). `PK_DEVICE=WxH@S` and `PK_DEVICE_SAFE=l,t,r,b` draw at a device's resolution, pixels per point and safe area in a window scaled to fit; captures are at the device size.
- New example `text_audio` (features `text`, `flac`).

### Hosts, capture and audio for every game (from Dustline's migration)

Nothing a game has to change, except the flag rename below (unreleased). Captures of Deadwall's `laststand`, `battle` and `roster` and of `hello` and `scene3d` are pixel-identical, windowed and headless; the mixer's output for bank sounds, clips and music is bit-identical.

- `Ctx::touches`: every finger down now, by touch id, in physical pixels (`GestureRecognizer::touches`), for twin-stick and other multi-finger controls.
- `PK_HEADLESS=1` with `PK_CAPTURE`: a Mac capture with no window, display or event loop, pixel-identical to a windowed one. `PK_HEADLESS=last` draws only the captured frame.
- `Renderer::offscreen(w, h)`: a renderer with no surface (headless runs, tools, GPU tests). `Renderer::capture_image(&Frame) -> Image` and `Renderer::render_image(&Frame, w, h) -> Image` read a frame back into memory, the second at any size (contact sheets, close-ups). `capture` writes `capture_image`'s PNG as before.
- `platform::set_window_size(w, h)` (points) sets the Mac window and headless size; `PK_WINDOW` also takes points (`1180x545pt`).
- `platform::set_haptics(bool)` / `haptics()`: a player setting that turns every `haptic` off.
- Audio: a dialogue bus (`Audio::say(ClipId, gain)`, `stop_voice`, `voice_playing`, `voice_level` for lip-sync, `set_voice_volume`; music ducks to `set_duck`, default 0.45, under a line). `audio::Source` (sound written in code, run in the callback) with `add_source(src, Bus::Sfx | Bus::Music)`, `set_param`, `remove_source`; removed sources are dropped on the game thread. `audio::Looper`: a clip looped with gliding gain, pitch and pan. `OfflineMix` has `say`, `add_source`, `set_param` and `remove_source`. The callback still never allocates (tests).
- Audio fixes found by Dustline's migration:
  - The audio callback freed memory: commands came over an unbounded `mpsc` channel, whose receiving side frees a block every 31 messages (62 commands a callback: 2,000 frees in 1,000 callbacks). They now go over a bounded, preallocated channel (4,096 commands); if it fills (the audio thread has stalled) the rest wait on the game thread and go through in order. A test sends 62 commands a callback and counts zero allocations and frees. The mixer's output is bit-identical.
  - `OfflineMix` queues commands for the next `render` instead of using a channel, so offline renders don't free either (tested at 62 commands a block). Output is bit-identical.
  - `Audio::with_music(bank, MusicSource)` and `OfflineMix::with_music`: choose what the music bus plays from the first sample. `MusicSource::Silence` keeps the built-in score from sounding for the first ~5 ms in a game with its own music. `Audio::new` still starts with the score.
- Renamed before release: `platform::set_render_scale`/`render_scale` and `PK_RENDER_SCALE` are now `set_screen_scale`/`screen_scale` and `PK_SCREEN_SCALE`, so they don't clash with games' own scene-scale flags (Dustline's `DL_RENDER_SCALE`).

### Benchmarks and large 3D scenes

Nothing a game has to change. Captures of `hello` and `scene3d` are pixel-identical; Deadwall passes `scripts/check_deadwall.sh`.

- `PK_BENCH=secs` (and `PK_BENCH_WARMUP`, `PK_BENCH_OFFSCREEN=1`): real-time frame statistics, then exit. `PK_WINDOW=WxH` sets the Mac window's physical size. Examples `bench2d` and `bench3d` reproduce Bevy's `bevymark` and `many_cubes`; `benches/godot/` and `scripts/compare_engines.sh` compare Palmkiln, Bevy and Godot (`docs/BENCHMARKS.md`).
- 3D culling runs on up to 4 threads above 16,384 instances, and groups instances by mesh with a counting sort instead of sorting them. Within a mesh, instances now keep the order they were drawn in (before, the order was unspecified). 1.6 million cubes: 13.4 → 5.1 ms of culling and upload a frame on an M5 Max.
- Static instance groups: `Renderer::create_instance_group(mesh, &[Instance]) -> GroupId`, `destroy_instance_group`, `Scene::draw_group`. Kept on the GPU in clusters of 64, culled per cluster. `scene_drawn()` counts them.
- `Renderer::set_mesh_lods(mesh, &[(screen_size, Option<MeshId>)])`: simpler meshes, or none, by screen size.
- `Renderer::set_scene_gpu_budget(Option<(ms, min_scale)>)` and `scene_scale()`: dynamic resolution for the 3D scene. With feature `3d` the device now requests timestamp queries when the GPU has them, so this can be turned on at any time.

### 3D, from Dustline

- New optional features: `3d` (modules `gfx3d` and `mesh`, `Frame::scene`, `palmkiln::glam`), `png` (`Image::from_png`) and `gltf` (`mesh::load_glb`). Without them nothing changes.
- The renderer is Dustline's (`dl_engine::gfx3d`, `mesh`), with the same `Vertex3`, `Instance`, `Fx`, uniform and bindings, and these changes:
  - Instances outside the view or the shadow area are skipped (bounding spheres from `upload_mesh`, `Renderer::set_mesh_bounds` to override). Pixel-identical captures with and without culling.
  - Per-frame uploads go through the staging belt instead of `queue.write_buffer`.
  - The shadow map defaults to 2048 (16 MB) instead of 4096 (64 MB), and its pass is skipped when `shadow_strength` is 0.
  - HDR defaults to `Rg11b10Ufloat` (half of `Rgba16Float`'s memory traffic); depth stays in tile memory unless the finish shader reads it.
  - The two texture arrays are 1x1 until a game sets them (Dustline allocates about 150 MB for them at start). Nothing 3D exists until first use.
  - The finish (tone-map) draw is the first draw of the main pass, not a pass of its own.
  - Meshes up to 65,536 vertices use 16-bit indices.
  - `Scene::look_range` sets near and far; `Scene::time` replaces `weather_time`; `gfx3d::PLAIN` is the no-flash tint.
- Default shaders (`scene.wgsl`, `finish.wgsl`): vertex colour times an optional texture-array layer, sun with 4-tap PCF shadows, sky/ground ambient, a small highlight, haze, `mesh::UNLIT` glow, capsule, ground-stroke and procedural-noise smoke effects, ACES-fit tone map.
- `scripts/ios_sim.sh` runs examples of the palmkiln crate (`EXAMPLE=scene3d`, built with `FEATURES`, default `3d gltf`).

### Moving Dustline onto Palmkiln's 3D

1. Depend on `palmkiln` with `features = ["gltf"]`; `dl_engine::gfx3d` and `dl_engine::mesh` become `palmkiln::gfx3d` and `palmkiln::mesh`.
2. Keep Dustline's look with its shaders and settings:
   `gfx.configure_3d(Scene3DConfig { scene_shader: Some(include_str!("scene.wgsl")), finish_shader: Some(include_str!("finish.wgsl")), finish_reads_depth: true, shadow_size: 4096, msaa: 4, hdr: Hdr::Half })`, before uploading meshes. Then try `Hdr::Compact` and 2048 and compare captures.
3. `load_detail(sheet)` becomes `set_scene_layers(0, 512, 11)` plus `load_scene_layer(0, i, &layer)` per layer; `load_field(i, img)` becomes `set_scene_layers(1, 1024, 24)` plus `load_scene_layer(1, i, img)`.
4. `mesh::Surface` is a plain `u32` here: keep Dustline's enum in the game and write `Surface::Sand as u32`.
5. `Scene::weather_time` is `Scene::time`. `Scene::tread` and `capture_details`/`InspectionLens` stay in Dustline: push `Fx { cloud: -3.0, .. }` for treads.
6. The tyre compression in Dustline's vertex shader moves vertices inward only, so the computed bounds hold; any shader that pushes vertices outward needs `set_mesh_bounds`.

Checked: Dustline's own `scene.wgsl` and `finish.wgsl` build and draw through `Scene3DConfig` (Mac capture of the `scene3d` example).

### Scripts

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
