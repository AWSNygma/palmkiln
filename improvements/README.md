# Improvements: a running log of technical challenges

Each entry is one problem we hit while building or running Palmkiln and its games, what we
measured, which options we weighed, what we decided and why, and what changed. The log keeps
the reasoning that commit messages and the changelog leave out, so the same question doesn't
have to be worked out twice.

`CHANGELOG.md` says *what* changed for a game. This log says *why*.

## Entries

Newest first.

| Date | Entry | Area | Status |
|---|---|---|---|
| 2027-01-02 | [Relief, line of sight and glowing sprites for 2D lights](2027-01-02-relief-and-line-of-sight.md) | Rendering | On `main` |
| 2026-12-28 | [Bloom and reflections for the plain 3D renderer](2026-12-28-scene-bloom-and-mirror.md) | Rendering, audio | On `main` |
| 2026-12-27 | [Deadwall at 12 fps on a budget Android phone: dynamic screen resolution](2026-12-27-dynamic-screen-resolution.md) | Rendering, Android | On branch `android` |
| 2026-12-27 | [Bringing up the Android host: the problems found on the way](2026-12-27-android-bring-up.md) | Platform, Android | On branch `android` |

## Adding an entry

One file per challenge, named `YYYY-MM-DD-short-name.md`, and a row in the table above.
Use these sections (leave out the ones that don't apply):

- **Problem:** what went wrong, where and on which hardware, in numbers.
- **Cause:** what the measurements showed, and how they were taken.
- **Options:** what we considered, with the trade-off of each.
- **Decision:** what we chose and why, including who decided.
- **Result:** numbers after the change, measured the same way as before.
- **Where it lives:** commits, branch, files, API and flags.
- **Open:** what is left, and what would change the decision.

Say which device numbers come from (Mac, simulator or which phone), and keep entries that
turned out wrong: add a note at the top instead of deleting them.
