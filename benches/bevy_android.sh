#!/bin/zsh
# Bevy's bevymark and many_cubes on the connected Android phone (docs/BENCHMARKS.md).
#   benches/bevy_android.sh                  # build (once, about 15 minutes) and install
#   BENCH=bevymark BEVY_ARGS="--benchmark --waves 10 --per-wave 1000" benches/bevy_android.sh
#   BENCH=many_cubes BEVY_ARGS="--benchmark --instance-count 10000" benches/bevy_android.sh
# Prints Bevy's fps log for SECS seconds (default 20), then stops the app.
set -euo pipefail
cd "${0:A:h}/.."
source scripts/android_env.sh
BEVY_VERSION=v0.20.1
BEVY_DIR="${BEVY_DIR:-/tmp/bevy-bench}"
CRATE="${BEVY_ANDROID_DIR:-/tmp/bevy-android}"
[[ -d "$BEVY_DIR" ]] || git clone --depth 1 --branch $BEVY_VERSION https://github.com/bevyengine/bevy "$BEVY_DIR"

mkdir -p "$CRATE/src" "$CRATE/assets/branding"
# Copy only what changed, so a second run doesn't rebuild (fat LTO takes minutes).
put() { if ! cmp -s "$1" "$2"; then cp "$1" "$2"; fi; }
put benches/bevy_android/lib.rs "$CRATE/src/lib.rs"
for ex in bevymark many_cubes; do
  sed -e 's/^fn main()/pub fn main()/' -e "s/argh::from_env()/crate::args(\"$ex\")/" \
    "$BEVY_DIR/examples/stress_tests/$ex.rs" > "$CRATE/$ex.rs.new"
  put "$CRATE/$ex.rs.new" "$CRATE/src/$ex.rs"
done
put "$BEVY_DIR/assets/branding/icon.png" "$CRATE/assets/branding/icon.png"
put "$BEVY_DIR/examples/stress_tests/warning_string.txt" "$CRATE/src/warning_string.txt"
cat > "$CRATE/Cargo.toml.new" <<TOML
[package]
name = "bevybench"
version = "0.1.0"
edition = "2024"
publish = false

[lib]
crate-type = ["cdylib"]

[dependencies]
bevy = { path = "$BEVY_DIR", features = ["android-native-activity"] }
argh = "0.1.12"
rand = "0.10.0"
chacha20 = { version = "0.10.0", default-features = false, features = ["rng"] }

[workspace]

# Bevy's stress-test profile.
[profile.release]
lto = "fat"
panic = "abort"
TOML
put "$CRATE/Cargo.toml.new" "$CRATE/Cargo.toml"
cargo build --release --target aarch64-linux-android --manifest-path "$CRATE/Cargo.toml"

export PREBUILT_SO="$CRATE/target/aarch64-linux-android/release/libbevybench.so"
export EXAMPLE=bevybench ASSETS="$CRATE/assets" PASS="BENCH BEVY_ARGS"
if [[ -z "${BENCH:-}" ]]; then
  NO_RUN=1 scripts/android.sh
  exit 0
fi
scripts/android.sh >/dev/null
sleep "${SECS:-20}"
[[ -n "${SHOT:-}" ]] && adb exec-out screencap -p > "$SHOT"
adb shell am force-stop com.palmkiln.bevybench
# Bevy logs a smoothed fps every second: the median of the last seven, as compare_engines.sh.
adb logcat -d -v raw | grep -E '^fps +:' | tail -8 | head -7 | sed -E 's/.*avg ([0-9.]+).*/\1/' | sort -n |
  awk '{a[NR]=$1} END {if (NR) printf "[bevy] fps=%.1f\n", a[int((NR+1)/2)]; else print "[bevy] no fps lines"}'
adb logcat -d -v raw | grep -E 'panicked|ERROR' | head -3 || true
