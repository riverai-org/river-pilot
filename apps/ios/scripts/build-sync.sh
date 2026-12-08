#!/usr/bin/env bash
# Builds what the RiverPilotSync package is made of from the `river-pilot-mobile-ffi`
# crate: `RiverPilotSync/Artifacts/RiverPilotMobileFFI.xcframework` (macOS, iOS and the
# iOS simulator, arm64) and the generated `RiverPilotSync/Sources/RiverPilotSync/`.
# Neither is checked in; run this before building or testing the package.
set -euo pipefail

cd "$(dirname "$0")/.."
ios="$PWD"
root="${RIVER_PILOT_CARGO_ROOT:-$(git rev-parse --show-toplevel)}"
cd "$root"

# MACOSX_DEPLOYMENT_TARGET reaches the host's proc-macros too. From 12.0 up
# they link with chained fixups, which the release profile's strip
# (rust-objcopy) leaves unloadable on macOS 27 ("mis-aligned LINKEDIT string
# pool"), so the macOS slice targets 11.0, Rust's default for it and below the
# package's 14. Unset, the bundled SQLite would build for the SDK's version.
export MACOSX_DEPLOYMENT_TARGET=11.0
export IPHONEOS_DEPLOYMENT_TARGET=17.0

targets=(aarch64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim)
# A build for release sets RIVER_PILOT_SYNC_PROFILE=mobile-release (Cargo.toml):
# smaller, and much slower to link. Tests and development keep `release`.
profile="${RIVER_PILOT_SYNC_PROFILE:-release}"
target_dir="$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
library=libriver_pilot_mobile_ffi.a

rustup target add "${targets[@]}"
for target in "${targets[@]}"; do
    echo "==> river-pilot-mobile-ffi for $target"
    cargo rustc -p river-pilot-mobile-ffi --lib --profile "$profile" --target "$target" -- --print native-static-libs
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

echo "==> generating the Swift binding"
cargo run -p river-pilot-sync-bindgen -- generate \
    --library "$target_dir/aarch64-apple-darwin/$profile/$library" \
    --language swift --out-dir "$work/generated"

# A module map in a directory named for its module does not collide with
# another static xcframework's.
headers="$work/headers/river_pilot_mobile_ffiFFI"
mkdir -p "$headers"
cp "$work/generated/river_pilot_mobile_ffiFFI.h" "$headers/"
cp "$work/generated/river_pilot_mobile_ffiFFI.modulemap" "$headers/module.modulemap"

xcframework="$ios/RiverPilotSync/Artifacts/RiverPilotMobileFFI.xcframework"
rm -rf "$xcframework" "$ios/RiverPilotSync/Sources/RiverPilotSync"
mkdir -p "$ios/RiverPilotSync/Artifacts" "$ios/RiverPilotSync/Sources/RiverPilotSync"
slices=()
for target in "${targets[@]}"; do
    slices+=(-library "$target_dir/$target/$profile/$library" -headers "$work/headers")
done
echo "==> assembling $xcframework"
xcodebuild -create-xcframework "${slices[@]}" -output "$xcframework"
cp "$work/generated/river_pilot_mobile_ffi.swift" "$ios/RiverPilotSync/Sources/RiverPilotSync/"
