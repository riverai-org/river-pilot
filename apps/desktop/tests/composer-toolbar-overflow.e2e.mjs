import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { resizeWindow } from './pane-width.mjs';
import { setTheme } from './theme.mjs';

const LONG_MODEL = 'openai/gpt-5.5-very-long-model-identifier-for-narrow-composer-toolbar';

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
  assert.equal(response.error, undefined, `invoke ${command}: ${response.error}`);
  return response.result;
}

const hosts = () => invoke('backend', { method: 'hosts', params: {} });

async function createThread(title, model) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: {
      title,
      model,
      effort: 'high',
      contextWindow: 1_000_000,
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    },
  });
  await $(`.thread-row[data-thread="${id}"]`).waitForExist({ timeout: 15_000 });
  await browser.waitUntil(
    async () => !(await invoke('snapshot')).threads.find((thread) => thread.id === id)?.setup,
    { timeoutMsg: `${title} never finished its workspace setup` },
  );
  return id;
}

/** Measures the open thread's composer toolbar geometry and hit-tests every visible button. */
const measureToolbar = (paneSelector = '.thread-pane') =>
  browser.execute((selector) => {
    const pane = document.querySelector(selector);
    const composer = pane?.querySelector('.composer:not(.new-thread-bar)');
    const controls = composer?.querySelector('.composer-controls');
    if (!composer || !controls) return null;
    const composerBox = composer.getBoundingClientRect();
    const visible = [...controls.children]
      .map((el) => {
        const box = el.getBoundingClientRect();
        const button = el.matches('button') ? el : el.querySelector('button');
        const buttonBox = button?.getBoundingClientRect();
        const hit =
          buttonBox && buttonBox.width > 0 && buttonBox.height > 0
            ? document.elementFromPoint(
                buttonBox.left + buttonBox.width / 2,
                buttonBox.top + buttonBox.height / 2,
              )
            : null;
        return {
          className: el.className,
          ariaLabel: button?.getAttribute('aria-label') ?? el.getAttribute('aria-label'),
          left: box.left,
          right: box.right,
          width: box.width,
          height: box.height,
          reachable: !button || (!!hit && button.contains(hit)),
        };
      })
      .filter((entry) => entry.width > 0 && entry.height > 0);
    const modelName = controls.querySelector('.model-button-name');
    const hostName = controls.querySelector('.host-button-name');
    const hostGlyph = controls.querySelector('.host-button-glyph');
    const effort = controls.querySelector('.model-button-effort');
    let overlaps = false;
    for (let index = 1; index < visible.length; index++) {
      if (visible[index].left < visible[index - 1].right - 0.5) overlaps = true;
    }
    return {
      innerWidth: window.innerWidth,
      docScrollWidth: document.documentElement.scrollWidth,
      composerWidth: Math.round(composerBox.width),
      composerLeft: composerBox.left,
      composerRight: composerBox.right,
      controlsClientWidth: controls.clientWidth,
      controlsScrollWidth: controls.scrollWidth,
      overlaps,
      visible,
      modelTruncated: !!modelName && modelName.scrollWidth > modelName.clientWidth + 0.5,
      modelStyle: modelName ? window.getComputedStyle(modelName).textOverflow : null,
      hostNameVisible: !!hostName && window.getComputedStyle(hostName).display !== 'none',
      hostGlyphVisible: !!hostGlyph && window.getComputedStyle(hostGlyph).display !== 'none',
      effortVisible: !!effort && window.getComputedStyle(effort).display !== 'none',
    };
  }, paneSelector);

