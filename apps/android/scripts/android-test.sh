#!/usr/bin/env bash
# default: checks, then apks. Needs no device.
# checks:  kit tests (against River Pilot's native library built for this computer)
#          and Compose journey tests, Android lint, and the scripts' tests. Needs
#          no Android native library, so CI runs it beside the jobs that build one.
# apks:    the release APK, and that it carries its native libraries for the
#          app's ABIs only, 16 KB aligned, and its third-party notices. The debug
#          variant compiles in checks (its unit tests and lint), unpackaged.
# direct:  the kit against real river-pilot-daemons, this checkout's and the latest
#          release's from before Iroh: pairing, Allow, Deny, Cancel, revoke, and
#          the move to Iroh and back. Needs cargo and git.
set -euo pipefail

cd "$(dirname "$0")/.."
. scripts/env.sh
root="$(git rev-parse --show-toplevel)"

# The phone against real river-pilot-daemons: this checkout's, and one from the latest
# release before Iroh (OLDER_DAEMON_REF), each built without debug info into a
# folder of its own and removed after. IrohE2ETest runs each computer in its own
# home under /tmp, phones on loopback only, with no relay and no lookup:
# pairing over Iroh with Allow, Deny and Cancel, a revoke while connected, and a
# phone paired over wss:// before Iroh moving by itself, back on a rollback,
# and again on the next update.
OLDER_DAEMON_REF=release-261128-7f5fd847
direct() (
    local build older
    mkdir -p "$root/target"
    build="$(mktemp -d "$root/target/android-e2e.XXXXXX")"
    trap 'rm -rf "$build"' EXIT
    export CARGO_PROFILE_DEV_DEBUG=false CARGO_INCREMENTAL=0
    echo "==> building river-pilot-daemon"
    (cd "$root" && CARGO_TARGET_DIR="$build/target" cargo build --locked -p river-pilot-daemon --quiet)
    echo "==> building river-pilot-daemon from $OLDER_DAEMON_REF"
    older="$build/older"
    mkdir -p "$older"
    git -C "$root" archive "$OLDER_DAEMON_REF" | tar -x -C "$older"
    (cd "$older" && CARGO_TARGET_DIR="$build/older-target" cargo build --locked -p river-pilot-daemon --quiet)
    echo "==> IrohE2ETest"
    ./gradlew --console=plain :kit:test --rerun --tests 'ai.river.pilot.kit.IrohE2ETest' \
        "-PriverPilot.e2e.daemon=$build/target/debug/river-pilot-daemon" \
        "-PriverPilot.e2e.olderDaemon=$build/older-target/debug/river-pilot-daemon"
)

checks() {
    ./gradlew --console=plain :kit:test :app:testDebugUnitTest :app:lintDebug
    python3 -m unittest discover -s scripts/tests -p 'test_*.py'
}

apks() {
    local args=()
    # The release build's library (mobile-release), built here for each ABI, or in CI the ones its
    # jobs built (RIVER_PILOT_RUST_LIBRARIES, `<abi>/lib….so`); and in CI the Kotlin binding its test job
    # generated (RIVER_PILOT_KOTLIN_BINDING), so this builds no Rust.
    if [ -n "${RIVER_PILOT_RUST_LIBRARIES:-}" ]; then
        args+=("-PriverPilot.rustLibrariesDir=$RIVER_PILOT_RUST_LIBRARIES")
    fi
    if [ -n "${RIVER_PILOT_KOTLIN_BINDING:-}" ]; then
        args+=("-PriverPilot.kotlinBindingDir=$RIVER_PILOT_KOTLIN_BINDING")
    fi
    ./gradlew --console=plain ${args[@]+"${args[@]}"} :app:assembleRelease
    scripts/check-notices.sh app/build/outputs/apk/release/app-release-unsigned.apk
    python3 scripts/check-native-libs.py app/build/outputs/apk/release/app-release-unsigned.apk
    # Minified by R8: what the native library and JNA reach by name kept its name.
    python3 scripts/check-r8-keeps.py app/build/outputs/apk/release/app-release-unsigned.apk \
        app/build/outputs/mapping/release/mapping.txt app/build/outputs/mapping/release/usage.txt
}

case "${1:-default}" in
    default)
        checks
        apks
        ;;
    checks) checks ;;
    apks) apks ;;
    direct) direct ;;
    *)
        echo "usage: $0 [checks|apks|direct]" >&2
        exit 2
        ;;
esac
