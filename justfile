set shell := ["bash", "-euo", "pipefail", "-c"]

# The desktop app's toolchain: every pnpm recipe runs in apps/desktop (`-C`),
# so environment assignments in front of it reach the package manager.
pnpm := "npx --yes " + `node -p 'require("./apps/desktop/package.json").packageManager'` + " -C apps/desktop"
config := env("XDG_CONFIG_HOME", env("HOME") + "/.config") + "/river-pilot/config.toml"
config_dev := env("XDG_CONFIG_HOME", env("HOME") + "/.config") + "/river-pilot-dev/config.toml"
daemon_dir := env("XDG_DATA_HOME", env("HOME") + "/.local/share") + "/river-pilot/daemon-dev"

default:
    @just --list

setup:
    {{pnpm}} install --frozen-lockfile

dev:
    RIVER_PILOT_DAEMON_DIR={{daemon_dir}} {{pnpm}} run dev

scratch dir="/tmp/river-pilot-scratch":
    RIVER_PILOT_DAEMON_DIR={{daemon_dir}} RIVER_PILOT_DATA_DIR={{dir}} RIVER_PILOT_CONFIG_DIR={{dir}}/config {{pnpm}} run dev

scratch-background dir="/tmp/river-pilot-scratch":
    RIVER_PILOT_DAEMON_DIR={{daemon_dir}} RIVER_PILOT_BACKGROUND=1 RIVER_PILOT_DATA_DIR={{dir}} RIVER_PILOT_CONFIG_DIR={{dir}}/config {{pnpm}} run dev


daemon:
    node apps/desktop/scripts/build-daemon.mjs "{{daemon_dir}}"
    @echo "river-pilot-daemon binaries in {{daemon_dir}}"

# Cross-compile here, install by hash, restart the host's daemon, pin its auto-updater; --data DIR runs an isolated second daemon instead.
dev-remote host *flags: daemon
    #!/usr/bin/env bash
    set -euo pipefail
    data=""; yes=""
    set -- {{flags}}
    while [ $# -gt 0 ]; do case "$1" in --data) data="$2"; shift 2;; --yes|-y) yes=1; shift;; *) echo "unknown flag $1" >&2; exit 2;; esac; done
    arch=$(ssh "{{host}}" uname -m)
    case "$arch" in aarch64|arm64) platform=linux-aarch64;; x86_64) platform=linux-x86_64;; *) echo "unsupported host arch $arch" >&2; exit 2;; esac
    binary="{{daemon_dir}}/$platform/river-pilot-daemon"
    [ -f "$binary" ] || { echo "no $platform daemon under {{daemon_dir}}" >&2; exit 2; }
    if [ -n "$data" ]; then
      # An isolated second daemon: its own store, socket, log, and config under
      # $data on the host; started with a restart loop, not the systemd unit.
      ssh "{{host}}" "mkdir -p '$data/run' '$data/state' '$data/config/river-pilot'"
      scp -q "$binary" "{{host}}:$data/river-pilot-daemon.upload"
      ssh "{{host}}" bash -s "$data" <<'EOS'
    set -euo pipefail
    data="$1"
    mv -f "$data/river-pilot-daemon.upload" "$data/river-pilot-daemon"; chmod 755 "$data/river-pilot-daemon"
    export RIVER_PILOT_DATA_DIR="$data" XDG_STATE_HOME="$data/state" XDG_RUNTIME_DIR="$data/run" XDG_CONFIG_HOME="$data/config"
    [ -s "$data/config/river-pilot/config.toml" ] || cp "$HOME/.config/river-pilot/config.toml" "$data/config/river-pilot/config.toml" 2>/dev/null || true
    # The isolated daemon must never show up as a second host on the relay,
    # whatever its seeded config says: these overrides are applied by the
    # daemon's own config loader on top of the file.
    export RIVER_PILOT_CONFIG_REMOTE_CONTROL__ENABLED=false RIVER_PILOT_CONFIG_REMOTE_CONTROL__RELAY=
    "$data/river-pilot-daemon" stop >/dev/null 2>&1 || true
    "$data/river-pilot-daemon" start
    "$data/river-pilot-daemon" status
    EOS
      echo "isolated dev daemon running on {{host}} under $data"
      echo "hosts.toml entry:"
      echo "[[hosts]]"
      echo "name = \"{{host}}-e2e\""
      echo "command = [\"ssh\",\"-T\",\"{{host}}\",\"env\",\"RIVER_PILOT_DATA_DIR=$data\",\"XDG_STATE_HOME=$data/state\",\"XDG_RUNTIME_DIR=$data/run\",\"XDG_CONFIG_HOME=$data/config\",\"RIVER_PILOT_CONFIG_REMOTE_CONTROL__ENABLED=false\",\"$data/river-pilot-daemon\",\"attach\"]"
      exit 0
    fi
    if [ -z "$yes" ]; then
      status=$(ssh "{{host}}" "~/.local/share/river-pilot/daemon/current/river-pilot-daemon status 2>/dev/null" || true)
      running=$(printf '%s' "$status" | python3 -c 'import json,sys; s=json.load(sys.stdin); print(s.get("threads",{}).get("running",0), s.get("threads",{}).get("waiting",0))' 2>/dev/null || echo "? ?")
      echo "river-pilot-daemon on {{host}}: running/waiting threads = $running; restarting interrupts running turns."
      read -r -p "Restart it with the dev build? [y/N] " answer
      case "$answer" in y|Y) ;; *) exit 1;; esac
    fi
    river_pilot="$(just app-path)"
    [ -d "$river_pilot" ] && river_pilot="$river_pilot/Contents/MacOS/river-pilot"
    [ -x "$river_pilot" ] || river_pilot="$(command -v river-pilot)"
    RIVER_PILOT_DAEMON_DIR="{{daemon_dir}}" "$river_pilot" daemon install "{{host}}"
    ssh "{{host}}" "(command -v river-pilot-installer >/dev/null 2>&1 && river-pilot-installer disable --daemon) || ~/.local/bin/river-pilot-installer disable --daemon || echo 'no river-pilot-installer on {{host}}; nothing to pin'"
    ssh "{{host}}" "~/.local/share/river-pilot/daemon/current/river-pilot-daemon status" || true
    echo "dev daemon installed on {{host}}; auto-updates pinned off (just dev-release {{host}} to unpin)"

