import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';

const app = resolve(import.meta.dirname, '..');
const repo = resolve(app, '../..');

function run(command, args, env = process.env) {
  return execFileSync(command, args, { cwd: app, env, stdio: 'inherit' });
}

function targetDirectory() {
  return JSON.parse(
    execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], {
      cwd: repo,
      encoding: 'utf8',
      // The workspace manifest listing outgrows the 1 MiB default.
      maxBuffer: 64 * 1024 * 1024,
      stdio: ['ignore', 'pipe', 'inherit'],
    }),
  ).target_directory;
}

/** The app identity every dev build runs under, apart from the installed River Pilot's. */
export const DEV_IDENTIFIER = 'ai.river.pilot.dev';

const LOGIN_AGENT = join(homedir(), 'Library/LaunchAgents/ai.river.pilot.daemon.plist');

/** The program the login daemon's agent plist names, or `undefined`. */
function agentPlistProgram() {
  if (!existsSync(LOGIN_AGENT)) return undefined;
  return readFileSync(LOGIN_AGENT, 'utf8')
    .match(/<key>ProgramArguments<\/key>\s*<array>\s*<string>([^<]*)<\/string>/)?.[1]
    ?.replaceAll('&lt;', '<')
    .replaceAll('&gt;', '>')
    .replaceAll('&quot;', '"')
    .replaceAll('&apos;', "'")
    .replaceAll('&amp;', '&');
}

/** The program launchd runs for the loaded login daemon job, or `undefined`. */
function loadedAgentProgram() {
  try {
    return execFileSync('launchctl', ['print', `gui/${process.getuid?.()}/ai.river.pilot.daemon`], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    }).match(/^\s*program = (.+)$/m)?.[1];
  } catch {
    return undefined;
  }
}

/**
 * Refuses to rebuild the bundle the login daemon runs, by its plist or by
 * launchd's loaded job. An older build registered it; rebuilt as a dev
 * build, launchd would start the dev daemon in the installed one's place.
 */
function refuseAgentOwnedBundle(bundle) {
  const executable = resolve(bundle, 'Contents/MacOS/river-pilot');
  for (const [source, program] of [
    [LOGIN_AGENT, agentPlistProgram()],
    ['launchd', loadedAgentProgram()],
  ]) {
    if (program && resolve(program) === executable) {
      throw new Error(
        `The login daemon (${source}) runs ${program}, the bundle this build replaces; open the installed River Pilot once (it rewrites its agent), then build again`,
      );
    }
  }
}

/**
 * Where `just desktop` puts the dev app: the `River Pilot.app` bundle on macOS,
 * the bare `river-pilot` binary on Linux, whose launcher names the daemon builds
 * (`daemonBinaries`) a bundle would carry in its resources.
 */
export function desktopAppPath(target = targetDirectory(), platform = process.platform) {
  return platform === 'darwin'
    ? join(target, 'debug', 'bundle', 'macos', 'River Pilot.app')
    : join(target, 'debug', 'river-pilot');
}

/** The daemon builds `river-pilot daemon install` uploads, one folder per platform. */
export function daemonBinaries(target = targetDirectory()) {
  return join(target, 'river-pilot-daemon', 'bundle');
}

export function buildDesktopApp(platform = process.platform) {
  const target = targetDirectory();
  if (platform === 'darwin') refuseAgentOwnedBundle(desktopAppPath(target, platform));
  const daemon = daemonBinaries(target);
  buildDaemonBinaries(daemon);
  run('pnpm', ['run', 'build']);
  if (platform !== 'darwin') {
    // Linux runs the binary in place; packages come from the release build.
    run('pnpm', [
      'exec',
      'tauri',
      'build',
      '--debug',
      '--no-bundle',
      '--config',
      JSON.stringify({ identifier: DEV_IDENTIFIER }),
    ]);
    return;
  }
  run('pnpm', [
    'exec',
    'tauri',
    'build',
    '--debug',
    '--bundles',
    'app',
    '--config',
    JSON.stringify({
      identifier: DEV_IDENTIFIER,
      bundle: {
        resources: { [`${daemon}/`]: 'daemon/' },
        macOS: { signingIdentity: '-' },
      },
    }),
  ]);
}

export function desktopTestBinary({ build }) {
  const target = join(targetDirectory(), 'river-pilot-desktop-tests');
  if (build) {
    const env = {
      ...process.env,
      CARGO_TARGET_DIR: target,
      VITE_DESKTOP_TEST: '1',
      RUSTC_WRAPPER: '',
      // The scenarios cover ChatGPT sign-in, which a build has only when
      // named (crates/core/build_settings.rs).
      RIVER_PILOT_PROVIDER_SIGNIN: process.env.RIVER_PILOT_PROVIDER_SIGNIN ?? 'openai',
    };
    run('pnpm', ['run', 'build'], env);
    run(
      'pnpm',
      [
        'exec',
        'tauri',
        'build',
        '--debug',
        '--no-bundle',
        '--features',
        'desktop-test',
        '--config',
        'src-tauri/tauri.test.conf.json',
      ],
      env,
    );
  }
  return join(target, 'debug', 'river-pilot');
}

export function buildDaemonBinaries(destination) {
  buildCrossBinaries('river-pilot-daemon', destination, [
    ['linux-aarch64', 'aarch64-unknown-linux-gnu'],
    ['linux-x86_64', 'x86_64-unknown-linux-gnu'],
  ]);
}

function buildCrossBinaries(name, destination, targets) {
  const target = join(targetDirectory(), name);
  const env = { ...process.env, CARGO_TARGET_DIR: target, RUSTC_WRAPPER: '' };
  run('rustup', ['target', 'add', ...targets.map((entry) => entry[1])]);
  for (const [platform, triple] of targets) {
    console.log(`Building ${name} for ${platform} with Cargo`);
    const linux = platform.startsWith('linux-');
    const args = ['--locked', '-p', name, '--target', linux ? `${triple}.2.31` : triple];
    if (linux) {
      // Needs `cargo install cargo-zigbuild` and Zig on PATH (docs/building.md).
      run('cargo', ['zigbuild', ...args], env);
    } else {
      run('cargo', ['build', ...args], env);
    }
  }
  for (const [platform, triple] of targets) {
    const directory = join(destination, platform);
    mkdirSync(directory, { recursive: true });
    copyFileSync(join(target, triple, 'debug', name), join(directory, name));
  }
}
