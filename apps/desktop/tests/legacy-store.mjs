// Seeds the store the Mac app kept before the daemon, for tests/legacy-move.e2e.mjs.
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { randomUUID } from 'node:crypto';
import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  truncateSync,
  writeFileSync,
} from 'node:fs';
import { join, relative } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { answers } from './upgrade-from-release.mjs';

const FILES = 5_000;
const DATABASE_BYTES = 4 * 1024 ** 3;

export const legacyDirectory = (home) =>
  join(home, 'Library', 'Application Support', 'ai.river.pilot');
export const legacyManifest = (root) => join(root, 'legacy-manifest.json');
export const launchAgent = (home) =>
  join(home, 'Library', 'LaunchAgents', 'ai.river.pilot.daemon.plist');

/** Waits until the daemon the runner started is copying the old store, held at the test gate. */
export async function copyStarted(env) {
  const progress = join(legacyDirectory(env.HOME), 'store.migration.json');
  for (const end = Date.now() + 120_000; !existsSync(progress);) {
    if (Date.now() > end) throw new Error(`the daemon never started copying: no ${progress}`);
    await new Promise((done) => setTimeout(done, 100));
  }
}

/** Boots out a LaunchAgent the app wrote into the scenario's home, so it cannot outlive the scenario. */
export function removeAgent(env) {
  const plist = launchAgent(env.HOME);
  if (!existsSync(plist)) return;
  spawnSync('/bin/launchctl', ['bootout', `gui/${process.getuid()}/ai.river.pilot.daemon`], {
    stdio: 'inherit',
  });
  rmSync(plist);
}

async function createStore(binary, env, old) {
  const daemon = { ...env, RIVER_PILOT_DATA_DIR: old };
  const child = spawn(binary, ['daemon', 'run'], { env: daemon, stdio: 'ignore' });
  for (const end = Date.now() + 60_000; !answers([binary, 'daemon'], daemon);) {
    if (child.exitCode !== null) throw new Error(`the daemon creating ${old} exited`);
    if (Date.now() > end) throw new Error(`the daemon creating ${old} never answered`);
    await new Promise((done) => setTimeout(done, 200));
  }
  const exited = once(child, 'exit');
  child.kill('SIGTERM');
  await exited;
}

function files(dir, base = dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    return entry.isDirectory() ? files(path, base) : [[relative(base, path), statSync(path).size]];
  });
}

/**
 * Fills the old Mac store the daemon copies at its first start: one thread,
 * many attachment files, and a database made multi-GB with a sparse tail,
 * which SQLite ignores. Records what the copy must carry over.
 */
export async function seedLegacyStore(binary, env) {
  const old = legacyDirectory(env.HOME);
  mkdirSync(old, { recursive: true });
  await createStore(binary, env, old);
  const host = readFileSync(join(old, 'remote-control-host-id'), 'utf8').trim();
  const thread = randomUUID();
  const db = new DatabaseSync(join(old, 'threads.sqlite'));
  const insert = (table, ...values) =>
    db.prepare(`INSERT INTO ${table} VALUES(${values.map(() => '?').join(', ')})`).run(...values);
  const at = new Date().toISOString();
  const body = {
    id: thread,
    title: 'Kept from the old Mac store',
    cwd: env.RIVER_PILOT_TEST_WORKSPACE,
    placement: 'active',
    model: 'gpt-5.5',
    instructions: '',
    hold: '',
    draft: '',
    document: '',
    scroll: 0,
    warp: null,
    position: 0,
    lastUsedAt: at,
    status: 'idle',
    host,
  };
  insert('threads(id, body)', thread, JSON.stringify(body));
  for (const [index, kind] of ['user', 'assistant'].entries()) {
    const item = {
      id: `${thread}-${index}`,
      threadId: thread,
      kind,
      state: 'complete',
      text: kind,
    };
    const seq = 1_000_000 + index;
    insert(
      'items(thread_id, id, body, seq)',
      thread,
      item.id,
      JSON.stringify({ ...item, at }),
      seq,
    );
  }
  db.prepare("UPDATE sqlite_sequence SET seq = max(seq, ?) WHERE name = 'events'").run(1_000_002);
  db.exec('UPDATE welcome SET initialized = 1, dismissed = 1');
  db.exec('PRAGMA wal_checkpoint(TRUNCATE)');
  db.close();
  truncateSync(join(old, 'threads.sqlite'), DATABASE_BYTES);
  const page = 'x'.repeat(4096);
  for (let n = 0; n < FILES; n++) {
    const dir = join(old, 'attachments', String(n % 100));
    if (n < 100) mkdirSync(dir, { recursive: true });
    writeFileSync(join(dir, `file-${n}.txt`), page);
  }
  writeFileSync(
    legacyManifest(env.RIVER_PILOT_TEST_ROOT),
    JSON.stringify({
      thread,
      database: statSync(join(old, 'threads.sqlite')).size,
      files: files(join(old, 'attachments')).map(([path, size]) => [
        join('attachments', path),
        size,
      ]),
    }),
  );
}