# Build the daemon on the host from its checkout of this branch and swap it in the way the installer does.
dev-remote-native host repo="~/code/river-pilot":
    #!/usr/bin/env bash
    set -euo pipefail
    branch=$(git rev-parse --abbrev-ref HEAD)
    ssh "{{host}}" bash -s "$branch" <<'EOS'
    set -euo pipefail
    branch="$1"
    cd {{repo}}
    git fetch -q origin "$branch" && git checkout -q "$branch" && git pull -q --ff-only
    cargo build --release --locked -p river-pilot-daemon
    bin=target/release/river-pilot-daemon
    hash=$(sha256sum "$bin" | cut -c1-16)
    d="${RIVER_PILOT_DATA_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/river-pilot}"
    "$bin" swap-check
    mkdir -p "$d/daemon/$hash"
    cp "$bin" "$d/daemon/$hash/river-pilot-daemon"
    ln -sfn "$d/daemon/$hash" "$d/daemon/current"
    (command -v river-pilot-installer >/dev/null 2>&1 && river-pilot-installer disable --daemon) || ~/.local/bin/river-pilot-installer disable --daemon || true
    XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}" systemctl --user restart river-pilot-daemon.service
    sleep 1
    "$d/daemon/current/river-pilot-daemon" status
    echo "dev daemon $hash running on $(hostname); auto-updates pinned off"
    EOS

# Mac app and the host's daemon together, from this working tree.
# This Mac on the working tree's build: builds the dev app, stops the older
# dev daemon, and opens the new build beside the installed River Pilot. Quit the
# dev River Pilot first; this stops if it is still running. A dev build runs its
# own daemon on its own socket, data, state and config (`river-pilot-dev`), so the
# installed app, its login daemon and its updates are never touched. Its
# store starts empty.
dev-mac: dev-mac-check install-cli
    #!/usr/bin/env bash
    set -euo pipefail
    app="$(just app-path)"
    "$app/Contents/MacOS/river-pilot" daemon stop >/dev/null 2>&1 || true
    open -a "$app"

