#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
DEFAULT_PROFILE="$ROOT/.onboarding-demo"
if [[ -n "${RIVER_PILOT_HOME:-}" ]]; then
  PROFILE=$RIVER_PILOT_HOME
else
  PROFILE=$DEFAULT_PROFILE
  if [[ "$(uname -s)" == "Darwin" && ${#PROFILE} -gt 80 ]]; then
    PROFILE="/tmp/river-pilot-onboarding-demo-$(id -u)"
  fi
fi
WIPE=0
KEEP_RUNNING=1
STOP_ONLY=0
for arg in "$@"; do
  case "$arg" in
    --wipe) WIPE=1 ;;
    --stop) STOP_ONLY=1 ;;
    --stop-after) KEEP_RUNNING=0 ;;
    *)
      echo "Usage: scripts/onboarding-demo.sh [--wipe] [--stop-after] [--stop]" >&2
      exit 2
      ;;
  esac
done

if [[ -n "${RIVER_PILOT_DAEMON:-}" ]]; then
  DAEMON=("$RIVER_PILOT_DAEMON")
else
  DAEMON=("$ROOT/target/debug/river-pilot-daemon")
  cargo build -q -p river-pilot-daemon
fi

export RIVER_PILOT_HOME="$PROFILE"
export FAKE_RESPONSES_PORT=${FAKE_RESPONSES_PORT:-0}
OWNER_FILE="$PROFILE/run/demo-owner"
if [[ -f "$OWNER_FILE" ]]; then
  RIVER_PILOT_DEMO_OWNER=$(cat "$OWNER_FILE")
else
  RIVER_PILOT_DEMO_OWNER="onboarding-demo-$$-${RANDOM:-0}"
fi
export RIVER_PILOT_DEMO_OWNER

is_pid() {
  [[ "${1:-}" =~ ^[0-9]+$ ]]
}

owned_pid() {
  local pid=$1
  local kind=$2
  is_pid "$pid" || return 1
  kill -0 "$pid" 2>/dev/null || return 1
  local environ="/proc/$pid/environ"
  if [[ -r "$environ" ]]; then
    tr '\0' '\n' <"$environ" | grep -Fxq "RIVER_PILOT_HOME=$PROFILE" || return 1
    tr '\0' '\n' <"$environ" | grep -Fxq "RIVER_PILOT_DEMO_OWNER=$RIVER_PILOT_DEMO_OWNER" || return 1
    if [[ "$kind" == "daemon" ]]; then
      [[ "$(readlink -f "/proc/$pid/exe" 2>/dev/null || true)" == "$(readlink -f "${DAEMON[0]}" 2>/dev/null || true)" ]] || return 1
    else
      tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null | grep -Fq "fake-responses.mjs" || return 1
    fi
    return 0
  fi
  # Without /proc (macOS), accept only the child processes this script tagged
  # with the profile's unguessable demo-owner token. The token is not a secret;
  # it prevents stale or reused pid files from matching another River Pilot process.
  local command
  command=$(ps -p "$pid" -o command= 2>/dev/null) || return 1
  echo "$command" | grep -Fq "demo-owner=$RIVER_PILOT_DEMO_OWNER" || return 1
  if [[ "$kind" == "daemon" ]]; then
    echo "$command" | grep -Fq "river-pilot-onboarding-daemon" || return 1
  else
    echo "$command" | grep -Fq "river-pilot-onboarding-provider" || return 1
  fi
}

stop_pid() {
  local pid=$1
  local kind=$2
  local failed=0
  is_pid "$pid" || return 0
  kill -0 "$pid" 2>/dev/null || return 0
  if ! owned_pid "$pid" "$kind"; then
    echo "Refusing to stop $kind pid $pid: it is not owned by $PROFILE" >&2
    return 1
  fi
  if [[ "$kind" == "daemon" ]]; then
    kill -KILL "$pid" || failed=1
    wait "$pid" 2>/dev/null || true
    return "$failed"
  fi
  kill "$pid" || failed=1
  for _ in $(seq 1 50); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
  if kill -0 "$pid" 2>/dev/null; then
    owned_pid "$pid" "$kind" || return 1
    kill -KILL "$pid" || failed=1
    wait "$pid" 2>/dev/null || true
  fi
  return "$failed"
}

