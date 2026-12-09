import assert from 'node:assert/strict';
import console from 'node:console';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { before, describe, it } from 'mocha';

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

const evidence =
  'Seven memory errors, one row remapped, no pending repairs. The same component reported uncorrected link errors during the previous inspection. Diagnostics passed after the cable was replaced; retain the full report for comparison with the next inspection.';
const action =
  'Check the link and cable path before replacing the board. Record the diagnostic result and component serial, then repeat the inspection to verify that the error count remains stable.';
const markdown = [
  '| Node | Host serial | Rack | Tray | Domain | Component | Evidence | Action |',
  '| --- | --- | --- | ---: | --- | --- | --- | --- |',
  `| 10.140.64.177 | 2604qa106l | 07b4f1570f5 | 13 | hwr75jy4alq | GPU2 | ${evidence} | ${action} |`,
  '| 10.140.68.29 | 2604qa101x | 1627fbe014a | 2 | 2wtm7sbyaa | GPU1 | Diagnostics passed | No action |',
  '',
  '| Key | Value |',
  '| --- | --- |',
  `| Digest | \`${'abcdef0123456789'.repeat(12)}\` |`,
  '',
  '| State | Count |',
  '| --- | ---: |',
  '| Ready | 2 |',
].join('\n');

async function layout() {
  return browser.execute(() => {
    const block = document.querySelector('.file-preview .markdown-table-block');
    const region = block.querySelector('.markdown-table');
    const cells = [...region.querySelectorAll('tbody tr:first-child td')];
    const top = (cell) => {
      const range = document.createRange();
      range.selectNodeContents(cell);
      return range.getBoundingClientRect().top;
    };
    return {
      viewport: region.clientWidth,
      width: region.scrollWidth,
      rowHeight: cells[0].getBoundingClientRect().height,
      evidenceWidth: cells[6].getBoundingClientRect().width,
      textTops: cells.map(top),
      firstLeft: cells[0].getBoundingClientRect().left,
      lastRight: cells.at(-1).getBoundingClientRect().right,
      regionRight: region.getBoundingClientRect().right,
      headerTop: region.querySelector('th').getBoundingClientRect().top,
      toolsBottom: block.querySelector('.markdown-table-tools')?.getBoundingClientRect().bottom,
    };
  });
}

