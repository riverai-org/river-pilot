import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { copyFile, mkdir, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { URL, fileURLToPath } from 'node:url';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme } from './theme.mjs';
import { readTranscript } from './transcript.mjs';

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
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.result;
}

const control = process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL;
const peerLink = async () =>
  (await invoke('backend', { method: 'hosts', params: {} })).hosts.find(
    (link) => link.name === 'peer',
  );

async function waitForPeer(state, timeout = 30_000) {
  await browser.waitUntil(async () => (await peerLink())?.state === state, {
    timeout,
    timeoutMsg: `the peer link never became ${state}: ${JSON.stringify(await peerLink())}`,
  });
}

async function shot(name) {
  if (!process.env.RIVER_PILOT_TEST_RESULTS) return;
  for (const theme of ['light', 'dark']) {
    await setTheme(theme);
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}-${theme}.png`));
  }
  await setTheme('light');
}

describe('An image on a peer that was offline', () => {
  it('shows a placeholder while the peer is dark and the image once it is back', async () => {
    assert.ok(control, 'the scenario runner provides the peer link control directory');
    await waitForPeer('connected');
    await browser.waitUntil(async () => (await peerLink())?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    const threadId = randomUUID();
    const localThread = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: { title: 'Peer image', host: 'peer', model: 'gpt-5.5' },
    });
    await invoke('workflow', {
      threadId: localThread,
      operation: 'create',
      input: { title: 'Here', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE, model: 'gpt-5.5' },
    });
    await $(`[data-thread="${localThread}"] .thread-select`).click();
    const image = join(process.env.RIVER_PILOT_TEST_PEER_WORKSPACE, 'screenshots', 'kind.png');
    await mkdir(join(process.env.RIVER_PILOT_TEST_PEER_WORKSPACE, 'screenshots'), { recursive: true });
    await copyFile(fileURLToPath(new URL('../icon.png', import.meta.url)), image);
    await invoke('act', {
      action: { action: 'send', id: threadId, prompt: `peer image fixture ${image}` },
    });
    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, threadId)).some(
          (item) => item.kind === 'assistant' && item.text.includes('![kind mode]'),
        ),
      { timeout: 30_000, timeoutMsg: 'the peer never replied with the image' },
    );

    await writeFile(join(control, 'blackhole'), '');
    await waitForPeer('reconnecting', 40_000);
    await $(`[data-thread="${threadId}"] .thread-select`).click();
    const placeholder = $('.message.assistant .image-error');
    await placeholder.waitForDisplayed({ timeout: 15_000 });
    const text = await placeholder.getText();
    assert.match(text, /kind mode \(kind\.png\) unavailable: peer is offline; retrying/, text);
    assert.doesNotMatch(text, /\[link\]|not linked|Settings/, text);
    const offlineNotice = () =>
      browser.execute(
        () => document.querySelector('.thread-header .header-offline')?.textContent ?? '',
      );
    await browser.waitUntil(async () => (await offlineNotice()) !== '', {
      timeout: 15_000,
      timeoutMsg: 'the header never announced the peer offline',
    });
    const notice = await offlineNotice();
    assert.match(notice, /peer is offline; retrying/, notice);
    assert.doesNotMatch(notice, /\[link\]|not linked|Settings|Details/, notice);
    await shot('peer-image-offline');

    await rm(join(control, 'blackhole'), { force: true });
    await invoke('backend', { method: 'reconnect_host', params: { host: 'peer' } });
    await waitForPeer('connected', 30_000);
    await $('.message.assistant .image-thumbnail img').waitForDisplayed({
      timeout: 30_000,
      timeoutMsg: 'the image never loaded after the peer came back',
    });
    assert.equal(await $('.message.assistant .image-error').isExisting(), false);
    await browser.waitUntil(async () => (await offlineNotice()) === '', {
      timeout: 10_000,
      timeoutMsg: 'the workspace banner stayed after the peer synced',
    });
    await shot('peer-image-back');
  });
});
