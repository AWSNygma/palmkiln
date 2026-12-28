#!/bin/zsh
# Build an example as an Android app (arm64, Vulkan), install it on the connected phone and run it.
#   scripts/android.sh                                   # hello
#   EXAMPLE=scene3d scripts/android.sh                   # an example of the palmkiln crate
#   EXAMPLE=bench2d PK_BENCH=8 WAVES=50 scripts/android.sh
#   PK_CAPTURE=shot.png PK_CAPTURE_FRAME=30,90 scripts/android.sh   # PNGs into $OUT
#   ASSETS=path/to/assets EXAMPLE=... scripts/android.sh # ship a folder as the APK's assets
#   PK_INPUT=play.txt PK_CAPTURE=s.png PK_CAPTURE_FRAME=90 scripts/android.sh  # a script from the Mac
#   NO_RUN=1 scripts/android.sh                          # build and install only
#   PREBUILT_SO=lib.so EXAMPLE=name scripts/android.sh   # package a library built elsewhere
#                                                        # (benches/bevy_android.sh)
#
# Every PK_* variable is passed to the app (Android apps have no environment: the script
# pushes them as palmkiln.env, which the host reads at launch), plus the variables named in
# PASS (default: the examples' own WAVES PER_WAVE COUNT GROUP). With PK_CAPTURE or PK_BENCH
# the script waits for the app to exit (TIMEOUT seconds, default 180), prints its log and
# pulls the captures and dumps into $OUT (default /tmp/android-<example>). Otherwise it
# leaves the app running: `adb logcat -s palmkiln` shows its output.
# Needs the Android SDK, NDK and Java (see scripts/android_env.sh) and `adb devices` to list
# the phone (`ANDROID_SERIAL` picks one of several).
set -euo pipefail
cd "${0:A:h}/.."
source scripts/android_env.sh

EXAMPLE="${EXAMPLE:-hello}"
TARGET=aarch64-linux-android
if [[ -z "${FEATURES+x}" ]]; then
  case "$EXAMPLE" in
    scene3d|bench3d) FEATURES="3d" ;;
    model_viewer) FEATURES="pbr" ;;
    physics) FEATURES="physics" ;;
    text_audio) FEATURES="text flac" ;;
    *) FEATURES="" ;;
  esac
fi
PKG="com.palmkiln.$EXAMPLE"
LABEL="${LABEL:-Palmkiln $EXAMPLE}"
OUT="${OUT:-/tmp/android-$EXAMPLE}"
STAGE="target/android/$EXAMPLE"

if [[ -n "${PREBUILT_SO:-}" ]]; then
  SO="$PREBUILT_SO"
elif [[ "$EXAMPLE" == hello ]]; then
  cargo rustc --release --target $TARGET -p hello --lib --crate-type cdylib
  SO="target/$TARGET/release/libhello.so"
else
  # Cargo builds examples only as programs: wrap this one in a library crate of its own
  # (the example as a module), sharing this checkout's target folder and lock file.
  ROOT="$PWD"
  CRATE="target/android/crates/$EXAMPLE"
  mkdir -p "$CRATE"
  feats=""; for f in ${=FEATURES}; do feats+="\"$f\", "; done
  cat > "$CRATE/Cargo.toml" <<EOF
[package]
name = "$EXAMPLE"
version = "0.1.0"
edition = "2021"
publish = false

[lib]
crate-type = ["cdylib"]
path = "lib.rs"

[dependencies]
palmkiln = { path = "$ROOT/crates/palmkiln", features = [${feats%, }] }

[workspace]

