#!/bin/zsh
# Palmkiln against Bevy and Godot on the same 2D and 3D scenes (see docs/BENCHMARKS.md).
#   scripts/compare_engines.sh
# Needs Godot 4 in /Applications (brew install --cask godot) and builds Bevy's stress tests
# once into $BEVY_DIR (default /tmp/bevy-bench, about 12 minutes). The Mac's screen must be
# unlocked and the windows uncovered: Bevy and Godot can only draw to a window.
set -uo pipefail
cd "${0:A:h}/.."
BEVY_VERSION=v0.20.1
BEVY_DIR="${BEVY_DIR:-/tmp/bevy-bench}"
GODOT="${GODOT:-/Applications/Godot.app/Contents/MacOS/Godot}"

cargo build --release -p palmkiln --features 3d --example bench2d --example bench3d || exit 1
if [[ ! -x "$BEVY_DIR/target/stress-test/examples/many_cubes" ]]; then
  [[ -d "$BEVY_DIR" ]] || git clone --depth 1 --branch $BEVY_VERSION https://github.com/bevyengine/bevy "$BEVY_DIR" || exit 1
  (cd "$BEVY_DIR" && cargo build --profile stress-test --example bevymark --example many_cubes) || exit 1
fi
"$GODOT" --headless --path benches/godot --import >/dev/null 2>&1

PK=target/release/examples
BEVY="$BEVY_DIR/target/stress-test/examples"
export BEVY_ASSET_ROOT="$BEVY_DIR" NO_COLOR=1
export PK_BENCH=8 PK_WINDOW=1920x1080 PK_MUTE=1 PK_CAPTURE_ISOLATE=1
to() { perl -e 'alarm shift; exec @ARGV' "$@"; }
pk() { grep '^\[bench\] frames' | sed -E 's/.*fps=([0-9.]+).*game ms avg=([0-9.]+).*render-cpu ms avg=([0-9.]+).*gpu ms avg=([0-9.]+).*/fps=\1 game=\2ms render=\3ms gpu=\4ms/'; }
# Bevy logs a smoothed fps every second; take the median of the last seven.
bevy() { grep -E "fps +:" | tail -8 | head -7 | sed -E 's/.*avg ([0-9.]+).*/\1/' | sort -n | awk '{a[NR]=$1} END {if (NR) printf "fps=%.1f", a[int((NR+1)/2)]; else printf "no output"}'; }
godot() { grep '^\[godot\] mode' | sed -E 's/.*fps=([0-9.]+).*/fps=\1/'; }

for w in 10 50 160; do
  echo "== 2D, ${w},000 sprites"
  echo "palmkiln: $(WAVES=$w $PK/bench2d | pk)"
  echo "bevy:     $(cd "$BEVY_DIR" && to 25 $BEVY/bevymark --benchmark --waves $w --per-wave 1000 2>&1 | bevy)"
  echo "godot:    $(to 60 "$GODOT" --path benches/godot -- mode=2d waves=$w 2>&1 | godot)"
done
for c in 10000 160000 1600000; do
  echo "== 3D, $c cubes"
  echo "palmkiln Scene::draw: $(COUNT=$c $PK/bench3d | pk)"
  echo "palmkiln group:       $(GROUP=1 COUNT=$c $PK/bench3d | pk)"
  echo "bevy:                 $(cd "$BEVY_DIR" && to 30 $BEVY/many_cubes --benchmark --instance-count $c 2>&1 | bevy)"
  echo "godot:                $(to 90 "$GODOT" --path benches/godot -- mode=3d count=$c 2>&1 | godot)"
done
