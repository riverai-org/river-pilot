#!/usr/bin/env bash
# Builds the release River Pilot.app on an Apple silicon Mac, unsigned, laid out as
# scripts/release.sh signs it, and the Linux release assets beside it:
#
#   <out>/River Pilot.app   with the Linux daemons and THIRD-PARTY-NOTICES.txt
#                     in Contents/Resources
#   <out>/linux/...   (scripts/build-linux-assets.sh)
#
# Usage: scripts/build-macos-app.sh [--linux-assets <dir>] <out-dir>
# Needs Xcode 26 or newer, Rust (rust-toolchain.toml), Node with
# corepack or npx, cargo-zigbuild and Zig (docs/building.md). Reads
# RIVER_PILOT_BUILD_ID, RIVER_PILOT_VERSION and RIVER_PILOT_BUNDLE_VERSION
# (scripts/build-metadata.py), or computes them for HEAD. With
# --linux-assets <dir>, reuses the Linux daemons and notices already built
# in <dir> rather than running scripts/build-linux-assets.sh again.
set -euo pipefail

linux_assets=''
while [ $# -gt 0 ]; do
  case "$1" in
    --linux-assets)
      [ $# -ge 2 ] || { echo "Usage: build-macos-app.sh [--linux-assets <dir>] <out-dir>" >&2; exit 1; }
      linux_assets=$2
      shift 2
      ;;
    -*)
      echo "build-macos-app.sh: unknown option $1" >&2
      exit 64
      ;;
    *)
      break
      ;;
  esac
done
[ $# -eq 1 ] || { echo "Usage: build-macos-app.sh [--linux-assets <dir>] <out-dir>" >&2; exit 1; }
out=$1
cd "$(dirname "$0")/.."
root=$PWD
mkdir -p "$out"
out=$(cd "$out" && pwd)
[ "$(uname -s)-$(uname -m)" = Darwin-arm64 ] || { echo "River Pilot.app builds on an Apple silicon Mac" >&2; exit 1; }

channel=${RIVER_PILOT_CHANNEL:-release}
case "$channel" in release|main) ;; *) echo "Invalid RIVER_PILOT_CHANNEL: $channel" >&2; exit 1 ;; esac

if [ -z "${RIVER_PILOT_BUILD_ID:-}" ]; then
  metadata=$(python3 scripts/build-metadata.py --channel "$channel")
  read_field() { python3 -c "import json, sys; print(json.loads(sys.argv[1])[sys.argv[2]])" "$metadata" "$1"; }
  RIVER_PILOT_BUILD_ID=$(read_field build_id)
  RIVER_PILOT_VERSION=$(read_field version)
  RIVER_PILOT_BUNDLE_VERSION=$(read_field bundle_version)
  RIVER_PILOT_BUILD_TIMESTAMP=$(read_field build_timestamp)
fi
if [ -z "${RIVER_PILOT_BUILD_TIMESTAMP:-}" ]; then
  RIVER_PILOT_BUILD_TIMESTAMP=$(python3 scripts/build-metadata.py --channel "$channel" \
    | python3 -c 'import json, sys; print(json.load(sys.stdin)["build_timestamp"])')
fi
: "${RIVER_PILOT_VERSION:?Missing RIVER_PILOT_VERSION}"
: "${RIVER_PILOT_BUNDLE_VERSION:?Missing RIVER_PILOT_BUNDLE_VERSION}"
: "${RIVER_PILOT_BUILD_TIMESTAMP:?Missing RIVER_PILOT_BUILD_TIMESTAMP}"
case "$RIVER_PILOT_BUILD_TIMESTAMP" in
  ''|0*|*[!0-9]*) echo "Invalid RIVER_PILOT_BUILD_TIMESTAMP: $RIVER_PILOT_BUILD_TIMESTAMP" >&2; exit 1 ;;
esac
expected_version="0.0.0+$RIVER_PILOT_BUILD_ID"
if [ "$channel" = main ]; then
  expected_version="$expected_version.main"
fi
[ "$RIVER_PILOT_VERSION" = "$expected_version" ] || {
  echo "RIVER_PILOT_VERSION ($RIVER_PILOT_VERSION) does not match RIVER_PILOT_CHANNEL ($channel) and RIVER_PILOT_BUILD_ID ($RIVER_PILOT_BUILD_ID)" >&2
  exit 1
}
export RIVER_PILOT_BUILD_ID RIVER_PILOT_VERSION RIVER_PILOT_BUNDLE_VERSION RIVER_PILOT_BUILD_TIMESTAMP

if [ -n "$linux_assets" ]; then
  linux_assets=$(cd "$linux_assets" && pwd)
  [ -s "$linux_assets/THIRD-PARTY-NOTICES.txt" ] || { echo "Missing $linux_assets/THIRD-PARTY-NOTICES.txt" >&2; exit 1; }
  for platform in linux-aarch64 linux-x86_64; do
    [ -x "$linux_assets/daemon/$platform/river-pilot-daemon" ] || { echo "Missing $linux_assets/daemon/$platform/river-pilot-daemon" >&2; exit 1; }
  done
