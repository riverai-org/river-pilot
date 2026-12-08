// The published half of tests/upgrade-from-release.e2e.mjs, run before the candidate daemons start.
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { randomUUID } from 'node:crypto';
import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { join, resolve } from 'node:path';
import { DatabaseSync } from 'node:sqlite';

const PEER_THREADS = 40;

export const manifestPath = (root) => join(root, 'upgrade-manifest.json');

const iso = (n) => new Date(Date.UTC(2026, 9, 1) + n * 60_000).toISOString();

async function waitFor(what, ready, timeout = 60_000) {
  for (const end = Date.now() + timeout; Date.now() < end;) {
    if (ready()) return;
    await new Promise((done) => setTimeout(done, 200));
  }
  throw new Error(`Timed out after ${timeout} ms waiting for ${what}`);
}

/** Whether the daemon `command` reaches through `env` answers on its control socket. */
export function answers(command, env) {
  const [program, ...args] = command;
  const status = spawnSync(program, [...args, 'status'], {
    env,
    encoding: 'utf8',
    timeout: 10_000,
  });
  try {
    return JSON.parse(status.stdout).running === true;
  } catch {
    return false;
  }
}

/** Starts the published daemon; `gh` on its PATH is the fixture forge. */
async function start(binary, env, name) {
  const bin = join(env.RIVER_PILOT_TEST_ROOT, 'released-bin');
  if (!existsSync(bin)) {
    mkdirSync(bin);
    symlinkSync(resolve('tests/fake-gh.mjs'), join(bin, 'gh'));
  }
  const log = join(env.RIVER_PILOT_TEST_RESULTS ?? env.RIVER_PILOT_TEST_ROOT, `released-${name}.log`);
  const fd = openSync(log, 'a');
  const child = spawn(binary, ['run'], {
    env: { ...env, PATH: `${bin}:${env.PATH}` },
    stdio: ['ignore', fd, fd],
  });
  closeSync(fd);
  await waitFor(`the published ${name} daemon to answer (log: ${log})`, () => {
    if (child.exitCode !== null) throw new Error(`the published ${name} daemon exited; see ${log}`);
    return answers([binary], env);
  });
  return child;
}

async function stop(child) {
  if (child.exitCode !== null) return;
  const exited = once(child, 'exit');
  child.kill('SIGTERM');
  await exited;
}

const open = (data, readOnly = false) => {
  const db = new DatabaseSync(join(data, 'threads.sqlite'), { readOnly });
  db.exec('PRAGMA busy_timeout = 30000');
  return db;
};

const THREAD = { model: 'gpt-5.5', instructions: '', hold: '', draft: '', document: '', scroll: 0 };
const PR = { state: 'MERGED', isDraft: false, checks: 'passed', checkDetails: [], error: null };
const DECISION = { kind: 'decision', declaredKind: 'decision', resolved: true };
const OUTPUT = 'line of tool output\n'.repeat(100);

