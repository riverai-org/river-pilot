#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
root="$(git rev-parse --show-toplevel)"
derived="${RIVER_PILOT_IOS_DERIVED_DATA:-${TMPDIR:-/tmp}/river-pilot-ios-derived}"
tier="${1:-default}"

# An e2e or perf run's folder, named with its pid as its simulator is: the
# fake host's certificate and the ports it chose. Set once the run starts;
# its simulator's udid once it has one.
runs="${TMPDIR:-/tmp}"
run_dir=""
own_udid=""

# The udid of the iPhone simulator the tiers test on, iPhone 17 first; with
# `kind`, its device type and runtime instead, for a simulator of the same kind.
simulator() {
    xcrun simctl list devices available --json | python3 -c '
import json, sys
devices = json.load(sys.stdin)["devices"]
phones = [(r, d) for r, v in devices.items() if "iOS" in r for d in v if d["name"].startswith("iPhone")]
if not phones:
    sys.exit("no iPhone simulator; run `xcodebuild -downloadPlatform iOS`")
preferred = [p for p in phones if p[1]["name"] == "iPhone 17"] or phones
runtime, device = sorted(preferred, key=lambda p: p[0])[-1]
print(device["deviceTypeIdentifier"], runtime) if sys.argv[1:] == ["kind"] else print(device["udid"])
' "$@"
}

# Runs "$@" in the background and waits for it. Bash runs a trap only
# between commands, so a signal would otherwise wait for a long command to
# end; it ends `wait` at once, and cleanup stops the command.
work() {
    "$@" &
    wait $!
}

pause() {
    work sleep "$1"
}

# Starts an e2e or perf run: removes what dead runs left (sweep), then makes
# this run's folder.
start_run() {
    sweep
    run_dir="$runs/river-pilot-e2e-$$"
    rm -rf "$run_dir"
    mkdir -p "$run_dir"
}

# A simulator of the run's own, "River Pilot E2E <pid>", of device type $1 on
# runtime $2, booted. The e2e and perf tiers pair their app there and keep
# the pairing in its keychain, and perf empties the app's caches: nothing a
# simulator someone else uses should go through.
own_simulator() {
    own_udid="$(xcrun simctl create "River Pilot E2E $$" "$1" "$2")"
    echo "==> a simulator of its own: River Pilot E2E $$ ($own_udid), ${1##*.} on ${2##*.}"
    # A new device's first boot migrates its data and starts its system apps.
    work xcrun simctl bootstatus "$own_udid" -b
}

# What e2e and perf runs killed outright (SIGKILL, a power cut) left: each
# simulator named exactly "River Pilot E2E <pid>", and each run folder, whose pid
# no longer runs. A simulator takes everything running inside it with it.
# No process is signalled: what such a run started ends by itself (the fake
# host with the script; xcodebuild and xctrace with their simulator), and
# holds no port the next run needs, since each run's fake host picks its own.
sweep() {
    local dir pid udid
    while read -r pid udid; do
        if [ "$pid" = "$$" ] || ps -p "$pid" >/dev/null 2>&1; then continue; fi
        echo "==> deleting River Pilot E2E $pid ($udid), which a dead run left"
        xcrun simctl shutdown "$udid" >/dev/null 2>&1 || true
        xcrun simctl delete "$udid" >/dev/null 2>&1 ||
            echo "could not delete simulator $udid; remove it with: xcrun simctl delete $udid" >&2
    done < <(xcrun simctl list devices --json | python3 -c '
import json, re, sys
for devices in json.load(sys.stdin)["devices"].values():
    for device in devices:
        made = re.fullmatch(r"River Pilot E2E ([0-9]+)", device["name"])
        if made:
            print(made.group(1), device["udid"])
')
    for dir in "$runs"/river-pilot-e2e-*; do
        pid="${dir##*/river-pilot-e2e-}"
        case "$pid" in '' | *[!0-9]*) continue ;; esac
        if [ "$pid" != "$$" ] && ! ps -p "$pid" >/dev/null 2>&1; then rm -rf "$dir"; fi
    done
}

# Whether process $1 runs, not counting one that has exited but is not yet reaped.
running() {
    local state
    state="$(ps -o stat= -p "$1" 2>/dev/null)" && [ "${state#Z}" = "$state" ]
}

# The exit trap of e2e and perf runs, which INT, TERM and HUP reach through
# `exit`. It ignores them from here on, and a closed output too, so nothing
# cuts it short, and runs every step whatever the one before did:
# - stops the script's own children (xcodebuild, the fake host, xctrace, the
#   freeze sampler): TERM, up to 10 s to end, then KILL for any still
#   running, and reaps them;
# - deletes the run's simulator and removes the run's folder.
# Then it exits with the status the run ended with.
cleanup() {
    local status=$? children pid left
    set +e
    trap '' INT TERM HUP PIPE
    children="$(jobs -p)"
    if [ -n "$children" ]; then
        kill -TERM $children 2>/dev/null
        for _ in $(seq 1 20); do
            left=""
            for pid in $children; do running "$pid" && left="$left $pid"; done
            [ -z "$left" ] && break
            sleep 0.5
        done
        if [ -n "$left" ]; then
            echo "==> killing what did not end on TERM:$left" >&2
            kill -KILL $left 2>/dev/null
        fi
        wait
    fi
    if [ -n "$own_udid" ]; then
        xcrun simctl shutdown "$own_udid" >/dev/null 2>&1
        xcrun simctl delete "$own_udid" >/dev/null 2>&1 ||
            echo "could not delete simulator $own_udid; remove it with: xcrun simctl delete $own_udid" >&2
    fi
    if [ -n "$run_dir" ]; then rm -rf "$run_dir"; fi
    exit "$status"
}

