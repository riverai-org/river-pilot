import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { resizeWindow, setPaneWidth } from './pane-width.mjs';
import { setTheme, settleAnimations } from './theme.mjs';
import { openView } from './workspace-views.mjs';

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

async function create(title, host) {
  const id = randomUUID();
  await workflow(id, 'create', {
    title,
    model: 'gpt-5.5',
    ...(host ? { host } : { cwd: process.env.RIVER_PILOT_TEST_WORKSPACE }),
  });
  return id;
}

/** The geometry the status board's Hosts and Needs you headings and host rows must share. */
const measure = () =>
  browser.execute(() => {
    const box = (element) => {
      const { left, top, bottom, height } = element.getBoundingClientRect();
      return { left: Math.round(left), center: Math.round((top + bottom) / 2), height };
    };
    const textLeft = (node) => {
      const range = document.createRange();
      range.selectNodeContents(node);
      return Math.round(range.getBoundingClientRect().left);
    };
    const heading = (section) => {
      const toggle = document.querySelector(`${section} > h2 .section-toggle`);
      const style = window.getComputedStyle(toggle);
      const label = [...toggle.childNodes].find((node) => node.nodeType === window.Node.TEXT_NODE);
      return {
        caret: box(toggle.querySelector('.caret')).left,
        label: textLeft(label),
        count: Math.round(toggle.querySelector('.count').getBoundingClientRect().right),
        font: `${style.fontSize} ${style.fontWeight} ${style.letterSpacing}`,
        height: box(toggle).height,
      };
    };
    const rows = [...document.querySelectorAll('.hosts-block table tr')];
    return {
      headings: [heading('.hosts-block'), heading('.needs-human')],
      rowHeights: rows.map((row) => box(row).height),
      names: [
        textLeft(document.querySelector('.hosts-block th')),
        ...[...document.querySelectorAll('.hosts-block tbody .truncated')].map(textLeft),
      ],
      cells: rows.map((row) => [...row.children].map((cell) => box(cell).left)),
      name: (() => {
        const name = document.querySelector('.hosts-block tbody .truncated');
        return {
          fits: name.scrollWidth <= name.clientWidth,
          title: name.closest('td').title,
        };
      })(),
      clipped: [...document.querySelectorAll('.hosts-block :is(th, td):not(:first-child)')]
        .filter((cell) => cell.scrollWidth > cell.clientWidth)
        .map((cell) => cell.textContent),
      local: [...document.querySelectorAll('.hosts-block tbody tr')[0].children].map(
        (cell) => cell.textContent,
      ),
      chip: document.querySelector('.status-bar .host-chip').textContent,
      chipParts: [...document.querySelectorAll('.status-bar .host-chip > *')].map(
        (part) => box(part).center,
      ),
    };
  });

/** Opens the Status board from the workspace pane, as a person would. */
async function openBoard() {
  await openView('Status board');
  await $('.hosts-block table').waitForDisplayed();
}

/** Window width and height, and the document pane width the status board renders in. */
const SIZES = [
  [1440, 900, 640],
  [1160, 768, 420],
];

/**
 * WebDriver's pointer never sets `:hover` in WebKitGTK, so the last host row
 * takes the hover rule through a class.
 */
const hover = (on) =>
  browser.execute((on) => {
    const rule = [...document.styleSheets]
      .flatMap((sheet) => [...sheet.cssRules])
      .find((rule) => rule.selectorText === '.status-hosts tbody tr:hover');
    const hovered = rule.cssText.replaceAll(':hover', '.test-hover');
    if (![...rule.parentStyleSheet.cssRules].some((other) => other.cssText === hovered))
      rule.parentStyleSheet.insertRule(hovered, rule.parentStyleSheet.cssRules.length);
    const row = document.querySelector('.hosts-block tbody tr:last-child');
    row.classList.toggle('test-hover', on);
    return window.getComputedStyle(row).backgroundColor;
  }, on);

const shot = (name) =>
  process.env.RIVER_PILOT_TEST_RESULTS &&
  browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));

/** Screenshots the status board at every size and theme, then returns its geometry at each size. */
async function shoot(peers) {
  const layouts = [];
  for (const [width, height, pane] of SIZES) {
    await resizeWindow(width, height);
    assert.equal(await setPaneWidth(pane), pane, 'the document pane takes the dragged width');
    for (const theme of ['light', 'dark']) {
      await setTheme(theme);
      await shot(`hosts-${peers}-${theme}-${width}`);
    }
    const layout = await measure();
    process.stdout.write(`Status board with ${peers} at ${width}: ${JSON.stringify(layout)}\n`);
    layouts.push(layout);
  }
  return layouts;
}

