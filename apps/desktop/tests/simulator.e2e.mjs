import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { after, before, describe, it } from 'mocha';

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

const simctl = (...args) => execFileSync('xcrun', ['simctl', ...args], { encoding: 'utf8' });

/**
 * The newest installed general iOS runtime and an iPhone it runs, or none on a Mac without one.
 * A runtime made for one device (`…iOS-27-2-iPhone19-4`) can run a two-screen iPhone, whose
 * lit screen depends on its posture; the pane streams one screen, so the test uses a plain one.
 */
function iphone() {
  try {
    const { runtimes } = JSON.parse(simctl('list', 'runtimes', 'available', '-j'));
    const runtime = runtimes
      .filter(
        (entry) => entry.platform === 'iOS' && /\.SimRuntime\.iOS-[\d-]+$/.test(entry.identifier),
      )
      .at(-1);
    const type = runtime?.supportedDeviceTypes?.find((entry) => entry.name.startsWith('iPhone'));
    return runtime && type ? { runtime: runtime.identifier, type: type.identifier } : undefined;
  } catch {
    return undefined;
  }
}

/**
 * The pane's screen below the status bar, once it has drawn a frame: the status bar's clock
 * changes every minute, and a step must not pass on that alone.
 */
const drawn = () =>
  browser.execute(() => {
    const canvas = document.querySelector('.simulator-screen');
    if (!canvas?.hasAttribute('data-ready') || canvas.width <= 300) return '';
    const top = Math.round(canvas.height * 0.08);
    const below = document.createElement('canvas');
    below.width = canvas.width;
    below.height = canvas.height - top;
    below
      .getContext('2d')
      .drawImage(canvas, 0, top, below.width, below.height, 0, 0, below.width, below.height);
    return below.toDataURL('image/jpeg', 0.5);
  });

/** The screen once two frames two seconds apart match: animations and the boot have settled. */
async function settled(what) {
  let last = '';
  await browser.waitUntil(
    async () => {
      const frame = await drawn();
      const still = Boolean(frame) && frame === last;
      last = frame;
      return still;
    },
    { timeout: 60_000, interval: 2000, timeoutMsg: `${what} never settled` },
  );
  return last;
}

