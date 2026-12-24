import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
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
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.value;
}

const shot = (name) =>
  process.env.RIVER_PILOT_TEST_RESULTS &&
  browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));

const setPaneWidth = (width) =>
  browser.execute((width) => {
    const handle = document.querySelector('[aria-label="Resize document pane"]');
    const pane = document.querySelector('.document-pane');
    const start = handle.getBoundingClientRect().left;
    const end = start + pane.getBoundingClientRect().width - width;
    handle.setPointerCapture = () => {};
    handle.hasPointerCapture = () => false;
    handle.releasePointerCapture = () => {};
    const event = (type, clientX) =>
      new PointerEvent(type, { pointerId: 1, isPrimary: true, button: 0, clientX, bubbles: true });
    handle.dispatchEvent(event('pointerdown', start));
    window.dispatchEvent(event('pointermove', end));
    window.dispatchEvent(event('pointerup', end));
  }, width);

const columns = () =>
  browser.execute(() => {
    const column = (pane, text) => {
      const outer = pane.getBoundingClientRect();
      const inner = text.getBoundingClientRect();
      return {
        pane: outer.width,
        left: inner.left - outer.left,
        right: outer.right - inner.right,
        width: inner.width,
      };
    };
    const plan = document.querySelector('.workspace-panel:not([hidden]) .plan-preview');
    return {
      chat: column(
        document.querySelector('.transcript-scroll'),
        document.querySelector('.messages-floor'),
      ),
      notice: column(
        document.querySelector('.conversation'),
        document.querySelector('.notice-card[aria-label="Reading column"]'),
      ),
      plan: column(plan, plan.querySelector(':scope > .markdown')),
    };
  });

const same = (content, chat, label) => {
  for (const key of ['pane', 'left', 'right', 'width'])
    assert.ok(
      Math.abs(content[key] - chat[key]) <= 1,
      `${label}: ${key} should match the chat's, got ${JSON.stringify(content)}, chat ${JSON.stringify(chat)}`,
    );
};

const paragraph =
  'Each step keeps the composer responsive while the backend works, and preserves the document state when the user switches threads.';
const body = Array.from(
  { length: 12 },
  (_, index) => `## Step ${index + 1}\n\n${paragraph} ${paragraph}\n\n- Check the input path.\n`,
).join('\n');

