#!/bin/zsh
# Build an example for the iOS Simulator, install and launch it (no Xcode project needed).
#   scripts/ios_sim.sh [device-name] [--debug]
# EXAMPLE=hello (default) picks the crate under examples/, or an example of the palmkiln
# crate (crates/palmkiln/examples/, e.g. EXAMPLE=scene3d) built with FEATURES (default
# "3d gltf") and hello's Info.plist. Every PK_* variable in the
# environment is forwarded to the app (PK_CAPTURE, PK_MUTE, ...).
# PK_CONSOLE=1 attaches the app's stdout (blocks until the app exits).
set -euo pipefail
cd "${0:A:h}/.."
DEVICE="${1:-iPhone 17}"
PROFILE=release; FLAG=--release
[[ "${2:-}" == "--debug" ]] && { PROFILE=debug; FLAG=; }
EX="${EXAMPLE:-hello}"
TARGET=aarch64-apple-ios-sim
BUNDLE_ID="com.palmkiln.$EX"

export IPHONEOS_DEPLOYMENT_TARGET=16.0
if [[ -d "examples/$EX" ]]; then
  cargo build $FLAG --target $TARGET -p "$EX" --bin "$EX"
  BIN="target/$TARGET/$PROFILE/$EX"; PLIST="examples/$EX/ios/Info.plist"
else
  cargo build $FLAG --target $TARGET -p palmkiln --example "$EX" --features "${FEATURES:-3d gltf}"
  BIN="target/$TARGET/$PROFILE/examples/$EX"; PLIST="examples/hello/ios/Info.plist"
fi

APP="build/sim/$EX.app"
rm -rf "$APP"; mkdir -p "$APP"
cp "$BIN" "$APP/$EX"
sed -e "s/\$(PRODUCT_BUNDLE_IDENTIFIER)/$BUNDLE_ID/" -e "s/\$(EXECUTABLE_NAME)/$EX/" -e "s/\$(MARKETING_VERSION)/0.1.0/" -e "s/\$(CURRENT_PROJECT_VERSION)/1/" "$PLIST" > "$APP/Info.plist"
plutil -insert CFBundleSupportedPlatforms -json '["iPhoneSimulator"]' "$APP/Info.plist"
plutil -insert UIDeviceFamily -json '[1,2]' "$APP/Info.plist"   # what TARGETED_DEVICE_FAMILY "1,2" adds in Xcode
codesign --force --sign - --timestamp=none "$APP" >/dev/null

UDID=$(xcrun simctl list devices available -j | python3 -c "
import json,sys
d=json.load(sys.stdin)['devices']
m=[x['udid'] for r in d.values() for x in r if x['name']=='$DEVICE']
print(m[0] if m else '')")
[[ -z "$UDID" ]] && { echo "No simulator named '$DEVICE'"; exit 1; }
xcrun simctl boot "$UDID" 2>/dev/null || true
open -a "$(xcode-select -p)/Applications/Simulator.app" --args -CurrentDeviceUDID "$UDID" 2>/dev/null || true
xcrun simctl bootstatus "$UDID" -b >/dev/null
xcrun simctl terminate "$UDID" "$BUNDLE_ID" 2>/dev/null || true
xcrun simctl install "$UDID" "$APP"
# Forward PK_* flags to the app.
for v in ${(k)parameters[(I)PK_*]}; do export "SIMCTL_CHILD_$v=${(P)v}"; done
xcrun simctl launch ${PK_CONSOLE:+--console-pty} "$UDID" "$BUNDLE_ID"
echo "Launched $EX on $DEVICE ($UDID)"
