import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme } from './theme.mjs';
import { TAILSCALE_CHECK, writeDaemonBuild } from './throwaway-host.mjs';

// Settings → Hosts → Add host against throwaway ssh hosts
// (tests/throwaway-host.mjs): `box` and `tailnet-box` are directories under
// the scenario's root that a stand-in for ssh runs sealed sessions in, and
// every other destination does not resolve. The app's daemon checks each
// host with the installer `river-pilot daemon install` runs and, on request,
// installs this build's daemon there and links it.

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
const hostsDir = process.env.RIVER_PILOT_TEST_HOSTS;
const added = async (name) =>
  (await backend('hosts')).config.hosts.some((entry) => entry.name === name);
const linkOf = async (name) =>
  (await backend('hosts')).hosts.find((link) => link.name === name && !link.inbound);

async function shot(name) {
  if (!process.env.RIVER_PILOT_TEST_RESULTS) return;
  for (const theme of ['light', 'dark']) {
    await setTheme(theme);
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}-${theme}.png`));
  }
  await setTheme('light');
}

async function openHosts() {
  await browser.executeAsync((done) =>
    window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
  );
  await $('.settings-window').waitForDisplayed();
  await $('.settings-nav').$('button=Connections').click();
  const table = await $('.hosts-settings-table');
  await table.waitForDisplayed();
  await table.scrollIntoView({ block: 'center' });
}

async function addHost(name) {
  await $('input[aria-label="Host"]').setValue(name);
  await $('button=Add host').click();
  await sheet().waitForDisplayed();
}

/** What the daemon an install started on throwaway host `name` says of itself. */
function daemonStatus(name) {
  const run = spawnSync(
    process.env.RIVER_PILOT_SSH,
    [name, '"$HOME/.local/share/river-pilot/daemon/current/river-pilot-daemon" status'],
    { encoding: 'utf8', timeout: 30_000 },
  );
  assert.equal(run.status, 0, run.stderr);
  return JSON.parse(run.stdout);
}

const sheet = () => $('dialog.add-host');
const inSheet = (text) => sheet().$(`button=${text}`);
/** Each step the sheet lists: its state and its text. */
const steps = () =>
  browser.execute(() =>
    [...document.querySelectorAll('dialog.add-host .host-step')].map((step) => [
      step.className.replace('host-step ', ''),
      step.querySelector('.host-step-label')?.textContent,
    ]),
  );

async function closed() {
  await sheet().waitForExist({ reverse: true, timeout: 30_000 });
}

describe('Settings → Hosts → Add host', () => {
  it('checks a host over ssh first, and installs River Pilot there only on request', async () => {
    assert.ok(hostsDir, 'the scenario runner provides throwaway hosts');
    await $('.status-bar').waitForExist();
    // The opener's IPC call is recorded instead of opening a browser.
    await browser.execute(() => {
      window.openedUrls = [];
      const fetch = window.fetch;
      const endpoint = window.__TAURI_INTERNALS__.convertFileSrc('plugin:opener|open_url', 'ipc');
      window.fetch = (input, options) => {
        if (input !== endpoint) return fetch(input, options);
        window.openedUrls.push(JSON.parse(options.body).url);
        return Promise.resolve(
          new window.Response('null', {
            headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
          }),
        );
      };
    });
    await openHosts();
    await shot('hosts');

    // A host ssh cannot reach: the installer's error, and nothing added.
    await addHost('nowhere');
    await sheet().$('.add-host-error').waitForDisplayed({ timeout: 30_000 });
    assert.match(
      await sheet().$('.add-host-error pre').getText(),
      /Could not resolve hostname nowhere/,
    );
    assert.deepEqual(await steps(), [['failed', 'Connecting to nowhere failed']]);
    await shot('unreachable');
    await inSheet('Cancel').click();
    await closed();
    assert.equal(await added('nowhere'), false, 'a host that failed its check is not added');

    // A Tailscale SSH check: the sheet waits for the sign-in, which opens once.
    await addHost('tailnet-box');
    await sheet().$('.host-step-sign-in').waitForDisplayed({ timeout: 30_000 });
    await browser.waitUntil(() => browser.execute(() => window.openedUrls.length > 0), {
      timeoutMsg: 'the check never opened in the browser',
    });
    assert.deepEqual(await browser.execute(() => window.openedUrls), [TAILSCALE_CHECK]);
    await shot('sign-in');
    await writeFile(join(hostsDir, 'tailnet-box.approved'), '');
    await inSheet('Install River Pilot on tailnet-box').waitForDisplayed({ timeout: 30_000 });
    await inSheet('Cancel').click();
    await closed();
    assert.equal(await added('tailnet-box'), false, 'nothing is added without a click');

    // No River Pilot there: an install, on the click, its steps shown as they go.
    await writeFile(join(hostsDir, 'start.hold'), '');
    await addHost('box');
    await inSheet('Install River Pilot on box').waitForDisplayed({ timeout: 30_000 });
    assert.match(await sheet().getText(), /River Pilot isn’t installed on box\./);
    await shot('offer');
    await inSheet('Install River Pilot on box').click();
    await browser.waitUntil(async () => (await steps())[2]?.[0] === 'running', {
      timeout: 60_000,
      timeoutMsg: 'the install never reached its start step',
    });
    const underway = await steps();
    assert.deepEqual(
      underway.map(([state]) => state),
      ['done', 'done', 'running'],
    );
    assert.match(underway[0][1], /^box runs \S+; river-pilot-daemon [0-9a-f]{16} is new there$/);
    assert.match(underway[1][1], /^Uploaded river-pilot-daemon \(.+\) at .+, checksum verified$/);
    assert.equal(underway[2][1], 'Starting river-pilot-daemon on box');
    assert.equal(await added('box'), false, 'the host is added only once River Pilot runs there');
    await shot('installing');
    await rm(join(hostsDir, 'start.hold'));
    await inSheet('Done').waitForDisplayed({ timeout: 90_000 });
    assert.deepEqual(
      (await steps()).map(([state]) => state),
      ['done', 'done', 'done'],
    );
    await shot('installed');
    await inSheet('Done').click();
    await closed();
    assert.equal(await added('box'), true);
    await browser.waitUntil(async () => (await linkOf('box'))?.state === 'connected', {
      timeout: 60_000,
      timeoutMsg: `box never linked: ${JSON.stringify(await linkOf('box'))}`,
    });
    await shot('linked');
    // The daemon there runs sealed from the scenario, yet shows the scenario's
    // fixture machine name, never this machine's own.
    assert.equal(daemonStatus('box').name, process.env.RIVER_PILOT_TEST_HOST_NAME);

    // The same build there: added at once, without an offer.
    await addHost('box');
    await closed();

    // Another build on this computer: the host is offered an update.
    await writeDaemonBuild(
      process.env.RIVER_PILOT_DAEMON_DIR,
      process.env.RIVER_PILOT_TEST_BINARY,
      'Another build.',
    );
    await addHost('box');
    await inSheet('Update River Pilot on box').waitForDisplayed({ timeout: 30_000 });
    assert.match(await sheet().getText(), /box runs another River Pilot build than this computer\./);
    await shot('update-offer');
    await inSheet('Update River Pilot on box').click();
    await inSheet('Done').waitForDisplayed({ timeout: 90_000 });
    await inSheet('Done').click();
    await closed();
    await browser.waitUntil(async () => (await linkOf('box'))?.state === 'connected', {
      timeout: 60_000,
      timeoutMsg: `box never linked again after its update: ${JSON.stringify(await linkOf('box'))}`,
    });
  });
});
