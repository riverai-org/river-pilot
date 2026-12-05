import { spawnSync } from 'node:child_process';
import { rmSync, writeFileSync } from 'node:fs';
import { chmod, mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { DAEMON_TEST_VARIABLES } from '../scripts/scenario-env.mjs';

// Throwaway ssh hosts for add-host.e2e.mjs: no ssh and no other machine.
// `RIVER_PILOT_SSH` is a stand-in that runs the remote command locally, sealed in
// a host of its own: a directory under the scenario's root as its HOME, its
// own runtime directory, a clean environment with no session bus, and
// stand-ins for every service manager ahead of PATH, so nothing it runs
// reaches this machine's user manager or the daemons it runs. Of the
// scenario's own variables only `DAEMON_TEST_VARIABLES` cross into it: a
// daemon there is a test run's, and shows the scenario's fixture machine
// name. The daemon build the app installs (`RIVER_PILOT_DAEMON_DIR`) is this
// build's daemon behind a script that reports its own hash as its version,
// as a real `river-pilot-daemon` does.

/** The hosts the stand-in reaches; any other destination does not resolve. */
export const THROWAWAY_HOSTS = ['box', 'tailnet-box'];

/** The page a Tailscale SSH check on `tailnet-box` asks to be approved at. */
export const TAILSCALE_CHECK = 'https://login.tailscale.com/a/river-pilot-e2e';

const SERVICE_MANAGERS = ['systemctl', 'systemd-run', 'launchctl', 'loginctl', 'busctl'];

function platform() {
  const arch = process.arch === 'arm64' ? 'aarch64' : 'x86_64';
  return `${process.platform === 'darwin' ? 'darwin' : 'linux'}-${arch}`;
}

const quote = (text) => `'${text.replaceAll("'", `'\\''`)}'`;

/** `DAEMON_TEST_VARIABLES` as `env` arguments. */
const testVariables = Object.entries(DAEMON_TEST_VARIABLES)
  .map(([name, value]) => `${name}=${quote(value)}`)
  .join(' ');

/**
 * Sets up the throwaway hosts under `root` for the app `binary`. Returns the
 * stand-in for ssh (`RIVER_PILOT_SSH`), the daemon builds (`RIVER_PILOT_DAEMON_DIR`),
 * and the folder of the hosts' homes (`RIVER_PILOT_TEST_HOSTS`).
 *
 * - `<root>/hosts/<name>` is each host's HOME, `<root>/r/<name>` its runtime directory.
 * - `<root>/hosts/tailnet-box.approved`, once written, approves its pending Tailscale SSH check.
 * - `<root>/hosts/start.hold`, while it exists, holds an install's start step.
 */
export async function throwawayHosts(root, binary) {
  const hosts = join(root, 'hosts');
  const bin = join(hosts, '.service-managers');
  await mkdir(bin, { recursive: true });
  for (const program of SERVICE_MANAGERS) {
    await writeFile(
      join(bin, program),
      `#!/bin/sh\necho 'Failed to connect to bus: No such file or directory (a throwaway host has no user manager)' >&2\nexit 1\n`,
      { mode: 0o755 },
    );
  }
  const ssh = join(hosts, '.ssh');
  // ssh's options come first, then the destination, then the command.
  await writeFile(
    ssh,
    `#!/bin/sh
for arg; do destination=$command; command=$arg; done
case "$destination" in
  ${THROWAWAY_HOSTS.join('|')}) ;;
  *) echo "ssh: Could not resolve hostname $destination: Name or service not known" >&2; exit 255;;
esac
hosts=${quote(hosts)}
if [ "$destination" = tailnet-box ] && [ ! -f "$hosts/tailnet-box.approved" ]; then
  printf '%s\\n' '# Tailscale SSH requires an additional check.' '# To authenticate, visit:' '#' '#     ${TAILSCALE_CHECK}' >&2
  while [ ! -f "$hosts/tailnet-box.approved" ]; do sleep 0.1; done
fi
# River Pilot sends a script as its base64 (river_pilot_core::ssh::remote); an install's
# start step is told by what that decodes to.
case "$command" in "exec sh -c '"*) payload=\${command##* \\'}; script=$(printf %s "\${payload%\\'}" | base64 -d);; *) script=$command;; esac
case "$script" in *'ln -sfn'*) while [ -f "$hosts/start.hold" ]; do sleep 0.1; done;; esac
home="$hosts/$destination"
runtime=${quote(join(root, 'r'))}/"$destination"
mkdir -p "$home" "$runtime" "$home/user-runtime"
exec env -i HOME="$home" USER="\${USER:-river-pilot}" LOGNAME="\${LOGNAME:-river-pilot}" TMPDIR="\${TMPDIR:-/tmp}" \\
  PATH=${quote(bin)}:/usr/bin:/bin XDG_RUNTIME_DIR="$runtime" \\
  RIVER_PILOT_TEST_USER_RUNTIME_DIR="$home/user-runtime" ${testVariables} RIVER_PILOT_NO_BROWSER=1 \\
  sh -c "$command"
`,
    { mode: 0o755 },
  );
  const daemons = join(root, 'daemon-builds');
  await mkdir(join(daemons, platform()), { recursive: true });
  await writeDaemonBuild(daemons, binary);
  return { ssh, daemons, homes: hosts };
}

/**
 * Writes the daemon build the app installs: `binary`'s daemon, reporting
 * this file's hash as its version. `variant` makes another build.
 */
export async function writeDaemonBuild(daemons, binary, variant = '') {
  const path = join(daemons, platform(), 'river-pilot-daemon');
  await writeFile(
    path,
    `#!/bin/sh
# river-pilot-daemon on a throwaway host: this build's daemon (river-pilot daemon …).${variant ? ` ${variant}` : ''}
self=$( (sha256sum "$0" 2>/dev/null || shasum -a 256 "$0") | cut -c1-16)
case "\${1:-}" in
  # No swap-check: the install reads no published link level.
  help) exit 1 ;;
  start|status|stop) ${quote(binary)} daemon "$1" | sed "s/\\"version\\":\\"[^\\"]*\\"/\\"version\\":\\"daemon $self\\"/" ;;
  *) exec ${quote(binary)} daemon "$@" ;;
esac
`,
  );
  await chmod(path, 0o755);
}

/** Stops the daemon an install started on each throwaway host, if any did. */
export function stopThrowawayDaemons(env) {
  if (!env.RIVER_PILOT_SSH) return;
  // A check nobody approved would hold the stop.
  writeFileSync(join(env.RIVER_PILOT_TEST_HOSTS, 'tailnet-box.approved'), '');
  rmSync(join(env.RIVER_PILOT_TEST_HOSTS, 'start.hold'), { force: true });
  for (const host of THROWAWAY_HOSTS) {
    spawnSync(
      env.RIVER_PILOT_SSH,
      [
        host,
        'b="$HOME/.local/share/river-pilot/daemon/current/river-pilot-daemon"; [ -x "$b" ] && "$b" stop >/dev/null 2>&1 || true',
      ],
      { env: { ...process.env, ...env }, stdio: 'ignore', timeout: 30_000 },
    );
  }
}
