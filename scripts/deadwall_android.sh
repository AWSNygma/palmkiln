#!/bin/zsh
# Deadwall on the connected Android phone: a sideload test build, not a release.
#   scripts/deadwall_android.sh [branch]     (default: the branch ~/swarmfall has checked out)
# Like check_deadwall.sh, it uses a throwaway clone of ~/swarmfall's committed state
# ($DEADWALL_ANDROID_DIR, default /tmp/deadwall-android) and never touches ~/swarmfall. The
# clone is patched to this engine checkout and gets a small Android library crate
# (`android/`) that turns on dynamic screen resolution and runs `swarmfall::run`. Then
# scripts/android.sh packages, installs and starts it as com.palmkiln.deadwall.
# Every SF_* variable is passed to the game (SF_SCENE=laststand, SF_GPU_TIMING=1 ...).
# BUDGET="ms,min" changes the GPU budget (default 25,0.45; see improvements/).
set -euo pipefail
ENGINE="${0:A:h}/.."
GAME="${DEADWALL_DIR:-$HOME/swarmfall}"
REF="${1:-$(git -C "$GAME" rev-parse --abbrev-ref HEAD)}"
WORK="${DEADWALL_ANDROID_DIR:-/tmp/deadwall-android}"
BUDGET="${BUDGET:-25,0.45}"
if [[ -d $WORK/.git ]]; then
  git -C "$WORK" fetch -q origin && git -C "$WORK" checkout -q --force "origin/$REF"
else
  git clone -q --no-hardlinks "$GAME" "$WORK" && git -C "$WORK" checkout -q --force "origin/$REF"
fi
echo "[deadwall] $REF ($(git -C "$WORK" rev-parse --short HEAD)) on engine $(git -C "$ENGINE" rev-parse --short HEAD), budget $BUDGET"
mkdir -p "$WORK/.cargo" "$WORK/android"
printf '[patch."https://github.com/AWSNygma/palmkiln"]\npalmkiln = { path = "%s/crates/palmkiln" }\n' "${ENGINE:A}" > "$WORK/.cargo/config.toml"

# Write a file only when it changed, so the next build isn't a rebuild.
put() { if [[ ! -f "$1" ]] || [[ "$(cat "$1")" != "$2" ]]; then print -r -- "$2" > "$1"; fi; }
put "$WORK/android/Cargo.toml" '[package]
name = "deadwall"
version = "0.0.0"
edition = "2021"
publish = false

[lib]
crate-type = ["cdylib"]
path = "lib.rs"

[dependencies]
swarmfall = { path = "../crates/swarmfall" }
palmkiln = { git = "https://github.com/AWSNygma/palmkiln", branch = "main" }

[workspace]

[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1
panic = "abort"
debug = "line-tables-only"'
ms="${BUDGET%%,*}"; min="${BUDGET#*,}"
put "$WORK/android/lib.rs" "// Deadwall as an Android library (written by palmkiln scripts/deadwall_android.sh).
// Dynamic resolution: keep the GPU frame within ${ms} ms by lowering the screen's resolution
// only when needed (to no less than ${min}); a Galaxy A14 settles at about half resolution.
fn main() {
    palmkiln::platform::set_screen_gpu_budget(Some((${ms}_f32, ${min}_f32)));
    swarmfall::run();
}

palmkiln::android_main!(main);"
cp "$WORK/Cargo.lock" "$WORK/android/Cargo.lock"

source "$ENGINE/scripts/android_env.sh"
(cd "$WORK" && cargo build --release --target aarch64-linux-android --manifest-path android/Cargo.toml)
export PREBUILT_SO="$WORK/android/target/aarch64-linux-android/release/libdeadwall.so"
export EXAMPLE=deadwall LABEL=Deadwall PASS="${(j: :)${(k)parameters[(I)SF_*]}}"
exec "$ENGINE/scripts/android.sh"
