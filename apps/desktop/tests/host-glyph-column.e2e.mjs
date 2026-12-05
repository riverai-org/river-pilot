import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme } from './theme.mjs';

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

const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });
const hosts = () => invoke('backend', { method: 'hosts', params: {} });
const shot = (name) =>
  process.env.RIVER_PILOT_TEST_RESULTS &&
  browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));

describe('The thread list host column', () => {
  it('puts every row’s host glyph in one rightmost column, with the PR icon to its left', async () => {
    await browser.waitUntil(async () => (await hosts()).hosts[0]?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    const rows = [
      { title: 'Remote with PR', host: 'peer', pr: 41 },
      { title: 'Remote, no PR', host: 'peer' },
      { title: 'Local with PR', pr: 42 },
      { title: 'Local, no PR' },
    ].map((row) => ({ ...row, id: randomUUID() }));
    for (const row of rows)
      await workflow(row.id, 'create', {
        title: row.title,
        model: 'gpt-5.5',
        ...(row.host ? { host: row.host } : { cwd: process.env.RIVER_PILOT_TEST_WORKSPACE }),
      });
    // Created from a peer thread, the warp lives on the peer and the hub holds a copy,
    // so threads of both hosts can join it.
    const warp = await workflow(rows[0].id, 'warp', { op: 'create', name: 'Mixed rows' });
    await browser.waitUntil(
      async () => (await invoke('snapshot')).warps.some((known) => known.id === warp.id),
      { timeout: 15_000, timeoutMsg: "the hub never received the peer's warp" },
    );
    for (const row of rows)
      await invoke('act', { action: { action: 'assign_warp', id: row.id, warp: warp.id } });
    for (const row of rows.filter((row) => row.pr))
      await workflow(row.id, 'attach_pr', { url: `https://github.com/river-pilot/repo/pull/${row.pr}` });

    for (const width of [260, 200]) {
      await browser.execute(
        (width) => window.localStorage.setItem('river-pilot-left', String(width)),
        width,
      );
      await browser.refresh();
      for (const row of rows)
        await $(`.thread-row[data-thread="${row.id}"] .host-glyph`).waitForDisplayed();
      for (const row of rows.filter((row) => row.pr))
        await $(`.thread-row[data-thread="${row.id}"] .thread-prs`).waitForDisplayed({
          timeout: 15_000,
        });
      const boxes = await browser.execute(
        (ids) =>
          ids.map((id) => {
            const row = document.querySelector(`.thread-row[data-thread="${id}"]`);
            const box = (element) => element?.getBoundingClientRect();
            const glyph = box(row.querySelector('.host-glyph'));
            const pr = box(row.querySelector('.thread-prs'));
            return { glyph: [glyph.left, glyph.right], pr: pr && [pr.left, pr.right] };
          }),
        rows.map((row) => row.id),
      );
      const rights = boxes.map((box) => Math.round(box.glyph[1]));
      assert.deepEqual(
        rights,
        rights.map(() => rights[0]),
        `at ${width} px every host glyph ends at one x: ${JSON.stringify(boxes)}`,
      );
      for (const [index, box] of boxes.entries())
        if (box.pr)
          assert.ok(
            box.pr[1] <= box.glyph[0],
            `at ${width} px ${rows[index].title}'s PR icon is left of its host glyph: ${JSON.stringify(box)}`,
          );
      const remote = rows[1];
      await browser.execute((id) => {
        document
          .querySelector(`.thread-row[data-thread="${id}"] .host-glyph`)
          .dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
      }, remote.id);
      await $(`#thread-tooltip-${remote.id}:popover-open`).waitForExist({
        timeoutMsg: "hovering the host glyph never opened its thread's tooltip",
      });
      const placed = await browser.execute((id) => {
        const row = document
          .querySelector(`.thread-row[data-thread="${id}"]`)
          .getBoundingClientRect();
        const tip = document.getElementById(`thread-tooltip-${id}`).getBoundingClientRect();
        return { row: [row.top, row.bottom], tip: [tip.top, tip.bottom] };
      }, remote.id);
      assert.ok(
        placed.tip[1] >= placed.row[0] && placed.tip[0] <= placed.row[1],
        `the tooltip sits beside the hovered row: ${JSON.stringify(placed)}`,
      );
      // The embedded driver clicks with el.click(), which an SVG element lacks.
      await browser.execute((id) => {
        document
          .querySelector(`.thread-row[data-thread="${id}"] .host-glyph`)
          .dispatchEvent(new MouseEvent('click', { bubbles: true }));
      }, remote.id);
      await $(`.thread-row[data-thread="${remote.id}"].selected`).waitForExist({
        timeoutMsg: 'clicking the host glyph never selected its thread',
      });
      await browser.keys('Escape');
      await $(`#thread-tooltip-${remote.id}:popover-open`).waitForExist({ reverse: true });
      for (const theme of ['light', 'dark']) {
        await setTheme(theme);
        await shot(`host-column-${theme}-${width}`);
      }
    }
  });
});
