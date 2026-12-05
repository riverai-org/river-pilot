import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme, settleAnimations } from './theme.mjs';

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

async function createThread(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  return id;
}

async function setClearwater(mode) {
  await browser.execute(() => {
    window.localStorage.setItem('river-pilot-palette', 'clearwater');
    document.documentElement.dataset.palette = 'clearwater';
    delete document.documentElement.dataset.glass;
  });
  await setTheme(mode);
  await settleAnimations();
}

async function readPaneRects() {
  return browser.execute(() => {
    const header = document.querySelector('.document-pane .workspace-header');
    const panel = document.querySelector('.document-pane .workspace-panel:not([hidden])');
    const opening = document.querySelector('.document-pane .file-opening');
    return {
      headerTop: header ? header.getBoundingClientRect().top : null,
      panelTop: panel ? panel.getBoundingClientRect().top : null,
      openingVisible: !!opening,
      openingText: opening?.textContent?.trim() ?? null,
      alertCount: document.querySelectorAll('.document-pane [role="alert"]').length,
    };
  });
}

async function clickChatLink(label) {
  await browser.waitUntil(
    async () =>
      await browser.execute((label) => {
        const link = [
          ...document.querySelectorAll('.message.user .markdown a.file-reference'),
        ].find((el) => el.textContent?.trim() === label);
        if (!link) return false;
        link.click();
        return true;
      }, label),
    { timeout: 10000, timeoutMsg: `chat file link "${label}" did not appear` },
  );
}

