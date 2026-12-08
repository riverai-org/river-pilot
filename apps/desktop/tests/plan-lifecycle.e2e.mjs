import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';
import { openView } from './workspace-views.mjs';

async function invoke(command, args = {}) {
  const result = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(result.error, undefined);
  return result.value;
}

async function openTabMenu() {
  await browser.execute(() => {
    const tab = document.querySelector('.editor-tab.active');
    const rect = tab.getBoundingClientRect();
    tab.dispatchEvent(
      new MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
        clientX: rect.left + 12,
        clientY: rect.bottom,
      }),
    );
  });
  await $('.editor-tab-menu').waitForDisplayed();
}

/** Presses the mouse on `text` in the live editor, as a person placing the cursor would. */
async function pressText(text) {
  await browser.execute((text) => {
    const content = document.querySelector(
      '.workspace-panel:not([hidden]) .cm-live-preview .cm-content',
    );
    const walker = document.createTreeWalker(content, window.NodeFilter.SHOW_TEXT);
    while (walker.nextNode() && !walker.currentNode.data.includes(text));
    const range = document.createRange();
    const start = walker.currentNode.data.indexOf(text);
    range.setStart(walker.currentNode, start);
    range.setEnd(walker.currentNode, start + text.length);
    const box = range.getBoundingClientRect();
    const point = { clientX: box.left + box.width / 2, clientY: box.top + box.height / 2 };
    const target = document.elementFromPoint(point.clientX, point.clientY);
    for (const type of ['mousedown', 'mouseup'])
      target.dispatchEvent(
        new window.MouseEvent(type, { ...point, bubbles: true, cancelable: true, buttons: 1 }),
      );
  }, text);
}

async function tabAction(label) {
  await openTabMenu();
  const item = $('.editor-tab-menu').$(`button=${label}`);
  await item.waitForEnabled();
  await item.click();
}

