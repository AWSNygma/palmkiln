# Engine review, December 2026

A top-down review of `main` at d52ddc0 (about 28,400 lines): every test, lint and build, a
headless capture of each example, the `hello` and `ui` examples in the iPhone 17 simulator,
`scripts/check_deadwall.sh`, and a code review of the whole engine (the core, renderer, iOS
host, audio and cloud read directly; the phase 1-5 additions from `docs/FEATURE_GAPS.md` by
two independent reviewers). Everything built, passed and drew correctly. The bugs below were
in code that mostly runs only on a device. All of them are fixed unless marked otherwise;
`CHANGELOG.md` has the details.

## Bugs

High:

- Core Motion tilt was reversed in both landscape orientations (`UIInterfaceOrientation` 3
  and 4 swapped). Fixed; needs a check on a phone (the simulator has no motion).
- StoreKit transactions were finished before the game saved what was bought, so a crash
  could lose a consumable. Consumables now wait for `store::finish`; unlocks finish once
  `store.txt` is written. Needs real purchases on a device or a StoreKit configuration.
- `http` aborted the app on a `file:` or `data:` URL (it asked a non-HTTP response for its
  status code). Fixed.
- Physics: kinematic bodies never triggered fixed sensors; contacts found by queries between
  steps were lost; removed bodies reported nothing; the docs claimed every unit was the
  game's. Fixed (and the SI units documented).
- 2D shadows stopped short of the light's radius next to long walls. Fixed.
- Flow fields stepped into expensive cells; A* wasn't optimal with costs below 1. Fixed.
- Input scripts couldn't tap repeated widgets (`#` started a comment anywhere). Fixed.
- VoiceOver elements were rebuilt, and a layout change posted, whenever any target's value
  or position changed; a double-tap set a slider to the middle. Fixed; needs VoiceOver on a
  device to confirm.
- iPad hardware keys would have reached Deadwall's `Ctx::keys` bindings on its next engine
  update. The fixed `Ctx::keys` on iOS is now opt-in (`platform::set_ios_legacy_keys`), so
  Deadwall behaves as on 0.1.0.

Medium:

- Video: loops dropped their last frame and drifted from their sound; a bad sample ended the
  video; a failed reader could spin. Fixed.
- Bloom spread 8x less than documented. Fixed (the `lights` example glows wider).
- `Game::suspend` ran twice per backgrounding. It now runs once. `resume` still also runs
  when sound returns after an interruption, as documented.
- GPU timing reported more GPU time than the frame took when passes overlapped (5.0 ms at
  3.0 ms frames). A frame's time is now capped by the gap since the previous one finished
  (2.2 ms at 2.2 ms), which also steadies `set_scene_gpu_budget`.
- UI: Escape while typing also went back; VoiceOver adjustments reached only the first `Ui`;
  the on-screen keyboard could stay up; focus pulled scrolling back every frame; lists drew
  every row; long field text ran out of the field. Fixed.
- Dumps: non-finite rects made invalid JSON, black bitmap text was missing, and a script's
  `quit` skipped a capture on the same frame. Fixed.

Not changed, by choice:

- **iCloud uploads** remove the cloud copy and then move the new file in, so a crash between
  the two leaves no cloud copy until the next save (the local save is untouched), and other
  devices see a delete and a new file. A coordinated replace (`NSFileCoordinator`) would fix
  both, but this is the save path Deadwall ships with and it can only be tested with iCloud
  on devices, so it waits for that test.
- `cloud::fetch` of a file that doesn't exist returns `Pending` forever on both backends.
  Deadwall's sync relies on `Pending` meaning "try again"; games should check the key that
  names the file first.

Low items (controller slots, reverb tails, JSON edge cases, plural rules, language
fallback, the spatial hash, `Rect` panics, the loader, panic logging, temporary file names,
the Mac clipboard in tests, per-frame allocations) are fixed; see `CHANGELOG.md`.

## Efficiency

- Targets swapped instead of cloned each frame; `PK_DUMP` read once.
- 2D effects: freed after a second off, bloom targets only while bloom is on (about 25 MB on
  a 3x iPhone), no per-frame light or shader-parameter allocation.
- Video converts only the frame shown, into one reused buffer.
- Physics no longer creates channels every step; controller polling allocates nothing.
- TrueType layouts of long or wrapped text are cached.
- Captures are deflated: 52 KB instead of 4 MB for `hello`, which matters most for the MCP
  server, where each capture is sent as base64.
- Measured on the Mac (offscreen, 1920x1080): 50,000 sprites at 457 fps, 2.2 ms frames.

## Features added

Memory warnings (`Game::memory_warning`), streamed music (`audio::MusicStream`), fallback
fonts and the `shaping` feature (bidi, Arabic, Hebrew, Indic scripts), compressed sprite
textures (`ktx2` feature, `Renderer::create_texture_data`), MetricKit crash and hang
reports (`platform::start_diagnostics`), hot reload on the Mac (`assets::Watcher`,
`Renderer::replace_sprite_shader`) and an MCP server (`scripts/palmkiln_mcp.py`).

## Still open

- A license: until one is chosen nobody else can use the engine. Mark's decision.
- Device checks: tilt in both landscape orientations, purchases, VoiceOver, MetricKit
  delivery, a real memory warning, the iCloud replace above.
- Phone benchmarks (`bench2d`, `bench3d`) and occlusion culling, as before.
- Shipping a game on the Mac host (today it is a development host).
