import assert from 'node:assert/strict';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { resizeWindow, setPaneWidth } from './pane-width.mjs';
import { setTheme } from './theme.mjs';

/**
 * With no saved height the pane ends at the board midpoint, whatever its
 * content, so Live history keeps its height as Needs you changes.
 */
export async function verifyStatusBoardDefaultSplit() {
  await browser.waitUntil(
    () =>
      browser.execute(() => {
        const board = document.querySelector('.status-board').getBoundingClientRect();
        const split = document.querySelector('.status-split').getBoundingClientRect();
        const handle = document.querySelector('.status-resizer');
        const pane = document.querySelector('.status-needs').getBoundingClientRect();
        const half = handle.getBoundingClientRect().height / 2;
        const midpoint = Math.round(board.height / 2 - (split.top - board.top) - half);
        const expected = Math.max(48, midpoint);
        const now = Number(handle.getAttribute('aria-valuenow'));
        return Math.abs(pane.height - expected) <= 1 && Math.abs(now - pane.height) <= 1;
      }),
    { timeoutMsg: 'The default Needs you split did not settle at the midpoint' },
  );
  assert.equal(
    await browser.execute(() => window.localStorage.getItem('river-pilot-status-needs-height')),
    null,
  );
  const history = await browser.execute(
    () => document.querySelector('.status-history-pane').getBoundingClientRect().height,
  );
  assert.ok(history >= 160, `Live history is ${history}px tall`);
}

export async function verifyStatusBoardInset() {
  const inset = await browser.execute(() => {
    const board = document.querySelector('#panel-needs .status-board');
    const left = (element) => element.getBoundingClientRect().left;
    const empty = board.querySelector('.needs-empty');
    const text = document.createRange();
    if (empty) text.selectNodeContents(empty);
    return {
      stat: left(board.querySelector('.status-stat-trigger > :first-child')),
      caret: left(board.querySelector('.status-needs .needs-human h2 .caret')),
      empty: empty ? text.getBoundingClientRect().left : null,
      rows: [...board.querySelectorAll('.status-needs [data-need-id]')].map(left),
    };
  });
  const near = (value) => Math.abs(value - inset.stat) <= 2;
  assert.ok(near(inset.caret), JSON.stringify(inset));
  if (inset.empty !== null) assert.ok(near(inset.empty), JSON.stringify(inset));
  for (const row of inset.rows) assert.ok(near(row), JSON.stringify(inset));
  return inset;
}

export async function verifyStatusBoardEmpty() {
  const inset = await verifyStatusBoardInset();
  assert.ok(inset.empty !== null && inset.rows.length === 0, JSON.stringify(inset));
  const empty = await browser.execute(() => {
    const pane = document.querySelector('#panel-needs .status-needs');
    const line = pane.querySelector('.needs-empty');
    const heading = pane.querySelector('.needs-human h2').getBoundingClientRect();
    const handle = document.querySelector('#panel-needs .status-resizer');
    const style = window.getComputedStyle(line);
    return {
      height: pane.getBoundingClientRect().height,
      content: pane.querySelector('.needs-human').getBoundingClientRect().height,
      split: Number(handle.getAttribute('aria-valuenow')),
      gap: line.getBoundingClientRect().top - heading.bottom,
      handleGap: handle.getBoundingClientRect().top - pane.getBoundingClientRect().bottom,
      fontSize: style.fontSize,
      lineHeight: style.lineHeight,
      muted: style.color === window.getComputedStyle(pane.querySelector('.section-toggle')).color,
    };
  });
  assert.ok(
    empty.content <= 64 && Math.abs(empty.height - empty.split) <= 1,
    JSON.stringify(empty),
  );
  assert.ok(empty.gap >= 0 && empty.gap <= 4, JSON.stringify(empty));
  assert.ok(Math.abs(empty.handleGap) <= 0.5, JSON.stringify(empty));
  assert.equal(empty.fontSize, '12px');
  assert.equal(empty.lineHeight, '18px');
  assert.equal(empty.muted, true);
}