describe('Markdown table layout', () => {
  before(async () => {
    await $('.sidebar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Table fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'tables.md');
    await writeFile(path, markdown);
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: path },
    });
    await $('.file-preview tbody td').waitForExist();
  });

  it('top-aligns compact rows and lets prose columns overflow instead of squeezing', async () => {
    const measured = await layout();
    console.log('Table layout:', JSON.stringify(measured));
    assert.ok(measured.width > measured.viewport);
    assert.ok(measured.evidenceWidth >= 200, 'prose column was squeezed');
    assert.ok(measured.rowHeight < 220, 'prose produced an excessively tall row');
    assert.ok(Math.max(...measured.textTops) - Math.min(...measured.textTops) < 2);
    assert.ok(measured.toolsBottom <= measured.headerTop, 'table controls cover the header');
  });

  it('keeps the first column visible and lets the last column scroll into view', async () => {
    const before = await layout();
    await browser.execute(() => {
      const region = document.querySelector('.file-preview .markdown-table');
      region.scrollLeft = region.scrollWidth;
    });
    await browser.waitUntil(async () => (await layout()).lastRight <= before.regionRight + 1);
    const after = await layout();
    assert.ok(Math.abs(after.firstLeft - before.firstLeft) < 1, 'row identifiers scrolled away');
  });

  it('updates overflow controls when the table viewport resizes', async () => {
    const firstExpandExists = () =>
      browser.execute(() =>
        Boolean(
          document
            .querySelector('.file-preview .markdown-table-block')
            ?.querySelector('.expand-table'),
        ),
      );
    await browser.execute(() => {
      document.querySelector('.file-preview .markdown-table-block').style.width = '2000px';
    });
    await browser.waitUntil(async () => !(await firstExpandExists()));
    await browser.execute(() => {
      document.querySelector('.file-preview .markdown-table-block').style.width = '320px';
    });
    await browser.waitUntil(firstExpandExists);
    const narrow = await layout();
    assert.equal(narrow.viewport, 320);
    assert.ok(narrow.evidenceWidth >= 200, 'narrow viewport squeezed the prose column');
    assert.ok(narrow.toolsBottom <= narrow.headerTop);
    await browser.execute(() => {
      document.querySelector('.file-preview .markdown-table-block').style.removeProperty('width');
    });
  });

  it('wraps long code values and leaves small tables without overflow controls', async () => {
    const measured = await browser.execute(() => {
      const blocks = [...document.querySelectorAll('.file-preview .markdown-table-block')];
      const code = blocks[1].querySelector('code');
      const cell = code.closest('td');
      const range = document.createRange();
      range.selectNodeContents(code);
      return {
        cellWidth: cell.getBoundingClientRect().width,
        textWidth: range.getBoundingClientRect().width,
        lines: range.getClientRects().length,
        smallOverflow: blocks[2].querySelector('.expand-table') !== null,
      };
    });
    assert.ok(measured.cellWidth < 400, 'long token widened the column without bound');
    assert.ok(measured.textWidth <= measured.cellWidth);
    assert.ok(measured.lines > 1);
    assert.equal(measured.smallOverflow, false);
  });

  it('expands the same readable table and closes it with Escape', async () => {
    await $('.file-preview .markdown-table-block').$('.expand-table').click();
    await $('dialog.table-lightbox').waitForDisplayed();
    const measured = await browser.execute(() => {
      const dialog = document.querySelector('dialog.table-lightbox');
      const cell = dialog.querySelector('tbody td:nth-child(7)');
      const pane = document.querySelector('.document-pane').getBoundingClientRect();
      const box = dialog.getBoundingClientRect();
      return {
        text: cell.textContent,
        width: cell.getBoundingClientRect().width,
        alignment: window.getComputedStyle(cell).verticalAlign,
        insidePane:
          box.left >= pane.left &&
          box.right <= pane.right &&
          box.top >= pane.top &&
          box.bottom <= pane.bottom,
        narrowerThanWindow: box.width < window.innerWidth - 48,
      };
    });
    assert.equal(measured.text, evidence);
    assert.equal(measured.insidePane, true, 'expanded table left its document pane');
    assert.equal(measured.narrowerThanWindow, true);
    assert.ok(measured.width >= 200);
    assert.equal(measured.alignment, 'top');
    await browser.execute(() => {
      window.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    await $('dialog.table-lightbox').waitForExist({ reverse: true });
  });

  it('follows its pane when the layout mirrors and closes when the pane hides', async () => {
    const fits = () =>
      browser.execute(() => {
        const dialog = document.querySelector('dialog.table-lightbox');
        const pane = document.querySelector('.document-pane').getBoundingClientRect();
        const box = dialog.getBoundingClientRect();
        return (
          box.width > 0 &&
          box.left >= pane.left &&
          box.right <= pane.right &&
          box.top >= pane.top &&
          box.bottom <= pane.bottom
        );
      });
    const mirrored = () =>
      browser.execute(() => document.querySelector('.app').getAttribute('data-mirror'));
    await $('.file-preview .markdown-table-block').$('.expand-table').click();
    await $('dialog.table-lightbox').waitForDisplayed();
    assert.equal(await fits(), true);
    const before = await mirrored();
    await browser.keys(['Meta', 'Shift', 'm']);
    await browser.waitUntil(async () => (await mirrored()) !== before);
    await browser.waitUntil(fits, { timeoutMsg: 'expanded table stayed where the pane was' });
    await browser.keys(['Meta', 'Shift', 'm']);
    await browser.waitUntil(async () => (await mirrored()) === before);
    await browser.waitUntil(fits);
    await browser.keys(['Meta', 'Alt', 'b']);
    await $('dialog.table-lightbox').waitForExist({
      reverse: true,
      timeoutMsg: 'expanded table stayed open over a hidden pane',
    });
    await browser.keys(['Meta', 'Alt', 'b']);
    await $('.file-preview tbody td').waitForDisplayed();
  });
});

