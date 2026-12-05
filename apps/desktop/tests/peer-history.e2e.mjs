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
const board = '#panel-needs .status-board';

describe("A peer's history on the hub's status board", () => {
  it("shows the PR a peer-owned thread opened in the hub's Live history", async () => {
    await browser.waitUntil(async () => (await hosts()).hosts[0]?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    const remote = randomUUID();
    await workflow(remote, 'create', {
      title: 'Peer history thread',
      model: 'gpt-5.5',
      host: 'peer',
    });
    await workflow(remote, 'attach_pr', { url: 'https://github.com/river-pilot/repo/pull/41' });
    const local = randomUUID();
    await workflow(local, 'create', {
      title: 'Hub board thread',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    const select = $(`.thread-row[data-thread="${local}"] .thread-select`);
    await select.waitForDisplayed();
    await select.click();
    await $(`.thread-row[data-thread="${local}"].selected`).waitForDisplayed();
    await workflow(local, 'ui', { action: 'open_document', document: 'status' });
    await $(board).waitForDisplayed();
    const row = $(
      `${board} [data-status-kind="pr_open"]:has([data-link-kind="thread"][data-link-id="${remote}"])`,
    );
    await row.waitForExist({
      timeout: 15_000,
      timeoutMsg: "the hub's Live history never showed the PR the peer's thread opened",
    });
    assert.match(await row.getText(), /Change 41|#41/);
  });
});
