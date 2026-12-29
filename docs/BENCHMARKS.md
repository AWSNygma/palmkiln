# Benchmarks: Palmkiln, Bevy and Godot

Palmkiln measured against two open-source engines on the same scenes, on one machine, with
what this pass added to close the gaps. Run it again with `scripts/compare_engines.sh`.

All numbers: Mac (Apple M5 Max), 1920x1080 window at scale 1, vsync off, 4x MSAA in 3D,
23 December 2026. Phone numbers are under "On a phone".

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
- **Phones.** Palmkiln has been measured on one (below), Bevy and Godot have not. The M5 Max's
  large GPU makes the Mac numbers above optimistic for fill-heavy scenes.

## On a phone

`scripts/bench_phone.py` builds the bench examples, runs them on a connected iPhone and compares
them with `benches/phone/<model>.json`. It exits 1 when something is more than 10% (and 0.15 ms)
slower; `--save` accepts new numbers. The display caps the frame rate, so it goes by
milliseconds.

iPhone19,4, iOS 27.3, 26 December 2026, 8 s a scene at the screen's full resolution. Every scene
held 60 fps, where a frame has 16.7 ms. Averages; a second run differed by less than the
script's threshold everywhere.

| Scene | Game | Renderer (CPU) | GPU |
|---|---|---|---|
| 5,000 sprites | 0.05 ms | 0.90 ms | 3.06 ms |
| 20,000 sprites | 0.32 ms | 0.72 ms | 7.38 ms |
| 50,000 sprites | 0.93 ms | 0.58 ms | 9.41 ms |
| 10,000 cubes | 0.18 ms | 0.80 ms | 0.47 ms |
| 10,000 cubes, shadows | 0.26 ms | 1.07 ms | 0.51 ms |
| 160,000 cubes in an instance group | < 0.01 ms | 1.08 ms | 0.83 ms |
| 2D lights (`lights`) | 0.01 ms | 1.26 ms | 0.70 ms |
| PBR spheres (`model_viewer`) | 0.02 ms | 2.08 ms | 4.67 ms |

How to read them:

- **Compare versions with these, don't work out limits.** A lightly loaded GPU runs at a lower
  clock: 2.5 times the sprites (20,000 to 50,000) took only 1.3 times as long.
- **Overlapping sprites cost the most.** At 120 fps (8.3 ms) 50,000 would not fit, and 20,000
  would miss in its slower frames (95th percentile 10.6 ms).
- **`lights` is a little low:** the timestamps leave out the last post-processing pass.
- The cubes are simple meshes. One phone, short runs: nothing here about heat or older models.

## Still missing against Unreal and Godot on mobile, in the order worth doing

Being built on other branches: ASTC textures through KTX2, glTF animation and physically
based materials (`pbr`), TrueType text and file audio (`text-audio`). Not started:

1. **Occlusion culling** (Unreal's precomputed visibility, Godot's occluders) for 3D games
   with walls and buildings.
2. **GPU culling and indirect draws** for scenes where millions of instances move every
   frame; instance groups cover the static case.
3. **More phones**: older ones, and runs long enough to heat up.
