import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { hostRows } from './host-rows.mjs';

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
  assert.equal(response.error, undefined);
  return response.value;
}

describe('Retired sidebar', () => {
  it('keeps compact rows in date order with one Retired collapse control', async () => {
    await $('.sidebar').waitForExist();
    const ids = Array.from({ length: 6 }, () => randomUUID());
    const titles = [
      'Active work',
      'Recent warp work',
      'Recent solo work',
      'Older warp work',
      'Backlog work',
      'Second backlog work',
    ];
    for (const [index, title] of titles.entries()) {
      await invoke('workflow', {
        threadId: ids[index],
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await invoke('act', {
      action: {
        action: 'create_warp',
        name: 'Shared work',
        threads: [ids[0], ids[1], ids[3], ids[4]],
      },
    });
    for (const index of [1, 2, 3, 4, 5]) {
      await invoke('act', {
        action: { action: 'save_draft', id: ids[index], draft: 'Saved work' },
      });
      await invoke('act', {
        action: {
          action: 'set_placement',
          id: ids[index],
          placement: index >= 4 ? 'backlog' : 'retired',
        },
      });
    }
    const snapshot = await invoke('snapshot');
    const threads = ids.map((id) => snapshot.threads.find((thread) => thread.id === id));
    assert.ok(
      threads.every((thread) => thread?.id),
      JSON.stringify({ ids, threads: snapshot.threads }),
    );
    const dates = [new Date(), new Date(Date.now() - 60_000), new Date(2020, 0, 15)];
    for (const [offset, index] of [1, 2, 3].entries()) {
      await invoke(
        'plugin:event|emit',
        hostRows({
          kind: 'thread',
          threadId: ids[index],
          thread: { ...threads[index], lastUsedAt: dates[offset].toISOString() },
        }),
      );
    }
    for (const label of ['Backlog', 'Retired']) {
      const toggle = $(`button.section-toggle*=${label}`);
      if ((await toggle.getAttribute('aria-expanded')) !== 'true') await toggle.click();
    }
    const activeWarp = () =>
      $(`.thread-list[data-placement="active"] .warp[data-warp="${threads[0].warp}"]`);
    await $(`[data-thread="${ids[3]}"]`).waitForDisplayed();
    const layout = await browser.execute((ids) => {
      const lists = [...document.querySelectorAll('.thread-list:not([data-placement="active"])')];
      const rows = lists.flatMap((list) => [...list.querySelectorAll('.thread-row')]);
      return {
        order: rows
          .filter((row) => ids.slice(1, 4).includes(row.dataset.thread))
          .map((row) => row.dataset.thread),
        warpCards: lists.reduce((count, list) => count + list.querySelectorAll('.warp').length, 0),
        statuses: rows.reduce(
          (count, row) =>
            count +
            row.querySelectorAll('.thread-status, .thread-activity, .thread-indicator').length,
          0,
        ),
        warpNames: rows
          .filter((row) => row.querySelector('.thread-warp-name'))
          .map((row) => row.dataset.thread),
      };
    }, ids);
    assert.deepEqual(layout, {
      order: ids.slice(1, 4),
      warpCards: 0,
      statuses: 0,
      warpNames: [ids[4], ids[1], ids[3]],
    });
    const indentation = await browser.execute((ids) => {
      const textStart = (node) => {
        const text = [...node.childNodes].find(
          (child) => child.nodeType === window.Node.TEXT_NODE && child.textContent.trim(),
        );
        const range = document.createRange();
        range.selectNodeContents(text);
        return range.getBoundingClientRect().left;
      };
      const sections = [...document.querySelectorAll('.section-toggle')];
      const section = (label) => sections.find((node) => node.textContent.includes(label));
      const sectionText = (label) => textStart(section(label));
      return {
        retiredLabel: sectionText('Retired'),
        dateLabel: textStart(document.querySelector('.retired-group-heading')),
        retiredTitle: document
          .querySelector(`[data-thread="${ids[1]}"] strong`)
          .getBoundingClientRect().left,
        backlogLabel: sectionText('Backlog'),
        backlogTitle: document
          .querySelector(`[data-thread="${ids[4]}"] strong`)
          .getBoundingClientRect().left,
      };
    }, ids);
    process.stdout.write(`Retired label positions: ${JSON.stringify(indentation)}\n`);
    assert.ok(
      Math.abs(indentation.dateLabel - indentation.retiredLabel) < 1,
      JSON.stringify(indentation),
    );
    assert.ok(
      Math.abs(indentation.retiredTitle - indentation.dateLabel) < 1,
      JSON.stringify(indentation),
    );
    assert.ok(
      Math.abs(indentation.backlogTitle - indentation.backlogLabel) < 1,
      JSON.stringify(indentation),
    );
    const recent = () => $('h3.retired-group-heading*=Last 7 days');
    await recent().click();
    assert.equal(await $(`[data-thread="${ids[1]}"]`).isDisplayed(), true);
    assert.equal(await recent().getAttribute('aria-expanded'), null);
    const retired = () => $('button.section-toggle*=Retired');
    await retired().click();
    await $(`[data-thread="${ids[1]}"]`).waitForExist({ reverse: true });
    await $(`[data-thread="${ids[3]}"]`).waitForExist({ reverse: true });
    assert.equal(await activeWarp().getAttribute('data-collapsed'), 'false');
    await $('[aria-label="Search threads"]').setValue('Recent warp');
    await $(`[data-match-thread="${ids[1]}"]`).waitForDisplayed();
    assert.equal(await $(`[data-thread="${ids[1]}"]`).isExisting(), false);
    await $('[aria-label="Search threads"]').setValue('');
    await $(`[data-match-thread="${ids[1]}"]`).waitForExist({ reverse: true });
    assert.equal(await $(`[data-thread="${ids[1]}"]`).isExisting(), false);
    await retired().click();
    await activeWarp().$('.warp-toggle').click();
    assert.equal(await $(`[data-thread="${ids[1]}"]`).isDisplayed(), true);
    assert.equal(await $(`[data-thread="${ids[4]}"]`).isDisplayed(), true);
    assert.equal(await $(`[data-thread="${ids[3]}"]`).isDisplayed(), true);
    assert.equal(await activeWarp().getAttribute('data-collapsed'), 'true');
    const opacity = await browser.execute(
      (ids) =>
        ids.map((id) =>
          Number(
            window.getComputedStyle(document.querySelector(`[data-thread="${id}"] strong`)).opacity,
          ),
        ),
      [ids[1], ids[4]],
    );
    assert.ok(opacity[0] < opacity[1] && opacity[0] >= 0.75, JSON.stringify(opacity));
    await $(`[data-thread="${ids[1]}"] .thread-select`).click();
    await browser.waitUntil(
      async () =>
        (await $(`[data-thread="${ids[1]}"] .thread-select`).getAttribute('aria-current')) ===
        'page',
    );
  });

  it('pages older threads and finds matches beyond the first page', async () => {
    const { threads } = await invoke('snapshot');
    const template = threads.find((thread) => thread.placement === 'retired');
    const ids = Array.from({ length: 23 }, () => randomUUID());
    for (const [index, id] of ids.entries()) {
      await invoke(
        'plugin:event|emit',
        hostRows({
          kind: 'thread',
          threadId: id,
          thread: {
            ...template,
            id,
            title: `Older fixture ${index}`,
            warp: null,
            lastUsedAt: new Date(2019, 0, 23 - index).toISOString(),
          },
        }),
      );
    }
    const label = new Intl.DateTimeFormat(undefined, { month: 'long', year: 'numeric' }).format(
      new Date(2019, 0, 1),
    );
    const section = () => $(`section[aria-label="${label}"]`);
    await section().waitForExist();
    assert.equal((await section().$$('.thread-row')).length, 10);
    await section().$('button.retired-more').click();
    assert.equal((await section().$$('.thread-row')).length, 20);
    await section().$('button.retired-more').click();
    assert.equal((await section().$$('.thread-row')).length, 23);
    assert.equal(await section().$('button.retired-more').isExisting(), false);
    await $('button.section-toggle*=Retired').click();
    await $('button.section-toggle*=Retired').click();
    assert.equal((await section().$$('.thread-row')).length, 10);
    await $('[aria-label="Search threads"]').setValue('Older fixture 22');
    await $(`[data-match-thread="${ids[22]}"]`).waitForDisplayed();
    await $('[aria-label="Search threads"]').setValue('');
    assert.equal((await section().$$('.thread-row')).length, 10);
  });

  it('reserves space for row actions without overlap or vertical movement', async () => {
    const measurement = await browser.execute(() => {
      const rule = [...document.styleSheets]
        .flatMap((sheet) => [...sheet.cssRules])
        .find((rule) => rule.selectorText?.startsWith('.thread-row:hover .thread-actions'));
      const sheet = rule.parentStyleSheet;
      const ruleIndex = sheet.cssRules.length;
      sheet.insertRule(rule.cssText.replaceAll(':hover', '.test-hover'), ruleIndex);
      const rows = [...document.querySelectorAll('.thread-row:not(.selected)')];
      let widthChange = 0;
      let heightChange = 0;
      let overlap = false;
      const samples = [];
      try {
        for (let sample = 0; sample < 5; sample++) {
          const start = window.performance.now();
          for (let index = 0; index < 100; index++) {
            const row = rows[index % rows.length];
            const label = row.querySelector('.thread-label');
            const before = label.getBoundingClientRect().width;
            const height = row.getBoundingClientRect().height;
            row.classList.add('test-hover');
            const after = label.getBoundingClientRect();
            const actions = row.querySelector('.thread-actions').getBoundingClientRect();
            widthChange = Math.max(widthChange, Math.abs(after.width - before));
            heightChange = Math.max(
              heightChange,
              Math.abs(row.getBoundingClientRect().height - height),
            );
            overlap ||=
              after.right > actions.left || actions.right > row.getBoundingClientRect().right;
            row.classList.remove('test-hover');
          }
          samples.push(window.performance.now() - start);
        }
        return { widthChange, heightChange, overlap, samples, rows: rows.length };
      } finally {
        sheet.deleteRule(ruleIndex);
        for (const row of rows) row.classList.remove('test-hover');
      }
    });
    process.stdout.write(`Sidebar hover fixture: ${JSON.stringify(measurement)}\n`);
    assert.ok(measurement.rows > 0);
    assert.ok(measurement.widthChange > 0, JSON.stringify(measurement));
    assert.equal(measurement.heightChange, 0, JSON.stringify(measurement));
    assert.equal(measurement.overlap, false, JSON.stringify(measurement));
  });
});
