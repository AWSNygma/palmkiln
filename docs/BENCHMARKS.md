# Benchmarks: Palmkiln, Bevy and Godot

Palmkiln measured against two open-source engines on the same scenes, on one machine, with
what this pass added to close the gaps. Run it again with `scripts/compare_engines.sh`.

Mac numbers: Apple M5 Max, 1920x1080 window at scale 1, vsync off, 4x MSAA in 3D,
23 December 2026. Android phone numbers: [below](#android-phone-samsung-galaxy-a14-5g),
27 December 2026. iPhone numbers are still to come.

## The scenes

| Scene | Palmkiln | Bevy 0.20.1 | Godot 4.8 (Mobile renderer) |
|---|---|---|---|
| 2D: waves of 1,000 blended 38 px sprites from one texture, falling and bouncing, one tint per wave | `examples/bench2d.rs` | `bevymark --benchmark --waves N --per-wave 1000` | `benches/godot`, `mode=2d`: one `MultiMeshInstance2D`, moved in GDScript |
| 3D: N cubes on a sphere of radius 500 around a turning camera, one sun, no shadows | `examples/bench3d.rs` (`GROUP=1` for a static instance group) | `many_cubes --benchmark --instance-count N` | `mode=3d`: one `MultiMeshInstance3D` |

Palmkiln's numbers come from `PK_BENCH=8` (8 s after 2 s of warm-up). Bevy's are the
median of its own once-a-second smoothed fps over its last 7 s, Godot's the frames over 8 s
counted in the script.

## Results (frames per second, higher is better)

| 2D sprites | Palmkiln | Bevy | Godot |
|---|---|---|---|
| 10,000 | 300-460 | 508 | 476 |
| 50,000 | **198** | 83 | 110 |
| 160,000 | **111** | 43 | no result: setting up 160 waves in GDScript took over 40 s |

| 3D cubes | Palmkiln, `Scene::draw` | Palmkiln, instance group | Bevy | Godot |
|---|---|---|---|---|
| 10,000 | 529 | 440 | 271 | 478 |
| 160,000 | 475 | **504** | 205 | 473 |
| 1,600,000 | 65 | **436** | 74 | 348 |

How to read them:

- **Light scenes hit a ceiling of about 450-500 fps** that all three share: the cost of
  presenting to a macOS window. Runs at that level vary by about 30% from one run to the
  next, so the 10,000-sprite and 10,000-cube rows don't rank the engines.
- **2D at 50,000 and 160,000 sprites:** Palmkiln's CPU work is small (0.3 ms and 0.65 ms
  per frame for the game's loop plus the sprite list) and the GPU's blending decides the
  frame rate. Bevy wasn't profiled. Godot's own GDScript loop took 8.7 ms a frame at
  50,000.
- **3D, 1.6 million cubes:** submitting every cube every frame (`Scene::draw`) costs the
  game 10 ms just to write 1.6 million matrices, and the culling 5 ms. A static instance
  group does neither: the cubes stay on the GPU and only clusters of 64 are tested each
  frame. Godot's MultiMesh also stays on the GPU but is culled as a single box, so it draws
  all 1.6 million cubes. Bevy wasn't profiled.

## Android phone (Samsung Galaxy A14 5G)

`scripts/compare_engines_android.sh`, 27 December 2026. The phone: SM-A146U, MediaTek
Dimensity 700 (2 Cortex-A76 and 6 Cortex-A55), Mali-G57 MC2, 4 GB, Android 13, 90 Hz
screen of 2408x1080. Plugged in, at room temperature, 15 s pauses between runs. All three
engines draw with Vulkan, full screen in landscape at one pixel per unit, so the sprites are
38 pixels as on the Mac: Palmkiln at 2343x1080 (it leaves out the camera cutout), Godot at
2408x1080, Bevy at 2408x1080 less its navigation bar. Same scenes and settings as on the
Mac (vsync off, 4x MSAA in 3D, no shadows); Palmkiln presents with Mailbox, so it can run
above the display's rate.

| 2D sprites | Palmkiln | Bevy | Godot |
|---|---|---|---|
| 1,000 | **317** | 29 | 60-90 (held at the display's rate) |
| 10,000 | **48** | 14 | 34 |
| 50,000 | 10 | 5 | 10 |

| 3D cubes | Palmkiln, `Scene::draw` | Palmkiln, instance group | Bevy | Godot |
|---|---|---|---|---|
| 10,000 | **124** | 119 | 7-67 | 30-60 (held at the display's rate) |
| 160,000 | 48 | **96** | 26 | 45 |

How to read them:

- **Palmkiln's 2D is held back by the GPU's texture reads.** At 10,000 sprites the GPU takes
  19 ms of the 21 ms frame (the game's loop and the sprite list take 0.8 ms). The bench's
  256-pixel texture is drawn at 38 pixels without mipmaps, as Bevy's is, and on the Mali
  every sample then misses the texture cache: the same scene with the texture mipmapped
  (`create_texture_mipped`) or 32 pixels wide takes 9.8 ms on the GPU (89 fps). Games
  should mipmap sprites they draw much smaller than their atlas size on Android.
- **Palmkiln's 3D:** submitting 160,000 cubes a frame costs 9 ms of game time on the A76
  cores (writing the matrices) and 12 ms to cull and record; as an instance group the CPU
  does almost nothing and the GPU takes 8 ms (96 fps).
- **Godot** is held at the display's rate in light scenes even with vsync off (60 or 90 Hz,
  whichever Samsung picked; the same run gave 90 and then 59-61). In 2D its GDScript loop is
  the limit: 25 ms a frame at 10,000 sprites, 84 ms at 50,000.
- **Bevy** is slow here, and not from CPU work: at 1,000 sprites (29 fps in every run) its
  threads were each 14-21% busy and 6 of the 8 cores idle, so it is waiting on something
  other than its own systems, probably presentation or GPU synchronisation on this
  driver. Its 3D runs at 10,000 cubes varied from 7 to 67 fps between identical runs.
  These numbers are what Bevy 0.20.1 does on this phone out of the box, not its best case;
  it wasn't profiled.
- Phone numbers move with heat: runs on a warm phone are slower, so compare runs made one
  after the other, not across sessions.

## What changed in this pass

| Change | Comes from | Effect, measured |
|---|---|---|
| `PK_BENCH`, `PK_BENCH_OFFSCREEN`, `PK_WINDOW` and the two bench examples | Bevy's `--benchmark` stress tests | Repeatable numbers; offscreen runs work with the screen locked |
| 3D culling on up to 4 threads and a counting sort by mesh instead of a sort | Bevy and Godot cull in parallel | 1.6M cubes with `Scene::draw`: culling and upload 13.4 ms → 5.1 ms a frame, 44 → 65 fps (the 13.4 ms run overlapped a Bevy build; treat it as approximate). Captures pixel-identical |
| Static instance groups (`create_instance_group`, `Scene::draw_group`) | Unreal's hierarchical instanced static meshes, Godot's MultiMesh | 1.6M cubes: 65 → 436 fps. Pixel-identical to the same cubes drawn one by one, with and without shadows |
| Mesh LODs by screen size, with a size below which an instance isn't drawn (`set_mesh_lods`) | Unreal's LOD screen sizes and minimum draw size, Godot's visibility ranges | Checked in `scene3d` with `SCENE3D_LOD=1` (far crates turn red, the farthest disappear). No number: the bench scenes have nothing to simplify |
| Dynamic resolution for the 3D scene (`set_scene_gpu_budget`) | Unreal's and Godot's dynamic resolution on mobile | At 4K offscreen with 1.6M cubes and shadows, a 0.8 ms budget took the average GPU time from 0.91 to 0.75 ms, settling at scale 0.6-0.65 |

## Not compared

- **Unreal Engine.** Its licence and its size (tens of GB, a C++ toolchain, no
  command-line stress tests like Bevy's) put it outside a repeatable script. The table
  above borrows its ideas instead.
- **iPhones.** Window presentation and the M5 Max's large GPU make Mac numbers optimistic
  for fill-heavy scenes; the Android phone above shows how much. The next step is the
  same runs on the Baldwin Phone (`PK_BENCH` works on iOS; there it measures at the
  display's rate, so read the CPU and GPU milliseconds rather than the fps).

## Still missing against Unreal and Godot on mobile, in the order worth doing

Being built on other branches: ASTC textures through KTX2, glTF animation and physically
based materials (`pbr`), TrueType text and file audio (`text-audio`). Not started:

1. **Occlusion culling** (Unreal's precomputed visibility, Godot's occluders) for 3D games
   with walls and buildings.
2. **GPU culling and indirect draws** for scenes where millions of instances move every
   frame; instance groups cover the static case.
3. **iPhone numbers** for everything above, before tuning further (Android numbers are in).
