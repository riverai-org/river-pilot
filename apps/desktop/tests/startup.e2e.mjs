import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { startLayoutFrames, assertStableLayoutFrames } from './layout-frames.mjs';

const scenario = process.env.RIVER_PILOT_STARTUP_SCENARIO;
const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;

describe('Startup', () => {
  it('paints a visible shell while database initialization is held', async () => {
    assert.ok(process.env.RIVER_PILOT_TEST_STARTUP_GATE, 'The runner must install a startup gate');
    await $('#startup-message').waitForDisplayed();
    await browser.waitUntil(async () =>
      browser.execute(
        () => window.performance.getEntriesByName('river-pilot-startup-painted').length === 1,
      ),
    );
    assert.equal(await $('.status-bar').isExisting(), false);
    const marks = await browser.execute(() =>
      Object.fromEntries(
        window.performance
          .getEntriesByType('mark')
          .map((entry) => [entry.name, { startTime: entry.startTime, detail: entry.detail }]),
      ),
    );
    assert.equal(marks['river-pilot-startup-window'].detail.visible, false);
    assert.ok(marks['river-pilot-startup-painted'].detail.nativeElapsedMs < 2000, JSON.stringify(marks));
    assert.equal(marks['river-pilot-startup-backend'], undefined);
    const ticks = await browser.executeAsync((done) => {
      let frames = 0;
      const tick = () => {
        if (++frames === 5) done(frames);
        else window.requestAnimationFrame(tick);
      };
      window.requestAnimationFrame(tick);
    });
    assert.equal(ticks, 5);
    await startLayoutFrames(['.app', '.title-bar', '.sidebar', '.status-bar']);
    await writeFile(process.env.RIVER_PILOT_TEST_STARTUP_GATE, 'release');
    await $('.status-bar').waitForExist();
    await assertStableLayoutFrames();
    process.stdout.write(`Startup shell ${scenario}: ${JSON.stringify(marks)}\n`);
  });

  it('keeps snapshots and browser timers responsive during project resolution', async () => {
    assert.ok(['gui', 'cli'].includes(scenario), 'Set RIVER_PILOT_STARTUP_SCENARIO to gui or cli');
    assert.ok(workspace, 'RIVER_PILOT_TEST_WORKSPACE is required');
    assert.ok(process.env.SHELL, 'SHELL must name the slow shell fixture');
    if (scenario === 'cli') assert.equal(process.env.RIVER_PILOT_CLI, '1');
    else assert.equal(process.env.RIVER_PILOT_CLI, undefined);

    await $('.status-bar').waitForExist();
    await browser.setTimeout({ script: 20_000 });
    const result = await browser.executeAsync(async (path, done) => {
      let heartbeatTimer;
      let finished = false;
      try {
        const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
        const boundedSnapshot = async () => {
          let timer;
          try {
            return await Promise.race([
              invoke('snapshot'),
              new Promise((_resolve, reject) => {
                timer = setTimeout(() => reject(new Error('snapshot exceeded 1000 ms')), 1000);
              }),
            ]);
          } finally {
            clearTimeout(timer);
          }
        };
        const initial = await boundedSnapshot();
        if (!Array.isArray(initial.threads)) throw new Error('Initial snapshot has no threads');
        const start = window.performance.now();
        const ticks = [];
        const heartbeat = () => {
          if (finished) return;
          ticks.push(window.performance.now() - start);
          heartbeatTimer = setTimeout(heartbeat, 16);
        };
        heartbeatTimer = setTimeout(heartbeat, 16);
        let outcome;
        const request = invoke('workflow', {
          threadId: '',
          operation: 'project_root',
          input: { path },
        }).then(
          (project) => {
            outcome = { project, elapsed: window.performance.now() - start };
            finished = true;
          },
          (error) => {
            outcome = { error: String(error), elapsed: window.performance.now() - start };
            finished = true;
          },
        );
        const snapshots = [];
        while (!finished) {
          if (window.performance.now() - start > 12_000) {
            throw new Error('project_root did not settle within 12000 ms');
          }
          const before = window.performance.now();
          const snapshot = await boundedSnapshot();
          if (!Array.isArray(snapshot.threads)) throw new Error('Pending snapshot has no threads');
          snapshots.push({
            elapsed: window.performance.now() - start,
            latency: window.performance.now() - before,
            pending: !finished,
          });
          if (!finished) await new Promise((resolve) => setTimeout(resolve, 100));
        }
        await request;
        const after = await boundedSnapshot();
        if (!Array.isArray(after.threads)) throw new Error('Final snapshot has no threads');
        done({ outcome, snapshots, ticks });
      } catch (error) {
        done({ failure: String(error) });
      } finally {
        finished = true;
        clearTimeout(heartbeatTimer);
      }
    }, workspace);

    assert.equal(result.failure, undefined, JSON.stringify(result));
    const { outcome, snapshots, ticks } = result;
    assert.ok(snapshots.length > 0, JSON.stringify(result));
    for (const snapshot of snapshots) {
      assert.ok(snapshot.latency < 1000, JSON.stringify(snapshot));
    }
    if (scenario === 'gui') {
      assert.match(outcome.error ?? '', /login shell.*PATH.*within/s);
      assert.ok(outcome.error.includes(process.env.SHELL), outcome.error);
      assert.ok(outcome.elapsed >= 4500 && outcome.elapsed < 10_000, JSON.stringify(outcome));
      const pending = snapshots.filter((snapshot) => snapshot.pending);
      assert.ok(pending.length >= 5, JSON.stringify(snapshots));
      assert.ok(pending.at(-1).elapsed - pending[0].elapsed >= 1000, JSON.stringify(pending));
      assert.ok(ticks.length >= 2, JSON.stringify(ticks));
      assert.ok(ticks.at(-1) - ticks[0] >= 1000, JSON.stringify(ticks));
    } else {
      assert.equal(outcome.error, undefined, JSON.stringify(outcome));
      assert.equal(typeof outcome.project.root, 'string');
      assert.ok(outcome.project.root.length > 0);
      assert.ok(outcome.elapsed < 2000, JSON.stringify(outcome));
    }
    process.stdout.write(`Startup ${scenario}: ${JSON.stringify(result)}\n`);
  });
});
