import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined);
  return response.value;
}

describe('Cold plan rendering', () => {
  it('keeps the composer responsive while creating multiple large plans', async () => {
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: { title: 'Split large plans', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-pane-right', 'shown');
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await $('[aria-label="Message"]').waitForDisplayed();
    const result = await browser.executeAsync(async (threadId, done) => {
      const body = Array.from(
        { length: 80 },
        (_, index) =>
          `## Step ${index + 1}\n\nUpdate [the implementation](src/step-${index}.ts) and validate the result.\n\n- Keep input responsive during background work.\n- Preserve document state when switching threads.\n\n| Check | Result |\n| --- | --- |\n| Input | Immediate |\n| Backend | Pending |\n\n`,
      ).join('');
      const input = document.querySelector('[aria-label="Message"]');
      const set = Object.getOwnPropertyDescriptor(
        window.HTMLTextAreaElement.prototype,
        'value',
      ).set;
      const samples = [];
      let lastFrame = window.performance.now();
      let gaps = [];
      let frame;
      let characters = 0;
      const tick = () => {
        const now = window.performance.now();
        gaps.push(now - lastFrame);
        lastFrame = now;
        set.call(input, 'x'.repeat(++characters));
        input.dispatchEvent(new Event('input', { bubbles: true }));
        frame = window.requestAnimationFrame(tick);
      };
      frame = window.requestAnimationFrame(tick);
      try {
        for (let index = 0; index < 6; index++) {
          gaps = [];
          const started = window.performance.now();
          const plan = await window.__TAURI__.core.invoke('workflow', {
            threadId,
            operation: 'create_plan',
            input: {
              name: `Part ${index}`,
              overview: 'Split work for delegation',
              plan: `# Part ${index}\n\n${body}`,
            },
          });
          const ipcMs = window.performance.now() - started;
          await new Promise((resolve, reject) => {
            const deadline = window.setTimeout(() => {
              observer.disconnect();
              reject(new Error('Plan did not render'));
            }, 10000);
            const check = () => {
              const pane = document.querySelector('.workspace-panel:not([hidden]) .plan-preview');
              const error = pane?.querySelector('[role="alert"]');
              if (error) {
                observer.disconnect();
                window.clearTimeout(deadline);
                reject(new Error(error.textContent));
                return;
              }
              const heading = pane?.querySelector('h1');
              if (heading?.textContent !== plan.title) return;
              observer.disconnect();
              window.clearTimeout(deadline);
              resolve();
            };
            const observer = new window.MutationObserver(check);
            observer.observe(document.querySelector('.record-pane') ?? document.body, {
              subtree: true,
              childList: true,
              characterData: true,
            });
            check();
          });
          const renderedMs = window.performance.now() - started;
          await new Promise((resolve) =>
            window.requestAnimationFrame(() => window.requestAnimationFrame(resolve)),
          );
          samples.push({
            ipcMs,
            renderedMs,
            maxFrameGapMs: Math.max(...gaps),
            frames: gaps.length,
          });
        }
        done({
          samples,
          characters,
          draft: input.value.length,
          headings: document.querySelectorAll('.plan-preview h2').length,
        });
      } catch (error) {
        done({ error: String(error) });
      } finally {
        window.cancelAnimationFrame(frame);
      }
    }, threadId);
    assert.equal(result.error, undefined);
    process.stdout.write(`Cold plan rendering: ${JSON.stringify(result)}\n`);
    assert.equal(result.draft, result.characters);
    assert.equal(result.headings, 6 * 80);
    await $('.title-bar').moveTo();
    const scrollbar = await browser.execute(() => {
      const preview = document.querySelector('.workspace-panel:not([hidden]) .plan-preview');
      return {
        overflow: preview.scrollHeight - preview.clientHeight,
        gutter: preview.offsetWidth - preview.clientWidth,
        thumb: window.getComputedStyle(preview, '::-webkit-scrollbar-thumb').backgroundColor,
      };
    });
    assert.ok(scrollbar.overflow > 0, JSON.stringify(scrollbar));
    assert.equal(scrollbar.gutter, 10, JSON.stringify(scrollbar));
    assert.notEqual(scrollbar.thumb, 'rgba(0, 0, 0, 0)', 'the plan scrollbar shows without hover');
    const scroll = await browser.execute(() => {
      const preview = document.querySelector('.workspace-panel:not([hidden]) .plan-preview');
      preview.scrollTop = 900;
      preview.dispatchEvent(new Event('scroll'));
      return preview.scrollTop;
    });
    assert.ok(scroll > 0);
    await browser.refresh();
    await browser.waitUntil(
      () =>
        browser.execute((scroll) => {
          const preview = document.querySelector('.workspace-panel:not([hidden]) .plan-preview');
          return !!preview?.querySelector('h2') && Math.abs(preview.scrollTop - scroll) < 2;
        }, scroll),
      { timeoutMsg: 'Cold plan render did not restore the saved scroll position' },
    );
  });
});
