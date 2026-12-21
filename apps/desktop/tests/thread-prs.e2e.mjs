import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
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
  assert.equal(response.error, undefined, `invoke ${command}: ${response.error}`);
  return response.result;
}

function seedForgePrs(entries) {
  const forgePath = process.env.RIVER_PILOT_TEST_FORGE;
  assert.ok(forgePath, 'RIVER_PILOT_TEST_FORGE must be set by desktop test harness');
  const existing = JSON.parse(readFileSync(forgePath, 'utf8'));
  writeFileSync(forgePath, JSON.stringify({ ...existing, ...entries }));
}

describe('Thread PRs side panel', () => {
  it('shows mentioned PRs (open/merged/closed) without touching ownership, filters issues, supports click-to-inspect, jump, themes, and narrow panes', async () => {
    await $('.status-bar').waitForExist();

    const now = new Date().toISOString();
    seedForgePrs({
      'https://github.com/acme/app/pull/418': {
        id: 'PR_418',
        url: 'https://github.com/acme/app/pull/418',
        number: 418,
        title: 'Set WAL synchronous=NORMAL on store init',
        state: 'OPEN',
        isDraft: false,
        headRefName: 'rp/wal-sync',
        headRefOid: '1111111',
        baseRefName: 'main',
        reviewDecision: 'APPROVED',
        mergeable: 'MERGEABLE',
        mergeStateStatus: 'CLEAN',
        isMergeQueueEnabled: false,
        additions: 1482,
        deletions: 319,
        changedFiles: 24,
        statusCheckRollup: [
          {
            __typename: 'CheckRun',
            name: 'core-tests',
            status: 'COMPLETED',
            conclusion: 'SUCCESS',
            detailsUrl: 'https://github.com/acme/app/actions/runs/418',
          },
        ],
      },
      'https://github.com/acme/infra/pull/92': {
        id: 'PR_92',
        url: 'https://github.com/acme/infra/pull/92',
        number: 92,
        title: 'Update soak-test PVC mount options',
        state: 'MERGED',
        isDraft: false,
        headRefName: 'infra/soak-pvc',
        headRefOid: '2222222',
        baseRefName: 'main',
        reviewDecision: 'APPROVED',
        mergeable: 'UNKNOWN',
        mergeStateStatus: 'UNKNOWN',
        isMergeQueueEnabled: false,
        mergedAt: now,
        additions: 84,
        deletions: 0,
        changedFiles: 4,
        statusCheckRollup: [],
      },
      'https://github.com/acme/app/pull/405': {
        id: 'PR_405',
        url: 'https://github.com/acme/app/pull/405',
        number: 405,
        title: 'Superseded async checkpoint prototype',
        state: 'CLOSED',
        isDraft: false,
        headRefName: 'rp/proto',
        headRefOid: '3333333',
        baseRefName: 'main',
        reviewDecision: '',
        mergeable: 'UNKNOWN',
        mergeStateStatus: 'UNKNOWN',
        isMergeQueueEnabled: false,
        closedAt: now,
        statusCheckRollup: [],
      },
      'https://github.com/acme/app/pull/700': {
        error: 'Could not resolve to a PullRequest with the number of 700.',
      },
      'https://github.com/org/repo/pull/101': {
        error: "Could not resolve to a Repository with the name 'org/repo'.",
      },
      'https://github.com/acme/flaky/pull/503': {
        error: 'HTTP 503: Service Unavailable',
      },
    });

    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: {
        title: 'PR mentions e2e',
        model: 'gpt-5.5',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    await browser.waitUntil(
      async () => !(await invoke('snapshot')).threads.find((thread) => thread.id === id)?.setup,
      { timeoutMsg: 'the thread never finished setup' },
    );

    const row = $(`.thread-row[data-thread="${id}"] .thread-select`);
    await row.waitForExist({ timeout: 15_000 });
    await row.click();

    const composer = $('textarea[aria-label="Message"]');
    await composer.waitForDisplayed();
    await composer.setValue(
      [
        'Tracking acme/infra#92, https://github.com/acme/app/pull/405, and https://github.com/acme/app/pull/418.',
        'Also mentioned issue https://github.com/acme/app/pull/700, missing repo https://github.com/org/repo/pull/101, flaky https://github.com/acme/flaky/pull/503, inline `https://github.com/secret-org/private/pull/2`, and hex color #3fb950.',
      ].join('\n'),
    );
    await $('button[aria-label="Send"]').click();
    await $('.message.user').waitForExist({ timeout: 15_000 });

    // Open the PRs view from the workspace Views menu.
    await openView('PRs');
    const pane = $('.thread-prs-pane');
    await pane.waitForDisplayed({ timeout: 15_000 });

    // Verify no extra PR strip was added above chat.
    assert.equal(await $('.glance-strip').isExisting(), false);

    // Wait for all 3 real PRs to hydrate, non-PR #700 and missing repo org/repo#101 to be
    // dropped, and transient 503 #503 to collapse into the quiet unavailable footer.
    await browser.waitUntil(
      async () => {
        const text = await pane.getText();
        const count = (await $$('.thread-prs-row')).length;
        const hasUnavailable = await $('.thread-prs-unavailable').isExisting();
        return (
          count === 3 &&
          hasUnavailable &&
          text.includes('Set WAL synchronous=NORMAL on store init') &&
          text.includes('Update soak-test PVC mount options') &&
          text.includes('Superseded async checkpoint prototype') &&
          !text.includes('#700') &&
          !text.includes('org/repo') &&
          !text.includes('secret-org')
        );
      },
      { timeout: 15_000, timeoutMsg: 'hydrated PR rows never settled in the PRs side panel' },
    );

    const urls = await browser.execute(() =>
      [...document.querySelectorAll('.thread-prs-row')].map((el) => el.getAttribute('data-pr-url')),
    );
    // OPEN PR #418 sorts FIRST ahead of MERGED #92 and CLOSED #405 even though #92 was written first.
    assert.deepEqual(urls, [
      'https://github.com/acme/app/pull/418',
      'https://github.com/acme/infra/pull/92',
      'https://github.com/acme/app/pull/405',
    ]);
    // Filter counts must be mathematically consistent (`All 3 === Open 1 + Merged 1 + Closed 1`)
    // and exclude the transient unavailable row collapsed into the footer.
    const segTexts = await browser.execute(() =>
      [...document.querySelectorAll('.thread-prs-seg')].map((el) => el.textContent?.trim()),
    );
    assert.deepEqual(segTexts, ['All 3', 'Open 1', 'Merged 1', 'Closed 1']);
    assert.ok(
      (await $('.thread-prs-unavailable').getText()).includes('1 unavailable right now'),
      'transient 503 mention should collapse quietly into unavailable footer',
    );
    // Hero inspector auto-selects verified OPEN PR #418 (never the unavailable mention)
    // and shows full diffstat counts alongside compact row diffstats.
    const initialInspector = await $('.thread-prs-inspector').getText();
    assert.ok(initialInspector.includes('Set WAL synchronous=NORMAL on store init'));
    assert.ok(initialInspector.includes('24 files'), initialInspector);
    assert.equal(initialInspector.includes('Status unavailable'), false);
    const diffstats = await browser.execute(() => ({
      inspAdd: document.querySelector('.thread-prs-inspector .pr-diffstat-add')?.textContent,
      inspDel: document.querySelector('.thread-prs-inspector .pr-diffstat-del')?.textContent,
      row418Add: document.querySelector(
        '.thread-prs-row-wrap[data-pr-url="https://github.com/acme/app/pull/418"] .pr-diffstat-add',
      )?.textContent,
      row418Del: document.querySelector(
        '.thread-prs-row-wrap[data-pr-url="https://github.com/acme/app/pull/418"] .pr-diffstat-del',
      )?.textContent,
      row92Add: document.querySelector(
        '.thread-prs-row-wrap[data-pr-url="https://github.com/acme/infra/pull/92"] .pr-diffstat-add',
      )?.textContent,
      row92HasDel: Boolean(
        document.querySelector(
          '.thread-prs-row-wrap[data-pr-url="https://github.com/acme/infra/pull/92"] .pr-diffstat-del',
        ),
      ),
      row405HasDiff: Boolean(
        document.querySelector(
          '.thread-prs-row-wrap[data-pr-url="https://github.com/acme/app/pull/405"] .pr-diffstat',
        ),
      ),
    }));
    assert.equal(diffstats.row418Add, '+1.5k');
    assert.equal(diffstats.row418Del, '\u2212319');
    assert.ok(diffstats.inspAdd?.startsWith('+1') && diffstats.inspAdd.endsWith('482'));
    assert.equal(diffstats.inspDel, '\u2212319');
    assert.equal(diffstats.row92Add, '+84');
    assert.equal(diffstats.row92HasDel, false);
    assert.equal(diffstats.row405HasDiff, false);

    // Strict ownership rule: mentioned PRs are NEVER attached to details.prs.
    const details = await invoke('workflow', { threadId: id, operation: 'details', input: {} });
    assert.equal((details.prs ?? []).length, 0);

    // Click merged infra#92 -> inspector shows title, branch, Merged status pill, and strictly NO Detach button.
    const infraRow = $('.thread-prs-row[data-pr-url="https://github.com/acme/infra/pull/92"]');
    await infraRow.click();
    const inspectorText = await $('.thread-prs-inspector').getText();
    assert.ok(inspectorText.includes('Merged'), inspectorText);
    assert.ok(inspectorText.includes('Update soak-test PVC mount options'), inspectorText);
    assert.ok(inspectorText.includes('infra/soak-pvc'), inspectorText);
    assert.equal(inspectorText.includes('Detach'), false);

    // A PR link in the chat shows its PR here, opening no browser tab, also once the tab is closed.
    const chatLink = $('.message.user a.pr-reference[href="https://github.com/acme/app/pull/405"]');
    const shows405 = async () =>
      (await $('.thread-prs-inspector').isExisting()) &&
      (await $('.thread-prs-inspector').getText()).includes(
        'Superseded async checkpoint prototype',
      );
    await chatLink.click();
    await browser.waitUntil(shows405, { timeoutMsg: 'the PR link did not select #405' });
    await openView('Changes');
    await browser.waitUntil(async () => !(await $('.thread-prs-inspector').isDisplayed()));
    await chatLink.click();
    await $('.thread-prs-inspector').waitForDisplayed();
    assert.ok(await shows405(), 'the PR link did not return to #405');
    assert.equal(await $('.browser-page').isExisting(), false);
    await infraRow.click();

    // Filter to Closed -> shows only #405.
    const findSeg = async (prefix) => {
      for (const btn of await $$('.thread-prs-seg')) {
        if ((await btn.getText()).startsWith(prefix)) return btn;
      }
      throw new Error(`segment ${prefix} not found`);
    };
    await (await findSeg('Closed')).click();
    await browser.waitUntil(async () => (await $$('.thread-prs-row')).length === 1, {
      timeoutMsg: 'Closed filter did not narrow rows to #405',
    });
    assert.equal(
      await $('.thread-prs-row').getAttribute('data-pr-url'),
      'https://github.com/acme/app/pull/405',
    );
    await (await findSeg('All')).click();

    // Scroll transcript away and confirm clicking the Mentions row brings the mentioning item into view.
    await browser.execute(() => {
      const scroller = document.querySelector('.messages');
      if (scroller) scroller.scrollTop = scroller.scrollHeight;
    });
    const jumpBtn = $('.prs-mentions-jump');
    assert.ok(await jumpBtn.isExisting(), 'Mentions jump button not found');
    await jumpBtn.click();
    await browser.waitUntil(
      async () =>
        browser.execute(() => {
          const msg = document.querySelector('.message.user');
          const scroller = document.querySelector('.messages');
          if (!msg || !scroller) return false;
          const m = msg.getBoundingClientRect();
          const s = scroller.getBoundingClientRect();
          return m.bottom > s.top && m.top < s.bottom;
        }),
      { timeoutMsg: 'Jump to mention did not bring the mentioning message into the viewport' },
    );

    // Verify both Dark and Light themes render cleanly without horizontal overflow.
    for (const mode of ['dark', 'light']) {
      await browser.execute((theme) => {
        document.documentElement.dataset.theme = theme;
      }, mode);
      const metrics = await browser.execute(() => {
        const el = document.querySelector('.thread-prs-pane');
        return {
          clientWidth: el?.clientWidth ?? 0,
          scrollWidth: el?.scrollWidth ?? 0,
        };
      });
      assert.ok(metrics.clientWidth > 0, `${mode} PRs pane has zero width`);
      assert.ok(
        metrics.scrollWidth <= metrics.clientWidth + 2,
        `${mode} PRs pane overflows horizontally: ${JSON.stringify(metrics)}`,
      );
    }

    // Narrow pane: a legacy 150px stored width clamps to the 240px minimum; Views (+) stays unobstructed AND the PRs pane renders cleanly without overflow.
    await browser.execute(() => window.localStorage.setItem('river-pilot-right', '150'));
    await browser.refresh();
    await $(`.thread-row[data-thread="${id}"] .thread-select`).waitForExist({ timeout: 15_000 });
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    const viewsBtn = $('button[aria-label="Views"]');
    await viewsBtn.waitForDisplayed({ timeout: 15_000 });
    const hitSelf = await browser.execute(() => {
      const btn = document.querySelector('button[aria-label="Views"]');
      if (!btn) return false;
      const r = btn.getBoundingClientRect();
      const top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return !!top && (top === btn || btn.contains(top));
    });
    assert.equal(
      hitSelf,
      true,
      'Views (+) button must stay unobstructed at the 240px minimum pane width',
    );
    await $('.thread-prs-pane').waitForDisplayed({ timeout: 15_000 });
    const narrowMetrics = await browser.execute(() => {
      const el = document.querySelector('.thread-prs-pane');
      return { clientWidth: el?.clientWidth ?? 0, scrollWidth: el?.scrollWidth ?? 0 };
    });
    assert.ok(
      narrowMetrics.clientWidth > 0 && narrowMetrics.scrollWidth <= narrowMetrics.clientWidth + 2,
    );
  });
});