describe('Plan lifecycle', () => {
  it('acknowledges task updates on the next frame with a large plan and a held backend', async () => {
    const threadId = randomUUID();
    const workflow = (operation, input = {}) => invoke('workflow', { threadId, operation, input });
    await workflow('create', {
      title: 'Plan update responsiveness',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    const text = Array.from(
      { length: 80 },
      (_, index) =>
        `## Step ${index + 1}\n\nUpdate **the implementation** and validate the result.\n\n- Keep input responsive during background work.\n- Preserve document state when switching threads.\n\n| Check | Result |\n| --- | --- |\n| Input | Immediate |\n| Backend | Pending |\n`,
    ).join('\n');
    await workflow('create_plan', {
      name: 'Large plan',
      overview: 'Keep task updates responsive',
      plan: text,
      todos: [{ id: 'work', content: 'Measure rendering' }],
    });
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-pane-right', 'shown');
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await $('.workspace-panel:not([hidden]) .plan-preview h2').waitForDisplayed();
    const samples = [];
    for (let sample = 0; sample < 12; sample++) {
      const fail = sample === 0;
      const feedback = await browser.executeAsync((done) => {
        const original = window.fetch;
        const url = window.__TAURI_INTERNALS__.convertFileSrc('workflow', 'ipc');
        window.planUpdateGate = {
          held: false,
          release: () => {
            window.fetch = original;
          },
        };
        window.fetch = (input, options) => {
          if (input !== url || JSON.parse(options.body).operation !== 'update_plan')
            return original(input, options);
          return new Promise((resolve) => {
            window.planUpdateGate = {
              held: true,
              release(fail) {
                window.fetch = original;
                resolve(
                  fail
                    ? new window.Response(JSON.stringify('Injected plan update failure'), {
                        headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'error' },
                      })
                    : original(input, options),
                );
              },
            };
          });
        };
        const checkbox = document.querySelector('.plan-task input');
        const started = window.performance.now();
        checkbox.click();
        const handlerMs = window.performance.now() - started;
        window.requestAnimationFrame(() =>
          done({
            handlerMs,
            frameMs: window.performance.now() - started,
            disabled: checkbox.disabled,
            headings: document.querySelectorAll('.plan-preview h2').length,
          }),
        );
      });
      try {
        assert.equal(feedback.disabled, true, 'Show pending work before the backend responds');
        assert.equal(feedback.headings, 80);
        samples.push(feedback);
        await browser.waitUntil(() => browser.execute(() => window.planUpdateGate.held));
      } finally {
        await browser.execute((fail) => window.planUpdateGate.release(fail), fail);
      }
      await $('.plan-task input').waitForEnabled();
      assert.equal(await $('.plan-task input').isSelected(), sample % 2 === 1);
      assert.equal(await $('.plan-warning[role="alert"]').isExisting(), fail);
    }
    process.stdout.write(
      `Plan update feedback: ${JSON.stringify({ bytes: text.length, samples })}\n`,
    );
    const current = (await workflow('details', { view: 'full' })).artifacts[0];
    await workflow('update_plan', {
      id: current.id,
      revision: current.revision,
      plan: `${text}\n## New step\n`,
    });
    await browser.waitUntil(() =>
      browser.execute(() => document.querySelectorAll('.plan-preview h2').length === 81),
    );
  });

  it('confirms before discarding a conflicting draft from the banner', async () => {
    const threadId = randomUUID();
    const workflow = (operation, input = {}) => invoke('workflow', { threadId, operation, input });
    await workflow('create', {
      title: 'Plan conflict recovery',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      model: 'gpt-5.5',
      effort: 'high',
    });
    const plan = await workflow('create_plan', {
      name: 'Conflicting plan',
      overview: 'Recover the latest saved version',
      plan: '# Original version',
      todos: [],
    });
    const latest = await workflow('update_plan', {
      id: plan.id,
      revision: plan.revision,
      plan: '# Latest saved version',
    });
    const storageKey = `river-pilot-plan-draft-${threadId}-${plan.id}`;
    const draft = {
      revision: plan.revision,
      name: plan.title,
      overview: plan.summary,
      plan: '# Unsaved local version',
      todos: plan.todos,
    };
    await browser.execute(
      (storageKey, draft) => {
        window.localStorage.setItem('river-pilot-pane-right', 'shown');
        window.localStorage.setItem(storageKey, JSON.stringify(draft));
      },
      storageKey,
      draft,
    );
    await seedThreadOnReload(threadId);
    await browser.refresh();
    const pane = $('.workspace-panel:not([hidden])');
    await pane.$('[aria-label="Plan Markdown"]').waitForDisplayed();
    await tabAction('Open preview');
    const banner = pane.$('.plan-conflict');
    await banner.waitForDisplayed();
    assert.equal(await pane.$('.plan-preview h1').getText(), 'Unsaved local version');
    await banner.$('button=Discard edits and reload').click();
    await banner.$('button=Confirm discard').waitForDisplayed();
    await banner.$('button=Cancel').click();
    assert.equal(await pane.$('.plan-preview h1').getText(), 'Unsaved local version');
    assert.deepEqual(
      await browser.execute((key) => JSON.parse(window.localStorage.getItem(key)), storageKey),
      draft,
    );
    assert.deepEqual(
      (await workflow('details', { view: 'full' })).artifacts.find((p) => p.id === plan.id),
      latest,
    );

    await banner.$('button=Discard edits and reload').click();
    await banner.$('button=Confirm discard').click();
    await banner.waitForExist({ reverse: true });
    await browser.waitUntil(
      async () => (await pane.$('.plan-preview h1').getText()) === 'Latest saved version',
    );
    assert.equal(await $('.editor-tab.active [aria-label="Unsaved changes"]').isExisting(), false);
    assert.equal(
      await browser.execute((key) => window.localStorage.getItem(key), storageKey),
      null,
    );
    assert.deepEqual(
      (await workflow('details', { view: 'full' })).artifacts.find((p) => p.id === plan.id),
      latest,
    );

    await browser.refresh();
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    assert.equal(
      await $('.workspace-panel:not([hidden]) .plan-preview h1').getText(),
      'Latest saved version',
    );
    assert.equal(await $('.plan-conflict').isExisting(), false);
  });

  it('edits a plan in live preview with the source showing under the cursor', async () => {
    const threadId = randomUUID();
    const workflow = (operation, input = {}) => invoke('workflow', { threadId, operation, input });
    await workflow('create', { title: 'Live preview', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE });
    const plan = await workflow('create_plan', {
      name: 'Live plan',
      overview: 'Edit the rendered plan',
      plan: '# Live plan\n\nShip **bold** work.\n\n- [ ] First step\n\n| Check | Result |\n| --- | --- |\n| Input | Immediate |\n',
      todos: [],
    });
    await browser.execute(() => window.localStorage.setItem('river-pilot-pane-right', 'shown'));
    await seedThreadOnReload(threadId);
    await browser.refresh();
    const pane = $('.workspace-panel:not([hidden])');
    await pane.$('.plan-preview h1').waitForDisplayed();
    await $('[aria-label="Document view"]').$('button=Live').click();
    const editor = pane.$('.cm-editor.cm-live-preview');
    await editor.waitForDisplayed();
    assert.doesNotMatch(
      await browser.execute(
        () =>
          window.getComputedStyle(
            document.querySelector('.workspace-panel:not([hidden]) .cm-live-preview .cm-content'),
          ).fontFamily,
      ),
      /monospace/,
      'live preview reads in the document font',
    );
    assert.equal(await pane.$('.plan-live .plan-overview').getText(), 'Edit the rendered plan');
    const heading = editor.$('.cm-lp-h1');
    assert.equal(await heading.getText(), 'Live plan');
    const sentence = editor.$('.cm-line*=Ship');
    assert.equal(await sentence.getText(), 'Ship bold work.');
    await editor.$('.cm-lp-block table').waitForDisplayed();

    await pressText('Live plan');
    await browser.waitUntil(async () => (await heading.getText()) === '# Live plan');
    assert.equal(await sentence.getText(), 'Ship bold work.');
    await pressText('bold');
    await browser.waitUntil(async () => (await sentence.getText()) === 'Ship **bold** work.');
    assert.equal(await heading.getText(), 'Live plan');
    await editor.$('.cm-lp-task').click();
    await editor.$('.cm-lp-block').click();
    await editor.$('.cm-lp-table-source').waitForDisplayed();
    await browser.execute(() => document.activeElement.blur());
    await editor.$('.cm-lp-block table').waitForDisplayed();
    assert.equal(await sentence.getText(), 'Ship bold work.');

    // Live preview saves on its own after the edit.
    let saved;
    await browser.waitUntil(async () => {
      saved = (await workflow('details', { view: 'full' })).artifacts.find((p) => p.id === plan.id);
      return saved.revision > plan.revision;
    });
    assert.match(saved.text, /^# Live plan\n/);
    assert.match(saved.text, /^- \[x\] First step$/m);
    await browser.refresh();
    await pane.$('.cm-editor.cm-live-preview').waitForDisplayed();
    assert.equal(
      await $('[aria-label="Document view"]').$('button=Live').getAttribute('aria-pressed'),
      'true',
    );
  });

  it('keeps each block in place when switching between Preview and Live', async () => {
    const threadId = randomUUID();
    const workflow = (operation, input = {}) => invoke('workflow', { threadId, operation, input });
    await workflow('create', { title: 'Live metrics', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE });
    const markers = ['Alpha', 'Bravo', 'Charlie', 'Delta', 'Echo', 'Foxtrot', 'Golf', 'hotel'];
    markers.push('India', 'Juliet', 'Kilo', 'Lima', 'Mike', 'November', 'Oscar', 'Papa');
    await workflow('create_plan', {
      name: 'Metrics plan',
      overview: 'Compare the views',
      plan: [
        '# Alpha title',
        'Bravo opens the plan.',
        '## Charlie section',
        'Delta sits under a section.',
        '- Echo first item\n- Foxtrot second item',
        '### Golf subsection',
        '```js\nconst hotel = 1;\n```',
        '> India quoted line',
        'Juliet follows the quote.',
        '---',
        'Kilo follows a rule.',
        '1. Lima ordered item\n2. Mike ordered item',
        '## November section',
        'Oscar has a heading right below.\n### Papa subsection',
      ].join('\n\n'),
      todos: [],
    });
    await browser.execute(() => window.localStorage.setItem('river-pilot-pane-right', 'shown'));
    await seedThreadOnReload(threadId);
    await browser.refresh();
    const pane = $('.workspace-panel:not([hidden])');
    await pane.$('.plan-preview h1').waitForDisplayed();
    /** Each marker's top, from the top of the scrolled document. */
    const tops = () =>
      browser.execute((markers) => {
        const body = document.querySelector('.workspace-panel:not([hidden]) .document-body');
        const origin = body.getBoundingClientRect().top - body.scrollTop;
        const walker = document.createTreeWalker(body, window.NodeFilter.SHOW_TEXT);
        const found = {};
        while (walker.nextNode())
          for (const marker of markers) {
            const at = walker.currentNode.data.indexOf(marker);
            if (at < 0 || marker in found) continue;
            const range = document.createRange();
            range.setStart(walker.currentNode, at);
            range.setEnd(walker.currentNode, at + marker.length);
            found[marker] = Math.round(range.getBoundingClientRect().top - origin);
          }
        return found;
      }, markers);
    const preview = await tops();
    await $('[aria-label="Document view"]').$('button=Live').click();
    await pane.$('.cm-editor.cm-live-preview .cm-lp-h1').waitForDisplayed();
    const live = await tops();
    const shifts = Object.fromEntries(
      markers.map((marker) => [marker, live[marker] - preview[marker]]),
    );
    for (const marker of markers)
      assert.ok(
        Math.abs(shifts[marker]) <= 4,
        `${marker} moves when Live replaces Preview: ${JSON.stringify({ shifts, preview, live })}`,
      );
  });

  it('uses tab actions and restores trashed plans with their history', async () => {
    const threadId = randomUUID();
    const workflow = (operation, input = {}) => invoke('workflow', { threadId, operation, input });
    await workflow('create', {
      title: 'Plan lifecycle',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      model: 'gpt-5.5',
      effort: 'high',
    });
    const plan = await workflow('create_plan', {
      name: 'Lifecycle plan',
      overview: 'Manage saved work',
      plan: '# Lifecycle\n\nReview the plan.',
      todos: [
        { id: 'work', content: 'Complete the work' },
        { id: 'skip', content: 'Unneeded work', status: 'cancelled' },
      ],
    });
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-right', '420');
      window.localStorage.setItem('river-pilot-pane-right', 'shown');
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    assert.equal(
      await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').isExisting(),
      false,
    );
    await openTabMenu();
    for (const label of [
      'Rename…',
      'Open editor',
      'Build plan',
      'Choose build model…',
      'Mark plan completed',
      'Move plan to Trash',
      'Discard changes',
    ]) {
      assert.equal(await $('.editor-tab-menu').$(`button=${label}`).isExisting(), true, label);
    }
    assert.equal(await $('.editor-tab-menu').$('button=Build plan').isEnabled(), true);
    await browser.keys('Escape');
    const task = $('[aria-label="Complete Complete the work"]');
    await task.waitForDisplayed();
    assert.equal(await $('[aria-label="Complete Unneeded work"]').isEnabled(), false);
    await task.click();
    await browser.waitUntil(
      async () =>
        (await workflow('details', { view: 'full' })).artifacts.find((p) => p.id === plan.id)
          .todos[0].status === 'completed',
    );
    await tabAction('Mark plan completed');
    await browser.waitUntil(
      async () =>
        (await workflow('details', { view: 'full' })).artifacts.find((p) => p.id === plan.id)
          .state === 'completed',
    );
    await openTabMenu();
    assert.equal(await $('.plan-build').isExisting(), false);
    assert.equal(await $('.editor-tab-menu').$('button=Reopen plan').isEnabled(), true);
    assert.equal(await $('.editor-tab-menu').$('button=Build plan').isEnabled(), false);
    await $('.editor-tab-menu').$('button=Open editor').click();
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').waitForDisplayed();
    let current = (await workflow('details', { view: 'full' })).artifacts.find(
      (p) => p.id === plan.id,
    );
    assert.equal(current.state, 'completed');
    assert.equal(current.todos[0].status, 'completed');
    assert.equal(current.todos[1].status, 'cancelled');
    const draft = {
      revision: plan.revision,
      name: 'Recovered draft',
      overview: plan.summary,
      plan: '# Unsaved draft\n\nKeep this work.',
      todos: plan.todos,
    };
    await browser.execute(
      (threadId, planId, draft) =>
        window.localStorage.setItem(
          `river-pilot-plan-draft-${threadId}-${planId}`,
          JSON.stringify(draft),
        ),
      threadId,
      plan.id,
      draft,
    );
    await browser.refresh();
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').waitForDisplayed();
    await $('.editor-tab.active .close-tab [aria-label="Unsaved changes"]').waitForDisplayed();
    assert.equal(
      await browser.execute(
        (key) => JSON.parse(window.localStorage.getItem(key)).plan,
        `river-pilot-plan-draft-${threadId}-${plan.id}`,
      ),
      draft.plan,
    );
    await tabAction('Discard changes');
    await browser.waitUntil(
      async () => !(await $('.editor-tab.active [aria-label="Unsaved changes"]').isExisting()),
    );
    await tabAction('Reopen plan');
    await browser.waitUntil(
      async () =>
        (await workflow('details', { view: 'full' })).artifacts.find((p) => p.id === plan.id)
          .state === 'active',
    );
    await openTabMenu();
    assert.equal(await $('.editor-tab-menu').$('button=Build plan').isEnabled(), true);
    const beforeTrash = (await workflow('details', { view: 'full' })).artifacts.find(
      (p) => p.id === plan.id,
    );
    await $('.editor-tab-menu').$('button=Move plan to Trash').click();
    await $('[aria-label="Empty editor"]').waitForDisplayed();
    assert.equal(await $('[aria-label="Delete plan confirmation"]').isExisting(), false);
    current = (await workflow('details', { view: 'full' })).artifacts.find((p) => p.id === plan.id);
    assert.equal(current.trashed, true);
    assert.deepEqual(current.todos, beforeTrash.todos);
    assert.equal(current.text, beforeTrash.text);
    assert.equal((await invoke('snapshot')).threads.find((t) => t.id === threadId).document, '');
    await browser.refresh();
    await openView('Plans');
    await $('[aria-label="Plans list"]').waitForDisplayed();
    await $('.file-list-section summary').click();
    await $('button[aria-label="Actions for Lifecycle plan"]').click();
    await $('.action-menu').$('button=Restore plan').click();
    await $('.plan-file-title*=Lifecycle plan').click();
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').waitForDisplayed();
    await tabAction('Open preview');
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    await openTabMenu();
    assert.equal(await $('.editor-tab-menu').$('button=Move plan to Trash').isEnabled(), true);
    current = (await workflow('details', { view: 'full' })).artifacts.find((p) => p.id === plan.id);
    assert.equal(current.trashed, false);
    assert.equal(current.state, 'active');
    assert.equal(current.text, beforeTrash.text);
    assert.deepEqual(current.todos, beforeTrash.todos);
    assert.equal(await $('.editor-tab-menu').$('button=Build plan').isEnabled(), true);
    await browser.keys('Escape');
    await task.waitForDisplayed();
    assert.equal(await task.isSelected(), true);
  });

  it('renders Build-plan tasks as a checklist matching the Plans pane (no raw JSON)', async () => {
    const threadId = randomUUID();
    const workflow = (operation, input = {}) => invoke('workflow', { threadId, operation, input });
    await workflow('create', {
      title: 'Plan build tasks rendering',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    const plan = await workflow('create_plan', {
      name: 'Render plan tasks',
      overview: 'Show Build-plan tasks as a checklist in chat',
      plan: '# Render plan tasks\n\nVerify tasks match the Plans pane.',
      todos: [
        { id: 'done', content: 'Create a clean worktree from origin/main', status: 'completed' },
        { id: 'wip', content: 'Update SettingsView, PairingView, and ThreadListView', status: 'in_progress' },
        { id: 'fence', content: 'Preserve _underscores_ and ```json fences literally', status: 'pending' },
      ],
    });
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-pane-right', 'shown');
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    await tabAction('Build plan');
    const tasks = $('.message.user .user-text .plan-tasks');
    await tasks.waitForExist();
    const toggle = $('.message.user .show-more');
    if (await toggle.isExisting()) {
      await toggle.click();
      await browser.waitUntil(async () => /Show less/.test(await toggle.getText()));
    }
    await browser.execute(() => {
      document.querySelector('.message.user .user-text .plan-tasks')?.scrollIntoView({
        block: 'center',
      });
    });
    assert.equal(await tasks.isDisplayed(), true);
    assert.equal(
      await $('.message.user .user-text .markdown-code-block pre code.language-json').isExisting(),
      false,
    );
    const bubbleText = await $('.message.user .user-text').getText();
    assert.ok(!bubbleText.includes('"status"'), `unexpected raw JSON in chat bubble:\n${bubbleText}`);
    const headingSpans = await tasks.$$('.plan-task-heading span').map((span) => span.getText());
    assert.deepEqual(headingSpans, ['Tasks', '1 / 3']);
    const rows = await tasks.$$('.plan-task');
    assert.equal(rows.length, plan.todos.length);
    assert.equal(await rows[0].$('input[type="checkbox"]').isSelected(), true);
    assert.equal(await rows[1].$('small').getText(), 'In progress');
    assert.equal(
      await rows[2].$('span').getText(),
      'Preserve _underscores_ and ```json fences literally',
    );
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((t) => t.id === threadId)?.status === 'idle',
    );
    await browser.saveScreenshot('test-results/plan-build-tasks.png');
  });

  it('renders persisted legacy unfenced Build-plan tasks as a checklist in chat', async () => {
    const threadId = randomUUID();
    const workflow = (operation, input = {}) => invoke('workflow', { threadId, operation, input });
    await workflow('create', {
      title: 'Legacy Build-plan tasks',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    const todos = [
      { id: 'app-model', content: 'Update SettingsView, PairingView, RootView, ThreadListView, and NewMessageView', status: 'pending' },
      { id: 'docs-tests', content: 'Run unit, sim, direct, privacy, and pre-commit validation', status: 'completed' },
    ];
    const legacyPrompt = [
      'Implement this reviewed plan. Keep its task statuses current with update_plan (plan ID legacy-plan-1, reviewed revision 2). Read the latest revision before each update. Do not create a replacement plan.',
      '',
      '# Legacy plan',
      '',
      'Persisted before Build-plan tasks were rendered as a checklist.',
      '',
      '## Steps',
      '',
      '1. Verify legacy transcripts render as a checklist without raw JSON.',
      '',
      `Tasks:\n${JSON.stringify(todos, null, 2)}`,
    ].join('\n');
    const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
    try {
      db.exec('PRAGMA busy_timeout=5000; BEGIN IMMEDIATE');
      const now = new Date().toISOString();
      const itemId = `${threadId}-legacy-build`;
      const seq = 20000;
      db.prepare('INSERT INTO items(thread_id,id,body,seq) VALUES(?,?,?,?)').run(
        threadId,
        itemId,
        JSON.stringify({
          id: itemId,
          threadId,
          kind: 'user',
          state: 'complete',
          text: legacyPrompt,
          message: { type: 'text', text: legacyPrompt },
          at: now,
          doneAt: now,
        }),
        seq,
      );
      db.prepare("UPDATE sqlite_sequence SET seq=max(seq,?) WHERE name='events'").run(seq + 1);
      db.exec('COMMIT');
    } finally {
      db.close();
    }
    await seedThreadOnReload(threadId);
    await browser.refresh();
    const tasks = $('.message.user .user-text .plan-tasks');
    await tasks.waitForExist();
    const toggle = $('.message.user .show-more');
    if (await toggle.isExisting()) {
      await toggle.click();
      await browser.waitUntil(async () => /Show less/.test(await toggle.getText()));
    }
    await browser.execute(() => {
      document.querySelector('.message.user .user-text .plan-tasks')?.scrollIntoView({
        block: 'center',
      });
    });
    assert.equal(await tasks.isDisplayed(), true);
    assert.equal(
      await $('.message.user .user-text .markdown-code-block pre code.language-json').isExisting(),
      false,
    );
    const bubbleText = await $('.message.user .user-text').getText();
    assert.ok(!bubbleText.includes('"status"'), `unexpected raw JSON in legacy bubble:\n${bubbleText}`);
    const headingSpans = await tasks.$$('.plan-task-heading span').map((span) => span.getText());
    assert.deepEqual(headingSpans, ['Tasks', '1 / 2']);
    const rows = await tasks.$$('.plan-task');
    assert.equal(rows.length, todos.length);
    assert.equal(await rows[0].$('input[type="checkbox"]').isSelected(), false);
    assert.equal(await rows[1].$('input[type="checkbox"]').isSelected(), true);
    await browser.saveScreenshot('test-results/plan-build-tasks-legacy.png');
  });
});
