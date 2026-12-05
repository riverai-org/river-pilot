import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { randomUUID } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';

async function invoke(command, args = {}) {
  const result = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(result.error, undefined);
  return result.value;
}

describe('Binary file links', () => {
  it('offers an external app without treating binary files as text or launching on click', async () => {
    const cwd = process.env.RIVER_PILOT_TEST_WORKSPACE;
    const id = randomUUID();
    const audio = join(cwd, 'audio.mp3');
    const note = join(cwd, 'Links.md');
    const bytes = Buffer.from([0xff, 0xfb, 0x90, 0x00]);
    await writeFile(audio, bytes);
    await writeFile(note, '[Open audio](audio.mp3)\n');
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Binary links', cwd },
    });
    await seedThreadOnReload(id);
    await browser.refresh();
    await $(`[data-thread="${id}"]`).waitForDisplayed();
    await browser.execute(() => {
      const original = window.fetch;
      const url = window.__TAURI_INTERNALS__.convertFileSrc('open_external_file', 'ipc');
      window.externalFileRequests = [];
      window.fetch = (input, options) => {
        if (input === url) {
          window.externalFileRequests.push(JSON.parse(options.body));
          return Promise.resolve(
            new window.Response('null', {
              headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
            }),
          );
        }
        return original(input, options);
      };
    });
    await invoke('act', { action: { action: 'open_document', id, document: note } });
    await $('.file-preview').waitForDisplayed();
    await $('a=Open audio').waitForDisplayed();
    await $('a=Open audio').click();
    await $('.file-unavailable').waitForDisplayed();
    assert.equal(
      await $('.workspace-panel:not([hidden]) [aria-label="File contents"]').isExisting(),
      false,
    );
    assert.deepEqual(await browser.execute(() => window.externalFileRequests), []);
    await $('.file-unavailable').$('button=Cancel').click();
    await $('a=Open audio').waitForDisplayed();
    await invoke('act', { action: { action: 'open_document', id, document: audio } });
    await $('.file-unavailable').waitForDisplayed();
    assert.equal(await $('[role="alert"]').isExisting(), false);
    await $('.file-unavailable').$('button=Open in default app').click();
    await browser.waitUntil(
      async () => (await browser.execute(() => window.externalFileRequests)).length === 1,
    );
    const requests = await browser.execute(() => window.externalFileRequests);
    assert.equal(requests[0].path, audio);
    assert.equal(requests[0].cwd, cwd);
    assert.deepEqual(await readFile(audio), bytes);
    await browser.refresh();
    await $('.file-unavailable').waitForDisplayed();
    assert.equal(await $('[role="alert"]').isExisting(), false);
  });
});