describe('Full-width chat tables', () => {
  // Where each table in the reply sits, against the text column and the transcript.
  const reply = () =>
    browser.execute(() => {
      const messages = document.querySelector('.messages');
      const style = window.getComputedStyle(messages);
      const box = messages.getBoundingClientRect();
      const markdown = [
        ...document.querySelectorAll('.messages-content > .message.assistant > .markdown'),
      ].find((element) => element.querySelector('table'));
      const column = markdown.getBoundingClientRect();
      return {
        enabled: messages.classList.contains('full-width-tables'),
        transcript: {
          left: box.left + parseFloat(style.paddingLeft),
          right: box.right - parseFloat(style.paddingRight),
        },
        column: { left: column.left, right: column.right, width: column.width },
        tables: [...markdown.querySelectorAll('.markdown-table-block')].map((block) => {
          const frame = block.querySelector('.markdown-table-frame').getBoundingClientRect();
          const region = block.querySelector('.markdown-table');
          return {
            left: frame.left,
            right: frame.right,
            width: frame.width,
            overflowing: region.scrollWidth > region.clientWidth + 1,
            expandable: block.querySelector('.expand-table') !== null,
          };
        }),
        transcriptScrolls: messages.scrollWidth > messages.clientWidth,
      };
    });
  const setFullWidth = async (fullWidth) => {
    await invoke('act', {
      action: { action: 'set_config', patch: { chatTables: { fullWidth } } },
    });
    await browser.waitUntil(async () => (await reply()).enabled === fullWidth, {
      timeoutMsg: `the transcript never ${fullWidth ? 'allowed' : 'stopped'} full-width tables`,
    });
  };
  const near = (actual, expected) => Math.abs(actual - expected) < 1;
  const inColumn = ({ column, tables }) =>
    tables.every((table) => table.left >= column.left - 1 && table.right <= column.right + 1);

  before(async () => {
    await browser.setWindowSize(1600, 1000);
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Wide table fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await $('[aria-label="Message"]').setValue('wide table fixture');
    await $('.composer .send').click();
    await browser.waitUntil(async () => {
      const thread = (await invoke('snapshot')).threads.find((thread) => thread.id === id);
      return thread.status === 'idle' && !thread.activeTurn;
    });
    await browser.waitUntil(
      () =>
        browser.execute(
          () =>
            document.querySelectorAll('.messages-content > .message.assistant table').length === 4,
        ),
      { timeoutMsg: 'the reply never rendered its four tables' },
    );
    // The earlier scenarios leave the document pane open beside the chat; hide
    // it so the transcript has room beyond the text column.
    if (await $('.document-pane').isDisplayed()) await browser.keys(['Meta', 'Alt', 'b']);
    await browser.waitUntil(
      async () => {
        const { transcript, column } = await reply();
        return transcript.right - transcript.left > column.width + 300;
      },
      { timeoutMsg: 'the transcript never grew wider than the text column' },
    );
  });

  it('widens only tables in the reply text by default, as far as the transcript, and scrolls the rest', async () => {
    let on;
    await browser
      .waitUntil(
        async () => {
          on = await reply();
          // The overflow controls follow the region's resize a render later.
          return on.enabled && !on.tables[1].overflowing && !on.tables[1].expandable;
        },
        { timeoutMsg: 'the medium table still scrolls inside the full-width transcript' },
      )
      .finally(() => console.log('Full-width tables:', JSON.stringify(on)));
    const { transcript, column } = on;
    const [narrow, medium, wide, listed] = on.tables;
    assert.equal(on.transcriptScrolls, false, 'a table made the whole transcript scroll');
    // A table that fits the column stays exactly where it was.
    assert.ok(near(narrow.left, column.left) && near(narrow.width, column.width));
    // A wider one stays centered on the column, growing to both sides, unless
    // that would cross the transcript's right edge.
    const center = (column.left + column.right) / 2;
    assert.ok(medium.width > column.width + 1);
    assert.ok(medium.left < column.left - 1, 'the wider table did not grow to the left');
    assert.ok(
      near(medium.left, Math.min(center - medium.width / 2, transcript.right - medium.width)),
    );
    assert.ok(medium.right <= transcript.right + 1);
    // One wider than the transcript fills it and scrolls.
    assert.ok(wide.overflowing && wide.expandable);
    assert.ok(near(wide.left, transcript.left) && near(wide.right, transcript.right));
    // A table nested in a list keeps the column.
    assert.ok(listed.left > column.left && listed.right <= column.right + 1);
    assert.ok(listed.overflowing);
  });

  it('returns the tables to the text column when the setting turns off and restores them when turned back on', async () => {
    await setFullWidth(false);
    let off;
    await browser.waitUntil(
      async () => {
        off = await reply();
        return !off.enabled && inColumn(off);
      },
      { timeoutMsg: 'a table stayed outside the text column' },
    );
    console.log('Tables in the column:', JSON.stringify(off));
    assert.ok(off.tables.slice(0, 3).every((table) => near(table.left, off.column.left)));
    assert.ok(near(off.tables[0].width, off.column.width));
    assert.deepEqual(
      off.tables.map((table) => table.overflowing),
      [false, true, true, true],
    );

    await setFullWidth(true);
    await browser.waitUntil(
      async () => {
        const back = await reply();
        return back.enabled && !back.tables[1].overflowing && !back.tables[1].expandable;
      },
      { timeoutMsg: 'the medium table did not widen again when full-width returned' },
    );
  });
});
