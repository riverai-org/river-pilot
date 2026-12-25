import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { hostRows } from './host-rows.mjs';
import { setTheme, settleAnimations } from './theme.mjs';
import { readTranscript } from './transcript.mjs';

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
  if (response.error) throw new Error(`invoke ${command}: ${response.error}`);
  return response.result;
}

const peerLink = async () =>
  (await invoke('backend', { method: 'hosts', params: {} })).hosts.find(
    (link) => link.name === 'peer',
  );
const thread = async (id) => (await invoke('snapshot')).threads.find((entry) => entry.id === id);
const settled = (id) =>
  browser.waitUntil(
    async () => {
      const current = await thread(id);
      return current?.status === 'idle' && !current.runningTools?.length;
    },
    { timeout: 30_000, timeoutMsg: `thread ${id} never went idle` },
  );
const lastSummary = () =>
  browser.execute(() => {
    const row = [...document.querySelectorAll('.collapsed-updates')].at(-1);
    return {
      text: row?.querySelector(':scope > summary')?.textContent ?? '',
      active: row?.dataset.active !== undefined,
      missed: document.querySelector('[data-scroll-items~="missed-end"]') !== null,
    };
  });

async function shot(name) {
  if (!process.env.RIVER_PILOT_TEST_RESULTS) return;
  // The first-run offer of a Chief of Staff would cover the sidebar.
  const later = await $('button=Not now');
  if (await later.isExisting()) await later.click();
  for (const theme of ['light', 'dark']) {
    await setTheme(theme);
    await settleAnimations();
    await browser.saveScreenshot(
      join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}-${theme}.png`),
    );
  }
  await setTheme('light');
}

/** Opens `id` and waits for its newest work, started by a peer event, to show. */
async function open(id) {
  await $(`[data-thread="${id}"] .thread-select`).click();
  await browser.waitUntil(async () => /^2 events\b/.test((await lastSummary()).text), {
    timeout: 20_000,
    timeoutMsg: `the peer event's work never showed: ${JSON.stringify(await lastSummary())}`,
  });
}

/**
 * Asserts the newest work says it finished, after giving a wrong "Working" a
 * moment to go. With `miss`, which gives the window a running copy of a call
 * whose end it never heard, the summary is read in the frame that shows that
 * copy: a later read of the page can drop it, so it is given again until seen.
 */
async function finished(name, miss) {
  let summary = await lastSummary();
  if (miss) {
    for (let attempt = 0; attempt < 5 && !summary.missed; attempt++) {
      await miss();
      await browser
        .waitUntil(async () => (summary = await lastSummary()).missed, {
          timeout: 5_000,
        })
        .catch(() => {});
    }
    assert.ok(summary.missed, 'the window never showed the call it missed the end of');
  } else {
    await browser
      .waitUntil(async () => !(summary = await lastSummary()).text.includes('Working'), {
        timeout: 5_000,
      })
      .catch(() => {});
  }
  await shot(name);
  assert.match(summary.text, /^2 events( · Worked for \S+)?$/, JSON.stringify(summary));
  assert.equal(summary.active, false);
}

/**
 * Starts `id` with a prompt, then lets a peer event from `sender` start a turn
 * that ends quietly: it thinks, and its reply says nothing.
 */
async function quietPeerTurn(id, sender) {
  await invoke('act', { action: { action: 'send', id, prompt: 'Keep watch over the rollout.' } });
  await settled(id);
  await invoke('workflow', {
    threadId: sender,
    operation: 'warp',
    input: { op: 'send', thread: id, text: 'quiet turn fixture: the check passed.' },
  });
  await browser.waitUntil(
    async () => {
      const items = await readTranscript(invoke, id);
      const peer = items.findIndex((item) => item.kind === 'peer');
      const replies = items.slice(peer).filter((item) => item.kind === 'assistant');
      return peer >= 0 && replies.length > 0 && replies.every((item) => item.state === 'complete');
    },
    { timeout: 30_000, timeoutMsg: 'the peer event never started a turn that ended' },
  );
  await settled(id);
  const items = await readTranscript(invoke, id);
  const after = items.slice(items.findIndex((item) => item.kind === 'peer'));
  assert.ok(
    after.every((item) => item.kind !== 'assistant' || !item.text.trim()),
    `the turn the peer event started said something: ${JSON.stringify(after)}`,
  );
}

describe('A quiet turn a peer event started', () => {
  it('shows as finished on this computer, with the window open and after reopening', async () => {
    const id = randomUUID();
    const sender = randomUUID();
    const cwd = process.env.RIVER_PILOT_TEST_WORKSPACE;
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Watch here', cwd },
    });
    await invoke('workflow', {
      threadId: sender,
      operation: 'create',
      input: { title: 'Sender', cwd },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await quietPeerTurn(id, sender);
    await open(id);
    await finished('quiet-turn-here');

    await browser.refresh();
    await $(`[data-thread="${id}"] .thread-select`).waitForExist({ timeout: 30_000 });
    await open(id);
    await finished('quiet-turn-here-reopened');
  });

  it('shows as finished on a linked computer though the window missed an older call ending', async () => {
    await browser.waitUntil(async () => (await peerLink())?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    const id = randomUUID();
    const sender = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Watch there', host: 'peer', model: 'gpt-5.5' },
    });
    await invoke('workflow', {
      threadId: sender,
      operation: 'create',
      input: { title: 'Sender there', host: 'peer', model: 'gpt-5.5' },
    });
    await $(`[data-thread="${id}"] .thread-select`).waitForExist();
    await $(`[data-thread="${id}"] .thread-select`).click();
    await quietPeerTurn(id, sender);
    // A background call after the prompt, whose end the window never heard, as when
    // the link was down as it ended: the window holds it as running.
    const [prompt, reply] = (await readTranscript(invoke, id)).filter(
      (item) => item.kind === 'user' || (item.kind === 'assistant' && item.text.trim()),
    );
    const miss = () =>
      invoke(
        'plugin:event|emit',
        hostRows({
          threadId: id,
          kind: 'item',
          item: {
            id: 'missed-end',
            threadId: id,
            kind: 'tool',
            state: 'running',
            text: '',
            at: prompt.at,
            seq: (prompt.seq + reply.seq) / 2,
            tool: { name: 'watch_pr', arguments: {} },
          },
        }),
      );
    await open(id);
    await finished('quiet-turn-linked', miss);
    // Left and opened again, the window keeps what it held.
    await $(`[data-thread="${sender}"] .thread-select`).click();
    await open(id);
    await finished('quiet-turn-linked-returned', miss);

    await browser.refresh();
    await $(`[data-thread="${id}"] .thread-select`).waitForExist({ timeout: 30_000 });
    await open(id);
    await finished('quiet-turn-linked-reopened');
  });
});
