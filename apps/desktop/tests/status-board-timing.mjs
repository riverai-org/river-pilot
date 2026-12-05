import assert from 'node:assert/strict';
import { browser } from '@wdio/globals';
import { verifyStatusBoardDensity } from './status-board-layout.mjs';

export const PAINT_BUDGET_MS = 100;
export const PAINT_SAMPLES = 5;
/**
 * How many times a fixed piece of the same kind of work, timed in the same run, the board may
 * take to paint its rows: a loaded machine slows both, so the ratio holds where a fixed budget
 * does not. The baseline's median, robust to one stall, is the measure; `PAINT_BUDGET_MS` stays
 * the floor, so a quiet machine is held to it as before.
 */
export const PAINT_BASELINE_RATIO = 3;
/** The rows the baseline builds over the window and paints. */
const BASELINE_ROWS = 60;

export async function measureStatusBoard(page, repeat = true) {
  assert.ok(page.events.length > 0);
  const shift = Date.now() - Date.parse(page.events[0].at);
  const fixture = {
    ...page,
    before: null,
    events: Array.from({ length: repeat ? 100 : page.events.length }, (_, index) => ({
      ...page.events[index % page.events.length],
      id: `fixture:${repeat ? 'repeat' : 'file'}:${index}`,
      at: repeat
        ? new Date(Date.now() - index * 60_000).toISOString()
        : new Date(Date.parse(page.events[index].at) + shift).toISOString(),
    })),
  };
  // Each open of the board is timed beside a baseline, interleaved in the same window and run, so
  // the machine's own load in this run sets what the board is measured against.
  const result = await browser.executeAsync(
    async (page, samplesPerMode, baselineRows, done) => {
      const fetch = window.fetch;
      const endpoint = window.__TAURI_INTERNALS__.convertFileSrc('workflow', 'ipc');
      let responseAt;
      window.fetch = (input, options) => {
        if (input === endpoint && JSON.parse(options.body).operation === 'status_activity') {
          responseAt = window.performance.now();
          return Promise.resolve(
            new window.Response(JSON.stringify(page), {
              headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
            }),
          );
        }
        return fetch(input, options);
      };
      const frame = () => new Promise((resolve) => window.requestAnimationFrame(resolve));
      const ready = async (predicate, description) => {
        const deadline = window.performance.now() + 10_000;
        while (!predicate()) {
          if (window.performance.now() >= deadline)
            throw new Error(`Timed out waiting for ${description}`);
          await frame();
        }
        await frame();
      };
      const viewButton = async (label) => {
        document.querySelector('button[aria-label="Show right pane"]:not(:disabled)')?.click();
        const row = () => document.querySelector(`.workspace-empty button[aria-label="${label}"]`);
        const chooser = 'button[aria-label="Views"]';
        await ready(() => row() ?? document.querySelector(chooser), 'Views chooser');
        if (row()) return row();
        document.querySelector(chooser).click();
        const menu = '[role="menu"][aria-label="Views"]';
        await ready(() => document.querySelector(menu), 'Views menu');
        return [...document.querySelectorAll(`${menu} [role="menuitem"]`)].find((item) =>
          item.textContent.startsWith(label),
        );
      };
      const click = (selector) => {
        const button = document.querySelector(selector);
        if (!button) throw new Error(`Missing timing control: ${selector}`);
        button.click();
      };
      const samples = [];
      // The same kind of work as painting the board's rows, and nothing of the app's: build rows
      // over the window, lay them out, and wait for the frame that paints them.
      const baseline = async (mode) => {
        const started = window.performance.now();
        const host = document.createElement('div');
        host.setAttribute('aria-hidden', 'true');
        host.style.cssText =
          'position:fixed;inset:0;z-index:2147483647;overflow:hidden;background:Canvas;color:CanvasText';
        for (let row = 0; row < baselineRows; row++) {
          const item = document.createElement('div');
          item.innerHTML = `<span>●</span><strong>Thread ${row}</strong><time>${row} min ago</time><p>An activity event with a short sentence, number ${row}</p>`;
          host.append(item);
        }
        document.body.append(host);
        void host.offsetHeight;
        await frame();
        await frame();
        const painted = window.performance.now();
        host.remove();
        samples.push({ mode, view: 'baseline', actionToFrameMs: painted - started });
      };
      try {
        (await viewButton('Plans')).click();
        await ready(() => document.querySelector('#panel-plans:not([hidden])'), 'Plans tab');
        for (const mode of ['fresh', 'warm']) {
          for (let sample = 0; sample < samplesPerMode; sample++) {
            // Alternate which goes first, so a stall falls on either as often.
            if (sample % 2 === 0) await baseline(mode);
            if (mode === 'fresh') {
              const close = document.querySelector('[aria-label="Close Status board"]');
              if (close) close.click();
              await ready(() => !document.querySelector('#panel-needs'), 'closed Status board');
            } else {
              click('#tab-plans');
              await ready(
                () => document.querySelector('#panel-plans:not([hidden])'),
                'hidden Status board',
              );
            }
            const board = await viewButton('Status board');
            responseAt = undefined;
            const started = window.performance.now();
            board.click();
            await ready(() => {
              return document.querySelector(
                `#panel-needs:not([hidden]) [data-status-id="${page.events[0].id}"]`,
              );
            }, 'latest fixture activity events');
            const painted = window.performance.now();
            const renderedRows = document.querySelectorAll('#panel-needs [data-status-id]').length;
            samples.push({
              mode,
              view: 'board',
              actionToFrameMs: painted - started,
              responseToFrameMs: responseAt === undefined ? null : painted - responseAt,
              renderedRows,
            });
            if (sample % 2) await baseline(mode);
          }
        }
        done({ samples });
      } catch (error) {
        done({ error: String(error), samples });
      } finally {
        window.fetch = fetch;
      }
    },
    fixture,
    PAINT_SAMPLES,
    BASELINE_ROWS,
  );
  process.stdout.write(
    `Status board render-only ${fixture.events.length} events beside the baseline (fixture page, next-frame upper bound): ${JSON.stringify(result)}\n`,
  );
  assert.equal(result.error, undefined);
  assert.equal(result.samples.length, 4 * PAINT_SAMPLES);
  for (const sample of result.samples.filter((sample) => sample.view === 'board')) {
    assert.ok(sample.renderedRows > 0 && sample.renderedRows < 100, JSON.stringify(sample));
    if (sample.mode === 'fresh') assert.notEqual(sample.responseToFrameMs, null);
  }
  for (const mode of ['fresh', 'warm']) {
    const timings = (view) =>
      result.samples
        .filter((sample) => sample.mode === mode && sample.view === view)
        .map((sample) => sample.actionToFrameMs);
    const fastest = Math.min(...timings('board'));
    const sorted = timings('baseline').sort((a, b) => a - b);
    const baseline = sorted[Math.floor(sorted.length / 2)];
    const allowed = Math.max(PAINT_BUDGET_MS, PAINT_BASELINE_RATIO * baseline);
    assert.ok(
      fastest < allowed,
      `fastest of ${PAINT_SAMPLES} ${mode} Status board opens took ${Math.round(fastest)} ms; allowed ${Math.round(allowed)} ms (budget ${PAINT_BUDGET_MS} ms, or ${PAINT_BASELINE_RATIO} × the baseline's median ${Math.round(baseline)} ms); samples ${JSON.stringify(timings('board').map(Math.round))}, baseline ${JSON.stringify(timings('baseline').map(Math.round))}`,
    );
  }
  await verifyStatusBoardDensity();
  return result.samples;
}
