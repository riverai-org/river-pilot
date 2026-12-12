import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { realpath } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { $, browser } from '@wdio/globals';
import { after, describe, it } from 'mocha';

// Opt-in live Android Emulator proof. Run from apps/desktop with an off AVD:
//   RIVER_PILOT_TEST_ANDROID_APK=$(bash tests/build-android-simulator-apk.sh) \
//   RIVER_PILOT_TEST_ANDROID_AVD=Pixel_10 \
//   ANDROID_HOME="$HOME/Library/Android/sdk" \
//   ANDROID_AVD_HOME="$HOME/.android/avd" \
//   pnpm run test:desktop -- --spec tests/android-simulator.e2e.mjs
const picker = '.simulator select[aria-label="Device"]';

async function invoke(command, args = {}) {
  const reply = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(reply.error, undefined, `${command}: ${reply.error}`);
  return reply.value;
}

/** Four samples inside the app, away from the status bar and navigation bar. */
async function expectSurface(name, rgb, filename) {
  let last;
  try {
    await browser.waitUntil(
      async () => {
        last = await browser.execute(() => {
          const canvas = document.querySelector('canvas.simulator-screen[data-ready]');
          if (!canvas || canvas.width <= 300) return [];
          const ctx = canvas.getContext('2d');
          return [0.25, 0.75].flatMap((x) =>
            [0.25, 0.75].map((y) =>
              Array.from(ctx.getImageData(canvas.width * x, canvas.height * y, 1, 1).data),
            ),
          );
        });
        return (
          last.length === 4 &&
          last.every((rgba) => rgb.every((v, c) => Math.abs(v - rgba[c]) <= 15) && rgba[3] === 255)
        );
      },
      { timeout: 45_000, interval: 350 },
    );
  } catch (error) {
    throw new Error(
      `Pane never showed ${name} (${rgb}); last canvas samples: ${JSON.stringify(last)}`,
      { cause: error },
    );
  }
  await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, filename));
}

