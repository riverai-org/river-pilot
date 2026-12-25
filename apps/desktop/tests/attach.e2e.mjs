import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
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

const attachState = () => invoke('backend', { method: 'attach', params: {} });
const message = () => $('[aria-label="Message"]');
const chip = () => $('.host-chip');
const control = process.env.RIVER_PILOT_TEST_LINK_CONTROL;

/** Whether an element matching `selector` that contains `text` is on screen. */
const shown = (selector, text) =>
  browser.execute(
    (selector, text) =>
      [...document.querySelectorAll(selector)].some(
        (element) => element.textContent.includes(text) && element.getClientRects().length > 0,
      ),
    selector,
    text,
  );

const threadStatus = async (id) =>
  (await invoke('snapshot')).threads.find((thread) => thread.id === id)?.status;

async function waitForAttach(state, timeout = 30_000) {
  await browser.waitUntil(async () => (await attachState()).state === state, {
    timeout,
    timeoutMsg: `the session never became ${state}: ${JSON.stringify(await attachState())}`,
  });
}

async function send(text) {
  await message().setValue(text);
  const button = await $('button[aria-label="Send"]');
  await button.waitForEnabled();
  const count = (await $$('.message.user')).length;
  await button.click();
  await browser.waitUntil(
    async () => (await message().getValue()) === '' && (await $$('.message.user')).length > count,
    { timeoutMsg: 'Sent message did not appear in the transcript' },
  );
}

/** Nothing in the conversation pane may appear, vanish, or move during a link fault. */
async function startMutationWatch() {
  /* global MutationObserver */
  await browser.execute(() => {
    const main = document.querySelector('main.conversation');
    const sidebar = document.querySelector('.thread-list, .sidebar') ?? document.body;
    window.__riverPilotMutations = [];
    const observer = new MutationObserver((records) => {
      for (const record of records) {
        // Streaming text updates inside an assistant message are expected.
        if (record.target.closest?.('.message.assistant, .message.reasoning')) continue;
        if (record.type === 'characterData') continue;
        const added = [...record.addedNodes].filter((node) => node.nodeType === 1);
        const removed = [...record.removedNodes].filter((node) => node.nodeType === 1);
        if (!added.length && !removed.length && record.type !== 'attributes') continue;
        window.__riverPilotMutations.push({
          type: record.type,
          target: record.target.className ?? record.target.nodeName,
          added: added.map((node) => node.className || node.nodeName),
          removed: removed.map((node) => node.className || node.nodeName),
        });
      }
    });
    observer.observe(main, { childList: true, subtree: true, attributes: true });
    observer.observe(sidebar, { childList: true, subtree: true });
    window.__riverPilotMutationObserver = observer;
    window.__riverPilotScrollTop = sidebar.scrollTop;
  });
}

async function stopMutationWatch() {
  return browser.execute(() => {
    window.__riverPilotMutationObserver?.disconnect();
    return window.__riverPilotMutations ?? [];
  });
}

