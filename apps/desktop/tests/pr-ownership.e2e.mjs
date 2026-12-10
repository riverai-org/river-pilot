import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, rename, writeFile } from 'node:fs/promises';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { startDecisionFixture } from './needs-decision-fixture.mjs';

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
  if (response.error) throw new Error(response.error);
  return response.value;
}

const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });
const urls = [51, 52].map((number) => `https://github.com/river-pilot/repo/pull/${number}`);

/** Opens the sidebar's Pull requests page on one PR's details, from `id`'s conversation. */
async function openPr(id, number) {
  const row = $(`[data-thread="${id}"] .thread-select`);
  await row.waitForDisplayed();
  await row.click();
  await $('.destinations [data-destination="prs"]').click();
  await $('.prs-page').waitForDisplayed();
  const entry = $(`.prs-row*=#${number}`);
  await entry.waitForDisplayed();
  await entry.click();
  await $(`[aria-label="Detach PR #${number}"]`).waitForDisplayed();
}

const attached = async (id) =>
  (await workflow(id, 'details', { view: 'full' })).prs.map((pr) => pr.url).sort();

async function replaceForge(contents) {
  const path = process.env.RIVER_PILOT_TEST_FORGE;
  const temporary = `${path}.${randomUUID()}.tmp`;
  await writeFile(temporary, contents);
  await rename(temporary, path);
}