describe('Android emulator in the Simulator pane', function () {
  this.timeout(420_000);
  let startedByTest;

  after(async function () {
    if (!startedByTest) return;
    await invoke('workflow', {
      threadId: startedByTest.threadId,
      operation: 'simulator',
      input: { action: 'shutdown', udid: startedByTest.target },
    });
  });

  it('starts the chosen AVD, streams it, taps through to Details, and returns with Back', async function () {
    const avd = process.env.RIVER_PILOT_TEST_ANDROID_AVD;
    if (!avd) this.skip();
    const target = `android:${avd}`;
    assert.ok(process.env.RIVER_PILOT_TEST_RESULTS && process.env.RIVER_PILOT_TEST_WORKSPACE);
    assert.ok(
      process.env.RIVER_PILOT_TEST_ANDROID_APK,
      'Run bash tests/build-android-simulator-apk.sh first',
    );
    const apk = await realpath(process.env.RIVER_PILOT_TEST_ANDROID_APK);
    const pkg = process.env.RIVER_PILOT_FIXTURE_PKG?.trim() || basename(apk, '.apk');
    if (process.env.RIVER_PILOT_FIXTURE_PKG?.trim()) {
      assert.equal(basename(apk), `${pkg}.apk`);
    } else {
      assert.match(basename(apk), /^ai\.river\.pilot\.proof\.p[a-f0-9]{32}\.apk$/);
    }

    const devices = await invoke('simulator_devices');
    assert.ok(
      devices.some((device) => device.udid === target),
      `${target} not listed; check ANDROID_HOME and ANDROID_AVD_HOME`,
    );

    const threadId = randomUUID();
    const workflow = (operation, input) => invoke('workflow', { threadId, operation, input });
    await workflow('create', {
      title: 'Android Simulator Proof',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    await $(`.thread-row[data-thread="${threadId}"] .thread-select`).click();
    await workflow('ui', { action: 'open_document', document: 'simulator' });
    await $(`${picker} option[value="${target}"]`).waitForExist();
    await browser.execute(
      (selector, value) => {
        const select = document.querySelector(selector);
        Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, 'value').set.call(
          select,
          value,
        );
        select.dispatchEvent(new Event('change', { bubbles: true }));
      },
      picker,
      target,
    );
    await browser.waitUntil(async () => (await $(picker).getValue()) === target);
    const start = $('.simulator').$('button[aria-label="Start"]');
    if (await start.isExisting()) {
      startedByTest = { threadId, target };
      await start.click();
    }
    await $('.simulator-screen[data-input-ready]').waitForDisplayed({
      timeout: 240_000,
      timeoutMsg: `${target} did not start and connect input in the pane`,
    });

    const simulator = (action, args = {}) =>
      workflow('simulator', { action, udid: target, ...args });
    await simulator('install', { app_path: apk });
    await simulator('launch', { bundle_id: pkg });
    await expectSurface('Landing', [0, 121, 107], 'android-landing.png');

    // Click the center of the streamed canvas to open Details via live touch input.
    await browser.execute(() => {
      const canvas = document.querySelector('canvas.simulator-screen');
      const box = canvas.getBoundingClientRect();
      const init = {
        bubbles: true,
        pointerId: 1,
        clientX: box.left + box.width / 2,
        clientY: box.top + box.height / 2,
      };
      canvas.setPointerCapture = () => {};
      canvas.dispatchEvent(new PointerEvent('pointerdown', init));
      canvas.dispatchEvent(new PointerEvent('pointerup', init));
    });
    await expectSurface('Details', [103, 58, 183], 'android-details.png');

    // Press the pane's Back button to return to Landing.
    await $('.simulator button[aria-label="Back"]').click();
    await expectSurface('Landing after Back', [0, 121, 107], 'android-after-back.png');

    // Also verify the agent tool's Back/Home, screenshot, inspect, selector tap, UTF-8 type, and release_a11y.
    const shot = await simulator('screenshot');
    assert.ok(shot.path && shot.width > 0 && shot.height > 0);

    await simulator('open_url', { url: 'riverbench://t4' });
    let tree = await simulator('inspect', { interactive_only: true });
    for (
      let attempt = 0;
      attempt < 15 &&
      !(
        Array.isArray(tree.elements) &&
        tree.elements.some((el) => el.resourceId === `${pkg}:id/save_unicode_btn`)
      );
      attempt += 1
    ) {
      await new Promise((resolve) => setTimeout(resolve, 150));
      tree = await simulator('inspect', { interactive_only: true });
    }
    assert.equal(tree.foregroundApp, pkg);
    assert.ok(tree.interactionHash && tree.interactionHash.startsWith('v1:'));
    assert.ok(
      Array.isArray(tree.elements) &&
        tree.elements.some((el) => el.resourceId === `${pkg}:id/save_unicode_btn`),
      `expected save_unicode_btn in inspect: ${JSON.stringify(tree)}`,
    );

    const typed = await simulator('type', {
      resource_id: 'unicode_input',
      text: 'River Pilot 🚀 café 日本語',
      clear: true,
    });
    assert.equal(typed.verified, true);

    await simulator('tap', { resource_id: 'save_unicode_btn' });
    const diff = await simulator('inspect', { interactive_only: true, diff: true });
    assert.equal(diff.format, 'diff');
    const verifiedSnap = await simulator('inspect', { query: 'Unicode Verified' });
    assert.equal(
      verifiedSnap.elements.length,
      1,
      `expected Unicode Verified label after exact UTF-8 round-trip: ${JSON.stringify(verifiedSnap)}`,
    );

    // Stale interactionHash must fail closed without acting.
    await assert.rejects(() =>
      simulator('tap', {
        resource_id: 'save_unicode_btn',
        if_interaction: 'v1:0000000000000000',
      }),
    );

    const released = await simulator('release_a11y');
    assert.equal(released.wasConnected, true);
    const releasedAgain = await simulator('release_a11y');
    assert.equal(releasedAgain.wasConnected, false);

    await simulator('button', { button: 'home' });
  });
});
