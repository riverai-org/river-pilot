import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { before, describe, it } from 'mocha';
import { setTheme } from './theme.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined, `invoke ${command}: ${response.error}`);
  return response.value;
}

async function create(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, model: 'gpt-5.5', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`.thread-row[data-thread="${id}"]`).waitForExist({ timeout: 15_000 });
  await browser.waitUntil(
    async () => !(await invoke('snapshot')).threads.find((thread) => thread.id === id)?.setup,
    { timeoutMsg: `${title} never finished its workspace setup` },
  );
  return id;
}

const PALETTES = ['clearwater', 'mac', 'river-pilot', 'sakura'];

/**
 * Every chat starts under a line: the title bar's, the tab strip's or a split pane's bar's. Each
 * shows the layout's lines that head a pane: their colours, and anything painted over a chat's top.
 */
function lines() {
  return browser.execute(() => {
    const shown = (element) => element.getClientRects().length > 0;
    // `--border` as a colour the window draws, to compare with a computed border.
    const probe = document.createElement('div');
    probe.style.color = 'var(--border)';
    document.body.append(probe);
    const border = window.getComputedStyle(probe).color;
    probe.remove();
    const rule = (element) => {
      const style = window.getComputedStyle(element);
      return {
        width: style.borderBottomWidth,
        style: style.borderBottomStyle,
        color: style.borderBottomColor,
      };
    };
    const ruled = (selector) => [...document.querySelectorAll(selector)].filter(shown).map(rule);
    const overlays = [...document.querySelectorAll('.thread-pane > .thread-header')].flatMap(
      (header) =>
        ['::before', '::after'].map((pseudo) => {
          const style = window.getComputedStyle(header, pseudo);
          return { pseudo, content: style.content, background: style.backgroundImage };
        }),
    );
    return {
      border,
      pane: document.querySelector('.app')?.dataset.pane,
      panes: document.querySelectorAll('.thread-pane').length,
      titleBar: ruled('.title-bar'),
      strip: ruled('.workspace-header'),
      splitBar: ruled('.split-pane-bar'),
      overlays,
    };
  });
}

/** Opens the window in `palette` with the workspace pane `start`ed as tabs or a sidebar. */
async function openIn(palette, start, split) {
  await browser.execute(
    (palette, start, split) => {
      window.localStorage.setItem('river-pilot-palette', palette);
      window.localStorage.setItem('river-pilot-pane-start', start);
      window.localStorage.setItem('river-pilot-chief-hint', 'seen');
      window.localStorage.setItem('river-pilot-strip-hint', 'seen');
      if (split) {
        window.localStorage.setItem('river-pilot-split', JSON.stringify(split));
        window.localStorage.setItem('river-pilot-selected', split.right);
      } else window.localStorage.removeItem('river-pilot-split');
    },
    palette,
    start,
    split,
  );
  await browser.refresh();
  await browser.waitUntil(
    () =>
      browser.execute(
        (palette, panes) =>
          (document.documentElement.dataset.palette ?? 'river-pilot') === palette &&
          document.querySelectorAll('.thread-pane > .thread-header').length === panes,
        palette,
        split ? 2 : 1,
      ),
    { timeoutMsg: `the window never came up in ${palette}` },
  );
}

describe('Lines under the window and pane headers', () => {
  let alpha;
  let beta;

  before(async () => {
    await $('.status-bar').waitForExist();
    // Wide enough for the workspace pane as a sidebar beside the chat, not a sheet over it.
    await browser.setWindowSize(1440, 800);
    await browser.waitUntil(async () => (await browser.execute(() => window.innerWidth)) === 1440, {
      timeoutMsg: 'the window never became 1440px wide',
    });
    alpha = await create('Header lines alpha');
    beta = await create('Header lines beta');
    await $(`.thread-row[data-thread="${alpha}"] .thread-select`).click();
    await browser.waitUntil(
      async () => (await $('.title-bar h1').getText()) === 'Header lines alpha',
      {
        timeoutMsg: 'the thread never opened',
      },
    );
  });

  it('draws a line under the title bar, the tab strip and a split pane, and paints nothing over a chat', async () => {
    const LAYOUTS = [
      // The pane as tabs in the chat's place: the strip heads the conversation.
      { name: 'tabs', start: 'takeover', strips: 1 },
      // The pane as a sidebar beside the chat: the chat starts under the title bar.
      { name: 'sidebar', start: 'beside', strips: 1, show: true },
      // Two chats side by side, each under its own bar.
      {
        name: 'split',
        start: 'takeover',
        strips: 1,
        split: () => ({ left: alpha, right: beta, ratio: 0.5, focus: 'right' }),
      },
    ];
    const failures = [];
    let checked = 0;
    for (const layout of LAYOUTS)
      for (const palette of PALETTES) {
        await openIn(palette, layout.start, layout.split?.());
        if (layout.show) {
          const show = $('button[aria-label="Show right pane"]');
          if (await show.isExisting()) await show.click();
          await $('aside.document-pane .workspace-header').waitForDisplayed();
        }
        for (const mode of ['light', 'dark']) {
          await setTheme(mode);
          const where = `${palette} ${mode}, ${layout.name}`;
          const found = await lines();
          if (process.env.RIVER_PILOT_TEST_RESULTS && ['clearwater', 'mac'].includes(palette))
            await browser.saveScreenshot(
              join(process.env.RIVER_PILOT_TEST_RESULTS, `${palette}-${mode}-${layout.name}.png`),
            );
          const expected = {
            titleBar: 1,
            strip: layout.strips,
            splitBar: layout.split ? 2 : 0,
          };
          for (const [name, count] of Object.entries(expected)) {
            if (found[name].length !== count) {
              failures.push(`${where}: ${count} ${name} expected, ${found[name].length} shown`);
              continue;
            }
            for (const line of found[name])
              if (line.width !== '1px' || line.style !== 'solid' || line.color !== found.border)
                failures.push(
                  `${where}: ${name} has ${line.width} ${line.style} ${line.color} under it, not 1px solid ${found.border}`,
                );
          }
          for (const overlay of found.overlays)
            if (overlay.background !== 'none' || !['none', 'normal'].includes(overlay.content))
              failures.push(
                `${where}: the chat's header paints ${overlay.content} on ${overlay.background} (${overlay.pseudo}) over the chat`,
              );
          checked += 1;
        }
      }
    assert.deepEqual(failures, []);
    assert.equal(checked, LAYOUTS.length * PALETTES.length * 2);
  });
});
