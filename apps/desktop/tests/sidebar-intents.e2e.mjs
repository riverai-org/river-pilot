import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.value;
}

const control = (name) => join(process.env.RIVER_PILOT_TEST_LINK_CONTROL, name);
const linkControl = (name, value) => writeFileSync(control(name), value);
const row = (id) => `.thread-row[data-thread="${id}"]`;
const snapshot = () => invoke('snapshot');

async function unusedThread(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`button[aria-label="Close ${title}"]`).waitForExist({ timeout: 30_000 });
  return id;
}

/** Clicks the row's Close button, which shows only on hover. */
const close = (title) =>
  browser.execute(
    (label) => document.querySelector(`button[aria-label="${label}"]`).click(),
    `Close ${title}`,
  );

/** Records, on every page change, whether `id`'s row shows and whether an error is reported. */
function sample(id) {
  return browser.execute((selector) => {
    window.__sidebar = [];
    const record = () =>
      window.__sidebar.push({
        shown: Boolean(document.querySelector(selector)),
        reported: Boolean(document.querySelector('.status-reported')),
      });
    record();
    window.__sidebarObserver = new window.MutationObserver(record);
    window.__sidebarObserver.observe(document.body, {
      subtree: true,
      childList: true,
      characterData: true,
      attributes: true,
    });
  }, row(id));
}

const samples = () =>
  browser.execute(() => {
    window.__sidebarObserver.disconnect();
    return window.__sidebar;
  });

/** Consecutive equal values collapsed: what the user saw, in order. */
const seen = (values) =>
  values.filter((value, index) => index === 0 || value !== values[index - 1]);

const gone = async (id) => !(await snapshot()).threads.some((t) => t.id === id);

describe('Closing a thread over a slow link', () => {
  it('hides the row on click while its host holds the close', async () => {
    const id = await unusedThread('Held');
    await sample(id);
    linkControl('stall-control', '');
    try {
      await close('Held');
      await browser.pause(1_500);
      assert.equal(await $(row(id)).isExisting(), false, 'hidden while no answer has come');
    } finally {
      rmSync(control('stall-control'), { force: true });
    }
    await browser.waitUntil(() => gone(id), { timeout: 15_000, timeoutMsg: 'never closed' });
    const frames = await samples();
    assert.deepEqual(seen(frames.map((frame) => frame.shown)), [true, false], 'never back');
  });

  it('closes a thread whose close a 3 s control blackhole swallowed, with no error', async () => {
    const id = await unusedThread('Blackhole');
    await sample(id);
    linkControl('blackhole-control', '');
    await close('Blackhole');
    await browser.pause(300);
    const hiddenAtOnce = !(await $(row(id)).isExisting());
    await browser.pause(2_700);
    rmSync(control('blackhole-control'), { force: true });
    await browser.waitUntil(() => gone(id), {
      timeout: 45_000,
      timeoutMsg: 'the swallowed close was never sent again',
    });
    const frames = await samples();
    assert.deepEqual(
      {
        hiddenAtOnce,
        shown: seen(frames.map((frame) => frame.shown)),
        reported: frames.some((frame) => frame.reported),
      },
      { hiddenAtOnce: true, shown: [true, false], reported: false },
      'hidden from the click on, with no error shown',
    );
  });
});

function sampleRows() {
  return browser.execute(() => {
    window.__rows = [];
    const record = () =>
      window.__rows.push({
        rows: [...document.querySelectorAll('.thread-row[data-thread]')].map((element) => [
          element.dataset.thread,
          element.closest('.thread-list')?.dataset.placement ?? '',
          element.classList.contains('selected'),
          element.hasAttribute('data-unconfirmed'),
        ]),
        reported: Boolean(document.querySelector('.status-reported')),
      });
    record();
    window.__rowsObserver = new window.MutationObserver(record);
    window.__rowsObserver.observe(document.body, {
      subtree: true,
      childList: true,
      characterData: true,
      attributes: true,
    });
  });
}

