import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { stripVTControlCharacters } from 'node:util';
import { DatabaseSync } from 'node:sqlite';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { slowLink } from './bad-wifi.mjs';
import { openView } from './workspace-views.mjs';

const MEAN_BYTES_PER_SECOND = 30_000;
const LONGEST_REPLY_BYTES = 64 * 1024;
const IDLE_MS = 60_000;

const root = process.env.RIVER_PILOT_TEST_ROOT;
const control = process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL;
const peerLog = join(process.env.RIVER_PILOT_TEST_RESULTS ?? root, 'peer-daemon.log');

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (result) => done({ result }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  if (response.error !== undefined) throw new Error(`invoke ${command}: ${response.error}`);
  return response.result;
}

const iso = (ms) => new Date(ms).toISOString();

function check(n, state = 'passed') {
  return {
    name: `River Pilot / Linux desktop scenarios (${n}) and friends`,
    state,
    link: `https://github.com/acme/repo/actions/runs/41971720771/job/1270626350${String(n).padStart(2, '0')}`,
    required: n % 5 === 0,
  };
}

function pr(number, thread, state) {
  const checks = Array.from({ length: 34 }, (_, n) => check(n));
  if (state === 'OPEN' && number % 2) {
    checks[3].state = 'failed';
    checks[9].state = 'pending';
  }
  const url = `https://github.com/acme/repo/pull/${number}`;
  return {
    id: url,
    url,
    number,
    title: `Synthetic change ${number}`,
    state,
    isDraft: false,
    headRefOid: randomUUID().replaceAll('-', ''),
    checks: checks.some((c) => c.state === 'failed') ? 'failed' : 'passed',
    checkDetails: checks,
    mergeable: 'MERGEABLE',
    mergeStateStatus: 'CLEAN',
    reviewDecision: 'REVIEW_REQUIRED',
    unresolvedReviews: 0,
    error: null,
    threadId: thread,
    lastCheckedAt: iso(Date.now() - (number % 300) * 60_000),
    mergedAt: state === 'OPEN' ? null : iso(Date.now() - 86_400_000),
  };
}

/**
 * Gives the owner's store the shape of a real one beside the running owner:
 * 1,101 threads, 872 PRs with 34 checks each, 505 decisions, and on `chief`
 * 596 milestones, 1,629 journal rows, 94 workspaces and 2 plans.
 */
