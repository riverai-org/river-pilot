import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, rename, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { openDecision } from './question-panel.mjs';
import { openSpans } from './transcript.mjs';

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
const repo = 'https://github.com/river-pilot/repo';
const sdk = 'https://github.com/river-pilot/sdk';
const merged = '2ecdb3a77af6cbcc81110d49ceeb47495dec5bfc';
const head = '5a7eadc3160c0c3c94b6c1f1d6e5f6a7b8c9d0e1';
const pull = (number, base = repo) => `${base}/pull/${number}`;
const commit = (oid) => `${repo}/commit/${oid}`;

async function forge() {
  const path = process.env.RIVER_PILOT_TEST_FORGE;
  const prs = JSON.parse(await readFile(path, 'utf8'));
  const template = prs[pull(41)];
  for (const [url, number, title, state] of [
    [pull(42), 42, 'Link commits in chat', 'OPEN'],
    [pull(53, sdk), 53, 'SDK: expose commit links', 'OPEN'],
  ])
    prs[url] = { ...template, id: `PR_${number}`, url, number, title, state };
  await writeFile(`${path}.tmp`, JSON.stringify(prs));
  await rename(`${path}.tmp`, path);
  await writeFile(
    `${path}.commits`,
    JSON.stringify({
      'river-pilot/repo': {
        [merged]: 'river-pilot: link PR references in every reply',
        [head]: 'river-pilot: link commit SHAs GitHub confirms',
      },
    }),
  );
}

async function send(threadId, prompt) {
  await invoke('act', {
    action: { action: 'send', id: threadId, prompt, skills: [], attachments: [] },
  });
}

async function capture(name) {
  await browser.executeAsync((done) =>
    window.requestAnimationFrame(() => window.requestAnimationFrame(() => done())),
  );
  await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));
}

/** Every link in `scope` as [text, href], once each confirmed commit has turned into a link. */
async function links(scope) {
  return browser.execute(
    (scope) =>
      [...document.querySelectorAll(`${scope} a[href^="https://"]`)].map((link) => [
        link.textContent,
        link.getAttribute('href'),
      ]),
    scope,
  );
}

async function waitForLinks(scope, expected) {
  try {
    await browser.waitUntil(
      async () => JSON.stringify(await links(scope)) === JSON.stringify(expected),
    );
  } catch (error) {
    await capture('failure');
    throw new Error(`${scope} showed ${JSON.stringify(await links(scope))}`, { cause: error });
  }
}

/** Clicks each link in `scope` and returns the URLs the app asked the browser to open. */
async function clickAll(scope) {
  await browser.execute(() => {
    window.openedUrls = [];
  });
  const count = (await links(scope)).length;
  for (let index = 0; index < count; index++) {
    await browser.execute(
      (scope, index) =>
        document.querySelectorAll(`${scope} a[href^="https://"]`)[index].scrollIntoView({
          block: 'center',
        }),
      scope,
      index,
    );
    await (await $$(`${scope} a[href^="https://"]`))[index].click();
  }
  return browser.execute(() => window.openedUrls);
}

/** The first element matching `selector` whose text includes `text`, or undefined. */
async function withText(selector, text) {
  for (const element of await $$(selector))
    if ((await element.getText()).includes(text)) return element;
  return undefined;
}

/** Opens the Needs-you question card `card` names, so its question and links show. */
async function openCard(card) {
  await $(card).waitForExist();
  if (!(await browser.execute((card) => document.querySelector(card).open, card)))
    await $(`${card} summary`).click();
  await browser.waitUntil(() => browser.execute((card) => document.querySelector(card).open, card));
}

async function expectLinks(scope, expected, screenshot) {
  await waitForLinks(scope, expected);
  if (screenshot) {
    await browser.execute((scope) => {
      document.activeElement?.blur();
      document.querySelector(scope).scrollIntoView({ block: 'center' });
    }, scope);
    await capture(screenshot);
  }
  assert.deepEqual(
    await clickAll(scope),
    expected.map(([, url]) => url),
  );
}

