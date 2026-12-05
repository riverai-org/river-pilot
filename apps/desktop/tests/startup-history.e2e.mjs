import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';
import { seedLongTranscript } from './transcript-fixture.mjs';
import { readTranscript } from './transcript.mjs';
import { startLayoutFrames, assertStableLayoutFrames } from './layout-frames.mjs';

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

describe('Startup with saved history', () => {
  it('restores only the selected page and keeps older and retired history available', async () => {
    await $('.status-bar').waitForExist();
    const active = randomUUID();
    const retired = randomUUID();
    for (const [id, title] of [
      [active, 'Selected history'],
      [retired, 'Retired history'],
    ]) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
      seedLongTranscript(id);
    }
    await invoke('act', { action: { action: 'set_placement', id: retired, placement: 'retired' } });
    await seedThreadOnReload(active);
    await browser.refresh();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    const metadata = await invoke('snapshot');
    assert.equal(metadata.items.length, 0);
    assert.equal(metadata.threads.length, 2);
    const page = await invoke('transcript_page', { threadId: active });
    assert.equal(page.items.length, 100);
    assert.ok(page.before > 0);
    assert.ok(page.items.every((item) => item.threadId === active));
    const renderedBefore = await $$('.message.user').length;
    assert.ok(renderedBefore > 0 && renderedBefore < 200);
    assert.equal(await $('button=Load earlier messages').isExisting(), false);
    await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      viewport.scrollTop = Math.min(300, viewport.clientHeight / 2);
      viewport.dispatchEvent(new Event('scroll'));
    });
    await browser.waitUntil(async () => (await $$('.message.user').length) > renderedBefore);
    for (const id of [active, retired]) {
      const items = await readTranscript(invoke, id);
      assert.equal(items.length, 2400);
      assert.equal(new Set(items.map((item) => item.id)).size, 2400);
      assert.equal(items[0].id, 'history-0-0');
      assert.equal(items.at(-1).id, 'history-199-11');
    }
    const samples = [];
    for (let run = 0; run < 3; run++) {
      samples.push(
        await browser.executeAsync((threadId, done) => {
          const started = window.performance.now();
          window.__TAURI_INTERNALS__
            .invoke('snapshot')
            .then((snapshot) => {
              const metadataMs = window.performance.now() - started;
              return window.__TAURI_INTERNALS__
                .invoke('transcript_page', { threadId })
                .then((page) => {
                  done({
                    metadataMs,
                    totalMs: window.performance.now() - started,
                    metadataBytes: JSON.stringify(snapshot).length,
                    pageBytes: JSON.stringify(page).length,
                  });
                });
            })
            .catch((error) => done({ error: String(error) }));
        }, active),
      );
    }
    for (const sample of samples) {
      assert.equal(sample.error, undefined);
      assert.ok(sample.totalMs < 1000, JSON.stringify(sample));
    }
    process.stdout.write(`Startup saved-history metadata + page: ${JSON.stringify(samples)}\n`);
  });

  it('restores a message anchor from older pages after switching threads and reloading', async () => {
    const metadata = await invoke('snapshot');
    const active = metadata.threads.find((thread) => thread.placement === 'active').id;
    const other = randomUUID();
    await invoke('workflow', {
      threadId: other,
      operation: 'create',
      input: { title: 'Reading position switch target', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    const select = async (id) => {
      await $(`.thread-row[data-thread="${id}"]`).click();
      await $('.messages[data-history-loaded="true"]').waitForExist();
    };
    await select(active);
    const count = await $$('.message.user').length;
    assert.equal(await $('button=Load earlier messages').isExisting(), false);
    await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      viewport.scrollTop = Math.min(300, viewport.clientHeight / 2);
      viewport.dispatchEvent(new Event('scroll'));
    });
    await browser.waitUntil(async () => (await $$('.message.user').length) > count);
    const anchor = await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      const rows = document.querySelectorAll('.messages-content > .message.user');
      const row = rows[Math.floor(rows.length / 3)];
      viewport.scrollTop +=
        row.getBoundingClientRect().top - viewport.getBoundingClientRect().top + 12;
      viewport.dispatchEvent(new Event('scroll'));
      window.dispatchEvent(new Event('blur'));
      return {
        id: row.dataset.itemId,
        offset: row.getBoundingClientRect().top - viewport.getBoundingClientRect().top,
      };
    });
    await browser.waitUntil(async () => {
      const snapshot = await invoke('snapshot');
      return snapshot.threads.find((thread) => thread.id === active).scrollAnchor?.id === anchor.id;
    });
    const verify = async () => {
      await $('.messages[data-history-loaded="true"]').waitForExist();
      const offset = await browser.execute((id) => {
        const viewport = document.querySelector('.messages');
        const row = document.querySelector(`[data-item-id="${id}"]`);
        return row ? row.getBoundingClientRect().top - viewport.getBoundingClientRect().top : null;
      }, anchor.id);
      assert.notEqual(offset, null, 'Saved message is missing from restored history');
      assert.ok(Math.abs(offset - anchor.offset) < 3, JSON.stringify({ anchor, offset }));
    };
    await select(other);
    await select(active);
    await verify();
    await browser.refresh();
    await verify();
  });

  it('places restored messages and the composer correctly on their first painted frame', async () => {
    const empty = randomUUID();
    await invoke('workflow', {
      threadId: empty,
      operation: 'create',
      input: { title: 'First-frame switch target', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    for (let run = 0; run < 3; run++) {
      await $(`.thread-row[data-thread="${empty}"] .thread-select`).click();
      await $('.messages[data-history-loaded="true"]').waitForExist();
      await browser.waitUntil(async () => (await $$('.message.user')).length === 0);
      const id = randomUUID();
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title: `First-frame history ${run}`, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
      seedLongTranscript(id);
      await startLayoutFrames([
        '.composer',
        '.thread-header',
        '.messages-content > .message.user',
        '.messages-content > .message.assistant',
      ]);
      await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
      await assertStableLayoutFrames();
    }
  });
});