# The pid of River Pilot running on simulator $1, as that simulator's launchd
# lists it; fails when it is not running there.
app_pid() {
    xcrun simctl spawn "$1" launchctl list | awk -v label="UIKitApplication:ai.river.pilot[" '
        index($3, label) == 1 && $1 ~ /^[0-9]+$/ { print $1; found = 1; exit }
        END { exit !found }'
}

# RiverPilotKit depends on the RiverPilotSync package, whose built parts are not checked in.
binding() {
    if [ ! -d RiverPilotSync/Artifacts/RiverPilotMobileFFI.xcframework ]; then
        echo "==> building the RiverPilotSync binding (scripts/build-sync.sh)"
        scripts/build-sync.sh
    fi
}

unit() {
    binding
    echo "==> tier 1: swift test (RiverPilotKit)"
    (cd RiverPilotKit && swift test)
}

sim() {
    local udid
    binding
    udid="$(simulator)"
    echo "==> tier 2: xcodebuild test on simulator $udid"
    xcodebuild test -project RiverPilot.xcodeproj -scheme RiverPilot -configuration Debug \
        -destination "id=$udid" -derivedDataPath "$derived" CODE_SIGNING_ALLOWED=NO -quiet \
        -maximum-concurrent-test-simulator-destinations 1 -parallel-testing-enabled NO
}

sync() {
    local udid
    binding
    echo "==> sync: swift test (RiverPilotSync, the macOS slice)"
    (cd RiverPilotSync && swift test)
    udid="$(simulator)"
    echo "==> sync: xcodebuild test on simulator $udid (the simulator slice)"
    rm -rf "$derived/sync-simulator.xcresult"
    (cd RiverPilotSync && xcodebuild test -scheme RiverPilotSync -destination "id=$udid" \
        -derivedDataPath "$derived/sync-simulator" -resultBundlePath "$derived/sync-simulator.xcresult" -quiet)
    xcrun xcresulttool get test-results summary --path "$derived/sync-simulator.xcresult" | python3 -c '
import json, sys
summary = json.load(sys.stdin)
passed, failed = summary.get("passedTests"), summary.get("failedTests")
print(f"simulator: {passed} tests passed, {failed} failed")
if not passed or failed:
    sys.exit(f"the simulator run did not pass its tests: {json.dumps(summary)[:2000]}")
'
    echo "==> sync: linking the tests for a device (the iOS slice)"
    (cd RiverPilotSync && xcodebuild build-for-testing -scheme RiverPilotSync -destination generic/platform=iOS \
        -derivedDataPath "$derived/sync-device" CODE_SIGNING_ALLOWED=NO -quiet)
    local binary symbols
    binary="$(find "$derived/sync-device/Build/Products" -path '*-iphoneos/*' -type f -name RiverPilotSyncTests | head -1)"
    symbols=0
    if [ -n "$binary" ]; then
        symbols="$(nm -U "$binary" | grep -c uniffi_river_pilot_mobile_ffi_fn || true)"
    fi
    if [ "$symbols" -eq 0 ]; then
        echo "no device test binary with the river-pilot-mobile-ffi library linked in; built products:" >&2
        find "$derived/sync-device/Build/Products" -maxdepth 3 >&2
        exit 1
    fi
    echo "device: $binary links $symbols river-pilot-mobile-ffi functions"
}

# The app as App Store Connect receives it, with the binding linked in.
privacy() {
    binding
    echo "==> privacy: the app for a device, unsigned, against PrivacyInfo.xcprivacy"
    xcodebuild build -project RiverPilot.xcodeproj -scheme RiverPilot -configuration Release -destination generic/platform=iOS \
        -derivedDataPath "$derived/app-device" CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO -quiet
    scripts/check-privacy.py "$derived/app-device/Build/Products/Release-iphoneos/RiverPilot.app"
}