describe('The document reading column', () => {
  it('gives plans and notices the chat column’s width and side margins at every pane width', async () => {
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: {
        title: 'Reading column',
        model: 'gpt-5.5',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-pane-left', 'hidden');
      window.localStorage.setItem('river-pilot-pane-right', 'shown');
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await browser.setWindowSize(1600, 900);
    await $('[aria-label="Message"]').waitForDisplayed();
    await invoke('act', {
      action: {
        action: 'send',
        id: threadId,
        prompt: paragraph,
        skills: [],
        attachments: [],
        delivery: 'queue',
      },
    });
    await $('.message.assistant').waitForDisplayed({ timeout: 20_000 });
    await invoke('workflow', {
      threadId,
      operation: 'create_plan',
      input: { name: 'Reading column', overview: paragraph, plan: `# Reading column\n\n${body}` },
    });
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed({
      timeout: 15_000,
    });
    await invoke('plugin:event|emit', {
      event: 'river-pilot-app-notice',
      payload: { title: 'Reading column', text: paragraph },
    });
    await $('.notice-card[aria-label="Reading column"]').waitForDisplayed();

    await setPaneWidth(1000);
    const widePlan = await columns();
    await shot('document-column-plan-wide');
    await setPaneWidth(Math.round(widePlan.chat.pane));
    const narrowPlan = await columns();
    await shot('document-column-plan-narrow');

    same(narrowPlan.plan, widePlan.chat, 'Narrow plan');
    same(widePlan.plan, narrowPlan.chat, 'Wide plan');
    same(widePlan.notice, widePlan.chat, 'Notice in narrow chat');
    same(narrowPlan.notice, narrowPlan.chat, 'Notice in wide chat');
  });

  it('keeps a plan’s task list in its reading column in Preview', async () => {
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: { title: 'Plan tasks', model: 'gpt-5.5', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    // More tasks than the composer's plan strip shows before it scrolls.
    await invoke('workflow', {
      threadId,
      operation: 'create_plan',
      input: {
        name: 'Plan tasks',
        overview: paragraph,
        plan: `# Plan tasks\n\n${paragraph}\n`,
        todos: Array.from({ length: 6 }, (_, index) => ({
          id: `step-${index + 1}`,
          content: `Step ${index + 1}`,
          status: index === 0 ? 'completed' : 'pending',
        })),
      },
    });
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-pane-left', 'hidden');
      window.localStorage.setItem('river-pilot-pane-right', 'shown');
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await browser.setWindowSize(1600, 900);
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed({
      timeout: 15_000,
    });
    const measure = () =>
      browser.execute(() => {
        const body = document.querySelector('.workspace-panel:not([hidden]) .plan-preview');
        const box = (selector) => {
          const rect = body.querySelector(`:scope > ${selector}`).getBoundingClientRect();
          return { left: rect.left, right: rect.right, width: rect.width, height: rect.height };
        };
        const tasks = body.querySelector(':scope > .plan-tasks');
        const heading = tasks.querySelector('.plan-task-heading').getBoundingClientRect();
        return {
          pane: body.getBoundingClientRect().width,
          overview: box('.plan-overview'),
          text: box('.markdown'),
          tasks: box('.plan-tasks'),
          heading: { left: heading.left, right: heading.right, width: heading.width },
          marginTop: window.getComputedStyle(tasks).marginTop,
          ownScroll: tasks.scrollHeight - tasks.clientHeight,
        };
      });
    await $('.workspace-panel:not([hidden]) .plan-preview > .markdown h1').waitForDisplayed();
    for (const width of [1000, 400]) {
      await setPaneWidth(width);
      const layout = await measure();
      await shot(`document-column-plan-tasks-preview-${width}`);
      const label = `Preview at ${Math.round(layout.pane)} px: ${JSON.stringify(layout)}`;
      for (const part of ['text', 'tasks', 'heading'])
        for (const key of ['left', 'right', 'width'])
          assert.ok(
            Math.abs(layout[part][key] - layout.overview[key]) <= 0.5,
            `${label}: the ${part}' ${key} matches the overview's`,
          );
      assert.equal(layout.marginTop, '24px', label);
      assert.ok(layout.tasks.height > 168, `${label}: all six tasks show`);
      assert.ok(layout.ownScroll <= 1, `${label}: the task list does not scroll on its own`);
    }
  });

  it('leaves pages with their own padding without the column’s gutter', async () => {
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: {
        title: 'Own padding',
        model: 'gpt-5.5',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-pane-left', 'hidden');
      window.localStorage.setItem('river-pilot-pane-right', 'shown');
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await browser.setWindowSize(1600, 1200);
    await $('[aria-label="Message"]').waitForDisplayed();
    // A scrollbar takes room only while the page scrolls; when it does not,
    // the page's right margin is its left one.
    const margins = (selector) =>
      browser.execute((selector) => {
        const page = document.querySelector(selector);
        const style = window.getComputedStyle(page);
        const borders = parseFloat(style.borderLeftWidth) + parseFloat(style.borderRightWidth);
        return {
          left: parseFloat(style.paddingLeft),
          right: parseFloat(style.paddingRight),
          reserved: page.offsetWidth - page.clientWidth - borders,
          scrolls: page.scrollHeight > page.clientHeight,
        };
      }, selector);
    const pages = [
      ['plans', '.workspace-panel:not([hidden]) .document-body.plan-index'],
      ['work', '.workspace-panel:not([hidden]) .document-body.work-log-page'],
      ['analytics', '.workspace-panel:not([hidden]) .analytics'],
    ];
    for (const [name, selector] of pages) {
      await invoke('workflow', {
        threadId,
        operation: 'ui',
        input: { action: 'open_document', document: name },
      });
      await $(selector).waitForDisplayed();
      const page = await margins(selector);
      await shot(`document-column-own-padding-${name}`);
      assert.ok(
        page.scrolls || page.reserved === 0,
        `${name} reserves ${page.reserved} px for a scrollbar it does not show: ${JSON.stringify(page)}`,
      );
      if (!page.scrolls)
        assert.ok(
          Math.abs(page.left - page.right) <= 1,
          `${name}'s right margin is its left one: ${JSON.stringify(page)}`,
        );
    }
    // The Simulator is offered only where Xcode runs simulators.
    if (await invoke('simulator_available')) {
      await invoke('workflow', {
        threadId,
        operation: 'ui',
        input: { action: 'open_document', document: 'simulator' },
      });
      const selector = '.workspace-panel:not([hidden]) .simulator';
      await $(`${selector} select[aria-label="Device"]`).waitForExist();
      // Its padding is the pane's own: measured as soon as the pane shows,
      // without waiting on the device list.
      const simulator = await margins(selector);
      await shot('document-column-own-padding-simulator');
      assert.ok(
        simulator.left === 16 &&
          simulator.right === 16 &&
          (simulator.scrolls || simulator.reserved === 0),
        `the Simulator keeps its own 16 px padding and no gutter: ${JSON.stringify(simulator)}`,
      );
    }
  });
});
