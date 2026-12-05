import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, readFile, rename, writeFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';
import { startDecisionFixture } from './needs-decision-fixture.mjs';
import {
  measureStatusBoard,
  PAINT_BASELINE_RATIO,
  PAINT_BUDGET_MS,
  PAINT_SAMPLES,
} from './status-board-timing.mjs';
import {
  verifyStatusBoardDensity,
  verifyStatusBoardDefaultSplit,
  verifyStatusBoardEmpty,
  verifyStatusBoardEmptyDrag,
  verifyStatusBoardInset,
  verifyStatusBoardHistory,
  verifyStatusBoardSplit,
  verifyStatsStripFits,
} from './status-board-layout.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  if (response.error) throw new Error(response.error);
  return response.value;
}

const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });

/**
 * Writes a screenshot for the docs once every name this machine shows is the
 * runner's fixture name (`RIVER_PILOT_TEST_HOST_NAME`), never the real machine's.
 */
async function saveDocScreenshot(path) {
  const fixture = process.env.RIVER_PILOT_TEST_HOST_NAME;
  assert.ok(fixture, 'the runner names this machine');
  const { self } = await invoke('backend', { method: 'hosts', params: {} });
  assert.equal(self.name, fixture);
  assert.equal(await $('.status-bar .host-chip-text').getText(), fixture);
  assert.deepEqual(
    await browser.execute(
      (board) =>
        [...document.querySelectorAll(`${board} .status-hosts tr[data-host]`)].map((row) =>
          row.getAttribute('data-host'),
        ),
      board,
    ),
    [fixture],
  );
  await mkdir(dirname(path), { recursive: true });
  // Two frames: the one that lays out what the checks above read, and the
  // one that paints it. A capture sooner can catch the narrow window's
  // overlay pane half composited.
  await browser.executeAsync((done) =>
    window.requestAnimationFrame(() => window.requestAnimationFrame(done)),
  );
  await browser.saveScreenshot(path);
}
const act = (action) => invoke('act', { action });
const board = '#panel-needs .status-board';
const chip = (kind, id) => `[data-link-kind="${kind}"][data-link-id="${id}"]`;
const row = (kind, linkKind, id) =>
  $(`${board} [data-status-kind="${kind}"]:has(${chip(linkKind, id)})`);

async function create(title) {
  const id = randomUUID();
  await workflow(id, 'create', { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE });
  return id;
}

async function openBoard(id, document = 'status') {
  const select = $(`.thread-row[data-thread="${id}"] .thread-select`);
  await select.waitForDisplayed();
  await select.click();
  await $(`.thread-row[data-thread="${id}"].selected`).waitForDisplayed();
  await workflow(id, 'ui', { action: 'open_document', document });
  await $(`${board}`)
    .waitForDisplayed()
    .catch(async (error) => {
      const shown = await browser.execute(
        (id) => ({
          tab: document.querySelector('[role="tab"][aria-selected="true"]')?.textContent ?? null,
          workspace: window.localStorage.getItem(`river-pilot-workspace-${id}`),
          queued: window.localStorage.getItem('river-pilot-pending-intents:hub'),
        }),
        id,
      );
      const host = (await invoke('snapshot')).threads.find((thread) => thread.id === id);
      throw new Error(
        `${error.message}; the window shows ${JSON.stringify(shown)}, the host's document is ${JSON.stringify(host?.document)}`,
        { cause: error },
      );
    });
  await $('#panel-needs:not([hidden])').waitForDisplayed();
  assert.ok((await $('[role="tab"][aria-selected="true"]').getText()).includes('Status board'));
  assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
}

async function expectStat(id, value) {
  const count = $(`${board} [data-stat="${id}"] .status-stat-value`);
  await count.waitForDisplayed();
  await browser.waitUntil(async () => (await count.getText()) === String(value), {
    timeoutMsg: `Status board ${id} did not become ${value}`,
  });
}

async function replaceForge(contents) {
  const path = process.env.RIVER_PILOT_TEST_FORGE;
  const temporary = `${path}.${randomUUID()}.tmp`;
  await writeFile(temporary, contents);
  await rename(temporary, path);
}

