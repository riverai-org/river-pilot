#!/usr/bin/env bash
# Builds River Pilot's Linux release assets and the daemons a Mac app uploads over
# ssh, from any host with Rust, cargo-zigbuild and Zig, and Node for the
# notices (docs/building.md):
#
#   <out>/river-pilot-daemon-linux-aarch64.tar.gz   river-pilot-daemon, build-id and
#                                             THIRD-PARTY-NOTICES.txt
#   <out>/river-pilot-daemon-linux-x86_64.tar.gz    same, for linux-x86_64
#   <out>/river-pilot-installer-linux-aarch64
#   <out>/river-pilot-installer-linux-x86_64
#   <out>/daemon/linux-aarch64/river-pilot-daemon   the app's bundled daemons
#                                             (each binary embeds the
#                                             notices, as `licenses` prints)
#   <out>/daemon/linux-x86_64/river-pilot-daemon
#   <out>/THIRD-PARTY-NOTICES.txt             the licenses of what every
#                                             build ships, which the app and
#                                             the Linux desktop bundle too
#
# Usage: scripts/build-linux-assets.sh <out-dir>
# Reads RIVER_PILOT_BUILD_ID (scripts/build-metadata.py), or computes it for HEAD.
set -euo pipefail

out=${1:?Usage: build-linux-assets.sh <out-dir>}
cd "$(dirname "$0")/.."
mkdir -p "$out"
out=$(cd "$out" && pwd)

if [ -z "${RIVER_PILOT_BUILD_ID:-}" ] || [ -z "${RIVER_PILOT_BUILD_TIMESTAMP:-}" ]; then
  metadata=$(python3 scripts/build-metadata.py --channel "${RIVER_PILOT_CHANNEL:-release}")
  if [ -z "${RIVER_PILOT_BUILD_ID:-}" ]; then
    RIVER_PILOT_BUILD_ID=$(python3 -c 'import json, sys; print(json.loads(sys.argv[1])["build_id"])' "$metadata")
  fi
  if [ -z "${RIVER_PILOT_BUILD_TIMESTAMP:-}" ]; then
    RIVER_PILOT_BUILD_TIMESTAMP=$(python3 -c 'import json, sys; print(json.loads(sys.argv[1])["build_timestamp"])' "$metadata")
  fi
fi
case "$RIVER_PILOT_BUILD_TIMESTAMP" in
  ''|0*|*[!0-9]*) echo "Invalid RIVER_PILOT_BUILD_TIMESTAMP: $RIVER_PILOT_BUILD_TIMESTAMP" >&2; exit 1 ;;
esac
# cargo-zigbuild with Zig on PATH, or both through uv (docs/building.md).
zigbuild() {
  if command -v cargo-zigbuild > /dev/null && command -v zig > /dev/null; then
    cargo zigbuild "$@"
  elif command -v uv > /dev/null; then
    uv tool run --from cargo-zigbuild==0.23.4 --with ziglang==0.16.0 cargo-zigbuild zigbuild "$@"
  else
    echo "Cross-building needs cargo-zigbuild and Zig on PATH, or uv (docs/building.md)" >&2
    exit 1
  fi
}

target=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
# Before the long builds, so a dependency whose license the notices cannot
# cover fails at once. The notices read the frontend's packages too. The
# binaries embed them (crates/installer/build.rs): the installer and a
# daemon `river-pilot daemon install` uploads travel alone.
pnpm=(npx --yes "$(node -p 'require("./apps/desktop/package.json").packageManager')")
(cd apps/desktop && "${pnpm[@]}" install --frozen-lockfile)
python3 scripts/third-party-notices.py "$out/THIRD-PARTY-NOTICES.txt"
export RIVER_PILOT_THIRD_PARTY_NOTICES="$out/THIRD-PARTY-NOTICES.txt"
# glibc 2.31 keeps the binaries running on Ubuntu 20.04 and newer.
rustup target add aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu
zigbuild --release --locked -p river-pilot-daemon -p river-pilot-installer --target aarch64-unknown-linux-gnu.2.31
zigbuild --release --locked -p river-pilot-daemon -p river-pilot-installer --target x86_64-unknown-linux-gnu.2.31

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

for spec in aarch64:aarch64-unknown-linux-gnu x86_64:x86_64-unknown-linux-gnu; do
  arch=${spec%%:*}
  triple=${spec#*:}
  mkdir -p "$out/daemon/linux-$arch"
  install -m 0755 "$target/$triple/release/river-pilot-daemon" "$out/daemon/linux-$arch/river-pilot-daemon"
  install -m 0755 "$target/$triple/release/river-pilot-installer" "$out/river-pilot-installer-linux-$arch"

  pkg="$stage/linux-$arch"
  mkdir -p "$pkg"
  install -m 0755 "$target/$triple/release/river-pilot-daemon" "$pkg/river-pilot-daemon"
  printf '%s\n' "$RIVER_PILOT_BUILD_ID" > "$pkg/build-id"
  printf '%s\n' "$RIVER_PILOT_BUILD_TIMESTAMP" > "$pkg/build-timestamp"
  install -m 0644 "$out/THIRD-PARTY-NOTICES.txt" "$pkg/THIRD-PARTY-NOTICES.txt"
  tar -czf "$out/river-pilot-daemon-linux-$arch.tar.gz" -C "$pkg" river-pilot-daemon build-id build-timestamp THIRD-PARTY-NOTICES.txt
  [ "$(tar -tzf "$out/river-pilot-daemon-linux-$arch.tar.gz" | LC_ALL=C sort | paste -sd ' ' -)" = "THIRD-PARTY-NOTICES.txt build-id build-timestamp river-pilot-daemon" ]
done

for file in "$out/daemon/linux-aarch64/river-pilot-daemon" "$out/river-pilot-installer-linux-aarch64"; do
  file -b "$file" | grep -q '^ELF 64-bit LSB .* ARM aarch64' || { echo "$file is not a linux-aarch64 executable" >&2; exit 1; }
done
for file in "$out/daemon/linux-x86_64/river-pilot-daemon" "$out/river-pilot-installer-linux-x86_64"; do
  file -b "$file" | grep -q '^ELF 64-bit LSB .* x86-64' || { echo "$file is not a linux-x86_64 executable" >&2; exit 1; }
done
for file in \
  "$out/daemon/linux-aarch64/river-pilot-daemon" \
  "$out/daemon/linux-x86_64/river-pilot-daemon" \
  "$out/river-pilot-installer-linux-aarch64" \
  "$out/river-pilot-installer-linux-x86_64"; do
  grep -aqF 'THIRD-PARTY SOFTWARE IN THIS BUILD' "$file" || { echo "$file embeds no third-party notices" >&2; exit 1; }
done
echo "Built the Linux assets of $RIVER_PILOT_BUILD_ID in $out"
