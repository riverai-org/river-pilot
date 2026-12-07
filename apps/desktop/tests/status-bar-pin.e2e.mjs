import assert from 'node:assert/strict';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

const pin = () => $('.status-pin');

// The desktop runner keeps its WebView unfocusable and behind other windows, so hover and
// keyboard focus are emulated through the real rules.
async function pseudoState({ hover = false, keyboard = false } = {}) {
  await browser.execute(
    (hover, keyboard) => {
      const dock = document.querySelector('.status-dock');
      if (!dock.dataset.testRules) {
        for (const sheet of document.styleSheets) {
          for (const rule of [...sheet.cssRules]) {
            if (
              rule.selectorText?.startsWith('.status-dock') &&
              rule.selectorText.includes(':is(')
            ) {
              sheet.insertRule(
                rule.cssText
                  .replaceAll(':hover', '.test-status-hover')
                  .replaceAll(':focus-visible', '.test-status-focus'),
                sheet.cssRules.length,
              );
            }
          }
        }
        dock.dataset.testRules = 'true';
      }
      dock.classList.toggle('test-status-hover', hover);
      document.querySelector('.status-pin').classList.toggle('test-status-focus', keyboard);
    },
    hover,
    keyboard,
  );
}

async function layout() {
  return browser.execute(() => {
    const rect = (element) => {
      const { top, right, bottom, left } = element.getBoundingClientRect();
      return { top, right, bottom, left };
    };
    const app = document.querySelector('.app');
    const bar = document.querySelector('.status-bar');
    const pin = document.querySelector('.status-pin');
    const box = rect(pin);
    const barBox = rect(bar);
    const style = window.getComputedStyle(bar);
    const at = (x, y) => document.elementFromPoint(x, y);
    return {
      width: window.innerWidth,
      height: window.innerHeight,
      pressed: pin.getAttribute('aria-pressed'),
      saved: window.localStorage.getItem('river-pilot-status-bar'),
      pin: box,
      bar: barBox,
      panes: rect(document.querySelector('.app > .conversation')),
      shown: style.visibility === 'visible' && !bar.getAnimations().length,
      hidden: style.visibility === 'hidden',
      moving: bar.getAnimations().length > 0,
      shadow: style.boxShadow,
      // Room the window could scroll into, which would lift every pane off its place.
      overflow: app.scrollHeight - app.clientHeight,
      pinOnTop: pin.contains(at((box.left + box.right) / 2, (box.top + box.bottom) / 2)),
      // Probe the bar's vertical center, clear of the 4 px frameless bottom resize edge.
      barAtLeft: bar.contains(at(40, (barBox.top + barBox.bottom) / 2)),
      contentRight: Math.max(...[...bar.children].map((child) => rect(child).right)),
      active: document.activeElement?.className,
    };
  });
}

async function settle(test, message) {
  let last;
  try {
    await browser.waitUntil(async () => {
      last = await layout();
      return test(last);
    });
  } catch (error) {
    throw new Error(`${message}: ${JSON.stringify(last)}`, { cause: error });
  }
  return last;
}

// Away from the pin, so neither a real pointer nor focus keeps the bar up. A WebDriver
// click leaves its button focused, where a mouse click in WebKit on macOS does not.
async function pointAway() {
  // Emulated hover ends first, as real hover ends when the pointer leaves.
  await pseudoState();
  await $('.app > .conversation').moveTo();
  await browser.execute(() => document.activeElement?.blur());
}

