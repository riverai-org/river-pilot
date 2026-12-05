import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme } from './theme.mjs';

// The hub links to a shared daemon (`shared-daemon.toml` there) one way:
// the scenario runner makes its peer one and names it in `hosts.toml`.
const root = process.env.RIVER_PILOT_TEST_ROOT;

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

const hosts = () => invoke('backend', { method: 'hosts', params: {} });
const peerLink = async () => (await hosts()).hosts.find((link) => link.name === 'peer');

/** Rows of the shared daemon's own store, read beside it. */
function peerRows(sql, ...params) {
  const db = new DatabaseSync(join(root, 'peer', 'data', 'threads.sqlite'), { readOnly: true });
  try {
    return db.prepare(sql).all(...params);
  } finally {
    db.close();
  }
}

const peerHas = (id) => peerRows('SELECT 1 FROM threads WHERE id = ?', id).length > 0;

describe('a hub linked to a shared daemon', () => {
  it('links one way: its threads show here, none of this machine’s go there', async () => {
    let lastLink;
    try {
      await browser.waitUntil(
        async () => {
          lastLink = await peerLink();
          return (
            lastLink?.state === 'connected' && lastLink.shared === true && lastLink.synced === true
          );
        },
        {
          timeout: 30_000,
          timeoutMsg: 'the shared daemon never linked one way',
        },
      );
    } catch (error) {
      throw new Error(`the shared daemon never linked one way: ${JSON.stringify(lastLink)}`, {
        cause: error,
      });
    }
    // Held as shared, in the file an older River Pilot does not read.
    const config = join(root, 'data', 'config');
    await browser.waitUntil(
      async () =>
        (await readFile(join(config, 'shared-hosts.toml'), 'utf8').catch(() => '')).includes(
          'name = "peer"',
        ),
      { timeout: 10_000, timeoutMsg: 'the shared daemon never moved to shared-hosts.toml' },
    );
    assert.ok(!(await readFile(join(config, 'hosts.toml'), 'utf8')).includes('name = "peer"'));

    // A thread started on it from here is its own, and shows here.
    const theirs = randomUUID();
    await invoke('workflow', {
      threadId: theirs,
      operation: 'create',
      input: { title: 'On the shared daemon', host: 'peer', model: 'gpt-5.5' },
    });
    await $(`[data-thread="${theirs}"]`).waitForDisplayed();
    assert.equal(
      await $(`[data-thread="${theirs}"] .host-glyph`).getAttribute('data-host'),
      'peer',
    );
    assert.ok(peerHas(theirs), 'the thread lives on the shared daemon');

    // A thread here never goes there: not when made, nor after the next
    // thread made there, which goes through the same link.
    const mine = randomUUID();
    await invoke('workflow', {
      threadId: mine,
      operation: 'create',
      input: { title: 'On this machine', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE, model: 'gpt-5.5' },
    });
    await $(`[data-thread="${mine}"]`).waitForDisplayed();
    const after = randomUUID();
    await invoke('workflow', {
      threadId: after,
      operation: 'create',
      input: { title: 'After', host: 'peer', model: 'gpt-5.5' },
    });
    await browser.waitUntil(() => peerHas(after), {
      timeout: 10_000,
      timeoutMsg: 'the second thread never reached the shared daemon',
    });
    assert.equal(peerHas(mine), false, 'a thread of this machine reached the shared daemon');
    const hub = (await hosts()).self.id;
    assert.deepEqual(
      peerRows('SELECT 1 FROM threads WHERE json_extract(body, ?) = ?', '$.host', hub),
      [],
      'the shared daemon holds no thread of the hub',
    );
  });

  it('shows the shared daemon’s row as shared in Settings, with no commands setting', async () => {
    await browser.executeAsync((done) =>
      window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
    );
    await $('.settings-window').waitForDisplayed();
    await $('.settings-nav').$('button=Connections').click();
    const row = $('.hosts-settings-table tr[data-host="peer"]');
    await row.waitForExist({ timeout: 10_000 });
    assert.equal(await row.$('.hosts-badge').getText(), 'shared');
    assert.equal(await $('select[aria-label="Commands from peer"]').isExisting(), false);
    assert.equal(await $('form[aria-label="Connect to shared daemon"]').isExisting(), false);
    if (process.env.RIVER_PILOT_TEST_RESULTS)
      for (const theme of ['light', 'dark']) {
        await setTheme(theme);
        await browser.saveScreenshot(
          join(process.env.RIVER_PILOT_TEST_RESULTS, `shared-host-settings-${theme}.png`),
        );
      }
    await browser.keys('Escape');
    await $('.settings-window').waitForExist({ reverse: true });
  });

  it('guides users who still have a saved Tailscale SSH shared-client profile on disk', async () => {
    const profiles = join(root, 'home', '.local', 'share', 'river-pilot-shared-clients', 'v1');
    try {
      await mkdir(join(profiles, 'tailscale-key'), { recursive: true });
      await writeFile(
        join(profiles, 'tailscale-key', 'endpoint.json'),
        JSON.stringify({ destination: 'team@tailnet-box', transport: 'tailscale' }),
      );
      // Already configured as a host, so the notice omits it.
      await mkdir(join(profiles, 'peer-key'), { recursive: true });
      await writeFile(
        join(profiles, 'peer-key', 'endpoint.json'),
        JSON.stringify({ destination: 'peer', transport: 'ssh' }),
      );
      await browser.executeAsync((done) =>
        window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
      );
      await $('.settings-window').waitForDisplayed();
      await $('.settings-nav').$('button=Connections').click();
      const notice = $('[data-retired-shared-profiles]');
      await notice.waitForDisplayed({ timeout: 10_000 });
      const text = await notice.getText();
      assert.match(text, /team@tailnet-box \(Tailscale SSH\)/);
      assert.match(text, /Tailscale SSH is no longer a separate transport option/);
      assert.match(text, /~\/\.ssh\/config/);
      assert.ok(!/\bpeer\b/.test(text), `already-configured peer was listed: ${text}`);
      assert.equal(await $('.settings-window [role="alert"]').isExisting(), false);
      await browser.keys('Escape');
      await $('.settings-window').waitForExist({ reverse: true });
    } finally {
      await rm(join(root, 'home', '.local', 'share', 'river-pilot-shared-clients'), {
        recursive: true,
        force: true,
      });
    }
  });
});
