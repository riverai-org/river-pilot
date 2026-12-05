import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

// Each fixture breaks one file or folder River Pilot reads at startup
// (`scripts/desktop-scenario.mjs`): the window still opens, a Needs-you card
// names what to fix, and the bad data stays as it was.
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
 * The scenario for one fixture; each has a spec of its own,
 * tests/startup-failure-<fixture>.e2e.mjs, which the scenario runner reads it from.
 */
export function startupFailure(scenario) {
  describe(`A startup failure: ${scenario}`, () => {
    it('names the file to fix, preserves the bad data, and keeps the app usable', async () => {
      assert.ok(Object.hasOwn(failures, scenario), `${scenario} is no startup-failure fixture`);
      const { card: title, bad, reason, kept, closed } = failures[scenario];
      const named = `${join(process.env.RIVER_PILOT_DATA_DIR, bad)} ${reason}.`;
      await $('.status-bar').waitForExist();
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
      process.stdout.write(`Startup failure ${scenario}: ${await card.getText()}\n`);
    });
  });
}