describe('Status bar pin', () => {
  let place;

  it('starts pinned, with the bar in its row and the pin at its right end', async () => {
    await pin().waitForExist();
    const pinned = await layout();
    assert.equal(pinned.pressed, 'true');
    assert.equal(pinned.saved, null);
    assert.ok(pinned.shown);
    assert.equal(pinned.bar.bottom, pinned.height);
    assert.ok(Math.abs(pinned.panes.bottom - pinned.bar.top) < 1, 'the panes end at the bar');
    assert.equal(pinned.pin.bottom, pinned.height);
    assert.ok(pinned.pin.top >= pinned.bar.top, 'the pin fits in the bar');
    const gap = pinned.width - pinned.pin.right;
    assert.ok(gap >= 4 && gap <= 12, `the pin keeps a few pixels from the corner, not ${gap}`);
    assert.ok(pinned.contentRight <= pinned.pin.left, 'nothing in the bar runs under the pin');
    assert.ok(pinned.pinOnTop);
    place = pinned.pin;
    if (process.env.RIVER_PILOT_TEST_RESULTS)
      await browser.saveScreenshot(
        join(process.env.RIVER_PILOT_TEST_RESULTS, 'status-pin-pinned.png'),
      );
  });

  it('unpinning hides the bar at once, though the pointer is still on the pin', async () => {
    await pin().click();
    // The pointer that clicked stays on the pin.
    await pseudoState({ hover: true });
    const unpinned = await layout();
    assert.equal(unpinned.pressed, 'false');
    assert.ok(
      unpinned.hidden && !unpinned.moving,
      `the bar did not hide: ${JSON.stringify(unpinned)}`,
    );
    assert.equal(unpinned.saved, 'unpinned');
    assert.equal(unpinned.panes.bottom, unpinned.height);
    assert.equal(unpinned.overflow, 0, 'the hidden bar gives the window no room to scroll');
    assert.ok(!unpinned.barAtLeft, 'the hidden bar is not under the pointer');
    assert.deepEqual(unpinned.pin, place);
    assert.ok(unpinned.pinOnTop);
    if (process.env.RIVER_PILOT_TEST_RESULTS)
      await browser.saveScreenshot(
        join(process.env.RIVER_PILOT_TEST_RESULTS, 'status-pin-tab.png'),
      );
    await pointAway();
    assert.ok((await layout()).hidden, 'the bar showed when the pointer left');
  });

  it('then pointing at the pin shows the bar over the panes, and leaving hides it', async () => {
    for (const round of [1, 2]) {
      await pseudoState({ hover: true });
      const peek = await settle(
        (state) => state.shown && state.bar.bottom === state.height,
        `the bar did not show, round ${round}`,
      );
      assert.equal(peek.panes.bottom, peek.height, 'the bar covers the panes, not moves them');
      assert.equal(peek.overflow, 0);
      assert.equal(peek.shadow, 'none');
      assert.ok(peek.barAtLeft);
      assert.deepEqual(peek.pin, place);
      assert.ok(peek.pinOnTop);
      if (round === 1 && process.env.RIVER_PILOT_TEST_RESULTS)
        await browser.saveScreenshot(
          join(process.env.RIVER_PILOT_TEST_RESULTS, 'status-pin-peek.png'),
        );
      await pseudoState();
      await settle(
        (state) => state.hidden,
        `the bar stayed up after the pointer left, round ${round}`,
      );
    }
  });

  it('a click on the shown bar pins it, and the next click hides it at once', async () => {
    await pseudoState({ hover: true });
    await settle((state) => state.shown, 'the bar did not show');
    await pin().click();
    const pinned = await settle(
      (state) =>
        state.pressed === 'true' && state.shown && Math.abs(state.panes.bottom - state.bar.top) < 1,
      'the click did not pin the shown bar into its row',
    );
    assert.deepEqual(pinned.pin, place);
    await pin().click();
    const unpinned = await layout();
    assert.equal(unpinned.pressed, 'false');
    assert.ok(
      unpinned.hidden && !unpinned.moving,
      `the bar did not hide: ${JSON.stringify(unpinned)}`,
    );
    assert.deepEqual(unpinned.pin, place);
    await pointAway();
    assert.ok((await layout()).hidden, 'the bar showed when the pointer left');
  });

  it('keeps the bar up while the pin has keyboard focus or a menu in the bar is open', async () => {
    await pseudoState({ keyboard: true });
    await settle((state) => state.shown, 'keyboard focus on the pin did not show the bar');
    await pseudoState({ hover: true });
    await $('.status-bar .host-chip').click();
    await $('.host-chip-menu').waitForExist();
    await pointAway();
    // A bar on its way down runs a transition; one that stays up runs none.
    await settle((state) => state.shown, 'the bar hid under its open menu');
    await browser.execute(() =>
      window.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true })),
    );
    await $('.host-chip-menu').waitForExist({ reverse: true });
    await settle((state) => state.hidden, 'the bar stayed up after its menu closed');
  });

  it('stays under an open dialog, which covers the pin and the bar it reveals', async () => {
    await browser.executeAsync((done) =>
      window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
    );
    await $('.settings-window').waitForDisplayed();
    await pseudoState({ hover: true });
    await settle((state) => state.shown, 'the bar did not show under the dialog');
    const covered = await browser.execute(() => {
      const backdrop = document.querySelector('.modal-backdrop');
      const pin = document.querySelector('.status-pin').getBoundingClientRect();
      const bar = document.querySelector('.status-bar').getBoundingClientRect();
      const at = (x, y) => document.elementFromPoint(x, y);
      return {
        pin: backdrop.contains(at((pin.left + pin.right) / 2, (pin.top + pin.bottom) / 2)),
        bar: backdrop.contains(at(40, (bar.top + bar.bottom) / 2)),
      };
    });
    assert.deepEqual(covered, { pin: true, bar: true });
    await pointAway();
    await $('[aria-label="Close settings"]').click();
    await $('.settings-window').waitForDisplayed({ reverse: true });
    await pointAway();
  });

  it('remembers the choice after a reload and pins back in place', async () => {
    await browser.refresh();
    await pin().waitForExist();
    await pointAway();
    const restored = await settle((state) => state.hidden, 'the bar showed after a reload');
    assert.equal(restored.pressed, 'false');
    assert.deepEqual(restored.pin, place);
    await pin().click();
    await pointAway();
    const pinned = await settle(
      (state) => state.pressed === 'true' && state.shown,
      'the bar did not return to its row',
    );
    assert.equal(pinned.saved, 'pinned');
    assert.ok(Math.abs(pinned.panes.bottom - pinned.bar.top) < 1, 'the panes end at the bar');
    assert.deepEqual(pinned.pin, place);
  });
});
