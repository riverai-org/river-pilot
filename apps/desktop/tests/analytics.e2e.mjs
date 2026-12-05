import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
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
  assert.equal(response.error, undefined);
  return response.result;
}

const act = (action) => invoke('act', { action });

async function create(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`.thread-row[data-thread="${id}"]`).waitForExist();
  return id;
}

const iso = (ms) => new Date(ms).toISOString();

/** `value` as the window formats numbers, which depends on its locale. */
const localNumber = (value) => browser.execute((value) => value.toLocaleString(), value);

/**
 * Model calls and web searches as the daemon records them, and a parent for
 * the subagent. The store's triggers log the thread change for the window
 * like any write.
 */
function seed({ child, parent, calls, searches }) {
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000; BEGIN IMMEDIATE');
    db.prepare("UPDATE threads SET body=json_set(body,'$.parent',?2) WHERE id=?1").run(
      child,
      parent,
    );
    const insert = db.prepare('INSERT INTO events(at,thread_id,body) VALUES(?,?,?)');
    for (const {
      thread,
      start,
      end,
      input,
      output,
      ttftMs = 600,
      firstVisibleMs,
      attempts,
      routing,
    } of calls) {
      const body = {
        kind: 'call',
        threadId: thread,
        responseId: `resp_${randomUUID()}`,
        requestedAt: iso(start),
        attemptRequestedAt: iso(start),
        startedAt: iso(start + Math.floor(ttftMs * 0.8)),
        firstItemAt: iso(start + ttftMs),
        completedAt: iso(end),
        usage: {
          input_tokens: input,
          cached_input_tokens: 0,
          cache_creation_input_tokens: 0,
          output_tokens: output,
        },
      };
      if (firstVisibleMs !== undefined) body.firstVisibleAt = iso(start + firstVisibleMs);
      if (attempts !== undefined) body.attempts = attempts;
      if (routing !== undefined) body.routing = routing;
      insert.run(iso(end), thread, JSON.stringify(body));
    }
    for (const { thread, at } of searches)
      insert.run(iso(at), thread, JSON.stringify({ kind: 'webSearch', threadId: thread }));
    db.exec('COMMIT');
  } finally {
    db.close();
  }
}

const page = '#panel-analytics .analytics';
const stat = (id) => $(`${page} [data-stat="${id}"] strong`);

async function expectStat(id, value) {
  await browser.waitUntil(async () => (await stat(id).getText()) === value, {
    timeoutMsg: `expected ${id} to read ${value}, it reads ${await stat(id).getText()}`,
  });
}

async function pick(group, label) {
  const button = $(`${page} [role="radiogroup"][aria-label="${group}"]`).$(`button=${label}`);
  await button.click();
  await browser.waitUntil(async () => (await button.getAttribute('aria-checked')) === 'true');
  await browser.waitUntil(async () => (await $(page).getAttribute('aria-busy')) !== 'true');
}

const layers = (chart) =>
  browser.execute(
    (page, chart) => [
      ...new Set(
        [
          ...document.querySelectorAll(`${page} section[aria-label="${chart}"] rect[data-layer]`),
        ].map((rect) => `${rect.getAttribute('data-layer')}=${rect.getAttribute('fill')}`),
      ),
    ],
    page,
    chart,
  );

