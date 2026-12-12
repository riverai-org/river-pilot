#!/usr/bin/env bash
# Builds (or verifies with --check) the deterministic raw Dalvik bytecode file
# crates/core/src/simulator/android/helper/river-pilot-a11y.dex from clean-room
# Java sources and minimal framework stubs. Never produces a .jar in the repo.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
PILOT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd -P)"
HELPER_DIR="$PILOT_ROOT/crates/core/src/simulator/android/helper"
DEST_DEX="$HELPER_DIR/river-pilot-a11y.dex"

MODE="${1:-build}"
if [ "$MODE" != "build" ] && [ "$MODE" != "--check" ]; then
  echo "Usage: $0 [--check]" >&2
  exit 2
fi

SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-"$HOME/Library/Android/sdk"}}"
if [ ! -d "$SDK" ] && [ -d "$HOME/Android/Sdk" ]; then
  SDK="$HOME/Android/Sdk"
fi
if [ ! -d "$SDK/build-tools" ]; then
  echo "Android SDK build-tools not found under $SDK" >&2
  exit 1
fi
TOOLS_VER="${ANDROID_BUILD_TOOLS_VERSION:-$(find "$SDK/build-tools" -mindepth 1 -maxdepth 1 -exec basename {} \; | sort -V | tail -n 1)}"
D8="$SDK/build-tools/$TOOLS_VER/d8"
PLATFORM_VER="${ANDROID_PLATFORM:-$(find "$SDK/platforms" -mindepth 1 -maxdepth 1 -exec basename {} \; | sort -V | tail -n 1)}"
BOOT_JAR="$SDK/platforms/$PLATFORM_VER/android.jar"

if [ -z "${JAVA_HOME:-}" ] && [ -d '/Applications/Android Studio.app/Contents/jbr/Contents/Home' ]; then
  export JAVA_HOME='/Applications/Android Studio.app/Contents/jbr/Contents/Home'
  export PATH="$JAVA_HOME/bin:$PATH"
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/river-pilot-a11y-dex.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$WORK/stubs" "$WORK/classes" "$WORK/dex"

STUB_SRCS=()
while IFS= read -r f; do
  STUB_SRCS+=("$f")
done < <(find "$HELPER_DIR/stubs" -name '*.java' | LC_ALL=C sort)

HELPER_SRCS=()
while IFS= read -r f; do
  HELPER_SRCS+=("$f")
done < <(find "$HELPER_DIR/src" -name '*.java' | LC_ALL=C sort)

javac --release 8 -Xlint:-options -g:none -encoding UTF-8 -d "$WORK/stubs" "${STUB_SRCS[@]}"
javac --release 8 -Xlint:-options -g:none -encoding UTF-8 -classpath "$WORK/stubs" -d "$WORK/classes" "${HELPER_SRCS[@]}"

# Confirm SDK_INT and prefetch flags are resolved dynamically at runtime rather than constant-folded.
READER_DISASM="$(javap -p -c -classpath "$WORK/classes" ai.river.pilot.simulator.a11y.A11yReader)"
if ! grep -q 'SDK_INT' <<<"$READER_DISASM"; then
  echo "error: Build.VERSION.SDK_INT was constant-folded instead of read dynamically" >&2
  exit 1
fi
if ! grep -q 'FLAG_PREFETCH_DESCENDANTS_DEPTH_FIRST' <<<"$READER_DISASM"; then
  echo "error: AccessibilityNodeInfo prefetch flags were constant-folded instead of read dynamically" >&2
  exit 1
fi

CLASS_FILES=()
while IFS= read -r f; do
  CLASS_FILES+=("$f")
done < <(find "$WORK/classes" -name '*.class' | LC_ALL=C sort)

LIB_ARGS=(--lib "$WORK/stubs")
if [ -f "$BOOT_JAR" ]; then
  LIB_ARGS=(--lib "$BOOT_JAR")
fi

"$D8" --min-api 26 --release "${LIB_ARGS[@]}" --output "$WORK/dex" "${CLASS_FILES[@]}"

BUILT_DEX="$WORK/dex/classes.dex"
if [ ! -s "$BUILT_DEX" ]; then
  echo "error: d8 produced no classes.dex" >&2
  exit 1
fi

if [ "$MODE" = "--check" ]; then
  if [ ! -f "$DEST_DEX" ]; then
    echo "error: $DEST_DEX is missing; run $0 first" >&2
    exit 1
  fi
  if ! cmp -s "$BUILT_DEX" "$DEST_DEX"; then
    echo "error: $DEST_DEX differs from freshly compiled helper sources" >&2
    exit 1
  fi
  echo "ok: $DEST_DEX matches helper sources ($(wc -c < "$DEST_DEX" | tr -d ' ') bytes)"
else
  cp "$BUILT_DEX" "$DEST_DEX"
  chmod 0644 "$DEST_DEX"
  echo "built $DEST_DEX ($(wc -c < "$DEST_DEX" | tr -d ' ') bytes)"
fi
