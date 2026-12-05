import { execFileSync } from 'node:child_process';
import { chmodSync, mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { daemonBinaries } from './cargo-app.mjs';

const repo = resolve(import.meta.dirname, '../../..');

/** Single-quotes `value` for sh. */
function quoted(value) {
  return `'${value.replaceAll("'", `'\\''`)}'`;
}

/**
 * The `river-pilot` launcher `just install-cli` writes for the dev app at `app`,
 * built from `commit` of `repo` (`dirty` with uncommitted changes).
 *
 * Its window attaches to the installed River Pilot's daemon, the one its login
 * agent runs: same socket, same store, no daemon started or replaced.
 * `river-pilot daemon …` and `river-pilot move …` go to that installed binary.
 * `--dev-daemon` (or `RIVER_PILOT_DEV_DAEMON=1`) runs the dev build's own daemon
 * and state instead, as does a Mac with no installed River Pilot.
 */
export function launcher({ app, repo, commit, dirty }) {
  return `#!/bin/sh
set -eu
app=${quoted(app)}
repo=${quoted(repo)}
dev_commit=${quoted(commit)}
dev_build="\${dev_commit%"\${dev_commit#????????}"}${dirty ? ' with uncommitted changes' : ''}"
dev_dirty=${dirty ? 1 : 0}
dev_daemon=\${RIVER_PILOT_DEV_DAEMON:-0}
if [ "\${1:-}" = --dev-daemon ]; then dev_daemon=1; shift; fi
agent="\$HOME/Library/LaunchAgents/ai.river.pilot.daemon.plist"
installed=
if [ "\$dev_daemon" != 1 ] && [ -f "\$agent" ]; then
  installed=\$(sed -n '/<key>ProgramArguments<\\/key>/,/<\\/array>/s:.*<string>\\(.*\\)</string>.*:\\1:p' "\$agent" | head -n 1 | sed "s/&apos;/'/g; s/&quot;/\\"/g; s/&lt;/</g; s/&gt;/>/g; s/&amp;/\\\\&/g")
  if [ ! -x "\$installed" ]; then
    echo "river-pilot: the login agent \$agent runs \$installed, which is not an executable; running this build's own daemon" >&2
    installed=
  fi
fi
dev_bin="\$app/Contents/MacOS/river-pilot"
agent_vars="XDG_RUNTIME_DIR XDG_STATE_HOME XDG_CONFIG_HOME XDG_DATA_HOME RIVER_PILOT_CONFIG_DIR RIVER_PILOT_DATA_DIR"
agent_unset=
agent_differs=
for name in \$agent_vars; do
  agent_unset="\$agent_unset -u \$name"
  if eval "[ -n \\"\\\${\$name+x}\\" ]"; then agent_differs=1; fi
done
if [ -n "\$installed" ]; then
  case "\${1:-}" in daemon|move) exec env \$agent_unset "\$installed" "\$@";; esac
else
  case "\${1:-}" in daemon|move) exec "\$dev_bin" "\$@";; esac
fi
running=
for pid in \$(ps -axo pid=,comm= 2>/dev/null | awk -v installed="\$installed" '{ path = \$0; sub(/^ *[0-9]+ /, "", path); if (path ~ /\\/river-pilot\$/ && path != installed) print \$1 }'); do
  path=\$(ps -p "\$pid" -o comm= 2>/dev/null || true)
  command=\$(ps -p "\$pid" -wwE -o command= 2>/dev/null || true)
  case "\${command#"\$path"}" in " daemon "* | " move "*) continue ;; esac
  case "\$command" in *" RIVER_PILOT_DATA_DIR="* | *" RIVER_PILOT_TEST_MODE=1"*) continue ;; esac
  running="\$running\$command
"
done
if [ -n "\$running" ]; then
  case "\$running" in *RIVER_PILOT_HUB_COMMAND=*) running_on="the installed daemon";; *) running_on="its own dev daemon";; esac
  if [ -n "\$installed" ]; then wanted_on="the installed daemon"; else wanted_on="its own dev daemon"; fi
  if [ "\$running_on" != "\$wanted_on" ]; then
    echo "river-pilot: the dev River Pilot is already running on \$running_on, and this launch asks for \$wanted_on; quit it (⌘Q), then run this again" >&2
    exit 1
  fi
