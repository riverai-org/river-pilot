import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

// Each fixture breaks one file or folder River Pilot reads at startup
// (`scripts/desktop-scenario.mjs`): the window still opens, a Needs-you card
// names what to fix, and the bad data stays untouched, even after setup runs as
// far as it can. Each starts from a fresh data folder, so the window opens in
// first-run setup (`.first-run`), which hides the status bar until it finishes.
const STARTUP_PROBLEMS = 'River Pilot could not use some of its files';
const failures = {
  // The window's storage id is not a UUID (macOS: the app keeps web storage by it).
  'webview-id': {
    card: "River Pilot could not keep this window's storage",
    bad: 'webview-id',
    reason: 'is damaged',
    kept: ['webview-id', 'truncated-webview-id'],
  },
  // The settings folder is a file.
  'config-watcher': {
    card: STARTUP_PROBLEMS,
    bad: 'config',
    reason: 'is a file, expected a folder',
    kept: ['config', 'preserve config data'],
    // The settings did not load, so River Pilot runs closed (`config::degrade`).
    closed: true,
  },
  // A workspace setup record is a folder.
  'resume-setups': {
    card: STARTUP_PROBLEMS,
    bad: 'worktree-broken.json',
    reason: 'is a folder, expected a file',
    kept: ['worktree-broken.json/keep', 'preserve setup data'],
  },
};

/**
 * Drives first-run setup until the workspace and its status bar show. With its settings unread
 * (`closed`), River Pilot has no provider and cannot save a working folder: setup waits on
 * Connect until it is put off, then stops at Appearance and asks for another folder.
 */
async function finishSetup(closed) {
  if (closed) {
    await $('.welcome-setup').$('button=Set up later').click();
    await $('.setup-appearance .working-folder').waitForDisplayed();
    return;
  }
  // The fixture's providers answer, so setup goes on from Connect to Appearance by itself.
  await $('.setup-appearance').$('button=Continue').click();
  await $('.setup-import').$('button=Continue').click();
  await $('.status-bar').waitForDisplayed();
}

/**
 * The scenario for one fixture; each has a spec of its own,
 * tests/startup-failure-<fixture>.e2e.mjs, which the scenario runner reads it from.
 */
export function startupFailure(scenario) {
  describe(`A startup failure: ${scenario}`, () => {
    it('names the file to fix, preserves the bad data, and keeps the app usable', async () => {
      assert.ok(Object.hasOwn(failures, scenario), `${scenario} is no startup-failure fixture`);
      const { card: title, bad, reason, kept, closed } = failures[scenario];
      const named = `${join(process.env.RIVER_PILOT_DATA_DIR, bad)} ${reason}.`;
      await $('.first-run').waitForExist();
      const card = $(`.notice-card[aria-label="${title}"]`);
      await card.waitForExist();
      await browser.waitUntil(async () => (await card.getText()).includes(named), {
        timeoutMsg: `the card does not name ${named}`,
      });
      const [file, original] = kept;
      assert.equal(await readFile(join(process.env.RIVER_PILOT_DATA_DIR, file), 'utf8'), original);
      const snapshot = await browser.executeAsync(async (done) => {
        try {
          const data = await window.__TAURI_INTERNALS__.invoke('snapshot');
          done({ threads: data.threads, config: data.config });
        } catch (error) {
          done({ error: String(error) });
        }
      });
      assert.equal(snapshot.error, undefined);
      assert.ok(Array.isArray(snapshot.threads));
      assert.equal(typeof snapshot.config, 'object');
      const paused = 'keeps every thread paused and links to no other computer or model provider';
      assert.equal((await card.getText()).includes(paused), Boolean(closed));
      if (closed) {
        // Every edit and command asks, and no provider is there to call.
        assert.deepEqual(snapshot.config.policy, { edits: 'ask', shell: 'ask' });
        assert.deepEqual(snapshot.config.providers, []);
      }
      await finishSetup(Boolean(closed));
      assert.ok((await card.getText()).includes(named), `the card no longer names ${named}`);
      assert.equal(await readFile(join(process.env.RIVER_PILOT_DATA_DIR, file), 'utf8'), original);
      process.stdout.write(`Startup failure ${scenario}: ${await card.getText()}\n`);
    });
  });
}
