# Bloom and reflections for the plain 3D renderer

- **Problem:** Neon Slash is all light on glass, and `gfx3d` had neither bloom nor reflections. It faked glow with additive puffs. Its beat was also timed to when a sample was mixed, not heard, which on Bluetooth is a tenth of a second or more apart.
- **Options:**
  - *Move the game to `pbr`.* It has bloom, but not custom scene shaders, which the game's sky, floor and crystals need, and it brings glTF, KTX2 and image-based light the game doesn't use.
  - *`Frame::post`'s 2D bloom.* It works on the tone-mapped 8-bit picture, so a lamp and a white wall bloom alike.
  - *Bloom in `gfx3d`.* The HDR image is already there, and `pbr_post.wgsl` has the chain.
  - For reflections: screen-space tracing (needs depth stored, and loses what is off screen or hidden) or drawing the scene again mirrored (exact, costs the draws twice).
- **Decision:** bloom in `gfx3d` with the PBR chain's shader, unchanged, and a planar mirror at half resolution. One culled list serves both views, so a mirror adds no CPU work per instance beyond a second frustum test. The engine makes the reflection; how it looks on a surface is the game's shader's business.
- **Result:** Neon Slash at 1206 x 2622 with both, on an M5 Max (`PK_BENCH=6 PK_BENCH_OFFSCREEN=1`): GPU 0.69 ms a frame, CPU under 0.1 ms in the game. With neither, `scene3d` captures are identical to before.
- **Watch out for:** a reflection turns triangles inside out, so its pipeline draws clockwise fronts; and shaders must discard what is below the plane (`below_mirror` in `scene.wgsl`), or it shows through the floor.
- **Where it lives:** `gfx3d.rs`, `scene.wgsl`, `finish.wgsl`, `Audio::output_latency` in `audio.rs`; test `gfx::tests::scene_bloom_and_mirror`.
- **Open:** not measured on a phone.