export async function dragStatusSplit(distance) {
  return browser.execute((distance) => {
    const handle = document.querySelector('.status-resizer');
    const y = handle.getBoundingClientRect().top + 7;
    const calls = [];
    let captured;
    // WebDriver emits MouseEvents; synthetic PointerEvents need a capture target.
    handle.setPointerCapture = (id) => {
      captured = id;
      calls.push(['capture', id]);
    };
    handle.hasPointerCapture = (id) => captured === id;
    handle.releasePointerCapture = (id) => {
      captured = undefined;
      calls.push(['release', id]);
    };
    try {
      for (const [type, clientY] of [
        ['pointerdown', y],
        ['pointermove', y + distance],
        ['pointerup', y + distance],
      ])
        handle.dispatchEvent(
          new PointerEvent(type, {
            pointerId: 1,
            button: 0,
            clientY,
            bubbles: true,
            cancelable: true,
          }),
        );
    } finally {
      delete handle.setPointerCapture;
      delete handle.hasPointerCapture;
      delete handle.releasePointerCapture;
    }
    return calls;
  }, distance);
}

/**
 * Dragging the handle of an empty pane sets its height exactly, so the
 * handle moves with the pointer; a double-click returns it to the midpoint.
 */
export async function verifyStatusBoardEmptyDrag() {
  const split = () =>
    browser.execute(() => {
      const handle = document.querySelector('.status-resizer');
      return {
        top: handle.getBoundingClientRect().top,
        now: Number(handle.getAttribute('aria-valuenow')),
        min: Number(handle.getAttribute('aria-valuemin')),
        max: Number(handle.getAttribute('aria-valuemax')),
      };
    });
  for (const direction of [1, -1]) {
    const before = await split();
    const room = direction > 0 ? before.max - before.now : before.now - before.min;
    const distance = direction * Math.floor(room / 2);
    assert.ok(Math.abs(distance) >= 16, `No room to drag the split: ${JSON.stringify(before)}`);
    await dragStatusSplit(distance);
    await browser.waitUntil(
      async () => Math.abs((await split()).top - before.top - distance) <= 1,
      {
        timeoutMsg: `Dragging the empty Needs you split by ${distance}px did not move it from ${JSON.stringify(before)}`,
      },
    );
    assert.equal(
      await browser.execute(() => window.localStorage.getItem('river-pilot-status-needs-height')),
      String((await split()).now),
    );
  }
  await browser.execute(() =>
    document
      .querySelector('.status-resizer')
      .dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true })),
  );
  await verifyStatusBoardDefaultSplit();
}

export async function verifyStatusBoardSplit() {
  const handle = $('.status-resizer');
  await browser.execute(() => {
    const handle = document.querySelector('.status-resizer');
    handle.focus();
    handle.dispatchEvent(
      new window.KeyboardEvent('keydown', { key: 'Home', bubbles: true, cancelable: true }),
    );
  });
  await browser.waitUntil(async () => (await handle.getAttribute('aria-valuenow')) === '48');
  const needs = await browser.execute(() => {
    const needs = document.querySelector('.status-needs');
    const stats = document.querySelector('.status-stats');
    const top = stats.getBoundingClientRect().top;
    needs.scrollTop = needs.scrollHeight;
    return {
      overflow: needs.scrollHeight > needs.clientHeight,
      scrolled: needs.scrollTop > 0,
      fixed: top === stats.getBoundingClientRect().top,
    };
  });
  assert.deepEqual(needs, { overflow: true, scrolled: true, fixed: true });
  await browser.execute(() =>
    document
      .querySelector('.status-resizer')
      .dispatchEvent(
        new window.KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }),
      ),
  );
  await browser.waitUntil(async () => (await handle.getAttribute('aria-valuenow')) === '64');
  const capture = await dragStatusSplit(48);
  assert.deepEqual(capture, [
    ['capture', 1],
    ['release', 1],
  ]);
  await browser.waitUntil(async () => (await handle.getAttribute('aria-valuenow')) === '112');
  const dragged = await handle.getAttribute('aria-valuenow');
  assert.equal(
    await browser.execute(() => window.localStorage.getItem('river-pilot-status-needs-height')),
    dragged,
  );
  await browser.refresh();
  await handle.waitForDisplayed();
  assert.equal(await handle.getAttribute('aria-valuenow'), dragged);
  await browser.execute(() =>
    document
      .querySelector('.status-resizer')
      .dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true })),
  );
  await verifyStatusBoardDefaultSplit();
}

