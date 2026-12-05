import assert from 'node:assert/strict';
import { rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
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
  assert.equal(response.error, undefined, `invoke ${command}: ${response.error}`);
  return response.result;
}

const peerLink = join(process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL, 'blackhole');
const row = (id) => `.thread-row[data-thread="${id}"]`;
const activeRows = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.thread-list[data-placement="active"] .thread-row')].map(
      (element) => element.dataset.thread,
    ),
  );
const onHost = async (id) => (await invoke('snapshot')).threads.some((t) => t.id === id);

async function waitForPeer() {
  await browser.waitUntil(
    async () => {
      const { hosts } = await invoke('backend', { method: 'hosts', params: {} });
      const peer = hosts.find((link) => link.name === 'peer');
      return peer?.state === 'connected' && peer.synced === true;
    },
    { timeout: 60_000, timeoutMsg: 'the peer never came back connected and synced' },
  );
}

async function clickNew() {
  const before = await activeRows();
  await $('button.new-thread').click();
  let id;
  await browser.waitUntil(
    async () => (id = (await activeRows()).find((thread) => !before.includes(thread))),
    { timeout: 1_000, timeoutMsg: 'no new row on the click' },
  );
  return id;
}

/** Records the active rows, in order, on every page change. */
const sampleRows = () =>
  browser.execute(() => {
    const rows = () =>
      [...document.querySelectorAll('.thread-list[data-placement="active"] .thread-row')].map(
        (element) => element.dataset.thread,
      );
    window.__rows = [rows()];
    window.__rowsObserver = new window.MutationObserver(() => window.__rows.push(rows()));
    window.__rowsObserver.observe(document.body, { subtree: true, childList: true });
  });

/** The active rows of every page change since `sampleRows`. */
const sampled = () =>
  browser.execute(() => {
    window.__rowsObserver.disconnect();
    return window.__rows;
  });

/** `id`'s distinct slots across `frames`, in order: `absent` or its index. */
const slotsOf = (frames, id) =>
  seen(frames.map((rows) => (rows.includes(id) ? rows.indexOf(id) : 'absent')));

/** Consecutive equal values collapsed: what the user saw, in order. */
const seen = (values) =>
  values.filter((value, index) => index === 0 || value !== values[index - 1]);

/** Opens `id`'s row context menu and clicks its `label` item. */
async function menuItem(id, label) {
  await browser.execute((selector) => {
    const element = document.querySelector(selector);
    const rect = element.getBoundingClientRect();
    element.dispatchEvent(
      new MouseEvent('contextmenu', {
        bubbles: true,
        clientX: rect.left + 20,
        clientY: rect.top + 10,
      }),
    );
  }, row(id));
  const item = await $('.context-menu').$(`button=${label}`);
  await item.waitForDisplayed({ timeout: 5_000 });
  await item.click();
}

describe('A create lost on the peer link', () => {
  it('lands a later create in place, and Discard removes the lost row without moving anything else', async () => {
    await waitForPeer();
    await writeFile(peerLink, '');
    let lost;
    let later;
    try {
      lost = await clickNew();
      await $(`${row(lost)}[data-unconfirmed]`).waitForExist({ timeout: 60_000 });
      await invoke('backend', { method: 'set_default_host', params: { host: '' } });
      await sampleRows();
      later = await clickNew();
      await browser.waitUntil(() => onHost(later), {
        timeout: 30_000,
        timeoutMsg: 'the hub never made the later thread',
      });
      await invoke('act', { action: { action: 'set_title', id: later, title: 'Host row' } });
      await browser.waitUntil(
        () =>
          browser.execute(
            (selector) => document.querySelector(selector)?.textContent === 'Host row',
            `${row(later)} .thread-label strong`,
          ),
        { timeout: 30_000, timeoutMsg: "the later thread's host row never arrived" },
      );
      assert.ok(await $(row(lost)).isExisting(), 'the lost create stays until discarded');
      const landed = slotsOf(await browser.execute(() => window.__rows.slice()), later);
      assert.equal(landed.length, 2, `absent, then its final slot: ${landed}`);
      await menuItem(lost, 'Discard');
      await $(row(lost)).waitForExist({
        reverse: true,
        timeout: 5_000,
        timeoutMsg: 'Discard never removed the lost row',
      });
    } finally {
      await rm(peerLink, { force: true });
    }
    await waitForPeer();
    await browser.pause(1_000);
    const frames = await sampled();
    assert.equal(await $(row(lost)).isExisting(), false, 'the discarded row stays gone');
    assert.equal(await onHost(lost), false, 'the peer never made the lost thread');
    const slots = slotsOf(frames, later);
    assert.equal(slots.length, 2, `absent, then its final slot through the Discard: ${slots}`);
    const others = seen(
      frames
        .filter((rows) => rows.includes(later))
        .map((rows) => rows.filter((id) => id !== lost).join(',')),
    );
    assert.equal(
      others.length,
      1,
      `nothing else moves when the lost row goes: ${others.join(' | ')}`,
    );
  });
});
