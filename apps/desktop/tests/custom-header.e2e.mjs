import assert from 'node:assert/strict';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

describe('Frameless custom header bar (Linux & Windows)', () => {
  it('renders a single integrated header bar with menus and window controls', async function () {
    if (process.platform !== 'linux' && process.platform !== 'win32') {
      this.skip();
    }

    await $('.title-bar').waitForExist({ timeout: 15_000 });

    const header = await browser.execute(() => {
      const bar = document.querySelector('.title-bar');
      const rect = bar?.getBoundingClientRect();
      const side = bar?.querySelector('.title-side');
      const sideRect = side?.getBoundingClientRect();
      const menuBar = document.querySelector('.custom-menu-bar');
      const menuBarRect = menuBar?.getBoundingClientRect();
      const triggers = [...document.querySelectorAll('.custom-menu-trigger')].map(
        (button) => button.textContent,
      );
      const controls = [...document.querySelectorAll('.window-control')].map((button) =>
        button.getAttribute('aria-label'),
      );
      return {
        customHeaderFlag: 'customHeader' in document.documentElement.dataset,
        platformFlag:
          'linux' in document.documentElement.dataset ||
          'windows' in document.documentElement.dataset,
        top: rect?.top ?? -1,
        height: rect?.height ?? 0,
        menuBarTag: menuBar?.tagName ?? null,
        menuBarFlexGrow: menuBar ? window.getComputedStyle(menuBar).flexGrow : null,
        dragGap: sideRect && menuBarRect ? Math.round(sideRect.right - menuBarRect.right) : 0,
        triggers,
        controls,
        resizeEdges: document.querySelectorAll('.window-resize-edge').length,
      };
    });

    assert.equal(header.customHeaderFlag, true);
    assert.equal(header.platformFlag, true);
    assert.equal(header.top, 0);
    assert.ok(
      header.height >= 36 && header.height <= 44,
      `unexpected header height ${header.height}`,
    );
    assert.equal(header.menuBarTag, 'DIV');
    assert.equal(header.menuBarFlexGrow, '0');
    assert.ok(
      header.dragGap > 100,
      `expected open drag region beside the menu bar, got ${header.dragGap}px`,
    );
    assert.deepEqual(header.triggers.slice(0, 5), ['File', 'Edit', 'View', 'Go', 'Help']);
    assert.deepEqual(header.controls, ['Minimize', 'Maximize', 'Close']);
    assert.equal(header.resizeEdges, 8);

    // Open File menu and trigger Settings…
    const fileTrigger = await $('.custom-menu-trigger=File');
    await fileTrigger.click();
    const fileMenu = await $('[role="menu"][aria-label="File menu"]');
    await fileMenu.waitForDisplayed({ timeout: 5_000 });
    const settingsItem = await fileMenu.$('button*=Settings…');
    await settingsItem.click();
    const settingsDialog = '[role="dialog"][aria-label="Settings"]';
    await $(settingsDialog).waitForDisplayed({ timeout: 5_000 });

    // Close Settings with Escape.
    await browser.keys('Escape');
    await $(settingsDialog).waitForExist({ reverse: true, timeout: 5_000 });

    // Verify menu-scoped shortcut Ctrl+, still opens Settings without a native menu bar.
    await browser.keys(['Control', ',']);
    await $(settingsDialog).waitForDisplayed({ timeout: 5_000 });
    await browser.keys('Escape');
    await $(settingsDialog).waitForExist({ reverse: true, timeout: 5_000 });

    // Verify window controls remain reachable (portaled into the top-layer modal) while a
    // native showModal() dialog is open.
    const modalControlsHit = await browser.execute(async () => {
      const dialog = document.createElement('dialog');
      dialog.className = 'modal';
      dialog.textContent = 'Modal check';
      document.body.append(dialog);
      dialog.showModal();
      await new Promise((resolve) =>
        window.requestAnimationFrame(() => window.requestAnimationFrame(resolve)),
      );
      const controls = [...dialog.querySelectorAll('.window-control')];
      const hitLabels = controls.map((button) => {
        const rect = button.getBoundingClientRect();
        const hit = document.elementFromPoint(
          rect.left + rect.width / 2,
          rect.top + rect.height / 2,
        );
        return hit && button.contains(hit) ? button.getAttribute('aria-label') : null;
      });
      dialog.close();
      dialog.remove();
      return hitLabels;
    });
    assert.deepEqual(modalControlsHit, ['Minimize', 'Maximize', 'Close']);

    assert.deepEqual(await browser.execute(() => window.__riverPilotErrors), []);
  });

  it('keeps internal layout and header controls fitted without overflow across resizes', async function () {
    if (process.platform !== 'linux') {
      this.skip();
    }

    await $('.app').waitForExist({ timeout: 15_000 });
    const original = await browser.getWindowSize();

    try {
      const steps = [
        { width: 1200, height: 760, expectedLayout: 'wide' },
        { width: 900, height: 680, expectedLayout: 'medium' },
        { width: 640, height: 640, expectedLayout: 'narrow' },
        { width: 1200, height: 760, expectedLayout: 'wide' },
      ];

      for (const step of steps) {
        await browser.setWindowSize(step.width, step.height);
        await browser.waitUntil(
          () =>
            browser.execute(
              (expectedLayout, w, h) => {
                const app = document.querySelector('.app');
                return (
                  app?.getAttribute('data-layout') === expectedLayout &&
                  Math.abs(window.innerWidth - w) <= 4 &&
                  Math.abs(window.innerHeight - h) <= 4
                );
              },
              step.expectedLayout,
              step.width,
              step.height,
            ),
          {
            timeout: 5_000,
            timeoutMsg: `viewport never settled to ${step.width}x${step.height} (${step.expectedLayout})`,
          },
        );

        const metrics = await browser.execute(() => {
          const app = document.querySelector('.app');
          const close = document.querySelector('.window-control.close');
          const appRect = app?.getBoundingClientRect();
          const closeRect = close?.getBoundingClientRect();
          return {
            innerWidth: window.innerWidth,
            innerHeight: window.innerHeight,
            scrollWidth: document.documentElement.scrollWidth,
            scrollHeight: document.documentElement.scrollHeight,
            appWidth: appRect?.width ?? 0,
            appHeight: appRect?.height ?? 0,
            closeRight: closeRect?.right ?? -1,
            closeBottom: closeRect?.bottom ?? -1,
            layout: app?.getAttribute('data-layout'),
          };
        });

        assert.equal(metrics.layout, step.expectedLayout);
        assert.ok(
          Math.abs(metrics.appWidth - metrics.innerWidth) <= 1,
          `app width ${metrics.appWidth} diverged from innerWidth ${metrics.innerWidth}`,
        );
        assert.ok(
          Math.abs(metrics.appHeight - metrics.innerHeight) <= 1,
          `app height ${metrics.appHeight} diverged from innerHeight ${metrics.innerHeight}`,
        );
        assert.ok(
          metrics.scrollWidth <= metrics.innerWidth,
          `horizontal overflow: scrollWidth ${metrics.scrollWidth} > innerWidth ${metrics.innerWidth}`,
        );
        assert.ok(
          metrics.scrollHeight <= metrics.innerHeight,
          `vertical overflow: scrollHeight ${metrics.scrollHeight} > innerHeight ${metrics.innerHeight}`,
        );
        assert.ok(
          metrics.closeRight > 0 && metrics.closeRight <= metrics.innerWidth + 1,
          `close button clipped horizontally: right=${metrics.closeRight}, innerWidth=${metrics.innerWidth}`,
        );
        assert.ok(
          metrics.closeBottom > 0 && metrics.closeBottom <= metrics.innerHeight + 1,
          `close button clipped vertically: bottom=${metrics.closeBottom}, innerHeight=${metrics.innerHeight}`,
        );
      }
    } finally {
      await browser.setWindowSize(original.width, original.height);
    }

    assert.deepEqual(await browser.execute(() => window.__riverPilotErrors), []);
  });
});
