import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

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

const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });
const hosts = () => invoke('backend', { method: 'hosts', params: {} });

describe("A peer's pull requests on the hub", () => {
  it('shows the PR attached to a thread the peer owns in the sidebar and its popover', async () => {
    await browser.waitUntil(async () => (await hosts()).hosts[0]?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    const remote = randomUUID();
    await workflow(remote, 'create', { title: 'Peer PR thread', model: 'gpt-5.5', host: 'peer' });
    const row = `.thread-row[data-thread="${remote}"]`;
    await $(row).waitForExist();
    const url = 'https://github.com/river-pilot/repo/pull/41';
    await workflow(remote, 'attach_pr', { url });
    const button = $(`${row} .thread-prs .thread-pr-more`);
    await button.waitForExist({
      timeout: 15_000,
      timeoutMsg: "the hub sidebar never showed the peer thread's pull request",
    });
    assert.equal(await button.getAttribute('aria-label'), '1 open pull request');
    await button.click();
    const link = $(`${row} .thread-pr-popover a[href="${url}"]`);
    await link.waitForDisplayed();
    assert.match(await link.getAttribute('aria-label'), /^river-pilot\/repo#41 · Change 41 · /);
  });
});
