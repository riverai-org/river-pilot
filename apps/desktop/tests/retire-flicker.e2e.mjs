import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, rm, writeFile } from 'node:fs/promises';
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

const control = process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL;
const root = process.env.RIVER_PILOT_TEST_ROOT;
const peerLog = join(process.env.RIVER_PILOT_TEST_RESULTS ?? root, 'peer-daemon.log');
const DATA_DELAY_MS = 450;
// Held one way only: a ping's round trip must stay under the 15 s after which the hub replaces
// a silent data connection, or the rows are lost with the connection that carried them.
const ROW_LAG = ['delay-data-down-ms', '12000'];
const hosts = () => invoke('backend', { method: 'hosts', params: {} });
const ownerRow = async (id) => (await invoke('snapshot')).threads.find((t) => t.id === id);
const row = (id) => `.thread-row[data-thread="${id}"]`;

async function contextMenu(id) {
  await $(row(id)).waitForDisplayed();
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
}

async function rename(id, title) {
  await contextMenu(id);
  await $('.context-menu').$('button=Rename…').click();
  const field = $(`${row(id)} .thread-label input[aria-label="Thread name"]`);
  await field.waitForDisplayed();
  await field.setValue(title);
  await browser.keys('Enter');
  await field.waitForExist({ reverse: true });
  await browser.waitUntil(
    async () => (await $(`${row(id)} .thread-label strong`).getText()) === title,
    { timeoutMsg: `the sidebar never showed ${title}` },
  );
}

async function retire(id) {
  await contextMenu(id);
  await $('[role="menuitem"]=Retire').click();
}

/** Records, on every page change, each of `ids`' title and whether it shows, and any toast. */
function sample(ids) {
  return browser.execute((selectors) => {
    window.__flicker = [];
    const record = () => {
      const toast = !!document.querySelector('.toast');
      window.__flicker.push(
        selectors.map((selector) => {
          const element = document.querySelector(
            `.thread-list:not([data-placement="retired"]) ${selector}`,
          );
          const title = element?.querySelector('.thread-label strong')?.textContent ?? null;
          const renaming = element?.querySelector('input[aria-label="Thread name"]');
          const warp = element?.closest('.warp')?.getAttribute('data-warp') ?? null;
          return { shown: !!element, title: renaming ? '(editing)' : title, toast, warp };
        }),
      );
    };
    record();
    window.__flickerObserver = new window.MutationObserver(record);
    window.__flickerObserver.observe(document.body, {
      subtree: true,
      childList: true,
      characterData: true,
      attributes: true,
    });
  }, ids.map(row));
}

const samples = () =>
  browser.execute(() => {
    window.__flickerObserver.disconnect();
    return window.__flicker;
  });

/** Drags row `from` onto the top of row `to`, as a pointer would. */
function dragOnto(from, to) {
  return browser.execute(
    (source, target) => {
      const start = document.querySelector(source).getBoundingClientRect();
      const end = document.querySelector(target).getBoundingClientRect();
      const [startY, endY] = [start.top + start.height / 2, end.top + 4];
      const pointer = (type, y, node) =>
        node.dispatchEvent(
          new PointerEvent(type, {
            bubbles: true,
            button: 0,
            clientX: start.left + 20,
            clientY: y,
            pointerId: 1,
          }),
        );
      pointer('pointerdown', startY, document.querySelector(`${source} .thread-select`));
      for (let step = 1; step <= 6; step++)
        pointer('pointermove', startY + ((endY - startY) * step) / 6, window);
      pointer('pointerup', endY, window);
    },
    row(from),
    row(to),
  );
}

/** Consecutive equal values collapsed: what the user saw, in order. */
const seen = (values) =>
  values.filter((value, index) => index === 0 || value !== values[index - 1]);

/** A row's titles, change by change; a frame without a title counts as one. */
const titles = (frames, index) =>
  seen(frames.map((frame) => frame[index].title).filter((title) => title !== '(editing)'));

/** Waits until the hub holds the owner's rows for `done`, then 2 s for any later repaint. */
async function settled(ids, done) {
  await browser.waitUntil(async () => done(...(await Promise.all(ids.map(ownerRow)))), {
    timeout: 45_000,
    timeoutMsg: "the owner's rows never reached the hub",
  });
  await new Promise((resolve) => setTimeout(resolve, 2_000));
}