/** Opens the Simulator view on a new thread. */
async function openSimulator() {
  const thread = randomUUID();
  await invoke('workflow', {
    threadId: thread,
    operation: 'create',
    input: { title: 'Simulator', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`.thread-row[data-thread="${thread}"] .thread-select`).click();
  await invoke('workflow', {
    threadId: thread,
    operation: 'ui',
    input: { action: 'open_document', document: 'simulator' },
  });
  await $('.simulator select[aria-label="Device"]').waitForExist();
}

describe('River Pilot simulator', function () {
  // Booting a simulator the first time takes a minute or more.
  this.timeout(300_000);
  const target = iphone();
  let udid;

  before(function () {
    if (!target) return;
    udid = simctl(
      'create',
      `River Pilot Test ${randomUUID().slice(0, 8)}`,
      target.type,
      target.runtime,
    ).trim();
  });

  after(() => {
    if (!udid) return;
    try {
      simctl('shutdown', udid);
    } catch {
      // Never booted, or already off.
    }
    simctl('delete', udid);
  });

  it('offers the Simulator view where Xcode or Android SDK is installed, listing devices from each', async () => {
    const xcode =
      process.platform === 'darwin' &&
      existsSync('/Library/Developer/PrivateFrameworks/CoreSimulator.framework');
    const defaultSdk =
      process.platform === 'darwin'
        ? join(homedir(), 'Library/Android/sdk')
        : join(homedir(), 'Android/Sdk');
    const sdk = [process.env.ANDROID_HOME, process.env.ANDROID_SDK_ROOT, defaultSdk].find(
      (root) =>
        root &&
        existsSync(join(root, 'emulator/emulator')) &&
        existsSync(join(root, 'platform-tools/adb')),
    );
    assert.equal(await invoke('simulator_available'), Boolean(xcode || sdk));
    if (!xcode && !sdk) return;
    await openSimulator();
    const iosDevices = xcode ? JSON.parse(simctl('list', 'devices', '-j')).devices : {};
    const androidAvds = sdk
      ? execFileSync(join(sdk, 'emulator/emulator'), ['-list-avds'], { encoding: 'utf8' })
          .split(/\r?\n/)
          .map((line) => line.trim())
          .filter(
            (line) => Boolean(line) && !line.startsWith('INFO') && !line.startsWith('WARNING'),
          )
      : [];
    const listed = [
      ...Object.values(iosDevices)
        .flat()
        .map((device) => device.udid),
      ...androidAvds.map((avd) => `android:${avd}`),
    ].sort();
    const device = $('.simulator select[aria-label="Device"]');
    await browser.waitUntil(
      async () =>
        JSON.stringify((await device.$$('option').map((option) => option.getValue())).sort()) ===
        JSON.stringify(listed),
      { timeoutMsg: 'the pane never listed the devices from the installed SDKs' },
    );
  });

  it('starts a simulator, streams its screen, and takes clicks as touches', async function () {
    // A Mac without an iOS runtime has no device to start.
    if (!udid) this.skip();
    await openSimulator();
    const device = $('.simulator select[aria-label="Device"]');
    await browser.waitUntil(async () =>
      (await device.$$('option').map((option) => option.getValue())).includes(udid),
    );
    // React reads a select's change event, which WebDriver's own selection does not send.
    await browser.execute((udid) => {
      const select = document.querySelector('.simulator select[aria-label="Device"]');
      Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, 'value').set.call(
        select,
        udid,
      );
      select.dispatchEvent(new Event('change', { bubbles: true }));
    }, udid);
    await browser.waitUntil(async () => (await device.getValue()) === udid);
    await $('.simulator').$('button[aria-label="Start"]').click();

    // The home screen streams in once the device is up and has drawn.
    await browser.waitUntil(async () => Boolean(await drawn()), {
      timeout: 240_000,
      interval: 1000,
      timeoutMsg: 'no frame from the booted simulator',
    });
    const home = await settled('the home screen');

    // Settings opens from the command line; a click on the screen then goes back home.
    simctl('launch', udid, 'com.apple.Preferences');
    await browser.waitUntil(async () => (await drawn()) !== home, {
      timeoutMsg: 'launching Settings never reached the pane',
    });
    // The screen streams while the device starts its input service; the pane sends touches
    // only once the device takes them. Xcode before 27 has no input service River Pilot drives:
    // there the pane shows the screen and says so, and the input steps cannot run.
    await $('.simulator-screen[data-input-ready], .simulator-screen[data-view-only]').waitForExist({
      timeout: 180_000,
      interval: 1000,
      timeoutMsg: 'the device never took input',
    });
    const xcode = Number(
      /Xcode (\d+)/.exec(execFileSync('xcodebuild', ['-version'], { encoding: 'utf8' }))?.[1],
    );
    if (await $('.simulator-screen[data-view-only]').isExisting()) {
      assert.ok(xcode < 27, `Xcode ${xcode} should take input, but the pane is view-only`);
      assert.match(await $('.simulator-note').getText(), /Xcode 27/);
      return;
    }
    // A drag on the screen scrolls the list under it.
    const before = await settled('Settings');
    // Pointer events on the canvas, as a mouse drag sends them: down low, up the screen, up.
    await browser.executeAsync((done) => {
      const canvas = document.querySelector('.simulator-screen');
      const box = canvas.getBoundingClientRect();
      const at = (part) => ({
        bubbles: true,
        pointerId: 1,
        clientX: box.left + box.width / 2,
        clientY: box.top + box.height * part,
      });
      canvas.setPointerCapture = () => {};
      canvas.dispatchEvent(new PointerEvent('pointerdown', at(0.75)));
      const parts = [0.65, 0.55, 0.45, 0.35, 0.25];
      const step = () => {
        const part = parts.shift();
        if (part === undefined) {
          canvas.dispatchEvent(new PointerEvent('pointerup', at(0.25)));
          done();
          return;
        }
        canvas.dispatchEvent(new PointerEvent('pointermove', at(part)));
        setTimeout(step, 40);
      };
      setTimeout(step, 40);
    });
    await browser.waitUntil(async () => (await drawn()) !== before, {
      timeoutMsg: 'a drag on the screen never scrolled Settings',
    });
    const settings = await drawn();
    await $('.simulator button[aria-label="Home"]').click();
    await browser.waitUntil(async () => (await drawn()) !== settings, {
      timeoutMsg: 'the Home button never reached the device',
    });
  });
});