fi
if [ -n "\$installed" ]; then
  hub_program="\\"\$(printf %s "\$installed" | sed 's/[\\\\"]/\\\\&/g')\\",\\"daemon\\",\\"link\\""
  # The window keeps its own data under its own XDG_DATA_HOME (below); the
  # installed daemon's program never inherits it, or it would name the
  # window's data directory, not the installed daemon's, to the window that
  # follows its deletion of local history (\`river-pilot daemon dirs\`).
  hub_unset=',"-u","XDG_DATA_HOME"'
  if [ -n "\$agent_differs" ]; then
    hub_unset=\$(for name in \$agent_vars; do printf ',"-u","%s"' "\$name"; done)
  fi
  hub_program="\\"/usr/bin/env\\"\$hub_unset,\$hub_program"
  RIVER_PILOT_HUB_COMMAND="[\$hub_program]"
  RIVER_PILOT_CONFIG_DIR="\$HOME/.config/river-pilot"
  XDG_DATA_HOME="\$HOME/.local/share/river-pilot-attached"
  unset RIVER_PILOT_DATA_DIR
  export RIVER_PILOT_HUB_COMMAND RIVER_PILOT_CONFIG_DIR XDG_DATA_HOME
  installed_build=\$(env \$agent_unset "\$installed" daemon status 2>/dev/null | sed -n 's/.*"build":"daemon \\([0-9]\\{6\\}-[0-9a-f]\\{8\\}\\)".*/\\1/p' || true)
  installed_commit=\${installed_build#*-}
  if [ -z "\$installed_build" ]; then
    echo "river-pilot: WARNING: the installed daemon (\$installed) did not report its build; this dev build (\$dev_build) attaches to it unchecked" >&2
  elif ! git -C "\$repo" cat-file -e "\$installed_commit^{commit}" 2>/dev/null; then
    echo "river-pilot: WARNING: the installed daemon's build \$installed_build is not in \$repo; fetch to compare it with this dev build (\$dev_build)" >&2
  elif [ "\$dev_dirty" = 1 ] || ! git -C "\$repo" merge-base --is-ancestor "\$dev_commit" "\$installed_commit"; then
    echo "river-pilot: WARNING: this dev build (\$dev_build) has code the installed daemon (\$installed_build) lacks; its window attaches anyway, and calls that daemon does not know fail. \\\`river-pilot --dev-daemon\\\` runs this build's own daemon." >&2
  fi
  echo "river-pilot: attached to the installed daemon (\$installed)" >&2
elif [ "\$dev_daemon" != 1 ]; then
  echo "river-pilot: no installed River Pilot (\$agent); running this build's own daemon" >&2
fi
project=\$(cd "\${1:-.}" && pwd)
umask 077
log_dir="\${XDG_STATE_HOME:-\$HOME/.local/state}/river-pilot"
mkdir -p "\$log_dir"
date -u >> "\$log_dir/launch.log"
(RIVER_PILOT_CLI=1 RUST_BACKTRACE=1 "\$dev_bin" "\$project" >> "\$log_dir/launch.log" 2>&1 &)
echo "River Pilot startup log: \$log_dir/launch.log"
`;
}

/**
 * The `river-pilot` launcher `just install-cli` writes on Linux for the dev
 * binary `bin`, with the daemon builds `river-pilot daemon install` uploads in
 * `daemons`.
 *
 * Its window attaches to the installed daemon the `river-pilot-daemon.service`
 * user unit runs (`river-pilot-installer install --daemon`), with that daemon's
 * config and store. `--dev-daemon` (or `RIVER_PILOT_DEV_DAEMON=1`) runs the dev
 * build's own daemon and state instead, as does a machine with no
 * installed daemon.
 */
export function linuxLauncher({ bin, daemons }) {
  return `#!/bin/sh
set -eu
dev_bin=${quoted(bin)}
RIVER_PILOT_DAEMON_DIR=\${RIVER_PILOT_DAEMON_DIR:-${quoted(daemons)}}
export RIVER_PILOT_DAEMON_DIR
dev_daemon=\${RIVER_PILOT_DEV_DAEMON:-0}
if [ "\${1:-}" = --dev-daemon ]; then dev_daemon=1; shift; fi
# Where river-pilot-installer puts it and its systemd unit runs it, whatever
# XDG_DATA_HOME says.
daemon_bin="\$HOME/.local/share/river-pilot/daemon/current/river-pilot-daemon"
installed=
if [ "\$dev_daemon" != 1 ] && [ -x "\$daemon_bin" ]; then installed=\$daemon_bin; fi
if [ -n "\$installed" ]; then
  RIVER_PILOT_CONFIG_DIR="\${XDG_CONFIG_HOME:-\$HOME/.config}/river-pilot"
  export RIVER_PILOT_CONFIG_DIR
  # This machine's daemon is the installed one: its own commands act on it.
  # Commands that name another host stay with this build, which carries the
  # daemon builds 'daemon install' uploads.
  if [ "\${1:-}" = daemon ]; then
    case "\$#:\${2:-}" in
      2:run | 2:start | 2:stop | 2:status | 2:attach | 2:link | *:send | *:cli)
        shift
        exec "\$installed" "\$@"
        ;;
    esac
  fi
