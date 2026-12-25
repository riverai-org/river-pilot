import { spawn, spawnSync } from 'node:child_process';
import { closeSync, openSync } from 'node:fs';
import {
  access,
  appendFile,
  chmod,
  copyFile,
  mkdtemp,
  mkdir,
  realpath,
  rm,
  writeFile,
} from 'node:fs/promises';
import { once } from 'node:events';
import { tmpdir } from 'node:os';
import { basename, join, resolve } from 'node:path';
import { startFixtureServer } from './fixture-server.mjs';
import { runGuarded } from './focus-guard.mjs';
import { DAEMON_TEST_VARIABLES, scenarioEnvironment } from './scenario-env.mjs';
import { childPort } from './test-port.mjs';

const binary = process.env.RIVER_PILOT_TEST_BINARY;
if (!binary || !process.env.RIVER_PILOT_TEST_SPEC)
  throw new Error('Run desktop scenarios through pnpm run test:desktop');
// A startup-failure scenario names the fixture it breaks River Pilot with:
// tests/startup-failure-<fixture>.e2e.mjs.
const startupFailure = basename(process.env.RIVER_PILOT_TEST_SPEC).match(
  /^startup-failure-(.+)\.e2e\.mjs$/,
);
if (startupFailure) process.env.RIVER_PILOT_STARTUP_FAILURE = startupFailure[1];
const root = await realpath(await mkdtemp(join(tmpdir(), 'river-pilot-desktop-')));
const isolated = {
  ...scenarioEnvironment(process.env),
  HOME: join(root, 'home'),
  XDG_CONFIG_HOME: join(root, 'home', '.config'),
  XDG_DATA_HOME: join(root, 'home', '.local', 'share'),
  XDG_STATE_HOME: join(root, 'home', '.local', 'state'),
  XDG_CACHE_HOME: join(root, 'home', '.cache'),
  MESA_SHADER_CACHE_DISABLE: 'true',
  GIT_CONFIG_NOSYSTEM: '1',
  GIT_CONFIG_GLOBAL: join(root, 'gitconfig'),
  GIT_TEMPLATE_DIR: join(root, 'git-template'),
};
await mkdir(isolated.HOME);
await mkdir(isolated.GIT_TEMPLATE_DIR);
await writeFile(
  isolated.GIT_CONFIG_GLOBAL,
  '[user]\n  name = River Pilot Test\n  email = test@example.invalid\n[core]\n  hooksPath = /dev/null\n',
);
console.log(`Desktop test data: ${root}`);
const port = await childPort();
await mkdir(join(root, 'workspace'));
await mkdir('test-results', { recursive: true });
await writeFile(join(root, 'workspace', 'README.md'), '# Live document\n\nFirst revision.\n');
await writeFile(join(root, 'workspace', 'AGENTS.md'), '# Rules\n\nBe terse.\n');
await mkdir(join(root, 'workspace', '.agents', 'skills', 'demo-release'), { recursive: true });
await writeFile(
  join(root, 'workspace', '.agents', 'skills', 'demo-release', 'SKILL.md'),
  '---\nname: demo-release\ndescription: Release the demo service.\n---\n\nRun the release.\n',
);
for (const args of [
  ['init', '-b', 'trunk'],
  ['add', '-A'],
  [
    '-c',
    'user.name=River Pilot Test',
    '-c',
    'user.email=test@example.invalid',
    'commit',
    '-m',
    'fixture',
  ],
]) {
  const result = spawnSync('git', args, {
    cwd: join(root, 'workspace'),
    env: isolated,
    stdio: 'pipe',
    timeout: 10_000,
  });
  if (result.status !== 0) throw new Error(String(result.stderr));
}
for (const args of [
  ['clone', '--bare', join(root, 'workspace'), join(root, 'remote.git')],
  ['-C', join(root, 'workspace'), 'remote', 'add', 'origin', join(root, 'remote.git')],
]) {
  const result = spawnSync('git', args, {
    cwd: root,
    env: isolated,
    stdio: 'pipe',
    timeout: 10_000,
  });
  if (result.status !== 0) throw new Error(String(result.stderr));
}
const forge = Object.fromEntries(
  [41, 42].map((number) => {
    const url = `https://github.com/river-pilot/repo/pull/${number}`;
    return [
      url,
      {
        id: `PR_${number}`,
        url,
        number,
        title: `Change ${number}`,
        state: 'OPEN',
        isDraft: false,
        headRefName: `work/${number}`,
        headRefOid: `commit-${number}`,
        baseRefName: number === 42 ? 'work/41' : 'trunk',
        reviewDecision: 'APPROVED',
        mergeable: 'MERGEABLE',
        mergedAt: null,
        statusCheckRollup: [{ status: 'COMPLETED', conclusion: 'SUCCESS' }],
      },
    ];
  }),
);
await writeFile(join(root, 'forge.json'), JSON.stringify(forge));
await chmod('tests/fake-gh.mjs', 0o755);
const workspacePath = join(root, 'workspace');
// Specs whose app reaches its daemon through tests/link-proxy.mjs, which they black-hole or slow down.
const PROXIED_SPECS = [
  'attach.e2e.mjs',
  'stop-kill.e2e.mjs',
  'status-slot.e2e.mjs',
  'sidebar-intents.e2e.mjs',
  'turns-first.e2e.mjs',
];
// Specs whose hub links a second daemon, which stands in for another machine.
const PEER_SPECS = [
  'bad-wifi.e2e.mjs',
  'composer-toolbar-overflow.e2e.mjs',
  'finished-tool-output.e2e.mjs',
  'hosts.e2e.mjs',
  'link-budget.e2e.mjs',
  'host-glyph-column.e2e.mjs',
  'hosts-look.e2e.mjs',
  'peer-history.e2e.mjs',
  'peer-image.e2e.mjs',
  'peer-prs.e2e.mjs',
  'quiet-turn.e2e.mjs',
  'retire-flicker.e2e.mjs',
  'plan-review-list.e2e.mjs',
  'sidebar-order.e2e.mjs',
  'lost-create.e2e.mjs',
  'upgrade-from-release.e2e.mjs',
  'stall-paused.e2e.mjs',
  'stall-frozen.e2e.mjs',
  'stall-slow.e2e.mjs',
  'debug-thread.e2e.mjs',
  'mixed-version.e2e.mjs',
  'linked-sign-in.e2e.mjs',
  'linked-host-models.e2e.mjs',
  'shared-host.e2e.mjs',
];
if (process.env.RIVER_PILOT_STARTUP_FAILURE !== 'config-watcher') {
  const config = join(root, 'data', 'config');
  await mkdir(config, { recursive: true });
  const workspace = process.env.RIVER_PILOT_TEST_SPEC.endsWith('/workspace-setup.e2e.mjs')
    ? ''
    : `defaultWorkspace = ${JSON.stringify(workspacePath)}\n`;
  await writeFile(join(config, 'config.toml'), `${workspace}\n`);
}
const encoded = workspacePath.replace(/[^A-Za-z0-9]/g, '-').replace(/^-+/, '');
const codexSessions = join(root, 'codex-home', 'sessions', '2026', '09', '23');
await mkdir(codexSessions, { recursive: true });
await writeFile(
  join(codexSessions, 'rollout-2026-09-23T10-00-00-fixture.jsonl'),
  [
    { type: 'session_meta', payload: { session_id: 'fixture', cwd: workspacePath } },
    {
      type: 'response_item',
      payload: {
        type: 'message',
        role: 'user',
        content: [{ type: 'input_text', text: 'Imported: explain the README' }],
      },
    },
    {
      type: 'response_item',
      payload: {
        type: 'function_call',
        call_id: 'call_readme',
        name: 'shell',
        arguments: '{"command":["cat","README.md"]}',
      },
    },
    {
      type: 'response_item',
      payload: { type: 'function_call_output', call_id: 'call_readme', output: '# Live document' },
    },
    {
      type: 'response_item',
      payload: {
        type: 'message',
        role: 'assistant',
        content: [{ type: 'output_text', text: 'The README has one heading.' }],
      },
    },
  ]
    .map((line) => JSON.stringify(line))
    .join('\n') + '\n',
);
const cursorTranscripts = join(
  root,
  'cursor-home',
  'projects',
  encoded,
  'agent-transcripts',
  'abc',
);
await mkdir(cursorTranscripts, { recursive: true });
await writeFile(
  join(cursorTranscripts, 'abc.jsonl'),
  [
    {
      role: 'user',
      message: {
        content: [{ type: 'text', text: '<user_query>\nImported from Cursor\n</user_query>' }],
      },
    },
    { role: 'assistant', message: { content: [{ type: 'text', text: 'Cursor reply.' }] } },
    { type: 'turn_ended', status: 'success' },
  ]
    .map((line) => JSON.stringify(line))
    .join('\n') + '\n',
);
const cursorState = join(root, 'cursor-state.vscdb');
const cursorMetadata = spawnSync(
  'python3',
  [
    '-c',
    `
import json, sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    db.execute('CREATE TABLE composerHeaders (composerId TEXT PRIMARY KEY, value TEXT)')
    db.execute('INSERT INTO composerHeaders VALUES (?, ?)', ('abc', json.dumps({'name': 'Investigate Cursor rendering'})))
`,
    cursorState,
  ],
  { encoding: 'utf8', env: isolated, timeout: 10_000 },
);
if (cursorMetadata.status !== 0) {
  throw new Error(
    `Creating Cursor session metadata: ${cursorMetadata.error ?? cursorMetadata.stderr}`,
  );
}
const env = {
  ...isolated,
  ...DAEMON_TEST_VARIABLES,
  RIVER_PILOT_TEST_BINARY: binary,
  RIVER_PILOT_DATA_DIR: join(root, 'data'),
  RIVER_PILOT_CONFIG_DIR: join(root, 'data', 'config'),
  RIVER_PILOT_BACKGROUND: '1',
  RIVER_PILOT_CODEX_HOME: join(root, 'codex-home'),
  RIVER_PILOT_CURSOR_HOME: join(root, 'cursor-home'),
  RIVER_PILOT_CURSOR_STATE_DB: cursorState,
  RIVER_PILOT_CLAUDE_HOME: join(root, 'claude-home'),
  RIVER_PILOT_TEST_WORKSPACE: join(root, 'workspace'),
  RIVER_PILOT_CONFIG_POLICY__SHELL: 'ask',
  RIVER_PILOT_CONFIG_WORKTREES__BRANCH_PREFIX: 'river-pilot/',
  RIVER_PILOT_TEST_GH: resolve('tests/fake-gh.mjs'),
  RIVER_PILOT_TEST_ROOT: root,
  RIVER_PILOT_TEST_FORGE: join(root, 'forge.json'),
  RIVER_PILOT_PR_POLL_SECS: '1',
  RIVER_PILOT_TEST_PORT: String(port),
};
if (process.env.RIVER_PILOT_STARTUP_FAILURE) {
  await mkdir(env.RIVER_PILOT_DATA_DIR, { recursive: true });
  switch (process.env.RIVER_PILOT_STARTUP_FAILURE) {
    case 'webview-id':
      await writeFile(join(env.RIVER_PILOT_DATA_DIR, 'webview-id'), 'truncated-webview-id');
      break;
    case 'config-watcher':
      await writeFile(join(env.RIVER_PILOT_DATA_DIR, 'config'), 'preserve config data');
      break;
    case 'resume-setups':
      await mkdir(join(env.RIVER_PILOT_DATA_DIR, 'worktree-broken.json'));
      await writeFile(
        join(env.RIVER_PILOT_DATA_DIR, 'worktree-broken.json', 'keep'),
        'preserve setup data',
      );
      break;
    default:
      throw new Error(`Unknown RIVER_PILOT_STARTUP_FAILURE: ${process.env.RIVER_PILOT_STARTUP_FAILURE}`);
  }
}
// The daemon finds the old Mac store only with no RIVER_PILOT_DATA_DIR, and the app starts that daemon.
const legacyMove = process.env.RIVER_PILOT_TEST_SPEC.endsWith('/legacy-move.e2e.mjs');
if (legacyMove) {
  delete env.RIVER_PILOT_DATA_DIR;
  env.RIVER_PILOT_TEST_LEGACY_STORE = '1';
  env.RIVER_PILOT_TEST_LEGACY_GATE = join(root, 'legacy-copy.release');
}
// Twenty minutes of a service outage in four seconds: the daemon's retry
// clock runs 300 times faster for this spec.
if (process.env.RIVER_PILOT_TEST_SPEC.endsWith('/service-outage.e2e.mjs'))
  env.RIVER_PILOT_TEST_CLOCK_SCALE = '300';
