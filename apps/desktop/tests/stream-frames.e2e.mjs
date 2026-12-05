import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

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

async function measure(ids, phase) {
  return browser.executeAsync(
    (ids, phase, done) => {
      const frames = [];
      let last = window.performance.now();
      const end = last + 15000;
      const frame = (now) => {
        frames.push(now - last);
        last = now;
        if (now < end) window.requestAnimationFrame(frame);
      };
      window.requestAnimationFrame(frame);
      const emit = (event, payload) => void window.__TAURI__.event.emit(event, payload);
      const texts = {};
      let ticks = 0;
      const timer = window.setInterval(() => {
        ticks++;
        for (const id of ids.slice(0, phase.streams)) {
          texts[id] = (texts[id] ?? '') + 'Streaming **tokens** with `code` and text. ';
          emit('river-pilot-live', {
            threadId: id,
            item: {
              id: `stream-${id}`,
              threadId: id,
              kind: 'assistant',
              state: 'running',
              text: texts[id],
            },
          });
        }
        if (phase.repoUrls && ticks % 3 === 0)
          emit(
            'river-pilot-repo-urls',
            Object.fromEntries(
              Array.from({ length: 700 }, (_, index) => [
                `thread-${index}-${ticks}`,
                'https://github.com/acme/app',
              ]),
            ),
          );
      }, 33);
      window.setTimeout(() => {
        window.clearInterval(timer);
        frames.sort((a, b) => a - b);
        const at = (p) => Math.round(frames[Math.round((frames.length - 1) * p)]);
        done({
          ...phase,
          frames: frames.length,
          p50: at(0.5),
          p95: at(0.95),
          p99: at(0.99),
          max: at(1),
          over50: frames.filter((ms) => ms > 50).length,
        });
      }, 15500);
    },
    ids,
    phase,
  );
}

describe('Streaming frame times', () => {
  it('reports frame times while threads stream', async () => {
    await $('.status-bar').waitForExist();
    const ids = [];
    for (let i = 0; i < Number(process.env.RIVER_PILOT_STREAM_THREADS ?? 20); i++) {
      const id = randomUUID();
      ids.push(id);
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title: `Stream ${i}`, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await $(`.thread-row[data-thread="${ids[0]}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    for (const phase of [
      { streams: 0, repoUrls: false },
      { streams: 10, repoUrls: false },
      { streams: 10, repoUrls: true },
    ])
      process.stdout.write(`stream-frames ${JSON.stringify(await measure(ids, phase))}\n`);
  });
});