async function seenOf(id) {
  const frames = await browser.execute(() => {
    window.__rowsObserver.disconnect();
    return window.__rows;
  });
  const slot = ({ rows }) => {
    const mine = rows.find(([rowId]) => rowId === id);
    if (!mine) return 'absent';
    const index = rows.filter(([, placement]) => placement === mine[1]).indexOf(mine);
    return `${mine[1]}#${index}`;
  };
  const selected = ({ rows }) => rows.some(([rowId, , chosen]) => rowId === id && chosen);
  return {
    slots: seen(frames.map(slot)),
    selected: seen(frames.map(selected)),
    unconfirmed: frames.some(({ rows }) => rows.some(([rowId, , , mark]) => rowId === id && mark)),
    reported: frames.some((frame) => frame.reported),
  };
}

const createdSince = async (before) =>
  (await snapshot().catch(() => ({ threads: [] }))).threads.filter((t) => !before.has(t.id));

async function hostRowArrived(id) {
  await browser.waitUntil(async () => (await createdSince(new Set())).some((t) => t.id === id), {
    timeout: 30_000,
    timeoutMsg: 'the host never made the thread',
  });
  await invoke('act', { action: { action: 'set_title', id, title: 'Host row' } });
  await browser.waitUntil(
    () =>
      browser.execute(
        (selector) => document.querySelector(selector)?.textContent === 'Host row',
        `${row(id)} .thread-label strong`,
      ),
    { timeout: 60_000, timeoutMsg: "the host's row never arrived" },
  );
}

async function clickNew(before) {
  await $('button.new-thread').click();
  let id;
  await browser.waitUntil(
    async () =>
      (id = await browser.execute(
        (known) =>
          [...document.querySelectorAll('.thread-row[data-thread]')]
            .map((element) => element.dataset.thread)
            .find((thread) => !known.includes(thread)),
        [...before],
      )),
    { timeout: 1_000, timeoutMsg: 'no new row on the click' },
  );
  return id;
}

describe('Creating a thread over a slow link', () => {
  it("keeps the new row in its slot while the host's rows are 3 s behind", async () => {
    const neighbour = await unusedThread('Neighbour');
    const before = new Set((await snapshot()).threads.map((t) => t.id));
    await sampleRows();
    linkControl('delay-data-ms', '3000');
    let id;
    try {
      await invoke('act', { action: { action: 'set_title', id: neighbour, title: 'Renamed' } });
      await browser.pause(1_000);
      id = await clickNew(before);
      await hostRowArrived(id);
    } finally {
      rmSync(control('delay-data-ms'), { force: true });
    }
    assert.deepEqual(
      (await createdSince(before)).map((t) => t.id),
      [id],
      'exactly one thread on the host',
    );
    const shown = await seenOf(id);
    assert.equal(shown.slots.length, 2, `absent, then its final slot: ${shown.slots}`);
    assert.deepEqual(
      { first: shown.slots[0], selected: shown.selected, reported: shown.reported },
      { first: 'absent', selected: [false, true], reported: false },
      'shown from the click to the host row, selected once and never dropped, with no error',
    );
  });

  it('keeps a create a 3 s control blackhole swallowed in its slot, unconfirmed, and never sends it again', async () => {
    const before = new Set((await snapshot()).threads.map((t) => t.id));
    await sampleRows();
    linkControl('blackhole-control', '');
    let id;
    try {
      id = await clickNew(before);
      await browser.pause(3_000);
    } finally {
      rmSync(control('blackhole-control'), { force: true });
    }
    await $(`${row(id)}[data-unconfirmed]`).waitForExist({ timeout: 45_000 });
    await browser.pause(3_000);
    const shown = await seenOf(id);
    assert.deepEqual(
      {
        slots: [shown.slots[0], shown.slots.length],
        unconfirmed: shown.unconfirmed,
        reported: shown.reported,
        onHost: (await createdSince(before)).length,
      },
      { slots: ['absent', 2], unconfirmed: true, reported: false, onHost: 0 },
      `one slot from the click, marked unconfirmed, no error, nothing re-sent: ${shown.slots}`,
    );
  });
});