/** Writes a hub-owned row every 100 ms, as a busy hub does, so the sidebar repaints. */
function repaintEvery100ms(local) {
  let running = true;
  const done = (async () => {
    for (let tick = 0; running; tick++) {
      await invoke('act', { action: { action: 'set_hold', id: local, hold: tick % 2 ? 'x' : '' } });
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
  })();
  return async () => {
    running = false;
    await done;
  };
}

describe('Edits to a peer thread while its rows lag the answer', () => {
  const renamed = randomUUID();
  const retired = randomUUID();
  const lagged = randomUUID();
  const dropped = randomUUID();
  const [anchor, mover] = [randomUUID(), randomUUID()];
  const local = randomUUID();

  async function usedPeerThread(id, title) {
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title, host: 'peer', model: 'gpt-5.5' },
    });
    await $(`${row(id)} .thread-select`).click();
    const replies = (await $$('.message.assistant')).length;
    await $('[aria-label="Message"]').setValue('hello');
    await $('button[aria-label="Send"]').click();
    await browser.waitUntil(async () => (await $$('.message.assistant')).length > replies, {
      timeout: 30_000,
      timeoutMsg: `the peer never answered in ${title}`,
    });
    await browser.waitUntil(async () => (await ownerRow(id))?.status === 'idle', {
      timeout: 30_000,
      timeoutMsg: `${title} never went idle on the peer`,
    });
  }

  it('sets up two used peer threads and a hub thread', async () => {
    await browser.waitUntil(async () => (await hosts()).hosts[0]?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    await invoke('workflow', {
      threadId: local,
      operation: 'create',
      input: { title: 'Hub thread', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE, model: 'gpt-5.5' },
    });
    await usedPeerThread(renamed, 'Flicker A');
    await usedPeerThread(retired, 'Flicker retire');
    await usedPeerThread(lagged, 'Lagged retire');
    await usedPeerThread(dropped, 'Dropped delegate');
    const peerThread = (id, title) =>
      invoke('workflow', { threadId: id, operation: 'create', input: { title, host: 'peer' } });
    await peerThread(anchor, 'Warp anchor');
    await peerThread(mover, 'Mover');
    await $(`${row(local)} .thread-select`).click();
  });

  it('renames A to B to A and retires, each shown once and never undone', async () => {
    await writeFile(join(control, 'delay-data-ms'), String(DATA_DELAY_MS));
    const stop = repaintEvery100ms(local);

    await sample([renamed]);
    await rename(renamed, 'Flicker B');
    await rename(renamed, 'Flicker A');
    await new Promise((resolve) => setTimeout(resolve, 2 * DATA_DELAY_MS + 2_000));
    const renames = titles(await samples(), 0);

    await sample([retired]);
    await retire(retired);
    await browser.waitUntil(async () => (await ownerRow(retired))?.placement === 'retired', {
      timeout: 15_000,
      timeoutMsg: "the owner's retired row never reached the hub",
    });
    await new Promise((resolve) => setTimeout(resolve, 2_000));
    const shown = (await samples()).map(([frame]) => frame.shown);

    await stop();
    await rm(join(control, 'delay-data-ms'), { force: true });
    assert.deepEqual(
      { renamed: renames, retired: seen(shown), ownerTitle: (await ownerRow(renamed)).title },
      {
        renamed: ['Flicker A', 'Flicker B', 'Flicker A'],
        retired: [true, false],
        ownerTitle: 'Flicker A',
      },
      'what the sidebar showed, change by change, and what the owner holds',
    );
  });

  it('holds a rename and a retire while their rows arrive 12 s after the answers', async () => {
    await writeFile(join(control, ROW_LAG[0]), ROW_LAG[1]);
    const stop = repaintEvery100ms(local);
    await sample([renamed, lagged]);
    await rename(renamed, 'Lagged rename');
    await retire(lagged);
    const landed = (named, gone) =>
      named?.title === 'Lagged rename' && gone?.placement === 'retired';
    await settled([renamed, lagged], landed);
    const frames = await samples();
    await stop();
    await rm(join(control, ROW_LAG[0]), { force: true });
    assert.deepEqual(
      { renamed: titles(frames, 0), retired: seen(frames.map(([, gone]) => gone.shown)) },
      { renamed: ['Flicker A', 'Lagged rename'], retired: [true, false] },
      'each edit shows on click and is never undone while its row lags',
    );
  });

  it('sends an edit again that the owner refused as a repeat after a 3 s drop', async () => {
    const stop = repaintEvery100ms(local);
    const logged = (await readFile(peerLog, 'utf8')).length;
    await sample([renamed, dropped]);
    await writeFile(join(control, 'blackhole-control'), '');
    await rename(renamed, 'Dropped rename');
    // Not `Request::replay_safe`: the owner refuses the hub's repeat as one that may have run.
    await contextMenu(dropped);
    await $('[role="menuitem"]=Acts for me').click();
    await new Promise((resolve) => setTimeout(resolve, 3_000));
    await rm(join(control, 'blackhole-control'), { force: true });
    const landed = (named, acting) =>
      named?.title === 'Dropped rename' && acting?.delegate === true;
    await settled([renamed, dropped], landed);
    const frames = await samples();
    await stop();
    const log = (await readFile(peerLog, 'utf8')).slice(logged);
    assert.ok(log.includes('a repeated call may have run already'), 'the owner refused a repeat');
    assert.deepEqual(
      { renamed: titles(frames, 0), toast: frames.some(([frame]) => frame.toast) },
      { renamed: ['Lagged rename', 'Dropped rename'], toast: false },
      'neither edit was undone or shown refused',
    );
  });

  it("holds a peer thread's move into a warp while an older owner row lags", async () => {
    const warp = await invoke('act', {
      action: { action: 'create_warp', name: 'Lag warp', threads: [] },
    });
    // The owner learns the warp on the data lane, after an earlier case slowed it, and refuses
    // an assignment to a warp it has not seen yet: assign until it has.
    const assign = { action: 'assign_warp', id: anchor, warp: warp.id };
    await browser.waitUntil(
      async () => {
        await invoke('act', { action: assign }).catch(() => {});
        return (await ownerRow(anchor))?.warp === warp.id;
      },
      { interval: 500, timeout: 30_000, timeoutMsg: 'the anchor never joined the warp' },
    );
    await writeFile(join(control, ROW_LAG[0]), ROW_LAG[1]);
    const stop = repaintEvery100ms(local);
    // The owner's row for this hold still has no warp. It reaches the hub after the move's
    // answer, and 3 s before the owner's row for the move, so each renders on its own.
    await invoke('act', { action: { action: 'set_hold', id: mover, hold: 'lagging' } });
    await new Promise((resolve) => setTimeout(resolve, 3_000));
    await sample([mover]);
    await dragOnto(mover, anchor);
    await settled([mover], (moved) => moved?.warp === warp.id && moved?.hold === 'lagging');
    const frames = await samples();
    await stop();
    await rm(join(control, ROW_LAG[0]), { force: true });
    assert.deepEqual(
      seen(frames.map(([frame]) => frame.warp)),
      [null, warp.id],
      'the move shows on drop and is never undone',
    );
  });

  it('says a rename is not confirmed yet after 30 s, until its row arrives', async () => {
    // Holds every data byte, heartbeats too: the hub replaces the silent connection, and the
    // row arrives on a new one once the delay is gone.
    await writeFile(join(control, 'delay-data-ms'), '60000');
    await sample([renamed]);
    await rename(renamed, 'Slow rename');
    const look = () =>
      browser.execute((selector) => {
        const title = document.querySelector(`${selector} .thread-label strong`);
        const style = window.getComputedStyle(title);
        return { opacity: style.opacity, color: style.color };
      }, row(renamed));
    const before = await look();
    const cue = $(`${row(renamed)}[data-unconfirmed]`);
    await cue.waitForExist({ timeout: 40_000, timeoutMsg: 'the row never showed the cue' });
    const tooltip = await $(`#thread-tooltip-${renamed}`).getHTML();
    assert.ok(tooltip.includes('Not confirmed yet'), 'the row describes the cue');
    assert.deepEqual(await look(), before, 'the row itself looks the same');
    await rm(join(control, 'delay-data-ms'), { force: true });
    await browser.waitUntil(async () => (await ownerRow(renamed))?.title === 'Slow rename', {
      interval: 50,
      timeout: 45_000,
      timeoutMsg: "the rename's row never reached the hub",
    });
    const cleared = { reverse: true, timeout: 1_000, timeoutMsg: 'the cue outlived the row' };
    await cue.waitForExist(cleared);
    const frames = await samples();
    assert.deepEqual(titles(frames, 0), ['Dropped rename', 'Slow rename'], 'never undone');
  });
});