# Starts river-pilot-fake-host (with "$@") on loopback ports it picks, serving
# phones as a River Pilot daemon does, over TLS with a self-signed P-256
# certificate made here, as a daemon makes its own. The pairing links it
# mints carry the SHA-256 of the certificate's SubjectPublicKeyInfo, which
# openssl computes here. It writes its ports to the run folder; sets
# `control`, the URL of its control port, which the UI tests get as
# RIVER_PILOT_E2E_CONTROL. It ends by itself once this script has, even killed
# outright.
serve() {
    local port
    echo "==> building river-pilot-fake-host"
    work swift build --package-path RiverPilotKit --product river-pilot-fake-host --quiet
    fake_bin="$(swift build --package-path RiverPilotKit --product river-pilot-fake-host --show-bin-path)/river-pilot-fake-host"
    local tls_dir="$run_dir"
    openssl ecparam -name prime256v1 -genkey -noout -out "$tls_dir/key.pem"
    openssl req -new -x509 -key "$tls_dir/key.pem" -out "$tls_dir/certificate.pem" -subj "/CN=river-pilot-fake-host" -days 3650
    # Algorithms Security's PKCS #12 import reads, from both LibreSSL and OpenSSL 3.
    openssl pkcs12 -export -inkey "$tls_dir/key.pem" -in "$tls_dir/certificate.pem" -out "$tls_dir/identity.p12" \
        -passout pass:river-pilot-fake-host -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1
    pin="$(openssl x509 -in "$tls_dir/certificate.pem" -pubkey -noout | openssl pkey -pubin -outform DER |
        openssl dgst -sha256 -binary | base64 | tr '+/' '-_' | tr -d '=\n')"

    "$fake_bin" --identity "$tls_dir/identity.p12" --password river-pilot-fake-host --pin "$pin" \
        --ports-file "$run_dir/ports" --parent-pid $$ "$@" &
    for _ in $(seq 1 150); do
        [ -f "$run_dir/ports" ] && break
        pause 0.2
    done
    port="$(sed -n 's/^control=//p' "$run_dir/ports" 2>/dev/null)"
    control="http://127.0.0.1:$port"
    if [ -z "$port" ] || ! curl -fs "$control/calls" >/dev/null; then
        echo "river-pilot-fake-host did not answer on its control port" >&2
        exit 1
    fi
}

e2e() {
    local udid
    binding
    start_run
    serve
    # shellcheck disable=SC2046 # a device type and a runtime
    own_simulator $(simulator kind)
    udid="$own_udid"
    # A new device holds no pairing: the first test pairs through the pairing screen.
    echo "==> tier 3: XCUITest on simulator $udid"
    # Signed to run locally, not unsigned: the app keeps its device key and
    # pairing in the Keychain, which refuses an app with no entitlements.
    work env TEST_RUNNER_RIVER_PILOT_E2E_CONTROL="$control" \
        xcodebuild test -project RiverPilot.xcodeproj -scheme RiverPilotUITests -configuration Debug \
        -destination "id=$udid" -derivedDataPath "$derived" CODE_SIGN_IDENTITY=- -quiet \
        -maximum-concurrent-test-simulator-destinations 1 -parallel-testing-enabled NO \
        ${RIVER_PILOT_IOS_RESULT_BUNDLE:+-resultBundlePath "$RIVER_PILOT_IOS_RESULT_BUNDLE"} "$@"
}

