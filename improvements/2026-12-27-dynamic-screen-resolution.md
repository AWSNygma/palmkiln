# Deadwall at 12 fps on a budget Android phone: dynamic screen resolution

2026-12-27. Branch `android` (commits `43f1bb5`, `b873b31`), not merged to `main`.

## Problem

The first Android build of Deadwall 1.3.2 (a sideload test build, made from a throwaway
clone of the game with the engine patched to the `android` branch) ran at **12 fps** on a
Samsung Galaxy A14 5G. The phone has a MediaTek Dimensity 700 and a Mali-G57 MC2 GPU and
draws at 2343x1080 (the screen less its camera cutout). Mark asked first for a build that
holds 30 fps, then for one that only lowers quality when it has to.

## Cause

The GPU was the limit, not the game:

| Measured on the phone, tutorial colony | Value |
|---|---|
| GPU time of the main pass (`SF_GPU_TIMING=1`) | 79 ms a frame |
| Frame rate (SurfaceFlinger's `queueBuffer` fps in logcat) | 12 fps |
| Busiest game thread (`top -H`) | 7% of a core |

Deadwall's frame is mostly blended full-screen terrain and sprites, so its GPU cost goes
with the number of pixels filled. The engine review (`docs/ENGINE_REVIEW.md`) found the
same on iPhone: terrain is about two-thirds of the GPU frame. A Mali-G57 MC2 fills about a
quarter of what this frame needs at full resolution in 25 ms.

## Options

1. **Draw fewer pixels and let the compositor scale the image up.** On iOS
   `platform::set_screen_scale` already does this (a smaller `CAMetalLayer` drawable). On
   Android the same works by giving the Vulkan swapchain a smaller size than the window;
   SurfaceFlinger scales it to the screen without GPU cost to the game. Pixels fall with the
   square of the scale: 0.5 fills a quarter. The HUD gets softer along with the world.
2. **Scale only the world, keep the HUD sharp** (like `Renderer::set_scene_scale` for the 3D
   scene). Needs an offscreen world target and an upscale pass in the 2D renderer: more
   work, and the extra pass costs fill rate, which is the thing that's short.
3. **Make Deadwall's terrain cheaper** (fewer splat layers, simpler shader on weak GPUs).
   The real fix for the content, but it's in the game, which the engine agent doesn't
   change, and it doesn't help other games.
4. **Cap the frame rate at 30.** Doesn't help: at 79 ms the GPU can't make 30.

Chosen: option 1, now. Option 3 is worth raising with the Deadwall agent if Deadwall ships
on Android; option 2 if the soft HUD bothers players.

## Step 1: a fixed scale

`set_screen_scale` and `PK_SCREEN_SCALE` were made to work in the Android host: the
swapchain is configured at `window size × scale`, and `ppp`, touch positions and the safe
area are multiplied by the same scale, so a layout written in `ppp` units doesn't move.

Measured in the same tutorial scene, one launch per scale:

| Scale | Drawable | GPU ms (avg / p95) | fps |
|---|---|---|---|
| 1.0 | 2343x1080 | 79 / 80 | 12 |
| 0.7 | 1640x756 | 37 / 38 | 26 |
| 0.6 | 1406x648 | 29 / 30 | 34 |
| 0.5 | 1172x540 | 23 / 24 | 43 |

GPU time fell almost exactly with the pixel count (0.25 of the pixels gave 0.29 of the
time). 0.6 reached 30 fps with no headroom for big waves; 0.5 held 41-50 fps in the
heaviest scenes too (`SF_SCENE=battle` 47-50 fps, `laststand` with about 9,400 infected
41-45 fps). The first build shipped to the phone with a fixed 0.5. A screenshot showed the
HUD text still readable.

## Step 2: dynamic resolution

A fixed 0.5 throws away sharpness wherever the GPU has time to spare (menus, quiet moments,
faster phones). Mark asked for the scale to change only when needed.

**Decision: reuse the controller behind `Renderer::set_scene_gpu_budget`** (the 3D scene's
dynamic resolution, from the benchmark work in `docs/BENCHMARKS.md`) for the whole screen,
instead of writing a second one. It already does what's needed: it smooths the GPU time,
assumes cost goes with the square of the scale, steps down when over budget, steps up by
0.05 only when well under it (below 75% of the budget, so a step up can't push it straight
back over), and holds each change for half a second.

API: `platform::set_screen_gpu_budget(Some((ms, min_scale)))`, flag
`PK_SCREEN_BUDGET=ms[,min]`. It lives in `platform` beside `set_screen_scale` (not on the
`Renderer`) so a game can turn it on before the renderer exists, which is what Deadwall's
Android wrapper does in its `main`. The renderer reads it once a frame and moves
`screen_scale`; the iOS and Android hosts already apply a changed scale on the next frame.

Decisions made while building it:

- **Budget 25 ms, lowest scale 0.45, for Deadwall.** 25 ms is 40 fps: comfortably over the
  30 Mark asked for, with room for spikes. 0.45 lets a heavy wave drop a little below 0.5;
  lower gets too blurry to read the HUD. Both are the game's choice, set in its wrapper.
- **Step down in one change when far over budget.** The 3D controller moves at most 0.1 per
  change, which from 79 ms at 1.0 would take five changes (2.5 s of 12-20 fps after every
  launch). The screen controller goes straight to the scale the GPU time predicts
  (`fast_down`); stepping up stays at 0.05.
- **GPU time, not frame time, drives it.** Frame time also grows when the CPU is the limit,
  and lowering the resolution doesn't help then. The catch is that GPU timing needs
  timestamp queries on the device: the Android renderer now asks for them whenever the GPU
  has them (the Mali-G57 does). On iOS they're on with feature `3d` or `PK_GPU_TIMING`;
  without them the budget does nothing and says so once. Turning timestamps on for every
  iOS game was left alone, because it changes the device that Deadwall ships on.
- **Phones only.** The Mac host always draws at 1, so the controller does nothing there,
  and Mac captures stay byte-identical to `main`.

## Result

Deadwall on the Galaxy A14, launched from its icon with the budget on (`[gpu] screen scale`
lines from `SF_GPU_TIMING=1`):

| Scene | Changes after launch | Settled at | GPU ms | fps |
|---|---|---|---|---|
| Tutorial colony | 1.00 → 0.55 → 0.45 → 0.50 | 0.50 within about a second | 21 | 47 |
| `laststand` (about 9,400 infected) | 1.00 → 0.50 → 0.45 → 0.50 | 0.50 | 23 | 39-43 |

The 0.45 → 0.50 step is the controller finding headroom after overshooting once; it then
stays put (GPU time 21-23 ms, inside the 18.75-25 ms band where it holds).

Checked: unit tests for the controller (`gfx::tests::screen_scale_steps_down_in_one_go`,
`dynamic_scale_follows_budget`) and the setting (`platform::tests::screen_gpu_budget_sets_and_clears`);
clippy for the Mac, iOS and Android; Mac `hello` capture byte-identical to `main`.

## Where it lives

- `crates/palmkiln/src/platform.rs`: `set_screen_gpu_budget`, `PK_SCREEN_BUDGET`.
- `crates/palmkiln/src/gfx.rs`: `DynamicScale` (shared with the 3D budget, now with a floor
  and `fast_down`), `Renderer::follow_screen_budget`.
- `crates/palmkiln/src/android.rs`: the screen scale in the Android host (swapchain size,
  `ppp`, touches, safe area).
- Deadwall's test build: `scripts/deadwall_android.sh` (branch `android`) makes a throwaway
  clone of Deadwall, adds a small Android library that calls
  `set_screen_gpu_budget(Some((25.0, 0.45)))` before `swarmfall::run()`, and installs it.
  Deadwall's own repository is unchanged.
- Docs: README "Android" and "Fill rate and screen scale", the flags table, CHANGELOG.

## Open

- Merge of `android` into `main`: waiting for Mark.
- If Deadwall ships on Android, it should set the budget itself (a settings toggle, and the
  thermal state, matter more on phones that heat up), and its terrain is the lasting fix
  (option 3).
- The HUD softens with the world. If that's a problem, scale only the world (option 2).
- iPhone: the same budget would help older iPhones, but needs timestamps on for 2D games;
  measure on the Baldwin Phone before deciding.