/** Fills a stopped daemon's store: the hub's like a long-used one, the peer's smaller. */
function seed(data, title, workspace, full) {
  const [count, active, first] = full ? [1100, 59, 0] : [PEER_THREADS, PEER_THREADS, 10_000];
  const host = readFileSync(join(data, 'remote-control-host-id'), 'utf8').trim();
  const db = open(data);
  const insert = (table, ...values) =>
    db.prepare(`INSERT INTO ${table} VALUES(${values.map(() => '?').join(', ')})`).run(...values);
  db.exec('BEGIN IMMEDIATE');
  const warps = full ? [0, 1, 2, 3, 4].map((color) => ({ id: randomUUID(), color })) : [];
  for (const warp of warps)
    insert('warps(id, body)', warp.id, JSON.stringify({ ...warp, name: `Warp ${warp.color}` }));
  const ids = [];
  let seq = 1_000_000;
  for (let n = 0; n < count; n++) {
    const id = randomUUID();
    ids.push(id);
    const placement = n < active ? 'active' : 'retired';
    const warp = n < active ? null : (warps[n % 5]?.id ?? null);
    const thread = { ...THREAD, id, title: `${title} ${n}`, cwd: workspace, placement, warp };
    const body = { ...thread, position: first + n, lastUsedAt: iso(n), status: 'idle', host };
    insert('threads(id, body)', id, JSON.stringify(body));
    for (const [index, kind] of ['user', 'reasoning', 'tool', 'tool', 'assistant'].entries()) {
      const tool = kind === 'tool' && { name: 'bash', arguments: { n }, output: OUTPUT };
      const item = { id: `${id}-${index}`, threadId: id, kind, state: 'complete', text: kind };
      const body = JSON.stringify({ ...item, at: iso(n), doneAt: iso(n), ...(tool && { tool }) });
      insert('items(thread_id, id, body, seq)', id, item.id, body, seq++);
    }
  }
  db.prepare("UPDATE sqlite_sequence SET seq = max(seq, ?) WHERE name = 'events'").run(seq);
  db.exec('UPDATE welcome SET initialized = 1, dismissed = 1');
  for (let n = 0; full && n < 800; n++) {
    const url = `https://github.com/acme/repo/pull/${14000 + n}`;
    const owner = ids[n % count];
    const pr = { ...PR, id: url, url, number: 14000 + n, title: `Change ${n}`, threadId: owner };
    const at = { lastCheckedAt: iso(n), mergedAt: iso(n), headRefOid: `commit-${n}` };
    insert('prs(id, thread_id, body)', url, owner, JSON.stringify({ ...pr, ...at }));
    const decision = { ...DECISION, id: randomUUID(), title: `Ship ${n}`, url, threadId: owner };
    const resolved = { since: iso(n), resolvedAt: iso(n), resolution: 'merged' };
    const body = JSON.stringify({ ...decision, ...resolved });
    if (n % 4 === 0) insert('human_decisions(id, thread_id, body)', decision.id, owner, body);
  }
  const kinds = ['milestone', 'merge', 'git', 'worktree', 'settings'];
  const journal = 'journal(at, thread_id, kind, text, data)';
  for (let n = 0; full && n < 1600; n++)
    insert(journal, iso(n), ids[n % count], kinds[n % 5], `Entry ${n}`, '{}');
  db.exec('COMMIT');
  db.close();
  return ids;
}

/** What an upgrade must keep in a store: each table's rows by key, as a user sees them. */
const TABLES = {
  threads:
    "id AS k, json_object('title', body->>'title', 'placement', body->>'placement', 'model', body->>'model', 'warp', body->>'warp') AS v FROM threads ORDER BY body->>'position', id",
  items:
    "thread_id || '/' || id AS k, json_object('seq', seq, 'kind', body->>'kind', 'state', body->>'state', 'text', body->>'text', 'output', body->>'$.tool.output') AS v FROM items",
  prs: "id AS k, thread_id || ' ' || (body->>'title') || ' ' || (body->>'state') AS v FROM prs",
  human_decisions: "id AS k, (body->>'title') || ' ' || (body->>'url') AS v FROM human_decisions",
  warps: "id AS k, body->>'name' AS v FROM warps",
  journal: "id AS k, kind || ': ' || text AS v FROM journal",
};

export function readStore(data, config) {
  const db = open(data, true);
  try {
    const entries = (sql) => db.prepare(`SELECT ${sql}`).all();
    const rows = (sql) => Object.fromEntries(entries(sql).map((row) => [row.k, row.v]));
    const tables = Object.entries(TABLES).map(([table, sql]) => [table, rows(sql)]);
    const threadOrder = entries(
      "body->>'placement' AS placement, id AS k FROM threads ORDER BY body->>'position', id",
    ).reduce((acc, row) => {
      (acc[row.placement] ??= []).push(row.k);
      return acc;
    }, {});
    const order = Object.fromEntries(
      Object.entries(threadOrder).map(([p, ids]) => [p, ids.join(',')]),
    );
    const positions = rows("id AS k, body->>'position' AS v FROM threads");
    const settings = { 'config.toml': readFileSync(join(config, 'config.toml'), 'utf8') };
    return { ...Object.fromEntries(tables), thread_order: order, thread_positions: positions, settings };
  } finally {
    db.close();
  }
}

/** Tables a running daemon only appends to; the rest must keep their exact row count. */
const APPEND_ONLY = new Set(['items', 'journal']);