function assertFits(metrics, label) {
  assert.ok(metrics, `${label}: composer controls were not rendered`);
  assert.ok(
    metrics.docScrollWidth <= metrics.innerWidth,
    `${label}: document overflowed horizontally (${metrics.docScrollWidth} > ${metrics.innerWidth})`,
  );
  assert.ok(
    metrics.controlsScrollWidth <= metrics.controlsClientWidth,
    `${label}: composer-controls overflowed (${metrics.controlsScrollWidth} > ${metrics.controlsClientWidth})`,
  );
  assert.equal(
    metrics.overlaps,
    false,
    `${label}: toolbar controls overlapped: ${JSON.stringify(metrics.visible)}`,
  );
  for (const child of metrics.visible) {
    assert.ok(
      child.left >= metrics.composerLeft - 0.5 && child.right <= metrics.composerRight + 0.5,
      `${label}: ${child.className} exceeded composer bounds (${child.left}..${child.right} vs ${metrics.composerLeft}..${metrics.composerRight})`,
    );
    assert.equal(
      child.reachable,
      true,
      `${label}: ${child.className} (${child.ariaLabel}) is not clickable`,
    );
  }
}

describe('Composer top toolbar at narrow widths', () => {
  it('truncates labels without horizontal overflow and keeps every control reachable', async () => {
    await $('.status-bar').waitForExist();
    await browser.waitUntil(
      async () => (await hosts()).hosts.some((host) => host.state === 'connected'),
      {
        timeout: 60_000,
        timeoutMsg: 'the peer host never linked',
      },
    );

    const primary = await createThread('Narrow composer thread', LONG_MODEL);
    const secondary = await createThread('Split companion thread', 'gpt-5.5');
    await $(`.thread-row[data-thread="${primary}"] .thread-select`).click();
    await $('.composer:not(.new-thread-bar) button[aria-label="Host"]').waitForDisplayed({
      timeout: 15_000,
    });
    await $('.composer:not(.new-thread-bar) .context-ring').waitForDisplayed({ timeout: 15_000 });

    const original = await browser.getWindowSize();
    try {
      // Check medium and minimum narrow window widths, including opening the host menu at each.
      for (const width of [760, 500, 420]) {
        await resizeWindow(width, 680);
        const metrics = await measureToolbar();
        assertFits(metrics, `width ${width}px`);

        await $('.composer button[aria-label="Host"]').click();
        await $('.host-menu').waitForDisplayed({ timeout: 5_000 });
        const hostMenuBox = await browser.execute(() => {
          const composer = document
            .querySelector('.composer:not(.new-thread-bar)')
            .getBoundingClientRect();
          const box = document.querySelector('.host-menu').getBoundingClientRect();
          return {
            left: box.left,
            right: box.right,
            composerLeft: composer.left,
            composerRight: composer.right,
            innerWidth: window.innerWidth,
          };
        });
        assert.ok(
          hostMenuBox.left >= 0 &&
            hostMenuBox.right <= hostMenuBox.innerWidth &&
            hostMenuBox.left >= hostMenuBox.composerLeft - 0.5 &&
            hostMenuBox.right <= hostMenuBox.composerRight + 0.5,
          `host menu overflowed at ${width}px: ${JSON.stringify(hostMenuBox)}`,
        );
        await browser.keys('Escape');
        await $('.host-menu').waitForExist({ reverse: true, timeout: 5_000 });
      }

      // At the 420px minimum window width, model name truncates with an ellipsis while
      // secondary model metadata collapses and every control stays accessible and clickable.
      const narrow = await measureToolbar();
      assert.equal(
        narrow.modelTruncated,
        true,
        `expected model name to truncate at 420px: ${JSON.stringify(narrow)}`,
      );
      assert.equal(narrow.modelStyle, 'ellipsis');
      assert.equal(narrow.effortVisible, false, 'effort metadata should collapse at narrow width');

      if (process.env.RIVER_PILOT_TEST_RESULTS) {
        for (const theme of ['dark', 'light']) {
          await setTheme(theme);
          await browser.saveScreenshot(
            join(process.env.RIVER_PILOT_TEST_RESULTS, `composer-toolbar-narrow-420-${theme}.png`),
          );
        }
        await setTheme('dark');
      }

      // Every toolbar control opens its menu/dialog cleanly within the narrow viewport.
      await $('.composer button[aria-label="Model"]').click();
      await $('[aria-label="Model search"]').waitForDisplayed({ timeout: 5_000 });
      await browser.keys('Escape');
      await $('.palette').waitForExist({ reverse: true, timeout: 5_000 });

      await $('.composer .context-ring').click();
      await $('.context-usage').waitForDisplayed({ timeout: 5_000 });
      assertFits(await measureToolbar(), '420px with context popover open');
      const contextBox = await browser.execute(() => {
        const box = document.querySelector('.context-usage').getBoundingClientRect();
        return { left: box.left, right: box.right, innerWidth: window.innerWidth };
      });
      assert.ok(
        contextBox.left >= 0 && contextBox.right <= contextBox.innerWidth,
        `context popover overflowed narrow viewport: ${JSON.stringify(contextBox)}`,
      );
      await $('.composer .context-ring').click();
      await $('.context-usage').waitForExist({ reverse: true, timeout: 5_000 });

      // In a split view with a <=300px composer, the host selector collapses to its machine icon
      // while remaining reachable and keeping its accessibility label.
      await browser.execute(
        (left, right) => {
          window.localStorage.setItem('river-pilot-pane-start', 'takeover');
          window.localStorage.setItem(
            'river-pilot-split',
            JSON.stringify({ left, right, ratio: 0.5, focus: 'left' }),
          );
          window.localStorage.setItem('river-pilot-selected', left);
        },
        primary,
        secondary,
      );
      await browser.refresh();
      await resizeWindow(860, 680);
      await browser.waitUntil(
        async () =>
          (await browser.execute(
            () => document.querySelectorAll('.thread-pane .composer-controls').length,
          )) === 2,
        { timeout: 15_000, timeoutMsg: 'split view never showed both composers' },
      );
      const splitLeft = await measureToolbar('.thread-pane:first-of-type');
      assertFits(splitLeft, 'narrow split pane (left)');
      assert.ok(
        splitLeft.composerWidth <= 300,
        `expected split composer <= 300px, got ${splitLeft.composerWidth}px`,
      );
      assert.equal(
        splitLeft.hostNameVisible,
        false,
        'host label should collapse in <=300px composer',
      );
      assert.equal(
        splitLeft.hostGlyphVisible,
        true,
        'host machine icon should show in <=300px composer',
      );

      if (process.env.RIVER_PILOT_TEST_RESULTS) {
        await browser.saveScreenshot(
          join(process.env.RIVER_PILOT_TEST_RESULTS, 'composer-toolbar-split-icon.png'),
        );
      }

      await $('.thread-pane:first-of-type button[aria-label="Host"]').click();
      await $('.thread-pane:first-of-type .host-menu').waitForDisplayed({ timeout: 5_000 });
      const splitMenuBox = await browser.execute(() => {
        const pane = document.querySelector('.thread-pane:first-of-type');
        const composer = pane.querySelector('.composer').getBoundingClientRect();
        const box = pane.querySelector('.host-menu').getBoundingClientRect();
        return {
          left: box.left,
          right: box.right,
          composerLeft: composer.left,
          composerRight: composer.right,
          innerWidth: window.innerWidth,
        };
      });
      assert.ok(
        splitMenuBox.left >= 0 &&
          splitMenuBox.right <= splitMenuBox.innerWidth &&
          splitMenuBox.left >= splitMenuBox.composerLeft - 0.5 &&
          splitMenuBox.right <= splitMenuBox.composerRight + 0.5,
        `split host menu overflowed: ${JSON.stringify(splitMenuBox)}`,
      );
      await browser.keys('Escape');
      await $('.thread-pane:first-of-type .host-menu').waitForExist({
        reverse: true,
        timeout: 5_000,
      });
    } finally {
      await browser.execute(() => window.localStorage.removeItem('river-pilot-split'));
      await browser.setWindowSize(original.width, original.height);
    }

    assert.deepEqual(await browser.execute(() => window.__riverPilotErrors), []);
  });
});
