import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { resizeWindow } from './pane-width.mjs';

async function emit(name, payload) {
  const error = await browser.executeAsync(
    (name, payload, done) => {
      window.__TAURI__.event.emit(name, payload).then(
        () => done(null),
        (error) => done(String(error)),
      );
    },
    name,
    payload,
  );
  assert.equal(error, null);
}

/** What has keyboard focus: `body` when nothing does, else the element's label or words. */
function focused() {
  return browser.execute(() => {
    const active = document.activeElement;
    if (!active || active === document.body) return 'body';
    return active.getAttribute('aria-label') ?? active.textContent.trim();
  });
}

/**
 * Presses `key` on the scenario's own display through XTest, as a keyboard
 * does: WebDriver's keys reach the page without the browser's own focus
 * moves, and WebKit orders a native Tab's focus events differently from a
 * script's `focus()`.
 */
function nativeKeys(key, { shift = false } = {}) {
  assert.equal(process.platform, 'linux', 'native keys go through X');
  execFileSync(
    'python3',
    [
      '-c',
      `
import ctypes, sys
x = ctypes.CDLL('libX11.so.6')
t = ctypes.CDLL('libXtst.so.6')
x.XOpenDisplay.restype = ctypes.c_void_p
x.XOpenDisplay.argtypes = [ctypes.c_char_p]
x.XStringToKeysym.restype = ctypes.c_ulong
x.XStringToKeysym.argtypes = [ctypes.c_char_p]
x.XKeysymToKeycode.restype = ctypes.c_uint
x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
x.XFlush.argtypes = [ctypes.c_void_p]
x.XCloseDisplay.argtypes = [ctypes.c_void_p]
t.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
display = x.XOpenDisplay(None)
assert display, 'no X display'
code = lambda name: x.XKeysymToKeycode(display, x.XStringToKeysym(name.encode()))
keys = (['Shift_L'] if sys.argv[2] == 'shift' else []) + [sys.argv[1]]
for name in keys:
    t.XTestFakeKeyEvent(display, code(name), 1, 0)
for name in reversed(keys):
    t.XTestFakeKeyEvent(display, code(name), 0, 0)
x.XFlush(display)
x.XCloseDisplay(display)
`,
      key,
      shift ? 'shift' : '',
    ],
    { stdio: 'pipe' },
  );
}

/** A case that presses keys through X: Linux only. */
const onLinux = process.platform === 'linux' ? it : it.skip;

const available = {
  currentBuildId: '260929-deadbeef',
  development: false,
  installedChannel: 'release',
  channel: 'release',
  phase: 'ready',
  received: 100,
  total: 100,
  error: null,
  available: {
    buildId: '260929-abcdef01',
    channel: 'release',
    notes: 'A signed update with useful release notes.',
  },
};