if (process.env.RIVER_PILOT_TEST_SPEC.endsWith('/startup.e2e.mjs')) {
  env.RIVER_PILOT_TEST_STARTUP_GATE = join(root, 'startup.release');
}
if (process.env.RIVER_PILOT_STARTUP_SCENARIO) {
  const shell = join(root, 'slow-startup-shell');
  await writeFile(shell, '#!/bin/sh\n/bin/sleep 30\n', { mode: 0o700 });
  env.SHELL = shell;
  if (process.env.RIVER_PILOT_STARTUP_SCENARIO === 'cli') env.RIVER_PILOT_CLI = '1';
  else delete env.RIVER_PILOT_CLI;
}
/** `river-pilot-daemon` from another build when `variable` names one, else this build's. */
const daemonCommand = (variable) =>
  process.env[variable] ? [process.env[variable]] : [binary, 'daemon'];

/** Starts a daemon logging to `log`, a file descriptor, or to this process's output. */
function startLocalDaemon(env, log = 'inherit', command = daemonCommand('RIVER_PILOT_TEST_HUB_DAEMON')) {
  const [program, ...args] = command;
  const child = spawn(program, [...args, 'run'], { env, stdio: ['ignore', log, log] });
  child.on('exit', (code, signal) => {
    if (code !== 0) console.error(`local river-pilot-daemon exited: ${code ?? signal}`);
  });
  return child;
}

