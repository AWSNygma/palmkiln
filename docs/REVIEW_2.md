# Second engine review, December 2026

A review of `main` at 8b3c906, on the branch `review-fixes`. Every module was read, by one
reviewer or by three working on separate parts, and each finding was checked in the code
before it was fixed. `CHANGELOG.md` lists the fixes. This file is what else is worth knowing.

## Why tests hadn't caught them

- **Only release builds were tested.** Debug builds check the types in every Objective-C
  message and Rapier's own consistency. Turning them on found that every HTTP response and
  video frame panicked, and led to bodies that froze after a query. CI now runs both.
- **`panic = "abort"` isn't what tests run with.** `Loader` promised to survive a job that
  panics; in a game built like the template it can't. `Loader::CATCHES_PANICS` says which.
- **Models in tests were unscaled, unmirrored and at rest.** `pbr_gpu::tests` now draws
  scaled, mirrored, posed, faded and twice-skinned ones and reads back pixels.

## Checked

- 189 tests in debug and in release; clippy with and without features, for the Mac and iOS.
- The renderer tests fail with their fixes undone.
- Captures of every example against `main`: identical, except `lights` (at most 2 levels of
  255, from the spotlight edge) and `model_viewer` (its on-screen timing, and single levels in
  a few pixels).
- `scripts/check_deadwall.sh` passes.
- Simulator: `hello` through a forced scene reconnection, and `services` making an HTTP request
  in a debug build.

## Needs a device

- iCloud: saving with iCloud full (the save before must survive), replacing a file that exists,
  and between two devices. Until
  then Deadwall shouldn't take this engine: this is the path its saves use.
- Purchases: a consumable bought, the app ended before `finish`, and launched again.
- A real scene disconnection (leave the game in the background until iOS reclaims it).
- Everything `REVIEW.md` lists.

## Not changed

- `StoreKit` receipts aren't verified, and refunds don't take an unlock back.
- Texture and mesh ids are slots without a generation, so a sprite drawn with the id of a
  destroyed texture shows whichever took its place. Fixing it changes public types.
- `Ui::list` builds a name for every row, drawn or not. Not measured; worth a look past a few
  hundred rows.
- `PK_RECORD` leaves out controllers and tilt.
- A license, tagged releases for games to depend on, and protection for `main`.