function seedRealStore(chief) {
  const db = new DatabaseSync(join(root, 'peer', 'data', 'threads.sqlite'));
  db.exec('PRAGMA busy_timeout = 30000');
  const now = Date.now();
  const template = JSON.parse(db.prepare('SELECT body FROM threads WHERE id = ?').get(chief).body);
  db.exec('BEGIN IMMEDIATE');
  db.prepare('UPDATE threads SET body = ? WHERE id = ?').run(
    JSON.stringify({ ...template, delegate: true }),
    chief,
  );
  const threads = [chief];
  const thread = db.prepare('INSERT INTO threads(id, body) VALUES(?, ?)');
  for (let n = 0; n < 1100; n++) {
    const id = randomUUID();
    threads.push(id);
    const body = { ...template, id, title: `Worker ${n}`, delegate: false };
    body.placement = n < 59 ? 'active' : 'retired';
    thread.run(id, JSON.stringify(body));
  }
  const prs = [];
  const insertPr = db.prepare('INSERT INTO prs(id, thread_id, body) VALUES(?, ?, ?)');
  for (let n = 0; n < 872; n++) {
    const owner = n < 8 ? chief : threads[1 + (n % 1100)];
    const body = pr(
      14000 + n,
      owner,
      [0, 1, 2, 100, 200, 300, 400].includes(n) ? 'OPEN' : 'MERGED',
    );
    prs.push(body);
    insertPr.run(body.id, owner, JSON.stringify(body));
  }
  const decision = db.prepare('INSERT INTO human_decisions(id, thread_id, body) VALUES(?, ?, ?)');
  for (let n = 0; n < 505; n++) {
    const owner = n < 500 ? chief : threads[1 + n];
    const p = prs[n % prs.length];
    const id = randomUUID();
    const body = {
      id,
      kind: 'decision',
      declaredKind: n % 3 ? 'pr_approval' : 'decision',
      title: `Merge ${p.number}`,
      url: p.url,
      prUrl: p.url.toLowerCase(),
      threadId: owner,
      threadTitle: 'Chief of Staff',
      since: iso(now - n * 3_600_000),
      itemId: randomUUID(),
      pr: p,
      ...(n >= 15 && { resolved: true, resolvedAt: iso(now), resolution: 'merged' }),
    };
    decision.run(id, owner, JSON.stringify(body));
  }
  const milestone = db.prepare('INSERT INTO milestones(id, thread_id, body) VALUES(?, ?, ?)');
  for (let n = 0; n < 596; n++) {
    const id = randomUUID();
    const at = iso(now - n * 3_600_000);
    const body = {
      id,
      threadId: chief,
      title: `Result ${n}: ${'measured and shipped '.repeat(8)}`,
      kind: 'feature',
      state: 'completed',
      area: 'river-pilot',
      evidence: [`https://github.com/acme/repo/pull/${14000 + n}`, `commit ${randomUUID()}`],
      at,
      occurredAt: at,
      revision: 1,
    };
    milestone.run(id, chief, JSON.stringify(body));
  }
  const journal = db.prepare(
    'INSERT INTO journal(at, thread_id, kind, text, data) VALUES(?, ?, ?, ?, ?)',
  );
  const kinds = [
    ['milestone', 661, 900],
    ['resolved', 490, 500],
    ['merge', 215, 180],
    ['git', 121, 280],
    ['worktree', 98, 250],
    ['settings', 32, 7000],
    ['commit', 12, 120],
  ];
  for (const [kind, count, size] of kinds)
    for (let n = 0; n < count; n++)
      journal.run(
        iso(now - (n + 1) * 60_000),
        chief,
        kind,
        `Synthetic ${kind}`,
        JSON.stringify({ pad: 'x'.repeat(size), oid: randomUUID(), subject: `${kind} ${n}` }),
      );
  const workspace = db.prepare('INSERT INTO workspaces(thread_id, body) VALUES(?, ?)');
  for (let n = 0; n < 94; n++)
    workspace.run(
      chief,
      JSON.stringify({ cwd: `/work/synthetic-${n}`, branch: `ada/synthetic-${n}`, dirty: false }),
    );
  db.exec('COMMIT');
  db.close();
}

/** The owner's `data lane written` lines (RIVER_PILOT_LINK_STATS) from `offset` bytes into its log. */
function laneWindows(offset) {
  return stripVTControlCharacters(readFileSync(peerLog, 'utf8').slice(offset))
    .split('\n')
    .filter((line) => line.includes('data lane written'))
    .map((line) => ({
      rate: Number(line.match(/bytes_per_second=(\d+)/)[1]),
      longest: Number(line.match(/longest_reply=(\d+)/)?.[1] ?? 0),
      longestKind: line.match(/longest_reply_kind=(\S+)/)?.[1] ?? '',
      kinds: [...line.matchAll(/([\w:-]+)=(\d+)\/(\d+)B/g)].map(([, kind, lines, bytes]) => ({
        kind,
        lines: Number(lines),
        bytes: Number(bytes),
      })),
    }));
}

/** Turns the owner finished on `thread`: its replies to the fixture prompts. */
function ownerReplies(thread) {
  const db = new DatabaseSync(join(root, 'peer', 'data', 'threads.sqlite'), { readOnly: true });
  try {
    return db
      .prepare(
        "SELECT count(*) AS n FROM items WHERE thread_id = ? AND json_extract(body, '$.kind') = 'assistant' AND json_extract(body, '$.text') LIKE 'Reply to t%'",
      )
      .get(thread).n;
  } finally {
    db.close();
  }
}

/** Bytes per kind of line over every window, largest first. */
function byKind(windows) {
  const totals = new Map();
  for (const { kinds } of windows)
    for (const { kind, lines, bytes } of kinds) {
      const total = totals.get(kind) ?? { lines: 0, bytes: 0 };
      totals.set(kind, { lines: total.lines + lines, bytes: total.bytes + bytes });
    }
  return [...totals]
    .sort((a, b) => b[1].bytes - a[1].bytes)
    .map(
      ([kind, { lines, bytes }]) =>
        `${kind.padEnd(48)} ${String(lines).padStart(6)} lines ${String(bytes).padStart(10)} B`,
    )
    .join('\n');
}

