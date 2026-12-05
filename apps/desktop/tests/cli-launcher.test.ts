import { execFileSync, spawnSync } from 'node:child_process';
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { beforeEach, expect, it } from 'vitest';
import { launcher } from '../scripts/cli-launcher.mjs';

let root: string;
let repo: string;
let commits: string[];
let installed: string;

function executable(path: string, body: string) {
  mkdirSync(join(path, '..'), { recursive: true });
  writeFileSync(path, `#!/bin/sh\n${body}\n`);
  chmodSync(path, 0o755);
}

function git(...args: string[]) {
  return execFileSync(
    'git',
    [
      '-C',
      repo,
      '-c',
      'user.name=t',
      '-c',
      'user.email=t@t',
      '-c',
      'commit.gpgsign=false',
      ...args,
    ],
    { encoding: 'utf8' },
  ).trim();
}

function agent(program: string) {
  const path = join(root, 'home/Library/LaunchAgents/ai.river.pilot.daemon.plist');
  mkdirSync(join(path, '..'), { recursive: true });
  writeFileSync(
    path,
    `<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>ai.river.pilot.daemon</string>
	<key>ProgramArguments</key>
	<array>
		<string>${program}</string>
		<string>daemon</string>
		<string>run</string>
	</array>
</dict>
</plist>
`,
  );
}

function installedAt(commit: string) {
  executable(
    installed,
    `if [ "$1 $2" = "daemon status" ]; then echo '{"build":"daemon 261119-${commit.slice(0, 8)}","running":true}'; exit 0; fi
printf '%s %s\\n' "$*" "\${XDG_CONFIG_HOME:-unset}" >> "${root}/installed-ran"`,
  );
}

function run(commit: string, args: string[], env: Record<string, string> = {}, status = 0) {
  const path = join(root, 'river-pilot');
  writeFileSync(path, launcher({ app: join(root, 'Dev.app'), repo, commit, dirty: false }));
  const result = spawnSync('sh', [path, ...args], {
    cwd: root,
    encoding: 'utf8',
    env: { PATH: `${join(root, 'bin')}:${process.env.PATH}`, HOME: join(root, 'home'), ...env },
  });
  expect(result.status, result.stderr).toBe(status);
  return result.stderr;
}

/** How the hub command runs the installed daemon's program from a clean shell: never with the window's data directory. */
const clean = ['/usr/bin/env', '-u', 'XDG_DATA_HOME'];

async function devRan(): Promise<{
  hub: string;
  args: string;
  config: string;
  data: string;
  dataDir: string;
}> {
  const path = join(root, 'dev-ran');
  for (let waited = 0; !existsSync(path) && waited < 5000; waited += 20) {
    await new Promise((done) => setTimeout(done, 20));
  }
  const [hub, args, config, data, dataDir] = readFileSync(path, 'utf8').split('\n');
  return { hub, args, config, data, dataDir };
}

beforeEach(() => {
  // Resolved: the launcher, spawned with no PWD, names its directory as getcwd() does, and
  // macOS's tmpdir lies under /var, a link to /private/var.
  root = realpathSync(mkdtempSync(join(tmpdir(), 'river-pilot-cli-')));
  repo = join(root, 'repo');
  mkdirSync(repo);
  git('init', '-q');
  commits = ['older', 'newer'].map((message) => {
    git('commit', '-q', '--allow-empty', '-m', message);
    return git('rev-parse', 'HEAD');
  });
  installed = join(root, "Installed River Pilot's.app/Contents/MacOS/river-pilot");
  executable(
    join(root, 'bin/ps'),
    `out="${root}/ps-out"
[ -f "$out" ] || exit 0
case "$1" in
  -axo) awk -F '\\t' '{ print "  " $1 " " $2 }' "$out" ;;
  -p) pid=$2; shift 2; case "$*" in *command=*) field=3 ;; *) field=2 ;; esac
    awk -F '\\t' -v pid="$pid" -v field="$field" '$1 == pid { print $field }' "$out" ;;
esac`,
  );
  executable(
    join(root, 'Dev.app/Contents/MacOS/river-pilot'),
    `printf '%s\\n%s\\n%s\\n%s\\n%s\\n' "\${RIVER_PILOT_HUB_COMMAND:-}" "$*" "\${RIVER_PILOT_CONFIG_DIR:-}" "\${XDG_DATA_HOME:-}" "\${RIVER_PILOT_DATA_DIR:-}" > "${root}/dev-ran.tmp" && mv "${root}/dev-ran.tmp" "${root}/dev-ran"`,
  );
});

it('attaches the dev window to the installed daemon the login agent runs, without a warning when that daemon has the dev commit', async () => {
  installedAt(commits[1]);
  agent(installed.replaceAll("'", '&apos;'));
  const stderr = run(commits[0], ['repo']);
  expect(stderr).not.toContain('WARNING');
  expect(stderr).toContain(`attached to the installed daemon (${installed})`);
  const { hub, args, config, data } = await devRan();
  expect(JSON.parse(hub)).toEqual([...clean, installed, 'daemon', 'link']);
  expect(args).toBe(repo);
  expect(config).toBe(join(root, 'home/.config/river-pilot'));
  expect(data).toBe(join(root, 'home/.local/share/river-pilot-attached'));
});

