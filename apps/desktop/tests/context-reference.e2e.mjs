import assert from 'node:assert/strict';
import { statSync } from 'node:fs';
import { browser, $ } from '@wdio/globals';
import { afterEach, describe, it } from 'mocha';

async function snapshot() {
  return browser.executeAsync((done) => window.__TAURI__.core.invoke('snapshot').then(done));
}

async function openMenu(id) {
  await browser.execute((id) => {
    const row = document.querySelector(`[data-thread="${id}"]`);
    const rect = row.getBoundingClientRect();
    row.dispatchEvent(
      new window.MouseEvent('contextmenu', {
        bubbles: true,
        clientX: rect.left + 4,
        clientY: rect.top + 4,
      }),
    );
  }, id);
  await $('.context-menu').waitForDisplayed();
}

async function gateExport() {
  await browser.execute(() => {
    const fetch = window.fetch;
    const workflowUrl = window.__TAURI_INTERNALS__.convertFileSrc('workflow', 'ipc');
    window.contextExportCalls = 0;
    window.__riverPilotClipboard = undefined;
    window.restoreContextFetch = () => {
      window.fetch = fetch;
    };
    window.fetch = (url, options) => {
      if (url === workflowUrl && JSON.parse(options.body).operation === 'export') {
        window.contextExportCalls++;
        return new Promise((resolve) => {
          window.finishContextExport = (error) =>
            resolve(
              error
                ? new window.Response(JSON.stringify(error), {
                    headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'error' },
                  })
                : fetch(url, options),
            );
        });
      }
      return fetch(url, options);
    };
  });
}

describe('Copy context reference', () => {
  afterEach(async () =>
    browser.execute(() => {
      window.restoreContextFetch?.();
      delete window.restoreContextFetch;
      delete window.finishContextExport;
      delete window.contextExportCalls;
    }),
  );

  it('acknowledges slow exports, prevents duplicate copies, and confirms the clipboard write', async () => {
    await $('.status-bar').waitForExist();
    await browser.keys(['Meta', 'n']);
    // The window with no thread open has a message box too, so wait for the thread itself.
    await $('.composer:not(.new-thread-bar) [aria-label="Message"]').waitForDisplayed();
    const thread = (await snapshot()).threads[0];
    await gateExport();
    await openMenu(thread.id);
    await $('.context-menu').$('button=Copy context reference').click();
    const pending = $('.context-menu').$('button=Copying context reference…');
    await pending.waitForDisplayed();
    assert.equal(await pending.isEnabled(), false);
    assert.equal(await browser.execute(() => window.__riverPilotClipboard ?? null), null);
    await browser.keys('Escape');
    await openMenu(thread.id);
    assert.equal(await pending.isEnabled(), false);
    assert.equal(await browser.execute(() => window.contextExportCalls), 1);
    await browser.execute(() => window.finishContextExport());
    await browser.waitUntil(async () =>
      Boolean(await browser.execute(() => window.__riverPilotClipboard)),
    );
    const copied = await browser.execute(() => window.__riverPilotClipboard);
    assert.ok(
      copied.includes(
        `Thread: ${thread.title}\nID: ${thread.id}\nWorktree: ${thread.cwd}\nBranch:`,
      ),
    );
    for (const label of ['Record', 'Transcript']) {
      const path = copied
        .split('\n')
        .find((line) => line.startsWith(`${label}: `))
        .slice(label.length + 2);
      assert.equal(statSync(path).isFile(), true);
    }
    await $('.toast').waitForDisplayed();
    assert.match(await $('.toast').getText(), /Copied context reference/);
    assert.equal(await $('.context-menu').isExisting(), false);
  });

  it('reports export failure without claiming a copy and allows an explicit retry', async () => {
    const thread = (await snapshot()).threads[0];
    await gateExport();
    await openMenu(thread.id);
    await $('.context-menu').$('button=Copy context reference').click();
    await $('.context-menu').$('button=Copying context reference…').waitForDisplayed();
    const loggedBefore = await browser.execute(() => (window.__riverPilotDebugLog ?? []).length);
    await browser.execute(() => window.finishContextExport('Archive directory is not writable'));
    await browser.waitUntil(async () =>
      browser.execute(
        (from) =>
          (window.__riverPilotDebugLog ?? [])
            .slice(from)
            .some((entry) =>
              /Could not copy context reference.*Archive directory is not writable/s.test(entry),
            ),
        loggedBefore,
      ),
    );
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
    assert.equal(await browser.execute(() => window.__riverPilotClipboard ?? null), null);
    await $('.context-menu').$('button=Copy context reference').click();
    await $('.context-menu').$('button=Copying context reference…').waitForDisplayed();
    assert.equal(await browser.execute(() => window.contextExportCalls), 2);
    await browser.execute(() => window.finishContextExport());
    await browser.waitUntil(async () =>
      Boolean(await browser.execute(() => window.__riverPilotClipboard)),
    );
    assert.ok((await browser.execute(() => window.__riverPilotClipboard)).includes(thread.id));
  });
});
