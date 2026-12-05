import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

const THREADS = 200;
const EDITS = 300_000;
const SAMPLES = 5;
const BUDGET_MS = 250;

async function seedThreads(count) {
  const ids = await browser.executeAsync(
    (count, cwd, done) => {
      const ids = Array.from({ length: count }, () => window.crypto.randomUUID());
      (async () => {
        for (let start = 0; start < count; start += 20)
          await Promise.all(
            ids.slice(start, start + 20).map((threadId, offset) =>
              window.__TAURI_INTERNALS__.invoke('workflow', {
                threadId,
                operation: 'create',
                input: { title: `Seeded thread ${start + offset}`, cwd },
              }),
            ),
          );
      })().then(
        () => done(ids),
        (error) => done(String(error)),
      );
    },
    count,
    process.env.RIVER_PILOT_TEST_WORKSPACE,
  );
  assert.ok(Array.isArray(ids), ids);
  return ids;
}

function seedEdits(ids) {
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000; BEGIN IMMEDIATE');
    db.prepare(
      `WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<?)
      INSERT INTO events(thread_id,body)
      SELECT json_extract(?, '$[' || cast(x % ? AS INTEGER) || ']'),
        json_object('kind','edit','path',printf('src/file%d.rs',x%97),'added',1,'removed',0) FROM n`,
    ).run(BigInt(EDITS - 1), JSON.stringify(ids), BigInt(ids.length));
    db.exec('COMMIT');
  } finally {
    db.close();
  }
}

describe('Startup latency', () => {
  it(`loads the startup snapshot within ${BUDGET_MS} ms (fastest of ${SAMPLES}) with ${THREADS} threads and ${EDITS} edit events`, async () => {
    await $('.status-bar').waitForExist();
    const ids = await seedThreads(THREADS);
    seedEdits(ids);
    const samples = [];
    for (let sample = 0; sample < SAMPLES; sample++)
      samples.push(
        await browser.executeAsync((done) => {
          const start = window.performance.now();
          window.__TAURI_INTERNALS__.invoke('snapshot').then(
            () => done(window.performance.now() - start),
            (error) => done(String(error)),
          );
        }),
      );
    assert.ok(
      samples.every((ms) => typeof ms === 'number'),
      JSON.stringify(samples),
    );
    samples.sort((a, b) => a - b);
    process.stdout.write(
      `Startup snapshot, ${THREADS} threads, ${EDITS} edits, milliseconds: ${JSON.stringify(samples.map(Math.round))}\n`,
    );
    assert.ok(
      samples[0] < BUDGET_MS,
      `fastest of ${SAMPLES} startup snapshots took ${Math.round(samples[0])} ms; budget ${BUDGET_MS} ms`,
    );
    const totals = await browser.executeAsync((id, done) => {
      const stop = window.__TAURI__.event.listen('river-pilot-activity', ({ payload }) => {
        void stop.then((unlisten) => unlisten());
        done(payload[id] ?? null);
      });
      void stop.then(() => window.__TAURI_INTERNALS__.invoke('snapshot'));
    }, ids[0]);
    assert.equal(totals?.edits, EDITS / THREADS, JSON.stringify(totals));
  });
});