pid_from_file() {
  local path=$1
  [[ -f "$path" ]] || return 0
  local pid
  pid=$(cat "$path")
  is_pid "$pid" || return 0
  echo "$pid"
}

stop_daemon() {
  local failed=0
  local daemon_pids=()
  local pid
  for path in "$PROFILE/run/daemon.pid"; do
    pid=$(pid_from_file "$path" || true)
    if [[ -n "$pid" ]]; then
      daemon_pids+=("$pid")
    fi
  done
  if [[ ${#daemon_pids[@]} -eq 0 ]]; then
    if [[ -S "$PROFILE/run/daemon.sock" ]]; then
      echo "Refusing to stop daemon for $PROFILE: no recorded daemon pid" >&2
      return 1
    fi
    return 0
  fi
  for pid in "${daemon_pids[@]}"; do
    owned_pid "$pid" daemon || {
      echo "Refusing to stop daemon pid $pid: it is not owned by $PROFILE" >&2
      return 1
    }
  done
  for pid in "${daemon_pids[@]}"; do
    stop_pid "$pid" daemon || failed=1
  done
  if [[ "$failed" == 0 ]]; then
    rm -f "$PROFILE/run/daemon.pid" "$PROFILE/run/daemon.sock"
  fi
  return "$failed"
}

stop_profile() {
  local failed=0
  stop_daemon || failed=1
  local provider_pid
  provider_pid=$(pid_from_file "$PROFILE/run/provider.pid" || true)
  if [[ -n "$provider_pid" ]]; then
    stop_pid "$provider_pid" provider || failed=1
    wait "$provider_pid" 2>/dev/null || true
  fi
  return "$failed"
}

if [[ "$STOP_ONLY" == 1 ]]; then
  stop_profile
  exit
fi

if [[ "$WIPE" == 1 && -e "$PROFILE" ]]; then
  if ! stop_profile; then
    echo "Could not stop the existing demo profile cleanly; not deleting $PROFILE" >&2
    exit 1
  fi
  rm -rf "$PROFILE"
fi
mkdir -p "$PROFILE"/config "$PROFILE"/data "$PROFILE"/state "$PROFILE"/run "$PROFILE"/workspace
echo "$RIVER_PILOT_DEMO_OWNER" >"$OWNER_FILE"

bash -c 'exec -a "river-pilot-onboarding-provider demo-owner=$RIVER_PILOT_DEMO_OWNER" node "$1"' _ "$ROOT/apps/desktop/tests/fake-responses.mjs" >"$PROFILE/run/provider.log" 2>&1 &
PROVIDER_PID=$!
echo "$PROVIDER_PID" >"$PROFILE/run/provider.pid"
cleanup() {
  if [[ "$KEEP_RUNNING" == 0 ]]; then
    if ! stop_profile; then
      echo "Could not stop the demo profile cleanly; leaving $PROFILE for inspection" >&2
      exit 1
    fi
    rm -f "$PROFILE/run/provider.pid" "$PROFILE/run/daemon.pid"
  fi
}
trap cleanup EXIT

for _ in $(seq 1 100); do
  if grep -Eq '^[0-9]+$' "$PROFILE/run/provider.log" 2>/dev/null; then
    break
  fi
  sleep 0.1
done
MODEL_PORT=$(grep -E '^[0-9]+$' "$PROFILE/run/provider.log" | tail -1 || true)
if [[ -z "$MODEL_PORT" ]]; then
  echo "The offline model fixture did not start. See $PROFILE/run/provider.log" >&2
  exit 1
fi
MODEL_URL="http://127.0.0.1:$MODEL_PORT/v1"

cat >"$PROFILE/config/config.toml" <<TOML
defaultModel = "openai/gpt-5.5"
defaultWorkspace = "$PROFILE/workspace"

[[providers]]
id = "openai"
name = "Offline demo provider"
preset = "openai"
api = "responses"
baseUrl = "$MODEL_URL"
auth = "bearer"
credential = "none"
TOML

echo "River Pilot onboarding demo profile"
echo "  RIVER_PILOT_HOME=$PROFILE"
echo "  config=$PROFILE/config/config.toml"
echo "  data=$PROFILE/data"
echo "  socket=$PROFILE/run/daemon.sock"
echo "  workspace=$PROFILE/workspace"
echo "  model fixture=$MODEL_URL"
echo

echo "1/4 Doctor before start"
"${DAEMON[@]}" onboard --json doctor

echo
echo "2/4 Starting isolated daemon"
bash -c 'exec -a "river-pilot-onboarding-daemon demo-owner=$RIVER_PILOT_DEMO_OWNER" "$@"' _ "${DAEMON[@]}" run >>"$PROFILE/state/daemon.log" 2>&1 &
DAEMON_PID=$!
echo "$DAEMON_PID" >"$PROFILE/run/daemon.pid"
for _ in $(seq 1 100); do
  if "${DAEMON[@]}" status >"$PROFILE/run/daemon-status.json" 2>/dev/null \
    && node -e "const fs = require('fs'); process.exit(JSON.parse(fs.readFileSync(process.argv[1], 'utf8')).running ? 0 : 1)" "$PROFILE/run/daemon-status.json"; then
    break
  fi
  sleep 0.1
done
if ! node -e "const fs = require('fs'); process.exit(JSON.parse(fs.readFileSync(process.argv[1], 'utf8')).running ? 0 : 1)" "$PROFILE/run/daemon-status.json"; then
  echo "The isolated daemon did not start. See $PROFILE/state/daemon.log" >&2
  exit 1
fi
cat "$PROFILE/run/daemon-status.json"

echo
echo "3/4 Creating first thread and waiting for the success reply"
PROMPT='Create a file named hello-river-pilot.txt in this workspace. Put exactly this line in it: River Pilot onboarding works. Then tell me where you wrote it.'
"${DAEMON[@]}" cli --json thread new "$PROMPT" --cwd "$PROFILE/workspace" --wait --timeout 120 >"$PROFILE/run/first-thread.json"
cat "$PROFILE/run/first-thread.json"

echo
echo "4/4 Expected result"
echo "  - The fresh profile is isolated under $PROFILE."
echo "  - The thread should report: Created hello-river-pilot.txt with the onboarding success line."
echo "  - The success file should exist at $PROFILE/workspace/hello-river-pilot.txt:"
if [[ -f "$PROFILE/workspace/hello-river-pilot.txt" ]]; then
  sed 's/^/    /' "$PROFILE/workspace/hello-river-pilot.txt"
else
  echo "    (not found; inspect $PROFILE/run/first-thread.json and daemon log)"
fi

echo
if [[ "$KEEP_RUNNING" == 1 ]]; then
  stop_daemon
  echo "The isolated demo daemon is stopped; the model fixture is still running for desktop rehearsal."
  echo "To rehearse the desktop app against this same profile:"
  echo "  RIVER_PILOT_HOME=$PROFILE pnpm --dir apps/desktop run dev"
  echo
  echo "To stop and wipe:"
  echo "  RIVER_PILOT_HOME=$PROFILE scripts/onboarding-demo.sh --stop"
  echo "  rm -rf $PROFILE"
else
  echo "Stopped the isolated daemon and model fixture (--stop-after)."
  echo "To wipe:"
  echo "  rm -rf $PROFILE"
fi