describe('Explicit PR ownership', () => {
  it('keeps reference reads unowned and detaches through tools and the Pull requests page without touching GitHub', async () => {
    // Match CI's height so later live-history assertions exercise virtualization
    // locally too. The width keeps the workspace pane a column beside the chat.
    await browser.setWindowSize(1160, 672);
    const owner = randomUUID();
    const reader = randomUUID();
    for (const id of [owner, reader]) {
      await workflow(id, 'create', {
        title: id === owner ? 'PR owner' : 'PR reader',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      });
    }
    const forge = JSON.parse(await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8'));
    for (const [index, url] of urls.entries()) {
      const number = 51 + index;
      forge[url] = {
        ...forge[`https://github.com/river-pilot/repo/pull/${41 + index}`],
        id: `PR_${number}`,
        url,
        number,
        state: 'OPEN',
        mergedAt: null,
        error: undefined,
      };
    }
    await replaceForge(JSON.stringify(forge));
    const originalForge = await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8');
    const readAndWatch = async (id, url) => {
      await workflow(id, 'pr_status', url ? { url } : {});
      await workflow(id, 'watch_pr', { ...(url ? { url } : {}), timeout_minutes: 0 });
    };
    await readAndWatch(reader, urls[0]);
    await readAndWatch(reader);
    assert.deepEqual(await attached(reader), []);
    for (const url of urls) await workflow(owner, 'attach_pr', { url });
    await readAndWatch(reader, urls[0]);
    assert.deepEqual(await attached(reader), []);
    assert.deepEqual(await attached(owner), urls);
    await assert.rejects(workflow(reader, 'detach_pr', { url: urls[0] }), /belongs to thread/);
    assert.deepEqual(await attached(owner), urls);

    await openPr(owner, 51);
    await $('[aria-label="Detach PR #51"]').click();
    await $('[aria-label="Detach PR #51"]').waitForExist({ reverse: true });
    assert.deepEqual(await attached(owner), [urls[1]]);
    const repeat = await workflow(owner, 'detach_pr', { url: urls[0] });
    assert.equal(repeat.detached, false);
    await readAndWatch(owner, urls[0]);
    await workflow(owner, 'refresh_prs');
    assert.deepEqual(await attached(owner), [urls[1]]);
    const detaches = (await workflow(owner, 'details', { view: 'full' })).journal.filter(
      (entry) => entry.data.action === 'detach',
    );
    assert.equal(detaches.length, 1);
    assert.equal(detaches[0].data.url, urls[0]);
    assert.equal(await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8'), originalForge);

    // The page lists every thread's PRs, so the reader's window detaches the owner's too.
    await openPr(reader, 52);
    const offline = JSON.parse(originalForge);
    offline[urls[1]].error = 'Forge is offline';
    await replaceForge(JSON.stringify(offline));
    try {
      // The forge went offline externally within pr_poller's 5 s retained cache window;
      // a forced preview read polls the forge directly and invalidates the retained cache.
      await assert.rejects(
        workflow(owner, 'pr_preview', { url: urls[1], force: true }),
        /Forge is offline/,
      );
      await assert.rejects(workflow(owner, 'pr_status', { url: urls[1] }), /Forge is offline/);
      await $('[aria-label="Detach PR #52"]').click();
      await $('[aria-label="Detach PR #52"]').waitForExist({ reverse: true });
      assert.deepEqual(await attached(owner), []);
      assert.deepEqual(await attached(reader), []);
      const index = await workflow('', 'pr_index');
      assert.deepEqual(
        index.prs.filter((pr) => urls.includes(pr.url)),
        [],
      );
      assert.equal(
        await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8'),
        JSON.stringify(offline),
      );
    } finally {
      await replaceForge(originalForge);
    }
    await workflow(owner, 'attach_pr', { url: urls[0] });
    assert.equal((await workflow(owner, 'detach_pr', { url: urls[0] })).detached, true);
    assert.deepEqual(await attached(owner), []);
  });

  it('keeps same-URL decisions separate; a PR merge resolves the approval and leaves decisions open', async () => {
    const owner = randomUUID();
    await workflow(owner, 'create', {
      title: 'Decision lifetime owner',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    await invoke('act', { action: { action: 'set_delegate', id: owner, delegate: true } });
    const originalForge = await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8');
    const forge = JSON.parse(originalForge);
    const url = 'https://github.com/river-pilot/repo/pull/62';
    forge[url] = {
      ...forge['https://github.com/river-pilot/repo/pull/41'],
      id: 'PR_62',
      url,
      number: 62,
      state: 'OPEN',
      mergedAt: null,
      reviewDecision: 'APPROVED',
      mergeStateStatus: 'CLEAN',
      error: undefined,
    };
    const declarations = [
      { kind: 'pr_approval', url, title: 'shape' },
      {
        kind: 'decision',
        url,
        title: 'shape',
        question: 'Which shape?',
        options: ['Round', 'Square'],
        blocked_on: 'The shape is not chosen.',
      },
      {
        kind: 'decision',
        url,
        title: 'other',
        question: 'Which size?',
        options: ['Small', 'Large'],
        blocked_on: 'The size is not chosen.',
      },
      {
        kind: 'decision',
        url: `thread:${owner}`,
        title: 'Keep thread decision',
        question: 'Which target?',
        blocked_on: 'The target is not chosen.',
      },
    ];
    let finish;
    const needs = async () =>
      (await invoke('snapshot')).needsHuman.filter((need) => need.url === url);
    const card = (id) => $(`#panel-needs .needs-group [data-need-id="${id}"]`);
    const openNeeds = async () => {
      await $(`.thread-row[data-thread="${owner}"] .thread-select`).click();
      await $(`.thread-row[data-thread="${owner}"].selected`).waitForDisplayed();
      await $(`.thread-row[data-thread="${owner}"] .thread-needs-human`).click();
      await $('#panel-needs:not([hidden])').waitForDisplayed();
    };
    try {
      await replaceForge(JSON.stringify(forge));
      await workflow(owner, 'attach_pr', { url });
      finish = await startDecisionFixture(invoke, owner, declarations);
      await browser.waitUntil(async () => (await needs()).length === 3);
      const before = await needs();
      const approval = before.find((need) => need.kind === 'pr_approval');
      const decisions = before.filter((need) => need.declaredKind === 'decision');
      assert.equal(decisions.length, 2);
      assert.deepEqual(decisions.map((need) => need.title).sort(), ['other', 'shape']);
      assert.equal(new Set(before.map((need) => need.id)).size, 3);
      assert.deepEqual(
        (await workflow(owner, 'state')).needsHuman.filter((need) => need.url === url),
        before,
      );
      await openNeeds();
      for (const need of before) await card(need.id).waitForDisplayed();
      const shape = decisions.find((need) => need.title === 'shape');
      const other = decisions.find((need) => need.title === 'other');
      assert.notEqual(shape.question.id, other.question.id);
      await card(shape.id).$('.question-skip-all').click();
      await card(shape.id).waitForExist({ reverse: true });
      assert.equal(
        (await needs()).some((need) => need.id === shape.id),
        false,
      );
      await card(other.id).waitForDisplayed();
      await card(approval.id).waitForDisplayed();
      forge[url].state = 'MERGED';
      forge[url].mergedAt = new Date().toISOString();
      await replaceForge(JSON.stringify(forge));
      // External merge within pr_poller's 5 s retained cache window: watch_pr observes
      // the merge directly and refreshes the retained cache for pr_status.
      const watched = await workflow(owner, 'watch_pr', { url, until: ['closed'] });
      assert.equal(watched.pr.state, 'MERGED');
      await workflow(owner, 'pr_status', { url });
      await card(approval.id).waitForExist({ reverse: true });
      await card(other.id).waitForDisplayed();
      assert.deepEqual(
        (await needs()).map((need) => need.id),
        [other.id],
      );
      assert.deepEqual(
        (await workflow(owner, 'state')).needsHuman
          .filter((need) => need.url === url)
          .map((need) => need.id),
        [other.id],
      );
      const resolved = (await workflow(owner, 'details', { view: 'full' })).journal.filter(
        (entry) => entry.kind === 'resolved' && entry.data.url === url,
      );
      assert.equal(resolved.length, 2);
      for (const { data: need } of resolved) {
        const object = $(
          `#panel-needs [data-status-kind="resolved"] [data-link-kind="record"][data-link-id="${need.id}"]`,
        );
        await object.waitForExist();
        assert.equal(await object.getAttribute('data-part-kind'), 'text');
        assert.equal(await object.getAttribute('title'), need.title);
        assert.equal((await object.getAttribute('class')).includes('message-reference'), false);
      }
      await browser.refresh();
      await openNeeds();
      for (const need of [shape, approval]) await card(need.id).waitForExist({ reverse: true });
      await card(other.id).waitForDisplayed();
      await card(other.id).$('.question-skip-all').click();
      await card(other.id).waitForExist({ reverse: true });
      const keep = (await invoke('snapshot')).needsHuman.find(
        (need) => need.threadId === owner && need.url === `thread:${owner}`,
      );
      await card(keep.id).waitForDisplayed();
      await finish();
      await card(keep.id).waitForDisplayed();
      await card(keep.id).$('.question-skip-all').click();
      await card(keep.id).waitForExist({ reverse: true });
    } finally {
      await finish?.();
      await workflow(owner, 'detach_pr', { url });
      await replaceForge(originalForge);
    }
  });

  it('reveals each decision question and preserves user decisions through request completion', async () => {
    const owner = randomUUID();
    await workflow(owner, 'create', {
      title: 'Decision declarer',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    await invoke('act', { action: { action: 'set_delegate', id: owner, delegate: true } });
    const finish = await startDecisionFixture(invoke, owner, [
      {
        kind: 'decision',
        url: urls[0],
        title: 'Decide on this PR',
        question: 'Which scope should this PR cover?',
        options: ['Narrow', 'Wide'],
        blocked_on: 'Scope is not approved.',
      },
      {
        kind: 'decision',
        url: `thread:${owner}`,
        title: 'Decide next step',
        question: 'Which next step should I take?',
        options: ['Build', 'Review'],
        blocked_on: 'The next step is not chosen.',
      },
    ]);
    const openNeeds = async () => {
      await $(`.thread-row[data-thread="${owner}"] .thread-select`).click();
      await $(`.thread-row[data-thread="${owner}"].selected`).waitForDisplayed();
      await $(`.thread-row[data-thread="${owner}"] .thread-needs-human`).click();
      await $('#panel-needs:not([hidden])').waitForDisplayed();
    };
    try {
      const decisions = (await invoke('snapshot')).needsHuman.filter(
        (need) => need.threadId === owner && need.kind === 'decision',
      );
      assert.equal(decisions.length, 2);
      assert.notEqual(decisions[0].question.id, decisions[1].question.id);
      const reveal = async (decision) => {
        await openNeeds();
        const card = $(`#panel-needs [data-need-id="${decision.id}"]`);
        await card.$('.question-card').waitForExist();
        assert.equal(await card.$('.need-done').isExisting(), false);
        await card.$('.need-declaration .status-link-thread').click();
        await $(`.thread-row[data-thread="${owner}"].selected`).waitForDisplayed();
        await browser.waitUntil(
          async () => {
            const focused = await browser.execute(
              () => document.activeElement?.closest('.question-card')?.textContent ?? '',
            );
            return focused.includes(decision.question.request.questions[0].question);
          },
          { timeoutMsg: 'Decision link did not focus its shared question card' },
        );
      };
      for (const decision of decisions) await reveal(decision);
      await browser.refresh();
      await reveal(decisions[1]);
      await finish();
      assert.equal(
        (await invoke('snapshot')).needsHuman.filter(
          (need) => need.threadId === owner && need.kind === 'decision',
        ).length,
        2,
      );
      await openNeeds();
      for (const decision of decisions) {
        const card = $(`#panel-needs [data-need-id="${decision.id}"]`);
        await card.$('.question-skip-all').click();
        await card.waitForExist({ reverse: true });
      }
    } finally {
      await finish();
    }
  });

  it('scrolls a long needs list in the workspace without displacing the thread list', async () => {
    const owner = randomUUID();
    await workflow(owner, 'create', {
      title: 'Many needs',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    await invoke('act', { action: { action: 'set_delegate', id: owner, delegate: true } });
    await $(`.thread-row[data-thread="${owner}"] .thread-select`).click();
    const originalForge = await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8');
    const forge = JSON.parse(originalForge);
    const urls = Array.from(
      { length: 24 },
      (_, index) => `https://github.com/river-pilot/repo/pull/${100 + index}`,
    );
    for (const [index, url] of urls.entries()) {
      forge[url] = {
        ...forge['https://github.com/river-pilot/repo/pull/41'],
        id: `PR_${100 + index}`,
        url,
        number: 100 + index,
        title: `Ready change ${index + 1}`,
        state: 'OPEN',
        mergedAt: null,
        reviewDecision: 'APPROVED',
        mergeStateStatus: 'CLEAN',
        error: undefined,
      };
    }
    let finish;
    try {
      await replaceForge(JSON.stringify(forge));
      finish = await startDecisionFixture(
        invoke,
        owner,
        urls.map((url, index) => ({ kind: 'pr_approval', url, title: `Merge ${index + 1}` })),
      );
      await workflow(owner, 'ui', { action: 'open_document', document: 'status' });
      await $('#panel-needs:not([hidden]) .status-needs').waitForDisplayed();
      await browser.waitUntil(() =>
        browser.execute(
          () => document.querySelectorAll('#panel-needs [data-need-id]').length === 24,
        ),
      );
      const layout = await browser.execute(() => {
        const pane = document.querySelector('#panel-needs');
        const page = pane.querySelector('.status-needs');
        const sidebar = document.querySelector('.sidebar');
        const before = sidebar.scrollTop;
        page.scrollTop = page.scrollHeight;
        return {
          paneHeight: pane.clientHeight,
          pageHeight: page.clientHeight,
          contentHeight: page.scrollHeight,
          scrollTop: page.scrollTop,
          sidebarScroll: sidebar.scrollTop - before,
          sidebarCards: sidebar.querySelectorAll('[data-need-id]').length,
        };
      });
      assert.ok(layout.pageHeight > 0);
      assert.ok(layout.pageHeight < layout.paneHeight);
      assert.ok(layout.contentHeight > layout.pageHeight);
      assert.ok(layout.scrollTop > 0);
      assert.equal(layout.sidebarScroll, 0);
      assert.equal(layout.sidebarCards, 0);
      await $('#panel-needs .status-history').waitForDisplayed();
      await $(`#panel-needs [data-need-id] .need-header[href="${urls.at(-1)}"]`).waitForDisplayed();
      await $(`.thread-row[data-thread="${owner}"] .thread-select`).waitForDisplayed();
    } finally {
      await finish?.();
      await replaceForge(originalForge);
    }
  });
});