/** A checkout of river-pilot/repo whose pushed copy has `same.md` and `edited.md`, with `edited.md`
 * changed on disk since; returns its directory and the pushed commit. */
function checkout() {
  const root = join(dirname(process.env.RIVER_PILOT_TEST_WORKSPACE), 'linked-checkout');
  mkdirSync(join(root, 'docs'), { recursive: true });
  const git = (...args) =>
    execFileSync(
      'git',
      ['-c', 'user.name=River Pilot Test', '-c', 'user.email=test@example.invalid', ...args],
      {
        cwd: root,
        encoding: 'utf8',
      },
    ).trim();
  git('init', '-q', '-b', 'main');
  git('remote', 'add', 'origin', 'git@github.com:river-pilot/repo.git');
  writeFileSync(join(root, 'docs/same.md'), '# Same\n\nPushed as is.\n');
  writeFileSync(join(root, 'docs/edited.md'), '# Edited\n');
  git('add', '-A');
  git('commit', '-q', '-m', 'docs');
  git('update-ref', 'refs/remotes/origin/main', 'HEAD');
  writeFileSync(join(root, 'docs/edited.md'), '# Edited\n\nLocal edit, not pushed.\n');
  return { root, pushed: git('rev-parse', 'HEAD') };
}

describe('Links to PRs, commits and files', () => {
  it('links every PR, confirmed commit and file River Pilot or the agent mentions, and opens each where it lives', async () => {
    await $('.status-bar').waitForExist();
    await forge();
    // The opener's IPC call (Linux) or internal browser dispatch (macOS) is recorded instead of
    // opening a real browser, and `file_remote_url` IPC completions are observed so context-menu
    // assertions can wait for lazy remote-URL lookups to settle.
    await browser.execute(() => {
      window.openedUrls = [];
      window.remoteUrlLookups = [];
      const fetch = window.fetch;
      const opener = window.__TAURI_INTERNALS__.convertFileSrc('plugin:opener|open_url', 'ipc');
      const remoteUrl = window.__TAURI_INTERNALS__.convertFileSrc('file_remote_url', 'ipc');
      window.fetch = (input, options) => {
        if (input === opener) {
          window.openedUrls.push(JSON.parse(options.body).url);
          return Promise.resolve(
            new window.Response('null', {
              headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
            }),
          );
        }
        const pending = fetch(input, options);
        if (input === remoteUrl) {
          const path = JSON.parse(options.body).path;
          pending.then(
            (response) =>
              response
                .clone()
                .text()
                .finally(() => window.remoteUrlLookups.push(path)),
            () => window.remoteUrlLookups.push(path),
          );
        }
        return pending;
      };
      window.addEventListener(
        'river-pilot-open-workspace-browser',
        (event) => {
          event.stopImmediatePropagation();
          window.openedUrls.push(event.detail.url);
        },
        true,
      );
    });
    const thread = randomUUID();
    const peer = randomUUID();
    await workflow(thread, 'create', {
      title: 'Ship commit links',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    await workflow(peer, 'create', {
      title: 'SDK follow-up',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    await $(`.thread-row[data-thread="${thread}"] .thread-select`).click();

    await send(
      thread,
      `scripted fixture ${JSON.stringify([
        {
          commentary: 'CI on #41 is green; its head is 2ecdb3a.',
          call: {
            name: 'notify_user',
            arguments: {
              message: '#42 is ready for review on top of #41, at `5a7eadc316`.',
              needs: [
                {
                  kind: 'decision',
                  title: 'Merge order',
                  question: 'Merge #42 before #41? #42 starts from 2ecdb3a.',
                  blocked_on: 'Choose which PR merges first.',
                  options: ['#42 first', '#41 first'],
                  url: `thread:${thread}`,
                },
              ],
            },
          },
        },
        {
          final: [
            `Merged #41 as ${merged} and opened #42 at \`5a7eadc316\`.`,
            'The SDK side is river-pilot/sdk#53.',
            'Request 615d93e3 is an id, not a commit, so it stays plain.',
          ].join('\n\n'),
        },
      ])}`,
    );
    await browser.waitUntil(
      async () => (await workflow(thread, 'details')).thread.status === 'idle',
      { timeoutMsg: 'the scripted turn did not finish' },
    );
    const transcript = '.messages-content';
    // In commentary and notify_user (no other repository named), bare #41/#42 link to the
    // workspace repository. In the final reply, river-pilot/sdk#53 names another repository and
    // neither #41 nor #42 is attached to this thread, so bare #41/#42 stay plain while confirmed
    // commits and qualified river-pilot/sdk#53 still link.
    await expectLinks(
      transcript,
      [
        ['#41', pull(41)],
        ['2ecdb3a', commit(merged)],
        ['#42', pull(42)],
        ['#41', pull(41)],
        ['5a7eadc316', commit(head)],
        [merged, commit(merged)],
        ['5a7eadc316', commit(head)],
        ['river-pilot/sdk#53', pull(53, sdk)],
      ],
      'transcript',
    );
    assert.ok((await $(transcript).getText()).includes(`Merged #41 as ${merged} and opened #42`));
    assert.ok((await $(transcript).getText()).includes('Request 615d93e3 is an id'));
    // A commit link names its commit in a tooltip.
    assert.equal(
      await $(`${transcript} a[href="${commit(head)}"]`).getAttribute('title'),
      'river-pilot: link commit SHAs GitHub confirms',
    );
    // Focusing a PR link shows its preview, as hovering does.
    await browser.execute(
      (selector) => document.querySelector(selector).focus(),
      `${transcript} a[href="${pull(42)}"]`,
    );
    await $('.pr-preview').waitForDisplayed();
    await capture('pr-preview');
    await browser.keys('Escape');

    // Needs you: the decision's question, linked to the declaring thread's repository.
    await workflow(thread, 'ui', { action: 'open_document', document: 'status' });
    const needs = '#panel-needs .needs-human';
    await $(needs).waitForDisplayed();
    const decisionLinks = [
      ['#42', pull(42)],
      ['#41', pull(41)],
      ['#42', pull(42)],
      ['2ecdb3a', commit(merged)],
    ];
    await openCard(`${needs} .need-question .question-card`);
    await expectLinks(`${needs} .need-question .question-prompt`, decisionLinks, 'needs-you');

    const dock = '.decision-dock';
    await openDecision();
    await expectLinks(`${dock} .question-prompt`, decisionLinks, 'decision-pending');
    await $(`${dock} .question-option`).click();
    await $(`${dock} button[type="submit"]`).click();
    await $(`${transcript} .answer-chip`).waitForDisplayed();
    await expectLinks(`${transcript} .answer-chip`, decisionLinks);

    // A question the agent asks with ask_question, pending and answered.
    await send(
      thread,
      `scripted fixture ${JSON.stringify([
        {
          call: {
            name: 'ask_question',
            arguments: {
              questions: [
                {
                  question: 'Rebase #42 onto 2ecdb3a before merging?',
                  options: ['Rebase', 'Merge as is'],
                },
              ],
            },
          },
        },
      ])}`,
    );
    await openDecision();
    await browser.waitUntil(async () => !!(await withText(`${dock} .question-prompt`, 'Rebase')));
    const asked = [
      ['#42', pull(42)],
      ['2ecdb3a', commit(merged)],
    ];
    await expectLinks(`${dock} .question-prompt`, asked, 'question-pending');
    await $(`${dock} .question-option`).click();
    await $(`${dock} button[type="submit"]`).click();
    await browser.waitUntil(async () => (await $$(`${transcript} .answer-chip`)).length === 2);
    await expectLinks(
      `${transcript} .answer-chip`,
      [...decisionLinks, ...asked],
      'question-answered',
    );

    // A message from another thread: with #42 attached to the sending thread, bare #42 resolves
    // to that thread's own PR even alongside another repository (river-pilot/sdk#53).
    await workflow(peer, 'attach_pr', { url: pull(42) });
    const sent = await workflow(peer, 'warp', {
      op: 'send',
      thread,
      text: 'Rebased #42 onto 2ecdb3a.\n\nNext: river-pilot/sdk#53.',
    });
    const message = `.message.peer[data-item-id="${sent.event}"]`;
    // The message folds into a span; open it to read the message.
    await browser.waitUntil(async () => {
      await openSpans();
      return $(message).isDisplayed();
    });
    await $(`${message} summary`).click();
    await expectLinks(
      `${message} .user-text`,
      [
        ['#42', pull(42)],
        ['2ecdb3a', commit(merged)],
        ['river-pilot/sdk#53', pull(53, sdk)],
      ],
      'peer-message',
    );

    // Files: clicking always opens the copy on disk in the workspace pane; right-clicking offers
    // GitHub when the file matches what is pushed there.
    const rightClick = (selector) =>
      browser.execute((selector) => {
        const element = document.querySelector(selector);
        if (!element) throw new Error(`Missing element: ${selector}`);
        const rect = element.getBoundingClientRect();
        element.dispatchEvent(
          new window.MouseEvent('contextmenu', {
            bubbles: true,
            cancelable: true,
            button: 2,
            clientX: Math.round(rect.left + rect.width / 2),
            clientY: Math.round(rect.top + rect.height / 2),
          }),
        );
      }, selector);
    const { root, pushed } = checkout();
    await send(
      thread,
      `scripted fixture ${JSON.stringify([
        {
          final: `Unchanged: [same.md](${root}/docs/same.md#L3). Edited here: \`${root}/docs/edited.md\`.`,
        },
      ])}`,
    );
    const files = `${transcript} .message:last-of-type`;
    await browser.waitUntil(async () => (await $$(`${files} a.file-reference`)).length === 2);
    await capture('file-links');
    await browser.execute(() => {
      window.openedUrls = [];
    });

    // Left-clicking same.md#L3 opens the local copy in the workspace pane, not an external URL.
    await $(`${files} a.file-reference[href$="same.md#L3"]`).click();
    await browser.waitUntil(async () =>
      (await $('.workspace-panel:not([hidden])').getText()).includes('Pushed as is.'),
    );
    assert.deepEqual(await browser.execute(() => window.openedUrls), []);

    // Right-clicking the unchanged file offers Open on GitHub and opens the pushed blob URL.
    await rightClick(`${files} a.file-reference[href$="same.md#L3"]`);
    await $('.context-menu').waitForDisplayed();
    const openOnGitHub = $('.context-menu').$('button=Open on GitHub');
    await openOnGitHub.waitForDisplayed();
    await openOnGitHub.click();
    await browser.waitUntil(
      async () => (await browser.execute(() => window.openedUrls)).length === 1,
    );
    assert.deepEqual(await browser.execute(() => window.openedUrls), [
      `https://github.com/river-pilot/repo/blob/${pushed}/docs/same.md#L3`,
    ]);

    // The edited file opens locally too, and its context menu does not offer Open on GitHub.
    await $(`${files} a.file-reference[href$="edited.md"]`).click();
    await browser.waitUntil(async () =>
      (await $('.workspace-panel:not([hidden])').getText()).includes('Local edit, not pushed.'),
    );
    await rightClick(`${files} a.file-reference[href$="edited.md"]`);
    await $('.context-menu').waitForDisplayed();
    await browser.waitUntil(
      () =>
        browser.execute(() =>
          window.remoteUrlLookups.some((lookup) => lookup.endsWith('edited.md')),
        ),
      { timeoutMsg: 'remote URL lookup for edited.md never finished' },
    );
    await browser.executeAsync((done) =>
      window.requestAnimationFrame(() => window.requestAnimationFrame(done)),
    );
    assert.equal(await $('.context-menu').$('button=Open on GitHub').isExisting(), false);
    await browser.keys('Escape');
    assert.deepEqual(await browser.execute(() => window.openedUrls), [
      `https://github.com/river-pilot/repo/blob/${pushed}/docs/same.md#L3`,
    ]);
    await capture('file-local');
  });
});