/**
 * The providers every scenario runs against, all on the fixture server at
 * `port`: OpenAI's Responses API and its listing, Anthropic's models from
 * the same listing on Messages, Gemini on Interactions, and a ChatGPT
 * sign-in last, so a signed-out account never takes a model. With `only`,
 * just the providers it names by id.
 */
function fixtureProviders(port, only) {
  const all = allFixtureProviders(port);
  if (!only) return all;
  return all
    .split(/(?=^\[\[providers\]\]$)/m)
    .filter((block) => only.some((id) => block.includes(`\nid = "${id}"\n`)))
    .join('');
}

function allFixtureProviders(port) {
  const base = `http://127.0.0.1:${port}`;
  return `[[providers]]
id = "openai"
name = "OpenAI"
api = "responses"
baseUrl = "${base}/v1"
credential = "env:OPENAI_API_KEY"

[providers.dialect]
reasoningScope = "openai"
cacheBreakpoints = true
annotations = true
hostedSearch = true
efforts = ["low", "medium", "high", "xhigh"]

[providers.models]
exceptOwnedBy = ["anthropic"]

[[providers]]
id = "anthropic"
name = "Anthropic"
api = "messages"
baseUrl = "${base}/v1"
auth = "x-api-key"
credential = "env:ANTHROPIC_API_KEY"

[providers.dialect]
hostedSearch = true
efforts = ["low", "medium", "high", "xhigh"]

[providers.models]
url = "${base}/v1/models"
ownedBy = ["anthropic"]

[[providers]]
id = "google"
name = "Google"
api = "interactions"
baseUrl = "${base}/v1beta"
auth = "x-goog-api-key"
credential = "env:GEMINI_API_KEY"

[providers.dialect]
efforts = ["low", "medium", "high"]

[[providers]]
id = "chatgpt"
name = "ChatGPT"
api = "responses"
baseUrl = "${base}/v1"
credential = "session:chatgpt"

[providers.models]
fixed = ["gpt-5.5"]

`;
}