async function assertPrOpens(link, url) {
  await browser.execute(() => {
    const fetch = window.fetch;
    const endpoint = window.__TAURI_INTERNALS__.convertFileSrc('plugin:opener|open_url', 'ipc');
    window.statusBoardPrOpens = [];
    window.fetch = (input, options) => {
      if (input === endpoint) {
        window.statusBoardPrOpens.push(JSON.parse(options.body).url);
        return Promise.resolve(
          new window.Response('null', {
            headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
          }),
        );
      }
      return fetch(input, options);
    };
    window.restoreStatusBoardFetch = () => {
      window.fetch = fetch;
    };
  });
  try {
    await link.scrollIntoView();
    await link.click();
    await browser.waitUntil(async () =>
      browser.execute(() => window.statusBoardPrOpens.length === 1),
    );
    assert.deepEqual(await browser.execute(() => window.statusBoardPrOpens), [url]);
  } finally {
    await browser.execute(() => window.restoreStatusBoardFetch());
  }
}

const prNeed = (url) => $(`${board} .need-question:has(.need-pr-link[href="${url}"])`);

async function verifyPrSummary(pr) {
  const item = prNeed(pr.url);
  await item.waitForDisplayed();
  const status = item.$('.pr-merge-state');
  const failed = pr.checkDetails.filter((check) => check.state === 'failed');
  assert.equal(
    await browser.execute((element) => element.innerText, await status),
    `${failed.length} failing · 2 review issues`,
  );
  assert.equal((await status.$$('a.pr-status-token')).length, 1);
  const layout = await browser.execute(
    (item) => {
      const status = item.querySelector('.pr-merge-state');
      return {
        statusHeight: status.getBoundingClientRect().height,
        lineHeight: parseFloat(window.getComputedStyle(status).lineHeight),
      };
    },
    await item,
  );
  assert.ok(layout.statusHeight <= layout.lineHeight + 1, JSON.stringify(layout));
  const token = status.$('a.failed');
  assert.equal(await token.getAttribute('title'), null);
  await browser.execute(
    (element) => {
      element.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    },
    await token,
  );
  const tooltip = $('.thread-tooltip:popover-open');
  await tooltip.waitForDisplayed();
  const links = await tooltip.$$('.pr-check-link');
  assert.equal(links.length, 8);
  for (const [index, link] of links.entries()) {
    assert.equal(await link.getText(), failed[index].name);
    assert.equal(await link.getAttribute('href'), failed[index].link);
  }
  assert.ok((await tooltip.getText()).includes('+14 more'));
  await browser.execute(
    (token, link) => {
      token.dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget: link }));
      link.dispatchEvent(new MouseEvent('mouseover', { bubbles: true, relatedTarget: token }));
    },
    await token,
    await links[0],
  );
  await assertPrOpens(links[0], failed[0].link);
  await browser.keys('Escape');
  await tooltip.waitForDisplayed({ reverse: true });
  await assertPrOpens(token, `${pr.url}/checks`);
}

async function serveHistory(page) {
  await browser.execute((page) => {
    const fetch = window.fetch;
    const endpoint = window.__TAURI_INTERNALS__.convertFileSrc('workflow', 'ipc');
    window.fetch = (input, options) =>
      input === endpoint && JSON.parse(options.body).operation === 'status_activity'
        ? Promise.resolve(
            new window.Response(JSON.stringify(page), {
              headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
            }),
          )
        : fetch(input, options);
    window.restoreStatusHistory = () => {
      window.fetch = fetch;
    };
  }, page);
}

