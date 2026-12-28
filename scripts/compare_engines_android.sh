#!/bin/zsh
# Palmkiln against Bevy and Godot on the connected Android phone, same scenes as
# scripts/compare_engines.sh (docs/BENCHMARKS.md). Keep the phone unlocked, plugged in and
# on the bench; runs are interleaved by load, with a pause between them for heat.
#   scripts/compare_engines_android.sh
# First run builds Palmkiln's benches, Bevy's stress tests (benches/bevy_android.sh, about
# 15 minutes) and exports the Godot project (benches/godot_android.sh).
set -uo pipefail
cd "${0:A:h}/.."
COOL="${COOL:-15}"
SPRITES="${SPRITES:-1 10 50}"
CUBES="${CUBES:-10000 160000}"

benches/bevy_android.sh >/dev/null 2>&1 || { echo "bevy build failed"; exit 1; }
benches/godot_android.sh >/dev/null 2>&1 || { echo "godot export failed"; exit 1; }

pk() { grep '^\[bench\] frames' | sed -E 's/.*fps=([0-9.]+).*game ms avg=([0-9.]+).*render-cpu ms avg=([0-9.]+).*gpu ms avg=([0-9.]+).*/fps=\1 game=\2ms render=\3ms gpu=\4ms/'; }
bevy() { grep '^\[bevy\]' | sed 's/^\[bevy\] //'; }
godot() { grep '^\[godot\] mode' | sed -E 's/.*fps=([0-9.]+).*script_ms_last=([0-9.]+).*/fps=\1 script=\2ms/'; }
run_pk() { PK_BENCH=8 PK_MUTE=1 scripts/android.sh 2>&1 | pk; sleep $COOL; }

for w in ${=SPRITES}; do
  echo "== 2D, ${w},000 sprites"
  echo "palmkiln: $(EXAMPLE=bench2d WAVES=$w run_pk)"
  echo "bevy:     $(BENCH=bevymark BEVY_ARGS="--benchmark --waves $w --per-wave 1000" benches/bevy_android.sh 2>&1 | bevy)"; sleep $COOL
  echo "godot:    $(NO_EXPORT=1 GODOT_ARGS="mode=2d waves=$w" benches/godot_android.sh 2>&1 | godot)"; sleep $COOL
done
for c in ${=CUBES}; do
  echo "== 3D, $c cubes"
  echo "palmkiln Scene::draw: $(EXAMPLE=bench3d COUNT=$c run_pk)"
  echo "palmkiln group:       $(EXAMPLE=bench3d COUNT=$c GROUP=1 run_pk)"
  echo "bevy:                 $(BENCH=many_cubes BEVY_ARGS="--benchmark --instance-count $c" benches/bevy_android.sh 2>&1 | bevy)"; sleep $COOL
  echo "godot:                $(NO_EXPORT=1 GODOT_ARGS="mode=3d count=$c" TIMEOUT=150 benches/godot_android.sh 2>&1 | godot)"; sleep $COOL
done
