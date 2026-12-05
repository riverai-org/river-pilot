import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';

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

const daily = (threadId, input) => invoke('workflow', { threadId, operation: 'daily', input });

const outline = (threadId) => daily(threadId, { op: 'read' });

const thread = randomUUID();

describe('Daily', () => {
  it('stays off by default for the view and the tool', async () => {
    await $('.sidebar').waitForExist();
    await invoke('workflow', {
      threadId: thread,
      operation: 'create',
      input: { title: 'Scaling study', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${thread}"] .thread-select`).click();
    await assert.rejects(outline(thread), /Daily is off/);
    assert.equal(
      await $('[aria-label="Workspace views"] [aria-label="Daily"]').isExisting(),
      false,
    );
  });

  it('lets the user write a day and any thread add to it', async () => {
    await invoke('act', { action: { action: 'set_config', patch: { daily: true } } });
    await invoke('workflow', {
      threadId: thread,
      operation: 'ui',
      input: { action: 'open_document', document: 'daily' },
    });
    const placeholder = $('textarea[aria-label="New item"]');
    await placeholder.waitForDisplayed();
    await placeholder.click();
    await browser.keys(['r']);
    const editing = () => $('.daily-row textarea[aria-label="Item"]');
    await editing().waitForDisplayed();
    await editing().addValue('un checkpoint diff');
    await browser.keys(['Enter']);
    await $('.daily-row:nth-child(2) textarea[aria-label="Item"]').waitForDisplayed();
    await editing().addValue('Continue group size scaling study');
    await browser
      .waitUntil(async () => {
        const { blocks } = await outline(thread);
        return blocks.length === 2 && blocks[1].text === 'Continue group size scaling study';
      })
      .catch(async (error) => {
        const state = await outline(thread);
        const dom = await browser.execute(() => document.querySelector('.daily')?.outerHTML);
        throw new Error(`${error}\n${JSON.stringify(state.blocks)}\n${dom}`);
      });
    const { blocks, you } = await outline(thread);
    assert.equal(you, thread, 'the tool tells a thread its own ID');
    assert.deepEqual(
      blocks.map((block) => [block.text, block.author]),
      [
        ['run checkpoint diff', 'user'],
        ['Continue group size scaling study', 'user'],
      ],
    );
    await assert.rejects(
      daily(thread, { op: 'edit', block: blocks[0].id, revision: blocks[0].revision, text: 'x' }),
      /user wrote/,
    );

    await daily(thread, {
      op: 'add',
      under: blocks[1].id,
      items: ['Run group size 64.', 'Compare the loss curves.'],
    });
    await $('.daily-author').waitForDisplayed();
    assert.equal(await $$('.daily-author').length, 2);
    await $('button[aria-label="2 unread on Daily"]').waitForDisplayed();

    const page = await daily(thread, {
      op: 'create_page',
      block: blocks[1].id,
      title: 'Group size results',
    });
    await daily(thread, {
      op: 'attach',
      page: page.id,
      content: '<h1>Loss</h1>',
      name: 'loss.html',
    });
    await daily(thread, { op: 'result', page: page.id, text: 'Size 64 converges fastest.' });
    const link = $('.daily-page-link');
    await link.waitForDisplayed();
    await link.click();
    await $('.daily-subpage').$('h2=Group size results').waitForDisplayed();
    await $('.daily-results').$('li*=Size 64 converges fastest.').waitForDisplayed();
    await $('.daily-file').$('button=loss.html').click();
    await $('.daily-file-preview iframe.html-preview').waitForDisplayed();
    const seen = await daily(thread, { op: 'read', page: page.id });
    assert.equal(seen.page.unread, undefined, 'opening a subpage marks it read');
  });

  it('copies the day as Markdown', async () => {
    await $('button*=←').click();
    await $('button[aria-label="Daily actions"]').click();
    await $('button[role="menuitem"]=Copy as Markdown').click();
    const copied = await browser.waitUntil(() => browser.execute(() => window.__riverPilotClipboard));
    assert.match(copied, /^# \d{4}-\d{2}-\d{2}\n\n- \[ \] run checkpoint diff\n- \[ \] Continue/);
    assert.match(copied, /\n {2}- \[ \] Run group size 64\./);
  });
});
