import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';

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

const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });

describe('Plan delegation', () => {
  it('preserves unsaved edits and revision conflicts across transfer and reload', async () => {
    const source = randomUUID();
    await workflow(source, 'create', {
      title: 'Draft source',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      model: 'gpt-5.5',
    });
    const plan = await workflow(source, 'create_plan', {
      name: 'Draft plan',
      overview: 'Keep edits',
      plan: '# Saved plan',
    });
    const key = `river-pilot-plan-draft-${source}-${plan.id}`;
    const draft = {
      revision: plan.revision,
      name: plan.title,
      overview: plan.summary,
      plan: '# Unsaved draft',
      todos: plan.todos,
    };
    await browser.execute(
      (key, draft) => {
        window.localStorage.setItem('river-pilot-pane-right', 'shown');
        window.localStorage.setItem(key, JSON.stringify(draft));
        window.localStorage.setItem(`${key}-view`, 'preview');
      },
      key,
      draft,
    );
    await seedThreadOnReload(source);
    await browser.refresh();
    const heading = $('.workspace-panel:not([hidden]) .plan-preview h1');
    await heading.waitForDisplayed();
    assert.equal(await heading.getText(), 'Unsaved draft');
    const transferred = await workflow(source, 'delegate', {
      plan: plan.id,
      revision: plan.revision,
      prompt: 'Review without implementing.',
    });
    await $('.workspace-panel:not([hidden]) .plan-conflict').waitForDisplayed();
    assert.equal(await heading.getText(), 'Unsaved draft');
    await $(`.thread-row[data-thread="${transferred.thread.id}"] .thread-select`).click();
    await $('.workspace-panel:not([hidden]) .plan-conflict').waitForDisplayed();
    await browser.refresh();
    await $('.workspace-panel:not([hidden]) .plan-conflict').waitForDisplayed();
    assert.equal(await heading.getText(), 'Unsaved draft');
    assert.deepEqual(
      await browser.execute((key) => JSON.parse(window.localStorage.getItem(key)), key),
      draft,
    );
    assert.equal(
      (await workflow(transferred.thread.id, 'details', { view: 'full' })).artifacts[0].text,
      plan.text,
    );
    const conflict = $('.workspace-panel:not([hidden]) .plan-conflict');
    await conflict.$('button=Discard edits and reload').click();
    await conflict.$('button=Confirm discard').click();
    await conflict.waitForExist({ reverse: true });
    await browser.waitUntil(async () => (await heading.getText()) === 'Saved plan');
    assert.equal(await browser.execute((key) => window.localStorage.getItem(key), key), null);
  });

  it('starts a top-level agent and keeps open plans bound to the new owner', async () => {
    const source = randomUUID();
    await workflow(source, 'create', {
      title: 'Plan source',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      model: 'gpt-5.5',
    });
    const plan = await workflow(source, 'create_plan', {
      name: 'Transferred plan',
      overview: 'Review work',
      plan:
        '# Transferred plan\n\n' +
        Array.from(
          { length: 80 },
          (_, index) =>
            `## Step ${index + 1}\n\nReview [the implementation](src/step-${index}.ts).\n\n- Keep input responsive.\n- Preserve the plan during delegation.\n\n| Check | Result |\n| --- | --- |\n| Rendering | Pending |\n`,
        ).join('\n'),
      todos: [{ id: 'review', content: 'Review the work' }],
    });
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-pane-right', 'shown');
    });
    await seedThreadOnReload(source);
    await browser.refresh();
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    const transferred = await workflow(source, 'delegate', {
      plan: plan.id,
      revision: plan.revision,
      title: 'Plan owner',
      prompt: 'Review this plan without implementing it.',
    });
    const target = transferred.thread.id;
    assert.equal(transferred.thread.parent, null);
    assert.equal(transferred.plan.id, plan.id);
    assert.deepEqual(transferred.plan.previousOwners, [source]);
    await $(`.thread-row[data-thread="${target}"]`).waitForExist();
    await browser.waitUntil(
      async () => {
        const details = await workflow(target, 'details', { view: 'full' });
        return details.requests.some(
          (request) => request.id === transferred.requestId && request.state === 'completed',
        );
      },
      { timeout: 20_000, timeoutMsg: 'Delegated agent did not complete its request' },
    );
    const provenance = $('.workspace-panel:not([hidden]) .plan-provenance');
    await provenance.waitForDisplayed();
    assert.ok((await provenance.getText()).includes('Plan owner'));
    assert.ok((await provenance.getText()).includes('Plan source'));
    const layout = await browser.execute(() => {
      const panel = window.document.querySelector('.workspace-panel:not([hidden])');
      const banner = panel.querySelector('.plan-provenance').getBoundingClientRect();
      const content = panel.querySelector('.plan-preview').getBoundingClientRect();
      return {
        bannerHeight: banner.height,
        contentHeight: content.height,
        gap: content.top - banner.bottom,
      };
    });
    assert.ok(layout.bannerHeight < 80, `Ownership banner consumed ${layout.bannerHeight}px`);
    assert.ok(
      layout.contentHeight > layout.bannerHeight * 3,
      'Plan content must retain the pane height',
    );
    assert.ok(Math.abs(layout.gap) < 2, `Unexpected gap before the plan: ${layout.gap}px`);
    await $('[aria-label="Complete Review the work"]').click();
    await browser.waitUntil(async () => {
      const details = await workflow(target, 'details', { view: 'full' });
      return details.artifacts[0].todos[0].status === 'completed';
    });
    const sourceDetails = await workflow(source, 'details', { view: 'full' });
    assert.equal(sourceDetails.artifacts.length, 0);
    assert.equal(sourceDetails.delegatedPlans[0].threadId, target);
    assert.equal(sourceDetails.delegatedPlans[0].todos[0].status, 'completed');
    await provenance.$('button=Plan owner').click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Plan owner');
    await browser.refresh();
    await $('.workspace-panel:not([hidden]) .plan-provenance').waitForDisplayed();
    assert.equal((await workflow(target, 'details', { view: 'full' })).artifacts[0].id, plan.id);
  });
});