/** Any `store lock was slow` warnings from `offset` bytes into the peer log. */
function slowLocks(offset) {
  return stripVTControlCharacters(readFileSync(peerLog, 'utf8').slice(offset))
    .split('\n')
    .filter((line) => line.includes('store lock was slow'))
    .map((line) => ({
      site: line.match(/site=(\S+)/)?.[1] ?? '',
      waitMs: Number(line.match(/wait_ms=(\d+)/)?.[1] ?? 0),
      holdMs: Number(line.match(/hold_ms=(\d+)/)?.[1] ?? 0),
    }));
}

describe('Link budget', () => {
  let chief;

  it('keeps an idle window on a busy thread under budget over a bad link', async () => {
    chief = randomUUID();
    await invoke('workflow', {
      threadId: chief,
      operation: 'create',
      input: { title: 'Chief of Staff', host: 'peer', model: 'gpt-5.5' },
    });
    await $(`.thread-row[data-thread="${chief}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist({ timeout: 60_000 });
    const peerHost = (await invoke('snapshot')).threads.find((t) => t.id === chief)?.host;
    assert.ok(peerHost, 'expected chief thread host in initial snapshot');
    const seedOffset = readFileSync(peerLog, 'utf8').length;
    seedRealStore(chief);
    // `seedRealStore` writes directly to SQLite outside the owner daemon process, so toggle
    // `chief`'s hold state (harmless test setup) to fire `log::COMMITTED` immediately rather
    // than waiting for the 30 s `PEER_HEAD_REPEAT` tick.
    await invoke('act', { action: { action: 'set_hold', id: chief, hold: 'seeding' } });
    await invoke('act', { action: { action: 'set_hold', id: chief, hold: '' } });
    await openView('Status board');
    await $('.hosts-block table').waitForDisplayed();
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.filter((thread) => thread.host === peerHost).length >=
        1101,
      {
        timeout: 60_000,
        interval: 500,
        timeoutMsg: 'the hub never finished backfilling the 1,100 seeded baseline threads',
      },
    );
    // Wait for the owner's 10 s LaneStats window covering the backfill to flush to peer-daemon.log
    // so the backfill itself is checked against the 64 KiB single-reply cap and does not bleed
    // into the steady-state measurement window.
    const syncedOffset = readFileSync(peerLog, 'utf8').length;
    await browser.waitUntil(() => laneWindows(syncedOffset).length >= 1, {
      timeout: 25_000,
      interval: 500,
      timeoutMsg: 'the owner never logged a data lane window after the baseline backfill',
    });
    const backfillWindows = laneWindows(seedOffset);
    const backfillPullBytes = backfillWindows.reduce(
      (sum, { kinds }) =>
        sum + kinds.filter((k) => k.kind === 'reply:pull').reduce((s, k) => s + k.bytes, 0),
      0,
    );
    assert.ok(
      backfillPullBytes > 0,
      `expected baseline backfill reply:pull traffic in peer log:\n${byKind(backfillWindows)}`,
    );
    const backfillLongest = backfillWindows.reduce((top, window) =>
      window.longest > top.longest ? window : top,
    );
    process.stdout.write(
      `link budget backfill: ${backfillPullBytes} B reply:pull across ${backfillWindows.length} windows; longest reply ${backfillLongest.longest} B (${backfillLongest.longestKind})\n`,
    );
    assert.ok(
      backfillLongest.longest <= LONGEST_REPLY_BYTES,
      `baseline backfill exceeded ${LONGEST_REPLY_BYTES} B per reply (${backfillLongest.longest} B, ${backfillLongest.longestKind}):\n${byKind(backfillWindows)}`,
    );
    await slowLink(control);
    const offset = readFileSync(peerLog, 'utf8').length;
    for (let turn = 0, end = Date.now() + IDLE_MS; Date.now() < end; turn++) {
      await invoke('act', {
        action: {
          action: 'send',
          id: chief,
          request: randomUUID(),
          prompt: `bad wifi fixture t${turn}`,
        },
      });
      await browser.pause(4_000);
    }
    const replies = ownerReplies(chief);
    assert.ok(
      replies >= 5,
      `the owner finished ${replies} turns in 60 s, so the thread was not busy`,
    );
    const windows = laneWindows(offset).slice(1);
    assert.ok(windows.length >= 4, `the owner logged ${windows.length} data lane windows in 60 s`);
    const mean = windows.reduce((sum, { rate }) => sum + rate, 0) / windows.length;
    const longest = windows.reduce((top, window) => (window.longest > top.longest ? window : top));
    const report = `${replies} turns finished; mean ${Math.round(mean)} B/s over ${windows.length} windows; longest reply ${longest.longest} B (${longest.longestKind})\n${byKind(windows)}`;
    process.stdout.write(`link budget: ${report}\n`);
    assert.ok(
      mean < MEAN_BYTES_PER_SECOND && longest.longest <= LONGEST_REPLY_BYTES,
      `the owner's data lane is over budget (${MEAN_BYTES_PER_SECOND} B/s mean, ${LONGEST_REPLY_BYTES} B per reply):\n${report}`,
    );
  });

  it('keeps the pull requests closed view under budget and free of slow pr_index locks over a bad link', async () => {
    assert.ok(chief, 'expected baseline test to seed chief');
    const openOffset = readFileSync(peerLog, 'utf8').length;
    await $('.destinations [data-destination="prs"]').click();
    await $('.prs-page').waitForDisplayed({ timeout: 30_000 });
    const mergedTab = $('.prs-page').$('button=Merged');
    await mergedTab.waitForDisplayed({
      timeout: 60_000,
      timeoutMsg: 'the Merged segment never appeared on the Pull requests page over the slow link',
    });
    await mergedTab.click();
    await browser.waitUntil(async () => (await $('.prs-page .prs-row').isExisting()) === true, {
      timeout: 30_000,
      timeoutMsg: 'no merged pull request rows appeared in the closed view',
    });
    const steadyOffset = readFileSync(peerLog, 'utf8').length;
    const repliesBefore = ownerReplies(chief);
    for (let turn = 0, end = Date.now() + 50_000; Date.now() < end; turn++) {
      await invoke('act', {
        action: {
          action: 'send',
          id: chief,
          request: randomUUID(),
          prompt: `bad wifi fixture tclosed${turn}`,
        },
      });
      await browser.pause(4_000);
    }
    const replies = ownerReplies(chief) - repliesBefore;
    assert.ok(
      replies >= 4,
      `the owner finished ${replies} turns in 50 s with closed view open, so the thread was not busy`,
    );
    const loadWindows = laneWindows(openOffset);
    assert.ok(loadWindows.length >= 1, 'expected data lane windows while closed view loaded');
    const steadyWindows = laneWindows(steadyOffset).slice(1);
    assert.ok(
      steadyWindows.length >= 3,
      `the owner logged ${steadyWindows.length} steady data lane windows with closed view open`,
    );
    const allLongest = loadWindows.reduce((top, window) =>
      window.longest > top.longest ? window : top,
    );
    const mean = steadyWindows.reduce((sum, { rate }) => sum + rate, 0) / steadyWindows.length;
    const prLocks = slowLocks(openOffset).filter(({ site }) => site.includes('records.rs'));
    const report = `${replies} turns finished; steady mean ${Math.round(mean)} B/s over ${steadyWindows.length} windows; longest reply across load+steady ${allLongest.longest} B (${allLongest.longestKind}); slow pr_index locks=${prLocks.length}\n${byKind(loadWindows)}`;
    process.stdout.write(`link budget (closed view): ${report}\n`);
    assert.ok(
      mean < MEAN_BYTES_PER_SECOND && allLongest.longest <= LONGEST_REPLY_BYTES,
      `closed view exceeded link budget (${MEAN_BYTES_PER_SECOND} B/s mean, ${LONGEST_REPLY_BYTES} B per reply):\n${report}`,
    );
    assert.equal(
      prLocks.length,
      0,
      `closed view triggered slow reader locks in peer-daemon.log: ${JSON.stringify(prLocks)}`,
    );
  });
});