[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1
panic = "abort"
debug = "line-tables-only"
EOF
  printf '#[path = "%s/crates/palmkiln/examples/%s.rs"]\nmod example;\n' "$ROOT" "$EXAMPLE" > "$CRATE/lib.rs"
  [[ -f "$CRATE/Cargo.lock" ]] || cp Cargo.lock "$CRATE/Cargo.lock"
  cargo build --release --target $TARGET --manifest-path "$CRATE/Cargo.toml" --target-dir target
  SO="target/$TARGET/release/lib$EXAMPLE.so"
fi

rm -rf "$STAGE" && mkdir -p "$STAGE/lib/arm64-v8a"
"$NDK_BIN/llvm-strip" --strip-debug -o "$STAGE/lib/arm64-v8a/lib$EXAMPLE.so" "$SO"
cat > "$STAGE/AndroidManifest.xml" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="$PKG" android:versionCode="1" android:versionName="0.1.0">
  <uses-sdk android:minSdkVersion="$ANDROID_API" android:targetSdkVersion="35"/>
  <uses-feature android:name="android.hardware.vulkan.level" android:version="0" android:required="true"/>
  <uses-permission android:name="android.permission.INTERNET"/>
  <uses-permission android:name="android.permission.VIBRATE"/>
  <application android:label="$LABEL" android:hasCode="false" android:debuggable="true" android:extractNativeLibs="false" android:appCategory="game" android:isGame="true">
    <activity android:name="android.app.NativeActivity" android:exported="true" android:launchMode="singleTask"
        android:theme="@android:style/Theme.NoTitleBar.Fullscreen" android:screenOrientation="sensorLandscape"
        android:configChanges="orientation|screenSize|screenLayout|smallestScreenSize|keyboard|keyboardHidden|navigation|uiMode|density|layoutDirection|fontScale">
      <meta-data android:name="android.app.lib_name" android:value="$EXAMPLE"/>
      <intent-filter>
        <action android:name="android.intent.action.MAIN"/>
        <category android:name="android.intent.category.LAUNCHER"/>
      </intent-filter>
    </activity>
  </application>
</manifest>
EOF

# Assets: a copy with an index (path, size, mtime) that the host copies out once per install.
ASSET_ARGS=()
if [[ -n "${ASSETS:-}" ]]; then
  mkdir -p "$STAGE/assets" && cp -R "${ASSETS%/}/." "$STAGE/assets/"
  (cd "$STAGE/assets" && find . -type f ! -name palmkiln-assets.txt | sed 's|^\./||' | sort | while read -r f; do
     printf '%s\t%s\t%s\n' "$f" "$(stat -f %z "$f")" "$(stat -f %m "$f")"; done > palmkiln-assets.txt)
  ASSET_ARGS=(-A "$STAGE/assets")
fi

aapt2 link -o "$STAGE/unsigned.apk" --manifest "$STAGE/AndroidManifest.xml" -I "$SDK_PLATFORM/android.jar" ${ASSET_ARGS[@]+"${ASSET_ARGS[@]}"}
(cd "$STAGE" && zip -q -0 -r unsigned.apk lib)
zipalign -f -P 16 4 "$STAGE/unsigned.apk" "$STAGE/aligned.apk"
KS="$HOME/.android/debug.keystore"
if [[ ! -f "$KS" ]]; then
  mkdir -p "${KS:h}"
  keytool -genkeypair -keystore "$KS" -storepass android -keypass android -alias androiddebugkey \
    -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Android Debug,O=Android,C=US" >/dev/null
fi
apksigner sign --ks "$KS" --ks-pass pass:android --key-pass pass:android --out "$STAGE/$EXAMPLE.apk" "$STAGE/aligned.apk"
echo "[android] $STAGE/$EXAMPLE.apk ($(du -h "$STAGE/$EXAMPLE.apk" | cut -f1))"
adb install -r "$STAGE/$EXAMPLE.apk" >/dev/null
[[ -n "${NO_RUN:-}" ]] && exit 0

# Flags for this launch.
EXT="/sdcard/Android/data/$PKG/files"
FLAGS="$STAGE/palmkiln.env"
: > "$FLAGS"
# An input script on the Mac goes to the phone with the flags.
INPUT_FILE=""
if [[ -n "${PK_INPUT:-}" && "$PK_INPUT" != "-" && -f "$PK_INPUT" ]]; then
  INPUT_FILE="$PK_INPUT"
  PK_INPUT="${PK_INPUT:t}"
fi
for v in ${(k)parameters[(I)PK_*]} ${=PASS:-WAVES PER_WAVE COUNT GROUP}; do
  [[ -n "${(P)v-}" ]] && print -r -- "$v=${(P)v}" >> "$FLAGS"
done
adb shell am force-stop "$PKG"
adb shell mkdir -p "$EXT"
[[ -s "$FLAGS" ]] && adb push "$FLAGS" "$EXT/palmkiln.env" >/dev/null
[[ -n "$INPUT_FILE" ]] && adb push "$INPUT_FILE" "$EXT/${INPUT_FILE:t}" >/dev/null
adb logcat -c
adb shell am start -n "$PKG/android.app.NativeActivity" >/dev/null
echo "[android] started $PKG"

if [[ -z "${PK_CAPTURE:-}" && -z "${PK_BENCH:-}" ]]; then
  echo "[android] running; logs: adb logcat -s palmkiln"
  exit 0
fi
# Wait for the app to exit (captures and benchmarks end the process).
sleep 2
deadline=$(( SECONDS + ${TIMEOUT:-180} ))
while adb shell pidof "$PKG" >/dev/null 2>&1; do
  if (( SECONDS > deadline )); then
    echo "[android] timed out; stopping $PKG"
    adb shell am force-stop "$PKG"
    break
  fi
  sleep 1
done
adb logcat -d -v raw -s 'palmkiln:*' | grep -v '^--------- beginning of' || true
mkdir -p "$OUT"
for f in "${PK_CAPTURE:-}" "${PK_DUMP:-}"; do
  [[ -z "$f" ]] && continue
  stem="${f:t:r}"
  for remote in $(adb shell "ls $EXT/ 2>/dev/null" | tr -d '\r' | grep -E "^${stem}(-[0-9]+)?\.(png|json)\$" || true); do
    adb pull "$EXT/$remote" "$OUT/$remote" >/dev/null && echo "[android] $OUT/$remote"
  done
done