function assertLayout(layout, rows, name) {
  const [hostsHeading, needsHeading] = layout.headings;
  assert.deepEqual(hostsHeading, needsHeading, 'Hosts and Needs you headings match');
  assert.deepEqual(
    layout.names,
    layout.names.map(() => hostsHeading.label),
    'host names and their column header start under the heading label',
  );
  assert.equal(layout.cells.length, rows + 1, 'a header row and one row per machine');
  assert.equal(new Set(layout.rowHeights).size, 1, `rows share a height: ${layout.rowHeights}`);
  for (const [index] of layout.cells[0].entries())
    assert.equal(
      new Set(layout.cells.map((cells) => cells[index])).size,
      1,
      `every cell sits in its header's column: ${JSON.stringify(layout.cells)}`,
    );
  assert.equal(layout.local[0], name, 'the local row names the machine as the daemon does');
  assert.equal(layout.local[1], 'localhost', 'the local row says localhost for latency');
  assert.ok(
    layout.name.fits || layout.name.title === name,
    `the local host's name fits or its cell's title names it: ${JSON.stringify(layout.name)}`,
  );
  assert.deepEqual(layout.clipped, [], 'latency and counts are never clipped');
  assert.ok(
    Math.max(...layout.chipParts) - Math.min(...layout.chipParts) <= 1,
    `status bar chip parts share a center line: ${layout.chipParts}`,
  );
}

describe('Hosts and status bar look', () => {
  it('lines up the Hosts and Needs you headings and host rows in light and dark', async () => {
    await browser.waitUntil(async () => (await hosts()).hosts[0]?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    const name = (await hosts()).self.name;
    const local = [];
    for (let index = 0; index < 3; index++) local.push(await create(`Local thread ${index + 1}`));
    const remote = await create('Peer research thread', 'peer');
    await $(`.thread-row[data-thread="${remote}"] .thread-select`).click();
    await openBoard();
    await $('.hosts-block table').waitForDisplayed();
    await browser.waitUntil(
      async () => /\d+ ms/.test(await $('.status-bar .host-chip').getText()),
      { timeout: 15_000, timeoutMsg: 'the status bar never showed the round trip' },
    );
    const size = await browser.getWindowSize();
    try {
      const linked = await shoot('2-hosts');
      await setTheme('light');
      const resting = await hover(false);
      assert.notEqual(await hover(true), resting, 'a hovered row stands out');
      await settleAnimations();
      await shot('hosts-2-hosts-hover-light-1160');
      await hover(false);
      const control = process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL;
      await writeFile(join(control, 'blackhole'), '');
      await browser.waitUntil(
        async () =>
          (await hosts()).hosts.find((link) => link.name === 'peer')?.state !== 'connected',
        { timeout: 40_000, timeoutMsg: 'the peer link never dropped' },
      );
      await browser.waitUntil(
        () =>
          browser.execute(
            () =>
              document.querySelector('.hosts-block tr[data-host="peer"] td:nth-child(2)')
                ?.textContent === 'unreachable',
          ),
        { timeout: 15_000, timeoutMsg: 'the peer row never said unreachable' },
      );
      for (const theme of ['light', 'dark']) {
        await setTheme(theme);
        await shot(`hosts-unreachable-${theme}-1160`);
      }
      const down = await browser.execute(() => ({
        row: document.querySelector('.hosts-block tr[data-host="peer"]').className,
        board: document.querySelector('.status-board').textContent,
      }));
      assert.equal(down.row, 'down', 'the unreachable host row is dimmed');
      assert.doesNotMatch(
        down.board,
        /unavailable/,
        'no separate line repeats what the Hosts row says',
      );
      await rm(join(control, 'blackhole'), { force: true });
      await invoke('backend', { method: 'reconnect_host', params: { host: 'peer' } });
      await browser.waitUntil(
        async () =>
          (await hosts()).hosts.find((link) => link.name === 'peer')?.state === 'connected',
        { timeout: 30_000, timeoutMsg: 'the peer link never came back' },
      );
      await invoke('act', { action: { action: 'close_thread', id: remote } });
      await browser.waitUntil(
        async () => !(await invoke('snapshot')).threads.some((thread) => thread.id === remote),
        { timeout: 15_000, timeoutMsg: 'the hub kept its replica of the closed peer thread' },
      );
      await invoke('backend', { method: 'remove_host', params: { host: 'peer' } });
      await browser.refresh();
      await $(`.thread-row[data-thread="${local[0]}"] .thread-select`).click();
      await openBoard();
      await browser.waitUntil(
        () =>
          browser.execute(() => document.querySelectorAll('.hosts-block tbody tr').length === 1),
        { timeout: 15_000, timeoutMsg: 'the removed peer stayed on the status board' },
      );
      const alone = await shoot('0-hosts');
      assert.match(linked[0].chip, /\d+ ms/, 'the chip shows the peer it is on');
      for (const layout of linked) assertLayout(layout, 2, name);
      for (const layout of alone) assertLayout(layout, 1, name);
    } finally {
      await browser.setWindowSize(size.width, size.height);
    }
  });
});