else
  linux_assets="$out/linux"
  scripts/build-linux-assets.sh "$linux_assets"
fi
# The notices that script wrote, which the app's binaries embed too
# (crates/installer/build.rs).
export RIVER_PILOT_THIRD_PARTY_NOTICES="$linux_assets/THIRD-PARTY-NOTICES.txt"
cargo build --release --locked -p river-pilot-installer

target=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
pnpm=(npx --yes "$(node -p 'require("./apps/desktop/package.json").packageManager')")
config=$(python3 - "$RIVER_PILOT_VERSION" "$linux_assets/daemon/" <<'PY'
import json, sys
version, daemons = sys.argv[1:]
print(json.dumps({
    "version": version,
    "identifier": "ai.river.pilot",
    "bundle": {
        "icon": ["icons/32x32.png", "icons/128x128.png", "icons/128x128@2x.png", "icons/icon.icns", "icons/icon.ico"],
        "resources": {daemons: "daemon/"},
    },
}))
PY
)
(
  cd apps/desktop
  "${pnpm[@]}" install --frozen-lockfile
  "${pnpm[@]}" run build
  "${pnpm[@]}" exec tauri build --bundles app --config "$config"
)

app="$target/release/bundle/macos/River Pilot.app"
[ -d "$app" ] || { echo "tauri build produced no $app" >&2; exit 1; }
sed -e "s/@RIVER_PILOT_BUILD_ID@/$RIVER_PILOT_BUILD_ID/" \
  -e "s/@RIVER_PILOT_BUILD_TIMESTAMP@/$RIVER_PILOT_BUILD_TIMESTAMP/" \
  -e "s/@RIVER_PILOT_BUNDLE_VERSION@/$RIVER_PILOT_BUNDLE_VERSION/" \
  -e "s/@RIVER_PILOT_VERSION@/$RIVER_PILOT_VERSION/" \
  apps/desktop/src-tauri/Info.plist.tpl > "$app/Contents/Info.plist"
cp apps/desktop/src-tauri/icons/icon.icns "$app/Contents/Resources/icon.icns"
# Let macOS render the native Liquid Glass layers; retain the ICNS fallback.
xcrun actool "$root/apps/desktop/src-tauri/icons/Pilot.icon" \
  --compile "$app/Contents/Resources" --platform macosx \
  --minimum-deployment-target 14.0 --app-icon Pilot \
  --output-partial-info-plist "$out/icon-info.plist" \
  --output-format human-readable-text
# Where the app's About page reads it (apps/desktop/src-tauri/src/licenses.rs).
install -m 0644 "$linux_assets/THIRD-PARTY-NOTICES.txt" "$app/Contents/Resources/THIRD-PARTY-NOTICES.txt"
install -m 0755 "$target/release/river-pilot-installer" "$app/Contents/MacOS/river-pilot-installer"
for platform in linux-aarch64 linux-x86_64; do
  [ -x "$app/Contents/Resources/daemon/$platform/river-pilot-daemon" ] || { echo "River Pilot.app is missing the $platform daemon" >&2; exit 1; }
done
for file in "$app/Contents/MacOS/river-pilot" "$app/Contents/MacOS/river-pilot-installer"; do
  grep -aqF 'THIRD-PARTY SOFTWARE IN THIS BUILD' "$file" || { echo "$file embeds no third-party notices" >&2; exit 1; }
done
[ "$(plutil -extract RiverPilotBuildID raw -o - "$app/Contents/Info.plist")" = "$RIVER_PILOT_BUILD_ID" ]
[ "$(plutil -extract RiverPilotBuildTimestamp raw -o - "$app/Contents/Info.plist")" = "$RIVER_PILOT_BUILD_TIMESTAMP" ]
[ "$(plutil -extract RiverPilotVersion raw -o - "$app/Contents/Info.plist")" = "$RIVER_PILOT_VERSION" ]
grep -aqF "$RIVER_PILOT_VERSION" "$app/Contents/MacOS/river-pilot" || { echo "$app/Contents/MacOS/river-pilot does not embed $RIVER_PILOT_VERSION" >&2; exit 1; }
if [ "$channel" = release ] && grep -aqF "${RIVER_PILOT_VERSION}.main" "$app/Contents/MacOS/river-pilot"; then
  echo "$app/Contents/MacOS/river-pilot embeds ${RIVER_PILOT_VERSION}.main instead of $RIVER_PILOT_VERSION" >&2
  exit 1
fi

rm -rf "$out/River Pilot.app"
ditto "$app" "$out/River Pilot.app"
echo "Built $out/River Pilot.app ($RIVER_PILOT_BUILD_ID, unsigned) from $root"
