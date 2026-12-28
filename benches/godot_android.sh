#!/bin/zsh
# Godot's side of the benchmarks on the connected Android phone (docs/BENCHMARKS.md).
#   benches/godot_android.sh                               # export and install (release template)
#   GODOT_ARGS="mode=2d waves=10" benches/godot_android.sh # then run once and print its result
#   GODOT_ARGS="mode=3d count=10000" benches/godot_android.sh
# Needs Godot 4.8 in /Applications with its Android export templates, and Godot's editor
# settings pointing at an Android SDK and JDK 17. Signs with ~/.android/debug.keystore.
set -euo pipefail
cd "${0:A:h}/.."
GODOT="${GODOT:-/Applications/Godot.app/Contents/MacOS/Godot}"
PKG=com.palmkiln.godotbench
APK=/tmp/godotbench.apk
export GODOT_ANDROID_KEYSTORE_RELEASE_PATH="$HOME/.android/debug.keystore"
export GODOT_ANDROID_KEYSTORE_RELEASE_USER=androiddebugkey GODOT_ANDROID_KEYSTORE_RELEASE_PASSWORD=android
if [[ -z "${NO_EXPORT:-}" ]]; then
  "$GODOT" --headless --path benches/godot --import >/dev/null 2>&1 || true
  "$GODOT" --headless --path benches/godot --export-release Android "$APK" 2>&1 | grep -iE 'error|warn|savepack|export' | tail -5 || true
  adb install -r "$APK" >/dev/null
  echo "[godot] installed $APK ($(du -h "$APK" | cut -f1))"
fi
[[ -z "${GODOT_ARGS:-}" ]] && exit 0
EXT="/sdcard/Android/data/$PKG/files"
adb shell am force-stop $PKG
adb shell mkdir -p "$EXT"
print -r -- "GODOT_ARGS=$GODOT_ARGS" > /tmp/godot-palmkiln.env
adb push /tmp/godot-palmkiln.env "$EXT/palmkiln.env" >/dev/null
adb logcat -c
adb shell monkey -p $PKG -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1
deadline=$(( SECONDS + ${TIMEOUT:-90} ))
until adb logcat -d -v raw -s godot | grep -q '^\[godot\] mode'; do
  (( SECONDS > deadline )) && { echo "[godot] timed out"; break; }
  sleep 1
done
adb shell am force-stop $PKG
adb logcat -d -v raw -s godot | grep -E '^\[godot|ERROR|Vulkan|Renderer' | head -8