# The hang scenario (RiverPilotUITests/PerfScenario) against a synthetic host of
# a heavy user's shape, on a simulator of its own of the kind perf_simulator
# picks, with the app's hang watchdog on. A first UI test pairs the app with the host; its caches are
# then emptied, so the launch that follows is cold. xctrace's Time Profiler
# (which includes Hangs) launches the app and records it alone; the UI test
# then takes the running app over. Writes to
# $RIVER_PILOT_IOS_PERF_OUT: scenario.trace (symbolicated), stalls.jsonl (the
# watchdog's), marks.json (step starts), pairing.xcresult, scenario.xcresult,
# and hangs.md, the stalls joined to their main-thread stacks.
perf() {
    local out status container products app udid trace_pid sampler_pid
    binding
    out="${RIVER_PILOT_IOS_PERF_OUT:-$derived/perf}"
    rm -rf "$out"
    mkdir -p "$out"
    start_run
    serve --synthetic "${RIVER_PILOT_IOS_PERF_SEED:-1}"
    # shellcheck disable=SC2046 # a device type and a runtime
    own_simulator $(perf_simulator)
    udid="$own_udid"

    echo "==> perf: building the app and its UI tests, with dSYMs"
    # Signed to run locally, as the e2e tier is: the app pairs through the Keychain.
    work xcodebuild build-for-testing -project RiverPilot.xcodeproj -scheme RiverPilotUITests -configuration Debug \
        -destination "id=$udid" -derivedDataPath "$derived" CODE_SIGN_IDENTITY=- -quiet \
        DEBUG_INFORMATION_FORMAT=dwarf-with-dsym
    products="$derived/Build/Products/Debug-iphonesimulator"

    xcrun simctl install "$udid" "$products/RiverPilot.app"
    # xcodebuild's own install of the runner into a new simulator can fail with "Unknown application display identifier".
    xcrun simctl install "$udid" "$products/RiverPilotUITests-Runner.app"

    echo "==> perf: pairing River Pilot with the fake host"
    work env TEST_RUNNER_RIVER_PILOT_PERF=1 TEST_RUNNER_RIVER_PILOT_E2E_CONTROL="$control" xcodebuild test-without-building -project RiverPilot.xcodeproj -scheme RiverPilotUITests \
        -configuration Debug -destination "id=$udid" -derivedDataPath "$derived" -quiet \
        -only-testing:RiverPilotUITests/PerfScenario/testPairsWithTheFakeHost -resultBundlePath "$out/pairing.xcresult"
    # Pairing connected and filled the caches; the launch measured starts without them.
    container="$(xcrun simctl get_app_container "$udid" ai.river.pilot data)"
    rm -rf "$container/Library/Caches/river-pilot-sync" \
        "$container/Library/Application Support/river-pilot-sync"
    # Pairing's own calls go, so a snapshot call the host records is the measured launch's.
    curl -fsS -X POST "$control/reset" >/dev/null

    echo "==> perf: launching River Pilot under xctrace (Time Profiler)"
    curl -fsS -X POST "$control/mark/cold-launch" >/dev/null
    xcrun xctrace record --template 'Time Profiler' --device "$udid" --output "$out/recorded.trace" --no-prompt --time-limit 20m \
        --launch -- "$products/RiverPilot.app" -hang-watchdog &
    trace_pid=$!
    pause 10
    # River Pilot is up once it has asked the host for its snapshot. Under
    # `xctrace --launch` on CI it sometimes never gets that far, and
    # SpringBoard then refuses the test runner ("Busy", failed preflight
    # checks); so if xctrace exited or River Pilot has not called in, River Pilot is
    # launched with simctl and xctrace attaches to it instead.
    if ! kill -0 "$trace_pid" 2>/dev/null || ! river_pilot_called_in 60; then
        echo "==> perf: River Pilot did not start under xctrace --launch; launching with simctl and attaching xctrace instead" >&2
        xcrun simctl spawn "$udid" launchctl list 2>/dev/null | grep -i 'ai\.river\.pilot\|riverpilot' >&2 || echo "==> perf: no River Pilot process on the simulator" >&2
        kill "$trace_pid" 2>/dev/null || true
        wait "$trace_pid" 2>/dev/null || true
        xcrun simctl terminate "$udid" ai.river.pilot 2>/dev/null || true
        rm -rf "$out/recorded.trace"
        local pid
        pid="$(xcrun simctl launch "$udid" ai.river.pilot -hang-watchdog | awk '{print $NF}')"
        xcrun xctrace record --template 'Time Profiler' --device "$udid" --output "$out/recorded.trace" --no-prompt --time-limit 20m \
            --attach "$pid" &
        trace_pid=$!
        pause 5
        if ! kill -0 "$trace_pid" 2>/dev/null; then
            echo "xctrace record could neither launch River Pilot nor attach to pid $pid" >&2
            exit 1
        fi
        if ! river_pilot_called_in 60; then
            echo "==> perf: River Pilot launched with simctl has not asked the host for its snapshot after 60 s" >&2
        fi
    fi
    if ! app="$(app_pid "$udid")"; then
        echo "xctrace is recording, but River Pilot is not running on this run's simulator $udid" >&2
        exit 1
    fi
    echo "==> perf: River Pilot runs on simulator $udid as pid $app"

    sample_freezes "$udid" "$out" &
    sampler_pid=$!

    echo "==> perf: XCUITest PerfScenario on simulator $udid"
    status=0
    for attempt in 1 2; do
        status=0
        rm -rf "$out/scenario.xcresult"
        work env TEST_RUNNER_RIVER_PILOT_PERF=1 TEST_RUNNER_RIVER_PILOT_PERF_LAUNCHED=1 TEST_RUNNER_RIVER_PILOT_E2E_CONTROL="$control" \
            TEST_RUNNER_RIVER_PILOT_PERF_EVENTS_PER_MINUTE="${RIVER_PILOT_IOS_PERF_EVENTS_PER_MINUTE:-429}" \
            xcodebuild test-without-building -project RiverPilot.xcodeproj -scheme RiverPilotUITests -configuration Debug \
            -destination "id=$udid" -derivedDataPath "$derived" -quiet \
            -only-testing:RiverPilotUITests/PerfScenario/testScenario -resultBundlePath "$out/scenario.xcresult" 2>&1 \
            | tee "$out/xcodebuild-$attempt.log" || status=$?
        # Only a runner SpringBoard refused to start is tried again; a failed scenario is reported as it is.
        if [ "$status" -eq 0 ] || ! grep -q "Application failed preflight checks" "$out/xcodebuild-$attempt.log"; then
            break
        fi
        echo "==> perf: the simulator refused to start the test runner; trying once more in 15 s" >&2
        pause 15
    done

    pause 3
    kill "$sampler_pid" 2>/dev/null || true
    wait "$sampler_pid" 2>/dev/null || true
    curl -fs "$control/marks" > "$out/marks.json"
    container="$(xcrun simctl get_app_container "$udid" ai.river.pilot data)"
    cp "$container/Library/Caches/hang-watchdog.jsonl" "$out/stalls.jsonl"

    echo "==> perf: ending River Pilot, which ends the recording; xctrace then saves (up to 10 min)"
    xcrun simctl terminate "$udid" ai.river.pilot 2>/dev/null ||
        echo "==> perf: River Pilot is no longer running on simulator $udid" >&2
    for _ in $(seq 1 12); do
        kill -0 "$trace_pid" 2>/dev/null || break
        pause 5
    done
    kill -INT "$trace_pid" 2>/dev/null || true
    for _ in $(seq 1 108); do
        kill -0 "$trace_pid" 2>/dev/null || break
        pause 5
    done
    if kill -0 "$trace_pid" 2>/dev/null; then
        echo "xctrace is still saving after 10 min; killing it" >&2
        kill -KILL "$trace_pid" 2>/dev/null || true
    fi
    wait "$trace_pid" || echo "xctrace record exited with $?" >&2
    echo "==> perf: symbolicating with the build's dSYMs"
    if work xcrun xctrace symbolicate --input "$out/recorded.trace" --dsym "$products" --output "$out/scenario.trace"; then
        rm -rf "$out/recorded.trace"
    else
        echo "xctrace symbolicate failed; keeping the trace unsymbolicated" >&2
        mv "$out/recorded.trace" "$out/scenario.trace"
    fi
    work scripts/perf-hangs.py --trace "$out/scenario.trace" --marks "$out/marks.json" --stalls "$out/stalls.jsonl" \
        --dsym "$products" --out "$out/hangs.md"
    echo "==> perf: $out/hangs.md"
    exit "$status"
}

