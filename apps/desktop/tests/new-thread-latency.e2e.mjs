import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

const THREADS = 200;
const SAMPLES = 7;
const BUDGET_MS = 250;
const SLOW_GIT_SECONDS = 3;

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
  assert.equal(response.error, undefined);
  return response.result;
}

async function seedThreads(count) {
  const error = await browser.executeAsync(
    (count, cwd, done) => {
      const create = (index) =>
        window.__TAURI_INTERNALS__.invoke('workflow', {
          threadId: window.crypto.randomUUID(),
          operation: 'create',
          input: { title: `Seeded thread ${index}`, cwd },
        });
      (async () => {
        for (let start = 0; start < count; start += 20)
          await Promise.all(
            Array.from({ length: Math.min(20, count - start) }, (_, offset) =>
              create(start + offset),
            ),
          );
      })().then(
        () => done(null),
        (error) => done(String(error)),
      );
    },
    count,
    process.env.RIVER_PILOT_TEST_WORKSPACE,
  );
  assert.equal(error, null);
}

async function settle() {
  const error = await browser.executeAsync((done) => {
    let last = window.performance.now();
    const names = ['river-pilot-repo-urls', 'river-pilot-rows', 'river-pilot-live'];
    const stops = names.map((name) =>
      window.__TAURI__.event.listen(name, () => {
        last = window.performance.now();
      }),
    );
    const deadline = last + 30_000;
    const check = () => {
      const now = window.performance.now();
      if (now - last >= 500 || now > deadline) {
        for (const stop of stops) void stop.then((unlisten) => unlisten());
        done(now > deadline ? 'background work did not settle within 30 s' : null);
      } else window.setTimeout(check, 100);
    };
    window.setTimeout(check, 100);
  });
  assert.equal(error, null);
}

function slowGitStatus(workspace) {
  const hook = join(process.env.RIVER_PILOT_TEST_ROOT, 'slow-fsmonitor');
  writeFileSync(hook, `#!/bin/sh\nsleep ${SLOW_GIT_SECONDS}\n`, { mode: 0o755 });
  execFileSync('git', ['config', 'core.fsmonitor', hook], { cwd: workspace });
}

async function newThreadLatency() {
  await browser.execute(() => {
    const previous = document.querySelector('textarea[aria-label="Message"]');
    window.newThreadLatency = undefined;
    let start;
    const pressed = (event) => {
      if (event.key !== 'n' || !event.metaKey) return;
      start = event.timeStamp;
      window.removeEventListener('keydown', pressed, true);
    };
    window.addEventListener('keydown', pressed, true);
    const check = () => {
      const active = document.activeElement;
      if (
        start !== undefined &&
        active?.matches('textarea[aria-label="Message"]') &&
        active !== previous &&
        !active.disabled
      ) {
        window.newThreadLatency = window.performance.now() - start;
        return;
      }
      window.requestAnimationFrame(check);
    };
    window.requestAnimationFrame(check);
  });
  await browser.keys(['Meta', 'n']);
  await browser.waitUntil(() => browser.execute(() => window.newThreadLatency !== undefined), {
    timeout: 10_000,
    timeoutMsg: '⌘N did not focus a new composer within 10 s',
  });
  return browser.execute(() => window.newThreadLatency);
}

describe('New thread latency', () => {
  it(`focuses a typeable composer within ${BUDGET_MS} ms (median) of ⌘N with ${THREADS} threads while git status takes ${SLOW_GIT_SECONDS} s`, async () => {
    await $('.status-bar').waitForExist();
    await seedThreads(THREADS);
    const first = randomUUID();
    await invoke('workflow', {
      threadId: first,
      operation: 'create',
      input: { title: 'Latency anchor', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await browser.refresh();
    await $(`.thread-row[data-thread="${first}"] .thread-select`).click();
    await $('textarea[aria-label="Message"]').waitForEnabled();
    await settle();
    slowGitStatus(process.env.RIVER_PILOT_TEST_WORKSPACE);
    const samples = [];
    for (let sample = 0; sample < SAMPLES; sample++) {
      samples.push(await newThreadLatency());
      await browser.keys(`typed ${sample}`);
      assert.equal(
        await $('textarea[aria-label="Message"]').getValue(),
        `typed ${sample}`,
        'the new composer did not take keystrokes',
      );
    }
    samples.sort((a, b) => a - b);
    process.stdout.write(
      `⌘N to focused composer, ${THREADS} threads, milliseconds: ${JSON.stringify(samples.map(Math.round))}\n`,
    );
    const median = samples[Math.floor(samples.length / 2)];
    assert.ok(median < BUDGET_MS, `⌘N median ${Math.round(median)} ms exceeds ${BUDGET_MS} ms`);
    assert.ok(
      samples.at(-1) < SLOW_GIT_SECONDS * 1000,
      `⌘N waited on git status: slowest sample ${Math.round(samples.at(-1))} ms`,
    );
  });
});
