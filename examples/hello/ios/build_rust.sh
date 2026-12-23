#!/bin/zsh
# Xcode build phase: compile the Rust static library for the active platform.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd "$SRCROOT/../../.."
if [[ "$PLATFORM_NAME" == "iphonesimulator" ]]; then TARGET=aarch64-apple-ios-sim; else TARGET=aarch64-apple-ios; fi
if [[ "$CONFIGURATION" == "Release" ]]; then FLAG=--release; PROFILE=release; else FLAG=; PROFILE=debug; fi
export IPHONEOS_DEPLOYMENT_TARGET=16.0
# Xcode's environment confuses cc-rs/linker detection for host build scripts.
unset SDKROOT LIBRARY_PATH
cargo build $FLAG --target $TARGET -p hello --lib
mkdir -p "$SRCROOT/build/rust"
cp "target/$TARGET/$PROFILE/libhello.a" "$SRCROOT/build/rust/libhello.a"