# What dev-mac checks before it rebuilds anything.
dev-mac-check:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "$(osascript -e 'application id "ai.river.pilot.dev" is running' 2>/dev/null)" = true ]; then
        echo "the dev River Pilot is still running; quit it, then run just dev-mac again" >&2
        exit 1
    fi

# Undo the update pin an older `dev-mac` left on the installed River Pilot: unpin
# and let the installer heal.
dev-mac-release:
    #!/usr/bin/env bash
    set -euo pipefail
    installer="/Applications/River Pilot.app/Contents/MacOS/river-pilot-installer"
    "$installer" enable
    "$installer" heal || true
    osascript -e 'tell application "River Pilot" to quit' >/dev/null 2>&1 || true
    sleep 1
    open -a "/Applications/River Pilot.app"

dev-both host:
    #!/usr/bin/env bash
    set -euo pipefail
    just dev-remote {{host}} --yes &
    just dev-mac
    wait
    echo "both sides are on this working tree"

# Unpin the host's auto-updater and go back to the channel's published daemon.
dev-release host:
    ssh "{{host}}" "(command -v river-pilot-installer >/dev/null 2>&1 && river-pilot-installer enable --daemon) || ~/.local/bin/river-pilot-installer enable --daemon; ch=\$(python3 -c \"import json, os; print(json.load(open(os.path.expanduser('~/.local/state/river-pilot/installer/state.json'))).get('channel') or 'release')\") && ~/.local/bin/river-pilot-installer install --daemon --channel \"\$ch\" || true; ~/.local/share/river-pilot/daemon/current/river-pilot-daemon status"

desktop:
    {{pnpm}} run desktop
    @echo "built $(just app-path)"

# The dev app: River Pilot.app on macOS, the bare binary on Linux.
app-path:
    @node -e 'import("./apps/desktop/scripts/cargo-app.mjs").then((m) => console.log(m.desktopAppPath()))'

open: desktop
    if [ "$(uname)" = Darwin ]; then open "$(just app-path)"; else (setsid "$(just app-path)" "$PWD" >/dev/null 2>&1 &); fi

install-cli bin=(env("HOME") + "/.local/bin"): setup
    {{pnpm}} run desktop
    node apps/desktop/scripts/cli-launcher.mjs "$(just app-path)" "{{bin}}/river-pilot"

config:
    mkdir -p "$(dirname {{config}})"
    ${EDITOR:-vi} {{config}}

show-config:
    @echo {{config}}
    @cat {{config}} 2>/dev/null || echo "(no overrides; defaults in effect)"

# The dev build's config (`river-pilot-dev`), apart from the installed River Pilot's.
config-dev:
    mkdir -p "$(dirname {{config_dev}})"
    ${EDITOR:-vi} {{config_dev}}

show-config-dev:
    @echo {{config_dev}}
    @cat {{config_dev}} 2>/dev/null || echo "(no overrides; defaults in effect)"

verify:
    {{pnpm}} run verify

fmt:
    {{pnpm}} run format
    cargo fmt -p river-pilot -p river-pilot-core -p river-pilot-daemon -p river-pilot-harness

test:
    cargo test -p river-pilot -p river-pilot-core -p river-pilot-daemon -p river-pilot-harness --all-features

test-harness:
    cargo test -p river-pilot-harness -- --nocapture

test-desktop:
    {{pnpm}} run test:desktop

test-desktop-fast:
    {{pnpm}} run test:desktop -- --no-build

test-live:
    {{pnpm}} run test:live -- --no-build

fake-responses port="4010":
    node apps/desktop/tests/fake-responses.mjs {{port}}

clean:
    rm -rf target apps/desktop/dist apps/desktop/test-results

ios-dev *args:
    apps/ios/scripts/ios-dev.sh {{args}}

ios-test tier="default":
    apps/ios/scripts/ios-test.sh {{tier}}
