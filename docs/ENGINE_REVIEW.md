# Engine review, December 2026

A deep dive of Palmkiln 0.1, measured on Deadwall (the engine's biggest user), with a
look at how other engines handle the same problems, and a prioritised list of what to do
next. Numbers are from a Mac (Apple M5 Max) unless they say otherwise; phone numbers
still need Instruments on a device.

## How it was measured

- **Deadwall on Palmkiln.** A scratch copy of Deadwall with `sf_engine` replaced by a
  shim over Palmkiln (the migration in `CHANGELOG.md`). Its QA scenes (`laststand`,
  `battle`, `roster`) gave fixed-frame captures to compare pixels before and after, and
  real-time runs for timing.
- **GPU time:** the new `PK_GPU_TIMING=1` flag (timestamp queries around the main pass,
  logged every 2 s as `[gpu] frames=… pass avg=… p95=… max=…`).
- **Audio:** the mixer tests, with 40 voices and music at full intensity.

## Where a Deadwall frame goes

| Measurement (Mac, `laststand`, 1704x786 window, ~11,700 sprites) | GPU, main pass |
|---|---|
| Whole frame | 1.5 ms |
| Sprites only (terrain skipped) | 0.55 ms |
| Terrain only (sprites skipped) | 0.95 ms |

The terrain shader is about two thirds of the GPU frame. It takes 11 to 20 texture
samples per pixel, over every pixel. Sprite drawing is cheap per sprite; its cost is
blended overdraw.

Caveat found while measuring: at this light load the GPU runs at a low clock, so the
times above are inflated (the terrain pass took about 0.3 ms when the GPU was kept
busy). Compare GPU times only at similar load, and confirm on a phone.

### Tried and dropped: skipping absent terrain materials

Sampling a material only where its splat weight is above zero (most pixels show one or
two of the seven) left the image visually identical (at most 1/255 on under 0.1% of
pixels) but saved no measurable GPU time on the Mac: the shader is limited by its
arithmetic and the Mac's texture units have room to spare. It was reverted. It may
still pay on a phone, where texture bandwidth is tighter; re-test there with Metal
System Trace before taking it back.

## Changed in this pass

| Change | Why | Evidence |
|---|---|---|
| Mixer: no heap allocation on `Play` | Stealing a voice built a `Vec` inside the audio callback, against AGENTS.md's rule; allocation there can glitch audio | Code review; tests pass |
| Mixer: each voice mixed over a 256-frame block | Sample data, gains and position stay in registers instead of being reloaded per output sample | 40 voices + music: 37 ms → 29-33 ms per 10 s of audio (0.37% → 0.3% of a core); output bit-identical in the benchmark |
| Music: chord frequencies computed once per chord | Four `powf` per sample (plus one for the bass) recomputed constants | Music alone 12.5 → 10.4 ms per 10 s; identical output |
| 16-bit output path: scratch buffer sized up front | `resize` could allocate in the callback | Code review |
| Renderer records uploads before taking the drawable | Apple: hold a drawable as briefly as possible ([Metal Best Practices](https://developer.apple.com/library/archive/documentation/3DDrawing/Conceptual/MTLBestPracticesGuide/Drawables.html)) | Frames identical (Deadwall scenes and hello) |
| iOS frame `dt` from `CADisplayLink.targetTimestamp` | `Instant::now()` at callback time jitters with main-thread scheduling; display times are steady, so motion is smoother | Simulator runs (iPhone 17, iPad Pro 13) |
| `platform::set_screen_scale` and `PK_SCREEN_SCALE` (iOS; named `set_render_scale` at first) | Fill rate is the main GPU cost on phones; drawing at 2x on a 3x iPhone fills 56% fewer pixels and Core Animation scales up for free | Simulator screenshots at 1.0 and 0.34 |
| `PK_GPU_TIMING=1`, `Renderer::gpu_ms()` | Agents and games can read GPU time without Instruments | Mac runs above |
| Capture flags read once | `Core` read and formatted two environment variables every frame | Code review |
| `configure` warns when it comes too late | Building the game value before `run` reads the config; a late `configure` was silently ignored, which would have put Deadwall's saves in the wrong folder | Found while moving Deadwall onto Palmkiln for the benchmark |
| WGSL shaders validated in tests (naga) | Shader typos surface in `cargo test`, not at launch on a phone | `gfx::tests::shaders_validate` |

## 3D: Dustline's renderer, ported

Palmkiln's `gfx3d` and `mesh` (feature `3d`) are Dustline's 3D code with the same data and
shader layouts, so Dustline's shaders drop in (checked on the Mac). Changes made in the port:

| Change | Effect |
|---|---|
| Frustum culling against the view and the shadow area | `scene3d` example, 405 instances: 253 drawn to the view, 385 to the shadow map. Captures identical with culling off |
| Uploads through the staging belt | No new Metal buffer per frame (the same fix cut Deadwall's main thread by 20%) |
| Shadow map 2048 by default, pass skipped with shadows off | 16 MB instead of 64 MB |
| `Rg11b10Ufloat` HDR, depth kept in tile memory | Half the colour traffic; no depth store |
| Texture arrays and the whole renderer made on first use | Dustline reserves about 150 MB for its arrays at start; a game without them reserves none, a 2D game nothing at all |
| Tone map drawn inside the main pass | One full-screen store and load fewer per frame |
| 16-bit indices for meshes up to 65,536 vertices | Half the index memory |

Mac GPU time for the `scene3d` example with 4,000 crates (1704x786, `PK_GPU_TIMING`): about
0.6-0.67 ms with Dustline's settings (4096 shadows, 16-bit HDR, depth stored) and 0.45-0.53 ms
with the defaults. Culling made no measurable GPU difference there (the Mac GPU isn't
limited by geometry in this scene); it matters for vertex work on phones and for larger
worlds. Phone numbers are still to be measured.

Still worth doing: a 3x4 matrix instance (52 instead of 80 bytes) and a cheaper default
`fs` path once a phone profile shows where 3D time goes. The instance size is shared with
Dustline's shaders, so that change needs its agent.

## Other engines: what they do that Palmkiln could use

| Engine | Idea | Fit for Palmkiln |
|---|---|---|
| [Godot 4](https://docs.godotengine.org/en/latest/engine_details/architecture/internal_rendering_architecture.html) | A separate "Mobile" renderer: single-pass forward lighting shaped for tile-based GPUs and their bandwidth limits | Matches the plan for 3D: forward, one pass, few targets |
| [Filament](https://github.com/google/filament) | Built to be small and efficient on phones; dynamic resolution; careful render-target load/store | Render scale (done for iOS); load/store discipline for 3D |
| Unity, Filament users | Lower the drawable size and let the OS scale it ([Filament discussion](https://github.com/google/filament/discussions/7803)) | Done: `set_screen_scale` |
| [Bevy](https://github.com/bevyengine/bevy) | Frame pacing work ([discussion](https://github.com/bevyengine/bevy/discussions/21807)); open iOS issues on idle CPU use and GPU work that runs on iOS but not Android ([#16734](https://github.com/bevyengine/bevy/issues/16734), [#25198](https://github.com/bevyengine/bevy/issues/25198)) | Palmkiln already owns its iOS loop (CADisplayLink, 60 Hz cap); keep it lean |
| [Defold](https://defold.com/manuals/optimization-size/) | Small binaries; texture compression in the build pipeline | ASTC for shipped art (Deadwall's 1.3 photographs) would cut GPU memory and bandwidth 4-8x |
| [macroquad](https://github.com/not-fl3/macroquad) | Immediate-mode API, automatic batching of draws from one atlas | Palmkiln's `Frame` layers already do this |
| Flutter ([PR #186457](https://github.com/flutter/flutter/pull/186457)) | `targetTimestamp` is 0 before the first frame and while paused | Handled: `tick_display` falls back to the measured time then |

Content was rephrased for compliance with licensing restrictions.

## Next steps, in order

1. **Profile Deadwall on the phone** (Baldwin Phone) with Metal System Trace and
   `SF_GPU_TIMING=1` once it runs on Palmkiln: confirms where phone GPU time goes and
   whether terrain sample skipping is worth it there.
2. **Move Dustline onto Palmkiln's 3D** (its agent, with Mark's OK; steps in
   `CHANGELOG.md`), then port TrueType text (`fontdue`) from the forks.
3. **Thermal policy helper:** a small function that lowers the frame rate or render
   scale when `power_constrained()` turns on, so every game gets it.
4. **ASTC textures** for shipped art (a build-time encoder, a runtime upload path).
5. **Render scale on the Mac host** so `PK_CAPTURE` can show it (iOS only today).
6. **Terrain cost:** the shader is Deadwall's; a cheaper general terrain (fewer samples,
   no Deadwall-specific stages) could live beside it for other games.