it("reaches the installed daemon with the login agent's directories, and keeps the shell's data dir from the window", async () => {
  installedAt(commits[1]);
  agent(installed);
  run(commits[0], ['repo'], {
    XDG_STATE_HOME: join(root, 'elsewhere'),
    RIVER_PILOT_DATA_DIR: join(root, 'elsewhere'),
  });
  const unset = [
    'XDG_RUNTIME_DIR',
    'XDG_STATE_HOME',
    'XDG_CONFIG_HOME',
    'XDG_DATA_HOME',
    'RIVER_PILOT_CONFIG_DIR',
    'RIVER_PILOT_DATA_DIR',
  ].flatMap((name) => ['-u', name]);
  const ran = await devRan();
  expect(JSON.parse(ran.hub)).toEqual(['/usr/bin/env', ...unset, installed, 'daemon', 'link']);
  expect(ran.dataDir).toBe('');
});

it("names the installed daemon's own data directory, never the window's, to the window that follows its deletion", async () => {
  installedAt(commits[1]);
  agent(installed);
  run(commits[0], ['repo']);
  const { hub, data } = await devRan();
  const argv: string[] = JSON.parse(hub);
  expect(argv.at(-1)).toBe('link');
  // The installed program resolves its data directory as the daemon does.
  executable(
    installed,
    `[ "$1 $2" = "daemon dirs" ] && printf '%s' "\${XDG_DATA_HOME:-$HOME/.local/share}/river-pilot"`,
  );
  const home = join(root, 'home');
  const dirs = execFileSync(argv[0], [...argv.slice(1, -1), 'dirs'], {
    encoding: 'utf8',
    env: { PATH: process.env.PATH, HOME: home, XDG_DATA_HOME: data },
  });
  expect(data).toBe(join(home, '.local/share/river-pilot-attached'));
  expect(dirs).toBe(join(home, '.local/share/river-pilot'));
});

/** What `ps` lists: each process's executable and its command line with its environment. */
function processes(...listed: [string, string][]) {
  writeFileSync(
    join(root, 'ps-out'),
    listed.map(([comm, command], index) => `${100 + index}\t${comm}\t${command}\n`).join(''),
  );
}

it('attaches when only the installed app, this launcher and its own process scan are running', async () => {
  installedAt(commits[1]);
  agent(installed);
  processes(
    [installed, `${installed} HOME=/h`],
    [installed, `${installed} daemon run HOME=/h`],
    ['/bin/sh', '/bin/sh /h/.local/bin/river-pilot . HOME=/h'],
    ['awk', 'awk -v installed=/Applications/River Pilot.app/Contents/MacOS/river-pilot HOME=/h'],
  );
  run(commits[0], ['repo']);
  expect(JSON.parse((await devRan()).hub)).toEqual([...clean, installed, 'daemon', 'link']);
});

it('ignores desktop test apps, which take no single-instance handoff', async () => {
  installedAt(commits[1]);
  agent(installed);
  const test = '/other/target/river-pilot-desktop-tests/debug/river-pilot';
  processes([test, `${test} RIVER_PILOT_DATA_DIR=/t RIVER_PILOT_TEST_MODE=1`]);
  run(commits[0], ['repo']);
  expect(JSON.parse((await devRan()).hub)).toEqual([...clean, installed, 'daemon', 'link']);
});

it('refuses to switch a running dev window between daemons, wherever its checkout is', () => {
  installedAt(commits[1]);
  agent(installed);
  const app = join(root, 'Work Projects/Dev.app/Contents/MacOS/river-pilot');
  processes([app, `${app} /work RIVER_PILOT_HUB_COMMAND=[] HOME=/h`], [app, `${app} daemon run HOME=/h`]);
  expect(run(commits[1], ['--dev-daemon', 'repo'], {}, 1)).toContain(
    'already running on the installed daemon, and this launch asks for its own dev daemon',
  );
  const test = '/other/target/river-pilot-desktop-tests/debug/river-pilot';
  processes(
    [installed, `${installed} HOME=/h`],
    [test, `${test} RIVER_PILOT_HUB_COMMAND=["proxy"] RIVER_PILOT_DATA_DIR=/t RIVER_PILOT_TEST_MODE=1`],
    ['/other/target/debug/river-pilot', '/other/target/debug/river-pilot /work HOME=/h'],
  );
  expect(run(commits[1], ['repo'], {}, 1)).toContain(
    'already running on its own dev daemon, and this launch asks for the installed daemon',
  );
  expect(existsSync(join(root, 'dev-ran'))).toBe(false);
});