describe('River Pilot update consent', () => {
  it('returns the installed public build ID from the native backend', async () => {
    await $('.status-bar').waitForExist();
    const response = await browser.executeAsync((done) => {
      window.__TAURI__.core.invoke('update_status').then(
        (result) => done({ result }),
        (error) => done({ error: String(error) }),
      );
    });
    assert.equal(response.error, undefined);
    const status = response.result;
    if (status.development) {
      assert.equal(status.currentBuildId, 'Development');
    } else {
      assert.match(status.currentBuildId, /^\d{6}-[0-9a-f]{8}$/);
    }
    if (process.env.RIVER_PILOT_TEST_BUILD_ID) {
      assert.equal(status.currentBuildId, process.env.RIVER_PILOT_TEST_BUILD_ID);
      assert.equal(status.development, process.env.RIVER_PILOT_TEST_BUILD_ID === 'Development');
    }
    assert.equal(status.available, null);
    assert.ok(['release', 'main'].includes(status.channel));
    assert.ok(['dev', 'release', 'main'].includes(status.installedChannel));
    assert.equal(status.installedChannel === 'dev', status.development);
    process.stdout.write(`Native update_status: ${JSON.stringify(status)}\n`);
  });

  it('shows and copies the running build in Settings, not an available update', async () => {
    await $('.status-bar').waitForExist();
    await emit('river-pilot-open-settings');
    // The running build is in About.
    await $('.settings-nav').$('button=About').click();
    const version = () => $('[aria-label="Copy running app version"]');
    await version().waitForEnabled();
    const original = await version().getText();
    assert.ok(original.startsWith('River Pilot '));
    await version().click();
    assert.equal(await browser.execute(() => window.__riverPilotClipboard), original);
    assert.equal(await $('.settings-about-build [role="status"]').getText(), 'Copied');
    try {
      await emit('river-pilot-update', available);
      await browser.waitUntil(
        async () => (await version().getText()) === `River Pilot ${available.currentBuildId}`,
      );
      await version().click();
      assert.equal(
        await browser.execute(() => window.__riverPilotClipboard),
        `River Pilot ${available.currentBuildId}`,
      );
      await $('.settings-nav').$('button=Keyboard').click();
      assert.equal(await version().isExisting(), false);
      await $('.settings-nav').$('button=About').click();
      assert.equal(await version().isDisplayed(), true);
      await emit('river-pilot-update', {
        currentBuildId: 'Development',
        development: true,
        available: null,
        phase: 'idle',
        received: 0,
        total: null,
        error: null,
      });
      await browser.waitUntil(async () => (await version().getText()) === 'River Pilot Development');
      assert.match(await version().getAttribute('title'), /no commit ID embedded/);
    } finally {
      await $('[aria-label="Close settings"]').click();
      await browser.refresh();
      await $('.status-bar').waitForExist();
    }
  });

  it('keeps the build badge flat and right-aligned, saves channels, and closes on Escape', async () => {
    const badge = () => $('.status-bar [aria-label="Update channel"]');
    await badge().waitForDisplayed();
    const appearance = await browser.execute(() => {
      const badge = document.querySelector('.status-bar [aria-label="Update channel"]');
      // The status bar's pin is its rightmost control; the badge sits just before it.
      const pin = document.querySelector('.status-pin');
      const style = window.getComputedStyle(badge);
      return {
        rightGap: pin.getBoundingClientRect().left - badge.getBoundingClientRect().right,
        background: style.backgroundColor,
        border: style.borderTopWidth,
        shadow: style.boxShadow,
      };
    });
    assert.ok(appearance.rightGap >= 0 && appearance.rightGap <= 12, JSON.stringify(appearance));
    // It stays beside the pin with no thread open in a narrow window, where the live counts go,
    // and when the right side starts with an update control that has nothing to show.
    const besidePin = () =>
      browser.execute(() => {
        const badge = document.querySelector('.status-bar [aria-label="Update channel"]');
        const pin = document.querySelector('.status-pin');
        return pin.getBoundingClientRect().left - badge.getBoundingClientRect().right;
      });
    const originalSize = await browser.getWindowSize();
    try {
      await resizeWindow(420, originalSize.height);
      const narrowGap = await besidePin();
      assert.ok(narrowGap >= 0 && narrowGap <= 12, `badge off the pin at 420px: ${narrowGap}`);
    } finally {
      await resizeWindow(originalSize.width, originalSize.height);
    }
    const act = (patch) =>
      browser.executeAsync((patch, done) => {
        window.__TAURI__.core.invoke('act', { action: { action: 'set_config', patch } }).then(
          () => done(null),
          (error) => done(String(error)),
        );
      }, patch);
    assert.equal(await act({ statusBar: { right: ['update', 'build'] } }), null);
    try {
      await browser.waitUntil(
        () => browser.execute(() => !document.querySelector('.status-bar .host-chip-anchor')),
        { timeoutMsg: 'the custom status bar never applied' },
      );
      const customGap = await besidePin();
      assert.ok(
        customGap >= 0 && customGap <= 12,
        `badge off the pin after a hidden update control: ${customGap}`,
      );
    } finally {
      assert.equal(await act({ statusBar: { right: null } }), null);
      await $('.status-bar .host-chip-anchor').waitForExist();
    }
    assert.equal(appearance.background, 'rgba(0, 0, 0, 0)');
    assert.equal(appearance.border, '0px');
    assert.equal(appearance.shadow, 'none');
    await badge().click();
    const picker = () => $('.update-dialog select[aria-label="Update channel"]');
    await picker().waitForEnabled();
    await browser.execute(() => {
      const select = document.querySelector('.update-dialog select');
      select.value = 'main';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await browser.waitUntil(
      async () => (await picker().isEnabled()) && (await picker().getValue()) === 'main',
    );
    await browser.keys('Escape');
    await $('.update-dialog').waitForExist({ reverse: true });
    await browser.refresh();
    await badge().waitForDisplayed();
    await badge().click();
    await picker().waitForEnabled();
    assert.equal(await picker().getValue(), 'main');
    await browser.keys('Escape');
    await $('.update-dialog').waitForExist({ reverse: true });
  });

  it('keeps the backend beside the build badge when a thread is selected', async () => {
    await $('button.new-thread').click();
    await $('.status-bar .backend').waitForDisplayed();
    // Right side of the bar, left to right: running threads, active tools,
    // model backend, host chip, build badge, each a small gap from the next, then the bar's pin.
    const spacing = await browser.execute(() => {
      const running = document
        .querySelector('.status-bar [data-widget="running_threads"]')
        .getBoundingClientRect();
      const tools = document
        .querySelector('.status-bar [data-widget="active_tools"]')
        .getBoundingClientRect();
      const backend = document.querySelector('.status-bar .backend').getBoundingClientRect();
      const chip = document.querySelector('.status-bar .host-chip-anchor').getBoundingClientRect();
      const build = document
        .querySelector('.status-bar [aria-label="Update channel"]')
        .getBoundingClientRect();
      const pin = document.querySelector('.status-pin').getBoundingClientRect();
      return {
        metricsGap: tools.left - running.right,
        toolsGap: backend.left - tools.right,
        backendGap: chip.left - backend.right,
        chipGap: build.left - chip.right,
        rightGap: pin.left - build.right,
        centerOffset: Math.abs((backend.top + backend.bottom - build.top - build.bottom) / 2),
      };
    });
    process.stdout.write(`Status bar spacing: ${JSON.stringify(spacing)}\n`);
    assert.ok(spacing.metricsGap >= 0 && spacing.metricsGap <= 12, JSON.stringify(spacing));
    assert.ok(spacing.toolsGap >= 0 && spacing.toolsGap <= 12, JSON.stringify(spacing));
    assert.ok(spacing.backendGap >= 0 && spacing.backendGap <= 12, JSON.stringify(spacing));
    assert.ok(spacing.chipGap >= 0 && spacing.chipGap <= 12, JSON.stringify(spacing));
    assert.ok(spacing.rightGap >= 0 && spacing.rightGap <= 12, JSON.stringify(spacing));
    assert.ok(spacing.centerOffset <= 1, JSON.stringify(spacing));

    const originalSize = await browser.getWindowSize();
    try {
      await resizeWindow(420, originalSize.height);
      const narrow = await browser.execute(() => {
        const rect = (selector) => {
          const { left, right, width } = document.querySelector(selector).getBoundingClientRect();
          return { left, right, width };
        };
        return {
          bar: rect('.status-bar'),
          pin: rect('.status-pin'),
          build: rect('.status-bar [aria-label="Update channel"]'),
          running: rect('.status-bar [data-widget="running_threads"]'),
        };
      });
      assert.equal(
        narrow.running.width,
        0,
        `metrics did not yield at 420px: ${JSON.stringify(narrow)}`,
      );
      assert.ok(
        narrow.build.width > 0 &&
          narrow.build.left >= narrow.bar.left &&
          narrow.build.right <= narrow.pin.left,
        `build badge clipped at 420px: ${JSON.stringify(narrow)}`,
      );
    } finally {
      await resizeWindow(originalSize.width, originalSize.height);
    }
  });

  it('opens the menu check result without permitting test-instance network checks', async () => {
    await $('.status-bar').waitForExist();
    await emit('river-pilot-check-update', null);
    await $('.update-dialog').waitForDisplayed();
    await browser.waitUntil(async () =>
      (await $('.update-dialog [role="alert"]').getText()).includes('disabled in test'),
    );
    await $('.update-dialog').$('button=Close').click();
    await $('.update-dialog').waitForExist({ reverse: true });
  });

  it('switches channels without checking, clears stale review, and installs the reviewed channel', async () => {
    await browser.refresh();
    await $('.status-bar [aria-label="Update channel"]').waitForDisplayed();
    await browser.execute((status) => {
      const original = window.fetch;
      const url = (command) => window.__TAURI_INTERNALS__.convertFileSrc(command, 'ipc');
      const response = (body, result = 'ok') =>
        new window.Response(JSON.stringify(body), {
          headers: { 'Content-Type': 'application/json', 'Tauri-Response': result },
        });
      const fixture = { original, status, calls: [], release: null };
      window.__updateTest = fixture;
      window.fetch = (input, options) => {
        const command = ['set_update_channel', 'check_update', 'install_update'].find(
          (command) => input === url(command),
        );
        if (!command) return original(input, options);
        const args = JSON.parse(options.body);
        fixture.calls.push({ command, args });
        if (command === 'set_update_channel') {
          fixture.status = {
            ...fixture.status,
            channel: args.channel,
            phase: 'idle',
            available: null,
            received: 0,
            total: null,
          };
          return new Promise((resolve) => {
            fixture.release = () => resolve(response(fixture.status));
          });
        }
        if (command === 'check_update') {
          fixture.status = {
            ...fixture.status,
            phase: 'ready',
            available: {
              buildId: '261002-1234abcd',
              channel: fixture.status.channel,
              notes: 'Main update ready',
            },
          };
          return Promise.resolve(response(fixture.status));
        }
        return new Promise((resolve) => {
          fixture.release = () => resolve(response('Restart intercepted by update test', 'error'));
        });
      };
    }, available);
    try {
      await emit('river-pilot-update', available);
      const badge = () => $('.status-bar [aria-label="Update channel"]');
      await badge().waitForDisplayed();
      await badge().click();
      const picker = () => $('.update-dialog select[aria-label="Update channel"]');
      await picker().waitForEnabled();
      assert.deepEqual(await browser.execute(() => window.__updateTest.calls), []);
      await $('.update-dialog').$('button=Later').click();
      await badge().click();
      await $('.update-dialog').$('button=Check for updates').click();
      await browser.waitUntil(async () =>
        (await $('#update-title').getText()).includes('261002-1234abcd'),
      );
      assert.deepEqual(await browser.execute(() => window.__updateTest.calls), [
        { command: 'check_update', args: {} },
      ]);
      await browser.execute(() => {
        window.__updateTest.calls = [];
      });
      await browser.execute(() => {
        const select = document.querySelector('.update-dialog select[aria-label="Update channel"]');
        select.value = 'main';
        select.dispatchEvent(new Event('change', { bubbles: true }));
      });
      await browser.waitUntil(async () => !(await picker().isEnabled()));
      assert.equal(await $('.update-dialog').$('button=Restart').isExisting(), false);
      await $('.status-bar .update-available').waitForExist({ reverse: true });
      await browser.waitUntil(() => browser.execute(() => !!window.__updateTest.release));
      await browser.execute(() => window.__updateTest.release());
      await picker().waitForEnabled();
      assert.equal(await picker().getValue(), 'main');
      assert.equal(await badge().getText(), 'Main');
      assert.deepEqual(await browser.execute(() => window.__updateTest.calls), [
        { command: 'set_update_channel', args: { channel: 'main' } },
      ]);
      await $('.update-dialog').$('button=Close').click();
      await badge().click();
      await picker().waitForEnabled();
      assert.equal(await picker().getValue(), 'main');
      await $('.update-dialog').$('button=Check for updates').click();
      await $('.update-dialog').$('button=Restart').waitForEnabled();
      await $('.update-dialog').$('button=Restart').click();
      await browser.waitUntil(() =>
        browser.execute(() => window.__updateTest.calls.at(-1)?.command === 'install_update'),
      );
      // Once the installer takes over, nothing closes the dialog: no draft
      // is typed that the restart would lose. The dialog shows it a render
      // after the call goes out, so Escape waits for that.
      await $('.update-dialog').$('button=Close').waitForEnabled({ reverse: true });
      await browser.keys('Escape');
      assert.equal(await $('.update-dialog').isExisting(), true);
      assert.equal(await $('.update-dialog').$('button=Close').isEnabled(), false);
      assert.equal(await $('.update-dialog').$('button=Restart').isEnabled(), false);
      await browser.execute(() => window.__updateTest.release());
      await $('.update-dialog [role="alert"]').waitForDisplayed();
      assert.deepEqual(await browser.execute(() => window.__updateTest.calls.at(-1)), {
        command: 'install_update',
        args: { buildId: '261002-1234abcd', channel: 'main' },
      });
      await $('.update-dialog').$('button=Later').click();
      await emit('river-pilot-update', {
        ...available,
        installedChannel: 'release',
        channel: 'main',
        available: null,
        phase: 'idle',
      });
      await browser.waitUntil(async () => (await badge().getText()) === 'Main');
      await emit('river-pilot-update', {
        ...available,
        installedChannel: 'main',
        channel: 'release',
        available: null,
        phase: 'idle',
      });
      await browser.waitUntil(async () => (await badge().getText()) === 'Release');
      await badge().click();
      await picker().waitForEnabled();
      assert.equal(await picker().getValue(), 'release');
      await $('.update-dialog').$('button=Close').click();
      await emit('river-pilot-update', {
        ...available,
        development: true,
        installedChannel: 'dev',
        channel: 'main',
        available: null,
        phase: 'idle',
      });
      await browser.waitUntil(async () => (await badge().getText()) === 'Dev build');
      await badge().click();
      await picker().waitForDisplayed();
      assert.equal(await picker().isEnabled(), true);
      assert.equal(await picker().getValue(), 'main');
      assert.match(await $('.update-dialog').getText(), /Install a signed River Pilot build/);
      await $('.update-dialog').$('button=Close').click();
    } finally {
      await browser.execute(() => {
        window.fetch = window.__updateTest.original;
        delete window.__updateTest;
      });
      await browser.refresh();
      await $('.status-bar').waitForExist();
    }
  });

  it('shows Update client until the client updates, and clicking it starts the restart sequence', async () => {
    const control = () => $('.status-bar .status-update');
    await emit('river-pilot-update', available);
    await $('.status-bar .update-available').waitForDisplayed();
    assert.equal(await $('.status-bar .update-available').getText(), 'Update client');
    assert.equal(await $('.update-dialog').isExisting(), false);
    // The one update control: no prompt above the bar offers another restart.
    assert.equal(await $('.update-ready').isExisting(), false);
    await $('.status-bar').$('button=Release').click();
    await $('.update-dialog').waitForDisplayed();
    assert.match(await $('.update-dialog').getText(), /interrupts active turns/);
    assert.equal(await $('#update-title').getText(), `River Pilot ${available.available.buildId}`);
    assert.equal(
      await $('.update-dialog .muted').getText(),
      `Installed build: ${available.currentBuildId}`,
    );
    assert.match(await $('.update-notes').getText(), /useful release notes/);
    await $('.update-dialog').$('button=Later').click();
    await $('.update-dialog').waitForExist({ reverse: true });
    assert.equal(await $('.status-bar .update-available').isDisplayed(), true);

    // The test instance's host refuses to drain for a restart, through the
    // same command and arguments a real one sends; the control says why.
    await $('.status-bar .update-available').click();
    await control().$('.update-error').waitForDisplayed();
    assert.match(await control().$('.update-error').getText(), /^Restart failed/);
    assert.match(await control().$('.update-error').getAttribute('title'), /disabled in test/);
    assert.equal(await control().getAttribute('data-state'), 'restart-failed');
    assert.equal(await $('.update-dialog').isExisting(), false);
    await control().$('button=Retry').click();
    await browser.waitUntil(async () =>
      /disabled in test/.test((await control().$('.update-error').getAttribute('title')) ?? ''),
    );
    await control().$('button[aria-label="Dismiss restart failure"]').click();
    await $('.status-bar .update-available').waitForDisplayed();
    await emit('river-pilot-update', { ...available, available: null });
    await $('.status-bar .update-available').waitForExist({ reverse: true });
  });

  it("keeps the update control's box the bar's own while it shows something, and out of the bar's row while it shows nothing", async () => {
    /** The control's box in the bar (`.status-updates`), and the control's own width. */
    const box = () =>
      browser.execute(() => {
        const wrapper = document.querySelector('.status-dock .status-updates');
        const control = wrapper.querySelector('.status-update');
        return {
          display: window.getComputedStyle(wrapper).display,
          wrapper: Math.round(wrapper.getBoundingClientRect().width),
          control: Math.round(control.getBoundingClientRect().width),
        };
      });
    // Empty, then showing, then empty and showing again: the box follows each time. It is the
    // bar's item while the control shows, and that box never gives way to the rest of the bar.
    for (const round of [1, 2]) {
      const empty = await box();
      assert.equal(empty.display, 'contents', `round ${round}, empty: ${JSON.stringify(empty)}`);
      await emit('river-pilot-update', available);
      await $('.status-bar .update-available').waitForDisplayed();
      const shown = await box();
      assert.notEqual(shown.display, 'contents', `round ${round}, shown: ${JSON.stringify(shown)}`);
      assert.ok(
        shown.control > 0 && shown.wrapper === shown.control,
        `round ${round}, shown: ${JSON.stringify(shown)}`,
      );
      await emit('river-pilot-update', { ...available, available: null });
      await $('.status-bar .update-available').waitForExist({ reverse: true });
    }
    assert.equal((await box()).display, 'contents');
  });

  it('keeps an unpinned status bar up while a restart says why it failed, and marks the pin while an update waits', async () => {
    const pin = () => $('.status-pin');
    const bar = () => $('.status-dock > .status-bar');
    const barVisibility = () =>
      browser.execute(
        () =>
          window.getComputedStyle(document.querySelector('.status-dock > .status-bar')).visibility,
      );
    const pinDot = () =>
      browser.execute(
        () => window.getComputedStyle(document.querySelector('.status-pin'), '::after').content,
      );
    await emit('river-pilot-update', available);
    await $('.status-bar .update-available').waitForExist();
    // The dot is the pin's empty `::after`, only while the bar is unpinned.
    assert.notEqual(await pinDot(), '""');
    await pin().click();
    try {
      await browser.waitUntil(async () => (await pin().getAttribute('aria-pressed')) === 'false');
      // Away from the pin, so neither the pointer nor the focus a WebDriver
      // click leaves keeps the bar up (status-bar-pin.e2e.mjs).
      await $('.app > .conversation').moveTo();
      await browser.execute(() => document.activeElement?.blur());
      await browser.waitUntil(async () => (await barVisibility()) === 'hidden');
      assert.equal(await pinDot(), '""');
      // The restart starts and fails behind the hidden bar: the bar comes up.
      await browser.execute(() => document.querySelector('.status-bar .update-available').click());
      await browser.waitUntil(
        async () =>
          (await bar().$('.status-update').getAttribute('data-state')) === 'restart-failed',
      );
      assert.equal(await barVisibility(), 'visible');
      await browser.execute(() =>
        document.querySelector('.status-bar [aria-label="Dismiss restart failure"]').click(),
      );
      await browser.waitUntil(async () => (await barVisibility()) === 'hidden');
      await emit('river-pilot-update', { ...available, available: null });
      await browser.waitUntil(async () => (await pinDot()) !== '""');
    } finally {
      if ((await pin().getAttribute('aria-pressed')) === 'false') await pin().click();
      await browser.execute(() => document.activeElement?.blur());
    }
    await browser.waitUntil(async () => (await pin().getAttribute('aria-pressed')) === 'true');
  });

  it('leaves focus where clicking empty space put it when the next update status arrives', async () => {
    const control = () => $('.status-bar .status-update');
    await emit('river-pilot-update', available);
    await $('.status-bar .update-available').waitForExist();
    // From the keyboard: the click hands focus on through the control's states.
    await browser.execute(() => {
      const button = document.querySelector('.status-bar .update-available');
      button.focus();
      button.click();
    });
    await control().$('button=Retry').waitForDisplayed();
    await browser.waitUntil(async () => (await focused()) === 'Retry');
    await browser.execute(() => {
      const dismiss = document.querySelector('.status-bar [aria-label="Dismiss restart failure"]');
      dismiss.focus();
      dismiss.click();
    });
    await browser.waitUntil(async () => (await focused()) === 'Update client');
    // Clicking empty space leaves focus on the body.
    await browser.execute(() => document.activeElement?.blur());
    assert.equal(await focused(), 'body');
    // The next status renders the control again, with nothing focused: it
    // takes no focus, so a stray Enter starts no restart.
    const newer = {
      ...available,
      available: { ...available.available, buildId: '260930-abcdef02' },
    };
    await emit('river-pilot-update', newer);
    await browser.waitUntil(async () =>
      /260930-abcdef02/.test(
        (await $('.status-bar .update-available').getAttribute('title')) ?? '',
      ),
    );
    assert.equal(await focused(), 'body');
    await emit('river-pilot-update', { ...available, available: null });
    await $('.status-bar .update-available').waitForExist({ reverse: true });
  });

  it('leaves focus on the body when a newer build replaces the button that held it', async () => {
    const control = () => $('.status-bar .status-update');
    await emit('river-pilot-update', available);
    await $('.status-bar .update-available').waitForExist();
    await browser.execute(() => {
      const button = document.querySelector('.status-bar .update-available');
      button.focus();
      button.click();
    });
    await control().$('button=Retry').waitForDisplayed();
    await browser.waitUntil(async () => (await focused()) === 'Retry');
    // Focus leaves for the body, and a newer build, whose restart has not
    // failed, replaces Retry before the control renders again.
    const newer = {
      ...available,
      available: { ...available.available, buildId: '260930-abcdef03' },
    };
    const error = await browser.executeAsync((payload, done) => {
      document.activeElement?.blur();
      window.__TAURI__.event.emit('river-pilot-update', payload).then(
        () => done(null),
        (error) => done(String(error)),
      );
    }, newer);
    assert.equal(error, null);
    await browser.waitUntil(async () =>
      /260930-abcdef03/.test(
        (await $('.status-bar .update-available').getAttribute('title')) ?? '',
      ),
    );
    assert.equal(await focused(), 'body');
    // The failed restart is still that build's: dismiss it, so the cases
    // after start from Update client.
    await emit('river-pilot-update', available);
    await control().$('button[aria-label="Dismiss restart failure"]').waitForExist();
    await browser.execute(() =>
      document.querySelector('.status-bar [aria-label="Dismiss restart failure"]').click(),
    );
    await browser.waitUntil(async () => (await control().getAttribute('data-state')) === 'ready');
    await emit('river-pilot-update', { ...available, available: null });
    await $('.status-bar .update-available').waitForExist({ reverse: true });
  });

  onLinux(
    'hands focus on from Dismiss, reached by keyboard Tab and Shift+Tab, when a newer build replaces it',
    async () => {
      const control = () => $('.status-bar .status-update');
      await emit('river-pilot-update', available);
      await $('.status-bar .update-available').waitForExist();
      await browser.execute(() => {
        const button = document.querySelector('.status-bar .update-available');
        button.focus();
        button.click();
      });
      await control().$('button=Retry').waitForDisplayed();
      await browser.waitUntil(async () => (await focused()) === 'Retry');
      // Tab and Shift+Tab move focus within the control, as a keyboard does;
      // a newer build then replaces the button they reached, and its Update
      // client takes focus.
      nativeKeys('Tab');
      await browser.waitUntil(async () => (await focused()) === 'Dismiss restart failure');
      nativeKeys('Tab', { shift: true });
      await browser.waitUntil(async () => (await focused()) === 'Retry');
      nativeKeys('Tab');
      await browser.waitUntil(async () => (await focused()) === 'Dismiss restart failure');
      const newer = {
        ...available,
        available: { ...available.available, buildId: '260930-abcdef04' },
      };
      await emit('river-pilot-update', newer);
      await browser.waitUntil(async () =>
        /260930-abcdef04/.test(
          (await $('.status-bar .update-available').getAttribute('title')) ?? '',
        ),
      );
      assert.equal(await focused(), 'Update client');
      // The failed restart is still that build's: dismiss it, so the cases
      // after start from Update client.
      await emit('river-pilot-update', available);
      await control().$('button[aria-label="Dismiss restart failure"]').waitForExist();
      await browser.execute(() =>
        document.querySelector('.status-bar [aria-label="Dismiss restart failure"]').click(),
      );
      await browser.waitUntil(async () => (await control().getAttribute('data-state')) === 'ready');
      await emit('river-pilot-update', { ...available, available: null });
      await $('.status-bar .update-available').waitForExist({ reverse: true });
      await browser.execute(() => document.activeElement?.blur());
    },
  );

  it('lets go of focus the closing saving dialog returns to the control once its update has gone', async () => {
    const control = () => $('.status-bar .status-update');
    const message = () => $('textarea[aria-label="Message"]');
    // The restart's host commands, answered here: the drain at once, and the
    // draft's save held, so the dialog stays on its saving step, until the
    // case lets it go: saves wait on each other, so a held one would hold
    // every later save in the window.
    await browser.execute(() => {
      const original = window.fetch;
      const url = (command) => window.__TAURI_INTERNALS__.convertFileSrc(command, 'ipc');
      const response = (body) =>
        new window.Response(JSON.stringify(body), {
          headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
        });
      window.__savingTest = { original, held: [] };
      window.fetch = (input, options) => {
        if (input === url('restart_drain')) return Promise.resolve(response(0));
        if (input === url('release_restart')) return Promise.resolve(response(null));
        if (input === url('compose_save_draft'))
          return new Promise((resolve) =>
            window.__savingTest.held.push(() => resolve(response(true))),
          );
        return original(input, options);
      };
    });
    try {
      await message().waitForDisplayed();
      await message().setValue('A draft the restart saves');
      await emit('river-pilot-update', available);
      await $('.status-bar .update-available').waitForExist();
      await browser.execute(() => {
        const button = document.querySelector('.status-bar .update-available');
        button.focus();
        button.click();
      });
      await $('.update-dialog').waitForExist();
      await browser.waitUntil(async () => /Saving work/.test(await $('.update-dialog').getText()));
      await browser.waitUntil(() =>
        browser.execute(() => !!document.activeElement?.closest('.update-dialog')),
      );
      // The staged build goes while the dialog saves: the restart ends, and
      // the dialog closes, returning focus to the control it opened from.
      await emit('river-pilot-update', { ...available, available: null });
      await $('.update-dialog').waitForExist({ reverse: true });
      await browser.waitUntil(async () => (await control().getAttribute('data-state')) === 'none');
      assert.equal(await focused(), 'body');
      const newer = {
        ...available,
        available: { ...available.available, buildId: '260930-abcdef05' },
      };
      await emit('river-pilot-update', newer);
      await browser.waitUntil(async () =>
        /260930-abcdef05/.test(
          (await $('.status-bar .update-available').getAttribute('title')) ?? '',
        ),
      );
      assert.equal(await focused(), 'body');
    } finally {
      if (await $('.update-dialog').isExisting()) {
        const cancel = $('.update-dialog').$('button=Cancel restart');
        if (await cancel.isExisting()) await cancel.click();
        await $('.update-dialog').waitForExist({ reverse: true });
      }
      await browser.execute(() => {
        const test = window.__savingTest;
        window.fetch = test.original;
        for (const release of test.held.splice(0)) release();
        delete window.__savingTest;
      });
      await message().clearValue();
      await emit('river-pilot-update', { ...available, available: null });
      await $('.status-bar .update-available').waitForExist({ reverse: true });
      await browser.execute(() => document.activeElement?.blur());
    }
  });

  it('keeps every state of the update control whole, reachable and clear of the pin in the narrowest window', async () => {
    const control = () => $('.status-bar .status-update');
    const state = () => control().getAttribute('data-state');
    /** Each part of the control: whether it is whole, under the pointer at its middle, and left of the pin. */
    const parts = () =>
      browser.execute(() => {
        const pin = document.querySelector('.status-pin').getBoundingClientRect();
        const control = document.querySelector('.status-bar .status-update');
        return {
          width: window.innerWidth,
          state: control.dataset.state,
          parts: [...control.children].map((part) => {
            const box = part.getBoundingClientRect();
            const hit = document.elementFromPoint(
              (box.left + box.right) / 2,
              (box.top + box.bottom) / 2,
            );
            return {
              part: part.getAttribute('aria-label') ?? part.textContent,
              whole: box.width > 0 && part.scrollWidth <= Math.ceil(box.width) + 1,
              reachable: part.contains(hit),
              clear: box.right <= pin.left,
            };
          }),
        };
      });
    const assertClear = async (expected) => {
      await browser.waitUntil(async () => (await state()) === expected);
      const seen = await parts();
      process.stdout.write(`Narrow update control: ${JSON.stringify(seen)}\n`);
      assert.ok(seen.parts.length > 0, JSON.stringify(seen));
      for (const part of seen.parts)
        assert.ok(part.whole && part.reachable && part.clear, JSON.stringify(seen));
    };
    const size = await browser.getWindowSize();
    // The restart's host commands, answered here: the test host refuses them.
    await browser.execute(() => {
      const original = window.fetch;
      const url = (command) => window.__TAURI_INTERNALS__.convertFileSrc(command, 'ipc');
      const response = (body, result = 'ok') =>
        new window.Response(JSON.stringify(body), {
          headers: { 'Content-Type': 'application/json', 'Tauri-Response': result },
        });
      const fixture = { original, calls: [], drain: null };
      window.__restartTest = fixture;
      window.fetch = (input, options) => {
        const command = ['restart_drain', 'restart_turns', 'release_restart'].find(
          (command) => input === url(command),
        );
        if (!command) return original(input, options);
        fixture.calls.push(command);
        if (command === 'restart_drain')
          return new Promise((resolve) => {
            fixture.drain = (body, result) => resolve(response(body, result));
          });
        if (command === 'restart_turns') return Promise.resolve(response(2));
        return Promise.resolve(response(null));
      };
    });
    try {
      await browser.setWindowSize(420, size.height);
      await browser.waitUntil(async () => (await browser.execute(() => window.innerWidth)) <= 440, {
        timeoutMsg: 'the window did not narrow to its minimum width',
      });
      await emit('river-pilot-update', available);
      await assertClear('ready');
      await $('.status-bar .update-available').click();
      await assertClear('draining');
      await browser.waitUntil(() => browser.execute(() => !!window.__restartTest.drain));
      await browser.execute(() => window.__restartTest.drain(2));
      await assertClear('waiting');
      // The narrow bar's words, so the step and its Cancel fit.
      const words = await browser.execute(() => {
        const bar = document.querySelector('.status-dock > .status-bar');
        return {
          shown: [...bar.querySelectorAll('.update-step > span')]
            .filter((label) => window.getComputedStyle(label).display !== 'none')
            .map((label) => label.textContent),
          bar: bar.getBoundingClientRect().width,
          container: window.getComputedStyle(bar).containerType,
        };
      });
      assert.deepEqual(words.shown, ['2 turns left'], JSON.stringify(words));
      await control().$('button[aria-label="Cancel restart"]').click();
      await assertClear('ready');
      assert.ok(
        (await browser.execute(() => window.__restartTest.calls)).includes('release_restart'),
      );
      await browser.execute(() => {
        window.__restartTest.drain = null;
      });
      await $('.status-bar .update-available').click();
      await browser.waitUntil(() => browser.execute(() => !!window.__restartTest.drain));
      await browser.execute(() =>
        window.__restartTest.drain('river-pilot-daemon cannot hold new turns for a restart', 'error'),
      );
      await assertClear('restart-failed');
      await control().$('button[aria-label="Dismiss restart failure"]').click();
      await assertClear('ready');
      await emit('river-pilot-update', {
        ...available,
        available: null,
        phase: 'idle',
        error: 'Reading the release channel failed: offline',
        failed: 'download',
      });
      await assertClear('failed');
      await control().$('button[aria-label="Dismiss update failure"]').click();
      await browser.waitUntil(async () => (await state()) === 'none');
    } finally {
      await browser.execute(() => {
        window.fetch = window.__restartTest.original;
        delete window.__restartTest;
      });
      await browser.setWindowSize(size.width, size.height);
      await emit('river-pilot-update', { ...available, available: null, phase: 'idle' });
    }
  });

  it('keeps the usage limits in their own room, whole, as an icon or away, at every window width', async () => {
    const [id, codeMode] = [randomUUID(), randomUUID()];
    /** What the limits lie over or push past the pin, and what shows of them. */
    const measure = () =>
      browser.execute(() => {
        const bar = document.querySelector('.status-dock > .status-bar');
        const chip = bar.querySelector('.usage-limits-chip');
        const room = chip.getBoundingClientRect();
        // Sortie's sound button stands 26px before the pin (sortie.css).
        const end =
          document.querySelector('.status-pin').getBoundingClientRect().left -
          (document.documentElement.dataset.palette === 'sortie' ? 26 : 0);
        const covered = [];
        const displaced = [];
        for (const selector of [
          '.status-update button',
          '.status-update .update-step',
          '.host-chip',
          '.status-build',
        ])
          for (const part of bar.querySelectorAll(selector)) {
            const box = part.getBoundingClientRect();
            if (box.left < 0 || box.right > end)
              displaced.push(`${selector}: ${part.textContent} ${Math.round(box.right - end)}`);
            for (let x = box.left + 1; x < box.right; x += 2) {
              const over = document.elementFromPoint(x, (box.top + box.bottom) / 2);
              if (!chip.contains(over)) continue;
              covered.push(`${selector}: ${part.textContent}`);
              break;
            }
          }
        const limits = [...chip.querySelectorAll('.usage-limits-pill-item')].map((limit) => {
          const box = limit.getBoundingClientRect();
          const inside = box.left >= room.left && box.right <= room.right + 0.5;
          const out = box.top >= room.bottom || box.left >= room.right;
          return {
            text: limit.textContent,
            shown: inside && box.top < room.bottom,
            cut: !inside && !out,
          };
        });
        return {
          width: window.innerWidth,
          state: bar.querySelector('.status-update').dataset.state,
          covered,
          displaced,
          away: room.width === 0,
          icon: (chip.querySelector('.usage-limits-icon')?.getBoundingClientRect().width ?? 0) > 12,
          shown: limits.filter((limit) => limit.shown).map((limit) => limit.text),
          cut: limits.filter((limit) => limit.cut).map((limit) => limit.text),
        };
      });
    const size = await browser.getWindowSize();
    const palette = await browser.execute(() => document.documentElement.dataset.palette ?? null);
    for (const threadId of [codeMode, id])
      await browser.execute((input) => window.__TAURI__.core.invoke('workflow', input), {
        threadId,
        operation: 'create',
        input: {
          title: 'Usage limits',
          model: 'chatgpt/gpt-5.5',
          cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
          codeMode: threadId === codeMode,
        },
      });
    await $(`[data-thread="${id}"] .thread-select`).click();
    // A signed-in account with two limits, and the restart's host commands, answered here.
    await browser.execute(() => {
      const original = window.fetch;
      const url = (command) => window.__TAURI_INTERNALS__.convertFileSrc(command, 'ipc');
      const response = (body) =>
        new window.Response(JSON.stringify(body), {
          headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
        });
      const limit = (id, label, remainingPercent) => ({
        id,
        label,
        remainingPercent,
        usedPercent: 100 - remainingPercent,
      });
      window.__limitsTest = original;
      window.fetch = async (input, options) => {
        if (input === url('restart_drain') || input === url('restart_turns')) return response(3);
        if (input === url('release_restart')) return response(null);
        if (input === url('chatgpt_status'))
          return response({
            signedIn: true,
            ready: true,
            requiresReauth: false,
            email: 'engineer@example.invalid',
            plan: 'pro',
            pending: false,
            error: null,
          });
        if (input === url('backend') && JSON.parse(options.body).method === 'provider_limits')
          return response({
            accounts: ['chatgpt'],
            limits: [
              {
                account: 'chatgpt',
                name: 'ChatGPT',
                signIn: 1,
                checkedAt: new Date().toISOString(),
                windows: [
                  limit('five_hour', '5-hour limit', 97),
                  limit('seven_day', '7-day limit', 88),
                ],
              },
            ],
          });
        return original(input, options);
      };
    });
    const seen = [];
    const widths = [1440, 1200, 1060, 960, 880, 800, 720, 640, 570, 500, 420];
    const sweep = async (state, widths) => {
      await browser.waitUntil(
        async () => (await $('.status-bar .status-update').getAttribute('data-state')) === state,
      );
      for (const width of widths) {
        await resizeWindow(width, size.height);
        // WebKit can apply the window's width rules a moment after the bar's own: the live counts
        // go at 560px.
        await browser.waitUntil(() =>
          browser.execute(
            () =>
              (document.querySelector('.status-metric').offsetWidth === 0) ===
              window.innerWidth <= 560,
          ),
        );
        seen.push(await measure());
      }
    };
    try {
      await emit('river-pilot-chatgpt', null);
      await $('.status-bar .usage-limits-pct').waitForExist();
      await sweep('none', widths);
      await emit('river-pilot-update', available);
      await sweep('ready', widths);
      await resizeWindow(size.width, size.height);
      await $('.status-bar .update-available').click();
      await sweep('waiting', widths);
      process.stdout.write(`Usage limits by width: ${JSON.stringify(seen)}\n`);
      assert.deepEqual(
        seen.filter(
          ({ covered, displaced, cut }) => covered.length + displaced.length + cut.length,
        ),
        [],
      );
      // They leave a narrow bar to a restart under way, and the narrowest to everything else; the
      // icon stands for them wherever else none fits.
      assert.deepEqual(
        seen.filter(({ away, icon, shown }) => icon !== (!away && shown.length === 0)),
        [],
      );
      assert.deepEqual(
        seen.filter(({ away, state, width }) => away !== width < (state === 'waiting' ? 940 : 480)),
        [],
      );
      // They go one at a time, and the first stays in all but a narrow window.
      assert.deepEqual(seen[0].shown, ['5h97%', '·7d88%']);
      assert.deepEqual(
        seen.filter(({ width, shown }) => width >= 960 && shown[0] !== '5h97%'),
        [],
      );
      assert.ok(
        seen.some(({ shown }) => shown.length === 1),
        JSON.stringify(seen),
      );
      // Cancelled, the restart gives them their place back: the icon, which opens what it stands for.
      await resizeWindow(570, size.height);
      await $('.status-bar button[aria-label="Cancel restart"]').click();
      const chip = $('.status-bar .usage-limits-chip');
      await chip.waitForDisplayed();
      assert.equal((await measure()).icon, true);
      await chip.click();
      const menu = $('.usage-limits-menu');
      await menu.waitForDisplayed();
      assert.match(await menu.getText(), /97%[^]*88%/);
      await chip.click();
      await menu.waitForExist({ reverse: true });
      // Where the bar is tightest, nothing in it runs out of room before the limits are away.
      await resizeWindow(size.width, size.height);
      await $(`[data-thread="${codeMode}"] .thread-select`).click();
      await $('.status-bar .status-code-mode').waitForExist();
      await browser.execute(() => {
        document.documentElement.dataset.palette = 'sortie';
      });
      seen.length = 0;
      await sweep('ready', [720, 705, 700, 650, 630, 610, 590, 570, 564]);
      process.stdout.write(`Usage limits in the tightest bar: ${JSON.stringify(seen)}\n`);
      assert.deepEqual(
        seen.slice(0, 2).map(({ away }) => away),
        [false, false],
      );
      assert.deepEqual(
        seen.filter(
          ({ away, covered, displaced }) => covered.length || (!away && displaced.length),
        ),
        [],
      );
    } finally {
      await browser.execute((palette) => {
        if (palette) document.documentElement.dataset.palette = palette;
        else delete document.documentElement.dataset.palette;
      }, palette);
      await resizeWindow(size.width, size.height);
      const cancel = $('.status-bar button[aria-label="Cancel restart"]');
      if (await cancel.isExisting()) await cancel.click();
      await browser.execute(() => {
        window.fetch = window.__limitsTest;
        delete window.__limitsTest;
      });
      await emit('river-pilot-update', { ...available, available: null, phase: 'idle' });
      await emit('river-pilot-chatgpt', null);
    }
  });

  it('says Update failed in the status bar when a background check failed, retries in the dialog, and stays dismissed until a check succeeds', async () => {
    const failure = () => $('.status-bar .update-failed');
    const failed = {
      ...available,
      available: null,
      phase: 'idle',
      error: 'Reading the release channel failed: offline',
      failed: 'check',
    };
    await emit('river-pilot-update', failed);
    await failure().waitForDisplayed();
    assert.equal(await failure().getText(), 'Update failed');
    assert.equal(
      await failure().getAttribute('title'),
      'Update check failed: Reading the release channel failed: offline',
    );
    await failure().click();
    await $('.update-dialog').waitForDisplayed();
    assert.match(await $('.update-dialog').getText(), /Update check failed\./);
    assert.equal(
      await $('.update-dialog [role="alert"]').getText(),
      'Reading the release channel failed: offline',
    );
    // The test instance's host refuses the check Retry asks for, and the
    // dialog says why.
    await $('.update-dialog').$('button=Retry').click();
    await browser.waitUntil(async () =>
      (await $('.update-dialog [role="alert"]').getText()).includes('disabled in test'),
    );
    await $('.update-dialog').$('button=Close').click();
    await $('.update-dialog').waitForExist({ reverse: true });
    await $('.status-bar [aria-label="Dismiss update failure"]').click();
    await failure().waitForExist({ reverse: true });
    await emit('river-pilot-update', { ...failed, phase: 'checking', error: null, failed: null });
    await emit('river-pilot-update', failed);
    await $('.status-bar').waitForDisplayed();
    assert.equal(await failure().isExisting(), false);
    // A check the window sees run and succeed ends the failure.
    await emit('river-pilot-update', { ...failed, phase: 'checking', error: null, failed: null });
    await emit('river-pilot-update', { ...failed, error: null, failed: null });
    await emit('river-pilot-update', { ...failed, phase: 'checking', error: null, failed: null });
    await emit('river-pilot-update', failed);
    await failure().waitForDisplayed();
    await emit('river-pilot-update', { ...failed, error: null, failed: null });
    await failure().waitForExist({ reverse: true });
  });

  it('says when the channel is behind this build, and goes back only once the user confirms', async () => {
    const dialog = () => $('.update-dialog');
    // A fresh window: the scenarios before left the test host's refusal.
    await browser.refresh();
    await $('.status-bar [aria-label="Update channel"]').waitForDisplayed();
    // A main build, with the release channel selected and its build older.
    await emit('river-pilot-update', {
      ...available,
      currentBuildId: '261125-eb355e68',
      installedChannel: 'main',
      phase: 'idle',
      available: null,
      behind: { buildId: '261120-5afec96b' },
    });
    const badge = () => $('.status-bar [aria-label="Update channel"]');
    await badge().waitForDisplayed();
    await badge().click();
    await dialog().waitForDisplayed();
    await browser.waitUntil(async () =>
      (await dialog().getText()).includes(
        "The Release channel's newest build, 261120-5afec96b, is older than this one.",
      ),
    );
    await dialog().$('button=Go back to 261120-5afec96b…').click();
    assert.equal(
      await dialog().$('.update-back-confirm').getText(),
      'This goes back to 261120-5afec96b, an older build than the 261125-eb355e68 you run. River Pilot downloads it now and switches to it only when you choose Restart.',
    );
    await dialog().$('button=Cancel').click();
    await dialog().$('button=Go back to 261120-5afec96b…').waitForDisplayed();
    await dialog().$('button=Go back to 261120-5afec96b…').click();
    // The test instance's host refuses to stage it, and the dialog says why.
    await dialog().$('button=Go back to 261120-5afec96b').click();
    await browser.waitUntil(async () =>
      (await dialog().$('[role="alert"]').getText()).includes('disabled in test'),
    );
    await dialog().$('button=Close').click();
    await dialog().waitForExist({ reverse: true });
  });
});
