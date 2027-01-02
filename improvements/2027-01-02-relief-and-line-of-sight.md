# Relief, line of sight and glowing sprites for 2D lights

**Problem.** A top-down shooter (codename Graveshift) needed three things the 2D lights couldn't do. Floors and bodies looked flat, because a light only multiplied the sprite's colour. Nothing hid what the player can't see. And anything that should shine in the dark (eyes, screens, muzzle flashes) was multiplied by the darkness like everything else, unless it was drawn after `end_world`, where it lost bloom and grading.

**Options.**

- *Relief:* a custom sprite shader per texture (each sprite would need every light as parameters, and shadows wouldn't reach it); a full deferred renderer (too much for an engine that stays small); or one extra pass that draws the surfaces' normals at the light map's size, read by the existing light shader. We took the last.
- *How a normal changes the light:* plain N·L darkens flat ground away from a light, so giving one texture a normal map would change how every floor beside it looks. We use `n.z + n.xy · l.xy` instead, which is exactly 1 on a flat surface. A test compares a flat map with no map, byte for byte.
- *Sight:* a visibility polygon computed on the CPU, or the lights' own stencil shadows cast from the eye. The second reuses what is there and takes the same occluders. It gets its own pass because 255 lights can use up the stencil's values.
- *Soft edge for sight:* blurring the mask leaks through thin walls. Casting from eight points on a small ring doesn't, as long as the ring is smaller than the distance the eye keeps from walls.

**Decision.** `Renderer::set_normal_map`, `Lights2D::{relief, height, sight}` and `Frame::end_lit`. All are off until used: without a normal map the old light pipeline runs, and `examples/lights.rs` captures are identical before and after.

**Result.** Graveshift at 2622 x 1206, offscreen on Mark's Mac, title demo running (about 1,200 sprites, light map at 0.75 scale): GPU 0.64 ms average, 1.2 ms at the 99th percentile; recording the frame 1.1 ms. Cost before the change wasn't measured, as the game didn't exist.

**Where it lives.** `post2d.rs` (shaders, passes, `encode_normal`), `gfx.rs` (`encode_normals`), `sprite.rs` (`end_lit`). Tests: `normal_maps_catch_the_light`, `sight_darkens_what_walls_hide_and_glowing_sprites_stay_bright`.

**Open.** Not measured on a phone. The light map is RGBA16F; at a scale near 1 on a 3x iPhone it is about 25 MB, plus 12 MB of normals. Light shadows are still hard-edged.