export async function verifyStatusBoardDensity() {
  const result = await browser.execute(() => {
    const board = document.querySelector('#panel-needs .status-board');
    const widthLimit = (element, ch) => {
      const probe = document.createElement('span');
      Object.assign(probe.style, {
        position: 'absolute',
        visibility: 'hidden',
        font: window.getComputedStyle(element).font,
        width: `${ch}ch`,
      });
      board.append(probe);
      const width = probe.getBoundingClientRect().width;
      probe.remove();
      return width;
    };
    const stats = board.querySelector('.status-stats');
    const metrics = [...stats.querySelectorAll('.status-stat-trigger')];
    const boxes = metrics.map((metric) => metric.getBoundingClientRect());
    return {
      statsFit: stats.scrollWidth <= stats.clientWidth,
      statsHeight: stats.getBoundingClientRect().height,
      statGaps: boxes.slice(1).map((box, index) => box.left - boxes[index].right),
      statInnerGaps: metrics.flatMap((metric) => {
        const children = [...metric.children].map((child) => child.getBoundingClientRect());
        return children.slice(1).map((box, index) => box.left - children[index].right);
      }),
      completeGrammar: [
        ...board.querySelectorAll('.status-sentence > .status-text:not([data-link-kind])'),
      ].every((text) => text.scrollWidth <= text.clientWidth),
      chips: [...board.querySelectorAll('.message-reference')]
        .filter((chip) => chip.getClientRects().length > 0)
        .map((chip) => {
          const style = window.getComputedStyle(chip);
          const box = chip.getBoundingClientRect();
          return {
            label: chip.textContent,
            kind: chip.dataset.partKind ?? chip.dataset.linkKind,
            width: box.width,
            limit: chip.closest('.status-stat-popover')
              ? chip.parentElement.clientWidth
              : widthLimit(chip, 28),
            height: box.height,
            fontSize: Number.parseFloat(style.fontSize),
            paddingTop: style.paddingTop,
            paddingBottom: style.paddingBottom,
            border: style.borderWidth,
            warped: chip.classList.contains('status-warp-cue'),
            fill: style.backgroundColor,
            title: chip.title,
            tooltip: document
              .getElementById(chip.getAttribute('aria-describedby'))
              ?.querySelector('strong')?.textContent,
            overflow: window.getComputedStyle(chip.lastElementChild).textOverflow,
            icon: chip.querySelector('.thread-pr-icon svg')
              ? {
                  width: chip.querySelector('svg').getBoundingClientRect().width,
                  height: chip.querySelector('svg').getBoundingClientRect().height,
                  right: chip.querySelector('svg').getBoundingClientRect().right,
                  textLeft: chip.lastElementChild.getBoundingClientRect().left,
                  fill: window.getComputedStyle(chip.querySelector('svg')).fill,
                  stroke: window.getComputedStyle(chip.querySelector('svg')).stroke,
                }
              : null,
          };
        }),
      text: [...board.querySelectorAll('.status-sentence .status-text')].map((text) => {
        const style = window.getComputedStyle(text);
        return {
          width: text.getBoundingClientRect().width,
          limit: widthLimit(text, 72),
          fill: style.backgroundColor,
          border: style.borderWidth,
          overflow: style.textOverflow,
          title: text.title,
        };
      }),
      decisions: [...board.querySelectorAll('.needs-human [data-kind="decision"]')].map((row) => {
        const style = window.getComputedStyle(row);
        const title = row.querySelector('.need-title');
        const declaration = row.querySelector('.need-declaration');
        const declarationStyle = window.getComputedStyle(declaration);
        return {
          edges: [
            style.borderTopWidth,
            style.borderRightWidth,
            style.borderBottomWidth,
            style.borderLeftWidth,
          ],
          radius: style.borderRadius,
          fill: style.backgroundColor,
          titleOverflow: window.getComputedStyle(title).textOverflow,
          declarationHeight:
            declaration.getBoundingClientRect().height -
            Number.parseFloat(declarationStyle.paddingTop) -
            Number.parseFloat(declarationStyle.paddingBottom),
          declarationLineHeight: Math.max(
            Number.parseFloat(declarationStyle.lineHeight),
            declaration.querySelector('.status-link-thread')?.getBoundingClientRect().height ?? 0,
          ),
          declarationWrap: declarationStyle.whiteSpace,
          actions: [...row.querySelectorAll('button:not(.status-link-thread)')].map((button) => {
            const style = window.getComputedStyle(button);
            return { border: style.borderWidth, fill: style.backgroundColor };
          }),
        };
      }),
    };
  });
  assert.ok(result.completeGrammar, 'Actors, verbs and prepositions stay visible');
  assert.ok(result.statsFit, 'the totals fit on one row without scrolling');
  assert.equal(result.statsHeight, 28);
  assert.equal(result.statGaps.length, 4);
  for (const gap of result.statGaps) assert.ok(gap >= 8, `Stat gap ${gap}px is below 8px`);
  for (const gap of result.statInnerGaps)
    assert.ok(Math.abs(gap - 6) < 0.5, `Stat inner gap ${gap}px`);
  assert.ok(result.chips.length > 0);
  for (const chip of result.chips) {
    assert.ok(['thread', 'pr', 'warp'].includes(chip.kind), JSON.stringify(chip));
    assert.ok(chip.width <= chip.limit + 0.5, JSON.stringify(chip));
    assert.equal(chip.height, 20, JSON.stringify(chip));
    assert.ok(chip.fontSize >= 11 && chip.fontSize <= 12, JSON.stringify(chip));
    assert.equal(chip.paddingTop, '2px');
    assert.equal(chip.paddingBottom, '2px');
    assert.equal(chip.border, chip.warped ? '1px 1px 1px 2px' : '1px');
    assert.notEqual(chip.fill, 'rgba(0, 0, 0, 0)');
    if (chip.tooltip) assert.equal(chip.title, '');
    else assert.ok(chip.title);
    assert.equal(chip.overflow, 'ellipsis');
    if (chip.kind === 'warp') assert.equal(chip.warped, true);
    if (chip.kind === 'pr') {
      assert.match(chip.label, /^#\d+$/);
      assert.ok(chip.icon, JSON.stringify(chip));
      assert.equal(chip.icon.width, 12);
      assert.equal(chip.icon.height, 12);
      assert.ok(chip.icon.right < chip.icon.textLeft, JSON.stringify(chip));
      assert.notEqual(chip.icon.fill, 'none');
      assert.equal(chip.icon.stroke, 'none');
    }
  }
  for (const text of result.text) {
    assert.ok(text.width <= text.limit + 0.5, JSON.stringify(text));
    assert.equal(text.fill, 'rgba(0, 0, 0, 0)');
    assert.equal(text.border, '0px');
    assert.equal(text.overflow, 'ellipsis');
    assert.ok(text.title);
  }
  for (const decision of result.decisions) {
    assert.deepEqual(decision.edges, ['0px', '0px', '1px', '0px']);
    assert.equal(decision.radius, '0px');
    assert.equal(decision.fill, 'rgba(0, 0, 0, 0)');
    assert.equal(decision.titleOverflow, 'ellipsis');
    assert.equal(decision.declarationWrap, 'nowrap');
    assert.ok(
      decision.declarationHeight <= decision.declarationLineHeight + 0.5,
      JSON.stringify(decision),
    );
    for (const action of decision.actions) {
      assert.equal(action.border, '0px');
      assert.equal(action.fill, 'rgba(0, 0, 0, 0)');
    }
  }
  return result;
}

export async function verifyStatusBoardHistory(page) {
  const result = await browser.executeAsync(async (page, done) => {
    const fetch = window.fetch;
    const endpoint = window.__TAURI_INTERNALS__.convertFileSrc('workflow', 'ipc');
    // The board shows a question once, so each copy of a question's row is its own question.
    const copy = (event, name) => ({
      ...event,
      id: `layout:${name}`,
      itemId: event.itemId && `${event.itemId}:${name}`,
    });
    const events = Array.from({ length: 200 }, (_, index) => {
      const at = new Date(Date.now() - index * 60_000).toISOString();
      return {
        ...copy(page.events[index % page.events.length], index),
        at,
        cursor: { at, source: 0, id: 1000 - index },
      };
    });
    let live = false;
    let olderRequests = 0;
    window.fetch = (input, options) => {
      if (input === endpoint && JSON.parse(options.body).operation === 'status_activity') {
        const { input: asked } = JSON.parse(options.body);
        const older = Boolean(asked.before || asked.cursor);
        if (older) olderRequests++;
        const latest = live
          ? [copy(events[0], 'new'), ...events.slice(0, 100)]
          : events.slice(0, 100);
        const before = older ? null : { at: events[99].at, source: 0, id: 99 };
        const response = {
          ...page,
          events: older ? events.slice(100) : latest,
          before,
          cursor: { fixture: before },
        };
        return Promise.resolve(
          new window.Response(JSON.stringify(response), {
            headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
          }),
        );
      }
      return fetch(input, options);
    };
    const frame = () => new Promise((resolve) => window.requestAnimationFrame(resolve));
    const ready = async (predicate, description) => {
      const deadline = window.performance.now() + 10_000;
      while (!predicate()) {
        if (window.performance.now() >= deadline)
          throw new Error(`Timed out waiting for ${description}`);
        await frame();
      }
      await frame();
    };
    const viewButton = async (label) => {
      document.querySelector('button[aria-label="Show right pane"]:not(:disabled)')?.click();
      const row = () => document.querySelector(`.workspace-empty button[aria-label="${label}"]`);
      const chooser = 'button[aria-label="Views"]';
      await ready(() => row() ?? document.querySelector(chooser), 'Views chooser');
      if (row()) return row();
      document.querySelector(chooser).click();
      const menu = '[role="menu"][aria-label="Views"]';
      await ready(() => document.querySelector(menu), 'Views menu');
      return [...document.querySelectorAll(`${menu} [role="menuitem"]`)].find((item) =>
        item.textContent.startsWith(label),
      );
    };
    const query = (selector) => document.querySelector(`#panel-needs ${selector}`);
    const bottom = () => {
      const history = query('.status-history');
      return Math.abs(history.scrollHeight - history.scrollTop - history.clientHeight) < 2;
    };
    try {
      document.querySelector('[aria-label="Close Status board"]').click();
      await ready(() => !document.querySelector('#panel-needs'), 'closed board');
      (await viewButton('Status board')).click();
      await ready(
        () => query('[data-status-id="layout:0"]') && bottom(),
        'bottom-anchored history',
      );
      const fixed = ['.status-heading', '.status-stats', '.status-needs', '.status-resizer'].map(
        (selector) => query(selector).getBoundingClientRect().top,
      );
      live = true;
      document.querySelector('#tab-plans').click();
      await ready(() => document.querySelector('#panel-plans:not([hidden])'), 'Plans tab');
      document.querySelector('#tab-needs').click();
      await ready(
        () => query('[data-status-id="layout:new"]') && bottom(),
        'new event pinned at bottom',
      );
      const history = query('.status-history');
      history.scrollTop = 0;
      history.dispatchEvent(new Event('scroll'));
      await ready(
        () => olderRequests > 0 && history.scrollTop > 0,
        'older page above the scroll anchor',
      );
      const newestOlder = query('[data-status-id="layout:100"]');
      const anchor = [...document.querySelectorAll('#panel-needs [data-status-id]')].find(
        (row) => Math.abs(row.offsetTop - newestOlder.offsetTop - newestOlder.offsetHeight) < 1,
      );
      const anchorOffset = anchor.getBoundingClientRect().top - history.getBoundingClientRect().top;
      const fixedAfter = [
        '.status-heading',
        '.status-stats',
        '.status-needs',
        '.status-resizer',
      ].map((selector) => query(selector).getBoundingClientRect().top);
      history.scrollTop = history.scrollHeight;
      history.dispatchEvent(new Event('scroll'));
      await ready(
        () => query('[data-status-id="layout:new"]') && bottom(),
        'latest event after reading older history',
      );
      const rows = [...document.querySelectorAll('#panel-needs [data-status-id^="layout:"]')];
      const neutral = window.getComputedStyle(
        query('.status-actor') ?? query('.status-link-thread'),
      ).color;
      done({
        fixed,
        fixedAfter,
        anchorOffset,
        olderRequests,
        rows: rows.length,
        newest: rows.at(-1).dataset.statusId,
        plainRows: rows.every((row) => {
          const style = window.getComputedStyle(row);
          return ['borderTopWidth', 'borderBottomWidth', 'borderRightWidth'].every(
            (edge) => style[edge] === '0px',
          );
        }),
        neutralChips: rows.every((row) =>
          [...row.querySelectorAll('.message-reference')].every(
            (chip) => window.getComputedStyle(chip).color === neutral,
          ),
        ),
        sentences: rows.map((row) => {
          const event =
            events[
              row.dataset.statusId === 'layout:new' ? 0 : Number(row.dataset.statusId.split(':')[1])
            ];
          const style = window.getComputedStyle(row);
          return {
            event,
            parts: [...row.querySelector('.status-sentence').children].map((part) => ({
              label: part.textContent,
              kind: part.dataset.partKind,
              chip: part.classList.contains('message-reference'),
            })),
            railWidth: style.borderLeftWidth,
          };
        }),
      });
    } catch (error) {
      done({ error: String(error) });
    } finally {
      window.fetch = fetch;
    }
  }, page);
  assert.equal(result.error, undefined);
  assert.deepEqual(result.fixedAfter, result.fixed);
  assert.equal(result.anchorOffset, 0);
  assert.equal(result.olderRequests, 1);
  assert.ok(result.rows > 0 && result.rows < 100);
  assert.equal(result.newest, 'layout:new');
  assert.ok(result.plainRows, 'History rows have no card borders');
  assert.ok(result.neutralChips, 'Chips stay neutral');
  for (const { event, parts, railWidth } of result.sentences) {
    assert.ok(parts.length >= 3, 'Each event has actor, verb and object');
    assert.deepEqual(
      parts,
      event.parts.map((part) => ({
        label: part.kind === 'thread' ? `@${part.title ?? part.label}` : part.label,
        kind: part.kind,
        chip: part.kind !== 'text',
      })),
    );
    assert.equal(railWidth, '0px');
  }
}

/**
 * Window width and height, and the document pane width the status board
 * renders in. Both windows have three columns: under 1,100 px the pane is a
 * sheet with no splitter to drag.
 */
const STRIP_SIZES = [
  [1440, 900, 640],
  [1160, 768, 420],
];

/** Checks the totals fit on one row at a wide and a narrow pane, in light and dark, with a screenshot of each. */
export async function verifyStatsStripFits() {
  const size = await browser.getWindowSize();
  const theme = await browser.execute(() => window.localStorage.getItem('river-pilot-theme'));
  const pane = await browser.execute(
    () => document.querySelector('.document-pane').getBoundingClientRect().width,
  );
  try {
    for (const [width, height, paneWidth] of STRIP_SIZES) {
      await resizeWindow(width, height);
      assert.equal(await setPaneWidth(paneWidth), paneWidth, 'the pane takes the dragged width');
      for (const shade of ['light', 'dark']) {
        await setTheme(shade);
        if (process.env.RIVER_PILOT_TEST_RESULTS)
          await browser.saveScreenshot(
            join(process.env.RIVER_PILOT_TEST_RESULTS, `stats-strip-${shade}-${width}.png`),
          );
        const strip = await browser.execute(() => {
          const stats = document.querySelector('.status-stats');
          return {
            scroll: stats.scrollWidth,
            client: stats.clientWidth,
            labels: [...stats.querySelectorAll('.status-stat-trigger')].map(
              (trigger) => trigger.textContent,
            ),
          };
        });
        assert.ok(
          strip.scroll <= strip.client,
          `the totals fit at a ${paneWidth}px pane: ${JSON.stringify(strip)}`,
        );
      }
    }
  } finally {
    await browser.setWindowSize(size.width, size.height);
    await setPaneWidth(Math.round(pane));
    if (theme) await setTheme(theme);
  }
}
