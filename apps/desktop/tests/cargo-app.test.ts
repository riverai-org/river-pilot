import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, readFileSync } from 'node:fs';
import { basename } from 'node:path';
import { beforeEach, expect, it, vi } from 'vitest';
import {
  buildDaemonBinaries,
  buildDesktopApp,
  DEV_IDENTIFIER,
  desktopAppPath,
  desktopTestBinary,
} from '../scripts/cargo-app.mjs';

vi.mock('node:child_process', async (original) => ({
  ...(await original<typeof import('node:child_process')>()),
  execFileSync: vi.fn(),
}));
vi.mock('node:fs', async (original) => ({
  ...(await original<typeof import('node:fs')>()),
  copyFileSync: vi.fn(),
  existsSync: vi.fn(() => false),
  mkdirSync: vi.fn(),
  readFileSync: vi.fn(),
}));
beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(execFileSync).mockReturnValue(
    JSON.stringify({ target_directory: '/tmp/cargo-output' }),
  );
});

it('builds every dev app under its own identity, apart from the installed River Pilot', () => {
  expect(DEV_IDENTIFIER).toBe('ai.river.pilot.dev');
  expect(DEV_IDENTIFIER).not.toBe('ai.river.pilot');
});

it('refuses to rebuild the bundle the login daemon still runs from', () => {
  vi.mocked(existsSync).mockReturnValueOnce(true);
  vi.mocked(readFileSync).mockReturnValueOnce(
    `<plist><dict><key>Label</key><string>ai.river.pilot.daemon</string><key>ProgramArguments</key><array><string>/tmp/cargo-output/debug/bundle/macos/River Pilot.app/Contents/MacOS/river-pilot</string><string>daemon</string></array></dict></plist>`,
  );
  expect(() => buildDesktopApp('darwin')).toThrow(/open the installed River Pilot once/);
  expect(vi.mocked(execFileSync).mock.calls.map(([command]) => command)).toEqual([
    'cargo',
    'launchctl',
  ]);
});

it('refuses while launchd still runs the bundle after a half-finished repair', () => {
  vi.mocked(existsSync).mockReturnValueOnce(true);
  vi.mocked(readFileSync).mockReturnValueOnce(
    `<key>ProgramArguments</key><array><string>/Applications/River Pilot.app/Contents/MacOS/river-pilot</string></array>`,
  );
  vi.mocked(execFileSync).mockImplementation((command) =>
    command === 'launchctl'
      ? '\tprogram = /tmp/cargo-output/debug/bundle/macos/River Pilot.app/Contents/MacOS/river-pilot\n'
      : JSON.stringify({ target_directory: '/tmp/cargo-output' }),
  );
  expect(() => buildDesktopApp('darwin')).toThrow(/launchd.*open the installed River Pilot once/);
  expect(vi.mocked(execFileSync).mock.calls.map(([command]) => command)).toEqual([
    'cargo',
    'launchctl',
  ]);
});

it('rebuilds while the login daemon runs the installed app', () => {
  vi.mocked(existsSync).mockReturnValueOnce(true);
  vi.mocked(readFileSync).mockReturnValueOnce(
    `<key>ProgramArguments</key><array><string>/Applications/River Pilot.app/Contents/MacOS/river-pilot</string></array>`,
  );
  buildDesktopApp('darwin');
  expect(vi.mocked(execFileSync).mock.calls.at(-1)?.[1]).toContain('tauri');
});

it('bundles the daemon helpers in the desktop app before Tauri signs it', () => {
  buildDesktopApp('darwin');
  const calls = vi.mocked(execFileSync).mock.calls;
  expect(calls.slice(-2).map(([command, args]) => [command, args])).toEqual([
    ['pnpm', ['run', 'build']],
    [
      'pnpm',
      [
        'exec',
        'tauri',
        'build',
        '--debug',
        '--bundles',
        'app',
        '--config',
        JSON.stringify({
          identifier: 'ai.river.pilot.dev',
          bundle: {
            resources: {
              '/tmp/cargo-output/river-pilot-daemon/bundle/': 'daemon/',
            },
            macOS: { signingIdentity: '-' },
          },
        }),
      ],
    ],
  ]);
  expect(vi.mocked(copyFileSync).mock.calls.map((call) => call[1])).toEqual([
    '/tmp/cargo-output/river-pilot-daemon/bundle/linux-aarch64/river-pilot-daemon',
    '/tmp/cargo-output/river-pilot-daemon/bundle/linux-x86_64/river-pilot-daemon',
  ]);
  expect(Math.max(...vi.mocked(copyFileSync).mock.invocationCallOrder)).toBeLessThan(
    vi.mocked(execFileSync).mock.invocationCallOrder.at(-1)!,
  );
});