fi
case "\${1:-}" in
  daemon) exec "\$dev_bin" "\$@";;
esac
if [ -n "\$installed" ]; then wanted_on="the installed daemon"; else wanted_on="its own dev daemon"; fi
# Every source build shares one app identity and single-instance handoff,
# whichever checkout it came from; only the installed app has its own.
for pid in \$(pgrep -u "\$(id -u)" -x river-pilot 2>/dev/null || true); do
  # A window runs the river-pilot binary itself; this launcher, also named river-pilot,
  # runs under a shell.
  case "\$(readlink "/proc/\$pid/exe" 2>/dev/null || true)" in
    "\$HOME/.local/lib/river-pilot/"* | "") continue ;;
    # A rebuilt binary still runs, named "<path> (deleted)".
    */river-pilot | */river-pilot" (deleted)") ;;
    *) continue ;;
  esac
  case " \$(tr '\\0' ' ' < "/proc/\$pid/cmdline" 2>/dev/null || true)" in *" daemon "*) continue;; esac
  if tr '\\0' '\\n' < "/proc/\$pid/environ" 2>/dev/null | grep -q '^RIVER_PILOT_HUB_COMMAND='; then
    running_on="the installed daemon"
  else
    running_on="its own dev daemon"
  fi
  if [ "\$running_on" != "\$wanted_on" ]; then
    echo "river-pilot: the dev River Pilot is already running on \$running_on, and this launch asks for \$wanted_on; quit it, then run this again" >&2
    exit 1
  fi
done
if [ -n "\$installed" ]; then
  # The dev window marks itself RIVER_PILOT_DEV=1, and keeps its own data under
  # its own XDG_DATA_HOME; the installed daemon's program must inherit
  # neither, or it would name the dev daemon's socket, or a data directory
  # that is not the installed daemon's, to the window that follows its
  # deletion of local history (\`river-pilot-daemon dirs\`).
  RIVER_PILOT_HUB_COMMAND="[\\"/usr/bin/env\\",\\"-u\\",\\"RIVER_PILOT_DEV\\",\\"-u\\",\\"XDG_DATA_HOME\\",\\"\$(printf %s "\$installed" | sed 's/[\\\\"]/\\\\&/g')\\",\\"link\\"]"
  XDG_DATA_HOME="\$HOME/.local/share/river-pilot-attached"
  unset RIVER_PILOT_DATA_DIR
  export RIVER_PILOT_HUB_COMMAND XDG_DATA_HOME
  echo "river-pilot: attached to the installed daemon (\$installed)" >&2
elif [ "\$dev_daemon" != 1 ]; then
  echo "river-pilot: no installed daemon (\$daemon_bin); running this build's own daemon" >&2
fi
project=\$(cd "\${1:-.}" && pwd)
umask 077
log_dir="\${XDG_STATE_HOME:-\$HOME/.local/state}/river-pilot"
mkdir -p "\$log_dir"
date -u >> "\$log_dir/launch.log"
detach=
if command -v setsid >/dev/null 2>&1; then detach=setsid; fi
(RIVER_PILOT_CLI=1 RUST_BACKTRACE=1 \$detach "\$dev_bin" "\$project" >> "\$log_dir/launch.log" 2>&1 &)
echo "River Pilot startup log: \$log_dir/launch.log"
`;
}

/** Writes the launcher for the dev app at `app` to `path`. */
export function installLauncher(app, path) {
  const git = (...args) => execFileSync('git', ['-C', repo, ...args], { encoding: 'utf8' }).trim();
  const text =
    process.platform === 'darwin'
      ? launcher({
          app,
          repo,
          commit: git('rev-parse', 'HEAD'),
          dirty: git('status', '--porcelain', '--untracked-files=no') !== '',
        })
      : linuxLauncher({ bin: app, daemons: daemonBinaries() });
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, text);
  chmodSync(path, 0o755);
}

if (process.argv[1] === import.meta.filename) {
  const [app, path] = process.argv.slice(2);
  if (!app || !path)
    throw new Error('usage: node scripts/cli-launcher.mjs <River Pilot.app> <launcher path>');
  installLauncher(app, path);
  console.log(`installed ${path}`);
}