describe('attached to a local river-pilot-daemon', () => {
  const id = randomUUID();

  it('drives the daemon through the ordinary interface and names the host in the status bar', async () => {
    await waitForAttach('connected');
    await chip().waitForExist();
    const { name } = (await invoke('backend', { method: 'hosts', params: {} })).self;
    await browser.waitUntil(async () => (await chip().getText()) === name, {
      timeout: 15_000,
      timeoutMsg: `the chip never named this machine: ${await chip().getText()}`,
    });
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: {
        title: 'Attached thread',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
        model: 'gpt-5.5',
      },
    });
    await $(`[data-thread="${id}"]`).waitForDisplayed();
    await $(`[data-thread="${id}"] .thread-select`).click();
    await send('hello from the attached client');
    await browser.waitUntil(async () => (await $$('.message.assistant')).length > 0, {
      timeout: 30_000,
      timeoutMsg: 'the daemon never answered through the session',
    });
    assert.equal(await $('.attach-banner').isExisting(), false, 'no top banner while connected');
  });

  it('recovers from a half-open link by itself, with nothing but the chip changing', async () => {
    assert.ok(control, 'the scenario runner provides the link control directory');
    const before = await browser.execute(() => ({
      items: [...document.querySelectorAll('.message')].length,
      first: document.querySelector('.message')?.getAttribute('data-item') ?? null,
    }));
    await browser.execute(() => {
      const node = document.querySelector('.message');
      if (node) node.__identity = Symbol('kept');
    });
    await startMutationWatch();
    const started = Date.now();
    // Every byte vanishes, neither side sees a close: the shape of a laptop
    // waking up with its NAT mapping gone.
    await writeFile(join(control, 'blackhole'), '');
    await waitForAttach('reconnecting', 30_000);
    const noticed = Date.now() - started;
    assert.ok(noticed < 20_000, `the dead link took ${noticed} ms to notice`);
    // A call during the outage must fail fast with a link error, not hang.
    const call = Date.now();
    const failure = await browser
      .execute(async (threadId) => {
        try {
          await window.__TAURI_INTERNALS__.invoke('workflow', {
            threadId,
            operation: 'details',
            input: { view: 'full' },
          });
          return null;
        } catch (error) {
          return String(error);
        }
      }, randomUUID())
      .catch((error) => String(error));
    assert.ok(Date.now() - call < 12_000, 'a call during the outage must respect its bound');
    assert.match(
      failure ?? '',
      /\[link\] /,
      'a call during the outage fails with a link error rather than hangs',
    );
    assert.equal(await $('.attach-banner').isExisting(), false, 'no banner during the outage');
    assert.equal(
      await $('[aria-label="Reported error"]').isExisting(),
      false,
      'no error banner during the outage',
    );
    assert.equal(
      await $('main.conversation [role="status"]:not(.header-offline)').isExisting(),
      false,
      'no loading placeholder during the outage',
    );
    await browser.waitUntil(async () => /reconnecting/.test(await chip().getText()), {
      timeout: 10_000,
      timeoutMsg: `the chip did not say reconnecting: ${await chip().getText()}`,
    });
    await rm(join(control, 'blackhole'));
    await waitForAttach('connected', 30_000);
    await browser.waitUntil(async () => !/reconnecting|syncing/.test(await chip().getText()), {
      timeout: 15_000,
      timeoutMsg: `the chip stayed busy after reconnect: ${await chip().getText()}`,
    });
    await stopMutationWatch();
    const after = await browser.execute(() => ({
      items: [...document.querySelectorAll('.message')].length,
      kept: document.querySelector('.message')?.__identity !== undefined,
    }));
    assert.equal(after.items, before.items, 'the transcript kept its messages');
    const assistantsBefore = (await $$('.message.assistant')).length;
    await send('still here after the black hole?');
    await browser.waitUntil(
      async () => (await $$('.message.assistant')).length > assistantsBefore,
      { timeout: 30_000, timeoutMsg: 'the daemon never answered after the black hole' },
    );
  });

  it('reconnects at once on ⌘R and keeps the page in place', async () => {
    await writeFile(join(control, 'blackhole'), '');
    await startMutationWatch();
    // Subscribe before probing so a fast local `reconnecting -> connected` cycle
    // and data-lane `river-pilot-resync` cannot land between polls.
    await browser.executeAsync((done) => {
      const probe = { sawReconnecting: false, reconnected: false, resynced: false, unlisten: [] };
      window.__attachProbe = probe;
      Promise.all([
        window.__TAURI__.event.listen('river-pilot-attach', ({ payload }) => {
          if (payload?.state === 'reconnecting') {
            probe.sawReconnecting = true;
            probe.reconnected = false;
          } else if (probe.sawReconnecting && payload?.state === 'connected') {
            probe.reconnected = true;
          }
        }),
        window.__TAURI__.event.listen('river-pilot-resync', () => {
          probe.resynced = true;
        }),
      ]).then((unlisteners) => {
        probe.unlisten = unlisteners;
        done(null);
      });
    });
    try {
      const started = Date.now();
      // Do not wait for the pings to notice: probe while black-holed so both lanes'
      // proxies latch dead, then clear the fault before PROBE_LIMIT (5 s) fires so the
      // first reconnect attempt succeeds immediately.
      await invoke('reconnect_now');
      await browser.pause(1_000);
      await rm(join(control, 'blackhole'));
      await browser.waitUntil(
        async () => {
          const probe = await browser.execute(() => ({
            reconnected: !!window.__attachProbe?.reconnected,
            resynced: !!window.__attachProbe?.resynced,
          }));
          if (!probe.reconnected || !probe.resynced) return false;
          const attach = await attachState();
          return attach.state === 'connected' && attach.data === 'up';
        },
        {
          timeout: 15_000,
          timeoutMsg: `reconnect_now never cycled through reconnecting to a live link: ${JSON.stringify(await attachState())}`,
        },
      );
      assert.ok(Date.now() - started < 10_000, 'a requested reconnect is immediate');
      await browser.waitUntil(async () => !/reconnecting|syncing/.test(await chip().getText()), {
        timeout: 15_000,
      });
      await stopMutationWatch();
      assert.ok((await $$('.message.user')).length >= 2, 'the transcript is still rendered');
    } finally {
      await rm(join(control, 'blackhole'), { force: true });
      await browser.execute(() => {
        for (const unlisten of window.__attachProbe?.unlisten ?? []) unlisten();
        delete window.__attachProbe;
      });
    }
  });

  it('shows only the chip while the daemon is away, reconciles a mid-turn restart, and re-enables Send before bulk history loads', async () => {
    const midTurnId = randomUUID();
    const coldIdleId = randomUUID();
    await invoke('workflow', {
      threadId: coldIdleId,
      operation: 'create',
      input: {
        title: 'Advisor after restart',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
        model: 'gpt-5.5',
      },
    });
    await invoke('act', {
      action: { action: 'send', id: coldIdleId, prompt: 'bad wifi fixture turns-1' },
    });
    await browser.waitUntil(async () => (await threadStatus(coldIdleId)) === 'idle', {
      timeout: 30_000,
      timeoutMsg: 'cold idle thread never finished initial turn',
    });

    await invoke('workflow', {
      threadId: midTurnId,
      operation: 'create',
      input: {
        title: 'Mid-turn restart',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
        model: 'gpt-5.5',
      },
    });
    await $(`[data-thread="${midTurnId}"] .thread-select`).click();
    await send('trace activity fixture');
    const gate = new globalThis.URL(
      '/test/gates/trace-activity',
      process.env.RIVER_PILOT_TEST_MODEL_URL,
    );
    await browser.waitUntil(async () => (await (await fetch(gate)).json()).waiting === true, {
      timeout: 15_000,
      timeoutMsg: 'mid-turn fixture never reached gate',
    });
    await $('button[aria-label="Stop"]').waitForDisplayed();

    const pid = Number(process.env.RIVER_PILOT_TEST_DAEMON_PID);
    assert.ok(pid > 0, 'the scenario runner starts the daemon');
    process.kill(pid, 'SIGTERM');
    await startMutationWatch();
    await waitForAttach('reconnecting');
    await browser.waitUntil(async () => /reconnecting/.test(await chip().getText()), {
      timeout: 10_000,
    });
    assert.equal(await $('.attach-banner').isExisting(), false);
    assert.equal(await $('.session-restore').isExisting(), false, 'a reconnect is not a restart');

    const daemon = spawn(process.env.RIVER_PILOT_TEST_BINARY, ['daemon', 'run'], {
      env: process.env,
      stdio: 'inherit',
      detached: true,
    });
    daemon.unref();
    try {
      await waitForAttach('connected');
      await browser.waitUntil(async () => !/reconnecting|syncing/.test(await chip().getText()), {
        timeout: 30_000,
        timeoutMsg: `the chip stayed busy after the daemon returned: ${await chip().getText()}`,
      });
      await stopMutationWatch();
      assert.equal(await $('.session-restore').isExisting(), false);

      // Release the resumed turn on the restarted daemon so it settles to `idle`.
      await browser.waitUntil(
        async () => {
          if ((await threadStatus(midTurnId)) === 'idle') return true;
          await fetch(gate, { method: 'POST' });
          return false;
        },
        { timeout: 30_000, timeoutMsg: 'restarted daemon never settled mid-turn thread to idle' },
      );
      await $('button[aria-label="Stop"]').waitForExist({ reverse: true, timeout: 15_000 });
      await send('still here after mid-turn restart?');

      // Switch to an uncached idle thread (`Advisor after restart`) while the data lane is held.
      // It paints from its turn rows, which the control lane carries, and Send must be enabled
      // from the daemon's turn state, never gated on the held items.
      // A turn can go idle before the background fold includes its reply, and the fold's
      // catch-up rides the data lane: wait for the reply in the rows before holding it.
      await browser.waitUntil(
        async () => {
          const page = await invoke('pull', { call: 'turns', args: { threadId: coldIdleId } });
          return page.entries.some(({ row }) =>
            row.body.entries.some((item) => item.kind === 'assistant' && item.state === 'complete'),
          );
        },
        { timeout: 30_000, timeoutMsg: "the cold thread's reply never reached its turns" },
      );
      await writeFile(join(control, 'stall-data'), '');
      try {
        await $(`[data-thread="${coldIdleId}"] .thread-select`).click();
        await browser.waitUntil(() => shown('.message.assistant', 'Reply to turns-1.'), {
          timeout: 30_000,
          timeoutMsg: 'the cold thread never painted from its rows while the data lane was held',
        });
        await message().setValue('bad wifi fixture turns-2');
        assert.equal(
          await $('button[aria-label="Send"]').isEnabled(),
          true,
          'Send must re-enable immediately after daemon restart even while bulk history is held',
        );
        await $('button[aria-label="Send"]').click();
        await browser.waitUntil(async () => (await message().getValue()) === '', {
          timeout: 10_000,
          timeoutMsg: 'composer did not clear after sending with bulk data held',
        });
      } finally {
        await rm(join(control, 'stall-data'), { force: true });
      }
      // The message sent with the data lane held reaches the restarted daemon, and its turn
      // runs to the end: the reply shows and the thread settles to idle.
      await browser.waitUntil(() => shown('.message.assistant', 'Reply to turns-2.'), {
        timeout: 30_000,
        timeoutMsg: 'the turn sent after the restart never replied',
      });
      await browser.waitUntil(async () => (await threadStatus(coldIdleId)) === 'idle', {
        timeout: 30_000,
        timeoutMsg: 'the turn sent after the restart never settled to idle',
      });
    } finally {
      daemon.kill('SIGTERM');
    }
  });
});