describe('Status board', () => {
  it('opens an empty Needs you at the board midpoint over tall history and drags its split', async () => {
    await $('.status-bar').waitForExist();
    const size = await browser.getWindowSize();
    const observer = await create('Status board empty split');
    const { events } = JSON.parse(await readFile('tests/fixtures/status-board.json', 'utf8'));
    await serveHistory({
      ...(await workflow('', 'status_activity')),
      before: null,
      events: Array.from({ length: 100 }, (_, index) => ({
        ...events[index % events.length],
        id: `empty:${index}`,
        at: new Date(Date.now() - index * 60_000).toISOString(),
      })),
    });
    try {
      await browser.setWindowSize(900, 1000);
      await openBoard(observer, 'needs');
      await $(`${board} [data-status-id="empty:0"]`).waitForExist();
      await verifyStatusBoardDefaultSplit();
      await verifyStatusBoardEmpty();
      await saveDocScreenshot(
        process.env.RIVER_PILOT_STATUS_EMPTY_SCREENSHOT ?? 'docs/status-board/after-empty.png',
      );
      await verifyStatusBoardEmptyDrag();
    } finally {
      await browser.execute(() => window.restoreStatusHistory());
      await browser.setWindowSize(size.width, size.height);
    }
    await $('[aria-label="Close Status board"]').click();
  });

  it('streams child, PR, merge, and retirement activity and keeps its chips live after reload', async () => {
    const parent = await create('Status board parent');
    const observer = await create('Status board observer');
    await openBoard(observer, 'status');
    const group = await workflow(parent, 'warp', { op: 'create', name: 'Status board delivery' });
    await workflow(parent, 'warp', { op: 'assign', warp: group.id });
    const baseline = (await workflow('', 'status_activity')).stats;
    const originalForge = await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8');
    const forge = JSON.parse(originalForge);
    const url = 'https://github.com/river-pilot/repo/pull/71';
    forge[url] = {
      ...forge['https://github.com/river-pilot/repo/pull/41'],
      id: 'PR_71',
      url,
      number: 71,
      title: 'Status board lifecycle change',
      state: 'OPEN',
      mergedAt: null,
      reviewDecision: 'APPROVED',
      mergeStateStatus: 'CLEAN',
      statusCheckRollup: [{ name: 'Tests', status: 'COMPLETED', conclusion: 'SUCCESS' }],
    };
    try {
      await replaceForge(JSON.stringify(forge));
      const child = await workflow(parent, 'warp', {
        op: 'spawn',
        title: 'Status board child',
        prompt: `attach pr fixture ${url}`,
      });
      await browser.waitUntil(async () => {
        const details = await workflow(child.id, 'details', { view: 'full' });
        return details.thread.delegation === 'result_ready' && details.thread.status === 'idle';
      });
      assert.ok(
        (await readTranscript(invoke, child.id)).some(
          (item) => item.tool?.name === 'attach_pr' && item.state === 'complete',
        ),
      );
      const attached = (await workflow(parent, 'details', { view: 'full' })).prs.find(
        (pr) => pr.url === url,
      );
      assert.equal(attached.via, child.id);
      await row('spawn', 'thread', child.id).waitForDisplayed();
      await row('pr_open', 'pr', url).waitForDisplayed();
      await expectStat('prs-open', baseline.prs.open + 1);
      await expectStat('prs-green', baseline.prs.green + 1);
      await verifyStatsStripFits();
      for (const metric of ['prs-open', 'prs-green']) {
        await $(`[data-stat="${metric}"] .status-stat-trigger`).click();
        const popover = $('.status-stat-popover:popover-open');
        await popover.waitForDisplayed();
        const prLink = popover.$(`a[href="${url}"]`);
        await prLink.waitForDisplayed();
        await verifyStatusBoardDensity();
        await saveDocScreenshot('docs/status-board/after-stats.png');
        await assertPrOpens(prLink, url);
        await popover.waitForDisplayed({ reverse: true });
      }
      await $('[data-stat="prs-open"] .status-stat-trigger').click();
      await $('.status-stat-popover:popover-open').$(`[data-link-id="${parent}"]`).click();
      await browser.waitUntil(
        async () => (await $('.title-bar h1').getText()) === 'Status board parent',
      );
      await openBoard(observer);
      assert.ok((await row('spawn', 'thread', child.id).getText()).includes('Status board parent'));
      assert.ok((await row('pr_open', 'pr', url).getText()).includes('#71'));
      await assertPrOpens(row('pr_open', 'pr', url).$(chip('pr', url)), url);

      forge[url].state = 'MERGED';
      forge[url].mergedAt = new Date().toISOString();
      await replaceForge(JSON.stringify(forge));
      await workflow(parent, 'refresh_prs');
      await row('pr_merge', 'pr', url).waitForDisplayed();
      await expectStat('prs-open', baseline.prs.open);
      const accepted = await workflow(parent, 'warp', { op: 'finish', thread: child.id });
      assert.equal(accepted.placement, 'retired');
      await row('retire', 'thread', child.id).waitForDisplayed();
      const stats = (await workflow('', 'status_activity')).stats;
      await expectStat('waiting', stats.threads.waiting);
      assert.deepEqual(
        await browser.execute(() =>
          [...document.querySelectorAll('.status-stats .status-stat-label')].map(
            (el) => el.textContent,
          ),
        ),
        ['Open', 'Green', 'Waiting', 'Running', 'Idle'],
      );
      const events = await browser.execute(
        (board) =>
          [...document.querySelectorAll(`${board} [data-status-id]`)].map((row) => ({
            id: row.dataset.statusId,
            kind: row.dataset.statusKind,
            links: [...row.querySelectorAll('[data-link-id]')].map((link) => link.dataset.linkId),
          })),
        board,
      );
      assert.equal(new Set(events.map((event) => event.id)).size, events.length);
      // Live history keeps the earlier test's fixture rows, which have
      // these kinds too: find this lifecycle's own rows by their chips.
      const at = (kind, id) =>
        events.findIndex((event) => event.kind === kind && event.links.includes(id));
      const [spawned, opened, merged, retired] = [
        at('spawn', child.id),
        at('pr_open', url),
        at('pr_merge', url),
        at('retire', child.id),
      ];
      assert.ok(spawned >= 0 && opened >= 0 && merged >= 0 && retired >= 0, JSON.stringify(events));
      assert.ok(retired > merged, JSON.stringify(events));
      assert.ok(merged > opened, JSON.stringify(events));
      assert.equal(await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8'), JSON.stringify(forge));

      await browser.refresh();
      for (const [kind, linkKind, id] of [
        ['spawn', 'thread', child.id],
        ['pr_open', 'pr', url],
        ['pr_merge', 'pr', url],
        ['retire', 'thread', child.id],
      ])
        await row(kind, linkKind, id).waitForExist();
      const warpChip = row('spawn', 'thread', child.id).$(chip('warp', group.id));
      await warpChip.scrollIntoView();
      await warpChip.click();
      await $(`.sidebar [data-warp-filter="${group.id}"]`).waitForDisplayed();
      await $(`.sidebar .thread-row[data-thread="${parent}"]`).waitForDisplayed();
      assert.equal(await $(`.sidebar .thread-row[data-thread="${observer}"]`).isExisting(), false);
      await $('[aria-label="Clear warp filter"]').click();
      await $(`.sidebar .thread-row[data-thread="${observer}"]`).waitForDisplayed();
      const retiredEvent = await row('retire', 'thread', child.id).getAttribute('data-status-id');
      const childChip = row('retire', 'thread', child.id).$(chip('thread', child.id));
      await childChip.scrollIntoView();
      await browser.execute(
        (element) => {
          element.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
        },
        await childChip,
      );
      const tooltip = $('.thread-tooltip:popover-open');
      await tooltip.waitForDisplayed();
      assert.ok((await tooltip.getText()).includes('Status board child'));
      assert.ok((await tooltip.getText()).includes(group.name));
      assert.equal(await tooltip.$('.thread-tooltip-swatch').isExisting(), true);
      assert.equal(await tooltip.$('.thread-indicator').isExisting(), true);
      assert.equal(await $(`${board} .history-rail`).isExisting(), false);
      await childChip.click();
      await tooltip.waitForExist({ reverse: true });
      await browser.waitUntil(
        async () => (await $('.title-bar h1').getText()) === 'Status board child',
      );
      const source = $(`${board} .status-event-detail[data-record-id="${retiredEvent}"]`);
      await source.waitForDisplayed();
      await browser.waitUntil(() =>
        browser.execute(
          (id) =>
            document.activeElement
              ?.closest('.status-event-detail')
              ?.getAttribute('data-record-id') === id,
          retiredEvent,
        ),
      );
      assert.equal(
        (await workflow(child.id, 'details', { view: 'full' })).thread.placement,
        'retired',
      );
    } finally {
      await replaceForge(originalForge);
    }
  });

  it('opens the recorded milestone and focuses the pending question from history chips', async () => {
    const owner = await create('Status board records');
    const observer = await create('Status board records observer');
    await openBoard(observer);
    const milestone = await workflow(owner, 'milestone', {
      title: 'Status board recorded result',
      kind: 'feature',
      state: 'completed',
      evidence: ['tests/status-board.e2e.mjs'],
      revision: 0,
      area: 'desktop',
    });
    const milestoneChip = row('milestone', 'milestone', milestone.id).$(
      chip('milestone', milestone.id),
    );
    await milestoneChip.waitForDisplayed();
    await milestoneChip.click();
    const title = $('[aria-label="Milestone title"]');
    await title.waitForDisplayed();
    assert.equal(await title.getValue(), 'Status board recorded result');
    assert.equal(await $('[aria-label="Milestone state"]').getValue(), 'completed');
    assert.equal(
      await $('[aria-label="Milestone evidence"]').getValue(),
      'tests/status-board.e2e.mjs',
    );
    await $('.modal .row button[type="button"]').click();
    await title.waitForExist({ reverse: true });
    await openBoard(observer);
    const waitingBefore = (await workflow('', 'status_activity')).stats.threads.waiting;
    await act({
      action: 'send',
      id: owner,
      prompt: 'question fixture',
      skills: [],
      attachments: [],
    });
    let question;
    await browser.waitUntil(async () => {
      question = (await readTranscript(invoke, owner)).find(
        (item) => item.kind === 'question' && item.state === 'pending',
      );
      return Boolean(question);
    });
    const questionChip = row('question', 'question', question.id).$(chip('question', question.id));
    await questionChip.waitForDisplayed();
    await expectStat('waiting', waitingBefore + 1);
    await $('[data-stat="waiting"] .status-stat-trigger').click();
    const waitingChip = $('.status-stat-popover:popover-open').$(`[data-link-id="${owner}"]`);
    await waitingChip.waitForDisplayed();
    assert.equal(
      await waitingChip.getAttribute('class'),
      'message-reference status-link status-link-thread',
    );
    assert.equal(await waitingChip.getAttribute('title'), null);
    await browser.execute(
      (element) => {
        element.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
        document.querySelector('.status-history').dispatchEvent(new Event('scroll'));
        document.querySelector('.status-stats').dispatchEvent(new Event('scroll'));
      },
      await waitingChip,
    );
    const waitingTooltip = $(
      `[id="${await waitingChip.getAttribute('aria-describedby')}"]:popover-open`,
    );
    await waitingTooltip.waitForDisplayed();
    assert.equal(await waitingTooltip.$('strong').getText(), 'Status board records');
    assert.equal(await waitingTooltip.$('.thread-indicator').isExisting(), true);
    assert.ok((await waitingTooltip.getText()).includes('no warp'));
    assert.equal(await $('.status-stat-popover:popover-open').isExisting(), true);
    await browser.keys('Escape');
    await $('.status-stat-popover:popover-open').waitForExist({ reverse: true });
    await waitingTooltip.waitForExist({ reverse: true });
    await verifyStatusBoardInset();
    const strip = await browser.execute(() => {
      const stats = document.querySelector('.status-stats').getBoundingClientRect();
      const hosts = document.querySelector('.hosts-block').getBoundingClientRect();
      const card = document.querySelector('.status-needs [data-need-id]').getBoundingClientRect();
      return {
        height: stats.height,
        beforeHosts: hosts.top - stats.top,
        beforeCard: card.top - hosts.bottom,
      };
    });
    assert.ok(strip.height <= 28, JSON.stringify(strip));
    assert.ok(strip.beforeHosts <= 70, JSON.stringify(strip));
    assert.ok(strip.beforeCard <= 70, JSON.stringify(strip));
    process.stdout.write(`Status board strip dimensions: ${JSON.stringify(strip)}\n`);
    await verifyStatusBoardSplit();
    await questionChip.click();
    await browser.waitUntil(
      async () => (await $('.title-bar h1').getText()) === 'Status board records',
    );
    await $('.question-card').waitForDisplayed();
    await browser.waitUntil(() =>
      browser.execute(() => Boolean(document.activeElement?.closest('.question-card'))),
    );
    await $('.question-card .question-skip-all').click();
    await $('.question-card').waitForExist({ reverse: true });
    await openBoard(observer);
    await questionChip.waitForExist();
    await expectStat('waiting', waitingBefore);
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
  });

  it('answers a non-blocking decision on the board and delivers it as human input', async () => {
    const owner = await create('Needs-you decision owner');
    const observer = await create('Needs-you decision observer');
    await openBoard(observer);
    const declaration = {
      kind: 'decision',
      title: 'Choose the release target',
      url: `thread:${owner}`,
      question: 'Which release target should I validate?',
      options: ['Staging', 'Production'],
      blocked_on: 'The release target determines which validation job can run.',
    };
    const baseline = (await workflow('', 'status_activity')).stats.threads.waiting;
    const finish = await startDecisionFixture(invoke, owner, [declaration]);
    try {
      let need;
      await browser.waitUntil(async () => {
        need = (await invoke('snapshot')).needsHuman.find(
          (need) => need.threadId === owner && need.kind === 'decision',
        );
        return Boolean(need?.question);
      });
      assert.equal(need.question.request.blocking, false);
      assert.equal((await workflow(owner, 'details', { view: 'full' })).thread.status, 'running');
      assert.equal((await workflow(owner, 'details', { view: 'full' })).thread.queuePaused, false);
      await expectStat('waiting', baseline);
      assert.ok(
        (await readTranscript(invoke, owner)).some(
          (item) => item.kind === 'assistant' && item.text.includes('continue other work'),
        ),
      );
      await finish();
      const card = $(`${board} [data-need-id="${need.id}"]`);
      await card.waitForExist();
      await card.scrollIntoView();
      assert.equal(await card.$('.need-thread').getText(), '@Needs-you decision owner');
      assert.equal(await card.$('.need-why').getText(), `Why: ${declaration.blocked_on}`);
      assert.equal(await card.$('.question-preview').getText(), declaration.question);
      assert.equal(await card.$('.question-prompt').isDisplayed(), false);
      await card.$('summary').click();
      assert.equal(await card.$('.question-prompt').getText(), declaration.question);
      assert.equal(await card.$('.question-paused').isExisting(), false);
      assert.equal(await card.$('.need-done, .need-dismiss').isExisting(), false);
      const options = await card.$$('.question-option');
      assert.equal(options.length, declaration.options.length);
      await options[0].scrollIntoView();
      await options[0].click();
      const input = card.$('textarea');
      await input.scrollIntoView();
      await input.setValue('Use the release candidate.');
      const submit = card.$('button[type="submit"]');
      await submit.scrollIntoView();
      await submit.click();
      await card.waitForExist({ reverse: true });
      let answer;
      await browser.waitUntil(async () => {
        answer = (await readTranscript(invoke, owner)).find(
          (item) => item.kind === 'user' && item.answerTo === need.question.id,
        );
        return Boolean(answer);
      });
      assert.equal(answer.from ?? null, null);
      assert.match(answer.text, /^User, via Needs you/);
      assert.ok(answer.text.includes(declaration.options[0]));
      assert.ok(answer.text.includes('Use the release candidate.'));
      const resolved = (await readTranscript(invoke, owner)).find(
        (item) => item.id === need.question.id,
      );
      assert.equal(resolved.state, 'resolved');
      assert.deepEqual(resolved.request.questions[0].answer.selected, [declaration.options[0]]);
      assert.equal(resolved.request.questions[0].answer.text, 'Use the release candidate.');
      await finish();
      assert.equal(
        (await invoke('snapshot')).needsHuman.some((item) => item.id === need.id),
        false,
      );
      await browser.refresh();
      await $(`${board}`).waitForDisplayed();
      assert.equal(await card.isExisting(), false);
      assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
    } finally {
      await finish();
    }
  });

  it('opens file and thread links in a card as the declaring thread chat does', async () => {
    // The declaring thread works in its own folder, so a relative link proves where it resolves.
    const root = join(dirname(process.env.RIVER_PILOT_TEST_WORKSPACE), 'card-links');
    const evidence = join(root, 'evidence', 'READINESS.md');
    await mkdir(join(root, 'owner', 'docs'), { recursive: true });
    await mkdir(dirname(evidence), { recursive: true });
    await writeFile(join(root, 'owner', 'docs', 'notes.md'), '# Notes\n\nBeside the declarer.\n');
    await writeFile(evidence, '# Readiness\n\nOutside any repository.\n');
    const owner = randomUUID();
    await workflow(owner, 'create', { title: 'Card links owner', cwd: join(root, 'owner') });
    const observer = await create('Card links observer');
    const target = await create('Card links target');
    await act({
      action: 'send',
      id: owner,
      prompt: `scripted fixture ${JSON.stringify([
        {
          call: {
            name: 'notify_user',
            arguments: {
              message: 'The notes are on the board.',
              needs: [
                {
                  kind: 'decision',
                  title: 'Readiness notes',
                  question: 'Ship on the readiness notes?',
                  blocked_on: 'Read the notes and decide.',
                  url: `thread:${owner}`,
                  context: `Read [READINESS.md](${evidence}), [notes](docs/notes.md) and [the target](thread:${target}).`,
                },
              ],
            },
          },
        },
        { final: 'Done.' },
        // A `thread:` link in the prompt would make it mention that thread, which adds a note
        // after the fixture; escaped, it reaches the card unchanged.
      ]).replaceAll('thread:', 'thread\\u003a')}`,
      skills: [],
      attachments: [],
    });
    let need;
    await browser.waitUntil(async () => {
      need = (await invoke('snapshot')).needsHuman.find((need) => need.threadId === owner);
      return Boolean(need?.question);
    });
    const card = `${board} [data-need-id="${need.id}"]`;
    const openLink = async (selector) => {
      await openBoard(observer);
      if (!(await $(`${card} .need-brief`).isDisplayed()))
        await $(`${card} .question-card > summary`).click();
      await $(`${card} .need-brief ${selector}`).waitForDisplayed();
      await $(`${card} .need-brief ${selector}`).scrollIntoView();
      await $(`${card} .need-brief ${selector}`).click();
    };
    const shows = (text) =>
      browser.waitUntil(
        async () => (await $('.workspace-panel:not([hidden])').getText()).includes(text),
        { timeoutMsg: `The workspace pane did not open the file that says ${text}` },
      );
    await openLink(`a.file-reference[href="${evidence}"]`);
    await shows('Outside any repository.');
    await openLink('a.file-reference[href="docs/notes.md"]');
    await shows('Beside the declarer.');
    await openLink(`[data-link-kind="thread"][data-link-id="${target}"]`);
    await $(`.thread-row[data-thread="${target}"].selected`).waitForDisplayed();
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
    // Later scenarios measure the board's cards and heights; a closed question leaves nothing
    // behind, not even a Dismissed section.
    await openBoard(observer);
    await workflow(owner, 'dismiss_question', { id: need.question.id });
    await $(card).waitForExist({ reverse: true });
  });

  it('keeps a PR-linked decision open when the PR merges', async () => {
    const owner = await create('Needs-you merged decision owner');
    const observer = await create('Needs-you merged decision observer');
    await openBoard(observer);
    const originalForge = await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8');
    const forge = JSON.parse(originalForge);
    const url = 'https://github.com/river-pilot/repo/pull/72';
    forge[url] = {
      ...forge['https://github.com/river-pilot/repo/pull/41'],
      id: 'PR_72',
      url,
      number: 72,
      title: 'Decision lifecycle fixture',
      state: 'OPEN',
      mergedAt: null,
      reviewDecision: 'APPROVED',
      mergeStateStatus: 'CLEAN',
      statusCheckRollup: [{ name: 'Tests', status: 'COMPLETED', conclusion: 'SUCCESS' }],
    };
    let finish;
    try {
      await replaceForge(JSON.stringify(forge));
      await workflow(owner, 'attach_pr', { url });
      finish = await startDecisionFixture(invoke, owner, [
        {
          kind: 'decision',
          title: 'Choose follow-up scope',
          url,
          question: 'Should the follow-up use this change?',
          options: ['Use it', 'Keep it separate'],
          blocked_on: 'The follow-up scope is not yet approved.',
        },
      ]);
      let need;
      await browser.waitUntil(async () => {
        need = (await invoke('snapshot')).needsHuman.find(
          (need) => need.url === url && need.kind === 'decision',
        );
        return Boolean(need?.question);
      });
      const card = $(`${board} [data-need-id="${need.id}"]`);
      await card.waitForExist();
      assert.equal((await workflow(owner, 'details', { view: 'full' })).thread.queuePaused, false);
      forge[url].state = 'MERGED';
      forge[url].mergedAt = new Date().toISOString();
      await replaceForge(JSON.stringify(forge));
      await workflow(owner, 'refresh_prs');
      await browser.waitUntil(async () =>
        (await invoke('snapshot')).needsHuman.some(
          (item) => item.id === need.id && item.pr?.state === 'MERGED',
        ),
      );
      await card.waitForExist();
      assert.equal(
        (await readTranscript(invoke, owner)).some(
          (item) => item.id === need.question.id && item.state === 'pending',
        ),
        true,
      );
      assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
      await card.$('.question-skip-all').click();
      await card.waitForExist({ reverse: true });
    } finally {
      await finish?.();
      await replaceForge(originalForge);
    }
  });

  it('keeps PR statuses on one line with eight check links behind each count', async () => {
    const owner = await create('credentials');
    const observer = await create('PR status observer');
    const fixture = JSON.parse(await readFile('tests/fixtures/status-board.json', 'utf8'));
    const failed = fixture.stats.details.prs[0];
    const originalForge = await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8');
    const forge = JSON.parse(originalForge);
    const readyUrl = 'https://github.com/river-pilot/repo/pull/10683';
    forge[failed.url] = {
      ...forge['https://github.com/river-pilot/repo/pull/41'],
      ...failed,
      reviewThreads: [{ isResolved: false }, { isResolved: false }],
      statusCheckRollup: failed.checkDetails.map((check) => ({
        name: check.name,
        status: 'COMPLETED',
        conclusion: 'FAILURE',
        detailsUrl: check.link,
      })),
    };
    forge[readyUrl] = {
      ...forge['https://github.com/river-pilot/repo/pull/41'],
      id: 'PR_10683',
      url: readyUrl,
      number: 10683,
      title: 'Ready for your merge',
      state: 'OPEN',
      mergedAt: null,
      reviewDecision: 'APPROVED',
      mergeable: 'MERGEABLE',
      mergeStateStatus: 'CLEAN',
      reviewThreads: [],
      statusCheckRollup: [{ name: 'Tests', status: 'COMPLETED', conclusion: 'SUCCESS' }],
    };
    let finish;
    try {
      await replaceForge(JSON.stringify(forge));
      for (const url of [failed.url, readyUrl]) await workflow(owner, 'attach_pr', { url });
      await openBoard(observer);
      await browser.waitUntil(async () =>
        (await workflow('', 'status_activity')).stats.details.prs.some(
          (pr) => pr.url === failed.url,
        ),
      );
      assert.equal(await prNeed(failed.url).isExisting(), false);
      finish = await startDecisionFixture(invoke, owner, [
        { kind: 'pr_approval', url: readyUrl, title: 'Ready for your merge' },
        {
          kind: 'decision',
          title: 'Choose the credentials rollout',
          url: failed.url,
          question: 'Should the credentials rollout wait for the failing checks?',
          options: ['Wait', 'Ship now'],
          blocked_on: 'The rollout order is not yet approved.',
        },
      ]);
      let need;
      await browser.waitUntil(async () => {
        need = (await invoke('snapshot')).needsHuman.find((need) => need.url === failed.url);
        return Boolean(need?.question);
      });
      await row('question', 'question', need.question.id).waitForDisplayed();
      await verifyPrSummary(failed);
      const ready = $(`${board} .needs-human .pr-merge-state.ready`);
      assert.equal(
        await ready.getText(),
        '0 failed · 0 pending · approved · mergeable · awaiting your merge',
      );
      assert.equal((await ready.$$('.pr-status-token')).length, 5);
      const prRow = prNeed(failed.url);
      await verifyStatusBoardInset();
      await browser.execute(() => {
        document.querySelector('#panel-needs .status-needs').scrollTop = 0;
        document.activeElement?.blur();
      });
      await saveDocScreenshot('docs/status-board/after-needs.png');
      forge[failed.url].statusCheckRollup.push(
        ...Array.from({ length: 13 }, (_, index) => ({
          name: `Pending build ${index + 1}`,
          status: 'IN_PROGRESS',
          detailsUrl: `${failed.url}/checks`,
        })),
      );
      await replaceForge(JSON.stringify(forge));
      await workflow(owner, 'refresh_prs');
      const pending = prRow.$('.pending');
      await browser.waitUntil(async () => (await pending.getText()) === '13 pending');
      await browser.execute(
        (element) => {
          element.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
        },
        await pending,
      );
      const tooltip = $('.thread-tooltip:popover-open');
      await tooltip.waitForDisplayed();
      assert.equal((await tooltip.$$('.pr-check-link')).length, 8);
      assert.ok((await tooltip.getText()).includes('+5 more'));
      await browser.keys('Escape');
      await assertPrOpens(pending, `${failed.url}/checks`);
      const failing = prRow.$('.pr-status-token.failed');
      await failing.scrollIntoView();
      await browser.execute((element) => element.focus(), await failing);
      const focusedTooltip = $(
        `[id="${await failing.getAttribute('aria-describedby')}"]:popover-open`,
      );
      await focusedTooltip.waitForDisplayed();
      // Embedded WebDriver dispatches untrusted keys without native Tab navigation.
      const nextHref = await browser.execute(
        (row) => {
          const focusable = [...row.querySelectorAll('a[href], button, [tabindex]')].filter(
            (element) => element.tabIndex >= 0 && element.getClientRects().length > 0,
          );
          const next = focusable[focusable.indexOf(document.activeElement) + 1];
          next.focus();
          return next.getAttribute('href');
        },
        await prRow,
      );
      assert.equal(nextHref, failed.checkDetails[0].link);
      await focusedTooltip.waitForDisplayed();
      await browser.keys('Escape');
      forge[failed.url].state = 'MERGED';
      forge[failed.url].mergedAt = new Date().toISOString();
      await replaceForge(JSON.stringify(forge));
      await workflow(owner, 'refresh_prs');
      await browser.waitUntil(async () =>
        (await invoke('snapshot')).needsHuman.some(
          (item) => item.id === need.id && item.pr?.state === 'MERGED',
        ),
      );
      await prRow.waitForExist();
      await prRow.$('.question-skip-all').click();
      await prRow.waitForExist({ reverse: true });
    } finally {
      await finish?.();
      for (const url of [failed.url, readyUrl]) await workflow(owner, 'detach_pr', { url });
      await replaceForge(originalForge);
    }
  });

  it(`paints the latest 100 fixture events within ${PAINT_BUDGET_MS} ms, or ${PAINT_BASELINE_RATIO}× a baseline painted in the same run (fastest of ${PAINT_SAMPLES}), with bounded rows on fresh and warm opens`, async () => {
    const observer = await create('Status board render timing');
    await openBoard(observer);
    const page = await workflow('', 'status_activity');
    await measureStatusBoard(page);
    await verifyStatusBoardHistory(page);
    const fixture = JSON.parse(
      await readFile(
        process.env.RIVER_PILOT_STATUS_FIXTURE ?? 'tests/fixtures/status-board.json',
        'utf8',
      ),
    );
    await measureStatusBoard(fixture, false);
    await verifyStatusBoardDensity();
    await saveDocScreenshot(process.env.RIVER_PILOT_STATUS_SCREENSHOT ?? 'docs/status-board/after.png');
  });
});
