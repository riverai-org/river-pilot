import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { before, describe, it } from 'mocha';
import { seedChiefTranscript } from './transcript-fixture.mjs';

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

const READS = ['transcript_page', 'transcript_range'];

/** Starts counting the window's transcript reads afresh: `turns` pulls, item pages and ranges. */
const countReads = () =>
  browser.execute(() => {
    window.__riverPilotInvokes = [];
  });

/** The transcript reads of thread `threadId` since `countReads`. */
const reads = (threadId) =>
  browser.execute(
    (threadId, kinds) =>
      (window.__riverPilotInvokes ?? [])
        .filter(
          ({ command, args }) =>
            (command === 'pull' && args?.call === 'turns' && args.args?.threadId === threadId) ||
            (kinds.includes(command) && args?.threadId === threadId),
        )
        .map(({ command }) => command),
    threadId,
    READS,
  );

/** How the pane is filled: whether the rows overflow it and the first row starts above its top. */
const fillState = () =>
  browser.execute(() => {
    const viewport = document.querySelector('.messages');
    const first = viewport.querySelector('.messages-content [data-item-id]');
    return {
      loaded: viewport.dataset.historyLoaded === 'true',
      scrollHeight: viewport.scrollHeight,
      clientHeight: viewport.clientHeight,
      firstTop: first ? first.getBoundingClientRect().top : null,
      viewportTop: viewport.getBoundingClientRect().top,
    };
  });

const filled = (state) =>
  state.loaded &&
  state.scrollHeight > state.clientHeight &&
  state.firstTop !== null &&
  state.firstTop <= state.viewportTop;

async function openThread(id) {
  const row = $(`.thread-row[data-thread="${id}"] .thread-select`);
  await row.waitForEnabled({ timeout: 30_000 });
  await row.click();
  await $(`.thread-row.selected[data-thread="${id}"]`).waitForExist();
}

/** Waits until the window has run what it does after `count` frames: its effects among it. */
async function settleFrames(count = 4) {
  await browser.executeAsync((count, done) => {
    let left = count;
    const step = () => {
      if (--left <= 0) setTimeout(() => done(null));
      else window.requestAnimationFrame(step);
    };
    window.requestAnimationFrame(step);
  }, count);
}

async function resize(width, height) {
  await browser.setWindowSize(width, height);
  await browser.waitUntil(
    () =>
      browser.execute(
        (width, height) =>
          Math.abs(window.outerWidth - width) < 40 && Math.abs(window.outerHeight - height) < 120,
        width,
        height,
      ),
    { timeoutMsg: `the window never took the size ${width}×${height}` },
  );
}

const SIZES = [
  { name: 'a laptop', width: 1440, height: 900 },
  { name: 'a vertical monitor', width: 1080, height: 3840 },
  { name: 'an ultra-wide monitor', width: 3440, height: 1440 },
];

describe('Transcript fill', () => {
  const chiefs = new Map();
  let other;

  before(async () => {
    await $('.status-bar').waitForExist();
    other = randomUUID();
    await invoke('workflow', {
      threadId: other,
      operation: 'create',
      input: { title: 'Fill other', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    for (const [index, size] of SIZES.entries()) {
      const id = randomUUID();
      chiefs.set(size.name, id);
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title: `Fill chief ${index}`, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
      seedChiefTranscript(id, `chief${index}`);
    }
    await $(`.thread-row[data-thread="${other}"]`).waitForExist({ timeout: 30_000 });
  });

  for (const size of SIZES) {
    it(`fills ${size.name} with a coordinator's rows on open, loads a turn on expand, and keeps it across a switch`, async () => {
      const chief = chiefs.get(size.name);
      await resize(size.width, size.height);
      await openThread(other);
      await $('.messages[data-history-loaded="true"]').waitForExist();
      await countReads();

      await openThread(chief);
      await browser.waitUntil(async () => (await fillState()).loaded, {
        timeoutMsg: 'the transcript never loaded',
      });
      // No wheel, scroll or key reached the pane: loading alone filled it.
      const opened = await fillState();
      assert.ok(filled(opened), `the rows did not fill the pane: ${JSON.stringify(opened)}`);
      const openReads = await reads(chief);
      assert.ok(openReads.includes('pull'), `opening read no rows: ${JSON.stringify(openReads)}`);
      assert.equal(
        openReads.filter((read) => read === 'transcript_range').length,
        0,
        `opening read a range of items: ${JSON.stringify(openReads)}`,
      );

      const before = (await reads(chief)).length;
      await browser.execute(() => {
        const spans = document.querySelectorAll('.messages .collapsed-updates:not([open])');
        spans[spans.length - 1].querySelector(':scope > summary').click();
      });
      await browser
        .waitUntil(
          () =>
            browser.execute(
              () =>
                document.querySelector(
                  '.messages .collapsed-updates[open] .work-content > :not([role="status"])',
                ) !== null,
            ),
          { timeout: 10_000, timeoutMsg: 'the opened turn never showed its items' },
        )
        .catch(async (error) => {
          const debug = await browser.execute(() => ({
            open: document
              .querySelector('.messages .collapsed-updates[open]')
              ?.outerHTML.slice(0, 3000),
            reads: window.__riverPilotInvokes?.map(({ command }) => command),
          }));
          throw new Error(`${error.message}: ${JSON.stringify(debug)}`);
        });
      const expandReads = (await reads(chief)).slice(before);
      assert.deepEqual(
        expandReads,
        ['transcript_range'],
        `opening a turn should read its items once: ${JSON.stringify(expandReads)} ${JSON.stringify(openReads)}`,
      );

      const shown = await browser.execute(() =>
        [
          ...document.querySelectorAll(
            '.messages-content > [data-item-id], .messages-content article[data-item-id]',
          ),
        ]
          .map((row) => row.dataset.itemId)
          .slice(-12),
      );
      await openThread(other);
      await $('.messages[data-history-loaded="true"]').waitForExist();
      await countReads();
      const back = await browser.executeAsync((chief, done) => {
        document.querySelector(`.thread-row[data-thread="${chief}"] .thread-select`).click();
        window.requestAnimationFrame(() => {
          const viewport = document.querySelector('.messages');
          done({
            loaded: viewport.dataset.historyLoaded === 'true',
            ids: [
              ...document.querySelectorAll(
                '.messages-content > [data-item-id], .messages-content article[data-item-id]',
              ),
            ]
              .map((row) => row.dataset.itemId)
              .slice(-12),
          });
        });
      }, chief);
      assert.equal(back.loaded, true, 'coming back showed a loading transcript');
      assert.deepEqual(back.ids, shown, 'coming back showed other rows');
      await settleFrames();
      assert.deepEqual(await reads(chief), [], 'coming back read the transcript again');

      if (size.height < 2000) {
        await resize(1080, 3840);
        await browser.waitUntil(async () => filled(await fillState()), {
          timeoutMsg: 'the taller pane was never filled',
        });
        await resize(size.width, size.height);
      }
    });
  }
});
