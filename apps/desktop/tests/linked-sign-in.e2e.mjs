import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme } from './theme.mjs';

// Two daemons, linked: the hub is signed in to a stand-in OAuth server that
// offers token exchange (the fixture server's `/oauth`), and the peer has
// never heard of it (scripts/desktop-scenario.mjs). Linking signs the peer in
// with a session of its own, which Settings shows and signs out.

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

const backend = (method, params = {}) => invoke('backend', { method, params });
const peerLink = async () => (await backend('hosts')).hosts.find((link) => link.name === 'peer');
const control = process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL;
const peerRoot = join(control ?? '', '..', 'peer');
const peerSession = join(peerRoot, 'data', 'sign-ins', 'stand-in.json');
const oauth = async () => (await fetch(`${process.env.RIVER_PILOT_TEST_OAUTH}/test/oauth`)).json();

/** What the hub did for the peer, as Settings reads it. */
async function given() {
  const peer = await peerLink();
  const summary = await backend('linked_sign_ins');
  return peer?.id && summary.hosts[peer.id]?.['stand-in']?.given;
}

async function waitForGiven(kind, what) {
  let last;
  await browser.waitUntil(async () => (last = await given())?.kind === kind, {
    timeout: 30_000,
    timeoutMsg: `${what}: ${JSON.stringify(last)}`,
  });
}

async function openHosts() {
  await browser.executeAsync((done) =>
    window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
  );
  await $('.settings-window').waitForDisplayed();
  // Hosts has its own top-level page.
  await $('.settings-nav').$('button=Hosts').click();
  const table = await $('.hosts-settings-table');
  await table.waitForDisplayed();
  await table.scrollIntoView({ block: 'center' });
  return table;
}

async function shot(name) {
  if (!process.env.RIVER_PILOT_TEST_RESULTS) return;
  for (const theme of ['light', 'dark']) {
    await setTheme(theme);
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}-${theme}.png`));
  }
}

describe('a hub signed in to a sign-in that exchanges tokens', () => {
  it('signs its linked peer in with a session of the peer’s own, shown in Settings', async () => {
    assert.ok(control, 'the scenario runner provides the peer link control directory');
    await waitForGiven('signed_in', 'the hub never signed the peer in');
    // The peer keeps its own session, privately; the hub's is unchanged.
    assert.ok(existsSync(peerSession), 'the peer saved no session');
    const saved = JSON.parse(await readFile(peerSession, 'utf8'));
    assert.match(saved.access_token, /^issued-access-/);
    assert.notEqual(saved.access_token, 'seed-access');
    assert.ok(saved.signed_in_by?.name, 'the peer does not say who signed it in');
    const peerConfig = await readFile(join(peerRoot, 'config', 'river-pilot', 'config.toml'), 'utf8');
    assert.match(peerConfig, /\[signIns\.stand-in\]/, 'the peer did not add the sign-in');
    const { exchanges } = await oauth();
    assert.deepEqual(exchanges, [{ subject: 'seed-access', device: 'peer' }]);

    const table = await openHosts();
    const line = await table.$('tr.linked-sign-in [data-kind="signed_in"]');
    await line.waitForDisplayed();
    assert.equal(await line.$('span').getText(), 'Signed peer in to Stand-in');
    await shot('linked-sign-in-hosts');
  });

  it('signs the peer out at the server from Settings, and back in on the person’s word', async () => {
    const table = await openHosts();
    await table.$('button[aria-label="Sign peer out of Stand-in"]').click();
    await waitForGiven('signed_out', 'the peer was not signed out');
    await browser.waitUntil(async () => !existsSync(peerSession), {
      timeoutMsg: 'the peer kept its session file',
    });
    const { revoked } = await oauth();
    assert.equal(revoked.length, 1, 'the peer’s session was not revoked at the server');
    const line = await table.$('tr.linked-sign-in [data-kind="signed_out"]');
    await line.waitForDisplayed();
    assert.equal(await line.$('span').getText(), 'peer is signed out of Stand-in');
    await shot('linked-sign-in-signed-out');
    // Linking again does not sign it back in on its own.
    assert.equal((await oauth()).exchanges.length, 1);

    await table.$('button[aria-label="Sign peer in to Stand-in"]').click();
    await waitForGiven('signed_in', 'the person’s word did not sign the peer in');
    assert.ok(existsSync(peerSession));
    assert.equal((await oauth()).exchanges.length, 2);
  });
});