describe('File link open, already-open focus, error handling, and zero layout jump', () => {
  it('keeps panel content stationary during loading and failed opens, focuses already-open tabs immediately while revalidating, and reports failures without a pane banner', async () => {
    await $('.status-bar').waitForExist();
    const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
    const resultsDir = process.env.RIVER_PILOT_TEST_RESULTS ?? 'test-results';
    fs.mkdirSync(resultsDir, { recursive: true });

    const notesPath = path.join(workspace, 'notes.md');
    const dashboardPath = path.join(workspace, 'cos-dashboard.html');
    const retryPath = path.join(workspace, 'retry-doc.md');

    fs.writeFileSync(
      notesPath,
      '# Architecture Notes\n\nExisting document open in the right panel while opening another file link.\n\n- Keep panel content stationary\n- Never shift the tab strip or body downward\n',
    );
    fs.writeFileSync(
      dashboardPath,
      '<!doctype html><html><body style="font-family:system-ui;padding:20px"><h1>Chief of Staff Dashboard</h1><p>Loaded cleanly without layout shift.</p></body></html>',
    );
    fs.writeFileSync(retryPath, '# Recovered Document\n\nOpened after transient failure.\n');

    await setClearwater('light');

    const thread = await createThread('File link loading check');
    await $(`.thread-row[data-thread="${thread}"] .thread-select`).click();

    const composer = $('textarea[aria-label="Message"]');
    await composer.waitForDisplayed();

    const message = [
      `First open [notes](${notesPath}).`,
      `Then click [dashboard](${dashboardPath}) or [retry-doc](${retryPath}).`,
    ].join('\n');
    await composer.setValue(message);
    await $('button[aria-label="Send"]').click();

    await $('.message.assistant').waitForDisplayed({ timeout: 15000 });
    await browser.waitUntil(
      async () => (await $$('.message.user .markdown a.file-reference')).length === 3,
      { timeout: 15000 },
    );

    // 1. Open notes.md so the right panel is open with content visible below .workspace-header.
    await clickChatLink('notes');
    await browser.waitUntil(
      async () =>
        await browser.execute(() =>
          document
            .querySelector('.workspace-panel:not([hidden])')
            ?.textContent?.includes('Architecture Notes'),
        ),
      { timeout: 10000, timeoutMsg: 'notes.md did not open in the workspace pane' },
    );
    await settleAnimations();

    // 2. Gate preview_document so we can measure exact bounding-box geometry before, during, and after loading.
    const beforeRects = await readPaneRects();
    assert.notEqual(beforeRects.headerTop, null, 'workspace header must exist');
    assert.notEqual(beforeRects.panelTop, null, 'active workspace panel must exist');

    await browser.execute(() => {
      const originalFetch = window.fetch;
      const previewUrl = window.__TAURI_INTERNALS__.convertFileSrc('preview_document', 'ipc');
      window.__previewGate = {
        calls: 0,
        held: [],
        failNext: false,
        failedCount: 0,
        releaseAll() {
          for (const item of this.held.splice(0))
            item.resolve(originalFetch(item.input, item.options));
        },
        restore() {
          this.releaseAll();
          window.fetch = originalFetch;
        },
      };
      window.fetch = (input, options) => {
        if (input === previewUrl) {
          window.__previewGate.calls++;
          if (window.__previewGate.failNext) {
            window.__previewGate.failNext = false;
            window.__previewGate.failedCount++;
            return Promise.resolve(
              new window.Response(JSON.stringify('opening document: permission denied'), {
                headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'error' },
              }),
            );
          }
          return new Promise((resolve) => {
            window.__previewGate.held.push({ input, options, resolve });
          });
        }
        return originalFetch(input, options);
      };
    });

    try {
      await clickChatLink('dashboard');
      await browser.waitUntil(
        async () => (await browser.execute(() => window.__previewGate.held.length)) === 1,
        { timeout: 5000, timeoutMsg: 'preview_document was never called for dashboard link' },
      );

      // Wait for the delayed loading indicator to become visible.
      await browser.waitUntil(async () => (await readPaneRects()).openingVisible, {
        timeout: 5000,
        timeoutMsg: '.file-opening loading indicator never appeared on slow preview_document',
      });
      await settleAnimations();

      const duringRects = await readPaneRects();
      const headerDelta = duringRects.headerTop - beforeRects.headerTop;
      const panelDelta = duringRects.panelTop - beforeRects.panelTop;
      process.stdout.write(
        `[native WebKitGTK] loading geometry: headerDelta=${headerDelta}px panelDelta=${panelDelta}px text=${JSON.stringify(duringRects.openingText)}\n`,
      );

      await browser.saveScreenshot(path.join(resultsDir, 'file-link-loading-light.png'));
      await setClearwater('dark');
      await browser.saveScreenshot(path.join(resultsDir, 'file-link-loading-dark.png'));
      await setClearwater('light');

      assert.equal(
        headerDelta,
        0,
        `workspace header shifted vertically during loading (delta=${headerDelta}px)`,
      );
      assert.equal(
        panelDelta,
        0,
        `workspace panel shifted vertically during loading (delta=${panelDelta}px)`,
      );

      // Release the preview gate -> dashboard opens with zero shift.
      await browser.execute(() => window.__previewGate.releaseAll());
      await browser.waitUntil(
        async () =>
          await browser.execute(
            () =>
              !document.querySelector('.document-pane .file-opening') &&
              !!document.querySelector('.workspace-panel:not([hidden]) iframe.html-preview'),
          ),
        { timeout: 10000, timeoutMsg: 'cos-dashboard.html preview did not open after release' },
      );
      const afterRects = await readPaneRects();
      assert.equal(
        afterRects.headerTop - beforeRects.headerTop,
        0,
        'workspace header shifted after dashboard loaded',
      );

      // 3. Switch back to notes.md, then click [dashboard] again while preview_document is STILL GATED ->
      // focuses already-open tab IMMEDIATELY without waiting on preview_document and with zero loading pill.
      await browser.execute(() => {
        const notesTab = [...document.querySelectorAll('.editor-tab [role="tab"]')].find((el) =>
          el.textContent?.includes('notes.md'),
        );
        notesTab?.click();
      });
      await browser.waitUntil(
        async () =>
          await browser.execute(() =>
            document
              .querySelector('.editor-tab.active [role="tab"]')
              ?.textContent?.includes('notes.md'),
          ),
        { timeout: 5000 },
      );

      await clickChatLink('dashboard');
      await browser.waitUntil(
        async () =>
          await browser.execute(() =>
            document
              .querySelector('.editor-tab.active [role="tab"]')
              ?.textContent?.includes('cos-dashboard.html'),
          ),
        {
          timeout: 5000,
          timeoutMsg: 'clicking already-open dashboard link did not focus its tab immediately',
        },
      );
      // Still gated: tab focused immediately with zero .file-opening indicator.
      assert.equal(
        (await readPaneRects()).openingVisible,
        false,
        'focusing an already-open tab while revalidating must not show .file-opening',
      );
      await browser.execute(() => window.__previewGate.releaseAll());

      // Close the right panel, then click [dashboard] again while preview_document is gated ->
      // reopens right panel immediately without waiting on preview_document.
      await browser.execute(() => {
        document.querySelector('button[aria-label="Hide right pane"]')?.click();
      });
      await browser.waitUntil(
        async () =>
          (await browser.execute(() => document.querySelector('.app')?.dataset.right)) === 'hidden',
        { timeout: 5000 },
      );
      await clickChatLink('dashboard');
      await browser.waitUntil(
        async () =>
          (await browser.execute(() => document.querySelector('.app')?.dataset.right)) !== 'hidden',
        {
          timeout: 5000,
          timeoutMsg:
            'clicking already-open file link did not reopen closed right panel immediately',
        },
      );
      assert.equal(
        (await readPaneRects()).openingVisible,
        false,
        'reopening a closed right panel for an already-open tab must not show .file-opening',
      );
      await browser.execute(() => window.__previewGate.releaseAll());

      // 4. Failed preview_document preserves the active document with ZERO vertical shift and no pane-wide error banner,
      // and clicking again after recovery opens retry-doc.md cleanly.
      const rectsBeforeError = await readPaneRects();
      await browser.execute(() => {
        window.__previewGate.failNext = true;
      });
      await clickChatLink('retry-doc');
      await browser.waitUntil(
        async () => (await browser.execute(() => window.__previewGate.failedCount)) === 1,
        { timeout: 5000 },
      );
      await settleAnimations();

      const errorRects = await readPaneRects();
      assert.equal(
        errorRects.alertCount,
        0,
        'failed file open must not render a pane error banner',
      );
      assert.equal(
        errorRects.headerTop - rectsBeforeError.headerTop,
        0,
        'workspace header shifted vertically after failed open',
      );
      assert.equal(
        errorRects.panelTop - rectsBeforeError.panelTop,
        0,
        'workspace panel shifted vertically after failed open',
      );
      assert.equal(
        await browser.execute(() =>
          document
            .querySelector('.editor-tab.active [role="tab"]')
            ?.textContent?.includes('cos-dashboard.html'),
        ),
        true,
        'active dashboard tab should stay open after another file fails to open',
      );

      // Restore fetch and click retry-doc again -> opens cleanly.
      await browser.execute(() => {
        window.__previewGate.restore();
      });
      await clickChatLink('retry-doc');
      await browser.waitUntil(
        async () =>
          await browser.execute(() =>
            document
              .querySelector('.editor-tab.active [role="tab"]')
              ?.textContent?.includes('retry-doc.md'),
          ),
        { timeout: 10000, timeoutMsg: 'retry-doc.md did not open after recovery' },
      );
    } finally {
      await browser.execute(() => window.__previewGate?.restore());
    }
  });
});