# While the app runs on simulator $1, samples its threads with `sample` for 3 s
# each time the watchdog's newest line is a stall still open after 3 s, once per
# stall, into $2/freeze-<start>.txt: a freeze xctrace cannot save still gets its
# stack. The app's data folder is looked up each time: xctrace installs the app
# it launches again, in a new one. Only River Pilot on that simulator is sampled, and
# the sampler ends with this script, even one killed outright.
sample_freezes() {
    local udid="$1" out="$2" seen="" container last start ms pid
    while kill -0 "$$" 2>/dev/null && sleep 2; do
        container="$(xcrun simctl get_app_container "$udid" ai.river.pilot data 2>/dev/null)" || continue
        last="$(tail -n 1 "$container/Library/Caches/hang-watchdog.jsonl" 2>/dev/null)" || continue
        case "$last" in *'"open":true'*) ;; *) continue ;; esac
        start="$(sed -E 's/.*"start":([0-9.]+).*/\1/' <<<"$last")"
        ms="$(sed -E 's/.*"ms":([0-9]+).*/\1/' <<<"$last")"
        if [ "$ms" -ge 3000 ] && [ "$start" != "$seen" ]; then
            seen="$start"
            if ! pid="$(app_pid "$udid")"; then
                echo "==> perf: main thread stalled ${ms} ms, but River Pilot is not running on simulator $udid; no sample" >&2
                continue
            fi
            echo "==> perf: main thread stalled ${ms} ms; sampling River Pilot (pid $pid)" >&2
            sample "$pid" 3 -file "$out/freeze-$start.txt" >/dev/null 2>&1 || true
        fi
    done
}

# Whether River Pilot has asked the perf host for its snapshot within $1 seconds.
river_pilot_called_in() {
    local tries=$(($1 * 2))
    for _ in $(seq 1 "$tries"); do
        curl -fs "$control/calls" | grep -q '"snapshot"' && return 0
        pause 0.5
    done
    return 1
}