it('builds the bare binary on Linux, with the daemon builds its launcher names', () => {
  buildDesktopApp('linux');
  const calls = vi.mocked(execFileSync).mock.calls;
  expect(calls.map(([command]) => command)).not.toContain('launchctl');
  expect(calls.slice(-2).map(([command, args]) => [command, args])).toEqual([
    ['pnpm', ['run', 'build']],
    [
      'pnpm',
      [
        'exec',
        'tauri',
        'build',
        '--debug',
        '--no-bundle',
        '--config',
        JSON.stringify({ identifier: 'ai.river.pilot.dev' }),
      ],
    ],
  ]);
  expect(vi.mocked(copyFileSync).mock.calls.map((call) => call[1])).toEqual([
    '/tmp/cargo-output/river-pilot-daemon/bundle/linux-aarch64/river-pilot-daemon',
    '/tmp/cargo-output/river-pilot-daemon/bundle/linux-x86_64/river-pilot-daemon',
  ]);
  expect(desktopAppPath('/tmp/cargo-output', 'linux')).toBe('/tmp/cargo-output/debug/river-pilot');
});

it('builds the native test app with Cargo in an isolated target directory', () => {
  expect(desktopTestBinary({ build: true })).toBe(
    '/tmp/cargo-output/river-pilot-desktop-tests/debug/river-pilot',
  );
  const calls = vi.mocked(execFileSync).mock.calls;
  expect(calls.map(([command, args]) => [command, args])).toEqual([
    ['cargo', ['metadata', '--no-deps', '--format-version', '1']],
    ['pnpm', ['run', 'build']],
    [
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
    ],
  ]);
  for (const call of calls.slice(1))
    expect(call[2]).toMatchObject({
      env: {
        CARGO_TARGET_DIR: '/tmp/cargo-output/river-pilot-desktop-tests',
        VITE_DESKTOP_TEST: '1',
        RUSTC_WRAPPER: '',
      },
    });
});

it('resolves no-build outputs without invoking a builder or querying Bazel', () => {
  expect(desktopTestBinary({ build: false })).toBe(
    '/tmp/cargo-output/river-pilot-desktop-tests/debug/river-pilot',
  );
  expect(
    vi
      .mocked(execFileSync)
      .mock.calls.every(([command, args]) => command === 'cargo' && args?.[0] === 'metadata'),
  ).toBe(true);
});

it('keeps both Linux daemon platforms and publishes binaries only after all builds succeed', () => {
  buildDaemonBinaries('/tmp/daemon-dev');
  const calls = vi.mocked(execFileSync).mock.calls;
  expect(calls.map(([command]) => basename(String(command)))).toEqual([
    'cargo',
    'rustup',
    'cargo',
    'cargo',
  ]);
  expect(calls.filter(([, args]) => args?.[0] === 'zigbuild')).toHaveLength(2);
  expect(vi.mocked(copyFileSync).mock.calls).toEqual([
    [
      '/tmp/cargo-output/river-pilot-daemon/aarch64-unknown-linux-gnu/debug/river-pilot-daemon',
      '/tmp/daemon-dev/linux-aarch64/river-pilot-daemon',
    ],
    [
      '/tmp/cargo-output/river-pilot-daemon/x86_64-unknown-linux-gnu/debug/river-pilot-daemon',
      '/tmp/daemon-dev/linux-x86_64/river-pilot-daemon',
    ],
  ]);
  expect(Math.min(...vi.mocked(copyFileSync).mock.invocationCallOrder)).toBeGreaterThan(
    Math.max(...vi.mocked(execFileSync).mock.invocationCallOrder),
  );
});

it('leaves installed daemon binaries alone if any Cargo build fails', () => {
  vi.mocked(execFileSync).mockImplementation((command, args) => {
    if (command === 'cargo' && args?.[0] === 'zigbuild') throw new Error('Cross-build failed');
    return JSON.stringify({ target_directory: '/tmp/cargo-output' });
  });
  expect(() => buildDaemonBinaries('/tmp/daemon-dev')).toThrow('Cross-build failed');
  expect(copyFileSync).not.toHaveBeenCalled();
});