/** Every way `after` lost or changed what `before` held, first missing row per table. */
export function differences(before, after, grows = false) {
  const found = [];
  for (const [table, rows] of Object.entries(before)) {
    const now = after[table] ?? {};
    const keys = Object.keys(rows);
    const missing = keys.filter((key) => !(key in now));
    if (table === 'thread_positions') continue;
    if (table === 'thread_order') {
      const changed = keys.filter((key) => {
        if (!(key in now)) return false;
        if (rows[key] === now[key]) return false;
        if (!grows) return true;
        const before_ids = rows[key].split(',');
        const after_ids = now[key].split(',');
        let j = 0;
        for (const id of before_ids) {
          while (j < after_ids.length && after_ids[j] !== id) j++;
          if (j >= after_ids.length) return true;
          j++;
        }
        return false;
      });
      if (missing.length)
        found.push(`${table}: ${missing.length} of ${keys.length} placements missing, first ${missing[0]}`);
      const [first] = changed;
      if (first) found.push(`${table}: ${changed.length} placements reordered, first ${first}`);
    } else {
      const changed = keys.filter((key) => key in now && now[key] !== rows[key]);
      if (missing.length)
        found.push(`${table}: ${missing.length} of ${keys.length} rows missing, first ${missing[0]}`);
      const [first] = changed;
      if (first) found.push(`${table}: ${changed.length} changed, first ${first}: ${now[first]}`);
      const count = Object.keys(now).length;
      if (!APPEND_ONLY.has(table) && count !== keys.length && !(grows && count > keys.length))
        found.push(`${table}: ${keys.length} rows before the upgrade, ${count} after`);
    }
  }
  return found;
}

export function positionDifferences(before, after) {
  const bp = before.thread_positions ?? {};
  const ap = after.thread_positions ?? {};
  const changed = Object.keys(bp).filter((id) => id in ap && bp[id] !== ap[id]);
  if (changed.length) return [`thread_positions: ${changed.length} changed, first ${changed[0]}: ${bp[changed[0]]} → ${ap[changed[0]]}`];
  return [];
}

/**
 * Runs the published daemon and a published peer on the scenario's
 * directories: creates both stores, seeds them, lets the hub cache the
 * peer's threads, stops both, and records what the candidate must keep.
 */
export async function runReleasedDaemons(env, peerEnv) {
  const binary = env.RIVER_PILOT_TEST_RELEASED_DAEMON;
  if (!binary) throw new Error('RIVER_PILOT_TEST_RELEASED_DAEMON must name the published river-pilot-daemon');
  const hosts = join(env.RIVER_PILOT_CONFIG_DIR, 'hosts.toml');
  const candidateHosts = readFileSync(hosts, 'utf8');
  const vars = ['RIVER_PILOT_DATA_DIR', 'RIVER_PILOT_CONFIG_DIR', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME'];
  const peerVars = [...vars, 'XDG_RUNTIME_DIR'].map((name) => `${name}=${peerEnv[name]}`);
  const attach = [process.execPath, resolve('tests/with-env.mjs'), ...peerVars, binary, 'attach'];
  const peerWorkspace = join(env.RIVER_PILOT_TEST_ROOT, 'peer', 'workspace');
  writeFileSync(
    hosts,
    `defaultHost = "peer"\n\n[[hosts]]\nname = "peer"\nworkspace = ${JSON.stringify(peerWorkspace)}\ncommand = ${JSON.stringify(attach)}\n`,
  );
  const fresh = await Promise.all([start(binary, env, 'hub'), start(binary, peerEnv, 'peer')]);
  await Promise.all(fresh.map(stop));
  seed(env.RIVER_PILOT_DATA_DIR, 'Worker', env.RIVER_PILOT_TEST_WORKSPACE, true);
  const peerIds = seed(peerEnv.RIVER_PILOT_DATA_DIR, 'Peer worker', peerWorkspace, false);
  const peer = await start(binary, peerEnv, 'peer');
  const hub = await start(binary, env, 'hub');
  try {
    await waitFor(`the published hub to cache the peer's ${PEER_THREADS} threads`, () => {
      const cached = Object.keys(readStore(env.RIVER_PILOT_DATA_DIR, env.RIVER_PILOT_CONFIG_DIR).threads);
      return peerIds.every((id) => cached.includes(id));
    });
  } finally {
    await Promise.all([hub, peer].map(stop));
  }
  writeFileSync(hosts, candidateHosts);
  writeFileSync(
    manifestPath(env.RIVER_PILOT_TEST_ROOT),
    JSON.stringify({
      hub: readStore(env.RIVER_PILOT_DATA_DIR, env.RIVER_PILOT_CONFIG_DIR),
      peer: readStore(peerEnv.RIVER_PILOT_DATA_DIR, peerEnv.RIVER_PILOT_CONFIG_DIR),
    }),
  );
}