# A real river-pilot-daemon, built from this checkout and isolated in a temporary
# home, with phones allowed on the loopback and a pairing code open; then
# RiverPilotKit's DirectE2ETests pair with it over its pinned self-signed TLS,
# reconnect with the key alone, and read a snapshot. The daemon must then
# list the phone as paired.
# The direct tier: phones against real river-pilot-daemons, each in a home of its
# own on this Mac, reached on the loopback only; never a live daemon.
#
# 1. Over Iroh, the library against this tree's daemon, with no relays and
#    no lookup (IrohDaemonE2ETests, on this Mac): pairing with Allow typed
#    into `river-pilot-daemon pair --json` once the phone shows the computer's six
#    digits, Deny, the phone's Cancel, a second phone with the same code,
#    and a revoke while connected.
# 2. Over wss://, with a daemon from before Iroh (`RIVER_PILOT_IOS_OLD_DAEMON`,
#    such as one built from main before Iroh): the older path as the phones
#    paired then use it (DirectE2ETests on this Mac, DirectAppE2ETests in
#    the app), then the move (IrohMoveE2ETests in the app): paired there,
#    the app moves to Iroh by itself once this tree's daemon takes over the
#    same home, comes back to wss:// first when the older one does, and
#    moves again.
# 3. A rollback of a computer first paired over Iroh, on a chosen address
#    (IrohRollbackE2ETests in the app): paired over Iroh with this tree's
#    daemon, which provides a wss:// fallback, the app reaches the daemon
#    from before Iroh through it after a rollback, and is back on Iroh once
#    this tree's daemon takes the home again; nobody pairs again.
direct() (
    binding
    echo "==> building river-pilot-daemon"
    (cd "$root" && cargo build -p river-pilot-daemon --quiet)
    local bin old home pid port udid link steps
    bin="$(cd "$root" && cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')/debug/river-pilot-daemon"
    old="${RIVER_PILOT_IOS_OLD_DAEMON:-}"
    homes=()
    pid=""
    tests=""
    # A signal ends the tier through its exit trap, which stops the daemons.
    trap 'exit 130' INT
    trap 'exit 143' TERM
    trap 'exit 129' HUP
    # On every way out, a failure included: nothing in it may stop it early,
    # or a daemon would outlive the tier.
    trap 'set +e; if [ -n "$tests" ]; then kill "$tests" 2>/dev/null; wait "$tests" 2>/dev/null; fi; stop_daemon; rm -rf "${homes[@]}"' EXIT

    # A home of its own, with a workspace and nothing kept awake.
    new_home() {
        home="$(cd "$(mktemp -d /tmp/river-pilot-ios-direct.XXXXXX)" && pwd -P)"
        homes+=("$home")
        mkdir -p "$home/config" "$home/run" "$home/workspace"
        printf 'keepAwake = false\ndefaultWorkspace = "%s"\n' "$home/workspace" > "$home/config/config.toml"
    }
    # `$1` (a daemon binary) with the rest as its arguments, in `home`.
    with() {
        local binary=$1
        shift
        env HOME="$home" RIVER_PILOT_CONFIG_DIR="$home/config" RIVER_PILOT_DATA_DIR="$home/data" \
            XDG_STATE_HOME="$home/state" XDG_RUNTIME_DIR="$home/run" "$binary" "$@"
    }
    # Starts the daemon `$1` in `home`, and waits until it answers. Not
    # through a function: a background function is a subshell, which the
    # exit trap would stop while the daemon it started ran on. `env` execs
    # the daemon, so the job is the daemon itself.
    start_daemon() {
        env HOME="$home" RIVER_PILOT_CONFIG_DIR="$home/config" RIVER_PILOT_DATA_DIR="$home/data" \
            XDG_STATE_HOME="$home/state" XDG_RUNTIME_DIR="$home/run" "$1" run < /dev/null >> "$home/daemon.log" 2>&1 &
        pid=$!
        for _ in $(seq 1 100); do
            with "$1" status >/dev/null 2>&1 && return 0
            sleep 0.2
        done
        cat "$home/daemon.log" >&2
        echo "river-pilot-daemon did not start" >&2
        exit 1
    }
    # Stops the daemon this tier started last, and waits until it is gone.
    stop_daemon() {
        if [ -n "$pid" ]; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
            pid=""
        fi
    }
    # Waits until this tree's daemon serves phones over Iroh and, with
    # `wss`, its wss:// listener listens too.
    serving() {
        for _ in $(seq 1 150); do
            with "$bin" phones --json 2>/dev/null | python3 -c '
import json, sys
status = json.load(sys.stdin)
ready = status["endpoint"]["state"] == "ready"
listening = status["listener"]["state"] == "listening"
sys.exit(0 if ready and (listening or sys.argv[1:] != ["wss"]) else 1)
' "$@" && return 0
            sleep 0.2
        done
        with "$bin" phones --json >&2 || true
        echo "river-pilot-daemon did not start serving phones" >&2
        exit 1
    }
    # The phones daemon `$1` lists, one a line: the id, how it is connected
    # now (`-` when it is not; a daemon from before Iroh has only wss://),
    # the platform and the name.
    listed() {
        with "$1" phones status --json | python3 -c '
import json, sys
for phone in json.load(sys.stdin)["phones"]:
    how = phone.get("path", "wss") if phone.get("connected") else "-"
    print(phone["id"], how, phone["platform"], phone["name"])
'
    }
    free_port() {
        python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
    }

    echo "==> 1. over Iroh: IrohDaemonE2ETests against this tree's river-pilot-daemon"
    new_home
    start_daemon "$bin"
    with "$bin" phones enable --relays none --lookup none --listen 127.0.0.1 --port "$(free_port)" >/dev/null
    serving
    RIVER_PILOT_E2E_IROH_DAEMON="$bin" RIVER_PILOT_E2E_IROH_HOME="$home" \
        swift test --package-path RiverPilotKit --filter IrohDaemonE2ETests
    stop_daemon

    if [ -z "$old" ]; then
        echo "==> 2. skipped: set RIVER_PILOT_IOS_OLD_DAEMON to a river-pilot-daemon from before Iroh to test wss:// and the move" >&2
        exit 3
    fi
    echo "==> 2. over wss://, with a river-pilot-daemon from before Iroh ($old)"
    new_home
    port="$(free_port)"
    start_daemon "$old"
    with "$old" phones enable --address 127.0.0.1 --port "$port"
    link="$(with "$old" pair --json | python3 -c 'import json,sys; print(json.load(sys.stdin)["link"])')"
    echo "==> DirectE2ETests on 127.0.0.1:$port"
    RIVER_PILOT_E2E_DIRECT_LINK="$link" swift test --package-path RiverPilotKit --filter DirectE2ETests
    # Again from inside the app on the simulator, where App Transport
    # Security applies, with the app's own transport and a new code.
    udid="$(simulator)"
    link="$(with "$old" pair --json | python3 -c 'import json,sys; print(json.load(sys.stdin)["link"])')"
    echo "==> DirectAppE2ETests in the app on simulator $udid"
    TEST_RUNNER_RIVER_PILOT_E2E_DIRECT_APP_LINK="$link" \
        xcodebuild test -project RiverPilot.xcodeproj -scheme RiverPilot -configuration Debug \
        -destination "id=$udid" -derivedDataPath "$derived" CODE_SIGNING_ALLOWED=NO -quiet \
        -maximum-concurrent-test-simulator-destinations 1 -parallel-testing-enabled NO \
        -only-testing:RiverPilotTests/DirectAppE2ETests
    listed "$old" | while read -r id path platform name; do
        [ "$platform" = ios ] || { echo "a phone listed as $platform" >&2; exit 1; }
        echo "==> the daemon lists the phone: $name $id"
    done

    echo "==> the move, in the app: IrohMoveE2ETests"
    steps="$home/steps"
    mkdir -p "$steps"
    link="$(with "$old" pair --json | python3 -c 'import json,sys; print(json.load(sys.stdin)["link"])')"
    TEST_RUNNER_RIVER_PILOT_E2E_MOVE_LINK="$link" TEST_RUNNER_RIVER_PILOT_E2E_MOVE_STEPS="$steps" \
        xcodebuild test -project RiverPilot.xcodeproj -scheme RiverPilot -configuration Debug \
        -destination "id=$udid" -derivedDataPath "$derived" CODE_SIGNING_ALLOWED=NO -quiet \
        -maximum-concurrent-test-simulator-destinations 1 -parallel-testing-enabled NO \
        -only-testing:RiverPilotTests/IrohMoveE2ETests &
    tests=$!
    # Waits until the app has written `phone-$1`, and prints its device id.
    phone_says() {
        for _ in $(seq 1 1500); do
            if [ -f "$steps/phone-$1" ]; then cat "$steps/phone-$1"; return 0; fi
            running "$tests" || { echo "the app's test ended before $1" >&2; exit 1; }
            sleep 0.2
        done
        echo "the app never reached $1" >&2
        exit 1
    }
    # The phone `$2` is listed by daemon `$1`, alone, connected over `$3`.
    alone_over() {
        local rows
        rows="$(listed "$1")"
        echo "$rows" | sed 's/^/    /'
        [ "$(echo "$rows" | grep -c .)" = 3 ] || { echo "expected the two earlier phones and the app's" >&2; exit 1; }
        echo "$rows" | grep -q "^$2 $3 " || { echo "the phone $2 is not listed as connected over $3" >&2; exit 1; }
    }
    local device
    device="$(phone_says wss)"
    echo "==> the app is paired over wss:// as $device"
    alone_over "$old" "$device" wss

    echo "==> updating: this tree's daemon takes over the same home"
    stop_daemon
    # Written here rather than by the daemon's own move from phones.toml,
    # which always turns on n0's public relays and lookup: a test contacts
    # neither. So this is the move's result (its marker and
    # connections.toml) with no relays or lookup, on the loopback only (where
    # the endpoint asks no router for anything); the move itself is tested
    # in-process by the daemon's tests (crates/core/src/phones_live_tests.rs,
    # crates/daemon/tests/phones_migration.rs). phones.toml stays, so the
    # wss:// listener stays too.
    # The marker first, as the move writes it: with it, the updated daemon
    # serves the wss:// listener for the phones paired before.
    printf 'connections.toml was moved here from phones.toml by a River Pilot update.\n' > "$home/config/connections.moved"
    printf 'phones = true\nrelays = "none"\nlookup = "none"\nlisten = ["127.0.0.1"]\nport = %s\n' "$port" \
        > "$home/config/connections.toml"
    start_daemon "$bin"
    serving wss
    touch "$steps/host-updated"
    [ "$(phone_says moved)" = "$device" ] || { echo "another device moved" >&2; exit 1; }
    echo "==> the app moved to Iroh by itself, as the same phone"
    alone_over "$bin" "$device" direct

    echo "==> rolling back: the daemon from before Iroh takes the home back"
    stop_daemon
    start_daemon "$old"
    touch "$steps/host-rolledBack"
    [ "$(phone_says wssAgain)" = "$device" ] || { echo "another device came back" >&2; exit 1; }
    echo "==> the app is back on wss:// first"
    alone_over "$old" "$device" wss

    echo "==> updating again"
    stop_daemon
    start_daemon "$bin"
    serving wss
    touch "$steps/host-updatedAgain"
    [ "$(phone_says movedAgain)" = "$device" ] || { echo "another device moved" >&2; exit 1; }
    echo "==> the app moved to Iroh again"
    alone_over "$bin" "$device" direct
    local status=0
    wait "$tests" || status=$?
    tests=""
    [ "$status" = 0 ] || { echo "IrohMoveE2ETests failed" >&2; exit "$status"; }

    echo "==> 3. a rollback of a computer first paired over Iroh, in the app: IrohRollbackE2ETests"
    # A computer that never served wss://, listening on an address the user
    # chose: this tree's daemon provides for a rollback (phones.toml, the
    # TLS key, and `fallback` in each welcome). The app pairs over Iroh,
    # Allow answered here; the daemon from before Iroh then takes the home
    # and serves the fallback, which the app reaches when Iroh fails; then
    # this tree's daemon takes it back, and the app is on Iroh again.
    # The move's daemon goes first: a second start would lose its pid, and
    # it would outlive the tier.
    stop_daemon
    new_home
    steps="$home/steps"
    mkdir -p "$steps"
    port="$(free_port)"
    start_daemon "$bin"
    with "$bin" phones enable --relays none --lookup none --listen 127.0.0.1 --port "$port" >/dev/null
    serving
    # `pair --json`: its link for the app, then Allow once the phone waits.
    env HOME="$home" RIVER_PILOT_CONFIG_DIR="$home/config" RIVER_PILOT_DATA_DIR="$home/data" \
        XDG_STATE_HOME="$home/state" XDG_RUNTIME_DIR="$home/run" python3 -c '
import json, subprocess, sys
pair = subprocess.Popen([sys.argv[1], "pair", "--json"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
offer = json.loads(pair.stdout.readline())
with open(sys.argv[2] + ".part", "w") as link:
    link.write(offer["link"])
import os
os.rename(sys.argv[2] + ".part", sys.argv[2])
for line in pair.stdout:
    state = json.loads(line).get("state")
    if state == "awaitingApproval":
        pair.stdin.write("allow\n")
        pair.stdin.flush()
    elif state not in ("open", "pairing", None):
        print("==> the pairing ended", state)
        break
pair.stdin.close()
pair.wait()
' "$bin" "$steps/link" &
    local pairing=$!
    TEST_RUNNER_RIVER_PILOT_E2E_ROLLBACK_STEPS="$steps" \
        xcodebuild test -project RiverPilot.xcodeproj -scheme RiverPilot -configuration Debug \
        -destination "id=$udid" -derivedDataPath "$derived" CODE_SIGNING_ALLOWED=NO -quiet \
        -maximum-concurrent-test-simulator-destinations 1 -parallel-testing-enabled NO \
        -only-testing:RiverPilotTests/IrohRollbackE2ETests &
    tests=$!
    # The only phone `$2` is listed by daemon `$1`, connected over `$3`.
    only_over() {
        local rows
        rows="$(listed "$1")"
        echo "$rows" | sed 's/^/    /'
        [ "$(echo "$rows" | grep -c .)" = 1 ] || { echo "expected the app's phone alone" >&2; exit 1; }
        echo "$rows" | grep -q "^$2 $3 " || { echo "the phone $2 is not listed as connected over $3" >&2; exit 1; }
    }
    device="$(phone_says paired)"
    wait "$pairing" || true
    echo "==> the app paired over Iroh as $device, with a fallback"
    only_over "$bin" "$device" direct
    grep -q '^address' "$home/config/phones.toml" || { echo "no phones.toml provided for a rollback" >&2; exit 1; }

    echo "==> rolling back: the daemon from before Iroh takes the home and serves the fallback"
    stop_daemon
    start_daemon "$old"
    for _ in $(seq 1 150); do
        with "$old" phones --json 2>/dev/null | python3 -c 'import json,sys; sys.exit(0 if json.load(sys.stdin)["listener"]["state"] == "listening" else 1)' 2>/dev/null && break
        sleep 0.2
    done
    touch "$steps/host-rolledBack"
    [ "$(phone_says onFallback)" = "$device" ] || { echo "another device came back" >&2; exit 1; }
    echo "==> the app reached the fallback, with no user action"
    only_over "$old" "$device" wss

    echo "==> updating again"
    stop_daemon
    start_daemon "$bin"
    serving
    touch "$steps/host-updatedAgain"
    [ "$(phone_says backOnIroh)" = "$device" ] || { echo "another device came back" >&2; exit 1; }
    echo "==> the app is back on Iroh"
    only_over "$bin" "$device" direct
    status=0
    wait "$tests" || status=$?
    tests=""
    [ "$status" = 0 ] || { echo "IrohRollbackE2ETests failed" >&2; exit "$status"; }
)

# The device type and runtime of the perf tier's simulator: see scripts/perf-simulator.py.
perf_simulator() {
    xcrun simctl list --json | scripts/perf-simulator.py
}

case "$tier" in
    e2e | perf | all)
        trap cleanup EXIT
        trap 'exit 130' INT
        trap 'exit 143' TERM
        trap 'exit 129' HUP
        ;;
esac

case "$tier" in
    unit) unit ;;
    sim) sim ;;
    e2e) shift; e2e "$@" ;;
    direct) direct ;;
    perf) perf ;;
    sync) sync ;;
    privacy) privacy ;;
    default) unit; sim ;;
    all) unit; sim; e2e ;;
    *) echo "unknown tier: $tier" >&2; exit 2 ;;
esac
