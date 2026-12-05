import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, writeFile, rename } from 'node:fs/promises';
import { browser, $ } from '@wdio/globals';
import { join } from 'node:path';
import { describe, it } from 'mocha';

async function workflow(threadId, operation, input = {}) {
  const result = await browser.executeAsync(
    (threadId, operation, input, done) => {
      if (!window.__TAURI__) {
        done({
          error: `Tauri API missing at ${window.location.href}: ${document.body.textContent}`,
        });
        return;
      }
      window.__TAURI__.core.invoke('workflow', { threadId, operation, input }).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    threadId,
    operation,
    input,
  );
  if (result.error) throw new Error(result.error);
  return result.value;
}

describe('Sidebar PR links', () => {
  it('aligns single and multiple open PRs while hiding historical PRs', async () => {
    const owner = randomUUID();
    const reader = randomUUID();
    const single = randomUUID();
    const many = randomUUID();
    const completed = randomUUID();
    for (const [id, title] of [
      [owner, 'Stacked changes across repositories with a long thread title'],
      [single, 'Remote workspace'],
      [many, 'SDK follow-ups'],
      [completed, 'Completed changes'],
      [reader, 'Reading another thread'],
    ])
      await workflow(id, 'create', { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE });
    await $(`[data-thread="${reader}"] .thread-select`).click();
    const forge = JSON.parse(await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8'));
    const template = forge['https://github.com/river-pilot/repo/pull/41'];
    const urls = [51, 52, 53, 54, 55].map(
      (number) => `https://github.com/river-pilot/${number >= 53 ? 'sdk' : 'repo'}/pull/${number}`,
    );
    urls.forEach((url, index) => {
      forge[url] = {
        ...template,
        id: `PR_${51 + index}`,
        url,
        number: 51 + index,
        title: `Linked change ${51 + index}`,
        isDraft: index === 2,
        state: index === 3 ? 'MERGED' : index === 4 ? 'CLOSED' : 'OPEN',
        mergedAt: index === 3 ? new Date().toISOString() : null,
        baseRefName: index === 1 ? 'work/51' : 'trunk',
        statusCheckRollup: [
          {
            status: index === 2 ? 'IN_PROGRESS' : 'COMPLETED',
            conclusion: index === 1 ? 'FAILURE' : index === 2 ? null : 'SUCCESS',
          },
        ],
      };
    });
    const examples = [
      { thread: single, number: 60, state: 'OPEN' },
      ...Array.from({ length: 12 }, (_, index) => ({
        thread: many,
        number: 61 + index,
        state: 'OPEN',
      })),
      { thread: completed, number: 80, state: 'CLOSED' },
      { thread: completed, number: 81, state: 'MERGED' },
    ].map((pr) => ({ ...pr, url: `https://github.com/river-pilot/repo/pull/${pr.number}` }));
    for (const pr of examples)
      forge[pr.url] = {
        ...template,
        ...pr,
        id: `PR_${pr.number}`,
        title: `Change ${pr.number}`,
        isDraft: false,
        statusCheckRollup:
          pr.thread === single
            ? [{ status: 'IN_PROGRESS', conclusion: null }]
            : template.statusCheckRollup,
        mergedAt: pr.state === 'MERGED' ? new Date().toISOString() : null,
      };
    const path = process.env.RIVER_PILOT_TEST_FORGE;
    await writeFile(`${path}.tmp`, JSON.stringify(forge));
    await rename(`${path}.tmp`, path);
    for (const url of urls) await workflow(owner, 'attach_pr', { url });
    for (const pr of examples) await workflow(pr.thread, 'attach_pr', { url: pr.url });
    await $(`[data-thread="${single}"] .thread-pr-more .thread-pr-icon.pending`).waitForDisplayed();
    await $(`[data-thread="${many}"] .thread-pr-count`).waitForDisplayed();
    await browser.waitUntil(
      async () => (await $(`[data-thread="${many}"] .thread-pr-count`).getText()) === '12',
      { timeoutMsg: 'the PR count did not reach 12 after every attach' },
    );
    assert.equal(await $(`[data-thread="${completed}"] .thread-prs`).isExisting(), false);
    const row = `[data-thread="${owner}"]`;
    await $(`${row} .thread-pr-more`).waitForDisplayed();
    assert.equal(await $(`${row} .thread-pr-more`).getText(), '3');
    assert.equal(
      await $(`${row} .thread-pr-more .thread-pr-icon`).getAttribute('class'),
      'thread-pr-icon failed',
    );
    for (const [index, tone] of ['passed', 'failed', 'unknown'].entries()) {
      const link = $(`${row} a[href="${urls[index]}"]`);
      assert.ok((await link.getAttribute('class')).includes(tone));
    }
    await $(`${row} .thread-pr-more`).click();
    const popup = $(`${row} .thread-pr-popover`);
    await popup.waitForDisplayed();
    assert.ok((await popup.getText()).includes('river-pilot/sdk#53'));
    assert.ok((await popup.getText()).includes('Draft'));
    assert.equal(await $(`${row} a.merged`).isExisting(), false);
    assert.equal(await $(`${row} a.closed`).isExisting(), false);
    assert.ok(await $(`[data-thread="${reader}"].selected`).isExisting());
    const geometry = await browser.execute((selector) => {
      const row = document.querySelector(selector);
      const rect = row.getBoundingClientRect();
      const links = row.querySelector('.thread-prs').getBoundingClientRect();
      const actions = row.querySelector('.thread-actions').getBoundingClientRect();
      const popup = row.querySelector('.thread-pr-popover').getBoundingClientRect();
      return {
        fits: links.left >= actions.right && links.right <= rect.right,
        compact: links.width === 26,
        titleReadable:
          row.querySelector('.thread-label').getBoundingClientRect().right <= actions.left &&
          row.querySelector('.thread-label').getBoundingClientRect().width >= 100,
        popupFits:
          popup.left >= 0 &&
          popup.right <= window.innerWidth &&
          popup.top >= 0 &&
          popup.bottom <= window.innerHeight,
      };
    }, row);
    assert.deepEqual(geometry, { fits: true, compact: true, titleReadable: true, popupFits: true });
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, 'sidebar-pr-list.png'));
    await browser.keys('Escape');
    await popup.waitForDisplayed({ reverse: true });
    await $('.sidebar-focus').moveTo();
    const alignment = await browser.execute(
      (ids) =>
        ids.map((id) => {
          const group = document.querySelector(`[data-thread="${id}"] .thread-prs`);
          const control = group.firstElementChild.getBoundingClientRect();
          const icon = group.querySelector('.thread-pr-icon svg').getBoundingClientRect();
          const badge = group.querySelector('.thread-pr-count')?.getBoundingClientRect();
          return {
            width: control.width,
            iconX: icon.x,
            badgeFits:
              !badge ||
              (badge.left >= control.left &&
                badge.right <= control.right &&
                badge.top >= control.top &&
                badge.bottom <= control.bottom),
          };
        }),
      [owner, single, many],
    );
    assert.ok(
      alignment.every(
        (row) => row.width === 26 && row.iconX === alignment[0].iconX && row.badgeFits,
      ),
      JSON.stringify(alignment),
    );
    await writeFile(
      join(process.env.RIVER_PILOT_TEST_RESULTS, 'sidebar-pr-alignment.json'),
      JSON.stringify(alignment, null, 2),
    );
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, 'sidebar-pr-compact.png'));
    await $(`[data-thread="${single}"] .thread-pr-more`).click();
    const singlePopup = $(`[data-thread="${single}"] .thread-pr-popover`);
    await singlePopup.waitForDisplayed();
    assert.equal((await singlePopup.$$('a')).length, 1);
    assert.equal(await singlePopup.$('a').getAttribute('href'), examples[0].url);
    assert.ok(await $(`[data-thread="${reader}"].selected`).isExisting());
    await browser.saveScreenshot(
      join(process.env.RIVER_PILOT_TEST_RESULTS, 'sidebar-pr-single-menu.png'),
    );
    await browser.keys('Escape');
    await singlePopup.waitForDisplayed({ reverse: true });
    for (const url of urls) await workflow(owner, 'detach_pr', { url });
    await $(`${row} .thread-prs`).waitForExist({ reverse: true });
    assert.ok(await $(`[data-thread="${reader}"].selected`).isExisting());
  });
});
