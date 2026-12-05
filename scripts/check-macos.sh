#!/usr/bin/env bash
# Lints every crate and target of the workspace for macOS (aarch64-apple-darwin)
# from any host, Linux included, so a change that only macOS fails to compile
# or lint is caught where no Mac runs. CI runs it on every pull request
# ("macOS check" in .github/workflows/river-pilot.yml).
#
#   scripts/check-macos.sh [extra clippy arguments]
#
# Off a Mac, cargo-zigbuild compiles the dependencies' C for macOS with Zig,
# which bundles the macOS libc headers. Objective-C needs Apple's SDK, which
# is not used off a Mac, so DOCS_RS=1 makes the crates that compile it skip
# it, as they do on docs.rs (mac-notification-sys, objc2-exception-helper).
# Nothing is linked, so nothing needs those objects. It checks that the code
# compiles and lints for macOS; it runs no tests. On a Mac it is plain
# `cargo clippy`.
#
# Needs cargo-zigbuild and Zig on PATH, or uv, through which it runs the
# versions build-linux-assets.sh pins (docs/building.md).
set -euo pipefail

cd "$(dirname "$0")/.."

target=aarch64-apple-darwin
# A build offers a vendor sign-in only when RIVER_PILOT_PROVIDER_SIGNIN names it
# (crates/core/build_settings.rs); lint the code behind it, as the Linux
# checks do. Set it to override.
export RIVER_PILOT_PROVIDER_SIGNIN="${RIVER_PILOT_PROVIDER_SIGNIN-openai}"
args=(--locked --workspace --all-targets --all-features --target "$target" "$@" -- -D warnings)

rustup target add "$target" > /dev/null

if [ "$(uname -s)" = Darwin ]; then
  exec cargo clippy "${args[@]}"
fi

export DOCS_RS=1
if command -v cargo-zigbuild > /dev/null && command -v zig > /dev/null; then
  exec cargo-zigbuild clippy "${args[@]}"
elif command -v uv > /dev/null; then
  exec uv tool run --from cargo-zigbuild==0.23.4 --with ziglang==0.16.0 cargo-zigbuild clippy "${args[@]}"
else
  echo "Checking for macOS off a Mac needs cargo-zigbuild and Zig on PATH, or uv (docs/building.md)" >&2
  exit 1
fi