it('warns, naming both builds, when the dev build has commits the installed daemon lacks', async () => {
  installedAt(commits[0]);
  agent(installed);
  const stderr = run(commits[1], ['repo']);
  expect(stderr).toContain(
    `WARNING: this dev build (${commits[1].slice(0, 8)}) has code the installed daemon (261119-${commits[0].slice(0, 8)}) lacks`,
  );
  expect(JSON.parse((await devRan()).hub)).toEqual([...clean, installed, 'daemon', 'link']);
});

it("sends daemon commands to the installed binary, with the login agent's config", () => {
  installedAt(commits[1]);
  agent(installed);
  run(commits[1], ['daemon', 'stop'], { XDG_CONFIG_HOME: join(root, 'elsewhere') });
  expect(readFileSync(join(root, 'installed-ran'), 'utf8')).toBe('daemon stop unset\n');
  expect(existsSync(join(root, 'dev-ran'))).toBe(false);
});

// What a peer link runs at the far end (`install::daemon_script` in
// crates/daemon/src/install.rs), as its template reads, on a host where the
// app's launcher is the installed River Pilot: the launcher's installed daemon,
// whatever dev overrides the session's login files export.
it('keeps the far end of a host link on the installed daemon despite remote dev overrides', () => {
  installedAt(commits[1]);
  agent(installed.replaceAll("'", '&apos;'));
  const path = join(root, 'home/.local/bin/river-pilot');
  mkdirSync(join(path, '..'), { recursive: true });
  writeFileSync(
    path,
    launcher({ app: join(root, 'Dev.app'), repo, commit: commits[1], dirty: false }),
  );
  chmodSync(path, 0o755);
  const source = readFileSync(
    new URL('../../../crates/daemon/src/install.rs', import.meta.url),
    'utf8',
  );
  const devUnset = source.match(/const DAEMON_BRIDGE_DEV_UNSET: &str =\s+"([^"]+)";/)?.[1];
  const unset = source.match(/const DAEMON_BRIDGE_UNSET: &str =\s+"([^"]+)";/)?.[1];
  const data = source.match(/const DATA: &str =\s+r#"([\s\S]*?)"#;/)?.[1];
  const body = source.match(/fn daemon_script_with[\s\S]*?r#"(user_runtime="\{user_runtime\}"[\s\S]*?)"#/)?.[1];
  if (!devUnset || !unset || !data || !body) {
    throw new Error('The link bridge template was not found in crates/daemon/src/install.rs');
  }
  const remote = body
    .replaceAll('{DAEMON_BRIDGE_DEV_UNSET}', devUnset)
    .replaceAll('{DAEMON_BRIDGE_UNSET}', unset)
    .replaceAll('{data}', data)
    .replaceAll('{slug}', 'river-pilot')
    .replaceAll('{daemon}', 'river-pilot-daemon')
    .replaceAll('{cli}', 'river-pilot')
    .replaceAll('{unit}', 'river-pilot-daemon.service')
    .replaceAll('{fallback}', '')
    .replaceAll('{{', '{')
    .replaceAll('}}', '}')
    .replaceAll('{args}', 'link')
    .replaceAll('{app_bin}', join(root, 'Missing.app/Contents/MacOS/river-pilot'))
    .replaceAll('{user_runtime}', join(root, 'missing-runtime-dir'));
  // A session that reaches no user manager, never this machine's own.
  const bin = join(root, 'no-user-manager');
  mkdirSync(bin, { recursive: true });
  writeFileSync(join(bin, 'systemctl'), '#!/bin/sh\necho "Failed to connect to bus" >&2\nexit 1\n');
  chmodSync(join(bin, 'systemctl'), 0o755);
  const result = spawnSync('sh', ['-c', remote], {
    encoding: 'utf8',
    env: {
      PATH: `${bin}:${process.env.PATH}`,
      HOME: join(root, 'home'),
      RIVER_PILOT_DEV_DAEMON: '1',
      RIVER_PILOT_DEV: '1',
      RIVER_PILOT_DATA_DIR: join(root, 'dev-store'),
      XDG_CONFIG_HOME: join(root, 'dev-config'),
    },
  });
  expect(result.status, result.stderr).toBe(0);
  expect(readFileSync(join(root, 'installed-ran'), 'utf8')).toBe('daemon link unset\n');
  expect(existsSync(join(root, 'dev-ran'))).toBe(false);
});

it('runs the dev build its own daemon only on request', async () => {
  installedAt(commits[1]);
  agent(installed);
  run(commits[1], ['--dev-daemon', 'repo']);
  expect(await devRan()).toEqual({ hub: '', args: repo, config: '', data: '', dataDir: '' });
  run(commits[1], ['daemon', 'stop'], { RIVER_PILOT_DEV_DAEMON: '1' });
  expect((await devRan()).args).toBe('daemon stop');
  expect(existsSync(join(root, 'installed-ran'))).toBe(false);
});

it('falls back to the dev daemon with a note on a Mac with no installed River Pilot', async () => {
  const stderr = run(commits[1], ['repo']);
  expect(stderr).toContain('no installed River Pilot');
  expect(await devRan()).toEqual({ hub: '', args: repo, config: '', data: '', dataDir: '' });
});