describe('River Pilot analytics', () => {
  it('charts sampling threads by warp and tokens from recorded calls, live', async () => {
    await $('.status-bar').waitForExist();
    const lead = await create('Analytics lead');
    const other = await create('Analytics other');
    const child = await create('Analytics child');
    const build = await act({
      action: 'create_warp',
      name: 'Build',
      color: 0,
      threads: [lead, child],
    });
    const docs = await act({ action: 'create_warp', name: 'Docs', color: 5, threads: [other] });
    const buildId = build.id ?? build.warp?.id;
    const docsId = docs.id ?? docs.warp?.id;
    assert.ok(buildId && docsId, `create_warp returned ${JSON.stringify(build)}`);
    // Three threads sample at once for a minute: two top-level, one subagent.
    const now = Date.now();
    const minutes = (count) => now - count * 60_000;
    seed({
      child,
      parent: lead,
      calls: [
        {
          thread: lead,
          start: minutes(20),
          end: minutes(10),
          input: 5000,
          output: 1000,
          ttftMs: 650,
          firstVisibleMs: 1800,
          attempts: 2,
          routing: {
            baseUrl: 'https://gw.example/v1',
            model: 'claude-opus-4-6',
            effort: 'high',
            provider: 'hosted',
            providerName: 'Hosted Gateway',
            route: 'gateway',
            auth: 'session',
          },
        },
        {
          thread: other,
          start: minutes(15),
          end: minutes(12),
          input: 3000,
          output: 0,
          ttftMs: 420,
          firstVisibleMs: 1100,
          routing: {
            baseUrl: 'https://api.anthropic.com/v1',
            model: 'claude-opus-4-6',
            effort: 'high',
            provider: 'anthropic',
            providerName: 'Anthropic',
            route: 'direct',
            auth: 'env',
          },
        },
        {
          thread: child,
          start: minutes(14),
          end: minutes(13),
          input: 1000,
          output: 0,
          ttftMs: 300,
          routing: {
            baseUrl: 'https://api.openai.com/v1',
            model: 'gpt-5.4',
            provider: 'openai',
            providerName: 'OpenAI',
            route: 'direct',
            auth: 'env',
          },
        },
      ],
      searches: [
        ...[19, 17, 16, 11].map((ago) => ({ thread: lead, at: minutes(ago) })),
        ...[15, 13].map((ago) => ({ thread: other, at: minutes(ago) })),
        { thread: child, at: minutes(14) },
      ],
    });
    const midnight = new Date(now).setHours(0, 0, 0, 0);
    const seededToday = [
      [minutes(10), 6000],
      [minutes(12), 3000],
      [minutes(13), 1000],
    ].reduce((sum, [end, tokens]) => sum + (end >= midnight ? tokens : 0), 0);
    const searchesToday = [19, 17, 16, 11, 15, 13, 14].filter(
      (ago) => minutes(ago) >= midnight,
    ).length;

    await $(`.thread-row[data-thread="${lead}"] .thread-select`).click();
    await invoke('workflow', {
      threadId: lead,
      operation: 'ui',
      input: { action: 'open_document', document: 'analytics' },
    });
    await $(`${page}`).waitForDisplayed();
    assert.ok((await $('[role="tab"][aria-selected="true"]').getText()).includes('Analytics'));
    await pick('Window', '24h');
    await pick('Bucket', '5m');
    await expectStat('peak', '3');
    assert.deepEqual(
      (await layers('Parallel sampling threads')).sort(),
      [`${buildId}=var(--warp-0)`, `${docsId}=var(--warp-5)`].sort(),
    );
    assert.equal(await $(`${page} .analytics-peak`).isExisting(), true);
    assert.deepEqual((await layers('Tokens')).map((layer) => layer.split('=')[0]).sort(), [
      'input',
      'output',
    ]);

    // Model latency: range bars, auto-disambiguated providers, low-sample badges,
    // client-side Route/metric switches, and sortable summary table.
    const latencySection = `${page} section[aria-label="Model latency"]`;
    await $(`${latencySection} .analytics-latency-row`).waitForExist();
    assert.notEqual(await stat('median-ttft').getText(), '–');
    const latencyBarCount = () =>
      browser.execute(
        (selector) => document.querySelectorAll(`${selector} button.analytics-latency-row`).length,
        latencySection,
      );
    assert.equal(await latencyBarCount(), 3);
    const latencyText = await $(latencySection).getText();
    assert.ok(latencyText.includes('Hosted Gateway'), latencyText);
    assert.ok(latencyText.includes('Anthropic'), latencyText);
    assert.equal(await $(`${latencySection} [data-low-sample="true"]`).isExisting(), true);
    await pick('Route', 'Gateway');
    assert.equal(await latencyBarCount(), 1);
    await pick('Route', 'All routes');
    assert.equal(await latencyBarCount(), 3);
    await pick('Latency metric', 'First visible');
    // Child call has no firstVisibleAt, so First visible shows 2 bars + legacy footnote.
    assert.equal(await latencyBarCount(), 2);
    await pick('Latency metric', 'TTFT');
    assert.equal(await latencyBarCount(), 3);
    await $(`${latencySection} th[data-column="n"] button`).click();
    assert.equal(
      await $(`${latencySection} th[data-column="n"]`).getAttribute('aria-sort'),
      'descending',
    );

    // Web searches: stacked by warp and the threads that searched most.
    // The seeded events bypass the usage counter, so no quota is used.
    await expectStat('searches-today', String(searchesToday));
    assert.equal(
      await $(`${page} section[aria-label="Web searches"] [data-quota]`).getText(),
      `· 0 of ${await localNumber(10_000)} Serper daily limit used`,
    );
    assert.deepEqual(
      (await layers('Web searches')).sort(),
      [`${buildId}=var(--warp-0)`, `${docsId}=var(--warp-5)`].sort(),
    );
    const searchRows = () =>
      browser.execute(
        (page) =>
          [
            ...document.querySelectorAll(
              `${page} table[aria-label="Web searches by thread"] tbody tr`,
            ),
          ].map((row) => [
            row.getAttribute('data-thread'),
            ...[...row.querySelectorAll('td')].slice(0, 2).map((cell) => cell.textContent),
          ]),
        page,
      );
    assert.deepEqual(await searchRows(), [
      [lead, 'Analytics lead', '4'],
      [other, 'Analytics other', '2'],
      [child, 'Analytics child', '1'],
    ]);
    // The page scrolls itself; show the searches section's end.
    await browser.execute((page) => {
      const scroller = document.querySelector(page);
      scroller.scrollTop = scroller.scrollHeight;
    }, page);
    await browser.saveScreenshot(
      join(process.env.RIVER_PILOT_TEST_RESULTS, 'analytics-web-searches.png'),
    );

    await pick('Bucket', '1h');
    await expectStat('peak', '3');
    await pick('Threads', 'Subagents');
    await expectStat('peak', '1');
    assert.deepEqual(
      (await searchRows()).map(([thread]) => thread),
      [child],
    );
    assert.deepEqual(await layers('Parallel sampling threads'), [`${buildId}=var(--warp-0)`]);
    await pick('Threads', 'Top-level');
    await expectStat('peak', '2');
    await pick('Token view', 'By warp');
    assert.deepEqual(
      (await layers('Tokens')).sort(),
      [`${buildId}=var(--warp-0)`, `${docsId}=var(--warp-5)`].sort(),
    );
    await pick('Threads', 'All');

    // History: a call forty days back, past what the daemon keeps in
    // memory, is read from its store when the chart scrolls back to it.
    const day = 86_400_000;
    seed({
      child,
      parent: lead,
      calls: [
        {
          thread: lead,
          start: now - 40 * day,
          end: now - 40 * day + 60_000,
          input: 7000,
          output: 0,
          ttftMs: 510,
          routing: {
            baseUrl: 'https://api.openai.com/v1',
            model: 'archive-model',
            effort: 'high',
            provider: 'openai',
            providerName: 'OpenAI',
            route: 'direct',
            auth: 'env',
          },
        },
      ],
      searches: [],
    });
    await pick('Window', '30d');
    await pick('Bucket', '1d');
    const tokens = `${page} section[aria-label="Tokens"]`;
    await $(`${tokens} .analytics-earlier`).waitForExist();
    const liveWidth = Number(await $(`${tokens} svg`).getAttribute('width'));
    await browser.execute((scroller) => {
      document.querySelector(scroller).scrollLeft = 0;
    }, `${tokens} .analytics-scroll`);
    await browser.waitUntil(
      async () => Number(await $(`${tokens} svg`).getAttribute('width')) > 1.9 * liveWidth,
      { timeoutMsg: 'the page before the live window never joined the chart' },
    );
    // The page joins the chart as soon as the scroll reaches it, and its
    // bars once its read from the store returns.
    const earlierBars = () =>
      browser.execute(
        (chart, live) => {
          const before =
            Number(document.querySelector(`${chart} svg`).getAttribute('width')) - live;
          return [...document.querySelectorAll(`${chart} rect[data-layer]`)].filter(
            (rect) => Number(rect.getAttribute('x')) < before,
          ).length;
        },
        tokens,
        liveWidth,
      );
    await browser.waitUntil(async () => (await earlierBars()) > 0, {
      timeoutMsg: 'no token bar before the live window',
    });
    // The latency trend chart scrolls synchronously with Tokens and surfaces
    // models recorded only on the loaded historical scrollback page.
    await browser.waitUntil(
      async () =>
        (await $(`${latencySection} ul[aria-label="Latency trend series"]`).getText()).includes(
          'archive-model',
        ),
      { timeoutMsg: 'history-only latency model did not appear after scrollback' },
    );
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);

    // A real turn's model call (the fake provider reports 1200 input tokens,
    // 200 of them cached, and 80 output) reaches the open page with no reload.
    const format = (tokens) =>
      tokens >= 1000 ? `${(tokens / 1000).toFixed(tokens < 10_000 ? 2 : 1)}k` : String(tokens);
    await expectStat('tokens-today', format(seededToday));
    await act({ action: 'send', id: other, prompt: 'Report the analytics result.' });
    await expectStat('tokens-today', format(seededToday + 1280));
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);

    // A thread's title in the searches table opens it.
    await $(`${page} tr[data-thread="${other}"] button`).click();
    await $(`.thread-row[data-thread="${other}"].selected`).waitForDisplayed();
  });
});
