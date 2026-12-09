#!/usr/bin/env bash
# Packages a Linux desktop bundle: a `River Pilot` directory holding the window
# (`river-pilot`), its installer, the daemon builds `river-pilot daemon install` uploads,
# the icon, THIRD-PARTY-NOTICES.txt (scripts/third-party-notices.py), and
# `bundle.json`, which records what the bundle is under the keys a macOS
# Info.plist uses. river-pilot-installer unpacks it beside the installed app and
# swaps it in.
#
#   linux-bundle.sh --river-pilot BIN --installer BIN --version V --notices FILE
#                   --out FILE.tar.gz [--daemons DIR] [--icon PNG]
#
# It runs on macOS too, where the release job assembles both architectures;
# a Linux host proves the window loads first when it can run the binary.
set -euo pipefail

daemons='' icon='' build_timestamp="${RIVER_PILOT_BUILD_TIMESTAMP:-}"
while [ $# -gt 0 ]; do
  case "$1" in
    --river-pilot) river_pilot=$2 ;;
    --installer) installer=$2 ;;
    --version) version=$2 ;;
    --notices) notices=$2 ;;
    --out) out=$2 ;;
    --daemons) daemons=$2 ;;
    --icon) icon=$2 ;;
    --build-timestamp) build_timestamp=$2 ;;
    *) echo "linux-bundle.sh: unknown argument $1" >&2; exit 64 ;;
  esac
  shift 2
done
: "${river_pilot:?--river-pilot is required}" "${installer:?--installer is required}"
: "${version:?--version is required}" "${out:?--out is required}"
: "${notices:?--notices is required}"
[ -s "$notices" ] || { echo "linux-bundle.sh: the notices file $notices is empty or missing" >&2; exit 1; }

# 0.0.0+YYMMDD-COMMIT8, with .main on the main channel, as
# scripts/build-metadata.py writes it.
build_id=$(printf '%s\n' "$version" | sed -nE 's/^[0-9]+\.[0-9]+\.[0-9]+\+([0-9]{6}-[0-9a-f]{8})(\.main)?$/\1/p')
[ -n "$build_id" ] || { echo "linux-bundle.sh: $version is not a published River Pilot version" >&2; exit 1; }

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
bundle="$stage/River Pilot"
mkdir "$bundle"
install -m 0755 "$river_pilot" "$bundle/river-pilot"
install -m 0755 "$installer" "$bundle/river-pilot-installer"
if [ -n "$icon" ]; then install -m 0644 "$icon" "$bundle/icon.png"; fi
# Beside the window, where its About page reads it.
install -m 0644 "$notices" "$bundle/THIRD-PARTY-NOTICES.txt"
if [ -n "$daemons" ]; then
  for platform in linux-aarch64 linux-x86_64; do
    [ -x "$daemons/$platform/river-pilot-daemon" ] || { echo "linux-bundle.sh: $daemons has no $platform/river-pilot-daemon" >&2; exit 1; }
    mkdir -p "$bundle/daemon/$platform"
    install -m 0755 "$daemons/$platform/river-pilot-daemon" "$bundle/daemon/$platform/river-pilot-daemon"
  done
fi
if [ -n "$build_timestamp" ]; then
  case "$build_timestamp" in
    0*|*[!0-9]*) echo "linux-bundle.sh: invalid build timestamp $build_timestamp" >&2; exit 1 ;;
  esac
fi
jq -n --arg id "$build_id" --arg version "$version" --arg ts "$build_timestamp" \
  '{CFBundleIdentifier: "ai.river.pilot", RiverPilotBuildID: $id, RiverPilotVersion: $version, RiverPilotCapabilities: ["bg_verify_sweep", "migration_recovery", "river_pilot_events"]} + (if $ts != "" then {RiverPilotBuildTimestamp: $ts} else {} end)' > "$bundle/bundle.json"
if [ "$(uname -s)" = Linux ] && file -b "$bundle/river-pilot" | grep -q "$(uname -m | sed 's/_/-/')"; then
  "$bundle/river-pilot" --river-pilot-launch-check
fi
tar -czf "$out" -C "$stage" "River Pilot"
[ "$(tar -tzf "$out" | cut -d/ -f1 | sort -u)" = "River Pilot" ] || { echo "linux-bundle.sh: $out holds more than River Pilot/" >&2; exit 1; }
echo "Packaged River Pilot $build_id in $out"