const args = [
  'exec',
  'wdio',
  'run',
  'wdio.conf.mjs',
  ...process.argv.slice(2).filter((arg) => arg !== '--no-build' && arg !== '--'),
];
const fake = await startFixtureServer(process.execPath, ['tests/fake-responses.mjs', '0'], { env });
let status = 0;
let daemon;
let peer;
let peerEnv;
try {
  // Every provider is the fixture server; specs reach its test routes here.
  env.RIVER_PILOT_TEST_MODEL_URL = `http://127.0.0.1:${fake.port}/v1`;
  if (process.env.RIVER_PILOT_STARTUP_FAILURE !== 'config-watcher')
    await appendFile(join(root, 'data', 'config', 'config.toml'), fixtureProviders(fake.port));
  // The providers read their keys from these; the fixture server takes any.
  for (const name of ['OPENAI_API_KEY', 'ANTHROPIC_API_KEY', 'GEMINI_API_KEY']) {
    env[name] = 'fixture-key';
  }
  // Every scenario runs against this machine's daemon: the app is only a
  // client of it. The runner owns the daemon so it ends with the scenario.
  env.XDG_RUNTIME_DIR = join(root, 'run');
  await mkdir(env.XDG_RUNTIME_DIR, { recursive: true });
  if (PROXIED_SPECS.some((spec) => process.env.RIVER_PILOT_TEST_SPEC.endsWith(`/${spec}`))) {
    // The session goes through a proxy the spec can black-hole or slow down.
    const control = join(root, 'link');
    await mkdir(control, { recursive: true });
    env.RIVER_PILOT_TEST_LINK_CONTROL = control;
    env.RIVER_PILOT_HUB_COMMAND = JSON.stringify([
      process.execPath,
      resolve('tests/link-proxy.mjs'),
      control,
      binary,
      'daemon',
      'attach',
    ]);
  }
  if (PEER_SPECS.some((spec) => process.env.RIVER_PILOT_TEST_SPEC.endsWith(`/${spec}`))) {
    // A second daemon with its own store stands in for another machine;
    // the hub dials it through the proxy, which the spec can black-hole.
    const control = join(root, 'peer-link');
    await mkdir(control, { recursive: true });
    env.RIVER_PILOT_TEST_PEER_LINK_CONTROL = control;
    const peerRoot = join(root, 'peer');
    peerEnv = {
      ...env,
      RIVER_PILOT_DATA_DIR: join(peerRoot, 'data'),
      RIVER_PILOT_CONFIG_DIR: join(peerRoot, 'config', 'river-pilot'),
      XDG_CONFIG_HOME: join(peerRoot, 'config'),
      XDG_STATE_HOME: join(peerRoot, 'state'),
      RIVER_PILOT_LINK_STATS: '1',
      // Short on purpose: a unix socket path has 104 bytes on macOS, and
      // $TMPDIR there already spends most of them.
      XDG_RUNTIME_DIR: join(root, 'p'),
    };
    await mkdir(join(peerRoot, 'config', 'river-pilot'), { recursive: true });
    await mkdir(peerEnv.XDG_RUNTIME_DIR, { recursive: true });
    await mkdir(join(peerRoot, 'workspace', '.agents', 'skills', 'peer-release'), {
      recursive: true,
    });
    await writeFile(
      join(peerRoot, 'workspace', '.agents', 'skills', 'peer-release', 'SKILL.md'),
      '---\nname: peer-release\ndescription: Release from the peer.\n---\n\nRun it there.\n',
    );
    await writeFile(
      join(peerRoot, 'config', 'river-pilot', 'AGENTS.md'),
      '# Peer rules\n\nOnly the peer reads this.\n',
    );
    // A host whose providers differ from the hub's, as a linked VM lacks
    // the Mac's sign-ins and keys: OpenAI's and Google's, two, since a host
    // with one provider sends it every model.
    const peerProviders = process.env.RIVER_PILOT_TEST_SPEC.endsWith('/linked-host-models.e2e.mjs')
      ? fixtureProviders(fake.port, ['openai', 'google'])
      : fixtureProviders(fake.port);
    await writeFile(
      join(peerRoot, 'config', 'river-pilot', 'config.toml'),
      `defaultWorkspace = ${JSON.stringify(join(peerRoot, 'workspace'))}\n\n${peerProviders}`,
    );
    // The peer is a team's shared daemon, which the hub links to one way.
    if (process.env.RIVER_PILOT_TEST_SPEC.endsWith('/shared-host.e2e.mjs'))
      await writeFile(join(peerRoot, 'config', 'river-pilot', 'shared-daemon.toml'), 'enabled = true\n');
    env.RIVER_PILOT_TEST_PEER_WORKSPACE = join(peerRoot, 'workspace');
    const peerCommand = [
      process.execPath,
      resolve('tests/link-proxy.mjs'),
      control,
      process.execPath,
      resolve('tests/with-env.mjs'),
      `RIVER_PILOT_DATA_DIR=${peerEnv.RIVER_PILOT_DATA_DIR}`,
      `RIVER_PILOT_CONFIG_DIR=${peerEnv.RIVER_PILOT_CONFIG_DIR}`,
      `XDG_CONFIG_HOME=${peerEnv.XDG_CONFIG_HOME}`,
      `XDG_STATE_HOME=${peerEnv.XDG_STATE_HOME}`,
      `XDG_RUNTIME_DIR=${peerEnv.XDG_RUNTIME_DIR}`,
      ...daemonCommand('RIVER_PILOT_TEST_PEER_DAEMON'),
      'attach',
    ];
    await writeFile(
      join(root, 'data', 'config', 'hosts.toml'),
      `defaultHost = "peer"\n\n[[hosts]]\nname = "peer"\nworkspace = ${JSON.stringify(join(peerRoot, 'workspace'))}\ncommand = ${JSON.stringify(peerCommand)}\n`,
    );
  }
  if (process.env.RIVER_PILOT_TEST_SPEC.endsWith('/linked-sign-in.e2e.mjs')) {
    // The hub is signed in to a stand-in OAuth server on the fixture server,
    // which offers token exchange; the peer has never heard of it.
    const issuer = `http://127.0.0.1:${fake.port}/oauth`;
    await appendFile(
      join(root, 'data', 'config', 'config.toml'),
      `\n[signIns.stand-in]\nname = "Stand-in"\nissuer = "${issuer}"\nclientId = "river-pilot"\n`,
    );
    const signIns = join(root, 'data', 'sign-ins');
    await mkdir(signIns, { recursive: true });
    await writeFile(
      join(signIns, 'stand-in.json'),
      JSON.stringify({
        issuer,
        client_id: 'river-pilot',
        access_token: 'seed-access',
        refresh_token: 'seed-refresh',
        expires_at: 4102444800,
      }),
      { mode: 0o600 },
    );
    env.RIVER_PILOT_TEST_OAUTH = `http://127.0.0.1:${fake.port}`;
  }
  if (process.env.RIVER_PILOT_TEST_SPEC.endsWith('/add-host.e2e.mjs')) {
    // Settings installs River Pilot on throwaway ssh hosts: directories under the
    // root that a stand-in for ssh runs sealed sessions in.
    const { throwawayHosts } = await import(resolve('tests/throwaway-host.mjs'));
    const hosts = await throwawayHosts(root, binary);
    env.RIVER_PILOT_SSH = hosts.ssh;
    env.RIVER_PILOT_DAEMON_DIR = hosts.daemons;
    env.RIVER_PILOT_TEST_HOSTS = hosts.homes;
  }
  if (process.env.RIVER_PILOT_TEST_SPEC.endsWith('/upgrade-from-release.e2e.mjs')) {
    const { runReleasedDaemons } = await import(resolve('tests/upgrade-from-release.mjs'));
    await runReleasedDaemons(env, peerEnv);
  }
  if (peerEnv) {
    const peerLog = openSync(join(process.env.RIVER_PILOT_TEST_RESULTS ?? root, 'peer-daemon.log'), 'w');
    peer = startLocalDaemon(peerEnv, peerLog, daemonCommand('RIVER_PILOT_TEST_PEER_DAEMON'));
    closeSync(peerLog);
    env.RIVER_PILOT_TEST_PEER_PID = String(peer.pid);
  }
  if (process.env.RIVER_PILOT_TEST_HUB_DAEMON) {
    // The app attaches to the published hub as it is, instead of replacing it with its own build.
    env.RIVER_PILOT_HUB_COMMAND ??= JSON.stringify([...daemonCommand('RIVER_PILOT_TEST_HUB_DAEMON'), 'link']);
  }
  const legacy = legacyMove && (await import(resolve('tests/legacy-store.mjs')));
  if (legacy) await legacy.seedLegacyStore(binary, env);
  // The daemon reads hosts.toml once at startup, so it starts after the file is written.
  daemon = startLocalDaemon(env);
  env.RIVER_PILOT_TEST_DAEMON_PID = String(daemon.pid);
  if (legacy) await legacy.copyStarted(env);
  status =
    process.platform === 'darwin'
      ? await runGuarded('pnpm', args, {
          env,
          monitor: {
            command: '/usr/bin/swift',
            args: ['scripts/watch-test-focus.swift', env.RIVER_PILOT_TEST_BINARY],
          },
        })
      : (spawnSync('pnpm', args, { env, stdio: 'inherit' }).status ?? 1);
} finally {
  if (legacyMove) (await import(resolve('tests/legacy-store.mjs'))).removeAgent(env);
  // The daemons the scenario's installs started on its throwaway hosts.
  if (env.RIVER_PILOT_TEST_HOSTS)
    (await import(resolve('tests/throwaway-host.mjs'))).stopThrowawayDaemons(env);
  for (const child of [daemon, peer]) {
    if (!child || child.exitCode !== null || child.signalCode !== null) continue;
    const exited = once(child, 'exit');
    child.kill();
    await exited;
  }
  await fake.stop();
}
if (status === 0) {
  await rm(root, { recursive: true, force: true });
  const left = await access(root).then(
    () => true,
    () => false,
  );
  if (left) throw new Error(`Desktop test data was not removed: ${root}`);
  process.stdout.write(`Desktop test data removed: ${root}\n`);
} else {
  process.stdout.write(`Desktop test data kept: ${root}\n`);
}
process.exit(status);
